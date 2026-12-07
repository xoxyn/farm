use crate::mandelbrot::MAX_Z;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One unit of work: render tile (z, x, y).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Task {
    pub z: u32,
    #[ts(type = "number")]
    pub x: u64,
    #[ts(type = "number")]
    pub y: u64,
    pub seed: u32,
}

impl Task {
    /// Is this a real tile address? Anything else can never succeed.
    pub fn is_valid(&self) -> bool {
        self.z <= MAX_Z && self.x < (1u64 << self.z) && self.y < (1u64 << self.z)
    }
}
