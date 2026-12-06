//! Gas forecast and the quote add-on: when gas is expected to rise, widen by the extra bps.
//! EIP-1559: the next base fee is an exact function of this block's base fee and fullness, so
//! one block ahead is deterministic; further ahead needs a distribution of block fullness.

use falsify_core::{Error, GasBlock, Result};

use crate::Gate;

mod rule;
#[cfg(test)]
mod rule_tests;
mod variants;

pub use rule::{AddonHold, QuoteRule, RuleQuote, hold, quote_rule};
pub use variants::{GasEval, GasVariant, evaluate_detailed, forecast_variant};

/// The protocol target is 50% of the gas limit, in parts per million.
const TARGET_PPM: u128 = 500_000;
const FULL_PPM: f64 = 1_000_000.0;
/// The base fee moves by at most 1/8 per block.
const MAX_CHANGE_DENOMINATOR: u128 = 8;
const WEI_PER_GWEI: f64 = 1e9;
const WEI_PER_ETH: f64 = 1e18;

/// Fullness history used for the bootstrap, and the length of each resampled run.
const BOOTSTRAP_WINDOW: usize = 600;
const BOOTSTRAP_RUN: usize = 8;

const TIP_WINDOW: usize = 50;
const FULLNESS_WINDOW: usize = 10;
const RISING_FORECAST_JUMP: f64 = 0.03;
const RISING_FULLNESS: f64 = 0.55;
const RISING_PREMIUM_SHARE: f64 = 0.25;
const ADDON_SIMS: usize = 2_000;
const ADDON_SEED: u64 = 0x6a09_e667_f3bc_c908;

const WARMUP_BLOCKS: usize = 700;
const MAX_FORECASTS: usize = 3_000;

/// Fullness as parts per million of the gas limit. The protocol works on integer gasUsed, which
/// at a 30M limit has a resolution of 30 gas (about 3e-5 of a percentage point of fullness), so
/// rounding the ratio to 1e-6 changes the result by well under one part in a million.
fn ratio_to_ppm(gas_used_ratio: f64) -> u128 {
    if !gas_used_ratio.is_finite() {
        return TARGET_PPM;
    }
    (gas_used_ratio.clamp(0.0, 1.0) * FULL_PPM).round() as u128
}

fn next_base_fee_ppm(base_fee_wei: u128, used_ppm: u128) -> u128 {
    if used_ppm > TARGET_PPM {
        let raw = base_fee_wei.saturating_mul(used_ppm - TARGET_PPM) / TARGET_PPM / MAX_CHANGE_DENOMINATOR;
        base_fee_wei.saturating_add(raw.max(1))
    } else {
        // The cut is at most 1/8 of the base fee, so this cannot underflow.
        let cut = base_fee_wei.saturating_mul(TARGET_PPM - used_ppm) / TARGET_PPM / MAX_CHANGE_DENOMINATOR;
        base_fee_wei - cut
    }
}

/// Exact EIP-1559 next base fee: moves at most 12.5% per block toward the 50% fullness target.
/// The ratio is rounded to 1e-6 of the gas limit, so the result can differ from the chain by a
/// few parts in 10^7; `next_base_fee_exact` takes the block's integer gas instead.
pub fn next_base_fee(base_fee_wei: u128, gas_used_ratio: f64) -> u128 {
    next_base_fee_ppm(base_fee_wei, ratio_to_ppm(gas_used_ratio))
}

/// The EIP-1559 rule on integers, with this block's own gas limit (target = limit / 2).
pub fn next_base_fee_exact(base_fee_wei: u128, gas_used: u64, gas_limit: u64) -> u128 {
    let target = u128::from(gas_limit / 2);
    let used = u128::from(gas_used);
    if target == 0 || used == target {
        return base_fee_wei;
    }
    if used > target {
        let delta = base_fee_wei.saturating_mul(used - target) / target / MAX_CHANGE_DENOMINATOR;
        base_fee_wei.saturating_add(delta.max(1))
    } else {
        base_fee_wei - base_fee_wei.saturating_mul(target - used) / target / MAX_CHANGE_DENOMINATOR
    }
}

/// The exact next base fee and the protocol's hard range `horizon_blocks` ahead: every later
/// block empty (-12.5% each) or full (+12.5% each), with the protocol's integer rounding.
/// No forecast can honestly fall outside it.
pub fn protocol_bounds(history: &[GasBlock], horizon_blocks: usize) -> Result<(u128, u128, u128)> {
    let newest = history.last().ok_or_else(|| Error::Invalid("gas history is empty".into()))?;
    if horizon_blocks == 0 {
        return Err(Error::Invalid("horizon_blocks must be at least 1".into()));
    }
    let next = next_base_fee(newest.base_fee_wei, newest.gas_used_ratio);
    let (mut low, mut high) = (next, next);
    for _ in 1..horizon_blocks {
        low = next_base_fee_ppm(low, 0);
        high = next_base_fee_ppm(high, 2 * TARGET_PPM);
    }
    Ok((next, low, high))
}

#[derive(Debug, Clone, PartialEq)]
pub struct GasForecast {
    pub horizon_blocks: usize,
    pub p50_gwei: f64,
    pub p90_gwei: f64,
    pub p99_gwei: f64,
}

/// Splitmix64: tiny, fast, and good enough for resampling.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n`, `n > 0`. The modulo bias is negligible for the sizes used here.
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

#[derive(Debug, Clone, Copy)]
struct FeeQuantiles {
    p50_wei: u128,
    p75_wei: u128,
    p90_wei: u128,
    p99_wei: u128,
}

/// Nearest-rank quantile of an ascending, non-empty slice.
fn quantile_sorted(sorted: &[u128], q: f64) -> u128 {
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Blocks of recent fullness that decide which historical stretch a simulated run imitates.
const CONTEXT_BLOCKS: usize = 4;
/// Share of the closest-matching historical stretches a run is drawn from.
const ANALOG_SHARE: f64 = 0.15;

/// Historical runs of consecutive blocks, indexed by the fullness that preceded them. Drawing
/// the next run from stretches that followed a similar context keeps the regime (busy stays
/// busy for a while), which an unconditional bootstrap would wash out.
struct RunLibrary<'a> {
    history_ppm: &'a [u128],
    run: usize,
    /// (sum of the `CONTEXT_BLOCKS` fullness values before the run, run start), by sum.
    by_context: Vec<(u128, usize)>,
    pick_width: usize,
}

impl<'a> RunLibrary<'a> {
    fn new(history_ppm: &'a [u128]) -> Self {
        let run = BOOTSTRAP_RUN.min(history_ppm.len());
        let last_start = history_ppm.len() - run;
        let mut by_context: Vec<(u128, usize)> = if history_ppm.len() >= CONTEXT_BLOCKS + run {
            (CONTEXT_BLOCKS..=last_start)
                .map(|start| (history_ppm[start - CONTEXT_BLOCKS..start].iter().sum(), start))
                .collect()
        } else {
            // Too short to condition on anything: every start is equally likely.
            (0..=last_start).map(|start| (0, start)).collect()
        };
        by_context.sort_unstable();
        let conditioned = history_ppm.len() >= CONTEXT_BLOCKS + run;
        let pick_width = if conditioned {
            ((by_context.len() as f64 * ANALOG_SHARE) as usize).max(1)
        } else {
            by_context.len()
        };
        Self { history_ppm, run, by_context, pick_width }
    }

    fn draw_run(&self, context_sum: u128, rng: &mut SplitMix64) -> &'a [u128] {
        let n = self.by_context.len();
        let nearest = self.by_context.partition_point(|&(sum, _)| sum < context_sum);
        let hi = (nearest.saturating_sub(self.pick_width / 2) + self.pick_width).min(n);
        let lo = hi.saturating_sub(self.pick_width);
        let (_, start) = self.by_context[lo + rng.below(hi - lo)];
        &self.history_ppm[start..start + self.run]
    }
}

/// One path: the first step uses the newest block's real fullness (so it is exact), the rest
/// are runs of consecutive historical blocks, which keeps the autocorrelation of fullness.
fn simulate_path(first_fee: u128, steps_after_first: usize, library: &RunLibrary, newest_context: &[u128], rng: &mut SplitMix64) -> u128 {
    let mut fee = first_fee;
    let mut context: Vec<u128> = newest_context.to_vec();
    let mut left = steps_after_first;
    while left > 0 {
        let context_sum = context.iter().sum();
        for &ppm in library.draw_run(context_sum, rng).iter().take(left) {
            fee = next_base_fee_ppm(fee, ppm);
            context.remove(0);
            context.push(ppm);
        }
        left = left.saturating_sub(library.run);
    }
    fee
}

fn simulate_quantiles(history: &[GasBlock], horizon_blocks: usize, sims: usize, seed: u64) -> Result<FeeQuantiles> {
    let Some(newest) = history.last() else {
        return Err(Error::Invalid("gas history is empty".into()));
    };
    if horizon_blocks == 0 {
        return Err(Error::Invalid("horizon_blocks must be at least 1".into()));
    }
    if sims == 0 {
        return Err(Error::Invalid("sims must be at least 1".into()));
    }
    let window = &history[history.len().saturating_sub(BOOTSTRAP_WINDOW)..];
    let history_ppm: Vec<u128> = window.iter().map(|b| ratio_to_ppm(b.gas_used_ratio)).collect();
    let first_fee = next_base_fee_ppm(newest.base_fee_wei, ratio_to_ppm(newest.gas_used_ratio));
    let library = RunLibrary::new(&history_ppm);
    // Padded with the oldest value when the history is shorter than the context.
    let newest_context: Vec<u128> = (0..CONTEXT_BLOCKS)
        .map(|i| history_ppm[(history_ppm.len() + i).saturating_sub(CONTEXT_BLOCKS)])
        .collect();

    let mut rng = SplitMix64(seed);
    let mut finals: Vec<u128> = (0..sims)
        .map(|_| simulate_path(first_fee, horizon_blocks - 1, &library, &newest_context, &mut rng))
        .collect();
    finals.sort_unstable();
    Ok(FeeQuantiles {
        p50_wei: quantile_sorted(&finals, 0.50),
        p75_wei: quantile_sorted(&finals, 0.75),
        p90_wei: quantile_sorted(&finals, 0.90),
        p99_wei: quantile_sorted(&finals, 0.99),
    })
}

fn wei_to_gwei(wei: u128) -> f64 {
    wei as f64 / WEI_PER_GWEI
}

/// Simulates `sims` paths of block fullness (bootstrapped from `history`, seeded) and returns
/// base-fee quantiles `horizon_blocks` ahead. `history` ascending, newest last.
///
/// The newest block's own fullness is known, so the first step ahead is exact and
/// `horizon_blocks == 1` returns the single deterministic value in all three quantiles.
pub fn forecast_base_fee(history: &[GasBlock], horizon_blocks: usize, sims: usize, seed: u64) -> Result<GasForecast> {
    let q = simulate_quantiles(history, horizon_blocks, sims, seed)?;
    Ok(GasForecast {
        horizon_blocks,
        p50_gwei: wei_to_gwei(q.p50_wei),
        p90_gwei: wei_to_gwei(q.p90_wei),
        p99_gwei: wei_to_gwei(q.p99_wei),
    })
}

/// Cost of `gas_units` at `fee_per_gas_wei`, as bps of `notional_usd`. Zero if the notional is
/// not positive.
pub fn gas_cost_bps(gas_units: u64, fee_per_gas_wei: u128, eth_usd: f64, notional_usd: f64) -> f64 {
    if notional_usd <= 0.0 || !notional_usd.is_finite() {
        return 0.0;
    }
    let cost_eth = gas_units as f64 * fee_per_gas_wei as f64 / WEI_PER_ETH;
    cost_eth * eth_usd / notional_usd * 1e4
}

fn median_u128(values: &[u128]) -> u128 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    match sorted.len() {
        0 => 0,
        n => sorted[n / 2],
    }
}

fn median_f64(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => sorted[n / 2],
        n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0,
    }
}

/// Median priority tip of the last `TIP_WINDOW` blocks.
fn typical_tip_wei(history: &[GasBlock]) -> u128 {
    let recent = &history[history.len().saturating_sub(TIP_WINDOW)..];
    let tips: Vec<u128> = recent.iter().map(|b| b.tip_p50_wei).collect();
    median_u128(&tips)
}

fn recent_fullness(history: &[GasBlock]) -> f64 {
    let recent = &history[history.len().saturating_sub(FULLNESS_WINDOW)..];
    recent.iter().map(|b| b.gas_used_ratio).sum::<f64>() / recent.len().max(1) as f64
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuoteAddon {
    pub gas_bps_now: f64,
    /// Cost at the p90 forecast `horizon_blocks` ahead.
    pub gas_bps_p90: f64,
    /// Extra bps to add to the quoted spread: the p90 cost plus a premium while gas is rising.
    pub addon_bps: f64,
    pub rising: bool,
}

/// Fee per gas is the base fee plus the median recent tip.
///
/// Rule: gas is "rising" when the p50 forecast is more than 3% above the current base fee, or
/// the last 10 blocks averaged more than 55% full. The add-on is the p90 cost, plus 25% of
/// (p90 cost - cost now) as a premium only while rising. Never negative.
pub fn quote_addon(
    history: &[GasBlock],
    horizon_blocks: usize,
    gas_units: u64,
    eth_usd: f64,
    notional_usd: f64,
) -> Result<QuoteAddon> {
    if !(notional_usd > 0.0) || !(eth_usd > 0.0) {
        return Err(Error::Invalid("eth_usd and notional_usd must be positive".into()));
    }
    let q = simulate_quantiles(history, horizon_blocks, ADDON_SIMS, ADDON_SEED)?;
    let Some(newest) = history.last() else {
        return Err(Error::Invalid("gas history is empty".into()));
    };
    let tip = typical_tip_wei(history);
    let bps = |base_fee_wei: u128| gas_cost_bps(gas_units, base_fee_wei.saturating_add(tip), eth_usd, notional_usd);

    let gas_bps_now = bps(newest.base_fee_wei);
    let gas_bps_p90 = bps(q.p90_wei);
    let forecast_jump = q.p50_wei as f64 > newest.base_fee_wei as f64 * (1.0 + RISING_FORECAST_JUMP);
    let rising = forecast_jump || recent_fullness(history) > RISING_FULLNESS;
    let premium = if rising { RISING_PREMIUM_SHARE * (gas_bps_p90 - gas_bps_now).max(0.0) } else { 0.0 };

    Ok(QuoteAddon {
        gas_bps_now,
        gas_bps_p90,
        addon_bps: (gas_bps_p90 + premium).max(0.0),
        rising,
    })
}

#[derive(Debug, Clone)]
pub struct GasConfig {
    pub horizon_blocks: usize,
    pub gas_units: u64,
    pub eth_usd: f64,
    pub notional_usd: f64,
    pub sims: usize,
    pub seed: u64,
}

#[derive(Debug, Clone)]
pub struct GasReport {
    pub n: usize,
    /// Median absolute error of the p50 forecast vs realised base fee, percent.
    pub p50_error_pct: f64,
    pub naive_error_pct: f64,
    /// Share of realised base fees at or below the forecast p90 (should be near 0.90).
    pub p90_coverage: f64,
    /// Median absolute error of cost in bps for the reference trade.
    pub cost_error_bps: f64,
    pub gates: Vec<Gate>,
}

/// One scored forecast.
struct Scored {
    p50_error_pct: f64,
    naive_error_pct: f64,
    persistence_error_pct: f64,
    covered: bool,
    cost_error_bps: f64,
    /// The last 10 blocks averaged above 75% full (u > 1.5 in the brief's notation).
    burst: bool,
    outside_bounds: bool,
}

const BURST_FULLNESS: f64 = 0.75;

fn abs_error_pct(forecast_wei: u128, realised_wei: u128) -> f64 {
    let realised = realised_wei.max(1) as f64;
    (forecast_wei as f64 - realised_wei as f64).abs() / realised * 100.0
}

fn score_at(history: &[GasBlock], t: usize, cfg: &GasConfig, variant: GasVariant) -> Result<Scored> {
    let seen = &history[..=t];
    let realised = history[t + cfg.horizon_blocks].base_fee_wei;
    // Different seed per forecast so the sampling errors are not shared across blocks.
    let seed = cfg.seed.wrapping_add((t as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let q = variants::quantiles(seen, cfg.horizon_blocks, variant, cfg.sims, seed)?;
    let (next, low, high) = protocol_bounds(seen, cfg.horizon_blocks)?;

    // The same typical tip goes on both sides, so the cost error isolates the base-fee forecast.
    let tip = typical_tip_wei(seen);
    let cost = |base_fee_wei: u128| gas_cost_bps(cfg.gas_units, base_fee_wei.saturating_add(tip), cfg.eth_usd, cfg.notional_usd);

    Ok(Scored {
        p50_error_pct: abs_error_pct(q.p50_wei, realised),
        naive_error_pct: abs_error_pct(seen[t].base_fee_wei, realised),
        persistence_error_pct: abs_error_pct(next, realised),
        covered: realised <= q.p90_wei,
        cost_error_bps: (cost(q.p50_wei) - cost(realised)).abs(),
        burst: recent_fullness(seen) > BURST_FULLNESS,
        outside_bounds: [q.p50_wei, q.p90_wei, q.p99_wei].iter().any(|&f| f < low || f > high),
    })
}

fn median_of(scored: &[Scored], field: impl Fn(&Scored) -> f64) -> f64 {
    median_f64(&scored.iter().map(field).collect::<Vec<_>>())
}

fn gate(name: &str, pass: bool, detail: String) -> Gate {
    Gate { name: name.into(), pass, detail }
}

/// Walk-forward: at each block forecast `horizon_blocks` ahead from the past only, then score.
///
/// Blocks `t` start after a 700-block warm-up and are strided to at most about 3,000 forecasts.
/// The forecast at `t` sees `history[..=t]` only. That includes block `t`'s fullness, so the
/// base fee of block `t+1` is deterministic and a horizon of 1 is scored as (near) exact.
pub fn evaluate(history: &[GasBlock], cfg: &GasConfig) -> Result<GasReport> {
    Ok(evaluate_detailed(history, cfg, GasVariant::Bootstrap)?.report)
}

fn evaluate_variant(history: &[GasBlock], cfg: &GasConfig, variant: GasVariant) -> Result<GasEval> {
    if cfg.horizon_blocks == 0 || cfg.sims == 0 {
        return Err(Error::Invalid("horizon_blocks and sims must be at least 1".into()));
    }
    if !(cfg.notional_usd > 0.0) || !(cfg.eth_usd > 0.0) {
        return Err(Error::Invalid("eth_usd and notional_usd must be positive".into()));
    }
    let Some(last_t) = history.len().checked_sub(cfg.horizon_blocks + 1).filter(|&t| t >= WARMUP_BLOCKS) else {
        return Err(Error::Invalid(format!(
            "need more than {} blocks of gas history for a {}-block horizon, got {}",
            WARMUP_BLOCKS + cfg.horizon_blocks,
            cfg.horizon_blocks,
            history.len()
        )));
    };
    let stride = (last_t - WARMUP_BLOCKS + 1).div_ceil(MAX_FORECASTS);
    let scored = (WARMUP_BLOCKS..=last_t)
        .step_by(stride)
        .map(|t| score_at(history, t, cfg, variant))
        .collect::<Result<Vec<_>>>()?;

    let n = scored.len();
    let p50_error_pct = median_of(&scored, |s| s.p50_error_pct);
    let naive_error_pct = median_of(&scored, |s| s.naive_error_pct);
    let cost_error_bps = median_of(&scored, |s| s.cost_error_bps);
    let p90_coverage = scored.iter().filter(|s| s.covered).count() as f64 / n as f64;

    let gates = vec![
        gate(
            "beats 'gas stays the same'",
            p50_error_pct < naive_error_pct,
            format!("forecast {p50_error_pct:.2}% vs naive {naive_error_pct:.2}% median error"),
        ),
        gate(
            "p90 band is honest",
            (0.85..=0.95).contains(&p90_coverage),
            format!("{:.1}% of realised base fees were at or below p90 (ideal 90%)", p90_coverage * 100.0),
        ),
        gate(
            "cost forecast within 0.5 bps",
            cost_error_bps <= 0.5,
            format!("median cost error {cost_error_bps:.3} bps"),
        ),
    ];

    let bursts: Vec<&Scored> = scored.iter().filter(|s| s.burst).collect();
    Ok(GasEval {
        variant,
        persistence_error_pct: median_of(&scored, |s| s.persistence_error_pct),
        burst_n: bursts.len(),
        burst_p90_coverage: if bursts.is_empty() {
            f64::NAN
        } else {
            bursts.iter().filter(|s| s.covered).count() as f64 / bursts.len() as f64
        },
        outside_bounds: scored.iter().filter(|s| s.outside_bounds).count(),
        report: GasReport { n, p50_error_pct, naive_error_pct, p90_coverage, cost_error_bps, gates },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GWEI: u128 = 1_000_000_000;

    fn block(number: u64, base_fee_wei: u128, gas_used_ratio: f64) -> GasBlock {
        GasBlock { number, base_fee_wei, gas_used_ratio, tip_p50_wei: GWEI }
    }

    /// Builds a chain by applying the protocol rule to the given fullness sequence.
    fn chain_from_ratios(start_fee: u128, ratios: &[f64]) -> Vec<GasBlock> {
        let mut fee = start_fee;
        ratios
            .iter()
            .enumerate()
            .map(|(i, &r)| {
                let b = block(i as u64, fee, r);
                fee = next_base_fee(fee, r).clamp(GWEI, 2_000 * GWEI);
                b
            })
            .collect()
    }

    /// Fullness switches between 0.3 and 0.8 with 2% chance per block, plus +-0.1 noise.
    fn regime_ratios(n: usize, seed: u64) -> Vec<f64> {
        let mut rng = SplitMix64(seed);
        let unit = |rng: &mut SplitMix64| (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        let mut high = false;
        (0..n)
            .map(|_| {
                if unit(&mut rng) < 0.02 {
                    high = !high;
                }
                let mean = if high { 0.8 } else { 0.3 };
                (mean + (unit(&mut rng) - 0.5) * 0.2).clamp(0.0, 1.0)
            })
            .collect()
    }

    fn cfg(horizon_blocks: usize) -> GasConfig {
        GasConfig { horizon_blocks, gas_units: 150_000, eth_usd: 3000.0, notional_usd: 100_000.0, sims: 400, seed: 7 }
    }

    #[test]
    fn full_block_raises_by_one_eighth() {
        assert_eq!(next_base_fee(1_000_000_000, 1.0), 1_125_000_000);
    }

    #[test]
    fn empty_block_cuts_by_one_eighth() {
        assert_eq!(next_base_fee(1_000_000_000, 0.0), 875_000_000);
    }

    #[test]
    fn target_block_leaves_fee_unchanged() {
        assert_eq!(next_base_fee(30 * GWEI, 0.5), 30 * GWEI);
    }

    #[test]
    fn hand_computed_partial_blocks() {
        // 75% full: delta = 1000 * 0.25/0.5 / 8 = 62.5 -> 62 (integer floor)
        assert_eq!(next_base_fee(1000, 0.75), 1062);
        // 25% full: cut = 1000 * 0.25/0.5 / 8 = 62.5 -> 62
        assert_eq!(next_base_fee(1000, 0.25), 938);
        // 60% full on 100 gwei: 100e9 * 0.1/0.5 / 8 = 2.5e9
        assert_eq!(next_base_fee(100 * GWEI, 0.6), 102_500_000_000);
    }

    #[test]
    fn increase_is_at_least_one_wei() {
        assert_eq!(next_base_fee(7, 0.51), 8);
        assert_eq!(next_base_fee(0, 1.0), 1);
    }

    #[test]
    fn never_below_zero() {
        assert_eq!(next_base_fee(0, 0.0), 0);
        assert_eq!(next_base_fee(1, 0.0), 1);
        assert_eq!(next_base_fee(7, 0.0), 7 - 7 / 8);
    }

    #[test]
    fn out_of_range_ratio_is_clamped() {
        assert_eq!(next_base_fee(1000, 2.0), next_base_fee(1000, 1.0));
        assert_eq!(next_base_fee(1000, -1.0), next_base_fee(1000, 0.0));
        assert_eq!(next_base_fee(1000, f64::NAN), 1000);
    }

    #[test]
    fn gas_cost_hand_example() {
        // 21000 gas * 30 gwei = 0.00063 ETH = 1.89 USD at 3000 -> 1.89 bps of 10,000 USD
        let bps = gas_cost_bps(21_000, 30 * GWEI, 3000.0, 10_000.0);
        assert!((bps - 1.89).abs() < 1e-9, "{bps}");
        let small = gas_cost_bps(21_000, 30 * GWEI, 3000.0, 1_000.0);
        assert!((small - 18.9).abs() < 1e-9, "{small}");
    }

    #[test]
    fn gas_cost_guards_bad_notional() {
        assert_eq!(gas_cost_bps(21_000, 30 * GWEI, 3000.0, 0.0), 0.0);
        assert_eq!(gas_cost_bps(21_000, 30 * GWEI, 3000.0, -5.0), 0.0);
    }

    #[test]
    fn horizon_one_is_exact() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(300, 1));
        let newest = history.last().unwrap();
        let exact = wei_to_gwei(next_base_fee(newest.base_fee_wei, newest.gas_used_ratio));
        let f = forecast_base_fee(&history, 1, 200, 5).unwrap();
        assert_eq!((f.p50_gwei, f.p90_gwei, f.p99_gwei), (exact, exact, exact));
    }

    #[test]
    fn forecast_is_deterministic_per_seed() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(800, 2));
        let a = forecast_base_fee(&history, 12, 500, 42).unwrap();
        let b = forecast_base_fee(&history, 12, 500, 42).unwrap();
        let c = forecast_base_fee(&history, 12, 500, 43).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.p50_gwei <= a.p90_gwei && a.p90_gwei <= a.p99_gwei);
    }

    #[test]
    fn forecast_rejects_bad_input() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(50, 3));
        assert!(forecast_base_fee(&[], 5, 100, 1).is_err());
        assert!(forecast_base_fee(&history, 0, 100, 1).is_err());
        assert!(forecast_base_fee(&history, 5, 0, 1).is_err());
    }

    #[test]
    fn short_history_still_forecasts() {
        let history = chain_from_ratios(20 * GWEI, &[0.5, 0.9, 0.4]);
        assert!(forecast_base_fee(&history, 20, 100, 1).is_ok());
    }

    #[test]
    fn quote_addon_rising_vs_flat() {
        let flat = chain_from_ratios(30 * GWEI, &vec![0.5; 200]);
        let hot = chain_from_ratios(30 * GWEI, &vec![0.95; 200]);
        let calm = quote_addon(&flat, 10, 150_000, 3000.0, 100_000.0).unwrap();
        let busy = quote_addon(&hot, 10, 150_000, 3000.0, 100_000.0).unwrap();
        assert!(!calm.rising);
        assert!((calm.addon_bps - calm.gas_bps_now).abs() < 1e-9);
        assert!(busy.rising);
        assert!(busy.gas_bps_p90 > busy.gas_bps_now);
        assert!(busy.addon_bps > busy.gas_bps_p90);
        assert!(busy.addon_bps >= 0.0 && calm.addon_bps >= 0.0);
    }

    #[test]
    fn quote_addon_rejects_bad_input() {
        let history = chain_from_ratios(30 * GWEI, &vec![0.5; 100]);
        assert!(quote_addon(&[], 5, 21_000, 3000.0, 10_000.0).is_err());
        assert!(quote_addon(&history, 0, 21_000, 3000.0, 10_000.0).is_err());
        assert!(quote_addon(&history, 5, 21_000, 3000.0, 0.0).is_err());
        assert!(quote_addon(&history, 5, 21_000, -1.0, 10_000.0).is_err());
    }

    #[test]
    fn evaluate_rejects_bad_input() {
        let short = chain_from_ratios(30 * GWEI, &vec![0.5; 400]);
        assert!(evaluate(&short, &cfg(5)).is_err());
        let long = chain_from_ratios(30 * GWEI, &vec![0.5; 900]);
        assert!(evaluate(&long, &cfg(0)).is_err());
        assert!(evaluate(&long, &GasConfig { sims: 0, ..cfg(5) }).is_err());
        assert!(evaluate(&long, &GasConfig { notional_usd: 0.0, ..cfg(5) }).is_err());
    }

    #[test]
    fn evaluate_horizon_one_is_exact() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(1500, 4));
        let r = evaluate(&history, &cfg(1)).unwrap();
        // The generator clamps the fee into [1, 2000] gwei, which the protocol would not, so a
        // handful of clamped blocks can differ; everything else must be exact.
        assert!(r.p50_error_pct < 1e-6, "{}", r.p50_error_pct);
        assert!(r.p90_coverage >= 0.99, "{}", r.p90_coverage);
        assert!(r.cost_error_bps < 1e-6);
    }

    #[test]
    fn synthetic_regime_p90_coverage_is_honest() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(5000, 11));
        let r = evaluate(&history, &cfg(5)).unwrap();
        eprintln!(
            "n={} p50_err={:.2}% naive_err={:.2}% coverage={:.3} cost_err={:.4}bps",
            r.n, r.p50_error_pct, r.naive_error_pct, r.p90_coverage, r.cost_error_bps
        );
        assert!(r.n > 1000);
        assert!((0.80..=0.97).contains(&r.p90_coverage), "coverage {}", r.p90_coverage);
        assert!(r.p50_error_pct < r.naive_error_pct);
        assert_eq!(r.gates.len(), 3);
    }

    #[test]
    fn evaluate_caps_forecast_count() {
        let history = chain_from_ratios(20 * GWEI, &regime_ratios(9000, 5));
        let r = evaluate(&history, &GasConfig { sims: 50, ..cfg(2) }).unwrap();
        assert!(r.n <= MAX_FORECASTS && r.n > 1500, "{}", r.n);
    }
}
