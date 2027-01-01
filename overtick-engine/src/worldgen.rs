mod terrain;

use std::collections::BTreeSet;

use overtick_types::{
    Direction, Mineral, ObjId, Pos, ResourceType, RoomName, Source, Store, Structure,
    StructureData, StructureType, Terrain, TileTerrain,
    constants::{
        MINERAL_DENSITY, MINERAL_DENSITY_PROBABILITY, SOURCE_ENERGY_KEEPER_CAPACITY,
        SOURCE_ENERGY_NEUTRAL_CAPACITY, TERMINAL_NODE_BLOCKER_CLEARANCE, TERMINAL_NODE_HITS,
    },
};
use rayon::prelude::*;

use self::terrain::{Exits, highway_terrain, natural_terrain, plan_exits};
use crate::{
    director::room_object_positions,
    processor::terminal_nodes::find_terminal_node_position,
    state::{RoomIdGen, RoomState, World},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomKind {
    Highway,
    Center,
    SourceKeeper,
    Normal,
}

/// Configuration for deterministic Screeps sector generation (single or `WxH` multi-sector).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectorConfig {
    pub seed: u64,
    pub origin_wx: i16,
    pub origin_wy: i16,
    pub width: u16,
    pub height: u16,
    /// Link Center rooms (`x%10==5, y%10==5`) across sectors with bidirectional `Portal`s; off by
    /// default, for tests of a bot that uses them.
    pub enable_portals: bool,
    /// Spawn a `KeeperLair` on non-crossroads Highway rooms (Season 12 highway keepers).
    pub enable_highway_lairs: bool,
}

impl SectorConfig {
    /// Builds a `sectors_x × sectors_y` world around the corner of `E0S0`, an odd sector lying
    /// east or north, bounded on all 4 sides by highways.
    ///
    /// Each side of the axes has its own highway along them (`W0` beside `E0`), as in the official
    /// world: 1 sector is 11 rooms wide, 2 are 22, 3 are 32 and 4 are 42.
    #[must_use]
    pub fn multi_sector(sectors_x: u8, sectors_y: u8, seed: u64) -> Self {
        let rooms = |sectors: u8| if sectors == 0 { 0 } else { u16::from(sectors) * 10 + 1 };
        let (east, west) = (rooms(sectors_x.max(1).div_ceil(2)), rooms(sectors_x / 2));
        let (north, south) = (rooms(sectors_y.max(1).div_ceil(2)), rooms(sectors_y / 2));
        let origin_wx = -west.cast_signed();
        let origin_wy = -north.cast_signed();
        let (width, height) = (west + east, north + south);
        Self {
            seed,
            origin_wx,
            origin_wy,
            width,
            height,
            enable_portals: false,
            enable_highway_lairs: false,
        }
    }
}

impl Default for SectorConfig {
    fn default() -> Self {
        Self {
            seed: 0x0000_5C8E_E950_0001,
            origin_wx: 0,
            origin_wy: -10,
            width: 10,
            height: 10,
            enable_portals: false,
            enable_highway_lairs: false,
        }
    }
}

/// True for highway rooms excluding crossroads (`(x%10==0) != (y%10==0)`).
#[must_use]
pub const fn is_highway_corridor(room: RoomName) -> bool {
    room.is_highway() && !is_highway_crossroads(room)
}

/// True for highway crossroads rooms (`x%10==0 && y%10==0`), which host NPC market terminals.
#[must_use]
pub const fn is_highway_crossroads(room: RoomName) -> bool {
    matches!(room.in_sector(), (0, 0))
}

#[must_use]
pub const fn classify_room(room: RoomName) -> RoomKind {
    if room.is_highway() {
        RoomKind::Highway
    } else if room.is_center_room() {
        RoomKind::Center
    } else if room.is_keeper_room() {
        RoomKind::SourceKeeper
    } else {
        RoomKind::Normal
    }
}

fn room_names(cfg: SectorConfig) -> Vec<RoomName> {
    (0..cfg.height.cast_signed())
        .flat_map(|dy| (0..cfg.width.cast_signed()).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| RoomName::from_coords(cfg.origin_wx + dx, cfg.origin_wy + dy))
        .collect()
}

/// Generates a deterministic Screeps world covering `width × height` rooms starting at
/// `(origin_wx, origin_wy)`, with matching inter-room exits, natural terrain, Sources,
/// Minerals, Controllers, KeeperLairs, and active `TerminalNode`s.
#[must_use]
pub fn generate_sector_world(cfg: SectorConfig) -> World {
    let mut world = World::new(1);
    let names = room_names(cfg);
    let rooms: Vec<RoomState> = plan_exits(cfg.seed, &names)
        .into_par_iter()
        .map(|(name, exits)| generate_room(name, exits, cfg))
        .collect();
    for room in rooms {
        world.insert_room(room);
    }
    let centers: Vec<RoomName> =
        names.into_iter().filter(|&n| classify_room(n) == RoomKind::Center).collect();
    if cfg.enable_portals && centers.len() >= 2 {
        wire_center_portals(&mut world, &centers, cfg.seed);
    }
    world
}

fn wire_center_portals(world: &mut World, centers: &[RoomName], seed: u64) {
    let mut order = centers.to_vec();
    let n = order.len();
    let mut h = mix64(seed ^ 0x9087_A100);
    for i in (1..n).rev() {
        h = mix64(h);
        let j = (h as usize) % (i + 1);
        order.swap(i, j);
    }
    for &[a, b] in order.as_chunks::<2>().0 {
        place_portal_cluster(world, a, b);
        place_portal_cluster(world, b, a);
    }
}

fn place_portal_cluster(world: &mut World, from: RoomName, to: RoomName) {
    let anchor =
        |world: &World, name| world.rooms.get(&name).and_then(|r| central_clearing(&r.terrain));
    let (Some(at), Some(destination_pos)) = (anchor(world, from), anchor(world, to)) else {
        return;
    };
    let arms = [Direction::Top, Direction::Right, Direction::Bottom, Direction::Left];
    let arms = arms.into_iter().filter_map(|d| at.step(d));
    for pos in std::iter::once(at).chain(arms) {
        let id = world.alloc_global_id(0);
        if let Some(room) = world.rooms.get_mut(&from)
            && room.terrain.get(pos) != TileTerrain::Wall
        {
            let data = StructureData::Portal {
                destination_room: to,
                destination_pos,
                decay_time: None,
                unstable_time: None,
            };
            room.structures.push(natural_structure(id, pos, data));
        }
    }
}

fn generate_room(name: RoomName, exits: Exits, cfg: SectorConfig) -> RoomState {
    let kind = classify_room(name);
    let mut rng = SplitMix64::new(room_seed(cfg.seed, name));
    let mut id_gen = RoomIdGen::new(name, 0);
    let mut room = if kind == RoomKind::Highway {
        let terrain = highway_terrain(cfg.seed, name, exits, &mut rng);
        let mut room = RoomState::empty(name, terrain);
        populate_highway(&mut room, cfg, &mut id_gen, &mut rng);
        room
    } else {
        let (terrain, layout) = loop {
            let terrain = natural_terrain(exits, &mut rng);
            if let Some(layout) = Layout::roll(&terrain, kind, &mut rng) {
                break (terrain, layout);
            }
        };
        let mut room = RoomState::empty(name, terrain);
        populate_room(&mut room, kind, layout, &mut id_gen, &mut rng);
        room
    };
    if let Some(pos) = find_terminal_node_position(&room, 0) {
        let data = StructureData::TerminalNode { active: true };
        room.structures.push(Structure {
            hits: TERMINAL_NODE_HITS,
            hits_max: TERMINAL_NODE_HITS,
            ..natural_structure(id_gen.alloc(), pos, data)
        });
    }
    room
}

fn natural_structure(id: ObjId, pos: Pos, data: StructureData) -> Structure {
    Structure {
        id,
        pos,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data,
    }
}

fn populate_highway(
    room: &mut RoomState,
    cfg: SectorConfig,
    id_gen: &mut RoomIdGen,
    rng: &mut SplitMix64,
) {
    if is_highway_crossroads(room.name) {
        if let Some(terminal) = npc_terminal(room, id_gen.alloc()) {
            room.structures.push(terminal);
        }
    } else if cfg.enable_highway_lairs
        && let Some(pos) = pick(&wall_faces(&room.terrain), rng)
    {
        room.structures.push(keeper_lair(id_gen.alloc(), pos));
    }
}

fn keeper_lair(id: ObjId, pos: Pos) -> Structure {
    natural_structure(id, pos, StructureData::KeeperLair { next_spawn_time: None })
}

/// Gives the highways of a world made without `enable_highway_lairs` theirs, and returns the
/// rooms that got one.
pub fn add_highway_lairs(world: &mut World) -> BTreeSet<RoomName> {
    let spots: Vec<(RoomName, Pos)> = world
        .rooms
        .values()
        // Small worlds have homes of players at the coordinates of highways.
        .filter(|r| is_highway_corridor(r.name) && r.controller().is_none())
        .filter(|r| r.structures.iter().all(|s| s.structure_type() != StructureType::KeeperLair))
        .filter_map(|room| {
            let faces = wall_faces(&room.terrain);
            let clear =
                |face: &Pos, by| room_object_positions(room).all(|o| o.range_to(*face) >= by);
            let free = [TERMINAL_NODE_BLOCKER_CLEARANCE, 1]
                .map(|by| faces.iter().copied().filter(|f| clear(f, by)).collect::<Vec<_>>())
                .into_iter()
                .find(|free| !free.is_empty())?;
            Some((room.name, pick(&free, &mut SplitMix64::new(room_seed(0, room.name)))?))
        })
        .collect();
    for &(name, pos) in &spots {
        let id = world.alloc_global_id(world.time);
        if let Some(room) = world.rooms.get_mut(&name) {
            room.structures.push(keeper_lair(id, pos));
            world.active_rooms.insert(name);
        }
    }
    spots.into_iter().map(|(name, _)| name).collect()
}

/// Tiles away from the exits whose whole 3x3 block is open.
fn clearings(terrain: &Terrain) -> Vec<Pos> {
    let open = |pos: &Pos| neighbors_with_self(*pos).all(|p| terrain.get(p) != TileTerrain::Wall);
    (6..44).flat_map(|y| (6..44).filter_map(move |x| Pos::new(x, y))).filter(open).collect()
}

fn central_clearing(terrain: &Terrain) -> Option<Pos> {
    let center = Pos::new(25, 25)?;
    clearings(terrain).into_iter().min_by_key(|p| p.range_to(center))
}

/// Live crossroads terminals have no hits and are sunk in solid rock, out of every creep's reach.
pub(crate) fn npc_terminal(room: &RoomState, id: ObjId) -> Option<Structure> {
    let center = Pos::new(25, 25)?;
    let is_wall = |p| room.terrain.get(p) == TileTerrain::Wall;
    let pos = room
        .terrain
        .walls()
        .filter(|p| p.x().min(p.y()) > 0 && p.x().max(p.y()) < 49)
        .filter(|&p| neighbors_with_self(p).all(is_wall))
        .min_by_key(|p| p.range_to(center))?;
    Some(natural_structure(id, pos, StructureData::Terminal { cooldown_time: 0 }))
}

fn new_source(id_gen: &mut RoomIdGen, pos: Pos, capacity: u32) -> Source {
    Source {
        id: id_gen.alloc(),
        pos,
        energy: capacity,
        energy_capacity: capacity,
        next_regeneration_time: None,
        invader_harvested: 0,
    }
}

/// Official `cli/map.js` mineral roll: H/O 6/25, Z/K/U/L 3/25, X 1/25.
const MINERAL_WEIGHTS: [(ResourceType, u8); 7] = [
    (ResourceType::Hydrogen, 6),
    (ResourceType::Oxygen, 6),
    (ResourceType::Zynthium, 3),
    (ResourceType::Keanium, 3),
    (ResourceType::Utrium, 3),
    (ResourceType::Lemergium, 3),
    (ResourceType::Catalyst, 1),
];

fn roll_mineral_type(rng: &mut SplitMix64) -> ResourceType {
    let mut roll = rng.below(25) as u8;
    for (mineral, weight) in MINERAL_WEIGHTS {
        if roll < weight {
            return mineral;
        }
        roll -= weight;
    }
    ResourceType::Catalyst
}

fn populate_room(
    room: &mut RoomState,
    kind: RoomKind,
    layout: Layout,
    id_gen: &mut RoomIdGen,
    rng: &mut SplitMix64,
) {
    let capacity = if kind == RoomKind::Normal {
        SOURCE_ENERGY_NEUTRAL_CAPACITY
    } else {
        SOURCE_ENERGY_KEEPER_CAPACITY
    };
    room.sources = layout.sources.iter().map(|&pos| new_source(id_gen, pos, capacity)).collect();
    if let Some(pos) = layout.controller {
        let data = StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        };
        room.structures.push(natural_structure(id_gen.alloc(), pos, data));
    } else {
        // Nobody can build one where there is no controller, so the live world has them prebuilt.
        let data = StructureData::Extractor { cooldown: 0 };
        room.structures.push(natural_structure(id_gen.alloc(), layout.mineral, data));
    }
    let roll = rng.next_f64();
    let density =
        (1u8..=4).find(|&d| roll <= MINERAL_DENSITY_PROBABILITY[usize::from(d)]).unwrap_or(4);
    room.minerals.push(Mineral {
        id: id_gen.alloc(),
        pos: layout.mineral,
        mineral_type: roll_mineral_type(rng),
        amount: MINERAL_DENSITY[usize::from(density)],
        density,
        next_regeneration_time: None,
    });
    for pos in layout.lairs {
        room.structures.push(keeper_lair(id_gen.alloc(), pos));
    }
}

/// Natural objects, each on a wall tile with a walkable neighbour like official `cli/map.js`.
struct Layout {
    sources: Vec<Pos>,
    controller: Option<Pos>,
    mineral: Pos,
    lairs: Vec<Pos>,
}

impl Layout {
    /// `None` when `terrain` has no room for them all.
    fn roll(terrain: &Terrain, kind: RoomKind, rng: &mut SplitMix64) -> Option<Self> {
        let faces = wall_faces(terrain);
        let normal = kind == RoomKind::Normal;
        let place = |spots: &[Pos], placed: &[Pos], rng: &mut SplitMix64| {
            if normal { pick(spots, rng) } else { pick_spread(spots, placed, rng) }
        };
        let count = match kind {
            RoomKind::Normal => 1 + usize::from(rng.next_f64() <= 0.5),
            _ => 3,
        };
        let mut sources = Vec::new();
        for _ in 0..count {
            let free = select(&faces, 3, 44, |p| !sources.contains(p));
            sources.push(place(&free, &sources, rng)?);
        }
        let controller = if normal {
            Some(pick(&select(&faces, 5, 40, |p| !sources.contains(p)), rng)?)
        } else {
            None
        };
        let free = select(&faces, 4, 42, |p| {
            sources.iter().chain(&controller).all(|o| o.range_to(*p) >= 5)
        });
        let mineral = place(&free, &sources, rng)?;
        let mut layout = Self { sources, controller, mineral, lairs: Vec::new() };
        if kind == RoomKind::SourceKeeper {
            layout.place_lairs(terrain, rng)?;
        }
        Some(layout)
    }

    fn place_lairs(&mut self, terrain: &Terrain, rng: &mut SplitMix64) -> Option<()> {
        for &guarded in self.sources.iter().chain([&self.mineral]) {
            let mut spots = lair_spots(terrain, guarded);
            spots.retain(|p| {
                *p != self.mineral && !self.sources.contains(p) && !self.lairs.contains(p)
            });
            self.lairs.push(pick(&spots, rng)?);
        }
        Some(())
    }
}

/// Walls beside open ground.
fn wall_faces(terrain: &Terrain) -> Vec<Pos> {
    (3..47)
        .flat_map(|y| (3..47).filter_map(move |x| Pos::new(x, y)))
        .filter(|&pos| {
            terrain.get(pos) == TileTerrain::Wall
                && neighbors_with_self(pos).any(|n| terrain.get(n) != TileTerrain::Wall)
        })
        .collect()
}

/// The `spots` that `map.js` could roll as `lo + floor(random * span)` per axis and that are `ok`.
fn select(spots: &[Pos], lo: u8, span: u8, ok: impl Fn(&Pos) -> bool) -> Vec<Pos> {
    let rolled = lo..lo + span;
    let inside = |p: &Pos| rolled.contains(&p.x()) && rolled.contains(&p.y());
    spots.iter().copied().filter(|p| inside(p) && ok(p)).collect()
}

fn pick(spots: &[Pos], rng: &mut SplitMix64) -> Option<Pos> {
    spots.get(rng.below(spots.len() as u64) as usize).copied()
}

/// Keeps the guarded objects of a room apart, as in the live world (xxscreeps `findSpreadPosition`).
fn pick_spread(spots: &[Pos], anchors: &[Pos], rng: &mut SplitMix64) -> Option<Pos> {
    const MIN_SPACING: u8 = 14;
    let nearest = |p: &Pos| anchors.iter().map(|a| a.range_to(*p)).min().unwrap_or(u8::MAX);
    let best = spots.iter().map(nearest).max()?;
    if best < MIN_SPACING {
        return None;
    }
    let spacing = MIN_SPACING.max((f64::from(best) * 0.7).ceil() as u8);
    let apart: Vec<Pos> = spots.iter().copied().filter(|p| nearest(p) >= spacing).collect();
    pick(&apart, rng)
}

/// Official `map.js` lair search: a depth-first walk over walkable tiles from the anchor,
/// collecting walls first reached at walk distance 3..=5.
fn lair_spots(terrain: &Terrain, anchor: Pos) -> Vec<Pos> {
    let mut visited = [u8::MAX; 2500];
    visited[anchor.index()] = 0;
    let mut stack = vec![anchor];
    let mut spots = Vec::new();
    while let Some(cur) = stack.pop() {
        let distance = visited[cur.index()] + 1;
        for next in neighbors_with_self(cur) {
            if visited[next.index()] != u8::MAX {
                continue;
            }
            visited[next.index()] = distance;
            let wall = terrain.get(next) == TileTerrain::Wall;
            if wall && (3..=5).contains(&distance) && !next.is_edge() {
                spots.push(next);
            }
            if !wall && distance < 5 {
                stack.push(next);
            }
        }
    }
    spots
}

/// `map.js` walks all 9 offsets, the tile itself included; the visited mark makes it a no-op.
fn neighbors_with_self(cur: Pos) -> impl Iterator<Item = Pos> {
    (-1i16..=1).flat_map(move |dx| {
        (-1i16..=1).filter_map(move |dy| {
            let x = u8::try_from(i16::from(cur.x()) + dx).ok()?;
            let y = u8::try_from(i16::from(cur.y()) + dy).ok()?;
            Pos::new(x, y)
        })
    })
}

fn room_seed(seed: u64, name: RoomName) -> u64 {
    mix64(seed ^ ((u64::from(name.wx.cast_unsigned()) << 32) | u64::from(name.wy.cast_unsigned())))
}

pub(crate) const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Seeded stand-in for official `Math.random()` calls.
pub(crate) struct SplitMix64(u64);

impl SplitMix64 {
    pub(crate) const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(crate) const fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix64(self.0)
    }

    /// Uniform in `[0, 1)` like `Math.random()`.
    pub(crate) fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// `Math.floor(Math.random() * n)`; `0` when `n == 0`.
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use overtick_types::{ROOM_SIZE, StructureType};

    use super::*;

    #[test]
    fn generates_deterministic_10x10_sector_with_matching_exits_and_nodes() {
        let cfg = SectorConfig::default();
        let w1 = generate_sector_world(cfg);
        let w2 = generate_sector_world(cfg);
        assert_eq!(w1, w2, "sector generation must be bit-exact deterministic");
        assert_eq!(w1.rooms.len(), 100);

        let mut highways = 0;
        let mut centers = 0;
        let mut sks = 0;
        let mut normals = 0;
        for (&name, room) in &w1.rooms {
            match classify_room(name) {
                RoomKind::Highway => {
                    highways += 1;
                    assert!(room.controller().is_none());
                    assert!(room.sources.is_empty());
                }
                RoomKind::Center => {
                    centers += 1;
                    assert_eq!(room.sources.len(), 3);
                    assert_eq!(room.minerals.len(), 1);
                }
                RoomKind::SourceKeeper => {
                    sks += 1;
                    assert_eq!(room.sources.len(), 3);
                    let lairs: Vec<_> = room
                        .structures
                        .iter()
                        .filter(|s| s.structure_type() == StructureType::KeeperLair)
                        .collect();
                    assert_eq!(lairs.len(), 4);
                    // cli/map.js omits nextSpawnTime; the first keeper comes ENERGY_REGEN_TIME later.
                    assert!(lairs.iter().all(|s| matches!(
                        s.data,
                        StructureData::KeeperLair { next_spawn_time: None }
                    )));
                }
                RoomKind::Normal => {
                    normals += 1;
                    assert!(room.controller().is_some());
                    assert!((1..=2).contains(&room.sources.len()));
                    assert_eq!(room.minerals.len(), 1);
                }
            }
            // Natural obstacles (Sources, Minerals, Controllers) sit on wall tiles with walkable neighbors.
            let has_walkable_neighbor = |pos: Pos| {
                overtick_types::Direction::ALL
                    .into_iter()
                    .filter_map(|d| pos.step(d))
                    .any(|n| room.terrain.get(n) != TileTerrain::Wall)
            };
            for s in &room.sources {
                assert_eq!(room.terrain.get(s.pos), TileTerrain::Wall);
                assert!(has_walkable_neighbor(s.pos), "source at {:?} in {name} walled off", s.pos);
            }
            for m in &room.minerals {
                assert_eq!(room.terrain.get(m.pos), TileTerrain::Wall);
                assert!(
                    has_walkable_neighbor(m.pos),
                    "mineral at {:?} in {name} walled off",
                    m.pos
                );
            }
            if let Some(ctrl) = room.controller() {
                assert_eq!(room.terrain.get(ctrl.pos), TileTerrain::Wall);
                assert!(
                    has_walkable_neighbor(ctrl.pos),
                    "controller at {:?} in {name} walled off",
                    ctrl.pos
                );
            }
            // Every room gets an active S12 TerminalNode on a valid wall tile
            assert!(
                room.structures
                    .iter()
                    .any(|s| matches!(s.data, StructureData::TerminalNode { active: true })),
                "room {name} missing active TerminalNode"
            );

            // Verify shared east/south exits match neighbor room borders symmetrically
            let east = RoomName::from_coords(name.wx + 1, name.wy);
            if let Some(er) = w1.rooms.get(&east) {
                for y in 0..ROOM_SIZE {
                    let a = room.terrain.get(Pos::new(ROOM_SIZE - 1, y).unwrap());
                    let b = er.terrain.get(Pos::new(0, y).unwrap());
                    assert_eq!(a, b, "exit mismatch {name} <-> {east} at y={y}");
                }
            }
        }
        assert_eq!((highways, centers, sks, normals), (19, 1, 8, 72));
        // Across the 10×10 active-node sector, opposite corners are terminal-connected!
        assert!(
            w1.has_terminal_connection(RoomName::from_coords(0, -10), RoomName::from_coords(9, -1))
        );
    }

    #[test]
    fn every_crossroads_terminal_is_sunk_in_rock_without_hits() {
        for seed in 0..50 {
            let world = generate_sector_world(SectorConfig::multi_sector(1, 1, seed));
            for room in world.rooms.values().filter(|r| is_highway_crossroads(r.name)) {
                let is_terminal = |s: &&Structure| s.structure_type() == StructureType::Terminal;
                let terminal = room.structures.iter().find(is_terminal).expect("NPC terminal");
                assert_eq!(terminal.hits, 0);
                let is_wall = |p| room.terrain.get(p) == TileTerrain::Wall;
                assert!(neighbors_with_self(terminal.pos).all(is_wall), "{} of {seed}", room.name);
            }
        }
    }

    #[test]
    fn highway_lairs_sit_on_wall_faces_of_corridors() {
        let cfg = SectorConfig { enable_highway_lairs: true, ..SectorConfig::default() };
        for room in generate_sector_world(cfg).rooms.values().filter(|r| r.name.is_highway()) {
            let is_lair = |s: &&Structure| s.structure_type() == StructureType::KeeperLair;
            let lairs: Vec<Pos> = room.structures.iter().filter(is_lair).map(|s| s.pos).collect();
            assert_eq!(lairs.len(), usize::from(is_highway_corridor(room.name)), "{}", room.name);
            let faces = wall_faces(&room.terrain);
            assert!(lairs.iter().all(|p| faces.contains(p)), "{}", room.name);
        }
    }

    #[test]
    fn a_world_made_without_highway_lairs_gets_them_once() {
        let mut world = generate_sector_world(SectorConfig::default());
        world.time = 5_000;
        let corridors: BTreeSet<RoomName> =
            world.rooms.keys().copied().filter(|&n| is_highway_corridor(n)).collect();
        // All but one of the places in this room are taken.
        let full = *corridors.first().unwrap();
        let mut faces = wall_faces(&world.rooms[&full].terrain);
        let node = world.rooms[&full].structures[0].pos;
        faces.retain(|&p| p != node);
        let free = faces.pop().unwrap();
        for pos in faces {
            let id = world.alloc_global_id(1);
            let data = StructureData::TerminalNode { active: false };
            let taken = natural_structure(id, pos, data);
            world.rooms.get_mut(&full).unwrap().structures.push(taken);
        }

        let mut home = world.rooms[&"E1N1".parse().unwrap()].state.clone();
        assert!(home.controller().is_some());
        home.name = "E20N1".parse().unwrap();
        let home_name = home.name;
        world.insert_room(home);

        world.active_rooms.clear();
        assert_eq!(add_highway_lairs(&mut world), corridors);
        assert_eq!(world.active_rooms, corridors);
        assert_eq!(world.rooms[&full].structures.last().unwrap().pos, free);
        for name in corridors.iter().filter(|&n| *n != full) {
            let [node, lair] = [0, 1].map(|i| world.rooms[name].structures[i].pos);
            assert!(node.range_to(lair) >= TERMINAL_NODE_BLOCKER_CLEARANCE, "{name}");
        }
        // A copy, so its ids are not its own.
        world.rooms.remove(&home_name);
        let ids = |r: &crate::Room| r.structures.iter().map(|s| s.id).collect::<Vec<_>>();
        let ids: Vec<ObjId> = world.rooms.values().flat_map(ids).collect();
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len());

        for _ in 0..301 {
            world.step(&std::collections::BTreeMap::new());
        }
        assert!(corridors.iter().all(|n| world.rooms[n].creeps.len() == 1));
        assert!(add_highway_lairs(&mut world).is_empty());
    }

    #[test]
    fn center_portals_link_sectors_only_on_request() {
        let cfg = SectorConfig::multi_sector(2, 1, 77);
        let is_portal = |s: &Structure| s.structure_type() == StructureType::Portal;
        let plain = generate_sector_world(cfg);
        assert!(!plain.rooms.values().any(|r| r.structures.iter().any(is_portal)));

        let cfg = SectorConfig { enable_portals: true, ..cfg };
        let world = generate_sector_world(cfg);
        assert_eq!(world.rooms.len(), 22 * 11);

        let centers: Vec<RoomName> =
            world.rooms.keys().copied().filter(|&r| classify_room(r) == RoomKind::Center).collect();
        assert_eq!(centers.len(), 2);
        let portals_a: Vec<RoomName> = world.rooms[&centers[0]]
            .structures
            .iter()
            .filter_map(|s| match s.data {
                StructureData::Portal { destination_room, .. } => Some(destination_room),
                _ => None,
            })
            .collect();
        let portals_b: Vec<RoomName> = world.rooms[&centers[1]]
            .structures
            .iter()
            .filter_map(|s| match s.data {
                StructureData::Portal { destination_room, .. } => Some(destination_room),
                _ => None,
            })
            .collect();
        assert_eq!(portals_a.len(), 5);
        assert!(portals_a.iter().all(|&d| d == centers[1]));
        assert_eq!(portals_b.len(), 5);
        assert!(portals_b.iter().all(|&d| d == centers[0]));
    }

    #[test]
    fn sectors_lie_around_the_origin() {
        for (x, y, north_west, south_east) in [
            (1, 1, "E0N10", "E10N0"),
            (2, 1, "W10N10", "E10N0"),
            (2, 2, "W10N10", "E10S10"),
            (3, 3, "W10N20", "E20S10"),
            (4, 4, "W20N20", "E20S20"),
        ] {
            let cfg = SectorConfig::multi_sector(x, y, 0);
            let corner = |dx: u16, dy: u16| {
                let (dx, dy) = (dx.cast_signed(), dy.cast_signed());
                RoomName::from_coords(cfg.origin_wx + dx, cfg.origin_wy + dy).to_string()
            };
            assert_eq!(corner(0, 0), north_west, "{x}x{y}");
            assert_eq!(corner(cfg.width - 1, cfg.height - 1), south_east, "{x}x{y}");
        }
    }

    #[test]
    fn natural_objects_follow_map_js_odds_and_lair_rules() {
        let mut rng = SplitMix64::new(5);
        let mut counts = std::collections::BTreeMap::new();
        for _ in 0..25_000 {
            *counts.entry(format!("{:?}", roll_mineral_type(&mut rng))).or_insert(0u32) += 1;
        }
        let share = |name: &str| f64::from(counts[name]) / 25_000.0;
        assert!((share("Hydrogen") - 0.24).abs() < 0.02);
        assert!((share("Zynthium") - 0.12).abs() < 0.02);
        assert!((share("Catalyst") - 0.04).abs() < 0.01);

        let world = generate_sector_world(SectorConfig::multi_sector(2, 2, 11));
        let normals: Vec<&crate::Room> = world
            .rooms
            .iter()
            .filter(|(n, _)| classify_room(**n) == RoomKind::Normal)
            .map(|(_, r)| r)
            .collect();
        let singles = normals.iter().filter(|r| r.sources.len() == 1).count();
        assert!((singles * 100 / normals.len()).abs_diff(50) <= 10, "{singles}/{}", normals.len());
        for (&name, room) in &world.rooms {
            if classify_room(name) != RoomKind::SourceKeeper {
                continue;
            }
            let anchors: Vec<Pos> = room
                .sources
                .iter()
                .map(|s| s.pos)
                .chain(room.minerals.iter().map(|m| m.pos))
                .collect();
            for lair in
                room.structures.iter().filter(|s| s.structure_type() == StructureType::KeeperLair)
            {
                assert_eq!(room.terrain.get(lair.pos), TileTerrain::Wall, "lair on wall in {name}");
                assert!(anchors.iter().any(|a| (1..=5).contains(&a.range_to(lair.pos))));
            }
        }
    }

    /// Bands around 1074 rooms of the live world: walls 36%, 21% on highways (more here, where the
    /// world's edge is sealed), 27% of sides sealed.
    #[test]
    fn terrain_resembles_the_live_world() {
        for seed in 0..3 {
            let world = generate_sector_world(SectorConfig::multi_sector(2, 2, seed));
            let mut walls: [Vec<f64>; 2] = Default::default();
            let (mut sealed, mut sides) = (0, 0);
            for (&name, room) in &world.rooms {
                let wall = |x, y| room.terrain.get(Pos::new(x, y).unwrap()) == TileTerrain::Wall;
                let tiles = (0..ROOM_SIZE).flat_map(|y| (0..ROOM_SIZE).map(move |x| (x, y)));
                let share = tiles.filter(|&(x, y)| wall(x, y)).count() as f64 / 2500.0;
                let kind = classify_room(name);
                walls[usize::from(kind == RoomKind::Highway)].push(share);
                let east = RoomName::from_coords(name.wx + 1, name.wy);
                if kind == RoomKind::Normal
                    && world.rooms.contains_key(&east)
                    && classify_room(east) == RoomKind::Normal
                {
                    sides += 1;
                    sealed += u32::from((0..ROOM_SIZE).all(|y| wall(ROOM_SIZE - 1, y)));
                }
                let guarded = matches!(kind, RoomKind::Center | RoomKind::SourceKeeper);
                let extractors = room
                    .structures
                    .iter()
                    .filter(|s| s.structure_type() == StructureType::Extractor)
                    .inspect(|s| assert_eq!((s.hits, s.hits_max), (0, 0), "{name}"));
                assert_eq!(extractors.count(), usize::from(guarded), "{name}");
            }
            let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
            let sealed = f64::from(sealed) / f64::from(sides);
            assert!((0.31..0.42).contains(&mean(&walls[0])), "{}", mean(&walls[0]));
            assert!((0.15..0.3).contains(&mean(&walls[1])), "{}", mean(&walls[1]));
            assert!((0.2..0.4).contains(&sealed), "{sealed}");
        }
    }

    #[test]
    fn every_room_can_be_walked_to() {
        let small = (0..400).map(|seed| (1, seed));
        for (sectors, seed) in small.chain((0..40).map(|seed| (3, seed))) {
            let cfg = SectorConfig::multi_sector(sectors, sectors, seed);
            let exits = plan_exits(seed, &room_names(cfg));
            let mut reached = BTreeSet::from([RoomName::from_coords(0, -1)]);
            let mut queue: Vec<_> = reached.iter().copied().collect();
            while let Some(name) = queue.pop() {
                let sides = [(0, -1), (1, 0), (0, 1), (-1, 0)];
                for (side, (dx, dy)) in sides.into_iter().enumerate() {
                    let neighbor = RoomName::from_coords(name.wx + dx, name.wy + dy);
                    if exits[&name][side] != 0 && reached.insert(neighbor) {
                        assert_eq!(exits[&name][side], exits[&neighbor][(side + 2) % 4]);
                        queue.push(neighbor);
                    }
                }
            }
            assert_eq!(reached.len(), exits.len(), "{sectors}x{sectors}, seed {seed}");
        }
    }
}
