//! Predictors for futures market makers, brokers and exchanges: mark price, liquidation price, gas.
//! Pure functions over slices: no network, no database. The CLI feeds them.
//! PUBLIC API IS A CONTRACT: fill in bodies; do not change signatures.

pub mod gas;
pub mod liq;
pub mod mark;
pub mod models;

/// One pass/fail check shown at the end of a report.
#[derive(Debug, Clone)]
pub struct Gate {
    pub name: String,
    pub pass: bool,
    pub detail: String,
}

/// Absolute prediction error, in basis points of the true value.
#[derive(Debug, Clone, Default)]
pub struct ErrorStats {
    pub n: usize,
    pub mean_abs_bps: f64,
    pub p50_bps: f64,
    pub p90_bps: f64,
    pub p99_bps: f64,
    /// Share of predictions within the tolerance (0..1).
    pub within_tol: f64,
}
