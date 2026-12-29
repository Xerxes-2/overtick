use std::{collections::BTreeMap, fmt::Write as _, path::Path};

use overtick_types::{
    BodyPart, BodyPartType, Creep, CreepAction, EventKind, GlobalIntent, Intent, LabAction, ObjId,
    Pos, PowerCreepAction, PowerCreepGlobalAction, ResourceType, RoomAction, RoomEvent, RoomName,
    RoomState, SpawnAction, StructureData, StructureType, Terrain, TowerAction, UserId,
};
use overtick_wire::{
    ChannelId, FrameCache, TickFrame,
    frame::{decode_power_creeps, decode_tick_frame_cached, decode_usernames},
    record::{RecordPacket, decode_record_packet},
};
use serde::Serialize;

use crate::{BlackboxError, store::load_tick_rows};

#[derive(Debug, Default, Clone)]
pub struct TickFilter {
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub room: Option<RoomName>,
    pub creep: Option<String>,
}

impl TickFilter {
    #[must_use]
    pub const fn contains_tick(&self, tick: u32) -> bool {
        let lo = match self.from {
            Some(f) => f,
            None => 0,
        };
        let hi = match self.to {
            Some(t) => t,
            None => u32::MAX,
        };
        tick >= lo && tick <= hi
    }

    #[must_use]
    pub const fn is_narrowed(&self) -> bool {
        self.room.is_some() || self.creep.is_some()
    }
}

#[derive(Debug, Default, Clone)]
pub struct InspectFilter {
    pub tick: TickFilter,
    pub events: bool,
    pub all_events: bool,
    pub structures: bool,
    pub obs: bool,
    pub memory: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TickInspection {
    pub tick: u32,
    pub is_keyframe: bool,
    pub is_panicked: bool,
    pub cpu: Option<f64>,
    pub bucket: Option<i32>,
    pub fault_count: u16,
    pub refusal_count: u16,
    pub out_hash: String,
    pub mem_hash: String,
    pub room_count: usize,
    pub rooms: Vec<RoomInspection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub obs: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomInspection {
    pub room: String,
    pub controller: Option<String>,
    pub creeps: Vec<CreepInspection>,
    pub towers: Vec<TowerInspection>,
    pub key_structures: Vec<String>,
    pub events: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreepInspection {
    pub name: String,
    pub owner: String,
    pub ours: bool,
    pub x: u8,
    pub y: u8,
    pub hits: u32,
    pub hits_max: u32,
    pub fatigue: u32,
    pub ttl: Option<u32>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TowerInspection {
    pub x: u8,
    pub y: u8,
    pub owner: String,
    pub energy: u32,
    pub hits: u32,
    pub rampart_hits: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct EntityLabels {
    pub me: UserId,
    pub users: BTreeMap<UserId, String>,
    pub objects: BTreeMap<ObjId, String>,
}

impl Default for EntityLabels {
    fn default() -> Self {
        Self { me: UserId::NOBODY, users: BTreeMap::new(), objects: BTreeMap::new() }
    }
}

impl EntityLabels {
    pub fn update_from_frame(&mut self, frame: &TickFrame, users: &BTreeMap<UserId, String>) {
        self.me = frame.header.user;
        self.users.clone_from(users);
        for room in frame.rooms.values() {
            register_room_objects(room, &mut self.objects);
        }
    }

    #[must_use]
    pub fn obj(&self, id: ObjId) -> String {
        self.objects.get(&id).cloned().unwrap_or_else(|| format!("{id}"))
    }

    #[must_use]
    pub fn user(&self, uid: UserId) -> String {
        if uid == self.me {
            "ours".to_owned()
        } else if let Some(npc) = uid.npc_username() {
            npc.to_owned()
        } else {
            self.users.get(&uid).cloned().unwrap_or_else(|| format!("user#{}", uid.0))
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct FrameDecoder {
    cache: FrameCache,
    pool: Vec<RoomState>,
    users: BTreeMap<UserId, String>,
    labels: EntityLabels,
    /// Kept across frames: a recording has a room's terrain only where the bot first saw it.
    pub(crate) terrains: BTreeMap<RoomName, Terrain>,
}

impl FrameDecoder {
    pub(crate) fn decode_with_labels<T>(
        &mut self,
        pkt: &RecordPacket,
        f: impl FnOnce(&TickFrame, &EntityLabels) -> T,
    ) -> Result<T, BlackboxError> {
        for (ch, data) in &pkt.channels {
            match ch {
                ChannelId::Usernames => {
                    let decoded = decode_usernames(data)?;
                    self.users.extend(decoded.into_iter().map(|(id, name)| (id, name.into())));
                }
                ChannelId::PowerCreeps => {
                    let pcs = decode_power_creeps(data)?;
                    self.labels.objects.extend(pcs.into_iter().map(|pc| (pc.id, pc.name.into())));
                }
                _ => {}
            }
        }
        let (frame, no_terrain) =
            decode_tick_frame_cached(&pkt.tick_frame, &mut self.pool, Some(&mut self.cache))?;
        for (name, room) in &frame.rooms {
            if !no_terrain.contains(name) {
                self.terrains.insert(*name, room.terrain.clone());
            }
        }
        self.labels.update_from_frame(&frame, &self.users);
        let out = f(&frame, &self.labels);
        self.pool.extend(frame.rooms.into_values());
        Ok(out)
    }
}

fn register_room_objects(room: &RoomState, objects: &mut BTreeMap<ObjId, String>) {
    objects.extend(room.creeps.iter().map(|c| (c.id, c.name.to_string())));
    objects.extend(room.power_creeps.iter().map(|pc| (pc.id, pc.name.to_string())));
    objects.extend(room.structures.iter().map(|s| (s.id, format_structure_label(s))));
    objects.extend(room.sites.iter().map(|cs| {
        (
            cs.id,
            format!("site({})@({},{})", cs.structure_type.screeps_name(), cs.pos.x(), cs.pos.y()),
        )
    }));
    objects.extend(room.sources.iter().map(|s| (s.id, format_pos_label("source", s.pos))));
    objects.extend(room.minerals.iter().map(|m| (m.id, format_pos_label("mineral", m.pos))));
    objects.extend(room.deposits.iter().map(|d| {
        (d.id, format!("deposit({})@({},{})", res_name(d.deposit_type), d.pos.x(), d.pos.y()))
    }));
    objects.extend(room.tombstones.iter().map(|t| (t.id, format_pos_label("tombstone", t.pos))));
    objects.extend(room.ruins.iter().map(|r| (r.id, format_pos_label("ruin", r.pos))));
    objects.extend(room.resources.iter().map(|d| (d.id, format_pos_label("drop", d.pos))));
}

fn format_structure_label(s: &overtick_types::Structure) -> String {
    match &s.data {
        StructureData::Spawn { name, .. } if !name.is_empty() => format_pos_label(name, s.pos),
        _ => format_pos_label(s.structure_type().screeps_name(), s.pos),
    }
}

fn format_pos_label(kind: &str, pos: Pos) -> String {
    format!("{kind}@({},{})", pos.x(), pos.y())
}

fn format_rampart_suffix(ramp: Option<u32>) -> String {
    ramp.map_or_else(String::new, |h| format!(" ramp={h}"))
}

#[must_use]
pub fn format_body(body: &[BodyPart]) -> String {
    let mut runs: Vec<(BodyPartType, Option<ResourceType>, u32, u32)> = Vec::new();
    for p in body {
        let live = u32::from(p.hits > 0);
        if let Some(last) = runs.last_mut().filter(|r| r.0 == p.kind && r.1 == p.boost) {
            last.2 += live;
            last.3 += 1;
        } else {
            runs.push((p.kind, p.boost, live, 1));
        }
    }
    let mut out = String::new();
    for (i, (kind, boost, live, total)) in runs.into_iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let tag = part_tag(kind);
        if live == total {
            let _ = write!(out, "{tag}{total}");
        } else {
            let _ = write!(out, "{tag}{live}/{total}");
        }
        if let Some(b) = boost {
            let _ = write!(out, "({})", res_name(b));
        }
    }
    out
}

fn part_tag(kind: BodyPartType) -> &'static str {
    match kind {
        BodyPartType::Tough => "T",
        BodyPartType::Work => "W",
        BodyPartType::Carry => "C",
        BodyPartType::Attack => "A",
        BodyPartType::RangedAttack => "R",
        BodyPartType::Heal => "H",
        BodyPartType::Claim => "CL",
        BodyPartType::Move => "M",
    }
}

fn res_name(r: ResourceType) -> &'static str {
    r.screeps_name().unwrap_or("custom")
}

#[must_use]
pub fn format_event(ev: &RoomEvent, labels: &EntityLabels, all: bool) -> Option<String> {
    let who = labels.obj(ev.object_id);
    match &ev.kind {
        EventKind::Attack { target_id, damage, attack_type } => Some(format!(
            "{who} Attack({attack_type:?}, dmg={damage}) -> {}",
            labels.obj(*target_id)
        )),
        EventKind::Heal { target_id, amount, heal_type } => {
            Some(format!("{who} Heal({heal_type:?}, amt={amount}) -> {}", labels.obj(*target_id)))
        }
        EventKind::ObjectDestroyed { object_type } => {
            Some(format!("{who} Destroyed({object_type:?})"))
        }
        EventKind::AttackController => Some(format!("{who} AttackController")),
        EventKind::Repair { target_id, amount, .. } => {
            Some(format!("{who} Repair(amt={amount}) -> {}", labels.obj(*target_id)))
        }
        EventKind::Exit { room, pos } => {
            Some(format!("{who} Exit -> {room}({},{})", pos.x(), pos.y()))
        }
        EventKind::Power { power, target_id } => Some(match target_id {
            Some(t) => format!("{who} Power({power:?}) -> {}", labels.obj(*t)),
            None => format!("{who} Power({power:?})"),
        }),
        EventKind::Build { target_id, amount, structure_type, .. } if all => Some(format!(
            "{who} Build({}, amt={amount}) -> {}",
            structure_type.screeps_name(),
            labels.obj(*target_id)
        )),
        EventKind::Harvest { target_id, amount } if all => {
            Some(format!("{who} Harvest(amt={amount}) -> {}", labels.obj(*target_id)))
        }
        EventKind::ReserveController { amount } if all => {
            Some(format!("{who} ReserveController(amt={amount})"))
        }
        EventKind::UpgradeController { amount, .. } if all => {
            Some(format!("{who} UpgradeController(amt={amount})"))
        }
        EventKind::Transfer { target_id, resource_type, amount } if all => Some(format!(
            "{who} Transfer({} {amount}) -> {}",
            res_name(*resource_type),
            labels.obj(*target_id)
        )),
        _ => None,
    }
}

fn event_mentions_creep(ev: &RoomEvent, labels: &EntityLabels, sub: &str) -> bool {
    if labels.obj(ev.object_id).contains(sub) {
        return true;
    }
    event_target_id(&ev.kind).is_some_and(|id| labels.obj(id).contains(sub))
}

fn event_target_id(kind: &EventKind) -> Option<ObjId> {
    match kind {
        EventKind::Attack { target_id, .. }
        | EventKind::Heal { target_id, .. }
        | EventKind::Repair { target_id, .. }
        | EventKind::Build { target_id, .. }
        | EventKind::Harvest { target_id, .. }
        | EventKind::Transfer { target_id, .. } => Some(*target_id),
        EventKind::Power { target_id, .. } => *target_id,
        EventKind::ObjectDestroyed { .. }
        | EventKind::AttackController
        | EventKind::ReserveController { .. }
        | EventKind::UpgradeController { .. }
        | EventKind::Exit { .. } => None,
    }
}

#[must_use]
pub fn format_intent(room: RoomName, intent: &Intent, labels: &EntityLabels) -> String {
    match intent {
        Intent::Room(action) => format!("{room} {}", format_room_action(action, labels)),
        Intent::Creep { actor, action } => {
            format!("{room} {}: {}", labels.obj(*actor), format_creep_action(action, labels))
        }
        Intent::Spawn { actor, action } => {
            format!("{room} {}: {}", labels.obj(*actor), format_spawn_action(action, labels))
        }
        Intent::Tower { actor, action } => {
            format!("{room} {}: {}", labels.obj(*actor), format_tower_action(action, labels))
        }
        Intent::Lab { actor, action } => {
            format!("{room} {}: {}", labels.obj(*actor), format_lab_action(action, labels))
        }
        Intent::Controller { actor, action } => {
            format!("{room} {}: {action:?}", labels.obj(*actor))
        }
        Intent::PowerCreep { actor, action } => {
            format!("{room} {}: {}", labels.obj(*actor), format_power_action(action, labels))
        }
        Intent::LinkTransfer { actor, target, amount } => {
            format!(
                "{room} {}: LinkTransfer({}, {amount:?})",
                labels.obj(*actor),
                labels.obj(*target)
            )
        }
        other => format_misc_structure_intent(room, other, labels)
            .unwrap_or_else(|| format!("{room} {other:?}")),
    }
}

fn format_misc_structure_intent(
    room: RoomName,
    intent: &Intent,
    labels: &EntityLabels,
) -> Option<String> {
    let s = match intent {
        Intent::TerminalSend { actor, resource, amount, target_room, description } => {
            let desc = description.as_deref().map_or_else(String::new, |d| format!(", {d:?}"));
            format!(
                "{room} {}: TerminalSend({} {amount} -> {target_room}{desc})",
                labels.obj(*actor),
                res_name(*resource)
            )
        }
        Intent::ObserveRoom { actor, target_room } => {
            format!("{room} {}: ObserveRoom({target_room})", labels.obj(*actor))
        }
        Intent::ProcessPower { actor } => format!("{room} {}: ProcessPower", labels.obj(*actor)),
        Intent::LaunchNuke { actor, target_room, target_pos } => format!(
            "{room} {}: LaunchNuke({target_room}@({},{}))",
            labels.obj(*actor),
            target_pos.x(),
            target_pos.y()
        ),
        Intent::FactoryProduce { actor, resource } => {
            format!("{room} {}: FactoryProduce({})", labels.obj(*actor), res_name(*resource))
        }
        Intent::SetPublic { actor, is_public } => {
            format!("{room} {}: SetPublic({is_public})", labels.obj(*actor))
        }
        Intent::Creep { .. }
        | Intent::Spawn { .. }
        | Intent::Tower { .. }
        | Intent::Lab { .. }
        | Intent::Controller { .. }
        | Intent::PowerCreep { .. }
        | Intent::LinkTransfer { .. }
        | Intent::Room(_) => return None,
    };
    Some(s)
}

#[must_use]
pub fn intent_mentions_creep(intent: &Intent, labels: &EntityLabels, sub: &str) -> bool {
    let matches_id = |id: ObjId| labels.obj(id).contains(sub);
    match intent {
        Intent::Creep { actor, action } => {
            matches_id(*actor) || action.target().is_some_and(matches_id)
        }
        Intent::Spawn { actor, action } => {
            matches_id(*actor) || spawn_mentions(action, labels, sub)
        }
        Intent::Tower { actor, action } => matches_id(*actor) || matches_id(tower_target(action)),
        Intent::Lab { actor, action } => {
            matches_id(*actor) || lab_target(action).is_some_and(matches_id)
        }
        Intent::PowerCreep { actor, action } => {
            matches_id(*actor) || power_action_target(action).is_some_and(matches_id)
        }
        _ => false,
    }
}

fn spawn_mentions(action: &SpawnAction, labels: &EntityLabels, sub: &str) -> bool {
    match action {
        SpawnAction::SpawnCreep { name, .. } => name.contains(sub),
        SpawnAction::RenewCreep(t) | SpawnAction::RecycleCreep(t) => labels.obj(*t).contains(sub),
        SpawnAction::CancelSpawning | SpawnAction::SetDirections(_) => false,
    }
}

const fn tower_target(action: &TowerAction) -> ObjId {
    match action {
        TowerAction::Attack(t) | TowerAction::Heal(t) | TowerAction::Repair(t) => *t,
    }
}

const fn lab_target(action: &LabAction) -> Option<ObjId> {
    match action {
        LabAction::BoostCreep { target, .. } | LabAction::UnboostCreep(target) => Some(*target),
        LabAction::RunReaction { .. } | LabAction::ReverseReaction { .. } => None,
    }
}

const fn power_action_target(action: &PowerCreepAction) -> Option<ObjId> {
    match action {
        PowerCreepAction::MoveToCreep(t)
        | PowerCreepAction::EnableRoom(t)
        | PowerCreepAction::Renew(t)
        | PowerCreepAction::Pickup(t)
        | PowerCreepAction::Transfer { target: t, .. }
        | PowerCreepAction::Withdraw { target: t, .. } => Some(*t),
        PowerCreepAction::UsePower { target, .. } => *target,
        PowerCreepAction::Move(_)
        | PowerCreepAction::Drop { .. }
        | PowerCreepAction::Say { .. } => None,
    }
}

fn format_creep_action(action: &CreepAction, labels: &EntityLabels) -> String {
    if let Some((verb, target)) = single_target_creep_verb(action) {
        return format!("{verb}({})", labels.obj(target));
    }
    match action {
        CreepAction::Move(d) => format!("Move({d:?})"),
        CreepAction::RangedMassAttack => "RangedMassAttack".to_owned(),
        CreepAction::SignController { target, text } => {
            format!("SignController({}, {text:?})", labels.obj(*target))
        }
        CreepAction::Drop { resource, amount } => {
            format!("Drop({}, {amount:?})", res_name(*resource))
        }
        CreepAction::Transfer { target, resource, amount } => {
            format!("Transfer({}, {}, {amount:?})", labels.obj(*target), res_name(*resource))
        }
        CreepAction::Withdraw { target, resource, amount } => {
            format!("Withdraw({}, {}, {amount:?})", labels.obj(*target), res_name(*resource))
        }
        CreepAction::Say { message, is_public } => format!("Say({message:?}, pub={is_public})"),
        CreepAction::Suicide => "Suicide".to_owned(),
        CreepAction::MoveToCreep(_)
        | CreepAction::Pull(_)
        | CreepAction::Harvest(_)
        | CreepAction::Attack(_)
        | CreepAction::RangedAttack(_)
        | CreepAction::Heal(_)
        | CreepAction::RangedHeal(_)
        | CreepAction::Build(_)
        | CreepAction::Repair(_)
        | CreepAction::Dismantle(_)
        | CreepAction::UpgradeController(_)
        | CreepAction::ClaimController(_)
        | CreepAction::ReserveController(_)
        | CreepAction::AttackController(_)
        | CreepAction::GenerateSafeMode(_)
        | CreepAction::Pickup(_) => format!("{action:?}"),
    }
}

fn single_target_creep_verb(action: &CreepAction) -> Option<(&'static str, ObjId)> {
    let pair = match action {
        CreepAction::MoveToCreep(t) => ("MoveToCreep", *t),
        CreepAction::Pull(t) => ("Pull", *t),
        CreepAction::Attack(t) => ("Attack", *t),
        CreepAction::RangedAttack(t) => ("RangedAttack", *t),
        CreepAction::Heal(t) => ("Heal", *t),
        CreepAction::RangedHeal(t) => ("RangedHeal", *t),
        CreepAction::Pickup(t) => ("Pickup", *t),
        _ => return single_target_work_verb(action),
    };
    Some(pair)
}

const fn single_target_work_verb(action: &CreepAction) -> Option<(&'static str, ObjId)> {
    let pair = match action {
        CreepAction::Harvest(t) => ("Harvest", *t),
        CreepAction::Build(t) => ("Build", *t),
        CreepAction::Repair(t) => ("Repair", *t),
        CreepAction::Dismantle(t) => ("Dismantle", *t),
        CreepAction::UpgradeController(t) => ("UpgradeController", *t),
        CreepAction::ClaimController(t) => ("ClaimController", *t),
        CreepAction::ReserveController(t) => ("ReserveController", *t),
        CreepAction::AttackController(t) => ("AttackController", *t),
        CreepAction::GenerateSafeMode(t) => ("GenerateSafeMode", *t),
        _ => return None,
    };
    Some(pair)
}

fn format_spawn_action(action: &SpawnAction, labels: &EntityLabels) -> String {
    match action {
        SpawnAction::SpawnCreep { name, body, directions, energy_structures } => {
            let parts: Vec<_> = body.iter().copied().map(BodyPart::fresh).collect();
            let mut extra = String::new();
            if let Some(dirs) = directions {
                let _ = write!(extra, ", dirs={dirs:?}");
            }
            if let Some(es) = energy_structures {
                let names: Vec<_> = es.iter().map(|id| labels.obj(*id)).collect();
                let _ = write!(extra, ", energy=[{}]", names.join(", "));
            }
            format!("SpawnCreep({name}, [{}]{extra})", format_body(&parts))
        }
        SpawnAction::RenewCreep(t) => format!("RenewCreep({})", labels.obj(*t)),
        SpawnAction::RecycleCreep(t) => format!("RecycleCreep({})", labels.obj(*t)),
        SpawnAction::CancelSpawning => "CancelSpawning".to_owned(),
        SpawnAction::SetDirections(ds) => format!("SetDirections({ds:?})"),
    }
}

fn format_tower_action(action: &TowerAction, labels: &EntityLabels) -> String {
    match action {
        TowerAction::Attack(t) => format!("Attack({})", labels.obj(*t)),
        TowerAction::Heal(t) => format!("Heal({})", labels.obj(*t)),
        TowerAction::Repair(t) => format!("Repair({})", labels.obj(*t)),
    }
}

fn format_lab_action(action: &LabAction, labels: &EntityLabels) -> String {
    match action {
        LabAction::RunReaction { lab1, lab2 } => {
            format!("RunReaction({}, {})", labels.obj(*lab1), labels.obj(*lab2))
        }
        LabAction::ReverseReaction { lab1, lab2 } => {
            format!("ReverseReaction({}, {})", labels.obj(*lab1), labels.obj(*lab2))
        }
        LabAction::BoostCreep { target, body_parts_count } => {
            format!("BoostCreep({}, count={body_parts_count:?})", labels.obj(*target))
        }
        LabAction::UnboostCreep(t) => format!("UnboostCreep({})", labels.obj(*t)),
    }
}

fn format_power_action(action: &PowerCreepAction, labels: &EntityLabels) -> String {
    match action {
        PowerCreepAction::Move(d) => format!("Move({d:?})"),
        PowerCreepAction::MoveToCreep(t) => format!("MoveToCreep({})", labels.obj(*t)),
        PowerCreepAction::UsePower { power, target } => match target {
            Some(t) => format!("UsePower({power:?}, {})", labels.obj(*t)),
            None => format!("UsePower({power:?})"),
        },
        PowerCreepAction::EnableRoom(t) => format!("EnableRoom({})", labels.obj(*t)),
        PowerCreepAction::Renew(t) => format!("Renew({})", labels.obj(*t)),
        PowerCreepAction::Transfer { target, resource, amount } => {
            format!("Transfer({}, {}, {amount:?})", labels.obj(*target), res_name(*resource))
        }
        PowerCreepAction::Withdraw { target, resource, amount } => {
            format!("Withdraw({}, {}, {amount:?})", labels.obj(*target), res_name(*resource))
        }
        PowerCreepAction::Pickup(t) => format!("Pickup({})", labels.obj(*t)),
        PowerCreepAction::Drop { resource, amount } => {
            format!("Drop({}, {amount:?})", res_name(*resource))
        }
        PowerCreepAction::Say { message, is_public } => {
            format!("Say({message:?}, pub={is_public})")
        }
    }
}

fn format_room_action(action: &RoomAction, labels: &EntityLabels) -> String {
    match action {
        RoomAction::CreateConstructionSite { pos, structure_type, name } => format!(
            "CreateSite({}, ({},{}), {name:?})",
            structure_type.screeps_name(),
            pos.x(),
            pos.y()
        ),
        RoomAction::RemoveConstructionSite(id) => format!("RemoveSite({})", labels.obj(*id)),
        RoomAction::DestroyStructure(id) => format!("DestroyStructure({})", labels.obj(*id)),
    }
}

#[must_use]
pub fn format_global_intent(intent: &GlobalIntent, labels: &EntityLabels) -> String {
    match intent {
        GlobalIntent::PowerCreep(pc) => format_power_global_action(pc, labels),
        GlobalIntent::Market(m) => format!("Market({m:?})"),
        GlobalIntent::Flag(f) => format!("Flag({f:?})"),
    }
}

fn format_power_global_action(action: &PowerCreepGlobalAction, labels: &EntityLabels) -> String {
    match action {
        PowerCreepGlobalAction::Create { name, class } => {
            format!("PowerCreep::Create({name}, {class:?})")
        }
        PowerCreepGlobalAction::Upgrade { id, power } => {
            format!("PowerCreep::Upgrade({}, {power:?})", labels.obj(*id))
        }
        PowerCreepGlobalAction::Spawn { name, power_spawn_id, room } => {
            format!("PowerCreep::Spawn({name}, {room}, {})", labels.obj(*power_spawn_id))
        }
        PowerCreepGlobalAction::Suicide(id) => format!("PowerCreep::Suicide({})", labels.obj(*id)),
        PowerCreepGlobalAction::Delete { id } => format!("PowerCreep::Delete({})", labels.obj(*id)),
        PowerCreepGlobalAction::CancelDelete { id } => {
            format!("PowerCreep::CancelDelete({})", labels.obj(*id))
        }
        PowerCreepGlobalAction::Rename { id, name } => {
            format!("PowerCreep::Rename({}, {name})", labels.obj(*id))
        }
    }
}

pub fn inspect_parquet(
    input_path: &Path,
    filter: &InspectFilter,
) -> Result<Vec<TickInspection>, BlackboxError> {
    let rows = load_tick_rows(input_path, filter.tick.from, filter.tick.to)?;
    let mut decoder = FrameDecoder::default();
    let mut out = Vec::new();

    for row in &rows {
        let pkt = decode_record_packet(&row.packet)?;
        let tick_mem = if filter.memory { extract_tick_memory(&pkt)? } else { None };
        let maybe_insp = decoder.decode_with_labels(&pkt, |frame, labels| {
            filter
                .tick
                .contains_tick(pkt.tick)
                .then(|| build_tick_inspection(&row.meta, &pkt, frame, labels, tick_mem, filter))
        })?;
        if let Some(insp) = maybe_insp {
            out.push(insp);
        }
    }
    Ok(out)
}

fn extract_tick_memory(pkt: &RecordPacket) -> Result<Option<String>, BlackboxError> {
    if let Some((_, data)) = pkt.channels.iter().find(|(ch, _)| *ch == ChannelId::RawMemory) {
        let text = std::str::from_utf8(data)
            .map_err(|e| BlackboxError::Msg(format!("t{} RawMemory utf-8: {e}", pkt.tick)))?;
        return Ok(Some(text.to_owned()));
    }
    if pkt.is_mem_elided() {
        return Ok(Some("(elided; replay with --wasm to reconstruct)".to_owned()));
    }
    Ok(None)
}

fn build_tick_inspection(
    meta: &crate::schema::TickSummary,
    pkt: &RecordPacket,
    frame: &TickFrame,
    labels: &EntityLabels,
    memory: Option<String>,
    filter: &InspectFilter,
) -> TickInspection {
    let mut rooms = Vec::new();
    for (&rname, room) in &frame.rooms {
        if filter.tick.room.is_some_and(|want| want != rname) {
            continue;
        }
        let ri = build_room_inspection(frame.header.time, room, labels, filter);
        let keep = filter.tick.creep.is_none()
            || filter.tick.room.is_some()
            || !ri.creeps.is_empty()
            || !ri.events.is_empty();
        if keep {
            rooms.push(ri);
        }
    }
    let obs = filter
        .obs
        .then(|| {
            meta.obs_json.as_deref().filter(|s| !s.is_empty()).map(|s| {
                serde_json::from_str(s).unwrap_or_else(|_| serde_json::Value::String(s.to_owned()))
            })
        })
        .flatten();
    TickInspection {
        tick: meta.tick,
        is_keyframe: meta.is_keyframe,
        is_panicked: pkt.is_panicked(),
        cpu: meta.cpu,
        bucket: meta.bucket,
        fault_count: meta.fault_count,
        refusal_count: meta.refusal_count,
        out_hash: format!("{:016x}", meta.out_hash),
        mem_hash: format!("{:016x}", meta.mem_hash),
        room_count: frame.rooms.len(),
        rooms,
        obs,
        memory,
    }
}

fn build_room_inspection(
    now: u32,
    room: &RoomState,
    labels: &EntityLabels,
    filter: &InspectFilter,
) -> RoomInspection {
    let creep_only = filter.tick.creep.is_some() && filter.tick.room.is_none();
    let mut creeps: Vec<_> = room
        .creeps
        .iter()
        .filter(|c| filter.tick.creep.as_deref().is_none_or(|sub| c.name.contains(sub)))
        .map(|c| inspect_creep(now, c, labels))
        .collect();
    creeps.sort_by(|a, b| b.ours.cmp(&a.ours).then_with(|| a.name.cmp(&b.name)));

    let mut towers = Vec::new();
    let mut key_structures = Vec::new();
    let mut controller = None;
    if filter.structures && !creep_only {
        let ramparts: BTreeMap<Pos, u32> = room
            .structures
            .iter()
            .filter(|s| s.structure_type() == StructureType::Rampart)
            .map(|s| (s.pos, s.hits))
            .collect();
        for s in &room.structures {
            collect_structure_info(
                s,
                labels,
                &ramparts,
                &mut towers,
                &mut key_structures,
                &mut controller,
            );
        }
        towers.sort_by_key(|t| (t.x, t.y));
        key_structures.sort();
    }

    let events = if filter.events {
        room.events
            .iter()
            .filter(|ev| {
                !creep_only
                    || filter
                        .tick
                        .creep
                        .as_deref()
                        .is_none_or(|sub| event_mentions_creep(ev, labels, sub))
            })
            .filter_map(|ev| format_event(ev, labels, filter.all_events))
            .collect()
    } else {
        Vec::new()
    };

    RoomInspection {
        room: room.name.to_string(),
        controller,
        creeps,
        towers,
        key_structures,
        events,
    }
}

fn inspect_creep(now: u32, c: &Creep, labels: &EntityLabels) -> CreepInspection {
    CreepInspection {
        name: c.name.to_string(),
        owner: labels.user(c.owner),
        ours: c.owner == labels.me,
        x: c.pos.x(),
        y: c.pos.y(),
        hits: c.hits,
        hits_max: c.hits_max,
        fatigue: c.fatigue,
        ttl: c.ticks_to_live(now),
        body: format_body(&c.body),
    }
}

fn collect_structure_info(
    s: &overtick_types::Structure,
    labels: &EntityLabels,
    ramparts: &BTreeMap<Pos, u32>,
    towers: &mut Vec<TowerInspection>,
    key_structures: &mut Vec<String>,
    controller: &mut Option<String>,
) {
    let ramp = ramparts.get(&s.pos).copied();
    let r = format_rampart_suffix(ramp);
    match &s.data {
        StructureData::Tower => towers.push(TowerInspection {
            x: s.pos.x(),
            y: s.pos.y(),
            owner: s.owner.map_or_else(|| "none".to_owned(), |u| labels.user(u)),
            energy: s.store.amount(ResourceType::Energy),
            hits: s.hits,
            rampart_hits: ramp,
        }),
        StructureData::Controller { level, safe_mode, safe_mode_cooldown, .. } => {
            let owner = s.owner.map_or_else(|| "unowned".to_owned(), |u| labels.user(u));
            *controller =
                Some(format!("RCL{level}({owner}) sm={safe_mode:?} cd={safe_mode_cooldown:?}"));
        }
        StructureData::Spawn { name, spawning } => {
            let sp = spawning.as_ref().map_or("", |sp| sp.name.as_str());
            key_structures.push(format!(
                "spawn({name})@({},{}) hp={}/{}{r} sp={sp}",
                s.pos.x(),
                s.pos.y(),
                s.hits,
                s.hits_max
            ));
        }
        StructureData::Storage | StructureData::Terminal { .. } => {
            key_structures.push(format!(
                "{}@({},{}) e={}{r}",
                s.structure_type().screeps_name(),
                s.pos.x(),
                s.pos.y(),
                s.store.amount(ResourceType::Energy),
            ));
        }
        _ => {}
    }
}

#[must_use]
pub fn render_inspection(insp: &TickInspection) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "=== t{} {}{} cpu={:.2} bucket={} rooms={} faults={} ref={} out={} mem={} ===",
        insp.tick,
        if insp.is_keyframe { "KF" } else { "  " },
        if insp.is_panicked { " PANICKED" } else { "" },
        insp.cpu.unwrap_or(0.0),
        insp.bucket.unwrap_or(0),
        insp.room_count,
        insp.fault_count,
        insp.refusal_count,
        insp.out_hash,
        insp.mem_hash,
    );
    for r in &insp.rooms {
        let ctrl = r.controller.as_deref().unwrap_or("");
        let _ = writeln!(out, "  room {} {ctrl}", r.room);
        for c in &r.creeps {
            let ttl = c.ttl.map_or_else(|| "-".to_owned(), |t| t.to_string());
            let _ = writeln!(
                out,
                "    [{}] {} @({},{}) hp={}/{} fat={} ttl={} [{}]",
                c.owner, c.name, c.x, c.y, c.hits, c.hits_max, c.fatigue, ttl, c.body
            );
        }
        if !r.towers.is_empty() {
            let ts: Vec<_> = r
                .towers
                .iter()
                .map(|t| {
                    let ramp = format_rampart_suffix(t.rampart_hits);
                    format!("({},{})[{}] e={}{ramp}", t.x, t.y, t.owner, t.energy)
                })
                .collect();
            let _ = writeln!(out, "    towers: {}", ts.join(", "));
        }
        if !r.key_structures.is_empty() {
            let _ = writeln!(out, "    structs: {}", r.key_structures.join(", "));
        }
        for ev in &r.events {
            let _ = writeln!(out, "    ev: {ev}");
        }
    }
    if let Some(obs) = &insp.obs {
        let _ = writeln!(out, "  obs: {obs}");
    }
    if let Some(mem) = &insp.memory {
        let _ = writeln!(out, "  mem: {mem}");
    }
    out
}

#[cfg(test)]
mod tests {
    use overtick_types::{
        AttackType, CpuInfo, DestroyedObjectType, HealType, Pos, Structure, Terrain,
        constants::BODYPART_HITS,
    };
    use overtick_wire::{
        TickHeader,
        codec::Writer,
        frame::encode_tick_frame,
        record::{KeyframeFlags, RecordPacket, encode_record_packet},
    };

    use super::*;
    use crate::schema::{TickRow, TickSummary, encode_ticks_parquet};

    #[test]
    fn format_body_groups_boosts_and_live_counts() {
        let mut body = vec![
            BodyPart {
                kind: BodyPartType::Tough,
                hits: 0,
                boost: Some(ResourceType::GhodiumAlkalide),
            },
            BodyPart {
                kind: BodyPartType::Tough,
                hits: BODYPART_HITS,
                boost: Some(ResourceType::GhodiumAlkalide),
            },
            BodyPart {
                kind: BodyPartType::Work,
                hits: BODYPART_HITS,
                boost: Some(ResourceType::ZynthiumHydride),
            },
            BodyPart::fresh(BodyPartType::Move),
            BodyPart::fresh(BodyPartType::Move),
        ];
        assert_eq!(format_body(&body), "T1/2(GHO2) W1(ZH) M2");
        body[0].hits = BODYPART_HITS;
        assert_eq!(format_body(&body), "T2(GHO2) W1(ZH) M2");
    }

    #[test]
    fn inspect_parquet_decodes_creeps_destroyed_labels_and_elided_memory() {
        let room_name: RoomName = "E13N26".parse().unwrap();
        let me = UserId(1);
        let foe = UserId(10);
        let sapper_id = ObjId::from_u64(10);
        let tower_id = ObjId::from_u64(20);

        let mut room1 = RoomState::empty(room_name, Terrain::plain());
        let mut sapper = Creep::new(
            sapper_id,
            "fight-1-0",
            me,
            Pos::new(28, 23).unwrap(),
            &[BodyPartType::Tough, BodyPartType::Work, BodyPartType::Move],
        );
        sapper.body[0].boost = Some(ResourceType::CatalyzedGhodiumAlkalide);
        sapper.hits = 250;
        room1.creeps.push(sapper);
        let mut tower_store =
            overtick_types::Store::with_resource_capacity(ResourceType::Energy, 1000);
        tower_store.add(ResourceType::Energy, 910);
        let tower = Structure {
            id: tower_id,
            pos: Pos::new(28, 20).unwrap(),
            owner: Some(foe),
            hits: 3000,
            hits_max: 3000,
            store: tower_store,
            off: false,
            data: StructureData::Tower,
        };
        room1.structures.push(tower.clone());

        let mut room2 = RoomState::empty(room_name, Terrain::plain());
        room2.structures.push(tower);
        room2.events.push(RoomEvent {
            object_id: tower_id,
            kind: EventKind::Attack {
                target_id: sapper_id,
                damage: 600,
                attack_type: AttackType::Ranged,
            },
        });
        room2.events.push(RoomEvent {
            object_id: sapper_id,
            kind: EventKind::ObjectDestroyed { object_type: DestroyedObjectType::Creep },
        });
        room2.events.push(RoomEvent {
            object_id: tower_id,
            kind: EventKind::Heal { target_id: tower_id, amount: 100, heal_type: HealType::Ranged },
        });

        let mk_row = |tick: u32, room: &RoomState, kf: bool, elided: bool| {
            let header = TickHeader {
                time: tick,
                user: me,
                user_state: None,
                cpu: CpuInfo { limit: 20.0, tick_limit: 500.0, bucket: 10_000.0 },
                season12_score: 0,
                user_site_count: 0,
                channel_revs: [0; overtick_wire::CHANNEL_COUNT],
            };
            let mut tf_bytes = Vec::new();
            encode_tick_frame(
                &mut Writer::new(&mut tf_bytes),
                &header,
                &[],
                None,
                [(room, false)],
                1,
            );
            let mut channels = Vec::new();
            if kf {
                let mut user_bytes = Vec::new();
                let mut uw = Writer::new(&mut user_bytes);
                uw.u32(1);
                uw.user_id(foe);
                uw.str("Shibdib");
                channels.push((ChannelId::Usernames, user_bytes));
                channels.push((ChannelId::RawMemory, br#"{"v":1}"#.to_vec()));
            }
            let pkt = RecordPacket {
                tick,
                flags: KeyframeFlags { keyframe: kf, cold_start: false }.to_flags_byte(elided),
                tick_frame: tf_bytes,
                channels,
                host_exts: vec![],
                extra_segments: vec![],
                out_hash: 0x1234,
                mem_hash: 0x5678,
                refusals: vec![],
                obs_json: r#"{"cpu":1.2}"#.into(),
            };
            let mut pkt_bytes = Vec::new();
            encode_record_packet(&pkt, &mut pkt_bytes);
            TickRow {
                meta: TickSummary {
                    tick,
                    ts_ms: 0,
                    is_keyframe: kf,
                    is_cold_start: false,
                    cpu: Some(1.2),
                    bucket: Some(10_000),
                    fault_count: 0,
                    refusal_count: 0,
                    out_hash: 0x1234,
                    mem_hash: 0x5678,
                    obs_json: Some(r#"{"cpu":1.2}"#.into()),
                },
                packet: pkt_bytes,
            }
        };

        let pq = encode_ticks_parquet(&[
            mk_row(469_418, &room1, true, false).into(),
            mk_row(469_419, &room2, false, true).into(),
        ])
        .unwrap();
        let tmp = std::env::temp_dir().join("overtick_blackbox_inspect_test.parquet");
        std::fs::write(&tmp, pq).unwrap();

        let full = inspect_parquet(
            &tmp,
            &InspectFilter {
                events: true,
                structures: true,
                obs: true,
                memory: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(full.len(), 2);
        assert_eq!(full[0].rooms[0].creeps[0].body, "T1(XGHO2) W1 M1");
        assert_eq!(full[0].rooms[0].towers[0].owner, "Shibdib");
        assert_eq!(full[0].memory.as_deref(), Some(r#"{"v":1}"#));
        assert!(full[1].memory.as_deref().is_some_and(|m| m.contains("elided")));
        assert!(
            full[1].rooms[0].events[0]
                .contains("tower@(28,20) Attack(Ranged, dmg=600) -> fight-1-0")
        );
        assert!(full[1].rooms[0].events[1].contains("fight-1-0 Destroyed(Creep)"));

        let creep_only = inspect_parquet(
            &tmp,
            &InspectFilter {
                tick: TickFilter { creep: Some("fight-1-0".into()), ..Default::default() },
                events: true,
                structures: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(creep_only[1].rooms.len(), 1);
        assert_eq!(creep_only[1].rooms[0].events.len(), 2);
        assert!(creep_only[1].rooms[0].towers.is_empty());

        assert!(
            inspect_parquet(&tmp.with_extension("missing"), &InspectFilter::default()).is_err()
        );
        assert!(
            inspect_parquet(
                &tmp,
                &InspectFilter {
                    tick: TickFilter {
                        from: Some(469_420),
                        to: Some(469_418),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .is_err()
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn intent_mentions_creep_checks_resolved_entities_not_verbs() {
        let mut labels = EntityLabels::default();
        let m0 = ObjId::from_u64(1);
        let m2 = ObjId::from_u64(2);
        labels.objects.insert(m0, "fight-1-0".to_owned());
        labels.objects.insert(m2, "fight-1-2".to_owned());

        let move_intent =
            Intent::Creep { actor: m0, action: CreepAction::Move(overtick_types::Direction::Top) };
        let heal_intent = Intent::Creep { actor: m2, action: CreepAction::Heal(m0) };
        assert!(intent_mentions_creep(&move_intent, &labels, "fight-1-0"));
        assert!(intent_mentions_creep(&heal_intent, &labels, "fight-1-0"));
        assert!(!intent_mentions_creep(&move_intent, &labels, "Move"));
        assert!(!intent_mentions_creep(&move_intent, &labels, "fight-1-2"));
    }
}
