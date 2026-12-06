use clap::Args as ClapArgs;
use falsify_core::{BacktestConfig, Decimal, Interval, Metrics, Note, Params, Severity};
use falsify_data::Store;
use rust_decimal::prelude::ToPrimitive;

use crate::error::{CliError, Res};
use crate::mascot::{self, Mood};
use crate::range::{SpanArgs, fmt_date, now_ms, span_flags};
use crate::run::{DEFAULT_HOLDOUT_PCT, Outcome, Setup, equity_values, execute, find_strategy};
use crate::ui::{self, Align};
use crate::{repo, style};

#[derive(ClapArgs)]
pub struct Args {
    /// Strategy name (see: falsify strategies)
    strategy: String,
    /// Bybit symbol, e.g. BTCUSDT
    symbol: String,
    /// Candle length: 1m, 5m, 15m, 1h, 4h, 1d
    #[arg(long, default_value = "1h")]
    interval: Interval,
    #[command(flatten)]
    span: SpanArgs,
    /// Override a parameter, e.g. --param fast=10 (repeat for more)
    #[arg(long = "param", value_name = "NAME=VALUE")]
    params: Vec<String>,
    /// Fee per fill in basis points (default: Bybit taker, 5.5)
    #[arg(long, default_value = "5.5")]
    fee_bps: Decimal,
    /// Extra adverse price move per fill, in basis points
    #[arg(long, default_value = "2")]
    slippage_bps: Decimal,
    /// Position size as a multiple of equity
    #[arg(long, default_value = "1")]
    leverage: Decimal,
    /// Long or flat only
    #[arg(long)]
    no_short: bool,
    /// Also show a Sharpe that weights recent days more (half-life in days)
    #[arg(long, value_name = "DAYS")]
    half_life_days: Option<f64>,
    /// Percent of the newest data to seal away (0 turns it off)
    #[arg(long, default_value_t = DEFAULT_HOLDOUT_PCT, value_name = "PERCENT")]
    holdout: f64,
    /// Test on the sealed holdout. Do this once, when you are done tuning.
    #[arg(long = "final")]
    final_look: bool,
    /// Explain each note and how to fix it
    #[arg(long)]
    learn: bool,
}

pub fn run(a: Args) -> Res<()> {
    let info = find_strategy(&a.strategy)?;
    let symbol = repo::normalize_symbol(&a.symbol)?;
    let (from, to) = a.span.resolve(now_ms())?;

    let mut explicit = Params::new();
    for pair in &a.params {
        explicit.parse_pair(pair)?;
    }
    for (key, _) in explicit.iter() {
        if !info.defaults.iter().any(|(d, _)| d == key) {
            let known: Vec<&str> = info.defaults.iter().map(|(d, _)| *d).collect();
            return Err(CliError::new(format!("{} has no parameter '{key}'", info.name)).hint(format!("parameters: {}", known.join(", "))));
        }
    }
    check_ranges(&a)?;

    let mut setup = Setup::new(info, &symbol, a.interval, from, to);
    setup.params = info.resolve(&explicit);
    setup.explicit = explicit;
    setup.cfg.fee_bps = a.fee_bps;
    setup.cfg.slippage_bps = a.slippage_bps;
    setup.cfg.leverage = a.leverage;
    setup.cfg.allow_short = !a.no_short;
    setup.holdout_pct = a.holdout;
    setup.final_look = a.final_look;
    setup.half_life_days = a.half_life_days;

    let mut store = Store::open_default()?;
    let spin = mascot::thinking(&format!("testing {} on {} {}", info.name, symbol, a.interval));
    let out = execute(&mut store, &setup);
    spin.finish();
    render(&setup, &out?, a.learn);
    Ok(())
}

const LOSER_LINES: [&str; 3] = [
    "I tried to break it. It broke itself first.",
    "Falsified, and cheaply. That is the good kind of bad news.",
    "This idea did not survive contact with the data.",
];

/// How Fal feels about a result: celebrate only a clean holdout that agrees, never mock the user.
pub fn reaction(m: &Metrics, notes: &[Note], final_look: bool, previous_looks: u32) -> (Mood, &'static str) {
    let positive = m.total_return > 0.0 && m.sharpe > 0.0;
    let proven = positive && m.deflated_sharpe >= 0.95;
    if notes.iter().any(|n| n.severity == Severity::Stop) {
        (Mood::Worried, "A stop note: read it before you trust any of this.")
    } else if m.n_trades == 0 {
        (Mood::Idle, "It never traded. Try other parameters or a longer span.")
    } else if m.total_return < 0.0 && m.sharpe < 0.0 {
        (Mood::Happy, LOSER_LINES[m.n_trades % LOSER_LINES.len()])
    } else if proven && final_look && previous_looks == 0 {
        (Mood::Celebrating, "The sealed holdout agrees. This one survived.")
    } else if proven {
        (Mood::Happy, "Holding up so far. The sealed holdout is the real test.")
    } else if positive {
        (Mood::Happy, "A modest pass. Nothing broke yet, but it is not proof.")
    } else {
        (Mood::Idle, "Mixed result. Not enough here to say much either way.")
    }
}

fn check_ranges(a: &Args) -> Res<()> {
    if !(0.0..=90.0).contains(&a.holdout) {
        return Err(CliError::new("--holdout is a percent between 0 and 90").hint("the default is 20"));
    }
    if a.fee_bps.is_sign_negative() || a.slippage_bps.is_sign_negative() {
        return Err(CliError::new("fees and slippage cannot be negative"));
    }
    if a.leverage <= Decimal::ZERO {
        return Err(CliError::new("--leverage must be above 0").hint("1 means no leverage"));
    }
    if a.half_life_days.is_some_and(|h| !(h > 0.0)) {
        return Err(CliError::new("--half-life-days must be above 0"));
    }
    Ok(())
}

fn render(s: &Setup, o: &Outcome, learn: bool) {
    let m = &o.metrics;
    if s.final_look && o.previous_looks > 0 {
        eprintln!(
            "{}",
            ui::red(&format!(
                "WARNING: the holdout of {} on {} was already looked at {} time(s). It is no longer a clean test: treat this result as in-sample.",
                s.info.name, s.symbol, o.previous_looks
            ))
        );
    }
    let sealed_from = o.holdout_start_ms.map(fmt_date).unwrap_or_default();
    if !s.final_look && s.holdout_pct == 0.0 && o.holdout_start_ms.is_some() {
        eprintln!("note: --holdout 0 ignored: the holdout pinned on your first run (from {sealed_from}) stays sealed");
    }
    let scope = if s.final_look {
        format!("holdout {} candles from {sealed_from} (final look)", ui::count(o.tested_len))
    } else if o.holdout_len == 0 {
        format!("{} candles (no holdout)", ui::count(o.tested_len))
    } else {
        format!("in-sample {} candles (holdout {} sealed from {sealed_from})", ui::count(o.tested_len), ui::count(o.holdout_len))
    };
    let title = format!("{}  {} {}   {} -> {}", s.info.name, s.symbol, s.interval, fmt_date(o.first_ms), fmt_date(o.last_ms));
    println!("{}", style::header(&title));
    for line in ui::hanging("", &scope, style::width()) {
        println!("{line}");
    }
    let long_only = if s.cfg.allow_short { "" } else { "   long only" };
    println!(
        "{}   fee {} bps   slippage {} bps   x{}{long_only}",
        ui::params_line(&s.params),
        s.cfg.fee_bps,
        s.cfg.slippage_bps,
        s.cfg.leverage
    );
    println!();

    let row = |cells: [String; 4]| cells.to_vec();
    let mut rows = vec![
        row(["return".into(), ui::by_sign(ui::pct(m.total_return), m.total_return), "buy & hold".into(), ui::by_sign(ui::pct(o.bench_return), o.bench_return)]),
        row(["sharpe".into(), ui::by_sign(ui::num(m.sharpe, 2), m.sharpe), "deflated".into(), style::grade(m.deflated_sharpe, 0.95, 0.5).paint(&ui::num(m.deflated_sharpe, 2))]),
        row(["max drawdown".into(), ui::pct(-m.max_drawdown.abs()), "exposure".into(), ui::pct0(m.exposure)]),
        row(["trades".into(), m.n_trades.to_string(), "win rate".into(), if m.n_trades == 0 { "-".into() } else { ui::pct0(m.win_rate) }]),
    ];
    rows[1].push(ui::dim(&format!("(luck-adjusted, trial {})", o.trials)));
    rows[3].push(format!("profit factor {}", if m.profit_factor.is_finite() { ui::num(m.profit_factor, 1) } else { "-".into() }));
    if let (Some(recent), Some(days)) = (m.recent_weighted_sharpe, s.half_life_days) {
        rows.push(row(["recent sharpe".into(), ui::by_sign(ui::num(recent, 2), recent), "half-life".into(), format!("{days}d")]));
    }
    for line in ui::grid(&rows, &[Align::Left, Align::Right, Align::Left, Align::Right], 3) {
        println!("  {line}");
    }

    let initial = s.cfg.initial_equity;
    let start = initial.to_f64().unwrap_or(f64::NAN);
    let end = o.result.final_equity(initial).to_f64().unwrap_or(f64::NAN);
    let range = ui::dim(&format!("{} -> {}", ui::money(start), ui::money(end)));
    let spark_width = style::width().saturating_sub(40).clamp(12, 40);
    println!("\n  equity  {}   {range}\n", style::accent(&ui::sparkline(&equity_values(&o.result), spark_width)));
    print_notes(o, learn);
    println!();
    let (mood, line) = reaction(m, &o.notes, s.final_look, o.previous_looks);
    mascot::react(mood, line);
    ui::print_next(&next_command(s, o));
}

fn print_notes(o: &Outcome, learn: bool) {
    if o.notes.is_empty() {
        println!("  {}", ui::dim("no classic mistakes spotted"));
        return;
    }
    println!("  {}", style::heading("Notes"));
    for note in &o.notes {
        let marker = match note.severity {
            Severity::Stop => style::bad("x"),
            Severity::Warn => style::warn("!"),
            Severity::Info => ui::dim("i"),
        };
        println!("  {marker} {}", note.title);
        if learn {
            for (label, text) in [("why", &note.why), ("fix", &note.fix)] {
                for line in ui::hanging(&format!("      {label}: "), text, style::width()) {
                    println!("{line}");
                }
            }
        }
    }
    if !learn {
        println!("  {}", ui::dim("add --learn to see why and how to fix"));
    }
}

fn next_command(s: &Setup, o: &Outcome) -> String {
    let done = s.final_look || o.holdout_len == 0;
    if done {
        return format!("falsify review {} {}", s.info.name, s.symbol);
    }
    let cmd = final_command(s.info.name, &s.symbol, s.interval, (s.from_ms, s.to_ms), &s.explicit, &s.cfg, s.holdout_pct);
    format!("{cmd}    (once, when you are done tuning)")
}

/// The command that repeats this run on the sealed holdout. The span is pinned to dates so the
/// holdout boundary cannot drift if you come back on another day.
pub fn final_command(
    name: &str,
    symbol: &str,
    interval: Interval,
    span: (i64, i64),
    explicit: &Params,
    cfg: &BacktestConfig,
    holdout_pct: f64,
) -> String {
    let defaults = BacktestConfig::new(symbol, interval);
    let mut c = format!("falsify backtest {name} {symbol}");
    if interval != Interval::H1 {
        c.push_str(&format!(" --interval {interval}"));
    }
    c.push_str(&span_flags(span.0, span.1));
    for (k, v) in explicit.iter() {
        c.push_str(&format!(" --param {k}={v}"));
    }
    if cfg.fee_bps != defaults.fee_bps {
        c.push_str(&format!(" --fee-bps {}", cfg.fee_bps));
    }
    if cfg.slippage_bps != defaults.slippage_bps {
        c.push_str(&format!(" --slippage-bps {}", cfg.slippage_bps));
    }
    if cfg.leverage != defaults.leverage {
        c.push_str(&format!(" --leverage {}", cfg.leverage));
    }
    if !cfg.allow_short {
        c.push_str(" --no-short");
    }
    if (holdout_pct - DEFAULT_HOLDOUT_PCT).abs() > f64::EPSILON {
        c.push_str(&format!(" --holdout {holdout_pct}"));
    }
    c.push_str(" --final");
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::range::parse_date;

    fn span() -> (i64, i64) {
        (parse_date("2025-12-06").unwrap(), parse_date("2026-12-06").unwrap())
    }

    fn metrics(total_return: f64, sharpe: f64, deflated: f64) -> Metrics {
        Metrics { total_return, sharpe, deflated_sharpe: deflated, n_trades: 30, ..Metrics::default() }
    }

    fn note(severity: Severity) -> Note {
        Note { severity, title: "t".into(), why: String::new(), fix: String::new() }
    }

    #[test]
    fn celebrates_only_a_clean_holdout_that_agrees() {
        let strong = metrics(0.4, 1.8, 0.97);
        assert_eq!(reaction(&strong, &[], true, 0).0, Mood::Celebrating);
        assert_eq!(reaction(&strong, &[], false, 0).0, Mood::Happy, "in-sample alone is not enough");
        assert_eq!(reaction(&strong, &[], true, 2).0, Mood::Happy, "a holdout looked at before is not clean");
        assert_eq!(reaction(&metrics(0.4, 1.8, 0.94), &[], true, 0).0, Mood::Happy);
    }

    #[test]
    fn modest_passes_are_happy_not_celebrated() {
        assert_eq!(reaction(&metrics(0.1, 0.6, 0.55), &[], false, 0).0, Mood::Happy);
        assert_eq!(reaction(&metrics(0.1, 0.6, 0.55), &[], true, 0).0, Mood::Happy);
    }

    #[test]
    fn a_stop_note_worries_fal_even_on_a_great_result() {
        let notes = [note(Severity::Info), note(Severity::Stop)];
        assert_eq!(reaction(&metrics(0.4, 1.8, 0.99), &notes, true, 0).0, Mood::Worried);
        assert_eq!(reaction(&metrics(0.4, 1.8, 0.99), &[note(Severity::Warn)], true, 0).0, Mood::Celebrating);
    }

    #[test]
    fn clear_losers_get_dry_humour_and_never_mockery_of_the_user() {
        let (mood, line) = reaction(&metrics(-0.2, -0.9, 0.01), &[], false, 0);
        assert_eq!(mood, Mood::Happy);
        assert!(LOSER_LINES.contains(&line));
        assert!(LOSER_LINES.iter().all(|l| !l.contains("you ")));
    }

    #[test]
    fn untraded_and_mixed_results_stay_quiet() {
        let none = Metrics { n_trades: 0, ..Metrics::default() };
        assert_eq!(reaction(&none, &[], false, 0).0, Mood::Idle);
        assert_eq!(reaction(&metrics(0.05, -0.1, 0.3), &[], false, 0).0, Mood::Idle);
    }

    #[test]
    fn final_command_pins_the_span() {
        let cfg = BacktestConfig::new("BTCUSDT", Interval::H1);
        let c = final_command("sma_cross", "BTCUSDT", Interval::H1, span(), &Params::new(), &cfg, 20.0);
        assert_eq!(c, "falsify backtest sma_cross BTCUSDT --from 2025-12-06 --to 2026-12-06 --final");
    }

    #[test]
    fn final_command_repeats_every_non_default_choice() {
        let mut cfg = BacktestConfig::new("ETHUSDT", Interval::H4);
        cfg.fee_bps = Decimal::from(4);
        cfg.leverage = Decimal::from(2);
        cfg.allow_short = false;
        let p = Params::new().with("fast", 10.0);
        let c = final_command("sma_cross", "ETHUSDT", Interval::H4, span(), &p, &cfg, 30.0);
        assert_eq!(
            c,
            "falsify backtest sma_cross ETHUSDT --interval 4h --from 2025-12-06 --to 2026-12-06 --param fast=10 --fee-bps 4 --leverage 2 --no-short --holdout 30 --final"
        );
    }
}
