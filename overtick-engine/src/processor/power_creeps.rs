use std::collections::BTreeSet;

use overtick_rules::{
    has_stronger_power_effect, is_disrupted_terminal, power_target_pos, tile_accepts_site,
};
use overtick_types::{
    Effect, EffectId, EventKind, GlobalIntent, ObjId, POWER_CREEP_CARRY,
    POWER_CREEP_DELETE_COOLDOWN_TICKS, POWER_CREEP_HITS, POWER_CREEP_LIFE_TIME,
    POWER_CREEP_MAX_LEVEL, POWER_CREEP_SPAWN_COOLDOWN_TICKS, Pos, PowerCreep, PowerCreepAccount,
    PowerCreepGlobalAction, PowerCreepTombstone, PowerId, PowerState, ResourceType, RoomEvent,
    RoomName, Say, Store, Structure, StructureData, StructureType, TOMBSTONE_DECAY_POWER_CREEP,
    Tombstone, UserId, power_creep_delete_cost, power_level,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    LoggedActionKind, Room,
    processor::{
        controller::truncate_utf16,
        harvest::{create_dropped_resource, decay_piles_before},
        intents::{MoveTarget, PowerCreepIntentSet},
        logistics::{take_from_target, transfer_into_target},
        movement::{MovementPlanner, execute_power_creep_move},
    },
    state::{Outbox, PowerCreepExit, RoomIdGen, RoomState, World},
};

pub(crate) fn user_used_power_levels(world: &World, user: UserId) -> u32 {
    world
        .power_creeps
        .values()
        .filter(|pc| pc.owner == user)
        .map(|pc| 1 + u32::from(pc.level))
        .sum()
}

pub(crate) fn process_global_power_creeps(
    world: &mut World,
    time: u32,
    intents: &[(UserId, GlobalIntent)],
    nuked_pcs: &BTreeSet<ObjId>,
) {
    let mut ordered: Vec<(u8, UserId, &PowerCreepGlobalAction)> = intents
        .iter()
        .filter_map(|(user, intent)| match intent {
            GlobalIntent::PowerCreep(action) => Some((global_power_stage(action), *user, action)),
            GlobalIntent::Market(_) | GlobalIntent::Flag(_) => None,
        })
        .collect();
    // Official `global-intents/power.js` executes power lifecycle stages in fixed order.
    ordered.sort_by_key(|&(stage, ..)| stage);

    // Official cancels write the db by id, so a later delete still sees the stored `deleteTime`.
    let deleting: BTreeSet<ObjId> =
        world.power_creeps.values().filter(|pc| pc.delete_time.is_some()).map(|pc| pc.id).collect();
    let mut just_spawned: BTreeSet<ObjId> = BTreeSet::new();
    for (_, user, action) in ordered {
        let seen = Seen { nuked: nuked_pcs, deleting: &deleting };
        dispatch_global_power_action(world, time, user, action, seen, &mut just_spawned);
    }
    sweep_dying_power_creeps(world, time, nuked_pcs);
}

const fn global_power_stage(action: &PowerCreepGlobalAction) -> u8 {
    match action {
        PowerCreepGlobalAction::Spawn { .. } => 0,
        PowerCreepGlobalAction::Suicide(_) => 1,
        PowerCreepGlobalAction::Delete { .. } | PowerCreepGlobalAction::CancelDelete { .. } => 2,
        PowerCreepGlobalAction::Upgrade { .. } => 3,
        PowerCreepGlobalAction::Create { .. } => 4,
        PowerCreepGlobalAction::Rename { .. } => 5,
    }
}

/// Power creeps as the global phase found them.
#[derive(Clone, Copy)]
struct Seen<'a> {
    nuked: &'a BTreeSet<ObjId>,
    deleting: &'a BTreeSet<ObjId>,
}

fn dispatch_global_power_action(
    world: &mut World,
    time: u32,
    user: UserId,
    action: &PowerCreepGlobalAction,
    seen: Seen<'_>,
    just_spawned: &mut BTreeSet<ObjId>,
) {
    let nuked_pcs = seen.nuked;
    match action {
        PowerCreepGlobalAction::Create { name, class } => {
            exec_create_power_creep(world, time, user, name, *class);
        }
        PowerCreepGlobalAction::Upgrade { id, power } => {
            exec_upgrade_power_creep(world, user, *id, *power);
        }
        PowerCreepGlobalAction::Spawn { name, power_spawn_id, room } => {
            exec_spawn_power_creep(world, time, user, name, *power_spawn_id, *room, just_spawned);
        }
        PowerCreepGlobalAction::Suicide(id) => {
            if world.power_creeps.get(id).is_some_and(|pc| pc.owner == user && pc.room.is_some()) {
                die_power_creep(world, time, *id, nuked_pcs.contains(id));
            }
        }
        PowerCreepGlobalAction::Delete { id } => {
            if let Some(pc) = world.power_creeps.get_mut(id)
                && pc.owner == user
                && pc.room.is_none()
                && !seen.deleting.contains(id)
            {
                pc.delete_time = Some(time + POWER_CREEP_DELETE_COOLDOWN_TICKS);
            }
        }
        PowerCreepGlobalAction::CancelDelete { id } => {
            if let Some(pc) = world.power_creeps.get_mut(id)
                && pc.owner == user
                && pc.room.is_none()
            {
                pc.delete_time = None;
            }
        }
        PowerCreepGlobalAction::Rename { id, name } => {
            exec_rename_power_creep(world, user, *id, name);
        }
    }
}

fn exec_create_power_creep(
    world: &mut World,
    time: u32,
    user: UserId,
    name: &SmolStr,
    class: overtick_types::PowerClass,
) {
    let max_levels = world.users.get(&user).map_or(0, |u| power_level(u.power));
    if user_used_power_levels(world, user) >= max_levels {
        return;
    }
    let trimmed = truncate_utf16(name, 50);
    if trimmed.is_empty()
        || world.power_creeps.values().any(|pc| pc.owner == user && pc.name == trimmed)
    {
        return;
    }
    let id = world.alloc_global_id(time);
    world.power_creeps.insert(
        id,
        PowerCreepAccount {
            id,
            name: trimmed,
            owner: user,
            class,
            level: 0,
            hits_max: POWER_CREEP_HITS,
            store_capacity: POWER_CREEP_CARRY,
            powers: Default::default(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );
}

fn exec_upgrade_power_creep(world: &mut World, user: UserId, id: ObjId, power: PowerId) {
    let max_levels = world.users.get(&user).map_or(0, |u| power_level(u.power));
    if user_used_power_levels(world, user) >= max_levels {
        return;
    }
    let info = power.info();
    let Some((new_level, new_hits_max, new_cap, new_power_lvl, room_opt)) =
        world.power_creeps.get_mut(&id).and_then(|pc| {
            if pc.owner != user || pc.level >= POWER_CREEP_MAX_LEVEL || info.class != pc.class {
                return None;
            }
            let cur_lvl = pc.powers.get(&power).map_or(0, |s| s.level);
            if cur_lvl >= 5 || pc.level < info.level[usize::from(cur_lvl)] {
                return None;
            }
            let entry = pc.powers.entry(power).or_insert(PowerState { level: 0, cooldown_time: 0 });
            entry.level += 1;
            let p_lvl = entry.level;
            pc.level += 1;
            pc.hits_max += POWER_CREEP_HITS;
            pc.store_capacity += POWER_CREEP_CARRY;
            Some((pc.level, pc.hits_max, pc.store_capacity, p_lvl, pc.room))
        })
    else {
        return;
    };
    if let Some(rname) = room_opt
        && let Some(room) = world.rooms.get_mut(&rname)
        && let Some(live) = room.power_creep_mut(id)
    {
        live.level = new_level;
        live.hits_max = new_hits_max;
        live.store.set_general_capacity(new_cap);
        live.powers
            .entry(power)
            .and_modify(|s| s.level = new_power_lvl)
            .or_insert(PowerState { level: new_power_lvl, cooldown_time: 0 });
    }
}

fn exec_spawn_power_creep(
    world: &mut World,
    time: u32,
    user: UserId,
    name: &SmolStr,
    power_spawn_id: ObjId,
    room_name: RoomName,
    just_spawned: &mut BTreeSet<ObjId>,
) {
    if just_spawned.contains(&power_spawn_id) {
        return;
    }
    let Some(spawn_pos) = world.rooms.get(&room_name).and_then(|room| {
        let ps = room.structure(power_spawn_id)?;
        if ps.structure_type() != StructureType::PowerSpawn
            || ps.owner != Some(user)
            || !room.is_structure_active(ps)
            || room.power_creeps.iter().any(|p| p.pos == ps.pos)
        {
            return None;
        }
        Some(ps.pos)
    }) else {
        return;
    };

    let Some(pc_id) = world.power_creeps.values().find_map(|pc| {
        let ready = pc.spawn_cooldown_time.is_some_and(|cd| cd <= time);
        (pc.owner == user && pc.name == *name && pc.room.is_none() && ready).then_some(pc.id)
    }) else {
        return;
    };

    let Some(acc) = world.power_creeps.get_mut(&pc_id) else {
        return;
    };
    acc.spawn_cooldown_time = None;
    acc.delete_time = None;
    acc.room = Some(room_name);
    let live = PowerCreep {
        id: acc.id,
        name: acc.name.clone(),
        owner: acc.owner,
        class: acc.class,
        pos: spawn_pos,
        level: acc.level,
        hits: acc.hits_max,
        hits_max: acc.hits_max,
        age_time: time + POWER_CREEP_LIFE_TIME,
        store: Store::with_general_capacity(acc.store_capacity),
        powers: acc.powers.clone(),
        say: None,
    };
    if let Some(room) = world.rooms.get_mut(&room_name) {
        room.power_creeps.push(live);
        room.log_action(pc_id, LoggedActionKind::Spawned);
        world.active_rooms.insert(room_name);
        just_spawned.insert(power_spawn_id);
    }
}

fn exec_rename_power_creep(world: &mut World, user: UserId, id: ObjId, name: &SmolStr) {
    let trimmed = truncate_utf16(name, 50);
    if trimmed.is_empty()
        || world.power_creeps.values().any(|pc| pc.owner == user && pc.name == trimmed)
    {
        return;
    }
    if let Some(acc) = world.power_creeps.get_mut(&id)
        && acc.owner == user
        && acc.room.is_none()
    {
        acc.name = trimmed;
    }
}

fn is_dying(pc: &PowerCreep, time: u32) -> bool {
    pc.hits == 0 || time >= pc.age_time.saturating_sub(1)
}

fn sweep_dying_power_creeps(world: &mut World, time: u32, nuked_pcs: &BTreeSet<ObjId>) {
    let mut dying = Vec::new();
    for room in world.rooms.values() {
        for pc in &room.power_creeps {
            if is_dying(pc, time) {
                dying.push(pc.id);
            }
        }
    }
    for id in dying {
        die_power_creep(world, time, id, nuked_pcs.contains(&id));
    }
    let deleted: Vec<(ObjId, UserId)> = world
        .power_creeps
        .values()
        .filter(|pc| pc.room.is_none() && pc.delete_time.is_some_and(|dt| dt <= time))
        .map(|pc| (pc.id, pc.owner))
        .collect();
    for (id, owner) in deleted {
        world.power_creeps.remove(&id);
        if let Some(u) = world.users.get_mut(&owner) {
            let cost = power_creep_delete_cost(u.power);
            u.power = u.power.saturating_add_signed(-cost);
        }
    }
}

fn die_power_creep(world: &mut World, time: u32, id: ObjId, killed_by_nuke: bool) {
    let Some(rname) = world.power_creeps.get(&id).and_then(|pc| pc.room) else {
        return;
    };
    let Some(removed) = world.rooms.get_mut(&rname).and_then(|room| {
        let idx = room.power_creeps.iter().position(|p| p.id == id)?;
        Some(room.power_creeps.remove(idx))
    }) else {
        return;
    };
    if let Some(acc) = world.power_creeps.get_mut(&id) {
        acc.room = None;
        acc.spawn_cooldown_time = Some(time + POWER_CREEP_SPAWN_COOLDOWN_TICKS);
    }
    if killed_by_nuke {
        return;
    }
    if world.rooms.contains_key(&rname) {
        // Official `_diePowerCreep` looks for a container, but the global phase loads only
        // terminals, power spawns and power creeps, so it never finds one.
        let mut tomb_store = Store::default();
        for (res, amt) in removed.store.iter() {
            tomb_store.add_unchecked(res, amt);
        }
        let tomb_id = world.alloc_global_id(time);
        let creep_saying =
            removed.say.as_ref().and_then(|s| s.is_public.then(|| s.message.clone()));
        let pc_meta = PowerCreepTombstone {
            class: removed.class,
            level: removed.level,
            powers: removed.powers,
        };
        if let Some(room_mut) = world.rooms.get_mut(&rname) {
            room_mut.tombstones.push(Tombstone {
                id: tomb_id,
                pos: removed.pos,
                creep_id: removed.id,
                creep_name: removed.name,
                creep_owner: removed.owner,
                creep_body: Vec::new(),
                creep_ticks_to_live: Some(removed.age_time.saturating_sub(time).cast_signed()),
                creep_saying,
                power_creep: Some(pc_meta),
                death_time: time,
                decay_time: time + TOMBSTONE_DECAY_POWER_CREEP,
                store: tomb_store,
            });
        }
    }
}

fn record_pc_move_target(
    room: &RoomState,
    planner: &mut MovementPlanner,
    actor: ObjId,
    mv: Option<MoveTarget>,
) {
    match mv {
        Some(MoveTarget::Dir(dir)) => planner.record_power_creep_move(room, actor, dir),
        Some(MoveTarget::Creep(tid)) => {
            if let Some(pc_pos) = room.power_creep(actor).map(|p| p.pos)
                && let Some(tpos) = room.creep(tid).map(|c| c.pos)
                && pc_pos.is_near_to(tpos)
                && let Some(dir) = pc_pos.direction_to(tpos)
            {
                planner.record_power_creep_move(room, actor, dir);
            }
        }
        None => {}
    }
}

/// Official `power-creeps/intents.js` order:
/// `move -> usePower -> withdraw -> transfer -> say -> drop -> pickup -> enableRoom -> renew`.
pub(crate) fn execute_single_pc_intents(
    room: &mut Room,
    id_gen: &mut RoomIdGen,
    pending_structures: &mut Vec<Structure>,
    planner: &mut MovementPlanner,
    time: u32,
    actor: ObjId,
    set: &PowerCreepIntentSet,
) {
    record_pc_move_target(room, planner, actor, set.mv);
    if let Some((power, target)) = set.use_power {
        exec_use_power(room, id_gen, pending_structures, time, actor, power, target);
    }
    if let Some((target, resource, amount)) = set.withdraw {
        exec_pc_withdraw(room, time, actor, target, resource, amount);
    }
    if let Some((target, resource, amount)) = set.transfer {
        exec_pc_transfer(room, actor, target, resource, amount);
    }
    if let Some((ref message, is_public)) = set.say
        && let Some(pc) = room.power_creep_mut(actor)
    {
        pc.say = Some(Say { message: truncate_utf16(message, 10), is_public });
    }
    if let Some((resource, amount)) = set.drop {
        exec_pc_drop(room, id_gen, actor, resource, amount);
    }
    if let Some(target_id) = set.pickup {
        exec_pc_pickup(room, actor, target_id);
    }
    if let Some(ctrl_id) = set.enable_room {
        exec_enable_room(room, time, actor, ctrl_id);
    }
    if let Some(target_id) = set.renew {
        exec_renew(room, time, actor, target_id);
    }
}

pub(super) fn tick_power_creeps(
    room: &mut RoomState,
    exec: &mut super::RoomExecCtx,
    nuked_pcs: &[ObjId],
    time: u32,
) {
    for i in 0..room.power_creeps.len() {
        decay_piles_before(room, &mut exec.piles_due, Some(room.power_creeps[i].id));
        execute_power_creep_move(room, &mut exec.id_gen, &exec.planner, time, i);

        let pc_id = room.power_creeps[i].id;
        if nuked_pcs.contains(&pc_id) {
            room.power_creeps[i].hits = 0;
        } else {
            let dmg = exec.ledger.damage.get(&pc_id).copied().unwrap_or(0.0);
            let heal = exec.ledger.heal.get(&pc_id).copied().unwrap_or(0);
            let hits = (f64::from(room.power_creeps[i].hits) - dmg + f64::from(heal))
                .clamp(0.0, f64::from(room.power_creeps[i].hits_max))
                .floor() as u32;
            room.power_creeps[i].hits = hits;
        }

        // Official `global.js` moves the DB copy across rooms, but `_diePowerCreep` builds the
        // tombstone from the pre-move object, so a dying PowerCreep stays in its source room.
        let dying = is_dying(&room.power_creeps[i], time);
        if let Some((dest_room, dest_pos)) = room.name.exit_transition(room.power_creeps[i].pos) {
            room.events.push(RoomEvent {
                object_id: pc_id,
                kind: EventKind::Exit { room: dest_room, pos: dest_pos },
            });
            if !dying {
                exec.pending_pc_exits.push((pc_id, dest_room, dest_pos));
            }
        } else if let Some((dest_room, dest_pos)) = pc_portal_exit(room, room.power_creeps[i].pos)
            && !dying
        {
            exec.pending_pc_exits.push((pc_id, dest_room, dest_pos));
        }
    }
}

pub(crate) fn flush_power_creep_exits(
    room: &mut RoomState,
    pending_pc_exits: Vec<(ObjId, RoomName, Pos)>,
    outbox: &mut Outbox,
) {
    for (pc_id, dest_room, dest_pos) in pending_pc_exits {
        if let Some(idx) = room.power_creeps.iter().position(|p| p.id == pc_id) {
            let pc = room.power_creeps.remove(idx);
            outbox.power_creep_exits.push(PowerCreepExit { power_creep: pc, dest_room, dest_pos });
        }
    }
}

fn pc_portal_exit(room: &RoomState, pos: Pos) -> Option<(RoomName, Pos)> {
    room.structures.iter().find_map(|s| match s.data {
        StructureData::Portal { destination_room, destination_pos, .. } if s.pos == pos => {
            Some((destination_room, destination_pos))
        }
        _ => None,
    })
}

fn exec_enable_room(room: &mut Room, time: u32, pc_id: ObjId, ctrl_id: ObjId) {
    let Some(pc) = room.power_creep(pc_id) else {
        return;
    };
    let (pc_pos, pc_owner) = (pc.pos, pc.owner);
    let Some(ctrl) = room.structure(ctrl_id) else {
        return;
    };
    if ctrl.structure_type() != StructureType::Controller
        || !pc_pos.is_near_to(ctrl.pos)
        || room.safe_mode_owner(time).is_some_and(|o| o != pc_owner)
    {
        return;
    }
    let target = ctrl.pos;
    room.power_enabled = true;
    room.log_action(pc_id, LoggedActionKind::Attack { target });
}

fn exec_renew(room: &mut Room, time: u32, pc_id: ObjId, target_id: ObjId) {
    let Some(pc_pos) = room.power_creep(pc_id).map(|p| p.pos) else {
        return;
    };
    let valid_target = room.structure(target_id).is_some_and(|s| {
        pc_pos.is_near_to(s.pos)
            && match s.structure_type() {
                StructureType::PowerBank => true,
                StructureType::PowerSpawn => room.is_structure_active(s),
                _ => false,
            }
    });
    if valid_target && let Some(pc) = room.power_creep_mut(pc_id) {
        pc.age_time = time + POWER_CREEP_LIFE_TIME;
        room.log_action(pc_id, LoggedActionKind::Healed { by: pc_pos });
    }
}

fn exec_use_power(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_structures: &mut Vec<Structure>,
    time: u32,
    pc_id: ObjId,
    power: PowerId,
    target_id: Option<ObjId>,
) {
    let Some((pc_pos, pc_owner, p_level, ops_cost)) =
        check_use_power_preconditions(room, time, pc_id, power, target_id)
    else {
        return;
    };
    let ok = match power {
        PowerId::GenerateOps => {
            exec_pwr_generate_ops(room, id_gen, pc_id, pc_pos, p_level);
            true
        }
        PowerId::OperateExtension => {
            target_id.is_some_and(|tid| exec_pwr_operate_extension(room, time, tid, p_level))
        }
        PowerId::Shield => {
            exec_pwr_shield(room, id_gen, pending_structures, time, pc_owner, pc_pos, p_level)
        }
        PowerId::OperateFactory => {
            target_id.is_some_and(|tid| exec_pwr_operate_factory(room, time, tid, p_level))
        }
        _ => target_id.is_some_and(|tid| exec_pwr_apply_effect(room, time, power, tid, p_level)),
    };
    if !ok {
        return;
    }
    let info = power.info();
    if let Some(pc) = room.power_creep_mut(pc_id) {
        pc.store.remove(ResourceType::Ops, ops_cost);
        if let Some(st) = pc.powers.get_mut(&power) {
            st.cooldown_time = time + info.cooldown;
        }
    }
    room.events.push(RoomEvent { object_id: pc_id, kind: EventKind::Power { power, target_id } });
}

fn check_use_power_preconditions(
    room: &RoomState,
    time: u32,
    pc_id: ObjId,
    power: PowerId,
    target_id: Option<ObjId>,
) -> Option<(Pos, UserId, u8, u32)> {
    let pc = room.power_creep(pc_id)?;
    if room.controller().is_some()
        && (!room.power_enabled || room.safe_mode_owner(time).is_some_and(|o| o != pc.owner))
    {
        return None;
    }
    let state = pc.powers.get(&power)?;
    if state.level == 0 || state.cooldown_time > time {
        return None;
    }
    let info = power.info();
    let ops = info.ops_for(state.level);
    if pc.store.amount(ResourceType::Ops) < ops {
        return None;
    }
    if let Some(max_range) = info.range {
        let tid = target_id?;
        let tpos = power_target_pos(room, tid)?;
        if !pc.pos.in_range_to(tpos, max_range) {
            return None;
        }
        if has_stronger_power_effect(room, tid, power, state.level, time) {
            return None;
        }
    }
    Some((pc.pos, pc.owner, state.level, ops))
}

fn exec_pwr_generate_ops(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pc_id: ObjId,
    pc_pos: Pos,
    level: u8,
) {
    let gain = PowerId::GenerateOps.info().effect_for(level) as u32;
    let overflow = if let Some(pc) = room.power_creep_mut(pc_id) {
        pc.store.add_unchecked(ResourceType::Ops, gain);
        let used = pc.store.used();
        let cap = pc.store.capacity_for(ResourceType::Ops).unwrap_or(0);
        if used > cap {
            let drop_amt = pc.store.amount(ResourceType::Ops).min(used - cap);
            pc.store.remove(ResourceType::Ops, drop_amt);
            drop_amt
        } else {
            0
        }
    } else {
        0
    };
    if overflow > 0 {
        create_dropped_resource(room, id_gen, pc_pos, ResourceType::Ops, overflow);
    }
}

fn exec_pwr_operate_extension(
    room: &mut RoomState,
    time: u32,
    target_id: ObjId,
    level: u8,
) -> bool {
    let Some(ctrl_owner) = room.controller().and_then(|c| c.owner) else {
        return false;
    };
    let Some((target_pos, target_energy)) = room.structure(target_id).and_then(|s| {
        let valid_kind = matches!(
            s.structure_type(),
            StructureType::Storage
                | StructureType::Terminal
                | StructureType::Factory
                | StructureType::Container
        );
        let owner_ok = s.owner.is_none_or(|o| o == ctrl_owner);
        let disrupted = is_disrupted_terminal(room, s, time);
        (valid_kind && owner_ok && !disrupted)
            .then_some((s.pos, s.store.amount(ResourceType::Energy)))
    }) else {
        return false;
    };

    let mut ext_indices: Vec<usize> = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.structure_type() == StructureType::Extension && s.owner == Some(ctrl_owner) && !s.off
        })
        .map(|(i, _)| i)
        .collect();
    let total_cap: u32 = ext_indices
        .iter()
        .map(|&i| room.structures[i].store.capacity_for(ResourceType::Energy).unwrap_or(0))
        .sum();
    let ratio = PowerId::OperateExtension.info().effect_for(level);
    let energy_limit = target_energy.min((f64::from(total_cap) * ratio) as u32);
    ext_indices.sort_by_key(|&i| target_pos.range_to(room.structures[i].pos));

    let mut sent = 0u32;
    for i in ext_indices {
        if sent >= energy_limit {
            break;
        }
        let free = room.structures[i].store.free_for(ResourceType::Energy);
        let add = (energy_limit - sent).min(free);
        if add > 0 {
            room.structures[i].store.add(ResourceType::Energy, add);
            sent += add;
        }
    }
    if sent == 0 {
        return false;
    }
    if let Some(target) = room.structure_mut(target_id) {
        target.store.remove(ResourceType::Energy, sent);
    }
    true
}

fn exec_pwr_shield(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_structures: &mut Vec<Structure>,
    time: u32,
    owner: UserId,
    pos: Pos,
    level: u8,
) -> bool {
    room.sites.retain(|s| s.pos != pos);
    if !tile_accepts_site(room, pos, StructureType::Rampart) {
        return false;
    }
    let info = PowerId::Shield.info();
    let end_time = time + info.duration_for(level);
    let hits = info.effect_for(level) as u32;
    let id = id_gen.alloc();
    pending_structures.push(Structure {
        id,
        pos,
        owner: Some(owner),
        hits,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: end_time },
    });
    room.effects
        .insert(id, SmallVec::from_slice(&[Effect { id: EffectId::PWR_SHIELD, level, end_time }]));
    true
}

fn exec_pwr_operate_factory(room: &mut RoomState, time: u32, target_id: ObjId, level: u8) -> bool {
    let Some(s) = room.structure_mut(target_id) else {
        return false;
    };
    let StructureData::Factory { level: ref mut f_level, .. } = s.data else {
        return false;
    };
    if *f_level == 0 {
        *f_level = level;
    } else if *f_level != level {
        return false;
    }
    apply_room_effect(room, target_id, PowerId::OperateFactory, level, time);
    true
}

fn exec_pwr_apply_effect(
    room: &mut RoomState,
    time: u32,
    power: PowerId,
    target_id: ObjId,
    level: u8,
) -> bool {
    if !matches_power_target(room, power, target_id) {
        return false;
    }
    apply_room_effect(room, target_id, power, level, time);
    true
}

fn matches_power_target(room: &RoomState, power: PowerId, target_id: ObjId) -> bool {
    match power {
        PowerId::DisruptSource | PowerId::RegenSource => room.source(target_id).is_some(),
        PowerId::RegenMineral => room
            .minerals
            .iter()
            .any(|m| m.id == target_id && m.amount > 0 && m.next_regeneration_time.is_none()),
        _ => room
            .structure(target_id)
            .is_some_and(|s| matches_structure_power(power, s.structure_type())),
    }
}

const fn matches_structure_power(power: PowerId, stype: StructureType) -> bool {
    match power {
        PowerId::OperateSpawn | PowerId::DisruptSpawn => matches!(stype, StructureType::Spawn),
        PowerId::OperateTower | PowerId::DisruptTower => matches!(stype, StructureType::Tower),
        PowerId::OperateStorage => matches!(stype, StructureType::Storage),
        PowerId::OperateLab => matches!(stype, StructureType::Lab),
        PowerId::OperateObserver => matches!(stype, StructureType::Observer),
        PowerId::OperateTerminal | PowerId::DisruptTerminal => {
            matches!(stype, StructureType::Terminal)
        }
        PowerId::OperatePower => matches!(stype, StructureType::PowerSpawn),
        PowerId::OperateController => matches!(stype, StructureType::Controller),
        PowerId::Fortify => {
            matches!(stype, StructureType::Rampart | StructureType::ConstructedWall)
        }
        _ => false,
    }
}

fn apply_room_effect(room: &mut RoomState, target_id: ObjId, power: PowerId, level: u8, time: u32) {
    let eid = power.effect_id();
    let end_time = time + power.info().duration_for(level);
    let list = room.effects.entry(target_id).or_default();
    list.retain(|e| e.id != eid);
    list.push(Effect { id: eid, level, end_time });
}

fn exec_pc_drop(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pc_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(idx) = room.power_creeps.iter().position(|p| p.id == pc_id) else {
        return;
    };
    let held = room.power_creeps[idx].store.amount(resource);
    let amount = requested.unwrap_or(held);
    if amount == 0 || amount > held {
        return;
    }
    let pos = room.power_creeps[idx].pos;
    room.power_creeps[idx].store.remove(resource, amount);
    create_dropped_resource(room, id_gen, pos, resource, amount);
}

fn exec_pc_pickup(room: &mut RoomState, pc_id: ObjId, target_id: ObjId) {
    let Some(pc_idx) = room.power_creeps.iter().position(|p| p.id == pc_id) else {
        return;
    };
    let pc_pos = room.power_creeps[pc_idx].pos;
    let Some(r_idx) = room.resources.iter().position(|r| r.id == target_id) else {
        return;
    };
    if !pc_pos.is_near_to(room.resources[r_idx].pos) {
        return;
    }
    let res_type = room.resources[r_idx].resource_type;
    let take = room.resources[r_idx].amount.min(room.power_creeps[pc_idx].store.free_for(res_type));
    if take == 0 {
        return;
    }
    room.power_creeps[pc_idx].store.add(res_type, take);
    room.resources[r_idx].amount -= take;
    if room.resources[r_idx].amount == 0 {
        room.resources.remove(r_idx);
    }
}

fn exec_pc_transfer(
    room: &mut RoomState,
    pc_id: ObjId,
    target_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(pc_idx) = room.power_creeps.iter().position(|p| p.id == pc_id) else {
        return;
    };
    let pc_pos = room.power_creeps[pc_idx].pos;
    let held = room.power_creeps[pc_idx].store.amount(resource);
    if held == 0 {
        return;
    }
    if target_id == pc_id {
        let free = room.power_creeps[pc_idx].store.free_for(resource);
        let qty = requested.unwrap_or(held).min(held).min(free);
        if qty > 0 {
            room.events.push(RoomEvent {
                object_id: pc_id,
                kind: EventKind::Transfer { target_id, resource_type: resource, amount: qty },
            });
        }
        return;
    }
    let transferred = transfer_into_target(room, pc_pos, target_id, resource, held, requested);
    if transferred == 0 {
        return;
    }
    room.power_creeps[pc_idx].store.remove(resource, transferred);
    room.events.push(RoomEvent {
        object_id: pc_id,
        kind: EventKind::Transfer { target_id, resource_type: resource, amount: transferred },
    });
}

fn exec_pc_withdraw(
    room: &mut RoomState,
    time: u32,
    pc_id: ObjId,
    target_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(pc_idx) = room.power_creeps.iter().position(|p| p.id == pc_id) else {
        return;
    };
    let pc_pos = room.power_creeps[pc_idx].pos;
    let pc_owner = room.power_creeps[pc_idx].owner;
    if room.safe_mode_owner(time).is_some_and(|o| o != pc_owner) {
        return;
    }
    let empty = room.power_creeps[pc_idx].store.free_for(resource);
    if empty == 0 {
        return;
    }
    let max_take = requested.map_or(empty, |r| r.min(empty));
    let taken = take_from_target(room, time, pc_pos, pc_owner, target_id, resource, max_take);
    if taken == 0 {
        return;
    }
    room.power_creeps[pc_idx].store.add(resource, taken);
    room.events.push(RoomEvent {
        object_id: target_id,
        kind: EventKind::Transfer { target_id: pc_id, resource_type: resource, amount: taken },
    });
}
