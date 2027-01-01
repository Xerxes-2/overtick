use std::{
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cyper_axum::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::{FutureExt as _, StreamExt as _};
use overtick_engine::{Room, World};
use overtick_types::{
    Pos, RoomName, RoomStatusKind, StructureData, UserId, constants::validate_segment_id,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};
use tokio::sync::Mutex;
use tower_http::cors::{Any, CorsLayer};

use crate::{
    auth,
    connections::SEND_TIMEOUT,
    diff::{format_user_id, parse_user_id},
    gzip::{compress, decode_gz_base64, encode_gz_base64, encode_zlib_base64},
    http_extra::mount_extra_routes,
    http_game::{blocking, code_change, respond, respond_blocking},
    http_tokens::mount_token_routes,
    hub::{ClientTx, SERVER_MESSAGE_CHANNEL, TERMINAL_GRID_CHANNEL, client_channel},
    leaderboard::{mount_leaderboard_routes, rank, season_features, season_score},
    runtime::{CodeTurn, FRAME_INTERVAL, MemoryEdit, ServerError, ServerState},
};

const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Of who has not signed in: enough for the forms that do that.
const MAX_ANONYMOUS_BODY_BYTES: usize = 64 * 1024;
/// Whom HTTP Basic Auth named; only `token_middleware` sets it.
const BASIC_USER: HeaderName = HeaderName::from_static("x-overtick-basic-user");
/// Clients send only sign-ins and channel names.
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;

pub(crate) struct Json<T>(pub(crate) T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match simd_json::to_vec(&self.0) {
            Ok(bytes) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }
}

impl<S, T> FromRequest<S> for Json<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = (StatusCode, String);

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let mut bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
            .to_vec();
        simd_json::from_slice(&mut bytes)
            .map(Self)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")))
    }
}

/// Query-string extractor whose rejection is the official JSON error instead of axum's 400 text.
pub(crate) struct Query<T>(pub(crate) T);

impl<S, T> FromRequestParts<S> for Query<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Json<Value>;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map(|q| Self(q.0))
            .map_err(|_| Json(json!({ "error": "invalid params" })))
    }
}

/// Builds the official Screeps-compatible HTTP + WebSocket/SockJS `axum::Router`.
pub fn build_router(state: ServerState) -> Router {
    let router = Router::new()
        .route("/api/version", get(api_version))
        .route("/api/game/time", get(api_game_time))
        .route("/api/game/world-size", get(api_world_size))
        .route("/api/game/room-terrain", get(api_room_terrain))
        .route("/api/game/rooms", post(api_rooms_terrain))
        .route("/api/game/room-objects", get(api_room_objects))
        .route("/api/game/room-status", get(api_room_status))
        .route("/api/game/room-overview", get(api_room_overview))
        .route("/api/game/map-stats", post(api_map_stats))
        .route("/api/game/place-spawn", post(api_place_spawn))
        .route("/api/game/market/orders", get(api_market_orders))
        .route("/api/game/market/orders-index", get(api_market_orders_index))
        .route("/api/game/market/my-orders", get(api_market_my_orders))
        .route("/api/register/submit", post(api_register_submit))
        .route("/api/auth/signin", post(api_auth_signin))
        .route("/api/auth/me", get(api_auth_me))
        .route("/api/user/rooms", get(api_user_rooms))
        .route("/api/user/world-status", get(api_world_status))
        .route("/api/user/world-start-room", get(api_world_start_room))
        .route("/api/game/random-novice-room", get(api_random_room))
        .route("/api/user/respawn", post(api_user_respawn))
        .route("/api/user/branches", get(api_user_branches))
        .route("/api/user/clone-branch", post(api_clone_branch))
        .route("/api/user/delete-branch", post(api_delete_branch))
        .route("/api/user/set-active-branch", post(api_set_active_branch))
        .route("/api/user/memory", get(api_get_memory).post(api_set_memory))
        .route("/api/user/memory-segment", get(api_get_memory_segment).post(api_set_memory_segment))
        .route("/api/user/code", get(api_get_user_code).post(api_user_code))
        .route("/api/user/console", get(api_user_console).post(api_post_console))
        .route("/api/season12/scoreboard", get(api_season12_scoreboard))
        .route("/socket/info", get(sockjs_info))
        .route("/socket/websocket", get(ws_raw))
        .route("/socket/{server_id}/{session_id}/websocket", get(ws_sockjs));
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static("x-token"),
            HeaderName::from_static("x-username"),
        ])
        .expose_headers([HeaderName::from_static("x-token")]);
    let router =
        crate::http_game::mount_game_routes(mount_token_routes(mount_extra_routes(router)));
    let router = mount_leaderboard_routes(router, state.config().enable_season12);
    let router = crate::web_page::mount_web_page_routes(router);
    crate::map_tiles::mount_map_tile_routes(router)
        .layer(middleware::from_fn_with_state(state.clone(), limit_body))
        .layer(middleware::from_fn_with_state(state.clone(), token_middleware))
        .layer(cors)
        .layer(middleware::from_fn(uncached))
        .layer(middleware::from_fn(compress))
        .with_state(state)
}

/// The API changes every tick, and an answer with a player's token is for that player alone.
async fn uncached(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    if is_api || resp.headers().contains_key("x-token") {
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

async fn token_middleware(
    State(state): State<ServerState>,
    mut req: Request,
    next: Next,
) -> Response {
    req.headers_mut().remove(BASIC_USER);
    if !req.headers().contains_key("x-token")
        && let Some(tok) = extract_query_token(req.uri().query())
        && let Ok(hv) = HeaderValue::from_str(&tok)
    {
        req.headers_mut().insert("x-token", hv);
    }
    let valid_token = req
        .headers()
        .get("x-token")
        .and_then(|v| v.to_str().ok())
        .filter(|t| state.authenticate(t).is_some())
        .map(str::to_owned);
    if !req.headers().contains_key("x-token")
        && let Some(auth) = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some((name, password)) = auth::parse_basic_auth(auth)
    {
        match blocking(move || state.authenticate_basic(&name, &password)).await.flatten() {
            Ok(user) => {
                req.headers_mut().insert(BASIC_USER, HeaderValue::from(user.0));
            }
            Err(ServerError::InvalidCredentials) => {}
            Err(e) => {
                let body = Json(json!({ "error": e.to_string() }));
                return (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
            }
        }
    }
    let mut resp = next.run(req).await;
    if let Some(tok) = valid_token
        && let Ok(hv) = HeaderValue::from_str(&tok)
    {
        resp.headers_mut().insert("x-token", hv);
    }
    resp
}

async fn limit_body(State(state): State<ServerState>, mut req: Request, next: Next) -> Response {
    if extract_auth_user(&state, req.headers()).is_some() {
        DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES).apply(&mut req);
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    let (mut chunks, mut body, mut length) = (body.into_data_stream(), Vec::new(), 0);
    while let Some(chunk) = chunks.next().await {
        let Ok(chunk) = chunk else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        length += chunk.len();
        if length <= MAX_ANONYMOUS_BODY_BYTES {
            body.extend_from_slice(&chunk);
        } else if length > MAX_HTTP_BODY_BYTES {
            break;
        }
    }
    // An upload with an old token, and most clients read no answer before they have sent everything.
    if length > MAX_ANONYMOUS_BODY_BYTES {
        return unauthorized();
    }
    next.run(Request::from_parts(parts, Body::from(body))).await
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some(val) = pair.strip_prefix("_token=").or_else(|| pair.strip_prefix("token="))
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
    }
    None
}

async fn api_version(State(state): State<ServerState>) -> Json<Value> {
    let mut welcome_text = state.config().welcome_text.clone();
    if let Some(start) = state.start() {
        welcome_text += &format!(" World start: {}", start.text);
    }
    Json(json!({
        "ok": 1,
        "protocol": 14,
        "package": 4,
        "useNativeAuth": false,
        "users": state.player_count(),
        "serverData": {
            "welcomeText": welcome_text,
            "customObjectTypes": {},
            "historyChunkSize": crate::history::HISTORY_CHUNK_SIZE,
            "socketUpdateThrottle": FRAME_INTERVAL.as_millis() as u64,
            "shards": ["shard0"],
            "features": state.config().enable_season12.then(season_features),
        }
    }))
}

async fn api_game_time(State(state): State<ServerState>) -> Json<Value> {
    Json(json!({ "ok": 1, "time": state.time() }))
}

/// Official `calcWorldSizeFromBounds`: a square of `max(width, height, 1 - minX, 1 - minY)`.
/// Not `RoomName::world_size`: the client's map is a square of this size around the corner of
/// `E0S0`, and cannot scroll to rooms far outside it. The two agree for a centred world.
async fn api_world_size(State(state): State<ServerState>) -> Json<Value> {
    let reach = |c: i16| if c < 0 { -i32::from(c) } else { i32::from(c) + 1 };
    let size = state
        .with_world(|world| world.rooms.keys().map(|r| 2 * reach(r.wx).max(reach(r.wy))).max())
        .flatten();
    Json(json!({ "ok": 1, "width": size, "height": size }))
}

#[derive(Deserialize)]
struct RoomQuery {
    room: Option<String>,
}

#[derive(Deserialize)]
struct RoomTerrainQuery {
    room: Option<String>,
    encoded: Option<String>,
}

/// Official `isRoomName`: `/^[WE]\d+[NS]\d+$/`.
pub(crate) fn parse_room_name(raw: Option<&str>) -> Option<RoomName> {
    let s = raw?;
    let rest = s.strip_prefix(['W', 'E'])?;
    let (x, y) = rest.split_once(['N', 'S'])?;
    // `W01N1` is no other room, and a client could subscribe to each such name.
    let digits = |p: &str| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))
    };
    if !digits(x) || !digits(y) {
        return None;
    }
    s.parse().ok()
}

/// `parse_room_name` that also takes the advertised `shard0/` prefix (docs/DIVERGENCES.md).
pub(crate) fn parse_shard_room(raw: &str) -> Option<RoomName> {
    parse_room_name(Some(raw.strip_prefix("shard0/").unwrap_or(raw)))
}

/// JS truthiness of a request field.
pub(crate) fn js_truthy(raw: Option<&Value>) -> bool {
    match raw {
        None => false,
        Some(v) => match (v.as_bool(), v.as_str(), v.cast_f64()) {
            (Some(b), ..) => b,
            (_, Some(s), _) => !s.is_empty(),
            (.., Some(n)) => n != 0.0 && !n.is_nan(),
            _ => !v.is_null(),
        },
    }
}

/// Official `name && (!_.isString(name) || name.length > max)`: a falsy name is no name.
pub(crate) fn optional_name(raw: Option<&Value>, max: usize) -> Result<Option<String>, ()> {
    if !js_truthy(raw) {
        return Ok(None);
    }
    match raw.and_then(Value::as_str) {
        Some(n) if n.encode_utf16().count() <= max => Ok(Some(n.to_owned())),
        _ => Err(()),
    }
}

async fn api_room_terrain(
    State(state): State<ServerState>,
    Query(q): Query<RoomTerrainQuery>,
) -> impl IntoResponse {
    let Some(name) = parse_room_name(q.room.as_deref()) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    let Some(terrain) = state.room_terrain_encoded(name) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    let want_encoded = q
        .encoded
        .as_deref()
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));
    if want_encoded {
        return (
            StatusCode::OK,
            Json(
                json!({ "ok": 1, "terrain": [{ "room": name.to_string(), "terrain": terrain, "type": "terrain" }] }),
            ),
        );
    }
    let decoded = decode_room_terrain(&name.to_string(), &terrain);
    (StatusCode::OK, Json(json!({ "ok": 1, "terrain": decoded })))
}

#[derive(Deserialize)]
struct RoomsReq {
    rooms: Option<Value>,
}

/// Official `POST /api/game/rooms`: encoded terrain docs of the existing rooms among `rooms`.
async fn api_rooms_terrain(
    State(state): State<ServerState>,
    Json(req): Json<RoomsReq>,
) -> Json<Value> {
    let names: Option<Vec<RoomName>> = req
        .rooms
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().map(|v| parse_room_name(v.as_str())).collect());
    let Some(mut names) = names else {
        return Json(json!({ "error": "invalid rooms" }));
    };
    names.sort_unstable();
    names.dedup();
    let rooms: Vec<Value> = names
        .into_iter()
        .filter_map(|name| {
            let terrain = state.room_terrain_encoded(name)?;
            Some(json!({ "room": name.to_string(), "terrain": terrain, "type": "terrain" }))
        })
        .collect();
    Json(json!({ "ok": 1, "rooms": rooms }))
}

fn decode_room_terrain(room: &str, encoded: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for (idx, b) in encoded.bytes().enumerate() {
        let (x, y) = (idx % 50, idx / 50);
        if matches!(b, b'1' | b'3') {
            out.push(json!({ "room": room, "x": x, "y": y, "type": "wall" }));
        }
        if matches!(b, b'2' | b'3') {
            out.push(json!({ "room": room, "x": x, "y": y, "type": "swamp" }));
        }
    }
    out
}

async fn api_room_objects(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<RoomQuery>,
) -> impl IntoResponse {
    let Some(name) = parse_room_name(q.room.as_deref()) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid room" })));
    };
    let viewer = extract_auth_user(&state, &headers);
    match state.room_objects_and_users_for_viewer(name, viewer) {
        Some((objects, users)) => {
            (StatusCode::OK, Json(json!({ "ok": 1, "objects": objects, "users": users })))
        }
        None => (StatusCode::OK, Json(json!({ "ok": 1, "objects": [], "users": {} }))),
    }
}

#[derive(Deserialize)]
struct AuthRequest {
    username: Option<String>,
    email: Option<String>,
    password: Option<String>,
}

async fn api_register_submit(
    State(state): State<ServerState>,
    Json(req): Json<AuthRequest>,
) -> impl IntoResponse {
    let Some(name) = req.username.filter(|n| crate::http_extra::is_valid_username(n)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid username" })));
    };
    if req.email.as_deref().is_some_and(|e| !crate::http_extra::is_valid_email(e)) {
        return (StatusCode::OK, Json(json!({ "error": "invalid email" })));
    }
    let password = req.password.unwrap_or_default();
    respond_blocking(move || {
        let email = req.email.as_deref();
        let (uid, token) = state.register_user_with_password_and_email(&name, email, &password)?;
        Ok(json!({ "_id": format_user_id(uid), "token": token }))
    })
    .await
}

async fn api_auth_signin(
    State(state): State<ServerState>,
    Json(req): Json<AuthRequest>,
) -> impl IntoResponse {
    let name = req.username.or(req.email).unwrap_or_default();
    let password = req.password.unwrap_or_default();
    let signed_in = blocking(move || state.signin_with_password(&name, &password)).await.flatten();
    let status = match &signed_in {
        Ok(_) => StatusCode::OK,
        Err(ServerError::InvalidCredentials) => StatusCode::UNAUTHORIZED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    let (_, body) = respond(
        signed_in.map(|(uid, token)| json!({ "_id": format_user_id(uid), "token": token })),
    );
    (status, body)
}

pub(crate) fn extract_auth_user(state: &ServerState, headers: &HeaderMap) -> Option<UserId> {
    if let Some(token) = headers.get("x-token").and_then(|v| v.to_str().ok()) {
        return state.authenticate(token);
    }
    headers.get(BASIC_USER)?.to_str().ok()?.parse().ok().map(UserId)
}

async fn api_auth_me(State(state): State<ServerState>, headers: HeaderMap) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let cpu_limit = state.config().v8_sandbox.cpu_limit;
    let email = state.user_email(uid);
    let has_password = state.user_has_password(uid);
    let steam_id = state.user_steam_id(uid);
    let badge = state.user_badge(uid);
    let notify_prefs = state.user_notify_prefs(uid);
    let user_json = state.with_world(|world| {
        world.users.get(&uid).map(|user| {
            let mut obj = json!({
                "ok": 1,
                "_id": format_user_id(uid),
                "username": user.username,
                "password": has_password,
                "gcl": user.gcl,
                "power": user.power,
                "money": (user.credits_milli as f64) / 1000.0,
                "cpu": cpu_limit,
                "cpuShard": { "shard0": cpu_limit },
                "badge": badge,
                "notifyPrefs": notify_prefs,
                "powerExperimentations": 0,
                "powerExperimentationTime": 0,
            });
            if let Some(ref em) = email {
                let _ = obj.insert("email", em.as_str());
            }
            if let Some(id) = steam_id {
                let _ = obj.insert("steam", json!({ "id": id.to_string() }));
            }
            obj
        })
    });
    match user_json.flatten() {
        Some(body) => (StatusCode::OK, Json(body)),
        None => (StatusCode::OK, Json(json!({ "error": "user not found" }))),
    }
}

#[derive(Deserialize)]
struct JsCodeUpload {
    branch: Option<String>,
    modules: std::collections::BTreeMap<String, Option<overtick_runtime_v8::JsModule>>,
    #[serde(rename = "_hash")]
    hash: Option<Value>,
}

#[derive(Deserialize)]
struct CodeQuery {
    branch: Option<String>,
}

async fn api_get_user_code(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<CodeQuery>,
) -> Response {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return unauthorized();
    };
    let Some(name) = state.resolve_branch(uid, q.branch.as_deref()) else {
        return Json(json!({ "error": "no code" })).into_response();
    };
    large_answer(uid, move || {
        let (branch, modules) = state.user_js_branch_modules(uid, Some(&name));
        let mut body = json!({ "ok": 1, "branch": branch, "modules": modules });
        if let Some(wasm) = state.seated_wasm(uid) {
            let _ = body.insert("wasm", json!({ "size": wasm.size, "sha256": wasm.sha256 }));
        }
        body
    })
    .await
}

async fn api_user_branches(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return unauthorized();
    };
    large_answer(uid, move || {
        let (active, active_sim, names) = state.user_branches_info(uid);
        let fallback_ts = now_ms();
        let list: Vec<Value> = names
            .into_iter()
            .map(|b| {
                let saved = state.branch_timestamp(uid, &b);
                let ts = if saved > 0 { saved } else { fallback_ts };
                let (_, modules) = state.user_js_branch_modules(uid, Some(&b));
                json!({
                    "_id": format!("{}:{b}", format_user_id(uid)),
                    "branch": b,
                    "modules": modules,
                    "activeWorld": b == active,
                    "activeSim": b == active_sim,
                    "timestamp": ts,
                })
            })
            .collect();
        json!({ "ok": 1, "list": list })
    })
    .await
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))).into_response()
}

type Turn = Arc<Mutex<()>>;

/// Writes the JSON too off the one thread that serves everyone. One at a time: each can take
/// hundreds of megabytes, which `connections` counts only when it is done.
async fn large_answer(user: UserId, work: impl FnOnce() -> Value + Send + 'static) -> Response {
    // A player with many requests has one of them in the queue for the last turn, which comes in order.
    static OF_PLAYER: LazyLock<[Turn; 64]> =
        LazyLock::new(|| std::array::from_fn(|_| Turn::default()));
    static OF_ALL: LazyLock<Turn> = LazyLock::new(Turn::default);
    let of_player = &OF_PLAYER[(user.0 % 64) as usize];
    let of_player = Arc::clone(of_player).lock_owned().await;
    let turn = (Arc::clone(&OF_ALL).lock_owned().await, of_player);
    let answer = blocking(move || {
        // The work goes on when the client has hung up, and so does its turn.
        let _turn = turn;
        Json(work()).into_response()
    });
    answer.await.unwrap_or_else(|e| respond(Err(e)).into_response())
}

#[derive(Deserialize)]
struct CloneBranchRequest {
    branch: Option<String>,
    #[serde(rename = "newName")]
    new_name: String,
    #[serde(rename = "defaultModules")]
    default_modules: Option<std::collections::BTreeMap<String, overtick_runtime_v8::JsModule>>,
}

async fn api_clone_branch(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<CloneBranchRequest>,
) -> impl IntoResponse {
    code_change(state, &headers, move |state, turn| {
        let CloneBranchRequest { branch, new_name, default_modules } = req;
        let ts = state.clone_user_branch(turn, branch.as_deref(), &new_name, default_modules)?;
        Ok(json!({ "timestamp": ts }))
    })
    .await
}

#[derive(Deserialize)]
struct BranchNameRequest {
    branch: String,
    #[serde(rename = "activeName")]
    active_name: Option<String>,
}

async fn api_delete_branch(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<BranchNameRequest>,
) -> impl IntoResponse {
    code_change(state, &headers, move |state, turn| {
        state.delete_user_branch(turn, &req.branch)?;
        Ok(json!({ "timestamp": now_ms() }))
    })
    .await
}

async fn api_set_active_branch(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<BranchNameRequest>,
) -> impl IntoResponse {
    let sim = match req.active_name.as_deref() {
        Some("activeWorld") => false,
        Some("activeSim") => true,
        _ => return (StatusCode::OK, Json(json!({ "error": "invalid params" }))),
    };
    code_change(state, &headers, move |state, turn| {
        state.set_active_branch(turn, &req.branch, sim)?;
        Ok(json!({}))
    })
    .await
}

async fn api_user_respawn(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if state.user_world_status(uid) == "empty" {
        return (StatusCode::OK, Json(json!({ "error": "invalid status" })));
    }
    match state.respawn_user(uid) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

async fn api_user_code(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    code_change(state, &headers, move |state, turn| {
        let ts = if body.starts_with(b"\0asm") {
            state.upload_wasm_in_turn(turn, &body)?;
            now_ms()
        } else {
            upload_js(state, turn, &body)?
        };
        Ok(json!({ "timestamp": ts }))
    })
    .await
}

fn upload_js(state: &ServerState, turn: &CodeTurn, body: &[u8]) -> Result<u64, ServerError> {
    let req: JsCodeUpload = simd_json::from_slice(&mut body.to_vec()).map_err(|e| {
        ServerError::RejectedOwned(format!("expected raw .wasm or JSON {{ modules }}: {e}"))
    })?;
    // An earlier change may add, remove or activate a branch.
    turn.wait()?;
    let branch = state
        .resolve_branch(turn.user, req.branch.as_deref())
        .ok_or(ServerError::Rejected("branch does not exist"))?;
    state.upload_js_in_turn(turn, &branch, &req.modules, req.hash)
}

async fn api_user_console(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    (StatusCode::OK, Json(json!({ "ok": 1, "log": state.recent_logs(uid) })))
}

#[derive(Deserialize)]
struct ConsoleRequest {
    expression: String,
}

async fn api_post_console(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<ConsoleRequest>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    if json!(req.expression.as_str()).encode().encode_utf16().count() > 1024 {
        return (StatusCode::OK, Json(json!({ "error": "expression size is too large" })));
    }
    if req.expression.trim() == "overtick" {
        state.show_pages(uid);
        return (StatusCode::OK, Json(json!({ "ok": 1 })));
    }
    match state.queue_console(uid, req.expression) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0u64, |d| d.as_millis() as u64)
}

/// JS `Date#toJSON` (`YYYY-MM-DDTHH:MM:SS.mmmZ`) of epoch milliseconds.
pub(crate) fn iso_date(ms: u64) -> String {
    let days = ms / 86_400_000;
    let rem = ms % 86_400_000;
    // Hinnant's `civil_from_days` (years start in March).
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

pub(crate) fn tick_to_epoch_ms(target_tick: u32, cur_tick: u32, tick_ms: u64) -> u64 {
    let now_ms = now_ms();
    let step = tick_ms.max(1);
    if target_tick >= cur_tick {
        now_ms.saturating_add(u64::from(target_tick - cur_tick).saturating_mul(step))
    } else {
        now_ms.saturating_sub(u64::from(cur_tick - target_tick).saturating_mul(step))
    }
}

pub(crate) fn build_room_status_doc(
    info: overtick_types::RoomStatusInfo,
    cur_tick: u32,
    tick_ms: u64,
) -> Value {
    let status_str =
        if info.status == RoomStatusKind::Closed { "out of borders" } else { "normal" };
    let mut entry = json!({ "status": status_str });
    if let Some(end) = info.end_time {
        let ts_ms = tick_to_epoch_ms(end, cur_tick, tick_ms);
        match info.status {
            RoomStatusKind::Novice => {
                let _ = entry.insert("novice", ts_ms);
            }
            RoomStatusKind::Respawn => {
                let _ = entry.insert("respawnArea", ts_ms);
            }
            _ => {}
        }
    }
    entry
}

async fn api_room_status(
    State(state): State<ServerState>,
    Query(q): Query<RoomQuery>,
) -> impl IntoResponse {
    let name = q.room.as_deref().and_then(|r| r.parse::<RoomName>().ok());
    let tick_ms = state.last_tick_duration_ms();
    let room = state
        .with_world(|world| {
            let name = name.filter(|n| world.rooms.contains_key(n))?;
            Some(build_room_status_doc(world.room_status_of(name), world.time, tick_ms))
        })
        .flatten()
        .unwrap_or_else(Value::object);
    (StatusCode::OK, Json(json!({ "ok": 1, "room": room })))
}

async fn api_season12_scoreboard(State(state): State<ServerState>) -> Json<Value> {
    let world = state.world();
    let list: Vec<Value> = rank(&world, season_score)
        .into_iter()
        .map(|(score, u)| {
            json!({ "user": format_user_id(u.id), "username": u.username, "score": score })
        })
        .collect();
    Json(json!({ "ok": 1, "scoreboard": list }))
}

async fn api_room_overview(
    State(state): State<ServerState>,
    Query(q): Query<RoomQuery>,
) -> Json<Value> {
    let name = q.room.as_deref().and_then(|r| r.parse::<RoomName>().ok());
    let owner = state
        .with_world(|world| {
            let uid = world.rooms.get(&name?)?.controller()?.owner?;
            let username = user_name(world, uid)?;
            Some(json!({ "username": username, "badge": state.user_badge(uid) }))
        })
        .flatten();
    Json(json!({ "ok": 1, "owner": owner, "stats": {}, "statsMax": {}, "totals": {} }))
}

#[derive(Deserialize)]
struct MapStatsRequest {
    rooms: Option<Value>,
    #[serde(rename = "statName")]
    stat_name: Option<Value>,
}

/// Official `map-stats` `statName`: at most 32 chars matching `^[a-zA-Z]+\d+$`.
fn valid_stat_name(name: &str) -> bool {
    let letters = name.trim_end_matches(|c: char| c.is_ascii_digit());
    name.len() <= 32
        && letters.len() < name.len()
        && !letters.is_empty()
        && letters.bytes().all(|b| b.is_ascii_alphabetic())
}

async fn api_map_stats(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<MapStatsRequest>,
) -> impl IntoResponse {
    if extract_auth_user(&state, &headers).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    }
    let rooms = req.rooms.as_ref().and_then(Value::as_array);
    let stat_name = crate::hub::js_display(req.stat_name.as_ref());
    let Some(rooms) = rooms.filter(|_| valid_stat_name(&stat_name)) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    let tick_ms = state.last_tick_duration_ms();
    let body = state
        .with_world(|world| {
            let mut rooms_out = Map::new();
            let mut users_out = Map::new();
            // As many as fit the body: the client asks for all it shows at once, empty places too.
            for rstr in rooms.iter().filter_map(Value::as_str) {
                if !rooms_out.contains_key(rstr)
                    && let Some(rname) = parse_shard_room(rstr)
                    && let Some(room) = world.rooms.get(&rname)
                {
                    let mut info =
                        build_map_stat_entry(&state, world, rname, room, tick_ms, &mut users_out);
                    if stat_name == "terminal0" {
                        let _ = info.insert("terminalNode", terminal_node_stat(room));
                    }
                    rooms_out.insert(rstr.to_owned(), info);
                }
            }
            json!({
                "ok": 1,
                "stats": rooms_out,
                "statsMax": {},
                "users": users_out,
                "gameTime": world.time,
            })
        })
        .unwrap_or_else(|| json!({ "ok": 1, "stats": {}, "users": {}, "gameTime": 0 }));
    (StatusCode::OK, Json(body))
}

/// `null` for a room without a node: the client takes an absent field for "not asked".
fn terminal_node_stat(room: &overtick_types::RoomState) -> Value {
    room.structures
        .iter()
        .find_map(|s| match s.data {
            StructureData::TerminalNode { active } => {
                Some(json!({ "active": active, "hits": s.hits, "hitsMax": s.hits_max }))
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn build_map_stat_entry(
    state: &ServerState,
    world: &overtick_engine::World,
    rname: RoomName,
    room: &overtick_types::RoomState,
    tick_ms: u64,
    users_out: &mut Map,
) -> Value {
    let mut info = build_room_status_doc(world.room_status_of(rname), world.time, tick_ms);
    if let Some(m) = room.minerals.first() {
        let _ = info.insert("minerals0", json!({ "type": m.mineral_type, "density": m.density }));
    }
    if let Some(ctrl) = room.controller() {
        attach_map_stat_controller(state, &mut info, world, ctrl, users_out);
    }
    if let Some((uid, level)) = holder(room) {
        let _ = info.insert("own", json!({ "user": format_user_id(uid), "level": level }));
        insert_map_stat_user(state, world, uid, users_out);
    }
    info
}

/// Who has the room, and the level of the stronghold or the controller: 0 for a reservation.
pub(crate) fn holder(room: &overtick_types::RoomState) -> Option<(UserId, u8)> {
    let stronghold = room.structures.iter().find_map(|s| match s.data {
        StructureData::InvaderCore { level: level @ 1.., .. } => Some((s.owner?, level)),
        _ => None,
    });
    stronghold.or_else(|| {
        let controller = room.controller()?;
        let StructureData::Controller { level, reservation, .. } = &controller.data else {
            return None;
        };
        let reserved = || reservation.as_ref().map(|r| (r.user, 0));
        controller.owner.map(|user| (user, *level)).or_else(reserved)
    })
}

fn attach_map_stat_controller(
    state: &ServerState,
    info: &mut Value,
    world: &overtick_engine::World,
    ctrl: &overtick_types::Structure,
    users_out: &mut Map,
) {
    let StructureData::Controller { ref sign, safe_mode, .. } = ctrl.data else {
        return;
    };
    if safe_mode.is_some_and(|t| t > world.time) {
        let _ = info.insert("safeMode", true);
    }
    if let Some(sg) = sign {
        let _ = info.insert(
            "sign",
            json!({
                "user": format_user_id(sg.user),
                "text": sg.text,
                "time": sg.time,
                "datetime": sg.datetime_ms,
            }),
        );
        insert_map_stat_user(state, world, sg.user, users_out);
    }
}

fn user_name(world: &overtick_engine::World, uid: UserId) -> Option<&str> {
    uid.npc_username().or_else(|| world.users.get(&uid).map(|u| u.username.as_str()))
}

pub(crate) fn insert_map_stat_user(
    state: &ServerState,
    world: &overtick_engine::World,
    uid: UserId,
    users_out: &mut Map,
) {
    let key = format_user_id(uid);
    if users_out.contains_key(&key) {
        return;
    }
    let Some(username) = user_name(world, uid) else {
        return;
    };
    users_out.insert(
        key.clone(),
        json!({ "_id": key, "username": username, "badge": state.user_badge(uid) }),
    );
}

#[derive(Deserialize)]
struct PlaceSpawnRequest {
    room: Option<Value>,
    name: Option<Value>,
    x: Option<Value>,
    y: Option<Value>,
}

/// Official `parseRoomCoordinate`: an integer number or a decimal-digit string.
pub(crate) fn parse_room_coordinate(raw: Option<&Value>) -> Option<u8> {
    let raw = raw?;
    let n = match raw.as_str() {
        Some(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok()?,
        Some(_) => return None,
        None => raw.cast_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0)? as u64,
    };
    u8::try_from(n).ok()
}

/// Interior coordinates `1..=48` accepted by `place-spawn` / `create-construction`.
pub(crate) fn parse_interior_pos(x: Option<&Value>, y: Option<&Value>) -> Option<Pos> {
    let (x, y) = (parse_room_coordinate(x)?, parse_room_coordinate(y)?);
    ((1..=48).contains(&x) && (1..=48).contains(&y)).then(|| Pos::new(x, y)).flatten()
}

async fn api_place_spawn(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<PlaceSpawnRequest>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let room = req.room.as_ref().and_then(Value::as_str).and_then(parse_shard_room);
    let pos = parse_interior_pos(req.x.as_ref(), req.y.as_ref());
    let (Some(room), Some(pos), Ok(name)) = (room, pos, optional_name(req.name.as_ref(), 50))
    else {
        return (StatusCode::OK, Json(json!({ "error": "invalid params" })));
    };
    match state.place_spawn(uid, room, pos, name.as_deref()) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1, "newbie": true }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

async fn api_world_status(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    (StatusCode::OK, Json(json!({ "ok": 1, "status": state.user_world_status(uid) })))
}

fn claimable_rooms(world: &World) -> impl Iterator<Item = RoomName> {
    let is_free = |r: &&Room| {
        world.room_status_of(r.name).status != RoomStatusKind::Closed
            && r.controller().is_some_and(|c| {
                c.owner.is_none()
                    && matches!(c.data, StructureData::Controller { reservation: None, .. })
            })
    };
    world.rooms.values().filter(is_free).map(|r| r.name)
}

/// Behind "Random Room" in the game, for who has no spawn yet.
async fn api_random_room(State(state): State<ServerState>) -> Json<Value> {
    let free: Vec<RoomName> = claimable_rooms(&state.world()).collect();
    let any =
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_micros() as usize);
    let room = free.get(any % free.len().max(1)).map(ToString::to_string);
    Json(json!({ "ok": 1, "shard": "shard0", "room": room }))
}

async fn api_world_start_room(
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
        .find(|r| r.controller().is_some_and(|c| c.owner == Some(uid)))
        .map(|r| r.name.to_string());
    let claimable = || claimable_rooms(&world).next().map(|name| name.to_string());
    // Official always answers (default `W5N5`); an error hangs the app2 map resolver.
    let room = owned
        .or_else(claimable)
        .or_else(|| world.rooms.keys().next().map(ToString::to_string))
        .unwrap_or_else(|| "W5N5".to_owned());
    (StatusCode::OK, Json(json!({ "ok": 1, "room": [format!("shard0/{room}")] })))
}

#[derive(Deserialize)]
struct MemoryQuery {
    path: Option<String>,
    raw: Option<String>,
}

async fn api_get_memory(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<MemoryQuery>,
) -> Response {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return unauthorized();
    };
    large_answer(uid, move || {
        let mut raw = state.raw_memory(uid);
        if raw.is_empty() {
            raw = b"{}".to_vec();
        }
        if let Some(path) = q.path.as_deref().filter(|p| !p.is_empty()) {
            let root = simd_json::to_owned_value(&mut raw).ok();
            match root.as_ref().map(|v| crate::hub::lookup_memory_path(v, path)) {
                Some(Ok(Some(v))) => raw = v.encode().into_bytes(),
                Some(Ok(None)) => return json!({ "ok": 1 }),
                _ => return json!({ "ok": 1, "data": "Incorrect memory path" }),
            }
        }
        let data = if q.raw.as_deref() == Some("1") {
            String::from_utf8_lossy(&raw).into_owned()
        } else {
            encode_gz_base64(&raw)
        };
        json!({ "ok": 1, "data": data })
    })
    .await
}

#[derive(Deserialize)]
struct SetMemoryRequest {
    path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    value: Option<Value>,
}

fn deserialize_present_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

async fn api_set_memory(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SetMemoryRequest>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let edit = match (req.path.filter(|p| !p.is_empty()), req.value) {
        (Some(path), Some(value)) => MemoryEdit::Set(path, value),
        (Some(path), None) => MemoryEdit::Delete(path),
        (None, Some(Value::String(s))) if s.starts_with("gz:") => match decode_gz_base64(&s) {
            Some(raw) => MemoryEdit::Raw(raw),
            None => return (StatusCode::OK, Json(json!({ "error": "invalid gz payload" }))),
        },
        (None, value) => MemoryEdit::Replace(value),
    };
    match state.queue_memory_edit(uid, edit) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

#[derive(Deserialize)]
struct MarketQuery {
    #[serde(rename = "resourceType")]
    resource_type: Option<String>,
}

fn order_to_json(o: &overtick_types::MarketOrder, cur_tick: u32, tick_ms: u64) -> Value {
    let mut obj = json!({
        "_id": o.id.to_string(),
        "created": o.created,
        "createdTimestamp": tick_to_epoch_ms(o.created, cur_tick, tick_ms),
        "active": o.active,
        "type": o.order_type,
        "resourceType": o.resource_type,
        "amount": o.amount,
        "remainingAmount": o.remaining_amount,
        "totalAmount": o.total_amount,
        "price": (o.price_milli as f64) / 1000.0,
    });
    if let Some(rn) = o.room_name {
        let _ = obj.insert("roomName", rn.to_string());
    }
    obj
}

async fn api_market_orders(
    State(state): State<ServerState>,
    Query(q): Query<MarketQuery>,
) -> Json<Value> {
    let world = state.world();
    let tick_ms = state.last_tick_duration_ms();
    let list: Vec<Value> = world
        .orders
        .values()
        .filter(|o| {
            o.active
                && q.resource_type.as_deref().is_none_or(|rt| {
                    simd_json::serde::to_owned_value(o.resource_type)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .as_deref()
                        == Some(rt)
                })
        })
        .map(|o| order_to_json(o, world.time, tick_ms))
        .collect();
    Json(json!({ "ok": 1, "list": list }))
}

#[derive(Deserialize)]
struct UserRoomsQuery {
    id: Option<String>,
}

/// The names of rooms with the highest level first, as the profile and the overview show them.
pub(crate) fn best_first(world: &World, mut rooms: Vec<RoomName>) -> Vec<String> {
    let level = |name: &RoomName| match world.rooms.get(name)?.controller()?.data {
        StructureData::Controller { level, .. } => Some(level),
        _ => None,
    };
    rooms.sort_by_key(|name| std::cmp::Reverse(level(name)));
    rooms.iter().map(ToString::to_string).collect()
}

async fn api_user_rooms(
    State(state): State<ServerState>,
    Query(q): Query<UserRoomsQuery>,
) -> Json<Value> {
    let uid = q.id.as_deref().and_then(parse_user_id);
    let (owned, reserved) = state
        .with_world(|world| {
            let mut owned = Vec::new();
            let mut reserved = Vec::new();
            if let Some(target_uid) = uid {
                for (&rname, room) in &world.rooms {
                    let Some(ctrl) = room.controller() else {
                        continue;
                    };
                    if ctrl.owner == Some(target_uid) {
                        owned.push(rname);
                    } else if let StructureData::Controller { reservation: Some(ref res), .. } =
                        ctrl.data
                        && res.user == target_uid
                    {
                        reserved.push(rname.to_string());
                    }
                }
            }
            (best_first(world, owned), reserved)
        })
        .unwrap_or_default();
    Json(json!({
        "ok": 1,
        "rooms": owned.clone(),
        "shards": { "shard0": owned },
        "reservations": { "shard0": reserved },
    }))
}

#[derive(Deserialize)]
struct SegmentQuery {
    segment: Option<String>,
}

/// JS `parseInt(raw)` of a non-negative number or string.
pub(crate) fn parse_uint(raw: &Value) -> Option<u64> {
    let Some(s) = raw.as_str() else {
        return raw.cast_f64().filter(|n| *n >= 0.0).map(|n| n as u64);
    };
    let s = s.trim_start();
    let digits = s.find(|c: char| !c.is_ascii_digit()).map_or(s, |end| &s[..end]);
    digits.parse().ok()
}

/// Official `parseInt(segment)` accepting `0..=99`.
fn parse_segment_id(raw: &Value) -> Option<u8> {
    parse_uint(raw)
        .and_then(|n| u8::try_from(n).ok())
        .filter(|&id| validate_segment_id(Some(id)).is_ok())
}

async fn api_get_memory_segment(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(q): Query<SegmentQuery>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let Some(segment) = q.segment.map(Value::from).as_ref().and_then(parse_segment_id) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid segment ID" })));
    };
    let data = state.get_user_segment(uid, segment);
    (StatusCode::OK, Json(json!({ "ok": 1, "data": data })))
}

#[derive(Deserialize)]
struct SetSegmentRequest {
    segment: Value,
    data: Option<String>,
}

async fn api_set_memory_segment(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(req): Json<SetSegmentRequest>,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let Some(seg) = parse_segment_id(&req.segment) else {
        return (StatusCode::OK, Json(json!({ "error": "invalid segment ID" })));
    };
    match state.set_user_segment(uid, seg, req.data) {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": 1 }))),
        Err(ServerError::MemoryTooLarge) => {
            (StatusCode::OK, Json(json!({ "error": "length limit exceeded" })))
        }
        Err(e) => (StatusCode::OK, Json(json!({ "error": e.to_string() }))),
    }
}

async fn api_market_orders_index(State(state): State<ServerState>) -> Json<Value> {
    let world = state.world();
    let mut counts: std::collections::BTreeMap<String, (u32, u32)> =
        std::collections::BTreeMap::new();
    for o in world.orders.values().filter(|o| o.active) {
        let key = simd_json::serde::to_owned_value(o.resource_type)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let entry = counts.entry(key).or_default();
        if o.order_type == overtick_types::OrderType::Buy {
            entry.0 += 1;
        } else {
            entry.1 += 1;
        }
    }
    let list: Vec<Value> = counts
        .into_iter()
        .map(|(res, (buying, selling))| {
            json!({ "_id": res, "count": buying + selling, "buying": buying, "selling": selling })
        })
        .collect();
    Json(json!({ "ok": 1, "list": list }))
}

async fn api_market_my_orders(
    State(state): State<ServerState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(uid) = extract_auth_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
    };
    let world = state.world();
    let tick_ms = state.last_tick_duration_ms();
    let list: Vec<Value> = world
        .orders
        .values()
        .filter(|o| o.user == Some(uid))
        .map(|o| order_to_json(o, world.time, tick_ms))
        .collect();
    (StatusCode::OK, Json(json!({ "ok": 1, "list": { "shard0": list } })))
}

async fn sockjs_info() -> Json<Value> {
    Json(json!({
        "websocket": true,
        "origins": ["*:*"],
        "cookie_needed": false,
        "entropy": 1_234_567_890u64,
    }))
}

async fn ws_raw(ws: WebSocketUpgrade, State(state): State<ServerState>) -> impl IntoResponse {
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state, false))
}

async fn ws_sockjs(ws: WebSocketUpgrade, State(state): State<ServerState>) -> impl IntoResponse {
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state, true))
}

fn format_outbound(msg: &str, sockjs: bool, gzip: bool) -> String {
    let payload = if gzip && msg.starts_with('[') {
        std::borrow::Cow::Owned(encode_zlib_base64(msg.as_bytes()))
    } else {
        std::borrow::Cow::Borrowed(msg)
    };
    if sockjs { format!("a[{}]", json!(payload.as_ref()).encode()) } else { payload.into_owned() }
}

#[derive(Default)]
struct WsConnState {
    authed_user: Option<UserId>,
    token: String,
    gzip_enabled: bool,
}

fn parse_inbound_commands(raw: &str, sockjs: bool) -> Vec<String> {
    if !sockjs {
        return vec![raw.to_owned()];
    }
    let mut bytes = raw.as_bytes().to_vec();
    match simd_json::to_owned_value(&mut bytes) {
        Ok(Value::Array(items)) => {
            items.into_iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
        }
        Ok(Value::String(single)) => vec![single],
        _ => vec![raw.to_owned()],
    }
}

/// Without a limit, a client that stops reading keeps its connection, and what waits for it, for good.
async fn send(socket: &mut WebSocket, message: Message) -> bool {
    let sent = compio::time::timeout(SEND_TIMEOUT, socket.send(message));
    matches!(sent.await, Ok(Ok(())))
}

fn heartbeat(sockjs: bool) -> Message {
    if sockjs { Message::Text("h".into()) } else { Message::Ping(Bytes::new()) }
}

async fn handle_socket(mut socket: WebSocket, state: ServerState, sockjs: bool) {
    if send_ws_handshake(&mut socket, sockjs).await.is_err() {
        return;
    }
    let client_id = state.alloc_socket_id(sockjs);
    let (tx, mut rx) = client_channel();
    let mut conn = WsConnState::default();

    enum WsEvent {
        Outbound(Option<String>),
        Inbound(Option<Result<Message, axum::Error>>),
        Heartbeat,
    }

    loop {
        let mut hb = Box::pin(compio::time::sleep(Duration::from_secs(25))).fuse();
        let event = futures_util::select_biased! {
            incoming = socket.recv().fuse() => WsEvent::Inbound(incoming),
            outbound = rx.next().fuse() => WsEvent::Outbound(outbound),
            () = hb => WsEvent::Heartbeat,
        };
        if conn.authed_user.is_some() && state.authenticate(&conn.token).is_none() {
            // The token was revoked.
            break;
        }
        let keep_open = match event {
            WsEvent::Outbound(Some(outbound)) => {
                let framed = format_outbound(&outbound, sockjs, conn.gzip_enabled);
                send(&mut socket, Message::Text(framed.into())).await
            }
            WsEvent::Outbound(None)
            | WsEvent::Inbound(Some(Ok(Message::Close(_))) | Some(Err(_)) | None) => false,
            WsEvent::Inbound(Some(Ok(Message::Text(text)))) => {
                parse_inbound_commands(&text, sockjs)
                    .iter()
                    .take_while(|_| !tx.is_closed())
                    .for_each(|cmd| handle_ws_command(&state, client_id, &mut conn, &tx, cmd));
                true
            }
            WsEvent::Inbound(Some(Ok(_))) => true,
            WsEvent::Heartbeat => send(&mut socket, heartbeat(sockjs)).await,
        };
        if !keep_open {
            break;
        }
    }
    state.disconnect_client(client_id);
}

async fn send_ws_handshake(socket: &mut WebSocket, sockjs: bool) -> Result<(), axum::Error> {
    if sockjs {
        socket.send(Message::Text("o".into())).await?;
    }
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    for frame in [format!("time {now_ms}"), "protocol 14".to_owned()] {
        socket.send(Message::Text(format_outbound(&frame, sockjs, false).into())).await?;
    }
    Ok(())
}

fn parse_channel_room(channel_tail: &str) -> Option<RoomName> {
    parse_shard_room(channel_tail)
}

fn handle_ws_command(
    state: &ServerState,
    client_id: u64,
    conn: &mut WsConnState,
    tx: &ClientTx,
    cmd: &str,
) {
    let trimmed = cmd.trim();
    if trimmed == "gzip on" {
        conn.gzip_enabled = true;
        return;
    }
    if trimmed == "gzip off" {
        conn.gzip_enabled = false;
        return;
    }
    if let Some(raw_tok) = trimmed.strip_prefix("auth ") {
        let token = raw_tok.trim();
        if let Some(uid) = state.authenticate(token) {
            if conn.authed_user.is_some_and(|prev| prev != uid) {
                state.clear_client_user_subs(client_id);
            }
            conn.authed_user = Some(uid);
            token.clone_into(&mut conn.token);
            state.set_client_user(client_id, Some(uid));
            tx.send(format!("auth ok {token}"));
        } else {
            if conn.authed_user.take().is_some() {
                state.clear_client_user_subs(client_id);
            } else {
                state.set_client_user(client_id, None);
            }
            tx.send("auth failed".to_owned());
        }
        return;
    }
    if let Some(channel) = trimmed.strip_prefix("subscribe ") {
        handle_subscribe(state, client_id, conn.authed_user, tx, channel.trim());
        return;
    }
    if let Some(channel) = trimmed.strip_prefix("unsubscribe ") {
        handle_unsubscribe(state, client_id, conn.authed_user, channel.trim());
    }
}

fn parse_authed_user_channel(ch: &str, authed_user: Option<UserId>) -> Option<(UserId, &str)> {
    let uid = authed_user?;
    let rest = ch.strip_prefix("user:")?;
    let (id_part, topic) = rest.split_once('/')?;
    (id_part == crate::diff::format_user_id(uid)).then_some((uid, topic))
}

fn parse_authed_map_visual(ch: &str, authed_user: Option<UserId>) -> Option<UserId> {
    let uid = authed_user?;
    let tail = ch.strip_prefix("mapVisual:")?;
    // Official guard: the id is the segment right after `mapVisual:`.
    let id_part = tail.split('/').next().unwrap_or(tail);
    (id_part == crate::diff::format_user_id(uid)).then_some(uid)
}

fn handle_unsubscribe(state: &ServerState, client_id: u64, authed_user: Option<UserId>, ch: &str) {
    if let Some(room_str) = ch.strip_prefix("room:")
        && let Some(room) = parse_channel_room(room_str)
    {
        state.unsubscribe_room(client_id, room);
        return;
    }
    if let Some(room_str) = ch.strip_prefix("roomMap2:")
        && let Some(room) = parse_channel_room(room_str)
    {
        state.unsubscribe_map2(client_id, room);
        return;
    }
    if ch == SERVER_MESSAGE_CHANNEL {
        state.unsubscribe_server_message(client_id);
        return;
    }
    if ch == TERMINAL_GRID_CHANNEL {
        state.unsubscribe_terminal_grid(client_id);
        return;
    }
    if let Some(uid) = parse_authed_map_visual(ch, authed_user) {
        state.unsubscribe_map_visual(client_id, uid);
        return;
    }
    let Some((uid, topic)) = parse_authed_user_channel(ch, authed_user) else {
        return;
    };
    match topic {
        "console" => state.unsubscribe_console(client_id, uid),
        "cpu" => state.unsubscribe_cpu(client_id, uid),
        "code" => state.unsubscribe_code(client_id, uid),
        "set-active-branch" => state.unsubscribe_branch(client_id, uid),
        "newMessage" => state.unsubscribe_new_message(client_id, uid),
        "money" => state.unsubscribe_money(client_id, uid),
        "resources" => state.unsubscribe_resources(client_id, uid),
        t if t.starts_with("memory/") => state.unsubscribe_memory(client_id, uid, ch),
        t => {
            if let Some(respondent) = t.strip_prefix("message:").and_then(parse_user_id) {
                state.unsubscribe_respondent(client_id, uid, respondent);
            }
        }
    }
}

fn handle_subscribe(
    state: &ServerState,
    client_id: u64,
    authed_user: Option<UserId>,
    tx: &ClientTx,
    channel: &str,
) {
    if let Some(room_str) = channel.strip_prefix("room:")
        && let Some(room) = parse_channel_room(room_str)
    {
        let send = |frame| tx.send(json!([channel, frame]).encode());
        let opened =
            state.open_room(client_id, authed_user, room, channel.to_owned(), tx.clone(), send);
        if opened == Err("subscribe limit reached") {
            let err_ch = format!("err@{channel}");
            tx.send(json!([err_ch, "subscribe limit reached"]).encode());
        }
        return;
    }
    if let Some(room_str) = channel.strip_prefix("roomMap2:")
        && let Some(room) = parse_channel_room(room_str)
    {
        state.subscribe_map2(client_id, room, channel.to_owned(), tx.clone());
        return;
    }
    if channel == SERVER_MESSAGE_CHANNEL {
        state.subscribe_server_message(client_id, tx.clone());
        return;
    }
    if channel == TERMINAL_GRID_CHANNEL {
        state.subscribe_terminal_grid(client_id, tx.clone());
        return;
    }
    if let Some(uid) = parse_authed_map_visual(channel, authed_user) {
        if let Some(vis) =
            state.subscribe_map_visual(client_id, uid, channel.to_owned(), tx.clone())
        {
            tx.send(json!([channel, vis]).encode());
        }
        return;
    }
    let Some((uid, topic)) = parse_authed_user_channel(channel, authed_user) else {
        return;
    };
    handle_subscribe_user_topic(state, client_id, uid, topic, channel, tx);
}

fn handle_subscribe_user_topic(
    state: &ServerState,
    client_id: u64,
    uid: UserId,
    topic: &str,
    channel: &str,
    tx: &ClientTx,
) {
    match topic {
        "console" => state.subscribe_console(client_id, uid, tx.clone()),
        "cpu" => state.subscribe_cpu(client_id, uid, tx.clone()),
        "code" => state.subscribe_code(client_id, uid, tx.clone()),
        "set-active-branch" => state.subscribe_branch(client_id, uid, tx.clone()),
        "newMessage" => state.subscribe_new_message(client_id, uid, tx.clone()),
        "money" => {
            let credits = state.subscribe_money(client_id, uid, tx.clone());
            tx.send(json!([channel, credits]).encode());
        }
        "resources" => state.subscribe_resources(client_id, uid, tx.clone()),
        t => {
            // Shard-mode clients prefix the watched path with the shard name.
            if let Some(path) = t
                .strip_prefix("memory/")
                .map(|p| p.strip_prefix("shard0/").unwrap_or(p))
                .filter(|p| !p.is_empty())
            {
                state.subscribe_memory(
                    client_id,
                    uid,
                    path.to_owned(),
                    channel.to_owned(),
                    tx.clone(),
                );
            } else if let Some(respondent) = t.strip_prefix("message:").and_then(parse_user_id) {
                state.subscribe_respondent(client_id, uid, respondent, tx.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::{
        ObjId, RoomState, Store, Structure, Terrain, constants::TERMINAL_NODE_HITS,
    };

    use super::*;

    #[test]
    fn channels_take_official_room_names_and_the_shard0_prefix() {
        assert!(parse_channel_room("W1N1").is_some());
        assert!(parse_channel_room("shard0/W1N1").is_some());
        for bad in ["sim", "x/W1N1", "shard1/W1N1", "w1n1"] {
            assert!(parse_channel_room(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn map_visual_names_the_subscriber_right_after_the_prefix() {
        let me = UserId(10);
        let id = crate::diff::format_user_id(me);
        assert_eq!(parse_authed_map_visual(&format!("mapVisual:{id}"), Some(me)), Some(me));
        assert_eq!(parse_authed_map_visual(&format!("mapVisual:{id}/shard0"), Some(me)), Some(me));
        assert_eq!(parse_authed_map_visual(&format!("mapVisual:x/{id}"), Some(me)), None);
        assert_eq!(parse_authed_map_visual(&format!("mapVisual:{id}"), None), None);
    }

    #[test]
    fn stat_names_are_letters_then_digits() {
        assert!(valid_stat_name("owner0"));
        assert!(valid_stat_name("energyHarvested8"));
        for bad in ["owner", "0", "own3r0x", "owner-0", "", &format!("{}0", "a".repeat(32))] {
            assert!(!valid_stat_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_terminal_grid_comes_at_once_and_then_only_when_it_changes() {
        let world = |active: &[&str]| {
            let mut world = overtick_engine::World::new(1);
            for name in ["W0N0", "E0N0"] {
                let mut room = RoomState::empty(name.parse().unwrap(), Terrain::plain());
                if active.contains(&name) {
                    room.structures.push(terminal_node());
                }
                world.insert_room(room);
            }
            world
        };
        let config = crate::ServerConfig::default();
        let state = ServerState::new(world(&["E0N0"]), None, config).unwrap();
        let (tx, mut rx) = client_channel();
        let client = state.alloc_client_id();
        let mut conn = WsConnState::default();
        let mut send = |cmd: &str| handle_ws_command(&state, client, &mut conn, &tx, cmd);
        let grid = |active: &str| json!(["terminalGrid", { "x": -1, "y": -1, "width": 2, "height": 1, "active": active }]);
        let mut next = || rx.try_recv().map(|f| simd_json::to_owned_value(&mut f.into_bytes()));

        send("subscribe terminalGrid");
        assert_eq!(next(), Some(Ok(grid("Ag=="))));
        state.step_once();
        assert_eq!(next(), None);
        state.sync_world_snapshot(world(&["W0N0", "E0N0"]));
        assert_eq!(next(), Some(Ok(grid("Aw=="))));
        send("unsubscribe terminalGrid");
        state.sync_world_snapshot(world(&[]));
        assert_eq!(next(), None);
    }

    fn terminal_node() -> Structure {
        Structure {
            id: ObjId::from_u64(7),
            pos: Pos::new(15, 25).unwrap(),
            owner: None,
            hits: TERMINAL_NODE_HITS,
            hits_max: TERMINAL_NODE_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::TerminalNode { active: true },
        }
    }

    #[test]
    fn a_room_without_a_terminal_node_says_so() {
        let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
        assert_eq!(terminal_node_stat(&room), json!(null));
        room.structures.push(terminal_node());
        assert_eq!(
            terminal_node_stat(&room),
            json!({ "active": true, "hits": TERMINAL_NODE_HITS, "hitsMax": TERMINAL_NODE_HITS })
        );
    }

    #[compio::test]
    async fn large_answers_are_made_one_at_a_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let answer = |user| {
            super::large_answer(UserId(user), || {
                assert_eq!(RUNNING.fetch_add(1, Ordering::SeqCst), 0);
                std::thread::sleep(Duration::from_millis(5));
                RUNNING.fetch_sub(1, Ordering::SeqCst);
                json!({ "ok": MADE.fetch_add(1, Ordering::SeqCst) })
            })
        };
        for user in 0..10 {
            // Its client hangs up at once.
            let _ = compio::time::timeout(Duration::from_millis(1), answer(user)).await;
        }
        let answers = futures_util::future::join_all((0..20).map(|i| answer(i % 3))).await;
        assert!(answers.iter().all(|a| a.status() == 200));
    }

    #[compio::test]
    async fn players_with_many_requests_do_not_hold_up_the_others() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let answer = |user| {
            super::large_answer(UserId(user), || {
                std::thread::sleep(Duration::from_millis(2));
                json!({ "made": MADE.fetch_add(1, Ordering::SeqCst) })
            })
        };
        // A task for each, as the server has.
        let busy = (0..150).map(|i| compio::runtime::spawn(answer(1 + i % 3)));
        let busy: Vec<_> = busy.collect();
        compio::time::sleep(Duration::from_millis(20)).await;
        let before = MADE.load(Ordering::SeqCst);
        let _ = answer(4).await;
        let waited = MADE.load(Ordering::SeqCst) - before;
        assert!(waited < 10, "{waited} others came first");
        drop(busy);
    }
}
