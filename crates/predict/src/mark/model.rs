//! The interface every mark model implements. A model is one file in `crates/predict/src/models/`
//! exporting `pub const INFO: ModelInfo`; `build.rs` registers it (start from
//! `crates/predict/templates/mark_model.rs`).
//!
//! The mark is built as index + basis, so a model forecasts the two parts separately:
//! `ln mark[t+h] = ln index[t] + index_move + basis_bps / 1e4`. In nowcast mode the evaluator
//! replaces `ln index[t] + index_move` with the real `ln index[t+h]` and scores the basis alone.

/// Everything known at the close of bar `now()`. The slices end at that bar: the future is not in them.
pub struct History<'a> {
    pub step_ms: i64,
    /// Bars ahead to forecast.
    pub horizon: usize,
    pub ts: &'a [i64],
    pub ln_mark: &'a [f64],
    pub ln_index: &'a [f64],
    pub ln_last: &'a [f64],
    /// Latest settled funding rate at each bar (fraction, 0.0001 = 1 bp), 0 before the first one.
    pub funding: &'a [f64],
    /// Parkinson variance of each mark candle, ln(high/low)^2 / (4 ln 2); NaN when high/low are missing.
    pub mark_park: &'a [f64],
    /// Only bars `< fit_end` may be used to fit (features and targets). Later bars are the sealed
    /// holdout: you may read them as inputs for a forecast, never learn from them.
    pub fit_end: usize,
}

impl History<'_> {
    pub fn now(&self) -> usize {
        self.ts.len().saturating_sub(1)
    }

    /// 1e4 * ln(mark / index) at bar `i`.
    pub fn basis_bps(&self, i: usize) -> f64 {
        1e4 * (self.ln_mark[i] - self.ln_index[i])
    }

    /// True when bars `from..=to` follow each other with no missing bar.
    pub fn contiguous(&self, from: usize, to: usize) -> bool {
        to < self.ts.len() && from <= to && self.ts[to] - self.ts[from] == (to - from) as i64 * self.step_ms
    }

    /// Last bar `s` whose `k`-bar-ahead outcome may be used for fitting (`s + k < fit_end`).
    pub fn last_fit_start(&self, k: usize) -> Option<usize> {
        self.fit_end.min(self.ts.len()).checked_sub(k + 1)
    }
}

/// A forecast of bar `now + horizon`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Forecast {
    /// ln(index[t+h] / index[t]). 0 = "the index stays put", the honest default.
    pub index_move: f64,
    /// Basis at t+h, 1e4 * ln(mark / index).
    pub basis_bps: f64,
}

pub trait MarkModel {
    /// Called once per bar, in time order. Return None while you cannot forecast yet (warm-up);
    /// that bar is then not scored, for you or for the naive baseline you are compared with.
    fn forecast(&mut self, history: &History) -> Option<Forecast>;
}

/// What a model file exports.
#[derive(Clone, Copy)]
pub struct ModelInfo {
    pub name: &'static str,
    pub about: &'static str,
    pub build: fn() -> Box<dyn MarkModel>,
}

impl std::fmt::Debug for ModelInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelInfo").field("name", &self.name).finish()
    }
}

/// OLS of `y` on `[1, x]`: (intercept, slope); None when x has no spread.
pub fn ols(pairs: impl Iterator<Item = (f64, f64)>) -> Option<(f64, f64)> {
    let (mut n, mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (x, y) in pairs.filter(|(x, y)| x.is_finite() && y.is_finite()) {
        n += 1.0;
        sx += x;
        sy += y;
        sxx += x * x;
        sxy += x * y;
    }
    let var = sxx - sx * sx / n;
    if n < 3.0 || var <= 1e-12 * n.max(1.0) {
        return None;
    }
    let slope = (sxy - sx * sy / n) / var;
    Some(((sy - slope * sx) / n, slope))
}
