//! `convi` — a single-binary command-line converter that turns WebM
//! recordings into MP3 (audio) or MP4 (video) files.
//!
//! Entry-point wiring (task 1.4): `main` parses the CLI, runs one
//! conversion via [`run`], and maps the outcome to the process exit code
//! (design.md, "CLI"): `0` on success (requirements.md §5.3), `1` on a
//! conversion failure with the diagnostic printed to stderr (§5.1), and
//! `2` on a usage error — the last handled inside clap's `parse` (§4.5).
//! stdout carries no diagnostics at all (§5.4): the error path's only
//! writer is the stderr handle `main` hands to [`report`].
//!
//! The conversion itself does not exist yet. [`run`] is the seam task 5.2
//! plugs the real dispatch into; task 1.4 wires the exit-code mapping
//! around that seam so 5.2 changes only `run`'s body.

mod audio;
mod cli;
mod convert;
mod error;
mod mp3;
mod mp4;
mod webm;

use std::io::{self, Write};
use std::process;

use clap::Parser;

use error::ConviError;

/// Exit code for a successful conversion (requirements.md §5.3).
const SUCCESS_EXIT_CODE: i32 = 0;

fn main() {
    // clap owns `--help`/`--version` (stdout + exit 0, §4.4) and usage
    // errors (stderr + exit 2, §4.5) inside `parse`.
    let args = cli::Args::parse();
    process::exit(report(run(args), &mut io::stderr()));
}

/// One conversion attempt over the parsed CLI arguments — the seam task
/// 5.2 plugs the format dispatch (`convert()`) into.
///
/// Task 1.4 leaves a skeleton: no conversion pipeline exists yet, so a
/// successful parse is a successful run and `Ok(())` is the only outcome
/// the binary can produce today (the CLI tests pin that). The exit-code
/// mapping around this seam in [`report`] is final and needs no change
/// in task 5.2.
fn run(_args: cli::Args) -> Result<(), ConviError> {
    Ok(())
}

/// Map a run result to the process outcome: `Ok` → the success exit code;
/// `Err` → the user-facing `error: <message>` diagnostic written to
/// `stderr` and the error's failure exit code (§5.1, §5.4).
///
/// `main` hands over the process's real stderr; the writer is a parameter
/// so the unit tests can observe exactly which bytes land there — and so
/// the error path has no way to touch stdout.
fn report(result: Result<(), ConviError>, stderr: &mut impl Write) -> i32 {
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

    /// §5.1 + §5.4 — every `ConviError` variant reaches the user the same
    /// way: exit code 1 and its diagnostic written to stderr only, with
    /// stdout never involved — the error path's only writer is the stderr
    /// handle `main` passes to `report`, which the exact-equality
    /// assertion below observes verbatim (nothing beyond the single
    /// diagnostic line is written anywhere).
    #[test]
    fn every_error_variant_reports_exit_code_one_with_a_stderr_diagnostic() {
        for error in error::example_variants() {
            let expected = format!("error: {error}\n");
            let mut stderr = Vec::new();
            let code = report(Err(error), &mut stderr);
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

    /// Task 5.2 replaces `run`'s body with the conversion dispatch; until
    /// then the skeleton must not fail a cleanly parsed invocation.
    #[test]
    fn run_skeleton_succeeds_until_conversion_dispatch_arrives() {
        let args = cli::Args {
            input: "input.webm".into(),
            output: "output.mp3".into(),
        };
        assert!(
            run(args).is_ok(),
            "the task 1.4 skeleton must treat a clean parse as a successful run"
        );
    }
}
