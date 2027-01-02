#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `fixtures/pathfinder-bot`, a `screeps-game-api` bot, on `overtick-server`: each tick it runs the
//! same searches through the runtime's `PathFinder` and through `overtick_screeps::pathfinder`.

use std::{collections::BTreeMap, path::Path, process::Command};

use base64::Engine as _;
use overtick_engine::{RoomState, SectorConfig, generate_sector_world};
use overtick_pathfinder::SearchAbort;
use overtick_server::{JsModule, ServerConfig, ServerState};
use overtick_types::{Pos, RoomName, Terrain, TileTerrain, UserId};
use simd_json::{OwnedValue as Value, prelude::*};

const TICKS: u32 = 30;
const SCENARIOS: usize = 10;

/// The bot's modules: `main`, its loader, wasm-bindgen's glue, and the wasm.
fn bundle(main: String) -> BTreeMap<String, JsModule> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = root.join("fixtures/pathfinder-bot");
    let target = root.join("../target/wasm-fixtures");
    let status = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown", "--manifest-path"])
        .arg(fixture.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .expect("spawn cargo build for pathfinder-bot");
    assert!(status.success(), "building pathfinder-bot failed");

    let mut output = wasm_bindgen_cli_support::Bindgen::new()
        .input_path(target.join("wasm32-unknown-unknown/release/pathfinder_bot.wasm"))
        .out_name("bot")
        .typescript(false)
        .no_modules(true)
        .unwrap()
        .generate_output()
        .unwrap();
    let glue = output.js().to_owned();
    let wasm = output.wasm_mut().emit_wasm();
    BTreeMap::from([
        ("main".into(), JsModule::Text(main)),
        (
            "loader".into(),
            JsModule::Text(std::fs::read_to_string(fixture.join("loader.js")).unwrap()),
        ),
        // The no-modules glue only declares a global; a Screeps module must export it.
        ("bot".into(), JsModule::Text(format!("{glue}\nmodule.exports = wasm_bindgen;"))),
        (
            "bot_bg".into(),
            JsModule::Binary { binary: base64::engine::general_purpose::STANDARD.encode(wasm) },
        ),
    ])
}

const HOME: &str = "E2N2";

/// A 1×1 sector world, its player, and `main`; `ring` walls the world in with closed rooms.
fn seat(ring: bool, main: String) -> (ServerState, UserId) {
    let mut world = generate_sector_world(SectorConfig::multi_sector(1, 1, 7));
    let names: Vec<RoomName> = world.rooms.keys().copied().collect();
    let span = |f: fn(&RoomName) -> i16| {
        let (lo, hi) = (names.iter().map(f).min().unwrap(), names.iter().map(f).max().unwrap());
        lo - 1..=hi + 1
    };
    let wall = Terrain::from_tiles(&[1; 2500]);
    for wx in span(|r| r.wx).filter(|_| ring) {
        for wy in span(|r| r.wy) {
            let name = RoomName::from_coords(wx, wy);
            if !world.rooms.contains_key(&name) {
                world.insert_room(RoomState::empty(name, wall.clone()));
            }
        }
    }
    if !ring {
        // The generated world is walled at its edge; open the east one in `HOME`'s row.
        let row = HOME.parse::<RoomName>().unwrap().wy;
        let east = *names.iter().filter(|r| r.wy == row).max_by_key(|r| r.wx).unwrap();
        let terrain = &mut world.rooms.get_mut(&east).unwrap().terrain;
        for (x, y) in (47..50).flat_map(|x| (1..49).map(move |y| (x, y))) {
            terrain.set(Pos::new(x, y).unwrap(), TileTerrain::Plain);
        }
    }
    let mut config = ServerConfig::default();
    config.v8_sandbox.cpu_limit = 10_000.0;
    let state = ServerState::new(world, None, config).unwrap();
    let (user, _) = state.register_or_signin("pathfinder").unwrap();
    let home: RoomName = HOME.parse().unwrap();
    let placed = (5..45)
        .flat_map(|y| (5..45).map(move |x| Pos::new(x, y).unwrap()))
        .any(|pos| state.place_spawn(user, home, pos, Some("Spawn1")).is_ok());
    assert!(placed, "no tile for a spawn in {home}");
    state.upload_user_js_bundle(user, &bundle(main)).unwrap();
    (state, user)
}

fn report(state: &ServerState, user: UserId) -> Value {
    let mut raw = state.raw_memory(user);
    simd_json::to_owned_value(&mut raw).unwrap_or_else(|_| {
        panic!("no report in RawMemory; console:\n{}", state.recent_logs(user).join("\n"))
    })
}

#[test]
fn screeps_game_api_bot_gets_the_runtime_pathfinder_results() {
    let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/pathfinder-bot/main.js");
    let (state, user) = seat(true, std::fs::read_to_string(main).unwrap());
    for _ in 0..TICKS {
        state.step_once();
    }
    let report = report(&state, user);
    let shown = report.encode();
    assert_eq!(report["rooms"], 121, "{shown}");
    let counts = report["n"].as_object().unwrap();
    assert_eq!(counts.len(), SCENARIOS);
    assert!(counts.values().all(|n| *n == TICKS), "every tick ran every scenario: {shown}");
    assert_eq!(report["nested"], TICKS, "{shown}");
    assert_eq!(report["transforms"], TICKS, "{shown}");
    assert!(report["fields"].as_u64().unwrap() >= u64::from(TICKS), "{shown}");
    assert_eq!(report["mismatches"].as_array().unwrap().len(), 0, "{shown}");
}

#[test]
fn a_room_past_the_world_edge_throws_as_the_runtime_pathfinder_does() {
    // The overtick side goes twice: a throw must leave its kept memory usable.
    let main = format!(
        "const bot = require('loader');
        module.exports.loop = function () {{
          RawMemory.set(JSON.stringify([0, 1, 1].map((side) => {{
            try {{ return 'returned ' + bot.edge(side, '{HOME}'); }}
            catch (e) {{ return (e instanceof Error ? 'Error: ' : 'thrown: ') + e.message; }}
          }})));
        }};"
    );
    let (state, user) = seat(false, main);
    state.step_once();
    let thrown = format!("Error: {}", SearchAbort::MISSING_TERRAIN);
    assert_eq!(report(&state, user), simd_json::json!([thrown, thrown, thrown]));
}
