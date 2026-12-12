//! `convi` — a single-binary command-line converter that turns WebM
//! recordings into MP3 (audio) or MP4 (video) files.
//!
//! Entry-point wiring: `main` parses the CLI, runs one conversion via
//! [`run`], and maps the outcome to the process exit code (design.md,
//! "CLI"): `0` on success (requirements.md §5.3), `1` on a conversion
//! failure with the diagnostic printed to stderr (§5.1), and `2` on a
//! usage error — clap's own argument errors inside `parse` (§4.5) and
//! the unsupported-extension error the dispatch reports (§4.3).
//! stdout carries no diagnostics at all (§5.4): the error path's only
//! writer is the stderr handle `main` hands to [`report`].
//!
//! The conversion itself is [`convert::convert`] (task 5.1's dispatch):
//! [`run`] hands it the two parsed paths, and everything under it —
//! demux, decode, resample, encode, remux, atomic write — runs from
//! here (§4.1, §4.2).

mod audio;
mod cli;
mod convert;
mod error;
mod input;
mod mkv;
mod mp3;
mod mp4;
mod ogg;
mod ui;

use std::io::{self, Write};
use std::process;

use clap::Parser;

use convert::ConvertError;

/// Exit code for a successful conversion (requirements.md §5.3).
const SUCCESS_EXIT_CODE: i32 = 0;

fn main() {
    // clap owns `--help`/`--version` (stdout + exit 0, §4.4) and usage
    // errors of the arguments themselves (stderr + exit 2, §4.5)
    // inside `parse`.
    let args = cli::Args::parse();
    process::exit(report(run(args), &mut io::stderr()));
}

/// One conversion over the parsed CLI arguments (§4.1): the format
/// dispatch of [`convert::convert`] run on the two positional paths,
/// with the target format inferred from the output extension (§4.2).
///
/// The seam task 1.4 built and task 5.2 plugged the dispatch into;
/// the exit-code mapping around it in [`report`] is unchanged in
/// shape — only its failure type widened from the conversion
/// vocabulary ([`ConviError`](error::ConviError)) to the dispatch's
/// [`ConvertError`], which adds the usage-vs-conversion distinction
/// of §4.3 vs. §5.1.
fn run(args: cli::Args) -> Result<(), ConvertError> {
    convert::convert(&args.input, &args.output)
}

/// Map a run result to the process outcome: `Ok` → the success exit
/// code; `Err` → the user-facing `error: <message>` diagnostic written
/// to `stderr` and the failure's exit code (§5.1, §5.4).
///
/// The two failure classes share the one diagnostic shape and differ
/// only in code (design.md, "CLI"): [`ConvertError::Usage`] — the
/// unsupported-extension error of §4.3 — reports clap's usage code 2,
/// its `Display` being the usage message itself (naming the offending
/// extension and the supported ones); [`ConvertError::Conversion`] —
/// any `ConviError` the pipelines produced — reports the conversion
/// failure code 1 (§5.1).
///
/// `main` hands over the process's real stderr; the writer is a parameter
/// so the unit tests can observe exactly which bytes land there — and so
/// the error path has no way to touch stdout.
fn report(result: Result<(), ConvertError>, stderr: &mut impl Write) -> i32 {
    match result {
        Ok(()) => SUCCESS_EXIT_CODE,
        Err(error) => {
            // Best effort: a failing stderr (e.g. closed pipe) must not
            // mask the failure exit code.
            let _ = writeln!(stderr, "error: {error}");
            error.exit_code()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::{Path, PathBuf};

    use error::ConviError;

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
    /// `tempfile`) is needed for this.
    ///
    /// The test extracts everything it asserts before removing the
    /// directory, so the temp dir stays clean even when an assertion
    /// fails.
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("convi-main-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
        dir
    }

    /// §5.3 — a successful run reports the success exit code without any
    /// diagnostic output.
    #[test]
    fn success_reports_exit_code_zero_without_output() {
        let mut stderr = Vec::new();
        assert_eq!(
            report(Ok(()), &mut stderr),
            0,
            "a successful run must report exit code 0 (§5.3)"
        );
        assert!(stderr.is_empty(), "success must stay silent on stderr");
    }

    /// §5.1 + §5.4 — every conversion failure reaches the user the same
    /// way: exit code 1 and its diagnostic written to stderr only, with
    /// stdout never involved — the error path's only writer is the
    /// stderr handle `main` passes to `report`, which the
    /// exact-equality assertion below observes verbatim (nothing beyond
    /// the single diagnostic line is written anywhere). The whole
    /// `ConviError` vocabulary is covered through `error.rs`'s example
    /// fixture, wrapped the way `run` surfaces it:
    /// [`ConvertError::Conversion`].
    #[test]
    fn every_conversion_failure_reports_exit_code_one_with_a_stderr_diagnostic() {
        for error in error::example_variants() {
            let expected = format!("error: {error}\n");
            let mut stderr = Vec::new();
            let code = report(Err(ConvertError::Conversion(error)), &mut stderr);
            assert_eq!(
                code,
                ConviError::FAILURE_EXIT_CODE,
                "a failed run must report exit code 1 (§5.1)"
            );
            assert_eq!(
                String::from_utf8(stderr).unwrap(),
                expected,
                "the diagnostic must land on stderr verbatim, and only there (§5.1, §5.4)"
            );
        }
    }

    /// §4.3 + §4.5 — the dispatch's usage error (an output extension
    /// naming no supported format) reports clap's usage exit code 2
    /// with its diagnostic on stderr only. The error under test comes
    /// from a real dispatch call, so the diagnostic asserted is the one
    /// users see, not a copy of it.
    #[test]
    fn usage_errors_report_exit_code_two_with_a_stderr_diagnostic() {
        let usage = convert::convert(Path::new("input-never-opened.webm"), Path::new("out.xyz"))
            .expect_err("an unsupported output extension must fail the dispatch (§4.3)");
        assert!(
            matches!(usage, ConvertError::Usage { .. }),
            "the unsupported-extension failure must be the Usage variant; got: {usage:?}"
        );
        assert_eq!(
            ConvertError::USAGE_EXIT_CODE,
            2,
            "the usage exit code is clap's usage-error code (§4.5)"
        );

        let expected = format!("error: {usage}\n");
        let mut stderr = Vec::new();
        let code = report(Err(usage), &mut stderr);
        assert_eq!(
            code,
            ConvertError::USAGE_EXIT_CODE,
            "a usage error must report exit code 2 (§4.3 with §4.5)"
        );
        assert_eq!(
            String::from_utf8(stderr).unwrap(),
            expected,
            "the usage message must land on stderr verbatim, and only there (§5.4)"
        );
    }

    /// Task 5.2 — `run` dispatches the parsed arguments: a real fixture
    /// converts to the exact output path given, and a run whose output
    /// extension names no supported format fails with the usage error
    /// before the input is so much as opened (the input path of that
    /// leg does not exist — an input read would surface a conversion
    /// failure instead).
    #[test]
    fn run_dispatches_the_parsed_arguments() {
        let dir = scratch_dir("run-dispatch");

        let converted = run(cli::Args {
            input: fixture_path("opus+vp9.webm"),
            output: dir.join("out.mp3"),
        });
        let bytes = std::fs::read(dir.join("out.mp3"));

        let usage = run(cli::Args {
            input: dir.join("no-such-input.webm"),
            output: dir.join("out.xyz"),
        });
        let usage_is_usage = matches!(usage, Err(ConvertError::Usage { .. }));

        let _ = std::fs::remove_dir_all(&dir);

        converted.expect("run must convert the fixture to MP3 (§2.1, §5.3)");
        let bytes = bytes.expect("run must create the output at the exact path given (§2.3, §4.1)");
        assert_eq!(
            bytes.first(),
            Some(&0xFF),
            "the dispatched pipeline must have written a real MP3 stream (§2.1)"
        );
        assert!(
            usage_is_usage,
            "run must surface an unsupported extension as the usage error before reading the input (§4.3); got: {usage:?}"
        );
    }
}
