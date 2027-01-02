use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use overtick_types::{BotOutput, GlobalIntent, Intent, RoomName, UserId};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Source entry in a Screeps JS module bundle (`string` JS source or `{ binary: base64 }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsModule {
    Text(String),
    Binary { binary: String },
}

/// `RawMemory.foreignSegment`. A JavaScript bot also sees one that its owner never wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForeignSegment {
    pub username: String,
    pub id: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

/// Resource limits, CPU metering and code time of a V8 JS bot isolate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct V8SandboxConfig {
    /// `Game.cpu.limit`, refilling the bucket each tick.
    pub cpu_limit: f64,
    /// Hard wall-clock cap in milliseconds on top of the official `tickLimit + 5` loop
    /// timeout, which counts CPU time; also bounds end-of-tick Memory/segment work.
    pub timeout_ms: u64,
    /// Memory limit in bytes: the V8 heap, `ArrayBuffer`s and WASM memories together.
    pub max_heap_bytes: usize,
    /// Maximum `console.log` lines captured per tick.
    pub max_logs_per_tick: usize,
    /// Maximum UTF-8 byte length of a single log entry.
    pub max_log_bytes: usize,
    /// `require.timestamp`: when the code was uploaded, in ms since 1970.
    pub code_timestamp: u64,
}

impl Default for V8SandboxConfig {
    fn default() -> Self {
        Self {
            cpu_limit: overtick_types::constants::CPU_DEFAULT_LIMIT,
            timeout_ms: overtick_engine::BOT_WALL_LIMIT_MS,
            max_heap_bytes: overtick_types::constants::BOT_MEMORY_MB as usize * 1024 * 1024,
            max_logs_per_tick: 64,
            max_log_bytes: 1024,
            code_timestamp: 0,
        }
    }
}

/// Starts a process that calls [`serve_bot`](crate::serve_bot).
#[derive(Debug, Clone)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug, Error)]
pub enum V8Error {
    #[error("v8 init error: {0}")]
    Init(String),
    #[error("v8 script compile error: {0}")]
    Compile(String),
    #[error("v8 runtime error: {0}")]
    Runtime(String),
    #[error("Isolate was disposed during execution due to memory limit")]
    HeapExhausted,
    #[error("v8 snapshot encode error: {0}")]
    Encode(#[from] simd_json::Error),
    #[error("{0}")]
    Process(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V8TickOutcome {
    Ok,
    TimedOut,
    Exception(String),
}

#[derive(Debug, Clone)]
pub struct V8TickResult {
    pub outcome: V8TickOutcome,
    /// With the charge for intents.
    pub cpu_used: f64,
    /// Without it.
    pub compute_ms: f64,
    pub cpu_bucket: f64,
    pub accepted_intents: u32,
    pub intents: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub global_intents: Vec<(UserId, GlobalIntent)>,
    pub output: BotOutput,
    /// Into `output.logs`: the lines of `console.logUnsafe`.
    pub html_log_indices: Vec<u32>,
    pub console_results: Vec<String>,
    pub console_error: Option<String>,
    /// What its process took beyond the CPU it lost, in time that the tick waited or in CPU.
    pub unbilled: Duration,
    /// The id of the bot's own process, if it has one that still runs.
    pub process: Option<u32>,
}
