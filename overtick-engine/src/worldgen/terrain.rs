//! Natural terrain and shared exits, ported from xxscreeps `scripts/room-gen.ts`: the cellular
//! automaton of the official `cli/map.js`, plus highways fitted to the live world.
//!
//! Copyright 2021 Marcel Laverdet; Copyright (c) 2016, Artem Chivchalov <contact@screeps.com>
//!
//! Permission to use, copy, modify, and/or distribute this software for any purpose with or without
//! fee is hereby granted, provided that the above copyright notice and this permission notice appear
//! in all copies.
//!
//! THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS
//! SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE
//! AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//! WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT,
//! NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
//! OF THIS SOFTWARE.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use overtick_types::{Pos, ROOM_SIZE, RoomName, Terrain, TileTerrain};

use super::{RoomKind, SplitMix64, classify_room, mix64, room_seed};

const SIZE: usize = ROOM_SIZE as usize;
const LAST: usize = SIZE - 1;
const FULL: u64 = (1 << SIZE) - 1;
const BORDER: [u64; SIZE] = {
    let mut rows = [1 | 1 << LAST; SIZE];
    rows[0] = FULL;
    rows[LAST] = FULL;
    rows
};

/// One bit per tile: `rows[y] >> x & 1`.
type Rows = [u64; SIZE];

/// Open tiles along each side, bit `i` being the `i`-th tile; `0` seals the side.
pub(super) type Exits = [u64; 4];
const TOP: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
const LEFT: usize = 3;
const SIDES: [(usize, i16, i16); 4] = [(TOP, 0, -1), (RIGHT, 1, 0), (BOTTOM, 0, 1), (LEFT, -1, 0)];

struct Smoothing {
    fill: f64,
    passes: u8,
    factor: u8,
}

const fn smoothing(fill: f64, passes: u8, factor: u8) -> Smoothing {
    Smoothing { fill, passes, factor }
}

/// `map.js` `types`, minus 28, which it never rolls.
const WALL_TYPES: [Smoothing; 27] = [
    smoothing(0.4, 10, 5),
    smoothing(0.2, 20, 4),
    smoothing(0.2, 20, 4),
    smoothing(0.3, 18, 4),
    smoothing(0.3, 10, 4),
    smoothing(0.3, 10, 4),
    smoothing(0.3, 10, 4),
    smoothing(0.35, 15, 4),
    smoothing(0.3, 2, 4),
    smoothing(0.35, 2, 4),
    smoothing(0.35, 5, 4),
    smoothing(0.35, 5, 4),
    smoothing(0.25, 5, 4),
    smoothing(0.4, 3, 5),
    smoothing(0.5, 3, 5),
    smoothing(0.45, 4, 5),
    smoothing(0.45, 6, 5),
    smoothing(0.45, 10, 5),
    smoothing(0.5, 10, 5),
    smoothing(0.4, 3, 5),
    smoothing(0.5, 2, 5),
    smoothing(0.45, 4, 5),
    smoothing(0.45, 6, 5),
    smoothing(0.45, 10, 5),
    smoothing(0.5, 10, 5),
    smoothing(0.45, 10, 5),
    smoothing(0.45, 6, 5),
];

/// `map.js` `swampTypes`: 0 is a room without swamp, 14 is never rolled.
const SWAMP_TYPES: [Smoothing; 14] = [
    smoothing(0.0, 0, 5),
    smoothing(0.3, 3, 5),
    smoothing(0.35, 3, 5),
    smoothing(0.45, 3, 5),
    smoothing(0.25, 1, 5),
    smoothing(0.25, 30, 4),
    smoothing(0.52, 30, 5),
    smoothing(0.45, 3, 5),
    smoothing(0.3, 1, 5),
    smoothing(0.3, 1, 4),
    smoothing(0.3, 3, 5),
    smoothing(0.3, 3, 5),
    smoothing(0.3, 1, 5),
    smoothing(0.25, 1, 5),
];

/// Sets the tiles whose 3x3 block holds at least `factor` (4 or 5) set ones.
fn smooth(rows: &Rows, factor: u8, outside: bool) -> Rows {
    let beyond = if outside { FULL } else { 0 };
    let edge = u64::from(outside);
    std::array::from_fn(|y| {
        let mut sum = [0u64; 4];
        for row in [
            y.checked_sub(1).map_or(beyond, |up| rows[up]),
            rows[y],
            rows.get(y + 1).copied().unwrap_or(beyond),
        ] {
            for mut carry in [row, row << 1 | edge, row >> 1 | edge << LAST] {
                for bit in &mut sum {
                    (*bit, carry) = (*bit ^ carry, *bit & carry);
                }
            }
        }
        let at_least =
            if factor == 4 { sum[3] | sum[2] } else { sum[3] | sum[2] & (sum[1] | sum[0]) };
        at_least & FULL
    })
}

fn smooth_walls(walls: &Rows, factor: u8, held_open: &Rows) -> Rows {
    let next = smooth(walls, factor, true);
    std::array::from_fn(|y| (next[y] | BORDER[y]) & !held_open[y])
}

fn roll_rows(fill: f64, rng: &mut SplitMix64) -> Rows {
    std::array::from_fn(|_| (0..SIZE).fold(0, |row, x| row | u64::from(rng.next_f64() < fill) << x))
}

fn invert(rows: &Rows) -> Rows {
    rows.map(|row| !row & FULL)
}

/// The part of `open` that `seed` reaches, in 8 directions if `diagonal`, else 4.
fn flood(open: &Rows, seed: Rows, diagonal: bool) -> Rows {
    let mut reached = seed;
    loop {
        let before = reached;
        for y in (0..SIZE).chain((0..SIZE).rev()) {
            let above = y.checked_sub(1).map_or(0, |up| reached[up]);
            let vertical = above | reached.get(y + 1).copied().unwrap_or(0);
            let row = reached[y] | if diagonal { vertical } else { 0 };
            reached[y] |= (row | row << 1 | row >> 1 | vertical) & open[y];
        }
        if reached == before {
            return reached;
        }
    }
}

fn is_connected(open: &Rows) -> bool {
    let Some(y) = open.iter().position(|&row| row != 0) else {
        return false;
    };
    let mut seed = [0; SIZE];
    seed[y] = open[y] & open[y].wrapping_neg();
    flood(open, seed, true) == *open
}

/// Exit tiles and the ones just inside them, which generation keeps open.
fn held_open(exits: Exits) -> Rows {
    let mut rows: Rows = std::array::from_fn(|y| {
        ((exits[LEFT] >> y & 1) * 0b11) | ((exits[RIGHT] >> y & 1) * (0b11 << 48))
    });
    for (y, side) in [(0, TOP), (1, TOP), (LAST - 1, BOTTOM), (LAST, BOTTOM)] {
        rows[y] |= exits[side];
    }
    rows
}

pub(super) fn natural_terrain(exits: Exits, rng: &mut SplitMix64) -> Terrain {
    let held = held_open(exits);
    let walls = loop {
        let kind = &WALL_TYPES[rng.below(WALL_TYPES.len() as u64) as usize];
        let connected = (0..100).find_map(|_| {
            let rolled = roll_rows(kind.fill, rng);
            let start = std::array::from_fn(|y| rolled[y] & !(held[y] & BORDER[y]));
            let walls =
                (0..kind.passes).fold(start, |walls, _| smooth_walls(&walls, kind.factor, &held));
            is_connected(&invert(&walls)).then_some(walls)
        });
        if let Some(walls) = connected {
            break walls;
        }
    };
    let swamp = &SWAMP_TYPES[rng.below(SWAMP_TYPES.len() as u64) as usize];
    let start = roll_rows(swamp.fill, rng);
    to_terrain(&walls, &smooth_swamp(start, swamp))
}

fn smooth_swamp(start: Rows, kind: &Smoothing) -> Rows {
    (0..kind.passes).fold(start, |rows, _| smooth(&rows, kind.factor, false))
}

fn to_terrain(walls: &Rows, swamp: &Rows) -> Terrain {
    let mut terrain = Terrain::plain();
    for pos in (0..ROOM_SIZE).flat_map(|y| (0..ROOM_SIZE).filter_map(move |x| Pos::new(x, y))) {
        let (x, y) = (pos.x(), usize::from(pos.y()));
        if walls[y] >> x & 1 == 1 {
            terrain.set(pos, TileTerrain::Wall);
        } else if (swamp[y] & !BORDER[y]) >> x & 1 == 1 {
            // The live world has no swamp on exits.
            terrain.set(pos, TileTerrain::Swamp);
        }
    }
    terrain
}

/// Which way the travel lane runs; both at a crossroads.
#[derive(Clone, Copy)]
struct Lane {
    vertical: bool,
    horizontal: bool,
}

impl Lane {
    const fn of(name: RoomName) -> Option<Self> {
        let (x, y) = name.in_sector();
        let (vertical, horizontal) = (x == 0, y == 0);
        if vertical || horizontal { Some(Self { vertical, horizontal }) } else { None }
    }

    const fn is_crossing(self) -> bool {
        self.vertical && self.horizontal
    }

    const fn runs_through(self, side: usize) -> bool {
        if side == TOP || side == BOTTOM { self.vertical } else { self.horizontal }
    }
}

/// The live world's share of borders walled off, among those that may be.
const SEAL_PROBABILITY: f64 = 0.3;

fn may_seal(name: RoomName, side: usize, neighbor: RoomName) -> bool {
    match classify_room(name) {
        RoomKind::Highway => Lane::of(name).is_some_and(|lane| !lane.runs_through(side)),
        RoomKind::Normal => {
            matches!(classify_room(neighbor), RoomKind::Normal | RoomKind::Highway)
        }
        // Walling off the core would strand the guarded rooms.
        RoomKind::SourceKeeper | RoomKind::Center => false,
    }
}

/// Matching exits for every room of the world; sides facing no room are sealed.
pub(super) fn plan_exits(seed: u64, rooms: &[RoomName]) -> BTreeMap<RoomName, Exits> {
    let mut planned: BTreeMap<RoomName, Option<Exits>> = rooms.iter().map(|&r| (r, None)).collect();
    for &name in rooms {
        let mut rng = SplitMix64::new(mix64(room_seed(seed, name)));
        let mut exits = [0; 4];
        let mut fresh = Vec::new();
        let mut sealed = Vec::new();
        for (side, dx, dy) in SIDES {
            let neighbor = beside(name, dx, dy);
            match planned.get(&neighbor) {
                None => {}
                Some(Some(theirs)) => exits[side] = theirs[(side + 2) % 4],
                Some(None)
                    if may_seal(name, side, neighbor) && rng.next_f64() < SEAL_PROBABILITY =>
                {
                    sealed.push(side);
                }
                Some(None) => fresh.push(side),
            }
        }
        if fresh.is_empty() && exits == [0; 4] {
            fresh.extend(sealed.pop());
        }
        for side in fresh {
            exits[side] = match Lane::of(name) {
                Some(lane) if lane.runs_through(side) => lane_exit(seed, name, lane, side),
                _ => roll_exit(&mut rng),
            };
        }
        planned.insert(name, Some(exits));
    }
    let mut planned =
        planned.into_iter().map(|(name, exits)| (name, exits.unwrap_or_default())).collect();
    open_pockets(seed, &mut planned);
    planned
}

fn open_pockets(seed: u64, planned: &mut BTreeMap<RoomName, Exits>) {
    while let Some((name, side, neighbor)) = sealed_way_out(planned) {
        let mut rng = SplitMix64::new(mix64(room_seed(seed, name) ^ side as u64));
        let exit = roll_exit(&mut rng);
        for (room, side) in [(name, side), (neighbor, (side + 2) % 4)] {
            planned.entry(room).or_default()[side] = exit;
        }
    }
}

fn beside(name: RoomName, dx: i16, dy: i16) -> RoomName {
    RoomName::from_coords(name.wx + dx, name.wy + dy)
}

/// A sealed border between the rooms that can be walked to from the first and one that cannot.
fn sealed_way_out(planned: &BTreeMap<RoomName, Exits>) -> Option<(RoomName, usize, RoomName)> {
    let mut reached: BTreeSet<RoomName> = planned.keys().next().copied().into_iter().collect();
    let mut queue: Vec<RoomName> = reached.iter().copied().collect();
    while let Some(name) = queue.pop() {
        for (side, dx, dy) in SIDES {
            let neighbor = beside(name, dx, dy);
            if planned[&name][side] != 0 && reached.insert(neighbor) {
                queue.push(neighbor);
            }
        }
    }
    let borders = reached
        .iter()
        .flat_map(|&name| SIDES.map(|(side, dx, dy)| (name, side, beside(name, dx, dy))));
    let mut sealed = borders.filter(|(name, side, other)| {
        planned.contains_key(other) && !reached.contains(other) && may_seal(*name, *side, *other)
    });
    sealed.next()
}

/// `map.js` `_genExit`: an opening with up to two gaps.
fn roll_exit(rng: &mut SplitMix64) -> u64 {
    let mut roll = |n: i64| rng.below(n.unsigned_abs()) as i64;
    let length = roll(43) + 1;
    let gaps = [0, 0, 1, 1, 2][roll(5) as usize];
    let start = roll(46 - length) + 2;
    let mut exit = span(start, start + length);
    let mut at = start;
    for _ in 0..gaps {
        // `Math.random() * f` floors the product, so a fractional `f` still reaches its floor.
        let bound = (length + gaps * 2 - 1) / (gaps * 2);
        at += roll(bound) + 5;
        let gap = (roll(bound) + 5).min(start + length - at - 5);
        if gap > 0 {
            exit &= !span(at, at + gap);
        }
        at += gap + 1;
    }
    exit & span(2, 47)
}

/// Bits `from..=to`, clipped to the room.
fn span(from: i64, to: i64) -> u64 {
    (from.max(0)..=to.min(LAST as i64)).fold(0, |bits, i| bits | 1 << i)
}

/// How deep the wall along a highway's border reaches in: mostly shallow with a rare deep plunge.
struct Mass {
    base: f64,
    amp: f64,
    expo: f64,
}

const LANE_MASS: Mass = Mass { base: 0.5, amp: 27.5, expo: 2.9 };
const CORNER_MASS: Mass = Mass { base: 0.2, amp: 19.0, expo: 2.5 };

/// World tile coordinates of a room's corner; noise sampled there continues across borders.
fn world_origin(name: RoomName) -> (i64, i64) {
    (i64::from(name.wx) * SIZE as i64, i64::from(name.wy) * SIZE as i64)
}

fn lattice(seed: u64, x: i64, y: i64) -> f64 {
    SplitMix64::new(mix64(mix64(seed ^ x.cast_unsigned()) ^ y.cast_unsigned())).next_f64()
}

fn value_noise(seed: u64, x: i64, y: i64, cell: i64) -> f64 {
    let (ix, iy) = (x.div_euclid(cell), y.div_euclid(cell));
    let ease = |v: i64| {
        let t = v.rem_euclid(cell) as f64 / cell as f64;
        t * t * (3.0 - 2.0 * t)
    };
    let (sx, sy) = (ease(x), ease(y));
    let row = |iy| {
        let left = lattice(seed, ix, iy);
        left + (lattice(seed, ix + 1, iy) - left) * sx
    };
    let top = row(iy);
    top + (row(iy + 1) - top) * sy
}

fn edge_depth(seed: u64, x: i64, y: i64, mass: &Mass) -> f64 {
    let noise = value_noise(seed, x, y, 22) * 0.7 + value_noise(seed, x + 1000, y + 1000, 6) * 0.3;
    mass.base + mass.amp * noise.powf(mass.expo)
}

/// Masses are deepest beside the corners; averages 1 over a border.
fn corner_taper(along: usize) -> f64 {
    let falloff = |corner: usize| 0.4 + 0.6 * (-(corner as f64) / 7.0).exp();
    falloff(along.min(LAST - along)) * 25.0 / (0..25).map(falloff).sum::<f64>()
}

/// The end of a highway lane: one opening filling the gap its flanking masses leave.
fn lane_exit(seed: u64, name: RoomName, lane: Lane, side: usize) -> u64 {
    let (ox, oy) = world_origin(name);
    let mass = if lane.is_crossing() { &CORNER_MASS } else { &LANE_MASS };
    let inboard = if side == TOP || side == LEFT { 2 } else { 47 };
    let margin = |end: i64| {
        let (x, y) = if side == TOP || side == BOTTOM { (end, inboard) } else { (inboard, end) };
        edge_depth(seed, ox + x, oy + y, mass) * corner_taper(inboard as usize)
    };
    let from = margin(0).round() as i64 + 1;
    let to = 48 - margin(LAST as i64).round() as i64;
    let length = (to - from + 1).clamp(21, 43);
    let start = ((from + to - length) as f64 / 2.0).round() as i64;
    let start = start.max(2).min(48 - length);
    span(start, start + length - 1)
}

/// An open lane between the sector blocks reaching in from its sides, studded with small lumps.
pub(super) fn highway_terrain(
    seed: u64,
    name: RoomName,
    exits: Exits,
    rng: &mut SplitMix64,
) -> Terrain {
    let lane = Lane::of(name).unwrap_or(Lane { vertical: true, horizontal: true });
    let held = held_open(exits);
    let depths: [[f64; SIZE]; 4] =
        std::array::from_fn(|side| mass_depths(seed, name, lane, exits, side));
    let lumps = lumps_near(seed, name);
    let rough: Rows = std::array::from_fn(|y| {
        let walls = (0..SIZE).fold(BORDER[y], |row, x| {
            let within =
                |side: usize, along: usize, inward: usize| inward as f64 <= depths[side][along];
            let wall = within(LEFT, y, x)
                || within(RIGHT, y, LAST - x)
                || within(TOP, x, y)
                || within(BOTTOM, x, LAST - y)
                || lumps.iter().any(|lump| lump.covers(x, y));
            row | u64::from(wall) << x
        });
        walls & !held[y]
    });
    let mut walls = (0..2).fold(rough, |walls, _| smooth_walls(&walls, 5, &held));
    connect_exits(&mut walls, exits);
    fill_unreachable(&mut walls);
    // About half of the live highways carry some swamp, always sparse.
    let swamp = &SWAMP_TYPES[usize::from(rng.next_f64() >= 0.5)];
    let rolled = roll_rows(swamp.fill, rng);
    let start = std::array::from_fn(|y| rolled[y] & !held[y]);
    to_terrain(&walls, &smooth_swamp(start, swamp))
}

const fn border_tile(side: usize, along: usize) -> (usize, usize) {
    match side {
        TOP => (along, 0),
        RIGHT => (LAST, along),
        BOTTOM => (along, LAST),
        _ => (0, along),
    }
}

fn mass_depths(seed: u64, name: RoomName, lane: Lane, exits: Exits, side: usize) -> [f64; SIZE] {
    let sealed = exits[side] == 0;
    if !sealed && !lane.is_crossing() && lane.runs_through(side) {
        return [0.0; SIZE];
    }
    // A sealed side has to close the corridor rather than flank an opening.
    let mass = if sealed || !lane.is_crossing() { &LANE_MASS } else { &CORNER_MASS };
    let floor = if sealed { 3.0 } else { 0.0 };
    let (ox, oy) = world_origin(name);
    let (near, far) = if side == LEFT || side == RIGHT { (TOP, BOTTOM) } else { (LEFT, RIGHT) };
    let from_low = side == LEFT || side == TOP;
    let near = depth_beside(exits[near], from_low);
    let far = depth_beside(exits[far], from_low);
    std::array::from_fn(|i| {
        let (x, y) = border_tile(side, i);
        let depth = edge_depth(seed, ox + x as i64, oy + y as i64, mass) * corner_taper(i);
        let depth = depth.max(floor) * exit_clearance(exits, x, y);
        let from_near = near + i.saturating_sub(2) as f64 * 3.0;
        let from_far = far + 47usize.saturating_sub(i) as f64 * 3.0;
        depth.min(from_near).min(from_far)
    })
}

/// How deep a mass may reach beside an opening before it would wall the tile inside it.
fn depth_beside(opening: u64, from_low: bool) -> f64 {
    if opening == 0 {
        f64::INFINITY
    } else if from_low {
        f64::from(opening.trailing_zeros()) - 1.0
    } else {
        f64::from(opening.leading_zeros()) - 15.0
    }
}

/// Recedes a mass within 3 tiles of an exit, so that it opens as a mouth.
fn exit_clearance(exits: Exits, x: usize, y: usize) -> f64 {
    let near = |side: usize, reach: usize| {
        (0..SIZE).filter(|&i| exits[side] >> i & 1 == 1).any(|i| {
            let (ex, ey) = border_tile(side, i);
            ex.abs_diff(x).max(ey.abs_diff(y)) <= reach
        })
    };
    let distance = (0..3).find(|&reach| (0..4).any(|side| near(side, reach)));
    distance.map_or(1.0, |d| (d as f64 / 3.0).sqrt())
}

/// A free-standing filled ellipse, in room coordinates.
struct Lump {
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
}

impl Lump {
    const CELL: i64 = 8;

    /// Rolled from its cell's world coordinates, so both sides of a border see the same lump.
    fn in_cell(seed: u64, ix: i64, iy: i64, (ox, oy): (i64, i64)) -> Option<Self> {
        if lattice(seed, ix, iy) >= 0.4 {
            return None;
        }
        let radius = 1.3 + 2.3 * lattice(seed, ix + 0x1000, iy + 0x1000).powi(2);
        let stretch = 1.35f64.sqrt();
        let (long, short) = (radius * stretch, radius / stretch);
        let upright = lattice(seed, ix + 0x3000, iy + 0x3000) < 0.5;
        let at = |cell: i64, roll: f64, origin: i64| {
            (cell as f64 + roll) * Self::CELL as f64 - origin as f64
        };
        Some(Self {
            cx: at(ix, lattice(seed, ix + 0x2000, iy), ox),
            cy: at(iy, lattice(seed, ix, iy + 0x2000), oy),
            rx: if upright { short } else { long },
            ry: if upright { long } else { short },
        })
    }

    fn covers(&self, x: usize, y: usize) -> bool {
        ((x as f64 - self.cx) / self.rx).powi(2) + ((y as f64 - self.cy) / self.ry).powi(2) <= 1.0
    }
}

fn lumps_near(seed: u64, name: RoomName) -> Vec<Lump> {
    let origin = world_origin(name);
    let cells = |from: i64| {
        from.div_euclid(Lump::CELL) - 2..=(from + LAST as i64).div_euclid(Lump::CELL) + 2
    };
    cells(origin.0)
        .flat_map(|ix| cells(origin.1).map(move |iy| (ix, iy)))
        .filter_map(|(ix, iy)| Lump::in_cell(seed, ix, iy, origin))
        .collect()
}

const fn tile_bit(x: usize, y: usize) -> Rows {
    let mut rows = [0; SIZE];
    rows[y] = 1 << x;
    rows
}

/// Breaches the thinnest seal between the open lane and each exit a mass has cut off.
fn connect_exits(walls: &mut Rows, exits: Exits) {
    let throats: Vec<(usize, usize)> = (0..4)
        .flat_map(|side| {
            (0..SIZE).filter(move |&i| exits[side] >> i & 1 == 1).map(move |i| (side, i))
        })
        .map(|(side, i)| border_tile(side, i))
        .map(|(x, y)| (x.clamp(1, LAST - 1), y.clamp(1, LAST - 1)))
        .collect();
    let open = invert(walls);
    let areas = throats.iter().map(|&(x, y)| flood(&open, tile_bit(x, y), false));
    let area = |rows: &Rows| rows.iter().map(|row| row.count_ones()).sum::<u32>();
    let Some(mut reached) = areas.max_by_key(area) else {
        return;
    };
    for (x, y) in throats {
        if reached[y] >> x & 1 == 0 {
            carve_to(walls, &mut reached, (x, y));
        }
    }
}

/// Clears the shortest orthogonal path from `start` to `reached`, never through the border.
fn carve_to(walls: &mut Rows, reached: &mut Rows, start: (usize, usize)) {
    let mut previous = [[None; SIZE]; SIZE];
    previous[start.1][start.0] = Some(start);
    let mut queue = VecDeque::from([start]);
    while let Some((x, y)) = queue.pop_front() {
        if reached[y] >> x & 1 == 1 {
            let mut at = (x, y);
            while let Some(next) = previous[at.1][at.0] {
                walls[at.1] &= !(1 << at.0);
                reached[at.1] |= 1 << at.0;
                if next == at {
                    break;
                }
                at = next;
            }
            return;
        }
        for (nx, ny) in [(x, y - 1), (x, y + 1), (x - 1, y), (x + 1, y)] {
            if BORDER[ny] >> nx & 1 == 0 && previous[ny][nx].is_none() {
                previous[ny][nx] = Some((x, y));
                queue.push_back((nx, ny));
            }
        }
    }
}

/// Walls off ground the exits cannot reach; a room sealed all around keeps its own.
fn fill_unreachable(walls: &mut Rows) {
    let open = invert(walls);
    let exits: Rows = std::array::from_fn(|y| open[y] & BORDER[y]);
    if exits != [0; SIZE] {
        *walls = invert(&flood(&open, exits, true));
    }
}
