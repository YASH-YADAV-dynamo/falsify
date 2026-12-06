# falsify

Test a trading idea the way a skeptical quant would: costs in, no look-ahead, sealed holdout, trials counted. Plus forecasts of mark price and gas for market makers.

```
     ╷
   ╭───╮   falsify 0.1.0
 ○─┤•ᴗ•│   test a trading idea before it costs you money
   ╰───╯
     ╵

shape an idea
  falsify idea                            talk it through in your language, a quant critiques it
  falsify import ideas/x.md               AI writes a strategy from a saved idea

start
  falsify init                            set up the local database
  falsify pull BTCUSDT                    download candles (cached)
  falsify cache                           see what is stored locally

test a strategy
  falsify strategies                      list what you can test
  falsify backtest sma_cross BTCUSDT      test one, holdout sealed
  falsify new my_idea                     start a strategy from the template
  falsify review sma_cross                AI critique of a strategy

predict
  falsify predict gas                     gas forecast and quote add-on
  falsify predict mark BTCUSDT            mark price forecast in bps
  falsify predict liq BTCUSDT --replay    liquidation trigger replay
  falsify predict desk BTCUSDT            all three on one screen
```

## Setup

Needs Rust 1.85+ and a C compiler. No API key is needed for backtests or predictors.

### Linux (Debian / Ubuntu)
```
sudo apt update && sudo apt install -y build-essential curl git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
git clone https://github.com/YASH-YADAV-dynamo/falsify && cd falsify
cargo install --path crates/cli
falsify init
```
Fedora: `sudo dnf install -y gcc git`. Arch: `sudo pacman -S --needed base-devel git`.

### macOS
```
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
. "$HOME/.cargo/env"
git clone https://github.com/YASH-YADAV-dynamo/falsify && cd falsify
cargo install --path crates/cli
falsify init
```

### Windows (PowerShell)
```
winget install --id Rustlang.Rustup -e
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install --id Git.Git -e
```
Close and reopen PowerShell, then:
```
git clone https://github.com/YASH-YADAV-dynamo/falsify
cd falsify
cargo install --path crates/cli
falsify init
```
No C++ build tools? Install Docker Desktop and run `scripts\dcargo.ps1 main run -p falsify -- backtest sma_cross BTCUSDT` instead of `falsify ...`.

If `falsify` is not found, add `~/.cargo/bin` (Windows: `%USERPROFILE%\.cargo\bin`) to your PATH.

### Optional: AI (`idea`, `import`, `review`)
```
cp .env.example .env        # Windows: copy .env.example .env
```
Put one key in `.env`: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` + `OPENAI_MODEL`, `DEEPSEEK_API_KEY`, or `LOCAL_BASE_URL` for a local model (`scripts/local-model.sh`, needs Docker). With several set, it moves to the next when one runs out of credits.

### Optional: gas forecast
Set `EVM_RPC_URL` in `.env` (the default in `.env.example` works).

## Use

```
falsify idea                                       # chat your idea in any language; skip = AI decides, save = ideas/<name>.md
falsify import ideas/<name>.md                     # AI writes the strategy file
cargo install --path crates/cli                    # rebuild so it is registered
falsify backtest <name> BTCUSDT --years 2          # holdout stays sealed
falsify backtest <name> BTCUSDT --final            # look at the holdout, once
```
No AI? `falsify new my_idea`, edit `crates/strategies/src/my_idea.rs`, rebuild, backtest.

Candles come from Bybit, are cached in `~/.falsify/falsify.db` (`FALSIFY_HOME` moves it), and are never downloaded twice.

### Predict
```
falsify predict gas --horizon 5
falsify predict mark BTCUSDT --interval 1m --horizon 1
falsify predict models                             # swap with --model; add your own: docs/writing-a-predictor.md
```
```
gas forecast  ethereum   +5 blocks (~60 s)   150,000 gas on $10,000

  base fee now   0.1 gwei   rising
  in 5 blocks    p50 0.1   p90 0.1   p99 0.2 gwei

  walk-forward   2,757 blocks   p50 error 5.7% vs naive 6.6%   p90 coverage 87.3%
  gates  ok  beats 'gas stays the same'
         ok  p90 band is honest  (ideal 90%)
         ok  cost forecast within 0.5 bps

  next block 0.132 gwei (exact)   protocol range in 5 blocks [0.077, 0.211] gwei
```

## Rules the engine enforces

- Decision on candle *i* fills at the open of *i+1*.
- Fee 5.5 bps and slippage 2 bps on every fill.
- Stop and target use high/low; if both fit in one candle, the stop wins.
- Newest 20% is sealed on the first run; `--final` opens it, repeats are flagged.
- Every parameter set you try lowers the deflated Sharpe.

## Limits

Candle data only (no ticks), Bybit only, no funding payments in backtests. Mark forecasts from candles do not reach 5 bps beyond one minute. Liquidation replay is experimental. Use predictors for risk and hedging, not for acting on individual customers. Notes in `docs/`.

## Layout

`crates/`: core, data, backtest, stats, predict, llm, strategies (your files), cli.
