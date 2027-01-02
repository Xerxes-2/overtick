#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(unreachable_pub)]
#[path = "../fixtures/boss-mod/src/lib.rs"]
mod boss_mod;
mod common;

use std::collections::BTreeMap;

use common::build_fixture;
use overtick_engine::{CodeMod, RoomState, RuleMod, World};
use overtick_runtime_wasm::WasmMod;
use overtick_types::{
    BodyPartType, Creep, CreepAction, Direction, Intent, ObjId, ResourceType, RoomName, Terrain,
    UserId,
};

fn name() -> RoomName {
    "E2N2".parse().unwrap()
}

fn boss(world: &mut World) -> Option<&mut Creep> {
    world.rooms.get_mut(&name())?.creeps.iter_mut().find(|c| c.owner == UserId::INVADER)
}

/// The world after the boss came, lived longer than a creep does, and died; and one tick later.
fn fight(rule_mod: &dyn RuleMod) -> World {
    let mut world = World::new(9_990);
    world.insert_room(RoomState::empty(name(), Terrain::plain()));
    let run = |world: &mut World, ticks| {
        for _ in 0..ticks {
            world.step_with_mod(&BTreeMap::new(), rule_mod);
        }
    };
    run(&mut world, 9);
    assert!(boss(&mut world).is_none());
    run(&mut world, 1_600);
    let pos = boss(&mut world).expect("the boss waits").pos;
    let shooter = [BodyPartType::RangedAttack, BodyPartType::Move];
    let shooter = Creep::new(
        ObjId::from_u64(7),
        "s",
        UserId(10),
        pos.step(Direction::Top).unwrap(),
        &shooter,
    );
    let shot = CreepAction::RangedAttack(boss(&mut world).unwrap().id);
    let shot = (shooter.owner, Intent::Creep { actor: shooter.id, action: shot });
    world.rooms.get_mut(&name()).unwrap().creeps.push(shooter);
    world.step_with_mod(&BTreeMap::from([(name(), vec![shot])]), rule_mod);
    let hurt = boss(&mut world).unwrap();
    assert!(hurt.hits < hurt.hits_max);
    hurt.hits = 0;
    assert!(world.rooms[&name()].resources.is_empty(), "the loot is for who kills it");
    run(&mut world, 3);
    world
}

#[test]
fn a_boss_leaves_its_loot_and_comes_back() {
    let native = CodeMod(boss_mod::turn);
    let mut world = fight(&native);
    assert!(boss(&mut world).is_none());
    let room = &world.rooms[&name()];
    let loot = |resource| {
        let piles = room.resources.iter().filter(|pile| pile.resource_type == resource);
        piles.map(|pile| pile.amount).sum::<u32>()
    };
    // A pile decays from its first tick.
    assert!((598..=600).contains(&loot(ResourceType::CatalyzedKeaniumAlkalide)));
    let due = u32::from_le_bytes(world.mod_state.as_slice().try_into().unwrap());
    while world.time < due {
        assert!(boss(&mut world).is_none());
        world.step_with_mod(&BTreeMap::new(), &native);
    }
    assert!(boss(&mut world).is_some());
}

#[test]
fn a_mod_does_the_same_in_wasm() {
    let wasm = CodeMod(WasmMod::new(&build_fixture("boss-mod")).unwrap());
    let (native, wasm) = (fight(&CodeMod(boss_mod::turn)), fight(&wasm));
    assert_eq!(native.mod_state, wasm.mod_state);
    assert_eq!(native.rooms, wasm.rooms);
    assert!(!native.rooms[&name()].tombstones.is_empty());
}

/// A mod whose turn is `body`, and which takes any input.
fn mod_of(body: &[u8]) -> Vec<u8> {
    let name = |name: &str| [&[name.len() as u8], name.as_bytes()].concat();
    let section = |id: u8, content: Vec<u8>| [vec![id, content.len() as u8], content].concat();
    let turn = [&[body.len() as u8 + 2, 0], body, &[0x0b]].concat();
    [
        b"\0asm\x01\0\0\0".to_vec(),
        // (i32) -> i32, and () -> i64.
        section(1, vec![2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7e]),
        section(3, vec![2, 0, 1]),
        section(5, vec![1, 0, 1]),
        section(
            7,
            [
                vec![3],
                name("memory"),
                vec![2, 0],
                name("overtick_mod_alloc"),
                vec![0, 0],
                name("overtick_mod_turn"),
                vec![0, 1],
            ]
            .concat(),
        ),
        section(10, [vec![2, 4, 0, 0x41, 0, 0x0b], turn].concat()),
    ]
    .concat()
}

#[test]
fn a_world_goes_on_without_a_mod_that_fails() {
    let crashes = [0x00];
    let loops_forever = [0x03, 0x40, 0x0c, 0, 0x0b, 0x42, 0];
    let answers_nonsense = [0x42, 0x7f];
    for body in [&crashes[..], &loops_forever, &answers_nonsense] {
        let wasm = CodeMod(WasmMod::new(&mod_of(body)).unwrap());
        let mut world = World::new(5);
        world.mod_state = vec![7];
        world.insert_room(RoomState::empty(name(), Terrain::plain()));
        world.step_with_mod(&BTreeMap::new(), &wasm);
        assert_eq!((world.time, &world.mod_state[..]), (6, &[7][..]));
    }
}

#[test]
fn what_is_no_mod_is_refused_at_the_start() {
    assert!(WasmMod::new(b"\0asm\x01\0\0\0").is_err());
    assert!(WasmMod::new(&build_fixture("panic-bot")).is_err(), "a bot needs imports");
}
