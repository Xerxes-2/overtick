use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use overtick_types::{GlobalIntent, Intent, RoomName, Terrain};
use overtick_wire::{
    ABI_MODULE, ChannelId, EXPORT_ALLOC, EXPORT_MEMORY, EXPORT_TICK, FN_CPU_USED, FN_FETCH_CHANNEL,
    FN_FLUSH_BATCH, FN_GET_TERRAIN, FN_HAS_TERMINAL_CONN, FN_HOST_EXT, FN_LOG,
    HOST_EXT_KEYFRAME_FLAG, HOST_EXT_RECORD_EMIT, HOST_EXT_TERMINAL_CONN,
    codec::{Reader, Writer},
    frame::{decode_segments, decode_tick_header},
    record::{
        KeyframeFlags, RecordPacket, combine_hash, decode_record_packet, fnv1a64,
        hash_batch_decisions,
    },
};
use wasmtime::{
    Caller, Engine, InstancePre, Linker, Memory, Module, Store as WasmStore, TypedFunc,
};

use crate::{
    BlackboxError,
    inspect::{
        EntityLabels, FrameDecoder, TickFilter, format_global_intent, format_intent,
        intent_mentions_creep,
    },
    schema::TickRow,
    store::{load_tick_rows, read_terrain},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickHashes {
    pub tick: u32,
    pub expected_out: u64,
    pub actual_out: u64,
    pub expected_mem: u64,
    pub actual_mem: u64,
    pub expected_panic: bool,
    pub actual_panic: bool,
}

impl TickHashes {
    #[must_use]
    pub const fn matches(self) -> bool {
        self.actual_out == self.expected_out
            && self.actual_mem == self.expected_mem
            && self.actual_panic == self.expected_panic
    }

    const fn died_alone(self) -> bool {
        self.actual_panic && !self.expected_panic
    }
}

/// Where a replayed bot died and the recorded one lived on. What was recorded next builds on a heap
/// the replay no longer has, up to the recorded bot's own next start.
#[derive(Debug, Default)]
pub struct Deaths {
    pub ticks: Vec<u32>,
    /// Ticks asked for that were not replayed.
    pub skipped: usize,
    is_dead: bool,
}

impl Deaths {
    fn skips(&mut self, pkt: &RecordPacket, filter: &TickFilter) -> bool {
        self.is_dead &= !pkt.is_cold_start();
        self.skipped += usize::from(self.is_dead && filter.contains_tick(pkt.tick));
        self.is_dead
    }

    fn record(&mut self, tick: u32) {
        self.ticks.push(tick);
        self.is_dead = true;
    }
}

/// What a bot asked for that the recording does not hold.
#[derive(Debug, Default)]
pub struct Missing {
    /// It saw plains there.
    pub terrain: BTreeSet<RoomName>,
    /// It saw them empty: the recorded bot did not read them on that tick.
    pub channels: BTreeSet<ChannelId>,
}

impl Missing {
    fn append(&mut self, other: &mut Self) {
        self.terrain.append(&mut other.terrain);
        self.channels.append(&mut other.channels);
    }
}

#[derive(Debug, Default)]
pub struct ReplayReport {
    pub ticks: usize,
    /// As [`DiffReport::warm_start`].
    pub warm_start: Option<u32>,
    pub mismatches: Vec<TickHashes>,
    pub details: Vec<TickReplayDetail>,
    pub deaths: Deaths,
    pub missing: Missing,
}

impl ReplayReport {
    fn record_hashes(&mut self, hashes: TickHashes, filter: &TickFilter) {
        self.ticks += 1;
        if !hashes.matches() && filter.contains_tick(hashes.tick) {
            self.mismatches.push(hashes);
        }
    }
}

#[derive(Debug, Clone)]
pub struct TickReplayDetail {
    pub hashes: TickHashes,
    pub intents: Vec<String>,
    pub global_intents: Vec<String>,
    pub logs: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ReplayOptions {
    pub terrain_dir: Option<PathBuf>,
    pub tick: TickFilter,
    pub capture_intents: bool,
    pub capture_logs: bool,
}

#[derive(Debug, Default, Clone)]
pub struct DiffOptions {
    pub terrain_dir: Option<PathBuf>,
    pub tick: TickFilter,
    pub only_intents: bool,
}

#[derive(Debug)]
pub struct DiffReport {
    pub ticks_replayed: usize,
    /// The first tick, if the recorded bot had a heap from ticks before it, which a replay has not.
    pub warm_start: Option<u32>,
    pub ticks_compared: usize,
    pub base_live_out_matches: usize,
    pub base_live_mem_matches: usize,
    pub head_live_out_matches: usize,
    pub head_live_mem_matches: usize,
    pub first_diff_tick: Option<u32>,
    pub diffs: Vec<TickDiff>,
    pub deaths: Deaths,
    pub missing: Missing,
}

#[derive(Debug, Clone)]
pub struct TickDiff {
    pub tick: u32,
    pub base_out: u64,
    pub head_out: u64,
    pub live_out: u64,
    pub base_mem: u64,
    pub head_mem: u64,
    pub live_mem: u64,
    pub base_panic: bool,
    pub head_panic: bool,
    pub live_panic: bool,
    pub base_only: Vec<String>,
    pub head_only: Vec<String>,
    pub base_global_only: Vec<String>,
    pub head_global_only: Vec<String>,
}

#[derive(Debug, Clone)]
struct TickRun {
    hashes: TickHashes,
    intents: Vec<(RoomName, Intent)>,
    global_intents: Vec<GlobalIntent>,
    logs: Vec<String>,
}

struct ReplayHost {
    channels: BTreeMap<ChannelId, Vec<u8>>,
    host_exts: BTreeMap<(i32, Vec<u8>), Vec<u8>>,
    terrains: BTreeMap<RoomName, Terrain>,
    terrain_dir: Option<PathBuf>,
    missing: Missing,
    keyframe_flags: KeyframeFlags,
    last_written_mem: Vec<u8>,
    /// What the guest holds of Memory and at which revision: it asks again only for a new one.
    read_mem: Option<(u64, Vec<u8>)>,
    out_hash: u64,
    written_mem: Option<Vec<u8>>,
    refusals: Vec<Vec<u8>>,
    flush_idx: usize,
    intents: Vec<(RoomName, Intent)>,
    global_intents: Vec<GlobalIntent>,
    logs: Vec<String>,
}

impl ReplayHost {
    fn new(terrain_dir: Option<PathBuf>) -> Self {
        Self {
            channels: BTreeMap::new(),
            host_exts: BTreeMap::new(),
            terrains: BTreeMap::new(),
            terrain_dir,
            missing: Missing::default(),
            keyframe_flags: KeyframeFlags::default(),
            last_written_mem: Vec::new(),
            read_mem: None,
            out_hash: 0,
            written_mem: None,
            refusals: Vec::new(),
            flush_idx: 0,
            intents: Vec::new(),
            global_intents: Vec::new(),
            logs: Vec::new(),
        }
    }

    fn reset_tick(&mut self, pkt: &RecordPacket) -> Result<(), BlackboxError> {
        self.channels.clear();
        for (ch, data) in &pkt.channels {
            self.channels.insert(*ch, data.clone());
        }
        if pkt.is_mem_elided() {
            self.channels.insert(ChannelId::RawMemory, self.last_written_mem.clone());
        }
        let header = decode_tick_header(&mut Reader::new(&pkt.tick_frame))?;
        let rev = header.channel_revs[ChannelId::RawMemory.index()];
        match self.channels.get(&ChannelId::RawMemory) {
            Some(mem) => self.read_mem = Some((rev, mem.clone())),
            None => self.read_mem = self.read_mem.take().filter(|(held, _)| *held == rev),
        }
        if pkt.is_keyframe() && !pkt.extra_segments.is_empty() {
            let mut merged = self
                .channels
                .get(&ChannelId::Segments)
                .and_then(|b| decode_segments(b).ok())
                .unwrap_or_default();
            for (id, data) in &pkt.extra_segments {
                if let Ok(text) = std::str::from_utf8(data) {
                    merged.insert(*id, text.to_owned());
                }
            }
            let mut seg_bytes = Vec::new();
            let mut w = Writer::new(&mut seg_bytes);
            w.u32(merged.len() as u32);
            for (id, text) in merged {
                w.u8(id);
                w.str(&text);
            }
            self.channels.insert(ChannelId::Segments, seg_bytes);
        }
        self.host_exts.clear();
        for (tag, inp, resp) in &pkt.host_exts {
            self.host_exts.insert((*tag, inp.clone()), resp.clone());
        }
        self.keyframe_flags =
            KeyframeFlags { keyframe: pkt.is_keyframe(), cold_start: pkt.is_cold_start() };
        self.out_hash = 0;
        self.written_mem = None;
        self.refusals = pkt.refusals.clone();
        self.flush_idx = 0;
        self.intents.clear();
        self.global_intents.clear();
        self.logs.clear();
        Ok(())
    }

    fn load_terrain(&mut self, room: RoomName) -> Option<&Terrain> {
        if self.terrains.contains_key(&room) {
            return self.terrains.get(&room);
        }
        let terrain = read_terrain(self.terrain_dir.as_ref()?, room)?;
        self.terrains.insert(room, terrain);
        self.terrains.get(&room)
    }
}

struct WasmRunner {
    pre: InstancePre<ReplayHost>,
    terrain_dir: Option<PathBuf>,
    missing: Missing,
    store: WasmStore<ReplayHost>,
    mem: Memory,
    alloc: TypedFunc<i32, i32>,
    tick_fn: TypedFunc<(i32, i32), i32>,
    panicked: bool,
}

impl WasmRunner {
    fn load(
        engine: &Engine,
        wasm_path: &Path,
        terrain_dir: Option<&Path>,
    ) -> Result<Self, BlackboxError> {
        let module = Module::from_file(engine, wasm_path)
            .map_err(|e| BlackboxError::Msg(format!("wasm load {}: {e}", wasm_path.display())))?;
        let pre = build_linker(engine)?
            .instantiate_pre(&module)
            .map_err(|e| BlackboxError::Msg(format!("wasm link: {e}")))?;
        Self::start(pre, terrain_dir.map(Path::to_path_buf))
    }

    fn start(
        pre: InstancePre<ReplayHost>,
        terrain_dir: Option<PathBuf>,
    ) -> Result<Self, BlackboxError> {
        let mut store = WasmStore::new(pre.module().engine(), ReplayHost::new(terrain_dir.clone()));
        let instance = pre
            .instantiate(&mut store)
            .map_err(|e| BlackboxError::Msg(format!("wasm instantiate: {e}")))?;
        let mem = instance
            .get_memory(&mut store, EXPORT_MEMORY)
            .ok_or_else(|| BlackboxError::Msg("missing wasm memory export".into()))?;
        let alloc = instance
            .get_typed_func(&mut store, EXPORT_ALLOC)
            .map_err(|e| BlackboxError::Msg(format!("missing {EXPORT_ALLOC}: {e}")))?;
        let tick_fn = instance
            .get_typed_func(&mut store, EXPORT_TICK)
            .map_err(|e| BlackboxError::Msg(format!("missing {EXPORT_TICK}: {e}")))?;
        Ok(Self {
            pre,
            terrain_dir,
            missing: Missing::default(),
            store,
            mem,
            alloc,
            tick_fn,
            panicked: false,
        })
    }

    fn step_tick(&mut self, pkt: &RecordPacket) -> Result<TickRun, BlackboxError> {
        if pkt.is_cold_start() || self.panicked {
            let missing = std::mem::take(&mut self.missing);
            *self = Self::start(self.pre.clone(), self.terrain_dir.clone())?;
            self.missing = missing;
        }
        self.store.data_mut().reset_tick(pkt)?;
        let ptr = self
            .alloc
            .call(&mut self.store, pkt.tick_frame.len() as i32)
            .map_err(|e| BlackboxError::Msg(format!("alloc: {e}")))?;
        self.mem
            .write(&mut self.store, ptr as usize, &pkt.tick_frame)
            .map_err(|e| BlackboxError::Msg(format!("mem write: {e}")))?;
        let rc = self.tick_fn.call(&mut self.store, (ptr, pkt.tick_frame.len() as i32));
        let host = self.store.data_mut();
        match rc {
            Ok(0) => {}
            Ok(rc) => {
                return Err(BlackboxError::Msg(format!("tick {} returned rc={rc}", pkt.tick)));
            }
            Err(e) => {
                self.panicked = true;
                host.logs.push(format!("the bot died: {}", e.root_cause()));
            }
        }
        let mem_bytes = host
            .written_mem
            .as_deref()
            .or_else(|| host.read_mem.as_ref().map(|(_, mem)| mem.as_slice()))
            .unwrap_or(&[]);
        let actual_mem = fnv1a64(mem_bytes);
        if let Some(m) = host.written_mem.take() {
            host.last_written_mem = m;
        } else if pkt.is_keyframe()
            && let Some(m) = host.channels.get(&ChannelId::RawMemory)
        {
            host.last_written_mem = m.clone();
        }
        self.missing.append(&mut host.missing);
        Ok(TickRun {
            hashes: TickHashes {
                tick: pkt.tick,
                expected_out: pkt.out_hash,
                actual_out: host.out_hash,
                expected_mem: pkt.mem_hash,
                actual_mem,
                expected_panic: pkt.is_panicked(),
                actual_panic: self.panicked,
            },
            intents: std::mem::take(&mut host.intents),
            global_intents: std::mem::take(&mut host.global_intents),
            logs: std::mem::take(&mut host.logs),
        })
    }
}

fn warm_start(rows: &[TickRow]) -> Option<u32> {
    rows.first().map(|r| &r.meta).filter(|m| !m.is_cold_start).map(|m| m.tick)
}

pub fn replay_parquet(
    wasm_path: &Path,
    input_path: &Path,
    opts: &ReplayOptions,
) -> Result<ReplayReport, BlackboxError> {
    let rows = load_tick_rows(input_path, opts.tick.from, opts.tick.to)?;
    let engine = Engine::default();
    let mut runner = WasmRunner::load(&engine, wasm_path, opts.terrain_dir.as_deref())?;
    let mut decoder = FrameDecoder::default();
    let mut report = ReplayReport { warm_start: warm_start(&rows), ..ReplayReport::default() };

    for row in &rows {
        let pkt = decode_record_packet(&row.packet)?;
        if report.deaths.skips(&pkt, &opts.tick) {
            continue;
        }
        let run = runner.step_tick(&pkt)?;
        let hashes = run.hashes;
        report.record_hashes(hashes, &opts.tick);
        if opts.capture_intents {
            let maybe_detail = decoder.decode_with_labels(&pkt, |_, labels| {
                opts.tick
                    .contains_tick(pkt.tick)
                    .then(|| build_replay_detail(run, Some(labels), opts))
            })?;
            if let Some(detail) = maybe_detail {
                report.details.push(detail);
            }
        } else if opts.capture_logs && opts.tick.contains_tick(pkt.tick) {
            report.details.push(build_replay_detail(run, None, opts));
        }
        if hashes.died_alone() {
            report.deaths.record(pkt.tick);
        }
    }
    report.missing = runner.missing;
    Ok(report)
}

fn build_replay_detail(
    run: TickRun,
    labels: Option<&EntityLabels>,
    opts: &ReplayOptions,
) -> TickReplayDetail {
    let (intents, global_intents) = match labels {
        Some(lbl) => {
            let intents = format_filtered_intents(&run.intents, lbl, &opts.tick);
            let globals = if opts.tick.is_narrowed() {
                Vec::new()
            } else {
                run.global_intents.iter().map(|g| format_global_intent(g, lbl)).collect()
            };
            (intents, globals)
        }
        None => (Vec::new(), Vec::new()),
    };
    TickReplayDetail {
        hashes: run.hashes,
        intents,
        global_intents,
        logs: if opts.capture_logs { run.logs } else { Vec::new() },
    }
}

pub fn diff_parquet(
    base_wasm: &Path,
    head_wasm: &Path,
    input_path: &Path,
    opts: &DiffOptions,
) -> Result<DiffReport, BlackboxError> {
    let rows = load_tick_rows(input_path, opts.tick.from, opts.tick.to)?;
    let engine = Engine::default();
    let mut base = WasmRunner::load(&engine, base_wasm, opts.terrain_dir.as_deref())?;
    let mut head = WasmRunner::load(&engine, head_wasm, opts.terrain_dir.as_deref())?;
    let mut decoder = FrameDecoder::default();

    let mut report = DiffReport {
        ticks_replayed: 0,
        warm_start: warm_start(&rows),
        ticks_compared: 0,
        base_live_out_matches: 0,
        base_live_mem_matches: 0,
        head_live_out_matches: 0,
        head_live_mem_matches: 0,
        first_diff_tick: None,
        diffs: Vec::new(),
        deaths: Deaths::default(),
        missing: Missing::default(),
    };

    for row in &rows {
        let pkt = decode_record_packet(&row.packet)?;
        if report.deaths.skips(&pkt, &opts.tick) {
            continue;
        }
        let base_run = base.step_tick(&pkt)?;
        let head_run = head.step_tick(&pkt)?;
        report.ticks_replayed += 1;

        let maybe_diff = decoder.decode_with_labels(&pkt, |_, labels| {
            if !opts.tick.contains_tick(pkt.tick) {
                return None;
            }
            report.ticks_compared += 1;
            report.base_live_out_matches += usize::from(base_run.hashes.actual_out == pkt.out_hash);
            report.base_live_mem_matches += usize::from(base_run.hashes.actual_mem == pkt.mem_hash);
            report.head_live_out_matches += usize::from(head_run.hashes.actual_out == pkt.out_hash);
            report.head_live_mem_matches += usize::from(head_run.hashes.actual_mem == pkt.mem_hash);
            compare_tick_runs(&pkt, &base_run, &head_run, labels, opts)
        })?;
        if let Some(diff) = maybe_diff {
            report.first_diff_tick.get_or_insert(pkt.tick);
            report.diffs.push(diff);
        }
        if base_run.hashes.died_alone() || head_run.hashes.died_alone() {
            report.deaths.record(pkt.tick);
        }
    }
    base.missing.append(&mut head.missing);
    report.missing = base.missing;
    Ok(report)
}

fn compare_tick_runs(
    pkt: &RecordPacket,
    base_run: &TickRun,
    head_run: &TickRun,
    labels: &EntityLabels,
    opts: &DiffOptions,
) -> Option<TickDiff> {
    let base_lines = format_filtered_intents(&base_run.intents, labels, &opts.tick);
    let head_lines = format_filtered_intents(&head_run.intents, labels, &opts.tick);
    let (base_only, head_only) = multiset_diff(&base_lines, &head_lines);
    let filtered = opts.tick.is_narrowed();
    let (base_global_only, head_global_only) = if filtered {
        (Vec::new(), Vec::new())
    } else {
        let base_g: Vec<_> =
            base_run.global_intents.iter().map(|g| format_global_intent(g, labels)).collect();
        let head_g: Vec<_> =
            head_run.global_intents.iter().map(|g| format_global_intent(g, labels)).collect();
        multiset_diff(&base_g, &head_g)
    };
    let intent_diff = !base_only.is_empty()
        || !head_only.is_empty()
        || !base_global_only.is_empty()
        || !head_global_only.is_empty();
    let hash_diff = !opts.only_intents
        && !filtered
        && (base_run.hashes.actual_out != head_run.hashes.actual_out
            || base_run.hashes.actual_mem != head_run.hashes.actual_mem);
    let panic_diff = base_run.hashes.actual_panic != head_run.hashes.actual_panic;
    (intent_diff || hash_diff || panic_diff).then_some(TickDiff {
        tick: pkt.tick,
        base_out: base_run.hashes.actual_out,
        head_out: head_run.hashes.actual_out,
        live_out: pkt.out_hash,
        base_mem: base_run.hashes.actual_mem,
        head_mem: head_run.hashes.actual_mem,
        live_mem: pkt.mem_hash,
        base_panic: base_run.hashes.actual_panic,
        head_panic: head_run.hashes.actual_panic,
        live_panic: pkt.is_panicked(),
        base_only,
        head_only,
        base_global_only,
        head_global_only,
    })
}

fn format_filtered_intents(
    intents: &[(RoomName, Intent)],
    labels: &EntityLabels,
    filter: &TickFilter,
) -> Vec<String> {
    let mut lines: Vec<String> = intents
        .iter()
        .filter(|(r, _)| filter.room.is_none_or(|want| want == *r))
        .filter(|(_, intent)| {
            filter.creep.as_deref().is_none_or(|sub| intent_mentions_creep(intent, labels, sub))
        })
        .map(|(r, intent)| format_intent(*r, intent, labels))
        .collect();
    lines.sort();
    lines
}

fn multiset_diff(base: &[String], head: &[String]) -> (Vec<String>, Vec<String>) {
    let mut counts: BTreeMap<&str, i32> = BTreeMap::new();
    for s in base {
        *counts.entry(s.as_str()).or_default() -= 1;
    }
    for s in head {
        *counts.entry(s.as_str()).or_default() += 1;
    }
    let (mut base_only, mut head_only) = (Vec::new(), Vec::new());
    for (s, delta) in counts {
        if delta < 0 {
            for _ in 0..(-delta) {
                base_only.push(s.to_owned());
            }
        } else if delta > 0 {
            for _ in 0..delta {
                head_only.push(s.to_owned());
            }
        }
    }
    (base_only, head_only)
}

fn build_linker(engine: &Engine) -> Result<Linker<ReplayHost>, BlackboxError> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap(ABI_MODULE, FN_GET_TERRAIN, host_get_terrain)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_FETCH_CHANNEL, host_fetch_channel)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_FLUSH_BATCH, host_flush_batch)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_CPU_USED, |_: Caller<'_, ReplayHost>| 0.0_f64)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_LOG, host_log)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_HAS_TERMINAL_CONN, host_has_terminal_conn)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    linker
        .func_wrap(ABI_MODULE, FN_HOST_EXT, host_ext_call)
        .map_err(|e| BlackboxError::Msg(e.to_string()))?;
    Ok(linker)
}

fn host_has_terminal_conn(
    caller: Caller<'_, ReplayHost>,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
) -> i32 {
    let mut inp = [0u8; 8];
    inp[0..2].copy_from_slice(&(fx as i16).to_le_bytes());
    inp[2..4].copy_from_slice(&(fy as i16).to_le_bytes());
    inp[4..6].copy_from_slice(&(tx as i16).to_le_bytes());
    inp[6..8].copy_from_slice(&(ty as i16).to_le_bytes());
    caller
        .data()
        .host_exts
        .get(&(HOST_EXT_TERMINAL_CONN, inp.to_vec()))
        .and_then(|b| b.first().copied())
        .map_or(1, i32::from)
}

fn host_get_terrain(mut caller: Caller<'_, ReplayHost>, wx: i32, wy: i32, out_ptr: i32) -> i32 {
    let room = RoomName { wx: wx as i16, wy: wy as i16 };
    let Some(bytes) = caller.data_mut().load_terrain(room).map(|t| *t.as_bytes()) else {
        caller.data_mut().missing.terrain.insert(room);
        return 0;
    };
    let Some(mem) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory) else {
        return 0;
    };
    i32::from(mem.write(&mut caller, out_ptr as usize, &bytes).is_ok())
}

fn host_fetch_channel(
    mut caller: Caller<'_, ReplayHost>,
    ch_id: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    let Some(ch) = ChannelId::from_i32(ch_id) else {
        return 0;
    };
    let bytes = caller.data().channels.get(&ch).cloned().unwrap_or_else(|| {
        caller.data_mut().missing.channels.insert(ch);
        Vec::new()
    });
    if bytes.len() > out_cap.max(0) as usize {
        return -(bytes.len() as i32);
    }
    let Some(mem) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory) else {
        return 0;
    };
    if mem.write(&mut caller, out_ptr as usize, &bytes).is_ok() { bytes.len() as i32 } else { 0 }
}

fn host_flush_batch(
    mut caller: Caller<'_, ReplayHost>,
    in_ptr: i32,
    in_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    let Some(mem) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory) else {
        return -1;
    };
    let mut batch_bytes = vec![0u8; in_len.max(0) as usize];
    if mem.read(&caller, in_ptr as usize, &mut batch_bytes).is_err() {
        return -1;
    }
    let data = caller.data_mut();
    if let Ok(batch) = overtick_wire::intent::decode_tick_batch(&batch_bytes) {
        data.out_hash = combine_hash(data.out_hash, hash_batch_decisions(&batch));
        if let Some(raw_mem) = batch.updated_raw_memory {
            data.written_mem = Some(raw_mem);
        }
        data.intents.extend(batch.intents);
        data.global_intents.extend(batch.global_intents);
    }
    let idx = data.flush_idx;
    data.flush_idx += 1;
    let refusals = data
        .refusals
        .get(idx)
        .filter(|r| !r.is_empty())
        .cloned()
        .unwrap_or_else(|| vec![0, 0, 0, 0]);
    if refusals.len() > out_cap.max(0) as usize {
        return -2;
    }
    if mem.write(&mut caller, out_ptr as usize, &refusals).is_ok() {
        refusals.len() as i32
    } else {
        -1
    }
}

fn host_log(mut caller: Caller<'_, ReplayHost>, ptr: i32, len: i32) {
    let Some(mem) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory) else {
        return;
    };
    let mut buf = vec![0u8; len.max(0) as usize];
    if mem.read(&caller, ptr as usize, &mut buf).is_ok()
        && let Ok(s) = String::from_utf8(buf)
    {
        caller.data_mut().logs.push(s);
    }
}

fn host_ext_call(
    mut caller: Caller<'_, ReplayHost>,
    tag: i32,
    ptr: i32,
    len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if tag == HOST_EXT_RECORD_EMIT {
        return 0;
    }
    let Some(mem) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory) else {
        return -1;
    };
    if tag == HOST_EXT_KEYFRAME_FLAG && out_cap >= 2 {
        let kf = caller.data().keyframe_flags;
        let _ = mem.write(
            &mut caller,
            out_ptr as usize,
            &[u8::from(kf.keyframe), u8::from(kf.cold_start)],
        );
        return 2;
    }
    let mut inp = vec![0u8; len.max(0) as usize];
    if len > 0 && mem.read(&caller, ptr as usize, &mut inp).is_err() {
        return -1;
    }
    let Some(bytes) = caller.data().host_exts.get(&(tag, inp)).cloned() else {
        return -1;
    };
    if bytes.len() > out_cap.max(0) as usize {
        return -(bytes.len() as i32);
    }
    if mem.write(&mut caller, out_ptr as usize, &bytes).is_ok() { bytes.len() as i32 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_counts_warmup_ticks_but_ignores_their_mismatches() {
        let filter = TickFilter { from: Some(103), to: Some(104), ..Default::default() };
        let mut report = ReplayReport::default();
        let warmup = TickHashes {
            tick: 102,
            expected_out: 0,
            actual_out: 1,
            expected_mem: 0,
            actual_mem: 0,
            expected_panic: false,
            actual_panic: false,
        };
        let selected = TickHashes { tick: 104, actual_out: 0, actual_mem: 1, ..warmup };

        report.record_hashes(warmup, &filter);
        report.record_hashes(TickHashes { tick: 103, actual_out: 0, ..warmup }, &filter);
        report.record_hashes(selected, &filter);

        assert_eq!(report.ticks, 3);
        assert_eq!(report.mismatches, [selected]);
    }

    #[test]
    fn multiset_diff_preserves_duplicate_intent_counts() {
        let base = vec![
            "E13N26 m2: Heal(m3)".to_owned(),
            "E13N26 m2: Heal(m3)".to_owned(),
            "E13N26 m0: Move(Top)".to_owned(),
        ];
        let head = vec![
            "E13N26 m2: Heal(m3)".to_owned(),
            "E13N26 m2: Heal(m0)".to_owned(),
            "E13N26 m0: Move(Top)".to_owned(),
        ];
        let (bo, ho) = multiset_diff(&base, &head);
        assert_eq!(bo, vec!["E13N26 m2: Heal(m3)"]);
        assert_eq!(ho, vec!["E13N26 m2: Heal(m0)"]);
    }
}
