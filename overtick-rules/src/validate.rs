use std::{
    borrow::Borrow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
};

use overtick_types::{
    BodyPartType, ControllerAction, Creep, CreepAction, EffectId, ErrorCode, Flag, FlagAction,
    GlobalIntent, Intent, LabAction, MarketAction, ObjId, OrderType, POWER_CREEP_MAX_LEVEL, Pos,
    PowerCreep, PowerCreepAccount, PowerCreepAction, PowerCreepGlobalAction, PowerId, ResourceType,
    RoomAction, RoomName, RoomState, RoomStatusInfo, RoomStatusKind, SpawnAction, Store, Structure,
    StructureData, StructureType, TerminalNetwork, TowerAction, UserId,
    boosts::{can_boost_part, reaction_product, reverse_reaction_reagents},
    commodities::commodity_recipe,
    constants::{
        CONTROLLER_DOWNGRADE, CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD, CREEP_LIFE_TIME,
        FLAG_NAME_MAX_LEN, FLAGS_LIMIT, GCL_NOVICE, LAB_BOOST_ENERGY, LAB_BOOST_MINERAL,
        LAB_MINERAL_CAPACITY, LAB_REACTION_AMOUNT, MARKET_MAX_DEALS_PER_TICK, MARKET_MAX_ORDERS,
        MAX_CREEP_SIZE, NUKE_RANGE, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, OBSERVER_RANGE,
        POWER_SPAWN_ENERGY_RATIO, SAFE_MODE_COST, TOWER_ENERGY_COST, body_cost, market_fee_milli,
        renew_creep_cost, renew_creep_effect, terminal_energy_cost,
    },
    power_level,
};
use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::helpers::{
    active_effect, check_construction_site_placement, has_fortify_effect,
    has_stronger_power_effect, is_disrupted_terminal, is_invulnerable, lab_mineral,
    power_target_pos, terminal_cooldown_time,
};

/// Per-tick validation context tracking cross-room limits and intra-tick mutations.
#[derive(Debug, Default)]
pub struct IntentValidationCtx {
    created_names: Vec<(UserId, String)>,
    created_spawn_names: Vec<(UserId, String)>,
    safe_mode_active_users: BTreeSet<UserId>,
    gcl_capped_users: BTreeSet<UserId>,
    remaining_gcl_slots: BTreeMap<UserId, u32>,
    claimed_room_counts: BTreeMap<UserId, u32>,
    site_counts: BTreeMap<UserId, usize>,
    room_status: BTreeMap<RoomName, RoomStatusInfo>,
}

impl IntentValidationCtx {
    #[must_use]
    pub fn with_safe_mode_users(users: BTreeSet<UserId>) -> Self {
        Self { safe_mode_active_users: users, ..Self::default() }
    }

    #[must_use]
    pub fn with_world_limits(
        safe_mode_users: BTreeSet<UserId>,
        gcl_capped_users: BTreeSet<UserId>,
        site_counts: BTreeMap<UserId, usize>,
    ) -> Self {
        Self {
            safe_mode_active_users: safe_mode_users,
            gcl_capped_users,
            site_counts,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_gcl_slots(mut self, slots: BTreeMap<UserId, u32>) -> Self {
        for (&uid, &rem) in &slots {
            if rem == 0 {
                self.gcl_capped_users.insert(uid);
            }
        }
        self.remaining_gcl_slots = slots;
        self
    }

    #[must_use]
    pub fn with_room_status(mut self, status: BTreeMap<RoomName, RoomStatusInfo>) -> Self {
        self.room_status = status;
        self
    }

    #[must_use]
    pub fn with_claimed_rooms(mut self, counts: BTreeMap<UserId, u32>) -> Self {
        self.claimed_room_counts = counts;
        self
    }

    #[must_use]
    pub fn with_existing_names(
        mut self,
        creep_names: &BTreeMap<UserId, BTreeSet<smol_str::SmolStr>>,
        spawn_names: &BTreeMap<UserId, BTreeSet<smol_str::SmolStr>>,
    ) -> Self {
        for (&uid, set) in creep_names {
            for name in set {
                self.created_names.push((uid, name.to_string()));
            }
        }
        for (&uid, set) in spawn_names {
            for name in set {
                self.created_spawn_names.push((uid, name.to_string()));
            }
        }
        self
    }

    #[must_use]
    pub fn next_unique_spawn_name(&self, room: &RoomState, user: UserId) -> smol_str::SmolStr {
        let mut idx = 1u32;
        loop {
            let candidate = smol_str::SmolStr::from(format!("Spawn{idx}"));
            if !self.is_spawn_name_taken(room, user, &candidate) {
                return candidate;
            }
            idx += 1;
        }
    }

    /// `intent` with a name, if it is a spawn site without one. Official chooses it when the bot
    /// calls, so a later call cannot take it.
    #[must_use]
    pub fn named_spawn_site(
        &self,
        room: &RoomState,
        user: UserId,
        intent: &Intent,
    ) -> Option<Intent> {
        let &Intent::Room(RoomAction::CreateConstructionSite {
            pos,
            structure_type: structure_type @ StructureType::Spawn,
            name: None,
        }) = intent
        else {
            return None;
        };
        let name = Some(self.next_unique_spawn_name(room, user));
        Some(Intent::Room(RoomAction::CreateConstructionSite { pos, structure_type, name }))
    }

    /// Official refuses the names of all visible spawns and spawn sites, those of others too.
    pub fn reserve_visible_spawn_names<'a>(
        &mut self,
        user: UserId,
        rooms: impl IntoIterator<Item = &'a RoomState>,
    ) {
        let names = rooms.into_iter().flat_map(spawn_names);
        self.created_spawn_names.extend(names.map(|(_, name)| (user, name.to_string())));
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &overtick_types::TickSnapshot) -> Self {
        Self::from_parts(
            snapshot.time,
            snapshot.user,
            snapshot.user_state.as_ref().map_or(0, |u| u.gcl),
            snapshot.user_site_count,
            &snapshot.rooms,
            &snapshot.my_construction_sites,
            snapshot.room_status.clone(),
        )
    }

    #[must_use]
    pub fn from_parts(
        time: u32,
        user: UserId,
        gcl: u64,
        user_site_count: usize,
        rooms: &BTreeMap<RoomName, RoomState>,
        my_construction_sites: &[(RoomName, overtick_types::ConstructionSite)],
        room_status: BTreeMap<RoomName, RoomStatusInfo>,
    ) -> Self {
        let mut ctx = Self { room_status, ..Self::default() };
        let mut visible_sites = 0usize;
        for room in rooms.values() {
            if let Some(owner) = room.safe_mode_owner(time) {
                ctx.safe_mode_active_users.insert(owner);
            }
            ctx.seed_room_entities(room);
            visible_sites += room.sites.iter().filter(|s| s.owner == user).count();
        }
        for (_, site) in my_construction_sites {
            if site.structure_type == StructureType::Spawn
                && let Some(ref name) = site.name
            {
                ctx.created_spawn_names.push((site.owner, name.to_string()));
            }
        }
        ctx.reserve_visible_spawn_names(user, rooms.values());
        let claimed = ctx.claimed_room_counts.get(&user).copied().unwrap_or(0);
        let max_rooms = overtick_types::constants::gcl_level(gcl);
        let mut slots = BTreeMap::new();
        slots.insert(user, max_rooms.saturating_sub(claimed));
        ctx.site_counts.insert(user, user_site_count.max(visible_sites));
        ctx.with_gcl_slots(slots)
    }

    pub fn seed_room_entities(&mut self, room: &RoomState) {
        if let Some(owner) = room.controller().and_then(|c| c.owner) {
            *self.claimed_room_counts.entry(owner).or_default() += 1;
        }
        for c in &room.creeps {
            self.created_names.push((c.owner, c.name.to_string()));
        }
        self.created_spawn_names.extend(spawn_names(room).map(|(o, name)| (o, name.to_string())));
    }

    pub fn record_spawn_name(&mut self, user: UserId, name: &str) {
        self.created_names.push((user, name.to_owned()));
    }

    pub fn record_spawn_site_name(&mut self, user: UserId, name: &str) {
        self.created_spawn_names.push((user, name.to_owned()));
    }

    pub fn record_claim(&mut self, user: UserId) {
        *self.claimed_room_counts.entry(user).or_default() += 1;
        if let Some(rem) = self.remaining_gcl_slots.get_mut(&user) {
            *rem = rem.saturating_sub(1);
            if *rem == 0 {
                self.gcl_capped_users.insert(user);
            }
        }
    }

    pub fn record_construction_site(&mut self, room: &RoomState, user: UserId) {
        let count = self
            .site_counts
            .entry(user)
            .or_insert_with(|| room.sites.iter().filter(|s| s.owner == user).count());
        *count += 1;
    }

    pub fn record_accepted_intent(&mut self, room: &RoomState, user: UserId, intent: &Intent) {
        match intent {
            Intent::Spawn { action: SpawnAction::SpawnCreep { name, .. }, .. } => {
                self.record_spawn_name(user, name);
            }
            Intent::Creep { action: CreepAction::ClaimController(_), .. } => {
                self.record_claim(user);
            }
            Intent::Room(RoomAction::CreateConstructionSite { structure_type, name, .. }) => {
                if *structure_type == StructureType::Spawn {
                    self.reserve_spawn_site_name(room, user, name.as_deref());
                }
                self.record_construction_site(room, user);
            }
            _ => {}
        }
    }

    fn reserve_spawn_site_name(&mut self, room: &RoomState, user: UserId, name: Option<&str>) {
        let name = name.map_or_else(|| self.next_unique_spawn_name(room, user), Into::into);
        self.record_spawn_site_name(user, &name);
    }

    #[must_use]
    pub fn user_site_count(&self, room: &RoomState, user: UserId) -> usize {
        self.site_counts
            .get(&user)
            .copied()
            .unwrap_or_else(|| room.sites.iter().filter(|s| s.owner == user).count())
    }

    #[must_use]
    pub fn is_safe_mode_active(&self, user: UserId) -> bool {
        self.safe_mode_active_users.contains(&user)
    }

    #[must_use]
    pub fn is_gcl_capped(&self, user: UserId) -> bool {
        self.gcl_capped_users.contains(&user)
    }

    #[must_use]
    pub fn is_novice_room(&self, room: RoomName, time: u32) -> bool {
        self.room_status.get(&room).is_some_and(|st| st.at(time).status == RoomStatusKind::Novice)
    }

    #[must_use]
    pub fn is_protected_area(&self, room: RoomName, time: u32) -> bool {
        self.room_status.get(&room).is_some_and(|st| st.is_protected(time))
    }

    #[must_use]
    pub fn is_name_taken(&self, room: &RoomState, user: UserId, name: &str) -> bool {
        room.creeps.iter().any(|c| c.owner == user && c.name == name)
            || self.created_names.iter().any(|(u, n)| *u == user && n == name)
    }

    #[must_use]
    pub fn is_spawn_name_taken(&self, room: &RoomState, user: UserId, name: &str) -> bool {
        spawn_names(room).any(|(owner, n)| owner == user && n == name)
            || self.created_spawn_names.iter().any(|(u, n)| *u == user && n == name)
    }
}

/// Single source of truth for synchronous intent validation across Native, Wasmtime, and V8.
pub fn validate_intent(
    room: &RoomState,
    time: u32,
    user: UserId,
    intent: &Intent,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    validate_intent_with_network(room, time, user, intent, ctx, None)
}

/// Validates a room intent with optional S12 `TerminalNetwork` connectivity enforcement.
pub fn validate_intent_with_network(
    room: &RoomState,
    time: u32,
    user: UserId,
    intent: &Intent,
    ctx: &IntentValidationCtx,
    terminal_network: Option<&TerminalNetwork>,
) -> Result<(), ErrorCode> {
    validate_intent_inner(room, None, time, user, intent, ctx, terminal_network)
}

pub fn spawn_names(room: &RoomState) -> impl Iterator<Item = (UserId, &smol_str::SmolStr)> {
    let spawns = room.structures.iter().filter_map(|s| match &s.data {
        StructureData::Spawn { name, .. } => Some((s.owner?, name)),
        _ => None,
    });
    let sites = room.sites.iter().filter(|s| s.structure_type == StructureType::Spawn);
    spawns.chain(sites.filter_map(|s| Some((s.owner, s.name.as_ref()?))))
}

/// Rooms visible to the acting player, searched for targets outside the actor's room.
pub trait VisibleRooms {
    fn room_with_object(&self, id: ObjId) -> Option<&RoomState>;
}

impl<R: Borrow<RoomState>> VisibleRooms for BTreeMap<RoomName, R> {
    fn room_with_object(&self, id: ObjId) -> Option<&RoomState> {
        self.values().map(R::borrow).find(|r| any_room_object_pos(r, id).is_some())
    }
}

/// Which visible room holds each object: many bots submit an intent to learn whether its target is
/// in range, and a target in another room took a search of all of them.
#[derive(Debug, Default)]
pub struct ObjectRooms(OnceCell<FxHashMap<ObjId, RoomName>>);

impl ObjectRooms {
    #[must_use]
    pub const fn new() -> Self {
        Self(OnceCell::new())
    }

    /// The first use reads all `rooms`, so later ones must pass the same.
    pub const fn of<'a, R>(&'a self, rooms: &'a BTreeMap<RoomName, R>) -> RoomsByObject<'a, R> {
        RoomsByObject { names: &self.0, rooms }
    }
}

#[derive(Debug)]
pub struct RoomsByObject<'a, R> {
    names: &'a OnceCell<FxHashMap<ObjId, RoomName>>,
    rooms: &'a BTreeMap<RoomName, R>,
}

impl<R: Borrow<RoomState>> RoomsByObject<'_, R> {
    #[must_use]
    pub fn name(&self, id: ObjId) -> Option<RoomName> {
        let names = self.names.get_or_init(|| {
            let rooms = || self.rooms.iter().map(|(&name, room)| (name, room.borrow()));
            let count = rooms().map(|(_, room)| room_objects(room).size_hint().0).sum();
            let mut names = FxHashMap::with_capacity_and_hasher(count, FxBuildHasher);
            // In reverse, so that the first room with an id wins, as in a search.
            for (name, room) in rooms().rev() {
                names.extend(room_objects(room).map(|(id, _)| (id, name)));
            }
            names
        });
        names.get(&id).copied()
    }
}

impl<R: Borrow<RoomState>> VisibleRooms for RoomsByObject<'_, R> {
    fn room_with_object(&self, id: ObjId) -> Option<&RoomState> {
        self.rooms.get(&self.name(id)?).map(R::borrow)
    }
}

/// Runtime entry point: like [`validate_intent_with_network`], but official `game/*.js`
/// resolves targets among all visible rooms, so a foreign-room target yields `ERR_NOT_IN_RANGE`
/// (after its type checks) instead of `ERR_INVALID_TARGET`.
pub fn validate_visible_intent(
    room: &RoomState,
    visible: &dyn VisibleRooms,
    time: u32,
    user: UserId,
    intent: &Intent,
    ctx: &IntentValidationCtx,
    terminal_network: Option<&TerminalNetwork>,
) -> Result<(), ErrorCode> {
    validate_intent_inner(room, Some(visible), time, user, intent, ctx, terminal_network)
}

/// Actor room plus the room holding the action target; official `RoomPosition` range checks
/// are always false across rooms.
#[derive(Clone, Copy)]
struct Reach<'a> {
    actor: &'a RoomState,
    target: &'a RoomState,
}

impl<'a> Reach<'a> {
    fn new(
        actor: &'a RoomState,
        target_id: Option<ObjId>,
        visible: Option<&'a dyn VisibleRooms>,
    ) -> Self {
        let target = target_id
            .filter(|&id| any_room_object_pos(actor, id).is_none())
            .and_then(|id| visible?.room_with_object(id))
            .unwrap_or(actor);
        Self { actor, target }
    }

    fn is_same_room(self) -> bool {
        self.actor.name == self.target.name
    }

    fn in_range(self, from: Pos, to: Pos, range: u8) -> bool {
        self.is_same_room() && from.in_range_to(to, range)
    }

    fn near(self, from: Pos, to: Pos) -> bool {
        self.in_range(from, to, 1)
    }
}

fn power_creep_action_target(action: &PowerCreepAction) -> Option<ObjId> {
    match action {
        PowerCreepAction::Pickup(id)
        | PowerCreepAction::EnableRoom(id)
        | PowerCreepAction::Renew(id)
        | PowerCreepAction::MoveToCreep(id)
        | PowerCreepAction::UsePower { target: Some(id), .. } => Some(*id),
        PowerCreepAction::Transfer { target, .. } | PowerCreepAction::Withdraw { target, .. } => {
            Some(*target)
        }
        _ => None,
    }
}

fn validate_intent_inner(
    room: &RoomState,
    visible: Option<&dyn VisibleRooms>,
    time: u32,
    user: UserId,
    intent: &Intent,
    ctx: &IntentValidationCtx,
    terminal_network: Option<&TerminalNetwork>,
) -> Result<(), ErrorCode> {
    match intent {
        Intent::Creep { actor, action } => {
            let creep = room.creep(*actor).ok_or(ErrorCode::NotFound)?;
            let reach = Reach::new(room, action.target(), visible);
            validate_creep_action(reach, time, user, creep, action, ctx)
        }
        Intent::Spawn { actor, action } => {
            let spawn = room.structure(*actor).ok_or(ErrorCode::NotFound)?;
            validate_spawn_action(room, visible, time, user, spawn, action, ctx)
        }
        Intent::SetPublic { actor, .. } => {
            validate_owned_structure(room, user, *actor, StructureType::Rampart)
        }
        Intent::Tower { actor, action } => {
            validate_tower_action(room, visible, user, *actor, action)
        }
        Intent::Lab { actor, action } => {
            validate_lab_action(room, visible, time, user, *actor, action)
        }
        Intent::Controller { actor, action } => {
            validate_controller_action(room, time, user, *actor, action, ctx)
        }
        Intent::LinkTransfer { actor, target, amount } => {
            let reach = Reach::new(room, Some(*target), visible);
            validate_link_transfer(reach, user, *actor, *target, *amount)
        }
        Intent::TerminalSend { actor, resource, amount, target_room, description } => {
            validate_terminal_send(
                room,
                time,
                user,
                *actor,
                *resource,
                *amount,
                *target_room,
                description.as_deref(),
                terminal_network,
            )
        }
        Intent::ObserveRoom { actor, target_room } => {
            validate_observe_room(room, time, user, *actor, *target_room)
        }
        Intent::ProcessPower { actor } => validate_process_power(room, time, user, *actor),
        Intent::LaunchNuke { actor, target_room, .. } => {
            validate_launch_nuke(room, time, user, *actor, *target_room, ctx)
        }
        Intent::FactoryProduce { actor, resource } => {
            validate_factory_produce(room, time, user, *actor, *resource)
        }
        Intent::PowerCreep { actor, action } => {
            let pc = room.power_creep(*actor).ok_or(ErrorCode::NotFound)?;
            let reach = Reach::new(room, power_creep_action_target(action), visible);
            validate_power_creep_action(reach, time, user, pc, action)
        }
        Intent::Room(action) => validate_room_action(room, user, action, ctx),
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_terminal_send(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
    resource: ResourceType,
    amount: u32,
    target_room: overtick_types::RoomName,
    description: Option<&str>,
    terminal_network: Option<&TerminalNetwork>,
) -> Result<(), ErrorCode> {
    let term = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if term.structure_type() != StructureType::Terminal {
        return Err(ErrorCode::InvalidTarget);
    }
    if term.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if !room.is_structure_active(term) {
        return Err(ErrorCode::RclNotEnough);
    }
    if resource.is_intershard() {
        return Err(ErrorCode::InvalidArgs);
    }
    // Official `game/structures.js:734`: `!store[resourceType] || store[resourceType] < amount`
    // allows `amount == 0` when the terminal holds at least 1 unit (no-op in processor).
    let held = term.store.amount(resource);
    if held == 0 || held < amount {
        return Err(ErrorCode::NotEnough);
    }
    if matches!(term.data, StructureData::Terminal { cooldown_time } if cooldown_time > time) {
        return Err(ErrorCode::Tired);
    }
    // Official `@screeps/engine` `Terminal.prototype.send` validates against undiscounted cost;
    // `PWR_OPERATE_TERMINAL` discount applies only during execution.
    let cost = terminal_energy_cost(amount, room.name.distance_to(target_room));
    let needed_energy =
        if resource == ResourceType::Energy { amount.saturating_add(cost) } else { cost };
    if term.store.amount(ResourceType::Energy) < needed_energy {
        return Err(ErrorCode::NotEnough);
    }
    if description.is_some_and(|d| d.encode_utf16().count() > 100) {
        return Err(ErrorCode::InvalidArgs);
    }
    if terminal_network.is_some_and(|net| !net.is_connected(room.name, target_room)) {
        return Err(ErrorCode::NoPath);
    }
    Ok(())
}

fn validate_observe_room(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
    target_room: overtick_types::RoomName,
) -> Result<(), ErrorCode> {
    let obs = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if obs.structure_type() != StructureType::Observer {
        return Err(ErrorCode::InvalidTarget);
    }
    if obs.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if !room.is_structure_active(obs) {
        return Err(ErrorCode::RclNotEnough);
    }
    let unlimited =
        active_effect(room, actor, PowerId::OperateObserver.effect_id(), time).is_some();
    if !unlimited && room.name.distance_to(target_room) > OBSERVER_RANGE {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_process_power(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
) -> Result<(), ErrorCode> {
    let ps = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if ps.structure_type() != StructureType::PowerSpawn {
        return Err(ErrorCode::InvalidTarget);
    }
    if ps.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if !room.is_structure_active(ps) {
        return Err(ErrorCode::RclNotEnough);
    }
    let bonus = active_effect(room, ps.id, EffectId::PWR_OPERATE_POWER, time)
        .map_or(0, |e| PowerId::OperatePower.info().effect_for(e.level) as u32);
    let amount = 1 + bonus;
    if ps.store.amount(ResourceType::Power) < amount
        || ps.store.amount(ResourceType::Energy) < amount * POWER_SPAWN_ENERGY_RATIO
    {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

fn validate_launch_nuke(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
    target_room: overtick_types::RoomName,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    let nuker = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if nuker.structure_type() != StructureType::Nuker {
        return Err(ErrorCode::InvalidTarget);
    }
    if nuker.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if ctx.is_protected_area(room.name, time) || ctx.is_protected_area(target_room, time) {
        return Err(ErrorCode::InvalidTarget);
    }
    if matches!(nuker.data, StructureData::Nuker { cooldown_time } if cooldown_time > time) {
        return Err(ErrorCode::Tired);
    }
    if !room.is_structure_active(nuker) {
        return Err(ErrorCode::RclNotEnough);
    }
    if room.name.distance_to(target_room) > NUKE_RANGE {
        return Err(ErrorCode::NotInRange);
    }
    let energy_cap =
        nuker.store.capacity_for(ResourceType::Energy).unwrap_or(NUKER_ENERGY_CAPACITY);
    let ghodium_cap =
        nuker.store.capacity_for(ResourceType::Ghodium).unwrap_or(NUKER_GHODIUM_CAPACITY);
    if nuker.store.amount(ResourceType::Energy) < energy_cap
        || nuker.store.amount(ResourceType::Ghodium) < ghodium_cap
    {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

fn validate_factory_produce(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
    resource: ResourceType,
) -> Result<(), ErrorCode> {
    let factory = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    let StructureData::Factory { level, cooldown_time } = factory.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    if factory.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if cooldown_time > time {
        return Err(ErrorCode::Tired);
    }
    let recipe = commodity_recipe(resource).ok_or(ErrorCode::InvalidArgs)?;
    if let Some(req_level) = recipe.level
        && level != req_level
    {
        return Err(ErrorCode::InvalidTarget);
    }
    if !room.is_structure_active(factory) {
        return Err(ErrorCode::RclNotEnough);
    }
    if let Some(req_level) = recipe.level
        && level > 0
        && !has_factory_operate_effect(room, factory.id, req_level, time)
    {
        return Err(ErrorCode::Busy);
    }
    check_factory_store(factory, recipe)
}

#[must_use]
pub fn has_factory_operate_effect(room: &RoomState, id: ObjId, req_level: u8, time: u32) -> bool {
    room.effects.get(&id).is_some_and(|list| {
        list.iter().any(|e| {
            e.id == EffectId::PWR_OPERATE_FACTORY && e.level == req_level && e.end_time >= time
        })
    })
}

fn check_factory_store(
    factory: &Structure,
    recipe: &overtick_types::CommodityRecipe,
) -> Result<(), ErrorCode> {
    for &(comp, needed) in recipe.components {
        if factory.store.amount(comp) < needed {
            return Err(ErrorCode::NotEnough);
        }
    }
    let cap = factory.store.capacity_for(recipe.resource).unwrap_or(0);
    let components_total: u32 = recipe.components.iter().map(|&(_, n)| n).sum();
    let after = factory.store.used().saturating_sub(components_total).saturating_add(recipe.amount);
    if cap == 0 || after > cap {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_lab_action(
    room: &RoomState,
    visible: Option<&dyn VisibleRooms>,
    time: u32,
    user: UserId,
    actor: ObjId,
    action: &LabAction,
) -> Result<(), ErrorCode> {
    let lab = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if lab.structure_type() != StructureType::Lab {
        return Err(ErrorCode::InvalidTarget);
    }
    match *action {
        LabAction::RunReaction { lab1, lab2 } => {
            let labs = [lab1, lab2].map(|id| (Reach::new(room, Some(id), visible), id));
            validate_lab_reaction(room, time, user, lab, labs)
        }
        LabAction::ReverseReaction { lab1, lab2 } => {
            let labs = [lab1, lab2].map(|id| (Reach::new(room, Some(id), visible), id));
            validate_lab_reverse_reaction(room, time, user, lab, labs)
        }
        LabAction::BoostCreep { target, body_parts_count } => {
            let reach = Reach::new(room, Some(target), visible);
            validate_lab_boost(reach, user, lab, target, body_parts_count)
        }
        LabAction::UnboostCreep(target) => {
            let reach = Reach::new(room, Some(target), visible);
            validate_lab_unboost(reach, time, user, lab, target)
        }
    }
}

fn reaction_labs<'a>(
    lab: &Structure,
    labs: [(Reach<'a>, ObjId); 2],
) -> Result<[&'a Structure; 2], ErrorCode> {
    let find = |(reach, id): (Reach<'a>, ObjId)| {
        let other = reach.target.structure(id).filter(|s| s.structure_type() == StructureType::Lab);
        other.filter(|s| s.id != lab.id).ok_or(ErrorCode::InvalidTarget)
    };
    let found = [find(labs[0])?, find(labs[1])?];
    let near = |((reach, _), s): (&(Reach<'_>, ObjId), &&Structure)| {
        reach.in_range(lab.pos, s.pos, overtick_types::constants::LAB_REACTION_RANGE)
    };
    if labs.iter().zip(&found).all(near) { Ok(found) } else { Err(ErrorCode::NotInRange) }
}

fn validate_lab_reverse_reaction(
    room: &RoomState,
    time: u32,
    user: UserId,
    lab: &Structure,
    labs: [(Reach<'_>, ObjId); 2],
) -> Result<(), ErrorCode> {
    if lab.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if matches!(lab.data, StructureData::Lab { cooldown_time } if cooldown_time > time) {
        return Err(ErrorCode::Tired);
    }
    if !room.is_structure_active(lab) {
        return Err(ErrorCode::RclNotEnough);
    }
    let [l1, l2] = reaction_labs(lab, labs)?;
    if l1.id == l2.id {
        return Err(ErrorCode::InvalidArgs);
    }
    check_reverse_reaction_stores(room, time, lab, l1, l2)
}

#[must_use]
pub fn lab_reaction_amount(room: &RoomState, lab_id: ObjId, time: u32) -> u32 {
    let bonus = active_effect(room, lab_id, EffectId::PWR_OPERATE_LAB, time)
        .map_or(0, |e| PowerId::OperateLab.info().effect_for(e.level) as u32);
    LAB_REACTION_AMOUNT + bonus
}

fn check_reverse_reaction_stores(
    room: &RoomState,
    time: u32,
    lab: &Structure,
    l1: &Structure,
    l2: &Structure,
) -> Result<(), ErrorCode> {
    let amount = lab_reaction_amount(room, lab.id, time);
    let Some((compound, held)) = lab_mineral(&lab.store) else {
        return Err(ErrorCode::NotEnough);
    };
    if held < amount {
        return Err(ErrorCode::NotEnough);
    }
    let m1 = lab_mineral(&l1.store);
    let m2 = lab_mineral(&l2.store);
    if reverse_reaction_reagents(compound, m1.map(|(r, _)| r), m2.map(|(r, _)| r)).is_none() {
        return Err(ErrorCode::InvalidArgs);
    }
    let cap1 = m1.map_or(0, |(_, a)| a) + amount;
    let cap2 = m2.map_or(0, |(_, a)| a) + amount;
    if cap1 > LAB_MINERAL_CAPACITY || cap2 > LAB_MINERAL_CAPACITY {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_lab_reaction(
    room: &RoomState,
    time: u32,
    user: UserId,
    lab: &Structure,
    labs: [(Reach<'_>, ObjId); 2],
) -> Result<(), ErrorCode> {
    if lab.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if matches!(lab.data, StructureData::Lab { cooldown_time } if cooldown_time > time) {
        return Err(ErrorCode::Tired);
    }
    if !room.is_structure_active(lab) {
        return Err(ErrorCode::RclNotEnough);
    }
    let [lab1, lab2] = reaction_labs(lab, labs)?;
    check_lab_reaction_stores(room, time, lab, lab1, lab2)
}

fn check_lab_reaction_stores(
    room: &RoomState,
    time: u32,
    lab: &Structure,
    lab1: &Structure,
    lab2: &Structure,
) -> Result<(), ErrorCode> {
    let amount = lab_reaction_amount(room, lab.id, time);
    let cur = lab_mineral(&lab.store);
    if cur.is_some_and(|(_, amt)| amt + amount > LAB_MINERAL_CAPACITY) {
        return Err(ErrorCode::Full);
    }
    let (m1, a1) = lab_mineral(&lab1.store).ok_or(ErrorCode::NotEnough)?;
    let (m2, a2) = lab_mineral(&lab2.store).ok_or(ErrorCode::NotEnough)?;
    if a1 < amount || a2 < amount {
        return Err(ErrorCode::NotEnough);
    }
    let product = reaction_product(m1, m2).ok_or(ErrorCode::InvalidArgs)?;
    if cur.is_some_and(|(cm, _)| cm != product) {
        return Err(ErrorCode::InvalidArgs);
    }
    Ok(())
}

fn validate_lab_boost(
    reach: Reach<'_>,
    user: UserId,
    lab: &Structure,
    target_id: ObjId,
    body_parts_count: Option<i8>,
) -> Result<(), ErrorCode> {
    if lab.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if !reach.actor.is_structure_active(lab) {
        return Err(ErrorCode::RclNotEnough);
    }
    let target = reach.target.creep(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if target.spawning {
        return Err(ErrorCode::InvalidTarget);
    }
    if !reach.near(lab.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if lab.store.amount(ResourceType::Energy) < LAB_BOOST_ENERGY {
        return Err(ErrorCode::NotEnough);
    }
    let (mineral, m_amt) = lab_mineral(&lab.store).ok_or(ErrorCode::NotEnough)?;
    if m_amt < LAB_BOOST_MINERAL {
        return Err(ErrorCode::NotEnough);
    }
    let count =
        target.body.iter().filter(|p| p.boost.is_none() && can_boost_part(p.kind, mineral)).count();
    if count == 0
        || body_parts_count.is_some_and(|req| req > 0 && usize::from(req.unsigned_abs()) > count)
    {
        return Err(ErrorCode::NotFound);
    }
    Ok(())
}

fn validate_lab_unboost(
    reach: Reach<'_>,
    time: u32,
    user: UserId,
    lab: &Structure,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    let target = reach.target.creep(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if lab.owner != Some(user) || target.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if !reach.actor.is_structure_active(lab) {
        return Err(ErrorCode::RclNotEnough);
    }
    if matches!(lab.data, StructureData::Lab { cooldown_time } if cooldown_time > time) {
        return Err(ErrorCode::Tired);
    }
    if !target.body.iter().any(|p| p.boost.is_some()) {
        return Err(ErrorCode::NotFound);
    }
    if !reach.near(lab.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_controller_action(
    room: &RoomState,
    time: u32,
    user: UserId,
    actor: ObjId,
    action: &ControllerAction,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    let ctrl = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if ctrl.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    let StructureData::Controller {
        level,
        downgrade_time,
        safe_mode_available,
        safe_mode_cooldown,
        upgrade_blocked,
        ..
    } = ctrl.data
    else {
        return Err(ErrorCode::InvalidTarget);
    };
    match action {
        ControllerAction::Unclaim => Ok(()),
        ControllerAction::ActivateSafeMode => {
            if safe_mode_available == 0 {
                return Err(ErrorCode::NotEnough);
            }
            if safe_mode_cooldown.is_some_and(|cd| cd > time)
                || upgrade_blocked.is_some_and(|ub| ub > time)
            {
                return Err(ErrorCode::Tired);
            }
            let min_dt = time
                + (CONTROLLER_DOWNGRADE[usize::from(level.min(8))] / 2)
                    .saturating_sub(CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD);
            if downgrade_time.is_some_and(|dt| dt < min_dt) {
                return Err(ErrorCode::Tired);
            }
            if ctx.is_safe_mode_active(user) || room.safe_mode_owner(time) == Some(user) {
                return Err(ErrorCode::Busy);
            }
            Ok(())
        }
    }
}

fn validate_room_action(
    room: &RoomState,
    user: UserId,
    action: &RoomAction,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    match action {
        RoomAction::CreateConstructionSite { pos, structure_type, name } => {
            validate_create_site(room, user, *pos, *structure_type, name.as_deref(), ctx)
        }
        RoomAction::RemoveConstructionSite(site_id) => {
            let site = room.site(*site_id).ok_or(ErrorCode::NotFound)?;
            let room_owner = room.controller().and_then(|c| c.owner);
            if site.owner != user && room_owner != Some(user) {
                return Err(ErrorCode::NotOwner);
            }
            Ok(())
        }
        RoomAction::DestroyStructure(struct_id) => {
            let s = room.structure(*struct_id).ok_or(ErrorCode::NotFound)?;
            if room.controller().and_then(|c| c.owner) != Some(user) {
                return Err(ErrorCode::NotOwner);
            }
            if room.creeps.iter().any(|c| c.owner != user)
                || room.power_creeps.iter().any(|pc| pc.owner != user)
            {
                return Err(ErrorCode::Busy);
            }
            if !s.structure_type().is_constructible() {
                return Err(ErrorCode::InvalidTarget);
            }
            if matches!(s.data, StructureData::ConstructedWall { decay_time: Some(_), .. })
                && s.owner.is_none()
            {
                return Err(ErrorCode::InvalidTarget);
            }
            Ok(())
        }
    }
}

fn validate_create_site(
    room: &RoomState,
    user: UserId,
    pos: Pos,
    structure_type: StructureType,
    name: Option<&str>,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    if !structure_type.is_constructible() {
        return Err(ErrorCode::InvalidArgs);
    }
    if structure_type == StructureType::Spawn
        && let Some(n) = name
        && (n.encode_utf16().count() > 100 || ctx.is_spawn_name_taken(room, user, n))
    {
        return Err(ErrorCode::InvalidArgs);
    }
    check_construction_site_placement(room, user, pos, structure_type)?;
    if ctx.user_site_count(room, user) >= overtick_types::constants::MAX_CONSTRUCTION_SITES {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_tower_action(
    room: &RoomState,
    visible: Option<&dyn VisibleRooms>,
    user: UserId,
    actor: ObjId,
    action: &TowerAction,
) -> Result<(), ErrorCode> {
    let tower = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if tower.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if tower.structure_type() != StructureType::Tower {
        return Err(ErrorCode::InvalidTarget);
    }
    let (TowerAction::Attack(target) | TowerAction::Heal(target) | TowerAction::Repair(target)) =
        *action;
    // Official accepts one in another room too, and then does nothing.
    if !tower_target_valid(Reach::new(room, Some(target), visible).target, action) {
        return Err(ErrorCode::InvalidTarget);
    }
    if tower.store.amount(ResourceType::Energy) < TOWER_ENERGY_COST {
        return Err(ErrorCode::NotEnough);
    }
    if !room.is_structure_active(tower) {
        return Err(ErrorCode::RclNotEnough);
    }
    Ok(())
}

fn tower_target_valid(room: &RoomState, action: &TowerAction) -> bool {
    match *action {
        TowerAction::Attack(tid) => {
            room.creep(tid).is_some()
                || room.power_creep(tid).is_some()
                || room.structure(tid).is_some()
        }
        TowerAction::Heal(tid) => room.creep(tid).is_some() || room.power_creep(tid).is_some(),
        TowerAction::Repair(tid) => {
            room.structure(tid).is_some_and(|s| s.structure_type().is_constructible())
        }
    }
}

fn validate_link_transfer(
    reach: Reach<'_>,
    user: UserId,
    actor: ObjId,
    target_id: ObjId,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    let room = reach.actor;
    let link = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    let target = reach.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if link.structure_type() != StructureType::Link
        || target.id == link.id
        || target.structure_type() != StructureType::Link
    {
        return Err(ErrorCode::InvalidTarget);
    }
    if target.owner != Some(user)
        || (link.owner != Some(user) && room.rampart_at(link.pos).is_some())
    {
        return Err(ErrorCode::NotOwner);
    }
    if matches!(link.data, StructureData::Link { cooldown } if cooldown > 0) {
        return Err(ErrorCode::Tired);
    }
    if link.owner != Some(user) || !room.is_structure_active(link) {
        return Err(ErrorCode::RclNotEnough);
    }
    validate_link_transfer_amount(
        link.store.amount(ResourceType::Energy),
        target.store.free_for(ResourceType::Energy),
        amount,
    )?;
    if reach.is_same_room() { Ok(()) } else { Err(ErrorCode::NotInRange) }
}

fn validate_link_transfer_amount(
    held: u32,
    free: u32,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    let qty = amount.filter(|&a| a > 0).unwrap_or_else(|| held.min(free));
    if held == 0 || held < qty {
        return Err(ErrorCode::NotEnough);
    }
    if qty > free {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_owned_structure(
    room: &RoomState,
    user: UserId,
    actor: ObjId,
    expected: StructureType,
) -> Result<(), ErrorCode> {
    let structure = room.structure(actor).ok_or(ErrorCode::NotFound)?;
    if structure.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if structure.structure_type() != expected {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn check_creep_ready(user: UserId, creep: &Creep) -> Result<(), ErrorCode> {
    if creep.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if creep.spawning {
        return Err(ErrorCode::Busy);
    }
    Ok(())
}

fn check_safe_mode_blocked(room: &RoomState, time: u32, user: UserId) -> Result<(), ErrorCode> {
    if room.safe_mode_owner(time).is_some_and(|owner| owner != user) {
        // Official `@screeps/engine` returns ERR_NO_BODYPART when attacking/healing under enemy safeMode.
        return Err(ErrorCode::NoBodypart);
    }
    Ok(())
}

fn validate_creep_action(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    action: &CreepAction,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    // Official `game/creeps.js:1081-1100` omits `!this.my` check for `signController`.
    if let CreepAction::SignController { target, .. } = action {
        if creep.spawning {
            return Err(ErrorCode::Busy);
        }
        return validate_sign_controller(r, creep, *target);
    }
    check_creep_ready(user, creep)?;
    match action {
        CreepAction::Move(_) => validate_move(creep),
        CreepAction::MoveToCreep(id) => validate_move_to_creep(r, creep, *id),
        CreepAction::Pull(id) => validate_pull(r, creep, *id),
        CreepAction::Drop { resource, amount } => validate_drop(creep, *resource, *amount),
        CreepAction::Pickup(id) => validate_pickup(r, creep, *id),
        CreepAction::Transfer { target, resource, amount } => {
            validate_transfer(r, time, user, creep, *target, *resource, *amount)
        }
        CreepAction::Withdraw { target, resource, amount } => validate_withdraw_actor(
            r,
            time,
            user,
            creep.pos,
            &creep.store,
            *target,
            *resource,
            *amount,
        ),
        CreepAction::Suicide | CreepAction::Say { .. } => Ok(()),
        _ => validate_creep_combat_or_work(r, time, user, creep, action, ctx),
    }
}

fn validate_creep_combat_or_work(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    action: &CreepAction,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    match action {
        CreepAction::Harvest(id) => validate_harvest(r, time, user, creep, *id),
        CreepAction::Attack(id) => {
            validate_attack(r, time, user, creep, *id, BodyPartType::Attack, 1)
        }
        CreepAction::RangedAttack(id) => {
            validate_attack(r, time, user, creep, *id, BodyPartType::RangedAttack, 3)
        }
        CreepAction::RangedMassAttack => validate_ranged_mass(r.actor, time, user, creep),
        CreepAction::Heal(id) => validate_heal(r, time, user, creep, *id, 1),
        CreepAction::RangedHeal(id) => validate_heal(r, time, user, creep, *id, 3),
        CreepAction::Build(id) => validate_build(r, time, user, creep, *id),
        CreepAction::Repair(id) => validate_repair(r, creep, *id),
        CreepAction::Dismantle(id) => validate_dismantle(r, time, user, creep, *id),
        CreepAction::UpgradeController(id) => validate_upgrade(r, time, user, creep, *id),
        CreepAction::ClaimController(id) => validate_claim(r, time, user, creep, *id, ctx),
        CreepAction::ReserveController(id) => validate_reserve(r, user, creep, *id),
        CreepAction::AttackController(id) => validate_attack_controller(r, time, user, creep, *id),
        CreepAction::GenerateSafeMode(id) => validate_generate_safe_mode(r, creep, *id),
        _ => Ok(()),
    }
}

fn validate_move(creep: &Creep) -> Result<(), ErrorCode> {
    if creep.fatigue > 0 {
        return Err(ErrorCode::Tired);
    }
    if creep.active_parts(BodyPartType::Move) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    Ok(())
}

fn validate_move_to_creep(r: Reach<'_>, creep: &Creep, target_id: ObjId) -> Result<(), ErrorCode> {
    // Official `move(target)` treats a non-creep argument as a direction, which fails to parse.
    let Some(target) = r.target.creep(target_id) else {
        validate_move(creep)?;
        return Err(ErrorCode::InvalidArgs);
    };
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_pull(r: Reach<'_>, creep: &Creep, target_id: ObjId) -> Result<(), ErrorCode> {
    let target = r.target.creep(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if target.id == creep.id || target.spawning {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_ranged_mass(
    room: &RoomState,
    time: u32,
    user: UserId,
    creep: &Creep,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::RangedAttack) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    check_safe_mode_blocked(room, time, user)
}

fn validate_harvest(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Work) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if let Some(source) = r.target.source(target_id) {
        return validate_harvest_source(r, user, creep, source);
    }
    if let Some(mineral) = r.target.minerals.iter().find(|m| m.id == target_id) {
        return validate_harvest_mineral(r, user, creep, mineral);
    }
    if let Some(deposit) = r.target.deposit(target_id) {
        if !r.near(creep.pos, deposit.pos) {
            return Err(ErrorCode::NotInRange);
        }
        if deposit.cooldown_time > time {
            return Err(ErrorCode::Tired);
        }
        return Ok(());
    }
    Err(ErrorCode::InvalidTarget)
}

fn validate_claim(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    if ctx.is_gcl_capped(user) {
        return Err(ErrorCode::GclNotEnough);
    }
    let claimed = ctx.claimed_room_counts.get(&user).copied().unwrap_or(0);
    if claimed >= GCL_NOVICE && ctx.is_novice_room(r.actor.name, time) {
        return Err(ErrorCode::Full);
    }
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if creep.active_parts(BodyPartType::Claim) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    let StructureData::Controller { level, reservation, .. } = &target.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    if *level > 0 || reservation.as_ref().is_some_and(|res| res.user != user) {
        return Err(ErrorCode::InvalidTarget);
    }
    check_safe_mode_blocked(r.actor, time, user)
}

fn validate_generate_safe_mode(
    r: Reach<'_>,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if creep.store.amount(ResourceType::Ghodium) < SAFE_MODE_COST {
        return Err(ErrorCode::NotEnough);
    }
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if target.structure_type() != StructureType::Controller {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_harvest_source(
    r: Reach<'_>,
    user: UserId,
    creep: &Creep,
    source: &overtick_types::Source,
) -> Result<(), ErrorCode> {
    if source.energy == 0 {
        return Err(ErrorCode::NotEnough);
    }
    if !r.near(creep.pos, source.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if let Some(ctrl) = r.actor.controller() {
        let hostile_owner = ctrl.owner.is_some_and(|o| o != user);
        let hostile_res = matches!(
            ctrl.data,
            StructureData::Controller { reservation: Some(ref res), .. } if res.user != user
        );
        if hostile_owner || hostile_res {
            return Err(ErrorCode::NotOwner);
        }
    }
    Ok(())
}

fn validate_harvest_mineral(
    r: Reach<'_>,
    user: UserId,
    creep: &Creep,
    mineral: &overtick_types::Mineral,
) -> Result<(), ErrorCode> {
    if mineral.amount == 0 {
        return Err(ErrorCode::NotEnough);
    }
    if !r.near(creep.pos, mineral.pos) {
        return Err(ErrorCode::NotInRange);
    }
    let room = r.target;
    let ext = room
        .structures
        .iter()
        .find(|s| s.pos == mineral.pos && s.structure_type() == StructureType::Extractor)
        .ok_or(ErrorCode::NotFound)?;
    if ext.owner.is_some_and(|o| o != user) {
        return Err(ErrorCode::NotOwner);
    }
    if !room.is_structure_active(ext) {
        return Err(ErrorCode::RclNotEnough);
    }
    if matches!(ext.data, StructureData::Extractor { cooldown } if cooldown > 0) {
        return Err(ErrorCode::Tired);
    }
    Ok(())
}

fn validate_sign_controller(
    r: Reach<'_>,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if target.structure_type() != StructureType::Controller {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_attack(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
    part: BodyPartType,
    range: u8,
) -> Result<(), ErrorCode> {
    if creep.active_parts(part) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    check_safe_mode_blocked(r.actor, time, user)?;
    let room = r.target;
    let target_pos = if let Some(target_creep) = room.creep(target_id) {
        target_creep.pos
    } else if let Some(target_pc) = room.power_creep(target_id) {
        target_pc.pos
    } else if let Some(target_struct) = room.structure(target_id) {
        target_struct.pos
    } else {
        return Err(ErrorCode::InvalidTarget);
    };
    if range == 1 && has_fortify_effect(room, target_id, time, false) {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.in_range(creep.pos, target_pos, range) {
        return Err(ErrorCode::NotInRange);
    }
    if range > 1 && has_fortify_effect(room, target_id, time, false) {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_heal(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
    range: u8,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Heal) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    let target_pos = r
        .target
        .creep(target_id)
        .map(|c| c.pos)
        .or_else(|| r.target.power_creep(target_id).map(|p| p.pos))
        .ok_or(ErrorCode::InvalidTarget)?;
    if range == 1 {
        if !r.near(creep.pos, target_pos) {
            return Err(ErrorCode::NotInRange);
        }
        check_safe_mode_blocked(r.actor, time, user)?;
    } else {
        check_safe_mode_blocked(r.actor, time, user)?;
        if !r.in_range(creep.pos, target_pos, range) {
            return Err(ErrorCode::NotInRange);
        }
    }
    Ok(())
}

fn validate_build(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Work) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if creep.store.amount(ResourceType::Energy) == 0 {
        return Err(ErrorCode::NotEnough);
    }
    let site = r.target.site(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if !r.in_range(creep.pos, site.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE) {
        return Err(ErrorCode::NotInRange);
    }
    if r.target.is_build_tile_blocked(site.pos, site.structure_type, user, time) {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_repair(r: Reach<'_>, creep: &Creep, target_id: ObjId) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Work) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if creep.store.amount(ResourceType::Energy) == 0 {
        return Err(ErrorCode::NotEnough);
    }
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if !target.structure_type().is_constructible() {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.in_range(creep.pos, target.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_dismantle(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Work) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if !target.structure_type().is_constructible() {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    check_safe_mode_blocked(r.actor, time, user)?;
    if has_fortify_effect(r.target, target_id, time, false) {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_upgrade(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if creep.active_parts(BodyPartType::Work) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if creep.store.amount(ResourceType::Energy) == 0 {
        return Err(ErrorCode::NotEnough);
    }
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    let StructureData::Controller { level, upgrade_blocked, .. } = target.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    if upgrade_blocked.is_some_and(|end| end > time) {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.in_range(creep.pos, target.pos, overtick_types::constants::CREEP_RANGED_ACTION_RANGE) {
        return Err(ErrorCode::NotInRange);
    }
    if target.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if level == 0 {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_reserve(
    r: Reach<'_>,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    let StructureData::Controller { ref reservation, .. } = target.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    if target.owner.is_some() || reservation.as_ref().is_some_and(|res| res.user != user) {
        return Err(ErrorCode::InvalidTarget);
    }
    if creep.active_parts(BodyPartType::Claim) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    Ok(())
}

fn validate_attack_controller(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    let StructureData::Controller { ref reservation, upgrade_blocked, .. } = target.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    if creep.active_parts(BodyPartType::Claim) == 0 {
        return Err(ErrorCode::NoBodypart);
    }
    if !r.near(creep.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if target.owner.is_none() && reservation.is_none() {
        return Err(ErrorCode::InvalidTarget);
    }
    if upgrade_blocked.is_some_and(|end| end > time) {
        return Err(ErrorCode::Tired);
    }
    check_safe_mode_blocked(r.actor, time, user)?;
    if is_invulnerable(r.target, target_id, time) {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_drop(
    creep: &Creep,
    resource: ResourceType,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    if resource.is_intershard() {
        return Err(ErrorCode::InvalidArgs);
    }
    let held = creep.store.amount(resource);
    if held == 0 {
        return Err(ErrorCode::NotEnough);
    }
    if let Some(req) = amount.filter(|&a| a > 0)
        && req > held
    {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

fn validate_pickup(r: Reach<'_>, creep: &Creep, target_id: ObjId) -> Result<(), ErrorCode> {
    let pile = r.target.dropped_resource(target_id).ok_or(ErrorCode::InvalidTarget)?;
    let cap = creep.store.capacity_for(ResourceType::Energy).unwrap_or(0);
    if creep.store.used() >= cap {
        return Err(ErrorCode::Full);
    }
    if !r.near(creep.pos, pile.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_transfer(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    creep: &Creep,
    target_id: ObjId,
    resource: ResourceType,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    if let Some(s) = r.target.structure(target_id)
        && resource == ResourceType::Energy
        && s.structure_type() == StructureType::Controller
    {
        return validate_upgrade(r, time, user, creep, target_id);
    }
    validate_transfer_actor(r, creep.pos, &creep.store, target_id, resource, amount)
}

fn validate_transfer_actor(
    r: Reach<'_>,
    actor_pos: Pos,
    actor_store: &Store,
    target_id: ObjId,
    resource: ResourceType,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    if resource.is_intershard() {
        return Err(ErrorCode::InvalidArgs);
    }
    let (target_pos, target_store, is_lab) = transfer_target_store(r.target, target_id)?;
    let (cap, free) = if is_lab && resource != ResourceType::Energy {
        match lab_mineral(target_store) {
            Some((cur, _)) if cur != resource => (0, 0),
            _ => {
                let cap = LAB_MINERAL_CAPACITY;
                (cap, cap.saturating_sub(target_store.amount(resource)))
            }
        }
    } else {
        (target_store.capacity_for(resource).unwrap_or(0), target_store.free_for(resource))
    };
    if cap == 0 {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.near(actor_pos, target_pos) {
        return Err(ErrorCode::NotInRange);
    }
    check_transfer_quantities(actor_store.amount(resource), free, amount)
}

fn check_transfer_quantities(held: u32, free: u32, amount: Option<u32>) -> Result<(), ErrorCode> {
    if held == 0 {
        return Err(ErrorCode::NotEnough);
    }
    if free == 0 {
        return Err(ErrorCode::Full);
    }
    let qty = amount.filter(|&a| a > 0).unwrap_or_else(|| held.min(free));
    if held < qty {
        return Err(ErrorCode::NotEnough);
    }
    if qty > free {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn transfer_target_store(
    room: &RoomState,
    target_id: ObjId,
) -> Result<(Pos, &Store, bool), ErrorCode> {
    if let Some(c) = room.creep(target_id) {
        if c.spawning {
            return Err(ErrorCode::InvalidTarget);
        }
        return Ok((c.pos, &c.store, false));
    }
    if let Some(pc) = room.power_creep(target_id) {
        return Ok((pc.pos, &pc.store, false));
    }
    if let Some(s) = room.structure(target_id) {
        return Ok((s.pos, &s.store, s.structure_type() == StructureType::Lab));
    }
    Err(ErrorCode::InvalidTarget)
}

#[allow(clippy::too_many_arguments)]
fn validate_withdraw_actor(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    actor_pos: Pos,
    actor_store: &Store,
    target_id: ObjId,
    resource: ResourceType,
    amount: Option<u32>,
) -> Result<(), ErrorCode> {
    if resource.is_intershard() {
        return Err(ErrorCode::InvalidArgs);
    }
    let target = withdraw_target(r.target, time, target_id)?;
    // Official game/creeps.js:525 checks `target.my === false` synchronously, while
    // processor/intents/creeps/withdraw.js:25 blocks ownerless containers/tombstones/ruins too.
    let hostile = target.owner.is_some_and(|o| o != user);
    if hostile && r.target.has_hostile_closed_rampart(target.pos, user) {
        return Err(ErrorCode::NotOwner);
    }
    if r.actor.safe_mode_owner(time).is_some_and(|o| o != user) {
        return Err(ErrorCode::NotOwner);
    }
    if target.non_withdrawable {
        return Err(ErrorCode::InvalidTarget);
    }
    let held = target.store.amount(resource);
    let has_cap = target.store.capacity_for(resource).is_some();
    if !target.is_tombstone && !has_cap && held == 0 {
        return Err(ErrorCode::InvalidTarget);
    }
    if !r.near(actor_pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    check_withdraw_quantities(actor_store.free_for(resource), held, amount)
}

fn check_withdraw_quantities(empty: u32, held: u32, amount: Option<u32>) -> Result<(), ErrorCode> {
    if empty == 0 {
        return Err(ErrorCode::Full);
    }
    let qty = amount.filter(|&a| a > 0).unwrap_or_else(|| empty.min(held));
    if qty > empty {
        return Err(ErrorCode::Full);
    }
    if qty == 0 || held < qty {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

struct WithdrawTarget<'a> {
    pos: Pos,
    owner: Option<UserId>,
    store: &'a Store,
    is_tombstone: bool,
    non_withdrawable: bool,
}

fn structure_has_store(stype: StructureType) -> bool {
    matches!(
        stype,
        StructureType::Spawn
            | StructureType::Extension
            | StructureType::Link
            | StructureType::Storage
            | StructureType::Tower
            | StructureType::PowerBank
            | StructureType::PowerSpawn
            | StructureType::Lab
            | StructureType::Terminal
            | StructureType::Container
            | StructureType::Nuker
            | StructureType::Factory
    )
}

fn withdraw_target<'a>(
    room: &'a RoomState,
    time: u32,
    target_id: ObjId,
) -> Result<WithdrawTarget<'a>, ErrorCode> {
    if let Some(s) = room.structure(target_id) {
        if !structure_has_store(s.structure_type()) {
            return Err(ErrorCode::InvalidTarget);
        }
        if is_disrupted_terminal(room, s, time) {
            return Err(ErrorCode::InvalidTarget);
        }
        return Ok(WithdrawTarget {
            pos: s.pos,
            owner: s.owner,
            store: &s.store,
            is_tombstone: false,
            non_withdrawable: matches!(
                s.structure_type(),
                StructureType::Nuker | StructureType::PowerBank
            ),
        });
    }
    if let Some(t) = room.tombstone(target_id) {
        return Ok(WithdrawTarget {
            pos: t.pos,
            owner: None,
            store: &t.store,
            is_tombstone: true,
            non_withdrawable: false,
        });
    }
    if let Some(r) = room.ruin(target_id) {
        return Ok(WithdrawTarget {
            pos: r.pos,
            owner: None,
            store: &r.store,
            is_tombstone: false,
            non_withdrawable: false,
        });
    }
    Err(ErrorCode::InvalidTarget)
}

fn validate_spawn_action(
    room: &RoomState,
    visible: Option<&dyn VisibleRooms>,
    time: u32,
    user: UserId,
    spawn: &Structure,
    action: &SpawnAction,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    let StructureData::Spawn { spawning, .. } = &spawn.data else {
        return Err(ErrorCode::InvalidTarget);
    };
    match action {
        SpawnAction::CancelSpawning => {
            if spawn.owner != Some(user) {
                return Err(ErrorCode::NotOwner);
            }
            if spawning.is_none() {
                return Err(ErrorCode::InvalidTarget);
            }
            Ok(())
        }
        SpawnAction::SetDirections(dirs) => {
            if spawn.owner != Some(user) {
                return Err(ErrorCode::NotOwner);
            }
            if spawning.is_none() {
                return Err(ErrorCode::InvalidTarget);
            }
            if dirs.is_empty() {
                return Err(ErrorCode::InvalidArgs);
            }
            Ok(())
        }
        SpawnAction::RenewCreep(tid) => {
            let reach = Reach::new(room, Some(*tid), visible);
            validate_spawn_renew(reach, time, user, spawn, spawning.is_some(), *tid)
        }
        SpawnAction::RecycleCreep(tid) => {
            let reach = Reach::new(room, Some(*tid), visible);
            validate_spawn_recycle(reach, user, spawn, *tid)
        }
        SpawnAction::SpawnCreep { name, body, directions, energy_structures } => {
            validate_spawn_creep(
                room,
                user,
                spawn,
                spawning.is_some(),
                name,
                body,
                directions.as_deref(),
                energy_structures.as_deref(),
                ctx,
            )
        }
    }
}

fn validate_spawn_renew(
    reach: Reach<'_>,
    time: u32,
    user: UserId,
    spawn: &Structure,
    is_busy: bool,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if is_busy {
        return Err(ErrorCode::Busy);
    }
    let target = reach.target.creep(target_id).ok_or(ErrorCode::InvalidTarget)?;
    let body_types: Vec<BodyPartType> = target.body.iter().map(|p| p.kind).collect();
    if target.spawning || body_types.contains(&BodyPartType::Claim) {
        return Err(ErrorCode::InvalidTarget);
    }
    if spawn.owner != Some(user) || target.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if spawn.off {
        return Err(ErrorCode::RclNotEnough);
    }
    if !reach.near(spawn.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if reach.actor.energy_available(user) < renew_creep_cost(&body_types) {
        return Err(ErrorCode::NotEnough);
    }
    let ttl = target.age_time.map_or(0, |a| a.saturating_sub(time));
    if ttl.saturating_add(renew_creep_effect(body_types.len())) > CREEP_LIFE_TIME {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_spawn_recycle(
    reach: Reach<'_>,
    user: UserId,
    spawn: &Structure,
    target_id: ObjId,
) -> Result<(), ErrorCode> {
    if spawn.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    let target = reach.target.creep(target_id).ok_or(ErrorCode::InvalidTarget)?;
    if target.spawning {
        return Err(ErrorCode::InvalidTarget);
    }
    if spawn.off {
        return Err(ErrorCode::RclNotEnough);
    }
    if target.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if !reach.near(spawn.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_spawn_creep(
    room: &RoomState,
    user: UserId,
    spawn: &Structure,
    is_busy: bool,
    name: &str,
    body: &[BodyPartType],
    directions: Option<&[overtick_types::Direction]>,
    energy_structures: Option<&[ObjId]>,
    ctx: &IntentValidationCtx,
) -> Result<(), ErrorCode> {
    if name.is_empty() || name.encode_utf16().count() > 100 {
        return Err(ErrorCode::InvalidArgs);
    }
    if ctx.is_name_taken(room, user, name) {
        return Err(ErrorCode::NameExists);
    }
    if directions.is_some_and(<[_]>::is_empty) {
        return Err(ErrorCode::InvalidArgs);
    }
    // Official `game/structures.js:1103-1122` checks `!my` -> `spawning` -> `off` before `body`.
    if spawn.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if is_busy {
        return Err(ErrorCode::Busy);
    }
    if spawn.off {
        return Err(ErrorCode::RclNotEnough);
    }
    if body.is_empty() || body.len() > MAX_CREEP_SIZE {
        return Err(ErrorCode::InvalidArgs);
    }
    let available = match energy_structures {
        None => room.energy_available(user),
        Some(list) => energy_structures_available(room, list),
    };
    if available < body_cost(body) {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

/// Official `calcEnergyAvailable` counts whoever's spawns and extensions; only the processor
/// then keeps the spawn owner's.
fn energy_structures_available(room: &RoomState, ids: &[ObjId]) -> u32 {
    let ids: BTreeSet<_> = ids.iter().collect();
    let holds_energy = |s: &&Structure| {
        !s.off && matches!(s.structure_type(), StructureType::Spawn | StructureType::Extension)
    };
    let listed = room.structures.iter().filter(holds_energy).filter(|s| ids.contains(&s.id));
    listed.map(|s| s.store.amount(ResourceType::Energy)).sum()
}

/// Per-tick global intent validation context (mirrors `game/market.js` & `game/power-creeps.js`).
#[derive(Debug, Default)]
pub struct GlobalValidationCtx {
    orders_created: std::collections::BTreeMap<UserId, usize>,
    deals_queued: std::collections::BTreeMap<UserId, usize>,
    flags_created: BTreeSet<(UserId, String)>,
    unnamed_flags_created: std::collections::BTreeMap<UserId, usize>,
}

impl GlobalValidationCtx {
    #[must_use]
    pub fn created_flag(&self, user: UserId, name: &str) -> bool {
        self.flags_created.contains(&(user, name.to_owned()))
    }

    pub fn record(&mut self, user: UserId, intent: &GlobalIntent) {
        match intent {
            GlobalIntent::Market(MarketAction::CreateOrder { .. }) => {
                *self.orders_created.entry(user).or_default() += 1;
            }
            GlobalIntent::Market(MarketAction::Deal { .. }) => {
                *self.deals_queued.entry(user).or_default() += 1;
            }
            GlobalIntent::Flag(FlagAction::Create { name, .. }) => {
                if let Some(n) = name {
                    self.flags_created.insert((user, n.to_string()));
                } else {
                    *self.unnamed_flags_created.entry(user).or_default() += 1;
                }
            }
            _ => {}
        }
    }
}

/// What global-intent validation reads about the submitting user's world.
#[derive(Debug)]
pub struct GlobalView<'a, R> {
    pub time: u32,
    pub user: UserId,
    pub account: Option<&'a overtick_types::UserState>,
    pub room_in: R,
    pub orders: Vec<&'a overtick_types::MarketOrder>,
    pub power_creeps: Vec<&'a PowerCreepAccount>,
    pub flags: Vec<&'a Flag>,
    pub terminal_network: Option<&'a TerminalNetwork>,
}

pub fn validate_global_intent_snapshot(
    snapshot: &overtick_types::TickSnapshot,
    intent: &GlobalIntent,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    let view = GlobalView {
        time: snapshot.time,
        user: snapshot.user,
        account: snapshot.user_state.as_ref(),
        room_in: |room_name| snapshot.rooms.get(&room_name),
        orders: snapshot.orders.iter().collect(),
        power_creeps: snapshot.power_creeps.iter().collect(),
        flags: snapshot.flags.iter().collect(),
        terminal_network: snapshot.terminal_network.as_ref(),
    };
    validate_global_intent_view(&view, intent, ctx)
}

pub fn validate_global_intent_view<'a>(
    view: &GlobalView<'a, impl Fn(RoomName) -> Option<&'a RoomState>>,
    intent: &GlobalIntent,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    let GlobalView { time, user, account, room_in, orders, power_creeps, flags, terminal_network } =
        view;
    let terminal_in = |room_name: RoomName| {
        room_in(room_name)?
            .structures
            .iter()
            .find(|s| s.structure_type() == StructureType::Terminal)
    };
    match intent {
        GlobalIntent::Market(action) => validate_market_global_action(
            *time,
            *user,
            account.map_or(0, |u| u.credits_milli),
            account.map(|u| &u.resources),
            &terminal_in,
            orders,
            *terminal_network,
            action,
            ctx,
        ),
        GlobalIntent::PowerCreep(action) => validate_power_creep_global_action(
            *time,
            *user,
            account.map_or(0, |u| u.power),
            room_in,
            power_creeps,
            action,
        ),
        GlobalIntent::Flag(FlagAction::Create { room, .. }) if room_in(*room).is_none() => {
            Err(ErrorCode::NotFound)
        }
        GlobalIntent::Flag(action) => validate_flag_global_action(*user, flags, action, ctx),
    }
}

fn validate_flag_global_action(
    user: UserId,
    flags: &[&Flag],
    action: &FlagAction,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    match action {
        FlagAction::Create { name, .. } => {
            let existing = flags.iter().filter(|f| f.owner == user).count();
            let pending = ctx.flags_created.iter().filter(|(u, _)| *u == user).count()
                + ctx.unnamed_flags_created.get(&user).copied().unwrap_or(0);
            if existing + pending >= FLAGS_LIMIT {
                return Err(ErrorCode::Full);
            }
            if let Some(n) = name {
                let dup = flags.iter().any(|f| f.owner == user && f.name == *n)
                    || ctx.flags_created.contains(&(user, n.to_string()));
                if dup {
                    return Err(ErrorCode::NameExists);
                }
                if n.is_empty() || n.encode_utf16().count() > FLAG_NAME_MAX_LEN {
                    return Err(ErrorCode::InvalidArgs);
                }
            }
            Ok(())
        }
        FlagAction::Remove { name }
        | FlagAction::SetPosition { name, .. }
        | FlagAction::SetColor { name, .. } => {
            let exists = flags.iter().any(|f| f.owner == user && f.name == *name)
                || ctx.flags_created.contains(&(user, name.to_string()));
            if exists { Ok(()) } else { Err(ErrorCode::NotFound) }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_market_global_action<'a>(
    time: u32,
    user: UserId,
    credits_milli: u64,
    user_resources: Option<&BTreeMap<ResourceType, u32>>,
    terminal_in: &impl Fn(RoomName) -> Option<&'a Structure>,
    orders: &[&overtick_types::MarketOrder],
    terminal_network: Option<&TerminalNetwork>,
    action: &MarketAction,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    match *action {
        MarketAction::CreateOrder {
            resource_type, price_milli, total_amount, room_name, ..
        } => validate_create_order(
            user,
            credits_milli,
            terminal_in,
            orders,
            resource_type,
            price_milli,
            total_amount,
            room_name,
            ctx,
        ),
        MarketAction::CancelOrder(order_id) => {
            let owned = orders.iter().any(|o| o.id == order_id && o.user == Some(user));
            if owned { Ok(()) } else { Err(ErrorCode::InvalidArgs) }
        }
        MarketAction::ChangeOrderPrice { order_id, new_price_milli } => {
            validate_change_order_price(user, credits_milli, orders, order_id, new_price_milli)
        }
        MarketAction::ExtendOrder { order_id, add_amount } => {
            validate_extend_order(user, credits_milli, orders, order_id, add_amount)
        }
        MarketAction::Deal { order_id, amount, target_room } => validate_market_deal(
            time,
            user,
            credits_milli,
            user_resources,
            terminal_in,
            orders,
            terminal_network,
            order_id,
            amount,
            target_room,
            ctx,
        ),
    }
}

fn free_power_levels(user: UserId, user_power: u64, pcs: &[&PowerCreepAccount]) -> i64 {
    let used: u32 = pcs.iter().filter(|p| p.owner == user).map(|p| 1 + u32::from(p.level)).sum();
    i64::from(power_level(user_power)) - i64::from(used)
}

fn validate_power_creep_global_action<'a>(
    time: u32,
    user: UserId,
    user_power: u64,
    room_in: &impl Fn(RoomName) -> Option<&'a RoomState>,
    pcs: &[&PowerCreepAccount],
    action: &PowerCreepGlobalAction,
) -> Result<(), ErrorCode> {
    match action {
        PowerCreepGlobalAction::Create { name, .. } => {
            if name.is_empty() || name.encode_utf16().count() > 100 {
                return Err(ErrorCode::InvalidArgs);
            }
            if free_power_levels(user, user_power, pcs) <= 0 {
                return Err(ErrorCode::NotEnough);
            }
            if pcs.iter().any(|p| p.owner == user && p.name == *name) {
                return Err(ErrorCode::NameExists);
            }
            Ok(())
        }
        PowerCreepGlobalAction::Upgrade { id, power } => {
            validate_pc_upgrade(user, user_power, pcs, *id, *power)
        }
        PowerCreepGlobalAction::Spawn { name, power_spawn_id, room } => {
            validate_pc_spawn(time, user, room_in, pcs, name, *power_spawn_id, *room)
        }
        PowerCreepGlobalAction::Suicide(id) => {
            let pc = pcs.iter().find(|p| p.id == *id).ok_or(ErrorCode::InvalidTarget)?;
            if pc.room.is_none() {
                return Err(ErrorCode::Busy);
            }
            if pc.owner != user {
                return Err(ErrorCode::NotOwner);
            }
            Ok(())
        }
        PowerCreepGlobalAction::Delete { id } | PowerCreepGlobalAction::CancelDelete { id } => {
            let pc = pcs.iter().find(|p| p.id == *id).ok_or(ErrorCode::InvalidTarget)?;
            if pc.room.is_some() {
                return Err(ErrorCode::Busy);
            }
            if pc.owner != user {
                return Err(ErrorCode::NotOwner);
            }
            Ok(())
        }
        PowerCreepGlobalAction::Rename { id, name } => validate_pc_rename(user, pcs, *id, name),
    }
}

fn validate_pc_upgrade(
    user: UserId,
    user_power: u64,
    pcs: &[&PowerCreepAccount],
    id: ObjId,
    power: PowerId,
) -> Result<(), ErrorCode> {
    let pc = pcs.iter().find(|p| p.id == id).ok_or(ErrorCode::InvalidTarget)?;
    if pc.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if free_power_levels(user, user_power, pcs) <= 0 {
        return Err(ErrorCode::NotEnough);
    }
    if pc.level >= POWER_CREEP_MAX_LEVEL {
        return Err(ErrorCode::Full);
    }
    let info = power.info();
    if info.class != pc.class {
        return Err(ErrorCode::InvalidArgs);
    }
    let cur_lvl = pc.powers.get(&power).map_or(0, |s| s.level);
    if cur_lvl >= 5 || pc.level < info.level[usize::from(cur_lvl)] {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_pc_spawn<'a>(
    time: u32,
    user: UserId,
    room_in: &impl Fn(RoomName) -> Option<&'a RoomState>,
    pcs: &[&PowerCreepAccount],
    name: &str,
    power_spawn_id: ObjId,
    room_name: RoomName,
) -> Result<(), ErrorCode> {
    let pc = pcs.iter().find(|p| p.owner == user && p.name == name).ok_or(ErrorCode::NotOwner)?;
    if pc.room.is_some() {
        return Err(ErrorCode::Busy);
    }
    let room = room_in(room_name).ok_or(ErrorCode::InvalidTarget)?;
    let ps = room.structure(power_spawn_id).ok_or(ErrorCode::InvalidTarget)?;
    if ps.structure_type() != StructureType::PowerSpawn {
        return Err(ErrorCode::InvalidTarget);
    }
    if ps.owner != Some(user) {
        return Err(ErrorCode::NotOwner);
    }
    if !room.is_structure_active(ps) {
        return Err(ErrorCode::RclNotEnough);
    }
    if pc.spawn_cooldown_time.is_none_or(|cd| cd > time) {
        return Err(ErrorCode::Tired);
    }
    Ok(())
}

fn validate_pc_rename(
    user: UserId,
    pcs: &[&PowerCreepAccount],
    id: ObjId,
    name: &str,
) -> Result<(), ErrorCode> {
    let pc = pcs.iter().find(|p| p.id == id).ok_or(ErrorCode::InvalidTarget)?;
    if pc.room.is_some() {
        return Err(ErrorCode::Busy);
    }
    if pc.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    if name.is_empty() || name.encode_utf16().count() > 100 {
        return Err(ErrorCode::InvalidArgs);
    }
    if pcs.iter().any(|p| p.owner == user && p.name == name) {
        return Err(ErrorCode::NameExists);
    }
    Ok(())
}

fn validate_power_creep_action(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    pc: &PowerCreep,
    action: &PowerCreepAction,
) -> Result<(), ErrorCode> {
    if pc.owner != user {
        return Err(ErrorCode::NotOwner);
    }
    match action {
        PowerCreepAction::Move(_) | PowerCreepAction::Say { .. } => Ok(()),
        PowerCreepAction::MoveToCreep(tid) => {
            let tpos = r.target.creep(*tid).map(|c| c.pos).ok_or(ErrorCode::InvalidArgs)?;
            if !r.near(pc.pos, tpos) {
                return Err(ErrorCode::NotInRange);
            }
            Ok(())
        }
        PowerCreepAction::EnableRoom(ctrl_id) => {
            validate_pc_enable_room(r, time, user, pc, *ctrl_id)
        }
        PowerCreepAction::Renew(target_id) => validate_pc_renew(r, pc, *target_id),
        PowerCreepAction::UsePower { power, target } => {
            validate_pc_use_power(r, time, user, pc, *power, *target)
        }
        PowerCreepAction::Drop { resource, amount } => {
            if resource.is_intershard() {
                return Err(ErrorCode::InvalidArgs);
            }
            let held = pc.store.amount(*resource);
            if held == 0 || amount.is_some_and(|a| a > held) {
                return Err(ErrorCode::NotEnough);
            }
            Ok(())
        }
        PowerCreepAction::Pickup(tid) => validate_pc_pickup(r, pc, *tid),
        PowerCreepAction::Transfer { target, resource, amount } => {
            if resource.is_intershard() {
                return Err(ErrorCode::InvalidArgs);
            }
            validate_transfer_actor(r, pc.pos, &pc.store, *target, *resource, *amount)
        }
        PowerCreepAction::Withdraw { target, resource, amount } => {
            if resource.is_intershard() {
                return Err(ErrorCode::InvalidArgs);
            }
            validate_withdraw_actor(r, time, user, pc.pos, &pc.store, *target, *resource, *amount)
        }
    }
}

fn validate_pc_enable_room(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    pc: &PowerCreep,
    ctrl_id: ObjId,
) -> Result<(), ErrorCode> {
    let target = r.target.structure(ctrl_id).ok_or(ErrorCode::InvalidTarget)?;
    if !r.near(pc.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    if target.structure_type() != StructureType::Controller
        || r.target.safe_mode_owner(time).is_some_and(|o| o != user)
    {
        return Err(ErrorCode::InvalidTarget);
    }
    Ok(())
}

fn validate_pc_pickup(r: Reach<'_>, pc: &PowerCreep, tid: ObjId) -> Result<(), ErrorCode> {
    let pile = r.target.dropped_resource(tid).ok_or(ErrorCode::InvalidTarget)?;
    if pc.store.free_for(pile.resource_type) == 0 {
        return Err(ErrorCode::Full);
    }
    if !r.near(pc.pos, pile.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_pc_renew(r: Reach<'_>, pc: &PowerCreep, target_id: ObjId) -> Result<(), ErrorCode> {
    let target = r.target.structure(target_id).ok_or(ErrorCode::InvalidTarget)?;
    match target.structure_type() {
        StructureType::PowerBank => {}
        StructureType::PowerSpawn => {
            if !r.target.is_structure_active(target) {
                return Err(ErrorCode::RclNotEnough);
            }
        }
        _ => return Err(ErrorCode::InvalidTarget),
    }
    if !r.near(pc.pos, target.pos) {
        return Err(ErrorCode::NotInRange);
    }
    Ok(())
}

fn validate_pc_use_power(
    r: Reach<'_>,
    time: u32,
    user: UserId,
    pc: &PowerCreep,
    power: PowerId,
    target: Option<ObjId>,
) -> Result<(), ErrorCode> {
    let room = r.actor;
    if room.controller().is_some()
        && (!room.power_enabled || room.safe_mode_owner(time).is_some_and(|o| o != user))
    {
        return Err(ErrorCode::InvalidArgs);
    }
    let state = pc.powers.get(&power).filter(|s| s.level > 0).ok_or(ErrorCode::NoBodypart)?;
    if state.cooldown_time > time {
        return Err(ErrorCode::Tired);
    }
    let info = power.info();
    if pc.store.amount(ResourceType::Ops) < info.ops_for(state.level) {
        return Err(ErrorCode::NotEnough);
    }
    if let Some(max_range) = info.range {
        let tid = target.ok_or(ErrorCode::InvalidTarget)?;
        let tpos = any_room_object_pos(r.target, tid).ok_or(ErrorCode::InvalidTarget)?;
        if !r.in_range(pc.pos, tpos, max_range) {
            return Err(ErrorCode::NotInRange);
        }
        if power_target_pos(room, tid).is_some()
            && has_stronger_power_effect(room, tid, power, state.level, time)
        {
            return Err(ErrorCode::Full);
        }
    }
    Ok(())
}

fn any_room_object_pos(room: &RoomState, id: ObjId) -> Option<Pos> {
    room_objects(room).find(|&(object, _)| object == id).map(|(_, pos)| pos)
}

fn room_objects(room: &RoomState) -> impl Iterator<Item = (ObjId, Pos)> {
    let structures = room.structures.iter().map(|s| (s.id, s.pos));
    structures
        .chain(room.sources.iter().map(|s| (s.id, s.pos)))
        .chain(room.minerals.iter().map(|m| (m.id, m.pos)))
        .chain(room.creeps.iter().map(|c| (c.id, c.pos)))
        .chain(room.power_creeps.iter().map(|p| (p.id, p.pos)))
        .chain(room.deposits.iter().map(|d| (d.id, d.pos)))
        .chain(room.tombstones.iter().map(|t| (t.id, t.pos)))
        .chain(room.ruins.iter().map(|r| (r.id, r.pos)))
        .chain(room.resources.iter().map(|r| (r.id, r.pos)))
        .chain(room.sites.iter().map(|s| (s.id, s.pos)))
        .chain(room.nukes.iter().map(|n| (n.id, n.pos)))
}

#[allow(clippy::too_many_arguments)]
fn validate_create_order<'a>(
    user: UserId,
    credits_milli: u64,
    terminal_in: &impl Fn(RoomName) -> Option<&'a Structure>,
    orders: &[&overtick_types::MarketOrder],
    resource_type: ResourceType,
    price_milli: u64,
    total_amount: u32,
    room_name: Option<RoomName>,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    // A total of 0 stands for an official negative one: accepted, counted, then ignored.
    if price_milli == 0 {
        return Err(ErrorCode::InvalidArgs);
    }
    if market_fee_milli(price_milli, total_amount) > credits_milli {
        return Err(ErrorCode::NotEnough);
    }
    if !resource_type.is_intershard() {
        let Some(rn) = room_name else {
            return Err(ErrorCode::NotOwner);
        };
        if terminal_in(rn).and_then(|t| t.owner) != Some(user) {
            return Err(ErrorCode::NotOwner);
        }
    }
    let existing = orders.iter().filter(|o| o.user == Some(user)).count();
    let created = ctx.orders_created.get(&user).copied().unwrap_or(0);
    if existing + created >= MARKET_MAX_ORDERS {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

fn validate_change_order_price(
    user: UserId,
    credits_milli: u64,
    orders: &[&overtick_types::MarketOrder],
    order_id: ObjId,
    new_price_milli: u64,
) -> Result<(), ErrorCode> {
    let Some(order) = orders.iter().find(|o| o.id == order_id && o.user == Some(user)) else {
        return Err(ErrorCode::InvalidArgs);
    };
    if new_price_milli == 0 {
        return Err(ErrorCode::InvalidArgs);
    }
    if new_price_milli > order.price_milli
        && market_fee_milli(new_price_milli - order.price_milli, order.remaining_amount)
            > credits_milli
    {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

fn validate_extend_order(
    user: UserId,
    credits_milli: u64,
    orders: &[&overtick_types::MarketOrder],
    order_id: ObjId,
    add_amount: u32,
) -> Result<(), ErrorCode> {
    let Some(order) = orders.iter().find(|o| o.id == order_id && o.user == Some(user)) else {
        return Err(ErrorCode::InvalidArgs);
    };
    if add_amount == 0 {
        return Err(ErrorCode::InvalidArgs);
    }
    if market_fee_milli(order.price_milli, add_amount) > credits_milli {
        return Err(ErrorCode::NotEnough);
    }
    Ok(())
}

fn validate_intershard_deal(
    user: UserId,
    credits_milli: u64,
    user_resources: Option<&BTreeMap<ResourceType, u32>>,
    order: &overtick_types::MarketOrder,
    amount: u32,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    match order.order_type {
        OrderType::Buy => {
            let held =
                user_resources.and_then(|m| m.get(&order.resource_type).copied()).unwrap_or(0);
            if held < amount {
                return Err(ErrorCode::NotEnough);
            }
        }
        OrderType::Sell => {
            if credits_milli < u64::from(amount).saturating_mul(order.price_milli) {
                return Err(ErrorCode::NotEnough);
            }
        }
    }
    if ctx.deals_queued.get(&user).copied().unwrap_or(0) >= MARKET_MAX_DEALS_PER_TICK {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_market_deal<'a>(
    time: u32,
    user: UserId,
    credits_milli: u64,
    user_resources: Option<&BTreeMap<ResourceType, u32>>,
    terminal_in: &impl Fn(RoomName) -> Option<&'a Structure>,
    orders: &[&overtick_types::MarketOrder],
    terminal_network: Option<&TerminalNetwork>,
    order_id: ObjId,
    amount: u32,
    target_room: Option<RoomName>,
    ctx: &GlobalValidationCtx,
) -> Result<(), ErrorCode> {
    let Some(order) = orders.iter().find(|o| o.id == order_id && o.active) else {
        return Err(ErrorCode::InvalidArgs);
    };
    if amount == 0 {
        return Err(ErrorCode::InvalidArgs);
    }
    if order.resource_type.is_intershard() {
        return validate_intershard_deal(user, credits_milli, user_resources, order, amount, ctx);
    }
    let Some(target_room) = target_room else {
        return Err(ErrorCode::InvalidArgs);
    };
    let Some(order_room) = order.room_name else {
        return Err(ErrorCode::InvalidArgs);
    };
    let Some(term) = terminal_in(target_room).filter(|t| t.owner == Some(user)) else {
        return Err(ErrorCode::NotOwner);
    };
    // Official `@screeps/engine` `Game.market.deal` validates against undiscounted cost;
    // `PWR_OPERATE_TERMINAL` discount applies only during execution.
    let transfer_cost = terminal_energy_cost(amount, target_room.distance_to(order_room));
    if term.store.amount(ResourceType::Energy) < transfer_cost {
        return Err(ErrorCode::NotEnough);
    }
    if terminal_cooldown_time(term) > time {
        return Err(ErrorCode::Tired);
    }
    check_deal_balances(credits_milli, term, order, amount, transfer_cost)?;
    if ctx.deals_queued.get(&user).copied().unwrap_or(0) >= MARKET_MAX_DEALS_PER_TICK {
        return Err(ErrorCode::Full);
    }
    if terminal_network.is_some_and(|net| !net.is_connected(target_room, order_room)) {
        return Err(ErrorCode::NoPath);
    }
    Ok(())
}

fn check_deal_balances(
    credits_milli: u64,
    term: &Structure,
    order: &overtick_types::MarketOrder,
    amount: u32,
    transfer_cost: u32,
) -> Result<(), ErrorCode> {
    match order.order_type {
        OrderType::Buy => {
            let ok = if order.resource_type == ResourceType::Energy {
                term.store.amount(ResourceType::Energy) >= amount.saturating_add(transfer_cost)
            } else {
                term.store.amount(order.resource_type) >= amount
            };
            if !ok {
                return Err(ErrorCode::NotEnough);
            }
        }
        OrderType::Sell => {
            if credits_milli < u64::from(amount).saturating_mul(order.price_milli) {
                return Err(ErrorCode::NotEnough);
            }
        }
    }
    Ok(())
}
