use overtick_sdk::{
    BodyPartType::{self, Carry, Move, Work},
    CreepView, Direction, Intent, Pos, RoomName, RoomView, SpawnAction, StructureData, TileTerrain,
    WorldView,
    constants::{MAX_CREEP_SIZE, body_cost},
};

use crate::{board::Board, jobs::Role};

/// The next creep, if the spawn is idle and there is energy for it.
pub fn plan(world: &WorldView<'_>, room: RoomView<'_>, board: &Board) -> Option<Intent> {
    // After the loss of a level some are off.
    let mut spawns = room.my_spawns().filter(|spawn| !spawn.off);
    let spawn = spawns.find(|s| matches!(s.data, StructureData::Spawn { spawning: None, .. }))?;
    let crew = Crew::of(room);
    let role = crew.missing(world, room, board)?;
    // With nobody to bring energy there is only what the spawn makes itself, up to 300.
    let budget = if crew.can_refill(room, board) {
        room.energy_capacity_available()
    } else {
        room.energy_available().max(300)
    };
    let body = body_for(role, budget);
    if body_cost(&body) > room.energy_available() {
        return None;
    }
    let name = role.creep_name(world.time());
    debug_assert_eq!(Role::of_name(&name), Some(role), "`Role::of_name` does not know {name}");
    let action = SpawnAction::SpawnCreep {
        name: name.into(),
        directions: None,
        energy_structures: None,
        body,
    };
    Some(Intent::Spawn { actor: spawn.id, action })
}

/// The creeps of the room, by role.
struct Crew<'a>(Vec<(Role, CreepView<'a>)>);

impl<'a> Crew<'a> {
    fn of(room: RoomView<'a>) -> Self {
        // One that dies soon is replaced now: making a creep takes 3 ticks a part.
        let stays = room.my_creeps().filter(|creep| creep.ticks_to_live().is_none_or(|t| t > 50));
        Self(stays.filter_map(|creep| Some((Role::of(creep)?, creep))).collect())
    }

    /// How many there are and how many WORK parts they have.
    fn count(&self, role: Role) -> (usize, u32) {
        let creeps = self.0.iter().filter(|(r, _)| *r == role).map(|(_, creep)| creep);
        creeps.fold((0, 0), |(n, work), creep| (n + 1, work + creep.active_parts(Work)))
    }

    fn can_refill(&self, room: RoomView<'_>, board: &Board) -> bool {
        let has = |role| self.count(role).0 > 0;
        let has_stock = board.storage.is_some_and(|storage| storage.amount > 0);
        (0..room.sources().len())
            .any(|i| has(Role::Hauler(i)) && (has_stock || has(Role::Miner(i))))
    }

    /// The role to fill next, the most urgent first.
    fn missing(&self, world: &WorldView<'_>, room: RoomView<'_>, board: &Board) -> Option<Role> {
        for (i, source) in room.sources().iter().enumerate() {
            let (miners, work) = self.count(Role::Miner(i));
            let (haulers, _) = self.count(Role::Hauler(i));
            let near = board.supplies.iter().filter(|supply| supply.pos.in_range_to(source.pos, 2));
            let waiting: u32 = near.map(|supply| supply.amount).sum();
            if miners == 0 {
                return Some(Role::Miner(i));
            }
            if haulers == 0 || (haulers < 3 && waiting > 1_000) {
                return Some(Role::Hauler(i));
            }
            // 5 WORK take all that a source gives.
            if work < 5 && miners < places_around(world, room.name, source.pos).min(3) {
                return Some(Role::Miner(i));
            }
        }
        let (workers, work) = self.count(Role::Worker);
        let has_energy = board.spare() as usize >= workers * 200;
        (workers == 0 || (has_energy && workers < 10 && work < 30)).then_some(Role::Worker)
    }
}

fn places_around(world: &WorldView<'_>, room: RoomName, pos: Pos) -> usize {
    let Some(terrain) = world.terrain(room) else { return 0 };
    let around = (1..=8).filter_map(Direction::from_u8).filter_map(|direction| pos.step(direction));
    around.filter(|&pos| terrain.get(pos) != TileTerrain::Wall).count()
}

fn body_for(role: Role, budget: u32) -> Vec<BodyPartType> {
    match role {
        Role::Miner(_) => {
            let work = (budget.saturating_sub(50) / Work.cost()).clamp(1, 5) as usize;
            let moves = if budget >= 650 { 3 } else { 1 };
            [vec![Work; work], vec![Move; moves]].concat()
        }
        Role::Hauler(_) => repeat(&[Carry, Move], budget.min(1_200)),
        Role::Worker => repeat(&[Work, Carry, Move], budget.min(1_600)),
    }
}

/// `unit` as often as `budget` pays for.
fn repeat(unit: &[BodyPartType], budget: u32) -> Vec<BodyPartType> {
    let times = (budget / body_cost(unit)).max(1) as usize;
    unit.repeat(times.min(MAX_CREEP_SIZE / unit.len()))
}
