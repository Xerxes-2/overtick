#![cfg(unix)]
#![allow(clippy::expect_used)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use overtick_server::WorldStore;

#[test]
fn serve_flushes_and_exits_cleanly_on_a_signal() {
    thread::scope(|all| {
        let signals = [["TERM", "TERM"], ["INT", "INT"], ["HUP", "TERM"]];
        for (signals, pause) in signals.into_iter().zip([300, 0, 50]) {
            all.spawn(move || flushes_and_exits_cleanly(signals, pause));
        }
    });
}

/// The second comes while the server still waits for a request.
fn flushes_and_exits_cleanly(signals: [&str; 2], pause: u64) {
    let name = format!("overtick-{}-{}.redb", signals[0], std::process::id());
    let db = std::env::temp_dir().join(name);
    let addr = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("a free port");
    let mut child = Command::new(env!("CARGO_BIN_EXE_overtick"))
        .args(["serve", "--bind", &addr.to_string(), "--tick-ms", "200", "--db"])
        .arg(&db)
        .stdout(Stdio::piped())
        .spawn()
        .expect("overtick serve starts");
    let mut banner = String::new();
    BufReader::new(child.stdout.take().expect("piped stdout"))
        .read_line(&mut banner)
        .expect("a banner");
    assert!(banner.contains("listening"), "{banner}");
    let mut answered = TcpStream::connect(addr).expect("the server listens");
    answered.write_all(b"GET /api/version HTTP/1.1\r\nHost: x\r\n\r\n").expect("a request");
    answered.read_exact(&mut [0; 12]).expect("an answer");
    let mut stalled = TcpStream::connect(addr).expect("the server listens");
    stalled.write_all(b"GET /api/version HTTP/1.1\r\nHost:").expect("half a request");
    for signal in signals {
        thread::sleep(Duration::from_millis(pause));
        let kill = Command::new("kill").args(["-s", signal, &child.id().to_string()]).status();
        assert!(kill.expect("kill runs").success());
    }
    let status = child.wait().expect("overtick serve exits");
    assert_eq!(status.code(), Some(0), "{status}");
    // Too few ticks for the save that comes every 20.
    let saved = WorldStore::open(&db).and_then(|store| store.load_world()).expect("a database");
    let saved = saved.expect("a saved world");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(db.with_added_extension("admin"));
    assert!((2..20).contains(&saved.time) && !saved.rooms.is_empty(), "at {}", saved.time);
}
