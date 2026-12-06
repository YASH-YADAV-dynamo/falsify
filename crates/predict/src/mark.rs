//! Mark price forecast: can you predict the venue's mark price `horizon_bars` ahead within N bps?
//!
//! The mark price is the index plus a smoothed basis, so the part of the move that can be
//! predicted from the past is mostly basis mean reversion, funding and short momentum; index moves
//! are a martingale. The report therefore always shows the naive "mark stays put" baseline next to
//! the model, by volatility regime, with a Diebold-Mariano test of the difference.
//!
//! Alignment: last/mark/index are inner-joined on `ts_ms`; funding is step-held (latest rate at or
//! before the bar, 0 before the first point). Bars after a gap have no lagged features and do not
//! produce rows. Bands in `WalkRow` are NaN until 30 past errors are known.

use falsify_core::{Candle, Decimal, Error, FundingPoint, Interval, Result};

use crate::{ErrorStats, Gate};

mod bands;
mod eval;
pub(crate) mod features;
pub mod model;
mod regime;
pub(crate) mod ridge;
pub(crate) mod stats;
#[cfg(test)]
mod tests;
mod walk;

pub use bands::BandMethod;
pub use eval::{BandCheck, BasisSkill, MarkEval, NOWCAST_ASSUMPTION, NowcastReport, evaluate_with, evaluate_with_bands, nowcast, walk_forward_with};
pub use model::{Forecast, History, MarkModel, ModelInfo, ols};
pub use walk::Mode;

use features::{Aligned, align};
use regime::{Regime, classify_bars};
use stats::{bps_error, diebold_mariano_p, error_stats, summarize_days};
use walk::{Walk, WalkSpec};

const MIN_ALIGNED_ROWS: usize = 500;
const DM_ALPHA: f64 = 0.01;
const SHARE_OVERALL: f64 = 0.95;
const SHARE_HOLDOUT: f64 = 0.90;
const SHARE_DAYS: f64 = 0.80;
const MIN_FORECAST_ROWS: usize = 13;
/// Candle series to join by `ts_ms` (inner join; rows missing in any series are dropped).
pub struct MarkSeries<'a> {
    pub last: &'a [Candle],
    pub mark: &'a [Candle],
    pub index: &'a [Candle],
    pub funding: &'a [FundingPoint],
}

pub struct MarkConfig {
    pub interval: Interval,
    pub horizon_bars: usize,
    /// Target accuracy, e.g. 5.0 = within 5 bps.
    pub tol_bps: f64,
    /// Rows at or after this open time are the sealed holdout; None = no holdout.
    pub holdout_start_ms: Option<i64>,
}

pub struct MarkReport {
    pub model: String,
    pub horizon_bars: usize,
    pub tol_bps: f64,
    /// Naive baseline: the last known mark price.
    pub baseline: ErrorStats,
    pub model_stats: ErrorStats,
    /// (days where >= 95% of predictions were within tolerance, days evaluated)
    pub days_meeting_target: (usize, usize),
    pub worst_day_p99_bps: f64,
    /// By volatility regime: ("calm" | "normal" | "high vol", stats).
    pub by_regime: Vec<(String, ErrorStats)>,
    /// Diebold-Mariano p-value, model vs naive (Newey-West variance). Small = model really better.
    pub dm_p_value: f64,
    /// Only filled when `holdout_start_ms` is set.
    pub holdout: Option<ErrorStats>,
    pub gates: Vec<Gate>,
}

fn default_model() -> Result<ModelInfo> {
    crate::models::default_model().ok_or_else(|| Error::Invalid("no mark model is registered".into()))
}

/// Walk-forward evaluation: fit on the past only, predict `horizon_bars` ahead, score in bps.
/// Uses the default model (`models::DEFAULT`); `evaluate_with` picks another one.
/// Stats cover rows before the holdout; the holdout is scored separately in `holdout`.
pub fn evaluate(series: &MarkSeries, cfg: &MarkConfig) -> Result<MarkReport> {
    Ok(evaluate_with(&default_model()?, series, cfg)?.report)
}

fn check_config(cfg: &MarkConfig) -> Result<()> {
    if cfg.horizon_bars == 0 {
        return Err(Error::Invalid("horizon_bars must be at least 1".into()));
    }
    if !(cfg.tol_bps.is_finite() && cfg.tol_bps > 0.0) {
        return Err(Error::Invalid("tol_bps must be a positive number".into()));
    }
    Ok(())
}

fn prepare(series: &MarkSeries, cfg: &MarkConfig) -> Result<Aligned> {
    check_config(cfg)?;
    align(series, cfg.interval, MIN_ALIGNED_ROWS)
}

fn run_walk(aligned: &Aligned, info: &ModelInfo, cfg: &MarkConfig, mode: Mode, bands: BandMethod) -> Result<Walk> {
    let spec = WalkSpec { horizon: cfg.horizon_bars, holdout_start_ms: cfg.holdout_start_ms, mode, bands };
    walk::walk(aligned, (info.build)().as_mut(), &spec)
}

/// Rows before the holdout (all rows without one): the part a user may look at while tuning.
fn in_sample_len(walk: &Walk, cfg: &MarkConfig) -> usize {
    cfg.holdout_start_ms.map_or(walk.rows.len(), |start| walk.rows.partition_point(|r| r.ts_ms < start))
}

fn build_report(aligned: &Aligned, walk: &Walk, cfg: &MarkConfig, model: String) -> MarkReport {
    let tol = cfg.tol_bps;
    let all_ts: Vec<i64> = walk.rows.iter().map(|r| r.ts_ms).collect();
    let cut = in_sample_len(walk, cfg);
    let ts = &all_ts[..cut];
    let model_errors = &walk.errors_bps[..cut];
    let baseline_errors: Vec<f64> = walk.rows[..cut].iter().map(|r| bps_error(r.mark_now, r.actual)).collect();
    let gain: Vec<f64> = baseline_errors.iter().zip(model_errors).map(|(b, m)| b - m).collect();

    let baseline = error_stats(&baseline_errors, tol);
    let model_stats = error_stats(model_errors, tol);
    let days = summarize_days(ts, model_errors, tol);
    let dm_p_value = diebold_mariano_p(&gain, cfg.horizon_bars);

    let by_regime = regime_stats(aligned, ts, model_errors, tol);

    let holdout = cfg.holdout_start_ms.and(
        (cut < all_ts.len()).then(|| error_stats(&walk.errors_bps[cut..], tol)),
    );

    let gates = build_gates(&GateInputs {
        baseline: &baseline,
        model: &model_stats,
        high_vol: by_regime.iter().find(|(name, _)| name == Regime::High.label()).map(|(_, s)| s),
        holdout: holdout.as_ref(),
        days: (days.days_meeting_target, days.days_evaluated),
        dm_p_value,
        tol_bps: tol,
    });

    MarkReport {
        model,
        horizon_bars: cfg.horizon_bars,
        tol_bps: tol,
        baseline,
        model_stats,
        days_meeting_target: (days.days_meeting_target, days.days_evaluated),
        worst_day_p99_bps: days.worst_day_p99_bps,
        by_regime,
        dm_p_value,
        holdout,
        gates,
    }
}

/// Error stats per volatility regime of the bar each forecast was made at (ex-ante regimes).
fn regime_stats(aligned: &Aligned, ts: &[i64], errors: &[f64], tol: f64) -> Vec<(String, ErrorStats)> {
    let regimes = classify_bars(aligned);
    let row_regimes: Vec<Option<Regime>> =
        ts.iter().map(|t| aligned.ts.binary_search(t).ok().and_then(|bar| regimes[bar])).collect();
    Regime::ALL
        .into_iter()
        .map(|regime| {
            let errors: Vec<f64> =
                errors.iter().zip(&row_regimes).filter(|(_, r)| **r == Some(regime)).map(|(e, _)| *e).collect();
            (regime.label().to_string(), error_stats(&errors, tol))
        })
        .filter(|(_, stats)| stats.n > 0)
        .collect()
}

struct GateInputs<'a> {
    baseline: &'a ErrorStats,
    model: &'a ErrorStats,
    high_vol: Option<&'a ErrorStats>,
    holdout: Option<&'a ErrorStats>,
    days: (usize, usize),
    dm_p_value: f64,
    tol_bps: f64,
}

fn gate(name: &str, pass: bool, detail: String) -> Gate {
    Gate { name: name.to_string(), pass, detail }
}

fn share_gate(name: &str, stats: Option<&ErrorStats>, need: f64, tol_bps: f64) -> Gate {
    match stats {
        Some(s) => gate(
            name,
            s.within_tol >= need,
            format!("{:.1}% of {} predictions within {tol_bps} bps (need >= {:.0}%)", s.within_tol * 100.0, s.n, need * 100.0),
        ),
        None => gate(name, false, "no predictions in this group".into()),
    }
}

fn build_gates(g: &GateInputs) -> Vec<Gate> {
    let beats = g.dm_p_value < DM_ALPHA && g.model.p50_bps < g.baseline.p50_bps;
    let mut gates = vec![
        gate(
            "beats the naive last-mark baseline",
            beats,
            format!(
                "median error {:.2} vs {:.2} bps, Diebold-Mariano one-sided p = {:.4} (need < {DM_ALPHA})",
                g.model.p50_bps, g.baseline.p50_bps, g.dm_p_value
            ),
        ),
        share_gate("within tolerance overall", Some(g.model), SHARE_OVERALL, g.tol_bps),
        share_gate("within tolerance in high-vol regime", g.high_vol, SHARE_OVERALL, g.tol_bps),
    ];
    if g.holdout.is_some() {
        gates.push(share_gate("holds on the sealed holdout", g.holdout, SHARE_HOLDOUT, g.tol_bps));
    }
    let (met, evaluated) = g.days;
    gates.push(if evaluated == 0 {
        gate("most days meet the target", false, "no day has at least 20 predictions".into())
    } else {
        let share = met as f64 / evaluated as f64;
        gate(
            "most days meet the target",
            share >= SHARE_DAYS,
            format!("{met} of {evaluated} days had >= 95% of predictions within {} bps (need >= 80% of days)", g.tol_bps),
        )
    });
    gates
}

/// A model run walk-forward on all available history, able to forecast from the latest bar.
pub struct FittedMark {
    pub error: ErrorStats,
    info: ModelInfo,
    interval: Interval,
    horizon_bars: usize,
    band_p90_bps: f64,
    band_p99_bps: f64,
}

pub struct MarkForecast {
    pub mark_now: Decimal,
    pub point: Decimal,
    /// Half-width of the 90% / 99% band around `point`, in bps (from the walk-forward errors).
    pub p90_band_bps: f64,
    pub p99_band_bps: f64,
    pub horizon_bars: usize,
}

/// Walk-forward error history for the bands and stats, with the default model.
pub fn fit(series: &MarkSeries, cfg: &MarkConfig) -> Result<FittedMark> {
    fit_with(&default_model()?, series, cfg)
}

pub fn fit_with(info: &ModelInfo, series: &MarkSeries, cfg: &MarkConfig) -> Result<FittedMark> {
    let aligned = prepare(series, cfg)?;
    let walk = run_walk(&aligned, info, cfg, Mode::Forecast, BandMethod::Conformal)?;
    let [band_p90_bps, band_p99_bps] = walk.final_bands;
    Ok(FittedMark {
        error: error_stats(&walk.errors_bps, cfg.tol_bps),
        info: *info,
        interval: cfg.interval,
        horizon_bars: cfg.horizon_bars,
        band_p90_bps,
        band_p99_bps,
    })
}

impl FittedMark {
    /// Forecast from the latest aligned bar of `series`. A fresh model fits itself on all of it.
    pub fn forecast(&self, series: &MarkSeries) -> Result<MarkForecast> {
        let aligned = align(series, self.interval, MIN_FORECAST_ROWS)?;
        let t = aligned.len() - 1;
        let mut model = (self.info.build)();
        let fc = model
            .forecast(&aligned.history(t, self.horizon_bars, t + 1))
            .filter(|f| f.index_move.is_finite() && f.basis_bps.is_finite())
            .ok_or_else(|| Error::Invalid(format!("model '{}' cannot forecast from this history (too short or a gap at the end)", self.info.name)))?;
        let mark_now = aligned.mark[t];
        let log_return = aligned.ln_index[t] + fc.index_move + fc.basis_bps / 1e4 - aligned.ln_mark[t];
        Ok(MarkForecast {
            mark_now,
            point: walk::price_from_log_return(mark_now, log_return)?,
            p90_band_bps: self.band_p90_bps,
            p99_band_bps: self.band_p99_bps,
            horizon_bars: self.horizon_bars,
        })
    }
}

/// One walk-forward prediction: made at `ts_ms` from the past only, scored `horizon_bars` later.
#[derive(Debug, Clone)]
pub struct WalkRow {
    pub ts_ms: i64,
    pub mark_now: Decimal,
    pub predicted: Decimal,
    pub actual: Decimal,
    /// 90% / 99% half-widths in bps, estimated from earlier errors only.
    pub band_p90_bps: f64,
    pub band_p99_bps: f64,
}

/// The rows behind `evaluate` (default model), so other predictors can reuse the same causal forecasts.
pub fn walk_forward(series: &MarkSeries, cfg: &MarkConfig) -> Result<Vec<WalkRow>> {
    walk_forward_with(&default_model()?, series, cfg)
}
