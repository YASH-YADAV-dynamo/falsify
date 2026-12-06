//! STRATEGY_NAME: one line saying what edge this tries to capture.
//!
//! Save as `crates/strategies/src/<name>.rs` (or run `falsify new <name>`).
//! It registers itself; nothing else to edit.

use falsify_core::{Candle, Decision, Params, Strategy, StrategyInfo};

pub const INFO: StrategyInfo = StrategyInfo {
    name: "STRATEGY_NAME",
    about: "One sentence a teammate would understand.",
    // Every parameter you add here counts as a trial. Fewer is better.
    defaults: &[("lookback", 20.0)],
    build,
};

fn build(p: &Params) -> Box<dyn Strategy> {
    Box::new(Mine { lookback: p.get_usize("lookback", 20) })
}

struct Mine {
    lookback: usize,
}

impl Strategy for Mine {
    /// Candles needed before the first decision is meaningful.
    fn warmup(&self) -> usize {
        self.lookback
    }

    /// Called once per closed candle. `history` ends with that candle: you cannot see the future.
    /// Return where you want to be. Orders fill at the NEXT candle's open, with fees and slippage.
    fn on_candle(&mut self, history: &[Candle]) -> Decision {
        let last = history[history.len() - 1].close_f64();
        let first = history[history.len() - self.lookback].close_f64();

        // Example rule: follow the last `lookback` candles' direction.
        if last > first {
            Decision::long() // add .stop_loss(dec!(0.02)).take_profit(dec!(0.04)) for exits (needs `use rust_decimal_macros::dec;`)
        } else {
            Decision::flat()
        }
    }
}
