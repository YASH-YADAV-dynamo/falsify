//! Local candle cache (SQLite), the Bybit candle source, and the run journal.
//! PUBLIC API IS A CONTRACT: other crates call these signatures. Fill in bodies; do not change them.

mod bybit;
mod ensure;
mod extra;
mod funding;
mod gas;
mod store;

use falsify_core::{Candle, CandleKind, Error, Interval, Result};

pub use bybit::Bybit;
pub use ensure::ensure;
pub use extra::{ensure_funding, ensure_gas, ensure_kind, EvmRpc};
pub use store::Store;

/// Anything that can return candles. Bybit is the primary source.
pub trait CandleSource {
    fn name(&self) -> &str;
    /// Most candles one `fetch_page` call can return.
    fn page_limit(&self) -> usize;
    /// Closed candles with open time in [start_ms, end_ms), ascending, at most `page_limit()`.
    fn fetch_page(&self, symbol: &str, interval: Interval, start_ms: i64, end_ms: i64) -> Result<Vec<Candle>>;

    /// Like `fetch_page`, for any candle kind. Only `Last` is supported unless a source overrides this.
    /// Mark, index and premium candles carry no volume (stored as zero).
    fn fetch_kind_page(
        &self,
        kind: CandleKind,
        symbol: &str,
        interval: Interval,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Candle>> {
        match kind {
            CandleKind::Last => self.fetch_page(symbol, interval, start_ms, end_ms),
            other => Err(Error::Invalid(format!("{} candles are unsupported by this source ({})", other.label(), self.name()))),
        }
    }
}

/// One row of the run journal. Every backtest is recorded so the number of attempts is known.
#[derive(Debug, Clone)]
pub struct RunRecord {
    pub ts_ms: i64,
    pub strategy: String,
    pub params_json: String,
    pub symbol: String,
    pub interval: Interval,
    pub from_ms: i64,
    pub to_ms: i64,
    pub sharpe: f64,
    /// True if this run looked at the sealed holdout.
    pub used_holdout: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EnsureReport {
    /// Candles downloaded in this call.
    pub fetched: usize,
    /// Candles already in the cache for the range.
    pub cached: usize,
}
