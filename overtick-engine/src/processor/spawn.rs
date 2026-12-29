use std::collections::BTreeMap;

use overtick_rules::active_effect;
use overtick_types::{
    BodyPartType, Creep, Direction, ObjId, Pos, PowerId, ResourceType, SpawnAction, SpawningCreep,
    StructureData, StructureType, TileTerrain, UserId,
    constants::{
        CREEP_LIFE_TIME, MAX_CREEP_SIZE, SPAWN_ENERGY_CAPACITY, body_cost, controller_structures,
        creep_spawn_time, renew_creep_cost, renew_creep_effect,
    },
};
use smallvec::SmallVec;

use crate::{
    LoggedActionKind, Room,
    processor::{
        combat::{CombatLedger, kill_creep_with_rate},
        movement::MovementPlanner,
    },
    state::{RoomIdGen, RoomState},
};

/// Official `_calc_spawns.js`: the `off` flags of spawns and extensions by RCL cap and distance
/// to the controller. Official writes them by id, which the driver persists only after the tick.
pub(crate) fn calc_spawn_and_extension_off(room: &RoomState) -> Vec<(ObjId, bool)> {
    let Some((ctrl_pos, rcl)) = room.controller().map(|c| match c.data {
        StructureData::Controller { level, .. } => (c.pos, level),
        _ => (c.pos, 0),
    }) else {
        return Vec::new();
    };
    [StructureType::Spawn, StructureType::Extension]
        .into_iter()
        .flat_map(|stype| {
            let cap = usize::from(controller_structures(stype, rcl));
            let mut kind: Vec<_> =
                room.structures.iter().filter(|s| s.structure_type() == stype).collect();
            if kind.len() > cap {
                kind.sort_by_key(|s| ctrl_pos.range_to(s.pos));
            }
            let over = kind.len() > cap;
            kind.into_iter().enumerate().map(move |(rank, s)| (s.id, over && rank >= cap))
        })
        .collect()
}

pub(crate) fn apply_spawn_and_extension_off(room: &mut RoomState, off: &[(ObjId, bool)]) {
    for &(id, value) in off {
        if let Some(s) = room.structures.iter_mut().find(|s| s.id == id) {
            s.off = value;
        }
    }
}

fn dedup_spawn_directions(directions: Option<&[Direction]>) -> SmallVec<[Direction; 8]> {
    let mut uniq = SmallVec::new();
    if let Some(dirs) = directions {
        for &d in dirs {
            if !uniq.contains(&d) {
                uniq.push(d);
            }
        }
    }
    uniq
}

fn find_ready_spawn(room: &RoomState, spawn_id: ObjId) -> Option<(usize, UserId, Pos)> {
    let s_idx = room.structures.iter().position(|s| s.id == spawn_id)?;
    let st = &room.structures[s_idx];
    if st.off || !room.is_structure_active(st) {
        return None;
    }
    let owner = st.owner?;
    let owned_ctrl = room.controller().is_some_and(|c| {
        c.owner == Some(owner)
            && matches!(c.data, StructureData::Controller { level, .. } if level >= 1)
    });
    if !owned_ctrl || matches!(st.data, StructureData::Spawn { spawning: Some(_), .. }) {
        return None;
    }
    Some((s_idx, owner, st.pos))
}

pub(crate) fn exec_spawn_create(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_creeps: &mut Vec<Creep>,
    time: u32,
    spawn_id: ObjId,
    action: &SpawnAction,
) {
    let SpawnAction::SpawnCreep { name, body, directions, energy_structures } = action else {
        return;
    };
    let Some((s_idx, owner, spawn_pos)) = find_ready_spawn(room, spawn_id) else {
        return;
    };
    if directions.as_ref().is_some_and(SmallVec::is_empty) {
        return;
    }
    let trimmed = &body[..body.len().min(MAX_CREEP_SIZE)];
    let cost = body_cost(trimmed);
    if !charge_energy(room, owner, spawn_pos, cost, energy_structures.as_deref()) {
        return;
    }

    let mut need_time = creep_spawn_time(trimmed.len());
    if let Some(effect) = active_effect(room, spawn_id, PowerId::OperateSpawn.effect_id(), time) {
        let ratio = PowerId::OperateSpawn.info().effect_for(effect.level);
        need_time = (f64::from(need_time) * ratio).ceil() as u32;
    }
    let uniq_dirs = dedup_spawn_directions(directions.as_deref());

    if let StructureData::Spawn { spawning, .. } = &mut room.structures[s_idx].data {
        *spawning = Some(SpawningCreep {
            name: name.clone(),
            need_time,
            spawn_time: time + need_time,
            directions: uniq_dirs,
        });
    }

    let mut creep = Creep::new(id_gen.alloc(), name.clone(), owner, spawn_pos, trimmed);
    creep.spawning = true;
    // Newly created spawning creeps are committed at end-of-tick (matches official `bulk.insert`).
    pending_creeps.push(creep);
}

pub(crate) fn exec_spawn_cancel(room: &mut RoomState, spawn_id: ObjId) {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == spawn_id) else {
        return;
    };
    let spawn_pos = room.structures[s_idx].pos;
    let Some(name) = (match &room.structures[s_idx].data {
        StructureData::Spawn { spawning: Some(sp), .. } => Some(sp.name.clone()),
        _ => None,
    }) else {
        return;
    };
    let Some(c_idx) =
        room.creeps.iter().position(|c| c.spawning && c.pos == spawn_pos && c.name == name)
    else {
        return;
    };
    room.creeps.remove(c_idx);
    if let StructureData::Spawn { spawning, .. } = &mut room.structures[s_idx].data {
        *spawning = None;
    }
}

pub(crate) fn exec_spawn_set_directions(
    room: &mut RoomState,
    spawn_id: ObjId,
    directions: &[Direction],
) {
    if directions.is_empty() {
        return;
    }
    let Some(spawn) = room.structure_mut(spawn_id) else {
        return;
    };
    if let StructureData::Spawn { spawning: Some(ref mut sp), .. } = spawn.data {
        let mut uniq: SmallVec<[Direction; 8]> = SmallVec::new();
        for &d in directions {
            if !uniq.contains(&d) {
                uniq.push(d);
            }
        }
        sp.directions = uniq;
    }
}

pub(crate) fn exec_spawn_renew(
    room: &mut Room,
    id_gen: &mut RoomIdGen,
    time: u32,
    spawn_id: ObjId,
    target_id: ObjId,
) {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == spawn_id) else {
        return;
    };
    let is_busy =
        matches!(room.structures[s_idx].data, StructureData::Spawn { spawning: Some(_), .. });
    let Some(owner) = room.structures[s_idx].owner else {
        return;
    };
    let spawn_pos = room.structures[s_idx].pos;
    if is_busy {
        return;
    }

    let Some(c_idx) = room.creeps.iter().position(|c| c.id == target_id) else {
        return;
    };
    let body_types: Vec<BodyPartType> = room.creeps[c_idx].body.iter().map(|p| p.kind).collect();
    if room.creeps[c_idx].owner != owner
        || room.creeps[c_idx].spawning
        || !spawn_pos.is_near_to(room.creeps[c_idx].pos)
        || body_types.contains(&BodyPartType::Claim)
    {
        return;
    }

    let effect = renew_creep_effect(body_types.len());
    // A creep born this tick has no `ageTime` until its next tick: official's NaN check lets the
    // renew through and `bulk.inc` counts from 0, so the creep dies of age in its own tick.
    let age = room.creeps[c_idx].age_time.unwrap_or(0);
    if room.creeps[c_idx].age_time.is_some() && age.saturating_add(effect) > time + CREEP_LIFE_TIME
    {
        return;
    }
    let cost = renew_creep_cost(&body_types);
    if !charge_energy(room, owner, spawn_pos, cost, None) {
        return;
    }
    let (creep_pos, overflow) = strip_boosts_and_renew(room, target_id, age + effect, spawn_pos);
    for (res, amt) in overflow {
        crate::processor::harvest::create_dropped_resource(room, id_gen, creep_pos, res, amt);
    }
    room.log_action(target_id, LoggedActionKind::Healed { by: spawn_pos });
}

fn strip_boosts_and_renew(
    room: &mut RoomState,
    target_id: ObjId,
    new_age: u32,
    fallback_pos: Pos,
) -> (Pos, Vec<(ResourceType, u32)>) {
    let Some(creep) = room.creep_mut(target_id) else {
        return (fallback_pos, Vec::new());
    };
    creep.age_time = Some(new_age);
    // Official `renew-creep.js` recalculates capacity only when it strips a boost.
    if creep.body.iter().all(|p| p.boost.is_none()) {
        return (creep.pos, Vec::new());
    }
    for part in &mut creep.body {
        part.boost = None;
    }
    let new_cap = creep.carry_capacity();
    creep.store.set_general_capacity(new_cap);
    let overflow = if creep.store.used() > new_cap {
        drain_creep_overflow(&mut creep.store, new_cap)
    } else {
        Vec::new()
    };
    (creep.pos, overflow)
}

fn drain_creep_overflow(
    store: &mut overtick_types::Store,
    new_cap: u32,
) -> Vec<(ResourceType, u32)> {
    let mut excess = store.used().saturating_sub(new_cap);
    let mut dropped = Vec::new();
    let held: Vec<(ResourceType, u32)> = store.iter().collect();
    for (res, amt) in held {
        if excess == 0 {
            break;
        }
        let drop = amt.min(excess);
        store.remove(res, drop);
        dropped.push((res, drop));
        excess -= drop;
    }
    dropped
}

pub(crate) fn exec_spawn_recycle(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &CombatLedger,
    time: u32,
    spawn_id: ObjId,
    target_id: ObjId,
) {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == spawn_id) else {
        return;
    };
    let Some(owner) = room.structures[s_idx].owner else {
        return;
    };
    let spawn_pos = room.structures[s_idx].pos;
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == target_id) else {
        return;
    };
    if room.creeps[c_idx].owner != owner
        || room.creeps[c_idx].spawning
        || !spawn_pos.is_near_to(room.creeps[c_idx].pos)
    {
        return;
    }
    let creep = room.creeps.remove(c_idx);
    let ttl = ledger.start_ttl.get(&creep.id).copied().unwrap_or(0);
    kill_creep_with_rate(room, id_gen, creep, ttl, time, 1.0);
}

fn charge_energy(
    room: &mut RoomState,
    owner: UserId,
    spawn_pos: Pos,
    cost: u32,
    explicit: Option<&[ObjId]>,
) -> bool {
    if let Some(list) = explicit {
        return charge_explicit(room, owner, cost, list);
    }
    let mut spawn_indices: Vec<usize> = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            !s.off && s.owner == Some(owner) && s.structure_type() == StructureType::Spawn
        })
        .map(|(i, _)| i)
        .collect();
    let mut ext_indices: Vec<usize> = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            !s.off && s.owner == Some(owner) && s.structure_type() == StructureType::Extension
        })
        .map(|(i, _)| i)
        .collect();

    let total: u32 = spawn_indices
        .iter()
        .chain(ext_indices.iter())
        .map(|&i| room.structures[i].store.amount(ResourceType::Energy))
        .sum();
    if total < cost {
        return false;
    }

    let mut cost = cost;
    if drain_structures_by_distance(room, &mut spawn_indices, spawn_pos, &mut cost) {
        return true;
    }
    drain_structures_by_distance(room, &mut ext_indices, spawn_pos, &mut cost);
    true
}

fn drain_structures_by_distance(
    room: &mut RoomState,
    indices: &mut [usize],
    origin: Pos,
    cost: &mut u32,
) -> bool {
    indices.sort_by_key(|&i| origin.range_to(room.structures[i].pos));
    for &i in indices.iter() {
        let taken = room.structures[i].store.remove(ResourceType::Energy, *cost);
        *cost -= taken;
        if *cost == 0 {
            return true;
        }
    }
    false
}

fn charge_explicit(room: &mut RoomState, owner: UserId, mut cost: u32, explicit: &[ObjId]) -> bool {
    let structures = room.structures.iter().enumerate().filter(|(_, s)| {
        !s.off
            && s.owner == Some(owner)
            && matches!(s.structure_type(), StructureType::Spawn | StructureType::Extension)
    });
    let mut unlisted: BTreeMap<_, _> = structures.map(|(i, s)| (s.id, i)).collect();
    let indices: Vec<_> = explicit.iter().filter_map(|id| unlisted.remove(id)).collect();
    let total: u32 =
        indices.iter().map(|&i| room.structures[i].store.amount(ResourceType::Energy)).sum();
    if total < cost {
        return false;
    }
    for i in indices {
        let taken = room.structures[i].store.remove(ResourceType::Energy, cost);
        cost -= taken;
        if cost == 0 {
            break;
        }
    }
    true
}

pub(crate) fn tick_spawns(
    room: &mut RoomState,
    id_gen: &RoomIdGen,
    planner: &MovementPlanner,
    energy_available_snapshot: u32,
    time: u32,
) {
    // Official loses updates to a spawn built this tick (it has no `_id` yet).
    let spawn_ids: Vec<ObjId> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::Spawn && !id_gen.allocated_this_tick(s.id))
        .map(|s| s.id)
        .collect();

    for spawn_id in spawn_ids {
        tick_single_spawn(room, planner, energy_available_snapshot, time, spawn_id);
    }
}

fn tick_single_spawn(
    room: &mut RoomState,
    planner: &MovementPlanner,
    energy_available_snapshot: u32,
    time: u32,
    spawn_id: ObjId,
) {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == spawn_id) else {
        return;
    };
    let spawn_pos = room.structures[s_idx].pos;
    let spawn_owner = room.structures[s_idx].owner;

    let disrupted =
        active_effect(room, spawn_id, PowerId::DisruptSpawn.effect_id(), time).is_some();
    if disrupted {
        if let StructureData::Spawn { spawning: Some(ref mut sp), .. } = room.structures[s_idx].data
        {
            sp.spawn_time = sp.spawn_time.saturating_add(1);
        }
    } else {
        let ready_spawning = match &room.structures[s_idx].data {
            StructureData::Spawn { spawning: Some(sp), .. }
                if time >= sp.spawn_time.saturating_sub(1) =>
            {
                Some((sp.name.clone(), sp.directions.clone()))
            }
            _ => None,
        };

        if let Some((creep_name, dirs)) = ready_spawning {
            let standing = Standing { planner, moved: &[] };
            let born_ok =
                try_born_creep(room, &standing, spawn_pos, spawn_owner, &creep_name, &dirs, time);
            update_spawn_after_birth(room, spawn_id, born_ok, time);
        }
    }

    if energy_available_snapshot < SPAWN_ENERGY_CAPACITY {
        regen_spawn_energy(room, spawn_id, spawn_owner);
    }
}

fn update_spawn_after_birth(room: &mut RoomState, spawn_id: ObjId, born_ok: bool, time: u32) {
    let Some(s) = room.structure_mut(spawn_id) else {
        return;
    };
    if let StructureData::Spawn { spawning, .. } = &mut s.data {
        if born_ok {
            *spawning = None;
        } else if let Some(sp) = spawning.as_mut() {
            sp.spawn_time = time + 1;
        }
    }
}

fn regen_spawn_energy(room: &mut RoomState, spawn_id: ObjId, spawn_owner: Option<UserId>) {
    let Some((ctrl_pos, rcl)) = room.controller().and_then(|ctrl| {
        if ctrl.owner.is_some() && ctrl.owner == spawn_owner {
            match ctrl.data {
                StructureData::Controller { level, .. } if level >= 1 => Some((ctrl.pos, level)),
                _ => None,
            }
        } else {
            None
        }
    }) else {
        return;
    };
    let cap = usize::from(controller_structures(StructureType::Spawn, rcl));
    let mut spawns: Vec<(ObjId, Pos)> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::Spawn)
        .map(|s| (s.id, s.pos))
        .collect();
    if spawns.len() > cap {
        spawns.sort_by_key(|(_, pos)| ctrl_pos.range_to(*pos));
        if !spawns.iter().take(cap).any(|(id, _)| *id == spawn_id) {
            return;
        }
    }
    if let Some(s) = room.structure_mut(spawn_id)
        && s.store.amount(ResourceType::Energy) < SPAWN_ENERGY_CAPACITY
    {
        s.store.add(ResourceType::Energy, 1);
    }
}

pub(crate) fn try_born_orphaned_creep(
    room: &mut RoomState,
    standing: &Standing,
    spawn_pos: Pos,
    spawn_owner: Option<UserId>,
    creep_name: &str,
    time: u32,
) -> bool {
    // Official `_born-creep.js` uses the spawner's directions for the creep it is busy with.
    let directions = room
        .structures
        .iter()
        .find_map(|s| match &s.data {
            StructureData::Spawn { spawning: Some(sp), .. }
            | StructureData::InvaderCore { spawning: Some(sp), .. }
                if s.pos == spawn_pos =>
            {
                Some(sp.directions.clone())
            }
            _ => None,
        })
        .unwrap_or_default();
    try_born_creep(room, standing, spawn_pos, spawn_owner, creep_name, &directions, time)
}

/// Where official `_born-creep` finds creeps: the object loop has already moved those it ticked.
pub(crate) struct Standing<'a> {
    pub planner: &'a MovementPlanner,
    pub moved: &'a [ObjId],
}

impl Standing<'_> {
    fn pos(&self, id: ObjId, current: Pos) -> Pos {
        if self.moved.contains(&id) { current } else { self.planner.pre_move_pos(id, current) }
    }
}

fn try_born_creep(
    room: &mut RoomState,
    standing: &Standing,
    spawn_pos: Pos,
    spawn_owner: Option<UserId>,
    creep_name: &str,
    preferred: &[Direction],
    time: u32,
) -> bool {
    let directions: SmallVec<[Direction; 8]> = if preferred.is_empty() {
        SmallVec::from_slice(&Direction::ALL)
    } else {
        SmallVec::from_slice(preferred)
    };

    // Official 4.4.3: in safe mode the owner's creeps may step over hostiles, so those don't block.
    let passable_owner = spawn_owner.filter(|&o| room.safe_mode_owner(time) == Some(o));
    let free = directions
        .iter()
        .filter_map(|&dir| spawn_pos.step(dir))
        .find(|&pos| !is_spawn_tile_blocked(room, standing, pos, passable_owner));
    free.is_some_and(|pos| place_born_creep(room, spawn_pos, creep_name, pos))
}

fn is_spawn_tile_blocked(
    room: &RoomState,
    standing: &Standing,
    pos: Pos,
    passable_owner: Option<UserId>,
) -> bool {
    if standing.planner.is_tile_busy(pos)
        || has_spawn_obstacle_entity(room, standing, pos, passable_owner)
    {
        return true;
    }
    if room.structures.iter().any(|s| s.pos == pos && s.structure_type().is_obstacle()) {
        return true;
    }
    if room.sites.iter().any(|s| s.pos == pos && s.structure_type.is_obstacle()) {
        return true;
    }
    room.terrain.get(pos) == TileTerrain::Wall && !room.has_road_at(pos)
}

fn has_spawn_obstacle_entity(
    room: &RoomState,
    standing: &Standing,
    pos: Pos,
    passable_owner: Option<UserId>,
) -> bool {
    let blocks = |owner: UserId| passable_owner.is_none_or(|o| o == owner);
    room.creeps.iter().any(|c| standing.pos(c.id, c.pos) == pos && blocks(c.owner))
        || room.power_creeps.iter().any(|pc| standing.pos(pc.id, pc.pos) == pos && blocks(pc.owner))
        || room.sources.iter().any(|s| s.pos == pos)
        || room.minerals.iter().any(|m| m.pos == pos)
        || room.deposits.iter().any(|d| d.pos == pos)
}

fn place_born_creep(room: &mut RoomState, spawn_pos: Pos, creep_name: &str, dest: Pos) -> bool {
    if let Some(creep) =
        room.creeps.iter_mut().find(|c| c.spawning && c.pos == spawn_pos && c.name == creep_name)
    {
        creep.pos = dest;
        creep.spawning = false;
    }
    // Official `_born-creep.js` leaves `ageTime` unset until `creeps/tick.js` initializes it,
    // and returns true once a free tile is found even if the spawning creep object is absent.
    true
}
