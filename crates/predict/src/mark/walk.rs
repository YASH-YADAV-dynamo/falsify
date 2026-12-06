//! Causal walk-forward for any `MarkModel`: at each bar the model sees the past only (and never
//! learns from the sealed holdout), the forecast is scored `horizon` bars later, and the bands are
//! built from outcomes already known at that bar.

use falsify_core::{Decimal, Error, Result};
use rust_decimal::prelude::FromPrimitive;

use crate::mark::WalkRow;
use crate::mark::bands::{BandMethod, Bands, ewma};
use crate::mark::features::Aligned;
use crate::mark::model::MarkModel;
use crate::mark::stats::bps_error;

const DAY_MS: i64 = 86_400_000;
/// Bars before the first scored forecast: room for the models to fit. Same for every model, so
/// their scores cover the same bars.
const MIN_WARMUP_BARS: usize = 270;

/// What the model is told about the future.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Nothing: forecast the mark from bars up to t.
    Forecast,
    /// The index at t+h is known (your own faster index feed); forecast only the basis.
    Nowcast,
}

pub struct Walk {
    pub rows: Vec<WalkRow>,
    /// Model |error| in bps, one per row.
    pub errors_bps: Vec<f64>,
    /// Bar index of each row.
    pub bars: Vec<usize>,
    /// Per row: [model basis forecast, basis now, basis realised] at t+h, bps.
    pub basis: Vec<[f64; 3]>,
    /// [90%, 99%] half-widths for a forecast made after the last bar.
    pub final_bands: [f64; 2],
}

pub fn refit_every(step_ms: i64) -> usize {
    ((DAY_MS / step_ms).max(1)) as usize
}

pub fn warmup_bars(step_ms: i64) -> usize {
    refit_every(step_ms).max(MIN_WARMUP_BARS)
}

pub fn price_from_log_return(mark_now: Decimal, log_return: f64) -> Result<Decimal> {
    Decimal::from_f64(log_return.exp())
        .and_then(|factor| mark_now.checked_mul(factor))
        .map(|price| price.round_dp(8))
        .ok_or_else(|| Error::Invalid(format!("model produced an unusable log return ({log_return})")))
}

/// Per-bar variance input of the band scale, bps^2: the mark candle's Parkinson variance
/// (forecast) or the squared 1-bar basis change (nowcast, where only the basis is uncertain).
fn variance_inputs(a: &Aligned, mode: Mode) -> Vec<f64> {
    (0..a.len())
        .map(|t| {
            let prev_ok = t > 0 && a.ts[t] - a.ts[t - 1] == a.step_ms;
            match mode {
                Mode::Forecast if a.mark_park[t].is_finite() && a.mark_park[t] > 0.0 => a.mark_park[t] * 1e8,
                Mode::Forecast if prev_ok => (1e4 * (a.ln_mark[t] - a.ln_mark[t - 1])).powi(2),
                Mode::Nowcast if prev_ok => {
                    let basis = |i: usize| 1e4 * (a.ln_mark[i] - a.ln_index[i]);
                    (basis(t) - basis(t - 1)).powi(2)
                }
                _ => f64::NAN,
            }
        })
        .collect()
}

pub struct WalkSpec {
    pub horizon: usize,
    pub holdout_start_ms: Option<i64>,
    pub mode: Mode,
    pub bands: BandMethod,
}

pub fn walk(a: &Aligned, model: &mut dyn MarkModel, spec: &WalkSpec) -> Result<Walk> {
    let horizon = spec.horizon;
    let horizon_ms = horizon as i64 * a.step_ms;
    let holdout_idx = spec.holdout_start_ms.map(|start| a.ts.partition_point(|&t| t < start));
    let variance = ewma(&variance_inputs(a, spec.mode));
    let scale_at = |t: usize| (horizon as f64 * variance[t]).sqrt();

    let mut out = Walk { rows: Vec::new(), errors_bps: Vec::new(), bars: Vec::new(), basis: Vec::new(), final_bands: [f64::NAN; 2] };
    let mut bands = Bands::new(spec.bands);
    let mut next_known = 0;
    let mut learn_until = |out: &Walk, bands: &mut Bands, now_ms: i64| {
        while next_known < out.rows.len() && out.rows[next_known].ts_ms + horizon_ms <= now_ms {
            let row = &out.rows[next_known];
            bands.learn(out.errors_bps[next_known], scale_at(out.bars[next_known]), [row.band_p90_bps, row.band_p99_bps]);
            next_known += 1;
        }
    };

    for t in warmup_bars(a.step_ms)..a.len() {
        let fit_end = holdout_idx.map_or(t + 1, |h| h.min(t + 1));
        let forecast = model.forecast(&a.history(t, horizon, fit_end));
        let ahead = t + horizon;
        if ahead >= a.len() || a.ts[ahead] - a.ts[t] != horizon_ms {
            continue;
        }
        let Some(fc) = forecast.filter(|f| f.index_move.is_finite() && f.basis_bps.is_finite()) else { continue };

        learn_until(&out, &mut bands, a.ts[t]);
        let [p90, p99] = bands.bands(scale_at(t));
        let ln_index_ahead = match spec.mode {
            Mode::Forecast => a.ln_index[t] + fc.index_move,
            Mode::Nowcast => a.ln_index[ahead],
        };
        let predicted = price_from_log_return(a.mark[t], ln_index_ahead + fc.basis_bps / 1e4 - a.ln_mark[t])?;
        let actual = a.mark[ahead];
        let basis = |i: usize| 1e4 * (a.ln_mark[i] - a.ln_index[i]);
        out.errors_bps.push(bps_error(predicted, actual));
        out.bars.push(t);
        out.basis.push([fc.basis_bps, basis(t), basis(ahead)]);
        out.rows.push(WalkRow { ts_ms: a.ts[t], mark_now: a.mark[t], predicted, actual, band_p90_bps: p90, band_p99_bps: p99 });
    }

    if out.rows.is_empty() {
        return Err(Error::Invalid(format!(
            "not enough usable history: the first forecast comes after {} bars of warm-up (horizon {horizon} bars, {} aligned bars)",
            warmup_bars(a.step_ms),
            a.len()
        )));
    }
    if let Some(&last) = a.ts.last() {
        learn_until(&out, &mut bands, last);
        out.final_bands = bands.bands(scale_at(a.len() - 1));
    }
    Ok(out)
}
