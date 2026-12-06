use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::candle::Candle;
use crate::error::{Error, Result};

/// Where the strategy wants to be after the candle that just closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Flat,
    Long,
    Short,
}

/// A strategy's answer for one closed candle.
/// `stop_loss` and `take_profit` are fractions of the entry price (0.02 = 2%) and
/// only matter on the decision that opens a position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    pub target: Target,
    pub stop_loss: Option<Decimal>,
    pub take_profit: Option<Decimal>,
}

impl Decision {
    pub const fn new(target: Target) -> Self {
        Self { target, stop_loss: None, take_profit: None }
    }
    pub const fn flat() -> Self {
        Self::new(Target::Flat)
    }
    pub const fn long() -> Self {
        Self::new(Target::Long)
    }
    pub const fn short() -> Self {
        Self::new(Target::Short)
    }
    pub const fn stop_loss(mut self, fraction: Decimal) -> Self {
        self.stop_loss = Some(fraction);
        self
    }
    pub const fn take_profit(mut self, fraction: Decimal) -> Self {
        self.take_profit = Some(fraction);
        self
    }
}

/// The one trait a strategy implements.
///
/// `history` ends with the candle that just closed and is never longer than the data so far:
/// there is no way to peek at the future. The engine fills at the NEXT candle's open.
pub trait Strategy {
    /// Candles needed before the first decision is meaningful.
    fn warmup(&self) -> usize;
    fn on_candle(&mut self, history: &[Candle]) -> Decision;
}

/// Named numeric parameters, e.g. `fast=10 slow=50`. Sorted, so the JSON form is canonical.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params(BTreeMap<String, f64>);

impl Params {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: &str, value: f64) -> Self {
        self.0.insert(key.to_string(), value);
        self
    }

    pub fn set(&mut self, key: &str, value: f64) {
        self.0.insert(key.to_string(), value);
    }

    pub fn get(&self, key: &str, default: f64) -> f64 {
        self.0.get(key).copied().unwrap_or(default)
    }

    pub fn get_usize(&self, key: &str, default: usize) -> usize {
        self.get(key, default as f64).max(0.0).round() as usize
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &f64)> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Parses "name=value" as typed on the command line.
    pub fn parse_pair(&mut self, pair: &str) -> Result<()> {
        let (k, v) = pair
            .split_once('=')
            .ok_or_else(|| Error::Parse(format!("expected name=value, got '{pair}'")))?;
        let value = v
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|x: &f64| x.is_finite())
            .ok_or_else(|| Error::Parse(format!("'{v}' is not a number in '{pair}'")))?;
        self.set(k.trim(), value);
        Ok(())
    }

    /// Canonical JSON, used to tell parameter sets apart in the journal.
    pub fn to_json(&self) -> String {
        let body: Vec<String> = self.0.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        format!("{{{}}}", body.join(","))
    }
}

/// How a strategy file describes itself. Each file in `crates/strategies/src`
/// exports one `pub const INFO: StrategyInfo`, and the build script registers it.
#[derive(Clone, Copy)]
pub struct StrategyInfo {
    pub name: &'static str,
    pub about: &'static str,
    pub defaults: &'static [(&'static str, f64)],
    pub build: fn(&Params) -> Box<dyn Strategy>,
}

impl StrategyInfo {
    /// Defaults overlaid with whatever the user passed.
    pub fn resolve(&self, user: &Params) -> Params {
        let mut p = Params::new();
        for (k, v) in self.defaults {
            p.set(k, *v);
        }
        for (k, v) in user.iter() {
            p.set(k, *v);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pair_rejects_nan_and_infinity() {
        // REGRESSION: "nan" and "inf" parse as f64, and a NaN window silently broke strategies.
        for bad in ["fast=nan", "fast=inf", "fast=-inf", "fast=x", "fast"] {
            assert!(Params::new().parse_pair(bad).is_err(), "{bad}");
        }
        let mut p = Params::new();
        p.parse_pair(" fast = 10 ").unwrap();
        assert_eq!(p.get("fast", 0.0), 10.0);
    }
}
