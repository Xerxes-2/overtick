#![forbid(unsafe_code)]

mod bot;
mod scenario;

use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

use base64::Engine as _;
use clap::{Args, Parser, Subcommand};
use overtick_engine::{
    LoadedScreepsWorld, SectorConfig, SimRunner, World, generate_sector_world,
    load_screeps_world_str,
};
use overtick_runtime_wasm::{SandboxConfig, WasmEngine, WasmError};
use overtick_sdk::NativeBotAdapter;
use overtick_server::{
    JsModule, MemoryEdit, ServerConfig, ServerError, ServerState, StorageError, WorldStore,
};
use overtick_types::{StructureData, UserId, constants::CPU_DEFAULT_LIMIT};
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
    #[error(transparent)]
    Wasm(#[from] WasmError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error("failed to load {path}: {source}")]
    LoadWorld {
        path: PathBuf,
        #[source]
        source: overtick_engine::WorldLoadError,
    },
    #[error("--db already holds a world, which would replace the one from --load")]
    LoadOverSavedWorld,
    #[error("--load-user `{0}` is not a user of the world")]
    UnknownLoadUser(String),
    #[error("--load-code expects a .js file or a directory of .js/.wasm modules: {0}")]
    BadLoadCode(PathBuf),
}

#[derive(Parser)]
#[command(name = "overtick", about = "Deterministic Rust Screeps simulator & server")]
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
    Serve(ServeArgs),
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
    #[arg(long)]
    director: bool,
    #[arg(long)]
    terminal_nodes: bool,
    #[arg(long)]
    season12: bool,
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
    /// `Game.cpu.limit` for every player.
    #[arg(long, default_value_t = CPU_DEFAULT_LIMIT)]
    cpu_limit: f64,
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
        Command::Serve(cfg) => try_run_serve(cfg),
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

fn try_run_serve(cfg: ServeArgs) -> Result<(), CliError> {
    let terminal_nodes = cfg.terminal_nodes || cfg.season12;
    let store = cfg.db_path.as_ref().map(WorldStore::open).transpose()?;
    let loaded = cfg.load.as_ref().map(|path| load_world_file(path)).transpose()?;
    if loaded.is_some()
        && store.as_ref().map(WorldStore::load_world).transpose()?.flatten().is_some()
    {
        return Err(CliError::LoadOverSavedWorld);
    }
    let world = match &loaded {
        Some(l) => l.world.clone(),
        None => generate_serve_world(&cfg, terminal_nodes),
    };
    let room_count = world.rooms.len();
    let mut server_cfg = ServerConfig {
        enable_director: cfg.director,
        enable_season12: cfg.season12,
        ..ServerConfig::default()
    };
    server_cfg.sandbox.cpu_limit = cfg.cpu_limit;
    server_cfg.v8_sandbox.cpu_limit = cfg.cpu_limit;
    let state = ServerState::new(world, store, server_cfg)?;
    if let Some(l) = &loaded {
        seed_loaded_players(&state, l)?;
    }
    seed_load_user(&state, &cfg)?;
    println!(
        "overtick server listening on http://{} (tick={}ms, rooms={}, director={}, terminal_nodes={}, season12={})",
        cfg.bind, cfg.tick_ms, room_count, cfg.director, terminal_nodes, cfg.season12
    );
    let rt = compio::runtime::Runtime::new().map_err(CliError::RuntimeInit)?;
    rt.block_on(overtick_server::serve(
        state,
        cfg.bind,
        Duration::from_millis(cfg.tick_ms.max(1)),
    ))?;
    Ok(())
}

fn generate_serve_world(cfg: &ServeArgs, terminal_nodes: bool) -> World {
    let mut w = if cfg.sector || cfg.sectors.is_some() {
        let mut sc = match cfg.sectors {
            Some((sx, sy)) => SectorConfig::multi_sector(sx, sy, SectorConfig::default().seed),
            None => SectorConfig::default(),
        };
        sc.enable_terminal_nodes = terminal_nodes;
        sc.enable_highway_lairs = cfg.season12;
        sc.enable_portals = !cfg.season12;
        generate_sector_world(sc)
    } else {
        let mut w = build_colony_world(cfg.rooms, UserId(1));
        if terminal_nodes {
            w.enable_terminal_nodes();
        }
        w
    };
    if cfg.season12 {
        w.enable_season12();
    }
    w
}

fn read_file(path: &Path) -> Result<Vec<u8>, CliError> {
    fs::read(path).map_err(|source| CliError::ReadFile { path: path.to_owned(), source })
}

fn load_world_file(path: &Path) -> Result<LoadedScreepsWorld, CliError> {
    let text = String::from_utf8_lossy(&read_file(path)?).into_owned();
    load_screeps_world_str(&text)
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
    let user = state
        .with_world(|w| {
            w.users.iter().find(|(_, u)| u.username.eq_ignore_ascii_case(name)).map(|(&id, _)| id)
        })
        .flatten()
        .ok_or_else(|| CliError::UnknownLoadUser(name.clone()))?;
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
