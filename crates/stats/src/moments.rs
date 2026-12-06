//! Plain descriptive statistics on slices of daily returns.

/// Below this a standard deviation counts as zero (constant returns leave float dust).
pub(crate) const ZERO_SPREAD: f64 = 1e-12;
pub(crate) const DAYS_PER_YEAR: f64 = 365.0;

pub(crate) fn finite_or_zero(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

pub(crate) fn mean(x: &[f64]) -> f64 {
    if x.is_empty() { 0.0 } else { x.iter().sum::<f64>() / x.len() as f64 }
}

/// Sum of squared deviations from the mean, divided by `divisor`.
fn spread_squared(x: &[f64], divisor: f64) -> f64 {
    let m = mean(x);
    x.iter().map(|v| (v - m).powi(2)).sum::<f64>() / divisor
}

/// Sample standard deviation (n - 1). 0.0 for fewer than 2 points.
pub(crate) fn sample_std(x: &[f64]) -> f64 {
    if x.len() < 2 { 0.0 } else { spread_squared(x, (x.len() - 1) as f64).sqrt() }
}

/// Mean / sample std. 0.0 when there is no spread.
pub(crate) fn per_period_sharpe(x: &[f64]) -> f64 {
    let std = sample_std(x);
    if std < ZERO_SPREAD { 0.0 } else { mean(x) / std }
}

pub(crate) fn annualise(per_day: f64) -> f64 {
    per_day * DAYS_PER_YEAR.sqrt()
}

/// Root mean square of the negative returns (target 0), over all observations.
pub(crate) fn downside_deviation(x: &[f64]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v.min(0.0).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

/// k-th central moment divided by the population standard deviation to the power k.
fn standardized_moment(x: &[f64], k: i32) -> f64 {
    if x.len() < 2 {
        return 0.0;
    }
    let std = spread_squared(x, x.len() as f64).sqrt();
    if std < ZERO_SPREAD {
        return 0.0;
    }
    let m = mean(x);
    x.iter().map(|v| (v - m).powi(k)).sum::<f64>() / x.len() as f64 / std.powi(k)
}

pub(crate) fn skew(x: &[f64]) -> f64 {
    standardized_moment(x, 3)
}

/// Raw kurtosis: a normal distribution scores 3.
pub(crate) fn kurtosis(x: &[f64]) -> f64 {
    standardized_moment(x, 4)
}

/// Weighted mean / weighted std, with the usual reliability correction so that equal
/// weights reproduce the plain sample std. 0.0 when there is no spread.
pub(crate) fn weighted_per_period_sharpe(x: &[f64], w: &[f64]) -> f64 {
    let total: f64 = w.iter().sum();
    let total_sq: f64 = w.iter().map(|v| v * v).sum();
    let denominator = total - total_sq / total;
    if x.len() < 2 || x.len() != w.len() || total <= 0.0 || denominator <= 0.0 {
        return 0.0;
    }
    let m = x.iter().zip(w).map(|(v, wi)| v * wi).sum::<f64>() / total;
    let var = x.iter().zip(w).map(|(v, wi)| wi * (v - m).powi(2)).sum::<f64>() / denominator;
    let std = var.sqrt();
    if std < ZERO_SPREAD { 0.0 } else { m / std }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINEAR: [f64; 5] = [0.01, 0.02, 0.03, 0.04, 0.05];
    const ONE_BIG_DAY: [f64; 5] = [0.0, 0.0, 0.0, 0.0, 1.0];

    #[test]
    fn mean_and_std_of_a_known_series() {
        assert!((mean(&LINEAR) - 0.03).abs() < 1e-15);
        // sample variance = 0.001 / 4
        assert!((sample_std(&LINEAR) - (0.00025f64).sqrt()).abs() < 1e-15);
    }

    #[test]
    fn skew_and_kurtosis_of_known_series() {
        assert!(skew(&LINEAR).abs() < 1e-12);
        assert!((kurtosis(&LINEAR) - 1.7).abs() < 1e-12);
        assert!((skew(&ONE_BIG_DAY) - 1.5).abs() < 1e-12);
        assert!((kurtosis(&ONE_BIG_DAY) - 3.25).abs() < 1e-12);
    }

    #[test]
    fn two_point_series_has_kurtosis_one() {
        let alternating: Vec<f64> = (0..100).map(|i| if i % 2 == 0 { 0.01 } else { -0.01 }).collect();
        assert!((kurtosis(&alternating) - 1.0).abs() < 1e-12);
        assert!(skew(&alternating).abs() < 1e-12);
        assert_eq!(per_period_sharpe(&alternating), 0.0);
    }

    #[test]
    fn constant_series_is_all_zero() {
        let flat = vec![0.01; 50];
        assert_eq!(per_period_sharpe(&flat), 0.0);
        assert_eq!(skew(&flat), 0.0);
        assert_eq!(kurtosis(&flat), 0.0);
    }

    #[test]
    fn tiny_inputs_do_not_blow_up() {
        assert_eq!(sample_std(&[0.01]), 0.0);
        assert_eq!(per_period_sharpe(&[]), 0.0);
        assert_eq!(downside_deviation(&[]), 0.0);
        assert_eq!(skew(&[0.5]), 0.0);
    }

    #[test]
    fn downside_deviation_ignores_gains() {
        let dd = downside_deviation(&[0.02, -0.01, 0.03, -0.02]);
        assert!((dd - (1.25e-4f64).sqrt()).abs() < 1e-15);
    }

    #[test]
    fn equal_weights_match_plain_sharpe() {
        let w = vec![1.0; LINEAR.len()];
        assert!((weighted_per_period_sharpe(&LINEAR, &w) - per_period_sharpe(&LINEAR)).abs() < 1e-12);
    }

    #[test]
    fn weighted_sharpe_rejects_bad_weights() {
        assert_eq!(weighted_per_period_sharpe(&LINEAR, &[1.0, 1.0]), 0.0);
        assert_eq!(weighted_per_period_sharpe(&LINEAR, &[0.0; 5]), 0.0);
        // one dominant weight leaves nothing to estimate a spread from
        assert_eq!(weighted_per_period_sharpe(&[0.1, 0.2], &[1.0, 0.0]), 0.0);
    }
}
