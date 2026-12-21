use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use overtick_engine::{
    ChainedMod, GlobalValidationCtx, IntentSink, RuleMod, Season12Mod, UnlimitedMeter, World,
    WorldDirectorMod, WorldSnapshot, validate_global_intent, validate_visible_intent,
    validation_ctx_for_world,
};
use overtick_runtime_v8::{ForeignSegment, JsModule, V8BotWorker, V8SandboxConfig};
use overtick_runtime_wasm::{SandboxConfig, WasmBotInstance, WasmEngine};
use overtick_types::{
    BotOutput, GlobalIntent, Intent, ObjId, Pos, ResourceType, RoomName, RoomStatusKind, Store,
    Structure, StructureData, StructureType, TileTerrain, UserId, UserState,
    constants::{
        CPU_BUCKET_SIZE, NEWBIE_INVADER_GOAL, PLACE_SPAWN_RUIN_DECAY, RAW_MEMORY_MAX_BYTES,
        RESPAWN_RUIN_DECAY, SAFE_MODE_DURATION, SPAWN_ENERGY_CAPACITY, SPAWN_HITS,
    },
};
use simd_json::{OwnedValue as Value, owned::Object as Map, prelude::*};
use thiserror::Error;

use crate::{
    auth,
    diff::{
        ObjectMap, RoomDiffTracker, collect_room_users_with_badges, compute_object_diff,
        private_says_for_user, serialize_room_flags_for_user, serialize_room_map2,
        serialize_room_objects, serialize_room_objects_for_viewer, serialize_room_objects_public,
    },
    hub::{ClientTx, SubscriptionHub, UserRoomOverlay},
    persistence::{
        PersistedUserExtras, PersistedUserSegments, StorageError, UserCodeBranches, WorldStore,
    },
};

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("wasm runtime error: {0}")]
    Wasm(#[from] overtick_runtime_wasm::WasmError),
    #[error("v8 runtime error: {0}")]
    V8(#[from] overtick_runtime_v8::V8Error),
    #[error("server I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to bind {addr}: {source}")]
    Bind {
        addr: std::net::SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("JS modules bundle must contain a `main` module")]
    MissingMainModule,
    #[error("invalid branch name")]
    InvalidBranchName,
    #[error("no branch")]
    BranchNotFound,
    #[error("too many branches")]
    TooManyBranches,
    #[error("username must be 1..=32 characters")]
    InvalidUsername,
    #[error("user already exists")]
    UserAlreadyExists,
    #[error("invalid username or password")]
    InvalidCredentials,
    #[error("password must not be empty")]
    WeakPassword,
    #[error("memory exceeds 2 MB limit")]
    MemoryTooLarge,
    #[error("invalid params")]
    InvalidParams,
    #[error("invalid intent: {0:?}")]
    InvalidIntent(overtick_types::ErrorCode),
    #[error("already playing")]
    SpawnAlreadyExists,
    #[error("invalid room")]
    RoomNotFound,
    #[error("invalid location")]
    InvalidLocation,
    #[error("out of borders")]
    RoomClosed,
    #[error("room busy")]
    RoomBusy,
    #[error("invalid flag name")]
    InvalidFlagName,
    #[error("flag limit reached")]
    FlagLimitReached,
    #[error("world lock poisoned")]
    LockPoisoned,
    #[error("{0}")]
    Rejected(&'static str),
    #[error("{0}")]
    RejectedOwned(String),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UserMessage {
    pub id: String,
    pub sender: UserId,
    pub recipient: UserId,
    pub date_ms: u64,
    pub text: String,
    pub unread: bool,
}

impl UserMessage {
    /// Official `users.messages` document as seen by `viewer` (`out` copy or `in` copy).
    #[must_use]
    pub fn client_json(&self, viewer: UserId) -> Value {
        let outgoing = self.sender == viewer;
        let respondent = if outgoing { self.recipient } else { self.sender };
        simd_json::json!({
            "_id": self.id,
            "user": crate::diff::format_user_id(viewer),
            "respondent": crate::diff::format_user_id(respondent),
            "date": crate::http::iso_date(self.date_ms),
            "type": if outgoing { "out" } else { "in" },
            "text": self.text,
            "unread": self.unread,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub sandbox: SandboxConfig,
    pub v8_sandbox: V8SandboxConfig,
    /// Save an atomic `redb` world snapshot every `snapshot_interval` ticks (`0` disables periodic saves).
    pub snapshot_interval: u32,
    /// Enable the deterministic ecosystem spawner (`PowerBank`, `Deposit`, `InvaderCore`, `Invader`).
    pub enable_director: bool,
    /// Enable optional Season 12 rules (`no_portals`, `npc_market_only`, `own_terminals_only`, `highway_keepers`).
    pub enable_season12: bool,
    pub welcome_text: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            sandbox: SandboxConfig::default(),
            v8_sandbox: V8SandboxConfig::default(),
            snapshot_interval: 20,
            enable_director: false,
            enable_season12: false,
            welcome_text: "Welcome to overtick Screeps server".to_owned(),
        }
    }
}

pub enum SeatedBot {
    Wasm(Box<WasmBotInstance>),
    V8(V8BotWorker),
    Native(Box<dyn overtick_engine::Bot + Send>),
}

/// Identifies a seated raw `.wasm` upload, so a deploy can verify what runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmDigest {
    pub size: usize,
    pub sha256: String,
}

impl WasmDigest {
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        use sha2::Digest as _;
        Self { size: bytes.len(), sha256: hex::encode(sha2::Sha256::digest(bytes)) }
    }
}

impl std::fmt::Debug for SeatedBot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wasm(_) => f.write_str("SeatedBot::Wasm"),
            Self::V8(_) => f.write_str("SeatedBot::V8"),
            Self::Native(_) => f.write_str("SeatedBot::Native"),
        }
    }
}

/// Thread-safe shared server kernel bridging the deterministic engine, Wasmtime sandboxes,
/// on-demand JSON room diffs, HTTP/WebSocket handlers, and `redb` persistence.
#[derive(Clone)]
pub struct ServerState {
    inner: Arc<ServerInner>,
}

impl std::fmt::Debug for ServerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerState").field("time", &self.time()).finish()
    }
}

#[derive(Default)]
struct UserTickLogs {
    logs: Vec<String>,
    results: Vec<String>,
    errors: Vec<String>,
}

type RoomIntentsMap = BTreeMap<RoomName, Vec<(UserId, Intent)>>;
type GlobalIntentsVec = Vec<(UserId, GlobalIntent)>;

#[derive(Default)]
struct RoomHistoryChunk {
    last_snapshot: ObjectMap,
    ticks: BTreeMap<u32, Value>,
}
#[derive(Default)]
struct BotTickBatch {
    room_intents: RoomIntentsMap,
    global_intents: GlobalIntentsVec,
    logs_by_user: BTreeMap<UserId, UserTickLogs>,
    cpu_by_user: BTreeMap<UserId, (Option<f64>, usize)>,
    bucket_by_user: BTreeMap<UserId, f64>,
    visuals: BTreeMap<UserId, BTreeMap<String, String>>,
    map_visuals: BTreeMap<UserId, String>,
    updated_memories: BTreeMap<UserId, Vec<u8>>,
    updated_segments: BTreeMap<UserId, BTreeMap<u8, String>>,
    updated_active_segments: BTreeMap<UserId, Vec<u8>>,
    updated_public_segments: BTreeMap<UserId, Vec<u8>>,
    updated_default_public_segments: BTreeMap<UserId, Option<u8>>,
    updated_foreign_requests: BTreeMap<UserId, (String, Option<u8>)>,
}

/// Official `JSON.stringify(value).length` limit of `POST /user/memory`.
const MEMORY_EDIT_MAX_CHARS: usize = 1024 * 1024;

/// A queued `POST /user/memory` request.
#[derive(Debug, Clone)]
pub enum MemoryEdit {
    /// No `path`: `for(i in Memory) delete Memory[i]; _.extend(Memory, value)`.
    Replace(Option<Value>),
    /// `Memory[...path] = value`.
    Set(String, Value),
    /// `delete Memory[...path]`.
    Delete(String),
    /// Overtick extension: a `gz:` payload replaces the raw memory bytes.
    Raw(Vec<u8>),
}

/// The edited memory, and the console errors of edits whose hidden expression threw.
fn apply_memory_edits(raw: Vec<u8>, edits: Vec<MemoryEdit>) -> (Vec<u8>, Vec<String>) {
    let mut raw = raw;
    let mut errors = Vec::new();
    for edit in edits {
        let root = match edit {
            MemoryEdit::Raw(bytes) => {
                raw = bytes;
                continue;
            }
            MemoryEdit::Replace(value) => Ok(lodash_extend_source(value)),
            MemoryEdit::Set(path, value) => edit_memory_path(&raw, &path, Some(value)),
            MemoryEdit::Delete(path) => edit_memory_path(&raw, &path, None),
        };
        match root {
            Ok(root) => raw = root.encode().into_bytes(),
            Err(e) => errors.push(e),
        }
    }
    (raw, errors)
}

/// lodash 3 `_.extend({}, source)`: object entries, array/string indices, nothing otherwise.
fn lodash_extend_source(value: Option<Value>) -> Value {
    let mut out = Map::new();
    match value {
        Some(Value::Object(obj)) => return Value::Object(obj),
        Some(Value::Array(items)) => {
            for (i, v) in items.into_iter().enumerate() {
                out.insert(i.to_string(), v);
            }
        }
        Some(Value::String(s)) => {
            for (i, ch) in s.encode_utf16().enumerate() {
                out.insert(i.to_string(), Value::from(String::from_utf16_lossy(&[ch])));
            }
        }
        _ => {}
    }
    Value::from(out)
}

/// JS `Memory['a']['b'] = value` / `delete Memory['a']['b']`: a primitive parent ignores
/// the write, and a missing one throws the `TypeError` V8 reports (memory unchanged).
fn edit_memory_path(raw: &[u8], path: &str, value: Option<Value>) -> Result<Value, String> {
    let mut buf = raw.to_vec();
    let mut root = simd_json::to_owned_value(&mut buf)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(Value::object);
    let segs: Vec<&str> = path.split('.').collect();
    let (leaf, parents) = segs.split_last().unwrap_or((&"", &[]));
    if let Some(e) = memory_path_type_error(&root, parents, leaf, value.is_some()) {
        return Err(e);
    }
    let mut cur = Some(&mut root);
    for seg in parents {
        cur = cur.and_then(|v| memory_child(v, seg));
    }
    if let Some(parent) = cur {
        set_memory_child(parent, leaf, value);
    }
    Ok(root)
}

fn memory_path_type_error(root: &Value, parents: &[&str], leaf: &str, set: bool) -> Option<String> {
    let nullish = |v: Option<&Value>| match v {
        None => Some("undefined"),
        Some(Value::Static(simd_json::StaticNode::Null)) => Some("null"),
        Some(_) => None,
    };
    let mut cur = Some(root);
    for seg in parents {
        if let Some(kind) = nullish(cur) {
            return Some(format!("TypeError: Cannot read properties of {kind} (reading '{seg}')"));
        }
        cur = match cur {
            Some(Value::Object(obj)) => obj.get(*seg),
            Some(Value::Array(items)) => seg.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => None,
        };
    }
    let kind = nullish(cur)?;
    Some(if set {
        format!("TypeError: Cannot set properties of {kind} (setting '{leaf}')")
    } else {
        "TypeError: Cannot convert undefined or null to object".to_owned()
    })
}

fn memory_child<'a>(v: &'a mut Value, seg: &str) -> Option<&'a mut Value> {
    let child = match v {
        Value::Array(items) => items.get_mut(seg.parse::<usize>().ok()?),
        Value::Object(obj) => obj.get_mut(seg),
        _ => None,
    }?;
    (child.is_object() || child.is_array()).then_some(child)
}

fn set_memory_child(parent: &mut Value, key: &str, value: Option<Value>) {
    match parent {
        Value::Array(items) => {
            // A hole-filled array this long would serialize past the memory limit anyway.
            let Some(idx) = key.parse::<usize>().ok().filter(|&i| i < RAW_MEMORY_MAX_BYTES / 5)
            else {
                return;
            };
            let null = Value::Static(simd_json::StaticNode::Null);
            if let Some(v) = value {
                if idx >= items.len() {
                    items.resize(idx + 1, null);
                }
                items[idx] = v;
            } else if let Some(slot) = items.get_mut(idx) {
                *slot = null;
            }
        }
        Value::Object(obj) => match value {
            Some(v) => {
                obj.insert(key.to_owned(), v);
            }
            None => {
                obj.remove(key);
            }
        },
        _ => {}
    }
}

struct ServerInner {
    config: ServerConfig,
    wasm_engine: WasmEngine,
    world: RwLock<World>,
    bots: Mutex<BTreeMap<UserId, SeatedBot>>,
    seated_wasm: RwLock<BTreeMap<UserId, WasmDigest>>,
    user_branches: RwLock<BTreeMap<UserId, UserCodeBranches>>,
    user_memories: RwLock<BTreeMap<UserId, Vec<u8>>>,
    user_segments: RwLock<BTreeMap<UserId, BTreeMap<u8, String>>>,
    user_active_segments: RwLock<BTreeMap<UserId, Vec<u8>>>,
    user_public_segments: RwLock<BTreeMap<UserId, BTreeSet<u8>>>,
    user_default_public_segment: RwLock<BTreeMap<UserId, u8>>,
    user_foreign_requests: RwLock<BTreeMap<UserId, (String, Option<u8>)>>,
    room_visuals: RwLock<BTreeMap<UserId, BTreeMap<String, String>>>,
    map_visuals: RwLock<BTreeMap<UserId, String>>,
    last_client_room_visuals: Mutex<BTreeMap<(u64, RoomName), String>>,
    last_client_private_says: Mutex<BTreeMap<(u64, RoomName), BTreeMap<String, Value>>>,
    last_user_map_visuals: Mutex<BTreeMap<UserId, String>>,
    tokens: RwLock<BTreeMap<String, UserId>>,
    passwords: RwLock<BTreeMap<UserId, [u8; 48]>>,
    emails: RwLock<BTreeMap<String, UserId>>,
    user_badges: RwLock<BTreeMap<UserId, Value>>,
    user_notify_prefs: RwLock<BTreeMap<UserId, Value>>,
    branch_timestamps: RwLock<BTreeMap<(UserId, String), u64>>,
    messages: Mutex<Vec<UserMessage>>,
    next_message_seq: AtomicU64,
    extras_dirty: AtomicBool,
    room_history: Mutex<BTreeMap<(u32, RoomName), RoomHistoryChunk>>,
    hub: Mutex<SubscriptionHub>,
    diffs: Mutex<RoomDiffTracker>,
    recent_logs: Mutex<BTreeMap<UserId, Vec<String>>>,
    pending_console: Mutex<BTreeMap<UserId, Vec<String>>>,
    pending_memory_edits: Mutex<BTreeMap<UserId, Vec<MemoryEdit>>>,
    /// Segments written over HTTP since this tick's bots started; they win over the bots' saves.
    http_segment_writes: Mutex<BTreeSet<(UserId, u8)>>,
    pending_ui_intents: Mutex<RoomIntentsMap>,
    pending_ui_globals: Mutex<GlobalIntentsVec>,
    dirty_rooms: Mutex<BTreeSet<RoomName>>,
    dirty_memories: Mutex<BTreeSet<UserId>>,
    dirty_segments: Mutex<BTreeSet<UserId>>,
    last_tick_ms: AtomicU64,
    last_tick_at: Mutex<Option<Instant>>,
    persisted_once: AtomicBool,
    store: Option<Mutex<WorldStore>>,
}

impl ServerState {
    pub fn new(
        initial_world: World,
        store: Option<WorldStore>,
        config: ServerConfig,
    ) -> Result<Self, ServerError> {
        let wasm_engine = WasmEngine::new()?;
        let mut world = initial_world;
        let mut tokens = BTreeMap::new();
        let mut passwords = BTreeMap::new();
        let mut emails = BTreeMap::new();
        let mut bots = BTreeMap::new();
        let mut seated_wasm = BTreeMap::new();
        let mut user_branches = BTreeMap::new();
        let mut user_memories = BTreeMap::new();
        let mut user_segments = BTreeMap::new();
        let mut user_active_segments = BTreeMap::new();
        let mut user_public_segments = BTreeMap::new();
        let mut user_default_public_segment = BTreeMap::new();
        let mut user_foreign_requests = BTreeMap::new();

        let mut loaded_from_db = false;
        let mut extras = PersistedUserExtras::default();
        if let Some(ref db) = store {
            extras = db.load_user_extras()?;
            if let Some(saved) = db.load_world()? {
                world = saved;
                loaded_from_db = true;
            }
            for (tok, uid) in db.load_tokens()? {
                tokens.insert(tok, uid);
            }
            for (uid, rec) in db.list_passwords()? {
                passwords.insert(uid, rec);
            }
            for (email, uid) in db.list_emails()? {
                emails.insert(email, uid);
            }
            for (uid, mem) in db.list_user_memories()? {
                user_memories.insert(uid, mem);
            }
            load_persisted_segments(
                db,
                &mut user_segments,
                &mut user_active_segments,
                &mut user_public_segments,
                &mut user_default_public_segment,
                &mut user_foreign_requests,
            )?;
            reload_persisted_bots(
                db,
                &wasm_engine,
                &config,
                &world,
                &mut bots,
                &mut seated_wasm,
                &mut user_branches,
            )?;
            seed_all_v8_segments(&bots, &user_segments, &user_active_segments);
        }

        Ok(Self {
            inner: Arc::new(ServerInner {
                config,
                wasm_engine,
                world: RwLock::new(world),
                bots: Mutex::new(bots),
                seated_wasm: RwLock::new(seated_wasm),
                user_branches: RwLock::new(user_branches),
                user_memories: RwLock::new(user_memories),
                user_segments: RwLock::new(user_segments),
                user_active_segments: RwLock::new(user_active_segments),
                user_public_segments: RwLock::new(user_public_segments),
                user_default_public_segment: RwLock::new(user_default_public_segment),
                user_foreign_requests: RwLock::new(user_foreign_requests),
                room_visuals: RwLock::new(BTreeMap::new()),
                map_visuals: RwLock::new(BTreeMap::new()),
                last_client_room_visuals: Mutex::new(BTreeMap::new()),
                last_client_private_says: Mutex::new(BTreeMap::new()),
                last_user_map_visuals: Mutex::new(BTreeMap::new()),
                tokens: RwLock::new(tokens),
                passwords: RwLock::new(passwords),
                emails: RwLock::new(emails),
                user_badges: RwLock::new(decode_json_entries(extras.badges)),
                user_notify_prefs: RwLock::new(decode_json_entries(extras.notify_prefs)),
                branch_timestamps: RwLock::new(
                    extras.branch_timestamps.into_iter().map(|(u, b, t)| ((u, b), t)).collect(),
                ),
                messages: Mutex::new(extras.messages),
                next_message_seq: AtomicU64::new(extras.next_message_seq.max(1)),
                extras_dirty: AtomicBool::new(false),
                room_history: Mutex::new(BTreeMap::new()),
                hub: Mutex::new(SubscriptionHub::default()),
                diffs: Mutex::new(RoomDiffTracker::default()),
                recent_logs: Mutex::new(BTreeMap::new()),
                pending_console: Mutex::new(BTreeMap::new()),
                pending_memory_edits: Mutex::new(BTreeMap::new()),
                http_segment_writes: Mutex::new(BTreeSet::new()),
                pending_ui_intents: Mutex::new(BTreeMap::new()),
                pending_ui_globals: Mutex::new(Vec::new()),
                dirty_rooms: Mutex::new(BTreeSet::new()),
                dirty_memories: Mutex::new(BTreeSet::new()),
                dirty_segments: Mutex::new(BTreeSet::new()),
                last_tick_ms: AtomicU64::new(200),
                last_tick_at: Mutex::new(None),
                persisted_once: AtomicBool::new(loaded_from_db),
                store: store.map(Mutex::new),
            }),
        })
    }

    #[must_use]
    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    #[must_use]
    pub fn time(&self) -> u32 {
        self.inner.world.read().map_or(0, |w| w.time)
    }

    #[must_use]
    pub fn last_tick_duration_ms(&self) -> u64 {
        self.inner.last_tick_ms.load(Ordering::Relaxed)
    }

    pub fn with_world<T>(&self, f: impl FnOnce(&World) -> T) -> Option<T> {
        self.inner.world.read().ok().map(|w| f(&w))
    }

    #[must_use]
    pub fn world_clone(&self) -> World {
        self.inner.world.read().map_or_default(|w| w.clone())
    }

    /// Replaces the server's live world state from an external simulator driver
    /// (e.g. a native `--watch` soak loop) and pushes incremental diffs to subscribed clients.
    pub fn sync_world_snapshot(&self, snapshot: World) {
        self.sync_world_with_visuals(snapshot, BTreeMap::new());
    }

    /// Replaces the live world state and room visuals, pushing diffs to subscribed clients.
    pub fn sync_world_with_visuals(
        &self,
        snapshot: World,
        visuals: BTreeMap<UserId, BTreeMap<String, String>>,
    ) {
        let time = snapshot.time;
        if let Ok(mut world) = self.inner.world.write() {
            let mut touched: BTreeSet<RoomName> = world.rooms.keys().copied().collect();
            touched.extend(snapshot.rooms.keys().copied());
            *world = snapshot;
            if let Ok(mut dirty) = self.inner.dirty_rooms.lock() {
                dirty.extend(touched);
            }
        }
        if !visuals.is_empty()
            && let Ok(mut rv) = self.inner.room_visuals.write()
        {
            *rv = visuals;
        }
        self.publish_observed_room_diffs(time);
    }

    pub fn seat_native_bot(
        &self,
        user: UserId,
        username: &str,
        bot: Box<dyn overtick_engine::Bot + Send>,
    ) {
        if let Ok(mut world) = self.inner.world.write() {
            world.register_user(user, username);
        }
        if let Ok(mut bots) = self.inner.bots.lock() {
            bots.insert(user, SeatedBot::Native(bot));
        }
        self.set_seated_wasm(user, None);
    }

    pub fn upload_user_wasm(&self, user: UserId, wasm_bytes: &[u8]) -> Result<(), ServerError> {
        let module = self.inner.wasm_engine.compile(wasm_bytes)?;
        let inst = module.instantiate(self.inner.config.sandbox)?;
        if let Ok(mut bots) = self.inner.bots.lock() {
            bots.insert(user, SeatedBot::Wasm(Box::new(inst)));
        }
        self.set_seated_wasm(user, Some(WasmDigest::of(wasm_bytes)));
        if let Ok(mut map) = self.inner.user_branches.write() {
            map.remove(&user);
        }
        if let Some(ref db_lock) = self.inner.store
            && let Ok(db) = db_lock.lock()
        {
            db.save_user_wasm(user, wasm_bytes)?;
        }
        self.publish_code_update(user, DEFAULT_BRANCH, &BTreeMap::new(), now_epoch_ms(), None);
        Ok(())
    }

    pub fn upload_user_js(
        &self,
        user: UserId,
        modules: &BTreeMap<String, String>,
    ) -> Result<(), ServerError> {
        let bundle: BTreeMap<String, JsModule> =
            modules.iter().map(|(k, v)| (k.clone(), JsModule::Text(v.clone()))).collect();
        self.upload_user_js_bundle(user, &bundle)
    }

    pub fn upload_user_js_bundle(
        &self,
        user: UserId,
        modules: &BTreeMap<String, JsModule>,
    ) -> Result<(), ServerError> {
        let active = self.active_branch_name(user);
        self.upload_user_js_branch(user, &active, modules)
    }

    pub fn upload_user_js_branch(
        &self,
        user: UserId,
        branch: &str,
        modules: &BTreeMap<String, JsModule>,
    ) -> Result<(), ServerError> {
        let patch: BTreeMap<String, Option<JsModule>> =
            modules.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
        self.upload_user_js_branch_patch(user, branch, &patch, None).map(|_| ())
    }

    /// Replaces `branch`'s modules (`null` entries are dropped) and returns the upload timestamp;
    /// `hash` is the client's `_hash`, echoed on `user:<id>/code`.
    pub fn upload_user_js_branch_patch(
        &self,
        user: UserId,
        branch: &str,
        patch: &BTreeMap<String, Option<JsModule>>,
        hash: Option<Value>,
    ) -> Result<u64, ServerError> {
        let bname = validate_branch_name(branch)?;
        let merged: BTreeMap<String, JsModule> =
            patch.iter().filter_map(|(k, v)| v.clone().map(|m| (k.clone(), m))).collect();
        let (is_active, snapshot) = {
            let mut map =
                self.inner.user_branches.write().map_err(|_| ServerError::LockPoisoned)?;
            let entry = map.entry(user).or_insert_with(|| new_user_branches(bname));
            if entry.active_branch.is_empty() {
                entry.active_branch = bname.to_owned();
            }
            entry.branches.insert(bname.to_owned(), merged.clone());
            (entry.active_branch == bname, entry.clone())
        };
        let ts_ms = now_epoch_ms();
        if let Ok(mut ts) = self.inner.branch_timestamps.write() {
            ts.insert((user, bname.to_owned()), ts_ms);
        }
        self.mark_extras_dirty();
        if is_active {
            self.seat_active_js_branch(user, &merged)?;
        }
        self.persist_branches(user, &snapshot, is_active.then_some(&merged))?;
        self.publish_code_update(user, bname, &merged, ts_ms, hash);
        Ok(ts_ms)
    }

    fn seat_active_js_branch(
        &self,
        user: UserId,
        merged: &BTreeMap<String, JsModule>,
    ) -> Result<(), ServerError> {
        if matches!(merged.get("main"), Some(JsModule::Text(_))) {
            let inst = V8BotWorker::spawn_bundle(merged.clone(), self.inner.config.v8_sandbox)?;
            self.seed_worker_state(user, &inst);
            if let Ok(mut bots) = self.inner.bots.lock() {
                bots.insert(user, SeatedBot::V8(inst));
            }
        } else if let Ok(mut bots) = self.inner.bots.lock() {
            bots.remove(&user);
        }
        self.set_seated_wasm(user, None);
        Ok(())
    }

    fn persist_branches(
        &self,
        user: UserId,
        snapshot: &UserCodeBranches,
        active_modules: Option<&BTreeMap<String, JsModule>>,
    ) -> Result<(), ServerError> {
        if let Some(ref db_lock) = self.inner.store
            && let Ok(db) = db_lock.lock()
        {
            db.save_user_branches(user, snapshot)?;
            if let Some(modules) = active_modules {
                db.save_user_js(user, modules)?;
            }
        }
        Ok(())
    }

    fn publish_code_update(
        &self,
        user: UserId,
        branch: &str,
        modules: &BTreeMap<String, JsModule>,
        timestamp: u64,
        hash: Option<Value>,
    ) {
        let mut payload = simd_json::json!({
            "branch": branch,
            "modules": simd_json::serde::to_owned_value(modules).unwrap_or_else(|_| Value::object()),
            "timestamp": timestamp,
        });
        if let Some(h) = hash {
            let _ = payload.insert("hash", h);
        }
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.publish_code(user, &payload);
        }
    }

    #[must_use]
    pub fn branch_timestamp(&self, user: UserId, branch: &str) -> u64 {
        self.inner
            .branch_timestamps
            .read()
            .ok()
            .and_then(|m| m.get(&(user, branch.to_owned())).copied())
            .unwrap_or(0)
    }

    #[must_use]
    pub fn active_branch_name(&self, user: UserId) -> String {
        self.inner
            .user_branches
            .read()
            .ok()
            .and_then(|m| m.get(&user).map(|b| b.active_branch.clone()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_BRANCH.to_owned())
    }

    /// Resolves official branch selectors: `$activeWorld` (the default), `$activeSim`, or a
    /// literal name. Returns `None` when no such branch exists.
    #[must_use]
    pub fn resolve_branch(&self, user: UserId, spec: Option<&str>) -> Option<String> {
        let map = self.inner.user_branches.read().ok()?;
        let entry = map.get(&user);
        let name = match spec.filter(|s| !s.is_empty()).unwrap_or("$activeWorld") {
            "$activeWorld" => entry.map_or(DEFAULT_BRANCH, |e| e.active_branch.as_str()),
            "$activeSim" => entry.map_or(DEFAULT_BRANCH, |e| e.active_sim.as_str()),
            s if s.starts_with('$') => return None,
            s => s,
        };
        let exists = entry.map_or(name == DEFAULT_BRANCH, |e| e.branches.contains_key(name));
        exists.then(|| name.to_owned())
    }

    /// Returns `(activeWorld, activeSim, branch names)`.
    #[must_use]
    pub fn user_branches_info(&self, user: UserId) -> (String, String, Vec<String>) {
        let fallback = default_user_branches();
        let map = self.inner.user_branches.read();
        let entry = map.as_ref().ok().and_then(|m| m.get(&user)).unwrap_or(&fallback);
        (
            entry.active_branch.clone(),
            entry.active_sim.clone(),
            entry.branches.keys().cloned().collect(),
        )
    }

    /// Read apart from `bots`, which stays locked while the bots run.
    #[must_use]
    pub fn seated_wasm(&self, user: UserId) -> Option<WasmDigest> {
        self.inner.seated_wasm.read().ok()?.get(&user).cloned()
    }

    fn set_seated_wasm(&self, user: UserId, digest: Option<WasmDigest>) {
        if let Ok(mut map) = self.inner.seated_wasm.write() {
            match digest {
                Some(d) => map.insert(user, d),
                None => map.remove(&user),
            };
        }
    }

    pub fn user_js_branch_modules(
        &self,
        user: UserId,
        branch: Option<&str>,
    ) -> (String, BTreeMap<String, JsModule>) {
        let fallback = default_user_branches();
        let map = self.inner.user_branches.read();
        let entry = map.as_ref().ok().and_then(|m| m.get(&user)).unwrap_or(&fallback);
        let target = branch.unwrap_or(&entry.active_branch);
        let mods = entry.branches.get(target).cloned().unwrap_or_default();
        (target.to_owned(), mods)
    }

    /// Official `clone-branch`: a missing source falls back to `default_modules` or `{main: ''}`.
    pub fn clone_user_branch(
        &self,
        user: UserId,
        src_branch: Option<&str>,
        new_name: &str,
        default_modules: Option<BTreeMap<String, JsModule>>,
    ) -> Result<u64, ServerError> {
        let src = src_branch.filter(|s| !s.is_empty());
        if src.is_some_and(|s| s.chars().count() > 30) {
            return Err(ServerError::InvalidBranchName);
        }
        let dst = validate_branch_name(new_name)?.to_owned();
        let (mods, snapshot) = {
            let mut map =
                self.inner.user_branches.write().map_err(|_| ServerError::LockPoisoned)?;
            let entry = map.entry(user).or_insert_with(default_user_branches);
            if !entry.branches.contains_key(&dst)
                && !is_tutorial_branch(&dst)
                && entry.branches.len() >= MAX_BRANCHES
            {
                return Err(ServerError::TooManyBranches);
            }
            let mods = src
                .and_then(|s| entry.branches.get(s).cloned())
                .or(default_modules)
                .unwrap_or_else(empty_main_module);
            entry.branches.insert(dst.clone(), mods.clone());
            (mods, entry.clone())
        };
        let ts_ms = now_epoch_ms();
        if let Ok(mut ts) = self.inner.branch_timestamps.write() {
            ts.insert((user, dst.clone()), ts_ms);
        }
        self.mark_extras_dirty();
        self.persist_branches(user, &snapshot, None)?;
        self.publish_code_update(user, &dst, &mods, ts_ms, None);
        Ok(ts_ms)
    }

    /// Official `delete-branch` silently keeps branches flagged `activeWorld`/`activeSim`.
    pub fn delete_user_branch(&self, user: UserId, branch: &str) -> Result<(), ServerError> {
        let snapshot = {
            let mut map =
                self.inner.user_branches.write().map_err(|_| ServerError::LockPoisoned)?;
            let Some(entry) = map.get_mut(&user) else {
                return Ok(());
            };
            if entry.active_branch == branch
                || entry.active_sim == branch
                || entry.branches.remove(branch).is_none()
            {
                return Ok(());
            }
            entry.clone()
        };
        self.persist_branches(user, &snapshot, None)
    }

    pub fn set_active_branch(&self, user: UserId, branch: &str) -> Result<(), ServerError> {
        self.set_active_branch_named(user, branch, false)
    }

    /// Flags `branch` as `activeSim` (`sim == true`) or `activeWorld`, re-seating the world bot.
    pub fn set_active_branch_named(
        &self,
        user: UserId,
        branch: &str,
        sim: bool,
    ) -> Result<(), ServerError> {
        let (modules, snapshot) = {
            let mut map =
                self.inner.user_branches.write().map_err(|_| ServerError::LockPoisoned)?;
            let entry = map.entry(user).or_insert_with(default_user_branches);
            let mods = entry.branches.get(branch).cloned().ok_or(ServerError::BranchNotFound)?;
            if sim {
                entry.active_sim = branch.to_owned();
            } else {
                entry.active_branch = branch.to_owned();
            }
            (mods, entry.clone())
        };
        if !sim {
            let inst = V8BotWorker::spawn_bundle(modules.clone(), self.inner.config.v8_sandbox)?;
            self.seed_worker_state(user, &inst);
            if let Ok(mut bots) = self.inner.bots.lock() {
                bots.insert(user, SeatedBot::V8(inst));
            }
            self.set_seated_wasm(user, None);
        }
        self.persist_branches(user, &snapshot, (!sim).then_some(&modules))?;
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.publish_active_branch(user, branch, if sim { "activeSim" } else { "activeWorld" });
        }
        Ok(())
    }

    fn seed_worker_state(&self, user: UserId, worker: &V8BotWorker) {
        let segs = self
            .inner
            .user_segments
            .read()
            .ok()
            .and_then(|m| m.get(&user).cloned())
            .unwrap_or_default();
        let active =
            self.inner.user_active_segments.read().ok().and_then(|m| m.get(&user).cloned());
        if !segs.is_empty() || active.is_some() {
            worker.sync_segments(segs, active);
        }
        if let Ok(world) = self.inner.world.read()
            && let Some(u) = world.users.get(&user)
        {
            worker.set_cpu_bucket(u.cpu_bucket());
        }
    }

    fn issue_token(&self, user_id: UserId) -> Result<String, ServerError> {
        let token = auth::generate_token();
        self.grant_token(&token, user_id)?;
        Ok(token)
    }

    /// Makes `token` sign in as `user_id`: a tool seating its own world can hand a viewer a fixed one.
    pub fn grant_token(&self, token: &str, user_id: UserId) -> Result<(), ServerError> {
        if let Ok(mut tokens) = self.inner.tokens.write() {
            tokens.insert(token.to_owned(), user_id);
        }
        if let Some(ref db_lock) = self.inner.store
            && let Ok(db) = db_lock.lock()
        {
            db.save_token(token, user_id)?;
        }
        Ok(())
    }

    /// Registers a new user with a salted PBKDF2 password hash and returns `(UserId, token)`.
    pub fn register_user_with_password(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(UserId, String), ServerError> {
        self.register_user_with_password_and_email(username, None, password)
    }

    /// Registers a new user with optional email + salted PBKDF2 password hash, committing
    /// `META_TABLE`, password, email, and auth token atomically in a single `redb` transaction.
    pub fn register_user_with_password_and_email(
        &self,
        username: &str,
        email: Option<&str>,
        password: &str,
    ) -> Result<(UserId, String), ServerError> {
        let trimmed = username.trim();
        if trimmed.is_empty() || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        if password.is_empty() {
            return Err(ServerError::WeakPassword);
        }
        let email_norm =
            email.map(str::trim).filter(|e| !e.is_empty()).map(str::to_ascii_lowercase);
        if let Some(ref em) = email_norm
            && self.inner.emails.read().is_ok_and(|m| m.contains_key(em))
        {
            return Err(ServerError::UserAlreadyExists);
        }
        let (user_id, world_snap) = {
            let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
            if world.users.values().any(|u| u.username.eq_ignore_ascii_case(trimmed)) {
                return Err(ServerError::UserAlreadyExists);
            }
            let next_id = world.users.keys().map(|u| u.0).max().unwrap_or(9).max(9) + 1;
            let uid = UserId(next_id);
            world.register_user(uid, trimmed);
            (uid, world.clone())
        };
        let record = auth::hash_password(password);
        let token = auth::generate_token();
        self.persist_new_user_atomic(
            &world_snap,
            user_id,
            Some(&record),
            email_norm.as_deref(),
            &token,
        )?;
        self.store_registered_credentials(user_id, record, email_norm, token.clone());
        Ok((user_id, token))
    }

    fn persist_new_user_atomic(
        &self,
        world_snap: &World,
        user_id: UserId,
        password_record: Option<&[u8; 48]>,
        email_lower: Option<&str>,
        token: &str,
    ) -> Result<(), ServerError> {
        let Some(ref db_lock) = self.inner.store else {
            return Ok(());
        };
        let Ok(db) = db_lock.lock() else {
            return Err(ServerError::LockPoisoned);
        };
        let already_persisted = self.inner.persisted_once.load(Ordering::Acquire);
        let dirty = if already_persisted {
            Some(take_set(&self.inner.dirty_rooms))
        } else {
            if let Ok(mut d) = self.inner.dirty_rooms.lock() {
                d.clear();
            }
            None
        };
        if let Err(err) = db.save_new_user_atomic(
            world_snap,
            dirty.as_ref(),
            user_id,
            password_record,
            email_lower,
            token,
        ) {
            if let Some(d) = dirty {
                extend_set(&self.inner.dirty_rooms, d);
            }
            return Err(err.into());
        }
        self.inner.persisted_once.store(true, Ordering::Release);
        Ok(())
    }

    fn store_registered_credentials(
        &self,
        user_id: UserId,
        record: [u8; 48],
        email_norm: Option<String>,
        token: String,
    ) {
        if let Ok(mut pws) = self.inner.passwords.write() {
            pws.insert(user_id, record);
        }
        if let Some(em) = email_norm
            && let Ok(mut ems) = self.inner.emails.write()
        {
            ems.insert(em, user_id);
        }
        if let Ok(mut tokens) = self.inner.tokens.write() {
            tokens.insert(token, user_id);
        }
    }

    /// Authenticates an existing user against their stored password hash and returns `(UserId, token)`.
    pub fn signin_with_password(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(UserId, String), ServerError> {
        let uid =
            self.authenticate_basic(username, password).ok_or(ServerError::InvalidCredentials)?;
        let token = self.issue_token(uid)?;
        Ok((uid, token))
    }

    /// Verifies HTTP Basic Auth (`username` or `email`, `password`) against stored password hashes.
    #[must_use]
    pub fn authenticate_basic(&self, username: &str, password: &str) -> Option<UserId> {
        let trimmed = username.trim();
        let uid = {
            let world = self.inner.world.read().ok()?;
            world.users.values().find(|u| u.username.eq_ignore_ascii_case(trimmed)).map(|u| u.id)
        }
        .or_else(|| {
            let lower = trimmed.to_ascii_lowercase();
            self.inner.emails.read().ok()?.get(&lower).copied()
        })?;
        let record = self.inner.passwords.read().ok()?.get(&uid).copied()?;
        auth::verify_password(password, &record).then_some(uid)
    }

    #[must_use]
    pub fn email_exists(&self, email: &str) -> bool {
        let lower = email.trim().to_ascii_lowercase();
        self.inner.emails.read().is_ok_and(|m| m.contains_key(&lower))
    }

    /// Sets or updates a user's password hash (useful when seeding pre-registered accounts).
    pub fn set_user_password(&self, user: UserId, password: &str) -> Result<(), ServerError> {
        if password.is_empty() {
            return Err(ServerError::WeakPassword);
        }
        let record = auth::hash_password(password);
        if let Ok(mut pws) = self.inner.passwords.write() {
            pws.insert(user, record);
        }
        if let Some(ref db_lock) = self.inner.store
            && let Ok(db) = db_lock.lock()
        {
            db.save_password(user, &record)?;
        }
        Ok(())
    }

    /// Registers a new user (or signs in an existing username in Rust harness/test code)
    /// and returns `(UserId, random_token)`.
    pub fn register_or_signin(&self, username: &str) -> Result<(UserId, String), ServerError> {
        let trimmed = username.trim();
        if trimmed.is_empty() || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        let (user_id, created_snap) = {
            let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
            if let Some(existing) =
                world.users.values().find(|u| u.username.eq_ignore_ascii_case(trimmed))
            {
                (existing.id, None)
            } else {
                let next_id = world.users.keys().map(|u| u.0).max().unwrap_or(9).max(9) + 1;
                let uid = UserId(next_id);
                world.register_user(uid, trimmed);
                (uid, Some(world.clone()))
            }
        };
        if let Some(world_snap) = created_snap {
            let token = auth::generate_token();
            self.persist_new_user_atomic(&world_snap, user_id, None, None, &token)?;
            if let Ok(mut tokens) = self.inner.tokens.write() {
                tokens.insert(token.clone(), user_id);
            }
            return Ok((user_id, token));
        }
        let token = self.issue_token(user_id)?;
        Ok((user_id, token))
    }

    #[must_use]
    pub fn authenticate(&self, token: &str) -> Option<UserId> {
        self.inner.tokens.read().ok()?.get(token).copied()
    }

    /// Authenticates strictly by `X-Token` (matching official `@screeps/backend` `passport-token`,
    /// where clients frequently send `X-Username: <token>` or an email/user id).
    #[must_use]
    pub fn authenticate_with_username(
        &self,
        token: &str,
        _expected_username: Option<&str>,
    ) -> Option<UserId> {
        self.authenticate(token)
    }

    #[must_use]
    pub fn room_terrain_encoded(&self, room: RoomName) -> Option<String> {
        let world = self.inner.world.read().ok()?;
        world.rooms.get(&room).map(|r| r.terrain.to_screeps_str())
    }

    #[must_use]
    pub fn room_objects_json(&self, room: RoomName) -> Option<Vec<Value>> {
        let world = self.inner.world.read().ok()?;
        let state = world.rooms.get(&room)?;
        Some(serialize_room_objects(state).into_values().collect())
    }

    #[must_use]
    pub fn room_objects_and_users(&self, room: RoomName) -> Option<(Vec<Value>, Map)> {
        self.room_objects_and_users_for_viewer(room, None)
    }

    #[must_use]
    pub fn room_objects_and_users_for_viewer(
        &self,
        room: RoomName,
        viewer: Option<UserId>,
    ) -> Option<(Vec<Value>, Map)> {
        let world = self.inner.world.read().ok()?;
        let state = world.rooms.get(&room)?;
        let objects = serialize_room_objects_for_viewer(state, viewer).into_values().collect();
        let badges = self.inner.user_badges.read().map_or_default(|b| b.clone());
        let users = collect_room_users_with_badges(&world, state, &badges);
        Some((objects, users))
    }

    #[must_use]
    pub fn recent_logs(&self, user: UserId) -> Vec<String> {
        self.inner.recent_logs.lock().ok().and_then(|m| m.get(&user).cloned()).unwrap_or_default()
    }

    /// Returns `false` when the user's queue is full and `expression` was not queued.
    pub fn queue_console(&self, user: UserId, expression: String) -> bool {
        let Ok(mut q) = self.inner.pending_console.lock() else {
            return false;
        };
        let entry = q.entry(user).or_default();
        let fits = entry.len() < 32;
        if fits {
            entry.push(expression);
        }
        fits
    }

    /// Official `/api/version` `users`: non-bot accounts with running code.
    #[must_use]
    pub fn player_count(&self) -> usize {
        self.inner
            .bots
            .lock()
            .map_or(0, |b| b.values().filter(|bot| !matches!(bot, SeatedBot::Native(_))).count())
    }

    fn take_console_queue(&self, user: UserId) -> Vec<String> {
        self.inner.pending_console.lock().ok().and_then(|mut q| q.remove(&user)).unwrap_or_default()
    }

    #[must_use]
    pub fn raw_memory(&self, user: UserId) -> Vec<u8> {
        self.inner.user_memories.read().ok().and_then(|m| m.get(&user).cloned()).unwrap_or_default()
    }

    /// Official `POST /user/memory` queues a hidden console expression, so the edit composes
    /// with the script's own writes; here it is applied before the next tick's bots run.
    pub fn queue_memory_edit(&self, user: UserId, edit: MemoryEdit) -> Result<(), ServerError> {
        let too_large = match &edit {
            MemoryEdit::Replace(Some(v)) | MemoryEdit::Set(_, v) => {
                v.encode().encode_utf16().count() > MEMORY_EDIT_MAX_CHARS
            }
            MemoryEdit::Raw(bytes) => bytes.len() > RAW_MEMORY_MAX_BYTES,
            MemoryEdit::Replace(None) | MemoryEdit::Delete(_) => false,
        };
        if too_large {
            return Err(ServerError::Rejected("memory size is too large"));
        }
        let mut pending =
            self.inner.pending_memory_edits.lock().map_err(|_| ServerError::LockPoisoned)?;
        pending.entry(user).or_default().push(edit);
        Ok(())
    }

    /// Returns each user's console errors from edits that threw.
    fn apply_pending_memory_edits(&self) -> BTreeMap<UserId, Vec<String>> {
        let pending =
            self.inner.pending_memory_edits.lock().map_or_default(|mut p| std::mem::take(&mut *p));
        let mut updates = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for (user, edits) in pending {
            let (raw, errs) = apply_memory_edits(self.raw_memory(user), edits);
            updates.insert(user, raw);
            if !errs.is_empty() {
                errors.insert(user, errs);
            }
        }
        self.apply_updated_memories(updates);
        errors
    }

    #[must_use]
    pub fn get_user_segment(&self, user: UserId, segment: u8) -> Option<String> {
        self.inner.user_segments.read().ok()?.get(&user)?.get(&segment).cloned()
    }

    pub fn set_user_segment(
        &self,
        user: UserId,
        segment: u8,
        data: Option<String>,
    ) -> Result<(), ServerError> {
        if segment >= 100 || data.as_ref().is_some_and(|d| d.encode_utf16().count() > 100 * 1024) {
            return Err(ServerError::MemoryTooLarge);
        }
        if let Ok(mut writes) = self.inner.http_segment_writes.lock() {
            writes.insert((user, segment));
        }
        if let Ok(bots) = self.inner.bots.lock()
            && let Some(SeatedBot::V8(worker)) = bots.get(&user)
        {
            worker.sync_segment_updates(BTreeMap::from([(segment, data.clone())]), None);
        }
        if let Ok(mut segs) = self.inner.user_segments.write() {
            let map = segs.entry(user).or_default();
            match data {
                Some(val) => map.insert(segment, val),
                None => map.remove(&segment),
            };
        }
        if let Ok(mut dirty) = self.inner.dirty_segments.lock() {
            dirty.insert(user);
        }
        Ok(())
    }

    pub fn set_client_user(&self, client_id: u64, user: Option<UserId>) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.set_client_user(client_id, user);
        }
        self.clear_client_room_caches(client_id);
    }

    pub fn clear_client_user_subs(&self, client_id: u64) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_user_channels(client_id);
        }
        self.clear_client_room_caches(client_id);
    }

    fn clear_client_room_caches(&self, client_id: u64) {
        if let Ok(mut last) = self.inner.last_client_room_visuals.lock() {
            last.retain(|&(cid, _), _| cid != client_id);
        }
        if let Ok(mut ls) = self.inner.last_client_private_says.lock() {
            ls.retain(|&(cid, _), _| cid != client_id);
        }
    }

    /// Validates and queues a client UI room intent (used by `POST /api/game/add-object-intent`).
    pub fn queue_ui_intent(
        &self,
        user: UserId,
        room_name: RoomName,
        intent: Intent,
    ) -> Result<(), ServerError> {
        {
            let world = self.inner.world.read().map_err(|_| ServerError::LockPoisoned)?;
            let room = world.rooms.get(&room_name).ok_or(ServerError::RoomNotFound)?;
            let ctx = validation_ctx_for_world(&world);
            validate_visible_intent(
                room,
                &world.rooms,
                world.time,
                user,
                &intent,
                &ctx,
                world.terminal_network.as_ref(),
            )
            .map_err(ServerError::InvalidIntent)?;
        }
        if let Ok(mut q) = self.inner.pending_ui_intents.lock() {
            q.entry(room_name).or_default().push((user, intent));
        }
        Ok(())
    }

    /// Queues UI global intents for the next tick. Only the first is engine-validated now:
    /// later ones (an upgrade sequence) depend on the earlier ones being applied first.
    pub fn queue_ui_global_intents(
        &self,
        user: UserId,
        intents: Vec<GlobalIntent>,
    ) -> Result<(), ServerError> {
        if let Some(first) = intents.first() {
            let world = self.inner.world.read().map_err(|_| ServerError::LockPoisoned)?;
            validate_global_intent(&world, user, first, &GlobalValidationCtx::default())
                .map_err(ServerError::InvalidIntent)?;
        }
        if let Ok(mut q) = self.inner.pending_ui_globals.lock() {
            q.extend(intents.into_iter().map(|i| (user, i)));
        }
        Ok(())
    }

    #[must_use]
    pub fn user_power_creeps(&self, user: UserId) -> Vec<overtick_types::PowerCreepAccount> {
        self.with_world(|w| w.power_creeps.values().filter(|p| p.owner == user).cloned().collect())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn user_power(&self, user: UserId) -> u64 {
        self.with_world(|w| w.users.get(&user).map_or(0, |u| u.power)).unwrap_or(0)
    }

    /// Room holding structure `id`, if any.
    #[must_use]
    pub fn object_room(&self, id: overtick_types::ObjId) -> Option<RoomName> {
        self.with_world(|w| {
            w.rooms.iter().find(|(_, r)| r.structure(id).is_some()).map(|(&n, _)| n)
        })
        .flatten()
    }

    /// Official `set-notify-when-attacked` ownership checks. The flag itself is not modeled
    /// by the engine, so a valid request changes nothing.
    pub fn check_notify_target(
        &self,
        user: UserId,
        id: overtick_types::ObjId,
    ) -> Result<(), ServerError> {
        let world = self.inner.world.read().map_err(|_| ServerError::LockPoisoned)?;
        let found = world.rooms.values().find_map(|r| {
            let owner = r
                .structure(id)
                .map(|s| s.owner)
                .or_else(|| r.creep(id).map(|c| Some(c.owner)))
                .or_else(|| r.power_creeps.iter().find(|p| p.id == id).map(|p| Some(p.owner)))
                .or_else(|| r.sites.iter().find(|s| s.id == id).map(|s| Some(s.owner)))
                .or_else(|| {
                    let ownerless = r.sources.iter().any(|o| o.id == id)
                        || r.minerals.iter().any(|o| o.id == id)
                        || r.deposits.iter().any(|o| o.id == id)
                        || r.resources.iter().any(|o| o.id == id)
                        || r.tombstones.iter().any(|o| o.id == id)
                        || r.ruins.iter().any(|o| o.id == id)
                        || r.nukes.iter().any(|o| o.id == id);
                    ownerless.then_some(None)
                })?;
            Some((owner, r.controller().and_then(|c| c.owner)))
        });
        match found {
            None => Err(ServerError::Rejected("invalid id")),
            Some((Some(owner), _)) if owner != user => Err(ServerError::Rejected("not owner")),
            Some((None, ctrl_owner)) if ctrl_owner != Some(user) => {
                Err(ServerError::Rejected("not controller owner"))
            }
            Some(_) => Ok(()),
        }
    }

    /// Official `create-invader`: a test Invader summoned into a room the user owns or reserves.
    pub fn create_invader(
        &self,
        user: UserId,
        room_name: RoomName,
        pos: Pos,
        role: overtick_engine::InvaderRole,
        size: overtick_engine::InvaderSize,
        boosted: bool,
    ) -> Result<overtick_types::ObjId, ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        let room = world.rooms.get(&room_name).ok_or(ServerError::Rejected("not owned"))?;
        check_invader_room(room, user)?;
        let time = world.time;
        let id = world.alloc_global_id(time);
        let mut body = overtick_engine::invader_body(role, size, boosted, false);
        // Backend `create-invader` boosts every part kind except TOUGH.
        for part in body.iter_mut().filter(|p| p.kind == overtick_types::BodyPartType::Tough) {
            part.boost = None;
        }
        let hits_max = (body.len() as u32) * u32::from(overtick_types::constants::BODYPART_HITS);
        let creep = overtick_types::Creep {
            id,
            name: format!("invader_{room_name}_{time}").into(),
            owner: UserId::INVADER,
            pos,
            body,
            hits: hits_max,
            hits_max,
            fatigue: 0,
            age_time: Some(time + overtick_types::constants::CREEP_LIFE_TIME),
            spawning: false,
            store: Store::with_general_capacity(0),
            say: None,
            stronghold_id: None,
            user_summoned: Some(user),
        };
        world.rooms.get_mut(&room_name).ok_or(ServerError::RoomNotFound)?.creeps.push(creep);
        world.active_rooms.insert(room_name);
        drop(world);
        extend_set(&self.inner.dirty_rooms, BTreeSet::from([room_name]));
        Ok(id)
    }

    pub fn remove_invader(
        &self,
        user: UserId,
        id: overtick_types::ObjId,
    ) -> Result<(), ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        let (&room_name, room) = world
            .rooms
            .iter_mut()
            .find(|(_, r)| r.creep(id).is_some_and(|c| c.user_summoned == Some(user)))
            .ok_or(ServerError::Rejected("invalid object"))?;
        room.creeps.retain(|c| c.id != id);
        drop(world);
        extend_set(&self.inner.dirty_rooms, BTreeSet::from([room_name]));
        Ok(())
    }

    pub fn create_flag_direct(
        &self,
        user: UserId,
        room: RoomName,
        pos: Pos,
        name: &str,
        color: overtick_types::Color,
        secondary_color: overtick_types::Color,
    ) -> Result<String, ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        if !world.rooms.contains_key(&room) {
            return Err(ServerError::RoomNotFound);
        }
        let user_flag_count = world.flags.keys().filter(|(u, _)| *u == user).count();
        let flag_name = if name.is_empty() {
            let mut n = 1u32;
            while world.flags.contains_key(&(user, format!("Flag{n}").into())) {
                n += 1;
            }
            format!("Flag{n}")
        } else {
            if name.encode_utf16().count() > 60 {
                return Err(ServerError::InvalidFlagName);
            }
            name.to_owned()
        };
        let key = (user, flag_name.clone().into());
        if !world.flags.contains_key(&key) && user_flag_count >= 10_000 {
            return Err(ServerError::FlagLimitReached);
        }
        world.flags.insert(
            key,
            overtick_types::Flag {
                name: flag_name.clone().into(),
                owner: user,
                room,
                pos,
                color,
                secondary_color,
            },
        );
        Ok(flag_name)
    }

    pub fn remove_flag_direct(&self, user: UserId, name: &str) -> Result<(), ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        world.flags.remove(&(user, name.into()));
        Ok(())
    }

    pub fn change_flag_color_direct(
        &self,
        user: UserId,
        name: &str,
        color: overtick_types::Color,
        secondary_color: overtick_types::Color,
    ) -> Result<(), ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        if let Some(f) = world.flags.get_mut(&(user, name.into())) {
            f.color = color;
            f.secondary_color = secondary_color;
        }
        Ok(())
    }

    pub fn place_spawn(
        &self,
        user: UserId,
        room_name: RoomName,
        pos: Pos,
        spawn_name: Option<&str>,
    ) -> Result<(), ServerError> {
        let trimmed = spawn_name.map_or("Spawn1", str::trim);
        if trimmed.is_empty() {
            return Err(ServerError::InvalidParams);
        }
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        validate_spawn_world(&world, user, room_name, pos)?;
        let room = world.rooms.get(&room_name).ok_or(ServerError::RoomNotFound)?;
        validate_room_ready_for_spawn(room, pos)?;
        let ruined = room.structures.iter().filter(|s| leaves_spawn_ruin(s)).count();
        let time = world.time;
        let spawn_id = world.alloc_global_id(time);
        let ruin_ids: Vec<ObjId> = (0..ruined).map(|_| world.alloc_global_id(time)).collect();
        let room = world.rooms.get_mut(&room_name).ok_or(ServerError::RoomNotFound)?;
        clear_room_for_new_spawn(room, time, ruin_ids);
        claim_controller(room, user, time)?;
        let mut store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
        store.add(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
        room.structures.push(Structure {
            id: spawn_id,
            pos,
            owner: Some(user),
            hits: SPAWN_HITS,
            hits_max: SPAWN_HITS,
            store,
            off: false,
            data: StructureData::Spawn { name: trimmed.into(), spawning: None },
        });
        world.invader_goal.insert(room_name, NEWBIE_INVADER_GOAL);
        world.active_rooms.insert(room_name);
        if let Ok(mut dirty) = self.inner.dirty_rooms.lock() {
            dirty.insert(room_name);
        }
        Ok(())
    }

    /// Official `getUserWorldStatus`: `empty`, `normal` (a spawn in an owned room), or `lost`.
    #[must_use]
    pub fn user_world_status(&self, user: UserId) -> &'static str {
        self.with_world(|world| {
            if !user_has_any_object(world, user) {
                return "empty";
            }
            let has_active_spawn = world.rooms.values().any(|r| {
                r.controller().is_some_and(|c| c.owner == Some(user))
                    && r.structures.iter().any(|s| {
                        s.owner == Some(user) && s.structure_type() == StructureType::Spawn
                    })
            });
            if has_active_spawn { "normal" } else { "lost" }
        })
        .unwrap_or("empty")
    }

    #[must_use]
    pub fn tracked_diff_rooms(&self) -> usize {
        self.inner.diffs.lock().map_or(0, |d| d.tracked_rooms())
    }

    pub fn alloc_client_id(&self) -> u64 {
        self.inner.hub.lock().map_or(0, |mut h| h.alloc_client_id())
    }

    pub fn subscribe_room(&self, client_id: u64, room: RoomName, tx: ClientTx) -> Option<Value> {
        self.subscribe_room_channel(client_id, room, format!("room:{room}"), tx)
    }

    pub fn subscribe_room_channel(
        &self,
        client_id: u64,
        room: RoomName,
        channel: String,
        tx: ClientTx,
    ) -> Option<Value> {
        self.subscribe_room_for_user(client_id, None, room, channel, tx).ok()
    }

    pub fn subscribe_room_for_user(
        &self,
        client_id: u64,
        authed_user: Option<UserId>,
        room: RoomName,
        channel: String,
        tx: ClientTx,
    ) -> Result<Value, &'static str> {
        let world = self.inner.world.read().map_err(|_| "server unavailable")?;
        if !world.rooms.contains_key(&room) {
            return Err("room not found");
        }
        let active = self
            .inner
            .hub
            .lock()
            .is_ok_and(|mut h| h.subscribe_room(client_id, authed_user, room, channel, tx));
        if !active {
            return Err("subscribe limit reached");
        }
        self.initial_room_frame(&world, client_id, authed_user, room).ok_or("room not found")
    }

    fn initial_room_frame(
        &self,
        world: &World,
        client_id: u64,
        user: Option<UserId>,
        room: RoomName,
    ) -> Option<Value> {
        if let Ok(mut ls) = self.inner.last_client_private_says.lock() {
            let says = user
                .zip(world.rooms.get(&room))
                .map_or_default(|(u, r)| private_says_for_user(r, u));
            if says.is_empty() {
                ls.remove(&(client_id, room));
            } else {
                ls.insert((client_id, room), says);
            }
        }
        let badges = self.inner.user_badges.read().map_or_default(|b| b.clone());
        self.inner.diffs.lock().ok()?.snapshot_for_viewer(world, room, user, &badges)
    }

    pub fn unsubscribe_room(&self, client_id: u64, room: RoomName) {
        if let Ok(mut last) = self.inner.last_client_room_visuals.lock() {
            last.remove(&(client_id, room));
        }
        if let Ok(mut ls) = self.inner.last_client_private_says.lock() {
            ls.remove(&(client_id, room));
        }
        let emptied = self.inner.hub.lock().is_ok_and(|mut h| h.unsubscribe_room(client_id, room));
        if emptied {
            self.evict_room_caches(&[room]);
        }
    }

    #[must_use]
    pub fn user_js_modules(&self, user: UserId) -> BTreeMap<String, JsModule> {
        self.user_js_branch_modules(user, None).1
    }

    /// Official `utils.js` `respawnUser`; market orders are left to expire.
    pub fn respawn_user(&self, user: UserId) -> Result<(), ServerError> {
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        let time = world.time;
        world.power_creeps.retain(|_, pc| pc.owner != user);
        let names: Vec<RoomName> = world.rooms.keys().copied().collect();
        let mut touched = Vec::new();
        for rname in names {
            let ruined = world.rooms.get(&rname).map_or(0, |r| {
                r.structures.iter().filter(|s| leaves_respawn_ruin(s, user)).count()
            });
            let ruin_ids: Vec<ObjId> = (0..ruined).map(|_| world.alloc_global_id(time)).collect();
            if let Some(room) = world.rooms.get_mut(&rname)
                && clear_user_from_room(room, user, time, ruin_ids)
            {
                touched.push(rname);
            }
        }
        world.flags.retain(|(u, _), _| *u != user);
        world.observed_rooms.remove(&user);
        for rname in &touched {
            world.active_rooms.insert(*rname);
        }
        if let Ok(mut dirty) = self.inner.dirty_rooms.lock() {
            dirty.extend(touched);
        }
        Ok(())
    }

    pub fn subscribe_map2(&self, client_id: u64, room: RoomName, tx: ClientTx) -> Option<Value> {
        self.subscribe_map2_channel(client_id, room, format!("roomMap2:{room}"), tx)
    }

    pub fn subscribe_map2_channel(
        &self,
        client_id: u64,
        room: RoomName,
        channel: String,
        tx: ClientTx,
    ) -> Option<Value> {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_map2(client_id, room, channel, tx);
        }
        let world = self.inner.world.read().ok()?;
        let state = world.rooms.get(&room)?;
        Some(serialize_room_map2(state))
    }

    pub fn unsubscribe_map2(&self, client_id: u64, room: RoomName) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_map2(client_id, room);
        }
    }

    pub fn subscribe_console(&self, client_id: u64, user: UserId, tx: ClientTx) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_console(client_id, user, tx);
        }
    }

    pub fn unsubscribe_console(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_console(client_id, user);
        }
    }

    /// Official subscribe sends an immediate `{cpu: 0, memory}` frame when memory exists.
    pub fn subscribe_cpu(&self, client_id: u64, user: UserId, tx: ClientTx) {
        let mem_len = self.raw_memory(user).len();
        if mem_len > 0 {
            let channel = format!("user:{}/cpu", crate::diff::format_user_id(user));
            let _ = tx.unbounded_send(
                simd_json::json!([channel, { "cpu": 0, "memory": mem_len }]).encode(),
            );
        }
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_cpu(client_id, user, tx);
        }
    }

    pub fn unsubscribe_cpu(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_cpu(client_id, user);
        }
    }

    pub fn subscribe_code(&self, client_id: u64, user: UserId, tx: ClientTx) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_code(client_id, user, tx);
        }
    }

    pub fn unsubscribe_code(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_code(client_id, user);
        }
    }

    pub fn subscribe_branch(&self, client_id: u64, user: UserId, tx: ClientTx) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_branch(client_id, user, tx);
        }
    }

    pub fn unsubscribe_branch(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_branch(client_id, user);
        }
    }

    pub fn subscribe_new_message(&self, client_id: u64, user: UserId, tx: ClientTx) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_new_message(client_id, user, tx);
        }
    }

    pub fn unsubscribe_new_message(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_new_message(client_id, user);
        }
    }

    pub fn subscribe_money(&self, client_id: u64, user: UserId, tx: ClientTx) -> f64 {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_money(client_id, user, tx);
        }
        self.with_world(|w| w.users.get(&user).map_or(0.0, |u| (u.credits_milli as f64) / 1000.0))
            .unwrap_or(0.0)
    }

    pub fn unsubscribe_money(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_money(client_id, user);
        }
    }

    pub fn subscribe_map_visual(
        &self,
        client_id: u64,
        user: UserId,
        channel: String,
        tx: ClientTx,
    ) -> Option<String> {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_map_visual(client_id, user, channel, tx);
        }
        let cur = self.inner.map_visuals.read().ok().and_then(|m| m.get(&user).cloned())?;
        if cur.is_empty() {
            return None;
        }
        if let Ok(mut last) = self.inner.last_user_map_visuals.lock() {
            last.insert(user, cur.clone());
        }
        Some(cur)
    }

    pub fn unsubscribe_map_visual(&self, client_id: u64, user: UserId) {
        let still_observed = self.inner.hub.lock().is_ok_and(|mut hub| {
            hub.unsubscribe_map_visual(client_id, user);
            hub.observed_map_visual_users().contains(&user)
        });
        if !still_observed && let Ok(mut last) = self.inner.last_user_map_visuals.lock() {
            last.remove(&user);
        }
    }

    pub fn subscribe_memory(
        &self,
        client_id: u64,
        user: UserId,
        path: String,
        channel: String,
        tx: ClientTx,
    ) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_memory(client_id, user, path, channel, tx);
        }
    }

    pub fn subscribe_resources(&self, client_id: u64, user: UserId, tx: ClientTx) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_resources(client_id, user, tx);
        }
    }

    pub fn unsubscribe_resources(&self, client_id: u64, user: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_resources(client_id, user);
        }
    }

    pub fn subscribe_respondent(
        &self,
        client_id: u64,
        user: UserId,
        respondent: UserId,
        tx: ClientTx,
    ) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.subscribe_respondent(client_id, user, respondent, tx);
        }
    }

    pub fn unsubscribe_respondent(&self, client_id: u64, user: UserId, respondent: UserId) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_respondent(client_id, user, respondent);
        }
    }

    pub fn unsubscribe_memory(&self, client_id: u64, user: UserId, channel: &str) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.unsubscribe_memory(client_id, user, channel);
        }
    }

    pub fn disconnect_client(&self, client_id: u64) {
        self.clear_client_room_caches(client_id);
        let (emptied, active_mv_users) = self.inner.hub.lock().map_or_else(
            |_| (Vec::new(), Vec::new()),
            |mut h| {
                let e = h.remove_client(client_id);
                (e, h.observed_map_visual_users())
            },
        );
        if !emptied.is_empty() {
            self.evict_room_caches(&emptied);
        }
        if let Ok(mut last_mv) = self.inner.last_user_map_visuals.lock() {
            last_mv.retain(|u, _| active_mv_users.contains(u));
        }
    }

    fn evict_room_caches(&self, rooms: &[RoomName]) {
        if let Ok(mut diffs) = self.inner.diffs.lock() {
            for &room in rooms {
                diffs.evict(room);
            }
        }
        if let Ok(mut last) = self.inner.last_client_room_visuals.lock() {
            last.retain(|&(_, r), _| !rooms.contains(&r));
        }
        if let Ok(mut ls) = self.inner.last_client_private_says.lock() {
            ls.retain(|&(_, r), _| !rooms.contains(&r));
        }
    }

    pub fn flush_snapshot(&self) -> Result<(), StorageError> {
        let Some(ref db_lock) = self.inner.store else {
            return Ok(());
        };
        let db = db_lock.lock().map_err(|_| StorageError::LockPoisoned)?;
        let already_persisted = self.inner.persisted_once.load(Ordering::Relaxed);
        // Snapshot world + take dirty sets atomically under `world.read()` so concurrent
        // HTTP writes cannot slip between cloning `world` and clearing dirty markers.
        let (world, taken_dirty_rooms, taken_dirty_mems, taken_dirty_segs, mem_map, seg_map) = {
            let world_guard = self.inner.world.read().map_err(|_| StorageError::LockPoisoned)?;
            let taken_rooms = take_set(&self.inner.dirty_rooms);
            let taken_mems = take_set(&self.inner.dirty_memories);
            let taken_segs = take_set(&self.inner.dirty_segments);
            let mems_to_write = self.collect_memories_to_write(already_persisted, &taken_mems);
            let seg_users = if already_persisted {
                taken_segs.clone()
            } else {
                self.collect_all_segment_users()
            };
            let segs_to_write: BTreeMap<UserId, PersistedUserSegments> =
                seg_users.iter().map(|&uid| (uid, self.snapshot_user_segments(uid))).collect();
            (world_guard.clone(), taken_rooms, taken_mems, taken_segs, mems_to_write, segs_to_write)
        };

        let dirty_arg = already_persisted.then_some(&taken_dirty_rooms);
        if let Err(e) = db.save_world_atomic(&world, dirty_arg, &mem_map, &seg_map) {
            self.restore_dirty_sets(taken_dirty_rooms, taken_dirty_mems, taken_dirty_segs);
            return Err(e);
        }
        if (self.inner.extras_dirty.swap(false, Ordering::Relaxed) || !already_persisted)
            && let Err(e) = db.save_user_extras(&self.snapshot_extras())
        {
            self.mark_extras_dirty();
            return Err(e);
        }
        if !already_persisted {
            self.inner.persisted_once.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn mark_extras_dirty(&self) {
        self.inner.extras_dirty.store(true, Ordering::Relaxed);
    }

    fn snapshot_extras(&self) -> PersistedUserExtras {
        let encode_all = |lock: &RwLock<BTreeMap<UserId, Value>>| {
            lock.read().map_or_default(|m| m.iter().map(|(&u, v)| (u, v.encode())).collect())
        };
        PersistedUserExtras {
            badges: encode_all(&self.inner.user_badges),
            notify_prefs: encode_all(&self.inner.user_notify_prefs),
            branch_timestamps: self
                .inner
                .branch_timestamps
                .read()
                .map_or_default(|m| m.iter().map(|((u, b), &t)| (*u, b.clone(), t)).collect()),
            messages: self.inner.messages.lock().map_or_default(|m| m.clone()),
            next_message_seq: self.inner.next_message_seq.load(Ordering::Relaxed),
        }
    }

    fn collect_memories_to_write(
        &self,
        already_persisted: bool,
        dirty: &BTreeSet<UserId>,
    ) -> BTreeMap<UserId, Vec<u8>> {
        self.inner.user_memories.read().map_or_default(|m| {
            if already_persisted {
                dirty.iter().filter_map(|uid| m.get(uid).map(|v| (*uid, v.clone()))).collect()
            } else {
                m.clone()
            }
        })
    }

    fn collect_all_segment_users(&self) -> BTreeSet<UserId> {
        let mut all = BTreeSet::new();
        extend_keys(&self.inner.user_segments, &mut all);
        extend_keys(&self.inner.user_active_segments, &mut all);
        extend_keys(&self.inner.user_public_segments, &mut all);
        extend_keys(&self.inner.user_default_public_segment, &mut all);
        extend_keys(&self.inner.user_foreign_requests, &mut all);
        all
    }

    fn restore_dirty_sets(
        &self,
        rooms: BTreeSet<RoomName>,
        mems: BTreeSet<UserId>,
        segs: BTreeSet<UserId>,
    ) {
        extend_set(&self.inner.dirty_rooms, rooms);
        extend_set(&self.inner.dirty_memories, mems);
        extend_set(&self.inner.dirty_segments, segs);
    }

    fn snapshot_user_segments(&self, uid: UserId) -> PersistedUserSegments {
        PersistedUserSegments {
            segments: self
                .inner
                .user_segments
                .read()
                .ok()
                .and_then(|m| m.get(&uid).cloned())
                .unwrap_or_default(),
            active_segments: self
                .inner
                .user_active_segments
                .read()
                .ok()
                .and_then(|m| m.get(&uid).cloned())
                .unwrap_or_default(),
            public_segments: self
                .inner
                .user_public_segments
                .read()
                .ok()
                .and_then(|m| m.get(&uid).cloned())
                .unwrap_or_default(),
            default_public_segment: self
                .inner
                .user_default_public_segment
                .read()
                .ok()
                .and_then(|m| m.get(&uid).copied()),
            foreign_request: self
                .inner
                .user_foreign_requests
                .read()
                .ok()
                .and_then(|m| m.get(&uid).cloned()),
        }
    }

    /// Advances the simulation by one tick, runs all seated bots, pushes diffs ONLY for
    /// observed rooms, and persists periodic snapshots. Returns the new `world.time`.
    pub fn step_once(&self) -> u32 {
        self.record_tick_interval();
        let edit_errors = self.apply_pending_memory_edits();
        drop(take_set(&self.inner.http_segment_writes));

        let mut batch = self.run_all_bots();
        for (user, errors) in edit_errors {
            batch.logs_by_user.entry(user).or_default().errors.extend(errors);
        }
        if let Ok(mut ui_q) = self.inner.pending_ui_intents.lock() {
            for (rname, list) in std::mem::take(&mut *ui_q) {
                batch.room_intents.entry(rname).or_default().extend(list);
            }
        }
        if let Ok(mut ui_g) = self.inner.pending_ui_globals.lock() {
            batch.global_intents.append(&mut ui_g);
        }
        self.apply_updated_memories(batch.updated_memories);
        self.apply_segment_updates(
            batch.updated_segments,
            batch.updated_active_segments,
            batch.updated_public_segments,
            batch.updated_default_public_segments,
            batch.updated_foreign_requests,
        );
        let Some((new_time, stepped_rooms)) = self.advance_world_tick(
            &batch.bucket_by_user,
            &batch.room_intents,
            &batch.global_intents,
        ) else {
            return 0;
        };
        self.record_room_history(new_time, &stepped_rooms);
        extend_set(&self.inner.dirty_rooms, stepped_rooms);

        if let Ok(mut vis) = self.inner.room_visuals.write() {
            *vis = batch.visuals;
        }
        if let Ok(mut mvis) = self.inner.map_visuals.write() {
            *mvis = batch.map_visuals;
        }
        self.publish_logs(batch.logs_by_user);
        self.publish_cpu_stats(batch.cpu_by_user);
        self.publish_observed_money();
        self.publish_observed_resources();
        self.publish_observed_memories();
        self.publish_observed_room_diffs(new_time);
        self.publish_observed_map_visuals();

        let interval = self.inner.config.snapshot_interval;
        if interval > 0 && new_time.is_multiple_of(interval) {
            let _ = self.flush_snapshot();
        }
        new_time
    }

    fn record_tick_interval(&self) {
        let now_inst = Instant::now();
        let Ok(mut prev) = self.inner.last_tick_at.lock() else {
            return;
        };
        if let Some(p) = *prev {
            let elapsed = now_inst.saturating_duration_since(p).as_millis() as u64;
            if elapsed > 0 {
                self.inner.last_tick_ms.store(elapsed, Ordering::Relaxed);
            }
        }
        *prev = Some(now_inst);
    }

    fn advance_world_tick(
        &self,
        bucket_by_user: &BTreeMap<UserId, f64>,
        room_intents: &RoomIntentsMap,
        global_intents: &GlobalIntentsVec,
    ) -> Option<(u32, BTreeSet<RoomName>)> {
        let mut world = self.inner.world.write().ok()?;
        for (uid, bucket) in bucket_by_user {
            if let Some(u) = world.users.get_mut(uid) {
                u.cpu_bucket_milli = (bucket.min(CPU_BUCKET_SIZE) * 1000.0).round() as i64;
            }
        }
        let old_time = world.time;
        let mut touched: BTreeSet<RoomName> = world.active_rooms.clone();
        touched.extend(room_intents.keys().copied());
        touched.extend(
            world
                .scheduled_wakes
                .iter()
                .filter(|&(_, &wake_at)| wake_at <= old_time)
                .map(|(&r, _)| r),
        );
        let track_all_changes = self.inner.config.enable_director
            || self.inner.config.enable_season12
            || !global_intents.is_empty();
        if !global_intents.is_empty() {
            collect_global_intent_rooms(&world, global_intents, &mut touched);
        }
        let before_sigs = track_all_changes.then(|| snapshot_room_sigs(&world));
        step_world_with_configured_mods(
            &mut world,
            self.inner.config.enable_director,
            self.inner.config.enable_season12,
            room_intents,
            global_intents,
        );
        touched.extend(world.active_rooms.iter().copied());
        if let Some(before) = before_sigs {
            let after = snapshot_room_sigs(&world);
            touched.extend(
                after.into_iter().filter(|(rn, sig)| before.get(rn) != Some(sig)).map(|(rn, _)| rn),
            );
        }
        Some((world.time, touched))
    }

    fn apply_updated_memories(&self, updates: BTreeMap<UserId, Vec<u8>>) {
        if updates.is_empty() {
            return;
        }
        if let Ok(mut mems) = self.inner.user_memories.write() {
            for (uid, bytes) in &updates {
                mems.insert(*uid, bytes.clone());
            }
        }
        if let Ok(mut dirty) = self.inner.dirty_memories.lock() {
            dirty.extend(updates.keys().copied());
        }
    }

    fn apply_segment_updates(
        &self,
        segments: BTreeMap<UserId, BTreeMap<u8, String>>,
        active_ids: BTreeMap<UserId, Vec<u8>>,
        public_ids: BTreeMap<UserId, Vec<u8>>,
        default_public: BTreeMap<UserId, Option<u8>>,
        foreign_reqs: BTreeMap<UserId, (String, Option<u8>)>,
    ) {
        let mut touched_users = BTreeSet::new();
        let http_writes = take_set(&self.inner.http_segment_writes);
        apply_map_updates(&self.inner.user_segments, segments, &mut touched_users, |m, u, v| {
            let fresh = v.into_iter().filter(|(id, _)| !http_writes.contains(&(u, *id)));
            m.entry(u).or_default().extend(fresh);
        });
        apply_map_updates(
            &self.inner.user_active_segments,
            active_ids,
            &mut touched_users,
            |m, u, v| {
                m.insert(u, v);
            },
        );
        apply_map_updates(
            &self.inner.user_public_segments,
            public_ids,
            &mut touched_users,
            |m, u, v| {
                m.insert(u, v.into_iter().collect());
            },
        );
        apply_map_updates(
            &self.inner.user_default_public_segment,
            default_public,
            &mut touched_users,
            |m, u, id_opt| {
                if let Some(id) = id_opt {
                    m.insert(u, id);
                } else {
                    m.remove(&u);
                }
            },
        );
        apply_map_updates(
            &self.inner.user_foreign_requests,
            foreign_reqs,
            &mut touched_users,
            |m, u, req| {
                if req.0.is_empty() {
                    m.remove(&u);
                } else {
                    m.insert(u, req);
                }
            },
        );
        if !touched_users.is_empty()
            && let Ok(mut dirty) = self.inner.dirty_segments.lock()
        {
            dirty.extend(touched_users);
        }
    }

    fn active_segments_map(&self, user: UserId) -> BTreeMap<u8, String> {
        let active = self
            .inner
            .user_active_segments
            .read()
            .ok()
            .and_then(|m| m.get(&user).cloned())
            .unwrap_or_default();
        let Ok(all) = self.inner.user_segments.read() else {
            return BTreeMap::new();
        };
        let segs = all.get(&user);
        active
            .into_iter()
            .map(|id| (id, segs.and_then(|s| s.get(&id)).cloned().unwrap_or_default()))
            .collect()
    }

    fn resolve_foreign_segment(&self, world: &World, requester: UserId) -> Option<ForeignSegment> {
        let (username, id_opt) =
            self.inner.user_foreign_requests.read().ok()?.get(&requester)?.clone();
        let owner = world.users.values().find(|u| u.username == username)?.id;
        let pub_ids = self.inner.user_public_segments.read().ok()?.get(&owner)?.clone();
        let default_id = self.inner.user_default_public_segment.read().ok()?.get(&owner).copied();
        let seg_id =
            overtick_rules::foreign_segment_id(id_opt, default_id, |id| pub_ids.contains(&id))?;
        let data = self.inner.user_segments.read().ok()?.get(&owner)?.get(&seg_id)?.clone();
        Some(ForeignSegment { username: username.into(), id: seg_id, data })
    }

    fn run_all_bots(&self) -> BotTickBatch {
        let mut batch = BotTickBatch::default();
        let Ok(mut bots) = self.inner.bots.lock() else {
            return batch;
        };

        // Snapshot owned inputs for V8 bots under a brief `world.read()` so HTTP writers
        // are NOT blocked while JavaScript bots run.
        let v8_inputs = self.collect_bot_inputs(&mut bots, &mut batch);

        // Execute V8 workers without holding `world` lock.
        for input in v8_inputs {
            if let Some(SeatedBot::V8(worker)) = bots.get(&input.user) {
                self.run_metered_v8(worker, input, &mut batch);
            }
        }

        self.drain_unseated_console(&bots, &mut batch);
        batch
    }

    /// The worker applies official bucket accounting (`cpu_bucket_after_run`/`_after_skip`);
    /// its signed bucket is mirrored into `UserState` for `Game.cpu.bucket` and persistence.
    fn run_metered_v8(&self, worker: &V8BotWorker, input: V8TickInput, batch: &mut BotTickBatch) {
        let user = input.user;
        let mem_len_before = input.mem.len();
        let outcome = run_v8_worker(
            worker,
            input.tick_snap,
            input.terrains,
            input.mem,
            input.cmds,
            input.foreign,
        );
        let mem_len = outcome.output.raw_memory.as_ref().map_or(mem_len_before, Vec::len);
        let cpu = (!outcome.cpu_limit_hit).then_some(outcome.cpu_used);
        batch.cpu_by_user.insert(user, (cpu, mem_len));
        if let Some(bucket) = outcome.cpu_bucket {
            batch.bucket_by_user.insert(user, bucket);
        }
        record_bot_outcome(batch, user, outcome);
    }

    fn collect_bot_inputs(
        &self,
        bots: &mut BTreeMap<UserId, SeatedBot>,
        batch: &mut BotTickBatch,
    ) -> Vec<V8TickInput> {
        let mut v8_inputs = Vec::new();
        let Ok(world) = self.inner.world.read() else {
            return v8_inputs;
        };
        let rules = overtick_types::ServerRules {
            world_size: RoomName::world_size(world.rooms.keys().copied()).unwrap_or(0),
            is_season12: self.inner.config.enable_season12,
            controller_structures: BTreeMap::new(),
        };
        for (&user, seated) in bots.iter_mut() {
            let mem = self.raw_memory(user);
            let cmds = self.take_console_queue(user);
            let foreign = self.resolve_foreign_segment(&world, user);
            if matches!(seated, SeatedBot::V8(_)) {
                let snapshot =
                    WorldSnapshot::for_user_with_memory(&world, user, &mem).with_rules(&rules);
                v8_inputs.push(V8TickInput {
                    user,
                    tick_snap: snapshot.to_tick_snapshot(),
                    terrains: snapshot.all_terrains(),
                    mem,
                    cmds,
                    foreign,
                });
            } else {
                let segments = self.active_segments_map(user);
                let bucket = world.users.get(&user).map_or(CPU_BUCKET_SIZE, UserState::cpu_bucket);
                let limit = self.inner.config.sandbox.cpu_limit;
                let cpu_info = overtick_types::CpuInfo {
                    limit,
                    tick_limit: overtick_types::constants::cpu_tick_limit(bucket, limit),
                    bucket,
                };
                let snapshot = WorldSnapshot::for_user_with_memory(&world, user, &mem)
                    .with_segments(&segments)
                    .with_foreign_segment(foreign.as_ref())
                    .with_cpu(cpu_info)
                    .with_rules(&rules);
                if let SeatedBot::Wasm(inst) = seated {
                    inst.set_cpu_bucket(bucket);
                }
                let mut outcome = run_non_v8_bot(&snapshot, seated);
                if !cmds.is_empty() {
                    outcome
                        .console_results
                        .push("Console evaluation is only available for JS/V8 bots".to_owned());
                }
                let mem_len = outcome.output.raw_memory.as_ref().map_or(mem.len(), Vec::len);
                let cpu = (!outcome.cpu_limit_hit).then_some(outcome.cpu_used);
                batch.cpu_by_user.insert(user, (cpu, mem_len));
                if let Some(bucket) = outcome.cpu_bucket {
                    batch.bucket_by_user.insert(user, bucket);
                }
                record_bot_outcome(batch, user, outcome);
            }
        }
        v8_inputs
    }

    fn drain_unseated_console(&self, bots: &BTreeMap<UserId, SeatedBot>, batch: &mut BotTickBatch) {
        let unseated: Vec<(UserId, Vec<String>)> = {
            let Ok(mut pending) = self.inner.pending_console.lock() else {
                return;
            };
            let keys: Vec<UserId> =
                pending.keys().copied().filter(|u| !bots.contains_key(u)).collect();
            keys.into_iter().filter_map(|u| pending.remove(&u).map(|c| (u, c))).collect()
        };
        for (user, cmds) in unseated {
            if cmds.is_empty() {
                continue;
            }
            self.eval_unseated_console(user, cmds, batch);
        }
    }

    fn eval_unseated_console(&self, user: UserId, cmds: Vec<String>, batch: &mut BotTickBatch) {
        let Ok(world) = self.inner.world.read() else {
            return;
        };
        let mem = self.raw_memory(user);
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, &mem);
        let tick_snap = snapshot.to_tick_snapshot();
        let terrains = snapshot.all_terrains();
        let foreign = self.resolve_foreign_segment(&world, user);
        drop(world);
        let Ok(mut inst) = overtick_runtime_v8::V8BotInstance::from_main_js(
            "module.exports.loop = function() {};",
            self.inner.config.v8_sandbox,
        ) else {
            return;
        };
        if let Ok(res) = inst.run_owned_snapshot_full(tick_snap, terrains, mem, &cmds, foreign) {
            let mut errors = Vec::new();
            if let Some(cerr) = res.console_error {
                errors.push(cerr);
            }
            let outcome = BotRunOutcome {
                intents: res.intents,
                globals: res.global_intents,
                output: BotOutput {
                    raw_memory: res.output.raw_memory,
                    logs: res.output.logs,
                    ..BotOutput::default()
                },
                console_results: res.console_results,
                errors,
                cpu_used: res.cpu_used,
                ..BotRunOutcome::default()
            };
            record_bot_outcome(batch, user, outcome);
        }
    }

    #[must_use]
    pub fn user_email(&self, user: UserId) -> Option<String> {
        self.inner
            .emails
            .read()
            .ok()?
            .iter()
            .find_map(|(email, &uid)| (uid == user).then(|| email.clone()))
    }

    #[must_use]
    pub fn user_has_password(&self, user: UserId) -> bool {
        self.inner.passwords.read().is_ok_and(|pws| pws.contains_key(&user))
    }

    #[must_use]
    pub fn user_badge(&self, user: UserId) -> Value {
        self.inner
            .user_badges
            .read()
            .ok()
            .and_then(|m| m.get(&user).cloned())
            .unwrap_or_else(|| crate::diff::default_user_badge(user))
    }

    pub fn set_user_badge(&self, user: UserId, badge: Value) {
        if let Ok(mut map) = self.inner.user_badges.write() {
            map.insert(user, badge);
        }
        self.mark_extras_dirty();
    }

    #[must_use]
    pub fn user_notify_prefs(&self, user: UserId) -> Value {
        self.inner
            .user_notify_prefs
            .read()
            .ok()
            .and_then(|m| m.get(&user).cloned())
            .unwrap_or_else(|| simd_json::json!({ "sendOnline": false, "errorsInterval": 0 }))
    }

    pub fn set_user_notify_prefs(&self, user: UserId, prefs: Value) {
        if let Ok(mut map) = self.inner.user_notify_prefs.write() {
            map.insert(user, prefs);
        }
        self.mark_extras_dirty();
    }

    pub fn rename_user(&self, user: UserId, new_name: &str) -> Result<(), ServerError> {
        let trimmed = new_name.trim();
        if trimmed.len() < 3 || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        let mut world = self.inner.world.write().map_err(|_| ServerError::LockPoisoned)?;
        if world.users.values().any(|u| u.id != user && u.username.eq_ignore_ascii_case(trimmed)) {
            return Err(ServerError::UserAlreadyExists);
        }
        let u = world.users.get_mut(&user).ok_or(ServerError::InvalidCredentials)?;
        u.username = trimmed.into();
        Ok(())
    }

    pub fn send_user_message(&self, sender: UserId, recipient: UserId, text: &str) -> String {
        let seq = self.inner.next_message_seq.fetch_add(1, Ordering::Relaxed);
        let id = format!("msg_{seq}");
        let msg = UserMessage {
            id: id.clone(),
            sender,
            recipient,
            date_ms: now_epoch_ms(),
            text: text.to_owned(),
            unread: true,
        };
        if let Ok(mut list) = self.inner.messages.lock() {
            list.push(msg.clone());
            if list.len() > 10_000 {
                let excess = list.len() - 10_000;
                list.drain(..excess);
            }
        }
        self.mark_extras_dirty();
        if let Ok(mut hub) = self.inner.hub.lock() {
            let incoming = simd_json::json!({ "message": msg.client_json(recipient) });
            let outgoing = simd_json::json!({ "message": msg.client_json(sender) });
            hub.publish_respondent_message(sender, recipient, &outgoing);
            hub.publish_respondent_message(recipient, sender, &incoming);
            hub.publish_new_message(recipient, &incoming);
        }
        id
    }

    #[must_use]
    pub fn unread_message_count(&self, user: UserId) -> usize {
        self.inner
            .messages
            .lock()
            .map_or(0, |list| list.iter().filter(|m| m.recipient == user && m.unread).count())
    }

    #[must_use]
    pub fn list_user_messages(&self, user: UserId, respondent: UserId) -> Vec<UserMessage> {
        self.inner.messages.lock().map_or_default(|list| {
            list.iter()
                .filter(|m| {
                    (m.sender == user && m.recipient == respondent)
                        || (m.sender == respondent && m.recipient == user)
                })
                .cloned()
                .collect()
        })
    }

    #[must_use]
    pub fn user_messages_index(&self, user: UserId) -> BTreeMap<UserId, UserMessage> {
        let mut latest = BTreeMap::new();
        if let Ok(list) = self.inner.messages.lock() {
            for m in list.iter() {
                if m.sender == user {
                    latest.insert(m.recipient, m.clone());
                } else if m.recipient == user {
                    latest.insert(m.sender, m.clone());
                }
            }
        }
        latest
    }

    /// Returns `false` (official `invalid id`) unless `id` is an incoming message of `user`.
    pub fn mark_message_read(&self, user: UserId, id: &str) -> bool {
        let sender = self.inner.messages.lock().ok().and_then(|mut list| {
            let m = list.iter_mut().find(|m| m.recipient == user && m.id == id)?;
            m.unread = false;
            Some(m.sender)
        });
        self.mark_extras_dirty();
        let Some(sender) = sender else {
            return false;
        };
        if let Ok(mut hub) = self.inner.hub.lock() {
            let read = simd_json::json!({ "message": { "_id": id, "unread": false } });
            hub.publish_respondent_message(user, sender, &read);
            hub.publish_respondent_message(sender, user, &read);
        }
        true
    }

    fn record_room_history(&self, time: u32, rooms: &BTreeSet<RoomName>) {
        if rooms.is_empty() {
            return;
        }
        let Ok(world) = self.inner.world.read() else {
            return;
        };
        let Ok(mut hist) = self.inner.room_history.lock() else {
            return;
        };
        let base = (time / HISTORY_CHUNK_SIZE) * HISTORY_CHUNK_SIZE;
        for &rn in rooms {
            let Some(room) = world.rooms.get(&rn) else {
                continue;
            };
            // Official `history.upload` needs the full snapshot at `base` and stops at the
            // first missing tick, so a chunk only grows from `base` without gaps.
            let chunk = if time == base {
                hist.entry((base, rn)).or_default()
            } else {
                match hist.get_mut(&(base, rn)) {
                    Some(c) if c.ticks.contains_key(&(time - 1)) => c,
                    _ => continue,
                }
            };
            let objs = serialize_room_objects_public(room);
            let entry_val = if time == base {
                Value::from(objs.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Map>())
            } else {
                Value::from(compute_object_diff(&chunk.last_snapshot, &objs))
            };
            chunk.last_snapshot = objs;
            chunk.ticks.insert(time, entry_val);
        }
        while hist.len() > 256 {
            let _ = hist.pop_first();
        }
    }

    #[must_use]
    pub fn room_history_chunk(&self, room: RoomName, base_tick: u32) -> Option<Value> {
        let base = (base_tick / HISTORY_CHUNK_SIZE) * HISTORY_CHUNK_SIZE;
        let ticks = self.inner.room_history.lock().ok()?.get(&(base, room))?.ticks.clone();
        let mut ticks_obj = Map::new();
        for (t, objs) in ticks {
            ticks_obj.insert(t.to_string(), objs);
        }
        Some(simd_json::json!({
            "timestamp": now_epoch_ms(),
            "room": room.to_string(),
            "base": base,
            "ticks": ticks_obj,
        }))
    }

    fn publish_observed_memories(&self) {
        let users = self.inner.hub.lock().map_or_default(|h| h.observed_memory_users());
        for uid in users {
            let raw = self.raw_memory(uid);
            if !raw.is_empty()
                && let Ok(mut hub) = self.inner.hub.lock()
            {
                hub.publish_memory(uid, &raw);
            }
        }
    }

    fn publish_observed_resources(&self) {
        let users = self.inner.hub.lock().map_or_default(|h| h.observed_resource_users());
        if users.is_empty() {
            return;
        }
        let Ok(world) = self.inner.world.read() else {
            return;
        };
        let Ok(mut hub) = self.inner.hub.lock() else {
            return;
        };
        for uid in users {
            let Some(u) = world.users.get(&uid) else {
                continue;
            };
            let mut res = simd_json::serde::to_owned_value(&u.resources)
                .ok()
                .filter(TypedObjectValue::is_object)
                .unwrap_or_else(Value::object);
            let _ = res.insert("credits", (u.credits_milli as f64) / 1000.0);
            hub.publish_resources(uid, &res);
        }
    }

    fn publish_cpu_stats(&self, cpu_by_user: BTreeMap<UserId, (Option<f64>, usize)>) {
        if let Ok(mut hub) = self.inner.hub.lock() {
            for (user, (cpu, memory)) in cpu_by_user {
                hub.publish_cpu(user, cpu, memory);
            }
        }
    }

    fn merged_visual_for(&self, user: UserId, room: RoomName) -> String {
        let Ok(by_user) = self.inner.room_visuals.read() else {
            return String::new();
        };
        let Some(vis) = by_user.get(&user) else {
            return String::new();
        };
        let mut parts = Vec::new();
        if let Some(g) = vis.get("")
            && !g.is_empty()
        {
            parts.push(g.as_str());
        }
        if let Some(r) = vis.get(&room.to_string())
            && !r.is_empty()
        {
            parts.push(r.as_str());
        }
        parts.join("\n")
    }

    fn take_client_room_visual_update(
        &self,
        client_id: u64,
        user: UserId,
        room: RoomName,
    ) -> Option<String> {
        let cur = self.merged_visual_for(user, room);
        let Ok(mut last) = self.inner.last_client_room_visuals.lock() else {
            return (!cur.is_empty()).then_some(cur);
        };
        let prev_non_empty = last.get(&(client_id, room)).is_some_and(|s| !s.is_empty());
        if cur.is_empty() && !prev_non_empty {
            return None;
        }
        if cur.is_empty() {
            last.remove(&(client_id, room));
        } else {
            last.insert((client_id, room), cur.clone());
        }
        Some(cur)
    }

    fn publish_observed_map_visuals(&self) {
        let users =
            self.inner.hub.lock().map_or_else(|_| Vec::new(), |h| h.observed_map_visual_users());
        if users.is_empty() {
            return;
        }
        let Ok(mvis) = self.inner.map_visuals.read() else {
            return;
        };
        for uid in users {
            let cur = mvis.get(&uid).map_or("", String::as_str);
            let should_emit =
                self.inner.last_user_map_visuals.lock().map_or(!cur.is_empty(), |mut last| {
                    let prev_non_empty = last.get(&uid).is_some_and(|s| !s.is_empty());
                    if cur.is_empty() && !prev_non_empty {
                        return false;
                    }
                    if cur.is_empty() {
                        last.remove(&uid);
                    } else {
                        last.insert(uid, cur.to_owned());
                    }
                    true
                });
            if should_emit && let Ok(mut hub) = self.inner.hub.lock() {
                hub.publish_map_visual(uid, cur);
            }
        }
    }

    fn publish_logs(&self, logs_by_user: BTreeMap<UserId, UserTickLogs>) {
        for (user, batch) in logs_by_user {
            if let Ok(mut recent) = self.inner.recent_logs.lock() {
                let entry = recent.entry(user).or_default();
                entry.extend(batch.logs.iter().cloned());
                entry.extend(batch.results.iter().cloned());
                for err in &batch.errors {
                    entry.push(format!("RuntimeError: {err}"));
                }
                if entry.len() > 200 {
                    let drain = entry.len() - 200;
                    entry.drain(..drain);
                }
            }
            if let Ok(mut hub) = self.inner.hub.lock() {
                hub.publish_console(user, &batch.logs, &batch.results, &batch.errors);
            }
        }
    }

    fn take_client_private_says_update(
        &self,
        world: &World,
        client_id: u64,
        user: UserId,
        room: RoomName,
    ) -> BTreeMap<String, Value> {
        let cur = world.rooms.get(&room).map_or_default(|r| private_says_for_user(r, user));
        let Ok(mut last) = self.inner.last_client_private_says.lock() else {
            return cur;
        };
        let prev = last.get(&(client_id, room)).cloned().unwrap_or_default();
        let mut patch = BTreeMap::new();
        for (id, val) in &cur {
            if prev.get(id) != Some(val) {
                patch.insert(id.clone(), val.clone());
            }
        }
        for id in prev.keys() {
            if !cur.contains_key(id) {
                patch.insert(id.clone(), Value::Static(simd_json::StaticNode::Null));
            }
        }
        if cur.is_empty() {
            last.remove(&(client_id, room));
        } else {
            last.insert((client_id, room), cur);
        }
        patch
    }

    fn publish_observed_money(&self) {
        let Ok(world) = self.inner.world.read() else {
            return;
        };
        if let Ok(mut hub) = self.inner.hub.lock() {
            for (&uid, u) in &world.users {
                hub.publish_money(uid, (u.credits_milli as f64) / 1000.0);
            }
        }
    }

    fn publish_observed_room_diffs(&self, time: u32) {
        let (observed, observed_map2) = self.inner.hub.lock().map_or_else(
            |_| (Vec::new(), Vec::new()),
            |h| (h.observed_rooms(), h.observed_map2_rooms()),
        );
        if observed.is_empty() && observed_map2.is_empty() {
            return;
        }
        let Ok(world) = self.inner.world.read() else {
            return;
        };
        let badges = self.inner.user_badges.read().map_or_default(|b| b.clone());
        if let Ok(mut hub) = self.inner.hub.lock() {
            hub.enforce_room_limits();
        }
        let mut emptied = Vec::new();
        for room_name in observed {
            let delta = self
                .inner
                .diffs
                .lock()
                .ok()
                .and_then(|mut d| d.diff_and_advance_world_public(&world, room_name, &badges));
            let room_emptied = self.inner.hub.lock().is_ok_and(|mut h| {
                h.publish_room_with_overlays(
                    room_name,
                    delta.as_ref(),
                    time,
                    |cid, uid| UserRoomOverlay {
                        visual: self.take_client_room_visual_update(cid, uid, room_name),
                        flags: Some(serialize_room_flags_for_user(&world, room_name, Some(uid)))
                            .filter(|f| !f.is_empty()),
                        private_says: self
                            .take_client_private_says_update(&world, cid, uid, room_name),
                    },
                    |cid, uid| self.initial_room_frame(&world, cid, uid, room_name),
                )
            });
            if room_emptied {
                emptied.push(room_name);
            }
        }
        for room_name in observed_map2 {
            if let Some(room) = world.rooms.get(&room_name)
                && let Ok(mut hub) = self.inner.hub.lock()
            {
                hub.publish_map2(room_name, &serialize_room_map2(room));
            }
        }
        if !emptied.is_empty() {
            self.evict_room_caches(&emptied);
        }
    }
}

fn apply_map_updates<M, V>(
    lock: &RwLock<M>,
    updates: BTreeMap<UserId, V>,
    touched: &mut BTreeSet<UserId>,
    mut apply: impl FnMut(&mut M, UserId, V),
) {
    if !updates.is_empty()
        && let Ok(mut guard) = lock.write()
    {
        for (uid, val) in updates {
            touched.insert(uid);
            apply(&mut guard, uid, val);
        }
    }
}

fn leaves_respawn_ruin(s: &Structure, user: UserId) -> bool {
    s.owner == Some(user) && s.structure_type().is_constructible()
}

fn leaves_spawn_ruin(s: &Structure) -> bool {
    s.owner.is_some() && s.structure_type().is_constructible()
}

fn structure_ruin(
    s: Structure,
    id: ObjId,
    owner: Option<UserId>,
    time: u32,
    decay: u32,
) -> overtick_types::Ruin {
    let structure_type = s.structure_type();
    let mut store = s.store;
    store.set_general_capacity(0);
    overtick_types::Ruin {
        id,
        pos: s.pos,
        structure_id: s.id,
        structure_type,
        structure_owner: owner,
        structure_hits_max: s.hits_max,
        destroy_time: time,
        decay_time: time + decay,
        store,
    }
}

/// Moves structures matching `ruined` into ruins (paired with `ruin_ids` in order).
fn ruin_structures(
    room: &mut overtick_types::RoomState,
    ruin_ids: Vec<ObjId>,
    mut ruined: impl FnMut(&Structure) -> bool,
    mut ruin_of: impl FnMut(Structure, ObjId) -> overtick_types::Ruin,
) -> bool {
    let (gone, kept): (Vec<Structure>, Vec<Structure>) =
        std::mem::take(&mut room.structures).into_iter().partition(|s| ruined(s));
    room.structures = kept;
    let changed = !gone.is_empty();
    room.ruins.extend(gone.into_iter().zip(ruin_ids).map(|(s, id)| ruin_of(s, id)));
    changed
}

fn clear_user_from_room(
    room: &mut overtick_types::RoomState,
    user: UserId,
    time: u32,
    ruin_ids: Vec<ObjId>,
) -> bool {
    let before = room.creeps.len() + room.power_creeps.len() + room.sites.len();
    let tombs_before = room.tombstones.len();
    room.creeps.retain(|c| c.owner != user);
    room.power_creeps.retain(|p| p.owner != user);
    room.sites.retain(|s| s.owner != user);
    room.tombstones.retain(|t| t.creep_owner != user);
    let mut changed = before != room.creeps.len() + room.power_creeps.len() + room.sites.len()
        || tombs_before != room.tombstones.len();
    for r in room.ruins.iter_mut().filter(|r| r.structure_owner == Some(user)) {
        r.structure_owner = None;
        changed = true;
    }
    changed |= ruin_structures(
        room,
        ruin_ids,
        |s| leaves_respawn_ruin(s, user),
        |s, id| structure_ruin(s, id, None, time, RESPAWN_RUIN_DECAY),
    );
    room.structures
        .retain(|s| s.owner != Some(user) || s.structure_type() == StructureType::Controller);
    changed |= release_controller(room, user);
    if changed {
        prune_orphaned_effects(room);
    }
    changed
}

fn release_controller(room: &mut overtick_types::RoomState, user: UserId) -> bool {
    let Some(ctrl) = room
        .structures
        .iter_mut()
        .find(|s| s.structure_type() == StructureType::Controller && s.owner == Some(user))
    else {
        return false;
    };
    ctrl.owner = None;
    if let StructureData::Controller {
        level,
        progress,
        downgrade_time,
        safe_mode,
        safe_mode_available,
        safe_mode_cooldown,
        ..
    } = &mut ctrl.data
    {
        *level = 0;
        *progress = 0;
        *downgrade_time = None;
        *safe_mode = None;
        *safe_mode_available = 0;
        *safe_mode_cooldown = None;
    }
    room.power_enabled = false;
    true
}

fn prune_orphaned_effects(room: &mut overtick_types::RoomState) {
    if room.effects.is_empty() {
        return;
    }
    let live: BTreeSet<overtick_types::ObjId> = room
        .structures
        .iter()
        .map(|s| s.id)
        .chain(room.sources.iter().map(|s| s.id))
        .chain(room.minerals.iter().map(|m| m.id))
        .chain(room.deposits.iter().map(|d| d.id))
        .chain(room.creeps.iter().map(|c| c.id))
        .chain(room.power_creeps.iter().map(|p| p.id))
        .collect();
    room.effects.retain(|id, _| live.contains(id));
}

/// Official `rooms.objects.count({user})`: any room object carrying the user's id.
fn user_has_any_object(world: &World, user: UserId) -> bool {
    world.rooms.values().any(|r| {
        r.creeps.iter().any(|c| c.owner == user)
            || r.power_creeps.iter().any(|p| p.owner == user)
            || r.sites.iter().any(|s| s.owner == user)
            || r.structures.iter().any(|s| s.owner == Some(user))
            || r.tombstones.iter().any(|t| t.creep_owner == user)
            || r.ruins.iter().any(|ru| ru.structure_owner == Some(user))
    })
}

/// Official `checkConstructionSpot`: no exit tile may lie within range 1.
fn touches_exit(terrain: &overtick_types::Terrain, pos: Pos) -> bool {
    let (x, y) = (i16::from(pos.x()), i16::from(pos.y()));
    (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (x + dx, y + dy))).any(|(nx, ny)| {
        let on_border = nx == 0 || ny == 0 || nx == 49 || ny == 49;
        on_border
            && u8::try_from(nx)
                .ok()
                .zip(u8::try_from(ny).ok())
                .and_then(|(px, py)| Pos::new(px, py))
                .is_some_and(|p| terrain.get(p) != TileTerrain::Wall)
    })
}

fn validate_spawn_world(
    world: &World,
    user: UserId,
    room_name: RoomName,
    pos: Pos,
) -> Result<(), ServerError> {
    let room = world.rooms.get(&room_name).ok_or(ServerError::RoomNotFound)?;
    if world.room_status_of(room_name).status == RoomStatusKind::Closed {
        return Err(ServerError::RoomClosed);
    }
    if user_has_any_object(world, user) {
        return Err(ServerError::SpawnAlreadyExists);
    }
    if room.terrain.get(pos) == TileTerrain::Wall || touches_exit(&room.terrain, pos) {
        return Err(ServerError::InvalidLocation);
    }
    Ok(())
}

fn check_invader_room(room: &overtick_types::RoomState, user: UserId) -> Result<(), ServerError> {
    if room.creeps.iter().filter(|c| c.owner == UserId::INVADER).count() >= 5 {
        return Err(ServerError::Rejected("too many invaders exist"));
    }
    if room.creeps.iter().any(|c| c.owner != UserId::INVADER && c.owner != user) {
        return Err(ServerError::Rejected("hostiles present"));
    }
    let owned = room.controller().is_some_and(|c| {
        c.owner == Some(user)
            || matches!(&c.data, StructureData::Controller { reservation: Some(r), .. } if r.user == user)
    });
    if owned { Ok(()) } else { Err(ServerError::Rejected("not owned")) }
}

/// Official `checkController(room, 'spawn')`: only the controller decides whether a room is busy.
fn validate_room_ready_for_spawn(
    room: &overtick_types::RoomState,
    pos: Pos,
) -> Result<(), ServerError> {
    let ctrl = room.controller().ok_or(ServerError::RoomNotFound)?;
    let claimable = ctrl.owner.is_none()
        && matches!(ctrl.data, StructureData::Controller { reservation: None, .. });
    if !claimable {
        return Err(ServerError::RoomBusy);
    }
    if spawn_spot_blocked(room, pos) {
        return Err(ServerError::InvalidLocation);
    }
    Ok(())
}

/// Official `checkConstructionSpot('spawn')` blockers, plus non-constructible structures and
/// natural objects, which official never has to check because the client cannot target them.
fn spawn_spot_blocked(room: &overtick_types::RoomState, pos: Pos) -> bool {
    let blocks = |s: &Structure| {
        !s.structure_type().is_constructible()
            || matches!(
                s.structure_type(),
                StructureType::ConstructedWall
                    | StructureType::Spawn
                    | StructureType::Extension
                    | StructureType::Link
                    | StructureType::Storage
                    | StructureType::Tower
                    | StructureType::Observer
                    | StructureType::PowerSpawn
            )
    };
    room.sites.iter().any(|s| s.pos == pos)
        || room.structures.iter().any(|s| s.pos == pos && blocks(s))
        || room.sources.iter().any(|s| s.pos == pos)
        || room.minerals.iter().any(|m| m.pos == pos)
        || room.deposits.iter().any(|d| d.pos == pos)
}

/// Official `place-spawn`: every creep and site goes, owned structures become ruins;
/// drops, tombstones, ruins and power creeps stay.
fn clear_room_for_new_spawn(room: &mut overtick_types::RoomState, time: u32, ruin_ids: Vec<ObjId>) {
    room.creeps.clear();
    room.sites.clear();
    ruin_structures(room, ruin_ids, leaves_spawn_ruin, |s, id| {
        let owner = s.owner;
        structure_ruin(s, id, owner, time, PLACE_SPAWN_RUIN_DECAY)
    });
    for src in &mut room.sources {
        src.invader_harvested = 0;
    }
    prune_orphaned_effects(room);
}

/// Official `place-spawn`: `downgradeTime: null`, so the first controller tick sets it.
fn claim_controller(
    room: &mut overtick_types::RoomState,
    user: UserId,
    time: u32,
) -> Result<(), ServerError> {
    let ctrl = room
        .structures
        .iter_mut()
        .find(|s| s.structure_type() == StructureType::Controller)
        .ok_or(ServerError::RoomNotFound)?;
    ctrl.owner = Some(user);
    if let StructureData::Controller { level, progress, downgrade_time, safe_mode, .. } =
        &mut ctrl.data
    {
        *level = 1;
        *progress = 0;
        *downgrade_time = None;
        *safe_mode = Some(time + SAFE_MODE_DURATION);
    }
    Ok(())
}

fn load_persisted_segments(
    db: &WorldStore,
    user_segments: &mut BTreeMap<UserId, BTreeMap<u8, String>>,
    user_active_segments: &mut BTreeMap<UserId, Vec<u8>>,
    user_public_segments: &mut BTreeMap<UserId, BTreeSet<u8>>,
    user_default_public_segment: &mut BTreeMap<UserId, u8>,
    user_foreign_requests: &mut BTreeMap<UserId, (String, Option<u8>)>,
) -> Result<(), ServerError> {
    for (uid, segs) in db.list_user_segments()? {
        if !segs.segments.is_empty() {
            user_segments.insert(uid, segs.segments);
        }
        if !segs.active_segments.is_empty() {
            user_active_segments.insert(uid, segs.active_segments);
        }
        if !segs.public_segments.is_empty() {
            user_public_segments.insert(uid, segs.public_segments);
        }
        if let Some(def_id) = segs.default_public_segment {
            user_default_public_segment.insert(uid, def_id);
        }
        if let Some(req) = segs.foreign_request {
            user_foreign_requests.insert(uid, req);
        }
    }
    Ok(())
}

fn seed_all_v8_segments(
    bots: &BTreeMap<UserId, SeatedBot>,
    user_segments: &BTreeMap<UserId, BTreeMap<u8, String>>,
    user_active_segments: &BTreeMap<UserId, Vec<u8>>,
) {
    for (&uid, bot) in bots {
        if let SeatedBot::V8(worker) = bot {
            let segs = user_segments.get(&uid).cloned().unwrap_or_default();
            let active = user_active_segments.get(&uid).cloned();
            if !segs.is_empty() || active.is_some() {
                worker.sync_segments(segs, active);
            }
        }
    }
}

const DEFAULT_BRANCH: &str = "default";
/// Advertised as `serverData.historyChunkSize` by `/api/version`.
pub(crate) const HISTORY_CHUNK_SIZE: u32 = 20;
const MAX_BRANCHES: usize = 30;

fn is_tutorial_branch(name: &str) -> bool {
    name.strip_prefix("tutorial-")
        .is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn empty_main_module() -> BTreeMap<String, JsModule> {
    BTreeMap::from([("main".to_owned(), JsModule::Text(String::new()))])
}

fn new_user_branches(active: &str) -> UserCodeBranches {
    UserCodeBranches {
        active_branch: active.to_owned(),
        active_sim: active.to_owned(),
        branches: BTreeMap::new(),
    }
}

/// Official registration seeds a `default` branch flagged both `activeWorld` and `activeSim`.
fn default_user_branches() -> UserCodeBranches {
    let mut b = new_user_branches(DEFAULT_BRANCH);
    b.branches.insert(DEFAULT_BRANCH.to_owned(), empty_main_module());
    b
}

fn validate_branch_name(name: &str) -> Result<&str, ServerError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(ServerError::InvalidBranchName);
    }
    Ok(trimmed)
}

fn reload_persisted_bots(
    db: &WorldStore,
    wasm_engine: &WasmEngine,
    config: &ServerConfig,
    world: &World,
    bots: &mut BTreeMap<UserId, SeatedBot>,
    seated_wasm: &mut BTreeMap<UserId, WasmDigest>,
    user_branches: &mut BTreeMap<UserId, UserCodeBranches>,
) -> Result<(), ServerError> {
    let seed_bucket = |uid: UserId, worker: &V8BotWorker| {
        if let Some(u) = world.users.get(&uid) {
            worker.set_cpu_bucket(u.cpu_bucket());
        }
    };
    for (uid, wasm) in db.list_user_wasms()? {
        if let Ok(module) = wasm_engine.compile(&wasm)
            && let Ok(inst) = module.instantiate(config.sandbox)
        {
            seated_wasm.insert(uid, WasmDigest::of(&wasm));
            bots.insert(uid, SeatedBot::Wasm(Box::new(inst)));
        }
    }
    for (uid, branch_state) in db.list_user_branches()? {
        if let Some(active_mods) = branch_state.branches.get(&branch_state.active_branch)
            && let Ok(inst) = V8BotWorker::spawn_bundle(active_mods.clone(), config.v8_sandbox)
        {
            seed_bucket(uid, &inst);
            bots.insert(uid, SeatedBot::V8(inst));
        }
        user_branches.insert(uid, branch_state);
    }
    for (uid, modules) in db.list_user_js()? {
        if user_branches.contains_key(&uid) {
            continue;
        }
        let mut branches = new_user_branches(DEFAULT_BRANCH);
        branches.branches.insert(DEFAULT_BRANCH.to_owned(), modules.clone());
        user_branches.insert(uid, branches);
        if let Ok(inst) = V8BotWorker::spawn_bundle(modules, config.v8_sandbox) {
            seed_bucket(uid, &inst);
            bots.insert(uid, SeatedBot::V8(inst));
        }
    }
    Ok(())
}

#[derive(Default)]
struct BotRunOutcome {
    intents: RoomIntentsMap,
    globals: GlobalIntentsVec,
    output: BotOutput,
    console_results: Vec<String>,
    errors: Vec<String>,
    cpu_used: f64,
    cpu_bucket: Option<f64>,
    cpu_limit_hit: bool,
}

fn merge_visuals(dest: &mut BTreeMap<String, String>, incoming: BTreeMap<String, String>) {
    for (k, v) in incoming {
        if v.is_empty() {
            continue;
        }
        dest.entry(k)
            .and_modify(|cur| {
                cur.push('\n');
                cur.push_str(&v);
            })
            .or_insert(v);
    }
}

struct V8TickInput {
    user: UserId,
    tick_snap: overtick_types::TickSnapshot,
    terrains: BTreeMap<RoomName, overtick_types::Terrain>,
    mem: Vec<u8>,
    cmds: Vec<String>,
    foreign: Option<ForeignSegment>,
}

type RoomSig = (usize, usize, usize, usize, usize, usize, u64);

fn decode_json_entries(entries: Vec<(UserId, String)>) -> BTreeMap<UserId, Value> {
    entries
        .into_iter()
        .filter_map(|(u, text)| {
            let mut bytes = text.into_bytes();
            simd_json::to_owned_value(&mut bytes).ok().map(|v| (u, v))
        })
        .collect()
}

fn take_set<T: Ord>(lock: &Mutex<BTreeSet<T>>) -> BTreeSet<T> {
    lock.lock().map_or_else(|_| BTreeSet::new(), |mut d| std::mem::take(&mut *d))
}

fn extend_set<T: Ord>(lock: &Mutex<BTreeSet<T>>, items: BTreeSet<T>) {
    if let Ok(mut d) = lock.lock() {
        d.extend(items);
    }
}

fn extend_keys<V>(lock: &RwLock<BTreeMap<UserId, V>>, out: &mut BTreeSet<UserId>) {
    if let Ok(m) = lock.read() {
        out.extend(m.keys().copied());
    }
}

fn collect_global_intent_rooms(
    world: &World,
    global_intents: &GlobalIntentsVec,
    touched: &mut BTreeSet<RoomName>,
) {
    for (_, gi) in global_intents {
        match gi {
            GlobalIntent::Market(overtick_types::MarketAction::Deal {
                order_id,
                target_room,
                ..
            }) => {
                if let Some(rn) = target_room {
                    touched.insert(*rn);
                }
                if let Some(rn) = world.orders.get(order_id).and_then(|o| o.room_name) {
                    touched.insert(rn);
                }
            }
            GlobalIntent::PowerCreep(overtick_types::PowerCreepGlobalAction::Spawn {
                room,
                ..
            }) => {
                touched.insert(*room);
            }
            GlobalIntent::PowerCreep(
                overtick_types::PowerCreepGlobalAction::Suicide(id)
                | overtick_types::PowerCreepGlobalAction::Upgrade { id, .. },
            ) => {
                if let Some(rn) = world.power_creeps.get(id).and_then(|pc| pc.room) {
                    touched.insert(rn);
                }
            }
            _ => {}
        }
    }
}

fn room_content_hash(r: &overtick_engine::RoomState) -> u64 {
    use std::hash::{Hash, Hasher};

    struct Fnv(u64);
    impl Hasher for Fnv {
        fn finish(&self) -> u64 {
            self.0
        }

        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 ^= u64::from(b);
                self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }

    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    for s in &r.structures {
        s.id.raw().hash(&mut h);
        s.hits.hash(&mut h);
        if let StructureData::Terminal { cooldown_time } = s.data {
            cooldown_time.hash(&mut h);
        }
        for (res, amt) in s.store.iter() {
            res.hash(&mut h);
            amt.hash(&mut h);
        }
    }
    for pc in &r.power_creeps {
        pc.id.raw().hash(&mut h);
        pc.level.hash(&mut h);
        pc.hits.hash(&mut h);
    }
    h.finish()
}

fn snapshot_room_sigs(world: &World) -> BTreeMap<RoomName, RoomSig> {
    world
        .rooms
        .iter()
        .map(|(&rn, r)| {
            (
                rn,
                (
                    r.structures.len(),
                    r.creeps.len(),
                    r.power_creeps.len(),
                    r.deposits.len(),
                    r.resources.len(),
                    r.sites.len(),
                    room_content_hash(r),
                ),
            )
        })
        .collect()
}

fn step_world_with_configured_mods(
    world: &mut World,
    enable_director: bool,
    enable_season12: bool,
    room_intents: &RoomIntentsMap,
    global_intents: &GlobalIntentsVec,
) {
    let director = WorldDirectorMod::default();
    let s12 = Season12Mod::default();
    let mut mods: Vec<&dyn RuleMod> = Vec::new();
    if enable_director {
        mods.push(&director);
    }
    if enable_season12 {
        world.enable_season12();
        mods.push(&s12);
    }
    if mods.is_empty() {
        world.step_with_global(room_intents, global_intents);
    } else {
        world.step_with_global_and_mod(room_intents, global_intents, &ChainedMod(&mods));
    }
}

fn record_bot_output(batch: &mut BotTickBatch, user: UserId, out: BotOutput) {
    if !out.visuals.is_empty() {
        merge_visuals(batch.visuals.entry(user).or_default(), out.visuals);
    }
    if let Some(mv) = out.map_visual
        && !mv.is_empty()
    {
        batch.map_visuals.insert(user, mv);
    }
    if let Some(bytes) = out.raw_memory {
        batch.updated_memories.insert(user, bytes);
    }
    if !out.segments.is_empty() {
        batch.updated_segments.insert(user, out.segments);
    }
    if let Some(act_ids) = out.active_segments {
        batch.updated_active_segments.insert(user, act_ids);
    }
    if let Some(pub_ids) = out.public_segments {
        batch.updated_public_segments.insert(user, pub_ids);
    }
    if let Some(def_pub) = out.default_public_segment {
        batch.updated_default_public_segments.insert(user, def_pub);
    }
    if let Some(req) = out.foreign_request {
        batch.updated_foreign_requests.insert(user, req);
    }
}

fn record_bot_outcome(batch: &mut BotTickBatch, user: UserId, mut outcome: BotRunOutcome) {
    let logs = std::mem::take(&mut outcome.output.logs);
    if !logs.is_empty() || !outcome.console_results.is_empty() || !outcome.errors.is_empty() {
        batch.logs_by_user.insert(
            user,
            UserTickLogs { logs, results: outcome.console_results, errors: outcome.errors },
        );
    }
    record_bot_output(batch, user, outcome.output);
    for (room_name, list) in outcome.intents {
        batch.room_intents.entry(room_name).or_default().extend(list);
    }
    batch.global_intents.extend(outcome.globals);
}

fn run_non_v8_bot(snapshot: &WorldSnapshot<'_>, seated: &mut SeatedBot) -> BotRunOutcome {
    match seated {
        SeatedBot::Wasm(inst) => match inst.run_snapshot(snapshot) {
            Ok(res) => wasm_result_to_outcome(res),
            Err(e) => BotRunOutcome { errors: vec![e.to_string()], ..BotRunOutcome::default() },
        },
        SeatedBot::Native(bot) => {
            let mut meter = UnlimitedMeter::default();
            let mut sink = IntentSink::new(snapshot, &mut meter);
            bot.tick(snapshot, &mut sink);
            let cpu_used = sink.cpu_used();
            let out = sink.into_output();
            BotRunOutcome {
                intents: out.intents,
                globals: out.globals,
                output: out.bot,
                cpu_used,
                ..BotRunOutcome::default()
            }
        }
        SeatedBot::V8(_) => BotRunOutcome::default(),
    }
}

fn wasm_result_to_outcome(res: overtick_runtime_wasm::WasmTickResult) -> BotRunOutcome {
    let mut errors = Vec::new();
    let cpu_limit_hit = matches!(
        res.outcome,
        overtick_runtime_wasm::TickOutcome::OutOfFuel
            | overtick_runtime_wasm::TickOutcome::EpochTimeout
    );
    match res.outcome {
        overtick_runtime_wasm::TickOutcome::Ok => {}
        overtick_runtime_wasm::TickOutcome::BucketEmpty => {
            errors.push("Script execution has been terminated: CPU bucket is empty".to_owned());
        }
        overtick_runtime_wasm::TickOutcome::OutOfFuel => {
            errors.push("CPU/fuel limit exceeded".to_owned());
        }
        overtick_runtime_wasm::TickOutcome::EpochTimeout => {
            errors.push("Script execution timed out".to_owned());
        }
        overtick_runtime_wasm::TickOutcome::Trapped(msg) => errors.push(msg),
        overtick_runtime_wasm::TickOutcome::AllocFailed => {
            errors.push("WASM allocation failed".to_owned());
        }
        overtick_runtime_wasm::TickOutcome::GuestError(code) => {
            errors.push(format!("guest error {code}"));
        }
    }
    BotRunOutcome {
        intents: res.intents,
        globals: res.global_intents,
        output: res.output,
        errors,
        cpu_used: res.cpu_used,
        cpu_bucket: Some(res.cpu_bucket),
        cpu_limit_hit,
        ..BotRunOutcome::default()
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0u64, |d| d.as_millis() as u64)
}

fn run_v8_worker(
    worker: &V8BotWorker,
    tick_snap: overtick_types::TickSnapshot,
    terrains: BTreeMap<RoomName, overtick_types::Terrain>,
    raw_memory: Vec<u8>,
    console_cmds: Vec<String>,
    foreign: Option<ForeignSegment>,
) -> BotRunOutcome {
    match worker.run_owned_snapshot_full(tick_snap, terrains, raw_memory, console_cmds, foreign) {
        Ok(res) => {
            let mut errors = Vec::new();
            let cpu_limit_hit = res.outcome == overtick_runtime_v8::V8TickOutcome::TimedOut;
            match res.outcome {
                overtick_runtime_v8::V8TickOutcome::Ok => {}
                overtick_runtime_v8::V8TickOutcome::TimedOut => {
                    errors.push("Script execution timed out: CPU time limit reached".to_owned());
                }
                overtick_runtime_v8::V8TickOutcome::Exception(msg) => errors.push(msg),
            }
            if let Some(cerr) = res.console_error {
                errors.push(cerr);
            }
            BotRunOutcome {
                intents: res.intents,
                globals: res.global_intents,
                output: res.output,
                console_results: res.console_results,
                errors,
                cpu_used: res.cpu_used,
                cpu_bucket: Some(res.cpu_bucket),
                cpu_limit_hit,
            }
        }
        Err(e) => BotRunOutcome { errors: vec![e.to_string()], ..BotRunOutcome::default() },
    }
}
