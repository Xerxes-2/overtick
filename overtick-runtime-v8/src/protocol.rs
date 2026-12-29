use std::{collections::BTreeMap, sync::Arc};

use overtick_types::{
    BotOutput, ForeignSegment, GlobalIntent, Intent, RoomName, Terrain, TickSnapshot, UserId,
};

use crate::config::V8TickOutcome;

pub(crate) struct TickInput {
    pub snapshot: TickSnapshot,
    /// `snapshot` as the shim reads it.
    pub snapshot_json: String,
    pub console: Vec<String>,
    pub raw_memory: Vec<u8>,
    pub inter_shard_memory: Option<String>,
    pub segments: BTreeMap<u8, String>,
    pub foreign_segment: Option<ForeignSegment>,
    pub terrains: Arc<BTreeMap<RoomName, Terrain>>,
    pub cpu_bucket: f64,
}

pub(crate) struct TickReport {
    pub outcome: V8TickOutcome,
    /// How the work after the loop ended.
    pub finish: V8TickOutcome,
    pub halted: bool,
    /// The isolate cannot run another tick.
    pub spent: bool,
    pub cpu_used: f64,
    pub accepted_intents: u32,
    pub intents: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub global_intents: Vec<(UserId, GlobalIntent)>,
    pub output: BotOutput,
    pub inter_shard_memory: Option<Option<String>>,
    pub console_results: Vec<String>,
    pub console_error: Option<String>,
}
