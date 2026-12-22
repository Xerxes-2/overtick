#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{collections::BTreeMap, path::Path, process::Command, sync::OnceLock, time::Instant};

use overtick_engine::{RoomState, SimRunner, World};
use overtick_runtime_v8::{V8BotInstance, V8SandboxConfig, V8TickOutcome};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine};
use overtick_sdk::{
    BodyPartType, ErrorCode, NativeBotAdapter, ObjId, Pos, ResourceType, RoomName, ScreepsBot,
    StructureData, TickOut, WorldView,
    wire::{
        ChannelId, TickFrame,
        frame::{decode_custom_resources, decode_own_order, decode_tick_frame},
    },
};
use overtick_types::{
    Creep, CreepAction, Direction, Intent, MarketOrder, OrderType, Source, Store, Structure,
    Terrain, TileTerrain, UserId,
    constants::{
        CONTAINER_CAPACITY, CONTAINER_HITS, CONTROLLER_DOWNGRADE, EXTENSION_HITS, RAMPART_HITS_MAX,
        ROAD_HITS, SOURCE_ENERGY_CAPACITY, SPAWN_ENERGY_CAPACITY, SPAWN_HITS, TERMINAL_CAPACITY,
        TERMINAL_HITS, TERMINAL_NODE_HITS,
    },
};

const JS_WORKER_MODULE: &str = r#"
module.exports.run = function(creep) {
  if (!Memory.creeps[creep.name]) Memory.creeps[creep.name] = { working: false };
  const mem = Memory.creeps[creep.name];
  if (mem.working && creep.store.getUsedCapacity(RESOURCE_ENERGY) === 0) mem.working = false;
  if (!mem.working && creep.store.getFreeCapacity(RESOURCE_ENERGY) === 0) mem.working = true;

  if (!mem.working) {
    const sources = creep.room.find(FIND_SOURCES);
    if (sources.length && creep.harvest(sources[0]) === ERR_NOT_IN_RANGE) {
      creep.moveTo(sources[0], { range: 1 });
    }
    return;
  }
  const spawns = creep.room.find(FIND_MY_SPAWNS).filter(s => s.store.getFreeCapacity(RESOURCE_ENERGY) > 0);
  if (spawns.length) {
    if (creep.transfer(spawns[0], RESOURCE_ENERGY) === ERR_NOT_IN_RANGE) {
      creep.moveTo(spawns[0], { range: 1 });
    }
    return;
  }
  const ctrl = creep.room.controller;
  if (ctrl && creep.upgradeController(ctrl) === ERR_NOT_IN_RANGE) {
    creep.moveTo(ctrl, { range: 3 });
  }
};
"#;

const JS_MAIN_MODULE: &str = r#"
const worker = require('worker');
module.exports.loop = function() {
  Memory.ticks = (Memory.ticks || 0) + 1;
  if (Memory.ticks === 1) {
    console.log('js colony online');
  }
  const spawns = Object.values(Game.spawns);
  const creeps = Object.values(Game.creeps);
  if (spawns.length && creeps.length < 2 && !spawns[0].spawning && spawns[0].room.energyAvailable >= 200) {
    Memory.seq = (Memory.seq || 0) + 1;
    spawns[0].spawnCreep([WORK, CARRY, MOVE], 'js' + Memory.seq);
  }
  for (const creep of creeps) {
    if (!creep.spawning) worker.run(creep);
  }
};
"#;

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

fn make_colony_room(name: RoomName, base_id: u64, owner: UserId) -> RoomState {
    let mut terrain = Terrain::plain();
    for y in 18..=22 {
        terrain.set(Pos::new(22, y).unwrap(), TileTerrain::Wall);
    }
    let mut room = RoomState::empty(name, terrain);
    room.sources.push(Source {
        id: ObjId::from_u64(base_id + 1),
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
        id: ObjId::from_u64(base_id + 2),
        pos: Pos::new(25, 20).unwrap(),
        owner: Some(owner),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: format!("Spawn{base_id}").into(), spawning: None },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(base_id + 3),
        pos: Pos::new(29, 20).unwrap(),
        owner: Some(owner),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: Some(100 + CONTROLLER_DOWNGRADE[1]),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    room
}

#[test]
fn js_colony_bot_levels_rcl2_and_persists_memory() {
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "js_player");
    world.insert_room(make_colony_room(home, 100, user));

    let mut modules = BTreeMap::new();
    modules.insert("main".to_owned(), JS_MAIN_MODULE.to_owned());
    modules.insert("worker".to_owned(), JS_WORKER_MODULE.to_owned());
    let mut bot = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();

    // First tick checks log capture & initial spawn intent
    let first = bot.run_tick(&world, user).unwrap();
    assert_eq!(first.outcome, V8TickOutcome::Ok);
    assert_eq!(first.output.logs, vec!["js colony online"]);
    assert_eq!(first.accepted_intents, 1);

    // Re-seat a fresh JS bot in SimRunner for 450 ticks -> must reach RCL 2!
    let bot2 = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();
    let mut runner = SimRunner::new(world);
    runner.seat_bot(user, "js_player", Box::new(bot2));
    runner.run_ticks(450);

    let ctrl = runner.world().rooms[&home].controller().unwrap();
    match ctrl.data {
        StructureData::Controller { level, .. } => {
            assert_eq!(level, 2, "JS bot should reach RCL 2")
        }
        _ => panic!("expected controller"),
    }
    assert!(runner.world().users[&user].gcl >= 200);
}

#[test]
fn js_infinite_loop_halted_by_terminate_execution_and_recovers() {
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "rogue");
    world.insert_room(make_colony_room(home, 100, user));

    let src = r#"
    module.exports.loop = function() {
      if (Game.time === 100) {
        while (true) {}
      }
      console.log('recovered at ' + Game.time);
    };
    "#;
    let cfg = V8SandboxConfig { timeout_ms: 40, ..V8SandboxConfig::default() };
    let mut bot = V8BotInstance::from_main_js(src, cfg).unwrap();

    let t0 = Instant::now();
    let r1 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::TimedOut);
    assert!(t0.elapsed().as_millis() < 1000, "watchdog should halt runaway JS promptly");

    // Advance time -> same V8 isolate recovers cleanly after cancel_terminate_execution!
    world.time = 101;
    let r2 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r2.outcome, V8TickOutcome::Ok);
    assert_eq!(r2.output.logs, vec!["recovered at 101"]);
}

#[test]
fn js_vision_isolation_hides_enemy_room_and_rejects_blind_intent() {
    let user = UserId(1);
    let enemy = UserId(2);
    let home: RoomName = "W0N0".parse().unwrap();
    let hidden: RoomName = "E0N0".parse().unwrap();

    let mut world = World::new(100);
    world.register_user(user, "p1");
    world.register_user(enemy, "enemy");
    world.insert_room(make_colony_room(home, 100, user));
    let mut enemy_room = RoomState::empty(hidden, Terrain::plain());
    enemy_room.creeps.push(Creep::new(
        ObjId::from_u64(999),
        "secret",
        enemy,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    ));
    world.insert_room(enemy_room);

    let src = r#"
    module.exports.loop = function() {
      const seen = Object.keys(Game.rooms).join(',');
      const code = __overtick_submit_intent('E0N0', JSON.stringify({
        Creep: { actor: '0000000000000000000003e7', action: 'Suicide' }
      }));
      console.log(seen + '|' + code);
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok);
    assert_eq!(res.output.logs, vec!["W0N0|-5"]);
    assert_eq!(res.accepted_intents, 0);
}

#[derive(Default)]
struct SimpleNativeBot {
    seq: u32,
    working: BTreeMap<ObjId, bool>,
}

impl ScreepsBot for SimpleNativeBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
        let Some(home) = world.rooms().next() else {
            return;
        };
        if home.my_creeps().count() < 2
            && let Some(spawn) = home.my_spawns().next()
        {
            self.seq += 1;
            let _ = out.spawn(home.name, spawn.id).spawn_creep(
                format!("nat{}", self.seq),
                vec![BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
            );
        }
        for creep in home.my_creeps().filter(|c| !c.creep.spawning) {
            let energy = creep.creep.store.amount(ResourceType::Energy);
            let free = creep.creep.store.free_for(ResourceType::Energy);
            let w = self.working.entry(creep.id()).or_insert(false);
            if *w && energy == 0 {
                *w = false;
            } else if !*w && free == 0 {
                *w = true;
            }
            let mut cmd = out.creep(creep);
            if !*w {
                if let Some(src) = home.sources().first()
                    && cmd.harvest(src.id) == Err(ErrorCode::NotInRange)
                {
                    let _ = cmd.move_towards(world, home.name, src.pos, 1);
                }
            } else if let Some(ctrl) = home.controller()
                && cmd.upgrade_controller(ctrl.id) == Err(ErrorCode::NotInRange)
            {
                let _ = cmd.move_towards(world, home.name, ctrl.pos, 3);
            }
        }
    }
}

#[test]
fn mixed_native_wasm_and_js_bots_coexist_in_one_world() {
    let u_native = UserId(10);
    let u_wasm = UserId(11);
    let u_js = UserId(12);
    let r_native: RoomName = "W0N0".parse().unwrap();
    let r_wasm: RoomName = "E0N0".parse().unwrap();
    let r_js: RoomName = "E1N0".parse().unwrap();

    let mut world = World::new(100);
    world.insert_room(make_colony_room(r_native, 100, u_native));
    world.insert_room(make_colony_room(r_wasm, 200, u_wasm));
    world.insert_room(make_colony_room(r_js, 300, u_js));

    let wasm_engine = WasmEngine::new().unwrap();
    let wasm_mod = wasm_engine.compile(colony_wasm_bytes()).unwrap();
    let wasm_bot = wasm_mod.instantiate(SandboxConfig::default()).unwrap();

    let mut js_mods = BTreeMap::new();
    js_mods.insert("main".to_owned(), JS_MAIN_MODULE.to_owned());
    js_mods.insert("worker".to_owned(), JS_WORKER_MODULE.to_owned());
    let js_bot = V8BotInstance::new(&js_mods, V8SandboxConfig::default()).unwrap();

    let mut runner = SimRunner::new(world);
    runner.seat_bot(
        u_native,
        "native_bot",
        Box::new(NativeBotAdapter::new(SimpleNativeBot::default())),
    );
    runner.seat_bot(u_wasm, "wasm_bot", Box::new(wasm_bot));
    runner.seat_bot(u_js, "js_bot", Box::new(js_bot));

    runner.run_ticks(450);

    for (label, room_name) in [("native", r_native), ("wasm", r_wasm), ("js", r_js)] {
        let ctrl = runner.world().rooms[&room_name].controller().unwrap();
        match ctrl.data {
            StructureData::Controller { level, .. } => {
                assert_eq!(level, 2, "{label} colony in {room_name} did not reach RCL 2");
            }
            _ => panic!("expected controller"),
        }
    }
}

const BRIDGE_MAIN: &str = "const { createBridge } = require('bridge');\nconst loop = createBridge(require('bot'));\nmodule.exports.loop = loop;\n";

/// colony-bot's wasm behind overtick-bridge-js, with `main_src` as the bundle's entry module.
fn bridge_bot(main_src: &str, config: V8SandboxConfig) -> V8BotInstance {
    V8BotInstance::new_bundle(&bridge_bundle(main_src), config).unwrap()
}

fn bridge_bundle(main_src: &str) -> BTreeMap<String, overtick_runtime_v8::JsModule> {
    use base64::Engine as _;
    use overtick_runtime_v8::JsModule;

    let bridge_src = include_str!("../../overtick-bridge-js/bridge.js");
    let mut bundle = BTreeMap::new();
    bundle.insert("main".to_owned(), JsModule::Text(main_src.to_owned()));
    bundle.insert("bridge".to_owned(), JsModule::Text(bridge_src.to_owned()));
    bundle.insert(
        "bot".to_owned(),
        JsModule::Binary {
            binary: base64::engine::general_purpose::STANDARD.encode(colony_wasm_bytes()),
        },
    );
    bundle
}

#[test]
fn tri_target_same_wasm_runs_on_native_wasmtime_and_official_js_bridge() {
    let u_wasm = UserId(21);
    let u_js_bridge = UserId(22);
    let r_wasm: RoomName = "W0N0".parse().unwrap();
    let r_bridge: RoomName = "E0N0".parse().unwrap();

    let mut world = World::new(100);
    world.insert_room(make_colony_room(r_wasm, 100, u_wasm));
    world.insert_room(make_colony_room(r_bridge, 200, u_js_bridge));

    let wasm_bytes = colony_wasm_bytes();
    let wasm_engine = WasmEngine::new().unwrap();
    let wasm_mod = wasm_engine.compile(wasm_bytes).unwrap();
    let wasm_bot = wasm_mod.instantiate(SandboxConfig::default()).unwrap();

    let js_bridge_bot = bridge_bot(BRIDGE_MAIN, V8SandboxConfig::default());

    let mut runner = SimRunner::new(world);
    runner.seat_bot(u_wasm, "wasmtime_bot", Box::new(wasm_bot));
    runner.seat_bot(u_js_bridge, "official_js_bridge_bot", Box::new(js_bridge_bot));
    // Official accounts hold inter-shard resources, which every frame's user state carries.
    for user in [u_wasm, u_js_bridge] {
        runner.world_mut().users.get_mut(&user).unwrap().resources.extend([
            (ResourceType::Pixel, 3000),
            (ResourceType::CpuUnlock, 30),
            (ResourceType::AccessKey, 3),
        ]);
    }

    runner.run_ticks(450);

    let gcl_wasm = runner.world().users[&u_wasm].gcl;
    let gcl_bridge = runner.world().users[&u_js_bridge].gcl;
    assert!(gcl_wasm > 200, "wasmtime bot should upgrade past RCL2, got gcl={gcl_wasm}");
    assert_eq!(
        gcl_bridge, gcl_wasm,
        "EXACT SAME colony_bot.wasm must achieve identical GCL via overtick-bridge-js ({gcl_bridge}) and Wasmtime ({gcl_wasm})"
    );
    for (label, rn) in [("wasmtime", r_wasm), ("bridge-js", r_bridge)] {
        let ctrl = runner.world().rooms[&rn].controller().unwrap();
        match ctrl.data {
            StructureData::Controller { level, progress, .. } => {
                assert!(
                    level >= 2,
                    "{label} should reach RCL2 (level={level}, progress={progress})"
                );
            }
            _ => panic!("expected controller"),
        }
    }
}

/// Logs each frame bridge.js hands the guest and the payload it serves on `channel` that tick,
/// as a bot ignoring the revision would see it (fetched after the tick: the guest's input buffer
/// is reused). `prelude` runs in `loop` before the bridge.
fn bridge_capture_main(channel: ChannelId, prelude: &str) -> String {
    let ch = channel.as_i32();
    format!(
        r"
const Instance = WebAssembly.Instance;
const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
WebAssembly.Instance = function (module, imports) {{
  const ex = new Instance(module, imports).exports;
  const overtick_tick = (ptr, len) => {{
    console.log('frame ' + hex(new Uint8Array(ex.memory.buffer, ptr, len)));
    const rc = ex.overtick_tick(ptr, len);
    const out = ex.overtick_alloc(4096);
    const n = imports.overtick.fetch_channel({ch}, out, 4096);
    console.log('channel ' + hex(new Uint8Array(ex.memory.buffer, out, n)));
    return rc;
  }};
  return {{ exports: {{ ...ex, overtick_tick }} }};
}};
const {{ createBridge }} = require('bridge');
const bridged = createBridge(require('bot'));
module.exports.loop = () => {{ {prelude}; bridged(); }};
"
    )
}

/// The captured frame and channel payload of one `bridge_capture_main` tick.
fn captured_frame_and_channel(logs: &[String]) -> (TickFrame, Vec<u8>) {
    let bytes = |tag: &str| -> Vec<u8> {
        let hex = logs.iter().find_map(|l| l.strip_prefix(tag)).expect(tag);
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    };
    let (frame, _) = decode_tick_frame(&bytes("frame "), &mut Vec::new()).unwrap();
    (frame, bytes("channel "))
}

#[test]
fn bridge_js_own_order_revision_moves_only_with_the_order() {
    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::OwnOrder, ""), config);
    let creep = |id, name| {
        Creep::new(
            ObjId::from_u64(id),
            name,
            user,
            Pos::new(20, 20).unwrap(),
            &[BodyPartType::Move],
        )
    };
    let mut ticks = Vec::new();
    for step in 0..7 {
        let creeps = &mut world.rooms.get_mut(&home).unwrap().creeps;
        match step {
            3 => creeps.push(creep(703, "born")),
            // A death and a birth in one tick: the count is unchanged.
            5 => {
                creeps.retain(|c| c.id != ObjId::from_u64(702));
                creeps.push(creep(704, "heir"));
            }
            _ => {}
        }
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, payload) = captured_frame_and_channel(&logs);
        let order = decode_own_order(&payload).unwrap();
        ticks.push((frame.header.channel_revs[ChannelId::OwnOrder.index()], order));
        world.time += 1;
    }

    let mut changed = Vec::new();
    for (step, pair) in ticks.windows(2).enumerate() {
        let ((prev_rev, prev), (rev, order)) = (&pair[0], &pair[1]);
        assert_eq!(
            rev != prev_rev,
            order != prev,
            "step {}: revision {prev_rev} -> {rev}, order {prev:?} -> {order:?}",
            step + 1
        );
        if order != prev {
            changed.push(step + 1);
        }
    }
    assert_eq!(changed, [3, 5]);
}

#[test]
fn bridge_js_names_custom_resources_on_their_channel() {
    // Season resources reach a store under names official `RESOURCES` lacks.
    let prelude = "const store = Game.creeps.hauler.store; \
                   if (Game.time >= 102) store.thorium = 5; \
                   if (Game.time >= 104) store.score = 7";
    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    world.rooms.get_mut(&home).unwrap().creeps.push(Creep::new(
        ObjId::from_u64(801),
        "hauler",
        user,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    ));
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::CustomResources, prelude), config);
    let mut ticks = Vec::new();
    for _ in 0..6 {
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, payload) = captured_frame_and_channel(&logs);
        let names = decode_custom_resources(&payload).unwrap();
        let hauler = frame.rooms[&home].creeps.iter().find(|c| c.name == "hauler").unwrap();
        let held: Vec<(String, u32)> = hauler
            .store
            .iter()
            .filter_map(|(r, amount)| match r {
                ResourceType::Custom(id) => Some((names[usize::from(id)].to_string(), amount)),
                _ => None,
            })
            .collect();
        ticks.push((frame.header.channel_revs[ChannelId::CustomResources.index()], held));
        world.time += 1;
    }
    let revs: Vec<u64> = ticks.iter().map(|(rev, _)| *rev).collect();
    assert_eq!(revs, [1, 1, 2, 2, 3, 3]);
    assert_eq!(ticks[1].1, []);
    assert_eq!(ticks[3].1, [("thorium".to_owned(), 5)]);
    let mut last = ticks[5].1.clone();
    last.sort_unstable();
    assert_eq!(last, [("score".to_owned(), 7), ("thorium".to_owned(), 5)]);
}

#[test]
fn js_terminal_node_api_and_connectivity_filter() {
    let user = UserId(1);
    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let r2: RoomName = "E2N0".parse().unwrap();
    let r3: RoomName = "E3N0".parse().unwrap();

    let mut world = World::new(100);
    world.register_user(user, "p1");
    world.enable_terminal_nodes();

    let mut room0 = RoomState::empty(r0, Terrain::plain());
    let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
    store.add(ResourceType::Energy, 20_000);
    room0.structures.push(Structure {
        id: ObjId::from_u64(10),
        pos: Pos::new(5, 5).unwrap(),
        owner: Some(user),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 6,
            progress: 0,
            downgrade_time: Some(50_000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    room0.structures.push(Structure {
        id: ObjId::from_u64(11),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(user),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    room0.structures.push(Structure {
        id: ObjId::from_u64(12),
        pos: Pos::new(12, 12).unwrap(),
        owner: None,
        hits: 1000,
        hits_max: TERMINAL_NODE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::TerminalNode { active: false },
    });
    world.insert_room(room0);

    let mut room1 = RoomState::empty(r1, Terrain::plain());
    room1.structures.push(Structure {
        id: ObjId::from_u64(21),
        pos: Pos::new(12, 12).unwrap(),
        owner: None,
        hits: TERMINAL_NODE_HITS,
        hits_max: TERMINAL_NODE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::TerminalNode { active: true },
    });
    world.insert_room(room1);
    world.insert_room(RoomState::empty(r2, Terrain::plain()));
    world.insert_room(RoomState::empty(r3, Terrain::plain()));

    world.orders.insert(
        ObjId::from_u64(500),
        MarketOrder {
            id: ObjId::from_u64(500),
            user: Some(UserId(2)),
            created: 90,
            active: true,
            order_type: OrderType::Sell,
            resource_type: ResourceType::Energy,
            room_name: Some(r2),
            price_milli: 1000,
            total_amount: 100,
            remaining_amount: 100,
            amount: 100,
        },
    );
    world.orders.insert(
        ObjId::from_u64(501),
        MarketOrder {
            id: ObjId::from_u64(501),
            user: Some(UserId(2)),
            created: 90,
            active: true,
            order_type: OrderType::Sell,
            resource_type: ResourceType::Energy,
            room_name: Some(r3),
            price_milli: 1000,
            total_amount: 100,
            remaining_amount: 100,
            amount: 100,
        },
    );

    let src = r#"
    module.exports.loop = function() {
      const room = Game.rooms['E0N0'];
      const node = room.find(FIND_STRUCTURES).find(s => s.structureType === STRUCTURE_TERMINAL_NODE);
      const term = room.find(FIND_STRUCTURES).find(s => s.structureType === STRUCTURE_TERMINAL);
      const c2 = Game.map.hasTerminalConnection('E0N0', 'E2N0');
      const c3 = Game.map.hasTerminalConnection('E0N0', 'E3N0');
      const allOrders = Game.market.getAllOrders(null, 'E0N0').map(o => o.roomName).join(',');
      const sendErr = term.send(RESOURCE_ENERGY, 100, 'E3N0');
      console.log([
        TERMINAL_NODE_HITS,
        TERMINAL_NODE_REPAIR_PER_TICK,
        node.isActive(),
        c2,
        c3,
        allOrders,
        sendErr
      ].join('|'));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok);
    assert_eq!(res.output.logs, vec!["2000000|400|false|true|false|E2N0|-2"]);
}

#[test]
fn js_power_creep_flag_visual_look_and_map_apis_end_to_end() {
    let user = UserId(1);
    let r0 = RoomName::from_coords(1, -2); // E1N1 (Normal room with Controller)
    let r2 = RoomName::from_coords(3, -2); // E3N1
    let mut world = overtick_engine::generate_sector_world(overtick_engine::SectorConfig {
        seed: 42,
        origin_wx: 1,
        origin_wy: -2,
        width: 3,
        height: 1,
        enable_terminal_nodes: false,
        ..overtick_engine::SectorConfig::default()
    });
    world.register_user(user, "p1");
    world.users.get_mut(&user).unwrap().power = 4_000; // GPL 2
    let rm0 = world.rooms.get_mut(&r0).unwrap();
    if let Some(ctrl) = rm0
        .structures
        .iter_mut()
        .find(|s| s.structure_type() == overtick_types::StructureType::Controller)
    {
        ctrl.owner = Some(user);
        if let StructureData::Controller { ref mut level, .. } = ctrl.data {
            *level = 8;
        }
    }
    rm0.structures.push(Structure {
        id: ObjId::from_u64(900),
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(user),
        hits: overtick_types::constants::POWER_SPAWN_HITS,
        hits_max: overtick_types::constants::POWER_SPAWN_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::PowerSpawn,
    });

    let src = r#"
    module.exports.loop = function() {
      const r0 = Game.rooms['E1N1'];
      if (Game.time === 1) {
        const fRes = r0.createFlag(12, 12, 'Rally', COLOR_RED, COLOR_YELLOW);
        const pcRes = PowerCreep.create('Op1', POWER_CLASS.OPERATOR);
        r0.visual.circle(25, 25, { fill: '#fff' }).text('hi', 25, 24);
        const looked = r0.lookForAt(LOOK_STRUCTURES, 25, 25).length;
        const tVal = Game.map.getRoomTerrain('E1N1').get(25, 25);
        const exits = Object.keys(Game.map.describeExits('E1N1') || {}).join(',');
        const route = Game.map.findRoute('E1N1', 'E3N1');
        const dist = Game.map.getRoomLinearDistance('E1N1', 'E3N1');
        Memory.tick1Done = true;
        console.log([fRes, pcRes, r0.visual.getSize() > 0, looked, tVal, exits, route.length, dist, Game.gpl.level].join('|'));
      } else {
        const flag = Game.flags['Rally'];
        const pc = Game.powerCreeps['Op1'];
        const ps = r0.find(FIND_MY_STRUCTURES).find(s => s.structureType === 'powerSpawn');
        const spCode = pc ? pc.spawn(ps) : -99;
        console.log([!!flag, flag ? flag.color : 0, !!pc, spCode, !!Memory.tick1Done].join('|'));
      }
    };
    "#;

    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let r_t1 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r_t1.outcome, V8TickOutcome::Ok, "tick 1 logs: {:?}", r_t1.output.logs);
    assert_eq!(r_t1.output.logs, vec!["Rally|0|true|1|0|3|2|2|2"]);
    world.step_with_global(&r_t1.intents, &r_t1.global_intents);

    let mem1 = r_t1.output.raw_memory.unwrap_or_default();
    let snap2 = overtick_engine::WorldSnapshot::for_user_with_memory(&world, user, &mem1);
    let r_t2 = bot.run_snapshot(&snap2).unwrap();
    assert_eq!(r_t2.outcome, V8TickOutcome::Ok, "tick 2 logs: {:?}", r_t2.output.logs);
    assert_eq!(r_t2.output.logs, vec!["true|1|true|0|true"]);
    world.step_with_global(&r_t2.intents, &r_t2.global_intents);

    assert!(world.flags.contains_key(&(user, "Rally".into())));
    assert_eq!(world.power_creeps.len(), 1);
    assert_eq!(world.rooms[&r0].power_creeps.len(), 1);
    assert_eq!(world.rooms[&r2].name, r2);
}

#[test]
fn js_prototypes_cost_matrix_lodash_constants_segments_and_console() {
    let user = UserId(1);
    let r0: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "p1");
    let mut room = make_colony_room(r0, 100, user);
    room.creeps.push(Creep::new(
        ObjId::from_u64(500),
        "scout",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    ));
    world.insert_room(room);

    let src = r#"
    Creep.prototype.tag = function() { return 'creep:' + this.name; };
    Room.prototype.summary = function() { return this.name + ':' + this.find(FIND_MY_SPAWNS).length; };

    module.exports.loop = function() {
      const r = Game.rooms['W0N0'];
      const c = Game.creeps['scout'];
      const sp = Game.spawns['Spawn100'];
      if (Game.time === 100) {
        // 1. Prototype & instanceof checks
        const protoOk = (c instanceof Creep) && (c instanceof RoomObject)
          && (sp instanceof StructureSpawn) && (sp instanceof OwnedStructure) && (sp instanceof Structure)
          && (r instanceof Room) && c.tag() === 'creep:scout' && r.summary() === 'W0N0:1';

        // 2. PathFinder.CostMatrix + roomCallback steering around blocked column x=12 (except y=15)
        const cm = new PathFinder.CostMatrix();
        for (let y = 1; y < 49; y++) {
          if (y !== 15) cm.set(12, y, 255);
        }
        const rt = PathFinder.CostMatrix.deserialize(cm.clone().serialize());
        const pathRes = PathFinder.search(
          new RoomPosition(10, 10, 'W0N0'),
          { pos: new RoomPosition(14, 10, 'W0N0'), range: 0 },
          { roomCallback: () => rt }
        );
        const crossedAt15 = pathRes.path.some(p => p.x === 12 && p.y === 15);
        const blocked = PathFinder.search(
          new RoomPosition(10, 10, 'W0N0'),
          { pos: new RoomPosition(14, 10, 'W0N0'), range: 0 },
          { roomCallback: () => false }
        ).incomplete;

        // 3. Single-source constants & global lodash `_`
        const constOk = BODYPART_COST.claim === 600
          && CONSTRUCTION_COST.spawn === 15000
          && CONTROLLER_STRUCTURES.tower[8] === 6
          && POWER_INFO[PWR_GENERATE_OPS].cooldown === 50
          && !!COMMODITIES[RESOURCE_BATTERY]
          && _.sum([10, 20, 30]) === 60
          && _.size(_.groupBy([{ k: 'a' }, { k: 'b' }, { k: 'a' }], 'k').a) === 2;

        // 4. RawMemory.segments
        RawMemory.setActiveSegments([5]);
        RawMemory.segments[5] = 'seg5-payload';
        console.log([protoOk, crossedAt15, blocked, constOk].join('|'));
      } else {
        console.log('seg5=' + RawMemory.segments[5]);
      }
    };
    "#;

    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let snap1 = overtick_engine::WorldSnapshot::for_user(&world, user);
    let r1 = bot
        .run_owned_snapshot_with_console(
            snap1.to_tick_snapshot(),
            snap1.all_terrains(),
            vec![],
            &["'console:' + (Game.time + 1)".to_owned()],
        )
        .unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::Ok);
    assert_eq!(r1.output.logs, vec!["true|true|true|true"]);
    assert_eq!(r1.console_results, vec!["console:101"]);

    world.time = 101;
    let r2 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r2.outcome, V8TickOutcome::Ok);
    assert_eq!(r2.output.logs, vec!["seg5=seg5-payload"]);
}

#[test]
fn js_official_api_parity_body_store_memory_find_moveto_lodash_pathfinder() {
    let user = UserId(1);
    let enemy = UserId(2);
    let r0: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "p1");
    world.register_user(enemy, "enemy");

    let mut room = make_colony_room(r0, 100, user);
    let mut c1 = Creep::new(
        ObjId::from_u64(601),
        "miner",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    c1.body[0].boost = Some(ResourceType::UtriumOxide);
    c1.store.add(ResourceType::Energy, 10);
    room.creeps.push(c1);

    let mut spawning_creep = Creep::new(
        ObjId::from_u64(602),
        "newborn",
        user,
        Pos::new(25, 20).unwrap(),
        &[BodyPartType::Move],
    );
    spawning_creep.spawning = true;
    room.creeps.push(spawning_creep);

    // Neutral container + enemy extension + wall blocking direct path (10,10)->(12,10) + empty lab
    room.structures.push(Structure {
        id: ObjId::from_u64(610),
        pos: Pos::new(15, 15).unwrap(),
        owner: None,
        hits: 250_000,
        hits_max: 250_000,
        store: Store::with_general_capacity(2000),
        off: false,
        data: StructureData::Container { next_decay_time: 5000 },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(611),
        pos: Pos::new(16, 15).unwrap(),
        owner: Some(enemy),
        hits: 1000,
        hits_max: 1000,
        store: Store::with_resource_capacity(ResourceType::Energy, 50),
        off: false,
        data: StructureData::Extension,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(612),
        pos: Pos::new(11, 10).unwrap(),
        owner: None,
        hits: 1,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::wall(),
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(613),
        pos: Pos::new(17, 15).unwrap(),
        owner: Some(user),
        hits: 5000,
        hits_max: 5000,
        store: Store::for_empty_lab(),
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    room.deposits.push(overtick_types::Deposit {
        id: ObjId::from_u64(614),
        pos: Pos::new(18, 15).unwrap(),
        deposit_type: ResourceType::Mist,
        harvested: 1000,
        cooldown_time: 103,
        decay_time: 50_000,
    });
    world.insert_room(room);

    let src = r#"
    const lodash = require('lodash');
    module.exports.loop = function() {
      const r = Game.rooms['W0N0'];
      if (Game.time === 100) {
        const c = Game.creeps['miner'];
        const sp = Game.spawns['Spawn100'];
        const lab = Game.getObjectById('000000000000000000000265');
        const dep = r.find(FIND_DEPOSITS)[0];

        // 1. Creep.body + Store Proxy
        const bodyOk = c.body[0].type === WORK && c.body[0].boost === 'UO'
          && c.getActiveBodyparts(WORK) === 1;
        const storeOk = c.store[RESOURCE_ENERGY] === 10
          && c.store[RESOURCE_HYDROGEN] === 0
          && c.store.getUsedCapacity() === 10
          && c.store.getFreeCapacity(RESOURCE_ENERGY) === 40
          && sp.store.getUsedCapacity() === null
          && sp.store.getUsedCapacity(RESOURCE_ENERGY) === 300
          && lab.store.getFreeCapacity(RESOURCE_UTRIUM) === 3000;

        // 2. Live Memory accessors
        c.memory.role = 'miner';
        r.memory.tag = 'base';
        sp.memory.seq = 7;
        const memOk = Memory.creeps['miner'].role === 'miner'
          && Memory.rooms['W0N0'].tag === 'base'
          && Memory.spawns['Spawn100'].seq === 7;

        // 3. official lodash 3.10.1 implicit + explicit chaining + require('lodash')
        const lodashOk = lodash === _
          && _.VERSION === '3.10.1'
          && _([{ k: 'a', v: 2 }, { k: 'b', v: 9 }, { k: 'a', v: 3 }])
              .filter({ k: 'a' }).map('v').sum() === 5
          && _.chain([{ k: 'a', v: 2 }, { k: 'b', v: 9 }, { k: 'a', v: 3 }])
              .filter({ k: 'a' }).map('v').sum().value() === 5;

        // 4. Room.find parity (exclude spawning creeps, exclude neutral from hostile structures, object filter)
        const findOk = r.find(FIND_CREEPS).length === 1
          && Object.keys(Game.creeps).length === 2
          && r.find(FIND_HOSTILE_STRUCTURES).length === 1
          && r.find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_CONTAINER } }).length === 1;

        // 5. moveTo(x, y) around obstacle + visualizePathStyle + reusePath + serializePath/deserializePath
        const moveCode = c.moveTo(12, 10, { range: 0, visualizePathStyle: { stroke: '#fff' }, reusePath: 5 });
        const path = r.findPath(new RoomPosition(10, 10, 'W0N0'), new RoomPosition(12, 10, 'W0N0'));
        const avoidsWall = path.length > 0 && !path.some(s => s.x === 11 && s.y === 10)
          && !!c.memory._move && typeof c.memory._move.path === 'string';
        const rtPath = Room.deserializePath(Room.serializePath(path));
        const serOk = rtPath.length === path.length && rtPath[0].direction === path[0].direction;

        // 6. 8-sector getDirectionTo + PathFinder clamping + REACTIONS/BOOSTS/EVENT_* + Spawn placeholder + Deposit + Market + GCL/CPU
        const p0 = new RoomPosition(10, 10, 'W0N0');
        const dirOk = p0.getDirectionTo(12, 11) === BOTTOM_RIGHT && p0.getDirectionTo(13, 11) === RIGHT;
        PathFinder.use(true);
        const pf = PathFinder.search(p0, { pos: new RoomPosition(12, 10, 'W0N0'), range: 0 }, {
          plainCost: 1.9, swampCost: 999, heuristicWeight: 15, maxOps: 100
        });
        const pfClamped = PathFinder.search(p0, { pos: new RoomPosition(12, 10, 'W0N0'), range: 0 }, {
          maxOps: -1
        });
        const pfZeroFallback = PathFinder.search(p0, { pos: new RoomPosition(12, 10, 'W0N0'), range: 0 }, {
          maxOps: 0
        });
        const spCode = sp.spawnCreep([MOVE], 'instant1', { memory: { tag: 'new' } });
        const placeholderOk = spCode === OK && !!Game.creeps['instant1'] && Game.creeps['instant1'].spawning === true && Game.creeps['instant1'].memory.tag === 'new';
        const evLog = r.getEventLog();
        const miscOk = !pf.incomplete
          && pfClamped.incomplete && pfClamped.ops <= 1
          && !pfZeroFallback.incomplete
          && OBSTACLE_OBJECT_TYPES.includes('creep')
          && OBSTACLE_OBJECT_TYPES.includes('source')
          && REACTIONS.H.O === 'OH' && REACTIONS.O.H === 'OH' && REACTION_TIME.OH === 20
          && BOOSTS.work.UO.harvest === 3 && BOOSTS.tough.XGHO2.damage === 0.3
          && EVENT_HARVEST === 5 && Array.isArray(evLog)
          && placeholderOk
          && Game.market.calcTransactionCost(1000, 'W0N0', 'W1N0') === 33
          && dep.cooldown === 3 && dep.lastCooldown === 4
          && Game.gcl.level === 1 && Game.gcl.progressTotal === 1000000
          && Game.cpu.bucket === 10000 && Room.Terrain === RoomTerrain;

        console.log([bodyOk, storeOk, memOk, lodashOk, findOk, moveCode === OK, avoidsWall, serOk, dirOk, miscOk].join('|'));
      } else {
        console.log('ext=' + Memory.externalFlag);
      }
    };
    "#;

    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let r1 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::Ok, "logs: {:?}", r1.output.logs);
    assert_eq!(r1.output.logs, vec!["true|true|true|true|true|true|true|true|true|true"]);
    assert_eq!(r1.accepted_intents, 2);
    assert!(
        r1.output.visuals.get("W0N0").is_some_and(|v| v.contains(r#""t":"p""#)),
        "expected RoomVisual poly from visualizePathStyle: {:?}",
        r1.output.visuals
    );

    // Simulate external POST /api/user/memory update between ticks
    world.time = 101;
    let snap2 = overtick_engine::WorldSnapshot::for_user_with_memory(
        &world,
        user,
        br#"{"creeps":{},"externalFlag":42}"#,
    );
    let r2 = bot.run_snapshot(&snap2).unwrap();
    assert_eq!(r2.outcome, V8TickOutcome::Ok, "logs: {:?}", r2.output.logs);
    assert_eq!(r2.output.logs, vec!["ext=42"]);
}

#[test]
fn js_bot_loads_binary_wasm_module_via_require() {
    use overtick_runtime_v8::JsModule;

    let user = UserId(1);
    let mut world = World::new(1);
    world.register_user(user, "wasm_js");
    world.insert_room(make_colony_room("W0N0".parse().unwrap(), 100, user));

    let mut bundle = BTreeMap::new();
    bundle.insert(
        "main".to_owned(),
        JsModule::Text(
            r#"
            const wasmBytes = require('adder');
            const mod = new WebAssembly.Module(wasmBytes);
            const inst = new WebAssembly.Instance(mod);
            module.exports.loop = function() {
              console.log('wasm=' + inst.exports.add(19, 23) + '|len=' + wasmBytes.byteLength);
            };
            "#
            .to_owned(),
        ),
    );
    bundle.insert(
        "adder".to_owned(),
        JsModule::Binary {
            binary: "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=".to_owned(),
        },
    );

    let mut bot = V8BotInstance::new_bundle(&bundle, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok, "logs: {:?}", res.output.logs);
    assert_eq!(res.output.logs, vec!["wasm=42|len=41"]);
}

#[test]
fn js_game_api_matches_official_engine_oracle() {
    use std::{io::Write, process::Stdio};

    use simd_json::{json, prelude::*};

    let user = UserId(1);
    let enemy = UserId(2);
    let r0: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "p1");
    world.register_user(enemy, "enemy");
    world.users.get_mut(&user).unwrap().gcl = 2_500_000;
    world.users.get_mut(&user).unwrap().power = 4_500;

    let mut room = make_colony_room(r0, 100, user);
    let mut c1 = Creep::new(
        ObjId::from_u64(601),
        "miner",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    c1.body[0].boost = Some(ResourceType::UtriumOxide);
    c1.age_time = Some(1500);
    c1.store.add(ResourceType::Energy, 10);
    room.creeps.push(c1);

    let mut c2 = Creep::new(
        ObjId::from_u64(602),
        "newborn",
        user,
        Pos::new(25, 20).unwrap(),
        &[BodyPartType::Move],
    );
    c2.spawning = true;
    room.creeps.push(c2);

    room.structures.push(Structure {
        id: ObjId::from_u64(610),
        pos: Pos::new(15, 15).unwrap(),
        owner: None,
        hits: 250_000,
        hits_max: 250_000,
        store: Store::with_general_capacity(2000),
        off: false,
        data: StructureData::Container { next_decay_time: 5000 },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(611),
        pos: Pos::new(16, 15).unwrap(),
        owner: Some(enemy),
        hits: 1000,
        hits_max: 1000,
        store: Store::with_resource_capacity(ResourceType::Energy, 50),
        off: false,
        data: StructureData::Extension,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(613),
        pos: Pos::new(17, 15).unwrap(),
        owner: Some(user),
        hits: 5000,
        hits_max: 5000,
        store: Store::for_empty_lab(),
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    room.deposits.push(overtick_types::Deposit {
        id: ObjId::from_u64(614),
        pos: Pos::new(18, 15).unwrap(),
        deposit_type: ResourceType::Mist,
        harvested: 1000,
        cooldown_time: 103,
        decay_time: 50_000,
    });
    world.insert_room(room.clone());

    let probe_fn = r#"function() {
      const r = Game.rooms['W0N0'];
      const c = Game.creeps['miner'];
      const sp = Game.spawns['Spawn100'];
      const ctrl = r.controller;
      const lab = r.find(FIND_MY_STRUCTURES, { filter: { structureType: STRUCTURE_LAB } })[0];
      const cont = r.find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_CONTAINER } })[0];
      const dep = r.find(FIND_DEPOSITS)[0];
      const p0 = new RoomPosition(10, 10, 'W0N0');
      return {
        body: c.body,
        workParts: c.getActiveBodyparts(WORK),
        ttl: c.ticksToLive,
        creepStore: {
          energy: c.store[RESOURCE_ENERGY],
          H: c.store[RESOURCE_HYDROGEN],
          usedAll: c.store.getUsedCapacity(),
          usedE: c.store.getUsedCapacity(RESOURCE_ENERGY),
          capAll: c.store.getCapacity(),
          freeE: c.store.getFreeCapacity(RESOURCE_ENERGY),
        },
        spawnStore: {
          usedAll: sp.store.getUsedCapacity(),
          usedE: sp.store.getUsedCapacity(RESOURCE_ENERGY),
          capAll: sp.store.getCapacity(),
          capE: sp.store.getCapacity(RESOURCE_ENERGY),
          freeE: sp.store.getFreeCapacity(RESOURCE_ENERGY),
        },
        labFreeU: lab.store.getFreeCapacity(RESOURCE_UTRIUM),
        contMy: cont.my === undefined ? 'undef' : cont.my,
        ctrl: {
          level: ctrl.level,
          progress: ctrl.progress,
          progressTotal: ctrl.progressTotal,
          safeModeAvailable: ctrl.safeModeAvailable,
          isPowerEnabled: ctrl.isPowerEnabled,
        },
        deposit: { cooldown: dep.cooldown, lastCooldown: dep.lastCooldown, ticksToDecay: dep.ticksToDecay },
        findCounts: {
          creeps: r.find(FIND_CREEPS).length,
          myCreeps: r.find(FIND_MY_CREEPS).length,
          hostileStructs: r.find(FIND_HOSTILE_STRUCTURES).length,
          containers: r.find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_CONTAINER } }).length,
          sources: r.find(FIND_SOURCES).length,
        },
        dirs: [
          p0.getDirectionTo(12, 11),
          p0.getDirectionTo(13, 11),
          p0.getDirectionTo(10, 5),
          p0.getRangeTo(13, 15),
          p0.isNearTo(11, 11),
          p0.inRangeTo(13, 13, 3),
        ],
        gcl: { level: Game.gcl.level, progress: Math.round(Game.gcl.progress), progressTotal: Math.round(Game.gcl.progressTotal) },
        gpl: { level: Game.gpl.level, progress: Math.round(Game.gpl.progress), progressTotal: Math.round(Game.gpl.progressTotal) },
        txCost: Game.market.calcTransactionCost(1000, 'W0N0', 'W1N0'),
        reactions: [REACTIONS.H.O, REACTIONS.O.H, REACTION_TIME.OH],
        boosts: [BOOSTS.work.UO.harvest, BOOSTS.tough.XGHO2.damage],
        ctrlStructsWall: [CONTROLLER_STRUCTURES.constructedWall[1], CONTROLLER_STRUCTURES.constructedWall[2]],
        obstacles: OBSTACLE_OBJECT_TYPES.slice().sort(),
      };
    }"#;

    // 1. Run probe inside our V8 shim.js
    let v8_src = format!(
        "module.exports.loop = function() {{ console.log(JSON.stringify(({probe_fn})())); }};"
    );
    let mut bot = V8BotInstance::from_main_js(&v8_src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok, "v8 logs: {:?}", res.output.logs);
    let mut v8_bytes = res.output.logs[0].clone().into_bytes();
    let v8_report = simd_json::to_owned_value(&mut v8_bytes).unwrap();

    // 2. Run EXACT SAME probe against official @screeps/engine/src/game/game.js
    let room_objs = json!({
        "000000000000000000000065": {
            "_id": "000000000000000000000065", "type": "source", "room": "W0N0", "x": 20, "y": 20,
            "energy": 3000, "energyCapacity": 3000
        },
        "000000000000000000000066": {
            "_id": "000000000000000000000066", "type": "spawn", "room": "W0N0", "x": 25, "y": 20,
            "user": "1", "name": "Spawn100", "hits": 5000, "hitsMax": 5000,
            "store": { "energy": 300 }, "storeCapacityResource": { "energy": 300 }
        },
        "000000000000000000000067": {
            "_id": "000000000000000000000067", "type": "controller", "room": "W0N0", "x": 29, "y": 20,
            "user": "1", "level": 1, "progress": 0, "downgradeTime": 20100, "safeModeAvailable": 1
        },
        "000000000000000000000259": {
            "_id": "000000000000000000000259", "type": "creep", "room": "W0N0", "x": 10, "y": 10,
            "user": "1", "name": "miner", "hits": 300, "hitsMax": 300, "fatigue": 0, "spawning": false,
            "ageTime": 1500, "store": { "energy": 10 }, "storeCapacity": 50,
            "body": [
                { "type": "work", "hits": 100, "boost": "UO" },
                { "type": "carry", "hits": 100 },
                { "type": "move", "hits": 100 }
            ]
        },
        "00000000000000000000025a": {
            "_id": "00000000000000000000025a", "type": "creep", "room": "W0N0", "x": 25, "y": 20,
            "user": "1", "name": "newborn", "hits": 100, "hitsMax": 100, "fatigue": 0, "spawning": true,
            "store": {}, "storeCapacity": 0, "body": [{ "type": "move", "hits": 100 }]
        },
        "000000000000000000000262": {
            "_id": "000000000000000000000262", "type": "container", "room": "W0N0", "x": 15, "y": 15,
            "hits": 250000, "hitsMax": 250000, "store": {}, "storeCapacity": 2000, "nextDecayTime": 5000
        },
        "000000000000000000000263": {
            "_id": "000000000000000000000263", "type": "extension", "room": "W0N0", "x": 16, "y": 15,
            "user": "2", "hits": 1000, "hitsMax": 1000,
            "store": {}, "storeCapacityResource": { "energy": 50 }
        },
        "000000000000000000000265": {
            "_id": "000000000000000000000265", "type": "lab", "room": "W0N0", "x": 17, "y": 15,
            "user": "1", "hits": 5000, "hitsMax": 5000,
            "store": {}, "storeCapacity": 5000, "storeCapacityResource": { "energy": 2000 }
        },
        "000000000000000000000266": {
            "_id": "000000000000000000000266", "type": "deposit", "room": "W0N0", "x": 18, "y": 15,
            "depositType": "mist", "harvested": 1000, "cooldownTime": 103, "decayTime": 50000
        }
    });
    let req = json!({
        "mode": "game_api",
        "time": 100,
        "roomName": "W0N0",
        "userId": "1",
        "users": {
            "1": { "_id": "1", "username": "p1", "gcl": 2_500_000, "power": 4_500 },
            "2": { "_id": "2", "username": "enemy", "gcl": 0, "power": 0 }
        },
        "terrain": room.terrain.to_screeps_str(),
        "roomObjects": room_objs,
        "probeFn": probe_fn,
    })
    .encode();

    let probe_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("oracle/api_diff_probe.cjs");
    let mut child = Command::new("node")
        .arg(probe_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn node oracle probe");
    child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle stderr: {}", String::from_utf8_lossy(&out.stderr));
    let mut oracle_bytes = out.stdout;
    let oracle_report = simd_json::to_owned_value(&mut oracle_bytes).unwrap();

    assert_eq!(
        v8_report, oracle_report,
        "V8 shim.js diverged from official @screeps/engine/src/game/*"
    );
}

#[test]
fn js_runtime_global_constants_memhack_segments_and_lodash_parity() {
    use std::process::Command;

    let user = UserId(1);
    let mut world = World::new(1);
    world.register_user(user, "hive");
    let mut room = make_colony_room("W0N0".parse().unwrap(), 100, user);
    room.creeps.push(Creep::new(
        ObjId::from_u64(701),
        "worker",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    ));
    room.creeps.push(Creep::new(
        ObjId::from_u64(702),
        "Keeper1",
        UserId::SOURCE_KEEPER,
        Pos::new(12, 10).unwrap(),
        &[BodyPartType::Attack],
    ));
    if let Some(sp) = room
        .structures
        .iter_mut()
        .find(|s| s.structure_type() == overtick_types::StructureType::Spawn)
    {
        sp.data = StructureData::Spawn {
            name: "Spawn100".into(),
            spawning: Some(overtick_types::SpawningCreep {
                name: "child".into(),
                need_time: 3,
                spawn_time: 4,
                directions: vec![overtick_types::Direction::Top, overtick_types::Direction::Right]
                    .into(),
            }),
        };
    }
    world.insert_room(room);

    let oracle_keys_out = Command::new("node")
        .arg("-e")
        .arg("console.log(JSON.stringify(require('./oracle/node_modules/@screeps/common/lib/constants')))")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
        .output()
        .expect("query @screeps/common constants");
    assert!(oracle_keys_out.status.success());
    let expected_constants_json = String::from_utf8(oracle_keys_out.stdout).unwrap();

    let script = format!(
        r#"
        const EXPECTED = {expected_constants_json};
        function norm(v) {{
          if (Array.isArray(v)) return v.map(norm);
          if (v && typeof v === 'object') {{
            const o = {{}};
            for (const k of Object.keys(v).sort()) o[k] = norm(v[k]);
            return o;
          }}
          return v;
        }}
        module.exports.loop = function() {{
          if (Game.time === 1) {{
            const missing = [];
            const mismatches = [];
            for (const [k, ev] of Object.entries(EXPECTED)) {{
              if (!(k in global)) {{
                missing.push(k);
              }} else {{
                const av = global[k];
                if (JSON.stringify(norm(av)) !== JSON.stringify(norm(ev))) {{
                  mismatches.push(k);
                  console.log('MISMATCH ' + k + ' actual=' + JSON.stringify(av).slice(0, 180) + ' expected=' + JSON.stringify(ev).slice(0, 180));
                }}
              }}
            }}
            const heap = Game.cpu.getHeapStatistics();
            const best = _.max({{ a: {{ score: {{ total: 2 }} }}, b: {{ score: {{ total: 9 }} }} }}, 'score.total');
            const r = Game.rooms['W0N0'];
            const c = Game.creeps['worker'];
            const sk = r.find(FIND_HOSTILE_CREEPS)[0];
            const sp = Game.spawns['Spawn100'];
            r.visual.circle(new RoomPosition(5, 6, 'W0N0'), {{ fill: '#f00' }});
            Game.map.visual.circle(new RoomPosition(5, 6, 'W0N0'), {{ fill: '#0f0' }});
            const lazyBefore = RawMemory._parsed === undefined;
            const memObj = Memory;
            console.log(JSON.stringify({{
              missing,
              mismatches,
              globalAlias: global === globalThis,
              memParsed: lazyBefore && RawMemory._parsed === memObj,
              interShardNull: InterShardMemory.getLocal() === null,
              heapLimitOk: typeof heap.heap_size_limit === 'number' && heap.heap_size_limit > 0,
              escaped: _.escape('<a>&"b"'),
              pad: _.padLeft('7', 3, '0') + '|' + _.padRight('7', 3, '0'),
              reduceEmpty: _.reduce([], (a, b) => a + b, undefined) === undefined,
              nestedMax: best && best.score && best.score.total,
              order: _.sortByOrder([{{a:1,b:2}},{{a:1,b:5}},{{a:2,b:1}}], ['a','b'], ['asc','desc']).map((x) => x.a * 10 + x.b),
              cap: _.capitalize('singleClaim'),
              rnd: _.round(12.3456, 2),
              powerMax: POWER_BANK_CAPACITY_MAX,
              nukeCenter: NUKE_DAMAGE[0],
              myUsername: c.owner.username,
              skUsername: sk.owner.username,
              protoNotShadowed: !Object.prototype.hasOwnProperty.call(c, 'moveTo') && !Object.prototype.hasOwnProperty.call(sp, 'isActive'),
              spawnDirs: sp.spawning.directions,
              openStatus: Game.map.getRoomStatus('W0N0').status,
              closedStatus: Game.map.getRoomStatus('E99S99').status,
              worldSize: Game.map.getWorldSize(),
              mapVisualOk: Game.map.visual.getSize() > 0,
              roomVisualPosOk: r.visual.export().includes('"x":5') && r.visual.export().includes('"y":6'),
            }}));
            RawMemory.setActiveSegments([0]);
          }} else {{
            console.log('seg0=' + JSON.stringify(RawMemory.segments[0]));
          }}
        }};
        "#
    );

    let modules = BTreeMap::from([("main".to_owned(), script)]);
    let cfg = V8SandboxConfig { max_log_bytes: 65536, ..V8SandboxConfig::default() };
    let mut bot = V8BotInstance::new(&modules, cfg).unwrap();
    let r1 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::Ok, "tick1 logs: {:?}", r1.output.logs);
    assert_eq!(r1.output.logs.len(), 1, "mismatches: {:?}", r1.output.logs);
    let mut raw = r1.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut raw).unwrap();
    let expected = simd_json::json!({
        "missing": [],
        "mismatches": [],
        "globalAlias": true,
        "memParsed": true,
        "interShardNull": true,
        "heapLimitOk": true,
        "escaped": "&lt;a&gt;&amp;&quot;b&quot;",
        "pad": "007|700",
        "reduceEmpty": true,
        "nestedMax": 9u64,
        "order": [15u64, 12u64, 21u64],
        "cap": "SingleClaim",
        "rnd": 12.35,
        "powerMax": 5000u64,
        "nukeCenter": 10_000_000u64,
        "myUsername": "hive",
        "skUsername": "Source Keeper",
        "protoNotShadowed": true,
        "spawnDirs": [1u64, 3u64],
        "openStatus": "normal",
        "closedStatus": "closed",
        "worldSize": 2u64,
        "mapVisualOk": true,
        "roomVisualPosOk": true,
    });
    assert_eq!(val, expected);

    world.time = 2;
    let r2 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r2.outcome, V8TickOutcome::Ok, "tick2 logs: {:?}", r2.output.logs);
    assert_eq!(r2.output.logs, vec![r#"seg0="""#]);
}

#[test]
fn js_room_object_find_closest_by_path_global_site_cap_and_map_visual() {
    use overtick_types::{ConstructionSite, StructureType, TileTerrain};

    let user = UserId(7);
    let mut world = World::new(10);
    world.register_user(user, "tester");

    let r_vis: RoomName = "W0N0".parse().unwrap();
    let r_hidden: RoomName = "W1N0".parse().unwrap();

    // Build W0N0 with a full vertical wall at x=20 sealing off target at (30, 25)
    let mut terrain = Terrain::plain();
    for y in 0..50u8 {
        terrain.set(Pos::new(20, y).unwrap(), TileTerrain::Wall);
    }
    let mut room_vis = RoomState::empty(r_vis, terrain);
    room_vis.creeps.push(Creep::new(
        ObjId::from_u64(1),
        "scout",
        user,
        Pos::new(10, 25).unwrap(),
        &[BodyPartType::Move],
    ));
    world.insert_room(room_vis);

    // Put 99 existing construction sites in a NON-VISIBLE room W1N0
    let mut room_hidden = RoomState::empty(r_hidden, Terrain::plain());
    for i in 0..99u32 {
        room_hidden.sites.push(ConstructionSite {
            id: ObjId::from_u64(500 + u64::from(i)),
            pos: Pos::new(2 + (i % 40) as u8, 2 + (i / 40) as u8).unwrap(),
            owner: user,
            structure_type: StructureType::Road,
            progress: 0,
            progress_total: 300,
            name: None,
        });
    }
    world.insert_room(room_hidden);

    let script = r#"
    module.exports.loop = function() {
      const r = Game.rooms['W0N0'];
      const c = Game.creeps['scout'];

      // 1. new RoomObject(x, y, roomName, effects)
      const ro = new RoomObject(10, 25, 'W0N0', [
        { power: PWR_OPERATE_SPAWN, effect: PWR_OPERATE_SPAWN, level: 2, endTime: 50 },
        { power: PWR_OPERATE_TOWER, effect: PWR_OPERATE_TOWER, level: 1, endTime: 5 }
      ]);

      // 2. findClosestByPath: unreachable -> null, on-square -> immediate, reachable -> closest
      const walledTarget = new RoomPosition(30, 25, 'W0N0');
      const unreachableRes = c.pos.findClosestByPath([walledTarget]);
      const sameTileTarget = new RoomPosition(10, 25, 'W0N0');
      const onSquareRes = c.pos.findClosestByPath([sameTileTarget, walledTarget]);
      const nearTarget = new RoomPosition(14, 25, 'W0N0');
      const farTarget = new RoomPosition(18, 25, 'W0N0');
      const reachableRes = c.pos.findClosestByPath([farTarget, nearTarget, walledTarget]);

      // 3. Global MAX_CONSTRUCTION_SITES (99 hidden + 1 visible = 100 OK, next = ERR_FULL)
      const site1 = r.createConstructionSite(12, 25, STRUCTURE_ROAD);
      const site2 = r.createConstructionSite(13, 25, STRUCTURE_ROAD);

      // 4. Game.map.visual flushed to host V8TickResult.map_visual
      Game.map.visual.circle(new RoomPosition(25, 25, 'W0N0'), { fill: '#00ff00' });

      console.log(JSON.stringify({
        roX: ro.pos.x,
        roY: ro.pos.y,
        roRoom: ro.room && ro.room.name,
        roEffectsLen: ro.effects.length,
        roTicksRem: ro.effects[0].ticksRemaining,
        unreachableIsNull: unreachableRes === null,
        onSquareOk: onSquareRes && onSquareRes.x === 10 && onSquareRes.y === 25,
        reachableX: reachableRes && reachableRes.x,
        site1,
        site2,
      }));
    };
    "#;

    let modules = BTreeMap::from([("main".to_owned(), script.to_owned())]);
    let mut bot = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok, "logs: {:?}", res.output.logs);
    assert_eq!(res.output.logs.len(), 1);
    let mut raw = res.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut raw).unwrap();
    assert_eq!(
        val,
        simd_json::json!({
            "roX": 10u64,
            "roY": 25u64,
            "roRoom": "W0N0",
            "roEffectsLen": 1u64,
            "roTicksRem": 40u64,
            "unreachableIsNull": true,
            "onSquareOk": true,
            "reachableX": 14u64,
            "site1": 0i64,
            "site2": -8i64,
        })
    );
    let mv = res.output.map_visual.as_deref().unwrap_or("");
    assert!(mv.contains(r#""t":"c""#) && mv.contains("#00ff00"), "map_visual={mv}");
}

#[test]
fn js_phase2_pathfinder_callback_terrain_events_cpu_and_api_parity() {
    use overtick_types::{
        DroppedResource, EventKind, RoomEvent, Structure, StructureData, StructureType,
    };

    let user = UserId(8);
    let mut world = World::new(25);
    world.register_user(user, "v8parity");

    let r0: RoomName = "W0N0".parse().unwrap();
    let mut room = RoomState::empty(r0, Terrain::plain());
    room.creeps.push(Creep::new(
        ObjId::from_u64(1),
        "c1",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move, BodyPartType::Work],
    ));
    let mut pb_store = Store::with_resource_capacity(ResourceType::Power, 3_500);
    pb_store.add(ResourceType::Power, 3_500);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(15, 15).unwrap(),
        owner: None,
        hits: 2_000_000,
        hits_max: 2_000_000,
        store: pb_store,
        off: false,
        data: StructureData::PowerBank { decay_time: 5000 },
    });
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(3),
        pos: Pos::new(11, 10).unwrap(),
        resource_type: ResourceType::Energy,
        amount: 250,
    });
    room.events.push(RoomEvent {
        object_id: ObjId::from_u64(1),
        kind: EventKind::Build {
            target_id: ObjId::from_u64(9),
            amount: 5,
            structure_type: StructureType::Road,
            pos: Pos::new(12, 34).unwrap(),
            incomplete: true,
        },
    });
    room.events.push(RoomEvent {
        object_id: ObjId::from_u64(1),
        kind: EventKind::Exit { room: "W1N0".parse().unwrap(), pos: Pos::new(49, 27).unwrap() },
    });
    world.insert_room(room);

    let script = r#"
    module.exports.loop = function() {
      const c = Game.creeps.c1;
      const room = Game.rooms.W0N0;
      let cbTerrainOk = false;
      const pf = PathFinder.search(new RoomPosition(5, 5, 'W0N0'), { pos: new RoomPosition(8, 5, 'W0N0'), range: 0 }, {
        roomCallback(rn) {
          const t = Game.map.getRoomTerrain(rn);
          cbTerrainOk = (t.get(5, 5) === 0);
          return new PathFinder.CostMatrix();
        }
      });
      const crossRange = new RoomPosition(10, 10, 'W0N0').getRangeTo(new RoomPosition(10, 10, 'W1N0'));
      const pb = room.find(FIND_STRUCTURES, { filter: s => s.structureType === STRUCTURE_POWER_BANK })[0];
      const lookE = room.lookForAt(LOOK_ENERGY, 11, 10);
      const evs = room.getEventLog();
      const buildEv = evs.find(e => e.event === EVENT_BUILD);
      const exitEv = evs.find(e => e.event === EVENT_EXIT);
      const mvOk = c.move(RIGHT);
      const cancelOk = c.cancelOrder('move');
      const cancelMiss = c.cancelOrder('move');
      const flagName = room.createFlag(20, 20);
      const flagImmediate = Boolean(Game.flags[flagName] && Game.flags[flagName].pos.x === 20);
      const heap = Game.cpu.getHeapStatistics();
      const hasReqCache = typeof require.cache === 'object' && require.cache !== null;
      console.log(JSON.stringify({
        cbTerrainOk,
        pfLen: pf.path.length,
        crossInf: crossRange === Infinity,
        pbPower: pb.power,
        pbMy: pb.my,
        pbOwner: pb.owner && pb.owner.username,
        lookELen: lookE.length,
        lookEAmount: lookE[0] && lookE[0].energy,
        buildXY: [buildEv.data.x, buildEv.data.y],
        exitXY: [exitEv.data.x, exitEv.data.y],
        mvOk,
        cancelOk,
        cancelMiss,
        flagImmediate,
        bucketOk: Game.cpu.bucket >= 0 && Game.cpu.tickLimit > 0,
        heapOk: heap && heap.heap_size_limit > 0,
        hasReqCache,
      }));
    };
    "#;

    let modules = BTreeMap::from([("main".to_owned(), script.to_owned())]);
    let mut bot = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok, "logs: {:?}", res.output.logs);
    let mut raw = res.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut raw).unwrap();
    assert_eq!(
        val,
        simd_json::json!({
            "cbTerrainOk": true,
            "pfLen": 3u64,
            "crossInf": true,
            "pbPower": 3500u64,
            "pbMy": false,
            "pbOwner": "Power Bank",
            "lookELen": 1u64,
            "lookEAmount": 250u64,
            "buildXY": [12u64, 34u64],
            "exitXY": [49u64, 27u64],
            "mvOk": 0i64,
            "cancelOk": 0i64,
            "cancelMiss": -5i64,
            "flagImmediate": true,
            "bucketOk": true,
            "heapOk": true,
            "hasReqCache": true,
        })
    );
    // Cancelled move must NOT be emitted in intents
    assert!(
        res.intents.get(&r0).is_none_or(Vec::is_empty),
        "cancelOrder must remove queued move intent"
    );
}

#[test]
fn js_audit_v8_parity_memory_isactive_proto_spawn_pathfinder_and_visuals() {
    use overtick_types::{ConstructionSite, Ruin, StructureType, Tombstone};

    let user = UserId(1);
    let r0: RoomName = "W0N0".parse().unwrap();
    let r_hidden: RoomName = "W1N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "audit_js");
    let mut room = make_colony_room(r0, 100, user);
    // RCL 1 controller -> tower and lab must report isActive() === false!
    room.structures.push(Structure {
        id: ObjId::from_u64(801),
        pos: Pos::new(26, 20).unwrap(),
        owner: Some(user),
        hits: 3000,
        hits_max: 3000,
        store: Store::with_resource_capacity(ResourceType::Energy, 1000),
        off: false,
        data: StructureData::Tower,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(802),
        pos: Pos::new(27, 20).unwrap(),
        owner: Some(user),
        hits: 5000,
        hits_max: 5000,
        store: Store::for_empty_lab(),
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    let mut creep = Creep::new(
        ObjId::from_u64(803),
        "mover",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move, BodyPartType::Carry],
    );
    creep.store.add(ResourceType::Energy, 30);
    room.creeps.push(creep);
    room.tombstones.push(Tombstone {
        id: ObjId::from_u64(804),
        pos: Pos::new(12, 12).unwrap(),
        creep_id: ObjId::from_u64(805),
        creep_name: "dead1".into(),
        creep_owner: user,
        creep_body: vec![BodyPartType::Move],
        creep_ticks_to_live: Some(100),
        creep_saying: Some("bye".into()),
        power_creep: None,
        death_time: 99,
        decay_time: 104,
        store: Store::with_general_capacity(50),
    });
    room.ruins.push(Ruin {
        id: ObjId::from_u64(806),
        pos: Pos::new(13, 12).unwrap(),
        structure_id: ObjId::from_u64(807),
        structure_type: StructureType::Tower,
        structure_owner: Some(user),
        structure_hits_max: 3000,
        destroy_time: 99,
        decay_time: 599,
        store: Store::with_general_capacity(1000),
    });
    world.insert_room(room);

    // Hidden room with player's construction site -> must appear in Game.constructionSites & getObjectById
    let mut hidden_room = RoomState::empty(r_hidden, Terrain::plain());
    hidden_room.sites.push(ConstructionSite {
        id: ObjId::from_u64(808),
        pos: Pos::new(15, 15).unwrap(),
        owner: user,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });
    world.insert_room(hidden_room);

    // 1. Pure RawMemory bot (never accesses Memory) must NOT overwrite RawMemory
    {
        let raw_bot_src = r#"
        module.exports.loop = function() {
          const raw = RawMemory.get();
          console.log('raw=' + raw + '|parsed=' + (RawMemory._parsed === undefined));
        };
        "#;
        let mut raw_bot =
            V8BotInstance::from_main_js(raw_bot_src, V8SandboxConfig::default()).unwrap();
        let snap_raw = overtick_engine::WorldSnapshot::for_user_with_memory(
            &world,
            user,
            b"NON_JSON_RAW_DATA",
        );
        let raw_res = raw_bot.run_snapshot(&snap_raw).unwrap();
        assert_eq!(raw_res.outcome, V8TickOutcome::Ok);
        assert_eq!(raw_res.output.logs, vec!["raw=NON_JSON_RAW_DATA|parsed=true"]);
        assert!(
            raw_res.output.raw_memory.is_none(),
            "pure RawMemory bot must not overwrite RawMemory"
        );
    }

    // 2. Comprehensive API audit assertions
    {
        let audit_src = r#"
        module.exports.loop = function() {
          const r = Game.rooms['W0N0'];
          const sp = Game.spawns['Spawn100'];
          const c = Game.creeps['mover'];
          const tower = Game.getObjectById('000000000000000000000321');
          const lab = Game.getObjectById('000000000000000000000322');
          const tomb = Game.getObjectById('000000000000000000000324');
          const ruin = Game.getObjectById('000000000000000000000326');
          const hiddenSite = Game.getObjectById('000000000000000000000328');

          // C3: Structure.isActive()
          const activeOk = sp.isActive() === true && tower.isActive() === false && lab.isActive() === false;
          // H1: Empty lab hybrid store
          const labStoreOk = lab.store.getUsedCapacity() === 0 && lab.store.getFreeCapacity(RESOURCE_HYDROGEN) === 3000;
          // C4: prototype non-enumerable memory
          const protoMemOk = !Object.prototype.hasOwnProperty.call(c, 'memory')
            && !Object.prototype.hasOwnProperty.call(r, 'memory')
            && !Object.keys(c).includes('memory');
          // C5: 2-arg createCreep(body, memory) deterministic + C6: empty energyStructures
          const emptyDry = sp.spawnCreep([MOVE], 'e1', { dryRun: true, energyStructures: [] });
          const emptyLive = sp.spawnCreep([MOVE], 'e1', { energyStructures: [] });
          const createdName = sp.createCreep([MOVE], { tag: 'legacy' });
          const spawnOk = emptyDry === ERR_NOT_ENOUGH_ENERGY
            && emptyLive === ERR_NOT_ENOUGH_ENERGY
            && typeof createdName === 'string' && Game.creeps[createdName].memory.tag === 'legacy';
          // H11: string dir coercion & float drop amount
          const coerceOk = c.move('3') === OK && c.drop(RESOURCE_ENERGY, 12.9) === OK;
          // H12: RoomPosition validation & getDirectionTo(samePos) === undefined
          let badPosThrew = false;
          try { new RoomPosition(-1, 50, 'bad'); } catch (_) { badPosThrew = true; }
          const posOk = badPosThrew && c.pos.getDirectionTo(c.pos) === undefined && !c.pos.inRangeTo({ x: 10, y: 10 }, 5);
          // H13: cpuLimit === tickLimit & unlock
          const cpuOk = Game.cpuLimit === Game.cpu.tickLimit && typeof Game.cpu.unlock === 'function';
          // H14: Tombstone.creep & Ruin.structure prototypes
          const tombRuinOk = (tomb.creep instanceof Creep) && tomb.creep.saying === 'bye'
            && (ruin.structure instanceof StructureTower) && ruin.structure.hitsMax === 3000;
          // H15: hidden constructionSites
          const hiddenSiteOk = !!hiddenSite && !!Game.constructionSites[hiddenSite.id] && hiddenSite.room === undefined;
          // H9: UTF-16 RawMemory & defaultPublicSegment & publicSegments > 10 & foreign null
          RawMemory.setDefaultPublicSegment(7);
          RawMemory.setPublicSegments([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
          RawMemory.setActiveForeignSegment('bob', null);
          // M19: roomCallback exception aborts immediately
          let cbCalls = 0;
          let pfThrew = false;
          try {
            PathFinder.search(new RoomPosition(10, 10, 'W0N0'), { pos: new RoomPosition(12, 10, 'W0N0'), range: 0 }, {
              roomCallback() { cbCalls++; throw new Error('boom'); }
            });
          } catch (e) { pfThrew = String(e).includes('boom'); }
          const pfAbortOk = pfThrew && cbCalls === 1;
          // M21: official MapVisual JSON format
          Game.map.visual.circle(new RoomPosition(10, 10, 'W0N0'), { fill: '#f00' });
          const mvJson = JSON.parse(Game.map.visual.export());
          const mvOk = mvJson.t === 'c' && mvJson.x === 10 && mvJson.y === 10 && mvJson.n === 'W0N0';

          console.log(JSON.stringify({
            activeOk, labStoreOk, protoMemOk, spawnOk, coerceOk, posOk, cpuOk,
            tombRuinOk, hiddenSiteOk, pfAbortOk, mvOk,
          }));
        };
        "#;
        let mut bot = V8BotInstance::from_main_js(audit_src, V8SandboxConfig::default()).unwrap();
        let res = bot.run_tick(&world, user).unwrap();
        assert_eq!(res.outcome, V8TickOutcome::Ok, "logs: {:?}", res.output.logs);
        assert_eq!(res.output.default_public_segment, Some(Some(7)));
        assert_eq!(res.output.public_segments.as_ref().map(Vec::len), Some(12));
        assert_eq!(res.output.foreign_request, Some(("bob".to_owned(), None)));
        let mut raw = res.output.logs[0].as_bytes().to_vec();
        let val = simd_json::to_owned_value(&mut raw).unwrap();
        assert_eq!(
            val,
            simd_json::json!({
                "activeOk": true,
                "labStoreOk": true,
                "protoMemOk": true,
                "spawnOk": true,
                "coerceOk": true,
                "posOk": true,
                "cpuOk": true,
                "tombRuinOk": true,
                "hiddenSiteOk": true,
                "pfAbortOk": true,
                "mvOk": true,
            })
        );
    }

    // 3. H13: Game.cpu.halt() terminates immediately, resets isolate cleanly, and skips Memory save
    {
        let halt_src = r#"
        module.exports.loop = function() {
          Memory.shouldNotSave = true;
          Game.cpu.halt();
          console.log('unreachable');
        };
        "#;
        let mut halt_bot =
            V8BotInstance::from_main_js(halt_src, V8SandboxConfig::default()).unwrap();
        let halt_res = halt_bot.run_tick(&world, user).unwrap();
        assert_eq!(halt_res.outcome, V8TickOutcome::Ok);
        assert!(halt_res.output.logs.is_empty(), "halt must stop before unreachable log");
        assert!(halt_res.output.raw_memory.is_none(), "halt must skip Memory writeback");
    }
}

#[test]
fn js_deep_audit_criticals_and_highs_parity() {
    use overtick_types::StructureType;
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let hidden: RoomName = "E0N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(user, "auditor");
    world.insert_room(make_colony_room(home, 200, user));
    let mut hidden_room = RoomState::empty(hidden, Terrain::plain());
    let hidden_site_id = ObjId::from_u64(777);
    hidden_room.sites.push(overtick_types::ConstructionSite {
        id: hidden_site_id,
        pos: Pos::new(15, 15).unwrap(),
        owner: user,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });
    world.insert_room(hidden_room);

    // C1, C2, C3, H13, H14, H18, H19, H20, H23
    let src = r#"
    module.exports.loop = function() {
      const room = Game.rooms.W0N0;
      const spawn = Object.values(Game.spawns)[0];

      // C1: for..in Store must NOT yield 'toString'
      const storeKeys = [];
      for (const k in spawn.store) storeKeys.push(k);
      const c1Ok = !storeKeys.includes('toString') && storeKeys.includes(RESOURCE_ENERGY);

      // C2: RoomPosition prototype getters are enumerable (matching official rooms.js:903-956)
      const p1 = new RoomPosition(5, 5, 'W0N0');
      p1.tag = 'mine';
      const posKeys = [];
      for (const k in p1) posKeys.push(k);
      const pj = p1.toJSON();
      const c2Ok = posKeys.includes('x') && posKeys.includes('y') && posKeys.includes('roomName')
        && pj.x === 5 && pj.y === 5 && pj.roomName === 'W0N0' && pj.tag === 'mine';

      // C3: JSON.stringify(room) and JSON.stringify(spawn) do not throw circular structure errors
      let c3Ok = false;
      try {
        const rs = JSON.stringify(room);
        const ss = JSON.stringify(spawn);
        c3Ok = rs.includes('"W0N0"') && ss.includes(spawn.name);
      } catch (_) {}

      // H13: ConstructionSite.remove() succeeds in non-visible room
      const blindSite = Object.values(Game.constructionSites).find((s) => s.pos.roomName === 'E0N0');
      const h13Ok = !!blindSite && blindSite.remove() === OK;

      // H14: RoomPosition.lookFor(LOOK_TERRAIN) works without room vision
      const h14Ok = new RoomPosition(10, 10, 'E0N0').lookFor(LOOK_TERRAIN)[0] === 'plain';

      // H18: RawMemory.set(nonString) throws
      let h18Ok = false;
      try { RawMemory.set(undefined); } catch (_) { h18Ok = true; }

      RawMemory.segments[3] = 'saved-ok';

      // H20: InterShardMemory setLocal persists across Game.cpu.halt()
      if (Game.time === 200) {
        InterShardMemory.setLocal('persist-me');
      }
      const h20Val = InterShardMemory.getLocal();

      // H23: RoomVisual.export() returns undefined when empty and trailing \n when non-empty
      const emptyExp = room.visual.export();
      room.visual.circle(1, 2);
      const nonEmptyExp = room.visual.export();
      const h23Ok = emptyExp === undefined && typeof nonEmptyExp === 'string' && nonEmptyExp.endsWith('\n');

      console.log(JSON.stringify({ c1Ok, c2Ok, c3Ok, h13Ok, h14Ok, h18Ok, h20Val, h23Ok }));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let r1 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::Ok);
    assert_eq!(r1.output.segments.get(&3).map(String::as_str), Some("saved-ok"));
    assert!(r1.intents.get(&hidden).is_some_and(|v| !v.is_empty()));
    let mut log_bytes = r1.output.logs[0].as_bytes().to_vec();
    let parsed = simd_json::to_owned_value(&mut log_bytes).unwrap();
    assert_eq!(
        parsed,
        simd_json::json!({
            "c1Ok": true,
            "c2Ok": true,
            "c3Ok": true,
            "h13Ok": true,
            "h14Ok": true,
            "h18Ok": true,
            "h20Val": "persist-me",
            "h23Ok": true,
        })
    );

    // Official runtime.js catches the timeout: intents and Memory still commit.
    let timeout_src = r#"
    module.exports.loop = function() {
      Object.values(Game.spawns)[0].spawnCreep([MOVE], 'Commits');
      Memory.touched = 1;
      while (true) {}
    };
    "#;
    let cfg = V8SandboxConfig { timeout_ms: 40, ..V8SandboxConfig::default() };
    let mut tbot = V8BotInstance::from_main_js(timeout_src, cfg).unwrap();
    let tr = tbot.run_tick(&world, user).unwrap();
    assert_eq!(tr.outcome, V8TickOutcome::TimedOut);
    assert!(!tr.intents.is_empty(), "timed-out tick keeps submitted intents");
    let mem = String::from_utf8(tr.output.raw_memory.clone().unwrap()).unwrap();
    assert!(mem.contains(r#""touched":1"#), "{mem}");

    // H15: top-level main without module.exports.loop re-executes every tick
    let script_src = r#"console.log('tick:' + Game.time);"#;
    let mut sbot = V8BotInstance::from_main_js(script_src, V8SandboxConfig::default()).unwrap();
    let s1 = sbot.run_tick(&world, user).unwrap();
    world.time = 201;
    let s2 = sbot.run_tick(&world, user).unwrap();
    assert_eq!(s1.output.logs, vec!["tick:200"]);
    assert_eq!(s2.output.logs, vec!["tick:201"]);
}

#[test]
fn market_history_and_snapshot_privacy_match_official() {
    use simd_json::prelude::TypedScalarValue;

    let home: RoomName = "E0N0".parse().unwrap();
    let user = UserId(1);
    let mut world = World::new(200);
    world.register_user(user, "alice");
    world.insert_room(make_colony_room(home, 100, user));
    let enemy = UserId(20);
    world.register_user(enemy, "enemy");
    world.market_history.push(overtick_types::MarketHistoryEntry {
        resource_type: ResourceType::Energy,
        date: "day-0001".into(),
        transactions: 3,
        volume: 1500,
        avg_price_milli: 2_500,
        stddev_price_milli: 375,
        sum_price_milli: 0,
        sum_price_milli_sq: 0,
    });
    let other_order_id = ObjId::from_u64(9001);
    world.orders.insert(
        other_order_id,
        overtick_types::MarketOrder {
            id: other_order_id,
            user: Some(enemy),
            order_type: overtick_types::OrderType::Sell,
            resource_type: ResourceType::Energy,
            room_name: Some(home),
            price_milli: 1_000,
            total_amount: 5000,
            remaining_amount: 1000,
            amount: 1000,
            active: true,
            created: 1,
        },
    );
    world.rooms.get_mut(&home).unwrap().creeps.push(Creep {
        id: ObjId::from_u64(9002),
        name: "enemy_spy".into(),
        owner: enemy,
        pos: Pos::new(26, 25).unwrap(),
        body: vec![overtick_types::BodyPart::fresh(BodyPartType::Move)],
        hits: 100,
        hits_max: 100,
        fatigue: 0,
        store: Store::default(),
        age_time: Some(1500),
        spawning: false,
        say: Some(overtick_types::Say { message: "topsecret".into(), is_public: false }),
        stronghold_id: None,
        user_summoned: None,
    });

    let src = r#"
    let intercepted = false;
    const origParse = JSON.parse;
    JSON.parse = function(s) {
      if (typeof s === 'string' && s.includes('topsecret')) intercepted = true;
      return origParse.apply(this, arguments);
    };
    module.exports.loop = function() {
      const hist = Game.market.getHistory(RESOURCE_ENERGY);
      const spy = Object.values(Game.rooms)[0].find(FIND_HOSTILE_CREEPS)[0];
      console.log(JSON.stringify({
        avgPrice: hist[0].avgPrice,
        stddevPrice: hist[0].stddevPrice,
        spySaying: spy && spy.saying !== undefined ? spy.saying : null,
        intercepted,
      }));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let r1 = bot.run_tick(&world, user).unwrap();
    let r2 = bot.run_tick(&world, user).unwrap();
    assert_eq!(r1.outcome, V8TickOutcome::Ok);
    assert_eq!(r2.outcome, V8TickOutcome::Ok);
    let mut bytes = r2.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut bytes).unwrap();
    assert_eq!(val["avgPrice"], 2.5);
    assert_eq!(val["stddevPrice"], 0.375);
    assert!(val["spySaying"].is_null());
    assert_eq!(val["intercepted"], false);

    // TickSnapshot itself must anonymize other players' orders and strip private enemy says
    let snap = overtick_engine::WorldSnapshot::for_user(&world, user).to_tick_snapshot();
    assert!(snap.orders.iter().all(|o| o.user.is_none() && o.total_amount == 0));
    let enemy_creep = snap.rooms[&home].creeps.iter().find(|c| c.owner == enemy).unwrap();
    assert!(enemy_creep.say.is_none());
}

#[test]
fn v8_p1_memory_reassign_halt_isactive_terrain_nan_and_cancel_order() {
    let home: RoomName = "E0N0".parse().unwrap();
    let user = UserId(1);
    let mut world = World::new(300);
    world.register_user(user, "alice");
    let mut room = make_colony_room(home, 100, user);
    // Add KeeperLair, PowerBank, and InvaderCore to test isActive() === true
    room.structures.push(Structure {
        id: ObjId::from_u64(8101),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(UserId::SOURCE_KEEPER),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: Some(500) },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(8102),
        pos: Pos::new(11, 10).unwrap(),
        owner: Some(UserId::INVADER),
        hits: 100_000,
        hits_max: 100_000,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level: 2,
            deploy_time: None,
            template_name: None,
            deposit_type: None,
            spawning: None,
            stronghold_id: None,
            next_expand_time: None,
        },
    });
    world.insert_room(room);

    let src = r#"
    module.exports.loop = function() {
      const _prev = Memory.init;
      Memory = { replaced: 42 };

      const r = Game.rooms['E0N0'];
      const lair = r.find(FIND_STRUCTURES, { filter: s => s.structureType === STRUCTURE_KEEPER_LAIR })[0];
      const core = r.find(FIND_STRUCTURES, { filter: s => s.structureType === STRUCTURE_INVADER_CORE })[0];
      const terrain = r.getTerrain();

      console.log(JSON.stringify({
        lairActive: lair.isActive(),
        coreActive: core.isActive(),
        nanTerrain: terrain.get(NaN, 0),
        undefTerrain: terrain.get(undefined, 0),
        commodityKeys: Object.keys(COMMODITIES).slice(0, 3).join(),
      }));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok);
    assert_eq!(
        res.output.raw_memory.as_deref(),
        Some(b"{}".as_slice()),
        "reassigning Memory is ignored, as officially"
    );
    let mut bytes = res.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut bytes).unwrap();
    assert_eq!(val["lairActive"], true);
    assert_eq!(val["coreActive"], true);
    assert_eq!(val["nanTerrain"], 0);
    assert_eq!(val["undefTerrain"], 0);
    assert_eq!(
        val["commodityKeys"], "utrium_bar,U,lemergium_bar",
        "constants.js declaration order"
    );

    // Game.cpu.halt() discards pre-halt intents & memory
    let halt_src = r#"
    module.exports.loop = function() {
      Object.values(Game.spawns)[0].spawnCreep([MOVE], 'ShouldDiscard');
      RawMemory.set('{"bad":1}');
      Game.cpu.halt();
    };
    "#;
    let mut hbot = V8BotInstance::from_main_js(halt_src, V8SandboxConfig::default()).unwrap();
    let hres = hbot.run_tick(&world, user).unwrap();
    assert_eq!(hres.outcome, V8TickOutcome::Ok);
    assert!(hres.intents.is_empty(), "Game.cpu.halt() must discard pre-halt intents");
    assert!(hres.output.raw_memory.is_none(), "Game.cpu.halt() must discard RawMemory");
}

fn runtime_parity_world(time: u32) -> (World, UserId) {
    let user = UserId(1);
    let mut world = World::new(time);
    world.register_user(user, "hive");
    let mut room = make_colony_room("W0N0".parse().unwrap(), 100, user);
    room.creeps.push(Creep::new(
        ObjId::from_u64(701),
        "mover",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    ));
    let mut tired = Creep::new(
        ObjId::from_u64(702),
        "tired",
        user,
        Pos::new(12, 12).unwrap(),
        &[BodyPartType::Carry],
    );
    tired.fatigue = 2;
    room.creeps.push(tired);
    world.insert_room(room);
    (world, user)
}

fn run_js(world: &World, user: UserId, src: &str) -> overtick_runtime_v8::V8TickResult {
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    bot.run_tick(world, user).unwrap()
}

#[test]
fn builtins_match_the_official_node_26_v8() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      console.log(typeof Math.sumPrecise, typeof Uint8Array.fromBase64, typeof Map.prototype.getOrInsert);
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, vec!["undefined function function"]);
}

#[test]
fn overdue_decay_timer_reads_negative_like_official() {
    // Official `ticksToDecay` is `nextDecayTime - Game.time`, unclamped.
    let (mut world, user) = runtime_parity_world(100);
    world.rooms.get_mut(&"W0N0".parse().unwrap()).unwrap().structures.push(Structure {
        id: ObjId::from_u64(720),
        pos: Pos::new(14, 14).unwrap(),
        owner: None,
        hits: 5000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 95 },
    });
    let src = r#"
    module.exports.loop = function() {
      console.log(Game.rooms['W0N0'].find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_ROAD } })[0].ticksToDecay);
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, vec!["-5"]);
}

#[test]
fn room_position_packs_like_official_for_prototype_built_positions() {
    // screeps-game-api builds positions as `Object.create(RoomPosition.prototype)` plus the
    // `__packedPos` setter, and reads them back through the getter.
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const probe = (x, y, room) => {
        const made = new RoomPosition(x, y, room);
        const p = Object.create(RoomPosition.prototype);
        p.__packedPos = made.__packedPos;
        return [made.__packedPos, p.x, p.y, p.roomName, JSON.stringify(p), p.isEqualTo(made)];
      };
      console.log(JSON.stringify([probe(25, 13, 'E3S7'), probe(0, 49, 'W0N0'), probe(10, 10, 'sim')]));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.outcome, V8TickOutcome::Ok, "{:?}", res.output.logs);
    assert_eq!(
        res.output.logs,
        vec![concat!(
            r#"[[-2088298227,25,13,"E3S7","{\"x\":25,\"y\":13,\"roomName\":\"E3S7\"}",true],"#,
            r#"[2139029553,0,49,"W0N0","{\"x\":0,\"y\":49,\"roomName\":\"W0N0\"}",true],"#,
            r#"[2570,10,10,"sim","{\"x\":10,\"y\":10,\"roomName\":\"sim\"}",true]]"#
        )]
    );
}

#[test]
fn intent_cpu_charges_once_per_object_action_and_refunds_on_cancel() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const c = Game.creeps.mover;
      const t0 = Game.cpu.getUsed();
      c.say('hi');
      const t1 = Game.cpu.getUsed();
      c.move(TOP);
      const t2 = Game.cpu.getUsed();
      c.move(LEFT);
      const t3 = Game.cpu.getUsed();
      c.cancelOrder('move');
      const t4 = Game.cpu.getUsed();
      console.log(JSON.stringify({
        sayFree: t1 - t0 < 0.1,
        moveCharged: t2 - t1 >= 0.2 && t2 - t1 < 0.3,
        repeatFree: t3 - t2 < 0.1,
        cancelRefund: t4 - t3 < -0.1,
      }));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.outcome, V8TickOutcome::Ok, "{:?}", res.output.logs);
    assert_eq!(
        res.output.logs,
        vec![r#"{"sayFree":true,"moveCharged":true,"repeatFree":true,"cancelRefund":true}"#]
    );
}

#[test]
fn timeout_keeps_tick_results_and_negative_bucket_skips_next_tick() {
    let (mut world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      Memory.t = Game.time;
      Game.creeps.mover.move(TOP);
      if (Game.time === 1) while (true) {}
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    bot.set_cpu_bucket(0.0);
    let started = Instant::now();
    let r1 = bot.run_tick(&world, user).unwrap();
    // tickLimit 20 -> official wall-clock timeout max(20 + 5, 30) ms.
    assert!(started.elapsed().as_millis() < 500);
    assert_eq!(r1.outcome, V8TickOutcome::TimedOut);
    assert!(!r1.intents.is_empty(), "official runtime stores intents after a timeout");
    assert_eq!(r1.output.raw_memory.as_deref(), Some(br#"{"t":1}"#.as_slice()));
    assert!(r1.cpu_bucket < 0.0 && r1.cpu_bucket.fract() == 0.0, "bucket {}", r1.cpu_bucket);

    world.time = 2;
    let r2 = bot.run_tick(&world, user).unwrap();
    assert_eq!(
        r2.outcome,
        V8TickOutcome::Exception(
            "Script execution has been terminated: CPU bucket is empty".to_owned()
        )
    );
    assert!(r2.intents.is_empty() && r2.output.raw_memory.is_none());
    assert_eq!(r2.cpu_bucket, r1.cpu_bucket + 20.0);
}

#[test]
fn segment_rule_violation_discards_whole_tick() {
    let (world, user) = runtime_parity_world(1);
    for (setup, message) in [
        (
            "for (let i = 0; i < 11; i++) RawMemory.segments[i] = 'x';",
            "Cannot save more than 10 memory segments on the same tick",
        ),
        ("RawMemory.segments.junk = 'x';", r#""junk" is not a valid memory segment ID"#),
        ("RawMemory.segments[4] = 5;", "Memory segment #4 is not a string"),
    ] {
        let src = format!(
            "module.exports.loop = function() {{ Memory.a = 1; Game.creeps.mover.move(TOP); {setup} }};"
        );
        let res = run_js(&world, user, &src);
        assert_eq!(res.outcome, V8TickOutcome::Exception(message.to_owned()));
        assert!(res.intents.is_empty() && res.output.raw_memory.is_none());
        assert!(res.output.segments.is_empty());
    }
}

#[test]
fn raw_memory_set_reparses_lazily_and_oversized_memory_is_dropped_silently() {
    let (world, user) = runtime_parity_world(1);
    let lazy = run_js(
        &world,
        user,
        r#"module.exports.loop = function() { RawMemory.set('{"a":1}'); Memory.b = 2; };"#,
    );
    assert_eq!(lazy.output.raw_memory.as_deref(), Some(br#"{"a":1,"b":2}"#.as_slice()));

    let pinned = run_js(
        &world,
        user,
        r#"module.exports.loop = function() {
          Memory.x = 1;
          RawMemory.set('{"raw":true}');
          Memory.y = 2;
          console.log(String(Memory.x));
        };"#,
    );
    assert_eq!(pinned.output.logs, vec!["1"]);
    assert_eq!(pinned.output.raw_memory.as_deref(), Some(br#"{"raw":true}"#.as_slice()));

    let huge = run_js(
        &world,
        user,
        r#"module.exports.loop = function() {
          Memory.big = 'x'.repeat(2 * 1024 * 1024);
          Game.creeps.mover.move(TOP);
        };"#,
    );
    assert_eq!(huge.outcome, V8TickOutcome::Ok);
    assert!(huge.output.raw_memory.is_none());
    assert!(!huge.intents.is_empty());
    assert!(huge.output.logs.is_empty());
}

#[test]
fn console_formatting_and_commands_follow_engine_console() {
    let (world, user) = runtime_parity_world(1);
    let ok_src = r#"
    module.exports.loop = function() {
      console.log(null, false, 0, '', undefined, { a: 1 }, [1, 2], Object.create(null));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(ok_src, V8SandboxConfig::default()).unwrap();
    let snap = overtick_engine::WorldSnapshot::for_user(&world, user);
    let res = bot
        .run_owned_snapshot_with_console(
            snap.to_tick_snapshot(),
            snap.all_terrains(),
            Vec::new(),
            &["({ a: 1 })".to_owned(), "[1, 2]".to_owned()],
        )
        .unwrap();
    assert_eq!(res.output.logs, vec![r#"null false 0 "" undefined [object Object] 1,2 {}"#]);
    assert_eq!(res.console_results, vec!["[object Object]", "1,2"]);

    let mut throwing = V8BotInstance::from_main_js(
        "module.exports.loop = () => { throw new Error('boom'); };",
        V8SandboxConfig::default(),
    )
    .unwrap();
    let res = throwing
        .run_owned_snapshot_with_console(
            snap.to_tick_snapshot(),
            snap.all_terrains(),
            Vec::new(),
            &["1 + 1".to_owned()],
        )
        .unwrap();
    assert!(matches!(res.outcome, V8TickOutcome::Exception(_)));
    assert!(res.console_results.is_empty(), "console commands are skipped after a loop error");
}

#[test]
fn pathfinder_validates_positions_and_empty_goals_like_driver() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const origin = new RoomPosition(10, 10, 'W0N0');
      const errs = [];
      for (const [o, g] of [
        [{ x: 10, y: 10, roomName: 'bogus' }, origin],
        [origin, { x: 1, y: 1, roomName: 'W200N0' }],
        [{ x: 60, y: 10, roomName: 'W0N0' }, origin],
      ]) {
        try { PathFinder.search(o, g); errs.push('none'); } catch (e) { errs.push(e.message); }
      }
      console.log(JSON.stringify({ errs, empty: PathFinder.search(origin, []) }));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(
        res.output.logs,
        vec![
            r#"{"errs":["Invalid room name","Invalid room name","Invalid room position"],"empty":{"path":[],"ops":0}}"#
        ]
    );
}

#[test]
fn return_codes_follow_official_check_order() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const mover = Game.creeps.mover;
      const tired = Game.creeps.tired;
      const spawn = Game.spawns.Spawn100;
      console.log(JSON.stringify({
        harvestNoWork: mover.harvest(null),
        pickupBadTarget: mover.pickup(null),
        moveBadDirTired: tired.move('nope'),
        moveNonCreepObject: mover.move(spawn),
        transferBadResource: mover.transfer(null, 'nope'),
        nameBeforeLength: spawn.canCreateCreep([MOVE], 'mover'),
        emptyDirections: spawn.spawnCreep([MOVE], 'x', { directions: [] }),
      }));
    };
    "#;
    let res = run_js(&world, user, src);
    let mut bytes = res.output.logs[0].as_bytes().to_vec();
    let val = simd_json::to_owned_value(&mut bytes).unwrap();
    assert_eq!(
        val,
        simd_json::json!({
            "harvestNoWork": ErrorCode::NoBodypart.as_i8(),
            "pickupBadTarget": ErrorCode::InvalidTarget.as_i8(),
            "moveBadDirTired": ErrorCode::Tired.as_i8(),
            "moveNonCreepObject": ErrorCode::InvalidArgs.as_i8(),
            "transferBadResource": ErrorCode::InvalidArgs.as_i8(),
            "nameBeforeLength": ErrorCode::NameExists.as_i8(),
            "emptyDirections": ErrorCode::InvalidArgs.as_i8(),
        })
    );
}

#[test]
fn targets_in_other_visible_rooms_return_not_in_range() {
    let user = UserId(1);
    let mut world = World::new(1);
    world.register_user(user, "hive");
    world.insert_room(make_colony_room("W0N0".parse().unwrap(), 100, user));
    let mut remote = make_colony_room("W1N0".parse().unwrap(), 200, user);
    let mut hauler = Creep::new(
        ObjId::from_u64(801),
        "hauler",
        user,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    hauler.store.add_unchecked(ResourceType::Energy, 50);
    remote.creeps.push(hauler);
    world.insert_room(remote);
    let src = r#"
    module.exports.loop = function() {
      const c = Game.creeps.hauler;
      const home = Game.rooms.W0N0;
      console.log(JSON.stringify([
        c.transfer(Game.spawns.Spawn100, RESOURCE_ENERGY),
        c.upgradeController(home.controller),
        c.harvest(home.find(FIND_SOURCES)[0]),
      ]));
    };
    "#;
    let res = run_js(&world, user, src);
    let nir = ErrorCode::NotInRange.as_i8();
    assert_eq!(res.output.logs[0], format!("[{nir},{nir},{nir}]"));
}

/// Runs `probe_fn` in the V8 shim and in official `@screeps/engine` on the same Screeps-format
/// scenario (`rooms[].objects` with `_id`, `users[]` with `_id`), returning both reports.
fn v8_and_oracle_reports(
    scenario: &simd_json::OwnedValue,
    user: &str,
    probe_fn: &str,
) -> (simd_json::OwnedValue, simd_json::OwnedValue) {
    use std::{io::Write, process::Stdio};

    use simd_json::{json, prelude::*};

    let loaded = overtick_engine::load_screeps_world_json(scenario).unwrap();
    let v8_src = format!(
        "module.exports.loop = function() {{ console.log(JSON.stringify(({probe_fn})())); }};"
    );
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = V8BotInstance::from_main_js(&v8_src, config).unwrap();
    let res = bot.run_tick(&loaded.world, loaded.user_ids[user]).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok, "v8 logs: {:?}", res.output.logs);
    let mut v8_bytes = res.output.logs[0].clone().into_bytes();
    let v8_report = simd_json::to_owned_value(&mut v8_bytes).unwrap();

    let rooms = scenario["rooms"].as_array().unwrap();
    let mut objects = simd_json::owned::Object::new();
    for room in rooms {
        for obj in room["objects"].as_array().unwrap() {
            let mut obj = obj.clone();
            obj.insert("room", room["name"].clone()).unwrap();
            objects.insert(obj["_id"].as_str().unwrap().to_owned(), obj);
        }
    }
    let users: simd_json::owned::Object = scenario["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| (u["_id"].as_str().unwrap().to_owned(), u.clone()))
        .collect();
    let extra_rooms: Vec<_> = rooms[1..]
        .iter()
        .map(|r| json!({ "name": r["name"].clone(), "terrain": r["terrain"].clone() }))
        .collect();
    let req = json!({
        "mode": "game_api",
        "time": scenario["time"].clone(),
        "roomName": rooms[0]["name"].clone(),
        "terrain": rooms[0]["terrain"].clone(),
        "extraRooms": extra_rooms,
        "userId": user,
        "users": users,
        "roomObjects": objects,
        "flags": scenario["flags"].clone(),
        "probeFn": probe_fn,
    })
    .encode();
    let probe_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("oracle/api_diff_probe.cjs");
    let mut child = Command::new("node")
        .arg(probe_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn node oracle probe");
    child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle stderr: {}", String::from_utf8_lossy(&out.stderr));
    let mut oracle_bytes = out.stdout;
    (v8_report, simd_json::to_owned_value(&mut oracle_bytes).unwrap())
}

#[test]
fn js_arguments_look_flags_exits_and_constants_match_official_engine_oracle() {
    use simd_json::json;

    // Swamp-only left edge and walled top edge: neither is an exit for the driver map grid.
    let terrain: String = (0..2500)
        .map(|i| match (i % 50, i / 50) {
            (_, 0) => '1',
            (0, _) => '2',
            _ => '0',
        })
        .collect();
    let creep = |id: &str, name: &str, user: &str, x: u32, y: u32| {
        json!({
            "_id": id, "type": "creep", "x": x, "y": y, "user": user, "name": name,
            "hits": 300, "hitsMax": 300, "fatigue": 0, "spawning": false, "ageTime": 1500,
            "store": { "energy": 10 }, "storeCapacity": 50,
            "body": [
                { "type": "work", "hits": 100 },
                { "type": "carry", "hits": 100 },
                { "type": "move", "hits": 100 }
            ]
        })
    };
    let spawn = |id: &str, name: &str, user: &str, x: u32| {
        json!({
            "_id": id, "type": "spawn", "x": x, "y": 20, "user": user, "name": name,
            "hits": 5000, "hitsMax": 5000,
            "store": { "energy": 300 }, "storeCapacityResource": { "energy": 300 }
        })
    };
    let scenario = json!({
        "time": 100,
        "users": [
            { "_id": "u1", "username": "p1", "gcl": 2_500_000, "power": 0 },
            { "_id": "u2", "username": "enemy", "gcl": 0, "power": 0 }
        ],
        "rooms": [{
            "name": "W0N0",
            "terrain": terrain,
            "objects": [
                spawn("000000000000000000000101", "Spawn100", "u1", 25),
                {
                    "_id": "000000000000000000000103", "type": "controller", "x": 29, "y": 25,
                    "user": "u1", "level": 8, "progress": 0, "downgradeTime": 200000,
                    "safeModeAvailable": 1
                },
                creep("000000000000000000000105", "miner", "u1", 10, 10),
                {
                    "_id": "00000000000000000000010c", "type": "extension", "x": 30, "y": 20,
                    "user": "u1", "off": true, "hits": 1000, "hitsMax": 1000,
                    "store": {}, "storeCapacityResource": { "energy": 200 }
                },
                {
                    "_id": "00000000000000000000010d", "type": "terminal", "x": 31, "y": 30,
                    "user": "u1", "hits": 3000, "hitsMax": 3000, "store": { "energy": 5000 },
                    "storeCapacity": 300000
                },
                creep("000000000000000000000106", "foe", "u2", 11, 11),
                {
                    "_id": "000000000000000000000107", "type": "energy", "x": 10, "y": 11,
                    "resourceType": "energy", "energy": 50
                },
                {
                    "_id": "000000000000000000000108", "type": "energy", "x": 10, "y": 11,
                    "resourceType": "H", "H": 20
                }
            ]
        }, {
            "name": "W0N1",
            "terrain": terrain,
            "objects": [
                spawn("000000000000000000000102", "Spawn1", "u2", 40),
                {
                    "_id": "000000000000000000000104", "type": "constructionSite", "x": 40,
                    "y": 30, "user": "u2", "structureType": "spawn", "name": "Spawn2",
                    "progress": 0, "progressTotal": 15000
                },
                creep("000000000000000000000109", "scout", "u1", 20, 20),
                {
                    "_id": "00000000000000000000010a", "type": "controller", "x": 29, "y": 25,
                    "user": "u1", "level": 5, "progress": 0, "downgradeTime": 200000,
                    "safeModeAvailable": 0
                },
                {
                    "_id": "00000000000000000000010b", "type": "terminal", "x": 30, "y": 30,
                    "user": "u1", "hits": 3000, "hitsMax": 3000, "store": { "energy": 5000 },
                    "storeCapacity": 300000
                }
            ]
        }],
        "flags": [{ "user": "u1", "room": "W0N0", "data": "Home~1~2~10~11" }]
    });

    let probe_fn = r#"function() {
      const out = {};
      const t = (k, f) => { try { out[k] = f(); } catch (e) { out[k] = 'THROW ' + e.message; } };
      const r = Game.rooms.W0N0;
      const c = Game.creeps.miner;
      const sp = Game.spawns.Spawn100;
      const foe = r.find(FIND_HOSTILE_CREEPS)[0];
      t('repairPlainObject', () => c.repair({ id: sp.id }));
      t('transferSerialized', () => c.transfer(JSON.parse(JSON.stringify(sp)), RESOURCE_ENERGY));
      t('sitePlainXY', () => r.createConstructionSite({ x: 1, y: 1 }, STRUCTURE_ROAD));
      t('flagPlainXY', () => r.createFlag({ x: 1, y: 1 }));
      t('rangePlainXY', () => String(c.pos.getRangeTo({ x: 1, y: 1 })));
      t('foeTransferBadResource', () => foe.transfer(sp, 'nope'));
      t('foeMoveBadDir', () => foe.move('nope'));
      t('posOutsideWorld', () => String(new RoomPosition(1, 1, 'E200N1')));
      t('posFraction', () => String(new RoomPosition(1.7, '2', 'W0N0')));
      t('posNaN', () => String(new RoomPosition(NaN, 2, 'W0N0')));
      t('posBadRoomSetter', () => { const p = new RoomPosition(1, 1, 'W0N0'); p.roomName = 'X'; });
      t('spawnZeroName', () => sp.spawnCreep([MOVE], 0));
      t('spawnScalarOpts', () => sp.spawnCreep([MOVE], 'abc', 5));
      t('siteHostileSpawnName', () => r.createConstructionSite(30, 30, STRUCTURE_SPAWN, 'Spawn1'));
      t('siteHostileSiteName', () => r.createConstructionSite(30, 31, STRUCTURE_SPAWN, 'Spawn2'));
      t('siteAutoName', () => r.createConstructionSite(30, 32, STRUCTURE_SPAWN));
      t('siteAutoNameTaken', () => r.createConstructionSite(30, 33, STRUCTURE_SPAWN, 'Spawn3'));
      t('offExtensionActive', () => r.find(FIND_MY_STRUCTURES, { filter: { structureType: STRUCTURE_EXTENSION } })[0].isActive());
      t('inactiveTerminalSend', () => Game.rooms.W0N1.terminal.send(RESOURCE_ENERGY, 100, 'W0N0'));
      t('findPathAroundSpawn', () => r.findPath(new RoomPosition(23, 20, 'W0N0'), new RoomPosition(27, 20, 'W0N0')));
      t('searchGoalsAroundSpawn', () => PathFinder.search(new RoomPosition(23, 20, 'W0N0'),
        [{ pos: new RoomPosition(27, 20, 'W0N0'), range: 0 }, { pos: new RoomPosition(25, 24, 'W0N0'), range: 1 }],
        { plainCost: 2, roomCallback: () => { const m = new PathFinder.CostMatrix(); m.set(25, 20, 255); return m; } }));
      // The walled top edge leaves only the west exit, into a room with no terrain.
      t('searchThroughMissingRoom', () => PathFinder.search(c.pos, { pos: new RoomPosition(20, 20, 'W0N1'), range: 1 }));
      t('moveToPath', () => [c.moveTo(14, 4), Memory.creeps.miner._move.path]);
      Memory.creeps = { miner: 0 };
      t('falsyMemory', () => JSON.stringify(c.memory));
      t('lookAt', () => r.lookAt(10, 11).map(e => e.type + ':' + (e[e.type].id || e[e.type].name || e[e.type])).join());
      t('lookAtAreaArray', () => r.lookAtArea(9, 9, 11, 11, true).map(e => e.type).join());
      t('lookOutOfBounds', () => r.lookAt(50, 1));
      t('flagOffRoom', () => Game.flags.Home.setPosition(60, 5));
      t('newById', () => {
        const c = new Creep('000000000000000000000105');
        const s = new StructureSpawn('000000000000000000000101');
        return [c instanceof Creep, c.name, c.pos.x, c.store.getCapacity(), s.name, s.my];
      });
      t('newByMissingId', () => new Source('ffffffffffffffffffffffff'));
      t('orderTotals', () => [-5, 0, -0.5, '-3'].map((totalAmount) => Game.market.createOrder({
        type: ORDER_SELL, resourceType: RESOURCE_ENERGY, price: 1, totalAmount, roomName: 'W0N0',
      })));
      t('sendIdle', () => [-5, 0, undefined, 'x'].map((a) => r.terminal.send(RESOURCE_ENERGY, a, 'W0N1')));
      t('sendIdleUnheld', () => r.terminal.send(RESOURCE_HYDROGEN, -5, 'W0N1'));
      t('newFlag', () => r.createFlag(5, 5, 'Fresh'));
      t('newFlagVisible', () => [r.find(FIND_FLAGS).length, r.lookForAt(LOOK_FLAGS, 5, 5).length, !!Game.flags.Fresh]);
      t('exits', () => Game.map.describeExits('W0N0'));
      t('routeToMissingRoom', () => Game.map.findRoute('W0N0', 'E0N0'));
      t('routeBeyondMissingRoom', () => Game.map.findRoute('W0N0', 'E1N0'));
      t('exitToSelf', () => Game.map.findExit('W0N0', 'W0N0'));
      t('constantOrder', () => [
        Object.keys(BODYPART_COST).join(),
        Object.keys(BOOSTS).join(),
        Object.keys(REACTIONS.H).join(),
        Object.keys(REACTION_TIME).slice(0, 4).join(),
        Object.keys(CONTROLLER_STRUCTURES).slice(0, 4).join(),
        Object.keys(POWER_INFO[PWR_SHIELD]).join(),
      ]);
      return out;
    }"#;
    let (v8_report, oracle_report) = v8_and_oracle_reports(&scenario, "u1", probe_fn);
    assert_eq!(v8_report, oracle_report, "V8 shim.js diverged from official @screeps/engine");
}

/// `Game` maps follow the player's objects in creation order across rooms, and a room lists
/// other players' and unowned objects before the player's own, as driver `data.js` hands them.
#[test]
fn game_maps_and_room_lists_follow_driver_object_order() {
    use simd_json::{json, prelude::*};

    let id = |n: u32| format!("{n:024x}");
    let creep = |n, name: &str, user: &str, x: u32| {
        json!({
            "_id": id(n), "type": "creep", "x": x, "y": 10, "user": user, "name": name,
            "hits": 100, "hitsMax": 100, "fatigue": 0, "spawning": false, "ageTime": 1500,
            "store": {}, "storeCapacity": 0, "body": [{ "type": "move", "hits": 100 }]
        })
    };
    let controller = |n| {
        json!({
            "_id": id(n), "type": "controller", "x": 29, "y": 25, "user": "u1", "level": 8,
            "progress": 0, "downgradeTime": 200000, "safeModeAvailable": 0
        })
    };
    let structure = |n, kind: &str, user: Option<&str>, x: u32, name: Option<&str>| {
        let mut s = json!({
            "_id": id(n), "type": kind, "x": x, "y": 10, "hits": 1000, "hitsMax": 1000,
            "store": { "energy": 0 }, "storeCapacityResource": { "energy": 300 }
        });
        if let Some(user) = user {
            s.insert("user", user).unwrap();
        }
        if let Some(name) = name {
            s.insert("name", name).unwrap();
        }
        s
    };
    let site = |n, user: &str, x: u32| {
        json!({
            "_id": id(n), "type": "constructionSite", "x": x, "y": 30, "user": user,
            "structureType": "road", "progress": 0, "progressTotal": 300
        })
    };
    let tombstone = |n, user: &str, x: u32| {
        json!({
            "_id": id(n), "type": "tombstone", "x": x, "y": 40, "user": user,
            "creepId": id(n + 0x100), "creepName": "dead", "creepTicksToLive": 1,
            "creepBody": ["move"], "deathTime": 99, "decayTime": 200, "store": {}
        })
    };
    let ruin = |n, user: Option<&str>, x: u32| {
        let mut r = json!({
            "_id": id(n), "type": "ruin", "x": x, "y": 41, "destroyTime": 99, "decayTime": 200,
            "store": {},
            "structure": { "id": id(n + 0x100), "type": "extension", "hits": 0, "hitsMax": 1000 }
        });
        if let Some(user) = user {
            r.insert("user", user).unwrap();
            r.get_mut("structure").unwrap().insert("user", user).unwrap();
        }
        r
    };
    let terrain = "0".repeat(2500);
    // Ids count up in creation order, which interleaves the rooms and puts the enemy's and
    // unowned objects after the player's own.
    let scenario = json!({
        "time": 100,
        "users": [
            { "_id": "u1", "username": "p1", "gcl": 2_500_000, "power": 0 },
            { "_id": "u2", "username": "enemy", "gcl": 0, "power": 0 }
        ],
        "rooms": [{
            "name": "W0N0",
            "terrain": terrain,
            "objects": [
                controller(0x202),
                creep(0x203, "zeta", "u1", 10),
                creep(0x205, "foe", "u2", 10),
                structure(0x206, "rampart", Some("u1"), 10, None),
                structure(0x207, "spawn", Some("u1"), 20, Some("Spawn9")),
                site(0x20a, "u1", 5),
                site(0x20b, "u2", 6),
                tombstone(0x20c, "u1", 5),
                tombstone(0x20d, "u2", 6),
                ruin(0x20e, Some("u1"), 5),
                ruin(0x20f, None, 6),
                structure(0x210, "road", None, 10, None),
                structure(0x212, "extension", Some("u2"), 30, None)
            ]
        }, {
            "name": "W0N1",
            "terrain": terrain,
            "objects": [
                controller(0x201),
                creep(0x204, "alpha", "u1", 10),
                structure(0x208, "spawn", Some("u1"), 20, Some("Spawn1")),
                creep(0x211, "mid", "u1", 11)
            ]
        }, {
            "name": "W1N1",
            "terrain": terrain,
            "objects": [site(0x209, "u1", 7)]
        }],
        "flags": []
    });
    let probe_fn = r#"function() {
      const ids = (list) => list.map((o) => o.id);
      const out = {
        creeps: Object.keys(Game.creeps),
        structures: Object.keys(Game.structures),
        spawns: Object.keys(Game.spawns),
        sites: Object.keys(Game.constructionSites),
      };
      for (const name of ['W0N0', 'W0N1']) {
        const r = Game.rooms[name];
        out[name] = {
          creeps: ids(r.find(FIND_CREEPS)),
          structures: ids(r.find(FIND_STRUCTURES)),
          sites: ids(r.find(FIND_CONSTRUCTION_SITES)),
          tombstones: ids(r.find(FIND_TOMBSTONES)),
          ruins: ids(r.find(FIND_RUINS)),
          look: r.lookAt(10, 10).map((l) => l.type + ':' + l[l.type].id),
        };
      }
      return out;
    }"#;
    let (v8_report, oracle_report) = v8_and_oracle_reports(&scenario, "u1", probe_fn);
    assert_eq!(v8_report, oracle_report, "V8 shim.js diverged from official @screeps/engine");
}

/// Official `setPosition` queues `removeFlag` then a `createFlag` that fails its range check.
#[test]
fn flag_set_position_off_the_room_removes_the_flag() {
    let (mut world, user) = runtime_parity_world(1);
    let room: RoomName = "W0N0".parse().unwrap();
    world.flags.insert(
        (user, "Home".into()),
        overtick_types::Flag {
            name: "Home".into(),
            owner: user,
            room,
            pos: Pos::new(5, 5).unwrap(),
            color: overtick_types::Color::White,
            secondary_color: overtick_types::Color::White,
        },
    );
    let src = r#"
    module.exports.loop = function() {
      const t = Game.cpu.getUsed();
      const code = Game.flags.Home.setPosition(60, 6);
      const cpu = Game.cpu.getUsed() - t;
      console.log(JSON.stringify([code, cpu >= 0.4 && cpu < 0.6]));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, vec!["[0,true]"]);
    world.step_with_global(&res.intents, &res.global_intents);
    assert!(!world.flags.contains_key(&(user, "Home".into())));
}

#[test]
fn pathfinder_coercion_move_visual_and_flag_notify_billing_follow_official() {
    let (mut world, user) = runtime_parity_world(1);
    let room: RoomName = "W0N0".parse().unwrap();
    world.flags.insert(
        (user, "Home".into()),
        overtick_types::Flag {
            name: "Home".into(),
            owner: user,
            room,
            pos: Pos::new(5, 5).unwrap(),
            color: overtick_types::Color::White,
            secondary_color: overtick_types::Color::White,
        },
    );
    let src = r#"
    module.exports.loop = function() {
      const c = Game.creeps.mover;
      const goal = { pos: new RoomPosition(20, 10, 'W0N0'), range: 0 };
      // driver path-finder.js: `(maxCost | 0) || 0xffffffff` turns 0xffffffff into -1, clamped to 1.
      const wrapped = PathFinder.search(c.pos, goal, { maxCost: 0xffffffff });
      const coerced = PathFinder.search(c.pos, goal, { plainCost: '3', maxOps: '5000' });
      const cpu = (f) => { const t = Game.cpu.getUsed(); f(); return Game.cpu.getUsed() - t; };
      const notifyCpu = cpu(() => Game.notify('hi'));
      const setPositionCpu = cpu(() => Game.flags.Home.setPosition(6, 6));
      c.moveTo(20, 10, { visualizePathStyle: {} });
      const firstStep = Room.deserializePath(Memory.creeps.mover._move.path)[0];
      console.log(JSON.stringify({
        wrappedIncomplete: wrapped.incomplete,
        coercedCost: coerced.cost,
        notifyBilled: notifyCpu >= 0.2 && notifyCpu < 0.4,
        setPositionBilledTwice: setPositionCpu >= 0.4 && setPositionCpu < 0.6,
        visualStartsAtFirstStep:
          JSON.stringify(JSON.parse(c.room.visual.export()).points[0]) === JSON.stringify([firstStep.x, firstStep.y]),
      }));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.outcome, V8TickOutcome::Ok, "{:?}", res.output.logs);
    assert_eq!(
        res.output.logs,
        vec![
            r#"{"wrappedIncomplete":true,"coercedCost":30,"notifyBilled":true,"setPositionBilledTwice":true,"visualStartsAtFirstStep":true}"#
        ]
    );
}

/// bridge.js with the option set a stride-1 bot runs (`skipDecayTimers`, no road or container
/// effects), logging each frame it hands the guest.
fn bridge_stride_main(stride: u32) -> String {
    format!(
        r"
const Instance = WebAssembly.Instance;
const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
WebAssembly.Instance = function (module, imports) {{
  const ex = new Instance(module, imports).exports;
  const overtick_tick = (ptr, len) => {{
    console.log('frame ' + hex(new Uint8Array(ex.memory.buffer, ptr, len)));
    return ex.overtick_tick(ptr, len);
  }};
  return {{ exports: {{ ...ex, overtick_tick }} }};
}};
const {{ createBridge }} = require('bridge');
module.exports.loop = createBridge(require('bot'), {{
  skipNukes: true,
  skipDecayTimers: true,
  skipForeignTombBodies: true,
  skipRuinStructures: true,
  effectStructureMask: ~((1 << 2) | (1 << 17)),
  roadHitsStride: {stride},
}});
"
    )
}

/// One side of [`StrideShadow`]: the frames a bridge packed, decoded against its own cache.
#[derive(Default)]
struct DecodedFrames {
    pool: Vec<RoomState>,
    cache: overtick_sdk::wire::FrameCache,
}

impl DecodedFrames {
    fn decode(&mut self, logs: &[String]) -> BTreeMap<RoomName, RoomState> {
        let hex = logs.iter().find_map(|l| l.strip_prefix("frame ")).expect("frame log");
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let (frame, _) = overtick_sdk::wire::frame::decode_tick_frame_cached(
            &bytes,
            &mut self.pool,
            Some(&mut self.cache),
        )
        .unwrap();
        frame.rooms
    }
}

/// Seats a strided bridge and, each tick, packs the same world through a stride-1 bridge that
/// only watches; any field the two frames disagree on is a value the stride served stale.
struct StrideShadow {
    // Its own thread: two isolates cannot share one.
    reference: overtick_runtime_v8::V8BotWorker,
    candidate: V8BotInstance,
    ref_frames: DecodedFrames,
    cand_frames: DecodedFrames,
    stale: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    /// Own intents the bot does not issue, sent after it, at a given time.
    own_extra: Scripted,
}

impl overtick_engine::runtime::Bot for StrideShadow {
    fn tick(
        &mut self,
        snapshot: &overtick_engine::runtime::WorldSnapshot<'_>,
        sink: &mut overtick_engine::runtime::IntentSink<'_>,
    ) {
        let time = snapshot.time();
        let reference = self.reference.run_snapshot(snapshot).unwrap();
        self.candidate.tick(snapshot, sink);
        self.own_extra.tick(snapshot, sink);
        let candidate = self.candidate.last_result().unwrap();
        let want = self.ref_frames.decode(&reference.output.logs);
        let got = self.cand_frames.decode(&candidate.output.logs);
        let mut stale = self.stale.borrow_mut();
        for (name, w) in &want {
            let g = &got[name];
            let differ = |label: &str, a: String, b: String| {
                (a != b).then(|| format!("t{time} {name} {label}: stride 1 {a} / strided {b}"))
            };
            for (wc, gc) in w.creeps.iter().zip(&g.creeps) {
                stale.extend(differ("creep", format!("{wc:?}"), format!("{gc:?}")));
            }
            for (ws, gs) in w.structures.iter().zip(&g.structures) {
                stale.extend(differ("structure", format!("{ws:?}"), format!("{gs:?}")));
            }
            let rest = |r: &RoomState| {
                format!(
                    "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {}/{}",
                    r.sources,
                    r.minerals,
                    r.resources,
                    r.tombstones,
                    r.ruins,
                    r.sites,
                    r.effects,
                    r.power_creeps,
                    r.creeps.len(),
                    r.structures.len()
                )
            };
            stale.extend(differ("room", rest(w), rest(g)));
        }
    }
}

/// Issues the intents its script gives for the tick's time; the engine refuses those whose actor
/// is gone.
struct Scripted(Box<dyn FnMut(u32) -> Vec<(RoomName, Intent)>>);

impl overtick_engine::runtime::Bot for Scripted {
    fn tick(
        &mut self,
        snapshot: &overtick_engine::runtime::WorldSnapshot<'_>,
        sink: &mut overtick_engine::runtime::IntentSink<'_>,
    ) {
        for (room, intent) in (self.0)(snapshot.time()) {
            let _ = sink.submit(room, intent);
        }
    }
}

fn plain_structure(
    id: u64,
    (x, y): (u8, u8),
    owner: Option<UserId>,
    (hits, hits_max): (u32, u32),
    store: Store,
    data: StructureData,
) -> Structure {
    Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(x, y).unwrap(),
        owner,
        hits,
        hits_max,
        store,
        off: false,
        data,
    }
}

/// An RCL 3 colony with roads on the haul paths, a container, a rampart and extensions, all
/// decaying soon, raided by hostiles that strike and are gone before the next frame.
fn stride_shadow_world() -> (World, UserId, UserId, RoomName) {
    let (me, raider) = (UserId(1), UserId(2));
    let home: RoomName = "W0N0".parse().unwrap();
    let t0 = 100;
    let mut world = World::new(t0);
    world.register_user(me, "hive");
    world.register_user(raider, "raider");
    let mut room = make_colony_room(home, 100, me);
    for s in &mut room.structures {
        if let StructureData::Controller { level, .. } = &mut s.data {
            *level = 3;
        }
    }
    let mut id = 1000;
    let mut next = || {
        id += 1;
        id
    };
    // A road carpet where the colony walks: steps bring decay forward inside the run.
    let taken = [(20, 20), (25, 20), (29, 20), (26, 22), (27, 22), (28, 22)];
    for x in 17..=30 {
        for y in 15..=25 {
            if (x == 22 && (18..=22).contains(&y)) || taken.contains(&(x, y)) {
                continue;
            }
            // (24, 24) decays the tick after a dying creep steps onto it.
            let decay = if (x, y) == (24, 24) { t0 + 60 } else { t0 + 30 + u32::from(x + y) % 20 };
            let road = StructureData::Road { next_decay_time: decay };
            room.structures.push(plain_structure(
                next(),
                (x, y),
                None,
                (ROAD_HITS, ROAD_HITS),
                Store::default(),
                road,
            ));
        }
    }
    let mut container = Store::with_general_capacity(CONTAINER_CAPACITY);
    container.add_unchecked(ResourceType::Energy, 500);
    room.structures.push(plain_structure(
        900,
        (21, 21),
        None,
        (CONTAINER_HITS, CONTAINER_HITS),
        container,
        StructureData::Container { next_decay_time: t0 + 4 },
    ));
    room.structures.push(plain_structure(
        901,
        (25, 20),
        Some(me),
        (10_000, RAMPART_HITS_MAX[3]),
        Store::default(),
        StructureData::Rampart { is_public: false, next_decay_time: t0 + 6 },
    ));
    for x in 26..=28 {
        let mut store = Store::with_resource_capacity(ResourceType::Energy, 50);
        store.add_unchecked(ResourceType::Energy, 50);
        room.structures.push(plain_structure(
            910 + u64::from(x),
            (x, 22),
            Some(me),
            (EXTENSION_HITS, EXTENSION_HITS),
            store,
            StructureData::Extension,
        ));
    }
    world.insert_room(room);
    // Ramparts the raider toggles with no creep in sight: in an unowned room and in its own.
    for (i, name) in ["W1N0", "W2N0"].into_iter().enumerate() {
        let i = i as u64;
        let mut room = RoomState::empty(name.parse().unwrap(), Terrain::plain());
        room.structures.push(plain_structure(
            950 + i,
            (25, 25),
            Some(raider),
            (5_000, RAMPART_HITS_MAX[3]),
            Store::default(),
            StructureData::Rampart { is_public: false, next_decay_time: t0 + 1000 },
        ));
        if i == 1 {
            room.structures.push(plain_structure(
                952,
                (29, 20),
                Some(raider),
                (0, 0),
                Store::default(),
                StructureData::Controller {
                    level: 3,
                    progress: 0,
                    downgrade_time: Some(t0 + CONTROLLER_DOWNGRADE[3]),
                    safe_mode: None,
                    safe_mode_available: 0,
                    safe_mode_cooldown: None,
                    upgrade_blocked: None,
                    reservation: None,
                    sign: None,
                },
            ));
        }
        room.creeps.push(Creep::new(
            ObjId::from_u64(960 + i),
            format!("scout{i}"),
            me,
            Pos::new(10, 10).unwrap(),
            &[BodyPartType::Tough],
        ));
        world.insert_room(room);
    }
    (world, me, raider, home)
}

/// A creep of `owner` at `(x, y)` that lives through `ticks` more ticks.
fn short_lived(
    id: u64,
    name: &str,
    owner: UserId,
    (x, y): (u8, u8),
    body: &[BodyPartType],
    dies: u32,
) -> Creep {
    let mut c = Creep::new(ObjId::from_u64(id), name, owner, Pos::new(x, y).unwrap(), body);
    c.age_time = Some(dies);
    c
}

/// Runs [`StrideShadow`] with `stride` over [`stride_shadow_world`] for `ticks` ticks while
/// raiders strike, withdraw and step onto a road, each dying before the next frame, and an own
/// creep dies after it may have stepped; returns every value the stride served stale.
fn stride_shadow_run(stride: u32, ticks: u32) -> Vec<String> {
    let (world, me, raider, home) = stride_shadow_world();
    let config = || V8SandboxConfig { max_log_bytes: 1 << 22, ..V8SandboxConfig::default() };
    let stale = std::rc::Rc::default();
    let shadow = StrideShadow {
        reference: overtick_runtime_v8::V8BotWorker::spawn_bundle(
            bridge_bundle(&bridge_stride_main(1)),
            config(),
        )
        .unwrap(),
        candidate: bridge_bot(&bridge_stride_main(stride), config()),
        ref_frames: DecodedFrames::default(),
        cand_frames: DecodedFrames::default(),
        stale: std::rc::Rc::clone(&stale),
        own_extra: Scripted(Box::new(move |time| {
            let step = Intent::Creep {
                actor: ObjId::from_u64(805),
                action: CreepAction::Move(Direction::Top),
            };
            if time == 156 { vec![(home, step)] } else { Vec::new() }
        })),
    };
    let strike =
        move |actor: u64, action| (home, Intent::Creep { actor: ObjId::from_u64(actor), action });
    let raids = Scripted(Box::new(move |time| {
        let mut intents = vec![
            strike(801, CreepAction::Attack(ObjId::from_u64(937))),
            strike(
                802,
                CreepAction::Withdraw {
                    target: ObjId::from_u64(900),
                    resource: ResourceType::Energy,
                    amount: Some(50),
                },
            ),
            strike(803, CreepAction::RangedAttack(ObjId::from_u64(901))),
            strike(804, CreepAction::Move(Direction::Top)),
        ];
        if time % 3 == 0 {
            for (i, room) in ["W1N0", "W2N0"].into_iter().enumerate() {
                let actor = ObjId::from_u64(950 + i as u64);
                let is_public = time % 6 == 0;
                intents.push((room.parse().unwrap(), Intent::SetPublic { actor, is_public }));
            }
        }
        intents
    }));
    let mut runner = SimRunner::new(world);
    runner.seat_bot(me, "hive", Box::new(shadow));
    runner.seat_bot(raider, "raider", Box::new(raids));
    let parts = |p: BodyPartType| [p, BodyPartType::Move];
    for tick in 0..ticks {
        let now = runner.world().time;
        let arrival = match tick {
            8 => Some((801, raider, (27, 21), parts(BodyPartType::Attack))),
            20 => Some((802, raider, (21, 22), parts(BodyPartType::Carry))),
            32 => Some((803, raider, (25, 23), parts(BodyPartType::RangedAttack))),
            44 => Some((804, raider, (19, 26), parts(BodyPartType::Move))),
            56 => Some((805, me, (24, 25), parts(BodyPartType::Work))),
            _ => None,
        };
        if let Some((id, owner, at, body)) = arrival {
            // The own creep dies in the tick it steps, so no frame shows where it went.
            let dies = if owner == me { now } else { now + 1 };
            let c = short_lived(id, &format!("brief{id}"), owner, at, &body, dies);
            runner.world_mut().rooms.get_mut(&home).unwrap().creeps.push(c);
        }
        runner.step_tick();
    }
    stale.take()
}

#[test]
fn bridge_js_strides_serve_what_stride_one_reads() {
    for stride in [2, 3, 5] {
        let stale = stride_shadow_run(stride, 150);
        assert!(
            stale.is_empty(),
            "stride {stride}: {} stale reads:\n{}",
            stale.len(),
            stale.join("\n")
        );
    }
}
