#![forbid(unsafe_code)]

mod coords;
mod cost_matrix;
mod driver;
mod field;
mod grid;
mod heap;
mod jps;
mod search;
mod transform;

pub use cost_matrix::{CostMatrix, RoomDecision};
pub use driver::{DriverOpts, goal_range};
pub use field::DistanceField;
pub use search::{
    Goal, PathFinder, SearchAbort, SearchOpts, SearchResult, TerrainProvider, WorldPos, search,
    search_checked,
};
pub use transform::distance_transform;
