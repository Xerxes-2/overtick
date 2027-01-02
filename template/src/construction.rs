use std::{borrow::Cow, collections::BTreeSet};

use overtick_sdk::{
    Goal, Intent, Pos, RoomAction, RoomDecision, RoomView, SearchOpts, StructureData,
    StructureType, WorldPos, WorldView, pathfinder::DistanceField,
    rules::can_place_construction_site,
};

use crate::{
    jobs,
    movement::{static_costs, walking},
};

/// How far from the spawn to build, in steps.
const MAX_STEPS: u32 = 20;

/// What to build around the spawn, the most urgent first.
const BASE: [StructureType; 4] =
    [StructureType::Extension, StructureType::Tower, StructureType::Storage, StructureType::Spawn];

/// The next construction sites, once the last ones are built.
pub fn plan(world: &WorldView<'_>, room: RoomView<'_>) -> Vec<Intent> {
    let sites = if world.time().is_multiple_of(10) && room.state.sites.is_empty() {
        next_sites(world, room).unwrap_or_default()
    } else {
        Vec::new()
    };
    let create = |(structure_type, pos)| {
        Intent::Room(RoomAction::CreateConstructionSite { pos, structure_type, name: None })
    };
    sites.into_iter().map(create).collect()
}

fn next_sites(world: &WorldView<'_>, room: RoomView<'_>) -> Option<Vec<(StructureType, Pos)>> {
    let (spawn, controller) = (room.my_spawns().next()?, room.controller()?);
    let StructureData::Controller { level: level @ 2.., .. } = controller.data else { return None };
    let layout = Layout::of(world, room, spawn.pos, controller.pos);
    let fits = |kind, pos| can_place_construction_site(room.state, world.user_id(), pos, kind);
    for kind in BASE {
        let allowed = usize::from(world.rules().controller_structures(kind, level));
        let missing = allowed.saturating_sub(room.my_structures(kind).count());
        let tiles = layout.base.iter().filter(|&&pos| fits(kind, pos)).take(missing);
        let sites: Vec<_> = tiles.map(|&pos| (kind, pos)).collect();
        if !sites.is_empty() {
            return Some(sites);
        }
    }
    let containers = layout.mines.iter().map(|&pos| (StructureType::Container, pos));
    let roads = layout.roads.iter().map(|&pos| (StructureType::Road, pos));
    Some(containers.chain(roads).filter(|&(kind, pos)| fits(kind, pos)).collect())
}

struct Layout {
    /// Where a container goes, at the end of the road to each source that has none.
    mines: Vec<Pos>,
    /// The ways from the spawn to the sources and the controller, kept free of the base.
    roads: BTreeSet<Pos>,
    /// Every second tile around the spawn, as on a chessboard, so that creeps get everywhere.
    base: Vec<Pos>,
}

impl Layout {
    fn of(world: &WorldView<'_>, room: RoomView<'_>, spawn: Pos, controller: Pos) -> Self {
        let costs = static_costs(room);
        let opts = SearchOpts { swamp_cost: 3, ..walking() };
        let at = |pos| WorldPos::new(room.name, pos);
        let callback = |_| RoomDecision::Matrix(Cow::Borrowed(&costs));
        let way = |to, range| {
            let goal = Goal { pos: at(to), range };
            let found = world.pathfind(at(spawn), &[goal], &opts, callback);
            found.path.into_iter().map(|step| step.pos).collect::<Vec<_>>()
        };
        let ways: Vec<_> = room.sources().iter().map(|source| way(source.pos, 1)).collect();
        let dug = jobs::mines(room);
        let bare = ways.iter().zip(dug).filter(|(_, container)| container.is_none());
        let mines = bare.filter_map(|(way, _)| way.last().copied()).collect();
        let roads: BTreeSet<_> = ways.concat().into_iter().chain(way(controller, 3)).collect();

        let steps = SearchOpts { plain_cost: 1, swamp_cost: 1, ..opts };
        let steps =
            DistanceField::new(&[Goal { pos: at(spawn), range: 1 }], &steps, world, callback);
        let mut base: Vec<_> = (0..)
            .map_while(Pos::from_index)
            .filter(|pos| (pos.x() + pos.y()) % 2 == (spawn.x() + spawn.y()) % 2)
            .filter(|pos| !roads.contains(pos) && !pos.in_range_to(controller, 3))
            .filter(|pos| room.sources().iter().all(|source| !pos.in_range_to(source.pos, 2)))
            .filter_map(|pos| Some((steps.cost(at(pos)).filter(|&n| n <= MAX_STEPS)?, pos)))
            .collect();
        base.sort_unstable();
        Self { mines, roads, base: base.into_iter().map(|(_, pos)| pos).collect() }
    }
}
