//! Builds `Metrics` from a backtest result.

use falsify_core::{BacktestResult, Decimal, Metrics, Trade};
use rust_decimal::prelude::ToPrimitive;
use statrs::distribution::{Binomial, DiscreteCDF};
use statrs::function::erf::{erf_inv, erfc};

use crate::StatsContext;
use crate::moments::{
    annualise, downside_deviation, finite_or_zero, kurtosis, mean, per_period_sharpe, skew, weighted_per_period_sharpe,
    DAYS_PER_YEAR,
};
use crate::recency_weights;

/// Profit factor reported when there are wins but no losses at all.
const PROFIT_FACTOR_CAP: f64 = 99.0;
const EULER_MASCHERONI: f64 = 0.577_215_664_9;
/// Keeps the DSR denominator real when skew and kurtosis are extreme.
const MIN_RADICAND: f64 = 1e-6;

pub(crate) fn compute(result: &BacktestResult, initial_equity: Decimal, ctx: &StatsContext) -> Metrics {
    let returns: Vec<f64> = result.daily_returns.iter().map(|d| d.ret).collect();
    let days = returns.len();
    let total_return = finite_or_zero(result.total_return(initial_equity));
    let cagr = cagr(total_return, days);
    let max_drawdown = max_drawdown(result, initial_equity);
    let trades = trade_stats(&result.trades);

    Metrics {
        total_return,
        cagr,
        sharpe: annualise(per_period_sharpe(&returns)),
        sortino: sortino(&returns),
        max_drawdown,
        calmar: if max_drawdown < 0.0 { finite_or_zero(cagr / max_drawdown.abs()) } else { 0.0 },
        n_trades: result.trades.len(),
        win_rate: trades.win_rate,
        profit_factor: trades.profit_factor,
        avg_trade_return: trades.avg_return,
        exposure: if result.bars == 0 { 0.0 } else { result.bars_in_market as f64 / result.bars as f64 },
        days,
        skew: skew(&returns),
        kurtosis: kurtosis(&returns),
        hit_rate_days: share_of_positive_days(&returns),
        sign_test_p: sign_test_p(&returns),
        t_stat: newey_west_t(&returns, newey_west_lag(days)),
        deflated_sharpe: deflated_sharpe(&returns, ctx.trials),
        trials: ctx.trials,
        recent_weighted_sharpe: ctx.half_life_days.map(|h| recent_weighted_sharpe(&returns, h)),
        top5_days_share: top5_days_share(&returns),
    }
}

/// Compound annual growth over a 365-day year. A wipe-out reports -100%.
fn cagr(total_return: f64, days: usize) -> f64 {
    if days == 0 {
        return 0.0;
    }
    let growth = 1.0 + total_return;
    if growth <= 0.0 {
        return -1.0;
    }
    finite_or_zero(growth.powf(DAYS_PER_YEAR / days as f64) - 1.0)
}

/// Worst peak-to-trough fall as a negative fraction. The starting equity counts as a peak.
fn max_drawdown(result: &BacktestResult, initial_equity: Decimal) -> f64 {
    let mut peak = initial_equity.to_f64().unwrap_or(0.0);
    let mut worst = 0.0f64;
    for point in &result.equity {
        let equity = point.equity.to_f64().unwrap_or(0.0);
        peak = peak.max(equity);
        if peak > 0.0 {
            worst = worst.min((equity - peak) / peak);
        }
    }
    finite_or_zero(worst)
}

fn sortino(returns: &[f64]) -> f64 {
    let downside = downside_deviation(returns);
    if downside < crate::moments::ZERO_SPREAD { 0.0 } else { annualise(mean(returns) / downside) }
}

struct TradeStats {
    win_rate: f64,
    profit_factor: f64,
    avg_return: f64,
}

fn trade_stats(trades: &[Trade]) -> TradeStats {
    if trades.is_empty() {
        return TradeStats { win_rate: 0.0, profit_factor: 0.0, avg_return: 0.0 };
    }
    let pnl = |t: &Trade| t.pnl.to_f64().unwrap_or(0.0);
    let gross_win: f64 = trades.iter().map(pnl).filter(|p| *p > 0.0).sum();
    let gross_loss: f64 = trades.iter().map(pnl).filter(|p| *p < 0.0).map(f64::abs).sum();
    let wins = trades.iter().filter(|t| pnl(t) > 0.0).count();

    let profit_factor = if gross_loss > 0.0 {
        (gross_win / gross_loss).min(PROFIT_FACTOR_CAP)
    } else if gross_win > 0.0 {
        PROFIT_FACTOR_CAP
    } else {
        0.0
    };

    let returns: Vec<f64> = trades.iter().filter_map(trade_return).collect();
    TradeStats {
        win_rate: wins as f64 / trades.len() as f64,
        profit_factor: finite_or_zero(profit_factor),
        avg_return: mean(&returns),
    }
}

/// PnL as a fraction of the notional the trade put at risk.
fn trade_return(trade: &Trade) -> Option<f64> {
    let notional = (trade.entry_price * trade.qty).to_f64()?;
    if notional <= 0.0 {
        return None;
    }
    Some(trade.pnl.to_f64()? / notional)
}

fn share_of_positive_days(returns: &[f64]) -> f64 {
    if returns.is_empty() {
        return 0.0;
    }
    returns.iter().filter(|r| **r > 0.0).count() as f64 / returns.len() as f64
}

/// Exact two-sided binomial test of up days vs down days against a fair coin.
/// Zero days are ignored. With no up or down days there is no evidence, so p = 1.
pub(crate) fn sign_test_p(returns: &[f64]) -> f64 {
    let up = returns.iter().filter(|r| **r > 0.0).count() as u64;
    let down = returns.iter().filter(|r| **r < 0.0).count() as u64;
    let n = up + down;
    if n == 0 {
        return 1.0;
    }
    match Binomial::new(0.5, n) {
        Ok(fair_coin) => (2.0 * fair_coin.cdf(up.min(down))).min(1.0),
        Err(_) => 1.0,
    }
}

/// Rule-of-thumb Newey-West bandwidth: floor(4 * (n/100)^(2/9)).
pub(crate) fn newey_west_lag(n: usize) -> usize {
    (4.0 * (n as f64 / 100.0).powf(2.0 / 9.0)).floor() as usize
}

/// t-statistic of the mean with a Bartlett-kernel (Newey-West) long-run variance, so that
/// day-to-day autocorrelation does not make the mean look more certain than it is.
pub(crate) fn newey_west_t(returns: &[f64], lag: usize) -> f64 {
    let n = returns.len();
    if n < 2 {
        return 0.0;
    }
    let m = mean(returns);
    let centered: Vec<f64> = returns.iter().map(|r| r - m).collect();
    let autocovariance = |k: usize| -> f64 {
        (k..n).map(|t| centered[t] * centered[t - k]).sum::<f64>() / n as f64
    };
    let lag = lag.min(n - 1);
    let long_run_variance = autocovariance(0)
        + (1..=lag).map(|k| 2.0 * (1.0 - k as f64 / (lag + 1) as f64) * autocovariance(k)).sum::<f64>();
    if long_run_variance <= crate::moments::ZERO_SPREAD.powi(2) {
        return 0.0;
    }
    finite_or_zero(m / (long_run_variance / n as f64).sqrt())
}

fn normal_cdf(x: f64) -> f64 {
    0.5 * erfc(-x / std::f64::consts::SQRT_2)
}

fn normal_inverse_cdf(p: f64) -> f64 {
    std::f64::consts::SQRT_2 * erf_inv(2.0 * p - 1.0)
}

/// Expected best per-day Sharpe among `trials` independent tries that all have zero true skill
/// (Bailey & Lopez de Prado 2014). Assumes the estimator variance under the null is
/// V = 1/(T-1), i.e. Sharpe estimates are roughly N(0, 1/(T-1)) for T daily observations.
pub(crate) fn expected_max_sharpe(trials: u32, days: usize) -> f64 {
    if trials <= 1 || days < 2 {
        return 0.0;
    }
    let n = f64::from(trials);
    let null_std = (1.0 / (days - 1) as f64).sqrt();
    null_std
        * ((1.0 - EULER_MASCHERONI) * normal_inverse_cdf(1.0 - 1.0 / n)
            + EULER_MASCHERONI * normal_inverse_cdf(1.0 - 1.0 / (n * std::f64::consts::E)))
}

/// Deflated Sharpe Ratio as a probability in [0, 1]: the chance the true Sharpe beats what the
/// best of `trials` lucky tries would show. With one trial this is the Probabilistic Sharpe
/// Ratio (benchmark 0). Uses the per-day Sharpe, so skew and kurtosis corrections apply to
/// the same scale.
pub(crate) fn deflated_sharpe(returns: &[f64], trials: u32) -> f64 {
    let days = returns.len();
    if days < 2 {
        return 0.0;
    }
    let sr = per_period_sharpe(returns);
    let benchmark = expected_max_sharpe(trials, days);
    let radicand = (1.0 - skew(returns) * sr + (kurtosis(returns) - 1.0) / 4.0 * sr * sr).max(MIN_RADICAND);
    let z = (sr - benchmark) * ((days - 1) as f64).sqrt() / radicand.sqrt();
    finite_or_zero(normal_cdf(z)).clamp(0.0, 1.0)
}

/// Annualised Sharpe where recent days count more (exponential half-life in days).
/// It answers "does it still work lately?": a strategy that earned everything years ago
/// scores far lower here than on the plain Sharpe.
fn recent_weighted_sharpe(returns: &[f64], half_life_days: f64) -> f64 {
    let weights = recency_weights(returns.len(), half_life_days);
    annualise(weighted_per_period_sharpe(returns, &weights))
}

/// How much of the NET profit the five best days produced, in log-growth terms.
/// Above 1.0 means that without those five days the strategy lost money.
/// 0.0 when there is no net profit to attribute.
fn top5_days_share(returns: &[f64]) -> f64 {
    let mut growth: Vec<f64> = returns.iter().map(|r| (1.0 + r).ln()).collect();
    let net: f64 = growth.iter().sum();
    if !(net > 0.0) || !net.is_finite() {
        return 0.0;
    }
    growth.sort_by(|a, b| b.total_cmp(a));
    let best: f64 = growth.iter().take(5).filter(|g| **g > 0.0).sum();
    finite_or_zero(best / net).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::*;

    fn ctx(trials: u32, half_life: Option<f64>) -> StatsContext {
        StatsContext { trials, half_life_days: half_life }
    }

    fn run(returns: &[f64]) -> Metrics {
        compute(&result_from_returns(returns), initial(), &ctx(1, None))
    }

    fn assert_all_finite(m: &Metrics) {
        let fields = [
            m.total_return, m.cagr, m.sharpe, m.sortino, m.max_drawdown, m.calmar, m.win_rate, m.profit_factor,
            m.avg_trade_return, m.exposure, m.skew, m.kurtosis, m.hit_rate_days, m.sign_test_p, m.t_stat,
            m.deflated_sharpe, m.top5_days_share,
        ];
        assert!(fields.iter().all(|x| x.is_finite()), "{m:?}");
    }

    #[test]
    fn known_series_gives_hand_computed_ratios() {
        let m = run(&[0.01, 0.02, 0.03, 0.04, 0.05]);
        let expected_sharpe = 0.03 / (0.00025f64).sqrt() * 365f64.sqrt();
        assert!((m.sharpe - expected_sharpe).abs() < 1e-9);
        assert_eq!(m.days, 5);
        assert_eq!(m.hit_rate_days, 1.0);
        assert!((m.kurtosis - 1.7).abs() < 1e-12);
        assert_eq!(m.sortino, 0.0, "no losing days, no downside deviation");
    }

    #[test]
    fn sortino_uses_only_downside() {
        let m = run(&[0.02, -0.01, 0.03, -0.02]);
        let expected = 0.005 / (1.25e-4f64).sqrt() * 365f64.sqrt();
        assert!((m.sortino - expected).abs() < 1e-9);
    }

    #[test]
    fn constant_returns_have_zero_ratios_and_finite_everything() {
        let m = run(&vec![0.01; 60]);
        assert_eq!(m.sharpe, 0.0);
        assert_eq!(m.t_stat, 0.0);
        assert_eq!(m.sortino, 0.0);
        assert_eq!(m.skew, 0.0);
        assert_all_finite(&m);
    }

    #[test]
    fn alternating_returns_have_no_edge() {
        let alternating: Vec<f64> = (0..100).map(|i| if i % 2 == 0 { 0.01 } else { -0.01 }).collect();
        let m = run(&alternating);
        assert!(m.sharpe.abs() < 1e-9);
        assert_eq!(m.hit_rate_days, 0.5);
        assert!((m.sign_test_p - 1.0).abs() < 1e-12);
        assert!((m.kurtosis - 1.0).abs() < 1e-12);
    }

    #[test]
    fn empty_and_single_day_results_are_all_zero_and_finite() {
        let empty = compute(&result_from_returns(&[]), initial(), &ctx(3, Some(30.0)));
        assert_all_finite(&empty);
        assert_eq!((empty.days, empty.n_trades), (0, 0));
        assert_eq!(empty.recent_weighted_sharpe, Some(0.0));
        assert_eq!(empty.sign_test_p, 1.0);

        let one = run(&[0.02]);
        assert_all_finite(&one);
        assert_eq!((one.sharpe, one.t_stat, one.deflated_sharpe), (0.0, 0.0, 0.0));
    }

    #[test]
    fn equity_curve_drives_return_and_drawdown() {
        let mut result = result_from_returns(&[0.0; 4]);
        result.equity = equity_curve(&[10_000, 12_000, 9_000, 11_000]);
        let m = compute(&result, initial(), &ctx(1, None));
        assert!((m.total_return - 0.1).abs() < 1e-12);
        assert!((m.max_drawdown + 0.25).abs() < 1e-12);
        let expected_cagr = 1.1f64.powf(365.0 / 4.0) - 1.0;
        assert!((m.cagr - expected_cagr).abs() / expected_cagr < 1e-9);
        assert!((m.calmar - m.cagr / 0.25).abs() < 1e-9);
    }

    #[test]
    fn drawdown_counts_from_initial_equity_and_wipeout_is_minus_one_cagr() {
        let mut result = result_from_returns(&[0.0; 3]);
        result.equity = equity_curve(&[9_000, 5_000, 0]);
        let m = compute(&result, initial(), &ctx(1, None));
        assert!((m.max_drawdown + 1.0).abs() < 1e-12);
        assert_eq!(m.cagr, -1.0);
        assert!((m.calmar + 1.0).abs() < 1e-12);
    }

    #[test]
    fn trade_statistics() {
        let mut result = result_from_returns(&[0.01; 3]);
        result.trades = vec![trade(100, 1, 100), trade(100, 1, -50), trade(200, 2, 50)];
        result.bars = 10;
        result.bars_in_market = 4;
        let m = compute(&result, initial(), &ctx(1, None));
        assert_eq!(m.n_trades, 3);
        assert!((m.win_rate - 2.0 / 3.0).abs() < 1e-12);
        assert!((m.profit_factor - 3.0).abs() < 1e-12);
        // (1.0 - 0.5 + 0.125) / 3
        assert!((m.avg_trade_return - 0.625 / 3.0).abs() < 1e-12);
        assert!((m.exposure - 0.4).abs() < 1e-12);
    }

    #[test]
    fn profit_factor_is_capped_without_losses_and_zero_without_trades() {
        let mut result = result_from_returns(&[0.01; 3]);
        result.trades = vec![trade(100, 1, 10), trade(100, 1, 20)];
        assert_eq!(compute(&result, initial(), &ctx(1, None)).profit_factor, 99.0);
        result.trades = vec![trade(100, 1, 10_000), trade(100, 1, -1)];
        assert_eq!(compute(&result, initial(), &ctx(1, None)).profit_factor, 99.0);
        result.trades.clear();
        assert_eq!(compute(&result, initial(), &ctx(1, None)).profit_factor, 0.0);
    }

    #[test]
    fn sign_test_matches_exact_binomial() {
        let seven_of_ten: Vec<f64> = (0..10).map(|i| if i < 7 { 0.01 } else { -0.01 }).collect();
        assert!((sign_test_p(&seven_of_ten) - 0.34375).abs() < 1e-12);
        let ten_of_ten = vec![0.01; 10];
        assert!((sign_test_p(&ten_of_ten) - 2.0 / 1024.0).abs() < 1e-12);
        assert_eq!(sign_test_p(&[0.0, 0.0]), 1.0);
    }

    #[test]
    fn sign_test_ignores_zero_days() {
        let with_zeros = [0.01, 0.01, 0.01, 0.01, 0.01, 0.01, 0.01, -0.01, -0.01, -0.01, 0.0, 0.0, 0.0];
        assert!((sign_test_p(&with_zeros) - 0.34375).abs() < 1e-12);
    }

    #[test]
    fn newey_west_lag_follows_the_rule_of_thumb() {
        assert_eq!(newey_west_lag(100), 4);
        assert_eq!(newey_west_lag(365), 5);
        assert_eq!(newey_west_lag(0), 0);
    }

    #[test]
    fn newey_west_with_no_lags_is_the_plain_t_up_to_the_n_minus_1_factor() {
        let r = pseudo_random_returns(500, 7);
        let n = r.len() as f64;
        let plain_t = mean(&r) / (crate::moments::sample_std(&r) / n.sqrt());
        let nw0 = newey_west_t(&r, 0);
        assert!((nw0 / plain_t - (n / (n - 1.0)).sqrt()).abs() < 1e-12);
    }

    #[test]
    fn newey_west_penalises_positive_autocorrelation() {
        let smooth: Vec<f64> = (0..300).map(|i| 0.002 + 0.01 * (i as f64 / 6.0).sin()).collect();
        let naive = newey_west_t(&smooth, 0);
        let robust = newey_west_t(&smooth, newey_west_lag(smooth.len()));
        assert!(naive > 0.0 && robust < naive * 0.8, "naive {naive}, robust {robust}");
    }

    #[test]
    fn newey_west_on_iid_noise_stays_close_to_plain_t() {
        let r = pseudo_random_returns(2_000, 11);
        let naive = newey_west_t(&r, 0);
        let robust = newey_west_t(&r, newey_west_lag(r.len()));
        assert!((naive - robust).abs() < 0.5, "naive {naive}, robust {robust}");
    }

    #[test]
    fn deflated_sharpe_with_one_trial_is_the_probabilistic_sharpe_ratio() {
        let r = [0.01, 0.02, 0.03, 0.04, 0.05];
        // SR = 1.8974, T = 5, symmetric, kurtosis 1.7 -> z = 2.9722
        assert!((deflated_sharpe(&r, 1) - 0.99852).abs() < 2e-4);
        assert_eq!(deflated_sharpe(&r, 0), deflated_sharpe(&r, 1));
    }

    #[test]
    fn deflated_sharpe_falls_as_trials_grow_and_stays_a_probability() {
        let r: Vec<f64> = pseudo_random_returns(250, 3).iter().map(|x| x + 0.0008).collect();
        let dsr: Vec<f64> = [1, 2, 10, 100, 10_000].iter().map(|n| deflated_sharpe(&r, *n)).collect();
        assert!(dsr.windows(2).all(|w| w[0] > w[1]), "{dsr:?}");
        assert!(dsr.iter().all(|p| (0.0..=1.0).contains(p)));
    }

    #[test]
    fn expected_max_sharpe_matches_reference_values() {
        assert_eq!(expected_max_sharpe(1, 100), 0.0);
        // T = 2 makes V = 1, so the result is the bracket itself: about 2.53 for N = 100.
        assert!((expected_max_sharpe(100, 2) - 2.53).abs() < 0.05);
        assert!(expected_max_sharpe(10, 100) < expected_max_sharpe(100, 100));
    }

    #[test]
    fn metrics_carry_the_trial_count() {
        let m = compute(&result_from_returns(&[0.01, -0.02, 0.03]), initial(), &ctx(7, None));
        assert_eq!(m.trials, 7);
        assert_eq!(m.recent_weighted_sharpe, None);
    }

    #[test]
    fn recent_weighting_rewards_a_strategy_that_works_lately() {
        let mut r = pseudo_random_returns(300, 5);
        for (i, x) in r.iter_mut().enumerate() {
            *x += if i < 150 { -0.002 } else { 0.004 };
        }
        let result = result_from_returns(&r);
        let plain = compute(&result, initial(), &ctx(1, None)).sharpe;
        let recent = compute(&result, initial(), &ctx(1, Some(20.0))).recent_weighted_sharpe;
        assert!(recent.is_some_and(|s| s > plain + 1.0), "{recent:?} vs {plain}");
    }

    #[test]
    fn recent_weighting_with_a_huge_half_life_equals_plain_sharpe() {
        let r = pseudo_random_returns(200, 9);
        let m = compute(&result_from_returns(&r), initial(), &ctx(1, Some(1e12)));
        assert!((m.recent_weighted_sharpe.unwrap_or(f64::NAN) - m.sharpe).abs() < 1e-6);
    }

    #[test]
    fn top5_share_is_the_best_five_over_net_profit() {
        let g = |r: f64| (1.0f64 + r).ln();
        // Net loss: no profit to attribute.
        assert_eq!(top5_days_share(&[0.05, 0.04, 0.03, 0.02, 0.01, 0.01, -0.5]), 0.0);
        let r = [0.05, 0.04, 0.03, 0.02, 0.01, 0.01, -0.01];
        let net: f64 = r.iter().map(|x| g(*x)).sum();
        let best = g(0.05) + g(0.04) + g(0.03) + g(0.02) + g(0.01);
        assert!((top5_days_share(&r) - best / net).abs() < 1e-12);
        assert_eq!(top5_days_share(&[-0.01, 0.0]), 0.0);
        assert_eq!(top5_days_share(&[]), 0.0);
        assert_eq!(top5_days_share(&[-1.0, 0.5]), 0.0, "a wipe-out is not a profit");
    }

    #[test]
    fn top5_share_flags_profit_that_only_five_days_made() {
        // REGRESSION: the old version divided by gross gains, so 180 up and 180 down days
        // hid the fact that five big days made ALL the profit (it reported about 22%).
        let mut r: Vec<f64> = (0..360).map(|i| if i % 2 == 0 { 0.01 } else { -0.01 }).collect();
        r.extend([0.10; 5]);
        let share = top5_days_share(&r);
        assert!(share > 1.0, "without the best five days this loses money, got {share}");
    }
}
