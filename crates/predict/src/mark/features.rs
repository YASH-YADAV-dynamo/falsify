//! Aligning the input series and building features. Every feature at bar `t` uses bars `<= t` only.

use falsify_core::{Decimal, Error, FundingPoint, Interval, Result};
use rust_decimal::prelude::ToPrimitive;

use crate::mark::MarkSeries;
use crate::mark::model::History;

pub const N_FEATURES: usize = 9;
const LONG_LAG: usize = 12;
const VOL_WINDOW: usize = 48;

pub type Features = [f64; N_FEATURES];

/// last/mark/index candles joined on `ts_ms`, with the step-held funding rate.
pub struct Aligned {
    pub step_ms: i64,
    pub ts: Vec<i64>,
    pub mark: Vec<Decimal>,
    pub ln_last: Vec<f64>,
    pub ln_mark: Vec<f64>,
    pub ln_index: Vec<f64>,
    pub funding: Vec<f64>,
    /// Parkinson variance of the mark candle (NaN when its high/low are missing).
    pub mark_park: Vec<f64>,
}

impl Aligned {
    pub fn len(&self) -> usize {
        self.ts.len()
    }

    /// What a model may see at the close of bar `t`.
    pub fn history(&self, t: usize, horizon: usize, fit_end: usize) -> History<'_> {
        let end = (t + 1).min(self.len());
        History {
            step_ms: self.step_ms,
            horizon,
            ts: &self.ts[..end],
            ln_mark: &self.ln_mark[..end],
            ln_index: &self.ln_index[..end],
            ln_last: &self.ln_last[..end],
            funding: &self.funding[..end],
            mark_park: &self.mark_park[..end],
            fit_end: fit_end.min(end),
        }
    }
}

/// ln(high/low)^2 / (4 ln 2): the range-based variance of one bar.
fn parkinson(c: &falsify_core::Candle) -> f64 {
    match (ln_price(c.high), ln_price(c.low)) {
        (Some(h), Some(l)) if h >= l => (h - l).powi(2) / (4.0 * std::f64::consts::LN_2),
        _ => f64::NAN,
    }
}

fn ln_price(price: Decimal) -> Option<f64> {
    let value = price.to_f64()?;
    (value.is_finite() && value > 0.0).then(|| value.ln())
}

fn ensure_ascending(name: &str, candles: &[falsify_core::Candle]) -> Result<()> {
    match candles.windows(2).find(|w| w[1].ts_ms <= w[0].ts_ms) {
        Some(w) => Err(Error::Invalid(format!(
            "{name} candles are not strictly ascending by time (ts {} then {})",
            w[0].ts_ms, w[1].ts_ms
        ))),
        None => Ok(()),
    }
}

pub fn align(series: &MarkSeries, interval: Interval, min_rows: usize) -> Result<Aligned> {
    ensure_ascending("last", series.last)?;
    ensure_ascending("mark", series.mark)?;
    ensure_ascending("index", series.index)?;

    let mut out = Aligned {
        step_ms: interval.millis(),
        ts: Vec::new(),
        mark: Vec::new(),
        ln_last: Vec::new(),
        ln_mark: Vec::new(),
        ln_index: Vec::new(),
        funding: Vec::new(),
        mark_park: Vec::new(),
    };
    let (mut i, mut j, mut k) = (0, 0, 0);
    while i < series.last.len() && j < series.mark.len() && k < series.index.len() {
        let (a, b, c) = (series.last[i].ts_ms, series.mark[j].ts_ms, series.index[k].ts_ms);
        let latest = a.max(b).max(c);
        if a == latest && b == latest && c == latest {
            let prices = (
                ln_price(series.last[i].close),
                ln_price(series.mark[j].close),
                ln_price(series.index[k].close),
            );
            if let (Some(last), Some(mark), Some(index)) = prices {
                out.ts.push(latest);
                out.mark.push(series.mark[j].close);
                out.ln_last.push(last);
                out.ln_mark.push(mark);
                out.ln_index.push(index);
                out.mark_park.push(parkinson(&series.mark[j]));
            }
            i += 1;
            j += 1;
            k += 1;
        } else {
            i += usize::from(a < latest);
            j += usize::from(b < latest);
            k += usize::from(c < latest);
        }
    }
    if out.len() < min_rows {
        return Err(Error::Invalid(format!(
            "only {} bars have last, mark and index prices at the same timestamp (last {}, mark {}, index {}); need at least {min_rows}. Are the three series from the same symbol, interval and date range?",
            out.len(),
            series.last.len(),
            series.mark.len(),
            series.index.len()
        )));
    }
    out.funding = step_hold_funding(series.funding, &out.ts);
    Ok(out)
}

/// Latest funding rate known at or before each timestamp; 0 before the first point.
pub fn step_hold_funding(funding: &[FundingPoint], ts: &[i64]) -> Vec<f64> {
    let mut points: Vec<(i64, f64)> = funding
        .iter()
        .map(|p| (p.ts_ms, p.rate.to_f64().unwrap_or(0.0)))
        .collect();
    points.sort_by_key(|p| p.0);
    let mut next = 0;
    let mut current = 0.0;
    ts.iter()
        .map(|&t| {
            while next < points.len() && points[next].0 <= t {
                current = points[next].1;
                next += 1;
            }
            current
        })
        .collect()
}

/// True when bars `from..=to` follow each other with no gap.
fn contiguous(a: &Aligned, from: usize, to: usize) -> bool {
    a.ts[to] - a.ts[from] == (to - from) as i64 * a.step_ms
}

#[cfg(test)]
pub fn features_at(a: &Aligned, t: usize) -> Option<Features> {
    if t >= a.len() {
        return None;
    }
    features(&a.history(t, 1, 0), t)
}

/// The ridge features at bar `t <= h.now()`: basis, last-vs-mark gap, mark and index returns, funding.
pub fn features(h: &History, t: usize) -> Option<Features> {
    if t < LONG_LAG || !h.contiguous(t - LONG_LAG, t) {
        return None;
    }
    let (mark, index) = (h.ln_mark, h.ln_index);
    Some([
        mark[t] - index[t],
        h.ln_last[t] - mark[t],
        mark[t] - mark[t - 1],
        mark[t] - mark[t - 3],
        mark[t] - mark[t - LONG_LAG],
        index[t] - index[t - 1],
        index[t] - index[t - 3],
        index[t] - index[t - LONG_LAG],
        h.funding[t],
    ])
}

/// Root-mean-square 1-bar mark return over the last `VOL_WINDOW` bars, ending at `t`.
pub fn trailing_vol(a: &Aligned, t: usize) -> Option<f64> {
    if t < VOL_WINDOW || !contiguous(a, t - VOL_WINDOW, t) {
        return None;
    }
    let sum_sq: f64 = (t - VOL_WINDOW + 1..=t)
        .map(|k| (a.ln_mark[k] - a.ln_mark[k - 1]).powi(2))
        .sum();
    Some((sum_sq / VOL_WINDOW as f64).sqrt())
}
