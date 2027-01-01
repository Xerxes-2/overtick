#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(unreachable_pub)]
#[path = "../fixtures/colony-bot/src/lib.rs"]
mod colony_bot;

use std::{path::Path, process::Command, sync::OnceLock};

use colony_bot::ColonyBot;
use overtick_engine::{RoomState, SimRunner, World, WorldSnapshot};
use overtick_runtime_wasm::{SandboxConfig, TickOutcome, WasmEngine};
use overtick_sdk::{NativeBotAdapter, NativeReadBackend, WorldView};
use overtick_types::{
    BodyPart, BodyPartType, Creep, ErrorCode, Intent, ObjId, Pos, ResourceType, RoomName, Source,
    Store, Structure, StructureData, Terrain, TileTerrain, UserId,
    constants::{CONTROLLER_DOWNGRADE, SOURCE_ENERGY_CAPACITY, SPAWN_ENERGY_CAPACITY, SPAWN_HITS},
};
use overtick_wire::{
    TickBatch,
    codec::Writer,
    intent::encode_tick_batch,
    record::{RECORD_FLAG_COLD_START, RECORD_FLAG_KEYFRAME, parse_visual_line},
};

fn build_fixture(name: &str) -> Vec<u8> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target_dir = crate_dir.join("../target/wasm-fixtures");
    let status = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown", "--manifest-path"])
        .arg(crate_dir.join("fixtures").join(name).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .status()
        .expect("cargo build wasm32 fixture failed to spawn");
    assert!(status.success(), "cargo build wasm32 {name} failed");
    let file = format!("wasm32-unknown-unknown/release/{}.wasm", name.replace('-', "_"));
    std::fs::read(target_dir.join(file)).unwrap()
}

fn build_colony_bot_wasm() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| build_fixture("colony-bot"))
}

fn make_test_world() -> (World, RoomName, RoomName, UserId) {
    let user = UserId(1);
    let enemy = UserId(2);
    let home: RoomName = "W0N0".parse().unwrap();
    let hidden: RoomName = "E0N0".parse().unwrap();

    let mut terrain = Terrain::plain();
    for y in 16..=24 {
        terrain.set(Pos::new(22, y).unwrap(), TileTerrain::Wall);
    }

    let mut room = RoomState::empty(home, terrain);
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
        pos: Pos::new(30, 20).unwrap(),
        owner: Some(user),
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

    // Non-visible enemy room with distinctive swamp terrain to test vision isolation
    // and static terrain queries.
    let mut hidden_terrain = Terrain::plain();
    hidden_terrain.set(Pos::new(10, 10).unwrap(), TileTerrain::Swamp);
    let mut hidden_room = RoomState::empty(hidden, hidden_terrain);
    hidden_room.creeps.push(Creep {
        id: ObjId::from_u64(99),
        name: "enemy1".into(),
        owner: enemy,
        pos: Pos::new(10, 10).unwrap(),
        body: vec![BodyPart::fresh(BodyPartType::Move)],
        hits: 100,
        hits_max: 100,
        fatigue: 0,
        store: Store::default(),
        age_time: Some(1500),
        spawning: false,
        say: None,
        stronghold_id: None,
        user_summoned: None,
    });

    let mut world = World::new(100);
    world.register_user(user, "p1");
    world.register_user(enemy, "enemy");
    world.insert_room(room);
    world.insert_room(hidden_room);
    (world, home, hidden, user)
}

#[test]
fn native_and_wasm_colony_bots_are_bit_exact_over_500_ticks() {
    let wasm_bytes = build_colony_bot_wasm();
    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(wasm_bytes).unwrap();

    let (native_world, home, hidden, user) = make_test_world();
    let wasm_world = native_world.clone();

    let mut native_runner = SimRunner::new(native_world);
    native_runner.seat_bot(user, "p1", Box::new(NativeBotAdapter::new(ColonyBot::default())));

    let mut wasm_runner = SimRunner::new(wasm_world);
    let wasm_bot = module.instantiate(SandboxConfig::default()).unwrap();
    wasm_runner.seat_bot(user, "p1", Box::new(wasm_bot));

    native_runner.run_ticks(500);
    wasm_runner.run_ticks(500);

    // Exact bit-for-bit parity across all rooms, entities, events, and GCL!
    assert_eq!(native_runner.world().time, wasm_runner.world().time);
    assert_eq!(native_runner.world().users, wasm_runner.world().users);
    assert_eq!(native_runner.world().rooms, wasm_runner.world().rooms);

    // Confirm real gameplay progress: RCL 2 reached and hidden room untouched.
    let ctrl = wasm_runner.world().rooms[&home].controller().unwrap();
    match ctrl.data {
        StructureData::Controller { level, .. } => assert_eq!(level, 2, "expected RCL 2"),
        _ => panic!("expected controller"),
    }
    assert_eq!(wasm_runner.world().rooms[&hidden].creeps.len(), 1);
}

#[test]
fn a_raw_wasm_reads_the_status_of_any_room() {
    let module = WasmEngine::new().unwrap().compile(build_colony_bot_wasm()).unwrap();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
    let (world, home, _, user) = make_test_world();
    assert_eq!(home.to_string(), "W0N0");
    let snapshot = WorldSnapshot::for_user_with_memory(&world, user, b"status");
    let logs = bot.run_snapshot(&snapshot).unwrap().output.logs;
    assert_eq!(logs[..2], ["W0N0 Some(Normal)", "W99N99 Some(Closed)"]);
}

#[test]
fn wasm_tick_bills_intents_and_captures_logs() {
    let wasm_bytes = build_colony_bot_wasm();
    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(wasm_bytes).unwrap();
    let (world, _home, _hidden, user) = make_test_world();

    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();

    let res = bot.run_tick(&world, user).unwrap();

    assert_eq!(res.outcome, TickOutcome::Ok);
    assert_eq!(res.accepted_intents, 1);
    assert_eq!(res.output.logs, vec!["colony online"]);
    let charge = res.cpu_used - res.compute_ms;
    assert!(res.compute_ms > 0.0 && (0.19..0.3).contains(&charge), "0.2 for the intent: {charge}");
}

/// Encodes a minimal valid Wasm module importing `overtick.*` and exporting `memory`,
/// `overtick_alloc`, and `overtick_tick` with the given function body instructions for `overtick_tick`.
fn build_minimal_wasm(tick_body: &[u8]) -> Vec<u8> {
    build_wasm(tick_body, &[1, 0x70, 0x00, 0], &[1, 0x00, 1])
}

fn build_wasm(tick_body: &[u8], tables: &[u8], memories: &[u8]) -> Vec<u8> {
    fn push_vec(out: &mut Vec<u8>, bytes: &[u8]) {
        push_uleb(out, bytes.len() as u32);
        out.extend_from_slice(bytes);
    }
    fn push_uleb(out: &mut Vec<u8>, mut v: u32) {
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }
    fn push_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
        out.push(id);
        push_vec(out, payload);
    }

    let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

    // Type section (id 1):
    // type 0: (i32) -> i32                      [overtick_alloc]
    // type 1: (i32, i32) -> i32                 [overtick_tick]
    // type 2: (i32, i32, i32) -> i32            [get_terrain]
    // type 3: () -> f64                         [cpu_used]
    // type 4: (i32, i32) -> ()                  [log]
    // type 5: (i32, i32, i32, i32) -> i32       [flush_batch]
    let mut types = Vec::new();
    push_uleb(&mut types, 6);
    types.extend_from_slice(&[0x60, 1, 0x7f, 1, 0x7f]);
    types.extend_from_slice(&[0x60, 2, 0x7f, 0x7f, 1, 0x7f]);
    types.extend_from_slice(&[0x60, 3, 0x7f, 0x7f, 0x7f, 1, 0x7f]);
    types.extend_from_slice(&[0x60, 0, 1, 0x7c]);
    types.extend_from_slice(&[0x60, 2, 0x7f, 0x7f, 0]);
    types.extend_from_slice(&[0x60, 4, 0x7f, 0x7f, 0x7f, 0x7f, 1, 0x7f]);
    push_section(&mut wasm, 1, &types);

    // Import section (id 2): 4 host functions (indices 0..4)
    let mut imports = Vec::new();
    push_uleb(&mut imports, 4);
    for (name, ty_idx) in [("flush_batch", 5u8), ("get_terrain", 2), ("cpu_used", 3), ("log", 4)] {
        push_vec(&mut imports, b"overtick");
        push_vec(&mut imports, name.as_bytes());
        imports.push(0x00); // func import
        imports.push(ty_idx);
    }
    push_section(&mut wasm, 2, &imports);

    // Function section (id 3): func 4 = overtick_alloc (type 0), func 5 = overtick_tick (type 1)
    let mut funcs = Vec::new();
    push_uleb(&mut funcs, 2);
    funcs.push(0);
    funcs.push(1);
    push_section(&mut wasm, 3, &funcs);

    push_section(&mut wasm, 4, tables);
    push_section(&mut wasm, 5, memories);

    // Export section (id 7): memory, overtick_alloc, overtick_tick
    let mut exports = Vec::new();
    push_uleb(&mut exports, 3);
    push_vec(&mut exports, b"memory");
    exports.extend_from_slice(&[0x02, 0]);
    push_vec(&mut exports, b"overtick_alloc");
    exports.extend_from_slice(&[0x00, 4]);
    push_vec(&mut exports, b"overtick_tick");
    exports.extend_from_slice(&[0x00, 5]);
    push_section(&mut wasm, 7, &exports);

    // Code section (id 10):
    // func 4 (overtick_alloc): returns fixed offset 1024 (`i32.const 1024`)
    let alloc_body = [0x00, 0x41, 0x80, 0x08, 0x0b];
    // func 5 (overtick_tick): 0 locals + tick_body + end
    let mut tick_fn = Vec::with_capacity(tick_body.len() + 2);
    tick_fn.push(0x00); // 0 locals
    tick_fn.extend_from_slice(tick_body);
    tick_fn.push(0x0b); // end

    let mut code = Vec::new();
    push_uleb(&mut code, 2);
    push_vec(&mut code, &alloc_body);
    push_vec(&mut code, &tick_fn);
    push_section(&mut wasm, 10, &code);

    wasm
}

#[test]
fn an_endless_loop_times_out() {
    let wasm = build_minimal_wasm(&[0x03, 0x40, 0x0c, 0x00, 0x0b, 0x41, 0x00]);
    let engine = WasmEngine::new().unwrap();
    let mut bot = engine.compile(&wasm).unwrap().instantiate(SandboxConfig::default()).unwrap();
    bot.set_cpu_bucket(0.0);
    let (world, _home, _hidden, user) = make_test_world();

    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::TimedOut);
    assert!(res.cpu_used >= 25.0, "stopped after {} ms", res.cpu_used);
}

#[test]
fn memory_limit_blocks_oom_growth() {
    // memory.grow(512 pages = 32 MiB) -> returns -1 cleanly when capped at 2 MiB
    // Return that i32 directly from overtick_tick to observe it as GuestError(-1).
    let body = [
        0x41, 0x80, 0x04, // i32.const 512
        0x40, 0x00, // memory.grow 0
    ];
    let wasm = build_minimal_wasm(&body);

    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(&wasm).unwrap();
    let cfg = SandboxConfig { max_memory_bytes: 2 * 1024 * 1024, ..SandboxConfig::default() };
    let mut bot = module.instantiate(cfg).unwrap();
    let (world, _home, _hidden, user) = make_test_world();

    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::GuestError(-1));
}

#[test]
fn tables_and_further_memories_are_limited_too() {
    let engine = WasmEngine::new().unwrap();
    let (world, _home, _hidden, user) = make_test_world();
    for (elements, outcome) in
        [([0x80, 0x80, 0x10], TickOutcome::Ok), ([0x81, 0x80, 0x10], TickOutcome::GuestError(-1))]
    {
        // table.grow 0 (ref.null func) (i32.const elements): the old size, 0, or -1.
        let mut body = vec![0xd0, 0x70, 0x41];
        body.extend(elements);
        body.extend([0xfc, 0x0f, 0x00]);
        let module = engine.compile(&build_minimal_wasm(&body)).unwrap();
        let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
        assert_eq!(bot.run_tick(&world, user).unwrap().outcome, outcome);
    }

    let table = [0x70, 0x00, 0];
    let four_tables = [&[4][..], &table.repeat(4)].concat();
    let five_tables = [&[5][..], &table.repeat(5)].concat();
    let one_memory = [1, 0x00, 1];
    for (tables, memories, starts) in [
        (&four_tables, &one_memory[..], true),
        (&five_tables, &one_memory[..], false),
        (&four_tables, &[2, 0x00, 1, 0x00, 1][..], false),
    ] {
        let module = engine.compile(&build_wasm(&[0x41, 0x00], tables, memories)).unwrap();
        assert_eq!(module.instantiate(SandboxConfig::default()).is_ok(), starts);
    }
}

#[test]
fn vision_isolation_rejects_hidden_room_intent_and_allows_static_terrain() {
    // 1. Calls get_terrain(hidden.wx, hidden.wy, 0) -> expects 1 (found)
    // 2. Calls flush_batch(700, len, 4000, 256) with an intent targeting hidden room E0N0
    //    -> reads the first refusal's ErrorCode (i8 at offset 4008 = NotFound = -5).
    let (world, _home, hidden, user) = make_test_world();
    let batch = TickBatch {
        intents: vec![(
            hidden,
            Intent::Creep {
                actor: ObjId::from_u64(99),
                action: overtick_types::CreepAction::Suicide,
            },
        )],
        ..TickBatch::default()
    };
    let mut encoded = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut encoded), &batch);

    let mut body = Vec::new();
    for (i, &b) in encoded.iter().enumerate() {
        body.push(0x41);
        push_sleb(&mut body, 700 + i as i32);
        body.push(0x41);
        push_sleb(&mut body, i32::from(b));
        body.extend_from_slice(&[0x3a, 0x00, 0x00]);
    }
    body.push(0x41);
    push_sleb(&mut body, i32::from(hidden.wx));
    body.push(0x41);
    push_sleb(&mut body, i32::from(hidden.wy));
    body.extend_from_slice(&[0x41, 0x00, 0x10, 0x01]); // call get_terrain
    body.extend_from_slice(&[0x41, 0x01, 0x47, 0x04, 0x40]); // if != 1
    body.push(0x41);
    push_sleb(&mut body, -99);
    body.extend_from_slice(&[0x0f, 0x0b]);

    body.push(0x41);
    push_sleb(&mut body, 700);
    body.push(0x41);
    push_sleb(&mut body, encoded.len() as i32);
    body.push(0x41);
    push_sleb(&mut body, 4000);
    body.push(0x41);
    push_sleb(&mut body, 256);
    body.extend_from_slice(&[0x10, 0x00, 0x1a]); // call flush_batch; drop
    // Return refusal[0].code (signed i8 at 4000 + 8)
    body.push(0x41);
    push_sleb(&mut body, 4008);
    body.extend_from_slice(&[0x2c, 0x00, 0x00]); // i32.load8_s

    let wasm = build_minimal_wasm(&body);
    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(&wasm).unwrap();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();

    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::GuestError(i32::from(ErrorCode::NotFound.as_i8())));
    assert_eq!(res.accepted_intents, 0);
}

fn test_creep(id: u64, name: &str, owner: UserId) -> Creep {
    Creep {
        id: ObjId::from_u64(id),
        name: name.into(),
        owner,
        pos: Pos::new(26, 20).unwrap(),
        body: vec![BodyPart::fresh(BodyPartType::Move)],
        hits: 100,
        hits_max: 100,
        fatigue: 0,
        store: Store::default(),
        age_time: Some(1500),
        spawning: false,
        say: None,
        stronghold_id: None,
        user_summoned: None,
    }
}

#[test]
fn sdk_my_creeps_follow_creation_order_across_rooms() {
    // Official `Game.creeps` lists creeps by creation, not by room.
    let (mut world, home, other, user) = make_test_world();
    let first_room = *world.rooms.keys().next().unwrap();
    let second_room = if first_room == home { other } else { home };
    world.rooms.get_mut(&first_room).unwrap().creeps.push(test_creep(91, "late", user));
    world.rooms.get_mut(&second_room).unwrap().creeps.push(test_creep(90, "early", user));
    let snapshot = WorldSnapshot::for_user(&world, user);
    let backend = NativeReadBackend::new(&snapshot);
    let view = WorldView::new(&backend);
    assert_eq!(view.room_names().collect::<Vec<_>>(), [first_room, second_room]);
    assert_eq!(view.my_creeps().map(|c| c.name()).collect::<Vec<_>>(), ["early", "late"]);
    let order = view.own_order();
    let pos = |id| order.iter().position(|&o| o == ObjId::from_u64(id)).unwrap();
    assert!(pos(90) < pos(91));
}

#[test]
fn sdk_resource_names_are_official_and_never_invent_a_custom_one() {
    let (world, _home, _other, user) = make_test_world();
    let snapshot = WorldSnapshot::for_user(&world, user);
    let backend = NativeReadBackend::new(&snapshot);
    let view = WorldView::new(&backend);
    assert_eq!(view.resource_name(ResourceType::CatalyzedGhodiumAcid), Some("XGH2O"));
    assert_eq!(view.resource_name(ResourceType::Custom(0)), None);
    assert_eq!(view.resource_type("XGH2O"), Some(ResourceType::CatalyzedGhodiumAcid));
    assert_eq!(view.resource_type("thorium"), None);
    assert_eq!(view.resource_type("custom_0"), None);
}

/// A world whose home room holds the user's creep 50, and a guest body that flushes
/// `says` say intents for it (the flush result dropped).
fn say_flush_world_and_body(says: usize) -> (World, UserId, Vec<u8>) {
    let (mut world, home, _hidden, user) = make_test_world();
    world.rooms.get_mut(&home).unwrap().creeps.push(test_creep(50, "talker", user));
    let say = Intent::Creep {
        actor: ObjId::from_u64(50),
        action: overtick_types::CreepAction::Say { message: "hi".into(), is_public: true },
    };
    let batch = TickBatch { intents: vec![(home, say); says], ..TickBatch::default() };
    let mut encoded = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut encoded), &batch);

    let mut body = Vec::new();
    for (i, &b) in encoded.iter().enumerate() {
        body.push(0x41);
        push_sleb(&mut body, 700 + i as i32);
        body.push(0x41);
        push_sleb(&mut body, i32::from(b));
        body.extend_from_slice(&[0x3a, 0x00, 0x00]);
    }
    body.push(0x41);
    push_sleb(&mut body, 700);
    body.push(0x41);
    push_sleb(&mut body, encoded.len() as i32);
    body.push(0x41);
    push_sleb(&mut body, 4000);
    body.push(0x41);
    push_sleb(&mut body, 256);
    body.extend_from_slice(&[0x10, 0x00, 0x1a]); // call flush_batch; drop
    (world, user, body)
}

#[test]
fn guest_trap_keeps_the_intents_it_flushed() {
    // Officially an exception out of `loop()` still commits the intents already issued.
    let (world, user, mut body) = say_flush_world_and_body(1);
    body.push(0x00); // unreachable
    let wasm = build_minimal_wasm(&body);
    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(&wasm).unwrap();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();

    let res = bot.run_tick(&world, user).unwrap();
    assert!(matches!(res.outcome, TickOutcome::Trapped(_)));
    assert_eq!(res.accepted_intents, 1);
    assert_eq!(res.intents.values().map(Vec::len).sum::<usize>(), 1);
}

#[test]
fn panic_hook_reports_and_saves_what_the_bot_chooses() {
    let engine = WasmEngine::new().unwrap();
    let module = engine.compile(&build_fixture("panic-bot")).unwrap();
    let (world, _home, _hidden, user) = make_test_world();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();

    let res = bot.run_tick(&world, user).unwrap();
    assert!(matches!(res.outcome, TickOutcome::Trapped(_)));
    let [log] = &res.output.logs[..] else { panic!("one line, got {:?}", res.output.logs) };
    assert!(log.contains("src/lib.rs") && log.ends_with("boom at 100"), "{log}");
    let segments: Vec<_> = res.output.segments.iter().map(|(id, s)| (*id, s.as_str())).collect();
    assert_eq!(segments, [(1, "flushed"), (3, "saved")]);

    let short = SandboxConfig { max_log_bytes: 10, ..SandboxConfig::default() };
    let cut = module.instantiate(short).unwrap().run_tick(&world, user).unwrap();
    assert_eq!(cut.output.logs, [&log[..10]]);
}

#[test]
fn blackbox_records_every_tick_and_keyframes_when_due_or_asked() {
    let module = WasmEngine::new().unwrap().compile(build_colony_bot_wasm()).unwrap();
    let (mut world, home, _hidden, user) = make_test_world();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
    let mut keyframes = Vec::new();
    for time in 101..=111 {
        world.time = time;
        if time == 105 {
            bot.request_keyframe();
        }
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, b"record");
        let res = bot.run_snapshot(&snapshot).unwrap();
        let frame = parse_visual_line(&res.output.visuals[&home.to_string()]).unwrap();
        assert_eq!(frame.tick, time);
        assert_eq!(frame.flags & RECORD_FLAG_COLD_START != 0, time == 101);
        if frame.flags & RECORD_FLAG_KEYFRAME != 0 {
            keyframes.push(time);
        }
    }
    assert_eq!(keyframes, [101, 105, 110]);
}

#[test]
fn bucket_funds_tick_limit_and_follows_official_accounting() {
    let engine = WasmEngine::new().unwrap();
    let cfg = SandboxConfig::default();
    let (world, _home, _hidden, user) = make_test_world();

    // An idle tick banks `limit - ceil(used)`.
    let idle = engine.compile(&build_minimal_wasm(&[0x41, 0x00])).unwrap();
    let mut bot = idle.instantiate(cfg).unwrap();
    bot.set_cpu_bucket(3.0);
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::Ok);
    assert!((res.cpu_bucket - (3.0 + cfg.cpu_limit - res.cpu_used.ceil())).abs() < 1e-9);

    // A runaway tick may burn `min(bucket + limit, 500)` CPU; a timeout leaves the bucket alone.
    let spin =
        engine.compile(&build_minimal_wasm(&[0x03, 0x40, 0x0c, 0x00, 0x0b, 0x41, 0x00])).unwrap();
    let mut bot = spin.instantiate(cfg).unwrap();
    bot.set_cpu_bucket(60.0);
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::TimedOut);
    assert!(res.cpu_used >= 80.0, "the bucket funds time beyond `limit`");
    assert!((res.cpu_bucket - 60.0).abs() < 1e-9);

    // A negative bucket skips the tick and refills by `limit`.
    bot.set_cpu_bucket(-0.5);
    let res = bot.run_tick(&world, user).unwrap();
    assert_eq!(res.outcome, TickOutcome::BucketEmpty);
    assert!((res.cpu_bucket - (cfg.cpu_limit - 0.5)).abs() < 1e-9);
}

#[test]
fn wasm_instance_recovers_after_trap_instead_of_bricking() {
    let (mut world, _home, _hidden, user) = make_test_world();
    let engine = WasmEngine::new().unwrap();
    let failures = [
        (&[0x00][..], TickOutcome::Trapped(String::new())), // unreachable
        (&[0x03, 0x40, 0x0c, 0x00, 0x0b][..], TickOutcome::TimedOut), // loop { }
    ];
    for (fail, expected) in failures {
        // Fails while the low byte of `time` is 0 (after the 4-byte WIRE_MAGIC).
        let mut body = vec![0x20, 0x00, 0x2d, 0x00, 0x04, 0x45, 0x04, 0x40];
        body.extend_from_slice(fail);
        body.extend_from_slice(&[0x0b, 0x41, 0x00]);
        let module = engine.compile(&build_minimal_wasm(&body)).unwrap();
        let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
        bot.set_cpu_bucket(0.0);
        world.time = 0;
        let failed = bot.run_tick(&world, user).unwrap().outcome;
        assert_eq!(std::mem::discriminant(&failed), std::mem::discriminant(&expected));
        world.time = 1;
        assert_eq!(bot.run_tick(&world, user).unwrap().outcome, TickOutcome::Ok);
    }
}

fn push_sleb(out: &mut Vec<u8>, mut v: i32) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
}

#[test]
fn the_visuals_of_many_rooms_do_not_cost_a_bot_its_other_output() {
    let module = WasmEngine::new().unwrap().compile(build_colony_bot_wasm()).unwrap();
    let (mut world, home, _hidden, user) = make_test_world();
    let at = Pos::new(10, 10).unwrap();
    let painter = Creep::new(ObjId::from_u64(900), "painter", user, at, &[BodyPartType::Move]);
    world.rooms.get_mut(&home).unwrap().creeps.push(painter);
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
    let output = bot.run_snapshot(&WorldSnapshot::for_user(&world, user)).unwrap().output;
    let drawn: Vec<_> = output.visuals.values().map(String::len).collect();
    assert_eq!(drawn, [450 * 1024; 40]);
    assert_eq!(output.raw_memory.as_deref(), Some(&b"1"[..]));
}
