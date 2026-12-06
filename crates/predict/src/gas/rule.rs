//! The "add N bps when gas rises" rule (research brief 3.5).
//!
//! C0 = cost at the exact next-block fee (already in today's quote). N = cost at the forecast
//! p-quantile minus C0, never negative, applied only above a dead band (no quote flicker) and,
//! once raised, held for `horizon` blocks (hysteresis). The protocol cap is always shown: the base
//! fee cannot exceed the next-block fee x 1.125^(k-1), so neither can the base-fee part of N.
//! Limitation: the tip is held at its recent median (the cache stores the p50 tip only).

use falsify_core::{Error, GasBlock, Result};

use super::{ADDON_SEED, ADDON_SIMS, gas_cost_bps, protocol_bounds, simulate_quantiles, typical_tip_wei};

#[derive(Debug, Clone, Copy)]
pub struct QuoteRule {
    /// Forecast quantile to price at; only 0.5, 0.75 or 0.9 (the simulated quantiles).
    pub quantile: f64,
    /// Smallest add-on worth changing a quote for, bps.
    pub min_bps: f64,
}

impl Default for QuoteRule {
    fn default() -> Self {
        Self { quantile: 0.75, min_bps: 0.25 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuleQuote {
    /// Cost at the exact next-block fee plus the median tip: already in today's quote.
    pub c0_bps: f64,
    /// Add-on at the chosen quantile, before the dead band.
    pub raw_bps: f64,
    /// [add-on at p50, add-on at p90].
    pub range_bps: (f64, f64),
    /// Protocol cap on the base-fee part of the add-on.
    pub cap_bps: f64,
    pub dead_band_bps: f64,
    /// What to add: `raw_bps` if it clears the dead band, else 0.
    pub addon_bps: f64,
}

pub fn quote_rule(
    history: &[GasBlock],
    horizon_blocks: usize,
    gas_units: u64,
    eth_usd: f64,
    notional_usd: f64,
    rule: &QuoteRule,
) -> Result<RuleQuote> {
    if !(notional_usd > 0.0) || !(eth_usd > 0.0) {
        return Err(Error::Invalid("eth_usd and notional_usd must be positive".into()));
    }
    let (next, _, high) = protocol_bounds(history, horizon_blocks)?;
    let q = simulate_quantiles(history, horizon_blocks, ADDON_SIMS, ADDON_SEED)?;
    let chosen = match rule.quantile {
        x if x <= 0.5 => q.p50_wei,
        x if x <= 0.75 => q.p75_wei,
        _ => q.p90_wei,
    };
    let tip = typical_tip_wei(history);
    let cost = |fee: u128| gas_cost_bps(gas_units, fee.saturating_add(tip), eth_usd, notional_usd);
    let c0_bps = cost(next);
    let addon = |fee: u128| (cost(fee) - c0_bps).max(0.0);
    let raw_bps = addon(chosen);
    let range_bps = (addon(q.p50_wei), addon(q.p90_wei));
    let dead_band_bps = rule.min_bps.max(0.5 * (range_bps.1 - range_bps.0));
    Ok(RuleQuote {
        c0_bps,
        raw_bps,
        range_bps,
        cap_bps: addon(high),
        dead_band_bps,
        addon_bps: if raw_bps >= dead_band_bps { raw_bps } else { 0.0 },
    })
}

/// An add-on in force: kept until block `until_block`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AddonHold {
    pub bps: f64,
    pub until_block: u64,
}

/// Hysteresis: a higher add-on replaces the held one at once; a lower one waits until the held
/// one expires (`horizon_blocks` after it was raised). Persist the returned value between quotes.
pub fn hold(previous: Option<AddonHold>, now_block: u64, quote: &RuleQuote, horizon_blocks: usize) -> AddonHold {
    let fresh = AddonHold { bps: quote.addon_bps, until_block: now_block.saturating_add(horizon_blocks as u64) };
    match previous {
        Some(p) if p.until_block > now_block && p.bps > quote.addon_bps => p,
        _ => fresh,
    }
}
