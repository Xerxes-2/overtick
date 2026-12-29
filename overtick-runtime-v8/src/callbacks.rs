use std::{cell::Cell, collections::BTreeMap, sync::Arc};

use overtick_engine::{
    GlobalValidationCtx, IntentValidationCtx, ThreadClock, validate_global_intent_snapshot,
    validate_visible_intent,
};
use overtick_pathfinder::{
    CostMatrix, Goal, RoomDecision, SearchAbort, SearchOpts, WorldPos, search_checked,
};
use overtick_rules::{IntentCpu, creep_action_name, intent_cpu_slot, power_creep_action_name};
use overtick_types::{
    BotOutput, ControllerAction, ErrorCode, GlobalIntent, Intent, ObjId, Pos, ROOM_SIZE,
    RoomAction, RoomName, RoomStatusKind, Terrain, TickSnapshot, TileTerrain, UserId,
    constants::{
        MAP_VISUAL_MAX_LENGTH, MEMORY_SEGMENT_COUNT, MEMORY_SEGMENT_MAX_LENGTH,
        MEMORY_SEGMENTS_PER_TICK, RAW_MEMORY_MAX_BYTES, ROOM_VISUAL_MAX_LENGTH,
        validate_foreign_segment,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    config::{ForeignSegment, V8SandboxConfig},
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
    pub validation_ctx: IntentValidationCtx,
    pub global_ctx: GlobalValidationCtx,
    pub accepted: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub global_accepted: Vec<(UserId, GlobalIntent)>,
    pub accepted_count: u32,
    pub intent_cpu: IntentCpu,
    pub cpu_limit: f64,
    pub cpu_bucket: f64,
    pub tick_limit: f64,
    pub halt_requested: bool,
    pub console_results: Vec<String>,
    pub console_error: Option<String>,
    pub clock: ThreadClock,
}

impl ActiveV8Tick {
    fn compute_ms(&self) -> f64 {
        self.clock.elapsed_ms()
    }

    /// `Game.cpu.getUsed()`: the running intent charge, refunds included (runtime.js).
    pub(crate) fn cpu_used(&self) -> f64 {
        self.compute_ms() + self.intent_cpu.running()
    }

    /// Bucket charge: intents still standing at tick end (make.js `intentsCount`).
    pub(crate) fn billed_cpu(&self) -> f64 {
        self.compute_ms() + self.intent_cpu.billed()
    }
}

pub(crate) struct V8HostSlot {
    pub config: V8SandboxConfig,
    pub active: Option<ActiveV8Tick>,
    pub wasm_memories: Vec<v8::Weak<v8::WasmMemoryObject>>,
    /// An instance whose memory is not in `wasm_memories`: it still starts, or it failed to
    /// and may live on through an imported table.
    pub uncounted_instance: bool,
}

pub(crate) fn install_host_callbacks(
    scope: &mut v8::ContextScope<'_, '_, v8::HandleScope<'_>>,
    host: v8::Local<'_, v8::Object>,
) {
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
    bind_fn(scope, host, "save_segments", cb_save_segments);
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

fn cb_submit_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    on_intent(scope, args, rv, submit_validated_intent);
}

/// Validates an intent without queueing or billing it.
fn cb_check_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    on_intent(scope, args, rv, |scope, room_name, intent| {
        let slot = scope.get_slot_mut::<V8HostSlot>().ok_or(ErrorCode::Busy)?;
        let active = slot.active.as_mut().ok_or(ErrorCode::Busy)?;
        let room = active.snapshot.rooms.get(&room_name).ok_or(ErrorCode::NotFound)?;
        validate_visible_intent(
            room,
            &active.snapshot.rooms,
            active.snapshot.time,
            active.snapshot.user,
            &intent,
            &active.validation_ctx,
            active.snapshot.terminal_network.as_ref(),
        )
    });
}

fn on_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
    handle: impl FnOnce(&mut v8::PinScope<'_, '_>, RoomName, Intent) -> Result<(), ErrorCode>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let mut intent_bytes = args.get(1).to_rust_string_lossy(scope).into_bytes();

    let code =
        match (room_str.parse::<RoomName>(), simd_json::from_slice::<Intent>(&mut intent_bytes)) {
            (Ok(room_name), Ok(intent)) => handle(scope, room_name, intent),
            _ => Err(ErrorCode::InvalidArgs),
        };
    let ret = match code {
        Ok(()) => 0,
        Err(err) => i32::from(err.as_i8()),
    };
    rv.set_int32(ret);
}

fn submit_validated_intent(
    scope: &mut v8::PinScope<'_, '_>,
    room_name: RoomName,
    mut intent: Intent,
) -> Result<(), ErrorCode> {
    let slot = scope.get_slot_mut::<V8HostSlot>().ok_or(ErrorCode::Busy)?;
    let active = slot.active.as_mut().ok_or(ErrorCode::Busy)?;
    let user = active.snapshot.user;
    if let Some(room) = active.snapshot.rooms.get(&room_name) {
        // Official names spawn sites in the runtime, against every visible spawn and site.
        if let Intent::Room(RoomAction::CreateConstructionSite {
            structure_type: overtick_types::StructureType::Spawn,
            name: name @ None,
            ..
        }) = &mut intent
        {
            *name = Some(active.validation_ctx.next_unique_spawn_name(room, user));
        }
        validate_visible_intent(
            room,
            &active.snapshot.rooms,
            active.snapshot.time,
            user,
            &intent,
            &active.validation_ctx,
            active.snapshot.terminal_network.as_ref(),
        )?;
        active.validation_ctx.record_accepted_intent(room, user, &intent);
        clear_previous_safemode(&mut active.accepted, user, &intent);
    } else if !is_owned_blind_site_removal(&active.snapshot, room_name, user, &intent) {
        return Err(ErrorCode::NotFound);
    }
    active.accepted_count += 1;
    active.intent_cpu.charge(&intent);
    active.accepted.entry(room_name).or_default().push((user, intent));
    Ok(())
}

fn clear_previous_safemode(
    accepted: &mut BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    user: UserId,
    intent: &Intent,
) {
    if !matches!(intent, Intent::Controller { action: ControllerAction::ActivateSafeMode, .. }) {
        return;
    }
    for list in accepted.values_mut() {
        list.retain(|(u, prev)| {
            !(*u == user
                && matches!(
                    prev,
                    Intent::Controller { action: ControllerAction::ActivateSafeMode, .. }
                ))
        });
    }
}

fn is_owned_blind_site_removal(
    snapshot: &TickSnapshot,
    room_name: RoomName,
    user: UserId,
    intent: &Intent,
) -> bool {
    matches!(
        intent,
        Intent::Room(RoomAction::RemoveConstructionSite(site_id))
            if snapshot.my_construction_sites.iter().any(|(r, s)| *r == room_name && s.id == *site_id && s.owner == user)
    )
}

/// Bills an official `intents.push` that has no engine intent (`Game.notify`, the second
/// `pushByName` of `Flag.setPosition`/`setColor`).
fn cb_charge_intent(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) {
        active.intent_cpu.charge_push();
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
        (Ok(room_name), Ok(actor_id)) => {
            cancel_actor_order(scope, room_name, actor_id, &action_name)
        }
        _ => false,
    };
    rv.set_int32(if removed { 0 } else { i32::from(ErrorCode::NotFound.as_i8()) });
}

fn cancel_actor_order(
    scope: &mut v8::PinScope<'_, '_>,
    room_name: RoomName,
    actor_id: ObjId,
    action_name: &str,
) -> bool {
    let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) else {
        return false;
    };
    let Some(list) = active.accepted.get_mut(&room_name) else {
        return false;
    };
    let mut removed = None;
    list.retain(|(_, intent)| {
        let hit = intent_matches_cancel(intent, actor_id, action_name);
        if hit {
            removed = intent_cpu_slot(intent);
        }
        !hit
    });
    if let Some((_, name)) = removed {
        active.intent_cpu.refund(actor_id, name);
        // Rebuild `validation_ctx` so reverted intents (e.g. `claimController`) free GCL/site slots.
        let mut rebuilt = overtick_engine::IntentValidationCtx::from_snapshot(&active.snapshot);
        for (&rname, intents) in &active.accepted {
            if let Some(room) = active.snapshot.rooms.get(&rname) {
                for &(user, ref intent) in intents {
                    rebuilt.record_accepted_intent(room, user, intent);
                }
            }
        }
        active.validation_ctx = rebuilt;
        return true;
    }
    false
}

fn intent_matches_cancel(intent: &Intent, actor_id: ObjId, action_name: &str) -> bool {
    match intent {
        Intent::Creep { actor, action } if *actor == actor_id => {
            creep_action_name(action) == action_name
        }
        Intent::PowerCreep { actor, action } if *actor == actor_id => {
            power_creep_action_name(action) == action_name
        }
        _ => false,
    }
}

fn cb_submit_global_intent(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let mut intent_bytes = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let code = match simd_json::from_slice::<GlobalIntent>(&mut intent_bytes) {
        Ok(intent) => submit_validated_global_intent(scope, intent),
        Err(_) => Err(ErrorCode::InvalidArgs),
    };
    let ret = match code {
        Ok(()) => 0,
        Err(err) => i32::from(err.as_i8()),
    };
    rv.set_int32(ret);
}

fn submit_validated_global_intent(
    scope: &mut v8::PinScope<'_, '_>,
    intent: GlobalIntent,
) -> Result<(), ErrorCode> {
    let slot = scope.get_slot_mut::<V8HostSlot>().ok_or(ErrorCode::Busy)?;
    let active = slot.active.as_mut().ok_or(ErrorCode::Busy)?;
    validate_global_intent_snapshot(&active.snapshot, &intent, &active.global_ctx)?;
    let user = active.snapshot.user;
    active.global_ctx.record(user, &intent);
    active.accepted_count += 1;
    active.intent_cpu.charge_push();
    active.global_accepted.push((user, intent));
    Ok(())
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

#[derive(Deserialize)]
struct JsPos {
    room: RoomName,
    x: u8,
    y: u8,
}

#[derive(Deserialize)]
struct JsGoal {
    room: RoomName,
    x: u8,
    y: u8,
    #[serde(default)]
    range: f64,
}

#[derive(Deserialize, Default)]
struct JsSearchOpts {
    #[serde(rename = "plainCost")]
    plain_cost: Option<f64>,
    #[serde(rename = "swampCost")]
    swamp_cost: Option<f64>,
    flee: Option<bool>,
    #[serde(rename = "maxOps")]
    max_ops: Option<f64>,
    #[serde(rename = "maxRooms")]
    max_rooms: Option<f64>,
    #[serde(rename = "maxCost")]
    max_cost: Option<f64>,
    #[serde(rename = "heuristicWeight")]
    heuristic_weight: Option<f64>,
}

#[derive(Deserialize)]
struct JsPathReq {
    origin: JsPos,
    goals: Vec<JsGoal>,
    #[serde(default)]
    opts: JsSearchOpts,
}

#[derive(Serialize)]
struct JsPathStep {
    room: RoomName,
    x: u8,
    y: u8,
}

#[derive(Serialize)]
struct JsPathResp {
    path: Vec<JsPathStep>,
    ops: u32,
    cost: u32,
    incomplete: bool,
}

fn cb_pathfind(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let mut req_bytes = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let room_cb = v8::Local::<v8::Function>::try_from(args.get(1)).ok();
    let Some(resp) = run_pathfind_request(scope, &mut req_bytes, room_cb) else {
        return;
    };
    let json = simd_json::to_string(&resp)
        .unwrap_or_else(|_| r#"{"path":[],"ops":0,"cost":0,"incomplete":true}"#.to_owned());
    if let Some(s) = v8::String::new(scope, &json) {
        rv.set(s.into());
    }
}

fn run_pathfind_request(
    scope: &v8::PinScope<'_, '_>,
    req_bytes: &mut [u8],
    room_cb: Option<v8::Local<'_, v8::Function>>,
) -> Option<JsPathResp> {
    let empty = JsPathResp { path: Vec::new(), ops: 0, cost: 0, incomplete: true };
    let Ok(req) = simd_json::from_slice::<JsPathReq>(req_bytes) else {
        return Some(empty);
    };
    let Some(origin_pos) = Pos::new(req.origin.x, req.origin.y) else {
        return Some(empty);
    };
    let goals: Vec<Goal> = req
        .goals
        .iter()
        .filter_map(|g| {
            let range = if g.range.is_finite() {
                g.range.clamp(0.0, f64::from(u32::MAX)) as u32
            } else {
                0
            };
            Pos::new(g.x, g.y).map(|pos| Goal { pos: WorldPos::new(g.room, pos), range })
        })
        .collect();
    let defaults = SearchOpts::default();
    let clamp_u8 = |v: Option<f64>, def: u8| -> u8 {
        v.filter(|x| x.is_finite() && *x != 0.0).map_or(def, |x| x.trunc().clamp(1.0, 254.0) as u8)
    };
    let clamp_u32 = |v: Option<f64>, def: u32| -> u32 {
        v.filter(|x| x.is_finite() && *x != 0.0)
            .map_or(def, |x| x.trunc().clamp(1.0, f64::from(u32::MAX)) as u32)
    };
    let opts = SearchOpts {
        plain_cost: clamp_u8(req.opts.plain_cost, defaults.plain_cost),
        swamp_cost: clamp_u8(req.opts.swamp_cost, defaults.swamp_cost),
        flee: req.opts.flee.unwrap_or(defaults.flee),
        max_ops: clamp_u32(req.opts.max_ops, defaults.max_ops),
        max_rooms: req
            .opts
            .max_rooms
            .filter(|x| x.is_finite() && *x != 0.0)
            .map_or(defaults.max_rooms, |x| x.trunc().clamp(1.0, 64.0) as usize),
        max_cost: clamp_u32(req.opts.max_cost, defaults.max_cost),
        heuristic_weight: req
            .opts
            .heuristic_weight
            .filter(|x| !x.is_nan() && *x != 0.0)
            .map_or(defaults.heuristic_weight, |x| x.clamp(1.0, 9.0)),
    };
    let Some(terrains) = scope
        .get_slot::<V8HostSlot>()
        .and_then(|s| s.active.as_ref())
        .map(|a| Arc::clone(&a.terrains))
    else {
        return Some(empty);
    };
    let aborted = Cell::new(false);
    let res = match search_checked(
        WorldPos::new(req.origin.room, origin_pos),
        &goals,
        &opts,
        &*terrains,
        |room_name| {
            if aborted.get() {
                return RoomDecision::Abort;
            }
            room_cb.map_or(RoomDecision::Default, |cb| {
                invoke_js_room_cb(scope, cb, room_name, &aborted)
            })
        },
    ) {
        Ok(res) => res,
        Err(SearchAbort::CallbackAborted) => return None,
        Err(SearchAbort::MissingTerrain(_)) => {
            if let Some(msg) = v8::String::new(scope, SearchAbort::MISSING_TERRAIN) {
                let err = v8::Exception::error(scope, msg);
                scope.throw_exception(err);
            }
            return None;
        }
    };
    Some(JsPathResp {
        path: res
            .path
            .into_iter()
            .map(|wp| JsPathStep { room: wp.room, x: wp.pos.x(), y: wp.pos.y() })
            .collect(),
        ops: res.ops,
        cost: res.cost,
        incomplete: res.incomplete,
    })
}

fn invoke_js_room_cb(
    scope: &v8::PinScope<'_, '_>,
    cb: v8::Local<'_, v8::Function>,
    room_name: RoomName,
    aborted: &Cell<bool>,
) -> RoomDecision<'static> {
    let Some(arg) = v8::String::new(scope, &room_name.to_string()) else {
        return RoomDecision::Default;
    };
    let undef = v8::undefined(scope);
    let Some(ret) = cb.call(scope, undef.into(), &[arg.into()]) else {
        aborted.set(true);
        return RoomDecision::Abort;
    };
    if ret.is_boolean() && !ret.boolean_value(scope) {
        return RoomDecision::Blocked;
    }
    let Ok(obj) = v8::Local::<v8::Object>::try_from(ret) else {
        return RoomDecision::Default;
    };
    let Some(bits_key) = v8::String::new(scope, "_bits") else {
        return RoomDecision::Default;
    };
    let Some(bits_val) = obj.get(scope, bits_key.into()) else {
        aborted.set(true);
        return RoomDecision::Abort;
    };
    let Ok(arr) = v8::Local::<v8::Uint8Array>::try_from(bits_val) else {
        return RoomDecision::Default;
    };
    let mut raw = [0u8; 2500];
    if arr.byte_length() != 2500 || arr.copy_contents(&mut raw) < 2500 {
        return RoomDecision::Default;
    }
    // Official Screeps CostMatrix stores `_bits` column-major (`x * 50 + y`); transpose to row-major.
    let mut cm = CostMatrix::new();
    for x in 0..50u8 {
        for y in 0..50u8 {
            let cost = raw[usize::from(x) * 50 + usize::from(y)];
            if cost != 0
                && let Some(pos) = Pos::new(x, y)
            {
                cm.set(pos, cost);
            }
        }
    }
    RoomDecision::Matrix(std::borrow::Cow::Owned(cm))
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
    let stats = scope.get_heap_statistics();
    let json = format!(
        r#"{{"total_heap_size":{},"total_heap_size_executable":{},"total_physical_size":{},"total_available_size":{},"used_heap_size":{},"heap_size_limit":{},"malloced_memory":{},"peak_malloced_memory":{},"does_zap_garbage":{},"external_memory":{},"externally_allocated_size":{}}}"#,
        stats.total_heap_size(),
        stats.total_heap_size_executable(),
        stats.total_physical_size(),
        stats.total_available_size(),
        stats.used_heap_size(),
        stats.heap_size_limit(),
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
    let text = args.get(0).to_rust_string_lossy(scope);
    let end_of_tick = args.get(1).boolean_value(scope);
    let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut()) else {
        rv.set_int32(i32::from(ErrorCode::Busy.as_i8()));
        return;
    };
    if text.encode_utf16().count() > RAW_MEMORY_MAX_BYTES {
        // Driver `saveUserMemory` rejects an oversized end-of-tick Memory, keeping the stored one.
        if end_of_tick {
            active.out.raw_memory = None;
        }
        rv.set_int32(i32::from(ErrorCode::InvalidArgs.as_i8()));
        return;
    }
    active.out.raw_memory = Some(text.into_bytes());
    rv.set_int32(0);
}

fn cb_get_room_terrain(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let encoded = room_str.parse::<RoomName>().ok().and_then(|rname| {
        let slot = scope.get_slot_mut::<V8HostSlot>()?;
        let active = slot.active.as_ref()?;
        let terrain = active.terrains.get(&rname)?;
        Some(terrain.to_screeps_str())
    });
    match encoded.and_then(|s| v8::String::new(scope, &s)) {
        Some(val) => rv.set(val.into()),
        None => rv.set_null(),
    }
}

fn cb_describe_exits(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let room_str = args.get(0).to_rust_string_lossy(scope);
    let exits_json = room_str.parse::<RoomName>().ok().and_then(|rname| {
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
        let terrain = active.terrains.get(&rname)?;
        let exits = compute_room_exits(rname, terrain);
        simd_json::to_string(&exits).ok()
    });
    match exits_json.and_then(|s| v8::String::new(scope, &s)) {
        Some(val) => rv.set(val.into()),
        None => rv.set_null(),
    }
}

/// Like driver mapgrid.js, only the room's own edge decides: the neighbour may be closed or absent.
fn compute_room_exits(room: RoomName, terrain: &Terrain) -> BTreeMap<&'static str, String> {
    let mut out = BTreeMap::new();
    // Driver mapgrid.js counts only plain edge tiles as exits; swamp ones do not link rooms.
    let has_open_edge = |fixed: u8, horizontal: bool| {
        (0..ROOM_SIZE).any(|i| {
            let pos = if horizontal { Pos::new(i, fixed) } else { Pos::new(fixed, i) };
            pos.is_some_and(|p| terrain.get(p) == TileTerrain::Plain)
        })
    };
    let candidates = [
        ("1", room.offset(0, -1), 0, true),
        ("3", room.offset(1, 0), ROOM_SIZE - 1, false),
        ("5", room.offset(0, 1), ROOM_SIZE - 1, true),
        ("7", room.offset(-1, 0), 0, false),
    ];
    for (dir_key, neighbor_opt, fixed, horiz) in candidates {
        if let Some(neighbor) = neighbor_opt
            && has_open_edge(fixed, horiz)
        {
            out.insert(dir_key, neighbor.to_string());
        }
    }
    out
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

fn cb_save_segments(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let mut raw = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let entries =
        simd_json::from_slice::<Vec<(String, Option<String>)>>(&mut raw).unwrap_or_default();
    let err = match validate_segments(entries) {
        Ok(segments) => {
            if let Some(active) = scope.get_slot_mut::<V8HostSlot>().and_then(|s| s.active.as_mut())
            {
                active.out.segments = segments;
            }
            String::new()
        }
        Err(msg) => msg,
    };
    if let Some(s) = v8::String::new(scope, &err) {
        rv.set(s.into());
    }
}

/// Driver runtime.js segment rules; the message becomes the tick-aborting throw.
fn validate_segments(
    entries: Vec<(String, Option<String>)>,
) -> Result<BTreeMap<u8, String>, String> {
    if entries.len() > MEMORY_SEGMENTS_PER_TICK {
        return Err("Cannot save more than 10 memory segments on the same tick".to_owned());
    }
    let mut out = BTreeMap::new();
    for (key, val) in entries {
        let id = js_parse_int(&key)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|&n| usize::from(n) < MEMORY_SEGMENT_COUNT)
            .ok_or_else(|| format!("\"{key}\" is not a valid memory segment ID"))?;
        let val = val.ok_or_else(|| format!("Memory segment #{key} is not a string"))?;
        if val.encode_utf16().count() > MEMORY_SEGMENT_MAX_LENGTH {
            return Err(format!("Memory segment #{key} has exceeded 100 KB length limit"));
        }
        out.insert(id, val);
    }
    Ok(out)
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
        if text.encode_utf16().count() > 100 * 1024 {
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
pub(crate) fn capped_error(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(MAX_ERROR_BYTES));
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
    push_capped_message(scope, args.get(0).to_rust_string_lossy(scope), false);
}

fn cb_console_result(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    push_capped_message(scope, args.get(0).to_rust_string_lossy(scope), true);
}

fn push_capped_message(scope: &mut v8::PinScope<'_, '_>, mut msg: String, is_result: bool) {
    let Some(slot) = scope.get_slot_mut::<V8HostSlot>() else {
        return;
    };
    let max_logs = slot.config.max_logs_per_tick;
    let max_bytes = slot.config.max_log_bytes;
    let Some(active) = slot.active.as_mut() else {
        return;
    };
    let dest = if is_result { &mut active.console_results } else { &mut active.out.logs };
    if dest.len() >= max_logs {
        return;
    }
    msg.truncate(msg.floor_char_boundary(max_bytes));
    dest.push(msg);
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
