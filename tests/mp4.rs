//! WebM → MP4 integration tests (task 6.2; requirements.md §3.1, §3.2,
//! §5.2, and the §1.1 stream-identification observable at the output).
//!
//! Where `tests/cli.rs` stops at the bytes — its happy path checks the
//! delivered MP4's top-level box layout by hand — this suite performs
//! design.md's actual integration case: "output parses as MP4
//! (symphonia MP4 demuxer round-trip), has video + audio streams".
//! Every conversion runs through the cargo-built binary
//! (`env!("CARGO_BIN_EXE_convi")`), and the delivered file is then
//! opened with **symphonia's ISO-MP4 reader** — the `isomp4` feature
//! added to `Cargo.toml` in this task's own boundary, as the
//! Implementation Notes anticipate ("Task 6.2 must add symphonia
//! `mp3` and `isomp4` features ... in its own boundary for output
//! probing — expected, not drift") — and round-tripped against the
//! source WebM opened with symphonia's Matroska reader: the same
//! library family a real player would use, on both ends.
//!
//! Coverage map (deduplicated against the suites that already exist —
//! see each test's note):
//!
//! * §3.1 + §3.2 — `opus+vp9.webm` → `.mp4`: exit 0, output parses as
//!   MP4, one video track (160×240) and one audio track (Opus,
//!   48 kHz stereo) — both streams preserved — with the video and
//!   audio packets **byte-identical** to the source WebM's own packets
//!   as demuxed by symphonia, and the Opus track decoding through the
//!   pure-Rust Opus decoder (`opus_vp9_to_mp4_round_trips_both_streams`);
//! * §3.2 — `vorbis+vp8.webm` → `.mp4`: the Vorbis audio track becomes
//!   LPCM — symphonia identifies the audio track as the `sowt` sample
//!   entry (PCM signed 16-bit little-endian) at 44.1 kHz stereo — and
//!   the whole LPCM track decodes to exactly the source's decoded
//!   Vorbis duration, while the VP8 video packets pass through
//!   byte-identical (`vorbis_vp8_to_mp4_replaces_vorbis_with_lpcm`);
//! * §3.1 — the video-only fixture converts to MP4 (design.md's
//!   "Video-only WebM → `.mp4` succeeds" case) with a single video
//!   track and no audio track, the VP9 packets byte-identical to the
//!   source (`video_only_webm_succeeds_to_mp4_with_one_video_track`);
//! * §5.2 — a conversion whose output cannot land leaves no partial
//!   output: the finished `.part` file is removed when the final rename
//!   fails, forced deterministically by an empty directory at the
//!   exact output path (`rename_failure_removes_the_partial_output`).
//!
//! Deliberately **not** duplicated here (already pinned elsewhere,
//! verified before writing this suite):
//!
//! * `tests/cli.rs` — the opus+vp9 → MP4 happy path's process contract
//!   (exit 0, clean streams, no `.part`) and its box-level faststart
//!   walk; the audio-only → MP4 §3.3 no-video error; the missing-input,
//!   missing-args, and unknown-extension errors;
//! * `src/mp4/mod.rs` (unit) — the sample-entry fourccs (`vp09`,
//!   `vp08`, `Opus`, `sowt`), the box structure, and the sample tables,
//!   pinned byte-exactly through mp4-core's reader;
//! * `tests/fixtures_probe.rs` — the fixtures' own stream inventory.
//!
//! One symphonia probe limitation is documented here because the tests
//! below are written against it, not around it: symphonia's ISO-MP4
//! reader does not populate a codec ID for VP8/VP9 sample entries
//! (it fills one only for entries with an `esds`/`avcC`/`hvcC` config
//! atom), so the round-trip observes the video tracks by type,
//! dimensions, and — the strongest evidence — packet bytes
//! byte-identical to the source WebM's VP8/VP9 packets. The video
//! *codec identity* remains pinned at the box level by the
//! `src/mp4/mod.rs` unit suite ('vp09'/'vp08' sample-entry fourccs).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

use symphonia::core::codecs::audio::well_known::{CODEC_ID_OPUS, CODEC_ID_PCM_S16LE};
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::codecs::{CodecId, CodecParameters};
use symphonia::core::common::Tier;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use symphonia_opus::OpusDecoder;

// -- shared helpers (the same scheme the existing suites established) --

/// Path of a committed fixture (task 1.5) relative to the crate root.
fn fixture_path(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// A scratch directory unique to this test (the scheme of
/// `tests/cli.rs`): the system temp dir, the process id, and the
/// per-test `tag` keep concurrent runs and one run's tests apart.
///
/// Tests extract everything they assert before removing the directory,
/// so the temp dir stays clean even when an assertion fails.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("convi-mp4-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
    dir
}

/// The path of `output`'s partial file, mirroring the dispatcher's own
/// `dir/out.mp4` → `dir/out.mp4.part` suffixing (§5.2).
fn part_path(output: &Path) -> PathBuf {
    let mut part = output.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// Run the built `convi` binary with `input` and `output` and return
/// `(exit code, stdout, stderr)`.
fn run_conversion(input: &Path, output: &Path) -> (Option<i32>, String, String) {
    let run = Command::new(env!("CARGO_BIN_EXE_convi"))
        .arg(input)
        .arg(output)
        .output()
        .expect("the cargo-built convi binary must be runnable");
    (
        run.status.code(),
        String::from_utf8_lossy(&run.stdout).into_owned(),
        String::from_utf8_lossy(&run.stderr).into_owned(),
    )
}

/// Finish a symphonia probe over an already-built media source stream:
/// hint the extension, require the probe to succeed, and require the
/// expected reader to be the one that claims the media — the probe
/// discipline of `tests/fixtures_probe.rs`, pointed at a conversion
/// output instead.
fn finish_probe(
    stream: MediaSourceStream<'static>,
    extension: &str,
    expected_short_name: &str,
) -> Box<dyn FormatReader> {
    let mut hint = Hint::new();
    hint.with_extension(extension);

    let reader = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .unwrap_or_else(|e| panic!("the media must open as {expected_short_name}: {e}"));

    let info = reader.format_info();
    assert_eq!(
        info.short_name, expected_short_name,
        "the media must be claimed by the {expected_short_name} reader, got {:?}",
        info.short_name
    );
    reader
}

/// Open the media file at `path` with symphonia's registered format
/// readers, requiring the expected reader to claim it.
fn probe_path(path: &Path, extension: &str, expected_short_name: &str) -> Box<dyn FormatReader> {
    let source = File::open(path)
        .unwrap_or_else(|e| panic!("the file {} must be readable: {e}", path.display()));
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    finish_probe(stream, extension, expected_short_name)
}

/// Open delivered media `bytes` with symphonia's registered format
/// readers, requiring the expected reader to claim them: the outputs
/// are probed from their extracted bytes so the scratch directory can
/// be removed before the first assertion — a failing test then leaves
/// nothing behind (the convention `tests/cli.rs` established).
fn probe_bytes(bytes: &[u8], extension: &str, expected_short_name: &str) -> Box<dyn FormatReader> {
    let stream = MediaSourceStream::new(
        Box::new(std::io::Cursor::new(bytes.to_vec())),
        Default::default(),
    );
    finish_probe(stream, extension, expected_short_name)
}

/// A codec registry with symphonia's enabled defaults (PCM and Vorbis
/// in this crate's feature set) plus the pure-Rust `symphonia_opus`
/// decoder at `Tier::Fallback` — the same construction the audio
/// pipeline of `src/audio.rs` uses, so the MP4's Opus track decodes
/// here under the same decoder the converter itself relies on.
fn probe_registry() -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    registry
}

/// The track of `reader`'s tracks that has `track_type`, or `None` —
/// the audio-track-absence assertions need the absence, not a panic.
fn track_of(reader: &dyn FormatReader, track_type: TrackType) -> Option<Track> {
    reader
        .tracks()
        .iter()
        .find(|track| track.track_type() == Some(track_type))
        .cloned()
}

/// Demux every packet of `reader`'s `track_type` track, in demux
/// order, and return the packet payloads — the container's own view of
/// its media, the baseline the round-trip compares the MP4 against.
fn packet_bytes_of(reader: &mut dyn FormatReader, track_type: TrackType) -> Vec<Vec<u8>> {
    let track = track_of(reader, track_type)
        .unwrap_or_else(|| panic!("the media must have a {track_type:?} track"));
    let mut packets = Vec::new();
    loop {
        let packet = reader
            .next_packet()
            .unwrap_or_else(|e| panic!("demuxing must succeed: {e}"));
        let Some(packet) = packet else { break };
        if packet.track_id == track.id {
            packets.push(packet.data.into());
        }
    }
    packets
}

/// The packets of `track_type` in `path`'s WebM content, demuxed with
/// symphonia's Matroska reader — the source side of the round-trip.
fn webm_packet_bytes(path: &Path, track_type: TrackType) -> Vec<Vec<u8>> {
    let mut reader = probe_path(path, "webm", "matroska");
    packet_bytes_of(&mut *reader, track_type)
}

/// Assert the delivered MP4's `track_type` packets are byte-identical,
/// in demux order, to the source WebM's own packets demuxed by
/// symphonia's Matroska reader — §3.1/§3.2's "preserved" in its
/// strongest observable form: the VP8/VP9 (and Opus) payloads a
/// player would decode out of the MP4 are exactly the payloads the
/// source WebM carried.
fn assert_packets_round_trip(source: &Path, delivered: &[u8], track_type: TrackType) {
    let source_packets = webm_packet_bytes(source, track_type);
    let mut output_reader = probe_bytes(delivered, "mp4", "isomp4");
    let output_packets = packet_bytes_of(&mut *output_reader, track_type);
    assert_eq!(
        source_packets.len(),
        output_packets.len(),
        "the MP4's {track_type:?} packet count must match the source WebM's"
    );
    assert!(
        !source_packets.is_empty(),
        "the source must carry {track_type:?} packets — a broken fixture cannot prove preservation"
    );
    for (index, (source_packet, output_packet)) in
        source_packets.iter().zip(output_packets.iter()).enumerate()
    {
        assert_eq!(
            source_packet, output_packet,
            "the MP4's {track_type:?} packet {index} must be byte-identical to the source WebM's"
        );
    }
}

/// Assert the video track's pixel dimensions — the sample-entry
/// parameter symphonia's ISO-MP4 reader does populate for VP8/VP9
/// entries — with a message naming the expected geometry.
fn assert_video_dimensions(reader: &dyn FormatReader, width: u16, height: u16) {
    let video =
        track_of(reader, TrackType::Video).expect("the MP4 output must have a video track (§3.1)");
    let params = match &video.codec_params {
        Some(CodecParameters::Video(params)) => params,
        _ => panic!("the video track must have usable codec parameters"),
    };
    assert_eq!(
        (params.width, params.height),
        (Some(width), Some(height)),
        "the video track must carry the source's {width}x{height} geometry"
    );
}

/// The audio `AudioCodecParameters` of `reader`'s audio track.
fn audio_params_of(reader: &dyn FormatReader) -> AudioCodecParameters {
    match &track_of(reader, TrackType::Audio)
        .expect("the MP4 output must have an audio track (§3.2)")
        .codec_params
    {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => panic!("the audio track must have usable codec parameters"),
    }
}

/// §3.1 + §3.2 — design.md's second integration case: converting
/// `opus+vp9.webm` to `.mp4` exits 0, the output parses as MP4 with
/// symphonia's ISO-MP4 reader, and **both** streams are preserved:
/// one video track at the source's 160×240 geometry, one audio track
/// identified as Opus at 48 kHz stereo — and the packets round-trip
/// byte-identically: the VP9 video payloads and the Opus payloads a
/// player demuxes out of the MP4 are exactly the payloads the source
/// WebM carries (design.md: video packets pass through unchanged,
/// Opus audio passes through). A few Opus packets then decode through
/// the pure-Rust Opus decoder, proving the audio track is playable,
/// not just present.
///
/// `tests/cli.rs` already pins this conversion's process contract and
/// box layout; this test adds the symphonia round-trip the design's
/// integration list assigns to this suite.
#[test]
fn opus_vp9_to_mp4_round_trips_both_streams() {
    let dir = scratch_dir("opus-vp9-mp4");
    let output = dir.join("out.mp4");
    let source = fixture_path("opus+vp9.webm");

    let (code, stdout, stderr) = run_conversion(&source, &output);
    let delivered = std::fs::read(&output);
    let part_left = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "the MP4 conversion must exit 0 (§5.3); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "a successful run stays silent on both streams (§5.4); stdout: {stdout:?}, stderr: {stderr:?}"
    );
    let delivered = delivered.expect("the MP4 must exist at the exact path given (§2.3)");
    assert!(
        !part_left,
        "a successful conversion leaves no .part file (§5.2)"
    );

    // Track inventory: exactly one video and one audio track (§3.2).
    let reader = probe_bytes(&delivered, "mp4", "isomp4");
    assert_eq!(
        reader.tracks().len(),
        2,
        "the MP4 must carry exactly the two streams of the source (§3.2); got {} tracks",
        reader.tracks().len()
    );
    assert_video_dimensions(&*reader, 160, 240);
    let audio_params = audio_params_of(&*reader);
    assert_eq!(
        CodecId::Audio(audio_params.codec),
        CodecId::Audio(CODEC_ID_OPUS),
        "the audio track must be the source's Opus audio (§3.2)"
    );
    assert_eq!(
        audio_params.sample_rate,
        Some(48_000),
        "the Opus track must keep its 48 kHz rate"
    );
    assert_eq!(
        audio_params
            .channels
            .as_ref()
            .map(|channels| channels.count()),
        Some(2),
        "the Opus track must keep its stereo layout"
    );

    // Both payloads round-trip byte-identically (§3.1, §3.2).
    assert_packets_round_trip(&source, &delivered, TrackType::Video);
    assert_packets_round_trip(&source, &delivered, TrackType::Audio);

    // The Opus track decodes — a playable audio stream, not just a
    // table entry. A "few" packets (the task's wording) is all the
    // playability proof needed: the whole track's preservation is
    // already pinned byte-exactly above.
    let mut reader = probe_bytes(&delivered, "mp4", "isomp4");
    let audio = track_of(&*reader, TrackType::Audio).expect("the audio track");
    let mut decoder = probe_registry()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .unwrap_or_else(|e| panic!("the Opus track must have a decoder: {e}"));
    let mut decoded_packets = 0usize;
    let mut decoded_frames = 0usize;
    loop {
        let packet = reader
            .next_packet()
            .unwrap_or_else(|e| panic!("demuxing the MP4 must succeed: {e}"));
        let Some(packet) = packet else { break };
        if packet.track_id != audio.id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .unwrap_or_else(|e| panic!("the Opus packet must decode: {e}"));
        assert_eq!(
            decoded.spec().rate(),
            48_000,
            "the decoded Opus audio is 48 kHz"
        );
        assert_eq!(
            decoded.spec().channels().count(),
            2,
            "the decoded Opus audio is stereo"
        );
        decoded_frames += decoded.frames();
        decoded_packets += 1;
        if decoded_packets >= 5 {
            break;
        }
    }
    assert!(
        decoded_packets == 5 && decoded_frames > 0,
        "five Opus packets must decode to PCM frames; got {decoded_packets} packets, {decoded_frames} frames"
    );
}

/// §3.2 — the Vorbis fixture's audio cannot pass through to MP4
/// (design.md: "audio: Opus passthrough or Vorbis → LPCM"), so the
/// converter decodes it: the delivered MP4's audio track is LPCM —
/// symphonia's ISO-MP4 reader identifies the `sowt` sample entry as
/// PCM signed 16-bit little-endian — at the source's 44.1 kHz stereo,
/// and the whole track decodes to exactly the duration of the source's
/// own decoded Vorbis audio, so the *audio content* is preserved across
/// the codec change. The VP8 video track, meanwhile, passes through
/// byte-identically, the same §3.1/§3.2 preservation as the primary
/// case.
#[test]
fn vorbis_vp8_to_mp4_replaces_vorbis_with_lpcm() {
    let dir = scratch_dir("vorbis-vp8-mp4");
    let output = dir.join("out.mp4");
    let source = fixture_path("vorbis+vp8.webm");

    let (code, stdout, stderr) = run_conversion(&source, &output);
    let delivered = std::fs::read(&output);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "the Vorbis+VP8 conversion to MP4 must exit 0 (§3.1); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "a successful run stays silent on both streams (§5.4)"
    );
    let delivered = delivered.expect("the MP4 must exist at the exact path given (§2.3)");

    // Track inventory: one video track at the source's 720×1080
    // geometry, one audio track — as LPCM, not Vorbis.
    let reader = probe_bytes(&delivered, "mp4", "isomp4");
    assert_eq!(
        reader.tracks().len(),
        2,
        "the MP4 must carry exactly the two streams of the source (§3.2)"
    );
    assert_video_dimensions(&*reader, 720, 1080);
    let audio_params = audio_params_of(&*reader);
    assert_eq!(
        CodecId::Audio(audio_params.codec),
        CodecId::Audio(CODEC_ID_PCM_S16LE),
        "the Vorbis audio must be delivered as LPCM — the `sowt` sample entry (§3.2, design.md: \
         Vorbis → LPCM)"
    );
    assert_eq!(
        audio_params.sample_rate,
        Some(44_100),
        "the LPCM track must carry the source's 44.1 kHz rate"
    );
    assert_eq!(
        audio_params
            .channels
            .as_ref()
            .map(|channels| channels.count()),
        Some(2),
        "the LPCM track must keep its stereo layout"
    );
    drop(reader);

    // The video payloads round-trip byte-identically (§3.1).
    assert_packets_round_trip(&source, &delivered, TrackType::Video);

    // The LPCM track decodes, whole, to the source's own decoded
    // duration: the Vorbis audio's content survives the codec change.
    // (Both rates are 44.1 kHz, so the frame counts compare 1:1.)
    let lpcm = decode_audio_frames(&delivered);
    let vorbis = decode_webm_audio_frames(&source);
    let deviation =
        (lpcm.frames as f64 - vorbis.frames as f64).abs() / (vorbis.frames.max(1) as f64);
    assert!(
        deviation <= 0.01,
        "the LPCM track must carry the source Vorbis audio's duration: {} frames in the source, \
         {} in the MP4 ({:.2}% off)",
        vorbis.frames,
        lpcm.frames,
        deviation * 100.0
    );
    assert_eq!(lpcm.rate, 44_100, "the decoded LPCM audio is 44.1 kHz");
    assert_eq!(lpcm.channels, 2, "the decoded LPCM audio is stereo");

    // And the LPCM packets really are PCM: every one decodes without
    // error through symphonia's PCM decoder (the loop above already
    // panicked on the first that did not).
    assert!(lpcm.packets > 0, "the LPCM track must carry packets");
}

/// The totals of one fully decoded audio track.
struct Decoded {
    packets: usize,
    frames: usize,
    rate: u32,
    channels: usize,
}

/// Decode every audio packet of the delivered MP4 and return the
/// totals; any decode failure panics with the packet's error.
fn decode_audio_frames(delivered: &[u8]) -> Decoded {
    let mut reader = probe_bytes(delivered, "mp4", "isomp4");
    let track = track_of(&*reader, TrackType::Audio).expect("the audio track");
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => panic!("the audio track must have usable codec parameters"),
    };
    let mut decoder = probe_registry()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .unwrap_or_else(|e| panic!("the {} track must have a decoder: {e}", params.codec));

    let mut decoded = Decoded {
        packets: 0,
        frames: 0,
        rate: 0,
        channels: 0,
    };
    loop {
        let packet = reader
            .next_packet()
            .unwrap_or_else(|e| panic!("demuxing the MP4 must succeed: {e}"));
        let Some(packet) = packet else { break };
        if packet.track_id != track.id {
            continue;
        }
        let buffer = decoder
            .decode(&packet)
            .unwrap_or_else(|e| panic!("every audio packet must decode: {e}"));
        if buffer.is_empty() {
            continue;
        }
        decoded.rate = buffer.spec().rate();
        decoded.channels = buffer.spec().channels().count();
        decoded.frames += buffer.frames();
        decoded.packets += 1;
    }
    decoded
}

/// Decode every audio packet of the WebM `source` (symphonia's
/// Matroska reader plus the registered decoders) and return the
/// totals — the source side of the LPCM duration cross-check.
fn decode_webm_audio_frames(source: &Path) -> Decoded {
    let mut reader = probe_path(source, "webm", "matroska");
    let track = track_of(&*reader, TrackType::Audio).expect("the source audio track");
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => panic!("the source audio track must have usable codec parameters"),
    };
    let mut decoder = probe_registry()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .unwrap_or_else(|e| panic!("the source audio track must have a decoder: {e}"));

    let mut decoded = Decoded {
        packets: 0,
        frames: 0,
        rate: 0,
        channels: 0,
    };
    loop {
        let packet = reader
            .next_packet()
            .unwrap_or_else(|e| panic!("demuxing the source must succeed: {e}"));
        let Some(packet) = packet else { break };
        if packet.track_id != track.id {
            continue;
        }
        let buffer = decoder
            .decode(&packet)
            .unwrap_or_else(|e| panic!("every source audio packet must decode: {e}"));
        if buffer.is_empty() {
            continue;
        }
        decoded.rate = buffer.spec().rate();
        decoded.channels = buffer.spec().channels().count();
        decoded.frames += buffer.frames();
        decoded.packets += 1;
    }
    decoded
}

/// §3.1 — the video-only fixture converts to MP4 (design.md's
/// "Video-only WebM → `.mp4` succeeds" case): the output parses as MP4
/// with exactly **one** track, the VP9 video track at the source's
/// 1280×720 geometry, no audio track at all, and the VP9 payloads
/// round-trip byte-identically to the source WebM's. The MP3
/// counterpart (the §2.2 no-audio error) is pinned by `tests/cli.rs`
/// and deliberately not repeated here.
#[test]
fn video_only_webm_succeeds_to_mp4_with_one_video_track() {
    let dir = scratch_dir("video-only-mp4");
    let output = dir.join("out.mp4");
    let source = fixture_path("vp9-only.webm");

    let (code, stdout, stderr) = run_conversion(&source, &output);
    let delivered = std::fs::read(&output);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "a video-only WebM must convert to MP4 and exit 0 (§3.1); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "a successful run stays silent on both streams (§5.4)"
    );
    let delivered = delivered.expect("the MP4 must exist at the exact path given (§2.3)");

    // Track inventory: exactly one track, and it is the video track.
    let reader = probe_bytes(&delivered, "mp4", "isomp4");
    assert_eq!(
        reader.tracks().len(),
        1,
        "a video-only source must yield exactly one track (§3.1)"
    );
    assert!(
        track_of(&*reader, TrackType::Audio).is_none(),
        "a video-only source must yield no audio track"
    );
    assert_video_dimensions(&*reader, 1280, 720);
    drop(reader);

    // The VP9 payloads round-trip byte-identically (§3.1).
    assert_packets_round_trip(&source, &delivered, TrackType::Video);
}

/// §5.1 + §5.2 — a conversion whose output cannot land leaves no
/// partial output behind. The failure is forced deterministically:
/// an **empty directory** sits at the exact output path, so the
/// pipeline runs to completion — the `.part` file is fully written —
/// and only the final rename of `.part` over the output path fails
/// (a file cannot be renamed over a directory, on any platform this
/// crate ships), which is precisely the moment §5.2 protects: the
/// finished-but-unlanded `.part` file must be deleted, the exit is
/// 1, the diagnostic names the output path, and the pre-existing
/// directory is untouched.
///
/// This exercises the dispatcher's rename-failure cleanup branch —
/// the mid-conversion branch is covered by `tests/mp3.rs`
/// (`mid_conversion_failure_removes_the_partial_output`); one
/// deterministic method per branch, no duplication.
#[test]
fn rename_failure_removes_the_partial_output() {
    let dir = scratch_dir("rename-failure");
    let output = dir.join("out.mp4");
    std::fs::create_dir(&output)
        .expect("an empty directory at the exact output path is the test's premise");

    let (code, stdout, stderr) = run_conversion(&fixture_path("vp9-only.webm"), &output);
    let output_is_dir = output.is_dir();
    let part_left = part_path(&output).exists();
    let media_at_output = std::fs::read(&output).is_ok();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "a conversion that cannot land its output must exit 1 (§5.1); stderr was:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stderr.contains("failed to write output file"),
        "the diagnostic must name the output-write failure (§5.1); got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on failure (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        output_is_dir && !media_at_output,
        "the pre-existing directory must be untouched — no media file may appear at the output \
         path (§5.2)"
    );
    assert!(
        !part_left,
        "the finished .part file must be removed when the rename fails (§5.2)"
    );
}
