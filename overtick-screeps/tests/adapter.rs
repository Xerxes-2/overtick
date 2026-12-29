#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{borrow::Cow, collections::BTreeMap};

use overtick_pathfinder::{CostMatrix, Goal, RoomDecision, SearchOpts, WorldPos};
use overtick_screeps::{
    convert,
    pathfinder::{DistanceField, MultiRoomCostResult, PathFinder, SearchGoal, SearchOptions},
};
use overtick_types::{Pos, RoomName, Terrain, TileTerrain};
use screeps::{LocalCostMatrix, Position, RoomCoordinate, RoomXY};

fn screeps_pos(room: &str, x: u8, y: u8) -> Position {
    let c = |v| RoomCoordinate::new(v).unwrap();
    Position::new(c(x), c(y), screeps::RoomName::new(room).unwrap())
}

fn ours(room: &str, x: u8, y: u8) -> WorldPos {
    WorldPos::new(room.parse::<RoomName>().unwrap(), Pos::new(x, y).unwrap())
}

#[test]
fn positions_keep_their_room_across_both_world_axes() {
    for room in ["W0N0", "E0N0", "W0S0", "E0S0", "W127N127", "E127S127", "W12S3"] {
        let p = screeps_pos(room, 7, 41);
        assert_eq!(convert::world_pos(p), Some(ours(room, 7, 41)), "{room}");
        assert_eq!(convert::position(ours(room, 7, 41)), Some(p), "{room}");
    }
    let past_edge = RoomName::from_coords(128, 0);
    assert_eq!(convert::screeps_room_name(past_edge), None);
}

#[test]
fn cost_matrix_keeps_each_tile() {
    let mut local = LocalCostMatrix::new();
    local.set(RoomXY::checked_new(3, 7).unwrap(), 9);
    local.set(RoomXY::checked_new(49, 0).unwrap(), 255);
    let m = convert::cost_matrix(&local);
    assert_eq!(m.get(Pos::new(3, 7).unwrap()), 9);
    assert_eq!(m.get(Pos::new(7, 3).unwrap()), 0);
    assert_eq!(m.get(Pos::new(49, 0).unwrap()), 255);
    assert_eq!(m.raw().iter().filter(|&&c| c != 0).count(), 2);
    assert_eq!(convert::local_cost_matrix(&m), local);
}

const ROOMS: [&str; 4] = ["W0N0", "E0N0", "W0S0", "E0S0"];

/// `ROOMS` in a ring of wall rooms: a search reaching a room with no terrain throws.
fn world() -> BTreeMap<RoomName, Terrain> {
    let mut world: BTreeMap<RoomName, Terrain> = (-2..2)
        .flat_map(|wx| (-2..2).map(move |wy| RoomName::from_coords(wx, wy)))
        .map(|r| (r, Terrain::from_tiles(&[1; 2500])))
        .collect();
    world.extend(ROOMS.iter().enumerate().map(|(i, room)| {
        let mut t = Terrain::plain();
        for k in 0..2500u16 {
            let h = u32::from(k).wrapping_mul(2_654_435_761).rotate_left(i as u32 * 7 + 3);
            let tile = match h % 9 {
                0 | 1 => TileTerrain::Wall,
                2 => TileTerrain::Swamp,
                _ => continue,
            };
            t.set(Pos::from_index(k).unwrap(), tile);
        }
        (room.parse().unwrap(), t)
    }));
    world
}

/// A wall of 255 down column 25 of W0N0 but for one gap, set through each API's own coordinates.
const GAP_Y: u8 = 31;

#[test]
fn search_matches_the_core_with_the_same_options_and_matrix() {
    let terrains = world();
    let mut local = LocalCostMatrix::new();
    let mut core_matrix = CostMatrix::new();
    for y in (0..50).filter(|&y| y != GAP_Y) {
        local.set(RoomXY::checked_new(25, y).unwrap(), 255);
        core_matrix.set(Pos::new(25, y).unwrap(), 255);
    }
    let blocked = screeps::RoomName::new("W0S0").unwrap();
    let w0n0 = screeps::RoomName::new("W0N0").unwrap();

    let goals = [(screeps_pos("E0S0", 30, 20), 1), (screeps_pos("E0N0", 10, 45), 0)];
    let options = SearchOptions::new(|room| {
        if room == blocked {
            MultiRoomCostResult::Impassable
        } else if room == w0n0 {
            (&local).into()
        } else {
            MultiRoomCostResult::Default
        }
    })
    .plain_cost(2)
    .swamp_cost(0)
    .max_ops(50_000)
    .heuristic_weight(1.5);
    let got = PathFinder::with_terrain(terrains.clone()).search_many(
        screeps_pos("W0N0", 5, 5),
        goals.iter().map(|&(p, r)| SearchGoal::new(p, r)),
        Some(options),
    );

    // As the driver coerces them: swamp 0 is the default 5.
    let opts = SearchOpts {
        plain_cost: 2,
        max_ops: 50_000,
        heuristic_weight: 1.5,
        ..SearchOpts::default()
    };
    let want = overtick_pathfinder::search(
        ours("W0N0", 5, 5),
        &[
            Goal { pos: ours("E0S0", 30, 20), range: 1 },
            Goal { pos: ours("E0N0", 10, 45), range: 0 },
        ],
        &opts,
        &terrains,
        |room| match room.to_string().as_str() {
            "W0S0" => RoomDecision::Blocked,
            "W0N0" => RoomDecision::Matrix(Cow::Borrowed(&core_matrix)),
            _ => RoomDecision::Default,
        },
    );
    assert!(want.path.iter().any(|p| p.room != want.path[0].room));
    assert_eq!(got.ops(), want.ops);
    assert_eq!((got.cost(), got.incomplete()), (want.cost, want.incomplete));
    assert_eq!(
        got.path().iter().map(|&p| convert::world_pos(p).unwrap()).collect::<Vec<_>>(),
        want.path
    );

    // With every option left as is, and enough ops to arrive, through the gap.
    let options = SearchOptions::new(|room| {
        if room == w0n0 { (&local).into() } else { MultiRoomCostResult::Default }
    })
    .max_ops(100_000);
    let full = PathFinder::with_terrain(terrains).search(
        screeps_pos("W0N0", 5, 5),
        screeps_pos("W0N0", 45, 5),
        0,
        Some(options),
    );
    assert!(!full.incomplete());
    let crossing: Vec<_> = full.path().into_iter().filter(|p| p.x().u8() == 25).collect();
    assert_eq!(crossing.len(), 1);
    assert_eq!(crossing[0].y().u8(), GAP_Y);
}

#[test]
fn no_goals_is_an_empty_complete_result() {
    let res = PathFinder::with_terrain(world()).search_many(
        screeps_pos("W0N0", 5, 5),
        [],
        Some(SearchOptions::default()),
    );
    assert_eq!((res.path(), res.ops(), res.cost(), res.incomplete()), (vec![], 0, 0, false));
}

#[test]
fn distance_field_matches_the_core_with_the_same_options_and_matrix() {
    let terrains = world();
    let mut local = LocalCostMatrix::new();
    let mut core_matrix = CostMatrix::new();
    for y in (0..50).filter(|&y| y != GAP_Y) {
        local.set(RoomXY::checked_new(25, y).unwrap(), 255);
        core_matrix.set(Pos::new(25, y).unwrap(), 255);
    }
    let w0n0 = screeps::RoomName::new("W0N0").unwrap();
    let options = SearchOptions::new(|room| {
        if room == w0n0 { (&local).into() } else { MultiRoomCostResult::Default }
    })
    .swamp_cost(3)
    .flee(true);
    let goals = [SearchGoal::new(screeps_pos("W0N0", 45, 5), 2)];
    let got = DistanceField::with_terrain(&terrains, goals, Some(options));

    let opts = SearchOpts { swamp_cost: 3, ..SearchOpts::default() };
    let want = overtick_pathfinder::DistanceField::new(
        &[Goal { pos: ours("W0N0", 45, 5), range: 2 }],
        &opts,
        &terrains,
        |room| match room.to_string().as_str() {
            "W0N0" => RoomDecision::Matrix(Cow::Borrowed(&core_matrix)),
            _ => RoomDecision::Default,
        },
    );
    let mut reached = 0;
    for room in ROOMS {
        for (x, y) in [(5, 5), (24, 40), (30, 30), (0, 10), (49, 49)] {
            let from = screeps_pos(room, x, y);
            let path =
                got.path(from).map(|p| p.into_iter().map(|q| convert::world_pos(q).unwrap()));
            assert_eq!(got.cost(from), want.cost(ours(room, x, y)), "{room} {x},{y}");
            assert_eq!(path.map(Iterator::collect), want.path(ours(room, x, y)), "{room} {x},{y}");
            reached += usize::from(got.cost(from).is_some());
        }
    }
    assert!(reached > 10, "{reached}");
    let through = got.path(screeps_pos("W0N0", 5, 5)).unwrap();
    assert_eq!(
        through.iter().filter(|p| p.x().u8() == 25).map(|p| p.y().u8()).collect::<Vec<_>>(),
        [GAP_Y]
    );
}

#[test]
fn no_max_rooms_and_zero_give_a_field_the_same_rooms() {
    let terrains: BTreeMap<_, _> =
        (0..20).map(|x| (overtick_types::RoomName::from_coords(x, 0), Terrain::plain())).collect();
    let goal = || [SearchGoal::new(screeps_pos("E0S0", 25, 25), 1)];
    let far = screeps_pos("E19S0", 25, 25);
    let unset = DistanceField::with_terrain(&terrains, goal(), Some(SearchOptions::default()));
    let options = SearchOptions::default().max_rooms(0);
    let zero = DistanceField::with_terrain(&terrains, goal(), Some(options));
    assert!(unset.cost(far).is_some());
    assert_eq!(zero.cost(far), unset.cost(far));
}
