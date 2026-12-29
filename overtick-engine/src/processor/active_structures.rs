use overtick_rules::{active_effect, active_effect_inclusive};
use overtick_types::{
    AttackType, EventKind, HealType, ObjId, PowerId, ResourceType, RoomEvent, RoomName,
    StructureData, StructureType, TowerAction, UserId,
    constants::{
        LINK_COOLDOWN, LINK_LOSS_RATIO, TOWER_ENERGY_COST, TOWER_POWER_ATTACK, TOWER_POWER_HEAL,
        TOWER_POWER_REPAIR, terminal_energy_cost, tower_effectiveness,
    },
};

use crate::{
    processor::combat::{CombatLedger, apply_ranged_structure_hit},
    state::{Outbox, RoomIdGen, RoomState, TerminalTransfer},
};

pub(crate) fn exec_tower_action(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    tower_id: ObjId,
    action: &TowerAction,
) {
    let Some(t_idx) = room.structures.iter().position(|s| s.id == tower_id) else {
        return;
    };
    if room.structures[t_idx].structure_type() != StructureType::Tower
        || room.structures[t_idx].store.amount(ResourceType::Energy) < TOWER_ENERGY_COST
    {
        return;
    }
    let tower_pos = room.structures[t_idx].pos;
    let tower_owner = room.structures[t_idx].owner;
    let spent = match *action {
        TowerAction::Heal(target_id) => {
            exec_tower_heal(room, ledger, time, tower_id, tower_pos, target_id)
        }
        TowerAction::Repair(target_id) => {
            exec_tower_repair(room, time, tower_id, tower_pos, target_id)
        }
        TowerAction::Attack(target_id) => exec_tower_attack(
            room,
            id_gen,
            ledger,
            time,
            tower_id,
            tower_owner,
            tower_pos,
            target_id,
        ),
    };
    if spent && let Some(tower) = room.structure_mut(tower_id) {
        tower.store.remove(ResourceType::Energy, TOWER_ENERGY_COST);
    }
}

/// Official `towers/{attack,heal,repair}.js` applies operate then disrupt sequentially
/// (`amount *= op; amount *= disrupt; Math.floor(amount)`), avoiding IEEE-754 reassociation drift.
pub(crate) fn apply_tower_power_effects(
    base: u32,
    room: &RoomState,
    tower_id: ObjId,
    time: u32,
) -> u32 {
    let mut amount = f64::from(base);
    for power in [PowerId::OperateTower, PowerId::DisruptTower] {
        if let Some(eff) = active_effect(room, tower_id, power.effect_id(), time) {
            amount *= power.info().effect_for(eff.level);
        }
    }
    amount.floor() as u32
}

fn exec_tower_heal(
    room: &mut RoomState,
    ledger: &mut CombatLedger,
    time: u32,
    tower_id: ObjId,
    tower_pos: overtick_types::Pos,
    target_id: ObjId,
) -> bool {
    let target_pos = if let Some(target) = room.creep(target_id) {
        if target.spawning {
            return false;
        }
        target.pos
    } else if let Some(pc) = room.power_creep(target_id) {
        pc.pos
    } else {
        return false;
    };
    let base = tower_effectiveness(TOWER_POWER_HEAL, tower_pos.range_to(target_pos));
    let amount = apply_tower_power_effects(base, room, tower_id, time);
    if amount == 0 {
        return false;
    }
    ledger.add_heal(target_id, amount);
    room.events.push(RoomEvent {
        object_id: tower_id,
        kind: EventKind::Heal { target_id, amount, heal_type: HealType::Ranged },
    });
    true
}

fn exec_tower_repair(
    room: &mut RoomState,
    time: u32,
    tower_id: ObjId,
    tower_pos: overtick_types::Pos,
    target_id: ObjId,
) -> bool {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return false;
    };
    let target = &room.structures[s_idx];
    if !target.structure_type().is_constructible() || target.hits >= target.hits_max {
        return false;
    }
    let base = tower_effectiveness(TOWER_POWER_REPAIR, tower_pos.range_to(target.pos));
    let amount = apply_tower_power_effects(base, room, tower_id, time);
    if amount == 0 {
        return false;
    }
    let target_mut = &mut room.structures[s_idx];
    target_mut.hits = (target_mut.hits + amount).min(target_mut.hits_max);
    room.events.push(RoomEvent {
        object_id: tower_id,
        kind: EventKind::Repair { target_id, amount, energy_spent: TOWER_ENERGY_COST },
    });
    true
}

#[allow(clippy::too_many_arguments)]
fn exec_tower_attack(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    ledger: &mut CombatLedger,
    time: u32,
    tower_id: ObjId,
    tower_owner: Option<UserId>,
    tower_pos: overtick_types::Pos,
    target_id: ObjId,
) -> bool {
    if target_id == tower_id {
        return false;
    }
    let Some((resolved_id, target_pos, is_creep)) = resolve_tower_target(room, target_id) else {
        return false;
    };
    let base = tower_effectiveness(TOWER_POWER_ATTACK, tower_pos.range_to(target_pos));
    let amount = apply_tower_power_effects(base, room, tower_id, time);
    if amount == 0 {
        return false;
    }
    apply_ranged_structure_hit(
        room,
        id_gen,
        ledger,
        time,
        tower_id,
        tower_owner,
        resolved_id,
        is_creep,
        amount,
        AttackType::Ranged,
    );
    true
}

fn resolve_tower_target(
    room: &RoomState,
    target_id: ObjId,
) -> Option<(ObjId, overtick_types::Pos, bool)> {
    let (pos, is_creep) = if let Some(c) = room.creep(target_id) {
        if c.spawning || c.hits == 0 {
            return None;
        }
        (c.pos, true)
    } else if let Some(pc) = room.power_creep(target_id) {
        if pc.hits == 0 {
            return None;
        }
        (pc.pos, true)
    } else {
        let s = room.structure(target_id)?;
        if s.hits == 0 {
            return None;
        }
        (s.pos, false)
    };
    if let Some(rampart) = room.rampart_at(pos)
        && rampart.hits > 0
    {
        return Some((rampart.id, rampart.pos, false));
    }
    Some((target_id, pos, is_creep))
}

pub(crate) fn exec_link_transfer(
    room: &mut RoomState,
    actor_id: ObjId,
    target_id: ObjId,
    requested: Option<u32>,
) {
    let Some(a_idx) = room.structures.iter().position(|s| s.id == actor_id) else {
        return;
    };
    let Some(t_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if a_idx == t_idx
        || room.structures[a_idx].structure_type() != StructureType::Link
        || room.structures[t_idx].structure_type() != StructureType::Link
        || !room.is_structure_active(&room.structures[a_idx])
    {
        return;
    }
    let StructureData::Link { cooldown } = room.structures[a_idx].data else {
        return;
    };
    if cooldown > 0 {
        return;
    }
    let held = room.structures[a_idx].store.amount(ResourceType::Energy);
    let free = room.structures[t_idx].store.free_for(ResourceType::Energy);
    // Official `links/transfer.js` moves a frozen amount of 0 too, still paying the cooldown.
    let amount = requested.unwrap_or_else(|| held.min(free));
    if amount > held || free == 0 {
        return;
    }
    let amount = amount.min(free);

    let loss = (f64::from(amount) * LINK_LOSS_RATIO).ceil() as u32;
    let dist = u16::from(room.structures[a_idx].pos.range_to(room.structures[t_idx].pos));
    room.structures[a_idx].store.remove(ResourceType::Energy, amount);
    room.structures[t_idx].store.add(ResourceType::Energy, amount.saturating_sub(loss));
    if let StructureData::Link { ref mut cooldown } = room.structures[a_idx].data {
        *cooldown = cooldown.saturating_add(LINK_COOLDOWN * dist);
    }

    room.events.push(RoomEvent {
        object_id: actor_id,
        kind: EventKind::Transfer { target_id, resource_type: ResourceType::Energy, amount },
    });
}

pub(crate) fn tick_links(room: &mut RoomState) {
    for structure in &mut room.structures {
        if let StructureData::Link { ref mut cooldown } = structure.data
            && *cooldown > 0
        {
            *cooldown -= 1;
        }
    }
}

pub(crate) fn exec_rampart_set_public(room: &mut RoomState, actor_id: ObjId, is_public: bool) {
    if let Some(s) = room.structure_mut(actor_id)
        && let StructureData::Rampart { is_public: ref mut flag, .. } = s.data
    {
        *flag = is_public;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_terminal_send(
    room: &RoomState,
    outbox: &mut Outbox,
    time: u32,
    actor_id: ObjId,
    resource: ResourceType,
    amount: u32,
    target_room: RoomName,
    description: Option<smol_str::SmolStr>,
) {
    let Some(term) = room.structure(actor_id) else {
        return;
    };
    if term.structure_type() != StructureType::Terminal
        || !room.is_structure_active(term)
        || amount == 0
        || term.store.amount(resource) < amount
    {
        return;
    }
    if matches!(term.data, StructureData::Terminal { cooldown_time } if cooldown_time > time) {
        return;
    }
    let mut energy_cost = terminal_energy_cost(amount, room.name.distance_to(target_room));
    if let Some(eff) =
        active_effect_inclusive(room, actor_id, PowerId::OperateTerminal.effect_id(), time)
    {
        let factor = PowerId::OperateTerminal.info().effect_for(eff.level);
        energy_cost = (f64::from(energy_cost) * factor).ceil() as u32;
    }
    let needed_energy =
        if resource == ResourceType::Energy { amount + energy_cost } else { energy_cost };
    if term.store.amount(ResourceType::Energy) < needed_energy {
        return;
    }
    outbox.terminal_sends.push(TerminalTransfer {
        sender_room: room.name,
        sender_id: actor_id,
        target_room,
        resource,
        amount,
        description,
    });
}

/// Official `processor.js` takes a validated `observeRoom` as is: no activity or range recheck.
pub(crate) fn exec_observe_room(
    room: &RoomState,
    outbox: &mut Outbox,
    actor_id: ObjId,
    target_room: RoomName,
) {
    let Some(obs) = room.structure(actor_id) else {
        return;
    };
    let Some(owner) = obs.owner.filter(|_| obs.structure_type() == StructureType::Observer) else {
        return;
    };
    outbox.observed_rooms.push((actor_id, owner, target_room));
}
