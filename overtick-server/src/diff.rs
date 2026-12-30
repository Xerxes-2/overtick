use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use overtick_engine::{Room, World, room_objects};
pub use overtick_engine::{format_user_id, parse_user_id};
use overtick_types::{
    ObjId, Pos, ResourceType, RoomName, RoomState, Structure, StructureData, TerminalNetwork,
    UserId,
};
use rustc_hash::{FxHashMap, FxHashSet};
use simd_json::{OwnedValue as Value, StaticNode, json, owned::Object as Map, prelude::*};

pub type ObjectMap = BTreeMap<String, Value>;

/// Tracks previous serialized JSON object maps ONLY for actively subscribed rooms.
/// Unobserved rooms incur zero JSON serialization or diffing work.
#[derive(Debug, Default)]
pub struct RoomDiffTracker {
    baselines: BTreeMap<RoomName, ObjectMap>,
    /// Sent again only when they change, as badges can be larger than all else in a frame.
    users: BTreeMap<RoomName, Map>,
}

impl RoomDiffTracker {
    /// Produces the full initial object map for a newly subscribed client,
    /// caching the baseline only if the room is not already tracked (avoiding
    /// clobbering an active baseline when a second client subscribes).
    pub fn snapshot_for(&mut self, room: &Room, time: u32) -> Value {
        let map = self.baselines.entry(room.name).or_insert_with(|| serialize_room_objects(room));
        build_room_frame(map_to_json_obj(map), time, None)
    }

    /// Official first `room:` frame (`rooms.js` onSubscribe): `objects`, `users`, the viewer's
    /// `flags` and `info`, without `gameTime` or `visual`.
    pub fn snapshot_for_viewer(
        &mut self,
        world: &World,
        room_name: RoomName,
        viewer: Option<UserId>,
        badges: &BTreeMap<UserId, Value>,
    ) -> Option<Value> {
        let room = world.rooms.get(&room_name)?;
        self.baselines.entry(room_name).or_insert_with(|| serialize_room_objects_public(room));
        // The newcomer may get a newer badge than the others were sent.
        self.users.remove(&room_name);
        let viewer_objs = serialize_room_objects_for_viewer(room, viewer);
        let mut frame = json!({
            "objects": Value::from(map_to_json_obj(&viewer_objs)),
            "users": Value::from(collect_room_users_with_badges(world, room, badges)),
            "info": { "mode": "world" },
        });
        let flags = serialize_room_flags_for_user(world, room_name, viewer);
        if !flags.is_empty() {
            let _ = frame.insert("flags", flags);
        }
        Some(frame)
    }

    /// World-aware incremental object diff using public-safe baseline (zero private `say` leakage).
    pub fn diff_and_advance_world_public(
        &mut self,
        world: &World,
        room_name: RoomName,
        badges: &BTreeMap<UserId, Value>,
    ) -> Option<Value> {
        let room = world.rooms.get(&room_name)?;
        let next = serialize_room_objects_public(room);
        let patch = match self.baselines.get(&room_name) {
            Some(prev) => compute_object_diff(prev, &next),
            None => map_to_json_obj(&next),
        };
        self.baselines.insert(room_name, next);
        if patch.is_empty() && !room_has_active_timers(room, world.time) {
            return None;
        }
        let users = (!patch.is_empty())
            .then(|| collect_room_users_with_badges(world, room, badges))
            .filter(|users| self.users.get(&room_name) != Some(users));
        if let Some(users) = &users {
            self.users.insert(room_name, users.clone());
        }
        Some(build_room_frame(patch, world.time, users))
    }

    /// Computes a minimal Screeps client diff patch (`changed fields` / `null` deletions)
    /// against the room's last broadcast state and advances the baseline.
    /// Returns `None` if nothing changed on this tick.
    pub fn diff_and_advance(&mut self, room: &Room, time: u32) -> Option<Value> {
        let next = serialize_room_objects(room);
        let patch = match self.baselines.get(&room.name) {
            Some(prev) => compute_object_diff(prev, &next),
            None => map_to_json_obj(&next),
        };
        self.baselines.insert(room.name, next);
        if patch.is_empty() {
            return None;
        }
        Some(build_room_frame(patch, time, None))
    }

    /// Evicts cached JSON state immediately when the last observer unsubscribes.
    pub fn evict(&mut self, room: RoomName) {
        self.baselines.remove(&room);
        self.users.remove(&room);
    }

    #[must_use]
    pub fn tracked_rooms(&self) -> usize {
        self.baselines.len()
    }
}

fn build_room_frame(objects: Map, game_time: u32, users: Option<Map>) -> Value {
    let mut frame = json!({
        "objects": Value::from(objects),
        "gameTime": game_time,
        "info": { "mode": "world" },
    });
    if let Some(u) = users {
        let _ = frame.insert("users", Value::from(u));
    }
    frame
}

fn map_to_json_obj(map: &ObjectMap) -> Map {
    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Computes official Screeps room diff:
/// - New object -> full JSON object
/// - Removed object -> `null`
/// - Modified object -> recursive diff containing only changed keys (removed keys as `null`)
#[must_use]
pub fn compute_object_diff(prev: &ObjectMap, next: &ObjectMap) -> Map {
    let mut diff = Map::new();
    for id in prev.keys() {
        if !next.contains_key(id) {
            diff.insert(id.clone(), Value::Static(StaticNode::Null));
        }
    }
    for (id, next_val) in next {
        match prev.get(id) {
            None => {
                diff.insert(id.clone(), next_val.clone());
            }
            Some(prev_val) if prev_val != next_val => {
                diff.insert(id.clone(), diff_single_object(prev_val, next_val, 0));
            }
            _ => {}
        }
    }
    diff
}

fn diff_single_object(prev: &Value, next: &Value, depth: u8) -> Value {
    let (Some(p_obj), Some(n_obj)) = (prev.as_object(), next.as_object()) else {
        return next.clone();
    };
    let mut patch = Map::new();
    for k in p_obj.keys() {
        if !n_obj.contains_key(k.as_str()) {
            patch.insert(k.clone(), Value::Static(StaticNode::Null));
        }
    }
    for (k, nv) in n_obj {
        match p_obj.get(k.as_str()) {
            Some(pv) if pv == nv => {}
            Some(pv) if depth == 0 && pv.is_object() && nv.is_object() => {
                patch.insert(k.clone(), diff_single_object(pv, nv, 1));
            }
            _ => {
                patch.insert(k.clone(), nv.clone());
            }
        }
    }
    Value::from(patch)
}

#[must_use]
pub fn serialize_room_objects(room: &Room) -> ObjectMap {
    serialize_room_objects_inner(room, None, true)
}

#[must_use]
pub fn serialize_room_objects_public(room: &Room) -> ObjectMap {
    serialize_room_objects_inner(room, None, false)
}

#[must_use]
pub fn serialize_room_objects_for_viewer(room: &Room, viewer: Option<UserId>) -> ObjectMap {
    serialize_room_objects_inner(room, viewer, false)
}

fn serialize_room_objects_inner(
    room: &Room,
    viewer: Option<UserId>,
    include_all_private: bool,
) -> ObjectMap {
    let mut out = room_objects(room);
    seed_action_logs(&mut out);
    attach_says(room, viewer, include_all_private, &mut out);
    write_action_logs(action_log_updates(room), &mut out);
    out
}

/// A room as spectators saw it tick by tick, serializing only the objects that change.
#[derive(Default)]
pub(crate) struct RoomReplay<'a> {
    room: Option<&'a Room>,
    objects: ObjectMap,
    /// What acted or was acted on, whose `actionLog` is empty again a tick later.
    logged: FxHashSet<ObjId>,
}

impl<'a> RoomReplay<'a> {
    /// The [`compute_object_diff`] between `serialize_room_objects_public` of the last room and
    /// of this one.
    pub(crate) fn advance(&mut self, room: &'a Room) -> Map {
        let updates = action_log_updates(room);
        let logged = updates.iter().map(|u| u.0).collect();
        let mut stale = std::mem::replace(&mut self.logged, logged);
        stale.extend(&self.logged);
        let mut next = match self.room.replace(room) {
            Some(last) if last.power_enabled == room.power_enabled => {
                collect_changed_objects(last, room, &mut stale);
                room_objects(&with_objects(room, &stale))
            }
            _ => {
                stale.extend(self.objects.keys().filter_map(|id| id.parse::<ObjId>().ok()));
                room_objects(room)
            }
        };
        seed_action_logs(&mut next);
        attach_says(room, None, false, &mut next);
        write_action_logs(updates, &mut next);
        let last: ObjectMap =
            stale.iter().filter_map(|id| self.objects.remove_entry(&id.to_string())).collect();
        let changes = compute_object_diff(&last, &next);
        self.objects.append(&mut next);
        changes
    }
}

/// `room` without the objects not in `ids`.
fn with_objects(room: &RoomState, ids: &FxHashSet<ObjId>) -> RoomState {
    fn pick<T: Clone>(all: &[T], ids: &FxHashSet<ObjId>, id: fn(&T) -> ObjId) -> Vec<T> {
        all.iter().filter(|o| ids.contains(&id(o))).cloned().collect()
    }
    RoomState {
        creeps: pick(&room.creeps, ids, |o| o.id),
        power_creeps: pick(&room.power_creeps, ids, |o| o.id),
        structures: pick(&room.structures, ids, |o| o.id),
        sources: pick(&room.sources, ids, |o| o.id),
        minerals: pick(&room.minerals, ids, |o| o.id),
        deposits: pick(&room.deposits, ids, |o| o.id),
        resources: pick(&room.resources, ids, |o| o.id),
        tombstones: pick(&room.tombstones, ids, |o| o.id),
        ruins: pick(&room.ruins, ids, |o| o.id),
        sites: pick(&room.sites, ids, |o| o.id),
        nukes: pick(&room.nukes, ids, |o| o.id),
        effects: room
            .effects
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .map(|(&id, effects)| (id, effects.clone()))
            .collect(),
        power_enabled: room.power_enabled,
        ..RoomState::empty(room.name, room.terrain.clone())
    }
}

fn collect_changed_objects(last: &RoomState, next: &RoomState, changed: &mut FxHashSet<ObjId>) {
    fn compare<'a, T: PartialEq + 'a>(
        last: impl Iterator<Item = (ObjId, &'a T)>,
        next: impl Iterator<Item = (ObjId, &'a T)>,
        changed: &mut FxHashSet<ObjId>,
    ) {
        let mut last: FxHashMap<ObjId, &T> = last.collect();
        changed.extend(next.filter(|(id, o)| last.remove(id) != Some(o)).map(|(id, _)| id));
        changed.extend(last.into_keys());
    }
    macro_rules! compare_lists {
        ($($list:ident),*) => {$(
            if last.$list != next.$list {
                compare(
                    last.$list.iter().map(|o| (o.id, o)),
                    next.$list.iter().map(|o| (o.id, o)),
                    changed,
                );
            }
        )*};
    }
    compare_lists!(
        creeps,
        power_creeps,
        structures,
        sources,
        minerals,
        deposits,
        resources,
        tombstones,
        ruins,
        sites,
        nukes
    );
    compare(
        last.effects.iter().map(|(&id, e)| (id, e)),
        next.effects.iter().map(|(&id, e)| (id, e)),
        changed,
    );
}

#[must_use]
pub fn private_says_for_user(room: &RoomState, viewer: UserId) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for c in &room.creeps {
        if c.owner == viewer
            && let Some(ref s) = c.say
            && !s.is_public
        {
            out.insert(c.id.to_string(), json!({ "message": s.message, "isPublic": false }));
        }
    }
    for pc in &room.power_creeps {
        if pc.owner == viewer
            && let Some(ref s) = pc.say
            && !s.is_public
        {
            out.insert(pc.id.to_string(), json!({ "message": s.message, "isPublic": false }));
        }
    }
    out
}

/// Official `processor.js` resets `actionLog` to these null keys every tick.
fn action_log_keys(object_type: &str) -> Option<&'static [&'static str]> {
    Some(match object_type {
        "creep" => &[
            "attacked",
            "healed",
            "attack",
            "rangedAttack",
            "rangedMassAttack",
            "rangedHeal",
            "harvest",
            "heal",
            "repair",
            "build",
            "say",
            "upgradeController",
            "reserveController",
        ],
        "powerCreep" => &["spawned", "attack", "attacked", "healed", "power", "say"],
        "invaderCore" => {
            &["transferEnergy", "reserveController", "attackController", "upgradeController"]
        }
        "tower" => &["attack", "heal", "repair"],
        "link" => &["transferEnergy"],
        "lab" => &["runReaction", "reverseReaction"],
        "factory" => &["produce"],
        _ => return None,
    })
}

fn seed_action_logs(out: &mut ObjectMap) {
    for obj in out.values_mut() {
        if let Some(keys) = obj.get("type").and_then(Value::as_str).and_then(action_log_keys) {
            let log: Map =
                keys.iter().map(|&k| (k.to_owned(), Value::Static(StaticNode::Null))).collect();
            let _ = obj.insert("actionLog", Value::from(log));
        }
    }
}

fn attach_says(
    room: &RoomState,
    viewer: Option<UserId>,
    include_all_private: bool,
    out: &mut ObjectMap,
) {
    let says = room
        .creeps
        .iter()
        .map(|c| (c.id, c.owner, c.say.as_ref()))
        .chain(room.power_creeps.iter().map(|p| (p.id, p.owner, p.say.as_ref())));
    for (id, owner, say) in says {
        let Some(s) = say else {
            continue;
        };
        if !s.is_public && !include_all_private && viewer != Some(owner) {
            continue;
        }
        if let Some(log) = out.get_mut(&id.to_string()).and_then(|o| o.get_mut("actionLog")) {
            let _ = log.insert("say", json!({ "message": s.message, "isPublic": s.is_public }));
        }
    }
}

/// The objects events name, with the type of those that keep an `actionLog`.
struct ObjectIndex<'a> {
    room: &'a RoomState,
    objects: FxHashMap<ObjId, (&'static str, Pos)>,
}

impl<'a> ObjectIndex<'a> {
    fn new(room: &'a RoomState) -> Self {
        let mut objects = FxHashMap::default();
        if !room.events.is_empty() {
            objects.extend(room.sources.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.minerals.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.creeps.iter().map(|o| (o.id, ("creep", o.pos))));
            objects.extend(room.power_creeps.iter().map(|o| (o.id, ("powerCreep", o.pos))));
            objects.extend(room.deposits.iter().map(|o| (o.id, ("", o.pos))));
            let structure = |s: &Structure| (s.id, (s.structure_type().screeps_name(), s.pos));
            objects.extend(room.structures.iter().map(structure));
            objects.extend(room.sites.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.resources.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.tombstones.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.ruins.iter().map(|o| (o.id, ("", o.pos))));
            objects.extend(room.nukes.iter().map(|o| (o.id, ("", o.pos))));
        }
        Self { room, objects }
    }

    fn type_of(&self, id: ObjId) -> &'static str {
        self.objects.get(&id).map_or("", |o| o.0)
    }

    /// Where an object is, or was when it died.
    fn xy(&self, id: ObjId) -> Option<Value> {
        let dead = || {
            let tomb = self.room.tombstones.iter().find(|t| t.creep_id == id).map(|t| t.pos);
            tomb.or_else(|| self.room.ruins.iter().find(|r| r.structure_id == id).map(|r| r.pos))
        };
        self.objects.get(&id).map(|o| o.1).or_else(dead).map(xy)
    }
}

fn xy(pos: Pos) -> Value {
    json!({ "x": pos.x(), "y": pos.y() })
}

fn event_action_log_entry(
    index: &ObjectIndex<'_>,
    actor: ObjId,
    kind: &overtick_types::EventKind,
    controller: Option<Pos>,
) -> Option<(&'static str, Value)> {
    use overtick_types::{AttackType, EventKind, HealType};
    let is_tower = index.type_of(actor) == "tower";
    match *kind {
        EventKind::Attack { target_id, attack_type, .. } => match attack_type {
            AttackType::Ranged => {
                let field = if is_tower { "attack" } else { "rangedAttack" };
                index.xy(target_id).map(|p| (field, p))
            }
            AttackType::RangedMass => Some(("rangedMassAttack", Value::object())),
            AttackType::Melee | AttackType::Dismantle => index.xy(target_id).map(|p| ("attack", p)),
            AttackType::HitBack | AttackType::Nuke => None,
        },
        EventKind::Heal { target_id, heal_type, .. } => {
            let field = match heal_type {
                HealType::Ranged if !is_tower => "rangedHeal",
                _ => "heal",
            };
            index.xy(target_id).map(|p| (field, p))
        }
        EventKind::Repair { target_id, .. } => index.xy(target_id).map(|p| ("repair", p)),
        EventKind::Build { pos, .. } => Some(("build", xy(pos))),
        EventKind::Harvest { target_id, .. } => index.xy(target_id).map(|p| ("harvest", p)),
        EventKind::UpgradeController { .. } => controller.map(|p| ("upgradeController", xy(p))),
        EventKind::ReserveController { .. } => controller.map(|p| ("reserveController", xy(p))),
        EventKind::AttackController => {
            let is_core = index.type_of(actor) == "invaderCore";
            let field = if is_core { "reserveController" } else { "attack" };
            controller.map(|p| (field, xy(p)))
        }
        EventKind::Power { power, target_id } => {
            let mut entry = target_id.and_then(|id| index.xy(id)).or_else(|| index.xy(actor))?;
            let _ = entry.insert("id", power as u16);
            Some(("power", entry))
        }
        _ => None,
    }
}

type ActionLogUpdate = (ObjId, &'static str, Value);

/// The `actionLog` fields the tick's events and actions set, later ones over earlier ones.
fn action_log_updates(room: &Room) -> Vec<ActionLogUpdate> {
    let controller = room.controller().map(|c| c.pos);
    let index = ObjectIndex::new(room);
    let mut updates = Vec::new();
    let logged = |a: &overtick_engine::LoggedAction| {
        let (field, val) = overtick_engine::action_log_entry(&a.kind);
        (a.object_id, field, val)
    };
    let mut actions = room.actions.iter().peekable();
    for (i, ev) in room.events.iter().enumerate() {
        while let Some(a) = actions.next_if(|a| a.after_events <= i) {
            updates.push(logged(a));
        }
        let entry = event_action_log_entry(&index, ev.object_id, &ev.kind, controller);
        updates.extend(entry.map(|(field, val)| (ev.object_id, field, val)));
        updates.extend(reciprocal_action_log(&index, ev.object_id, &ev.kind));
    }
    updates.extend(actions.map(logged));
    updates
}

fn write_action_logs(updates: Vec<ActionLogUpdate>, out: &mut ObjectMap) {
    for (id, field, val) in updates {
        if let Some(log) = out.get_mut(&id.to_string()).and_then(|o| o.get_mut("actionLog")) {
            let _ = log.insert(field, val);
        }
    }
}

fn reciprocal_action_log(
    index: &ObjectIndex<'_>,
    actor: ObjId,
    kind: &overtick_types::EventKind,
) -> Option<ActionLogUpdate> {
    use overtick_types::EventKind;
    match *kind {
        EventKind::Attack { target_id, .. } => {
            action_log_keys(index.type_of(target_id))?;
            Some((target_id, "attacked", index.xy(actor)?))
        }
        EventKind::Heal { target_id, .. } => Some((target_id, "healed", index.xy(actor)?)),
        EventKind::Transfer { target_id, .. }
            if matches!(index.type_of(actor), "link" | "invaderCore") =>
        {
            Some((actor, "transferEnergy", index.xy(target_id)?))
        }
        _ => None,
    }
}

fn collect_room_user_ids(room: &RoomState) -> BTreeSet<UserId> {
    let mut ids = BTreeSet::new();
    for s in &room.structures {
        ids.extend(s.owner);
        if let StructureData::Controller { reservation, sign, .. } = &s.data {
            ids.extend(reservation.as_ref().map(|r| r.user));
            ids.extend(sign.as_ref().map(|sg| sg.user));
        }
    }
    ids.extend(room.creeps.iter().map(|c| c.owner));
    ids.extend(room.power_creeps.iter().map(|pc| pc.owner));
    ids.extend(room.sites.iter().map(|si| si.owner));
    ids.extend(room.tombstones.iter().map(|t| t.creep_owner));
    ids.extend(room.ruins.iter().filter_map(|r| r.structure_owner));
    ids
}

fn hsl_to_hex(hue_deg: u32) -> String {
    // S = 0.70, L = 0.50 -> C = 0.70, m = 0.15
    let h = f64::from(hue_deg % 360) / 60.0;
    let c = 0.70_f64;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hue_deg % 360 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f64| ((v + 0.15) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{:02x}{:02x}{:02x}", to_u8(r1), to_u8(g1), to_u8(b1))
}

#[must_use]
pub fn default_user_badge(uid: UserId) -> Value {
    match uid {
        UserId::INVADER => return crate::badge::invader_badge(),
        UserId::SOURCE_KEEPER => return Value::null(),
        _ => {}
    }
    let hue = (uid.0.wrapping_mul(53) % 360) as u32;
    json!({
        "type": (uid.0 % 24) + 1,
        "color1": hsl_to_hex(hue),
        "color2": "#ffffff",
        "color3": "#333333",
        "param": 0,
        "flip": false,
    })
}

/// Collects user records applying custom user badges where configured.
#[must_use]
pub fn collect_room_users_with_badges(
    world: &World,
    room: &RoomState,
    badges: &BTreeMap<UserId, Value>,
) -> Map {
    let mut out = Map::new();
    for uid in collect_room_user_ids(room) {
        let key = format_user_id(uid);
        let username = uid
            .npc_username()
            .unwrap_or_else(|| world.users.get(&uid).map_or("", |u| u.username.as_str()));
        let badge = badges.get(&uid).cloned().unwrap_or_else(|| default_user_badge(uid));
        out.insert(key.clone(), json!({ "_id": key, "username": username, "badge": badge }));
    }
    out
}

fn escape_flag_name(name: &str) -> String {
    name.replace('|', "$VLINE$").replace('~', "$TILDE$")
}

fn format_flag_entry(f: &overtick_types::Flag) -> String {
    format!(
        "{}~{}~{}~{}~{}",
        escape_flag_name(&f.name),
        f.color as u8,
        f.secondary_color as u8,
        f.pos.x(),
        f.pos.y()
    )
}

/// Serializes only `viewer`'s flags in `room_name` (`None` -> empty string).
#[must_use]
pub fn serialize_room_flags_for_user(
    world: &World,
    room_name: RoomName,
    viewer: Option<UserId>,
) -> String {
    let Some(uid) = viewer else {
        return String::new();
    };
    world
        .flags
        .values()
        .filter(|f| f.room == room_name && f.owner == uid)
        .map(format_flag_entry)
        .collect::<Vec<_>>()
        .join("|")
}

fn structure_has_active_timer(data: &StructureData, time: u32) -> bool {
    match data {
        StructureData::Spawn { spawning: Some(_), .. } => true,
        StructureData::Controller {
            downgrade_time,
            safe_mode,
            safe_mode_cooldown,
            upgrade_blocked,
            reservation,
            ..
        } => {
            [downgrade_time, safe_mode, safe_mode_cooldown, upgrade_blocked]
                .into_iter()
                .flatten()
                .any(|&t| t > time)
                || reservation.as_ref().is_some_and(|r| r.end_time > time)
        }
        StructureData::Lab { cooldown_time: t }
        | StructureData::Terminal { cooldown_time: t }
        | StructureData::Factory { cooldown_time: t, .. }
        | StructureData::Nuker { cooldown_time: t }
        | StructureData::Road { next_decay_time: t }
        | StructureData::Container { next_decay_time: t }
        | StructureData::Rampart { next_decay_time: t, .. }
        | StructureData::PowerBank { decay_time: t } => *t > time,
        StructureData::Link { cooldown } | StructureData::Extractor { cooldown } => *cooldown > 0,
        StructureData::ConstructedWall { decay_time, .. }
        | StructureData::KeeperLair { next_spawn_time: decay_time } => {
            decay_time.is_some_and(|t| t > time)
        }
        StructureData::Portal { decay_time, unstable_time, .. } => {
            decay_time.is_some_and(|t| t > time) || unstable_time.is_some_and(|t| t > time)
        }
        StructureData::InvaderCore { deploy_time, spawning, .. } => {
            deploy_time.is_some_and(|t| t > time) || spawning.is_some()
        }
        _ => false,
    }
}

fn room_has_active_timers(room: &RoomState, time: u32) -> bool {
    let has_ephemeral = !(room.creeps.is_empty()
        && room.power_creeps.is_empty()
        && room.resources.is_empty()
        && room.tombstones.is_empty()
        && room.ruins.is_empty()
        && room.nukes.is_empty()
        && room.effects.is_empty());
    has_ephemeral
        || room.sources.iter().any(|s| s.next_regeneration_time.is_some_and(|t| t > time))
        || room.minerals.iter().any(|m| m.next_regeneration_time.is_some_and(|t| t > time))
        || room.deposits.iter().any(|d| d.cooldown_time > time || d.decay_time > time)
        || room.structures.iter().any(|s| structure_has_active_timer(&s.data, time))
}

#[derive(Default)]
struct RoomMap2Buckets {
    walls: Vec<Value>,
    roads: Vec<Value>,
    pbs: Vec<Value>,
    portals: Vec<Value>,
    ctrls: Vec<Value>,
    lairs: Vec<Value>,
    by_user: BTreeMap<String, Vec<Value>>,
}

impl RoomMap2Buckets {
    fn push_structure(&mut self, st: &Structure) {
        let pt = json!([st.pos.x(), st.pos.y()]);
        if st.structure_type() == overtick_types::StructureType::KeeperLair {
            self.lairs.push(pt);
            return;
        }
        if let Some(uid) = st.owner {
            if !matches!(
                st.data,
                StructureData::Rampart { is_public: true, .. }
                    | StructureData::ConstructedWall { newbie_wall: true, .. }
            ) {
                self.by_user.entry(format_user_id(uid)).or_default().push(pt);
            }
            return;
        }
        match st.structure_type() {
            overtick_types::StructureType::ConstructedWall => self.walls.push(pt),
            overtick_types::StructureType::Road => self.roads.push(pt),
            overtick_types::StructureType::PowerBank => self.pbs.push(pt),
            overtick_types::StructureType::Portal => self.portals.push(pt),
            overtick_types::StructureType::Controller => self.ctrls.push(pt),
            _ => {}
        }
    }
}

/// The `terminalGrid` payload of the official client's world map.
#[must_use]
pub fn serialize_terminal_grid(network: &TerminalNetwork) -> Value {
    json!({
        "x": network.x,
        "y": network.y,
        "width": network.width,
        "height": network.height,
        "active": STANDARD.encode(network.pack_active()),
    })
}

/// Builds official Screeps `roomMap2` minimap overlay coordinates for a room.
#[must_use]
pub fn serialize_room_map2(room: &RoomState) -> Value {
    let mut b = RoomMap2Buckets::default();
    for st in &room.structures {
        b.push_structure(st);
    }
    for c in &room.creeps {
        b.by_user.entry(format_user_id(c.owner)).or_default().push(json!([c.pos.x(), c.pos.y()]));
    }
    for pc in &room.power_creeps {
        b.by_user
            .entry(format_user_id(pc.owner))
            .or_default()
            .push(json!([pc.pos.x(), pc.pos.y()]));
    }
    for res in &room.resources {
        if res.resource_type == ResourceType::Power {
            b.pbs.push(json!([res.pos.x(), res.pos.y()]));
        }
    }
    let sources: Vec<Value> = room.sources.iter().map(|s| json!([s.pos.x(), s.pos.y()])).collect();
    let minerals: Vec<Value> = room
        .minerals
        .iter()
        .map(|m| json!([m.pos.x(), m.pos.y()]))
        .chain(room.deposits.iter().map(|d| json!([d.pos.x(), d.pos.y()])))
        .collect();

    let mut map = Map::new();
    map.insert("w".to_owned(), Value::from(b.walls));
    map.insert("r".to_owned(), Value::from(b.roads));
    map.insert("pb".to_owned(), Value::from(b.pbs));
    map.insert("p".to_owned(), Value::from(b.portals));
    map.insert("s".to_owned(), Value::from(sources));
    map.insert("c".to_owned(), Value::from(b.ctrls));
    map.insert("m".to_owned(), Value::from(minerals));
    map.insert("k".to_owned(), Value::from(b.lairs));
    for (uid, pts) in b.by_user {
        map.insert(uid, Value::from(pts));
    }
    Value::from(map)
}

#[cfg(test)]
mod tests {
    use overtick_engine::{LoggedActionKind, load_screeps_world_str};
    use overtick_types::{
        AttackType, BodyPartType, Creep, Effect, EffectId, EventKind, HealType, ObjId, Pos,
        PowerId, ResourceType, RoomEvent, RoomName, RoomState, Say, Terrain, UserId,
    };
    use simd_json::prelude::*;

    use super::{
        ObjectMap, Room, RoomDiffTracker, RoomReplay, compute_object_diff,
        serialize_room_objects_public,
    };

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        fn one_in(&mut self, n: usize) -> bool {
            self.below(n) == 0
        }

        /// Drops one of `list`, or takes one back from `all`.
        fn swap_one<T: Clone>(&mut self, list: &mut Vec<T>, all: &[T], id: fn(&T) -> ObjId) {
            if self.one_in(4) && !list.is_empty() {
                list.remove(self.below(list.len()));
            }
            let back = &all[self.below(all.len())];
            if self.one_in(3) && list.iter().all(|o| id(o) != id(back)) {
                list.insert(self.below(list.len() + 1), back.clone());
            }
        }
    }

    /// Every kind of object `room_objects` writes.
    fn full_room() -> Room {
        let doc = r#"{ "time": 1000, "users": { "u1": "alice", "u7": "bob" }, "rooms": [{ "name": "E1N1", "objects": [
            { "type": "controller", "x": 1, "y": 1, "user": "u1", "level": 4 },
            { "type": "tower", "x": 2, "y": 1, "user": "u1", "store": { "energy": 7 }, "storeCapacityResource": { "energy": 1000 } },
            { "type": "link", "x": 3, "y": 1, "user": "u1", "store": { "energy": 7 }, "storeCapacityResource": { "energy": 800 } },
            { "type": "lab", "x": 4, "y": 1, "user": "u1", "store": {}, "storeCapacityResource": { "energy": 2000 } },
            { "type": "factory", "x": 5, "y": 1, "user": "u1", "store": {}, "storeCapacity": 50000 },
            { "type": "invaderCore", "x": 6, "y": 1, "user": "2", "level": 2 },
            { "type": "road", "x": 7, "y": 1, "nextDecayTime": 1009 },
            { "type": "source", "x": 8, "y": 1, "energy": 25, "energyCapacity": 3000 },
            { "type": "mineral", "x": 9, "y": 1, "mineralType": "H", "mineralAmount": 5, "density": 3 },
            { "type": "deposit", "x": 10, "y": 1, "depositType": "mist", "harvested": 50, "cooldownTime": 1009, "decayTime": 9000 },
            { "type": "energy", "x": 11, "y": 1, "energy": 150, "resourceType": "energy" },
            { "type": "creep", "x": 12, "y": 1, "user": "u7", "name": "c1", "hits": 100, "hitsMax": 100, "body": [{ "type": "move", "hits": 100 }] },
            { "type": "creep", "x": 13, "y": 1, "user": "u1", "name": "c2", "hits": 100, "hitsMax": 100, "body": [{ "type": "work", "hits": 100 }] },
            { "type": "powerCreep", "x": 14, "y": 1, "user": "u1", "name": "op", "className": "operator", "level": 3, "powers": {} },
            { "type": "tombstone", "x": 15, "y": 1, "user": "u7", "deathTime": 990, "decayTime": 1009, "creepId": "507f1f77bcf86cd799439011", "creepName": "gone", "creepBody": ["work"], "store": { "energy": 5 } },
            { "type": "ruin", "x": 16, "y": 1, "destroyTime": 990, "decayTime": 1009, "structure": { "id": "507f1f77bcf86cd799439012", "type": "tower", "hits": 0, "hitsMax": 3000, "user": "u7" }, "store": {} },
            { "type": "constructionSite", "x": 17, "y": 1, "user": "u1", "structureType": "road", "progress": 3, "progressTotal": 300 },
            { "type": "nuke", "x": 18, "y": 1, "landTime": 1009, "launchRoomName": "E2N2" }
        ] }] }"#;
        let world = load_screeps_world_str(doc).unwrap().world;
        world.rooms.values().next().unwrap().clone()
    }

    fn random_event(rng: &mut Rng, ids: &[ObjId]) -> RoomEvent {
        let object_id = ids[rng.below(ids.len())];
        let target_id = ids[rng.below(ids.len())];
        let attack = |attack_type| EventKind::Attack { target_id, damage: 1, attack_type };
        let heal = |heal_type| EventKind::Heal { target_id, amount: 1, heal_type };
        let kind = match rng.below(9) {
            0 => attack(AttackType::Melee),
            1 => attack(AttackType::Ranged),
            2 => attack(AttackType::RangedMass),
            3 => heal(HealType::Melee),
            4 => heal(HealType::Ranged),
            5 => EventKind::AttackController,
            6 => EventKind::Harvest { target_id, amount: 1 },
            7 => EventKind::Power { power: PowerId::OperateLab, target_id: Some(target_id) },
            _ => EventKind::Transfer { target_id, resource_type: ResourceType::Energy, amount: 1 },
        };
        RoomEvent { object_id, kind }
    }

    fn change(room: &mut Room, full: &Room, ids: &[ObjId], rng: &mut Rng) {
        room.events.clear();
        room.actions.clear();
        rng.swap_one(&mut room.creeps, &full.creeps, |o| o.id);
        rng.swap_one(&mut room.power_creeps, &full.power_creeps, |o| o.id);
        rng.swap_one(&mut room.structures, &full.structures, |o| o.id);
        rng.swap_one(&mut room.sources, &full.sources, |o| o.id);
        rng.swap_one(&mut room.minerals, &full.minerals, |o| o.id);
        rng.swap_one(&mut room.deposits, &full.deposits, |o| o.id);
        rng.swap_one(&mut room.resources, &full.resources, |o| o.id);
        rng.swap_one(&mut room.tombstones, &full.tombstones, |o| o.id);
        rng.swap_one(&mut room.ruins, &full.ruins, |o| o.id);
        rng.swap_one(&mut room.sites, &full.sites, |o| o.id);
        rng.swap_one(&mut room.nukes, &full.nukes, |o| o.id);
        for creep in &mut room.creeps {
            creep.pos = Pos::new(12 + rng.below(3) as u8, 2).unwrap();
            let is_public = rng.one_in(2);
            creep.say = rng.one_in(3).then(|| Say { message: "hi".into(), is_public });
        }
        for structure in &mut room.structures {
            structure.hits += u32::from(rng.one_in(4));
        }
        let id = ids[rng.below(ids.len())];
        if room.effects.remove(&id).is_none() {
            let effect = Effect { id: EffectId(1 + rng.below(9) as u16), level: 1, end_time: 9 };
            room.effects.insert(id, [effect].into_iter().collect());
        }
        room.power_enabled ^= rng.one_in(10);
        for _ in 0..rng.below(4) {
            let event = random_event(rng, ids);
            room.events.push(event);
            let by = Pos::new(1, 1).unwrap();
            room.log_action(ids[rng.below(ids.len())], LoggedActionKind::Healed { by });
        }
    }

    #[test]
    fn a_replay_changes_as_the_whole_room_serialized_each_tick_does() {
        let mut full = full_room();
        // A finished building keeps the id of its site.
        let mut built = full.structures[6].clone();
        built.id = full.sites[0].id;
        full.structures.push(built);
        let ids: Vec<ObjId> = serialize_room_objects_public(&full)
            .keys()
            .map(|id| id.parse().unwrap())
            .chain([full.tombstones[0].creep_id, full.ruins[0].structure_id])
            .collect();
        let mut rng = Rng(7);
        let mut rooms = vec![full.clone()];
        for _ in 0..2000 {
            let mut next = rooms[rooms.len() - 1].clone();
            change(&mut next, &full, &ids, &mut rng);
            rooms.push(next);
        }

        let mut replay = RoomReplay::default();
        let mut last = ObjectMap::new();
        for (tick, room) in rooms.iter().enumerate() {
            let objects = serialize_room_objects_public(room);
            assert_eq!(replay.advance(room), compute_object_diff(&last, &objects), "tick {tick}");
            last = objects;
        }
    }

    #[test]
    fn incremental_diff_emits_only_changed_fields_and_null_deletions() {
        let name: RoomName = "W0N0".parse().unwrap();
        let mut room = Room::from(RoomState::empty(name, Terrain::plain()));
        let id = ObjId::from_u64(42);
        room.creeps.push(Creep::new(
            id,
            "c1",
            UserId(1),
            Pos::new(10, 10).unwrap(),
            &[BodyPartType::Move],
        ));

        let mut tracker = RoomDiffTracker::default();
        let snap = tracker.snapshot_for(&room, 1);
        assert!(snap["objects"][id.to_string().as_str()].is_object());

        // No change -> None (zero frame sent)
        assert!(tracker.diff_and_advance(&room, 2).is_none());

        // Move creep -> only `x` changes!
        room.creeps[0].pos = Pos::new(11, 10).unwrap();
        let delta = tracker.diff_and_advance(&room, 3).unwrap();
        let patch = delta["objects"][id.to_string().as_str()].as_object().unwrap();
        assert_eq!(patch.len(), 1);
        assert_eq!(patch.get("x").and_then(simd_json::OwnedValue::as_u64), Some(11));

        // Remove creep -> `null` deletion marker!
        room.creeps.clear();
        let del = tracker.diff_and_advance(&room, 4).unwrap();
        assert!(del["objects"][id.to_string().as_str()].is_null());

        // Unsubscribe -> evicts baseline cleanly
        tracker.evict(name);
        assert_eq!(tracker.tracked_rooms(), 0);
    }

    #[test]
    fn recursive_store_diff_renderer_fields_users_flags_and_second_subscriber() {
        use overtick_engine::World;
        use overtick_types::{
            Color, ConstructionSite, ControllerSign, Effect, EffectId, Flag, Reservation,
            ResourceType, Ruin, Say, Store, Structure, StructureData, StructureType, Tombstone,
        };

        let rname: RoomName = "W0N0".parse().unwrap();
        let mut world = World::new(50);
        world.register_user(UserId(1), "alice");

        let mut room = Room::from(RoomState::empty(rname, Terrain::plain()));
        room.power_enabled = true;

        let cid = ObjId::from_u64(10);
        let mut creep = Creep::new(
            cid,
            "hauler",
            UserId(1),
            Pos::new(10, 10).unwrap(),
            &[BodyPartType::Carry, BodyPartType::Move],
        );
        creep.store.add(ResourceType::Energy, 20);
        creep.store.add(ResourceType::Hydrogen, 5);
        creep.say = Some(Say { message: "hi".into(), is_public: true });
        room.creeps.push(creep);

        let sp_id = ObjId::from_u64(11);
        room.structures.push(Structure {
            id: sp_id,
            pos: Pos::new(12, 12).unwrap(),
            owner: Some(UserId(1)),
            hits: 5000,
            hits_max: 5000,
            store: Store::with_resource_capacity(ResourceType::Energy, 300),
            off: false,
            data: StructureData::Spawn { name: "S1".into(), spawning: None },
        });
        let ctrl_id = ObjId::from_u64(12);
        room.structures.push(Structure {
            id: ctrl_id,
            pos: Pos::new(14, 14).unwrap(),
            owner: Some(UserId(1)),
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Controller {
                level: 3,
                progress: 100,
                downgrade_time: Some(5000),
                safe_mode: None,
                safe_mode_available: 2,
                safe_mode_cooldown: Some(200),
                upgrade_blocked: Some(150),
                reservation: Some(Reservation { user: UserId(1), end_time: 1000 }),
                sign: Some(ControllerSign {
                    user: UserId(1),
                    text: "home".into(),
                    time: 10,
                    datetime_ms: 10_000,
                }),
            },
        });
        let pb_id = ObjId::from_u64(13);
        let mut pb_store = Store::with_general_capacity(10_000);
        pb_store.add(ResourceType::Power, 3000);
        room.structures.push(Structure {
            id: pb_id,
            pos: Pos::new(16, 16).unwrap(),
            owner: None,
            hits: 2_000_000,
            hits_max: 2_000_000,
            store: pb_store,
            off: false,
            data: StructureData::PowerBank { decay_time: 5050 },
        });
        let portal_id = ObjId::from_u64(14);
        room.structures.push(Structure {
            id: portal_id,
            pos: Pos::new(17, 17).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Portal {
                destination_room: "E0N0".parse().unwrap(),
                destination_pos: Pos::new(25, 25).unwrap(),
                decay_time: Some(9000),
                unstable_time: None,
            },
        });
        let tomb_id = ObjId::from_u64(15);
        room.tombstones.push(Tombstone {
            id: tomb_id,
            pos: Pos::new(18, 18).unwrap(),
            creep_id: ObjId::from_u64(99),
            creep_name: "fallen".into(),
            creep_owner: UserId(1),
            creep_body: vec![BodyPartType::Move],
            creep_ticks_to_live: Some(42),
            creep_saying: Some("oof".into()),
            power_creep: None,
            death_time: 49,
            decay_time: 54,
            store: Store::default(),
        });
        let ruin_id = ObjId::from_u64(16);
        room.ruins.push(Ruin {
            id: ruin_id,
            pos: Pos::new(19, 19).unwrap(),
            structure_id: ObjId::from_u64(98),
            structure_type: StructureType::Extension,
            structure_owner: Some(UserId(1)),
            structure_hits_max: 1000,
            destroy_time: 48,
            decay_time: 548,
            store: Store::default(),
        });
        let site_id = ObjId::from_u64(17);
        room.sites.push(ConstructionSite {
            id: site_id,
            pos: Pos::new(20, 20).unwrap(),
            owner: UserId(1),
            structure_type: StructureType::Spawn,
            progress: 10,
            progress_total: 15_000,
            name: Some("S2".into()),
        });
        room.effects.entry(sp_id).or_default().push(Effect {
            id: EffectId(2),
            level: 1,
            end_time: 1050,
        });
        world.insert_room(room);
        world.flags.insert(
            (UserId(1), "Rally".into()),
            Flag {
                name: "Rally".into(),
                owner: UserId(1),
                room: rname,
                pos: Pos::new(5, 6).unwrap(),
                color: Color::Red,
                secondary_color: Color::Yellow,
            },
        );

        let mut tracker = RoomDiffTracker::default();
        let badges = std::collections::BTreeMap::new();
        let snap = tracker.snapshot_for_viewer(&world, rname, Some(UserId(1)), &badges).unwrap();
        assert!(snap.get("gameTime").is_none() && snap.get("visual").is_none());
        assert_eq!(snap["users"]["u1"]["username"], "alice");
        assert_eq!(snap["flags"], "Rally~1~6~5~6");
        assert_eq!(
            snap["objects"][sp_id.to_string().as_str()]["storeCapacityResource"]["energy"],
            300
        );
        assert_eq!(snap["objects"][sp_id.to_string().as_str()]["effects"][0]["effect"], 2);
        assert_eq!(snap["objects"][ctrl_id.to_string().as_str()]["isPowerEnabled"], true);
        assert_eq!(snap["objects"][ctrl_id.to_string().as_str()]["safeModeAvailable"], 2);
        assert_eq!(snap["objects"][ctrl_id.to_string().as_str()]["sign"]["text"], "home");
        assert_eq!(snap["objects"][pb_id.to_string().as_str()]["store"]["power"], 3000);
        assert_eq!(snap["objects"][pb_id.to_string().as_str()]["decayTime"], 5050);
        assert_eq!(snap["objects"][portal_id.to_string().as_str()]["destination"]["room"], "E0N0");
        assert_eq!(snap["objects"][tomb_id.to_string().as_str()]["creepName"], "fallen");
        assert_eq!(snap["objects"][ruin_id.to_string().as_str()]["structure"]["type"], "extension");
        assert_eq!(snap["objects"][site_id.to_string().as_str()]["name"], "S2");
        assert_eq!(snap["objects"][cid.to_string().as_str()]["actionLog"]["say"]["message"], "hi");

        // Second subscriber joins mid-tick after room mutates: baseline must NOT be overwritten
        world.rooms.get_mut(&rname).unwrap().creeps[0].store.remove(ResourceType::Hydrogen, 5);
        world.time = 51;
        let _snap2 = tracker.snapshot_for_viewer(&world, rname, None, &badges).unwrap();

        // Recursive diff must emit `store: { H: null }` (leaving `energy` untouched)!
        let delta = tracker.diff_and_advance_world_public(&world, rname, &badges).unwrap();
        let store_patch = delta["objects"][cid.to_string().as_str()]["store"].as_object().unwrap();
        assert_eq!(store_patch.len(), 1);
        assert!(store_patch.get("H").is_some_and(simd_json::OwnedValue::is_null));

        // Reciprocal actionLog (`attacked` / `healed`)
        let attacker_id = ObjId::from_u64(50);
        world.rooms.get_mut(&rname).unwrap().creeps.push(Creep::new(
            attacker_id,
            "atk",
            UserId(2),
            Pos::new(11, 10).unwrap(),
            &[BodyPartType::Attack],
        ));
        world.rooms.get_mut(&rname).unwrap().events.push(overtick_types::RoomEvent {
            object_id: attacker_id,
            kind: overtick_types::EventKind::Attack {
                target_id: cid,
                damage: 30,
                attack_type: overtick_types::AttackType::Melee,
            },
        });
        world.time = 52;
        let delta = tracker.diff_and_advance_world_public(&world, rname, &badges).unwrap();
        assert_eq!(delta["objects"][cid.to_string().as_str()]["actionLog"]["attacked"]["x"], 11);
        assert_eq!(delta["users"]["2"]["username"], "Invader");

        world.rooms.get_mut(&rname).unwrap().creeps[0].hits -= 1;
        world.time = 53;
        let delta = tracker.diff_and_advance_world_public(&world, rname, &badges).unwrap();
        assert!(delta.get("users").is_none(), "{delta}");

        let _newcomer = tracker.snapshot_for_viewer(&world, rname, None, &badges).unwrap();
        world.rooms.get_mut(&rname).unwrap().creeps[0].hits -= 1;
        let delta = tracker.diff_and_advance_world_public(&world, rname, &badges).unwrap();
        assert!(delta.get("users").is_some(), "{delta}");
    }

    #[test]
    fn diff_matches_official_engine_utils_get_diff() {
        use std::{
            io::Write,
            path::Path,
            process::{Command, Stdio},
        };

        use overtick_types::{ResourceType, Store, Structure, StructureData};
        use simd_json::{OwnedValue as Value, json};

        use super::{compute_object_diff, serialize_room_objects};

        let rname: RoomName = "W0N0".parse().unwrap();
        let mut room = Room::from(RoomState::empty(rname, Terrain::plain()));
        let cid = ObjId::from_u64(1);
        let mut c1 = Creep::new(
            cid,
            "c1",
            UserId(1),
            Pos::new(10, 10).unwrap(),
            &[BodyPartType::Carry, BodyPartType::Move],
        );
        c1.store.add(ResourceType::Energy, 25);
        c1.store.add(ResourceType::Hydrogen, 10);
        room.creeps.push(c1);
        let doomed_id = ObjId::from_u64(2);
        room.creeps.push(Creep::new(
            doomed_id,
            "doomed",
            UserId(1),
            Pos::new(12, 12).unwrap(),
            &[BodyPartType::Move],
        ));
        let prev = serialize_room_objects(&room);

        // Mutate room: move c1, drop H from store, remove doomed, add new container
        room.creeps[0].pos = Pos::new(11, 10).unwrap();
        room.creeps[0].store.remove(ResourceType::Hydrogen, 10);
        room.creeps[0].store.add(ResourceType::Energy, 5);
        room.creeps.retain(|c| c.id != doomed_id);
        room.structures.push(Structure {
            id: ObjId::from_u64(3),
            pos: Pos::new(15, 15).unwrap(),
            owner: None,
            hits: 250_000,
            hits_max: 250_000,
            store: Store::with_general_capacity(2000),
            off: false,
            data: StructureData::Container { next_decay_time: 5000 },
        });
        let next = serialize_room_objects(&room);

        let rust_diff = Value::from(compute_object_diff(&prev, &next));

        let probe = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("oracle/api_diff_probe.cjs");
        let req = json!({
            "mode": "get_diff",
            "prev": prev.values().cloned().collect::<Vec<_>>(),
            "next": next.values().cloned().collect::<Vec<_>>(),
        })
        .encode();
        let mut child = Command::new("node")
            .arg(probe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn node oracle probe");
        child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "oracle stderr: {}", String::from_utf8_lossy(&out.stderr));
        let mut stdout = out.stdout;
        let oracle_diff = simd_json::to_owned_value(&mut stdout).unwrap();
        assert_eq!(
            rust_diff, oracle_diff,
            "compute_object_diff diverged from official utils.getDiff"
        );
    }

    #[test]
    fn audit_two_level_diff_tower_action_log_hybrid_lab_and_schema() {
        use overtick_types::{
            AttackType, EventKind, HealType, ResourceType, RoomEvent, Store, Structure,
            StructureData,
        };

        use super::{
            compute_object_diff, default_user_badge, serialize_room_map2, serialize_room_objects,
        };

        let rname: RoomName = "W0N0".parse().unwrap();
        let mut room = Room::from(RoomState::empty(rname, Terrain::plain()));
        let tower_id = ObjId::from_u64(1);
        let lab_id = ObjId::from_u64(2);
        let lair_id = ObjId::from_u64(3);
        let target_a = ObjId::from_u64(4);
        let target_b = ObjId::from_u64(5);

        room.structures.push(Structure {
            id: tower_id,
            pos: Pos::new(20, 20).unwrap(),
            owner: Some(UserId(1)),
            hits: 3000,
            hits_max: 3000,
            store: Store::with_resource_capacity(ResourceType::Energy, 1000),
            off: false,
            data: StructureData::Tower,
        });
        room.structures.push(Structure {
            id: lab_id,
            pos: Pos::new(21, 20).unwrap(),
            owner: Some(UserId(1)),
            hits: 5000,
            hits_max: 5000,
            store: Store::for_empty_lab(),
            off: false,
            data: StructureData::Lab { cooldown_time: 0 },
        });
        room.structures.push(Structure {
            id: lair_id,
            pos: Pos::new(22, 20).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::KeeperLair { next_spawn_time: Some(50) },
        });
        room.creeps.push(Creep::new(
            target_a,
            "a",
            UserId(2),
            Pos::new(25, 20).unwrap(),
            &[BodyPartType::Move],
        ));
        room.creeps.push(Creep::new(
            target_b,
            "b",
            UserId(2),
            Pos::new(26, 20).unwrap(),
            &[BodyPartType::Move],
        ));
        room.events.push(RoomEvent {
            object_id: tower_id,
            kind: EventKind::Attack {
                target_id: target_a,
                damage: 600,
                attack_type: AttackType::Ranged,
            },
        });
        room.events.push(RoomEvent {
            object_id: tower_id,
            kind: EventKind::Heal { target_id: target_a, amount: 400, heal_type: HealType::Ranged },
        });

        let prev = serialize_room_objects(&room);
        let t_obj = &prev[&tower_id.to_string()];
        // H18: Tower uses `attack` & `heal` (not `rangedAttack` / `rangedHeal`)
        assert_eq!(t_obj["actionLog"]["attack"]["x"], 25);
        assert_eq!(t_obj["actionLog"]["attack"]["y"], 20);
        assert_eq!(t_obj["actionLog"]["heal"]["x"], 25);
        assert!(t_obj["actionLog"].get("rangedAttack").is_none());

        // H19: Empty lab hybrid store exposes both storeCapacity=5000 and storeCapacityResource.energy=2000
        let l_obj = &prev[&lab_id.to_string()];
        assert_eq!(l_obj["storeCapacity"], 5000);
        assert_eq!(l_obj["storeCapacityResource"]["energy"], 2000);

        // M31: KeeperLair omits hits/hitsMax/off, and H23: routes to roomMap2["k"]
        let k_obj = &prev[&lair_id.to_string()];
        assert!(k_obj.get("hits").is_none() && k_obj.get("off").is_none());
        let map2 = serialize_room_map2(&room);
        assert_eq!(map2["k"].as_array().map(Vec::len), Some(1));

        // M28: 2-level diff replaces `actionLog.attack` atomically (both x AND y) when only x changes
        room.events[0] = RoomEvent {
            object_id: tower_id,
            kind: EventKind::Attack {
                target_id: target_b,
                damage: 600,
                attack_type: AttackType::Ranged,
            },
        };
        let next = serialize_room_objects(&room);
        let diff = compute_object_diff(&prev, &next);
        let atk_patch = &diff[&tower_id.to_string()]["actionLog"]["attack"];
        assert_eq!(atk_patch["x"], 26);
        assert_eq!(atk_patch["y"], 20, "depth-2 actionLog.attack must be replaced atomically");

        // Badge HSL->RGB produces non-dark color
        let badge = default_user_badge(UserId(1));
        assert_ne!(badge["color1"].as_str(), Some("#000035"));
    }
}
