use overtick_rules::{active_effect_inclusive, has_factory_operate_effect, is_invulnerable};
use overtick_types::{
    AttackType, DestroyedObjectType, EffectId, EventKind, Nuke, ObjId, Pos, PowerId, ResourceType,
    RoomEvent, RoomName, StructureData, StructureType,
    commodities::commodity_recipe,
    constants::{
        CONTROLLER_NUKE_BLOCKED_UPGRADE, NUKE_DAMAGE_CENTER, NUKE_DAMAGE_SPLASH, NUKE_LAND_TIME,
        NUKE_RANGE, NUKER_COOLDOWN, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY,
        POWER_SPAWN_ENERGY_RATIO,
    },
};

use crate::{
    LoggedActionKind, Room,
    processor::intents::RoomIntentTable,
    state::{NukeLaunch, Outbox, RoomIdGen, RoomState},
};

/// Official `nukes/pretick.js`: clears `spawnCreep` intents on the detonation tick (`land_time == time + 1`).
pub(crate) fn pretick_nukes(room: &RoomState, time: u32, table: &mut RoomIntentTable) {
    let detonating = room.nukes.iter().any(|n| n.land_time == time + 1);
    if !detonating {
        return;
    }
    for set in table.spawns.values_mut() {
        set.create_creep = None;
    }
}

pub(crate) fn exec_process_power(
    room: &mut RoomState,
    outbox: &mut Outbox,
    time: u32,
    actor: ObjId,
) {
    let Some(idx) = room.structures.iter().position(|s| s.id == actor) else {
        return;
    };
    if room.structures[idx].structure_type() != StructureType::PowerSpawn
        || !room.is_structure_active(&room.structures[idx])
    {
        return;
    }
    let held_power = room.structures[idx].store.amount(ResourceType::Power);
    let bonus = active_effect_inclusive(room, actor, EffectId::PWR_OPERATE_POWER, time)
        .map_or(0, |e| PowerId::OperatePower.info().effect_for(e.level) as u32);
    let amount = if bonus > 0 { held_power.min(1 + bonus) } else { 1 };
    let energy_needed = amount * POWER_SPAWN_ENERGY_RATIO;
    if held_power < amount
        || room.structures[idx].store.amount(ResourceType::Energy) < energy_needed
    {
        return;
    }
    room.structures[idx].store.remove(ResourceType::Power, amount);
    room.structures[idx].store.remove(ResourceType::Energy, energy_needed);
    if let Some(owner) = room.structures[idx].owner {
        outbox.power_gains.push((owner, u64::from(amount)));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_launch_nuke(
    room: &mut RoomState,
    outbox: &mut Outbox,
    time: u32,
    actor: ObjId,
    target_room: RoomName,
    target_pos: Pos,
    is_protected_area: bool,
) {
    if is_protected_area {
        return;
    }
    let Some(idx) = room.structures.iter().position(|s| s.id == actor) else {
        return;
    };
    if !room.is_structure_active(&room.structures[idx]) {
        return;
    }
    let StructureData::Nuker { cooldown_time } = room.structures[idx].data else {
        return;
    };
    if cooldown_time > time || room.name.distance_to(target_room) > NUKE_RANGE {
        return;
    }
    let energy_cap = room.structures[idx]
        .store
        .capacity_for(ResourceType::Energy)
        .unwrap_or(NUKER_ENERGY_CAPACITY);
    let ghodium_cap = room.structures[idx]
        .store
        .capacity_for(ResourceType::Ghodium)
        .unwrap_or(NUKER_GHODIUM_CAPACITY);
    if room.structures[idx].store.amount(ResourceType::Energy) < energy_cap
        || room.structures[idx].store.amount(ResourceType::Ghodium) < ghodium_cap
    {
        return;
    }
    room.structures[idx].store.remove(ResourceType::Energy, energy_cap);
    room.structures[idx].store.remove(ResourceType::Ghodium, ghodium_cap);
    room.structures[idx].data = StructureData::Nuker { cooldown_time: time + NUKER_COOLDOWN };

    outbox.nuke_launches.push(NukeLaunch {
        target_room,
        target_pos,
        launch_room: room.name,
        land_time: time + NUKE_LAND_TIME,
    });
}

pub(crate) fn exec_factory_produce(
    room: &mut Room,
    time: u32,
    actor: ObjId,
    resource: ResourceType,
) {
    let Some(idx) = room.structures.iter().position(|s| s.id == actor) else {
        return;
    };
    let Some(recipe) = commodity_recipe(resource) else {
        return;
    };
    let StructureData::Factory { level, cooldown_time } = room.structures[idx].data else {
        return;
    };
    if cooldown_time > time || !room.is_structure_active(&room.structures[idx]) {
        return;
    }
    if let Some(req_level) = recipe.level {
        if level != req_level {
            return;
        }
        if level > 0 && !has_factory_operate_effect(room, actor, req_level, time) {
            return;
        }
    }
    if !factory_can_afford_and_fit(&room.structures[idx].store, recipe) {
        return;
    }
    for &(comp, needed) in recipe.components {
        room.structures[idx].store.remove(comp, needed);
    }
    room.structures[idx].store.add_unchecked(resource, recipe.amount);
    room.structures[idx].data =
        StructureData::Factory { level, cooldown_time: time + recipe.cooldown };
    let pos = room.structures[idx].pos;
    room.log_action(actor, LoggedActionKind::Produce { pos, resource });
}

fn factory_can_afford_and_fit(
    store: &overtick_types::Store,
    recipe: &overtick_types::CommodityRecipe,
) -> bool {
    for &(comp, needed) in recipe.components {
        if store.amount(comp) < needed {
            return false;
        }
    }
    let cap = store.capacity_for(recipe.resource).unwrap_or(0);
    let comp_total: u32 = recipe.components.iter().map(|&(_, n)| n).sum();
    let after = store.used().saturating_sub(comp_total).saturating_add(recipe.amount);
    cap > 0 && after <= cap
}

/// Official `nukes/tick.js`: detonates at `time == land_time - 1` and removes at `time >= land_time`.
pub(crate) fn tick_nukes(
    room: &mut RoomState,
    outbox: &mut Outbox,
    id_gen: &RoomIdGen,
    time: u32,
    is_protected_area: bool,
) {
    if room.nukes.is_empty() {
        return;
    }
    if is_protected_area {
        room.nukes.clear();
        return;
    }
    let detonating: Vec<Nuke> =
        room.nukes.iter().filter(|n| n.land_time == time + 1).cloned().collect();
    for nuke in detonating {
        detonate_nuke(room, outbox, &nuke, id_gen, time);
    }
    room.nukes.retain(|n| time < n.land_time);
}

fn detonate_nuke(
    room: &mut RoomState,
    outbox: &mut Outbox,
    nuke: &Nuke,
    id_gen: &RoomIdGen,
    time: u32,
) {
    let killed_creeps: Vec<ObjId> = room.creeps.drain(..).map(|c| c.id).collect();
    for creep_id in killed_creeps {
        room.events.push(RoomEvent {
            object_id: creep_id,
            kind: EventKind::ObjectDestroyed { object_type: DestroyedObjectType::Creep },
        });
    }
    for pc in &mut room.power_creeps {
        pc.hits = 0;
        outbox.nuked_power_creeps.push(pc.id);
    }
    // Official `bulk.remove(target._id)` misses objects inserted this tick, which have no `_id`
    // yet; only `_create-energy` gives its piles one.
    let fresh = |id: ObjId| id_gen.allocated_this_tick(id);
    room.resources.clear();
    room.sites.retain(|s| fresh(s.id));
    room.tombstones.retain(|t| fresh(t.id));
    room.ruins.retain(|r| fresh(r.id));
    for s in &mut room.structures {
        if let StructureData::Spawn { ref mut spawning, .. } = s.data {
            *spawning = None;
        }
    }

    apply_nuke_splash_damage(room, nuke, id_gen);
    apply_nuke_controller_effects(room, time);
}

fn apply_nuke_splash_damage(room: &mut RoomState, nuke: &Nuke, id_gen: &RoomIdGen) {
    let cx = i16::from(nuke.pos.x());
    let cy = i16::from(nuke.pos.y());
    for dx in -2i16..=2 {
        for dy in -2i16..=2 {
            let (nx, ny) = (cx + dx, cy + dy);
            let Some(pos) =
                u8::try_from(nx).ok().zip(u8::try_from(ny).ok()).and_then(|(x, y)| Pos::new(x, y))
            else {
                continue;
            };
            let range = dx.unsigned_abs().max(dy.unsigned_abs());
            let damage = if range == 0 { NUKE_DAMAGE_CENTER } else { NUKE_DAMAGE_SPLASH };
            apply_nuke_tile_damage(room, id_gen, nuke.id, pos, damage);
        }
    }
}

fn apply_nuke_tile_damage(
    room: &mut RoomState,
    id_gen: &RoomIdGen,
    nuke_id: ObjId,
    pos: Pos,
    mut damage: u32,
) {
    if let Some(rampart_id) = room
        .structures
        .iter()
        .find(|s| s.pos == pos && s.structure_type() == StructureType::Rampart && s.hits > 0)
        .map(|s| s.id)
    {
        let rampart_hits = room.structure(rampart_id).map_or(0, |s| s.hits);
        damage_structure_by_nuke(room, id_gen, nuke_id, rampart_id, damage);
        damage = damage.saturating_sub(rampart_hits);
    }
    if damage == 0 {
        return;
    }
    let targets: Vec<ObjId> = room
        .structures
        .iter()
        .filter(|s| s.pos == pos && s.hits > 0 && s.structure_type() != StructureType::Rampart)
        .map(|s| s.id)
        .collect();
    for target_id in targets {
        damage_structure_by_nuke(room, id_gen, nuke_id, target_id, damage);
    }
}

fn damage_structure_by_nuke(
    room: &mut RoomState,
    id_gen: &RoomIdGen,
    nuke_id: ObjId,
    target_id: ObjId,
    damage: u32,
) {
    // Official `_damage` skips objects inserted this tick, though a new rampart still shields.
    if id_gen.allocated_this_tick(target_id) {
        return;
    }
    let Some(idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if room.structures[idx].hits == 0 {
        return;
    }
    let stype = room.structures[idx].structure_type();
    let is_timed_wall = matches!(
        room.structures[idx].data,
        StructureData::ConstructedWall { decay_time: Some(_), .. }
    );
    if is_timed_wall {
        crate::processor::structures::clear_newbie_walls(room);
    } else if room.structures[idx].hits <= damage {
        room.structures.remove(idx);
        room.effects.remove(&target_id);
        if stype == StructureType::InvaderCore {
            crate::processor::structures::reset_controller_after_core(room);
        }
        // Official structures/_destroy.js skips Ruin creation when attackType == EVENT_ATTACK_TYPE_NUKE.
        room.events.push(RoomEvent {
            object_id: target_id,
            kind: EventKind::ObjectDestroyed { object_type: DestroyedObjectType::Structure(stype) },
        });
    } else {
        room.structures[idx].hits -= damage;
    }
    room.events.push(RoomEvent {
        object_id: nuke_id,
        kind: EventKind::Attack { target_id, damage, attack_type: AttackType::Nuke },
    });
}

fn apply_nuke_controller_effects(room: &mut RoomState, time: u32) {
    let Some(ctrl_id) = room.controller().map(|c| c.id) else {
        return;
    };
    let invulnerable = is_invulnerable(room, ctrl_id, time);
    let Some(ctrl) = room.structure_mut(ctrl_id) else {
        return;
    };
    let owned = ctrl.owner.is_some();
    let StructureData::Controller {
        ref mut safe_mode,
        ref mut safe_mode_cooldown,
        ref mut upgrade_blocked,
        ..
    } = ctrl.data
    else {
        return;
    };
    if safe_mode.is_some_and(|end| end > time) {
        *safe_mode = Some(time);
        *safe_mode_cooldown = None;
    }
    if owned && !invulnerable && upgrade_blocked.is_none_or(|end| end < time) {
        *upgrade_blocked = Some(time + CONTROLLER_NUKE_BLOCKED_UPGRADE);
    }
}
