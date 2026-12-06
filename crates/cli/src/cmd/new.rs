use clap::Args as ClapArgs;

use crate::error::Res;
use crate::mascot::{self, Mood};
use crate::{repo, style, ui};

#[derive(ClapArgs)]
pub struct Args {
    /// Name for the new strategy, e.g. rsi_dip
    name: String,
}

pub fn run(a: Args) -> Res<()> {
    let name = repo::sanitize_name(&a.name)?;
    let root = repo::repo_root()?;
    let path = repo::strategy_path(&root, &name);
    repo::ensure_free(&path)?;
    repo::write_new(&path, &repo::fill_template(repo::STRATEGY_TEMPLATE, &name))?;

    println!("{} {}", style::good("created"), path.display());
    println!("{}", ui::dim("rebuild after editing (cargo run does it); the strategy registers itself"));
    println!();
    mascot::react(Mood::Happy, "A fresh idea to break. Go on, write it down.");
    ui::print_next(&format!("edit it, then falsify backtest {name} BTCUSDT"));
    Ok(())
}
