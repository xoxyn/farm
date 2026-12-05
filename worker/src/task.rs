use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One unit of work: render a single tile of a job.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Task {
    pub job_id: String,
    pub tile_x: u32, // tile column index
    pub tile_y: u32, // tile row index
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub seed: u32,
}
