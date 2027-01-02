use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ConstructionSite, Creep, Deposit, DroppedResource, Effect, Flag, MarketOrder,
    MarketTransaction, Mineral, Nuke, ObjId, Pos, PowerCreep, PowerCreepAccount, ResourceType,
    RoomEvent, RoomName, Ruin, Source, Store, Structure, StructureData, StructureType,
    TerminalNetwork, Terrain, Tombstone, UserId, constants::controller_structures,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomState {
    pub name: RoomName,
    pub terrain: Terrain,
    pub creeps: Vec<Creep>,
    #[serde(default)]
    pub power_creeps: Vec<PowerCreep>,
    pub structures: Vec<Structure>,
    pub sources: Vec<Source>,
    pub minerals: Vec<Mineral>,
    pub deposits: Vec<Deposit>,
    pub resources: Vec<DroppedResource>,
    pub tombstones: Vec<Tombstone>,
    pub ruins: Vec<Ruin>,
    pub sites: Vec<ConstructionSite>,
    pub nukes: Vec<Nuke>,
    /// Zero-cost sparse side-table for Power Creep / Stronghold effects.
    pub effects: BTreeMap<ObjId, SmallVec<[Effect; 2]>>,
    /// Whether `PowerCreep::enableRoom` has enabled powers in this room.
    #[serde(default)]
    pub power_enabled: bool,
    pub events: Vec<RoomEvent>,
    /// Tiles occupied by unrecognised seasonal structures (e.g. non-standard obstacle types).
    /// Skipped here because saves hold it after fields that only the engine's `Room` has.
    #[serde(skip)]
    pub unknown_obstacles: Vec<Pos>,
}

impl RoomState {
    #[must_use]
    pub const fn empty(name: RoomName, terrain: Terrain) -> Self {
        Self {
            name,
            terrain,
            creeps: Vec::new(),
            power_creeps: Vec::new(),
            structures: Vec::new(),
            sources: Vec::new(),
            minerals: Vec::new(),
            deposits: Vec::new(),
            resources: Vec::new(),
            tombstones: Vec::new(),
            ruins: Vec::new(),
            sites: Vec::new(),
            nukes: Vec::new(),
            effects: BTreeMap::new(),
            power_enabled: false,
            events: Vec::new(),
            unknown_obstacles: Vec::new(),
        }
    }

    #[must_use]
    pub fn creep(&self, id: ObjId) -> Option<&Creep> {
        self.creeps.iter().find(|c| c.id == id)
    }

    pub fn creep_mut(&mut self, id: ObjId) -> Option<&mut Creep> {
        self.creeps.iter_mut().find(|c| c.id == id)
    }

    #[must_use]
    pub fn power_creep(&self, id: ObjId) -> Option<&PowerCreep> {
        self.power_creeps.iter().find(|c| c.id == id)
    }

    pub fn power_creep_mut(&mut self, id: ObjId) -> Option<&mut PowerCreep> {
        self.power_creeps.iter_mut().find(|c| c.id == id)
    }

    #[must_use]
    pub fn structure(&self, id: ObjId) -> Option<&Structure> {
        self.structures.iter().find(|s| s.id == id)
    }

    pub fn structure_mut(&mut self, id: ObjId) -> Option<&mut Structure> {
        self.structures.iter_mut().find(|s| s.id == id)
    }

    #[must_use]
    pub fn source(&self, id: ObjId) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    #[must_use]
    pub fn deposit(&self, id: ObjId) -> Option<&Deposit> {
        self.deposits.iter().find(|d| d.id == id)
    }

    #[must_use]
    pub fn site(&self, id: ObjId) -> Option<&ConstructionSite> {
        self.sites.iter().find(|s| s.id == id)
    }

    #[must_use]
    pub fn dropped_resource(&self, id: ObjId) -> Option<&DroppedResource> {
        self.resources.iter().find(|r| r.id == id)
    }

    #[must_use]
    pub fn tombstone(&self, id: ObjId) -> Option<&Tombstone> {
        self.tombstones.iter().find(|t| t.id == id)
    }

    #[must_use]
    pub fn ruin(&self, id: ObjId) -> Option<&Ruin> {
        self.ruins.iter().find(|r| r.id == id)
    }

    #[must_use]
    pub fn has_hostile_closed_rampart(&self, pos: Pos, user: UserId) -> bool {
        self.structures.iter().any(|s| {
            s.pos == pos
                && s.owner != Some(user)
                && matches!(s.data, StructureData::Rampart { is_public: false, .. })
        })
    }

    #[must_use]
    pub fn is_build_tile_blocked(
        &self,
        pos: Pos,
        structure_type: StructureType,
        builder: UserId,
        time: u32,
    ) -> bool {
        if !structure_type.is_obstacle() {
            return false;
        }
        let has_obstacle_obj =
            self.structures.iter().any(|s| s.pos == pos && s.structure_type().is_obstacle())
                || self.sources.iter().any(|s| s.pos == pos)
                || self.minerals.iter().any(|m| m.pos == pos)
                || self.deposits.iter().any(|d| d.pos == pos)
                || self.power_creeps.iter().any(|pc| pc.pos == pos);
        if has_obstacle_obj {
            return true;
        }
        let my_safe_mode = self.safe_mode_owner(time) == Some(builder);
        self.creeps.iter().any(|c| c.pos == pos && (!my_safe_mode || c.owner == builder))
    }

    /// What official `Room.findPath` goes around for `user`.
    pub fn path_obstacles(&self, user: UserId, time: u32) -> impl Iterator<Item = Pos> + '_ {
        let blocks = move |s: &&Structure| {
            !s.is_walkable_for(user) || s.structure_type() == StructureType::Portal
        };
        let structures = self.structures.iter().filter(blocks).map(|s| s.pos);
        let sites =
            self.sites.iter().filter(move |s| s.owner == user && s.structure_type.is_obstacle());
        let others_block = self.safe_mode_owner(time) != Some(user);
        let creeps = self.creeps.iter().map(|c| (c.owner, c.pos));
        let units = creeps.chain(self.power_creeps.iter().map(|c| (c.owner, c.pos)));
        let units = units.filter(move |&(owner, _)| others_block || owner == user);
        structures
            .chain(sites.map(|s| s.pos))
            .chain(units.map(|(_, pos)| pos))
            .chain(self.sources.iter().map(|s| s.pos))
            .chain(self.minerals.iter().map(|m| m.pos))
            .chain(self.deposits.iter().map(|d| d.pos))
            .chain(self.unknown_obstacles.iter().copied())
    }

    #[must_use]
    pub fn controller(&self) -> Option<&Structure> {
        self.structures.iter().find(|s| s.structure_type() == StructureType::Controller)
    }

    #[must_use]
    pub fn safe_mode_owner(&self, time: u32) -> Option<UserId> {
        let ctrl = self.controller()?;
        match ctrl.data {
            StructureData::Controller { safe_mode: Some(end), .. } if end > time => ctrl.owner,
            _ => None,
        }
    }

    #[must_use]
    pub fn energy_available(&self, user: UserId) -> u32 {
        self.spawn_stores(user).map(|store| store.amount(ResourceType::Energy)).sum()
    }

    #[must_use]
    pub fn energy_capacity_available(&self, user: UserId) -> u32 {
        self.spawn_stores(user).filter_map(|store| store.capacity_for(ResourceType::Energy)).sum()
    }

    /// What `user`'s spawns here can spend from.
    fn spawn_stores(&self, user: UserId) -> impl Iterator<Item = &Store> {
        self.structures
            .iter()
            .filter(move |s| {
                !s.off
                    && s.owner == Some(user)
                    && matches!(s.structure_type(), StructureType::Spawn | StructureType::Extension)
            })
            .map(|s| &s.store)
    }

    #[must_use]
    pub fn rampart_at(&self, pos: Pos) -> Option<&Structure> {
        self.structures
            .iter()
            .find(|s| s.pos == pos && s.structure_type() == StructureType::Rampart)
    }

    #[must_use]
    pub fn has_road_at(&self, pos: Pos) -> bool {
        self.structures.iter().any(|s| s.pos == pos && s.structure_type() == StructureType::Road)
    }

    /// Official `utils.checkStructureAgainstController` (+ `StructureTerminalNode.isActive`).
    #[must_use]
    pub fn is_structure_active(&self, structure: &Structure) -> bool {
        if let StructureData::TerminalNode { active, .. } = structure.data {
            return active;
        }
        let Some(owner) = structure.owner else {
            return true;
        };
        let stype = structure.structure_type();
        if !stype.is_constructible() {
            return true;
        }
        let Some((ctrl_pos, level)) = self.owned_controller_level(owner) else {
            return false;
        };
        let allowed = controller_structures(stype, level);
        if allowed == 0 {
            return false;
        }
        if controller_structures(stype, 8) == 1 {
            return true;
        }
        self.within_controller_cap(structure, owner, ctrl_pos, usize::from(allowed))
    }

    fn owned_controller_level(&self, owner: UserId) -> Option<(Pos, u8)> {
        let ctrl = self.controller()?;
        match ctrl.data {
            StructureData::Controller { level, .. } if level >= 1 && ctrl.owner == Some(owner) => {
                Some((ctrl.pos, level))
            }
            _ => None,
        }
    }

    fn within_controller_cap(
        &self,
        structure: &Structure,
        owner: UserId,
        ctrl_pos: Pos,
        allowed: usize,
    ) -> bool {
        let stype = structure.structure_type();
        let dist = structure.pos.range_to(ctrl_pos);
        let mut earlier = 0usize;
        let mut found_self = false;
        for s in
            self.structures.iter().filter(|s| s.structure_type() == stype && s.owner == Some(owner))
        {
            let cdist = s.pos.range_to(ctrl_pos);
            if cdist < dist {
                earlier += 1;
            } else if cdist == dist && !found_self {
                if s.id == structure.id {
                    found_self = true;
                } else {
                    earlier += 1;
                }
            }
        }
        earlier < allowed
    }
}

const fn default_cpu_bucket_milli() -> i64 {
    10_000_000
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserState {
    pub id: UserId,
    pub username: SmolStr,
    pub gcl: u64,
    #[serde(default)]
    pub power: u64,
    /// Account credits in integer millicredits (`1000 == 1.000` credit).
    #[serde(default)]
    pub credits_milli: u64,
    /// Inter-shard account resources (`token`, `cpuUnlock`, `pixel`, `accessKey`).
    #[serde(default)]
    pub resources: BTreeMap<crate::ResourceType, u32>,
    /// Persisted CPU bucket in millicpu (`10_000_000 == 10_000.0` CPU); negative after
    /// overspending, which skips the next tick (driver `make.js`).
    #[serde(default = "default_cpu_bucket_milli")]
    pub cpu_bucket_milli: i64,
}

impl UserState {
    #[must_use]
    pub fn cpu_bucket(&self) -> f64 {
        self.cpu_bucket_milli as f64 / 1000.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoomStatusKind {
    #[default]
    Normal,
    Closed,
    Novice,
    Respawn,
}

impl RoomStatusKind {
    #[must_use]
    pub const fn screeps_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Closed => "closed",
            Self::Novice => "novice",
            Self::Respawn => "respawn",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RoomStatusInfo {
    pub status: RoomStatusKind,
    /// Expiry tick for `Novice` or `Respawn` protection (`None` for `Normal`/`Closed`).
    #[serde(default)]
    pub end_time: Option<u32>,
}

impl RoomStatusInfo {
    /// Official `Game.map.getRoomStatus`. `listed`: what the world notes of a room that is not normal.
    #[must_use]
    pub fn shown(listed: Option<Self>, is_in_world: bool, time: u32) -> Self {
        let other = if is_in_world { RoomStatusKind::Normal } else { RoomStatusKind::Closed };
        listed.unwrap_or(Self { status: other, end_time: None }).at(time)
    }

    /// The status in effect at `time`: expired novice/respawn protection reads as `Normal`.
    #[must_use]
    pub fn at(self, time: u32) -> Self {
        if matches!(self.status, RoomStatusKind::Novice | RoomStatusKind::Respawn)
            && self.end_time.is_some_and(|end| end <= time)
        {
            return Self::default();
        }
        self
    }

    /// Active novice or respawn protection at `time`.
    #[must_use]
    pub fn is_protected(self, time: u32) -> bool {
        matches!(self.at(time).status, RoomStatusKind::Novice | RoomStatusKind::Respawn)
    }
}

/// Foreign memory segment payload delivered into `RawMemory.foreignSegment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignSegment {
    pub username: SmolStr,
    pub id: u8,
    pub data: String,
}

/// A bot tick's memory, segment, visual and console output (everything but intents and CPU).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotOutput {
    pub raw_memory: Option<Vec<u8>>,
    pub segments: BTreeMap<u8, String>,
    pub active_segments: Option<Vec<u8>>,
    pub public_segments: Option<Vec<u8>>,
    pub default_public_segment: Option<Option<u8>>,
    /// `RawMemory.setActiveForeignSegment`; an empty username clears the request.
    pub foreign_request: Option<(String, Option<u8>)>,
    pub visuals: BTreeMap<String, String>,
    pub map_visual: Option<String>,
    pub logs: Vec<String>,
}

/// CPU budget metadata for the current tick (`Game.cpu.{limit, tickLimit, bucket}`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CpuInfo {
    pub limit: f64,
    pub tick_limit: f64,
    pub bucket: f64,
}

impl Default for CpuInfo {
    fn default() -> Self {
        Self {
            limit: crate::constants::CPU_DEFAULT_LIMIT,
            tick_limit: crate::constants::CPU_MAX_PER_TICK,
            bucket: crate::constants::CPU_BUCKET_SIZE,
        }
    }
}

/// Server-level rules (world size, seasonal mode, optional `CONTROLLER_STRUCTURES` overrides).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServerRules {
    #[serde(default)]
    pub world_size: u32,
    #[serde(default)]
    pub is_season12: bool,
    #[serde(default)]
    pub controller_structures: BTreeMap<StructureType, [u16; 9]>,
}

impl ServerRules {
    /// Max structures of `structure_type` allowed at `rcl`, applying any server override.
    #[must_use]
    pub fn controller_structures(&self, structure_type: StructureType, rcl: u8) -> u16 {
        let lvl = usize::from(rcl.min(8));
        self.controller_structures
            .get(&structure_type)
            .map_or_else(|| controller_structures(structure_type, rcl), |caps| caps[lvl])
    }
}

/// Rejected intent returned from a batch flush (`index` into the submitted batch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentRefusal {
    pub index: u32,
    pub code: crate::ErrorCode,
}

/// Vision-isolated snapshot serialized into sandboxed runtimes each tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickSnapshot {
    pub time: u32,
    pub user: UserId,
    pub user_state: Option<UserState>,
    pub rooms: BTreeMap<RoomName, RoomState>,
    #[serde(default)]
    pub orders: Vec<MarketOrder>,
    #[serde(default)]
    pub transactions: Vec<MarketTransaction>,
    #[serde(default)]
    pub power_creeps: Vec<PowerCreepAccount>,
    #[serde(default)]
    pub flags: Vec<Flag>,
    /// Present when S12 terminal-node connectivity enforcement is enabled in the world.
    #[serde(default)]
    pub terminal_network: Option<TerminalNetwork>,
    /// Non-normal room statuses (`closed` / `novice` / `respawn`).
    #[serde(default)]
    pub room_status: BTreeMap<RoomName, RoomStatusInfo>,
    /// Season 12 score accumulated by this user (`0` in standard worlds).
    #[serde(default)]
    pub season12_score: u64,
    /// Usernames keyed by `UserId` (including NPCs `Invader` and `Source Keeper`).
    #[serde(default)]
    pub usernames: BTreeMap<UserId, SmolStr>,
    /// Total construction sites owned by `user` across all rooms (including non-visible rooms).
    #[serde(default)]
    pub user_site_count: usize,
    /// All construction sites owned by `user` across the world (including non-visible rooms).
    #[serde(default)]
    pub my_construction_sites: Vec<(RoomName, ConstructionSite)>,
    /// The ids of `user`'s creeps, structures and construction sites in creation order, the order
    /// official `Game.creeps`, `Game.structures`, `Game.spawns` and `Game.constructionSites` keep.
    #[serde(default)]
    pub own_order: Vec<ObjId>,
    /// Rolling market history entries for `Game.market.getHistory`.
    #[serde(default)]
    pub market_history: Vec<crate::MarketHistoryEntry>,
    /// Active memory segments delivered this tick (`RawMemory.segments`).
    #[serde(default)]
    pub segments: BTreeMap<u8, String>,
    /// Foreign memory segment delivered this tick (`RawMemory.foreignSegment`).
    #[serde(default)]
    pub foreign_segment: Option<ForeignSegment>,
    /// Server-level rule overrides (e.g. seasonal `CONTROLLER_STRUCTURES`).
    #[serde(default)]
    pub rules: ServerRules,
    /// Per-tick CPU limit in millicpu (`20_000 == 20.0`).
    #[serde(default)]
    pub cpu_limit_milli: u32,
    /// Per-tick CPU tick limit in millicpu (`500_000 == 500.0`).
    #[serde(default)]
    pub cpu_tick_limit_milli: u32,
}
