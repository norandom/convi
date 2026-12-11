//! CLI integration tests: argument parsing, help, usage errors, and the
//! end-to-end conversion wiring (tasks 1.3 + 5.2; requirements.md §4.1,
//! §4.4, §4.5, and the §5 exit-status contract).
//!
//! These tests drive the real `convi` binary built by cargo
//! (`env!("CARGO_BIN_EXE_convi")`), so they observe exactly what a user
//! observes: process exit codes, the stdout/stderr split, and the files
//! a run leaves behind.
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
//! Task 5.2 wiring coverage (design.md "CLI": exit codes 0/1/2, stdout
//! clean; "System Flows": final wiring):
//!
//! * (a) a real fixture to `.mp3` exits 0 and writes a valid MP3 at the
//!   exact path, with no `.part` left behind (§2.1, §2.3, §5.2, §5.3);
//! * (b) the same fixture to `.mp4` exits 0 and writes a parseable
//!   faststart MP4 (§3.1, §3.2);
//! * (c) a video-only input to `.mp3` exits 1 with the no-audio
//!   diagnostic on stderr and no files left behind (§2.2, §5.1);
//! * (d) an audio-only input to `.mp4` exits 1 with the no-video
//!   diagnostic (§3.3, §5.1);
//! * (e) a missing input exits 1 with the input-access diagnostic
//!   (§1.2, §5.1);
//! * (f) an unsupported output extension exits 2 with a usage-style
//!   message, before the input is so much as opened (§4.3);
//! * stdout stays byte-empty on every failure (§5.4).

use std::path::{Path, PathBuf};
use std::process::Command;

/// A fresh `Command` running the cargo-built `convi` binary.
fn convi() -> Command {
    Command::new(env!("CARGO_BIN_EXE_convi"))
}

/// Run the built binary and return `(exit code, stdout, stderr)`.
///
/// Panics on spawn failure (test-environment problem, not a contract
/// observation).
fn spawn(command: &mut Command) -> (Option<i32>, String, String) {
    let output = command.output().expect("convi must be runnable");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Run `convi` with `args` and return `(exit code, stdout, stderr)`.
fn run(args: &[&str]) -> (Option<i32>, String, String) {
    spawn(convi().args(args))
}

/// Run `convi <INPUT> <OUTPUT>` and return `(exit code, stdout, stderr)`.
///
/// Takes paths (not `&str`) so outputs land at arbitrary scratch paths
/// without lossy conversions.
fn run_paths(input: &Path, output: &Path) -> (Option<i32>, String, String) {
    spawn(convi().arg(input).arg(output))
}

/// Path of a committed fixture (task 1.5) relative to the crate root:
/// `env!("CARGO_MANIFEST_DIR")` is the only stable anchor a test has
/// into the source tree.
fn fixture_path(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// A scratch directory unique to this test: the system temp dir, the
/// process id, and the per-test `tag` keep concurrent runs and the
/// tests of one run apart — no new dev-dependency (e.g. `tempfile`)
/// is needed for this; task 5.2 adds none.
///
/// Tests extract everything they assert before removing the directory,
/// so the temp dir stays clean even when an assertion fails.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("convi-cli-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
    dir
}

/// The path of `output`'s partial file, mirroring the dispatcher's own
/// `dir/out.mp3` → `dir/out.mp3.part` suffixing: the same sibling `.part`
/// path a run writes, renames away on success, and deletes on failure
/// (§5.2).
fn part_path(output: &Path) -> PathBuf {
    let mut part = output.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// Assert `bytes` is a real, complete MP3 stream — task 6.1's "MP3
/// frame header sanity" at the observable CLI boundary (§2.1).
///
/// Every frame must carry the MPEG-1 Layer III sync (`0xFF` +
/// `0b111_11_01_x`), the design's CBR 192 kbps (bitrate index 11) and
/// 44.1 kHz sample-rate bits (design.md, Technology Stack), a stereo
/// or joint-stereo channel mode, and the Layer III frame length
/// 144 × 192 kbps / 44.1 kHz (+ padding) — and the frames must tile
/// the delivered file exactly, so a truncated write, appended
/// garbage, or a mis-framed region cannot pass. The encoder's own
/// suite (`src/mp3.rs`) walks its output the same way and pins the
/// LAME-tag and decode round trip; the dispatcher's suite
/// (`src/convert.rs`) walks `convert()`'s output. Before task 6.1,
/// the CLI level checked only the first frame's two sync bytes —
/// this walk extends that sanity check over the end product the
/// built binary actually delivered the user.
fn assert_valid_cbr192_44k1_stereo_mp3(bytes: &[u8]) {
    assert!(!bytes.is_empty(), "an MP3 output must be non-empty (§2.1)");
    let mut offset = 0;
    let mut frame_count = 0;
    while offset < bytes.len() {
        assert!(
            bytes.len() - offset >= 4,
            "truncated frame header at byte {offset}"
        );
        let [sync0, sync1, config, mode_byte] = [
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ];
        assert_eq!(sync0, 0xFF, "frame sync at byte {offset}");
        assert_eq!(
            sync1 & 0xFE,
            0xFA,
            "MPEG-1 Layer III sync bits at byte {offset}: {sync1:#04x}"
        );
        assert_eq!(
            config >> 4,
            11,
            "frame at byte {offset} must carry the design's CBR 192 kbps (bitrate index 11)"
        );
        assert_eq!(
            (config >> 2) & 0x3,
            0,
            "frame at byte {offset} must carry the 44.1 kHz sample-rate bits"
        );
        assert!(
            mode_byte >> 6 <= 1,
            "frame at byte {offset} must be stereo or joint stereo; got mode {}",
            mode_byte >> 6
        );
        let padding = (config >> 1) & 0x1;
        let len = 144 * 192 * 1000 / 44_100 + padding as usize;
        assert!(
            offset + len <= bytes.len(),
            "frame at byte {offset} runs past the end of the file"
        );
        offset += len;
        frame_count += 1;
    }
    assert!(
        frame_count >= 3,
        "a real conversion must deliver the Info tag frame plus at least two audio frames; got {frame_count}"
    );
}

/// Assert `bytes` is the progressive faststart MP4 the muxer writes
/// (task 4.2: `ftyp` → `moov` → `mdat`): every top-level box's declared
/// size spans exactly its bytes, the boxes tile the file, and the
/// sequence is the faststart order.
fn assert_faststart_mp4(bytes: &[u8]) {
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

/// §4.1 — two positional arguments parse successfully and the wired
/// dispatch runs on them: converting a real fixture to the exact output
/// path exits 0 with no output on either stream. Task 1.3's throwaway
/// paths are replaced with a real fixture and scratch output here, as
/// the test's own scope note planned: since task 5.2 wires the
/// conversion, a clean two-positional invocation *converts*, so the
/// paths must be readable/writable for the exit-0 contract to hold.
#[test]
fn two_positional_arguments_parse() {
    let dir = scratch_dir("two-positional");
    let output = dir.join("out.mp3");
    let (code, stdout, stderr) = run_paths(&fixture_path("opus+vp9.webm"), &output);
    let created = output.exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "`<INPUT> <OUTPUT>` must parse cleanly, convert, and exit 0; stderr was:\n{stderr}"
    );
    assert!(
        stderr.is_empty(),
        "a successful run must not write to stderr; stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "a successful run keeps stdout clean; stdout was:\n{stdout}"
    );
    assert!(
        created,
        "a cleanly parsed invocation must actually convert (§4.1 wired by task 5.2)"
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

/// (a) Task 5.2 observable, MP3 side — the wired binary converts
/// `opus+vp9.webm` to an `.mp3` output: exit 0 (§5.3), a valid CBR
/// 192 kbps MP3 at the exact output path whose frames tile the file
/// exactly (§2.1, §2.3 — task 6.1's frame-header sanity over the
/// delivered end product), silence on both streams (§5.4), and no
/// `.part` file left behind (§5.2).
#[test]
fn mp3_conversion_exits_zero_and_writes_a_valid_mp3() {
    let dir = scratch_dir("mp3-happy");
    let output = dir.join("out.mp3");
    let (code, stdout, stderr) = run_paths(&fixture_path("opus+vp9.webm"), &output);
    let bytes = std::fs::read(&output);
    let part_left = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "a successful MP3 conversion must exit 0 (§5.3); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay clean on success (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "a successful run must not write to stderr; stderr was:\n{stderr}"
    );
    let bytes = bytes.expect("the output file must exist at the exact path given (§2.3, task 5.2)");
    assert_valid_cbr192_44k1_stereo_mp3(&bytes);
    assert!(
        !part_left,
        "a successful conversion must leave no .part file behind (§5.2)"
    );
}

/// (b) Task 5.2 observable, MP4 side — the same fixture to an `.mp4`
/// output: exit 0 (§5.3), a parseable faststart MP4 at the exact output
/// path (§3.1, §3.2, §2.3), silence on both streams (§5.4), and no
/// `.part` file left behind (§5.2).
#[test]
fn mp4_conversion_exits_zero_and_writes_a_faststart_mp4() {
    let dir = scratch_dir("mp4-happy");
    let output = dir.join("out.mp4");
    let (code, stdout, stderr) = run_paths(&fixture_path("opus+vp9.webm"), &output);
    let bytes = std::fs::read(&output);
    let part_left = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "a successful MP4 conversion must exit 0 (§5.3); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay clean on success (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        stderr.is_empty(),
        "a successful run must not write to stderr; stderr was:\n{stderr}"
    );
    let bytes = bytes.expect("the output file must exist at the exact path given (§2.3, task 5.2)");
    assert_faststart_mp4(&bytes);
    assert!(
        !part_left,
        "a successful conversion must leave no .part file behind (§5.2)"
    );
}

/// (c) §2.2 + §5.1 — a video-only WebM requested as MP3 fails: exit 1,
/// the no-audio diagnostic on stderr, stdout byte-empty (§5.4), and
/// neither the output file nor a `.part` file left behind (§5.2).
#[test]
fn video_only_input_to_mp3_exits_one_with_no_audio_diagnostic() {
    let dir = scratch_dir("no-audio");
    let output = dir.join("x.mp3");
    let (code, stdout, stderr) = run_paths(&fixture_path("vp9-only.webm"), &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "a video-only input cannot convert to MP3 and must exit 1 (§2.2)"
    );
    assert!(
        stderr.contains("no audio stream"),
        "the stderr diagnostic must name the missing audio stream; got:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on failure (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        !output_exists,
        "no output file may be created for a failed conversion (§2.2, §5.2)"
    );
    assert!(
        !part_exists,
        "no .part file may remain from a failed conversion (§5.2)"
    );
}

/// (d) §3.3 + §5.1 — an audio-only WebM requested as MP4 fails: exit 1,
/// the no-video diagnostic on stderr, stdout byte-empty (§5.4), and no
/// files left behind (§5.2).
#[test]
fn audio_only_input_to_mp4_exits_one_with_no_video_diagnostic() {
    let dir = scratch_dir("no-video");
    let output = dir.join("x.mp4");
    let (code, stdout, stderr) = run_paths(&fixture_path("opus-only.webm"), &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "an audio-only input cannot convert to MP4 and must exit 1 (§3.3)"
    );
    assert!(
        stderr.contains("no video stream"),
        "the stderr diagnostic must name the missing video stream; got:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on failure (§5.4); stdout was:\n{stdout}"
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

/// (e) §1.2 + §5.1 — a missing input file fails the conversion: exit 1,
/// the input-access diagnostic on stderr, stdout byte-empty (§5.4), and
/// no output or `.part` file left behind (§5.2).
#[test]
fn missing_input_exits_one_with_an_error_diagnostic() {
    let dir = scratch_dir("missing-input");
    let output = dir.join("out.mp3");
    let missing_input = dir.join("no-such-input.webm");
    assert!(
        !missing_input.exists(),
        "the test's premise: the input path does not exist"
    );
    let (code, stdout, stderr) = run_paths(&missing_input, &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "a missing input must fail the conversion with exit 1 (§1.2, §5.1)"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stderr.contains("cannot access the input or output file"),
        "the diagnostic must describe the input-access failure (§1.2); got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on failure (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        !output_exists,
        "no output file may be created for a failed conversion (§5.2)"
    );
    assert!(
        !part_exists,
        "no .part file may remain from a failed conversion (§5.2)"
    );
}

/// (f) §4.3 — an output extension outside `.mp3`/`.mp4` is a usage
/// error: exit 2, a usage-style message on stderr (naming the offending
/// extension and the supported ones), stdout byte-empty (§5.4), and
/// nothing created anywhere. The input path deliberately does not exist:
/// reading it would fail with exit 1 and the input-access diagnostic —
/// exit 2 with the extension message instead proves the format check
/// happened before the input was so much as opened (§4.3's "without
/// reading the input").
#[test]
fn unsupported_output_extension_exits_two_without_reading_the_input() {
    let dir = scratch_dir("unknown-ext");
    let output = dir.join("out.xyz");
    let missing_input = dir.join("no-such-input.webm");
    assert!(
        !missing_input.exists(),
        "the test's premise: the input path does not exist, so an input read would surface as exit 1"
    );
    let (code, stdout, stderr) = run_paths(&missing_input, &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(2),
        "an unsupported output extension is a usage error and must exit 2 (§4.3 with §4.5); got stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the usage message must carry the error: prefix, clap's own usage-error shape; got:\n{stderr}"
    );
    assert!(
        stderr.contains(".xyz"),
        "the usage message must name the offending extension `.xyz`; got:\n{stderr}"
    );
    assert!(
        stderr.contains(".mp3") && stderr.contains(".mp4"),
        "the usage message must name the supported extensions `.mp3` and `.mp4`; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on a usage error (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        !output_exists,
        "a usage error must create no output file (§4.3)"
    );
    assert!(
        !part_exists,
        "a usage error must create no .part file either (§4.3, §5.2)"
    );
}
