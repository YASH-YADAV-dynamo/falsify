//! M1 (research brief 1.3): the index is a martingale, so it stays put; the basis
//! b = 1e4 * ln(mark/index) mean-reverts. Fit b[s+1] = c + phi * b[s] by OLS on the last 7 days,
//! refit every 60 bars, and forecast b[t+h] = mu + phi^h * (b[t] - mu), mu = c / (1 - phi).
//! Falls back to "basis stays put" when phi is not in (0, 1).

use crate::mark::{Forecast, History, MarkModel, ModelInfo, ols};

pub const INFO: ModelInfo = ModelInfo {
    name: "basis_ar1",
    about: "index stays put, basis mean-reverts (rolling 7-day AR(1))",
    build: || Box::new(BasisAr1 { fit: None, fitted_at: None }),
};

const WINDOW_MS: i64 = 7 * 86_400_000;
/// Floor for slow bars (1h: 7 days is only 168 bars).
const MIN_WINDOW_BARS: usize = 1000;
const REFIT_EVERY: usize = 60;
const MIN_PAIRS: usize = 200;

struct BasisAr1 {
    /// (mu, phi)
    fit: Option<(f64, f64)>,
    fitted_at: Option<usize>,
}

impl MarkModel for BasisAr1 {
    fn forecast(&mut self, h: &History) -> Option<Forecast> {
        let t = h.now();
        if self.fitted_at.is_none_or(|at| t >= at + REFIT_EVERY) {
            self.fit = fit(h);
            self.fitted_at = Some(t);
        }
        let now = h.basis_bps(t);
        let basis_bps = match self.fit {
            Some((mu, phi)) => mu + phi.powi(h.horizon as i32) * (now - mu),
            None => now,
        };
        Some(Forecast { index_move: 0.0, basis_bps })
    }
}

fn fit(h: &History) -> Option<(f64, f64)> {
    let last = h.last_fit_start(1)?;
    let window = ((WINDOW_MS / h.step_ms).max(0) as usize).max(MIN_WINDOW_BARS);
    let pairs: Vec<(f64, f64)> = ((last + 1).saturating_sub(window)..=last)
        .filter(|&s| h.contiguous(s, s + 1))
        .map(|s| (h.basis_bps(s), h.basis_bps(s + 1)))
        .collect();
    if pairs.len() < MIN_PAIRS {
        return None;
    }
    let (c, phi) = ols(pairs.into_iter())?;
    (phi > 0.0 && phi < 1.0).then(|| (c / (1.0 - phi), phi))
}
