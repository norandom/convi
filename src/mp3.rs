//! The MP3 encode stage of `convi` (task 3.2; requirements.md §2.1,
//! §5.1).
//!
//! [`Mp3Encoder`] is the MP3 pipeline's resample-and-encode stage
//! (design.md, "Components and Interfaces" — Mp3Encoder): it takes the
//! [`PcmBuffer`] task 3.1's decode produced, reshapes it to the one input
//! contract this crate's encoder always sees — **interleaved stereo at
//! 44.1 kHz** (Implementation Notes, task 3.2; design.md, Technology
//! Stack: "rubato resamples to 44.1 kHz stereo before MP3 encode") — and
//! encodes it as MPEG-1 Layer III at **CBR 192 kbps** with `rusty_mp3`,
//! writing the frames to the writer it is handed.
//!
//! # Contract shape
//!
//! The design document writes the contract as
//! `encode_mp3(pcm) -> Result<Vec<u8>, ConviError>`; this module's
//! signature is the task-sanctioned adaptation
//! [`Mp3Encoder::encode_mp3`]`(pcm: &PcmBuffer, writer: &mut impl Write)`:
//! the dispatcher (task 5.1) owns the `.part`-file lifecycle and hands this
//! stage its writer, so the encode streams every drained packet straight
//! to it — no whole-file intermediate buffer — and a `Vec<u8>` is itself
//! an `impl Write`, so the design's bytes-out reading is a special case of
//! this shape. The resample still happens entirely before the encode (the
//! design's "resample BEFORE encode" ordering): the whole resampled clip
//! is materialized first, then pushed into the encoder in one call.
//!
//! # Resampling (rubato 5.1.1)
//!
//! The resampler is rubato's [`Fft`] — the synchronous FFT resampler
//! behind the crate's default `fft_resampler` feature, and rubato's
//! recommended constructor for general use — configured
//! `FixedSync::Input` with a 1024-frame chunk. The chunking loop this
//! stage needs lives inside rubato's [`Resampler::process_all`]: it feeds
//! the clip in fixed-size chunks, pads and pumps the final partial chunk
//! with silence, and trims the resampler's startup delay off the front,
//! returning exactly `ceil(ratio × input_frames)` frames. The whole-clip
//! call (rather than a streaming loop) matches this pipeline's model —
//! the PCM is already fully in memory by the time the decode stage hands
//! it over — and it leaves no leading silence in the output.
//!
//! *Sample rates*: rubato's resampler is ratio-based, so **any positive
//! source rate resamples** — including rates above 48 kHz, which
//! downsample as ordinary ratios (96 kHz → 44.1 kHz is 147:320), with no
//! special handling and no rejection. Only a zero rate cannot build a
//! resampler (`InvalidSampleRate`), which no real decode can produce
//! (task 3.1 guarantees a rate) but which this stage still maps to
//! `ConviError::Encode` rather than panicking. A clip already at 44.1 kHz
//! passes through the same resampler as a near-no-op: one fixed pipeline,
//! no special-cased branch to diverge from the resampled path.
//!
//! *Channels*: the encoder's contract is always stereo, so the clip is
//! folded to two channels first — a mono channel is duplicated into both,
//! a stereo pair passes through, and a clip with more than two channels
//! keeps the first two, the front-left/front-right pair of the standard
//! Vorbis/Opus channel order (the only two an MP3 stereo stream can
//! carry). The fold happens before the resampler so it always sees two
//! channels.
//!
//! # Encoding (rusty_mp3 1.2.5)
//!
//! [`rusty_mp3::Mp3Encoder`] is configured `bitrate_kbps: 192` (CBR; the
//! encoder snaps the value onto the valid Layer III row). One
//! `push_pcm_f32` call feeds the whole resampled clip — the first push
//! fixes the stream's header at MPEG-1 Layer III, 44.1 kHz stereo — then
//! `finish()` flushes the codec delay out and completes the LAME-style
//! gapless `Info` tag frame that leads the stream, and the packets are
//! drained with `next_packet` until `Error::Eof`, each written to the
//! caller's writer as it comes out. `Error::Again` cannot survive a
//! `finish()` (the encoder is in its end state, so an empty queue reports
//! `Eof`), but it is mapped to `Encode` defensively rather than assumed
//! away. A clip with no samples still encodes to a playable stream: the
//! first push fixes the format, and `finish()` emits the tag plus the
//! encoder's two-frame minimum.
//!
//! # Failure mapping (the crate-wide `ConviError` vocabulary, task 1.4)
//!
//! Every failure of this stage surfaces through the existing variants —
//! none are added:
//!
//! * the resampler refusing construction or failing mid-clip, the encoder
//!   rejecting the PCM, or a drain error fails with `ConviError::Encode`
//!   (§5.1's encode failure);
//! * a failing writer fails with `ConviError::Io` through the enum's
//!   `#[from]` conversion on `?` — the write side of the §1.2/§5.1 I/O
//!   row. The partial-output cleanup itself is the dispatcher's (task
//!   5.1), not this stage's.
//!
//! # Testing probe
//!
//! The task's observable completion — "encoded output probes as valid
//! MP3" — cannot use symphonia here: symphonia is compiled without the
//! `mp3` codec feature and `Cargo.toml` is outside this task's boundary
//! (task 6.2 adds symphonia-side probing in its own). The unit tests
//! therefore probe with their own MPEG frame-header walk (sync bytes,
//! bitrate row, sample-rate bits, exact end-of-stream) and round-trip the
//! output through `rusty_mp3`'s own decoder back to PCM.
//!
//! The module's non-test entry point exists as of task 5.2's wiring:
//! `main` → `convert()` → `Mp3Encoder::encode_mp3`, so this stage is
//! reachable from the binary's entry point and the interim, documented
//! `allow(dead_code)` this module carried (the one `error.rs`,
//! `input.rs`, and `audio.rs` established) is lifted.

use std::io::Write;

use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Resampler};

use crate::audio::PcmBuffer;
use crate::error::ConviError;
use crate::ui::Ui;

/// The sample rate every MP3 frame carries, in Hz (design.md, Technology
/// Stack): rubato delivers 44.1 kHz to the encoder, and the first encoder
/// push fixes the stream's header at it.
pub(crate) const OUTPUT_SAMPLE_RATE: usize = 44_100;

/// The channel count every MP3 frame carries: the encoder always sees
/// stereo (Implementation Notes, task 3.2), whatever the input carried.
pub(crate) const OUTPUT_CHANNELS: usize = 2;

/// The MP3 output's constant bitrate in kbps (design.md, Technology
/// Stack: "PCM → MP3, CBR 192 kbps").
const OUTPUT_BITRATE_KBPS: u32 = 192;

/// The chunk size handed to rubato's resampler, in frames. The value is
/// rubato's documented example size; the fixed-input side is internally
/// rounded to a valid multiple for the rate pair (160-frame multiples
/// going 48 kHz → 44.1 kHz), and `process_all` drives the loop either
/// way — the number trades nothing observable for this pipeline.
const RESAMPLE_CHUNK_FRAMES: usize = 1024;

/// The MP3 pipeline's resample-and-encode stage (design.md, "Components
/// and Interfaces" — Mp3Encoder).
///
/// A stateless unit type, mirroring the decode stage's `AudioDecoder`:
/// one conversion is one function over a decoded buffer, not a
/// long-lived encoder object — the rubato resampler and the rusty_mp3
/// encoder are internal to [`Mp3Encoder::encode_mp3`] and die with it.
pub(crate) struct Mp3Encoder;

impl Mp3Encoder {
    /// Resample `pcm` to 44.1 kHz stereo and encode it as a CBR 192 kbps
    /// MP3 stream, writing every packet to `writer` as the encoder drains
    /// it (task 3.2; the audio track content of §2.1).
    ///
    /// The writer is the dispatcher's (task 5.1 will pass the
    /// `<output>.part` file's): this stage streams and never seeks, so
    /// any `impl Write` will do, and the returned `Err` leaves the
    /// partial-output cleanup to the dispatcher, which owns the file.
    /// Failures map onto `ConviError` as the module docs describe:
    /// `Encode` for the resampler and encoder, `Io` for the writer.
    pub(crate) fn encode_mp3(
        pcm: &PcmBuffer,
        writer: &mut impl Write,
        ui: &mut Ui,
    ) -> Result<(), ConviError> {
        // The stage display for the encode: the PCM is already in memory,
        // so there is no file position to track — a spinner is the honest
        // display for work of unknown granularity.
        ui.stage("resampling to 44.1 kHz stereo");

        // Resample first (the design's "resample BEFORE encode"): the
        // whole clip becomes interleaved stereo at 44.1 kHz before any
        // encoder call is made.
        let stereo_44k1 = resample_to_44k1_stereo(pcm)?;

        ui.stage("encoding MP3 (192 kbps CBR)");

        let mut encoder = rusty_mp3::Mp3Encoder::new(rusty_mp3::Mp3EncoderConfig {
            bitrate_kbps: OUTPUT_BITRATE_KBPS,
            ..rusty_mp3::Mp3EncoderConfig::default()
        });

        // One push for the whole clip; the first (and here only) push
        // fixes the stream's header — MPEG-1 Layer III at 44.1 kHz
        // stereo, the bitrate snapped to the CBR target.
        encoder
            .push_pcm_f32(
                &stereo_44k1,
                OUTPUT_CHANNELS as u16,
                OUTPUT_SAMPLE_RATE as u32,
            )
            .map_err(|error| ConviError::Encode {
                detail: format!("the MP3 encoder rejected the resampled PCM: {error}"),
            })?;

        // End of input: flushes the codec delay out into final frames and
        // completes the LAME-style gapless Info tag queued as the
        // stream's first frame.
        encoder.finish();

        // Drain to the encoder's end state. `Eof` is the clean stop;
        // `Again` cannot occur after `finish()` (see the module docs) and
        // maps to `Encode` defensively; a packet that will not write
        // surfaces as `Io` through `?`.
        loop {
            match encoder.next_packet() {
                Ok(packet) => {
                    writer.write_all(&packet)?;
                    ui.tick();
                }
                Err(rusty_mp3::Error::Eof) => return Ok(()),
                Err(other) => {
                    return Err(ConviError::Encode {
                        detail: format!("draining the encoded MP3 failed: {other}"),
                    });
                }
            }
        }
    }
}

/// Resample `pcm` to the encoder's fixed input contract — interleaved
/// stereo at 44.1 kHz — and return the interleaved samples.
///
/// This is the stage's whole reshaping step, in order: fold the channels
/// to stereo ([`to_stereo`]), then resample the stereo clip with rubato's
/// [`Fft`] resampler driven by [`Resampler::process_all`] (the module
/// docs describe both choices). An empty clip passes through as an empty
/// clip — the encoder still produces its tag-plus-minimum stream for it.
fn resample_to_44k1_stereo(pcm: &PcmBuffer) -> Result<Vec<f32>, ConviError> {
    // A buffer with no channels cannot be interleaved at all; no real
    // decode produces one (task 3.1 guarantees a channel count), but a
    // contract violation reaches the user as an error, not a panic.
    if pcm.channels() == 0 {
        return Err(ConviError::Encode {
            detail: "cannot resample an audio buffer with zero channels".to_owned(),
        });
    }

    let stereo = to_stereo(pcm.samples(), pcm.channels());
    let frames = stereo.len() / OUTPUT_CHANNELS;

    // The audioadapter buffer rubato's API takes: an owning wrapper around
    // the interleaved Vec. The triple handed over is consistent by
    // construction, so the size check cannot fail; it is still mapped
    // rather than assumed away.
    let input =
        InterleavedOwned::<f32>::new_from(stereo, OUTPUT_CHANNELS, frames).map_err(|error| {
            ConviError::Encode {
                detail: format!("handing the stereo clip to the resampler failed: {error}"),
            }
        })?;

    let mut resampler = Fft::<f32>::new(
        pcm.sample_rate() as usize,
        OUTPUT_SAMPLE_RATE,
        RESAMPLE_CHUNK_FRAMES,
        OUTPUT_CHANNELS,
        FixedSync::Input,
    )
    .map_err(|error| ConviError::Encode {
        detail: format!(
            "building the {} Hz resampler failed: {error}",
            OUTPUT_SAMPLE_RATE
        ),
    })?;

    let resampled = resampler
        .process_all(&input, frames, None)
        .map_err(|error| ConviError::Encode {
            detail: format!("resampling the clip to 44.1 kHz failed: {error}"),
        })?;

    Ok(resampled.take_data())
}

/// Fold an interleaved clip to interleaved stereo: a mono channel is
/// duplicated into both, a stereo pair passes through unchanged, and a
/// clip with more than two channels keeps the first two — the
/// front-left/front-right pair of the standard Vorbis/Opus channel order,
/// the only pair an MP3 stereo stream carries (see the module docs).
///
/// The input's whole-frame invariant (length a multiple of `channels`)
/// holds for every decoded buffer; a ragged tail, should one ever appear,
/// is dropped by `chunks_exact` rather than sliced out of bounds.
fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        1 => samples
            .iter()
            .flat_map(|sample| [*sample, *sample])
            .collect(),
        2 => samples.to_vec(),
        _ => samples
            .chunks_exact(channels)
            .flat_map(|frame| [frame[0], frame[1]])
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{AudioDecoder, PcmBuffer};
    use crate::error::ConviError;
    use crate::input::MediaInput;
    use std::io::{self, Write};
    use std::path::PathBuf;

    /// Path of a committed fixture (task 1.5) relative to the crate root —
    /// the same anchor the `audio.rs` tests use.
    fn fixture_path(name: &str) -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
            .iter()
            .collect()
    }

    /// Decode fixture `name` to PCM through the real pipeline stages this
    /// one consumes (task 3.1's decoder over task 2.1's demuxer),
    /// panicking with the error if any step fails.
    fn decode_fixture(name: &str) -> PcmBuffer {
        let mut input = MediaInput::open(&fixture_path(name))
            .unwrap_or_else(|error| panic!("the {name} fixture must open as WebM: {error}"));
        AudioDecoder::decode_audio_to_pcm(&mut input, &mut Ui::disabled())
            .unwrap_or_else(|error| panic!("the {name} fixture must decode: {error}"))
    }

    /// Encode `pcm` into an in-memory writer, panicking on failure — the
    /// happy-path tests all share this shape, and a `Vec<u8>` is the
    /// writer the dispatcher's contract accepts.
    fn encode_to_vec(pcm: &PcmBuffer) -> Vec<u8> {
        let mut stream = Vec::new();
        Mp3Encoder::encode_mp3(pcm, &mut stream, &mut Ui::disabled())
            .unwrap_or_else(|error| panic!("encoding must succeed: {error}"));
        stream
    }

    /// The `Mp3Encoder::encode_mp3` failure for `pcm`, turning an
    /// unexpected success into the same panic an `expect` would produce
    /// (`ConviError` carries `Debug`, `PcmBuffer` deliberately does not).
    fn encode_failure(pcm: &PcmBuffer) -> ConviError {
        match Mp3Encoder::encode_mp3(pcm, &mut Vec::new(), &mut Ui::disabled()) {
            Ok(()) => panic!("encoding must fail, but produced an MP3"),
            Err(error) => error,
        }
    }

    /// A synthetic clip: `frames` frames of a 440 Hz sine at
    /// `sample_rate`, one channel per amplitude in `amplitudes`
    /// (distinct amplitudes make a channel swap detectable).
    fn sine_pcm(sample_rate: u32, frames: usize, amplitudes: &[f32]) -> PcmBuffer {
        let channels = amplitudes.len();
        let mut samples = Vec::with_capacity(frames * channels);
        for frame in 0..frames {
            let wave =
                (2.0 * std::f32::consts::PI * 440.0 * frame as f32 / sample_rate as f32).sin();
            for amplitude in amplitudes {
                samples.push(amplitude * wave);
            }
        }
        PcmBuffer::new(samples, sample_rate, channels)
    }

    /// The MPEG-1 Layer III bitrate row a frame header's 4-bit index
    /// selects (ISO/IEC 11172-3; index 0 is "free", 15 reserved).
    const BITRATES_MPEG1_LAYER3: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];

    /// One MPEG-1 Layer III frame the test probe walked out of a stream.
    struct Mp3Frame {
        /// The frame's byte offset in the stream.
        offset: usize,
        /// The frame's byte length: header + payload (626/627 at 192 kbps
        /// and 44.1 kHz). Completes the walked-frame record — the walk
        /// itself consumes the length for its bounds check and advance,
        /// and no assertion reads the field back, hence the narrowly
        /// scoped allow (the module blanket's task-5.2 lift).
        #[allow(dead_code)]
        len: usize,
        /// The frame's bitrate from its header, in kbps.
        bitrate_kbps: u32,
        /// The frame's sample rate from its header, in Hz.
        sample_rate: u32,
        /// The frame's channel mode: 0 stereo, 1 joint stereo, 2 dual, 3
        /// mono.
        channel_mode: u8,
    }

    /// Walk `stream` as a chain of MPEG-1 Layer III frames, panicking with
    /// byte offsets on any byte that is not a valid frame header or that
    /// belongs to a frame running past the stream's end. This is the
    /// "probes as valid MP3" check this task has instead of a symphonia
    /// probe: symphonia is compiled without the `mp3` codec feature and
    /// `Cargo.toml` is outside this task's boundary (task 6.2 adds the
    /// symphonia probe in its own). The walk ends only at the exact end of
    /// the stream, so trailing garbage fails it.
    fn parse_mp3_frames(stream: &[u8]) -> Vec<Mp3Frame> {
        let mut frames = Vec::new();
        let mut offset = 0;
        while offset < stream.len() {
            assert!(
                stream.len() - offset >= 4,
                "truncated frame header at byte {offset}"
            );
            let [sync0, sync1, config, mode_byte] = [
                stream[offset],
                stream[offset + 1],
                stream[offset + 2],
                stream[offset + 3],
            ];
            assert_eq!(sync0, 0xFF, "frame sync at byte {offset}");
            // 0b111_11_01_x: the sync tail, MPEG-1 (11), Layer III (01).
            assert_eq!(
                sync1 & 0xFE,
                0xFA,
                "MPEG-1 Layer III sync byte at {offset}: {sync1:#04x}"
            );
            let bitrate_index = config >> 4;
            assert!(
                (1..=14).contains(&bitrate_index),
                "reserved bitrate index {bitrate_index} at byte {offset}"
            );
            let bitrate_kbps = BITRATES_MPEG1_LAYER3[bitrate_index as usize];
            // MPEG-1 sample-rate row: 00 = 44100, 01 = 48000, 10 = 32000.
            let sample_rate = [44_100, 48_000, 32_000][((config >> 2) & 0x3) as usize];
            let padding = (config >> 1) & 0x1;
            let channel_mode = mode_byte >> 6;
            // Layer III frame length: 144 * bitrate / rate + padding —
            // the same arithmetic rusty_mp3's `FrameHeader::frame_size`
            // does.
            let len = 144 * bitrate_kbps as usize * 1000 / sample_rate as usize + padding as usize;
            assert!(
                offset + len <= stream.len(),
                "frame at byte {offset} runs past the end of the stream"
            );
            frames.push(Mp3Frame {
                offset,
                len,
                bitrate_kbps,
                sample_rate,
                channel_mode,
            });
            offset += len;
        }
        frames
    }

    /// Assert `stream` is a well-formed MP3 for this converter's design
    /// (design.md, Technology Stack): every frame MPEG-1 Layer III at CBR
    /// 192 kbps, 44.1 kHz, stereo or joint stereo. Returns the parsed
    /// frames for per-test assertions.
    fn assert_valid_cbr192_44k1_stereo(stream: &[u8]) -> Vec<Mp3Frame> {
        assert!(!stream.is_empty(), "the encoder must produce bytes");
        let frames = parse_mp3_frames(stream);
        for frame in &frames {
            assert_eq!(
                frame.bitrate_kbps, 192,
                "every frame must carry the design's CBR 192 kbps; frame at byte {} does not",
                frame.offset
            );
            assert_eq!(
                frame.sample_rate, 44_100,
                "every frame must be 44.1 kHz; frame at byte {} is not",
                frame.offset
            );
            assert!(
                frame.channel_mode <= 1,
                "every frame must be stereo or joint stereo; frame at byte {} has mode {}",
                frame.offset,
                frame.channel_mode
            );
        }
        frames
    }

    /// Decode `stream` back to PCM with rusty_mp3's own decoder (the
    /// round-trip proof this task has in place of a symphonia probe) and
    /// return `(sample rate, channels, frames per channel, interleaved
    /// samples)`. Panics unless the whole stream decodes as one consistent
    /// spec.
    fn decode_round_trip(stream: &[u8]) -> (u32, u16, usize, Vec<f32>) {
        let mut decoder = rusty_mp3::Mp3Decoder::new();
        decoder.push(stream);
        decoder.flush();
        let mut spec: Option<(u32, u16)> = None;
        let mut samples = Vec::new();
        loop {
            match decoder.next_frame() {
                Ok(decoded) => {
                    let frame_spec = (decoded.sample_rate, decoded.channels);
                    match spec {
                        None => spec = Some(frame_spec),
                        Some(previous) => assert_eq!(
                            previous, frame_spec,
                            "the encoded stream's spec must not change mid-stream"
                        ),
                    }
                    samples.extend(decoded.samples);
                }
                Err(rusty_mp3::Error::Eof) => break,
                Err(other) => panic!("the encoded stream must decode: {other}"),
            }
        }
        let (rate, channels) = spec.expect("at least one frame must decode");
        let per_channel = samples.len() / channels as usize;
        (rate, channels, per_channel, samples)
    }

    /// A writer that always fails — the deterministic output-write failure
    /// of §5.1 for the writer-failure mapping test.
    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated output-device failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The MPEG-1 Layer III side-info length for a frame's channel mode:
    /// 32 bytes for stereo/joint stereo, 17 for mono. The LAME-style tag
    /// frame's `Info`/`Xing` magic follows the side info (the standard
    /// Xing-header layout, and rusty_mp3's `tag_frame`), not the 4-byte
    /// frame header.
    fn side_info_len(channel_mode: u8) -> usize {
        if channel_mode <= 1 { 32 } else { 17 }
    }

    /// Assert the `Info` magic of a CBR gapless tag sits in `frame` of
    /// `stream`: the proof `finish()` wrote the LAME-style tag frame.
    fn assert_info_tag(stream: &[u8], frame: &Mp3Frame) {
        let magic = frame.offset + 4 + side_info_len(frame.channel_mode);
        assert!(
            stream.len() >= magic + 4,
            "the tag frame at byte {} is too short for its Info magic",
            frame.offset
        );
        assert_eq!(
            &stream[magic..magic + 4],
            b"Info",
            "the first frame must be the LAME-style Info tag frame finish() writes"
        );
    }

    /// Task 3.2's core observable (§2.1): PCM from the `opus+vp9.webm`
    /// fixture — 48 kHz stereo Opus audio — encodes to a stream that
    /// probes as valid MPEG-1 Layer III at CBR 192 kbps, 44.1 kHz stereo,
    /// long enough to carry the input's whole duration, led by the
    /// gapless tag `finish()` writes, and decodable back to 44.1 kHz
    /// stereo PCM.
    #[test]
    fn encoding_opus_vp9_yields_valid_cbr192_44_1khz_stereo_mp3() {
        let pcm = decode_fixture("opus+vp9.webm");
        assert_eq!(
            pcm.sample_rate(),
            48_000,
            "the fixture's Opus track is 48 kHz"
        );
        assert_eq!(pcm.channels(), 2, "the fixture's Opus track is stereo");
        let input_frames = pcm.samples().len() / pcm.channels();

        let stream = encode_to_vec(&pcm);
        let frames = assert_valid_cbr192_44k1_stereo(&stream);

        // `finish()` writes the LAME-style gapless tag as the first frame;
        // CBR uses the `Info` magic (rusty_mp3's lametag docs).
        let tag = &frames[0];
        assert_info_tag(&stream, tag);
        let audio_frames = frames.len() - 1;

        // The stream must carry at least the input's duration: 48 kHz maps
        // to ceil(input * 44100/48000) resampled frames, and rubato's f64
        // ratio arithmetic may admit one extra, so the floor bounds below
        // and the gapless budget (encoder delay 528 + decoder delay 529 +
        // one frame of slack) bounds above.
        let expected_min = input_frames * 44_100 / 48_000;
        let expected_max = (input_frames * 44_100).div_ceil(48_000) + 1;
        assert!(
            audio_frames as u64 * 1152 >= expected_min as u64,
            "the stream must carry at least the input's duration: \
             {audio_frames} frames x 1152 < {expected_min} samples"
        );
        assert!(
            audio_frames as u64 * 1152 <= expected_max as u64 + 1057 + 1152,
            "the stream must not run past the input's gapless budget: \
             {audio_frames} frames x 1152 > {expected_max} + 1057 + 1152 samples"
        );

        // Round-trip: the stream decodes back to 44.1 kHz stereo PCM, one
        // 1152-sample frame per encoded frame.
        let (rate, channels, per_channel, _) = decode_round_trip(&stream);
        assert_eq!(rate, 44_100, "the decoded stream must be 44.1 kHz");
        assert_eq!(channels, 2, "the decoded stream must be stereo");
        assert_eq!(
            per_channel,
            frames.len() * 1152,
            "every encoded frame must decode to its 1152 samples per channel"
        );
    }

    /// Task 3.2 (b): the `vorbis+vp8.webm` fixture is already 44.1 kHz
    /// stereo, so the resample stage is a near-no-op: the resampled clip
    /// keeps the input's exact frame count (ratio 1:1) and stays close to
    /// the input's samples (rubato's windowed FFT pass is a filter, not an
    /// identity — the task asks for a valid near-no-op, not a byte-equal
    /// one), and the clip still encodes to a valid CBR 192 kbps stream
    /// covering the full duration.
    #[test]
    fn resampling_44_1khz_vorbis_fixture_is_a_near_noop() {
        let pcm = decode_fixture("vorbis+vp8.webm");
        assert_eq!(
            pcm.sample_rate(),
            44_100,
            "the fixture's Vorbis track is 44.1 kHz"
        );
        assert_eq!(pcm.channels(), 2, "the fixture's Vorbis track is stereo");
        let input_frames = pcm.samples().len() / pcm.channels();

        // The resample stage directly: 1:1 in length ...
        let resampled = resample_to_44k1_stereo(&pcm)
            .unwrap_or_else(|error| panic!("a 44.1 kHz clip must resample: {error}"));
        assert_eq!(
            resampled.len() / 2,
            input_frames,
            "a 1:1 resample must keep the clip's frame count"
        );
        // ... and near-no-op in content: no resampled sample drifts far
        // from its input.
        let max_drift = resampled
            .as_chunks::<2>()
            .0
            .iter()
            .zip(pcm.samples().as_chunks::<2>().0)
            .map(|(out, input)| (out[0] - input[0]).abs().max((out[1] - input[1]).abs()))
            .fold(0.0f32, f32::max);
        assert!(
            max_drift <= 0.05,
            "a 1:1 resample must be a near-no-op; max sample drift {max_drift}"
        );

        let stream = encode_to_vec(&pcm);
        let frames = assert_valid_cbr192_44k1_stereo(&stream);
        let (rate, channels, per_channel, _) = decode_round_trip(&stream);
        assert_eq!(
            (rate, channels),
            (44_100, 2),
            "the encoded stream must decode as 44.1 kHz stereo"
        );
        assert_eq!(
            per_channel,
            frames.len() * 1152,
            "every encoded frame must decode to its 1152 samples per channel"
        );
        assert!(
            per_channel >= input_frames,
            "the encoded stream must cover the whole clip"
        );
    }

    /// Task 3.2 (c): a mono input — synthesized in-test, 0.2 s of 440 Hz
    /// sine at 48 kHz — is upmixed to stereo: the resampled clip
    /// duplicates the one channel into both, its length is the
    /// 48 kHz → 44.1 kHz frame count, and the encoded stream decodes back
    /// as two channels.
    #[test]
    fn mono_input_is_upmixed_to_stereo_44_1khz() {
        let pcm = sine_pcm(48_000, 9_600, &[0.5]);
        assert_eq!(pcm.channels(), 1, "the synthesized clip is mono");

        let resampled = resample_to_44k1_stereo(&pcm)
            .unwrap_or_else(|error| panic!("a mono clip must resample: {error}"));
        let out_frames = resampled.len() / 2;
        // 9600 * 44100/48000 = 8820; rubato's f64-ratio ceil may admit one
        // more frame.
        assert!(
            (8820..=8821).contains(&out_frames),
            "the 48 kHz mono clip must resample to ~8820 frames, got {out_frames}"
        );
        for (frame, pair) in resampled.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(
                pair[0], pair[1],
                "the upmixed channels must be identical (frame {frame})"
            );
        }

        let stream = encode_to_vec(&pcm);
        assert_valid_cbr192_44k1_stereo(&stream);
        let (_, channels, _, _) = decode_round_trip(&stream);
        assert_eq!(channels, 2, "a mono input must encode as stereo");
    }

    /// Task 3.2 (d): sample rates above 48 kHz — no committed fixture
    /// carries one, so a 96 kHz stereo clip is synthesized in-test — are
    /// handled by rubato's ratio-based FFT resampler rather than rejected:
    /// the clip downsamples to 44.1 kHz (an ordinary 147:320 ratio for it)
    /// and encodes to the same valid CBR 192 kbps stream. Only a zero
    /// rate is unresamplable (the next test).
    #[test]
    fn input_above_48khz_downsamples_to_44_1khz() {
        let pcm = sine_pcm(96_000, 19_200, &[0.5, 0.35]);
        assert_eq!(pcm.sample_rate(), 96_000, "the synthesized clip is 96 kHz");

        let resampled = resample_to_44k1_stereo(&pcm)
            .unwrap_or_else(|error| panic!("a 96 kHz clip must resample: {error}"));
        let out_frames = resampled.len() / 2;
        // 19200 * 44100/96000 = 8820; the f64-ratio ceil may admit one
        // more frame.
        assert!(
            (8820..=8821).contains(&out_frames),
            "the 96 kHz clip must downsample to ~8820 frames, got {out_frames}"
        );

        let stream = encode_to_vec(&pcm);
        assert_valid_cbr192_44k1_stereo(&stream);
        let (rate, channels, _, _) = decode_round_trip(&stream);
        assert_eq!(
            (rate, channels),
            (44_100, 2),
            "the encoded stream must decode as 44.1 kHz stereo"
        );
    }

    /// Task 3.2 (e): the stage's failure mapping is `ConviError::Encode`
    /// (§5.1's encode-failure row; the crate's fixed vocabulary has no
    /// resampler-specific variant). The deterministic trigger: a buffer
    /// whose sample rate is zero — impossible from a real decode (task
    /// 3.1 guarantees a rate), but a contract violation the resampler
    /// constructor rejects with `InvalidSampleRate`.
    #[test]
    fn zero_sample_rate_fails_with_encode_error() {
        let pcm = PcmBuffer::new(vec![0.0; 200], 0, 2);
        let error = encode_failure(&pcm);
        assert!(
            matches!(error, ConviError::Encode { .. }),
            "a zero sample rate must fail with Encode, got: {error:?}"
        );
    }

    /// The defensive sibling of the zero-rate test: a buffer with no
    /// channels cannot be interleaved at all, and fails with `Encode`
    /// before the resampler is even built.
    #[test]
    fn zero_channel_buffer_fails_with_encode_error() {
        let pcm = PcmBuffer::new(vec![], 48_000, 0);
        let error = encode_failure(&pcm);
        assert!(
            matches!(error, ConviError::Encode { .. }),
            "a zero-channel buffer must fail with Encode, got: {error:?}"
        );
    }

    /// §5.1's output-write failure row: a failing writer surfaces as
    /// `ConviError::Io` — `encode_mp3` writes packets with `?`, folding
    /// the `io::Error` through the enum's `#[from]`. The `.part`-file
    /// lifecycle belongs to the dispatcher (task 5.1); this stage just
    /// reports the write failure.
    #[test]
    fn writer_failure_surfaces_as_io_error() {
        let pcm = sine_pcm(44_100, 4_410, &[0.5, 0.35]);
        let mut writer = FailingWriter;
        let error = match Mp3Encoder::encode_mp3(&pcm, &mut writer, &mut Ui::disabled()) {
            Ok(()) => panic!("writing to a failing writer must fail the encode"),
            Err(error) => error,
        };
        assert!(
            matches!(error, ConviError::Io(_)),
            "a write failure must surface as Io, got: {error:?}"
        );
    }

    /// The empty-clip contract: a track that decodes to zero packets
    /// (task 3.1 can return an empty buffer with a declared spec) still
    /// encodes to a playable stream — the `Info` tag plus rusty_mp3's
    /// two-frame minimum — all of it valid CBR 192 kbps 44.1 kHz headers.
    #[test]
    fn empty_clip_encodes_to_the_tag_plus_two_audio_frames() {
        let pcm = PcmBuffer::new(vec![], 48_000, 2);
        let stream = encode_to_vec(&pcm);
        let frames = assert_valid_cbr192_44k1_stereo(&stream);
        assert_eq!(
            frames.len(),
            3,
            "an empty clip must encode to the Info tag frame plus the two-frame minimum"
        );
        assert_info_tag(&stream, &frames[0]);
    }

    /// The round-trip proof: encoding a synthetic 1 s 44.1 kHz stereo sine
    /// (distinct per-channel amplitudes, so a channel swap cannot pass)
    /// and decoding it back yields a waveform that tracks the input — the
    /// best alignment over the encoder/decoder delay window matches the
    /// input sine to within a small absolute tolerance. That is the
    /// continuity assertion the task asks of the rusty_mp3 round-trip.
    #[test]
    fn round_trip_preserves_the_sine_waveform() {
        const RATE: u32 = 44_100;
        const FRAMES: usize = 44_100;
        const AMPLITUDES: [f32; 2] = [0.5, 0.35];
        let pcm = sine_pcm(RATE, FRAMES, &AMPLITUDES);

        let stream = encode_to_vec(&pcm);
        assert_valid_cbr192_44k1_stereo(&stream);
        let (rate, channels, per_channel, decoded) = decode_round_trip(&stream);
        assert_eq!(
            (rate, channels),
            (44_100, 2),
            "the decoded stream must be 44.1 kHz stereo"
        );
        assert!(
            per_channel >= FRAMES,
            "the decoded stream must cover the input's duration"
        );

        // The input signal, per channel, at every decoded position.
        let input: Vec<[f32; 2]> = (0..FRAMES)
            .map(|frame| {
                let wave = (2.0 * std::f32::consts::PI * 440.0 * frame as f32 / RATE as f32).sin();
                [AMPLITUDES[0] * wave, AMPLITUDES[1] * wave]
            })
            .collect();

        // Best alignment over the delay window: tag frame (1152 samples)
        // plus encoder/decoder delay (528 + 529), with margin on both
        // sides. The sine is periodic, so a period-shifted match is still
        // a continuity proof; only the error bound matters.
        let window = 8_000.min(FRAMES);
        let (best_offset, best_error) = (1_000..3_000)
            .filter(|offset| offset + window < FRAMES)
            .map(|offset| {
                let error = (0..window)
                    .map(|k| {
                        let [left, right] = input[k];
                        let [got_left, got_right] =
                            [decoded[2 * (offset + k)], decoded[2 * (offset + k) + 1]];
                        (got_left - left).abs().max((got_right - right).abs())
                    })
                    .fold(0.0f32, f32::max);
                (offset, error)
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .expect("the delay window is non-empty");

        assert!(
            best_error <= 0.05,
            "the decoded waveform must track the input sine at best offset \
             {best_offset} (max deviation {best_error})"
        );
    }
}
