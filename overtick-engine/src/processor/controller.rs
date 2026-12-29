use overtick_rules::{active_effect_inclusive, is_invulnerable};
use overtick_types::{
    BodyPartType, BoostAction, ControllerSign, EventKind, ObjId, PowerId, Reservation,
    ResourceType, RoomEvent, StructureData, StructureType, UserId,
    constants::{
        CONTROLLER_ATTACK_BLOCKED_UPGRADE, CONTROLLER_CLAIM_DOWNGRADE, CONTROLLER_DOWNGRADE,
        CONTROLLER_DOWNGRADE_RESTORE, CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD, CONTROLLER_LEVELS,
        CONTROLLER_MAX_UPGRADE_PER_TICK, CONTROLLER_RESERVE, CONTROLLER_RESERVE_MAX,
        NOMINAL_TICK_MS, SAFE_MODE_COOLDOWN, SAFE_MODE_COST, SAFE_MODE_DURATION,
        UPGRADE_CONTROLLER_POWER,
    },
};
use smol_str::SmolStr;

use crate::{processor::work::boosted_work_bonus, state::RoomState};

#[derive(Debug, Default)]
pub(crate) struct ControllerTickState {
    pub upgraded: u32,
    pub pending_upgrade_blocked: Option<u32>,
    pub safe_mode_activated: bool,
    pub downgrade_time_signed: Option<i64>,
    pub gcl_gains: Vec<(UserId, u64)>,
}

impl ControllerTickState {
    pub(crate) fn subtract_downgrade_time(&mut self, current: Option<u32>, delta: u32) -> u32 {
        let base = self.downgrade_time_signed.unwrap_or_else(|| i64::from(current.unwrap_or(0)));
        let next = base - i64::from(delta);
        self.downgrade_time_signed = Some(next);
        next.max(0) as u32
    }
}

pub(crate) fn exec_upgrade_controller(
    room: &mut RoomState,
    ctrl_state: &mut ControllerTickState,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    let energy = room.creeps[c_idx].store.amount(ResourceType::Energy);
    if room.creeps[c_idx].spawning || energy == 0 {
        return;
    }
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if room.structures[s_idx].owner != Some(room.creeps[c_idx].owner)
        || !room.creeps[c_idx].pos.in_range_to(
            room.structures[s_idx].pos,
            overtick_types::constants::CREEP_RANGED_ACTION_RANGE,
        )
    {
        return;
    }

    let power = room.creeps[c_idx].active_parts(BodyPartType::Work) * UPGRADE_CONTROLLER_POWER;
    let mut base_effect = power.min(energy);
    let operate_bonus =
        active_effect_inclusive(room, target_id, PowerId::OperateController.effect_id(), time)
            .map_or(0, |e| PowerId::OperateController.info().effect_for(e.level) as u32);
    let (ctrl_level, blocked) = match room.structures[s_idx].data {
        StructureData::Controller { level, upgrade_blocked, .. } => {
            (level, upgrade_blocked.is_some_and(|end| end > time))
        }
        _ => return,
    };
    if ctrl_level == 0 || blocked {
        return;
    }
    if ctrl_level == 8 {
        let limit = CONTROLLER_MAX_UPGRADE_PER_TICK + operate_bonus;
        if ctrl_state.upgraded >= limit {
            return;
        }
        base_effect = base_effect.min(limit - ctrl_state.upgraded);
    }
    // Official upgradeController.js clamps base_effect to RCL 8 limit BEFORE slicing boosted parts,
    // and does not early-return on `base_effect == 0` (still runs level-up check & emits event).
    let bonus = boosted_work_bonus(
        &room.creeps[c_idx],
        BoostAction::UpgradeController,
        UPGRADE_CONTROLLER_POWER,
        base_effect,
    );
    let boosted = (f64::from(base_effect) + bonus).floor() as u32;

    if let StructureData::Controller {
        ref mut level,
        ref mut progress,
        ref mut downgrade_time,
        ref mut safe_mode_available,
        ..
    } = room.structures[s_idx].data
    {
        apply_upgrade_progress(
            level,
            progress,
            downgrade_time,
            safe_mode_available,
            ctrl_state,
            boosted,
            time,
        );
    }
    let owner = room.creeps[c_idx].owner;
    ctrl_state.upgraded += base_effect;
    if boosted > 0 {
        ctrl_state.gcl_gains.push((owner, u64::from(boosted)));
    }
    room.creeps[c_idx].store.remove(ResourceType::Energy, base_effect);
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::UpgradeController { amount: boosted, energy_spent: base_effect },
    });
}

fn apply_upgrade_progress(
    level: &mut u8,
    progress: &mut u32,
    downgrade_time: &mut Option<u32>,
    safe_mode_available: &mut u16,
    ctrl_state: &mut ControllerTickState,
    amount: u32,
    time: u32,
) {
    if *level >= 8 {
        return;
    }
    let next_req = CONTROLLER_LEVELS[usize::from(*level)];
    let max_dt = CONTROLLER_DOWNGRADE[usize::from(*level)];
    let can_level_up =
        downgrade_time.is_some_and(|dt| dt + CONTROLLER_DOWNGRADE_RESTORE >= time + max_dt);
    if *progress + amount >= next_req && can_level_up {
        *progress = *progress + amount - next_req;
        *level += 1;
        *downgrade_time = Some(time + CONTROLLER_DOWNGRADE[usize::from(*level)] / 2);
        ctrl_state.downgrade_time_signed = None;
        if *level == 8 {
            *progress = 0;
        }
        *safe_mode_available = safe_mode_available.saturating_add(1);
    } else {
        *progress += amount;
    }
}

pub(crate) fn exec_reserve_controller(
    room: &mut RoomState,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    let creep_owner = room.creeps[c_idx].owner;
    let effect = room.creeps[c_idx].active_parts(BodyPartType::Claim) * CONTROLLER_RESERVE;
    if effect == 0 {
        return;
    }
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if room.structures[s_idx].owner.is_some()
        || !room.creeps[c_idx].pos.is_near_to(room.structures[s_idx].pos)
    {
        return;
    }
    let StructureData::Controller { ref mut reservation, .. } = room.structures[s_idx].data else {
        return;
    };
    if reservation.as_ref().is_some_and(|r| r.user != creep_owner) {
        return;
    }
    let res = reservation.get_or_insert(Reservation { user: creep_owner, end_time: time + 1 });
    if res.end_time + effect > time + CONTROLLER_RESERVE_MAX {
        return;
    }
    res.end_time += effect;
    room.events.push(RoomEvent {
        object_id: creep_id,
        kind: EventKind::ReserveController { amount: effect },
    });
}

pub(crate) fn exec_attack_controller(
    room: &mut RoomState,
    ctrl_state: &mut ControllerTickState,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning
        || room.safe_mode_owner(time).is_some_and(|o| o != room.creeps[c_idx].owner)
    {
        return;
    }
    let claim_parts = room.creeps[c_idx].active_parts(BodyPartType::Claim);
    if claim_parts == 0 {
        return;
    }
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if !room.creeps[c_idx].pos.is_near_to(room.structures[s_idx].pos)
        || is_invulnerable(room, target_id, time)
    {
        return;
    }
    let owned = room.structures[s_idx].owner.is_some();
    let StructureData::Controller {
        ref mut reservation,
        ref mut downgrade_time,
        upgrade_blocked,
        ..
    } = room.structures[s_idx].data
    else {
        return;
    };
    if (!owned && reservation.is_none()) || upgrade_blocked.is_some_and(|end| end > time) {
        return;
    }
    if let Some(res) = reservation.as_mut() {
        res.end_time = res.end_time.saturating_sub(claim_parts * CONTROLLER_RESERVE);
    }
    if owned {
        // Official `attackController.js:46` subtracts from `null` (`0 - effect < 0`) when
        // `downgradeTime` is unset (e.g. same-tick `claimController`), forcing immediate downgrade.
        let clamped = ctrl_state
            .subtract_downgrade_time(*downgrade_time, claim_parts * CONTROLLER_CLAIM_DOWNGRADE);
        *downgrade_time = Some(clamped);
        ctrl_state.pending_upgrade_blocked = Some(time + CONTROLLER_ATTACK_BLOCKED_UPGRADE);
    }
    room.events.push(RoomEvent { object_id: creep_id, kind: EventKind::AttackController });
}

pub(crate) fn exec_claim_controller(
    room: &mut RoomState,
    ctrl_state: &mut ControllerTickState,
    creep_id: ObjId,
    target_id: ObjId,
    gcl_capped_users: &std::collections::BTreeSet<overtick_types::UserId>,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning || room.creeps[c_idx].active_parts(BodyPartType::Claim) == 0 {
        return;
    }
    let creep_owner = room.creeps[c_idx].owner;
    if gcl_capped_users.contains(&creep_owner) {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if !creep_pos.is_near_to(room.structures[s_idx].pos) {
        return;
    }
    let StructureData::Controller {
        ref mut level,
        ref mut progress,
        ref mut downgrade_time,
        ref mut reservation,
        ..
    } = room.structures[s_idx].data
    else {
        return;
    };
    if *level > 0 || reservation.as_ref().is_some_and(|r| r.user != creep_owner) {
        return;
    }
    *level = 1;
    *progress = 0;
    *downgrade_time = None;
    *reservation = None;
    ctrl_state.downgrade_time_signed = None;
    room.structures[s_idx].owner = Some(creep_owner);
}

pub(crate) fn exec_generate_safe_mode(room: &mut RoomState, creep_id: ObjId, target_id: ObjId) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning
        || room.creeps[c_idx].store.amount(ResourceType::Ghodium) < SAFE_MODE_COST
    {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if !creep_pos.is_near_to(room.structures[s_idx].pos) {
        return;
    }
    let StructureData::Controller { ref mut safe_mode_available, .. } = room.structures[s_idx].data
    else {
        return;
    };
    *safe_mode_available = safe_mode_available.saturating_add(1);
    room.creeps[c_idx].store.remove(ResourceType::Ghodium, SAFE_MODE_COST);
}

pub(crate) fn truncate_utf16(s: &str, max_units: usize) -> SmolStr {
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let len16 = ch.len_utf16();
        if units + len16 > max_units {
            break;
        }
        units += len16;
        end = idx + ch.len_utf8();
    }
    SmolStr::new(&s[..end])
}

pub(crate) fn exec_sign_controller(
    room: &mut RoomState,
    time: u32,
    creep_id: ObjId,
    target_id: ObjId,
    text: &SmolStr,
) {
    let Some(c_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[c_idx].spawning {
        return;
    }
    let creep_pos = room.creeps[c_idx].pos;
    let creep_owner = room.creeps[c_idx].owner;
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if !creep_pos.is_near_to(room.structures[s_idx].pos) {
        return;
    }
    if let StructureData::Controller { ref mut sign, .. } = room.structures[s_idx].data {
        *sign = if text.is_empty() {
            None
        } else {
            Some(ControllerSign {
                user: creep_owner,
                text: truncate_utf16(text, 100),
                time,
                datetime_ms: u64::from(time).saturating_mul(NOMINAL_TICK_MS),
            })
        };
    }
}

pub(crate) fn exec_controller_unclaim(
    room: &mut RoomState,
    ctrl_state: &mut ControllerTickState,
    time: u32,
    target_id: ObjId,
    is_novice: bool,
) {
    let Some(s_idx) = room.structures.iter().position(|s| s.id == target_id) else {
        return;
    };
    if room.structures[s_idx].owner.is_none() {
        return;
    }
    let StructureData::Controller {
        ref mut level,
        ref mut progress,
        ref mut downgrade_time,
        ref mut safe_mode,
        ref mut safe_mode_available,
        ref mut safe_mode_cooldown,
        ..
    } = room.structures[s_idx].data
    else {
        return;
    };
    if *level == 0 {
        return;
    }
    *level = 0;
    *progress = 0;
    *downgrade_time = None;
    *safe_mode = None;
    *safe_mode_available = 0;
    *safe_mode_cooldown = if is_novice { None } else { Some(time + SAFE_MODE_COOLDOWN) };
    ctrl_state.downgrade_time_signed = None;
    room.structures[s_idx].owner = None;
    room.power_enabled = false;
}

pub(crate) fn exec_controller_activate_safe_mode(
    room: &RoomState,
    ctrl_state: &mut ControllerTickState,
    time: u32,
    target_id: ObjId,
) {
    let Some(ctrl) = room.structure(target_id) else {
        return;
    };
    if ctrl.owner.is_none() {
        return;
    }
    let StructureData::Controller {
        level,
        downgrade_time,
        safe_mode_available,
        safe_mode_cooldown,
        upgrade_blocked,
        ..
    } = ctrl.data
    else {
        return;
    };
    if level == 0
        || safe_mode_available == 0
        || safe_mode_cooldown.is_some_and(|cd| cd >= time)
        || upgrade_blocked.is_some_and(|ub| ub > time)
    {
        return;
    }
    let min_dt = time
        + (CONTROLLER_DOWNGRADE[usize::from(level.min(8))] / 2)
            .saturating_sub(CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD);
    // Official compares `undefined < n`, which is false: no downgradeTime passes.
    if downgrade_time.is_some_and(|dt| dt < min_dt) {
        return;
    }
    ctrl_state.safe_mode_activated = true;
}

pub(crate) fn tick_controller(
    room: &mut RoomState,
    ctrl_state: &ControllerTickState,
    time: u32,
    is_novice: bool,
) {
    let Some(idx) =
        room.structures.iter().position(|s| s.structure_type() == StructureType::Controller)
    else {
        return;
    };
    let ctrl_owner = room.structures[idx].owner;
    let is_owned = ctrl_owner.is_some();
    let StructureData::Controller {
        ref mut level,
        ref mut progress,
        ref mut downgrade_time,
        ref mut safe_mode,
        ref mut safe_mode_available,
        ref mut safe_mode_cooldown,
        ref mut upgrade_blocked,
        ref mut reservation,
        ..
    } = room.structures[idx].data
    else {
        return;
    };

    if reservation.as_ref().is_some_and(|r| time >= r.end_time.saturating_sub(1) || is_owned) {
        *reservation = None;
    }
    // Official controllers/tick.js:14 skips downgrade/timer logic for unowned & Invader controllers.
    if !is_owned || ctrl_owner == Some(overtick_types::UserId::INVADER) {
        return;
    }
    if let Some(ub) = ctrl_state.pending_upgrade_blocked {
        *upgrade_blocked = Some(ub);
    }
    if ctrl_state.safe_mode_activated && !upgrade_blocked.is_some_and(|ub| ub > time) {
        *safe_mode_available = safe_mode_available.saturating_sub(1);
        *safe_mode = Some(time + SAFE_MODE_DURATION);
        *safe_mode_cooldown = if is_novice { None } else { Some(time + SAFE_MODE_COOLDOWN) };
    }

    let max_dt = CONTROLLER_DOWNGRADE[usize::from((*level).min(8))];
    let Some(dt_signed) =
        ctrl_state.downgrade_time_signed.or_else(|| downgrade_time.map(i64::from))
    else {
        *downgrade_time = Some(time + max_dt + 1);
        return;
    };
    if ctrl_state.upgraded > 0 && !upgrade_blocked.is_some_and(|end| end > time) {
        let next = (dt_signed + i64::from(CONTROLLER_DOWNGRADE_RESTORE) + 1)
            .min(i64::from(time + max_dt + 1));
        *downgrade_time = Some(next.max(0) as u32);
        return;
    }

    let lost_ownership = process_controller_downgrade(
        level,
        progress,
        downgrade_time,
        dt_signed,
        safe_mode,
        safe_mode_available,
        safe_mode_cooldown,
        upgrade_blocked,
        time,
        is_novice,
    );
    if lost_ownership {
        room.structures[idx].owner = None;
        room.power_enabled = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn process_controller_downgrade(
    level: &mut u8,
    progress: &mut u32,
    downgrade_time: &mut Option<u32>,
    mut dt_signed: i64,
    safe_mode: &mut Option<u32>,
    safe_mode_available: &mut u16,
    safe_mode_cooldown: &mut Option<u32>,
    upgrade_blocked: &mut Option<u32>,
    time: u32,
    is_novice: bool,
) -> bool {
    let mut lost_ownership = false;
    let time_i64 = i64::from(time);
    while *level > 0 && time_i64 >= dt_signed - 1 {
        *level -= 1;
        *safe_mode_available = 0;
        *safe_mode_cooldown = if is_novice { None } else { Some(time + SAFE_MODE_COOLDOWN) };
        if *level == 0 {
            lost_ownership = true;
            *progress = 0;
            *downgrade_time = None;
            *upgrade_blocked = None;
            *safe_mode = None;
        } else {
            let new_max = CONTROLLER_DOWNGRADE[usize::from(*level)];
            dt_signed += i64::from(new_max / 2) + 1;
            *downgrade_time = Some(dt_signed.max(0) as u32);
            *progress += (f64::from(CONTROLLER_LEVELS[usize::from(*level)]) * 0.9).round() as u32;
        }
    }
    lost_ownership
}
