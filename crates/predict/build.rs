//! Registers every `src/models/*.rs` file as a mark model. Each file must export
//! `pub const INFO: ModelInfo` (see `templates/mark_model.rs`).

use std::{env, fs, path::PathBuf};

fn main() {
    let Ok(manifest) = env::var("CARGO_MANIFEST_DIR") else { panic!("CARGO_MANIFEST_DIR is not set") };
    let Ok(out_dir) = env::var("OUT_DIR") else { panic!("OUT_DIR is not set") };
    let dir = PathBuf::from(manifest).join("src").join("models");
    println!("cargo:rerun-if-changed={}", dir.display());

    let mut names: Vec<String> = fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "rs"))
                .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();

    let mut out = String::new();
    for n in &names {
        let path = dir.join(format!("{n}.rs")).to_string_lossy().replace('\\', "/");
        out.push_str(&format!("#[path = \"{path}\"]\nmod {n};\n"));
    }
    out.push_str("\n/// Every registered model, by file name.\npub fn all() -> &'static [ModelInfo] {\n    &[\n");
    for n in &names {
        out.push_str(&format!("        {n}::INFO,\n"));
    }
    out.push_str("    ]\n}\n");
    if let Err(e) = fs::write(PathBuf::from(out_dir).join("mark_models.rs"), out) {
        panic!("could not write the model registry: {e}");
    }
}
