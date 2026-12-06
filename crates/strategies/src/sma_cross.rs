//! Trend following: long when the fast average is above the slow one, short when below.

use falsify_core::{Candle, Decision, Params, Strategy, StrategyInfo};

pub const INFO: StrategyInfo = StrategyInfo {
    name: "sma_cross",
    about: "Long when the fast moving average is above the slow one, short when below.",
    defaults: &[("fast", 20.0), ("slow", 100.0)],
    build,
};

fn build(p: &Params) -> Box<dyn Strategy> {
    Box::new(SmaCross { fast: p.get_usize("fast", 20), slow: p.get_usize("slow", 100) })
}

struct SmaCross {
    fast: usize,
    slow: usize,
}

fn sma(history: &[Candle], n: usize) -> f64 {
    let tail = &history[history.len() - n..];
    tail.iter().map(|c| c.close_f64()).sum::<f64>() / n as f64
}

impl Strategy for SmaCross {
    fn warmup(&self) -> usize {
        self.slow.max(self.fast)
    }

    fn on_candle(&mut self, history: &[Candle]) -> Decision {
        if sma(history, self.fast) > sma(history, self.slow) {
            Decision::long()
        } else {
            Decision::short()
        }
    }
}
