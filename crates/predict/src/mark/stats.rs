//! Error statistics, rolling quantiles, per-day summaries and the Diebold-Mariano test.

use std::collections::VecDeque;

use falsify_core::Decimal;
use rust_decimal::prelude::ToPrimitive;
use statrs::distribution::{ContinuousCDF, Normal};

use crate::ErrorStats;

const DAY_MS: i64 = 86_400_000;
const MIN_DAY_ROWS: usize = 20;
const DAY_SHARE_WITHIN_TOL: f64 = 0.95;

/// Quantile with linear interpolation between order statistics; `sorted` must be ascending.
pub fn quantile(sorted: &[f64], q: f64) -> f64 {
    match sorted {
        [] => f64::NAN,
        [only] => *only,
        _ => {
            let position = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
            let low = position.floor() as usize;
            let high = (low + 1).min(sorted.len() - 1);
            sorted[low] + (sorted[high] - sorted[low]) * (position - low as f64)
        }
    }
}

pub fn error_stats(errors_bps: &[f64], tol_bps: f64) -> ErrorStats {
    let mut sorted: Vec<f64> = errors_bps.iter().copied().filter(|e| e.is_finite()).collect();
    if sorted.is_empty() {
        return ErrorStats::default();
    }
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len() as f64;
    ErrorStats {
        n: sorted.len(),
        mean_abs_bps: sorted.iter().sum::<f64>() / n,
        p50_bps: quantile(&sorted, 0.5),
        p90_bps: quantile(&sorted, 0.9),
        p99_bps: quantile(&sorted, 0.99),
        within_tol: sorted.iter().filter(|&&e| e <= tol_bps).count() as f64 / n,
    }
}

/// |predicted - actual| / actual in bps.
pub fn bps_error(predicted: Decimal, actual: Decimal) -> f64 {
    match (predicted.to_f64(), actual.to_f64()) {
        (Some(p), Some(a)) if a != 0.0 => (p - a).abs() / a.abs() * 1e4,
        _ => f64::NAN,
    }
}

/// Sorted view of the most recent `cap` values, for cheap rolling quantiles.
pub struct RollingSorted {
    cap: usize,
    sorted: Vec<f64>,
    arrival: VecDeque<f64>,
}

impl RollingSorted {
    pub fn new(cap: usize) -> Self {
        Self { cap, sorted: Vec::new(), arrival: VecDeque::new() }
    }

    pub fn push(&mut self, value: f64) {
        if self.arrival.len() == self.cap
            && let Some(oldest) = self.arrival.pop_front()
            && let Ok(at) = self.sorted.binary_search_by(|x| x.total_cmp(&oldest))
        {
            self.sorted.remove(at);
        }
        self.arrival.push_back(value);
        let at = self.sorted.partition_point(|x| x.total_cmp(&value).is_lt());
        self.sorted.insert(at, value);
    }

    pub fn len(&self) -> usize {
        self.sorted.len()
    }

    pub fn quantile(&self, q: f64) -> f64 {
        quantile(&self.sorted, q)
    }
}

pub struct DaySummary {
    pub days_meeting_target: usize,
    pub days_evaluated: usize,
    pub worst_day_p99_bps: f64,
}

/// Groups ascending timestamps by UTC day; days with fewer than 20 predictions are skipped.
pub fn summarize_days(ts_ms: &[i64], errors_bps: &[f64], tol_bps: f64) -> DaySummary {
    let mut summary = DaySummary { days_meeting_target: 0, days_evaluated: 0, worst_day_p99_bps: 0.0 };
    let mut start = 0;
    while start < ts_ms.len() {
        let day = ts_ms[start].div_euclid(DAY_MS);
        let end = start + ts_ms[start..].partition_point(|t| t.div_euclid(DAY_MS) == day);
        if end - start >= MIN_DAY_ROWS {
            let stats = error_stats(&errors_bps[start..end], tol_bps);
            summary.days_evaluated += 1;
            summary.days_meeting_target += usize::from(stats.within_tol >= DAY_SHARE_WITHIN_TOL);
            summary.worst_day_p99_bps = summary.worst_day_p99_bps.max(stats.p99_bps);
        }
        start = end;
    }
    summary
}

/// One-sided Diebold-Mariano test that the model has lower absolute error than the baseline.
/// `gain` is baseline error minus model error per row (positive = model better). The variance of
/// the mean uses a Newey-West (Bartlett) estimate, because overlapping horizons make the
/// differentials autocorrelated. Returns the p-value of H0: "model is no better".
pub fn diebold_mariano_p(gain: &[f64], horizon: usize) -> f64 {
    let n = gain.len();
    if n < 2 {
        return 1.0;
    }
    let nf = n as f64;
    let mean = gain.iter().sum::<f64>() / nf;
    let centred: Vec<f64> = gain.iter().map(|g| g - mean).collect();
    let rule_of_thumb = (4.0 * (nf / 100.0).powf(2.0 / 9.0)).floor() as usize;
    let lags = horizon.max(rule_of_thumb).min(n - 1);
    let autocov = |k: usize| (k..n).map(|t| centred[t] * centred[t - k]).sum::<f64>() / nf;
    let long_run_var = autocov(0)
        + 2.0 * (1..=lags).map(|k| (1.0 - k as f64 / (lags + 1) as f64) * autocov(k)).sum::<f64>();
    if long_run_var <= 0.0 {
        return 1.0;
    }
    let statistic = mean / (long_run_var / nf).sqrt();
    Normal::new(0.0, 1.0).map(|normal| normal.cdf(-statistic)).unwrap_or(1.0)
}
