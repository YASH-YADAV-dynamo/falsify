//! Registers every `src/*.rs` file (except lib.rs) as a strategy.
//! Each file must export `pub const INFO: StrategyInfo`.

use std::{env, fs, path::PathBuf};

fn main() {
    let src = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("src");
    println!("cargo:rerun-if-changed={}", src.display());

    let mut names: Vec<String> = fs::read_dir(&src)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .filter(|n| n != "lib")
        .collect();
    names.sort();

    let mut out = String::new();
    for n in &names {
        let path = src.join(format!("{n}.rs")).to_string_lossy().replace('\\', "/");
        out.push_str(&format!("#[path = \"{path}\"]\nmod {n};\n"));
    }
    out.push_str("\npub fn all() -> &'static [StrategyInfo] {\n    &[\n");
    for n in &names {
        out.push_str(&format!("        {n}::INFO,\n"));
    }
    out.push_str("    ]\n}\n");

    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("registry.rs"), out).unwrap();
}
