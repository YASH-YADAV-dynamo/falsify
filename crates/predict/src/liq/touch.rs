//! Probability that the mark touches a level within `h` bars (research brief 2.3).
//!
//! - `Reflection` (L0, baseline): driftless Brownian motion, P = 2 Phi(-d / (sigma sqrt h)).
//! - `Fhs` (L1, main): filtered historical simulation. Each past mark candle becomes a triplet
//!   (close, high, low) relative to the previous close, divided by the volatility known before it.
//!   Blocks of `h` consecutive triplets, rescaled by today's volatility, give path extremes with
//!   the fat tails, jumps and intrabar wicks of the real series. Extremes are cached sorted, so a
//!   probability is one binary search.
//!
//! Volatility: EWMA of each candle's Parkinson variance (range-based, brief 1.4), causal.

use falsify_core::{Candle, Side};
use rust_decimal::prelude::ToPrimitive;

use super::normal_cdf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchMethod {
    Reflection,
    Fhs,
}

impl TouchMethod {
    pub fn label(self) -> &'static str {
        match self {
            TouchMethod::Reflection => "reflection (Brownian)",
            TouchMethod::Fhs => "filtered historical simulation",
        }
    }
}

/// EWMA half-life of the per-bar variance, in bars. Not tuned.
const EWMA_HALF_LIFE: f64 = 120.0;
pub const PATHS: usize = 10_000;

fn ln(price: rust_decimal::Decimal) -> Option<f64> {
    price.to_f64().filter(|p| p.is_finite() && *p > 0.0).map(f64::ln)
}

/// Per-bar log volatility known after the close of each bar (EWMA of Parkinson variance; the
/// squared close-to-close return when high/low are missing). NaN until the first input.
pub fn sigma_after(candles: &[Candle]) -> Vec<f64> {
    let lambda = 0.5f64.powf(1.0 / EWMA_HALF_LIFE);
    let mut state: Option<f64> = None;
    let mut prev_close: Option<f64> = None;
    candles
        .iter()
        .map(|c| {
            let close = ln(c.close);
            let input = match (ln(c.high), ln(c.low)) {
                (Some(h), Some(l)) if h > l => Some((h - l).powi(2) / (4.0 * std::f64::consts::LN_2)),
                _ => close.zip(prev_close).map(|(c, p)| (c - p).powi(2)),
            };
            prev_close = close.or(prev_close);
            if let Some(x) = input.filter(|x| x.is_finite()) {
                state = Some(state.map_or(x, |s| lambda * s + (1.0 - lambda) * x));
            }
            state.map_or(f64::NAN, f64::sqrt)
        })
        .collect()
}

/// One candle relative to the previous close, in units of the volatility known before it.
#[derive(Debug, Clone, Copy)]
pub struct Triplet {
    pub close: f64,
    pub high: f64,
    pub low: f64,
}

/// Triplet of each bar (None when the previous bar is missing or volatility is not known yet).
pub fn triplets(candles: &[Candle], sigma: &[f64], bar_ms: i64) -> Vec<Option<Triplet>> {
    (0..candles.len())
        .map(|s| {
            if s == 0 || candles[s].ts_ms - candles[s - 1].ts_ms != bar_ms {
                return None;
            }
            let scale = sigma[s - 1];
            if !(scale.is_finite() && scale > 0.0) {
                return None;
            }
            let prev = ln(candles[s - 1].close)?;
            let c = ln(candles[s].close)?;
            let h = ln(candles[s].high).unwrap_or(c).max(c);
            let l = ln(candles[s].low).unwrap_or(c).min(c);
            Some(Triplet { close: (c - prev) / scale, high: (h - prev) / scale, low: (l - prev) / scale })
        })
        .collect()
}

/// Sorted extremes of simulated `h`-bar paths, in units of the volatility at the start.
pub struct Survival {
    /// Path minima, ascending (most negative first).
    minima: Vec<f64>,
    /// Path maxima, ascending.
    maxima: Vec<f64>,
}

impl Survival {
    /// Block bootstrap over `library` (consecutive triplets, None = gap). None when no block of
    /// `horizon` consecutive triplets exists.
    pub fn build(library: &[Option<Triplet>], horizon: usize, paths: usize, seed: u64) -> Option<Survival> {
        if horizon == 0 {
            return None;
        }
        let starts: Vec<usize> = (0..library.len().saturating_sub(horizon - 1))
            .filter(|&s| library[s..s + horizon].iter().all(Option::is_some))
            .collect();
        if starts.is_empty() || paths == 0 {
            return None;
        }
        let mut rng = SplitMix64(seed);
        let mut minima = Vec::with_capacity(paths);
        let mut maxima = Vec::with_capacity(paths);
        for _ in 0..paths {
            let start = starts[rng.below(starts.len())];
            let (mut level, mut low, mut high) = (0.0f64, f64::INFINITY, f64::NEG_INFINITY);
            for t in library[start..start + horizon].iter().flatten() {
                low = low.min(level + t.low);
                high = high.max(level + t.high);
                level += t.close;
            }
            minima.push(low);
            maxima.push(high);
        }
        minima.sort_by(f64::total_cmp);
        maxima.sort_by(f64::total_cmp);
        Some(Survival { minima, maxima })
    }

    /// P(touch) for a level `distance` volatility units away (> 0) on the losing side of `side`.
    pub fn probability(&self, side: Side, distance: f64) -> f64 {
        let n = self.minima.len() as f64;
        match side {
            Side::Long => self.minima.partition_point(|&m| m <= -distance) as f64 / n,
            Side::Short => (self.maxima.len() - self.maxima.partition_point(|&m| m < distance)) as f64 / n,
        }
    }
}

/// Driftless Brownian touch probability for a level `distance` volatility units away.
pub fn reflection(distance: f64, horizon: usize) -> f64 {
    (2.0 * normal_cdf(-distance / (horizon as f64).sqrt())).min(1.0)
}

/// Splitmix64: tiny, fast, and good enough for resampling.
struct SplitMix64(u64);

impl SplitMix64 {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}
