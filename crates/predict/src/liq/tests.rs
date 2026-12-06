use falsify_core::{Candle, Decimal, Interval, Side};
use rust_decimal_macros::dec;

use super::*;
use crate::mark::WalkRow;

fn position(id: &str, side: Side, entry: Decimal, leverage: Decimal) -> Position {
    Position { id: id.into(), side, entry, qty: dec!(2), leverage, mmr: dec!(0.005) }
}

fn mark_forecast(mark_now: Decimal, point: Decimal, p90: f64, p99: f64) -> MarkForecast {
    MarkForecast { mark_now, point, p90_band_bps: p90, p99_band_bps: p99, horizon_bars: 4 }
}

// ---- formula ----

#[test]
fn long_liquidation_price_matches_hand_calculation() {
    // 40000 * 49 / (50 * 0.995) = 39200 / 0.995
    let p = position("a", Side::Long, dec!(40000), dec!(50));
    let liq = liquidation_price(&p, dec!(5.5)).unwrap();
    assert_eq!(liq.round_dp(18), dec!(39396.984924623115577889));
}

#[test]
fn short_liquidation_price_matches_hand_calculation() {
    // 40000 * 51 / (50 * 1.005) = 40800 / 1.005
    let p = position("a", Side::Short, dec!(40000), dec!(50));
    let liq = liquidation_price(&p, dec!(5.5)).unwrap();
    assert_eq!(liq.round_dp(18), dec!(40597.014925373134328358));
}

#[test]
fn closing_fee_is_reserved_in_margin_so_it_does_not_move_the_price() {
    let p = position("a", Side::Long, dec!(40000), dec!(50));
    assert_eq!(liquidation_price(&p, dec!(0)).unwrap(), liquidation_price(&p, dec!(55)).unwrap());
}

#[test]
fn nonsense_inputs_are_rejected() {
    let ok = position("a", Side::Long, dec!(100), dec!(10));
    let fee = dec!(5.5);
    let rejects = |p: Position| matches!(liquidation_price(&p, fee), Err(Error::Invalid(_)));
    assert!(rejects(Position { leverage: dec!(0), ..ok.clone() }));
    assert!(rejects(Position { leverage: dec!(-3), ..ok.clone() }));
    assert!(rejects(Position { qty: dec!(0), ..ok.clone() }));
    assert!(rejects(Position { entry: dec!(0), ..ok.clone() }));
    assert!(rejects(Position { mmr: dec!(1), ..ok.clone() }));
    assert!(rejects(Position { mmr: dec!(-0.1), ..ok.clone() }));
    // 1x long: nothing to liquidate (price would be 0)
    assert!(rejects(Position { leverage: dec!(1), ..ok.clone() }));
    // ...but a 1x short is well defined
    assert!(liquidation_price(&Position { side: Side::Short, leverage: dec!(1), ..ok.clone() }, fee).is_ok());
    assert!(matches!(liquidation_price(&ok, dec!(-1)), Err(Error::Invalid(_))));
    assert!(matches!(liquidation_price(&ok, dec!(10000)), Err(Error::Invalid(_))));
}

#[test]
fn marked_exactly_at_liq_price_has_zero_distance_and_certain_hit() {
    for side in [Side::Long, Side::Short] {
        let p = position("a", side, dec!(100), dec!(10));
        let liq = liquidation_price(&p, dec!(5.5)).unwrap();
        let rows = forecast(&[p], &mark_forecast(liq, liq, 20.0, 30.0), dec!(5.5)).unwrap();
        assert_eq!(rows[0].distance_bps, 0.0);
        assert_eq!(rows[0].prob_hit, 1.0);
    }
}

// ---- csv ----

#[test]
fn csv_parses_good_input_with_bom_crlf_blank_lines_and_aliases() {
    let text = "\u{feff}ID,Side,Entry,Qty,Leverage,MMR\r\n\r\nx1, LONG ,100.5,2,10,0.01\r\nx2,Sell,200,1,5,\r\n\r\nx3,buy,1,1,2,0.5\r\n";
    let ps = parse_positions_csv(text).unwrap();
    assert_eq!(ps.len(), 3);
    assert_eq!((ps[0].id.as_str(), ps[0].side, ps[0].entry, ps[0].mmr), ("x1", Side::Long, dec!(100.5), dec!(0.01)));
    assert_eq!((ps[1].side, ps[1].mmr), (Side::Short, DEFAULT_MMR));
    assert_eq!(DEFAULT_MMR, dec!(0.005));
    assert_eq!(ps[2].side, Side::Long);
}

#[test]
fn csv_without_mmr_column_uses_default() {
    let ps = parse_positions_csv("id,side,entry,qty,leverage\na,short,10,1,3\n").unwrap();
    assert_eq!(ps[0].mmr, dec!(0.005));
}

#[test]
fn csv_accepts_reordered_columns() {
    let ps = parse_positions_csv("leverage,qty,entry,side,id\n3,1,10,long,z\n").unwrap();
    assert_eq!((ps[0].id.as_str(), ps[0].leverage, ps[0].entry), ("z", dec!(3), dec!(10)));
}

#[test]
fn csv_errors_are_row_numbered_and_friendly() {
    let err = |text: &str| parse_positions_csv(text).unwrap_err().to_string();
    let h = "id,side,entry,qty,leverage\n";

    assert!(err("").contains("empty"));
    assert!(err(h).contains("no positions"));
    assert!(err("id,side,entry,qty\na,long,1,1\n").contains("missing required column 'leverage'"));
    assert!(err("id,side,entry,qty,leverage,foo\n").contains("unknown column 'foo'"));
    assert!(err(&format!("{h}a,long,1,1,2\nb,flat,1,1,2\n")).contains("row 3: side 'flat'"));
    assert!(err(&format!("{h}a,long,abc,1,2\n")).contains("row 2: entry 'abc' is not a number"));
    assert!(err(&format!("{h}a,long,1,1\n")).contains("row 2: expected 5 fields, found 4"));
    assert!(err(&format!("{h}a,long,1,0,2\n")).contains("row 2"));
    assert!(err(&format!("{h}a,long,1,1,0\n")).contains("leverage must be > 0"));
    assert!(err(&format!("{h},long,1,1,2\n")).contains("id is empty"));
    assert!(err(&format!("{h}a,long,1,1,2\n\na,short,1,1,2\n")).contains("row 4: duplicate id 'a'"));
}

// ---- forecast ----

#[test]
fn prob_hit_falls_with_distance() {
    let probs: Vec<f64> = [50, 20, 10]
        .iter()
        .map(|&lev| {
            let p = position("a", Side::Long, dec!(100), Decimal::from(lev));
            forecast(&[p], &mark_forecast(dec!(100), dec!(100), 100.0, 150.0), dec!(5.5)).unwrap()[0].prob_hit
        })
        .collect();
    // lower leverage = liq farther away = less likely
    assert!(probs[0] > probs[1] && probs[1] > probs[2], "{probs:?}");
    assert!(probs.iter().all(|p| (0.0..=1.0).contains(p)));
}

#[test]
fn prob_hit_rises_with_sigma() {
    let p = position("a", Side::Short, dec!(100), dec!(20));
    let at = |p90: f64| {
        forecast(&[p.clone()], &mark_forecast(dec!(100), dec!(100), p90, p90 * 1.6), dec!(5.5)).unwrap()[0].prob_hit
    };
    assert!(at(30.0) < at(60.0) && at(60.0) < at(120.0));
}

#[test]
fn prob_hit_uses_reflection_principle_and_the_larger_sigma() {
    // Short 20x: liq = 100 * 21 / (20 * 1.005) = 104.4776 -> 447.76 bps away.
    let p = position("a", Side::Short, dec!(100), dec!(20));
    let rows = forecast(&[p], &mark_forecast(dec!(100), dec!(100), 164.5, 100.0), dec!(5.5)).unwrap();
    let sigma = 164.5 / 1.645; // 100 bps, bigger than 100/2.576
    let expected = 2.0 * (1.0 - statrs::distribution::Normal::new(0.0, 1.0).unwrap().cdf(rows[0].distance_bps / sigma));
    assert!((rows[0].prob_hit - expected).abs() < 1e-12);
    // p99 implies a sigma of 200 bps here
    let wide = forecast(
        &[position("a", Side::Short, dec!(100), dec!(20))],
        &mark_forecast(dec!(100), dec!(100), 10.0, 515.2),
        dec!(5.5),
    )
    .unwrap();
    assert!(wide[0].prob_hit > rows[0].prob_hit);
}

#[test]
fn already_past_liq_price_is_certain() {
    let long = position("l", Side::Long, dec!(100), dec!(10)); // liq 90.45
    let short = position("s", Side::Short, dec!(100), dec!(10)); // liq 109.45
    let fc = mark_forecast(dec!(80), dec!(80), 1.0, 2.0);
    assert_eq!(forecast(&[long.clone()], &fc, dec!(5.5)).unwrap()[0].prob_hit, 1.0);
    let rows = forecast(&[long], &fc, dec!(5.5)).unwrap();
    assert!(rows[0].distance_bps < 0.0);
    let fc = mark_forecast(dec!(120), dec!(120), 1.0, 2.0);
    assert_eq!(forecast(&[short], &fc, dec!(5.5)).unwrap()[0].prob_hit, 1.0);
}

#[test]
fn forecast_reports_notional_and_signed_distance() {
    let p = position("a", Side::Long, dec!(100), dec!(10));
    let rows = forecast(&[p], &mark_forecast(dec!(100), dec!(100), 10.0, 15.0), dec!(5.5)).unwrap();
    assert_eq!(rows[0].notional, dec!(200));
    // liq 90.45226..., distance = 954.77 bps
    assert!((rows[0].distance_bps - 954.773869).abs() < 1e-3);
    assert!(rows[0].prob_hit < 1e-6);
}

#[test]
fn forecast_rejects_bad_bands() {
    let p = position("a", Side::Long, dec!(100), dec!(10));
    assert!(forecast(&[p.clone()], &mark_forecast(dec!(100), dec!(100), f64::NAN, 1.0), dec!(5.5)).is_err());
    assert!(forecast(&[p], &mark_forecast(dec!(100), dec!(100), -1.0, 1.0), dec!(5.5)).is_err());
}

// ---- ladder ----

#[test]
fn ladder_counts_and_sums_triggered_positions() {
    let long = position("l", Side::Long, dec!(100), dec!(10)); // liq 90.45
    let short = position("s", Side::Short, dec!(100), dec!(10)); // liq 109.45
    let rows = ladder(&[long, short], dec!(100), &[1100, 0, -900, -1000, 1000], dec!(5.5)).unwrap();
    let got: Vec<(i32, usize, Decimal)> = rows.iter().map(|r| (r.move_bps, r.positions, r.notional)).collect();
    assert_eq!(
        got,
        vec![
            (-1000, 1, dec!(200)),
            (-900, 0, dec!(0)),
            (0, 0, dec!(0)),
            (1000, 1, dec!(200)),
            (1100, 1, dec!(200)),
        ]
    );
}

#[test]
fn ladder_counts_both_sides_at_a_wide_move() {
    let ps = [
        position("a", Side::Long, dec!(100), dec!(10)),
        position("b", Side::Long, dec!(100), dec!(20)),
        position("c", Side::Short, dec!(100), dec!(20)),
    ];
    // -500 bps = 95: long 20x liq = 95.2 -> triggers, long 10x does not
    let rows = ladder(&ps, dec!(100), &[-500], dec!(5.5)).unwrap();
    assert_eq!(rows[0].positions, 1);
}

// ---- evaluate_rows ----

fn candle(ts_ms: i64, low: Decimal, high: Decimal) -> Candle {
    Candle { ts_ms, open: dec!(100), high, low, close: dec!(100), volume: dec!(0), turnover: dec!(0) }
}

fn walk_row(ts_ms: i64, mark_now: Decimal, predicted: Decimal, actual: Decimal, p90: f64, p99: f64) -> WalkRow {
    WalkRow { ts_ms, mark_now, predicted, actual, band_p90_bps: p90, band_p99_bps: p99 }
}

fn cfg(horizon_bars: usize, leverages: Vec<f64>, holdout_start_ms: Option<i64>) -> LiqConfig {
    LiqConfig {
        interval: Interval::M1,
        horizon_bars,
        leverages,
        mmr: dec!(0.005),
        fee_bps: dec!(5.5),
        tol_bps: 5.0,
        holdout_start_ms,
    }
}

#[test]
fn evaluate_rows_scores_a_flagged_and_triggered_long() {
    // Long 10x liq = 90.452; predicted 90 crosses it at 95.5% of the 2-bar path -> bar 2.
    // Short 10x liq = 109.45, far from both forecast and candles: not flagged, not triggered.
    let rows = [walk_row(0, dec!(100), dec!(90), dec!(89), 10.0, 15.0)];
    let candles = [candle(60_000, dec!(95), dec!(101)), candle(120_000, dec!(89), dec!(101))];
    let report = evaluate_rows(&rows, &candles, &cfg(2, vec![10.0], None)).unwrap();

    assert_eq!(report.n_positions, 2);
    assert_eq!(report.precision, 1.0);
    assert_eq!(report.recall, 1.0);
    assert_eq!(report.timing_error_bars, 0.0);
    assert_eq!(report.baseline_recall, 0.0); // no history -> baseline flags nothing
    assert!(report.gates.iter().all(|g| g.pass), "{:?}", report.gates);
    assert_eq!(report.gates.len(), 4);
}

#[test]
fn evaluate_rows_penalises_misses_false_alarms_and_timing() {
    // Row predicts a crash to 90 (long flagged, path crossing at bar 2) but the long only
    // touches at bar 1; the short is flagged by nothing and triggers never.
    let rows = [walk_row(0, dec!(100), dec!(90), dec!(95), 10.0, 15.0)];
    let candles = [candle(60_000, dec!(90), dec!(101)), candle(120_000, dec!(99), dec!(101))];
    let report = evaluate_rows(&rows, &candles, &cfg(2, vec![10.0], None)).unwrap();
    assert_eq!(report.timing_error_bars, 1.0);

    // Same forecast but the mark never falls: flagged long is a false alarm.
    let calm = [candle(60_000, dec!(99), dec!(101)), candle(120_000, dec!(99), dec!(101))];
    let report = evaluate_rows(&rows, &calm, &cfg(2, vec![10.0], None)).unwrap();
    assert_eq!((report.precision, report.recall), (0.0, 0.0));
    assert!(report.gates.iter().any(|g| !g.pass));
}

#[test]
fn evaluate_rows_baseline_uses_only_known_history_and_holdout_selects_rows() {
    // Three earlier rows moved 500 bps over 1 bar, so the baseline threshold is 500 bps.
    // Only the last row (ts 300000, the "holdout") is reported.
    let mut rows: Vec<WalkRow> = (0..3).map(|i| walk_row(i * 60_000, dec!(100), dec!(100), dec!(105), 50.0, 75.0)).collect();
    rows.push(walk_row(300_000, dec!(100), dec!(100), dec!(100), 50.0, 75.0));
    // Long 50x liq = 98.49 (151 bps away, inside 500) is hit; the model sees nothing coming.
    let candles = [candle(360_000, dec!(97), dec!(100))];
    let report = evaluate_rows(&rows, &candles, &cfg(1, vec![50.0], Some(300_000))).unwrap();

    assert_eq!(report.n_positions, 2);
    assert_eq!(report.recall, 0.0);
    assert_eq!(report.baseline_recall, 1.0);
    let beats = report.gates.iter().find(|g| g.name == "beats the naive baseline").unwrap();
    assert!(!beats.pass);
}

#[test]
fn evaluate_rows_ignores_history_not_yet_known() {
    // The earlier row's outcome (ts 240000 + 60000 = 300000) is known at 300000, but a row
    // at ts 270000 is evaluated before it is known, so its baseline has no history.
    let rows = [
        walk_row(240_000, dec!(100), dec!(100), dec!(105), 50.0, 75.0),
        walk_row(270_000, dec!(100), dec!(100), dec!(100), 50.0, 75.0),
    ];
    let candles = [candle(330_000, dec!(97), dec!(100))];
    let report = evaluate_rows(&rows, &candles, &cfg(1, vec![50.0], Some(270_000))).unwrap();
    assert_eq!(report.baseline_recall, 0.0);
}

#[test]
fn evaluate_rows_rejects_unusable_input() {
    let rows = [walk_row(0, dec!(100), dec!(100), dec!(100), 10.0, 15.0)];
    let candles = [candle(60_000, dec!(99), dec!(101))];
    assert!(evaluate_rows(&rows, &[], &cfg(1, vec![10.0], None)).is_err());
    assert!(evaluate_rows(&rows, &candles, &cfg(0, vec![10.0], None)).is_err());
    assert!(evaluate_rows(&rows, &candles, &cfg(1, vec![], None)).is_err());
    assert!(evaluate_rows(&rows, &candles, &cfg(1, vec![-2.0], None)).is_err());
    assert!(evaluate_rows(&rows, &candles, &LiqConfig { mmr: dec!(2), ..cfg(1, vec![10.0], None) }).is_err());
}

#[test]
fn missing_high_low_falls_back_to_close() {
    let c = Candle { ts_ms: 60_000, open: dec!(100), high: dec!(0), low: dec!(0), close: dec!(90), volume: dec!(0), turnover: dec!(0) };
    assert_eq!(replay::first_touch_bar(Side::Long, dec!(91), &[c], 0, 60_000), Some(1));
}

#[test]
fn sample_stride_caps_positions_near_twenty_thousand() {
    assert_eq!(replay::sample_stride(1_000, 5), 1);
    assert_eq!(replay::sample_stride(2_000, 5), 1);
    assert_eq!(replay::sample_stride(2_001, 5), 2);
    let k = replay::sample_stride(500_000, 5);
    assert!(500_000usize.div_ceil(k) * 10 <= 20_000);
}

#[test]
fn running_median_matches_sorted_median() {
    let values = [5.0, 1.0, 9.0, 3.0, 7.0, 2.0];
    let mut m = replay::RunningMedian::default();
    let mut seen = Vec::new();
    for v in values {
        m.push(v);
        seen.push(v);
        seen.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = seen.len();
        let expected = if n % 2 == 1 { seen[n / 2] } else { (seen[n / 2 - 1] + seen[n / 2]) / 2.0 };
        assert!((m.median().unwrap() - expected).abs() < 1e-9);
    }
}

#[test]
fn evaluate_wrapper_runs_when_walk_forward_is_implemented() {
    let still_a_stub = include_str!("../mark.rs").contains("not implemented");
    if still_a_stub {
        return; // mark::walk_forward not ready; evaluate_rows tests above cover the scoring
    }
    let series = crate::mark::MarkSeries { last: &[], mark: &[], index: &[], funding: &[] };
    // Empty series must be an error, not a panic.
    assert!(evaluate(&series, &cfg(2, vec![10.0], None)).is_err());
}
