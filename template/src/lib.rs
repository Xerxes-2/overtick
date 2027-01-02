//! A bot that runs one room: miners dig at the sources, haulers bring the energy to the spawn,
//! and workers build, repair and upgrade with what is left.
//!
//! A tick is data going one way. Every step reads the world and returns plain values, and only
//! [`StarterBot::tick`] sends anything:
//!
//! 1. [`board`] lists the energy there is and the places that want some;
//! 2. [`jobs`] gives each creep a [`jobs::Job`], and crosses off what it takes;
//! 3. [`movement`] finds one step for each creep that is not there yet, for all at once;
//! 4. [`spawning`], [`construction`] and [`defense`] add what the structures do.

mod board;
mod construction;
mod defense;
mod jobs;
mod movement;
mod spawning;

use std::collections::BTreeSet;

use overtick_sdk::{Intent, ObjId, RoomView, ScreepsBot, TickOut, WorldView, export_bot};

use crate::board::Board;

#[derive(Debug, Default)]
pub struct StarterBot {
    /// The creeps that are spending their energy; the others are fetching some. The server throws
    /// it away now and then, and always after an upload: then they decide again.
    spending: BTreeSet<ObjId>,
}

impl ScreepsBot for StarterBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
        let now = world.time();
        if world.is_cold_start() {
            out.log(&format!("{now}: started"));
        }
        self.spending = jobs::spending(world, &self.spending);
        for room in world.rooms().filter(|room| room.my_spawns().next().is_some()) {
            for intent in plan(world, room, &self.spending) {
                if let Err(error) = out.try_submit(room.name, intent.clone()) {
                    out.log(&format!("{now} {}: {error:?} for {intent:?}", room.name));
                }
            }
        }
    }
}

fn plan(world: &WorldView<'_>, room: RoomView<'_>, spending: &BTreeSet<ObjId>) -> Vec<Intent> {
    let board = Board::of(room);
    let mut intents = defense::plan(world, room);
    intents.extend(spawning::plan(world, room, &board));
    intents.extend(construction::plan(world, room));
    let jobs = jobs::assign(world, room, board, spending);
    intents.extend(jobs.iter().filter_map(|(creep, job)| job.as_ref()?.intent(*creep)));
    intents.extend(movement::plan(world, room, &jobs));
    intents
}

export_bot!(StarterBot);

#[cfg(test)]
mod tests {
    use overtick_engine::{WorldSnapshot, load_screeps_world_str};
    use overtick_sdk::{NativeReadBackend, SpawnAction};

    use super::*;

    /// A plan is values, so it can be looked at without playing it.
    #[test]
    fn a_new_room_starts_with_a_miner() {
        let saved = load_screeps_world_str(include_str!("../tests/room.json")).unwrap();
        let snapshot = WorldSnapshot::for_user(&saved.world, saved.user_ids["me"]);
        let backend = NativeReadBackend::new(&snapshot);
        let world = WorldView::new(&backend);
        let plan = plan(&world, world.rooms().next().unwrap(), &BTreeSet::new());
        let is_miner = |intent: &Intent| {
            matches!(intent, Intent::Spawn { action: SpawnAction::SpawnCreep { name, .. }, .. }
                if name.starts_with("miner-"))
        };
        assert!(plan.len() == 1 && is_miner(&plan[0]), "{plan:?}");
    }
}
