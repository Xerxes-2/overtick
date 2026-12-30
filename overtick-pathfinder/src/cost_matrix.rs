use std::borrow::Cow;

use overtick_types::{Pos, Terrain};

const TILE_COUNT: usize = 2500;

/// Per-room 50x50 movement cost override matrix matching Screeps `PathFinder.CostMatrix`.
/// `0` defers to terrain, `1..=254` overrides tile cost, and `255` marks an unwalkable tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostMatrix {
    costs: Box<[u8; TILE_COUNT]>,
}

impl CostMatrix {
    pub const IMPASSABLE: u8 = 255;

    #[must_use]
    pub fn new() -> Self {
        Self { costs: Box::new([0; TILE_COUNT]) }
    }

    /// From official `CostMatrix._bits`, which is column-major (`x * 50 + y`).
    #[must_use]
    pub fn from_columns(columns: &[[u8; 50]; 50]) -> Self {
        let mut m = Self::new();
        for (x, column) in columns.iter().enumerate() {
            for (row, &cost) in m.costs.as_chunks_mut::<50>().0.iter_mut().zip(column) {
                row[x] = cost;
            }
        }
        m
    }

    #[must_use]
    pub fn get(&self, pos: Pos) -> u8 {
        self.costs[pos.index()]
    }

    pub fn set(&mut self, pos: Pos, cost: u8) {
        self.costs[pos.index()] = cost;
    }

    #[must_use]
    pub fn raw(&self) -> &[u8; TILE_COUNT] {
        &self.costs
    }

    pub fn raw_mut(&mut self) -> &mut [u8; TILE_COUNT] {
        &mut self.costs
    }
}

impl Default for CostMatrix {
    fn default() -> Self {
        Self::new()
    }
}

/// Result returned by a `PathFinder` room callback.
#[derive(Debug, Clone)]
pub enum RoomDecision<'a> {
    /// Exclude this room from search (`return false` in Screeps JS).
    Blocked,
    /// Use terrain costs only.
    Default,
    /// Apply per-tile cost overrides on top of terrain.
    Matrix(Cow<'a, CostMatrix>),
    /// Immediately abort the search (e.g., JS `roomCallback` threw an exception).
    Abort,
}

/// Each terrain byte's four tile costs.
pub(crate) struct Quads([[u8; 4]; 256]);

impl Quads {
    /// Under `look_table`: `[plain, wall, swamp, wall]`.
    pub(crate) fn new(look_table: [u8; 4]) -> Self {
        Self(std::array::from_fn(|b| std::array::from_fn(|k| look_table[(b >> (k * 2)) & 0b11])))
    }

    /// Each tile's cost, row-major: the matrix's where it is set, else its terrain's.
    pub(crate) fn tile_costs(
        &self,
        terrain: &Terrain,
        matrix: Option<&CostMatrix>,
    ) -> [u8; TILE_COUNT] {
        let mut rows = [0u8; TILE_COUNT];
        for (four, &byte) in rows.as_chunks_mut::<4>().0.iter_mut().zip(terrain.as_bytes()) {
            *four = self.0[usize::from(byte)];
        }
        if let Some(m) = matrix {
            for (r, &c) in rows.iter_mut().zip(m.raw()) {
                *r = if c != 0 { c } else { *r };
            }
        }
        rows
    }
}

impl Default for Quads {
    fn default() -> Self {
        Self::new([0; 4])
    }
}
