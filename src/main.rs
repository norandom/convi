//! `convi` — a single-binary command-line converter that turns WebM
//! recordings into MP3 (audio) or MP4 (video) files.
//!
//! Task 1.3 scope: `main` parses the two positional paths via [`cli::Args`]
//! and a successful parse is a successful run (exit 0). `--help` and usage
//! errors are handled inside clap's parse with its default exit codes: 0
//! for help (requirements.md §4.4), 2 for usage errors (§4.5). Conversion
//! errors get their stderr diagnostics and exit-code mapping in task 1.4,
//! and the `convert()` dispatch over the parsed paths is wired in task 5.2.

mod cli;

use clap::Parser;

fn main() {
    // Task 5.2 feeds these paths into the conversion dispatch; until then
    // the parse result is deliberately unused beyond being accepted.
    let _args = cli::Args::parse();
}
