#![forbid(unsafe_code)]

pub mod auth;
mod badge;
mod connections;
pub mod diff;
pub mod gzip;
mod history;
mod history_archive;
pub mod http;
mod http_extra;
mod http_game;
mod http_tokens;
pub mod hub;
mod leaderboard;
mod map_tiles;
pub mod persistence;
pub mod runtime;
mod sent_frames;
mod steam;
mod web_page;

use std::{
    future::IntoFuture,
    net::SocketAddr,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use compio::net::TcpListener;
use futures_util::future::{Either, select};
#[cfg(unix)]
pub use overtick_runtime_v8::serve_bot;
pub use overtick_runtime_v8::{JsModule, WorkerCommand};

use crate::connections::Limits;
pub use crate::{
    diff::{RoomDiffTracker, compute_object_diff, serialize_room_objects},
    history_archive::HistoryConfig,
    http::build_router,
    persistence::{StorageError, WorldStart, WorldStore},
    runtime::{
        BotCost, CodeTurn, Connections, CpuCost, MemoryEdit, NextWorld, Performance, PlayerSummary,
        SeatedBot, ServerConfig, ServerError, ServerState, Timing, WasmDigest,
    },
    steam::SteamConfig,
};

/// Runs the HTTP/SockJS server and background simulation tick thread until Ctrl-C, SIGTERM, SIGHUP or
/// [`ServerState::end_world`], keeping the single-threaded `compio` I/O loop unblocked during bot
/// runs and snapshots. The process keeps the handlers of the signals: after one of them, another
/// call ends at once.
pub async fn serve(
    state: ServerState,
    listener: std::net::TcpListener,
    tick_interval: Duration,
) -> Result<(), ServerError> {
    let listener = TcpListener::from_std(listener)?;
    let app = build_router(state.clone());

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let tick_state = state.clone();
    state.set_tick_interval(tick_interval);
    let (ticking, ticks_ended) = futures_channel::oneshot::channel::<()>();
    let tick_thread = std::thread::spawn(move || {
        // Dropped even by a panic.
        let _ticking = ticking;
        run_ticks(&tick_state, &stop_flag);
    });

    let world_ended = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&world_ended);
    let ticks_ended = async move {
        let _ = ticks_ended.await;
        ended.store(true, Ordering::Relaxed);
    };
    let served = serve_until_shutdown(listener, app, ticks_ended).await;

    stop.store(true, Ordering::Relaxed);
    // Not a plain join: until this loop runs again, the kernel takes one more connection for it.
    let joined = compio::runtime::spawn_blocking(move || tick_thread.join().is_err()).await;
    let ticks_stopped = joined.unwrap_or(true) || state.is_broken();
    state.settle_memory_edits();
    let saved = state.flush_snapshot();
    state.finish_room_history();
    // A signal came first: the process has to stop, not go on with another world.
    if !world_ended.load(Ordering::Relaxed) {
        state.keep_world();
    }
    served?;
    if ticks_stopped {
        if let Err(e) = saved {
            eprintln!("Nothing since the last periodic save could be saved: {e}");
        }
        return Err(ServerError::TicksStopped);
    }
    saved?;
    Ok(())
}

/// Ends early when the state is broken, for a supervisor to restart the server, or the world over.
fn run_ticks(state: &ServerState, stop: &AtomicBool) {
    // Sleeping no longer than this lets a new interval, a pause or a stop take effect soon.
    const MAX_SLEEP: Duration = Duration::from_millis(250);
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) && !state.is_broken() && state.next_world().is_none() {
        if let Some(wait) = state.frozen_for() {
            std::thread::sleep(wait);
            state.refresh_frozen();
            last = Instant::now();
            continue;
        }
        let interval = state.tick_interval();
        let left = interval.saturating_sub(last.elapsed());
        if !left.is_zero() {
            state.catch_up_the_game();
            std::thread::sleep(left.min(MAX_SLEEP));
            continue;
        }
        state.step_once();
        // After a late or slow tick the next one starts at once, but missed ones are not made up.
        last += interval;
        last = Instant::now().checked_sub(interval).map_or(last, |i| i.max(last));
    }
    state.publish_to_game();
}

/// Runs the HTTP/SockJS server without an internal tick loop (driven externally via
/// `ServerState::sync_world_snapshot`), flushing a final snapshot on a signal, as [`serve`] does.
pub async fn serve_passive(state: ServerState, bind_addr: SocketAddr) -> Result<(), ServerError> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|source| ServerError::Bind { addr: bind_addr, source })?;
    let app = build_router(state.clone());
    serve_until_shutdown(listener, app, std::future::pending::<()>()).await?;
    state.flush_snapshot()?;
    Ok(())
}

/// Open requests get a moment to finish: one that never does must not hold up the last save.
async fn serve_until_shutdown(
    listener: TcpListener,
    app: axum::Router,
    broken: impl Future + 'static,
) -> std::io::Result<()> {
    const DRAIN: Duration = Duration::from_secs(3);
    let (stopping, stopped) = futures_channel::oneshot::channel();
    let shutdown = shutdown();
    let signal = async move {
        select(pin!(shutdown), pin!(broken)).await;
        let _ = stopping.send(());
    };
    let (listener, app) = connections::guard(listener, app, Limits::default());
    let serving = cyper_axum::serve(listener, app).with_graceful_shutdown(signal).into_future();
    let drained = async move {
        if stopped.await.is_err() {
            std::future::pending::<()>().await;
        }
        compio::time::sleep(DRAIN).await;
    };
    match select(pin!(serving), pin!(drained)).await {
        Either::Left((served, _)) => served,
        Either::Right(_) => Ok(()),
    }
}

/// Ctrl-C, SIGTERM as `systemctl stop`, `docker stop` and `kill` send it, or SIGHUP of a terminal
/// that closes. From the call on, none of them ends the process before the last save.
fn shutdown() -> impl Future<Output = ()> {
    #[cfg(unix)]
    {
        use signal_hook::{consts, flag};
        // For good: compio takes its handlers away after the first signal, and the next one, or one
        // while `new-world` is at work, would end the process.
        static STOP: std::sync::LazyLock<Arc<AtomicBool>> = std::sync::LazyLock::new(|| {
            let stop = Arc::default();
            let hang_up = (!is_hang_up_ignored()).then_some(consts::SIGHUP);
            for signal in [consts::SIGINT, consts::SIGTERM].into_iter().chain(hang_up) {
                // Without a handler the signal ends the process, as it does by default.
                let _ = flag::register(signal, Arc::clone(&stop));
            }
            stop
        });
        let stop = Arc::clone(&STOP);
        async move {
            while !stop.load(Ordering::Relaxed) {
                compio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    #[cfg(not(unix))]
    async {
        let _ = compio::signal::ctrl_c().await;
    }
}

/// As `nohup` does; a handler would end that.
#[cfg(unix)]
fn is_hang_up_ignored() -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let ignored = status.lines().find_map(|line| line.strip_prefix("SigIgn:"));
    // Without `/proc` nobody knows, so the signal keeps its effect.
    ignored.is_none_or(|mask| u64::from_str_radix(mask.trim(), 16).is_ok_and(|m| m & 1 == 1))
}
