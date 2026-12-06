//! `falsify predict desk`: mark forecast, nearest liquidations and the gas add-on on one screen.
//! Each part fails on its own: a broken part prints one dim line and the rest still prints.

use std::path::PathBuf;

use clap::Args as ClapArgs;
use falsify_core::{Decimal, Interval, Side};
use falsify_data::Store;
use falsify_predict::gas as gas_model;
use falsify_predict::liq::{self as model, Position};
use falsify_predict::mark::MarkForecast;

use super::feed::{Feed, fit_forecast, mark_config, recent_span};
use super::gas::{eth_price, load_blocks};
use super::liq::{Row, book_rows, by_distance, read_positions, table};
use crate::error::{CliError, Res};
use crate::range::now_ms;
use crate::ui;
use crate::repo;

const NEAREST: usize = 5;
const GAS_CHAIN: &str = "ethereum";
const GAS_BLOCKS: u64 = 3_000;
const GAS_HORIZON: usize = 5;
const GAS_UNITS: u64 = 150_000;
const GAS_NOTIONAL: f64 = 10_000.0;
const LEVEL_MOVES: [[i32; 3]; 2] = [[-300, -100, -50], [50, 100, 300]];

#[derive(ClapArgs)]
pub struct Args {
    /// Bybit symbol, e.g. BTCUSDT
    symbol: String,
    /// CSV of open positions (see: falsify predict liq --sample-csv)
    #[arg(long, value_name = "FILE.csv")]
    positions: Option<PathBuf>,
    /// Candle length: 1m, 5m, 15m, 1h
    #[arg(long, default_value = "1m")]
    interval: Interval,
    /// How many candles ahead to forecast
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    horizon: u32,
    /// Closing fee the venue reserves in the liquidation price, in basis points
    #[arg(long, default_value = "5.5")]
    fee_bps: Decimal,
    /// Leave the gas line out (it is shown when EVM_RPC_URL is set)
    #[arg(long)]
    no_gas: bool,
    /// Days of recent history to fit the model on
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(2..=365))]
    days: u32,
}

pub fn run(a: Args) -> Res<()> {
    let symbol = repo::normalize_symbol(&a.symbol)?;
    let mut store = Store::open_default()?;

    println!("desk  {symbol} {}   +{} bars\n", a.interval, a.horizon);
    let fc = match mark_section(&mut store, &a, &symbol) {
        Ok((lines, fc)) => {
            print_lines(&lines);
            Some(fc)
        }
        Err(e) => {
            println!("{}", reason("mark", &e));
            None
        }
    };
    match &fc {
        Some(fc) => print_part("liquidations", liq_section(&a, fc)),
        None => println!("{}", ui::dim("liquidations: needs the mark forecast")),
    }
    if !a.no_gas {
        print_part("gas", gas_section(&mut store));
    }
    println!();
    ui::print_next(&format!("falsify predict mark {symbol}"));
    Ok(())
}

fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

fn print_part(label: &str, part: Res<Vec<String>>) {
    match part {
        Ok(lines) => print_lines(&lines),
        Err(e) => println!("{}", reason(label, &e)),
    }
}

fn reason(label: &str, e: &CliError) -> String {
    ui::dim(&format!("{label}: {}", e.message))
}

fn mark_section(store: &mut Store, a: &Args, symbol: &str) -> Res<(Vec<String>, MarkForecast)> {
    let (from, to) = recent_span(now_ms(), a.days);
    let feed = Feed::load(store, symbol, a.interval, from, to)?;
    let fc = fit_forecast(&feed, &mark_config(a.interval, a.horizon as usize, 5.0, None))?;
    Ok((vec![mark_line(&fc)], fc))
}

fn mark_line(fc: &MarkForecast) -> String {
    format!(
        "  mark   {} now   {} in {} bars   +/- {} bps at 90%",
        ui::price_dec(&fc.mark_now),
        ui::price_dec(&fc.point),
        fc.horizon_bars,
        ui::num(fc.p90_band_bps, 1)
    )
}

fn liq_section(a: &Args, fc: &MarkForecast) -> Res<Vec<String>> {
    let (positions, heading) = match &a.positions {
        Some(path) => {
            let positions = read_positions(path)?;
            let heading = format!("nearest {} of {} positions in {}", NEAREST, ui::count(positions.len()), path.display());
            (positions, heading)
        }
        None => (typical_positions(fc.mark_now), "a typical 10x long and short opened at the mark (no --positions file)".to_string()),
    };
    let rows = book_rows(model::forecast(&positions, fc, a.fee_bps)?, &positions);
    let nearest: Vec<&Row> = by_distance(&rows).into_iter().take(NEAREST).collect();

    let mut out = vec![format!("  liquidations   {}", ui::dim(&heading))];
    out.extend(table(&nearest).into_iter().map(|l| format!("    {l}")));
    if a.positions.is_none() {
        out.extend(level_lines(fc.mark_now).into_iter().map(|l| format!("  {l}")));
    }
    Ok(out)
}

fn gas_section(store: &mut Store) -> Res<Vec<String>> {
    if !std::env::var("EVM_RPC_URL").is_ok_and(|v| !v.trim().is_empty()) {
        return Ok(vec![ui::dim("gas: set EVM_RPC_URL for the gas add-on (see .env.example)")]);
    }
    let history = load_blocks(store, GAS_CHAIN, GAS_BLOCKS)?;
    let eth_usd = eth_price(store, None)?;
    let q = gas_model::quote_addon(&history, GAS_HORIZON, GAS_UNITS, eth_usd, GAS_NOTIONAL)?;
    let trend = if q.rising { ", rising" } else { "" };
    Ok(vec![format!(
        "  gas   add {} bps to the quoted spread   {}",
        ui::num(q.addon_bps, 1),
        ui::dim(&format!("({} bps at p90 in {GAS_HORIZON} blocks{trend})", ui::num(q.gas_bps_p90, 2)))
    )])
}

/// A 10x long and a 10x short opened right at the mark, standing in for "a typical position".
fn typical_positions(mark: Decimal) -> Vec<Position> {
    [("10x long", Side::Long), ("10x short", Side::Short)]
        .into_iter()
        .map(|(id, side)| Position {
            id: id.to_string(),
            side,
            entry: mark,
            qty: Decimal::ONE,
            leverage: Decimal::from(10),
            mmr: Decimal::new(5, 3),
        })
        .collect()
}

/// The mark price after each move: `mark * (1 + bps / 10,000)`.
fn price_after(mark: Decimal, move_bps: i32) -> Decimal {
    mark * (Decimal::ONE + Decimal::from(move_bps) / Decimal::from(10_000))
}

fn level_lines(mark: Decimal) -> Vec<String> {
    LEVEL_MOVES
        .iter()
        .map(|moves| {
            let label: Vec<String> = moves.iter().map(|m| format!("{m:+}")).collect();
            let prices: Vec<String> = moves.iter().map(|m| ui::price_dec(&price_after(mark, *m))).collect();
            format!("{} {}   {}", ui::dim("price at"), label.join(" / ") + " bps", prices.join("   "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn price_moves_are_exact_decimals() {
        assert_eq!(price_after(d("65000"), -100), d("64350"));
        assert_eq!(price_after(d("65000"), 300), d("66950"));
        assert_eq!(price_after(d("65000"), 0), d("65000"));
    }

    #[test]
    fn levels_show_three_prices_per_side() {
        let lines = level_lines(d("65000"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "price at -300 / -100 / -50 bps   63,050.00   64,350.00   64,675.00");
        assert_eq!(lines[1], "price at +50 / +100 / +300 bps   65,325.00   65,650.00   66,950.00");
    }

    #[test]
    fn typical_book_is_one_long_and_one_short_at_the_mark() {
        let book = typical_positions(d("65000"));
        assert_eq!(book.len(), 2);
        assert_eq!((book[0].side, book[1].side), (Side::Long, Side::Short));
        assert!(book.iter().all(|p| p.entry == d("65000") && p.leverage == Decimal::from(10)));
    }

    #[test]
    fn mark_line_reads_in_one_row() {
        let fc = MarkForecast { mark_now: d("65012.4"), point: d("65019.1"), p90_band_bps: 4.2, p99_band_bps: 9.0, horizon_bars: 5 };
        assert_eq!(mark_line(&fc), "  mark   65,012.40 now   65,019.10 in 5 bars   +/- 4.2 bps at 90%");
    }

    #[test]
    fn a_failed_part_becomes_one_reason_line() {
        assert_eq!(reason("mark", &CliError::new("network: down")), "mark: network: down");
    }
}
