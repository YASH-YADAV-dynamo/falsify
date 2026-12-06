//! Volatility regimes from trailing realised volatility, ranked against past bars only.

use crate::mark::features::{Aligned, trailing_vol};
use crate::mark::stats::RollingSorted;

const HISTORY_BARS: usize = 1000;
const MIN_HISTORY: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regime {
    Calm,
    Normal,
    High,
}

impl Regime {
    pub const ALL: [Regime; 3] = [Regime::Calm, Regime::Normal, Regime::High];

    pub fn label(self) -> &'static str {
        match self {
            Regime::Calm => "calm",
            Regime::Normal => "normal",
            Regime::High => "high vol",
        }
    }
}

/// Regime of every bar: its trailing vol against the terciles of the previous `HISTORY_BARS` bars.
pub fn classify_bars(a: &Aligned) -> Vec<Option<Regime>> {
    let mut history = RollingSorted::new(HISTORY_BARS);
    (0..a.len())
        .map(|t| {
            let vol = trailing_vol(a, t)?;
            let regime = (history.len() >= MIN_HISTORY).then(|| {
                if vol <= history.quantile(1.0 / 3.0) {
                    Regime::Calm
                } else if vol > history.quantile(2.0 / 3.0) {
                    Regime::High
                } else {
                    Regime::Normal
                }
            });
            history.push(vol);
            regime
        })
        .collect()
}
