//! M2 (research brief 1.3): ridge regression on 9 candle features (basis, last-vs-mark gap, mark
//! and index returns over 1/3/12 bars, funding). Two fits: the index move and the basis change.
//! Expanding window, refit once a day, penalty chosen once on the earliest 60% / 40% split.

use crate::mark::features::{Features, features};
use crate::mark::ridge::{Example, Ridge, choose_lambda};
use crate::mark::{Forecast, History, MarkModel, ModelInfo};

pub const INFO: ModelInfo = ModelInfo {
    name: "ridge",
    about: "ridge on 9 candle features, index move and basis change fitted separately",
    build: || Box::new(RidgeModel::default()),
};

const MIN_TRAIN_ROWS: usize = 250;
const DAY_MS: i64 = 86_400_000;

#[derive(Default)]
struct RidgeModel {
    index: Vec<Example>,
    basis: Vec<Example>,
    next_bar: usize,
    lambda: Option<(f64, f64)>,
    fitted: Option<(Ridge, Ridge)>,
    fitted_at: usize,
    fitted_rows: usize,
}

impl RidgeModel {
    /// Adds every bar whose target is now usable for fitting.
    fn collect(&mut self, h: &History) {
        let k = h.horizon;
        let Some(cap) = h.last_fit_start(k) else { return };
        while self.next_bar <= cap {
            let s = self.next_bar;
            self.next_bar += 1;
            let Some(x) = features(h, s).filter(|_| h.contiguous(s, s + k)) else { continue };
            self.index.push(Example { bar: s, x, y: h.ln_index[s + k] - h.ln_index[s] });
            let basis_change = (h.ln_mark[s + k] - h.ln_index[s + k]) - (h.ln_mark[s] - h.ln_index[s]);
            self.basis.push(Example { bar: s, x, y: basis_change });
        }
    }

    fn refit(&mut self, k: usize) -> Option<()> {
        let (li, lb) = *self.lambda.get_or_insert_with(|| (choose_lambda(&self.index, k), choose_lambda(&self.basis, k)));
        self.fitted = Some((Ridge::fit(&self.index, li)?, Ridge::fit(&self.basis, lb)?));
        Some(())
    }

    fn predict(&self, x: &Features) -> Option<(f64, f64)> {
        self.fitted.as_ref().map(|(i, b)| (i.predict(x), b.predict(x)))
    }
}

impl MarkModel for RidgeModel {
    fn forecast(&mut self, h: &History) -> Option<Forecast> {
        self.collect(h);
        if self.index.len() < MIN_TRAIN_ROWS {
            return None;
        }
        let t = h.now();
        let every = (DAY_MS / h.step_ms).max(1) as usize;
        let stale = self.fitted.is_none() || (t >= self.fitted_at + every && self.index.len() != self.fitted_rows);
        if stale {
            self.refit(h.horizon)?;
            self.fitted_at = t;
            self.fitted_rows = self.index.len();
        }
        let (index_move, basis_change) = self.predict(&features(h, t)?)?;
        Some(Forecast { index_move, basis_bps: h.basis_bps(t) + 1e4 * basis_change })
    }
}
