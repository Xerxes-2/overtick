#![cfg(unix)]
#![allow(clippy::expect_used)]

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use overtick_engine::{RoomState, World};
use overtick_server::{JsModule, MemoryEdit, ServerConfig, ServerState, WorldStore};
use overtick_types::{Terrain, UserId};

const FRIEND: UserId = UserId(7);

struct Server {
    child: Child,
    dir: PathBuf,
    addr: SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn saved_state(db: &Path, world: World) -> ServerState {
    let store = WorldStore::open(db).expect("the store opens");
    ServerState::new(world, Some(store), ServerConfig::default()).expect("a server state")
}

fn serve(test: &str) -> Server {
    serve_with(test, |_| {}, &[])
}

/// The server works in its directory, so `flags` can name what is there.
fn serve_with(test: &str, prepare: impl FnOnce(&ServerState), flags: &[&str]) -> Server {
    let dir = std::env::temp_dir().join(format!("overtick-{test}-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("a directory");
    let mut world = World::new(1);
    let room = "W1N1".parse().expect("a room name");
    world.insert_room(RoomState::empty(room, Terrain::plain()));
    world.register_user(FRIEND, "friend");
    world.register_user(UserId(8), "");
    let state = saved_state(&dir.join("world.redb"), world);
    state.set_user_password(FRIEND, "secret").expect("a password");
    prepare(&state);
    state.flush_snapshot().expect("a saved world");
    drop(state);

    let addr = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("a free port");
    let mut child = Command::new(env!("CARGO_BIN_EXE_overtick"))
        .args(["serve", "--tick-ms", "20", "--bind", &addr.to_string(), "--db"])
        .arg(dir.join("world.redb"))
        .args(flags)
        .env_remove("STEAM_KEY")
        .current_dir(&dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("overtick serve starts");
    let mut banner = String::new();
    BufReader::new(child.stdout.take().expect("piped stdout"))
        .read_line(&mut banner)
        .expect("a banner");
    let server = Server { child, dir, addr };
    let up = Instant::now();
    while !server.admin(&["status"]).status.success() {
        assert!(up.elapsed() < Duration::from_secs(20), "the server never answered");
        thread::sleep(Duration::from_millis(20));
    }
    server
}

impl Server {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_overtick"));
        command.args(["admin", "--db"]).arg(self.dir.join("world.redb")).args(args);
        command
    }

    fn admin(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("overtick runs")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.admin(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).expect("text").trim_end().to_owned()
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.admin(args);
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn connect(&self, request: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.addr).expect("the server listens");
        stream.set_read_timeout(Some(Duration::from_secs(10))).expect("a timeout");
        stream.write_all(request.as_bytes()).expect("a request");
        stream
    }

    fn http(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let mut answer = String::new();
        self.connect(&format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        ))
        .read_to_string(&mut answer)
        .expect("an answer");
        answer
    }

    fn signs_in(&self, token: &str) -> bool {
        self.http("GET", "/api/auth/me", &format!("X-Token: {token}\r\n"), "").contains("friend")
    }

    fn password_works(&self) -> bool {
        let body = r#"{"email":"friend","password":"secret"}"#;
        self.http("POST", "/api/auth/signin", "", body).contains("\"token\"")
    }

    fn tick(&self) -> u32 {
        let status = self.ok(&["status"]);
        let tick = status.strip_prefix("tick ").and_then(|s| s.split(':').next());
        tick.and_then(|t| t.parse().ok()).expect(&status)
    }
}

fn send_ws(stream: &mut TcpStream, text: &str) {
    let len = u8::try_from(text.len()).ok().filter(|&l| l < 126).expect("a short message");
    // A client has to mask its frames; a zero mask leaves the text readable.
    let mut frame = vec![0x81, 0x80 | len, 0, 0, 0, 0];
    frame.extend_from_slice(text.as_bytes());
    stream.write_all(&frame).expect("a frame is sent");
}

fn read_until(stream: &mut TcpStream, wanted: &str) {
    let (mut seen, mut chunk) = (Vec::new(), [0; 4096]);
    while !String::from_utf8_lossy(&seen).contains(wanted) {
        let n = stream.read(&mut chunk).expect("a frame");
        assert!(n > 0, "closed before {wanted}: {}", String::from_utf8_lossy(&seen));
        seen.extend_from_slice(&chunk[..n]);
    }
}

#[test]
fn tokens_come_and_go_while_the_server_runs() {
    let server = serve("admin-tokens");
    for nobody in ["nobody", ""] {
        assert!(server.refused(&["token", nobody]).contains("not a user"));
    }
    let [first, second] = ["Friend", "friend"].map(|name| server.ok(&["token", name]));
    assert!(server.signs_in(&first) && server.signs_in(&second));
    assert!(server.ok(&["players"]).contains(&first[..8]));
    let own = format!("X-Token: {second}\r\n");
    assert!(
        server.http("GET", "/api/user/auth-token", &own, "").contains("From the server's owner")
    );

    let mut socket = server.connect(
        "GET /socket/websocket HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    );
    send_ws(&mut socket, &format!("auth {first}"));
    read_until(&mut socket, "auth ok");
    assert!(server.refused(&["say", "hi"]).contains("no player has the game open"));
    send_ws(&mut socket, "subscribe server-message");
    send_ws(&mut socket, "subscribe room:W1N1");
    read_until(&mut socket, "[\"room:W1N1\"");

    assert_eq!(server.ok(&["say", "Back at \"8\""]), "shown in 1 game");
    read_until(&mut socket, r#"["server-message","Back at \"8\""]"#);

    server.refused(&["revoke", "friend", "no-such-token"]);
    server.ok(&["revoke", "friend", &first[..8]]);
    assert!(!server.signs_in(&first) && server.signs_in(&second));
    let mut rest = Vec::new();
    socket.read_to_end(&mut rest).expect("the revoked connection closes");

    assert!(server.password_works());
    server.ok(&["revoke", "friend"]);
    assert!(!server.signs_in(&second) && !server.password_works());
    let last = server.ok(&["token", "friend"]);

    let backup = server.dir.join("backup.redb");
    server.ok(&["backup", backup.to_str().expect("a printable path")]);
    let state = saved_state(&backup, World::new(1));
    assert_eq!([&first, &second, &last].map(|t| state.authenticate(t)), [None, None, Some(FRIEND)]);
    assert!(state.authenticate_basic("friend", "secret").is_err());
}

#[test]
fn the_world_is_managed_while_the_server_runs() {
    let server = serve("admin-world");
    let mode = fs::metadata(server.dir.join("world.redb.admin")).expect("a socket").permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);

    server.ok(&["pause"]);
    // One tick may still be running.
    thread::sleep(Duration::from_millis(100));
    let paused_at = server.tick();
    assert!(server.ok(&["status"]).contains("paused"));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(server.tick(), paused_at);

    let backup = server.dir.join("backup.redb");
    let path = backup.to_str().expect("a printable path");
    server.ok(&["backup", path]);
    assert!(server.refused(&["backup", path]).contains("exists"));
    assert_eq!(fs::metadata(&backup).expect("a backup").permissions().mode() & 0o777, 0o600);
    assert_eq!(saved_state(&backup, World::new(1)).time(), paused_at);
    let left = fs::read_dir(server.dir.join("world.redb.admin")).expect("a directory").count();
    assert_eq!(left, 1, "only the socket stays");

    server.ok(&["tick-ms", "1"]);
    server.ok(&["resume"]);
    let resumed = Instant::now();
    while server.tick() < paused_at + 100 {
        assert!(resumed.elapsed() < Duration::from_secs(20), "the world stands still");
        thread::sleep(Duration::from_millis(20));
    }

    let register = |name: &str| {
        let body = format!(r#"{{"username":"{name}","password":"secret"}}"#);
        server.http("POST", "/api/register/submit", "", &body)
    };
    server.ok(&["registration", "closed"]);
    assert!(register("stranger").contains("registration is closed"));
    server.ok(&["registration", "open"]);
    assert!(register("guest").contains("\"token\""));
}

#[test]
fn a_reader_that_stops_early_is_no_error() {
    let server = serve("admin-pipe");
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    let out = server.command(&["status"]).stdout(writer).output().expect("overtick runs");
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
}

#[test]
fn status_shows_what_the_ticks_and_bots_cost() {
    let prepare = |state: &ServerState| {
        let code = "module.exports.loop = () => { let s = 0; for (let i = 0; i < 1e6; i++) s += Math.sqrt(i); Memory.a = s + 'x'.repeat(2048); for (let i = 0; i < 20; i++) Game.notify('hi'); }";
        let code = [("main".to_owned(), JsModule::Text(code.into()))];
        state.upload_user_js_bundle(FRIEND, &BTreeMap::from(code)).expect("code");
    };
    let server = serve_with("admin-status", prepare, &[]);
    let mut tool = server.connect(
        "GET /socket/websocket HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    );
    let status = server.ok(&["status"]);
    assert!(status.contains("the web page: none\nconnections of tools: "), "{status}");
    let version = Command::new(env!("CARGO_BIN_EXE_overtick")).arg("--version").output();
    let version = String::from_utf8(version.expect("overtick runs").stdout).expect("text");
    assert!(version.starts_with("overtick ") && status.contains(&version), "{version}{status}");
    let sign_in = format!("auth {}", server.ok(&["token", "friend"]));
    let len = u8::try_from(sign_in.len()).expect("a short frame");
    let frame = [&[0x81, 0x80 | len, 0, 0, 0, 0], sign_in.as_bytes()].concat();
    tool.write_all(&frame).expect("a frame");
    let since = Instant::now();
    while server.tick() < 110 {
        assert!(since.elapsed() < Duration::from_secs(30), "the world stands still");
        thread::sleep(Duration::from_millis(20));
    }
    let status = server.ok(&["status"]);
    let row = |name: &str| -> Vec<String> {
        let line = status.lines().find(|l| l.trim_start().starts_with(name)).expect(&status);
        line.trim_start()[name.len()..].split_whitespace().map(str::to_owned).collect()
    };
    let number = |text: &str| text.parse::<f64>().expect(text);
    assert_eq!(row("last"), ["100", "ticks", "avg", "ms", "max", "ms"]);
    assert!(number(&row("from tick to tick")[0]) >= 15.0, "{status}");
    for name in ["work in a tick", "bots"] {
        assert!(number(&row(name)[0]) > 0.0 && number(&row(name)[1]) > 0.0, "{status}");
    }
    assert!(number(&row("fastest possible:")[0]) > 0.0, "{status}");
    assert!(status.contains("tools: 1 (friend 1)") && !status.contains("none yet"), "{status}");
    let friend = row("friend");
    let (cpu, billed) = (number(&friend[0]), number(&friend[2]));
    assert!(cpu > 0.0 && (3.8..4.2).contains(&(billed - cpu)), "{status}");
    assert!(number(&friend[7]) >= 2.0, "{status}");
    if cfg!(target_os = "linux") {
        assert!(!status.contains('?') && number(&friend[8]) > 1.0, "{status}");
    }
}

#[test]
fn a_new_world_keeps_the_players_and_archives_the_old_one() {
    let prepare = |state: &ServerState| {
        let code = [("main".to_owned(), JsModule::Text("module.exports.loop = () => {}".into()))];
        state.upload_user_js_bundle(FRIEND, &BTreeMap::from(code)).expect("code");
        state.queue_memory_edit(FRIEND, MemoryEdit::Raw(b"{\"old\":1}".to_vec())).expect("memory");
        state.set_user_segment(FRIEND, 3, Some("old".to_owned())).expect("a segment");
        let mut world = state.world_clone();
        world.rules.start.gcl = 3.try_into().expect("a level");
        state.sync_world_snapshot(world);
        state.step_once();
    };
    let flags = ["--sector", "--history-dir", "history"];
    let mut server = serve_with("admin-new-world", prepare, &flags);
    let token = server.ok(&["token", "friend"]);
    let has_rooms =
        |s: &Server| s.http("GET", "/api/game/world-size", "", "").contains("\"width\":20");
    let memory = |s: &Server| {
        let header = format!("X-Token: {token}\r\n");
        s.http("GET", "/api/user/memory", &header, "")
            + &s.http("GET", "/api/user/memory-segment?segment=3", &header, "")
    };
    assert!(!has_rooms(&server) && memory(&server).contains("old"));
    assert!(server.ok(&["players"]).contains("friend: GCL 1,"));
    let since = Instant::now();
    while server.tick() < 60 {
        assert!(since.elapsed() < Duration::from_secs(20), "the world stands still");
        thread::sleep(Duration::from_millis(20));
    }

    for round in 1..=2 {
        let replays = server.dir.join("history");
        fs::create_dir_all(replays.join("0")).expect("a directory");
        fs::write(replays.join("0/20.rooms"), round.to_string()).expect("a replay");
        server.ok(&["pause"]);
        let ended_at = server.tick();
        server.ok(&["new-world", "--seed", "5"]);
        let since = Instant::now();
        while !server.admin(&["status"]).stdout.starts_with(b"tick 1: paused") {
            assert!(since.elapsed() < Duration::from_secs(30), "no new world");
            thread::sleep(Duration::from_millis(50));
        }
        assert!(has_rooms(&server) && !memory(&server).contains("old"));
        assert!(server.signs_in(&token) && server.password_works());
        assert!(server.ok(&["players"]).contains("friend: GCL 3, code js"));

        let name = format!("world-{round}");
        let old = saved_state(&server.dir.join(format!("{name}.redb")), World::new(1));
        assert_eq!((old.time(), old.raw_memory(FRIEND).is_empty()), (ended_at, round == 2));
        let replay = fs::read_to_string(replays.join(name).join("0/20.rooms"));
        assert_eq!(replay.expect("an archived replay"), round.to_string());
        assert!(!replays.join("0").exists());

        server.ok(&["tick-ms", "1"]);
        server.ok(&["resume"]);
        while server.tick() < 60 {
            assert!(since.elapsed() < Duration::from_secs(60), "the new world stands still");
            thread::sleep(Duration::from_millis(20));
        }
    }
    let pid = server.child.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().expect("kill runs").success());
    assert!(server.child.wait().expect("a child").success());
}

#[test]
fn a_new_world_has_its_own_size_and_start() {
    let server = serve_with("admin-next-world", |_| {}, &["--paused"]);
    let is_new = || server.http("GET", "/api/game/world-size", "", "").contains("\"width\":22");
    assert!(server.ok(&["status"]).starts_with("tick 1: paused") && !is_new());
    let past = ["new-world", "--start-at", "2020-01-01T00:00Z"];
    assert!(server.refused(&past).contains("--sectors 1x1"));
    let past = [&past[..], &["--sectors", "1x1"]].concat();
    assert!(server.refused(&past).contains("has passed"));

    let new_world = ["new-world", "--sectors", "1x1", "--start-at", "2999-01-01T00:00Z"];
    assert!(server.ok(&new_world).ends_with("It starts at 2999-01-01T00:00Z."));
    let since = Instant::now();
    while !(server.admin(&["status"]).status.success() && is_new()) {
        assert!(since.elapsed() < Duration::from_secs(30), "no new world");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(server.ok(&["status"]).starts_with("tick 1: starts in"));
    assert!(server.ok(&["resume"]).ends_with("the world starts at 2999-01-01T00:00Z"));
    let version = server.http("GET", "/api/version", "", "");
    assert!(version.contains("World start: 2999-01-01T00:00Z"), "{version}");
}

#[test]
fn an_interrupted_backup_leaves_no_copy() {
    let server = serve("admin-backup");
    let dir = server.dir.join("world.redb.admin");
    let ask = || {
        let mut client = UnixStream::connect(dir.join("socket")).expect("a server");
        client.write_all(br#"{"Backup":{"file":"x"}}"#).expect("a command");
        client
    };
    drop(ask());
    // This one goes only when it has the answer.
    let mut told = ask();
    told.shutdown(Shutdown::Write).expect("an end");
    let mut reply = String::new();
    told.read_to_string(&mut reply).expect("an answer");
    assert!(reply.contains("backup-"), "{reply}");
    let since = Instant::now();
    // The copy may take a moment to appear.
    thread::sleep(Duration::from_millis(300));
    while fs::read_dir(&dir).expect("a directory").count() > 1 {
        assert!(since.elapsed() < Duration::from_secs(20), "a copy stays");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_start_that_fails_names_the_file() {
    let server = serve("admin-in-use");
    fs::write(server.dir.join("file"), "x").expect("a file");
    let other_db = server.dir.join("other.redb");
    let error = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_overtick"))
            .args(["serve", "--bind", "127.0.0.1:0"])
            .args(flags)
            .current_dir(&server.dir)
            .output()
            .expect("overtick runs");
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let in_use = error(&["--db", "world.redb"]);
    assert!(in_use.contains("open world.redb: ") && in_use.contains("already open"), "{in_use}");
    let no_history = error(&["--db", &other_db.to_string_lossy(), "--history-dir", "file"]);
    assert!(no_history.contains("no replays in file: "), "{no_history}");
}

#[test]
fn a_stalled_request_does_not_hold_up_a_stop() {
    let mut server = serve("admin-stalled");
    let _stalled = server.connect("GET /api/version HTTP/1.1\r\nHost:");
    let pid = server.child.id().to_string();
    assert!(Command::new("kill").arg(&pid).status().expect("kill runs").success());
    let stopping = Instant::now();
    let status = loop {
        if let Some(status) = server.child.try_wait().expect("a child") {
            break status;
        }
        assert!(stopping.elapsed() < Duration::from_secs(20), "the server never stopped");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status}");
}

#[test]
fn a_stopped_server_is_reported() {
    let mut server = serve("admin-stopped");
    server.child.kill().expect("the server stops");
    server.child.wait().expect("the server exits");
    // A pending accept can still take a connection after the process exits, then reset it.
    let stopped = Instant::now();
    let mut error = server.refused(&["status"]);
    while error.contains("lost the server: Connection reset by peer")
        && stopped.elapsed() < Duration::from_secs(1)
    {
        thread::sleep(Duration::from_millis(10));
        error = server.refused(&["status"]);
    }
    assert!(error.contains("no server is running"), "{error}");
}
