use std::{borrow::Cow, cmp::Ordering, collections::BTreeMap};

use overtick_types::{Pos, ROOM_SIZE, RoomName, Terrain};
use rustc_hash::FxHashMap;

use crate::{
    coords::{MAX_ROOMS_HARD_CAP, NODES_PER_ROOM, WALL, WPos, room_name_from_plane},
    cost_matrix::{Quads, RoomDecision},
    grid::{Grid, tile},
    heap::Open,
    jps::{JumpGoal, border_neighbors, heuristic, is_blocked_edge_step},
};

const BLOCKED_ROOM: u8 = u8::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldPos {
    pub room: RoomName,
    pub pos: Pos,
}

impl WorldPos {
    #[must_use]
    pub const fn new(room: RoomName, pos: Pos) -> Self {
        Self { room, pos }
    }

    #[must_use]
    pub const fn global_x(self) -> i32 {
        (self.room.wx as i32) * (ROOM_SIZE as i32) + (self.pos.x() as i32)
    }

    #[must_use]
    pub const fn global_y(self) -> i32 {
        (self.room.wy as i32) * (ROOM_SIZE as i32) + (self.pos.y() as i32)
    }

    #[must_use]
    pub const fn chebyshev_distance(self, other: Self) -> u32 {
        let dx = self.global_x().abs_diff(other.global_x());
        let dy = self.global_y().abs_diff(other.global_y());
        if dx > dy { dx } else { dy }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Goal {
    pub pos: WorldPos,
    pub range: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchOpts {
    pub plain_cost: u8,
    pub swamp_cost: u8,
    pub flee: bool,
    pub max_ops: u32,
    pub max_rooms: usize,
    pub max_cost: u32,
    pub heuristic_weight: f64,
}

impl SearchOpts {
    /// Within the bounds the native search holds them to.
    #[must_use]
    pub fn clamped(&self) -> Self {
        Self {
            plain_cost: self.plain_cost.clamp(1, 254),
            swamp_cost: self.swamp_cost.clamp(1, 254),
            flee: self.flee,
            max_ops: self.max_ops.max(1),
            max_rooms: self.max_rooms.clamp(1, MAX_ROOMS_HARD_CAP),
            max_cost: self.max_cost.max(1),
            heuristic_weight: if self.heuristic_weight.is_nan() {
                1.2
            } else {
                self.heuristic_weight.clamp(1.0, 9.0)
            },
        }
    }
}

impl Default for SearchOpts {
    fn default() -> Self {
        Self {
            plain_cost: 1,
            swamp_cost: 5,
            flee: false,
            max_ops: 2000,
            max_rooms: 16,
            max_cost: u32::MAX,
            heuristic_weight: 1.2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub path: Vec<WorldPos>,
    pub ops: u32,
    pub cost: u32,
    pub incomplete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchAbort {
    CallbackAborted,
    MissingTerrain(RoomName),
}

impl SearchAbort {
    /// What official `PathFinder.search` throws, as `Error`, for [`Self::MissingTerrain`].
    pub const MISSING_TERRAIN: &str = "Could not load terrain data";
}

pub trait TerrainProvider {
    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>>;
}

impl TerrainProvider for BTreeMap<RoomName, Terrain> {
    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
        self.get(&room).map(Cow::Borrowed)
    }
}

/// A search's memory, kept between searches so a later one allocates nothing it has had before.
#[derive(Default)]
struct Buffers {
    // Lookup-only map (never iterated) so room allocation order remains strictly deterministic.
    room_map: FxHashMap<(u32, u32), u8>,
    rooms: Vec<RoomBase>,
    grids: Vec<Grid>,
    open: Open,
    /// Each terrain byte's four tile costs under the `look_table` they were made for.
    quads: ([u8; 4], Quads),
}

/// `search` and `search_checked` with their memory kept: one per thread that searches often.
#[derive(Default)]
pub struct PathFinder(Buffers);

impl std::fmt::Debug for PathFinder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PathFinder")
    }
}

impl PathFinder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Like [`search`], reusing this finder's memory.
    pub fn search<'m, T, F>(
        &mut self,
        origin: WorldPos,
        goals: &[Goal],
        opts: &SearchOpts,
        terrains: &T,
        room_callback: F,
    ) -> SearchResult
    where
        T: TerrainProvider,
        F: FnMut(RoomName) -> RoomDecision<'m>,
    {
        run_search(&mut self.0, origin, goals, opts, terrains, room_callback, false).unwrap_or_else(
            |_| SearchResult { path: Vec::new(), ops: 0, cost: 0, incomplete: true },
        )
    }

    /// Like [`search_checked`], reusing this finder's memory.
    pub fn search_checked<'m, T, F>(
        &mut self,
        origin: WorldPos,
        goals: &[Goal],
        opts: &SearchOpts,
        terrains: &T,
        room_callback: F,
    ) -> Result<SearchResult, SearchAbort>
    where
        T: TerrainProvider,
        F: FnMut(RoomName) -> RoomDecision<'m>,
    {
        run_search(&mut self.0, origin, goals, opts, terrains, room_callback, true)
    }
}

#[derive(Clone, Copy)]
struct RoomBase {
    base_x: u32,
    base_y: u32,
}

impl RoomBase {
    #[inline]
    const fn pos(self, tile: u32) -> WPos {
        WPos { x: (tile & 63) + self.base_x, y: (tile >> 6 & 63) + self.base_y }
    }
}

/// What makes the priority of a node.
struct Aim {
    goals: Vec<JumpGoal>,
    flee: bool,
    weight: f64,
}

impl Aim {
    #[inline]
    fn heuristic(&self, pos: WPos) -> u32 {
        heuristic(&self.goals, self.flee, pos)
    }

    /// Official `heuristic * weight` as an integer.
    #[inline]
    fn weighted(&self, h: u32) -> u32 {
        (f64::from(h) * self.weight) as i64 as u32
    }

    /// Official `push_node`.
    #[inline(always)]
    fn push(&self, open: &mut Open, parent: u32, node: u32, pos: WPos, g_cost: u32) {
        open.push(node, parent, g_cost, || self.weighted(self.heuristic(pos)));
    }
}

/// One step of official `path_finder_t::jps`, away from a tile reached along `(dx, dy)`.
trait Expand {
    fn look(&mut self, dx: i32, dy: i32) -> u8;
    /// Which way the border is, if the tile is next to one.
    fn border(&self) -> (i32, i32);
    /// Opens the neighbor.
    fn step(&mut self, dx: i32, dy: i32);
    /// Official `jump_neighbor`: opens the neighbor, or where a jump over it ends.
    fn straight(&mut self, dx: i32, dy: i32);
    fn diagonal(&mut self, dx: i32, dy: i32, cost: u8);

    #[inline]
    fn expand(&mut self, dx: i32, dy: i32) {
        let cost = self.look(0, 0);
        let (border_dx, border_dy) = self.border();
        if dx != 0 {
            self.along(dx, 0, border_dy != 0);
        }
        if dy != 0 {
            self.along(0, dy, border_dx != 0);
        }
        if dx == 0 {
            for side in [1, -1] {
                self.turn((side, 0), (side, dy), border_dx == side, cost);
            }
        } else if dy == 0 {
            for side in [1, -1] {
                self.turn((0, side), (dx, side), border_dy == side, cost);
            }
        } else {
            self.diagonal(dx, dy, cost);
            self.turn((-dx, 0), (-dx, dy), false, cost);
            self.turn((0, -dy), (dx, -dy), false, cost);
        }
    }

    /// Along a border official jumps no further than the neighbor.
    #[inline]
    fn along(&mut self, dx: i32, dy: i32, is_beside_border: bool) {
        if is_beside_border { self.step(dx, dy) } else { self.straight(dx, dy) }
    }

    /// Goes `to` a side past `beside`, if the way there does not lead over tiles like this one.
    #[inline]
    fn turn(&mut self, beside: (i32, i32), to: (i32, i32), is_border: bool, cost: u8) {
        if is_border || self.look(beside.0, beside.1) != cost {
            self.diagonal(to.0, to.1, cost);
        }
    }
}

/// From a tile inside a room, where nothing leads out of it.
struct Inside<'a> {
    open: &'a mut Open,
    aim: &'a Aim,
    grid: &'a mut Grid,
    base: RoomBase,
    node: u32,
    x: u32,
    y: u32,
    g_cost: u32,
}

impl Inside<'_> {
    /// Opens the tile `steps` away, over tiles that cost `cost`.
    // Copies of this in every caller cost more than the calls, natively and in V8.
    #[inline(never)]
    fn open(&mut self, dx: i32, dy: i32, steps: u32, cost: u8) {
        let x = self.x.wrapping_add_signed(dx * steps as i32);
        let y = self.y.wrapping_add_signed(dy * steps as i32);
        let g_cost = u32::from(cost)
            .wrapping_mul(steps - 1)
            .wrapping_add(u32::from(self.grid.at(x, y)))
            .wrapping_add(self.g_cost);
        let node = self.node & !(NODES_PER_ROOM as u32 - 1) | tile(x, y);
        let pos = WPos { x: x + self.base.base_x, y: y + self.base.base_y };
        self.aim.push(self.open, self.node, node, pos, g_cost);
    }
}

impl Expand for Inside<'_> {
    #[inline]
    fn look(&mut self, dx: i32, dy: i32) -> u8 {
        self.grid.at(self.x.wrapping_add_signed(dx), self.y.wrapping_add_signed(dy))
    }

    #[inline]
    fn border(&self) -> (i32, i32) {
        (border_delta(self.x), border_delta(self.y))
    }

    #[inline]
    fn step(&mut self, dx: i32, dy: i32) {
        if self.look(dx, dy) != WALL {
            self.open(dx, dy, 1, 0);
        }
    }

    #[inline]
    fn straight(&mut self, dx: i32, dy: i32) {
        if let Some(steps) = self.grid.straight((self.x, self.y), (dx, dy)) {
            let cost = self.look(0, 0);
            self.open(dx, dy, steps, cost);
        }
    }

    #[inline(never)]
    fn diagonal(&mut self, dx: i32, dy: i32, cost: u8) {
        if let Some(steps) = self.grid.diagonal((self.x, self.y), (dx, dy), cost) {
            self.open(dx, dy, steps, cost);
        }
    }
}

/// From a tile on a border, where a look may bring in another room. No jump gets past the first
/// tile here: it is on a border or next to one.
struct OnBorder<'s, 'a, 'm, T: TerrainProvider, F: FnMut(RoomName) -> RoomDecision<'m>> {
    search: &'s mut SearchState<'a, 'm, T, F>,
    node: u32,
    pos: WPos,
    g_cost: u32,
}

impl<'m, T: TerrainProvider, F: FnMut(RoomName) -> RoomDecision<'m>> Expand
    for OnBorder<'_, '_, 'm, T, F>
{
    fn look(&mut self, dx: i32, dy: i32) -> u8 {
        self.search.look(self.pos.add(dx, dy))
    }

    fn border(&self) -> (i32, i32) {
        (border_delta(self.pos.x % 50), border_delta(self.pos.y % 50))
    }

    fn step(&mut self, dx: i32, dy: i32) {
        self.search.step(self.node, self.pos.add(dx, dy), self.g_cost);
    }

    fn straight(&mut self, dx: i32, dy: i32) {
        self.step(dx, dy);
    }

    fn diagonal(&mut self, dx: i32, dy: i32, _: u8) {
        self.step(dx, dy);
    }
}

struct SearchState<'a, 'm, T: TerrainProvider, F: FnMut(RoomName) -> RoomDecision<'m>> {
    aim: Aim,
    opts: SearchOpts,
    look_table: [u8; 4],
    terrains: &'a T,
    room_callback: F,
    hot: (u32, u32, usize),
    buf: &'a mut Buffers,
    abort_on_missing_terrain: bool,
    abort: Option<SearchAbort>,
}

impl<'m, T: TerrainProvider, F: FnMut(RoomName) -> RoomDecision<'m>> SearchState<'_, 'm, T, F> {
    fn prepare_origin(&mut self, origin: WPos) -> Result<Option<u32>, SearchAbort> {
        if self.room_index(origin) == 0 {
            if let Some(err) = self.abort {
                return Err(err);
            }
            return Ok(None);
        }
        Ok(self.index_from_pos(origin))
    }

    fn run(mut self, origin: WorldPos) -> Result<SearchResult, SearchAbort> {
        if self.aim.goals.is_empty() {
            return Ok(SearchResult { path: Vec::new(), ops: 0, cost: 0, incomplete: false });
        }
        let origin = WPos::from_world(origin);
        if self.aim.heuristic(origin) == 0 {
            return Ok(SearchResult { path: Vec::new(), ops: 0, cost: 0, incomplete: false });
        }
        let Some(origin_idx) = self.prepare_origin(origin)? else {
            return Ok(SearchResult { path: Vec::new(), ops: 0, cost: 0, incomplete: true });
        };

        let mut ops_remaining = self.opts.max_ops;
        let mut min_node = origin_idx;
        let mut min_node_h = u32::MAX;
        let mut min_node_g = u32::MAX;

        // Official `pf.cc` leaves `origin` unclosed before `astar`.
        self.astar(origin_idx, origin, 0);
        if let Some(err) = self.abort {
            return Err(err);
        }

        while ops_remaining > 0
            && let Some((index, g_cost)) = self.buf.open.pop()
        {
            let pos = self.pos_from_index(index);
            let h_cost = self.aim.heuristic(pos);

            if h_cost == 0 || h_cost < min_node_h {
                min_node = index;
                min_node_h = h_cost;
                min_node_g = g_cost;
                if h_cost == 0 {
                    break;
                }
            }
            if g_cost.saturating_add(h_cost) > self.opts.max_cost {
                break;
            }

            self.jps(index, pos, g_cost);
            if let Some(err) = self.abort {
                return Err(err);
            }
            ops_remaining -= 1;
        }

        let path = self.reconstruct(origin, min_node);
        Ok(SearchResult {
            path,
            ops: self.opts.max_ops - ops_remaining,
            cost: min_node_g,
            incomplete: min_node_h != 0,
        })
    }

    #[inline]
    fn tile(&mut self, p: WPos) -> (usize, u32, u32) {
        let x = p.x.wrapping_sub(self.hot.0);
        let y = p.y.wrapping_sub(self.hot.1);
        if x < 50 && y < 50 {
            return (self.hot.2, x, y);
        }
        (self.room_index(p), p.x % 50, p.y % 50)
    }

    fn room_index(&mut self, p: WPos) -> usize {
        let (rx, ry) = (p.x / 50, p.y / 50);
        let room = match self.buf.room_map.get(&(rx, ry)).copied() {
            Some(BLOCKED_ROOM) => 0,
            Some(v) => usize::from(v),
            None => self.alloc_room(rx, ry),
        };
        if room != 0 {
            self.hot = (rx * 50, ry * 50, room);
        }
        room
    }

    #[cold]
    fn alloc_room(&mut self, rx: u32, ry: u32) -> usize {
        if self.abort.is_some() || self.buf.rooms.len() >= self.opts.max_rooms {
            return 0;
        }
        let Some(name) = room_name_from_plane(rx, ry) else {
            self.buf.room_map.insert((rx, ry), BLOCKED_ROOM);
            return 0;
        };
        let Some(terrain) = self.terrains.terrain(name) else {
            if self.abort_on_missing_terrain {
                self.abort = Some(SearchAbort::MissingTerrain(name));
            }
            self.buf.room_map.insert((rx, ry), BLOCKED_ROOM);
            return 0;
        };
        let matrix = match (self.room_callback)(name) {
            RoomDecision::Blocked => {
                self.buf.room_map.insert((rx, ry), BLOCKED_ROOM);
                return 0;
            }
            RoomDecision::Abort => {
                self.abort = Some(SearchAbort::CallbackAborted);
                self.buf.room_map.insert((rx, ry), BLOCKED_ROOM);
                return 0;
            }
            RoomDecision::Default => None,
            RoomDecision::Matrix(m) => Some(m),
        };

        let idx = self.buf.rooms.len();
        if self.buf.quads.0 != self.look_table {
            self.buf.quads = (self.look_table, Quads::new(self.look_table));
        }
        if self.buf.grids.len() == idx {
            self.buf.grids.push(Grid::new());
        }
        let (base_x, base_y) = (rx * 50, ry * 50);
        let costs = self.buf.quads.1.tile_costs(&terrain, matrix.as_deref());
        self.buf.grids[idx].fill(&costs, &self.aim.goals, self.aim.flee, (base_x, base_y));
        self.buf.rooms.push(RoomBase { base_x, base_y });
        self.buf.open.room(idx);

        let room_id = self.buf.rooms.len();
        self.buf.room_map.insert((rx, ry), room_id as u8);
        room_id
    }

    #[inline]
    fn index_from_pos(&mut self, p: WPos) -> Option<u32> {
        let (room, x, y) = self.tile(p);
        (room != 0).then(|| ((room - 1) * NODES_PER_ROOM) as u32 | tile(x, y))
    }

    #[inline]
    fn pos_from_index(&self, index: u32) -> WPos {
        self.buf.rooms[index as usize / NODES_PER_ROOM].pos(index)
    }

    #[inline]
    fn look(&mut self, p: WPos) -> u8 {
        let (room, x, y) = self.tile(p);
        if room == 0 { WALL } else { self.buf.grids[room - 1].at(x, y) }
    }

    fn step(&mut self, parent_index: u32, to: WPos, g_cost: u32) {
        let cost = self.look(to);
        if cost != WALL
            && let Some(index) = self.index_from_pos(to)
        {
            let g_cost = g_cost.wrapping_add(u32::from(cost));
            self.aim.push(&mut self.buf.open, parent_index, index, to, g_cost);
        }
    }

    // Official `pf.cc` plain 8-direction expansion used solely for the origin tile.
    fn astar(&mut self, index: u32, pos: WPos, g_cost: u32) {
        const DIRS: [(i32, i32); 8] =
            [(0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)];
        for (dx, dy) in DIRS {
            let n = pos.add(dx, dy);
            if is_blocked_edge_step(pos, n) {
                continue;
            }
            self.step(index, n, g_cost);
        }
    }

    fn jps(&mut self, index: u32, pos: WPos, g_cost: u32) {
        let parent = self.pos_from_index(self.buf.open.parent(index));
        let dx = sign_diff(pos.x, parent.x);
        let dy = sign_diff(pos.y, parent.y);

        let (x, y) = (index & 63, index >> 6 & 63);
        if (1..49).contains(&x) && (1..49).contains(&y) {
            let room = index as usize / NODES_PER_ROOM;
            let base = self.buf.rooms[room];
            let Buffers { grids, open, .. } = &mut *self.buf;
            let grid = &mut grids[room];
            Inside { open, aim: &self.aim, grid, base, node: index, x, y, g_cost }.expand(dx, dy);
        } else if let Some((neighbors, count)) =
            border_neighbors(pos, dx, dy).filter(|(_, c)| *c != 0)
        {
            for &n in &neighbors[..count] {
                self.step(index, n, g_cost);
            }
        } else {
            OnBorder { search: self, node: index, pos, g_cost }.expand(dx, dy);
        }
    }

    fn reconstruct(&self, origin: WPos, end_node: u32) -> Vec<WorldPos> {
        let mut path = Vec::new();
        let mut index = end_node;
        let mut pos = self.pos_from_index(index);
        while pos != origin {
            if let Some(wp) = pos.to_world() {
                path.push(wp);
            }
            index = self.buf.open.parent(index);
            let next = self.pos_from_index(index);
            if next.range_to(pos) > 1 {
                push_interpolated(&mut path, pos, next);
            }
            pos = next;
        }
        path.reverse();
        path
    }
}

fn push_interpolated(path: &mut Vec<WorldPos>, mut pos: WPos, next: WPos) {
    let dx = (i64::from(next.x) - i64::from(pos.x)).signum() as i32;
    let dy = (i64::from(next.y) - i64::from(pos.y)).signum() as i32;
    loop {
        pos = pos.add(dx, dy);
        if let Some(wp) = pos.to_world() {
            path.push(wp);
        }
        if pos.range_to(next) <= 1 {
            break;
        }
    }
}

#[inline]
fn sign_diff(a: u32, b: u32) -> i32 {
    match a.cmp(&b) {
        Ordering::Greater => 1,
        Ordering::Less => -1,
        Ordering::Equal => 0,
    }
}

#[inline]
fn border_delta(v: u32) -> i32 {
    match v {
        1 => -1,
        48 => 1,
        _ => 0,
    }
}

fn run_search<'m, T, F>(
    buf: &mut Buffers,
    origin: WorldPos,
    goals: &[Goal],
    opts: &SearchOpts,
    terrains: &T,
    room_callback: F,
    abort_on_missing_terrain: bool,
) -> Result<SearchResult, SearchAbort>
where
    T: TerrainProvider,
    F: FnMut(RoomName) -> RoomDecision<'m>,
{
    let clamped_opts = opts.clamped();
    let (plain_cost, swamp_cost) = (clamped_opts.plain_cost, clamped_opts.swamp_cost);
    let goals =
        goals.iter().map(|g| JumpGoal { pos: WPos::from_world(g.pos), range: g.range }).collect();
    let aim = Aim { goals, flee: opts.flee, weight: clamped_opts.heuristic_weight };
    buf.room_map.clear();
    buf.rooms.clear();
    buf.open.clear();
    let state = SearchState {
        aim,
        opts: clamped_opts,
        look_table: [plain_cost, WALL, swamp_cost, WALL],
        terrains,
        room_callback,
        hot: (0, 0, 0),
        buf,
        abort_on_missing_terrain,
        abort: None,
    };
    state.run(origin)
}

/// Runs official Screeps JPS (`PathFinder.search`) across one or more rooms.
pub fn search<'m, T, F>(
    origin: WorldPos,
    goals: &[Goal],
    opts: &SearchOpts,
    terrains: &T,
    room_callback: F,
) -> SearchResult
where
    T: TerrainProvider,
    F: FnMut(RoomName) -> RoomDecision<'m>,
{
    PathFinder::new().search(origin, goals, opts, terrains, room_callback)
}

/// Strict variant matching `@screeps/driver` `pf.cc`: aborts on callback errors or missing terrain.
pub fn search_checked<'m, T, F>(
    origin: WorldPos,
    goals: &[Goal],
    opts: &SearchOpts,
    terrains: &T,
    room_callback: F,
) -> Result<SearchResult, SearchAbort>
where
    T: TerrainProvider,
    F: FnMut(RoomName) -> RoomDecision<'m>,
{
    PathFinder::new().search_checked(origin, goals, opts, terrains, room_callback)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use overtick_types::{Pos, RoomName, Terrain, TileTerrain};

    use super::{Goal, SearchOpts, WorldPos, search};
    use crate::cost_matrix::{CostMatrix, RoomDecision};

    fn room(name: &str) -> RoomName {
        name.parse().unwrap()
    }

    fn pos(x: u8, y: u8) -> Pos {
        Pos::new(x, y).unwrap()
    }

    fn three_walled_rooms() -> BTreeMap<RoomName, Terrain> {
        let names = [room("E0S0"), room("E1S0"), room("E2S0")];
        let mut terrains = BTreeMap::new();
        for (i, r) in names.into_iter().enumerate() {
            let mut t = Terrain::plain();
            for k in 0..50u8 {
                t.set(pos(k, 0), TileTerrain::Wall);
                t.set(pos(k, 49), TileTerrain::Wall);
                if i == 0 {
                    t.set(pos(0, k), TileTerrain::Wall);
                }
                if i == 2 {
                    t.set(pos(49, k), TileTerrain::Wall);
                }
            }
            terrains.insert(r, t);
        }
        terrains
    }

    #[test]
    fn avoids_swamp_and_walls_and_prefers_road_over_wall() {
        let r = room("W1N1");
        let mut terrain = Terrain::plain();
        for y in 8..=12 {
            terrain.set(pos(12, y), TileTerrain::Wall);
        }
        terrain.set(pos(11, 10), TileTerrain::Swamp);
        let mut terrains = BTreeMap::new();
        terrains.insert(r, terrain);

        let mut cm = CostMatrix::new();
        cm.set(pos(12, 10), 1);

        let res = search(
            WorldPos::new(r, pos(10, 10)),
            &[Goal { pos: WorldPos::new(r, pos(14, 10)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |_| RoomDecision::Matrix(std::borrow::Cow::Borrowed(&cm)),
        );
        assert!(!res.incomplete);
        assert_eq!(res.path.last().copied(), Some(WorldPos::new(r, pos(14, 10))));
        assert!(res.path.contains(&WorldPos::new(r, pos(12, 10))));
        assert_eq!(res.cost, 4);
    }

    #[test]
    fn crosses_room_boundaries_and_respects_blocked_rooms() {
        let w1n1 = room("W1N1");
        let w0n1 = room("W0N1");
        let mut terrains = BTreeMap::new();
        terrains.insert(w1n1, Terrain::plain());
        terrains.insert(w0n1, Terrain::plain());

        let origin = WorldPos::new(w1n1, pos(47, 25));
        let goal = Goal { pos: WorldPos::new(w0n1, pos(2, 25)), range: 0 };

        let ok =
            search(origin, &[goal], &SearchOpts::default(), &terrains, |_| RoomDecision::Default);
        assert!(!ok.incomplete);
        assert_eq!(ok.path.last().copied(), Some(goal.pos));
        // Official `pf.cc` charges the destination exit tile cost when stepping across a border.
        assert_eq!(ok.cost, 5);
        let crossed = ok.path.windows(2).any(|w| {
            w[0].room == w1n1
                && w[0].pos.x() == 49
                && w[1].room == w0n1
                && w[1].pos.x() == 0
                && w[0].pos.y() == w[1].pos.y()
        });
        assert!(crossed, "expected room boundary crossing, got {:?}", ok.path);

        let mut walled = Terrain::plain();
        for y in 0..50 {
            if y != 25 {
                walled.set(pos(49, y), TileTerrain::Wall);
            }
        }
        terrains.insert(w1n1, walled);
        let forced =
            search(origin, &[goal], &SearchOpts::default(), &terrains, |_| RoomDecision::Default);
        assert!(!forced.incomplete);
        assert!(forced.path.contains(&WorldPos::new(w1n1, pos(49, 25))));
        assert!(forced.path.contains(&WorldPos::new(w0n1, pos(0, 25))));

        let blocked = search(origin, &[goal], &SearchOpts::default(), &terrains, |rn| {
            if rn == w0n1 { RoomDecision::Blocked } else { RoomDecision::Default }
        });
        assert!(blocked.incomplete);
        assert!(blocked.path.iter().all(|wp| wp.room == w1n1));
    }

    #[test]
    fn flee_moves_outside_threat_range() {
        let r = room("W1N1");
        let mut terrains = BTreeMap::new();
        terrains.insert(r, Terrain::plain());

        let origin = WorldPos::new(r, pos(25, 25));
        let threat = WorldPos::new(r, pos(26, 25));
        let opts = SearchOpts { flee: true, ..SearchOpts::default() };

        let res = search(origin, &[Goal { pos: threat, range: 5 }], &opts, &terrains, |_| {
            RoomDecision::Default
        });
        assert!(!res.incomplete);
        let dest = res.path.last().copied().unwrap();
        assert!(dest.chebyshev_distance(threat) >= 5);
        assert_eq!(res.path.len(), 4);
    }

    #[test]
    fn max_ops_returns_best_incomplete_path() {
        let r = room("W1N1");
        let mut terrain = Terrain::plain();
        // Alternating wall baffles prevent JPS from jumping straight to the goal within 5 ops.
        for (i, x) in [10u8, 16, 22, 28, 34, 40].into_iter().enumerate() {
            let gap = if i % 2 == 0 { 44 } else { 6 };
            for y in 1..49 {
                if y != gap {
                    terrain.set(pos(x, y), TileTerrain::Wall);
                }
            }
        }
        let mut terrains = BTreeMap::new();
        terrains.insert(r, terrain);

        let opts = SearchOpts { max_ops: 5, ..SearchOpts::default() };
        let res = search(
            WorldPos::new(r, pos(5, 5)),
            &[Goal { pos: WorldPos::new(r, pos(45, 45)), range: 0 }],
            &opts,
            &terrains,
            |_| RoomDecision::Default,
        );
        assert!(res.incomplete);
        assert_eq!(res.ops, 5);
        assert!(!res.path.is_empty());
    }

    #[test]
    fn forbids_sliding_along_exit_edges_and_clamps_costs() {
        let r = room("W1N1");
        let mut terrain = Terrain::plain();
        for y in 20..=30 {
            terrain.set(pos(48, y), TileTerrain::Wall);
        }
        let mut terrains = BTreeMap::new();
        terrains.insert(r, terrain);

        let res = search(
            WorldPos::new(r, pos(47, 24)),
            &[Goal { pos: WorldPos::new(r, pos(47, 27)), range: 0 }],
            &SearchOpts {
                plain_cost: 255,
                swamp_cost: 0,
                heuristic_weight: f64::NAN,
                max_rooms: 1,
                ..SearchOpts::default()
            },
            &terrains,
            |_| RoomDecision::Default,
        );
        assert!(!res.incomplete);
        assert!(res.path.iter().all(|wp| !wp.pos.is_edge()));
    }

    // Golden ops/cost/length recorded from the official Screeps native PathFinder addon (v11).
    #[test]
    fn official_three_rooms_golden_ops_and_cost() {
        let terrains = three_walled_rooms();
        let origin = WorldPos::new(room("E0S0"), pos(10, 25));
        let goal = Goal { pos: WorldPos::new(room("E2S0"), pos(40, 25)), range: 0 };

        for (weight, expected_ops) in [(1.2, 30u32), (1.0, 138), (2.0, 66), (3.0, 94), (9.0, 96)] {
            let opts =
                SearchOpts { max_rooms: 3, heuristic_weight: weight, ..SearchOpts::default() };
            let res = search(origin, &[goal], &opts, &terrains, |_| RoomDecision::Default);
            assert_eq!(
                (res.ops, res.cost, res.path.len(), res.incomplete),
                (expected_ops, 130, 130, false),
                "heuristic_weight={weight}"
            );
        }
    }

    // Golden ops/cost/length recorded from the official Screeps native PathFinder addon (v11).
    #[test]
    fn official_walled_corridor_golden_ops_and_cost() {
        let terrains = three_walled_rooms();
        let e0s0 = room("E0S0");
        let mut wall_cm = CostMatrix::new();
        for y in 1..49 {
            if y != 2 {
                wall_cm.set(pos(30, y), CostMatrix::IMPASSABLE);
            }
        }
        let res = search(
            WorldPos::new(e0s0, pos(49, 25)),
            &[Goal { pos: WorldPos::new(e0s0, pos(5, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |rn| {
                if rn == e0s0 {
                    RoomDecision::Matrix(std::borrow::Cow::Borrowed(&wall_cm))
                } else {
                    RoomDecision::Default
                }
            },
        );
        assert_eq!((res.ops, res.cost, res.path.len(), res.incomplete), (63, 48, 48, false));
    }

    #[test]
    fn official_sixty_four_rooms_in_a_line() {
        let mut corridor = Terrain::plain();
        for x in 0..50 {
            corridor.set(pos(x, 0), TileTerrain::Wall);
            corridor.set(pos(x, 49), TileTerrain::Wall);
        }
        let mut terrains = BTreeMap::new();
        for wx in -65..=65i16 {
            terrains.insert(RoomName::from_coords(wx, 0), corridor.clone());
        }
        let opts = SearchOpts { max_rooms: 64, max_ops: 1_000_000, ..SearchOpts::default() };

        for dir in [1i16, -1] {
            let origin = WorldPos::new(RoomName::from_coords(0, 0), pos(25, 25));
            let goal = Goal {
                pos: WorldPos::new(RoomName::from_coords(100 * dir, 0), pos(25, 25)),
                range: 0,
            };
            let mut entered = 0usize;
            let res = search(origin, &[goal], &opts, &terrains, |rn| {
                if rn.wx * dir < 0 {
                    return RoomDecision::Blocked;
                }
                entered += 1;
                RoomDecision::Default
            });
            assert_eq!(entered, 64);
            assert!(res.incomplete);
            assert_eq!(res.path.last().map(|wp| (wp.room.wx, wp.room.wy)), Some((63 * dir, 0)));
        }
    }

    #[test]
    fn official_corridor_jump_and_boxed_origin() {
        let r = room("E0S0");
        let mut corridor = Terrain::plain();
        for x in 1..49 {
            corridor.set(pos(x, 24), TileTerrain::Wall);
            corridor.set(pos(x, 26), TileTerrain::Wall);
        }
        let mut terrains = BTreeMap::new();
        terrains.insert(r, corridor);

        let straight = search(
            WorldPos::new(r, pos(5, 25)),
            &[Goal { pos: WorldPos::new(r, pos(45, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |_| RoomDecision::Default,
        );
        assert_eq!(
            (straight.ops, straight.cost, straight.path.len(), straight.incomplete),
            (1, 40, 40, false)
        );

        let mut boxed = Terrain::plain();
        for dx in -1i8..=1 {
            for dy in -1i8..=1 {
                if dx != 0 || dy != 0 {
                    boxed.set(pos((25 + dx) as u8, (25 + dy) as u8), TileTerrain::Wall);
                }
            }
        }
        terrains.insert(r, boxed);
        let trapped = search(
            WorldPos::new(r, pos(25, 25)),
            &[Goal { pos: WorldPos::new(r, pos(30, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |_| RoomDecision::Default,
        );
        assert!(trapped.path.is_empty());
        assert_eq!((trapped.ops, trapped.cost, trapped.incomplete), (0, u32::MAX, true));
    }

    #[test]
    fn max_cost_cutoff_and_jps_cost_transition() {
        let r = room("E0S0");
        let mut terrains = BTreeMap::new();
        terrains.insert(r, Terrain::plain());

        // Official `pf.cc` updates `min_node` before checking `g_cost + h_cost > max_cost`.
        let capped = search(
            WorldPos::new(r, pos(10, 25)),
            &[Goal { pos: WorldPos::new(r, pos(20, 25)), range: 0 }],
            &SearchOpts { max_cost: 5, ..SearchOpts::default() },
            &terrains,
            |_| RoomDecision::Default,
        );
        assert!(capped.incomplete);
        assert_eq!(capped.path.len(), 1);
        assert_eq!(capped.path[0].pos.x(), 11);
        assert_eq!(capped.cost, 1);

        // Reaching goal with `g_cost > max_cost` still returns complete path (`h_cost == 0` first).
        let reached = search(
            WorldPos::new(r, pos(10, 25)),
            &[Goal { pos: WorldPos::new(r, pos(11, 25)), range: 0 }],
            &SearchOpts { plain_cost: 10, max_cost: 5, ..SearchOpts::default() },
            &terrains,
            |_| RoomDecision::Default,
        );
        assert!(!reached.incomplete);
        assert_eq!(reached.path, vec![WorldPos::new(r, pos(11, 25))]);
        assert_eq!(reached.cost, 10);

        // `search_checked` aborts immediately on `RoomDecision::Abort` or missing terrain.
        let aborted = super::search_checked(
            WorldPos::new(r, pos(10, 25)),
            &[Goal { pos: WorldPos::new(r, pos(20, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |_| RoomDecision::Abort,
        );
        assert_eq!(aborted, Err(super::SearchAbort::CallbackAborted));

        let missing_room = room("E9S9");
        let missing = super::search_checked(
            WorldPos::new(missing_room, pos(10, 25)),
            &[Goal { pos: WorldPos::new(missing_room, pos(20, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |_| RoomDecision::Default,
        );
        assert_eq!(missing, Err(super::SearchAbort::MissingTerrain(missing_room)));

        // Diagonal jump across a cost-transition stripe must notice the cheaper corridor
        let mut cm = CostMatrix::new();
        for x in 15..=30 {
            for y in 15..=30 {
                cm.set(pos(x, y), 10);
            }
        }
        // Carve a cheap cost-1 road through (20, 20) -> (25, 20)
        for x in 15..=30 {
            cm.set(pos(x, 20), 1);
        }
        let res = search(
            WorldPos::new(r, pos(15, 22)),
            &[Goal { pos: WorldPos::new(r, pos(30, 22)), range: 0 }],
            &SearchOpts { plain_cost: 10, swamp_cost: 10, ..SearchOpts::default() },
            &terrains,
            |_| RoomDecision::Matrix(std::borrow::Cow::Borrowed(&cm)),
        );
        assert!(!res.incomplete);
        assert!(res.cost < 150, "must route through the cheap road, got cost={}", res.cost);
    }

    fn assert_native(res: &super::SearchResult, ops: u32, cost: u32, len: usize, last: (u8, u8)) {
        assert_eq!((res.ops, res.cost, res.incomplete, res.path.len()), (ops, cost, false, len));
        assert_eq!(res.path.last().map(|wp| (wp.pos.x(), wp.pos.y())), Some(last));
    }

    // Expected values are from driver native pf.cc.
    #[test]
    fn border_tile_with_zero_border_neighbors_falls_through_to_jps() {
        let r = room("E0N0");
        let mut terrains = BTreeMap::new();
        terrains.insert(r, Terrain::plain());
        terrains.insert(room("E0N1"), Terrain::plain());
        let one_room = SearchOpts { max_rooms: 1, ..SearchOpts::default() };
        let run = |goals: &[(u8, u8)], from: (u8, u8), opts: &SearchOpts| {
            let goals: Vec<_> = goals
                .iter()
                .map(|&(x, y)| Goal { pos: WorldPos::new(r, pos(x, y)), range: 0 })
                .collect();
            search(WorldPos::new(r, pos(from.0, from.1)), &goals, opts, &terrains, |_| {
                RoomDecision::Default
            })
        };

        let res = run(&[(10, 0)], (0, 0), &one_room);
        assert_native(&res, 20, 10, 10, (10, 0));
        assert!(res.path[..9].iter().all(|wp| wp.pos.y() == 1));

        let res = run(&[(13, 33), (34, 38)], (0, 0), &SearchOpts { plain_cost: 246, ..one_room });
        assert_native(&res, 156, 8118, 33, (13, 33));

        let res = run(&[(20, 30)], (49, 49), &SearchOpts { plain_cost: 3, ..one_room });
        assert_native(&res, 100, 87, 29, (20, 30));
    }

    #[test]
    fn missing_terrain_aborts_before_room_callback() {
        let r = room("E0N0");
        let mut terrains = BTreeMap::new();
        terrains.insert(r, Terrain::plain());
        let mut calls = Vec::new();
        let res = super::search_checked(
            WorldPos::new(r, pos(48, 25)),
            &[Goal { pos: WorldPos::new(room("E1N0"), pos(2, 25)), range: 0 }],
            &SearchOpts::default(),
            &terrains,
            |rn| {
                calls.push(rn);
                if rn == r { RoomDecision::Default } else { RoomDecision::Blocked }
            },
        );
        assert_eq!(res, Err(super::SearchAbort::MissingTerrain(room("E1N0"))));
        assert_eq!(calls, [r]);
    }

    /// Golden from the official module.
    #[test]
    fn flee_priorities_wrap_around_as_official() {
        let mut terrain = Terrain::from_screeps_str(&"1".repeat(2500)).unwrap();
        for (x, y) in (20..28).flat_map(|x| (20..28).map(move |y| (x, y))) {
            terrain.set(pos(x, y), TileTerrain::Plain);
        }
        terrain.set(pos(22, 24), TileTerrain::Swamp);
        let r = room("W1N1");
        let goal = Goal { pos: WorldPos::new(r, pos(22, 25)), range: i32::MAX as u32 };
        let opts = SearchOpts {
            flee: true,
            heuristic_weight: 2.0,
            max_rooms: 1,
            max_ops: 2000,
            ..SearchOpts::default()
        };
        let terrains = BTreeMap::from([(r, terrain)]);
        let origin = WorldPos::new(r, pos(24, 21));
        let res = search(origin, &[goal], &opts, &terrains, |_| RoomDecision::Default);
        assert_eq!(res.ops, 12);
    }
}
