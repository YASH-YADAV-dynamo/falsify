//! Builders shared by the unit tests.

use falsify_core::{BacktestResult, DailyReturn, Decimal, EquityPoint, ExitReason, Side, Trade};

pub(crate) fn initial() -> Decimal {
    Decimal::from(10_000)
}

pub(crate) fn equity_curve(values: &[i64]) -> Vec<EquityPoint> {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| EquityPoint { ts_ms: i as i64 * 86_400_000, equity: Decimal::from(*v) })
        .collect()
}

/// A result whose daily returns are `returns` and whose equity curve is left flat.
pub(crate) fn result_from_returns(returns: &[f64]) -> BacktestResult {
    BacktestResult {
        trades: Vec::new(),
        equity: Vec::new(),
        daily_returns: returns
            .iter()
            .enumerate()
            .map(|(i, r)| DailyReturn { day_ms: i as i64 * 86_400_000, ret: *r })
            .collect(),
        fees_paid: Decimal::ZERO,
        bars: returns.len(),
        bars_in_market: returns.len() / 2,
    }
}

/// A long trade entered at `entry_price` for `qty` units that made `pnl`.
pub(crate) fn trade(entry_price: i64, qty: i64, pnl: i64) -> Trade {
    Trade {
        side: Side::Long,
        entry_ts_ms: 0,
        exit_ts_ms: 1,
        entry_price: Decimal::from(entry_price),
        exit_price: Decimal::from(entry_price),
        qty: Decimal::from(qty),
        pnl: Decimal::from(pnl),
        fees: Decimal::ZERO,
        exit_reason: ExitReason::Signal,
    }
}

/// Deterministic noise in roughly [-0.01, 0.01], mean about 0 (LCG, no rand dependency).
pub(crate) fn pseudo_random_returns(n: usize, seed: u64) -> Vec<f64> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (0..n)
        .map(|_| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 0.02
        })
        .collect()
}
