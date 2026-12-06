//! Forecast bands. Default: studentised conformal with adaptive alpha (ACI, Gibbs & Candes 2021),
//! scaled by an EWMA of Parkinson variance (research brief 1.4). The old rolling quantile of past
//! |errors| stays available as `BandMethod::Quantile`.

use crate::mark::stats::RollingSorted;

/// How the 90% / 99% half-widths are built from past errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandMethod {
    /// Empirical quantile of the last 2,000 known |errors|. Simple, slow to react to a vol change.
    Quantile,
    /// |error| / sigma_h quantile times the current sigma_h, with ACI keeping coverage on target.
    Conformal,
}

impl BandMethod {
    pub fn label(self) -> &'static str {
        match self {
            BandMethod::Quantile => "rolling quantile",
            BandMethod::Conformal => "EWMA-Parkinson conformal (ACI)",
        }
    }
}

/// How many of the most recent known scores the bands are computed from.
pub const BAND_WINDOW: usize = 2000;
pub const MIN_BAND_HISTORY: usize = 30;
/// EWMA half-life in bars. The brief suggests 60-240 for 1m bars; not tuned.
const EWMA_HALF_LIFE: f64 = 120.0;
/// ACI step size, the paper's choice.
const ACI_GAMMA: f64 = 0.005;
const LEVELS: [f64; 2] = [0.10, 0.01];

/// Causal EWMA of per-bar variance: entry `t` uses inputs up to and including `t`.
/// NaN inputs are skipped (the previous value is carried).
pub fn ewma(inputs: &[f64]) -> Vec<f64> {
    let lambda = 0.5f64.powf(1.0 / EWMA_HALF_LIFE);
    let mut state: Option<f64> = None;
    inputs
        .iter()
        .map(|&x| {
            if x.is_finite() {
                state = Some(state.map_or(x, |s| lambda * s + (1.0 - lambda) * x));
            }
            state.unwrap_or(f64::NAN)
        })
        .collect()
}

/// Running band state for one walk. Feed outcomes with `learn` as they become known, then ask `bands`.
pub struct Bands {
    method: BandMethod,
    scores: RollingSorted,
    alpha: [f64; 2],
}

impl Bands {
    pub fn new(method: BandMethod) -> Self {
        Self { method, scores: RollingSorted::new(BAND_WINDOW), alpha: LEVELS }
    }

    /// An outcome arrived: `error_bps` of a forecast made with `scale_bps` and half-widths `had`.
    pub fn learn(&mut self, error_bps: f64, scale_bps: f64, had: [f64; 2]) {
        if !error_bps.is_finite() {
            return;
        }
        match self.method {
            BandMethod::Quantile => self.scores.push(error_bps),
            BandMethod::Conformal => {
                if !(scale_bps.is_finite() && scale_bps > 0.0) {
                    return;
                }
                self.scores.push(error_bps / scale_bps);
                for ((alpha, target), width) in self.alpha.iter_mut().zip(LEVELS).zip(had) {
                    if width.is_finite() {
                        let missed = f64::from(u8::from(error_bps > width));
                        *alpha = (*alpha + ACI_GAMMA * (target - missed)).clamp(0.001, 0.5);
                    }
                }
            }
        }
    }

    /// [90%, 99%] half-widths in bps for a forecast with this scale; NaN until enough history.
    pub fn bands(&self, scale_bps: f64) -> [f64; 2] {
        if self.scores.len() < MIN_BAND_HISTORY {
            return [f64::NAN; 2];
        }
        match self.method {
            BandMethod::Quantile => LEVELS.map(|a| self.scores.quantile(1.0 - a)),
            BandMethod::Conformal => [0, 1].map(|i| self.scores.quantile(1.0 - self.alpha[i]) * scale_bps),
        }
    }
}
