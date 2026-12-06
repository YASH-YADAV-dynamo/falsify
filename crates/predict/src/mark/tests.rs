use falsify_core::{Candle, Decimal, FundingPoint, Interval};
use rust_decimal::prelude::FromPrimitive;

use super::features::{Aligned, N_FEATURES, align, features_at, step_hold_funding};
use super::ridge::{Example, Ridge, solve};
use super::stats::{error_stats, quantile};
use super::*;

const START_MS: i64 = 1_704_067_200_000; // 2024-01-01 00:00 UTC
const HOUR_MS: i64 = 3_600_000;

struct Lcg(u64);

impl Lcg {
    fn uniform(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

fn dec(x: f64) -> Decimal {
    Decimal::from_f64(x).unwrap().round_dp(4)
}

fn candle(ts_ms: i64, price: f64) -> Candle {
    let p = dec(price);
    Candle { ts_ms, open: p, high: p, low: p, close: p, volume: Decimal::ZERO, turnover: Decimal::ZERO }
}

struct Data {
    last: Vec<Candle>,
    mark: Vec<Candle>,
    index: Vec<Candle>,
    funding: Vec<FundingPoint>,
}

impl Data {
    fn series(&self) -> MarkSeries<'_> {
        MarkSeries { last: &self.last, mark: &self.mark, index: &self.index, funding: &self.funding }
    }
}

/// Random-walk index with volatility that switches between calm and wild blocks, and an AR(1)
/// basis of the given persistence (0 = mark equals index).
fn synth(n: usize, seed: u64, basis_phi: f64, basis_sd: f64) -> Data {
    let mut rng = Lcg(seed);
    let (mut ln_index, mut basis, mut vol_mult) = (2000f64.ln(), 0.0, 1.0);
    let mut data = Data { last: vec![], mark: vec![], index: vec![], funding: vec![] };
    for t in 0..n {
        if t % 100 == 0 {
            vol_mult = [0.4, 1.0, 2.5][(rng.uniform() * 3.0) as usize % 3];
        }
        ln_index += 0.0004 * vol_mult * rng.normal();
        basis = basis_phi * basis + basis_sd * rng.normal();
        let ts = START_MS + t as i64 * HOUR_MS;
        let index = ln_index.exp();
        let mark = index * (1.0 + basis);
        data.index.push(candle(ts, index));
        data.mark.push(candle(ts, mark));
        data.last.push(candle(ts, mark * (1.0 + 0.0002 * rng.normal())));
        if t % 8 == 0 {
            data.funding.push(FundingPoint { ts_ms: ts, rate: dec(0.0001 * rng.normal()) });
        }
    }
    data
}

fn config(horizon_bars: usize) -> MarkConfig {
    MarkConfig { interval: Interval::H1, horizon_bars, tol_bps: 5.0, holdout_start_ms: None }
}

#[test]
fn model_beats_naive_when_the_basis_mean_reverts() {
    let data = synth(6000, 7, 0.9, 0.0006);
    let report = evaluate(&data.series(), &config(3)).unwrap();
    assert!(report.dm_p_value < 0.01, "p = {}", report.dm_p_value);
    assert!(report.model_stats.mean_abs_bps < report.baseline.mean_abs_bps);
    assert!(report.model_stats.p50_bps < report.baseline.p50_bps);
    assert_eq!(report.model, crate::models::DEFAULT);
    assert_eq!(report.gates[0].name, "beats the naive last-mark baseline");
    assert!(report.gates[0].pass, "{}", report.gates[0].detail);
}

#[test]
fn model_does_not_beat_naive_on_a_pure_random_walk() {
    let data = synth(6000, 11, 0.0, 0.0);
    let report = evaluate(&data.series(), &config(3)).unwrap();
    assert!(report.dm_p_value > 0.05, "p = {}", report.dm_p_value);
    assert!(!report.gates[0].pass);
}

#[test]
fn changing_the_future_does_not_change_earlier_predictions() {
    let a = synth(3000, 3, 0.9, 0.0006);
    let cut = 2000;
    let mut b = synth(3000, 3, 0.9, 0.0006);
    for series in [&mut b.last, &mut b.mark, &mut b.index] {
        for c in series.iter_mut().skip(cut + 1) {
            *c = candle(c.ts_ms, c.close_f64() * 1.05);
        }
    }
    let rows_a = walk_forward(&a.series(), &config(3)).unwrap();
    let rows_b = walk_forward(&b.series(), &config(3)).unwrap();
    let cut_ts = START_MS + cut as i64 * HOUR_MS;
    let mut compared = 0;
    for row in rows_a.iter().filter(|r| r.ts_ms <= cut_ts) {
        let other = rows_b.iter().find(|r| r.ts_ms == row.ts_ms).unwrap();
        assert_eq!(row.predicted, other.predicted);
        assert_eq!(row.band_p90_bps.to_bits(), other.band_p90_bps.to_bits());
        compared += 1;
    }
    assert!(compared > 1000);
}

#[test]
fn features_at_a_bar_ignore_later_bars() {
    let data = synth(600, 5, 0.9, 0.0006);
    let full = align(&data.series(), Interval::H1, 500).unwrap();
    let shorter = MarkSeries {
        last: &data.last[..400],
        mark: &data.mark[..400],
        index: &data.index[..400],
        funding: &data.funding,
    };
    let cut = align(&shorter, Interval::H1, 300).unwrap();
    assert_eq!(features_at(&full, 399), features_at(&cut, 399));
}

#[test]
fn holdout_targets_never_train_the_model() {
    let hi = 2000;
    let t = hi + 48;
    let base = synth(3000, 9, 0.9, 0.0006);
    let mut shocked = synth(3000, 9, 0.9, 0.0006);
    for series in [&mut shocked.last, &mut shocked.mark, &mut shocked.index] {
        for c in series.iter_mut().take(t - 12).skip(hi) {
            *c = candle(c.ts_ms, c.close_f64() * 1.02);
        }
    }
    let holdout_ts = START_MS + hi as i64 * HOUR_MS;
    let row_at = |data: &Data, holdout: Option<i64>| {
        let cfg = MarkConfig { holdout_start_ms: holdout, ..config(3) };
        let ts = START_MS + t as i64 * HOUR_MS;
        let ridge = crate::models::find("ridge").unwrap();
        walk_forward_with(&ridge, &data.series(), &cfg).unwrap().into_iter().find(|r| r.ts_ms == ts).unwrap()
    };
    assert_eq!(row_at(&base, Some(holdout_ts)).predicted, row_at(&shocked, Some(holdout_ts)).predicted);
    assert_ne!(row_at(&base, None).predicted, row_at(&shocked, None).predicted);
}

#[test]
fn fit_window_purges_the_horizon_before_the_holdout() {
    let data = synth(600, 1, 0.9, 0.0006);
    let a = align(&data.series(), Interval::H1, 500).unwrap();
    let cap = |t: usize, holdout: Option<usize>| a.history(t, 3, holdout.map_or(t + 1, |h| h.min(t + 1))).last_fit_start(3);
    assert_eq!(cap(100, None), Some(97));
    assert_eq!(cap(100, Some(150)), Some(97));
    assert_eq!(cap(160, Some(150)), Some(146));
    assert_eq!(cap(2, None), None);
}

#[test]
fn holdout_stats_cover_only_rows_at_or_after_the_start() {
    let data = synth(3000, 4, 0.9, 0.0006);
    let start = START_MS + 2500 * HOUR_MS;
    let cfg = MarkConfig { holdout_start_ms: Some(start), ..config(3) };
    let report = evaluate(&data.series(), &cfg).unwrap();
    let holdout = report.holdout.unwrap();
    assert_eq!(holdout.n, 497); // bars 2500..=2996 have a target 3 bars ahead
    assert!(report.gates.iter().any(|g| g.name == "holds on the sealed holdout"));
    assert!(evaluate(&data.series(), &config(3)).unwrap().holdout.is_none());
}

#[test]
fn funding_is_step_held_and_never_looks_ahead() {
    let point = |ts_ms, rate: f64| FundingPoint { ts_ms, rate: dec(rate) };
    let funding = [point(150, 0.0001), point(300, 0.0002), point(900, 0.0009)];
    let held = step_hold_funding(&funding, &[100, 150, 299, 300, 800, 900, 1000]);
    assert_eq!(held, vec![0.0, 0.0001, 0.0001, 0.0002, 0.0002, 0.0009, 0.0009]);
}

#[test]
fn ridge_solver_matches_hand_solved_systems() {
    let x = solve(vec![vec![2.0, 1.0], vec![1.0, 3.0]], vec![3.0, 5.0]).unwrap();
    assert!((x[0] - 0.8).abs() < 1e-12 && (x[1] - 1.4).abs() < 1e-12);
    // First pivot is zero: needs row swapping.
    let a = vec![vec![0.0, 2.0, 1.0], vec![1.0, 1.0, 0.0], vec![2.0, 0.0, 1.0]];
    let x = solve(a, vec![7.0, 3.0, 5.0]).unwrap();
    for (got, want) in x.iter().zip([1.0, 2.0, 3.0]) {
        assert!((got - want).abs() < 1e-12);
    }
    assert!(solve(vec![vec![1.0, 2.0], vec![2.0, 4.0]], vec![1.0, 2.0]).is_none());
}

#[test]
fn ridge_recovers_a_linear_relationship_and_shrinks_with_lambda() {
    let mut rng = Lcg(1);
    let examples: Vec<Example> = (0..500)
        .map(|bar| {
            let mut x = [0.0; N_FEATURES];
            x.iter_mut().for_each(|v| *v = rng.normal());
            Example { bar, x, y: 2.0 * x[0] - x[1] + 0.5 }
        })
        .collect();
    let probe = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let light = Ridge::fit(&examples, 1e-6).unwrap().predict(&probe);
    let heavy = Ridge::fit(&examples, 100.0).unwrap().predict(&probe);
    assert!((light - 1.5).abs() < 1e-3, "light = {light}");
    assert!((heavy - 0.5).abs() < (light - 0.5).abs());
}

#[test]
fn quantiles_and_error_stats_on_a_known_vector() {
    let errors: Vec<f64> = (1..=10).map(f64::from).collect();
    assert_eq!(quantile(&errors, 0.5), 5.5);
    assert!((quantile(&errors, 0.9) - 9.1).abs() < 1e-12);
    let stats = error_stats(&errors, 5.0);
    assert_eq!(stats.n, 10);
    assert!((stats.mean_abs_bps - 5.5).abs() < 1e-12);
    assert!((stats.p99_bps - 9.91).abs() < 1e-12);
    assert!((stats.within_tol - 0.5).abs() < 1e-12);
    assert_eq!(error_stats(&[], 5.0).n, 0);
}

#[test]
fn volatility_regimes_split_into_three_groups() {
    let data = synth(6000, 21, 0.9, 0.0006);
    let report = evaluate(&data.series(), &config(3)).unwrap();
    let names: Vec<&str> = report.by_regime.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["calm", "normal", "high vol"]);
    assert!(report.by_regime.iter().all(|(_, s)| s.n > 100));
    let high = &report.by_regime[2].1;
    let calm = &report.by_regime[0].1;
    assert!(high.mean_abs_bps > calm.mean_abs_bps);
}

#[test]
fn rows_have_causal_bands_and_exact_money() {
    let data = synth(3000, 2, 0.9, 0.0006);
    let rows = walk_forward(&data.series(), &config(3)).unwrap();
    assert!(rows[0].band_p90_bps.is_nan());
    let last = rows.last().unwrap();
    assert!(last.band_p99_bps >= last.band_p90_bps && last.band_p90_bps > 0.0);
    let by_ts = |ts: i64| data.mark.iter().find(|c| c.ts_ms == ts).unwrap().close;
    assert_eq!(last.mark_now, by_ts(last.ts_ms));
    assert_eq!(last.actual, by_ts(last.ts_ms + 3 * HOUR_MS));
}

#[test]
fn rejects_short_or_misaligned_input() {
    let data = synth(400, 1, 0.9, 0.0006);
    assert!(evaluate(&data.series(), &config(3)).is_err());

    let mut data = synth(1000, 1, 0.9, 0.0006);
    let shifted: Vec<Candle> = data.index.iter().map(|c| candle(c.ts_ms + 1, c.close_f64())).collect();
    data.index = shifted;
    let err = evaluate(&data.series(), &config(3)).err().unwrap().to_string();
    assert!(err.contains("same timestamp"), "{err}");
    assert!(evaluate(&synth(1000, 1, 0.9, 0.0006).series(), &config(0)).is_err());
}

#[test]
fn inner_join_drops_bars_missing_from_any_series() {
    let mut data = synth(800, 1, 0.9, 0.0006);
    data.index.remove(100);
    data.last.remove(300);
    let aligned: Aligned = align(&data.series(), Interval::H1, 500).unwrap();
    assert_eq!(aligned.len(), 798);
}

#[test]
fn fit_forecasts_from_the_latest_bar() {
    let data = synth(3000, 6, 0.9, 0.0006);
    let fitted = fit(&data.series(), &config(3)).unwrap();
    assert!(fitted.error.n > 1000);
    let forecast = fitted.forecast(&data.series()).unwrap();
    assert_eq!(forecast.mark_now, data.mark.last().unwrap().close);
    assert_eq!(forecast.horizon_bars, 3);
    assert!(forecast.p99_band_bps >= forecast.p90_band_bps && forecast.p90_band_bps > 0.0);
    let move_bps = (forecast.point - forecast.mark_now).abs() / forecast.mark_now * Decimal::from(10_000);
    assert!(move_bps < Decimal::from(100));
}

fn model(name: &str) -> ModelInfo {
    crate::models::find(name).unwrap()
}

#[test]
fn registry_has_the_reference_models_and_a_default() {
    let names: Vec<&str> = crate::models::all().iter().map(|m| m.name).collect();
    for want in ["naive", "basis_ar1", "basis_funding", "ridge"] {
        assert!(names.contains(&want), "{names:?}");
    }
    assert_eq!(crate::models::default_model().unwrap().name, crate::models::DEFAULT);
}

#[test]
fn naive_model_is_exactly_the_mark_stays_baseline() {
    let data = synth(2000, 21, 0.9, 0.0006);
    let eval = evaluate_with(&model("naive"), &data.series(), &config(3)).unwrap();
    let (r, b) = (&eval.report, &eval.basis);
    assert_eq!(r.model_stats.p50_bps, r.baseline.p50_bps);
    assert_eq!(r.model_stats.within_tol, r.baseline.within_tol);
    assert!(b.r2_os.abs() < 1e-9 && b.dm_p_value >= 0.5, "{} {}", b.r2_os, b.dm_p_value);
}

#[test]
fn basis_models_find_basis_skill_when_it_exists() {
    let data = synth(4000, 22, 0.9, 0.0006);
    for name in ["basis_ar1", "basis_funding", "ridge"] {
        let b = evaluate_with(&model(name), &data.series(), &config(3)).unwrap().basis;
        assert!(b.r2_os > 0.1 && b.dm_p_value < 0.01, "{name}: r2 {} p {}", b.r2_os, b.dm_p_value);
    }
}

#[test]
fn nowcast_with_a_known_index_beats_every_baseline() {
    let data = synth(4000, 23, 0.9, 0.0006);
    let r = nowcast(&model("basis_ar1"), &data.series(), &config(3)).unwrap();
    assert!(r.model_stats.p50_bps < r.index_plus_basis_now.p50_bps);
    assert!(r.index_plus_basis_now.p50_bps < r.mark_stays.p50_bps);
    assert!(r.dm_p_value < 0.01, "p {}", r.dm_p_value);
    assert!(r.assumption.contains("ahead"));
}

#[test]
fn conformal_bands_cover_close_to_nominal_through_vol_switches() {
    let data = synth(6000, 24, 0.9, 0.0006);
    for method in [BandMethod::Conformal, BandMethod::Quantile] {
        let bands = evaluate_with_bands(&model("basis_ar1"), &data.series(), &config(3), method).unwrap().bands;
        assert!(bands.n > 5000);
        assert!((0.86..=0.94).contains(&bands.coverage_90), "{method:?} {}", bands.coverage_90);
        assert!(bands.coverage_99 > 0.97, "{method:?} {}", bands.coverage_99);
    }
}

#[test]
fn a_model_only_ever_sees_the_past() {
    struct Spy(Vec<(usize, usize)>);
    impl MarkModel for Spy {
        fn forecast(&mut self, h: &History) -> Option<Forecast> {
            assert_eq!(h.ts.len(), h.now() + 1);
            assert!(h.fit_end <= h.ts.len());
            self.0.push((h.now(), h.ln_mark.len()));
            None
        }
    }
    let data = synth(800, 25, 0.9, 0.0006);
    let a = align(&data.series(), Interval::H1, 500).unwrap();
    let mut spy = Spy(Vec::new());
    let spec = super::walk::WalkSpec { horizon: 3, holdout_start_ms: None, mode: Mode::Forecast, bands: BandMethod::Conformal };
    assert!(super::walk::walk(&a, &mut spy, &spec).is_err(), "a model that never forecasts yields no rows");
    assert!(spy.0.iter().all(|(now, len)| len == &(now + 1)));
}
