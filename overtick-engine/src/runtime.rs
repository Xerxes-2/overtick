use std::collections::BTreeMap;

use overtick_pathfinder::{
    Goal, RoomDecision, SearchOpts, SearchResult, TerrainProvider, WorldPos,
};
use overtick_rules::{GlobalPushes, ObjectRooms};
use overtick_types::{
    BotOutput, CpuInfo, Creep, ErrorCode, ForeignSegment, GlobalIntent, Intent, MarketOrder, ObjId,
    RoomName, RoomStatusInfo, ServerRules, Structure, StructureType, Terrain, TickSnapshot, UserId,
    constants::{
        MAP_VISUAL_MAX_LENGTH, ROOM_VISUAL_MAX_LENGTH, append_visual, validate_active_segments,
        validate_foreign_segment, validate_raw_memory, validate_segment_id, validate_segment_ids,
        validate_segment_write,
    },
};

use crate::{
    meter::{CpuMeter, NoopMod, RuleMod, UnlimitedMeter},
    state::{RoomState, TickReport, UserState, World, creation_order},
    validate::{
        GlobalValidationCtx, IntentValidationCtx, validate_global_intent_in,
        validate_visible_intent, validation_ctx_for_world,
    },
};

pub type RoomIntentsMap = BTreeMap<RoomName, Vec<(UserId, Intent)>>;

fn sanitize_room_for_user(room: &RoomState, user: UserId) -> RoomState {
    let mut r = room.clone();
    for c in &mut r.creeps {
        if c.owner != user && c.say.as_ref().is_some_and(|s| !s.is_public) {
            c.say = None;
        }
    }
    for pc in &mut r.power_creeps {
        if pc.owner != user && pc.say.as_ref().is_some_and(|s| !s.is_public) {
            pc.say = None;
        }
    }
    r
}

static EMPTY_SEGMENTS: BTreeMap<u8, String> = BTreeMap::new();
static DEFAULT_RULES: ServerRules =
    ServerRules { world_size: 0, is_season12: false, controller_structures: BTreeMap::new() };

/// Zero-copy read-only world snapshot scoped strictly to one user's visible rooms.
#[derive(Debug)]
pub struct WorldSnapshot<'a> {
    world: &'a World,
    user: UserId,
    visible_rooms: BTreeMap<RoomName, &'a RoomState>,
    raw_memory: &'a [u8],
    segments: &'a BTreeMap<u8, String>,
    foreign_segment: Option<&'a ForeignSegment>,
    cpu_info: CpuInfo,
    rules: &'a ServerRules,
}

impl<'a> WorldSnapshot<'a> {
    #[must_use]
    pub fn for_user(world: &'a World, user: UserId) -> Self {
        Self::for_user_with_memory(world, user, &[])
    }

    #[must_use]
    pub fn for_user_with_memory(world: &'a World, user: UserId, raw_memory: &'a [u8]) -> Self {
        let in_sight = world.rooms.keys().copied().filter(|&name| world.has_vision(user, name));
        Self::for_user_seeing(world, user, raw_memory, in_sight)
    }

    /// With the rooms in the user's sight already known, as [`World::rooms_in_sight`] gives them.
    #[must_use]
    pub fn for_user_seeing(
        world: &'a World,
        user: UserId,
        raw_memory: &'a [u8],
        in_sight: impl IntoIterator<Item = RoomName>,
    ) -> Self {
        let visible_rooms = in_sight
            .into_iter()
            .filter_map(|name| Some((name, &world.rooms.get(&name)?.state)))
            .collect();
        let bucket = world.users.get(&user).map_or(
            overtick_types::constants::CPU_BUCKET_SIZE,
            overtick_types::UserState::cpu_bucket,
        );
        let limit = overtick_types::constants::CPU_DEFAULT_LIMIT;
        let cpu_info = CpuInfo {
            limit,
            tick_limit: overtick_types::constants::cpu_tick_limit(bucket, limit),
            bucket,
        };
        Self {
            world,
            user,
            visible_rooms,
            raw_memory,
            segments: &EMPTY_SEGMENTS,
            foreign_segment: None,
            cpu_info,
            rules: &DEFAULT_RULES,
        }
    }

    #[must_use]
    pub const fn with_segments(mut self, segments: &'a BTreeMap<u8, String>) -> Self {
        self.segments = segments;
        self
    }

    #[must_use]
    pub const fn with_foreign_segment(mut self, foreign: Option<&'a ForeignSegment>) -> Self {
        self.foreign_segment = foreign;
        self
    }

    #[must_use]
    pub const fn with_cpu(mut self, cpu_info: CpuInfo) -> Self {
        self.cpu_info = cpu_info;
        self
    }

    #[must_use]
    pub const fn with_rules(mut self, rules: &'a ServerRules) -> Self {
        self.rules = rules;
        self
    }

    #[must_use]
    pub const fn raw_memory(&self) -> &'a [u8] {
        self.raw_memory
    }

    #[must_use]
    pub const fn segments(&self) -> &'a BTreeMap<u8, String> {
        self.segments
    }

    #[must_use]
    pub fn segment(&self, id: u8) -> Option<&'a str> {
        self.segments.get(&id).map(String::as_str)
    }

    #[must_use]
    pub const fn foreign_segment(&self) -> Option<&'a ForeignSegment> {
        self.foreign_segment
    }

    #[must_use]
    pub const fn cpu_info(&self) -> CpuInfo {
        self.cpu_info
    }

    #[must_use]
    pub const fn rules(&self) -> &'a ServerRules {
        self.rules
    }

    #[must_use]
    pub fn terrain_ref(&self, room: RoomName) -> Option<&'a Terrain> {
        self.world.rooms.get(&room).map(|r| &r.terrain)
    }

    #[must_use]
    pub fn terminal_network(&self) -> Option<&'a overtick_types::TerminalNetwork> {
        Some(&self.world.terminal_network)
    }

    #[must_use]
    pub fn world(&self) -> &'a World {
        self.world
    }

    #[must_use]
    pub fn orders(&self) -> Vec<MarketOrder> {
        self.world
            .orders
            .values()
            .filter(|o| o.active || o.user == Some(self.user))
            .map(|o| {
                let mut cloned = o.clone();
                if cloned.user != Some(self.user) {
                    cloned.user = None;
                    cloned.total_amount = 0;
                }
                cloned
            })
            .collect()
    }

    #[must_use]
    pub fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool {
        self.world.has_terminal_connection(from, to)
    }

    #[must_use]
    pub fn my_flags(&self) -> Vec<overtick_types::Flag> {
        self.world
            .flags
            .iter()
            .filter(|((owner, _), _)| *owner == self.user)
            .map(|(_, f)| f.clone())
            .collect()
    }

    #[must_use]
    pub fn my_power_creeps(&self) -> Vec<overtick_types::PowerCreepAccount> {
        self.world.power_creeps.values().filter(|pc| pc.owner == self.user).cloned().collect()
    }

    #[must_use]
    pub fn my_transactions(&self) -> Vec<overtick_types::MarketTransaction> {
        let mut out = Vec::new();
        let (mut inc, mut outg) = (0usize, 0usize);
        for tx in self.world.transactions.iter().rev() {
            let is_in = tx.recipient == Some(self.user);
            let is_out = tx.sender == Some(self.user);
            if (is_in && inc < 100) || (is_out && outg < 100) {
                inc += usize::from(is_in);
                outg += usize::from(is_out);
                out.push(tx.clone());
            }
            if inc >= 100 && outg >= 100 {
                break;
            }
        }
        out
    }

    #[must_use]
    pub fn room_status(&self, room: RoomName) -> Option<RoomStatusInfo> {
        let listed = self.world.room_status.get(&room).copied();
        let is_in_world = self.world.rooms.contains_key(&room);
        Some(RoomStatusInfo::shown(listed, is_in_world, self.world.time))
    }

    #[must_use]
    /// In creation order, as official `Game.constructionSites`.
    pub fn my_construction_sites(&self) -> Vec<(RoomName, overtick_types::ConstructionSite)> {
        let mut sites: Vec<_> = self
            .world
            .rooms
            .iter()
            .flat_map(|(&rname, r)| {
                r.sites.iter().filter(|s| s.owner == self.user).map(move |s| (rname, s.clone()))
            })
            .collect();
        sites.sort_by_key(|(_, s)| creation_order(s.id));
        sites
    }

    /// The ids of the user's creeps, structures and construction sites in creation order, the
    /// order official `Game.creeps`, `Game.structures`, `Game.spawns` and
    /// `Game.constructionSites` keep across rooms.
    #[must_use]
    pub fn own_order(&self) -> Vec<ObjId> {
        let sites = self.world.rooms.values().flat_map(|r| &r.sites);
        self.own_order_with(sites.filter(|s| s.owner == self.user).map(|s| s.id))
    }

    /// `sites`: all of the user's, as they grant no vision.
    fn own_order_with(&self, sites: impl Iterator<Item = ObjId>) -> Vec<ObjId> {
        let user = self.user;
        let mut ids: Vec<ObjId> = self
            .visible_rooms
            .values()
            .flat_map(|r| {
                let creeps = r.creeps.iter().filter(|c| c.owner == user).map(|c| c.id);
                let structures = r.structures.iter().filter(|s| s.owner == Some(user));
                creeps.chain(structures.map(|s| s.id))
            })
            .chain(sites)
            .collect();
        ids.sort_unstable_by_key(|&id| creation_order(id));
        ids
    }

    #[must_use]
    pub fn username(&self, uid: UserId) -> Option<smol_str::SmolStr> {
        uid.npc_username()
            .map(Into::into)
            .or_else(|| self.world.users.get(&uid).map(|u| u.username.clone()))
    }

    #[must_use]
    pub fn season12_score(&self) -> u64 {
        self.world.season12_scores.get(&self.user).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn to_tick_snapshot(&self) -> TickSnapshot {
        let user = self.user;
        let rooms = self
            .visible_rooms
            .iter()
            .map(|(&name, &room)| (name, sanitize_room_for_user(room, user)))
            .collect();
        let power_creeps =
            self.world.power_creeps.values().filter(|pc| pc.owner == self.user).cloned().collect();
        let mut transactions: Vec<overtick_types::MarketTransaction> = Vec::new();
        let mut incoming_count = 0usize;
        let mut outgoing_count = 0usize;
        for tx in self.world.transactions.iter().rev() {
            let is_in = tx.recipient == Some(self.user);
            let is_out = tx.sender == Some(self.user);
            if (is_in && incoming_count < 100) || (is_out && outgoing_count < 100) {
                if is_in {
                    incoming_count += 1;
                }
                if is_out {
                    outgoing_count += 1;
                }
                transactions.push(tx.clone());
            }
            if incoming_count >= 100 && outgoing_count >= 100 {
                break;
            }
        }
        let mut usernames: BTreeMap<UserId, smol_str::SmolStr> = UserId::NPCS
            .into_iter()
            .filter_map(|id| Some((id, id.npc_username()?.into())))
            .collect();
        for (&uid, u) in &self.world.users {
            usernames.insert(uid, u.username.clone());
        }
        let my_construction_sites = self.my_construction_sites();
        let user_site_count = my_construction_sites.len();
        let own_order = self.own_order_with(my_construction_sites.iter().map(|(_, s)| s.id));
        TickSnapshot {
            time: self.world.time,
            user: self.user,
            user_state: self.user().cloned(),
            rooms,
            orders: self.orders(),
            transactions,
            power_creeps,
            flags: self.my_flags(),
            terminal_network: Some(self.world.terminal_network.clone()),
            room_status: self.world.room_status.clone(),
            season12_score: self.world.season12_scores.get(&self.user).copied().unwrap_or(0),
            usernames,
            user_site_count,
            my_construction_sites,
            own_order,
            market_history: self.world.market_history.clone(),
            segments: self.segments.clone(),
            foreign_segment: self.foreign_segment.cloned(),
            rules: self.rules.clone(),
            cpu_limit_milli: (self.cpu_info.limit.max(0.0) * 1000.0).round() as u32,
            cpu_tick_limit_milli: (self.cpu_info.tick_limit.max(0.0) * 1000.0).round() as u32,
        }
    }

    /// Returns static terrain for all rooms on the map (matches official `Game.map.getRoomTerrain`).
    #[must_use]
    pub fn all_terrains(&self) -> BTreeMap<RoomName, Terrain> {
        self.world.rooms.iter().map(|(&name, room)| (name, room.terrain.clone())).collect()
    }

    #[must_use]
    pub const fn time(&self) -> u32 {
        self.world.time
    }

    #[must_use]
    pub const fn user_id(&self) -> UserId {
        self.user
    }

    #[must_use]
    pub fn user(&self) -> Option<&'a UserState> {
        self.world.users.get(&self.user)
    }

    #[must_use]
    pub fn rooms(&self) -> &BTreeMap<RoomName, &'a RoomState> {
        &self.visible_rooms
    }

    #[must_use]
    pub fn room(&self, name: RoomName) -> Option<&'a RoomState> {
        self.visible_rooms.get(&name).copied()
    }

    pub fn my_creeps(&self) -> impl Iterator<Item = (RoomName, &'a Creep)> + '_ {
        self.visible_rooms.iter().flat_map(|(&name, room)| {
            room.creeps.iter().filter(|c| c.owner == self.user).map(move |c| (name, c))
        })
    }

    pub fn my_spawns(&self) -> impl Iterator<Item = (RoomName, &'a Structure)> + '_ {
        self.visible_rooms.iter().flat_map(|(&name, room)| {
            room.structures
                .iter()
                .filter(|s| {
                    s.owner == Some(self.user) && s.structure_type() == StructureType::Spawn
                })
                .map(move |s| (name, s))
        })
    }

    /// Runs `overtick-pathfinder` directly against the world's static terrain data.
    pub fn pathfind<'m>(
        &self,
        origin: WorldPos,
        goals: &[Goal],
        opts: &SearchOpts,
        room_callback: impl FnMut(RoomName) -> RoomDecision<'m>,
    ) -> SearchResult {
        overtick_pathfinder::search(origin, goals, opts, self, room_callback)
    }
}

impl TerrainProvider for WorldSnapshot<'_> {
    fn terrain(&self, room: RoomName) -> Option<std::borrow::Cow<'_, Terrain>> {
        self.world.rooms.get(&room).map(|r| std::borrow::Cow::Borrowed(&r.terrain))
    }
}

/// Full per-tick output collected by [`IntentSink`].
#[derive(Debug, Default, Clone)]
pub struct SinkOutput {
    pub intents: RoomIntentsMap,
    pub globals: Vec<(UserId, GlobalIntent)>,
    pub bot: BotOutput,
}

/// Adds to `to` what `out` holds within the limits; `loaded` are the active segments of the tick.
pub fn add_bot_output(to: &mut BotOutput, loaded: &BTreeMap<u8, String>, out: BotOutput) {
    if let Some(mem) = out.raw_memory
        && validate_raw_memory(&mem).is_ok()
    {
        to.raw_memory = Some(mem);
    }
    for (id, data) in out.segments {
        let occupied = loaded.keys().chain(to.segments.keys()).copied();
        if validate_segment_write(id, &data, occupied).is_ok() {
            to.segments.insert(id, data);
        }
    }
    add_segment_settings(to, out.active_segments, out.public_segments, out.default_public_segment);
    if let Some((name, id)) = out.foreign_request
        && validate_foreign_segment(&name, id).is_ok()
    {
        to.foreign_request = Some((name, id));
    }
    for (room, data) in out.visuals {
        // The visual of no room is that of every room.
        if room.is_empty() || room.parse::<RoomName>().is_ok() {
            let entry = to.visuals.entry(room).or_default();
            let _ = append_visual(entry, &data, ROOM_VISUAL_MAX_LENGTH);
        }
    }
    if let Some(data) = out.map_visual {
        let entry = to.map_visual.get_or_insert_default();
        let _ = append_visual(entry, &data, MAP_VISUAL_MAX_LENGTH);
    }
    to.logs.extend(out.logs);
}

fn add_segment_settings(
    to: &mut BotOutput,
    active: Option<Vec<u8>>,
    public: Option<Vec<u8>>,
    default_public: Option<Option<u8>>,
) {
    if active.as_ref().is_some_and(|ids| validate_active_segments(ids).is_ok()) {
        to.active_segments = active;
    }
    if public.as_ref().is_some_and(|ids| validate_segment_ids(ids).is_ok()) {
        to.public_segments = public;
    }
    if default_public.is_some_and(|id| validate_segment_id(id).is_ok()) {
        to.default_public_segment = default_public;
    }
}

/// Zero-copy intent sink for Native Rust bots: synchronously validates every
/// intent via single-source `validate_intent` and meters `0.2 CPU` per accepted intent.
pub struct IntentSink<'a> {
    snapshot: &'a WorldSnapshot<'a>,
    meter: &'a mut dyn CpuMeter,
    ctx: IntentValidationCtx,
    object_rooms: ObjectRooms,
    global_ctx: GlobalValidationCtx,
    global_pushes: GlobalPushes,
    output: SinkOutput,
}

impl std::fmt::Debug for IntentSink<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntentSink")
            .field("user", &self.snapshot.user)
            .field("cpu_used", &self.meter.used())
            .field("queued_rooms", &self.output.intents.len())
            .finish()
    }
}

impl<'a> IntentSink<'a> {
    pub fn new(snapshot: &'a WorldSnapshot<'a>, meter: &'a mut dyn CpuMeter) -> Self {
        let mut ctx = validation_ctx_for_world(snapshot.world);
        ctx.reserve_visible_spawn_names(
            snapshot.user_id(),
            snapshot.visible_rooms.values().copied(),
        );
        Self {
            ctx,
            snapshot,
            meter,
            object_rooms: ObjectRooms::default(),
            global_ctx: GlobalValidationCtx::default(),
            global_pushes: GlobalPushes::default(),
            output: SinkOutput::default(),
        }
    }

    pub fn set_raw_memory(&mut self, bytes: Vec<u8>) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_raw_memory(&bytes)?;
        self.output.bot.raw_memory = Some(bytes);
        Ok(())
    }

    pub fn write_segment(&mut self, id: u8, data: String) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_segment_write(
            id,
            &data,
            self.snapshot.segments().keys().chain(self.output.bot.segments.keys()).copied(),
        )?;
        self.output.bot.segments.insert(id, data);
        Ok(())
    }

    pub fn set_active_segments(&mut self, ids: Vec<u8>) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_active_segments(&ids)?;
        self.output.bot.active_segments = Some(ids);
        Ok(())
    }

    pub fn set_public_segments(&mut self, ids: Vec<u8>) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_segment_ids(&ids)?;
        self.output.bot.public_segments = Some(ids);
        Ok(())
    }

    pub fn set_default_public_segment(&mut self, id: Option<u8>) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_segment_id(id)?;
        self.output.bot.default_public_segment = Some(id);
        Ok(())
    }

    pub fn set_active_foreign_segment(
        &mut self,
        username: Option<String>,
        id: Option<u8>,
    ) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_segment_id(id)?;
        self.output.bot.foreign_request = Some(match username {
            Some(u) => (u, id),
            None => (String::new(), None),
        });
        Ok(())
    }

    pub fn add_room_visual(&mut self, room: RoomName, data: &str) -> Result<(), ErrorCode> {
        let entry = self.output.bot.visuals.entry(room.to_string()).or_default();
        append_visual(entry, data, ROOM_VISUAL_MAX_LENGTH)
    }

    pub fn add_map_visual(&mut self, data: &str) -> Result<(), ErrorCode> {
        let entry = self.output.bot.map_visual.get_or_insert_with(String::new);
        append_visual(entry, data, MAP_VISUAL_MAX_LENGTH)
    }

    pub fn log(&mut self, message: impl Into<String>) {
        self.output.bot.logs.push(message.into());
    }

    /// Feeds a sandbox's output through the same limits a native bot's calls meet.
    pub fn accept_bot_output(&mut self, out: BotOutput) {
        add_bot_output(&mut self.output.bot, self.snapshot.segments(), out);
    }

    /// Merges intents already validated by a sandbox runtime without re-validating them.
    pub fn accept_prevalidated(
        &mut self,
        room_intents: RoomIntentsMap,
        global_intents: Vec<(UserId, GlobalIntent)>,
    ) {
        for (room_name, list) in room_intents {
            for _ in &list {
                self.meter.charge_intent();
            }
            self.output.intents.entry(room_name).or_default().extend(list);
        }
        for _ in &global_intents {
            self.meter.charge_intent();
        }
        self.output.globals.extend(global_intents);
    }

    pub fn submit(&mut self, room_name: RoomName, mut intent: Intent) -> Result<(), ErrorCode> {
        if self.meter.is_exhausted() {
            return Err(ErrorCode::Busy);
        }
        let user = self.snapshot.user_id();
        if let Some(room) = self.snapshot.room(room_name) {
            intent = self.ctx.named_spawn_site(room, user, &intent).unwrap_or(intent);
            validate_visible_intent(
                room,
                &self.object_rooms.of(&self.snapshot.visible_rooms),
                self.snapshot.time(),
                user,
                &intent,
                &self.ctx,
                Some(&self.snapshot.world.terminal_network),
            )?;
            self.ctx.record_accepted_intent(room, user, &intent);
        } else {
            let sites = self.snapshot.world.rooms.get(&room_name).map(|r| r.sites.as_slice());
            overtick_rules::validate_blind_intent(user, &intent, sites.unwrap_or_default())?;
        }
        self.meter.charge_intent();
        overtick_rules::push_accepted(&mut self.output.intents, room_name, user, intent);
        Ok(())
    }

    pub fn submit_global(&mut self, intent: GlobalIntent) -> Result<(), ErrorCode> {
        if self.meter.is_exhausted() {
            return Err(ErrorCode::Busy);
        }
        let user = self.snapshot.user_id();
        validate_global_intent_in(self.snapshot.world, user, &intent, &self.global_ctx, |name| {
            self.snapshot.room(name)
        })?;
        self.global_ctx.record(user, &intent);
        if self.global_pushes.take(&intent) {
            self.meter.charge_intent();
            self.output.globals.push((user, intent));
        }
        Ok(())
    }

    #[must_use]
    pub fn cpu_used(&self) -> f64 {
        self.meter.used()
    }

    #[must_use]
    pub fn into_parts(self) -> (RoomIntentsMap, Vec<(UserId, GlobalIntent)>) {
        (self.output.intents, self.output.globals)
    }

    #[must_use]
    pub fn into_output(self) -> SinkOutput {
        self.output
    }
}

/// Native Rust bot interface running zero-copy directly against `&WorldSnapshot` + `IntentSink`.
pub trait Bot {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>);
}

#[derive(Debug, Default)]
struct SimUserStorage {
    raw_memory: Vec<u8>,
    segments: BTreeMap<u8, String>,
    active_segments: Vec<u8>,
    public_segments: std::collections::BTreeSet<u8>,
    default_public_segment: Option<u8>,
    foreign_request: Option<(String, Option<u8>)>,
    last_visuals: BTreeMap<String, String>,
    last_logs: Vec<String>,
}

/// Multi-user headless simulation runner driving seated native Rust bots at microsecond speed.
pub struct SimRunner {
    world: World,
    bots: BTreeMap<UserId, Box<dyn Bot>>,
    storage: BTreeMap<UserId, SimUserStorage>,
    rules: ServerRules,
    rule_mod: Box<dyn RuleMod>,
}

impl std::fmt::Debug for SimRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimRunner")
            .field("time", &self.world.time)
            .field("rooms", &self.world.rooms.len())
            .field("bots", &self.bots.len())
            .finish()
    }
}

impl SimRunner {
    #[must_use]
    pub fn new(world: World) -> Self {
        Self {
            world,
            bots: BTreeMap::new(),
            storage: BTreeMap::new(),
            rules: ServerRules::default(),
            rule_mod: Box::new(NoopMod),
        }
    }

    #[must_use]
    pub fn raw_memory(&self, user: UserId) -> &[u8] {
        self.storage.get(&user).map_or(&[], |s| s.raw_memory.as_slice())
    }

    pub fn set_raw_memory(&mut self, user: UserId, bytes: Vec<u8>) {
        self.storage.entry(user).or_default().raw_memory = bytes;
    }

    #[must_use]
    pub fn segment(&self, user: UserId, id: u8) -> Option<&str> {
        self.storage.get(&user)?.segments.get(&id).map(String::as_str)
    }

    pub fn set_segment(&mut self, user: UserId, id: u8, data: String) {
        self.storage.entry(user).or_default().segments.insert(id, data);
    }

    /// IDs selected for the user's next tick, including segments with no stored data.
    #[must_use]
    pub fn active_segments(&self, user: UserId) -> &[u8] {
        self.storage.get(&user).map_or(&[], |s| s.active_segments.as_slice())
    }

    /// Restore the selection before the first tick of a resumed simulation.
    pub fn set_active_segments(&mut self, user: UserId, ids: Vec<u8>) -> Result<(), ErrorCode> {
        overtick_types::constants::validate_active_segments(&ids)?;
        self.storage.entry(user).or_default().active_segments = ids;
        Ok(())
    }

    #[must_use]
    pub fn last_visuals(&self, user: UserId) -> Option<&BTreeMap<String, String>> {
        self.storage.get(&user).map(|s| &s.last_visuals)
    }

    /// What the bot logged in the last tick.
    #[must_use]
    pub fn last_logs(&self, user: UserId) -> &[String] {
        self.storage.get(&user).map_or(&[], |s| s.last_logs.as_slice())
    }

    pub fn with_rule_mod(mut self, rule_mod: Box<dyn RuleMod>) -> Self {
        self.rule_mod = rule_mod;
        self
    }

    pub fn seat_bot(
        &mut self,
        user: UserId,
        username: impl Into<smol_str::SmolStr>,
        bot: Box<dyn Bot>,
    ) {
        self.world.register_user(user, username);
        self.bots.insert(user, bot);
    }

    #[must_use]
    pub const fn world(&self) -> &World {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    fn active_segments_for(&self, user: UserId) -> BTreeMap<u8, String> {
        let Some(st) = self.storage.get(&user) else {
            return BTreeMap::new();
        };
        st.active_segments
            .iter()
            .map(|&id| (id, st.segments.get(&id).cloned().unwrap_or_default()))
            .collect()
    }

    fn resolve_foreign_for(&self, user: UserId) -> Option<ForeignSegment> {
        let (username, id_opt) = self.storage.get(&user)?.foreign_request.as_ref()?;
        if username.is_empty() {
            return None;
        }
        let owner = self.world.users.values().find(|u| u.username == username.as_str())?.id;
        let st = self.storage.get(&owner)?;
        let seg_id =
            overtick_rules::foreign_segment_id(*id_opt, st.default_public_segment, |id| {
                st.public_segments.contains(&id)
            })?;
        let data = st.segments.get(&seg_id)?.clone();
        Some(ForeignSegment { username: username.as_str().into(), id: seg_id, data })
    }

    fn apply_bot_storage(&mut self, user: UserId, out: BotOutput) {
        let st = self.storage.entry(user).or_default();
        if let Some(mem) = out.raw_memory {
            st.raw_memory = mem;
        }
        st.segments.extend(out.segments);
        if let Some(active) = out.active_segments {
            st.active_segments = active;
        }
        if let Some(pub_ids) = out.public_segments {
            st.public_segments = pub_ids.into_iter().collect();
        }
        if let Some(def_id) = out.default_public_segment {
            st.default_public_segment = def_id;
        }
        if let Some((u, id)) = out.foreign_request {
            st.foreign_request = (!u.is_empty()).then_some((u, id));
        }
        st.last_visuals = out.visuals;
        st.last_logs = out.logs;
    }

    /// Returns the processor codes for queued intents, excluding calls rejected by [`IntentSink`].
    pub fn step_tick(&mut self) -> TickReport {
        let mut combined: BTreeMap<RoomName, Vec<(UserId, Intent)>> = BTreeMap::new();
        let mut combined_global: Vec<(UserId, GlobalIntent)> = Vec::new();
        let users: Vec<UserId> = self.bots.keys().copied().collect();

        for user in users {
            let active_segs = self.active_segments_for(user);
            let foreign = self.resolve_foreign_for(user);
            let out = {
                let mem = self.storage.get(&user).map_or(&[][..], |s| s.raw_memory.as_slice());
                let snapshot = WorldSnapshot::for_user_with_memory(&self.world, user, mem)
                    .with_segments(&active_segs)
                    .with_foreign_segment(foreign.as_ref())
                    .with_rules(&self.rules);
                let mut meter = UnlimitedMeter::default();
                let mut sink = IntentSink::new(&snapshot, &mut meter);
                if let Some(bot) = self.bots.get_mut(&user) {
                    bot.tick(&snapshot, &mut sink);
                }
                sink.into_output()
            };
            self.apply_bot_storage(user, out.bot);
            for (room_name, list) in out.intents {
                combined.entry(room_name).or_default().extend(list);
            }
            combined_global.extend(out.globals);
        }

        self.world.step_with_global_and_mod(&combined, &combined_global, self.rule_mod.as_ref())
    }

    pub fn run_ticks(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.step_tick();
        }
    }
}
