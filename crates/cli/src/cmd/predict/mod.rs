//! `falsify predict`: forecasts for market makers, brokers and exchanges.

mod desk;
mod feed;
mod gas;
mod holdout;
mod liq;
mod mark;
mod mark_views;
mod models;

use clap::{Args as ClapArgs, Subcommand};
use falsify_predict::Gate;

use crate::error::{CliError, Res};
use crate::ui;

#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Subcommand)]
enum Sub {
    /// Forecast the mark price a few bars ahead and test it on history
    Mark(mark::Args),
    /// Which positions get liquidated soon (from a CSV), or replay it on history
    Liq(liq::Args),
    /// Forecast the gas fee and the extra spread to quote for it
    Gas(gas::Args),
    /// One compact screen: mark forecast, nearest liquidations, gas add-on
    Desk(desk::Args),
    /// List the mark models (add your own: one file in crates/predict/src/models/)
    Models,
}

pub fn run(a: Args) -> Res<()> {
    match a.command {
        None => {
            guide();
            Ok(())
        }
        Some(Sub::Mark(a)) => mark::run(a),
        Some(Sub::Liq(a)) => liq::run(a),
        Some(Sub::Gas(a)) => gas::run(a),
        Some(Sub::Desk(a)) => desk::run(a),
        Some(Sub::Models) => {
            models::run();
            Ok(())
        }
    }
}

fn guide() {
    println!("falsify predict: forecasts for risk and hedging\n");
    for (cmd, what) in [
        ("falsify predict mark BTCUSDT", "mark price 5 bars ahead, tested on history"),
        ("falsify predict mark BTCUSDT --nowcast", "mark at +5 bars when your own index feed is ahead"),
        ("falsify predict models", "the mark models, and how to add yours"),
        ("falsify predict liq BTCUSDT --positions book.csv", "which positions liquidate soon"),
        ("falsify predict gas", "gas fee forecast and the spread add-on"),
        ("falsify predict desk BTCUSDT", "all of it on one screen"),
    ] {
        println!("  {}  {}", ui::pad_right(cmd, 50), ui::dim(what));
    }
}

fn check_positive(value: f64, flag: &str) -> Res<f64> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(CliError::new(format!("{flag} must be a number above 0")))
    }
}

/// The gates of a report as printable lines.
fn gate_lines(gates: &[Gate]) -> Vec<String> {
    let view: Vec<(&str, bool, &str)> = gates.iter().map(|g| (g.name.as_str(), g.pass, g.detail.as_str())).collect();
    ui::gates_block(&view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_numbers_only() {
        assert_eq!(check_positive(5.0, "--tol-bps").unwrap(), 5.0);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(check_positive(bad, "--tol-bps").unwrap_err().message.contains("--tol-bps"));
        }
    }

    #[test]
    fn gates_print_in_order() {
        let gates = [
            Gate { name: "beats naive baseline".into(), pass: true, detail: String::new() },
            Gate { name: "within tolerance in high vol".into(), pass: false, detail: "81.5%".into() },
        ];
        assert_eq!(
            gate_lines(&gates),
            vec!["gates  ok  beats naive baseline", "       x   within tolerance in high vol  81.5%"]
        );
    }
}
