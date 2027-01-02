#![forbid(unsafe_code)]

mod admin;
mod bot;
mod port;
mod scenario;

use std::{
    collections::BTreeMap,
    fs,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine as _;
use clap::{Args, Parser, Subcommand};
use listenfd::ListenFd;
use overtick_engine::{
    CodeMod, LoadedScreepsWorld, SectorConfig, SimRunner, World, WorldLoadError, WorldRules,
    generate_sector_world, load_screeps_world_json,
};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine, WasmError, WasmMod};
use overtick_sdk::NativeBotAdapter;
use overtick_server::{
    HistoryConfig, JsModule, MemoryEdit, NextWorld, ServerConfig, ServerError, ServerState,
    SteamConfig, StorageError, WorkerCommand, WorldStart, WorldStore,
};
use overtick_types::{
    StructureData, UserId,
    constants::{BOT_MEMORY_MB, CPU_DEFAULT_LIMIT},
};
use simd_json::{OwnedValue, prelude::*};
use thiserror::Error;

use crate::{bot::MultiRoomBot, scenario::build_colony_world};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Error)]
enum CliError {
    #[error("failed to read {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to start compio runtime: {0}")]
    RuntimeInit(#[source] std::io::Error),
    #[error("failed to print the answer: {0}")]
    Print(#[source] std::io::Error),
    #[error(transparent)]
    Wasm(#[from] WasmError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("failed to open {path}: {source}")]
    OpenDb {
        path: PathBuf,
        #[source]
        source: StorageError,
    },
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error("failed to load {path}: {source}")]
    LoadWorld {
        path: PathBuf,
        #[source]
        source: overtick_engine::WorldLoadError,
    },
    #[error("bad mod in {path}: {source}")]
    BadMod {
        path: PathBuf,
        #[source]
        source: WasmError,
    },
    #[error("bad rules in {path}: {source}")]
    BadRules {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("--db already holds a world, which would replace the one from --load")]
    LoadOverSavedWorld,
    #[error("`{0}` is not a user of the world")]
    UnknownUser(String),
    #[error("no server is running on {0}: {1}")]
    NoServer(PathBuf, #[source] std::io::Error),
    #[error("only the system user that runs the server on {0} can manage it")]
    NotOwner(PathBuf),
    #[error("lost the server: {0}")]
    Connection(#[source] std::io::Error),
    #[error("{0}")]
    Refused(String),
    #[error("failed to write {path}: {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("--load-code expects a .js file or a directory of .js/.wasm modules: {0}")]
    BadLoadCode(PathBuf),
}

#[derive(Parser)]
#[command(name = "overtick", version, about = "Deterministic Rust Screeps simulator & server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a headless simulation with the built-in native bot or a WASM bot.
    Sim(SimArgs),
    /// Benchmark native multi-room simulation throughput.
    Bench(BenchArgs),
    /// Run the Screeps-compatible HTTP + WebSocket/SockJS server.
    Serve(Box<ServeArgs>),
    /// Manage a running server, from the machine it runs on.
    Admin(admin::AdminArgs),
    /// Runs the JavaScript bot that `serve` sends to the standard input.
    #[cfg(unix)]
    #[command(hide = true)]
    JsBot,
}

#[derive(Args)]
struct SimArgs {
    #[arg(long, default_value_t = 500)]
    ticks: u32,
    #[arg(long, default_value_t = 1)]
    rooms: usize,
    #[arg(long = "wasm")]
    wasm_path: Option<PathBuf>,
}

#[derive(Args)]
struct BenchArgs {
    #[arg(long, default_value_t = 1000)]
    ticks: u32,
    #[arg(long, default_value_t = 8)]
    rooms: usize,
}

#[derive(Args)]
struct ServeArgs {
    #[arg(long, default_value = "127.0.0.1:21025")]
    bind: SocketAddr,
    #[arg(long = "db")]
    db_path: Option<PathBuf>,
    #[arg(long, default_value_t = 200)]
    tick_ms: u64,
    #[arg(long, default_value_t = 4)]
    rooms: usize,
    #[arg(long)]
    sector: bool,
    #[arg(long, value_parser = parse_sectors, value_name = "WxH")]
    sectors: Option<(u8, u8)>,
    /// Another seed gives another `--sector` or `--sectors` map
    #[arg(long, default_value_t = SectorConfig::default().seed)]
    seed: u64,
    #[arg(long)]
    director: bool,
    #[arg(long)]
    season12: bool,
    /// What a new world does differently from the official server, as TOML.
    #[arg(long, value_name = "FILE")]
    rules: Option<PathBuf>,
    /// Code that changes the world after each tick: a `.wasm` made with `overtick_sdk::export_mod!`.
    #[arg(long = "mod", value_name = "FILE")]
    world_mod: Option<PathBuf>,
    /// Start from a saved world: an official `db.json` or an overtick scenario JSON.
    #[arg(long, value_name = "FILE")]
    load: Option<PathBuf>,
    /// The player `--load-password` and `--load-code` apply to.
    #[arg(long, value_name = "NAME")]
    load_user: Option<String>,
    #[arg(long, requires = "load_user")]
    load_password: Option<String>,
    /// Code seated before the first tick: a `.js` file run as `main`, or a directory whose
    /// `.js` and `.wasm` files become modules named by their stems.
    #[arg(long, value_name = "PATH", requires = "load_user")]
    load_code: Option<PathBuf>,
    /// Hold a new world still until this time, such as `2026-12-31T20:00+11:00`. Players can
    /// already sign in, place a spawn and upload code.
    #[arg(long, value_parser = parse_start, value_name = "TIME")]
    start_at: Option<WorldStart>,
    /// Hold the world still until `overtick admin resume`.
    #[arg(long, requires = "db_path")]
    paused: bool,
    /// Let nobody make an account; `overtick admin registration open` lets them.
    #[arg(long)]
    closed_registration: bool,
    /// Run only bots uploaded as a raw `.wasm`, and no JavaScript.
    #[arg(long)]
    wasm_only: bool,
    /// Keep room replays in this directory, one directory for each world. Without it the server
    /// remembers only the latest, and forgets them when it stops.
    #[arg(long, value_name = "DIR")]
    history_dir: Option<PathBuf>,
    /// Delete replays from more than this many ticks ago; without it they all stay.
    #[arg(long, value_name = "N", requires = "history_dir", value_parser = clap::value_parser!(u32).range(1..))]
    history_ticks: Option<u32>,
    /// `Game.cpu.limit` for every player.
    #[arg(long, default_value_t = CPU_DEFAULT_LIMIT)]
    cpu_limit: f64,
    /// Memory limit of each bot in MiB: the linear memory of a raw `.wasm`, or the heap,
    /// `ArrayBuffer`s and WASM of a JavaScript bot. A bot over it starts afresh.
    #[arg(long, default_value_t = BOT_MEMORY_MB, value_parser = clap::value_parser!(u32).range(16..))]
    heap_mb: u32,
}

fn parse_start(val: &str) -> Result<WorldStart, String> {
    let at = val
        .parse::<jiff::Timestamp>()
        .and_then(SystemTime::try_from)
        .map_err(|e| format!("expected a time with its UTC offset: {e}"))?;
    if at < UNIX_EPOCH {
        return Err("expected a time after 1970".to_owned());
    }
    Ok(WorldStart { text: val.to_owned(), at })
}

fn parse_sectors(val: &str) -> Result<(u8, u8), String> {
    let (w, h) = val.split_once('x').ok_or_else(|| format!("expected WxH, got `{val}`"))?;
    let sx = w.parse::<u8>().map_err(|_| format!("invalid sectors width `{w}`"))?;
    let sy = h.parse::<u8>().map_err(|_| format!("invalid sectors height `{h}`"))?;
    Ok((sx, sy))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let res = match cli.command {
        Command::Sim(cfg) => run_sim_command(cfg),
        Command::Bench(cfg) => {
            run_bench_command(cfg);
            Ok(())
        }
        Command::Serve(cfg) => try_run_serve(*cfg),
        Command::Admin(cfg) => admin::run(&cfg),
        #[cfg(unix)]
        Command::JsBot => overtick_server::serve_bot().map_err(|e| ServerError::from(e).into()),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_sim_command(cfg: SimArgs) -> Result<(), CliError> {
    let user = UserId(1);
    let world = build_colony_world(cfg.rooms, user);
    let mut runner = SimRunner::new(world);

    let mode = if let Some(ref path) = cfg.wasm_path {
        let bot = load_wasm_bot(path)?;
        runner.seat_bot(user, "wasm", Box::new(bot));
        "wasm"
    } else {
        runner.seat_bot(user, "native", Box::new(NativeBotAdapter::new(MultiRoomBot::default())));
        "native"
    };

    let start = Instant::now();
    runner.run_ticks(cfg.ticks);
    print_summary(mode, cfg.ticks, cfg.rooms, start.elapsed(), runner.world(), user);
    Ok(())
}

fn run_bench_command(cfg: BenchArgs) {
    let user = UserId(1);
    let world = build_colony_world(cfg.rooms, user);
    let mut runner = SimRunner::new(world);
    runner.seat_bot(user, "bench", Box::new(NativeBotAdapter::new(MultiRoomBot::default())));

    let start = Instant::now();
    runner.run_ticks(cfg.ticks);
    print_summary("bench-native", cfg.ticks, cfg.rooms, start.elapsed(), runner.world(), user);
}

fn try_run_serve(mut cfg: ServeArgs) -> Result<(), CliError> {
    // Changes the environment, so before any thread starts.
    let held = ListenFd::from_env();
    cfg.tick_ms = cfg.tick_ms.max(1);
    #[cfg(unix)]
    allow_many_files();
    let store = cfg.db_path.as_deref().map(open_store).transpose()?;
    // Before any bot: its process would inherit what systemd passed.
    let listener = port::listen(cfg.bind, held)
        .map_err(|source| ServerError::Bind { addr: cfg.bind, source })?;
    let loaded = cfg.load.as_ref().map(|path| load_world_file(path, cfg.tick_ms)).transpose()?;
    if loaded.is_some()
        && store.as_ref().map(WorldStore::load_world).transpose()?.flatten().is_some()
    {
        return Err(CliError::LoadOverSavedWorld);
    }
    let rules = cfg.rules.as_deref().map(read_rules).transpose()?;
    let world_mod = cfg.world_mod.as_deref().map(read_mod).transpose()?;
    let mut world = match &loaded {
        Some(l) => l.world.clone(),
        None => generate_serve_world(&cfg, cfg.seed, cfg.sectors),
    };
    world.rules = rules.unwrap_or_default();
    let mut state = ServerState::new(world, store, server_config(&cfg, world_mod.clone()))?;
    if let Some(l) = &loaded {
        seed_loaded_players(&state, l)?;
    }
    seed_load_user(&state, &cfg)?;
    state.set_paused(cfg.paused);
    print_banner(&cfg, &state);
    print_rules(&state, rules);
    let mut tick = Duration::from_millis(cfg.tick_ms);
    loop {
        let listener = listener.try_clone().map_err(ServerError::from)?;
        run_world(&cfg, state.clone(), listener, tick)?;
        let Some(next) = state.next_world() else {
            return Ok(());
        };
        tick = state.tick_interval();
        state = start_over(&cfg, rules, world_mod.clone(), next, state)?;
    }
}

/// A connection is a file too, and the 256 of macOS are soon taken, which refuses a number too large.
#[cfg(unix)]
fn allow_many_files() {
    use rustix::process::{Resource, getrlimit, setrlimit};
    let mut limit = getrlimit(Resource::Nofile);
    let wanted = limit.maximum.map_or(10_240, |max| max.min(10_240));
    if limit.current.is_some_and(|now| now < wanted) {
        limit.current = Some(wanted);
        // It runs with fewer as well.
        let _ = setrlimit(Resource::Nofile, limit);
    }
}

fn run_world(
    cfg: &ServeArgs,
    state: ServerState,
    listener: TcpListener,
    tick: Duration,
) -> Result<(), CliError> {
    let rt = compio::runtime::Runtime::new().map_err(CliError::RuntimeInit)?;
    rt.block_on(async {
        let mut admin = None;
        if let Some(db) = &cfg.db_path {
            match admin::listen(db).await {
                Ok(listener) => {
                    let answering =
                        admin::answer_all(listener, state.clone(), has_map(cfg, cfg.sectors));
                    admin = Some(compio::runtime::spawn(answering));
                }
                Err(e) => eprintln!("`overtick admin` will not work: {e}"),
            }
        }
        let served = overtick_server::serve(state, listener, tick).await;
        // The kernel may have taken one more command, which waits for ever unless this loop runs
        // again to close it.
        drop(admin);
        compio::time::sleep(Duration::from_millis(1)).await;
        served
    })?;
    Ok(())
}

/// Whatever fails, the server goes on with the world that is in the database then.
fn start_over(
    cfg: &ServeArgs,
    rules: Option<WorldRules>,
    world_mod: Option<WasmMod>,
    next: NextWorld,
    old: ServerState,
) -> Result<ServerState, CliError> {
    let (mut paused, open) = (old.is_paused(), old.is_registration_open());
    let NextWorld { seed, sectors, start } = next;
    let mut world = generate_serve_world(cfg, seed, sectors.or(cfg.sectors));
    world.rules = rules.or_else(|| old.with_world(|w| w.rules)).unwrap_or_default();
    let has_own_start = start.is_some();
    match old.start_over(world, start.or_else(|| cfg.start_at.clone())) {
        Ok(archive) => {
            paused &= !has_own_start;
            eprintln!("a new world, --seed {seed}; the old one is {}", archive.display());
        }
        Err(e) => eprintln!("THERE IS NO NEW WORLD, the old one goes on: {e}"),
    }
    drop(old);
    let store = cfg.db_path.as_deref().map(open_store).transpose()?;
    let state = ServerState::new(World::new(1), store, server_config(cfg, world_mod))?;
    state.set_paused(paused);
    state.set_registration_open(open);
    print_standstill(&state);
    print_rules(&state, rules);
    Ok(state)
}

fn server_config(cfg: &ServeArgs, world_mod: Option<WasmMod>) -> ServerConfig {
    let mut server_cfg = ServerConfig {
        enable_director: cfg.director,
        enable_season12: cfg.season12,
        world_mod: world_mod.map(CodeMod),
        closed_registration: cfg.closed_registration,
        wasm_only: cfg.wasm_only,
        start: cfg.start_at.clone(),
        js_process: js_process(),
        history: cfg
            .history_dir
            .clone()
            .map(|dir| HistoryConfig { dir, keep_ticks: cfg.history_ticks }),
        steam: std::env::var("STEAM_KEY").ok().filter(|k| !k.is_empty()).map(SteamConfig::new),
        memory_releaser: Some(|| mimalloc::collect(true)),
        ..ServerConfig::default()
    };
    server_cfg.sandbox.cpu_limit = cfg.cpu_limit;
    server_cfg.v8_sandbox.cpu_limit = cfg.cpu_limit;
    let memory = cfg.heap_mb as usize * 1024 * 1024;
    server_cfg.sandbox.max_memory_bytes = memory;
    server_cfg.v8_sandbox.max_heap_bytes = memory;
    server_cfg
}

fn print_banner(cfg: &ServeArgs, state: &ServerState) {
    println!(
        "overtick {} listening on http://{} (tick={}ms, rooms={}, director={}, season12={}, steam={})",
        env!("CARGO_PKG_VERSION"),
        cfg.bind,
        cfg.tick_ms,
        state.with_world(|w| w.rooms.len()).unwrap_or(0),
        cfg.director,
        cfg.season12,
        state.config().steam.is_some()
    );
    if !cfg.wasm_only && !cfg!(target_os = "linux") {
        eprintln!(
            "JavaScript bots are not locked in on this system: trust them, or use --wasm-only"
        );
    }
    print_standstill(state);
    if let Some(flag) = cfg.start_at.as_ref().filter(|f| f.at > SystemTime::now())
        && state.start() != Some(flag)
    {
        eprintln!("--start-at {} is only for a new world: it does not hold this one", flag.text);
    }
}

/// `asked` are those of `--rules`.
fn print_rules(state: &ServerState, asked: Option<WorldRules>) {
    let Some(rules) = state.with_world(|w| w.rules) else { return };
    if rules != WorldRules::default() {
        eprintln!("rules of this world: {}", simd_json::to_string(&rules).unwrap_or_default());
    }
    if asked.is_some_and(|asked| asked != rules) {
        eprintln!("--rules is only for a new world: this one keeps its own");
    }
}

fn print_standstill(state: &ServerState) {
    if state.is_paused() {
        eprintln!("the world stands still until `overtick admin resume`");
    }
    if let Some(start) = state.start() {
        eprintln!("the world stands still until {}", start.text);
    }
}

#[cfg(unix)]
fn js_process() -> Option<WorkerCommand> {
    // On Linux an upgrade may replace the file while this server still runs the old one.
    let mut program = PathBuf::from("/proc/self/exe");
    if !program.exists() {
        program = std::env::current_exe().unwrap_or(program);
    }
    Some(WorkerCommand { program, args: vec!["js-bot".to_owned()] })
}

#[cfg(not(unix))]
fn js_process() -> Option<WorkerCommand> {
    None
}

/// Else there are only the rooms of the demo.
fn has_map(cfg: &ServeArgs, sectors: Option<(u8, u8)>) -> bool {
    cfg.sector || sectors.is_some()
}

fn generate_serve_world(cfg: &ServeArgs, seed: u64, sectors: Option<(u8, u8)>) -> World {
    if has_map(cfg, sectors) {
        let mut sc = match sectors {
            Some((sx, sy)) => SectorConfig::multi_sector(sx, sy, seed),
            None => SectorConfig { seed, ..SectorConfig::default() },
        };
        sc.enable_highway_lairs = cfg.season12;
        return generate_sector_world(sc);
    }
    build_colony_world(cfg.rooms, UserId(1))
}

fn open_store(path: &Path) -> Result<WorldStore, CliError> {
    WorldStore::open(path).map_err(|source| CliError::OpenDb { path: path.to_owned(), source })
}

fn read_rules(path: &Path) -> Result<WorldRules, CliError> {
    toml::from_slice(&read_file(path)?)
        .map_err(|e| CliError::BadRules { path: path.to_owned(), source: Box::new(e) })
}

fn read_mod(path: &Path) -> Result<WasmMod, CliError> {
    WasmMod::new(&read_file(path)?)
        .map_err(|source| CliError::BadMod { path: path.to_owned(), source })
}

fn read_file(path: &Path) -> Result<Vec<u8>, CliError> {
    fs::read(path).map_err(|source| CliError::ReadFile { path: path.to_owned(), source })
}

fn load_world_file(path: &Path, tick_ms: u64) -> Result<LoadedScreepsWorld, CliError> {
    let mut bytes = read_file(path)?;
    let load = |mut root: OwnedValue| {
        // An official database has no word on when it was saved, but dates its events.
        let saved = fs::metadata(path).and_then(|m| m.modified()).ok();
        let saved_ms = saved.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis());
        if let Some(ms) =
            saved_ms.filter(|_| root.get("timestamp").or_else(|| root.get("now")).is_none())
        {
            let _ = root.insert("timestamp", ms as u64);
        }
        let _ = root.insert("tickMs", tick_ms);
        load_screeps_world_json(&root)
    };
    simd_json::to_owned_value(&mut bytes)
        .map_err(WorldLoadError::from)
        .and_then(load)
        .map_err(|source| CliError::LoadWorld { path: path.to_owned(), source })
}

/// Every player's `Memory` and segments from the saved world, in place before the first tick.
fn seed_loaded_players(state: &ServerState, loaded: &LoadedScreepsWorld) -> Result<(), CliError> {
    for (&user, memory) in &loaded.user_memory {
        state.queue_memory_edit(user, MemoryEdit::Raw(memory.clone().into_bytes()))?;
    }
    for (&user, segments) in &loaded.user_segments {
        for (&id, text) in segments {
            state.set_user_segment(user, id, Some(text.clone()))?;
        }
    }
    Ok(())
}

fn seed_load_user(state: &ServerState, cfg: &ServeArgs) -> Result<(), CliError> {
    let Some(name) = &cfg.load_user else {
        return Ok(());
    };
    let user = state.find_user(name).ok_or_else(|| CliError::UnknownUser(name.clone()))?;
    if let Some(password) = &cfg.load_password {
        state.set_user_password(user, password)?;
    }
    if let Some(path) = &cfg.load_code {
        state.upload_user_js_bundle(user, &read_code_bundle(path)?)?;
    }
    Ok(())
}

fn read_code_bundle(path: &Path) -> Result<BTreeMap<String, JsModule>, CliError> {
    let bad = || CliError::BadLoadCode(path.to_owned());
    if path.is_file() {
        if path.extension().is_none_or(|e| e != "js") {
            return Err(bad());
        }
        let text = String::from_utf8(read_file(path)?).map_err(|_| bad())?;
        return Ok(BTreeMap::from([("main".to_owned(), JsModule::Text(text))]));
    }
    let entries = fs::read_dir(path)
        .map_err(|source| CliError::ReadFile { path: path.to_owned(), source })?;
    let mut modules = BTreeMap::new();
    for entry in entries {
        let file =
            entry.map_err(|source| CliError::ReadFile { path: path.to_owned(), source })?.path();
        let (Some(stem), Some(ext)) =
            (file.file_stem().and_then(|s| s.to_str()), file.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        let module = match ext {
            "js" => JsModule::Text(String::from_utf8(read_file(&file)?).map_err(|_| bad())?),
            "wasm" => JsModule::Binary {
                binary: base64::engine::general_purpose::STANDARD.encode(read_file(&file)?),
            },
            _ => continue,
        };
        modules.insert(stem.to_owned(), module);
    }
    if !modules.contains_key("main") {
        return Err(bad());
    }
    Ok(modules)
}

fn load_wasm_bot(path: &PathBuf) -> Result<overtick_runtime_wasm::WasmBotInstance, CliError> {
    let bytes =
        fs::read(path).map_err(|source| CliError::ReadFile { path: path.clone(), source })?;
    let engine = WasmEngine::new()?;
    let module = engine.compile(&bytes)?;
    Ok(module.instantiate(SandboxConfig::default())?)
}

fn print_summary(
    mode: &str,
    ticks: u32,
    rooms: usize,
    elapsed: Duration,
    world: &overtick_engine::World,
    user: UserId,
) {
    let secs = elapsed.as_secs_f64().max(1e-9);
    let tps = f64::from(ticks) / secs;
    let us_per_tick = (secs * 1_000_000.0) / f64::from(ticks.max(1));
    let creeps: usize = world.rooms.values().map(|r| r.creeps.len()).sum();
    let max_rcl = world
        .rooms
        .values()
        .filter_map(|r| r.controller())
        .filter_map(|c| match c.data {
            StructureData::Controller { level, .. } => Some(level),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let gcl = world.users.get(&user).map_or(0, |u| u.gcl);

    println!(
        "mode={mode} rooms={rooms} ticks={ticks} elapsed={:.2}ms ({us_per_tick:.1} us/tick, {tps:.0} ticks/s) creeps={creeps} max_rcl={max_rcl} gcl={gcl}",
        secs * 1000.0
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loaded_world_ends_its_dates_at_the_tick_length_of_the_server() {
        let path = std::env::temp_dir().join(format!("overtick-load-{}.json", std::process::id()));
        let doc = r#"{ "time": 100, "timestamp": 1700000000000, "tickMs": 9000,
            "rooms": [{ "name": "W1N1", "novice": 1700000060000 }] }"#;
        fs::write(&path, doc).unwrap();
        let loaded = load_world_file(&path, 200).unwrap();
        fs::remove_file(&path).unwrap();
        let ends: Vec<_> = loaded.world.room_status.values().map(|s| s.end_time).collect();
        assert_eq!(ends, [Some(400)]);
    }

    #[test]
    fn rules_left_out_are_official_and_a_wrong_name_is_an_error() {
        let path = std::env::temp_dir().join(format!("overtick-rules-{}.toml", std::process::id()));
        let read = |text: &str| {
            fs::write(&path, text).unwrap();
            read_rules(&path)
        };
        assert_eq!(read("").unwrap(), WorldRules::default());
        let mut rules = WorldRules::default();
        rules.tower.capacity = 300;
        assert_eq!(read("[tower]\ncapacity = 300").unwrap(), rules);
        assert!(read("[tower]\ncapacty = 300").is_err());
        for bad in ["gcl = 0", "level = 0", "level = 9"] {
            assert!(read(&format!("[start]\n{bad}")).is_err());
        }
        fs::remove_file(&path).unwrap();
    }
}
