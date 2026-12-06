//! `falsify predict liq`: which positions get liquidated soon, and a replay that tests the model.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use clap::Args as ClapArgs;
use falsify_core::{Decimal, Interval, Side};
use falsify_data::Store;
use falsify_predict::liq::{self as model, CalibratedReport, LadderRow, LiqConfig, LiqRow, MethodScore, Position, TouchMethod};
use falsify_predict::mark::MarkForecast;

use super::feed::{Feed, fit_forecast, mark_config, recent_span};
use super::gate_lines;
use crate::error::{CliError, Res};
use crate::range::now_ms;
use crate::ui::{self, Align};
use crate::repo;

const SAMPLE_CSV: &str = "id,side,entry,qty,leverage\n\
a1,long,65000,0.50,10\n\
a2,short,64800,1.20,20\n\
a3,long,63500,2.00,5\n\
a4,short,66200,0.80,50\n\
a5,long,64100,0.25,25\n";

/// High leverages on purpose: at 3-50x a BTC liquidation within an hour is too rare to score.
const REPLAY_LEVERAGES: [f64; 5] = [10.0, 25.0, 50.0, 75.0, 100.0];
const BOOK_HORIZON: u32 = 5;
const REPLAY_HORIZON: u32 = 60;
const TOP: usize = 10;

#[derive(ClapArgs)]
pub struct Args {
    /// Bybit symbol, e.g. BTCUSDT
    #[arg(required_unless_present = "sample_csv")]
    symbol: Option<String>,
    /// CSV of open positions: id,side,entry,qty,leverage (see --sample-csv)
    #[arg(long, value_name = "FILE.csv", conflicts_with_all = ["replay", "sample_csv"])]
    positions: Option<PathBuf>,
    /// Instead of a CSV, score the touch probabilities on history (synthetic 10x to 100x positions)
    #[arg(long, conflicts_with = "sample_csv")]
    replay: bool,
    /// Print an example CSV and exit
    #[arg(long)]
    sample_csv: bool,
    /// Candle length: 1m, 5m, 15m, 1h
    #[arg(long, default_value = "1m")]
    interval: Interval,
    /// How many candles ahead (default 5 for a book, 60 for --replay)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    horizon: Option<u32>,
    /// Closing fee the venue reserves in the liquidation price, in basis points
    #[arg(long, default_value = "5.5")]
    fee_bps: Decimal,
    /// Mark moves for the ladder, in basis points, comma separated
    #[arg(long, default_value = "-300,-100,-50,50,100,300", allow_hyphen_values = true)]
    moves: String,
    /// Days of recent history to fit the model on (and replay over)
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(2..=365))]
    days: u32,
}

pub fn run(a: Args) -> Res<()> {
    if a.sample_csv {
        print!("{SAMPLE_CSV}");
        return Ok(());
    }
    let symbol = repo::normalize_symbol(a.symbol.as_deref().unwrap_or(""))?;
    if a.fee_bps.is_sign_negative() {
        return Err(CliError::new("--fee-bps cannot be negative"));
    }
    if let Some(path) = &a.positions {
        let positions = read_positions(path)?;
        forecast(&a, &symbol, &positions, &path.display().to_string())
    } else if a.replay {
        replay(&a, &symbol)
    } else {
        Err(CliError::new("give --positions FILE.csv, or --replay to test on history")
            .hint("`falsify predict liq --sample-csv` prints an example file"))
    }
}

fn forecast(a: &Args, symbol: &str, positions: &[Position], file: &str) -> Res<()> {
    let moves = parse_moves(&a.moves)?;
    let horizon = a.horizon.unwrap_or(BOOK_HORIZON) as usize;
    let (from, to) = recent_span(now_ms(), a.days);
    let mut store = Store::open_default()?;
    let feed = Feed::load(&mut store, symbol, a.interval, from, to)?;
    let fc = fit_forecast(&feed, &mark_config(a.interval, horizon, 5.0, None))?;
    let touch = model::forecast_touch(positions, &feed.mark, a.interval, horizon, a.fee_bps, TouchMethod::Fhs)?;
    let rows = book_rows(touch, positions);
    let ladder = model::ladder(positions, fc.mark_now, &moves, a.fee_bps)?;

    let view = BookView { symbol, interval: a.interval, fc: &fc, rows: &rows, ladder: &ladder, file };
    for line in book_lines(&view) {
        println!("{line}");
    }
    println!();
    ui::print_next(&format!("falsify predict desk {symbol} --positions {file}"));
    Ok(())
}

fn replay(a: &Args, symbol: &str) -> Res<()> {
    let (from, to) = recent_span(now_ms(), a.days);
    let mut store = Store::open_default()?;
    let feed = Feed::load(&mut store, symbol, a.interval, from, to)?;
    let cfg = LiqConfig {
        interval: a.interval,
        horizon_bars: a.horizon.unwrap_or(REPLAY_HORIZON) as usize,
        leverages: REPLAY_LEVERAGES.to_vec(),
        mmr: Decimal::new(5, 3),
        fee_bps: a.fee_bps,
        tol_bps: 5.0,
        holdout_start_ms: None,
    };
    let report = model::evaluate_calibrated(&feed.mark, &cfg)?;
    for line in replay_lines(symbol, a.interval, &cfg, a.days, &report) {
        println!("{line}");
    }
    if let Some(note) = conditions_note(&feed) {
        println!("  {}", ui::dim(&note));
    }
    println!();
    ui::print_next(&format!("falsify predict liq {symbol} --positions book.csv    (falsify predict liq --sample-csv shows the format)"));
    Ok(())
}

pub fn read_positions(path: &Path) -> Res<Vec<Position>> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        CliError::new(format!("could not read {}: {e}", path.display())).hint("`falsify predict liq --sample-csv` prints an example file")
    })?;
    let positions = model::parse_positions_csv(&text)?;
    if positions.is_empty() {
        return Err(CliError::new(format!("{} has no positions", path.display())).hint("the header is id,side,entry,qty,leverage"));
    }
    Ok(positions)
}

/// "-300,-100,50" -> [-300, -100, 50].
fn parse_moves(text: &str) -> Res<Vec<i32>> {
    let bad = || CliError::new(format!("--moves wants whole basis points like -300,-100,50, got '{text}'"));
    let moves = text.split(',').map(|m| m.trim().parse::<i32>().map_err(|_| bad())).collect::<Res<Vec<_>>>()?;
    if moves.len() > 20 {
        return Err(CliError::new("--moves takes at most 20 values"));
    }
    Ok(moves)
}

/// One position with its forecast, ready to print.
pub struct Row {
    pub id: String,
    pub side: Option<Side>,
    pub liq_price: Decimal,
    pub distance_bps: f64,
    pub prob: f64,
}

pub fn book_rows(rows: Vec<LiqRow>, positions: &[Position]) -> Vec<Row> {
    let mut sides: HashMap<&str, Side> = HashMap::new();
    for p in positions {
        sides.entry(p.id.as_str()).or_insert(p.side);
    }
    rows.into_iter()
        .map(|r| Row { side: sides.get(r.id.as_str()).copied(), id: r.id, liq_price: r.liq_price, distance_bps: r.distance_bps, prob: r.prob_hit })
        .collect()
}

/// Most likely to trigger first.
pub fn by_probability(rows: &[Row]) -> Vec<&Row> {
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by(|a, b| b.prob.total_cmp(&a.prob).then(a.distance_bps.abs().total_cmp(&b.distance_bps.abs())));
    sorted
}

/// Closest to the mark first.
pub fn by_distance(rows: &[Row]) -> Vec<&Row> {
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by(|a, b| a.distance_bps.abs().total_cmp(&b.distance_bps.abs()));
    sorted
}

pub fn table(rows: &[&Row]) -> Vec<String> {
    let header = ["id", "side", "liq price", "distance bps", "prob"].map(|h| ui::dim(h)).to_vec();
    let mut cells = vec![header];
    for r in rows {
        let side = match r.side {
            Some(Side::Long) => "long",
            Some(Side::Short) => "short",
            None => "?",
        };
        cells.push(vec![r.id.clone(), side.into(), ui::price_dec(&r.liq_price), ui::bps_signed(r.distance_bps), ui::share(r.prob)]);
    }
    ui::grid(&cells, &[Align::Left, Align::Left, Align::Right, Align::Right, Align::Right], 3)
}

struct BookView<'a> {
    symbol: &'a str,
    interval: Interval,
    fc: &'a MarkForecast,
    rows: &'a [Row],
    ladder: &'a [LadderRow],
    file: &'a str,
}

fn book_lines(v: &BookView) -> Vec<String> {
    let mut out = vec![format!(
        "liquidation forecast  {} {}   +{} bars   mark {} -> {} (+/- {} bps at 90%)   {} positions in {}",
        v.symbol,
        v.interval,
        v.fc.horizon_bars,
        ui::price_dec(&v.fc.mark_now),
        ui::price_dec(&v.fc.point),
        ui::num(v.fc.p90_band_bps, 1),
        ui::count(v.rows.len()),
        v.file
    )];
    out.push(String::new());
    let sorted = by_probability(v.rows);
    out.extend(table(&sorted[..sorted.len().min(TOP)]).into_iter().map(|l| format!("  {l}")));
    if sorted.len() > TOP {
        out.push(format!("  {}", ui::dim(&format!("and {} more", ui::count(sorted.len() - TOP)))));
    }
    out.push(String::new());
    out.extend(ladder_lines(v.ladder).into_iter().map(|l| format!("  {l}")));
    out
}

pub fn ladder_lines(ladder: &[LadderRow]) -> Vec<String> {
    let mut cells = vec![["if the mark moves", "positions hit", "notional"].map(|h| ui::dim(h)).to_vec()];
    for r in ladder {
        cells.push(vec![format!("{} bps", ui::bps_signed(f64::from(r.move_bps))), ui::count(r.positions), ui::money_dec(&r.notional)]);
    }
    ui::grid(&cells, &[Align::Left, Align::Right, Align::Right], 3)
}

fn replay_lines(symbol: &str, interval: Interval, cfg: &LiqConfig, days: u32, r: &CalibratedReport) -> Vec<String> {
    let leverages: Vec<String> = cfg.leverages.iter().map(|l| format!("{l}x")).collect();
    let mut out = vec![
        format!(
            "liquidation replay  {symbol} {interval}   +{} bars   synthetic longs and shorts at {}   {days} days",
            cfg.horizon_bars,
            leverages.join(" ")
        ),
        format!(
            "  {} positions   {} triggers in {} separate episodes   base rate {}",
            ui::count(r.n_positions),
            ui::count(r.triggers),
            ui::count(r.episodes),
            ui::share(r.base_rate)
        ),
        String::new(),
    ];
    if !r.enough_events {
        out.push(format!(
            "  too few triggers to judge ({} < {}): nothing below is evidence. Try --horizon 60 or more --days.",
            r.triggers,
            model::MIN_TRIGGERS
        ));
        out.push(String::new());
    }
    let top = format!("top {:.0}%", model::TOP_SHARE * 100.0);
    let low = format!("p >= {:.0}%", model::LOW_FLAG * 100.0);
    let mut cells = vec![
        ["touch probability", "Brier", "log loss", "expected", &format!("{low}: precision"), "recall", &format!("{top}: precision"), "recall"]
            .map(|h| ui::dim(h))
            .to_vec(),
    ];
    cells.push(score_row("simulation (FHS)", &r.fhs));
    cells.push(score_row("reflection (baseline)", &r.reflection));
    let aligns = [Align::Left, Align::Right, Align::Right, Align::Right, Align::Right, Align::Right, Align::Right, Align::Right];
    out.extend(ui::grid(&cells, &aligns, 3).into_iter().map(|l| format!("  {l}")));
    out.push(format!(
        "  {}",
        ui::dim(&format!("Brier skill of the simulation vs reflection {}   (actual triggers {})", ui::pct(r.brier_skill), ui::count(r.triggers)))
    ));
    out.push(String::new());
    out.push(format!("  {}", ui::dim("reliability: predicted -> observed, by probability bucket")));
    out.extend(reliability_lines(&r.fhs, &r.reflection).into_iter().map(|l| format!("  {l}")));
    out.extend(gate_lines(&r.gates).into_iter().map(|l| format!("  {l}")));
    out
}

fn score_row(name: &str, m: &MethodScore) -> Vec<String> {
    vec![
        name.to_string(),
        ui::num(m.brier, 5),
        ui::num(m.log_loss, 4),
        ui::count(m.expected_triggers.round() as usize),
        ui::share(m.at_low.precision),
        ui::share(m.at_low.recall),
        ui::share(m.at_top.precision),
        ui::share(m.at_top.recall),
    ]
}

fn reliability_lines(fhs: &MethodScore, refl: &MethodScore) -> Vec<String> {
    let mut cells = vec![["bucket", "simulation n", "predicted", "observed", "reflection n", "predicted", "observed"].map(|h| ui::dim(h)).to_vec()];
    for (f, b) in fhs.bins.iter().zip(&refl.bins) {
        let side = |bin: &model::ReliabilityBin| {
            if bin.n == 0 {
                ["-".to_string(), "-".to_string(), "-".to_string()]
            } else {
                [ui::count(bin.n), ui::share(bin.mean_p), ui::share(bin.hit_rate)]
            }
        };
        let mut row = vec![format!("{:.0}-{:.0}%", f.lo * 100.0, f.hi * 100.0)];
        row.extend(side(f));
        row.extend(side(b));
        cells.push(row);
    }
    let aligns = [Align::Left, Align::Right, Align::Right, Align::Right, Align::Right, Align::Right, Align::Right];
    ui::grid(&cells, &aligns, 3)
}

/// Context only (brief 2.4: cascade signals are conditions, not events): funding and basis now
/// against their own recent history.
fn conditions_note(feed: &Feed) -> Option<String> {
    use rust_decimal::prelude::ToPrimitive;
    let funding_now = feed.funding.last()?.rate.to_f64()?;
    let mut abs_funding: Vec<f64> = feed.funding.iter().filter_map(|p| p.rate.to_f64()).map(f64::abs).collect();
    abs_funding.sort_by(f64::total_cmp);
    let median = *abs_funding.get(abs_funding.len() / 2)?;
    let basis_now = 1e4 * (feed.mark.last()?.close_f64() / feed.index.last()?.close_f64()).ln();
    let times = if median > 0.0 { format!("{:.1}x", funding_now.abs() / median) } else { "n/a".into() };
    Some(format!(
        "conditions now: funding {:.4}% ({times} its recent median size), mark-index basis {:+.1} bps. Context only, not a forecast.",
        funding_now * 100.0,
        basis_now
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_predict::Gate;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn row(id: &str, side: Side, liq: &str, dist: f64, prob: f64) -> Row {
        Row { id: id.into(), side: Some(side), liq_price: d(liq), distance_bps: dist, prob }
    }

    #[test]
    fn moves_parse_and_reject_junk() {
        assert_eq!(parse_moves("-300, -100,50").unwrap(), vec![-300, -100, 50]);
        for bad in ["", "1,,2", "1.5", "abc"] {
            assert!(parse_moves(bad).is_err(), "{bad}");
        }
        let many = (0..21).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        assert!(parse_moves(&many).is_err());
    }

    #[test]
    fn positions_sort_by_probability_then_closeness() {
        let rows = vec![
            row("a", Side::Long, "100", 500.0, 0.1),
            row("b", Side::Long, "100", 900.0, 0.4),
            row("c", Side::Short, "100", 200.0, 0.4),
        ];
        let ids: Vec<&str> = by_probability(&rows).iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "a"]);
        let ids: Vec<&str> = by_distance(&rows).iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"]);
    }

    #[test]
    fn sides_are_joined_back_by_id() {
        let p = |id: &str, side| Position {
            id: id.into(),
            side,
            entry: d("100"),
            qty: d("1"),
            leverage: d("10"),
            mmr: d("0.005"),
        };
        let out = book_rows(
            vec![LiqRow { id: "s".into(), liq_price: d("110"), distance_bps: 1.0, prob_hit: 0.5, notional: d("100") }],
            &[p("l", Side::Long), p("s", Side::Short)],
        );
        assert_eq!(out[0].side, Some(Side::Short));
    }

    #[test]
    fn book_shows_top_ten_and_the_rest_as_a_count() {
        let rows: Vec<Row> = (0..13).map(|i| row(&format!("p{i}"), Side::Long, "58311.2", 1030.0 + f64::from(i), 0.5 - f64::from(i) / 100.0)).collect();
        let fc = MarkForecast { mark_now: d("65012.4"), point: d("65019.1"), p90_band_bps: 4.2, p99_band_bps: 9.0, horizon_bars: 5 };
        let ladder = [LadderRow { move_bps: -300, positions: 2, notional: d("12345.678") }, LadderRow { move_bps: 50, positions: 0, notional: d("0") }];
        let out = book_lines(&BookView { symbol: "BTCUSDT", interval: Interval::M1, fc: &fc, rows: &rows, ladder: &ladder, file: "book.csv" });
        assert_eq!(
            out[0],
            "liquidation forecast  BTCUSDT 1m   +5 bars   mark 65,012.40 -> 65,019.10 (+/- 4.2 bps at 90%)   13 positions in book.csv"
        );
        assert_eq!(out.iter().filter(|l| l.starts_with("  p")).count(), 10);
        assert!(out.contains(&"  and 3 more".to_string()));
        assert!(out.iter().any(|l| l.contains("-300 bps") && l.contains("12,345.68")));
        assert!(out.len() <= 25, "{} lines", out.len());
    }

    #[test]
    fn replay_refuses_to_judge_with_few_triggers_and_prints_reliability() {
        let cfg = LiqConfig {
            interval: Interval::M1,
            horizon_bars: 60,
            leverages: REPLAY_LEVERAGES.to_vec(),
            mmr: d("0.005"),
            fee_bps: d("5.5"),
            tol_bps: 5.0,
            holdout_start_ms: None,
        };
        let bin = |lo: f64, hi: f64, n: usize| model::ReliabilityBin { lo, hi, n, mean_p: lo, hit_rate: lo };
        let flag = model::FlagScore { threshold: 0.05, flagged: 10, precision: 0.3, recall: 0.5 };
        let score = |method| MethodScore {
            method,
            brier: 0.01234,
            log_loss: 0.05,
            expected_triggers: 42.4,
            bins: vec![bin(0.0, 0.01, 1000), bin(0.01, 0.05, 0)],
            at_low: flag.clone(),
            at_top: flag.clone(),
        };
        let r = CalibratedReport {
            horizon_bars: 60,
            n_positions: 1_234_567,
            triggers: 42,
            episodes: 7,
            base_rate: 0.00003,
            fhs: score(TouchMethod::Fhs),
            reflection: score(TouchMethod::Reflection),
            brier_skill: 0.12,
            brier_dm_p: 0.2,
            enough_events: false,
            gates: vec![Gate { name: "enough triggers to judge".into(), pass: false, detail: String::new() }],
        };
        let out = replay_lines("BTCUSDT", Interval::M1, &cfg, 30, &r);
        assert!(out[0].contains("+60 bars") && out[0].contains("10x 25x 50x 75x 100x"));
        assert!(out[1].contains("1,234,567 positions") && out[1].contains("42 triggers in 7 separate episodes"));
        assert!(out[3].contains("too few triggers to judge (42 < 100)"));
        assert!(out.iter().any(|l| l.contains("simulation (FHS)") && l.contains("0.01234")));
        assert!(out.iter().any(|l| l.contains("0-1%") && l.contains("1,000")));
        assert!(out.iter().any(|l| l.contains("1-5%") && l.contains(" - ")));
        assert!(out.last().unwrap().contains("enough triggers to judge"));
    }

    #[test]
    fn sample_csv_has_header_and_five_rows() {
        let lines: Vec<&str> = SAMPLE_CSV.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], "id,side,entry,qty,leverage");
        assert!(lines.iter().all(|l| l.split(',').count() == 5));
    }
}
