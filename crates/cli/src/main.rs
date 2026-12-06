mod cmd;
mod error;
mod fetch;
mod mascot;
mod range;
mod repo;
mod run;
mod style;
mod ui;

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    // The project .env first (found by walking up), then ~/.falsify/.env. Existing variables win.
    let _ = dotenvy::dotenv();
    let _ = dotenvy::from_path(falsify_core::home_dir().join(".env"));
    ui::init_color();

    match cmd::run(cmd::Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {}", ui::red("error:"), e.message);
            if let Some(h) = &e.hint {
                eprintln!("{}", ui::dim(&format!("hint: {h}")));
            }
            ExitCode::from(1)
        }
    }
}
