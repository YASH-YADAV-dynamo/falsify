use falsify_core::{Candle, Decimal, Interval, Side};
use rust_decimal::prelude::FromPrimitive;

use super::touch::{PATHS, Survival, reflection, sigma_after, triplets};
use super::*;

const MINUTE: i64 = 60_000;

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
    Decimal::from_f64(x).unwrap().round_dp(6)
}

/// 1m candles from a Brownian path sampled 30 times per bar; per-bar vol `bar_sd` (log), with
/// optional jumps (probability per bar, size sd) and vol blocks switching every 500 bars.
fn candles(n: usize, seed: u64, bar_sd: f64, jump: (f64, f64), switching: bool) -> Vec<Candle> {
    let mut rng = Lcg(seed);
    let mut x = 50_000f64.ln();
    let mut mult = 1.0;
    (0..n)
        .map(|i| {
            if switching && i % 500 == 0 {
                mult = [0.5, 1.0, 2.0][(rng.uniform() * 3.0) as usize % 3];
            }
            let (open, mut hi, mut lo) = (x, x, x);
            for _ in 0..30 {
                x += bar_sd * mult * rng.normal() / 30f64.sqrt();
                hi = hi.max(x);
                lo = lo.min(x);
            }
            if rng.uniform() < jump.0 {
                x += jump.1 * rng.normal();
                hi = hi.max(x);
                lo = lo.min(x);
            }
            let p = |v: f64| dec(v.exp());
            Candle { ts_ms: i as i64 * MINUTE, open: p(open), high: p(hi), low: p(lo), close: p(x), volume: Decimal::ZERO, turnover: Decimal::ZERO }
        })
        .collect()
}

fn cfg(horizon_bars: usize, leverages: Vec<f64>) -> LiqConfig {
    LiqConfig {
        interval: Interval::M1,
        horizon_bars,
        leverages,
        mmr: Decimal::new(5, 3),
        fee_bps: Decimal::new(55, 1),
        tol_bps: 5.0,
        holdout_start_ms: None,
    }
}

#[test]
fn simulated_touch_matches_reflection_on_brownian_candles() {
    let data = candles(20_000, 1, 0.001, (0.0, 0.0), false);
    let sigma = sigma_after(&data);
    let library = triplets(&data, &sigma, MINUTE);
    let curve = Survival::build(&library, 20, PATHS, 3).unwrap();
    // Parkinson on 30 sampled points understates the range, so the estimated sigma is low; the
    // simulation is in those same units, the formula needs the true one.
    let estimated = sigma[1000..].iter().sum::<f64>() / (sigma.len() - 1000) as f64;
    for d in [1.0, 2.0, 4.0, 6.0] {
        let (sim, formula) = (curve.probability(Side::Long, d), reflection(d * estimated / 0.001, 20));
        // Same process, so they agree up to Monte Carlo error and the 30-step discretisation.
        assert!((sim - formula).abs() < 0.03 + 0.15 * formula, "d {d}: sim {sim} vs reflection {formula}");
        assert!(curve.probability(Side::Short, d) > 0.0);
    }
    assert!(curve.probability(Side::Long, 1.0) > curve.probability(Side::Long, 3.0));
    assert_eq!(curve.probability(Side::Long, 1e9), 0.0);
}

#[test]
fn calibrated_replay_scores_probabilities_and_beats_reflection_under_jumps() {
    let data = candles(16_000, 2, 0.0008, (0.01, 0.006), true);
    let r = evaluate_calibrated(&data, &cfg(30, vec![50.0, 75.0, 100.0])).unwrap();
    assert!(r.enough_events, "triggers {}", r.triggers);
    assert!(r.episodes > 10 && r.episodes <= r.triggers);
    let ratio = r.fhs.expected_triggers / r.triggers as f64;
    assert!((0.75..=1.25).contains(&ratio), "expected {} vs {}", r.fhs.expected_triggers, r.triggers);
    assert!(r.brier_skill > 0.0, "skill {}", r.brier_skill);
    assert_eq!(r.fhs.bins.iter().map(|b| b.n).sum::<usize>(), r.n_positions);
    assert!(r.fhs.at_top.flagged > 0 && r.fhs.at_low.recall >= r.fhs.at_top.recall);
}

#[test]
fn calibrated_replay_refuses_to_judge_with_few_triggers() {
    let data = candles(5_000, 3, 0.0001, (0.0, 0.0), false);
    let r = evaluate_calibrated(&data, &cfg(5, vec![10.0])).unwrap();
    assert!(!r.enough_events);
    assert!(r.gates.iter().all(|g| !g.pass));
    assert!(r.gates[1].detail.contains("too few triggers to judge"));
}

#[test]
fn calibrated_replay_rejects_bad_input() {
    let data = candles(3_000, 4, 0.001, (0.0, 0.0), false);
    assert!(evaluate_calibrated(&data, &cfg(0, vec![10.0])).is_err());
    assert!(evaluate_calibrated(&data, &cfg(5, vec![])).is_err());
    assert!(evaluate_calibrated(&data[..100], &cfg(5, vec![10.0])).is_err());
}

#[test]
fn touch_forecast_ranks_closer_positions_higher() {
    let data = candles(5_000, 5, 0.001, (0.0, 0.0), false);
    let mark = data.last().unwrap().close;
    let pos = |id: &str, leverage: i64| Position {
        id: id.into(),
        side: Side::Long,
        entry: mark,
        qty: Decimal::ONE,
        leverage: Decimal::from(leverage),
        mmr: DEFAULT_MMR,
    };
    let positions = [pos("near", 100), pos("far", 10)];
    for method in [TouchMethod::Fhs, TouchMethod::Reflection] {
        let rows = forecast_touch(&positions, &data, Interval::M1, 30, Decimal::ZERO, method).unwrap();
        assert!(rows[0].prob_hit > rows[1].prob_hit, "{method:?}");
        assert!(rows.iter().all(|r| (0.0..=1.0).contains(&r.prob_hit)));
    }
}
