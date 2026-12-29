#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use overtick_server::WorldStore;

/// Ends the server and removes its files, also where the test fails.
struct Server {
    process: Child,
    files: [PathBuf; 2],
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
        let _ = fs::remove_dir_all(self.files[0].with_added_extension("admin"));
    }
}

/// The first process that `parent` started.
fn child_of(parent: &Child) -> Option<String> {
    let of_thread = |thread: fs::DirEntry| fs::read_to_string(thread.path().join("children")).ok();
    let threads = fs::read_dir(format!("/proc/{}/task", parent.id())).ok()?;
    let children: String = threads.flatten().filter_map(of_thread).collect();
    children.split_whitespace().next().map(str::to_owned)
}

#[test]
fn serve_runs_a_js_bot_in_a_process_without_its_secrets() {
    let name = format!("overtick-js-bot-{}", std::process::id());
    let db = std::env::temp_dir().join(format!("{name}.redb"));
    let code = std::env::temp_dir().join(format!("{name}.js"));
    fs::write(&code, "module.exports.loop = () => { Memory.ran = 'yes'; };").expect("a script");
    let process = Command::new(env!("CARGO_BIN_EXE_overtick"))
        .args(["serve", "--bind", "127.0.0.1:0", "--tick-ms", "50", "--load-user", "bench"])
        .arg("--load-code")
        .arg(&code)
        .arg("--db")
        .arg(&db)
        .env("STEAM_KEY", "a secret")
        .stdout(Stdio::piped())
        .spawn()
        .expect("overtick serve starts");
    let mut server = Server { process, files: [db.clone(), code] };
    let mut banner = String::new();
    BufReader::new(server.process.stdout.take().expect("piped stdout"))
        .read_line(&mut banner)
        .expect("a banner");
    thread::sleep(Duration::from_millis(500));
    let bot = child_of(&server.process).expect("a process for the bot");
    let environment = fs::read(format!("/proc/{bot}/environ")).expect("a readable process");
    let status = fs::read_to_string(format!("/proc/{bot}/status")).expect("a readable process");
    assert!(
        Command::new("kill").arg(server.process.id().to_string()).status().expect("kill").success()
    );
    server.process.wait().expect("overtick serve exits");
    let store = WorldStore::open(&db).expect("a database");
    let world = store.load_world().expect("a database").expect("a saved world");
    let memories = store.list_user_memories().expect("a database");
    assert!(environment.is_empty() && status.contains("\nSeccomp:\t2\n"), "{status}");
    assert!(world.time > 1);
    assert_eq!(memories.into_iter().next().expect("a Memory").1, br#"{"ran":"yes"}"#);
    assert!(!fs::exists(format!("/proc/{bot}")).expect("/proc"));
}
