//! Where a room lets a creep through, as text.

use overtick_types::{Direction, Pos, RoomName, TILE_COUNT};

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

/// The tiles of a room that a creep may stand on.
pub(super) struct Open(Vec<bool>);

impl Open {
    pub(super) fn new(is_open: impl Fn(Pos) -> bool) -> Self {
        Self((0..TILE_COUNT as u16).filter_map(Pos::from_index).map(is_open).collect())
    }

    pub(super) fn set(&mut self, at: Pos, is_open: bool) {
        self.0[at.index()] = is_open;
    }

    fn exit(&self, side: &Side) -> Vec<(i32, Pos)> {
        let ((x, y), step) = (side.corner, side.step);
        let tile = |i: i32| Pos::new((x + i * step.0) as u8, (y + i * step.1) as u8);
        // A corner would be of two sides, but every official map has a wall there.
        let tiles = (1..ROOM - 1).filter_map(|i| Some((i, tile(i)?)));
        tiles.filter(|(_, at)| self.0[at.index()]).collect()
    }

    pub(super) fn exits(&self) -> String {
        let exits = SIDES.iter().filter_map(|side| {
            let tiles = runs(&self.exit(side));
            (!tiles.is_empty()).then(|| format!(" {} {} {tiles};", side.name, side.axis))
        });
        format!("exits:{}\n", exits.collect::<String>())
    }

    /// The neighbours of `room` in groups: on foot one gets from each to all others of its group.
    pub(super) fn ways(&self, room: RoomName) -> String {
        let (areas, count) = self.areas();
        let groups = (1..=count).map(|area| {
            let neighbors = SIDES.iter().filter_map(|side| {
                let exit = self.exit(side);
                let mut here = exit.clone();
                here.retain(|(_, at)| areas[at.index()] == area);
                let (next, _) = room.exit_transition(here.first()?.1)?;
                let is_whole = here.len() == exit.len();
                let tiles = || format!("{next}({} {})", side.axis, runs(&here));
                Some(if is_whole { next.to_string() } else { tiles() })
            });
            neighbors.collect::<Vec<_>>().join(" ")
        });
        let groups: Vec<_> = groups.filter(|group| !group.is_empty()).collect();
        if groups.is_empty() { "none".to_owned() } else { groups.join(" | ") }
    }

    /// The number of its area for each tile, and how many there are; 0 is in none.
    fn areas(&self) -> (Vec<u16>, u16) {
        let (mut areas, mut count) = (vec![0; TILE_COUNT], 0);
        for start in (0..TILE_COUNT as u16).filter_map(Pos::from_index) {
            if start.is_edge() || !self.0[start.index()] || areas[start.index()] != 0 {
                continue;
            }
            count += 1;
            areas[start.index()] = count;
            let mut reached = vec![start];
            while let Some(at) = reached.pop() {
                for next in Direction::ALL.iter().filter_map(|way| at.step(*way)) {
                    // Nobody walks along an edge: the next tick begins in the other room.
                    let is_way = self.0[next.index()] && !(at.is_edge() && next.is_edge());
                    if is_way && areas[next.index()] == 0 {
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
