use std::path::PathBuf;

/// Where falsify keeps its database. `FALSIFY_HOME` overrides the default `~/.falsify`.
pub fn home_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("FALSIFY_HOME") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(".falsify")
}
