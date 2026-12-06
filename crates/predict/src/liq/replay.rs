//! Historical replay: open synthetic positions on every k-th bar, ask the model whether each
//! will be liquidated within the horizon, and compare with what the mark candles did.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use falsify_core::{Candle, Decimal, Error, Result, Side};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};

use super::{BPS, LiqConfig, LiqReport, Position, distance_bps, liquidation_price, sigma_bps, touch_probability};
use crate::Gate;
use crate::mark::WalkRow;

/// Upper bound on synthetic positions in one replay; bars are thinned (every k-th) to stay under it.
const MAX_POSITIONS: usize = 20_000;
/// The model flags a position when its touch probability is at least this.
const FLAG_THRESHOLD: f64 = 0.5;

const MIN_RECALL: f64 = 0.8;
const MIN_PRECISION: f64 = 0.5;
const MAX_TIMING_ERROR_BARS: f64 = 2.0;

/// Scores liquidation prediction from walk-forward rows and the venue's mark candles.
///
/// - Rows are causal forecasts (`mark_now`, `predicted`, bands) made at bar `ts_ms`.
/// - Report set: with `holdout_start_ms` set, only rows at or after it (the sealed holdout);
///   otherwise all rows. Fitting-side exclusion is `walk_forward`'s job.
/// - Rows are thinned to every k-th so that rows * leverages * 2 sides <= 20,000 positions.
/// - Each selected row opens a LONG and a SHORT per leverage at entry = `mark_now`, qty 1.
///   Longs at leverage <= 1 have no liquidation price and are skipped.
/// - Model flag: touch probability >= 0.5 (same model as `forecast`, using the row's bands).
/// - Actual trigger: within the next `horizon_bars` bars (candles after the row's bar) the mark
///   low <= liq (long) or high >= liq (short). A zero/missing high or low falls back to close.
/// - Predicted trigger bar: the forecast path is a straight line from `mark_now` to `predicted`;
///   the bar where it crosses the liq price. If `predicted` does not reach it (flagged only
///   through the error band), the horizon end is used.
/// - Baseline: flags a position when its distance from the current mark is below the median
///   absolute horizon-bar mark move over rows whose outcome was already known at that bar.
///   With no such history the baseline flags nothing.
/// - Precision, recall and baseline recall are 0 when their denominator is 0, so an empty
///   result can never pass a gate.
pub fn evaluate_rows(rows: &[WalkRow], mark_candles: &[Candle], cfg: &LiqConfig) -> Result<LiqReport> {
    let setup = Setup::new(cfg)?;
    let mut sorted: Vec<&WalkRow> = rows.iter().collect();
    sorted.sort_by_key(|r| r.ts_ms);

    let candidates: Vec<(&WalkRow, &[Candle])> = sorted
        .iter()
        .filter(|r| cfg.holdout_start_ms.is_none_or(|start| r.ts_ms >= start))
        .filter(|r| usable(r))
        .filter_map(|r| {
            let window = future_window(mark_candles, r.ts_ms, &setup);
            (!window.is_empty()).then_some((*r, window))
        })
        .collect();
    if candidates.is_empty() {
        return Err(Error::Invalid("no evaluable rows: need walk-forward rows with mark candles after them".into()));
    }

    let stride = sample_stride(candidates.len(), cfg.leverages.len());
    let mut history = MoveHistory::new(&sorted, setup.horizon_ms);
    let mut tally = Tally::default();
    for (row, window) in candidates.iter().step_by(stride) {
        let baseline_threshold = history.median_before(row.ts_ms);
        for (side, leverage) in setup.positions_to_open() {
            let position = Position {
                id: String::new(),
                side,
                entry: row.mark_now,
                qty: Decimal::ONE,
                leverage,
                mmr: cfg.mmr,
            };
            // Only a long at leverage <= 1 can fail here; it has nothing to liquidate.
            let Ok(liq) = liquidation_price(&position, cfg.fee_bps) else { continue };
            tally.add(score(&position, liq, row, window, baseline_threshold, &setup));
        }
    }
    Ok(tally.into_report(cfg))
}

struct Setup {
    horizon_bars: usize,
    bar_ms: i64,
    horizon_ms: i64,
    leverages: Vec<Decimal>,
}

impl Setup {
    fn new(cfg: &LiqConfig) -> Result<Self> {
        if cfg.horizon_bars == 0 {
            return Err(Error::Invalid("horizon_bars must be >= 1".into()));
        }
        if cfg.leverages.is_empty() {
            return Err(Error::Invalid("at least one leverage is required".into()));
        }
        let leverages = cfg
            .leverages
            .iter()
            .map(|&l| {
                Decimal::from_f64(l)
                    .filter(|d| *d > Decimal::ZERO)
                    .ok_or_else(|| Error::Invalid(format!("leverage {l} must be a number > 0")))
            })
            .collect::<Result<Vec<_>>>()?;
        let bar_ms = cfg.interval.millis();
        let horizon_ms = i64::try_from(cfg.horizon_bars)
            .ok()
            .and_then(|h| h.checked_mul(bar_ms))
            .ok_or_else(|| Error::Invalid("horizon_bars is too large".into()))?;
        // Surface a bad mmr or fee once, up front, rather than skipping every position.
        let probe = Position {
            id: "config".into(),
            side: Side::Short,
            entry: Decimal::ONE,
            qty: Decimal::ONE,
            leverage: Decimal::TWO,
            mmr: cfg.mmr,
        };
        liquidation_price(&probe, cfg.fee_bps)?;
        Ok(Self { horizon_bars: cfg.horizon_bars, bar_ms, horizon_ms, leverages })
    }

    fn positions_to_open(&self) -> impl Iterator<Item = (Side, Decimal)> + '_ {
        self.leverages.iter().flat_map(|&l| [(Side::Long, l), (Side::Short, l)])
    }
}

/// A row the model can be scored on: positive prices and valid bands.
fn usable(row: &WalkRow) -> bool {
    row.mark_now > Decimal::ZERO
        && row.predicted > Decimal::ZERO
        && sigma_bps(row.band_p90_bps, row.band_p99_bps).is_some()
}

/// Every k-th row, with k the smallest stride that keeps total positions under the cap.
pub(super) fn sample_stride(n_rows: usize, n_leverages: usize) -> usize {
    let positions = n_rows.saturating_mul(n_leverages).saturating_mul(2);
    positions.div_ceil(MAX_POSITIONS).max(1)
}

/// The `horizon_bars` candles after the bar opened at `ts_ms`.
fn future_window<'a>(candles: &'a [Candle], ts_ms: i64, setup: &Setup) -> &'a [Candle] {
    let start = candles.partition_point(|c| c.ts_ms <= ts_ms);
    let end_ts = ts_ms + setup.horizon_ms;
    let len = candles[start..].partition_point(|c| c.ts_ms <= end_ts);
    &candles[start..start + len]
}

struct Outcome {
    flagged: bool,
    triggered: bool,
    baseline_flagged: bool,
    /// |predicted - actual| trigger bar; only when flagged and triggered.
    timing_error: Option<usize>,
}

fn score(
    position: &Position,
    liq: Decimal,
    row: &WalkRow,
    window: &[Candle],
    baseline_threshold_bps: Option<f64>,
    setup: &Setup,
) -> Outcome {
    // `usable` guarantees valid bands.
    let sigma = sigma_bps(row.band_p90_bps, row.band_p99_bps).unwrap_or(0.0);
    let prob = touch_probability(position.side, row.mark_now, row.predicted, liq, sigma);
    let flagged = prob >= FLAG_THRESHOLD;
    let actual_bar = first_touch_bar(position.side, liq, window, row.ts_ms, setup.bar_ms);
    let distance = distance_bps(position.side, row.mark_now, liq);
    let baseline_flagged = baseline_threshold_bps.is_some_and(|t| distance < t);
    let timing_error = match (flagged, actual_bar) {
        (true, Some(actual)) => Some(predicted_cross_bar(row, liq, setup.horizon_bars).abs_diff(actual)),
        _ => None,
    };
    Outcome { flagged, triggered: actual_bar.is_some(), baseline_flagged, timing_error }
}

/// 1-based bar (counted from the row's bar) of the first candle whose low/high touches `liq`.
pub(super) fn first_touch_bar(side: Side, liq: Decimal, window: &[Candle], row_ts_ms: i64, bar_ms: i64) -> Option<usize> {
    window
        .iter()
        .find(|c| match side {
            Side::Long => or_close(c.low, c) <= liq,
            Side::Short => or_close(c.high, c) >= liq,
        })
        .and_then(|c| usize::try_from((c.ts_ms - row_ts_ms) / bar_ms).ok())
}

fn or_close(extreme: Decimal, candle: &Candle) -> Decimal {
    if extreme > Decimal::ZERO { extreme } else { candle.close }
}

/// Bar where the straight line mark_now -> predicted crosses `liq`; horizon end if it never does.
fn predicted_cross_bar(row: &WalkRow, liq: Decimal, horizon_bars: usize) -> usize {
    let (to_liq, to_predicted) = (row.mark_now - liq, row.mark_now - row.predicted);
    // Same formula for both sides: numerator and denominator flip sign together. A fraction in
    // (0, 1] means the path reaches the liq price by the horizon end.
    let fraction = to_liq.checked_div(to_predicted).and_then(|f| f.to_f64());
    match fraction {
        Some(f) if f > 0.0 && f <= 1.0 => ((f * horizon_bars as f64).ceil() as usize).clamp(1, horizon_bars),
        _ => horizon_bars,
    }
}

#[derive(Default)]
struct Tally {
    positions: usize,
    flagged: usize,
    triggered: usize,
    caught: usize,
    baseline_caught: usize,
    timing_errors: Vec<usize>,
}

impl Tally {
    fn add(&mut self, o: Outcome) {
        self.positions += 1;
        self.flagged += usize::from(o.flagged);
        self.triggered += usize::from(o.triggered);
        self.caught += usize::from(o.flagged && o.triggered);
        self.baseline_caught += usize::from(o.baseline_flagged && o.triggered);
        self.timing_errors.extend(o.timing_error);
    }

    fn into_report(self, cfg: &LiqConfig) -> LiqReport {
        let precision = ratio(self.caught, self.flagged);
        let recall = ratio(self.caught, self.triggered);
        let baseline_recall = ratio(self.baseline_caught, self.triggered);
        let timing_error_bars = if self.timing_errors.is_empty() {
            0.0
        } else {
            self.timing_errors.iter().sum::<usize>() as f64 / self.timing_errors.len() as f64
        };
        let timing_ok = !self.timing_errors.is_empty() && timing_error_bars <= MAX_TIMING_ERROR_BARS;
        let gates = vec![
            Gate {
                name: "catches most triggers".into(),
                pass: self.triggered > 0 && recall >= MIN_RECALL,
                detail: format!(
                    "recall {:.1}% ({} of {} triggers flagged), need >= {:.0}%",
                    recall * 100.0,
                    self.caught,
                    self.triggered,
                    MIN_RECALL * 100.0
                ),
            },
            Gate {
                name: "few false alarms".into(),
                pass: self.flagged > 0 && precision >= MIN_PRECISION,
                detail: format!(
                    "precision {:.1}% ({} of {} flags triggered), need >= {:.0}%",
                    precision * 100.0,
                    self.caught,
                    self.flagged,
                    MIN_PRECISION * 100.0
                ),
            },
            Gate {
                name: "beats the naive baseline".into(),
                pass: recall > baseline_recall,
                detail: format!("recall {:.1}% vs naive {:.1}%", recall * 100.0, baseline_recall * 100.0),
            },
            Gate {
                name: format!("timing within {MAX_TIMING_ERROR_BARS:.0} bars"),
                pass: timing_ok,
                detail: if self.timing_errors.is_empty() {
                    "no position was both flagged and triggered".into()
                } else {
                    format!(
                        "mean error {timing_error_bars:.2} bars over {} positions ({} bar horizon)",
                        self.timing_errors.len(),
                        cfg.horizon_bars
                    )
                },
            },
        ];
        LiqReport { n_positions: self.positions, precision, recall, baseline_recall, timing_error_bars, gates }
    }
}

fn ratio(part: usize, whole: usize) -> f64 {
    if whole == 0 { 0.0 } else { part as f64 / whole as f64 }
}

/// Running median of |horizon-bar mark move| in bps, fed only with moves already observed.
struct MoveHistory {
    /// (time the move became known, move in bps), ascending by time.
    pending: Vec<(i64, f64)>,
    next: usize,
    median: RunningMedian,
}

impl MoveHistory {
    fn new(sorted_rows: &[&WalkRow], horizon_ms: i64) -> Self {
        let pending = sorted_rows
            .iter()
            .filter(|r| r.mark_now > Decimal::ZERO)
            .filter_map(|r| {
                let ratio = (r.actual / r.mark_now - Decimal::ONE).abs().to_f64()?;
                Some((r.ts_ms + horizon_ms, ratio * BPS))
            })
            .collect();
        Self { pending, next: 0, median: RunningMedian::default() }
    }

    /// Median over moves known at bar `ts_ms` (the target bar closed at or before it).
    /// Calls must come in non-decreasing `ts_ms`.
    fn median_before(&mut self, ts_ms: i64) -> Option<f64> {
        while let Some(&(known_at, bps)) = self.pending.get(self.next) {
            if known_at > ts_ms {
                break;
            }
            self.median.push(bps);
            self.next += 1;
        }
        self.median.median()
    }
}

/// Two-heap running median over values quantised to 0.001 bps.
#[derive(Default)]
pub(super) struct RunningMedian {
    lower: BinaryHeap<u64>,
    upper: BinaryHeap<Reverse<u64>>,
}

impl RunningMedian {
    const SCALE: f64 = 1_000.0;

    pub(super) fn push(&mut self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let key = (value * Self::SCALE).round() as u64;
        match self.lower.peek() {
            Some(&top) if key > top => self.upper.push(Reverse(key)),
            _ => self.lower.push(key),
        }
        if self.lower.len() > self.upper.len() + 1 {
            if let Some(moved) = self.lower.pop() {
                self.upper.push(Reverse(moved));
            }
        } else if self.upper.len() > self.lower.len() {
            if let Some(Reverse(moved)) = self.upper.pop() {
                self.lower.push(moved);
            }
        }
    }

    pub(super) fn median(&self) -> Option<f64> {
        let low = *self.lower.peek()? as f64;
        let value = match self.upper.peek() {
            Some(&Reverse(high)) if self.upper.len() == self.lower.len() => (low + high as f64) / 2.0,
            _ => low,
        };
        Some(value / Self::SCALE)
    }
}
