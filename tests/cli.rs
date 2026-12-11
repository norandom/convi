//! CLI integration tests: argument parsing, help, and usage errors
//! (task 1.3; requirements.md §4.1, §4.4, §4.5).
//!
//! These tests drive the real `convi` binary built by cargo
//! (`env!("CARGO_BIN_EXE_convi")`), so they observe exactly what a user
//! observes: process exit codes and the stdout/stderr split.
//!
//! * §4.1 — the input and output file paths arrive as command-line
//!   arguments: exactly two positionals are accepted.
//! * §4.4 — the help flag prints usage describing the arguments and the
//!   supported formats and exits 0.
//! * §4.5 — invoked without the required arguments, the binary prints a
//!   usage error to stderr and exits non-zero. clap's default exit code
//!   for usage errors is 2 (design.md, Technology Stack / CLI), so the
//!   tests pin the stronger contract: exit code 2 exactly.
//!
//! Scope note: task 1.3 owns argument parsing only. Conversion dispatch is
//! wired in task 5.2, so the two-positional test below asserts a clean
//! parse (exit 0, no clap error on stderr) with paths it never reads; task
//! 5.2 replaces those throwaway paths with real fixtures. On its own that
//! test also passes against an always-exit-0 stub — the
//! missing-`<OUTPUT>` test next to it is what proves the parser actually
//! counts positionals.

use std::process::Command;

/// A fresh `Command` running the cargo-built `convi` binary.
fn convi() -> Command {
    Command::new(env!("CARGO_BIN_EXE_convi"))
}

/// Run `convi` with `args` and return `(exit code, stdout, stderr)`.
///
/// Panics on spawn failure (test-environment problem, not a contract
/// observation).
fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let output = convi().args(args).output().expect("convi must be runnable");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// §4.4 — `--help` prints usage describing the arguments and the supported
/// formats to stdout and exits 0.
#[test]
fn help_flag_prints_usage_and_exits_zero() {
    let (code, stdout, stderr) = run(&["--help"]);
    assert_eq!(code, Some(0), "`--help` must exit 0");
    assert!(
        stdout.contains("Usage:"),
        "`--help` stdout must contain the usage line; got:\n{stdout}"
    );
    for expected in ["INPUT", "OUTPUT"] {
        assert!(
            stdout.contains(expected),
            "`--help` stdout must mention the `{expected}` argument; got:\n{stdout}"
        );
    }
    for expected in [".mp3", ".mp4"] {
        assert!(
            stdout.contains(expected),
            "`--help` stdout must mention the supported output format `{expected}` (§4.4); got:\n{stdout}"
        );
    }
    assert!(
        stderr.is_empty(),
        "`--help` must not write to stderr; stderr was:\n{stderr}"
    );
}

/// §4.5 — invoked with no arguments, `convi` prints a usage error to
/// stderr (stdout stays clean) and exits 2.
#[test]
fn no_arguments_print_usage_error_to_stderr_and_exit_two() {
    let (code, stdout, stderr) = run(&[]);
    assert_eq!(
        code,
        Some(2),
        "missing required arguments must exit 2 (clap usage-error default)"
    );
    assert!(
        stderr.contains("error:") && stderr.contains("Usage:"),
        "no-args stderr must contain a usage error and the usage line; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "usage errors must not write to stdout; stdout was:\n{stdout}"
    );
}

/// §4.5 (with design.md's "exactly two positional args" precondition) — an
/// input without an output is a usage error: stderr diagnostics, exit 2.
/// Together with `two_positional_arguments_parse` this pins the parser to
/// exactly two positionals.
#[test]
fn missing_output_argument_prints_usage_error_and_exit_two() {
    let (code, stdout, stderr) = run(&["input.webm"]);
    assert_eq!(
        code,
        Some(2),
        "a lone `<INPUT>` without `<OUTPUT>` must exit 2 (§4.5)"
    );
    assert!(
        stderr.contains("error:") && stderr.contains("Usage:"),
        "missing-OUTPUT stderr must contain a usage error and the usage line; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "usage errors must not write to stdout; stdout was:\n{stdout}"
    );
}

/// §4.1 — two positional arguments parse successfully: the binary runs
/// without a clap usage error and exits 0. Task 1.3 stops at parsing; the
/// conversion dispatch (and with it real, readable paths) arrives in task
/// 5.2, so these throwaway paths are never opened here.
#[test]
fn two_positional_arguments_parse() {
    let (code, stdout, stderr) = run(&["input.webm", "output.mp3"]);
    assert_eq!(
        code,
        Some(0),
        "`<INPUT> <OUTPUT>` must parse cleanly and exit 0; stderr was:\n{stderr}"
    );
    assert!(
        stderr.is_empty(),
        "a successful parse must not write to stderr; stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "a successful run keeps stdout clean; stdout was:\n{stdout}"
    );
}

/// The `--version` flag task 1.3 wires from the crate version prints
/// `convi <CARGO_PKG_VERSION>` to stdout and exits 0.
#[test]
fn version_flag_prints_crate_version_and_exits_zero() {
    let (code, stdout, stderr) = run(&["--version"]);
    assert_eq!(code, Some(0), "`--version` must exit 0");
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "`--version` stdout must contain the crate version {}; got:\n{stdout}",
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        stderr.is_empty(),
        "`--version` must not write to stderr; stderr was:\n{stderr}"
    );
}
