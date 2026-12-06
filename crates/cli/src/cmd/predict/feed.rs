//! Loading the four series the mark model needs, and fitting it on them.

use falsify_core::{Candle, CandleKind, FundingPoint, Interval};
use falsify_data::{Store, ensure_funding};
use falsify_predict::mark::{self, MarkConfig, MarkForecast, MarkSeries};

use crate::error::{CliError, Res};
use crate::fetch;
use crate::range::DAY_MS;

pub struct Feed {
    pub last: Vec<Candle>,
    pub mark: Vec<Candle>,
    pub index: Vec<Candle>,
    pub funding: Vec<FundingPoint>,
}

impl Feed {
    /// Downloads whatever is missing for [from_ms, to_ms), then reads it from the cache.
    pub fn load(store: &mut Store, symbol: &str, interval: Interval, from_ms: i64, to_ms: i64) -> Res<Feed> {
        fetch::ensure_range(store, symbol, interval, from_ms, to_ms)?;
        fetch::ensure_kind_range(store, CandleKind::Mark, symbol, interval, from_ms, to_ms)?;
        fetch::ensure_kind_range(store, CandleKind::Index, symbol, interval, from_ms, to_ms)?;
        ensure_funding(store, symbol, from_ms, to_ms)?;

        let feed = Feed {
            last: store.candles(symbol, interval, from_ms, to_ms)?,
            mark: store.candles_kind(symbol, CandleKind::Mark, interval, from_ms, to_ms)?,
            index: store.candles_kind(symbol, CandleKind::Index, interval, from_ms, to_ms)?,
            funding: store.funding(symbol, from_ms, to_ms)?,
        };
        for (name, n) in [("last", feed.last.len()), ("mark", feed.mark.len()), ("index", feed.index.len())] {
            if n == 0 {
                return Err(CliError::new(format!("no {name} candles found for {symbol} {interval}"))
                    .hint("check the symbol (a Bybit USDT perpetual such as BTCUSDT) and that the dates are not in the future"));
            }
        }
        Ok(feed)
    }

    pub fn series(&self) -> MarkSeries<'_> {
        MarkSeries { last: &self.last, mark: &self.mark, index: &self.index, funding: &self.funding }
    }
}

pub fn mark_config(interval: Interval, horizon_bars: usize, tol_bps: f64, holdout_start_ms: Option<i64>) -> MarkConfig {
    MarkConfig { interval, horizon_bars, tol_bps, holdout_start_ms }
}

/// Fits the model on everything in `feed` and forecasts from its latest bar.
pub fn fit_forecast(feed: &Feed, cfg: &MarkConfig) -> Res<MarkForecast> {
    let series = feed.series();
    let fitted = mark::fit(&series, cfg)?;
    Ok(fitted.forecast(&series)?)
}

/// The last `days` days up to now (the newest closed candle is picked up by `ensure`).
pub fn recent_span(now_ms: i64, days: u32) -> (i64, i64) {
    (now_ms - i64::from(days) * DAY_MS, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_span_ends_now() {
        assert_eq!(recent_span(10 * DAY_MS, 3), (7 * DAY_MS, 10 * DAY_MS));
    }
}
