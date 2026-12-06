use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use clap::Args as ClapArgs;
use falsify_llm::{Msg, Router, idea_finalize, idea_step};

use crate::error::{CliError, Res};
use crate::mascot::{self, Mood};
use crate::{repo, style, ui};

const IDEAS_DIR: &str = "ideas";
const MAX_TURNS: usize = 30;
const SKIP: &str = "SKIP";

#[derive(ClapArgs)]
pub struct Args {
    /// File name for the saved idea (default: chosen from the conversation)
    name: Option<String>,
}

pub fn run(a: Args) -> Res<()> {
    let mut router = Router::from_env()?;
    mascot::say(Mood::Idle, "Tell me your idea in any language. I will critique it and ask follow-ups. skip = I decide that answer, save = write it, quit = leave.");
    println!();

    let mut msgs: Vec<Msg> = Vec::new();
    let mut ready = false;
    let stdin = io::stdin();
    for _ in 0..MAX_TURNS {
        let Some(line) = prompt(&stdin)? else { break };
        match line.to_lowercase().trim_start_matches('/') {
            "" => continue,
            "quit" | "exit" => return Ok(()),
            "save" if msgs.is_empty() => {
                println!("{}", ui::dim("say something about your idea first"));
                continue;
            }
            "save" => return save(&mut router, &msgs, a.name.as_deref()),
            "skip" if msgs.is_empty() => {
                println!("{}", ui::dim("tell me the idea first, then skip any question"));
                continue;
            }
            "skip" => msgs.push(Msg::user(SKIP)),
            _ => msgs.push(Msg::user(&line)),
        }
        let spin = mascot::thinking("thinking");
        let step = idea_step(&mut router, &msgs);
        spin.finish();
        let (reply, done) = step?;
        println!("\n{}\n", reply.text);
        msgs.push(Msg::assistant(&reply.text));
        if done && !ready {
            ready = true;
            println!("{}\n", ui::dim("type save to write it, or keep talking to change it"));
        }
    }
    if msgs.is_empty() {
        return Ok(());
    }
    save(&mut router, &msgs, a.name.as_deref())
}

fn prompt(stdin: &io::Stdin) -> Res<Option<String>> {
    print!("{} ", style::accent("you>"));
    io::stdout().flush()?;
    let mut line = String::new();
    if stdin.lock().read_line(&mut line)? == 0 {
        println!();
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

fn save(router: &mut Router, msgs: &[Msg], name: Option<&str>) -> Res<()> {
    let spin = mascot::thinking("writing your idea file");
    let reply = idea_finalize(router, msgs);
    spin.finish();
    let reply = reply?;

    let name = repo::sanitize_name(name.map(str::to_string).or_else(|| title_name(&reply.text)).as_deref().unwrap_or("idea"))?;
    let path = PathBuf::from(IDEAS_DIR).join(format!("{name}.md"));
    if path.exists() {
        return Err(CliError::new(format!("{} already exists", path.display())).hint("run again with another name: falsify idea <name>"));
    }
    std::fs::create_dir_all(IDEAS_DIR)?;
    std::fs::write(&path, format!("{}\n", reply.text))?;

    println!("{} {}   (written by {})", style::good("saved"), path.display(), reply.provider);
    println!();
    mascot::say(Mood::Happy, "Saved. Open the file, fix anything I got wrong, then turn it into code.");
    println!();
    ui::print_next(&format!("falsify import {}", path.display()));
    Ok(())
}

/// "# Strategy idea: rsi_dip" -> "rsi_dip".
fn title_name(markdown: &str) -> Option<String> {
    let first = markdown.lines().find(|l| !l.trim().is_empty())?;
    let name = first.trim_start_matches('#').trim().strip_prefix("Strategy idea:")?.trim();
    (!name.is_empty() && !name.starts_with('<')).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_comes_from_the_title() {
        assert_eq!(title_name("# Strategy idea: rsi_dip\n\n## Hypothesis"), Some("rsi_dip".into()));
        assert_eq!(title_name("\n## Strategy idea: Funding Flip"), Some("Funding Flip".into()));
    }

    #[test]
    fn placeholder_or_missing_title_gives_none() {
        assert_eq!(title_name("# Strategy idea: <short name>"), None);
        assert_eq!(title_name("# Something else"), None);
        assert_eq!(title_name(""), None);
    }
}
