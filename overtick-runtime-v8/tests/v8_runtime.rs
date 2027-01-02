#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeMap,
    path::Path,
    process::Command,
    sync::OnceLock,
    time::{Duration, Instant},
};

use overtick_engine::{RoomState, SimRunner, World, WorldSnapshot};
use overtick_runtime_v8::{V8BotInstance, V8Error, V8SandboxConfig, V8TickOutcome};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine};
use overtick_sdk::{
    BodyPartType, ErrorCode, NativeBotAdapter, ObjId, Pos, ResourceType, RoomName, ScreepsBot,
    StructureData, TickOut, WorldView,
    wire::{
        ChannelId, FrameCache, TickBatch, TickFrame,
        codec::Writer,
        frame::{
            decode_custom_resources, decode_own_order, decode_tick_frame, decode_tick_frame_cached,
            decode_usernames,
        },
        intent::encode_tick_batch,
        record::{
            RECORD_FLAG_COLD_START, RECORD_FLAG_KEYFRAME, RECORD_FLAG_MEM_ELIDED,
            RECORD_FLAG_PANICKED, parse_visual_line,
        },
    },
};
use overtick_types::{
    Creep, GlobalIntent, Intent, MarketOrder, OrderType, PowerClass, PowerCreepGlobalAction,
    PowerCreepTombstone, Source, SpawnAction, Store, Structure, Terrain, TileTerrain, Tombstone,
    UserId,
    constants::{
        CONTAINER_HITS, CONTROLLER_DOWNGRADE, SOURCE_ENERGY_CAPACITY, SPAWN_ENERGY_CAPACITY,
        SPAWN_HITS, TERMINAL_CAPACITY, TERMINAL_HITS, TERMINAL_NODE_HITS,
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

/// V8 skips `finally` when it terminates a script.
#[test]
fn js_module_cut_off_while_loading_loads_again_next_tick() {
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "slow");
    world.insert_room(make_colony_room(home, 100, user));
    let modules = BTreeMap::from([
        ("main".to_owned(), "module.exports.loop = require('worker').run;".to_owned()),
        (
            "worker".to_owned(),
            "if (Game.time === 100) while (true) {}
             module.exports.run = () => console.log('loaded at ' + Game.time);"
                .to_owned(),
        ),
    ]);
    let cfg = V8SandboxConfig { timeout_ms: 40, ..V8SandboxConfig::default() };
    let mut bot = V8BotInstance::new(&modules, cfg).unwrap();
    assert_eq!(bot.run_tick(&world, user).unwrap().outcome, V8TickOutcome::TimedOut);
    world.time = 101;
    let next = bot.run_tick(&world, user).unwrap();
    assert_eq!(next.outcome, V8TickOutcome::Ok);
    assert_eq!(next.output.logs, vec!["loaded at 101"]);
}

/// A bot over its heap limit loses the tick and its global, not the process.
#[test]
fn js_heap_exhaustion_restarts_the_isolate() {
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(user, "hog");
    world.insert_room(make_colony_room(home, 100, user));
    let cfg = V8SandboxConfig { max_heap_bytes: 32 << 20, ..V8SandboxConfig::default() };

    let grown_export = format!(
        "const m = new WebAssembly.Module(new Uint8Array([{WASM_MEMORY}]));
         global.kept = new WebAssembly.Instance(m).exports; kept.m.grow(600); while (true);"
    );
    for hog in [
        "const a = []; while (true) a.push({ i: a.length, s: [1, 2, 3] });",
        "const a = []; while (true) a.push(new Array(1e6).fill(1.5));",
        "const a = []; while (true) a.push(new Array(3e6).fill({}));",
        "let s = 'x'; while (true) { s += s + Math.random(); s.charCodeAt(0); }",
        "const a = []; while (true) a.push('x'.repeat(1e6).split(''));",
        "JSON.parse('[' + '{\"a\":[1]},'.repeat(5e5) + '1]');",
        "const m = new Map(); while (true) m.set(m.size, [m.size]);",
        "const a = []; while (true) { try { while (true) a.push([a]); } catch (e) {} }",
        "const a = []; while (true) a.push(new Uint8Array(1e6).fill(1));",
        "global.kept = new ArrayBuffer(0, { maxByteLength: 32 << 20 }); kept.resize(32 << 20); while (true);",
        "const a = []; while (true) a.push(new WebAssembly.Memory({ initial: 16 }));",
        "global.kept = new WebAssembly.Memory({ initial: 0 }); while (true) { try { kept.grow(1); } catch (e) {} }",
        "global.kept = new WebAssembly.Memory({ initial: 600 });",
        &grown_export,
        "Memory.big = { toJSON() { const a = []; while (true) a.push([a]); } };",
    ] {
        let src = format!(
            "global.age = 0; module.exports.loop = function() {{
               console.log(++global.age);
               if (Game.time === 101) {{ Memory.lost = 1; {hog} }}
             }};"
        );
        let mut bot = V8BotInstance::from_main_js(&src, cfg).unwrap();
        let mut run = |time| {
            world.time = time;
            bot.run_tick(&world, user).unwrap()
        };
        assert_eq!(run(100).outcome, V8TickOutcome::Ok, "{hog}");
        let full = run(101);
        assert_eq!(
            full.outcome,
            V8TickOutcome::Exception(V8Error::HeapExhausted.to_string()),
            "{hog}"
        );
        assert_eq!(full.output.logs, ["2"], "{hog}");
        assert!(full.output.raw_memory.is_none(), "{hog}");
        let after = run(102);
        assert_eq!(after.outcome, V8TickOutcome::Ok, "{hog}");
        assert_eq!(after.output.logs, ["1"], "a fresh global: {hog}");
    }
}

#[test]
fn bots_cannot_reach_the_host() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const own = Object.getOwnPropertyNames(globalThis);
      console.log(own.filter((name) => /overtick/.test(name)).length);
      console.log(typeof host, typeof runTick);
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.output.logs, ["0", "undefined undefined"]);
}

/// As `game.js`, which starts from an empty module cache while `main` has no loop in it.
#[test]
fn modules_load_anew_after_main_throws_and_its_errors_are_cut() {
    let user = UserId(1);
    let mut world = World::new(100);
    world.register_user(user, "thrower");
    let mut modules = BTreeMap::new();
    modules.insert("count".into(), "global.loads = (global.loads || 0) + 1;".into());
    let main = "require('count');
        if (Game.time < 102) throw new Error('x'.repeat(1 << 20));
        WebAssembly.compile(new Uint8Array([0,97,115,109,1,0,0,0])).then(() => { global.compiled = 1; });
        module.exports.loop = () => console.log(loads, global.compiled);";
    modules.insert("main".into(), main.into());
    let mut bot = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();
    let mut run = |time| {
        world.time = time;
        bot.run_tick(&world, user).unwrap()
    };
    for time in 100..102 {
        let V8TickOutcome::Exception(error) = run(time).outcome else { panic!("no error") };
        assert!(error.contains("xxx") && error.len() < 20_000, "{} bytes", error.len());
    }
    run(102);
    assert_eq!(run(103).output.logs, ["3 1"]);
}

/// `(module (memory (export "m") 1))`, as JS bytes to append more sections to.
const WASM_MEMORY: &str = "0,97,115,109,1,0,0,0, 5,3,1,0,1, 7,5,1,1,109,2,0";

#[test]
fn memory_outside_the_heap_is_reusable_and_always_counted() {
    let (mut world, user) = runtime_parity_world(1);
    let src = format!(
        r#"
    const attempt = (f) => {{ try {{ return f(); }} catch (e) {{ return e.constructor.name; }} }};
    const load = (...bytes) => new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array(bytes)));
    global.age = 0;
    module.exports.loop = function() {{
      console.log(++global.age);
      if (Game.time === 1) {{
        for (let i = 0; i < 200; i++) {{
          new Uint8Array(1 << 20).fill(1);
          new Uint8Array(new WebAssembly.Memory({{ initial: 16 }}).buffer).fill(1);
        }}
        console.log(attempt(() => new Uint8Array(1e9)));
        console.log(typeof SharedArrayBuffer);
        console.log(attempt(() => new WebAssembly.Memory({{ initial: 1, maximum: 2, shared: true }})));
        console.log(attempt(() => load(0,97,115,109,1,0,0,0, 5,3,1,0,1)));
        const instance = load({WASM_MEMORY});
        console.log(instance instanceof WebAssembly.Instance, instance.exports.m.buffer.byteLength);
        console.log(Game.cpu.getHeapStatistics().externally_allocated_size >= 65536);
      }} else if (Game.time === 2) {{
        // Its data segment does not fit, so nobody can tell whether the memory lives on.
        console.log(attempt(() => load({WASM_MEMORY}, 11,9,1,0,65,128,128,8,11,1,0)));
        console.log(attempt(() => load({WASM_MEMORY})));
      }}
    }};
    "#
    );
    let config = V8SandboxConfig { max_heap_bytes: 64 << 20, ..V8SandboxConfig::default() };
    let mut bot = V8BotInstance::from_main_js(&src, config).unwrap();
    let mut run = |time| {
        world.time = time;
        let res = bot.run_tick(&world, user).unwrap();
        assert_eq!(res.outcome, V8TickOutcome::Ok, "tick {time}");
        res.output.logs
    };
    let expected = ["1", "RangeError", "undefined", "Error", "Error", "true 65536", "true"];
    assert_eq!(run(1), expected);
    assert_eq!(run(2), ["2", "RuntimeError", "Error"]);
    assert_eq!(run(3), ["1"], "a fresh global");
}

#[test]
fn js_vision_isolation_hides_enemy_room() {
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
      console.log(seen + '|' + Game.getObjectById('0000000000000000000003e7'));
    };
    "#;
    let mut bot = V8BotInstance::from_main_js(src, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, V8TickOutcome::Ok);
    assert_eq!(res.output.logs, vec!["W0N0|null"]);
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

/// colony-bot's wasm behind bridge.js, with `main_src` as the bundle's entry module.
fn bridge_bot(main_src: &str, config: V8SandboxConfig) -> V8BotInstance {
    use base64::Engine as _;
    use overtick_runtime_v8::JsModule;

    let bridge_src = include_str!("../../overtick-sdk/bridge.js");
    let mut bundle = BTreeMap::new();
    bundle.insert("main".to_owned(), JsModule::Text(main_src.to_owned()));
    bundle.insert("bridge".to_owned(), JsModule::Text(bridge_src.to_owned()));
    bundle.insert(
        "bot".to_owned(),
        JsModule::Binary {
            binary: base64::engine::general_purpose::STANDARD.encode(colony_wasm_bytes()),
        },
    );
    V8BotInstance::new_bundle(&bundle, config).unwrap()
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
        "EXACT SAME colony_bot.wasm must achieve identical GCL via bridge.js ({gcl_bridge}) and Wasmtime ({gcl_wasm})"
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

#[test]
fn bridge_js_records_every_tick_and_the_one_the_bot_dies_in() {
    let (user, home) = (UserId(1), "W0N0".parse::<RoomName>().unwrap());
    let mut world = World::new(100);
    world.insert_room(make_colony_room(home, 100, user));
    let mut bot = bridge_bot(BRIDGE_MAIN, V8SandboxConfig::default());
    let mut recorded = Vec::new();
    for time in 101..=106 {
        world.time = time;
        if time == 104 {
            let at = Pos::new(5, 5).unwrap();
            let bomb = Creep::new(ObjId::from_u64(900), "boom", user, at, &[BodyPartType::Move]);
            world.rooms.get_mut(&home).unwrap().creeps.push(bomb);
        }
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, b"record");
        let output = bot.run_snapshot(&snapshot).unwrap().output;
        let drawn = output.visuals.get("W0N0").map_or("", String::as_str);
        recorded.extend(drawn.lines().filter_map(parse_visual_line).map(|l| (l.tick, l.flags)));
        world.rooms.get_mut(&home).unwrap().creeps.clear();
    }
    let first = RECORD_FLAG_KEYFRAME | RECORD_FLAG_COLD_START;
    let mut plain = recorded.clone();
    plain.iter_mut().for_each(|(_, flags)| *flags &= !RECORD_FLAG_MEM_ELIDED);
    let died = (104, RECORD_FLAG_PANICKED);
    assert_eq!(plain, [(101, first), (102, 0), (103, 0), died, (105, first), (106, 0)]);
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
fn bridge_js_preserves_full_source_regeneration() {
    let user = UserId(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(103);
    world.register_user(user, "hive");
    world.insert_room(make_colony_room(home, 100, user));
    let main = bridge_capture_main(ChannelId::OwnOrder, "");
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&main, config);

    for time in 103..=108 {
        world.time = time;
        let timer = (time < 107).then_some(106);
        world.rooms.get_mut(&home).unwrap().sources[0].next_regeneration_time = timer;
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, _) = captured_frame_and_channel(&logs);
        assert_eq!(frame.rooms[&home].sources[0].next_regeneration_time, timer, "tick {time}");
    }
}

#[test]
fn bridge_js_tells_when_a_wall_goes_and_who_the_player_is() {
    let (mut world, user) = runtime_parity_world(100);
    let home = world.rooms.keys().next().copied().unwrap();
    let id = ObjId::from_u64(704);
    let room = world.rooms.remove(&home).unwrap();
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::Usernames, ""), config);
    let mut tick = |world: &World| {
        let logs = bot.run_tick(world, user).unwrap().output.logs;
        captured_frame_and_channel(&logs)
    };
    let (before, _) = tick(&world);

    world.time += 1;
    world.insert_room(room);
    world.rooms.get_mut(&home).unwrap().structures.push(Structure {
        id,
        pos: Pos::new(15, 15).unwrap(),
        owner: None,
        hits: 1,
        hits_max: 1,
        store: Store::default(),
        off: false,
        data: StructureData::ConstructedWall { decay_time: Some(5000), newbie_wall: false },
    });
    let (frame, names) = tick(&world);
    let revision = |f: &TickFrame| f.header.channel_revs[ChannelId::Usernames.index()];
    assert!(revision(&frame) > revision(&before), "the name was not known without rooms");
    let name = &world.users[&user].username;
    assert_eq!(decode_usernames(&names).unwrap()[&UserId(1)], *name);
    let wall = frame.rooms[&home].structure(id).unwrap();
    assert!(
        matches!(wall.data, StructureData::ConstructedWall { decay_time: Some(5000), .. }),
        "{wall:?}"
    );
}

#[test]
fn bridge_js_preserves_zero_capacity_on_stronghold_containers() {
    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    let id = ObjId::from_u64(703);
    world.rooms.get_mut(&home).unwrap().structures.push(Structure {
        id,
        pos: Pos::new(15, 15).unwrap(),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: Store::with_general_capacity(0),
        off: false,
        data: StructureData::Container { next_decay_time: 5000 },
    });
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::OwnOrder, ""), config);

    for (energy, bars) in [(0, 0), (50, 0), (0, 1221), (50, 1221)] {
        let mut store = Store::with_general_capacity(0);
        store.add_unchecked(ResourceType::Energy, energy);
        store.add_unchecked(ResourceType::UtriumBar, bars);
        world.rooms.get_mut(&home).unwrap().structure_mut(id).unwrap().store = store.clone();
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, _) = captured_frame_and_channel(&logs);
        assert_eq!(frame.rooms[&home].structure(id).unwrap().store, store);
        world.time += 1;
    }
}

/// Runs a plain bridge and one with the delta encodings over the same `Game`, logging each frame.
const BRIDGE_DELTA_PAIR_MAIN: &str = r"
const Instance = WebAssembly.Instance;
const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
WebAssembly.Instance = function (module, imports) {
  const ex = new Instance(module, imports).exports;
  const overtick_tick = (ptr, len) => {
    console.log(globalThis.tag + ' ' + hex(new Uint8Array(ex.memory.buffer, ptr, len)));
    return ex.overtick_tick(ptr, len);
  };
  return { exports: { ...ex, overtick_tick } };
};
const { createBridge } = require('bridge');
const plain = createBridge(require('bot'), { skipDecayTimers: true, effectStructureMask: ~(1 << 2) });
const delta = createBridge(require('bot'), { skipDecayTimers: true, effectStructureMask: ~(1 << 2), roadHitsStride: 1 });
module.exports.loop = () => {
  globalThis.tag = 'plain';
  plain();
  globalThis.tag = 'delta';
  delta();
};
";

#[test]
fn bridge_js_delta_encodings_decode_to_the_plain_frame() {
    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    let road = |id, x| Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(x, 14).unwrap(),
        owner: None,
        hits: 5000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 1000 },
    };
    let room = world.rooms.get_mut(&home).unwrap();
    room.structures.extend([road(720, 14), road(721, 15)]);
    let id = ObjId::from_u64(702);
    let hauler = room.creep_mut(id).unwrap();
    hauler.pos = Pos::new(24, 20).unwrap();
    hauler.age_time = Some(200);
    hauler.body[0].boost = Some(ResourceType::CatalyzedKeaniumAcid);
    hauler.store = Store::with_general_capacity(hauler.carry_capacity());
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(BRIDGE_DELTA_PAIR_MAIN, config);
    let mut cache = FrameCache::default();
    for tick in 0..6 {
        world.time = 100 + tick;
        let room = world.rooms.get_mut(&home).unwrap();
        match tick {
            2 => {
                let first = room.structures.iter_mut().find(|s| s.id == ObjId::from_u64(720));
                first.unwrap().hits = 4000;
            }
            3 => {
                let mover = room.creeps.iter_mut().find(|c| c.name == "mover").unwrap();
                mover.body[0].hits = 40;
                mover.hits -= 60;
            }
            4 => room.structures.retain(|s| s.id != ObjId::from_u64(721)),
            _ => {}
        }
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let frame = |tag: &str, cache: Option<&mut FrameCache>| {
            let hex = logs.iter().find_map(|l| l.strip_prefix(tag)).expect(tag);
            let bytes: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            let (mut frame, _) = decode_tick_frame_cached(&bytes, &mut Vec::new(), cache).unwrap();
            for room in frame.rooms.values_mut() {
                room.structures.sort_by_key(|s| s.id);
            }
            frame
        };
        let plain = frame("plain ", None);
        assert_eq!(frame("delta ", Some(&mut cache)), plain, "tick {tick}");
        let packed = plain.rooms[&home].creep(id).unwrap();
        assert_eq!(packed.body, world.rooms[&home].creep(id).unwrap().body, "tick {tick}");
        if tick == 1 {
            let renew =
                Intent::Spawn { actor: ObjId::from_u64(102), action: SpawnAction::RenewCreep(id) };
            world.step(&BTreeMap::from([(home, vec![(user, renew)])]));
            assert_eq!(world.rooms[&home].creep(id).unwrap().body[0].boost, None);
        }
    }
}

#[test]
fn bridge_js_rereads_the_body_of_a_creep_back_in_sight() {
    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    let id = ObjId::from_u64(702);
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::OwnOrder, ""), config);
    let mut hauler = world.rooms[&home].creep(id).unwrap().clone();
    let boost = Some(ResourceType::CatalyzedKeaniumAcid);
    for tick in 0..5 {
        world.time = 100 + tick;
        let creeps = &mut world.rooms.get_mut(&home).unwrap().creeps;
        match tick {
            2 => creeps.retain(|c| c.id != id),
            3 => {
                hauler.body[0].boost = boost;
                creeps.push(hauler.clone());
            }
            _ => {}
        }
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, _) = captured_frame_and_channel(&logs);
        let packed = frame.rooms[&home].creep(id).map(|c| &c.body);
        assert_eq!(packed, world.rooms[&home].creep(id).map(|c| &c.body), "tick {tick}");
    }
}

/// The dead creep's bytes are kept between frames; the store beside them is not.
#[test]
fn bridge_js_packs_each_tombstone_alike_every_tick() {
    use overtick_types::{PowerId, PowerState};

    let (mut world, user) = runtime_parity_world(100);
    let home: RoomName = "W0N0".parse().unwrap();
    let grave = |id: u64, x, owner, name: &str| {
        let mut store = Store::with_general_capacity(0);
        store.add_unchecked(ResourceType::Energy, 40);
        store.add_unchecked(ResourceType::Hydrogen, 9);
        Tombstone {
            id: ObjId::from_u64(id),
            pos: Pos::new(x, 30).unwrap(),
            creep_id: ObjId::from_u64(id + 100),
            creep_name: name.into(),
            creep_owner: owner,
            creep_body: vec![BodyPartType::Carry, BodyPartType::Move],
            creep_ticks_to_live: Some(7),
            creep_saying: None,
            power_creep: None,
            death_time: 98,
            decay_time: 150,
            store,
        }
    };
    let rival = UserId(9);
    world.register_user(rival, "rival");
    world.rooms.get_mut(&home).unwrap().tombstones.push(grave(730, 30, user, "ours"));
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::OwnOrder, ""), config);
    for tick in 0..6 {
        world.time = 100 + tick;
        let tombs = &mut world.rooms.get_mut(&home).unwrap().tombstones;
        match tick {
            2 => tombs[0].store = Store::with_general_capacity(0),
            3 => tombs.insert(0, grave(731, 31, rival, "theirs")),
            4 => {
                tombs.retain(|t| t.creep_name != "ours");
                let operator = |id, x, name: &str, powers| Tombstone {
                    creep_body: vec![],
                    power_creep: Some(PowerCreepTombstone {
                        class: PowerClass::Operator,
                        level: 7,
                        powers,
                    }),
                    ..grave(id, x, rival, name)
                };
                tombs.push(operator(732, 32, "operator", BTreeMap::new()));
                let powers = BTreeMap::from([
                    (PowerId::GenerateOps, PowerState { level: 2, cooldown_time: 0 }),
                    (PowerId::OperateSpawn, PowerState { level: 1, cooldown_time: 0 }),
                ]);
                tombs.push(operator(733, 33, "powered", powers));
            }
            _ => {}
        }
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, _) = captured_frame_and_channel(&logs);
        let key = |t: &Tombstone| {
            (t.id, t.creep_id, t.creep_name.clone(), t.creep_body.clone(), t.creep_ticks_to_live)
        };
        let seen = |room: &RoomState| {
            let mut all: Vec<_> = room
                .tombstones
                .iter()
                .map(|t| {
                    let ours = t.creep_owner == user;
                    (key(t), t.power_creep.clone(), t.death_time, ours, t.store.clone())
                })
                .collect();
            all.sort_by_key(|t| t.0.0);
            all
        };
        assert_eq!(seen(&frame.rooms[&home]), seen(&world.rooms[&home]), "tick {tick}");
    }
}

/// A guest whose whole tick is one flush of `BATCH`.
const BRIDGE_ONE_FLUSH_MAIN: &str = r"
const Instance = WebAssembly.Instance;
WebAssembly.Instance = function (module, imports) {
  const ex = new Instance(module, imports).exports;
  const overtick_tick = () => {
    const ptr = ex.overtick_alloc(4096), out = ptr + 2048;
    new Uint8Array(ex.memory.buffer, ptr, BATCH.length).set(BATCH);
    imports.overtick.flush_batch(ptr, BATCH.length, out, 2048);
    console.log('refused ' + new DataView(ex.memory.buffer).getUint32(out, true));
    return 0;
  };
  return { exports: { ...ex, overtick_tick } };
};
module.exports.loop = require('bridge').createBridge(require('bot'));
";

#[test]
fn bridge_js_keeps_console_memory_writes_after_a_spawn_and_memory_flush() {
    let (world, user) = runtime_parity_world(100);
    let spawn = Intent::Spawn {
        actor: ObjId::from_u64(102),
        action: SpawnAction::SpawnCreep {
            name: "born".into(),
            body: vec![BodyPartType::Move],
            directions: None,
            energy_structures: None,
        },
    };
    let batch = TickBatch {
        intents: vec![("W0N0".parse().unwrap(), spawn)],
        updated_raw_memory: Some(br#"{ "bot": 2 }"#.to_vec()),
        ..TickBatch::default()
    };
    let mut bytes = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut bytes), &batch);
    let main = format!("const BATCH = {bytes:?};{BRIDGE_ONE_FLUSH_MAIN}");
    let mut bot = bridge_bot(&main, V8SandboxConfig::default());
    let snap = overtick_engine::WorldSnapshot::for_user(&world, user);
    for (console, want) in [
        ("Memory.console = Memory.bot + 1", r#"{"bot":2,"console":3}"#),
        // Untouched, the bot's own bytes stay as written.
        ("0", r#"{ "bot": 2 }"#),
    ] {
        let result = bot
            .run_owned_snapshot_with_console(
                snap.to_tick_snapshot(),
                std::sync::Arc::new(snap.all_terrains()),
                br#"{"old":1}"#.to_vec(),
                &[console.to_owned()],
            )
            .unwrap();
        assert_eq!(result.output.logs, ["refused 0"]);
        let memory = result.output.raw_memory.unwrap();
        assert_eq!(String::from_utf8(memory).unwrap(), want);
    }
}

/// Memory is a string there, in which other bytes would come back changed.
#[test]
fn bridge_js_refuses_memory_that_is_not_utf8() {
    let (world, user) = runtime_parity_world(100);
    let snap = overtick_engine::WorldSnapshot::for_user(&world, user);
    let long = |tail: &[u8]| [&[b'a'; 40][..], tail].concat();
    for (bytes, kept) in [
        (b"{}".to_vec(), true),
        ("\u{e9}\u{fffd}\u{1f600}".into(), true),
        (long("\u{e9}\u{fffd}\u{1f600}".as_bytes()), true),
        (vec![0, 0, 200, 65], false),
        (vec![1, 2, 3, 200], false),
        (vec![0, 0, 0xf0, 0x41], false),
        (vec![0xc0, 0x80], false),
        (vec![0xf4, 0x90, 0x80, 0x80], false),
        (long(&[200]), false),
        (long(&[200, 65, 66]), false),
        (long(&[0xed, 0xa0, 0x80]), false),
    ] {
        let batch = TickBatch { updated_raw_memory: Some(bytes.clone()), ..TickBatch::default() };
        let mut encoded = Vec::new();
        encode_tick_batch(&mut Writer::new(&mut encoded), &batch);
        let main = format!("const BATCH = {encoded:?};{BRIDGE_ONE_FLUSH_MAIN}");
        let result = bridge_bot(&main, V8SandboxConfig::default())
            .run_owned_snapshot_with_console(
                snap.to_tick_snapshot(),
                std::sync::Arc::new(snap.all_terrains()),
                b"old".to_vec(),
                &[],
            )
            .unwrap();
        let saved = result.output.raw_memory.is_some_and(|m| m == bytes);
        assert_eq!(saved, kept, "{bytes:?}");
        let logs = &result.output.logs;
        assert_eq!(logs.iter().any(|l| l.contains("Memory not saved")), !kept, "{logs:?}");
    }
}

#[test]
fn bridge_js_rereads_what_changed_out_of_sight_or_late() {
    let (mut world, user) = runtime_parity_world(100);
    let away: RoomName = "W0N1".parse().unwrap();
    let (scout, extension) = (ObjId::from_u64(720), ObjId::from_u64(721));
    let mut room = RoomState::empty(away, Terrain::plain());
    room.minerals.push(overtick_types::Mineral {
        id: ObjId::from_u64(722),
        pos: Pos::new(30, 30).unwrap(),
        mineral_type: ResourceType::Hydrogen,
        amount: 500,
        density: 1,
        next_regeneration_time: None,
    });
    let mut controller = world.rooms.values().next().and_then(|r| r.controller()).unwrap().clone();
    controller.id = ObjId::from_u64(723);
    controller.owner = None;
    if let StructureData::Controller { level, downgrade_time, .. } = &mut controller.data {
        (*level, *downgrade_time) = (0, None);
    }
    room.structures.push(controller);
    room.structures.push(Structure {
        id: extension,
        pos: Pos::new(15, 15).unwrap(),
        owner: Some(user),
        hits: 1000,
        hits_max: 1000,
        store: Store::with_resource_capacity(ResourceType::Energy, 0),
        off: false,
        data: StructureData::Extension,
    });
    world.insert_room(room);
    let eye = Creep::new(scout, "scout", user, Pos::new(9, 9).unwrap(), &[BodyPartType::Move]);
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&bridge_capture_main(ChannelId::OwnOrder, ""), config);
    for tick in 0..6 {
        world.time = 100 + tick;
        let room = world.rooms.get_mut(&away).unwrap();
        room.creeps.retain(|c| c.id != scout);
        match tick {
            2 => {
                room.structure_mut(extension).unwrap().store =
                    Store::with_resource_capacity(ResourceType::Energy, 50);
            }
            // Mined out and regrown meanwhile.
            4 => room.minerals[0].density = 4,
            _ => {}
        }
        if tick != 4 {
            room.creeps.push(eye.clone());
        }
        // The owner of a structure sees its room.
        room.structure_mut(extension).unwrap().owner = (tick != 4).then_some(user);
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, _) = captured_frame_and_channel(&logs);
        let want = &world.rooms[&away];
        let Some(seen) = frame.rooms.get(&away) else {
            assert_eq!(tick, 4);
            continue;
        };
        assert_eq!(seen.minerals[0].density, want.minerals[0].density, "tick {tick}");
        let store = |r: &RoomState| r.structure(extension).unwrap().store.clone();
        assert_eq!(store(seen), store(want), "tick {tick}");
    }
}

#[test]
fn bridge_js_names_a_new_trade_partner_in_the_same_tick() {
    let (mut world, user) = runtime_parity_world(100);
    let main = bridge_capture_main(ChannelId::Usernames, "");
    let read = "return rc;";
    let main =
        main.replacen(read, &format!("imports.overtick.fetch_channel(4, out, 4096); {read}"), 1);
    let config = V8SandboxConfig { max_log_bytes: 1 << 20, ..V8SandboxConfig::default() };
    let mut bot = bridge_bot(&main, config);
    let mut revs = Vec::new();
    for (id, name) in [(8, "first"), (9, "second")] {
        let rival = UserId(id);
        world.register_user(rival, name);
        world.transactions.push(overtick_types::MarketTransaction {
            time: world.time - 1,
            sender: Some(rival),
            recipient: Some(user),
            resource_type: ResourceType::Energy,
            amount: 100,
            from: Some("W5N5".parse().unwrap()),
            to: Some("W0N0".parse().unwrap()),
            order_id: None,
            order_type: None,
            order_price_milli: None,
            description: None,
            id: ObjId::from_u64(800 + id),
        });
        let logs = bot.run_tick(&world, user).unwrap().output.logs;
        let (frame, names) = captured_frame_and_channel(&logs);
        revs.push(frame.header.channel_revs[ChannelId::Usernames.index()]);
        // The bridge learns at the first tick that the bot reads trades.
        if name == "second" {
            let names = decode_usernames(&names).unwrap();
            assert!(names.values().any(|n| n == name), "{names:?}");
        }
        world.time += 1;
    }
    assert!(revs[1] > revs[0], "{revs:?}");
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
            std::sync::Arc::new(snap1.all_terrains()),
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

    room.structures.push(Structure {
        id: ObjId::from_u64(609),
        pos: Pos::new(16, 15).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Extractor { cooldown: 0 },
    });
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
          && r.find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_CONTAINER } }).length === 1
          && r.find(FIND_STRUCTURES, { filter: { structureType: STRUCTURE_EXTRACTOR } })
            .every((s) => s.hits === undefined && s.hitsMax === undefined && s.cooldown === 0);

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
    let hitless = [(820, StructureType::Extractor), (822, StructureType::Rampart)];
    for (id, structure_type) in hitless {
        room.ruins.push(Ruin {
            id: ObjId::from_u64(id),
            pos: Pos::new(14, 12).unwrap(),
            structure_id: ObjId::from_u64(id + 1),
            structure_type,
            structure_owner: None,
            structure_hits_max: 0,
            destroy_time: 99,
            decay_time: 599,
            store: Store::default(),
        });
    }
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
            && (ruin.structure instanceof StructureTower) && ruin.structure.hitsMax === 3000
            && c.room.lookForAt(LOOK_RUINS, 14, 12).map((r) => String(r.structure.hitsMax)).join() === 'undefined,0';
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

      // `console.addVisual` draws where `RoomVisual` and `Game.map.visual` do.
      const drawnBefore = room.visual.getSize();
      console.addVisual(room.name, '{"t":"raw"}\n');
      console.addVisual(room.name, { t: 'obj' });
      console.addVisual('map', { t: 'map' });
      const added = '{"t":"raw"}\n{"t":"obj"}\n';
      const addVisualOk = room.visual.getSize() === drawnBefore + added.length &&
        room.visual.export().endsWith(added) && Game.map.visual.export().endsWith('{"t":"map"}\n');
      const refusal = (roomName, kb) => {
        try { console.addVisual(roomName, 'x'.repeat(kb * 1024 + 1)); } catch (e) { return e.message; }
      };
      const refusedOk = refusal('W9N9', 499) === undefined &&
        refusal('W9N8', 500) === 'RoomVisual size in room W9N8 has exceeded 500 KB limit' &&
        refusal('map', 1000) === 'MapVisual size has exceeded 1000 KB limit';

      console.log(JSON.stringify({ c1Ok, c2Ok, c3Ok, h13Ok, h14Ok, h18Ok, h20Val, h23Ok, addVisualOk, refusedOk }));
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
            "addVisualOk": true,
            "refusedOk": true,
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
fn structures_that_are_off_room_status_and_score_reach_the_bot() {
    let (mut world, user) = runtime_parity_world(1);
    let home: RoomName = "W0N0".parse().unwrap();
    let extension = |id, off| Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(30, id as u8 - 90).unwrap(),
        owner: Some(user),
        hits: 1000,
        hits_max: 1000,
        store: Store::with_resource_capacity(ResourceType::Energy, 50),
        off,
        data: StructureData::Extension,
    };
    let room = world.rooms.get_mut(&home).unwrap();
    room.structures.extend([extension(120, false), extension(121, true)]);
    world.set_room_status(home, overtick_types::RoomStatusKind::Novice, Some(9));
    world.season12_scores.insert(user, 7);
    let src = r"
    module.exports.loop = function() {
      const { status, timestamp } = Game.map.getRoomStatus('W0N0');
      console.log(Game.rooms.W0N0.energyCapacityAvailable, status, timestamp, Game.season12.score);
    };
    ";
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, ["350 novice 9 7"]);
}

#[test]
fn roads_walls_and_ramparts_reach_the_bot_whole() {
    let (mut world, user) = runtime_parity_world(10);
    world.register_user(UserId(9), "other");
    let wall = |decay_time| StructureData::ConstructedWall { decay_time, newbie_wall: false };
    let rampart = |is_public| StructureData::Rampart { is_public, next_decay_time: 30 };
    let list = [
        (None, StructureData::Road { next_decay_time: 25 }),
        (None, wall(None)),
        (None, wall(Some(17))),
        (None, wall(Some(4))),
        (Some(user), rampart(false)),
        (Some(UserId(9)), rampart(true)),
    ];
    let room = world.rooms.get_mut(&"W0N0".parse().unwrap()).unwrap();
    for (i, (owner, data)) in (0..).zip(list) {
        room.structures.push(Structure {
            id: ObjId::from_u64(900 + i),
            pos: Pos::new(40, 3 + i as u8).unwrap(),
            owner,
            hits: 5,
            hits_max: 6,
            store: Store::default(),
            off: false,
            data,
        });
    }
    let src = r"
    module.exports.loop = function() {
      for (const s of Game.rooms.W0N0.find(FIND_STRUCTURES).filter((s) => s.pos.x === 40)) {
        const { structureType, pos, my, owner, hits, hitsMax, isPublic, ticksToDecay, ticksToLive } = s;
        console.log(JSON.stringify([structureType, pos.y, hits, hitsMax, ticksToDecay, ticksToLive, my,
          owner && owner.username, isPublic, s.constructor.name, Game.getObjectById(s.id) === s]));
      }
    };
    ";
    let res = run_js(&world, user, src);
    assert_eq!(
        res.output.logs,
        [
            r#"["road",3,5,6,15,null,null,null,null,"StructureRoad",true]"#,
            r#"["constructedWall",4,5,6,null,null,null,null,null,"StructureWall",true]"#,
            r#"["constructedWall",5,5,6,null,7,null,null,null,"StructureWall",true]"#,
            r#"["constructedWall",6,5,6,null,0,null,null,null,"StructureWall",true]"#,
            r#"["rampart",8,5,6,20,null,false,"other",true,"StructureRampart",true]"#,
            r#"["rampart",7,5,6,20,null,true,"hive",false,"StructureRampart",true]"#,
        ]
    );
}

/// A bot can replace `JSON`, so what the shim sends is not what it meant to send.
#[test]
fn a_position_off_the_room_is_refused_however_it_is_sent() {
    let (world, user) = runtime_parity_world(1);
    let src = r#"
    module.exports.loop = function() {
      const place = () => Game.rooms.W0N0.createConstructionSite(30, 30, STRUCTURE_ROAD);
      const { stringify } = JSON;
      JSON.stringify = (v) => stringify(v).replace(/"pos":\d+/, '"pos":60000');
      const forged = place();
      JSON.stringify = stringify;
      console.log(`${forged} ${place()}`);
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, [format!("{} 0", ErrorCode::InvalidArgs.as_i8())]);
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
      const steps = [() => c.say('hi'), () => c.move(TOP), () => c.move(LEFT), () => c.cancelOrder('move')];
      // A busy machine makes a step slower, but not each time.
      const least = steps.map(() => Infinity);
      for (let round = 0; round < 20; round++) {
        steps.forEach((step, i) => {
          const t = Game.cpu.getUsed();
          step();
          least[i] = Math.min(least[i], Game.cpu.getUsed() - t);
        });
      }
      const [say, move, repeat, cancel] = least;
      console.log(JSON.stringify({
        sayFree: say < 0.1,
        moveCharged: move >= 0.2 && move < 0.3,
        repeatFree: repeat < 0.1,
        cancelRefund: cancel < -0.1,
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

    let boxed = "module.exports.loop = () => RawMemory.set(new String('{}'));";
    assert_eq!(run_js(&world, user, boxed).output.raw_memory.as_deref(), Some(b"{}".as_slice()));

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

/// V8 drops the optimized code that reads a global whose property is defined anew.
#[test]
fn memory_stays_the_same_property_unless_the_bot_replaces_it() {
    let (world, user) = runtime_parity_world(1);
    let source = r#"
    let first, ticks = 0;
    module.exports.loop = function() {
      const { get, set } = Object.getOwnPropertyDescriptor(global, 'Memory');
      first = first || get;
      const before = get === first && !set;
      Memory.n = (Memory.n || 0) + 1;
      const after = Object.getOwnPropertyDescriptor(global, 'Memory').get === first;
      console.log(before, after, Memory === RawMemory._parsed, Memory.n);
      if (++ticks === 2) {
        delete global.Memory;
        global.Memory = RawMemory._parsed = { n: 10 };
      } else if (ticks === 3) {
        const set = () => { throw new Error('ran after the loop'); };
        Object.defineProperty(global, 'Memory', { set });
      }
    };"#;
    let mut bot = V8BotInstance::from_main_js(source, V8SandboxConfig::default()).unwrap();
    let mut memory = Vec::new();
    for n in [1, 2, 11, 12, 13] {
        let snapshot = overtick_engine::WorldSnapshot::for_user(&world, user);
        let terrains = std::sync::Arc::new(snapshot.all_terrains());
        let tick = bot
            .run_owned_snapshot_with_console(snapshot.to_tick_snapshot(), terrains, memory, &[])
            .unwrap();
        assert_eq!(tick.outcome, V8TickOutcome::Ok);
        assert_eq!(tick.output.logs, [format!("true true true {n}")]);
        memory = tick.output.raw_memory.unwrap();
    }

    let pins = "module.exports.loop = () =>
        Object.defineProperty(global, 'Memory', { configurable: false });";
    let mut bot = V8BotInstance::from_main_js(pins, V8SandboxConfig::default()).unwrap();
    assert_eq!(bot.run_tick(&world, user).unwrap().outcome, V8TickOutcome::Ok);
    let V8TickOutcome::Exception(error) = bot.run_tick(&world, user).unwrap().outcome else {
        panic!("as on official servers, the bot cannot pin it");
    };
    assert!(error.contains("Cannot redefine property: Memory"), "{error}");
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
            std::sync::Arc::new(snap.all_terrains()),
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
            std::sync::Arc::new(snap.all_terrains()),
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

    (v8_report, oracle_report(scenario, user, probe_fn))
}

/// Runs `probe_fn` in official `@screeps/engine` alone.
fn oracle_report(
    scenario: &simd_json::OwnedValue,
    user: &str,
    probe_fn: &str,
) -> simd_json::OwnedValue {
    use std::{io::Write, process::Stdio};

    use simd_json::{json, prelude::*};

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
    simd_json::to_owned_value(&mut oracle_bytes).unwrap()
}

/// Leaves out what the official native code does not mean to answer: a `null` callback, and a
/// weight that is no number.
const PATH_FINDER_PROBE: &str = r"function() {
  let seed = 7;
  const rnd = (n) => (seed = (seed * 48271) % 2147483647) % n;
  const at = () => new RoomPosition(rnd(50), rnd(50), ['W0N0', 'E0N0', 'W0S0', 'E0S0'][rnd(4)]);
  const attempt = (f) => {
    try {
      const { path, ops, cost, incomplete } = f();
      return [path.map((p) => `${p.roomName}:${p.x}:${p.y}`).join(), ops, cost, incomplete];
    } catch (e) {
      return e.message;
    }
  };
  const costs = new PathFinder.CostMatrix();
  for (let i = 0; i < 300; i++) costs.set(rnd(50), rnd(50), [1, 3, 9, 255][rnd(4)]);
  const seen = [];
  const inner = [];
  const callbacks = [
    undefined, 'no function',
    () => costs,
    (room) => { seen.push(room); return room !== 'E0N0' && costs; },
    () => [undefined, null, 0, '', true, {}][rnd(6)],
    (room) => {
      if (inner.length < 40) inner.push(attempt(() => PathFinder.search(at(), at(), { maxRooms: 1 })));
      return room === 'W0S0' ? costs : undefined;
    },
    () => { throw new Error('from the callback'); },
    (room) => { if (room === 'E0S0') throw new Error('from a later room'); },
  ];
  const nums = [undefined, null, 0, 1, 2.9, '3', -4, 300, NaN, Infinity, 4294967297];
  const num = () => nums[rnd(nums.length)];
  const out = [];
  for (let i = 0; i < 240; i++) {
    const goal = () => rnd(3) ? { pos: at(), range: rnd(2) ? rnd(6) : num() } : at();
    const odd = i % 3 === 0;
    const opts = {
      roomCallback: callbacks[i % callbacks.length],
      flee: rnd(4) === 0,
      plainCost: odd ? num() : 2,
      swampCost: odd ? num() : 10,
      maxOps: odd ? num() : 20000,
      maxRooms: odd ? num() : 4,
      maxCost: odd ? num() : undefined,
      heuristicWeight: odd ? [0, 0.5, '0', 2.5, 20, NaN][rnd(6)] : undefined,
    };
    out.push(attempt(() => PathFinder.search(at(), rnd(2) ? goal() : [goal(), goal(), goal()], opts)));
  }
  const home = { x: 5, y: 5, roomName: 'W0N0' };
  for (const bad of [
    { x: 50, y: 5, roomName: 'W0N0' }, { x: -1, y: 5, roomName: 'W0N0' }, { x: 5, y: 5, roomName: 'sim' },
    { x: 5, y: 5, roomName: 'W128N0' }, { x: 5, y: 5, roomName: 'E9N0' }, { x: 5.9, y: '6', roomName: 'W00N000' },
  ]) {
    out.push(attempt(() => PathFinder.search(bad, home)), attempt(() => PathFinder.search(home, bad)));
  }
  return { out, inner, seen };
}";

fn four_random_rooms() -> simd_json::OwnedValue {
    use simd_json::json;

    let mut seed = 1u32;
    let mut terrain = || -> String {
        (0..2500)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let (x, y) = (i % 50, i / 50);
                let exit = (20..30).contains(&x) || (20..30).contains(&y);
                match seed >> 16 & 7 {
                    _ if x % 49 == 0 || y % 49 == 0 => {
                        if exit {
                            '0'
                        } else {
                            '1'
                        }
                    }
                    0 | 1 => '1',
                    2 => '2',
                    _ => '0',
                }
            })
            .collect()
    };
    let rooms: Vec<_> = ["W0N0", "E0N0", "W0S0", "E0S0"]
        .map(|name| {
            let creep = json!({
                "_id": format!("5000000000000000000{name:0>5}").replace(['N', 'W', 'S'], "a"),
                "type": "creep", "x": 25, "y": 25, "user": "1", "name": name, "hits": 100,
                "hitsMax": 100, "fatigue": 0, "spawning": false, "ageTime": 1500, "store": {},
                "storeCapacity": 0, "body": [{ "type": "move", "hits": 100 }]
            });
            json!({ "name": name, "terrain": terrain(), "objects": [creep] })
        })
        .into();
    json!({
        "time": 1,
        "rooms": rooms,
        "users": [{ "_id": "1", "username": "p1", "gcl": 0, "power": 0 }],
        "flags": [],
    })
}

#[test]
fn path_finder_answers_as_the_official_one() {
    use simd_json::prelude::*;

    let (ours, official) = v8_and_oracle_reports(&four_random_rooms(), "1", PATH_FINDER_PROBE);
    for list in ["out", "inner", "seen"] {
        let (ours, official) = (ours[list].as_array().unwrap(), official[list].as_array().unwrap());
        assert_eq!(ours.len(), official.len(), "{list}");
        for (i, (a, b)) in ours.iter().zip(official).enumerate() {
            assert_eq!(a, b, "{list}[{i}]");
        }
    }
}

/// Asks everything twice, and changes the first answer in between.
const ROOMS_PROBE: &str = r"function() {
  const attempt = (f) => { try { return f(); } catch (e) { return `${e.name}: ${e.message}`; } };
  const names = ['W0N0', 'E0N0', 'W0S0', 'E0S0'];
  const out = [];
  for (const name of [...names, ...names, 'E9N0', 'nowhere', 'W00N0', 'W0N00']) {
    out.push([name, attempt(() => {
      const exits = Game.map.describeExits(name);
      const text = JSON.stringify(exits);
      if (exits) exits[1] = 'gone';
      return text;
    })]);
    out.push(attempt(() => [Game.map.getTerrainAt(25, 0, name), Game.map.getTerrainAt(7, 30, name)]));
    out.push(attempt(() => {
      const terrain = Game.map.getRoomTerrain(name);
      const raw = terrain.getRawBuffer();
      const text = raw.join('');
      raw.fill(1);
      const into = new Uint8Array(2501).fill(9);
      const same = terrain.getRawBuffer(into) === into;
      const wide = terrain.getRawBuffer(new Uint32Array(2500));
      return [text, same, into.join(''), wide.join(''),
        [[0, 0], [49, 49], [25, 0], [7, 30]].map(([x, y]) => terrain.get(x, y)),
        Object.keys(terrain), Object.create(terrain).get(0, 0), (0, terrain.get)(7, 30)];
    }));
    for (const bad of [[], new Uint8Array(2499), {}]) {
      out.push(attempt(() => Game.map.getRoomTerrain(name).getRawBuffer(bad)).toString().split(':')[0]);
    }
  }
  const kinds = [FIND_EXIT_TOP, FIND_EXIT_RIGHT, FIND_EXIT_BOTTOM, FIND_EXIT_LEFT, FIND_EXIT];
  for (const type of [...kinds, ...kinds]) {
    for (const name of names) {
      const at = (list) => list.map((p) => `${p.roomName}:${p.x}:${p.y}`).join();
      const all = Game.rooms[name].find(type);
      out.push(at(all), at(Game.rooms[name].find(type, { filter: (p) => p.x % 2 })));
      all.length = 0;
    }
  }
  const look = (name) => [[0, 0], [25, 0], [7, 30]].map(([x, y]) => Game.rooms[name].lookForAt('terrain', x, y));
  out.push(names.map(look));
  const route = (from, to, opts) => attempt(() => Game.map.findRoute(from, to, opts));
  for (const from of names) {
    for (const to of [...names, 'E9N0']) {
      out.push(route(from, to), route(from, to, { routeCallback: (room) => room === 'E0N0' ? Infinity : 2 }));
      out.push(route(from, to, { routeCallback() { throw new Error('from the callback'); } }));
      out.push(route(from, to));
    }
  }
  const costs = new PathFinder.CostMatrix();
  [0, 1, 2.9, 254.9, 255, 255.5, 300, -1, -0.5, '7', 'x', null, undefined, true, NaN, Infinity, -Infinity, 4294967297]
    .forEach((cost, i) => costs.set(i, 3, cost));
  out.push(Array.from(costs._bits));
  return { out };
}";

#[test]
fn rooms_routes_and_costs_answer_as_the_official_ones() {
    use simd_json::prelude::*;

    let (ours, official) = v8_and_oracle_reports(&four_random_rooms(), "1", ROOMS_PROBE);
    let (ours, official) = (ours["out"].as_array().unwrap(), official["out"].as_array().unwrap());
    assert_eq!(ours.len(), official.len());
    for (i, (a, b)) in ours.iter().zip(official).enumerate() {
        assert_eq!(a, b, "{i}");
    }
}

#[test]
fn a_bot_that_overwrites_constants_keeps_its_exits() {
    let world = overtick_engine::load_screeps_world_json(&four_random_rooms()).unwrap();
    let source = r"
    const left = FIND_EXIT_LEFT;
    const at = (x, y) => new RoomPosition(25, 25, 'E0S0').getDirectionTo(x, y);
    module.exports.loop = () => {
      const { map, rooms } = Game;
      console.log(JSON.stringify([
        map.describeExits('E0S0'), map.findRoute('E0S0', 'W0N0'), rooms.E0S0.find(left).length,
        at(25, 9), at(9, 9), rooms.E0S0.lookForAt('terrain', 0, 0),
      ]));
      for (const name of Object.keys(globalThis)) {
        if (/^(TOP|BOTTOM|LEFT|RIGHT|TERRAIN_MASK|FIND_EXIT)/.test(name)) globalThis[name] = undefined;
      }
    };";
    let mut bot = V8BotInstance::from_main_js(source, V8SandboxConfig::default()).unwrap();
    let [before, after] = [(); 2].map(|()| {
        let res = bot.run_tick(&world.world, world.user_ids["1"]).unwrap();
        assert_eq!(res.outcome, V8TickOutcome::Ok);
        res.output.logs
    });
    assert!(before[0].starts_with(r#"[{"#), "{before:?}");
    assert_eq!(before, after);
}

/// The official `findRoute` breaks when a `routeCallback` looks for a route of its own.
#[test]
fn a_route_callback_may_look_for_a_route() {
    let world = overtick_engine::load_screeps_world_json(&four_random_rooms()).unwrap();
    let source = r"module.exports.loop = () => {
      const plain = JSON.stringify(Game.map.findRoute('W0N0', 'E0S0'));
      const inner = [];
      const routeCallback = () => { inner.push(JSON.stringify(Game.map.findRoute('W0N0', 'E0S0'))); return 1; };
      for (let i = 0; i < 2; i++) {
        const outer = JSON.stringify(Game.map.findRoute('W0N0', 'E0S0', { routeCallback }));
        console.log(outer === plain && inner.length > 1 && inner.every((r) => r === plain), plain);
      }
    };";
    let mut bot = V8BotInstance::from_main_js(source, V8SandboxConfig::default()).unwrap();
    let res = bot.run_tick(&world.world, world.user_ids["1"]).unwrap();
    assert!(res.output.logs.iter().all(|l| l.starts_with("true [{")), "{:?}", res.output.logs);
    assert_eq!(res.output.logs.len(), 2);
}

/// Packs one `Game` three times with a bridge that reads by id and one that may not, whose
/// `getOwnPropertyDescriptor` hides the getters. The first pass of each only proves them.
const BRIDGE_BY_ID_PROBE: &str = r"function() {
  Object.assign(globalThis, {
    Game, Structure, StructureLab, Creep, CONTROLLER_STRUCTURES, EXTENSION_ENERGY_CAPACITY,
    LAB_ENERGY_CAPACITY, LAB_MINERAL_CAPACITY, RawMemory: { get: () => '', segments: {} },
  });
  const frames = [];
  WebAssembly.Instance = function () {
    const memory = new WebAssembly.Memory({ initial: 64 });
    const overtick_tick = (ptr, len) => {
      frames.push(Array.from(new Uint8Array(memory.buffer, ptr, len)).join());
      return 0;
    };
    return { exports: { memory, overtick_alloc: () => 0, overtick_tick } };
  };
  const wasm = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
  const describe = Object.getOwnPropertyDescriptor;
  let calls = {};
  // Lab getters that answer 0, not an error, for whatever is no structure.
  const structuresOnly = (v, k, n, own) =>
    (k === 'energy' || k === 'mineralAmount') && !(Game.getObjectById(own.id) instanceof Structure) ? 0 : v;
  const pack = (change) => {
    frames.length = 0;
    calls = {};
    Object.getOwnPropertyDescriptor = (o, k) => {
      const desc = describe(o, k);
      if (!desc || !desc.get || !change) return change ? desc : undefined;
      return { ...desc, get() {
        calls[k] = (calls[k] || 0) + 1;
        let value = 0;
        try {
          value = desc.get.call(this);
        } catch (e) {
          if (change !== structuresOnly) throw e;
        }
        return change(value, k, calls[k], this);
      } };
    };
    const module = { exports: {} };
    new Function('module', __BRIDGE__)(module);
    const loop = module.exports.createBridge(wasm, {
      roadHitsStride: 1, skipDecayTimers: true, effectStructureMask: 0, eventMask: 0,
    });
    Object.getOwnPropertyDescriptor = describe;
    const start = Game.time;
    for (let i = 0; i < 4; i++, Game.time++) loop();
    Game.time = start;
    return frames.join('|');
  };
  const plain = pack(null);
  const broken = {
    dead: () => undefined,
    zero: () => 0,
    wrong: (v) => v + 1,
    throwing: () => { throw new Error('no object'); },
    ageless: (v, k) => (k === 'ticksToLive' ? undefined : v),
    mineralBlind: (v, k) => (k === 'mineralAmount' ? 0 : v),
    energyBlind: (v, k) => (k === 'energy' ? 0 : v),
    hoarding: (v, k, n, own) => (own[`kept ${k}`] ??= v),
    structuresOnly,
  };
  const alike = {};
  for (const way of Object.keys(broken)) alike[way] = pack(broken[way]) === plain;
  alike.sound = pack((v) => v) === plain;
  const used = calls;
  // The control: a getter that turns wrong once believed has to show in the frames. A mineral
  // amount too high only costs the shortcut, so that one turns to 0.
  const wrong = (v, k) => (k === 'mineralAmount' ? 0 : v + 1);
  const unseen = Object.keys(used).filter(
    (key) => pack((v, k, n) => (k === key && n > used[key] / 2 ? wrong(v, k) : v)) === plain,
  );
  return { alike, used: Object.keys(used).sort(), unseen };
}";

/// Objects of every kind the bridge reads by id, and of each fill it tells apart.
const BRIDGE_BY_ID_OBJECTS: &str = r#"[
  { "type": "controller", "user": "u1", "level": 8, "progress": 0, "downgradeTime": 9000 },
  { "type": "storage", "user": "u1", "store": { "energy": 500, "H": 20, "XGH2O": 3 }, "storeCapacity": 1000000 },
  { "type": "container", "store": { "energy": 700 }, "storeCapacity": 2000 },
  { "type": "container", "store": { "energy": 0 }, "storeCapacity": 2000 },
  { "type": "container", "store": { "energy": 60, "O": 5 }, "storeCapacity": 2000 },
  { "type": "container", "store": { "energy": 0, "power": 4 }, "storeCapacity": 2000 },
  { "type": "container", "store": { "energy": 40, "O": 5 }, "storeCapacity": 0 },
  { "type": "lab", "user": "u1", "store": { "energy": 0 }, "storeCapacity": 5000, "storeCapacityResource": { "energy": 2000 } },
  { "type": "lab", "user": "u1", "store": { "energy": 900, "H": 0, "UH": 1200 }, "storeCapacity": null, "storeCapacityResource": { "energy": 2000, "UH": 3000 } },
  { "type": "road", "hits": 4100 },
  { "type": "rampart", "user": "u1", "hits": 77000, "hitsMax": 300000 },
  { "type": "constructedWall", "hits": 12 },
  { "type": "creep", "user": "u1", "name": "energy", "store": { "energy": 90 }, "ageTime": 900 },
  { "type": "creep", "user": "u1", "name": "empty", "store": {}, "ageTime": 901 },
  { "type": "creep", "user": "u1", "name": "mixed", "store": { "energy": 9, "H": 2 }, "ageTime": 902 },
  { "type": "creep", "user": "u1", "name": "mineral", "store": { "energy": 0, "O": 2 }, "ageTime": 903 },
  { "type": "creep", "user": "u1", "name": "boosted", "store": { "energy": 120 }, "ageTime": 904, "boost": "KH" },
  { "type": "creep", "user": "u1", "name": "hurt", "store": { "energy": 30 }, "ageTime": 905, "hits": 235 },
  { "type": "creep", "user": "u1", "name": "ageless", "store": { "energy": 31 } },
  { "type": "creep", "user": "u2", "name": "raider", "store": { "energy": 32, "U": 1 }, "ageTime": 906, "hits": 260 },
  { "type": "tombstone", "user": "u2", "store": { "energy": 25 } },
  { "type": "tombstone", "user": "u2", "store": {} },
  { "type": "tombstone", "user": "u2", "store": { "energy": 25, "Z": 6 } },
  { "type": "tombstone", "user": "u2", "store": { "L": 6 } },
  { "type": "ruin", "store": { "energy": 25 } },
  { "type": "ruin", "store": {} },
  { "type": "ruin", "store": { "energy": 25, "Z": 6 } },
  { "type": "ruin", "store": { "L": 6 } }
]"#;

#[test]
fn bridge_js_reads_by_id_what_official_properties_say() {
    use simd_json::{json, prelude::*};

    let mut bytes = BRIDGE_BY_ID_OBJECTS.as_bytes().to_vec();
    let mut objects = simd_json::to_owned_value(&mut bytes).unwrap();
    for (n, o) in objects.as_array_mut().unwrap().iter_mut().enumerate() {
        let defaults = json!({
            "_id": format!("{:024x}", 0x5a00_0000 + n), "x": 5 + n, "y": 9,
            "hits": 300, "hitsMax": 300, "nextDecayTime": 400, "decayTime": 190,
        });
        let more = if o["type"] == "creep" {
            let boost = o.remove("boost").unwrap().unwrap_or(json!(null));
            let hurt = 300 - o.get_u64("hits").unwrap_or(300);
            json!({
                "body": [
                    { "type": "tough", "hits": 100 - hurt }, { "type": "carry", "hits": 100, "boost": boost },
                    { "type": "move", "hits": 100 },
                ],
                "storeCapacity": 50, "fatigue": 4,
            })
        } else if o["type"] == "tombstone" {
            json!({
                "creepId": "00000000000000005a00ffff", "creepName": "gone", "creepTicksToLive": 12,
                "creepBody": ["carry", "move"], "deathTime": 95,
            })
        } else if o["type"] == "ruin" {
            json!({
                "structure": { "id": "00000000000000005a00fffe", "type": "tower", "hits": 0, "hitsMax": 3000, "user": "u2" },
                "destroyTime": 95,
            })
        } else {
            json!({})
        };
        for (k, v) in defaults.as_object().unwrap().iter().chain(more.as_object().unwrap().iter()) {
            if o.get(k.as_str()).is_none() {
                o.insert(k.clone(), v.clone()).unwrap();
            }
        }
    }
    let scenario = json!({
        "time": 100, "flags": [],
        "users": [{ "_id": "u1", "username": "alice" }, { "_id": "u2", "username": "bob" }],
        "rooms": [{ "name": "W0N0", "terrain": "0".repeat(2500), "objects": objects }]
    });
    let source = json!(include_str!("../../overtick-sdk/bridge.js")).encode();
    let probe = BRIDGE_BY_ID_PROBE.replace("__BRIDGE__", &source);
    let report = oracle_report(&scenario, "u1", &probe);
    for (way, alike) in report["alike"].as_object().unwrap() {
        assert_eq!(alike.as_bool(), Some(true), "getters {way}: the frames differ");
    }
    assert_eq!(report["used"], json!(["energy", "hits", "mineralAmount", "ticksToLive"]));
    assert_eq!(report["unseen"], json!([]), "control: a wrong value went unseen");
}

/// Runs the bridge around a guest that flushes `__BATCH__` once, with what the driver refuses.
const BRIDGE_LIMITS_PROBE: &str = r"function() {
  const logs = [], visuals = [];
  let raw = 'v1;not json';
  const segments = {};
  Object.assign(globalThis, {
    Game, CONTROLLER_STRUCTURES, EXTENSION_ENERGY_CAPACITY,
    RawMemory: { get: () => raw, set: (v) => { raw = v; }, segments },
    console: {
      log: (m) => logs.push(m),
      error: globalThis.console.error,
      addVisual(room, data) {
        if (data.length > 500 * 1024) throw new Error('RoomVisual size');
        visuals.push(data);
      },
    },
  });
  Object.defineProperty(globals, 'Memory', { get: () => globalThis.Memory });
  for (let i = 0; i < 9; i++) segments[i] = '';
  const structure = (type) => Game.rooms.W0N0.find(FIND_STRUCTURES).find((s) => s.structureType === type);
  const batch = Uint8Array.from(__BATCH__);
  const frames = [], refusals = [], fetched = [];
  let marketReads = 0;
  Game.market.getAllOrders = () => { marketReads++; return []; };
  Game.powerCreeps = { op: { spawn: () => { globalThis.Memory.powerCreeps.op = {}; return 0; } } };
  WebAssembly.Instance = function (_, { overtick }) {
    const memory = new WebAssembly.Memory({ initial: 64 });
    const bytes = (at, len) => Array.from(new Uint8Array(memory.buffer, at, len));
    const overtick_tick = (ptr, len) => {
      frames.push(bytes(ptr, len));
      if (frames.length > 1) return 0;
      new Uint8Array(memory.buffer).set(batch, 1 << 20);
      refusals.push(...bytes(16, overtick.flush_batch(1 << 20, batch.length, 16, 1024)));
      const orders = __ORDERS__;
      fetched.push(overtick.fetch_channel(orders, 4096, 0), overtick.fetch_channel(orders, 4096, 64));
      return 0;
    };
    return { exports: { memory, overtick_alloc: () => 0, overtick_tick } };
  };
  const module = { exports: {} };
  new Function('module', __BRIDGE__)(module);
  const loop = module.exports.createBridge(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]), { eventMask: 0 });
  loop();
  // A claim and OPERATE_STORAGE, as the next tick shows them; the wall follows a tick later.
  Object.defineProperty(Game.rooms.W0N0.controller, 'level', { value: 2 });
  const store = Object.create(structure('storage').store, { getCapacity: { value: () => 8000000 } });
  Object.defineProperty(structure('storage'), 'store', { value: store });
  Game.time++;
  loop();
  Object.defineProperty(structure('constructedWall'), 'hitsMax', { value: 300000000 });
  Game.time++;
  loop();
  return { frames, refusals, fetched, marketReads, logs, visuals, raw, segments: Object.keys(segments).length };
}";

#[test]
fn bridge_js_survives_driver_limits_and_rereads_what_changes() {
    use simd_json::{json, prelude::*};

    let id = |n: u64| format!("{:024x}", 0x5a00_0000 + n);
    let scenario = json!({
        "time": 100, "flags": [],
        "users": [{ "_id": "u1", "username": "alice" }],
        "rooms": [{ "name": "W0N0", "terrain": "0".repeat(2500), "objects": [
            { "_id": id(1), "type": "controller", "user": "u1", "level": 1, "progress": 0, "x": 5, "y": 5 },
            { "_id": id(2), "type": "spawn", "name": "S", "user": "u1", "x": 9, "y": 9, "off": false,
              "store": { "energy": 300 }, "storeCapacityResource": { "energy": 300 }, "hits": 5000, "hitsMax": 5000 },
            { "_id": id(3), "type": "constructedWall", "x": 11, "y": 9, "hits": 1000, "hitsMax": 0 },
            { "_id": id(4), "type": "storage", "user": "u1", "x": 13, "y": 9, "hits": 10000, "hitsMax": 10000,
              "store": { "energy": 5 }, "storeCapacity": 1_000_000 },
            { "_id": id(5), "type": "portal", "x": 15, "y": 9, "destination": { "shard": "shard1", "room": "W1N1" } },
        ] }]
    });
    let home: RoomName = "W0N0".parse().unwrap();
    let spawn = Intent::Spawn {
        actor: id(2).parse().unwrap(),
        action: SpawnAction::SpawnCreep {
            name: "n1".into(),
            body: vec![BodyPartType::Move],
            directions: None,
            energy_structures: None,
        },
    };
    let power_creep = PowerCreepGlobalAction::Spawn {
        name: "op".into(),
        power_spawn_id: id(2).parse().unwrap(),
        room: home,
    };
    let batch = TickBatch {
        intents: vec![(home, spawn)],
        global_intents: vec![GlobalIntent::PowerCreep(power_creep)],
        updated_segments: vec![(20, "tenth".into()), (21, "eleventh".into())],
        visuals: vec![(home.to_string(), "v".repeat(600 * 1024)), (home.to_string(), "ok".into())],
        ..TickBatch::default()
    };
    let mut bytes = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut bytes), &batch);
    let source = json!(include_str!("../../overtick-sdk/bridge.js")).encode();
    let probe = BRIDGE_LIMITS_PROBE
        .replace("__BRIDGE__", &source)
        .replace("__BATCH__", &format!("{bytes:?}"))
        .replace("__ORDERS__", &ChannelId::MarketOrders.as_i32().to_string());
    let report = oracle_report(&scenario, "u1", &probe);

    assert_eq!(report["refusals"], json!([0, 0, 0, 0]), "the spawn is refused");
    assert_eq!(report["fetched"], json!([-4, 4]));
    assert_eq!(report["marketReads"], json!(1), "read once for both fetches");
    assert_eq!(report["raw"], json!("v1;not json"));
    assert_eq!(report["segments"], json!(10));
    assert_eq!(report["visuals"], json!(["ok"]));
    assert_eq!(report["logs"].as_array().unwrap().len(), 2, "{:?}", report["logs"]);

    let mut cache = FrameCache::default();
    let seen: Vec<_> = report["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            let frame: Vec<u8> =
                frame.as_array().unwrap().iter().map(|b| b.as_u8().unwrap()).collect();
            let (frame, _) =
                decode_tick_frame_cached(&frame, &mut Vec::new(), Some(&mut cache)).unwrap();
            let room = &frame.rooms[&home];
            let of = |n| room.structures.iter().find(|s| s.id == id(n).parse().unwrap());
            let capacity = of(4).unwrap().store.capacity_for(ResourceType::Energy);
            (of(3).unwrap().hits_max, capacity, of(5).is_none())
        })
        .collect();
    let claimed = Some(8_000_000);
    assert_eq!(
        seen,
        [(0, Some(1_000_000), true), (0, claimed, true), (300_000_000, claimed, true)]
    );
}

/// Runs the bridge around a guest that flushes `__BATCH__` each tick. From the second on, the first
/// structure is gone.
const BRIDGE_IDS_PROBE: &str = r"function() {
  Object.assign(globalThis, { Game, CONTROLLER_STRUCTURES, RawMemory: { get: () => '', segments: {} } });
  const batch = Uint8Array.from(__BATCH__);
  const frames = [], moves = [];
  Creep.prototype.move = function (direction) {
    moves.push([this.id, direction]);
    return 0;
  };
  const { find } = Room.prototype;
  Room.prototype.find = function (type) {
    const all = find.call(this, type);
    return type === FIND_STRUCTURES && frames.length > 0 ? all.slice(1) : all;
  };
  WebAssembly.Instance = function (_, { overtick }) {
    const memory = new WebAssembly.Memory({ initial: 4 });
    const overtick_tick = (ptr, len) => {
      frames.push(Array.from(new Uint8Array(memory.buffer, ptr, len)));
      new Uint8Array(memory.buffer).set(batch, 1 << 16);
      overtick.flush_batch(1 << 16, batch.length, 0, 1024);
      return 0;
    };
    return { exports: { memory, overtick_alloc: () => 0, overtick_tick } };
  };
  const module = { exports: {} };
  new Function('module', __BRIDGE__)(module);
  const loop = module.exports.createBridge(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]), { eventMask: 0 });
  for (let i = 0; i < 3; i++, Game.time++) loop();
  return { frames, moves };
}";

#[test]
fn bridge_js_tells_objects_apart() {
    use simd_json::{json, prelude::*};

    // The low 32 bits of the first three agree, and private servers have shorter ids.
    let creeps = [
        "5a0000010000000000000001",
        "5a0000020000000000000001",
        "100000000000001",
        "0b0000000000002",
        "5a0000010000000000000003",
    ];
    let walls =
        ["5a00000100000000000000a1", "5a00000100000000000000a2", "5a00000100000000000000a3"];
    let mut objects: Vec<_> = (1u8..)
        .zip(creeps)
        .map(|(x, id)| {
            json!({ "_id": id, "type": "creep", "user": "u1", "name": id, "x": x, "y": 5, "hits": 100,
                    "hitsMax": 100, "body": [{ "type": "move", "hits": 100 }], "store": {}, "ageTime": 900 })
        })
        .collect();
    objects.extend((1u8..).zip(walls).map(
        |(x, id)| json!({ "_id": id, "type": "constructedWall", "x": x, "y": 9, "hits": 10 * u32::from(x), "hitsMax": 100 }),
    ));
    let scenario = json!({
        "time": 100, "flags": [],
        "users": [{ "_id": "u1", "username": "alice" }],
        "rooms": [{ "name": "W0N0", "terrain": "0".repeat(2500), "objects": objects }]
    });
    let home: RoomName = "W0N0".parse().unwrap();
    let step = |id: &str, dir| Intent::Creep {
        actor: id.parse().unwrap(),
        action: overtick_types::CreepAction::Move(overtick_types::Direction::from_u8(dir).unwrap()),
    };
    let batch = TickBatch {
        intents: (1u8..).zip(creeps).map(|(dir, id)| (home, step(id, dir))).collect(),
        ..TickBatch::default()
    };
    let mut bytes = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut bytes), &batch);
    let source = json!(include_str!("../../overtick-sdk/bridge.js")).encode();
    let probe =
        BRIDGE_IDS_PROBE.replace("__BRIDGE__", &source).replace("__BATCH__", &format!("{bytes:?}"));
    let report = oracle_report(&scenario, "u1", &probe);

    let want = (1u8..).zip(creeps).map(|(dir, id)| json!([id, dir])).cycle().take(3 * creeps.len());
    assert_eq!(report["moves"], json!(want.collect::<Vec<_>>()));
    let mut cache = FrameCache::default();
    for (tick, frame) in report["frames"].as_array().unwrap().iter().enumerate() {
        let frame: Vec<u8> = frame.as_array().unwrap().iter().map(|b| b.as_u8().unwrap()).collect();
        let (frame, _) =
            decode_tick_frame_cached(&frame, &mut Vec::new(), Some(&mut cache)).unwrap();
        let seen: Vec<_> =
            frame.rooms[&home].structures.iter().map(|s| (s.id, s.pos.x(), s.hits)).collect();
        let want: Vec<_> = (1u8..)
            .zip(walls)
            .skip(usize::from(tick > 0))
            .map(|(x, id)| (id.parse().unwrap(), x, 10 * u32::from(x)))
            .collect();
        assert_eq!(seen, want, "tick {tick}");
    }
}

#[test]
fn spawn_tick_store_matches_official_engine() {
    use simd_json::json;

    let scenario = json!({
        "time": 100,
        "users": [{ "_id": "u1", "username": "alice" }],
        "flags": [],
        "rooms": [{
            "name": "W0N0", "terrain": "0".repeat(2500),
            "objects": [{
                "_id": "000000000000000000000001", "type": "spawn", "name": "Home",
                "x": 25, "y": 25, "user": "u1", "hits": SPAWN_HITS, "hitsMax": SPAWN_HITS,
                "store": { "energy": SPAWN_ENERGY_CAPACITY },
                "storeCapacityResource": { "energy": SPAWN_ENERGY_CAPACITY }
            }]
        }]
    });
    for method in ["spawnCreep", "createCreep"] {
        let probe = format!(
            r"function() {{
              Game.spawns.Home.{method}([MOVE, CARRY], 'hauler');
              const c = Game.creeps.hauler;
              return {{
                carry: c.carry, carryCapacity: c.carryCapacity,
                used: c.store.getUsedCapacity(),
                capacity: c.store.getCapacity(), free: c.store.getFreeCapacity(),
                energyCapacity: c.store.getCapacity(RESOURCE_ENERGY),
                energyFree: c.store.getFreeCapacity(RESOURCE_ENERGY),
              }};
            }}"
        );
        let (ours, official) = v8_and_oracle_reports(&scenario, "u1", &probe);
        assert_eq!(ours, official, "{method}");
    }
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
    let names = ["A", "B", "C", "D", "E", "F", "G", "H"];
    for name in names {
        world.flags.insert(
            (user, name.into()),
            overtick_types::Flag {
                name: name.into(),
                owner: user,
                room,
                pos: Pos::new(5, 5).unwrap(),
                color: overtick_types::Color::White,
                secondary_color: overtick_types::Color::White,
            },
        );
    }
    // A busy machine makes a call slower, but not each time.
    let src = r#"
    module.exports.loop = function() {
      let least = Infinity;
      const codes = Object.values(Game.flags).map(flag => {
        const t = Game.cpu.getUsed(), code = flag.setPosition(60, 6);
        least = Math.min(least, Game.cpu.getUsed() - t);
        return code;
      });
      console.log(JSON.stringify([codes, least >= 0.4 && least < 0.6]));
    };
    "#;
    let res = run_js(&world, user, src);
    assert_eq!(res.output.logs, vec!["[[0,0,0,0,0,0,0,0],true]"]);
    world.step_with_global(&res.intents, &res.global_intents);
    assert!(names.iter().all(|&name| !world.flags.contains_key(&(user, name.into()))));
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
      // getUsed includes wall time; the least of five runs drops a scheduling spike.
      const cpu = (f) => {
        let least = Infinity;
        for (let i = 0; i < 5; i++) { const t = Game.cpu.getUsed(); f(); least = Math.min(least, Game.cpu.getUsed() - t); }
        return least;
      };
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

#[test]
fn a_bot_that_overwrites_constants_does_not_change_the_rules() {
    use overtick_types::constants::{
        MEMORY_SEGMENT_COUNT, MEMORY_SEGMENTS_PER_TICK, POWER_CREEP_CARRY,
    };

    let source = r"
Object.assign(globalThis, {
  MAX_CREEP_SIZE: 1, BODYPART_COST: undefined, COLORS_ALL: [], CONSTRUCTION_COST: undefined, BODYPARTS_ALL: [], GCL_POW: 9, POWER_LEVEL_MULTIPLY: 9,
});
CONTROLLER_LEVELS[1] = 7;
CONTROLLER_STRUCTURES.spawn[1] = 0;
module.exports.loop = () => {
  const spawn = Object.values(Game.spawns)[0];
  console.log([
    spawn.isActive(), spawn.room.controller.progressTotal,
    spawn.spawnCreep([MOVE, MOVE], 'n', { dryRun: true }), spawn.spawnCreep(['toString'], 'n', { dryRun: true }),
    spawn.room.createConstructionSite(40, 40, 'road'), spawn.room.createConstructionSite(41, 40, 'toString'),
    spawn.room.createFlag(5, 5, 'f'), Game.gcl.progressTotal, Game.gpl.progressTotal,
  ].join());
};";
    let modules = BTreeMap::from([("main".to_owned(), source.to_owned())]);
    let mut bot = V8BotInstance::new(&modules, V8SandboxConfig::default()).unwrap();
    let (world, user) = runtime_parity_world(100);
    let logs = bot.run_tick(&world, user).unwrap().output.logs;
    assert_eq!(logs, ["true,200,0,-10,0,-10,f,1000000,1000"]);

    let shim = include_str!("../src/shim.js");
    for (name, value) in [
        ("MEMORY_SEGMENT_COUNT", MEMORY_SEGMENT_COUNT),
        ("MEMORY_SEGMENTS_PER_TICK", MEMORY_SEGMENTS_PER_TICK),
        ("POWER_CREEP_CARRY", POWER_CREEP_CARRY as usize),
    ] {
        assert!(shim.contains(&format!("\nconst {name} = {value};\n")), "{name}");
    }
}

#[test]
fn stores_and_segments_have_the_corner_cases_of_the_official_ones() {
    let main = r#"'use strict'; module.exports.loop = () => {
      const store = new Store({ store: { energy: 5 }, storeCapacity: 50 });
      Store.prototype.getUsedCapacity = () => 777;
      store.getCapacity = () => 777;
      const { getCapacity } = store;
      console.log(['energy', 'H'].map(store.getUsedCapacity), getCapacity(), store.getFreeCapacity());
      if (Game.time === 1) RawMemory.setActiveSegments([3]);
      if (Game.time === 3) RawMemory.segments[5] = undefined;
    };"#;
    let mut bot = V8BotInstance::from_main_js(main, V8SandboxConfig::default()).unwrap();
    let mut world = World::new(1);
    world.register_user(UserId(1), "alice");
    let mut run = |time| {
        world.time = time;
        bot.run_tick(&world, UserId(1)).unwrap()
    };
    assert_eq!(run(1).output.logs, ["5,0 50 45"]);
    assert_eq!(run(2).output.segments, [(3, String::new())].into());
    assert!(matches!(run(3).outcome, V8TickOutcome::Exception(_)));
}

#[test]
fn a_subclass_of_a_game_class_keeps_its_type() {
    let (world, user) = runtime_parity_world(1);
    let result = run_js(
        &world,
        user,
        "class Miner extends Creep {
           constructor(creep) { super(creep.id); this.job = 'mine'; }
           work() { return this.name + this.pos.x + this.job + this.move(TOP); }
         }
         class Base extends Room { size() { return this.find('' + FIND_MY_CREEPS).length; } }
         module.exports.loop = () => {
           const { mover } = Game.creeps;
           const miner = new Miner(mover);
           const base = new Base(mover.room.name);
           console.log(miner.work(), miner instanceof Miner, mover.job, mover instanceof Miner);
           console.log(base.size(), base.name === mover.room.name, new Creep(mover.id) === mover);
           class Any extends Structure { get kind() { return 'any ' + this.structureType; } }
           console.log(new Any(mover.room.controller.id).kind, new Structure(mover.id).name);
         };",
    );
    assert_eq!(result.outcome, V8TickOutcome::Ok);
    let x =
        world.rooms.values().flat_map(|r| &r.creeps).find(|c| c.name == "mover").unwrap().pos.x();
    assert_eq!(
        result.output.logs,
        [
            format!("mover{x}mine0 true undefined false"),
            "2 true true".into(),
            "any controller mover".into()
        ]
    );
}

#[test]
fn a_flag_and_a_power_creep_can_be_made_as_officially() {
    let (mut world, user) = runtime_parity_world(1);
    let account = overtick_types::PowerCreepAccount {
        id: ObjId::from_u64(777),
        name: "op".into(),
        owner: user,
        class: overtick_types::PowerClass::Operator,
        level: 0,
        hits_max: 1000,
        store_capacity: 100,
        powers: BTreeMap::new(),
        spawn_cooldown_time: None,
        delete_time: None,
        room: None,
    };
    world.power_creeps.insert(account.id, account);
    let result = run_js(
        &world,
        user,
        "class Goal extends Flag { get kind() { return 'goal'; } }
         class Op extends PowerCreep { get name() { return 'mine'; } }
         module.exports.loop = () => {
           const goal = new Goal('f', COLOR_RED, 0, 'W1N1', '3', 4);
           console.log(goal.kind, goal.name, goal.color, goal.secondaryColor, goal.pos);
           const op = new Op(Game.powerCreeps.op.id);
           console.log(op.name, op.level, op.className, op instanceof Op);
         };",
    );
    assert_eq!(result.outcome, V8TickOutcome::Ok);
    let logs = ["goal f 1 1 [room W1N1 pos 3,4]", "mine 0 operator true"];
    assert_eq!(result.output.logs, logs);
}

#[test]
fn errors_name_the_module_and_its_line() {
    let (world, user) = runtime_parity_world(1);
    let thrown = run_js(&world, user, "\n\nmodule.exports.loop = () => { throw new Error('x'); };");
    let V8TickOutcome::Exception(error) = thrown.outcome else { panic!("no error") };
    assert!(error.contains("(main:3:37)"), "{error}");
    let broken = run_js(&world, user, "var a = 1;\nvar b = ;");
    let V8TickOutcome::Exception(error) = broken.outcome else { panic!("no error") };
    assert_eq!(error, "SyntaxError: Unexpected token ';' [main:2:9]");
}

/// As isolated-vm does, for a promise that still has no handler when the tick is over.
#[test]
fn a_promise_that_fails_unhandled_fails_the_tick() {
    let (world, user) = runtime_parity_world(1);
    let run = |body: &str| {
        let move_up = "Game.creeps.mover.move(TOP);";
        run_js(&world, user, &format!("module.exports.loop = async () => {{ {move_up} {body} }};"))
    };
    for body in ["throw new Error('late');", "await null; throw new Error('late');"] {
        let result = run(body);
        let V8TickOutcome::Exception(error) = result.outcome else { panic!("no error") };
        assert!(error.starts_with("Error: late"), "{error}");
        assert!(result.intents.is_empty());
    }
    let handled = "const p = Promise.reject(1); await null; try { await p } catch {}";
    assert_eq!(run(handled).outcome, V8TickOutcome::Ok);
    let endless = run("Promise.reject(1); for (;;);");
    assert_eq!(endless.outcome, V8TickOutcome::TimedOut);
    assert!(endless.cpu_bucket < 10_000.0);
}

#[test]
fn work_after_the_loop_is_limited_and_billed() {
    let (world, user) = runtime_parity_world(1);
    let endless = "module.exports.loop = () => { Memory.toJSON = () => { for (;;); }; };";
    let started = Instant::now();
    let result = run_js(&world, user, endless);
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(result.outcome, V8TickOutcome::TimedOut);
    assert!(result.cpu_bucket < 9_500.0, "{}", result.cpu_bucket);
}

#[test]
fn a_bot_may_replace_lodash_but_not_what_is_fixed_officially() {
    let (world, user) = runtime_parity_world(1);
    let result = run_js(
        &world,
        user,
        "_.filter = () => [1, 2, 3];
         global._ = {};
         module.exports.loop = () => {
           const { mover } = Game.creeps;
           console.log(mover.room.find(FIND_CREEPS, { filter: { name: 'mover' } }).length);
           const fixed = (o, key) => !Object.getOwnPropertyDescriptor(o, key).configurable;
           console.log(['x', 'y', 'roomName'].every((key) => fixed(RoomPosition.prototype, key)),
             [Creep, Room, Flag, StructureSpawn].every((type) => fixed(type.prototype, 'memory')));
         };",
    );
    assert_eq!(result.output.logs, ["1", "true true"]);
}
