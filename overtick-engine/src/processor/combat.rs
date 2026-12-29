use overtick_types::{
    AttackType, BodyPartType, BoostAction, Creep, DestroyedObjectType, EventKind, HealType, ObjId,
    Pos, ResourceType, RoomEvent, Store, StructureType, Tombstone, UserId,
    boosts::tough_damage_ratio,
    constants::{
        ATTACK_POWER, BODYPART_HITS, CREEP_CORPSE_RATE, CREEP_PART_MAX_ENERGY, HEAL_POWER,
        LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, POWER_BANK_HIT_BACK, RANGED_ATTACK_POWER,
        RANGED_HEAL_POWER, creep_life_time, ranged_mass_attack_power, tombstone_decay_time,
    },
};
use rustc_hash::FxHashMap;

use crate::{
    processor::structures::{clear_newbie_walls, destroy_structure},
    state::{RoomIdGen, RoomState, creation_order},
};

#[derive(Debug, Default)]
pub(crate) struct CombatLedger {
    pub damage: FxHashMap<ObjId, f64>,
    pub heal: FxHashMap<ObjId, u32>,
    pub start_ttl: FxHashMap<ObjId, u32>,
}

impl CombatLedger {
    pub(crate) fn record_start_ttl(&mut self, room: &RoomState, time: u32) {
        for creep in &room.creeps {
            // Official `_ticksToLive` of a creep with no `ageTime` yet is `NaN`: its corpse
            // returns nothing, as with 0.
            if let Some(age) = creep.age_time {
                self.start_ttl.insert(creep.id, age.saturating_sub(time));
            }
        }
    }

    pub(crate) fn add_damage(&mut self, id: ObjId, amount: u32) {
        *self.damage.entry(id).or_default() += f64::from(amount);
    }

    pub(crate) fn add_damage_f64(&mut self, id: ObjId, amount: f64) {
        *self.damage.entry(id).or_default() += amount;
    }

    pub(crate) fn add_heal(&mut self, id: ObjId, amount: u32) {
        *self.heal.entry(id).or_default() += amount;
    }
}

use overtick_rules::has_fortify_effect;

pub(crate) fn is_structure_fortified(
    room: &RoomState,
    id: ObjId,
    stype: StructureType,
    time: u32,
) -> bool {
    matches!(stype, StructureType::ConstructedWall | StructureType::Rampart)
        && has_fortify_effect(room, id, time, false)
}

fn safe_mode_blocks(room: &RoomState, time: u32, actor_owner: UserId) -> bool {
    room.safe_mode_owner(time).is_some_and(|owner| owner != actor_owner)
}

pub(crate) fn exec_attack(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
    target_id: ObjId,
) {
    exec_targeted_attack(
        room,
        id_gen,
        ledger,
        time,
        attacker_id,
        target_id,
        BodyPartType::Attack,
        1,
        ATTACK_POWER,
        AttackType::Melee,
    );
}

pub(crate) fn exec_ranged_attack(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
    target_id: ObjId,
) {
    exec_targeted_attack(
        room,
        id_gen,
        ledger,
        time,
        attacker_id,
        target_id,
        BodyPartType::RangedAttack,
        3,
        RANGED_ATTACK_POWER,
        AttackType::Ranged,
    );
}

#[allow(clippy::too_many_arguments)]
fn exec_targeted_attack(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
    target_id: ObjId,
    part: BodyPartType,
    range: u8,
    power_per_part: u32,
    attack_type: AttackType,
) {
    let Some(attacker) = room.creep(attacker_id) else {
        return;
    };
    if attacker.spawning || attacker_id == target_id || safe_mode_blocks(room, time, attacker.owner)
    {
        return;
    }
    let attacker_pos = attacker.pos;
    let attacker_owner = attacker.owner;
    let boost_act = if attack_type == AttackType::Melee {
        BoostAction::Attack
    } else {
        BoostAction::RangedAttack
    };
    let power = attacker.part_effectiveness(part, boost_act, power_per_part, false);
    if let Some((resolved_id, target_pos, is_creep, target_attack_back)) =
        resolve_attack_target(room, attacker_pos, range, target_id)
    {
        let hit_back_power = if attack_type == AttackType::Melee { target_attack_back } else { 0 };
        apply_hit(
            room,
            id_gen,
            ledger,
            time,
            attacker_id,
            attacker_pos,
            attacker_owner,
            resolved_id,
            target_pos,
            is_creep,
            power,
            attack_type,
            hit_back_power,
        );
    }
}

pub(crate) fn exec_ranged_mass_attack(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
) {
    let Some(attacker) = room.creep(attacker_id) else {
        return;
    };
    if attacker.spawning || safe_mode_blocks(room, time, attacker.owner) {
        return;
    }
    let attacker_pos = attacker.pos;
    let attacker_owner = attacker.owner;
    let base_power = attacker.part_effectiveness(
        BodyPartType::RangedAttack,
        BoostAction::RangedMassAttack,
        RANGED_ATTACK_POWER,
        false,
    );
    if base_power == 0 {
        return;
    }

    let mut targets =
        collect_mass_attack_targets(room, time, attacker_pos, attacker_owner, base_power);
    // Official walks `roomObjects` in creation order, so a creep older than the rampart over it is
    // spared even when the same volley then breaks the rampart.
    targets.sort_by_key(|t| creation_order(t.0));
    for (tid, tpos, is_creep, is_rampart, dmg) in targets {
        if !is_rampart && room.rampart_at(tpos).is_some() {
            continue;
        }
        apply_hit(
            room,
            id_gen,
            ledger,
            time,
            attacker_id,
            attacker_pos,
            attacker_owner,
            tid,
            tpos,
            is_creep,
            dmg,
            AttackType::RangedMass,
            0,
        );
    }
}

fn collect_mass_attack_targets(
    room: &RoomState,
    time: u32,
    origin: Pos,
    owner: UserId,
    base_power: u32,
) -> Vec<(ObjId, Pos, bool, bool, u32)> {
    let mut targets = Vec::new();
    for s in &room.structures {
        if is_mass_attack_structure(room, time, origin, owner, s) {
            let dmg = mass_attack_damage(base_power, origin.range_to(s.pos));
            targets.push((s.id, s.pos, false, s.structure_type() == StructureType::Rampart, dmg));
        }
    }
    for c in &room.creeps {
        if is_mass_attack_creep(room, time, origin, owner, c) {
            let dmg = mass_attack_damage(base_power, origin.range_to(c.pos));
            targets.push((c.id, c.pos, true, false, dmg));
        }
    }
    for pc in &room.power_creeps {
        if pc.owner != owner
            && pc.hits > 0
            && origin.in_range_to(pc.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE)
            && !has_fortify_effect(room, pc.id, time, true)
        {
            let dmg = mass_attack_damage(base_power, origin.range_to(pc.pos));
            targets.push((pc.id, pc.pos, true, false, dmg));
        }
    }
    targets
}

fn mass_attack_damage(base_power: u32, dist: u8) -> u32 {
    let at_full = f64::from(ranged_mass_attack_power(1));
    (f64::from(base_power * ranged_mass_attack_power(dist)) / at_full).round() as u32
}

fn is_mass_attack_creep(
    room: &RoomState,
    time: u32,
    origin: Pos,
    owner: UserId,
    c: &Creep,
) -> bool {
    c.owner != owner
        && !c.spawning
        && c.hits > 0
        && origin.in_range_to(c.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE)
        && !has_fortify_effect(room, c.id, time, true)
}

fn is_mass_attack_structure(
    room: &RoomState,
    time: u32,
    origin: Pos,
    owner: UserId,
    s: &overtick_types::Structure,
) -> bool {
    let is_enemy =
        s.owner.is_some_and(|o| o != owner) || s.structure_type() == StructureType::PowerBank;
    is_enemy
        && s.hits > 0
        && origin.in_range_to(s.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE)
        && !has_fortify_effect(room, s.id, time, true)
}

pub(crate) fn exec_heal(
    room: &mut RoomState,
    ledger: &mut CombatLedger,
    time: u32,
    healer_id: ObjId,
    target_id: ObjId,
    ranged: bool,
) {
    let Some(healer) = room.creep(healer_id) else {
        return;
    };
    if healer.spawning || safe_mode_blocks(room, time, healer.owner) {
        return;
    }
    let max_range = if ranged { 3 } else { 1 };
    let target_pos = if let Some(target) = room.creep(target_id) {
        if target.spawning {
            return;
        }
        target.pos
    } else if let Some(pc) = room.power_creep(target_id) {
        pc.pos
    } else {
        return;
    };
    if !healer.pos.in_range_to(target_pos, max_range) {
        return;
    }
    let (unit, boost_act) = if ranged {
        (RANGED_HEAL_POWER, BoostAction::RangedHeal)
    } else {
        (HEAL_POWER, BoostAction::Heal)
    };
    let amount = healer.part_effectiveness(BodyPartType::Heal, boost_act, unit, false);
    ledger.add_heal(target_id, amount);
    room.events.push(RoomEvent {
        object_id: healer_id,
        kind: EventKind::Heal {
            target_id,
            amount,
            heal_type: if ranged { HealType::Ranged } else { HealType::Melee },
        },
    });
}

fn resolve_attack_target(
    room: &RoomState,
    attacker_pos: Pos,
    max_range: u8,
    target_id: ObjId,
) -> Option<(ObjId, Pos, bool, u32)> {
    let (pos, is_creep, attack_back) = if let Some(c) = room.creep(target_id) {
        if c.spawning || c.hits == 0 {
            return None;
        }
        (
            c.pos,
            true,
            c.part_effectiveness(BodyPartType::Attack, BoostAction::Attack, ATTACK_POWER, false),
        )
    } else if let Some(pc) = room.power_creep(target_id) {
        if pc.hits == 0 {
            return None;
        }
        (pc.pos, true, 0)
    } else {
        let s = room.structure(target_id)?;
        if s.hits == 0 {
            return None;
        }
        (s.pos, false, 0)
    };
    if !attacker_pos.in_range_to(pos, max_range) {
        return None;
    }
    if let Some(rampart) = room.rampart_at(pos)
        && rampart.hits > 0
    {
        return Some((rampart.id, rampart.pos, false, 0));
    }
    Some((target_id, pos, is_creep, attack_back))
}

pub(crate) fn apply_structure_damage_at(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    idx: usize,
    target_id: ObjId,
    damage: u32,
    time: u32,
) {
    let is_timed_wall = matches!(
        room.structures[idx].data,
        overtick_types::StructureData::ConstructedWall { decay_time: Some(_), .. }
    );
    // Official `_damage.js` never persists hits on timed walls; ownerless ones never lose any.
    if is_timed_wall {
        clear_newbie_walls(room);
        return;
    }
    room.structures[idx].hits = room.structures[idx].hits.saturating_sub(damage);
    if room.structures[idx].hits == 0 {
        destroy_structure(room, id_gen, target_id, time, true);
    }
}

fn damage_structure_target(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    target_id: ObjId,
    damage: u32,
    time: u32,
) -> Option<bool> {
    let idx = room.structures.iter().position(|s| s.id == target_id)?;
    let stype = room.structures[idx].structure_type();
    if room.structures[idx].hits == 0 || is_structure_fortified(room, target_id, stype, time) {
        return None;
    }
    let is_power_bank = stype == StructureType::PowerBank;
    apply_structure_damage_at(room, id_gen, idx, target_id, damage, time);
    Some(is_power_bank)
}

#[allow(clippy::too_many_arguments)]
fn apply_hit(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
    attacker_pos: Pos,
    attacker_owner: UserId,
    target_id: ObjId,
    _target_pos: Pos,
    target_is_creep: bool,
    damage: u32,
    attack_type: AttackType,
    target_attack_back: u32,
) {
    // Official `_damage` skips objects inserted this tick: they get an `_id` only at bulk write.
    if id_gen.allocated_this_tick(target_id) {
        return;
    }
    let is_power_bank = if target_is_creep {
        ledger.add_damage(target_id, damage);
        false
    } else if let Some(pb) = damage_structure_target(room, id_gen, target_id, damage, time) {
        pb
    } else {
        return;
    };

    let attacker_in_safe_mode =
        room.safe_mode_owner(time).is_some_and(|owner| owner == attacker_owner);
    let raw_hit_back = if is_power_bank {
        f64::from(damage) * POWER_BANK_HIT_BACK
    } else if target_is_creep
        && attack_type == AttackType::Melee
        && room.rampart_at(attacker_pos).is_none()
    {
        f64::from(target_attack_back)
    } else {
        0.0
    };
    let hit_back = if attacker_in_safe_mode { 0.0 } else { raw_hit_back };

    if hit_back > 0.0 {
        ledger.add_damage_f64(attacker_id, hit_back);
        room.events.push(RoomEvent {
            object_id: target_id,
            kind: EventKind::Attack {
                target_id: attacker_id,
                damage: hit_back as u32,
                attack_type: AttackType::HitBack,
            },
        });
    }

    room.events.push(RoomEvent {
        object_id: attacker_id,
        kind: EventKind::Attack { target_id, damage, attack_type },
    });
}

/// Applies accumulated damage (with boosted TOUGH reduction) and healing to a creep at end-of-tick.
pub(crate) fn settle_creep_vitals(
    creep: &mut Creep,
    damage: f64,
    heal: u32,
) -> (bool, Vec<(ResourceType, u32)>) {
    let old_hits = creep.hits;
    let effective_dmg = body_damage(creep, damage);
    let signed_hits = f64::from(creep.hits) - effective_dmg + f64::from(heal);
    if signed_hits <= 0.0 {
        creep.hits = 0;
        return (true, Vec::new());
    }
    let clamped = (signed_hits.floor() as u32).max(1).min(creep.hits_max);
    creep.hits = clamped;
    if clamped == old_hits {
        return (false, Vec::new());
    }
    recalc_creep_body(creep);
    let dropped = if clamped < old_hits { drop_overflow_resources(creep) } else { Vec::new() };
    (false, dropped)
}

/// Official `utils.calcBodyDamage`: boosted `TOUGH` parts absorb their share in body order.
pub(crate) fn body_damage(creep: &Creep, damage: f64) -> f64 {
    if damage <= 0.0 || !creep.body.iter().any(|p| p.boost.is_some()) {
        return damage;
    }
    let mut damage_reduce = 0.0_f64;
    let mut damage_effective = damage;
    for part in &creep.body {
        if damage_effective <= 0.0 {
            break;
        }
        let ratio = tough_damage_ratio(part.kind, part.boost);
        let part_effective = f64::from(part.hits) / ratio;
        let absorbed = part_effective.min(damage_effective);
        damage_reduce += absorbed * (1.0 - ratio);
        damage_effective -= absorbed;
    }
    (damage - damage_reduce.round()).max(0.0)
}

pub(crate) fn recalc_creep_body(creep: &mut Creep) {
    let mut rem = creep.hits;
    for part in creep.body.iter_mut().rev() {
        let h = rem.min(u32::from(BODYPART_HITS)) as u8;
        part.hits = h;
        rem = rem.saturating_sub(u32::from(BODYPART_HITS));
    }
    creep.store.set_general_capacity(creep.carry_capacity());
}

fn drop_overflow_resources(creep: &mut Creep) -> Vec<(ResourceType, u32)> {
    let cap = creep.store.capacity_for(ResourceType::Energy).unwrap_or(0);
    let mut excess = creep.store.used().saturating_sub(cap);
    if excess == 0 {
        return Vec::new();
    }
    let held: Vec<(ResourceType, u32)> = creep.store.iter().collect();
    let mut dropped = Vec::new();
    for (res, amt) in held {
        if excess == 0 {
            break;
        }
        let drop_amt = amt.min(excess);
        creep.store.remove(res, drop_amt);
        dropped.push((res, drop_amt));
        excess -= drop_amt;
    }
    dropped
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_ranged_structure_hit(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    attacker_id: ObjId,
    attacker_owner: Option<UserId>,
    target_id: ObjId,
    target_is_creep: bool,
    damage: u32,
    attack_type: AttackType,
) {
    // Official `_damage` skips objects inserted this tick, like a rampart a tower's shot passes to.
    if id_gen.allocated_this_tick(target_id) {
        return;
    }
    let mut is_power_bank = false;
    if target_is_creep {
        ledger.add_damage(target_id, damage);
    } else if let Some(idx) = room.structures.iter().position(|s| s.id == target_id) {
        let stype = room.structures[idx].structure_type();
        if room.structures[idx].hits == 0 || is_structure_fortified(room, target_id, stype, time) {
            return;
        }
        is_power_bank = stype == StructureType::PowerBank;
        apply_structure_damage_at(room, id_gen, idx, target_id, damage, time);
    }
    if is_power_bank
        && !attacker_owner
            .is_some_and(|owner| room.safe_mode_owner(time).is_some_and(|sm| sm == owner))
    {
        let hit_back = (f64::from(damage) * POWER_BANK_HIT_BACK) as u32;
        if hit_back > 0 {
            room.events.push(RoomEvent {
                object_id: target_id,
                kind: EventKind::Attack {
                    target_id: attacker_id,
                    damage: hit_back,
                    attack_type: AttackType::HitBack,
                },
            });
        }
    }
    room.events.push(RoomEvent {
        object_id: attacker_id,
        kind: EventKind::Attack { target_id, damage, attack_type },
    });
}

pub(crate) fn kill_creep(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    creep: Creep,
    start_ttl: u32,
    time: u32,
) {
    kill_creep_with_rate(room, id_gen, creep, start_ttl, time, CREEP_CORPSE_RATE);
}

pub(crate) fn kill_creep_with_rate(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    creep: Creep,
    start_ttl: u32,
    time: u32,
    drop_rate: f64,
) {
    let body_types: Vec<BodyPartType> = creep.body.iter().map(|p| p.kind).collect();
    let tomb_store =
        if drop_rate > 0.0 && creep.stronghold_id.is_none() && creep.user_summoned.is_none() {
            let life_rate =
                drop_rate * f64::from(start_ttl) / f64::from(creep_life_time(&body_types));
            let to_store = collect_corpse_resources(&creep, life_rate);
            distribute_corpse_store(room, creep.pos, to_store)
        } else {
            Store::default()
        };

    let decay = tombstone_decay_time(creep.body.len());
    let ttl_now = creep.age_time.map(|a| a.wrapping_sub(time).cast_signed());
    let creep_saying = creep.say.as_ref().and_then(|s| s.is_public.then(|| s.message.clone()));
    room.tombstones.push(Tombstone {
        id: id_gen.alloc(),
        pos: creep.pos,
        creep_id: creep.id,
        creep_name: creep.name,
        creep_owner: creep.owner,
        creep_body: body_types,
        creep_ticks_to_live: ttl_now,
        creep_saying,
        power_creep: None,
        death_time: time,
        decay_time: time + decay,
        store: tomb_store,
    });

    room.events.push(RoomEvent {
        object_id: creep.id,
        kind: EventKind::ObjectDestroyed { object_type: DestroyedObjectType::Creep },
    });
}

fn collect_corpse_resources(creep: &Creep, life_rate: f64) -> Vec<(ResourceType, u32)> {
    let mut corpse_energy = 0.0_f64;
    let mut corpse_minerals: Vec<(ResourceType, f64)> = Vec::new();
    for part in &creep.body {
        if let Some(boost) = part.boost {
            add_mineral_float(
                &mut corpse_minerals,
                boost,
                f64::from(LAB_BOOST_MINERAL) * life_rate,
            );
            corpse_energy += f64::from(LAB_BOOST_ENERGY) * life_rate;
        }
        corpse_energy += (f64::from(part.kind.cost()) * life_rate).min(CREEP_PART_MAX_ENERGY);
    }
    let mut out = Vec::new();
    let energy_qty = corpse_energy.floor() as u32;
    if energy_qty > 0 {
        out.push((ResourceType::Energy, energy_qty));
    }
    for (res, amt) in corpse_minerals {
        let qty = amt.floor() as u32;
        if qty > 0 {
            out.push((res, qty));
        }
    }
    for (res, amt) in creep.store.iter() {
        if amt > 0 {
            out.push((res, amt));
        }
    }
    out
}

fn add_mineral_float(list: &mut Vec<(ResourceType, f64)>, res: ResourceType, delta: f64) {
    if let Some(entry) = list.iter_mut().find(|(r, _)| *r == res) {
        entry.1 += delta;
    } else {
        list.push((res, delta));
    }
}

fn distribute_corpse_store(
    room: &mut RoomState,
    pos: Pos,
    items: Vec<(ResourceType, u32)>,
) -> Store {
    let mut tomb_store = Store::default();
    for (res, mut amt) in items {
        if let Some(container) = crate::processor::harvest::container_at(room, pos) {
            amt -= container.store.add(res, amt);
        }
        if amt > 0 {
            tomb_store.add_unchecked(res, amt);
        }
    }
    tomb_store
}
