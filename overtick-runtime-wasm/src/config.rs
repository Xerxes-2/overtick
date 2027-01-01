use std::collections::BTreeMap;

use overtick_types::{BotOutput, GlobalIntent, Intent, RoomName, UserId};
use thiserror::Error;

/// Per-instance resource and metering configuration for a Wasmtime bot sandbox.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SandboxConfig {
    /// `Game.cpu.limit`, refilling the bucket each tick.
    pub cpu_limit: f64,
    /// Hard linear-memory cap per bot instance in bytes.
    pub max_memory_bytes: usize,
    /// Maximum console log entries captured per tick.
    pub max_logs_per_tick: usize,
    /// Maximum UTF-8 byte length of a single log entry.
    pub max_log_bytes: usize,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            cpu_limit: overtick_types::constants::CPU_DEFAULT_LIMIT,
            max_memory_bytes: overtick_types::constants::BOT_MEMORY_MB as usize * 1024 * 1024,
            max_logs_per_tick: 64,
            max_log_bytes: 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WasmError {
    #[error("wasmtime engine init failed: {0}")]
    EngineInit(String),
    #[error("wasm module compile failed: {0}")]
    Compile(String),
    #[error("wasm module instantiate failed: {0}")]
    Instantiate(String),
    #[error("wasm module missing required export `{0}`")]
    MissingExport(&'static str),
    #[error("snapshot encode failed: {0}")]
    Encode(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickOutcome {
    Ok,
    TimedOut,
    AllocFailed,
    GuestError(i32),
    Trapped(String),
    /// Skipped without running: a negative bucket (driver `make.js`).
    BucketEmpty,
}

#[derive(Debug, Clone)]
pub struct WasmTickResult {
    pub outcome: TickOutcome,
    /// Intents included.
    pub cpu_used: f64,
    /// Without the charge for intents.
    pub compute_ms: f64,
    pub accepted_intents: u32,
    pub intents: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub global_intents: Vec<(UserId, GlobalIntent)>,
    pub output: BotOutput,
    pub cpu_bucket: f64,
}

impl WasmTickResult {
    #[must_use]
    pub fn empty(outcome: TickOutcome, cpu_bucket: f64) -> Self {
        Self {
            outcome,
            cpu_used: 0.0,
            compute_ms: 0.0,
            accepted_intents: 0,
            intents: BTreeMap::new(),
            global_intents: Vec::new(),
            output: BotOutput::default(),
            cpu_bucket,
        }
    }
}
