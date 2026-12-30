//! Jumps over whole lanes at once: a row or column of 50 tiles fits a `u64`.

#[cfg(any(not(target_arch = "wasm32"), target_feature = "simd128"))]
use wide::u8x64;

use crate::{
    coords::{TILE_COUNT, WALL},
    jps::JumpGoal,
};

/// Lanes along x are rows, indexed by y; lanes along y are columns, indexed by x.
const ALONG_X: usize = 0;
const ALONG_Y: usize = 1;

/// 64 tiles a lane, so an index is a shift and a mask.
type Lanes<T> = [[T; 64]; 2];

/// Official jumps stop on the two tiles next to each border.
const NEAR_BORDER: u64 = 0b11 | 0b11 << 48;
const LANE: u64 = (1 << 50) - 1;

/// How jumps along a lane go one way. Backward it is mirrored, bit `63 - i` for tile `i`, so that
/// both ways look for the next higher bit.
#[derive(Clone, Copy, Default)]
struct Way {
    /// A jump ends on this tile.
    on: u64,
    /// The next tile costs something else: a jump ends there, or here if it is a wall.
    change: u64,
    /// A jump that comes to this tile runs into a wall.
    dead: u64,
    /// So does one that starts here, whatever this tile is.
    blocked: u64,
}

/// The tiles that end a jump because of the goals of the search.
type GoalLanes = Lanes<u64>;

pub(crate) struct Grid {
    tiles: Lanes<[u8; 64]>,
    goals: GoalLanes,
    ways: Lanes<[Way; 2]>,
    built: [u64; 2],
    /// The columns that `tiles` has: a search that ends early needs few.
    columns: u64,
}

/// The place of a tile in its room.
#[inline]
pub(crate) const fn tile(x: u32, y: u32) -> u32 {
    y << 6 | x
}

impl Grid {
    pub(crate) fn new() -> Self {
        Self {
            tiles: [[[WALL; 64]; 64]; 2],
            goals: [[0; 64]; 2],
            ways: [[[Way::default(); 2]; 64]; 2],
            built: [0; 2],
            columns: 0,
        }
    }

    pub(crate) fn fill(
        &mut self,
        rows: &[u8; TILE_COUNT],
        goals: &[JumpGoal],
        flee: bool,
        base: (u32, u32),
    ) {
        self.built = [0; 2];
        self.columns = 0;
        set_goal_lanes(&mut self.goals, goals, flee, base);
        for (lane, row) in self.tiles[ALONG_X].iter_mut().zip(rows.as_chunks::<50>().0) {
            lane[..50].copy_from_slice(row);
        }
    }

    #[inline]
    fn ready_column(&mut self, lane: u32) {
        if self.columns >> (lane & 63) & 1 == 0 {
            self.columns |= 1 << lane;
            let [rows, columns] = &mut self.tiles;
            for (tile, row) in columns[lane as usize & 63][..50].iter_mut().zip(rows) {
                *tile = row[lane as usize & 63];
            }
        }
    }

    #[inline]
    pub(crate) fn at(&self, x: u32, y: u32) -> u8 {
        self.tiles[ALONG_X][y as usize & 63][x as usize & 63]
    }

    #[inline]
    fn way(&mut self, axis: usize, lane: u32, d: i32) -> &Way {
        if self.built[axis] >> (lane & 63) & 1 == 0 {
            self.build(axis, lane);
        }
        &self.ways[axis][lane as usize & 63][usize::from(d > 0)]
    }

    #[inline(never)]
    fn build(&mut self, axis: usize, lane: u32) {
        if axis == ALONG_Y {
            for lane in lane - 1..=lane + 1 {
                self.ready_column(lane);
            }
        }
        let lanes = &self.tiles[axis];
        let l = lane as usize;
        let (before, here, after) = (&lanes[(l - 1) & 63], &lanes[l & 63], &lanes[(l + 1) & 63]);
        let open = |tiles: &[u8; 64]| differ(tiles, &[WALL; 64]);
        let mut ahead = [WALL; 64];
        ahead[..63].copy_from_slice(&here[1..]);
        let (open_before, open_here, open_after) = (open(before), open(here), open(after));
        let side_before = differ(before, here);
        let side_after = differ(after, here);
        let change = differ(here, &ahead);
        let goals = self.goals[axis][l & 63];
        // `next` moves a property of the next tile onto this one.
        let way = |change: u64, next: fn(u64) -> u64, prev: fn(u64, u32) -> u64| {
            let on = NEAR_BORDER
                | goals
                | (next(open_before) & side_before)
                | (next(open_after) & side_after);
            let wall = !next(open_here) & LANE;
            let (mut dead, mut free) = (wall & !on, !(on | change));
            for step in [1, 2, 4, 8, 16, 32] {
                dead |= free & prev(dead, step);
                free &= prev(free, step);
            }
            Way { on, change, dead, blocked: wall | (next(dead) & !change) }
        };
        let back = way(change << 1, |m| m << 1, |m, n| m << n);
        self.ways[axis][l & 63] = [
            Way {
                on: back.on.reverse_bits(),
                change: back.change.reverse_bits(),
                dead: back.dead.reverse_bits(),
                blocked: back.blocked.reverse_bits(),
            },
            way(change, |m| m >> 1, |m, n| m >> n),
        ];
        self.built[axis] |= 1 << lane;
    }

    /// Official `jump_neighbor` along an axis, from an inner tile: how many tiles away it ends.
    #[inline]
    pub(crate) fn straight(&mut self, (x, y): (u32, u32), (dx, dy): (i32, i32)) -> Option<u32> {
        let (axis, lane, from, d) = if dy == 0 { (ALONG_X, y, x, dx) } else { (ALONG_Y, x, y, dy) };
        let way = self.way(axis, lane, d);
        let from = (from ^ if d > 0 { 0 } else { 63 }) & 63;
        if way.blocked >> from & 1 != 0 {
            return None;
        }
        // What would end a jump on this tile does not keep one from starting here.
        let on = way.on >> from & !1;
        let end = (on | way.change >> from).trailing_zeros();
        Some(end + 1 - (on >> (end & 63) & 1) as u32)
    }

    /// Whether official `jump_x` or `jump_y` ends anywhere when a diagonal jump looks down this
    /// lane from its tile `from`, which costs `cost`.
    #[inline]
    fn sees(&mut self, axis: usize, lane: u32, from: u32, d: i32, cost: u8) -> bool {
        let way = self.way(axis, lane, d);
        let bit = (from ^ if d > 0 { 0 } else { 63 }) & 63;
        if way.change >> bit & 1 == 0 || way.blocked >> bit & 1 != 0 {
            return way.blocked >> bit & 1 == 0;
        }
        // Official looks at the first tile with the cost of the tile before it, unlike the others.
        let first = from.wrapping_add_signed(d);
        let next = first.wrapping_add_signed(d);
        let is_dead = way.dead >> ((bit + 2) & 63) & 1 != 0;
        let lanes = &self.tiles[axis];
        let l = lane as usize;
        let forced =
            |side: &[u8; 64]| side[next as usize & 63] != WALL && side[first as usize & 63] != cost;
        (NEAR_BORDER | self.goals[axis][l & 63]) >> (first & 63) & 1 != 0
            || forced(&lanes[(l - 1) & 63])
            || forced(&lanes[(l + 1) & 63])
            || match lanes[l & 63][next as usize & 63] {
                WALL => false,
                c => c != cost || !is_dead,
            }
    }

    /// Official `jump_neighbor` along a diagonal, from an inner tile that costs `cost`: how many
    /// tiles away it ends.
    #[inline]
    pub(crate) fn diagonal(
        &mut self,
        (mut x, mut y): (u32, u32),
        (dx, dy): (i32, i32),
        cost: u8,
    ) -> Option<u32> {
        let mut steps = 0;
        loop {
            let (px, py) = (x, y);
            (x, y) = (x.wrapping_add_signed(dx), y.wrapping_add_signed(dy));
            steps += 1;
            let here = self.at(x, y);
            if here == WALL {
                return None;
            }
            let (nx, ny) = (x.wrapping_add_signed(dx), y.wrapping_add_signed(dy));
            if here != cost
                || (NEAR_BORDER | self.goals[ALONG_X][y as usize & 63]) >> (x & 63) & 1 != 0
                || NEAR_BORDER >> (y & 63) & 1 != 0
                || (self.at(px, y) != cost && self.at(px, ny) != WALL)
                || (self.at(x, py) != cost && self.at(nx, py) != WALL)
                || self.sees(ALONG_X, y, x, dx, cost)
                || self.sees(ALONG_Y, x, y, dy, cost)
            {
                return Some(steps);
            }
        }
    }
}

/// The tiles that cost something else in the other lane.
#[inline]
fn differ(a: &[u8; 64], b: &[u8; 64]) -> u64 {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "simd128")))]
    return differ_by_words(a, b);
    #[cfg(any(not(target_arch = "wasm32"), target_feature = "simd128"))]
    !u8x64::from_array(*a).simd_eq(u8x64::from_array(*b)).to_bitmask()
}

/// Without SIMD `wide` goes byte by byte, which makes a search up to twice as slow.
#[cfg(any(test, all(target_arch = "wasm32", not(target_feature = "simd128"))))]
fn differ_by_words(a: &[u8; 64], b: &[u8; 64]) -> u64 {
    const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let mut bits = 0;
    for (i, (a, b)) in a.as_chunks().0.iter().zip(b.as_chunks().0).enumerate() {
        let w = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*b);
        let high = (((w & LOW) + LOW) | w) & !LOW;
        bits |= ((high >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (i * 8);
    }
    bits
}

/// The tiles of the room at `base` where official `heuristic` is 0.
fn set_goal_lanes(lanes: &mut GoalLanes, goals: &[JumpGoal], flee: bool, (bx, by): (u32, u32)) {
    *lanes = [[0; 64]; 2];
    for g in goals {
        // Fleeing ends at `range`, reaching a goal within it.
        let reach = i64::from(g.range) - i64::from(flee);
        if reach < 0 {
            continue;
        }
        let span = |c: u32, base: u32| {
            let c = i64::from(c) - i64::from(base);
            ((c - reach).max(0), (c + reach).min(49))
        };
        let (xs, ys) = (span(g.pos.x, bx), span(g.pos.y, by));
        if xs.0 > xs.1 || ys.0 > ys.1 {
            continue;
        }
        let bits = |(lo, hi): (i64, i64)| (u64::MAX >> (63 - (hi - lo))) << lo;
        for (axis, across, along) in [(ALONG_X, ys, bits(xs)), (ALONG_Y, xs, bits(ys))] {
            for lane in &mut lanes[axis][across.0 as usize..=across.1 as usize] {
                *lane |= along;
            }
        }
    }
    if flee {
        for lane in lanes.as_flattened_mut() {
            *lane = !*lane & LANE;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{differ, differ_by_words};

    #[test]
    fn differ_by_words_finds_what_wide_finds() {
        let a: [u8; 64] = std::array::from_fn(|i| (i * 37) as u8);
        for flip in [1, 0x7f, 0x80, 0xff] {
            for tile in 0..64 {
                let mut b = a;
                b[tile] ^= flip;
                b[63 - tile / 2] = 0;
                assert_eq!(differ_by_words(&a, &b), differ(&a, &b), "{flip} {tile}");
            }
        }
    }
}
