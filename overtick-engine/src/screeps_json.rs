use std::collections::{BTreeMap, BTreeSet};

use overtick_types::{
    AttackType, BodyPart, BodyPartType, Color, ConstructionSite, ControllerSign, Creep, Deposit,
    DroppedResource, Effect, EffectId, EventKind, Flag, HealType, MarketOrder, Mineral, Nuke,
    ObjId, OrderType, Pos, PowerClass, PowerCreep, PowerCreepAccount, PowerCreepTombstone, PowerId,
    PowerState, Reservation, ResourceType, RoomName, RoomStatusKind, Ruin, Say, Source,
    SpawningCreep, Store, StoreCapacity, Structure, StructureData, StructureType, Terrain,
    Tombstone, UserId,
    constants::{
        BODYPART_HITS, CARRY_CAPACITY, CONTAINER_CAPACITY, CONTAINER_HITS, DEPOSIT_DECAY_TIME,
        EXTENSION_ENERGY_CAPACITY, EXTENSION_HITS, EXTRACTOR_HITS, FACTORY_CAPACITY, FACTORY_HITS,
        INVADER_CORE_HITS, LAB_ENERGY_CAPACITY, LAB_HITS, LINK_CAPACITY, LINK_HITS,
        NOMINAL_TICK_MS, NUKE_LAND_TIME, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, NUKER_HITS,
        OBSERVER_HITS, POWER_BANK_DECAY, POWER_BANK_HITS, POWER_CREEP_CARRY, POWER_CREEP_HITS,
        POWER_CREEP_LIFE_TIME, POWER_SPAWN_ENERGY_CAPACITY, POWER_SPAWN_HITS,
        POWER_SPAWN_POWER_CAPACITY, RAMPART_HITS, RAMPART_HITS_MAX, ROAD_HITS, RUIN_DECAY,
        SOURCE_ENERGY_CAPACITY, SPAWN_ENERGY_CAPACITY, SPAWN_HITS, STORAGE_CAPACITY, STORAGE_HITS,
        TERMINAL_CAPACITY, TERMINAL_HITS, TERMINAL_NODE_HITS, TOMBSTONE_DECAY_POWER_CREEP,
        TOWER_CAPACITY, TOWER_HITS, WALL_HITS, WALL_HITS_MAX, tombstone_decay_time,
    },
    power::{POWER_CREEP_DELETE_COOLDOWN_TICKS, POWER_CREEP_SPAWN_COOLDOWN_TICKS},
};
use simd_json::{OwnedValue as Value, StaticNode, owned::Object, prelude::*};
use smallvec::SmallVec;
use thiserror::Error;

use crate::{
    LoggedActionKind,
    processor::terminal_nodes::rebuild_terminal_network,
    state::{RoomIdGen, RoomState, World, imported_id},
    worldgen::mix64,
};

/// The official `actionLog` key and value of a logged action.
#[must_use]
pub fn action_log_entry(kind: &LoggedActionKind) -> (&'static str, Value) {
    let xy = |p: Pos| {
        let mut o = Object::new();
        o.insert("x".into(), Value::from(p.x()));
        o.insert("y".into(), Value::from(p.y()));
        o
    };
    let pair = |a: Pos, b: Pos| {
        let mut o = Object::new();
        for (k, v) in [("x1", a.x()), ("y1", a.y()), ("x2", b.x()), ("y2", b.y())] {
            o.insert(k.into(), Value::from(v));
        }
        Value::from(o)
    };
    match *kind {
        LoggedActionKind::RunReaction { lab1, lab2 } => ("runReaction", pair(lab1, lab2)),
        LoggedActionKind::ReverseReaction { lab1, lab2 } => ("reverseReaction", pair(lab1, lab2)),
        LoggedActionKind::Produce { pos, resource } => {
            let mut o = xy(pos);
            let name = simd_json::serde::to_owned_value(resource).unwrap_or_default();
            o.insert("resourceType".into(), name);
            ("produce", Value::from(o))
        }
        LoggedActionKind::Spawned => ("spawned", Value::from(true)),
        LoggedActionKind::Healed { by } => ("healed", Value::from(xy(by))),
        LoggedActionKind::Attack { target } => ("attack", Value::from(xy(target))),
    }
}

/// The official `actionLog` key that an event sets on its actor, an object of type `actor`.
#[must_use]
pub fn event_action_log_key(kind: &EventKind, actor: &str) -> Option<&'static str> {
    Some(match kind {
        EventKind::Attack { attack_type, .. } => match attack_type {
            AttackType::Ranged if actor != "tower" => "rangedAttack",
            AttackType::RangedMass => "rangedMassAttack",
            AttackType::Melee | AttackType::Ranged | AttackType::Dismantle => "attack",
            AttackType::HitBack | AttackType::Nuke => return None,
        },
        EventKind::Heal { heal_type: HealType::Ranged, .. } if actor != "tower" => "rangedHeal",
        EventKind::Heal { .. } => "heal",
        EventKind::Repair { .. } => "repair",
        EventKind::Build { .. } => "build",
        EventKind::Harvest { .. } => "harvest",
        EventKind::UpgradeController { .. } => "upgradeController",
        EventKind::ReserveController { .. } => "reserveController",
        EventKind::AttackController if actor == "invaderCore" => "reserveController",
        EventKind::AttackController => "attack",
        EventKind::Power { .. } => "power",
        _ => return None,
    })
}

/// Result of importing a Screeps scenario/database JSON snapshot into a strongly-typed `World`.
#[derive(Debug, Clone)]
pub struct LoadedScreepsWorld {
    pub world: World,
    /// Deterministic mapping from raw Screeps JSON user IDs (e.g. `"2"`, `"3"`, `"6253e4..."`)
    /// to typed `UserId` values.
    pub user_ids: BTreeMap<String, UserId>,
    /// Deterministic, collision-free mapping from raw Screeps JSON object/order `_id` strings
    /// to typed `ObjId` values.
    pub object_ids: BTreeMap<String, ObjId>,
    /// Rooms marked closed in JSON or consisting entirely of solid wall tiles.
    pub closed_rooms: BTreeSet<RoomName>,
    pub raw_memory: Option<String>,
    pub segments: BTreeMap<u8, String>,
    /// Per-user `Memory` and segments, as an official `db.json` keeps them in `env`.
    pub user_memory: BTreeMap<UserId, String>,
    pub user_segments: BTreeMap<UserId, BTreeMap<u8, String>>,
}

#[derive(Debug, Error)]
pub enum WorldLoadError {
    #[error("invalid JSON: {0}")]
    Json(#[from] simd_json::Error),
    #[error("missing `rooms` array")]
    MissingRooms,
    #[error("room missing `name`")]
    MissingRoomName,
    #[error("invalid room name `{0}`")]
    InvalidRoomName(String),
    #[error("invalid terrain for `{room}`: {source}")]
    InvalidTerrain {
        room: String,
        #[source]
        source: overtick_types::TerrainParseError,
    },
}

/// Parses a Screeps scenario/DB JSON string into a `LoadedScreepsWorld`.
pub fn load_screeps_world_str(json_text: &str) -> Result<LoadedScreepsWorld, WorldLoadError> {
    let mut bytes = json_text.as_bytes().to_vec();
    let root = simd_json::to_owned_value(&mut bytes)?;
    load_screeps_world_json(&root)
}

/// Parses a Screeps scenario/DB `simd_json::OwnedValue` into a `LoadedScreepsWorld`.
///
/// Supports both compact scenario worlds (e.g. `rooms: [{name, terrain, objects}]`,
/// `users: {id: username}`, `marketOrders: [...]`) and full Screeps DB exports. A `timestamp`
/// (epoch ms) at the root says when the world was at its `time`, for dates stored in it, and
/// `tickMs` how long its ticks will take (`NOMINAL_TICK_MS` if left out).
pub fn load_screeps_world_json(root: &Value) -> Result<LoadedScreepsWorld, WorldLoadError> {
    let Some(collections) = loki_collections(root) else {
        let rooms = root.get("rooms").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let objects = rooms.iter().filter_map(|r| r.get("objects")?.as_array()).flatten();
        return load_scenario(root, storage_ranks(objects));
    };
    let objects = collections.get("rooms.objects").map_or(&[][..], |d| d.as_slice());
    let scenario = loki_to_scenario(root, &collections);
    let mut loaded = load_scenario(&scenario, storage_ranks(objects.iter()))?;
    let env = collections.get("env").and_then(|d| d.first()).and_then(|e| e.get("data"));
    for (key, value) in env.and_then(Value::as_object).into_iter().flatten() {
        let (kind, raw_user) = key.split_once(':').unwrap_or((key, ""));
        let Some(&user) = loaded.user_ids.get(raw_user) else {
            continue;
        };
        match (kind, value) {
            ("memory", Value::String(text)) => {
                loaded.user_memory.insert(user, text.to_string());
            }
            ("memorySegments", Value::Object(segments)) => {
                let parsed = segments.iter().filter_map(|(id, text)| {
                    Some((id.parse::<u8>().ok()?, text.as_str()?.to_owned()))
                });
                loaded.user_segments.insert(user, parsed.collect());
            }
            _ => {}
        }
    }
    Ok(loaded)
}

/// Each stored object's place in storage: the creation order of ids that do not carry one.
fn storage_ranks<'a>(objects: impl Iterator<Item = &'a Value>) -> BTreeMap<String, u32> {
    let ids = objects.filter_map(|o| o.get("_id")?.as_str());
    ids.zip(0..).map(|(id, rank)| (id.to_owned(), rank)).collect()
}

/// The `name -> data` collections of an official `@screeps/storage` LokiJS `db.json`.
fn loki_collections(root: &Value) -> Option<BTreeMap<&str, &Vec<Value>>> {
    let list = root.get("collections")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|c| Some((c.get("name")?.as_str()?, c.get("data")?.as_array()?)))
            .collect(),
    )
}

/// Reshapes `db.json` collections into the scenario document `load_scenario` reads.
fn loki_to_scenario(root: &Value, collections: &BTreeMap<&str, &Vec<Value>>) -> Value {
    let data = |name: &str| collections.get(name).map_or(&[][..], |d| d.as_slice());
    let mut terrain: BTreeMap<&str, &Value> = BTreeMap::new();
    for doc in data("rooms.terrain") {
        if let (Some(room), Some(t)) = (doc.get("room").and_then(Value::as_str), doc.get("terrain"))
        {
            terrain.insert(room, t);
        }
    }
    let mut objects: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for obj in data("rooms.objects") {
        if let Some(room) = obj.get("room").and_then(Value::as_str) {
            objects.entry(room).or_default().push(obj.clone());
        }
    }
    let mut rooms = Vec::new();
    let mut closed = Vec::new();
    for doc in data("rooms") {
        let Some(name) = doc.get("_id").and_then(Value::as_str) else {
            continue;
        };
        if doc.get("status").and_then(Value::as_str) == Some("out of borders") {
            closed.push(Value::from(name));
        }
        let mut room = simd_json::json!({
            "name": name,
            "terrain": terrain.get(name).map_or(Value::null(), |t| (*t).clone()),
            "objects": objects.remove(name).unwrap_or_default(),
        });
        for key in ["invaderGoal", "novice", "respawnArea", "openTime"] {
            if let Some(value) = doc.get(key) {
                let _ = room.insert(key, value.clone());
            }
        }
        rooms.push(room);
    }
    let time = data("env").first().and_then(|e| e.get("data")?.get("gameTime")).cloned();
    simd_json::json!({
        "time": time.unwrap_or_else(Value::null),
        "timestamp": root.get("timestamp").cloned().unwrap_or_else(Value::null),
        "tickMs": root.get("tickMs").cloned().unwrap_or_else(Value::null),
        "users": data("users").to_vec(),
        "rooms": rooms,
        "closed": closed,
        "marketOrders": data("market.orders").to_vec(),
        "userPowerCreeps": data("users.power_creeps").to_vec(),
        "flags": data("rooms.flags").to_vec(),
    })
}

fn load_scenario(
    root: &Value,
    ranks: BTreeMap<String, u32>,
) -> Result<LoadedScreepsWorld, WorldLoadError> {
    let time = root.get("time").and_then(json_u32).unwrap_or(0);
    let epoch_ms = root.get("timestamp").or_else(|| root.get("now")).and_then(json_u64);
    let tick_ms =
        root.get("tickMs").and_then(json_u64).filter(|&ms| ms > 0).unwrap_or(NOMINAL_TICK_MS);
    let saved = epoch_ms.map(|now_ms| WallClock { now_ms, tick_ms });
    let mut world = World::new(time);
    let mut mapper = UserMapper::new(ranks);
    load_users(root, &mut world, &mut mapper);

    let mut closed_rooms = load_closed_rooms(root);
    let rooms = root.get("rooms").and_then(Value::as_array).ok_or(WorldLoadError::MissingRooms)?;
    for room_doc in rooms {
        let (room, is_all_wall) = parse_room(room_doc, time, saved, &mut world, &mut mapper)?;
        if is_all_wall {
            closed_rooms.insert(room.name);
        }
        let name = room.name;
        world.rooms.insert(name, room.into());
        world.active_rooms.insert(name);
    }

    load_market_orders(root, time, &mut world, &mut mapper);
    load_power_creep_accounts(root, time, saved, &mut world, &mut mapper);
    load_flags(root, &mut world, &mut mapper);
    for &closed in &closed_rooms {
        world.set_room_status(closed, RoomStatusKind::Closed, None);
    }
    rebuild_terminal_network(&mut world);
    let of_now = RoomIdGen::global(1, time);
    let taken = mapper.used_obj_ids.iter().filter(|&&id| of_now.allocated_this_tick(id));
    let next = taken.map(|id| (id.raw() as u32).saturating_add(1)).max().unwrap_or(1);
    world.set_next_global_seq(next.max(world.next_global_seq()));

    let raw_memory = extract_raw_memory(root);
    let segments = extract_segments(root);

    Ok(LoadedScreepsWorld {
        world,
        user_ids: mapper.map,
        object_ids: mapper.obj_ids,
        closed_rooms,
        raw_memory,
        segments,
        user_memory: BTreeMap::new(),
        user_segments: BTreeMap::new(),
    })
}

struct UserMapper {
    map: BTreeMap<String, UserId>,
    next_id: u64,
    obj_ids: BTreeMap<String, ObjId>,
    used_obj_ids: BTreeSet<ObjId>,
    ranks: BTreeMap<String, u32>,
}

impl UserMapper {
    fn new(ranks: BTreeMap<String, u32>) -> Self {
        let mut map = BTreeMap::new();
        map.insert("2".to_owned(), UserId::INVADER);
        map.insert("3".to_owned(), UserId::SOURCE_KEEPER);
        Self { map, next_id: 10, obj_ids: BTreeMap::new(), used_obj_ids: BTreeSet::new(), ranks }
    }

    /// A 24-digit id is a MongoDB `ObjectId`, which sorts by creation as it stands; any other
    /// (private-server storage ids are random) sorts by its place in storage.
    fn import_obj_id(&mut self, raw: &str) -> ObjId {
        if raw.len() == 24
            && let Ok(id) = raw.parse()
        {
            return id;
        }
        let next = u32::try_from(self.ranks.len()).unwrap_or(u32::MAX);
        let rank = *self.ranks.entry(raw.to_owned()).or_insert(next);
        let low =
            u64::from_str_radix(raw, 16).unwrap_or_else(|_| hash_str_obj_id(raw).raw() as u64);
        imported_id(rank, low)
    }

    fn map_obj_id(&mut self, val: Option<&Value>, world: &mut World, time: u32) -> ObjId {
        if let Some(id) = self.optional_obj_id(val) {
            return id;
        }
        let mut id = world.alloc_global_id(time);
        while !self.used_obj_ids.insert(id) {
            id = world.alloc_global_id(time);
        }
        id
    }

    fn optional_obj_id(&mut self, val: Option<&Value>) -> Option<ObjId> {
        let raw = val.and_then(Value::as_str).filter(|s| !s.is_empty())?;
        if let Some(&id) = self.obj_ids.get(raw) {
            return Some(id);
        }
        let mut candidate = self.import_obj_id(raw);
        let mut salt = 0u64;
        while !self.used_obj_ids.insert(candidate) {
            salt += 1;
            candidate = hash_str_obj_id(&format!("{salt}:{}:{raw}", raw.len()));
        }
        self.obj_ids.insert(raw.to_owned(), candidate);
        Some(candidate)
    }

    fn map_id(&mut self, raw: &str) -> UserId {
        if let Some(&uid) = self.map.get(raw) {
            return uid;
        }
        let uid = UserId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.map.insert(raw.to_owned(), uid);
        uid
    }

    fn optional_id(&mut self, obj: &Value, key: &str) -> Option<UserId> {
        let raw = obj.get(key).and_then(Value::as_str)?;
        if raw.is_empty() {
            return None;
        }
        Some(self.map_id(raw))
    }
}

fn load_users(root: &Value, world: &mut World, mapper: &mut UserMapper) {
    for npc in UserId::NPCS {
        world.register_user(npc, npc.npc_username().unwrap_or_default());
    }
    let default_gcl = root.get("gcl").and_then(json_u64).unwrap_or(0);

    if let Some(obj) = root.get("users").and_then(Value::as_object) {
        load_users_map(obj, default_gcl, world, mapper);
    } else if let Some(arr) = root.get("users").and_then(Value::as_array) {
        load_users_array(arr, default_gcl, world, mapper);
    }
}

fn load_users_map(obj: &Object, default_gcl: u64, world: &mut World, mapper: &mut UserMapper) {
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    for raw_id in keys {
        let uid = mapper.map_id(raw_id);
        let username = obj.get(raw_id.as_str()).and_then(Value::as_str).unwrap_or(raw_id);
        world.register_user(uid, username);
        if default_gcl > 0
            && !uid.is_npc()
            && let Some(u) = world.users.get_mut(&uid)
        {
            u.gcl = default_gcl;
        }
    }
}

fn load_users_array(arr: &[Value], default_gcl: u64, world: &mut World, mapper: &mut UserMapper) {
    for entry in arr {
        let Some(raw_id) = entry.get("_id").and_then(Value::as_str) else {
            continue;
        };
        let uid = mapper.map_id(raw_id);
        let username = entry.get("username").and_then(Value::as_str).unwrap_or(raw_id);
        world.register_user(uid, username);
        let Some(u) = world.users.get_mut(&uid) else {
            continue;
        };
        u.gcl = entry.get("gcl").and_then(json_u64).unwrap_or(default_gcl);
        u.power = entry.get("power").and_then(json_u64).unwrap_or(0);
        // Official Screeps DB stores `users.money` in millicredits; compact JSON may use `credits`.
        if let Some(credits) = entry.get("credits").and_then(json_f64) {
            u.credits_milli = (credits.max(0.0) * 1000.0).round() as u64;
        } else if let Some(money) = entry.get("money").and_then(json_f64) {
            u.credits_milli = money.max(0.0).round() as u64;
        }
        if let Some(res_obj) = entry.get("resources").and_then(Value::as_object) {
            for (k, v) in res_obj {
                if let Ok(rt) =
                    simd_json::serde::from_owned_value::<ResourceType>(Value::String(k.clone()))
                    && let Some(amt) = json_u32(v)
                    && amt > 0
                {
                    u.resources.insert(rt, amt);
                }
            }
        }
    }
}

fn load_closed_rooms(root: &Value) -> BTreeSet<RoomName> {
    let closed = root.get("closed").and_then(Value::as_array).into_iter().flatten();
    closed.filter_map(|v| v.as_str()?.parse().ok()).collect()
}

fn extract_raw_memory(root: &Value) -> Option<String> {
    let val = root.get("simMemory").or_else(|| root.get("memory"))?;
    match val {
        Value::Static(StaticNode::Null) => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.encode()),
    }
}

fn extract_segments(root: &Value) -> BTreeMap<u8, String> {
    let segments = root.get("segments").and_then(Value::as_object).into_iter().flatten();
    segments.filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_owned()))).collect()
}

fn parse_room(
    doc: &Value,
    time: u32,
    saved: Option<WallClock>,
    world: &mut World,
    mapper: &mut UserMapper,
) -> Result<(RoomState, bool), WorldLoadError> {
    let name_str =
        doc.get("name").and_then(Value::as_str).ok_or(WorldLoadError::MissingRoomName)?;
    let name: RoomName =
        name_str.parse().map_err(|_| WorldLoadError::InvalidRoomName(name_str.to_owned()))?;
    let (terrain, is_all_wall) = parse_terrain(doc.get("terrain"), name_str)?;
    let mut room = RoomState::empty(name, terrain);
    if let Some(goal) = doc.get("invaderGoal").and_then(json_u32) {
        world.invader_goal.insert(name, goal);
    }
    if let Some((status, end)) = parse_room_status(doc, time, saved) {
        world.set_room_status(name, status, Some(end));
    }

    if let Some(objs) = doc.get("objects").and_then(Value::as_array) {
        let mut core_strongholds: BTreeMap<ObjId, ObjId> = BTreeMap::new();
        for obj in objs {
            let prev_struct_len = room.structures.len();
            insert_room_object(&mut room, obj, time, saved, world, mapper);
            if room.structures.len() > prev_struct_len {
                record_core_stronghold_mapping(&room, obj, mapper, &mut core_strongholds);
            }
        }
        remap_stronghold_defenders(&mut room, &core_strongholds);
    }
    Ok((room, is_all_wall))
}

/// The first that has not passed, in the driver's order.
fn parse_room_status(
    doc: &Value,
    time: u32,
    saved: Option<WallClock>,
) -> Option<(RoomStatusKind, u32)> {
    let marks = [
        ("novice", RoomStatusKind::Novice),
        ("respawnArea", RoomStatusKind::Respawn),
        ("openTime", RoomStatusKind::Closed),
    ];
    marks.into_iter().find_map(|(key, status)| {
        let end = doc.get(key).and_then(json_u64)?;
        let end = tick_from_tick_or_epoch_ms(end, time, saved, 0);
        (end > time).then_some((status, end))
    })
}

fn record_core_stronghold_mapping(
    room: &RoomState,
    obj: &Value,
    mapper: &mut UserMapper,
    map: &mut BTreeMap<ObjId, ObjId>,
) {
    if obj.get("type").and_then(Value::as_str) != Some("invaderCore") {
        return;
    }
    let Some(sh_key) = mapper.optional_obj_id(obj.get("strongholdId")) else { return };
    if let Some(last) = room.structures.last()
        && last.structure_type() == StructureType::InvaderCore
    {
        map.insert(sh_key, last.id);
    }
}

fn remap_stronghold_defenders(room: &mut RoomState, core_strongholds: &BTreeMap<ObjId, ObjId>) {
    if core_strongholds.is_empty() {
        return;
    }
    for c in &mut room.creeps {
        if let Some(sh_id) = c.stronghold_id
            && let Some(&core_id) = core_strongholds.get(&sh_id)
        {
            c.stronghold_id = Some(core_id);
        }
    }
}

fn parse_terrain(val: Option<&Value>, room_name: &str) -> Result<(Terrain, bool), WorldLoadError> {
    let encoded = match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(rows)) => rows.iter().filter_map(Value::as_str).collect::<String>(),
        _ => return Ok((Terrain::plain(), false)),
    };
    let is_all_wall =
        encoded.len() == 2500 && encoded.bytes().all(|b| (b.wrapping_sub(b'0') & 1) != 0);
    let terrain = Terrain::from_screeps_str(&encoded)
        .map_err(|source| WorldLoadError::InvalidTerrain { room: room_name.to_owned(), source })?;
    Ok((terrain, is_all_wall))
}

fn insert_room_object(
    room: &mut RoomState,
    obj: &Value,
    time: u32,
    saved: Option<WallClock>,
    world: &mut World,
    mapper: &mut UserMapper,
) {
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return;
    };
    let Some(pos) = parse_pos(obj) else {
        return;
    };
    let id = mapper.map_obj_id(obj.get("_id"), world, time);
    if let Some(effects) = parse_effects(obj.get("effects")) {
        room.effects.insert(id, effects);
    }
    if insert_non_structure(room, kind, id, pos, obj, time, world, mapper) {
        return;
    }
    insert_structure_object(room, kind, id, pos, obj, time, saved, mapper)
}

#[allow(clippy::too_many_arguments)]
fn insert_non_structure(
    room: &mut RoomState,
    kind: &str,
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    world: &mut World,
    mapper: &mut UserMapper,
) -> bool {
    match kind {
        "creep" => room.creeps.extend(parse_creep(id, pos, obj, time, world, mapper)),
        "powerCreep" => {
            if let Some(pc) = parse_power_creep(id, pos, obj, time, mapper) {
                let acc = PowerCreepAccount {
                    id: pc.id,
                    name: pc.name.clone(),
                    owner: pc.owner,
                    class: pc.class,
                    level: pc.level,
                    hits_max: pc.hits_max,
                    store_capacity: pc.store.capacity_for(ResourceType::Ops).unwrap_or(100),
                    powers: pc.powers.clone(),
                    spawn_cooldown_time: None,
                    delete_time: None,
                    room: Some(room.name),
                };
                world.power_creeps.entry(pc.id).or_insert(acc);
                room.power_creeps.push(pc);
            }
        }
        "source" => room.sources.push(parse_source(id, pos, obj)),
        "mineral" => room.minerals.extend(parse_mineral(id, pos, obj)),
        "deposit" => room.deposits.extend(parse_deposit(id, pos, obj, time)),
        "energy" | "resource" => room.resources.extend(parse_dropped(id, pos, obj)),
        "tombstone" => room.tombstones.extend(parse_tombstone(id, pos, obj, time, world, mapper)),
        "ruin" => room.ruins.extend(parse_ruin(id, pos, obj, time, world, mapper)),
        "constructionSite" => room.sites.extend(parse_site(id, pos, obj, mapper)),
        "nuke" => room.nukes.extend(parse_nuke(id, pos, obj, time)),
        _ => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn insert_structure_object(
    room: &mut RoomState,
    kind: &str,
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    saved: Option<WallClock>,
    mapper: &mut UserMapper,
) {
    let Some(s) = parse_structure(id, pos, kind, obj, time, saved, mapper) else {
        return;
    };
    if kind == "controller" && obj.get("isPowerEnabled").and_then(Value::as_bool).unwrap_or(false) {
        room.power_enabled = true;
    }
    room.structures.push(s);
}

fn parse_pos(obj: &Value) -> Option<Pos> {
    let x = obj.get("x").and_then(json_u8)?;
    let y = obj.get("y").and_then(json_u8)?;
    Pos::new(x, y)
}

fn hash_str_obj_id(raw: &str) -> ObjId {
    let mut h1 = 0x517C_C1B7_2722_0A95_u64;
    let mut h2 = 0x9E37_79B9_7F4A_7C15_u64;
    for b in raw.bytes() {
        h1 = mix64(h1 ^ u64::from(b));
        h2 = mix64(h2.wrapping_add(u64::from(b)));
    }
    let raw96 = ((u128::from(h1) << 32) ^ u128::from(h2)) & ((1_u128 << 96) - 1);
    ObjId::from_u128(raw96.max(1))
}

fn parse_effects(val: Option<&Value>) -> Option<SmallVec<[Effect; 2]>> {
    // Official storage holds either `[effect]` or `{ "0": effect }`.
    let items: Vec<&Value> = match val? {
        Value::Array(items) => items.iter().collect(),
        Value::Object(items) => {
            let mut items: Vec<_> = items.iter().collect();
            items.sort_by_key(|(key, _)| (key.parse::<u32>().unwrap_or(u32::MAX), key.as_str()));
            items.into_iter().map(|(_, item)| item).collect()
        }
        _ => return None,
    };
    let mut out = SmallVec::new();
    for item in items {
        let id = item.get("effect").or_else(|| item.get("power")).and_then(json_u64);
        let Some(id) = id.and_then(|id| u16::try_from(id).ok()) else { continue };
        let level = item.get("level").and_then(json_u8).unwrap_or(0);
        let end_time = item.get("endTime").and_then(json_u32).unwrap_or(0);
        out.push(Effect { id: EffectId(id), level, end_time });
    }
    (!out.is_empty()).then_some(out)
}

fn parse_creep(
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    world: &mut World,
    mapper: &mut UserMapper,
) -> Option<Creep> {
    let owner = mapper.optional_id(obj, "user")?;
    let raw_name = obj.get("name").and_then(Value::as_str).unwrap_or("creep");
    let name = remap_keeper_name(owner, raw_name, world, time, mapper);
    let body = parse_body(obj.get("body"));
    let hits_max = obj
        .get("hitsMax")
        .and_then(json_u32)
        .unwrap_or((body.len() as u32) * u32::from(BODYPART_HITS));
    let hits = obj.get("hits").and_then(json_u32).unwrap_or(hits_max);
    let fatigue = obj.get("fatigue").and_then(json_u32).unwrap_or(0);
    let spawning = obj.get("spawning").and_then(Value::as_bool).unwrap_or(false);
    let age_time = obj
        .get("ageTime")
        .and_then(json_u32)
        .or_else(|| obj.get("ticksToLive").and_then(json_u32).map(|ttl| time.saturating_add(ttl)));
    let carry_cap: u32 = body
        .iter()
        .filter(|p| p.kind == BodyPartType::Carry && p.hits > 0)
        .map(|p| {
            (f64::from(CARRY_CAPACITY)
                * overtick_types::boost_multiplier(
                    BodyPartType::Carry,
                    p.boost,
                    overtick_types::BoostAction::Capacity,
                )) as u32
        })
        .sum();
    let store = parse_store(obj, StoreCapacity::General(carry_cap));
    let stronghold_id = mapper.optional_obj_id(obj.get("strongholdId"));
    let say = parse_say(obj);
    let user_summoned = mapper.optional_id(obj, "userSummoned");

    Some(Creep {
        id,
        name: name.into(),
        owner,
        pos,
        body,
        hits,
        hits_max,
        fatigue,
        age_time,
        spawning,
        store,
        say,
        stronghold_id,
        user_summoned,
    })
}

fn remap_keeper_name(
    owner: UserId,
    raw_name: &str,
    world: &mut World,
    time: u32,
    mapper: &mut UserMapper,
) -> String {
    if owner == UserId::SOURCE_KEEPER
        && let Some(raw_lair) = raw_name.strip_prefix("Keeper")
        && (mapper.obj_ids.contains_key(raw_lair) || mapper.ranks.contains_key(raw_lair))
    {
        let lair_id = mapper.map_obj_id(Some(&Value::String(raw_lair.to_owned())), world, time);
        return format!("Keeper{lair_id}");
    }
    raw_name.to_owned()
}

fn parse_say(obj: &Value) -> Option<Say> {
    let say_obj = obj.get("actionLog").and_then(|a| a.get("say")).and_then(Value::as_object)?;
    let msg = say_obj.get("message").and_then(Value::as_str)?;
    let is_public = say_obj.get("isPublic").and_then(Value::as_bool).unwrap_or(false);
    Some(Say { message: msg.into(), is_public })
}

fn parse_powers_map(val: Option<&Value>) -> BTreeMap<PowerId, PowerState> {
    let mut out = BTreeMap::new();
    let Some(map) = val.and_then(Value::as_object) else {
        return out;
    };
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by_key(|(k, _)| *k);
    for (k, v) in entries {
        if let Ok(num) = k.parse::<u16>()
            && let Some(pid) = PowerId::from_u16(num)
        {
            let level = v.get("level").and_then(json_u8).unwrap_or(0);
            let cooldown_time = v.get("cooldownTime").and_then(json_u32).unwrap_or(0);
            out.insert(pid, PowerState { level, cooldown_time });
        }
    }
    out
}

fn parse_power_creep(
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    mapper: &mut UserMapper,
) -> Option<PowerCreep> {
    let owner = mapper.optional_id(obj, "user")?;
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("pc");
    let level = obj.get("level").and_then(json_u8).unwrap_or(0);
    let hits_max =
        obj.get("hitsMax").and_then(json_u32).unwrap_or(POWER_CREEP_HITS * (u32::from(level) + 1));
    let hits = obj.get("hits").and_then(json_u32).unwrap_or(hits_max);
    let age_time = obj
        .get("ageTime")
        .and_then(json_u32)
        .or_else(|| obj.get("ticksToLive").and_then(json_u32).map(|ttl| time.saturating_add(ttl)))
        .unwrap_or(time.saturating_add(POWER_CREEP_LIFE_TIME));
    let default_cap = POWER_CREEP_CARRY * (u32::from(level) + 1);
    let store = parse_store(obj, StoreCapacity::General(default_cap));
    let powers = parse_powers_map(obj.get("powers"));
    let say = parse_say(obj);
    Some(PowerCreep {
        id,
        name: name.into(),
        owner,
        class: PowerClass::Operator,
        pos,
        level,
        hits,
        hits_max,
        age_time,
        store,
        powers,
        say,
    })
}

fn parse_body(val: Option<&Value>) -> Vec<BodyPart> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(s) = item.as_str() {
                let kind: BodyPartType =
                    simd_json::serde::from_owned_value(Value::String(s.to_owned())).ok()?;
                return Some(BodyPart::fresh(kind));
            }
            let kind: BodyPartType =
                simd_json::serde::from_refowned_value(item.get("type")?).ok()?;
            let hits =
                item.get("hits").and_then(json_u8).unwrap_or(BODYPART_HITS).min(BODYPART_HITS);
            let boost =
                item.get("boost").and_then(|v| simd_json::serde::from_refowned_value(v).ok());
            Some(BodyPart { kind, hits, boost })
        })
        .collect()
}

fn parse_source(id: ObjId, pos: Pos, obj: &Value) -> Source {
    let cap = obj.get("energyCapacity").and_then(json_u32).unwrap_or(SOURCE_ENERGY_CAPACITY);
    let energy = obj.get("energy").and_then(json_u32).unwrap_or(cap);
    let next_regeneration_time = obj.get("nextRegenerationTime").and_then(json_u32);
    let invader_harvested = obj.get("invaderHarvested").and_then(json_stored).unwrap_or(0);
    Source { id, pos, energy, energy_capacity: cap, next_regeneration_time, invader_harvested }
}

fn parse_mineral(id: ObjId, pos: Pos, obj: &Value) -> Option<Mineral> {
    let mineral_type: ResourceType =
        simd_json::serde::from_refowned_value(obj.get("mineralType")?).ok()?;
    let amount = obj.get("mineralAmount").and_then(json_u32).unwrap_or(0);
    let density = obj.get("density").and_then(json_u8).unwrap_or(3);
    let next_regeneration_time = obj.get("nextRegenerationTime").and_then(json_u32);
    Some(Mineral { id, pos, mineral_type, amount, density, next_regeneration_time })
}

fn parse_deposit(id: ObjId, pos: Pos, obj: &Value, time: u32) -> Option<Deposit> {
    let deposit_type: ResourceType =
        simd_json::serde::from_refowned_value(obj.get("depositType")?).ok()?;
    let harvested = obj.get("harvested").and_then(json_u32).unwrap_or(0);
    let cooldown_time = obj.get("cooldownTime").and_then(json_u32).unwrap_or(0);
    let decay_time =
        obj.get("decayTime").and_then(json_u32).unwrap_or(time.saturating_add(DEPOSIT_DECAY_TIME));
    Some(Deposit { id, pos, deposit_type, harvested, cooldown_time, decay_time })
}

fn parse_dropped(id: ObjId, pos: Pos, obj: &Value) -> Option<DroppedResource> {
    let res_str = obj.get("resourceType").and_then(Value::as_str).unwrap_or("energy");
    let resource_type: ResourceType =
        simd_json::serde::from_owned_value(Value::String(res_str.to_owned())).ok()?;
    let amount = obj
        .get("amount")
        .or_else(|| obj.get(res_str))
        .or_else(|| obj.get("energy"))
        .and_then(json_u32)
        .unwrap_or(0);
    (amount > 0).then_some(DroppedResource { id, pos, resource_type, amount })
}

fn parse_tombstone(
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    world: &mut World,
    mapper: &mut UserMapper,
) -> Option<Tombstone> {
    let creep_owner = mapper.optional_id(obj, "user")?;
    let is_pc = obj.get("powerCreepId").is_some_and(|v| !v.is_null());
    let creep_id = mapper.map_obj_id(
        if is_pc { obj.get("powerCreepId") } else { obj.get("creepId") },
        world,
        time,
    );
    let creep_name = obj
        .get(if is_pc { "powerCreepName" } else { "creepName" })
        .and_then(Value::as_str)
        .unwrap_or("creep");
    let creep_body: Vec<_> = parse_body(obj.get("creepBody")).into_iter().map(|p| p.kind).collect();
    let creep_ticks_to_live = obj
        .get(if is_pc { "powerCreepTicksToLive" } else { "creepTicksToLive" })
        .and_then(json_f64)
        .map(|t| t as i32);
    let creep_saying = obj
        .get(if is_pc { "powerCreepSaying" } else { "creepSaying" })
        .and_then(Value::as_str)
        .map(Into::into);
    let power_creep = is_pc.then(|| PowerCreepTombstone {
        class: PowerClass::Operator,
        level: obj.get("powerCreepLevel").and_then(json_u8).unwrap_or(0),
        powers: parse_powers_map(obj.get("powerCreepPowers")),
    });
    let death_time = obj.get("deathTime").and_then(json_u32).unwrap_or(time);
    let lasts =
        if is_pc { TOMBSTONE_DECAY_POWER_CREEP } else { tombstone_decay_time(creep_body.len()) };
    let decay_time =
        obj.get("decayTime").and_then(json_u32).unwrap_or(death_time.saturating_add(lasts));
    let store = parse_store(obj, StoreCapacity::General(0));
    Some(Tombstone {
        id,
        pos,
        creep_id,
        creep_name: creep_name.into(),
        creep_owner,
        creep_body,
        creep_ticks_to_live,
        creep_saying,
        power_creep,
        death_time,
        decay_time,
        store,
    })
}

fn parse_ruin(
    id: ObjId,
    pos: Pos,
    obj: &Value,
    time: u32,
    world: &mut World,
    mapper: &mut UserMapper,
) -> Option<Ruin> {
    let sdoc = obj.get("structure");
    let stype_str = sdoc.and_then(|s| s.get("type")).and_then(Value::as_str).unwrap_or("container");
    let structure_type = parse_structure_type(stype_str)?;
    let structure_id = mapper.map_obj_id(sdoc.and_then(|s| s.get("id")), world, time);
    let structure_owner = sdoc
        .and_then(|s| mapper.optional_id(s, "user"))
        .or_else(|| mapper.optional_id(obj, "user"));
    let structure_hits_max = sdoc.and_then(|s| s.get("hitsMax")).and_then(json_u32).unwrap_or(0);
    let destroy_time = obj.get("destroyTime").and_then(json_u32).unwrap_or(time);
    let decay_time =
        obj.get("decayTime").and_then(json_u32).unwrap_or(time.saturating_add(RUIN_DECAY));
    let store = parse_store(obj, StoreCapacity::General(0));
    Some(Ruin {
        id,
        pos,
        structure_id,
        structure_type,
        structure_owner,
        structure_hits_max,
        destroy_time,
        decay_time,
        store,
    })
}

fn parse_site(
    id: ObjId,
    pos: Pos,
    obj: &Value,
    mapper: &mut UserMapper,
) -> Option<ConstructionSite> {
    let owner = mapper.optional_id(obj, "user")?;
    let stype_str = obj.get("structureType").and_then(Value::as_str)?;
    let structure_type = parse_structure_type(stype_str)?;
    let progress = obj.get("progress").and_then(json_u32).unwrap_or(0);
    let progress_total =
        obj.get("progressTotal").and_then(json_u32).unwrap_or(structure_type.construction_cost());
    let name = obj.get("name").and_then(Value::as_str).map(Into::into);
    Some(ConstructionSite { id, pos, owner, structure_type, progress, progress_total, name })
}

fn parse_nuke(id: ObjId, pos: Pos, obj: &Value, time: u32) -> Option<Nuke> {
    let launch_room = obj.get("launchRoomName").and_then(Value::as_str)?.parse().ok()?;
    let land_time =
        obj.get("landTime").and_then(json_u32).unwrap_or(time.saturating_add(NUKE_LAND_TIME));
    Some(Nuke { id, pos, launch_room, land_time })
}

fn parse_structure(
    id: ObjId,
    pos: Pos,
    kind: &str,
    obj: &Value,
    time: u32,
    saved: Option<WallClock>,
    mapper: &mut UserMapper,
) -> Option<Structure> {
    let stype = parse_structure_type(kind)?;
    let owner = mapper.optional_id(obj, "user");
    let (mut def_hits, mut def_hits_max, def_cap) = default_structure_stats(stype);
    if stype == StructureType::InvaderCore && obj.get("deployTime").is_some_and(|v| !v.is_null()) {
        def_hits = 0;
        def_hits_max = 0;
    }
    let hits_max = obj.get("hitsMax").and_then(json_u32).unwrap_or(def_hits_max);
    let hits = obj.get("hits").and_then(json_u32).unwrap_or(def_hits);
    let off = obj.get("off").and_then(Value::as_bool).unwrap_or(false);
    let store = parse_store(obj, def_cap);
    let data = parse_structure_data(stype, obj, time, saved, mapper)?;
    let mut structure = Structure { id, pos, owner, hits, hits_max, store, off, data };
    if structure.is_neutral_fixture() {
        (structure.hits, structure.hits_max) = (0, 0);
    }
    Some(structure)
}

fn parse_structure_type(kind: &str) -> Option<StructureType> {
    simd_json::serde::from_owned_value(Value::String(kind.to_owned())).ok()
}

fn default_structure_stats(stype: StructureType) -> (u32, u32, StoreCapacity) {
    let per = |r: ResourceType, c: u32| {
        let mut v = SmallVec::new();
        v.push((r, c));
        StoreCapacity::PerResource(v)
    };
    match stype {
        StructureType::Spawn => {
            (SPAWN_HITS, SPAWN_HITS, per(ResourceType::Energy, SPAWN_ENERGY_CAPACITY))
        }
        StructureType::Extension => (
            EXTENSION_HITS,
            EXTENSION_HITS,
            per(ResourceType::Energy, EXTENSION_ENERGY_CAPACITY[1]),
        ),
        StructureType::Road => (ROAD_HITS, ROAD_HITS, StoreCapacity::General(0)),
        StructureType::ConstructedWall => (WALL_HITS, WALL_HITS_MAX, StoreCapacity::General(0)),
        StructureType::Rampart => (RAMPART_HITS, RAMPART_HITS_MAX[8], StoreCapacity::General(0)),
        StructureType::Tower => (TOWER_HITS, TOWER_HITS, per(ResourceType::Energy, TOWER_CAPACITY)),
        StructureType::Link => (LINK_HITS, LINK_HITS, per(ResourceType::Energy, LINK_CAPACITY)),
        StructureType::Storage => {
            (STORAGE_HITS, STORAGE_HITS, StoreCapacity::General(STORAGE_CAPACITY))
        }
        StructureType::Container => {
            (CONTAINER_HITS, CONTAINER_HITS, StoreCapacity::General(CONTAINER_CAPACITY))
        }
        StructureType::Lab => (LAB_HITS, LAB_HITS, per(ResourceType::Energy, LAB_ENERGY_CAPACITY)),
        StructureType::Terminal => {
            (TERMINAL_HITS, TERMINAL_HITS, StoreCapacity::General(TERMINAL_CAPACITY))
        }
        StructureType::Observer => (OBSERVER_HITS, OBSERVER_HITS, StoreCapacity::General(0)),
        StructureType::Extractor => (EXTRACTOR_HITS, EXTRACTOR_HITS, StoreCapacity::General(0)),
        StructureType::PowerSpawn => {
            let mut v = SmallVec::new();
            v.push((ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY));
            v.push((ResourceType::Power, POWER_SPAWN_POWER_CAPACITY));
            (POWER_SPAWN_HITS, POWER_SPAWN_HITS, StoreCapacity::PerResource(v))
        }
        StructureType::Nuker => {
            let mut v = SmallVec::new();
            v.push((ResourceType::Energy, NUKER_ENERGY_CAPACITY));
            v.push((ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY));
            (NUKER_HITS, NUKER_HITS, StoreCapacity::PerResource(v))
        }
        StructureType::Factory => {
            (FACTORY_HITS, FACTORY_HITS, StoreCapacity::General(FACTORY_CAPACITY))
        }
        StructureType::InvaderCore => {
            (INVADER_CORE_HITS, INVADER_CORE_HITS, StoreCapacity::General(0))
        }
        StructureType::PowerBank => (POWER_BANK_HITS, POWER_BANK_HITS, StoreCapacity::General(0)),
        StructureType::TerminalNode => {
            (TERMINAL_NODE_HITS, TERMINAL_NODE_HITS, StoreCapacity::General(0))
        }
        StructureType::Controller | StructureType::KeeperLair | StructureType::Portal => {
            (0, 0, StoreCapacity::General(0))
        }
    }
}

fn parse_structure_data(
    stype: StructureType,
    obj: &Value,
    time: u32,
    saved: Option<WallClock>,
    mapper: &mut UserMapper,
) -> Option<StructureData> {
    let u32_opt = |k: &str| obj.get(k).and_then(json_u32);
    let data = match stype {
        StructureType::Spawn => StructureData::Spawn {
            name: obj.get("name").and_then(Value::as_str).unwrap_or("Spawn1").into(),
            spawning: parse_spawning(obj.get("spawning")),
        },
        StructureType::Extension => StructureData::Extension,
        StructureType::Road => {
            StructureData::Road { next_decay_time: u32_opt("nextDecayTime").unwrap_or(0) }
        }
        StructureType::ConstructedWall => {
            let decay_time = parse_wall_decay_time(obj, time, saved);
            StructureData::ConstructedWall {
                decay_time,
                newbie_wall: obj.get("newbieWall").and_then(Value::as_bool).unwrap_or(false),
            }
        }
        StructureType::Rampart => StructureData::Rampart {
            is_public: obj.get("isPublic").and_then(Value::as_bool).unwrap_or(false),
            next_decay_time: u32_opt("nextDecayTime").unwrap_or(0),
        },
        StructureType::Controller => parse_controller_data(obj, mapper),
        StructureType::Tower => StructureData::Tower,
        StructureType::Link => {
            StructureData::Link { cooldown: obj.get("cooldown").and_then(json_u16).unwrap_or(0) }
        }
        StructureType::Storage => StructureData::Storage,
        StructureType::Container => {
            StructureData::Container { next_decay_time: u32_opt("nextDecayTime").unwrap_or(0) }
        }
        StructureType::Lab => StructureData::Lab {
            cooldown_time: u32_opt("cooldownTime")
                .unwrap_or_else(|| time.saturating_add(u32_opt("cooldown").unwrap_or(0))),
        },
        StructureType::Terminal => {
            StructureData::Terminal { cooldown_time: u32_opt("cooldownTime").unwrap_or(0) }
        }
        StructureType::Observer => StructureData::Observer,
        StructureType::Extractor => StructureData::Extractor {
            cooldown: obj.get("cooldown").and_then(json_u16).unwrap_or(0),
        },
        StructureType::PowerSpawn => StructureData::PowerSpawn,
        StructureType::Nuker => {
            StructureData::Nuker { cooldown_time: u32_opt("cooldownTime").unwrap_or(0) }
        }
        StructureType::Factory => StructureData::Factory {
            level: obj.get("level").and_then(json_u8).unwrap_or(0),
            cooldown_time: u32_opt("cooldownTime")
                .unwrap_or_else(|| time.saturating_add(u32_opt("cooldown").unwrap_or(0))),
        },
        StructureType::KeeperLair => {
            StructureData::KeeperLair { next_spawn_time: u32_opt("nextSpawnTime") }
        }
        StructureType::InvaderCore => StructureData::InvaderCore {
            level: obj.get("level").and_then(json_u8).unwrap_or(0),
            deploy_time: u32_opt("deployTime"),
            template_name: obj.get("templateName").and_then(Value::as_str).map(Into::into),
            deposit_type: obj
                .get("depositType")
                .and_then(|v| simd_json::serde::from_refowned_value(v).ok()),
            spawning: parse_spawning(obj.get("spawning")),
            stronghold_id: mapper.optional_obj_id(obj.get("strongholdId")),
            next_expand_time: u32_opt("nextExpandTime"),
        },
        StructureType::PowerBank => StructureData::PowerBank {
            decay_time: u32_opt("decayTime").unwrap_or(time.saturating_add(POWER_BANK_DECAY)),
        },
        StructureType::Portal => {
            let dest = obj.get("destination")?;
            if dest.get("shard").is_some_and(|v| !v.is_null()) {
                return None;
            }
            let destination_room = dest.get("room").and_then(Value::as_str)?.parse().ok()?;
            let destination_pos = parse_pos(dest)?;
            let unstable_time = u32_opt("unstableTime").or_else(|| {
                obj.get("unstableDate")
                    .and_then(json_u64)
                    .map(|v| tick_from_tick_or_epoch_ms(v, time, saved, 1))
            });
            StructureData::Portal {
                destination_room,
                destination_pos,
                decay_time: u32_opt("decayTime"),
                unstable_time,
            }
        }
        StructureType::TerminalNode => StructureData::TerminalNode {
            active: obj.get("active").and_then(Value::as_bool).unwrap_or(false),
        },
    };
    Some(data)
}

fn parse_controller_data(obj: &Value, mapper: &mut UserMapper) -> StructureData {
    let u32_opt = |k: &str| obj.get(k).and_then(json_u32);
    let reservation = obj.get("reservation").and_then(|r| {
        Some(Reservation {
            user: mapper.optional_id(r, "user")?,
            end_time: r.get("endTime").and_then(json_u32)?,
        })
    });
    let sign = obj.get("sign").and_then(|s| {
        let sign_time = s.get("time").and_then(json_u32).unwrap_or(0);
        Some(ControllerSign {
            user: mapper.optional_id(s, "user")?,
            text: s.get("text").and_then(Value::as_str).unwrap_or("").into(),
            time: sign_time,
            datetime_ms: s
                .get("datetime")
                .and_then(json_u64)
                .unwrap_or_else(|| u64::from(sign_time).saturating_mul(NOMINAL_TICK_MS)),
        })
    });
    StructureData::Controller {
        level: obj.get("level").and_then(json_u8).unwrap_or(0).min(8),
        progress: u32_opt("progress").unwrap_or(0),
        downgrade_time: u32_opt("downgradeTime"),
        safe_mode: u32_opt("safeMode").filter(|&v| v > 0),
        safe_mode_available: obj.get("safeModeAvailable").and_then(json_u16).unwrap_or(0),
        safe_mode_cooldown: u32_opt("safeModeCooldown"),
        upgrade_blocked: u32_opt("upgradeBlocked"),
        reservation,
        sign,
    }
}

fn parse_spawning(val: Option<&Value>) -> Option<SpawningCreep> {
    let obj = val.and_then(Value::as_object)?;
    let name = obj.get("name").and_then(Value::as_str)?;
    let need_time = obj.get("needTime").and_then(json_u32).unwrap_or(0);
    let spawn_time = obj.get("spawnTime").and_then(json_u32).unwrap_or(0);
    let mut directions = SmallVec::new();
    if let Some(arr) = obj.get("directions").and_then(Value::as_array) {
        for d in arr {
            if let Some(n) = json_u8(d)
                && let Some(dir) = overtick_types::Direction::from_u8(n)
            {
                directions.push(dir);
            }
        }
    }
    Some(SpawningCreep { name: name.into(), need_time, spawn_time, directions })
}

#[derive(Clone, Copy)]
struct WallClock {
    now_ms: u64,
    tick_ms: u64,
}

/// Converts either a tick number or a Unix epoch-ms timestamp (`> 1e12`) into a deterministic tick.
fn tick_from_tick_or_epoch_ms(
    val: u64,
    time: u32,
    saved: Option<WallClock>,
    fallback_delta_ticks: u32,
) -> u32 {
    const EPOCH_MS_THRESHOLD: u64 = 1_000_000_000_000;
    if val < EPOCH_MS_THRESHOLD {
        return val.min(u64::from(u32::MAX)) as u32;
    }
    match saved {
        Some(at) => {
            let delta = val.saturating_sub(at.now_ms).div_ceil(at.tick_ms);
            let delta = delta.min(u64::from(u32::MAX)) as u32;
            time.saturating_add(delta)
        }
        None => time.saturating_add(fallback_delta_ticks),
    }
}

fn parse_wall_decay_time(obj: &Value, time: u32, saved: Option<WallClock>) -> Option<u32> {
    if let Some(v) = obj.get("decayTime") {
        if let Some(n) = json_u64(v) {
            return Some(tick_from_tick_or_epoch_ms(n, time, saved, 1));
        }
        if let Some(ts) = v.get("timestamp").and_then(json_u64) {
            return Some(tick_from_tick_or_epoch_ms(ts, time, saved, 1));
        }
    }
    obj.get("ticksToLive").and_then(json_u32).map(|ttl| time.saturating_add(ttl))
}

/// Holds a number at half the range, which leaves room for what the engine adds to it.
fn json_u32(v: &Value) -> Option<u32> {
    json_u64(v).map(|v| v.min(u64::from(u32::MAX / 2)) as u32)
}

fn json_u16(v: &Value) -> Option<u16> {
    json_u64(v).map(|v| v.min(u64::from(u16::MAX)) as u16)
}

fn json_u8(v: &Value) -> Option<u8> {
    json_u64(v).map(|v| v.min(u64::from(u8::MAX)) as u8)
}

/// Over any real store, and low enough for the sum over a room's extensions or a store's resources.
fn json_stored(v: &Value) -> Option<u32> {
    json_u32(v).map(|v| v.min(10_000_000))
}

fn json_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f.round() as u64))
}

fn json_f64(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_u64().map(|n| n as f64)).or_else(|| v.as_i64().map(|n| n as f64))
}

fn parse_store_capacity(obj: &Value, default_cap: StoreCapacity) -> StoreCapacity {
    if let Some(per) = obj.get("storeCapacityResource").and_then(Value::as_object) {
        let mut entries: Vec<_> = per.iter().collect();
        entries.sort_by_key(|(a, _)| *a);
        let mut caps = SmallVec::new();
        for (k, v) in entries {
            if let Ok(res) =
                simd_json::serde::from_owned_value::<ResourceType>(Value::String(k.clone()))
                && let Some(c) = json_stored(v)
            {
                caps.push((res, c));
            }
        }
        if let Some(total) = obj.get("storeCapacity").and_then(json_stored)
            && total > 0
        {
            StoreCapacity::Hybrid { total, per_resource: caps }
        } else {
            StoreCapacity::PerResource(caps)
        }
    } else if let Some(c) = obj.get("storeCapacity").and_then(json_stored) {
        StoreCapacity::General(c)
    } else {
        default_cap
    }
}

fn populate_store_entries(store: &mut Store, map: &simd_json::owned::Object, is_lab: bool) -> bool {
    let mut has_mineral = false;
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by_key(|(a, _)| *a);
    for (k, v) in entries {
        if let Ok(res) =
            simd_json::serde::from_owned_value::<ResourceType>(Value::String(k.clone()))
            && let Some(amt) = json_stored(v)
            && amt > 0
        {
            if is_lab && res != ResourceType::Energy {
                has_mineral = true;
                store.bind_lab_mineral(res);
            }
            store.add_unchecked(res, amt);
        }
    }
    has_mineral
}

fn parse_store(obj: &Value, default_cap: StoreCapacity) -> Store {
    let mut store = Store::with_capacities(parse_store_capacity(obj, default_cap));
    let obj_type = obj.get("type").and_then(Value::as_str);
    let is_lab = obj_type == Some("lab");
    let has_mineral = obj
        .get("store")
        .and_then(Value::as_object)
        .is_some_and(|map| populate_store_entries(&mut store, map, is_lab));
    if is_lab && !has_mineral {
        store.unbind_lab_mineral();
    }
    if obj_type == Some("powerBank")
        && store.amount(ResourceType::Power) == 0
        && let Some(pwr) = obj.get("power").and_then(json_u32)
        && pwr > 0
    {
        store = Store::with_general_capacity(0);
        store.add_unchecked(ResourceType::Power, pwr);
    }
    store
}

fn load_market_orders(root: &Value, time: u32, world: &mut World, mapper: &mut UserMapper) {
    let Some(arr) = root.get("marketOrders").and_then(Value::as_array) else {
        return;
    };
    let is_db_export = root.get("users").is_some_and(Value::is_array);
    for doc in arr {
        let Some(res_val) = doc.get("resourceType") else {
            continue;
        };
        let Ok(resource_type) = simd_json::serde::from_refowned_value::<ResourceType>(res_val)
        else {
            continue;
        };
        let room_name =
            doc.get("roomName").and_then(Value::as_str).and_then(|s| s.parse::<RoomName>().ok());
        if !resource_type.is_intershard() && room_name.is_none() {
            continue;
        }
        let order_type = match doc.get("type").and_then(Value::as_str) {
            Some("sell") => OrderType::Sell,
            _ => OrderType::Buy,
        };
        let price_milli = parse_order_price_milli(doc, is_db_export);
        // Official `createOrder`/`changeOrderPrice` never store a zero price.
        if price_milli == 0 {
            continue;
        }
        let amount = doc.get("amount").and_then(json_u32).unwrap_or(0);
        let remaining_amount = doc.get("remainingAmount").and_then(json_u32).unwrap_or(amount);
        let total_amount = doc.get("totalAmount").and_then(json_u32).unwrap_or(remaining_amount);
        let active = doc.get("active").and_then(Value::as_bool).unwrap_or(true);
        let created = doc.get("created").and_then(json_u32).unwrap_or(time);
        let user = mapper.optional_id(doc, "user");
        let id = mapper.map_obj_id(doc.get("_id"), world, time);
        world.orders.insert(
            id,
            MarketOrder {
                id,
                user,
                order_type,
                resource_type,
                room_name,
                price_milli,
                total_amount,
                remaining_amount,
                amount,
                active,
                created,
            },
        );
    }
}

fn parse_order_price_milli(doc: &Value, is_db_export: bool) -> u64 {
    if let Some(milli) = doc.get("priceMilli").and_then(json_u64) {
        return milli;
    }
    let price = doc.get("price").and_then(json_f64).unwrap_or(0.0).max(0.0);
    let db_order = doc.get("createdTimestamp").is_some()
        || (is_db_export && doc.get("_id").is_some() && price.fract() == 0.0);
    if db_order { price.round() as u64 } else { (price * 1000.0).round() as u64 }
}

fn load_power_creep_accounts(
    root: &Value,
    time: u32,
    saved: Option<WallClock>,
    world: &mut World,
    mapper: &mut UserMapper,
) {
    let Some(arr) =
        root.get("userPowerCreeps").or_else(|| root.get("powerCreeps")).and_then(Value::as_array)
    else {
        return;
    };
    for doc in arr {
        let Some(owner) = mapper.optional_id(doc, "user") else {
            continue;
        };
        let name = doc.get("name").and_then(Value::as_str).unwrap_or("pc");
        let id = mapper.map_obj_id(doc.get("_id"), world, time);
        let level = doc.get("level").and_then(json_u8).unwrap_or(0);
        let hits_max = doc
            .get("hitsMax")
            .and_then(json_u32)
            .unwrap_or(POWER_CREEP_HITS * (u32::from(level) + 1));
        let store_capacity = doc
            .get("storeCapacity")
            .and_then(json_u32)
            .unwrap_or(POWER_CREEP_CARRY * (u32::from(level) + 1));
        let existing = world.power_creeps.get(&id);
        let room = doc
            .get("room")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<RoomName>().ok())
            .or_else(|| existing.and_then(|e| e.room));
        let spawn_cooldown_time = doc
            .get("spawnCooldownTime")
            .and_then(json_u64)
            .map(|v| tick_from_tick_or_epoch_ms(v, time, saved, POWER_CREEP_SPAWN_COOLDOWN_TICKS));
        let delete_time = doc
            .get("deleteTime")
            .and_then(json_u64)
            .map(|v| tick_from_tick_or_epoch_ms(v, time, saved, POWER_CREEP_DELETE_COOLDOWN_TICKS));
        let mut powers = parse_powers_map(doc.get("powers"));
        if let Some(prev) = existing {
            for (pid, st) in &mut powers {
                if st.cooldown_time == 0
                    && let Some(prev_st) = prev.powers.get(pid)
                {
                    st.cooldown_time = prev_st.cooldown_time;
                }
            }
        }
        world.power_creeps.insert(
            id,
            PowerCreepAccount {
                id,
                name: name.into(),
                owner,
                class: PowerClass::Operator,
                level,
                hits_max,
                store_capacity,
                powers,
                spawn_cooldown_time,
                delete_time,
                room,
            },
        );
    }
}

fn load_serialized_room_flags(world: &mut World, owner: UserId, room: RoomName, data_str: &str) {
    for entry in data_str.split('|').filter(|s| !s.is_empty()) {
        let parts: Vec<&str> = entry.split('~').collect();
        if parts.len() < 5 {
            continue;
        }
        let name = parts[0].replace("$VLINE$", "|").replace("$TILDE$", "~");
        let c1 = parts[1].parse::<u8>().ok().and_then(Color::from_u8).unwrap_or(Color::White);
        let c2 = parts[2].parse::<u8>().ok().and_then(Color::from_u8).unwrap_or(c1);
        let (Ok(x), Ok(y)) = (parts[3].parse::<u8>(), parts[4].parse::<u8>()) else {
            continue;
        };
        if let Some(pos) = Pos::new(x, y) {
            world.flags.insert(
                (owner, name.clone().into()),
                Flag { name: name.into(), owner, room, pos, color: c1, secondary_color: c2 },
            );
        }
    }
}

fn load_flags(root: &Value, world: &mut World, mapper: &mut UserMapper) {
    let Some(arr) = root.get("flags").and_then(Value::as_array) else {
        return;
    };
    for doc in arr {
        let Some(owner) = mapper.optional_id(doc, "user") else {
            continue;
        };
        let Some(room) =
            doc.get("room").and_then(Value::as_str).and_then(|s| s.parse::<RoomName>().ok())
        else {
            continue;
        };
        if let Some(data_str) = doc.get("data").and_then(Value::as_str) {
            load_serialized_room_flags(world, owner, room, data_str);
        } else if let (Some(name), Some(pos)) =
            (doc.get("name").and_then(Value::as_str), parse_pos(doc))
        {
            let c1 =
                doc.get("color").and_then(json_u8).and_then(Color::from_u8).unwrap_or(Color::White);
            let c2 =
                doc.get("secondaryColor").and_then(json_u8).and_then(Color::from_u8).unwrap_or(c1);
            world.flags.insert(
                (owner, name.into()),
                Flag { name: name.into(), owner, room, pos, color: c1, secondary_color: c2 },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::{ResourceType, RoomName, StructureType, UserId};
    use simd_json::json;

    use super::*;

    #[test]
    fn loads_the_official_storage_db() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oracle/node_modules/@screeps/storage/db.original.json"
        );
        let text = std::fs::read_to_string(path).unwrap();
        let loaded = load_screeps_world_str(&text).unwrap();
        let world = &loaded.world;
        assert_eq!((world.time, world.rooms.len()), (1, 121));
        let count = |f: fn(&RoomState) -> usize| world.rooms.values().map(|r| f(r)).sum::<usize>();
        assert_eq!(count(|r| r.sources.len()), 141);
        assert_eq!(count(|r| r.minerals.len()), 81);
        let spawns = |r: &RoomState| {
            r.structures.iter().filter(|s| s.structure_type() == StructureType::Spawn).count()
        };
        assert_eq!(count(spawns), 4);
        let names: BTreeSet<&str> = world.users.values().map(|u| u.username.as_str()).collect();
        assert!(names.is_superset(&BTreeSet::from(["Invader", "Source Keeper", "AliceBot"])));
    }

    #[test]
    fn private_server_ids_sort_by_their_place_in_storage() {
        let plain = "0".repeat(2500);
        let creep = |id: &str, room: &str| {
            json!({ "_id": id, "type": "creep", "room": room, "x": 5, "y": 5, "user": "u1",
                    "name": id, "body": [{ "type": "move", "hits": 100 }] })
        };
        let stored = ["f00000000000001", "100000000000002", "a00000000000003", "000000000000004"];
        let doc = json!({ "collections": [
            { "name": "users", "data": [{ "_id": "u1", "username": "alice" }] },
            { "name": "rooms", "data": [{ "_id": "W1N1" }, { "_id": "W2N1" }] },
            { "name": "rooms.terrain", "data": [
                { "room": "W1N1", "terrain": plain }, { "room": "W2N1", "terrain": plain }
            ] },
            { "name": "rooms.objects", "data": [
                creep(stored[0], "W2N1"), creep(stored[1], "W1N1"),
                creep(stored[2], "W2N1"), creep(stored[3], "W1N1")
            ] },
        ] });
        let loaded = load_screeps_world_json(&doc).unwrap();
        let mut ids: Vec<ObjId> =
            loaded.world.rooms.values().flat_map(|r| &r.creeps).map(|c| c.id).collect();
        ids.push(crate::state::RoomIdGen::new("W1N1".parse().unwrap(), 1).alloc());
        ids.sort_by_key(|&id| crate::state::creation_order(id));
        let names: Vec<String> = ids.iter().map(ToString::to_string).collect();
        assert!(names.iter().zip(stored).all(|(id, raw)| id.ends_with(raw)), "{names:?}");
        assert_eq!(ids[4], crate::state::RoomIdGen::new("W1N1".parse().unwrap(), 1).alloc());
    }

    #[test]
    fn numbers_out_of_range_are_refused_or_held_at_their_limit() {
        let doc = json!({ "time": 5e9, "users": { "u1": "alice" }, "rooms": [{ "name": "W1N1", "objects": [
            { "type": "source", "x": 266, "y": 10 },
            { "type": "controller", "x": 1, "y": 1, "user": "u1", "level": 300, "progress": 5e9, "downgradeTime": 1 },
            { "type": "nuke", "x": 2, "y": 2, "launchRoomName": "W2N1", "landTime": 5e9 },
            { "type": "spawn", "x": 5, "y": 3, "user": "u1", "store": { "energy": 5e9 } },
            { "type": "extension", "x": 7, "y": 3, "user": "u1", "store": { "energy": 5e9 } },
            { "type": "lab", "x": 3, "y": 3, "cooldown": 9, "effects": [{ "effect": 1e6 }, { "effect": -1 }, {}, { "effect": 4, "endTime": 5 }] },
        ] }] });
        let mut world = load_screeps_world_json(&doc).unwrap().world;
        let room = world.rooms.values().next().unwrap();
        assert!(room.sources.is_empty());
        assert_eq!(room.nukes[0].land_time, u32::MAX / 2);
        let controller = room.controller().unwrap();
        assert!(matches!(controller.data, StructureData::Controller { level: 8, .. }));
        assert_eq!(room.effects.values().map(SmallVec::len).collect::<Vec<_>>(), [1]);
        world.step(&BTreeMap::new());
        assert_eq!(world.time, u32::MAX / 2 + 1);
    }

    #[test]
    fn effects_load_from_a_list_and_from_an_object() {
        let [first, second] =
            [13, 14].map(|power| json!({ "power": power, "level": 5, "endTime": 900 }));
        let doc = json!({ "rooms": [{ "name": "W1N1", "objects": [
            { "type": "source", "x": 4, "y": 3, "effects": [first.clone(), second.clone()] },
            { "type": "source", "x": 5, "y": 3, "effects": { "10": second, "2": first } },
        ] }] });
        let world = load_screeps_world_json(&doc).unwrap().world;
        let effects: Vec<_> = world.rooms.values().flat_map(|r| r.effects.values()).collect();
        let want = [13, 14].map(|id| Effect { id: EffectId(id), level: 5, end_time: 900 });
        assert!(effects.len() == 2 && effects.iter().all(|e| e[..] == want), "{effects:?}");
    }

    #[test]
    fn a_loaded_world_gives_out_no_id_it_has() {
        let mut first = World::new(7);
        let id = first.alloc_global_id(7);
        let object = json!({ "_id": id.to_string(), "type": "source", "x": 5, "y": 5 });
        let doc = json!({ "time": 7, "rooms": [{ "name": "W1N1", "objects": [object] }] });
        let mut world = load_screeps_world_json(&doc).unwrap().world;
        assert_eq!(world.rooms.values().next().unwrap().sources[0].id, id);
        assert_ne!(world.alloc_global_id(7), id);
    }

    #[test]
    fn dates_end_when_they_should_at_the_length_of_our_ticks() {
        let doc = |extra: Value| {
            let mut doc = json!({
                "time": 100, "timestamp": 1_700_000_000_000_u64,
                "rooms": [{ "name": "W1N1", "novice": 1_700_000_060_000_u64 }]
            });
            let _ = doc.insert("tickMs", extra);
            let status = load_screeps_world_json(&doc).unwrap().world.room_status;
            status.values().next().unwrap().end_time
        };
        assert_eq!([doc(Value::null()), doc(200.into())], [Some(120), Some(400)]);
    }

    #[test]
    fn imported_keeper_name_remaps_short_lair_id() {
        let plain = "0".repeat(2500);
        let doc = json!({
            "time": 100,
            "users": { "3": "Source Keeper" },
            "rooms": [{
                "name": "W6S5",
                "terrain": plain,
                "objects": [
                    { "_id": "c0213", "type": "keeperLair", "room": "W6S5", "x": 5, "y": 9 },
                    {
                        "_id": "c0221", "type": "creep", "room": "W6S5", "x": 7, "y": 8,
                        "user": "3", "name": "Keeperc0213", "hits": 5000, "hitsMax": 5000,
                        "body": [{ "type": "tough", "hits": 100 }], "ageTime": 600
                    }
                ]
            }]
        });
        let mut loaded = load_screeps_world_json(&doc).unwrap();
        let room_name: RoomName = "W6S5".parse().unwrap();
        let lair_id = loaded.object_ids["c0213"];
        assert_eq!(loaded.world.rooms[&room_name].creeps[0].name, format!("Keeper{lair_id}"));
        loaded.world.active_rooms.insert(room_name);
        loaded.world.step(&BTreeMap::new());
        let lair = &loaded.world.rooms[&room_name].structures[0];
        assert!(matches!(lair.data, StructureData::KeeperLair { next_spawn_time: None }));
    }

    #[test]
    fn loads_loki_env_memory_segments_and_flags_per_user() {
        let plain = "0".repeat(2500);
        let doc = json!({ "timestamp": 1_700_000_000_000_u64, "collections": [
            { "name": "env", "data": [{ "data": {
                "gameTime": 777,
                "memory:u1": "{\"v\":1}",
                "memorySegments:u1": { "3": "seg3" },
                "memory:ghost": "{}",
            } }] },
            { "name": "users", "data": [{ "_id": "u1", "username": "alice" }] },
            { "name": "rooms", "data": [
                { "_id": "W1N1", "status": "normal", "invaderGoal": 90_000, "novice": 1_700_000_030_000_u64 },
                { "_id": "W2N1", "status": "out of borders" },
                { "_id": "W3N1", "status": "normal", "novice": 1_600_000_000_000_u64, "respawnArea": 1_700_000_060_000_u64 },
            ] },
            { "name": "rooms.terrain", "data": [{ "room": "W1N1", "terrain": plain }, { "room": "W2N1", "terrain": plain }] },
            { "name": "rooms.objects", "data": [
                { "_id": "5a3f00c1e2d4b67", "type": "source", "room": "W1N1", "x": 10, "y": 10, "energy": 3000, "energyCapacity": 3000 }
            ] },
            { "name": "rooms.flags", "data": [{ "user": "u1", "room": "W1N1", "data": "Home~1~2~25~25" }] },
        ] });
        let loaded = load_screeps_world_json(&doc).unwrap();
        let alice = loaded.user_ids["u1"];
        assert_eq!(loaded.world.time, 777);
        assert_eq!(loaded.user_memory.get(&alice).map(String::as_str), Some("{\"v\":1}"));
        assert_eq!(loaded.user_memory.len(), 1);
        assert_eq!(loaded.user_segments[&alice], BTreeMap::from([(3, "seg3".to_owned())]));
        assert_eq!(loaded.closed_rooms, BTreeSet::from(["W2N1".parse::<RoomName>().unwrap()]));
        assert_eq!(loaded.world.rooms[&"W1N1".parse::<RoomName>().unwrap()].sources.len(), 1);
        assert_eq!(loaded.world.flags.len(), 1);
        let at = |room: &str| room.parse::<RoomName>().unwrap();
        assert_eq!(loaded.world.invader_goal[&at("W1N1")], 90_000);
        let status = |room| {
            (
                loaded.world.room_status[&at(room)].status,
                loaded.world.room_status[&at(room)].end_time,
            )
        };
        assert_eq!(status("W1N1"), (RoomStatusKind::Novice, Some(787)));
        assert_eq!(status("W2N1"), (RoomStatusKind::Closed, None));
        assert_eq!(status("W3N1"), (RoomStatusKind::Respawn, Some(797)));
    }

    #[test]
    fn loads_screeps_scenario_json_with_all_core_entity_types_and_terminal_nodes() {
        let plain = "0".repeat(2500);
        let solid_wall = "1".repeat(2500);
        let doc = json!({
            "time": 1234,
            "gcl": 500000,
            "users": { "2": "Invader", "3": "Source Keeper", "u1": "bot" },
            "closed": ["W9N9"],
            "segments": { "2": "intel-payload" },
            "memory": { "v": 1 },
            "marketOrders": [
                { "resourceType": "utrium_bar", "price": 50.5, "amount": 100000, "roomName": "E1N1" }
            ],
            "rooms": [
                {
                    "name": "E1N1",
                    "terrain": plain,
                    "objects": [
                        { "_id": "507f1f77bcf86cd799439011", "type": "controller", "x": 10, "y": 10, "user": "u1", "level": 4, "progress": 100, "safeMode": 5000, "isPowerEnabled": true },
                        { "type": "spawn", "x": 20, "y": 20, "user": "u1", "name": "Spawn1", "store": { "energy": 300 } },
                        { "type": "source", "x": 5, "y": 5, "energy": 2500, "energyCapacity": 3000 },
                        { "type": "mineral", "x": 40, "y": 40, "mineralType": "H", "mineralAmount": 35000, "density": 3 },
                        { "type": "terminalNode", "x": 2, "y": 2, "active": true },
                        { "type": "creep", "x": 21, "y": 20, "user": "u1", "name": "c1", "ticksToLive": 1400, "body": [{"type":"work","hits":100,"boost":"UO"},{"type":"move","hits":100}], "store": {"energy": 20} },
                        { "type": "energy", "x": 22, "y": 20, "energy": 150, "resourceType": "energy" },
                        { "type": "invaderCore", "x": 30, "y": 30, "user": "2", "level": 2, "templateName": "bunker2", "depositType": "metal", "effects": [{"effect": 1002, "level": 2, "endTime": 50000}] }
                    ]
                },
                {
                    "name": "E2N1",
                    "terrain": solid_wall,
                    "objects": []
                }
            ]
        });

        let loaded = load_screeps_world_json(&doc).expect("load json");
        assert_eq!(loaded.world.time, 1234);
        let r1: RoomName = "E1N1".parse().unwrap();
        let r2: RoomName = "E2N1".parse().unwrap();
        assert!(loaded.closed_rooms.contains(&r2));
        assert!(loaded.closed_rooms.contains(&"W9N9".parse().unwrap()));
        assert_eq!(loaded.segments.get(&2).map(String::as_str), Some("intel-payload"));
        assert!(loaded.raw_memory.is_some());

        let room = &loaded.world.rooms[&r1];
        assert!(room.power_enabled);
        assert_eq!(room.creeps.len(), 1);
        assert_eq!(room.creeps[0].owner, loaded.user_ids["u1"]);
        assert_eq!(room.creeps[0].age_time, Some(1234 + 1400));
        assert_eq!(room.sources.len(), 1);
        assert_eq!(room.minerals.len(), 1);
        assert_eq!(room.resources.len(), 1);
        assert!(room.structures.iter().any(|s| s.structure_type() == StructureType::TerminalNode));
        assert!(room.structures.iter().any(|s| s.structure_type() == StructureType::InvaderCore));
        assert_eq!(loaded.world.orders.len(), 1);
        let ord = loaded.world.orders.values().next().unwrap();
        assert_eq!(ord.resource_type, ResourceType::UtriumBar);
        assert_eq!(ord.price_milli, 50_500);
        assert_eq!(loaded.user_ids["2"], UserId::INVADER);
        assert_eq!(loaded.user_ids["3"], UserId::SOURCE_KEEPER);
    }

    #[test]
    fn loads_official_db_millicredits_floats_epoch_timers_and_skips_intershard_portals() {
        let plain = "0".repeat(2500);
        let doc = json!({
            "time": 5000,
            "timestamp": 1_700_000_000_000_u64,
            "users": [
                { "_id": "u1", "username": "alice", "money": 123_456_000 }
            ],
            "marketOrders": [
                {
                    "_id": "507f1f77bcf86cd799439020",
                    "user": "u1",
                    "type": "sell",
                    "resourceType": "H",
                    "roomName": "E1N1",
                    "price": 12_500,
                    "createdTimestamp": 1_700_000_000_000_u64,
                    "amount": 100,
                    "remainingAmount": 100,
                    "totalAmount": 100
                }
            ],
            "userPowerCreeps": [
                {
                    "_id": "507f1f77bcf86cd799439030",
                    "user": "u1",
                    "name": "op1",
                    "level": 2,
                    "spawnCooldownTime": 1_700_000_030_000_u64,
                    "powers": { "1": { "level": 1 } }
                }
            ],
            "rooms": [
                {
                    "name": "E1N1",
                    "terrain": plain,
                    "objects": [
                        { "type": "powerBank", "x": 10.0, "y": 10.0, "hits": 1999999.5, "hitsMax": 2000000, "power": 5000 },
                        { "type": "portal", "x": 20, "y": 20, "destination": { "shard": "shard1", "room": "E0N0" } },
                        { "type": "portal", "x": 21, "y": 20, "destination": { "room": "E1N1", "x": 25, "y": 25 }, "unstableDate": 1_700_000_060_000_u64 },
                        { "type": "invaderCore", "x": 30, "y": 30, "user": "2", "level": 3, "deployTime": 5500 },
                        { "type": "constructedWall", "x": 5, "y": 5, "decayTime": { "timestamp": 1_700_000_090_000_u64 } },
                        { "_id": "507f1f77bcf86cd799439030", "type": "powerCreep", "x": 15, "y": 15, "user": "u1", "name": "op1", "level": 2, "powers": { "1": { "level": 1, "cooldownTime": 5100 } } }
                    ]
                }
            ]
        });

        let loaded = load_screeps_world_json(&doc).expect("load db json");
        let uid = loaded.user_ids["u1"];
        assert_eq!(loaded.world.users[&uid].credits_milli, 123_456_000);
        let ord = loaded.world.orders.values().next().unwrap();
        assert_eq!(ord.price_milli, 12_500);

        let room = &loaded.world.rooms[&"E1N1".parse().unwrap()];
        let pb = room
            .structures
            .iter()
            .find(|s| s.structure_type() == StructureType::PowerBank)
            .unwrap();
        assert_eq!(pb.hits, 2_000_000);
        assert_eq!(pb.store.capacity_for(ResourceType::Power), None);
        assert_eq!(pb.store.amount(ResourceType::Power), 5000);

        // Inter-shard portal skipped; intra-shard portal keeps converted unstable_time (5000 + 20)
        let portals: Vec<_> = room
            .structures
            .iter()
            .filter(|s| s.structure_type() == StructureType::Portal)
            .collect();
        assert_eq!(portals.len(), 1);
        assert!(matches!(portals[0].data, StructureData::Portal { unstable_time: Some(5020), .. }));

        // Deploying invaderCore defaults to 0 hits
        let core = room
            .structures
            .iter()
            .find(|s| s.structure_type() == StructureType::InvaderCore)
            .unwrap();
        assert_eq!(core.hits, 0);
        assert_eq!(core.hits_max, 0);

        // Object decayTime.timestamp parsed deterministically (5000 + 30)
        let wall = room
            .structures
            .iter()
            .find(|s| s.structure_type() == StructureType::ConstructedWall)
            .unwrap();
        assert!(matches!(wall.data, StructureData::ConstructedWall { decay_time: Some(5030), .. }));

        // PowerCreepAccount preserves room cooldownTime & converts epoch-ms spawnCooldownTime (5000 + 10)
        let pc_acc = loaded.world.power_creeps.values().next().unwrap();
        assert_eq!(pc_acc.spawn_cooldown_time, Some(5010));
        assert_eq!(pc_acc.powers[&PowerId::GenerateOps].cooldown_time, 5100);
    }
}
