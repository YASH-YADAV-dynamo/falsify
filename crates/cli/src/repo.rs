//! Finding the repo, naming strategy files, and writing them.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::error::{CliError, Res};

pub const STRATEGY_TEMPLATE: &str = include_str!("../../strategies/templates/strategy.rs");

const STRATEGIES_SUBDIR: &str = "crates/strategies/src";

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static", "struct",
    "super", "trait", "true", "type", "unsafe", "use", "where", "while", "lib",
];

/// "BTCusdt " -> "BTCUSDT".
pub fn normalize_symbol(raw: &str) -> Res<String> {
    let s = raw.trim().to_ascii_uppercase();
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(CliError::new(format!("'{raw}' is not a symbol")).hint("use a Bybit symbol such as BTCUSDT or ETHUSDT"));
    }
    Ok(s)
}

/// "My RSI idea!" -> "my_rsi_idea". The result is a valid Rust module name.
pub fn sanitize_name(raw: &str) -> Res<String> {
    let mut name = String::new();
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    let mut name = name.trim_matches('_').to_string();
    if name.is_empty() {
        return Err(CliError::new(format!("'{raw}' cannot be turned into a strategy name")).hint("use letters and numbers, e.g. rsi_dip"));
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        name.insert_str(0, "s_");
    }
    if KEYWORDS.contains(&name.as_str()) {
        name.push_str("_strat");
    }
    Ok(name)
}

/// Walks up from `start` to the folder that holds `crates/strategies/src`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    start.ancestors().find(|dir| dir.join(STRATEGIES_SUBDIR).is_dir()).map(Path::to_path_buf)
}

pub fn repo_root() -> Res<PathBuf> {
    let here = std::env::current_dir()?;
    find_root(&here).ok_or_else(|| {
        CliError::new("this command must run inside the falsify repo (it edits crates/strategies/src)")
            .hint("cd into the folder you cloned, then try again")
    })
}

pub fn strategies_dir(root: &Path) -> PathBuf {
    root.join(STRATEGIES_SUBDIR)
}

pub fn strategy_path(root: &Path, name: &str) -> PathBuf {
    strategies_dir(root).join(format!("{name}.rs"))
}

pub fn fill_template(template: &str, name: &str) -> String {
    template.replace("STRATEGY_NAME", name)
}

/// Fails if the file already exists, so nothing a user wrote is ever replaced.
fn already_exists(path: &Path) -> CliError {
    CliError::new(format!("{} already exists", path.display())).hint("pick another name, or edit that file")
}

pub fn ensure_free(path: &Path) -> Res<()> {
    if path.exists() { Err(already_exists(path)) } else { Ok(()) }
}

pub fn write_new(path: &Path, source: &str) -> Res<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => already_exists(path),
        _ => CliError::new(format!("could not write {}: {e}", path.display())),
    })?;
    file.write_all(source.as_bytes())?;
    Ok(())
}

/// The strategy name a source file declares: the first `name: "..."`.
pub fn declared_name(source: &str) -> Option<String> {
    let rest = source.split("name: \"").nth(1)?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// `<name>.rs` if it exists, else any file in the folder that declares that strategy name.
pub fn find_strategy_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(format!("{name}.rs"));
    if direct.is_file() {
        return Some(direct);
    }
    fs::read_dir(dir).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|p| {
        p.extension().is_some_and(|x| x == "rs")
            && fs::read_to_string(p).ok().and_then(|s| declared_name(&s)).as_deref() == Some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("falsify-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn symbols_are_upper_cased() {
        assert_eq!(normalize_symbol(" btcusdt ").unwrap(), "BTCUSDT");
        assert!(normalize_symbol("BTC/USDT").is_err());
        assert!(normalize_symbol("").is_err());
    }

    #[test]
    fn names_become_snake_case() {
        assert_eq!(sanitize_name("My RSI idea!").unwrap(), "my_rsi_idea");
        assert_eq!(sanitize_name("  --Mean-Reversion--  ").unwrap(), "mean_reversion");
        assert_eq!(sanitize_name("rsi_dip").unwrap(), "rsi_dip");
        assert_eq!(sanitize_name("3bar").unwrap(), "s_3bar");
        assert_eq!(sanitize_name("match").unwrap(), "match_strat");
        assert_eq!(sanitize_name("lib").unwrap(), "lib_strat");
        assert!(sanitize_name("!!!").is_err());
        assert!(sanitize_name("").is_err());
    }

    #[test]
    fn template_gets_the_name() {
        let out = fill_template(STRATEGY_TEMPLATE, "rsi_dip");
        assert!(!out.contains("STRATEGY_NAME"));
        assert_eq!(declared_name(&out).as_deref(), Some("rsi_dip"));
    }

    #[test]
    fn root_is_found_from_a_subfolder() {
        let root = scratch("root");
        fs::create_dir_all(root.join("crates/strategies/src")).unwrap();
        fs::create_dir_all(root.join("crates/cli/src")).unwrap();
        assert_eq!(find_root(&root.join("crates/cli/src")), Some(root.clone()));
        let elsewhere = scratch("elsewhere");
        let found = find_root(&elsewhere);
        assert!(found.is_none() || found.is_some_and(|p| p != elsewhere));
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(elsewhere);
    }

    #[test]
    fn files_are_never_overwritten() {
        let dir = scratch("write");
        let path = dir.join("a.rs");
        write_new(&path, "first").unwrap();
        let err = write_new(&path, "second").unwrap_err();
        assert!(err.message.contains("already exists"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        assert!(ensure_free(&path).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn strategy_files_are_found_by_file_or_declared_name() {
        let dir = scratch("find");
        fs::write(dir.join("one.rs"), "x").unwrap();
        fs::write(dir.join("two.rs"), "INFO { name: \"fancy\", }").unwrap();
        assert_eq!(find_strategy_file(&dir, "one"), Some(dir.join("one.rs")));
        assert_eq!(find_strategy_file(&dir, "fancy"), Some(dir.join("two.rs")));
        assert_eq!(find_strategy_file(&dir, "nope"), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn declared_name_reads_the_first_name_field() {
        assert_eq!(declared_name("name: \"abc\", about: \"x\""), Some("abc".into()));
        assert_eq!(declared_name("no name here"), None);
    }
}
