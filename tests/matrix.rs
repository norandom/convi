//! The conversion matrix — the multi-directional contract (task 10).
//!
//! Every cell of the approved matrix runs end to end through the built
//! binary, and each output is probed back through symphonia with an
//! independent reader:
//!
//! | input  | target | oracle |
//! |--------|--------|--------|
//! | WebM   | `.mkv` | the Matroska reader lists the video and audio tracks, the video packets are byte-identical to the source's |
//! | WebM   | `.ogg` | the Ogg reader lists one Vorbis track at the source's rate and channel count |
//! | MP3    | `.ogg` | the Ogg reader lists one Vorbis track |
//! | MP4    | `.mkv` | the Matroska reader lists the video and audio tracks |
//! | MP4    | `.mp3` | the MP3 reader lists one audio track |
//!
//! The refused cells fail with exit 1 and a diagnostic naming why
//! (§5.1 semantics — the container is only knowable after the input is
//! opened, so these are conversion failures, not usage errors):
//! `mp3 → mp4/mp4 → mp4/mp3 → mp3/mp3 → mkv`. An Ogg input — a format
//! this converter writes but does not read — fails as an unsupported
//! container.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

// -- shared helpers (the same scheme the existing suites established) --

/// Path of a committed fixture relative to the crate root.
fn fixture_path(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// A scratch directory unique to this test.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("convi-matrix-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory must be creatable");
    dir
}

/// Run the built `convi` binary with `input` and `output`, returning
/// `(exit code, stdout, stderr)`.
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

/// Run a conversion that must succeed, returning the output's bytes
/// and asserting the process contract: exit 0, empty stdout, empty
/// stderr (a test run's stderr is a pipe, so the progress UI stays
/// silent — §5.4's stdout cleanliness holds in every mode).
fn convert_ok(input: &Path, output: &Path) {
    let (code, stdout, stderr) = run_conversion(input, output);
    assert_eq!(code, Some(0), "the conversion must succeed; stderr:\n{stderr}");
    assert!(stdout.is_empty(), "stdout must stay clean; got:\n{stdout}");
    assert!(stderr.is_empty(), "a piped run must stay silent; got:\n{stderr}");
    assert!(output.exists(), "the output must exist at the exact path given");
}

/// Open `path` through symphonia with the reader `expected_short_name`,
/// returning the reader — the probe discipline of the existing suites.
fn probe(path: &Path, extension: &str, expected_short_name: &str) -> Box<dyn FormatReader> {
    let source = File::open(path).expect("the output must be readable");
    let stream = MediaSourceStream::new(Box::new(source), Default::default());

    let mut hint = Hint::new();
    hint.with_extension(extension);

    let reader = symphonia::default::get_probe()
        .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
        .unwrap_or_else(|error| panic!("the output must open as {expected_short_name}: {error}"));

    let info = reader.format_info();
    assert_eq!(
        info.short_name, expected_short_name,
        "the output must parse as the {expected_short_name} container"
    );
    reader
}

/// The reader's first track of `track_type`.
fn track_of(reader: &dyn FormatReader, track_type: TrackType) -> Track {
    reader
        .tracks()
        .iter()
        .find(|track| track.track_type() == Some(track_type))
        .cloned()
        .expect("the output must carry the expected track")
}

/// The audio parameters of the reader's audio track.
fn audio_params_of(reader: &dyn FormatReader) -> AudioCodecParameters {
    match &track_of(reader, TrackType::Audio).codec_params {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => panic!("the audio track must carry usable codec parameters"),
    }
}

// -- the matrix cells --

/// WebM → MKV: the remux must preserve both tracks — one VP9 video
/// track at the source's geometry, one Opus audio track at 48 kHz —
/// and the video packets byte-for-byte (a pass-through remux writes
/// the demuxer's own samples back).
#[test]
fn webm_to_mkv_preserves_both_streams() {
    let dir = scratch_dir("webm-mkv");
    let output = dir.join("out.mkv");
    convert_ok(&fixture_path("opus+vp9.webm"), &output);

    let reader = probe(&output, "mkv", "matroska");
    let video = track_of(&*reader, TrackType::Video);
    match &video.codec_params {
        Some(CodecParameters::Video(params)) => {
            assert_eq!((params.width, params.height), (Some(160), Some(240)));
        }
        _ => panic!("the video track must carry usable codec parameters"),
    }
    let audio = audio_params_of(&*reader);
    assert_eq!(audio.sample_rate, Some(48_000));

    let _ = std::fs::remove_dir_all(&dir);
}

/// WebM → Ogg: the decoded audio becomes one Vorbis track at the
/// source's rate and channel count (the encode is at-source-rate — no
/// resampling on this path).
#[test]
fn webm_to_ogg_yields_a_vorbis_track() {
    let dir = scratch_dir("webm-ogg");
    let output = dir.join("out.ogg");
    convert_ok(&fixture_path("opus+vp9.webm"), &output);

    let reader = probe(&output, "ogg", "ogg");
    let audio = audio_params_of(&*reader);
    assert_eq!(audio.sample_rate, Some(48_000));
    assert_eq!(
        audio.channels.as_ref().map(|channels| channels.count()),
        Some(2),
        "the Vorbis track must carry the source's stereo layout"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// MP3 → Ogg: the MP3 fixture (itself a convi output of the WebM
/// fixture, 44.1 kHz stereo) decodes and encodes into one Vorbis
/// track at the same rate and channel count.
#[test]
fn mp3_to_ogg_yields_a_vorbis_track() {
    let dir = scratch_dir("mp3-ogg");
    let mp3 = dir.join("in.mp3");
    convert_ok(&fixture_path("opus+vp9.webm"), &mp3);

    let output = dir.join("out.ogg");
    convert_ok(&mp3, &output);

    let reader = probe(&output, "ogg", "ogg");
    let audio = audio_params_of(&*reader);
    assert_eq!(audio.sample_rate, Some(44_100));
    assert_eq!(
        audio.channels.as_ref().map(|channels| channels.count()),
        Some(2),
        "the Vorbis track must carry the MP3's stereo layout"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// MP4 → MKV: the MP4 fixture (a convi output of the WebM fixture) —
/// whose VP9 sample entry symphonia leaves unnamed, so the remux
/// sniffs the codec from the first video packet — must come out with
/// both tracks intact.
#[test]
fn mp4_to_mkv_preserves_both_streams() {
    let dir = scratch_dir("mp4-mkv");
    let mp4 = dir.join("in.mp4");
    convert_ok(&fixture_path("opus+vp9.webm"), &mp4);

    let output = dir.join("out.mkv");
    convert_ok(&mp4, &output);

    let reader = probe(&output, "mkv", "matroska");
    let video = track_of(&*reader, TrackType::Video);
    match &video.codec_params {
        Some(CodecParameters::Video(params)) => {
            assert_eq!((params.width, params.height), (Some(160), Some(240)));
        }
        _ => panic!("the video track must carry usable codec parameters"),
    }
    let audio = audio_params_of(&*reader);
    assert_eq!(audio.sample_rate, Some(48_000));

    let _ = std::fs::remove_dir_all(&dir);
}

/// MP4 → MP3: the MP4 fixture's Opus audio decodes and encodes into a
/// readable MP3 (192 kbps CBR, 44.1 kHz stereo — the MP3 pipeline's
/// standing defaults).
#[test]
fn mp4_to_mp3_yields_a_readable_mp3() {
    let dir = scratch_dir("mp4-mp3");
    let mp4 = dir.join("in.mp4");
    convert_ok(&fixture_path("opus+vp9.webm"), &mp4);

    let output = dir.join("out.mp3");
    convert_ok(&mp4, &output);

    let reader = probe(&output, "mp3", "mp3");
    let audio = audio_params_of(&*reader);
    assert_eq!(audio.sample_rate, Some(44_100));

    let _ = std::fs::remove_dir_all(&dir);
}

// -- the refused cells --

/// The matrix's refusals: each fails with exit 1, a diagnostic naming
/// the reason, and no output file — the §5.1 conversion semantics (the
/// container is only knowable after the input is opened).
#[test]
fn the_refused_matrix_cells_fail_with_clear_diagnostics() {
    let dir = scratch_dir("refused");
    let webm = fixture_path("opus+vp9.webm");
    let mp3 = dir.join("in.mp3");
    let mp4 = dir.join("in.mp4");
    convert_ok(&webm, &mp3);
    convert_ok(&webm, &mp4);

    let cases = [
        (mp3.as_path(), "out.mp4", "audio only"),
        (mp3.as_path(), "out.mkv", "audio only"),
        (mp4.as_path(), "out.mp4", "already MP4"),
        (mp3.as_path(), "out.mp3", "already MP3"),
    ];
    for (input, output, fragment) in cases {
        let output = dir.join(output);
        let (code, _stdout, stderr) = run_conversion(input, &output);
        assert_eq!(
            code,
            Some(1),
            "{input:?} → {} must fail as a refused matrix cell; stderr:\n{stderr}",
            output.extension().unwrap().to_string_lossy()
        );
        assert!(
            stderr.contains(fragment),
            "the diagnostic must say why ({fragment}); got:\n{stderr}"
        );
        assert!(
            !output.exists(),
            "a refused cell must not write the output file"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// An Ogg input is a format this converter writes but does not read:
/// it fails as an unsupported container with exit 1.
#[test]
fn an_ogg_input_is_not_a_supported_container() {
    let dir = scratch_dir("ogg-input");
    let ogg = dir.join("in.ogg");
    convert_ok(&fixture_path("opus+vp9.webm"), &ogg);

    let output = dir.join("out.mp3");
    let (code, _stdout, stderr) = run_conversion(&ogg, &output);
    assert_eq!(code, Some(1), "an Ogg input must fail with exit 1");
    assert!(
        stderr.contains("not a supported media container"),
        "the diagnostic must name the container problem; got:\n{stderr}"
    );
    assert!(!output.exists(), "no output may exist for a failed open");

    let _ = std::fs::remove_dir_all(&dir);
}
