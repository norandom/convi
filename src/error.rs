//! The error contract of `convi` (requirements.md §5, design.md "Error
//! Handling"): one `ConviError` enum covering every failure the converter
//! can report to a user, its user-facing `Display` diagnostics, and the
//! exit-code mapping `main` applies to a failed conversion.
//!
//! The variants are the crate-wide error vocabulary (task 1.4): later
//! tasks map their internal failures onto these variants instead of
//! introducing new error types. `Display` messages are the actionable,
//! single-line diagnostics `main` prefixes with `error: ` and prints to
//! stderr (§5.1). Usage errors are not part of this enum — clap owns
//! them (stderr + exit 2, §4.5).

use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// One conversion failure reported to the user (requirements.md §5.1).
///
/// Task 1.4 delivered the full error vocabulary ahead of the pipelines
/// that produce these failures, so later tasks map their internal errors
/// onto these variants instead of adding new ones. All variants are now
/// constructed by production code reachable from `main` (since task 5.2).
#[derive(Debug, Error)]
pub enum ConviError {
    /// Reading or writing the input or output file failed (missing or
    /// unreadable input, unwritable output location, ...).
    ///
    /// Constructed with `?` from `std::io::Error` (design.md "Error
    /// Handling": `#[from]`).
    #[error("cannot access the input or output file: {0}")]
    Io(#[from] io::Error),

    /// The input file is not a container convi reads (§1.3, generalized
    /// beyond WebM by the multi-format matrix): WebM/Matroska, MP4 and
    /// MP3 are the accepted inputs.
    #[error("the input file is not a supported media container: {detail}")]
    InvalidInput { detail: String },

    /// The input has no audio stream to extract for an audio output (§2.2).
    #[error("no audio stream found in input; cannot produce MP3")]
    NoAudioStream,

    /// The input has no video stream to convert for an MP4 output (§3.3).
    #[error("no video stream found in input; cannot produce MP4")]
    NoVideoStream,

    /// The input uses a codec this converter cannot write to the
    /// requested output format (§5.1); `codec` names it in the diagnostic.
    #[error("unsupported codec `{codec}` in input; cannot produce the requested output format")]
    UnsupportedCodec { codec: String },

    /// Decoding an input stream failed (§5.1).
    #[error("failed to decode the input stream: {detail}")]
    Decode { detail: String },

    /// Encoding the MP3 audio failed (§5.1).
    #[error("failed to encode MP3 audio: {detail}")]
    Encode { detail: String },

    /// Building an output container failed (§5.1); `detail` names the
    /// stage that failed. Originally the MP4 remux alone (task 4.2),
    /// now also the Matroska remux.
    #[error("failed to build the output container: {detail}")]
    Mux { detail: String },

    /// Writing the output file failed (§5.1, §5.2); `path` names the file
    /// and `source` the underlying I/O error.
    #[error("failed to write output file `{path}`: {source}")]
    OutputWrite { path: PathBuf, source: io::Error },
}

impl ConviError {
    /// The exit code `main` reports for any conversion failure:
    /// 1 (design.md "CLI": "1 runtime/conversion error" — the non-zero
    /// exit status of requirements.md §5.1).
    pub const FAILURE_EXIT_CODE: i32 = 1;

    /// Map this failure to the process exit code `main` exits with.
    ///
    /// Every conversion failure maps to [`FAILURE_EXIT_CODE`]; the exit
    /// code 2 of usage errors is clap's, not this enum's (§4.5). The
    /// match enumerates all variants without a catch-all arm, so adding
    /// a variant must consciously extend this mapping.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Io(_)
            | Self::InvalidInput { .. }
            | Self::NoAudioStream
            | Self::NoVideoStream
            | Self::UnsupportedCodec { .. }
            | Self::Decode { .. }
            | Self::Encode { .. }
            | Self::Mux { .. }
            | Self::OutputWrite { .. } => Self::FAILURE_EXIT_CODE,
        }
    }
}

/// One instance of every `ConviError` variant, for tests that must cover
/// the whole enum (the mapping-to-exit-code contract of §5.1 and the
/// diagnostics contract of §5.1/§5.4).
///
/// The payloads are representative strings and `io::Error`s — the variants
/// carry context, but no conversion pipeline exists yet to produce real
/// ones (task 5.2 wires `convert()`).
#[cfg(test)]
pub(crate) fn example_variants() -> Vec<ConviError> {
    vec![
        ConviError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file or directory",
        )),
        ConviError::InvalidInput {
            detail: "EBML probe failed".to_owned(),
        },
        ConviError::NoAudioStream,
        ConviError::NoVideoStream,
        ConviError::UnsupportedCodec {
            codec: "theora".to_owned(),
        },
        ConviError::Decode {
            detail: "corrupt packet".to_owned(),
        },
        ConviError::Encode {
            detail: "encoder rejected the frame".to_owned(),
        },
        ConviError::Mux {
            detail: "sample written before its track".to_owned(),
        },
        ConviError::OutputWrite {
            path: std::path::PathBuf::from("/tmp/out.mp3.part"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// §5.1 — every conversion failure maps to the same non-zero exit
    /// code: 1 (design.md "CLI": "1 runtime/conversion error"). The
    /// `exit_code` implementation matches exhaustively without a
    /// catch-all arm, so a variant added later must consciously choose an
    /// exit code or fail to compile; this test's length assertion forces
    /// the fixture (and thus the test) to keep up with the enum.
    #[test]
    fn every_variant_maps_to_failure_exit_code_one() {
        let variants = example_variants();
        assert_eq!(
            variants.len(),
            9,
            "the fixture must cover all nine ConviError variants"
        );
        assert_eq!(
            ConviError::FAILURE_EXIT_CODE,
            1,
            "design.md \"CLI\": 1 is the runtime/conversion failure exit code"
        );
        for error in variants {
            assert_eq!(
                error.exit_code(),
                ConviError::FAILURE_EXIT_CODE,
                "`{error:?}` must map to the failure exit code (§5.1)"
            );
        }
    }

    /// §5.1 — the `Display` output is the user-facing diagnostic `main`
    /// prints on stderr: non-empty, a single line (the newline comes from
    /// the println, not the message), and free of developer noise such as
    /// panics, backtraces, or source-file paths.
    #[test]
    fn display_is_a_nonempty_single_line_without_developer_noise() {
        for error in example_variants() {
            let message = error.to_string();
            assert!(
                !message.is_empty(),
                "`{error:?}` must have a user-facing diagnostic message"
            );
            assert!(
                !message.contains('\n'),
                "diagnostics must be a single line; got: {message}"
            );
            for noise in [
                "panicked",
                "panic",
                "backtrace",
                "unwrap",
                "expect",
                "assert",
                "called `",
                ".rs",
                "TODO",
                "FIXME",
            ] {
                assert!(
                    !message.contains(noise),
                    "developer noise `{noise}` leaked into a user-facing diagnostic: {message}"
                );
            }
        }
    }

    /// design.md "Error Handling" — the `Io` variant converts from
    /// `std::io::Error` (`#[from]`), so later tasks can propagate I/O
    /// failures with `?` straight into `ConviError::Io`.
    #[test]
    fn io_errors_convert_into_the_io_variant() {
        let error = ConviError::from(io::Error::new(
            io::ErrorKind::NotFound,
            "no such file or directory",
        ));
        assert!(
            matches!(error, ConviError::Io(_)),
            "`?` on io::Error must yield ConviError::Io (design.md: #[from] on Io)"
        );
    }

    /// Task 1.4 — the `UnsupportedCodec` diagnostic names the offending
    /// codec so the user knows why the conversion cannot proceed.
    #[test]
    fn unsupported_codec_diagnostic_names_the_codec() {
        let message = ConviError::UnsupportedCodec {
            codec: "theora".to_owned(),
        }
        .to_string();
        assert!(
            message.contains("theora"),
            "the UnsupportedCodec diagnostic must name the offending codec; got: {message}"
        );
    }
}
