//! WebM → MP3 integration tests (task 6.2; requirements.md §2.1, §2.3,
//! §1.3, §5.1, §5.2).
//!
//! Where `tests/cli.rs` stops at the bytes — its happy path walks the
//! delivered MP3's frame headers by hand — this suite opens the
//! delivered file **with symphonia's MP3 reader and decoder** (design.md,
//! Testing Strategy / Integration Tests: "output parses as MP3 (probe
//! with symphonia), contains audio"): the strongest playability claim a
//! pure-Rust test can make about the output is that the same library
//! family a real player would use can demux and decode it.
//!
//! The symphonia `mp3` feature this suite needs (the `MpaReader`
//! format reader and `MpaDecoder` codec) was added to `Cargo.toml` in
//! this task's own boundary, as the Implementation Notes anticipate:
//! "Task 6.2 must add symphonia `mp3` + `isomp4` features (or a
//! dev-dependency) in its own boundary for output probing — expected,
//! not drift."
//!
//! Coverage map (deduplicated against the suites that already exist —
//! see each test's note):
//!
//! * §2.1 + §2.3 — `opus+vp9.webm` → `.mp3` (the fixture of
//!   design.md's first integration case): exit 0, output at the exact
//!   path, opens as MP3, one audio track at the design's 44.1 kHz
//!   stereo, and the *whole file* decodes to PCM — with the decoded
//!   duration cross-checked against the source WebM's own decoded
//!   audio, so an output that is short, truncated, or the wrong audio
//!   cannot pass (`mp3_happy_path_probes_and_decodes_with_symphonia`);
//! * §2.1 — the audio-only fixture also converts to MP3 (design.md's
//!   "Audio-only WebM → `.mp3` succeeds" case): same symphonia probe,
//!   plus a non-silence check — the katydid recording carries real
//!   sound, and the MP3 must carry it too
//!   (`audio_only_webm_succeeds_to_mp3`);
//! * §1.3 + §5.1 — a garbage input is not a WebM container: exit 1,
//!   the invalid-container diagnostic, no output, no `.part`
//!   (`non_webm_input_fails_with_the_invalid_container_diagnostic`);
//! * §5.1 + §5.2 — a failure *mid-conversion* (after the `.part` file
//!   exists) leaves neither the output nor the `.part` behind
//!   (`mid_conversion_failure_removes_the_partial_output`).
//!
//! Deliberately **not** duplicated here (already pinned by the suites
//! of tasks 1.5/5.2/6.1, verified before writing this suite):
//!
//! * `--help`/`--version`/no-args/missing-OUTPUT usage errors (exit 2)
//!   and the unsupported-extension usage error — `tests/cli.rs`;
//! * missing input file (exit 1, input-access diagnostic) —
//!   `tests/cli.rs::missing_input_exits_one_with_an_error_diagnostic`;
//! * video-only input → MP3 (the §2.2 no-audio error, exit 1, no
//!   files) —
//!   `tests/cli.rs::video_only_input_to_mp3_exits_one_with_no_audio_diagnostic`;
//! * the MP3 byte-level frame walk (CBR 192, 44.1 kHz, frames tiling
//!   the file) —
//!   `tests/cli.rs::mp3_conversion_exits_zero_and_writes_a_valid_mp3`;
//! * the fixtures' own stream inventory — `tests/fixtures_probe.rs`.
//!
//! The suite drives the cargo-built binary (`env!("CARGO_BIN_EXE_convi")`)
//! for every conversion and probes the delivered file with symphonia as
//! a library from the test — exactly the split design.md's integration
//! section draws: the CLI observes the exit codes and files, the probe
//! observes the media.

use std::path::{Path, PathBuf};
use std::process::Command;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_MP3;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use symphonia_opus::OpusDecoder;

// -- shared helpers (the same scheme the existing suites established) --

/// Path of a committed fixture (task 1.5) relative to the crate root:
/// `env!("CARGO_MANIFEST_DIR")` is the only stable anchor an
/// integration test has into the source tree.
fn fixture_path(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// A scratch directory unique to this test (the scheme of
/// `tests/cli.rs`): the system temp dir, the process id, and the
/// per-test `tag` keep concurrent runs and one run's tests apart —
/// no new dev-dependency is needed.
///
/// Tests extract everything they assert before removing the directory,
/// so the temp dir stays clean even when an assertion fails.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("convi-mp3-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
    dir
}

/// The path of `output`'s partial file, mirroring the dispatcher's own
/// `dir/out.mp3` → `dir/out.mp3.part` suffixing (§5.2): the same
/// sibling `.part` path a run writes, renames away on success, and
/// deletes on failure.
fn part_path(output: &Path) -> PathBuf {
    let mut part = output.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// Run the built `convi` binary with `input` and `output` and return
/// `(exit code, stdout, stderr)` — the process-level observation every
/// test here starts from.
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

/// A codec registry with symphonia's enabled defaults (MP3 and PCM in
/// this crate's feature set) plus the pure-Rust `symphonia_opus`
/// decoder at `Tier::Fallback` — the same construction the audio
/// pipeline of `src/audio.rs` uses, so the source WebM's Opus track
/// decodes here under the same decoder the converter itself relies on.
fn probe_registry() -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    registry
}

/// The audio `CodecParameters` of `reader`'s single audio track.
fn audio_params_of(reader: &dyn FormatReader, context: &str) -> (u32, AudioCodecParameters) {
    let mut audio = reader
        .tracks()
        .iter()
        .filter(|track| track.track_type() == Some(TrackType::Audio));
    let (id, params) = audio
        .next()
        .map(|track| match &track.codec_params {
            Some(CodecParameters::Audio(params)) => (track.id, params.clone()),
            _ => panic!("{context} must have usable audio codec parameters"),
        })
        .unwrap_or_else(|| panic!("{context} must have an audio track"));
    assert!(
        audio.next().is_none(),
        "{context} must have exactly one audio track"
    );
    (id, params)
}

/// One fully decoded audio track: the totals and the loudest decoded
/// sample, for duration cross-checks and non-silence checks.
struct DecodedAudio {
    /// The number of decoded PCM frames across every packet.
    frames: usize,
    /// The largest absolute decoded sample value.
    max_abs: f32,
    /// The decoded sample rate in Hz (from the last decoded buffer).
    rate: u32,
    /// The decoded channel count (from the last decoded buffer).
    channels: usize,
}

/// Decode the audio track of the media `bytes` to its end with
/// symphonia: every packet must decode, every decoded buffer must
/// carry its track's declared rate and channel count (the same
/// discipline the converter's own decode applies — a mid-stream spec
/// change fails rather than mixes), and the totals come back for the
/// caller's assertions.
fn decode_audio_fully(bytes: &[u8], extension: &str, expected_short_name: &str) -> DecodedAudio {
    let mut reader = probe_bytes(bytes, extension, expected_short_name);
    let (track_id, params) = audio_params_of(&*reader, "the output");

    let mut decoder = probe_registry()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .unwrap_or_else(|e| panic!("the {} track must have a decoder: {e}", params.codec));

    let mut frames = 0usize;
    let mut max_abs = 0.0f32;
    let mut rate = 0u32;
    let mut channels = 0usize;

    loop {
        let packet = reader
            .next_packet()
            .unwrap_or_else(|e| panic!("demuxing must succeed: {e}"));
        let Some(packet) = packet else { break };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .unwrap_or_else(|e| panic!("every packet must decode: {e}"));
        if decoded.is_empty() {
            continue;
        }
        assert_eq!(
            Some(decoded.spec().rate()),
            params.sample_rate,
            "the decoded rate must match the track's declared rate"
        );
        rate = decoded.spec().rate();
        channels = decoded.spec().channels().count();
        frames += decoded.frames();
        let mut interleaved = vec![0.0f32; decoded.samples_interleaved()];
        decoded.copy_to_slice_interleaved(&mut interleaved);
        max_abs = interleaved
            .iter()
            .fold(max_abs, |max, sample| max.max(sample.abs()));
    }

    DecodedAudio {
        frames,
        max_abs,
        rate,
        channels,
    }
}

/// Decode a WebM input's audio track and return its totals — the
/// source-side twin of [`decode_audio_fully`] for the fixtures.
fn decode_webm_audio_fully(source: &Path) -> DecodedAudio {
    let bytes =
        std::fs::read(source).unwrap_or_else(|e| panic!("the fixture must be readable: {e}"));
    decode_audio_fully(&bytes, "webm", "matroska")
}

/// The MP3 the converter delivers, probed from every angle the task's
/// design asks for: opens as MP3, one audio track, codec MP3,
/// 44.1 kHz stereo, the whole file decodes, and the decoded duration
/// matches the source audio's duration resampled to 44.1 kHz (±2% —
/// the measured conversions land within 0.01%, the margin only absorbs
/// resampler and gapless edge effects).
fn assert_delivered_mp3(delivered: &[u8], source: &Path) {
    let source_audio = decode_webm_audio_fully(source);

    let reader = probe_bytes(delivered, "mp3", "mp3");
    assert_eq!(
        reader.tracks().len(),
        1,
        "an MP3 output must carry exactly one track"
    );
    let (_, params) = audio_params_of(&*reader, "the MP3 output");
    assert_eq!(
        params.codec, CODEC_ID_MP3,
        "the delivered audio must be identified as MP3"
    );
    assert_eq!(
        params.sample_rate,
        Some(44_100),
        "the design's MP3 output is 44.1 kHz (design.md, Technology Stack)"
    );
    assert_eq!(
        params.channels.as_ref().map(|channels| channels.count()),
        Some(2),
        "the design's MP3 output is stereo (design.md, Technology Stack)"
    );
    drop(reader);

    let delivered_audio = decode_audio_fully(delivered, "mp3", "mp3");
    assert_eq!(
        delivered_audio.rate, 44_100,
        "the decoded audio is 44.1 kHz"
    );
    assert_eq!(delivered_audio.channels, 2, "the decoded audio is stereo");
    let expected = source_audio.frames as f64 * 44_100.0 / f64::from(source_audio.rate);
    let deviation = (delivered_audio.frames as f64 - expected).abs() / expected;
    assert!(
        deviation <= 0.02,
        "the MP3 must carry the source's audio duration: {:.0} frames expected from the \
         source's {} frames at {} Hz, {} frames decoded ({:.2}% off)",
        expected,
        source_audio.frames,
        source_audio.rate,
        delivered_audio.frames,
        deviation * 100.0
    );
}

/// §2.1 + §2.3 — design.md's first integration case: converting
/// `opus+vp9.webm` to `.mp3` exits 0, writes the MP3 to the exact path
/// given, and the delivered file probes as MP3 with symphonia: one
/// audio track, codec MP3, 44.1 kHz stereo, and the entire file decodes
/// to PCM — proving playability, not just frame headers — with the
/// decoded duration cross-checked against the source WebM's own
/// decoded Opus track.
///
/// `tests/cli.rs` already pins this conversion's process contract (exit
/// 0, clean streams, no `.part`) and its byte-level frame walk; this
/// test adds the symphonia-level probe the design's integration list
/// assigns to this suite.
#[test]
fn mp3_happy_path_probes_and_decodes_with_symphonia() {
    let dir = scratch_dir("happy-mp3");
    let output = dir.join("out.mp3");
    let source = fixture_path("opus+vp9.webm");

    let (code, stdout, stderr) = run_conversion(&source, &output);
    let delivered = std::fs::read(&output);
    let part_left = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "the MP3 conversion must exit 0 (§5.3); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "a successful run stays silent on both streams (§5.4); stdout: {stdout:?}, stderr: {stderr:?}"
    );
    let delivered = delivered.expect("the MP3 must exist at the exact path given (§2.3)");
    assert!(
        !part_left,
        "a successful conversion leaves no .part file (§5.2)"
    );

    assert_delivered_mp3(&delivered, &source);
}

/// §2.1 — the audio-only fixture converts to MP3 just as well
/// (design.md's "Audio-only WebM → `.mp3` succeeds" case): same probe,
/// same decode, same duration cross-check — and, because this fixture
/// (a katydid recording) carries clearly audible sound, the decoded
/// MP3 must carry it too: a silent or muted output cannot pass.
///
/// The video-only counterpart (the §2.2 no-audio error) is pinned by
/// `tests/cli.rs` and deliberately not repeated here.
#[test]
fn audio_only_webm_succeeds_to_mp3() {
    let dir = scratch_dir("audio-only-mp3");
    let output = dir.join("out.mp3");
    let source = fixture_path("opus-only.webm");

    let (code, stdout, stderr) = run_conversion(&source, &output);
    let delivered = std::fs::read(&output);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(0),
        "an audio-only WebM must convert to MP3 and exit 0 (§2.1); stderr was:\n{stderr}"
    );
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "a successful run stays silent on both streams (§5.4)"
    );
    let delivered = delivered.expect("the MP3 must exist at the exact path given (§2.3)");

    assert_delivered_mp3(&delivered, &source);

    let decoded = decode_audio_fully(&delivered, "mp3", "mp3");
    assert!(
        decoded.max_abs > 0.01,
        "the fixture's audible content must survive the conversion; loudest decoded sample was {}",
        decoded.max_abs
    );
}

/// §1.3 + §5.1 + §5.2 — a file that is not a WebM container fails the
/// conversion: exit 1, the invalid-container diagnostic on stderr
/// (§5.4: stdout stays byte-empty), and no output or `.part` file
/// anywhere. The garbage input is a deterministic byte pattern no
/// registered reader can mistake for media: no EBML magic for the
/// Matroska reader, no MPEG sync word for the MP3 reader, no `ftyp`
/// for the ISO-MP4 reader.
///
/// This is the input-class error `tests/cli.rs` does not cover (it
/// pins the missing-input case of §1.2; the missing-file and
/// unknown-extension cases are likewise already there and not
/// repeated).
#[test]
fn non_webm_input_fails_with_the_invalid_container_diagnostic() {
    let dir = scratch_dir("non-webm");
    let input = dir.join("garbage.webm");
    std::fs::write(
        &input,
        b"this is not a webm container, only bytes\n".repeat(8),
    )
    .expect("the garbage input must be writable");
    let output = dir.join("out.mp3");

    let (code, stdout, stderr) = run_conversion(&input, &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "a non-WebM input must fail the conversion with exit 1 (§1.3, §5.1)"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stderr.contains("not a supported media container"),
        "the diagnostic must name the invalid-container problem (§1.3); got:\n{stderr}"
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

/// The width of an EBML VINT: the number of leading zero bits of its
/// first byte, plus one — the one rule a size field needs here.
fn ebml_vint_width(first_byte: u8) -> usize {
    let mut width = 1;
    let mut marker = 0x80u8;
    while first_byte & marker == 0 {
        width += 1;
        marker >>= 1;
    }
    width
}

/// A copy of `source` that fails the conversion *mid-stream*, the
/// deterministic method this suite uses to force a partial output:
///
/// 1. the root `Segment` element's size VINT is rewritten to EBML's
///    "unknown" size (its width preserved, every value bit set), so
///    the Matroska reader can no longer reject the file up front for
///    its declared extent running past the end;
/// 2. the copy is truncated to `keep` bytes — mid-Cluster for the
///    fixtures, which hold header and tracks in the first few
///    kilobytes and clusters for the rest — so the probe and the
///    stream discovery succeed, packets flow, and the demuxer only
///    then runs into the end of the file in the middle of an element.
///
/// The byte positions are *parsed*, not hardcoded: the EBML header's
/// own size VINT leads to the `Segment` element, whose ID is checked
/// before its size is patched — the surgery fails loudly on anything
/// but the expected structure. (The unmodified fixture's `Segment`
/// declares its exact extent; any naive truncation fails the probe
/// instead, which would make a `.part`-cleanup test pass for the
/// wrong reason — hence the surgery.)
fn mid_stream_failure_copy(source: &[u8], keep: usize) -> Vec<u8> {
    // The EBML header: the 4-byte magic and its own size VINT.
    assert_eq!(&source[0..4], &[0x1A, 0x45, 0xDF, 0xA3], "the EBML magic");
    let header_size_width = ebml_vint_width(source[4]);
    let header_size = {
        let first = (source[4] & !(0x80u8 >> (header_size_width - 1))) as u64;
        let mut size = first;
        for &byte in &source[5..4 + header_size_width] {
            size = (size << 8) | u64::from(byte);
        }
        usize::try_from(size).expect("the EBML header size fits the address space")
    };
    let segment = 4 + header_size_width + header_size;

    // The root Segment element: its ID, then the size VINT to patch.
    assert_eq!(
        &source[segment..segment + 4],
        &[0x18, 0x53, 0x80, 0x67],
        "the root element must be the Matroska Segment"
    );
    let size_vint = segment + 4;
    let width = ebml_vint_width(source[size_vint]);

    let mut copy = source.to_vec();
    // "Unknown" size: keep the marker byte (and so the width), set
    // every value bit — `01 FF FF FF FF FF FF FF` for a width-8 VINT.
    copy[size_vint + 1..size_vint + width].fill(0xFF);
    copy.truncate(keep);
    copy
}

/// §5.1 + §5.2 — a conversion that fails *after* the partial output
/// exists leaves nothing behind: exit 1, the mid-failure diagnostic
/// on stderr, and neither the output file nor the `.part` file
/// survives the run.
///
/// The failure is forced deterministically (see
/// [`mid_stream_failure_copy`]): the corrupted copy opens as WebM —
/// the conversion has already created the `.part` file and is decoding
/// into the pipeline — and only then hits the end of the file
/// mid-element, the I/O failure the diagnostic names. The asserted
/// `unexpected end of file` wording is the evidence the failure struck
/// *mid-stream*: had the corruption broken the probe instead, the
/// diagnostic would be the §1.3 invalid-container message.
#[test]
fn mid_conversion_failure_removes_the_partial_output() {
    let dir = scratch_dir("partial-cleanup");
    let source =
        std::fs::read(fixture_path("opus+vp9.webm")).expect("the fixture must be readable");
    // Keep 55,000 of the 86,473 bytes: well past the header, tracks,
    // and first clusters, and well short of the end — the demuxer runs
    // into the missing bytes only after packets have flowed.
    let input = dir.join("truncated-mid-cluster.webm");
    std::fs::write(&input, mid_stream_failure_copy(&source, 55_000))
        .expect("the corrupted copy must be writable");
    let output = dir.join("out.mp3");

    let (code, stdout, stderr) = run_conversion(&input, &output);
    let output_exists = output.exists();
    let part_exists = part_path(&output).exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        code,
        Some(1),
        "a mid-conversion failure must exit 1 (§5.1); stderr was:\n{stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the diagnostic must carry the error: prefix; got:\n{stderr}"
    );
    assert!(
        stderr.contains("unexpected end of file"),
        "the failure must be the mid-stream end of file, proving the run died after the output \
         lifecycle began; got:\n{stderr}"
    );
    assert!(
        !stderr.contains("not a supported media container"),
        "the corrupted copy must pass the probe — a probe failure would make this test pass for \
         the wrong reason; got:\n{stderr}"
    );
    assert!(
        stdout.is_empty(),
        "stdout must stay byte-empty on failure (§5.4); stdout was:\n{stdout}"
    );
    assert!(
        !output_exists,
        "the partial output must be removed before exiting (§5.2)"
    );
    assert!(
        !part_exists,
        "the .part file must be removed before exiting (§5.2)"
    );
}
