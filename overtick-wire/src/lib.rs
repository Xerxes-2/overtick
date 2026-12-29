#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use overtick_types::{
    CpuInfo, ForeignSegment, GlobalIntent, Intent, RoomName, RoomState, UserId, UserState,
};
use thiserror::Error;

pub mod codec;
pub mod frame;
pub mod intent;
pub mod record;
pub mod room;

pub use room::FrameCache;

pub const WIRE_MAGIC: u32 = 0x4F54_5708;

pub const ABI_MODULE: &str = "overtick";
pub const EXPORT_MEMORY: &str = "memory";
pub const EXPORT_ALLOC: &str = "overtick_alloc";
pub const EXPORT_TICK: &str = "overtick_tick";

pub const FN_GET_TERRAIN: &str = "get_terrain";
pub const FN_FETCH_CHANNEL: &str = "fetch_channel";
pub const FN_FLUSH_BATCH: &str = "flush_batch";
pub const FN_CPU_USED: &str = "cpu_used";
pub const FN_LOG: &str = "log";
pub const FN_HAS_TERMINAL_CONN: &str = "has_terminal_connection";
pub const FN_HOST_EXT: &str = "host_ext";

pub const TICK_OK: i32 = 0;
pub const TICK_ERR_DECODE: i32 = -1;
pub const TICK_ERR_INVALID_PTR: i32 = -2;

/// `flush_batch` failures; on either the host applied nothing, so every intent is refused.
pub const FLUSH_ERR_DECODE: i32 = -1;
pub const FLUSH_ERR_REFUSAL_CAP: i32 = -2;

/// The host refuses a larger batch whole. Memory, segments and a map visual at their limits fit.
pub const MAX_FLUSH_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Refusal buffer bytes `flush_batch` needs when all `intents` are refused.
#[must_use]
pub const fn refusals_capacity(intents: usize) -> usize {
    4 + intents * 5
}

/// Built-in `host_ext` tag: query `RoomStatusInfo` for a `(wx: i16, wy: i16)` room coordinate.
pub const HOST_EXT_ROOM_STATUS: i32 = 0x4F54_0001;
/// Built-in `host_ext` tag: emit compressed blackbox RoomVisual chunk(s) and keyframe cadence.
pub const HOST_EXT_RECORD_EMIT: i32 = 0x4F54_0002;
/// Built-in `host_ext` tag: query `[is_keyframe, is_cold_start]` flags for the current tick.
pub const HOST_EXT_KEYFRAME_FLAG: i32 = 0x4F54_0003;
/// Recorded `host_ext` tag: `has_terminal_connection(from, to)` lookup for deterministic replay.
pub const HOST_EXT_TERMINAL_CONN: i32 = 0x4F54_0004;

pub const CHANNEL_COUNT: usize = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ChannelId {
    RawMemory = 1,
    MarketOrders = 2,
    MarketHistory = 3,
    Transactions = 4,
    Flags = 5,
    PowerCreeps = 6,
    RoomStatus = 7,
    Usernames = 8,
    MySites = 9,
    TerminalNetwork = 10,
    Rules = 11,
    Segments = 12,
    /// The user's object ids in official `Game.*` enumeration order.
    OwnOrder = 13,
    /// Names of the `ResourceType::Custom` ids, indexed by id.
    CustomResources = 14,
}

impl ChannelId {
    pub const ALL: [Self; CHANNEL_COUNT] = [
        Self::RawMemory,
        Self::MarketOrders,
        Self::MarketHistory,
        Self::Transactions,
        Self::Flags,
        Self::PowerCreeps,
        Self::RoomStatus,
        Self::Usernames,
        Self::MySites,
        Self::TerminalNetwork,
        Self::Rules,
        Self::Segments,
        Self::OwnOrder,
        Self::CustomResources,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        (self as usize) - 1
    }

    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    #[must_use]
    pub const fn from_i32(v: i32) -> Option<Self> {
        if v >= 1 && (v as usize) <= Self::ALL.len() {
            Some(Self::ALL[(v as usize) - 1])
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WireError {
    #[error("unexpected EOF in wire stream")]
    UnexpectedEof,
    #[error("invalid wire magic: {0:#x}")]
    InvalidMagic(u32),
    #[error("invalid {0} tag: {1}")]
    InvalidTag(&'static str, u32),
    #[error("invalid UTF-8 in wire stream")]
    InvalidUtf8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TickHeader {
    pub time: u32,
    pub user: UserId,
    pub user_state: Option<UserState>,
    pub cpu: CpuInfo,
    pub season12_score: u64,
    pub user_site_count: u32,
    pub channel_revs: [u64; CHANNEL_COUNT],
}

#[derive(Debug, Clone, PartialEq)]
pub struct TickFrame {
    pub header: TickHeader,
    pub loaded_segment_ids: Vec<u8>,
    pub foreign_segment: Option<ForeignSegment>,
    pub rooms: BTreeMap<RoomName, RoomState>,
}

/// All per-tick outputs flushed from guest to host in a single FFI call.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickBatch {
    pub intents: Vec<(RoomName, Intent)>,
    pub global_intents: Vec<GlobalIntent>,
    pub updated_raw_memory: Option<Vec<u8>>,
    pub updated_segments: Vec<(u8, String)>,
    pub active_segments: Option<Vec<u8>>,
    pub public_segments: Option<Vec<u8>>,
    pub default_public_segment: Option<Option<u8>>,
    pub active_foreign_segment: Option<(String, Option<u8>)>,
    pub visuals: Vec<(String, String)>,
    pub map_visual: Option<String>,
    pub logs: Vec<String>,
}

impl TickBatch {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.intents.is_empty()
            && self.global_intents.is_empty()
            && self.updated_raw_memory.is_none()
            && self.updated_segments.is_empty()
            && self.active_segments.is_none()
            && self.public_segments.is_none()
            && self.default_public_segment.is_none()
            && self.active_foreign_segment.is_none()
            && self.visuals.is_empty()
            && self.map_visual.is_none()
            && self.logs.is_empty()
    }

    pub fn clear(&mut self) {
        self.intents.clear();
        self.global_intents.clear();
        self.updated_raw_memory = None;
        self.updated_segments.clear();
        self.active_segments = None;
        self.public_segments = None;
        self.default_public_segment = None;
        self.active_foreign_segment = None;
        self.visuals.clear();
        self.map_visual = None;
        self.logs.clear();
    }
}
