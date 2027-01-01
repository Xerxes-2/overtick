use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, TryLockError},
    io::Write as _,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use compio::{
    fs::{OpenOptions, create_dir_all, read, remove_file, rename},
    io::AsyncWriteAtExt,
};
use overtick_types::{RoomName, Terrain};
use overtick_wire::{
    codec::{Reader, Writer},
    record::fnv1a64,
};

use crate::{
    BlackboxError,
    schema::{
        ConsoleRow, QueryFilter, TickRow, TickSummary, encode_console_parquet,
        encode_ticks_parquet, find_keyframe_at_or_before, read_tick_rows, read_tick_summaries,
    },
};

const WAL_MAGIC: u32 = 0x4F54_574C;
const WAL_NAME: &str = "active.wal";
/// How far back a server may send a tick again. Further back, or with another record than the one
/// stored, it was reset or restored.
const MAX_REPEATED_TICKS: u32 = 20;
const MAX_CONSOLE_ROWS: usize = 20_000;
const MAX_SLICE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub dir: PathBuf,
    pub shard: String,
    pub flush_ticks: usize,
    pub max_days: u64,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct StoreStats {
    pub total_ticks: u64,
    pub buffered_ticks: usize,
    pub last_tick: Option<u32>,
    pub last_keyframe: Option<u32>,
    pub flushed_files: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Already stored.
    Repeat,
    Next,
    /// Ticks before it are missing.
    AfterGap,
}

#[derive(Debug)]
struct StoreInner {
    cfg: StoreConfig,
    ticks_dir: PathBuf,
    /// Not in Parquet yet, but in the WAL.
    tick_buf: Vec<Arc<TickRow>>,
    flush_at: usize,
    console_buf: Vec<ConsoleRow>,
    wal_pos: u64,
    /// The hash of each record among the last `MAX_REPEATED_TICKS` ticks.
    recent: BTreeMap<u32, u64>,
    stats: StoreStats,
    /// `None` for a reader.
    _lock: Option<File>,
}

impl StoreInner {
    fn new(cfg: StoreConfig, ticks_dir: PathBuf, rows: Vec<TickRow>, lock: Option<File>) -> Self {
        Self {
            flush_at: cfg.flush_ticks.max(1),
            cfg,
            ticks_dir,
            tick_buf: rows.into_iter().map(Arc::new).collect(),
            console_buf: Vec::new(),
            wal_pos: 0,
            recent: BTreeMap::new(),
            stats: StoreStats::default(),
            _lock: lock,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    inner: Arc<Mutex<StoreInner>>,
}

impl Store {
    fn lock(&self) -> MutexGuard<'_, StoreInner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub async fn open(cfg: StoreConfig) -> Result<Self, BlackboxError> {
        create_dir_all(cfg.dir.join("terrain").join(&cfg.shard)).await?;
        let lock = lock_shard(&cfg.dir, &cfg.shard)?;
        for kind in ["ticks", "console"] {
            let root = cfg.dir.join(kind);
            create_dir_all(root.join(&cfg.shard)).await?;
            adopt_unsharded(&root, &cfg.shard)?;
        }
        let ticks_dir = cfg.dir.join("ticks").join(&cfg.shard);
        let recovered = recover_wal(&ticks_dir.join(WAL_NAME)).await?;
        let inner = StoreInner::new(cfg, ticks_dir.clone(), recovered, Some(lock));
        let store = Self { inner: Arc::new(Mutex::new(inner)) };
        if store.stats().buffered_ticks > 0 {
            store.flush_ticks().await?;
        }
        let files = list_tick_parquet_files(&ticks_dir)?;
        if let Some(last) = files.iter().map(|&(_, _, hi)| hi).max() {
            let from = last.saturating_sub(MAX_REPEATED_TICKS);
            let mut st = store.lock();
            st.stats.last_tick = Some(last);
            let rows: Option<Vec<_>> = files
                .iter()
                .filter(|&&(_, _, hi)| hi >= from)
                .map(|(path, ..)| read_or_skip(path, |raw| read_tick_rows(raw, from, last)))
                .collect();
            let rows = rows.iter().flatten().flatten();
            st.recent = rows.map(|row| (row.meta.tick, fnv1a64(&row.packet))).collect();
        }
        store.open_fresh_wal().await?;
        Ok(store)
    }

    /// Read-only view safe to run alongside a live collector (never mutates `active.wal`).
    pub fn open_readonly(dir: PathBuf, shard: String) -> Result<Self, BlackboxError> {
        let root = dir.join("ticks");
        let mut ticks_dir = root.join(&shard);
        if !ticks_dir.exists() && root.join(WAL_NAME).exists() {
            ticks_dir = root;
        } else if !ticks_dir.exists() {
            let shards = std::fs::read_dir(&root).into_iter().flatten().flatten();
            let mut shards: Vec<_> = shards.map(|e| e.file_name().display().to_string()).collect();
            shards.sort();
            return Err(BlackboxError::Msg(format!(
                "no recording of {shard} in {}, which has {shards:?}",
                root.display()
            )));
        }
        let wal_path = ticks_dir.join(WAL_NAME);
        let wal_rows = if wal_path.exists() {
            decode_wal_bytes(&std::fs::read(&wal_path)?)
        } else {
            Vec::new()
        };
        let cfg = StoreConfig { dir, shard, flush_ticks: 1000, max_days: 0, max_bytes: 0 };
        let inner = StoreInner::new(cfg, ticks_dir, wal_rows, None);
        Ok(Self { inner: Arc::new(Mutex::new(inner)) })
    }

    #[must_use]
    pub fn stats(&self) -> StoreStats {
        let s = self.lock();
        StoreStats { buffered_ticks: s.tick_buf.len(), ..s.stats.clone() }
    }

    pub async fn push_tick(&self, row: TickRow) -> Result<Pushed, BlackboxError> {
        let tick = row.meta.tick;
        let hash = fnv1a64(&row.packet);
        let (mut last, is_known) = {
            let st = self.lock();
            // None are known if a file of these ticks is damaged.
            (st.stats.last_tick, st.recent.is_empty() || st.recent.get(&tick) == Some(&hash))
        };
        if let Some(prev) = last.filter(|&prev| tick <= prev) {
            if tick.saturating_add(MAX_REPEATED_TICKS) >= prev && is_known {
                return Ok(Pushed::Repeat);
            }
            self.end_recording(prev, tick).await?;
            last = None;
        }
        self.append_wal(encode_wal_entry(&row)).await?;
        let should_flush = {
            let mut st = self.lock();
            st.stats.total_ticks += 1;
            st.stats.last_tick = Some(tick);
            st.recent.insert(tick, hash);
            st.recent = st.recent.split_off(&tick.saturating_sub(MAX_REPEATED_TICKS));
            if row.meta.is_keyframe {
                st.stats.last_keyframe = Some(tick);
            }
            st.tick_buf.push(Arc::new(row));
            st.tick_buf.len() >= st.flush_at
        };
        if should_flush && let Err(e) = self.flush_ticks().await {
            let mut st = self.lock();
            st.flush_at = st.tick_buf.len() + st.cfg.flush_ticks / 10 + 1;
            eprintln!("blackbox: {} ticks stay in the WAL for now: {e}", st.tick_buf.len());
        }
        Ok(if last.is_some_and(|prev| prev + 1 == tick) { Pushed::Next } else { Pushed::AfterGap })
    }

    /// Ticks start over, so what is there makes room: one recording has each tick once.
    async fn end_recording(&self, last: u32, tick: u32) -> Result<(), BlackboxError> {
        self.flush_ticks().await?;
        let (dir, shard) = {
            let st = self.lock();
            (st.ticks_dir.clone(), st.cfg.shard.clone())
        };
        let ended = dir.with_file_name(format!("{shard}-ended-{}", now_ms()));
        rename(&dir, &ended).await?;
        eprintln!("blackbox: t{tick} after t{last}; what came before is in {}", ended.display());
        {
            let mut st = self.lock();
            st.stats.last_tick = None;
            st.recent.clear();
        }
        create_dir_all(&dir).await?;
        self.open_fresh_wal().await
    }

    pub async fn push_console(&self, row: ConsoleRow) -> Result<(), BlackboxError> {
        let should_flush = {
            let mut st = self.lock();
            st.console_buf.push(row);
            st.console_buf.len().is_multiple_of(1000)
        };
        if should_flush && let Err(e) = self.flush_console().await {
            let mut st = self.lock();
            let over = st.console_buf.len().saturating_sub(MAX_CONSOLE_ROWS);
            st.console_buf.drain(..over);
            eprintln!("blackbox: console lines not written yet: {e}");
        }
        Ok(())
    }

    pub async fn flush_all(&self) -> Result<(), BlackboxError> {
        let ticks = self.flush_ticks().await;
        self.flush_console().await?;
        ticks
    }

    /// The rows stay readable, and in the WAL, until their file is on disk.
    pub async fn flush_ticks(&self) -> Result<(), BlackboxError> {
        let (rows, dir) = {
            let st = self.lock();
            (st.tick_buf.clone(), st.ticks_dir.clone())
        };
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Ok(());
        };
        let name = format!("t{:09}-t{:09}.parquet", first.meta.tick, last.meta.tick);
        let path = dir.join(utc_day_string(first.meta.ts_ms)).join(name);
        let written = rows.len();
        write_archive(path, move || encode_ticks_parquet(&rows)).await?;
        {
            let mut st = self.lock();
            st.tick_buf.drain(..written);
            st.flush_at = st.cfg.flush_ticks.max(1);
            st.stats.flushed_files += 1;
        }
        self.open_fresh_wal().await?;
        self.enforce_retention("ticks").await
    }

    pub async fn flush_console(&self) -> Result<(), BlackboxError> {
        let (rows, dir) = {
            let st = self.lock();
            (st.console_buf.clone(), st.cfg.dir.join("console").join(&st.cfg.shard))
        };
        let Some(ts) = rows.first().map(|r| r.ts_ms) else {
            return Ok(());
        };
        let path = dir.join(utc_day_string(ts)).join(format!("c{ts}.parquet"));
        let written = rows.len();
        write_archive(path, move || encode_console_parquet(&rows)).await?;
        self.lock().console_buf.drain(..written);
        self.enforce_retention("console").await
    }

    pub async fn has_terrain(&self, room: &str) -> bool {
        self.terrain_path(room).is_ok_and(|p| p.exists())
    }

    pub async fn save_terrain(&self, room: &str, encoded: &str) -> Result<(), BlackboxError> {
        let path = self.terrain_path(room)?;
        let encoded = encoded.as_bytes().to_vec();
        write_archive(path, move || Ok(encoded)).await
    }

    pub fn load_terrain_sync(&self, room: &str) -> Result<Option<String>, BlackboxError> {
        let path = self.terrain_path(room)?;
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(std::fs::read_to_string(&path)?))
    }

    pub fn query_index_sync(
        &self,
        filter: &QueryFilter,
    ) -> Result<Vec<TickSummary>, BlackboxError> {
        let (dir, live_rows) = {
            let st = self.lock();
            let live: Vec<TickSummary> = st.tick_buf.iter().map(|r| r.meta.clone()).collect();
            (st.ticks_dir.clone(), live)
        };
        let files = list_tick_parquet_files(&dir)?;
        let mut out = Vec::new();
        for (path, f_lo, f_hi) in files {
            if !file_overlaps(f_lo, f_hi, filter.from, filter.to) {
                continue;
            }
            out.extend(
                read_or_skip(&path, |raw| read_tick_summaries(raw, filter)).unwrap_or_default(),
            );
            if filter.limit.is_some_and(|n| out.len() >= n) {
                out.truncate(filter.limit.unwrap_or(out.len()));
                return Ok(out);
            }
        }
        for s in live_rows {
            if filter.matches(&s) {
                out.push(s);
                if filter.limit.is_some_and(|n| out.len() >= n) {
                    break;
                }
            }
        }
        out.sort_by_key(|s| s.tick);
        out.dedup_by_key(|s| s.tick);
        if let Some(lim) = filter.limit {
            out.truncate(lim);
        }
        Ok(out)
    }

    pub fn slice_parquet_sync(&self, from: u32, to: u32) -> Result<Vec<u8>, BlackboxError> {
        let (dir, live_buf) = {
            let st = self.lock();
            (st.ticks_dir.clone(), st.tick_buf.clone())
        };
        let files = list_tick_parquet_files(&dir)?;
        let start = resolve_slice_start(&files, &live_buf, from);
        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut add = |more: Vec<Arc<TickRow>>| {
            bytes += more.iter().map(|r| r.packet.len()).sum::<usize>();
            rows.extend(more);
            if bytes > MAX_SLICE_BYTES {
                return Err(BlackboxError::Msg(
                    "the slice is too large, ask for fewer ticks".into(),
                ));
            }
            Ok(())
        };
        for (path, f_lo, f_hi) in files {
            if file_overlaps(f_lo, f_hi, Some(start), Some(to))
                && let Some(part) = read_or_skip(&path, |raw| read_tick_rows(raw, start, to))
            {
                add(part.into_iter().map(Arc::new).collect())?;
            }
        }
        add(live_buf.into_iter().filter(|r| (start..=to).contains(&r.meta.tick)).collect())?;
        rows.sort_by_key(|r| r.meta.tick);
        rows.dedup_by_key(|r| r.meta.tick);
        encode_ticks_parquet(&rows)
    }

    pub async fn query_index(
        &self,
        filter: QueryFilter,
    ) -> Result<Vec<TickSummary>, BlackboxError> {
        let this = self.clone();
        compio::runtime::spawn_blocking(move || this.query_index_sync(&filter))
            .await
            .map_err(|_| BlackboxError::Msg("query task panicked".into()))?
    }

    pub async fn slice_parquet(&self, from: u32, to: u32) -> Result<Vec<u8>, BlackboxError> {
        let this = self.clone();
        compio::runtime::spawn_blocking(move || this.slice_parquet_sync(from, to))
            .await
            .map_err(|_| BlackboxError::Msg("slice task panicked".into()))?
    }

    pub async fn load_terrain(&self, room: String) -> Result<Option<String>, BlackboxError> {
        let this = self.clone();
        compio::runtime::spawn_blocking(move || this.load_terrain_sync(&room))
            .await
            .map_err(|_| BlackboxError::Msg("terrain task panicked".into()))?
    }

    fn terrain_path(&self, room: &str) -> Result<PathBuf, BlackboxError> {
        let parsed = RoomName::from_str(room)
            .map_err(|_| BlackboxError::Msg(format!("invalid room name: {room}")))?;
        let st = self.lock();
        Ok(st.cfg.dir.join("terrain").join(&st.cfg.shard).join(parsed.to_string()))
    }

    async fn open_fresh_wal(&self) -> Result<(), BlackboxError> {
        let wal_path = self.lock().ticks_dir.join(WAL_NAME);
        let _ = OpenOptions::new().create(true).write(true).truncate(true).open(&wal_path).await?;
        self.lock().wal_pos = 0;
        Ok(())
    }

    async fn append_wal(&self, bytes: Vec<u8>) -> Result<(), BlackboxError> {
        let (wal_path, pos) = {
            let st = self.lock();
            (st.ticks_dir.join(WAL_NAME), st.wal_pos)
        };
        let mut file = OpenOptions::new().create(true).write(true).open(&wal_path).await?;
        let len = bytes.len() as u64;
        file.write_all_at(bytes, pos).await.0?;
        self.lock().wal_pos = pos + len;
        Ok(())
    }

    async fn enforce_retention(&self, kind: &str) -> Result<(), BlackboxError> {
        let (root, max_days, max_bytes) = {
            let st = self.lock();
            (st.cfg.dir.join(kind), st.cfg.max_days, st.cfg.max_bytes)
        };
        enforce_retention(&root, max_days, max_bytes).await
    }
}

/// Held until the store is dropped: two collectors would write over each other's WAL.
fn lock_shard(dir: &Path, shard: &str) -> Result<File, BlackboxError> {
    let path = dir.join(format!("{shard}.lock"));
    let file = File::options().create(true).truncate(false).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(BlackboxError::Msg(format!(
            "another collector already records {shard} into {}",
            dir.display()
        ))),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Up to 0.2.6 all shards shared `root`: what it holds is taken as this shard's.
fn adopt_unsharded(root: &Path, shard: &str) -> Result<(), BlackboxError> {
    let is_day = |n: &str| {
        n.len() == 10 && n.bytes().enumerate().all(|(i, b)| matches!(i, 4 | 7) == (b == b'-'))
    };
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_str().is_some_and(|n| n == WAL_NAME || is_day(n)) {
            continue;
        }
        let target = root.join(shard).join(&name);
        if target.exists() {
            eprintln!("blackbox: {} stays, {shard} has its own", entry.path().display());
        } else {
            std::fs::rename(entry.path(), target)?;
        }
    }
    Ok(())
}

/// A damaged file, or one removed meanwhile, costs only its own ticks.
fn read_or_skip<T>(
    path: &Path,
    parse: impl FnOnce(Bytes) -> Result<T, BlackboxError>,
) -> Option<T> {
    std::fs::read(path)
        .map_err(BlackboxError::from)
        .and_then(|raw| parse(raw.into()))
        .map_err(|e| eprintln!("blackbox: skipping {}: {e}", path.display()))
        .ok()
}

fn resolve_slice_start(files: &[(PathBuf, u32, u32)], live_buf: &[Arc<TickRow>], from: u32) -> u32 {
    let live = live_buf.iter().map(|r| &r.meta).filter(|m| m.tick <= from && m.is_keyframe);
    let archived =
        files.iter().rev().filter(|(_, lo, _)| *lo <= from).find_map(|(path, ..)| {
            read_or_skip(path, |raw| find_keyframe_at_or_before(raw, from))?
        });
    live.map(|m| m.tick).max().max(archived).unwrap_or(from)
}

/// On disk for good when it returns, so that the WAL behind it may go.
async fn write_archive(
    path: PathBuf,
    encode: impl FnOnce() -> Result<Vec<u8>, BlackboxError> + Send + 'static,
) -> Result<(), BlackboxError> {
    compio::runtime::spawn_blocking(move || {
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = path.with_extension("tmp");
        let mut file = File::create(&tmp)?;
        file.write_all(&encode()?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    })
    .await
    .map_err(|_| BlackboxError::Msg("the write task panicked".into()))?
}

fn encode_wal_entry(row: &TickRow) -> Vec<u8> {
    let mut body = Vec::with_capacity(row.packet.len() + 96);
    let mut w = Writer::new(&mut body);
    w.u32(row.meta.tick);
    w.i64(row.meta.ts_ms);
    w.bool(row.meta.is_keyframe);
    w.bool(row.meta.is_cold_start);
    w.opt(row.meta.cpu.as_ref(), |w, &c| w.u64(c.to_bits()));
    w.opt_i32(row.meta.bucket);
    w.u16(row.meta.fault_count);
    w.u16(row.meta.refusal_count);
    w.u64(row.meta.out_hash);
    w.u64(row.meta.mem_hash);
    w.opt_str(row.meta.obs_json.as_deref());
    w.bytes(&row.packet);

    let mut framed = Vec::with_capacity(body.len() + 8);
    let mut fw = Writer::new(&mut framed);
    fw.u32(WAL_MAGIC);
    fw.bytes(&body);
    framed
}

async fn recover_wal(path: &Path) -> Result<Vec<TickRow>, BlackboxError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = read(path).await?;
    Ok(decode_wal_bytes(&raw))
}

fn decode_wal_bytes(raw: &[u8]) -> Vec<TickRow> {
    let mut r = Reader::new(raw);
    let mut out = Vec::new();
    while let Ok(magic) = r.u32() {
        if magic != WAL_MAGIC {
            break;
        }
        let Ok(slice) = r.bytes() else {
            break;
        };
        if let Ok(row) = decode_wal_body(slice) {
            out.push(row);
        }
    }
    out
}

fn decode_wal_body(slice: &[u8]) -> Result<TickRow, overtick_wire::WireError> {
    let mut r = Reader::new(slice);
    let tick = r.u32()?;
    let ts_ms = r.i64()?;
    let is_keyframe = r.bool()?;
    let is_cold_start = r.bool()?;
    let cpu = if r.u8()? != 0 { Some(f64::from_bits(r.u64()?)) } else { None };
    let bucket = if r.u8()? != 0 { Some(r.i32()?) } else { None };
    let fault_count = r.u16()?;
    let refusal_count = r.u16()?;
    let out_hash = r.u64()?;
    let mem_hash = r.u64()?;
    let obs_json = if r.u8()? != 0 { Some(r.str()?.to_owned()) } else { None };
    let packet = r.bytes()?.to_vec();
    Ok(TickRow {
        meta: TickSummary {
            tick,
            ts_ms,
            is_keyframe,
            is_cold_start,
            cpu,
            bucket,
            fault_count,
            refusal_count,
            out_hash,
            mem_hash,
            obs_json,
        },
        packet,
    })
}

pub fn load_tick_rows(
    path: &Path,
    from: Option<u32>,
    to: Option<u32>,
) -> Result<Vec<TickRow>, BlackboxError> {
    if !path.exists() {
        return Err(BlackboxError::Msg(format!("input path not found: {}", path.display())));
    }
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(BlackboxError::Msg(format!("invalid tick range: --from {f} > --to {t}")));
    }
    let hi = to.unwrap_or(u32::MAX);
    if path.is_file() {
        let raw = Bytes::from(std::fs::read(path)?);
        let lo = match from {
            Some(f) => find_keyframe_at_or_before(raw.clone(), f)?.unwrap_or(f),
            None => 0,
        };
        return Ok(without_broken_ticks(read_tick_rows(raw, lo, hi)?));
    }
    let files = list_tick_parquet_files(path)?;
    let recordings: BTreeSet<&Path> =
        files.iter().filter_map(|(p, ..)| p.parent()?.parent()).collect();
    if recordings.len() > 1 {
        let names: Vec<_> = recordings.iter().map(|p| p.display().to_string()).collect();
        return Err(BlackboxError::Msg(format!("name one recording of: {}", names.join(", "))));
    }
    let lo = from.map_or(0, |f| resolve_slice_start(&files, &[], f));
    let mut rows = Vec::new();
    for (p, f_lo, f_hi) in files {
        if f_hi < lo || f_lo > hi {
            continue;
        }
        rows.extend(read_or_skip(&p, |raw| read_tick_rows(raw, lo, hi)).unwrap_or_default());
    }
    rows.sort_by_key(|r| r.meta.tick);
    rows.dedup_by_key(|r| r.meta.tick);
    Ok(without_broken_ticks(rows))
}

/// A tick builds on the one before: after a gap nothing is right until a keyframe.
fn without_broken_ticks(rows: Vec<TickRow>) -> Vec<TickRow> {
    let mut prev = None;
    let mut broken: Option<(u32, u32)> = None;
    let mut kept = Vec::with_capacity(rows.len());
    let report = |broken: Option<(u32, u32)>| {
        if let Some((lo, hi)) = broken {
            eprintln!("blackbox: leaving out t{lo}-t{hi}: ticks before them were not recorded");
        }
    };
    for row in rows {
        let tick = row.meta.tick;
        let follows = broken.is_none() && prev.is_some_and(|p| p + 1 == tick);
        prev = Some(tick);
        if follows || row.meta.is_keyframe {
            report(broken.take());
            kept.push(row);
        } else {
            broken = Some((broken.map_or(tick, |(lo, _)| lo), tick));
        }
    }
    report(broken);
    kept
}

/// A room's terrain as the collector and official `encoded` answers keep it: one file per room.
pub(crate) fn read_terrain(dir: &Path, room: RoomName) -> Option<Terrain> {
    let text = std::fs::read_to_string(dir.join(room.to_string())).ok()?;
    Terrain::from_screeps_str(text.trim()).ok()
}

pub fn list_tick_parquet_files(root: &Path) -> Result<Vec<(PathBuf, u32, u32)>, BlackboxError> {
    let mut files = Vec::new();
    collect_parquet_paths(root, &mut files)?;
    let mut parsed: Vec<_> = files
        .into_iter()
        .filter_map(|p| parse_tick_range(&p).map(|(lo, hi)| (p, lo, hi)))
        .collect();
    parsed.sort_by_key(|(_, lo, _)| *lo);
    Ok(parsed)
}

fn collect_parquet_paths(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), BlackboxError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_parquet_paths(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "parquet") {
            out.push(path);
        }
    }
    Ok(())
}

fn parse_tick_range(path: &Path) -> Option<(u32, u32)> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".parquet")?;
    let (a, b) = stem.split_once('-')?;
    let lo = a.strip_prefix('t')?.parse().ok()?;
    let hi = b.strip_prefix('t')?.parse().ok()?;
    Some((lo, hi))
}

fn file_overlaps(f_lo: u32, f_hi: u32, from: Option<u32>, to: Option<u32>) -> bool {
    if from.is_some_and(|lo| f_hi < lo) {
        return false;
    }
    if to.is_some_and(|hi| f_lo > hi) {
        return false;
    }
    true
}

async fn enforce_retention(
    root: &Path,
    max_days: u64,
    max_bytes: u64,
) -> Result<(), BlackboxError> {
    let mut paths = Vec::new();
    collect_parquet_paths(root, &mut paths)?;
    let mut files: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some((meta.modified().ok()?, path, meta.len()))
        })
        .collect();
    files.sort();
    let max_age = Duration::from_secs(max_days.saturating_mul(86_400));
    let cutoff = SystemTime::now().checked_sub(max_age).filter(|_| max_days > 0);
    let mut total_bytes: u64 = files.iter().map(|(_, _, len)| len).sum();
    for (modified, path, len) in files {
        let is_old = cutoff.is_some_and(|c| modified < c);
        if !is_old && (max_bytes == 0 || total_bytes <= max_bytes) {
            break;
        }
        let _ = remove_file(&path).await;
        total_bytes -= len;
    }
    Ok(())
}

#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// Howard Hinnant's civil-from-days conversion (avoids a `chrono` runtime dependency).
#[must_use]
pub fn utc_day_string(ts_ms: i64) -> String {
    let days = ts_ms.div_euclid(86_400_000) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = (days - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_row(tick: u32, kf: bool) -> TickRow {
        TickRow {
            meta: TickSummary {
                tick,
                ts_ms: 1_766_361_600_000 + i64::from(tick) * 3000,
                is_keyframe: kf,
                is_cold_start: kf,
                cpu: Some(8.5),
                bucket: Some(9800),
                fault_count: 0,
                refusal_count: 0,
                out_hash: u64::from(tick),
                mem_hash: u64::from(tick) * 2,
                obs_json: Some(r#"{"cpu":8.5}"#.into()),
            },
            packet: vec![tick as u8; 32],
        }
    }

    #[compio::test]
    async fn wal_recovery_readonly_and_parquet_slice() {
        let dir = std::env::temp_dir().join(format!("otbb-test-{}", now_ms()));
        let cfg = StoreConfig {
            dir: dir.clone(),
            shard: "shardSeason".into(),
            flush_ticks: 2,
            max_days: 7,
            max_bytes: 100_000_000,
        };
        let store = Store::open(cfg.clone()).await.unwrap();
        store.push_tick(mk_row(100, true)).await.unwrap();
        store.push_tick(mk_row(101, false)).await.unwrap();
        store.push_tick(mk_row(102, false)).await.unwrap();
        store.push_tick(mk_row(102, false)).await.unwrap();
        assert_eq!(store.stats().total_ticks, 3);
        assert_eq!(store.stats().buffered_ticks, 1);
        assert!(Store::open(cfg.clone()).await.is_err(), "one collector per shard");

        let wal = dir.join("ticks/shardSeason/active.wal");
        let wal_len_before = std::fs::metadata(&wal).unwrap().len();
        let ro = Store::open_readonly(dir.clone(), "shardSeason".into()).unwrap();
        assert_eq!(ro.query_index_sync(&QueryFilter::default()).unwrap().len(), 3);
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), wal_len_before);
        assert!(ro.load_terrain_sync("../escape").is_err());

        drop(store);
        let reopened = Store::open(cfg).await.unwrap();
        let slice = reopened.slice_parquet(101, 102).await.unwrap();
        let rows = read_tick_rows(Bytes::from(slice), 0, u32::MAX).unwrap();
        let ticks: Vec<u32> = rows.iter().map(|r| r.meta.tick).collect();
        assert_eq!(ticks, vec![100, 101, 102]);

        let _ = std::fs::remove_dir_all(&dir);
    }
    fn config(name: &str, shard: &str, flush_ticks: usize) -> StoreConfig {
        let dir = std::env::temp_dir().join(format!("otbb-{name}-{}", now_ms()));
        StoreConfig { dir, shard: shard.into(), flush_ticks, max_days: 7, max_bytes: 1 << 30 }
    }

    fn ticks(store: &Store) -> Vec<u32> {
        let rows = store.query_index_sync(&QueryFilter::default()).unwrap();
        rows.iter().map(|r| r.tick).collect()
    }

    #[compio::test]
    async fn failed_flush_keeps_its_ticks() {
        let cfg = config("full", "s", 2);
        let store = Store::open(cfg.clone()).await.unwrap();
        // A file where the day's directory goes, for a disk that is full.
        let day = cfg.dir.join("ticks/s").join(utc_day_string(mk_row(1, true).meta.ts_ms));
        std::fs::write(&day, b"").unwrap();
        for tick in 1..=2 {
            store.push_tick(mk_row(tick, tick == 1)).await.unwrap();
        }
        assert_eq!(ticks(&store), [1, 2]);
        drop(store);
        assert!(Store::open(cfg.clone()).await.is_err());

        std::fs::remove_file(&day).unwrap();
        let store = Store::open(cfg.clone()).await.unwrap();
        assert_eq!(store.push_tick(mk_row(3, false)).await.unwrap(), Pushed::Next);
        assert_eq!(ticks(&store), [1, 2, 3]);
        let _ = std::fs::remove_dir_all(&cfg.dir);
    }

    #[compio::test]
    async fn server_reset_starts_a_recording_of_its_own() {
        let cfg = config("reset", "s", 100);
        let store = Store::open(cfg.clone()).await.unwrap();
        for tick in [5000, 5001, 5001] {
            store.push_tick(mk_row(tick, true)).await.unwrap();
        }
        drop(store);
        let store = Store::open(cfg.clone()).await.unwrap();
        assert_eq!(store.push_tick(mk_row(5000, true)).await.unwrap(), Pushed::Repeat);
        assert_eq!(store.push_tick(mk_row(1, true)).await.unwrap(), Pushed::AfterGap);
        assert_eq!(store.push_tick(mk_row(2, false)).await.unwrap(), Pushed::Next);
        store.flush_all().await.unwrap();
        assert_eq!(ticks(&store), [1, 2]);

        let all = load_tick_rows(&cfg.dir, None, None).unwrap_err().to_string();
        let ended = all.split(", ").find(|p| p.contains("-ended-")).unwrap();
        let ended = ended.rsplit(": ").next().unwrap();
        let rows = load_tick_rows(Path::new(ended), None, None).unwrap();
        assert_eq!(rows.iter().map(|r| r.meta.tick).collect::<Vec<_>>(), [5000, 5001]);
        let _ = std::fs::remove_dir_all(&cfg.dir);
    }

    #[compio::test]
    async fn a_short_way_back_is_a_reset_if_the_records_differ() {
        let differs = |row: &mut TickRow| row.packet[0] = 0;
        // Tick 47 was missed, so what it was is not known.
        let missed = |_: &mut TickRow| {};
        for (reopened, is_missed) in [(false, false), (true, false), (false, true), (true, true)] {
            let cfg = config(&format!("restored-{reopened}-{is_missed}"), "s", 100);
            let mut store = Store::open(cfg.clone()).await.unwrap();
            for tick in (1..=50).filter(|&t| t != 47 || !is_missed) {
                store.push_tick(mk_row(tick, tick == 1)).await.unwrap();
            }
            if reopened {
                drop(store);
                store = Store::open(cfg.clone()).await.unwrap();
            }
            assert_eq!(store.push_tick(mk_row(46, false)).await.unwrap(), Pushed::Repeat);
            let mut other = mk_row(47, true);
            if is_missed {
                missed(&mut other)
            } else {
                differs(&mut other)
            }
            assert_eq!(store.push_tick(other).await.unwrap(), Pushed::AfterGap);
            assert_eq!(store.push_tick(mk_row(48, false)).await.unwrap(), Pushed::Next);
            assert_eq!(ticks(&store), [47, 48]);
            let _ = std::fs::remove_dir_all(&cfg.dir);
        }
    }

    #[compio::test]
    async fn shards_share_a_directory_and_the_first_takes_an_old_one() {
        let cfg = config("shards", "shard0", 100);
        let old = cfg.dir.join("ticks");
        std::fs::create_dir_all(old.join("2025-12-22")).unwrap();
        let rows = [Arc::new(mk_row(7, true))];
        let archive = encode_ticks_parquet(&rows).unwrap();
        std::fs::write(old.join("2025-12-22/t000000007-t000000007.parquet"), archive).unwrap();
        std::fs::write(old.join("active.wal"), encode_wal_entry(&mk_row(8, false))).unwrap();
        let reader = Store::open_readonly(cfg.dir.clone(), "shard0".into()).unwrap();
        assert_eq!(ticks(&reader), [7, 8]);

        let a = Store::open(cfg.clone()).await.unwrap();
        let b = Store::open(StoreConfig { shard: "shard1".into(), ..cfg.clone() }).await.unwrap();
        a.push_tick(mk_row(9, false)).await.unwrap();
        b.push_tick(mk_row(1, true)).await.unwrap();
        assert_eq!((ticks(&a), ticks(&b)), (vec![7, 8, 9], vec![1]));
        let other = Store::open_readonly(cfg.dir.clone(), "shard9".into()).err().unwrap();
        assert!(other.to_string().contains("shard1"), "{other}");

        std::fs::write(old.join("shard0/t000000002-t000000003.parquet"), b"cut").unwrap();
        assert_eq!(ticks(&a), [7, 8, 9], "a damaged file costs only its ticks");
        let _ = std::fs::remove_dir_all(&cfg.dir);
    }

    #[test]
    fn ticks_after_a_gap_wait_for_a_keyframe() {
        let ticks =
            [(1, false), (2, true), (3, false), (5, false), (6, false), (7, true), (8, false)];
        let rows = ticks.map(|(tick, kf)| mk_row(tick, kf)).to_vec();
        let kept = without_broken_ticks(rows);
        assert_eq!(kept.iter().map(|r| r.meta.tick).collect::<Vec<_>>(), [2, 3, 7, 8]);
    }
}
