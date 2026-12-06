//! Statistics and plain-English lessons. Statistics are f64 on purpose; money stays Decimal.
//! PUBLIC API IS A CONTRACT: fill in bodies; do not change signatures.

mod lessons;
mod metrics;
mod moments;
#[cfg(test)]
mod testkit;

use falsify_core::{BacktestConfig, BacktestResult, Metrics, Note};

pub struct StatsContext {
    /// Parameter sets tried so far for this strategy+symbol, INCLUDING this one (>= 1).
    pub trials: u32,
    /// Half-life in days for recency weighting. None = skip `recent_weighted_sharpe`.
    pub half_life_days: Option<f64>,
}

/// All headline numbers from a backtest result. Daily returns are the unit of analysis.
/// Degenerate inputs (fewer than 2 days, zero variance) give 0.0 ratios, never NaN or infinity.
pub fn compute(result: &BacktestResult, initial_equity: rust_decimal::Decimal, ctx: &StatsContext) -> Metrics {
    metrics::compute(result, initial_equity, ctx)
}

/// Exponential recency weights, oldest first, newest = 1.0, halving every `half_life` steps.
pub fn recency_weights(n: usize, half_life: f64) -> Vec<f64> {
    (0..n).map(|i| 0.5f64.powf((n - 1 - i) as f64 / half_life.max(1e-9))).collect()
}

pub struct LessonContext<'a> {
    pub cfg: &'a BacktestConfig,
    pub params_count: usize,
    pub holdout_used: bool,
    /// Earlier runs that already looked at the sealed holdout for this strategy+symbol.
    pub previous_holdout_looks: u32,
    pub data_days: usize,
}

/// Classic backtesting mistakes spotted in this result, most serious first. At most 5.
pub fn lessons(_result: &BacktestResult, metrics: &Metrics, ctx: &LessonContext) -> Vec<Note> {
    lessons::collect(metrics, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recency_weights_halve_every_half_life() {
        let w = recency_weights(21, 5.0);
        assert_eq!(w.len(), 21);
        assert_eq!(w[20], 1.0);
        assert!((w[15] - 0.5).abs() < 1e-12);
        assert!((w[10] - 0.25).abs() < 1e-12);
        assert!((w[0] - 0.0625).abs() < 1e-12);
    }

    #[test]
    fn recency_weights_edge_cases() {
        assert!(recency_weights(0, 5.0).is_empty());
        assert_eq!(recency_weights(1, 5.0), vec![1.0]);
        let w = recency_weights(5, f64::INFINITY);
        assert!(w.iter().all(|x| (x - 1.0).abs() < 1e-12));
    }
}
