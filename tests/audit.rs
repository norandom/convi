//! Dependency audit guard for the pure-Rust-only constraint (Requirement 6.4).
//!
//! The converter must not contain, link, or invoke ffmpeg, libav*, GStreamer,
//! LAME, or any other external media-processing component — not dynamically
//! linked, not statically linked, not vendored, not embedded
//! (requirements.md §6.4; design.md "Allowed Dependencies / Prohibited").
//! This suite enforces that invariant on the crate's `cargo tree` output.
//!
//! Two guards share the rule set below:
//!
//! * the matcher functions, unit-tested here against fake tree output
//!   (including a tree with forbidden crates smuggled in, so a broken
//!   matcher fails loudly instead of passing everything) and applied to the
//!   real tree in [`cargo_tree_is_pure_rust_only`];
//! * `scripts/audit_deps.sh`, the standalone audit for CI and pre-commit,
//!   exercised here against a clean and a doctored tree so it cannot silently
//!   rot into an always-passing shell.
//!
//! The matcher is deliberately strict (substring matches, no allowlists): for
//! a hard constraint a false alarm costs a review, a miss costs the
//! requirement.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Name fragments of the prohibited media frameworks (case-insensitive,
/// matched anywhere inside a crate name): the ffmpeg, libav*, GStreamer,
/// and LAME families.
const FORBIDDEN_FRAGMENTS: &[&str] = &["ffmpeg", "libav", "gstreamer", "gst-", "lame"];

/// Crates.io names of well-known native media libraries and their binding
/// crates that carry neither a `-sys` suffix nor a forbidden fragment —
/// e.g. `audiopus` statically links libopus, and `minimp3` vendors the C
/// minimp3. Best-effort by design: an unknown offender is still expected to
/// carry a `-sys` suffix or one of the fragments above.
const FORBIDDEN_EXACT: &[&str] = &[
    "audiopus",
    "libopus",
    "libvorbis",
    "libogg",
    "libvpx",
    "libsndfile",
    "openh264",
    "x264",
    "x265",
    "minimp3",
    "opus",
    "vorbis",
    "speex",
    "soundtouch",
    "mp3lame-encoder",
];

/// The pure-Rust crates task 1.2 must provide for the later pipelines:
/// CLI parsing, WebM demux + Opus/Vorbis/PCM decode, resampling, MP3
/// encoding, MP4 box primitives, and typed errors.
const REQUIRED_CRATES: &[&str] = &[
    "clap",
    "symphonia",
    "symphonia-opus",
    "rubato",
    "rusty_mp3",
    "mp4-core",
    "thiserror",
];

/// A `cargo tree` output that mirrors the shape of the real one (tree glyphs,
/// dedup `(*)` and `(proc-macro)` markers, path on the root line) with one
/// crate per forbidden family smuggled in.
const DOCTORED_TREE: &str = "\
convi v0.1.0 (/home/mc/Source/convi)
├── clap v4.6.10
│   └── clap_builder v4.6.10
├── ffmpeg-sys-next v6.0.0
├── libavcodec-sys v1.0.0
├── gstreamer v0.23.0
│   └── gst-plugins-base v0.23.0
├── lame-sys v0.1.2
├── mp3lame-encoder v0.6.0
└── rusty_mp3 v1.2.5
";

/// A clean tree distilled from the crate's real output. It contains the names
/// that sit closest to the rules without violating them: `symphonia-opus` is
/// not the libopus binding `opus`, `symphonia-codec-vorbis` is pure Rust, and
/// the `*_polyfill` crates carry no `sys` segment.
const CLEAN_TREE: &str = "\
convi v0.1.0 (/home/mc/Source/convi)
├── clap v4.6.10
│   ├── clap_builder v4.6.10
│   ├── clap_derive v4.6.9 (proc-macro)
│   ├── clap_lex v1.1.2
│   ├── is_terminal_polyfill v1.70.2
│   └── strsim v0.11.1
├── mp4-core v0.3.2
│   └── thiserror v2.0.21 (*)
├── rubato v5.1.1
│   ├── realfft v3.5.1
│   │   └── rustfft v6.4.1
│   ├── primal-check v0.3.4
│   └── windowfunctions v0.1.1
├── rusty_mp3 v1.2.5
├── symphonia v0.6.1
│   ├── symphonia-codec-pcm v0.6.1
│   ├── symphonia-codec-vorbis v0.6.1
│   └── symphonia-format-mkv v0.6.1
├── symphonia-opus v0.1.3
│   ├── symphonia-core v0.6.1
│   └── thiserror v1.0.69
└── once_cell_polyfill v1.70.2
";

/// Extract every crate name from `cargo tree` output, deduplicated and sorted.
///
/// Cargo prints each package as `name v<version>` (whitespace-separated).
/// Pairing a token with a following `v…` token keeps only package names, so
/// tree glyphs (`├──`, `│`), filesystem paths, `(proc-macro)`/`(*)` markers,
/// and section headers like `[build-dependencies]` produce neither hits nor
/// false positives.
fn crate_names(tree: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in tree.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for pair in tokens.windows(2) {
            let name = pair[0].strip_prefix("dep:").unwrap_or(pair[0]);
            if is_crate_name(name) && is_version_token(pair[1]) {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// A `v<version>` token, as cargo prints it after a package name.
fn is_version_token(token: &str) -> bool {
    match token.strip_prefix('v') {
        Some(rest) => rest.as_bytes().first().is_some_and(u8::is_ascii_digit),
        None => false,
    }
}

/// A crates.io package name: non-empty `[A-Za-z0-9_-]+`.
fn is_crate_name(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Why a crate name violates the pure-Rust-only constraint, if it does.
fn violation_reason(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if FORBIDDEN_FRAGMENTS
        .iter()
        .any(|fragment| lower.contains(fragment))
    {
        return Some("ffmpeg/libav*/GStreamer/LAME-family crate");
    }
    if lower.split(['-', '_']).any(|segment| segment == "sys") {
        return Some("native -sys binding crate");
    }
    if FORBIDDEN_EXACT.contains(&lower.as_str()) {
        return Some("known native media-library crate");
    }
    None
}

/// All rule violations in a `cargo tree` output, one entry per offending crate.
fn violations(tree: &str) -> Vec<String> {
    crate_names(tree)
        .into_iter()
        .filter_map(|name| violation_reason(&name).map(|reason| format!("{name}: {reason}")))
        .collect()
}

/// This crate's real `cargo tree` output, fetched once per test run.
fn real_cargo_tree() -> String {
    let output = Command::new("cargo")
        .arg("tree")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("`cargo tree` must be runnable from the test");
    assert!(
        output.status.success(),
        "`cargo tree` failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Run `scripts/audit_deps.sh`, optionally piping a tree on stdin; returns
/// (success, stdout, stderr).
fn audit_script(args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join("audit_deps.sh");
    let mut cmd = Command::new("sh");
    cmd.arg(&script).args(args);
    let output = match stdin {
        Some(tree) => {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().expect("spawn scripts/audit_deps.sh");
            if let Some(mut handle) = child.stdin.take() {
                handle
                    .write_all(tree.as_bytes())
                    .expect("pipe the tree into scripts/audit_deps.sh");
            }
            child
                .wait_with_output()
                .expect("wait for scripts/audit_deps.sh")
        }
        None => cmd.output().expect("run scripts/audit_deps.sh"),
    };
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn matcher_flags_forbidden_media_framework_crates() {
    let flagged = violations(DOCTORED_TREE);
    for expected in [
        "ffmpeg-sys-next",
        "libavcodec-sys",
        "gstreamer",
        "gst-plugins-base",
        "lame-sys",
        "mp3lame-encoder",
    ] {
        assert!(
            flagged.iter().any(|v| v.starts_with(expected)),
            "expected `{expected}` to be flagged; got: {flagged:?}"
        );
    }
    assert_eq!(
        flagged.len(),
        6,
        "exactly the smuggled crates must be flagged: {flagged:?}"
    );
}

#[test]
fn matcher_flags_native_bindings_and_known_native_media_crates() {
    let tree = "\
convi v0.1.0
├── audiopus v0.3.0
├── x264 v0.3.1
├── minimp3 v1.0.0
├── opus v0.1.0
├── soundtouch v0.1.0
└── windows-sys v0.101.0
";
    let flagged = violations(tree);
    for expected in [
        "audiopus",
        "x264",
        "minimp3",
        "opus",
        "soundtouch",
        "windows-sys",
    ] {
        assert!(
            flagged.iter().any(|v| v.starts_with(expected)),
            "expected `{expected}` to be flagged; got: {flagged:?}"
        );
    }
    assert_eq!(
        flagged.len(),
        6,
        "every non-pure-Rust crate must be flagged: {flagged:?}"
    );
}

#[test]
fn matcher_accepts_the_pure_rust_stack() {
    assert!(
        violations(CLEAN_TREE).is_empty(),
        "allowed pure-Rust crates must not be flagged: {:?}",
        violations(CLEAN_TREE)
    );
}

#[test]
fn cargo_tree_is_pure_rust_only() {
    let tree = real_cargo_tree();
    let found = violations(&tree);
    assert!(
        found.is_empty(),
        "Requirement 6.4 violated — forbidden crates in the dependency tree:\n  {}\n\ncargo tree output:\n{tree}",
        found.join("\n  ")
    );
}

#[test]
fn task_pure_rust_dependencies_are_present_in_the_tree() {
    let names = crate_names(&real_cargo_tree());
    for required in REQUIRED_CRATES {
        assert!(
            names.iter().any(|name| name == required),
            "expected pure-Rust dependency `{required}` in cargo tree output; got: {names:?}"
        );
    }
}

#[test]
fn audit_script_fails_on_a_doctored_tree() {
    // The guard demonstrably fires: one ffmpeg binding smuggled into an
    // otherwise clean tree must fail the script and name the offender.
    let (ok, _stdout, stderr) = audit_script(&["-"], Some(DOCTORED_TREE));
    assert!(
        !ok,
        "scripts/audit_deps.sh must fail on a tree containing ffmpeg-sys-next"
    );
    assert!(
        stderr.contains("ffmpeg-sys-next"),
        "scripts/audit_deps.sh must name the offending crate; stderr was:\n{stderr}"
    );
}

#[test]
fn audit_script_passes_on_a_clean_piped_tree() {
    let (ok, stdout, stderr) = audit_script(&["-"], Some(CLEAN_TREE));
    assert!(
        ok,
        "scripts/audit_deps.sh must pass on a clean tree\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("audit: OK"),
        "scripts/audit_deps.sh should report success; stdout was:\n{stdout}"
    );
}

#[test]
fn audit_script_passes_on_the_crate_tree() {
    let (ok, stdout, stderr) = audit_script(&[], None);
    assert!(
        ok,
        "scripts/audit_deps.sh must pass on the crate's real tree\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("audit: OK"),
        "scripts/audit_deps.sh should report success; stdout was:\n{stdout}"
    );
}
