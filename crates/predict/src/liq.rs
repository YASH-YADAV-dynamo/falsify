//! Liquidation price forecast. A liquidation level is a fixed function of entry, leverage and
//! maintenance margin, so predicting the mark price predicts when it triggers.
//! Intended for a venue's risk engine, a broker's margin desk, or a market maker's own book.

use std::collections::HashSet;
use std::str::FromStr;

use falsify_core::{Candle, Decimal, Error, Interval, Result, Side};
use rust_decimal::prelude::ToPrimitive;
use statrs::distribution::{ContinuousCDF, Normal};

use crate::Gate;
use crate::mark::{MarkForecast, MarkSeries};

mod calibrate;
mod replay;
#[cfg(test)]
mod tests;
mod touch;
#[cfg(test)]
mod touch_tests;

pub use calibrate::{CalibratedReport, FlagScore, LOW_FLAG, MIN_TRIGGERS, MethodScore, ReliabilityBin, TOP_SHARE, evaluate_calibrated};
pub use replay::evaluate_rows;
pub use touch::TouchMethod;

/// z-scores of the two-sided 90% and 99% bands of a normal distribution.
const Z_90: f64 = 1.645;
const Z_99: f64 = 2.576;
const BPS: f64 = 10_000.0;

/// Maintenance margin rate used when the CSV has no `mmr` column or leaves the cell empty.
pub const DEFAULT_MMR: Decimal = Decimal::from_parts(5, 0, 0, false, 3);

/// An isolated-margin linear (USDT) perpetual position.
#[derive(Debug, Clone)]
pub struct Position {
    pub id: String,
    pub side: Side,
    pub entry: Decimal,
    pub qty: Decimal,
    pub leverage: Decimal,
    /// Maintenance margin rate, e.g. 0.005. Venue/tier specific; the CSV may override per row.
    pub mmr: Decimal,
}

/// CSV with header `id,side,entry,qty,leverage` and optional `mmr`. side = long|short|buy|sell
/// (any case). A missing or empty `mmr` means 0.005 (0.5%, the lowest Bybit tier).
/// Columns may come in any order; no quoting. Blank lines are skipped, a BOM and CRLF are fine.
/// Errors name the line number in the file (the header is line 1).
pub fn parse_positions_csv(text: &str) -> Result<Vec<Position>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());

    let (_, header) = lines.next().ok_or_else(|| Error::Parse("positions CSV is empty".into()))?;
    let columns = Columns::from_header(header)?;

    let mut seen = HashSet::new();
    let mut positions = Vec::new();
    for (idx, line) in lines {
        let row = idx + 1;
        let position = columns
            .parse_row(line)
            .map_err(|msg| Error::Parse(format!("row {row}: {msg}")))?;
        if !seen.insert(position.id.clone()) {
            return Err(Error::Parse(format!("row {row}: duplicate id '{}'", position.id)));
        }
        positions.push(position);
    }
    if positions.is_empty() {
        return Err(Error::Parse("positions CSV has a header but no positions".into()));
    }
    Ok(positions)
}

struct Columns {
    id: usize,
    side: usize,
    entry: usize,
    qty: usize,
    leverage: usize,
    mmr: Option<usize>,
    width: usize,
}

impl Columns {
    fn from_header(header: &str) -> Result<Self> {
        let names: Vec<String> = header.split(',').map(|n| n.trim().to_ascii_lowercase()).collect();
        let mut found: [Option<usize>; 6] = [None; 6];
        const KNOWN: [&str; 6] = ["id", "side", "entry", "qty", "leverage", "mmr"];
        for (pos, name) in names.iter().enumerate() {
            let slot = KNOWN
                .iter()
                .position(|k| k == name)
                .ok_or_else(|| Error::Parse(format!("row 1: unknown column '{name}' (expected id,side,entry,qty,leverage[,mmr])")))?;
            if found[slot].replace(pos).is_some() {
                return Err(Error::Parse(format!("row 1: column '{name}' appears twice")));
            }
        }
        let need = |slot: usize| {
            found[slot].ok_or_else(|| Error::Parse(format!("row 1: missing required column '{}'", KNOWN[slot])))
        };
        Ok(Self {
            id: need(0)?,
            side: need(1)?,
            entry: need(2)?,
            qty: need(3)?,
            leverage: need(4)?,
            mmr: found[5],
            width: names.len(),
        })
    }

    fn parse_row(&self, line: &str) -> std::result::Result<Position, String> {
        let cells: Vec<&str> = line.split(',').map(str::trim).collect();
        if cells.len() != self.width {
            return Err(format!("expected {} fields, found {}", self.width, cells.len()));
        }
        let id = cells[self.id];
        if id.is_empty() {
            return Err("id is empty".into());
        }
        let mmr = match self.mmr.map(|i| cells[i]) {
            Some(cell) if !cell.is_empty() => parse_decimal("mmr", cell)?,
            _ => DEFAULT_MMR,
        };
        let position = Position {
            id: id.to_string(),
            side: parse_side(cells[self.side])?,
            entry: parse_decimal("entry", cells[self.entry])?,
            qty: parse_decimal("qty", cells[self.qty])?,
            leverage: parse_decimal("leverage", cells[self.leverage])?,
            mmr,
        };
        validate(&position).map_err(|e| e.to_string())?;
        Ok(position)
    }
}

fn parse_side(cell: &str) -> std::result::Result<Side, String> {
    match cell.to_ascii_lowercase().as_str() {
        "long" | "buy" => Ok(Side::Long),
        "short" | "sell" => Ok(Side::Short),
        _ => Err(format!("side '{cell}' is not long|short|buy|sell")),
    }
}

fn parse_decimal(field: &str, cell: &str) -> std::result::Result<Decimal, String> {
    Decimal::from_str(cell).map_err(|_| format!("{field} '{cell}' is not a number"))
}

fn validate(p: &Position) -> Result<()> {
    let bad = |what: &str| Err(Error::Invalid(format!("position '{}': {what}", p.id)));
    if p.entry <= Decimal::ZERO {
        return bad("entry price must be > 0");
    }
    if p.qty <= Decimal::ZERO {
        return bad("qty must be > 0");
    }
    if p.leverage <= Decimal::ZERO {
        return bad("leverage must be > 0");
    }
    if p.mmr < Decimal::ZERO || p.mmr >= Decimal::ONE {
        return bad("mmr must be in [0, 1)");
    }
    Ok(())
}

// Source: Bybit help center, "Liquidation Price Calculation under Isolated Mode (Unified Trading
// Account)", USDT contracts:
// https://www.bybit.com/en/help-center/article/Liquidation-Price-Calculation-under-Isolated-Mode-Unified-Trading-Account
// (fetched via the .kz mirror, https://www.bybit.kz/en-KAZ/help-center/article/Liquidation-Price-Calculation-under-Isolated-Mode-Unified-Trading-Account)
//   long  = (E*Q - E*Q/L - extra/(1-taker_fee) - MMdeduction) / (Q - Q*MMR)
//   short = (E*Q + E*Q/L + extra/(1+taker_fee) + MMdeduction) / (Q + Q*MMR)
// With no extra margin and no MM deduction this is E*(1-1/L)/(1-MMR) for a long and
// E*(1+1/L)/(1+MMR) for a short. The fee to close is reserved inside the initial margin
// (Bybit's worked example: IM 821.56 = 800 + 21.56 fee, MM 221.56 = 200 + 21.56 fee), so it
// appears on both sides of the margin balance and cancels: the closing fee does not move
// the liquidation price. `fee_bps` is therefore only range-checked here. The simple
// `entry*(1 - 1/L + MMR + fee)` form differs from the official one by about entry*MMR/L.
/// Isolated linear perp liquidation price, Bybit formula (see comment above for the source).
pub fn liquidation_price(p: &Position, fee_bps: Decimal) -> Result<Decimal> {
    validate(p)?;
    check_fee_bps(fee_bps)?;
    let overflow = || Error::Invalid(format!("position '{}': liquidation price overflows", p.id));

    let (lev_term, mmr_term) = match p.side {
        Side::Long => (p.leverage - Decimal::ONE, Decimal::ONE - p.mmr),
        Side::Short => (p.leverage + Decimal::ONE, Decimal::ONE + p.mmr),
    };
    let price = p
        .entry
        .checked_mul(lev_term)
        .zip(p.leverage.checked_mul(mmr_term))
        .and_then(|(num, den)| num.checked_div(den))
        .ok_or_else(overflow)?;

    if price <= Decimal::ZERO {
        return Err(Error::Invalid(format!(
            "position '{}': a long at leverage {} has no liquidation price (leverage must be > 1)",
            p.id, p.leverage
        )));
    }
    Ok(price)
}

fn check_fee_bps(fee_bps: Decimal) -> Result<()> {
    if fee_bps < Decimal::ZERO || fee_bps >= Decimal::from(10_000) {
        return Err(Error::Invalid(format!("fee_bps {fee_bps} must be in [0, 10000)")));
    }
    Ok(())
}

pub struct LiqRow {
    pub id: String,
    pub liq_price: Decimal,
    /// Distance from the current mark to the liquidation price, bps (positive = not yet triggered).
    pub distance_bps: f64,
    /// Probability the mark crosses `liq_price` within the forecast horizon (0..1).
    pub prob_hit: f64,
    pub notional: Decimal,
}

/// Probability each position triggers within the horizon, using the forecast and its error bands.
///
/// Assumptions:
/// - The walk-forward error already contains all uncertainty (drift and random walk), so the
///   horizon-end mark is Normal(point, sigma) with sigma = max(p90/1.645, p99/2.576) bps of `point`.
/// - Touch probability by the reflection principle: P(touch) ~ min(1, 2 * P(end beyond liq)).
///   This is an approximation: it treats the error band as the spread of a driftless path
///   ending at `point`, and ignores intra-horizon vol clustering.
/// - A position whose liq price is already beyond the current mark has prob_hit 1.0.
pub fn forecast(positions: &[Position], fc: &MarkForecast, fee_bps: Decimal) -> Result<Vec<LiqRow>> {
    if fc.mark_now <= Decimal::ZERO || fc.point <= Decimal::ZERO {
        return Err(Error::Invalid("forecast mark_now and point must be > 0".into()));
    }
    let sigma = sigma_bps(fc.p90_band_bps, fc.p99_band_bps)
        .ok_or_else(|| Error::Invalid("forecast error bands must be finite and >= 0".into()))?;

    positions
        .iter()
        .map(|p| {
            let liq_price = liquidation_price(p, fee_bps)?;
            Ok(LiqRow {
                id: p.id.clone(),
                liq_price,
                distance_bps: distance_bps(p.side, fc.mark_now, liq_price),
                prob_hit: touch_probability(p.side, fc.mark_now, fc.point, liq_price, sigma),
                notional: notional(p, fc.mark_now)?,
            })
        })
        .collect()
}

/// Std dev of the horizon-end error in bps: the larger of the 90% and 99% implied values,
/// so a fat tail is not understated.
fn sigma_bps(p90_band_bps: f64, p99_band_bps: f64) -> Option<f64> {
    let valid = |x: f64| x.is_finite() && x >= 0.0;
    (valid(p90_band_bps) && valid(p99_band_bps)).then(|| (p90_band_bps / Z_90).max(p99_band_bps / Z_99))
}

/// Signed distance from `from` to the liquidation price in bps of `from`; positive = not yet beyond it.
fn distance_bps(side: Side, from: Decimal, liq_price: Decimal) -> f64 {
    let gap = match side {
        Side::Long => from - liq_price,
        Side::Short => liq_price - from,
    };
    gap.checked_div(from)
        .and_then(|ratio| ratio.to_f64())
        .map_or(f64::NAN, |ratio| ratio * BPS)
}

fn touch_probability(side: Side, mark_now: Decimal, point: Decimal, liq_price: Decimal, sigma_bps: f64) -> f64 {
    if distance_bps(side, mark_now, liq_price) <= 0.0 {
        return 1.0;
    }
    let point_distance = distance_bps(side, point, liq_price);
    if point_distance.is_nan() {
        return f64::NAN;
    }
    if sigma_bps <= 0.0 {
        return if point_distance <= 0.0 { 1.0 } else { 0.0 };
    }
    (2.0 * normal_cdf(-point_distance / sigma_bps)).min(1.0)
}

fn normal_cdf(z: f64) -> f64 {
    match Normal::new(0.0, 1.0) {
        Ok(standard) => standard.cdf(z),
        // Unreachable: mean 0, sd 1 are always valid. Fall back to a step function.
        Err(_) => f64::from(u8::from(z >= 0.0)),
    }
}

fn notional(p: &Position, mark: Decimal) -> Result<Decimal> {
    p.qty
        .checked_mul(mark)
        .ok_or_else(|| Error::Invalid(format!("position '{}': notional overflows", p.id)))
}

pub struct LadderRow {
    pub move_bps: i32,
    pub positions: usize,
    pub notional: Decimal,
}

/// How many positions (and how much notional) trigger if the mark moves by each step. Signed bps.
/// The mark is set to `mark_now * (1 + move/10000)`; a long triggers when that is at or below its
/// liq price, a short when at or above. Positions already past their liq price count at every
/// step. Notional is qty * `mark_now`. Output is sorted by move.
pub fn ladder(
    positions: &[Position],
    mark_now: Decimal,
    moves_bps: &[i32],
    fee_bps: Decimal,
) -> Result<Vec<LadderRow>> {
    if mark_now <= Decimal::ZERO {
        return Err(Error::Invalid("mark_now must be > 0".into()));
    }
    let levels = positions
        .iter()
        .map(|p| Ok((p.side, liquidation_price(p, fee_bps)?, notional(p, mark_now)?)))
        .collect::<Result<Vec<_>>>()?;

    let mut rows = Vec::with_capacity(moves_bps.len());
    for &move_bps in moves_bps {
        let moved_mark = Decimal::ONE + Decimal::new(i64::from(move_bps), 4);
        let moved_mark = mark_now
            .checked_mul(moved_mark)
            .ok_or_else(|| Error::Invalid(format!("move {move_bps} bps overflows")))?;
        let triggered = levels.iter().filter(|(side, liq, _)| match side {
            Side::Long => moved_mark <= *liq,
            Side::Short => moved_mark >= *liq,
        });
        let (count, total) = triggered.fold((0, Decimal::ZERO), |(n, sum), (_, _, value)| (n + 1, sum + *value));
        rows.push(LadderRow { move_bps, positions: count, notional: total });
    }
    rows.sort_by_key(|r| r.move_bps);
    Ok(rows)
}

pub struct LiqConfig {
    pub interval: Interval,
    pub horizon_bars: usize,
    /// Synthetic positions opened at every bar for each leverage, to replay history.
    pub leverages: Vec<f64>,
    pub mmr: Decimal,
    pub fee_bps: Decimal,
    pub tol_bps: f64,
    pub holdout_start_ms: Option<i64>,
}

pub struct LiqReport {
    pub n_positions: usize,
    /// Of positions the model said would trigger within the horizon, share that did.
    pub precision: f64,
    /// Of positions that did trigger, share the model flagged beforehand.
    pub recall: f64,
    /// Same recall for the naive "current mark" baseline.
    pub baseline_recall: f64,
    /// Mean |predicted - actual| trigger time, in bars, over positions both flagged and triggered.
    pub timing_error_bars: f64,
    pub gates: Vec<Gate>,
}

/// Replays history with synthetic positions and scores trigger prediction.
/// A thin wrapper: causal forecasts come from `mark::walk_forward`, scoring from `evaluate_rows`.
pub fn evaluate(series: &MarkSeries, cfg: &LiqConfig) -> Result<LiqReport> {
    let mark_cfg = crate::mark::MarkConfig {
        interval: cfg.interval,
        horizon_bars: cfg.horizon_bars,
        tol_bps: cfg.tol_bps,
        holdout_start_ms: cfg.holdout_start_ms,
    };
    let rows = crate::mark::walk_forward(series, &mark_cfg)?;
    evaluate_rows(&rows, series.mark, cfg)
}

/// Touch probabilities from the mark candles alone, by `method` (see `touch`): no point forecast,
/// zero drift, volatility from the latest candles. The library is the last 30 days of `mark`.
/// Each row's `prob_hit` is P(mark high/low reaches the liquidation price within `horizon_bars`).
pub fn forecast_touch(
    positions: &[Position],
    mark: &[Candle],
    interval: Interval,
    horizon_bars: usize,
    fee_bps: Decimal,
    method: TouchMethod,
) -> Result<Vec<LiqRow>> {
    let Some(latest) = mark.last() else {
        return Err(Error::Invalid("no mark candles".into()));
    };
    let mark_now = latest.close;
    let sigma = touch::sigma_after(mark);
    let s_t = sigma.last().copied().filter(|s| s.is_finite() && *s > 0.0).ok_or_else(|| Error::Invalid("mark volatility is unknown: need a few candles".into()))?;
    let library_bars = (30 * 86_400_000 / interval.millis()) as usize;
    let from = mark.len().saturating_sub(library_bars);
    let library = touch::triplets(&mark[from..], &sigma[from..], interval.millis());
    let curve = match method {
        TouchMethod::Fhs => Some(
            touch::Survival::build(&library, horizon_bars, touch::PATHS, 7)
                .ok_or_else(|| Error::Invalid(format!("no {horizon_bars} consecutive mark candles to simulate from")))?,
        ),
        TouchMethod::Reflection => None,
    };
    positions
        .iter()
        .map(|p| {
            let liq_price = liquidation_price(p, fee_bps)?;
            let distance_bps = distance_bps(p.side, mark_now, liq_price);
            let ratio = (mark_now / liq_price).to_f64().filter(|r| *r > 0.0).unwrap_or(f64::NAN);
            let distance = ratio.ln().abs() / s_t;
            let prob_hit = if distance_bps <= 0.0 {
                1.0
            } else {
                match &curve {
                    Some(c) => c.probability(p.side, distance),
                    None => touch::reflection(distance, horizon_bars),
                }
            };
            Ok(LiqRow { id: p.id.clone(), liq_price, distance_bps, prob_hit, notional: notional(p, mark_now)? })
        })
        .collect()
}
