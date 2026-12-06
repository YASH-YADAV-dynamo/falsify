//! MODEL_NAME: one line saying why the mark should move the way you predict.
//!
//! Save as `crates/predict/src/models/<name>.rs`. It registers itself; nothing else to edit.
//! Test it:   falsify predict mark BTCUSDT --model <name>
//! Compare:   falsify predict mark BTCUSDT --model all   (and with --nowcast)

use crate::mark::{Forecast, History, MarkModel, ModelInfo};

pub const INFO: ModelInfo = ModelInfo {
    name: "MODEL_NAME",
    about: "One sentence a teammate would understand.",
    build: || Box::new(Mine { fitted_at: None, mean_basis: 0.0 }),
};

/// How often to refit, in bars. Refitting every bar is allowed but slow.
const REFIT_EVERY: usize = 60;
/// How many past bars to learn from.
const WINDOW: usize = 1440;

struct Mine {
    fitted_at: Option<usize>,
    mean_basis: f64,
}

impl MarkModel for Mine {
    /// Called once per bar, in time order. `h` holds bars up to now only: you cannot see the future.
    /// Learn only from bars `< h.fit_end` (the rest is the sealed holdout).
    fn forecast(&mut self, h: &History) -> Option<Forecast> {
        let t = h.now();
        if self.fitted_at.is_none_or(|at| t >= at + REFIT_EVERY) {
            // Example "fit": the average basis over the last WINDOW bars we may learn from.
            let end = h.fit_end;
            let start = end.saturating_sub(WINDOW);
            if end <= start {
                return None; // nothing to learn from yet: skip this bar
            }
            self.mean_basis = (start..end).map(|i| h.basis_bps(i)).sum::<f64>() / (end - start) as f64;
            self.fitted_at = Some(t);
        }

        // Example rule: the index stays put (honest default) and the basis moves halfway to its mean.
        let now = h.basis_bps(t);
        Some(Forecast { index_move: 0.0, basis_bps: now + 0.5 * (self.mean_basis - now) })
    }
}
