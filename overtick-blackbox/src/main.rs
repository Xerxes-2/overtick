#![forbid(unsafe_code)]

use std::{
    cell::Cell,
    io::{self, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    rc::Rc,
};

use clap::{ArgAction, Args, Parser, Subcommand};
use overtick_blackbox::{
    BlackboxError,
    export::{ExportOptions, export_parquet},
    http,
    inspect::{InspectFilter, TickFilter, inspect_parquet, render_inspection},
    schema::QueryFilter,
    screeps::{CollectorConfig, run_collector},
    store::{Store, StoreConfig},
};
#[cfg(feature = "render")]
use overtick_types::Pos;
use overtick_types::RoomName;

/// As `println!`, which panics when `head` has read enough.
macro_rules! say {
    ($($text:tt)*) => {
        match writeln!(io::stdout(), $($text)*) {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e.into()),
            _ => {}
        }
    };
}

#[derive(Debug, Parser)]
#[command(
    name = "overtick-blackbox",
    version,
    about = "24/7 compio + Parquet Screeps wire blackbox"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Args)]
struct FilterArgs {
    #[arg(long)]
    from: Option<u32>,
    #[arg(long)]
    to: Option<u32>,
    #[arg(long)]
    room: Option<RoomName>,
    #[arg(long)]
    creep: Option<String>,
}

impl From<FilterArgs> for TickFilter {
    fn from(a: FilterArgs) -> Self {
        Self { from: a.from, to: a.to, room: a.room, creep: a.creep }
    }
}

#[derive(Debug, Subcommand)]
enum Cmd {
    Collect {
        #[arg(long, env = "SCREEPS_API_URL", default_value = "https://screeps.com/season")]
        api_url: String,
        #[arg(long, env = "SCREEPS_SHARD", default_value = "shardSeason")]
        shard: String,
        #[arg(long, env = "OVERTICK_SINK_ROOM")]
        sink_room: String,
        #[arg(long, env = "SCREEPS_TOKEN", hide_env_values = true)]
        token: Option<String>,
        #[arg(long, env = "OVERTICK_TOKEN_FILE")]
        token_file: Option<PathBuf>,
        #[arg(long, env = "OVERTICK_DATA_DIR", default_value = "./blackbox-data")]
        data_dir: PathBuf,
        #[arg(long, default_value_t = 1000)]
        flush_ticks: usize,
        #[arg(long, default_value_t = 7)]
        max_days: u64,
        #[arg(long, default_value_t = 2_147_483_648)]
        max_bytes: u64,
        #[arg(long, env = "OVERTICK_HTTP_LISTEN")]
        http_listen: Option<SocketAddr>,
        #[arg(long, default_value_t = true, action = ArgAction::Set)]
        trigger_keyframe: bool,
    },
    Query {
        #[arg(long, default_value = "./blackbox-data")]
        data_dir: PathBuf,
        #[arg(long, default_value = "shardSeason")]
        shard: String,
        #[arg(long)]
        from: Option<u32>,
        #[arg(long)]
        to: Option<u32>,
        #[arg(long)]
        min_cpu: Option<f64>,
        #[arg(long)]
        faults_only: bool,
        #[arg(long)]
        keyframes_only: bool,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Inspect {
        #[arg(long)]
        input: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        events: bool,
        #[arg(long)]
        all_events: bool,
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        structures: bool,
        #[arg(long)]
        obs: bool,
        #[arg(long)]
        memory: bool,
        #[arg(long)]
        json: bool,
    },
    /// Writes one tick as a world a simulator can start from, without Memory or segments.
    Export {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        tick: u32,
        /// One file per room, named after it, with 2500 digits.
        #[arg(long)]
        terrain_dir: Option<PathBuf>,
        /// Default: every room in sight. One out of sight goes out as terrain only.
        #[arg(long, value_delimiter = ',')]
        rooms: Vec<RoomName>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Draws a room as .png or .svg, and prints what is in the picture.
    #[cfg(feature = "render")]
    Render {
        /// A recording (.parquet), a world file, a room history chunk or the answer of
        /// `/api/game/room-objects`.
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        room: RoomName,
        /// Draws a map instead, of every room from --room to this one.
        #[arg(long, conflicts_with = "at")]
        to: Option<RoomName>,
        /// Needed for a recording and for a history chunk. Tick T of a chunk is the room as T left it,
        /// without what T made, such as a tombstone, and still with what was gone after it.
        #[arg(long)]
        tick: Option<u32>,
        /// The middle of the picture, as x,y. Default: the whole room.
        #[arg(long, value_parser = parse_tile)]
        at: Option<Pos>,
        /// Tiles to show on each side of --at.
        #[arg(long, requires = "at", default_value_t = 7, value_parser = clap::value_parser!(u8).range(..50))]
        radius: u8,
        /// One file per room, named after it, with 2500 digits.
        #[arg(long)]
        terrain_dir: Option<PathBuf>,
        /// The user to draw as ours: an id, or a name where the input has names, which a history chunk
        /// has not. A recording and a world file say it themselves.
        #[arg(long)]
        me: Option<String>,
        /// JSON: {"title", "cells": [{"x", "y", "color", "text"}],
        /// "arrows": [{"from": [x, y], "to": [x, y], "color", "text"}],
        /// "rooms": [{"room", "color", "text"}]}; a map draws only the rooms, a room none of them,
        /// and the title goes into the text
        #[arg(long)]
        overlay: Option<PathBuf>,
        #[arg(long, default_value_t = 1200, value_parser = clap::value_parser!(u32).range(100..=4000))]
        size: u32,
        /// A .png or .svg file.
        #[arg(long)]
        out: PathBuf,
    },
    #[cfg(feature = "replay")]
    Replay {
        #[arg(long)]
        wasm: PathBuf,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        terrain_dir: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
        #[arg(long)]
        show_intents: bool,
        #[arg(long)]
        show_logs: bool,
        #[arg(long)]
        allow_mismatch: bool,
    },
    #[cfg(feature = "replay")]
    Diff {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        head: PathBuf,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        terrain_dir: Option<PathBuf>,
        #[command(flatten)]
        filter: FilterArgs,
        #[arg(long, default_value_t = 20)]
        max_diffs: usize,
        #[arg(long)]
        only_intents: bool,
        /// Exit with status 1 if base and head differ on any compared tick, or if one of them
        /// died and left ticks out of the comparison.
        #[arg(long)]
        fail_on_diff: bool,
    },
}

#[cfg(feature = "render")]
fn parse_tile(text: &str) -> Result<Pos, String> {
    let tile = text.split_once(',').and_then(|(x, y)| Pos::new(x.parse().ok()?, y.parse().ok()?));
    tile.ok_or_else(|| "expected x,y, each from 0 to 49".to_owned())
}

#[compio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("overtick-blackbox: {e}");
        // As `diff` and `cmp` do: 1 says that `replay` or `diff` found a difference.
        std::process::exit(2);
    }
}

async fn run() -> Result<(), BlackboxError> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Collect {
            api_url,
            shard,
            sink_room,
            token,
            token_file,
            data_dir,
            flush_ticks,
            max_days,
            max_bytes,
            http_listen,
            trigger_keyframe,
        } => {
            let token = resolve_token(token, token_file)?;
            let store = Store::open(StoreConfig {
                dir: data_dir,
                shard: shard.clone(),
                flush_ticks,
                max_days,
                max_bytes,
            })
            .await?;
            let stop = Rc::new(Cell::new(false));
            spawn_signal_watcher(Rc::clone(&stop));
            if let Some(addr) = http_listen {
                let http_store = store.clone();
                let http_stop = Rc::clone(&stop);
                compio::runtime::spawn(async move {
                    if let Err(e) = http::serve(http_store, addr, wait_stop(http_stop)).await {
                        eprintln!("blackbox http error: {e}");
                    }
                })
                .detach();
            }
            run_collector(
                CollectorConfig {
                    api_url,
                    shard,
                    sink_room,
                    token,
                    trigger_keyframe_on_connect: trigger_keyframe,
                },
                store,
                stop,
            )
            .await
        }
        Cmd::Query { data_dir, shard, from, to, min_cpu, faults_only, keyframes_only, limit } => {
            let store = Store::open_readonly(data_dir, shard)?;
            let rows = store.query_index_sync(&QueryFilter {
                from,
                to,
                min_cpu,
                faults_only,
                keyframes_only,
                limit: Some(limit),
            })?;
            for r in rows {
                say!(
                    "t{} {} cpu={:.2} bucket={} faults={} refusals={} out={:016x}",
                    r.tick,
                    if r.is_keyframe { "KF" } else { "  " },
                    r.cpu.unwrap_or(0.0),
                    r.bucket.unwrap_or(0),
                    r.fault_count,
                    r.refusal_count,
                    r.out_hash,
                );
            }
            Ok(())
        }
        Cmd::Inspect { input, filter, events, all_events, structures, obs, memory, json } => {
            let rows = inspect_parquet(
                &input,
                &InspectFilter {
                    tick: filter.into(),
                    events: events || all_events,
                    all_events,
                    structures,
                    obs,
                    memory,
                },
            )?;
            for insp in &rows {
                if json {
                    say!("{}", serde_json::to_string(insp)?);
                } else {
                    say!("{}", render_inspection(insp).trim_end_matches('\n'));
                }
            }
            Ok(())
        }
        Cmd::Export { input, tick, terrain_dir, rooms, out } => {
            run_export(&input, &ExportOptions { tick, rooms, terrain_dir }, &out)
        }
        #[cfg(feature = "render")]
        Cmd::Render { input, room, to, tick, at, radius, terrain_dir, me, overlay, size, out } => {
            let overlay = overlay.as_deref().map(read_overlay).transpose()?.unwrap_or_default();
            let crop = at.map(|middle| overtick_blackbox::render::Crop { middle, radius });
            let opts = overtick_blackbox::render::RenderOptions {
                room,
                tick,
                crop,
                terrain_dir,
                me,
                overlay,
                size,
            };
            run_render(&input, &opts, to, &out)
        }
        #[cfg(feature = "replay")]
        Cmd::Replay {
            wasm,
            input,
            terrain_dir,
            filter,
            show_intents,
            show_logs,
            allow_mismatch,
        } => run_replay(
            &wasm,
            &input,
            overtick_blackbox::replay::ReplayOptions {
                terrain_dir,
                tick: filter.into(),
                capture_intents: show_intents,
                capture_logs: show_logs,
            },
            allow_mismatch,
        ),
        #[cfg(feature = "replay")]
        Cmd::Diff {
            base,
            head,
            input,
            terrain_dir,
            filter,
            max_diffs,
            only_intents,
            fail_on_diff,
        } => run_diff(
            &base,
            &head,
            &input,
            overtick_blackbox::replay::DiffOptions {
                terrain_dir,
                tick: filter.into(),
                only_intents,
            },
            max_diffs,
            fail_on_diff,
        ),
    }
}

fn run_export(input: &Path, opts: &ExportOptions, out: &Path) -> Result<(), BlackboxError> {
    let export = export_parquet(input, opts)?;
    std::fs::write(out, serde_json::to_vec(&export.world)?)?;
    say!("t{}: {} rooms with objects into {}", opts.tick, export.rooms, out.display());
    if !export.terrain_only.is_empty() {
        say!("terrain only, out of sight: {}", join_names(&export.terrain_only));
    }
    print_missing_terrain(&export.without_terrain)?;
    for (key, n) in &export.left_out {
        say!("not recorded: {key} of {n} objects");
    }
    for (room, tiles) in &export.unknown_obstacles {
        say!("left out: {} obstacles of an unknown type in {room}", tiles.len());
    }
    Ok(())
}

#[cfg(feature = "render")]
fn read_overlay(path: &Path) -> Result<overtick_blackbox::render::Overlay, BlackboxError> {
    Ok(serde_json::from_value(overtick_blackbox::render::read_json(path)?)?)
}

#[cfg(feature = "render")]
fn run_render(
    input: &Path,
    opts: &overtick_blackbox::render::RenderOptions,
    to: Option<RoomName>,
    out: &Path,
) -> Result<(), BlackboxError> {
    let extension = out.extension().unwrap_or_default().to_ascii_lowercase();
    if extension != "svg" && extension != "png" {
        return Err(BlackboxError::Msg("--out needs a name that ends in .png or .svg".into()));
    }
    let picture = match to {
        Some(to) => overtick_blackbox::render::render_map(input, opts, to)?,
        None => overtick_blackbox::render::render(input, opts)?,
    };
    if extension == "svg" {
        std::fs::write(out, &picture.svg)?;
    } else {
        std::fs::write(out, overtick_blackbox::render::to_png(&picture.svg)?)?;
    }
    say!("{}", picture.text.trim_end());
    Ok(())
}

fn join_names(rooms: &[RoomName]) -> String {
    rooms.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
}

fn print_missing_terrain(rooms: &[RoomName]) -> io::Result<()> {
    if !rooms.is_empty() {
        say!(
            "terrain not known: {}; --terrain-dir takes what the collector keeps in DATA_DIR/terrain/SHARD",
            join_names(rooms)
        );
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn print_missing(missing: &overtick_blackbox::replay::Missing) -> io::Result<()> {
    print_missing_terrain(&missing.terrain.iter().copied().collect::<Vec<_>>())?;
    if !missing.channels.is_empty() {
        say!(
            "read empty, as the recorded bot did not read them on that tick: {:?}",
            missing.channels
        );
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn panicked(bots: &[(&str, bool)]) -> String {
    let dead: Vec<_> = bots.iter().filter(|(_, died)| *died).map(|(name, _)| *name).collect();
    if dead.is_empty() { String::new() } else { format!(" PANICKED: {}", dead.join(", ")) }
}

#[cfg(feature = "replay")]
fn print_warm_start(tick: Option<u32>) -> io::Result<()> {
    if let Some(tick) = tick {
        say!(
            "t{tick} starts with an empty heap, where the recorded bot had one: it may act otherwise. An earlier --from can reach the start of the bot"
        );
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn print_deaths(deaths: &overtick_blackbox::replay::Deaths) -> io::Result<()> {
    if !deaths.ticks.is_empty() {
        say!(
            "died where the recorded bot did not, at {:?}: {} ticks up to its next start left out",
            deaths.ticks,
            deaths.skipped
        );
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn run_replay(
    wasm: &Path,
    input: &Path,
    opts: overtick_blackbox::replay::ReplayOptions,
    allow_mismatch: bool,
) -> Result<(), BlackboxError> {
    let report = overtick_blackbox::replay::replay_parquet(wasm, input, &opts)?;
    say!("replayed {} ticks: {} mismatches", report.ticks, report.mismatches.len());
    print_warm_start(report.warm_start)?;
    print_missing(&report.missing)?;
    for m in report.mismatches.iter().take(10) {
        say!(
            "  DIFFER t{}: out {:016x} != {:016x}, mem {:016x} != {:016x}{}",
            m.tick,
            m.expected_out,
            m.actual_out,
            m.expected_mem,
            m.actual_mem,
            panicked(&[("live", m.expected_panic), ("here", m.actual_panic)])
        );
    }
    print_deaths(&report.deaths)?;
    for d in &report.details {
        print_replay_detail(d, opts.capture_intents, opts.capture_logs)?;
    }
    if !allow_mismatch && (!report.mismatches.is_empty() || report.deaths.skipped > 0) {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn print_replay_detail(
    d: &overtick_blackbox::replay::TickReplayDetail,
    show_intents: bool,
    show_logs: bool,
) -> io::Result<()> {
    let h = d.hashes;
    let mark = if h.matches() { "OK" } else { "DIFF" };
    say!(
        "=== t{} [{mark}] out={:016x} (live {:016x}) mem={:016x} (live {:016x}){} ===",
        h.tick,
        h.actual_out,
        h.expected_out,
        h.actual_mem,
        h.expected_mem,
        panicked(&[("live", h.expected_panic), ("here", h.actual_panic)])
    );
    if show_intents {
        for line in &d.intents {
            say!("  {line}");
        }
        for line in &d.global_intents {
            say!("  [global] {line}");
        }
    }
    if show_logs {
        for line in &d.logs {
            say!("  [log] {line}");
        }
    }
    Ok(())
}

#[cfg(feature = "replay")]
fn run_diff(
    base: &Path,
    head: &Path,
    input: &Path,
    opts: overtick_blackbox::replay::DiffOptions,
    max_diffs: usize,
    fail_on_diff: bool,
) -> Result<(), BlackboxError> {
    let report = overtick_blackbox::replay::diff_parquet(base, head, input, &opts)?;
    say!(
        "replayed {} ticks (compared {}): {} ticks differed (first: {:?}); base matched live out={}/{} mem={}/{}, head matched live out={}/{} mem={}/{}",
        report.ticks_replayed,
        report.ticks_compared,
        report.diffs.len(),
        report.first_diff_tick,
        report.base_live_out_matches,
        report.ticks_compared,
        report.base_live_mem_matches,
        report.ticks_compared,
        report.head_live_out_matches,
        report.ticks_compared,
        report.head_live_mem_matches,
        report.ticks_compared,
    );
    print_warm_start(report.warm_start)?;
    print_missing(&report.missing)?;
    print_deaths(&report.deaths)?;
    for d in report.diffs.iter().take(max_diffs) {
        say!(
            "=== t{} out base={:016x} head={:016x} (live {:016x}) | mem base={:016x} head={:016x} (live {:016x}){} ===",
            d.tick,
            d.base_out,
            d.head_out,
            d.live_out,
            d.base_mem,
            d.head_mem,
            d.live_mem,
            panicked(&[("base", d.base_panic), ("head", d.head_panic), ("live", d.live_panic)])
        );
        for line in &d.base_only {
            say!("  - {line}");
        }
        for line in &d.head_only {
            say!("  + {line}");
        }
        for line in &d.base_global_only {
            say!("  - [global] {line}");
        }
        for line in &d.head_global_only {
            say!("  + [global] {line}");
        }
    }
    if fail_on_diff && (report.first_diff_tick.is_some() || report.deaths.skipped > 0) {
        std::process::exit(1);
    }
    Ok(())
}

fn resolve_token(
    token: Option<String>,
    token_file: Option<PathBuf>,
) -> Result<String, BlackboxError> {
    if let Some(t) = token.filter(|s| !s.trim().is_empty()) {
        return Ok(t.trim().to_owned());
    }
    if let Some(path) = token_file {
        let content = std::fs::read_to_string(path)?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    Err(BlackboxError::Msg("set SCREEPS_TOKEN or --token-file".into()))
}

fn spawn_signal_watcher(stop: Rc<Cell<bool>>) {
    #[cfg(unix)]
    {
        let stop = Rc::clone(&stop);
        compio::runtime::spawn(async move {
            let _ = compio::signal::unix::signal(libc::SIGTERM).await;
            stop.set(true);
        })
        .detach();
    }
    compio::runtime::spawn(async move {
        let _ = compio::signal::ctrl_c().await;
        stop.set(true);
    })
    .detach();
}

async fn wait_stop(stop: Rc<Cell<bool>>) {
    while !stop.get() {
        compio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}
