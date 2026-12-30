use std::cmp::Ordering;

use overtick_rules::active_effect;
use overtick_types::{
    DestroyedObjectType, Effect, EffectId, EventKind, ObjId, PowerId, Reservation, RoomEvent, Ruin,
    StructureData, StructureType, UserId,
    constants::{
        CONTAINER_DECAY, CONTAINER_DECAY_TIME, CONTAINER_DECAY_TIME_OWNED,
        CONTROLLER_ATTACK_BLOCKED_UPGRADE, CONTROLLER_CLAIM_DOWNGRADE, CONTROLLER_RESERVE,
        CONTROLLER_RESERVE_MAX, INVADER_CORE_CONTROLLER_DOWNGRADE, INVADER_CORE_CONTROLLER_POWER,
        RAMPART_DECAY_AMOUNT, RAMPART_DECAY_TIME, RAMPART_HITS_MAX, ROAD_DECAY_AMOUNT,
        ROAD_DECAY_TIME, RUIN_DECAY, RUIN_DECAY_POWER_BANK, STORAGE_CAPACITY,
        controller_structures,
    },
};
use smallvec::SmallVec;

use crate::{
    processor::{
        controller::ControllerTickState, harvest::create_dropped_resource,
        movement::MovementPlanner, work::road_terrain_multiplier,
    },
    state::{RoomIdGen, RoomState},
};

/// Official tops up its reservation every other tick, which would keep the room of every satellite
/// core awake for all its life. Ours lets a full one run down this far and refills it at once.
pub(crate) const CORE_RESERVATION_REFILL_AT: u32 = CONTROLLER_RESERVE_MAX - 100;

/// Official `structures/_destroy.js`: removes structure, clears spawning creep if spawn,
/// and spawns a `Ruin` holding the structure's store. Only damage-driven destruction emits `ObjectDestroyed`.
pub(crate) fn destroy_structure(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    target_id: ObjId,
    time: u32,
    emit_event: bool,
) {
    let Some(idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    let structure = room.structures.remove(idx);
    let stype = structure.structure_type();

    if let StructureData::Spawn { spawning: Some(ref sp), .. } = structure.data
        && let Some(owner) = structure.owner
    {
        room.creeps.retain(|c| !(c.owner == owner && c.name == sp.name && c.spawning));
    }

    let mut ruin_store = if stype == StructureType::InvaderCore {
        crate::stronghold::on_core_destroyed(room, &structure, time)
    } else {
        structure.store
    };
    ruin_store.set_general_capacity(0);

    let decay = if stype == StructureType::PowerBank { RUIN_DECAY_POWER_BANK } else { RUIN_DECAY };
    let collapse_end = room
        .effects
        .remove(&target_id)
        .and_then(|list| list.into_iter().find(|e| e.id == EffectId::COLLAPSE_TIMER))
        .map_or(0, |e| e.end_time);
    room.ruins.push(Ruin {
        id: id_gen.alloc(),
        pos: structure.pos,
        structure_id: structure.id,
        structure_type: stype,
        structure_owner: structure.owner,
        structure_hits_max: structure.hits_max,
        destroy_time: time,
        decay_time: (time + decay).max(collapse_end),
        store: ruin_store,
    });

    if emit_event {
        room.events.push(RoomEvent {
            object_id: target_id,
            kind: EventKind::ObjectDestroyed { object_type: DestroyedObjectType::Structure(stype) },
        });
    }
}

/// Official `creeps/_clear-newbie-walls.js`: removes all player-owned timed newbie walls.
pub(crate) fn clear_newbie_walls(room: &mut RoomState) {
    let mut removed = Vec::new();
    room.structures.retain(|s| {
        let is_player_newbie = s.owner.is_some()
            && matches!(s.data, StructureData::ConstructedWall { decay_time: Some(_), .. });
        if is_player_newbie {
            removed.push(s.id);
            false
        } else {
            true
        }
    });
    for id in removed {
        room.effects.remove(&id);
    }
}

pub(crate) fn tick_structures_decay(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    planner: &MovementPlanner,
    time: u32,
) {
    // Official loses every update to a structure built this tick (it has no `_id` yet), so those
    // sit this phase out; built last, they rejoin at the end in the same order.
    let fresh: Vec<_> =
        room.structures.extract_if(.., |s| id_gen.allocated_this_tick(s.id)).collect();
    tick_roads(room, time);
    tick_ramparts(room, time);
    tick_extensions_terminals_factories_walls(room, time);
    tick_storages(room, time);
    tick_containers(room, id_gen, time);
    tick_portals(room, time);
    tick_power_banks(room, time);
    tick_invader_cores(room, planner, time);
    tick_effects(room, time);
    room.structures.extend(fresh);
}

pub(crate) fn reset_controller_after_core(room: &mut RoomState) {
    room.power_enabled = false;
    if let Some(ctrl) =
        room.structures.iter_mut().find(|s| s.structure_type() == StructureType::Controller)
    {
        let cid = ctrl.id;
        ctrl.owner = None;
        if let StructureData::Controller {
            ref mut level,
            ref mut progress,
            ref mut downgrade_time,
            ref mut safe_mode,
            ref mut safe_mode_available,
            ref mut safe_mode_cooldown,
            ..
        } = ctrl.data
        {
            // Official `invader-core/{tick,destroy}.js` preserves `reservation`, `sign`, and `upgradeBlocked`.
            *level = 0;
            *progress = 0;
            *downgrade_time = None;
            *safe_mode = None;
            *safe_mode_available = 0;
            *safe_mode_cooldown = None;
        }
        room.effects.remove(&cid);
    }
}

/// Runs official `invader-core/pretick.js` (`deploy` / `handleController`) and core intents
/// (`transfer`, `createCreep`) before player intents execute.
pub(crate) fn run_invader_core_intents(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ctrl_state: &mut ControllerTickState,
    pending_creeps: &mut Vec<overtick_types::Creep>,
    time: u32,
    just_deployed: bool,
) {
    let core_info = room.structures.iter().find_map(|s| match &s.data {
        StructureData::InvaderCore { deploy_time, .. } => {
            Some((s.id, s.owner.unwrap_or(UserId::INVADER), deploy_time.is_some()))
        }
        _ => None,
    });
    let Some((core_id, core_owner, is_deploying)) = core_info else {
        return;
    };

    if !is_deploying && !just_deployed {
        crate::stronghold::tick_stronghold_refills(room, time);
        crate::stronghold::maybe_start_defender_spawn(room, id_gen, pending_creeps, time);
    }
    // Official `invader-core/intents.js` runs `createCreep` first, so a spawn started this
    // tick already blocks `attackController`.
    let is_spawning = room
        .structure(core_id)
        .is_some_and(|s| matches!(s.data, StructureData::InvaderCore { spawning: Some(_), .. }));
    invader_core_controller_action(room, ctrl_state, core_id, core_owner, is_spawning, time);
}

fn tick_invader_cores(room: &mut RoomState, planner: &MovementPlanner, time: u32) {
    let collapsed: Vec<(ObjId, bool)> = room
        .structures
        .iter()
        .filter(|s| {
            room.effects.get(&s.id).is_some_and(|l| {
                l.iter().any(|e| e.id == EffectId::COLLAPSE_TIMER && e.end_time <= time)
            })
        })
        .map(|s| (s.id, s.structure_type() == StructureType::InvaderCore))
        .collect();
    if !collapsed.is_empty() {
        if collapsed.iter().any(|&(_, is_core)| is_core) {
            reset_controller_after_core(room);
        }
        for (id, _) in &collapsed {
            room.structures.retain(|s| s.id != *id);
            room.effects.remove(id);
        }
    }

    crate::stronghold::tick_stronghold_birth(room, planner, time);
}

fn invader_core_controller_action(
    room: &mut RoomState,
    ctrl_state: &mut ControllerTickState,
    core_id: ObjId,
    core_owner: UserId,
    core_spawning: bool,
    time: u32,
) {
    let Some(c_idx) =
        room.structures.iter().position(|s| s.structure_type() == StructureType::Controller)
    else {
        return;
    };
    let ctrl_id = room.structures[c_idx].id;
    let ctrl_owner = room.structures[c_idx].owner;
    if ctrl_owner == Some(core_owner) {
        invader_core_upgrade_controller(room, c_idx, ctrl_id, core_id, time);
        return;
    }
    let StructureData::Controller {
        ref mut downgrade_time,
        ref mut reservation,
        upgrade_blocked,
        safe_mode,
        ..
    } = room.structures[c_idx].data
    else {
        return;
    };
    // Official `stronghold.js:143-147`: if no reservation or own reservation, issues
    // `reserveController` (no-op on player-claimed controller); only hostile reservations trigger
    // `attackController`, which itself skips while `core.spawning` is active.
    if reservation.as_ref().is_none_or(|r| r.user == core_owner) {
        if ctrl_owner.is_some() {
            return;
        }
        let res = reservation.get_or_insert(Reservation { user: core_owner, end_time: time + 1 });
        let amount = match res.end_time.saturating_sub(time).cmp(&CORE_RESERVATION_REFILL_AT) {
            Ordering::Less => INVADER_CORE_CONTROLLER_POWER * CONTROLLER_RESERVE,
            Ordering::Equal => CONTROLLER_RESERVE_MAX - CORE_RESERVATION_REFILL_AT,
            Ordering::Greater => return,
        };
        res.end_time += amount;
        room.events
            .push(RoomEvent { object_id: core_id, kind: EventKind::ReserveController { amount } });
        return;
    }
    if core_spawning {
        return;
    }
    let blocked = safe_mode.is_some_and(|sm| sm > time && ctrl_owner != Some(core_owner))
        || upgrade_blocked.is_some_and(|ub| ub > time);
    if blocked {
        return;
    }
    if let Some(res) = reservation.as_mut() {
        res.end_time =
            res.end_time.saturating_sub(INVADER_CORE_CONTROLLER_POWER * CONTROLLER_RESERVE);
    }
    if ctrl_owner.is_some() {
        let clamped = ctrl_state.subtract_downgrade_time(
            *downgrade_time,
            INVADER_CORE_CONTROLLER_POWER * CONTROLLER_CLAIM_DOWNGRADE,
        );
        *downgrade_time = Some(clamped);
        ctrl_state.pending_upgrade_blocked = Some(time + CONTROLLER_ATTACK_BLOCKED_UPGRADE);
    }
    room.events.push(RoomEvent { object_id: core_id, kind: EventKind::AttackController });
}

fn invader_core_upgrade_controller(
    room: &mut RoomState,
    c_idx: usize,
    ctrl_id: ObjId,
    core_id: ObjId,
    time: u32,
) {
    let StructureData::Controller { level, ref mut downgrade_time, upgrade_blocked, .. } =
        room.structures[c_idx].data
    else {
        return;
    };
    if level == 0 || upgrade_blocked.is_some_and(|ub| ub > time) {
        return;
    }
    let needs_refresh = downgrade_time
        .is_none_or(|dt| dt.saturating_sub(time) < INVADER_CORE_CONTROLLER_DOWNGRADE - 25);
    if !needs_refresh {
        return;
    }
    let end_time = time + INVADER_CORE_CONTROLLER_DOWNGRADE;
    *downgrade_time = Some(end_time);
    let effects = room.effects.entry(ctrl_id).or_default();
    if let Some(invuln) = effects.iter_mut().find(|e| e.id == EffectId::INVULNERABILITY) {
        invuln.end_time = end_time;
    } else {
        *effects =
            SmallVec::from_slice(&[Effect { id: EffectId::INVULNERABILITY, level: 0, end_time }]);
    }
    room.events.push(RoomEvent {
        object_id: core_id,
        kind: EventKind::UpgradeController { amount: 1, energy_spent: 0 },
    });
}

fn tick_portals(room: &mut RoomState, time: u32) {
    for s in &mut room.structures {
        if let StructureData::Portal {
            decay_time: ref mut dt @ None,
            unstable_time: ref mut ut,
            ..
        } = s.data
            && ut.is_some_and(|t| time >= t)
        {
            *dt = Some(time + overtick_types::constants::PORTAL_DECAY);
            *ut = None;
        }
    }
    let mut walls_to_clear = Vec::new();
    let mut removed_ids = Vec::new();
    room.structures.retain(|s| match s.data {
        StructureData::Portal { decay_time: Some(dt), .. } if time > dt => {
            if let Some(wall_pos) = overtick_types::Pos::new(s.pos.x() + 1, s.pos.y() + 1) {
                walls_to_clear.push(wall_pos);
            }
            removed_ids.push(s.id);
            false
        }
        _ => true,
    });
    for pos in walls_to_clear {
        if let Some(idx) = room
            .structures
            .iter()
            .position(|s| s.structure_type() == StructureType::ConstructedWall && s.pos == pos)
        {
            let w = room.structures.remove(idx);
            removed_ids.push(w.id);
        }
    }
    for id in removed_ids {
        room.effects.remove(&id);
    }
}

fn tick_power_banks(room: &mut RoomState, time: u32) {
    let mut removed_ids = Vec::new();
    room.structures.retain(|s| {
        if matches!(s.data, StructureData::PowerBank { decay_time } if time >= decay_time.saturating_sub(1))
        {
            removed_ids.push(s.id);
            false
        } else {
            true
        }
    });
    for id in removed_ids {
        room.effects.remove(&id);
    }
}

fn tick_effects(room: &mut RoomState, time: u32) {
    room.effects.retain(|_, list| {
        list.retain(|e| e.end_time > time);
        !list.is_empty()
    });
}

fn tick_roads(room: &mut RoomState, time: u32) {
    let mut i = 0;
    while i < room.structures.len() {
        let pos = room.structures[i].pos;
        let is_due = matches!(
            room.structures[i].data,
            StructureData::Road { next_decay_time } if time >= next_decay_time.saturating_sub(1)
        );
        if !is_due {
            i += 1;
            continue;
        }
        let decay = ROAD_DECAY_AMOUNT * road_terrain_multiplier(room, pos);
        room.structures[i].hits = room.structures[i].hits.saturating_sub(decay);
        if room.structures[i].hits == 0 {
            let dead = room.structures.remove(i);
            room.effects.remove(&dead.id);
        } else {
            if let StructureData::Road { next_decay_time } = &mut room.structures[i].data {
                *next_decay_time = time + ROAD_DECAY_TIME;
            }
            i += 1;
        }
    }
}

fn tick_ramparts(room: &mut RoomState, time: u32) {
    let ctrl_info = room.controller().map(|c| match c.data {
        StructureData::Controller { level, .. } => (c.owner, level),
        _ => (c.owner, 0),
    });

    let mut i = 0;
    while i < room.structures.len() {
        if room.structures[i].structure_type() != StructureType::Rampart {
            i += 1;
            continue;
        }
        let rid = room.structures[i].id;
        if let Some(end_time) = room
            .effects
            .get(&rid)
            .and_then(|list| list.iter().find(|e| e.id == EffectId::PWR_SHIELD))
            .map(|e| e.end_time)
        {
            if end_time <= time {
                room.structures.remove(i);
                room.effects.remove(&rid);
            } else {
                i += 1;
            }
            continue;
        }
        sync_rampart_hits_max(&mut room.structures[i], ctrl_info);
        if decay_rampart(&mut room.structures[i], time) {
            let dead = room.structures.remove(i);
            room.effects.remove(&dead.id);
        } else {
            i += 1;
        }
    }
}

fn prune_expired_timed_walls(room: &mut RoomState, time: u32, unowned_controller: bool) {
    let mut expired_walls = Vec::new();
    room.structures.retain(|s| match s.data {
        StructureData::ConstructedWall { decay_time: Some(dt), .. }
            if time >= dt.saturating_sub(1) || unowned_controller =>
        {
            expired_walls.push(s.id);
            false
        }
        _ => true,
    });
    for id in expired_walls {
        room.effects.remove(&id);
    }
}

fn tick_extensions_terminals_factories_walls(room: &mut RoomState, time: u32) {
    let ctrl_info = room.controller().map(|c| match c.data {
        StructureData::Controller { level, .. } => (c.owner, level),
        _ => (c.owner, 0),
    });
    prune_expired_timed_walls(room, time, ctrl_info.is_some_and(|(owner, _)| owner.is_none()));

    let Some((ctrl_owner, level)) = ctrl_info else {
        return;
    };
    let lvl = usize::from(level.min(8));
    let ext_cap = overtick_types::constants::EXTENSION_ENERGY_CAPACITY[lvl];
    let wall_max = if controller_structures(StructureType::ConstructedWall, level) > 0 {
        overtick_types::constants::WALL_HITS_MAX
    } else {
        0
    };
    for s in &mut room.structures {
        match s.data {
            StructureData::Extension => {
                s.store.set_resource_capacity(overtick_types::ResourceType::Energy, ext_cap);
            }
            StructureData::Terminal { .. } => {
                let active = level > 0
                    && ctrl_owner == s.owner
                    && controller_structures(StructureType::Terminal, level) > 0;
                let cap = if active { overtick_types::constants::TERMINAL_CAPACITY } else { 0 };
                s.store.set_general_capacity(cap);
            }
            StructureData::Factory { .. } => {
                let active = level > 0
                    && ctrl_owner == s.owner
                    && controller_structures(StructureType::Factory, level) > 0;
                let cap = if active { overtick_types::constants::FACTORY_CAPACITY } else { 0 };
                s.store.set_general_capacity(cap);
            }
            StructureData::ConstructedWall { newbie_wall: false, .. } => {
                s.hits_max = wall_max;
            }
            _ => {}
        }
    }
}

fn tick_storages(room: &mut RoomState, time: u32) {
    let Some((ctrl_owner, level)) = room.controller().map(|c| match c.data {
        StructureData::Controller { level, .. } => (c.owner, level),
        _ => (c.owner, 0),
    }) else {
        return;
    };
    let updates: Vec<(usize, u32)> = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| s.structure_type() == StructureType::Storage)
        .map(|(i, s)| {
            let active = level > 0
                && ctrl_owner == s.owner
                && controller_structures(StructureType::Storage, level) > 0;
            let mut cap = if active { STORAGE_CAPACITY } else { 0 };
            if cap > 0
                && let Some(eff) =
                    active_effect(room, s.id, PowerId::OperateStorage.effect_id(), time)
            {
                cap += PowerId::OperateStorage.info().effect_for(eff.level) as u32;
            }
            (i, cap)
        })
        .collect();
    for (i, cap) in updates {
        room.structures[i].store.set_general_capacity(cap);
    }
}

fn sync_rampart_hits_max(
    rampart: &mut overtick_types::Structure,
    ctrl_info: Option<(Option<overtick_types::UserId>, u8)>,
) {
    if rampart.owner == Some(UserId::INVADER) {
        return;
    }
    if let Some((ctrl_owner, level)) = ctrl_info {
        rampart.hits_max = if rampart.owner == ctrl_owner {
            RAMPART_HITS_MAX[usize::from(level.min(8))]
        } else {
            0
        };
    }
}

fn decay_rampart(rampart: &mut overtick_types::Structure, time: u32) -> bool {
    let is_due = matches!(
        rampart.data,
        StructureData::Rampart { next_decay_time, .. } if time >= next_decay_time.saturating_sub(1)
    );
    if !is_due {
        return false;
    }
    rampart.hits = rampart.hits.saturating_sub(RAMPART_DECAY_AMOUNT);
    if rampart.hits == 0 {
        return true;
    }
    if let StructureData::Rampart { next_decay_time, .. } = &mut rampart.data {
        *next_decay_time = time + RAMPART_DECAY_TIME;
    }
    false
}

fn tick_containers(room: &mut RoomState, id_gen: &mut RoomIdGen, time: u32) {
    let owned_room = room
        .controller()
        .is_some_and(|c| matches!(c.data, StructureData::Controller { level, .. } if level > 0));
    let decay_period = if owned_room { CONTAINER_DECAY_TIME_OWNED } else { CONTAINER_DECAY_TIME };

    let mut dropped = Vec::new();
    let mut i = 0;
    while i < room.structures.len() {
        let is_due = matches!(
            room.structures[i].data,
            StructureData::Container { next_decay_time } if time >= next_decay_time.saturating_sub(1)
        );
        if !is_due {
            i += 1;
            continue;
        }
        room.structures[i].hits = room.structures[i].hits.saturating_sub(CONTAINER_DECAY);
        if room.structures[i].hits == 0 {
            let cont = room.structures.remove(i);
            room.effects.remove(&cont.id);
            for (res, amt) in cont.store.iter() {
                dropped.push((cont.pos, res, amt));
            }
        } else {
            if let StructureData::Container { next_decay_time } = &mut room.structures[i].data {
                *next_decay_time = time + decay_period;
            }
            i += 1;
        }
    }
    for (pos, res, amt) in dropped {
        create_dropped_resource(room, id_gen, pos, res, amt);
    }
}

pub(crate) fn tick_ruins(room: &mut RoomState, id_gen: &mut RoomIdGen, time: u32) {
    let dropped = collect_expired(&mut room.ruins, time, |r| r.decay_time, |r| (r.pos, r.store));
    drop_collected_stores(room, id_gen, dropped);
}

pub(crate) fn tick_tombstones(room: &mut RoomState, id_gen: &mut RoomIdGen, time: u32) {
    // Official inserts a tombstone past its tick loop: one of this tick outlives even a 0 decay.
    let decay =
        |t: &overtick_types::Tombstone| if t.death_time == time { u32::MAX } else { t.decay_time };
    let dropped = collect_expired(&mut room.tombstones, time, decay, |t| (t.pos, t.store));
    drop_collected_stores(room, id_gen, dropped);
}

fn collect_expired<T>(
    items: &mut Vec<T>,
    time: u32,
    decay_time: impl Fn(&T) -> u32,
    extract: impl Fn(T) -> (overtick_types::Pos, overtick_types::Store),
) -> Vec<(overtick_types::Pos, overtick_types::Store)> {
    let mut expired = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if time >= decay_time(&items[i]).saturating_sub(1) {
            expired.push(extract(items.remove(i)));
        } else {
            i += 1;
        }
    }
    expired
}

fn drop_collected_stores(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    expired: Vec<(overtick_types::Pos, overtick_types::Store)>,
) {
    for (pos, store) in expired {
        for (res, amt) in store.iter() {
            create_dropped_resource(room, id_gen, pos, res, amt);
        }
    }
}
