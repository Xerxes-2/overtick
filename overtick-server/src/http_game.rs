use std::sync::atomic::AtomicUsize;

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use overtick_engine::{InvaderRole, InvaderSize};
use overtick_types::{
    GlobalIntent, MarketAction, ObjId, PowerClass, PowerCreepAccount, PowerCreepGlobalAction,
    PowerId, RoomName, UserId, constants::POWER_CREEP_MAX_LEVEL, power::power_level,
};
use serde::Deserialize;
use simd_json::{OwnedValue as Value, json, prelude::*};

use crate::{
    http::{
        Json, Query, extract_auth_user, js_truthy, parse_room_coordinate, parse_room_name,
        parse_uint,
    },
    http_extra::{api_user_power_creeps, js_to_number},
    runtime::{CodeTurn, Permit, ServerError, ServerState},
};

type ApiResult = Result<Value, ServerError>;

pub(crate) fn mount_game_routes(router: Router<ServerState>) -> Router<ServerState> {
    router
        .route("/api/leaderboard/list", get(api_leaderboard_list))
        .route("/api/leaderboard/find", get(api_leaderboard_find))
        .route("/api/leaderboard/seasons", get(api_leaderboard_seasons))
        .route("/api/game/power-creeps/list", get(api_user_power_creeps))
        .route("/api/game/power-creeps/create", post(api_pc_create))
        .route("/api/game/power-creeps/delete", post(api_pc_delete))
        .route("/api/game/power-creeps/cancel-delete", post(api_pc_cancel_delete))
        .route("/api/game/power-creeps/upgrade", post(api_pc_upgrade))
        .route("/api/game/power-creeps/rename", post(api_pc_rename))
        .route("/api/game/power-creeps/experimentation", post(api_pc_experimentation))
        .route("/api/game/set-notify-when-attacked", post(api_set_notify_when_attacked))
        .route("/api/game/add-global-intent", post(api_add_global_intent))
        .route("/api/game/create-invader", post(api_create_invader))
        .route("/api/game/remove-invader", post(api_remove_invader))
}

pub(crate) fn respond(result: ApiResult) -> (StatusCode, Json<Value>) {
    match result {
        Ok(mut body) => {
            let _ = body.insert("ok", 1);
            (StatusCode::OK, Json(body))
        }
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

pub(crate) fn authed(
    state: &ServerState,
    headers: &HeaderMap,
    f: impl FnOnce(UserId) -> ApiResult,
) -> (StatusCode, Json<Value>) {
    match extract_auth_user(state, headers) {
        Some(uid) => respond(f(uid)),
        None => (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))),
    }
}

pub(crate) async fn code_change(
    state: ServerState,
    headers: &HeaderMap,
    f: impl FnOnce(&ServerState, &CodeTurn) -> ApiResult + Send + 'static,
) -> (StatusCode, Json<Value>) {
    // Queued here, as the other threads run in no fixed order. Basic auth is checked on one before
    // this, so its requests may still swap.
    match extract_auth_user(&state, headers).map(|uid| state.queue_code_change(uid)) {
        Some(Ok(turn)) => respond_blocking(move || f(&state, &turn)).await,
        Some(Err(e)) => respond(Err(e)),
        None => (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))),
    }
}

pub(crate) async fn respond_blocking(
    work: impl FnOnce() -> ApiResult + Send + 'static,
) -> (StatusCode, Json<Value>) {
    respond(blocking(work).await.flatten())
}

/// Runs what computes long, or waits for a tick's bots or a save, off the one thread that serves
/// everyone.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ServerError> {
    // With its 256 threads all taken, compio would wait for one on the thread that serves everyone.
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    let running = Permit::up_to(128, &RUNNING).ok_or(reject("the server is busy, try again"))?;
    // A `JoinHandle` is not `Send`, which handlers have to be.
    let (tx, rx) = futures_channel::oneshot::channel();
    compio::runtime::spawn_blocking(move || {
        let _running = running;
        let _ = tx.send(work());
    })
    .detach();
    rx.await.map_err(|_| reject("internal error"))
}

const fn reject(msg: &'static str) -> ServerError {
    ServerError::Rejected(msg)
}

async fn api_leaderboard_list() -> Json<Value> {
    Json(json!({ "ok": 1, "list": [], "count": 0, "users": {} }))
}

#[derive(Deserialize)]
struct LeaderboardFindQuery {
    season: Option<String>,
}

async fn api_leaderboard_find(Query(q): Query<LeaderboardFindQuery>) -> Json<Value> {
    if q.season.is_some_and(|s| !s.is_empty()) {
        return Json(json!({ "error": "result not found" }));
    }
    Json(json!({ "ok": 1, "list": [] }))
}

async fn api_leaderboard_seasons() -> Json<Value> {
    Json(json!({
        "ok": 1,
        "seasons": [{ "_id": "empty1", "name": "—" }, { "_id": "empty2", "name": "—" }],
    }))
}

/// Official `calcFreePowerLevels`: GPL minus one level per creep plus each creep's level.
fn free_power_levels(power: u64, pcs: &[PowerCreepAccount]) -> i64 {
    let used: i64 = pcs.iter().map(|p| 1 + i64::from(p.level)).sum();
    i64::from(power_level(power)) - used
}

/// Official names are `("" + name).substring(0, 50)`.
fn power_creep_name(raw: Option<&Value>) -> String {
    let full = match raw {
        Some(Value::String(s)) => s.to_string(),
        Some(v) => crate::hub::js_display(Some(v)),
        None => "undefined".to_owned(),
    };
    let units: Vec<u16> = full.encode_utf16().take(50).collect();
    String::from_utf16_lossy(&units)
}

#[derive(Deserialize)]
struct PcIdReq {
    id: Option<Value>,
    name: Option<Value>,
    #[serde(rename = "className")]
    class_name: Option<String>,
    powers: Option<Value>,
}

fn pc_id(req: &PcIdReq) -> Option<ObjId> {
    req.id.as_ref().and_then(Value::as_str).and_then(|s| s.parse().ok())
}

fn owned_pc(
    state: &ServerState,
    uid: UserId,
    req: &PcIdReq,
) -> Result<PowerCreepAccount, ServerError> {
    let id = pc_id(req).ok_or(reject("invalid id"))?;
    state.user_power_creeps(uid).into_iter().find(|p| p.id == id).ok_or(reject("invalid id"))
}

async fn api_pc_create(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PcIdReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let pcs = state.user_power_creeps(uid);
        if free_power_levels(state.user_power(uid), &pcs) <= 0 {
            return Err(reject("not enough power level"));
        }
        if req.class_name.as_deref() != Some(PowerClass::Operator.screeps_name()) {
            return Err(reject("invalid class"));
        }
        let name = power_creep_name(req.name.as_ref());
        if pcs.iter().any(|p| p.name == name.as_str()) {
            return Err(reject("name already exists"));
        }
        let action =
            PowerCreepGlobalAction::Create { name: name.into(), class: PowerClass::Operator };
        state.queue_ui_global_intents(uid, vec![GlobalIntent::PowerCreep(action)])?;
        Ok(json!({}))
    })
}

async fn api_pc_delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PcIdReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let pc = owned_pc(&state, uid, &req)?;
        if pc.room.is_some() {
            return Err(reject("spawned"));
        }
        if pc.delete_time.is_some() {
            return Err(reject("already being deleted"));
        }
        let action = PowerCreepGlobalAction::Delete { id: pc.id };
        state.queue_ui_global_intents(uid, vec![GlobalIntent::PowerCreep(action)])?;
        Ok(json!({}))
    })
}

async fn api_pc_cancel_delete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PcIdReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let pc = owned_pc(&state, uid, &req)?;
        if pc.delete_time.is_none() {
            return Err(reject("not being deleted"));
        }
        let action = PowerCreepGlobalAction::CancelDelete { id: pc.id };
        state.queue_ui_global_intents(uid, vec![GlobalIntent::PowerCreep(action)])?;
        Ok(json!({}))
    })
}

async fn api_pc_rename(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PcIdReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let pc = owned_pc(&state, uid, &req)?;
        if pc.room.is_some() {
            return Err(reject("spawned"));
        }
        let name = power_creep_name(req.name.as_ref());
        if state.user_power_creeps(uid).iter().any(|p| p.name == name.as_str()) {
            return Err(reject("name already exists"));
        }
        let action = PowerCreepGlobalAction::Rename { id: pc.id, name: name.into() };
        state.queue_ui_global_intents(uid, vec![GlobalIntent::PowerCreep(action)])?;
        Ok(json!({}))
    })
}

async fn api_pc_experimentation(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    authed(&state, &headers, |_| Err(reject("no power resets")))
}

async fn api_pc_upgrade(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PcIdReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let pc = owned_pc(&state, uid, &req)?;
        let target = parse_target_powers(&pc, req.powers.as_ref())?;
        let new_level: u32 = target.iter().map(|&(_, l)| u32::from(l)).sum();
        if new_level > u32::from(POWER_CREEP_MAX_LEVEL) {
            return Err(reject("max level"));
        }
        let steps = upgrade_steps(&pc, &target).ok_or(reject("powers set is not valid"))?;
        let free = free_power_levels(state.user_power(uid), &state.user_power_creeps(uid));
        if free < i64::from(new_level) - i64::from(pc.level) {
            return Err(reject("not enough power level"));
        }
        let intents = steps
            .into_iter()
            .map(|power| {
                GlobalIntent::PowerCreep(PowerCreepGlobalAction::Upgrade { id: pc.id, power })
            })
            .collect();
        state.queue_ui_global_intents(uid, intents)?;
        Ok(json!({}))
    })
}

/// Validates official `upgrade` `powers` (`{powerId: level}`) and returns the target levels.
fn parse_target_powers(
    pc: &PowerCreepAccount,
    powers: Option<&Value>,
) -> Result<Vec<(PowerId, u8)>, ServerError> {
    let obj = powers.and_then(Value::as_object).ok_or(reject("invalid powers"))?;
    let mut target = Vec::with_capacity(obj.len());
    for (key, val) in obj {
        let invalid = |msg: &str| ServerError::RejectedOwned(format!("{msg} {key}"));
        let power = key
            .parse::<u16>()
            .ok()
            .and_then(PowerId::from_u16)
            .ok_or_else(|| invalid("invalid power"))?;
        if power.info().class != pc.class {
            return Err(invalid("invalid class for power"));
        }
        let level = val.cast_f64().ok_or_else(|| invalid("invalid value for power"))?;
        let current = pc.powers.get(&power).map_or(0, |s| s.level);
        if level < f64::from(current) {
            return Err(invalid("cannot downgrade power"));
        }
        if level > 5.0 || level.fract() != 0.0 {
            return Err(invalid("invalid max value for power"));
        }
        target.push((power, level as u8));
    }
    if let Some((p, _)) =
        pc.powers.iter().find(|(p, s)| target.iter().all(|&(t, _)| t != **p) && s.level > 0)
    {
        return Err(ServerError::RejectedOwned(format!("cannot downgrade power {}", p.as_u16())));
    }
    Ok(target)
}

/// Official `powersAreValid`: grows powers one level at a time, each step requiring the creep's
/// running level to meet `POWER_INFO[power].level`; the step order is replayed as upgrade intents.
fn upgrade_steps(pc: &PowerCreepAccount, target: &[(PowerId, u8)]) -> Option<Vec<PowerId>> {
    let mut levels: Vec<(PowerId, u8, u8)> =
        target.iter().map(|&(p, t)| (p, pc.powers.get(&p).map_or(0, |s| s.level), t)).collect();
    let goal: u32 = target.iter().map(|&(_, t)| u32::from(t)).sum();
    let mut total: u32 = levels.iter().map(|&(_, cur, _)| u32::from(cur)).sum();
    let mut steps = Vec::new();
    while total < goal {
        let next = levels.iter_mut().find(|(p, cur, t)| {
            *cur < *t && *cur < 5 && u32::from(p.info().level[usize::from(*cur)]) <= total
        })?;
        next.1 += 1;
        steps.push(next.0);
        total += 1;
    }
    Some(steps)
}

#[derive(Deserialize)]
struct NotifyReq {
    #[serde(rename = "_id")]
    id: Option<Value>,
}

async fn api_set_notify_when_attacked(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<NotifyReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let id = crate::hub::js_display(req.id.as_ref());
        let id = id.parse::<ObjId>().map_err(|_| reject("invalid id"))?;
        state.check_notify_target(uid, id)?;
        Ok(json!({}))
    })
}

#[derive(Deserialize)]
struct GlobalIntentReq {
    name: Option<String>,
    intent: Option<Value>,
}

async fn api_add_global_intent(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<GlobalIntentReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let intent = req
            .intent
            .as_ref()
            .filter(|i| i.as_object().is_some())
            .zip(req.name.as_deref())
            .and_then(|(i, name)| parse_global_intent(&state, name, i))
            .ok_or(reject("invalid params"))?;
        state.queue_ui_global_intents(uid, vec![intent])?;
        Ok(json!({}))
    })
}

fn field_id(i: &Value, key: &str) -> Option<ObjId> {
    i.get(key).and_then(Value::as_str).and_then(|s| s.parse().ok())
}

fn field_u32(i: &Value, key: &str) -> Option<u32> {
    i.get(key).and_then(parse_uint).and_then(|n| u32::try_from(n).ok())
}

/// Official `price` transform: credits in, millicredits out.
fn field_price(i: &Value, key: &str) -> Option<u64> {
    let milli = (js_to_number(i.get(key)?) * 1000.0).round();
    (milli > 0.0).then_some(milli as u64)
}

fn field_room(i: &Value, key: &str) -> Option<RoomName> {
    i.get(key).and_then(Value::as_str).and_then(|s| s.parse().ok())
}

fn field_enum<T: serde::de::DeserializeOwned>(i: &Value, key: &str) -> Option<T> {
    simd_json::serde::from_owned_value(i.get(key)?.clone()).ok()
}

/// Maps an official `users.intents` global entry (`market.js` / `power-creeps.js` intent
/// shapes; prices in credits) onto a typed `GlobalIntent`.
fn parse_global_intent(state: &ServerState, name: &str, i: &Value) -> Option<GlobalIntent> {
    let market = |a| Some(GlobalIntent::Market(a));
    let power = |a| Some(GlobalIntent::PowerCreep(a));
    match name {
        "createOrder" => market(MarketAction::CreateOrder {
            order_type: field_enum(i, "type")?,
            resource_type: field_enum(i, "resourceType")?,
            price_milli: field_price(i, "price")?,
            total_amount: field_u32(i, "totalAmount")?,
            room_name: field_room(i, "roomName"),
        }),
        "cancelOrder" => market(MarketAction::CancelOrder(field_id(i, "orderId")?)),
        "changeOrderPrice" => market(MarketAction::ChangeOrderPrice {
            order_id: field_id(i, "orderId")?,
            new_price_milli: field_price(i, "newPrice")?,
        }),
        "extendOrder" => market(MarketAction::ExtendOrder {
            order_id: field_id(i, "orderId")?,
            add_amount: field_u32(i, "addAmount")?,
        }),
        "deal" => market(MarketAction::Deal {
            order_id: field_id(i, "orderId")?,
            amount: field_u32(i, "amount")?,
            target_room: field_room(i, "targetRoomName"),
        }),
        _ => power(parse_power_global(state, name, i)?),
    }
}

fn parse_power_global(
    state: &ServerState,
    name: &str,
    i: &Value,
) -> Option<PowerCreepGlobalAction> {
    let pc_name = || i.get("name").and_then(Value::as_str).map(Into::into);
    Some(match name {
        "spawnPowerCreep" => {
            let power_spawn_id = field_id(i, "id")?;
            let room = state.object_room(power_spawn_id)?;
            PowerCreepGlobalAction::Spawn { name: pc_name()?, power_spawn_id, room }
        }
        "suicidePowerCreep" => PowerCreepGlobalAction::Suicide(field_id(i, "id")?),
        "deletePowerCreep" if i.get("cancel").is_some_and(|c| c.as_bool() == Some(true)) => {
            PowerCreepGlobalAction::CancelDelete { id: field_id(i, "id")? }
        }
        "deletePowerCreep" => PowerCreepGlobalAction::Delete { id: field_id(i, "id")? },
        "upgradePowerCreep" => PowerCreepGlobalAction::Upgrade {
            id: field_id(i, "id")?,
            power: i
                .get("power")
                .and_then(parse_uint)
                .and_then(|p| u16::try_from(p).ok())
                .and_then(PowerId::from_u16)?,
        },
        "createPowerCreep" => {
            PowerCreepGlobalAction::Create { name: pc_name()?, class: field_enum(i, "className")? }
        }
        "renamePowerCreep" => {
            PowerCreepGlobalAction::Rename { id: field_id(i, "id")?, name: pc_name()? }
        }
        _ => return None,
    })
}

#[derive(Deserialize)]
struct CreateInvaderReq {
    room: Option<Value>,
    x: Option<Value>,
    y: Option<Value>,
    size: Option<Value>,
    #[serde(rename = "type")]
    kind: Option<Value>,
    boosted: Option<Value>,
}

fn parse_invader_req(
    req: &CreateInvaderReq,
) -> Option<(RoomName, overtick_types::Pos, InvaderRole, InvaderSize, bool)> {
    let pos = overtick_types::Pos::new(
        parse_room_coordinate(req.x.as_ref())?,
        parse_room_coordinate(req.y.as_ref())?,
    )?;
    let size = match req.size.as_ref()?.as_str()? {
        "small" => InvaderSize::Small,
        "big" => InvaderSize::Big,
        _ => return None,
    };
    let role = match req.kind.as_ref()?.as_str()? {
        "Healer" => InvaderRole::Healer,
        "Ranged" => InvaderRole::Ranged,
        "Melee" => InvaderRole::Melee,
        _ => return None,
    };
    let room = parse_room_name(req.room.as_ref()?.as_str())?;
    let boosted = js_truthy(req.boosted.as_ref());
    Some((room, pos, role, size, boosted))
}

async fn api_create_invader(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<CreateInvaderReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let (room, pos, role, size, boosted) =
            parse_invader_req(&req).ok_or(reject("invalid params"))?;
        let id = state.create_invader(uid, room, pos, role, size, boosted)?;
        Ok(json!({ "_id": id.to_string() }))
    })
}

#[derive(Deserialize)]
struct RemoveInvaderReq {
    #[serde(rename = "_id")]
    id: Option<String>,
}

async fn api_remove_invader(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<RemoveInvaderReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        let id = req.id.and_then(|s| s.parse::<ObjId>().ok()).ok_or(reject("invalid object"))?;
        state.remove_invader(uid, id)?;
        Ok(json!({}))
    })
}
