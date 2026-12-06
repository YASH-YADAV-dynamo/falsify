//! Shared types. Every crate depends on this one; this one depends on nothing in the workspace.

mod candle;
mod error;
mod market;
mod paths;
mod report;
mod strategy;

pub use candle::{Candle, Interval};
pub use error::{Error, Result};
pub use paths::home_dir;
pub use report::{
    BacktestConfig, BacktestResult, DailyReturn, EquityPoint, ExitReason, Metrics, Note, Severity,
    Side, Trade,
};
pub use rust_decimal::Decimal;
pub use strategy::{Decision, Params, Strategy, StrategyInfo, Target};
pub use market::{CandleKind, FundingPoint, GasBlock};
