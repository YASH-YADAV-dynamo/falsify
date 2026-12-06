//! Fal, a little candlestick who loves breaking ideas.
//!
//! ```text
//!      ╷
//!    ╭───╮   falsify 0.1.0
//!  ○─┤•ᴗ•│   test a trading idea before it costs you money
//!    ╰───╯
//!      ╵
//! ```
//!
//! For commands:
//! - `mascot::say(mood, "text")` prints one line with Fal's face.
//! - `mascot::react(mood, "text")` the same, but only on a terminal (an optional flourish).
//! - `let spin = mascot::thinking("working..."); ...; spin.finish_with(Mood::Happy, "done")`
//!   animates while work runs. Without a terminal there is no animation and no escape codes:
//!   `thinking` writes one plain line to stderr and `finish_with` one plain line to stdout.
//! - `mascot::attach(bar)` puts a progress bar under the spinner without the two fighting.

use std::io::IsTerminal;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

use crate::style::{self, Tone};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mood {
    Idle,
    Thinking,
    Happy,
    Worried,
    Celebrating,
}

impl Mood {
    /// The three characters inside the face.
    fn eyes(self) -> &'static str {
        match self {
            Mood::Idle => "•ᴗ•",
            Mood::Thinking => "•_•",
            Mood::Happy | Mood::Celebrating => "ᵔᴥᵔ",
            Mood::Worried => "ಠ_ಠ",
        }
    }

    /// One-line face: `(•ᴗ•)`.
    pub fn face(self) -> String {
        match self {
            Mood::Celebrating => format!("\\({})/", self.eyes()),
            _ => format!("({})", self.eyes()),
        }
    }

    /// Animation frames, all the same width.
    pub fn frames(self) -> &'static [&'static str] {
        match self {
            Mood::Idle => &["(•ᴗ•)", "(-ᴗ-)"],
            Mood::Thinking => &["(•_•)○  ", "(•_•) ○ ", "(•_•)  ○", "(•_•) ○ "],
            Mood::Happy => &["(ᵔᴥᵔ) ", "(ᵔᴥᵔ)♪"],
            Mood::Worried => &["(ಠ_ಠ) ", "(ಠ_ಠ);"],
            Mood::Celebrating => &["\\(ᵔᴥᵔ)/", "|(ᵔᴥᵔ)|", "/(ᵔᴥᵔ)\\"],
        }
    }

    fn tone(self) -> Tone {
        match self {
            Mood::Idle | Mood::Thinking => Tone::Accent,
            Mood::Happy | Mood::Celebrating => Tone::Good,
            Mood::Worried => Tone::Warn,
        }
    }
}

// ---- when to move ----

/// Animate only when both streams are terminals, colour is allowed and the terminal is not dumb.
pub fn should_animate(stdout_tty: bool, stderr_tty: bool, no_color: bool, term: Option<&str>) -> bool {
    stdout_tty && stderr_tty && !no_color && term != Some("dumb")
}

pub fn animated() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(test)
            && should_animate(
                std::io::stdout().is_terminal(),
                std::io::stderr().is_terminal(),
                std::env::var_os("NO_COLOR").is_some(),
                std::env::var("TERM").ok().as_deref(),
            )
    })
}

/// A person is looking at stdout: worth an optional reaction line.
pub fn interactive() -> bool {
    !cfg!(test) && std::io::stdout().is_terminal()
}

// ---- the art ----

/// Fal, five lines tall, wearing the face for `mood`.
pub fn art(mood: Mood) -> [String; 5] {
    let body = style::good;
    [
        format!("     {}", body("╷")),
        format!("   {}", body("╭───╮")),
        format!(" {}{}{}{}", style::dim("○─"), body("┤"), mood.tone().paint(mood.eyes()), body("│")),
        format!("   {}", body("╰───╯")),
        format!("     {}", body("╵")),
    ]
}

/// The welcome screen text: Fal beside the name, version and tagline.
pub fn banner_text() -> String {
    let [top, head, face, chin, foot] = art(Mood::Idle);
    let name = format!("{} {}", style::heading("falsify"), style::dim(env!("CARGO_PKG_VERSION")));
    let tagline = "test a trading idea before it costs you money";
    [top, format!("{head}   {name}"), format!("{face}   {tagline}"), chin, foot].join("\n")
}

pub fn banner() {
    println!("{}", banner_text());
}

// ---- one-liners ----

/// "(•ᴗ•) text", wrapped to the terminal width under the face.
pub fn say_line(mood: Mood, text: &str) -> String {
    let prefix = format!("{} ", mood.tone().paint(&mood.face()));
    ui::hanging(&prefix, text, style::width()).join("\n")
}

pub fn say(mood: Mood, text: &str) {
    println!("{}", say_line(mood, text));
}

/// `say`, but only when a person is looking at the terminal.
pub fn react(mood: Mood, text: &str) {
    if interactive() {
        say(mood, text);
    }
}

// ---- spinner ----

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// All animated bars live here, so a spinner and a download bar can share the screen.
fn multi() -> &'static MultiProgress {
    static MULTI: OnceLock<MultiProgress> = OnceLock::new();
    MULTI.get_or_init(MultiProgress::new)
}

/// Puts `bar` under any running spinner (a no-op when nothing animates).
pub fn attach(bar: ProgressBar) -> ProgressBar {
    if animated() { multi().add(bar) } else { bar }
}

pub fn spinner_active() -> bool {
    ACTIVE.load(Ordering::Relaxed) > 0
}

pub const SPINNER_TEMPLATE: &str = "{spinner:.cyan} {msg} {elapsed:.dim}";

fn spinner_style() -> ProgressStyle {
    let mut ticks: Vec<&str> = Mood::Thinking.frames().to_vec();
    ticks.push(Mood::Idle.frames()[0]);
    ProgressStyle::with_template(SPINNER_TEMPLATE).unwrap_or_else(|_| ProgressStyle::default_spinner()).tick_strings(&ticks)
}

/// Fal looks into it while work runs. Dropping it clears the line.
pub struct Spinner {
    bar: Option<ProgressBar>,
}

pub fn thinking(msg: &str) -> Spinner {
    if !animated() {
        eprintln!("{msg}...");
        return Spinner { bar: None };
    }
    let bar = multi().add(ProgressBar::new_spinner().with_style(spinner_style()));
    bar.set_message(msg.to_string());
    bar.enable_steady_tick(Duration::from_millis(120));
    ACTIVE.fetch_add(1, Ordering::Relaxed);
    Spinner { bar: Some(bar) }
}

impl Spinner {
    pub fn set_message(&self, msg: &str) {
        if let Some(bar) = &self.bar {
            bar.set_message(msg.to_string());
        }
    }

    /// Clears the spinner and prints nothing.
    pub fn finish(self) {}

    /// Clears the spinner, then one line: the face for `mood` and `text`.
    #[allow(dead_code)] // part of the helper API for other commands
    pub fn finish_with(self, mood: Mood, text: &str) {
        drop(self);
        say(mood, text);
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        if let Some(bar) = self.bar.take() {
            bar.finish_and_clear();
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOODS: [Mood; 5] = [Mood::Idle, Mood::Thinking, Mood::Happy, Mood::Worried, Mood::Celebrating];

    #[test]
    fn faces_match_the_mood() {
        assert_eq!(Mood::Idle.face(), "(•ᴗ•)");
        assert_eq!(Mood::Thinking.face(), "(•_•)");
        assert_eq!(Mood::Happy.face(), "(ᵔᴥᵔ)");
        assert_eq!(Mood::Worried.face(), "(ಠ_ಠ)");
        assert_eq!(Mood::Celebrating.face(), "\\(ᵔᴥᵔ)/");
    }

    #[test]
    fn every_mood_has_two_to_four_even_frames() {
        for mood in MOODS {
            let frames = mood.frames();
            assert!((2..=4).contains(&frames.len()), "{mood:?}");
            let width = frames[0].chars().count();
            assert!(frames.iter().all(|f| f.chars().count() == width), "{mood:?}");
            assert!(frames.iter().all(|f| !f.contains('\x1b')));
        }
    }

    #[test]
    fn every_first_frame_shows_the_moods_face() {
        for mood in MOODS {
            assert!(mood.frames()[0].starts_with(mood.face().trim_end_matches('/')), "{mood:?}");
        }
    }

    #[test]
    fn animation_needs_two_terminals_colour_and_a_real_term() {
        assert!(should_animate(true, true, false, Some("xterm")));
        assert!(should_animate(true, true, false, None));
        assert!(!should_animate(false, true, false, None));
        assert!(!should_animate(true, false, false, None));
        assert!(!should_animate(true, true, true, None));
        assert!(!should_animate(true, true, false, Some("dumb")));
        assert!(!animated() && !interactive());
    }

    #[test]
    fn plain_banner_is_stable_text() {
        let want = format!(
            "     ╷\n   ╭───╮   falsify {v}\n ○─┤•ᴗ•│   test a trading idea before it costs you money\n   ╰───╯\n     ╵",
            v = env!("CARGO_PKG_VERSION")
        );
        assert_eq!(banner_text(), want);
    }

    #[test]
    fn plain_say_is_stable_text() {
        assert_eq!(say_line(Mood::Happy, "all good"), "(ᵔᴥᵔ) all good");
        assert_eq!(say_line(Mood::Worried, "hmm"), "(ಠ_ಠ) hmm");
        assert_eq!(say_line(Mood::Celebrating, "yes"), "\\(ᵔᴥᵔ)/ yes");
    }

    #[test]
    fn plain_output_has_no_escape_bytes() {
        let mut all = banner_text();
        for mood in MOODS {
            all.push_str(&say_line(mood, "text"));
            all.extend(art(mood));
        }
        assert!(!all.contains('\x1b'));
    }

    #[test]
    fn every_art_line_is_the_same_shape() {
        for mood in MOODS {
            let art = art(mood);
            assert_eq!(art.len(), 5);
            assert_eq!(art[2].chars().count(), 8);
        }
    }

    #[test]
    fn long_text_wraps_under_the_face() {
        let line = say_line(Mood::Idle, &"word ".repeat(40));
        assert!(line.lines().count() > 1);
        assert!(line.lines().skip(1).all(|l| l.starts_with("      ")));
    }

    #[test]
    fn spinner_template_parses() {
        assert!(ProgressStyle::with_template(SPINNER_TEMPLATE).is_ok());
    }

    #[test]
    fn spinner_without_a_terminal_does_nothing_visible() {
        let spin = thinking("working");
        assert!(!spinner_active());
        spin.set_message("still working");
        spin.finish();
    }
}
