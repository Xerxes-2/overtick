use overtick_types::Terrain;

use crate::{
    coords::WALL,
    cost_matrix::{CostMatrix, Quads},
};

/// Each tile's Chebyshev distance to the nearest tile [`search`](crate::search) cannot enter (a
/// `255` in `matrix`, or a wall it leaves at `0`) or outside the room: a tile at `d` centres a
/// clear square `2d - 1` wide.
#[must_use]
pub fn distance_transform(terrain: &Terrain, matrix: Option<&CostMatrix>) -> CostMatrix {
    let costs = Quads::new([1, WALL, 1, WALL]).tile_costs(terrain, matrix);
    let mut out = CostMatrix::new();
    let d = out.raw_mut();
    let at = |d: &[u8; 2500], x: i32, y: i32| {
        if (0..50).contains(&x) && (0..50).contains(&y) { d[(y * 50 + x) as usize] } else { 0 }
    };
    for y in 0..50 {
        for x in 0..50 {
            let i = (y * 50 + x) as usize;
            d[i] = if costs[i] == WALL {
                0
            } else {
                let before = [(-1, 0), (-1, -1), (0, -1), (1, -1)];
                1 + before.iter().map(|&(dx, dy)| at(d, x + dx, y + dy)).min().unwrap_or(0)
            };
        }
    }
    for y in (0..50).rev() {
        for x in (0..50).rev() {
            let i = (y * 50 + x) as usize;
            let after = [(1, 0), (1, 1), (0, 1), (-1, 1)];
            let next = 1 + after.iter().map(|&(dx, dy)| at(d, x + dx, y + dy)).min().unwrap_or(0);
            d[i] = d[i].min(next);
        }
    }
    out
}
