//! The shared look. Every command takes its colours, rules and bars from here.
//!
//! Named styles: `good`, `bad`, `warn`, `dim`, `accent`, `heading` (each `&str -> String`).
//! Colour is on only for a terminal (see `ui::init_color`); piped or `NO_COLOR` output is plain.
//!
//! Layout: `width()` (terminal columns, 40..=100, 80 when unknown), `header(title)` (a one-line
//! rule), `truncate(text, max)`, `bar(fraction, width)` (eighth-block bar), `status_line` and
//! `grade` (pick a tone from a threshold).

use std::sync::atomic::{AtomicBool, Ordering};

use console::{Style, Term, measure_text_width, truncate_str};

use crate::ui::pad_right;

static COLOR: AtomicBool = AtomicBool::new(false);

pub fn set_color(on: bool) {
    COLOR.store(on, Ordering::Relaxed);
}

pub fn color_on() -> bool {
    COLOR.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Good,
    Bad,
    Warn,
    Dim,
    Accent,
    Heading,
}

impl Tone {
    fn style(self) -> Style {
        match self {
            Tone::Good => Style::new().green(),
            Tone::Bad => Style::new().red(),
            Tone::Warn => Style::new().yellow(),
            Tone::Dim => Style::new().dim(),
            Tone::Accent => Style::new().cyan(),
            Tone::Heading => Style::new().bold(),
        }
    }

    pub fn paint(self, s: &str) -> String {
        paint_with(color_on(), self, s)
    }
}

fn paint_with(on: bool, tone: Tone, s: &str) -> String {
    if on { tone.style().force_styling(true).apply_to(s).to_string() } else { s.to_string() }
}

pub fn good(s: &str) -> String {
    Tone::Good.paint(s)
}

pub fn bad(s: &str) -> String {
    Tone::Bad.paint(s)
}

pub fn warn(s: &str) -> String {
    Tone::Warn.paint(s)
}

pub fn dim(s: &str) -> String {
    Tone::Dim.paint(s)
}

pub fn accent(s: &str) -> String {
    Tone::Accent.paint(s)
}

pub fn heading(s: &str) -> String {
    Tone::Heading.paint(s)
}

/// Good at or above `good_at`, bad below `bad_below`, warn in between.
pub fn grade(value: f64, good_at: f64, bad_below: f64) -> Tone {
    if value >= good_at {
        Tone::Good
    } else if value < bad_below {
        Tone::Bad
    } else {
        Tone::Warn
    }
}

// ---- layout ----

/// Terminal columns, kept between 40 and 100; 80 when there is no terminal.
pub fn width() -> usize {
    let cols = Term::stdout().size_checked().map_or(80, |(_, c)| usize::from(c));
    cols.clamp(40, 100)
}

/// Cuts `s` to `max` columns, ending in an ellipsis when something was removed.
pub fn truncate(s: &str, max: usize) -> String {
    if measure_text_width(s) <= max { s.to_string() } else { truncate_str(s, max, "…").into_owned() }
}

/// "── title ─────" exactly `width` columns wide.
pub fn rule(title: &str, width: usize) -> String {
    let title = truncate(title, width.saturating_sub(4));
    let tail = "─".repeat(width.saturating_sub(measure_text_width(&title) + 4));
    format!("{} {} {}", dim("──"), heading(&title), dim(&tail))
}

/// The title line of a screen.
pub fn header(title: &str) -> String {
    rule(title, width().min(72))
}

const EIGHTHS: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];

/// A horizontal bar of exactly `width` columns, filled to `fraction` in eighths of a cell.
pub fn bar(fraction: f64, width: usize) -> String {
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let eighths = (f * width as f64 * 8.0).round() as usize;
    let mut out = "█".repeat(eighths / 8);
    if eighths % 8 > 0 {
        out.push(EIGHTHS[eighths % 8 - 1]);
    }
    let used = out.chars().count();
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

pub fn check(ok: bool) -> String {
    if ok { good("✓") } else { dim("·") }
}

/// "  ✓ database  /path" (or "  · ai        none").
pub fn status_line(ok: bool, label: &str, detail: &str) -> String {
    format!("  {} {}  {detail}", check(ok), pad_right(label, 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painting_uses_standard_codes_only_when_on() {
        assert_eq!(paint_with(true, Tone::Good, "x"), "\x1b[32mx\x1b[0m");
        assert_eq!(paint_with(true, Tone::Bad, "x"), "\x1b[31mx\x1b[0m");
        assert_eq!(paint_with(true, Tone::Warn, "x"), "\x1b[33mx\x1b[0m");
        assert_eq!(paint_with(true, Tone::Dim, "x"), "\x1b[2mx\x1b[0m");
        assert_eq!(paint_with(true, Tone::Accent, "x"), "\x1b[36mx\x1b[0m");
        assert_eq!(paint_with(true, Tone::Heading, "x"), "\x1b[1mx\x1b[0m");
        for tone in [Tone::Good, Tone::Bad, Tone::Warn, Tone::Dim, Tone::Accent, Tone::Heading] {
            assert_eq!(paint_with(false, tone, "x"), "x");
        }
    }

    #[test]
    fn named_styles_are_plain_when_colour_is_off() {
        assert!(!color_on());
        assert_eq!(good("a"), "a");
        assert_eq!(heading("a"), "a");
    }

    #[test]
    fn grading_has_three_bands() {
        assert_eq!(grade(0.97, 0.95, 0.5), Tone::Good);
        assert_eq!(grade(0.95, 0.95, 0.5), Tone::Good);
        assert_eq!(grade(0.7, 0.95, 0.5), Tone::Warn);
        assert_eq!(grade(0.2, 0.95, 0.5), Tone::Bad);
    }

    #[test]
    fn truncation_adds_an_ellipsis_only_when_needed() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdefghij", 6), "abcde…");
        assert_eq!(truncate("abcdefghij", 10), "abcdefghij");
    }

    #[test]
    fn rules_fill_the_width() {
        assert_eq!(rule("ab", 10), "── ab ────");
        assert_eq!(rule("a very long title indeed", 12).chars().count(), 12);
        assert!(width() >= 40 && width() <= 100);
    }

    #[test]
    fn bars_fill_in_eighths() {
        assert_eq!(bar(0.5, 4), "██  ");
        assert_eq!(bar(1.0, 3), "███");
        assert_eq!(bar(0.0, 3), "   ");
        assert_eq!(bar(0.5625, 2), "█▏");
        assert_eq!(bar(f64::NAN, 2), "  ");
        assert_eq!(bar(7.0, 2), "██");
        assert_eq!(bar(0.3, 10).chars().count(), 10);
    }

    #[test]
    fn status_lines_use_check_marks() {
        assert_eq!(status_line(true, "database", "/x/db"), "  ✓ database  /x/db");
        assert_eq!(status_line(false, "ai", "none"), "  · ai        none");
    }
}
