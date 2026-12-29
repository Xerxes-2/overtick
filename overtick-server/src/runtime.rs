mod admin;
mod code_queue;
mod shared_world;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

pub use admin::PlayerSummary;
use code_queue::CodeQueues;
pub use code_queue::CodeTurn;
use overtick_engine::{
    ChainedMod, DirectorConfig, GlobalValidationCtx, IntentSink, RuleMod, Season12Mod,
    UnlimitedMeter, World, WorldDirectorMod, WorldSnapshot, validate_global_intent,
    validate_visible_intent, validation_ctx_for_world,
};
use overtick_rules::has_open_exit_border;
use overtick_runtime_v8::{
    ForeignSegment, JsModule, RunningTick, V8BotWorker, V8Error, V8SandboxConfig, V8TickResult,
};
use overtick_runtime_wasm::{SandboxConfig, WasmBotInstance, WasmEngine};
use overtick_types::{
    BotOutput, GlobalIntent, Intent, ObjId, Pos, ResourceType, RoomName, RoomStatusKind, Store,
    Structure, StructureData, StructureType, TileTerrain, UserId, UserState,
    constants::{
        CPU_BUCKET_SIZE, FLAGS_LIMIT, NEWBIE_INVADER_GOAL, PLACE_SPAWN_RUIN_DECAY,
        RAW_MEMORY_MAX_BYTES, RESPAWN_RUIN_DECAY, SAFE_MODE_DURATION, SPAWN_ENERGY_CAPACITY,
        SPAWN_HITS, validate_raw_memory, validate_segment_write,
    },
};
use overtick_wire::record::KEYFRAME_EXPRESSION;
use rayon::prelude::*;
use shared_world::SharedWorld;
use simd_json::{OwnedValue as Value, owned::Object as Map, prelude::*};
use thiserror::Error;

use crate::{
    auth,
    diff::{
        RoomDiffTracker, collect_room_users_with_badges, private_says_for_user,
        serialize_room_flags_for_user, serialize_room_map2, serialize_room_objects_for_viewer,
    },
    history::{HISTORY_CHUNK_SIZE, RoomHistory},
    history_archive::HistoryConfig,
    hub::{ClientTx, SubscriptionHub, UserRoomOverlay},
    persistence::{
        NewAccount, PersistedUserExtras, PersistedUserSegments, StorageError, UserCodeBranches,
        WorldSave, WorldStore,
    },
    steam::SteamConfig,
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
    #[error("this server runs only .wasm bots")]
    WasmOnly,
    #[error("invalid branch name")]
    InvalidBranchName,
    #[error("no branch")]
    BranchNotFound,
    #[error("too many branches")]
    TooManyBranches,
    #[error("username is empty, shorter than asked for, or longer than 32 bytes")]
    InvalidUsername,
    #[error("user already exists")]
    UserAlreadyExists,
    #[error("registration is closed")]
    RegistrationClosed,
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
    #[error("the ticks stopped after an internal error")]
    TicksStopped,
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
    /// Steam sign-in; `None` leaves only passwords.
    pub steam: Option<SteamConfig>,
    /// `serve` runs no tick before this moment, while players sign up, place spawns and upload code.
    pub start_at: Option<SystemTime>,
    /// Lets no one make an account until [`ServerState::set_registration_open`].
    pub closed_registration: bool,
    /// Runs no JavaScript: uploads and console commands are refused, and saved scripts stay idle.
    pub wasm_only: bool,
    /// Keeps room replays on disk.
    pub history: Option<HistoryConfig>,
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
            steam: None,
            start_at: None,
            closed_registration: false,
            wasm_only: false,
            history: None,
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

pub(crate) struct Permit<'a>(&'a AtomicUsize);

impl<'a> Permit<'a> {
    pub(crate) fn up_to(max: usize, count: &'a AtomicUsize) -> Option<Self> {
        let permit = Self(count);
        (count.fetch_add(1, Ordering::Relaxed) < max).then_some(permit)
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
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

const TOO_MANY_INTENTS: ServerError = ServerError::Rejected("too many actions in one tick");

/// Official `JSON.stringify(value).length` limit of `POST /user/memory`.
const MEMORY_EDIT_MAX_CHARS: usize = 1024 * 1024;
const MAX_PENDING_MEMORY_EDITS: usize = 100;

/// What one player's sent messages may take up; each save writes them all.
const MAX_SENT_MESSAGES: usize = 1000;
const MAX_SENT_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

const MAX_PASSWORDS_WAITING: usize = 32;
const MAX_PENDING_UI_INTENTS: usize = 1000;
/// Official `place-spawn` refuses this soon after `lastRespawnDate`.
const RESPAWN_COOLDOWN: Duration = Duration::from_secs(180);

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

/// A player's edits since the last tick.
#[derive(Debug, Default)]
struct PendingMemoryEdits {
    edits: Vec<MemoryEdit>,
    chars: usize,
}

impl PendingMemoryEdits {
    fn push(&mut self, edit: MemoryEdit, chars: usize) -> Result<(), ServerError> {
        if matches!(edit, MemoryEdit::Raw(_) | MemoryEdit::Replace(_)) {
            // Nothing is left of what earlier edits did.
            *self = Self { edits: vec![edit], chars: 0 };
            return Ok(());
        }
        if self.edits.len() >= MAX_PENDING_MEMORY_EDITS || self.chars + chars > RAW_MEMORY_MAX_BYTES
        {
            return Err(ServerError::Rejected("too many memory edits in one tick"));
        }
        self.edits.push(edit);
        self.chars += chars;
        Ok(())
    }
}

/// The edited memory, and the console errors of edits whose hidden expression threw.
fn apply_memory_edits(raw: Vec<u8>, edits: Vec<MemoryEdit>) -> (Vec<u8>, Vec<String>) {
    let mut errors = Vec::new();
    let mut replaced = None;
    let mut root: Option<Option<Value>> = None;
    let mut edited = false;
    for edit in edits {
        let (path, value) = match edit {
            MemoryEdit::Raw(bytes) => {
                (replaced, root, edited) = (Some(bytes), None, false);
                continue;
            }
            MemoryEdit::Replace(value) => {
                (root, edited) = (Some(Some(lodash_extend_source(value))), true);
                continue;
            }
            MemoryEdit::Set(path, value) => (path, Some(value)),
            MemoryEdit::Delete(path) => (path, None),
        };
        let root = root.get_or_insert_with(|| memory_root(replaced.as_ref().unwrap_or(&raw)));
        let Some(root) = root else {
            errors.push("Error: Memory is not JSON this server can read: edit dropped".to_owned());
            continue;
        };
        match edit_memory_path(root, &path, value) {
            Ok(()) => edited = true,
            Err(e) => errors.push(e),
        }
    }
    let new = root.flatten().filter(|_| edited).map(|root| root.encode().into_bytes()).or(replaced);
    match new {
        Some(new) if validate_raw_memory(&new).is_ok() => (new, errors),
        Some(_) => {
            errors.push("Error: Raw memory length exceeded 2 MB limit".to_owned());
            (raw, errors)
        }
        None => (raw, errors),
    }
}

/// `None` for what a bot keeps in a format of its own, or JSON only V8 reads: an edit would
/// replace all of it.
fn memory_root(raw: &[u8]) -> Option<Value> {
    if raw.is_empty() {
        return Some(Value::object());
    }
    simd_json::to_owned_value(&mut raw.to_vec()).ok()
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
fn edit_memory_path(root: &mut Value, path: &str, value: Option<Value>) -> Result<(), String> {
    let segs: Vec<&str> = path.split('.').collect();
    let (leaf, parents) = segs.split_last().unwrap_or((&"", &[]));
    if let Some(e) = memory_path_type_error(root, parents, leaf, value.is_some()) {
        return Err(e);
    }
    let mut cur = Some(root);
    for seg in parents {
        cur = cur.and_then(|v| memory_child(v, seg));
    }
    if let Some(parent) = cur {
        set_memory_child(parent, leaf, value);
    }
    Ok(())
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
    /// Not rayon's global pool: compiling there would hold up the bots of every tick.
    compile_pool: rayon::ThreadPool,
    code_changes: Arc<CodeQueues>,
    /// Held while credentials are checked and saved. Their maps are locked only to look or to
    /// change: every request reads them, and a save takes long.
    accounts: Mutex<()>,
    password_turn: Mutex<()>,
    passwords_waiting: AtomicUsize,
    respawned_at: Mutex<BTreeMap<UserId, Instant>>,
    world: SharedWorld,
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
    steam_ids: RwLock<BTreeMap<u64, UserId>>,
    user_badges: RwLock<BTreeMap<UserId, Value>>,
    user_notify_prefs: RwLock<BTreeMap<UserId, Value>>,
    branch_timestamps: RwLock<BTreeMap<(UserId, String), u64>>,
    messages: Mutex<Vec<UserMessage>>,
    next_message_seq: AtomicU64,
    extras_dirty: AtomicBool,
    room_history: RoomHistory,
    hub: Mutex<SubscriptionHub>,
    diffs: Mutex<RoomDiffTracker>,
    recent_logs: Mutex<BTreeMap<UserId, Vec<String>>>,
    pending_console: Mutex<BTreeMap<UserId, Vec<String>>>,
    pending_memory_edits: Mutex<BTreeMap<UserId, PendingMemoryEdits>>,
    /// Segments written over HTTP since this tick's bots started; they win over the bots' saves.
    http_segment_writes: Mutex<BTreeSet<(UserId, u8)>>,
    /// The same, for the JS bots to hear of before they run: they keep their own copy.
    unsynced_segments: Mutex<BTreeSet<(UserId, u8)>>,
    /// As last counted.
    player_count: AtomicUsize,
    pending_ui_intents: Mutex<RoomIntentsMap>,
    pending_ui_globals: Mutex<GlobalIntentsVec>,
    dirty_rooms: Mutex<BTreeSet<RoomName>>,
    dirty_memories: Mutex<BTreeSet<UserId>>,
    dirty_segments: Mutex<BTreeSet<UserId>>,
    last_tick_ms: AtomicU64,
    last_tick_at: Mutex<Option<Instant>>,
    persisted_once: AtomicBool,
    save_failing: AtomicBool,
    registration_open: AtomicBool,
    paused: AtomicBool,
    tick_interval_us: AtomicU64,
    store: Option<Mutex<WorldStore>>,
}

impl ServerState {
    pub fn new(
        initial_world: World,
        store: Option<WorldStore>,
        config: ServerConfig,
    ) -> Result<Self, ServerError> {
        let wasm_engine = WasmEngine::new()?;
        let cores = thread::available_parallelism().map_or(1, usize::from);
        let compile_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(cores.div_ceil(2))
            .thread_name(|i| format!("wasm-compile-{i}"))
            .build()
            .map_err(std::io::Error::other)?;
        let mut world = initial_world;
        let mut tokens = BTreeMap::new();
        let mut passwords = BTreeMap::new();
        let mut emails = BTreeMap::new();
        let mut steam_ids = BTreeMap::new();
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
            steam_ids.extend(db.list_steam_ids()?);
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

        let room_history = RoomHistory::start(config.history.clone())?;
        Ok(Self {
            inner: Arc::new(ServerInner {
                registration_open: AtomicBool::new(!config.closed_registration),
                paused: AtomicBool::new(false),
                tick_interval_us: AtomicU64::new(200_000),
                config,
                wasm_engine,
                compile_pool,
                code_changes: Arc::default(),
                accounts: Mutex::new(()),
                password_turn: Mutex::new(()),
                passwords_waiting: AtomicUsize::new(0),
                respawned_at: Mutex::new(BTreeMap::new()),
                world: SharedWorld::new(world),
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
                steam_ids: RwLock::new(steam_ids),
                user_badges: RwLock::new(decode_json_entries(extras.badges)),
                user_notify_prefs: RwLock::new(decode_json_entries(extras.notify_prefs)),
                branch_timestamps: RwLock::new(
                    extras.branch_timestamps.into_iter().map(|(u, b, t)| ((u, b), t)).collect(),
                ),
                messages: Mutex::new(extras.messages),
                next_message_seq: AtomicU64::new(extras.next_message_seq.max(1)),
                extras_dirty: AtomicBool::new(false),
                room_history,
                hub: Mutex::new(SubscriptionHub::default()),
                diffs: Mutex::new(RoomDiffTracker::default()),
                recent_logs: Mutex::new(BTreeMap::new()),
                pending_console: Mutex::new(BTreeMap::new()),
                pending_memory_edits: Mutex::new(BTreeMap::new()),
                http_segment_writes: Mutex::new(BTreeSet::new()),
                unsynced_segments: Mutex::new(BTreeSet::new()),
                player_count: AtomicUsize::new(0),
                pending_ui_intents: Mutex::new(BTreeMap::new()),
                pending_ui_globals: Mutex::new(Vec::new()),
                dirty_rooms: Mutex::new(BTreeSet::new()),
                dirty_memories: Mutex::new(BTreeSet::new()),
                dirty_segments: Mutex::new(BTreeSet::new()),
                last_tick_ms: AtomicU64::new(200),
                last_tick_at: Mutex::new(None),
                persisted_once: AtomicBool::new(loaded_from_db),
                save_failing: AtomicBool::new(false),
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
        self.inner.world.now().map_or(0, |w| w.time)
    }

    #[must_use]
    pub fn last_tick_duration_ms(&self) -> u64 {
        self.inner.last_tick_ms.load(Ordering::Relaxed)
    }

    pub fn with_world<T>(&self, f: impl FnOnce(&World) -> T) -> Option<T> {
        self.inner.world.now().ok().map(|w| f(&w))
    }

    pub(crate) fn world(&self) -> Arc<World> {
        self.inner.world.now().unwrap_or_default()
    }

    #[must_use]
    pub fn world_clone(&self) -> World {
        Arc::unwrap_or_clone(self.world())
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
        if let Ok(mut world) = self.inner.world.change() {
            let mut touched: BTreeSet<RoomName> = world.rooms.keys().copied().collect();
            touched.extend(snapshot.rooms.keys().copied());
            world.replace(snapshot);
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
        if let Ok(mut world) = self.inner.world.change() {
            world.register_user(user, username);
        }
        if let Ok(mut bots) = self.inner.bots.lock() {
            bots.insert(user, SeatedBot::Native(bot));
        }
        self.set_seated_wasm(user, None);
    }

    /// Joins the queue of the player's code changes. Drop the turn before `upload_user_wasm` or
    /// `upload_user_js`, which queue for themselves.
    pub fn queue_code_change(&self, user: UserId) -> Result<CodeTurn, ServerError> {
        self.inner.code_changes.join(user)
    }

    /// Blocks while compiling, for seconds on a large module.
    pub fn upload_user_wasm(&self, user: UserId, wasm_bytes: &[u8]) -> Result<(), ServerError> {
        self.upload_wasm_in_turn(&self.queue_code_change(user)?, wasm_bytes)
    }

    pub(crate) fn upload_wasm_in_turn(
        &self,
        turn: &CodeTurn,
        wasm_bytes: &[u8],
    ) -> Result<(), ServerError> {
        turn.wait()?;
        let user = turn.user;
        let module =
            self.inner.compile_pool.install(|| self.inner.wasm_engine.compile(wasm_bytes))?;
        let inst = module.instantiate(self.inner.config.sandbox)?;
        self.with_store(|db| db.save_user_wasm(user, wasm_bytes))?;
        if let Ok(mut map) = self.inner.user_branches.write() {
            map.remove(&user);
        }
        self.seat_bot(user, Some(SeatedBot::Wasm(Box::new(inst))));
        self.set_seated_wasm(user, Some(WasmDigest::of(wasm_bytes)));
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
        self.upload_js_in_turn(&self.queue_code_change(user)?, branch, &patch, None).map(|_| ())
    }

    /// Replaces `branch`'s modules (`null` entries are dropped) and returns the upload timestamp;
    /// `hash` is the client's `_hash`, echoed on `user:<id>/code`.
    pub(crate) fn upload_js_in_turn(
        &self,
        turn: &CodeTurn,
        branch: &str,
        patch: &BTreeMap<String, Option<JsModule>>,
        hash: Option<Value>,
    ) -> Result<u64, ServerError> {
        self.require_js()?;
        let bname = validate_branch_name(branch)?;
        turn.wait()?;
        let user = turn.user;
        let merged: BTreeMap<String, JsModule> =
            patch.iter().filter_map(|(k, v)| v.clone().map(|m| (k.clone(), m))).collect();
        let mut branches = self.branches_of(user)?.unwrap_or_else(|| new_user_branches(bname));
        if branches.active_branch.is_empty() {
            branches.active_branch = bname.to_owned();
        }
        branches.branches.insert(bname.to_owned(), merged.clone());
        let is_active = branches.active_branch == bname;
        self.commit_branches(user, branches, is_active.then_some(&merged))?;
        let ts_ms = self.stamp_branch(user, bname);
        self.publish_code_update(user, bname, &merged, ts_ms, hash);
        Ok(ts_ms)
    }

    /// Changed only by who holds the player's `CodeTurn`.
    fn branches_of(&self, user: UserId) -> Result<Option<UserCodeBranches>, ServerError> {
        let map = self.inner.user_branches.read().map_err(|_| ServerError::LockPoisoned)?;
        Ok(map.get(&user).cloned())
    }

    fn stamp_branch(&self, user: UserId, branch: &str) -> u64 {
        let ts_ms = now_epoch_ms();
        if let Ok(mut ts) = self.inner.branch_timestamps.write() {
            ts.insert((user, branch.to_owned()), ts_ms);
        }
        self.mark_unsaved();
        ts_ms
    }

    fn require_js(&self) -> Result<(), ServerError> {
        if self.inner.config.wasm_only { Err(ServerError::WasmOnly) } else { Ok(()) }
    }

    /// Shows and runs what is saved only: on an error everything stays as it was.
    fn commit_branches(
        &self,
        user: UserId,
        branches: UserCodeBranches,
        run: Option<&BTreeMap<String, JsModule>>,
    ) -> Result<(), ServerError> {
        let before =
            self.inner.user_branches.read().map_or(0, |all| all.get(&user).map_or(0, code_size));
        // Who is over it already can still delete and switch.
        if code_size(&branches) > MAX_CODE_BYTES.max(before) {
            return Err(ServerError::Rejected("all branches together exceed 64 MB"));
        }
        let worker = match run {
            Some(modules) if matches!(modules.get("main"), Some(JsModule::Text(_))) => {
                Some(V8BotWorker::spawn_bundle(modules.clone(), self.inner.config.v8_sandbox)?)
            }
            _ => None,
        };
        self.with_store(|db| db.save_user_branches(user, &branches, run.is_some()))?;
        self.inner
            .user_branches
            .write()
            .map_err(|_| ServerError::LockPoisoned)?
            .insert(user, branches);
        if run.is_some() {
            if let Some(worker) = &worker {
                self.seed_worker_state(user, worker);
            }
            self.seat_bot(user, worker.map(SeatedBot::V8));
            self.set_seated_wasm(user, None);
        }
        Ok(())
    }

    fn seat_bot(&self, user: UserId, bot: Option<SeatedBot>) {
        if let Ok(mut bots) = self.inner.bots.lock() {
            match bot {
                Some(bot) => bots.insert(user, bot),
                None => bots.remove(&user),
            };
        }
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
        turn: &CodeTurn,
        src_branch: Option<&str>,
        new_name: &str,
        default_modules: Option<BTreeMap<String, JsModule>>,
    ) -> Result<u64, ServerError> {
        let src = src_branch.filter(|s| !s.is_empty());
        if src.is_some_and(|s| s.chars().count() > 30) {
            return Err(ServerError::InvalidBranchName);
        }
        let dst = validate_branch_name(new_name)?.to_owned();
        turn.wait()?;
        let user = turn.user;
        let mut branches = self.branches_of(user)?.unwrap_or_else(default_user_branches);
        if !branches.branches.contains_key(&dst)
            && !is_tutorial_branch(&dst)
            && branches.branches.len() >= MAX_BRANCHES
        {
            return Err(ServerError::TooManyBranches);
        }
        let mods = src
            .and_then(|s| branches.branches.get(s).cloned())
            .or(default_modules)
            .unwrap_or_else(empty_main_module);
        branches.branches.insert(dst.clone(), mods.clone());
        self.commit_branches(user, branches, None)?;
        let ts_ms = self.stamp_branch(user, &dst);
        self.publish_code_update(user, &dst, &mods, ts_ms, None);
        Ok(ts_ms)
    }

    /// Official `delete-branch` silently keeps branches flagged `activeWorld`/`activeSim`.
    pub fn delete_user_branch(&self, turn: &CodeTurn, branch: &str) -> Result<(), ServerError> {
        turn.wait()?;
        let user = turn.user;
        let Some(mut branches) = self.branches_of(user)? else {
            return Ok(());
        };
        if branches.active_branch == branch
            || branches.active_sim == branch
            || branches.branches.remove(branch).is_none()
        {
            return Ok(());
        }
        self.commit_branches(user, branches, None)
    }

    /// Flags `branch` as `activeSim` (`sim == true`) or `activeWorld`, re-seating the world bot.
    pub fn set_active_branch(
        &self,
        turn: &CodeTurn,
        branch: &str,
        sim: bool,
    ) -> Result<(), ServerError> {
        self.require_js()?;
        turn.wait()?;
        let user = turn.user;
        let mut branches = self.branches_of(user)?.unwrap_or_else(default_user_branches);
        let modules = branches.branches.get(branch).cloned().ok_or(ServerError::BranchNotFound)?;
        if sim {
            branches.active_sim = branch.to_owned();
        } else {
            branches.active_branch = branch.to_owned();
        }
        self.commit_branches(user, branches, (!sim).then_some(&modules))?;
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
        if let Ok(world) = self.inner.world.now()
            && let Some(u) = world.users.get(&user)
        {
            worker.set_cpu_bucket(u.cpu_bucket());
        }
    }

    pub fn issue_token(&self, user_id: UserId) -> Result<String, ServerError> {
        let token = auth::generate_token()?;
        self.grant_token(&token, user_id)?;
        Ok(token)
    }

    /// Makes `token` sign in as `user_id`: a tool seating its own world can hand a viewer a fixed one.
    pub fn grant_token(&self, token: &str, user_id: UserId) -> Result<(), ServerError> {
        let _accounts = self.lock_accounts()?;
        self.save_token(token, user_id)
    }

    fn lock_accounts(&self) -> Result<MutexGuard<'_, ()>, ServerError> {
        self.inner.accounts.lock().map_err(|_| ServerError::LockPoisoned)
    }

    /// The caller has locked the accounts.
    fn save_token(&self, token: &str, user: UserId) -> Result<(), ServerError> {
        self.with_store(|db| db.save_token(token, user))?;
        self.inner
            .tokens
            .write()
            .map_err(|_| ServerError::LockPoisoned)?
            .insert(token.to_owned(), user);
        Ok(())
    }

    pub fn register_user_with_password_and_email(
        &self,
        username: &str,
        email: Option<&str>,
        password: &str,
    ) -> Result<(UserId, String), ServerError> {
        if !self.is_registration_open() {
            return Err(ServerError::RegistrationClosed);
        }
        let trimmed = username.trim();
        if trimmed.is_empty() || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        if password.is_empty() {
            return Err(ServerError::WeakPassword);
        }
        let email_norm =
            email.map(str::trim).filter(|e| !e.is_empty()).map(str::to_ascii_lowercase);
        // Slow, so before the lock.
        let record = self.hash_password(password)?;
        let token = auth::generate_token()?;
        let _accounts = self.lock_accounts()?;
        if email_norm.as_deref().is_some_and(|e| self.email_exists(e)) {
            return Err(ServerError::UserAlreadyExists);
        }
        let user_id = self.create_account(trimmed, |user| NewAccount {
            user,
            password: Some(&record),
            email_lower: email_norm.as_deref(),
            steam_id: None,
            token: &token,
        })?;
        Ok((user_id, token))
    }

    /// Adds a player to the world and saves them; an empty `name` is one yet to be picked. The
    /// caller has locked the accounts.
    fn create_account<'a>(
        &self,
        name: &str,
        account: impl FnOnce(UserId) -> NewAccount<'a>,
    ) -> Result<UserId, ServerError> {
        let db = match &self.inner.store {
            Some(lock) => Some(lock.lock().map_err(|_| ServerError::LockPoisoned)?),
            None => None,
        };
        let mut world = self.inner.world.change()?;
        if !name.is_empty() && world.users.values().any(|u| u.username.eq_ignore_ascii_case(name)) {
            return Err(ServerError::UserAlreadyExists);
        }
        let user = add_user(&mut world, name);
        drop(world);
        let account = account(user);
        if let Some(mut db) = db
            && let Err(e) = self.save_or_reopen(&mut db, Some(&account))
        {
            // A player who cannot sign in would hold the name for good.
            if let Ok(mut world) = self.inner.world.change() {
                world.users.remove(&user);
            }
            return Err(e.into());
        }
        self.remember_credentials(&account);
        Ok(user)
    }

    fn remember_credentials(&self, account: &NewAccount<'_>) {
        let user = account.user;
        if let Some(&record) = account.password
            && let Ok(mut passwords) = self.inner.passwords.write()
        {
            passwords.insert(user, record);
        }
        if let Some(email) = account.email_lower
            && let Ok(mut emails) = self.inner.emails.write()
        {
            emails.insert(email.to_owned(), user);
        }
        if let Some(id) = account.steam_id
            && let Ok(mut steam_ids) = self.inner.steam_ids.write()
        {
            steam_ids.insert(id, user);
        }
        if let Ok(mut tokens) = self.inner.tokens.write() {
            tokens.insert(account.token.to_owned(), user);
        }
    }

    /// Authenticates an existing user against their stored password hash and returns `(UserId, token)`.
    pub fn signin_with_password(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(UserId, String), ServerError> {
        let uid = self.authenticate_basic(username, password)?;
        // Checking a password is slow, and it may have been revoked meanwhile.
        let _accounts = self.lock_accounts()?;
        if !self.user_has_password(uid) {
            return Err(ServerError::InvalidCredentials);
        }
        let token = auth::generate_token()?;
        self.save_token(&token, uid)?;
        Ok((uid, token))
    }

    /// Signs in the account of a verified Steam id, creating it without a name on first use.
    pub fn signin_with_steam(&self, steam_id: u64) -> Result<String, ServerError> {
        let token = auth::generate_token()?;
        let _accounts = self.lock_accounts()?;
        let known = self.inner.steam_ids.read().ok().and_then(|ids| ids.get(&steam_id).copied());
        if let Some(user) = known {
            self.save_token(&token, user)?;
            return Ok(token);
        }
        if !self.is_registration_open() {
            return Err(ServerError::RegistrationClosed);
        }
        self.create_account("", |user| NewAccount {
            user,
            password: None,
            email_lower: None,
            steam_id: Some(steam_id),
            token: &token,
        })?;
        Ok(token)
    }

    #[must_use]
    pub fn user_steam_id(&self, user: UserId) -> Option<u64> {
        let steam_ids = self.inner.steam_ids.read().ok()?;
        steam_ids.iter().find(|&(_, &u)| u == user).map(|(&id, _)| id)
    }

    pub fn authenticate_basic(
        &self,
        username: &str,
        password: &str,
    ) -> Result<UserId, ServerError> {
        let trimmed = username.trim();
        let by_email = || {
            let lower = trimmed.to_ascii_lowercase();
            self.inner.emails.read().ok()?.get(&lower).copied()
        };
        let uid =
            self.find_user(trimmed).or_else(by_email).ok_or(ServerError::InvalidCredentials)?;
        let record = self
            .inner
            .passwords
            .read()
            .ok()
            .and_then(|all| all.get(&uid).copied())
            .ok_or(ServerError::InvalidCredentials)?;
        self.one_password_at_a_time(|| auth::verify_password(password, &record))?
            .then_some(uid)
            .ok_or(ServerError::InvalidCredentials)
    }

    /// Argon2 takes 19 MB and tens of milliseconds, and anyone may ask for it: a queue bounds
    /// the memory, the threads that wait, and how fast passwords can be guessed.
    fn one_password_at_a_time<T>(&self, work: impl FnOnce() -> T) -> Result<T, ServerError> {
        let _waiting = Permit::up_to(MAX_PASSWORDS_WAITING, &self.inner.passwords_waiting)
            .ok_or(ServerError::Rejected("too many sign-ins at once, try again"))?;
        let _turn = self.inner.password_turn.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(work())
    }

    fn hash_password(&self, password: &str) -> Result<[u8; 48], ServerError> {
        Ok(self.one_password_at_a_time(|| auth::hash_password(password))??)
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
        let record = self.hash_password(password)?;
        let _accounts = self.lock_accounts()?;
        self.with_store(|db| db.save_password(user, &record))?;
        self.inner.passwords.write().map_err(|_| ServerError::LockPoisoned)?.insert(user, record);
        Ok(())
    }

    /// Registers a new user (or signs in an existing username in Rust harness/test code)
    /// and returns `(UserId, random_token)`.
    pub fn register_or_signin(&self, username: &str) -> Result<(UserId, String), ServerError> {
        let trimmed = username.trim();
        if trimmed.is_empty() || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        if let Some(existing) = self.find_user(trimmed) {
            return Ok((existing, self.issue_token(existing)?));
        }
        let token = auth::generate_token()?;
        let _accounts = self.lock_accounts()?;
        let user_id = self.create_account(trimmed, |user| NewAccount {
            user,
            password: None,
            email_lower: None,
            steam_id: None,
            token: &token,
        })?;
        Ok((user_id, token))
    }

    #[must_use]
    pub fn authenticate(&self, token: &str) -> Option<UserId> {
        self.inner.tokens.read().ok()?.get(token).copied()
    }

    #[must_use]
    pub fn room_terrain_encoded(&self, room: RoomName) -> Option<String> {
        let world = self.inner.world.now().ok()?;
        world.rooms.get(&room).map(|r| r.terrain.to_screeps_str())
    }

    #[must_use]
    pub fn room_objects_and_users_for_viewer(
        &self,
        room: RoomName,
        viewer: Option<UserId>,
    ) -> Option<(Vec<Value>, Map)> {
        let world = self.inner.world.now().ok()?;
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

    pub fn queue_console(&self, user: UserId, expression: String) -> Result<(), ServerError> {
        if expression != KEYFRAME_EXPRESSION {
            self.require_js()?;
        }
        let mut q = self.inner.pending_console.lock().map_err(|_| ServerError::LockPoisoned)?;
        let entry = q.entry(user).or_default();
        if entry.len() >= 32 {
            return Err(ServerError::Rejected("too many console commands"));
        }
        entry.push(expression);
        Ok(())
    }

    /// Official `/api/version` `users`: non-bot accounts with running code.
    #[must_use]
    pub fn player_count(&self) -> usize {
        // The bots are locked while they run, and a client asks for this all the time.
        if let Ok(bots) = self.inner.bots.try_lock() {
            let count = bots.values().filter(|bot| !matches!(bot, SeatedBot::Native(_))).count();
            self.inner.player_count.store(count, Ordering::Relaxed);
        }
        self.inner.player_count.load(Ordering::Relaxed)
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
        let value_chars = |v: &Value| v.encode().encode_utf16().count();
        let (chars, max) = match &edit {
            MemoryEdit::Replace(v) => (v.as_ref().map_or(0, value_chars), MEMORY_EDIT_MAX_CHARS),
            MemoryEdit::Set(path, v) => (path.len() + value_chars(v), MEMORY_EDIT_MAX_CHARS),
            MemoryEdit::Delete(path) => (path.len(), MEMORY_EDIT_MAX_CHARS),
            MemoryEdit::Raw(bytes) => (bytes.len(), RAW_MEMORY_MAX_BYTES),
        };
        if chars > max {
            return Err(ServerError::Rejected("memory size is too large"));
        }
        let mut pending =
            self.inner.pending_memory_edits.lock().map_err(|_| ServerError::LockPoisoned)?;
        pending.entry(user).or_default().push(edit, chars)
    }

    /// Returns each user's console errors from edits that threw.
    fn apply_pending_memory_edits(&self) -> BTreeMap<UserId, Vec<String>> {
        let pending =
            self.inner.pending_memory_edits.lock().map_or_default(|mut p| std::mem::take(&mut *p));
        let mut updates = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for (user, PendingMemoryEdits { edits, .. }) in pending {
            let (raw, errs) = apply_memory_edits(self.raw_memory(user), edits);
            updates.insert(user, raw);
            if !errs.is_empty() {
                errors.insert(user, errs);
            }
        }
        self.apply_updated_memories(updates);
        errors
    }

    /// Applies queued edits while no tick runs, which would overwrite them.
    pub(crate) fn settle_memory_edits(&self) {
        let errors = self.apply_pending_memory_edits().into_iter();
        let logs = |(user, errors)| (user, UserTickLogs { errors, ..UserTickLogs::default() });
        self.publish_logs(errors.map(logs).collect());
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
        if validate_segment_write(segment, data.as_deref().unwrap_or(""), []).is_err() {
            return Err(ServerError::MemoryTooLarge);
        }
        extend_set(&self.inner.http_segment_writes, BTreeSet::from([(user, segment)]));
        if let Ok(mut segs) = self.inner.user_segments.write() {
            let map = segs.entry(user).or_default();
            match data {
                Some(val) => map.insert(segment, val),
                None => map.remove(&segment),
            };
        }
        extend_set(&self.inner.unsynced_segments, BTreeSet::from([(user, segment)]));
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
            let world = self.inner.world.now()?;
            let room = world.rooms.get(&room_name).ok_or(ServerError::RoomNotFound)?;
            let ctx = validation_ctx_for_world(&world);
            validate_visible_intent(
                room,
                &world.rooms,
                world.time,
                user,
                &intent,
                &ctx,
                Some(&world.terminal_network),
            )
            .map_err(ServerError::InvalidIntent)?;
        }
        let mut q = self.inner.pending_ui_intents.lock().map_err(|_| ServerError::LockPoisoned)?;
        if q.values().flatten().filter(|(u, _)| *u == user).count() >= MAX_PENDING_UI_INTENTS {
            return Err(TOO_MANY_INTENTS);
        }
        q.entry(room_name).or_default().push((user, intent));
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
            let world = self.inner.world.now()?;
            validate_global_intent(&world, user, first, &GlobalValidationCtx::default())
                .map_err(ServerError::InvalidIntent)?;
        }
        let mut q = self.inner.pending_ui_globals.lock().map_err(|_| ServerError::LockPoisoned)?;
        if q.iter().filter(|(u, _)| *u == user).count() + intents.len() > MAX_PENDING_UI_INTENTS {
            return Err(TOO_MANY_INTENTS);
        }
        q.extend(intents.into_iter().map(|i| (user, i)));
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
        let world = self.inner.world.now()?;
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
        let mut world = self.inner.world.change()?;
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
        extend_set(&self.inner.dirty_rooms, BTreeSet::from([room_name]));
        Ok(id)
    }

    pub fn remove_invader(
        &self,
        user: UserId,
        id: overtick_types::ObjId,
    ) -> Result<(), ServerError> {
        let mut world = self.inner.world.change()?;
        let (&room_name, room) = world
            .rooms
            .iter_mut()
            .find(|(_, r)| r.creep(id).is_some_and(|c| c.user_summoned == Some(user)))
            .ok_or(ServerError::Rejected("invalid object"))?;
        room.creeps.retain(|c| c.id != id);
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
        let mut world = self.inner.world.change()?;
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
        if !world.flags.contains_key(&key) && user_flag_count >= FLAGS_LIMIT {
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
        self.mark_unsaved();
        Ok(flag_name)
    }

    pub fn remove_flag_direct(&self, user: UserId, name: &str) -> Result<(), ServerError> {
        let mut world = self.inner.world.change()?;
        world.flags.remove(&(user, name.into()));
        self.mark_unsaved();
        Ok(())
    }

    pub fn change_flag_color_direct(
        &self,
        user: UserId,
        name: &str,
        color: overtick_types::Color,
        secondary_color: overtick_types::Color,
    ) -> Result<(), ServerError> {
        let mut world = self.inner.world.change()?;
        if let Some(f) = world.flags.get_mut(&(user, name.into())) {
            f.color = color;
            f.secondary_color = secondary_color;
            self.mark_unsaved();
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
        let mut world = self.inner.world.change()?;
        validate_spawn_world(&world, user, room_name, pos)?;
        if self.inner.respawned_at.lock().is_ok_and(|at| {
            at.get(&user).is_some_and(|respawned| respawned.elapsed() < RESPAWN_COOLDOWN)
        }) {
            return Err(ServerError::Rejected("too soon after last respawn"));
        }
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
        self.open_room(client_id, authed_user, room, channel, tx, |frame| frame)
    }

    /// `first` gets the first frame before any later one is sent.
    pub(crate) fn open_room<T>(
        &self,
        client_id: u64,
        authed_user: Option<UserId>,
        room: RoomName,
        channel: String,
        tx: ClientTx,
        first: impl FnOnce(Value) -> T,
    ) -> Result<T, &'static str> {
        if self.with_world(|w| w.rooms.contains_key(&room)) != Some(true) {
            return Err("room not found");
        }
        let mut hub = self.inner.hub.lock().map_err(|_| "server unavailable")?;
        if !hub.subscribe_room(client_id, authed_user, room, channel, tx) {
            return Err("subscribe limit reached");
        }
        self.initial_room_frame(&self.world(), client_id, authed_user, room)
            .map(first)
            .ok_or("room not found")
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
        if let Ok(mut hub) = self.inner.hub.lock()
            && hub.unsubscribe_room(client_id, room)
        {
            self.evict_room_caches(&hub, &[room]);
        }
    }

    /// Official `utils.js` `respawnUser`; market orders are left to expire.
    pub fn respawn_user(&self, user: UserId) -> Result<(), ServerError> {
        // Else moving a spawn again and again in a still world would pile up its energy in ruins.
        let leaves_ruins = self.frozen_for().is_none();
        let mut world = self.inner.world.change()?;
        let time = world.time;
        world.power_creeps.retain(|_, pc| pc.owner != user);
        let names: Vec<RoomName> = world.rooms.keys().copied().collect();
        let mut touched = Vec::new();
        for rname in names {
            let ruined = world.rooms.get(&rname).filter(|_| leaves_ruins).map_or(0, |r| {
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
        self.mark_unsaved();
        world.observed_rooms.remove(&user);
        if leaves_ruins && let Ok(mut at) = self.inner.respawned_at.lock() {
            at.insert(user, Instant::now());
        }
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
        let world = self.inner.world.now().ok()?;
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
            tx.send(simd_json::json!([channel, { "cpu": 0, "memory": mem_len }]).encode());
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
        let Ok(mut hub) = self.inner.hub.lock() else {
            return;
        };
        let emptied = hub.remove_client(client_id);
        self.evict_room_caches(&hub, &emptied);
        if let Ok(mut last_mv) = self.inner.last_user_map_visuals.lock() {
            let observed = hub.observed_map_visual_users();
            last_mv.retain(|u, _| observed.contains(u));
        }
    }

    /// Under the hub's lock, or a client who subscribes meanwhile would lose what it builds on.
    fn evict_room_caches(&self, _hub: &SubscriptionHub, rooms: &[RoomName]) {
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
        let mut db = db_lock.lock().map_err(|_| StorageError::LockPoisoned)?;
        self.save_or_reopen(&mut db, None)
    }

    fn save_or_reopen(
        &self,
        db: &mut WorldStore,
        account: Option<&NewAccount<'_>>,
    ) -> Result<(), StorageError> {
        if self.save_dirty(db, account).is_ok() {
            return Ok(());
        }
        db.reopen()?;
        self.save_dirty(db, account)
    }

    fn save_dirty(
        &self,
        db: &WorldStore,
        account: Option<&NewAccount<'_>>,
    ) -> Result<(), StorageError> {
        let already_persisted = self.inner.persisted_once.load(Ordering::Relaxed);
        // The copy and the marks of what to save from it are taken under one lock: a change in
        // between would count as saved without being in the copy.
        let (world, rooms, mems, segs, extras_dirty, memories, segments) = {
            let world = self.inner.world.hold().map_err(|_| StorageError::LockPoisoned)?;
            let rooms = take_set(&self.inner.dirty_rooms);
            let mems = take_set(&self.inner.dirty_memories);
            let segs = take_set(&self.inner.dirty_segments);
            let extras_dirty = self.inner.extras_dirty.swap(false, Ordering::Relaxed);
            let memories = self.collect_memories_to_write(already_persisted, &mems);
            let seg_users =
                if already_persisted { segs.clone() } else { self.collect_all_segment_users() };
            let segments: BTreeMap<UserId, PersistedUserSegments> =
                seg_users.iter().map(|&uid| (uid, self.snapshot_user_segments(uid))).collect();
            (Arc::clone(&world), rooms, mems, segs, extras_dirty, memories, segments)
        };
        let extras = (extras_dirty || !already_persisted).then(|| self.snapshot_extras());

        let saved = db.save_atomic(&WorldSave {
            world: &world,
            dirty_rooms: already_persisted.then_some(&rooms),
            memories: &memories,
            segments: &segments,
            extras: extras.as_ref(),
            account,
        });
        if saved.is_err() {
            extend_set(&self.inner.dirty_rooms, rooms);
            extend_set(&self.inner.dirty_memories, mems);
            extend_set(&self.inner.dirty_segments, segs);
            self.inner.extras_dirty.fetch_or(extras_dirty, Ordering::Relaxed);
            return saved;
        }
        self.inner.persisted_once.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Also for what every save writes, users and flags: a world standing still is only saved
    /// when something says it changed.
    fn mark_unsaved(&self) {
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
        let Some((new_time, stepped_rooms)) = self.advance_world_tick(&mut batch) else {
            return 0;
        };
        let finished =
            self.with_world(|world| self.inner.room_history.record(world, &stepped_rooms));
        // Waits while the last chunks are still being packed, so without a copy of the world.
        self.inner.room_history.pack(finished.unwrap_or_default());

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
            self.save_periodically(new_time);
        }
        new_time
    }

    pub(crate) fn finish_room_history(&self) {
        self.inner.room_history.finish();
    }

    /// Shows and saves what players change while the world stands still, as no tick does it.
    pub(crate) fn refresh_frozen(&self) {
        let time = self.time();
        self.settle_memory_edits();
        self.publish_observed_room_diffs(time);
        if self.has_unsaved_changes() {
            self.save_periodically(time);
        }
    }

    /// Whether a panic left a lock poisoned that the server is of no use without.
    pub(crate) fn is_broken(&self) -> bool {
        let inner = &self.inner;
        inner.world.is_poisoned()
            || inner.bots.is_poisoned()
            || inner.user_memories.is_poisoned()
            || inner.user_segments.is_poisoned()
            || inner.user_branches.is_poisoned()
            || inner.accounts.is_poisoned()
            || inner.hub.is_poisoned()
            || inner.diffs.is_poisoned()
            || inner.tokens.is_poisoned()
            || inner.store.as_ref().is_some_and(Mutex::is_poisoned)
    }

    fn has_unsaved_changes(&self) -> bool {
        !self.inner.persisted_once.load(Ordering::Relaxed)
            || self.inner.extras_dirty.load(Ordering::Relaxed)
            || self.inner.dirty_rooms.lock().is_ok_and(|d| !d.is_empty())
            || self.inner.dirty_memories.lock().is_ok_and(|d| !d.is_empty())
            || self.inner.dirty_segments.lock().is_ok_and(|d| !d.is_empty())
    }

    /// Reports the first failure and the recovery; what a failed save left out stays queued.
    fn save_periodically(&self, time: u32) {
        let result = self.flush_snapshot();
        let was_failing = self.inner.save_failing.swap(result.is_err(), Ordering::Relaxed);
        match result {
            Err(e) if !was_failing => eprintln!(
                "SAVE FAILED at tick {time}: {e}. Progress since the last save is lost if the server stops; retrying."
            ),
            Ok(()) if was_failing => eprintln!("Saving works again at tick {time}."),
            _ => {}
        }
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

    /// A save copies under this lock too, so it holds all of a tick or nothing.
    fn advance_world_tick(&self, batch: &mut BotTickBatch) -> Option<(u32, BTreeSet<RoomName>)> {
        let mut world = self.inner.world.change().ok()?;
        self.apply_updated_memories(std::mem::take(&mut batch.updated_memories));
        self.apply_segment_updates(
            std::mem::take(&mut batch.updated_segments),
            std::mem::take(&mut batch.updated_active_segments),
            std::mem::take(&mut batch.updated_public_segments),
            std::mem::take(&mut batch.updated_default_public_segments),
            std::mem::take(&mut batch.updated_foreign_requests),
        );
        let BotTickBatch { bucket_by_user, room_intents, global_intents, .. } = &*batch;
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
        let before_sigs = track_all_changes.then(|| untouched_room_sigs(&world, &touched));
        step_world_with_configured_mods(
            &mut world,
            self.inner.config.enable_director,
            self.inner.config.enable_season12,
            room_intents,
            global_intents,
        );
        if let Some(before) = before_sigs {
            let after = untouched_room_sigs(&world, &touched);
            touched.extend(
                after.into_iter().filter(|(rn, sig)| before.get(rn) != Some(sig)).map(|(rn, _)| rn),
            );
        }
        touched.extend(world.active_rooms.iter().copied());
        extend_set(&self.inner.dirty_rooms, touched.clone());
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

        let v8_inputs = self.collect_bot_inputs(&mut bots, &mut batch);

        run_v8_bots(&bots, v8_inputs, &mut batch);

        self.drain_unseated_console(&bots, &mut batch);
        batch
    }

    fn collect_bot_inputs(
        &self,
        bots: &mut BTreeMap<UserId, SeatedBot>,
        batch: &mut BotTickBatch,
    ) -> Vec<V8TickInput> {
        let mut v8_inputs = Vec::new();
        let Ok(world) = self.inner.world.now() else {
            return v8_inputs;
        };
        let rules = overtick_types::ServerRules {
            world_size: RoomName::world_size(world.rooms.keys().copied()).unwrap_or(0),
            is_season12: self.inner.config.enable_season12,
            controller_structures: BTreeMap::new(),
        };
        let unsynced = take_set(&self.inner.unsynced_segments);
        let mut local = Vec::new();
        for (&user, seated) in bots.iter_mut() {
            let SeatedBot::V8(worker) = seated else {
                local.push((user, seated));
                continue;
            };
            let written = unsynced.range((user, 0)..=(user, u8::MAX));
            let updates: BTreeMap<_, _> =
                written.map(|&(_, id)| (id, self.get_user_segment(user, id))).collect();
            if !updates.is_empty() {
                worker.sync_segment_updates(updates, None);
            }
            let mem = self.raw_memory(user);
            let snapshot =
                WorldSnapshot::for_user_with_memory(&world, user, &mem).with_rules(&rules);
            v8_inputs.push(V8TickInput {
                user,
                tick_snap: snapshot.to_tick_snapshot(),
                terrains: snapshot.all_terrains(),
                cmds: self.take_console_queue(user),
                foreign: self.resolve_foreign_segment(&world, user),
                mem,
            });
        }
        // Collected in user order, whichever bot finishes first.
        let outcomes: Vec<_> = local
            .into_par_iter()
            .map(|(user, seated)| (user, self.run_local_bot(&world, &rules, user, seated)))
            .collect();
        for (user, (mem_len, outcome)) in outcomes {
            record_metered_outcome(batch, user, mem_len, outcome);
        }
        v8_inputs
    }

    /// Runs a Wasm or native bot; also returns the length of its `Memory` afterwards.
    fn run_local_bot(
        &self,
        world: &World,
        rules: &overtick_types::ServerRules,
        user: UserId,
        seated: &mut SeatedBot,
    ) -> (usize, BotRunOutcome) {
        let mem = self.raw_memory(user);
        let foreign = self.resolve_foreign_segment(world, user);
        let segments = self.active_segments_map(user);
        let bucket = world.users.get(&user).map_or(CPU_BUCKET_SIZE, UserState::cpu_bucket);
        let limit = self.inner.config.sandbox.cpu_limit;
        let cpu_info = overtick_types::CpuInfo {
            limit,
            tick_limit: overtick_types::constants::cpu_tick_limit(bucket, limit),
            bucket,
        };
        let snapshot = WorldSnapshot::for_user_with_memory(world, user, &mem)
            .with_segments(&segments)
            .with_foreign_segment(foreign.as_ref())
            .with_cpu(cpu_info)
            .with_rules(rules);
        if let SeatedBot::Wasm(inst) = seated {
            inst.set_cpu_bucket(bucket);
        }
        let mut console = self.take_console_queue(user);
        if let SeatedBot::Wasm(inst) = seated
            && console.extract_if(.., |cmd| cmd == KEYFRAME_EXPRESSION).count() > 0
        {
            inst.request_keyframe();
        }
        let mut outcome = run_non_v8_bot(&snapshot, seated);
        if !console.is_empty() {
            outcome
                .console_results
                .push("Console evaluation is only available for JS/V8 bots".to_owned());
        }
        let mem_len = outcome.output.raw_memory.as_ref().map_or(mem.len(), Vec::len);
        (mem_len, outcome)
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
            if cmds.is_empty() || self.inner.config.wasm_only {
                continue;
            }
            self.eval_unseated_console(user, cmds, batch);
        }
    }

    fn eval_unseated_console(&self, user: UserId, cmds: Vec<String>, batch: &mut BotTickBatch) {
        let Ok(world) = self.inner.world.now() else {
            return;
        };
        let mem = self.raw_memory(user);
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, &mem);
        let tick_snap = snapshot.to_tick_snapshot();
        let terrains = snapshot.all_terrains();
        let foreign = self.resolve_foreign_segment(&world, user);
        let bucket = world.users.get(&user).map_or(CPU_BUCKET_SIZE, UserState::cpu_bucket);
        drop(world);
        let Ok(mut inst) = overtick_runtime_v8::V8BotInstance::from_main_js(
            "module.exports.loop = function() {};",
            self.inner.config.v8_sandbox,
        ) else {
            return;
        };
        inst.set_cpu_bucket(bucket);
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
            batch.bucket_by_user.insert(user, res.cpu_bucket);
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
        self.mark_unsaved();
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
        self.mark_unsaved();
    }

    /// Gives an account its name, and its email if there is one: on an error, neither.
    pub fn rename_user(
        &self,
        user: UserId,
        new_name: &str,
        email: Option<&str>,
    ) -> Result<(), ServerError> {
        let trimmed = new_name.trim();
        if trimmed.len() < 3 || trimmed.len() > 32 {
            return Err(ServerError::InvalidUsername);
        }
        let email = email.map(|e| e.trim().to_ascii_lowercase());
        let _accounts = self.lock_accounts()?;
        let owner = |e: &String| self.inner.emails.read().ok()?.get(e).copied();
        // Their own is fine: a crash may have kept the email and lost the name.
        if email.as_ref().and_then(owner).is_some_and(|owner| owner != user) {
            return Err(ServerError::Rejected("email already exists"));
        }
        let old_name = self.set_username(user, trimmed)?;
        if let Some(email) = email {
            if let Err(e) = self.with_store(|db| db.save_email(&email, user)) {
                self.set_username(user, &old_name)?;
                return Err(e);
            }
            self.inner.emails.write().map_err(|_| ServerError::LockPoisoned)?.insert(email, user);
        }
        self.mark_unsaved();
        Ok(())
    }

    /// Returns the old name.
    fn set_username(&self, user: UserId, name: &str) -> Result<String, ServerError> {
        let mut world = self.inner.world.change()?;
        let taken = |u: &UserState| u.id != user && u.username.eq_ignore_ascii_case(name);
        if !name.is_empty() && world.users.values().any(taken) {
            return Err(ServerError::UserAlreadyExists);
        }
        let u = world.users.get_mut(&user).ok_or(ServerError::InvalidCredentials)?;
        Ok(std::mem::replace(&mut u.username, name.into()).to_string())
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
            drop_oldest_messages(&mut list, sender);
        }
        self.mark_unsaved();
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
        self.mark_unsaved();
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

    #[must_use]
    pub fn room_history_chunk(&self, room: RoomName, base_tick: u32) -> Option<Value> {
        let base = (base_tick / HISTORY_CHUNK_SIZE) * HISTORY_CHUNK_SIZE;
        let ticks = self.inner.room_history.ticks(room, base)?;
        Some(simd_json::json!({
            "timestamp": now_epoch_ms(),
            "room": room.to_string(),
            "base": base,
            "ticks": ticks,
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
        let Ok(world) = self.inner.world.now() else {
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
        let Ok(world) = self.inner.world.now() else {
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
            |mut h| {
                h.enforce_room_limits();
                (h.observed_rooms(), h.observed_map2_rooms())
            },
        );
        if observed.is_empty() && observed_map2.is_empty() {
            return;
        }
        let badges = self.inner.user_badges.read().map_or_default(|b| b.clone());
        for room_name in observed {
            self.publish_room_diff(room_name, time, &badges);
        }
        let world = self.world();
        for room_name in observed_map2 {
            if let Some(room) = world.rooms.get(&room_name)
                && let Ok(mut hub) = self.inner.hub.lock()
            {
                hub.publish_map2(room_name, &serialize_room_map2(room));
            }
        }
    }

    fn publish_room_diff(&self, room_name: RoomName, time: u32, badges: &BTreeMap<UserId, Value>) {
        let Ok(mut hub) = self.inner.hub.lock() else {
            return;
        };
        // Held until the frame is out: it must not undo a change the player was told is made.
        let Ok(world) = self.inner.world.hold() else {
            return;
        };
        let delta = self
            .inner
            .diffs
            .lock()
            .ok()
            .and_then(|mut d| d.diff_and_advance_world_public(&world, room_name, badges));
        let emptied = hub.publish_room_with_overlays(
            room_name,
            delta.as_ref(),
            time,
            |cid, uid| UserRoomOverlay {
                visual: self.take_client_room_visual_update(cid, uid, room_name),
                flags: Some(serialize_room_flags_for_user(&world, room_name, Some(uid)))
                    .filter(|f| !f.is_empty()),
                private_says: self.take_client_private_says_update(&world, cid, uid, room_name),
            },
            |cid, uid| self.initial_room_frame(&world, cid, uid, room_name),
        );
        if emptied {
            self.evict_room_caches(&hub, &[room_name]);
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
    if room.terrain.get(pos) == TileTerrain::Wall || has_open_exit_border(&room.terrain, pos) {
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

fn add_user(world: &mut World, username: &str) -> UserId {
    let next_id = world.users.keys().map(|u| u.0).max().unwrap_or(9).max(9) + 1;
    let user = UserId(next_id);
    world.register_user(user, username);
    user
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
const MAX_BRANCHES: usize = 30;
/// Every change of a branch writes them all.
const MAX_CODE_BYTES: usize = 64 * 1024 * 1024;

fn code_size(branches: &UserCodeBranches) -> usize {
    let size = |module: &JsModule| match module {
        JsModule::Text(source) => source.len(),
        JsModule::Binary { binary } => binary.len(),
    };
    branches.branches.values().flat_map(BTreeMap::values).map(size).sum()
}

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

fn warn_unseated(world: &World, user: UserId, error: &dyn std::error::Error) {
    let name = world.users.get(&user).map_or("?", |u| u.username.as_str());
    eprintln!("The saved code of `{name}` does not start, so they have no bot: {error}");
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
    let seat_js = |uid: UserId, modules: BTreeMap<String, JsModule>, bots: &mut BTreeMap<_, _>| {
        if config.wasm_only {
            return;
        }
        match V8BotWorker::spawn_bundle(modules, config.v8_sandbox) {
            Ok(inst) => {
                if let Some(u) = world.users.get(&uid) {
                    inst.set_cpu_bucket(u.cpu_bucket());
                }
                bots.insert(uid, SeatedBot::V8(inst));
            }
            Err(e) => warn_unseated(world, uid, &e),
        }
    };
    let mut wasm_players = BTreeSet::new();
    for (uid, wasm) in db.list_user_wasms()? {
        wasm_players.insert(uid);
        match wasm_engine.compile(&wasm).and_then(|m| m.instantiate(config.sandbox)) {
            Ok(inst) => {
                seated_wasm.insert(uid, WasmDigest::of(&wasm));
                bots.insert(uid, SeatedBot::Wasm(Box::new(inst)));
            }
            Err(e) => warn_unseated(world, uid, &e),
        }
    }
    for (uid, branch_state) in db.list_user_branches()? {
        // A wasm player has branches once the client made one; their active one is empty.
        if !wasm_players.contains(&uid)
            && let Some(active_mods) = branch_state.branches.get(&branch_state.active_branch)
        {
            seat_js(uid, active_mods.clone(), bots);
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
        seat_js(uid, modules, bots);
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

/// Keeps what `sender` sent within its limits. Other players' messages stay.
fn drop_oldest_messages(list: &mut Vec<UserMessage>, sender: UserId) {
    let (mut count, mut bytes) = (0, 0);
    let last_dropped = <[_]>::iter(list).rposition(|m| {
        if m.sender == sender {
            count += 1;
            bytes += m.text.len();
        }
        count > MAX_SENT_MESSAGES || bytes > MAX_SENT_MESSAGE_BYTES
    });
    if let Some(last_dropped) = last_dropped {
        let mut index = 0;
        list.retain(|m| {
            index += 1;
            m.sender != sender || index > last_dropped + 1
        });
    }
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

    let mut h = rustc_hash::FxHasher::default();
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

fn untouched_room_sigs(world: &World, touched: &BTreeSet<RoomName>) -> BTreeMap<RoomName, RoomSig> {
    world
        .rooms
        .iter()
        .filter(|(rn, _)| !touched.contains(rn))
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
    // Season 12 traders have the crossroads terminals to themselves.
    let director = WorldDirectorMod::new(DirectorConfig {
        npc_market: !enable_season12,
        ..DirectorConfig::default()
    });
    let s12 = Season12Mod::default();
    let mut mods: Vec<&dyn RuleMod> = Vec::new();
    if enable_director {
        mods.push(&director);
    }
    if enable_season12 {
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
    let cpu_limit_hit = res.outcome == overtick_runtime_wasm::TickOutcome::TimedOut;
    match res.outcome {
        overtick_runtime_wasm::TickOutcome::Ok => {}
        overtick_runtime_wasm::TickOutcome::BucketEmpty => {
            errors.push("Script execution has been terminated: CPU bucket is empty".to_owned());
        }
        overtick_runtime_wasm::TickOutcome::TimedOut => {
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

struct RunningV8Bot {
    user: UserId,
    mem_len_before: usize,
    tick: Result<RunningTick, V8Error>,
}

/// Runs at most one bot per CPU at a time, as their CPU is billed by wall clock. Results
/// are recorded in user order, whichever bot finishes first.
fn run_v8_bots(
    bots: &BTreeMap<UserId, SeatedBot>,
    inputs: Vec<V8TickInput>,
    batch: &mut BotTickBatch,
) {
    let limit = thread::available_parallelism().map_or(1, usize::from);
    let mut inputs = inputs.into_iter();
    let mut running = VecDeque::new();
    loop {
        let free = limit - running.len();
        running.extend(inputs.by_ref().take(free).filter_map(|input| start_v8_bot(bots, input)));
        let Some(bot) = running.pop_front() else {
            return;
        };
        finish_v8_bot(bot, batch);
    }
}

fn start_v8_bot(bots: &BTreeMap<UserId, SeatedBot>, input: V8TickInput) -> Option<RunningV8Bot> {
    let Some(SeatedBot::V8(worker)) = bots.get(&input.user) else {
        return None;
    };
    Some(RunningV8Bot {
        user: input.user,
        mem_len_before: input.mem.len(),
        tick: worker.start_owned_snapshot(
            input.tick_snap,
            input.terrains,
            input.mem,
            input.cmds,
            input.foreign,
        ),
    })
}

/// The worker applies official bucket accounting (`cpu_bucket_after_run`/`_after_skip`);
/// its signed bucket is mirrored into `UserState` for `Game.cpu.bucket` and persistence.
fn finish_v8_bot(bot: RunningV8Bot, batch: &mut BotTickBatch) {
    let user = bot.user;
    let outcome = v8_result_to_outcome(bot.tick.and_then(RunningTick::wait));
    let mem_len = outcome.output.raw_memory.as_ref().map_or(bot.mem_len_before, Vec::len);
    record_metered_outcome(batch, user, mem_len, outcome);
}

fn record_metered_outcome(
    batch: &mut BotTickBatch,
    user: UserId,
    mem_len: usize,
    outcome: BotRunOutcome,
) {
    let cpu = (!outcome.cpu_limit_hit).then_some(outcome.cpu_used);
    batch.cpu_by_user.insert(user, (cpu, mem_len));
    if let Some(bucket) = outcome.cpu_bucket {
        batch.bucket_by_user.insert(user, bucket);
    }
    record_bot_outcome(batch, user, outcome);
}

fn v8_result_to_outcome(result: Result<V8TickResult, V8Error>) -> BotRunOutcome {
    match result {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Exports `memory`, `overtick_alloc` and `overtick_tick`; both functions return 1.
    const BOT: &[u8] = b"\0asm\x01\0\0\0\
        \x01\x0c\x02\x60\x01\x7f\x01\x7f\x60\x02\x7f\x7f\x01\x7f\
        \x03\x03\x02\x00\x01\
        \x05\x03\x01\x00\x01\
        \x07\x2b\x03\x06memory\x02\x00\x0eovertick_alloc\x00\x00\x0dovertick_tick\x00\x01\
        \x0a\x0b\x02\x04\x00\x41\x01\x0b\x04\x00\x41\x01\x0b";

    #[test]
    fn an_upload_that_fails_leaves_the_code_of_the_one_before() {
        let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
        let (user, _) = state.register_or_signin("alice").unwrap();
        state.upload_user_wasm(user, BOT).unwrap();
        assert!(state.upload_user_wasm(user, b"\0asm").is_err());
        state
            .clone_user_branch(&state.queue_code_change(user).unwrap(), None, "notes", None)
            .unwrap();
        assert!(state.seated_wasm(user).is_some(), "a broken upload leaves the good one");
        assert!(state.resolve_branch(user, Some("notes")).is_some());
        state.upload_user_wasm(user, BOT).unwrap();
        assert!(state.seated_wasm(user).is_some());
    }

    #[test]
    fn requests_go_on_while_a_sign_in_waits_for_a_save() {
        let db = std::env::temp_dir().join(format!("overtick-wait-{}.redb", std::process::id()));
        let store = WorldStore::open(&db).unwrap();
        let state = ServerState::new(World::new(1), Some(store), ServerConfig::default()).unwrap();
        let (user, token) = state.register_or_signin("alice").unwrap();
        thread::scope(|s| {
            let saving = state.inner.store.as_ref().unwrap().lock().unwrap();
            let sign_in = s.spawn(|| state.issue_token(user).unwrap());
            while state.inner.accounts.try_lock().is_ok() {
                thread::yield_now();
            }
            thread::sleep(Duration::from_millis(50));
            assert!(state.inner.tokens.try_read().is_ok(), "every request reads the tokens");
            drop(saving);
            assert_eq!(state.authenticate(&sign_in.join().unwrap()), Some(user));
        });
        assert_eq!(state.authenticate(&token), Some(user));
        std::fs::remove_file(&db).unwrap();
    }

    fn world_of_two_rooms() -> (World, [RoomName; 2]) {
        let mut world = World::new(1);
        let rooms = ["W0N0", "E0N0"].map(|name| name.parse().unwrap());
        for (room, first_id) in rooms.into_iter().zip([1, 1001]) {
            let mut state =
                overtick_types::RoomState::empty(room, overtick_types::Terrain::plain());
            state.creeps.extend((0..40).map(|x| {
                let (id, pos) = (ObjId::from_u64(first_id + u64::from(x)), Pos::new(x + 3, 5));
                let body = [overtick_types::BodyPartType::Move];
                overtick_types::Creep::new(id, "c", UserId(10), pos.unwrap(), &body)
            }));
            world.insert_room(state);
        }
        (world, rooms)
    }

    #[test]
    fn nothing_is_published_before_the_first_frame_of_a_room() {
        let (world, [room, _]) = world_of_two_rooms();
        let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
        let (tx, _rx) = crate::hub::client_channel();
        let may_publish = |_| state.inner.hub.try_lock().is_ok();
        assert_eq!(state.open_room(1, None, room, "room:W0N0".into(), tx, may_publish), Ok(false));
    }

    #[test]
    fn a_flag_that_was_removed_is_not_published_again() {
        let user = UserId(1);
        let (mut world, rooms) = world_of_two_rooms();
        world.register_user(user, "alice");
        let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
        let (tx, mut rx) = crate::hub::client_channel();
        for room in rooms {
            let channel = format!("room:{room}");
            state.subscribe_room_for_user(1, Some(user), room, channel, tx.clone()).unwrap();
        }
        let stop = AtomicBool::new(false);
        let wait = |ticks| {
            let until = state.time() + ticks;
            while state.time() < until {
                assert!(!state.is_broken());
                thread::yield_now();
            }
        };
        let mut shown_again = 0;
        thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    state.step_once();
                }
            });
            for _ in 0..200 {
                let (pos, red) = (Pos::new(5, 5).unwrap(), overtick_types::Color::Red);
                state.create_flag_direct(user, rooms[1], pos, "GONE", red, red).unwrap();
                wait(2);
                state.remove_flag_direct(user, "GONE").unwrap();
                while rx.try_recv().is_some() {}
                wait(2);
                shown_again +=
                    std::iter::from_fn(|| rx.try_recv()).filter(|f| f.contains("GONE")).count();
            }
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!(shown_again, 0);
    }

    #[test]
    fn an_email_belongs_to_one_of_two_who_sign_up_at_once() {
        let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
        let held = state.inner.accounts.lock().unwrap();
        let sign_up =
            |name| state.register_user_with_password_and_email(name, Some("a@b.cd"), "pw");
        thread::scope(|s| {
            let both = [s.spawn(|| sign_up("alice")), s.spawn(|| sign_up("bob"))];
            thread::sleep(Duration::from_millis(300));
            drop(held);
            assert_eq!(both.into_iter().filter_map(|t| t.join().unwrap().ok()).count(), 1);
        });
    }
}
