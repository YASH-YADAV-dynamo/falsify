//! Replay that scores touch PROBABILITIES (research brief 2.5): synthetic positions opened at
//! past bars, each given a probability by both methods, then checked against the mark candles'
//! high/low over the next `horizon_bars`. Scored by Brier score, log loss and a reliability
//! table; precision/recall only at a low flag threshold and at the top 2% of probabilities.
//! Fewer than 100 triggers: the report refuses to judge.

use falsify_core::{Candle, Decimal, Error, Result, Side};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};

use super::replay::first_touch_bar;
use super::touch::{PATHS, Survival, TouchMethod, reflection, sigma_after, triplets};
use super::{LiqConfig, Position, liquidation_price};
use crate::Gate;
use crate::mark::stats::diebold_mariano_p;

pub const MIN_TRIGGERS: usize = 100;
/// Low flag threshold: "worth a look" rather than "will happen".
pub const LOW_FLAG: f64 = 0.05;
/// The top share of probabilities flagged in the second precision/recall view.
pub const TOP_SHARE: f64 = 0.02;
const MAX_POSITIONS: usize = 200_000;
const LIBRARY_DAYS: i64 = 30;
const REBUILD_DAYS: i64 = 1;
/// Bars of triplets needed before the first scored position.
const MIN_LIBRARY_BARS: usize = 2_000;
const DAY_MS: i64 = 86_400_000;
const SEED: u64 = 0x51_7cc1_b727_220a;
const BIN_EDGES: [f64; 8] = [0.0, 0.01, 0.05, 0.1, 0.2, 0.4, 0.7, 1.0];

#[derive(Debug, Clone)]
pub struct ReliabilityBin {
    pub lo: f64,
    pub hi: f64,
    pub n: usize,
    pub mean_p: f64,
    pub hit_rate: f64,
}

#[derive(Debug, Clone)]
pub struct FlagScore {
    pub threshold: f64,
    pub flagged: usize,
    pub precision: f64,
    pub recall: f64,
}

#[derive(Debug, Clone)]
pub struct MethodScore {
    pub method: TouchMethod,
    pub brier: f64,
    pub log_loss: f64,
    /// Sum of probabilities: the triggers this method expected.
    pub expected_triggers: f64,
    pub bins: Vec<ReliabilityBin>,
    pub at_low: FlagScore,
    pub at_top: FlagScore,
}

#[derive(Debug, Clone)]
pub struct CalibratedReport {
    pub horizon_bars: usize,
    pub n_positions: usize,
    /// Positions whose liquidation price the mark high/low touched within the horizon.
    pub triggers: usize,
    /// Trigger times at least one horizon apart: roughly independent events.
    pub episodes: usize,
    pub base_rate: f64,
    pub fhs: MethodScore,
    pub reflection: MethodScore,
    /// 1 - Brier(FHS) / Brier(reflection). Above 0 = FHS better.
    pub brier_skill: f64,
    /// One-sided Diebold-Mariano p-value on Brier differences, summed per time (HAC).
    pub brier_dm_p: f64,
    pub enough_events: bool,
    pub gates: Vec<Gate>,
}

struct Scored {
    t: usize,
    fhs: f64,
    refl: f64,
    hit: bool,
}

/// Scores both touch methods on synthetic isolated positions opened at `mark` closes.
/// `cfg.holdout_start_ms` set: only positions opened at or after it are scored (as `evaluate`).
pub fn evaluate_calibrated(mark: &[Candle], cfg: &LiqConfig) -> Result<CalibratedReport> {
    let h = cfg.horizon_bars;
    if h == 0 {
        return Err(Error::Invalid("horizon_bars must be >= 1".into()));
    }
    if mark.windows(2).any(|w| w[1].ts_ms <= w[0].ts_ms) {
        return Err(Error::Invalid("mark candles must be strictly ascending by time".into()));
    }
    let leverages = cfg
        .leverages
        .iter()
        .map(|&l| Decimal::from_f64(l).filter(|d| *d > Decimal::ONE).ok_or_else(|| Error::Invalid(format!("leverage {l} must be > 1"))))
        .collect::<Result<Vec<_>>>()?;
    if leverages.is_empty() {
        return Err(Error::Invalid("at least one leverage is required".into()));
    }
    let bar_ms = cfg.interval.millis();
    let sigma = sigma_after(mark);
    let library = triplets(mark, &sigma, bar_ms);
    let library_bars = (LIBRARY_DAYS * DAY_MS / bar_ms) as usize;
    let rebuild_every = ((REBUILD_DAYS * DAY_MS / bar_ms) as usize).max(1);

    let first = MIN_LIBRARY_BARS.max(h + 1);
    let last = mark.len().saturating_sub(h + 1);
    if first > last {
        return Err(Error::Invalid(format!(
            "need more than {} mark candles for a {h}-bar replay, got {}",
            first + h,
            mark.len()
        )));
    }
    let per_time = leverages.len() * 2;
    let stride = ((last - first + 1) * per_time).div_ceil(MAX_POSITIONS).max(1);

    let mut scored: Vec<Scored> = Vec::new();
    let mut survival: Option<(usize, Survival)> = None;
    for t in (first..=last).step_by(stride) {
        if cfg.holdout_start_ms.is_some_and(|start| mark[t].ts_ms < start) {
            continue;
        }
        let window = &mark[t + 1..=t + h];
        let s_t = sigma[t];
        if window[h - 1].ts_ms - mark[t].ts_ms != h as i64 * bar_ms || !(s_t.is_finite() && s_t > 0.0) {
            continue;
        }
        if survival.as_ref().is_none_or(|(at, _)| t >= at + rebuild_every) {
            // Triplets of bars <= t only: all known at the close of t.
            let from = (t + 1).saturating_sub(library_bars);
            let seed = SEED ^ (t as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            survival = Survival::build(&library[from..=t], h, PATHS, seed).map(|s| (t, s));
        }
        let Some((_, curve)) = &survival else { continue };
        let Some(mark_now) = mark[t].close.to_f64().filter(|m| *m > 0.0) else { continue };
        for &leverage in &leverages {
            for side in [Side::Long, Side::Short] {
                let position = Position { id: String::new(), side, entry: mark[t].close, qty: Decimal::ONE, leverage, mmr: cfg.mmr };
                let Ok(liq) = liquidation_price(&position, cfg.fee_bps) else { continue };
                let Some(liq_f) = liq.to_f64().filter(|l| *l > 0.0) else { continue };
                let distance = (mark_now / liq_f).ln().abs() / s_t;
                let hit = first_touch_bar(side, liq, window, mark[t].ts_ms, bar_ms).is_some();
                scored.push(Scored { t, fhs: curve.probability(side, distance), refl: reflection(distance, h), hit });
            }
        }
    }
    if scored.is_empty() {
        return Err(Error::Invalid("no position could be scored: the mark history has gaps or is too short".into()));
    }
    Ok(report(&scored, h, stride))
}

fn report(scored: &[Scored], h: usize, stride: usize) -> CalibratedReport {
    let n = scored.len();
    let triggers = scored.iter().filter(|s| s.hit).count();
    let mut episodes = 0;
    let mut last_episode: Option<usize> = None;
    for s in scored.iter().filter(|s| s.hit) {
        if last_episode.is_none_or(|t| s.t >= t + h) {
            episodes += 1;
            last_episode = Some(s.t);
        }
    }
    let fhs = method_score(TouchMethod::Fhs, scored, |s| s.fhs);
    let refl = method_score(TouchMethod::Reflection, scored, |s| s.refl);
    let brier_skill = if refl.brier > 0.0 { 1.0 - fhs.brier / refl.brier } else { f64::NAN };
    let brier_dm_p = diebold_mariano_p(&per_time_gain(scored), h.div_ceil(stride));
    let enough_events = triggers >= MIN_TRIGGERS;
    let gates = gates(&fhs, &refl, triggers, brier_skill, brier_dm_p);
    CalibratedReport {
        horizon_bars: h,
        n_positions: n,
        triggers,
        episodes,
        base_rate: triggers as f64 / n as f64,
        fhs,
        reflection: refl,
        brier_skill,
        brier_dm_p,
        enough_events,
        gates,
    }
}

/// Brier(reflection) - Brier(FHS) summed over the positions opened at the same time.
fn per_time_gain(scored: &[Scored]) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    let mut current: Option<usize> = None;
    for s in scored {
        let y = f64::from(u8::from(s.hit));
        let gain = (s.refl - y).powi(2) - (s.fhs - y).powi(2);
        match (current == Some(s.t), out.last_mut()) {
            (true, Some(last)) => *last += gain,
            _ => {
                out.push(gain);
                current = Some(s.t);
            }
        }
    }
    out
}

fn method_score(method: TouchMethod, scored: &[Scored], p_of: impl Fn(&Scored) -> f64) -> MethodScore {
    let n = scored.len() as f64;
    let floor = 0.5 / PATHS as f64;
    let (mut brier, mut log_loss, mut expected) = (0.0, 0.0, 0.0);
    for s in scored {
        let (p, y) = (p_of(s), f64::from(u8::from(s.hit)));
        brier += (p - y).powi(2);
        let q = p.clamp(floor, 1.0 - floor);
        log_loss -= y * q.ln() + (1.0 - y) * (1.0 - q).ln();
        expected += p;
    }
    let mut probs: Vec<f64> = scored.iter().map(&p_of).collect();
    probs.sort_by(f64::total_cmp);
    let top_threshold = probs[((1.0 - TOP_SHARE) * (probs.len() - 1) as f64) as usize].max(floor);
    MethodScore {
        method,
        brier: brier / n,
        log_loss: log_loss / n,
        expected_triggers: expected,
        bins: bins(scored, &p_of),
        at_low: flag_score(scored, &p_of, LOW_FLAG),
        at_top: flag_score(scored, &p_of, top_threshold),
    }
}

fn bins(scored: &[Scored], p_of: &impl Fn(&Scored) -> f64) -> Vec<ReliabilityBin> {
    BIN_EDGES
        .windows(2)
        .enumerate()
        .map(|(i, edge)| {
            let last = i == BIN_EDGES.len() - 2;
            let inside: Vec<&Scored> =
                scored.iter().filter(|s| p_of(s) >= edge[0] && (p_of(s) < edge[1] || (last && p_of(s) <= edge[1]))).collect();
            let k = inside.len().max(1) as f64;
            ReliabilityBin {
                lo: edge[0],
                hi: edge[1],
                n: inside.len(),
                mean_p: inside.iter().map(|s| p_of(s)).sum::<f64>() / k,
                hit_rate: inside.iter().filter(|s| s.hit).count() as f64 / k,
            }
        })
        .collect()
}

fn flag_score(scored: &[Scored], p_of: &impl Fn(&Scored) -> f64, threshold: f64) -> FlagScore {
    let flagged = scored.iter().filter(|s| p_of(s) >= threshold).count();
    let caught = scored.iter().filter(|s| p_of(s) >= threshold && s.hit).count();
    let triggered = scored.iter().filter(|s| s.hit).count();
    let ratio = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f64 / b as f64 };
    FlagScore { threshold, flagged, precision: ratio(caught, flagged), recall: ratio(caught, triggered) }
}

fn gates(fhs: &MethodScore, refl: &MethodScore, triggers: usize, skill: f64, dm_p: f64) -> Vec<Gate> {
    let enough = triggers >= MIN_TRIGGERS;
    let too_few = || format!("too few triggers to judge ({triggers} < {MIN_TRIGGERS}): try a longer --horizon or more --days");
    let ratio = fhs.expected_triggers / triggers.max(1) as f64;
    vec![
        Gate {
            name: "enough triggers to judge".into(),
            pass: enough,
            detail: if enough { format!("{triggers} triggers (need >= {MIN_TRIGGERS})") } else { too_few() },
        },
        Gate {
            name: "simulation beats the reflection baseline".into(),
            pass: enough && skill > 0.0 && dm_p < 0.01,
            detail: if enough {
                format!("Brier {:.5} vs {:.5}, skill {:+.1}%, Diebold-Mariano p = {dm_p:.4} (need < 0.01)", fhs.brier, refl.brier, skill * 100.0)
            } else {
                too_few()
            },
        },
        Gate {
            name: "expected triggers match actual (within 25%)".into(),
            pass: enough && (0.75..=1.25).contains(&ratio),
            detail: if enough {
                format!("expected {:.0}, actual {triggers} (reflection expected {:.0})", fhs.expected_triggers, refl.expected_triggers)
            } else {
                too_few()
            },
        },
    ]
}
