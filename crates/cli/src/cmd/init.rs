use falsify_data::Store;
use falsify_llm::Router;

use crate::error::Res;
use crate::mascot::{self, Mood};
use crate::{style, ui};

pub fn run() -> Res<()> {
    Store::open_default()?;
    mascot::say(Mood::Idle, "Hi, I'm Fal. I break trading ideas so the market doesn't have to.");
    println!();
    let db = falsify_core::home_dir().join("falsify.db");
    println!("{}", style::status_line(true, "database", &db.display().to_string()));
    match Router::from_env() {
        Ok(router) => println!("{}", style::status_line(true, "ai", &format!("{} (tried in this order)", router.providers().join(", ")))),
        Err(_) => {
            println!("{}", style::status_line(false, "ai", "none set up (optional: only import and review use it)"));
            println!("{}", ui::dim("              to enable: copy .env.example to .env in the repo root and add a key"));
        }
    }
    println!();
    ui::print_next("falsify pull BTCUSDT");
    Ok(())
}
