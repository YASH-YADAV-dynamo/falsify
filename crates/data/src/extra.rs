//! Mark/index/premium candles, funding history, and EVM gas history.
//! PUBLIC API IS A CONTRACT: the items below keep their signatures; the code lives in
//! `ensure.rs` (candle kinds), `funding.rs` and `gas.rs`, and the `Store` methods
//! `candles_kind`, `funding` and `gas_blocks` are in `store.rs`, `funding.rs` and `gas.rs`.

pub use crate::ensure::ensure_kind;
pub use crate::funding::ensure_funding;
pub use crate::gas::{ensure_gas, EvmRpc};
