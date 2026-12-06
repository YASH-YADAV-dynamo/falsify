use rust_decimal::Decimal;
use rust_decimal::prelude::*;
use serde::{Deserialize, Serialize};

use crate::candle::Interval;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Long,
    Short,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExitReason {
    Signal,
    StopLoss,
    TakeProfit,
    EndOfData,
}

/// Costs and sizing for one backtest. Money is `Decimal`; nothing here is a float.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestConfig {
    pub symbol: String,
    pub interval: Interval,
    pub initial_equity: Decimal,
    /// Charged on every fill, in basis points of notional. Default 5.5 = Bybit taker, base tier.
    pub fee_bps: Decimal,
    /// Extra adverse price move per fill, in basis points.
    pub slippage_bps: Decimal,
    /// Notional as a multiple of equity at entry. 1 = no leverage.
    pub leverage: Decimal,
    pub allow_short: bool,
}

impl BacktestConfig {
    pub fn new(symbol: &str, interval: Interval) -> Self {
        Self {
            symbol: symbol.to_string(),
            interval,
            initial_equity: Decimal::from(10_000),
            fee_bps: Decimal::new(55, 1),
            slippage_bps: Decimal::from(2),
            leverage: Decimal::ONE,
            allow_short: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trade {
    pub side: Side,
    pub entry_ts_ms: i64,
    pub exit_ts_ms: i64,
    pub entry_price: Decimal,
    pub exit_price: Decimal,
    pub qty: Decimal,
    /// Net of fees.
    pub pnl: Decimal,
    pub fees: Decimal,
    pub exit_reason: ExitReason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquityPoint {
    pub ts_ms: i64,
    pub equity: Decimal,
}

/// Equity change over one UTC day. One day = one observation for the statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyReturn {
    /// Midnight UTC of that day, in ms.
    pub day_ms: i64,
    pub ret: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestResult {
    pub trades: Vec<Trade>,
    /// One point per candle after warm-up.
    pub equity: Vec<EquityPoint>,
    pub daily_returns: Vec<DailyReturn>,
    pub fees_paid: Decimal,
    pub bars: usize,
    pub bars_in_market: usize,
}

impl BacktestResult {
    pub fn final_equity(&self, initial: Decimal) -> Decimal {
        self.equity.last().map(|p| p.equity).unwrap_or(initial)
    }

    pub fn total_return(&self, initial: Decimal) -> f64 {
        if initial.is_zero() {
            return 0.0;
        }
        ((self.final_equity(initial) - initial) / initial).to_f64().unwrap_or(0.0)
    }
}

/// Every number the report can show. Fractions, not percents: 0.12 = 12%.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Metrics {
    pub total_return: f64,
    pub cagr: f64,
    /// Annualised from daily returns, sqrt(365).
    pub sharpe: f64,
    pub sortino: f64,
    pub max_drawdown: f64,
    pub calmar: f64,
    pub n_trades: usize,
    pub win_rate: f64,
    pub profit_factor: f64,
    pub avg_trade_return: f64,
    /// Share of candles spent in a position.
    pub exposure: f64,
    pub days: usize,
    pub skew: f64,
    pub kurtosis: f64,
    /// Share of days with a positive return.
    pub hit_rate_days: f64,
    /// Two-sided sign-test p-value for hit_rate_days vs 50%.
    pub sign_test_p: f64,
    /// Newey-West t-statistic of the mean daily return.
    pub t_stat: f64,
    /// Probability the true Sharpe is above what luck would give after `trials` attempts.
    pub deflated_sharpe: f64,
    pub trials: u32,
    /// Sharpe with recent days weighted more (exponential half-life). None if not requested.
    pub recent_weighted_sharpe: Option<f64>,
    /// Share of the net profit (log growth) that came from the best 5 days. Above 1 means the
    /// other days lost money in total; 0 when there is no net profit.
    pub top5_days_share: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warn,
    Stop,
}

/// A plain-English lesson attached to a result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub severity: Severity,
    pub title: String,
    pub why: String,
    pub fix: String,
}
