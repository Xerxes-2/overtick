#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{OnceLock, mpsc},
    time::{Duration, SystemTime},
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use compio::io::{AsyncReadExt, AsyncWriteExt};
use overtick_engine::{RoomState, SectorConfig, World, generate_sector_world};
use overtick_server::{
    CodeTurn, MemoryEdit, ServerConfig, ServerState, SteamConfig, WorldStart, WorldStore,
    build_router,
    hub::{ClientRx, client_channel},
};
use overtick_types::{
    ObjId, Pos, ResourceType, RoomName, Source, Store, Structure, StructureData, Terrain, UserId,
    constants::{CONTROLLER_DOWNGRADE, SOURCE_ENERGY_CAPACITY, SPAWN_ENERGY_CAPACITY, SPAWN_HITS},
};
use simd_json::{OwnedValue as Value, json, prelude::*};

fn colony_wasm_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let manifest = workspace_root.join("overtick-runtime-wasm/fixtures/colony-bot/Cargo.toml");
        let target_dir = workspace_root.join("target/wasm-fixtures");

        let status = Command::new("cargo")
            .args([
                "build",
                "--manifest-path",
                manifest.to_str().unwrap(),
                "--target",
                "wasm32-unknown-unknown",
                "--release",
                "--target-dir",
                target_dir.to_str().unwrap(),
            ])
            .status()
            .expect("spawn cargo build for colony-bot");
        assert!(status.success(), "building colony-bot.wasm failed");
        std::fs::read(target_dir.join("wasm32-unknown-unknown/release/colony_bot.wasm")).unwrap()
    })
}

/// What colony-bot saves.
fn ticks_in_memory(state: &ServerState, user: UserId) -> u32 {
    String::from_utf8(state.raw_memory(user)).unwrap().parse().unwrap()
}

fn turn(state: &ServerState, user: UserId) -> CodeTurn {
    state.queue_code_change(user).unwrap()
}

fn make_server_world(user: UserId) -> (World, RoomName, RoomName) {
    let r1: RoomName = "W0N0".parse().unwrap();
    let r2: RoomName = "E0N0".parse().unwrap();

    let mut room = RoomState::empty(r1, Terrain::plain());
    room.sources.push(Source {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        energy: SOURCE_ENERGY_CAPACITY,
        energy_capacity: SOURCE_ENERGY_CAPACITY,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    let mut spawn_store =
        Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    spawn_store.add_unchecked(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(25, 20).unwrap(),
        owner: Some(user),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: "Spawn1".into(), spawning: None },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(28, 20).unwrap(),
        owner: Some(user),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: Some(10 + CONTROLLER_DOWNGRADE[1]),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    let mut world = World::new(10);
    world.register_user(user, "alice");
    world.insert_room(room);
    world.insert_room(RoomState::empty(r2, Terrain::plain()));
    (world, r1, r2)
}

async fn http_call(app: axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let listener = compio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = futures_channel::oneshot::channel::<()>();
    let server = compio::runtime::spawn(async move {
        let _ = cyper_axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let (parts, body) = req.into_parts();
    let body_bytes = to_bytes(body, 4 * 1024 * 1024).await.unwrap();
    let mut raw_req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
        parts.method,
        parts.uri,
        addr,
        body_bytes.len()
    );
    for (k, v) in &parts.headers {
        raw_req.push_str(&format!("{}: {}\r\n", k, v.to_str().unwrap()));
    }
    raw_req.push_str("\r\n");

    let mut payload = raw_req.into_bytes();
    payload.extend_from_slice(&body_bytes);

    let mut stream = compio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(payload).await.0.unwrap();

    let (res, resp) = stream.read_to_end(Vec::new()).await.into();
    res.unwrap();
    let _ = shutdown_tx.send(());
    let _ = server.await;

    let sep = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&resp[..sep]).unwrap();
    let status_code: u16 =
        head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let is_live = parts.uri.path().starts_with("/api/") || head.contains("\nx-token: ");
    assert_eq!(head.contains("cache-control: no-store"), is_live, "{}: {head}", parts.uri);
    let mut body_buf = resp[sep + 4..].to_vec();
    let is_gzip = head.contains("content-encoding: gzip");
    if is_gzip {
        let packed = std::mem::take(&mut body_buf);
        let mut plain = flate2::read::GzDecoder::new(packed.as_slice());
        std::io::Read::read_to_end(&mut plain, &mut body_buf).unwrap();
    }
    let takes_gzip = parts.headers.contains_key("accept-encoding");
    assert_eq!(is_gzip, takes_gzip && body_buf.len() >= 1400, "{}: {head}", parts.uri);
    let json_body: Value = if body_buf.is_empty() {
        Value::Static(simd_json::StaticNode::Null)
    } else {
        simd_json::to_owned_value(&mut body_buf).unwrap()
    };
    (StatusCode::from_u16(status_code).unwrap(), json_body)
}

#[compio::test]
async fn http_api_wasm_upload_on_demand_diffs_and_redb_recovery() {
    let tmp_db: PathBuf =
        std::env::temp_dir().join(format!("overtick-server-test-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&tmp_db);

    let alice = UserId(10);
    let (world, r1, r2) = make_server_world(alice);
    let store = WorldStore::open(&tmp_db).unwrap();
    let state = ServerState::new(
        world,
        Some(store),
        ServerConfig { snapshot_interval: 5, ..ServerConfig::default() },
    )
    .unwrap();
    let app = build_router(state.clone());

    // 1. Official client version & SockJS discovery endpoints
    let (st, ver) =
        http_call(app.clone(), Request::builder().uri("/api/version").body(Body::empty()).unwrap())
            .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ver["ok"], 1);
    assert_eq!(ver["protocol"], 14);

    let (st, info) =
        http_call(app.clone(), Request::builder().uri("/socket/info").body(Body::empty()).unwrap())
            .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(info["websocket"], true);

    // 2. Seed password for pre-registered alice, verify wrong password is rejected, sign in -> /api/auth/me
    state.set_user_password(alice, "alice-secret").unwrap();
    let (st_bad, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/auth/signin")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "username": "alice", "password": "wrong" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_bad, StatusCode::UNAUTHORIZED);

    let (st, auth) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/auth/signin")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "username": "alice", "password": "alice-secret" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = auth["token"].as_str().unwrap().to_owned();
    assert_eq!(token.len(), 64, "auth token must be random 256-bit hex");

    // Verify HTTP Basic Auth & ?_token= query auth work on /api/auth/me
    let (st, me) = http_call(
        app.clone(),
        Request::builder().uri(format!("/api/auth/me?_token={token}")).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me["username"], "alice");

    use base64::Engine as _;
    let basic_hdr =
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("alice:alice-secret"));
    let (st, me_basic) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/auth/me")
            .header("authorization", basic_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me_basic["username"], "alice");

    // 3. Upload compiled colony-bot.wasm via POST /api/user/code
    let (st, upload) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &token)
            .header("content-type", "application/wasm")
            .body(Body::from(colony_wasm_bytes().to_vec()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(upload["ok"], 1);
    let (st, code) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/code")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let seated = overtick_server::WasmDigest::of(colony_wasm_bytes());
    assert_eq!(code["wasm"]["size"], seated.size as u64);
    assert_eq!(code["wasm"]["sha256"], seated.sha256.as_str());

    // 4. On-demand diff invariant: stepping with ZERO room subscribers tracks 0 rooms!
    state.step_once();
    assert_eq!(state.tracked_diff_rooms(), 0);
    assert_eq!(state.recent_logs(alice), vec!["colony online"]);

    // 5. Subscribe to W0N0 only -> W0N0 tracked, E0N0 untouched!
    let client_id = state.alloc_client_id();
    let (tx, mut rx) = client_channel();
    let snap = state.subscribe_room(client_id, r1, tx).unwrap();
    assert!(snap["objects"].is_object());
    assert_eq!(state.tracked_diff_rooms(), 1);

    // Step 15 ticks (enough for w1 to finish spawning and start moving/harvesting) -> incremental diffs pushed!
    for _ in 0..15 {
        state.step_once();
    }
    let mut frames = Vec::new();
    while let Some(msg) = rx.try_recv() {
        frames.push(msg);
    }
    assert!(!frames.is_empty(), "expected incremental room diff frames for subscribed W0N0");
    assert!(frames[0].contains(&format!("room:{r1}")));
    assert!(!frames.iter().any(|f| f.contains(&format!("room:{r2}"))));

    // Unsubscribe -> baseline immediately evicted!
    state.unsubscribe_room(client_id, r1);
    assert_eq!(state.tracked_diff_rooms(), 0);

    // 6. Query room terrain (both encoded=1 and decoded) & objects+users via HTTP
    let (st, terr) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/game/room-terrain?room=W0N0&encoded=1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(terr["terrain"][0]["terrain"].as_str().unwrap().len(), 2500);

    let (st, terr_dec) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/room-terrain?room=W0N0").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(terr_dec["terrain"].is_array());

    let (st, objs_resp) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/room-objects?room=W0N0").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(objs_resp["users"]["u10"]["username"], "alice");

    // 7. Register a second player `bob` with password and upload a legacy JS bot via official JSON `{ modules }`
    let (st, bob_auth) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/register/submit")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "username": "bob", "password": "bob-secret" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bob_token = bob_auth["token"].as_str().unwrap().to_owned();
    let bob_uid = state.authenticate(&bob_token).unwrap();

    let (st, js_up) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &bob_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "modules": {
                        "main": "module.exports.loop = function() { Memory.count = (Memory.count || 0) + 1; console.log('bob tick ' + Game.time + ' count=' + Memory.count); };"
                    }
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(js_up["ok"], 1);
    state.step_once();
    assert!(state.recent_logs(bob_uid).iter().any(|l| l.contains("count=1")));

    // 7b. Hot-reload BOTH alice (.wasm) and bob (JS v2) -> RawMemory must survive Global Reset!
    let alice_ticks_before_reload = ticks_in_memory(&state, alice);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &token)
            .header("content-type", "application/wasm")
            .body(Body::from(colony_wasm_bytes().to_vec()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &bob_token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "modules": {
                        "main": "module.exports.loop = function() { Memory.count = (Memory.count || 0) + 1; console.log('bob-v2 tick ' + Game.time + ' count=' + Memory.count); };"
                    }
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    state.step_once();
    let alice_ticks_after_reload = ticks_in_memory(&state, alice);
    assert_eq!(alice_ticks_after_reload, alice_ticks_before_reload + 1);
    assert!(
        state.recent_logs(bob_uid).iter().any(|l| l.contains("bob-v2") && l.contains("count=2"))
    );

    // 8. Flush dirty-room ACID snapshot to redb, drop ServerState, reopen and verify bit-exact recovery + auto-reloaded Wasm & V8 bots + persisted RawMemory!
    state.flush_snapshot().unwrap();
    let saved_world = state.world_clone();
    drop(app);
    drop(state);

    let reopened = WorldStore::open(&tmp_db).unwrap();
    let recovered =
        ServerState::new(World::new(0), Some(reopened), ServerConfig::default()).unwrap();
    assert_eq!(recovered.world_clone(), saved_world);
    assert_eq!(recovered.authenticate(&token), Some(alice));
    assert_eq!(recovered.authenticate(&bob_token), Some(bob_uid));

    // Confirm both auto-reloaded Wasm and V8 bots continue RawMemory seamlessly after restart!
    let t_before = recovered.time();
    recovered.step_once();
    assert_eq!(recovered.time(), t_before + 1);
    let alice_ticks_after_restart = ticks_in_memory(&recovered, alice);
    assert_eq!(alice_ticks_after_restart, alice_ticks_after_reload + 1);
    assert!(
        recovered
            .recent_logs(bob_uid)
            .iter()
            .any(|l| l == &format!("bob-v2 tick {t_before} count=3"))
    );

    let _ = std::fs::remove_file(&tmp_db);
}

#[compio::test]
async fn sector_place_spawn_map_stats_memory_and_global_intents() {
    let world = overtick_engine::generate_sector_world(overtick_engine::SectorConfig {
        seed: 7,
        origin_wx: 0,
        origin_wy: -4,
        width: 4,
        height: 4,
        ..overtick_engine::SectorConfig::default()
    });
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());

    let (st, auth) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/register/submit")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "newcomer", "password": "newcomer-pass" }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = auth["token"].as_str().unwrap().to_owned();
    let uid = state.authenticate(&token).unwrap();

    // 1. Fresh user world-status is "empty"; fetch claimable start room
    let (st, ws) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/world-status")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ws["status"], "empty");

    let (st, start_rm) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/world-start-room")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sharded_room = start_rm["room"][0].as_str().unwrap().to_owned();
    let room_str = sharded_room.strip_prefix("shard0/").expect("sharded start room").to_owned();

    // 2. Place initial spawn on the guaranteed plain center corridor (25, 25)
    let (st, ps) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": room_str, "name": "Home1", "x": 25, "y": 25 }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ps["ok"], 1);

    // 3. world-status is now "normal" and map-stats + room-overview report owner
    let (st, ws2) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/world-status")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ws2["status"], "normal");

    let (st, ms) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/map-stats")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "rooms": [room_str], "statName": "owner0" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ms["stats"][room_str.as_str()]["own"]["level"], 1);
    assert!(ms["stats"][room_str.as_str()].get("terminalNode").is_none());
    let asked = json!({ "rooms": [room_str], "statName": "terminal0" });
    let nodes = post_json(&app, &token, "/api/game/map-stats", &asked).await;
    assert!(nodes["stats"][room_str.as_str()].get("terminalNode").is_some());
    assert!(ms["users"][format!("u{}", uid.0).as_str()]["badge"].is_object());

    // 4. Write & read user memory via HTTP
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": { "phase": 1 } }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    state.step_once();

    let (st, mem) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let gz_data = mem["data"].as_str().unwrap();
    assert!(gz_data.starts_with("gz:"));
    let decoded = overtick_server::gzip::decode_gz_base64(gz_data).unwrap();
    assert!(String::from_utf8(decoded).unwrap().contains("\"phase\":1"));

    // 5. Upload JS bot creating a Flag via GlobalIntent -> verify step_once executes global intents!
    let js_src = format!(
        "module.exports.loop = function() {{ Game.rooms['{room_str}'].createFlag(24, 24, 'Base', COLOR_GREEN); }};"
    );
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "modules": { "main": js_src } }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    state.step_once();
    let w_after = state.world_clone();
    assert!(w_after.flags.contains_key(&(uid, "Base".into())));
    // Idle unclaimed sector rooms automatically sleep after ticking!
    assert!(w_after.active_rooms.len() < w_after.rooms.len());

    // 6. GET /api/user/code, GET /api/user/branches, POST /api/user/console, roomMap2, and respawn
    let (st, code_resp) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/code")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(code_resp["modules"]["main"].as_str().unwrap().contains("createFlag"));

    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/console")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "expression": "'eval-ok:' + Game.time" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let rname: RoomName = room_str.parse().unwrap();
    let cid = state.alloc_client_id();
    let (m_tx, mut m_rx) = client_channel();
    state.subscribe_map2(cid, rname, format!("roomMap2:{rname}"), m_tx);
    assert!(m_rx.try_recv().unwrap().contains("\"c\":["));

    state.step_once();
    assert!(state.recent_logs(uid).iter().any(|l| l.starts_with("eval-ok:")));

    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/respawn")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, ws3) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/world-status")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ws3["status"], "empty");

    // Verify Season 12 scoreboard route + two V8 bots sharing Foreign Segments
    let (st, sb) = http_call(
        app.clone(),
        Request::builder().uri("/api/season12/scoreboard").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sb["scoreboard"].is_array());

    let (ally_id, _) = state.register_or_signin("ally").unwrap();
    let mut pub_mods = std::collections::BTreeMap::new();
    pub_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { RawMemory.setActiveSegments([2]); RawMemory.setPublicSegments([2]); RawMemory.segments[2] = 'ally-secret-42'; };".to_owned(),
    );
    state.upload_user_js(ally_id, &pub_mods).unwrap();
    let mut reader_mods = std::collections::BTreeMap::new();
    reader_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { RawMemory.setActiveForeignSegment('ally', 2); if (RawMemory.foreignSegment) console.log('foreign:' + RawMemory.foreignSegment.data); console.log('s12:' + Game.season12.score + ':' + Game.map.getRoomStatus('E0N0').status); };".to_owned(),
    );
    state.upload_user_js(uid, &reader_mods).unwrap();
    state.step_once();
    state.step_once();
    assert!(
        state.recent_logs(uid).iter().any(|l| l == "foreign:ally-secret-42"),
        "foreign segment shared between bots: {:?}",
        state.recent_logs(uid)
    );
    assert!(state.recent_logs(uid).iter().any(|l| l == "s12:0:normal"));
}

#[compio::test]
async fn server_parity_world_size_map_stats_memory_path_shard_channel_and_persistence() {
    use overtick_types::{RoomStatusInfo, RoomStatusKind};

    let tmp_db: PathBuf =
        std::env::temp_dir().join(format!("overtick-server-parity-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&tmp_db);

    let r_open: RoomName = "E5N5".parse().unwrap();
    let r_closed: RoomName = "E6N6".parse().unwrap();
    let mut world = World::new(100);
    let mut open_room = RoomState::empty(r_open, Terrain::plain());
    open_room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    world.insert_room(open_room);
    world.insert_room(RoomState::empty(r_closed, Terrain::plain()));
    world
        .room_status
        .insert(r_closed, RoomStatusInfo { status: RoomStatusKind::Closed, end_time: None });
    world
        .room_status
        .insert(r_open, RoomStatusInfo { status: RoomStatusKind::Novice, end_time: Some(50_000) });

    let store = WorldStore::open(&tmp_db).unwrap();
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    let app = build_router(state.clone());

    // 1. world-size: the square around (0, 0) that holds E5N5 = (5, -6) and E6N6 = (6, -7).
    let (st, sz) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/world-size").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sz["width"], 14);
    assert_eq!(sz["height"], 14);

    let (uid, token) = state.register_or_signin("tester").unwrap();

    // 2. map-stats reports real novice/closed statuses, after any number of empty places
    let empty = (0..1000).map(|x| format!("W{x}S0"));
    let asked: Vec<String> = empty.chain(["E5N5".to_owned(), "E6N6".to_owned()]).collect();
    let (st, ms) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/map-stats")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "rooms": asked, "statName": "owner0" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ms["stats"]["E5N5"]["status"], "normal");
    assert!(ms["stats"]["E5N5"]["novice"].as_u64().is_some_and(|ts| ts > 1_000_000_000_000));
    assert_eq!(ms["stats"]["E6N6"]["status"], "out of borders");

    // 3. place-spawn rejects closed room and occupied tile (controller at 20,20)
    let (st_closed, body_closed) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "room": "E6N6", "name": "Bad1", "x": 25, "y": 25 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_closed, StatusCode::OK);
    assert!(body_closed["error"].as_str().is_some());

    let (st_occ, body_occ) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "room": "E5N5", "name": "Bad2", "x": 20, "y": 20 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_occ, StatusCode::OK);
    assert!(body_occ["error"].as_str().is_some());

    // 4. Memory path POST & GET (official `Memory['nested']['count'] = 99` needs `nested`)
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": { "nested": {} } }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "nested.count", "value": 99 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    state.step_once();
    let (st, sub) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory?path=nested.count")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        overtick_server::gzip::decode_gz_base64(sub["data"].as_str().unwrap()).unwrap(),
        b"99"
    );

    // 4a. A missing parent throws in the hidden expression, and the error reaches the console.
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "nope.x", "value": 1 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    state.step_once();
    assert!(
        state
            .recent_logs(uid)
            .iter()
            .any(|l| l.contains("TypeError: Cannot set properties of undefined (setting 'x')")),
        "{:?}",
        state.recent_logs(uid)
    );

    // 4b. POST gz:-compressed memory payload and read back with ?raw=1
    let gz_in = overtick_server::gzip::encode_gz_base64(br#"{"fromGz":true}"#);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": gz_in }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    state.step_once();
    let (st, raw_mem) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory?raw=1")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(raw_mem["data"], r#"{"fromGz":true}"#);

    // 5. Shard-prefixed room subscription echoes exact channel name, streams RoomVisuals, and publishes user/cpu
    let cid = state.alloc_client_id();
    let (tx, mut rx) = client_channel();
    let _ = state
        .subscribe_room_for_user(cid, Some(uid), r_open, "room:shard0/E5N5".to_owned(), tx)
        .unwrap();
    let (cpu_tx, mut cpu_rx) = client_channel();
    state.subscribe_cpu(cid, uid, cpu_tx);
    state.place_spawn(uid, r_open, Pos::new(25, 25).unwrap(), Some("Home")).unwrap();
    let mut seg_mods = std::collections::BTreeMap::new();
    seg_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { Game.rooms['E5N5'].visual.circle(25, 25, { fill: '#f00' }); RawMemory.setActiveSegments([3]); RawMemory.setPublicSegments([3]); RawMemory.segments[3] = 'persisted-seg'; };".to_owned(),
    );
    state.upload_user_js(uid, &seg_mods).unwrap();
    state.step_once();
    let frame_str = rx.try_recv().unwrap();
    assert!(frame_str.contains("room:shard0/E5N5"));
    assert!(frame_str.contains(r#""visual""#) && frame_str.contains(r#"\"t\":\"c\""#));
    let cpu_frame = cpu_rx.try_recv().unwrap();
    assert!(cpu_frame.contains("/cpu") && cpu_frame.contains(r#""memory""#));

    // 5b. HTTP memory-segment, user/rooms, and market/orders-index endpoints
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory-segment")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "segment": 7, "data": "http-seg-7" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, seg_resp) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory-segment?segment=7")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seg_resp["data"], "http-seg-7");

    let (st, rooms_resp) = http_call(
        app.clone(),
        Request::builder()
            .uri(format!("/api/user/rooms?id=u{}", uid.0))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rooms_resp["shards"]["shard0"][0], "E5N5");

    let (st, idx_resp) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/market/orders-index").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(idx_resp["list"].is_array());

    // 6. Upload `{ binary: base64 }` Wasm-in-JS bundle via HTTP and verify persistence round-trip
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "modules": {
                        "main": "const inst = new WebAssembly.Instance(new WebAssembly.Module(require('adder'))); module.exports.loop = function() { console.log('bin=' + inst.exports.add(20, 22)); RawMemory.setActiveSegments([3]); RawMemory.setPublicSegments([3]); RawMemory.segments[3] = 'persisted-seg'; };",
                        "adder": { "binary": "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=" }
                    }
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, get_code) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/code")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        get_code["modules"]["adder"]["binary"],
        "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags="
    );
    state.step_once();
    assert!(state.recent_logs(uid).iter().any(|l| l == "bin=42"));

    // 6b. Multi-branch lifecycle: clone -> dev, upload v2 on dev, switch active branch, delete default
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/clone-branch")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "branch": "default", "newName": "dev" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "branch": "dev",
                    "modules": {
                        "main": "const inst = new WebAssembly.Instance(new WebAssembly.Module(require('adder'))); module.exports.loop = function() { console.log('dev-bin=' + inst.exports.add(20, 22)); };",
                        "adder": { "binary": "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=" }
                    }
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/set-active-branch")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "branch": "dev" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["error"], "invalid params");
    for active_name in ["activeWorld", "activeSim"] {
        let (st, body) = http_call(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/user/set-active-branch")
                .header("x-token", &token)
                .header("content-type", "application/json")
                .body(Body::from(json!({ "branch": "dev", "activeName": active_name }).encode()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["ok"], 1);
    }
    // Official delete silently skips active branches.
    let (st_del_active, body_del_active) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/delete-branch")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "branch": "dev" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_del_active, StatusCode::OK);
    assert_eq!(body_del_active["ok"], 1);
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/delete-branch")
            .header("x-token", &token)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "branch": "default" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, br_list) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/branches")
            .header("x-token", &token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(br_list["list"].as_array().unwrap().len(), 1);
    assert_eq!(br_list["list"][0]["branch"], "dev");
    assert_eq!(br_list["list"][0]["activeWorld"], true);
    assert_eq!(br_list["list"][0]["activeSim"], true);

    let mut w = state.world_clone();
    w.season12_scores.insert(uid, 777);
    state.sync_world_snapshot(w);
    state.flush_snapshot().unwrap();
    drop(app);
    drop(state);

    let reopened = WorldStore::open(&tmp_db).unwrap();
    let recovered =
        ServerState::new(World::new(0), Some(reopened), ServerConfig::default()).unwrap();
    let rw = recovered.world_clone();
    assert_eq!(rw.room_status_of(r_closed).status, RoomStatusKind::Closed);
    assert_eq!(rw.room_status_of(r_open).status, RoomStatusKind::Novice);
    assert_eq!(rw.season12_scores.get(&uid), Some(&777));

    // Second user can read `tester`'s persisted public segment 3 after restart AND tester's binary Wasm-in-JS bot survived restart!
    let (reader, _) = recovered.register_or_signin("reader").unwrap();
    let mut r_mods = std::collections::BTreeMap::new();
    r_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { RawMemory.setActiveForeignSegment('tester', 3); if (RawMemory.foreignSegment) console.log('got:' + RawMemory.foreignSegment.data); };".to_owned(),
    );
    recovered.upload_user_js(reader, &r_mods).unwrap();
    recovered.step_once();
    recovered.step_once();
    assert!(recovered.recent_logs(uid).iter().any(|l| l == "dev-bin=42"));
    assert!(recovered.recent_logs(reader).iter().any(|l| l == "got:persisted-seg"));

    let _ = std::fs::remove_file(&tmp_db);
}

#[compio::test]
async fn world_status_per_user_visuals_map_visual_and_ws_channels() {
    use overtick_types::StructureType;

    let mut world = World::new(1);
    let r1: RoomName = "W0N0".parse().unwrap();
    let r2: RoomName = "W1N0".parse().unwrap();
    let r3: RoomName = "W2N0".parse().unwrap();
    for rn in [r1, r2, r3] {
        let mut room = RoomState::empty(rn, Terrain::plain());
        room.structures.push(overtick_types::Structure {
            id: overtick_types::ObjId::from_u64(100 + u64::from((rn.wx + 10) as u32)),
            pos: Pos::new(5, 5).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: overtick_types::Store::default(),
            off: false,
            data: overtick_types::StructureData::Controller {
                level: 0,
                progress: 0,
                downgrade_time: None,
                safe_mode: None,
                safe_mode_available: 0,
                safe_mode_cooldown: None,
                reservation: None,
                upgrade_blocked: None,
                sign: None,
            },
        });
        world.insert_room(room);
    }

    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());
    let (alice, alice_tok) = state.register_or_signin("alice").unwrap();
    let (bob, _bob_tok) = state.register_or_signin("bob").unwrap();

    // 1. /api/user/world-status: empty -> normal -> lost -> empty (after respawn)
    let status_of = |tok: String| {
        let app = app.clone();
        async move {
            let (st, body) = http_call(
                app,
                Request::builder()
                    .uri("/api/user/world-status")
                    .header("x-token", tok)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            body["status"].as_str().unwrap().to_owned()
        }
    };
    assert_eq!(status_of(alice_tok.clone()).await, "empty");

    state.place_spawn(alice, r1, Pos::new(25, 25).unwrap(), Some("A1")).unwrap();
    state.place_spawn(bob, r2, Pos::new(25, 25).unwrap(), Some("B1")).unwrap();
    assert_eq!(status_of(alice_tok.clone()).await, "normal");
    let spawned = state.world_clone();

    // Remove Alice's spawn while keeping her owned controller -> "lost"
    let mut w_lost = state.world_clone();
    w_lost
        .rooms
        .get_mut(&r1)
        .unwrap()
        .structures
        .retain(|s| !(s.owner == Some(alice) && s.structure_type() == StructureType::Spawn));
    state.sync_world_snapshot(w_lost);
    assert_eq!(status_of(alice_tok.clone()).await, "lost");

    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/respawn")
            .header("x-token", &alice_tok)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_of(alice_tok.clone()).await, "empty");

    // Official `place-spawn` waits 180 s: each respawn leaves the last spawn's energy in a ruin.
    let again = state.place_spawn(alice, r1, Pos::new(25, 25).unwrap(), Some("A1"));
    assert_eq!(again.unwrap_err().to_string(), "too soon after last respawn");
    state.sync_world_snapshot(spawned);

    // 2. Per-user RoomVisual isolation + Game.map.visual streaming
    let cid_alice = state.alloc_client_id();
    let cid_bob = state.alloc_client_id();
    let cid_anon = state.alloc_client_id();
    let (tx_a, mut rx_a) = client_channel();
    let (tx_b, mut rx_b) = client_channel();
    let (tx_anon, mut rx_anon) = client_channel();
    let _ = state
        .subscribe_room_for_user(cid_alice, Some(alice), r1, "room:W0N0".to_owned(), tx_a)
        .unwrap();
    let _ = state
        .subscribe_room_for_user(cid_bob, Some(bob), r1, "room:W0N0".to_owned(), tx_b)
        .unwrap();
    let _ =
        state.subscribe_room_for_user(cid_anon, None, r1, "room:W0N0".to_owned(), tx_anon).unwrap();

    let (mv_tx, mut mv_rx) = client_channel();
    let mv_ch = format!("mapVisual:{:024x}", alice.0);
    let _ = state.subscribe_map_visual(cid_alice, alice, mv_ch.clone(), mv_tx);

    // 3. 2-room per-connection limit on cid_alice (already subscribed to r1)
    let (tx_r2, _rx_r2) = client_channel();
    let (tx_r3, _rx_r3) = client_channel();
    assert!(
        state
            .subscribe_room_for_user(cid_alice, Some(alice), r2, "room:W1N0".to_owned(), tx_r2)
            .is_ok()
    );
    assert_eq!(
        state.subscribe_room_for_user(
            cid_alice,
            Some(alice),
            r3,
            "room:W2N0".to_owned(),
            tx_r3.clone()
        ),
        Err("subscribe limit reached")
    );
    state.unsubscribe_room(cid_alice, r2);
    assert!(
        state
            .subscribe_room_for_user(cid_alice, Some(alice), r3, "room:W2N0".to_owned(), tx_r3)
            .is_ok()
    );

    // 4. user:<id>/code, user:<id>/set-active-branch, user:<id>/memory/<path>
    let (code_tx, mut code_rx) = client_channel();
    let (br_tx, mut br_rx) = client_channel();
    let (mem_tx, mut mem_rx) = client_channel();
    state.subscribe_code(cid_alice, alice, code_tx);
    state.subscribe_branch(cid_alice, alice, br_tx);
    let mem_ch = format!("user:{:024x}/memory/stats.ticks", alice.0);
    state.subscribe_memory(cid_alice, alice, "stats.ticks".to_owned(), mem_ch.clone(), mem_tx);
    assert!(mem_rx.try_recv().is_none(), "official watch sends nothing until the next tick");

    // Upload Alice & Bob bots drawing distinct visuals + Alice mutating Memory.stats.ticks
    let mut a_mods = std::collections::BTreeMap::new();
    a_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { new RoomVisual('W0N0').text('ALICE_ONLY', 10, 10); Game.map.visual.text('MAP_ALICE', new RoomPosition(25, 25, 'W0N0')); Memory.stats = { ticks: Game.time }; };".to_owned(),
    );
    state.upload_user_js(alice, &a_mods).unwrap();
    let code_msg = code_rx.try_recv().unwrap();
    assert!(code_msg.contains("/code") && code_msg.contains("timestamp"), "code_msg={code_msg}");

    state.clone_user_branch(&turn(&state, alice), Some("default"), "prod", None).unwrap();
    state.set_active_branch(&turn(&state, alice), "prod", false).unwrap();
    let br_msg = br_rx.try_recv().unwrap();
    assert!(br_msg.contains("/set-active-branch") && br_msg.contains("prod"), "br_msg={br_msg}");

    let mut b_mods = std::collections::BTreeMap::new();
    b_mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { new RoomVisual('W0N0').text('BOB_ONLY', 20, 20); };"
            .to_owned(),
    );
    state.upload_user_js(bob, &b_mods).unwrap();

    state.step_once();

    let a_frame = rx_a.try_recv().unwrap();
    let b_frame = rx_b.try_recv().unwrap();
    assert!(a_frame.contains("ALICE_ONLY") && !a_frame.contains("BOB_ONLY"), "a_frame={a_frame}");
    assert!(b_frame.contains("BOB_ONLY") && !b_frame.contains("ALICE_ONLY"), "b_frame={b_frame}");
    if let Some(anon_frame) = rx_anon.try_recv() {
        assert!(!anon_frame.contains("ALICE_ONLY") && !anon_frame.contains("BOB_ONLY"));
    }

    let mv_msg = mv_rx.try_recv().unwrap();
    assert!(mv_msg.contains(&mv_ch) && mv_msg.contains("MAP_ALICE"), "mv_msg={mv_msg}");

    let mem_msg = mem_rx.try_recv().unwrap();
    assert!(mem_msg.contains(&mem_ch) && mem_msg.contains(r#","1"]"#), "mem_msg={mem_msg}");

    // Official watches re-send `""+value` every tick rather than on change.
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &alice_tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "stats.ticks", "value": 99 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(mem_rx.try_recv().is_none());
    state.step_once();
    let mem_next = mem_rx.try_recv().unwrap();
    assert!(mem_next.contains(&mem_ch) && mem_next.contains(r#","2"]"#), "mem_next={mem_next}");
}

#[compio::test]
async fn phase1_and_phase3_isolation_persistence_and_extra_routes() {
    use overtick_types::{BodyPartType, Color, Creep, Flag, PowerClass, PowerCreepAccount};

    let tmp_dir = std::env::temp_dir().join(format!(
        "overtick_p13_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let db_path = tmp_dir.join("p13.redb");

    let r0: RoomName = "W0N0".parse().unwrap();
    let r_sleep: RoomName = "W1N0".parse().unwrap();
    let mut world = World::new(10);
    let alice = UserId(301);
    let bob = UserId(302);
    world.register_user(alice, "alice");
    world.register_user(bob, "bob");

    let mut room0 = RoomState::empty(r0, Terrain::plain());
    let mut c_alice = Creep::new(
        ObjId::from_u64(1),
        "a1",
        alice,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    );
    c_alice.say = Some(overtick_types::Say { message: "SECRET".into(), is_public: false });
    room0.creeps.push(c_alice);
    world.insert_room(room0);
    world.insert_room(RoomState::empty(r_sleep, Terrain::plain()));

    world.flags.insert(
        (alice, "A|B~C".into()),
        Flag {
            name: "A|B~C".into(),
            owner: alice,
            room: r0,
            pos: Pos::new(5, 5).unwrap(),
            color: Color::Red,
            secondary_color: Color::Blue,
        },
    );
    world.flags.insert(
        (bob, "BobFlag".into()),
        Flag {
            name: "BobFlag".into(),
            owner: bob,
            room: r0,
            pos: Pos::new(6, 6).unwrap(),
            color: Color::Green,
            secondary_color: Color::Green,
        },
    );

    // Seed an unspawned PowerCreep on Alice; official `respawnUser` deletes it
    let pc_id = ObjId::from_u64(900);
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "OpKeep".into(),
            owner: alice,
            class: PowerClass::Operator,
            level: 1,
            hits_max: 2000,
            store_capacity: 200,
            powers: std::collections::BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );

    let store = WorldStore::open(&db_path).unwrap();
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    let _ = state.set_user_password(alice, "pass1");
    let _ = state.set_user_password(bob, "pass2");
    let (_, alice_tok) = state.signin_with_password("alice", "pass1").unwrap();
    let (_, bob_tok) = state.signin_with_password("bob", "pass2").unwrap();
    let app = build_router(state.clone());

    // 1. Per-viewer Flag isolation + `|`/`~` escaping + private `say` isolation
    let cid_a = state.alloc_client_id();
    let cid_b = state.alloc_client_id();
    let (tx_a, _rx_a) = client_channel();
    let (tx_b, _rx_b) = client_channel();
    let snap_a = state
        .subscribe_room_for_user(cid_a, Some(alice), r0, "room:W0N0".to_owned(), tx_a)
        .unwrap();
    let snap_b =
        state.subscribe_room_for_user(cid_b, Some(bob), r0, "room:W0N0".to_owned(), tx_b).unwrap();
    let flags_a = snap_a["flags"].as_str().unwrap();
    let flags_b = snap_b["flags"].as_str().unwrap();
    assert!(
        flags_a.contains("A$VLINE$B$TILDE$C") && !flags_a.contains("BobFlag"),
        "flags_a={flags_a}"
    );
    assert!(flags_b.contains("BobFlag") && !flags_b.contains("VLINE"), "flags_b={flags_b}");
    let cid_str = format!("{:024x}", 1u128);
    assert_eq!(
        snap_a["objects"][cid_str.as_str()]["actionLog"]["say"]["message"].as_str(),
        Some("SECRET")
    );
    assert!(
        snap_b["objects"][cid_str.as_str()]["actionLog"]["say"].is_null(),
        "Bob must not see Alice's private say"
    );

    // 2. Extra HTTP endpoints + CORS OPTIONS preflight
    let (st_opt, _) = http_call(
        app.clone(),
        Request::builder()
            .method("OPTIONS")
            .uri("/api/game/tick")
            .header("origin", "http://localhost:8080")
            .header("access-control-request-method", "GET")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(st_opt.is_success(), "CORS preflight status={st_opt}");

    let (st_tick, body_tick) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/tick").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_tick, StatusCode::OK);
    assert!(body_tick["tick"].as_u64().is_some());

    let (st_chk, body_chk) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/register/check-username?username=alice")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_chk, StatusCode::OK);
    assert_eq!(body_chk["error"].as_str(), Some("exists"));

    let (st_shards, body_shards) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/shards/info").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_shards, StatusCode::OK);
    assert_eq!(body_shards["shards"][0]["name"].as_str(), Some("shard0"));

    // Create flag via HTTP route
    let (st_cf, body_cf) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/create-flag")
            .header("x-token", &bob_tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": "W0N0", "x": 12, "y": 13, "name": "HttpFlag", "color": 1, "secondaryColor": 2 }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_cf, StatusCode::OK);
    assert_eq!(body_cf["ok"].as_u64(), Some(1));

    // 3. Respawn deletes the user's power creeps
    let (st_rsp, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/respawn")
            .header("x-token", &alice_tok)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_rsp, StatusCode::OK);
    assert!(!state.world_clone().power_creeps.contains_key(&pc_id));

    // 4. Persist & reload: verify next_global_seq advances cleanly without ID collision
    state.flush_snapshot().unwrap();
    drop(app);
    drop(state);
    let store2 = WorldStore::open(&db_path).unwrap();
    let state2 = ServerState::new(World::new(1), Some(store2), ServerConfig::default()).unwrap();
    assert!(state2.world_clone().flags.contains_key(&(bob, "HttpFlag".into())));
    assert!(state2.world_clone().next_global_seq() >= 1);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[compio::test]
async fn audit_server_auth_endpoints_memory_null_atomic_reg_and_ui_intents() {
    use overtick_types::{ControllerSign, RoomStatusInfo, RoomStatusKind};

    let tmp_dir = std::env::temp_dir().join(format!("overtick-audit-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("world.redb");

    let r0: RoomName = "E0N0".parse().unwrap();
    let mut world = World::new(100);
    let mut room = RoomState::empty(r0, Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(10),
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: Some(ControllerSign {
                user: UserId::INVADER,
                text: "npc sign".into(),
                time: 50,
                datetime_ms: 50_000,
            }),
        },
    });
    world.insert_room(room);
    world
        .room_status
        .insert(r0, RoomStatusInfo { status: RoomStatusKind::Respawn, end_time: Some(500) });

    let store = WorldStore::open(&db_path).unwrap();
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    let app = build_router(state.clone());

    // M34 + C9: register with username + email, sign in by email, AND verify atomic persistence immediately
    let (st_reg, reg_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/register/submit")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "username": "alice",
                    "email": "Alice@Example.com",
                    "password": "secret"
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);
    let tok = reg_body["token"].as_str().unwrap().to_owned();

    let (st_email_login, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/auth/signin")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "email": "alice@example.com", "password": "secret" }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_email_login, StatusCode::OK);

    // C7: standard client header X-Token + X-Username: <token> must succeed
    let (st_me, me_body) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/auth/me")
            .header("x-token", &tok)
            .header("x-username", &tok)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_me, StatusCode::OK);
    assert_eq!(me_body["username"], "alice");

    // H20: room-status returns `{}` for unknown room and Unix ms timestamp for known room;
    // map-stats uses respawnArea and includes sign.user in users
    let (st_rs_miss, rs_miss) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/room-status?room=E99S99").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_rs_miss, StatusCode::OK);
    assert_eq!(rs_miss["room"], json!({}));

    let (st_rs_hit, rs_hit) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/room-status?room=E0N0").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_rs_hit, StatusCode::OK);
    assert_eq!(rs_hit["room"]["status"], "normal");
    assert!(rs_hit["room"]["respawnArea"].as_u64().is_some_and(|t| t > 1_000_000_000_000));

    let (st_ms, ms) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/map-stats")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "rooms": ["E0N0"], "statName": "owner0" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ms, StatusCode::OK);
    assert!(ms["stats"]["E0N0"]["respawnArea"].as_u64().is_some_and(|t| t > 1_000_000_000_000));
    assert_eq!(ms["users"]["2"]["username"], "Invader");

    // M32: /api/user/find?id=2 resolves Invader, /api/user/rooms returns top-level `rooms`
    let (st_npc, npc_body) = http_call(
        app.clone(),
        Request::builder().uri("/api/user/find?id=2").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_npc, StatusCode::OK);
    assert_eq!(npc_body["user"]["username"], "Invader");

    let (st_rooms, rooms_body) = http_call(
        app.clone(),
        Request::builder().uri("/api/user/rooms?id=2").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_rooms, StatusCode::OK);
    assert!(rooms_body["rooms"].is_array());

    // M33: POST /api/user/memory with explicit null sets null vs omitted value deletes key; array index works
    let _ = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "value": { "a": 1, "b": 2, "arr": [10, 20] } }).encode()))
            .unwrap(),
    )
    .await;
    let _ = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "a", "value": null }).encode()))
            .unwrap(),
    )
    .await;
    let _ = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "b" }).encode()))
            .unwrap(),
    )
    .await;
    let _ = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/memory")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "path": "arr.1", "value": 99 }).encode()))
            .unwrap(),
    )
    .await;
    state.step_once();
    let (_, mem_raw) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory?raw=1")
            .header("x-token", &tok)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let mut mem_bytes = mem_raw["data"].as_str().unwrap().as_bytes().to_vec();
    let parsed_mem = simd_json::to_owned_value(&mut mem_bytes).unwrap();
    assert!(parsed_mem.get("a").is_some_and(simd_json::OwnedValue::is_null));
    assert!(parsed_mem.get("b").is_none());
    assert_eq!(parsed_mem["arr"][1], 99);

    // H21: unverifiable steam tickets never mint tokens or accounts; add-object-intent
    let users_before = state.with_world(|w| w.users.len()).unwrap();
    for body in [json!({ "ticket": "steam12345" }), json!({ "steamid": "76561198000000000" })] {
        let (st_steam, steam_body) = http_call(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/auth/steam-ticket")
                .header("content-type", "application/json")
                .body(Body::from(body.encode()))
                .unwrap(),
        )
        .await;
        assert_eq!(st_steam, StatusCode::OK);
        assert_eq!(steam_body["error"], "authentication method is not supported");
        assert!(steam_body.get("token").is_none());
    }
    assert_eq!(state.with_world(|w| w.users.len()).unwrap(), users_before);

    let uid = state.authenticate(&tok).unwrap();
    state.place_spawn(uid, r0, Pos::new(25, 25).unwrap(), Some("Spawn1")).unwrap();
    let (st_ui, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/create-construction")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": "E0N0", "x": 26, "y": 25, "structureType": "road" }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ui, StatusCode::OK);
    state.step_once();
    assert_eq!(state.world_clone().rooms[&r0].sites.len(), 1);

    // C9: Reopen DB without calling flush_snapshot -> alice's token & UserState must both exist!
    drop(app);
    drop(state);
    let store2 = WorldStore::open(&db_path).unwrap();
    let state2 = ServerState::new(World::new(1), Some(store2), ServerConfig::default()).unwrap();
    let recovered_uid = state2.authenticate(&tok).expect("token must survive crash");
    assert!(
        state2.world_clone().users.contains_key(&recovered_uid),
        "UserState must survive crash"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[compio::test]
async fn audit_place_spawn_safety_steam_auth_history_messages_and_room_ui_intents() {
    let mut world = World::new(20);
    let r0: RoomName = "E0N0".parse().unwrap();
    let mut room = RoomState::empty(r0, Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(2, 2).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::ConstructedWall { decay_time: Some(500), newbie_wall: true },
    });
    let bystander = UserId(10);
    world.register_user(bystander, "bystander");
    room.creeps.push(overtick_types::Creep::new(
        ObjId::from_u64(3),
        "raider",
        UserId::INVADER,
        Pos::new(10, 10).unwrap(),
        &[overtick_types::BodyPartType::Move],
    ));
    world.insert_room(room);

    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());

    // C5: Register password-protected steam_victim and verify steam-ticket cannot take it over
    let (st_reg, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/register/submit")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "steam_victim", "password": "strongpassword" }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK);
    let (st_takeover, takeover_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/auth/steam-ticket")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "steamid": "victim" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_takeover, StatusCode::OK);
    assert!(takeover_body["error"].as_str().is_some(), "must reject password takeover");

    // C4: place-spawn on occupied tile (controller at 20,20) must NOT wipe bystander's creep or newbieWall
    let (_, tok) = state.register_or_signin("spawner").unwrap();
    let (st_bad, body_bad) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "room": "E0N0", "name": "S1", "x": 20, "y": 20 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_bad, StatusCode::OK);
    assert!(body_bad["error"].as_str().is_some());
    let snap = state.world_clone();
    assert_eq!(snap.rooms[&r0].creeps.len(), 1, "failed place-spawn must not wipe room creeps");

    // Valid place-spawn must still preserve newbieWall!
    let (st_ok, body_ok) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "room": "E0N0", "name": "S1", "x": 25, "y": 25 }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(body_ok["ok"], 1);
    assert!(
        state.world_clone().rooms[&r0]
            .structures
            .iter()
            .any(|s| matches!(s.data, StructureData::ConstructedWall { newbie_wall: true, .. })),
        "place-spawn must preserve newbieWall"
    );

    // H28: /room-history, /api/register/set-username, /api/user/badge-svg, /api/user/messages/*
    // Official `history.upload` drops chunks lacking the base tick (21 is not a base).
    state.step_once();
    assert!(state.room_history_chunk(r0, 20).is_none());
    while state.time() < 41 {
        let mut w = state.world_clone();
        w.active_rooms.insert(r0);
        state.sync_world_snapshot(w);
        state.step_once();
    }
    let (st_hist, hist_body) = http_call(
        app.clone(),
        Request::builder().uri("/room-history?room=E0N0&time=40").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_hist, StatusCode::OK);
    assert_eq!(hist_body["room"], "E0N0");
    assert_eq!(hist_body["base"], 40);
    assert!(hist_body["ticks"]["40"].is_object() && hist_body["ticks"]["41"].is_object());

    let (st_rename, rename_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/register/set-username")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "username": "renamed_hero" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_rename, StatusCode::OK);
    assert_eq!(rename_body["error"], "username already set");

    let (st_msg, msg_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/messages/send")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "respondent": format!("u{}", bystander.0), "text": "hi!" }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_msg, StatusCode::OK);
    assert_eq!(msg_body["ok"], 1);
    assert_eq!(state.unread_message_count(bystander), 1);

    // H30: add-object-intent with _id: "room" for removeConstructionSite. Official 3.3.3 takes
    // only the client's manual actions there, so the site comes from create-construction.
    let post = |uri: &'static str, body: Value| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(body.encode()))
            .unwrap()
    };
    let (_, create_via_intent) = http_call(
        app.clone(),
        post(
            "/api/game/add-object-intent",
            json!({
                "room": "E0N0",
                "_id": "room",
                "name": "createConstructionSite",
                "intent": { "x": 26, "y": 25, "structureType": "road" }
            }),
        ),
    )
    .await;
    assert_eq!(create_via_intent["error"], "invalid params");
    let (_, created) = http_call(
        app.clone(),
        post(
            "/api/game/create-construction",
            json!({ "room": "E0N0", "x": 26, "y": 25, "structureType": "road" }),
        ),
    )
    .await;
    assert_eq!(created["ok"], 1);
    state.step_once();
    let site_id = state.world_clone().rooms[&r0].sites[0].id.to_string();
    let (st_rm, rm_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/add-object-intent")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "room": "E0N0",
                    "_id": "room",
                    "name": "removeConstructionSite",
                    "intent": { "id": site_id }
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_rm, StatusCode::OK);
    assert_eq!(rm_body["ok"], 1);
    state.step_once();
    assert!(state.world_clone().rooms[&r0].sites.is_empty());

    // C4 + C5: POST /api/game/create-construction and array-form add-object-intent
    let (st_cc, cc_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/create-construction")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": "E0N0", "x": 27, "y": 25, "structureType": "road", "name": null })
                    .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_cc, StatusCode::OK);
    assert_eq!(cc_body["ok"], 1);
    state.step_once();
    let site2_id = state.world_clone().rooms[&r0].sites[0].id.to_string();
    let (st_arr, arr_body) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/add-object-intent")
            .header("x-token", &tok)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "room": "E0N0",
                    "_id": "room",
                    "name": "removeConstructionSite",
                    "intent": [{ "id": site2_id, "roomName": "E0N0" }]
                })
                .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_arr, StatusCode::OK);
    assert_eq!(arr_body["ok"], 1);
    state.step_once();
    assert!(state.world_clone().rooms[&r0].sites.is_empty());

    // C6: room history emits diff with null deletion and omits private say
    let hist = state.room_history_chunk(r0, state.time()).expect("history chunk");
    let ticks_obj = hist["ticks"].as_object().expect("ticks map");
    let del_tick = state.time().to_string();
    assert!(
        ticks_obj[del_tick.as_str()][site2_id.as_str()].is_null(),
        "removed site must emit null diff"
    );
}

#[test]
fn season12_gives_a_saved_world_its_highway_lairs() {
    let db = std::env::temp_dir().join(format!("overtick-lairs-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let lairs_after_a_run = |enable_season12| {
        let world = generate_sector_world(SectorConfig::default());
        let config = ServerConfig { enable_season12, ..ServerConfig::default() };
        let store = WorldStore::open(&db).unwrap();
        ServerState::new(world, Some(store), config).unwrap().flush_snapshot().unwrap();
        let saved = WorldStore::open(&db).unwrap().load_world().unwrap().unwrap();
        let highways = saved.rooms.values().filter(|r| r.name.is_highway());
        let structures = highways.flat_map(|r| r.structures.iter());
        structures.filter(|s| matches!(s.data, StructureData::KeeperLair { .. })).count()
    };
    assert_eq!([false, true, true, false].map(lairs_after_a_run), [0, 18, 18, 18]);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn early_registration_before_first_snapshot_preserves_rooms_in_redb() {
    let dir = std::env::temp_dir().join(format!(
        "overtick-early-reg-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let db_path = dir.join("world.redb");

    let r0: RoomName = "E0N0".parse().unwrap();
    let mut world = World::new(1);
    world.insert_room(RoomState::empty(r0, Terrain::plain()));

    {
        let store = overtick_server::WorldStore::open(&db_path).expect("open db");
        let state = ServerState::new(world, Some(store), ServerConfig::default()).expect("state");
        let _ = state
            .register_user_with_password_and_email("earlybird", Some("eb@example.com"), "secret123")
            .expect("register");
        // Drop without calling flush_snapshot() to simulate crash immediately after registration
    }

    let reopened = overtick_server::WorldStore::open(&db_path).expect("reopen db");
    let loaded = reopened.load_world().expect("load").expect("world present");
    assert!(loaded.rooms.contains_key(&r0), "rooms must survive crash after early registration");
    assert!(loaded.users.values().any(|u| u.username == "earlybird"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[compio::test]
async fn batch3_sharded_protocol_flag_helpers_power_creeps_and_place_spawn_safety() {
    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let mut world = World::new(50);
    let mut room0 = RoomState::empty(r0, Terrain::plain());
    room0.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    let mut room1 = room0.clone();
    room1.name = r1;
    world.insert_room(room0);
    world.insert_room(room1);

    let state = ServerState::new(world, None, ServerConfig::default()).expect("state");
    let (u1, tok1) = state.register_or_signin("alice").expect("u1");
    let (_u2, tok2) = state.register_or_signin("bob").expect("u2");
    let app = build_router(state.clone());

    // Sharded world-start-room returns "shard0/..."
    let (st, sr) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/world-start-room")
            .header("x-token", &tok1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let start_room = sr["room"][0].as_str().unwrap();
    assert!(start_room.starts_with("shard0/"), "expected sharded room, got {start_room}");

    // Sharded my-orders returns { ok: 1, list: { shard0: [...] } }
    let (st_mo, mo) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/game/market/my-orders")
            .header("x-token", &tok1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_mo, StatusCode::OK);
    assert!(mo["list"]["shard0"].is_array());

    // Missing HTTP memory path returns "Incorrect memory path"
    let (st_mp, mp) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/memory?path=does.not.exist")
            .header("x-token", &tok1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_mp, StatusCode::OK);
    assert_eq!(mp["data"], "Incorrect memory path");

    // Flag name helpers + create-flag + room-decorations + user-power-creeps
    let (st_gf, gf) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/gen-unique-flag-name")
            .header("x-token", &tok1)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(st_gf, StatusCode::OK);
    assert_eq!(gf["name"], "Flag1");

    let (st_cf, cf) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/create-flag")
            .header("x-token", &tok1)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": "E0N0", "x": 20, "y": 20, "name": "Flag1", "color": 1, "secondaryColor": 1 })
                    .encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_cf, StatusCode::OK);
    assert_eq!(cf["ok"], 1);

    let (st_ck, ck) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/check-unique-flag-name")
            .header("x-token", &tok1)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "Flag1" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ck, StatusCode::OK);
    assert_eq!(ck["error"], "name exists");

    let (st_dec, dec) = http_call(
        app.clone(),
        Request::builder().uri("/api/game/room-decorations").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st_dec, StatusCode::OK);
    assert_eq!(dec["ok"], 1);

    let (st_pc, pc) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/game/user-power-creeps")
            .header("x-token", &tok1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_pc, StatusCode::OK);
    assert!(pc["list"].is_array());

    // branches includes modules after uploading code
    let _ = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/user/code")
            .header("x-token", &tok1)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "branch": "default", "modules": { "main": "module.exports.loop = () => {};" } })
                    .encode(),
            ))
            .unwrap(),
    )
    .await;
    let (st_br, br) = http_call(
        app.clone(),
        Request::builder()
            .uri("/api/user/branches")
            .header("x-token", &tok1)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_br, StatusCode::OK);
    assert!(br["list"][0].get("modules").is_some());

    // Official place-spawn only checks the controller and removes other players' creeps
    state.place_spawn(u1, r0, Pos::new(25, 25).unwrap(), Some("Home1")).expect("u1 spawn");
    {
        let mut w = state.world_clone();
        w.rooms.get_mut(&r1).unwrap().creeps.push(overtick_types::Creep::new(
            ObjId::from_u64(99),
            "remote1",
            u1,
            Pos::new(15, 15).unwrap(),
            &[overtick_types::BodyPartType::Move],
        ));
        state.sync_world_snapshot(w);
    }
    let (st_ps2, ps2) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/place-spawn")
            .header("x-token", &tok2)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "room": "shard0/E1N0", "name": "Bob1", "x": 25, "y": 25 }).encode(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ps2, StatusCode::OK);
    assert_eq!(ps2["ok"], 1, "{ps2:?}");
    assert!(state.world_clone().rooms[&r1].creeps.is_empty());
}

async fn post_json(app: &axum::Router, token: &str, uri: &str, body: &Value) -> Value {
    let (st, resp) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("x-token", token)
            .header("content-type", "application/json")
            .body(Body::from(body.encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{uri}");
    resp
}

async fn get_json(app: &axum::Router, uri: &str) -> Value {
    let (st, resp) =
        http_call(app.clone(), Request::builder().uri(uri).body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK, "{uri}");
    resp
}

#[compio::test]
async fn leaderboards_rank_who_has_scored() {
    let mut world = World::new(1);
    for (id, name, gcl, power) in
        [(10, "alice", 500, 0), (11, "bob", 900, 70), (12, "carol", 500, 0), (13, "dave", 0, 0)]
    {
        world.register_user(UserId(id), name);
        let user = world.users.get_mut(&UserId(id)).unwrap();
        (user.gcl, user.power) = (gcl, power);
    }
    world.register_user(UserId::INVADER, "Invader");
    world.users.get_mut(&UserId::INVADER).unwrap().gcl = 9999;
    for id in 100..125 {
        world.register_user(UserId(id), format!("miner{id}"));
        world.users.get_mut(&UserId(id)).unwrap().power = 1;
    }
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state);
    let get = |uri: &'static str| get_json(&app, uri);
    let ranks = |page: &Value| -> Vec<(u64, u64, String)> {
        let row = |e: &Value| {
            let name = &page["users"][e["user"].as_str().unwrap()]["username"];
            (
                e["rank"].as_u64().unwrap(),
                e["score"].as_u64().unwrap(),
                name.as_str().unwrap().to_owned(),
            )
        };
        page["list"].as_array().unwrap().iter().map(row).collect()
    };
    let is = |rank, score, name: &str| (rank, score, name.to_owned());

    let seasons = get("/api/leaderboard/seasons").await;
    assert_eq!(seasons["seasons"][0]["_id"], "world");
    // The client's first page asks for `offset=NaN`.
    let all = get("/api/leaderboard/list?mode=world&season=world&offset=NaN&limit=10").await;
    assert_eq!(all["count"], 3);
    assert_eq!(ranks(&all), [is(0, 900, "bob"), is(1, 500, "alice"), is(2, 500, "carol")]);
    let next = get("/api/leaderboard/list?mode=world&season=world&offset=2&limit=2").await;
    assert_eq!((next["count"].as_u64(), ranks(&next)), (Some(3), vec![is(2, 500, "carol")]));
    let power = get("/api/leaderboard/list?mode=power&limit=100").await;
    assert_eq!((power["count"].as_u64(), ranks(&power).len()), (Some(26), 20));
    assert_eq!(ranks(&power)[..2], [is(0, 70, "bob"), is(1, 1, "miner100")]);
    for other in ["mode=arena&season=world", "mode=world&season=2020-01", "season=world"] {
        let page = get_json(&app, &format!("/api/leaderboard/list?{other}")).await;
        assert_eq!((page["count"].as_u64(), ranks(&page)), (Some(0), vec![]), "{other}");
    }

    let carol = get("/api/leaderboard/find?mode=world&season=world&username=Carol").await;
    assert_eq!((carol["ok"].as_u64(), carol["rank"].as_u64()), (Some(1), Some(2)));
    let profile = get("/api/leaderboard/find?mode=power&username=bob").await;
    assert_eq!(
        (&profile["list"][0]["season"], &profile["list"][0]["score"]),
        (&json!("world"), &json!(70))
    );
    let unranked = get("/api/leaderboard/find?mode=power&username=alice").await;
    assert_eq!(unranked["list"].as_array().map(Vec::len), Some(0));
    let nobody = get("/api/leaderboard/find?mode=world&season=world&username=dave").await;
    assert_eq!(nobody["error"], "result not found");
}

#[compio::test]
async fn the_web_page_gets_the_map_without_an_account() {
    let creep = |id: &str, user: &str| {
        json!({
            "_id": id, "type": "creep", "x": 5, "y": 5, "name": id, "user": user, "hits": 100,
            "hitsMax": 100, "body": [{ "type": "attack", "hits": 100 }], "store": {}, "ageTime": 900,
        })
    };
    let controller = json!({ "_id": "c1", "type": "controller", "x": 9, "y": 9 });
    let (mut owned, mut reserved) = (controller.clone(), controller);
    owned.insert("user", "alice").unwrap();
    owned.insert("level", 3).unwrap();
    reserved.insert("level", 0).unwrap();
    reserved.insert("reservation", json!({ "user": "bob", "endTime": 5000 })).unwrap();
    let saved = overtick_engine::load_screeps_world_str(
        &json!({
            "gameTime": 100,
            "users": { "alice": "alice", "bob": "bob" },
            "rooms": [
                { "name": "W0N0", "objects": [
                    { "_id": "s1", "type": "source", "x": 3, "y": 4, "energy": 3000, "energyCapacity": 3000 },
                    { "_id": "k1", "type": "keeperLair", "x": 6, "y": 7 },
                    { "_id": "t1", "type": "terminalNode", "x": 8, "y": 9 },
                    creep("a8", "3"),
                ] },
                { "name": "W0N1", "objects": [creep("a9", "bob")] },
                { "name": "W1N1", "objects": [owned.clone(), creep("a1", "alice"), creep("a2", "bob")] },
                { "name": "W2N1", "objects": [reserved, creep("a3", "bob"), creep("a4", "2")] },
                { "name": "W4N4", "objects": [
                    { "_id": "i1", "type": "invaderCore", "x": 9, "y": 9, "user": "2", "level": 2 },
                    creep("b1", "2"),
                ] },
                { "name": "W3N1", "objects": [owned, creep("a5", "2"), creep("a6", "bob"), creep("a7", "alice")] },
            ],
        })
        .encode(),
    )
    .unwrap();
    let mut world = saved.world;
    for room in world.rooms.values_mut().filter(|room| room.creeps.len() > 1) {
        let [by, target] = [room.creeps[0].id, room.creeps[1].id];
        room.events.push(overtick_types::RoomEvent {
            object_id: by,
            kind: overtick_types::EventKind::Attack {
                target_id: target,
                damage: 30,
                attack_type: overtick_types::AttackType::Melee,
            },
        });
    }
    let app = build_router(ServerState::new(world, None, ServerConfig::default()).unwrap());

    let map = get_json(&app, "/api/world-map").await;
    let [alice, bob] = ["alice", "bob"].map(|name| format!("u{}", saved.user_ids[name].0));
    assert_eq!(map["rooms"]["W0N0"], json!({}));
    assert_eq!(map["rooms"]["W0N1"], json!({ "guests": [bob.as_str()] }));
    let w2n1 = json!({ "user": bob.as_str(), "level": 0, "guests": ["2"] });
    assert_eq!(map["rooms"]["W2N1"], w2n1);
    assert_eq!(map["rooms"]["W4N4"], json!({ "user": "2", "level": 2 }));
    let w1n1 = &map["rooms"]["W1N1"];
    assert_eq!((w1n1["user"].as_str(), w1n1["level"].as_u64()), (Some(alice.as_str()), Some(3)));
    assert_eq!(w1n1["fight"].as_array().map(Vec::len), Some(2));
    let w3n1 = &map["rooms"]["W3N1"];
    assert!(w3n1.get("fight").is_none(), "the invader attacks one of two allies: {w3n1}");
    assert_eq!(map["users"][bob.as_str()]["username"], "bob");

    let things = get_json(&app, "/api/world-things").await;
    assert_eq!(
        things["W0N0"],
        json!({ "s": [[3, 4]], "k": [[6, 7]], "t": [[8, 9]], "3": [[5, 5]] })
    );
}

#[compio::test]
async fn season12_ranks_who_sold_commodities() {
    let mut world = World::new(1);
    for (id, name, score) in
        [(10, "alice", 419), (11, "bob", 6295), (12, "Bobby", 1000), (13, "dave", 0)]
    {
        world.register_user(UserId(id), name);
        world.season12_scores.insert(UserId(id), score);
    }
    let config = ServerConfig { enable_season12: true, ..ServerConfig::default() };
    let state = ServerState::new(world.clone(), None, config).unwrap();
    let token = state.issue_token(UserId(12)).unwrap();
    let app = build_router(state);

    let board = |query: &'static str| {
        let app = app.clone();
        async move {
            let page = get_json(&app, &format!("/api/scoreboard/list?{query}")).await;
            let row = |u: &Value| {
                let name = u["username"].as_str().unwrap().to_owned();
                (u["rank"].as_u64().unwrap(), name, u["score"].as_u64().unwrap())
            };
            let users: Vec<_> = page["users"].as_array().unwrap().iter().map(row).collect();
            (page["meta"]["length"].as_u64().unwrap(), users)
        }
    };
    let is = |rank, name: &str, score| (rank, name.to_owned(), score);
    let [bob, bobby, alice] = [is(1, "bob", 6295), is(2, "Bobby", 1000), is(3, "alice", 419)];
    assert_eq!(
        board("limit=10&offset=0&search=").await,
        (3, vec![bob.clone(), bobby.clone(), alice])
    );
    assert_eq!(board("limit=1&offset=1&search=").await, (3, vec![bobby.clone()]));
    assert_eq!(board("search=BOB").await, (2, vec![bob, bobby]));

    let season = Request::builder().uri("/api/seasons/current").header("x-token", &token);
    let (_, season) = http_call(app.clone(), season.body(Body::empty()).unwrap()).await;
    assert_eq!(season["rank"], 2);
    assert!(get_json(&app, "/api/seasons/current").await["rank"].is_null());
    let list = get_json(&app, "/api/leaderboard/list?mode=season").await;
    assert_eq!((list["count"].as_u64(), &list["list"][0]["score"]), (Some(3), &json!(6295)));
    let old = get_json(&app, "/api/season12/scoreboard").await;
    assert_eq!(old["scoreboard"][2]["username"], "alice");

    let classic = build_router(ServerState::new(world, None, ServerConfig::default()).unwrap());
    for (app, season12) in [(app, true), (classic, false)] {
        let features = &get_json(&app, "/api/version").await["serverData"]["features"];
        assert_eq!(features.as_array().is_some_and(|f| f.len() == 3), season12);
        let list = Request::head("/api/scoreboard/list").body(Body::empty()).unwrap();
        assert_eq!(http_call(app, list).await.0.is_success(), season12);
    }
}

#[compio::test]
async fn power_creep_invader_notify_and_global_intent_endpoints() {
    let alice = UserId(10);
    let (mut world, r1, _) = make_server_world(alice);
    world.users.get_mut(&alice).unwrap().power = 10_000_000;
    world.users.get_mut(&alice).unwrap().credits_milli = 1_000_000;
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());
    let (_, tok) = state.register_or_signin("alice").unwrap();

    let pc = |body: Value, path: &'static str| {
        let (app, tok) = (app.clone(), tok.clone());
        async move { post_json(&app, &tok, &format!("/api/game/power-creeps/{path}"), &body).await }
    };
    let bad_class = pc(json!({ "name": "Pc1", "className": "warrior" }), "create").await;
    assert_eq!(bad_class["error"], "invalid class");
    assert_eq!(pc(json!({ "name": "Pc1", "className": "operator" }), "create").await["ok"], 1);
    state.step_once();
    let dup = pc(json!({ "name": "Pc1", "className": "operator" }), "create").await;
    assert_eq!(dup["error"], "name already exists");
    let pcs = state.world_clone().power_creeps;
    let (pc_id, _) = pcs.iter().find(|(_, p)| p.name == "Pc1").unwrap();
    let id = pc_id.to_string();

    let bad_power = pc(json!({ "id": id, "powers": { "999": 1 } }), "upgrade").await;
    assert_eq!(bad_power["error"], "invalid power 999");
    // GENERATE_OPS level 2 needs creep level 2 first (`POWER_INFO.level`).
    let early = pc(json!({ "id": id, "powers": { "1": 2 } }), "upgrade").await;
    assert_eq!(early["error"], "powers set is not valid");
    let up = pc(json!({ "id": id, "powers": { "1": 1 } }), "upgrade").await;
    assert_eq!(up["ok"], 1, "{up:?}");
    state.step_once();
    assert_eq!(state.world_clone().power_creeps[pc_id].level, 1);
    let downgrade = pc(json!({ "id": id, "powers": { "1": 0 } }), "upgrade").await;
    assert_eq!(downgrade["error"], "cannot downgrade power 1");

    assert_eq!(pc(json!({ "id": id, "name": "Renamed" }), "rename").await["ok"], 1);
    assert_eq!(pc(json!({ "id": id }), "delete").await["ok"], 1);
    state.step_once();
    let after = state.world_clone().power_creeps[pc_id].clone();
    assert_eq!(after.name, "Renamed");
    assert!(after.delete_time.is_some());
    assert_eq!(pc(json!({ "id": id }), "delete").await["error"], "already being deleted");
    assert_eq!(pc(json!({ "id": id }), "cancel-delete").await["ok"], 1);
    assert_eq!(pc(json!({}), "experimentation").await["error"], "no power resets");
    let listed = get_json_auth(&app, &tok, "/api/game/power-creeps/list").await;
    assert_eq!(listed["list"][0]["name"], "Renamed");

    let gi = post_json(
        &app,
        &tok,
        "/api/game/add-global-intent",
        &json!({ "name": "bogus", "intent": {} }),
    )
    .await;
    assert_eq!(gi["error"], "invalid params");
    let gi = post_json(
        &app,
        &tok,
        "/api/game/add-global-intent",
        &json!({ "name": "createPowerCreep", "intent": { "name": "Pc2", "className": "operator" } }),
    )
    .await;
    assert_eq!(gi["ok"], 1);
    state.step_once();
    assert!(state.world_clone().power_creeps.values().any(|p| p.name == "Pc2"));

    let market = |name: &'static str, intent: Value| {
        let (app, tok) = (app.clone(), tok.clone());
        async move {
            let body = json!({ "name": name, "intent": intent });
            post_json(&app, &tok, "/api/game/add-global-intent", &body).await
        }
    };
    let order =
        json!({ "type": "sell", "resourceType": "pixel", "price": 1.5, "totalAmount": "7" });
    assert_eq!(market("createOrder", order).await["ok"], 1);
    state.step_once();
    let only_order =
        || state.world_clone().orders.values().find(|o| o.user == Some(alice)).cloned();
    let order = only_order().unwrap();
    assert_eq!((order.price_milli, order.total_amount), (1_500, 7), "a price is in credits");
    let id = order.id.to_string();
    let change = json!({ "orderId": id, "newPrice": "2" });
    assert_eq!(market("changeOrderPrice", change).await["ok"], 1);
    state.step_once();
    assert_eq!(only_order().unwrap().price_milli, 2_000);

    let spawn_id = ObjId::from_u64(2).to_string();
    let notify = |id: String| {
        let (app, tok) = (app.clone(), tok.clone());
        async move {
            post_json(
                &app,
                &tok,
                "/api/game/set-notify-when-attacked",
                &json!({ "_id": id, "enabled": false }),
            )
            .await
        }
    };
    assert_eq!(notify(spawn_id).await["ok"], 1);
    assert_eq!(notify(ObjId::from_u64(999).to_string()).await["error"], "invalid id");

    let invader = |room: &str, size: &str| {
        let body = json!({ "room": room, "x": 30, "y": 30, "size": size, "type": "Melee" });
        let (app, tok) = (app.clone(), tok.clone());
        async move { post_json(&app, &tok, "/api/game/create-invader", &body).await }
    };
    assert_eq!(invader("W0N0", "huge").await["error"], "invalid params");
    assert_eq!(invader("E0N0", "small").await["error"], "not owned");
    let created = invader("W0N0", "small").await;
    let inv_id = created["_id"].as_str().unwrap().to_owned();
    assert!(state.world_clone().rooms[&r1].creeps.iter().any(|c| c.owner == UserId::INVADER));
    let remove = |id: String| {
        let (app, tok) = (app.clone(), tok.clone());
        async move { post_json(&app, &tok, "/api/game/remove-invader", &json!({ "_id": id })).await }
    };
    assert_eq!(remove(inv_id.clone()).await["ok"], 1);
    assert_eq!(remove(inv_id).await["error"], "invalid object");

    for (kind, ok) in
        [(json!(5), true), (json!(5.0), true), (json!(25), false), (json!("5"), false)]
    {
        let badge = json!({
            "type": kind, "color1": "#ff0000", "color2": "#00ff00", "color3": "#0000ff", "param": 0,
        });
        let set = post_json(&app, &tok, "/api/user/badge", &json!({ "badge": badge })).await;
        assert_eq!(set.get("ok").is_some(), ok, "{set}");
    }

    for (name, status) in [
        ("nobody", StatusCode::NOT_FOUND),
        ("Invader", StatusCode::OK),
        ("Source%20Keeper", StatusCode::OK),
    ] {
        let uri = format!("/api/user/badge-svg?username={name}&border=1");
        let head = Request::head(uri).body(Body::empty()).unwrap();
        assert_eq!(http_call(app.clone(), head).await.0, status, "{name}");
    }
}

#[compio::test]
async fn negative_cpu_bucket_skips_tick_and_refills() {
    let alice = UserId(10);
    let (mut world, ..) = make_server_world(alice);
    world.users.get_mut(&alice).unwrap().cpu_bucket_milli = -1_000;
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let mut mods = std::collections::BTreeMap::new();
    mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { Memory.ran = 1; };".to_owned(),
    );
    state.upload_user_js(alice, &mods).unwrap();
    state.step_once();
    let bucket = state.world_clone().users[&alice].cpu_bucket_milli;
    assert!(bucket > -1_000 && bucket < 10_000_000, "bucket={bucket}");
    let (_, tok) = state.register_or_signin("alice").unwrap();
    let mem = get_json_auth(&build_router(state.clone()), &tok, "/api/user/memory?path=ran").await;
    assert!(mem.get("data").is_none(), "skipped tick must not run the loop: {mem:?}");
}

async fn get_json_auth(app: &axum::Router, token: &str, uri: &str) -> Value {
    let (st, resp) = http_call(
        app.clone(),
        Request::builder().uri(uri).header("x-token", token).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{uri}");
    resp
}

fn owned_structure(id: u64, x: u8, owner: Option<UserId>, data: StructureData) -> Structure {
    let mut store = Store::with_resource_capacity(ResourceType::Energy, 50);
    if matches!(data, StructureData::Extension) {
        store.add(ResourceType::Energy, 40);
    }
    Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(x, 10).unwrap(),
        owner,
        hits: 1000,
        hits_max: 1000,
        store,
        off: false,
        data,
    }
}

fn controller_data(level: u8, reservation: Option<UserId>) -> StructureData {
    StructureData::Controller {
        level,
        progress: 0,
        downgrade_time: (level > 0).then_some(50_000),
        safe_mode: None,
        safe_mode_available: 2,
        safe_mode_cooldown: None,
        upgrade_blocked: None,
        reservation: reservation.map(|user| overtick_types::Reservation { user, end_time: 900 }),
        sign: Some(overtick_types::ControllerSign {
            user: UserId(1),
            text: "kept".into(),
            time: 1,
            datetime_ms: 1,
        }),
    }
}

fn tombstone(id: u64, owner: UserId) -> overtick_types::Tombstone {
    overtick_types::Tombstone {
        id: ObjId::from_u64(id),
        pos: Pos::new(30, 30).unwrap(),
        creep_id: ObjId::from_u64(id + 1000),
        creep_name: "dead".into(),
        creep_owner: owner,
        creep_body: vec![overtick_types::BodyPartType::Move],
        creep_ticks_to_live: Some(1),
        creep_saying: None,
        power_creep: None,
        death_time: 90,
        decay_time: 5000,
        store: Store::default(),
    }
}

fn ruins_of(world: &World, room: RoomName) -> Vec<overtick_types::Ruin> {
    world.rooms[&room].ruins.clone()
}

/// Official `utils.js` `respawnUser`.
#[test]
fn respawn_ruins_only_own_structures_deletes_power_creeps_keeps_orders() {
    use overtick_types::{
        BodyPartType, Creep, MarketOrder, OrderType, PowerClass, PowerCreepAccount,
    };

    let (alice, bob) = (UserId(1), UserId(2_000));
    let r0: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(alice, "alice");
    world.register_user(bob, "bob");
    let mut room = RoomState::empty(r0, Terrain::plain());
    room.structures.push(owned_structure(1, 5, Some(alice), controller_data(3, None)));
    room.structures.push(owned_structure(2, 6, Some(alice), StructureData::Extension));
    room.structures.push(owned_structure(3, 7, None, StructureData::Road { next_decay_time: 500 }));
    room.structures.push(owned_structure(
        4,
        8,
        None,
        StructureData::Container { next_decay_time: 500 },
    ));
    room.structures.push(owned_structure(5, 9, Some(bob), StructureData::Extension));
    room.creeps.push(Creep::new(
        ObjId::from_u64(6),
        "a",
        alice,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Move],
    ));
    room.tombstones.push(tombstone(7, alice));
    room.tombstones.push(tombstone(8, bob));
    world.insert_room(room);
    let pc_id = ObjId::from_u64(50);
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "Op".into(),
            owner: alice,
            class: PowerClass::Operator,
            level: 20,
            hits_max: 2000,
            store_capacity: 200,
            powers: std::collections::BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );
    let order_id = ObjId::from_u64(60);
    world.orders.insert(
        order_id,
        MarketOrder {
            id: order_id,
            user: Some(alice),
            order_type: OrderType::Buy,
            resource_type: ResourceType::Energy,
            room_name: Some(r0),
            price_milli: 10_000,
            total_amount: 100,
            remaining_amount: 100,
            amount: 100,
            active: true,
            created: 1,
        },
    );
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    state.respawn_user(alice).unwrap();

    let w = state.world_clone();
    let room = &w.rooms[&r0];
    let types: Vec<_> = room.structures.iter().map(|s| (s.id.raw(), s.owner)).collect();
    assert_eq!(types, vec![(1, None), (3, None), (4, None), (5, Some(bob))]);
    let StructureData::Controller { level, sign, safe_mode_available, .. } =
        &room.structures[0].data
    else {
        panic!("controller");
    };
    assert_eq!((*level, *safe_mode_available), (0, 0));
    assert!(sign.is_some(), "respawnUser leaves the sign");
    let ruins = ruins_of(&w, r0);
    assert_eq!(ruins.len(), 1);
    assert_eq!(ruins[0].structure_id, ObjId::from_u64(2));
    assert_eq!(ruins[0].structure_owner, None);
    assert_eq!(ruins[0].decay_time, 100 + 500_000);
    assert_eq!(ruins[0].store.amount(ResourceType::Energy), 40);
    assert!(room.creeps.is_empty());
    assert_eq!(room.tombstones.iter().map(|t| t.creep_owner).collect::<Vec<_>>(), vec![bob]);
    assert!(!w.power_creeps.contains_key(&pc_id));
    assert!(w.orders.contains_key(&order_id));
}

#[test]
fn the_rules_of_a_world_are_saved_with_it() {
    let db = std::env::temp_dir().join(format!("overtick-world-rules-{}.redb", std::process::id()));
    let open = |world| {
        let store = overtick_server::WorldStore::open(&db).unwrap();
        ServerState::new(world, Some(store), ServerConfig::default()).unwrap()
    };
    let (alice, name): (_, RoomName) = (UserId(1), "W1N1".parse().unwrap());
    let mut world = World::new(100);
    world.rules.start.safe_mode = 50;
    world.rules.start.level = 6;
    world.mod_state = vec![7];
    let rules = world.rules;
    world.register_user(alice, "alice");
    let mut room = RoomState::empty(name, Terrain::plain());
    room.structures.push(owned_structure(1, 5, None, controller_data(0, None)));
    world.insert_room(room);
    let state = open(world);
    state.place_spawn(alice, name, Pos::new(25, 25).unwrap(), None).unwrap();
    assert_eq!(state.world_clone().rooms[&name].safe_mode_owner(149), Some(alice));
    assert_eq!(state.world_clone().rooms[&name].safe_mode_owner(150), None);
    state.step_once();
    let controller = state.world_clone().rooms[&name].controller().unwrap().data.clone();
    assert!(matches!(
        controller,
        StructureData::Controller { level: 6, downgrade_time: Some(_), .. }
    ));
    state.flush_snapshot().unwrap();
    drop(state);
    let state = open(World::new(1));
    assert_eq!(state.world_clone().rules, rules);
    assert_eq!(state.world_clone().mod_state, [7]);
    state.sync_world_snapshot(World::new(1));
    state.flush_snapshot().unwrap();
    drop(state);
    assert_eq!(open(World::new(1)).world_clone().rules, World::new(1).rules);
    std::fs::remove_file(&db).unwrap();
}

/// Official `game.js` `place-spawn`.
#[test]
fn place_spawn_checks_only_controller_and_ruins_owned_structures() {
    use overtick_types::{BodyPartType, ConstructionSite, Creep, DroppedResource, StructureType};

    let (alice, bob) = (UserId(1), UserId(2_000));
    let (r0, r1): (RoomName, RoomName) = ("W0N0".parse().unwrap(), "W1N0".parse().unwrap());
    let mut world = World::new(100);
    world.register_user(alice, "alice");
    world.register_user(bob, "bob");
    let mut room = RoomState::empty(r0, Terrain::plain());
    room.sources.push(Source {
        id: ObjId::from_u64(9),
        pos: Pos::new(40, 40).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 90_000,
    });
    room.structures.push(owned_structure(1, 5, None, controller_data(0, None)));
    room.structures.push(owned_structure(2, 6, Some(bob), StructureData::Extension));
    room.structures.push(owned_structure(3, 7, None, StructureData::Road { next_decay_time: 500 }));
    room.creeps.push(Creep::new(
        ObjId::from_u64(4),
        "k",
        UserId::SOURCE_KEEPER,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Move],
    ));
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(5),
        pos: Pos::new(21, 21).unwrap(),
        owner: bob,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(6),
        pos: Pos::new(22, 22).unwrap(),
        resource_type: ResourceType::Energy,
        amount: 10,
    });
    room.tombstones.push(tombstone(7, bob));
    world.insert_room(room);
    let mut reserved = RoomState::empty(r1, Terrain::plain());
    reserved.structures.push(owned_structure(11, 5, None, controller_data(0, Some(bob))));
    world.insert_room(reserved);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();

    assert_eq!(
        state.place_spawn(alice, r1, Pos::new(25, 25).unwrap(), None).unwrap_err().to_string(),
        overtick_server::ServerError::RoomBusy.to_string()
    );
    state.place_spawn(alice, r0, Pos::new(25, 25).unwrap(), Some("Home")).unwrap();
    let w = state.world_clone();
    let room = &w.rooms[&r0];
    assert!(room.creeps.is_empty() && room.sites.is_empty());
    assert_eq!(room.resources.len(), 1);
    assert_eq!(room.tombstones.len(), 1);
    assert!(room.structures.iter().any(|s| s.id == ObjId::from_u64(3)), "unowned road stays");
    let ruins = ruins_of(&w, r0);
    assert_eq!(ruins.len(), 1);
    assert_eq!((ruins[0].structure_owner, ruins[0].decay_time), (Some(bob), 100 + 100_000));
    assert_eq!(ruins[0].store.amount(ResourceType::Energy), 40);
    assert_eq!(room.sources[0].invader_harvested, 0);
    assert_eq!(w.invader_goal[&r0], 1_000_000);
    let StructureData::Controller { level, downgrade_time, safe_mode, .. } =
        room.structures[0].data
    else {
        panic!("controller");
    };
    assert_eq!((level, downgrade_time, safe_mode), (1, None, Some(100 + 20_000)));

    state.step_once();
    let w = state.world_clone();
    let StructureData::Controller { downgrade_time, .. } = w.rooms[&r0].structures[0].data else {
        panic!("controller");
    };
    assert!(downgrade_time.is_some(), "the first controller tick sets downgradeTime");
}

/// Official `processor.js` null-key `actionLog` and logged actions, stronghold `decayTime`, and effect `duration`.
#[test]
fn room_objects_carry_null_action_logs_decay_time_and_effect_durations() {
    use overtick_engine::{LoggedActionKind, Room};
    use overtick_types::{BodyPartType, Creep, Effect, EffectId, Say};

    let r0: RoomName = "W0N0".parse().unwrap();
    let mut room = Room::from(RoomState::empty(r0, Terrain::plain()));
    room.structures.push(owned_structure(1, 5, None, controller_data(0, None)));
    room.structures.push(owned_structure(2, 6, Some(UserId(1)), StructureData::Tower));
    room.structures.push(owned_structure(
        3,
        7,
        Some(UserId(1)),
        StructureData::Lab { cooldown_time: 0 },
    ));
    room.structures.push(owned_structure(
        4,
        8,
        Some(UserId::INVADER),
        StructureData::InvaderCore {
            level: 2,
            deploy_time: None,
            template_name: None,
            deposit_type: None,
            spawning: None,
            stronghold_id: None,
            next_expand_time: None,
        },
    ));
    let mut creep = Creep::new(
        ObjId::from_u64(5),
        "c",
        UserId(1),
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Move],
    );
    creep.say = Some(Say { message: "hi".into(), is_public: true });
    room.creeps.push(creep);
    room.effects.insert(
        ObjId::from_u64(4),
        [
            Effect { id: EffectId::COLLAPSE_TIMER, level: 0, end_time: 75_100 },
            Effect { id: EffectId::INVULNERABILITY, level: 0, end_time: 5_100 },
        ]
        .into_iter()
        .collect(),
    );
    room.effects.insert(
        ObjId::from_u64(1),
        [Effect { id: EffectId::INVULNERABILITY, level: 0, end_time: 5_100 }].into_iter().collect(),
    );
    let lab = Pos::new(8, 8).unwrap();
    room.log_action(ObjId::from_u64(3), LoggedActionKind::RunReaction { lab1: lab, lab2: lab });
    room.log_action(ObjId::from_u64(5), LoggedActionKind::Healed { by: lab });

    let prev = overtick_server::serialize_room_objects(&room);
    let obj =
        |m: &overtick_server::diff::ObjectMap, id: u64| m[&ObjId::from_u64(id).to_string()].clone();
    let tower = obj(&prev, 2);
    assert!(["attack", "heal", "repair"].iter().all(|k| tower["actionLog"][*k].is_null()));
    assert_eq!(tower["actionLog"].as_object().unwrap().len(), 3);
    assert_eq!(obj(&prev, 3)["actionLog"].as_object().unwrap().len(), 2);
    assert_eq!(obj(&prev, 3)["actionLog"]["runReaction"]["y2"], 8);
    assert_eq!(obj(&prev, 5)["actionLog"]["healed"]["x"], 8);
    assert_eq!(obj(&prev, 5)["actionLog"]["say"]["message"], "hi");
    assert!(obj(&prev, 5)["actionLog"]["harvest"].is_null());
    let core = obj(&prev, 4);
    assert_eq!(core["decayTime"], 75_100);
    let core_effect = |id: u16| {
        core["effects"].as_array().unwrap().iter().find(|e| e["effect"] == id).unwrap().clone()
    };
    assert_eq!(core_effect(1002)["duration"], 75_000);
    assert_eq!(core_effect(1002)["power"], 1002);
    assert_eq!(core_effect(1001)["duration"], 5_000);
    assert_eq!(core_effect(1001)["power"], 1001);
    assert_eq!(core["actionLog"].as_object().unwrap().len(), 4);
    let ctrl = obj(&prev, 1);
    assert_eq!(ctrl["effects"][0]["duration"], 5_000);
    assert!(ctrl["effects"][0].get("power").is_none());

    room.creeps[0].say = None;
    let next = overtick_server::serialize_room_objects(&room);
    let diff = overtick_server::compute_object_diff(&prev, &next);
    let patch = &diff[ObjId::from_u64(5).to_string().as_str()];
    assert!(patch["actionLog"].is_object(), "never `actionLog: null`: {patch:?}");
    assert!(patch["actionLog"]["say"].is_null());
}

fn drain_frames(rx: &mut ClientRx) -> Vec<Value> {
    let mut out = Vec::new();
    while let Some(msg) = rx.try_recv() {
        let mut bytes = msg.into_bytes();
        out.push(simd_json::to_owned_value(&mut bytes).unwrap());
    }
    out
}

/// Official `rooms.js`: first frame shape, flags every tick, over-limit subscriptions resume.
#[test]
fn room_frames_resend_flags_and_resume_limited_subscriptions() {
    let alice = UserId(1);
    let (mut world, r1, r2) = make_server_world(alice);
    let r3: RoomName = "W1N0".parse().unwrap();
    world.insert_room(RoomState::empty(r3, Terrain::plain()));
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    state
        .create_flag_direct(
            alice,
            r1,
            Pos::new(10, 10).unwrap(),
            "F1",
            overtick_types::Color::Red,
            overtick_types::Color::Red,
        )
        .unwrap();
    let cid = state.alloc_client_id();
    let (tx1, mut rx1) = client_channel();
    let (tx2, _rx2) = client_channel();
    let (tx3, mut rx3) = client_channel();

    let first =
        state.subscribe_room_for_user(cid, Some(alice), r1, "room:W0N0".into(), tx1).unwrap();
    assert!(first.get("gameTime").is_none() && first.get("visual").is_none());
    assert_eq!(first["flags"], "F1~1~1~10~10");
    state.subscribe_room_for_user(cid, Some(alice), r2, "room:E0N0".into(), tx2).unwrap();
    assert_eq!(
        state.subscribe_room_for_user(cid, Some(alice), r3, "room:W1N0".into(), tx3),
        Err("subscribe limit reached")
    );

    for _ in 0..2 {
        state.step_once();
        let frames = drain_frames(&mut rx1);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0][1]["flags"], "F1~1~1~10~10", "flags are sent every tick");
        let limited = drain_frames(&mut rx3);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0][0], "err@room:W1N0");
    }

    state.unsubscribe_room(cid, r2);
    state.step_once();
    let resumed = drain_frames(&mut rx3);
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0][0], "room:W1N0");
    assert!(resumed[0][1].get("gameTime").is_none(), "resumed with a full snapshot");
    assert!(resumed[0][1]["objects"].is_object());
    state.step_once();
    assert!(drain_frames(&mut rx3)[0][1]["gameTime"].is_u64());
}

#[test]
fn console_without_code_draws_on_the_players_bucket() {
    let user = UserId(5);
    let mut world = World::new(1);
    world.register_user(user, "codeless");
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let bucket = || state.with_world(|w| w.users[&user].cpu_bucket()).unwrap();
    let before = bucket();
    state.queue_console(user, "while (Game.cpu.getUsed() < 60);".to_owned()).unwrap();
    state.step_once();
    assert!(bucket() < before - 30.0, "{before} -> {}", bucket());
}

/// Official `POST /user/memory` runs as a hidden console expression in the next tick.
#[compio::test]
async fn memory_edits_apply_at_tick_boundary_with_official_semantics() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());
    state.set_user_password(alice, "pw").unwrap();
    let (_, tok) = state.signin_with_password("alice", "pw").unwrap();
    let mut mods = std::collections::BTreeMap::new();
    mods.insert(
        "main".to_owned(),
        "module.exports.loop = function() { Memory.seen = Memory.http; };".to_owned(),
    );
    state.upload_user_js(alice, &mods).unwrap();

    let uri = "/api/user/memory";
    assert_eq!(
        post_json(&app, &tok, uri, &json!({ "value": { "http": 1, "arr": [1] } })).await["ok"],
        1
    );
    assert!(state.raw_memory(alice).is_empty(), "queued until the tick boundary");
    state.step_once();
    let mem = |state: &ServerState| {
        let mut raw = state.raw_memory(alice);
        simd_json::to_owned_value(&mut raw).unwrap()
    };
    assert_eq!(mem(&state)["seen"], 1, "the bot sees the edit in the same tick");

    post_json(&app, &tok, uri, &json!({ "path": "missing.child", "value": 5 })).await;
    post_json(&app, &tok, uri, &json!({ "path": "arr.2", "value": 7 })).await;
    state.step_once();
    assert!(mem(&state).get("missing").is_none(), "a missing parent makes the expression throw");
    assert_eq!(mem(&state)["arr"], json!([1, null, 7]));

    post_json(&app, &tok, uri, &json!({ "value": "ab" })).await;
    state.step_once();
    assert_eq!(mem(&state)["0"], "a");
    assert_eq!(mem(&state)["1"], "b");

    let big = "x".repeat(1024 * 1024);
    assert_eq!(
        post_json(&app, &tok, uri, &json!({ "value": big })).await["error"],
        "memory size is too large"
    );
}

/// Badges, notify prefs, messages and branch timestamps survive a restart.
#[test]
fn user_extras_persist_across_restart() {
    let tmp_dir = std::env::temp_dir().join(format!("overtick-extras-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("world.redb");
    let (alice, bob) = (UserId(1), UserId(2_000));
    let (mut world, ..) = make_server_world(alice);
    world.register_user(bob, "bob");

    let state =
        ServerState::new(world, Some(WorldStore::open(&db_path).unwrap()), ServerConfig::default())
            .unwrap();
    state.set_user_badge(alice, json!({ "type": 3, "color1": "#ff0000" }));
    state.set_user_notify_prefs(alice, json!({ "disabled": true }));
    let msg_id = state.send_user_message(bob, alice, "hello");
    let mut mods = std::collections::BTreeMap::new();
    let main = "const at = module.timestamp; module.exports.loop = () => console.log(at, require.timestamp);";
    mods.insert("main".to_owned(), main.to_owned());
    state.upload_user_js(alice, &mods).unwrap();
    let branch = state.active_branch_name(alice);
    let ts = state.branch_timestamp(alice, &branch);
    assert!(ts > 0);
    state.step_once();
    assert_eq!(state.recent_logs(alice), [format!("{ts} {ts}")]);
    state.flush_snapshot().unwrap();
    drop(state);

    let state = ServerState::new(
        World::new(1),
        Some(WorldStore::open(&db_path).unwrap()),
        ServerConfig::default(),
    )
    .unwrap();
    assert_eq!(state.user_badge(alice)["color1"], "#ff0000");
    assert_eq!(state.user_notify_prefs(alice)["disabled"], true);
    assert_eq!(state.unread_message_count(alice), 1);
    assert_eq!(state.list_user_messages(alice, bob)[0].id, msg_id);
    assert_eq!(state.branch_timestamp(alice, &branch), ts);
    state.step_once();
    assert_eq!(state.recent_logs(alice), [format!("{ts} {ts}")]);
    let cloned =
        state.clone_user_branch(&turn(&state, alice), Some(&branch), "prod", None).unwrap();
    state.set_active_branch(&turn(&state, alice), "prod", false).unwrap();
    state.step_once();
    assert_eq!(state.recent_logs(alice).last(), Some(&format!("{cloned} {cloned}")));
    assert_ne!(state.send_user_message(bob, alice, "again"), msg_id, "message ids keep counting");
    drop(state);

    // Nothing saved the world after the switch, as in a crash.
    let store = Some(WorldStore::open(&db_path).unwrap());
    let state = ServerState::new(World::new(1), store, ServerConfig::default()).unwrap();
    state.step_once();
    assert_eq!(state.recent_logs(alice), [format!("{cloned} {cloned}")]);
    assert_eq!(state.branch_timestamp(alice, &branch), ts);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

async fn get_raw(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    http_call(app.clone(), Request::builder().uri(uri).body(Body::empty()).unwrap()).await
}

async fn post_anon(app: &axum::Router, uri: &str, body: &Value) -> Value {
    let (st, resp) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{uri}");
    resp
}

#[compio::test]
async fn http_backend_parity_rooms_names_queries_and_registration() {
    let alice = UserId(10);
    let (mut world, ..) = make_server_world(alice);
    let mut stronghold = world.rooms[&"W0N0".parse().unwrap()].state.clone();
    stronghold.name = "E5N5".parse().unwrap();
    for structure in &mut stronghold.structures {
        structure.owner = Some(UserId::INVADER);
    }
    world.insert_room(stronghold);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());

    // POST /api/game/rooms returns encoded terrain docs for existing rooms only.
    let rooms = post_anon(&app, "/api/game/rooms", &json!({ "rooms": ["W0N0", "W9N9"] })).await;
    assert_eq!(rooms["rooms"].as_array().map(Vec::len), Some(1));
    assert_eq!(rooms["rooms"][0]["room"], "W0N0");
    assert_eq!(rooms["rooms"][0]["type"], "terrain");
    assert_eq!(rooms["rooms"][0]["terrain"].as_str().map(str::len), Some(2500));
    let bad = post_anon(&app, "/api/game/rooms", &json!({ "rooms": ["w0n0"] })).await;
    assert_eq!(bad["error"], "invalid rooms");

    // Malformed / missing query parameters answer JSON errors, not axum 400 text.
    let (st, terr) = get_raw(&app, "/api/game/room-terrain").await;
    assert_eq!((st, terr["error"].as_str()), (StatusCode::OK, Some("invalid room")));
    let (st, uname) = get_raw(&app, "/api/register/check-username").await;
    assert_eq!((st, uname["error"].as_str()), (StatusCode::OK, Some("invalid username")));
    let (st, rooms_q) = get_raw(&app, "/api/user/rooms").await;
    assert_eq!((st, rooms_q["ok"].as_u64()), (StatusCode::OK, Some(1)));
    let (st, dup) = get_raw(&app, "/api/game/market/orders?resourceType=a&resourceType=b").await;
    assert_eq!((st, dup["error"].as_str()), (StatusCode::OK, Some("invalid params")));

    // Unknown rooms: empty official shapes.
    let ov = get_json(&app, "/api/game/room-overview?room=E50N50").await;
    assert_eq!((ov["ok"].as_u64(), ov["owner"].is_null()), (Some(1), true));
    let ov = get_json(&app, "/api/game/room-overview?room=W0N0").await;
    assert_eq!(ov["owner"], json!({ "username": "alice", "badge": state.user_badge(alice) }));
    let ov = get_json(&app, "/api/game/room-overview?room=E5N5").await;
    assert_eq!(ov["owner"]["username"], "Invader");
    assert_eq!(get_json(&app, "/api/game/room-status").await["room"], json!({}));

    // Registration: official username regex, no e-mail fallback, built-in names reserved.
    for body in [
        json!({ "email": "secret.person@example.com", "password": "pw" }),
        json!({ "username": "a b/c", "password": "pw" }),
        json!({ "username": "ab", "password": "pw" }),
        json!({ "username": "invader", "password": "pw" }),
        json!({ "username": "Screeps", "password": "pw" }),
    ] {
        let resp = post_anon(&app, "/api/register/submit", &body).await;
        assert_eq!(resp["error"], "invalid username", "{body:?}");
    }
    let resp = post_anon(
        &app,
        "/api/register/submit",
        &json!({ "username": "Bob_2-x", "email": "not-an-email", "password": "pw" }),
    )
    .await;
    assert_eq!(resp["error"], "invalid email");
    let bob = post_anon(
        &app,
        "/api/register/submit",
        &json!({ "username": "Bob_2-x", "password": "pw" }),
    )
    .await;
    let bob_tok = bob["token"].as_str().unwrap().to_owned();

    // /api/version counts only accounts running code (not bare registrations).
    assert_eq!(get_json(&app, "/api/version").await["users"], 0);
    let mods = std::collections::BTreeMap::from([(
        "main".to_owned(),
        "module.exports.loop = function() {};".to_owned(),
    )]);
    state.upload_user_js(alice, &mods).unwrap();
    assert_eq!(get_json(&app, "/api/version").await["users"], 1);

    // Unique-name checks use the official "name exists"; object names only for spawns.
    let (_, tok) = state.register_or_signin("alice").unwrap();
    let chk = post_json(
        &app,
        &tok,
        "/api/game/check-unique-object-name",
        &json!({ "type": "spawn", "name": "Spawn1" }),
    )
    .await;
    assert_eq!(chk["error"], "name exists");
    let chk = post_json(
        &app,
        &tok,
        "/api/game/check-unique-object-name",
        &json!({ "type": "flag", "name": "x" }),
    )
    .await;
    assert_eq!(chk["error"], "invalid params");

    // Flag names are stored verbatim (no trim) and may contain `|`, `~`, `,`, `;`.
    let name = " a|b~c,d; ";
    let cf = post_json(
        &app,
        &tok,
        "/api/game/create-flag",
        &json!({ "room": "W0N0", "x": 5, "y": 5, "name": name, "color": 1, "secondaryColor": 2 }),
    )
    .await;
    assert_eq!(cf["ok"], 1, "{cf:?}");
    assert!(state.world_clone().flags.contains_key(&(alice, name.into())));
    let chk =
        post_json(&app, &tok, "/api/game/check-unique-flag-name", &json!({ "name": name })).await;
    assert_eq!(chk["error"], "name exists");
    let long = "x".repeat(61);
    let cf = post_json(
        &app,
        &tok,
        "/api/game/create-flag",
        &json!({ "room": "W0N0", "x": 5, "y": 6, "name": long, "color": 1, "secondaryColor": 1 }),
    )
    .await;
    assert_eq!(cf["error"], "invalid params");

    // world-start-room always answers, even when no room is owned or claimable.
    let sr = get_json_auth(&app, &bob_tok, "/api/user/world-start-room").await;
    assert_eq!(sr["room"][0], "shard0/W0N0");
}

#[compio::test]
async fn http_backend_parity_user_prefs_console_messages_money_and_power_creeps() {
    let alice = UserId(10);
    let bob = UserId(11);
    let (mut world, r1, _) = make_server_world(alice);
    world.register_user(bob, "bob");
    world.users.get_mut(&alice).unwrap().credits_milli = 10_000;
    let market =
        |sender, recipient, order: Option<u64>, amount, price| overtick_types::MarketTransaction {
            id: ObjId::default(),
            time: 5,
            sender: Some(sender),
            recipient: Some(recipient),
            resource_type: ResourceType::Energy,
            amount,
            from: Some(r1),
            to: Some(r1),
            order_id: order.map(ObjId::from_u64),
            order_type: None,
            order_price_milli: order.map(|_| price),
            description: None,
        };
    world.transactions.push(market(alice, bob, Some(90), 10, 500)); // sell: +5
    world.transactions.push(market(alice, bob, None, 7, 0)); // plain send: no credits
    world.transactions.push(market(bob, alice, Some(91), 2, 1000)); // buy: -2
    let pc_id = ObjId::from_u64(77);
    world.power_creeps.insert(
        pc_id,
        overtick_types::PowerCreepAccount {
            id: pc_id,
            name: "op".into(),
            owner: alice,
            class: overtick_types::PowerClass::Operator,
            level: 0,
            hits_max: 1000,
            store_capacity: 100,
            powers: std::collections::BTreeMap::new(),
            spawn_cooldown_time: None,
            delete_time: None,
            room: Some(r1),
        },
    );
    world.rooms.get_mut(&r1).unwrap().power_creeps.push(overtick_types::PowerCreep {
        id: pc_id,
        name: "op".into(),
        owner: alice,
        class: overtick_types::PowerClass::Operator,
        pos: Pos::new(10, 11).unwrap(),
        level: 0,
        hits: 900,
        hits_max: 1000,
        age_time: 4000,
        store: Store::default(),
        powers: std::collections::BTreeMap::new(),
        say: None,
    });
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());
    let (_, tok) = state.register_or_signin("alice").unwrap();

    // Power creep list merges the live room object.
    let pcs = get_json_auth(&app, &tok, "/api/game/power-creeps/list").await;
    let pc = &pcs["list"][0];
    assert_eq!(
        (pc["room"].as_str(), pc["x"].as_u64(), pc["y"].as_u64()),
        (Some("W0N0"), Some(10), Some(11))
    );
    assert_eq!((pc["hits"].as_u64(), pc["ageTime"].as_u64()), (Some(900), Some(4000)));
    assert_eq!(pc["storeCapacity"], 100);

    // Money history: only credit-moving deals, each with its own post-deal balance.
    let mh = get_json_auth(&app, &tok, "/api/user/money-history?page=abc").await;
    let rows = mh["list"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0]["type"].as_str(), rows[0]["change"].as_f64()),
        (Some("market.buy"), Some(-2.0))
    );
    assert_eq!(rows[0]["balance"].as_f64(), Some(10.0));
    assert_eq!(
        (rows[1]["type"].as_str(), rows[1]["balance"].as_f64()),
        (Some("market.sell"), Some(12.0))
    );
    assert!(rows[0]["date"].as_str().is_some_and(|d| d.ends_with('Z') && d.len() == 24));

    // notify-prefs merges only the official keys with coercion and whitelists.
    let np = json!({ "disabled": 1, "foo": "bar", "interval": "60", "errorsInterval": 7 });
    assert_eq!(post_json(&app, &tok, "/api/user/notify-prefs", &np).await["ok"], 1);
    let np = json!({ "sendOnline": true });
    assert_eq!(post_json(&app, &tok, "/api/user/notify-prefs", &np).await["ok"], 1);
    let me = get_json_auth(&app, &tok, "/api/auth/me").await;
    assert_eq!(
        me["notifyPrefs"],
        json!({ "sendOnline": true, "errorsInterval": 0, "disabled": true, "interval": 60 })
    );

    // Console: 1024-char JSON limit; a full queue is reported instead of silently dropped.
    let big = json!({ "expression": "x".repeat(1023) });
    assert_eq!(
        post_json(&app, &tok, "/api/user/console", &big).await["error"],
        "expression size is too large"
    );
    let ok = json!({ "expression": "x".repeat(1022) });
    assert_eq!(post_json(&app, &tok, "/api/user/console", &ok).await["ok"], 1);
    for _ in 1..32 {
        assert_eq!(
            post_json(&app, &tok, "/api/user/console", &json!({ "expression": "1" })).await["ok"],
            1
        );
    }
    let full = post_json(&app, &tok, "/api/user/console", &json!({ "expression": "1" })).await;
    assert!(full.get("error").is_some(), "{full:?}");

    // Messages: newest 100 in the list, ISO dates, index ordered by recency.
    let carol = state.register_or_signin("carol").unwrap().0;
    for i in 0..105 {
        state.send_user_message(bob, alice, &format!("m{i}"));
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    state.send_user_message(carol, alice, "latest");
    let list = get_json_auth(&app, &tok, "/api/user/messages/list?respondent=u11").await;
    let msgs = list["messages"].as_array().unwrap();
    assert_eq!(
        (msgs.len(), msgs[0]["text"].as_str(), msgs[99]["text"].as_str()),
        (100, Some("m5"), Some("m104"))
    );
    assert!(msgs[0]["date"].as_str().is_some_and(|d| d.ends_with('Z')));
    let index = get_json_auth(&app, &tok, "/api/user/messages/index").await;
    let order: Vec<&str> =
        index["messages"].as_array().unwrap().iter().filter_map(|m| m["_id"].as_str()).collect();
    assert_eq!(order, [format!("u{}", carol.0), "u11".to_owned()]);
}

#[compio::test]
async fn backend_3_3_3_input_hardening() {
    let alice = UserId(10);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let app = build_router(state.clone());
    let (_, bob) = state.register_or_signin("bob").unwrap();
    let (_, alice_tok) = state.register_or_signin("alice").unwrap();
    let error = |v: Value| v["error"].as_str().unwrap_or("").to_owned();
    let post = |uri: &'static str, body: Value| {
        let (app, bob) = (app.clone(), bob.clone());
        async move { post_json(&app, &bob, uri, &body).await }
    };

    // add-object-intent: only the client's manual actions, on `room` or a hex id, params first.
    for body in [
        json!({ "room": "E0N0", "_id": "room", "name": "createFlag", "intent": {} }),
        json!({ "room": "E0N0", "_id": "room", "name": "cancelSpawning", "intent": {} }),
        json!({ "room": "E0N0", "_id": "not-hex", "name": "suicide" }),
        json!({ "room": "E0N0", "_id": 5, "name": "suicide" }),
    ] {
        assert_eq!(error(post("/api/game/add-object-intent", body).await), "invalid params");
    }
    let body = json!({ "room": "sim", "_id": "room", "name": "suicide" });
    assert_eq!(error(post("/api/game/add-object-intent", body).await), "invalid room");

    // Strict room names; only the advertised `shard0/` prefix is taken.
    for room in ["sim", "x/E0N0", "e0n0"] {
        let body = json!({ "room": room, "x": 25, "y": 25 });
        assert_eq!(error(post("/api/game/place-spawn", body).await), "invalid params", "{room}");
        let body = json!({ "room": room, "x": 25, "y": 25, "size": "small", "type": "Melee" });
        assert_eq!(error(post("/api/game/create-invader", body).await), "invalid params", "{room}");
    }

    // create-construction and create-flag: params before the room, wrong types are params errors.
    let site = |room: &str, x: Value, st: Value, name: Value| json!({ "room": room, "x": x, "y": 25, "structureType": st, "name": name });
    for body in [
        site("sim", json!(0), json!("road"), Value::null()),
        site("E0N0", json!(25), json!(5), Value::null()),
        site("E0N0", json!(25), json!("road"), json!(7)),
        site("E0N0", json!("25.5"), json!("road"), Value::null()),
    ] {
        assert_eq!(error(post("/api/game/create-construction", body).await), "invalid params");
    }
    let body = site("sim", json!("25"), json!("road"), Value::null());
    assert_eq!(error(post("/api/game/create-construction", body).await), "invalid room");
    let flag = |room: &str, x: Value, name: Value| json!({ "room": room, "x": x, "y": 20, "name": name, "color": 1, "secondaryColor": 1 });
    for body in [flag("E0N0", json!("20"), json!("F")), flag("E0N0", json!(20), Value::null())] {
        assert_eq!(error(post("/api/game/create-flag", body).await), "invalid params");
    }
    assert_eq!(
        error(post("/api/game/create-flag", flag("sim", json!(20), json!("F"))).await),
        "invalid room"
    );

    // map-stats: authenticated, `statName` like `owner0` within 32 chars, `rooms` an array.
    let (st, _) = http_call(
        app.clone(),
        Request::builder()
            .method("POST")
            .uri("/api/game/map-stats")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "rooms": [], "statName": "owner0" }).encode()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let long = format!("{}0", "a".repeat(32));
    for body in [
        json!({ "rooms": [], "statName": "owner" }),
        json!({ "rooms": [], "statName": "0owner" }),
        json!({ "rooms": [], "statName": long }),
        json!({ "rooms": "W0N0", "statName": "owner0" }),
    ] {
        assert_eq!(error(post("/api/game/map-stats", body).await), "invalid params");
    }
    let stats = post("/api/game/map-stats", json!({ "rooms": ["W0N0"], "statName": "owner0" }));
    assert_eq!(stats.await["stats"]["W0N0"]["own"]["level"], 1);

    // Wrong-typed ids are coerced like `""+id`, not refused as bad JSON.
    assert_eq!(error(post("/api/user/messages/mark-read", json!({ "id": 5 })).await), "invalid id");
    let notify = |id: Value| json!({ "_id": id, "enabled": false });
    assert_eq!(
        error(post("/api/game/set-notify-when-attacked", notify(json!(5))).await),
        "invalid id"
    );

    // An ownerless object answers to the room's controller owner.
    let source = notify(json!(ObjId::from_u64(1).to_string()));
    assert_eq!(
        error(post("/api/game/set-notify-when-attacked", source.clone()).await),
        "not controller owner"
    );
    let ok = post_json(&app, &alice_tok, "/api/game/set-notify-when-attacked", &source).await;
    assert!(ok.get("error").is_none(), "{ok:?}");

    assert_eq!(post("/api/user/set-steam-visible", json!({ "visible": true })).await["ok"], 1);
}

/// Stands in for Steam: ticket `aa` is account 1, `bb` account 2, any other invalid.
async fn fake_steam() -> String {
    use axum::{extract::RawQuery, routing::get};
    let answer = |RawQuery(query): RawQuery| async move {
        let query = query.unwrap_or_default();
        if !query.contains("key=secret&appid=464350&") {
            return (StatusCode::FORBIDDEN, "<html>Forbidden</html>".to_owned());
        }
        let params = |id| json!({ "response": { "params": { "result": "OK", "steamid": id } } });
        let body = match query.rsplit_once("ticket=").map(|(_, t)| t) {
            Some("aa" | "a1" | "a2" | "a3") => params("76561198000000001"),
            Some("bb") => params("76561198000000002"),
            _ => json!({ "response": { "error": { "errorcode": 101 } } }),
        };
        (StatusCode::OK, body.encode())
    };
    let app = axum::Router::new().route("/ISteamUserAuth/AuthenticateUserTicket/v1/", get(answer));
    let listener = compio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    compio::runtime::spawn(async move { cyper_axum::serve(listener, app).await }).detach();
    url
}

#[test]
fn beside_steam_nobody_signs_in_with_a_password() {
    let db = std::env::temp_dir().join(format!("overtick-steam-only-{}.redb", std::process::id()));
    let start = |steam| {
        let config = ServerConfig { steam, ..ServerConfig::default() };
        let store = WorldStore::open(&db).unwrap();
        ServerState::new(World::new(1), Some(store), config).unwrap()
    };
    let state = start(None);
    let (alice, _) = state.register_user_with_password_and_email("alice", None, "secret").unwrap();
    assert!(state.signin_with_password("alice", "secret").is_ok());
    state.flush_snapshot().unwrap();
    drop(state);

    let state = start(Some(SteamConfig::new("key".to_owned())));
    assert_eq!(state.find_user("alice"), Some(alice));
    assert!(state.signin_with_password("alice", "secret").is_err());
    assert!(state.authenticate_basic("alice", "secret").is_err());
    assert!(state.set_user_password(alice, "other").is_err());
    assert!(state.register_user_with_password_and_email("bob", None, "secret").is_err());
    assert_eq!(state.with_world(|w| w.users.len()), Some(1));
    drop(state);
    std::fs::remove_file(&db).unwrap();
}

#[compio::test]
async fn steam_ticket_creates_an_account_once_and_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("overtick-steam-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let api_url = fake_steam().await;
    let start = |key: &str| {
        let steam = SteamConfig { key: key.to_owned(), api_url: api_url.clone() };
        let config = ServerConfig { steam: Some(steam), ..ServerConfig::default() };
        let store = WorldStore::open(dir.join("world.redb")).unwrap();
        ServerState::new(World::new(1), Some(store), config).unwrap()
    };
    let sign_in = async |state: &ServerState, ticket: &str| {
        let body = json!({ "ticket": ticket, "useNativeAuth": false });
        post_anon(&build_router(state.clone()), "/api/auth/steam-ticket", &body).await
    };

    let state = start("secret");
    let app = build_router(state.clone());
    for bad in ["cc", "", "aa&steamid=1", "zz"] {
        assert_eq!(sign_in(&state, bad).await["error"], "could not authenticate", "{bad}");
    }
    state.set_registration_open(false);
    assert_eq!(sign_in(&state, "a1").await["error"], "registration is closed");
    assert_eq!(state.with_world(|w| w.users.len()), Some(0));

    state.set_registration_open(true);
    let first = sign_in(&state, "aa").await;
    assert_eq!(first["steamid"], "76561198000000001");
    let token = first["token"].as_str().unwrap();
    let me = get_json_auth(&app, token, "/api/auth/me").await;
    assert_eq!(me["username"], "");
    assert_eq!(me["steam"]["id"], "76561198000000001");
    let named = json!({ "username": "alice", "email": "Alice@example.com" });
    assert_eq!(post_json(&app, token, "/api/register/set-username", &named).await["ok"], 1);
    let me = get_json_auth(&app, token, "/api/auth/me").await;
    assert_eq!(me["email"], "alice@example.com");
    let other = sign_in(&state, "bb").await;
    let other_token = other["token"].as_str().unwrap();
    assert!(
        post_json(&app, other_token, "/api/register/set-username", &named).await["error"].is_str()
    );
    state.flush_snapshot().unwrap();
    drop((app, state));

    let state = start("secret");
    state.set_registration_open(false);
    let again = sign_in(&state, "aa").await;
    let me = get_json_auth(
        &build_router(state.clone()),
        again["token"].as_str().unwrap(),
        "/api/auth/me",
    )
    .await;
    assert_eq!(me["username"], "alice");
    assert_eq!(state.with_world(|w| w.users.len()), Some(2));
    drop(state);

    let state = start("secret");
    let app = build_router(state.clone());
    let through = async |proto: &str, token: &str, uri: &str, body: &Value| {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("x-forwarded-proto", proto)
            .header("x-token", token)
            .body(Body::from(body.encode()))
            .unwrap();
        http_call(app.clone(), request).await.1
    };
    let full = json!({ "type": "full" });
    let mut tokens = Vec::new();
    for (proto, ticket) in [("HTTP, https", "a2"), ("https", "a3")] {
        let ticket = json!({ "ticket": ticket });
        let signed_in = through(proto, "", "/api/auth/steam-ticket", &ticket).await;
        tokens.push(signed_in["token"].as_str().unwrap().to_owned());
    }
    assert_eq!(sign_in(&state, "A2").await["error"], "could not authenticate", "used before");
    drop((app, state));
    // Whoever read the first one could use it over HTTPS, and after a restart.
    let state = start("secret");
    let app = build_router(state.clone());
    let make = async |token: &str| post_json(&app, token, "/api/user/auth-token", &full).await;
    let [exposed, private] = &tokens[..] else { panic!("{tokens:?}") };
    assert!(make(exposed).await["error"].is_str() && make(private).await["token"].is_str());
    let listed = get_json_auth(&app, exposed, "/api/user/auth-token").await;
    assert!(listed.encode().contains("No new tokens here"), "{listed}");
    drop((app, state));

    assert_eq!(sign_in(&start("wrong"), "aa").await["error"], "could not reach Steam");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn endless_loops_of_several_bots_overlap() {
    let mut config = ServerConfig::default();
    // The wall-clock cap, since loops that share a busy core take longer to use up their CPU.
    config.v8_sandbox.timeout_ms = 500;
    let state = ServerState::new(World::new(1), None, config).unwrap();
    let upload = |name: &str, body: &str| {
        let (user, _) = state.register_or_signin(name).unwrap();
        let main = format!("module.exports.loop = function() {{ {body} }};");
        state.upload_user_js(user, &[("main".to_owned(), main)].into()).unwrap();
        user
    };
    let hogs = ["hog1", "hog2", "hog3", "hog4"].map(|name| upload(name, "while (true) {}"));
    let good = upload("good", "console.log('ran');");
    let start = std::time::Instant::now();
    state.step_once();
    let elapsed = start.elapsed().as_millis();
    assert!((500..1500).contains(&elapsed), "4 loops of 500 ms took {elapsed} ms");
    assert_eq!(state.recent_logs(good), ["ran"]);
    for hog in hogs {
        let logs = state.recent_logs(hog);
        assert!(logs.iter().any(|l| l.contains("CPU time limit reached")), "{logs:?}");
    }
}

/// Its tick succeeds only while the other bot's tick is running too.
struct Meeting {
    tell: mpsc::Sender<()>,
    hear: mpsc::Receiver<()>,
    met: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl overtick_engine::Bot for Meeting {
    fn tick(
        &mut self,
        _: &overtick_engine::WorldSnapshot<'_>,
        _: &mut overtick_engine::IntentSink<'_>,
    ) {
        self.tell.send(()).unwrap();
        if self.hear.recv_timeout(std::time::Duration::from_secs(10)).is_ok() {
            self.met.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[test]
fn bots_outside_v8_overlap() {
    let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
    let met = std::sync::Arc::default();
    let (to_a, from_b) = mpsc::channel();
    let (to_b, from_a) = mpsc::channel();
    for (id, tell, hear) in [(10, to_b, from_b), (11, to_a, from_a)] {
        let bot = Meeting { tell, hear, met: std::sync::Arc::clone(&met) };
        state.seat_native_bot(UserId(id), &format!("bot{id}"), Box::new(bot));
    }
    state.step_once();
    assert_eq!(met.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn js_bots_see_the_terrain_of_a_new_world() {
    let user = UserId(1);
    let (world, room, ..) = make_server_world(user);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let source = "module.exports.loop = () => RawMemory.set(
        RawMemory.get() + Game.map.getRoomTerrain(Object.keys(Game.rooms)[0]).get(3, 4));";
    state.upload_user_js(user, &[("main".to_owned(), source.to_owned())].into()).unwrap();
    state.step_once();
    state.step_once();
    let mut world = state.world_clone();
    let mut walled = world.rooms[&room].clone();
    walled.terrain.set(Pos::new(3, 4).unwrap(), overtick_types::TileTerrain::Wall);
    world.insert_room(walled);
    state.sync_world_snapshot(world);
    state.step_once();
    assert_eq!(String::from_utf8(state.raw_memory(user)).unwrap(), "001");
}

/// Tells from when to when it ran, in ms since 1970 as `Date.now()`.
struct Napping(std::sync::Arc<std::sync::Mutex<[f64; 2]>>);

impl overtick_engine::Bot for Napping {
    fn tick(
        &mut self,
        _: &overtick_engine::WorldSnapshot<'_>,
        _: &mut overtick_engine::IntentSink<'_>,
    ) {
        let now = || SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs_f64() * 1e3;
        let start = now();
        std::thread::sleep(Duration::from_millis(300));
        *self.0.lock().unwrap() = [start, now()];
    }
}

struct Reader(std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>);

impl overtick_engine::Bot for Reader {
    fn tick(
        &mut self,
        world: &overtick_engine::WorldSnapshot<'_>,
        sink: &mut overtick_engine::IntentSink<'_>,
    ) {
        let mut seen = self.0.lock().unwrap();
        seen.push(world.foreign_segment().map(|segment| segment.data.clone()));
        let id = if seen.len() == 1 { 5 } else { 6 };
        sink.set_active_foreign_segment(Some("alice".to_owned()), Some(id)).unwrap();
    }
}

#[test]
fn only_js_bots_see_a_public_segment_that_was_never_written() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let source = "module.exports.loop = () => {
        RawMemory.setPublicSegments([5, 6]); RawMemory.segments[6] = 'news';
        RawMemory.setActiveForeignSegment('alice', 5);
        console.log(JSON.stringify(RawMemory.foreignSegment)); };";
    state.upload_user_js(alice, &[("main".to_owned(), source.to_owned())].into()).unwrap();
    let seen = std::sync::Arc::default();
    state.seat_native_bot(UserId(11), "bob", Box::new(Reader(std::sync::Arc::clone(&seen))));
    for _ in 0..3 {
        state.step_once();
    }
    assert_eq!(*seen.lock().unwrap(), [None, None, Some("news".to_owned())]);
    assert_eq!(state.recent_logs(alice)[1], r#"{"username":"alice","id":5}"#);
}

struct Idle;

impl overtick_engine::Bot for Idle {
    fn tick(
        &mut self,
        _: &overtick_engine::WorldSnapshot<'_>,
        _: &mut overtick_engine::IntentSink<'_>,
    ) {
    }
}

#[test]
fn js_bots_do_not_wait_until_all_others_are_done() {
    let js_user = UserId(1);
    let (world, ..) = make_server_world(js_user);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let source = "module.exports.loop = () => {
        const start = Date.now(); let now; while ((now = Date.now()) < start + 50);
        RawMemory.set(start + ' ' + now); };";
    state.upload_user_js(js_user, &[("main".to_owned(), source.to_owned())].into()).unwrap();
    let other = std::sync::Arc::default();
    state.seat_native_bot(UserId(11), "bob", Box::new(Napping(std::sync::Arc::clone(&other))));
    state.seat_native_bot(UserId(12), "carol", Box::new(Idle));
    for (cpus, overlap) in [(1, false), (2, true)] {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(cpus).build().unwrap();
        pool.install(|| state.step_once());
        let memory = String::from_utf8(state.raw_memory(js_user)).unwrap();
        let (start, end) = memory.split_once(' ').unwrap();
        let [start, end] = [start, end].map(|ms| ms.parse::<f64>().unwrap());
        let [other_start, other_end] = *other.lock().unwrap();
        let times = format!("{memory} {other_start} {other_end}");
        assert_eq!(start + 1.0 < other_end && other_start < end, overlap, "{times}");
    }
}

#[test]
fn the_longest_bots_start_first() {
    let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let seat = |name: &'static str, ms: u32| {
        let (user, _) = state.register_or_signin(name).unwrap();
        let source = format!(
            "module.exports.loop = () => {{
            const start = Date.now(); while (Date.now() < start + {ms}); RawMemory.set('' + start); }};"
        );
        state.upload_user_js(user, &[("main".to_owned(), source)].into()).unwrap();
        (user, name)
    };
    let order = |users: &[(UserId, &'static str)]| {
        pool.install(|| state.step_once());
        let start = |user| String::from_utf8(state.raw_memory(user)).unwrap();
        let mut names: Vec<_> = users.iter().map(|&(user, name)| (start(user), name)).collect();
        names.sort();
        names.into_iter().map(|(_, name)| name).collect::<Vec<_>>()
    };
    let mut users = vec![seat("short", 1), seat("long", 200)];
    assert_eq!(order(&users), ["short", "long"]);
    assert_eq!(order(&users), ["long", "short"]);
    users.push(seat("new", 1));
    assert_eq!(order(&users), ["new", "long", "short"]);
}

#[test]
fn a_player_changes_the_world_while_a_bot_runs() {
    let user = UserId(1);
    let (world, room, ..) = make_server_world(user);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let met = std::sync::Arc::default();
    let (tell, started) = mpsc::channel();
    let (done, hear) = mpsc::channel();
    let bot = Meeting { tell, hear, met: std::sync::Arc::clone(&met) };
    state.seat_native_bot(user, "alice", Box::new(bot));
    std::thread::scope(|s| {
        s.spawn(|| state.step_once());
        started.recv().unwrap();
        let (pos, red) = (Pos::new(5, 5).unwrap(), overtick_types::Color::Red);
        state.create_flag_direct(user, room, pos, "F", red, red).unwrap();
        done.send(()).unwrap();
    });
    assert_eq!(met.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(state.with_world(|w| w.flags.len()), Some(1));
}

#[test]
fn world_stands_still_until_its_start() {
    let alice = UserId(1);
    let (world, room, _) = make_server_world(alice);
    let db = std::env::temp_dir().join(format!("overtick-start-{}.redb", std::process::id()));
    let start = SystemTime::now() + Duration::from_secs(3);
    let soon = WorldStart { at: start, text: "soon".to_owned() };
    let config = ServerConfig { start: Some(soon), ..ServerConfig::default() };
    let state = ServerState::new(world, Some(WorldStore::open(&db).unwrap()), config).unwrap();
    let serving = state.clone();
    std::thread::spawn(move || {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tick = Duration::from_millis(10);
        compio::runtime::Runtime::new()
            .unwrap()
            .block_on(overtick_server::serve(serving, listener, tick))
            .unwrap();
    });
    let (tx, mut rx) = client_channel();
    state.subscribe_room(state.alloc_client_id(), room, tx).unwrap();

    for x in [30, 31, 32] {
        state.respawn_user(alice).unwrap();
        state.place_spawn(alice, room, Pos::new(x, 30).unwrap(), Some("Moved")).unwrap();
    }
    let edit = MemoryEdit::Set("plan".into(), Value::from("rush"));
    state.queue_memory_edit(alice, edit).unwrap();
    let ruins = || state.with_world(|w| w.rooms[&room].ruins.len()).unwrap();
    assert_eq!(ruins(), 0, "a move before the start must not leave energy behind");
    let mut shown = false;
    while start
        .duration_since(SystemTime::now())
        .is_ok_and(|left| left > Duration::from_millis(500))
    {
        while let Some(frame) = rx.try_recv() {
            shown |= frame.contains("Moved");
        }
        assert_eq!(state.time(), 10);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(shown, "watchers must see a spawn placed before the start");
    // A copy opens while the server holds the original.
    let copy = db.with_extension("copy");
    std::fs::copy(&db, &copy).unwrap();
    let saved = WorldStore::open(&copy).unwrap();
    assert_eq!(saved.list_user_memories().unwrap(), [(alice, br#"{"plan":"rush"}"#.to_vec())]);
    let saved = saved.load_world().unwrap().unwrap();
    assert!(saved.rooms[&room].structures.iter().any(|s| s.pos == Pos::new(32, 30).unwrap()));

    let deadline = start + Duration::from_secs(20);
    while state.time() < 13 {
        assert!(SystemTime::now() < deadline, "the world never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(SystemTime::now() >= start);
    state.respawn_user(alice).unwrap();
    assert_eq!(ruins(), 1);
    for path in [db, copy] {
        std::fs::remove_file(path).unwrap();
    }
}

#[compio::test]
async fn wasm_only_runs_no_javascript_and_keeps_saved_scripts() {
    let alice = UserId(1);
    let db = std::env::temp_dir().join(format!("overtick-wasm-only-{}.redb", std::process::id()));
    let start = |wasm_only| {
        let config = ServerConfig { wasm_only, ..ServerConfig::default() };
        let (world, ..) = make_server_world(alice);
        ServerState::new(world, Some(WorldStore::open(&db).unwrap()), config).unwrap()
    };
    let script =
        |text: &str| std::collections::BTreeMap::from([("main".to_owned(), text.to_owned())]);
    let state = start(false);
    state.upload_user_js(alice, &script("console.log('saved')")).unwrap();
    state.flush_snapshot().unwrap();
    drop(state);

    let state = start(true);
    assert_eq!(state.player_count(), 0);
    let app = build_router(state.clone());
    let token = state.issue_token(alice).unwrap();
    for (uri, body) in [
        ("/api/user/code", json!({ "branch": "default", "modules": { "main": "0" } })),
        ("/api/user/console", json!({ "expression": "1" })),
        (
            "/api/user/set-active-branch",
            json!({ "branch": "default", "activeName": "activeWorld" }),
        ),
    ] {
        let answer = post_json(&app, &token, uri, &body).await;
        assert_eq!(answer["error"], "this server runs only .wasm bots", "{uri}");
    }
    let keyframe = json!({ "expression": overtick_wire::record::KEYFRAME_EXPRESSION });
    assert_eq!(post_json(&app, &token, "/api/user/console", &keyframe).await["ok"], 1);
    state.step_once();
    assert_eq!(state.recent_logs(alice), Vec::<String>::new());
    drop((app, state));

    let state = start(false);
    state.step_once();
    assert!(state.recent_logs(alice).iter().any(|l| l.contains("saved")));
    state.upload_user_wasm(alice, colony_wasm_bytes()).unwrap();
    drop(state);
    let state = start(true);
    assert!(state.seated_wasm(alice).is_some());
    state.upload_user_wasm(alice, colony_wasm_bytes()).unwrap();
    assert_eq!(state.player_count(), 1);
    drop(state);
    std::fs::remove_file(&db).unwrap();
}

#[test]
fn a_new_branch_leaves_a_wasm_bot_seated_after_a_restart() {
    let alice = UserId(1);
    let db = std::env::temp_dir().join(format!("overtick-branch-{}.redb", std::process::id()));
    let start = || {
        let (world, ..) = make_server_world(alice);
        let store = WorldStore::open(&db).unwrap();
        ServerState::new(world, Some(store), ServerConfig::default()).unwrap()
    };
    let state = start();
    state.upload_user_wasm(alice, colony_wasm_bytes()).unwrap();
    state.clone_user_branch(&turn(&state, alice), None, "notes", None).unwrap();
    state.flush_snapshot().unwrap();
    drop(state);
    let state = start();
    assert!(state.players().iter().any(|p| p.user == alice && p.bot == Some("wasm")));
    drop(state);
    std::fs::remove_file(&db).unwrap();
}

#[test]
fn players_of_the_same_wasm_are_all_seated_after_a_restart() {
    let [alice, bob, carol] = [UserId(1), UserId(2), UserId(3)];
    let db = std::env::temp_dir().join(format!("overtick-same-{}.redb", std::process::id()));
    let store = WorldStore::open(&db).unwrap();
    for (user, wasm) in [(alice, colony_wasm_bytes()), (bob, colony_wasm_bytes()), (carol, b"no")] {
        store.save_user_wasm(user, wasm).unwrap();
    }
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    let digest = overtick_server::WasmDigest::of(colony_wasm_bytes());
    let seated = [alice, bob, carol].map(|user| state.seated_wasm(user));
    assert_eq!(seated, [Some(digest.clone()), Some(digest), None]);
    assert_eq!(state.player_count(), 2);
    drop(state);
    std::fs::remove_file(&db).unwrap();
}

/// A room changed while another player signs up must not be saved as it was before.
#[test]
fn a_change_during_a_registration_is_saved() {
    let bob = UserId(1);
    let db = std::env::temp_dir().join(format!("overtick-signup-{}.redb", std::process::id()));
    let (world, room, _) = make_server_world(bob);
    let store = WorldStore::open(&db).unwrap();
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    state.flush_snapshot().unwrap();
    let signing_up = state.clone();
    let signup = std::thread::spawn(move || {
        signing_up.register_user_with_password_and_email("newbie", None, "pw").unwrap();
    });
    while state.find_user("newbie").is_none() {
        std::hint::spin_loop();
    }
    state.respawn_user(bob).unwrap();
    signup.join().unwrap();
    state.flush_snapshot().unwrap();
    let live = state.world_clone();
    drop(state);
    let saved = WorldStore::open(&db).unwrap().load_world().unwrap().unwrap();
    assert_eq!(saved.rooms[&room].structures, live.rooms[&room].structures);
    std::fs::remove_file(&db).unwrap();
}

#[test]
fn memory_edits_of_one_tick_are_bounded() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let set = |path: &str, value: Value| {
        state.queue_memory_edit(alice, MemoryEdit::Set(path.to_owned(), value))
    };
    let megabyte = || Value::from("x".repeat(1024 * 1024 - 100));
    set("a", megabyte()).unwrap();
    set("b", megabyte()).unwrap();
    assert!(set("c", megabyte()).is_err());
    state.step_once();
    assert!(state.raw_memory(alice).len() > 2_000_000);

    set("c", megabyte()).unwrap();
    state.step_once();
    assert!(state.raw_memory(alice).len() < 2 * 1024 * 1024);
    assert!(state.recent_logs(alice).iter().any(|l| l.contains("exceeded 2 MB limit")));

    state.queue_memory_edit(alice, MemoryEdit::Raw(b"not json".to_vec())).unwrap();
    set("a.b", Value::from(1)).unwrap();
    set("a", Value::from(1)).unwrap();
    state.step_once();
    assert_eq!(state.raw_memory(alice), b"not json", "an edit that throws changes nothing");
    assert!(state.recent_logs(alice).iter().any(|l| l.contains("not JSON")));

    for i in 0..100 {
        set("n", Value::from(i)).unwrap();
    }
    assert!(set("n", Value::from(100)).is_err());
    state.queue_memory_edit(alice, MemoryEdit::Replace(None)).unwrap();
    set("n", Value::from(7)).unwrap();
    state.step_once();
    assert_eq!(state.raw_memory(alice), br#"{"n":7}"#);
}

#[test]
fn a_talkative_player_loses_only_their_own_messages() {
    let (alice, bob) = (UserId(1), UserId(2_000));
    let (mut world, ..) = make_server_world(alice);
    world.register_user(bob, "bob");
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let kept = state.send_user_message(bob, alice, "hello");
    for i in 0..1_005 {
        state.send_user_message(alice, alice, &i.to_string());
    }
    assert_eq!(state.list_user_messages(alice, bob)[0].id, kept);
    let own = state.list_user_messages(alice, alice);
    assert_eq!((own.len(), own[0].text.as_str()), (1_000, "5"));
    for _ in 0..30 {
        state.send_user_message(alice, alice, &"x".repeat(100_000));
    }
    let own = state.list_user_messages(alice, alice);
    assert_eq!(own.len(), 20, "2 MiB");
    assert_eq!(state.list_user_messages(alice, bob).len(), 1);
}

#[compio::test]
async fn a_client_that_does_not_read_is_dropped() {
    let (tx, mut rx) = client_channel();
    let frame = "x".repeat(1024 * 1024);
    let mut sent = 0;
    while tx.send(frame.clone()) {
        sent += 1;
        assert!(sent < 100);
    }
    assert!(tx.is_closed());
    assert_eq!(drain_count(&mut rx), sent);

    let (tx, mut rx) = client_channel();
    for _ in 0..100 {
        assert!(tx.send(frame.clone()), "a client that keeps up stays");
        assert!(rx.try_recv().is_some());
    }
}

fn drain_count(rx: &mut ClientRx) -> usize {
    std::iter::from_fn(|| rx.try_recv()).count()
}

#[test]
fn the_code_of_a_player_is_bounded() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let script = |c: &str| {
        let source = c.repeat(15 * 1024 * 1024);
        std::collections::BTreeMap::from([(
            "notes".to_owned(),
            overtick_server::JsModule::Text(source),
        )])
    };
    for branch in ["a", "b", "c", "d"] {
        state.clone_user_branch(&turn(&state, alice), None, branch, Some(script(branch))).unwrap();
    }
    assert!(state.clone_user_branch(&turn(&state, alice), None, "e", Some(script("e"))).is_err());
    assert_eq!(state.resolve_branch(alice, Some("e")), None, "a refused branch does not show");
    state.clone_user_branch(&turn(&state, alice), None, "a", Some(script("z"))).unwrap();
    state.delete_user_branch(&turn(&state, alice), "b").unwrap();
    assert_eq!(state.branch_timestamp(alice, "b"), 0);
}

#[test]
fn queued_client_actions_are_bounded() {
    let alice = UserId(1);
    let (world, room, _) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let destroy = || {
        overtick_types::Intent::Room(overtick_types::RoomAction::DestroyStructure(ObjId::from_u64(
            2,
        )))
    };
    for _ in 0..1000 {
        state.queue_ui_intent(alice, room, destroy()).unwrap();
    }
    assert!(state.queue_ui_intent(alice, room, destroy()).is_err());
}

#[compio::test]
async fn basic_auth_signs_in_and_its_header_cannot_be_forged() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    state.set_user_password(alice, "secret").unwrap();
    let app = build_router(state);
    let ask = |name: &'static str, value: &'static str| {
        let req = Request::builder().uri("/api/auth/me").header(name, value);
        http_call(app.clone(), req.body(Body::empty()).unwrap())
    };
    // alice:secret, then alice:wrong
    let (status, me) = ask("authorization", "Basic YWxpY2U6c2VjcmV0").await;
    assert_eq!((status, me["username"].as_str()), (StatusCode::OK, Some("alice")));
    let (status, _) = ask("authorization", "Basic YWxpY2U6d3Jvbmc=").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = ask("x-overtick-basic-user", "1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A crash right after a sign-up must not find the new rooms with the old memories.
#[test]
fn a_registration_saves_memories_with_the_world() {
    let alice = UserId(1);
    let db = std::env::temp_dir().join(format!("overtick-atomic-{}.redb", std::process::id()));
    let (world, ..) = make_server_world(alice);
    let store = WorldStore::open(&db).unwrap();
    let state = ServerState::new(world, Some(store), ServerConfig::default()).unwrap();
    state.flush_snapshot().unwrap();
    state.queue_memory_edit(alice, MemoryEdit::Set("n".into(), Value::from(7))).unwrap();
    state.step_once();
    state.register_or_signin("newbie").unwrap();
    drop(state);
    let store = WorldStore::open(&db).unwrap();
    assert_eq!(store.load_world().unwrap().unwrap().time, 11);
    assert_eq!(store.list_user_memories().unwrap(), [(alice, br#"{"n":7}"#.to_vec())]);
    drop(store);
    std::fs::remove_file(&db).unwrap();
}

struct Broken;

impl overtick_engine::Bot for Broken {
    fn tick(
        &mut self,
        _: &overtick_engine::WorldSnapshot<'_>,
        _: &mut overtick_engine::IntentSink<'_>,
    ) {
        panic!("an internal error");
    }
}

#[test]
fn a_server_whose_ticks_die_stops_with_an_error() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    state.seat_native_bot(alice, "alice", Box::new(Broken));
    let (tx, served) = mpsc::channel();
    std::thread::spawn(move || {
        let serving = overtick_server::serve(
            state,
            std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
            Duration::from_millis(5),
        );
        let _ = tx.send(compio::runtime::Runtime::new().unwrap().block_on(serving));
    });
    let result = served.recv_timeout(Duration::from_secs(20)).expect("the server stops");
    assert!(matches!(result, Err(overtick_server::ServerError::TicksStopped)), "{result:?}");
}

#[cfg(unix)]
#[test]
fn a_new_database_is_for_its_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let db = std::env::temp_dir().join(format!("overtick-mode-{}.redb", std::process::id()));
    drop(WorldStore::open(&db).unwrap());
    let mode = std::fs::metadata(&db).unwrap().permissions().mode();
    std::fs::remove_file(&db).unwrap();
    assert_eq!(mode & 0o777, 0o600);
}

#[compio::test]
async fn players_manage_their_own_tokens() {
    let alice = UserId(1);
    let db = std::env::temp_dir().join(format!("overtick-tokens-{}.redb", std::process::id()));
    let start = || {
        let (world, ..) = make_server_world(alice);
        let store = WorldStore::open(&db).unwrap();
        ServerState::new(world, Some(store), ServerConfig::default()).unwrap()
    };
    let state = start();
    state.flush_snapshot().unwrap();
    let app = build_router(state.clone());
    let game = state.issue_token(alice).unwrap();
    let older = state.issue_token(alice).unwrap();
    let make = async |app: &axum::Router, with: &str, note: &str| {
        let body = json!({ "type": "full", "description": note });
        post_json(app, with, "/api/user/auth-token", &body).await
    };
    let made = make(&app, &game, " upload ").await["token"].as_str().unwrap().to_owned();
    assert_eq!(state.authenticate(&made), Some(alice));
    let limited = json!({ "type": "selected", "endpoints": {} });
    assert!(post_json(&app, &game, "/api/user/auth-token", &limited).await.get("token").is_none());
    assert!(make(&app, &game, &"x".repeat(101)).await.get("token").is_none());
    drop((app, state));

    let state = start();
    let app = build_router(state.clone());
    let list = async || get_json_auth(&app, &game, "/api/user/auth-token").await["tokens"].clone();
    let listed = list().await;
    let [upload, others] = listed.as_array().unwrap().as_slice() else { panic!("{listed}") };
    assert_eq!((&upload["_id"], &upload["description"]), (&json!(made[..8]), &json!("upload")));
    assert_eq!(others["token"], "Other sign-ins: 1");
    assert!(!listed.encode().contains(&made) && !listed.encode().contains(&older));

    let bob = state.register_or_signin("bob").unwrap().1;
    let remove = async |with: &str, id: &Value| {
        let body = json!({ "tokenId": id.clone() });
        post_json(&app, with, "/api/user/delete-auth-token", &body).await.get("ok").is_some()
    };
    assert!(!remove(&bob, &upload["_id"]).await && !remove(&game, &json!("")).await);
    assert!(remove(&game, &others["_id"]).await);
    let known = |token: &str| state.authenticate(token).is_some();
    assert!(known(&game) && known(&made) && !known(&older) && known(&bob));
    assert!(remove(&game, &upload["_id"]).await);
    assert!(known(&game) && !known(&made));
    assert_eq!(list().await, json!([]));

    for _ in 0..20 {
        assert_eq!(make(&app, &game, "").await["ok"], 1);
    }
    assert!(make(&app, &game, "").await.get("token").is_none());
    drop((app, state));

    let state = start();
    assert!([&made, &older].iter().all(|token| state.authenticate(token).is_none()));
    state.issue_noted_token(alice, "from the owner").unwrap();
    state.issue_token(alice).unwrap();
    state.grant_token(&made, alice).unwrap();
    let app = build_router(state);
    let listed = get_json_auth(&app, &game, "/api/user/auth-token").await.encode();
    for shown in ["from the owner", "Fixed by the server", "Other sign-ins: 1"] {
        assert!(listed.contains(shown), "{listed}");
    }
    std::fs::remove_file(&db).unwrap();
}

#[compio::test]
async fn the_server_answers_the_overtick_command() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let config = ServerConfig { wasm_only: true, ..ServerConfig::default() };
    let state = ServerState::new(world, None, config).unwrap();
    let token = state.issue_token(alice).unwrap();
    let (tx, mut rx) = client_channel();
    state.subscribe_console(1, alice, tx);
    let body = json!({ "expression": "overtick" });
    let app = build_router(state);
    assert_eq!(post_json(&app, &token, "/api/user/console", &body).await["ok"], 1);
    let frames = json!(drain_frames(&mut rx)).encode();
    assert!(frames.contains("#!/account/auth-tokens"), "{frames}");
}

#[compio::test]
async fn the_console_shows_html_only_where_the_bot_asks_for_it() {
    let alice = UserId(1);
    let (world, ..) = make_server_world(alice);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let token = state.issue_token(alice).unwrap();
    let app = build_router(state.clone());
    let main = "module.exports.loop = () => {
        console.log('<i>log</i>', `\"'&`); console.logUnsafe('<i>unsafe</i>'); console.warn('<i>warn</i>');
        throw new Error('<i>error</i>');
    };";
    let code = json!({ "branch": "default", "modules": { "main": main } });
    assert_eq!(post_json(&app, &token, "/api/user/code", &code).await["ok"], 1);
    let (tx, mut rx) = client_channel();
    state.subscribe_console(1, alice, tx);
    state.step_once();
    let frames = drain_frames(&mut rx);
    let [lines, failure] = &frames[..] else { panic!("{frames:?}") };
    let shown =
        ["&lt;i&gt;log&lt;/i&gt; &quot;&#39;&amp;", "<i>unsafe</i>", "&lt;i&gt;warn&lt;/i&gt;"];
    assert_eq!(lines[1]["messages"]["log"], json!(shown));
    assert!(lines[1].get("error").is_none(), "the client would show nothing but the error");
    let error = failure[1]["error"].as_str().unwrap();
    assert!(error.contains("&lt;i&gt;error") && !error.contains('<'), "{error}");
    let plain = state.recent_logs(alice);
    assert!(plain.iter().any(|line| line.starts_with("<i>log</i>")), "{plain:?}");
}

#[compio::test]
async fn the_game_gets_the_answers_that_it_waits_for() {
    let alice = UserId(10);
    let (mut world, r1, _) = make_server_world(alice);
    world.register_user(UserId(11), "bob");
    let free: RoomName = "W8N8".parse().unwrap();
    let mut room = RoomState::empty(free, Terrain::plain());
    let mut controller = world.rooms[&r1].controller().unwrap().clone();
    (controller.id, controller.owner) = (ObjId::from_u64(8_000), None);
    if let StructureData::Controller { level, .. } = &mut controller.data {
        *level = 0;
    }
    room.structures.push(controller);
    world.insert_room(room);
    world.time = 3 * 28_800;
    world.market_history = [0, 1]
        .map(|day| overtick_types::MarketHistoryEntry {
            resource_type: ResourceType::Energy,
            date: format!("day-{day:04}").into(),
            transactions: 1,
            volume: 1 + 2 * day,
            avg_price_milli: 1000 + 4 * day,
            stddev_price_milli: 0,
            sum_price_milli: 0,
            sum_price_milli_sq: 0,
        })
        .to_vec();
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let tokens = [alice, UserId(11)].map(|user| state.issue_noted_token(user, "test").unwrap());
    let app = build_router(state.clone());
    let call = async |token: &str, method: &str, uri: &str, body: &str| {
        let req = Request::builder().method(method).uri(uri).header("x-token", token);
        let req = req.header("content-type", "application/json").body(Body::from(body.to_owned()));
        http_call(app.clone(), req.unwrap()).await.1
    };

    let random = call(&tokens[0], "GET", "/api/game/random-novice-room?shard=shard0", "").await;
    assert_eq!((random["shard"].as_str(), random["room"].as_str()), (Some("shard0"), Some("W8N8")));

    let market = async || {
        let uri = "/api/game/market/stats?resourceType=energy";
        call(&tokens[0], "GET", uri, "").await["stats"].as_array().unwrap().clone()
    };
    // Days of 28.8 s: both in one, but for midnight.
    state.set_tick_interval(Duration::from_millis(1));
    let days = market().await;
    let volume: u64 = days.iter().map(|d| d["volume"].as_u64().unwrap()).sum();
    assert!(days.len() == 1 && days[0]["avgPrice"] == 1.003 || days.len() == 2, "{days:?}");
    assert_eq!(volume, 4);
    state.set_tick_interval(Duration::from_secs(3));
    let days = market().await;
    assert_eq!(
        [&days[0]["avgPrice"], &days[1]["avgPrice"]].map(|p| p.as_f64().unwrap()),
        [1.004, 1.0]
    );
    let date = |day: &Value| day["date"].as_str().unwrap().to_owned();
    assert!(date(&days[0]) > date(&days[1]) && date(&days[0]).len() == 10, "{days:?}");

    for email in ["Old@example.com", "new@example.com"] {
        let body = format!(r#"{{"email":"{email}"}}"#);
        assert_eq!(call(&tokens[0], "POST", "/api/user/email", &body).await["ok"], 1);
        assert_eq!(state.user_email(alice), Some(email.to_lowercase()));
    }
    assert!(!state.email_exists("old@example.com"));
    for (email, error) in [("new@example.com", "email already exists"), ("x", "invalid email")] {
        let body = format!(r#"{{"email":"{email}"}}"#);
        assert_eq!(call(&tokens[1], "POST", "/api/user/email", &body).await["error"], error);
    }

    let site =
        |x: u32, y: u32| format!(r#"{{"room":"{r1}","x":{x},"y":{y},"structureType":"road"}}"#);
    let mut error = Value::from(());
    for i in 0..200 {
        let body = site(3 + i % 40, 3 + i / 40);
        let answer = call(&tokens[0], "POST", "/api/game/create-construction", &body).await;
        error = answer.get("error").cloned().unwrap_or_default();
        state.step_once();
        if error.as_str() == Some("too many") {
            break;
        }
    }
    assert_eq!(error, "too many");
}

#[compio::test]
async fn answers_are_compressed_for_who_takes_it() {
    let (world, ..) = make_server_world(UserId(10));
    let app = build_router(ServerState::new(world, None, ServerConfig::default()).unwrap());
    let get = async |uri: &str, accepted: Option<&str>| {
        let mut req = Request::builder().uri(uri);
        if let Some(accepted) = accepted {
            req = req.header("accept-encoding", accepted);
        }
        // Checks how the answer came.
        http_call(app.clone(), req.body(Body::empty()).unwrap()).await.1
    };
    for uri in ["/api/game/room-terrain?room=W0N0&encoded=1", "/api/game/room-terrain?room=W0N0"] {
        assert_eq!(get(uri, Some("gzip, br")).await, get(uri, None).await);
    }
}

#[compio::test]
async fn the_best_room_of_a_player_comes_first() {
    let alice = UserId(10);
    let (mut world, r1, _) = make_server_world(alice);
    let best: RoomName = "E8N8".parse().unwrap();
    let mut room = world.rooms[&r1].clone();
    room.name = best;
    for controller in &mut room.structures {
        controller.owner = Some(alice);
        if let StructureData::Controller { level, .. } = &mut controller.data {
            *level = 8;
        }
    }
    world.insert_room(room);
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let uri = format!("/api/user/rooms?id={}", overtick_server::diff::format_user_id(alice));
    let req = Request::builder().uri(uri);
    let rooms = http_call(build_router(state), req.body(Body::empty()).unwrap()).await.1;
    assert_eq!(rooms["rooms"][0], best.to_string().as_str(), "{rooms}");
}

#[compio::test]
async fn an_upload_with_an_old_token_is_told_so() {
    use std::io::{Read as _, Write as _};
    let (world, ..) = make_server_world(UserId(10));
    let state = ServerState::new(world, None, ServerConfig::default()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hour = Duration::from_secs(3600);
    compio::runtime::spawn(overtick_server::serve(state, listener, hour)).detach();
    let upload = move || {
        let chunk = format!("{:x}\r\n", 3_000_000);
        [
            ("Content-Length: 3000000", "", ""),
            ("Transfer-Encoding: chunked", &chunk, "\r\n0\r\n\r\n"),
        ]
        .map(|(length, start, end)| {
            let mut client = std::net::TcpStream::connect(addr).unwrap();
            let head = format!("Host: x\r\nX-Token: old\r\n{length}\r\n\r\n");
            let body = " ".repeat(3_000_000);
            write!(client, "POST /api/user/code HTTP/1.1\r\n{head}{start}{body}{end}").unwrap();
            let mut answer = [0; 12];
            client.read_exact(&mut answer).unwrap();
            answer
        })
    };
    assert_eq!(compio::runtime::spawn_blocking(upload).await.unwrap(), [*b"HTTP/1.1 401"; 2]);
}
