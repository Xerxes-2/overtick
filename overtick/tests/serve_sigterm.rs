#![cfg(unix)]

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use overtick_server::WorldStore;

#[test]
fn serve_flushes_and_exits_cleanly_on_sigterm() {
    let db = std::env::temp_dir().join(format!("overtick-sigterm-{}.redb", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_overtick"))
        .args(["serve", "--bind", "127.0.0.1:0", "--tick-ms", "50", "--db"])
        .arg(&db)
        .stdout(Stdio::piped())
        .spawn()
        .expect("overtick serve starts");
    let mut banner = String::new();
    BufReader::new(child.stdout.take().expect("piped stdout"))
        .read_line(&mut banner)
        .expect("a banner");
    assert!(banner.contains("listening"), "{banner}");
    thread::sleep(Duration::from_millis(300));
    let kill = Command::new("kill").args(["-TERM", &child.id().to_string()]).status();
    assert!(kill.expect("kill runs").success());
    let status = child.wait().expect("overtick serve exits");
    assert_eq!(status.code(), Some(0), "{status}");
    // Too few ticks for the save that comes every 20.
    let saved = WorldStore::open(&db).and_then(|store| store.load_world()).expect("a database");
    let saved = saved.expect("a saved world");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(db.with_added_extension("admin"));
    assert!((2..20).contains(&saved.time) && !saved.rooms.is_empty(), "at {}", saved.time);
}
