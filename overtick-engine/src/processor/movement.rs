use overtick_types::{
    BodyPartType, BoostAction, Creep, Direction, ObjId, Pos, ResourceType, StructureData,
    StructureType, TileTerrain, UserId,
    constants::{ROAD_FATIGUE_MULTIPLIER, ROAD_WEAROUT, ROAD_WEAROUT_POWER_CREEP},
};
use rustc_hash::FxHashMap;

use crate::{
    processor::harvest::create_dropped_resource,
    state::{RoomIdGen, RoomState},
};

#[derive(Debug, Clone, Copy)]
struct MoverSnapshot {
    pos: Pos,
    owner: UserId,
    is_power_creep: bool,
    has_move_part: bool,
    rate4: f64,
}

#[derive(Debug, Default)]
pub(crate) struct MovementPlanner {
    candidates: FxHashMap<Pos, Vec<ObjId>>,
    affected_cnt: FxHashMap<Pos, u32>,
    old_fatigue: FxHashMap<ObjId, u32>,
    pull: FxHashMap<ObjId, ObjId>,
    pulled_by: FxHashMap<ObjId, ObjId>,
    pub resolved: FxHashMap<ObjId, Pos>,
    occupied_dest: FxHashMap<Pos, ObjId>,
    movers: FxHashMap<ObjId, MoverSnapshot>,
}

impl MovementPlanner {
    pub(crate) fn record_pull(&mut self, room: &RoomState, puller_id: ObjId, target_id: ObjId) {
        let (Some(puller), Some(target)) = (room.creep(puller_id), room.creep(target_id)) else {
            return;
        };
        if puller.spawning || target.spawning || !puller.pos.is_near_to(target.pos) {
            return;
        }
        if self.has_pull_cycle(puller_id, target_id) {
            return;
        }
        self.pull.insert(puller_id, target_id);
        self.pulled_by.insert(target_id, puller_id);
    }

    fn has_pull_cycle(&self, origin: ObjId, mut cur: ObjId) -> bool {
        loop {
            if cur == origin {
                return true;
            }
            let Some(&next) = self.pull.get(&cur) else {
                return false;
            };
            cur = next;
        }
    }

    pub(crate) fn record_move(&mut self, room: &RoomState, creep_id: ObjId, dir: Direction) {
        let Some(creep) = room.creep(creep_id) else {
            return;
        };
        if creep.spawning {
            return;
        }
        self.old_fatigue.insert(creep_id, creep.fatigue);
        self.movers.insert(creep_id, creep_snapshot(creep));
        let Some(dest) = creep.pos.step(dir) else {
            return;
        };
        self.enqueue_move(room, creep_id, creep.owner, dest);
    }

    pub(crate) fn record_move_to_creep(
        &mut self,
        room: &RoomState,
        creep_id: ObjId,
        target_id: ObjId,
    ) {
        let (Some(creep), Some(target)) = (room.creep(creep_id), room.creep(target_id)) else {
            return;
        };
        if creep.spawning || creep.pos.range_to(target.pos) != 1 {
            return;
        }
        self.old_fatigue.insert(creep_id, creep.fatigue);
        self.movers.insert(creep_id, creep_snapshot(creep));
        self.enqueue_move(room, creep_id, creep.owner, target.pos);
    }

    /// Official keeps the object of a mover that dies, with all it did until then.
    pub(crate) fn refresh_mover(&mut self, room: &RoomState, creep_id: ObjId) {
        if let (Some(mover), Some(creep)) = (self.movers.get_mut(&creep_id), room.creep(creep_id)) {
            *mover = creep_snapshot(creep);
        }
    }

    pub(crate) fn record_power_creep_move(
        &mut self,
        room: &RoomState,
        pc_id: ObjId,
        dir: Direction,
    ) {
        let Some(pc) = room.power_creep(pc_id) else {
            return;
        };
        self.movers.insert(
            pc_id,
            MoverSnapshot {
                pos: pc.pos,
                owner: pc.owner,
                is_power_creep: true,
                has_move_part: true,
                rate4: 0.0,
            },
        );
        let Some(dest) = pc.pos.step(dir) else {
            return;
        };
        self.enqueue_move(room, pc_id, pc.owner, dest);
    }

    fn enqueue_move(&mut self, room: &RoomState, creep_id: ObjId, owner: UserId, dest: Pos) {
        if has_static_blocker(room, dest, owner) {
            return;
        }
        self.candidates.entry(dest).or_default().push(creep_id);
        *self.affected_cnt.entry(dest).or_default() += 1;
    }

    pub(crate) fn resolve(&mut self, room: &RoomState, safe_mode_owner: Option<UserId>) {
        let mut tiles: Vec<Pos> = self.candidates.keys().copied().collect();
        tiles.sort_unstable();

        let mut winners: FxHashMap<Pos, ObjId> = FxHashMap::default();
        for dest in tiles {
            let Some(list) = self.candidates.get(&dest) else {
                continue;
            };
            let winner = if list.len() == 1 { list[0] } else { self.pick_winner(room, dest, list) };
            winners.insert(dest, winner);
            self.resolved.insert(winner, dest);
        }

        let mut check_tiles: Vec<Pos> = winners.keys().copied().collect();
        check_tiles.sort_unstable();
        for dest in check_tiles {
            let Some(&mover_id) = winners.get(&dest) else {
                continue;
            };
            self.verify_pull_link(room, mover_id, dest);
            let Some((_, owner, can_move)) = self.mover_can_move(room, mover_id) else {
                continue;
            };
            if !can_move || is_blocked_at(room, dest, owner, safe_mode_owner, &self.resolved) {
                cascade_remove(room, &self.movers, dest, &mut winners, &mut self.resolved);
            }
        }

        self.occupied_dest = winners;
    }

    fn mover_can_move(&self, room: &RoomState, mover_id: ObjId) -> Option<(Pos, UserId, bool)> {
        if let Some(creep) = room.creep(mover_id) {
            return Some((creep.pos, creep.owner, self.can_move(creep)));
        }
        if let Some(pc) = room.power_creep(mover_id) {
            return Some((pc.pos, pc.owner, true));
        }
        // It suicided or was recycled after `move`.
        self.movers.get(&mover_id).map(|snap| {
            let ok = snap.is_power_creep
                || self.pulled_by.contains_key(&mover_id)
                || (self.old_fatigue.get(&mover_id).copied().unwrap_or(0) == 0
                    && snap.has_move_part);
            (snap.pos, snap.owner, ok)
        })
    }

    fn verify_pull_link(&mut self, room: &RoomState, creep_id: ObjId, dest: Pos) {
        let Some(&puller_id) = self.pulled_by.get(&creep_id) else {
            return;
        };
        // Official `movement.js:176` only checks the pull link if the puller is still in `roomObjects`.
        let Some(puller) = room.creep(puller_id) else {
            return;
        };
        let valid = self.pull.get(&puller_id).copied() == Some(creep_id) && puller.pos == dest;
        if !valid {
            self.pull.remove(&puller_id);
            self.pulled_by.remove(&creep_id);
        }
    }

    fn can_move(&self, creep: &Creep) -> bool {
        if self.pulled_by.contains_key(&creep.id) {
            return true;
        }
        let old_f = self.old_fatigue.get(&creep.id).copied().unwrap_or(creep.fatigue);
        old_f == 0 && creep.active_parts(BodyPartType::Move) > 0
    }

    fn pick_winner(&self, room: &RoomState, dest: Pos, list: &[ObjId]) -> ObjId {
        let mut best_id = list[0];
        let mut best_key: Option<(u32, u8, u8, f64)> = None;
        for &cid in list {
            let Some((pos, r4)) = mover_pos_and_rate(room, &self.movers, cid) else {
                continue;
            };
            let is_swap = self.candidates.get(&pos).is_some_and(|back| {
                back.iter().any(|&other| mover_pos(room, &self.movers, other) == Some(dest))
            });
            let r1 = if is_swap { 100 } else { self.affected_cnt.get(&pos).copied().unwrap_or(0) };
            let r2 = u8::from(self.pulled_by.contains_key(&cid));
            let r3 = u8::from(self.pull.contains_key(&cid));
            let key = (r1, r2, r3, r4);
            if best_key.is_none_or(|best| key > best) {
                best_id = cid;
                best_key = Some(key);
            }
        }
        best_id
    }

    #[must_use]
    pub(crate) fn is_tile_busy(&self, pos: Pos) -> bool {
        self.occupied_dest.contains_key(&pos)
    }

    #[must_use]
    pub(crate) fn pre_move_pos(&self, id: ObjId, current: Pos) -> Pos {
        self.movers.get(&id).map_or(current, |m| m.pos)
    }

    #[must_use]
    pub(crate) fn pull_chain_root(&self, room: &RoomState, mut creep_id: ObjId) -> ObjId {
        // Official `_add-fatigue.js:24`: stop walking `_pulled` if the puller is no longer alive.
        while let Some(&puller) = self.pulled_by.get(&creep_id)
            && room.creep(puller).is_some()
        {
            creep_id = puller;
        }
        creep_id
    }
}

fn creep_snapshot(c: &Creep) -> MoverSnapshot {
    let moves = c.part_effectiveness(BodyPartType::Move, BoostAction::Fatigue, 1, false);
    MoverSnapshot {
        pos: c.pos,
        owner: c.owner,
        is_power_creep: false,
        has_move_part: c.active_parts(BodyPartType::Move) > 0,
        rate4: f64::from(moves) / f64::from(c.movement_weight().max(1)),
    }
}

fn mover_pos(room: &RoomState, movers: &FxHashMap<ObjId, MoverSnapshot>, id: ObjId) -> Option<Pos> {
    room.creep(id)
        .map(|c| c.pos)
        .or_else(|| room.power_creep(id).map(|p| p.pos))
        .or_else(|| movers.get(&id).map(|m| m.pos))
}

fn mover_pos_and_rate(
    room: &RoomState,
    movers: &FxHashMap<ObjId, MoverSnapshot>,
    id: ObjId,
) -> Option<(Pos, f64)> {
    if let Some(c) = room.creep(id) {
        let r4 =
            f64::from(c.part_effectiveness(BodyPartType::Move, BoostAction::Fatigue, 1, false))
                / f64::from(c.movement_weight().max(1));
        return Some((c.pos, r4));
    }
    if let Some(p) = room.power_creep(id) {
        return Some((p.pos, 0.0));
    }
    movers.get(&id).map(|m| (m.pos, m.rate4))
}

fn cascade_remove(
    room: &RoomState,
    movers: &FxHashMap<ObjId, MoverSnapshot>,
    tile: Pos,
    winners: &mut FxHashMap<Pos, ObjId>,
    resolved: &mut FxHashMap<ObjId, Pos>,
) {
    let Some(mover_id) = winners.remove(&tile) else {
        return;
    };
    resolved.remove(&mover_id);
    if let Some(pos) = mover_pos(room, movers, mover_id)
        && winners.contains_key(&pos)
    {
        cascade_remove(room, movers, pos, winners, resolved);
    }
}

fn has_static_blocker(room: &RoomState, pos: Pos, user: UserId) -> bool {
    room.structures.iter().any(|s| s.pos == pos && !s.is_walkable_for(user))
        || room.sources.iter().any(|s| s.pos == pos)
        || room.minerals.iter().any(|m| m.pos == pos)
        || room.deposits.iter().any(|d| d.pos == pos)
}

fn is_blocked_at(
    room: &RoomState,
    pos: Pos,
    mover_owner: UserId,
    safe_mode_owner: Option<UserId>,
    resolved: &FxHashMap<ObjId, Pos>,
) -> bool {
    if has_static_blocker(room, pos, mover_owner) {
        return true;
    }
    let has_blocking_site = room.sites.iter().any(|site| {
        site.pos == pos && site.owner == mover_owner && site.structure_type.is_obstacle()
    });
    if has_blocking_site {
        return true;
    }
    let has_blocking_creep = room.creeps.iter().any(|other| {
        if other.pos != pos || resolved.contains_key(&other.id) {
            return false;
        }
        !matches!(safe_mode_owner, Some(sm) if sm == mover_owner && other.owner != mover_owner)
    }) || room.power_creeps.iter().any(|other| {
        if other.pos != pos || resolved.contains_key(&other.id) {
            return false;
        }
        !matches!(safe_mode_owner, Some(sm) if sm == mover_owner && other.owner != mover_owner)
    });
    if has_blocking_creep {
        return true;
    }
    room.terrain.get(pos) == TileTerrain::Wall && !room.has_road_at(pos)
}

/// Official `_add-fatigue.js` signed fatigue ledger supporting pull-chain transfer.
#[derive(Debug, Default)]
pub(crate) struct FatigueLedger {
    pending: FxHashMap<ObjId, i32>,
}

impl FatigueLedger {
    pub(crate) fn init(&mut self, room: &RoomState) {
        for c in &room.creeps {
            self.pending.insert(c.id, c.fatigue as i32);
        }
    }

    pub(crate) fn set_zero(&mut self, id: ObjId) {
        self.pending.insert(id, 0);
    }

    pub(crate) fn add_fatigue(
        &mut self,
        room: &RoomState,
        planner: &MovementPlanner,
        id: ObjId,
        mut delta: i32,
    ) {
        let cur = self.pending.entry(id).or_default();
        if *cur > 0 && delta < 0 {
            let resting = (*cur).min(-delta);
            *cur -= resting;
            delta += resting;
            if delta == 0 {
                return;
            }
        }
        let target = planner.pull_chain_root(room, id);
        *self.pending.entry(target).or_default() += delta;
    }

    pub(crate) fn commit(self, room: &mut RoomState) {
        for creep in &mut room.creeps {
            if let Some(&val) = self.pending.get(&creep.id) {
                creep.fatigue = val.max(0) as u32;
            }
        }
    }
}

pub(crate) fn execute_creep_move(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    planner: &MovementPlanner,
    fatigue: &mut FatigueLedger,
    time: u32,
    creep_idx: usize,
) {
    let creep_id = room.creeps[creep_idx].id;
    let Some(&dest) = planner.resolved.get(&creep_id) else {
        return;
    };
    let old_pos = room.creeps[creep_idx].pos;
    let creep_owner = room.creeps[creep_idx].owner;
    let has_road = room.has_road_at(dest);
    let fatigue_rate = if has_road {
        ROAD_FATIGUE_MULTIPLIER
    } else if room.terrain.raw_bits(dest) & overtick_types::constants::TERRAIN_MASK_SWAMP != 0 {
        TileTerrain::Swamp.fatigue_multiplier()
    } else {
        TileTerrain::Plain.fatigue_multiplier()
    };

    if has_road {
        let wear = (room.creeps[creep_idx].body.len() as u32) * ROAD_WEAROUT;
        wear_road_at(room, id_gen, dest, wear);
    }

    trample_hostile_site(room, id_gen, dest, creep_owner, time);

    let add_fatigue = room.creeps[creep_idx].movement_weight() * fatigue_rate;
    room.creeps[creep_idx].pos = dest;
    if dest.is_edge() && !old_pos.is_edge() {
        fatigue.set_zero(creep_id);
        room.creeps[creep_idx].fatigue = 0;
    } else {
        fatigue.add_fatigue(room, planner, creep_id, add_fatigue as i32);
    }
}

pub(crate) fn execute_power_creep_move(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    planner: &MovementPlanner,
    time: u32,
    pc_idx: usize,
) {
    let pc_id = room.power_creeps[pc_idx].id;
    let Some(&dest) = planner.resolved.get(&pc_id) else {
        return;
    };
    let owner = room.power_creeps[pc_idx].owner;
    if room.has_road_at(dest) {
        wear_road_at(room, id_gen, dest, ROAD_WEAROUT_POWER_CREEP);
    }
    trample_hostile_site(room, id_gen, dest, owner, time);
    room.power_creeps[pc_idx].pos = dest;
}

fn wear_road_at(room: &mut RoomState, id_gen: &RoomIdGen, pos: Pos, wear: u32) {
    if let Some(road) = room
        .structures
        .iter_mut()
        .find(|s| s.pos == pos && s.structure_type() == StructureType::Road)
        // Official wear of a road inserted this tick never reaches the db: it has no `_id` yet.
        && !id_gen.allocated_this_tick(road.id)
        && let StructureData::Road { next_decay_time } = &mut road.data
    {
        *next_decay_time = next_decay_time.saturating_sub(wear);
    }
}

fn trample_hostile_site(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    dest: Pos,
    mover_owner: UserId,
    time: u32,
) {
    if room.safe_mode_owner(time).is_some_and(|sm| sm != mover_owner) {
        return;
    }
    // Official `bulk.remove(site._id)` is a no-op for a site inserted this tick: it has no `_id` yet.
    if let Some(s_idx) = room
        .sites
        .iter()
        .position(|s| s.pos == dest && s.owner != mover_owner && !id_gen.allocated_this_tick(s.id))
    {
        let site = room.sites.remove(s_idx);
        if site.progress > 1 {
            create_dropped_resource(room, id_gen, dest, ResourceType::Energy, site.progress / 2);
        }
    }
}
