//! A Screeps bot in Rust: implement [`ScreepsBot`] and name it in [`export_bot!`]. The same `.wasm`
//! runs on the official server behind this package's `bridge.js` and as it is on an overtick
//! server. With the `native` feature, `NativeBotAdapter` seats the bot in a
//! `overtick_engine::SimRunner` to test it. The README goes through all three.
#![cfg_attr(not(target_arch = "wasm32"), forbid(unsafe_code))]

mod blackbox;
#[cfg(target_arch = "wasm32")]
pub mod host;
pub mod mods;
#[cfg(feature = "native")]
mod native;
mod out;
pub mod types;
mod view;
#[doc(hidden)]
pub mod wasm_abi;

pub use blackbox::BlackboxConfig;
#[cfg(feature = "native")]
pub use native::{NativeBotAdapter, NativeReadBackend, NativeWriteBackend};
pub use out::{CreepCmd, MarketCmd, RoomCmd, SpawnCmd, TickOut, TowerCmd, WriteBackend};
pub use overtick_pathfinder::{
    self as pathfinder, CostMatrix, Goal, PathFinder, RoomDecision, SearchOpts, SearchResult,
    TerrainProvider, WorldPos,
};
#[doc(hidden)]
pub use overtick_wire as wire;
pub use types::*;
pub use view::{CreepView, ReadBackend, RoomView, VisibleRoomsIter, VisibleRoomsRef, WorldView};

/// `bridge.js` of this version, for a program that uploads the bot.
pub const BRIDGE_JS: &str = include_str!("../bridge.js");

/// Official rules a bot can ask ahead of an intent.
pub mod rules {
    pub use overtick_rules::can_place_construction_site;
}

/// Tri-target Rust bot trait: write once, run zero-copy on Native `SimRunner`,
/// inside `overtick-server` (Wasmtime), or on Official Screeps (`bridge.js`).
pub trait ScreepsBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>);

    /// `wasm32` only: called from the panic hook, before the instance traps and loses its heap.
    ///
    /// What the tick already flushed stands; what it only queued is gone. `out` starts empty,
    /// skips local validation and is flushed on return. The bot itself is still borrowed by the
    /// tick that panicked, so anything to save has to be in a `static`. A hook the bot sets
    /// replaces this one, which also records the tick for the `blackbox`.
    fn on_panic(info: &std::panic::PanicHookInfo<'_>, out: &mut TickOut<'_>)
    where
        Self: Sized,
    {
        out.log(&info.to_string());
    }

    /// `wasm32` only: called when the host has handed over the frame and nothing is decoded yet,
    /// to tell the host's share of `host::cpu_used` from the decode's.
    fn before_decode()
    where
        Self: Sized,
    {
    }
}
