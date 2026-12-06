# Demo script (gas and mark price predictors)

These are the normal commands, nothing special. Run the warm-up once beforehand so the recording has no waiting.

## Warm-up (once, off camera)
```
falsify predict mark BTCUSDT --interval 1m --horizon 1 --years 0.06
falsify predict gas --horizon 5 --blocks 6000
```
Needs `EVM_RPC_URL` in `.env` (see `.env.example`). Bybit rate-limits bursts: if you see error 10006, wait a minute and rerun; cached ranges are not downloaded again.

## On camera (about 2 minutes)
1. `falsify` : the mascot and the five-line guide.
2. `falsify predict gas --horizon 5` : base fee now, forecast p50/p90/p99, cost in bps, the add-on to the quoted spread, and the three gates (beats "stays the same", honest p90 band, cost error).
3. `falsify predict mark BTCUSDT --interval 1m --horizon 1` : naive vs model error in bps, share within 5 bps, by volatility regime, and the gates.
4. `falsify predict mark BTCUSDT --interval 1m --horizon 5` : show it honestly fails the 5 bps target.

## What to say
- Gas: the next-block base fee is exact (EIP-1559); further out it is a distribution. When gas is expected to rise, the quote widens by the extra bps.
- Mark: from candles the index's random move dominates, so a model barely beats "mark stays put" at +1 minute and not at +5. The 5 bps case is predicting the venue's mark from your own faster index feed (`--nowcast`, if built).
- The tool reports failures on purpose: gates are code, the model cannot override them.

## Honest limits to state
Candle data only (no ticks), one venue (Bybit), gas tested live only in a quiet period, liquidation replay still being fixed.
