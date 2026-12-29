use overtick_types::{
    Effect, EffectId, ErrorCode, ObjId, Pos, PowerId, ROOM_SIZE, ResourceType, RoomState, Store,
    Structure, StructureData, StructureType, Terrain, TileTerrain, UserId,
    constants::controller_structures,
};

#[must_use]
pub fn active_effect(room: &RoomState, id: ObjId, effect: EffectId, time: u32) -> Option<&Effect> {
    room.effects.get(&id)?.iter().find(|e| e.id == effect && e.end_time > time)
}

/// Where official tests `endTime >= gameTime`, one tick longer than elsewhere.
#[must_use]
pub fn active_effect_inclusive(
    room: &RoomState,
    id: ObjId,
    effect: EffectId,
    time: u32,
) -> Option<&Effect> {
    room.effects.get(&id)?.iter().find(|e| e.id == effect && e.end_time >= time)
}

#[must_use]
pub fn is_invulnerable(room: &RoomState, id: ObjId, time: u32) -> bool {
    active_effect(room, id, EffectId::INVULNERABILITY, time).is_some()
}

#[must_use]
pub fn is_disrupted_terminal(room: &RoomState, s: &Structure, time: u32) -> bool {
    s.structure_type() == StructureType::Terminal
        && active_effect(room, s.id, EffectId::PWR_DISRUPT_TERMINAL, time).is_some()
}

#[must_use]
pub fn has_fortify_effect(room: &RoomState, id: ObjId, time: u32, inclusive: bool) -> bool {
    room.effects.get(&id).is_some_and(|list| {
        list.iter().any(|e| {
            let active = if inclusive { e.end_time >= time } else { e.end_time > time };
            active && matches!(e.id, EffectId::PWR_FORTIFY | EffectId::INVULNERABILITY)
        })
    })
}

#[must_use]
pub fn lab_mineral(store: &Store) -> Option<(ResourceType, u32)> {
    store.iter().find(|&(r, amt)| r != ResourceType::Energy && amt > 0)
}

#[must_use]
pub const fn terminal_cooldown_time(term: &Structure) -> u32 {
    match term.data {
        StructureData::Terminal { cooldown_time } => cooldown_time,
        _ => 0,
    }
}

#[must_use]
pub fn power_target_pos(room: &RoomState, id: ObjId) -> Option<Pos> {
    if let Some(s) = room.structure(id) {
        return Some(s.pos);
    }
    if let Some(src) = room.source(id) {
        return Some(src.pos);
    }
    room.minerals.iter().find(|m| m.id == id).map(|m| m.pos)
}

#[must_use]
pub fn has_stronger_power_effect(
    room: &RoomState,
    target_id: ObjId,
    power: PowerId,
    level: u8,
    time: u32,
) -> bool {
    let eid = power.effect_id();
    room.effects.get(&target_id).is_some_and(|list| {
        list.iter().any(|e| e.id == eid && e.level > level && e.end_time > time)
    })
}

#[must_use]
pub fn can_place_construction_site(
    room: &RoomState,
    user: UserId,
    pos: Pos,
    stype: StructureType,
) -> bool {
    check_construction_site_placement(room, user, pos, stype).is_ok()
}

pub fn check_construction_site_placement(
    room: &RoomState,
    user: UserId,
    pos: Pos,
    stype: StructureType,
) -> Result<(), ErrorCode> {
    if !stype.is_constructible() {
        return Err(ErrorCode::InvalidArgs);
    }
    check_controller_allows_site(room, user, stype)?;
    if pos.x() == 0
        || pos.x() >= ROOM_SIZE - 1
        || pos.y() == 0
        || pos.y() >= ROOM_SIZE - 1
        || !tile_accepts_site(room, pos, stype)
    {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn check_controller_allows_site(
    room: &RoomState,
    user: UserId,
    stype: StructureType,
) -> Result<(), ErrorCode> {
    let rcl = if let Some(ctrl) = room.controller() {
        let hostile_owner = matches!(
            ctrl.data,
            StructureData::Controller { level, .. } if level > 0
        ) && ctrl.owner != Some(user);
        let hostile_res = matches!(
            ctrl.data,
            StructureData::Controller { reservation: Some(ref r), .. } if r.user != user
        );
        if hostile_owner || hostile_res {
            return Err(ErrorCode::NotOwner);
        }
        match ctrl.data {
            StructureData::Controller { level, .. } if ctrl.owner == Some(user) => level,
            _ => 0,
        }
    } else {
        0
    };
    let cap = controller_structures(stype, rcl);
    if cap == 0 {
        return Err(ErrorCode::RclNotEnough);
    }
    let existing = room.structures.iter().filter(|s| s.structure_type() == stype).count()
        + room.sites.iter().filter(|s| s.structure_type == stype).count();
    if existing >= usize::from(cap) { Err(ErrorCode::RclNotEnough) } else { Ok(()) }
}

#[must_use]
pub fn tile_accepts_site(room: &RoomState, pos: Pos, stype: StructureType) -> bool {
    if pos.is_edge() {
        return false;
    }
    if !matches!(stype, StructureType::Road | StructureType::Container)
        && has_open_exit_border(&room.terrain, pos)
    {
        return false;
    }
    if room.sites.iter().any(|s| s.pos == pos)
        || room.structures.iter().any(|s| s.pos == pos && s.structure_type() == stype)
    {
        return false;
    }
    if stype == StructureType::Extractor {
        return room.minerals.iter().any(|m| m.pos == pos);
    }
    if stype != StructureType::Road && room.terrain.get(pos) == TileTerrain::Wall {
        return false;
    }
    if matches!(stype, StructureType::Rampart | StructureType::Road) {
        return true;
    }
    !has_conflicting_structure(room, pos)
}

fn has_conflicting_structure(room: &RoomState, pos: Pos) -> bool {
    room.structures.iter().any(|s| {
        s.pos == pos
            && s.structure_type().is_constructible()
            && !matches!(s.structure_type(), StructureType::Rampart | StructureType::Road)
    })
}

/// Official `checkConstructionSpot`: in a corner only the row above or below counts.
#[must_use]
pub fn has_open_exit_border(terrain: &Terrain, pos: Pos) -> bool {
    let (x, y) = (pos.x(), pos.y());
    let mut border: Option<[(u8, u8); 3]> = None;
    if x == 1 {
        border = Some([(0, y.saturating_sub(1)), (0, y), (0, (y + 1).min(49))]);
    }
    if x == 48 {
        border = Some([(49, y.saturating_sub(1)), (49, y), (49, (y + 1).min(49))]);
    }
    if y == 1 {
        border = Some([(x.saturating_sub(1), 0), (x, 0), ((x + 1).min(49), 0)]);
    }
    if y == 48 {
        border = Some([(x.saturating_sub(1), 49), (x, 49), ((x + 1).min(49), 49)]);
    }
    border.is_some_and(|tiles| {
        tiles
            .into_iter()
            .filter_map(|(bx, by)| Pos::new(bx, by))
            .any(|p| terrain.get(p) != TileTerrain::Wall)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_beside_a_corner_blocks_a_site_only_above_or_below_it() {
        let blocked = |x, y| {
            let mut terrain = Terrain::plain();
            for i in 0..ROOM_SIZE {
                for (wx, wy) in [(i, 0), (0, i)] {
                    if (wx, wy) != (x, y) {
                        terrain.set(Pos::new(wx, wy).unwrap(), TileTerrain::Wall);
                    }
                }
            }
            has_open_exit_border(&terrain, Pos::new(1, 1).unwrap())
        };
        assert_eq!([blocked(2, 0), blocked(0, 2)], [true, false]);
    }
}
