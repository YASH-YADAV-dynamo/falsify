//! Extra lines for `falsify predict mark`: basis skill, band calibration, the verdict,
//! the nowcast table and the all-models comparison.

use falsify_predict::ErrorStats;
use falsify_predict::mark::{BandCheck, BasisSkill, MarkEval, NowcastReport};

use crate::ui::{self, Align};

const SKILL_P: f64 = 0.01;
/// A median gain below this is not worth acting on, however significant.
const MEANINGFUL_BPS: f64 = 0.25;

pub fn basis_line(b: &BasisSkill, horizon: usize) -> String {
    let verdict = if b.r2_os > 0.0 && b.dm_p_value < SKILL_P { ui::green("skill") } else { ui::red("no skill") };
    format!(
        "  basis (mark vs index) at +{horizon}: error {} bps vs {} bps if it stays put   R2 {}   p = {}   {verdict}",
        ui::num(b.model_mae_bps, 2),
        ui::num(b.stay_mae_bps, 2),
        ui::pct(b.r2_os),
        ui::num(b.dm_p_value, 3)
    )
}

pub fn bands_line(b: &BandCheck) -> String {
    format!(
        "  bands ({}): 90% band covers {}, 99% covers {}   mean 90% half-width {} bps   high vol 90%: {}",
        b.method.label(),
        ui::share(b.coverage_90),
        ui::share(b.coverage_99),
        ui::num(b.mean_width_90_bps, 1),
        ui::share(b.high_vol_coverage_90)
    )
}

/// One plain sentence on whether the model is worth using, and what to try if not.
pub fn verdict_line(eval: &MarkEval) -> String {
    let r = &eval.report;
    let beats = r.gates.first().is_some_and(|g| g.pass);
    let gain = r.baseline.p50_bps - r.model_stats.p50_bps;
    if beats && gain >= MEANINGFUL_BPS {
        format!("  {} beats 'mark stays put' here, by {} bps at the median.", r.model, ui::num(gain, 2))
    } else if beats {
        ui::dim(&format!(
            "  {} beats 'mark stays put' statistically, but by only {} bps at the median: real, too small to quote on. The index move dominates.",
            r.model,
            ui::num(gain, 2)
        ))
    } else {
        ui::dim(&format!(
            "  {} is no better than 'mark stays put' at +{} bars: the index's random move dominates. What works: --nowcast (with your own index feed), +1 bar, calm hours.",
            r.model, r.horizon_bars
        ))
    }
}

fn row(name: &str, s: &ErrorStats, base: Option<&ErrorStats>) -> Vec<String> {
    if s.n == 0 {
        return [name, "-", "-", "-", "-"].map(String::from).to_vec();
    }
    let within = ui::share(s.within_tol);
    let within = match base {
        Some(b) if s.within_tol > b.within_tol + 0.005 => ui::green(&within),
        Some(b) if s.within_tol + 0.005 < b.within_tol => ui::red(&within),
        _ => within,
    };
    vec![name.to_string(), ui::num(s.p50_bps, 1), ui::num(s.p90_bps, 1), ui::num(s.p99_bps, 1), within]
}

fn header(tol: f64) -> Vec<String> {
    ["error in bps", "median", "p90", "p99"].map(|h| ui::dim(h)).into_iter().chain([ui::dim(&format!("within {tol} bps"))]).collect()
}

const ALIGNS: [Align; 5] = [Align::Left, Align::Right, Align::Right, Align::Right, Align::Right];

pub fn nowcast_lines(r: &NowcastReport) -> Vec<String> {
    let base = &r.index_plus_basis_now;
    let rows = vec![
        header(r.tol_bps),
        row("mark stays put (no index feed)", &r.mark_stays, None),
        row("index[t+h] only", &r.index_only, None),
        row("index[t+h] + basis now", base, None),
        row(&format!("index[t+h] + {}", r.model), &r.model_stats, Some(base)),
    ];
    let mut out = vec![format!("  {}", ui::dim(&format!("assumes {}", r.assumption))), String::new()];
    out.extend(ui::grid(&rows, &ALIGNS, 3).into_iter().map(|l| format!("  {l}")));
    out.push(format!("  {}", ui::dim(&format!("p = {} vs index + basis now (Diebold-Mariano)", ui::num(r.dm_p_value, 3)))));
    out.push(String::new());
    if !r.by_regime.is_empty() {
        let regimes: Vec<String> = r.by_regime.iter().map(|(name, s)| format!("{name} {}", ui::share(s.within_tol))).collect();
        out.push(format!("  within {} bps by regime   {}", r.tol_bps, regimes.join("   ")));
    }
    out.push(bands_line(&r.bands));
    out
}

/// One row per model, all against the same naive baseline.
pub fn compare_lines(tol: f64, evals: &[MarkEval]) -> Vec<String> {
    let Some(first) = evals.first() else { return Vec::new() };
    let mut rows = vec![
        header(tol).into_iter().chain([ui::dim("basis R2"), ui::dim("p vs naive")]).collect::<Vec<_>>(),
    ];
    let mut naive = row("mark stays put", &first.report.baseline, None);
    naive.extend(["", ""].map(String::from));
    rows.push(naive);
    for e in evals.iter().filter(|e| e.report.model != "naive") {
        let mut r = row(&e.report.model, &e.report.model_stats, Some(&e.report.baseline));
        r.push(ui::pct(e.basis.r2_os));
        r.push(ui::num(e.report.dm_p_value, 3));
        rows.push(r);
    }
    let aligns = [ALIGNS.as_slice(), &[Align::Right, Align::Right]].concat();
    ui::grid(&rows, &aligns, 3).into_iter().map(|l| format!("  {l}")).collect()
}

pub fn compare_nowcast_lines(tol: f64, reports: &[NowcastReport]) -> Vec<String> {
    let Some(first) = reports.first() else { return Vec::new() };
    let mut rows = vec![
        header(tol),
        row("mark stays put (no index feed)", &first.mark_stays, None),
        row("index[t+h] only", &first.index_only, None),
        row("index[t+h] + basis now", &first.index_plus_basis_now, None),
    ];
    for r in reports.iter().filter(|r| r.model != "naive") {
        rows.push(row(&format!("index[t+h] + {}", r.model), &r.model_stats, Some(&r.index_plus_basis_now)));
    }
    let mut out = vec![format!("  {}", ui::dim(&format!("assumes {}", first.assumption))), String::new()];
    out.extend(ui::grid(&rows, &ALIGNS, 3).into_iter().map(|l| format!("  {l}")));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_predict::Gate;
    use falsify_predict::mark::{BandMethod, MarkReport, NOWCAST_ASSUMPTION};

    fn stats(p50: f64, within: f64) -> ErrorStats {
        ErrorStats { n: 100, mean_abs_bps: p50, p50_bps: p50, p90_bps: 2.0 * p50, p99_bps: 4.0 * p50, within_tol: within }
    }

    fn bands() -> BandCheck {
        BandCheck { method: BandMethod::Conformal, n: 100, coverage_90: 0.9, coverage_99: 0.99, mean_width_90_bps: 12.5, high_vol_coverage_90: 0.88 }
    }

    fn eval(baseline: f64, model: f64, pass: bool) -> MarkEval {
        MarkEval {
            report: MarkReport {
                model: "basis_ar1".into(),
                horizon_bars: 5,
                tol_bps: 5.0,
                baseline: stats(baseline, 0.3),
                model_stats: stats(model, 0.31),
                days_meeting_target: (0, 10),
                worst_day_p99_bps: 50.0,
                by_regime: vec![],
                dm_p_value: if pass { 0.001 } else { 0.5 },
                holdout: None,
                gates: vec![Gate { name: "beats".into(), pass, detail: String::new() }],
            },
            basis: BasisSkill { n: 100, stay_mae_bps: 0.66, model_mae_bps: 0.64, r2_os: 0.21, dm_p_value: 0.002 },
            bands: bands(),
        }
    }

    #[test]
    fn verdict_separates_useful_tiny_and_no_gain() {
        assert!(verdict_line(&eval(8.0, 7.0, true)).contains("beats 'mark stays put' here, by 1.00 bps"));
        assert!(verdict_line(&eval(8.81, 8.78, true)).contains("too small to quote on"));
        assert!(verdict_line(&eval(8.8, 8.8, false)).contains("What works: --nowcast"));
    }

    #[test]
    fn basis_and_band_lines_read_plainly() {
        let e = eval(8.8, 8.8, false);
        let basis = basis_line(&e.basis, 5);
        assert!(basis.contains("error 0.64 bps vs 0.66 bps") && basis.contains("R2 +21.0%") && basis.ends_with("skill"));
        assert!(bands_line(&e.bands).contains("90% band covers 90.0%, 99% covers 99.0%"));
    }

    #[test]
    fn nowcast_table_states_its_assumption_and_all_baselines() {
        let r = NowcastReport {
            model: "basis_ar1".into(),
            horizon_bars: 5,
            tol_bps: 5.0,
            assumption: NOWCAST_ASSUMPTION,
            mark_stays: stats(8.8, 0.31),
            index_only: stats(4.6, 0.71),
            index_plus_basis_now: stats(0.4, 0.996),
            model_stats: stats(0.5, 0.998),
            by_regime: vec![("calm".into(), stats(0.3, 1.0))],
            dm_p_value: 0.0,
            holdout: None,
            bands: bands(),
        };
        let out = nowcast_lines(&r);
        assert!(out[0].contains("assumes your own index feed is ahead"));
        for name in ["mark stays put (no index feed)", "index[t+h] only", "index[t+h] + basis now", "index[t+h] + basis_ar1"] {
            assert!(out.iter().any(|l| l.contains(name)), "{name}");
        }
        assert!(out.iter().any(|l| l.contains("99.8%")));
        assert!(out.iter().any(|l| l.contains("calm 100.0%")));
    }

    #[test]
    fn compare_skips_the_duplicate_naive_row() {
        let mut naive = eval(8.8, 8.8, false);
        naive.report.model = "naive".into();
        let out = compare_lines(5.0, &[naive, eval(8.8, 8.7, true)]);
        assert_eq!(out.iter().filter(|l| l.trim_start().starts_with("naive")).count(), 0);
        assert!(out.iter().any(|l| l.contains("mark stays put")) && out.iter().any(|l| l.contains("basis_ar1")));
    }
}
