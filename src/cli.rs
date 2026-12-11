//! Command-line interface of `convi` (requirements.md §4).
//!
//! This module defines the parsed shape of a `convi` invocation: the two
//! positional paths of §4.1. Parsing behaviour is clap's default contract:
//! `--help` prints usage to stdout and exits 0 (§4.4); a missing positional
//! prints a usage error to stderr and exits 2 (§4.5 and design.md's
//! "exactly two positional args" precondition).
//!
//! Task 1.3 scope: the paths only. The `Target` enum inferred from the
//! output extension (design.md, "CLI" — `.mp3` → MP3, `.mp4` → MP4,
//! anything else → usage error) is added with the converter dispatch in
//! task 5.1; mapping conversion errors to exit codes is task 1.4.

use std::path::PathBuf;

use clap::Parser;

/// Convert a WebM recording to MP3 audio or MP4 video.
///
/// The output format is inferred from the output file extension: `.mp3`
/// produces an MP3 audio file, `.mp4` an MP4 video file.
#[derive(Parser, Debug)]
#[command(name = "convi", version, about, long_about = None)]
pub struct Args {
    /// Input WebM file
    pub input: PathBuf,

    /// Output file; format inferred from extension (.mp3 | .mp4)
    pub output: PathBuf,
}
