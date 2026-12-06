//! M1 + funding (research brief 1.3, optional add-on): the index stays put; the basis change over
//! the horizon is regressed directly on the basis now and on the known change of Bybit's funding
//! term P1 = rate * hours_to_funding / 8 (in bps), which decays to 0 at each settlement.
//! Assumes 8-hour funding (00/08/16 UTC); symbols on 1h or 4h funding break that assumption.

use crate::mark::ridge::solve;
use crate::mark::{Forecast, History, MarkModel, ModelInfo};

pub const INFO: ModelInfo = ModelInfo {
    name: "basis_funding",
    about: "basis_ar1 fitted directly at the horizon, plus the decaying funding term of the mark formula",
    build: || Box::new(BasisFunding { coef: None, fitted_at: None }),
};

const WINDOW_MS: i64 = 7 * 86_400_000;
const FUNDING_PERIOD_MS: i64 = 8 * 3_600_000;
/// Floor for slow bars (1h: 7 days is only 168 bars).
const MIN_WINDOW_BARS: usize = 1000;
const REFIT_EVERY: usize = 60;
const MIN_ROWS: usize = 200;

struct BasisFunding {
    /// [intercept, basis now, funding-term change]
    coef: Option<[f64; 3]>,
    fitted_at: Option<usize>,
}

/// Bybit's funding term in bps at time `ts_ms`, holding the latest settled rate.
fn funding_term_bps(rate: f64, ts_ms: i64) -> f64 {
    let to_settlement = FUNDING_PERIOD_MS - ts_ms.rem_euclid(FUNDING_PERIOD_MS);
    rate * 1e4 * to_settlement as f64 / FUNDING_PERIOD_MS as f64
}

fn regressors(h: &History, s: usize) -> [f64; 3] {
    let later = h.ts[s] + h.horizon as i64 * h.step_ms;
    let change = funding_term_bps(h.funding[s], later) - funding_term_bps(h.funding[s], h.ts[s]);
    [1.0, h.basis_bps(s), change]
}

impl MarkModel for BasisFunding {
    fn forecast(&mut self, h: &History) -> Option<Forecast> {
        let t = h.now();
        if self.fitted_at.is_none_or(|at| t >= at + REFIT_EVERY) {
            self.coef = fit(h);
            self.fitted_at = Some(t);
        }
        let now = h.basis_bps(t);
        let change = self.coef.map_or(0.0, |c| regressors(h, t).iter().zip(c).map(|(x, b)| x * b).sum());
        Some(Forecast { index_move: 0.0, basis_bps: now + change })
    }
}

fn fit(h: &History) -> Option<[f64; 3]> {
    let k = h.horizon;
    let last = h.last_fit_start(k)?;
    let window = ((WINDOW_MS / h.step_ms).max(0) as usize).max(MIN_WINDOW_BARS);
    let mut gram = vec![vec![0.0; 3]; 3];
    let mut rhs = vec![0.0; 3];
    let mut n = 0;
    for s in (last + 1).saturating_sub(window)..=last {
        if !h.contiguous(s, s + k) {
            continue;
        }
        let x = regressors(h, s);
        let y = h.basis_bps(s + k) - h.basis_bps(s);
        for a in 0..3 {
            for b in 0..3 {
                gram[a][b] += x[a] * x[b];
            }
            rhs[a] += x[a] * y;
        }
        n += 1;
    }
    if n < MIN_ROWS {
        return None;
    }
    // A tiny ridge keeps the system solvable when funding is constant over the window.
    for (d, row) in gram.iter_mut().enumerate() {
        row[d] += 1e-9 * n as f64;
    }
    let sol = solve(gram, rhs)?;
    Some([sol[0], sol[1], sol[2]])
}
