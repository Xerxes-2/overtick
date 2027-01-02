use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use overtick_sdk::{
    CostMatrix, CreepAction, CreepView, Goal, Intent, Pos, RoomDecision, RoomView, SearchOpts,
    StructureType, WorldPos, WorldView,
};

use crate::jobs::Job;

/// One step for each creep that is not yet where its job is.
///
/// Nobody takes a tile that somebody else goes to, and a creep that stands in the way changes
/// places with the one that comes, so that a narrow passage never jams.
pub fn plan(
    world: &WorldView<'_>,
    room: RoomView<'_>,
    jobs: &[(CreepView<'_>, Option<Job>)],
) -> Vec<Intent> {
    let costs = with_creeps(static_costs(room), room);
    let next_step = |from: Pos, (to, range): (Pos, u8), flee| {
        let goal = Goal { pos: WorldPos::new(room.name, to), range: u32::from(range) };
        let opts = SearchOpts { flee, ..walking() };
        let matrix = |_| RoomDecision::Matrix(Cow::Borrowed(&costs));
        Some(
            world
                .pathfind(WorldPos::new(room.name, from), &[goal], &opts, matrix)
                .path
                .first()?
                .pos,
        )
    };
    // Nothing solid can be built under a creep.
    let sites: Vec<_> = solid_sites(room).collect();
    let step_off = |from: Pos| sites.contains(&from).then(|| next_step(from, (from, 1), true))?;

    let mut moves = BTreeMap::new();
    let (mut walked, mut taken) = (BTreeSet::new(), BTreeSet::new());
    for (creep, job) in jobs.iter().filter(|(creep, _)| creep.fatigue == 0) {
        let next = match job.as_ref().and_then(|job| job.way(*creep)) {
            Some(way) => next_step(creep.pos(), way, false),
            None => step_off(creep.pos()),
        };
        let Some(next) = next.filter(|next| !taken.contains(next)) else { continue };
        let Some(direction) = creep.pos().direction_to(next) else { continue };
        let in_way = room.my_creeps().find(|other| other.pos() == next);
        if let Some(other) = in_way.filter(|other| !walked.contains(&other.id())) {
            if other.fatigue > 0 {
                continue;
            }
            // They change places. On its own turn the other may get a better step, which replaces
            // this one; but not to the tile that `creep` leaves, which is taken.
            moves.insert(other.id(), direction.opposite());
            taken.insert(creep.pos());
        }
        moves.insert(creep.id(), direction);
        walked.insert(creep.id());
        taken.insert(next);
    }
    let step = |(actor, direction)| Intent::Creep { actor, action: CreepAction::Move(direction) };
    moves.into_iter().map(step).collect()
}

pub fn walking() -> SearchOpts {
    SearchOpts { plain_cost: 2, swamp_cost: 10, max_rooms: 1, ..SearchOpts::default() }
}

/// What does not move: roads are cheap, and obstacles and the exits are closed.
pub fn static_costs(room: RoomView<'_>) -> CostMatrix {
    let mut costs = CostMatrix::new();
    for s in room.structures(StructureType::Road) {
        costs.set(s.pos, 1);
    }
    let edges = (0..).map_while(Pos::from_index).filter(|pos| pos.is_edge());
    let structures = room.state.structures.iter().filter(|s| s.structure_type().is_obstacle());
    let sources = room.sources().iter().map(|source| source.pos);
    let minerals = room.state.minerals.iter().map(|mineral| mineral.pos);
    let built = structures.map(|s| s.pos).chain(solid_sites(room));
    for pos in edges.chain(built).chain(sources).chain(minerals) {
        costs.set(pos, CostMatrix::IMPASSABLE);
    }
    costs
}

fn solid_sites(room: RoomView<'_>) -> impl Iterator<Item = Pos> {
    let sites = room.state.sites.iter().filter(|site| site.structure_type.is_obstacle());
    sites.map(|site| site.pos)
}

/// Changing places with a creep costs it a turn of work, so a short way around is better.
fn with_creeps(mut costs: CostMatrix, room: RoomView<'_>) -> CostMatrix {
    for creep in room.my_creeps().filter(|creep| !creep.spawning) {
        costs.set(creep.pos(), 50);
    }
    for creep in room.hostile_creeps() {
        costs.set(creep.pos(), CostMatrix::IMPASSABLE);
    }
    costs
}
