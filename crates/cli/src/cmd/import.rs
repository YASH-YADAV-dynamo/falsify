use std::path::PathBuf;

use clap::Args as ClapArgs;
use falsify_llm::{Router, import_idea};

use crate::error::{CliError, Res};
use crate::mascot::{self, Mood};
use crate::{repo, style, ui};

#[derive(ClapArgs)]
pub struct Args {
    /// Markdown file describing the idea (format: crates/strategies/templates/idea.md)
    file: PathBuf,
    /// Strategy name (default: the file name)
    #[arg(long)]
    name: Option<String>,
}

pub fn run(a: Args) -> Res<()> {
    let idea = std::fs::read_to_string(&a.file).map_err(|e| {
        CliError::new(format!("could not read {}: {e}", a.file.display()))
            .hint("write the idea as markdown, see crates/strategies/templates/idea.md")
    })?;
    let stem = a.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = repo::sanitize_name(a.name.as_deref().unwrap_or(&stem))?;
    let root = repo::repo_root()?;
    let path = repo::strategy_path(&root, &name);
    repo::ensure_free(&path)?;

    let mut router = Router::from_env()?;
    let spin = mascot::thinking("asking the AI to write the strategy");
    let reply = import_idea(&mut router, &idea, repo::STRATEGY_TEMPLATE);
    spin.finish();
    let reply = reply?;
    repo::write_new(&path, &reply.text)?;

    println!("{} {}   (written by {})", style::good("wrote"), path.display(), reply.provider);
    for (provider, why) in &reply.skipped {
        println!("{}", ui::dim(&format!("skipped {provider}: {why}")));
    }
    if !reply.text.contains("pub const INFO") {
        println!("{} the file has no `pub const INFO`, so it will not build until you fix it", style::warn("warning:"));
    }
    let registered = repo::declared_name(&reply.text).unwrap_or_else(|| name.clone());
    println!();
    mascot::say(Mood::Worried, "Read the code before you trust it: generated strategies can be wrong or peek at the future.");
    println!();
    ui::print_next(&format!("cargo build, then falsify backtest {registered} BTCUSDT"));
    Ok(())
}
