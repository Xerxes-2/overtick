#![cfg(feature = "replay")]
#![allow(clippy::unwrap_used)]

use std::{path::Path, process::Command, sync::Arc};

use overtick_blackbox::{
    reassemble::Reassembler,
    replay::{ReplayOptions, replay_parquet},
    schema::{TickRow, encode_ticks_parquet},
};
use overtick_engine::{RoomState, World, WorldSnapshot};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine};
use overtick_types::{BodyPartType, Color, Creep, Flag, ObjId, Pos, RoomName, Terrain, UserId};
use overtick_wire::record::{RECORD_FLAG_PANICKED, decode_record_packet, encode_record_packet};

#[test]
fn replay_restarts_and_dies_with_the_bot_and_names_rooms_without_terrain() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let target = root.join("target/wasm-fixtures");
    let status = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown", "--manifest-path"])
        .arg(root.join("overtick-runtime-wasm/fixtures/colony-bot/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());
    let wasm = target.join("wasm32-unknown-unknown/release/colony_bot.wasm");

    let (user, home) = (UserId(1), "W0N0".parse::<RoomName>().unwrap());
    let mut world = World::new(101);
    world.register_user(user, "me");
    let mut room = RoomState::empty(home, Terrain::plain());
    let at = Pos::new(10, 20).unwrap();
    room.creeps.push(Creep::new(ObjId::from_u64(5), "w", user, at, &[BodyPartType::Move]));
    world.insert_room(room);
    let (color, secondary_color) = (Color::Red, Color::Red);
    let flag = Flag { name: "f".into(), owner: user, room: home, pos: at, color, secondary_color };
    world.flags.insert((user, "f".into()), flag);
    let module = WasmEngine::new().unwrap().compile(&std::fs::read(&wasm).unwrap()).unwrap();
    let mut bot = module.instantiate(SandboxConfig::default()).unwrap();
    let mut reassembler = Reassembler::new();
    let mut rows = Vec::new();
    for time in 101..=112 {
        world.time = time;
        if time == 104 {
            bot = module.instantiate(SandboxConfig::default()).unwrap();
        }
        if time == 108 {
            let bomb = Creep::new(ObjId::from_u64(6), "boom", user, at, &[BodyPartType::Move]);
            world.rooms.get_mut(&home).unwrap().creeps.push(bomb);
        }
        // It counts its ticks, and writes the count to Memory.
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, b"record");
        let output = bot.run_snapshot(&snapshot).unwrap().output;
        let visual = &output.visuals[&home.to_string()];
        rows.extend(reassembler.feed_visual_text(visual, 0).unwrap().into_iter().map(Arc::new));
        world.rooms.get_mut(&home).unwrap().creeps.truncate(1);
    }

    let input = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay.parquet");
    let replay = |rows: &[_]| {
        std::fs::write(&input, encode_ticks_parquet(rows).unwrap()).unwrap();
        let opts = ReplayOptions { capture_logs: true, ..ReplayOptions::default() };
        replay_parquet(&wasm, &input, &opts).unwrap()
    };
    let whole = replay(&rows);
    assert_eq!((whole.ticks, whole.mismatches), (12, vec![]));
    assert_eq!(whole.without_terrain, []);
    let died: Vec<_> = whole.details.iter().filter(|d| d.hashes.actual_panic).collect();
    assert_eq!(died.iter().map(|d| d.hashes.tick).collect::<Vec<_>>(), [108]);
    assert!(died[0].logs[0].ends_with("boom after 5 ticks, 1 flags"), "{:?}", died[0].logs);

    let mut packet = decode_record_packet(&rows[7].packet).unwrap();
    assert!(packet.is_panicked());
    packet.flags &= !RECORD_FLAG_PANICKED;
    let mut survived = TickRow::clone(&rows[7]);
    survived.packet.clear();
    encode_record_packet(&packet, &mut survived.packet);
    rows[7] = Arc::new(survived);
    let stopped = replay(&rows);
    assert_eq!((stopped.ticks, stopped.died_at, stopped.mismatches.len()), (8, Some(108), 1));

    let from_keyframe = replay(&rows[9..]);
    assert_eq!((from_keyframe.ticks, from_keyframe.without_terrain), (3, vec![home]));
}
