//! NPC pretick intents against official `@screeps/engine` (`oracle/npc_pretick.cjs`).

use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use overtick_types::{
    BodyPartType, Creep, Direction, NpcMoveMemory, ObjId, Pos, ResourceType, Structure,
    StructureData, Terrain, TileTerrain, UserId,
    constants::{INVADER_CORE_HITS, RAMPART_HITS_MAX, STRONGHOLD_RAMPART_HITS},
};
use simd_json::{OwnedValue as Value, json, prelude::*};

use super::{NpcMoves, gather_npc_intents};
use crate::{
    processor::intents::{MoveTarget, RoomIntentTable},
    state::RoomState,
};

const TIME: u32 = 100;
const HOSTILE: UserId = UserId(10);
// Its seeded bunker4 population starts with a fortifier and a coordinated ranger.
const CORE: u64 = 6;

fn p(x: u8, y: u8) -> Pos {
    Pos::new(x, y).unwrap()
}

fn uid(u: UserId) -> String {
    if u == UserId::INVADER { "2".to_owned() } else { format!("u{}", u.0) }
}

struct Scene {
    room: RoomState,
    objects: Vec<Value>,
}

impl Scene {
    fn new() -> Self {
        Self { room: RoomState::empty("W5N5".parse().unwrap(), Terrain::plain()), objects: vec![] }
    }

    fn core(&mut self, level: u8, behavior: &str) {
        self.room.structures.push(Structure {
            id: ObjId::from_u64(CORE),
            pos: p(25, 25),
            owner: Some(UserId::INVADER),
            hits: INVADER_CORE_HITS,
            hits_max: INVADER_CORE_HITS,
            store: overtick_types::Store::default(),
            off: false,
            data: StructureData::InvaderCore {
                level,
                deploy_time: None,
                template_name: None,
                deposit_type: None,
                spawning: None,
                stronghold_id: Some(ObjId::from_u64(CORE)),
                next_expand_time: None,
            },
        });
        let population: Vec<Value> = crate::stronghold_population(level, ObjId::from_u64(CORE))
            .iter()
            .map(|d| json!({"body": d.body_name, "behavior": d.behavior}))
            .collect();
        self.objects.push(json!({
            "_id": ObjId::from_u64(CORE).to_string(), "type": "invaderCore", "room": "W5N5",
            "x": 25, "y": 25, "user": "2", "level": level, "hits": INVADER_CORE_HITS,
            "hitsMax": INVADER_CORE_HITS, "strongholdBehavior": behavior, "population": population,
            "strongholdId": "sh", "effects": [], "store": {},
        }));
    }

    fn creep(
        &mut self,
        id: u64,
        name: &str,
        owner: UserId,
        pos: Pos,
        parts: &[BodyPartType],
    ) -> &mut Value {
        let mut creep = Creep::new(ObjId::from_u64(id), name, owner, pos, parts);
        let capacity = creep.store.capacity_for(ResourceType::Energy).unwrap_or(0);
        creep.store.add(ResourceType::Energy, capacity);
        self.objects.push(json!({
            "_id": creep.id.to_string(), "type": "creep", "room": "W5N5", "name": name,
            "user": uid(owner), "x": pos.x(), "y": pos.y(), "hits": creep.hits,
            "hitsMax": creep.hits_max, "fatigue": 0, "spawning": false, "ageTime": TIME + 1000,
            "store": {"energy": capacity}, "storeCapacity": capacity,
            "body": parts.iter().map(|k| json!({"type": k.screeps_name(), "hits": 100}))
                .collect::<Vec<_>>(),
        }));
        self.room.creeps.push(creep);
        self.objects.last_mut().unwrap()
    }

    fn defender(&mut self, id: u64, name: &str, pos: Pos, parts: &[BodyPartType]) -> &mut Value {
        self.creep(id, name, UserId::INVADER, pos, parts).insert("strongholdId", "sh").unwrap();
        if let Some(creep) = self.room.creeps.last_mut() {
            creep.stronghold_id = Some(ObjId::from_u64(CORE));
        }
        self.objects.last_mut().unwrap()
    }

    fn rampart(&mut self, id: u64, pos: Pos, hits: u32) {
        let target = STRONGHOLD_RAMPART_HITS[4];
        self.room.structures.push(Structure {
            id: ObjId::from_u64(id),
            pos,
            owner: Some(UserId::INVADER),
            hits,
            hits_max: RAMPART_HITS_MAX[8],
            store: overtick_types::Store::default(),
            off: false,
            data: StructureData::Rampart { is_public: false, next_decay_time: TIME + 1000 },
        });
        self.objects.push(json!({
            "_id": ObjId::from_u64(id).to_string(), "type": "rampart", "room": "W5N5",
            "x": pos.x(), "y": pos.y(), "user": "2", "hits": hits, "hitsMax": RAMPART_HITS_MAX[8],
            "hitsTarget": target, "isPublic": false,
        }));
    }

    fn object(&mut self, id: u64) -> &mut Value {
        let id = ObjId::from_u64(id).to_string();
        self.objects.iter_mut().find(|o| o.get_str("_id") == Some(id.as_str())).unwrap()
    }

    fn remove_creep(&mut self, id: u64) {
        let oid = ObjId::from_u64(id);
        self.room.creeps.retain(|c| c.id != oid);
        self.objects.retain(|o| o.get_str("_id") != Some(oid.to_string().as_str()));
    }

    fn move_creep(&mut self, id: u64, pos: Pos) {
        let creep = self.room.creeps.iter_mut().find(|c| c.id == ObjId::from_u64(id)).unwrap();
        creep.pos = pos;
        let o = self.object(id);
        o.insert("x", pos.x()).unwrap();
        o.insert("y", pos.y()).unwrap();
    }

    fn wall(&mut self, pos: Pos) {
        self.room.terrain.set(pos, TileTerrain::Wall);
    }

    fn rust_intents(&self) -> RoomIntentTable {
        let mut table = RoomIntentTable::default();
        let mut moves = NpcMoves { time: TIME, mem: self.room.npc_move.clone() };
        gather_npc_intents(&self.room, &mut moves, &mut table, false);
        table
    }

    fn oracle_intents(&self) -> Value {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/npc_pretick.cjs");
        let payload = json!({
            "time": TIME, "terrain": self.room.terrain.to_screeps_str(),
            "objects": self.objects.clone(),
        });
        let mut child = Command::new("node")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn node oracle");
        child.stdin.as_mut().unwrap().write_all(payload.encode().as_bytes()).unwrap();
        let mut out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "oracle failed: {}", String::from_utf8_lossy(&out.stderr));
        simd_json::to_owned_value(&mut out.stdout).unwrap()
    }

    /// Compares every creep's move/attack/rangedAttack/rangedMassAttack/repair intents.
    fn assert_parity(&self) -> RoomIntentTable {
        let table = self.rust_intents();
        let oracle = self.oracle_intents();
        for creep in &self.room.creeps {
            let id = creep.id.to_string();
            let set = table.creeps.get(&creep.id);
            let mv = set.and_then(|s| s.mv).map(|m| match m {
                MoveTarget::Dir(d) => json!(d.as_u8()),
                MoveTarget::Creep(c) => json!(c.to_string()),
            });
            let target = |id: Option<ObjId>| id.map(|i| json!(i.to_string()));
            let rust = json!({
                "move": mv,
                "attack": target(set.and_then(|s| s.attack)),
                "rangedAttack": target(set.and_then(|s| s.ranged_attack)),
                "rangedMassAttack": set.is_some_and(|s| s.ranged_mass_attack),
                "repair": target(set.and_then(|s| s.repair)),
            });
            let o = oracle.get(id.as_str());
            let field = |name: &str, key: &str| {
                o.and_then(|v| v.get(name)).and_then(|v| v.get(key)).cloned()
            };
            let official = json!({
                "move": field("move", "direction"),
                "attack": field("attack", "id"),
                "rangedAttack": field("rangedAttack", "id"),
                "rangedMassAttack": o.and_then(|v| v.get("rangedMassAttack")).is_some(),
                "repair": field("repair", "id"),
            });
            assert_eq!(rust, official, "creep {} intents diverged", creep.name);
        }
        table
    }
}

#[test]
fn raid_invader_intents_win_over_core_focus() {
    let mut s = Scene::new();
    s.core(1, "bunker1");
    s.creep(
        10,
        "raider",
        UserId::INVADER,
        p(10, 10),
        &[BodyPartType::Attack, BodyPartType::RangedAttack, BodyPartType::Move],
    );
    // The core focuses the hostile nearest to it; the raider's own AI picks the other one.
    s.creep(20, "nearCore", HOSTILE, p(11, 11), &[BodyPartType::Move, BodyPartType::Move]);
    s.creep(21, "farCore", HOSTILE, p(9, 10), &[BodyPartType::Move]);
    let table = s.assert_parity();
    let raider = &table.creeps[&ObjId::from_u64(10)];
    assert_eq!(raider.attack, Some(ObjId::from_u64(21)));
    assert!(raider.ranged_mass_attack, "core-only intent names are still added");
}

/// bunker4 fortifier walking east along a rampart corridor with a coordinated defender ahead.
fn corridor_scene(ahead_last_move: Option<u32>) -> Scene {
    let mut s = Scene::new();
    s.core(4, "bunker4");
    s.defender(
        10,
        "defender0",
        p(20, 20),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    let ahead = s.defender(11, "defender1", p(21, 20), &[BodyPartType::Attack, BodyPartType::Move]);
    if let Some(t) = ahead_last_move {
        ahead.insert("memory_move", json!({"lastMove": t})).unwrap();
        s.room
            .npc_move
            .insert(ObjId::from_u64(11), NpcMoveMemory { route: None, last_move: Some(t) });
    }
    for x in 20..=31u8 {
        let hits = if x == 31 { 1 } else { STRONGHOLD_RAMPART_HITS[4] };
        s.rampart(100 + u64::from(x), p(x, 20), hits);
    }
    s.creep(30, "hostile", HOSTILE, p(25, 23), &[BodyPartType::Work, BodyPartType::Move]);
    s
}

#[test]
fn defender_walk_swaps_with_idle_creep_ahead() {
    let right = Direction::Right;
    let left = Direction::Left;
    for (last_move, swaps) in [(None, true), (Some(TIME - 1), false), (Some(TIME - 2), true)] {
        let s = corridor_scene(last_move);
        let table = s.assert_parity();
        let mv = |id| table.creeps.get(&ObjId::from_u64(id)).and_then(|c| c.mv);
        assert!(matches!(mv(10), Some(MoveTarget::Dir(d)) if d == right));
        assert_eq!(matches!(mv(11), Some(MoveTarget::Dir(d)) if d == left), swaps, "{last_move:?}");
    }
}

#[test]
fn walk_and_swap_stamp_last_move() {
    let mut s = corridor_scene(None);
    let mut table = RoomIntentTable::default();
    super::run_npc_pretick(&mut s.room, TIME, &mut table, false);
    let last_move = |id| s.room.npc_move.get(&ObjId::from_u64(id)).and_then(|m| m.last_move);
    assert_eq!(last_move(10), Some(TIME));
    assert_eq!(last_move(11), Some(TIME));
}

#[test]
fn raider_paths_around_a_terrain_wall() {
    let mut s = Scene::new();
    s.creep(10, "raider", UserId::INVADER, p(10, 10), &[BodyPartType::Attack, BodyPartType::Move]);
    s.creep(20, "behindWall", HOSTILE, p(15, 10), &[BodyPartType::Move]);
    // Nearer by range but further by path: the raider must pick the other hostile.
    s.creep(21, "open", HOSTILE, p(10, 18), &[BodyPartType::Move]);
    for y in 0..=14 {
        s.wall(p(13, y));
    }
    s.wall(p(10, 14));
    s.wall(p(11, 14));
    let table = s.assert_parity();
    let raider = &table.creeps[&ObjId::from_u64(10)];
    assert_eq!(raider.attack, Some(ObjId::from_u64(21)));
    assert!(matches!(raider.mv, Some(MoveTarget::Dir(d)) if d != Direction::Bottom));
}

#[test]
fn peacetime_fortifier_paths_around_creeps_on_the_default_matrix() {
    let mut s = corridor_scene(None);
    s.remove_creep(30);
    let table = s.assert_parity();
    let mv = |id| table.creeps.get(&ObjId::from_u64(id)).and_then(|c| c.mv);
    // Without hostiles the creep ahead is an obstacle, so there is no swap.
    assert!(matches!(mv(10), Some(MoveTarget::Dir(d)) if d != Direction::Right));
    assert!(mv(11).is_none());
}

#[test]
fn spawning_core_neighbour_flees_off_the_ramparts() {
    let mut s = corridor_scene(None);
    s.remove_creep(10);
    s.move_creep(11, p(26, 25));
    if let StructureData::InvaderCore { spawning, .. } = &mut s.room.structures[0].data {
        *spawning = Some(overtick_types::SpawningCreep {
            name: "defender0".into(),
            need_time: 10,
            spawn_time: TIME + 5,
            directions: Default::default(),
        });
    }
    s.object(CORE)
        .insert("spawning", json!({"name": "defender0", "needTime": 10, "spawnTime": TIME + 5}))
        .unwrap();
    s.rampart(200, p(26, 25), STRONGHOLD_RAMPART_HITS[4]);
    let table = s.assert_parity();
    let fled = table.creeps.get(&ObjId::from_u64(11)).and_then(|c| c.mv);
    let away = |d| p(26, 25).step(d).is_some_and(|to| to.range_to(p(25, 25)) >= 2);
    assert!(matches!(fled, Some(MoveTarget::Dir(d)) if away(d)), "must flee the core: {fled:?}");
}
