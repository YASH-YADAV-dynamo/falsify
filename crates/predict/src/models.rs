//! Mark models: one file each in `src/models/`, registered by `build.rs`.
//! To add one, copy `templates/mark_model.rs` to `src/models/<name>.rs` and rebuild.

use crate::mark::ModelInfo;

include!(concat!(env!("OUT_DIR"), "/mark_models.rs"));

/// The model `mark::evaluate`, `fit` and `walk_forward` use: the structural one from the
/// research brief (index martingale + AR(1) basis).
pub const DEFAULT: &str = "basis_ar1";

pub fn find(name: &str) -> Option<ModelInfo> {
    all().iter().find(|m| m.name == name).copied()
}

pub fn default_model() -> Option<ModelInfo> {
    find(DEFAULT).or_else(|| all().first().copied())
}
