use std::{collections::BTreeMap, sync::Arc};

use overtick_engine::ThreadClock;
use overtick_pathfinder::{
    CostMatrix, DriverOpts, Goal, PathFinder, RoomDecision, SearchAbort, SearchOpts, WorldPos,
    goal_range,
};
use overtick_types::{
    BotOutput, ErrorCode, GlobalIntent, Intent, ObjId, Pos, ROOM_SIZE, RoomName, RoomStatusKind,
    Terrain, TickSnapshot, TileTerrain,
    constants::{
        INTER_SHARD_MEMORY_MAX_LENGTH, MAP_VISUAL_MAX_LENGTH, MEMORY_SEGMENT_COUNT,
        MEMORY_SEGMENT_MAX_LENGTH, MEMORY_SEGMENTS_PER_TICK, RAW_MEMORY_MAX_BYTES,
        ROOM_VISUAL_MAX_LENGTH, validate_foreign_segment,
    },
};
use v8::script_compiler::{CompileOptions, NoCacheReason, Source, compile_function};

use crate::{
    config::{ForeignSegment, V8SandboxConfig},
    intents::IntentQueue,
    memory::{cb_begin_instance, cb_end_instance, cb_track_memory, wasm_bytes},
};

pub(crate) struct ActiveV8Tick {
    pub snapshot: TickSnapshot,
    pub raw_memory: Vec<u8>,
    pub out: BotOutput,
    pub inter_shard_memory: Option<String>,
    pub updated_inter_shard_memory: Option<Option<String>>,
    pub segments: BTreeMap<u8, String>,
    pub foreign_segment: Option<ForeignSegment>,
    pub terrains: Arc<BTreeMap<RoomName, Terrain>>,
    pub queue: IntentQueue,
    pub cpu_limit: f64,
    pub cpu_bucket: f64,
    pub tick_limit: f64,
    pub halt_requested: bool,
    pub html_log_indices: Vec<u32>,
    pub console_results: Vec<String>,
    pub console_error: Option<String>,
    pub clock: ThreadClock,
}

impl ActiveV8Tick {
    pub(crate) fn compute_ms(&self) -> f64 {
        self.clock.elapsed_ms()
    }

    /// `Game.cpu.getUsed()`: the running intent charge, refunds included (runtime.js).
    pub(crate) fn cpu_used(&self) -> f64 {
        self.compute_ms() + self.queue.cpu.running()
    }

    /// Bucket charge: intents still standing at tick end (make.js `intentsCount`).
    pub(crate) fn billed_cpu(&self) -> f64 {
        self.compute_ms() + self.queue.cpu.billed()
    }
}

pub(crate) struct V8HostSlot {
    pub config: V8SandboxConfig,
    pub active: Option<ActiveV8Tick>,
    pub wasm_memories: Vec<v8::Weak<v8::WasmMemoryObject>>,
    /// An instance whose memory is not in `wasm_memories`: it still starts, or it failed to
    /// and may live on through an imported table.
    pub uncounted_instance: bool,
    pub path_finder: Option<PathFinder>,
    /// Promises that failed in this tick and that nothing handles.
    pub rejections: Vec<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
}

/// Officially such a promise fails the tick.
#[allow(unsafe_code)]
pub(crate) unsafe extern "C" fn note_rejection(message: v8::PromiseRejectMessage<'_>) {
    /// Each is held outside of the heap that is limited.
    const MAX: usize = 1000;
    // SAFETY: V8 calls this with a context entered.
    v8::callback_scope!(unsafe scope, &message);
    let promise = v8::Global::new(scope, message.get_promise());
    let value = message.get_value().map(|value| v8::Global::new(scope, value));
    let Some(slot) = scope.get_slot_mut::<V8HostSlot>() else {
        return;
    };
    match (message.get_event(), value) {
        (v8::PromiseRejectEvent::PromiseRejectWithNoHandler, Some(value)) => {
            if slot.rejections.len() < MAX {
                slot.rejections.push((promise, value));
            }
        }
        (v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject, _) => {
            if let Some(at) = slot.rejections.iter().rposition(|(p, _)| *p == promise) {
                slot.rejections.remove(at);
            }
        }
        _ => {}
    }
}

pub(crate) fn install_host_callbacks(
    scope: &mut v8::ContextScope<'_, '_, v8::HandleScope<'_>>,
    host: v8::Local<'_, v8::Object>,
) {
    bind_fn(scope, host, "compile", cb_compile);
    bind_fn(scope, host, "submit_intent", cb_submit_intent);
    bind_fn(scope, host, "check_intent", cb_check_intent);
    bind_fn(scope, host, "submit_global_intent", cb_submit_global_intent);
    bind_fn(scope, host, "cancel_order", cb_cancel_order);
    bind_fn(scope, host, "charge_intent", cb_charge_intent);
    bind_fn(scope, host, "has_terminal_connection", cb_has_terminal_connection);
    bind_fn(scope, host, "get_room_terrain", cb_get_room_terrain);
    bind_fn(scope, host, "room_exists", cb_room_exists);
    bind_fn(scope, host, "world_size", cb_world_size);
    bind_fn(scope, host, "describe_exits", cb_describe_exits);
    bind_fn(scope, host, "pathfind", cb_pathfind);
    bind_fn(scope, host, "get_raw_memory", cb_get_raw_memory);
    bind_fn(scope, host, "set_raw_memory", cb_set_raw_memory);
    bind_fn(scope, host, "get_intershard_memory", cb_get_intershard_memory);
    bind_fn(scope, host, "set_intershard_memory", cb_set_intershard_memory);
    bind_fn(scope, host, "get_segments", cb_get_segments);
    bind_fn(scope, host, "set_active_segments", cb_set_active_segments);
    bind_fn(scope, host, "save_segment", cb_save_segment);
    bind_fn(scope, host, "get_foreign_segment", cb_get_foreign_segment);
    bind_fn(scope, host, "set_public_segments", cb_set_public_segments);
    bind_fn(scope, host, "set_default_public_segment", cb_set_default_public_segment);
    bind_fn(scope, host, "set_active_foreign_segment", cb_set_active_foreign_segment);
    bind_fn(scope, host, "cpu_used", cb_cpu_used);
    bind_fn(scope, host, "cpu_info", cb_cpu_info);
    bind_fn(scope, host, "tick_start", cb_tick_start);
    bind_fn(scope, host, "heap_stats", cb_heap_stats);
    bind_fn(scope, host, "cpu_halt", cb_cpu_halt);
    bind_fn(scope, host, "log", cb_log);
    bind_fn(scope, host, "log_html", cb_log_html);
    bind_fn(scope, host, "console_result", cb_console_result);
    bind_fn(scope, host, "console_error", cb_console_error);
    bind_fn(scope, host, "visual_max_length", cb_visual_max_length);
    bind_fn(scope, host, "save_visuals", cb_save_visuals);
    bind_fn(scope, host, "save_map_visual", cb_save_map_visual);
    bind_fn(scope, host, "begin_instance", cb_begin_instance);
    bind_fn(scope, host, "end_instance", cb_end_instance);
    bind_fn(scope, host, "track_memory", cb_track_memory);
}

fn bind_fn(
    scope: &mut v8::ContextScope<'_, '_, v8::HandleScope<'_>>,
    host: v8::Local<'_, v8::Object>,
    name: &str,
    callback: impl v8::MapFnTo<v8::FunctionCallback>,
) {
    let Some(key) = v8::String::new(scope, name) else {
        return;
    };
    if let Some(func) = v8::Function::new(scope, callback) {
        let _ = host.set(scope, key.into(), func.into());
    }
}

/// Gives a module its name and its own lines, which `new Function` counts two too high.
fn cb_compile(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Some(source) = args.get(1).to_string(scope) else {
        return;
    };
    let origin =
        v8::ScriptOrigin::new(scope, args.get(0), 0, 0, false, 0, None, false, false, false, None);
    let params: Option<Vec<_>> = ["require", "module", "exports"]
        .map(|name| v8::String::new(scope, name))
        .into_iter()
        .collect();
    let Some(params) = params else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let mut source = Source::new(source, Some(&origin));
    let (options, reason) = (CompileOptions::NoCompileOptions, NoCacheReason::NoReason);
    if let Some(module) = compile_function(tc, &mut source, &params, &[], options, reason) {
        rv.set(module.into());
        return;
    }
    // The stack of a syntax error has no place in it. This is the official one.
    if let (Some(message), Some(error)) = (tc.message(), tc.exception())
        && let Some(line) = message.get_line_number(tc)
        && let Ok(error) = v8::Local::<v8::Object>::try_from(error)
    {
        let name = args.get(0).to_rust_string_lossy(tc);
        let place = message.get_start_column() + 1;
        let text = error.to_rust_string_lossy(tc);
        let key = v8::String::new(tc, "stack");
        let stack = v8::String::new(tc, &format!("{text} [{name}:{line}:{place}]"));
        if let (Some(key), Some(stack)) = (key, stack) {
            let _ = error.set(tc, key.into(), stack.into());
        }
    }
    let _ = tc.rethrow();
}

fn cb_submit_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    on_intent(scope, args, rv, |active, room, intent| {
        active.queue.submit(&active.snapshot, room, intent)
    });
}

/// Validates an intent without queueing or billing it.
fn cb_check_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    on_intent(scope, args, rv, |active, room, intent| {
        active.queue.check(&active.snapshot, room, &intent)
    });
}

fn on_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
    handle: impl FnOnce(&mut ActiveV8Tick, RoomName, Intent) -> Result<(), ErrorCode>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let mut intent_bytes = args.get(1).to_rust_string_lossy(scope).into_bytes();

    let code =
        match (room_str.parse::<RoomName>(), simd_json::from_slice::<Intent>(&mut intent_bytes)) {
            (Ok(room_name), Ok(intent)) => {
                active_tick(scope).and_then(|active| handle(active, room_name, intent))
            }
            _ => Err(ErrorCode::InvalidArgs),
        };
    let ret = match code {
        Ok(()) => 0,
        Err(err) => i32::from(err.as_i8()),
    };
    rv.set_int32(ret);
}

fn active_tick<'s>(scope: &'s mut v8::PinScope<'_, '_>) -> Result<&'s mut ActiveV8Tick, ErrorCode> {
    let slot = scope.get_slot_mut::<V8HostSlot>().ok_or(ErrorCode::Busy)?;
    slot.active.as_mut().ok_or(ErrorCode::Busy)
}

/// Bills an official `intents.push` that has no engine intent (`Game.notify`, the second
/// `pushByName` of `Flag.setPosition`/`setColor`).
fn cb_charge_intent(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.queue.cpu.charge_push();
    }
}

fn cb_cancel_order(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let actor_str = args.get(1).to_rust_string_lossy(scope);
    let action_name = args.get(2).to_rust_string_lossy(scope);
    let removed = match (room_str.parse::<RoomName>(), actor_str.parse::<ObjId>()) {
        (Ok(room_name), Ok(actor_id)) => active_tick(scope).is_ok_and(|active| {
            active.queue.cancel(&active.snapshot, room_name, actor_id, &action_name)
        }),
        _ => false,
    };
    rv.set_int32(if removed { 0 } else { i32::from(ErrorCode::NotFound.as_i8()) });
}

fn cb_submit_global_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let mut intent_bytes = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let code = match simd_json::from_slice::<GlobalIntent>(&mut intent_bytes) {
        Ok(intent) => active_tick(scope)
            .and_then(|active| active.queue.submit_global(&active.snapshot, intent)),
        Err(_) => Err(ErrorCode::InvalidArgs),
    };
    let ret = match code {
        Ok(()) => 0,
        Err(err) => i32::from(err.as_i8()),
    };
    rv.set_int32(ret);
}

fn cb_has_terminal_connection(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let r1 = args.get(0).to_rust_string_lossy(scope).parse::<RoomName>();
    let r2 = args.get(1).to_rust_string_lossy(scope).parse::<RoomName>();
    let connected = match (r1, r2, scope.get_slot::<V8HostSlot>().and_then(|s| s.active.as_ref())) {
        (Ok(a), Ok(b), Some(active)) => {
            active.snapshot.terminal_network.as_ref().is_none_or(|net| net.is_connected(a, b))
        }
        _ => false,
    };
    rv.set_bool(connected);
}

struct PathRequest {
    origin: WorldPos,
    goals: Vec<Goal>,
    opts: SearchOpts,
}

/// Reads what `PathFinder.search` in `shim.js` writes: seven options, `x, y, range` of each
/// goal, then the origin's `x, y`.
fn read_path_request(arg: v8::Local<'_, v8::Value>) -> Option<PathRequest> {
    let view = v8::Local::<v8::Float64Array>::try_from(arg).ok()?;
    let mut raw = vec![0; view.byte_length()];
    view.copy_contents(&mut raw);
    let nums: Vec<f64> = raw.as_chunks().0.iter().map(|b| f64::from_ne_bytes(*b)).collect();
    let (&[plain, swamp, flee, max_ops, max_rooms, max_cost, weight], rest) =
        nums.split_first_chunk()?;
    let (goals, &[x, y]) = rest.split_last_chunk()?;
    Some(PathRequest {
        origin: world_pos(x, y)?,
        goals: goals
            .as_chunks()
            .0
            .iter()
            .map(|&[x, y, range]| Some(Goal { pos: world_pos(x, y)?, range: goal_range(range) }))
            .collect::<Option<_>>()?,
        opts: DriverOpts {
            plain_cost: Some(plain),
            swamp_cost: Some(swamp),
            flee: Some(flee != 0.0),
            max_ops: Some(max_ops),
            max_rooms: Some(max_rooms),
            max_cost: Some(max_cost),
            heuristic_weight: Some(weight),
        }
        .resolve(),
    })
}

fn world_pos(x: f64, y: f64) -> Option<WorldPos> {
    let split = |v: f64| {
        let (v, side) = (v as i32, i32::from(ROOM_SIZE));
        Some((i16::try_from(v.div_euclid(side)).ok()?, v.rem_euclid(side) as u8))
    };
    let ((wx, x), (wy, y)) = (split(x)?, split(y)?);
    Some(WorldPos::new(RoomName::from_coords(wx, wy), Pos::new(x, y)?))
}

/// Returns `[ops, cost, incomplete, x, y, x, y, ..]`.
fn cb_pathfind(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Some(req) = read_path_request(args.get(0)) else {
        return;
    };
    let room_cb = v8::Local::<v8::Function>::try_from(args.get(1)).ok();
    // A room callback may search too: that one finds no finder here and makes its own.
    let Some((mut finder, terrains)) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| {
        let terrains = Arc::clone(&s.active.as_ref()?.terrains);
        Some((s.path_finder.take().unwrap_or_default(), terrains))
    }) else {
        return;
    };
    let res = finder.search_checked(req.origin, &req.goals, &req.opts, &*terrains, |room| {
        room_cb.map_or(RoomDecision::Default, |cb| {
            invoke_js_room_cb(scope, cb, room).unwrap_or(RoomDecision::Abort)
        })
    });
    if let Some(slot) = scope.get_slot_mut::<V8HostSlot>() {
        slot.path_finder = Some(finder);
    }
    match res {
        Ok(res) => {
            let head = [res.ops, res.cost, res.incomplete.into()];
            let path = res.path.iter().flat_map(|p| [p.global_x(), p.global_y()]);
            let nums: Vec<v8::Local<'_, v8::Value>> = head
                .into_iter()
                .map(|n| v8::Integer::new_from_unsigned(scope, n).into())
                .chain(path.map(|n| v8::Integer::new(scope, n).into()))
                .collect();
            rv.set(v8::Array::new_with_elements(scope, &nums).into());
        }
        Err(SearchAbort::CallbackAborted) => {}
        Err(SearchAbort::MissingTerrain(_)) => {
            if let Some(msg) = v8::String::new(scope, SearchAbort::MISSING_TERRAIN) {
                let err = v8::Exception::error(scope, msg);
                scope.throw_exception(err);
            }
        }
    }
}

/// The callback gets the room's `x, y` and returns `false` or the matrix's `_bits`; `None` when
/// it threw.
fn invoke_js_room_cb(
    scope: &v8::PinScope<'_, '_>,
    cb: v8::Local<'_, v8::Function>,
    room: RoomName,
) -> Option<RoomDecision<'static>> {
    let undef = v8::undefined(scope);
    let xy = [room.wx, room.wy].map(|n| v8::Integer::new(scope, n.into()).into());
    let ret = cb.call(scope, undef.into(), &xy)?;
    if ret.is_false() {
        return Some(RoomDecision::Blocked);
    }
    let mut columns = [[0; 50]; 50];
    Some(match v8::Local::<v8::Uint8Array>::try_from(ret) {
        Ok(bits)
            if bits.byte_length() == 2500
                && bits.copy_contents(columns.as_flattened_mut()) == 2500 =>
        {
            RoomDecision::Matrix(std::borrow::Cow::Owned(CostMatrix::from_columns(&columns)))
        }
        _ => RoomDecision::Default,
    })
}

fn cb_cpu_used(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let used = scope
        .get_slot::<V8HostSlot>()
        .and_then(|s| s.active.as_ref())
        .map_or(0.0, ActiveV8Tick::cpu_used);
    rv.set_double(used);
}

fn cb_cpu_info(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let (limit, tick_limit, bucket) =
        scope.get_slot::<V8HostSlot>().and_then(|s| s.active.as_ref()).map_or_else(
            || {
                let d = overtick_types::CpuInfo::default();
                (d.limit, d.tick_limit, d.bucket)
            },
            |a| (a.cpu_limit, a.tick_limit, a.cpu_bucket),
        );
    let json = format!(r#"{{"limit":{limit},"tickLimit":{tick_limit},"bucket":{bucket}}}"#);
    if let Some(s) = v8::String::new(scope, &json) {
        rv.set(s.into());
    }
}

fn cb_tick_start(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.clock = ThreadClock::start();
    }
}

fn cb_heap_stats(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let external = scope.get_heap_statistics().external_memory() + wasm_bytes(scope);
    // What `check_memory` enforces: V8's own can be higher after `restore_limit`.
    let limit = scope.get_slot::<V8HostSlot>().map_or(0, |slot| slot.config.max_heap_bytes);
    let stats = scope.get_heap_statistics();
    let json = format!(
        r#"{{"total_heap_size":{},"total_heap_size_executable":{},"total_physical_size":{},"total_available_size":{},"used_heap_size":{},"heap_size_limit":{},"malloced_memory":{},"peak_malloced_memory":{},"does_zap_garbage":{},"external_memory":{},"externally_allocated_size":{}}}"#,
        stats.total_heap_size(),
        stats.total_heap_size_executable(),
        stats.total_physical_size(),
        stats.total_available_size(),
        stats.used_heap_size(),
        limit,
        stats.malloced_memory(),
        stats.peak_malloced_memory(),
        stats.does_zap_garbage(),
        external,
        external,
    );
    if let Some(s) = v8::String::new(scope, &json) {
        rv.set(s.into());
    }
}

fn cb_cpu_halt(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.halt_requested = true;
    }
    scope.terminate_execution();
}

fn cb_get_raw_memory(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let text = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_ref()).map_or_else(
        String::new,
        |a| {
            let src = a.out.raw_memory.as_deref().unwrap_or(&a.raw_memory);
            String::from_utf8_lossy(src).into_owned()
        },
    );
    if let Some(s) = v8::String::new(scope, &text) {
        rv.set(s.into());
    }
}

fn cb_set_raw_memory(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    // Its length in UTF-16, as the official limit counts.
    let text = args.get(0).to_string(scope).filter(|text| text.length() <= RAW_MEMORY_MAX_BYTES);
    let text = text.map(|text| text.to_rust_string_lossy(scope).into_bytes());
    let end_of_tick = args.get(1).boolean_value(scope);
    let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) else {
        rv.set_int32(i32::from(ErrorCode::Busy.as_i8()));
        return;
    };
    let Some(text) = text else {
        // Driver `saveUserMemory` rejects an oversized end-of-tick Memory, keeping the stored one.
        if end_of_tick {
            active.out.raw_memory = None;
        }
        rv.set_int32(i32::from(ErrorCode::InvalidArgs.as_i8()));
        return;
    };
    active.out.raw_memory = Some(text);
    rv.set_int32(0);
}

fn cb_get_room_terrain(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let out = v8::Local::<v8::Uint8Array>::try_from(args.get(1)).ok();
    let out = out.and_then(|out| out.get_backing_store());
    let filled = room_str.parse::<RoomName>().ok().and_then(|rname| {
        let slot = scope.get_slot_mut::<V8HostSlot>()?;
        let terrain = slot.active.as_ref()?.terrains.get(&rname)?;
        for (i, tile) in out?.iter().enumerate() {
            tile.set(terrain.raw_bits(Pos::from_index(i as u16)?));
        }
        Some(())
    });
    rv.set_bool(filled.is_some());
}

fn cb_describe_exits(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let exits = room_str.parse::<RoomName>().ok().and_then(|rname| {
        let slot = scope.get_slot_mut::<V8HostSlot>()?;
        let active = slot.active.as_ref()?;
        if active
            .snapshot
            .room_status
            .get(&rname)
            .is_some_and(|s| s.status == RoomStatusKind::Closed)
        {
            return None;
        }
        Some(open_exits(rname, active.terrains.get(&rname)?))
    });
    match exits {
        Some(open) => rv.set_int32(open),
        None => rv.set_null(),
    }
}

/// A bit each for top, right, bottom and left. Like driver mapgrid.js, only the room's own edge
/// decides: the neighbour may be closed or absent.
fn open_exits(room: RoomName, terrain: &Terrain) -> i32 {
    const LAST: u8 = ROOM_SIZE - 1;
    // Driver mapgrid.js counts only plain edge tiles as exits; swamp ones do not link rooms.
    let is_open = |tile: fn(u8) -> Option<Pos>| {
        (0..ROOM_SIZE).filter_map(tile).any(|pos| terrain.get(pos) == TileTerrain::Plain)
    };
    let sides: [(_, fn(u8) -> _); 4] = [
        (room.offset(0, -1), |i| Pos::new(i, 0)),
        (room.offset(1, 0), |i| Pos::new(LAST, i)),
        (room.offset(0, 1), |i| Pos::new(i, LAST)),
        (room.offset(-1, 0), |i| Pos::new(0, i)),
    ];
    let open = |(side, (neighbor, tile)): (usize, (Option<RoomName>, _))| {
        i32::from(neighbor.is_some() && is_open(tile)) << side
    };
    sides.into_iter().enumerate().map(open).sum()
}

fn cb_get_segments(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let json = scope
        .get_slot_mut::<V8HostSlot>()
        .and_then(|s| s.active.as_ref())
        .and_then(|a| simd_json::to_string(&a.segments).ok())
        .unwrap_or_else(|| "{}".to_owned());
    if let Some(s) = v8::String::new(scope, &json) {
        rv.set(s.into());
    }
}

fn store_segment_ids(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    max: usize,
    field: fn(&mut BotOutput) -> &mut Option<Vec<u8>>,
) {
    let mut raw = args.get(0).to_rust_string_lossy(scope).into_bytes();
    if let Ok(ids) = simd_json::from_slice::<Vec<u8>>(&mut raw)
        && ids.len() <= max
        && ids.iter().all(|&id| usize::from(id) < MEMORY_SEGMENT_COUNT)
        && let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
    {
        *field(&mut active.out) = Some(ids);
    }
}

fn cb_set_active_segments(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    store_segment_ids(scope, &args, MEMORY_SEGMENTS_PER_TICK, |out| &mut out.active_segments);
}

fn cb_save_segment(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let key = args.get(0).to_rust_string_lossy(scope);
    match read_segment(scope, &key, args.get(1)) {
        Ok((id, data)) => {
            if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
            {
                active.out.segments.insert(id, data);
            }
        }
        Err(message) => {
            if let Some(message) = v8::String::new(scope, &message) {
                rv.set(message.into());
            }
        }
    }
}

/// Driver runtime.js segment rules; the message becomes the tick-aborting throw.
fn read_segment(
    scope: &v8::PinScope<'_, '_>,
    key: &str,
    data: v8::Local<'_, v8::Value>,
) -> Result<(u8, String), String> {
    let id = js_parse_int(key)
        .and_then(|n| u8::try_from(n).ok())
        .filter(|&n| usize::from(n) < MEMORY_SEGMENT_COUNT)
        .ok_or_else(|| format!("\"{key}\" is not a valid memory segment ID"))?;
    let data = v8::Local::<v8::String>::try_from(data)
        .map_err(|_| format!("Memory segment #{key} is not a string"))?;
    if data.length() > MEMORY_SEGMENT_MAX_LENGTH {
        return Err(format!("Memory segment #{key} has exceeded 100 KB length limit"));
    }
    Ok((id, data.to_rust_string_lossy(scope)))
}

/// JS `parseInt(s)` restricted to the integer prefix; `None` stands for `NaN`.
fn js_parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    let n = digits[..end.min(18)].parse::<i64>().ok()?;
    Some(if neg { -n } else { n })
}

fn cb_get_intershard_memory(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let val = scope.get_slot::<V8HostSlot>().and_then(|s| s.active.as_ref()).and_then(|a| match &a
        .updated_inter_shard_memory
    {
        Some(v) => v.clone(),
        None => a.inter_shard_memory.clone(),
    });
    match val.and_then(|s| v8::String::new(scope, &s)) {
        Some(s) => rv.set(s.into()),
        None => rv.set_null(),
    }
}

fn cb_set_intershard_memory(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let arg = args.get(0);
    let next = if arg.is_null_or_undefined() {
        None
    } else {
        let text = arg.to_rust_string_lossy(scope);
        if text.encode_utf16().count() > INTER_SHARD_MEMORY_MAX_LENGTH {
            rv.set_int32(i32::from(ErrorCode::InvalidArgs.as_i8()));
            return;
        }
        Some(text)
    };
    let code =
        if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
            active.updated_inter_shard_memory = Some(next);
            0
        } else {
            i32::from(ErrorCode::Busy.as_i8())
        };
    rv.set_int32(code);
}

const MAX_ERROR_BYTES: usize = 16 * 1024;

/// The server keeps errors and sends them to the client: a bot may throw a string of any size.
pub(crate) fn capped_error(text: String) -> String {
    let mut text = capped_message(text, MAX_ERROR_BYTES);
    text.shrink_to_fit();
    text
}

fn cb_console_error(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let msg = capped_error(args.get(0).to_rust_string_lossy(scope));
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.console_error = Some(msg);
    }
}

fn cb_get_foreign_segment(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let json = scope
        .get_slot_mut::<V8HostSlot>()
        .and_then(|s| s.active.as_ref())
        .and_then(|a| a.foreign_segment.as_ref())
        .and_then(|f| simd_json::to_string(f).ok())
        .unwrap_or_default();
    if let Some(s) = v8::String::new(scope, &json) {
        rv.set(s.into());
    }
}

fn cb_set_public_segments(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    store_segment_ids(scope, &args, MEMORY_SEGMENT_COUNT, |out| &mut out.public_segments);
}

fn cb_set_default_public_segment(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let val = args.get(0);
    let id_opt = if val.is_null_or_undefined() {
        None
    } else if let Some(n) = val.uint32_value(scope)
        && (n as usize) < MEMORY_SEGMENT_COUNT
    {
        Some(n as u8)
    } else {
        return;
    };
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.out.default_public_segment = Some(id_opt);
    }
}

fn cb_set_active_foreign_segment(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let user_val = args.get(0);
    let username = if user_val.is_null_or_undefined() {
        String::new()
    } else {
        user_val.to_rust_string_lossy(scope)
    };
    let id_val = args.get(1);
    let id_opt = if id_val.is_null_or_undefined() {
        None
    } else {
        id_val
            .uint32_value(scope)
            .and_then(|n| ((n as usize) < MEMORY_SEGMENT_COUNT).then_some(n as u8))
    };
    if validate_foreign_segment(&username, id_opt).is_ok()
        && let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
    {
        active.out.foreign_request = Some((username, id_opt));
    }
}

fn cb_log(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    push_capped_message(scope, args.get(0).to_rust_string_lossy(scope), Message::Log);
}

fn cb_log_html(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    push_capped_message(scope, args.get(0).to_rust_string_lossy(scope), Message::HtmlLog);
}

fn cb_console_result(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    push_capped_message(scope, args.get(0).to_rust_string_lossy(scope), Message::Result);
}

enum Message {
    Log,
    HtmlLog,
    Result,
}

pub(crate) fn capped_message(mut text: String, max_bytes: usize) -> String {
    text.truncate(text.floor_char_boundary(max_bytes));
    text
}

fn push_capped_message(scope: &mut v8::PinScope<'_, '_>, msg: String, kind: Message) {
    let Some(slot) = scope.get_slot_mut::<V8HostSlot>() else {
        return;
    };
    let max_logs = slot.config.max_logs_per_tick;
    let max_bytes = slot.config.max_log_bytes;
    let Some(active) = slot.active.as_mut() else {
        return;
    };
    let dest = match kind {
        Message::Result => &mut active.console_results,
        Message::Log | Message::HtmlLog => &mut active.out.logs,
    };
    if dest.len() >= max_logs {
        return;
    }
    if matches!(kind, Message::HtmlLog) {
        active.html_log_indices.push(dest.len() as u32);
    }
    dest.push(capped_message(msg, max_bytes));
}

fn cb_room_exists(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let exists =
        args.get(0).to_rust_string_lossy(scope).parse::<RoomName>().ok().is_some_and(|rn| {
            scope
                .get_slot::<V8HostSlot>()
                .and_then(|s| s.active.as_ref())
                .is_some_and(|a| a.terrains.contains_key(&rn))
        });
    rv.set_bool(exists);
}

fn cb_world_size(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let size = scope
        .get_slot::<V8HostSlot>()
        .and_then(|s| s.active.as_ref())
        .and_then(|a| RoomName::world_size(a.terrains.keys().copied()))
        .unwrap_or(0);
    rv.set_uint32(size);
}

fn cb_visual_max_length(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let is_map = args.get(0).boolean_value(scope);
    let limit = if is_map { MAP_VISUAL_MAX_LENGTH } else { ROOM_VISUAL_MAX_LENGTH };
    rv.set_double(limit as f64);
}

fn cb_save_visuals(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let mut raw = args.get(0).to_rust_string_lossy(scope).into_bytes();
    if let Ok(map) = simd_json::from_slice::<BTreeMap<String, String>>(&mut raw)
        && let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
    {
        for (room, payload) in map {
            if payload.encode_utf16().count() <= ROOM_VISUAL_MAX_LENGTH {
                active.out.visuals.insert(room, payload);
            }
        }
    }
}

fn cb_save_map_visual(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let payload = args.get(0).to_rust_string_lossy(scope);
    if payload.encode_utf16().count() <= MAP_VISUAL_MAX_LENGTH
        && let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
    {
        active.out.map_visual = Some(payload);
    }
}
