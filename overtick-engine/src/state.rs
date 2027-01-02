use std::collections::{BTreeMap, BTreeSet};

use overtick_types::{
    Creep, ErrorCode, Flag, GlobalIntent, Intent, MarketOrder, MarketTransaction, ObjId, Pos,
    PowerCreep, PowerCreepAccount, ResourceType, RoomName, RoomStatusInfo, RoomStatusKind,
    TerminalNetwork, UserId,
};
pub use overtick_types::{RoomState, UserState};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::{
    Room, WorldRules,
    meter::{NoopMod, RuleMod},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreepExit {
    pub creep: Creep,
    pub dest_room: RoomName,
    pub dest_pos: Pos,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerCreepExit {
    pub power_creep: PowerCreep,
    pub dest_room: RoomName,
    pub dest_pos: Pos,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTransfer {
    pub sender_room: RoomName,
    pub sender_id: ObjId,
    pub target_room: RoomName,
    pub resource: ResourceType,
    pub amount: u32,
    pub description: Option<SmolStr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NukeLaunch {
    pub target_room: RoomName,
    pub target_pos: Pos,
    pub launch_room: RoomName,
    pub land_time: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outbox {
    pub exits: Vec<CreepExit>,
    pub power_creep_exits: Vec<PowerCreepExit>,
    pub terminal_sends: Vec<TerminalTransfer>,
    pub nuke_launches: Vec<NukeLaunch>,
    /// `(observer, owner, room)`; vision needs the observer to outlive the tick.
    pub observed_rooms: Vec<(ObjId, UserId, RoomName)>,
    pub gcl_gains: Vec<(UserId, u64)>,
    pub power_gains: Vec<(UserId, u64)>,
    pub nuked_power_creeps: Vec<ObjId>,
    pub needs_follow_up_tick: bool,
}

/// Per-room deterministic ID allocator derived from `(room, time, seq)` so
/// parallel room processing never shares mutable state and stays bit-exact.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RoomIdGen {
    prefix: u128,
    seq: u32,
}

impl RoomIdGen {
    pub(crate) fn new(room: RoomName, time: u32) -> Self {
        let wx = u128::from(room.wx.cast_unsigned());
        let wy = u128::from(room.wy.cast_unsigned());
        let prefix = (wx << 80) | (wy << 64) | (u128::from(time) << 32);
        Self { prefix, seq: 1 }
    }

    /// Ids outside any room's tick: [`World::alloc_global_id`] in bulk.
    pub(crate) const fn global(seq: u32, time: u32) -> Self {
        let seq = if seq == 0 { 1 } else { seq };
        Self { prefix: ((GLOBAL_ID_TAG as u128) << 80) | ((time as u128) << 32), seq }
    }

    pub(crate) const fn next_seq(self) -> u32 {
        self.seq
    }

    pub(crate) fn alloc(&mut self) -> ObjId {
        let id = ObjId::from_u128(self.prefix | u128::from(self.seq));
        self.seq = self.seq.wrapping_add(1);
        id
    }

    pub(crate) fn allocated_this_tick(&self, id: ObjId) -> bool {
        id.raw() & !u128::from(u32::MAX) == ObjId::from_u128(self.prefix).raw()
    }
}

pub(crate) type CreationKey = (u32, u32, u128);

/// Sorts objects as official `_id`s do, by creation: ids from [`RoomIdGen`] and
/// [`World::alloc_global_id`] by their tick and sequence; imported ids, whose high bits are a
/// timestamp or an [`imported_id`] rank that no room coordinate reaches, come first in their own
/// order.
pub(crate) fn creation_order(id: ObjId) -> CreationKey {
    let raw = id.raw();
    let high = (raw >> 64) as u32;
    let room_x = (high >> 16) as u16 as i16;
    let room_y = high as u16 as i16;
    let from_room = room_x.unsigned_abs() < 1024 && room_y.unsigned_abs() < 1024;
    if from_room || high == GLOBAL_ID_TAG << 16 {
        ((raw >> 32) as u32, raw as u32, raw)
    } else {
        (0, 0, raw)
    }
}

const GLOBAL_ID_TAG: u32 = 0x4D4B;

/// An id for a loaded object whose stored id holds no creation order (private-server storage ids
/// are random): `rank`, its place in the save, sorts it; `low` keeps the stored id readable.
pub(crate) fn imported_id(rank: u32, low: u64) -> ObjId {
    let high = ((GLOBAL_ID_TAG + 1) << 16).wrapping_add(rank);
    ObjId::from_u128((u128::from(high) << 64) | u128::from(low))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    pub codes: BTreeMap<RoomName, Vec<ErrorCode>>,
    pub global_codes: Vec<ErrorCode>,
}

/// Official driver `data.js` grants vision through every object carrying `user` except flags and
/// construction sites, so tombstones and ruins count.
fn users_with_vision(room: &RoomState) -> impl Iterator<Item = UserId> {
    (room.creeps.iter().map(|c| c.owner))
        .chain(room.power_creeps.iter().map(|p| p.owner))
        .chain(room.structures.iter().filter_map(|s| s.owner))
        .chain(room.tombstones.iter().map(|t| t.creep_owner))
        .chain(room.ruins.iter().filter_map(|r| r.structure_owner))
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct World {
    pub time: u32,
    pub rooms: BTreeMap<RoomName, Room>,
    /// The rooms the next tick processes. Whatever changes another room adds it here: what a tick
    /// changed is what was in here before or after it.
    pub active_rooms: BTreeSet<RoomName>,
    /// Sleeping rooms scheduled to wake on a future tick (`room -> wake_time`).
    #[serde(default)]
    pub scheduled_wakes: BTreeMap<RoomName, u32>,
    pub users: BTreeMap<UserId, UserState>,
    /// Rooms granted observer vision for the current tick (reset each tick).
    pub observed_rooms: BTreeMap<UserId, BTreeSet<RoomName>>,
    #[serde(default)]
    pub orders: BTreeMap<ObjId, MarketOrder>,
    #[serde(default)]
    pub transactions: Vec<MarketTransaction>,
    #[serde(default)]
    pub market_history: Vec<overtick_types::MarketHistoryEntry>,
    #[serde(default)]
    pub power_creeps: BTreeMap<ObjId, PowerCreepAccount>,
    #[serde(default)]
    pub flags: BTreeMap<(UserId, SmolStr), Flag>,
    /// Cached 4-connected active `TerminalNode` grid.
    #[serde(default)]
    pub terminal_network: TerminalNetwork,
    /// Non-normal room statuses (`closed`, `novice`, `respawn`).
    #[serde(default)]
    pub room_status: BTreeMap<RoomName, RoomStatusInfo>,
    /// Season 12 commodity trader scores per user (`Season12Mod`).
    #[serde(default)]
    pub season12_scores: BTreeMap<UserId, u64>,
    /// Official `rooms.invaderGoal`: harvested energy that triggers the next raid.
    #[serde(default)]
    pub invader_goal: BTreeMap<RoomName, u32>,
    #[serde(default)]
    pub rules: WorldRules,
    /// [`overtick_types::ModOutput::state`] of the last turn.
    #[serde(default)]
    pub mod_state: Vec<u8>,
    #[serde(default)]
    next_global_seq: u32,
}

impl World {
    #[must_use]
    pub fn new(time: u32) -> Self {
        Self {
            time,
            rooms: BTreeMap::new(),
            active_rooms: BTreeSet::new(),
            scheduled_wakes: BTreeMap::new(),
            users: BTreeMap::new(),
            observed_rooms: BTreeMap::new(),
            orders: BTreeMap::new(),
            transactions: Vec::new(),
            market_history: Vec::new(),
            power_creeps: BTreeMap::new(),
            flags: BTreeMap::new(),
            terminal_network: TerminalNetwork::default(),
            room_status: BTreeMap::new(),
            season12_scores: BTreeMap::new(),
            invader_goal: BTreeMap::new(),
            rules: WorldRules::default(),
            mod_state: Vec::new(),
            next_global_seq: 1,
        }
    }

    /// Status in effect at `self.time` (expired novice/respawn areas are `Normal`).
    #[must_use]
    pub fn room_status_of(&self, room: RoomName) -> RoomStatusInfo {
        self.room_status.get(&room).copied().unwrap_or_default().at(self.time)
    }

    pub fn set_room_status(
        &mut self,
        room: RoomName,
        status: RoomStatusKind,
        end_time: Option<u32>,
    ) {
        if status == RoomStatusKind::Normal {
            self.room_status.remove(&room);
        } else {
            self.room_status.insert(room, RoomStatusInfo { status, end_time });
        }
    }

    #[must_use]
    pub fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool {
        self.terminal_network.is_connected(from, to)
    }

    #[must_use]
    pub fn users_with_active_safe_mode(&self) -> BTreeSet<UserId> {
        self.rooms.values().filter_map(|r| r.safe_mode_owner(self.time)).collect()
    }

    #[must_use]
    pub fn users_at_gcl_cap(&self) -> BTreeSet<UserId> {
        self.user_remaining_gcl_slots()
            .into_iter()
            .filter_map(|(uid, slots)| (slots == 0).then_some(uid))
            .collect()
    }

    /// Remaining GCL controller-claim slots per registered/claiming user (`0` = at cap).
    #[must_use]
    pub fn user_remaining_gcl_slots(&self) -> BTreeMap<UserId, u32> {
        let mut counts: BTreeMap<UserId, u32> = BTreeMap::new();
        for room in self.rooms.values() {
            if let Some(owner) = room.controller().and_then(|c| c.owner) {
                *counts.entry(owner).or_default() += 1;
            }
        }
        let mut slots = BTreeMap::new();
        for &uid in self.users.keys().chain(counts.keys()) {
            let claimed = counts.get(&uid).copied().unwrap_or(0);
            let gcl = self.users.get(&uid).map_or(0, |u| u.gcl);
            let max_rooms = overtick_types::constants::gcl_level(gcl);
            slots.insert(uid, max_rooms.saturating_sub(claimed));
        }
        slots
    }

    #[must_use]
    pub fn next_global_seq(&self) -> u32 {
        self.next_global_seq
    }

    pub fn set_next_global_seq(&mut self, seq: u32) {
        self.next_global_seq = seq.max(1);
    }

    #[must_use]
    pub fn user_construction_site_counts(&self) -> BTreeMap<UserId, usize> {
        let mut counts: BTreeMap<UserId, usize> = BTreeMap::new();
        for room in self.rooms.values() {
            for site in &room.sites {
                *counts.entry(site.owner).or_default() += 1;
            }
        }
        counts
    }

    pub fn alloc_global_id(&mut self, time: u32) -> ObjId {
        let mut ids = RoomIdGen::global(self.next_global_seq, time);
        let id = ids.alloc();
        self.next_global_seq = ids.next_seq();
        id
    }

    #[must_use]
    pub fn user_claimed_room_counts(&self) -> BTreeMap<UserId, u32> {
        let mut counts: BTreeMap<UserId, u32> = BTreeMap::new();
        for room in self.rooms.values() {
            if let Some(owner) = room.controller().and_then(|c| c.owner) {
                *counts.entry(owner).or_default() += 1;
            }
        }
        counts
    }

    #[must_use]
    pub fn existing_creep_names(&self) -> BTreeMap<UserId, BTreeSet<SmolStr>> {
        let mut names: BTreeMap<UserId, BTreeSet<SmolStr>> = BTreeMap::new();
        for room in self.rooms.values() {
            for creep in &room.creeps {
                names.entry(creep.owner).or_default().insert(creep.name.clone());
            }
        }
        names
    }

    #[must_use]
    pub fn existing_spawn_names(&self) -> BTreeMap<UserId, BTreeSet<SmolStr>> {
        let mut names: BTreeMap<UserId, BTreeSet<SmolStr>> = BTreeMap::new();
        for room in self.rooms.values() {
            for (owner, name) in overtick_rules::spawn_names(room) {
                names.entry(owner).or_default().insert(name.clone());
            }
        }
        names
    }

    pub fn register_user(&mut self, id: UserId, username: impl Into<SmolStr>) {
        let gcl = self.rules.start.gcl_points();
        self.users.entry(id).or_insert_with(|| UserState {
            id,
            username: username.into(),
            gcl,
            power: 0,
            credits_milli: 0,
            resources: BTreeMap::new(),
            cpu_bucket_milli: 10_000_000,
        });
    }

    pub fn insert_room(&mut self, room: impl Into<Room>) {
        let room = room.into();
        let name = room.name;
        self.rooms.insert(name, room);
        self.active_rooms.insert(name);
        self.scheduled_wakes.remove(&name);
        crate::processor::terminal_nodes::rebuild_terminal_network(self);
    }

    #[must_use]
    pub fn has_vision(&self, user: UserId, room_name: RoomName) -> bool {
        if self.observed_rooms.get(&user).is_some_and(|set| set.contains(&room_name)) {
            return true;
        }
        self.rooms.get(&room_name).is_some_and(|room| users_with_vision(room).any(|u| u == user))
    }

    /// Every user's rooms with vision, in one walk of the world.
    #[must_use]
    pub fn rooms_in_sight(&self) -> BTreeMap<UserId, BTreeSet<RoomName>> {
        let mut in_sight = self.observed_rooms.clone();
        for (&name, room) in &self.rooms {
            let mut last = None;
            for user in users_with_vision(room) {
                if last.replace(user) != Some(user) {
                    in_sight.entry(user).or_default().insert(name);
                }
            }
        }
        in_sight
    }

    pub fn step(&mut self, intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>) -> TickReport {
        self.step_with_global_and_mod(intents, &[], &NoopMod)
    }

    pub fn step_with_mod(
        &mut self,
        intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
        rule_mod: &dyn RuleMod,
    ) -> TickReport {
        self.step_with_global_and_mod(intents, &[], rule_mod)
    }

    pub fn step_with_global(
        &mut self,
        intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
        global_intents: &[(UserId, GlobalIntent)],
    ) -> TickReport {
        self.step_with_global_and_mod(intents, global_intents, &NoopMod)
    }

    pub fn step_with_global_and_mod(
        &mut self,
        intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
        global_intents: &[(UserId, GlobalIntent)],
        rule_mod: &dyn RuleMod,
    ) -> TickReport {
        crate::processor::step_world(self, intents, global_intents, rule_mod)
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::{Ruin, Store, StructureType, Terrain, Tombstone};

    use super::*;

    #[test]
    fn creation_order_follows_creation_across_id_sources() {
        let mut world = World::new(0);
        let imported: ObjId = "5f1e8a3c9b2d4e0012345678".parse().unwrap();
        let mut early = RoomIdGen::new("E0S0".parse().unwrap(), 7);
        let first = early.alloc();
        let second = early.alloc();
        let global = world.alloc_global_id(8);
        let later = RoomIdGen::new("W5N5".parse().unwrap(), 9).alloc();
        let ranked = [imported_id(0, u64::MAX), imported_id(1, 0)];
        let ids =
            [ranked[0], ranked[1], imported, ObjId::from_u64(3), first, second, global, later];
        assert!(ids.windows(2).all(|w| creation_order(w[0]) < creation_order(w[1])));
    }

    #[test]
    fn tombstones_and_ruins_grant_vision_to_their_owner() {
        let user = UserId(7);
        let tomb_room: RoomName = "W1N1".parse().unwrap();
        let ruin_room: RoomName = "W2N1".parse().unwrap();
        let mut world = World::new(1);
        let mut tomb = RoomState::empty(tomb_room, Terrain::plain());
        tomb.tombstones.push(Tombstone {
            id: ObjId::from_u64(1),
            pos: Pos::new(10, 10).unwrap(),
            creep_id: ObjId::from_u64(2),
            creep_name: "c".into(),
            creep_owner: user,
            creep_body: Vec::new(),
            creep_ticks_to_live: Some(0),
            creep_saying: None,
            power_creep: None,
            death_time: 1,
            decay_time: 10,
            store: Store::with_general_capacity(0),
        });
        let mut ruin = RoomState::empty(ruin_room, Terrain::plain());
        ruin.ruins.push(Ruin {
            id: ObjId::from_u64(3),
            pos: Pos::new(10, 10).unwrap(),
            structure_id: ObjId::from_u64(4),
            structure_type: StructureType::Spawn,
            structure_owner: Some(user),
            structure_hits_max: 5000,
            destroy_time: 1,
            decay_time: 10,
            store: Store::with_general_capacity(0),
        });
        world.insert_room(tomb);
        world.insert_room(ruin);
        assert!(world.has_vision(user, tomb_room));
        assert!(world.has_vision(user, ruin_room));
        assert!(!world.has_vision(UserId(8), tomb_room));
        assert!(!world.has_vision(UserId(8), ruin_room));
    }

    #[test]
    fn room_status_of_reads_expired_protection_as_normal() {
        let room: RoomName = "W1N1".parse().unwrap();
        let mut world = World::new(10);
        world.set_room_status(room, RoomStatusKind::Novice, Some(11));
        assert_eq!(world.room_status_of(room).status, RoomStatusKind::Novice);
        world.time = 11;
        assert_eq!(world.room_status_of(room).status, RoomStatusKind::Normal);
        world.set_room_status(room, RoomStatusKind::Closed, None);
        assert_eq!(world.room_status_of(room).status, RoomStatusKind::Closed);
    }
}
