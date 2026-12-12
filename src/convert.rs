//! Converter dispatch of `convi` (task 5.1; requirements.md §2.3, §4.2,
//! §4.3, §5.2; design.md — the "Converter dispatch" row of "Components
//! and Interfaces", the dispatch and atomic-write steps of "System
//! Flows", the Output row of "Error Handling").
//!
//! [`convert`] is the orchestration seam between the CLI and the
//! pipelines: it infers the target format from the output path's
//! extension ([`Target`], §4.2), opens the input, runs exactly one
//! pipeline — MP3 through
//! [`AudioDecoder`](crate::audio::AudioDecoder) +
//! [`Mp3Encoder`](crate::mp3::Mp3Encoder), MP4 through
//! [`mp4::remux`](crate::mp4::remux) — and writes the result through the
//! shared atomic-output pattern every target uses (§2.3, §5.2):
//!
//! 1. the format check happens **first**, before the input is so much
//!    as opened: an output extension outside `.mp3`/`.mp4` is a usage
//!    error (§4.3), and the input is never read on that path;
//! 2. the conversion writes a sibling `<output>.part` file (created
//!    with truncation, so a `.part` left behind by an earlier crashed
//!    run is reclaimed, not appended to);
//! 3. success renames `.part` over the output path — creating or
//!    overwriting the exact path the user gave (§2.3; see
//!    [`rename_into_place`] for the cross-platform replace);
//! 4. any failure — pipeline or rename — deletes the `.part` file
//!    best-effort and surfaces the original error, so a failed run
//!    never leaves a partial media file behind (§5.2).
//!
//! # Usage vs. conversion: why `ConvertError` is not a `ConviError` variant
//!
//! requirements.md splits the failure contract in two: usage errors
//! (§4.3: an output extension naming no supported format — clap's
//! usage-error exit code, 2) and conversion failures (§5.1: everything
//! after the invocation is well-formed, exit code 1). The crate-wide
//! [`ConviError`](crate::error::ConviError) vocabulary (task 1.4) is the
//! *conversion* vocabulary and has no usage variant — task 1.4's rule
//! is to add none — so this module carries the distinction in its own
//! dispatch-layer result type, [`ConvertError`]: [`Usage`](ConvertError::Usage)
//! (exit-2 semantics, `detail` naming the offending extension) or
//! [`Conversion`](ConvertError::Conversion) (exit-1 semantics,
//! transparently wrapping the `ConviError`).
//! Task 5.2 wires `main` over this: it maps
//! [`ConvertError::exit_code`] to the process exit status and prints
//! the `Display` diagnostic on stderr.
//!
//! # Where `Target` lives
//!
//! design.md sketches `enum Target { Mp3, Mp4 }` beside the CLI
//! contract, but the dispatch is what consumes it — the CLI hands over
//! raw paths — so the enum lives here and `cli.rs` stays untouched;
//! task 5.2 passes the parsed output path straight to [`convert`].
//!
//! Task 5.2 wired `main` over this module: `run` calls [`convert`] with
//! the parsed paths, so every item below is reachable from the entry
//! point in a non-test build, and the interim module-level
//! `allow(dead_code)` this module carried while the dispatch had no
//! caller is lifted.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::audio::AudioDecoder;
use crate::error::ConviError;
use crate::mp3::Mp3Encoder;
use crate::mp4;
use crate::mkv;
use crate::ogg;
use crate::ui::Ui;
use crate::input::{Container, MediaInput};

/// The format one conversion produces (§4.2): from the output extension.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// An MP3 audio file: the input's audio track decoded to PCM,
    /// resampled, and encoded (§2.1).
    Mp3,
    /// An MP4 video file: the WebM/Matroska input remuxed — video passed
    /// through, audio preserved (§3.1, §3.2).
    Mp4,
    /// An Ogg Vorbis audio file: the input's audio track decoded to PCM
    /// and encoded (VBR ~160 kbps at `-q5`).
    Ogg,
    /// A Matroska video file: the input remuxed — video and audio passed
    /// through into the Matroska container.
    Mkv,
}

/// The conversion matrix: which (container, target) pairs the converter
/// runs, and the error for the pairs it refuses. MP3 and MP4 inputs can
/// become audio outputs (their audio decodes); MP4 and WebM inputs can
/// become MKV (their samples pass through); the MP4 remux stays
/// WebM-only, and a raw-MP3 input has nothing a video container could
/// carry.
fn matrix_check(container: Container, target: Target) -> Result<(), ConviError> {
    let refuse = |codec: String| ConviError::UnsupportedCodec { codec };
    match (container, target) {
        // A WebM/Matroska input feeds every target: the two original
        // pipelines plus the Ogg encode and the Matroska rewrite.
        (Container::Mkv, Target::Mp3 | Target::Mp4 | Target::Ogg | Target::Mkv) => Ok(()),
        // An MP4 input's audio decodes, and its samples remux into
        // Matroska; writing it back as MP4 has nothing to convert.
        (Container::Mp4, Target::Mp3 | Target::Ogg | Target::Mkv) => Ok(()),
        (Container::Mp4, Target::Mp4) => Err(refuse(
            "the input is already MP4; the MP4 pipeline reads WebM inputs".to_owned(),
        )),
        // A raw MP3 input's audio decodes into Ogg; it carries no video
        // and no samples worth re-wrapping.
        (Container::Mp3, Target::Ogg) => Ok(()),
        (Container::Mp3, Target::Mp3) => Err(refuse(
            "the input is already MP3; the MP3 pipeline reads WebM or MP4 inputs".to_owned(),
        )),
        (Container::Mp3, Target::Mp4 | Target::Mkv) => Err(refuse(
            "an MP3 input carries audio only; a video container needs a WebM or MP4 \
             input"
                .to_owned(),
        )),
    }
}

impl Target {
    /// Infer the target format from the output path's extension (§4.2).
    ///
    /// `.mp3` maps to [`Target::Mp3`], `.mp4` to [`Target::Mp4`], `.ogg`
    /// to [`Target::Ogg`] and `.mkv` to [`Target::Mkv`], case-
    /// insensitively — the extension names a format, not a filename to
    /// preserve, and `out.MP3` converts like `out.mp3`. Every other
    /// shape is the usage error of §4.3, returned as
    /// [`ConvertError::Usage`] with a `detail` naming what was found:
    /// an unknown extension (e.g. `.xyz`, or `.bak` after
    /// `out.mp3.bak`) or the absence of one (`out` — and the dotfile
    /// `.mp3`, which `Path` semantics treat as an extension-less file
    /// name, plus the empty extension of `out.`).
    pub(crate) fn from_output_path(output: &Path) -> Result<Target, ConvertError> {
        // A dotfile (`.mp3`) has no extension under `Path` semantics,
        // and a trailing dot (`out.`) an empty one; both count as "no
        // usable extension" for the §4.3 diagnostic.
        let extension = output
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .filter(|extension| !extension.is_empty());

        let Some(extension) = extension else {
            return Err(ConvertError::Usage {
                detail: "the output file has no file extension; the output \
                         file extension must be `.mp3`, `.mp4`, `.ogg` or `.mkv`"
                    .to_owned(),
            });
        };

        match extension.to_ascii_lowercase().as_str() {
            "mp3" => Ok(Target::Mp3),
            "mp4" => Ok(Target::Mp4),
            "ogg" => Ok(Target::Ogg),
            "mkv" => Ok(Target::Mkv),
            _ => Err(ConvertError::Usage {
                detail: format!(
                    "unsupported output file extension `.{extension}`; the output \
                     file extension must be `.mp3`, `.mp4`, `.ogg` or `.mkv`"
                ),
            }),
        }
    }
}

/// The result of one conversion attempt: the dispatch-layer distinction
/// task 5.2 maps onto the process exit codes (§4.3 vs. §5.1).
///
/// This is a local type, deliberately **not** a `ConviError` variant:
/// `ConviError` is the conversion vocabulary (task 1.4's rule is to add
/// no variants), while a usage error is a different failure *class* —
/// the invocation is malformed before any conversion work exists —
/// and clap's exit code 2 (§4.5) belongs to it, not to
/// [`ConviError::FAILURE_EXIT_CODE`](crate::error::ConviError::FAILURE_EXIT_CODE)'s 1.
#[derive(Debug, Error)]
pub(crate) enum ConvertError {
    /// The output path's extension names no supported format (§4.3):
    /// usage-error semantics — exit code 2, input never read. `detail`
    /// is the full user-facing diagnostic, naming the offending
    /// extension or its absence.
    #[error("{detail}")]
    Usage {
        /// The user-facing diagnostic (single line, actionable, in the
        /// style of the `ConviError` messages).
        detail: String,
    },

    /// The conversion itself failed (§5.1): runtime-error semantics —
    /// exit code 1. Wraps the pipeline's `ConviError` transparently
    /// (`Display` and `exit_code` delegate to it).
    #[error(transparent)]
    Conversion(#[from] ConviError),
}

impl ConvertError {
    /// The exit code usage errors carry (§4.3 read with §4.5 and
    /// design.md "CLI"): clap's usage-error code, which task 5.2
    /// reports for [`Usage`](Self::Usage).
    pub const USAGE_EXIT_CODE: i32 = 2;

    /// The exit code this failure reports (the seam task 5.2 wires into
    /// `main`): [`Usage`](Self::Usage) → [`USAGE_EXIT_CODE`] (2);
    /// [`Conversion`](Self::Conversion) → the wrapped `ConviError`'s
    /// failure code (1).
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Usage { .. } => Self::USAGE_EXIT_CODE,
            Self::Conversion(error) => error.exit_code(),
        }
    }
}

/// Convert `input` into `output` (design.md, "Converter dispatch":
/// `convert(input, output)`), routing by the output extension (§4.2).
///
/// The design's signature ends in `Result<(), ConviError>`; the actual
/// result is the dispatch-layer [`ConvertError`], which keeps the
/// usage-vs-conversion distinction (§4.3 vs. §5.1) that `ConviError`
/// deliberately does not carry — see the type's docs.
///
/// The order of operations is the contract: the extension is validated
/// **before** the input is opened, so an unsupported extension fails
/// with [`Usage`](ConvertError::Usage) without any input read (§4.3);
/// only then does [`MediaInput::open`] surface the input failures of
/// §1.2/§1.3, and only then is any output file created.
///
/// The output lands through the atomic-write pattern of the module
/// docs (§2.3, §5.2): the pipeline writes `<output>.part`, success
/// renames it over `output`, and any failure deletes the partial file
/// (best-effort — a failing deletion never masks the original error)
/// and returns it.
pub(crate) fn convert(input: &Path, output: &Path) -> Result<(), ConvertError> {
    // §4.2/§4.3 — the format comes from the output extension alone, and
    // it is checked before anything else: an unsupported extension fails
    // as a usage error without the input being opened, let alone read
    // (§4.3 — the unit test pins this by passing a nonexistent input).
    let target = Target::from_output_path(output)?;

    // The terminal progress UI: active only when stderr is a terminal,
    // fully silent otherwise, and drawing to stderr only — stdout keeps
    // its §5.4 cleanliness in every mode.
    let mut ui = Ui::detect();
    ui.stage(&format!("opening {}", input.display()));

    // §1.2/§1.3 — only a well-formed invocation pays for the input:
    // missing/unreadable input surfaces as `Io`, an unrecognized
    // container as `InvalidInput` (both `Conversion`, exit 1).
    let mut media = MediaInput::open(input)?;

    // The conversion matrix: the probed container against the output
    // target. A pair the matrix refuses is a conversion failure (the
    // container is only knowable after opening — a usage error cannot
    // see it), with a diagnostic that says which inputs the target
    // accepts.
    matrix_check(media.container(), target)?;

    // The atomic-write pattern (§2.3, §5.2): the pipeline writes the
    // sibling `.part` file, success renames it into place, and failure
    // deletes it.
    let part = part_path(output);
    match write_part(target, &mut media, &mut ui, &part) {
        Ok(()) => match rename_into_place(&part, output) {
            Ok(()) => {
                // The one success line convi prints, and only to a
                // terminal: what was written and how big it is.
                let size = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
                ui.finish_line(&format!(
                    "✓ {} → {} ({})",
                    input.display(),
                    output.display(),
                    human_size(size)
                ));
                Ok(())
            },
            // A rename that cannot land leaves the finished `.part`
            // file behind — the same §5.2 leak a failed conversion
            // would leave — so clean it up the same way, best-effort;
            // the rename error is what the user sees either way.
            Err(rename) => {
                let _ = std::fs::remove_file(&part);
                Err(ConvertError::Conversion(rename))
            }
        },
        Err(conversion) => {
            // §5.2 — delete the partial output, best-effort: a failing
            // deletion must not mask the conversion error the user
            // needs (the partial file is tagged `.part`, so even a
            // surviving leftover cannot pass for the output the user
            // asked for).
            let _ = std::fs::remove_file(&part);
            Err(ConvertError::Conversion(conversion))
        }
    }
}

/// The path of `output`'s partial file: the whole path with `.part`
/// appended — a sibling in the same directory, so the final rename
/// stays on one filesystem and is atomic.
///
/// Built by appending the suffix to the path as given (not by
/// `PathBuf::with_extension`, which would rewrite the user's own
/// extension): `dir/out.mp3` → `dir/out.mp3.part`.
fn part_path(output: &Path) -> PathBuf {
    // `output` always carries a validated `.mp3`/`.mp4` extension by
    // the time this runs, but the suffix is appended to the path as
    // given regardless — `with_extension` would rewrite the user's own
    // extension instead of suffixing the whole name.
    let mut part = output.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// Run the target's pipeline into the `part` file (§2.1 / §3.1).
///
/// The partial file is created first (truncating any leftover from an
/// earlier crashed run), the pipeline writes into it — MP3 decodes to
/// PCM and encodes (§2.1), MP4 remuxes (§3.1, §3.2) — and the writer is
/// flushed before success is reported, so the rename that follows lands
/// a complete file.
///
/// Failures are the pipelines' own, unchanged (`NoAudioStream` /
/// `NoVideoStream`, `Io` for mid-stream writer failures — the
/// pipelines' pinned mapping, which the dispatcher does not remap);
/// the two file-lifecycle failures of this function itself — creating
/// the partial file, and flushing it — surface as
/// [`ConviError::OutputWrite`] naming the partial file. The cleanup of
/// the partial file on failure belongs to the caller ([`convert`]),
/// which owns the file's lifecycle.
fn write_part(
    target: Target,
    input: &mut MediaInput,
    ui: &mut Ui,
    part: &Path,
) -> Result<(), ConviError> {
    // The dispatcher's output-file lifecycle begins here; a part file
    // that cannot even be created is an output-write failure naming
    // it (§5.1) — and nothing partial exists yet, so the caller's
    // best-effort cleanup finds no file and stays a no-op.
    let mut writer = File::create(part).map_err(|source| ConviError::OutputWrite {
        path: part.to_path_buf(),
        source,
    })?;

    let pipeline = match target {
        Target::Mp3 | Target::Ogg => {
            // §2.1 — the whole audio track decodes to PCM first, then
            // encodes to the writer (the decode consumes the input's
            // packet stream, which no later stage of this pipeline
            // needs).
            let pcm = AudioDecoder::decode_audio_to_pcm(input, ui)?;
            match target {
                Target::Mp3 => Mp3Encoder::encode_mp3(&pcm, &mut writer, ui),
                Target::Ogg => ogg::encode_ogg(&pcm, &mut writer, ui),
                // The match arm's own pair is the only other inhabitant.
                _ => unreachable!("the arm above covers every audio target"),
            }
        }
        Target::Mp4 => {
            // §3.1, §3.2 — the remux drives the muxer itself, from the
            // input's packets straight into the writer.
            mp4::remux(input, &mut writer, ui)
        }
        Target::Mkv => {
            // The Matroska remux: video and audio pass through into the
            // new container (MP4 inputs' sample-entry data is
            // translated, Matroska inputs' carries over as-is).
            mkv::remux(input, &mut writer, ui)
        }
    };

    // Only after the pipeline succeeded does the writer flush — `File`
    // is unbuffered, so this is contract discipline, not buffering —
    // and only its own failure is an `OutputWrite`; a pipeline failure
    // short-circuits past it unchanged.
    pipeline.and_then(|()| {
        writer.flush().map_err(|source| ConviError::OutputWrite {
            path: part.to_path_buf(),
            source,
        })
    })
}

/// The human-facing size of the finished output in the success line:
/// MiB above a mebibyte, KiB below it.
fn human_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

/// Rename the finished `part` file over `output` (§2.3: creating or
/// overwriting the exact path given).
///
/// Cross-platform behavior: `std::fs::rename` already replaces an
/// existing destination **file** on both platforms this crate ships —
/// atomically on Unix, and on Windows through its `MoveFileExW` +
/// `MOVEFILE_REPLACE_EXISTING` implementation — so the first attempt
/// is the whole story in the normal case. The `AlreadyExists` retry
/// below is a defensive fallback, not a necessity: should some
/// platform or filesystem edge still refuse the in-place replace with
/// an `AlreadyExists`-kind error, the existing output is removed and
/// the rename retried once (the replace is not atomic in that window,
/// which the single-process CLI of this design accepts — nothing else
/// writes the output). Only that specific failure shape triggers the
/// removal: any other rename failure (a missing `part`, a cross-device
/// move, permissions, an output path that is a directory) leaves the
/// existing output untouched. If the removal or the retry fails, the
/// *original* rename error is surfaced — cleanup must not mask it.
fn rename_into_place(part: &Path, output: &Path) -> Result<(), ConviError> {
    let rename = std::fs::rename(part, output);

    match rename {
        // The normal landing: `std::fs::rename` replaces an existing
        // destination file on Unix (atomically) and on Windows
        // (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`) alike.
        Ok(()) => Ok(()),
        // The defensive fallback (see the function docs): a platform
        // or filesystem edge that still refuses the in-place replace
        // reports an `AlreadyExists`-kind error. Clear the destination
        // and retry once; any failure of that removal or retry
        // surfaces the *original* rename error, so cleanup noise can
        // never mask what actually went wrong.
        Err(original) if original.kind() == io::ErrorKind::AlreadyExists => {
            match std::fs::remove_file(output).and_then(|()| std::fs::rename(part, output)) {
                Ok(()) => Ok(()),
                Err(_) => Err(ConviError::OutputWrite {
                    path: output.to_path_buf(),
                    source: original,
                }),
            }
        }
        // Any other failure (missing `part`, cross-device move,
        // permissions, output path a directory): the existing output,
        // if any, is left untouched, and the error names the output
        // path (§5.1, §5.2).
        Err(other) => Err(ConviError::OutputWrite {
            path: output.to_path_buf(),
            source: other,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::ErrorKind;
    use std::path::PathBuf;

    /// Path of a committed fixture (task 1.5) relative to the crate
    /// root: `env!("CARGO_MANIFEST_DIR")` is the only stable anchor a
    /// unit test has into the source tree.
    fn fixture_path(name: &str) -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
            .iter()
            .collect()
    }

    /// A scratch directory unique to this test: the system temp dir,
    /// the process id, and the per-test `tag` keep concurrent runs and
    /// the tests of one run apart — no new dev-dependency (e.g.
    /// `tempfile`) is needed for this; task 5.1 adds none.
    ///
    /// Tests extract everything they assert before removing the
    /// directory, so the temp dir stays clean even when an assertion
    /// fails.
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("convi-convert-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
        dir
    }

    /// Assert `bytes` is an MP3 stream of the shape this converter's
    /// pipeline writes (design.md, Technology Stack: MPEG-1 Layer III,
    /// CBR 192 kbps, 44.1 kHz, stereo): the frame sync at offset 0,
    /// the design's pinned header bits, and the next frame's sync
    /// sitting exactly where the first frame's computed length says
    /// it must.
    ///
    /// The full frame-by-frame contract is `mp3.rs`'s own test suite's
    /// to pin (its header walk, its LAME-tag check, its decoder round
    /// trip); this dispatch-level check proves the output file carries
    /// a real encoded MP3, not a stub.
    fn assert_mp3_stream(bytes: &[u8]) {
        assert!(
            bytes.len() >= 8,
            "an MP3 output must hold at least a frame header and a sync word; got {} bytes",
            bytes.len()
        );
        assert_eq!(
            bytes[0], 0xFF,
            "an MP3 stream starts with the 0xFF sync byte"
        );
        assert_eq!(
            bytes[1] & 0xFE,
            0xFA,
            "frame 0 must carry the MPEG-1 Layer III sync bits (0b111_11_01_x); got {:#04x}",
            bytes[1]
        );
        // The design's CBR 192 kbps is bitrate index 11 of the MPEG-1
        // Layer III table; 44.1 kHz is sample-rate bits 00; channel
        // mode 0/1 is stereo/joint stereo.
        assert_eq!(
            bytes[2] >> 4,
            11,
            "frame 0 must carry the design's CBR 192 kbps (bitrate index 11)"
        );
        assert_eq!(
            (bytes[2] >> 2) & 0x3,
            0,
            "frame 0 must carry the pipeline's 44.1 kHz sample-rate bits"
        );
        assert!(
            bytes[3] >> 6 <= 1,
            "frame 0 must be stereo or joint stereo; got mode {}",
            bytes[3] >> 6
        );
        // Layer III frame length: 144 × bitrate / sample rate + padding
        // — 626 (+padding) bytes at 192 kbps, 44.1 kHz. The next frame's
        // sync must sit exactly there.
        let padding = ((bytes[2] >> 1) & 0x1) as usize;
        let frame_len = 144 * 192 * 1000 / 44_100 + padding;
        assert!(
            bytes.len() >= frame_len + 2,
            "the output must hold more than its first frame; got {} bytes",
            bytes.len()
        );
        assert_eq!(
            bytes[frame_len], 0xFF,
            "frame 1's sync byte must sit exactly at frame 0's computed end ({frame_len})"
        );
        assert_eq!(
            bytes[frame_len + 1] & 0xFE,
            0xFA,
            "frame 1 must carry the MPEG-1 Layer III sync bits too"
        );
    }

    /// Assert `bytes` is the progressive faststart MP4 this converter's
    /// muxer writes (task 4.2's decisions: `ftyp` → `moov` → `mdat`):
    /// every top-level box's declared size spans exactly its bytes, the
    /// boxes tile the file with nothing before, between, or after, and
    /// the sequence is the faststart order.
    ///
    /// The full box-tree contract is `mp4`'s own test suite's to pin;
    /// this dispatch-level check proves the output file carries a real
    /// MP4, not a stub.
    fn assert_faststart_mp4(bytes: &[u8]) {
        assert!(
            bytes.len() >= 8,
            "an MP4 output must hold at least one box header; got {} bytes",
            bytes.len()
        );
        let mut offset = 0;
        let mut kinds = Vec::new();
        while offset < bytes.len() {
            assert!(
                bytes.len() - offset >= 8,
                "truncated box header at byte {offset}"
            );
            let size = u32::from_be_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]) as usize;
            let kind = [
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ];
            assert!(
                size >= 8,
                "box {kind:?} at byte {offset} declares a size below its own header"
            );
            assert!(
                offset + size <= bytes.len(),
                "box {kind:?} at byte {offset} runs past the end of the file"
            );
            kinds.push(kind);
            offset += size;
        }
        assert_eq!(offset, bytes.len(), "the boxes must tile the file exactly");
        assert_eq!(
            kinds,
            [*b"ftyp", *b"moov", *b"mdat"],
            "the top-level boxes must be the faststart order ftyp, moov, mdat"
        );
    }

    /// (a) §2.1 + §2.3 — the dispatch routes `opus+vp9.webm` with an
    /// `.mp3` output through the MP3 pipeline: the call succeeds, the
    /// exact output path holds a valid MP3 stream, and no `.part` file
    /// remains.
    #[test]
    fn converting_to_mp3_writes_a_valid_mp3_and_leaves_no_part_file() {
        let dir = scratch_dir("mp3-happy");
        let output = dir.join("out.mp3");

        let result = convert(&fixture_path("opus+vp9.webm"), &output);
        let bytes = std::fs::read(&output);
        let part_left = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        result.expect("converting the opus+vp9 fixture to MP3 must succeed (§2.1)");
        let bytes = bytes.expect("the output file must exist at the exact path given (§2.3)");
        assert_mp3_stream(&bytes);
        assert!(
            !part_left,
            "a successful conversion must leave no .part file behind (§5.2)"
        );
    }

    /// (b) §3.1 + §2.3 — the dispatch routes the same fixture with an
    /// `.mp4` output through the MP4 pipeline: the call succeeds, the
    /// exact output path holds a parseable faststart MP4, and no
    /// `.part` file remains.
    #[test]
    fn converting_to_mp4_writes_a_faststart_mp4_and_leaves_no_part_file() {
        let dir = scratch_dir("mp4-happy");
        let output = dir.join("out.mp4");

        let result = convert(&fixture_path("opus+vp9.webm"), &output);
        let bytes = std::fs::read(&output);
        let part_left = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        result.expect("converting the opus+vp9 fixture to MP4 must succeed (§3.1)");
        let bytes = bytes.expect("the output file must exist at the exact path given (§2.3)");
        assert_faststart_mp4(&bytes);
        assert!(
            !part_left,
            "a successful conversion must leave no .part file behind (§5.2)"
        );
    }

    /// (c) §4.3 — an output extension outside `.mp3`/`.mp4` is a usage
    /// error, reported **before the input is read**: the input path
    /// here does not exist, so an input read would surface as
    /// `Conversion(ConviError::Io)` — the error being `Usage` proves
    /// the dispatch checked the extension first. The diagnostic names
    /// the unknown extension and the supported ones, and nothing is
    /// created anywhere.
    #[test]
    fn unknown_output_extension_fails_with_usage_before_the_input_is_read() {
        let dir = scratch_dir("unknown-ext");
        let output = dir.join("out.xyz");
        let missing_input = dir.join("no-such-input.webm");
        assert!(
            !missing_input.exists(),
            "the test's premise: the input path does not exist, so reading it would fail with Io"
        );

        let error = convert(&missing_input, &output)
            .expect_err("an unknown output extension must fail the call");

        let detail = match &error {
            ConvertError::Usage { detail } => detail.clone(),
            other => panic!(
                "the dispatch must report Usage without reading the input (§4.3), got: {other:?}"
            ),
        };
        let output_exists = output.exists();
        let part_exists = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            detail.contains(".xyz"),
            "the diagnostic must name the unknown extension `.xyz`; got: {detail}"
        );
        assert!(
            detail.contains(".mp3") && detail.contains(".mp4"),
            "the diagnostic must name the supported extensions `.mp3` and `.mp4`; got: {detail}"
        );
        assert_eq!(
            error.to_string(),
            detail,
            "the user-facing diagnostic is the Usage detail verbatim (task 5.2 prints it)"
        );
        assert!(!output_exists, "a usage error must create no output file");
        assert!(
            !part_exists,
            "a usage error must create no .part file either"
        );
    }

    /// (d) §1.2 + §5.2 — a conversion that fails (here: an input that
    /// does not exist, surfacing as the pipelines' `Io` wrapped as
    /// `Conversion`) leaves neither the output file nor a `.part` file
    /// behind.
    #[test]
    fn a_failed_conversion_leaves_neither_output_nor_part_file() {
        let dir = scratch_dir("missing-input");
        let output = dir.join("out.mp3");
        let missing_input = dir.join("missing.webm");

        let error =
            convert(&missing_input, &output).expect_err("a missing input must fail the conversion");

        let output_exists = output.exists();
        let part_exists = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(
                error,
                ConvertError::Conversion(ConviError::Io(ref source)) if source.kind() == ErrorKind::NotFound
            ),
            "a missing input must surface as Conversion(ConviError::Io(NotFound)); got: {error:?}"
        );
        assert!(
            !output_exists,
            "a failed conversion must not leave the output file behind (§5.2)"
        );
        assert!(
            !part_exists,
            "a failed conversion must not leave the .part file behind (§5.2)"
        );
    }

    /// (e) §2.3 — converting to an output path that already exists
    /// replaces it: the stale bytes are gone, the path holds the new
    /// MP3, and no `.part` survives the replace.
    #[test]
    fn converting_replaces_an_existing_output_file() {
        let dir = scratch_dir("overwrite");
        let output = dir.join("out.mp3");
        std::fs::write(
            &output,
            b"stale bytes that are certainly not an MPEG stream",
        )
        .expect("the stale output must be writable");

        let result = convert(&fixture_path("opus+vp9.webm"), &output);
        let bytes = std::fs::read(&output);
        let part_left = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        result.expect("converting over an existing output must succeed (§2.3)");
        let bytes = bytes.expect("the replaced output must exist and read");
        assert!(
            !bytes.starts_with(b"stale bytes"),
            "the old content must be replaced, not appended to or left in place (§2.3)"
        );
        assert_mp3_stream(&bytes);
        assert!(
            !part_left,
            "a successful conversion must leave no .part file behind (§5.2)"
        );
    }

    /// (f) §2.2 — a video-only input routed to the MP3 pipeline fails
    /// with `NoAudioStream` through the `Conversion` channel — the
    /// wiring proof that the dispatch really routes `.mp3` through the
    /// audio pipeline — and the failure cleans up after itself: the
    /// output file never comes to exist, and the `.part` file the
    /// dispatch had already created is deleted. The `.part` path is
    /// pre-seeded with a sentinel before the call, so its absence
    /// afterwards is the failure path's deletion at work, not an
    /// accident of ordering.
    #[test]
    fn video_only_input_to_mp3_fails_with_no_audio_and_deletes_the_part_file() {
        let dir = scratch_dir("no-audio");
        let output = dir.join("out.mp3");
        let part = part_path(&output);
        std::fs::write(
            &part,
            b"sentinel: this .part file exists before the conversion",
        )
        .expect("the sentinel .part file must be writable");

        let error = convert(&fixture_path("vp9-only.webm"), &output)
            .expect_err("a video-only input must fail the MP3 conversion");

        let output_exists = output.exists();
        let part_exists = part.exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(error, ConvertError::Conversion(ConviError::NoAudioStream)),
            "a video-only input must surface as Conversion(ConviError::NoAudioStream) (§2.2); got: {error:?}"
        );
        assert!(
            !output_exists,
            "no output file may be created for a failed conversion (§2.2, §5.2)"
        );
        assert!(
            !part_exists,
            "the .part file that existed before the call must be deleted by the failed conversion (§5.2)"
        );
    }

    /// (g) §3.3 — an audio-only input routed to the MP4 pipeline fails
    /// with `NoVideoStream` through the `Conversion` channel (the
    /// `.mp4` wiring proof), and neither the output nor a `.part` file
    /// remains.
    #[test]
    fn audio_only_input_to_mp4_fails_with_no_video_and_leaves_no_files() {
        let dir = scratch_dir("no-video");
        let output = dir.join("out.mp4");

        let error = convert(&fixture_path("opus-only.webm"), &output)
            .expect_err("an audio-only input must fail the MP4 conversion");

        let output_exists = output.exists();
        let part_exists = part_path(&output).exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(error, ConvertError::Conversion(ConviError::NoVideoStream)),
            "an audio-only input must surface as Conversion(ConviError::NoVideoStream) (§3.3); got: {error:?}"
        );
        assert!(
            !output_exists,
            "no output file may be created for a failed conversion (§3.3, §5.2)"
        );
        assert!(
            !part_exists,
            "no .part file may remain from a failed conversion (§5.2)"
        );
    }

    /// §4.2 + §4.3 — the target format comes from the output path's
    /// extension: `.mp3`/`.mp4` map to their pipelines
    /// (case-insensitively — the extension names a format, not a
    /// filename to preserve), and every other shape is a usage error
    /// naming what was found — an unknown extension, the `.bak` after
    /// `out.mp3.bak`, no extension at all (`out`), the empty extension
    /// of `out.`, or the dotfile `.mp3`, which `Path` semantics treat
    /// as an extension-less file name.
    #[test]
    fn target_inference_covers_the_cli_contract() {
        // §4.2 — the supported extensions, any case, map to their
        // pipelines.
        for (output, target) in [
            ("out.mp3", Target::Mp3),
            ("out.mp4", Target::Mp4),
            ("out.MP3", Target::Mp3),
            ("Out.Mp4", Target::Mp4),
            ("some/dir/out.mp3", Target::Mp3),
        ] {
            let inferred = Target::from_output_path(Path::new(output)).unwrap_or_else(|error| {
                panic!("the inference of `{output}` must succeed, got: {error:?}")
            });
            assert_eq!(inferred, target, "the extension inference of `{output}`");
        }

        // §4.3 — an unknown extension is a usage error naming it.
        for (output, named) in [
            ("out.xyz", ".xyz"),
            ("out.webm", ".webm"),
            ("out.mp3.bak", ".bak"),
        ] {
            let error = Target::from_output_path(Path::new(output))
                .expect_err("an unsupported extension must be a usage error");
            let detail = match &error {
                ConvertError::Usage { detail } => detail.as_str(),
                other => panic!("`{output}` must be a usage error, got: {other:?}"),
            };
            assert!(
                detail.contains(named),
                "the diagnostic for `{output}` must name `{named}`; got: {detail}"
            );
        }

        // §4.3 — the absence of an extension is a usage error too.
        for output in ["out", "out.", ".mp3"] {
            let error = Target::from_output_path(Path::new(output))
                .expect_err("a path without a usable extension must be a usage error");
            assert!(
                matches!(error, ConvertError::Usage { .. }),
                "`{output}` must be a usage error, got: {error:?}"
            );
        }
    }

    /// design.md "CLI" — the exit-code seam task 5.2 wires: a usage
    /// error carries clap's usage code 2; every conversion failure
    /// carries `ConviError`'s failure code 1 — for the whole
    /// conversion vocabulary, asserted through `error.rs`'s own
    /// example fixture.
    #[test]
    fn usage_errors_exit_two_and_conversion_failures_exit_one() {
        let usage = Target::from_output_path(Path::new("out.xyz"))
            .expect_err("the unknown extension is the usage error under test");
        assert_eq!(
            usage.exit_code(),
            ConvertError::USAGE_EXIT_CODE,
            "a usage error must carry the clap usage exit code 2"
        );
        assert_eq!(ConvertError::USAGE_EXIT_CODE, 2);

        for error in crate::error::example_variants() {
            let conversion = ConvertError::Conversion(error);
            assert_eq!(
                conversion.exit_code(),
                ConviError::FAILURE_EXIT_CODE,
                "every conversion failure must carry ConviError's exit code; got: {conversion:?}"
            );
        }
    }
}
