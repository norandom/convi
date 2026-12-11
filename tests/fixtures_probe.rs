//! Fixture integrity probe for the committed sample WebM files
//! (task 1.5; requirements.md §1.1, §2.1, §3.1).
//!
//! The four fixtures under `tests/fixtures/` are the shared inputs for both
//! conversion pipelines (design.md, File Structure Plan / Testing Strategy):
//!
//! * `opus+vp9.webm`   — VP9 video + Opus audio: the audio-and-video combo
//!   used by the WebM→MP3 happy path (§2.1) and the WebM→MP4 round trip that
//!   must preserve both streams (§3.1, §3.2);
//! * `vorbis+vp8.webm` — VP8 video + Vorbis audio: the second supported
//!   stream combination, exercising the Vorbis decode path (§1.1, §2.1);
//! * `opus-only.webm`  — audio-only: MP3 conversion succeeds, MP4 fails with
//!   a no-video error (§2.2, §3.3);
//! * `vp9-only.webm`   — video-only: MP4 conversion succeeds, MP3 fails with
//!   a no-audio error (§2.2, §3.3).
//!
//! This suite probes each file **directly with symphonia** — the same
//! dependency the demux layer will use, but independently of it: nothing here
//! imports `src/webm.rs` (which does not exist yet), so the fixtures are
//! guarded before the demux layer is built (task 2.1). For every fixture it
//! asserts the durable contract of task 1.5:
//!
//! 1. the file exists and starts with the EBML magic `0x1A45DFA3`, the
//!    start-of-stream marker of every Matroska — and therefore WebM —
//!    container;
//! 2. symphonia's format probe opens it, and it is the Matroska/WebM reader
//!    that claims the file (`format_info().short_name == "matroska"`);
//! 3. the enumerated tracks are exactly the expected stream combination,
//!    e.g. one VP9 video track plus one Opus audio track for
//!    `opus+vp9.webm`;
//! 4. the track parameters the pipelines rely on are populated: audio
//!    tracks declare a sample rate and channel count, video tracks declare
//!    pixel dimensions.
//!
//! No decoder is registered or needed: probing only exercises the format
//! reader (track and codec identification), not decoding. symphonia's
//! default codec registry ships no Opus decoder, and this probe must not
//! depend on one (the `symphonia-opus` decoder registration belongs to the
//! audio pipeline in task 3.1).

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use symphonia::core::codecs::audio::well_known::{CODEC_ID_OPUS, CODEC_ID_VORBIS};
use symphonia::core::codecs::video::well_known::{CODEC_ID_VP8, CODEC_ID_VP9};
use symphonia::core::codecs::{CodecId, CodecParameters};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Start-of-stream marker of every Matroska (and therefore WebM) file: the
/// element ID of the top-level `EBML` element, `0x1A45DFA3`.
const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Path of a fixture: `tests/fixtures/<name>` under the crate root that
/// cargo exposes to every integration test.
fn fixture_path(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// One expected stream of a fixture, as a (media type, codec) pair.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Stream {
    /// A VP9 video track (Matroska codec ID `V_VP9`).
    Vp9Video,
    /// A VP8 video track (Matroska codec ID `V_VP8`).
    Vp8Video,
    /// An Opus audio track (Matroska codec ID `A_OPUS`).
    OpusAudio,
    /// A Vorbis audio track (Matroska codec ID `A_VORBIS`).
    VorbisAudio,
}

impl Stream {
    /// The media type the stream must appear as in the container.
    fn media(self) -> TrackType {
        match self {
            Stream::Vp9Video | Stream::Vp8Video => TrackType::Video,
            Stream::OpusAudio | Stream::VorbisAudio => TrackType::Audio,
        }
    }

    /// The symphonia codec ID the track must report.
    fn codec(self) -> CodecId {
        match self {
            Stream::Vp9Video => CodecId::Video(CODEC_ID_VP9),
            Stream::Vp8Video => CodecId::Video(CODEC_ID_VP8),
            Stream::OpusAudio => CodecId::Audio(CODEC_ID_OPUS),
            Stream::VorbisAudio => CodecId::Audio(CODEC_ID_VORBIS),
        }
    }
}

/// Open `path` with symphonia's registered format readers, hinting the
/// `.webm` extension, and require the Matroska/WebM reader to claim the
/// file. Panics with a message naming the fixture on failure.
fn open_as_webm(path: &Path) -> Box<dyn FormatReader> {
    let source = File::open(path)
        .unwrap_or_else(|e| panic!("fixture {} must exist and be readable: {e}", path.display()));
    let stream = MediaSourceStream::new(Box::new(source), Default::default());

    let mut hint = Hint::new();
    hint.with_extension("webm");

    let reader = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .unwrap_or_else(|e| panic!("fixture {} must open as WebM/Matroska: {e}", path.display()));

    let info = reader.format_info();
    assert_eq!(
        info.short_name,
        "matroska",
        "fixture {} must be claimed by the Matroska/WebM format reader, got {:?}",
        path.display(),
        info.short_name
    );
    reader
}

/// The codec a track reports, or `None` when the reader could not determine
/// the codec parameters — an unusable track inside a fixture is a broken
/// fixture, so callers treat `None` as a mismatch.
fn codec_of(track: &Track) -> Option<CodecId> {
    match &track.codec_params {
        Some(CodecParameters::Audio(params)) => Some(CodecId::Audio(params.codec)),
        Some(CodecParameters::Video(params)) => Some(CodecId::Video(params.codec)),
        _ => None,
    }
}

/// A human-readable description of a track, for failure messages.
fn describe(track: &Track) -> String {
    format!(
        "{:?} track with codec {:?}",
        track.track_type(),
        codec_of(track)
    )
}

/// Assert the full fixture contract: EBML magic, opens with the
/// Matroska/WebM reader, and exactly the expected stream combination with
/// usable track parameters.
fn assert_fixture_contract(name: &str, expected: &[Stream]) {
    let path = fixture_path(name);

    // 1. The file exists and begins with the Matroska/WebM EBML magic.
    let mut magic = [0u8; 4];
    File::open(&path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .unwrap_or_else(|e| panic!("fixture {} must be readable: {e}", path.display()));
    assert_eq!(
        magic,
        EBML_MAGIC,
        "fixture {} must start with the Matroska/WebM EBML magic 0x1A45DFA3",
        path.display()
    );

    // 2. symphonia's Matroska/WebM format reader opens the container.
    let reader = open_as_webm(&path);
    let tracks = reader.tracks();

    // 3. The stream combination is exactly the expected one (order-agnostic:
    //    container track order is not part of the contract).
    let found = tracks.iter().map(describe).collect::<Vec<_>>().join(", ");
    assert_eq!(
        tracks.len(),
        expected.len(),
        "fixture {} must contain exactly {} track(s), found {}: {found}",
        path.display(),
        expected.len(),
        tracks.len()
    );
    for stream in expected {
        assert!(
            tracks
                .iter()
                .any(|track| track.track_type() == Some(stream.media())
                    && codec_of(track) == Some(stream.codec())),
            "fixture {} must contain a {:?} track with codec {:?}, found: {found}",
            path.display(),
            stream.media(),
            stream.codec()
        );
    }

    // 4. Track parameters are populated enough for the pipelines: audio
    //    tracks declare sample rate and channels, video tracks dimensions.
    for track in tracks {
        match &track.codec_params {
            Some(CodecParameters::Audio(params)) => {
                assert!(
                    params.sample_rate.is_some_and(|rate| rate > 0),
                    "fixture {} audio track {} must declare a sample rate",
                    path.display(),
                    track.id
                );
                assert!(
                    params.channels.as_ref().is_some_and(|c| c.count() > 0),
                    "fixture {} audio track {} must declare channels",
                    path.display(),
                    track.id
                );
            }
            Some(CodecParameters::Video(params)) => {
                assert!(
                    params.width.is_some_and(|w| w > 0) && params.height.is_some_and(|h| h > 0),
                    "fixture {} video track {} must declare pixel dimensions",
                    path.display(),
                    track.id
                );
            }
            other => panic!(
                "fixture {} track {} has no usable codec parameters: {other:?}",
                path.display(),
                track.id
            ),
        }
    }
}

/// `opus+vp9.webm` — the primary happy-path input for both pipelines: one
/// VP9 video track and one Opus audio track (§1.1, §2.1, §3.1).
#[test]
fn opus_vp9_fixture_is_one_vp9_video_plus_one_opus_audio() {
    assert_fixture_contract("opus+vp9.webm", &[Stream::Vp9Video, Stream::OpusAudio]);
}

/// `vorbis+vp8.webm` — the second stream combination: one VP8 video track
/// and one Vorbis audio track (§1.1, §2.1).
#[test]
fn vorbis_vp8_fixture_is_one_vp8_video_plus_one_vorbis_audio() {
    assert_fixture_contract("vorbis+vp8.webm", &[Stream::Vp8Video, Stream::VorbisAudio]);
}

/// `opus-only.webm` — audio-only input: a single Opus audio track and no
/// video track, the MP3-path input whose no-video MP4 failure task 4.2
/// asserts (§2.1, §3.3).
#[test]
fn opus_only_fixture_is_a_single_opus_audio_track() {
    assert_fixture_contract("opus-only.webm", &[Stream::OpusAudio]);
}

/// `vp9-only.webm` — video-only input: a single VP9 video track and no
/// audio track, the MP4-path input whose no-audio MP3 failure task 3.1
/// asserts (§2.2, §3.1).
#[test]
fn vp9_only_fixture_is_a_single_vp9_video_track() {
    assert_fixture_contract("vp9-only.webm", &[Stream::Vp9Video]);
}
