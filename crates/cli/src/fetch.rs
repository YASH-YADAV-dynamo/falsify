//! Making sure candles are cached, with a progress bar only when something downloads.

use std::time::Duration;

use falsify_core::{CandleKind, Interval};
use falsify_data::{Bybit, EnsureReport, Progress, Store, ensure, ensure_kind};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};

use crate::error::Res;
use crate::mascot::{self, Spinner};
use crate::ui;

pub fn ensure_range(store: &mut Store, symbol: &str, interval: Interval, from_ms: i64, to_ms: i64) -> Res<EnsureReport> {
    let label = format!("downloading {symbol} {interval}");
    with_bar(&label, "candles", |on_progress| ensure(store, &Bybit::new(), symbol, interval, from_ms, to_ms, on_progress))
}

/// Same as `ensure_range` for mark, index or premium candles.
pub fn ensure_kind_range(
    store: &mut Store,
    kind: CandleKind,
    symbol: &str,
    interval: Interval,
    from_ms: i64,
    to_ms: i64,
) -> Res<EnsureReport> {
    let label = format!("downloading {symbol} {} {interval}", kind.label());
    with_bar(&label, "candles", |on_progress| {
        ensure_kind(store, &Bybit::new(), kind, symbol, interval, from_ms, to_ms, on_progress)
    })
}

/// Runs `work` and draws a progress bar, but only if it reports progress (that is, downloads).
/// On a terminal Fal looks on above the bar, unless a spinner from the caller is already there.
pub fn with_bar<T>(
    label: &str,
    unit: &str,
    work: impl FnOnce(&mut dyn FnMut(Progress)) -> falsify_core::Result<T>,
) -> Res<T> {
    let mut shown: Option<(ProgressBar, Option<Spinner>)> = None;
    let out = {
        let mut on_progress = |p: Progress| {
            if p.total == 0 {
                return;
            }
            let (bar, _) = shown.get_or_insert_with(|| start(label, unit));
            bar.set_length(p.total as u64);
            bar.set_position(p.done as u64);
        };
        work(&mut on_progress)
    };
    if let Some((bar, spinner)) = shown {
        bar.finish_and_clear();
        drop(spinner);
    }
    Ok(out?)
}

fn start(label: &str, unit: &str) -> (ProgressBar, Option<Spinner>) {
    let own_line = mascot::animated() && !mascot::spinner_active();
    let spinner = own_line.then(|| mascot::thinking(label));
    let bar = mascot::attach(ProgressBar::new(0).with_style(bar_style(unit, !own_line, mascot::animated())));
    if !own_line {
        bar.set_message(label.to_string());
    }
    (bar, spinner)
}

/// The bar line. `with_label` adds the message in front; `fancy` picks eighth-blocks over ASCII.
pub fn bar_template(unit: &str, with_label: bool) -> String {
    let label = if with_label { "{msg}  " } else { "" };
    format!("  {label}{{bar:28.green/dim}} {{percent:>3}}%  {{human_pos}}/{{human_len}} {unit}  {{rate}}  eta {{eta}}")
}

pub fn bar_chars(fancy: bool) -> &'static str {
    if fancy { "█▉▊▋▌▍▎▏░" } else { "#>-" }
}

fn bar_style(unit: &str, with_label: bool, fancy: bool) -> ProgressStyle {
    ProgressStyle::with_template(&bar_template(unit, with_label))
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .with_key("rate", |state: &ProgressState, w: &mut dyn std::fmt::Write| {
            let _ = w.write_str(&rate_text(state.per_sec(), state.elapsed()));
        })
        .progress_chars(bar_chars(fancy))
}

/// "6,400/s", or a dash while the first samples are too noisy to trust.
pub fn rate_text(per_sec: f64, elapsed: Duration) -> String {
    if per_sec.is_finite() && per_sec > 0.0 && elapsed >= Duration::from_millis(500) {
        format!("{}/s", ui::count(per_sec.round() as usize))
    } else {
        "-/s".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_parse_with_and_without_a_label() {
        for label in [true, false] {
            assert!(ProgressStyle::with_template(&bar_template("candles", label)).is_ok());
        }
        assert!(bar_template("candles", true).contains("{msg}"));
        assert!(!bar_template("candles", false).contains("{msg}"));
        assert!(bar_template("candles", false).ends_with("eta {eta}"));
    }

    #[test]
    fn rate_waits_for_a_steady_sample() {
        assert_eq!(rate_text(6372.19, Duration::from_secs(2)), "6,372/s");
        assert_eq!(rate_text(4_873_355.0, Duration::from_millis(10)), "-/s");
        assert_eq!(rate_text(f64::NAN, Duration::from_secs(5)), "-/s");
        assert_eq!(rate_text(0.0, Duration::from_secs(5)), "-/s");
    }

    #[test]
    fn bar_characters_are_ascii_when_not_fancy() {
        assert!(bar_chars(false).is_ascii());
        assert_eq!(bar_chars(true).chars().count(), 9);
        assert_eq!(bar_chars(false).chars().count(), 3);
    }
}
