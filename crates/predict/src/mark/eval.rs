//! Evaluations beyond `MarkReport`: skill on the basis alone, band calibration, and the nowcast
//! mode where the index at t+h is known and only the basis is forecast.

use falsify_core::Result;

use super::regime::{Regime, classify_bars};
use super::stats::{bps_error, diebold_mariano_p, error_stats};
use super::walk::{Mode, Walk};
use super::{
    BandMethod, MarkConfig, MarkReport, MarkSeries, ModelInfo, WalkRow, build_report, in_sample_len, prepare,
    regime_stats, run_walk,
};
use crate::ErrorStats;

/// How well the model forecasts the basis b = 1e4 * ln(mark/index) at t+h, vs "basis stays put".
/// This is where a candle model can have skill; the total mark move is dominated by the index.
#[derive(Debug, Clone)]
pub struct BasisSkill {
    pub n: usize,
    pub stay_mae_bps: f64,
    pub model_mae_bps: f64,
    /// Out-of-sample R^2 vs "basis stays put": 1 - SSE(model) / SSE(stay). Above 0 = skill.
    pub r2_os: f64,
    /// One-sided Diebold-Mariano p-value on absolute errors (small = model really better).
    pub dm_p_value: f64,
}

/// Do the 90% / 99% bands cover what they claim? Rows before the holdout, with bands available.
#[derive(Debug, Clone)]
pub struct BandCheck {
    pub method: BandMethod,
    pub n: usize,
    pub coverage_90: f64,
    pub coverage_99: f64,
    pub mean_width_90_bps: f64,
    /// Coverage of the 90% band in the high-vol regime (NaN when there are no such rows).
    pub high_vol_coverage_90: f64,
}

pub struct MarkEval {
    pub report: MarkReport,
    pub basis: BasisSkill,
    pub bands: BandCheck,
}

/// `evaluate` with a chosen model and the default (conformal) bands.
pub fn evaluate_with(model: &ModelInfo, series: &MarkSeries, cfg: &MarkConfig) -> Result<MarkEval> {
    evaluate_with_bands(model, series, cfg, BandMethod::Conformal)
}

pub fn evaluate_with_bands(model: &ModelInfo, series: &MarkSeries, cfg: &MarkConfig, bands: BandMethod) -> Result<MarkEval> {
    let aligned = prepare(series, cfg)?;
    let walk = run_walk(&aligned, model, cfg, Mode::Forecast, bands)?;
    let cut = in_sample_len(&walk, cfg);
    Ok(MarkEval {
        basis: basis_skill(&walk.basis[..cut], cfg.horizon_bars),
        bands: band_check(&aligned, &walk, cut, bands),
        report: build_report(&aligned, &walk, cfg, model.name.to_string()),
    })
}

pub fn walk_forward_with(model: &ModelInfo, series: &MarkSeries, cfg: &MarkConfig) -> Result<Vec<WalkRow>> {
    let aligned = prepare(series, cfg)?;
    Ok(run_walk(&aligned, model, cfg, Mode::Forecast, BandMethod::Conformal)?.rows)
}

fn basis_skill(basis: &[[f64; 3]], horizon: usize) -> BasisSkill {
    let n = basis.len();
    if n == 0 {
        return BasisSkill { n, stay_mae_bps: f64::NAN, model_mae_bps: f64::NAN, r2_os: f64::NAN, dm_p_value: 1.0 };
    }
    let model: Vec<f64> = basis.iter().map(|[p, _, a]| p - a).collect();
    let stay: Vec<f64> = basis.iter().map(|[_, now, a]| now - a).collect();
    let sse = |e: &[f64]| e.iter().map(|x| x * x).sum::<f64>();
    let mae = |e: &[f64]| e.iter().map(|x| x.abs()).sum::<f64>() / n as f64;
    let gain: Vec<f64> = stay.iter().zip(&model).map(|(s, m)| s.abs() - m.abs()).collect();
    let stay_sse = sse(&stay);
    BasisSkill {
        n,
        stay_mae_bps: mae(&stay),
        model_mae_bps: mae(&model),
        r2_os: if stay_sse > 0.0 { 1.0 - sse(&model) / stay_sse } else { f64::NAN },
        dm_p_value: diebold_mariano_p(&gain, horizon),
    }
}

fn band_check(aligned: &super::features::Aligned, walk: &Walk, cut: usize, method: BandMethod) -> BandCheck {
    let regimes = classify_bars(aligned);
    let mut n = 0usize;
    let (mut in90, mut in99, mut width) = (0usize, 0usize, 0.0);
    let (mut hv_n, mut hv_in) = (0usize, 0usize);
    for ((row, err), &bar) in walk.rows[..cut].iter().zip(&walk.errors_bps).zip(&walk.bars) {
        if !(row.band_p90_bps.is_finite() && row.band_p99_bps.is_finite() && err.is_finite()) {
            continue;
        }
        n += 1;
        let covered = *err <= row.band_p90_bps;
        in90 += usize::from(covered);
        in99 += usize::from(*err <= row.band_p99_bps);
        width += row.band_p90_bps;
        if regimes[bar] == Some(Regime::High) {
            hv_n += 1;
            hv_in += usize::from(covered);
        }
    }
    let share = |k: usize, of: usize| if of == 0 { f64::NAN } else { k as f64 / of as f64 };
    BandCheck {
        method,
        n,
        coverage_90: share(in90, n),
        coverage_99: share(in99, n),
        mean_width_90_bps: if n == 0 { f64::NAN } else { width / n as f64 },
        high_vol_coverage_90: share(hv_in, hv_n),
    }
}

/// The nowcast question: your own multi-venue index runs ahead of the venue's, so at the time you
/// quote you already know (approximately) index[t+h]. Can you predict the venue's mark at t+h?
pub struct NowcastReport {
    pub model: String,
    pub horizon_bars: usize,
    pub tol_bps: f64,
    /// The information assumption behind every number below.
    pub assumption: &'static str,
    /// mark[t+h] = mark[t]: no index feed at all.
    pub mark_stays: ErrorStats,
    /// mark[t+h] = index[t+h]: index feed, basis ignored.
    pub index_only: ErrorStats,
    /// mark[t+h] = index[t+h] + basis[t]: index feed, basis held.
    pub index_plus_basis_now: ErrorStats,
    /// mark[t+h] = index[t+h] + the model's basis forecast.
    pub model_stats: ErrorStats,
    pub by_regime: Vec<(String, ErrorStats)>,
    /// One-sided Diebold-Mariano p-value, model vs `index_plus_basis_now`.
    pub dm_p_value: f64,
    pub holdout: Option<ErrorStats>,
    pub bands: BandCheck,
}

pub const NOWCAST_ASSUMPTION: &str =
    "your own index feed is ahead of the venue's mark and replicates its index: index[t+h] is known when you forecast (tracking error adds 1:1)";

pub fn nowcast(model: &ModelInfo, series: &MarkSeries, cfg: &MarkConfig) -> Result<NowcastReport> {
    let aligned = prepare(series, cfg)?;
    let walk = run_walk(&aligned, model, cfg, Mode::Nowcast, BandMethod::Conformal)?;
    let cut = in_sample_len(&walk, cfg);
    let tol = cfg.tol_bps;
    let rows = &walk.rows[..cut];
    let model_errors = &walk.errors_bps[..cut];
    // Price error from a basis error: |exp(delta_bps / 1e4) - 1| * 1e4.
    let from_basis = |delta_bps: f64| ((delta_bps / 1e4).exp() - 1.0).abs() * 1e4;
    let index_only: Vec<f64> = walk.basis[..cut].iter().map(|[_, _, actual]| from_basis(-actual)).collect();
    let held: Vec<f64> = walk.basis[..cut].iter().map(|[_, now, actual]| from_basis(now - actual)).collect();
    let stays: Vec<f64> = rows.iter().map(|r| bps_error(r.mark_now, r.actual)).collect();
    let gain: Vec<f64> = held.iter().zip(model_errors).map(|(h, m)| h - m).collect();
    let ts: Vec<i64> = rows.iter().map(|r| r.ts_ms).collect();

    Ok(NowcastReport {
        model: model.name.to_string(),
        horizon_bars: cfg.horizon_bars,
        tol_bps: tol,
        assumption: NOWCAST_ASSUMPTION,
        mark_stays: error_stats(&stays, tol),
        index_only: error_stats(&index_only, tol),
        index_plus_basis_now: error_stats(&held, tol),
        model_stats: error_stats(model_errors, tol),
        by_regime: regime_stats(&aligned, &ts, model_errors, tol),
        dm_p_value: diebold_mariano_p(&gain, cfg.horizon_bars),
        holdout: cfg.holdout_start_ms.and((cut < walk.rows.len()).then(|| error_stats(&walk.errors_bps[cut..], tol))),
        bands: band_check(&aligned, &walk, cut, BandMethod::Conformal),
    })
}
