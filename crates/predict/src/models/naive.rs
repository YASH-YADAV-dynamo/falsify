//! M0: the mark stays where it is. Every other model must beat this to be worth anything.

use crate::mark::{Forecast, History, MarkModel, ModelInfo};

pub const INFO: ModelInfo = ModelInfo {
    name: "naive",
    about: "mark stays put (index and basis unchanged): the baseline to beat",
    build: || Box::new(Naive),
};

struct Naive;

impl MarkModel for Naive {
    fn forecast(&mut self, h: &History) -> Option<Forecast> {
        Some(Forecast { index_move: 0.0, basis_bps: h.basis_bps(h.now()) })
    }
}
