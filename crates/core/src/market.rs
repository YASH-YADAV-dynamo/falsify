use rust_decimal::Decimal;

/// Which price series a candle belongs to. Bybit publishes all four.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandleKind {
    /// Traded (last) price.
    Last,
    /// Mark price: what margin, liquidation and unrealised PnL use.
    Mark,
    /// Index price: a basket of spot prices.
    Index,
    /// Premium index: how far the perpetual trades from the index.
    PremiumIndex,
}

impl CandleKind {
    pub const fn label(self) -> &'static str {
        match self {
            CandleKind::Last => "last",
            CandleKind::Mark => "mark",
            CandleKind::Index => "index",
            CandleKind::PremiumIndex => "premium",
        }
    }
}

/// One funding settlement.
#[derive(Debug, Clone, PartialEq)]
pub struct FundingPoint {
    pub ts_ms: i64,
    pub rate: Decimal,
}

/// One EVM block's fee data (from `eth_feeHistory`).
#[derive(Debug, Clone, PartialEq)]
pub struct GasBlock {
    pub number: u64,
    pub base_fee_wei: u128,
    /// gasUsed / gasLimit, 0..1. The protocol targets 0.5.
    pub gas_used_ratio: f64,
    /// Median priority tip paid in this block, wei.
    pub tip_p50_wei: u128,
}
