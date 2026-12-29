use overtick_rules::{is_disrupted_terminal, lab_mineral};
use overtick_types::{
    EventKind, ObjId, Pos, ResourceType, RoomEvent, StructureType, UserId,
    constants::LAB_MINERAL_CAPACITY,
};

use crate::state::RoomState;

pub(crate) fn exec_transfer(
    room: &mut RoomState,
    creep_id: ObjId,
    target_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let held = room.creeps[c_idx].store.amount(resource);
    if held == 0 {
        return;
    }
    let Some(req) = resolve_transfer_request(held, requested) else {
        return;
    };

    if target_id == creep_id {
        let free = room.creeps[c_idx].store.free_for(resource);
        let qty = req.min(free);
        if qty > 0 {
            room.events.push(RoomEvent {
                object_id: creep_id,
                kind: EventKind::Transfer { target_id, resource_type: resource, amount: qty },
            });
        }
        return;
    }

    let transferred = transfer_into_target(room, creep_pos, target_id, resource, held, Some(req));
    if transferred == 0 {
        return;
    }
    room.creeps[c_idx].store.remove(resource, transferred);
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::Transfer { target_id, resource_type: resource, amount: transferred },
    });
}

fn resolve_transfer_request(held: u32, requested: Option<u32>) -> Option<u32> {
    // Official `creeps/transfer.js:12` rejects `!(store[resourceType] >= intent.amount)`.
    match requested.filter(|&a| a > 0) {
        Some(req) if req > held => None,
        Some(req) => Some(req),
        None => Some(held),
    }
}

pub(crate) fn transfer_into_target(
    room: &mut RoomState,
    actor_pos: Pos,
    target_id: ObjId,
    resource: ResourceType,
    held: u32,
    requested: Option<u32>,
) -> u32 {
    let Some(req) = resolve_transfer_request(held, requested) else {
        return 0;
    };
    if let Some(t_idx) = room.creeps.iter().position(|c| c.id == target_id) {
        let target = &mut room.creeps[t_idx];
        if target.spawning || !actor_pos.is_near_to(target.pos) {
            return 0;
        }
        let qty = req.min(target.store.free_for(resource));
        return target.store.add(resource, qty);
    }
    if let Some(p_idx) = room.power_creeps.iter().position(|p| p.id == target_id) {
        let target = &mut room.power_creeps[p_idx];
        if !actor_pos.is_near_to(target.pos) {
            return 0;
        }
        let qty = req.min(target.store.free_for(resource));
        return target.store.add(resource, qty);
    }
    if let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) {
        return transfer_into_structure(room, actor_pos, s_idx, resource, req);
    }
    0
}

fn transfer_into_structure(
    room: &mut RoomState,
    actor_pos: Pos,
    s_idx: usize,
    resource: ResourceType,
    req: u32,
) -> u32 {
    let target = &mut room.structures[s_idx];
    if !actor_pos.is_near_to(target.pos) {
        return 0;
    }
    let is_lab_mineral =
        target.structure_type() == StructureType::Lab && resource != ResourceType::Energy;
    let free = if is_lab_mineral {
        if let Some((cur, _)) = lab_mineral(&target.store)
            && cur != resource
        {
            return 0;
        }
        if target.store.capacity_for(resource).is_some() {
            target.store.free_for(resource)
        } else {
            LAB_MINERAL_CAPACITY
        }
    } else {
        target.store.free_for(resource)
    };
    let qty = req.min(free);
    if qty == 0 {
        return 0;
    }
    if is_lab_mineral {
        target.store.bind_lab_mineral(resource);
    }
    target.store.add(resource, qty)
}

pub(crate) fn exec_withdraw(
    room: &mut RoomState,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
    resource: ResourceType,
    requested: Option<u32>,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let creep_owner = room.creeps[c_idx].owner;
    if room.safe_mode_owner(time).is_some_and(|o| o != creep_owner) {
        return;
    }
    let empty = room.creeps[c_idx].store.free_for(resource);
    if empty == 0 {
        return;
    }
    let max_take = requested.filter(|&r| r > 0).map_or(empty, |r| r.min(empty));
    let taken = take_from_target(room, time, creep_pos, creep_owner, target_id, resource, max_take);
    if taken == 0 {
        return;
    }
    room.creeps[c_idx].store.add(resource, taken);
    room.events.push(RoomEvent {
        object_id: target_id,
        kind: EventKind::Transfer { target_id: creep_id, resource_type: resource, amount: taken },
    });
}

pub(crate) fn take_from_target(
    room: &mut RoomState,
    time: u32,
    actor_pos: Pos,
    actor_owner: UserId,
    target_id: ObjId,
    resource: ResourceType,
    max_take: u32,
) -> u32 {
    if let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) {
        return take_from_structure(room, time, actor_pos, actor_owner, s_idx, resource, max_take);
    }
    if let Some(t_idx) = room.tombstones.iter().position(|t| t.id == target_id) {
        let pos = room.tombstones[t_idx].pos;
        let own = room.tombstones[t_idx].creep_owner == actor_owner;
        return if actor_pos.is_near_to(pos)
            && (own || !room.has_hostile_closed_rampart(pos, actor_owner))
        {
            room.tombstones[t_idx].store.remove(resource, max_take)
        } else {
            0
        };
    }
    if let Some(r_idx) = room.ruins.iter().position(|r| r.id == target_id) {
        let pos = room.ruins[r_idx].pos;
        let own = room.ruins[r_idx].structure_owner == Some(actor_owner);
        return if actor_pos.is_near_to(pos)
            && (own || !room.has_hostile_closed_rampart(pos, actor_owner))
        {
            room.ruins[r_idx].store.remove(resource, max_take)
        } else {
            0
        };
    }
    0
}

fn take_from_structure(
    room: &mut RoomState,
    time: u32,
    creep_pos: Pos,
    creep_owner: UserId,
    s_idx: usize,
    resource: ResourceType,
    max_take: u32,
) -> u32 {
    let s = &room.structures[s_idx];
    let s_pos = s.pos;
    let s_owner = s.owner;
    let s_type = s.structure_type();
    let disrupted = is_disrupted_terminal(room, s, time);
    let blocked = !creep_pos.is_near_to(s_pos)
        || matches!(s_type, StructureType::Nuker | StructureType::PowerBank)
        || disrupted
        || (s_owner != Some(creep_owner) && room.has_hostile_closed_rampart(s_pos, creep_owner));
    if blocked {
        return 0;
    }
    let taken = room.structures[s_idx].store.remove(resource, max_take);
    if s_type == StructureType::Lab
        && resource != ResourceType::Energy
        && room.structures[s_idx].store.amount(resource) == 0
    {
        room.structures[s_idx].store.unbind_lab_mineral();
    }
    taken
}

pub(crate) fn exec_pickup(room: &mut RoomState, creep_id: ObjId, target_id: ObjId) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    let Some(r_idx) = room.resources.iter().position(|r| r.id == target_id) else {
        return;
    };
    let creep_pos = room.creeps[c_idx].pos;
    if !creep_pos.is_near_to(room.resources[r_idx].pos) {
        return;
    }
    let res_type = room.resources[r_idx].resource_type;
    let free = room.creeps[c_idx].store.free_for(res_type);
    let taken = free.min(room.resources[r_idx].amount);
    if taken == 0 {
        return;
    }
    room.creeps[c_idx].store.add(res_type, taken);
    room.resources[r_idx].amount -= taken;
    if room.resources[r_idx].amount == 0 {
        room.resources.remove(r_idx);
    }
}
