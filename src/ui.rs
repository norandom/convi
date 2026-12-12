//! Terminal progress UI for conversions (indicatif) — stderr-only and
//! terminal-gated.
//!
//! The design keeps two standing contracts of requirements.md §5 intact:
//!
//! * **stdout stays clean** (§5.4): every frame indicatif draws goes to
//!   stderr, so scripting around stdout is unaffected.
//! * **non-interactive runs stay silent**: a piped or redirected stderr is
//!   not a terminal, so [`Ui::detect`] yields a disabled [`Ui`] whose every
//!   method is a no-op. The existing tests — and every CI invocation —
//!   keep the exact byte-for-byte silence they pin today. A human at a
//!   terminal, on the other hand, gets a stage line and a byte-accurate
//!   progress bar for the long stages instead of silence.
//!
//! The progress denominator is the input file's byte size: the demuxer
//! consumes the file strictly front-to-back, so "bytes read of the input"
//! is an honest, monotonic progress measure for both pipelines (the MP3
//! decode and the MP4 remux are both single passes over the file; the
//! Vorbis MP4 shape is two passes, each with its own labeled bar). The
//! numerator comes from [`MediaInput::bytes_consumed`]
//! ([`crate::input`]), which counts inside the reader symphonia actually
//! pulls from — never a guess from packet timestamps.

use std::io::{self, IsTerminal, Write};

use indicatif::{ProgressBar, ProgressStyle};

/// The terminal UI of one conversion, or the no-op it degrades to when
/// stderr is not a terminal.
pub(crate) struct Ui {
    /// Whether anything is drawn at all: true only when stderr is a
    /// terminal (the human case). All methods are no-ops otherwise, which
    /// is what keeps piped and CI runs silent.
    enabled: bool,
    /// The one indicatif bar alive at a time — a spinner for a stage
    /// without a known length, a byte bar for a pass over the input.
    bar: Option<ProgressBar>,
}

impl Ui {
    /// The UI for this process's stderr: enabled when stderr is a
    /// terminal, disabled (silent) otherwise.
    pub(crate) fn detect() -> Ui {
        Ui {
            enabled: io::stderr().is_terminal(),
            bar: None,
        }
    }

    /// The always-silent UI: what the pipelines' unit tests inject, and
    /// any future caller that wants conversion without a display.
    #[cfg(test)]
    pub(crate) fn disabled() -> Ui {
        Ui {
            enabled: false,
            bar: None,
        }
    }

    /// Whether anything is drawn.
    #[cfg(test)]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Replace the current display with a stage spinner carrying `msg` —
    /// for work whose length is not known (opening the file, encoding the
    /// in-memory PCM). The spinner advances on [`Ui::tick`].
    pub(crate) fn stage(&mut self, msg: &str) {
        if !self.enabled {
            return;
        }
        self.retire();
        let spinner = ProgressBar::new_spinner();
        spinner.set_style(
            ProgressStyle::with_template("{spinner} {msg}")
                .expect("the stage template is a valid indicatif template"),
        );
        spinner.set_message(msg.to_owned());
        self.bar = Some(spinner);
    }

    /// Replace the current display with a byte progress bar for one pass
    /// over the input: `len` is the input's size in bytes, advanced by
    /// [`Ui::set_bytes`].
    pub(crate) fn begin_pass(&mut self, msg: &str, len: u64) {
        if !self.enabled {
            return;
        }
        self.retire();
        let bar = ProgressBar::new(len.max(1));
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner} {msg} {bytes}/{total_bytes} ({bytes_per_sec}, {eta})",
            )
            .expect("the pass template is a valid indicatif template")
            .progress_chars("=>-"),
        );
        bar.set_message(msg.to_owned());
        self.bar = Some(bar);
    }

    /// Advance the current bar to `pos` bytes of the input, redrawing at
    /// most once per percent (see [`should_redraw`]).
    pub(crate) fn set_bytes(&mut self, pos: u64) {
        if !self.enabled {
            return;
        }
        let Some(bar) = self.bar.as_ref() else {
            return;
        };
        if should_redraw(bar.position(), pos, bar.length().unwrap_or(0)) {
            bar.set_position(pos);
        }
    }

    /// Advance the current stage spinner one frame.
    pub(crate) fn tick(&mut self) {
        if !self.enabled {
            return;
        }
        if let Some(bar) = self.bar.as_ref() {
            bar.tick();
        }
    }

    /// Clear the display and print the conversion's final line — the only
    /// success output convi ever produces, on stderr, in the terminal case
    /// only.
    pub(crate) fn finish_line(&mut self, msg: &str) {
        if !self.enabled {
            return;
        }
        self.retire();
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "{msg}");
    }

    /// Take the current bar out of the display without printing anything:
    /// the next display starts clean, and a disabled or cleared UI has
    /// nothing alive to leak into the final line.
    fn retire(&mut self) {
        if let Some(bar) = self.bar.take() {
            bar.finish_and_clear();
        }
    }
}

impl Drop for Ui {
    /// A conversion that ends without [`Ui::finish_line`] (an error path)
    /// must not leave a spinner or half-drawn bar on the terminal: the
    /// error diagnostic is the last thing the user should see.
    fn drop(&mut self) {
        self.retire();
    }
}

/// Whether a move from `pos` to `next` over an input of `len` bytes is far
/// enough to justify a redraw: at most once per percent of the input, plus
/// the final position, plus the very first draw.
fn should_redraw(pos: u64, next: u64, len: u64) -> bool {
    // An unknown length cannot be stepped through; draw every update.
    if len == 0 {
        return true;
    }
    let step = (len / 100).max(1);
    next == len || next.saturating_sub(pos) >= step
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disabled UI is fully silent: every method is callable and none
    /// draws — the property the piped/CI case (and the existing tests)
    /// depend on.
    #[test]
    fn a_disabled_ui_draws_nothing_and_never_panics() {
        let mut ui = Ui::disabled();
        assert!(!ui.is_enabled());
        ui.stage("opening");
        ui.begin_pass("decoding", 1_000);
        ui.set_bytes(999);
        ui.tick();
        ui.finish_line("done");
        assert!(ui.bar.is_none(), "a disabled UI must own no bar");
    }

    /// [`Ui::detect`] mirrors the process's stderr: in the test harness
    /// stderr is a pipe, so detection yields the silent UI.
    #[test]
    fn detect_yields_the_silent_ui_when_stderr_is_not_a_terminal() {
        assert!(!Ui::detect().is_enabled());
    }

    /// The redraw throttle: percent steps redraw, smaller moves do not,
    /// and the end of the input always does.
    #[test]
    fn redraws_happen_at_percent_steps_and_at_the_end() {
        let len = 1_000;
        assert!(
            !should_redraw(0, 5, len),
            "a sub-percent move must not redraw"
        );
        assert!(
            should_redraw(0, 10, len),
            "exactly one percent of the input redraws"
        );
        assert!(!should_redraw(10, 19, len), "short of the next percent");
        assert!(should_redraw(10, 20, len), "the next percent redraws");
        assert!(should_redraw(999, 1_000, len), "the end always redraws");
        assert!(should_redraw(0, 1, 0), "an unknown length redraws always");
    }
}
