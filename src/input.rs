//! WebM input handling of `convi` (requirements.md §1).
//!
//! [`MediaInput`] is the converter's demux boundary (design.md,
//! "Components and Interfaces" — MediaInput service interface): it opens a
//! local file, lets symphonia's format probe claim it, and exposes the
//! audio and video streams the WebM container carries (§1.1). Opening maps
//! every failure onto the crate-wide `ConviError` vocabulary (task 1.4)
//! instead of introducing an error type of its own:
//!
//! * a missing or unreadable input — `File::open` fails, the opened handle
//!   is a directory, or reading during the probe fails — surfaces as
//!   `ConviError::Io`, folding the `io::Error` in through the `#[from]`
//!   conversion (§1.2; design.md "Error Handling" — Input row);
//! * a file no registered format reader recognizes, or one claimed by a
//!   reader other than the Matroska/WebM reader, is not a valid WebM
//!   container and surfaces as `ConviError::InvalidInput` (§1.3).
//!
//! Both variants carry a user-facing diagnostic and exit 1 in `main`, so
//! the stderr-and-non-zero-exit contract of §1.2 and §1.3 holds for either
//! kind of failure.
//!
//! Task 3.1 adds the packet-iteration seam its audio decode needs:
//! [`MediaInput::next_packet`], the minimal shape of the design's "packet
//! iterators" (File Structure Plan) — the alternative, exposing the boxed
//! format reader itself, would leak symphonia's types into every
//! pipeline. The remux (task 4.2) will read the container through the
//! same method. No decoder is registered or needed here: probing and
//! track enumeration exercise the format reader only, the same contract
//! task 1.5's probe suite (`tests/fixtures_probe.rs`) pins on the
//! committed fixtures; the codec registry is the audio pipeline's to
//! build (`audio.rs`).
//!
//! The interim blanket `allow(dead_code)` this module carried is
//! lifted by task 5.2's wiring: the whole non-test chain — `open`,
//! `audio_track`, `video_track`, `next_packet`, `reopen` — now hangs
//! off `main` via the dispatch (`convert`), so those items are live in
//! a non-test build. One slice of the §1.1 surface remains without a
//! production caller: the stream-*enumeration* API (`streams` and its
//! `MediaType`/`StreamInfo` vocabulary with the `media_type_of`/
//! `codec_of` helpers) — the pipelines reach their tracks through
//! `audio_track`/`video_track`, so full enumeration is exercised by
//! this module's unit tests alone. Those items keep narrowly scoped
//! `allow(dead_code)`s with their justification, not a module blanket.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use symphonia::core::codecs::{CodecId, CodecParameters};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;

use crate::error::ConviError;

/// A [`File`] that reports the reader's byte position through a shared
/// counter — the seam the progress UI reads while the demuxer pulls
/// packets.
///
/// `Read` and `Seek` both move the position, and symphonia's Matroska
/// reader seeks within the file (cluster index, track re-reads), so both
/// update the counter; the counter therefore always mirrors the reader's
/// actual position, front-to-back per pass.
struct CountingSource {
    inner: File,
    progress: Arc<AtomicU64>,
}

impl Read for CountingSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        // Reading at EOF must not rewind the position: the counter tracks
        // where the pass is, not how many bytes the last call moved.
        if read > 0 {
            self.progress.fetch_add(read as u64, Ordering::Relaxed);
        }
        Ok(read)
    }
}

impl Seek for CountingSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let at = self.inner.seek(pos)?;
        self.progress.store(at, Ordering::Relaxed);
        Ok(at)
    }
}

impl MediaSource for CountingSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.metadata().ok().map(|metadata| metadata.len())
    }
}

/// The media type of one input stream (§1.1): audio or video.
///
/// The converter's pipelines handle audio and video only — subtitle tracks
/// are out of scope (design.md "Out of Boundary") — so this enum has no
/// subtitle variant, and [`MediaInput::streams`] skips tracks that are
/// neither audio nor video.
///
/// Narrowly scoped (the module's task-5.2 allow lift): this vocabulary
/// serves the §1.1 stream-*enumeration* API, which the pipelines do
/// not call — they reach their tracks through `audio_track`/
/// `video_track` — so only the unit tests construct it today.
#[allow(dead_code)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum MediaType {
    /// An audio stream, e.g. Opus or Vorbis (§1.1).
    Audio,
    /// A video stream, e.g. VP8 or VP9 (§1.1).
    Video,
}

/// One discovered input stream: its media type and its codec (§1.1).
///
/// `codec` is symphonia's owned codec identifier
/// (`symphonia::core::codecs::CodecId`, an enum over the audio and video
/// codec IDs of symphonia 0.6), so callers can pattern-match the concrete
/// codec — e.g. Opus vs. Vorbis — without a second lookup.
///
/// Narrowly scoped (the module's task-5.2 allow lift): produced only by
/// the §1.1 enumeration API [`MediaInput::streams`], which the pipelines
/// do not call — only the unit tests assert the full stream listing.
#[allow(dead_code)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamInfo {
    /// Whether the stream is audio or video.
    pub(crate) media_type: MediaType,
    /// The codec symphonia identified for the stream.
    pub(crate) codec: CodecId,
}

/// An opened input, ready for stream discovery (§1.1).
///
/// Holds symphonia's format reader over the opened file, so the pipelines
/// can extend this module with packet iteration over the same reader
/// instead of re-opening the file.
pub(crate) struct MediaInput {
    /// The path this input was opened from — what [`MediaInput::reopen`]
    /// re-opens for a second packet pass (task 4.2).
    path: PathBuf,
    /// The format reader symphonia's probe selected for the container.
    reader: Box<dyn FormatReader>,
    /// The container the probe recognized — the row of the conversion
    /// matrix.
    container: Container,
    /// The input's byte size, captured at open — the progress bar's
    /// denominator.
    input_len: u64,
    /// The byte position of the read pass (the numerator), shared with
    /// [`MediaInput::bytes_consumed`]. [`MediaInput::reopen`] starts a
    /// fresh counter with the fresh reader: each pass measures itself.
    progress: Arc<AtomicU64>,
}

/// The container families the converter reads — the rows of the
/// conversion matrix. The probe decides this from the bytes alone; the
/// path's extension never does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    /// Matroska/WebM (`.webm`/`.mkv`).
    Mkv,
    /// ISO-BMFF/MP4 (`.mp4`/`.mov` family).
    Mp4,
    /// A raw MPEG audio stream (`.mp3`).
    Mp3,
}

impl MediaInput {
    /// Open `path` as a WebM container (§1.1).
    ///
    /// Opening is the full extent of this module's I/O: symphonia's
    /// format probe reads the container header and enumerates its tracks;
    /// no packet is decoded or extracted here.
    ///
    /// Failures map onto the crate's error vocabulary:
    ///
    /// * `ConviError::Io` — the file does not exist or cannot be read
    ///   (§1.2): opening it, stat-ing the opened handle, or reading during
    ///   the probe fails with an `io::Error`, which the `#[from]`
    ///   conversion folds into `Io`.
    /// * `ConviError::InvalidInput` — the file is not a valid WebM
    ///   container (§1.3): no registered format reader claims its bytes,
    ///   or a reader other than the Matroska/WebM reader does.
    pub(crate) fn open(path: &Path) -> Result<MediaInput, ConviError> {
        // A missing or permission-denied path fails here with an
        // `io::Error`, which `?` folds into `ConviError::Io` through the
        // `#[from]` conversion (§1.2; design.md "Error Handling").
        let source = File::open(path)?;

        // A directory opens successfully on Unix but can never be read as
        // a file, and the probe would only surface that as an opaque "no
        // suitable format reader" — so fail it here, as the input-access
        // failure of §1.2 it is. (`metadata` itself failing is an `Io`
        // failure the same way.) The same metadata fixes the progress
        // bar's denominator: the input's byte size.
        let metadata = source.metadata()?;
        if metadata.is_dir() {
            return Err(ConviError::Io(io::Error::new(
                io::ErrorKind::IsADirectory,
                "the input path is a directory",
            )));
        }
        let input_len = metadata.len();

        // The bytes-read counter the progress bar reads while the
        // demuxer pulls packets: the position symphonia's reader is
        // actually at, not an estimate from packet timestamps.
        let progress = Arc::new(AtomicU64::new(0));
        let counting = CountingSource {
            inner: source,
            progress: Arc::clone(&progress),
        };

        let stream = MediaSourceStream::new(Box::new(counting), Default::default());

        // Hint the WebM extension, like the fixture probe suite: WebM is
        // the only accepted input format (§1.1), so the path's actual
        // extension carries no information for the probe.
        let mut hint = Hint::new();
        hint.with_extension("webm");

        let reader = symphonia::default::get_probe()
            .probe(
                &hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| match error {
                // Reading failed while probing the container: the input
                // exists but cannot be read (§1.2).
                SymphoniaError::IoError(read) => ConviError::Io(read),
                // No registered format reader claims these bytes: the file
                // is not a valid WebM container (§1.3). The detail is the
                // probe's own account, e.g. "unsupported feature: core
                // (probe): no suitable format reader found".
                other => ConviError::InvalidInput {
                    detail: other.to_string(),
                },
            })?;

        // The probe claimed the bytes; require the reader to be one this
        // converter's matrix reads — Matroska/WebM, ISO-BMFF/MP4 or raw
        // MP3 — so no other registered format can pass as input (§1.3).
        // The container decides which conversion directions are legal;
        // the dispatcher checks that matrix.
        let short_name = reader.format_info().short_name;
        let container = match short_name {
            "matroska" => Container::Mkv,
            "isomp4" => Container::Mp4,
            "mp3" => Container::Mp3,
            other => {
                return Err(ConviError::InvalidInput {
                    detail: format!("recognized as the `{other}` container"),
                });
            }
        };

        Ok(MediaInput {
            path: path.to_path_buf(),
            reader,
            container,
            input_len,
            progress,
        })
    }

    /// The container the probe recognized the input as — the row of the
    /// conversion matrix the dispatcher checks against the output's
    /// column.
    pub(crate) fn container(&self) -> Container {
        self.container
    }

    /// The input's byte size — the progress bar's denominator.
    pub(crate) fn input_len(&self) -> u64 {
        self.input_len
    }

    /// The byte position of the current read pass: how far into the input
    /// the demuxer has actually consumed. [`MediaInput::reopen`] resets
    /// this — every pass starts at the file's front.
    pub(crate) fn bytes_consumed(&self) -> u64 {
        self.progress.load(Ordering::Relaxed)
    }

    /// The container's audio and video streams with their codecs (§1.1).
    ///
    /// One [`StreamInfo`] per audio or video track whose codec symphonia
    /// could determine. Tracks of other kinds (subtitle tracks are out of
    /// scope, design.md "Out of Boundary") and tracks without usable codec
    /// parameters are skipped: they are not streams this converter can
    /// process. The order follows the container's track order.
    ///
    /// Narrowly scoped (the module's task-5.2 allow lift): the §1.1
    /// *enumeration* view of an opened input, this converter's design
    /// contract for stream discovery — but the pipelines reach their
    /// tracks through [`MediaInput::audio_track`] /
    /// [`MediaInput::video_track`], so this method's callers today are
    /// this module's unit tests alone.
    #[allow(dead_code)]
    pub(crate) fn streams(&self) -> Vec<StreamInfo> {
        self.reader
            .tracks()
            .iter()
            .filter_map(|track| {
                Some(StreamInfo {
                    media_type: media_type_of(track)?,
                    codec: codec_of(track)?,
                })
            })
            .collect()
    }

    /// The container's tracks, as the demuxer sees them (§1.1): the
    /// full [`Track`] records — codec parameters, time base, extra
    /// data — indexed by the track ids the packets carry. Audio and
    /// video tracks are the ones the pipelines convert; the others
    /// (subtitle tracks are out of scope, design.md "Out of Boundary")
    /// stay in the list so the ids keep indexing into it, and the
    /// callers skip them.
    pub(crate) fn tracks(&self) -> Vec<Track> {
        self.reader.tracks().to_vec()
    }

    /// The container's first audio track, if it has one (§1.1).
    ///
    /// The track the MP3 pipeline decodes (task 3.1). A clone of
    /// symphonia's track record — enough state for decoder setup, and
    /// cheap: the packets themselves are still read through this module's
    /// reader, not carried in the record.
    pub(crate) fn audio_track(&self) -> Option<Track> {
        self.track_of(TrackType::Audio)
    }

    /// The container's first video track, if it has one (§1.1).
    ///
    /// The track whose packets the MP4 pipeline passes through unchanged
    /// (task 4.2).
    pub(crate) fn video_track(&self) -> Option<Track> {
        self.track_of(TrackType::Video)
    }

    /// The container's next packet, or `None` at the end of the stream.
    ///
    /// The packet-iteration seam the pipelines read the container through
    /// — the audio decode (task 3.1) and the remux (task 4.2) — over the
    /// same reader `open` probed, so no file is re-opened. A packet
    /// belongs to exactly one track (`Packet::track_id`); which packets a
    /// pipeline consumes is its choice, not this method's.
    ///
    /// Failures map onto the crate's error vocabulary, in `open`'s spirit:
    /// an `io::Error` while reading is the input-access failure of §1.2
    /// (`ConviError::Io`); every other failure — malformed container data
    /// mid-stream, an unsupported container feature, a demuxer limit
    /// tripped by a hostile stream — means the stream cannot be demuxed
    /// as it stands and surfaces as the decode failure of §5.1
    /// (`ConviError::Decode`), with symphonia's own account as the
    /// detail.
    pub(crate) fn next_packet(&mut self) -> Result<Option<Packet>, ConviError> {
        self.reader.next_packet().map_err(|error| match error {
            SymphoniaError::IoError(read) => ConviError::Io(read),
            other => ConviError::Decode {
                detail: other.to_string(),
            },
        })
    }

    /// A fresh, independent read pass over the same input file.
    ///
    /// The seam task 4.2's MP4 remux needs for its Vorbis path: the
    /// audio decode consumes the packet stream
    /// ([`AudioDecoder::decode_audio_to_pcm`](crate::audio::AudioDecoder::decode_audio_to_pcm)
    /// iterates `next_packet` to the end of the file), and the video
    /// packets of the same input still have to be remuxed afterwards.
    /// Re-opening re-probes the same bytes through the same `open`
    /// path — one demuxer instance cannot rewind, but the file is
    /// still on disk, so a second reader is the honest way to a
    /// second pass. (This is the only seam task 4.2 adds here: the
    /// packet-iteration metadata it reads — each track's timebase,
    /// the codec parameters — symphonia's `Track` records already
    /// carry.)
    ///
    /// Fails exactly like [`MediaInput::open`] would — same file, same
    /// errors (`Io` for an unreadable file, `InvalidInput` for one that
    /// stopped being a WebM container between the two passes).
    pub(crate) fn reopen(&self) -> Result<MediaInput, ConviError> {
        Self::open(&self.path)
    }

    /// The container's first track of `track_type`, if it has one (§1.1).
    ///
    /// The shared body of [`MediaInput::audio_track`] and
    /// [`MediaInput::video_track`]: a container carries at most one stream
    /// per pipeline in this converter's scope, so the first track of the
    /// type is the one.
    fn track_of(&self, track_type: TrackType) -> Option<Track> {
        self.reader
            .tracks()
            .iter()
            .find(|track| track.track_type() == Some(track_type))
            .cloned()
    }
}

/// The media type of a track, if it is one this converter handles.
///
/// `None` for subtitle tracks — out of scope (design.md "Out of
/// Boundary") — and for tracks the reader could not classify.
///
/// Narrowly scoped (the module's task-5.2 allow lift): a helper of the
/// §1.1 enumeration API ([`MediaInput::streams`]), which only the unit
/// tests call — the pipelines use `audio_track`/`video_track`.
#[allow(dead_code)]
fn media_type_of(track: &Track) -> Option<MediaType> {
    match track.track_type() {
        Some(TrackType::Audio) => Some(MediaType::Audio),
        Some(TrackType::Video) => Some(MediaType::Video),
        _ => None,
    }
}

/// The codec a track carries, if the format reader determined it.
///
/// `None` when the reader could not populate the track's codec parameters:
/// such a track is unusable, so [`MediaInput::streams`] skips it.
///
/// Narrowly scoped (the module's task-5.2 allow lift): a helper of the
/// §1.1 enumeration API ([`MediaInput::streams`]), which only the unit
/// tests call — the pipelines read codecs off their own `Track`
/// records.
#[allow(dead_code)]
fn codec_of(track: &Track) -> Option<CodecId> {
    match &track.codec_params {
        Some(CodecParameters::Audio(params)) => Some(CodecId::Audio(params.codec)),
        Some(CodecParameters::Video(params)) => Some(CodecId::Video(params.codec)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use symphonia::core::codecs::audio::well_known::{CODEC_ID_OPUS, CODEC_ID_VORBIS};
    use symphonia::core::codecs::video::well_known::{CODEC_ID_VP8, CODEC_ID_VP9};

    /// Path of a committed fixture (task 1.5) relative to the crate root:
    /// `env!("CARGO_MANIFEST_DIR")` is the only stable anchor a unit test
    /// has into the source tree.
    fn fixture_path(name: &str) -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
            .iter()
            .collect()
    }

    /// A scratch path unique to this test run, under the system temp dir.
    ///
    /// The process id separates concurrent test runs, the per-test `tag`
    /// separates the tests within one run — no new dev-dependency (e.g.
    /// `tempfile`) is needed for this; task 2.1 adds none.
    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("convi-webm-{}-{tag}", std::process::id()))
    }

    /// The `MediaInput::open` failure for `path`.
    ///
    /// `expect_err` is unavailable here — its `Ok` value must implement
    /// `Debug`, and `MediaInput` holds a format reader that does not — so
    /// this helper turns an unexpected success into the same panic an
    /// `expect` would produce.
    fn open_failure(path: &Path) -> ConviError {
        match MediaInput::open(path) {
            Ok(_) => panic!("opening {} must fail", path.display()),
            Err(error) => error,
        }
    }

    /// Assert `actual` lists exactly the expected streams, in any order:
    /// the container's track order is not part of the contract (task
    /// 1.5's probe suite asserts the same way).
    fn assert_streams(actual: Vec<StreamInfo>, expected: &[StreamInfo]) {
        assert_eq!(
            actual.len(),
            expected.len(),
            "expected exactly the streams {expected:?}, got {actual:?}"
        );
        for stream in expected {
            assert!(
                actual.contains(stream),
                "expected exactly the streams {expected:?}, got {actual:?}"
            );
        }
    }

    /// §1.1 — opening `opus+vp9.webm` discovers exactly one VP9 video
    /// stream and one Opus audio stream, and the track accessors hand out
    /// exactly those two tracks (design.md "MediaInput":
    /// `audio_track()`, `video_track()`).
    #[test]
    fn opening_opus_vp9_lists_one_vp9_video_and_one_opus_audio_stream() {
        let input = MediaInput::open(&fixture_path("opus+vp9.webm"))
            .expect("the opus+vp9 fixture must open as WebM");

        assert_streams(
            input.streams(),
            &[
                StreamInfo {
                    media_type: MediaType::Video,
                    codec: CodecId::Video(CODEC_ID_VP9),
                },
                StreamInfo {
                    media_type: MediaType::Audio,
                    codec: CodecId::Audio(CODEC_ID_OPUS),
                },
            ],
        );

        assert_eq!(
            input.audio_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Audio(CODEC_ID_OPUS)),
            "audio_track() must hand out the Opus track of the fixture"
        );
        assert_eq!(
            input.video_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Video(CODEC_ID_VP9)),
            "video_track() must hand out the VP9 track of the fixture"
        );
    }

    /// §1.1 — opening `vorbis+vp8.webm` discovers exactly one VP8 video
    /// stream and one Vorbis audio stream, and the track accessors hand
    /// out exactly those two tracks.
    #[test]
    fn opening_vorbis_vp8_lists_one_vp8_video_and_one_vorbis_audio_stream() {
        let input = MediaInput::open(&fixture_path("vorbis+vp8.webm"))
            .expect("the vorbis+vp8 fixture must open as WebM");

        assert_streams(
            input.streams(),
            &[
                StreamInfo {
                    media_type: MediaType::Video,
                    codec: CodecId::Video(CODEC_ID_VP8),
                },
                StreamInfo {
                    media_type: MediaType::Audio,
                    codec: CodecId::Audio(CODEC_ID_VORBIS),
                },
            ],
        );

        assert_eq!(
            input.audio_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Audio(CODEC_ID_VORBIS)),
            "audio_track() must hand out the Vorbis track of the fixture"
        );
        assert_eq!(
            input.video_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Video(CODEC_ID_VP8)),
            "video_track() must hand out the VP8 track of the fixture"
        );
    }

    /// §1.1 — opening audio-only `opus-only.webm` discovers a single Opus
    /// audio stream and no video stream; the MP4 pipeline's no-video
    /// failure on it (§3.3) is task 4.2's `NoVideoStream`, built on this
    /// accessor.
    #[test]
    fn opening_opus_only_lists_a_single_opus_audio_stream() {
        let input = MediaInput::open(&fixture_path("opus-only.webm"))
            .expect("the opus-only fixture must open as WebM");

        assert_streams(
            input.streams(),
            &[StreamInfo {
                media_type: MediaType::Audio,
                codec: CodecId::Audio(CODEC_ID_OPUS),
            }],
        );

        assert_eq!(
            input.audio_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Audio(CODEC_ID_OPUS)),
            "audio_track() must hand out the Opus track of the fixture"
        );
        assert!(
            input.video_track().is_none(),
            "an audio-only fixture must have no video track"
        );
    }

    /// §1.1 — opening video-only `vp9-only.webm` discovers a single VP9
    /// video stream and no audio stream; the MP3 pipeline's no-audio
    /// failure on it (§2.2) is task 3.1's `NoAudioStream`, built on this
    /// accessor.
    #[test]
    fn opening_vp9_only_lists_a_single_vp9_video_stream() {
        let input = MediaInput::open(&fixture_path("vp9-only.webm"))
            .expect("the vp9-only fixture must open as WebM");

        assert_streams(
            input.streams(),
            &[StreamInfo {
                media_type: MediaType::Video,
                codec: CodecId::Video(CODEC_ID_VP9),
            }],
        );

        assert_eq!(
            input.video_track().and_then(|track| codec_of(&track)),
            Some(CodecId::Video(CODEC_ID_VP9)),
            "video_track() must hand out the VP9 track of the fixture"
        );
        assert!(
            input.audio_track().is_none(),
            "a video-only fixture must have no audio track"
        );
    }

    /// Task 4.2 — `reopen` yields a fresh, independent read pass over
    /// the same file: the same streams are discovered from the second
    /// instance, and both instances' packet iteration is unaffected
    /// (draining one to the end leaves the other at its start). The
    /// Vorbis remux path leans on exactly this: the audio decode
    /// consumes one pass, the video remux reads the second.
    #[test]
    fn reopening_yields_a_fresh_pass_with_the_same_streams() {
        let mut input = MediaInput::open(&fixture_path("opus+vp9.webm"))
            .expect("the opus+vp9 fixture must open as WebM");

        // Drain the first pass completely, the way a whole-input
        // decode does.
        while let Some(packet) = input.next_packet().expect("packets must read") {
            let _ = packet;
        }

        let mut fresh = input.reopen().expect("the same file must re-open");
        assert_streams(
            fresh.streams(),
            &[
                StreamInfo {
                    media_type: MediaType::Video,
                    codec: CodecId::Video(CODEC_ID_VP9),
                },
                StreamInfo {
                    media_type: MediaType::Audio,
                    codec: CodecId::Audio(CODEC_ID_OPUS),
                },
            ],
        );
        assert!(
            fresh
                .next_packet()
                .expect("the fresh pass must read")
                .is_some(),
            "the reopened reader starts at the beginning, not at the drained end"
        );
    }

    /// §1.2 — a missing input file fails with `ConviError::Io`: opening it
    /// fails with an `io::Error` of kind `NotFound`, which the `#[from]`
    /// conversion folds into the `Io` variant.
    #[test]
    fn opening_a_missing_file_fails_with_io() {
        // A path whose parent does not exist cannot exist either.
        let missing = temp_path("missing-parent").join("input.webm");

        let error = open_failure(&missing);

        assert!(
            matches!(error, ConviError::Io(ref source) if source.kind() == ErrorKind::NotFound),
            "a missing input must fail with Io(NotFound), got: {error:?}"
        );
    }

    /// §1.2 — an input path that cannot be read as a file fails with
    /// `ConviError::Io`. A directory is the reliable shape of that
    /// failure: it opens on Unix but cannot be read as a file, and fails
    /// to open on Windows — `Io` either way. (The chmod-000 alternative
    /// would not hold when the tests run as root.)
    #[test]
    fn opening_a_directory_fails_with_io() {
        let directory = temp_path("as-input-directory");
        std::fs::create_dir_all(&directory).expect("the scratch directory must be creatable");

        let error = open_failure(&directory);

        // Keep the system temp dir clean whatever the assertion finds.
        let _ = std::fs::remove_dir_all(&directory);
        assert!(
            matches!(error, ConviError::Io(_)),
            "a directory as input must fail with Io, got: {error:?}"
        );
    }

    /// §1.3 — a file that exists and reads fine but is not a WebM
    /// container fails with `ConviError::InvalidInput`: symphonia's probe
    /// finds no format reader for its bytes.
    #[test]
    fn opening_a_non_webm_file_fails_with_invalid_webm() {
        let not_webm = temp_path("not-a-webm.webm");
        std::fs::write(&not_webm, b"not a webm").expect("the scratch file must be writable");

        let error = open_failure(&not_webm);

        // Keep the system temp dir clean whatever the assertion finds.
        let _ = std::fs::remove_file(&not_webm);
        assert!(
            matches!(error, ConviError::InvalidInput { .. }),
            "a non-WebM input must fail with InvalidInput, got: {error:?}"
        );
    }
}
