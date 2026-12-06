//! `falsify predict mark`: can the mark price be forecast a few bars ahead within N bps?

use clap::Args as ClapArgs;
use falsify_core::Interval;
use falsify_data::Store;
use falsify_predict::mark::{BandMethod, MarkReport, ModelInfo, WalkRow, evaluate_with_bands, nowcast, walk_forward_with};
use falsify_predict::{ErrorStats, Gate, models};
use rust_decimal::prelude::ToPrimitive;

use super::feed::{Feed, mark_config};
use super::mark_views::{bands_line, basis_line, compare_lines, compare_nowcast_lines, nowcast_lines, verdict_line};
use super::{check_positive, gate_lines, holdout};
use crate::error::{CliError, Res};
use crate::range::{SpanArgs, fmt_date, now_ms, span_flags};
use crate::ui::{self, Align};
use crate::repo;

const NAME: &str = "predict-mark";
const DEFAULT_YEARS: f64 = 0.25;

#[derive(ClapArgs)]
pub struct Args {
    /// Bybit symbol, e.g. BTCUSDT
    symbol: String,
    /// Candle length: 1m, 5m, 15m, 1h
    #[arg(long, default_value = "1m")]
    interval: Interval,
    /// How many candles ahead to forecast
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    horizon: u32,
    /// Target accuracy: within this many basis points of the true mark price
    #[arg(long, default_value_t = 5.0)]
    tol_bps: f64,
    /// Years of history ending today (default 0.25: about 130,000 candles of 1m, three series)
    #[arg(long, conflicts_with = "from")]
    years: Option<f64>,
    /// First day, YYYY-MM-DD
    #[arg(long)]
    from: Option<String>,
    /// End day, YYYY-MM-DD, not included (default: today)
    #[arg(long)]
    to: Option<String>,
    /// Percent of the newest data to seal away on the first run (0 turns it off)
    #[arg(long, default_value_t = holdout::DEFAULT_PCT, value_name = "PERCENT")]
    holdout: f64,
    /// Test on the sealed holdout. Do this once, when you are done tuning.
    #[arg(long = "final")]
    final_look: bool,
    /// Model to test (list them: falsify predict models), or `all` to compare every model
    #[arg(long, default_value = models::DEFAULT)]
    model: String,
    /// Assume your own index feed already shows index[t+h]: forecast only the venue's basis
    #[arg(long, conflicts_with = "final_look")]
    nowcast: bool,
    /// Forecast bands: conformal (EWMA-Parkinson, adaptive) or quantile (rolling |error| quantile)
    #[arg(long, default_value = "conformal", value_parser = ["conformal", "quantile"])]
    bands: String,
}

/// The models named by --model: one, or every registered model for `all`.
fn pick_models(name: &str) -> Res<Vec<ModelInfo>> {
    if name == "all" {
        return Ok(models::all().to_vec());
    }
    models::find(name).map(|m| vec![m]).ok_or_else(|| {
        let names: Vec<&str> = models::all().iter().map(|m| m.name).collect();
        CliError::new(format!("unknown model '{name}'")).hint(format!("one of: {}, or all", names.join(", ")))
    })
}

pub fn run(a: Args) -> Res<()> {
    let symbol = repo::normalize_symbol(&a.symbol)?;
    let tol = check_positive(a.tol_bps, "--tol-bps")?;
    if !(0.0..=90.0).contains(&a.holdout) {
        return Err(CliError::new("--holdout is a percent between 0 and 90").hint("the default is 20"));
    }
    let span = SpanArgs { years: a.years, from: a.from.clone(), to: a.to.clone() };
    let (from, to) = span.resolve_or(now_ms(), DEFAULT_YEARS)?;
    let horizon = a.horizon as usize;
    let picked = pick_models(&a.model)?;
    if a.final_look && picked.len() > 1 {
        return Err(CliError::new("--final looks at the holdout with one model").hint("pick it with --model NAME"));
    }
    let band_method = if a.bands == "quantile" { BandMethod::Quantile } else { BandMethod::Conformal };

    let mut store = Store::open_default()?;
    let feed = Feed::load(&mut store, &symbol, a.interval, from, to)?;
    let seal = holdout::seal(&store, NAME, &symbol, a.interval, &feed.last, a.holdout)?;
    holdout::check(&seal, &feed.last, a.final_look)?;
    let looks = holdout::previous_looks(&store, NAME, &symbol)?;
    if a.final_look {
        if let Some(w) = holdout::repeat_warning(NAME, &symbol, looks) {
            eprintln!("{}", ui::red(&w));
        }
    }

    let cfg = mark_config(a.interval, horizon, tol, seal.start_ms);
    let series = feed.series();
    let seal_note = match seal.start_ms {
        Some(d) => format!("holdout sealed from {}", fmt_date(d)),
        None => "no holdout".to_string(),
    };
    if a.nowcast || picked.len() > 1 {
        let title = if a.nowcast { "mark nowcast" } else { "mark price forecast" };
        let which = if picked.len() > 1 { "all models".to_string() } else { picked[0].name.to_string() };
        println!("{title}  {symbol} {}   +{horizon} bars   {which}   target within {tol} bps   ({seal_note})", a.interval);
        let lines = if a.nowcast {
            let reports = picked.iter().map(|m| nowcast(m, &series, &cfg)).collect::<Result<Vec<_>, _>>()?;
            if reports.len() == 1 { nowcast_lines(&reports[0]) } else { compare_nowcast_lines(tol, &reports) }
        } else {
            let evals = picked.iter().map(|m| evaluate_with_bands(m, &series, &cfg, band_method)).collect::<Result<Vec<_>, _>>()?;
            compare_lines(tol, &evals)
        };
        for line in lines {
            println!("{line}");
        }
        holdout::pin(&mut store, NAME, &symbol, a.interval, &seal)?;
        println!();
        ui::print_next(&format!("falsify predict mark {symbol} --model {}", picked[0].name));
        return Ok(());
    }
    let info = picked[0];
    let eval = evaluate_with_bands(&info, &series, &cfg, band_method)?;
    let report = &eval.report;
    let final_stats = if a.final_look {
        let model = report
            .holdout
            .clone()
            .filter(|h| h.n > 0)
            .ok_or_else(|| CliError::new("the model made no forecasts inside the holdout").hint("extend --to, or use a longer --years"))?;
        let rows = walk_forward_with(&info, &series, &cfg).unwrap_or_default();
        let from_ms = seal.start_ms.unwrap_or(i64::MAX);
        Some((error_stats(naive_errors_bps(&rows, from_ms), tol), model))
    } else {
        None
    };

    holdout::pin(&mut store, NAME, &symbol, a.interval, &seal)?;
    if a.final_look {
        holdout::record_look(&mut store, NAME, &symbol, a.interval, (from, to))?;
    }

    let view = View { symbol: &symbol, interval: a.interval, report, sealed_from: seal.start_ms, final_stats };
    for line in lines(&view) {
        println!("{line}");
    }
    if !a.final_look {
        println!("{}", basis_line(&eval.basis, horizon));
        println!("{}", bands_line(&eval.bands));
        println!("{}", verdict_line(&eval));
    }
    println!();
    let next = if a.final_look {
        format!("falsify predict liq {symbol} --replay")
    } else {
        format!(
            "{}    (once, when you are done tuning)",
            final_command(&symbol, a.interval, (from, to), horizon, tol, a.holdout, info.name)
        )
    };
    ui::print_next(&next);
    Ok(())
}

struct View<'a> {
    symbol: &'a str,
    interval: Interval,
    report: &'a MarkReport,
    sealed_from: Option<i64>,
    /// On a final look: (naive, model) scored on the holdout.
    final_stats: Option<(ErrorStats, ErrorStats)>,
}

fn lines(v: &View) -> Vec<String> {
    let r = v.report;
    let seal = match (v.sealed_from, v.final_stats.is_some()) {
        (Some(d), true) => format!("final look at the holdout from {}", fmt_date(d)),
        (Some(d), false) => format!("holdout sealed from {}", fmt_date(d)),
        (None, _) => "no holdout".to_string(),
    };
    let mut out = vec![format!(
        "mark price forecast  {} {}   +{} bars   target within {} bps   ({seal})",
        v.symbol, v.interval, r.horizon_bars, r.tol_bps
    )];
    out.push(String::new());
    let (naive, model) = v.final_stats.as_ref().map_or((&r.baseline, &r.model_stats), |(n, m)| (n, m));
    out.extend(table(r.tol_bps, naive, model).into_iter().map(|l| format!("  {l}")));
    let p = if r.dm_p_value.is_finite() { format!("   p = {:.3} vs naive (Diebold-Mariano)", r.dm_p_value) } else { String::new() };
    out.push(format!("  {}", ui::dim(&format!("{}{p}", r.model))));
    out.push(String::new());

    if let Some((_, holdout)) = &v.final_stats {
        out.push(format!(
            "  within {} bps   in-sample {}   holdout {}",
            r.tol_bps,
            ui::share(r.model_stats.within_tol),
            ui::share(holdout.within_tol)
        ));
        return out;
    }
    let (met, days) = r.days_meeting_target;
    out.push(format!("  days meeting target   {met} / {days}      worst day p99 {} bps", ui::num(r.worst_day_p99_bps, 0)));
    if !r.by_regime.is_empty() {
        let regimes: Vec<String> = r.by_regime.iter().map(|(name, s)| format!("{name} {}", ui::share(s.within_tol))).collect();
        out.push(format!("  {}", regimes.join("   ")));
    }
    // The holdout gate would show holdout results while tuning: it belongs to --final only.
    let gates: Vec<Gate> = r.gates.iter().filter(|g| g.name != HOLDOUT_GATE).cloned().collect();
    out.extend(gate_lines(&gates).into_iter().map(|l| format!("  {l}")));
    out
}

const HOLDOUT_GATE: &str = "holds on the sealed holdout";

fn table(tol: f64, naive: &ErrorStats, model: &ErrorStats) -> Vec<String> {
    let header = ["error in bps", "median", "p90", "p99"].map(|h| ui::dim(h));
    let mut rows = vec![header.into_iter().chain([ui::dim(&format!("within {tol} bps"))]).collect::<Vec<_>>()];
    rows.push(stats_row("last mark (naive)", naive, None));
    rows.push(stats_row("model", model, Some(naive)));
    ui::grid(&rows, &[Align::Left, Align::Right, Align::Right, Align::Right, Align::Right], 3)
}

fn stats_row(name: &str, s: &ErrorStats, compare_to: Option<&ErrorStats>) -> Vec<String> {
    if s.n == 0 {
        return [name, "-", "-", "-", "-"].map(String::from).to_vec();
    }
    let within = ui::share(s.within_tol);
    let within = match compare_to {
        Some(base) if base.n > 0 && s.within_tol > base.within_tol => ui::green(&within),
        Some(base) if base.n > 0 && s.within_tol < base.within_tol => ui::red(&within),
        _ => within,
    };
    vec![name.to_string(), ui::num(s.p50_bps, 1), ui::num(s.p90_bps, 1), ui::num(s.p99_bps, 1), within]
}

/// "Last mark" errors in bps, for forecasts made at or after `from_ms`.
fn naive_errors_bps(rows: &[WalkRow], from_ms: i64) -> Vec<f64> {
    rows.iter()
        .filter(|r| r.ts_ms >= from_ms && !r.actual.is_zero())
        .filter_map(|r| ((r.mark_now - r.actual).abs() / r.actual.abs() * rust_decimal::Decimal::from(10_000)).to_f64())
        .collect()
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    let rank = (q * n as f64).ceil() as usize;
    sorted[rank.clamp(1, n) - 1]
}

fn error_stats(mut errors: Vec<f64>, tol_bps: f64) -> ErrorStats {
    errors.retain(|e| e.is_finite());
    errors.sort_by(f64::total_cmp);
    let n = errors.len();
    if n == 0 {
        return ErrorStats::default();
    }
    ErrorStats {
        n,
        mean_abs_bps: errors.iter().sum::<f64>() / n as f64,
        p50_bps: quantile(&errors, 0.5),
        p90_bps: quantile(&errors, 0.9),
        p99_bps: quantile(&errors, 0.99),
        within_tol: errors.iter().filter(|e| **e <= tol_bps).count() as f64 / n as f64,
    }
}

/// The command that repeats this run on the sealed holdout, with the span pinned to dates.
fn final_command(symbol: &str, interval: Interval, span: (i64, i64), horizon: usize, tol_bps: f64, holdout_pct: f64, model: &str) -> String {
    let mut c = format!("falsify predict mark {symbol}");
    if interval != Interval::M1 {
        c.push_str(&format!(" --interval {interval}"));
    }
    c.push_str(&span_flags(span.0, span.1));
    if horizon != 5 {
        c.push_str(&format!(" --horizon {horizon}"));
    }
    if (tol_bps - 5.0).abs() > f64::EPSILON {
        c.push_str(&format!(" --tol-bps {tol_bps}"));
    }
    if (holdout_pct - holdout::DEFAULT_PCT).abs() > f64::EPSILON {
        c.push_str(&format!(" --holdout {holdout_pct}"));
    }
    if model != models::DEFAULT {
        c.push_str(&format!(" --model {model}"));
    }
    c.push_str(" --final");
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::range::parse_date;
    use falsify_core::Decimal;

    fn stats(p50: f64, p90: f64, p99: f64, within: f64) -> ErrorStats {
        ErrorStats { n: 1000, mean_abs_bps: p50, p50_bps: p50, p90_bps: p90, p99_bps: p99, within_tol: within }
    }

    fn report() -> MarkReport {
        MarkReport {
            model: "ridge on basis and returns".into(),
            horizon_bars: 5,
            tol_bps: 5.0,
            baseline: stats(0.9, 3.8, 14.2, 0.931),
            model_stats: stats(0.6, 2.4, 9.7, 0.974),
            days_meeting_target: (26, 30),
            worst_day_p99_bps: 41.0,
            by_regime: vec![("calm".into(), stats(0.0, 0.0, 0.0, 0.992)), ("high vol".into(), stats(0.0, 0.0, 0.0, 0.815))],
            dm_p_value: 0.0031,
            holdout: None,
            gates: vec![
                Gate { name: "beats naive baseline".into(), pass: true, detail: String::new() },
                Gate { name: "within tolerance in high vol".into(), pass: false, detail: "81.5%".into() },
            ],
        }
    }

    #[test]
    fn report_reads_top_to_bottom() {
        let r = report();
        let v = View { symbol: "BTCUSDT", interval: Interval::M1, report: &r, sealed_from: Some(parse_date("2026-11-20").unwrap()), final_stats: None };
        let out = lines(&v);
        assert_eq!(
            out[0],
            "mark price forecast  BTCUSDT 1m   +5 bars   target within 5 bps   (holdout sealed from 2026-11-20)"
        );
        assert!(out[2].contains("median") && out[2].trim_end().ends_with("within 5 bps"));
        assert!(out[3].starts_with("  last mark (naive)"));
        assert!(out[3].ends_with("93.1%"));
        assert!(out[4].starts_with("  model") && out[4].ends_with("97.4%"));
        assert_eq!(out[5], "  ridge on basis and returns   p = 0.003 vs naive (Diebold-Mariano)");
        assert!(out.contains(&"  days meeting target   26 / 30      worst day p99 41 bps".to_string()));
        assert!(out.contains(&"  calm 99.2%   high vol 81.5%".to_string()));
        assert!(out.contains(&"  gates  ok  beats naive baseline".to_string()));
        assert!(out.contains(&"         x   within tolerance in high vol  81.5%".to_string()));
        assert!(out.len() <= 25);
    }

    #[test]
    fn final_look_shows_holdout_against_in_sample() {
        let r = report();
        let v = View {
            symbol: "BTCUSDT",
            interval: Interval::M1,
            report: &r,
            sealed_from: Some(parse_date("2026-11-20").unwrap()),
            final_stats: Some((stats(1.0, 4.0, 15.0, 0.9), stats(0.7, 2.5, 10.0, 0.96))),
        };
        let out = lines(&v);
        assert!(out[0].contains("final look at the holdout from 2026-11-20"));
        assert!(out[4].ends_with("96.0%"));
        assert_eq!(out.last().unwrap(), "  within 5 bps   in-sample 97.4%   holdout 96.0%");
    }

    #[test]
    fn missing_baseline_prints_dashes() {
        let row = stats_row("last mark (naive)", &ErrorStats::default(), None);
        assert_eq!(row[1..], ["-", "-", "-", "-"]);
    }

    #[test]
    fn error_stats_use_nearest_rank() {
        let s = error_stats((1..=100).map(f64::from).collect(), 5.0);
        assert_eq!((s.n, s.p50_bps, s.p90_bps, s.p99_bps), (100, 50.0, 90.0, 99.0));
        assert_eq!(s.within_tol, 0.05);
        assert_eq!(error_stats(vec![f64::NAN], 5.0).n, 0);
    }

    #[test]
    fn naive_error_is_the_move_in_bps_and_respects_the_cut() {
        let row = |ts: i64, now: i64, actual: i64| WalkRow {
            ts_ms: ts,
            mark_now: Decimal::from(now),
            predicted: Decimal::from(now),
            actual: Decimal::from(actual),
            band_p90_bps: 0.0,
            band_p99_bps: 0.0,
        };
        let rows = [row(1, 10_000, 10_010), row(5, 10_000, 9_990), row(6, 10_000, 0)];
        let errs = naive_errors_bps(&rows, 5);
        assert_eq!(errs.len(), 1);
        assert!((errs[0] - 10.01).abs() < 0.01);
        assert_eq!(naive_errors_bps(&rows, 0).len(), 2);
    }

    #[test]
    fn final_command_pins_the_span_and_non_defaults() {
        let span = (parse_date("2026-09-06").unwrap(), parse_date("2026-12-06").unwrap());
        assert_eq!(
            final_command("BTCUSDT", Interval::M1, span, 5, 5.0, 20.0, models::DEFAULT),
            "falsify predict mark BTCUSDT --from 2026-09-06 --to 2026-12-06 --final"
        );
        assert_eq!(
            final_command("ETHUSDT", Interval::M5, span, 3, 2.5, 30.0, "ridge"),
            "falsify predict mark ETHUSDT --interval 5m --from 2026-09-06 --to 2026-12-06 --horizon 3 --tol-bps 2.5 --holdout 30 --model ridge --final"
        );
    }
}
