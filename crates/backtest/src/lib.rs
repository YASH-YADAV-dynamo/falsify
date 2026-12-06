//! Candle backtest engine. PUBLIC API IS A CONTRACT: fill in bodies; do not change signatures.

use falsify_core::{
    BacktestConfig, BacktestResult, Candle, Decimal, Decision, Result, Strategy,
};

mod daily;
mod engine;
#[cfg(test)]
mod tests;

/// Runs `strategy` over `candles` (ascending, one symbol, one interval).
///
/// Rules the engine enforces so users cannot make the classic mistakes by accident:
/// - a decision made on candle i fills at the OPEN of candle i+1 (no look-ahead);
/// - fee and slippage are charged on every fill, entry and exit;
/// - stop-loss / take-profit are checked against each candle's high and low; if both could
///   have been hit inside one candle the stop is assumed to hit first (pessimistic);
/// - an open position is closed at the last candle's close with `ExitReason::EndOfData`.
pub fn run(
    strategy: &mut dyn Strategy,
    candles: &[Candle],
    cfg: &BacktestConfig,
) -> Result<BacktestResult> {
    engine::run(strategy, candles, cfg)
}

/// Benchmark: buy at the first tradable open and hold to the end, same costs, no strategy.
pub fn buy_and_hold(candles: &[Candle], cfg: &BacktestConfig) -> Result<BacktestResult> {
    let unlevered = BacktestConfig { leverage: Decimal::ONE, ..cfg.clone() };
    engine::run(&mut AlwaysLong, candles, &unlevered)
}

/// Goes long after the first candle and never leaves.
struct AlwaysLong;

impl Strategy for AlwaysLong {
    fn warmup(&self) -> usize {
        1
    }

    fn on_candle(&mut self, _history: &[Candle]) -> Decision {
        Decision::long()
    }
}

/// Splits off the last `holdout_frac` (0..1) of the candles as a sealed holdout.
/// Returns (in_sample, holdout).
pub fn split_holdout(candles: &[Candle], holdout_frac: f64) -> (&[Candle], &[Candle]) {
    let n = candles.len();
    let cut = n - ((n as f64) * holdout_frac.clamp(0.0, 0.9)).round() as usize;
    candles.split_at(cut)
}
