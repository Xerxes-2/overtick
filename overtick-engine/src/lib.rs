#![forbid(unsafe_code)]

pub mod cpu_time;
pub mod director;
pub mod meter;
mod mods;
pub mod processor;
mod room;
mod room_objects;
pub mod runtime;
pub mod screeps_json;
pub mod season12;
pub mod state;
pub mod stronghold;
pub mod validate;
mod world_rules;
pub mod worldgen;

pub use cpu_time::{BOT_WALL_LIMIT_MS, CpuDeadline, ThreadClock};
pub use director::{
    DirectorConfig, InvaderRole, InvaderSize, WorldDirectorMod, invader_body, plan_invader_squad,
    restock_npc_market_orders, spawn_invader_wave,
};
pub use meter::{ChainedMod, CpuMeter, NoopMod, RuleMod, UnlimitedMeter};
pub use mods::{CodeMod, ModCode};
pub use overtick_types::BotOutput;
pub use room::{LoggedAction, LoggedActionKind, NpcMoveMemory, NpcPath, NpcRoute, Room};
pub use room_objects::{format_user_id, parse_user_id, room_objects, ruin_hits_max};
pub use runtime::{Bot, IntentSink, SimRunner, SinkOutput, WorldSnapshot, add_bot_output};
pub use screeps_json::{
    LoadedScreepsWorld, WorldLoadError, action_log_entry, event_action_log_key,
    load_screeps_world_json, load_screeps_world_str,
};
pub use season12::{
    SEASON12_TRADER_CATALOG, Season12Config, Season12Mod, highway_keeper_boosts,
    season12_commodity_tier,
};
pub use state::{CreepExit, Outbox, RoomState, TerminalTransfer, TickReport, UserState, World};
pub use stronghold::{
    STRONGHOLD_TEMPLATES, StrongholdDefender, StrongholdError, StrongholdTemplate, StrongholdTile,
    calc_reward_store, core_reward_store, expand_strongholds, highway_deposit_type,
    rampart_hits_goal, spawn_satellite_core, spawn_stronghold, stronghold_population,
    stronghold_template, stronghold_template_for_level,
};
pub use validate::{
    GlobalValidationCtx, IntentValidationCtx, VisibleRooms, validate_global_intent,
    validate_global_intent_snapshot, validate_intent, validate_intent_with_network,
    validate_visible_intent, validation_ctx_for_world,
};
pub use world_rules::{StartRules, TowerRules, WorldRules};
pub use worldgen::{
    RoomKind, SectorConfig, add_highway_lairs, classify_room, generate_sector_world,
    is_highway_corridor, is_highway_crossroads,
};
