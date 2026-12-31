//! The page at `/`, where anyone can watch the world.

use std::collections::{BTreeMap, BTreeSet};

use axum::{Router, extract::State, response::Html, routing::get};
use overtick_engine::World;
use overtick_types::{
    AttackType, EventKind, RoomEvent, RoomState, Structure, StructureData, UserId,
};
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};

use crate::{
    diff::{format_user_id, serialize_room_map2},
    http::{Json, holder, insert_map_stat_user},
    runtime::ServerState,
};

pub(crate) fn mount_web_page_routes(router: Router<ServerState>) -> Router<ServerState> {
    router
        .route("/", get(page))
        .route("/api/world-map", get(api_world_map))
        .route("/api/world-things", get(api_world_things))
}

async fn page(State(state): State<ServerState>) -> Html<String> {
    let season = if state.config().enable_season12 {
        "<button data-mode=\"season\">Season</button>"
    } else {
        ""
    };
    Html(include_str!("web_page.html").replace("<!-- season -->", season))
}

/// The game's `map-stats` needs an account, and the names of the rooms.
async fn api_world_map(State(state): State<ServerState>) -> Json<Value> {
    let world = state.world();
    let mut users = Map::new();
    let rooms: Map = world
        .rooms
        .iter()
        .map(|(name, room)| (name.to_string(), summary(&state, &world, room, &mut users)))
        .collect();
    Json(json!({
        "ok": 1,
        "time": world.time,
        "tickMs": state.last_tick_duration_ms(),
        "rooms": rooms,
        "users": users,
    }))
}

/// What `roomMap2` has, of every room at once: most are too quiet to follow each.
async fn api_world_things(State(state): State<ServerState>) -> Json<Value> {
    let rooms: Map =
        state.world().rooms.iter().map(|(name, room)| (name.to_string(), things(room))).collect();
    Json(Value::from(rooms))
}

fn things(room: &RoomState) -> Value {
    let mut out = serialize_room_map2(room);
    if let Some(kinds) = out.as_object_mut() {
        kinds.retain(|_, places| places.as_array().is_some_and(|p| !p.is_empty()));
    }
    let is_node = |s: &&Structure| matches!(s.data, StructureData::TerminalNode { .. });
    let nodes: Vec<_> =
        room.structures.iter().filter(is_node).map(|s| json!([s.pos.x(), s.pos.y()])).collect();
    if !nodes.is_empty() {
        let _ = out.insert("t", nodes);
    }
    out
}

fn summary(state: &ServerState, world: &World, room: &RoomState, users: &mut Map) -> Value {
    let mut out = json!({});
    let mut named = |user: UserId| {
        insert_map_stat_user(state, world, user, users);
        format_user_id(user)
    };
    let holder = room.controller().and_then(holder);
    if let Some((user, level)) = holder {
        let _ = out.insert("user", named(user));
        let _ = out.insert("level", level);
    }
    // Keepers stay by their lairs.
    let guests: BTreeSet<_> = (room.creeps.iter().map(|c| c.owner))
        .chain(room.power_creeps.iter().map(|c| c.owner))
        .filter(|&user| user != UserId::SOURCE_KEEPER && holder.is_none_or(|(h, _)| h != user))
        .collect();
    if !guests.is_empty() {
        let guests: Vec<String> = guests.into_iter().map(&mut named).collect();
        let _ = out.insert("guests", guests);
    }
    let fighters = fighters(room);
    if !fighters.is_empty() {
        let fighters: Vec<String> = fighters.into_iter().map(named).collect();
        let _ = out.insert("fight", fighters);
    }
    out
}

/// The players who attacked one another in the last tick.
fn fighters(room: &RoomState) -> BTreeSet<UserId> {
    let attacks = |e: &RoomEvent| match e.kind {
        // Mostly of what a player left behind.
        EventKind::Attack { attack_type: AttackType::Dismantle, .. } => None,
        EventKind::Attack { target_id, .. } => Some((e.object_id, target_id)),
        _ => None,
    };
    let attacks: Vec<_> = room.events.iter().filter_map(attacks).collect();
    if attacks.is_empty() {
        return BTreeSet::new();
    }
    // A wall has no owner.
    let holder = room.controller().and_then(holder).map(|(user, _)| user);
    let structures = room.structures.iter().filter_map(|s| Some((s.id, s.owner.or(holder)?)));
    let creeps = room.creeps.iter().map(|c| (c.id, c.owner));
    let power_creeps = room.power_creeps.iter().map(|c| (c.id, c.owner));
    let killed = room.tombstones.iter().map(|t| (t.creep_id, t.creep_owner));
    let owners: BTreeMap<_, _> =
        structures.chain(creeps).chain(power_creeps).chain(killed).collect();
    attacks
        .iter()
        .filter_map(|(by, target)| Some([*owners.get(by)?, *owners.get(target)?]))
        .filter(|[by, target]| by != target && !by.is_npc() && !target.is_npc())
        .flatten()
        .collect()
}
