//! What there is to draw, whatever the input: the game's own objects of one room on one tick.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use overtick_engine::{event_action_log_key, parse_user_id};
use overtick_types::{
    AttackType, EventKind, Pos, RoomEvent, RoomName, StructureType, Terrain, UserId,
};
use serde_json::{Value, json};

use super::{ACTIONS, ROOM, RenderOptions, msg};
use crate::{
    BlackboxError,
    export::{Export, ExportOptions, export_parquet},
    store::read_terrain,
};

/// Enough ticks to tell a march from a step aside.
const TRAIL: usize = 5;
const OURS: &str = "#4fc3f7";
const FOES: [&str; 5] = ["#ff7043", "#ec407a", "#ab47bc", "#d4e157", "#26a69a"];
const NPC: &str = "#ffca28";
const NOBODY: &str = "#9e9e9e";
const UNKNOWN_OBSTACLE: &str = "unknown obstacle";

#[derive(Debug, Default)]
pub(super) struct Players {
    me: Option<String>,
    names: BTreeMap<String, String>,
    colors: BTreeMap<String, String>,
}

impl Players {
    pub(super) fn read(input: &Value, me: Option<&String>) -> Self {
        let names = input["users"].as_object().into_iter().flatten().filter_map(|(id, user)| {
            let name = user.as_str().or_else(|| user["username"].as_str())?;
            Some((id.clone(), name.to_owned()))
        });
        let me = me.cloned().or_else(|| Some(input["userId"].as_str()?.to_owned()));
        Self { me, names: names.collect(), colors: BTreeMap::new() }
    }

    pub(super) fn give_colors<'a>(&mut self, objects: impl Iterator<Item = &'a Value>) {
        let mut foes = 0;
        let users = objects.flat_map(|o| [&o["user"], &o["reservation"]["user"]]);
        for id in users.filter_map(Value::as_str).collect::<BTreeSet<_>>() {
            let color = if parse_user_id(id).is_some_and(UserId::is_npc) {
                NPC.to_owned()
            } else if self.is_me(id) {
                OURS.to_owned()
            } else {
                foes += 1;
                // The golden angle keeps any number of hues apart.
                let hue = || format!("hsl({}, 75%, 65%)", foes * 137 % 360);
                FOES.get(foes - 1).map_or_else(hue, |color| (*color).to_owned())
            };
            self.colors.insert(id.to_owned(), color);
        }
    }

    fn is_me(&self, id: &str) -> bool {
        self.me.as_deref().is_some_and(|me| me == id || me == self.name(id))
    }

    pub(super) fn owns(&self, object: &Value) -> bool {
        object["user"].as_str().is_some_and(|id| self.is_me(id))
    }

    /// A foe's construction site blocks nobody: a step on it crushes it.
    pub(super) fn are_blocked_by(&self, object: &Value) -> bool {
        let kind = |name: &Value| name.as_str().and_then(|name| name.parse().ok());
        match kind(&object["type"]) {
            Some(StructureType::Rampart) => !self.owns(object) && object["isPublic"] != true,
            Some(kind) => kind.is_obstacle(),
            None if kind_of(object) == "constructionSite" => {
                let will_block =
                    kind(&object["structureType"]).is_some_and(StructureType::is_obstacle);
                self.owns(object) && will_block
            }
            None => matches!(kind_of(object), "source" | "mineral" | "deposit" | UNKNOWN_OBSTACLE),
        }
    }

    fn name<'a>(&'a self, id: &'a str) -> &'a str {
        let npc = parse_user_id(id).and_then(UserId::npc_username);
        npc.or_else(|| self.names.get(id).map(String::as_str)).unwrap_or(id)
    }

    pub(super) fn owner<'a>(&'a self, object: &'a Value) -> &'a str {
        object["user"].as_str().map_or("-", |id| self.name(id))
    }

    pub(super) fn color(&self, object: &Value) -> &str {
        object["user"].as_str().and_then(|id| self.colors.get(id)).map_or(NOBODY, String::as_str)
    }

    pub(super) fn legend(&self) -> String {
        let line = |(id, color): (&String, &String)| {
            let ours = if self.is_me(id) { " (ours)" } else { "" };
            format!("{color} {}{ours}\n", self.name(id))
        };
        let mut out: String = self.colors.iter().map(line).collect();
        if !self.colors.keys().any(|id| self.is_me(id)) {
            out.push_str(&match &self.me {
                None => "nobody said who we are (--me), so our own are drawn as foes\n".to_owned(),
                Some(me) if self.names.is_empty() => {
                    format!("nothing here is of {me}; this input knows users only by id\n")
                }
                Some(me) => format!("nothing here is of {}\n", self.name(me)),
            });
        }
        out
    }
}

#[derive(Debug, Default)]
pub(super) struct Scene {
    pub tick: Option<u32>,
    /// `Game.time` of a bot that sees this.
    pub now: Option<u32>,
    pub players: Players,
    pub terrain: Option<Terrain>,
    pub objects: Vec<Value>,
    /// Where each creep stood on the ticks before, without a gap, the newest first.
    pub trails: BTreeMap<String, Vec<(i32, i32)>>,
    /// The tick before, or nothing if the input does not hold it.
    pub before: Vec<Value>,
    /// What a recording tells of the actions on the tick before.
    pub recorded: String,
}

impl Scene {
    pub(super) fn load(input: &Path, opts: &RenderOptions) -> Result<Self, BlackboxError> {
        let json = if is_recording(input) { None } else { Some(read_json(input)?) };
        let scene_at = |tick| {
            let opts = RenderOptions { tick, ..opts.clone() };
            match &json {
                Some(json) => json_scene(json, &opts),
                None => recorded_scene(input, &opts),
            }
        };
        let mut scene = scene_at(opts.tick)?;
        let has_past = json.as_ref().is_none_or(|json| json["ticks"].is_object());
        for back in (1..=TRAIL).filter(|_| has_past) {
            let Some(before) = opts.tick.and_then(|t| t.checked_sub(back as u32)) else { break };
            let Ok(earlier) = scene_at(Some(before)) else { break };
            scene.add_past(back, earlier.objects);
        }
        settle_actions(&mut scene.objects, &scene.before);
        scene.players.give_colors(scene.objects.iter());
        if scene.terrain.is_none() {
            scene.terrain =
                opts.terrain_dir.as_deref().and_then(|dir| read_terrain(dir, opts.room));
        }
        Ok(scene)
    }

    fn add_past(&mut self, back: usize, objects: Vec<Value>) {
        for creep in objects.iter().filter(|o| is_creep(o)) {
            if let Some((id, at)) = creep["_id"].as_str().zip(place(creep)) {
                let trail = self.trails.entry(id.to_owned()).or_default();
                if trail.len() + 1 == back {
                    trail.push(at);
                }
            }
        }
        if back == 1 {
            self.before = objects;
        }
    }

    pub(super) fn trail(&self, creep: &Value) -> &[(i32, i32)] {
        creep["_id"].as_str().and_then(|id| self.trails.get(id)).map_or(&[], Vec::as_slice)
    }

    /// A history chunk still holds a creep on the tick it dies.
    pub(super) fn is_dead(&self, creep: &Value) -> bool {
        let is_old = |now| (1..=u64::from(now)).contains(&number(creep, "ageTime"));
        creep["hits"].as_f64().is_some_and(|hits| hits <= 0.0) || self.now.is_some_and(is_old)
    }

    /// The game leaves `interRoom` on a creep that it did not let into the next room.
    pub(super) fn next_room<'b>(&self, creep: &'b Value) -> Option<&'b str> {
        let at = place(creep)?;
        let is_edge = [at.0, at.1].iter().any(|n| [0, ROOM - 1].contains(n));
        let is_portal = |o: &Value| kind_of(o) == "portal" && place(o) == Some(at);
        let can_leave = is_edge || self.objects.iter().any(is_portal);
        creep["interRoom"]["room"].as_str().filter(|_| can_leave && !self.is_dead(creep))
    }

    /// How long it is until `end`, or nothing if that has passed.
    pub(super) fn wait(&self, end: u64) -> Option<String> {
        match self.now.map(u64::from) {
            _ if end == 0 => None,
            None => Some(format!("until t{end}")),
            Some(now) => Some(format!("for {}", end.checked_sub(now).filter(|left| *left > 0)?)),
        }
    }
}

pub(super) fn is_recording(input: &Path) -> bool {
    input.is_dir() || input.extension().is_some_and(|e| e == "parquet")
}

/// Players choose names: no name may start a line of the text or break the svg.
fn clean(value: &mut Value) {
    match value {
        Value::String(text) => {
            let is_bad = |c: char| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}');
            if text.contains(is_bad) {
                *text = text.replace(is_bad, " ");
            }
        }
        Value::Array(items) => items.iter_mut().for_each(clean),
        Value::Object(fields) => fields.values_mut().for_each(clean),
        _ => {}
    }
}

/// Without control characters in its strings.
pub fn read_json(input: &Path) -> Result<Value, BlackboxError> {
    let mut json = serde_json::from_slice(&std::fs::read(input)?)?;
    clean(&mut json);
    Ok(json)
}

fn export(
    input: &Path,
    opts: &RenderOptions,
    rooms: Vec<RoomName>,
) -> Result<Export, BlackboxError> {
    let tick = opts.tick.ok_or_else(|| msg("a recording needs --tick"))?;
    let terrain_dir = opts.terrain_dir.clone();
    let mut export = export_parquet(input, &ExportOptions { tick, rooms, terrain_dir })?;
    clean(&mut export.world);
    for (room, tiles) in &export.unknown_obstacles {
        let rooms = export.world["rooms"].as_array_mut().into_iter().flatten();
        let objects = rooms.filter(|o| o["name"] == room.to_string().as_str());
        for objects in objects.filter_map(|o| o["objects"].as_array_mut()) {
            let object = |at: &Pos| json!({ "type": UNKNOWN_OBSTACLE, "x": at.x(), "y": at.y() });
            objects.extend(tiles.iter().map(object));
        }
    }
    Ok(export)
}

/// The rooms that the bot saw.
pub(super) fn recorded_world(input: &Path, opts: &RenderOptions) -> Result<Value, BlackboxError> {
    Ok(export(input, opts, vec![])?.world)
}

fn recorded_scene(input: &Path, opts: &RenderOptions) -> Result<Scene, BlackboxError> {
    let export = export(input, opts, vec![opts.room])?;
    let mut scene = json_scene(&export.world, opts)?;
    let events: Vec<_> = export.events.into_iter().flat_map(|(_, events)| events).collect();
    scene.recorded = log_events(&mut scene.objects, &events);
    Ok(scene)
}

/// A bot sees no `actionLog`, only the events of the tick before, and it records those it asked
/// for: returns which these are.
fn log_events(objects: &mut [Value], events: &[RoomEvent]) -> String {
    let controller = objects.iter().find(|o| kind_of(o) == "controller");
    let controller = controller.and_then(|o| o["_id"].as_str()).unwrap_or_default().to_owned();
    let (mut kinds, mut of_the_gone) = (BTreeSet::<&str>::new(), 0);
    for event in events {
        kinds.extend(EventKind::SCREEPS_NAMES.get(usize::from(event.kind.event_id()) - 1));
        let actor = event.object_id.to_string();
        let Some(object) = objects.iter_mut().find(|o| o["_id"] == actor.as_str()) else {
            of_the_gone += usize::from(!matches!(event.kind, EventKind::ObjectDestroyed { .. }));
            continue;
        };
        let key = match &event.kind {
            // Events tell more than the official log does.
            EventKind::Attack { attack_type: AttackType::Dismantle, .. } => Some("dismantle"),
            EventKind::Attack { attack_type: AttackType::HitBack, .. } => Some("hitBack"),
            EventKind::Transfer { .. } => Some("transfer"),
            kind => event_action_log_key(kind, kind_of(object)),
        };
        if let Some(key) = key {
            let target = target_of(&event.kind, &actor, &controller);
            object["actionLog"][key] = json!({ "id": target });
        }
    }
    let kinds: Vec<_> = kinds.into_iter().collect();
    let kinds = if kinds.is_empty() { "none".to_owned() } else { kinds.join(", ") };
    format!("events that the bot recorded here: {kinds}; {of_the_gone} by what is gone since\n")
}

fn target_of(kind: &EventKind, actor: &str, controller: &str) -> String {
    match kind {
        EventKind::Attack { target_id, .. }
        | EventKind::Heal { target_id, .. }
        | EventKind::Repair { target_id, .. }
        | EventKind::Build { target_id, .. }
        | EventKind::Harvest { target_id, .. }
        | EventKind::Transfer { target_id, .. }
        | EventKind::Power { target_id: Some(target_id), .. } => target_id.to_string(),
        EventKind::Power { .. } => actor.to_owned(),
        _ => controller.to_owned(),
    }
}

/// The game logs the tile where a target stood, and then the target moves: names the target, and
/// aims at where it stands now.
fn settle_actions(objects: &mut [Value], before: &[Value]) {
    let places = |objects: &[Value]| -> BTreeMap<String, (i32, i32)> {
        objects.iter().filter_map(|o| Some((o["_id"].as_str()?.to_owned(), place(o)?))).collect()
    };
    let (now, then) = (places(objects), places(before));
    let attackers: BTreeMap<String, (i32, i32)> = objects
        .iter()
        .filter_map(|o| Some((o["_id"].as_str()?.to_owned(), place(&o["actionLog"]["attacked"])?)))
        .collect();
    for object in objects {
        let from = object["_id"].as_str().and_then(|id| then.get(id)).copied();
        for (key, _) in ACTIONS {
            let target = &object["actionLog"][key];
            let guess = place(target).and_then(|at| creep_at(before, key, at));
            let is_hit = |id| from.is_some() && attackers.get(id).copied() == from;
            let id = match (target["id"].as_str(), guess) {
                (Some(id), _) => id,
                (None, Some((id, is_sure))) if is_sure || is_hit(id) => id,
                (None, Some((id, _))) => {
                    object["actionLog"][key]["maybe"] = id.into();
                    continue;
                }
                (None, None) => continue,
            };
            let Some((x, y)) = now.get(id).or_else(|| then.get(id)) else { continue };
            let settled = json!({ "x": x, "y": y, "id": id, "gone": !now.contains_key(id) });
            object["actionLog"][key] = settled;
        }
    }
}

/// The creep that an action on this tile may have hit, and whether it is sure: a blow may also have
/// been for what shares the tile, and under a rampart no blow hits a creep.
fn creep_at<'a>(before: &'a [Value], key: &str, at: (i32, i32)) -> Option<(&'a str, bool)> {
    let mut here = before.iter().filter(|o| place(o) == Some(at) && !is_spawning(o));
    let (creeps, others): (Vec<_>, Vec<_>) = here.by_ref().partition(|o| is_creep(o));
    let id = creeps.first()?["_id"].as_str()?;
    let is_covered = others.iter().any(|o| kind_of(o) == "rampart");
    match key {
        "heal" | "rangedHeal" => Some((id, true)),
        "attack" | "rangedAttack" if !is_covered => {
            Some((id, !others.iter().any(|o| o["hits"].is_number())))
        }
        _ => None,
    }
}

/// A room-objects answer does not say its tick, a world file does.
pub(super) fn tick_of(input: &Value, asked: Option<u32>) -> Result<Option<u32>, BlackboxError> {
    let held = input["time"].as_u64().map(|time| time as u32);
    match (held, asked) {
        (Some(held), Some(asked)) if held != asked => {
            Err(msg(format!("t{asked} is not in this file of t{held}")))
        }
        _ => Ok(held.or(asked)),
    }
}

pub(super) fn terrain_in(room: &Value) -> Result<Option<Terrain>, BlackboxError> {
    let terrain = room["terrain"].as_str().map(Terrain::from_screeps_str).transpose();
    terrain.map_err(|e| msg(format!("terrain: {e}")))
}

pub(super) fn json_scene(input: &Value, opts: &RenderOptions) -> Result<Scene, BlackboxError> {
    let players = Players::read(input, opts.me.as_ref());
    if let Some(ticks) = input["ticks"].as_object() {
        let tick = opts.tick.ok_or_else(|| msg("a history chunk needs --tick"))?;
        if input["room"].as_str().is_some_and(|room| room != opts.room.to_string()) {
            return Err(msg(format!("this history is of {}", input["room"])));
        }
        return Ok(Scene {
            tick: opts.tick,
            // Officially a chunk holds what each tick left behind.
            now: tick.checked_add(1),
            players,
            objects: history_objects(ticks, tick)?,
            ..Scene::default()
        });
    }
    let name = opts.room.to_string();
    let room = match input["rooms"].as_array() {
        Some(rooms) => rooms
            .iter()
            .find(|room| room["name"] == name.as_str())
            .ok_or_else(|| msg(format!("{name} is not in this world")))?,
        None => input,
    };
    let objects = match &room["objects"] {
        Value::Array(objects) => objects.clone(),
        Value::Object(by_id) => by_id.values().cloned().collect(),
        _ => return Err(msg("no room objects in this file")),
    };
    let tick = tick_of(input, opts.tick)?;
    let terrain = terrain_in(room)?;
    Ok(Scene { tick, now: tick, players, terrain, objects, ..Scene::default() })
}

/// The first tick of a chunk is whole, the others hold what changed.
fn history_objects(
    ticks: &serde_json::Map<String, Value>,
    wanted: u32,
) -> Result<Vec<Value>, BlackboxError> {
    let by_tick: BTreeMap<u32, &Value> =
        ticks.iter().filter_map(|(t, v)| Some((t.parse().ok()?, v))).collect();
    let (first, last) = by_tick
        .first_key_value()
        .zip(by_tick.last_key_value())
        .map(|((first, _), (last, _))| (*first, *last))
        .ok_or_else(|| msg("an empty history chunk"))?;
    if !(first..=last).contains(&wanted) {
        return Err(msg(format!("t{wanted} is not in this chunk of t{first} to t{last}")));
    }
    if by_tick.get(&wanted).is_none_or(|changes| changes.is_null()) {
        return Err(msg(format!("this chunk holds nothing of t{wanted}: the room was idle")));
    }
    let mut objects = json!({});
    for changes in by_tick.range(..=wanted).map(|(_, changes)| changes) {
        for (id, change) in changes.as_object().into_iter().flatten() {
            match change {
                Value::Null => drop(objects.as_object_mut().and_then(|all| all.remove(id))),
                _ => merge(&mut objects[id], change),
            }
        }
    }
    Ok(objects.as_object().into_iter().flat_map(|all| all.values().cloned()).collect())
}

fn merge(old: &mut Value, change: &Value) {
    match (old, change) {
        (Value::Object(old), Value::Object(change)) => {
            for (key, value) in change {
                merge(old.entry(key).or_insert(Value::Null), value);
            }
        }
        // A wounded body comes as the parts that changed, by index.
        (Value::Array(old), Value::Object(change)) => {
            for (index, value) in change {
                if let Some(part) = index.parse().ok().and_then(|i: usize| old.get_mut(i)) {
                    merge(part, value);
                }
            }
        }
        (old, change) => *old = change.clone(),
    }
}

pub(super) fn kind_of(object: &Value) -> &str {
    object["type"].as_str().unwrap_or_default()
}

pub(super) fn number(object: &Value, key: &str) -> u64 {
    object[key].as_f64().unwrap_or_default() as u64
}

pub(super) fn place(object: &Value) -> Option<(i32, i32)> {
    Some((object["x"].as_i64()? as i32, object["y"].as_i64()? as i32))
}

pub(super) fn is_spawning(object: &Value) -> bool {
    object["spawning"].as_bool().unwrap_or(false) && kind_of(object) == "creep"
}

pub(super) fn is_creep(object: &Value) -> bool {
    matches!(kind_of(object), "creep" | "powerCreep")
}
