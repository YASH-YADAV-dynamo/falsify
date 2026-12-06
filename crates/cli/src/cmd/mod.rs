mod backtest;
mod cache;
mod idea;
mod import;
mod init;
mod new;
mod predict;
mod pull;
mod review;
mod strategies;

use clap::{Parser, Subcommand};

use crate::error::Res;
use crate::{mascot, style, ui};

#[derive(Parser)]
#[command(name = "falsify", version, about = "Backtest crypto strategies honestly", disable_help_subcommand = true)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create the local database and show which AI providers are set up
    Init,
    /// Download candles from Bybit (cached, never downloaded twice)
    Pull(pull::Args),
    /// Backtest a strategy on in-sample data, with a sealed holdout
    Backtest(backtest::Args),
    /// List the available strategies
    Strategies,
    /// Create a new strategy file from the template
    New(new::Args),
    /// Talk through an idea with AI in your language and save it to ideas/
    Idea(idea::Args),
    /// Turn a written idea (markdown) into a strategy file with AI
    Import(import::Args),
    /// Ask AI to critique a strategy and its backtest
    Review(review::Args),
    /// Forecast mark price, liquidations and gas (for market makers and brokers)
    Predict(predict::Args),
    /// Show what candles are cached locally
    Cache,
}

pub fn run(cli: Cli) -> Res<()> {
    match cli.command {
        None => {
            guide();
            Ok(())
        }
        Some(Command::Init) => init::run(),
        Some(Command::Pull(a)) => pull::run(a),
        Some(Command::Backtest(a)) => backtest::run(a),
        Some(Command::Strategies) => strategies::run(),
        Some(Command::New(a)) => new::run(a),
        Some(Command::Idea(a)) => idea::run(a),
        Some(Command::Import(a)) => import::run(a),
        Some(Command::Review(a)) => review::run(a),
        Some(Command::Predict(a)) => predict::run(a),
        Some(Command::Cache) => cache::run(),
    }
}

fn guide() {
    mascot::banner();
    println!();
    let groups: [(&str, &[(&str, &str)]); 4] = [
        (
            "shape an idea",
            &[
                ("falsify idea", "talk it through in your language, a quant critiques it"),
                ("falsify import ideas/x.md", "AI writes a strategy from a saved idea"),
            ],
        ),
        (
            "start",
            &[
                ("falsify init", "set up the local database"),
                ("falsify pull BTCUSDT", "download candles (cached)"),
                ("falsify cache", "see what is stored locally"),
            ],
        ),
        (
            "test a strategy",
            &[
                ("falsify strategies", "list what you can test"),
                ("falsify backtest sma_cross BTCUSDT", "test one, holdout sealed"),
                ("falsify new my_idea", "start a strategy from the template"),
                ("falsify review sma_cross", "AI critique of a strategy"),
            ],
        ),
        (
            "predict",
            &[
                ("falsify predict gas", "gas forecast and quote add-on"),
                ("falsify predict mark BTCUSDT", "mark price forecast in bps"),
                ("falsify predict liq BTCUSDT --replay", "liquidation trigger replay"),
                ("falsify predict desk BTCUSDT", "all three on one screen"),
            ],
        ),
    ];
    for (title, rows) in groups {
        println!("{}", style::heading(title));
        for (cmd, what) in rows {
            println!("  {}  {}", ui::pad_right(&style::accent(cmd), 38), ui::dim(what));
        }
        println!();
    }
    println!("{}", ui::dim("any command: falsify <command> --help"));
}

/// A strategy name to use in "next:" hints.
pub fn example_strategy() -> &'static str {
    falsify_strategies::all().first().map(|s| s.name).unwrap_or("sma_cross")
}
