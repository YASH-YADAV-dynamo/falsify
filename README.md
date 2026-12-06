# falsify

Backtest a trading idea the way a skeptical quant would: costs included, no look-ahead, a sealed holdout, and a count of how many things you tried.

```
falsify backtest sma_cross BTCUSDT --years 2
```

It tells you the return, then tells you why you should not believe it yet.

## Install

Needs Rust 1.85+.

```
git clone <this repo> && cd falsify
cargo install --path crates/cli
falsify init
```

Windows: use the MSVC toolchain (Visual Studio Build Tools, "Desktop development with C++"). No Windows toolchain? `scripts/dcargo.ps1 <name> <cargo args>` runs cargo in a Docker container.

## Quick start

```
falsify pull BTCUSDT --years 2          # optional: backtest pulls what it needs
falsify strategies                      # what is available
falsify backtest sma_cross BTCUSDT      # last year, 1h candles, 20% holdout sealed
falsify backtest sma_cross BTCUSDT --param fast=10 --param slow=50 --learn
falsify backtest sma_cross BTCUSDT --final   # look at the holdout, once
```

## Data

- Source: Bybit public klines (USDT perpetuals). No key needed.
- Candles are stored in one SQLite file, `~/.falsify/falsify.db` (`FALSIFY_HOME` to move it).
- Only missing ranges are downloaded. A range you have once is never pulled again. The candle still forming is never stored.
- Prices and money are `Decimal`, stored as text, so nothing is rounded on the way in or out.
- Ask for as long a history as you like: `--years 5`, or `--from 2021-01-01 --to 2024-01-01`.

## What the engine guarantees

| Rule | Why |
|---|---|
| A decision on candle *i* fills at the open of *i+1* | no look-ahead |
| Fee and slippage on every fill (defaults 5.5 bps, 2 bps) | free trading does not exist |
| Stop and target checked on each candle's high and low; if both fit in one candle the stop wins | pessimistic by design |
| The newest 20% is sealed on the first run, and that boundary is pinned per strategy, symbol and interval (a later or longer span cannot move it); `--final` opens it, and every repeat look is flagged | a holdout you look at twice is not a holdout |
| Every run is journaled; the number of parameter sets tried feeds the deflated Sharpe | the best of many tries is partly luck |
| Statistics use daily returns, one observation per UTC day | candles are not independent samples |

## Reading the report

- **sharpe**: annualised from daily returns.
- **deflated**: probability the Sharpe survives the number of attempts you made (Bailey and López de Prado). Below about 0.95, be suspicious.
- **recent sharpe** (`--half-life-days 90`): weights recent days more. A strategy that worked two years ago and not lately shows up here.
- **Notes**: classic mistakes it spotted in this run. `--learn` explains each and how to fix it.

## Shape an idea with AI

```
falsify idea
```

Describe the idea in your own language. A skeptical quant critiques each answer and asks one follow-up at a time. Type `skip` and it decides that answer itself (and says what it chose), `save` writes `ideas/<name>.md`, `quit` leaves. Then `falsify import ideas/<name>.md` turns it into a strategy file. Needs an AI key or a local model (see AI below).

## Write a strategy

Copy the template, or generate one:

```
falsify new my_idea                 # creates crates/strategies/src/my_idea.rs
falsify import idea.md              # LLM turns a written idea into that file
```

A strategy is one file. It registers itself; there is nothing else to edit.

```rust
fn on_candle(&mut self, history: &[Candle]) -> Decision {
    // history ends at the candle that just closed; the future is not there to peek at
    if /* your rule */ { Decision::long().stop_loss(dec!(0.02)) } else { Decision::flat() }
}
```

Idea file format for `falsify import`: see `crates/strategies/templates/idea.md` (hypothesis, market, entry, exit, parameters, what would prove it wrong). Read generated code before trusting it.

## AI (optional)

Used only for `import` and `review`. Set any providers in `.env` (copy `.env.example`). With several, falsify tries them in order (Anthropic, OpenAI, DeepSeek, local) and moves to the next when one runs out of credits or is rate limited.

No cloud key? Run a local model, no Ollama needed:

```
scripts/local-model.sh          # or scripts\local-model.ps1; needs Docker
```

then put `LOCAL_BASE_URL=http://127.0.0.1:8080/v1` in `.env`.

## Predictors

For market makers, brokers and exchanges: forecasts to size risk and hedges, tested walk-forward with the same sealed holdout (`--final`, once) as backtests.

- **mark**: forecast the venue's mark price a few bars ahead and check it lands within N bps, per day and per volatility regime, against the naive "last mark" baseline.
- **liq**: which positions in a CSV are likely to be liquidated within the horizon, and how much notional triggers if the mark moves. `--replay` scores the model on history with synthetic positions.
- **gas**: EVM base-fee forecast (EIP-1559) and the extra bps to add to a quoted spread. Needs `EVM_RPC_URL` (see `.env.example`).

```
falsify predict mark BTCUSDT --horizon 5 --tol-bps 5      # 0.25 years of 1m candles; --final looks at the holdout
falsify predict liq BTCUSDT --positions book.csv          # falsify predict liq --sample-csv shows the format
falsify predict gas --horizon 5 --gas-units 150000        # also: falsify predict desk BTCUSDT, all on one screen
```

Honest limits:
- Candle data limits accuracy at sub-minute horizons; the mark price moves inside a candle.
- Funding rules and margin tiers are venue specific: check the liquidation formula against your venue before relying on it.
- Use it for risk and hedging, not for acting on individual customers.

## Layout

```
crates/core        shared types
crates/data        Bybit client, SQLite cache, run journal
crates/backtest    engine
crates/stats       metrics and lessons
crates/predict     mark price, liquidation and gas forecasts
crates/llm         provider router
crates/strategies  your strategies (one file each)
crates/cli         the falsify command
```

## Not here yet

Funding payments, order-book data, live trading, other venues. The `CandleSource` trait is where a new venue plugs in.
