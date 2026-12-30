use std::{borrow::Cow, collections::BTreeMap};

use overtick_pathfinder::{
    CostMatrix, Goal, RoomDecision, SearchOpts, TerrainProvider, WorldPos, search,
};
use overtick_types::{
    BodyPartType, Creep, CreepAction, Direction, KEEPER_REUSE_PATH, NPC_REUSE_PATH, ObjId, Pos,
    RoomName, StructureData, StructureType, Terrain, UserId,
    constants::{ENERGY_REGEN_TIME, ranged_mass_attack_power},
};
use rustc_hash::FxHashMap;

use crate::{
    NpcMoveMemory, NpcRoute, Room,
    processor::intents::RoomIntentTable,
    state::{RoomIdGen, RoomState},
    worldgen::is_highway_corridor,
};

struct SingleRoomTerrain<'a>(&'a RoomState);

impl TerrainProvider for SingleRoomTerrain<'_> {
    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
        (room == self.0.name).then_some(Cow::Borrowed(&self.0.terrain))
    }
}

#[derive(Clone, Copy, Default)]
struct PathOpts {
    ignore_roads: bool,
    ignore_creeps: bool,
    ignore_fortifications: bool,
    ignore_destructible: bool,
}

fn is_npc_destructible_ignored(stype: StructureType) -> bool {
    matches!(
        stype,
        StructureType::ConstructedWall
            | StructureType::Rampart
            | StructureType::Spawn
            | StructureType::Extension
            | StructureType::Link
            | StructureType::Storage
            | StructureType::Observer
            | StructureType::Tower
            | StructureType::PowerBank
            | StructureType::PowerSpawn
            | StructureType::Lab
            | StructureType::Terminal
    )
}

fn is_npc_blocking_structure(s: &overtick_types::Structure, user: UserId, opts: PathOpts) -> bool {
    let stype = s.structure_type();
    if stype == StructureType::Portal {
        return true;
    }
    if opts.ignore_destructible && is_npc_destructible_ignored(stype) {
        return false;
    }
    if stype == StructureType::Rampart {
        return !opts.ignore_destructible && !s.is_walkable_for(user);
    }
    stype.is_obstacle()
}

/// Official `fake-runtime.js` `defaultCostMatrix` with no options.
pub(crate) fn default_npc_matrix(room: &RoomState, user: UserId) -> CostMatrix {
    npc_cost_matrix(room, user, PathOpts::default())
}

fn npc_cost_matrix(room: &RoomState, user: UserId, opts: PathOpts) -> CostMatrix {
    let mut obstacles = NpcObstacles::default();
    mark_npc_static_obstacles(room, user, opts, &mut obstacles);
    mark_npc_units(room, opts, &mut obstacles);
    let mut cm = obstacles.cm;
    mark_npc_roads_and_fortifications(room, opts, &obstacles.newest, &mut cm);
    cm
}

/// Impassable tiles, and the newest obstacle on each of them.
#[derive(Default)]
struct NpcObstacles {
    cm: CostMatrix,
    newest: FxHashMap<Pos, ObjId>,
}

impl NpcObstacles {
    fn block(&mut self, pos: Pos, id: ObjId) {
        self.cm.set(pos, CostMatrix::IMPASSABLE);
        let newest = self.newest.entry(pos).or_insert(id);
        *newest = (*newest).max(id);
    }
}

fn mark_npc_static_obstacles(
    room: &RoomState,
    user: UserId,
    opts: PathOpts,
    obstacles: &mut NpcObstacles,
) {
    for s in &room.structures {
        if is_npc_blocking_structure(s, user, opts) {
            obstacles.block(s.pos, s.id);
        }
    }
    if !opts.ignore_destructible {
        for site in &room.sites {
            if site.owner == user && site.structure_type.is_obstacle() {
                obstacles.block(site.pos, site.id);
            }
        }
    }
    for (pos, id) in room
        .sources
        .iter()
        .map(|s| (s.pos, s.id))
        .chain(room.minerals.iter().map(|m| (m.pos, m.id)))
        .chain(room.deposits.iter().map(|d| (d.pos, d.id)))
    {
        obstacles.block(pos, id);
    }
}

fn mark_npc_units(room: &RoomState, opts: PathOpts, obstacles: &mut NpcObstacles) {
    // Official `fake-runtime.js:118-120` only removes `'creep'` on `ignoreCreeps`, not `'powerCreep'`.
    for pc in &room.power_creeps {
        obstacles.block(pc.pos, pc.id);
    }
    if !opts.ignore_creeps {
        for c in &room.creeps {
            obstacles.block(c.pos, c.id);
        }
    }
}

fn mark_npc_roads_and_fortifications(
    room: &RoomState,
    opts: PathOpts,
    newest_obstacle: &FxHashMap<Pos, ObjId>,
    cm: &mut CostMatrix,
) {
    if !opts.ignore_roads {
        // Official `fake-runtime.js` sweeps `roomObjects` in id order, and its `Infinity` is
        // stored as 255, which its `< Infinity` road check passes: a road newer than every
        // obstacle on its tile makes the tile cost 1.
        for s in &room.structures {
            if s.structure_type() == StructureType::Road
                && newest_obstacle.get(&s.pos).is_none_or(|&o| o < s.id)
            {
                cm.set(s.pos, 1);
            }
        }
    }
    // Official `findAttack.js:21-23` runs `costCallbackIgnoreRamparts` after `defaultCostMatrix`,
    // overwriting fortification tiles to `0` even when another obstacle shares the tile.
    if opts.ignore_fortifications {
        for s in &room.structures {
            if matches!(s.structure_type(), StructureType::Rampart | StructureType::ConstructedWall)
            {
                cm.set(s.pos, 0);
            }
        }
    }
}

fn npc_search_path(
    room: &RoomState,
    user: UserId,
    from: Pos,
    goals: &[Goal],
    opts: PathOpts,
) -> Vec<Pos> {
    if goals.is_empty() {
        return Vec::new();
    }
    let cm = npc_cost_matrix(room, user, opts);
    let (plain_cost, swamp_cost) = if opts.ignore_roads { (1, 5) } else { (2, 10) };
    let search_opts = SearchOpts { plain_cost, swamp_cost, max_rooms: 1, ..SearchOpts::default() };
    let res = search(
        WorldPos::new(room.name, from),
        goals,
        &search_opts,
        &SingleRoomTerrain(room),
        |r| {
            if r == room.name {
                RoomDecision::Matrix(Cow::Borrowed(&cm))
            } else {
                RoomDecision::Blocked
            }
        },
    );
    res.path.into_iter().map(|wp| wp.pos).collect()
}

fn find_closest_by_path(
    room: &RoomState,
    user: UserId,
    from: Pos,
    targets: &[(ObjId, Pos)],
    opts: PathOpts,
) -> Option<(ObjId, Pos)> {
    closest_by_path(room.name, from, targets, |goals| {
        npc_search_path(room, user, from, goals, opts)
    })
}

/// Official `fake-runtime.js` `findClosestByPath`, with `search` as its `findPath`.
pub(crate) fn closest_by_path(
    room: RoomName,
    from: Pos,
    targets: &[(ObjId, Pos)],
    search: impl FnOnce(&[Goal]) -> Vec<Pos>,
) -> Option<(ObjId, Pos)> {
    if targets.is_empty() {
        return None;
    }
    if let Some(&here) = targets.iter().find(|&&(_, p)| p == from) {
        return Some(here);
    }
    let goals: Vec<Goal> =
        targets.iter().map(|&(_, pos)| Goal { pos: WorldPos::new(room, pos), range: 1 }).collect();
    let path = search(&goals);
    let last_pos = path.last().copied().unwrap_or(from);
    // Official `fake-runtime.js:302-306` updates `result` in forward order (last match wins).
    targets.iter().copied().rfind(|&(_, p)| last_pos.range_to(p) <= 1)
}

/// Official `moveTo` hands `findPath` a `{range, pos}` goal, so unlike `checkPath` it never
/// appends the target tile.
fn npc_find_path(
    room: &RoomState,
    user: UserId,
    from: Pos,
    target: Pos,
    range: u32,
    opts: PathOpts,
) -> Vec<Pos> {
    let goal = Goal { pos: WorldPos::new(room.name, target), range };
    npc_search_path(room, user, from, &[goal], opts)
}

/// NPC `memory_move` while a pretick runs; official updates it in place, so later creeps see it.
pub(crate) struct NpcMoves {
    pub(crate) time: u32,
    pub(crate) mem: BTreeMap<ObjId, NpcMoveMemory>,
}

impl NpcMoves {
    /// Official `fake-runtime.js` `moveTo`: the cached path is followed until it is `reuse` ticks
    /// old or the destination changes; the search options are not part of the cache key.
    pub(crate) fn move_to(
        &mut self,
        creep: &Creep,
        target: Pos,
        range: u32,
        reuse: u32,
        find_path: impl FnOnce() -> Vec<Pos>,
    ) -> Option<Direction> {
        if u32::from(creep.pos.range_to(target)) <= range {
            return None;
        }
        let time = self.time;
        let mem = self.mem.entry(creep.id).or_default();
        let cached = mem.route.as_ref().is_some_and(|r| r.dest == target && time <= r.time + reuse);
        if !cached {
            let path = find_path().into_iter().take(reuse as usize + 1).collect();
            mem.route = Some(NpcRoute { dest: target, time, path });
        }
        let dir = mem.route.as_ref().and_then(|r| next_direction_by_path(creep.pos, &r.path));
        if dir.is_some() {
            mem.last_move = Some(time);
        }
        dir
    }

    /// Official `walkTo` pushes back a creep with no `memory_move`, or one idle since last tick.
    pub(crate) fn is_idle(&self, id: ObjId) -> bool {
        self.mem.get(&id).is_none_or(|m| m.last_move.is_some_and(|t| t + 1 < self.time))
    }

    pub(crate) fn pushed_back(&mut self, id: ObjId) {
        self.mem.insert(id, NpcMoveMemory { route: None, last_move: Some(self.time) });
    }

    fn path_head(&self, id: ObjId) -> Option<Pos> {
        self.mem.get(&id)?.route.as_ref()?.path.first().copied()
    }
}

/// Official `fake-runtime.js` `nextDirectionByPath`.
fn next_direction_by_path(from: Pos, path: &[Pos]) -> Option<Direction> {
    let next = match path.iter().position(|&p| p == from) {
        Some(i) => *path.get(i + 1)?,
        None => path.first().copied().filter(|&p| from.range_to(p) <= 1)?,
    };
    from.direction_to(next)
}

fn check_path_reaches(room: &RoomState, user: UserId, from: Pos, target: Pos) -> bool {
    let goal = Goal { pos: WorldPos::new(room.name, target), range: 0 };
    let mut path = npc_search_path(room, user, from, &[goal], PathOpts::default());
    if path.last().copied().unwrap_or(from).range_to(target) == 1 {
        path.push(target);
    }
    path.last().copied() == Some(target)
}

pub(crate) fn flee_direction(
    room: &RoomState,
    user: UserId,
    from: Pos,
    threats: &[Pos],
    range: u32,
) -> Option<Direction> {
    let near: Vec<Goal> = threats
        .iter()
        .copied()
        .filter(|&p| u32::from(from.range_to(p)) < range)
        .map(|pos| Goal { pos: WorldPos::new(room.name, pos), range })
        .collect();
    if near.is_empty() {
        return None;
    }
    let cm = default_npc_matrix(room, user);
    let search_opts = SearchOpts {
        plain_cost: 2,
        swamp_cost: 10,
        flee: true,
        max_rooms: 1,
        ..SearchOpts::default()
    };
    let res = search(
        WorldPos::new(room.name, from),
        &near,
        &search_opts,
        &SingleRoomTerrain(room),
        |r| {
            if r == room.name {
                RoomDecision::Matrix(Cow::Borrowed(&cm))
            } else {
                RoomDecision::Blocked
            }
        },
    );
    let first = res.path.first()?;
    from.direction_to(first.pos)
}

/// Generates official Source Keeper (`UserId::SOURCE_KEEPER`), Invader (`UserId::INVADER`),
/// and Stronghold intents before room intent execution.
pub(crate) fn run_npc_pretick(room: &mut Room, time: u32, table: &mut RoomIntentTable) {
    let mut moves = NpcMoves { time, mem: std::mem::take(&mut room.npc_move) };
    gather_npc_intents(room, &mut moves, table);
    let creeps = &room.creeps;
    moves.mem.retain(|id, _| creeps.iter().any(|c| c.id == *id));
    room.npc_move = moves.mem;
}

fn gather_npc_intents(room: &RoomState, moves: &mut NpcMoves, table: &mut RoomIntentTable) {
    let npc_ids: Vec<(ObjId, UserId)> = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && c.stronghold_id.is_none() && c.owner.is_npc())
        .map(|c| (c.id, c.owner))
        .collect();

    for (id, owner) in npc_ids {
        let Some(creep) = room.creep(id) else {
            continue;
        };
        if owner == UserId::SOURCE_KEEPER {
            run_keeper(room, creep, moves, table);
        } else {
            run_invader(room, creep, moves, table);
        }
    }
    // Official core pretick's first intent is its own `handleController`, so its intents run
    // before those of the towers and defenders it commands.
    if let Some(core) =
        room.structures.iter().find(|s| s.structure_type() == StructureType::InvaderCore)
    {
        table.record_invader_core(core.owner.unwrap_or(UserId::INVADER), core.id);
    }
    crate::stronghold::run_stronghold_ai(room, moves, table);
}

fn run_keeper(room: &RoomState, creep: &Creep, moves: &mut NpcMoves, table: &mut RoomIntentTable) {
    move_keeper_to_guard(room, creep, moves, table);
    engage_keeper_hostiles(room, creep, table);
}

fn keeper_guard_pos(room: &RoomState, creep: &Creep) -> Option<Pos> {
    if is_highway_corridor(room.name) {
        // Season 12 points `memory_sourceId` at the node; only it has lairs on a highway.
        room.structures
            .iter()
            .find(|s| s.structure_type() == StructureType::TerminalNode)
            .map(|s| s.pos)
    } else {
        // Official binds `memory_sourceId` once, on the keeper's first tick, spent on its lair.
        let anchor = keeper_lair_pos(room, &creep.name).unwrap_or(creep.pos);
        find_keeper_resource_pos(room, anchor)
    }
}

/// Such a keeper changes nothing until it dies of age or something else happens in its room.
pub(crate) fn is_keeper_at_rest(room: &RoomState, creep: &Creep) -> bool {
    creep.owner == UserId::SOURCE_KEEPER
        && !creep.spawning
        && creep.fatigue == 0
        && creep.age_time.is_some()
        && keeper_guard_pos(room, creep).is_none_or(|pos| creep.pos.range_to(pos) <= 1)
}

fn move_keeper_to_guard(
    room: &RoomState,
    creep: &Creep,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    let Some(target_pos) = keeper_guard_pos(room, creep) else {
        return;
    };
    if creep.pos.range_to(target_pos) <= 1 {
        return;
    }
    let find = || npc_find_path(room, creep.owner, creep.pos, target_pos, 1, PathOpts::default());
    match moves.move_to(creep, target_pos, 1, KEEPER_REUSE_PATH, find) {
        Some(dir) => table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false),
        None => {
            moves.mem.remove(&creep.id);
        }
    }
}

/// Ties on `hits` go to the oldest object, as official `_.min` over `roomObjects` does.
fn engage_keeper_hostiles(room: &RoomState, creep: &Creep, table: &mut RoomIntentTable) {
    let hostiles: Vec<(ObjId, u32, u8)> = room
        .creeps
        .iter()
        .filter(|o| !o.owner.is_npc())
        .map(|o| (o.id, o.hits, creep.pos.range_to(o.pos)))
        .chain(
            room.power_creeps
                .iter()
                .filter(|o| !o.owner.is_npc())
                .map(|o| (o.id, o.hits, creep.pos.range_to(o.pos))),
        )
        .filter(|&(_, _, dist)| dist <= 3)
        .collect();

    if let Some(&(target, ..)) =
        hostiles.iter().filter(|&&(_, _, d)| d <= 1).min_by_key(|&&(id, h, _)| (h, id))
    {
        table.record_creep(creep.owner, creep.id, &CreepAction::Attack(target), false);
    }
    if hostiles.is_empty() {
        return;
    }
    let mass: u32 = hostiles.iter().map(|&(_, _, d)| ranged_mass_attack_power(d)).sum();
    if mass > 13 {
        table.record_creep(creep.owner, creep.id, &CreepAction::RangedMassAttack, false);
    } else if let Some(&(target, ..)) = hostiles.iter().min_by_key(|&&(id, h, _)| (h, id)) {
        table.record_creep(creep.owner, creep.id, &CreepAction::RangedAttack(target), false);
    }
}

fn keeper_lair_pos(room: &RoomState, creep_name: &str) -> Option<Pos> {
    let lair_id = creep_name.strip_prefix("Keeper")?.parse::<ObjId>().ok()?;
    room.structures
        .iter()
        .find(|s| s.id == lair_id && s.structure_type() == StructureType::KeeperLair)
        .map(|s| s.pos)
}

/// Official `_.find` over `roomObjects`: the first (oldest) resource in range, not the closest.
fn find_keeper_resource_pos(room: &RoomState, from: Pos) -> Option<Pos> {
    room.sources
        .iter()
        .map(|s| (s.id, s.pos))
        .chain(room.minerals.iter().map(|m| (m.id, m.pos)))
        .filter(|&(_, p)| from.range_to(p) <= 5)
        .min_by_key(|&(id, _)| id)
        .map(|(_, p)| p)
}

fn run_invader(room: &RoomState, creep: &Creep, moves: &mut NpcMoves, table: &mut RoomIntentTable) {
    if creep.body.iter().any(|p| p.kind == BodyPartType::Heal) {
        run_invader_healer(room, creep, moves, table);
    } else {
        run_invader_attacker(room, creep, moves, table);
    }
    run_invader_shoot_at_will(room, creep, table);
}

/// Official `moveTo` for an invader, recording the `move` intent.
fn invader_move_to(
    room: &RoomState,
    creep: &Creep,
    target: Pos,
    range: u32,
    opts: PathOpts,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) -> bool {
    let find = || npc_find_path(room, creep.owner, creep.pos, target, range, opts);
    let Some(dir) = moves.move_to(creep, target, range, NPC_REUSE_PATH, find) else {
        return false;
    };
    table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false);
    true
}

fn invader_hostiles(room: &RoomState) -> Vec<(ObjId, Pos)> {
    let mut hostiles: Vec<(ObjId, Pos)> = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && !c.owner.is_npc())
        .map(|c| (c.id, c.pos))
        .chain(room.power_creeps.iter().filter(|c| !c.owner.is_npc()).map(|c| (c.id, c.pos)))
        .collect();
    // Official pretick walks `roomObjects` in creation (id) order, and ties pick the last match.
    hostiles.sort_unstable_by_key(|&(id, _)| id);
    hostiles
}

fn run_invader_healer(
    room: &RoomState,
    creep: &Creep,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    issue_invader_heal(room, creep, table);
    let hostiles: Vec<Pos> = invader_hostiles(room).into_iter().map(|(_, p)| p).collect();
    if creep.hits < creep.hits_max / 2 {
        retreat_invader_healer(room, creep, &hostiles, moves, table);
    } else {
        advance_invader_healer(room, creep, &hostiles, moves, table);
    }
}

fn issue_invader_heal(room: &RoomState, creep: &Creep, table: &mut RoomIntentTable) {
    // Official `invaders/healer.js:13`: first target with maximum missing HP wins ties.
    let best_heal = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && c.owner == creep.owner && creep.pos.range_to(c.pos) <= 3)
        .min_by_key(|c| std::cmp::Reverse(c.hits_max.saturating_sub(c.hits)));
    if let Some(target) = best_heal {
        let action = if creep.pos.range_to(target.pos) <= 1 {
            CreepAction::Heal(target.id)
        } else {
            CreepAction::RangedHeal(target.id)
        };
        table.record_creep(creep.owner, creep.id, &action, false);
    }
}

fn retreat_invader_healer(
    room: &RoomState,
    creep: &Creep,
    hostiles: &[Pos],
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    if let Some(dir) = flee_direction(room, creep.owner, creep.pos, hostiles, 4) {
        table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false);
        return;
    }
    let other_healers = invader_allies(room, creep, |c| c.active_parts(BodyPartType::Heal) > 0);
    if let Some((_, pos)) =
        find_closest_by_path(room, creep.owner, creep.pos, &other_healers, PathOpts::default())
    {
        invader_move_to(room, creep, pos, 1, PathOpts::default(), moves, table);
    }
}

fn advance_invader_healer(
    room: &RoomState,
    creep: &Creep,
    hostiles: &[Pos],
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    let injured: Vec<(ObjId, Pos)> = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && c.owner == creep.owner && c.hits < c.hits_max)
        .map(|c| (c.id, c.pos))
        .collect();
    let mut target =
        find_closest_by_path(room, creep.owner, creep.pos, &injured, PathOpts::default());
    if target.is_none() {
        if let Some(dir) = flee_direction(room, creep.owner, creep.pos, hostiles, 4) {
            table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false);
            return;
        }
        let fighters = invader_allies(room, creep, |c| c.active_parts(BodyPartType::Heal) == 0);
        target = find_closest_by_path(room, creep.owner, creep.pos, &fighters, PathOpts::default());
    }
    let Some((_, target_pos)) = target else {
        table.record_creep(creep.owner, creep.id, &CreepAction::Suicide, false);
        return;
    };
    if creep.pos.range_to(target_pos) > 1 {
        invader_move_to(room, creep, target_pos, 1, PathOpts::default(), moves, table);
    } else if let Some(dir) = creep.pos.direction_to(target_pos) {
        table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false);
    }
}

fn invader_allies(
    room: &RoomState,
    self_creep: &Creep,
    pred: impl Fn(&Creep) -> bool,
) -> Vec<(ObjId, Pos)> {
    room.creeps
        .iter()
        .filter(|c| !c.spawning && c.owner == self_creep.owner && c.id != self_creep.id && pred(c))
        .map(|c| (c.id, c.pos))
        .collect()
}

fn run_invader_attacker(
    room: &RoomState,
    creep: &Creep,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    let have_attack = creep.active_parts(BodyPartType::Attack) > 0;
    let have_ranged = creep.active_parts(BodyPartType::RangedAttack) > 0;
    let hostiles = invader_hostiles(room);
    let hostile_positions: Vec<Pos> = hostiles.iter().map(|&(_, p)| p).collect();

    if !have_attack
        && have_ranged
        && let Some(dir) = flee_direction(room, creep.owner, creep.pos, &hostile_positions, 3)
    {
        table.record_creep(creep.owner, creep.id, &CreepAction::Move(dir), false);
        return;
    }

    let mut target = retreat_wounded_ranged(room, creep, have_attack, moves, table);

    if have_attack
        && let Some(&(near_id, _)) = hostiles.iter().find(|&&(_, p)| creep.pos.range_to(p) <= 1)
    {
        table.record_creep(creep.owner, creep.id, &CreepAction::Attack(near_id), false);
    }

    if target.is_none() {
        target = pursue_invader_hostiles(room, creep, &hostiles, have_attack, moves, table);
    }

    let Some((target_id, _)) = target else {
        pursue_unreachable_spawns(room, creep, moves, table);
        return;
    };

    // Official `findAttack.js:101` always emits `attack(target)` (even with 0 active ATTACK parts).
    table.record_creep(creep.owner, creep.id, &CreepAction::Attack(target_id), false);
    // Official reads the cached path's first tile, which may predate this tick's position.
    if (have_attack || creep.active_parts(BodyPartType::Work) > 0)
        && let Some(path_head) = moves.path_head(creep.id)
    {
        attack_blocking_structure(room, creep, path_head, table);
    }
}

fn retreat_wounded_ranged(
    room: &RoomState,
    creep: &Creep,
    have_attack: bool,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) -> Option<(ObjId, Pos)> {
    if have_attack || creep.hits >= creep.hits_max / 2 {
        return None;
    }
    let healers = invader_allies(room, creep, |c| c.active_parts(BodyPartType::Heal) > 0);
    let opts = PathOpts { ignore_roads: true, ..PathOpts::default() };
    let target = find_closest_by_path(room, creep.owner, creep.pos, &healers, opts)?;
    invader_move_to(room, creep, target.1, 0, opts, moves, table).then_some(target)
}

fn pursue_invader_hostiles(
    room: &RoomState,
    creep: &Creep,
    hostiles: &[(ObjId, Pos)],
    have_attack: bool,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) -> Option<(ObjId, Pos)> {
    let passes = [
        PathOpts { ignore_roads: true, ignore_creeps: true, ..PathOpts::default() },
        PathOpts { ignore_roads: true, ignore_fortifications: true, ..PathOpts::default() },
        PathOpts { ignore_roads: true, ignore_destructible: true, ..PathOpts::default() },
    ];
    for opts in passes {
        if let Some(target) = find_closest_by_path(room, creep.owner, creep.pos, hostiles, opts) {
            if have_attack || creep.pos.range_to(target.1) > 3 {
                invader_move_to(room, creep, target.1, 0, opts, moves, table);
            }
            return Some(target);
        }
    }
    None
}

fn pursue_unreachable_spawns(
    room: &RoomState,
    creep: &Creep,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
) {
    let unreachable_spawn = room
        .structures
        .iter()
        .find(|s| {
            s.structure_type() == StructureType::Spawn
                && !check_path_reaches(room, creep.owner, creep.pos, s.pos)
        })
        .map(|s| s.pos);
    let Some(spawn_pos) = unreachable_spawn else {
        if room.controller().and_then(|c| c.owner).is_some() {
            table.record_creep(creep.owner, creep.id, &CreepAction::Suicide, false);
        }
        return;
    };
    let opts = PathOpts { ignore_roads: true, ignore_destructible: true, ..PathOpts::default() };
    invader_move_to(room, creep, spawn_pos, 0, opts, moves, table);
}

fn attack_blocking_structure(
    room: &RoomState,
    creep: &Creep,
    next_pos: Pos,
    table: &mut RoomIntentTable,
) {
    let Some(target) = room.structures.iter().find(|s| {
        s.pos == next_pos
            && s.structure_type().is_constructible()
            && s.structure_type() != StructureType::Spawn
    }) else {
        return;
    };
    if creep.active_parts(BodyPartType::RangedAttack) > 0 {
        table.record_creep(creep.owner, creep.id, &CreepAction::RangedAttack(target.id), false);
    }
    if creep.active_parts(BodyPartType::Work) > 0 {
        table.record_creep(creep.owner, creep.id, &CreepAction::Dismantle(target.id), false);
    } else {
        table.record_creep(creep.owner, creep.id, &CreepAction::Attack(target.id), false);
    }
}

fn run_invader_shoot_at_will(room: &RoomState, creep: &Creep, table: &mut RoomIntentTable) {
    if creep.active_parts(BodyPartType::RangedAttack) == 0 {
        return;
    }
    let target = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && !c.owner.is_npc() && creep.pos.range_to(c.pos) <= 3)
        .map(|c| (c.id, c.hits))
        .chain(
            room.power_creeps
                .iter()
                .filter(|c| !c.owner.is_npc() && creep.pos.range_to(c.pos) <= 3)
                .map(|c| (c.id, c.hits)),
        )
        // Official `_.min` keeps the first of equal `hits` in creation (id) order.
        .min_by_key(|&(id, hits)| (hits, id));
    if let Some((tid, _)) = target {
        table.record_creep(creep.owner, creep.id, &CreepAction::RangedAttack(tid), false);
    }
}

/// Official `keeper-lairs/tick.js`: schedules respawn (`+300`) when keeper is missing or damaged,
/// and spawns a fresh 50-part Source Keeper at `time >= next_spawn_time - 1`.
pub(crate) fn tick_keeper_lairs(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_creeps: &mut Vec<Creep>,
    expired_keepers: &mut Vec<ObjId>,
    time: u32,
) {
    let lair_indices: Vec<usize> = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| s.structure_type() == StructureType::KeeperLair)
        .map(|(i, _)| i)
        .collect();

    for idx in lair_indices {
        let lair_id = room.structures[idx].id;
        let lair_pos = room.structures[idx].pos;
        let keeper_name = format!("Keeper{lair_id}");
        let StructureData::KeeperLair { mut next_spawn_time } = room.structures[idx].data else {
            continue;
        };

        if next_spawn_time.is_none() {
            let healthy = room.creeps.iter().any(|c| {
                c.owner == UserId::SOURCE_KEEPER
                    && is_lair_keeper(&c.name, lair_id)
                    && c.hits >= 5000
            });
            if !healthy {
                next_spawn_time = Some(time + ENERGY_REGEN_TIME);
            }
        }

        if let Some(spawn_t) = next_spawn_time
            && time + 1 >= spawn_t
        {
            // Official `keeper-lairs/tick.js:22` calls `bulk.remove` without deleting from
            // `roomObjects`, so the replaced keeper still finishes its final `creeps/tick`.
            expired_keepers.extend(
                room.creeps
                    .iter()
                    .filter(|c| {
                        c.owner == UserId::SOURCE_KEEPER && is_lair_keeper(&c.name, lair_id)
                    })
                    .map(|c| c.id),
            );
            pending_creeps.push(make_source_keeper(id_gen.alloc(), keeper_name, lair_pos));
            next_spawn_time = None;
        }

        room.structures[idx].data = StructureData::KeeperLair { next_spawn_time };
    }
}

fn is_lair_keeper(name: &str, lair_id: ObjId) -> bool {
    name.strip_prefix("Keeper").and_then(|s| s.parse::<ObjId>().ok()) == Some(lair_id)
}

fn make_source_keeper(id: ObjId, name: String, pos: Pos) -> Creep {
    let mut parts = Vec::with_capacity(50);
    parts.extend(std::iter::repeat_n(BodyPartType::Tough, 17));
    parts.extend(std::iter::repeat_n(BodyPartType::Move, 13));
    for _ in 0..10 {
        parts.push(BodyPartType::Attack);
        parts.push(BodyPartType::RangedAttack);
    }
    Creep::new(id, name, UserId::SOURCE_KEEPER, pos, &parts)
}

#[cfg(test)]
#[path = "npc_oracle_tests.rs"]
mod oracle_tests;
