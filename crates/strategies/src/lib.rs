//! Your strategies live here: one file per strategy, registered automatically.
//! Start from `templates/strategy.rs`, or run `falsify new <name>`.

use falsify_core::StrategyInfo;

// Available to strategy files for exact constants: `use rust_decimal_macros::dec;`.
use rust_decimal_macros as _;

include!(concat!(env!("OUT_DIR"), "/registry.rs"));

pub fn find(name: &str) -> Option<StrategyInfo> {
    all().iter().find(|s| s.name == name).copied()
}
