use falsify_core::{BacktestConfig, BacktestResult, Candle, Decision, ExitReason, Interval, Side, Strategy};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::{buy_and_hold, run, split_holdout};

const HOUR_MS: i64 = 3_600_000;

fn bar(index: i64, open: Decimal, high: Decimal, low: Decimal, close: Decimal) -> Candle {
    Candle {
        ts_ms: index * HOUR_MS,
        open,
        high,
        low,
        close,
        volume: Decimal::ONE,
        turnover: Decimal::ONE,
    }
}

/// A candle that opens and closes at `price` with no range.
fn flat_bar(index: i64, price: Decimal) -> Candle {
    bar(index, price, price, price, price)
}

fn flat_bars(count: i64, price: Decimal) -> Vec<Candle> {
    (0..count).map(|i| flat_bar(i, price)).collect()
}

/// 10_000 of equity, no costs, no leverage: arithmetic you can do by hand.
fn free_cfg() -> BacktestConfig {
    let mut cfg = BacktestConfig::new("TESTUSDT", Interval::H1);
    cfg.fee_bps = Decimal::ZERO;
    cfg.slippage_bps = Decimal::ZERO;
    cfg
}

/// Plays a fixed script: from candle `index` onwards it keeps returning that decision.
struct Script {
    warmup: usize,
    steps: Vec<(usize, Decision)>,
    current: Decision,
    calls: usize,
}

impl Script {
    fn new(steps: Vec<(usize, Decision)>) -> Self {
        Self { warmup: 1, steps, current: Decision::flat(), calls: 0 }
    }
}

impl Strategy for Script {
    fn warmup(&self) -> usize {
        self.warmup
    }

    fn on_candle(&mut self, history: &[Candle]) -> Decision {
        self.calls += 1;
        let index = history.len() - 1;
        if let Some((_, decision)) = self.steps.iter().find(|(i, _)| *i == index) {
            self.current = *decision;
        }
        self.current
    }
}

fn run_script(steps: Vec<(usize, Decision)>, candles: &[Candle], cfg: &BacktestConfig) -> BacktestResult {
    run(&mut Script::new(steps), candles, cfg).expect("backtest should run")
}

fn final_equity(result: &BacktestResult) -> Decimal {
    result.equity.last().expect("equity curve is empty").equity
}

#[test]
fn flat_strategy_keeps_equity_constant_and_never_trades() {
    let candles = flat_bars(10, dec!(100));
    let result = run_script(vec![], &candles, &BacktestConfig::new("TESTUSDT", Interval::H1));
    assert!(result.trades.is_empty());
    assert_eq!(result.equity.len(), 9);
    assert!(result.equity.iter().all(|p| p.equity == dec!(10000)));
    assert_eq!(result.fees_paid, Decimal::ZERO);
    assert_eq!(result.bars, 9);
    assert_eq!(result.bars_in_market, 0);
}

#[test]
fn strategy_only_sees_candles_up_to_the_one_that_just_closed() {
    struct Spy(Vec<usize>);
    impl Strategy for Spy {
        fn warmup(&self) -> usize {
            3
        }
        fn on_candle(&mut self, history: &[Candle]) -> Decision {
            self.0.push(history.len());
            Decision::flat()
        }
    }
    let mut spy = Spy(Vec::new());
    run(&mut spy, &flat_bars(8, dec!(100)), &free_cfg()).expect("backtest should run");
    // Called after candles 3..=7 closed; never after the last one, which has no next open.
    assert_eq!(spy.0, vec![3, 4, 5, 6, 7]);
}

#[test]
fn buy_and_hold_without_costs_matches_the_price_ratio() {
    let candles = vec![
        flat_bar(0, dec!(90)),
        bar(1, dec!(125), dec!(130), dec!(120), dec!(130)),
        bar(2, dec!(130), dec!(160), dec!(130), dec!(150)),
    ];
    // It buys at the open of candle 1 (125), not at the first close.
    let result = buy_and_hold(&candles, &free_cfg()).expect("backtest should run");
    assert_eq!(result.trades.len(), 1);
    assert_eq!(result.trades[0].entry_price, dec!(125));
    assert_eq!(result.trades[0].exit_reason, ExitReason::EndOfData);
    assert_eq!(final_equity(&result), dec!(10000) * dec!(150) / dec!(125));
}

#[test]
fn buy_and_hold_ignores_the_leverage_setting() {
    let candles = vec![flat_bar(0, dec!(100)), flat_bar(1, dec!(100)), flat_bar(2, dec!(110))];
    let mut cfg = free_cfg();
    cfg.leverage = dec!(3);
    let result = buy_and_hold(&candles, &cfg).expect("backtest should run");
    assert_eq!(final_equity(&result), dec!(11000));
}

#[test]
fn fees_reduce_pnl_by_the_expected_amount() {
    // Buy 100 units at 100, sell at 110. Fee 10 bps: 10 on entry, 11 on exit.
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(110), dec!(100), dec!(110)),
    ];
    let mut cfg = free_cfg();
    cfg.fee_bps = dec!(10);
    let result = run_script(vec![(0, Decision::long())], &candles, &cfg);

    let trade = &result.trades[0];
    assert_eq!(trade.qty, dec!(100));
    assert_eq!(trade.fees, dec!(21));
    assert_eq!(trade.pnl, dec!(979));
    assert_eq!(result.fees_paid, dec!(21));
    assert_eq!(final_equity(&result), dec!(10979));
}

#[test]
fn slippage_makes_both_fills_worse() {
    // 100 bps: buy at 100 fills at 101, sell at 110 fills at 108.9. Equity 10_100 buys exactly 100 units.
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(110), dec!(100), dec!(110)),
    ];
    let mut cfg = free_cfg();
    cfg.initial_equity = dec!(10100);
    cfg.slippage_bps = dec!(100);
    let result = run_script(vec![(0, Decision::long())], &candles, &cfg);

    let trade = &result.trades[0];
    assert_eq!(trade.entry_price, dec!(101));
    assert_eq!(trade.exit_price, dec!(108.9));
    assert_eq!(trade.pnl, dec!(790));
    assert_eq!(final_equity(&result), dec!(10890));
}

#[test]
fn decision_on_candle_i_fills_at_the_open_of_candle_i_plus_one() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(101)),
        bar(2, dec!(105), dec!(106), dec!(104), dec!(105)),
        flat_bar(3, dec!(107)),
    ];
    let result = run_script(vec![(1, Decision::long())], &candles, &free_cfg());
    let trade = &result.trades[0];
    assert_eq!(trade.entry_price, dec!(105));
    assert_eq!(trade.entry_ts_ms, 2 * HOUR_MS);
}

#[test]
fn stop_loss_exits_at_the_stop_level() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(101), dec!(90), dec!(92)),
        flat_bar(3, dec!(92)),
    ];
    let decision = Decision::long().stop_loss(dec!(0.05));
    let result = run_script(vec![(0, decision)], &candles, &free_cfg());
    let trade = &result.trades[0];
    assert_eq!(trade.exit_reason, ExitReason::StopLoss);
    assert_eq!(trade.exit_price, dec!(95));
    assert_eq!(trade.pnl, dec!(-500));
    assert_eq!(final_equity(&result), dec!(9500));
}

#[test]
fn stop_loss_that_gaps_fills_at_the_open_not_the_level() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        flat_bar(2, dec!(100)),
        bar(3, dec!(90), dec!(91), dec!(88), dec!(89)),
        flat_bar(4, dec!(89)),
    ];
    let decision = Decision::long().stop_loss(dec!(0.05));
    let result = run_script(vec![(0, decision)], &candles, &free_cfg());
    assert_eq!(result.trades[0].exit_price, dec!(90));
    assert_eq!(result.trades[0].exit_ts_ms, 3 * HOUR_MS);
}

#[test]
fn take_profit_exits_at_the_target_and_gap_fills_at_the_open() {
    let decision = Decision::long().take_profit(dec!(0.10));
    let normal = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(115), dec!(99), dec!(112)),
        flat_bar(3, dec!(112)),
    ];
    let result = run_script(vec![(0, decision)], &normal, &free_cfg());
    assert_eq!(result.trades[0].exit_reason, ExitReason::TakeProfit);
    assert_eq!(result.trades[0].exit_price, dec!(110));

    let gap = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(120), dec!(121), dec!(119), dec!(120)),
        flat_bar(3, dec!(120)),
    ];
    let result = run_script(vec![(0, decision)], &gap, &free_cfg());
    assert_eq!(result.trades[0].exit_price, dec!(120));
}

#[test]
fn stop_wins_when_stop_and_target_fit_in_one_candle() {
    // The entry candle itself spans both levels: 95 and 105.
    let candles = vec![
        flat_bar(0, dec!(100)),
        bar(1, dec!(100), dec!(110), dec!(90), dec!(100)),
        flat_bar(2, dec!(100)),
    ];
    let decision = Decision::long().stop_loss(dec!(0.05)).take_profit(dec!(0.05));
    let result = run_script(vec![(0, decision)], &candles, &free_cfg());
    assert_eq!(result.trades[0].exit_reason, ExitReason::StopLoss);
    assert_eq!(result.trades[0].exit_price, dec!(95));
}

#[test]
fn stop_and_target_are_checked_on_the_entry_candle() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        bar(1, dec!(100), dec!(101), dec!(94), dec!(98)),
        flat_bar(2, dec!(98)),
    ];
    let decision = Decision::long().stop_loss(dec!(0.05));
    let result = run_script(vec![(0, decision)], &candles, &free_cfg());
    assert_eq!(result.trades[0].entry_ts_ms, HOUR_MS);
    assert_eq!(result.trades[0].exit_ts_ms, HOUR_MS);
    assert_eq!(result.trades[0].exit_price, dec!(95));
}

#[test]
fn short_stop_and_target_mirror_the_long_side() {
    let decision = Decision::short().stop_loss(dec!(0.05)).take_profit(dec!(0.10));
    let stop_out = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(106), dec!(99), dec!(104)),
        flat_bar(3, dec!(104)),
    ];
    let result = run_script(vec![(0, decision)], &stop_out, &free_cfg());
    assert_eq!(result.trades[0].exit_reason, ExitReason::StopLoss);
    assert_eq!(result.trades[0].exit_price, dec!(105));
    assert_eq!(result.trades[0].pnl, dec!(-500));

    let target = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(101), dec!(85), dec!(88)),
        flat_bar(3, dec!(88)),
    ];
    let result = run_script(vec![(0, decision)], &target, &free_cfg());
    assert_eq!(result.trades[0].exit_reason, ExitReason::TakeProfit);
    assert_eq!(result.trades[0].exit_price, dec!(90));
}

#[test]
fn stop_exit_pays_slippage_and_fee() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(100), dec!(90), dec!(90)),
        flat_bar(3, dec!(90)),
    ];
    let mut cfg = free_cfg();
    cfg.slippage_bps = dec!(100);
    cfg.fee_bps = dec!(10);
    cfg.initial_equity = dec!(10100);
    let decision = Decision::long().stop_loss(dec!(0.05));
    let result = run_script(vec![(0, decision)], &candles, &cfg);
    // Entry fills at 101, so the stop is 95.95; the sell fills 1% lower at 94.9905.
    let trade = &result.trades[0];
    assert_eq!(trade.entry_price, dec!(101));
    assert_eq!(trade.exit_price, dec!(94.9905));
    assert_eq!(trade.fees, dec!(10.1) + dec!(9.49905));
}

#[test]
fn short_profits_when_price_falls() {
    let candles = vec![flat_bar(0, dec!(100)), flat_bar(1, dec!(100)), flat_bar(2, dec!(90))];
    let result = run_script(vec![(0, Decision::short())], &candles, &free_cfg());
    assert_eq!(result.trades[0].side, Side::Short);
    assert_eq!(result.trades[0].pnl, dec!(1000));
    assert_eq!(final_equity(&result), dec!(11000));
}

#[test]
fn shorts_are_ignored_when_not_allowed() {
    let candles = vec![flat_bar(0, dec!(100)), flat_bar(1, dec!(100)), flat_bar(2, dec!(90))];
    let mut cfg = free_cfg();
    cfg.allow_short = false;
    let result = run_script(vec![(0, Decision::short())], &candles, &cfg);
    assert!(result.trades.is_empty());
    assert_eq!(final_equity(&result), dec!(10000));
}

#[test]
fn flipping_long_to_short_is_two_trades_with_two_fees() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        flat_bar(2, dec!(110)),
        flat_bar(3, dec!(99)),
    ];
    let mut cfg = free_cfg();
    cfg.fee_bps = dec!(10);
    let steps = vec![(0, Decision::long()), (1, Decision::short())];
    let result = run_script(steps, &candles, &cfg);

    assert_eq!(result.trades.len(), 2);
    let (long, short) = (&result.trades[0], &result.trades[1]);
    assert_eq!(long.side, Side::Long);
    assert_eq!(long.exit_reason, ExitReason::Signal);
    assert_eq!(long.exit_price, dec!(110));
    assert_eq!(short.side, Side::Short);
    assert_eq!(short.entry_price, dec!(110));
    assert_eq!(short.entry_ts_ms, long.exit_ts_ms);
    assert_eq!(short.exit_reason, ExitReason::EndOfData);
    assert_eq!(result.fees_paid, long.fees + short.fees);
    // Four fills in total, each charged.
    let fee_sum: Decimal = result.trades.iter().map(|t| t.fees).sum();
    assert_eq!(fee_sum, result.fees_paid);
}

#[test]
fn staying_in_the_same_direction_does_not_reenter() {
    let candles = flat_bars(6, dec!(100));
    let steps = vec![(0, Decision::long()), (2, Decision::long().stop_loss(dec!(0.01)))];
    let result = run_script(steps, &candles, &free_cfg());
    assert_eq!(result.trades.len(), 1);
    assert_eq!(result.trades[0].entry_ts_ms, HOUR_MS);
}

#[test]
fn open_position_is_closed_at_the_last_close() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(120), dec!(100), dec!(115)),
    ];
    let result = run_script(vec![(0, Decision::long())], &candles, &free_cfg());
    let trade = &result.trades[0];
    assert_eq!(trade.exit_reason, ExitReason::EndOfData);
    assert_eq!(trade.exit_price, dec!(115));
    assert_eq!(final_equity(&result), dec!(11500));
    assert_eq!(result.bars_in_market, 2);
    assert_eq!(result.bars, 2);
}

#[test]
fn leverage_two_doubles_gains() {
    let candles = vec![flat_bar(0, dec!(100)), flat_bar(1, dec!(100)), flat_bar(2, dec!(110))];
    let mut cfg = free_cfg();
    cfg.leverage = dec!(2);
    let result = run_script(vec![(0, Decision::long())], &candles, &cfg);
    assert_eq!(result.trades[0].qty, dec!(200));
    assert_eq!(final_equity(&result), dec!(12000));
}

#[test]
fn leverage_can_wipe_out_the_account_and_stops_the_run() {
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        flat_bar(2, dec!(40)),
        flat_bar(3, dec!(40)),
        flat_bar(4, dec!(40)),
    ];
    let mut cfg = free_cfg();
    cfg.leverage = dec!(2);
    let result = run_script(vec![(0, Decision::long())], &candles, &cfg);

    assert_eq!(final_equity(&result), Decimal::ZERO);
    assert_eq!(result.equity.len(), 2);
    assert_eq!(result.trades.len(), 1);
    // The loss is capped at the account: trade PnL adds up to the equity change.
    assert_eq!(result.trades[0].pnl, dec!(-10000));
}

#[test]
fn daily_returns_group_by_utc_day() {
    let h12 = Interval::H12.millis();
    let at = |slot: i64, open: Decimal, close: Decimal| Candle {
        ts_ms: slot * h12,
        open,
        high: open.max(close),
        low: open.min(close),
        close,
        volume: Decimal::ONE,
        turnover: Decimal::ONE,
    };
    // Slots 1 | 2, 3 | 4 straddle two UTC midnights.
    let candles = vec![
        at(0, dec!(100), dec!(100)),
        at(1, dec!(100), dec!(110)),
        at(2, dec!(110), dec!(121)),
        at(3, dec!(121), dec!(132)),
        at(4, dec!(132), dec!(132)),
    ];
    let result = buy_and_hold(&candles, &free_cfg()).expect("backtest should run");

    let days: Vec<i64> = result.daily_returns.iter().map(|d| d.day_ms).collect();
    assert_eq!(days, vec![0, 86_400_000, 2 * 86_400_000]);
    let rets: Vec<f64> = result.daily_returns.iter().map(|d| d.ret).collect();
    let expected = [0.1, 0.2, 0.0];
    for (got, want) in rets.iter().zip(expected) {
        assert!((got - want).abs() < 1e-12, "got {got}, want {want}");
    }
}

#[test]
fn invalid_input_is_rejected_with_a_clear_error() {
    let cfg = free_cfg();
    let mut strategy = Script::new(vec![]);
    let message = |candles: &[Candle]| {
        run(&mut Script::new(vec![]), candles, &cfg).expect_err("should fail").to_string()
    };

    assert!(message(&[]).contains("no candles"));
    assert!(message(&flat_bars(2, dec!(100))).contains("not enough data"));

    let mut unordered = flat_bars(5, dec!(100));
    unordered[3].ts_ms = unordered[2].ts_ms;
    assert!(message(&unordered).contains("ascending"));

    let mut zero_price = flat_bars(5, dec!(100));
    zero_price[1].low = Decimal::ZERO;
    assert!(message(&zero_price).contains("non-positive"));

    let mut bad_cfg = free_cfg();
    bad_cfg.leverage = Decimal::ZERO;
    assert!(run(&mut strategy, &flat_bars(5, dec!(100)), &bad_cfg).is_err());
    assert!(buy_and_hold(&[], &cfg).is_err());
}

#[test]
fn split_holdout_cuts_off_the_tail() {
    let candles = flat_bars(10, dec!(100));
    let (train, holdout) = split_holdout(&candles, 0.2);
    assert_eq!((train.len(), holdout.len()), (8, 2));
    assert_eq!(holdout[0].ts_ms, 8 * HOUR_MS);

    let (train, holdout) = split_holdout(&candles, 0.0);
    assert_eq!((train.len(), holdout.len()), (10, 0));
}

#[test]
fn split_holdout_clamps_silly_fractions() {
    let candles = flat_bars(10, dec!(100));
    let (train, holdout) = split_holdout(&candles, 5.0);
    assert_eq!((train.len(), holdout.len()), (1, 9));
    let (train, holdout) = split_holdout(&candles, -1.0);
    assert_eq!((train.len(), holdout.len()), (10, 0));
    let (train, holdout) = split_holdout(&[], 0.3);
    assert_eq!((train.len(), holdout.len()), (0, 0));
}

#[test]
fn leveraged_position_is_wiped_out_inside_the_candle_even_if_the_close_recovers() {
    // Long x2 from 100: a wick to 45 loses 110% of equity before the close is back at 100.
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(100), dec!(45), dec!(100)),
        flat_bar(3, dec!(100)),
    ];
    let mut cfg = free_cfg();
    cfg.leverage = dec!(2);
    let result = run_script(vec![(0, Decision::long())], &candles, &cfg);
    assert_eq!(final_equity(&result), Decimal::ZERO);
    assert_eq!(result.equity.len(), 2);
    assert_eq!(result.trades[0].exit_price, dec!(45));
    assert_eq!(result.trades[0].pnl, dec!(-10000));

    // A short is hurt by the high: x2 from 100, a wick to 155 wipes it out.
    let candles = vec![
        flat_bar(0, dec!(100)),
        flat_bar(1, dec!(100)),
        bar(2, dec!(100), dec!(155), dec!(100), dec!(100)),
        flat_bar(3, dec!(100)),
    ];
    let result = run_script(vec![(0, Decision::short())], &candles, &cfg);
    assert_eq!(final_equity(&result), Decimal::ZERO);
}

#[test]
fn slippage_of_100_percent_is_rejected_instead_of_dividing_by_zero() {
    let mut cfg = free_cfg();
    cfg.slippage_bps = dec!(10000);
    let err = run(&mut Script::new(vec![(0, Decision::short())]), &flat_bars(5, dec!(100)), &cfg)
        .expect_err("should fail");
    assert!(err.to_string().contains("slippage"));
}

#[test]
fn short_with_leverage_and_costs_matches_a_hand_calculation() {
    // Sell 100 -> fill 99.9 (10 bps slippage); qty = 20000 / 99.9; entry fee = 20000 * 0.001 = 20.
    // Buy back at 90 -> fill 90.09; gross = (99.9 - 90.09) * qty; exit fee = 90.09 * qty * 0.001.
    let candles = vec![flat_bar(0, dec!(100)), flat_bar(1, dec!(100)), flat_bar(2, dec!(90)), flat_bar(3, dec!(90))];
    let mut cfg = free_cfg();
    cfg.leverage = dec!(2);
    cfg.fee_bps = dec!(10);
    cfg.slippage_bps = dec!(10);
    let result = run_script(vec![(0, Decision::short()), (1, Decision::flat())], &candles, &cfg);
    let t = &result.trades[0];
    assert_eq!(t.side, Side::Short);
    assert_eq!(t.entry_price, dec!(99.9));
    assert_eq!(t.exit_price, dec!(90.09));
    let qty = dec!(20000) / dec!(99.9);
    let expected = dec!(10000) - dec!(20) + (dec!(99.9) - dec!(90.09)) * qty - dec!(90.09) * qty * dec!(0.001);
    assert!((final_equity(&result) - expected).abs() < dec!(0.000001), "{} vs {expected}", final_equity(&result));
    assert!((t.pnl - (expected - dec!(10000))).abs() < dec!(0.000001));
    assert!((result.fees_paid - t.fees).abs() < dec!(0.000001));
}
