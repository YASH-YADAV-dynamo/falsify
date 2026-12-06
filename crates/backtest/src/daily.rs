//! Collapses the per-candle equity curve into one return per UTC day.

use falsify_core::{DailyReturn, EquityPoint};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

const DAY_MS: i64 = 86_400_000;

fn day_start(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(DAY_MS) * DAY_MS
}

/// Last equity of each UTC day versus the last equity of the day before
/// (the first day is compared with `initial_equity`).
pub(crate) fn daily_returns(equity: &[EquityPoint], initial_equity: Decimal) -> Vec<DailyReturn> {
    let mut closes: Vec<(i64, Decimal)> = Vec::new();
    for point in equity {
        let day = day_start(point.ts_ms);
        match closes.last_mut() {
            Some((last_day, last_equity)) if *last_day == day => *last_equity = point.equity,
            _ => closes.push((day, point.equity)),
        }
    }

    let mut previous = initial_equity;
    let mut returns = Vec::with_capacity(closes.len());
    for (day_ms, close) in closes {
        let ret = if previous > Decimal::ZERO {
            (close / previous - Decimal::ONE).to_f64().unwrap_or(0.0)
        } else {
            0.0
        };
        returns.push(DailyReturn { day_ms, ret });
        previous = close;
    }
    returns
}
