//! The simulation itself: one `Engine` walks the candles, one `Position` is open at a time.

use falsify_core::{
    BacktestConfig, BacktestResult, Candle, Decision, EquityPoint, Error, ExitReason, Result, Side,
    Strategy, Target, Trade,
};
use rust_decimal::Decimal;

use crate::daily::daily_returns;

const BPS_PER_UNIT: i64 = 10_000;

pub(crate) fn run(
    strategy: &mut dyn Strategy,
    candles: &[Candle],
    cfg: &BacktestConfig,
) -> Result<BacktestResult> {
    validate_config(cfg)?;
    validate_candles(candles)?;
    let warmup = strategy.warmup();
    if candles.len() <= warmup + 1 {
        return Err(Error::Invalid(format!(
            "not enough data: {} candles, but a warm-up of {warmup} needs at least {}",
            candles.len(),
            warmup + 2
        )));
    }

    let last = candles.len() - 1;
    let mut engine = Engine::new(cfg);
    let mut pending: Option<Decision> = None;
    for (i, candle) in candles.iter().enumerate() {
        if i >= warmup {
            let alive = engine.step(candle, pending.take(), i == last);
            if !alive {
                break;
            }
        }
        // The decision from candle i can only be filled on candle i+1, so the last one is moot.
        if i + 1 >= warmup && i < last {
            pending = Some(strategy.on_candle(&candles[..=i]));
        }
    }
    Ok(engine.finish())
}

fn validate_config(cfg: &BacktestConfig) -> Result<()> {
    if cfg.initial_equity <= Decimal::ZERO {
        return Err(Error::Invalid("initial equity must be positive".into()));
    }
    if cfg.leverage <= Decimal::ZERO {
        return Err(Error::Invalid("leverage must be positive".into()));
    }
    if cfg.fee_bps < Decimal::ZERO || cfg.slippage_bps < Decimal::ZERO {
        return Err(Error::Invalid("fee and slippage cannot be negative".into()));
    }
    // 10_000 bps of slippage would make a sell fill at price 0 (and qty divide by zero).
    if cfg.slippage_bps >= Decimal::from(BPS_PER_UNIT) {
        return Err(Error::Invalid("slippage must be below 10000 bps (100%)".into()));
    }
    Ok(())
}

fn validate_candles(candles: &[Candle]) -> Result<()> {
    if candles.is_empty() {
        return Err(Error::Invalid("no candles to backtest".into()));
    }
    for candle in candles {
        let prices = [candle.open, candle.high, candle.low, candle.close];
        if prices.iter().any(|p| *p <= Decimal::ZERO) {
            return Err(Error::Invalid(format!(
                "candle at {} has a non-positive price",
                candle.ts_ms
            )));
        }
    }
    for pair in candles.windows(2) {
        if pair[1].ts_ms <= pair[0].ts_ms {
            return Err(Error::Invalid(format!(
                "candles must be strictly ascending in time: {} is followed by {}",
                pair[0].ts_ms, pair[1].ts_ms
            )));
        }
    }
    Ok(())
}

struct Position {
    side: Side,
    entry_price: Decimal,
    qty: Decimal,
    entry_ts_ms: i64,
    entry_fee: Decimal,
    stop: Option<Decimal>,
    target: Option<Decimal>,
}

impl Position {
    fn direction(&self) -> Decimal {
        direction(self.side)
    }

    fn unrealized(&self, mark: Decimal) -> Decimal {
        (mark - self.entry_price) * self.qty * self.direction()
    }

    /// The price inside this candle that hurts the position most.
    fn adverse_extreme(&self, candle: &Candle) -> Decimal {
        match self.side {
            Side::Long => candle.low,
            Side::Short => candle.high,
        }
    }

    /// Price and reason if this candle trips the stop or the target.
    /// The stop is tested first: if both fit inside one candle we assume the worst.
    /// A gap through the level fills at the open instead of the level.
    fn triggered_exit(&self, candle: &Candle) -> Option<(Decimal, ExitReason)> {
        let (stop_hit, target_hit): (fn(&Candle, Decimal) -> bool, fn(&Candle, Decimal) -> bool) =
            match self.side {
                Side::Long => (|c, level| c.low <= level, |c, level| c.high >= level),
                Side::Short => (|c, level| c.high >= level, |c, level| c.low <= level),
            };
        let worse = |a: Decimal, b: Decimal| match self.side {
            Side::Long => a.min(b),
            Side::Short => a.max(b),
        };
        let better = |a: Decimal, b: Decimal| match self.side {
            Side::Long => a.max(b),
            Side::Short => a.min(b),
        };

        let stop = self
            .stop
            .filter(|level| stop_hit(candle, *level))
            .map(|level| (worse(candle.open, level), ExitReason::StopLoss));
        stop.or_else(|| {
            self.target
                .filter(|level| target_hit(candle, *level))
                .map(|level| (better(candle.open, level), ExitReason::TakeProfit))
        })
    }
}

fn direction(side: Side) -> Decimal {
    match side {
        Side::Long => Decimal::ONE,
        Side::Short => -Decimal::ONE,
    }
}

struct Engine<'a> {
    cfg: &'a BacktestConfig,
    fee_rate: Decimal,
    slippage_rate: Decimal,
    /// Realised money. While flat this is the whole equity.
    cash: Decimal,
    position: Option<Position>,
    trades: Vec<Trade>,
    equity: Vec<EquityPoint>,
    fees_paid: Decimal,
    bars_in_market: usize,
}

impl<'a> Engine<'a> {
    fn new(cfg: &'a BacktestConfig) -> Self {
        let bps = Decimal::from(BPS_PER_UNIT);
        Self {
            cfg,
            fee_rate: cfg.fee_bps / bps,
            slippage_rate: cfg.slippage_bps / bps,
            cash: cfg.initial_equity,
            position: None,
            trades: Vec::new(),
            equity: Vec::new(),
            fees_paid: Decimal::ZERO,
            bars_in_market: 0,
        }
    }

    /// Processes one candle. Returns false once the account is wiped out.
    fn step(&mut self, candle: &Candle, decision: Option<Decision>, is_last: bool) -> bool {
        if let Some(decision) = decision {
            self.execute_at_open(decision, candle);
        }
        self.apply_stop_or_target(candle);
        if self.position.is_some() {
            self.bars_in_market += 1;
        }
        // A leveraged position can be wiped out inside the candle even if the close recovers:
        // mark it at the worst price the candle reached, not only at the close.
        if let Some(worst) = self.position.as_ref().map(|p| p.adverse_extreme(candle)) {
            if self.marked_equity(worst) <= Decimal::ZERO {
                self.write_off(candle.ts_ms, worst);
                self.record_equity(candle.ts_ms, Decimal::ZERO);
                return false;
            }
        }
        if is_last {
            self.close(candle.ts_ms, candle.close, ExitReason::EndOfData);
        }

        let equity = self.marked_equity(candle.close);
        if equity <= Decimal::ZERO {
            self.write_off(candle.ts_ms, candle.close);
            self.record_equity(candle.ts_ms, Decimal::ZERO);
            return false;
        }
        self.record_equity(candle.ts_ms, equity);
        true
    }

    fn execute_at_open(&mut self, decision: Decision, candle: &Candle) {
        let wanted = match decision.target {
            Target::Long => Some(Side::Long),
            Target::Short if self.cfg.allow_short => Some(Side::Short),
            Target::Short | Target::Flat => None,
        };
        let current = self.position.as_ref().map(|p| p.side);
        if current == wanted {
            return;
        }
        self.close(candle.ts_ms, candle.open, ExitReason::Signal);
        if let Some(side) = wanted {
            self.open(side, candle, &decision);
        }
    }

    fn open(&mut self, side: Side, candle: &Candle, decision: &Decision) {
        let entry_price = self.fill_price(candle.open, side, true);
        let qty = self.cash * self.cfg.leverage / entry_price;
        let entry_fee = entry_price * qty * self.fee_rate;
        self.cash -= entry_fee;
        self.fees_paid += entry_fee;

        let sign = direction(side);
        let positive = |fraction: &Decimal| *fraction > Decimal::ZERO;
        self.position = Some(Position {
            side,
            entry_price,
            qty,
            entry_ts_ms: candle.ts_ms,
            entry_fee,
            stop: decision
                .stop_loss
                .filter(positive)
                .map(|f| entry_price * (Decimal::ONE - sign * f)),
            target: decision
                .take_profit
                .filter(positive)
                .map(|f| entry_price * (Decimal::ONE + sign * f)),
        });
    }

    fn apply_stop_or_target(&mut self, candle: &Candle) {
        let exit = self.position.as_ref().and_then(|p| p.triggered_exit(candle));
        if let Some((price, reason)) = exit {
            self.close(candle.ts_ms, price, reason);
        }
    }

    /// Closes the open position (if any) at `raw_price`, adding slippage and the exit fee.
    fn close(&mut self, ts_ms: i64, raw_price: Decimal, reason: ExitReason) {
        let Some(position) = self.position.take() else {
            return;
        };
        let exit_price = self.fill_price(raw_price, position.side, false);
        let exit_fee = exit_price * position.qty * self.fee_rate;
        let gross = position.unrealized(exit_price);

        self.cash += gross - exit_fee;
        self.fees_paid += exit_fee;
        self.trades.push(Trade {
            side: position.side,
            entry_ts_ms: position.entry_ts_ms,
            exit_ts_ms: ts_ms,
            entry_price: position.entry_price,
            exit_price,
            qty: position.qty,
            pnl: gross - position.entry_fee - exit_fee,
            fees: position.entry_fee + exit_fee,
            exit_reason: reason,
        });
    }

    /// Slippage always works against us: buys fill higher, sells fill lower.
    fn fill_price(&self, price: Decimal, side: Side, is_entry: bool) -> Decimal {
        let is_buy = (side == Side::Long) == is_entry;
        if is_buy {
            price * (Decimal::ONE + self.slippage_rate)
        } else {
            price * (Decimal::ONE - self.slippage_rate)
        }
    }

    fn marked_equity(&self, mark: Decimal) -> Decimal {
        let unrealized = self.position.as_ref().map_or(Decimal::ZERO, |p| p.unrealized(mark));
        self.cash + unrealized
    }

    /// Account is gone: close what is open and clamp cash to zero. The loss that went
    /// beyond the account is taken out of the last trade so trade PnL still sums to equity.
    fn write_off(&mut self, ts_ms: i64, price: Decimal) {
        self.close(ts_ms, price, ExitReason::StopLoss);
        if self.cash < Decimal::ZERO {
            if let Some(trade) = self.trades.last_mut() {
                trade.pnl -= self.cash;
            }
        }
        self.cash = Decimal::ZERO;
    }

    fn record_equity(&mut self, ts_ms: i64, equity: Decimal) {
        self.equity.push(EquityPoint { ts_ms, equity });
    }

    fn finish(self) -> BacktestResult {
        BacktestResult {
            daily_returns: daily_returns(&self.equity, self.cfg.initial_equity),
            bars: self.equity.len(),
            trades: self.trades,
            equity: self.equity,
            fees_paid: self.fees_paid,
            bars_in_market: self.bars_in_market,
        }
    }
}
