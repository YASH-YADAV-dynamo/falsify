# Writing a mark predictor

A mark model is one Rust file. Drop it in `crates/predict/src/models/`, rebuild, and it is registered
(`build.rs` scans the folder, like strategies). Start from `crates/predict/templates/mark_model.rs`.

```
cp crates/predict/templates/mark_model.rs crates/predict/src/models/my_model.rs   # rename MODEL_NAME inside
falsify predict models                                   # it is listed
falsify predict mark BTCUSDT --model my_model            # walk-forward vs "mark stays put"
falsify predict mark BTCUSDT --model all                 # every model, same bars, same baseline
falsify predict mark BTCUSDT --model my_model --nowcast  # if you run your own index feed
```

## The trait

```rust
pub trait MarkModel {
    fn forecast(&mut self, history: &History) -> Option<Forecast>;
}
pub struct Forecast { pub index_move: f64, pub basis_bps: f64 }
```

- Called once per bar, in time order. `History` holds bars up to now only (`ln_mark`, `ln_index`,
  `ln_last`, `funding`, `mark_park` = Parkinson variance, `ts`); the future is not in the slices.
- Learn only from bars `< history.fit_end`; later bars are the sealed holdout.
  `history.last_fit_start(k)` is the last bar whose k-bar-ahead outcome you may use.
- The mark is built as index + basis (`basis = 1e4 * ln(mark/index)`), so you forecast the two
  parts: `ln mark[t+h] = ln index[t] + index_move + basis_bps/1e4`. Return `index_move: 0.0` unless
  you have real evidence: the index is a spot composite and close to a martingale.
- Return `None` during warm-up; the bar is then not scored for you or the baseline.
- Refit on a schedule (every N bars), not every bar, and only on a rolling or expanding past window.

Reference models (`falsify predict models`): `naive` (mark stays put), `basis_ar1` (default: index
stays put, AR(1) basis, the brief's M1), `basis_funding` (direct h-step basis regression plus the
decaying funding term of Bybit's mark formula), `ridge` (9 candle features, index and basis fitted
separately). The research behind them is `docs/research-predictors.md`.

## How it is judged

`falsify predict mark` reports, on bars before the sealed holdout:

- error vs **mark stays put**, with a Diebold-Mariano test (HAC variance, because h-step forecasts overlap);
- skill on the **basis alone** (R2 vs "basis stays put"): where a candle model can have skill;
- error by **volatility regime** (ranked on past volatility only) and per day;
- **band calibration**: does the 90% band cover 90%, also in high vol? Default bands are an EWMA of
  Parkinson variance with adaptive conformal calibration; `--bands quantile` is the old rolling quantile;
- `--final` scores the sealed holdout, once.

Honesty gates: a model that does not beat the baseline, or does by less than 0.25 bps at the
median, is reported as such. Liquidation and gas follow the same rule: `liq --replay` refuses to judge
with fewer than 100 triggers, and gas is always shown next to persistence and the protocol bound.

## What the reference models found (BTCUSDT 1m, Bybit, 17 days before the holdout, ~24,000 forecasts)

| | +1 bar | +5 bars |
|---|---|---|
| mark stays put: median error / within 5 bps | 3.9 bps / 59.8% | 8.8 bps / 31.1% |
| best model: within 5 bps | 59.9% | 31.2% |
| basis R2 (basis_ar1 / ridge) | 27% / 41% | 21% / 39% |
| nowcast, index[t+h] + basis_ar1: within 5 bps | 99.8% | 99.8% |

The basis is genuinely predictable, but it is about 0.6 bps of a move whose index part is 9 bps,
so the total mark forecast is no better than "stays put" at +5 and better by 0.03 bps at +1. What
works: the nowcast (if your own index feed leads the venue's mark, the mark lands within 5 bps
99.8% of the time; holding today's basis already gets 99.6%), +1 bar in calm hours (71% within 5 bps),
and the bands (90.0% coverage, 90.7% in high vol).

## Three classic mistakes

1. **Judging a mark forecast in calm hours only.** Within-5-bps shares halve from calm to high vol
   (71% to 47% at +1). Always read the regime split and the high-vol band coverage.
2. **Comparing against nothing.** "Within 5 bps 60% of the time" sounds good until "mark stays put"
   also scores 60%. Every number here sits next to its naive baseline.
3. **Using future index data.** The nowcast is only honest if you really have index[t+h] when you
   quote (your own faster feed that replicates the venue's index). Feeding it into a normal forecast
   is look-ahead: it turns a 31% model into a 99% one.

## Idea note (fill in before writing code)

```
Model: <name>
Why should the mark (or its basis) move the way I predict, and why would it persist?
Inputs used (all known at the bar close):
Which part do I forecast: index move, basis, or both?
Baseline it must beat, and by how much to matter (bps at the median, which regime):
What result would make me drop it?
```
