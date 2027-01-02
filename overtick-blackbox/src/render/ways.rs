//! Where a room lets a creep through and how long that takes, as text.

use std::{borrow::Cow, collections::BTreeMap};

use overtick_pathfinder::{CostMatrix, DistanceField, Goal, RoomDecision, SearchOpts, WorldPos};
use overtick_types::{Direction, Pos, RoomName, TILE_COUNT, Terrain, TileTerrain};

use super::ROOM;

struct Side {
    name: &'static str,
    axis: char,
    corner: (i32, i32),
    step: (i32, i32),
}

const SIDES: [Side; 4] = [
    Side { name: "top", axis: 'x', corner: (0, 0), step: (1, 0) },
    Side { name: "right", axis: 'y', corner: (ROOM - 1, 0), step: (0, 1) },
    Side { name: "bottom", axis: 'x', corner: (0, ROOM - 1), step: (1, 0) },
    Side { name: "left", axis: 'y', corner: (0, 0), step: (0, 1) },
];

struct Exit {
    /// The neighbour, with the tiles if these are not the whole exit.
    name: String,
    tiles: Vec<Pos>,
}

/// A room, with the ticks that a step takes a creep with a MOVE for each other part.
pub(super) struct Ground {
    room: RoomName,
    terrain: BTreeMap<RoomName, Terrain>,
    /// Where the terrain does not tell them.
    costs: CostMatrix,
}

impl Ground {
    pub(super) fn new(room: RoomName, terrain: &Terrain) -> Self {
        let mut costs = CostMatrix::new();
        let edge = (0..TILE_COUNT as u16).filter_map(Pos::from_index).filter(|at| at.is_edge());
        // The game takes the fatigue from a creep that steps on an exit.
        edge.filter(|at| terrain.get(*at) == TileTerrain::Swamp).for_each(|at| costs.set(at, 1));
        Self { room, terrain: BTreeMap::from([(room, terrain.clone())]), costs }
    }

    pub(super) fn pave(&mut self, at: Pos) {
        self.costs.set(at, 1);
    }

    pub(super) fn close(&mut self, at: Pos) {
        self.costs.set(at, CostMatrix::IMPASSABLE);
    }

    fn is_open(&self, at: Pos) -> bool {
        match self.costs.get(at) {
            0 => self.terrain[&self.room].get(at) != TileTerrain::Wall,
            cost => cost != CostMatrix::IMPASSABLE,
        }
    }

    fn exit(&self, side: &Side) -> Vec<(i32, Pos)> {
        let ((x, y), step) = (side.corner, side.step);
        let tile = |i: i32| Pos::new((x + i * step.0) as u8, (y + i * step.1) as u8);
        // A corner would be of two sides, but every official map has a wall there.
        let tiles = (1..ROOM - 1).filter_map(|i| Some((i, tile(i)?)));
        tiles.filter(|(_, at)| self.is_open(*at)).collect()
    }

    pub(super) fn exits(&self) -> String {
        let exits = SIDES.iter().filter_map(|side| {
            let tiles = runs(&self.exit(side));
            (!tiles.is_empty()).then(|| format!(" {} {} {tiles};", side.name, side.axis))
        });
        format!("exits:{}\n", exits.collect::<String>())
    }

    /// On foot one gets from each exit of a group to all others of it.
    fn groups(&self) -> Vec<Vec<Exit>> {
        let (areas, count) = self.areas();
        let groups = (1..=count).map(|area| {
            let exits = SIDES.iter().filter_map(|side| {
                let exit = self.exit(side);
                let mut here = exit.clone();
                here.retain(|(_, at)| self.inside(*at).any(|next| areas[next.index()] == area));
                let (next, _) = self.room.exit_transition(here.first()?.1)?;
                let name = if here.len() == exit.len() {
                    next.to_string()
                } else {
                    format!("{next}({} {})", side.axis, runs(&here))
                };
                Some(Exit { name, tiles: here.into_iter().map(|(_, at)| at).collect() })
            });
            exits.collect::<Vec<_>>()
        });
        groups.filter(|group| !group.is_empty()).collect()
    }

    pub(super) fn ways(&self) -> String {
        let name = |group: &Vec<Exit>| {
            group.iter().map(|exit| exit.name.as_str()).collect::<Vec<_>>().join(" ")
        };
        let groups: Vec<_> = self.groups().iter().map(name).collect();
        if groups.is_empty() { "none".to_owned() } else { groups.join(" | ") }
    }

    /// Empty if no two exits are joined.
    pub(super) fn ticks(&self) -> String {
        let mut legs = Vec::new();
        for group in self.groups() {
            let fields: Vec<_> = group.iter().map(|exit| self.ticks_to(&exit.tiles)).collect();
            let ticks = |from: &Exit, to: usize| {
                let from = from.tiles.iter().map(|at| WorldPos { room: self.room, pos: *at });
                from.filter_map(|at| fields[to].cost(at)).collect::<Vec<_>>()
            };
            for (i, from) in group.iter().enumerate() {
                for (j, to) in group.iter().enumerate().skip(i + 1) {
                    let (there, back) = (ticks(from, j), ticks(to, i));
                    let most = there.iter().chain(&back).max();
                    if let Some((least, most)) = there.iter().min().zip(most) {
                        legs.push(format!("{} to {} {least}-{most}", from.name, to.name));
                    }
                }
            }
        }
        legs.join("; ")
    }

    fn ticks_to(&self, goals: &[Pos]) -> DistanceField {
        let goal = |at: &Pos| Goal { pos: WorldPos { room: self.room, pos: *at }, range: 0 };
        // By default a plain costs 1 and a swamp 5, as many as the ticks.
        let opts = SearchOpts { max_rooms: 1, ..SearchOpts::default() };
        let goals: Vec<_> = goals.iter().map(goal).collect();
        let costs = |_| RoomDecision::Matrix(Cow::Borrowed(&self.costs));
        DistanceField::new(&goals, &opts, &self.terrain, costs)
    }

    /// The open tiles next to `at`, but no exits: a path ends on these.
    fn inside(&self, at: Pos) -> impl Iterator<Item = Pos> {
        let next = Direction::ALL.iter().filter_map(move |way| at.step(*way));
        next.filter(|next| !next.is_edge() && self.is_open(*next))
    }

    /// The number of its area for each tile but the exits, and how many there are; 0 is in none.
    fn areas(&self) -> (Vec<u16>, u16) {
        let (mut areas, mut count) = (vec![0; TILE_COUNT], 0);
        for start in (0..TILE_COUNT as u16).filter_map(Pos::from_index) {
            if start.is_edge() || !self.is_open(start) || areas[start.index()] != 0 {
                continue;
            }
            count += 1;
            areas[start.index()] = count;
            let mut reached = vec![start];
            while let Some(at) = reached.pop() {
                for next in self.inside(at) {
                    if areas[next.index()] == 0 {
                        areas[next.index()] = count;
                        reached.push(next);
                    }
                }
            }
        }
        (areas, count)
    }
}

fn runs(tiles: &[(i32, Pos)]) -> String {
    let runs = tiles.chunk_by(|a, b| a.0 + 1 == b.0);
    runs.map(|run| format!("{}-{}", run[0].0, run[run.len() - 1].0)).collect::<Vec<_>>().join(" ")
}
