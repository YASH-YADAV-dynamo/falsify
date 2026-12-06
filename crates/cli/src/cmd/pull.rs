use clap::Args as ClapArgs;
use falsify_core::Interval;
use falsify_data::Store;

use crate::error::{CliError, Res};
use crate::range::{SpanArgs, fmt_date, now_ms};
use crate::mascot::{self, Mood};
use crate::{fetch, repo, style, ui};

#[derive(ClapArgs)]
pub struct Args {
    /// Bybit symbol, e.g. BTCUSDT
    symbol: String,
    /// Candle length: 1m, 5m, 15m, 1h, 4h, 1d
    #[arg(long, default_value = "1h")]
    interval: Interval,
    #[command(flatten)]
    span: SpanArgs,
}

pub fn run(a: Args) -> Res<()> {
    let symbol = repo::normalize_symbol(&a.symbol)?;
    let (from, to) = a.span.resolve(now_ms())?;
    let mut store = Store::open_default()?;
    let report = fetch::ensure_range(&mut store, &symbol, a.interval, from, to)?;
    let total = report.fetched + report.cached;
    if total == 0 {
        return Err(CliError::new(format!("Bybit returned no candles for {symbol} {}", a.interval))
            .hint("check the symbol (e.g. BTCUSDT) and the dates"));
    }
    println!("{}", style::header(&format!("{symbol} {}  {} -> {}", a.interval, fmt_date(from), fmt_date(to - 1))));
    println!(
        "{} candles   downloaded {}, from cache {}",
        style::accent(&ui::count(total)),
        ui::count(report.fetched),
        ui::count(report.cached),
    );
    println!();
    let (mood, line) = if report.fetched > 0 {
        (Mood::Happy, "Fresh candles, cached for good. They will not be downloaded twice.")
    } else {
        (Mood::Idle, "All of it was already cached. Nothing to download.")
    };
    mascot::react(mood, line);
    ui::print_next(&format!("falsify backtest {} {symbol}", super::example_strategy()));
    Ok(())
}
