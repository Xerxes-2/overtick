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

/// Runs the HTTP/SockJS server and background simulation tick thread until Ctrl-C, SIGTERM or
/// [`ServerState::end_world`], keeping the single-threaded `compio` I/O loop unblocked during bot
/// runs and snapshots.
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
/// `ServerState::sync_world_snapshot`), flushing a final snapshot on Ctrl-C or SIGTERM.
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
    let signal = async move {
        select(pin!(shutdown()), pin!(broken)).await;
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

/// Ctrl-C, or SIGTERM as `systemctl stop`, `docker stop` and `kill` send it.
async fn shutdown() {
    #[cfg(unix)]
    {
        let ctrl_c = pin!(compio::signal::ctrl_c());
        let term = pin!(compio::signal::unix::signal(libc::SIGTERM));
        let _ = select(ctrl_c, term).await;
    }
    #[cfg(not(unix))]
    let _ = compio::signal::ctrl_c().await;
}
