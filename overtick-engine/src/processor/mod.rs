pub(crate) mod active_structures;
pub(crate) mod combat;
pub(crate) mod controller;
pub(crate) mod endgame;
pub(crate) mod harvest;
pub(crate) mod intents;
pub(crate) mod labs;
pub(crate) mod logistics;
pub(crate) mod market;
pub(crate) mod movement;
pub(crate) mod npc;
pub(crate) mod power_creeps;
pub(crate) mod room_intents;
pub(crate) mod spawn;
pub(crate) mod structures;
pub mod terminal_nodes;
pub(crate) mod work;

use std::collections::BTreeMap;

use overtick_types::{
    BodyPartType, BoostAction, ControllerAction, CreepAction, ErrorCode, EventKind, GlobalIntent,
    Intent, Nuke, ObjId, Pos, PowerCreepAction, PowerCreepGlobalAction, ResourceType, RoomAction,
    RoomEvent, RoomName, RoomStatusInfo, RoomStatusKind, Structure, StructureData, StructureType,
    TerminalNetwork, UserId,
    constants::{LAB_MINERAL_CAPACITY, creep_life_time},
};
use rayon::prelude::*;
use rustc_hash::FxHashSet;

use crate::{
    meter::RuleMod,
    processor::{
        active_structures::{
            exec_link_transfer, exec_observe_room, exec_rampart_set_public, exec_terminal_send,
            exec_tower_action, tick_links,
        },
        combat::{
            CombatLedger, exec_attack, exec_heal, exec_ranged_attack, exec_ranged_mass_attack,
            kill_creep, kill_creep_with_rate, settle_creep_vitals,
        },
        controller::{
            ControllerTickState, exec_attack_controller, exec_claim_controller,
            exec_controller_activate_safe_mode, exec_controller_unclaim, exec_generate_safe_mode,
            exec_reserve_controller, exec_sign_controller, exec_upgrade_controller,
            tick_controller,
        },
        endgame::{
            exec_factory_produce, exec_launch_nuke, exec_process_power, pretick_nukes, tick_nukes,
        },
        harvest::{
            create_dropped_resource, decay_piles_before, exec_drop, exec_harvest, piles_due,
            tick_deposits, tick_minerals_and_extractors, tick_sources,
        },
        intents::{CreepIntentSet, DispatchEntry, MoveTarget, RoomIntentTable},
        labs::{
            exec_lab_boost_creep, exec_lab_reverse_reaction, exec_lab_run_reaction,
            exec_lab_unboost_creep,
        },
        logistics::{exec_pickup, exec_transfer, exec_withdraw},
        market::process_global_market,
        movement::{FatigueLedger, MovementPlanner, execute_creep_move},
        npc::{run_npc_pretick, tick_keeper_lairs},
        power_creeps::{
            execute_single_pc_intents, flush_power_creep_exits, process_global_power_creeps,
            tick_power_creeps,
        },
        room_intents::{
            exec_create_construction_site, exec_destroy_structure, exec_remove_construction_site,
        },
        spawn::{
            Standing, apply_spawn_and_extension_off, calc_spawn_and_extension_off,
            exec_spawn_cancel, exec_spawn_create, exec_spawn_recycle, exec_spawn_renew,
            exec_spawn_set_directions, tick_spawns, try_born_orphaned_creep,
        },
        structures::{
            run_invader_core_intents, tick_ruins, tick_structures_decay, tick_tombstones,
        },
        terminal_nodes::{
            maybe_respawn_terminal_node, rebuild_terminal_network, tick_terminal_nodes,
        },
        work::{exec_build, exec_dismantle, exec_repair},
    },
    state::{
        CreepExit, Outbox, PowerCreepExit, RoomIdGen, RoomState, TickReport, World, creation_order,
    },
    validate::{
        GlobalValidationCtx, IntentValidationCtx, validate_global_intent,
        validate_intent_with_network,
    },
};

pub(crate) fn step_world(
    world: &mut World,
    intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    global_intents: &[(UserId, GlobalIntent)],
    rule_mod: &dyn RuleMod,
) -> TickReport {
    let time = world.time;
    rebuild_terminal_network(world);
    let terminal_network = world.terminal_network.clone();
    let respawn_nodes = world.terminal_nodes_enabled;
    let safe_mode_users = world.users_with_active_safe_mode();
    let last_safe_mode_room = find_last_safe_mode_rooms(world, time, intents, &safe_mode_users);
    let mut remaining_gcl_slots = world.user_remaining_gcl_slots();
    let mut running_claimed_rooms = world.user_claimed_room_counts();
    let mut running_creep_names = world.existing_creep_names();
    let mut running_spawn_names = world.existing_spawn_names();
    let mut running_site_counts = world.user_construction_site_counts();
    let room_status_snapshot = world.room_status.clone();
    let (global_codes, accepted_global) = collect_global_intents(world, global_intents);

    for &room_name in intents.keys() {
        if world.rooms.contains_key(&room_name) {
            world.active_rooms.insert(room_name);
        }
    }
    let due_rooms: Vec<RoomName> = world
        .scheduled_wakes
        .iter()
        .filter(|&(_, &wake_at)| wake_at <= time)
        .map(|(&r, _)| r)
        .collect();
    for room_name in due_rooms {
        world.scheduled_wakes.remove(&room_name);
        if world.rooms.contains_key(&room_name) {
            world.active_rooms.insert(room_name);
        }
    }
    for &name in &world.active_rooms {
        world.scheduled_wakes.remove(&name);
    }

    let active_names: Vec<RoomName> = world.active_rooms.iter().copied().collect();
    let mut work = Vec::with_capacity(active_names.len());
    for name in active_names {
        if let Some(room) = world.rooms.remove(&name) {
            let room_intents = intents.get(&name).cloned().unwrap_or_default();
            let room_site_counts = running_site_counts.clone();
            let room_claimed_rooms = running_claimed_rooms.clone();
            let room_gcl_slots = remaining_gcl_slots.clone();
            let room_creep_names = running_creep_names.clone();
            let room_spawn_names = running_spawn_names.clone();
            advance_global_site_counts(&room, time, &room_intents, &mut running_site_counts);
            let room_gcl_capped = advance_global_claim_slots(
                &room,
                time,
                &room_intents,
                &safe_mode_users,
                &room_status_snapshot,
                &mut running_claimed_rooms,
                &mut remaining_gcl_slots,
            );
            advance_global_names(
                &room,
                time,
                &room_intents,
                &room_site_counts,
                &mut running_creep_names,
                &mut running_spawn_names,
            );
            let suppressed_safe_mode = suppressed_safe_mode_for_room(name, &last_safe_mode_room);
            let status_info = room_status_snapshot.get(&name).copied();
            let is_novice =
                status_info.is_some_and(|st| st.at(time).status == RoomStatusKind::Novice);
            let is_protected_area = status_info.is_some_and(|st| st.is_protected(time));
            let limits = RoomWorldLimits {
                safe_mode_users: safe_mode_users.clone(),
                suppressed_safe_mode,
                gcl_capped_users: room_gcl_capped,
                remaining_gcl_slots: room_gcl_slots,
                claimed_room_counts: room_claimed_rooms,
                existing_creep_names: room_creep_names,
                existing_spawn_names: room_spawn_names,
                site_counts: room_site_counts,
                room_status: room_status_snapshot.clone(),
                is_novice,
                is_protected_area,
                season12: world.season12_enabled,
            };
            work.push((name, room, room_intents, limits));
        }
    }

    let mut results: Vec<(RoomName, RoomState, Vec<ErrorCode>, Outbox)> = work
        .into_par_iter()
        .map(|(name, mut room, room_intents, limits)| {
            rule_mod.pre_room_tick(&mut room, time);
            let mut extra = Vec::new();
            rule_mod.extra_room_intents(&room, time, &mut extra);
            let (codes, outbox) = process_room_with_context(
                &mut room,
                time,
                &room_intents,
                &extra,
                terminal_network.as_ref(),
                respawn_nodes,
                &limits,
            );
            rule_mod.post_room_tick(&mut room, time);
            (name, room, codes, outbox)
        })
        .collect();

    keep_suiciding_power_creeps(&mut results, &accepted_global);
    let (mut report, nuked_pcs) = install_room_results(world, time, results, rule_mod);
    report.global_codes = global_codes;
    process_global_power_creeps(world, time, &accepted_global, &nuked_pcs);
    process_global_market(world, time, &accepted_global);
    process_global_flags(world, &accepted_global);
    tick_room_statuses(world, time);
    world.time = time + 1;
    rebuild_terminal_network(world);
    rule_mod.post_global_tick(world);
    report
}

/// Official `Room.createFlag` names an unnamed flag when called, against the flags at tick start
/// and those created earlier in the tick.
fn name_unnamed_flag(
    world: &World,
    user: UserId,
    intent: &GlobalIntent,
    ctx: &GlobalValidationCtx,
) -> GlobalIntent {
    let mut intent = intent.clone();
    if let GlobalIntent::Flag(overtick_types::FlagAction::Create { name: name @ None, .. }) =
        &mut intent
    {
        let taken = |n: &smol_str::SmolStr| {
            world.flags.contains_key(&(user, n.clone())) || ctx.created_flag(user, n)
        };
        *name =
            (1u32..).map(|idx| smol_str::SmolStr::from(format!("Flag{idx}"))).find(|n| !taken(n));
    }
    intent
}

fn apply_global_flag_action(world: &mut World, user: UserId, action: &overtick_types::FlagAction) {
    use overtick_types::{Flag, FlagAction, constants::FLAGS_LIMIT};
    match action {
        FlagAction::Create { room, pos, name, color, secondary_color } => {
            let count = world.flags.keys().filter(|(u, _)| *u == user).count();
            if count >= FLAGS_LIMIT {
                return;
            }
            let Some(flag_name) = name.clone() else {
                return;
            };
            if world.flags.contains_key(&(user, flag_name.clone())) {
                return;
            }
            world.flags.insert(
                (user, flag_name.clone()),
                Flag {
                    name: flag_name,
                    owner: user,
                    room: *room,
                    pos: *pos,
                    color: *color,
                    secondary_color: *secondary_color,
                },
            );
        }
        FlagAction::Remove { .. } => {}
        FlagAction::SetPosition { name, room, pos } => {
            if let Some(flag) = world.flags.get_mut(&(user, name.clone())) {
                flag.room = *room;
                flag.pos = *pos;
            }
        }
        FlagAction::SetColor { name, color, secondary_color } => {
            if let Some(flag) = world.flags.get_mut(&(user, name.clone())) {
                flag.color = *color;
                flag.secondary_color = *secondary_color;
            }
        }
    }
}

fn process_global_flags(world: &mut World, intents: &[(UserId, GlobalIntent)]) {
    use overtick_types::FlagAction;
    // Official `room/intents.js:12-21` runs all `removeFlag` before `createFlag`.
    for (user, intent) in intents {
        if let GlobalIntent::Flag(FlagAction::Remove { name }) = intent {
            world.flags.remove(&(*user, name.clone()));
        }
    }
    for (user, intent) in intents {
        if let GlobalIntent::Flag(action) = intent {
            apply_global_flag_action(world, *user, action);
        }
    }
}

fn collect_global_intents(
    world: &World,
    global_intents: &[(UserId, GlobalIntent)],
) -> (Vec<ErrorCode>, Vec<(UserId, GlobalIntent)>) {
    let mut ctx = GlobalValidationCtx::default();
    let mut codes = Vec::with_capacity(global_intents.len());
    let mut accepted = Vec::new();
    for (user, intent) in global_intents {
        let intent = name_unnamed_flag(world, *user, intent, &ctx);
        match validate_global_intent(world, *user, &intent, &ctx) {
            Ok(()) => {
                ctx.record(*user, &intent);
                codes.push(ErrorCode::Ok);
                accepted.push((*user, intent));
            }
            Err(code) => codes.push(code),
        }
    }
    (codes, accepted)
}

/// Official `suicidePowerCreep` acts on the pre-move object, so a power creep that suicides while
/// crossing an exit dies on the source room's edge tile.
fn keep_suiciding_power_creeps(
    results: &mut [(RoomName, RoomState, Vec<ErrorCode>, Outbox)],
    accepted: &[(UserId, GlobalIntent)],
) {
    let suiciding: FxHashSet<ObjId> = accepted
        .iter()
        .filter_map(|(_, intent)| match intent {
            GlobalIntent::PowerCreep(PowerCreepGlobalAction::Suicide(id)) => Some(*id),
            _ => None,
        })
        .collect();
    if suiciding.is_empty() {
        return;
    }
    for (_, room, _, outbox) in results {
        let (stay, leave): (Vec<_>, Vec<_>) = std::mem::take(&mut outbox.power_creep_exits)
            .into_iter()
            .partition(|e| suiciding.contains(&e.power_creep.id));
        outbox.power_creep_exits = leave;
        room.power_creeps.extend(stay.into_iter().map(|e| e.power_creep));
    }
}

fn install_room_results(
    world: &mut World,
    time: u32,
    results: Vec<(RoomName, RoomState, Vec<ErrorCode>, Outbox)>,
    rule_mod: &dyn RuleMod,
) -> (TickReport, std::collections::BTreeSet<ObjId>) {
    world.observed_rooms.clear();
    let nodes_enabled = world.terminal_nodes_enabled;
    let mut report = TickReport::default();
    let mut nuked_pcs = std::collections::BTreeSet::new();
    let mut outboxes: Vec<(RoomName, Outbox)> = Vec::with_capacity(results.len());
    for (name, room, codes, outbox) in results {
        let next_wake = if outbox.needs_follow_up_tick {
            Some(time + 1)
        } else {
            next_room_wake_time(&room, time, nodes_enabled)
        };
        world.rooms.insert(name, room);
        match next_wake {
            Some(t) if t <= time + 1 => {
                world.scheduled_wakes.remove(&name);
            }
            Some(t) => {
                world.active_rooms.remove(&name);
                world.scheduled_wakes.insert(name, t);
            }
            None => {
                world.active_rooms.remove(&name);
                world.scheduled_wakes.remove(&name);
            }
        }
        if !codes.is_empty() {
            report.codes.insert(name, codes);
        }
        outboxes.push((name, outbox));
    }

    outboxes.sort_by_key(|(name, _)| *name);
    for (from_room, outbox) in outboxes {
        nuked_pcs.extend(outbox.nuked_power_creeps.iter().copied());
        drain_outbox(world, from_room, time, outbox, rule_mod);
    }
    (report, nuked_pcs)
}

/// Clears expired `Novice`/`Respawn` room statuses and removes only timed/newbie walls
/// (preserving player-built permanent perimeter walls).
fn tick_room_statuses(world: &mut World, time: u32) {
    let expired: Vec<RoomName> = world
        .room_status
        .iter()
        .filter(|(_, info)| info.status != info.at(time).status)
        .map(|(&r, _)| r)
        .collect();
    for rname in expired {
        world.room_status.remove(&rname);
        if let Some(room) = world.rooms.get_mut(&rname) {
            room.structures.retain(|s| {
                !matches!(
                    s.data,
                    StructureData::ConstructedWall { decay_time: Some(_), .. }
                        | StructureData::ConstructedWall { newbie_wall: true, .. }
                )
            });
            world.active_rooms.insert(rname);
        }
    }
}

fn effective_room_status(world: &World, room: RoomName, time: u32) -> RoomStatusInfo {
    world.room_status.get(&room).copied().unwrap_or_default().at(time)
}

fn can_enter_room(world: &World, from: RoomName, dest: RoomName, time: u32) -> bool {
    let dest_info = effective_room_status(world, dest, time);
    if dest_info.status == overtick_types::RoomStatusKind::Closed {
        return false;
    }
    let from_info = effective_room_status(world, from, time);
    if dest_info.is_protected(time) || from_info.is_protected(time) {
        return from_info == dest_info;
    }
    true
}

fn next_room_wake_time(room: &RoomState, time: u32, terminal_nodes_enabled: bool) -> Option<u32> {
    if room_needs_immediate_next_tick(room, terminal_nodes_enabled) {
        return Some(time + 1);
    }
    let mut earliest: Option<u32> = None;
    let mut schedule = |t: u32| {
        earliest = Some(earliest.map_or(t, |cur| cur.min(t)));
    };
    collect_ephemeral_wakes(room, &mut schedule);
    collect_natural_wakes(room, time, &mut schedule);
    collect_structure_wakes(room, time, &mut schedule);
    earliest
}

fn room_needs_immediate_next_tick(room: &RoomState, terminal_nodes_enabled: bool) -> bool {
    if !room.events.is_empty()
        || !room.actions.is_empty()
        || !room.creeps.is_empty()
        || !room.power_creeps.is_empty()
        || !room.sites.is_empty()
        || !room.resources.is_empty()
        || !room.effects.is_empty()
    {
        return true;
    }
    terminal_nodes_enabled
        && !room.structures.iter().any(|s| s.structure_type() == StructureType::TerminalNode)
}

fn collect_ephemeral_wakes(room: &RoomState, schedule: &mut impl FnMut(u32)) {
    for t in &room.tombstones {
        schedule(t.decay_time.saturating_sub(1));
    }
    for r in &room.ruins {
        schedule(r.decay_time.saturating_sub(1));
    }
    for n in &room.nukes {
        schedule(n.land_time.saturating_sub(1));
    }
    for d in &room.deposits {
        if d.decay_time > 0 {
            schedule(d.decay_time.saturating_sub(1));
        }
    }
}

fn collect_natural_wakes(room: &RoomState, time: u32, schedule: &mut impl FnMut(u32)) {
    for s in &room.sources {
        if let Some(rt) = s.next_regeneration_time {
            schedule(rt.saturating_sub(1));
        } else if s.energy < s.energy_capacity {
            schedule(time + 1);
        }
    }
    for m in &room.minerals {
        if let Some(rt) = m.next_regeneration_time {
            schedule(rt.saturating_sub(1));
        } else if m.amount == 0 {
            schedule(time + 1);
        }
    }
}

fn collect_structure_wakes(room: &RoomState, time: u32, schedule: &mut impl FnMut(u32)) {
    for s in &room.structures {
        match &s.data {
            StructureData::Spawn { spawning, .. } => {
                let needs_regen = s.owner.is_some_and(|u| {
                    room.energy_available(u) < overtick_types::constants::SPAWN_ENERGY_CAPACITY
                });
                if spawning.is_some() || needs_regen {
                    schedule(time + 1);
                }
            }
            StructureData::Road { next_decay_time }
            | StructureData::Container { next_decay_time }
            | StructureData::Rampart { next_decay_time, .. } => {
                schedule(next_decay_time.saturating_sub(1));
            }
            StructureData::PowerBank { decay_time } => schedule(decay_time.saturating_sub(1)),
            StructureData::ConstructedWall { decay_time: Some(dt), .. } => {
                schedule(dt.saturating_sub(1));
            }
            StructureData::Portal { decay_time, unstable_time, .. } => {
                if let Some(dt) = decay_time {
                    schedule(dt.saturating_add(1));
                }
                if let Some(ut) = unstable_time {
                    schedule(*ut);
                }
            }
            StructureData::Link { cooldown } | StructureData::Extractor { cooldown }
                if *cooldown > 0 =>
            {
                schedule(time + 1);
            }
            _ => collect_special_structure_wakes(s, time, schedule),
        }
    }
}

fn collect_special_structure_wakes(s: &Structure, time: u32, schedule: &mut impl FnMut(u32)) {
    match &s.data {
        StructureData::KeeperLair { next_spawn_time } => {
            schedule(next_spawn_time.map_or(time + 1, |t| t.saturating_sub(1)));
        }
        StructureData::InvaderCore { .. } => schedule(time + 1),
        StructureData::TerminalNode { active } => {
            if !*active || s.hits < overtick_types::constants::TERMINAL_NODE_HITS {
                schedule(time + 1);
            }
        }
        StructureData::Controller { .. } => collect_controller_wakes(s, time, schedule),
        _ => {}
    }
}

fn collect_controller_wakes(s: &Structure, time: u32, schedule: &mut impl FnMut(u32)) {
    let StructureData::Controller {
        level,
        downgrade_time,
        safe_mode,
        safe_mode_cooldown,
        upgrade_blocked,
        reservation,
        ..
    } = &s.data
    else {
        return;
    };
    if let Some(res) = reservation {
        schedule(res.end_time.saturating_sub(1));
    }
    if s.owner.is_none() || s.owner == Some(UserId::INVADER) {
        return;
    }
    if let Some(dt) = downgrade_time {
        schedule(dt.saturating_sub(1));
    } else if *level > 0 {
        schedule(time + 1);
    }
    for &t in [safe_mode, safe_mode_cooldown, upgrade_blocked].into_iter().flatten() {
        if t > time {
            schedule(t.saturating_sub(1));
        }
    }
}

fn drain_outbox(
    world: &mut World,
    from_room: RoomName,
    time: u32,
    outbox: Outbox,
    rule_mod: &dyn RuleMod,
) {
    for exit in outbox.exits {
        deliver_exit(world, from_room, time, exit);
    }
    for pc_exit in outbox.power_creep_exits {
        deliver_power_creep_exit(world, from_room, time, pc_exit);
    }
    for send in outbox.terminal_sends {
        if rule_mod.allow_terminal_send(world, &send) {
            deliver_terminal_send(world, time, &send);
        }
    }
    // Official vision comes from the observer's `observeRoom` field, gone with the observer.
    for (observer, user, room_name) in outbox.observed_rooms {
        if world.rooms.get(&from_room).is_some_and(|r| r.structure(observer).is_some()) {
            world.observed_rooms.entry(user).or_default().insert(room_name);
        }
    }
    for (user, gcl_delta) in outbox.gcl_gains {
        if let Some(u) = world.users.get_mut(&user) {
            u.gcl = u.gcl.saturating_add(gcl_delta);
        }
    }
    for (user, power_delta) in outbox.power_gains {
        if let Some(u) = world.users.get_mut(&user) {
            u.power = u.power.saturating_add(power_delta);
        }
    }
    deliver_nuke_launches(world, time, outbox.nuke_launches);
}

fn deliver_nuke_launches(world: &mut World, time: u32, launches: Vec<crate::state::NukeLaunch>) {
    for launch in launches {
        let dest_protected =
            effective_room_status(world, launch.target_room, time).is_protected(time);
        if dest_protected || !world.rooms.contains_key(&launch.target_room) {
            continue;
        }
        let id = world.alloc_global_id(time);
        if let Some(dest_room) = world.rooms.get_mut(&launch.target_room) {
            dest_room.nukes.push(Nuke {
                id,
                pos: launch.target_pos,
                launch_room: launch.launch_room,
                land_time: launch.land_time,
            });
            world.active_rooms.insert(launch.target_room);
        }
    }
}

fn deliver_terminal_send(world: &mut World, time: u32, send: &crate::state::TerminalTransfer) {
    if !world.has_terminal_connection(send.sender_room, send.target_room) {
        return;
    }
    let Some((recipient, free_space)) = world.rooms.get(&send.target_room).and_then(|r| {
        r.structures
            .iter()
            .find(|s| s.structure_type() == StructureType::Terminal && s.owner.is_some())
            .and_then(|s| Some((s.owner?, s.store.free_for(send.resource))))
    }) else {
        return;
    };
    let amount = send.amount.min(free_space);
    if amount == 0 {
        return;
    }
    let Some(sender) = charge_sender_terminal(world, time, send, amount) else {
        return;
    };
    if let Some(dest_room) = world.rooms.get_mut(&send.target_room)
        && let Some(dest_term) = dest_room
            .structures
            .iter_mut()
            .find(|s| s.structure_type() == StructureType::Terminal && s.owner.is_some())
    {
        dest_term.store.add(send.resource, amount);
        world.active_rooms.insert(send.target_room);
        let id = world.alloc_global_id(time);
        world.transactions.push(overtick_types::MarketTransaction {
            id,
            time,
            sender,
            recipient: Some(recipient),
            resource_type: send.resource,
            amount,
            from: Some(send.sender_room),
            to: Some(send.target_room),
            order_id: None,
            order_type: None,
            order_price_milli: None,
            description: send.description.as_deref().map(|d| d.replace('<', "&lt;").into()),
        });
    }
}

fn charge_sender_terminal(
    world: &mut World,
    time: u32,
    send: &crate::state::TerminalTransfer,
    amount: u32,
) -> Option<Option<UserId>> {
    let src_room = world.rooms.get_mut(&send.sender_room)?;
    let (energy_cost, cooldown) = terminal_send_cost_and_cooldown(src_room, time, send, amount);
    let term = src_room.structure_mut(send.sender_id)?;
    if matches!(term.data, StructureData::Terminal { cooldown_time } if cooldown_time > time) {
        return None;
    }
    // Official `global-intents/market.js:26-36` checks sender stock against the full requested
    // `intent.amount` before clamping to recipient free space.
    let needed_energy =
        if send.resource == ResourceType::Energy { amount + energy_cost } else { energy_cost };
    if term.store.amount(send.resource) < send.amount
        || term.store.amount(ResourceType::Energy) < needed_energy
    {
        return None;
    }
    let owner = term.owner;
    term.store.remove(send.resource, amount);
    term.store.remove(ResourceType::Energy, energy_cost);
    if let StructureData::Terminal { ref mut cooldown_time } = term.data {
        *cooldown_time = time + cooldown;
    }
    Some(owner)
}

fn terminal_send_cost_and_cooldown(
    src_room: &RoomState,
    time: u32,
    send: &crate::state::TerminalTransfer,
    amount: u32,
) -> (u32, u32) {
    let mut energy_cost = overtick_types::constants::terminal_energy_cost(
        amount,
        send.sender_room.distance_to(send.target_room),
    );
    let mut cooldown = overtick_types::constants::TERMINAL_COOLDOWN;
    // Official global-intents/market.js checks strict `endTime > gameTime` on execution.
    if let Some(eff) = src_room.effects.get(&send.sender_id).and_then(|list| {
        list.iter().find(|e| {
            e.id == overtick_types::PowerId::OperateTerminal.effect_id() && e.end_time > time
        })
    }) {
        let factor = overtick_types::PowerId::OperateTerminal.info().effect_for(eff.level);
        energy_cost = (f64::from(energy_cost) * factor).ceil() as u32;
        cooldown = (f64::from(cooldown) * factor).round() as u32;
    }
    (energy_cost, cooldown)
}

/// Official rooms tick their objects in creation order, which a walk between rooms keeps.
fn creation_slot<T>(items: &[T], id: ObjId, id_of: impl Fn(&T) -> ObjId) -> usize {
    let key = creation_order(id);
    items.iter().position(|i| creation_order(id_of(i)) > key).unwrap_or(items.len())
}

fn deliver_exit(world: &mut World, from_room: RoomName, time: u32, exit: CreepExit) {
    let target = if can_enter_room(world, from_room, exit.dest_room, time)
        && world.rooms.contains_key(&exit.dest_room)
    {
        exit.dest_room
    } else {
        from_room
    };
    if let Some(dest_room) = world.rooms.get_mut(&target) {
        let mut creep = exit.creep;
        if target == exit.dest_room {
            creep.pos = exit.dest_pos;
        }
        let slot = creation_slot(&dest_room.creeps, creep.id, |c| c.id);
        dest_room.creeps.insert(slot, creep);
        world.active_rooms.insert(target);
    }
}

fn deliver_power_creep_exit(
    world: &mut World,
    from_room: RoomName,
    time: u32,
    exit: PowerCreepExit,
) {
    let target = if can_enter_room(world, from_room, exit.dest_room, time)
        && world.rooms.contains_key(&exit.dest_room)
    {
        exit.dest_room
    } else {
        from_room
    };
    if let Some(dest_room) = world.rooms.get_mut(&target) {
        let mut pc = exit.power_creep;
        let id = pc.id;
        if target == exit.dest_room {
            pc.pos = exit.dest_pos;
        }
        let slot = creation_slot(&dest_room.power_creeps, id, |c| c.id);
        dest_room.power_creeps.insert(slot, pc);
        world.active_rooms.insert(target);
        if let Some(acc) = world.power_creeps.get_mut(&id) {
            acc.room = Some(target);
        }
    }
}

struct RoomExecCtx {
    id_gen: RoomIdGen,
    ledger: CombatLedger,
    planner: MovementPlanner,
    fatigue: FatigueLedger,
    ctrl_state: ControllerTickState,
    extractor_cooldowns: Vec<ObjId>,
    deposit_cooldowns: Vec<(ObjId, u32)>,
    pending_creeps: Vec<overtick_types::Creep>,
    expired_keepers: Vec<ObjId>,
    pending_structures: Vec<Structure>,
    built: Vec<ObjId>,
    piles_due: Vec<(crate::state::CreationKey, ObjId)>,
    pending_exits: Vec<(ObjId, RoomName, Pos)>,
    pending_pc_exits: Vec<(ObjId, RoomName, Pos)>,
    core_just_deployed: Option<ObjId>,
}

pub fn process_room(
    room: &mut RoomState,
    time: u32,
    intents: &[(UserId, Intent)],
) -> (Vec<ErrorCode>, Outbox) {
    process_room_with_network(room, time, intents, None, false)
}

#[derive(Default)]
struct RoomWorldLimits {
    safe_mode_users: std::collections::BTreeSet<UserId>,
    suppressed_safe_mode: std::collections::BTreeSet<UserId>,
    gcl_capped_users: std::collections::BTreeSet<UserId>,
    remaining_gcl_slots: BTreeMap<UserId, u32>,
    claimed_room_counts: BTreeMap<UserId, u32>,
    existing_creep_names: BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
    existing_spawn_names: BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
    site_counts: BTreeMap<UserId, usize>,
    room_status: BTreeMap<RoomName, RoomStatusInfo>,
    is_novice: bool,
    is_protected_area: bool,
    season12: bool,
}

pub fn process_room_with_network(
    room: &mut RoomState,
    time: u32,
    intents: &[(UserId, Intent)],
    terminal_network: Option<&TerminalNetwork>,
    respawn_terminal_node: bool,
) -> (Vec<ErrorCode>, Outbox) {
    let limits = RoomWorldLimits::default();
    process_room_with_context(
        room,
        time,
        intents,
        &[],
        terminal_network,
        respawn_terminal_node,
        &limits,
    )
}

fn process_room_with_context(
    room: &mut RoomState,
    time: u32,
    intents: &[(UserId, Intent)],
    extra_intents: &[(UserId, Intent)],
    terminal_network: Option<&TerminalNetwork>,
    respawn_terminal_node: bool,
    limits: &RoomWorldLimits,
) -> (Vec<ErrorCode>, Outbox) {
    room.events.clear();
    room.actions.clear();
    for c in &mut room.creeps {
        c.say = None;
    }
    for pc in &mut room.power_creeps {
        pc.say = None;
    }
    let mut exec = RoomExecCtx {
        id_gen: RoomIdGen::new(room.name, time),
        ledger: CombatLedger::default(),
        planner: MovementPlanner::default(),
        fatigue: FatigueLedger::default(),
        ctrl_state: ControllerTickState::default(),
        extractor_cooldowns: Vec::new(),
        deposit_cooldowns: Vec::new(),
        pending_creeps: Vec::new(),
        expired_keepers: Vec::new(),
        pending_structures: Vec::new(),
        built: Vec::new(),
        piles_due: Vec::new(),
        pending_exits: Vec::new(),
        pending_pc_exits: Vec::new(),
        core_just_deployed: None,
    };
    let pre_ctrl_owner_level = controller_owner_and_level(room);
    let pre_tick_node_ids: Vec<ObjId> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::TerminalNode)
        .map(|s| s.id)
        .collect();
    if respawn_terminal_node {
        maybe_respawn_terminal_node(room, &mut exec.id_gen, &mut exec.pending_structures, time);
    }

    exec.ledger.record_start_ttl(room, time);
    exec.fatigue.init(room);

    let (codes, mut table) = collect_intents(room, time, intents, terminal_network, limits);
    pretick_nukes(room, time, &mut table);
    // Run NPC pretick before deploying a newly due core so newly created stronghold towers
    // do not fire on the exact deployment tick (matching official `stronghold.js:390-393`).
    run_npc_pretick(room, time, &mut table, limits.season12);
    exec.core_just_deployed = crate::stronghold::maybe_deploy_core(room, &mut exec.id_gen, time);
    let mut extra_ctx = IntentValidationCtx::default();
    for (user, intent) in extra_intents {
        record_valid_intent(room, *user, intent, &mut extra_ctx, &mut table);
    }

    let mut outbox = Outbox::default();
    let spawn_off = calc_spawn_and_extension_off(room);
    execute_intents_in_user_order(
        room,
        &mut exec,
        &mut outbox,
        time,
        &table,
        &limits.gcl_capped_users,
        limits.is_novice,
        limits.is_protected_area,
    );

    let safe_mode_owner = room.safe_mode_owner(time);
    exec.planner.resolve(room, safe_mode_owner);

    let energy_available_snapshot = room_spawn_energy_snapshot(room);

    // Official `processor.js` iterates `roomObjects` in creation order: worldgen objects and
    // structures (spawns included) predate a nuke, which flies 50 000 ticks, and it predates
    // every live creep.
    tick_controller(room, &exec.ctrl_state, time, limits.is_novice);
    // Piles are dropped by creeps, so most tick among or after them, in their own creation slot.
    exec.piles_due = piles_due(room, &exec.id_gen);
    let oldest_mover = room
        .creeps
        .iter()
        .map(|c| c.id)
        .chain(room.power_creeps.iter().map(|c| c.id))
        .min_by_key(|&id| creation_order(id));
    decay_piles_before(room, &mut exec.piles_due, oldest_mover);
    tick_sources(room, time);
    tick_deposits(room, &exec.deposit_cooldowns, time);
    tick_minerals_and_extractors(room, &exec.extractor_cooldowns, time);
    tick_structures_decay(room, &mut exec.id_gen, &exec.planner, time);
    tick_keeper_lairs(
        room,
        &mut exec.id_gen,
        &mut exec.pending_creeps,
        &mut exec.expired_keepers,
        time,
    );
    tick_spawns(room, &exec.id_gen, &exec.planner, energy_available_snapshot, time);
    tick_nukes(room, &mut outbox, &exec.id_gen, time, limits.is_protected_area);
    tick_ruins(room, &mut exec.id_gen, time);
    tick_creeps(room, &mut exec, time);
    tick_power_creeps(room, &mut exec, &outbox.nuked_power_creeps, time);
    decay_piles_before(room, &mut exec.piles_due, None);
    exec.fatigue.commit(room);
    tick_links(room);
    tick_tombstones(room, &mut exec.id_gen, time);
    flush_creep_exits(room, exec.pending_exits, &mut outbox);
    flush_power_creep_exits(room, exec.pending_pc_exits, &mut outbox);
    tick_terminal_nodes(room, &pre_tick_node_ids);

    outbox.gcl_gains.extend(exec.ctrl_state.gcl_gains);

    if !exec.expired_keepers.is_empty() {
        room.creeps.retain(|c| !exec.expired_keepers.contains(&c.id));
    }
    room.creeps.extend(exec.pending_creeps);
    room.structures.extend(exec.pending_structures);
    // Official loses updates to a structure built this tick (it has no `_id` yet), so what was
    // dropped into a new container is gone.
    for s in room.structures.iter_mut().filter(|s| exec.built.contains(&s.id)) {
        s.store.clear();
    }
    apply_spawn_and_extension_off(room, &spawn_off);

    if controller_owner_and_level(room) != pre_ctrl_owner_level {
        outbox.needs_follow_up_tick = true;
    }

    (codes, outbox)
}

fn controller_owner_and_level(room: &RoomState) -> Option<(Option<UserId>, u8)> {
    room.controller().and_then(|c| match c.data {
        StructureData::Controller { level, .. } => Some((c.owner, level)),
        _ => None,
    })
}

fn room_spawn_energy_snapshot(room: &RoomState) -> u32 {
    room.structures
        .iter()
        .filter(|s| {
            !s.off && matches!(s.structure_type(), StructureType::Spawn | StructureType::Extension)
        })
        .map(|s| s.store.amount(ResourceType::Energy))
        .sum()
}

fn advance_global_site_counts(
    room: &RoomState,
    time: u32,
    room_intents: &[(UserId, Intent)],
    running_site_counts: &mut BTreeMap<UserId, usize>,
) {
    let has_create = room_intents
        .iter()
        .any(|(_, i)| matches!(i, Intent::Room(RoomAction::CreateConstructionSite { .. })));
    if !has_create {
        return;
    }
    let mut ctx = IntentValidationCtx::with_world_limits(
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
        running_site_counts.clone(),
    );
    for (user, intent) in room_intents {
        if matches!(intent, Intent::Room(RoomAction::CreateConstructionSite { .. }))
            && validate_intent_with_network(room, time, *user, intent, &ctx, None).is_ok()
        {
            ctx.record_accepted_intent(room, *user, intent);
            *running_site_counts.entry(*user).or_default() += 1;
        }
    }
}

fn find_last_safe_mode_rooms(
    world: &World,
    time: u32,
    intents: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    safe_mode_users: &std::collections::BTreeSet<UserId>,
) -> BTreeMap<UserId, RoomName> {
    let ctx = IntentValidationCtx::with_safe_mode_users(safe_mode_users.clone());
    let mut winners = BTreeMap::new();
    for (&name, room_intents) in intents {
        let Some(room) = world.rooms.get(&name) else {
            continue;
        };
        for (user, intent) in room_intents {
            if matches!(
                intent,
                Intent::Controller { action: ControllerAction::ActivateSafeMode, .. }
            ) && validate_intent_with_network(room, time, *user, intent, &ctx, None).is_ok()
            {
                winners.insert(*user, name);
            }
        }
    }
    winners
}

fn suppressed_safe_mode_for_room(
    room_name: RoomName,
    winners: &BTreeMap<UserId, RoomName>,
) -> std::collections::BTreeSet<UserId> {
    winners.iter().filter_map(|(&u, &w)| (w != room_name).then_some(u)).collect()
}

#[allow(clippy::too_many_arguments)]
fn advance_global_claim_slots(
    room: &RoomState,
    time: u32,
    room_intents: &[(UserId, Intent)],
    safe_mode_users: &std::collections::BTreeSet<UserId>,
    room_status: &BTreeMap<RoomName, RoomStatusInfo>,
    claimed_rooms: &mut BTreeMap<UserId, u32>,
    remaining_slots: &mut BTreeMap<UserId, u32>,
) -> std::collections::BTreeSet<UserId> {
    let capped: std::collections::BTreeSet<UserId> =
        remaining_slots.iter().filter_map(|(&u, &rem)| (rem == 0).then_some(u)).collect();
    let has_claim = room_intents
        .iter()
        .any(|(_, i)| matches!(i, Intent::Creep { action: CreepAction::ClaimController(_), .. }));
    if !has_claim {
        return capped;
    }
    let mut ctx = IntentValidationCtx::with_world_limits(
        safe_mode_users.clone(),
        capped.clone(),
        BTreeMap::new(),
    )
    .with_gcl_slots(remaining_slots.clone())
    .with_claimed_rooms(claimed_rooms.clone())
    .with_room_status(room_status.clone());
    for (user, intent) in room_intents {
        if matches!(intent, Intent::Creep { action: CreepAction::ClaimController(_), .. })
            && validate_intent_with_network(room, time, *user, intent, &ctx, None).is_ok()
        {
            ctx.record_claim(*user);
            *claimed_rooms.entry(*user).or_default() += 1;
            if let Some(rem) = remaining_slots.get_mut(user) {
                *rem = rem.saturating_sub(1);
            }
        }
    }
    capped
}

fn advance_global_names(
    room: &RoomState,
    time: u32,
    room_intents: &[(UserId, Intent)],
    site_counts: &BTreeMap<UserId, usize>,
    creep_names: &mut BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
    spawn_names: &mut BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
) {
    let has_named = room_intents.iter().any(|(_, i)| {
        matches!(
            i,
            Intent::Spawn { action: overtick_types::SpawnAction::SpawnCreep { .. }, .. }
                | Intent::Room(RoomAction::CreateConstructionSite {
                    structure_type: StructureType::Spawn,
                    ..
                })
        )
    });
    if !has_named {
        return;
    }
    let mut ctx = IntentValidationCtx::with_world_limits(
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
        site_counts.clone(),
    )
    .with_existing_names(creep_names, spawn_names);
    for (user, intent) in room_intents {
        record_validated_global_name(room, time, *user, intent, &mut ctx, creep_names, spawn_names);
    }
}

fn record_validated_global_name(
    room: &RoomState,
    time: u32,
    user: UserId,
    intent: &Intent,
    ctx: &mut IntentValidationCtx,
    creep_names: &mut BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
    spawn_names: &mut BTreeMap<UserId, std::collections::BTreeSet<smol_str::SmolStr>>,
) {
    match intent {
        Intent::Spawn { action: overtick_types::SpawnAction::SpawnCreep { name, .. }, .. }
            if !name.is_empty()
                && validate_intent_with_network(room, time, user, intent, ctx, None).is_ok() =>
        {
            ctx.record_accepted_intent(room, user, intent);
            creep_names.entry(user).or_default().insert(name.clone());
        }
        Intent::Room(RoomAction::CreateConstructionSite {
            structure_type: StructureType::Spawn,
            name: Some(name),
            ..
        }) if validate_intent_with_network(room, time, user, intent, ctx, None).is_ok() => {
            ctx.record_accepted_intent(room, user, intent);
            spawn_names.entry(user).or_default().insert(name.clone());
        }
        Intent::Room(RoomAction::CreateConstructionSite {
            structure_type: StructureType::Spawn,
            name: None,
            ..
        }) if validate_intent_with_network(room, time, user, intent, ctx, None).is_ok() => {
            let chosen = ctx.next_unique_spawn_name(room, user);
            ctx.record_accepted_intent(room, user, intent);
            spawn_names.entry(user).or_default().insert(chosen);
        }
        _ => {}
    }
}

fn collect_intents(
    room: &RoomState,
    time: u32,
    intents: &[(UserId, Intent)],
    terminal_network: Option<&TerminalNetwork>,
    limits: &RoomWorldLimits,
) -> (Vec<ErrorCode>, RoomIntentTable) {
    let mut ctx = IntentValidationCtx::with_world_limits(
        limits.safe_mode_users.clone(),
        limits.gcl_capped_users.clone(),
        limits.site_counts.clone(),
    )
    .with_gcl_slots(limits.remaining_gcl_slots.clone())
    .with_claimed_rooms(limits.claimed_room_counts.clone())
    .with_existing_names(&limits.existing_creep_names, &limits.existing_spawn_names)
    .with_room_status(limits.room_status.clone());
    let mut table = RoomIntentTable::default();
    let mut codes = Vec::with_capacity(intents.len());

    for (user, intent) in intents {
        match validate_intent_with_network(room, time, *user, intent, &ctx, terminal_network) {
            Ok(()) => {
                codes.push(ErrorCode::Ok);
                let suppressed = matches!(
                    intent,
                    Intent::Controller { action: ControllerAction::ActivateSafeMode, .. }
                ) && limits.suppressed_safe_mode.contains(user);
                if !suppressed {
                    record_valid_intent(room, *user, intent, &mut ctx, &mut table);
                }
            }
            Err(code) => codes.push(code),
        }
    }

    (codes, table)
}

fn record_valid_intent(
    room: &RoomState,
    user: UserId,
    intent: &Intent,
    ctx: &mut IntentValidationCtx,
    table: &mut RoomIntentTable,
) {
    let resolved_intent = match intent {
        Intent::Room(RoomAction::CreateConstructionSite {
            pos,
            structure_type: StructureType::Spawn,
            name: None,
        }) => Some(Intent::Room(RoomAction::CreateConstructionSite {
            pos: *pos,
            structure_type: StructureType::Spawn,
            name: Some(ctx.next_unique_spawn_name(room, user)),
        })),
        _ => None,
    };
    let intent = resolved_intent.as_ref().unwrap_or(intent);
    ctx.record_accepted_intent(room, user, intent);
    match intent {
        Intent::Creep { actor, action } => {
            if room.creep(*actor).is_none_or(|c| c.owner != user) {
                return;
            }
            let redirect = matches!(
                action,
                CreepAction::Transfer { target, resource: ResourceType::Energy, .. }
                    if room.structure(*target).is_some_and(|s| s.structure_type() == StructureType::Controller)
            );
            let frozen = freeze_creep_action(room, *actor, action);
            table.record_creep(user, *actor, &frozen, redirect);
        }
        Intent::Spawn { actor, action } => table.record_spawn(user, *actor, action),
        Intent::Tower { actor, action } => table.record_tower(user, *actor, action),
        Intent::Lab { actor, action } => table.record_lab(user, *actor, action),
        Intent::Controller { actor, action } => table.record_controller(user, *actor, action),
        Intent::LinkTransfer { actor, target, amount } => {
            let frozen = freeze_link_transfer(room, *actor, *target, *amount);
            table.record_link_transfer(user, *actor, *target, frozen);
        }
        Intent::TerminalSend { actor, resource, amount, target_room, description } => {
            table.record_terminal_send(
                user,
                *actor,
                *resource,
                *amount,
                *target_room,
                description.clone(),
            );
        }
        Intent::ObserveRoom { actor, target_room } => {
            table.record_observe_room(user, *actor, *target_room);
        }
        Intent::ProcessPower { actor } => table.record_process_power(user, *actor),
        Intent::LaunchNuke { actor, target_room, target_pos } => {
            table.record_launch_nuke(user, *actor, *target_room, *target_pos);
        }
        Intent::FactoryProduce { actor, resource } => {
            table.record_factory_produce(user, *actor, *resource);
        }
        Intent::SetPublic { actor, is_public } => {
            table.record_rampart_public(user, *actor, *is_public);
        }
        Intent::PowerCreep { actor, action } => {
            let frozen = freeze_pc_action(room, *actor, action);
            table.record_power_creep(user, *actor, &frozen);
        }
        Intent::Room(action) => table.record_room_action(user, action.clone()),
    }
}

fn freeze_actor_logistics(
    room: &RoomState,
    actor_store: Option<&overtick_types::Store>,
    target: Option<ObjId>,
    resource: ResourceType,
    is_withdraw: bool,
) -> u32 {
    let Some(store) = actor_store else {
        return 0;
    };
    let Some(tid) = target else {
        return store.amount(resource);
    };
    if is_withdraw {
        store.free_for(resource).min(pre_tick_withdraw_held(room, tid, resource))
    } else {
        store.amount(resource).min(pre_tick_transfer_free(room, tid, resource))
    }
}

fn freeze_creep_action(room: &RoomState, actor: ObjId, action: &CreepAction) -> CreepAction {
    let store = room.creep(actor).map(|c| &c.store);
    match action {
        CreepAction::Drop { resource, amount } if amount.unwrap_or(0) == 0 => CreepAction::Drop {
            resource: *resource,
            amount: Some(freeze_actor_logistics(room, store, None, *resource, false)),
        },
        CreepAction::Transfer { target, resource, amount } if amount.unwrap_or(0) == 0 => {
            CreepAction::Transfer {
                target: *target,
                resource: *resource,
                amount: Some(freeze_actor_logistics(room, store, Some(*target), *resource, false)),
            }
        }
        CreepAction::Withdraw { target, resource, amount } if amount.unwrap_or(0) == 0 => {
            CreepAction::Withdraw {
                target: *target,
                resource: *resource,
                amount: Some(freeze_actor_logistics(room, store, Some(*target), *resource, true)),
            }
        }
        other => other.clone(),
    }
}

fn freeze_pc_action(room: &RoomState, actor: ObjId, action: &PowerCreepAction) -> PowerCreepAction {
    let store = room.power_creep(actor).map(|p| &p.store);
    match action {
        PowerCreepAction::Drop { resource, amount } if amount.unwrap_or(0) == 0 => {
            PowerCreepAction::Drop {
                resource: *resource,
                amount: Some(freeze_actor_logistics(room, store, None, *resource, false)),
            }
        }
        PowerCreepAction::Transfer { target, resource, amount } if amount.unwrap_or(0) == 0 => {
            PowerCreepAction::Transfer {
                target: *target,
                resource: *resource,
                amount: Some(freeze_actor_logistics(room, store, Some(*target), *resource, false)),
            }
        }
        PowerCreepAction::Withdraw { target, resource, amount } if amount.unwrap_or(0) == 0 => {
            PowerCreepAction::Withdraw {
                target: *target,
                resource: *resource,
                amount: Some(freeze_actor_logistics(room, store, Some(*target), *resource, true)),
            }
        }
        other => other.clone(),
    }
}

fn freeze_link_transfer(
    room: &RoomState,
    actor: ObjId,
    target: ObjId,
    amount: Option<u32>,
) -> Option<u32> {
    if amount.is_some_and(|a| a > 0) {
        return amount;
    }
    let held = room.structure(actor).map_or(0, |s| s.store.amount(ResourceType::Energy));
    let free = room.structure(target).map_or(0, |s| s.store.free_for(ResourceType::Energy));
    Some(held.min(free))
}

fn pre_tick_transfer_free(room: &RoomState, target_id: ObjId, resource: ResourceType) -> u32 {
    if let Some(c) = room.creep(target_id) {
        return c.store.free_for(resource);
    }
    if let Some(pc) = room.power_creep(target_id) {
        return pc.store.free_for(resource);
    }
    if let Some(s) = room.structure(target_id) {
        if s.structure_type() == StructureType::Lab && resource != ResourceType::Energy {
            return match overtick_rules::lab_mineral(&s.store) {
                Some((cur, _)) if cur != resource => 0,
                _ => LAB_MINERAL_CAPACITY.saturating_sub(s.store.amount(resource)),
            };
        }
        return s.store.free_for(resource);
    }
    0
}

fn pre_tick_withdraw_held(room: &RoomState, target_id: ObjId, resource: ResourceType) -> u32 {
    if let Some(s) = room.structure(target_id) {
        return s.store.amount(resource);
    }
    if let Some(t) = room.tombstone(target_id) {
        return t.store.amount(resource);
    }
    if let Some(r) = room.ruin(target_id) {
        return r.store.amount(resource);
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn execute_intents_in_user_order(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    outbox: &mut Outbox,
    time: u32,
    table: &RoomIntentTable,
    gcl_capped_users: &std::collections::BTreeSet<UserId>,
    is_novice: bool,
    is_protected_area: bool,
) {
    // Official `processor.js` iterates `intents.users` as a JS object: ES2015 integer-index keys
    // `"2"` (Invader/InvaderCore) and `"3"` (SourceKeeper) always run before player string IDs.
    let ordered_users =
        UserId::NPCS.into_iter().chain(table.user_order.iter().copied().filter(|u| !u.is_npc()));
    for user in ordered_users {
        let Some(entries) = table.user_dispatch.get(&user) else {
            continue;
        };
        for &entry in entries {
            dispatch_actor_intent(
                room,
                exec,
                outbox,
                time,
                table,
                gcl_capped_users,
                is_novice,
                is_protected_area,
                entry,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_actor_intent(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    outbox: &mut Outbox,
    time: u32,
    table: &RoomIntentTable,
    gcl_capped_users: &std::collections::BTreeSet<UserId>,
    is_novice: bool,
    is_protected_area: bool,
    entry: DispatchEntry,
) {
    match entry {
        DispatchEntry::Creep(id) => {
            if let Some(set) = table.creeps.get(&id) {
                execute_single_creep_intents(room, exec, time, id, set, gcl_capped_users);
            }
        }
        DispatchEntry::PowerCreep(id) => {
            if room.power_creep(id).is_some_and(|pc| pc.hits > 0)
                && let Some(set) = table.power_creeps.get(&id)
            {
                execute_single_pc_intents(
                    room,
                    &mut exec.id_gen,
                    &mut exec.pending_structures,
                    &mut exec.planner,
                    time,
                    id,
                    set,
                );
            }
        }
        DispatchEntry::Spawn(id) => execute_single_spawn_intents(room, exec, time, table, id),
        DispatchEntry::InvaderCore(id) => {
            if room.structure(id).is_some() {
                run_invader_core_intents(
                    room,
                    &mut exec.id_gen,
                    &mut exec.ctrl_state,
                    &mut exec.pending_creeps,
                    time,
                    exec.core_just_deployed == Some(id),
                );
            }
        }
        DispatchEntry::Room(user) => execute_user_room_intents(room, exec, time, table, user),
        other => dispatch_structure_intent(
            room,
            exec,
            outbox,
            time,
            table,
            is_novice,
            is_protected_area,
            other,
        ),
    }
}

fn execute_single_creep_intents(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
    gcl_capped_users: &std::collections::BTreeSet<UserId>,
) {
    exec_creep_logistics(room, exec, time, creep_id, set);
    exec_creep_melee_and_harvest(room, exec, time, creep_id, set);
    if let Some(target) = set.mv {
        match target {
            MoveTarget::Dir(dir) => exec.planner.record_move(room, creep_id, dir),
            MoveTarget::Creep(tid) => exec.planner.record_move_to_creep(room, creep_id, tid),
        }
    }
    exec_creep_work_and_ranged(room, exec, time, creep_id, set);
    exec_creep_misc(room, exec, time, creep_id, set);
    exec_creep_controller(room, exec, time, creep_id, set, gcl_capped_users);
    if let Some(target) = set.pull {
        exec.planner.record_pull(room, creep_id, target);
    }
}

fn exec_creep_logistics(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
) {
    if let Some((res, amt)) = set.drop {
        exec_drop(room, &mut exec.id_gen, creep_id, res, amt);
    }
    if let Some((target, res, amt)) = set.transfer {
        exec_transfer(room, creep_id, target, res, amt);
    }
    if let Some((target, res, amt)) = set.withdraw {
        exec_withdraw(room, time, creep_id, target, res, amt);
    }
    if let Some(target) = set.pickup {
        exec_pickup(room, creep_id, target);
    }
}

fn exec_creep_melee_and_harvest(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
) {
    if let Some(target) = set.heal {
        exec_heal(room, &mut exec.ledger, time, creep_id, target, false);
    }
    if set.allow_ranged_heal()
        && let Some(target) = set.ranged_heal
    {
        exec_heal(room, &mut exec.ledger, time, creep_id, target, true);
    }
    if set.allow_dismantle()
        && let Some(target) = set.dismantle
    {
        exec_dismantle(room, &mut exec.id_gen, time, creep_id, target);
    }
    if set.allow_attack()
        && let Some(target) = set.attack
    {
        exec_attack(room, &mut exec.id_gen, &mut exec.ledger, time, creep_id, target);
    }
    if set.allow_harvest()
        && let Some(target) = set.harvest
    {
        exec_harvest(
            room,
            &mut exec.id_gen,
            &mut exec.extractor_cooldowns,
            &mut exec.deposit_cooldowns,
            time,
            creep_id,
            target,
        );
    }
}

fn exec_creep_work_and_ranged(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
) {
    if set.allow_repair()
        && let Some(target) = set.repair
    {
        exec_repair(room, creep_id, target);
    }
    if set.allow_build()
        && let Some(target) = set.build
    {
        exec.built.extend(exec_build(room, &mut exec.id_gen, time, creep_id, target));
    }
    if set.allow_ranged_mass_attack() {
        exec_ranged_mass_attack(room, &mut exec.id_gen, &mut exec.ledger, time, creep_id);
    }
    if set.allow_ranged_attack()
        && let Some(target) = set.ranged_attack
    {
        exec_ranged_attack(room, &mut exec.id_gen, &mut exec.ledger, time, creep_id, target);
    }
}

fn exec_creep_misc(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
) {
    if let Some((ref msg, is_public)) = set.say
        && let Some(creep) = room.creep_mut(creep_id)
    {
        creep.say =
            Some(overtick_types::Say { message: controller::truncate_utf16(msg, 10), is_public });
    }
    if set.suicide
        && let Some(idx) = room.creeps.iter().position(|c| c.id == creep_id)
    {
        let creep = room.creeps.remove(idx);
        let ttl = exec.ledger.start_ttl.get(&creep.id).copied().unwrap_or(0);
        if creep.owner == UserId::INVADER {
            kill_creep_with_rate(room, &mut exec.id_gen, creep, ttl, time, 0.0);
        } else {
            kill_creep(room, &mut exec.id_gen, creep, ttl, time);
        }
    }
}

fn exec_creep_controller(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    set: &CreepIntentSet,
    gcl_capped_users: &std::collections::BTreeSet<UserId>,
) {
    if let Some(target) = set.claim_controller {
        exec_claim_controller(room, &mut exec.ctrl_state, creep_id, target, gcl_capped_users);
    }
    if let Some(target) = set.upgrade_controller {
        exec_upgrade_controller(room, &mut exec.ctrl_state, time, creep_id, target);
    }
    if let Some(target) = set.reserve_controller {
        exec_reserve_controller(room, time, creep_id, target);
    }
    if set.allow_attack_controller()
        && let Some(target) = set.attack_controller
    {
        exec_attack_controller(room, &mut exec.ctrl_state, time, creep_id, target);
    }
    if let Some(target) = set.generate_safe_mode {
        exec_generate_safe_mode(room, creep_id, target);
    }
    if let Some((target, ref text)) = set.sign_controller {
        exec_sign_controller(room, time, creep_id, target, text);
    }
}

fn execute_single_spawn_intents(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    table: &RoomIntentTable,
    spawn_id: ObjId,
) {
    let Some(set) = table.spawns.get(&spawn_id) else {
        return;
    };
    if let Some(ref action) = set.create_creep {
        exec_spawn_create(room, &mut exec.id_gen, &mut exec.pending_creeps, time, spawn_id, action);
    }
    if let Some(target) = set.renew_creep {
        exec_spawn_renew(room, &mut exec.id_gen, time, spawn_id, target);
    }
    if let Some(target) = set.recycle_creep {
        exec_spawn_recycle(room, &mut exec.id_gen, &exec.ledger, time, spawn_id, target);
    }
    if set.cancel_spawning {
        exec_spawn_cancel(room, spawn_id);
    }
    if let Some(ref dirs) = set.set_directions {
        exec_spawn_set_directions(room, spawn_id, dirs);
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_structure_intent(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    outbox: &mut Outbox,
    time: u32,
    table: &RoomIntentTable,
    is_novice: bool,
    is_protected_area: bool,
    entry: DispatchEntry,
) {
    match entry {
        DispatchEntry::Tower(id) => {
            if let Some(action) = table.towers.get(&id).and_then(intents::TowerIntentSet::chosen) {
                exec_tower_action(room, &mut exec.id_gen, &mut exec.ledger, time, id, &action);
            }
        }
        DispatchEntry::Link(id) => {
            if let Some(&(target, amount)) = table.link_transfers.get(&id) {
                exec_link_transfer(room, id, target, amount);
            }
        }
        DispatchEntry::Lab(id) => execute_single_lab_intents(room, exec, time, table, id),
        DispatchEntry::Controller(id) => {
            execute_single_controller_intents(room, exec, time, table, id, is_novice);
        }
        DispatchEntry::Rampart(id) => {
            if let Some(&is_public) = table.rampart_public.get(&id) {
                exec_rampart_set_public(room, id, is_public);
            }
        }
        other => {
            dispatch_endgame_structure_intent(room, outbox, time, table, is_protected_area, other)
        }
    }
}

fn dispatch_endgame_structure_intent(
    room: &mut RoomState,
    outbox: &mut Outbox,
    time: u32,
    table: &RoomIntentTable,
    is_protected_area: bool,
    entry: DispatchEntry,
) {
    match entry {
        DispatchEntry::Terminal(id) => {
            if let Some((resource, amount, target_room, desc)) = table.terminal_sends.get(&id) {
                exec_terminal_send(
                    room,
                    outbox,
                    time,
                    id,
                    *resource,
                    *amount,
                    *target_room,
                    desc.clone(),
                );
            }
        }
        DispatchEntry::Observer(id) => {
            if let Some(&target_room) = table.observe_rooms.get(&id) {
                exec_observe_room(room, outbox, id, target_room);
            }
        }
        DispatchEntry::PowerSpawn(id) => {
            if table.power_spawns.contains_key(&id) {
                exec_process_power(room, outbox, time, id);
            }
        }
        DispatchEntry::Nuker(id) => {
            if let Some(&(target_room, target_pos)) = table.nuke_launches.get(&id) {
                exec_launch_nuke(
                    room,
                    outbox,
                    time,
                    id,
                    target_room,
                    target_pos,
                    is_protected_area,
                );
            }
        }
        DispatchEntry::Factory(id) => {
            if let Some(&resource) = table.factory_produces.get(&id) {
                exec_factory_produce(room, time, id, resource);
            }
        }
        _ => {}
    }
}

fn execute_single_lab_intents(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    table: &RoomIntentTable,
    actor: ObjId,
) {
    let Some(set) = table.labs.get(&actor) else {
        return;
    };
    // Official labs/intents.js order: boostCreep -> unboostCreep -> (runReaction else reverseReaction).
    if let Some((target, body_parts_count)) = set.boost {
        exec_lab_boost_creep(room, actor, target, body_parts_count);
    }
    if let Some(target) = set.unboost {
        exec_lab_unboost_creep(room, &mut exec.id_gen, time, actor, target);
    }
    if let Some((lab1, lab2)) = set.run_reaction {
        exec_lab_run_reaction(room, time, actor, lab1, lab2);
    } else if let Some((lab1, lab2)) = set.reverse_reaction {
        exec_lab_reverse_reaction(room, time, actor, lab1, lab2);
    }
}

fn execute_single_controller_intents(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    table: &RoomIntentTable,
    actor: ObjId,
    is_novice: bool,
) {
    let Some(set) = table.controllers.get(&actor) else {
        return;
    };
    if set.unclaim {
        exec_controller_unclaim(room, &mut exec.ctrl_state, time, actor, is_novice);
    }
    if set.activate_safe_mode {
        exec_controller_activate_safe_mode(room, &mut exec.ctrl_state, time, actor);
    }
}

fn execute_user_room_intents(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    table: &RoomIntentTable,
    user: UserId,
) {
    let Some(actions) = table.room_actions.get(&user) else {
        return;
    };
    // Official `room/intents.js:22-36` runs createSite -> removeSite -> destroyStructure in phases.
    for action in actions {
        if let RoomAction::CreateConstructionSite { pos, structure_type, name } = action {
            exec_create_construction_site(
                room,
                &mut exec.id_gen,
                user,
                *pos,
                *structure_type,
                name.clone(),
            );
        }
    }
    for action in actions {
        if let RoomAction::RemoveConstructionSite(site_id) = action {
            exec_remove_construction_site(room, &mut exec.id_gen, user, *site_id);
        }
    }
    for action in actions {
        if let RoomAction::DestroyStructure(struct_id) = action {
            exec_destroy_structure(room, &mut exec.id_gen, time, user, *struct_id);
        }
    }
}

fn tick_creeps(room: &mut RoomState, exec: &mut RoomExecCtx, time: u32) {
    let creep_ids: Vec<_> = room.creeps.iter().map(|c| c.id).collect();
    for (i, &creep_id) in creep_ids.iter().enumerate() {
        decay_piles_before(room, &mut exec.piles_due, Some(creep_id));
        tick_single_creep(room, exec, time, creep_id, &creep_ids[..i]);
    }
}

fn tick_single_creep(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    creep_id: ObjId,
    ticked: &[ObjId],
) {
    let Some(mut idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
        return;
    };
    if room.creeps[idx].spawning {
        let pos = room.creeps[idx].pos;
        let creep_name = room.creeps[idx].name.clone();
        match find_spawner_at(room, pos) {
            None => {
                room.creeps.remove(idx);
                return;
            }
            Some((spawner_owner, spawning_name))
                if spawning_name.as_deref() != Some(creep_name.as_str()) =>
            {
                try_born_orphaned_creep(
                    room,
                    &Standing { planner: &exec.planner, moved: ticked },
                    pos,
                    spawner_owner,
                    &creep_name,
                    time,
                );
                let Some(new_idx) = room.creeps.iter().position(|c| c.id == creep_id) else {
                    return;
                };
                idx = new_idx;
            }
            Some(_) => {}
        }
    } else if !tick_active_creep_motion(room, exec, time, idx) {
        return;
    }

    let moves =
        room.creeps[idx].part_effectiveness(BodyPartType::Move, BoostAction::Fatigue, 1, false);
    if moves > 0 {
        exec.fatigue.add_fatigue(room, &exec.planner, creep_id, -(2 * moves as i32));
    }

    if room.creeps[idx].hits == 0
        || (room.creeps[idx].user_summoned.is_some() && has_unsummoning_creep(room))
    {
        let creep = room.creeps.remove(idx);
        let ttl = exec.ledger.start_ttl.get(&creep.id).copied().unwrap_or(0);
        kill_creep(room, &mut exec.id_gen, creep, ttl, time);
        return;
    }

    let dmg = exec.ledger.damage.get(&creep_id).copied().unwrap_or(0.0);
    let heal = exec.ledger.heal.get(&creep_id).copied().unwrap_or(0);
    let pos = room.creeps[idx].pos;
    let (died, overflow) = settle_creep_vitals(&mut room.creeps[idx], dmg, heal);
    if died {
        let creep = room.creeps.remove(idx);
        let ttl = exec.ledger.start_ttl.get(&creep.id).copied().unwrap_or(0);
        kill_creep(room, &mut exec.id_gen, creep, ttl, time);
    } else {
        for (res, amt) in overflow {
            create_dropped_resource(room, &mut exec.id_gen, pos, res, amt);
        }
    }
}

/// Official `creeps/tick.js`: a summoned Invader vanishes once any creep other than an Invader
/// or the controller owner's is present (in a reserved room, the summoner's own creeps count too).
fn has_unsummoning_creep(room: &RoomState) -> bool {
    let ctrl_owner = room.controller().and_then(|c| c.owner);
    room.creeps.iter().any(|c| c.owner != UserId::INVADER && Some(c.owner) != ctrl_owner)
}

fn find_spawner_at(
    room: &RoomState,
    pos: Pos,
) -> Option<(Option<UserId>, Option<smol_str::SmolStr>)> {
    room.structures.iter().find_map(|s| {
        if s.pos != pos {
            return None;
        }
        match &s.data {
            StructureData::Spawn { spawning, .. } => {
                Some((s.owner, spawning.as_ref().map(|sp| sp.name.clone())))
            }
            StructureData::InvaderCore { spawning, .. } => {
                Some((s.owner, spawning.as_ref().map(|sp| sp.name.clone())))
            }
            _ => None,
        }
    })
}

/// Returns `false` only if the creep expired from old age.
/// Exiting creeps remain in `room.creeps` through vitals, fatigue commit, and nuke detonation.
fn tick_active_creep_motion(
    room: &mut RoomState,
    exec: &mut RoomExecCtx,
    time: u32,
    idx: usize,
) -> bool {
    execute_creep_move(room, &mut exec.id_gen, &exec.planner, &mut exec.fatigue, time, idx);

    let creep_id = room.creeps[idx].id;
    let mut exit = None;
    if let Some((dest_room, dest_pos)) = edge_exit_target(room.name, &room.creeps[idx]) {
        room.events.push(RoomEvent {
            object_id: creep_id,
            kind: EventKind::Exit { room: dest_room, pos: dest_pos },
        });
        exit = Some((dest_room, dest_pos));
    }
    if room.creeps[idx].age_time.is_some()
        && let Some((dest_room, dest_pos)) = portal_exit_target(room, room.creeps[idx].pos)
    {
        exit = Some((dest_room, dest_pos));
    }

    if room.creeps[idx].age_time.is_none() {
        let parts: Vec<_> = room.creeps[idx].body.iter().map(|p| p.kind).collect();
        room.creeps[idx].age_time = Some(time + creep_life_time(&parts));
    }
    if let Some(age) = room.creeps[idx].age_time
        && time >= age.saturating_sub(1)
    {
        let creep = room.creeps.remove(idx);
        let ttl = exec.ledger.start_ttl.get(&creep.id).copied().unwrap_or(0);
        kill_creep(room, &mut exec.id_gen, creep, ttl, time);
        return false;
    }
    if let Some((dest_room, dest_pos)) = exit {
        exec.pending_exits.push((creep_id, dest_room, dest_pos));
    }
    true
}

fn flush_creep_exits(
    room: &mut RoomState,
    pending_exits: Vec<(ObjId, RoomName, Pos)>,
    outbox: &mut Outbox,
) {
    for (creep_id, dest_room, dest_pos) in pending_exits {
        if let Some(idx) = room.creeps.iter().position(|c| c.id == creep_id) {
            let creep = room.creeps.remove(idx);
            outbox.exits.push(CreepExit { creep, dest_room, dest_pos });
        }
    }
}

fn portal_exit_target(room: &RoomState, pos: Pos) -> Option<(RoomName, Pos)> {
    room.structures.iter().find_map(|s| match s.data {
        StructureData::Portal { destination_room, destination_pos, .. } if s.pos == pos => {
            Some((destination_room, destination_pos))
        }
        _ => None,
    })
}

fn edge_exit_target(room_name: RoomName, creep: &overtick_types::Creep) -> Option<(RoomName, Pos)> {
    if creep.owner.is_npc() {
        return None;
    }
    room_name.exit_transition(creep.pos)
}
