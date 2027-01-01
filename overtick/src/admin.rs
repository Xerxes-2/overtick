//! `overtick admin`: commands to a running server, over a local socket beside its `--db` file.

use std::{
    ffi::OsStr,
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use clap::{Args, Subcommand, ValueEnum};
use compio::{
    BufResult,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};
use overtick_server::{
    BotCost, Connections, NextWorld, Performance, PlayerSummary, ServerError, ServerState, Timing,
    WorldStart, auth::generate_token,
};
use overtick_types::UserId;
use serde::{Deserialize, Serialize};

use crate::{CliError, parse_sectors, parse_start};

const SOCKET: &str = "socket";
const BACKUP_PREFIX: &str = "backup-";

#[derive(Args)]
pub(crate) struct AdminArgs {
    /// The `--db` file of the running server
    #[arg(long = "db", value_name = "FILE")]
    db_path: PathBuf,
    #[command(subcommand)]
    command: AdminCommand,
}

#[derive(Subcommand, Serialize, Deserialize)]
enum AdminCommand {
    /// Show whether all is well, what the last ticks and each bot cost, and what the machine has left
    Status,
    /// List the players, their rooms and how their tokens start
    Players,
    /// Print a new token for a player
    Token { name: String },
    /// Revoke a player's tokens and password, or only the token that starts with PREFIX
    Revoke { name: String, prefix: Option<String> },
    /// Take everything a player has out of the world; the account and its code stay
    Respawn { name: String },
    /// Hold the world still, until `resume` or a restart
    Pause,
    /// Let a paused world go on
    Resume,
    /// Change the milliseconds per tick, until a restart
    TickMs {
        #[arg(value_parser = clap::value_parser!(u64).range(1..))]
        ms: u64,
    },
    /// Let new players make an account or not, until a restart
    Registration { state: Registration },
    /// Start a new world with the same players and code; the old one goes to a file beside `--db`
    // Under its own name a server older than 0.2.29 takes it, without the size and the start.
    #[serde(rename = "NextWorld")]
    NewWorld {
        /// The map, as `serve --seed` has it; without it a new one
        #[arg(long)]
        seed: Option<u64>,
        /// The size of the map, if not that of the flags of `serve`
        #[arg(long, value_parser = parse_sectors, value_name = "WxH")]
        sectors: Option<(u8, u8)>,
        /// When it starts, such as `2026-12-31T20:00+11:00`, if not when the flags of `serve` say
        #[arg(long, value_parser = parse_start, value_name = "TIME")]
        start_at: Option<WorldStart>,
    },
    /// Show TEXT in the game of every player who is connected now
    Say { text: String },
    /// Save the world and copy it to a new FILE
    Backup { file: PathBuf },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
enum Registration {
    Open,
    Closed,
}

/// What to print, or for `Backup` the copy to fetch; `Err` is the reason for a refusal.
type Reply = Result<String, String>;

/// A directory, as its mode can be set before the socket exists: whoever gets in is the owner.
fn admin_dir(db: &Path) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(".admin");
    name.into()
}

/// The caller holds the database, so whatever is in the directory is from a server that is gone.
pub(crate) async fn listen(db: &Path) -> io::Result<AdminListener> {
    let dir = admin_dir(db);
    if dir.exists() {
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            if name == SOCKET || is_backup(&name) {
                fs::remove_file(dir.join(name))?;
            }
        }
    } else {
        create_private_dir(&dir)?;
    }
    Ok(AdminListener { socket: UnixListener::bind(dir.join(SOCKET)).await?, dir })
}

fn is_backup(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with(BACKUP_PREFIX)
}

pub(crate) struct AdminListener {
    socket: UnixListener,
    dir: PathBuf,
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// `has_map` tells whether the flags of `serve` name a map for `new-world`.
pub(crate) async fn answer_all(listener: AdminListener, state: ServerState, has_map: bool) {
    loop {
        match listener.socket.accept().await {
            Ok((stream, _)) => {
                let (state, dir) = (state.clone(), listener.dir.clone());
                compio::runtime::spawn(async move {
                    // The client reports a lost connection; there is no one else to tell.
                    let _ = answer(stream, state, dir, has_map).await;
                })
                .detach();
            }
            Err(e) => {
                eprintln!("`overtick admin` failed to connect: {e}");
                compio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn answer(
    mut stream: UnixStream,
    state: ServerState,
    dir: PathBuf,
    has_map: bool,
) -> io::Result<()> {
    let mut request = receive(&mut stream).await?;
    let command = simd_json::serde::from_slice(&mut request);
    let next_world = match &command {
        Ok(AdminCommand::NewWorld { seed, sectors, start_at }) => Some(NextWorld {
            seed: seed.unwrap_or_else(any_seed),
            sectors: *sectors,
            start: start_at.clone(),
        }),
        _ => None,
    };
    let is_backup = matches!(command, Ok(AdminCommand::Backup { .. }));
    let copies = dir.clone();
    let reply: Reply = match command {
        Ok(AdminCommand::NewWorld { sectors: None, .. }) if !has_map => {
            Err("the flags of `serve` name no map: give a size, such as `--sectors 1x1`".to_owned())
        }
        // Off the network thread: commands wait for a running tick, and a backup for the disk.
        Ok(command) => {
            let state = state.clone();
            compio::runtime::spawn_blocking(move || execute(command, &state, &dir))
                .await
                .unwrap_or_else(|_| Err("the command crashed".to_owned()))
        }
        Err(_) => Err("the server is of another version; restart it".to_owned()),
    };
    let sent = send(&mut stream, &reply).await;
    if let (true, Ok(copy)) = (is_backup, &reply) {
        // The client removes it as it opens it, unless it is stopped before.
        if sent.is_ok() {
            compio::time::sleep(Duration::from_secs(5)).await;
        }
        let _ = fs::remove_file(copies.join(copy));
    }
    sent?;
    // Last, since it ends the connections.
    if let (Some(next), true) = (next_world, reply.is_ok()) {
        state.end_world(next);
    }
    Ok(())
}

fn any_seed() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

async fn receive(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let BufResult(read, bytes) = stream.read_to_end(Vec::new()).await;
    read.map(|_| bytes)
}

async fn send(stream: &mut UnixStream, message: &impl Serialize) -> io::Result<()> {
    let bytes = simd_json::serde::to_vec(message).map_err(io::Error::other)?;
    stream.write_all(bytes).await.0?;
    stream.shutdown().await
}

fn execute(command: AdminCommand, state: &ServerState, dir: &Path) -> Reply {
    let user = |name: &str| {
        state.find_user(name).ok_or_else(|| CliError::UnknownUser(name.to_owned()).to_string())
    };
    let refused = |e: ServerError| e.to_string();
    Ok(match command {
        AdminCommand::Status => format!("{}\n\n{}", health(state), costs(&state.performance())),
        AdminCommand::Players => players(&state.players()),
        AdminCommand::Token { name } => {
            state.issue_noted_token(user(&name)?, "From the server's owner").map_err(refused)?
        }
        AdminCommand::Revoke { name, prefix } => {
            revoke(state, user(&name)?, prefix.as_deref()).map_err(refused)?
        }
        AdminCommand::Respawn { name } => {
            state.respawn_user(user(&name)?).map_err(refused)?;
            format!("{name} has nothing left in the world")
        }
        AdminCommand::Pause => {
            state.set_paused(true);
            "paused".to_owned()
        }
        AdminCommand::Resume => {
            state.set_paused(false);
            match state.start() {
                Some(start) => format!("no longer paused, but the world starts at {}", start.text),
                None => "resumed".to_owned(),
            }
        }
        AdminCommand::TickMs { ms } => {
            state.set_tick_interval(Duration::from_millis(ms));
            format!("one tick every {ms} ms")
        }
        AdminCommand::Registration { state: wanted } => {
            state.set_registration_open(matches!(wanted, Registration::Open));
            registration(state).to_owned()
        }
        AdminCommand::Say { text } => match state.say(&text) {
            0 => return Err("no player has the game open".to_owned()),
            1 => "shown in 1 game".to_owned(),
            games => format!("shown in {games} games"),
        },
        AdminCommand::NewWorld { start_at, .. } => announce_new_world(state, start_at.as_ref())?,
        AdminCommand::Backup { .. } => back_up(state, dir)?,
    })
}

fn announce_new_world(state: &ServerState, start_at: Option<&WorldStart>) -> Reply {
    let is_ahead = |start: &WorldStart| start.at > SystemTime::now();
    if start_at.is_some_and(|start| !is_ahead(start)) {
        return Err("that start has passed".to_owned());
    }
    let stands_still = match start_at.or(state.config().start.as_ref()) {
        _ if start_at.is_none() && state.is_paused() => {
            " It stands still until `overtick admin resume`.".to_owned()
        }
        Some(start) if is_ahead(start) => format!(" It starts at {}.", start.text),
        _ => String::new(),
    };
    // With a disk that takes nothing, the server would stop instead.
    state.flush_snapshot().map_err(|e| format!("this world cannot be saved: {e}"))?;
    Ok(format!(
        "A new world comes in a few seconds; the server's log says where the old one is.\
         {stands_still}"
    ))
}

fn back_up(state: &ServerState, dir: &Path) -> Reply {
    let copy = dir.join(format!("{BACKUP_PREFIX}{}", generate_token().map_err(|e| e.to_string())?));
    state.backup(&copy).map_err(|e| {
        let _ = fs::remove_file(&copy);
        e.to_string()
    })?;
    Ok(copy.file_name().map_or_default(|n| n.to_string_lossy().into_owned()))
}

fn revoke(state: &ServerState, user: UserId, prefix: Option<&str>) -> Result<String, ServerError> {
    if let Some(prefix) = prefix {
        state.revoke_token(user, prefix)?;
        return Ok("revoked 1 token".to_owned());
    }
    let tokens = state.revoke_credentials(user)?;
    let steam = if state.user_steam_id(user).is_some() {
        "; the linked Steam account can still sign in"
    } else {
        ""
    };
    Ok(format!("revoked {tokens} tokens and any password{steam}"))
}

fn registration(state: &ServerState) -> &'static str {
    if state.is_registration_open() { "registration is open" } else { "registration is closed" }
}

fn health(state: &ServerState) -> String {
    let world = if state.is_paused() {
        "paused".to_owned()
    } else if let Some(left) = state.time_to_start() {
        format!("starts in {} s", left.as_secs())
    } else {
        format!(
            "running, one tick every {} ms (the last came after {} ms)",
            state.tick_interval().as_millis(),
            state.last_tick_duration_ms()
        )
    };
    let saving = if state.is_save_failing() { "SAVING FAILS, see the log" } else { "saving works" };
    format!(
        "tick {}: {world}\n{}\n{saving}\novertick {}",
        state.time(),
        registration(state),
        env!("CARGO_PKG_VERSION")
    )
}

fn mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "?".to_owned(), |b| format!("{:.1}", b as f64 / f64::from(1 << 20)))
}

fn costs(p: &Performance) -> String {
    let ms = |time: Duration| format!("{:.1}", time.as_secs_f64() * 1000.0);
    let mut out =
        format!("{:<20}{:>10}{:>10}\n", format!("last {} ticks", p.ticks), "avg ms", "max ms");
    let mut row = |name: &str, timing: Option<Timing>| {
        let [average, longest] =
            timing.map_or(["-".to_owned(), "-".to_owned()], |t| [ms(t.average), ms(t.longest)]);
        let _ = writeln!(out, "{name:<20}{average:>10}{longest:>10}");
    };
    row("from tick to tick", p.period);
    row("work in a tick", p.work);
    for (name, timing) in &p.phases {
        row(&format!("  {name}"), Some(*timing));
    }
    let fastest = p
        .shortest_period
        .map_or_else(|| "?".to_owned(), |period| format!("{:.1}", 1.0 / period.as_secs_f64()));
    let load = p.load.map_or_else(|| "?".to_owned(), |load| format!("{load:.2}"));
    let save = p.last_save.map_or_else(|| "none yet".to_owned(), |t| format!("{} ms", ms(t)));
    let _ = write!(
        out,
        "\nfastest possible: {fastest} ticks per second\n\
         rooms: {} active of {}\nconnections of the game and the web page: {}\n\
         connections of tools: {}\n\
         load: {load} on {} CPUs\nmemory: server {} MiB, available {} MiB\n\
         database: {} MiB, disk has {} MiB free, last save took {save}\n\n{}",
        p.active_rooms,
        p.rooms,
        connections(&p.game_connections),
        connections(&p.tool_connections),
        p.cpus,
        mib(p.server_bytes),
        mib(p.available_bytes),
        mib(p.database_bytes),
        mib(p.free_disk_bytes),
        bot_costs(&p.bots),
    );
    out
}

fn connections(c: &Connections) -> String {
    let mut parts: Vec<String> =
        c.players.iter().map(|(name, count)| format!("{} {count}", shown_name(name))).collect();
    if c.not_signed_in > 0 {
        parts.push(format!("{} not signed in", c.not_signed_in));
    }
    let total = c.not_signed_in + c.players.iter().map(|(_, count)| count).sum::<usize>();
    if total == 0 { "none".to_owned() } else { format!("{total} ({})", parts.join(", ")) }
}

fn bot_costs(bots: &[BotCost]) -> String {
    let mut out = format!(
        "{:<20}{:>10}{:>10}{:>12}{:>12}{:>10}{:>9}{:>8}{:>12}{:>13}",
        "bot",
        "CPU avg",
        "CPU max",
        "billed avg",
        "billed max",
        "timeouts",
        "skipped",
        "bucket",
        "Memory KiB",
        "process MiB"
    );
    for b in bots {
        let _ = write!(
            out,
            "\n{:<20}{:>10.1}{:>10.1}{:>12.1}{:>12.1}{:>10}{:>9}{:>8.0}{:>12.1}{:>13}",
            shown_name(&b.name),
            b.compute.average,
            b.compute.longest,
            b.billed.average,
            b.billed.longest,
            b.timeouts,
            b.skipped,
            b.bucket,
            b.memory_len as f64 / 1024.0,
            b.process_bytes.map_or_else(|| "-".to_owned(), |bytes| mib(Some(bytes))),
        );
        if let Some(left) = b.rests {
            let _ = write!(out, "  held up the server, rests for {} s", left.as_secs() + 1);
        }
    }
    out
}

fn shown_name(name: &str) -> &str {
    if name.is_empty() { "(no name yet)" } else { name }
}

fn players(players: &[PlayerSummary]) -> String {
    let mut out = String::new();
    for p in players {
        let rooms: Vec<String> = p.rooms.iter().map(ToString::to_string).collect();
        let _ = writeln!(
            out,
            "{}: GCL {}, code {}, rooms [{}], tokens [{}]",
            shown_name(&p.name),
            p.gcl,
            p.bot.unwrap_or("none"),
            rooms.join(" "),
            p.tokens.join(" ")
        );
    }
    out.truncate(out.trim_end().len());
    out
}

pub(crate) fn run(args: &AdminArgs) -> Result<(), CliError> {
    let rt = compio::runtime::Runtime::new().map_err(CliError::RuntimeInit)?;
    let dir = admin_dir(&args.db_path);
    let reply = rt.block_on(async {
        let mut stream =
            UnixStream::connect(dir.join(SOCKET)).await.map_err(|e| match e.kind() {
                io::ErrorKind::PermissionDenied => CliError::NotOwner(args.db_path.clone()),
                _ => CliError::NoServer(args.db_path.clone(), e),
            })?;
        send(&mut stream, &args.command).await.map_err(CliError::Connection)?;
        let mut bytes = receive(&mut stream).await.map_err(CliError::Connection)?;
        simd_json::serde::from_slice::<Reply>(&mut bytes)
            .map_err(|e| CliError::Connection(io::Error::other(e)))
    })?;
    let mut text = reply.map_err(CliError::Refused)?;
    if let AdminCommand::Backup { file } = &args.command {
        let copy = dir.join(text);
        let fetched = fetch_backup(&copy, file);
        let _ = fs::remove_file(&copy);
        fetched.map_err(|source| CliError::WriteFile { path: file.clone(), source })?;
        text = format!("saved {}", file.display());
    }
    match writeln!(io::stdout(), "{text}") {
        // `| head` has read enough.
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(CliError::Print(e)),
        _ => Ok(()),
    }
}

/// Never replaces a file. Only its owner can read the new one, since it holds every token.
fn fetch_backup(copy: &Path, file: &Path) -> io::Result<()> {
    let mut from = fs::File::open(copy)?;
    // Gone at once, so that nothing stays if this is interrupted.
    let _ = fs::remove_file(copy);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut to = options.open(file)?;
    let copied = io::copy(&mut from, &mut to).and_then(|_| to.sync_all());
    if copied.is_err() {
        let _ = fs::remove_file(file);
    }
    copied
}
