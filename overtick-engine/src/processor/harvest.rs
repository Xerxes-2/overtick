use overtick_rules::active_effect;
use overtick_types::{
    BodyPartType, BoostAction, DroppedResource, EventKind, ObjId, Pos, PowerId, ResourceType,
    RoomEvent, StructureData, StructureType,
    constants::{
        DEPOSIT_DECAY_TIME, ENERGY_DECAY, ENERGY_REGEN_TIME, EXTRACTOR_COOLDOWN,
        HARVEST_DEPOSIT_POWER, HARVEST_MINERAL_POWER, HARVEST_POWER, MINERAL_DENSITY,
        MINERAL_REGEN_TIME, SOURCE_ENERGY_CAPACITY, SOURCE_ENERGY_KEEPER_CAPACITY,
        SOURCE_ENERGY_NEUTRAL_CAPACITY, deposit_cooldown,
    },
};

use crate::state::{CreationKey, RoomIdGen, RoomState, creation_order};

/// The container catching what lands on `pos`.
pub(crate) fn container_at(
    room: &mut RoomState,
    pos: Pos,
) -> Option<&mut overtick_types::Structure> {
    room.structures
        .iter_mut()
        .find(|s| s.pos == pos && s.structure_type() == StructureType::Container && s.hits > 0)
}

pub(crate) fn create_dropped_resource(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pos: Pos,
    resource: ResourceType,
    mut amount: u32,
) {
    if amount == 0 {
        return;
    }
    if let Some(container) = container_at(room, pos) {
        let added = container.store.add(resource, amount);
        amount -= added;
    }
    if amount == 0 {
        return;
    }
    if let Some(pile) =
        room.resources.iter_mut().find(|r| r.pos == pos && r.resource_type == resource)
    {
        pile.amount = pile.amount.saturating_add(amount);
    } else {
        room.resources.push(DroppedResource {
            id: id_gen.alloc(),
            pos,
            resource_type: resource,
            amount,
        });
    }
}

pub(crate) fn exec_drop(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    creep_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[idx].spawning {
        return;
    }
    let held = room.creeps[idx].store.amount(resource);
    let amount = requested.filter(|&a| a > 0).unwrap_or(held);
    if amount == 0 || amount > held {
        return;
    }
    let pos = room.creeps[idx].pos;
    room.creeps[idx].store.remove(resource, amount);
    create_dropped_resource(room, id_gen, pos, resource, amount);
}

pub(crate) fn exec_harvest(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    extractor_cooldowns: &mut Vec<ObjId>,
    deposit_cooldowns: &mut Vec<(ObjId, u32)>,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    if let Some(s_idx) = room.sources.iter().position(|s| s.id == target_id) {
        exec_harvest_source(room, id_gen, c_idx, s_idx);
    } else if let Some(m_idx) = room.minerals.iter().position(|m| m.id == target_id) {
        exec_harvest_mineral(room, id_gen, extractor_cooldowns, c_idx, m_idx);
    } else if let Some(d_idx) = room.deposits.iter().position(|d| d.id == target_id) {
        exec_harvest_deposit(room, id_gen, deposit_cooldowns, time, c_idx, d_idx);
    }
}

fn exec_harvest_source(room: &mut RoomState, id_gen: &mut RoomIdGen, c_idx: usize, s_idx: usize) {
    let creep_id = room.creeps[c_idx].id;
    let creep_pos = room.creeps[c_idx].pos;
    let creep_owner = room.creeps[c_idx].owner;
    let target_id = room.sources[s_idx].id;
    if !creep_pos.is_near_to(room.sources[s_idx].pos) || room.sources[s_idx].energy == 0 {
        return;
    }
    if let Some(ctrl) = room.controller() {
        let hostile_owner = ctrl.owner.is_some_and(|o| o != creep_owner);
        let hostile_res = matches!(
            ctrl.data,
            StructureData::Controller { reservation: Some(ref r), .. } if r.user != creep_owner
        );
        if hostile_owner || hostile_res {
            return;
        }
    }
    let power = room.creeps[c_idx].part_effectiveness(
        BodyPartType::Work,
        BoostAction::Harvest,
        HARVEST_POWER,
        false,
    );
    if power == 0 {
        return;
    }
    let amount = room.sources[s_idx].energy.min(power);
    room.sources[s_idx].energy -= amount;
    room.sources[s_idx].invader_harvested =
        room.sources[s_idx].invader_harvested.saturating_add(amount);
    deposit_harvested(room, id_gen, c_idx, ResourceType::Energy, amount);
    room.events
        .push(RoomEvent { object_id: creep_id, kind: EventKind::Harvest { target_id, amount } });
}

fn exec_harvest_mineral(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    extractor_cooldowns: &mut Vec<ObjId>,
    c_idx: usize,
    m_idx: usize,
) {
    let creep_id = room.creeps[c_idx].id;
    let creep_pos = room.creeps[c_idx].pos;
    let creep_owner = room.creeps[c_idx].owner;
    let mineral_pos = room.minerals[m_idx].pos;
    let mineral_type = room.minerals[m_idx].mineral_type;
    let target_id = room.minerals[m_idx].id;
    if !creep_pos.is_near_to(mineral_pos) || room.minerals[m_idx].amount == 0 {
        return;
    }
    let Some(ext_id) = active_ready_extractor(room, mineral_pos, creep_owner) else {
        return;
    };
    let power = room.creeps[c_idx].part_effectiveness(
        BodyPartType::Work,
        BoostAction::Harvest,
        HARVEST_MINERAL_POWER,
        false,
    );
    if power == 0 {
        return;
    }
    let amount = room.minerals[m_idx].amount.min(power);
    room.minerals[m_idx].amount -= amount;
    deposit_harvested(room, id_gen, c_idx, mineral_type, amount);
    extractor_cooldowns.push(ext_id);
    // Official `harvest.js` logs `harvestAmount` (power) for mineral harvest events.
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::Harvest { target_id, amount: power },
    });
}

fn exec_harvest_deposit(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    deposit_cooldowns: &mut Vec<(ObjId, u32)>,
    time: u32,
    c_idx: usize,
    d_idx: usize,
) {
    let creep_pos = room.creeps[c_idx].pos;
    let deposit_pos = room.deposits[d_idx].pos;
    let deposit_type = room.deposits[d_idx].deposit_type;
    let deposit_id = room.deposits[d_idx].id;
    if !creep_pos.is_near_to(deposit_pos) || room.deposits[d_idx].cooldown_time > time {
        return;
    }
    let amount = room.creeps[c_idx].part_effectiveness(
        BodyPartType::Work,
        BoostAction::Harvest,
        HARVEST_DEPOSIT_POWER,
        false,
    );
    // Official `creeps/harvest.js:114-139` still refreshes cooldown & decayTime when `amount == 0`.
    if amount > 0 {
        deposit_harvested(room, id_gen, c_idx, deposit_type, amount);
        room.deposits[d_idx].harvested = room.deposits[d_idx].harvested.saturating_add(amount);
    }
    let harvested = room.deposits[d_idx].harvested;
    let cd = deposit_cooldown(harvested);
    if cd > 1 {
        deposit_cooldowns.push((deposit_id, cd));
    }
    room.deposits[d_idx].decay_time = time + DEPOSIT_DECAY_TIME;
}

pub(crate) fn tick_deposits(room: &mut RoomState, deposit_cooldowns: &[(ObjId, u32)], time: u32) {
    for &(id, cd) in deposit_cooldowns {
        if let Some(dep) = room.deposits.iter_mut().find(|d| d.id == id) {
            dep.cooldown_time = time + cd;
        }
    }
    room.deposits.retain(|d| !(d.decay_time > 0 && time >= d.decay_time.saturating_sub(1)));
}

fn active_ready_extractor(
    room: &RoomState,
    pos: Pos,
    user: overtick_types::UserId,
) -> Option<ObjId> {
    let ext = room
        .structures
        .iter()
        .find(|s| s.pos == pos && s.structure_type() == StructureType::Extractor)?;
    if ext.owner.is_some_and(|o| o != user) || !room.is_structure_active(ext) {
        return None;
    }
    match ext.data {
        StructureData::Extractor { cooldown: 0 } => Some(ext.id),
        _ => None,
    }
}

fn deposit_harvested(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    c_idx: usize,
    resource: ResourceType,
    amount: u32,
) {
    let creep_pos = room.creeps[c_idx].pos;
    room.creeps[c_idx].store.add_unchecked(resource, amount);
    let used = room.creeps[c_idx].store.used();
    let cap = room.creeps[c_idx].store.capacity_for(ResourceType::Energy).unwrap_or(0);
    if used > cap {
        let overflow = room.creeps[c_idx].store.amount(resource).min(used - cap);
        room.creeps[c_idx].store.remove(resource, overflow);
        create_dropped_resource(room, id_gen, creep_pos, resource, overflow);
    }
}

pub(crate) fn tick_minerals_and_extractors(
    room: &mut RoomState,
    extractor_cooldowns: &[ObjId],
    time: u32,
) {
    let regens: Vec<Option<(u8, u32)>> =
        room.minerals.iter().map(|m| active_mineral_regen(room, m.id, time)).collect();
    for (mineral, regen_eff) in room.minerals.iter_mut().zip(regens) {
        tick_single_mineral(mineral, regen_eff, time);
    }
    for s in &mut room.structures {
        if let StructureData::Extractor { ref mut cooldown } = s.data {
            *cooldown = cooldown.saturating_sub(1);
            if extractor_cooldowns.contains(&s.id) {
                *cooldown = EXTRACTOR_COOLDOWN;
            }
        }
    }
}

fn active_mineral_regen(room: &RoomState, id: ObjId, time: u32) -> Option<(u8, u32)> {
    active_effect(room, id, PowerId::RegenMineral.effect_id(), time).map(|e| (e.level, e.end_time))
}

fn tick_single_mineral(
    mineral: &mut overtick_types::Mineral,
    regen_eff: Option<(u8, u32)>,
    time: u32,
) {
    if mineral.amount == 0 {
        let regen = *mineral.next_regeneration_time.get_or_insert(time + MINERAL_REGEN_TIME);
        if time >= regen.saturating_sub(1) {
            mineral.next_regeneration_time = None;
            let old_density = mineral.density.clamp(1, 4);
            mineral.amount = MINERAL_DENSITY[usize::from(old_density)];
            mineral.density = next_mineral_density(mineral.id, old_density, time);
        }
    }
    if mineral.next_regeneration_time.is_none()
        && mineral.amount > 0
        && let Some((lvl, end_time)) = regen_eff
    {
        let info = PowerId::RegenMineral.info();
        if (end_time - time - 1).is_multiple_of(info.period) {
            mineral.amount = mineral.amount.saturating_add(info.effect_for(lvl) as u32);
        }
    }
}

fn next_mineral_density(id: ObjId, old_density: u8, time: u32) -> u8 {
    use overtick_types::constants::{
        DENSITY_LOW, DENSITY_ULTRA, MINERAL_DENSITY_CHANGE, MINERAL_DENSITY_PROBABILITY,
    };
    let mut seed = (id.raw() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(time);
    let mut next_unit = || {
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        ((z >> 11) as f64) / ((1u64 << 53) as f64)
    };
    let must_change = old_density == DENSITY_LOW || old_density == DENSITY_ULTRA;
    if !must_change && next_unit() >= MINERAL_DENSITY_CHANGE {
        return old_density;
    }
    for _ in 0..16 {
        let r = next_unit();
        for d in 1..=4u8 {
            if r <= MINERAL_DENSITY_PROBABILITY[usize::from(d)] {
                if d != old_density {
                    return d;
                }
                break;
            }
        }
    }
    if old_density == 2 { 3 } else { 2 }
}

struct SourceTickEffect {
    disrupted: bool,
    regen: Option<(u8, u32)>,
}

fn source_tick_effect(room: &RoomState, id: ObjId, time: u32) -> SourceTickEffect {
    let active = |power: PowerId| active_effect(room, id, power.effect_id(), time);
    let disrupted = active(PowerId::DisruptSource).is_some();
    let regen = active(PowerId::RegenSource).map(|e| (e.level, e.end_time));
    SourceTickEffect { disrupted, regen }
}

fn tick_single_source(
    source: &mut overtick_types::Source,
    eff: SourceTickEffect,
    target_cap: u32,
    time: u32,
) {
    if source.energy < source.energy_capacity {
        let regen_time = source.next_regeneration_time.get_or_insert(time + ENERGY_REGEN_TIME);
        if eff.disrupted {
            *regen_time = regen_time.saturating_add(1);
        }
        if time >= regen_time.saturating_sub(1) {
            source.next_regeneration_time = None;
            source.energy = source.energy_capacity;
        }
        if let Some((lvl, end_time)) = eff.regen {
            let info = PowerId::RegenSource.info();
            if end_time > time && (end_time - time - 1).is_multiple_of(info.period) {
                let gain = info.effect_for(lvl) as u32;
                source.energy = source.energy.saturating_add(gain).min(source.energy_capacity);
            }
        }
    }
    if source.energy_capacity != target_cap {
        source.energy_capacity = target_cap;
        source.energy = source.energy.min(target_cap);
    }
}

pub(crate) fn tick_sources(room: &mut RoomState, time: u32) {
    let target_cap = match room.controller() {
        None => SOURCE_ENERGY_KEEPER_CAPACITY,
        Some(ctrl) => {
            let claimed = ctrl.owner.is_some()
                || matches!(ctrl.data, StructureData::Controller { reservation: Some(_), .. });
            if claimed { SOURCE_ENERGY_CAPACITY } else { SOURCE_ENERGY_NEUTRAL_CAPACITY }
        }
    };

    let effects: Vec<SourceTickEffect> =
        room.sources.iter().map(|s| source_tick_effect(room, s.id, time)).collect();
    for (source, eff) in room.sources.iter_mut().zip(effects) {
        tick_single_source(source, eff, target_cap, time);
    }
}

/// The piles due to decay this tick with their slots in the object loop, newest first, so the
/// oldest pops off the end.
pub(crate) fn piles_due(room: &RoomState, id_gen: &RoomIdGen) -> Vec<(CreationKey, ObjId)> {
    let mut due: Vec<_> = room
        .resources
        .iter()
        .map(|r| {
            // A pile dropped by this tick's intents is keyed by the bulk insert counter, and
            // official's object loop walks integer keys first.
            let slot = if id_gen.allocated_this_tick(r.id) {
                CreationKey::default()
            } else {
                creation_order(r.id)
            };
            (slot, r.id)
        })
        .collect();
    due.sort_by_key(|&(slot, _)| std::cmp::Reverse(slot));
    due
}

/// Decays the piles in `due` that tick before `before` (all of them for `None`): official ticks
/// each pile in its own slot, after anything older dropped into it that tick.
pub(crate) fn decay_piles_before(
    room: &mut RoomState,
    due: &mut Vec<(CreationKey, ObjId)>,
    before: Option<ObjId>,
) {
    while let Some(&(slot, id)) = due.last() {
        if before.is_some_and(|b| slot >= creation_order(b)) {
            break;
        }
        due.pop();
        if let Some(i) = room.resources.iter().position(|r| r.id == id) {
            let res = &mut room.resources[i];
            res.amount -= res.amount.div_ceil(ENERGY_DECAY);
            if res.amount == 0 {
                room.resources.remove(i);
            }
        }
    }
}
