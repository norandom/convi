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

/// Convert WebM, MP4 or MP3 media to another format.
///
/// The output format is inferred from the output file extension: `.mp3`
/// and `.ogg` produce audio files, `.mp4` and `.mkv` video files.
/// Which inputs feed which outputs is the converter's matrix —
/// `convi input output` names both and a refused pair fails with a
/// diagnostic saying why.
#[derive(Parser, Debug)]
#[command(name = "convi", version, about, long_about = None)]
pub struct Args {
    /// Input file (WebM/Matroska, MP4 or MP3)
    pub input: PathBuf,

    /// Output file; format inferred from extension (.mp3 | .mp4 | .ogg | .mkv)
    pub output: PathBuf,
}
