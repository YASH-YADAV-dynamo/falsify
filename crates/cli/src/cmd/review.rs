use clap::Args as ClapArgs;
use falsify_core::Interval;
use falsify_data::Store;
use falsify_llm::{Router, review};

use crate::error::{CliError, Res};
use crate::range::{SpanArgs, fmt_date, now_ms};
use crate::run::{Outcome, Setup, execute, find_strategy};
use crate::mascot;
use crate::{repo, style, ui};

#[derive(ClapArgs)]
pub struct Args {
    /// Strategy name (see: falsify strategies)
    strategy: String,
    /// Symbol for the quick backtest the AI gets to see
    #[arg(default_value = "BTCUSDT")]
    symbol: String,
}

pub fn run(a: Args) -> Res<()> {
    let info = find_strategy(&a.strategy)?;
    let symbol = repo::normalize_symbol(&a.symbol)?;
    let root = repo::repo_root()?;
    let file = repo::find_strategy_file(&repo::strategies_dir(&root), info.name).ok_or_else(|| {
        CliError::new(format!("could not find the source file for {}", info.name)).hint("strategy files live in crates/strategies/src")
    })?;
    let source = std::fs::read_to_string(&file)?;
    let mut router = Router::from_env()?;

    let (from, to) = SpanArgs::default().resolve(now_ms())?;
    // This quick run is journaled like any other, with the strategy's default parameters.
    // It only adds a trial if those defaults were never run in-sample before, and it never
    // touches the holdout (it uses, or pins, the same sealed boundary as `backtest`).
    let setup = Setup::new(info, &symbol, Interval::H1, from, to);
    let spin = mascot::thinking("running a quick backtest, then asking the AI");
    let summary = match Store::open_default().map_err(Into::into).and_then(|mut store| execute(&mut store, &setup)) {
        Ok(out) => summary_text(&setup, &out),
        Err(e) => format!("No backtest results available ({}).", e.message),
    };

    spin.set_message("asking the AI to critique it");
    let reply = review(&mut router, &source, &summary);
    spin.finish();
    let reply = reply?;
    println!("{}\n", style::header(&format!("review: {} on {symbol}", info.name)));
    println!("{}\n", reply.text.trim());
    println!("{}", ui::dim(&format!("answered by {}", reply.provider)));
    for (provider, why) in &reply.skipped {
        println!("{}", ui::dim(&format!("skipped {provider}: {why}")));
    }
    println!();
    ui::print_next(&format!("falsify backtest {} {symbol} --learn", info.name));
    Ok(())
}

/// Six short lines: what was run and what came out.
pub fn summary_text(s: &Setup, o: &Outcome) -> String {
    let m = &o.metrics;
    let notes: Vec<&str> = o.notes.iter().map(|n| n.title.as_str()).collect();
    [
        format!(
            "{} on {} {}, {} to {}, in-sample only ({} candles, holdout sealed)",
            s.info.name,
            s.symbol,
            s.interval,
            fmt_date(o.first_ms),
            fmt_date(o.last_ms),
            ui::count(o.tested_len)
        ),
        format!("params: {}; fee {} bps, slippage {} bps, leverage x{}", ui::params_line(&s.params), s.cfg.fee_bps, s.cfg.slippage_bps, s.cfg.leverage),
        format!(
            "return {} vs buy and hold {}; max drawdown {}; exposure {}",
            ui::pct(m.total_return),
            ui::pct(o.bench_return),
            ui::pct(-m.max_drawdown.abs()),
            ui::pct0(m.exposure)
        ),
        format!("sharpe {}; deflated sharpe {} after {} trials", ui::num(m.sharpe, 2), ui::num(m.deflated_sharpe, 2), o.trials),
        format!("{} trades; win rate {}; profit factor {}", m.n_trades, ui::pct0(m.win_rate), ui::num(m.profit_factor, 1)),
        format!("notes: {}", if notes.is_empty() { "none".to_string() } else { notes.join("; ") }),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use falsify_core::{BacktestResult, Decimal, Metrics, Note, Severity};

    #[test]
    fn summary_has_six_lines() {
        let info = falsify_strategies::all()[0];
        let setup = Setup::new(info, "BTCUSDT", Interval::H1, 0, 1);
        let out = Outcome {
            result: BacktestResult {
                trades: vec![],
                equity: vec![],
                daily_returns: vec![],
                fees_paid: Decimal::ZERO,
                bars: 0,
                bars_in_market: 0,
            },
            metrics: Metrics { total_return: 0.342, sharpe: 1.21, ..Metrics::default() },
            bench_return: 0.18,
            notes: vec![Note { severity: Severity::Warn, title: "Few trials".into(), why: String::new(), fix: String::new() }],
            trials: 4,
            first_ms: 0,
            last_ms: 0,
            tested_len: 7008,
            holdout_len: 1752,
            holdout_start_ms: None,
            previous_looks: 0,
        };
        let text = summary_text(&setup, &out);
        assert_eq!(text.lines().count(), 6);
        assert!(text.contains("return +34.2% vs buy and hold +18.0%"));
        assert!(text.ends_with("notes: Few trials"));
        assert!(text.contains("7,008 candles"));
    }
}
