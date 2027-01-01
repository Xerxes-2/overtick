#![cfg(feature = "replay")]
#![allow(clippy::unwrap_used)]

use std::{
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
};

use overtick_blackbox::{
    inspect::TickFilter,
    reassemble::Reassembler,
    replay::{DiffOptions, ReplayOptions, diff_parquet, replay_parquet},
    schema::{TickRow, encode_ticks_parquet},
};
use overtick_engine::{RoomState, World, WorldSnapshot};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine};
use overtick_types::{BodyPartType, Color, Creep, Flag, ObjId, Pos, RoomName, Terrain, UserId};
use overtick_wire::{
    ChannelId,
    record::{
        RECORD_FLAG_COLD_START, RECORD_FLAG_PANICKED, RecordPacket, decode_record_packet,
        encode_record_packet,
    },
};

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

    let mut watched = Vec::new();
    let (mut watcher, mut parts) =
        (module.instantiate(SandboxConfig::default()).unwrap(), Reassembler::new());
    for time in 101..=112 {
        world.time = time;
        let snapshot = WorldSnapshot::for_user_with_memory(&world, user, b"watch");
        let output = watcher.run_snapshot(&snapshot).unwrap().output;
        let visual = &output.visuals[&home.to_string()];
        watched.extend(parts.feed_visual_text(visual, 0).unwrap().into_iter().map(Arc::new));
    }

    let input = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay.parquet");
    let replay_from = |rows: &[_], from| {
        std::fs::write(&input, encode_ticks_parquet(rows).unwrap()).unwrap();
        let tick = TickFilter { from, ..TickFilter::default() };
        let opts = ReplayOptions { tick, capture_logs: true, ..ReplayOptions::default() };
        replay_parquet(&wasm, &input, &opts).unwrap()
    };
    let replay = |rows: &[_]| replay_from(rows, None);
    let read_only = replay(&watched);
    assert_eq!((read_only.ticks, read_only.mismatches), (12, vec![]));
    let whole = replay(&rows);
    assert_eq!((whole.ticks, whole.mismatches), (12, vec![]));
    assert!(whole.missing.terrain.is_empty() && whole.missing.channels.is_empty());
    let died: Vec<_> = whole.details.iter().filter(|d| d.hashes.actual_panic).collect();
    assert_eq!(died.iter().map(|d| d.hashes.tick).collect::<Vec<_>>(), [108]);
    assert!(died[0].logs[0].ends_with("boom after 5 ticks, 1 flags"), "{:?}", died[0].logs);

    let from_keyframe = replay(&rows[9..]);
    assert_eq!((from_keyframe.ticks, from_keyframe.missing.terrain), (3, [home].into()));
    assert_eq!((whole.warm_start, from_keyframe.warm_start), (None, Some(110)));

    let mut without_flags = rows.clone();
    edit_packet(&mut without_flags[7], |p| p.channels.retain(|(ch, _)| *ch != ChannelId::Flags));
    assert_eq!(replay(&without_flags).missing.channels, [ChannelId::Flags].into());

    // As if the recorded bot had lived through 108 and, at first, started again at 109.
    assert!(clear_flags(&mut rows[7], RECORD_FLAG_PANICKED));
    let restarted = replay(&rows);
    assert_eq!((restarted.ticks, restarted.mismatches.len()), (12, 1));
    assert_eq!((&restarted.deaths.ticks[..], restarted.deaths.skipped), (&[108][..], 0));

    assert!(clear_flags(&mut rows[8], RECORD_FLAG_COLD_START));
    for row in &mut rows[8..=9] {
        // Else a replay from 110 starts at the keyframe there, not at 104.
        Arc::make_mut(row).meta.is_keyframe = false;
    }
    let cut_short = replay_from(&rows, Some(110));
    assert_eq!(cut_short.mismatches, [], "the death is in the ticks before the first asked for");
    assert_eq!((&cut_short.deaths.ticks[..], cut_short.deaths.skipped), (&[108][..], 3));
    let both = diff_parquet(&wasm, &wasm, &input, &DiffOptions::default()).unwrap();
    assert_eq!((both.first_diff_tick, both.ticks_compared, both.deaths.skipped), (None, 8, 4));

    let exit_code = |args: &[&str]| {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_overtick-blackbox"));
        cli.args(args).arg("--input").arg(&input).output().unwrap().status.code()
    };
    let bot = wasm.to_str().unwrap();
    let mut inspect = Command::new(env!("CARGO_BIN_EXE_overtick-blackbox"))
        .args(["inspect", "--input"])
        .arg(&input)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(inspect.stdout.take());
    assert_eq!(inspect.wait().unwrap().code(), Some(0), "as `| head` closes it");
    assert_eq!(exit_code(&["replay", "--wasm", bot, "--from", "110"]), Some(1));
    assert_eq!(exit_code(&["diff", "--base", bot, "--head", bot, "--fail-on-diff"]), Some(1));
    assert_eq!(exit_code(&["diff", "--base", bot, "--head", bot]), Some(0));
}

/// Whether the record had them.
fn clear_flags(row: &mut Arc<TickRow>, flags: u8) -> bool {
    let mut had = false;
    edit_packet(row, |packet| {
        had = packet.flags & flags == flags;
        packet.flags &= !flags;
    });
    had
}

fn edit_packet(row: &mut Arc<TickRow>, edit: impl FnOnce(&mut RecordPacket)) {
    let row = Arc::make_mut(row);
    let mut packet = decode_record_packet(&row.packet).unwrap();
    edit(&mut packet);
    row.packet.clear();
    encode_record_packet(&packet, &mut row.packet);
}
