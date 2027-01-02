use overtick_types::{
    AttackType, BodyPartType, BoostAction, EffectId, EventKind, ObjId, Pos, ResourceType,
    RoomEvent, Store, Structure, StructureData, StructureType, TileTerrain, UserId,
    boosts::boost_multiplier,
    constants::{
        BUILD_POWER, CONTAINER_CAPACITY, CONTAINER_DECAY_TIME, CONTAINER_HITS, DISMANTLE_COST,
        DISMANTLE_POWER, EXTENSION_HITS, EXTRACTOR_HITS, FACTORY_CAPACITY, FACTORY_HITS, LAB_HITS,
        LINK_CAPACITY, LINK_HITS, NUKER_COOLDOWN, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY,
        NUKER_HITS, OBSERVER_HITS, POWER_SPAWN_ENERGY_CAPACITY, POWER_SPAWN_HITS,
        POWER_SPAWN_POWER_CAPACITY, RAMPART_DECAY_TIME, RAMPART_HITS, RAMPART_HITS_MAX,
        REPAIR_COST, REPAIR_POWER, ROAD_DECAY_TIME, ROAD_HITS, SPAWN_ENERGY_CAPACITY, SPAWN_HITS,
        STORAGE_CAPACITY, STORAGE_HITS, TERMINAL_CAPACITY, TERMINAL_HITS, TOWER_CAPACITY,
        TOWER_HITS, WALL_HITS, WALL_HITS_MAX,
    },
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    TowerRules,
    processor::{combat::is_structure_fortified, harvest::create_dropped_resource},
    state::{RoomIdGen, RoomState},
};

/// Returns the structure the build completed, if any.
pub(crate) fn exec_build(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    tower: TowerRules,
    time: u32,
    creep_id: ObjId,
    site_id: ObjId,
) -> Option<ObjId> {
    let c_idx = room.creeps.iter().position(|c| c.id == creep_id)?;
    let energy = room.creeps[c_idx].store.amount(ResourceType::Energy);
    if room.creeps[c_idx].spawning || energy == 0 {
        return None;
    }
    let s_idx = room.sites.iter().position(|s| s.id == site_id)?;
    let site_pos = room.sites[s_idx].pos;
    let stype = room.sites[s_idx].structure_type;
    let creep_pos = room.creeps[c_idx].pos;
    let creep_owner = room.creeps[c_idx].owner;
    if !can_build_site(room, creep_pos, creep_owner, site_pos, stype, time) {
        return None;
    }

    let power = room.creeps[c_idx].active_parts(BodyPartType::Work) * BUILD_POWER;
    let remaining = room.sites[s_idx].progress_total.saturating_sub(room.sites[s_idx].progress);
    let base_effect = power.min(remaining).min(energy);
    let bonus =
        boosted_work_bonus(&room.creeps[c_idx], BoostAction::Build, BUILD_POWER, base_effect);
    let effect = ((f64::from(base_effect) + bonus).floor() as u32).min(remaining);

    room.creeps[c_idx].store.remove(ResourceType::Energy, base_effect);
    room.sites[s_idx].progress += effect;
    let incomplete = room.sites[s_idx].progress < room.sites[s_idx].progress_total;

    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::Build {
            target_id: site_id,
            amount: effect,
            structure_type: stype,
            pos: site_pos,
            incomplete,
        },
    });

    if incomplete {
        return None;
    }
    let site = room.sites.remove(s_idx);
    let mut built = create_built_structure(
        room,
        id_gen,
        site.pos,
        site.owner,
        creep_owner,
        site.structure_type,
        site.name,
        time,
    );
    if site.structure_type == StructureType::Tower {
        built.store.set_resource_capacity(ResourceType::Energy, tower.capacity);
    }
    // Official `creeps/build.js:289` inserts completed structures directly into `roomObjects`.
    let id = built.id;
    room.structures.push(built);
    Some(id)
}

fn can_build_site(
    room: &RoomState,
    creep_pos: Pos,
    builder: UserId,
    site_pos: Pos,
    stype: StructureType,
    time: u32,
) -> bool {
    if !stype.is_constructible()
        || !creep_pos.in_range_to(site_pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE)
    {
        return false;
    }
    if room.structures.iter().any(|s| s.pos == site_pos && s.structure_type() == stype) {
        return false;
    }
    if room.is_build_tile_blocked(site_pos, stype, builder, time) {
        return false;
    }
    if !matches!(stype, StructureType::Extractor | StructureType::Road)
        && room.terrain.get(site_pos) == TileTerrain::Wall
    {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn create_built_structure(
    room: &RoomState,
    id_gen: &mut RoomIdGen,
    pos: Pos,
    owner: UserId,
    builder: UserId,
    stype: StructureType,
    name: Option<SmolStr>,
    time: u32,
) -> Structure {
    let rcl = room.controller().map_or(0, |c| match c.data {
        StructureData::Controller { level, .. } if c.owner == Some(builder) => level,
        _ => 0,
    });
    let (struct_owner, hits, hits_max, store, data) =
        initial_structure_spec(room, pos, owner, stype, name, rcl, time);
    Structure {
        id: id_gen.alloc(),
        pos,
        owner: struct_owner,
        hits,
        hits_max,
        store,
        off: false,
        data,
    }
}

fn initial_structure_spec(
    room: &RoomState,
    pos: Pos,
    owner: UserId,
    stype: StructureType,
    name: Option<SmolStr>,
    rcl: u8,
    time: u32,
) -> (Option<UserId>, u32, u32, Store, StructureData) {
    match stype {
        StructureType::Road => {
            let mult = road_terrain_multiplier(room, pos);
            let h = ROAD_HITS * mult;
            (
                None,
                h,
                h,
                Store::default(),
                StructureData::Road { next_decay_time: time + ROAD_DECAY_TIME },
            )
        }
        StructureType::Rampart => {
            let max_h = RAMPART_HITS_MAX[usize::from(rcl.min(8))];
            (
                Some(owner),
                RAMPART_HITS,
                max_h,
                Store::default(),
                StructureData::Rampart {
                    is_public: false,
                    next_decay_time: time + RAMPART_DECAY_TIME,
                },
            )
        }
        StructureType::ConstructedWall => {
            (None, WALL_HITS, WALL_HITS_MAX, Store::default(), StructureData::wall())
        }
        StructureType::Container => (
            None,
            CONTAINER_HITS,
            CONTAINER_HITS,
            Store::with_general_capacity(CONTAINER_CAPACITY),
            StructureData::Container { next_decay_time: time + CONTAINER_DECAY_TIME },
        ),
        StructureType::Spawn => (
            Some(owner),
            SPAWN_HITS,
            SPAWN_HITS,
            Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY),
            StructureData::Spawn { name: name.unwrap_or_else(|| "Spawn".into()), spawning: None },
        ),
        StructureType::Extension => (
            Some(owner),
            EXTENSION_HITS,
            EXTENSION_HITS,
            Store::with_resource_capacity(ResourceType::Energy, 0),
            StructureData::Extension,
        ),
        _ => initial_advanced_structure_spec(owner, stype, time),
    }
}

fn initial_advanced_structure_spec(
    owner: UserId,
    stype: StructureType,
    time: u32,
) -> (Option<UserId>, u32, u32, Store, StructureData) {
    match stype {
        StructureType::Storage => (
            Some(owner),
            STORAGE_HITS,
            STORAGE_HITS,
            Store::with_general_capacity(STORAGE_CAPACITY),
            StructureData::Storage,
        ),
        StructureType::Tower => (
            Some(owner),
            TOWER_HITS,
            TOWER_HITS,
            Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY),
            StructureData::Tower,
        ),
        StructureType::Link => (
            Some(owner),
            LINK_HITS,
            LINK_HITS,
            Store::with_resource_capacity(ResourceType::Energy, LINK_CAPACITY),
            StructureData::Link { cooldown: 0 },
        ),
        StructureType::Observer => {
            (Some(owner), OBSERVER_HITS, OBSERVER_HITS, Store::default(), StructureData::Observer)
        }
        StructureType::Extractor => (
            Some(owner),
            EXTRACTOR_HITS,
            EXTRACTOR_HITS,
            Store::default(),
            StructureData::Extractor { cooldown: 0 },
        ),
        StructureType::Lab => (
            Some(owner),
            LAB_HITS,
            LAB_HITS,
            Store::for_empty_lab(),
            StructureData::Lab { cooldown_time: 0 },
        ),
        StructureType::Terminal => (
            Some(owner),
            TERMINAL_HITS,
            TERMINAL_HITS,
            Store::with_general_capacity(TERMINAL_CAPACITY),
            StructureData::Terminal { cooldown_time: 0 },
        ),
        StructureType::PowerSpawn => {
            let mut caps = SmallVec::new();
            caps.push((ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY));
            caps.push((ResourceType::Power, POWER_SPAWN_POWER_CAPACITY));
            (
                Some(owner),
                POWER_SPAWN_HITS,
                POWER_SPAWN_HITS,
                Store::with_capacities(overtick_types::StoreCapacity::PerResource(caps)),
                StructureData::PowerSpawn,
            )
        }
        StructureType::Nuker => {
            let mut caps = SmallVec::new();
            caps.push((ResourceType::Energy, NUKER_ENERGY_CAPACITY));
            caps.push((ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY));
            (
                Some(owner),
                NUKER_HITS,
                NUKER_HITS,
                Store::with_capacities(overtick_types::StoreCapacity::PerResource(caps)),
                StructureData::Nuker { cooldown_time: time + NUKER_COOLDOWN },
            )
        }
        _ => (
            Some(owner),
            FACTORY_HITS,
            FACTORY_HITS,
            Store::with_general_capacity(FACTORY_CAPACITY),
            StructureData::Factory { level: 0, cooldown_time: 0 },
        ),
    }
}

pub(crate) fn road_terrain_multiplier(room: &RoomState, pos: Pos) -> u32 {
    room.terrain.road_multiplier(pos)
}

pub(crate) fn exec_repair(room: &mut RoomState, creep_id: ObjId, target_id: ObjId) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    let energy = room.creeps[c_idx].store.amount(ResourceType::Energy);
    if room.creeps[c_idx].spawning || energy == 0 {
        return;
    }
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    let target = &room.structures[s_idx];
    if !target.structure_type().is_constructible()
        || target.hits >= target.hits_max
        || !room.creeps[c_idx]
            .pos
            .in_range_to(target.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE)
    {
        return;
    }

    let power = room.creeps[c_idx].active_parts(BodyPartType::Work) * REPAIR_POWER;
    let energy_hits = (f64::from(energy) / REPAIR_COST) as u32;
    let missing = target.hits_max - target.hits;
    let base_effect = power.min(energy_hits).min(missing);
    let bonus =
        boosted_work_bonus(&room.creeps[c_idx], BoostAction::Repair, REPAIR_POWER, base_effect);
    let effect = ((f64::from(base_effect) + bonus).floor() as u32).min(missing);
    if effect == 0 {
        return;
    }
    let cost = energy.min((f64::from(base_effect) * REPAIR_COST).ceil() as u32);

    room.structures[s_idx].hits += effect;
    room.creeps[c_idx].store.remove(ResourceType::Energy, cost);
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::Repair { target_id, amount: effect, energy_spent: cost },
    });
}

pub(crate) fn boosted_work_bonus(
    creep: &overtick_types::Creep,
    action: BoostAction,
    unit_power: u32,
    take_count: u32,
) -> f64 {
    let mut bonuses: Vec<f64> = creep
        .body
        .iter()
        .filter(|p| p.kind == BodyPartType::Work)
        .map(|p| {
            let mult = boost_multiplier(BodyPartType::Work, p.boost, action);
            if mult > 1.0 { (mult - 1.0) * f64::from(unit_power) } else { 0.0 }
        })
        .collect();
    bonuses.sort_by(|a, b| b.total_cmp(a));
    bonuses.into_iter().take(take_count as usize).sum()
}

pub(crate) fn exec_dismantle(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning
        || room.safe_mode_owner(time).is_some_and(|o| o != room.creeps[c_idx].owner)
    {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let Some(resolved_id) = resolve_dismantle_target(room, creep_pos, target_id) else {
        return;
    };
    let Some(s_idx) = room.structures.iter().position(|s| s.id == resolved_id) else {
        return;
    };

    let power = room.creeps[c_idx].part_effectiveness(
        BodyPartType::Work,
        BoostAction::Dismantle,
        DISMANTLE_POWER,
        false,
    );
    let amount = power.min(room.structures[s_idx].hits);
    if amount == 0 {
        return;
    }
    // Divergence: official re-grants energy every tick from an ownerless timed wall that never
    // loses hits; overtick grants none.
    let ownerless_timed_wall = room.structures[s_idx].owner.is_none()
        && matches!(
            room.structures[s_idx].data,
            StructureData::ConstructedWall { decay_time: Some(_), .. }
        );
    let energy_blocked = ownerless_timed_wall
        || room.effects.get(&resolved_id).is_some_and(|list| {
            list.iter().any(|e| {
                e.end_time >= time
                    && matches!(
                        e.id,
                        EffectId::PWR_SHIELD | EffectId::PWR_FORTIFY | EffectId::INVULNERABILITY
                    )
            })
        });
    let energy_gain =
        if energy_blocked { 0 } else { (f64::from(amount) * DISMANTLE_COST).floor() as u32 };
    if energy_gain > 0 {
        room.creeps[c_idx].store.add_unchecked(ResourceType::Energy, energy_gain);
    }
    // Official `dismantle.js:42-50` delegates overflow to `drop.js`, which runs whenever `amount > 0`
    // and only drops if `store.energy >= overflow`.
    let used = room.creeps[c_idx].store.used();
    let cap = room.creeps[c_idx].store.capacity_for(ResourceType::Energy).unwrap_or(0);
    if used > cap {
        let overflow = used - cap;
        if room.creeps[c_idx].store.amount(ResourceType::Energy) >= overflow {
            room.creeps[c_idx].store.remove(ResourceType::Energy, overflow);
            create_dropped_resource(room, id_gen, creep_pos, ResourceType::Energy, overflow);
        }
    }

    let stype = room.structures[s_idx].structure_type();
    if is_structure_fortified(room, resolved_id, stype, time) {
        return;
    }
    crate::processor::combat::apply_structure_damage_at(
        room,
        id_gen,
        s_idx,
        resolved_id,
        amount,
        time,
    );
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::Attack {
            target_id: resolved_id,
            damage: amount,
            attack_type: AttackType::Dismantle,
        },
    });
}

fn resolve_dismantle_target(room: &RoomState, creep_pos: Pos, target_id: ObjId) -> Option<ObjId> {
    let target = room.structure(target_id)?;
    if !target.structure_type().is_constructible() || !creep_pos.is_near_to(target.pos) {
        return None;
    }
    if let Some(rampart) = room.rampart_at(target.pos)
        && rampart.hits > 0
    {
        return Some(rampart.id);
    }
    Some(target_id)
}
