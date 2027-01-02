//! The first spawn, on a server of your own.

use overtick_sdk::{Pos, Terrain, TileTerrain};
use serde_json::{Value, json};

use crate::{Result, api::Api};

/// How many free rooms to choose from.
const CANDIDATES: usize = 10;

/// The name of the bot's room, which it gets now if it has none.
pub fn room(api: &Api, username: &str) -> Result<String> {
    match api.get("/api/user/world-status")?["status"].as_str() {
        Some("empty") => {
            let candidates = (0..CANDIDATES).filter_map(|_| candidate(api).transpose());
            let candidates = candidates.collect::<Result<Vec<_>>>()?;
            let best = candidates.into_iter().min_by_key(|(cost, ..)| *cost);
            let (_, room, pos) = best.ok_or("the server has no free room")?;
            let spawn = json!({ "room": room, "x": pos.x(), "y": pos.y(), "name": "Spawn1" });
            api.post("/api/game/place-spawn", &spawn)?;
            println!("Placed a spawn in {room}.");
            Ok(room)
        }
        Some("lost") => Err(format!(
            "the bot has lost all its spawns. To start over, on the machine of the server: \
             overtick admin --db world.redb respawn {username}. Deploy again 3 minutes later"
        )
        .into()),
        _ => {
            let answer = api.get("/api/user/world-start-room")?;
            let room = answer["room"][0].as_str().ok_or("the server names no room")?;
            Ok(room.rsplit('/').next().unwrap_or(room).to_owned())
        }
    }
}

/// A random free room, the best place for a spawn in it, and how bad that is.
fn candidate(api: &Api) -> Result<Option<(u32, String, Pos)>> {
    let answer = api.get("/api/game/random-novice-room")?;
    let Some(room) = answer["room"].as_str() else { return Ok(None) };
    let terrain = api.get(&format!("/api/game/room-terrain?room={room}&encoded=1"))?;
    let terrain = terrain["terrain"][0]["terrain"].as_str().ok_or("no terrain")?;
    let terrain = Terrain::from_screeps_str(terrain).map_err(|error| format!("{error:?}"))?;
    let objects = api.get(&format!("/api/game/room-objects?room={room}"))?;
    let objects = objects["objects"].as_array().ok_or("no objects")?;
    let at = |kind: &str| -> Vec<Pos> {
        objects.iter().filter(|object| object["type"] == kind).filter_map(pos_of).collect()
    };
    let goals = [at("source"), at("controller")].concat();
    let places = (0..).map_while(Pos::from_index).filter(|&pos| fits(&terrain, &goals, pos));
    // Two sources and the controller: a room that has less comes last.
    let missing = 100 * 3_usize.saturating_sub(goals.len()) as u32;
    let costs = places.map(|pos| (missing + cost(&terrain, &goals, pos), pos));
    let best = costs.min_by_key(|(cost, _)| *cost);
    Ok(best.map(|(cost, pos)| (cost, room.to_owned(), pos)))
}

fn pos_of(object: &Value) -> Option<Pos> {
    let tile = |axis| object[axis].as_u64()?.try_into().ok();
    Pos::new(tile("x")?, tile("y")?)
}

fn fits(terrain: &Terrain, goals: &[Pos], pos: Pos) -> bool {
    let is_inside = |tile| (6..=43).contains(&tile);
    is_inside(pos.x())
        && is_inside(pos.y())
        && terrain.get(pos) != TileTerrain::Wall
        && goals.iter().all(|goal| !goal.in_range_to(pos, 2))
}

/// Near to everything, with room to build.
fn cost(terrain: &Terrain, goals: &[Pos], pos: Pos) -> u32 {
    let ways: u32 = goals.iter().map(|goal| u32::from(goal.range_to(pos))).sum();
    ways + terrain.walls().filter(|wall| wall.in_range_to(pos, 4)).count() as u32
}
