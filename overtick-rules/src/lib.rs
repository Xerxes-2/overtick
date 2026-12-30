#![forbid(unsafe_code)]

pub mod helpers;
pub mod intent_cpu;
pub mod submit;
pub mod validate;

pub use helpers::{
    active_effect, active_effect_inclusive, can_place_construction_site,
    check_construction_site_placement, has_fortify_effect, has_open_exit_border,
    has_stronger_power_effect, is_disrupted_terminal, is_invulnerable, lab_mineral,
    power_target_pos, terminal_cooldown_time, tile_accepts_site,
};
pub use intent_cpu::{
    GlobalPushes, IntentCpu, creep_action_name, intent_cpu_slot, power_creep_action_name,
};
pub use submit::{foreign_segment_id, push_accepted, validate_blind_intent};
pub use validate::{
    GlobalValidationCtx, GlobalView, IntentValidationCtx, ObjectRooms, RoomsByObject, VisibleRooms,
    has_factory_operate_effect, lab_reaction_amount, spawn_names, validate_global_intent_snapshot,
    validate_global_intent_view, validate_intent, validate_intent_with_network,
    validate_visible_intent,
};
