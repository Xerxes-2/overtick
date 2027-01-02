use std::{borrow::Cow, cell::RefCell, collections::BTreeMap};

use overtick_pathfinder::{
    Goal, PathFinder, RoomDecision, SearchOpts, SearchResult, TerrainProvider, WorldPos,
};
use overtick_rules::VisibleRooms;
use overtick_types::{
    ConstructionSite, CpuInfo, Creep, Flag, ForeignSegment, MarketHistoryEntry, MarketOrder,
    MarketTransaction, ObjId, Pos, PowerCreepAccount, ResourceType, RoomName, RoomState,
    RoomStatusInfo, ServerRules, Source, Structure, StructureType, TerminalNetwork, Terrain,
    UserId, UserState, constants::gcl_level,
};
use smol_str::SmolStr;

/// Zero-copy view over either a Native borrowed map or a Wasm owned map of visible rooms.
#[derive(Debug, Clone, Copy)]
pub enum VisibleRoomsRef<'a> {
    Borrowed(&'a BTreeMap<RoomName, &'a RoomState>),
    Owned(&'a BTreeMap<RoomName, RoomState>),
}

impl<'a> VisibleRoomsRef<'a> {
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Borrowed(m) => m.len(),
            Self::Owned(m) => m.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(&self, name: RoomName) -> Option<&'a RoomState> {
        match self {
            Self::Borrowed(m) => m.get(&name).copied(),
            Self::Owned(m) => m.get(&name),
        }
    }

    pub fn iter(&self) -> VisibleRoomsIter<'a> {
        match self {
            Self::Borrowed(m) => VisibleRoomsIter::Borrowed(m.iter()),
            Self::Owned(m) => VisibleRoomsIter::Owned(m.iter()),
        }
    }
}

impl VisibleRooms for VisibleRoomsRef<'_> {
    fn room_with_object(&self, id: ObjId) -> Option<&RoomState> {
        match self {
            Self::Borrowed(m) => m.room_with_object(id),
            Self::Owned(m) => m.room_with_object(id),
        }
    }
}

pub enum VisibleRoomsIter<'a> {
    Borrowed(std::collections::btree_map::Iter<'a, RoomName, &'a RoomState>),
    Owned(std::collections::btree_map::Iter<'a, RoomName, RoomState>),
}

impl std::fmt::Debug for VisibleRoomsIter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisibleRoomsIter").finish_non_exhaustive()
    }
}

impl<'a> Iterator for VisibleRoomsIter<'a> {
    type Item = (RoomName, &'a RoomState);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Borrowed(it) => it.next().map(|(&k, &v)| (k, v)),
            Self::Owned(it) => it.next().map(|(&k, v)| (k, v)),
        }
    }
}

/// Zero-copy read backend implemented by Native `&WorldSnapshot` and Wasm `overtick-wire` guest.
pub trait ReadBackend {
    fn time(&self) -> u32;
    fn user_id(&self) -> UserId;
    fn user(&self) -> Option<&UserState>;
    fn cpu(&self) -> CpuInfo;
    fn cpu_used(&self) -> f64;
    fn rules(&self) -> &ServerRules;
    fn season12_score(&self) -> u64;
    fn user_site_count(&self) -> usize;
    fn visible_rooms(&self) -> VisibleRoomsRef<'_>;
    fn room_of(&self, id: ObjId) -> Option<RoomName> {
        self.visible_rooms().room_with_object(id).map(|room| room.name)
    }
    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>>;
    fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool;
    fn terminal_network(&self) -> Option<&TerminalNetwork>;
    fn orders(&self) -> &[MarketOrder];
    fn market_history(&self) -> &[MarketHistoryEntry];
    fn transactions(&self) -> &[MarketTransaction];
    fn flags(&self) -> &[Flag];
    fn power_creeps(&self) -> &[PowerCreepAccount];
    fn my_construction_sites(&self) -> &[(RoomName, ConstructionSite)];
    fn own_order(&self) -> &[ObjId];
    fn custom_resource_names(&self) -> &[SmolStr];
    fn room_status(&self, room: RoomName) -> Option<RoomStatusInfo>;
    fn room_statuses(&self) -> &BTreeMap<RoomName, RoomStatusInfo>;
    fn username(&self, user: UserId) -> Option<&str>;
    fn raw_memory(&self) -> &[u8];
    fn segments(&self) -> &BTreeMap<u8, String>;
    fn segment(&self, id: u8) -> Option<&str> {
        self.segments().get(&id).map(String::as_str)
    }
    fn foreign_segment(&self) -> Option<&ForeignSegment>;
    fn host_ext_query(&self, _tag: i32, _input: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn is_keyframe(&self) -> bool {
        false
    }
    fn is_cold_start(&self) -> bool {
        false
    }
}

/// Zero-copy read-only view of the current tick, completely decoupled from [`crate::TickOut`].
pub struct WorldView<'a> {
    backend: &'a dyn ReadBackend,
    pf: RefCell<PathFinder>,
}

impl std::fmt::Debug for WorldView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorldView")
            .field("time", &self.backend.time())
            .field("user", &self.backend.user_id())
            .field("rooms", &self.backend.visible_rooms().len())
            .finish()
    }
}

impl<'a> WorldView<'a> {
    #[must_use]
    pub fn new(backend: &'a dyn ReadBackend) -> Self {
        Self { backend, pf: RefCell::new(PathFinder::new()) }
    }

    #[must_use]
    pub fn time(&self) -> u32 {
        self.backend.time()
    }

    #[must_use]
    pub fn user_id(&self) -> UserId {
        self.backend.user_id()
    }

    #[must_use]
    pub fn user(&self) -> Option<&UserState> {
        self.backend.user()
    }

    #[must_use]
    pub fn gcl_level(&self) -> u32 {
        self.backend.user().map_or(1, |u| gcl_level(u.gcl))
    }

    #[must_use]
    pub fn is_keyframe(&self) -> bool {
        self.backend.is_keyframe()
    }

    /// Whether the bot has just started with an empty heap: after an upload, a panic, or when the
    /// server threw it out.
    #[must_use]
    pub fn is_cold_start(&self) -> bool {
        self.backend.is_cold_start()
    }

    #[must_use]
    pub fn cpu(&self) -> CpuInfo {
        self.backend.cpu()
    }

    #[must_use]
    pub fn cpu_used(&self) -> f64 {
        self.backend.cpu_used()
    }

    #[must_use]
    pub fn rules(&self) -> &ServerRules {
        self.backend.rules()
    }

    #[must_use]
    pub fn season12_score(&self) -> u64 {
        self.backend.season12_score()
    }

    #[must_use]
    pub fn user_site_count(&self) -> usize {
        self.backend.user_site_count()
    }

    #[must_use]
    pub fn visible_rooms(&self) -> VisibleRoomsRef<'_> {
        self.backend.visible_rooms()
    }

    pub fn room_names(&self) -> impl Iterator<Item = RoomName> + '_ {
        self.backend.visible_rooms().iter().map(|(n, _)| n)
    }

    pub fn rooms(&self) -> impl Iterator<Item = RoomView<'_>> + '_ {
        let user = self.user_id();
        let time = self.time();
        self.backend.visible_rooms().iter().map(move |(name, state)| RoomView {
            name,
            state,
            user,
            time,
        })
    }

    #[must_use]
    pub fn room(&self, name: RoomName) -> Option<&RoomState> {
        self.backend.visible_rooms().get(name)
    }

    /// The visible room that holds the object `id`. The first call in a tick makes an index.
    #[must_use]
    pub fn room_of(&self, id: ObjId) -> Option<RoomName> {
        self.backend.room_of(id)
    }

    #[must_use]
    pub fn room_view(&self, name: RoomName) -> Option<RoomView<'_>> {
        let state = self.room(name)?;
        Some(RoomView { name, state, user: self.user_id(), time: self.time() })
    }

    #[must_use]
    pub fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
        self.backend.terrain(room)
    }

    #[must_use]
    pub fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool {
        self.backend.has_terminal_connection(from, to)
    }

    #[must_use]
    pub fn terminal_network(&self) -> Option<&TerminalNetwork> {
        self.backend.terminal_network()
    }

    #[must_use]
    pub fn orders(&self) -> &[MarketOrder] {
        self.backend.orders()
    }

    #[must_use]
    pub fn market_history(&self) -> &[MarketHistoryEntry] {
        self.backend.market_history()
    }

    #[must_use]
    pub fn transactions(&self) -> &[MarketTransaction] {
        self.backend.transactions()
    }

    #[must_use]
    pub fn flags(&self) -> &[Flag] {
        self.backend.flags()
    }

    #[must_use]
    pub fn power_creeps(&self) -> &[PowerCreepAccount] {
        self.backend.power_creeps()
    }

    /// In official `Game.constructionSites` order.
    #[must_use]
    pub fn my_construction_sites(&self) -> &[(RoomName, ConstructionSite)] {
        self.backend.my_construction_sites()
    }

    /// The ids of the user's creeps, structures and construction sites, each kind in the order
    /// official `Game.creeps`, `Game.structures` and `Game.constructionSites` enumerate them.
    #[must_use]
    pub fn own_order(&self) -> &[ObjId] {
        self.backend.own_order()
    }

    /// Stable sort into [`Self::own_order`]; items it lacks follow in their given order.
    fn in_own_order<T>(&self, mut items: Vec<T>, id: impl Fn(&T) -> ObjId) -> Vec<T> {
        let order = self.backend.own_order();
        if !order.is_empty() {
            let rank: BTreeMap<ObjId, usize> =
                order.iter().enumerate().map(|(i, &id)| (id, i)).collect();
            items.sort_by_key(|t| rank.get(&id(t)).copied().unwrap_or(usize::MAX));
        }
        items
    }

    #[must_use]
    pub fn room_status(&self, room: RoomName) -> Option<RoomStatusInfo> {
        self.backend.room_status(room)
    }

    /// On the official server, only of rooms [`Self::room_status`] was asked about.
    #[must_use]
    pub fn room_statuses(&self) -> &BTreeMap<RoomName, RoomStatusInfo> {
        self.backend.room_statuses()
    }

    /// The official name of `resource`; a `Custom` id is named by the server it came from.
    #[must_use]
    pub fn resource_name(&self, resource: ResourceType) -> Option<&str> {
        match resource {
            ResourceType::Custom(id) => {
                self.backend.custom_resource_names().get(usize::from(id)).map(SmolStr::as_str)
            }
            known => known.screeps_name(),
        }
    }

    /// The resource an official name denotes, including the server's custom ones.
    #[must_use]
    pub fn resource_type(&self, name: &str) -> Option<ResourceType> {
        let custom = self.backend.custom_resource_names().iter().position(|n| n == name);
        match custom.and_then(|i| u16::try_from(i).ok()) {
            Some(id) => Some(ResourceType::Custom(id)),
            None => name.parse().ok().filter(|r| !matches!(r, ResourceType::Custom(_))),
        }
    }

    #[must_use]
    pub fn username(&self, user: UserId) -> Option<&str> {
        self.backend.username(user)
    }

    /// What [`crate::TickOut::set_raw_memory`] saved, as of the start of the tick. After a `flush`
    /// it may be the new one.
    ///
    /// Fields of the bot last until its next start. What has to last longer, as `creep.memory`
    /// does, is loaded once after a start, and saved when it changes:
    ///
    /// ```
    /// use overtick_sdk::{ScreepsBot, TickOut, WorldView};
    ///
    /// #[derive(Default)]
    /// struct MyBot {
    ///     first_tick: Option<u32>,
    /// }
    ///
    /// impl ScreepsBot for MyBot {
    ///     fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
    ///         let load = || std::str::from_utf8(world.raw_memory()).ok()?.parse().ok();
    ///         if self.first_tick.is_none() {
    ///             self.first_tick = load();
    ///         }
    ///         if self.first_tick.is_none() {
    ///             self.first_tick = Some(world.time());
    ///             if let Err(error) = out.set_raw_memory(world.time().to_string().as_bytes()) {
    ///                 out.log(&format!("not saved: {error:?}"));
    ///             }
    ///         }
    ///     }
    /// }
    /// ```
    ///
    /// `serde_json` makes such text from a whole struct, and back.
    #[must_use]
    pub fn raw_memory(&self) -> &[u8] {
        self.backend.raw_memory()
    }

    #[must_use]
    pub fn segments(&self) -> &BTreeMap<u8, String> {
        self.backend.segments()
    }

    #[must_use]
    pub fn segment(&self, id: u8) -> Option<&str> {
        self.backend.segment(id)
    }

    #[must_use]
    pub fn foreign_segment(&self) -> Option<&ForeignSegment> {
        self.backend.foreign_segment()
    }

    #[must_use]
    pub fn host_ext_query(&self, tag: i32, input: &[u8]) -> Option<Vec<u8>> {
        self.backend.host_ext_query(tag, input)
    }

    /// In official `Game.creeps` order.
    pub fn my_creeps(&self) -> impl Iterator<Item = CreepView<'_>> + '_ {
        let user = self.user_id();
        let time = self.time();
        let creeps = self
            .backend
            .visible_rooms()
            .iter()
            .flat_map(move |(room, state)| {
                state.creeps.iter().filter(move |c| c.owner == user).map(move |creep| CreepView {
                    room,
                    creep,
                    time,
                })
            })
            .collect();
        self.in_own_order(creeps, |c| c.creep.id).into_iter()
    }

    /// In official `Game.spawns` order.
    pub fn my_spawns(&self) -> impl Iterator<Item = (RoomName, &Structure)> + '_ {
        let user = self.user_id();
        let spawns = self
            .backend
            .visible_rooms()
            .iter()
            .flat_map(move |(room, state)| {
                state
                    .structures
                    .iter()
                    .filter(move |s| {
                        s.owner == Some(user) && s.structure_type() == StructureType::Spawn
                    })
                    .map(move |s| (room, s))
            })
            .collect();
        self.in_own_order(spawns, |(_, s)| s.id).into_iter()
    }

    #[must_use]
    pub fn sources(&self, room: RoomName) -> &[Source] {
        self.room(room).map_or(&[], |r| r.sources.as_slice())
    }

    #[must_use]
    pub fn controller(&self, room: RoomName) -> Option<&Structure> {
        self.room(room).and_then(RoomState::controller)
    }

    /// Runs `overtick-pathfinder` reusing a scratch buffer with zero per-call heap allocation.
    pub fn pathfind<'m>(
        &self,
        origin: WorldPos,
        goals: &[Goal],
        opts: &SearchOpts,
        room_callback: impl FnMut(RoomName) -> RoomDecision<'m>,
    ) -> SearchResult {
        self.pf.borrow_mut().search(origin, goals, opts, self, room_callback)
    }
}

impl TerrainProvider for WorldView<'_> {
    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
        self.backend.terrain(room)
    }
}

/// Zero-copy borrowed view of one visible room.
#[derive(Debug, Clone, Copy)]
pub struct RoomView<'a> {
    pub name: RoomName,
    pub state: &'a RoomState,
    user: UserId,
    time: u32,
}

impl<'a> RoomView<'a> {
    #[must_use]
    pub fn energy_available(&self) -> u32 {
        self.state.energy_available(self.user)
    }

    #[must_use]
    pub fn energy_capacity_available(&self) -> u32 {
        self.state.energy_capacity_available(self.user)
    }

    #[must_use]
    pub fn controller(&self) -> Option<&'a Structure> {
        self.state.controller()
    }

    #[must_use]
    pub fn sources(&self) -> &'a [Source] {
        &self.state.sources
    }

    pub fn my_creeps(&self) -> impl Iterator<Item = CreepView<'a>> + '_ {
        self.creeps_where(true)
    }

    /// Without those still in a spawn, as `FIND_HOSTILE_CREEPS`.
    pub fn hostile_creeps(&self) -> impl Iterator<Item = CreepView<'a>> + '_ {
        self.creeps_where(false).filter(|c| !c.creep.spawning)
    }

    fn creeps_where(&self, is_mine: bool) -> impl Iterator<Item = CreepView<'a>> + '_ {
        let Self { name: room, state, user, time } = *self;
        let creeps = state.creeps.iter().filter(move |c| (c.owner == user) == is_mine);
        creeps.map(move |creep| CreepView { room, creep, time })
    }

    pub fn my_spawns(&self) -> impl Iterator<Item = &'a Structure> + '_ {
        self.my_structures(StructureType::Spawn)
    }

    /// Roads, containers and walls have no owner: see [`Self::structures`].
    pub fn my_structures(&self, kind: StructureType) -> impl Iterator<Item = &'a Structure> + '_ {
        let user = self.user;
        self.structures(kind).filter(move |s| s.owner == Some(user))
    }

    /// Anyone's.
    pub fn structures(&self, kind: StructureType) -> impl Iterator<Item = &'a Structure> + use<'a> {
        self.state.structures.iter().filter(move |s| s.structure_type() == kind)
    }
}

/// Zero-copy borrowed handle for a creep paired with its room and current tick.
#[derive(Debug, Clone, Copy)]
pub struct CreepView<'a> {
    pub room: RoomName,
    pub creep: &'a Creep,
    time: u32,
}

impl std::ops::Deref for CreepView<'_> {
    type Target = Creep;

    fn deref(&self) -> &Creep {
        self.creep
    }
}

impl<'a> CreepView<'a> {
    #[must_use]
    pub const fn id(&self) -> overtick_types::ObjId {
        self.creep.id
    }

    #[must_use]
    pub fn name(&self) -> &'a str {
        &self.creep.name
    }

    #[must_use]
    pub const fn pos(&self) -> Pos {
        self.creep.pos
    }

    #[must_use]
    pub fn ticks_to_live(&self) -> Option<u32> {
        self.creep.ticks_to_live(self.time)
    }
}
