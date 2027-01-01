use std::collections::BTreeMap;

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use overtick_engine::World;
use overtick_types::{
    Color, ControllerAction, CreepAction, ErrorCode, Intent, MarketHistoryEntry, ObjId, Pos,
    PowerCreepAccount, ResourceType, RoomAction, RoomName, StructureData, StructureType, UserId,
    constants::{MARKET_DAY_TICKS, SYSTEM_USERNAME},
};
use serde::Deserialize;
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};

use crate::{
    diff::{format_user_id, parse_user_id},
    http::{
        Json, Query, best_first, build_room_status_doc, extract_auth_user, iso_date, js_truthy,
        optional_name, parse_interior_pos, parse_room_name, tick_to_epoch_ms,
    },
    http_game::{authed, respond_blocking},
    http_tokens::is_plain_http,
    runtime::{ServerError, ServerState},
    steam::{REJECTED, is_ticket, verify_ticket},
};

pub(crate) fn mount_extra_routes(router: Router<ServerState>) -> Router<ServerState> {
    router
        .route("/api/auth/query-token", get(api_auth_query_token))
        .route("/api/auth/steam-ticket", post(api_auth_steam_ticket))
        .route("/api/register/check-username", get(api_check_username))
        .route("/api/register/check-email", get(api_check_email))
        .route("/api/user/email", post(api_set_email))
        .route("/api/register/set-username", post(api_set_username))
        .route("/api/game/tick", get(api_game_tick))
        .route("/api/game/rooms-status", post(api_rooms_status))
        .route("/api/game/create-construction", post(api_create_construction))
        .route("/api/game/add-object-intent", post(api_add_object_intent))
        .route("/api/game/check-unique-object-name", post(api_check_unique_object_name))
        .route("/api/game/gen-unique-object-name", post(api_gen_unique_object_name))
        .route("/api/game/check-unique-flag-name", post(api_check_unique_flag_name))
        .route("/api/game/gen-unique-flag-name", post(api_gen_unique_flag_name))
        .route("/api/game/room-decorations", get(api_room_decorations))
        .route("/api/game/user-power-creeps", get(api_user_power_creeps))
        .route("/api/game/create-flag", post(api_create_flag))
        .route("/api/game/remove-flag", post(api_remove_flag))
        .route("/api/game/change-flag-color", post(api_change_flag_color))
        .route("/api/game/market/stats", get(api_market_stats))
        .route("/api/game/shards/info", get(api_shards_info))
        .route("/api/game/shards/tick", get(api_game_tick))
        .route("/api/user/messages/unread-count", get(api_unread_count))
        .route("/api/user/messages/index", get(api_messages_index))
        .route("/api/user/messages/list", get(api_messages_list))
        .route("/api/user/messages/send", post(api_messages_send))
        .route("/api/user/messages/mark-read", post(api_messages_mark_read))
        .route("/api/user/respawn-prohibited-rooms", get(api_respawn_prohibited))
        .route("/api/user/overview", get(api_user_overview))
        .route("/api/user/stats", get(api_user_stats))
        .route("/api/user/find", get(api_user_find))
        .route("/api/user/name", get(api_user_name))
        .route("/api/user/money-history", get(api_money_history))
        .route("/api/user/badge", post(api_set_badge))
        .route("/api/user/badge-svg", get(api_badge_svg))
        .route("/api/user/notify-prefs", post(api_set_notify_prefs))
        .route("/api/user/tutorial-done", post(api_ok_authed))
        // Steam profiles are never shown, so there is nothing to hide.
        .route("/api/user/set-steam-visible", post(api_ok_authed))
        .route("/room-history", get(api_room_history_query))
        .route("/room-history/{room}/{tick}", get(api_room_history))
        .route("/room-history/{shard}/{room}/{tick}", get(api_room_history_shard))
}

async fn api_auth_query_token(
    headers: HeaderMap,
    State(state): State<ServerState>,
) -> impl IntoResponse {
    let Some(token) = headers.get("x-token").and_then(|v| v.to_str().ok()) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let Some(uid) = state.authenticate(token) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": 1,
            "token": {
                "_id": token,
                "user": format_user_id(uid),
                "token": token,
                "active": true,
            }
        })),
    )
}

#[derive(Deserialize)]
struct SteamTicketReq {
    ticket: Option<String>,
    #[serde(rename = "useNativeAuth")]
    use_native_auth: Option<bool>,
}

async fn api_auth_steam_ticket(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SteamTicketReq>,
) -> Json<Value> {
    let config = state.config().steam.clone().filter(|_| req.use_native_auth != Some(true));
    let Some(config) = config else {
        return Json(json!({ "error": "authentication method is not supported" }));
    };
    let ticket = req.ticket.unwrap_or_default().to_ascii_lowercase();
    let claim = if is_ticket(&ticket) { state.claim_ticket(&ticket) } else { None };
    let Some(mut claim) = claim else {
        return Json(json!({ "error": REJECTED }));
    };
    let steam_id = match verify_ticket(config, ticket).await {
        Ok(id) => id,
        Err(e) => return Json(json!({ "error": e })),
    };
    claim.is_spent = true;
    let is_plain_http = is_plain_http(&headers);
    let (_, body) = respond_blocking(move || {
        let token = state.signin_with_steam(steam_id, is_plain_http)?;
        Ok(json!({ "token": token, "steamid": steam_id.to_string() }))
    })
    .await;
    body
}

#[derive(Deserialize)]
struct UsernameQuery {
    username: Option<String>,
}

async fn api_check_username(
    State(state): State<ServerState>,
    Query(q): Query<UsernameQuery>,
) -> impl IntoResponse {
    let Some(name) = q.username.filter(|n| !n.is_empty()) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid username" })));
    };
    let exists = state
        .with_world(|w| w.users.values().any(|u| u.username.eq_ignore_ascii_case(&name)))
        .unwrap_or(false);
    if exists {
        (StatusCode::OK, Json(json!({ "error": "exists" })))
    } else {
        (StatusCode::OK, Json(json!({ "ok": 1 })))
    }
}

#[derive(Deserialize)]
struct EmailQuery {
    email: Option<String>,
}

async fn api_check_email(
    State(state): State<ServerState>,
    Query(q): Query<EmailQuery>,
) -> Json<Value> {
    if q.email.as_deref().is_some_and(|e| state.email_exists(e)) {
        Json(json!({ "error": "exists" }))
    } else {
        Json(json!({ "ok": 1 }))
    }
}

async fn api_game_tick(State(state): State<ServerState>) -> Json<Value> {
    Json(json!({ "ok": 1, "tick": state.last_tick_duration_ms() }))
}

#[derive(Deserialize)]
struct RoomsStatusReq {
    rooms: Vec<String>,
}

async fn api_rooms_status(
    State(state): State<ServerState>,
    Json(req): Json<RoomsStatusReq>,
) -> Json<Value> {
    let tick_ms = state.last_tick_duration_ms();
    let out = state
        .with_world(|world| {
            let mut out = Map::new();
            for rstr in req.rooms.iter().take(500) {
                if let Ok(rn) = rstr.parse::<RoomName>()
                    && world.rooms.contains_key(&rn)
                {
                    let entry =
                        build_room_status_doc(world.room_status_of(rn), world.time, tick_ms);
                    out.insert(rstr.clone(), entry);
                }
            }
            out
        })
        .unwrap_or_default();
    Json(json!({ "ok": 1, "rooms": out }))
}

#[derive(Deserialize)]
struct CreateConstructionReq {
    room: Option<Value>,
    x: Option<Value>,
    y: Option<Value>,
    #[serde(rename = "structureType")]
    structure_type: Option<Value>,
    name: Option<Value>,
}

async fn api_create_construction(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<CreateConstructionReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let pos = parse_interior_pos(req.x.as_ref(), req.y.as_ref());
    let st = req
        .structure_type
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|st| simd_json::serde::from_owned_value::<StructureType>(json!(st)).ok())
        .filter(|st| st.is_constructible());
    let (Some(pos), Some(st), Ok(name)) = (pos, st, optional_name(req.name.as_ref(), 50)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    if st == StructureType::Spawn && name.is_none() {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    }
    let Some(room) = parse_room_name(req.room.as_ref().and_then(Value::as_str)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    let name = name.map(Into::into);
    let intent = Intent::Room(RoomAction::CreateConstructionSite { pos, structure_type: st, name });
    match state.queue_ui_intent(uid, room, intent) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        // The game compares the text.
        Err(ServerError::InvalidIntent(ErrorCode::Full)) => {
            (StatusCode::OK, Json(json!({ "error": "too many" })))
        }
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct AddObjectIntentReq {
    room: Option<Value>,
    #[serde(rename = "_id")]
    object_id: Option<Value>,
    name: Option<Value>,
    #[serde(default)]
    intent: Value,
}

/// Official `MANUAL_OBJECT_INTENTS`: the manual actions the client UI exposes.
const MANUAL_OBJECT_INTENTS: [&str; 6] = [
    "removeConstructionSite",
    "destroyStructure",
    "unclaim",
    "activateSafeMode",
    "setPublic",
    "suicide",
];

async fn api_add_object_intent(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<AddObjectIntentReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let name =
        req.name.as_ref().and_then(Value::as_str).filter(|n| MANUAL_OBJECT_INTENTS.contains(n));
    let object_id = req.object_id.as_ref().and_then(Value::as_str).filter(|id| {
        *id == "room" || (!id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
    });
    let (Some(name), Some(object_id)) = (name, object_id) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    let Some(room) = parse_room_name(req.room.as_ref().and_then(Value::as_str)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    // Official sanitizes away what it can't apply and still answers `ok`.
    for intent in parse_ui_object_intents(object_id, name, &req.intent) {
        if let Err(e) = state.queue_ui_intent(uid, room, intent) {
            return (StatusCode::OK, Json(json!({ "error": e.to_string() })));
        }
    }
    (StatusCode::OK, Json(json!({ "ok": 1 })))
}

fn parse_ui_object_intents(object_id: &str, name: &str, data: &Value) -> Vec<Intent> {
    if object_id == "room" {
        // Room intents arrive as `[{ id, ... }]`, older callers send one `{ id, ... }`.
        let items: Vec<&Value> = data.as_array().map_or_else(|| vec![data], |a| a.iter().collect());
        return items.into_iter().filter_map(|item| parse_ui_room_intent(name, item)).collect();
    }
    let Ok(id) = object_id.parse::<ObjId>() else {
        return Vec::new();
    };
    let intent = match name {
        "destroyStructure" => Intent::Room(RoomAction::DestroyStructure(id)),
        "removeConstructionSite" => Intent::Room(RoomAction::RemoveConstructionSite(id)),
        "suicide" => Intent::Creep { actor: id, action: CreepAction::Suicide },
        "setPublic" => {
            let is_public = data.get("isPublic").and_then(Value::as_bool).unwrap_or(false);
            Intent::SetPublic { actor: id, is_public }
        }
        "activateSafeMode" => {
            Intent::Controller { actor: id, action: ControllerAction::ActivateSafeMode }
        }
        "unclaim" => Intent::Controller { actor: id, action: ControllerAction::Unclaim },
        _ => return Vec::new(),
    };
    vec![intent]
}

fn parse_ui_room_intent(name: &str, data: &Value) -> Option<Intent> {
    let id = data.get("id").and_then(Value::as_str)?.parse::<ObjId>().ok()?;
    match name {
        "destroyStructure" => Some(Intent::Room(RoomAction::DestroyStructure(id))),
        "removeConstructionSite" => Some(Intent::Room(RoomAction::RemoveConstructionSite(id))),
        _ => None,
    }
}

fn user_spawn_name_taken(world: &overtick_engine::World, uid: UserId, target: &str) -> bool {
    world.rooms.values().any(|r| {
        r.structures.iter().any(|s| {
            s.owner == Some(uid)
                && matches!(&s.data, StructureData::Spawn { name, .. } if name == target)
        }) || r.sites.iter().any(|si| {
            si.owner == uid
                && si.structure_type == StructureType::Spawn
                && si.name.as_deref() == Some(target)
        })
    })
}

#[derive(Deserialize)]
struct UniqueNameReq {
    #[serde(rename = "type")]
    kind: String,
    name: String,
}

async fn api_check_unique_object_name(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<UniqueNameReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if req.kind != "spawn" {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    }
    let exists =
        state.with_world(|world| user_spawn_name_taken(world, uid, &req.name)).unwrap_or(false);
    if exists {
        (StatusCode::OK, Json(json!({ "error": "name exists" })))
    } else {
        (StatusCode::OK, Json(json!({ "ok": 1 })))
    }
}

#[derive(Deserialize)]
struct GenNameReq {
    #[serde(rename = "type")]
    kind: String,
}

async fn api_gen_unique_object_name(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<GenNameReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let prefix = if req.kind == "flag" { "Flag" } else { "Spawn" };
    let candidate = state
        .with_world(|world| {
            let mut n = 1u32;
            loop {
                let candidate = format!("{prefix}{n}");
                let taken = if req.kind == "flag" {
                    world.flags.contains_key(&(uid, candidate.as_str().into()))
                } else {
                    user_spawn_name_taken(world, uid, &candidate)
                };
                if !taken {
                    return candidate;
                }
                n += 1;
            }
        })
        .unwrap_or_else(|| format!("{prefix}1"));
    (StatusCode::OK, Json(json!({ "ok": 1, "name": candidate })))
}

#[derive(Deserialize)]
struct CheckFlagNameReq {
    name: String,
}

async fn api_check_unique_flag_name(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<CheckFlagNameReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let exists = state
        .with_world(|world| world.flags.contains_key(&(uid, req.name.as_str().into())))
        .unwrap_or(false);
    if exists {
        (StatusCode::OK, Json(json!({ "error": "name exists" })))
    } else {
        (StatusCode::OK, Json(json!({ "ok": 1 })))
    }
}

async fn api_gen_unique_flag_name(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let candidate = state
        .with_world(|world| {
            let mut n = 1u32;
            loop {
                let candidate = format!("Flag{n}");
                if !world.flags.contains_key(&(uid, candidate.as_str().into())) {
                    return candidate;
                }
                n += 1;
            }
        })
        .unwrap_or_else(|| "Flag1".to_owned());
    (StatusCode::OK, Json(json!({ "ok": 1, "name": candidate })))
}

async fn api_room_decorations() -> Json<Value> {
    Json(json!({ "ok": 1, "decorations": [] }))
}

pub(crate) async fn api_user_power_creeps(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let tick_ms = state.last_tick_duration_ms();
    let list: Vec<Value> = state
        .with_world(|w| {
            w.power_creeps
                .values()
                .filter(|pc| pc.owner == uid)
                .map(|pc| {
                    let mut powers = Map::new();
                    for (&pid, st) in &pc.powers {
                        powers.insert(
                            (pid as u16).to_string(),
                            json!({ "level": st.level, "cooldownTime": st.cooldown_time }),
                        );
                    }
                    let mut doc = json!({
                        "_id": pc.id.to_string(),
                        "name": pc.name.as_str(),
                        "className": "operator",
                        "user": format_user_id(pc.owner),
                        "level": pc.level,
                        "hitsMax": pc.hits_max,
                        "storeCapacity": pc.store_capacity,
                        "powers": Value::from(powers),
                        "shard": pc.room.map(|_| "shard0"),
                    });
                    if let Some(cd) = pc.spawn_cooldown_time {
                        let _ =
                            doc.insert("spawnCooldownTime", tick_to_epoch_ms(cd, w.time, tick_ms));
                    }
                    if let Some(dt) = pc.delete_time {
                        let _ = doc.insert("deleteTime", tick_to_epoch_ms(dt, w.time, tick_ms));
                    }
                    merge_live_power_creep(w, pc, &mut doc);
                    doc
                })
                .collect()
        })
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": 1, "list": list })))
}

/// Official `power-creeps/list` `Object.assign`s the spawned room object over the account doc.
fn merge_live_power_creep(w: &overtick_engine::World, pc: &PowerCreepAccount, doc: &mut Value) {
    let Some(room) = pc.room.and_then(|r| w.rooms.get(&r)) else {
        return;
    };
    let Some(Value::Object(live)) =
        crate::diff::serialize_room_objects(room).remove(&pc.id.to_string())
    else {
        return;
    };
    for (k, v) in *live {
        let _ = doc.insert(k, v);
    }
}

#[derive(Deserialize)]
struct CreateFlagReq {
    room: Option<Value>,
    x: Option<Value>,
    y: Option<Value>,
    name: Option<Value>,
    color: Option<Value>,
    #[serde(rename = "secondaryColor")]
    secondary_color: Option<Value>,
}

/// Official `_.isNumber(v) && v >= 0 && v <= 49`; a fractional coordinate has no tile here.
fn flag_coord(raw: Option<&Value>) -> Option<u8> {
    let v = raw.filter(|v| v.as_str().is_none() && v.as_bool().is_none())?.cast_f64()?;
    ((0.0..=49.0).contains(&v) && v.fract() == 0.0).then_some(v as u8)
}

fn flag_color(raw: Option<&Value>) -> Option<Color> {
    flag_coord(raw).and_then(Color::from_u8)
}

async fn api_create_flag(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<CreateFlagReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let name = req.name.as_ref().and_then(Value::as_str).filter(|n| n.encode_utf16().count() <= 60);
    let (Some(pos), Some(name_str), Some(c1), Some(c2)) = (
        flag_coord(req.x.as_ref())
            .zip(flag_coord(req.y.as_ref()))
            .and_then(|(x, y)| Pos::new(x, y)),
        name,
        flag_color(req.color.as_ref()),
        flag_color(req.secondary_color.as_ref()),
    ) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    let Some(room) = parse_room_name(req.room.as_ref().and_then(Value::as_str)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    match state.create_flag_direct(uid, room, pos, name_str, c1, c2) {
        Ok(name) => (StatusCode::OK, Json(json!({ "ok": 1, "result": { "name": name } }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct RemoveFlagReq {
    name: String,
}

async fn api_remove_flag(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<RemoveFlagReq>,
) -> impl IntoResponse {
    authed(&state, &headers, |uid| {
        state.remove_flag_direct(uid, &req.name)?;
        Ok(json!({}))
    })
}

#[derive(Deserialize)]
struct ChangeFlagColorReq {
    name: String,
    color: Option<Value>,
    #[serde(rename = "secondaryColor")]
    secondary_color: Option<Value>,
}

async fn api_change_flag_color(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<ChangeFlagColorReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let (Some(c1), Some(c2)) = (
        flag_color(req.color.as_ref()),
        flag_color(req.secondary_color.as_ref().or(req.color.as_ref())),
    ) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    match state.change_flag_color_direct(uid, &req.name, c1, c2) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct MarketStatsQuery {
    #[serde(rename = "resourceType")]
    resource_type: Option<String>,
}

async fn api_market_stats(
    State(state): State<ServerState>,
    Query(q): Query<MarketStatsQuery>,
) -> Json<Value> {
    let tick_ms = state.tick_interval().as_millis() as u64;
    let wanted = |h: &&MarketHistoryEntry| {
        let is_wanted =
            |name| simd_json::serde::to_owned_value(h.resource_type).is_ok_and(|r| r == name);
        q.resource_type.as_deref().is_none_or(is_wanted)
    };
    let stats =
        state.with_world(|w| market_days(w.market_history.iter().filter(wanted), w.time, tick_ms));
    Json(json!({ "ok": 1, "stats": stats.unwrap_or_default() }))
}

/// Newest first, which is the order the game shows. The engine writes `day-0012`, in days of 3 s a
/// tick, of which faster servers have several in one.
fn market_days<'a>(
    history: impl Iterator<Item = &'a MarketHistoryEntry>,
    now: u32,
    tick_ms: u64,
) -> Vec<Value> {
    let mut days: BTreeMap<(String, ResourceType), (u32, f64, f64, f64)> = BTreeMap::new();
    for h in history {
        let number = h.date.strip_prefix("day-").and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        let start = tick_to_epoch_ms(number.saturating_mul(MARKET_DAY_TICKS), now, tick_ms);
        let date = iso_date(start).chars().take_while(|&c| c != 'T').collect();
        let (volume, price) = (h.volume as f64, h.avg_price_milli as f64);
        let square = (h.stddev_price_milli as f64).powi(2) + price.powi(2);
        let day = days.entry((date, h.resource_type)).or_default();
        day.0 += h.transactions;
        day.1 += volume;
        day.2 += volume * price;
        day.3 += volume * square;
    }
    let to_json = |((date, resource), (transactions, volume, sum, squares))| {
        let price: f64 = sum / f64::max(volume, 1.0);
        let deviation = f64::max(squares / f64::max(volume, 1.0) - price * price, 0.0).sqrt();
        json!({
            "_id": format!("{resource:?}_{date}"),
            "resourceType": resource,
            "date": date,
            "transactions": transactions,
            "volume": volume as u64,
            "avgPrice": price.round() / 1000.0,
            "stddevPrice": deviation.round() / 1000.0,
        })
    };
    days.into_iter().rev().map(to_json).collect()
}

async fn api_shards_info(State(state): State<ServerState>) -> Json<Value> {
    let tick_ms = state.last_tick_duration_ms();
    let (rooms, users) = state
        .with_world(|w| {
            let players = w.users.keys().filter(|id| !id.is_npc()).count();
            (w.rooms.len(), players)
        })
        .unwrap_or((0, 0));
    Json(json!({
        "ok": 1,
        "shards": [{
            "name": "shard0",
            "lastTicks": [tick_ms],
            "cpuLimit": state.config().v8_sandbox.cpu_limit,
            "rooms": rooms,
            "users": users,
            "tick": tick_ms,
        }]
    }))
}

async fn api_unread_count(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    (StatusCode::OK, Json(json!({ "ok": 1, "count": state.unread_message_count(uid) })))
}

async fn api_respawn_prohibited(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if extract_auth_user(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    }
    (StatusCode::OK, Json(json!({ "ok": 1, "rooms": [] })))
}

async fn api_user_overview(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let world = state.world();
    let owned = world
        .rooms
        .values()
        .filter(|r| r.controller().is_some_and(|c| c.owner == Some(uid)))
        .map(|r| r.name);
    let rooms = best_first(&world, owned.collect());
    (
        StatusCode::OK,
        Json(json!({
            "ok": 1,
            "rooms": rooms,
            "stats": {},
            "statsMax": {},
            "totals": {},
            "shards": {
                "shard0": {
                    "rooms": rooms,
                    "stats": {},
                    "statsMax": {},
                    "totals": {},
                }
            }
        })),
    )
}

async fn api_user_stats() -> Json<Value> {
    Json(json!({ "ok": 1, "stats": {} }))
}

#[derive(Deserialize)]
struct FindUserQuery {
    id: Option<String>,
    username: Option<String>,
}

fn user_id_by_name(world: &World, name: &str) -> Option<UserId> {
    let name = name.trim();
    let player = || world.users.values().find(|u| u.username.eq_ignore_ascii_case(name));
    UserId::npc_by_username(name).or_else(|| player().map(|u| u.id))
}

async fn api_user_find(
    State(state): State<ServerState>,
    Query(q): Query<FindUserQuery>,
) -> impl IntoResponse {
    let found = state
        .with_world(|world| {
            let uid = if let Some(id_str) = q.id.as_deref() {
                parse_user_id(id_str)
            } else if let Some(uname) = q.username.as_deref() {
                user_id_by_name(world, uname)
            } else {
                None
            }?;
            if let Some(u) = world.users.get(&uid) {
                return Some(json!({
                    "_id": format_user_id(u.id),
                    "username": u.username,
                    "gcl": u.gcl,
                    "power": u.power,
                    "badge": state.user_badge(u.id),
                }));
            }
            if let Some(name) = uid.npc_username() {
                return Some(json!({
                    "_id": format_user_id(uid),
                    "username": name,
                    "gcl": 0,
                    "power": 0,
                    "badge": state.user_badge(uid),
                }));
            }
            None
        })
        .flatten();
    match found {
        Some(user_json) => (StatusCode::OK, Json(json!({ "ok": 1, "user": user_json }))),
        None => (StatusCode::OK, Json(json!({ "error": "user not found" }))),
    }
}

async fn api_user_name(State(state): State<ServerState>, headers: HeaderMap) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let world = state.world();
    match world.users.get(&uid) {
        Some(u) => (StatusCode::OK, Json(json!({ "ok": 1, "username": u.username }))),
        None => (StatusCode::OK, Json(json!({ "error": "user not found" }))),
    }
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<String>,
}

/// JS `parseInt(s) || 0` for a non-negative page index.
pub(crate) fn parse_page(raw: Option<&str>) -> usize {
    let s = raw.unwrap_or("").trim_start();
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s[..end].parse().unwrap_or(0)
}

/// Official `users.money` row for a market deal; `balance` is the user's balance after it.
fn money_row(
    t: &overtick_types::MarketTransaction,
    uid: UserId,
    balance_milli: i128,
    change_milli: i128,
    date_ms: u64,
) -> Value {
    let price = t.order_price_milli.unwrap_or(0) as f64 / 1000.0;
    json!({
        "date": iso_date(date_ms),
        "tick": t.time,
        "user": format_user_id(uid),
        "type": if change_milli >= 0 { "market.sell" } else { "market.buy" },
        "balance": balance_milli as f64 / 1000.0,
        "change": change_milli as f64 / 1000.0,
        "market": {
            "resourceType": t.resource_type,
            "roomName": t.from.map(|r| r.to_string()),
            "targetRoomName": t.to.map(|r| r.to_string()),
            "price": price,
            "amount": t.amount,
        }
    })
}

async fn api_money_history(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let page = parse_page(q.page.as_deref());
    let page_size = 20usize;
    let tick_ms = state.last_tick_duration_ms();
    let (list, has_more) = state
        .with_world(|w| {
            let start = page.saturating_mul(page_size);
            // Walk deals newest-first, rewinding the current balance to get each row's balance.
            let mut balance = w.users.get(&uid).map_or(0, |u| i128::from(u.credits_milli));
            let mut rows = Vec::new();
            for t in <[_]>::iter(&w.transactions).rev().filter(|t| t.order_id.is_some()) {
                let price = i128::from(t.order_price_milli.unwrap_or(0));
                let change = match (t.sender == Some(uid), t.recipient == Some(uid)) {
                    (true, false) => price * i128::from(t.amount),
                    (false, true) => -price * i128::from(t.amount),
                    _ => continue,
                };
                if rows.len() > start + page_size {
                    break;
                }
                let date = tick_to_epoch_ms(t.time, w.time, tick_ms);
                rows.push(money_row(t, uid, balance, change, date));
                balance -= change;
            }
            let has_more = rows.len() > start + page_size;
            let items: Vec<Value> = rows.into_iter().skip(start).take(page_size).collect();
            (items, has_more)
        })
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": 1, "page": page, "list": list, "hasMore": has_more })))
}

#[derive(Deserialize)]
struct SetUsernameReq {
    username: String,
    email: Option<String>,
}

/// Official `set-username` only names accounts created without one (Steam sign-ups).
fn check_set_username(req: &SetUsernameReq, has_username: bool) -> Result<(), &'static str> {
    if req.email.as_deref().is_some_and(|e| !is_valid_email(e)) {
        return Err("invalid email");
    }
    if has_username {
        return Err("username already set");
    }
    if is_valid_username(&req.username) { Ok(()) } else { Err("invalid username") }
}

/// Official `/^[a-zA-Z0-9_-]{3,}$/`, excluding the built-in system accounts.
pub(crate) fn is_valid_username(name: &str) -> bool {
    name.len() >= 3
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !["Invader", "Source Keeper", SYSTEM_USERNAME]
            .iter()
            .any(|r| r.eq_ignore_ascii_case(name))
}

/// Official `/^[\w\d-\.\+&]+\@[\w\d\-\.&]+\.[\w\d\-\.&]{2,}$/`.
pub(crate) fn is_valid_email(email: &str) -> bool {
    let word = |b: u8, extra: &[u8]| b.is_ascii_alphanumeric() || b == b'_' || extra.contains(&b);
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !local.is_empty()
        && local.bytes().all(|b| word(b, b"-.+&"))
        && !host.is_empty()
        && host.bytes().all(|b| word(b, b"-.&"))
        && tld.len() >= 2
        && tld.bytes().all(|b| word(b, b"-.&"))
}

async fn api_set_username(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SetUsernameReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let has_username = state
        .with_world(|w| w.users.get(&uid).is_some_and(|u| !u.username.is_empty()))
        .unwrap_or(true);
    if let Err(e) = check_set_username(&req, has_username) {
        return (StatusCode::OK, Json(json!({ "error": e })));
    }
    respond_blocking(move || {
        state.rename_user(uid, &req.username, req.email.as_deref())?;
        Ok(json!({}))
    })
    .await
}

#[derive(Deserialize)]
struct SetEmailReq {
    email: String,
}

async fn api_set_email(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SetEmailReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if !is_valid_email(&req.email) {
        return (StatusCode::OK, Json(json!({ "error": "invalid email" })));
    }
    respond_blocking(move || {
        state.set_user_email(uid, &req.email)?;
        Ok(json!({}))
    })
    .await
}

#[derive(Deserialize)]
struct SetBadgeReq {
    badge: Value,
}

async fn api_set_badge(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SetBadgeReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    match normalize_badge(&req.badge) {
        Some(badge) => {
            state.set_user_badge(uid, badge);
            (StatusCode::OK, Json(json!({ "ok": 1 })))
        }
        None => (StatusCode::OK, Json(json!({ "error": "invalid params" }))),
    }
}

/// JS unary `+value` for the scalar JSON types (`NaN` for objects and unparsable strings).
pub(crate) fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Static(simd_json::StaticNode::Null) => 0.0,
        Value::Static(simd_json::StaticNode::Bool(b)) => f64::from(u8::from(*b)),
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        other => other.cast_f64().unwrap_or(f64::NAN),
    }
}

/// Official `POST /api/user/badge` validation (`user.js`); custom (non-numeric) badge types are
/// only accepted when absent because no account carries a `customBadge`.
fn normalize_badge(badge: &Value) -> Option<Value> {
    badge.as_object()?;
    let param =
        js_to_number(badge.get("param").unwrap_or(&Value::Static(simd_json::StaticNode::Null)));
    if badge.get("param").is_none() || param.is_nan() || !(-100.0..=100.0).contains(&param) {
        return None;
    }
    let is_color = |k: &str| {
        badge.get(k).and_then(Value::as_str).is_some_and(|c| {
            c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
        })
    };
    if !["color1", "color2", "color3"].into_iter().all(is_color) {
        return None;
    }
    let ty = badge.get("type");
    match ty.filter(|t| TypedScalarValue::is_number(*t)).and_then(ValueAsScalar::cast_f64) {
        Some(t) if !(1.0..=24.0).contains(&t) => return None,
        None if ty.is_some() => return None,
        _ => {}
    }
    let mut out = json!({
        "color1": badge.get("color1").cloned(),
        "color2": badge.get("color2").cloned(),
        "color3": badge.get("color3").cloned(),
        "param": if param.fract() == 0.0 { Value::from(param as i64) } else { Value::from(param) },
        "flip": js_truthy(badge.get("flip")),
    });
    if let Some(t) = ty {
        let _ = out.insert("type", t.clone());
    }
    Some(out)
}

#[derive(Deserialize)]
struct BadgeSvgQuery {
    username: Option<String>,
    border: Option<String>,
}

async fn api_badge_svg(
    State(state): State<ServerState>,
    Query(q): Query<BadgeSvgQuery>,
) -> impl IntoResponse {
    let username = q.username.unwrap_or_default();
    let uid = state.with_world(|world| user_id_by_name(world, &username)).flatten();
    let Some(uid) = uid else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let svg = crate::badge::badge_svg(&state.user_badge(uid), q.border.as_deref() == Some("1"));
    (StatusCode::OK, [(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response()
}

async fn api_set_notify_prefs(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let mut prefs = state.user_notify_prefs(uid);
    merge_notify_prefs(&mut prefs, &req);
    state.set_user_notify_prefs(uid, prefs);
    (StatusCode::OK, Json(json!({ "ok": 1 })))
}

/// Official `POST /user/notify-prefs`: only the known keys, coerced and whitelisted.
fn merge_notify_prefs(prefs: &mut Value, req: &Value) {
    for key in ["disabled", "disabledOnMessages", "sendOnline"] {
        if let Some(v) = req.get(key) {
            let _ = prefs.insert(key, js_truthy(Some(v)));
        }
    }
    let allowed: [(&str, &[u32]); 2] = [
        ("interval", &[5, 10, 30, 60, 180, 360, 720, 1440, 4320]),
        ("errorsInterval", &[0, 5, 10, 30, 60, 180, 360, 720, 1440, 4320, 100_000]),
    ];
    for (key, values) in allowed {
        let Some(v) = req.get(key) else { continue };
        let n = js_to_number(v);
        if let Some(&ok) = values.iter().find(|&&a| f64::from(a) == n) {
            let _ = prefs.insert(key, ok);
        }
    }
}

async fn api_messages_index(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let mut index: Vec<_> = state.user_messages_index(uid).into_iter().collect();
    index.sort_by_key(|(_, m)| std::cmp::Reverse(m.date_ms));
    let mut users = Map::new();
    let messages: Vec<Value> = index
        .into_iter()
        .map(|(other, m)| {
            let oid = format_user_id(other);
            if !users.contains_key(&oid)
                && let Some(uname) = state
                    .with_world(|w| w.users.get(&other).map(|u| u.username.to_string()))
                    .flatten()
            {
                users.insert(
                    oid.clone(),
                    json!({ "_id": oid, "username": uname, "badge": state.user_badge(other) }),
                );
            }
            json!({ "_id": oid, "message": m.client_json(uid) })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "ok": 1, "messages": messages, "users": users })))
}

#[derive(Deserialize)]
struct MessagesListQuery {
    respondent: Option<String>,
}

async fn api_messages_list(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<MessagesListQuery>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let Some(resp_uid) = q.respondent.as_deref().and_then(parse_user_id) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid respondent" })));
    };
    let all = state.list_user_messages(uid, resp_uid);
    let newest = all.get(all.len().saturating_sub(100)..).unwrap_or_default();
    let list: Vec<Value> = newest.iter().map(|m| m.client_json(uid)).collect();
    (StatusCode::OK, Json(json!({ "ok": 1, "messages": list })))
}

#[derive(Deserialize)]
struct SendMessageReq {
    respondent: String,
    text: String,
}

async fn api_messages_send(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SendMessageReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if req.text.encode_utf16().count() > 100 * 1024 {
        return (StatusCode::OK, Json(json!({ "error": "text too long" })));
    }
    let resp_uid = parse_user_id(&req.respondent)
        .filter(|r| state.with_world(|w| w.users.contains_key(r)).unwrap_or(false));
    let Some(resp_uid) = resp_uid else {
        return (StatusCode::OK, Json(json!({ "error": "invalid respondent" })));
    };
    let id = state.send_user_message(uid, resp_uid, &req.text);
    (StatusCode::OK, Json(json!({ "ok": 1, "_id": id })))
}

#[derive(Deserialize)]
struct MarkReadReq {
    id: Option<Value>,
}

async fn api_messages_mark_read(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<MarkReadReq>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if !state.mark_message_read(uid, &crate::hub::js_display(req.id.as_ref())) {
        return (StatusCode::OK, Json(json!({ "error": "invalid id" })));
    }
    (StatusCode::OK, Json(json!({ "ok": 1 })))
}

#[derive(Deserialize)]
struct RoomHistoryQuery {
    room: Option<String>,
    time: Option<String>,
}

/// Official `GET /room-history?room=&time=` (`config.backend.onGetRoomHistory`, 500 on error).
async fn api_room_history_query(
    State(state): State<ServerState>,
    Query(q): Query<RoomHistoryQuery>,
) -> impl IntoResponse {
    let chunk = q
        .room
        .and_then(|r| r.parse::<RoomName>().ok())
        .zip(q.time.and_then(|t| t.parse::<u32>().ok()))
        .and_then(|(room, time)| state.room_history_chunk(room, time));
    match chunk {
        Some(c) => (StatusCode::OK, Json(c)).into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "history not found").into_response(),
    }
}

async fn api_room_history(
    State(state): State<ServerState>,
    Path((room_str, tick_str)): Path<(String, String)>,
) -> impl IntoResponse {
    serve_room_history(&state, &room_str, &tick_str)
}

async fn api_room_history_shard(
    State(state): State<ServerState>,
    Path((_shard, room_str, tick_str)): Path<(String, String, String)>,
) -> impl IntoResponse {
    serve_room_history(&state, &room_str, &tick_str)
}

fn serve_room_history(
    state: &ServerState,
    room_str: &str,
    tick_str: &str,
) -> (StatusCode, Json<Value>) {
    let tick_clean = tick_str.strip_suffix(".json").unwrap_or(tick_str);
    let (Ok(room), Ok(tick)) = (room_str.parse::<RoomName>(), tick_clean.parse::<u32>()) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" })));
    };
    match state.room_history_chunk(room, tick) {
        Some(chunk) => (StatusCode::OK, Json(chunk)),
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))),
    }
}

async fn api_ok_authed(State(state): State<ServerState>, headers: HeaderMap) -> impl IntoResponse {
    if extract_auth_user(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    }
    (StatusCode::OK, Json(json!({ "ok": 1 })))
}
