#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `DistanceField` and `distance_transform` against `search`, which the oracle fuzz holds to
//! the official PathFinder, and against brute force.

use std::{borrow::Cow, collections::BTreeMap};

use overtick_pathfinder::{
    CostMatrix, DistanceField, Goal, RoomDecision, SearchOpts, WorldPos, distance_transform, search,
};
use overtick_types::{Pos, RoomName, Terrain, TileTerrain};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

struct World {
    terrains: BTreeMap<RoomName, Terrain>,
    matrices: BTreeMap<RoomName, Option<CostMatrix>>,
    goals: Vec<Goal>,
    opts: SearchOpts,
}

fn terrain(rng: &mut Rng, walls: u64, swamps: u64) -> Terrain {
    let mut t = Terrain::plain();
    for i in 0..2500u16 {
        let tile = if rng.chance(walls) {
            TileTerrain::Wall
        } else if rng.chance(swamps) {
            TileTerrain::Swamp
        } else {
            continue;
        };
        t.set(Pos::from_index(i).unwrap(), tile);
    }
    t
}

fn pos(rng: &mut Rng, rooms: &[RoomName]) -> WorldPos {
    let room = rooms[rng.below(rooms.len() as u64) as usize];
    WorldPos::new(room, Pos::from_index(rng.below(2500) as u16).unwrap())
}

/// Rooms around E0/W0 and N0/S0; `varied` adds swamps, cost matrices and blocked rooms.
fn world(seed: u64, varied: bool) -> (World, Vec<RoomName>) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let side = 1 + rng.below(3) as i16;
    let rooms: Vec<RoomName> =
        (-1..side).flat_map(|wx| (-1..side).map(move |wy| RoomName::from_coords(wx, wy))).collect();
    // A ring of wall rooms: the native search throws on a room with no terrain.
    let mut terrains: BTreeMap<RoomName, Terrain> = (-2..=side)
        .flat_map(|wx| (-2..=side).map(move |wy| RoomName::from_coords(wx, wy)))
        .map(|r| (r, Terrain::from_tiles(&[1; 2500])))
        .collect();
    let mut matrices: BTreeMap<RoomName, Option<CostMatrix>> =
        terrains.keys().map(|&r| (r, None)).collect();
    for &room in &rooms {
        let walls = [0, 10, 25, 40][rng.below(4) as usize];
        terrains.insert(room, terrain(&mut rng, walls, if varied { 20 } else { 0 }));
        let decision = match rng.below(10) {
            0 if varied => {
                matrices.remove(&room);
                None
            }
            1..=4 if varied => {
                let mut m = CostMatrix::new();
                for _ in 0..rng.below(600) {
                    let c = [1, 2, 3, 30, 255][rng.below(5) as usize];
                    m.set(Pos::from_index(rng.below(2500) as u16).unwrap(), c);
                }
                Some(Some(m))
            }
            _ => Some(None),
        };
        if let Some(d) = decision {
            matrices.insert(room, d);
        }
    }
    let goals = (0..1 + rng.below(3))
        .map(|_| Goal { pos: pos(&mut rng, &rooms), range: rng.below(4) as u32 })
        .collect();
    let opts = SearchOpts {
        plain_cost: if varied { 1 + rng.below(3) as u8 } else { 1 },
        swamp_cost: if varied { [1, 5, 10][rng.below(3) as usize] } else { 5 },
        max_rooms: 64,
        max_ops: 10_000_000,
        heuristic_weight: 1.0,
        ..SearchOpts::default()
    };
    (World { terrains, matrices, goals, opts }, rooms)
}

fn decide(w: &World, room: RoomName) -> RoomDecision<'_> {
    match w.matrices.get(&room) {
        None => RoomDecision::Blocked,
        Some(None) => RoomDecision::Default,
        Some(Some(m)) => RoomDecision::Matrix(Cow::Borrowed(m)),
    }
}

/// What the tiles of `path` cost to enter from `from`, if each is a single step the search
/// would take from where the last left off.
fn walk(w: &World, from: WorldPos, path: &[WorldPos]) -> Option<u32> {
    let mut at = from;
    let mut cost = 0;
    for &step in path {
        let s = search(at, &[Goal { pos: step, range: 0 }], &w.opts, &w.terrains, |r| decide(w, r));
        if s.path != [step] {
            return None;
        }
        cost += s.cost;
        at = step;
    }
    Some(cost)
}

/// Every origin of each world: reached whenever the search completes, along a path of single
/// steps that costs what the field says, and never dearer than the search's own path. Returns
/// how many origins the search reached, and for how many its path costs the same.
fn check(varied: bool) -> (u32, u32) {
    let (mut reached, mut equal) = (0, 0);
    for seed in 0..60 {
        let (w, rooms) = world(seed, varied);
        let field = DistanceField::new(&w.goals, &w.opts, &w.terrains, |r| decide(&w, r));
        let mut rng = Rng(seed + 7);
        for _ in 0..40 {
            let from = pos(&mut rng, &rooms);
            let res = search(from, &w.goals, &w.opts, &w.terrains, |r| decide(&w, r));
            // The search's jumps can miss a way off an origin on an exit; the field cannot.
            let Some(cost) = field.cost(from) else {
                assert!(res.incomplete, "seed {seed} from {from:?}");
                continue;
            };
            let path = field.path(from).unwrap();
            assert_eq!(walk(&w, from, &path), Some(cost), "seed {seed} from {from:?}");
            let end = path.last().copied().unwrap_or(from);
            assert!(w.goals.iter().any(|g| end.chebyshev_distance(g.pos) <= g.range));
            if res.incomplete {
                continue;
            }
            reached += 1;
            // The native search reports its jumps' cost, not always what its path costs, and
            // its path may run along an exit, which no creep can.
            let Some(theirs) = walk(&w, from, &res.path) else { continue };
            assert!(cost <= theirs, "seed {seed} from {from:?}: {cost} > {theirs}");
            equal += u32::from(cost == theirs);
        }
    }
    (reached, equal)
}

#[test]
fn field_matches_search_on_terrain_alone() {
    let (reached, equal) = check(false);
    assert!(reached > 500, "{reached}");
    eprintln!("terrain alone: {equal}/{reached} as cheap as the search's path");
}

#[test]
fn field_matches_search_with_varied_costs() {
    let (reached, equal) = check(true);
    assert!(reached > 500, "{reached}");
    eprintln!("varied costs: {equal}/{reached} as cheap as the search's path");
}

#[test]
fn distance_transform_matches_brute_force() {
    let mut rng = Rng(3);
    for _ in 0..20 {
        let walls = rng.below(30);
        let t = terrain(&mut rng, walls, 10);
        let mut m = CostMatrix::new();
        for _ in 0..rng.below(50) {
            m.set(Pos::from_index(rng.below(2500) as u16).unwrap(), 255);
        }
        let got = distance_transform(&t, Some(&m));
        let blocked: Vec<(i32, i32)> = (0..2500u16)
            .map(|i| Pos::from_index(i).unwrap())
            .filter(|&p| t.get(p) == TileTerrain::Wall || m.get(p) == 255)
            .map(|p| (i32::from(p.x()), i32::from(p.y())))
            .collect();
        for i in 0..2500u16 {
            let p = Pos::from_index(i).unwrap();
            let (x, y) = (i32::from(p.x()), i32::from(p.y()));
            let edge = (x + 1).min(y + 1).min(50 - x).min(50 - y);
            let want = blocked
                .iter()
                .map(|&(bx, by)| (bx - x).abs().max((by - y).abs()))
                .fold(edge, i32::min);
            assert_eq!(i32::from(got.get(p)), want, "at {x},{y}");
        }
    }
}

#[test]
fn a_matrix_cost_opens_a_wall_to_the_transform() {
    let centre = Pos::new(24, 24).unwrap();
    let mut t = Terrain::plain();
    t.set(centre, TileTerrain::Wall);
    assert_eq!(distance_transform(&t, None).get(centre), 0);
    let mut m = CostMatrix::new();
    m.set(centre, 1);
    assert_eq!(distance_transform(&t, Some(&m)).get(centre), 25);
}

#[test]
fn a_goal_near_a_border_opens_its_own_room_first() {
    let home = RoomName::from_coords(0, 0);
    let terrains: BTreeMap<_, _> = (-1..=1)
        .flat_map(|x| (-1..=1).map(move |y| (RoomName::from_coords(x, y), Terrain::plain())))
        .collect();
    let from = WorldPos::new(home, Pos::new(25, 10).unwrap());
    let opts = SearchOpts { max_rooms: 1, ..SearchOpts::default() };
    for at in [2, 47] {
        let goals = [Goal { pos: WorldPos::new(home, Pos::new(at, at).unwrap()), range: 3 }];
        let field = DistanceField::new(&goals, &opts, &terrains, |_| RoomDecision::Default);
        let found = search(from, &goals, &opts, &terrains, |_| RoomDecision::Default);
        assert_eq!(field.cost(from), Some(found.cost), "goal at {at}");
    }
}

#[test]
fn few_rooms_go_to_the_nearest_a_goal_can_be_reached_in() {
    let room = RoomName::from_coords;
    let mut walled = Terrain::plain();
    for i in (0..6).chain(44..50) {
        for (x, y) in [(i, 0), (i, 49), (0, i), (49, i)] {
            walled.set(Pos::new(x, y).unwrap(), TileTerrain::Wall);
        }
    }
    // The way out to the west is nearer the goal than that to the north.
    for x in 6..30 {
        walled.set(Pos::new(x, 0).unwrap(), TileTerrain::Wall);
    }
    let walled = &walled;
    let terrains: BTreeMap<_, _> =
        (-1..=1).flat_map(|x| (-1..=1).map(move |y| (room(x, y), walled.clone()))).collect();
    let at = |r, x, y| WorldPos::new(r, Pos::new(x, y).unwrap());
    let cost = |goal, range, max_rooms, from| {
        let (goals, opts) =
            ([Goal { pos: goal, range }], SearchOpts { max_rooms, ..SearchOpts::default() });
        let found = search(from, &goals, &opts, &terrains, |_| RoomDecision::Default);
        let field = DistanceField::new(&goals, &opts, &terrains, |_| RoomDecision::Default);
        assert_eq!(field.cost(from).is_some(), field.path(from).is_some());
        (found.incomplete, field.cost(from), found.cost)
    };
    // Of the rooms to the north-west, the range reaches only walls.
    let (incomplete, field, found) = cost(at(room(0, 0), 2, 2), 3, 2, at(room(-1, 0), 40, 20));
    assert_eq!((incomplete, field), (false, Some(found)));
    // The north room is 3 tiles away, the one north-west of it 11.
    let (incomplete, field, found) = cost(at(room(0, 0), 10, 2), 12, 2, at(room(0, -1), 30, 25));
    assert_eq!((incomplete, field), (false, Some(found)));
    // An origin in range needs no way, nor its room.
    assert_eq!(cost(at(room(0, 0), 1, 20), 3, 1, at(room(-1, 0), 49, 20)), (false, Some(0), 0));
    assert_eq!(cost(at(room(0, 0), 1, 20), 1, 1, at(room(-1, 0), 48, 20)).1, None);
}

#[test]
fn a_room_the_flood_only_finds_walls_in_takes_no_place() {
    let room = RoomName::from_coords;
    let terrains: BTreeMap<_, _> =
        (-1..=1).flat_map(|x| (-1..=1).map(move |y| (room(x, y), Terrain::plain()))).collect();
    let mut walls = CostMatrix::new();
    for i in 0..2500 {
        walls.set(Pos::from_index(i).unwrap(), 255);
    }
    let decide = |r| {
        if r == room(-1, 0) {
            RoomDecision::Matrix(Cow::Borrowed(&walls))
        } else {
            RoomDecision::Default
        }
    };
    let goals = [Goal { pos: WorldPos::new(room(0, 0), Pos::new(5, 12).unwrap()), range: 1 }];
    let opts = SearchOpts { max_rooms: 3, ..SearchOpts::default() };
    let field = DistanceField::new(&goals, &opts, &terrains, decide);
    for (r, x, y) in [(room(0, -1), 10, 40), (room(-1, 0), 49, 12)] {
        let from = WorldPos::new(r, Pos::new(x, y).unwrap());
        let found = search(from, &goals, &opts, &terrains, decide);
        assert_eq!((found.incomplete, field.cost(from)), (false, Some(found.cost)), "{from:?}");
    }
}
