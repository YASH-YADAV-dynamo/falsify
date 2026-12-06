//! Reference gas forecasters (research brief 3.3), all scored by the same walk-forward:
//! - `Persistence` (G0): every quantile is the exact next-block base fee.
//! - `Bootstrap` (G1, the default): resampled runs of real block fullness through the exact rule.
//! - `Quantile` (G2-lite): empirical quantiles of past `k`-block log changes, clipped to the
//!   protocol bounds. No regression: the simplest calibratable model.

use falsify_core::{GasBlock, Result};

use super::{FeeQuantiles, GasConfig, GasForecast, GasReport, evaluate_variant, protocol_bounds, simulate_quantiles, wei_to_gwei};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GasVariant {
    Persistence,
    Bootstrap,
    Quantile,
}

impl GasVariant {
    pub const ALL: [GasVariant; 3] = [GasVariant::Persistence, GasVariant::Bootstrap, GasVariant::Quantile];

    pub fn label(self) -> &'static str {
        match self {
            GasVariant::Persistence => "persistence (next block held)",
            GasVariant::Bootstrap => "fullness bootstrap",
            GasVariant::Quantile => "empirical quantile",
        }
    }
}

/// Past `k`-block changes the empirical quantiles are taken from.
const QUANTILE_WINDOW: usize = 2_000;

/// Walk-forward result of one variant, with the extras the brief asks for.
#[derive(Debug, Clone)]
pub struct GasEval {
    pub variant: GasVariant,
    pub report: GasReport,
    /// Median error of "the exact next-block fee, held": the bar to beat for k > 1.
    pub persistence_error_pct: f64,
    /// Forecasts made while the last 10 blocks averaged more than 75% full.
    pub burst_n: usize,
    pub burst_p90_coverage: f64,
    /// Forecasts with a quantile outside the protocol bounds (must be 0).
    pub outside_bounds: usize,
}

pub fn evaluate_detailed(history: &[GasBlock], cfg: &GasConfig, variant: GasVariant) -> Result<GasEval> {
    evaluate_variant(history, cfg, variant)
}

pub fn forecast_variant(history: &[GasBlock], horizon_blocks: usize, variant: GasVariant, sims: usize, seed: u64) -> Result<GasForecast> {
    let q = quantiles(history, horizon_blocks, variant, sims, seed)?;
    Ok(GasForecast {
        horizon_blocks,
        p50_gwei: wei_to_gwei(q.p50_wei),
        p90_gwei: wei_to_gwei(q.p90_wei),
        p99_gwei: wei_to_gwei(q.p99_wei),
    })
}

pub(super) fn quantiles(history: &[GasBlock], k: usize, variant: GasVariant, sims: usize, seed: u64) -> Result<FeeQuantiles> {
    let (next, low, high) = protocol_bounds(history, k)?;
    match variant {
        GasVariant::Bootstrap => simulate_quantiles(history, k, sims, seed),
        GasVariant::Persistence => Ok(FeeQuantiles { p50_wei: next, p75_wei: next, p90_wei: next, p99_wei: next }),
        GasVariant::Quantile => {
            // Block s's own next fee is history[s + 1]; its k-ahead value is history[s + k].
            let n = history.len();
            let first = n.saturating_sub(QUANTILE_WINDOW + k);
            let mut changes: Vec<f64> = (first..n.saturating_sub(k))
                .map(|s| (history[s + k].base_fee_wei.max(1) as f64 / history[s + 1].base_fee_wei.max(1) as f64).ln())
                .collect();
            if changes.is_empty() || k == 1 {
                return Ok(FeeQuantiles { p50_wei: next, p75_wei: next, p90_wei: next, p99_wei: next });
            }
            changes.sort_by(f64::total_cmp);
            let at = |q: f64| {
                let change = changes[((q * (changes.len() - 1) as f64).round() as usize).min(changes.len() - 1)];
                ((next as f64 * change.exp()) as u128).clamp(low, high)
            };
            Ok(FeeQuantiles { p50_wei: at(0.5), p75_wei: at(0.75), p90_wei: at(0.9), p99_wei: at(0.99) })
        }
    }
}
