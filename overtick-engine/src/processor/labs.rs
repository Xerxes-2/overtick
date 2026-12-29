use overtick_rules::{lab_mineral, lab_reaction_amount};
use overtick_types::{
    BodyPartType, ObjId, Pos, ResourceType, StructureData, StructureType,
    boosts::{
        can_boost_part, reaction_product, reaction_time, reverse_reaction_reagents,
        total_reaction_time,
    },
    constants::{
        LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, LAB_MINERAL_CAPACITY, LAB_REACTION_AMOUNT,
        LAB_UNBOOST_ENERGY, LAB_UNBOOST_MINERAL,
    },
};

use crate::{
    LoggedActionKind, Room,
    processor::{combat::recalc_creep_body, harvest::create_dropped_resource},
    state::{RoomIdGen, RoomState},
};

pub(crate) fn exec_lab_run_reaction(
    room: &mut Room,
    time: u32,
    lab_id: ObjId,
    lab1_id: ObjId,
    lab2_id: ObjId,
) {
    let amount = lab_reaction_amount(room, lab_id, time);
    let Some((product, m1, m2)) =
        validate_reaction_exec(room, time, lab_id, lab1_id, lab2_id, amount)
    else {
        return;
    };
    let Some(r_time) = reaction_time(product) else {
        return;
    };
    if let Some(lab) = room.structure_mut(lab_id) {
        lab.store.set_resource_capacity(product, LAB_MINERAL_CAPACITY);
        lab.store.add(product, amount);
        if let StructureData::Lab { ref mut cooldown_time } = lab.data {
            *cooldown_time = time + r_time;
        }
    }
    consume_lab_mineral(room, lab1_id, m1, amount);
    consume_lab_mineral(room, lab2_id, m2, amount);
    if let Some((lab1, lab2)) = lab_pair(room, lab1_id, lab2_id) {
        room.log_action(lab_id, LoggedActionKind::RunReaction { lab1, lab2 });
    }
}

fn lab_pair(room: &RoomState, lab1_id: ObjId, lab2_id: ObjId) -> Option<(Pos, Pos)> {
    Some((room.structure(lab1_id)?.pos, room.structure(lab2_id)?.pos))
}

fn validate_reaction_exec(
    room: &RoomState,
    time: u32,
    lab_id: ObjId,
    lab1_id: ObjId,
    lab2_id: ObjId,
    amount: u32,
) -> Option<(ResourceType, ResourceType, ResourceType)> {
    let lab = room.structure(lab_id)?;
    let StructureData::Lab { cooldown_time } = lab.data else {
        return None;
    };
    if cooldown_time > time {
        return None;
    }
    let lab1 = room.structure(lab1_id)?;
    let lab2 = room.structure(lab2_id)?;
    if lab1.structure_type() != StructureType::Lab
        || lab2.structure_type() != StructureType::Lab
        || !lab.pos.in_range_to(lab1.pos, overtick_types::constants::LAB_REACTION_RANGE)
        || !lab.pos.in_range_to(lab2.pos, overtick_types::constants::LAB_REACTION_RANGE)
    {
        return None;
    }
    let (m1, a1) = lab_mineral(&lab1.store)?;
    let (m2, a2) = lab_mineral(&lab2.store)?;
    if a1 < amount || a2 < amount {
        return None;
    }
    let product = reaction_product(m1, m2)?;
    if let Some((cur_m, cur_a)) = lab_mineral(&lab.store)
        && (cur_m != product || cur_a + amount > LAB_MINERAL_CAPACITY)
    {
        return None;
    }
    Some((product, m1, m2))
}

pub(crate) fn exec_lab_reverse_reaction(
    room: &mut Room,
    time: u32,
    lab_id: ObjId,
    lab1_id: ObjId,
    lab2_id: ObjId,
) {
    let amount = lab_reaction_amount(room, lab_id, time);
    let Some((compound, r1, r2)) =
        validate_reverse_reaction_exec(room, time, lab_id, lab1_id, lab2_id, amount)
    else {
        return;
    };
    let Some(r_time) = reaction_time(compound) else {
        return;
    };
    consume_lab_mineral(room, lab_id, compound, amount);
    if let Some(lab) = room.structure_mut(lab_id)
        && let StructureData::Lab { ref mut cooldown_time } = lab.data
    {
        *cooldown_time = time + r_time;
    }
    add_lab_mineral(room, lab1_id, r1, amount);
    add_lab_mineral(room, lab2_id, r2, amount);
    if let Some((lab1, lab2)) = lab_pair(room, lab1_id, lab2_id) {
        room.log_action(lab_id, LoggedActionKind::ReverseReaction { lab1, lab2 });
    }
}

fn validate_reverse_reaction_exec(
    room: &RoomState,
    time: u32,
    lab_id: ObjId,
    lab1_id: ObjId,
    lab2_id: ObjId,
    amount: u32,
) -> Option<(ResourceType, ResourceType, ResourceType)> {
    if lab1_id == lab2_id {
        return None;
    }
    let lab = room.structure(lab_id)?;
    let StructureData::Lab { cooldown_time } = lab.data else {
        return None;
    };
    if cooldown_time > time {
        return None;
    }
    let (compound, amt) = lab_mineral(&lab.store)?;
    if amt < amount {
        return None;
    }
    let lab1 = room.structure(lab1_id)?;
    let lab2 = room.structure(lab2_id)?;
    if lab1.structure_type() != StructureType::Lab || lab2.structure_type() != StructureType::Lab {
        return None;
    }
    let m1 = check_reverse_target(lab1, amount)?;
    let m2 = check_reverse_target(lab2, amount)?;
    let (r1, r2) = reverse_reaction_reagents(compound, m1, m2)?;
    Some((compound, r1, r2))
}

fn check_reverse_target(
    lab: &overtick_types::Structure,
    amount: u32,
) -> Option<Option<ResourceType>> {
    match lab_mineral(&lab.store) {
        Some((_, a)) if a + amount > LAB_MINERAL_CAPACITY => None,
        Some((m, _)) => Some(Some(m)),
        None => Some(None),
    }
}

fn add_lab_mineral(room: &mut RoomState, lab_id: ObjId, mineral: ResourceType, amount: u32) {
    if let Some(lab) = room.structure_mut(lab_id) {
        lab.store.bind_lab_mineral(mineral);
        lab.store.add(mineral, amount);
    }
}

fn consume_lab_mineral(room: &mut RoomState, lab_id: ObjId, mineral: ResourceType, amount: u32) {
    if let Some(lab) = room.structure_mut(lab_id) {
        lab.store.remove(mineral, amount);
        if lab.store.amount(mineral) == 0 {
            lab.store.unbind_lab_mineral();
        }
    }
}

pub(crate) fn exec_lab_boost_creep(
    room: &mut Room,
    lab_id: ObjId,
    target_id: ObjId,
    body_parts_count: Option<i8>,
) {
    let Some((mineral, lab_pos, avail_mineral, avail_energy)) = lab_boost_resources(room, lab_id)
    else {
        return;
    };
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == target_id) else {
        return;
    };
    if room.creeps[c_idx].spawning || !lab_pos.is_near_to(room.creeps[c_idx].pos) {
        return;
    }

    let mut matching = select_boostable_parts(&room.creeps[c_idx], mineral);
    if matching.is_empty() {
        return;
    }
    match body_parts_count {
        Some(n) if n > 0 => matching.truncate(usize::from(n.unsigned_abs())),
        Some(n) if n < 0 => {
            matching.truncate(matching.len().saturating_sub(usize::from(n.unsigned_abs())));
        }
        _ => {}
    }

    let max_by_stock = (avail_mineral / LAB_BOOST_MINERAL).min(avail_energy / LAB_BOOST_ENERGY);
    let boosted = matching.len().min(max_by_stock as usize) as u32;
    for part_idx in matching.into_iter().take(boosted as usize) {
        room.creeps[c_idx].body[part_idx].boost = Some(mineral);
    }

    recalc_creep_body(&mut room.creeps[c_idx]);
    if let Some(lab) = room.structure_mut(lab_id) {
        lab.store.remove(mineral, boosted * LAB_BOOST_MINERAL);
        lab.store.remove(ResourceType::Energy, boosted * LAB_BOOST_ENERGY);
        if lab.store.amount(mineral) == 0 {
            lab.store.unbind_lab_mineral();
        }
    }
    room.log_action(target_id, LoggedActionKind::Healed { by: lab_pos });
}

fn select_boostable_parts(creep: &overtick_types::Creep, mineral: ResourceType) -> Vec<usize> {
    let mut matching: Vec<usize> = creep
        .body
        .iter()
        .enumerate()
        .filter(|(_, p)| p.boost.is_none() && can_boost_part(p.kind, mineral))
        .map(|(i, _)| i)
        .collect();
    if let Some(&first) = matching.first()
        && creep.body[first].kind != BodyPartType::Tough
    {
        matching.reverse();
    }
    matching
}

fn lab_boost_resources(
    room: &RoomState,
    lab_id: ObjId,
) -> Option<(ResourceType, overtick_types::Pos, u32, u32)> {
    let lab = room.structure(lab_id)?;
    let (mineral, m_amt) = lab_mineral(&lab.store)?;
    let energy = lab.store.amount(ResourceType::Energy);
    if m_amt < LAB_BOOST_MINERAL || energy < LAB_BOOST_ENERGY {
        return None;
    }
    Some((mineral, lab.pos, m_amt, energy))
}

pub(crate) fn exec_lab_unboost_creep(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    time: u32,
    lab_id: ObjId,
    target_id: ObjId,
) {
    let Some(lab) = room.structure(lab_id) else {
        return;
    };
    let StructureData::Lab { cooldown_time } = lab.data else {
        return;
    };
    let lab_owner = lab.owner;
    let lab_pos = lab.pos;
    if cooldown_time > time || !room.is_structure_active(lab) {
        return;
    }
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == target_id) else {
        return;
    };
    if Some(room.creeps[c_idx].owner) != lab_owner || !lab_pos.is_near_to(room.creeps[c_idx].pos) {
        return;
    }

    let counts = strip_creep_boosts(&mut room.creeps[c_idx]);
    if counts.is_empty() {
        return;
    }

    let creep_pos = room.creeps[c_idx].pos;
    recalc_creep_body(&mut room.creeps[c_idx]);

    let mut cooldown = 0u32;
    for (res, count) in counts {
        create_dropped_resource(
            room,
            id_gen,
            creep_pos,
            ResourceType::Energy,
            count * LAB_UNBOOST_ENERGY,
        );
        create_dropped_resource(room, id_gen, creep_pos, res, count * LAB_UNBOOST_MINERAL);
        cooldown += count * total_reaction_time(res) * LAB_UNBOOST_MINERAL / LAB_REACTION_AMOUNT;
    }

    if cooldown > 0
        && let Some(lab_mut) = room.structure_mut(lab_id)
        && let StructureData::Lab { ref mut cooldown_time } = lab_mut.data
    {
        *cooldown_time = time + cooldown;
    }
}

fn strip_creep_boosts(creep: &mut overtick_types::Creep) -> Vec<(ResourceType, u32)> {
    let mut counts: Vec<(ResourceType, u32)> = Vec::new();
    for part in &mut creep.body {
        if let Some(boost) = part.boost.take() {
            if let Some(entry) = counts.iter_mut().find(|(r, _)| *r == boost) {
                entry.1 += 1;
            } else {
                counts.push((boost, 1));
            }
        }
    }
    // Official `labs/unboost-creep.js:32` returns resources in `C.RESOURCES_ALL` order.
    counts.sort_by_key(|(res, _)| *res);
    counts
}
