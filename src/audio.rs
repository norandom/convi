//! Audio decoding of `convi` (task 3.1; requirements.md §2.2, §5.1).
//!
//! [`AudioDecoder`] is the MP3 pipeline's decode stage (design.md,
//! "Components and Interfaces" — AudioDecoder): it takes an opened
//! [`MediaInput`] and decodes the container's selected audio track to PCM,
//! handing the MP3 pipeline (task 3.2) a [`PcmBuffer`]. This module's
//! contract is `decode_audio_to_pcm(&MediaInput) -> Result<PcmBuffer,
//! ConviError>` as written in the design document, with the one type
//! reality symphonia 0.6 imposes: packet iteration requires `&mut` access
//! to the format reader (`FormatReader::next_packet(&mut self)`), so the
//! parameter is `&mut MediaInput` — the same reader `MediaInput::open`
//! already holds, re-opened nowhere.
//!
//! Failure mapping (the crate-wide `ConviError` vocabulary, task 1.4):
//!
//! * an input with no audio stream fails with `ConviError::NoAudioStream`
//!   (§2.2): that error is what surfaces to the user as the "WebM without
//!   audio + MP3 requested" failure — stderr diagnostic, exit 1, and no
//!   output file, because the decode stage owns no output at all;
//! * a decode failure — malformed audio packets, a corrupted stream
//!   mid-input, an unusable audio track — fails with `ConviError::Decode`
//!   (§5.1). Failures surface instead of being skipped: a user converting
//!   a broken file is told so, not handed a gap-riddled MP3 in silence;
//! * an audio codec no registered decoder can decode fails with
//!   `ConviError::UnsupportedCodec` (§5.1), naming the codec.
//!
//! Sample format choice, documented per the design's "adapt types to
//! symphonia 0.6 realities": [`PcmBuffer`] carries **interleaved `f32`
//! samples** plus the source sample rate and channel count. Both supported
//! codecs decode to `f32` under symphonia 0.6 (the registered Opus decoder
//! produces planar `f32` buffers; symphonia's
//! `GenericAudioBufferRef::copy_to_slice_interleaved` converts any decoded
//! format to interleaved `f32`), and the follow-on stages consume exactly
//! that: task 3.2's `rubato` resampler and `rusty_mp3`'s `push_pcm_f32`
//! both take interleaved `f32`. No resampling happens here — the buffer is
//! at the **source** sample rate; task 3.2 resamples to 44.1 kHz stereo.
//!
//! Opus support (Implementation Notes, task 3.1): symphonia 0.6.1 ships no
//! Opus decoder, so the module builds a custom `CodecRegistry` —
//! symphonia's enabled defaults (Vorbis and PCM in this crate's feature
//! set) plus the pure-Rust `symphonia_opus::OpusDecoder` registered at
//! `Tier::Fallback`, leaving room for a future first-party Symphonia Opus
//! decoder to supersede it without code changes.
//!
//! The module's non-test entry point exists as of task 5.2's wiring:
//! `main` → `convert()` → `decode_audio_to_pcm`, so the whole
//! demux-and-decode chain is reachable from the binary's entry point
//! and the interim, documented `allow(dead_code)` this module carried
//! (the one `error.rs` and `input.rs` established) is lifted.

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{
    AudioCodecParameters, AudioDecoder as SymphoniaAudioDecoder, AudioDecoderOptions,
};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymphoniaError;

use symphonia_opus::OpusDecoder;

use crate::error::ConviError;
use crate::ui::Ui;
use crate::input::MediaInput;

/// The MP3 pipeline's audio decode stage (design.md, "Components and
/// Interfaces" — AudioDecoder).
///
/// A stateless unit type: decoding is one function over an opened input,
/// not a long-lived decoder object — the symphonia decoder and registry
/// instances are internal to [`AudioDecoder::decode_audio_to_pcm`] and die
/// with it.
pub(crate) struct AudioDecoder;

impl AudioDecoder {
    /// Decode the input's selected audio track to interleaved PCM at the
    /// source sample rate (task 3.1; §2.1's audio track content).
    ///
    /// The selected track is [`MediaInput::audio_track`]'s — the container's
    /// first audio track; every other track's packets are demuxed and
    /// skipped. The decoded samples accumulate interleaved into the
    /// returned [`PcmBuffer`], whose rate and channel count come from the
    /// decoded audio itself; a change of either mid-stream fails with
    /// `ConviError::Decode` rather than mixing PCM that no single sample
    /// rate could describe (§5.1).
    ///
    /// Failures map onto the crate's error vocabulary as the module docs
    /// describe: `NoAudioStream` for an input with no audio track (§2.2),
    /// `UnsupportedCodec` for a codec no registered decoder decodes
    /// (§5.1), `Decode` for everything malformed along the way (§5.1), and
    /// `Io` for input-access failures (§1.2).
    pub(crate) fn decode_audio_to_pcm(
        input: &mut MediaInput,
        ui: &mut Ui,
    ) -> Result<PcmBuffer, ConviError> {
        // §2.2 — the container's MP3-relevant stream is its audio track;
        // without one there is nothing to decode and the pipeline fails
        // before any output could exist.
        let track = input.audio_track().ok_or(ConviError::NoAudioStream)?;

        // The progress display for this pass: bytes of the input actually
        // consumed, the honest measure of a front-to-back demux.
        ui.begin_pass("decoding audio", input.input_len());

        // The demuxer fills codec parameters for every track it lists; an
        // audio track without usable ones cannot be decoded at all.
        let params = match track.codec_params {
            Some(CodecParameters::Audio(params)) => params,
            _ => {
                return Err(ConviError::Decode {
                    detail: "the audio track declares no usable codec parameters".to_owned(),
                });
            }
        };

        let mut decoder = Self::make_decoder(&params)?;

        // The interleaved samples of every decoded packet, accumulated.
        let mut samples: Vec<f32> = Vec::new();
        // (rate, channels) of the decoded audio, taken from the first
        // non-empty decoded buffer and enforced on every one after it.
        let mut spec: Option<(u32, usize)> = None;

        while let Some(packet) = input.next_packet()? {
            // The bar follows the demuxer's actual position in the file
            // (redrawing at most once per percent of the input).
            ui.set_bytes(input.bytes_consumed());

            // A packet belongs to exactly one track: only the selected
            // audio track's packets are decoded, the rest are skipped.
            if packet.track_id != track.id {
                continue;
            }

            let decoded = decoder
                .decode(&packet)
                .map_err(|error| map_symphonia_error(error, "decoding an audio packet"))?;

            // A packet can decode to zero valid frames (e.g. one fully
            // trimmed by gapless handling); it contributes no samples and
            // no specification.
            if decoded.is_empty() {
                continue;
            }

            let rate = decoded.spec().rate();
            let channels = decoded.spec().channels().count();
            match spec {
                None => spec = Some((rate, channels)),
                Some((previous_rate, previous_channels))
                    if previous_rate == rate && previous_channels == channels => {}
                Some((previous_rate, previous_channels)) => {
                    return Err(ConviError::Decode {
                        detail: format!(
                            "the audio changed mid-stream: {previous_channels} channel(s) \
                             at {previous_rate} Hz became {channels} channel(s) at {rate} Hz"
                        ),
                    });
                }
            }

            // `copy_to_slice_interleaved` takes an exactly-sized
            // destination, so grow the accumulator by this buffer's
            // sample count and copy into the tail. (The vector variant
            // resizes its destination, so it cannot accumulate across
            // packets.)
            let start = samples.len();
            samples.resize(start + decoded.samples_interleaved(), 0.0);
            decoded.copy_to_slice_interleaved(&mut samples[start..]);
        }

        let (sample_rate, channels) = match spec {
            Some(spec) => spec,
            // No audio packet carried a frame — an empty track. The buffer
            // is empty but must still describe itself: the decoder's own
            // (possibly corrected) parameters, else the track's declared
            // ones. Neither being present, the PCM would have no rate or
            // channel count to carry at all.
            None => {
                let decoder_params = decoder.codec_params();
                let rate = decoder_params.sample_rate.or(params.sample_rate);
                let channel_count = decoder_params
                    .channels
                    .as_ref()
                    .map(|channels| channels.count())
                    .or_else(|| params.channels.map(|channels| channels.count()));
                match (rate, channel_count) {
                    (Some(rate), Some(channel_count)) => (rate, channel_count),
                    _ => {
                        return Err(ConviError::Decode {
                            detail: "the audio track carries no frames and declares no \
                                     sample rate or channels"
                                .to_owned(),
                        });
                    }
                }
            }
        };

        Ok(PcmBuffer {
            samples,
            sample_rate,
            channels,
        })
    }

    /// Build the decoder for one audio track: a fresh [`CodecRegistry`]
    /// with symphonia's enabled defaults — Vorbis and PCM in this crate's
    /// feature set — plus the pure-Rust `symphonia_opus::OpusDecoder`
    /// registered at `Tier::Fallback`, then instantiate the codec's
    /// decoder from it.
    ///
    /// Symphonia 0.6.1 ships no Opus decoder, so without the registration
    /// half of this converter's supported audio codecs (Implementation
    /// Notes, task 3.1) could not decode. `Tier::Fallback` keeps a future
    /// first-party Symphonia Opus decoder in charge automatically.
    ///
    /// A codec the populated registry still cannot decode fails with
    /// `ConviError::UnsupportedCodec`, naming it (§5.1); a registered
    /// decoder refusing the track's parameters — e.g. malformed codec
    /// setup data — fails with `ConviError::Decode` (§5.1).
    fn make_decoder(
        params: &AudioCodecParameters,
    ) -> Result<Box<dyn SymphoniaAudioDecoder>, ConviError> {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);

        registry
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|error| match error {
                // No registered decoder supports the track's codec.
                SymphoniaError::Unsupported(_) => ConviError::UnsupportedCodec {
                    codec: params.codec.to_string(),
                },
                other => map_symphonia_error(other, "instantiating the audio decoder"),
            })
    }
}

/// Map a symphonia failure onto the crate's error vocabulary: an I/O
/// failure is the input-access failure of §1.2 (`ConviError::Io`); every
/// other symphonia error — malformed data, an unsupported feature, a
/// demuxer limit, a required reset — means the stream could not be
/// decoded as it stands and surfaces as the decode failure of §5.1
/// (`ConviError::Decode`), with `while` naming the stage that failed and
/// symphonia's own account as the detail.
fn map_symphonia_error(error: SymphoniaError, while_: &str) -> ConviError {
    match error {
        SymphoniaError::IoError(read) => ConviError::Io(read),
        other => ConviError::Decode {
            detail: format!("{while_}: {other}"),
        },
    }
}

/// Decoded PCM: interleaved `f32` samples at the source sample rate
/// (task 3.1's contract; see the module docs for the format choice).
///
/// The buffer a decode hands to the next pipeline stage (task 3.2):
/// resampling to 44.1 kHz stereo and MP3 encoding. Interleaved means
/// consecutive samples belong to consecutive channels of the same frame,
/// so `samples().len()` is a multiple of `channels()`. No `Debug`: a
/// multi-megabyte sample vector is noise in a test failure, and its
/// accessors say everything a failure message needs.
pub(crate) struct PcmBuffer {
    /// The interleaved samples, channel by channel within each frame.
    samples: Vec<f32>,
    /// The sample rate the track decodes at, in Hz.
    sample_rate: u32,
    /// The channel count the track decodes with.
    channels: usize,
}

impl PcmBuffer {
    /// The decoded samples, interleaved: within each frame the samples of
    /// all channels follow each other (left, right, left, right, ...).
    pub(crate) fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// The sample rate the audio decodes at, in Hz.
    pub(crate) fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The channel count the audio decodes with.
    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// Test-only constructor: a `PcmBuffer` from raw parts. Task 3.2's
    /// tests synthesize buffers no committed fixture carries — mono,
    /// 96 kHz, empty, and contract-violating (zero rate, zero channels)
    /// ones — and this module keeps the struct's fields private, so the
    /// sibling `mp3.rs` tests need this seam. `#[cfg(test)]` keeps it out
    /// of every production build; production buffers come only from a
    /// real decode ([`AudioDecoder::decode_audio_to_pcm`]).
    #[cfg(test)]
    pub(crate) fn new(samples: Vec<f32>, sample_rate: u32, channels: usize) -> Self {
        Self {
            samples,
            sample_rate,
            channels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Path of a committed fixture (task 1.5) relative to the crate root:
    /// `env!("CARGO_MANIFEST_DIR")` is the only stable anchor a unit test
    /// has into the source tree.
    fn fixture_path(name: &str) -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
            .iter()
            .collect()
    }

    /// A scratch path unique to this test run, under the system temp dir
    /// (the same scheme as the `input.rs` tests: the process id separates
    /// concurrent runs, the per-test `tag` separates the tests within one).
    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("convi-audio-{}-{tag}", std::process::id()))
    }

    /// Decode fixture `name` end to end, panicking with the error if it
    /// fails: the happy-path tests share the open-and-decode sequence.
    /// The UI is the silent one — a decode under test draws nothing.
    fn decode_fixture(name: &str) -> PcmBuffer {
        let mut input = MediaInput::open(&fixture_path(name))
            .unwrap_or_else(|error| panic!("the {name} fixture must open as WebM: {error}"));
        AudioDecoder::decode_audio_to_pcm(&mut input, &mut Ui::disabled())
            .unwrap_or_else(|error| panic!("the {name} fixture must decode: {error}"))
    }

    /// The `AudioDecoder::decode_audio_to_pcm` failure for `input`.
    ///
    /// `expect_err` is unavailable here — its `Ok` value must implement
    /// `Debug`, and `PcmBuffer` intentionally carries no `Debug` (its
    /// sample vector is noise in test output) — so this helper turns an
    /// unexpected success into the same panic an `expect` would produce.
    fn decode_failure(input: &mut MediaInput) -> ConviError {
        match AudioDecoder::decode_audio_to_pcm(input, &mut Ui::disabled()) {
            Ok(_) => panic!("decoding must fail, but produced PCM"),
            Err(error) => error,
        }
    }

    /// Task 3.1 — decoding the `opus+vp9.webm` fixture yields non-empty
    /// PCM at the source sample rate: the Opus track is 48 kHz stereo, and
    /// the decode must hand the MP3 pipeline exactly that (§2.1's audio
    /// track content; the observable completion of this task). The
    /// interleaved invariant — a whole number of frames — pins the
    /// `PcmBuffer` shape task 3.2's resampler consumes.
    #[test]
    fn decoding_opus_vp9_yields_nonempty_stereo_48khz_pcm() {
        let pcm = decode_fixture("opus+vp9.webm");

        assert_eq!(
            pcm.sample_rate(),
            48000,
            "the opus+vp9 fixture's Opus track is 48 kHz; PCM must be at the source rate"
        );
        assert_eq!(
            pcm.channels(),
            2,
            "the opus+vp9 fixture's Opus track is stereo"
        );
        assert!(
            !pcm.samples().is_empty(),
            "decoding must produce PCM, not an empty buffer"
        );
        assert_eq!(
            pcm.samples().len() % pcm.channels(),
            0,
            "interleaved samples must form whole frames"
        );
    }

    /// Task 3.1 — decoding the `vorbis+vp8.webm` fixture yields non-empty
    /// PCM at the source sample rate: the Vorbis track is 44.1 kHz stereo,
    /// decoded through symphonia's first-party Vorbis decoder. This is the
    /// second supported codec path (§1.1), proving the decoder registry
    /// serves Vorbis and Opus alike.
    #[test]
    fn decoding_vorbis_vp8_yields_nonempty_stereo_44_1khz_pcm() {
        let pcm = decode_fixture("vorbis+vp8.webm");

        assert_eq!(
            pcm.sample_rate(),
            44100,
            "the vorbis+vp8 fixture's Vorbis track is 44.1 kHz; PCM must be at the source rate"
        );
        assert_eq!(
            pcm.channels(),
            2,
            "the vorbis+vp8 fixture's Vorbis track is stereo"
        );
        assert!(
            !pcm.samples().is_empty(),
            "decoding must produce PCM, not an empty buffer"
        );
        assert_eq!(
            pcm.samples().len() % pcm.channels(),
            0,
            "interleaved samples must form whole frames"
        );
    }

    /// §2.2 — a WebM input with no audio stream fails with
    /// `ConviError::NoAudioStream` when the audio pipeline decodes it: the
    /// `vp9-only.webm` fixture carries a VP9 video track and nothing else.
    /// The failure is the MP3-requested-on-silent-input error of §2.2; no
    /// output file comes to exist because the decode stage owns no output
    /// at all — the error fires before any pipeline stage writes.
    #[test]
    fn decoding_input_without_an_audio_stream_fails_with_no_audio_stream() {
        let mut input = MediaInput::open(&fixture_path("vp9-only.webm"))
            .expect("the vp9-only fixture must open as WebM");

        let error = decode_failure(&mut input);

        assert!(
            matches!(error, ConviError::NoAudioStream),
            "a video-only input must fail the audio pipeline with NoAudioStream, got: {error:?}"
        );
    }

    /// §5.1 — a decode failure surfaces as `ConviError::Decode`. The
    /// deterministic trigger (the choice is deliberate, see below): take
    /// the audio-only `opus-only.webm` fixture and corrupt a band of bytes
    /// deep inside the stream — past the container headers `open` probes,
    /// among the clustered audio packets — by overwriting it with `0x00`.
    /// Matroska demuxing is EBML element parsing, and an all-zero byte is
    /// an invalid EBML length encoding (a length marker that never
    /// appears), so the demuxer fails on the first element header it
    /// tries to read inside the band — mid-stream, with the file itself
    /// fully readable on disk. That failure is symphonia's decode error,
    /// and it must surface as this crate's `Decode`. (A nonzero filler
    /// like `0xFF` would not do: it forms *valid* unknown elements that
    /// the demuxer silently skips, so the stream decodes as if nothing
    /// happened.)
    #[test]
    fn decoding_input_with_corrupted_audio_packets_fails_with_decode() {
        let original = std::fs::read(fixture_path("opus-only.webm"))
            .expect("the opus-only fixture must be readable");
        // A 512-byte band at ~55% depth: past every header element, over
        // several whole audio packets and their block headers.
        let band = 60_000..60_512;
        let mut corrupted = original;
        for byte in &mut corrupted[band] {
            *byte = 0x00;
        }

        let path = temp_path("corrupt-opus.webm");
        std::fs::write(&path, corrupted).expect("the scratch file must be writable");

        let mut input = MediaInput::open(&path)
            .unwrap_or_else(|error| panic!("the corrupted fixture must still open: {error}"));
        let result = AudioDecoder::decode_audio_to_pcm(&mut input, &mut Ui::disabled());

        // Keep the system temp dir clean whatever happens next — the
        // decode result is already captured, so even an unexpected success
        // (which panics below) cannot leak the scratch file.
        let _ = std::fs::remove_file(&path);

        let error = match result {
            Ok(_) => panic!("decoding the corrupted input must fail, but produced PCM"),
            Err(error) => error,
        };
        assert!(
            matches!(error, ConviError::Decode { .. }),
            "corrupted audio packets must fail with Decode, got: {error:?}"
        );
    }

    /// The `PcmBuffer` accessors expose the buffer task 3.2 needs without
    /// handing out ownership: the interleaved samples (borrowed), the
    /// source sample rate, and the channel count. This pins the interface
    /// shape so the resample/encode task compiles against a stable name.
    #[test]
    fn pcm_buffer_exposes_samples_rate_and_channels() {
        let pcm = decode_fixture("opus+vp9.webm");

        let _: &[f32] = pcm.samples();
        let _: u32 = pcm.sample_rate();
        let _: usize = pcm.channels();
    }
}
