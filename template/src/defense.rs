use overtick_sdk::{
    BodyPartType, ControllerAction, Intent, ResourceType::Energy, RoomView, Structure,
    StructureData, StructureType, TowerAction, WorldView,
};

use crate::jobs::needs_repair;

pub fn plan(world: &WorldView<'_>, room: RoomView<'_>) -> Vec<Intent> {
    let towers =
        room.my_structures(StructureType::Tower).filter(|s| room.state.is_structure_active(s));
    let shots = towers.filter_map(|tower| {
        Some(Intent::Tower { actor: tower.id, action: tower_action(room, tower)? })
    });
    shots.chain(safe_mode(room, world.time())).collect()
}

fn tower_action(room: RoomView<'_>, tower: &Structure) -> Option<TowerAction> {
    let energy = tower.store.amount(Energy);
    if energy < 10 {
        return None;
    }
    if let Some(hostile) = room.hostile_creeps().min_by_key(|c| c.pos().range_to(tower.pos)) {
        return Some(TowerAction::Attack(hostile.id()));
    }
    if let Some(hurt) = room.my_creeps().find(|creep| creep.hits < creep.hits_max) {
        return Some(TowerAction::Heal(hurt.id()));
    }
    // The rest is kept for an attack.
    let worn = room.state.structures.iter().find(|s| energy > 500 && needs_repair(s))?;
    Some(TowerAction::Repair(worn.id))
}

/// The last resort, once they shoot at a spawn.
fn safe_mode(room: RoomView<'_>, now: u32) -> Option<Intent> {
    let is_armed = |kind| matches!(kind, BodyPartType::Attack | BodyPartType::RangedAttack);
    let armed = room.hostile_creeps().filter(|c| c.body.iter().any(|part| is_armed(part.kind)));
    let armed: Vec<_> = armed.map(|creep| creep.pos()).collect();
    let is_attacked = room.my_spawns().any(|spawn| {
        spawn.hits < spawn.hits_max && armed.iter().any(|pos| pos.in_range_to(spawn.pos, 3))
    });
    let is_over = |end: Option<u32>| end.is_none_or(|end| end <= now);
    let is_ready = |data: &StructureData| match *data {
        StructureData::Controller {
            safe_mode, safe_mode_cooldown, safe_mode_available, ..
        } => safe_mode_available > 0 && is_over(safe_mode) && is_over(safe_mode_cooldown),
        _ => false,
    };
    let controller = room.controller().filter(|c| is_attacked && is_ready(&c.data))?;
    Some(Intent::Controller { actor: controller.id, action: ControllerAction::ActivateSafeMode })
}
