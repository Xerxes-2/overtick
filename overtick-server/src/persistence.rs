use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
};

use overtick_engine::World;
use overtick_runtime_v8::JsModule;
use overtick_types::{
    Flag, MarketOrder, MarketTransaction, ObjId, PowerCreepAccount, RoomName, RoomState,
    RoomStatusInfo, UserId, UserState,
};
use redb::{Database, Key, ReadableDatabase, ReadableTable, TableDefinition, Value as RedbValue};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const META_TABLE: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("world_meta");
const ROOMS_TABLE: TableDefinition<'_, i32, &[u8]> = TableDefinition::new("world_rooms");
const WASM_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_wasm");
const JS_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_js");
const JS_BIN_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_js_bin");
const BRANCHES_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_branches");
// Separate table so pre-existing postcard `user_branches` rows keep decoding.
const ACTIVE_SIM_TABLE: TableDefinition<'_, u64, &str> = TableDefinition::new("user_active_sim");
const MEMORY_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_memory");
const SEGMENTS_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_segments");
const TOKEN_TABLE: TableDefinition<'_, &str, u64> = TableDefinition::new("auth_tokens");
const PASSWORD_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_passwords");
const EMAIL_TABLE: TableDefinition<'_, &str, u64> = TableDefinition::new("user_emails");
const USER_EXTRAS_TABLE: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("user_extras");

const META_KEY: &str = "latest";

pub type JsModuleBundle = BTreeMap<String, JsModule>;

#[derive(Debug, Clone, Serialize, Deserialize)]
enum StoredModule {
    Text(String),
    Binary(String),
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct StoredUserBranches {
    active_branch: String,
    branches: BTreeMap<String, BTreeMap<String, StoredModule>>,
}

#[derive(Debug, Default, Clone)]
pub struct UserCodeBranches {
    pub active_branch: String,
    pub active_sim: String,
    pub branches: BTreeMap<String, JsModuleBundle>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PersistedUserSegments {
    #[serde(default)]
    pub segments: BTreeMap<u8, String>,
    #[serde(default)]
    pub active_segments: Vec<u8>,
    #[serde(default)]
    pub public_segments: BTreeSet<u8>,
    #[serde(default)]
    pub default_public_segment: Option<u8>,
    #[serde(default)]
    pub foreign_request: Option<(String, Option<u8>)>,
}

/// Backend `users` / `users.messages` / `users.code` fields outside the world.
/// Stored as JSON so fields added later decode older rows through `serde(default)`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PersistedUserExtras {
    /// `(user, badge JSON)`.
    #[serde(default)]
    pub badges: Vec<(UserId, String)>,
    /// `(user, notifyPrefs JSON)`.
    #[serde(default)]
    pub notify_prefs: Vec<(UserId, String)>,
    #[serde(default)]
    pub branch_timestamps: Vec<(UserId, String, u64)>,
    #[serde(default)]
    pub messages: Vec<crate::runtime::UserMessage>,
    #[serde(default)]
    pub next_message_seq: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct WorldMeta {
    time: u32,
    active_rooms: BTreeSet<RoomName>,
    #[serde(default)]
    scheduled_wakes: BTreeMap<RoomName, u32>,
    users: BTreeMap<UserId, UserState>,
    observed_rooms: BTreeMap<UserId, BTreeSet<RoomName>>,
    orders: BTreeMap<ObjId, MarketOrder>,
    transactions: Vec<MarketTransaction>,
    #[serde(default)]
    market_history: Vec<overtick_types::MarketHistoryEntry>,
    #[serde(default)]
    power_creeps: BTreeMap<ObjId, PowerCreepAccount>,
    #[serde(default)]
    flags: Vec<Flag>,
    #[serde(default)]
    terminal_nodes_enabled: bool,
    #[serde(default)]
    room_status: BTreeMap<RoomName, RoomStatusInfo>,
    #[serde(default)]
    season12_scores: BTreeMap<UserId, u64>,
    #[serde(default)]
    next_global_seq: u32,
    #[serde(default)]
    invader_goal: BTreeMap<RoomName, u32>,
    #[serde(default)]
    season12_enabled: bool,
}

const fn pack_room_key(name: RoomName) -> i32 {
    ((name.wx as i32) << 16) | (name.wy as u16 as i32)
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("redb database error: {0}")]
    Database(#[from] redb::DatabaseError),
    #[error("redb transaction error: {0}")]
    Transaction(#[from] redb::TransactionError),
    #[error("redb table error: {0}")]
    Table(#[from] redb::TableError),
    #[error("redb storage error: {0}")]
    Storage(#[from] redb::StorageError),
    #[error("redb commit error: {0}")]
    Commit(#[from] redb::CommitError),
    #[error("snapshot codec error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("user extras codec error: {0}")]
    Json(#[from] simd_json::Error),
    #[error("store lock poisoned")]
    LockPoisoned,
}

/// ACID embedded `redb` store persisting per-room `World` snapshots (only rewriting dirty rooms),
/// auth tokens, and user Wasm / JS bot bundles.
pub struct WorldStore {
    db: Database,
}

impl fmt::Debug for WorldStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldStore").finish_non_exhaustive()
    }
}

impl WorldStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let db = Database::create(path)?;
        let tx = db.begin_write()?;
        {
            let _ = tx.open_table(META_TABLE)?;
            let _ = tx.open_table(ROOMS_TABLE)?;
            let _ = tx.open_table(WASM_TABLE)?;
            let _ = tx.open_table(JS_TABLE)?;
            let _ = tx.open_table(JS_BIN_TABLE)?;
            let _ = tx.open_table(BRANCHES_TABLE)?;
            let _ = tx.open_table(ACTIVE_SIM_TABLE)?;
            let _ = tx.open_table(MEMORY_TABLE)?;
            let _ = tx.open_table(SEGMENTS_TABLE)?;
            let _ = tx.open_table(TOKEN_TABLE)?;
            let _ = tx.open_table(PASSWORD_TABLE)?;
            let _ = tx.open_table(EMAIL_TABLE)?;
            let _ = tx.open_table(USER_EXTRAS_TABLE)?;
        }
        tx.commit()?;
        Ok(Self { db })
    }

    /// Atomically persists world metadata plus only the specified `dirty_rooms`
    /// (or all rooms when `dirty_rooms` is `None`).
    pub fn save_world(
        &self,
        world: &World,
        dirty_rooms: Option<&BTreeSet<RoomName>>,
    ) -> Result<(), StorageError> {
        self.save_world_atomic(world, dirty_rooms, &BTreeMap::new(), &BTreeMap::new())
    }

    /// Atomically persists `World` metadata, dirty rooms, user memories, and user segments
    /// in a single ACID `redb` write transaction so crashes never split world vs memory state.
    pub fn save_world_atomic(
        &self,
        world: &World,
        dirty_rooms: Option<&BTreeSet<RoomName>>,
        memories: &BTreeMap<UserId, Vec<u8>>,
        segments: &BTreeMap<UserId, PersistedUserSegments>,
    ) -> Result<(), StorageError> {
        let meta_bytes = encode_world_meta(world)?;
        let encoded_segments: Vec<(UserId, Vec<u8>)> = segments
            .iter()
            .map(|(&uid, seg)| postcard::to_allocvec(seg).map(|b| (uid, b)))
            .collect::<Result<_, _>>()?;

        let (rooms_to_write, rooms_to_delete) = match dirty_rooms {
            Some(dirty) => (
                encode_selected_rooms(world, dirty.iter().copied())?,
                dirty
                    .iter()
                    .filter(|r| !world.rooms.contains_key(r))
                    .map(|&r| pack_room_key(r))
                    .collect::<Vec<_>>(),
            ),
            None => (encode_selected_rooms(world, world.rooms.keys().copied())?, Vec::new()),
        };

        let tx = self.db.begin_write()?;
        {
            let mut mtbl = tx.open_table(META_TABLE)?;
            mtbl.insert(META_KEY, meta_bytes.as_slice())?;

            let mut rtbl = tx.open_table(ROOMS_TABLE)?;
            if dirty_rooms.is_none() {
                let live_keys: BTreeSet<i32> =
                    world.rooms.keys().map(|&r| pack_room_key(r)).collect();
                let stale: Vec<i32> = rtbl
                    .iter()?
                    .filter_map(|e| e.ok().map(|(k, _)| k.value()))
                    .filter(|k| !live_keys.contains(k))
                    .collect();
                for k in stale {
                    let _ = rtbl.remove(k)?;
                }
            }
            for k in &rooms_to_delete {
                let _ = rtbl.remove(*k)?;
            }
            for (key, bytes) in &rooms_to_write {
                rtbl.insert(*key, bytes.as_slice())?;
            }
            if !memories.is_empty() {
                let mut mem_tbl = tx.open_table(MEMORY_TABLE)?;
                for (&uid, bytes) in memories {
                    mem_tbl.insert(uid.0, bytes.as_slice())?;
                }
            }
            if !encoded_segments.is_empty() {
                let mut seg_tbl = tx.open_table(SEGMENTS_TABLE)?;
                for (uid, bytes) in &encoded_segments {
                    seg_tbl.insert(uid.0, bytes.as_slice())?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically persists a newly registered user (`META_TABLE`, `ROOMS_TABLE` delta/full,
    /// password, email, and auth token) in a single write transaction so a crash never splits
    /// `META_TABLE` from `ROOMS_TABLE` or leaves an orphaned token without `UserState`.
    pub fn save_new_user_atomic(
        &self,
        world: &World,
        dirty_rooms: Option<&BTreeSet<RoomName>>,
        user: UserId,
        password_record: Option<&[u8; 48]>,
        email_lower: Option<&str>,
        token: &str,
    ) -> Result<(), StorageError> {
        let meta_bytes = encode_world_meta(world)?;
        let (rooms_to_write, rooms_to_delete) = match dirty_rooms {
            Some(dirty) => (
                encode_selected_rooms(world, dirty.iter().copied())?,
                dirty
                    .iter()
                    .filter(|r| !world.rooms.contains_key(r))
                    .map(|&r| pack_room_key(r))
                    .collect::<Vec<_>>(),
            ),
            None => (encode_selected_rooms(world, world.rooms.keys().copied())?, Vec::new()),
        };
        let tx = self.db.begin_write()?;
        {
            let mut mtbl = tx.open_table(META_TABLE)?;
            mtbl.insert(META_KEY, meta_bytes.as_slice())?;
            let mut rtbl = tx.open_table(ROOMS_TABLE)?;
            for k in &rooms_to_delete {
                let _ = rtbl.remove(*k)?;
            }
            for (key, bytes) in &rooms_to_write {
                rtbl.insert(*key, bytes.as_slice())?;
            }
            if let Some(rec) = password_record {
                let mut ptbl = tx.open_table(PASSWORD_TABLE)?;
                ptbl.insert(user.0, rec.as_slice())?;
            }
            if let Some(email) = email_lower
                && !email.is_empty()
            {
                let mut etbl = tx.open_table(EMAIL_TABLE)?;
                etbl.insert(email, user.0)?;
            }
            let mut ttbl = tx.open_table(TOKEN_TABLE)?;
            ttbl.insert(token, user.0)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_world(&self) -> Result<Option<World>, StorageError> {
        let tx = self.db.begin_read()?;
        let mtbl = tx.open_table(META_TABLE)?;
        let Some(guard) = mtbl.get(META_KEY)? else {
            return Ok(None);
        };
        let meta = postcard::from_bytes::<WorldMeta>(guard.value())?;

        let rtbl = tx.open_table(ROOMS_TABLE)?;
        let mut rooms = BTreeMap::new();
        for entry in rtbl.iter()? {
            let (_k, v) = entry?;
            let room = postcard::from_bytes::<RoomState>(v.value())?;
            rooms.insert(room.name, room);
        }

        let mut world = World::new(meta.time);
        world.rooms = rooms;
        world.active_rooms = meta.active_rooms;
        world.scheduled_wakes = meta.scheduled_wakes;
        world.users = meta.users;
        world.observed_rooms = meta.observed_rooms;
        world.orders = meta.orders;
        world.transactions = meta.transactions;
        world.market_history = meta.market_history;
        world.power_creeps = meta.power_creeps;
        world.flags = meta.flags.into_iter().map(|f| ((f.owner, f.name.clone()), f)).collect();
        world.room_status = meta.room_status;
        world.season12_scores = meta.season12_scores;
        world.invader_goal = meta.invader_goal;
        world.set_next_global_seq(meta.next_global_seq);
        if meta.season12_enabled {
            world.enable_season12();
        }
        if meta.terminal_nodes_enabled {
            world.enable_terminal_nodes();
        } else {
            overtick_engine::processor::terminal_nodes::rebuild_terminal_network(&mut world);
        }
        Ok(Some(world))
    }

    fn put_entry<'k, 'v, K, V>(
        &self,
        def: TableDefinition<'_, K, V>,
        key: K::SelfType<'k>,
        val: V::SelfType<'v>,
    ) -> Result<(), StorageError>
    where
        K: Key + 'static,
        V: RedbValue + 'static,
    {
        let tx = self.db.begin_write()?;
        {
            let mut tbl = tx.open_table(def)?;
            tbl.insert(key, val)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn scan_entries<K, V, T>(
        &self,
        def: TableDefinition<'_, K, V>,
        mut map: impl FnMut(K::SelfType<'_>, V::SelfType<'_>) -> T,
    ) -> Result<Vec<T>, StorageError>
    where
        K: Key + 'static,
        V: RedbValue + 'static,
    {
        let tx = self.db.begin_read()?;
        let tbl = tx.open_table(def)?;
        let mut out = Vec::new();
        for entry in tbl.iter()? {
            let (k, v) = entry?;
            out.push(map(k.value(), v.value()));
        }
        Ok(out)
    }

    pub fn save_user_wasm(&self, user: UserId, wasm_bytes: &[u8]) -> Result<(), StorageError> {
        let tx = self.db.begin_write()?;
        {
            let mut wtbl = tx.open_table(WASM_TABLE)?;
            wtbl.insert(user.0, wasm_bytes)?;
            let mut jtbl = tx.open_table(JS_TABLE)?;
            let _ = jtbl.remove(user.0)?;
            let mut btbl = tx.open_table(JS_BIN_TABLE)?;
            let _ = btbl.remove(user.0)?;
            let mut brtbl = tx.open_table(BRANCHES_TABLE)?;
            let _ = brtbl.remove(user.0)?;
            let _ = tx.open_table(ACTIVE_SIM_TABLE)?.remove(user.0)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_user_js(&self, user: UserId, modules: &JsModuleBundle) -> Result<(), StorageError> {
        let mut text_mods: BTreeMap<String, String> = BTreeMap::new();
        let mut bin_mods: BTreeMap<String, String> = BTreeMap::new();
        for (name, entry) in modules {
            match entry {
                JsModule::Text(src) => {
                    text_mods.insert(name.clone(), src.clone());
                }
                JsModule::Binary { binary } => {
                    bin_mods.insert(name.clone(), binary.clone());
                }
            }
        }
        let encoded_text = postcard::to_allocvec(&text_mods)?;
        let encoded_bin = postcard::to_allocvec(&bin_mods)?;
        let tx = self.db.begin_write()?;
        {
            let mut jtbl = tx.open_table(JS_TABLE)?;
            jtbl.insert(user.0, encoded_text.as_slice())?;
            let mut btbl = tx.open_table(JS_BIN_TABLE)?;
            if bin_mods.is_empty() {
                let _ = btbl.remove(user.0)?;
            } else {
                btbl.insert(user.0, encoded_bin.as_slice())?;
            }
            let mut wtbl = tx.open_table(WASM_TABLE)?;
            let _ = wtbl.remove(user.0)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_user_wasms(&self) -> Result<Vec<(UserId, Vec<u8>)>, StorageError> {
        self.scan_entries(WASM_TABLE, |k, v| (UserId(k), v.to_vec()))
    }

    fn scan_decoded<T: serde::de::DeserializeOwned>(
        &self,
        def: TableDefinition<'_, u64, &[u8]>,
    ) -> Result<Vec<(UserId, T)>, StorageError> {
        let raw = self.scan_entries(def, |k, v| (UserId(k), v.to_vec()))?;
        let mut out = Vec::with_capacity(raw.len());
        for (uid, bytes) in raw {
            out.push((uid, postcard::from_bytes::<T>(&bytes)?));
        }
        Ok(out)
    }

    pub fn list_user_js(&self) -> Result<Vec<(UserId, JsModuleBundle)>, StorageError> {
        let text_rows: Vec<(UserId, BTreeMap<String, String>)> = self.scan_decoded(JS_TABLE)?;
        let bin_rows: BTreeMap<UserId, BTreeMap<String, String>> =
            self.scan_decoded(JS_BIN_TABLE)?.into_iter().collect();
        let mut out = Vec::with_capacity(text_rows.len());
        for (uid, texts) in text_rows {
            let mut bundle: JsModuleBundle =
                texts.into_iter().map(|(k, v)| (k, JsModule::Text(v))).collect();
            if let Some(bins) = bin_rows.get(&uid) {
                for (k, b64) in bins {
                    bundle.insert(k.clone(), JsModule::Binary { binary: b64.clone() });
                }
            }
            out.push((uid, bundle));
        }
        Ok(out)
    }

    pub fn save_user_branches(
        &self,
        user: UserId,
        data: &UserCodeBranches,
    ) -> Result<(), StorageError> {
        let stored = StoredUserBranches {
            active_branch: data.active_branch.clone(),
            branches: data
                .branches
                .iter()
                .map(|(bname, mods)| {
                    let converted = mods
                        .iter()
                        .map(|(k, m)| {
                            let sm = match m {
                                JsModule::Text(s) => StoredModule::Text(s.clone()),
                                JsModule::Binary { binary } => StoredModule::Binary(binary.clone()),
                            };
                            (k.clone(), sm)
                        })
                        .collect();
                    (bname.clone(), converted)
                })
                .collect(),
        };
        let bytes = postcard::to_allocvec(&stored)?;
        let tx = self.db.begin_write()?;
        {
            tx.open_table(BRANCHES_TABLE)?.insert(user.0, bytes.as_slice())?;
            tx.open_table(ACTIVE_SIM_TABLE)?.insert(user.0, data.active_sim.as_str())?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_user_branches(&self) -> Result<Vec<(UserId, UserCodeBranches)>, StorageError> {
        let rows: Vec<(UserId, StoredUserBranches)> = self.scan_decoded(BRANCHES_TABLE)?;
        let mut sims: BTreeMap<UserId, String> = self
            .scan_entries(ACTIVE_SIM_TABLE, |k, v| (UserId(k), v.to_owned()))?
            .into_iter()
            .collect();
        Ok(rows
            .into_iter()
            .map(|(uid, s)| {
                let branches = s
                    .branches
                    .into_iter()
                    .map(|(bname, mods)| {
                        let converted = mods
                            .into_iter()
                            .map(|(k, m)| {
                                let jm = match m {
                                    StoredModule::Text(t) => JsModule::Text(t),
                                    StoredModule::Binary(b) => JsModule::Binary { binary: b },
                                };
                                (k, jm)
                            })
                            .collect();
                        (bname, converted)
                    })
                    .collect();
                let active_sim = sims.remove(&uid).unwrap_or_else(|| s.active_branch.clone());
                (uid, UserCodeBranches { active_branch: s.active_branch, active_sim, branches })
            })
            .collect())
    }

    pub fn save_user_memory(&self, user: UserId, bytes: &[u8]) -> Result<(), StorageError> {
        self.put_entry(MEMORY_TABLE, user.0, bytes)
    }

    pub fn list_user_memories(&self) -> Result<Vec<(UserId, Vec<u8>)>, StorageError> {
        self.scan_entries(MEMORY_TABLE, |k, v| (UserId(k), v.to_vec()))
    }

    pub fn save_user_segments(
        &self,
        user: UserId,
        segs: &PersistedUserSegments,
    ) -> Result<(), StorageError> {
        let bytes = postcard::to_allocvec(segs)?;
        self.put_entry(SEGMENTS_TABLE, user.0, bytes.as_slice())
    }

    pub fn list_user_segments(&self) -> Result<Vec<(UserId, PersistedUserSegments)>, StorageError> {
        self.scan_decoded(SEGMENTS_TABLE)
    }

    pub fn save_user_extras(&self, extras: &PersistedUserExtras) -> Result<(), StorageError> {
        let bytes = simd_json::serde::to_vec(extras)?;
        self.put_entry(USER_EXTRAS_TABLE, META_KEY, bytes.as_slice())
    }

    pub fn load_user_extras(&self) -> Result<PersistedUserExtras, StorageError> {
        let tx = self.db.begin_read()?;
        let tbl = tx.open_table(USER_EXTRAS_TABLE)?;
        let Some(guard) = tbl.get(META_KEY)? else {
            return Ok(PersistedUserExtras::default());
        };
        let mut bytes = guard.value().to_vec();
        Ok(simd_json::serde::from_slice(&mut bytes)?)
    }

    pub fn save_token(&self, token: &str, user: UserId) -> Result<(), StorageError> {
        self.put_entry(TOKEN_TABLE, token, user.0)
    }

    pub fn load_tokens(&self) -> Result<Vec<(String, UserId)>, StorageError> {
        self.scan_entries(TOKEN_TABLE, |k, v| (k.to_owned(), UserId(v)))
    }

    pub fn save_password(&self, user: UserId, record: &[u8; 48]) -> Result<(), StorageError> {
        self.put_entry(PASSWORD_TABLE, user.0, record.as_slice())
    }

    pub fn list_passwords(&self) -> Result<Vec<(UserId, [u8; 48])>, StorageError> {
        let rows = self.scan_entries(PASSWORD_TABLE, |k, v| (UserId(k), v.to_vec()))?;
        let mut out = Vec::with_capacity(rows.len());
        for (uid, bytes) in rows {
            if let Ok(arr) = <[u8; 48]>::try_from(bytes.as_slice()) {
                out.push((uid, arr));
            }
        }
        Ok(out)
    }

    pub fn list_emails(&self) -> Result<Vec<(String, UserId)>, StorageError> {
        self.scan_entries(EMAIL_TABLE, |k, v| (k.to_owned(), UserId(v)))
    }
}

fn encode_world_meta(world: &World) -> Result<Vec<u8>, StorageError> {
    let meta = WorldMeta {
        time: world.time,
        active_rooms: world.active_rooms.clone(),
        scheduled_wakes: world.scheduled_wakes.clone(),
        users: world.users.clone(),
        observed_rooms: world.observed_rooms.clone(),
        orders: world.orders.clone(),
        transactions: world.transactions.clone(),
        market_history: world.market_history.clone(),
        power_creeps: world.power_creeps.clone(),
        flags: world.flags.values().cloned().collect(),
        terminal_nodes_enabled: world.terminal_nodes_enabled,
        room_status: world.room_status.clone(),
        season12_scores: world.season12_scores.clone(),
        next_global_seq: world.next_global_seq(),
        invader_goal: world.invader_goal.clone(),
        season12_enabled: world.season12_enabled,
    };
    Ok(postcard::to_allocvec(&meta)?)
}

fn encode_selected_rooms(
    world: &World,
    names: impl Iterator<Item = RoomName>,
) -> Result<Vec<(i32, Vec<u8>)>, StorageError> {
    let mut out = Vec::new();
    for name in names {
        if let Some(room) = world.rooms.get(&name) {
            let bytes = postcard::to_allocvec(room)?;
            out.push((pack_room_key(name), bytes));
        }
    }
    Ok(out)
}
