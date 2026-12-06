//! `falsify predict gas`: gas fee forecast and the extra spread to quote for it.

use clap::Args as ClapArgs;
use falsify_core::{Error, GasBlock, Interval};
use falsify_data::{EvmRpc, Store, ensure_gas};
use falsify_predict::gas::{self as model, GasConfig, GasEval, GasForecast, GasReport, GasVariant, QuoteAddon, QuoteRule, RuleQuote};

use super::{check_positive, gate_lines};
use crate::error::{CliError, Res};
use crate::range::{DAY_MS, now_ms};
use crate::ui::{self, Align};
use crate::fetch;

const SECONDS_PER_BLOCK: usize = 12;
const FORECAST_SIMS: usize = 2_000;
const EVAL_SIMS: usize = 200;
const SEED: u64 = 7;

#[derive(ClapArgs)]
pub struct Args {
    /// Chain name in the local cache
    #[arg(long, default_value = "ethereum")]
    chain: String,
    /// How many blocks ahead to forecast (12 s each on Ethereum)
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=1_000))]
    horizon: u32,
    /// Gas the transaction uses (150,000 is a typical swap)
    #[arg(long, default_value_t = 150_000)]
    gas_units: u64,
    /// Trade size in USD, to turn gas into basis points
    #[arg(long, default_value_t = 10_000.0)]
    notional: f64,
    /// Recent blocks to learn from (cached after the first download)
    #[arg(long, default_value_t = 20_000, value_parser = clap::value_parser!(u64).range(500..=500_000))]
    blocks: u64,
    /// ETH price in USD (default: latest ETHUSDT 1h close from Bybit)
    #[arg(long)]
    eth_usd: Option<f64>,
}

pub fn run(a: Args) -> Res<()> {
    let notional = check_positive(a.notional, "--notional")?;
    let eth_override = a.eth_usd.map(|p| check_positive(p, "--eth-usd")).transpose()?;
    let chain = a.chain.trim().to_ascii_lowercase();
    let horizon = a.horizon as usize;

    let mut store = Store::open_default()?;
    let history = load_blocks(&mut store, &chain, a.blocks)?;
    let eth_usd = eth_price(&mut store, eth_override)?;
    let forecast = model::forecast_base_fee(&history, horizon, FORECAST_SIMS, SEED)?;
    let addon = model::quote_addon(&history, horizon, a.gas_units, eth_usd, notional)?;
    let cfg = GasConfig { horizon_blocks: horizon, gas_units: a.gas_units, eth_usd, notional_usd: notional, sims: EVAL_SIMS, seed: SEED };
    let evals = GasVariant::ALL.iter().map(|&v| model::evaluate_detailed(&history, &cfg, v)).collect::<Result<Vec<_>, _>>()?;
    let report = evals
        .iter()
        .find(|e| e.variant == GasVariant::Bootstrap)
        .map(|e| e.report.clone())
        .ok_or_else(|| CliError::new("the bootstrap evaluation is missing"))?;
    let bounds = model::protocol_bounds(&history, horizon)?;
    let rule = model::quote_rule(&history, horizon, a.gas_units, eth_usd, notional, &QuoteRule::default())?;

    let view = View {
        chain: &chain,
        horizon,
        gas_units: a.gas_units,
        notional,
        eth_usd,
        now_gwei: base_fee_gwei(&history),
        forecast: &forecast,
        addon: &addon,
        report: &report,
    };
    for line in lines(&view) {
        println!("{line}");
    }
    for line in extra_lines(horizon, bounds, &rule, &evals) {
        println!("{line}");
    }
    println!();
    ui::print_next("falsify predict desk BTCUSDT");
    Ok(())
}

/// Reads the RPC from the environment, downloads missing blocks (bar only when downloading).
pub fn load_blocks(store: &mut Store, chain: &str, blocks: u64) -> Res<Vec<GasBlock>> {
    let rpc = EvmRpc::from_env().map_err(rpc_error)?;
    fetch::with_bar(&format!("downloading {chain} blocks"), "blocks", |on_progress| ensure_gas(store, &rpc, chain, blocks, on_progress))?;
    let history = store.gas_blocks(chain, blocks)?;
    if history.is_empty() {
        return Err(CliError::new(format!("no {chain} blocks cached")).hint("check EVM_RPC_URL and --chain"));
    }
    Ok(history)
}

pub fn rpc_error(e: Error) -> CliError {
    match e {
        Error::Config(_) => CliError::new("EVM_RPC_URL is not set")
            .hint("copy .env.example to .env and set it, e.g. EVM_RPC_URL=https://ethereum-rpc.publicnode.com"),
        other => other.into(),
    }
}

/// The ETH price given by the user, else the newest ETHUSDT 1h close.
pub fn eth_price(store: &mut Store, given: Option<f64>) -> Res<f64> {
    if let Some(price) = given {
        return Ok(price);
    }
    let to = now_ms();
    let from = to - 3 * DAY_MS;
    fetch::ensure_range(store, "ETHUSDT", Interval::H1, from, to)?;
    store
        .candles("ETHUSDT", Interval::H1, from, to)?
        .last()
        .map(|c| c.close_f64())
        .filter(|p| p.is_finite() && *p > 0.0)
        .ok_or_else(|| CliError::new("could not find an ETH price").hint("pass it yourself, e.g. --eth-usd 3500"))
}

pub fn base_fee_gwei(history: &[GasBlock]) -> f64 {
    history.last().map_or(f64::NAN, |b| b.base_fee_wei as f64 / 1e9)
}

struct View<'a> {
    chain: &'a str,
    horizon: usize,
    gas_units: u64,
    notional: f64,
    eth_usd: f64,
    now_gwei: f64,
    forecast: &'a GasForecast,
    addon: &'a QuoteAddon,
    report: &'a GasReport,
}

fn lines(v: &View) -> Vec<String> {
    let (f, a, r) = (v.forecast, v.addon, v.report);
    let mut out = vec![
        format!(
            "gas forecast  {}   +{} blocks (~{} s)   {} gas on ${}   ETH ${}",
            v.chain,
            v.horizon,
            v.horizon * SECONDS_PER_BLOCK,
            ui::count(v.gas_units as usize),
            ui::money(v.notional).trim_end_matches(".00"),
            ui::money(v.eth_usd)
        ),
        String::new(),
    ];
    let rising = if a.rising { "rising" } else { "not rising" };
    let rows = vec![
        vec!["base fee now".to_string(), format!("{} gwei   {rising}", ui::num(v.now_gwei, 1))],
        vec![
            format!("in {} blocks", v.horizon),
            format!("p50 {}   p90 {}   p99 {} gwei", ui::num(f.p50_gwei, 1), ui::num(f.p90_gwei, 1), ui::num(f.p99_gwei, 1)),
        ],
        vec!["cost".to_string(), format!("{} bps now   {} bps at p90", ui::num(a.gas_bps_now, 2), ui::num(a.gas_bps_p90, 2))],
    ];
    out.extend(ui::grid(&rows, &[Align::Left, Align::Left], 3).into_iter().map(|l| format!("  {l}")));
    out.push(String::new());
    out.push(format!("  price in {} bps of gas in total (p90 cost, plus a premium while rising)", ui::num(a.addon_bps, 1)));
    out.push(String::new());
    out.push(format!(
        "  walk-forward   {} blocks   p50 error {}% vs naive {}%   p90 coverage {}",
        ui::count(r.n),
        ui::num(r.p50_error_pct, 1),
        ui::num(r.naive_error_pct, 1),
        ui::share(r.p90_coverage)
    ));
    out.extend(gate_lines(&r.gates).into_iter().map(|l| format!("  {l}")));
    out
}

fn gwei(wei: u128) -> String {
    ui::num(wei as f64 / 1e9, 3)
}

/// Protocol bounds, the dead-band quote rule, and every reference variant against persistence.
fn extra_lines(horizon: usize, (next, low, high): (u128, u128, u128), rule: &RuleQuote, evals: &[GasEval]) -> Vec<String> {
    let mut out = vec![
        String::new(),
        format!(
            "  next block {} gwei (exact)   protocol range in {horizon} blocks [{}, {}] gwei: no forecast can leave it",
            gwei(next),
            gwei(low),
            gwei(high)
        ),
        format!(
            "  quote rule (p75, dead band {} bps, hold {horizon} blocks): add {} bps over the next-block cost   range [{}, {}] at p50..p90   cap {} bps",
            ui::num(rule.dead_band_bps, 2),
            ui::num(rule.addon_bps, 2),
            ui::num(rule.range_bps.0, 2),
            ui::num(rule.range_bps.1, 2),
            ui::num(rule.cap_bps, 2)
        ),
        String::new(),
    ];
    let mut cells = vec![["variant", "median error", "p90 coverage", "in bursts", "burst forecasts"].map(|h| ui::dim(h)).to_vec()];
    for e in evals {
        cells.push(vec![
            e.variant.label().to_string(),
            format!("{}%", ui::num(e.report.p50_error_pct, 2)),
            ui::share(e.report.p90_coverage),
            ui::share(e.burst_p90_coverage),
            ui::count(e.burst_n),
        ]);
    }
    let aligns = [Align::Left, Align::Right, Align::Right, Align::Right, Align::Right];
    out.extend(ui::grid(&cells, &aligns, 3).into_iter().map(|l| format!("  {l}")));
    out.push(format!(
        "  {}",
        ui::dim("bursts: last 10 blocks > 75% full. Fullness is cached as gasUsed/gasLimit rounded to 1e-6, so a forecast can be off by ~1e-7; the tip is its recent median.")
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_predict::Gate;

    fn block(n: u64, wei: u128) -> GasBlock {
        GasBlock { number: n, base_fee_wei: wei, gas_used_ratio: 0.5, tip_p50_wei: 1 }
    }

    #[test]
    fn missing_rpc_is_one_friendly_line_with_the_fix() {
        let e = rpc_error(Error::Config("EVM_RPC_URL is not set".into()));
        assert_eq!(e.message, "EVM_RPC_URL is not set");
        assert!(e.hint.unwrap().contains("ethereum-rpc.publicnode.com"));
        assert!(rpc_error(Error::Http("down".into())).message.contains("down"));
    }

    #[test]
    fn base_fee_is_in_gwei() {
        assert_eq!(base_fee_gwei(&[block(1, 1), block(2, 12_300_000_000)]), 12.3);
        assert!(base_fee_gwei(&[]).is_nan());
    }

    #[test]
    fn report_has_the_numbers_a_desk_needs() {
        let f = GasForecast { horizon_blocks: 5, p50_gwei: 12.9, p90_gwei: 14.1, p99_gwei: 16.8 };
        let a = QuoteAddon { gas_bps_now: 0.54, gas_bps_p90: 0.62, addon_bps: 0.7, rising: true };
        let r = GasReport {
            n: 20_000,
            p50_error_pct: 3.1,
            naive_error_pct: 4.8,
            p90_coverage: 0.897,
            cost_error_bps: 0.05,
            gates: vec![Gate { name: "beats naive".into(), pass: true, detail: String::new() }],
        };
        let v = View { chain: "ethereum", horizon: 5, gas_units: 150_000, notional: 10_000.0, eth_usd: 3412.0, now_gwei: 12.3, forecast: &f, addon: &a, report: &r };
        let out = lines(&v);
        assert_eq!(out[0], "gas forecast  ethereum   +5 blocks (~60 s)   150,000 gas on $10,000   ETH $3,412.00");
        assert_eq!(out[2], "  base fee now   12.3 gwei   rising");
        assert_eq!(out[3], "  in 5 blocks    p50 12.9   p90 14.1   p99 16.8 gwei");
        assert_eq!(out[4], "  cost           0.54 bps now   0.62 bps at p90");
        assert_eq!(out[6], "  price in 0.7 bps of gas in total (p90 cost, plus a premium while rising)");
        assert_eq!(out[8], "  walk-forward   20,000 blocks   p50 error 3.1% vs naive 4.8%   p90 coverage 89.7%");
        assert_eq!(out[9], "  gates  ok  beats naive");
    }

    #[test]
    fn extra_lines_show_bounds_rule_and_variants() {
        let rule = RuleQuote { c0_bps: 0.5, raw_bps: 0.3, range_bps: (0.1, 0.6), cap_bps: 2.0, dead_band_bps: 0.25, addon_bps: 0.3 };
        let report = GasReport { n: 10, p50_error_pct: 1.5, naive_error_pct: 2.0, p90_coverage: 0.9, cost_error_bps: 0.1, gates: vec![] };
        let eval = GasEval { variant: GasVariant::Persistence, report, persistence_error_pct: 1.5, burst_n: 3, burst_p90_coverage: 0.5, outside_bounds: 0 };
        let out = extra_lines(5, (1_000_000_000, 875_000_000, 1_125_000_000), &rule, &[eval]);
        assert!(out[1].contains("1.000 gwei (exact)") && out[1].contains("[0.875, 1.125]"));
        assert!(out[2].contains("add 0.30 bps") && out[2].contains("range [0.10, 0.60]") && out[2].contains("cap 2.00 bps"));
        assert!(out.iter().any(|l| l.contains("persistence") && l.contains("1.50%") && l.contains("50.0%")));
    }
}
