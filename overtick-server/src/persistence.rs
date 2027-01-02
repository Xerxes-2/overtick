use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    time::SystemTime,
};

use overtick_engine::{
    Room, World, WorldRules,
    processor::terminal_nodes::{rebuild_terminal_network, respawn_position},
};
use overtick_runtime_v8::JsModule;
use overtick_types::{
    Flag, MarketOrder, MarketTransaction, ObjId, PowerCreepAccount, RoomName, RoomStatusInfo,
    UserId, UserState,
};
use rayon::prelude::*;
use redb::{
    Database, Key, ReadableDatabase, ReadableTable, TableDefinition, Value as RedbValue,
    WriteTransaction,
};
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
/// When the code of the active branch was uploaded. The extras have it for all branches, but are
/// saved later: after a crash a bot must not take new code for the old.
const CODE_TIME_TABLE: TableDefinition<'_, u64, u64> = TableDefinition::new("user_code_time");
const MEMORY_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_memory");
const SEGMENTS_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_segments");
const TOKEN_TABLE: TableDefinition<'_, &str, u64> = TableDefinition::new("auth_tokens");
// Separate table so older `auth_tokens` rows keep decoding.
const TOKEN_NOTES_TABLE: TableDefinition<'_, &str, &str> = TableDefinition::new("auth_token_notes");
const PASSWORD_TABLE: TableDefinition<'_, u64, &[u8]> = TableDefinition::new("user_passwords");
const EMAIL_TABLE: TableDefinition<'_, &str, u64> = TableDefinition::new("user_emails");
const STEAM_TABLE: TableDefinition<'_, u64, u64> = TableDefinition::new("user_steam_ids");
const USER_EXTRAS_TABLE: TableDefinition<'_, &str, &[u8]> = TableDefinition::new("user_extras");

const META_KEY: &str = "latest";
const START_KEY: &str = "start";
/// JSON, and beside `WorldMeta`, whose `postcard` takes no new field. An official world has none, so
/// that an older server which knows fewer rules still opens it.
const RULES_KEY: &str = "rules";
const MOD_STATE_KEY: &str = "mod_state";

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

/// The moment before which a world stands still.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldStart {
    pub at: SystemTime,
    /// As its owner wrote it, for players to read in that time zone.
    pub text: String,
}

/// The credentials saved together with a new account.
#[derive(Clone, Copy)]
pub(crate) struct NewAccount<'a> {
    pub user: UserId,
    pub password: Option<&'a [u8; 48]>,
    pub email_lower: Option<&'a str>,
    pub steam_id: Option<u64>,
    pub token: &'a str,
}

pub(crate) struct WorldSave<'a> {
    pub world: &'a World,
    pub start: Option<&'a WorldStart>,
    /// `None` writes every room, and forgets what memories and segments there were.
    pub dirty_rooms: Option<&'a BTreeSet<RoomName>>,
    pub memories: BTreeMap<UserId, Vec<u8>>,
    /// Encoded [`PersistedUserSegments`].
    pub segments: Vec<(UserId, Vec<u8>)>,
    pub extras: Option<&'a PersistedUserExtras>,
}

/// A [`WorldSave`] ready to write, which needs the world no more.
pub(crate) struct EncodedSave {
    meta: Vec<u8>,
    start: Vec<u8>,
    rules: Option<Vec<u8>>,
    mod_state: Vec<u8>,
    rooms: Vec<(i32, Vec<u8>)>,
    gone_rooms: Vec<i32>,
    is_whole: bool,
    memories: BTreeMap<UserId, Vec<u8>>,
    segments: Vec<(UserId, Vec<u8>)>,
    extras: Option<Vec<u8>>,
}

impl WorldSave<'_> {
    pub(crate) fn encode(self) -> Result<EncodedSave, StorageError> {
        let world = self.world;
        let mut gone_rooms = Vec::new();
        let rooms: Vec<&Room> = match self.dirty_rooms {
            Some(dirty) => {
                let gone = dirty.iter().filter(|r| !world.rooms.contains_key(r));
                gone_rooms.extend(gone.map(|&r| pack_room_key(r)));
                dirty.iter().filter_map(|r| world.rooms.get(r)).collect()
            }
            None => world.rooms.values().collect(),
        };
        let rooms = rooms
            .into_par_iter()
            .map(|room| postcard::to_allocvec(room).map(|bytes| (pack_room_key(room.name), bytes)));
        Ok(EncodedSave {
            meta: encode_world_meta(world)?,
            start: postcard::to_allocvec(&(world.time, self.start))?,
            rules: (world.rules != WorldRules::default())
                .then(|| simd_json::serde::to_vec(&world.rules))
                .transpose()?,
            mod_state: world.mod_state.clone(),
            rooms: rooms.collect::<Result<_, _>>()?,
            gone_rooms,
            is_whole: self.dirty_rooms.is_none(),
            memories: self.memories,
            segments: self.segments,
            extras: self.extras.map(simd_json::serde::to_vec).transpose()?,
        })
    }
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
    /// Not read: an older server wakes every room where it is false.
    #[serde(default)]
    terminal_nodes: bool,
    #[serde(default)]
    room_status: BTreeMap<RoomName, RoomStatusInfo>,
    #[serde(default)]
    season12_scores: BTreeMap<UserId, u64>,
    #[serde(default)]
    next_global_seq: u32,
    #[serde(default)]
    invader_goal: BTreeMap<RoomName, u32>,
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
    #[error("JSON codec error: {0}")]
    Json(#[from] simd_json::Error),
    #[error("store lock poisoned")]
    LockPoisoned,
}

/// ACID embedded `redb` store persisting per-room `World` snapshots (only rewriting dirty rooms),
/// auth tokens, and user Wasm / JS bot bundles.
pub struct WorldStore {
    path: PathBuf,
    /// `None` only after `reopen` failed or `close`.
    db: Option<Database>,
    closed: bool,
}

impl fmt::Debug for WorldStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldStore").finish_non_exhaustive()
    }
}

impl WorldStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref().to_owned();
        let db = Some(open_database(&path)?);
        Ok(Self { path, db, closed: false })
    }

    /// After one I/O error `redb` refuses every later operation until the file is opened again.
    pub(crate) fn reopen(&mut self) -> Result<(), StorageError> {
        // Closes the old handle first: it holds the file lock.
        self.db = None;
        if self.closed {
            return Err(StorageError::Storage(redb::StorageError::DatabaseClosed));
        }
        self.db = Some(open_database(&self.path)?);
        Ok(())
    }

    /// For good: whatever still holds this store cannot write to the file any more.
    pub(crate) fn close(&mut self) {
        self.db = None;
        self.closed = true;
    }

    fn db(&self) -> Result<&Database, StorageError> {
        self.db.as_ref().ok_or(StorageError::Storage(redb::StorageError::DatabaseClosed))
    }

    /// Writes `save` in a single transaction, so a crash never splits what belongs together.
    pub(crate) fn save_atomic(
        &self,
        save: &EncodedSave,
        account: Option<&NewAccount<'_>>,
    ) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
        {
            let mut meta_tbl = tx.open_table(META_TABLE)?;
            meta_tbl.insert(META_KEY, save.meta.as_slice())?;
            meta_tbl.insert(START_KEY, save.start.as_slice())?;
            match &save.rules {
                Some(rules) => meta_tbl.insert(RULES_KEY, rules.as_slice())?,
                None => meta_tbl.remove(RULES_KEY)?,
            };
            meta_tbl.insert(MOD_STATE_KEY, save.mod_state.as_slice())?;
            let mut rtbl = tx.open_table(ROOMS_TABLE)?;
            if save.is_whole {
                rtbl.retain(|_, _| false)?;
                tx.open_table(MEMORY_TABLE)?.retain(|_, _| false)?;
                tx.open_table(SEGMENTS_TABLE)?.retain(|_, _| false)?;
            }
            for &gone in &save.gone_rooms {
                rtbl.remove(gone)?;
            }
            for (key, bytes) in &save.rooms {
                rtbl.insert(*key, bytes.as_slice())?;
            }
            let mut mem_tbl = tx.open_table(MEMORY_TABLE)?;
            for (&uid, bytes) in &save.memories {
                mem_tbl.insert(uid.0, bytes.as_slice())?;
            }
            let mut seg_tbl = tx.open_table(SEGMENTS_TABLE)?;
            for (uid, bytes) in &save.segments {
                seg_tbl.insert(uid.0, bytes.as_slice())?;
            }
        }
        if let Some(bytes) = &save.extras {
            tx.open_table(USER_EXTRAS_TABLE)?.insert(META_KEY, bytes.as_slice())?;
        }
        if let Some(account) = account {
            insert_account(&tx, account)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_world(&self) -> Result<Option<World>, StorageError> {
        let tx = self.db()?.begin_read()?;
        let mtbl = tx.open_table(META_TABLE)?;
        let Some(guard) = mtbl.get(META_KEY)? else {
            return Ok(None);
        };
        let meta = postcard::from_bytes::<WorldMeta>(guard.value())?;

        let rtbl = tx.open_table(ROOMS_TABLE)?;
        let mut rooms = BTreeMap::new();
        for entry in rtbl.iter()? {
            let (_k, v) = entry?;
            let room = postcard::from_bytes::<Room>(v.value())?;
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
        if let Some(rules) = mtbl.get(RULES_KEY)? {
            world.rules = simd_json::serde::from_slice(&mut rules.value().to_vec())?;
        }
        if let Some(state) = mtbl.get(MOD_STATE_KEY)? {
            world.mod_state = state.value().to_vec();
        }
        world.set_next_global_seq(meta.next_global_seq);
        // Older versions made them with hits.
        for structure in world.rooms.values_mut().flat_map(|room| &mut room.structures) {
            if structure.is_neutral_fixture() {
                (structure.hits, structure.hits_max) = (0, 0);
            }
        }
        // A room asleep since before every room had a terminal node would never grow one.
        let lacks_node = |room: &Room| respawn_position(room, meta.time).is_some();
        let lacking =
            world.rooms.iter().filter(|(_, room)| lacks_node(room)).map(|(&name, _)| name);
        world.active_rooms.extend(lacking);
        rebuild_terminal_network(&mut world);
        Ok(Some(world))
    }

    /// `unsaved` is for a world that was last saved, at `time`, by a server older than 0.2.29:
    /// that leaves the start of an earlier save in place.
    pub(crate) fn load_start(
        &self,
        time: u32,
        unsaved: Option<WorldStart>,
    ) -> Result<Option<WorldStart>, StorageError> {
        let table = self.db()?.begin_read()?.open_table(META_TABLE)?;
        let saved = table.get(START_KEY)?;
        let saved =
            saved.map(|bytes| postcard::from_bytes::<(u32, _)>(bytes.value())).transpose()?;
        Ok(saved.filter(|&(at, _)| at == time).map_or(unsaved, |(_, start)| start))
    }

    #[cfg(test)]
    pub(crate) fn forget_start(&self) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
        tx.open_table(META_TABLE)?.remove(START_KEY)?;
        Ok(tx.commit()?)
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
        let tx = self.db()?.begin_write()?;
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
        let tx = self.db()?.begin_read()?;
        let tbl = tx.open_table(def)?;
        let mut out = Vec::new();
        for entry in tbl.iter()? {
            let (k, v) = entry?;
            out.push(map(k.value(), v.value()));
        }
        Ok(out)
    }

    pub fn save_user_wasm(&self, user: UserId, wasm_bytes: &[u8]) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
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
            let _ = tx.open_table(CODE_TIME_TABLE)?.remove(user.0)?;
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

    /// Scripts of players from before there were branches.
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

    /// `run` is the time of the active branch's upload if it runs from now on, in place of a wasm bot
    /// too.
    pub fn save_user_branches(
        &self,
        user: UserId,
        data: &UserCodeBranches,
        run: Option<u64>,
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
        let tx = self.db()?.begin_write()?;
        {
            tx.open_table(BRANCHES_TABLE)?.insert(user.0, bytes.as_slice())?;
            tx.open_table(ACTIVE_SIM_TABLE)?.insert(user.0, data.active_sim.as_str())?;
            if let Some(code_time) = run {
                tx.open_table(WASM_TABLE)?.remove(user.0)?;
                tx.open_table(CODE_TIME_TABLE)?.insert(user.0, code_time)?;
            }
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

    pub(crate) fn list_code_times(&self) -> Result<BTreeMap<UserId, u64>, StorageError> {
        let times = self.scan_entries(CODE_TIME_TABLE, |user, time| (UserId(user), time))?;
        Ok(times.into_iter().collect())
    }

    pub fn list_user_memories(&self) -> Result<Vec<(UserId, Vec<u8>)>, StorageError> {
        self.scan_entries(MEMORY_TABLE, |k, v| (UserId(k), v.to_vec()))
    }

    pub fn list_user_segments(&self) -> Result<Vec<(UserId, PersistedUserSegments)>, StorageError> {
        self.scan_decoded(SEGMENTS_TABLE)
    }

    pub fn load_user_extras(&self) -> Result<PersistedUserExtras, StorageError> {
        let tx = self.db()?.begin_read()?;
        let tbl = tx.open_table(USER_EXTRAS_TABLE)?;
        let Some(guard) = tbl.get(META_KEY)? else {
            return Ok(PersistedUserExtras::default());
        };
        let mut bytes = guard.value().to_vec();
        Ok(simd_json::serde::from_slice(&mut bytes)?)
    }

    pub fn save_token(&self, token: &str, user: UserId) -> Result<(), StorageError> {
        self.save_noted_token(token, user, None)
    }

    pub(crate) fn save_noted_token(
        &self,
        token: &str,
        user: UserId,
        note: Option<&str>,
    ) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
        tx.open_table(TOKEN_TABLE)?.insert(token, user.0)?;
        {
            let mut notes = tx.open_table(TOKEN_NOTES_TABLE)?;
            match note {
                Some(note) => notes.insert(token, note)?,
                None => notes.remove(token)?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes `tokens`, and the password of `password_of`, in one transaction.
    pub(crate) fn remove_credentials(
        &self,
        tokens: &[String],
        password_of: Option<UserId>,
    ) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
        {
            let mut tbl = tx.open_table(TOKEN_TABLE)?;
            let mut notes = tx.open_table(TOKEN_NOTES_TABLE)?;
            for token in tokens {
                tbl.remove(token.as_str())?;
                notes.remove(token.as_str())?;
            }
            if let Some(user) = password_of {
                tx.open_table(PASSWORD_TABLE)?.remove(user.0)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The accounts and their code stay.
    pub(crate) fn replace_world(
        &self,
        world: &World,
        start: Option<&WorldStart>,
    ) -> Result<(), StorageError> {
        let save = WorldSave {
            world,
            start,
            dirty_rooms: None,
            memories: BTreeMap::new(),
            segments: Vec::new(),
            extras: None,
        };
        self.save_atomic(&save.encode()?, None)
    }

    /// Copies the file. Every write needs the `WorldStore`, so the caller holding it means none
    /// runs, and `redb` has flushed each committed one.
    pub(crate) fn copy_file(&self, to: &Path) -> Result<(), StorageError> {
        std::fs::copy(&self.path, to)
            .map(drop)
            .map_err(|e| StorageError::Storage(redb::StorageError::Io(e)))
    }

    pub fn load_tokens(&self) -> Result<Vec<(String, UserId)>, StorageError> {
        self.scan_entries(TOKEN_TABLE, |k, v| (k.to_owned(), UserId(v)))
    }

    pub(crate) fn load_token_notes(&self) -> Result<Vec<(String, String)>, StorageError> {
        self.scan_entries(TOKEN_NOTES_TABLE, |k, v| (k.to_owned(), v.to_owned()))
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

    /// In place of any the user had.
    pub(crate) fn save_email(&self, email_lower: &str, user: UserId) -> Result<(), StorageError> {
        let tx = self.db()?.begin_write()?;
        {
            let mut emails = tx.open_table(EMAIL_TABLE)?;
            emails.retain(|_, owner| owner != user.0)?;
            emails.insert(email_lower, user.0)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_emails(&self) -> Result<Vec<(String, UserId)>, StorageError> {
        self.scan_entries(EMAIL_TABLE, |k, v| (k.to_owned(), UserId(v)))
    }

    pub fn list_steam_ids(&self) -> Result<Vec<(u64, UserId)>, StorageError> {
        self.scan_entries(STEAM_TABLE, |k, v| (k, UserId(v)))
    }
}

fn insert_account(tx: &WriteTransaction, account: &NewAccount<'_>) -> Result<(), StorageError> {
    let NewAccount { user, password, email_lower, steam_id, token } = *account;
    if let Some(record) = password {
        tx.open_table(PASSWORD_TABLE)?.insert(user.0, record.as_slice())?;
    }
    if let Some(email) = email_lower.filter(|e| !e.is_empty()) {
        tx.open_table(EMAIL_TABLE)?.insert(email, user.0)?;
    }
    if let Some(id) = steam_id {
        tx.open_table(STEAM_TABLE)?.insert(id, user.0)?;
    }
    tx.open_table(TOKEN_TABLE)?.insert(token, user.0)?;
    Ok(())
}

fn open_database(path: &Path) -> Result<Database, StorageError> {
    // It holds tokens and the players' code. An existing file keeps the mode its owner chose.
    #[cfg(unix)]
    let _ = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    };
    // Only a start and a backup read all of it. redb would keep up to 1 GiB.
    let db = Database::builder().set_cache_size(64 << 20).create(path)?;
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
        let _ = tx.open_table(TOKEN_NOTES_TABLE)?;
        let _ = tx.open_table(PASSWORD_TABLE)?;
        let _ = tx.open_table(EMAIL_TABLE)?;
        let _ = tx.open_table(STEAM_TABLE)?;
        let _ = tx.open_table(USER_EXTRAS_TABLE)?;
        let _ = tx.open_table(CODE_TIME_TABLE)?;
    }
    tx.commit()?;
    Ok(db)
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
        terminal_nodes: true,
        room_status: world.room_status.clone(),
        season12_scores: world.season12_scores.clone(),
        next_global_seq: world.next_global_seq(),
        invader_goal: world.invader_goal.clone(),
    };
    Ok(postcard::to_allocvec(&meta)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_keeps_the_layout_of_older_saves() {
        use overtick_engine::{LoggedActionKind, NpcMoveMemory, RoomState};
        use overtick_types::{Pos, Terrain};

        let id = ObjId::from_u64(7);
        let pos = Pos::new(3, 4).unwrap();
        let mut room = Room::from(RoomState::empty("W1N1".parse().unwrap(), Terrain::plain()));
        room.unknown_obstacles.push(pos);
        room.log_action(id, LoggedActionKind::Healed { by: pos });
        room.npc_move.insert(id, NpcMoveMemory { route: None, last_move: Some(9) });

        let bytes = postcard::to_allocvec(&room).unwrap();
        // Actions, NPC memory, then obstacles, straight after the last field a bot sees.
        let tail = (&room.actions, &room.npc_move, &room.unknown_obstacles);
        assert!(bytes.ends_with(&postcard::to_allocvec(&tail).unwrap()));
        assert_eq!(postcard::from_bytes::<Room>(&bytes).unwrap(), room);
    }

    #[test]
    fn a_room_that_could_have_a_terminal_node_but_has_none_is_awake_after_loading() {
        use overtick_engine::RoomState;
        use overtick_types::{Pos, Terrain, TileTerrain};

        let dir = std::env::temp_dir().join(format!("overtick-nodes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = WorldStore::open(dir.join("world.redb")).unwrap();
        let (plain, walled): (RoomName, RoomName) =
            ("W1N1".parse().unwrap(), "W2N1".parse().unwrap());
        let mut terrain = Terrain::plain();
        terrain.set(Pos::new(25, 25).unwrap(), TileTerrain::Wall);
        let mut world = World::new(5);
        world.insert_room(RoomState::empty(plain, Terrain::plain()));
        world.insert_room(RoomState::empty(walled, terrain));
        let awake_after_loading = |world: &World| {
            store.replace_world(world, None).unwrap();
            store.load_world().unwrap().unwrap().active_rooms
        };
        world.active_rooms.clear();
        assert_eq!(awake_after_loading(&world), [walled].into());
        world.active_rooms.insert(walled);
        world.step(&BTreeMap::new());
        world.active_rooms.clear();
        assert!(awake_after_loading(&world).is_empty(), "it has its node");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_neutral_structures_of_an_older_save_lose_their_hits() {
        use overtick_engine::RoomState;
        use overtick_types::{ObjId, Pos, Store, Structure, StructureData, Terrain};

        let dir = std::env::temp_dir().join(format!("overtick-extractor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = WorldStore::open(dir.join("world.redb")).unwrap();
        let name: RoomName = "W5N5".parse().unwrap();
        let mut room = RoomState::empty(name, Terrain::plain());
        let extractor = StructureData::Extractor { cooldown: 0 };
        let terminal = StructureData::Terminal { cooldown_time: 0 };
        let structures =
            [(1, None, extractor.clone()), (2, None, terminal), (3, Some(UserId(3)), extractor)];
        room.structures.extend(structures.map(|(id, owner, data)| Structure {
            id: ObjId::from_u64(id),
            pos: Pos::new(9, 9).unwrap(),
            owner,
            hits: 500,
            hits_max: 500,
            store: Store::default(),
            off: false,
            data,
        }));
        let mut world = World::new(5);
        world.insert_room(room);
        store.replace_world(&world, None).unwrap();
        let loaded = store.load_world().unwrap().unwrap();
        let hits: Vec<_> =
            loaded.rooms[&name].structures.iter().map(|s| (s.hits, s.hits_max)).collect();
        assert_eq!(hits, [(0, 0), (0, 0), (500, 500)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_store_that_could_not_reopen_recovers_later() {
        let dir = std::env::temp_dir().join(format!("overtick-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("world.redb");
        let mut store = WorldStore::open(&path).unwrap();
        store.save_token("t", UserId(1)).unwrap();

        store.path = dir.join("missing/world.redb");
        assert!(store.reopen().is_err());
        assert!(store.save_token("u", UserId(2)).is_err());

        store.path = path;
        store.reopen().unwrap();
        assert_eq!(store.load_tokens().unwrap(), [("t".to_owned(), UserId(1))]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_note_goes_with_its_token() {
        let path = std::env::temp_dir().join(format!("overtick-notes-{}.redb", std::process::id()));
        let store = WorldStore::open(&path).unwrap();
        for token in ["removed", "saved again", "kept"] {
            store.save_noted_token(token, UserId(1), Some("note")).unwrap();
        }
        store.remove_credentials(&["removed".to_owned()], None).unwrap();
        store.save_token("saved again", UserId(2)).unwrap();
        assert_eq!(store.load_token_notes().unwrap(), [("kept".to_owned(), "note".to_owned())]);
        std::fs::remove_file(&path).unwrap();
    }
}
