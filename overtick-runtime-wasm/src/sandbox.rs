use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
    time::Duration,
};

use overtick_engine::{
    BOT_WALL_LIMIT_MS, Bot, CpuDeadline, GlobalValidationCtx, IntentSink, IntentValidationCtx,
    ThreadClock, World, WorldSnapshot, validate_global_intent_snapshot, validate_visible_intent,
};
use overtick_rules::{IntentCpu, ObjectRooms};
use overtick_types::{
    BotOutput, CpuInfo, ErrorCode, GlobalIntent, Intent, IntentRefusal, RoomName, RoomStatusInfo,
    RoomStatusKind, TERRAIN_BYTES, Terrain, TickSnapshot, UserId,
    constants::{
        CPU_BUCKET_SIZE, CPU_MAX_PER_TICK, MAP_VISUAL_MAX_LENGTH, ROOM_VISUAL_MAX_LENGTH,
        append_visual, cpu_bucket_after_run, cpu_bucket_after_skip, cpu_loop_timeout_ms,
        cpu_tick_limit, validate_active_segments, validate_foreign_segment, validate_raw_memory,
        validate_segment_id, validate_segment_ids, validate_segment_write,
    },
};
use overtick_wire::{
    ABI_MODULE, CHANNEL_COUNT, ChannelId, EXPORT_ALLOC, EXPORT_MEMORY, EXPORT_TICK,
    FLUSH_ERR_DECODE, FLUSH_ERR_REFUSAL_CAP, FN_CPU_USED, FN_FETCH_CHANNEL, FN_FLUSH_BATCH,
    FN_GET_TERRAIN, FN_HAS_TERMINAL_CONN, FN_HOST_EXT, FN_LOG, HOST_EXT_KEYFRAME_FLAG,
    HOST_EXT_RECORD_EMIT, HOST_EXT_ROOM_STATUS, MAX_FLUSH_BATCH_BYTES, TICK_OK, TickBatch,
    TickHeader, WireError,
    codec::{Reader, Writer},
    frame::{
        encode_custom_resources, encode_flags, encode_market_history, encode_market_orders,
        encode_my_sites, encode_own_order, encode_power_creeps, encode_room_status, encode_rules,
        encode_segments, encode_terminal_network, encode_tick_frame, encode_transactions,
        encode_usernames,
    },
    intent::{decode_tick_batch, encode_refusals},
    record::KeyframeFlags,
    refusals_capacity,
};
use wasmtime::{
    Caller, Config, Engine, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, Trap, TypedFunc, UpdateDeadline,
};

use crate::config::{SandboxConfig, TickOutcome, WasmError, WasmTickResult};

const EPOCH_MS: u64 = 5;

/// Rust bots have two of about a thousand elements each.
const MAX_TABLES: usize = 4;
const MAX_TABLE_ELEMENTS: usize = 1 << 18;

/// Shared Wasmtime engine with canonical NaNs, whose epoch advances every `EPOCH_MS`.
#[derive(Clone)]
pub struct WasmEngine {
    engine: Engine,
}

impl std::fmt::Debug for WasmEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmEngine").finish_non_exhaustive()
    }
}

impl WasmEngine {
    pub fn new() -> Result<Self, WasmError> {
        let mut cfg = Config::new();
        cfg.epoch_interruption(true);
        cfg.cranelift_nan_canonicalization(true);
        let engine = Engine::new(&cfg).map_err(|e| WasmError::EngineInit(e.to_string()))?;
        let weak = engine.weak();
        thread::Builder::new()
            .name("wasm-epoch".to_owned())
            .spawn(move || {
                while weak.upgrade().map(|e| e.increment_epoch()).is_some() {
                    thread::sleep(Duration::from_millis(EPOCH_MS));
                }
            })
            .map_err(|e| WasmError::EngineInit(e.to_string()))?;
        Ok(Self { engine })
    }

    pub fn compile(&self, wasm_bytes: &[u8]) -> Result<WasmModule, WasmError> {
        let module =
            Module::new(&self.engine, wasm_bytes).map_err(|e| WasmError::Compile(e.to_string()))?;
        Ok(WasmModule { engine: self.engine.clone(), module })
    }
}

/// Compiled Wasmtime bot module ready to instantiate per player.
#[derive(Clone)]
pub struct WasmModule {
    engine: Engine,
    module: Module,
}

impl std::fmt::Debug for WasmModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmModule").finish_non_exhaustive()
    }
}

impl WasmModule {
    pub fn instantiate(&self, config: SandboxConfig) -> Result<WasmBotInstance, WasmError> {
        WasmBotInstance::new(&self.engine, &self.module, config)
    }
}

struct ActiveTick {
    snapshot: TickSnapshot,
    raw_memory: Vec<u8>,
    out: BotOutput,
    validation_ctx: IntentValidationCtx,
    object_rooms: ObjectRooms,
    global_ctx: GlobalValidationCtx,
    accepted: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    global_accepted: Vec<(UserId, GlobalIntent)>,
    accepted_count: u32,
    intent_cpu: IntentCpu,
    clock: ThreadClock,
    channel_scratch: Vec<u8>,
}

impl ActiveTick {
    fn cpu_used(&self) -> f64 {
        self.clock.elapsed_ms() + self.intent_cpu.running()
    }
}

/// When a recorded bot's tick must stand on its own, as in `bridge.js`.
#[derive(Default)]
struct Keyframes {
    every: u32,
    requested: bool,
    ran: bool,
    now: KeyframeFlags,
}

impl Keyframes {
    fn begin_tick(&mut self, time: u32) {
        let cold_start = !std::mem::replace(&mut self.ran, true);
        let requested = std::mem::take(&mut self.requested);
        let due = self.every > 0 && time.is_multiple_of(self.every);
        self.now = KeyframeFlags { keyframe: cold_start || requested || due, cold_start };
    }
}

struct HostState {
    config: SandboxConfig,
    limits: StoreLimits,
    terrains: BTreeMap<RoomName, Terrain>,
    sent_terrains: BTreeSet<RoomName>,
    active: Option<ActiveTick>,
    keyframes: Keyframes,
    deadline: CpuDeadline,
}

/// Persistent sandboxed Wasmtime instance for a single player bot.
pub struct WasmBotInstance {
    engine: Engine,
    module: Module,
    store: Store<HostState>,
    memory: Memory,
    alloc_fn: TypedFunc<i32, i32>,
    tick_fn: TypedFunc<(i32, i32), i32>,
    encode_buf: Vec<u8>,
    tick_seq: u64,
    last_revs: [u64; CHANNEL_COUNT],
    last_channel_hashes: [u64; CHANNEL_COUNT],
    /// What the last tick was sent, to tell the guest whether its copy still holds.
    last_memory: Vec<u8>,
    last_segments: BTreeMap<u8, String>,
    last_outcome: Option<TickOutcome>,
    cpu_bucket: f64,
}

type InstantiatedGuest =
    (Store<HostState>, Memory, TypedFunc<i32, i32>, TypedFunc<(i32, i32), i32>);

impl std::fmt::Debug for WasmBotInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmBotInstance")
            .field("config", &self.store.data().config)
            .field("last_outcome", &self.last_outcome)
            .finish()
    }
}

impl WasmBotInstance {
    fn instantiate_guest(
        engine: &Engine,
        module: &Module,
        config: SandboxConfig,
    ) -> Result<InstantiatedGuest, WasmError> {
        // `memory_size` holds for each memory and counts no table.
        let limits = StoreLimitsBuilder::new()
            .memory_size(config.max_memory_bytes)
            .memories(1)
            .tables(MAX_TABLES)
            .table_elements(MAX_TABLE_ELEMENTS)
            .build();
        let state = HostState {
            config,
            limits,
            terrains: BTreeMap::new(),
            sent_terrains: BTreeSet::new(),
            active: None,
            keyframes: Keyframes::default(),
            deadline: CpuDeadline::start(cpu_loop_timeout_ms(CPU_MAX_PER_TICK), BOT_WALL_LIMIT_MS),
        };
        let mut store = Store::new(engine, state);
        store.limiter(|s| &mut s.limits);
        store.epoch_deadline_callback(|ctx| {
            if ctx.data().deadline.passed() {
                Err(Trap::Interrupt.into())
            } else {
                Ok(UpdateDeadline::Continue(1))
            }
        });
        store.set_epoch_deadline(1);

        let mut linker = Linker::<HostState>::new(engine);
        register_host_imports(&mut linker)?;

        let instance: Instance = linker
            .instantiate(&mut store, module)
            .map_err(|e| WasmError::Instantiate(e.to_string()))?;

        let memory = instance
            .get_memory(&mut store, EXPORT_MEMORY)
            .ok_or(WasmError::MissingExport(EXPORT_MEMORY))?;
        let alloc_fn = instance
            .get_typed_func::<i32, i32>(&mut store, EXPORT_ALLOC)
            .map_err(|_| WasmError::MissingExport(EXPORT_ALLOC))?;
        let tick_fn = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, EXPORT_TICK)
            .map_err(|_| WasmError::MissingExport(EXPORT_TICK))?;

        Ok((store, memory, alloc_fn, tick_fn))
    }

    fn new(engine: &Engine, module: &Module, config: SandboxConfig) -> Result<Self, WasmError> {
        let (store, memory, alloc_fn, tick_fn) = Self::instantiate_guest(engine, module, config)?;
        Ok(Self {
            engine: engine.clone(),
            module: module.clone(),
            store,
            memory,
            alloc_fn,
            tick_fn,
            encode_buf: Vec::with_capacity(8192),
            tick_seq: 0,
            last_revs: [0; CHANNEL_COUNT],
            last_channel_hashes: [0; CHANNEL_COUNT],
            last_memory: Vec::new(),
            last_segments: BTreeMap::new(),
            last_outcome: None,
            cpu_bucket: CPU_BUCKET_SIZE,
        })
    }

    fn reset_after_trap(&mut self, config: SandboxConfig) -> Result<(), WasmError> {
        let (store, memory, alloc_fn, tick_fn) =
            Self::instantiate_guest(&self.engine, &self.module, config)?;
        self.store = store;
        self.memory = memory;
        self.alloc_fn = alloc_fn;
        self.tick_fn = tick_fn;
        Ok(())
    }

    pub fn set_cpu_bucket(&mut self, bucket: f64) {
        self.cpu_bucket = bucket.min(CPU_BUCKET_SIZE);
    }

    /// Makes the next tick a keyframe, from which a blackbox recording can be replayed.
    pub fn request_keyframe(&mut self) {
        self.store.data_mut().keyframes.requested = true;
    }

    pub fn run_tick(&mut self, world: &World, user: UserId) -> Result<WasmTickResult, WasmError> {
        let snapshot = WorldSnapshot::for_user(world, user);
        self.run_snapshot(&snapshot)
    }

    fn sync_missing_terrains(&mut self, snapshot: &WorldSnapshot<'_>) {
        let terrains = &mut self.store.data_mut().terrains;
        let world_rooms = &snapshot.world().rooms;
        if terrains.len() != world_rooms.len() {
            for (&rn, room) in world_rooms {
                terrains.entry(rn).or_insert_with(|| room.terrain.clone());
            }
        }
    }

    fn update_channel_revs(
        &mut self,
        snapshot: &WorldSnapshot<'_>,
        tick_snapshot: &TickSnapshot,
    ) -> [u64; CHANNEL_COUNT] {
        let mut net_buf = Vec::new();
        encode_terminal_network(
            &mut Writer::new(&mut net_buf),
            tick_snapshot.terminal_network.as_ref(),
        );
        let mut rules_buf = Vec::new();
        encode_rules(&mut Writer::new(&mut rules_buf), &tick_snapshot.rules);
        let memory_changed = self.last_memory != snapshot.raw_memory();
        if memory_changed {
            self.last_memory.clear();
            self.last_memory.extend_from_slice(snapshot.raw_memory());
        }
        let segments_changed = self.last_segments != tick_snapshot.segments;
        let bump = |ch: ChannelId, changed: bool| {
            self.last_channel_hashes[ch.index()].wrapping_add(u64::from(changed))
        };
        let own_hash = tick_snapshot.own_order.iter().fold(FNV_OFFSET, |h, id| {
            fnv_mix(fnv_mix(h, id.raw() as u64), (id.raw() >> 64) as u64)
        });
        let hashes = [
            bump(ChannelId::RawMemory, memory_changed),
            tick_snapshot.orders.len() as u64,
            tick_snapshot.market_history.len() as u64,
            tick_snapshot.transactions.len() as u64,
            tick_snapshot.flags.len() as u64,
            tick_snapshot.power_creeps.len() as u64,
            tick_snapshot.room_status.len() as u64,
            tick_snapshot.usernames.len() as u64,
            tick_snapshot.my_construction_sites.len() as u64,
            hash_bytes(&net_buf),
            hash_bytes(&rules_buf),
            bump(ChannelId::Segments, segments_changed),
            own_hash,
            0,
        ];
        // These channels are fingerprinted by length only, so a non-empty one is always resent.
        let length_only = ChannelId::MarketOrders.index()..=ChannelId::MySites.index();
        for i in 0..CHANNEL_COUNT {
            let always_fresh = length_only.contains(&i) && hashes[i] != 0;
            if self.last_revs[i] == 0 || always_fresh || hashes[i] != self.last_channel_hashes[i] {
                self.last_revs[i] = self.tick_seq;
                self.last_channel_hashes[i] = hashes[i];
            }
        }
        self.last_revs
    }

    pub fn run_snapshot(
        &mut self,
        snapshot: &WorldSnapshot<'_>,
    ) -> Result<WasmTickResult, WasmError> {
        let config = self.store.data().config;
        if let Some(next) = cpu_bucket_after_skip(self.cpu_bucket, config.cpu_limit) {
            self.cpu_bucket = next;
            self.last_outcome = Some(TickOutcome::BucketEmpty);
            return Ok(WasmTickResult::empty(TickOutcome::BucketEmpty, self.cpu_bucket));
        }
        self.tick_seq += 1;
        let tick_snapshot = snapshot.to_tick_snapshot();
        self.sync_missing_terrains(snapshot);
        let tick_limit = cpu_tick_limit(self.cpu_bucket, config.cpu_limit);
        let keyframes = &mut self.store.data_mut().keyframes;
        keyframes.begin_tick(tick_snapshot.time);
        if keyframes.now.keyframe {
            self.last_revs = [0; CHANNEL_COUNT];
        }
        let channel_revs = self.update_channel_revs(snapshot, &tick_snapshot);

        let header = TickHeader {
            time: tick_snapshot.time,
            user: tick_snapshot.user,
            user_state: tick_snapshot.user_state.clone(),
            cpu: CpuInfo { limit: config.cpu_limit, tick_limit, bucket: self.cpu_bucket.max(0.0) },
            season12_score: tick_snapshot.season12_score,
            user_site_count: tick_snapshot.user_site_count as u32,
            channel_revs,
        };

        self.encode_buf.clear();
        {
            let loaded_ids: Vec<u8> = tick_snapshot.segments.keys().copied().collect();
            let sent = &mut self.store.data_mut().sent_terrains;
            let room_iter = tick_snapshot.rooms.values().map(|r| {
                let first_time = sent.insert(r.name);
                (r, first_time)
            });
            encode_tick_frame(
                &mut Writer::new(&mut self.encode_buf),
                &header,
                &loaded_ids,
                tick_snapshot.foreign_segment.as_ref(),
                room_iter,
                tick_snapshot.rooms.len(),
            );
        }

        let validation_ctx = IntentValidationCtx::from_snapshot(&tick_snapshot);
        self.store.data_mut().active = Some(ActiveTick {
            snapshot: tick_snapshot,
            raw_memory: std::mem::take(&mut self.last_memory),
            out: BotOutput::default(),
            validation_ctx,
            object_rooms: ObjectRooms::default(),
            global_ctx: GlobalValidationCtx::default(),
            accepted: BTreeMap::new(),
            global_accepted: Vec::new(),
            accepted_count: 0,
            intent_cpu: IntentCpu::default(),
            clock: ThreadClock::start(),
            channel_scratch: Vec::new(),
        });

        self.store.data_mut().deadline =
            CpuDeadline::start(cpu_loop_timeout_ms(tick_limit), BOT_WALL_LIMIT_MS);
        self.store.set_epoch_deadline(1);
        let outcome = self.invoke_guest();
        let result = self.finish_tick(outcome, config)?;
        self.last_outcome = Some(result.outcome.clone());
        Ok(result)
    }

    fn finish_tick(
        &mut self,
        outcome: TickOutcome,
        config: SandboxConfig,
    ) -> Result<WasmTickResult, WasmError> {
        // Officially an exception out of `loop()` still commits the tick; only a CPU timeout loses it.
        let timed_out = outcome == TickOutcome::TimedOut;
        let active = self.store.data_mut().active.take();
        let (compute_ms, cpu_used) =
            active.as_ref().map_or((0.0, 0.0), |a| (a.clock.elapsed_ms(), a.cpu_used()));
        if !matches!(outcome, TickOutcome::Ok | TickOutcome::GuestError(_)) {
            self.reset_after_trap(config)?;
        }
        if !timed_out {
            self.cpu_bucket = cpu_bucket_after_run(self.cpu_bucket, config.cpu_limit, cpu_used);
        }
        let mut result = WasmTickResult::empty(outcome, self.cpu_bucket);
        (result.compute_ms, result.cpu_used) = (compute_ms, cpu_used);
        if let Some(a) = active {
            self.last_memory = a.raw_memory;
            self.last_segments = a.snapshot.segments;
            if timed_out {
                result.output.logs = a.out.logs;
            } else {
                result.accepted_intents = a.accepted_count;
                result.intents = a.accepted;
                result.global_intents = a.global_accepted;
                result.output = a.out;
            }
        }
        Ok(result)
    }

    fn invoke_guest(&mut self) -> TickOutcome {
        let Ok(byte_len) = i32::try_from(self.encode_buf.len()) else {
            return TickOutcome::AllocFailed;
        };
        let ptr = match self.alloc_fn.call(&mut self.store, byte_len) {
            Ok(p) if p > 0 || self.encode_buf.is_empty() => p,
            Ok(_) => return TickOutcome::AllocFailed,
            Err(err) => return classify_wasm_error(&err),
        };
        let Ok(offset) = usize::try_from(ptr) else {
            return TickOutcome::AllocFailed;
        };
        if self.memory.write(&mut self.store, offset, &self.encode_buf).is_err() {
            return TickOutcome::AllocFailed;
        }
        match self.tick_fn.call(&mut self.store, (ptr, byte_len)) {
            Ok(TICK_OK) => TickOutcome::Ok,
            Ok(code) => TickOutcome::GuestError(code),
            Err(err) => classify_wasm_error(&err),
        }
    }
}

impl Bot for WasmBotInstance {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
        let Ok(res) = self.run_snapshot(snapshot) else {
            return;
        };
        sink.accept_bot_output(res.output);
        sink.accept_prevalidated(res.intents, res.global_intents);
    }
}

fn classify_wasm_error(err: &wasmtime::Error) -> TickOutcome {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::Interrupt => TickOutcome::TimedOut,
            other => TickOutcome::Trapped(other.to_string()),
        };
    }
    TickOutcome::Trapped(err.to_string())
}

fn register_host_imports(linker: &mut Linker<HostState>) -> Result<(), WasmError> {
    let map_err = |e: wasmtime::Error| WasmError::Instantiate(e.to_string());
    linker.func_wrap(ABI_MODULE, FN_GET_TERRAIN, host_get_terrain).map_err(map_err)?;
    linker.func_wrap(ABI_MODULE, FN_FETCH_CHANNEL, host_fetch_channel).map_err(map_err)?;
    linker.func_wrap(ABI_MODULE, FN_FLUSH_BATCH, host_flush_batch).map_err(map_err)?;
    linker.func_wrap(ABI_MODULE, FN_CPU_USED, host_cpu_used).map_err(map_err)?;
    linker.func_wrap(ABI_MODULE, FN_LOG, host_log).map_err(map_err)?;
    linker
        .func_wrap(ABI_MODULE, FN_HAS_TERMINAL_CONN, host_has_terminal_connection)
        .map_err(map_err)?;
    linker.func_wrap(ABI_MODULE, FN_HOST_EXT, host_ext_dispatch).map_err(map_err)?;
    Ok(())
}

fn read_guest_bytes(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
    cap: usize,
) -> Option<Vec<u8>> {
    let offset = usize::try_from(ptr).ok()?;
    let byte_len = usize::try_from(len).ok()?;
    if byte_len > cap {
        return None;
    }
    let memory = caller.get_export(EXPORT_MEMORY)?.into_memory()?;
    let mut buf = vec![0u8; byte_len];
    memory.read(caller, offset, &mut buf).ok()?;
    Some(buf)
}

fn write_guest_bytes(caller: &mut Caller<'_, HostState>, out_ptr: i32, bytes: &[u8]) -> i32 {
    let Ok(offset) = usize::try_from(out_ptr) else {
        return 0;
    };
    let Some(memory) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory)
    else {
        return 0;
    };
    if memory.write(caller, offset, bytes).is_err() {
        return 0;
    }
    i32::try_from(bytes.len()).unwrap_or(0)
}

fn host_get_terrain(mut caller: Caller<'_, HostState>, wx: i32, wy: i32, out_ptr: i32) -> i32 {
    let (Ok(rx), Ok(ry), Ok(offset)) =
        (i16::try_from(wx), i16::try_from(wy), usize::try_from(out_ptr))
    else {
        return 0;
    };
    let room = RoomName { wx: rx, wy: ry };
    let Some(bytes) = caller.data().terrains.get(&room).map(|t| *t.as_bytes()) else {
        return 0;
    };
    let Some(memory) = caller.get_export(EXPORT_MEMORY).and_then(wasmtime::Extern::into_memory)
    else {
        return 0;
    };
    debug_assert_eq!(bytes.len(), TERRAIN_BYTES);
    i32::from(memory.write(&mut caller, offset, &bytes).is_ok())
}

fn encode_channel_into(active: &mut ActiveTick, ch: ChannelId) {
    active.channel_scratch.clear();
    if ch == ChannelId::RawMemory {
        let src = active.out.raw_memory.as_deref().unwrap_or(&active.raw_memory);
        active.channel_scratch.extend_from_slice(src);
        return;
    }
    let mut w = Writer::new(&mut active.channel_scratch);
    let s = &active.snapshot;
    match ch {
        ChannelId::MarketOrders => encode_market_orders(&mut w, &s.orders),
        ChannelId::MarketHistory => encode_market_history(&mut w, &s.market_history),
        ChannelId::Transactions => encode_transactions(&mut w, &s.transactions),
        ChannelId::Flags => encode_flags(&mut w, &s.flags),
        ChannelId::PowerCreeps => encode_power_creeps(&mut w, &s.power_creeps),
        ChannelId::RoomStatus => encode_room_status(&mut w, &s.room_status),
        ChannelId::Usernames => encode_usernames(&mut w, &s.usernames),
        ChannelId::MySites => encode_my_sites(&mut w, &s.my_construction_sites),
        ChannelId::TerminalNetwork => encode_terminal_network(&mut w, s.terminal_network.as_ref()),
        ChannelId::Rules => encode_rules(&mut w, &s.rules),
        ChannelId::Segments => encode_segments(&mut w, &s.segments),
        ChannelId::OwnOrder => encode_own_order(&mut w, &s.own_order),
        // The engine knows only official resources, so it never assigns a custom id.
        ChannelId::CustomResources => encode_custom_resources(&mut w, &[]),
        ChannelId::RawMemory => {}
    }
}

fn host_fetch_channel(
    mut caller: Caller<'_, HostState>,
    channel_id: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    let (Some(ch), Ok(cap)) = (ChannelId::from_i32(channel_id), usize::try_from(out_cap)) else {
        return 0;
    };
    let Some(active) = caller.data_mut().active.as_mut() else {
        return 0;
    };
    encode_channel_into(active, ch);
    let bytes = std::mem::take(&mut active.channel_scratch);
    let written = if bytes.len() > cap {
        -i32::try_from(bytes.len()).unwrap_or(i32::MAX)
    } else {
        write_guest_bytes(&mut caller, out_ptr, &bytes)
    };
    if let Some(active) = caller.data_mut().active.as_mut() {
        active.channel_scratch = bytes;
    }
    written
}

fn host_flush_batch(
    mut caller: Caller<'_, HostState>,
    in_ptr: i32,
    in_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    let max_batch = caller.data().config.max_memory_bytes.min(MAX_FLUSH_BATCH_BYTES);
    let bytes = read_guest_bytes(&mut caller, in_ptr, in_len, max_batch);
    let Some(batch) = bytes.and_then(|bytes| decode_tick_batch(&bytes).ok()) else {
        let host = caller.data_mut();
        if let Some(active) = host.active.as_mut() {
            let msg = format!("lost a flush of {in_len} bytes: malformed, or over {max_batch}");
            push_log(active, host.config, msg);
        }
        return FLUSH_ERR_DECODE;
    };
    let cap = usize::try_from(out_cap).unwrap_or(0);
    if refusals_capacity(batch.intents.len() + batch.global_intents.len()) > cap {
        return FLUSH_ERR_REFUSAL_CAP;
    }
    let refusals = apply_batch(&mut caller, batch);
    let mut encoded = Vec::new();
    encode_refusals(&mut Writer::new(&mut encoded), &refusals);
    write_guest_bytes(&mut caller, out_ptr, &encoded)
}

fn apply_batch(caller: &mut Caller<'_, HostState>, mut batch: TickBatch) -> Vec<IntentRefusal> {
    let config = caller.data().config;
    let mut refusals = Vec::new();
    let mut idx = 0u32;

    for (room, intent) in std::mem::take(&mut batch.intents) {
        let res = validate_and_record_intent(caller.data_mut(), room, intent);
        if let Err(code) = res {
            refusals.push(IntentRefusal { index: idx, code });
        }
        idx += 1;
    }
    for intent in std::mem::take(&mut batch.global_intents) {
        let res = validate_and_record_global_intent(caller.data_mut(), intent);
        if let Err(code) = res {
            refusals.push(IntentRefusal { index: idx, code });
        }
        idx += 1;
    }
    if let Some(active) = caller.data_mut().active.as_mut() {
        apply_batch_storage(active, config, batch);
    }
    refusals
}

fn apply_batch_storage(active: &mut ActiveTick, config: SandboxConfig, batch: TickBatch) {
    apply_batch_segments(active, batch.updated_raw_memory, batch.updated_segments);
    apply_batch_segment_config(
        active,
        batch.active_segments,
        batch.public_segments,
        batch.default_public_segment,
        batch.active_foreign_segment,
    );
    apply_batch_visuals_and_logs(active, config, batch.visuals, batch.map_visual, batch.logs);
}

fn apply_batch_segments(
    active: &mut ActiveTick,
    updated_raw_memory: Option<Vec<u8>>,
    updated_segments: Vec<(u8, String)>,
) {
    if let Some(mem) = updated_raw_memory
        && validate_raw_memory(&mem).is_ok()
    {
        active.out.raw_memory = Some(mem);
    }
    for (id, data) in updated_segments {
        let occupied = active.snapshot.segments.keys().chain(active.out.segments.keys());
        if validate_segment_write(id, &data, occupied.copied()).is_ok() {
            active.out.segments.insert(id, data);
        }
    }
}

fn apply_batch_segment_config(
    active: &mut ActiveTick,
    active_segments: Option<Vec<u8>>,
    public_segments: Option<Vec<u8>>,
    default_public_segment: Option<Option<u8>>,
    active_foreign_segment: Option<(String, Option<u8>)>,
) {
    if let Some(ids) = active_segments
        && validate_active_segments(&ids).is_ok()
    {
        active.out.active_segments = Some(ids);
    }
    if let Some(ids) = public_segments
        && validate_segment_ids(&ids).is_ok()
    {
        active.out.public_segments = Some(ids);
    }
    if let Some(id) = default_public_segment
        && validate_segment_id(id).is_ok()
    {
        active.out.default_public_segment = Some(id);
    }
    if let Some(req) = active_foreign_segment
        && validate_foreign_segment(&req.0, req.1).is_ok()
    {
        active.out.foreign_request = Some(req);
    }
}

fn apply_batch_visuals_and_logs(
    active: &mut ActiveTick,
    config: SandboxConfig,
    visuals: Vec<(String, String)>,
    map_visual: Option<String>,
    logs: Vec<String>,
) {
    for (room, data) in visuals {
        if room.parse::<RoomName>().is_ok() {
            let entry = active.out.visuals.entry(room).or_default();
            let _ = append_visual(entry, &data, ROOM_VISUAL_MAX_LENGTH);
        }
    }
    if let Some(mv) = map_visual {
        let entry = active.out.map_visual.get_or_insert_with(String::new);
        let _ = append_visual(entry, &mv, MAP_VISUAL_MAX_LENGTH);
    }
    for msg in logs {
        push_log(active, config, msg);
    }
}

fn push_log(active: &mut ActiveTick, config: SandboxConfig, mut msg: String) {
    if active.out.logs.len() < config.max_logs_per_tick {
        msg.truncate(msg.floor_char_boundary(config.max_log_bytes));
        active.out.logs.push(msg);
    }
}

fn validate_and_record_global_intent(
    state: &mut HostState,
    intent: GlobalIntent,
) -> Result<(), ErrorCode> {
    let active = state.active.as_mut().ok_or(ErrorCode::Busy)?;
    validate_global_intent_snapshot(&active.snapshot, &intent, &active.global_ctx)?;
    let user = active.snapshot.user;
    active.global_ctx.record(user, &intent);
    active.accepted_count += 1;
    if active.intent_cpu.charge_global(&intent) {
        active.global_accepted.push((user, intent));
    }
    Ok(())
}

fn validate_and_record_intent(
    state: &mut HostState,
    room_name: RoomName,
    mut intent: Intent,
) -> Result<(), ErrorCode> {
    let active = state.active.as_mut().ok_or(ErrorCode::Busy)?;
    let user = active.snapshot.user;
    if let Some(room) = active.snapshot.rooms.get(&room_name) {
        intent = active.validation_ctx.named_spawn_site(room, user, &intent).unwrap_or(intent);
        validate_visible_intent(
            room,
            &active.object_rooms.of(&active.snapshot.rooms),
            active.snapshot.time,
            user,
            &intent,
            &active.validation_ctx,
            active.snapshot.terminal_network.as_ref(),
        )?;
        active.validation_ctx.record_accepted_intent(room, user, &intent);
    } else {
        let sites = active.snapshot.my_construction_sites.iter();
        let sites = sites.filter(|(r, _)| *r == room_name).map(|(_, s)| s);
        overtick_rules::validate_blind_intent(user, &intent, sites)?;
    }
    active.accepted_count += 1;
    active.intent_cpu.charge(&intent);
    overtick_rules::push_accepted(&mut active.accepted, room_name, user, intent);
    Ok(())
}

fn host_cpu_used(caller: Caller<'_, HostState>) -> f64 {
    caller.data().active.as_ref().map_or(0.0, ActiveTick::cpu_used)
}

fn host_has_terminal_connection(
    caller: Caller<'_, HostState>,
    fx: i32,
    fy: i32,
    tx: i32,
    ty: i32,
) -> i32 {
    let (Ok(fx), Ok(fy), Ok(tx), Ok(ty)) =
        (i16::try_from(fx), i16::try_from(fy), i16::try_from(tx), i16::try_from(ty))
    else {
        return 0;
    };
    let from = RoomName::from_coords(fx, fy);
    let to = RoomName::from_coords(tx, ty);
    let ok = caller.data().active.as_ref().is_none_or(|a| {
        a.snapshot.terminal_network.as_ref().is_none_or(|n| n.is_connected(from, to))
    });
    i32::from(ok)
}

fn host_log(mut caller: Caller<'_, HostState>, ptr: i32, len: i32) {
    let config = caller.data().config;
    let under_cap =
        caller.data().active.as_ref().is_some_and(|a| a.out.logs.len() < config.max_logs_per_tick);
    if !under_cap {
        return;
    }
    // Three more bytes complete a character cut at the limit, for `push_log` to drop whole.
    let cap = config.max_log_bytes + 3;
    let len = len.min(i32::try_from(cap).unwrap_or(i32::MAX));
    let Some(bytes) = read_guest_bytes(&mut caller, ptr, len, cap) else {
        return;
    };
    let msg = String::from_utf8_lossy(&bytes).into_owned();
    if let Some(active) = caller.data_mut().active.as_mut() {
        push_log(active, config, msg);
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

const fn fnv_mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(FNV_PRIME)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, &b| fnv_mix(h, u64::from(b)))
}

fn host_ext_dispatch(
    mut caller: Caller<'_, HostState>,
    tag: i32,
    ptr: i32,
    len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    match tag {
        HOST_EXT_ROOM_STATUS if len >= 4 && out_cap >= 6 => ext_room_status(caller, ptr, out_ptr),
        HOST_EXT_KEYFRAME_FLAG if out_cap >= 2 => {
            let now = caller.data().keyframes.now;
            let flags = [u8::from(now.keyframe), u8::from(now.cold_start)];
            write_guest_bytes(&mut caller, out_ptr, &flags)
        }
        HOST_EXT_RECORD_EMIT => read_guest_bytes(&mut caller, ptr, len, MAX_FLUSH_BATCH_BYTES)
            .and_then(|bytes| emit_record(caller.data_mut(), &bytes).ok())
            .map_or(-1, |()| 0),
        _ => -1,
    }
}

fn emit_record(state: &mut HostState, bytes: &[u8]) -> Result<(), WireError> {
    let mut r = Reader::new(bytes);
    state.keyframes.every = r.u32()?;
    state.keyframes.requested |= r.u8()? != 0;
    let (sink, record) = (r.string()?, r.string()?);
    let config = state.config;
    if let Some(active) = state.active.as_mut()
        && sink.parse::<RoomName>().is_ok()
    {
        let entry = active.out.visuals.entry(sink).or_default();
        if append_visual(entry, &record, ROOM_VISUAL_MAX_LENGTH).is_err() {
            let msg = "blackbox: this tick is not recorded, as the sink room is out of visuals";
            push_log(active, config, msg.to_owned());
        }
    }
    Ok(())
}

fn ext_room_status(mut caller: Caller<'_, HostState>, ptr: i32, out_ptr: i32) -> i32 {
    let Some(inp) = read_guest_bytes(&mut caller, ptr, 4, 4) else {
        return -1;
    };
    let wx = i16::from_le_bytes([inp[0], inp[1]]);
    let wy = i16::from_le_bytes([inp[2], inp[3]]);
    let room = RoomName::from_coords(wx, wy);
    let state = caller.data();
    let Some(snapshot) = state.active.as_ref().map(|a| &a.snapshot) else {
        return -1;
    };
    let listed = snapshot.room_status.get(&room).copied();
    let info = RoomStatusInfo::shown(listed, state.terrains.contains_key(&room), snapshot.time);
    let status_byte = match info.status {
        RoomStatusKind::Normal => 0u8,
        RoomStatusKind::Closed => 1u8,
        RoomStatusKind::Novice => 2u8,
        RoomStatusKind::Respawn => 3u8,
    };
    let mut out = [status_byte, 0, 0, 0, 0, 0];
    let n = if let Some(end) = info.end_time {
        out[1] = 1;
        out[2..6].copy_from_slice(&end.to_le_bytes());
        6
    } else {
        2
    };
    write_guest_bytes(&mut caller, out_ptr, &out[..n])
}
