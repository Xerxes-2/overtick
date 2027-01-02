#![allow(clippy::unwrap_used, clippy::expect_used)]

mod oracle;

use oracle::*;
use overtick_types::{
    POWER_CREEP_CARRY, POWER_CREEP_HITS,
    constants::{INVADER_CORE_HITS, RAMPART_HITS_MAX, STRONGHOLD_RAMPART_HITS},
};

#[test]
fn diff_movement_terrain_fatigue_road_wall_and_conflict() {
    let mut terrain = Terrain::plain();
    // Swamp at (11,10), Wall at (12,10), Wall with road at (10,12)
    terrain.set(Pos::new(11, 10).unwrap(), TileTerrain::Swamp);
    terrain.set(Pos::new(12, 10).unwrap(), TileTerrain::Wall);
    terrain.set(Pos::new(10, 12).unwrap(), TileTerrain::Wall);

    let mut room = RoomState::empty("W1N1".parse().unwrap(), terrain);
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 12).unwrap(),
        owner: None,
        hits: 5000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 1000 },
    });

    // c_swamp steps into swamp -> generates 10 fatigue, cools by 2 -> 8 fatigue
    let mut c_swamp = Creep::new(
        ObjId::from_u64(10),
        "swamp",
        U1,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    c_swamp.age_time = Some(1000);

    // c_road steps onto road-over-wall -> succeeds, 1 fatigue cooled to 0, wears road
    let mut c_road = Creep::new(
        ObjId::from_u64(11),
        "road",
        U1,
        Pos::new(10, 11).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    c_road.age_time = Some(1000);

    // c_swap_a and c_swap_b swap tiles (20,20) <-> (21,20)
    let mut c_swap_a = Creep::new(
        ObjId::from_u64(12),
        "swapA",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Move],
    );
    c_swap_a.age_time = Some(1000);
    let mut c_swap_b = Creep::new(
        ObjId::from_u64(13),
        "swapB",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Move],
    );
    c_swap_b.age_time = Some(1000);

    // Conflict: c_fast (2 MOVE, 1 WORK) vs c_slow (1 MOVE, 2 WORK) both targeting (30,30)
    let mut c_slow = Creep::new(
        ObjId::from_u64(14),
        "slow",
        U1,
        Pos::new(29, 30).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Move],
    );
    c_slow.age_time = Some(1000);
    let mut c_fast = Creep::new(
        ObjId::from_u64(15),
        "fast",
        U1,
        Pos::new(31, 30).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move, BodyPartType::Move],
    );
    c_fast.age_time = Some(1000);

    // Tired creep + zero-move creep for validation error codes
    let mut c_tired = Creep::new(
        ObjId::from_u64(16),
        "tired",
        U1,
        Pos::new(5, 5).unwrap(),
        &[BodyPartType::Move],
    );
    c_tired.fatigue = 4;
    c_tired.age_time = Some(1000);

    let mut c_nomove = Creep::new(
        ObjId::from_u64(17),
        "nomove",
        U1,
        Pos::new(6, 5).unwrap(),
        &[BodyPartType::Work],
    );
    c_nomove.age_time = Some(1000);

    room.creeps.extend([c_swamp, c_road, c_swap_a, c_swap_b, c_slow, c_fast, c_tired, c_nomove]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Move(Direction::Bottom),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::Move(Direction::Left),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(14),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(15),
                action: CreepAction::Move(Direction::Left),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(16),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(17),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Move(Direction::Left),
            },
        ),
    ];
    // Tick 2: c_swamp is still tired (fatigue 8 -> 6); c_swamp blocked by wall if tried; c_tired cooled to 2 still tired.
    let tick2 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(16),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_harvest_overflow_drop_and_source_regen() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None));
    room.sources.push(Source {
        id: ObjId::from_u64(2),
        pos: Pos::new(10, 10).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    // Nearly-empty source with regeneration right around the corner (tick 101 triggers regen at 102 -> 101 >= 102-1)
    room.sources.push(Source {
        id: ObjId::from_u64(3),
        pos: Pos::new(20, 20).unwrap(),
        energy: 3,
        energy_capacity: 3000,
        next_regeneration_time: Some(102),
        invader_harvested: 0,
    });

    // Harvester with 3 WORK (6 energy/tick) and 48/50 energy -> overflows 4 energy onto ground!
    let mut harv = Creep::new(
        ObjId::from_u64(10),
        "harv",
        U1,
        Pos::new(10, 11).unwrap(),
        &[
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Carry,
            BodyPartType::Move,
        ],
    );
    harv.store.add(ResourceType::Energy, 48);
    harv.age_time = Some(1000);

    // Harvester adjacent to nearly-empty source
    let mut harv2 = Creep::new(
        ObjId::from_u64(11),
        "harv2",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    harv2.age_time = Some(1000);

    // Enemy creep trying to harvest in U1's room -> ERR_NOT_OWNER
    let mut enemy = Creep::new(
        ObjId::from_u64(12),
        "enemy",
        U2,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    enemy.age_time = Some(1000);

    room.creeps.extend([harv, harv2, enemy]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Harvest(ObjId::from_u64(2)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Harvest(ObjId::from_u64(3)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Harvest(ObjId::from_u64(2)),
            },
        ),
    ];
    // Tick 2: source 3 regenerates to 3000; harv2 tries harvesting empty source before regen (ERR_NOT_ENOUGH_RESOURCES)
    let tick2 = vec![(
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(11),
            action: CreepAction::Harvest(ObjId::from_u64(3)),
        },
    )];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_spawn_lifecycle_directions_energy_and_validation() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None));
    room.structures.push(make_spawn(2, Pos::new(25, 25).unwrap(), U1, "Spawn1", 200, false));
    room.structures.push(make_extension(3, Pos::new(25, 27).unwrap(), U1, 50));
    room.structures.push(make_extension(4, Pos::new(25, 29).unwrap(), U1, 50));
    room.structures.push(make_spawn(5, Pos::new(30, 25).unwrap(), U1, "SpawnOff", 0, true));

    // Body cost = WORK(100) + CARRY(50) + MOVE(50) = 200; needTime = 3*3 = 9 ticks
    let body = vec![BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move];
    let dirs = SmallVec::from_slice(&[Direction::BottomRight, Direction::Bottom]);

    let tick0 = vec![
        // Validation errors first: empty name, empty body, off spawn, not owner
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: "".into(),
                    body: body.clone(),
                    directions: None,
                    energy_structures: None,
                },
            },
        ),
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(5),
                action: SpawnAction::SpawnCreep {
                    name: "offCreep".into(),
                    body: body.clone(),
                    directions: None,
                    energy_structures: None,
                },
            },
        ),
        (
            U2,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: "stolen".into(),
                    body: body.clone(),
                    directions: None,
                    energy_structures: None,
                },
            },
        ),
        // Valid spawn using explicit energyStructures (extension 4 then spawn 2)
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: "worker1".into(),
                    body: body.clone(),
                    directions: Some(dirs),
                    energy_structures: Some(vec![ObjId::from_u64(4), ObjId::from_u64(2)]),
                },
            },
        ),
        // Duplicate name in same tick -> ERR_NAME_EXISTS
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: "worker1".into(),
                    body: vec![BodyPartType::Move],
                    directions: None,
                    energy_structures: None,
                },
            },
        ),
    ];

    // Step 10 ticks total so worker1 finishes spawning at tick 100 + 9 - 1 = 108 and emerges!
    let mut batches = vec![tick0];
    for _ in 0..9 {
        batches.push(Vec::new());
    }

    assert_parity(&room, 100, &batches);
}

#[test]
fn diff_spawn_counts_foreign_energy_structures_then_fails_on_them() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None));
    room.structures.push(make_spawn(2, Pos::new(25, 25).unwrap(), U1, "Spawn1", 0, false));
    room.structures.push(make_extension(3, Pos::new(25, 27).unwrap(), U2, 50));
    let tick = vec![(
        U1,
        Intent::Spawn {
            actor: ObjId::from_u64(2),
            action: SpawnAction::SpawnCreep {
                name: "borrowed".into(),
                body: vec![BodyPartType::Move],
                directions: None,
                energy_structures: Some(vec![ObjId::from_u64(3)]),
            },
        },
    )];
    assert_parity(&room, 100, &[tick, Vec::new()]);
}

#[test]
fn diff_combat_melee_hitback_heal_ranged_mass_rampart_and_tombstone() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));

    // Rampart at (22, 20) protecting U2's shielded creep
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(22, 20).unwrap(),
        owner: Some(U2),
        hits: 500,
        hits_max: 1_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 1000 },
    });

    // U1 brawler: 2 ATTACK (60 dmg), 1 MOVE -> hits 300
    let mut brawler = Creep::new(
        ObjId::from_u64(10),
        "brawler",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Move],
    );
    brawler.age_time = Some(1200);

    // U2 victim: 1 ATTACK (30 hit-back dmg!), 1 CARRY (holding 20 energy), 1 MOVE; low hits = 50 -> dies from 60 dmg!
    let mut victim = Creep::new(
        ObjId::from_u64(11),
        "victim",
        U2,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Attack, BodyPartType::Move],
    );
    victim.hits = 50;
    victim.body[0].hits = 0;
    victim.body[1].hits = 0;
    victim.body[2].hits = 50;
    victim.store.add(ResourceType::Energy, 20);
    victim.age_time = Some(1100);

    // U2 shielded under rampart at (22, 20)
    let mut shielded = Creep::new(
        ObjId::from_u64(12),
        "shielded",
        U2,
        Pos::new(22, 20).unwrap(),
        &[BodyPartType::Move],
    );
    shielded.age_time = Some(1100);

    // U1 ranger at (20, 22): 2 RANGED_ATTACK + 1 HEAL; issues rangedMassAttack + rangedAttack (RMA wins!)
    let mut ranger = Creep::new(
        ObjId::from_u64(13),
        "ranger",
        U1,
        Pos::new(20, 22).unwrap(),
        &[
            BodyPartType::RangedAttack,
            BodyPartType::RangedAttack,
            BodyPartType::Heal,
            BodyPartType::Move,
        ],
    );
    ranger.age_time = Some(1200);

    // U1 medic at (19, 20): heals brawler (12) + tries attack (pruned by heal priority!)
    let mut medic = Creep::new(
        ObjId::from_u64(14),
        "medic",
        U1,
        Pos::new(19, 20).unwrap(),
        &[BodyPartType::Heal, BodyPartType::Attack, BodyPartType::Move],
    );
    medic.age_time = Some(1200);

    room.creeps.extend([brawler, victim, shielded, ranger, medic]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Attack(ObjId::from_u64(11)),
            },
        ),
        (U1, Intent::Creep { actor: ObjId::from_u64(13), action: CreepAction::RangedMassAttack }),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::RangedAttack(ObjId::from_u64(12)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(14),
                action: CreepAction::Heal(ObjId::from_u64(10)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(14),
                action: CreepAction::Attack(ObjId::from_u64(10)),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1]);
}

#[test]
fn diff_combat_safe_mode_and_heal_saves_from_lethal() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    // U1 has active safeMode until tick 200
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, Some(200)));

    let mut defender = Creep::new(
        ObjId::from_u64(10),
        "def",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    defender.hits = 15;
    defender.body[0].hits = 0;
    defender.body[1].hits = 15;
    defender.age_time = Some(1000);

    let mut enemy = Creep::new(
        ObjId::from_u64(11),
        "foe",
        U2,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Heal, BodyPartType::Move],
    );
    enemy.age_time = Some(1000);

    room.creeps.extend([defender, enemy]);

    let tick1 = vec![
        // U2 attack and heal under U1 safeMode -> both return ERR_NO_BODYPART
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Attack(ObjId::from_u64(10)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Heal(ObjId::from_u64(11)),
            },
        ),
        // U1 attacks U2 under U1 safeMode -> no hit-back damage!
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Attack(ObjId::from_u64(11)),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1]);
}

#[test]
fn world_parallel_multi_room_edge_exit_determinism() {
    let w1n1: RoomName = "W1N1".parse().unwrap();
    let w0n1: RoomName = "W0N1".parse().unwrap();

    let mut world = World::new(50);
    let mut r_left = RoomState::empty(w1n1, Terrain::plain());
    let mut traveler = Creep::new(
        ObjId::from_u64(42),
        "scout",
        U1,
        Pos::new(48, 25).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    traveler.age_time = Some(1500);
    r_left.creeps.push(traveler);

    world.insert_room(r_left);
    world.insert_room(RoomState::empty(w0n1, Terrain::plain()));

    let mut intents = BTreeMap::new();
    intents.insert(
        w1n1,
        vec![(
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(42),
                action: CreepAction::Move(Direction::Right),
            },
        )],
    );

    let report = world.step(&intents);
    assert_eq!(report.codes[&w1n1], vec![ErrorCode::Ok]);
    assert_eq!(world.time, 51);
    assert!(world.rooms[&w1n1].creeps.is_empty());
    assert_eq!(world.rooms[&w0n1].creeps.len(), 1);
    let arrived = &world.rooms[&w0n1].creeps[0];
    assert_eq!(arrived.pos, Pos::new(0, 25).unwrap());
    assert_eq!(arrived.fatigue, 0);
}

#[test]
fn diff_logistics_transfer_withdraw_pickup_rampart_and_ruin() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(10, 10).unwrap(), Some(U1), 2, None));

    // Container at (20,20) with 200 energy
    let mut cont_store = Store::with_general_capacity(CONTAINER_CAPACITY);
    cont_store.add(ResourceType::Energy, 200);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: cont_store,
        off: false,
        data: StructureData::Container { next_decay_time: 500 },
    });

    // Enemy storage at (25,20) under a closed U2 rampart -> U1 withdraw must fail with ERR_NOT_OWNER
    let mut enemy_store = Store::with_general_capacity(STORAGE_CAPACITY);
    enemy_store.add(ResourceType::Energy, 500);
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(25, 20).unwrap(),
        owner: Some(U2),
        hits: STORAGE_HITS,
        hits_max: STORAGE_HITS,
        store: enemy_store,
        off: false,
        data: StructureData::Storage,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(25, 20).unwrap(),
        owner: Some(U2),
        hits: 50_000,
        hits_max: 300_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });

    // Dropped pile at (22,20) with 80 energy (hauler has 50 cap -> leaves 30 which decays to 29!)
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(5),
        pos: Pos::new(22, 20).unwrap(),
        resource_type: ResourceType::Energy,
        amount: 80,
    });

    // Tombstone at (20,22) and Ruin at (21,22)
    let mut tomb_store = Store::default();
    tomb_store.add_unchecked(ResourceType::Energy, 35);
    room.tombstones.push(Tombstone {
        id: ObjId::from_u64(6),
        pos: Pos::new(20, 22).unwrap(),
        creep_id: ObjId::from_u64(99),
        creep_name: "dead".into(),
        creep_owner: U1,
        creep_body: vec![BodyPartType::Move],
        creep_ticks_to_live: Some(100),
        creep_saying: None,
        power_creep: None,
        death_time: 95,
        decay_time: 200,
        store: tomb_store,
    });
    let mut ruin_store = Store::default();
    ruin_store.add_unchecked(ResourceType::Energy, 40);
    room.ruins.push(Ruin {
        id: ObjId::from_u64(7),
        pos: Pos::new(21, 22).unwrap(),
        structure_id: ObjId::from_u64(98),
        structure_type: StructureType::Extension,
        structure_owner: Some(U2),
        structure_hits_max: 0,
        destroy_time: 95,
        decay_time: 200,
        store: ruin_store,
    });

    let mut c_pickup = Creep::new(
        ObjId::from_u64(10),
        "pick",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    c_pickup.age_time = Some(1000);

    let mut c_withdraw = Creep::new(
        ObjId::from_u64(11),
        "wdr",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
    );
    c_withdraw.age_time = Some(1000);

    let mut c_steal = Creep::new(
        ObjId::from_u64(12),
        "steal",
        U1,
        Pos::new(24, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    c_steal.age_time = Some(1000);

    // Upgrader adjacent to controller: transfer(controller, Energy) delegates to upgradeController!
    let mut c_xfer_ctrl = Creep::new(
        ObjId::from_u64(13),
        "xferCtrl",
        U1,
        Pos::new(10, 11).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    c_xfer_ctrl.store.add(ResourceType::Energy, 50);
    c_xfer_ctrl.age_time = Some(1000);

    room.creeps.extend([c_pickup, c_withdraw, c_steal, c_xfer_ctrl]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Pickup(ObjId::from_u64(5)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Withdraw {
                    target: ObjId::from_u64(6),
                    resource: ResourceType::Energy,
                    amount: Some(30),
                },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Withdraw {
                    target: ObjId::from_u64(3),
                    resource: ResourceType::Energy,
                    amount: Some(10),
                },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::Transfer {
                    target: ObjId::from_u64(1),
                    resource: ResourceType::Energy,
                    amount: None,
                },
            },
        ),
    ];

    // Tick 2: c_pickup transfers 25 energy to container; c_withdraw pulls from ruin
    let tick2 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Transfer {
                    target: ObjId::from_u64(2),
                    resource: ResourceType::Energy,
                    amount: Some(25),
                },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Withdraw {
                    target: ObjId::from_u64(7),
                    resource: ResourceType::Energy,
                    amount: None,
                },
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_work_build_complete_repair_dismantle_and_trample() {
    let mut terrain = Terrain::plain();
    // Swamp at (20,20) so built road gets 5x hits (25,000)!
    terrain.set(Pos::new(20, 20).unwrap(), TileTerrain::Swamp);
    let mut room = RoomState::empty("W1N1".parse().unwrap(), terrain);
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));

    // Nearly complete road construction site on swamp (progress 1495/1500)
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(2),
        pos: Pos::new(20, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 1495,
        progress_total: 1500,
        name: None,
    });

    // Site at (25,25) with progress 51 that U2 enemy will trample -> drops floor(51/2)=25 energy (decays to 24!)
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(3),
        pos: Pos::new(25, 25).unwrap(),
        owner: U1,
        structure_type: StructureType::Extension,
        progress: 51,
        progress_total: 3000,
        name: None,
    });

    // Damaged road at (21,21) for repair
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(21, 21).unwrap(),
        owner: None,
        hits: 4750,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 500 },
    });

    // Hostile extension at (30,30) with 40 hits and 50 energy -> dismantle destroys it & spawns Ruin with 50 energy!
    let mut ext_store = Store::with_resource_capacity(ResourceType::Energy, 50);
    ext_store.add(ResourceType::Energy, 50);
    room.structures.push(Structure {
        id: ObjId::from_u64(5),
        pos: Pos::new(30, 30).unwrap(),
        owner: Some(U2),
        hits: 40,
        hits_max: 1000,
        store: ext_store,
        off: false,
        data: StructureData::Extension,
    });

    let mut builder = Creep::new(
        ObjId::from_u64(10),
        "bld",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    builder.store.add(ResourceType::Energy, 50);
    builder.age_time = Some(1000);

    let mut repairer = Creep::new(
        ObjId::from_u64(11),
        "rep",
        U1,
        Pos::new(22, 21).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    repairer.store.add(ResourceType::Energy, 50);
    repairer.age_time = Some(1000);

    let mut dismantler = Creep::new(
        ObjId::from_u64(12),
        "dism",
        U1,
        Pos::new(30, 31).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    dismantler.age_time = Some(1000);

    let mut trampler = Creep::new(
        ObjId::from_u64(13),
        "tramp",
        U2,
        Pos::new(24, 25).unwrap(),
        &[BodyPartType::Move],
    );
    trampler.age_time = Some(1000);

    room.creeps.extend([builder, repairer, dismantler, trampler]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Build(ObjId::from_u64(2)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Repair(ObjId::from_u64(4)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Dismantle(ObjId::from_u64(5)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1]);
}

#[test]
fn diff_structures_built_this_tick_first_tick_the_next() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None));
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(2),
        pos: Pos::new(21, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::Extension,
        progress: 2999,
        progress_total: 3000,
        name: None,
    });
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(3),
        pos: Pos::new(19, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::Spawn,
        progress: 14_999,
        progress_total: 15_000,
        name: Some("Spawn2".into()),
    });
    let body = [BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move];
    let mut builder = Creep::new(ObjId::from_u64(10), "b", U1, Pos::new(20, 20).unwrap(), &body);
    builder.age_time = Some(1500);
    builder.store.add_unchecked(ResourceType::Energy, 50);
    room.creeps.push(builder);
    let build = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(10),
            action: CreepAction::Build(ObjId::from_u64(2)),
        },
    );
    let mut second = Creep::new(ObjId::from_u64(11), "s", U1, Pos::new(20, 21).unwrap(), &body);
    second.age_time = Some(1500);
    second.store.add_unchecked(ResourceType::Energy, 50);
    room.creeps.push(second);
    let build_spawn = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(11),
            action: CreepAction::Build(ObjId::from_u64(3)),
        },
    );
    // U2's creep finishes U1's rampart: built by a stranger to the controller, it caps at 0.
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(4),
        pos: Pos::new(22, 21).unwrap(),
        owner: U1,
        structure_type: StructureType::Rampart,
        progress: 0,
        progress_total: 1,
        name: None,
    });
    let mut stranger = Creep::new(ObjId::from_u64(12), "x", U2, Pos::new(22, 22).unwrap(), &body);
    stranger.age_time = Some(1500);
    stranger.store.add_unchecked(ResourceType::Energy, 50);
    room.creeps.push(stranger);
    let build_rampart = (
        U2,
        Intent::Creep {
            actor: ObjId::from_u64(12),
            action: CreepAction::Build(ObjId::from_u64(4)),
        },
    );
    // A storage, too early for RCL 2, keeps its capacity until its first tick.
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(6),
        pos: Pos::new(20, 23).unwrap(),
        owner: U1,
        structure_type: StructureType::Storage,
        progress: 29_999,
        progress_total: 30_000,
        name: None,
    });
    let mut keeper = Creep::new(ObjId::from_u64(15), "k", U1, Pos::new(20, 22).unwrap(), &body);
    keeper.age_time = Some(1500);
    keeper.store.add_unchecked(ResourceType::Energy, 50);
    room.creeps.push(keeper);
    let build_storage = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(15),
            action: CreepAction::Build(ObjId::from_u64(6)),
        },
    );
    // One creep finishes a container while another, standing on it, drops energy there.
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(5),
        pos: Pos::new(24, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::Container,
        progress: 4999,
        progress_total: 5000,
        name: None,
    });
    for (id, x) in [(13, 25), (14, 24)] {
        let mut c =
            Creep::new(ObjId::from_u64(id), format!("d{id}"), U1, Pos::new(x, 20).unwrap(), &body);
        c.age_time = Some(1500);
        c.store.add_unchecked(ResourceType::Energy, 50);
        room.creeps.push(c);
    }
    let build_container = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(13),
            action: CreepAction::Build(ObjId::from_u64(5)),
        },
    );
    let drop = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(14),
            action: CreepAction::Drop { resource: ResourceType::Energy, amount: Some(20) },
        },
    );
    // Official saves what it built as built: the extension unsized, the spawn unfilled, the
    // stranger's rampart capped at 0, the storage sized, the container without the energy
    // dropped into it.
    let ticks = [vec![build, build_spawn, build_rampart, build_storage, build_container, drop]];
    assert_parity(&room, 1000, &ticks);
}

#[test]
fn diff_renewing_a_creep_hatched_in_one_tick_ages_it_out() {
    // Ordered and hatched in the same tick, the creep first gets an `ageTime` in its tick after
    // next; renewed before that, it counts from 0, dies in its own tick and returns nothing.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 8, None));
    let mut store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    store.add(ResourceType::Energy, 300);
    let spawn = ObjId::from_u64(3);
    let spawn_pos = Pos::new(25, 25).unwrap();
    room.structures.push(Structure {
        id: spawn,
        pos: spawn_pos,
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store,
        off: false,
        data: StructureData::Spawn { name: "Spawn1".into(), spawning: None },
    });
    let operated = Effect { id: EffectId::PWR_OPERATE_SPAWN, level: 5, end_time: 1010 };
    room.effects.insert(spawn, SmallVec::from_slice(&[operated]));
    let order = SpawnAction::SpawnCreep {
        name: "baby".into(),
        body: vec![BodyPartType::Tough],
        directions: Some(SmallVec::from_slice(&[Direction::Top])),
        energy_structures: None,
    };
    let mut world = world_of(&room, 1000);
    step_room(
        &mut world,
        room.name,
        &[(U1, Intent::Spawn { actor: spawn, action: order.clone() })],
    );
    step_room(&mut world, room.name, &[]);
    let baby = world.rooms[&room.name].creeps[0].id;
    let baby = late_ref(&world.rooms[&room.name], baby).unwrap();
    let renew = Intent::Spawn { actor: spawn, action: SpawnAction::RenewCreep(baby) };
    let ticks = [
        vec![(U1, Intent::Spawn { actor: spawn, action: order })],
        vec![],
        vec![(U1, renew)],
        vec![],
    ];
    assert_parity(&room, 1000, &ticks);
}

#[test]
fn diff_tower_shot_passing_to_a_rampart_built_this_tick_is_lost() {
    // The creep walks onto its rampart site and finishes it; the tower's shot at the creep
    // passes to the new rampart, which has no `_id` yet, so only the energy is spent.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(19, 23).unwrap(), Some(U1), 8, None));
    let mut store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    store.add(ResourceType::Energy, 158);
    room.structures.push(Structure {
        id: ObjId::from_u64(9),
        pos: Pos::new(18, 25).unwrap(),
        owner: Some(U1),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store,
        off: false,
        data: StructureData::Tower,
    });
    let site = Pos::new(26, 29).unwrap();
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(0x21),
        pos: site,
        owner: U2,
        structure_type: StructureType::Rampart,
        progress: 0,
        progress_total: 1,
        name: None,
    });
    let body = [BodyPartType::Move, BodyPartType::Work, BodyPartType::Carry];
    let mut c = Creep::new(ObjId::from_u64(0x24), "c0", U2, Pos::new(26, 30).unwrap(), &body);
    c.age_time = Some(1500);
    c.store.add_unchecked(ResourceType::Energy, 27);
    room.creeps.push(c);
    let creep = ObjId::from_u64(0x24);
    let walk = (U2, Intent::Creep { actor: creep, action: CreepAction::Move(Direction::Top) });
    let build =
        (U2, Intent::Creep { actor: creep, action: CreepAction::Build(ObjId::from_u64(0x21)) });
    let shot =
        (U1, Intent::Tower { actor: ObjId::from_u64(9), action: TowerAction::Attack(creep) });
    assert_parity(&room, 1000, &[vec![walk], vec![build, shot]]);
}

/// A stranger's creep tramples a site onto a small pile at its foot.
fn trample_onto_a_pile(pile: u64, creep: u64) -> RoomState {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let tile = Pos::new(25, 20).unwrap();
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(5),
        pos: tile,
        owner: U1,
        structure_type: StructureType::Container,
        progress: 2024,
        progress_total: 5000,
        name: None,
    });
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(pile),
        pos: tile,
        resource_type: ResourceType::Energy,
        amount: 37,
    });
    let mut c = Creep::new(
        ObjId::from_u64(creep),
        "t",
        U2,
        Pos::new(25, 21).unwrap(),
        &[BodyPartType::Move],
    );
    c.age_time = Some(1500);
    room.creeps.push(c);
    room
}

#[test]
fn diff_piles_decay_in_creation_order_after_what_older_creeps_add() {
    let step = (
        U2,
        Intent::Creep { actor: ObjId::from_u64(20), action: CreepAction::Move(Direction::Top) },
    );
    // A pile newer than the creep decays with the 1012 trampled into it; an older one before.
    assert_parity(&trample_onto_a_pile(30, 20), 1000, &[vec![step.clone()]]);
    let step = (
        U2,
        Intent::Creep { actor: ObjId::from_u64(30), action: CreepAction::Move(Direction::Top) },
    );
    assert_parity(&trample_onto_a_pile(20, 30), 1000, &[vec![step]]);
    // A pile dropped by this tick's intents decays first, before an older creep swapping onto
    // the tile adds to it.
    let mut room = trample_onto_a_pile(30, 20);
    room.resources.clear();
    let mut dropper = Creep::new(
        ObjId::from_u64(40),
        "d",
        U1,
        Pos::new(25, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    dropper.age_time = Some(1500);
    dropper.store.add_unchecked(ResourceType::Energy, 2);
    room.creeps.push(dropper);
    let step = (
        U2,
        Intent::Creep { actor: ObjId::from_u64(20), action: CreepAction::Move(Direction::Top) },
    );
    let drop = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(40),
            action: CreepAction::Drop { resource: ResourceType::Energy, amount: Some(2) },
        },
    );
    let away = (
        U1,
        Intent::Creep { actor: ObjId::from_u64(40), action: CreepAction::Move(Direction::Bottom) },
    );
    assert_parity(&room, 1000, &[vec![step, drop, away]]);
}

#[test]
fn diff_mass_attack_spares_a_creep_older_than_the_rampart_it_breaks() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U2), 4, None));
    let tile = Pos::new(21, 20).unwrap();
    let mut sheltered = Creep::new(ObjId::from_u64(20), "old", U2, tile, &[BodyPartType::Move]);
    sheltered.age_time = Some(1500);
    room.creeps.push(sheltered);
    room.structures.push(Structure {
        id: ObjId::from_u64(30),
        pos: tile,
        owner: Some(U2),
        hits: 5,
        hits_max: RAMPART_HITS_MAX[4],
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 1100 },
    });
    let body = [BodyPartType::RangedAttack, BodyPartType::Move];
    let mut gunner = Creep::new(ObjId::from_u64(40), "g", U1, Pos::new(20, 20).unwrap(), &body);
    gunner.age_time = Some(1500);
    room.creeps.push(gunner);
    let volley =
        (U1, Intent::Creep { actor: ObjId::from_u64(40), action: CreepAction::RangedMassAttack });
    assert_parity(&room, 1000, &[vec![volley]]);
}

#[test]
fn diff_hostile_creep_spares_site_placed_the_same_tick() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 4, None));
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(2),
        pos: Pos::new(21, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 40,
        progress_total: 300,
        name: None,
    });
    for (id, x) in [(10, 20), (11, 30)] {
        let mut c = Creep::new(
            ObjId::from_u64(id),
            "tramp",
            U2,
            Pos::new(x, 20).unwrap(),
            &[BodyPartType::Move],
        );
        c.name = format!("tramp{id}").into();
        c.age_time = Some(1000);
        room.creeps.push(c);
    }
    let tick = vec![
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(31, 20).unwrap(),
                structure_type: StructureType::Rampart,
                name: None,
            }),
        ),
    ];
    assert_parity(&room, 100, &[tick]);
}

#[test]
fn diff_piles_created_after_a_same_tick_pile_vanishes_all_survive() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(28, 24).unwrap(), Some(U1), 2, None));
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(2),
        pos: Pos::new(18, 26).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 229,
        progress_total: 300,
        name: None,
    });
    let mut tomb_store = Store::default();
    tomb_store.add_unchecked(ResourceType::Energy, 151);
    room.tombstones.push(Tombstone {
        id: ObjId::from_u64(3),
        pos: Pos::new(22, 24).unwrap(),
        creep_id: ObjId::from_u64(99),
        creep_name: "dead".into(),
        creep_owner: U1,
        creep_body: vec![BodyPartType::Move],
        creep_ticks_to_live: Some(100),
        creep_saying: None,
        power_creep: None,
        death_time: 95,
        decay_time: 101,
        store: tomb_store,
    });
    let mut c =
        Creep::new(ObjId::from_u64(10), "c", U2, Pos::new(29, 24).unwrap(), &[BodyPartType::Carry]);
    c.store.add_unchecked(ResourceType::Hydroxide, 1);
    c.age_time = Some(1000);
    room.creeps.push(c);
    // The 1 OH pile decays away the tick it is dropped; the site refund and the tombstone
    // energy are inserted after it.
    let tick = vec![
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Drop { resource: ResourceType::Hydroxide, amount: None },
            },
        ),
        (U1, Intent::Room(RoomAction::RemoveConstructionSite(ObjId::from_u64(2)))),
    ];
    assert_parity(&room, 100, &[tick]);
}

#[test]
fn diff_keeper_guards_oldest_resource_in_range_not_closest() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    for (id, x) in [(5, 15), (8, 12)] {
        room.sources.push(Source {
            id: ObjId::from_u64(id),
            pos: Pos::new(x, 10).unwrap(),
            energy: 3000,
            energy_capacity: 3000,
            next_regeneration_time: None,
            invader_harvested: 0,
        });
    }
    let lair = ObjId::from_u64(2);
    let lair_pos = Pos::new(10, 10).unwrap();
    room.structures.push(Structure {
        id: lair,
        pos: lair_pos,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    let mut keeper = Creep::new(
        ObjId::from_u64(3),
        format!("Keeper{lair}"),
        UserId::SOURCE_KEEPER,
        lair_pos,
        &[BodyPartType::Move],
    );
    keeper.age_time = Some(1300);
    room.creeps.push(keeper);
    assert_parity(&room, 1000, &[vec![], vec![], vec![]]);
}

#[test]
fn diff_keeper_keeps_walking_its_cached_path_into_a_blocker() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.sources.push(Source {
        id: ObjId::from_u64(5),
        pos: Pos::new(17, 10).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    let lair = ObjId::from_u64(2);
    let lair_pos = Pos::new(12, 10).unwrap();
    room.structures.push(Structure {
        id: lair,
        pos: lair_pos,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    let mut keeper = Creep::new(
        ObjId::from_u64(3),
        format!("Keeper{lair}"),
        UserId::SOURCE_KEEPER,
        lair_pos,
        &[BodyPartType::Move],
    );
    keeper.age_time = Some(1300);
    room.creeps.push(keeper);
    let mut blocker = Creep::new(
        ObjId::from_u64(20),
        "blocker",
        U1,
        Pos::new(14, 11).unwrap(),
        &[BodyPartType::Move],
    );
    blocker.age_time = Some(1500);
    room.creeps.push(blocker);
    let step_in = vec![(
        U1,
        Intent::Creep { actor: ObjId::from_u64(20), action: CreepAction::Move(Direction::Top) },
    )];
    assert_parity(&room, 1000, &[vec![], step_in, vec![], vec![]]);
}

#[test]
fn diff_keeper_breaks_hits_ties_by_oldest_target() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let lair = ObjId::from_u64(2);
    room.structures.push(Structure {
        id: lair,
        pos: Pos::new(10, 10).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    let body = [BodyPartType::RangedAttack, BodyPartType::Move];
    let mut keeper = Creep::new(
        ObjId::from_u64(3),
        format!("Keeper{lair}"),
        UserId::SOURCE_KEEPER,
        Pos::new(11, 11).unwrap(),
        &body,
    );
    keeper.age_time = Some(1300);
    room.creeps.push(keeper);
    let mut creep = Creep::new(
        ObjId::from_u64(20),
        "young",
        U1,
        Pos::new(14, 11).unwrap(),
        &[BodyPartType::Move],
    );
    creep.age_time = Some(1500);
    room.creeps.push(creep);
    room.power_creeps.push(PowerCreep { hits: 100, ..operator(10, Pos::new(11, 14).unwrap()) });
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_power_creep_dying_on_a_container_leaves_its_store_in_the_tombstone() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));
    let pos = Pos::new(20, 20).unwrap();
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos,
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: Store::with_general_capacity(CONTAINER_CAPACITY),
        off: false,
        data: StructureData::Container { next_decay_time: 1500 },
    });
    let mut store = Store::with_general_capacity(POWER_CREEP_CARRY);
    store.add_unchecked(ResourceType::Ops, 70);
    room.power_creeps.push(PowerCreep { age_time: 1001, store, ..operator(10, pos) });
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_decay_times_left_out_decay_on_the_first_tick() {
    let doc = simd_json::json!({
        "time": 100,
        "users": { "u1": "p1" },
        "rooms": [{
            "name": "W1N1",
            "terrain": "0".repeat(2500),
            "objects": [
                { "type": "controller", "x": 5, "y": 5, "user": "u1", "level": 3, "progress": 0, "downgradeTime": 20000 },
                { "type": "road", "x": 10, "y": 10, "hits": 5000, "hitsMax": 5000 },
                { "type": "rampart", "x": 11, "y": 10, "user": "u1", "hits": 50000, "hitsMax": 3000000 },
                { "type": "container", "x": 12, "y": 10, "hits": 250000, "hitsMax": 250000, "store": {} }
            ]
        }]
    });
    let loaded = overtick_engine::screeps_json::load_screeps_world_json(&doc).unwrap();
    let room = &loaded.world.rooms[&"W1N1".parse().unwrap()];
    for s in &room.structures {
        if let StructureData::Road { next_decay_time }
        | StructureData::Rampart { next_decay_time, .. }
        | StructureData::Container { next_decay_time } = s.data
        {
            assert_eq!(next_decay_time, 0, "{:?}", s.structure_type());
        }
    }
    assert_parity(room, 100, &[vec![], vec![], vec![]]);
}

#[test]
fn diff_renew_of_an_empty_body_is_full() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));
    room.structures.push(make_spawn(2, Pos::new(20, 20).unwrap(), U1, "Spawn1", 300, false));
    let mut husk = Creep::new(ObjId::from_u64(10), "husk", U1, Pos::new(21, 20).unwrap(), &[]);
    husk.age_time = Some(200);
    room.creeps.push(husk);
    let renew = Intent::Spawn {
        actor: ObjId::from_u64(2),
        action: SpawnAction::RenewCreep(ObjId::from_u64(10)),
    };
    assert_parity(&room, 100, &[vec![(U1, renew)]]);
}

#[test]
fn diff_renew_keeps_capacity_of_unboosted_creep_with_broken_carry() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));
    room.structures.push(make_spawn(2, Pos::new(20, 20).unwrap(), U1, "Spawn1", 300, false));
    let mut c = Creep::new(
        ObjId::from_u64(10),
        "worn",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
    );
    c.body[0].hits = 0;
    c.body[1].hits = 0;
    c.hits = 100;
    c.store.add_unchecked(ResourceType::Energy, 77);
    c.age_time = Some(200);
    room.creeps.push(c);
    let tick = vec![(
        U1,
        Intent::Spawn {
            actor: ObjId::from_u64(2),
            action: SpawnAction::RenewCreep(ObjId::from_u64(10)),
        },
    )];
    assert_parity(&room, 100, &[tick]);
}

#[test]
fn diff_controller_upgrade_levelup_reserve_attack_and_downgrade() {
    // Part A: RCL 1 -> RCL 2 level-up, then enemy attackController sets upgradeBlocked + cuts downgradeTime
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 198,
            downgrade_time: Some(20_100),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    let mut upgrader = Creep::new(
        ObjId::from_u64(10),
        "upg",
        U1,
        Pos::new(20, 22).unwrap(),
        &[
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Carry,
            BodyPartType::Move,
        ],
    );
    upgrader.store.add(ResourceType::Energy, 50);
    upgrader.age_time = Some(1000);

    let mut attacker = Creep::new(
        ObjId::from_u64(11),
        "atk",
        U2,
        Pos::new(20, 19).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Claim, BodyPartType::Move],
    );
    attacker.age_time = Some(600);

    room.creeps.extend([upgrader, attacker]);

    let tick1 = vec![(
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(10),
            action: CreepAction::UpgradeController(ObjId::from_u64(1)),
        },
    )];
    // Tick 2: U2 attacks controller -> downgradeTime -= 600, upgradeBlocked = 101 + 1000 = 1101
    let tick2 = vec![(
        U2,
        Intent::Creep {
            actor: ObjId::from_u64(11),
            action: CreepAction::AttackController(ObjId::from_u64(1)),
        },
    )];
    // Tick 3: upgradeBlocked rejects upgrade (InvalidTarget) & second attack (Tired)
    let tick3 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::UpgradeController(ObjId::from_u64(1)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::AttackController(ObjId::from_u64(1)),
            },
        ),
    ];
    assert_parity(&room, 100, &[tick1, tick2, tick3]);

    // Part B: Neutral controller reserve + enemy attackController reducing reservation
    let mut neutral = RoomState::empty("W2N1".parse().unwrap(), Terrain::plain());
    neutral.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: Some(Reservation { user: U1, end_time: 150 }),
            sign: None,
        },
    });
    let mut reserver = Creep::new(
        ObjId::from_u64(10),
        "res",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Claim, BodyPartType::Move],
    );
    reserver.age_time = Some(600);
    let mut unreserver = Creep::new(
        ObjId::from_u64(11),
        "unres",
        U2,
        Pos::new(20, 19).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Move],
    );
    unreserver.age_time = Some(600);
    neutral.creeps.extend([reserver, unreserver]);

    let r_tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::ReserveController(ObjId::from_u64(1)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::AttackController(ObjId::from_u64(1)),
            },
        ),
    ];
    assert_parity(&neutral, 100, &[r_tick1]);
}

#[test]
fn diff_a_tower_call_at_another_room_replaces_the_one_here() {
    let (home, away): (RoomName, RoomName) = ("W1N1".parse().unwrap(), "W2N1".parse().unwrap());
    let at = |x, y| Pos::new(x, y).unwrap();
    let id = ObjId::from_u64;
    let creep = |n, name| {
        let mut c = Creep::new(id(n), name, U2, at(15, 10), &[BodyPartType::Move; 20]);
        c.age_time = Some(1500);
        c
    };
    let mut room = RoomState::empty(home, Terrain::plain());
    room.structures.push(make_controller(1, at(5, 5), Some(U1), 5, None));
    room.structures.push(make_tower(2, at(10, 10), U1, 500));
    room.creeps.push(creep(3, "here"));
    let mut other = RoomState::empty(away, Terrain::plain());
    other.creeps.push(creep(4, "there"));
    let mut start = world_of(&room, 100);
    start.insert_room(other);

    let attack = |n| TowerAction::Attack(id(n));
    for (last, hits) in [(attack(3), 1400), (attack(4), 2000), (TowerAction::Heal(id(4)), 2000)] {
        let batch = [attack(3), last.clone()]
            .map(|action| (U1, Intent::Tower { actor: id(2), action }))
            .to_vec();
        let rooms: BTreeMap<_, _> = [(home, batch)].into();
        let tick = WorldTick { room: rooms.clone(), global: Vec::new() };
        let official = run_world_oracle(&start, &[tick]);
        let foe = id(3).to_string();
        let objects = official["objects"].as_array().unwrap();
        let foe = objects.iter().find(|o| o.get_str("_id") == Some(&foe)).unwrap();
        let mut world = start.clone();
        world.step(&rooms);
        let ours = world.rooms[&home].creep(id(3)).unwrap().hits;
        assert_eq!((ours, foe["hits"].as_u64()), (hits, Some(hits.into())), "{last:?}");
    }
}

#[test]
fn diff_tower_attack_heal_repair_falloff_and_priority() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    // RCL 5 allows 2 towers; a 3rd farther tower is inactive (RclNotEnough)
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 5, None));
    room.structures.push(make_tower(2, Pos::new(10, 10).unwrap(), U1, 500));
    room.structures.push(make_tower(3, Pos::new(12, 10).unwrap(), U1, 500));
    room.structures.push(make_tower(4, Pos::new(40, 40).unwrap(), U1, 500));
    room.structures.push(Structure {
        id: ObjId::from_u64(5),
        pos: Pos::new(22, 10).unwrap(),
        owner: None,
        hits: 3000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 500 },
    });

    // Enemy at range 5 from tower 2 (full 600 dmg!)
    let mut foe_near = Creep::new(
        ObjId::from_u64(10),
        "foeNear",
        U2,
        Pos::new(15, 10).unwrap(),
        &[
            BodyPartType::Tough,
            BodyPartType::Tough,
            BodyPartType::Tough,
            BodyPartType::Tough,
            BodyPartType::Tough,
            BodyPartType::Tough,
            BodyPartType::Move,
        ],
    );
    foe_near.age_time = Some(1000);

    // Enemy at range 25 from tower 2 (clamped to 20 -> 150 dmg!)
    let mut foe_far = Creep::new(
        ObjId::from_u64(11),
        "foeFar",
        U2,
        Pos::new(35, 10).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Move],
    );
    foe_far.age_time = Some(1000);

    // Damaged friendly creep at range 12 from tower 3 -> healed (priority beats attack!)
    let mut hurt_ally = Creep::new(
        ObjId::from_u64(12),
        "ally",
        U1,
        Pos::new(24, 10).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move],
    );
    hurt_ally.hits = 100;
    hurt_ally.body[0].hits = 0;
    hurt_ally.body[1].hits = 0;
    hurt_ally.body[2].hits = 0;
    hurt_ally.body[3].hits = 100;
    hurt_ally.age_time = Some(1000);

    room.creeps.extend([foe_near, foe_far, hurt_ally]);

    // Tick 1: tower 2 attacks near foe (600); tower 3 issues heal + attack (heal wins!); tower 4 is inactive (RclNotEnough)
    let tick1 = vec![
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(2),
                action: TowerAction::Attack(ObjId::from_u64(10)),
            },
        ),
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(3),
                action: TowerAction::Attack(ObjId::from_u64(11)),
            },
        ),
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(3),
                action: TowerAction::Heal(ObjId::from_u64(12)),
            },
        ),
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(4),
                action: TowerAction::Attack(ObjId::from_u64(11)),
            },
        ),
    ];
    // Tick 2: tower 2 attacks far foe (150); tower 3 repairs road at range 10
    let tick2 = vec![
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(2),
                action: TowerAction::Attack(ObjId::from_u64(11)),
            },
        ),
        (
            U1,
            Intent::Tower {
                actor: ObjId::from_u64(3),
                action: TowerAction::Repair(ObjId::from_u64(5)),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_link_transfer_loss_cooldown_and_rampart_set_public() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 5, None));
    room.structures.push(make_link(2, Pos::new(10, 10).unwrap(), U1, 400, 0));
    room.structures.push(make_link(3, Pos::new(16, 10).unwrap(), U1, 100, 0));
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: 50_000,
        hits_max: 10_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });

    let mut enemy = Creep::new(
        ObjId::from_u64(10),
        "foe",
        U2,
        Pos::new(19, 20).unwrap(),
        &[BodyPartType::Move],
    );
    enemy.age_time = Some(1000);
    room.creeps.push(enemy);

    // Tick 1: link 2 -> link 3 (dist 6, amount 350 -> loss ceil(10.5)=11, cooldown = 6-1 = 5); rampart setPublic(true)
    let tick1 = vec![
        (
            U1,
            Intent::LinkTransfer {
                actor: ObjId::from_u64(2),
                target: ObjId::from_u64(3),
                amount: Some(350),
            },
        ),
        (U1, Intent::SetPublic { actor: ObjId::from_u64(4), is_public: true }),
    ];
    // Tick 2: link 2 transfer returns ERR_TIRED; enemy steps onto now-public rampart!
    let tick2 = vec![
        (
            U1,
            Intent::LinkTransfer {
                actor: ObjId::from_u64(2),
                target: ObjId::from_u64(3),
                amount: Some(10),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_spawn_renew_recycle_and_creep_pull_chain() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, None));
    room.structures.push(make_spawn(2, Pos::new(25, 25).unwrap(), U1, "Spawn1", 250, false));
    room.structures.push(make_spawn(3, Pos::new(30, 25).unwrap(), U1, "Spawn2", 250, false));

    let mut c_renew = Creep::new(
        ObjId::from_u64(10),
        "renewMe",
        U1,
        Pos::new(25, 26).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    c_renew.age_time = Some(500);

    let mut c_recycle = Creep::new(
        ObjId::from_u64(11),
        "recMe",
        U1,
        Pos::new(30, 26).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    c_recycle.age_time = Some(850);
    c_recycle.store.add(ResourceType::Energy, 0);

    // Puller (4 MOVE) pulls a 0-MOVE heavy creep (3 WORK) onto (11,10) while puller moves to (12,10)!
    let mut puller = Creep::new(
        ObjId::from_u64(12),
        "puller",
        U1,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Move, BodyPartType::Move, BodyPartType::Move, BodyPartType::Move],
    );
    puller.age_time = Some(1000);

    let mut heavy = Creep::new(
        ObjId::from_u64(13),
        "heavy",
        U1,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Work],
    );
    heavy.age_time = Some(1000);

    room.creeps.extend([c_renew, c_recycle, puller, heavy]);

    let tick1 = vec![
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::RenewCreep(ObjId::from_u64(10)),
            },
        ),
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(3),
                action: SpawnAction::RecycleCreep(ObjId::from_u64(11)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Pull(ObjId::from_u64(13)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::MoveToCreep(ObjId::from_u64(12)),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1]);
}

#[test]
fn diff_boost_with_a_negative_count_spares_the_last_parts() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 6, None));
    let acid = Some((ResourceType::CatalyzedUtriumAcid, 300));
    room.structures.push(make_lab(2, Pos::new(10, 10).unwrap(), U1, 2000, acid));
    room.structures.push(make_lab(3, Pos::new(20, 10).unwrap(), U1, 2000, acid));
    let body =
        [BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Move];
    for (id, x, name) in [(10, 11, "a"), (11, 21, "b")] {
        let mut c = Creep::new(ObjId::from_u64(id), name, U1, Pos::new(x, 10).unwrap(), &body);
        c.age_time = Some(1000);
        room.creeps.push(c);
    }
    let boost = |lab, target, count| {
        (
            U1,
            Intent::Lab {
                actor: ObjId::from_u64(lab),
                action: LabAction::BoostCreep {
                    target: ObjId::from_u64(target),
                    body_parts_count: Some(count),
                },
            },
        )
    };
    assert_parity(&room, 100, &[vec![boost(2, 10, -1), boost(3, 11, -5)]]);
}

#[test]
fn diff_lab_reactions_boost_unboost_and_boosted_combat() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 6, None));
    // 3 labs within range 2: lab 2 (U), lab 3 (H), lab 4 (empty output -> UH!)
    room.structures.push(make_lab(
        2,
        Pos::new(10, 10).unwrap(),
        U1,
        2000,
        Some((ResourceType::Utrium, 100)),
    ));
    room.structures.push(make_lab(
        3,
        Pos::new(12, 10).unwrap(),
        U1,
        2000,
        Some((ResourceType::Hydrogen, 100)),
    ));
    room.structures.push(make_lab(4, Pos::new(11, 11).unwrap(), U1, 2000, None));
    // Boost labs (need RCL 7 for 6 labs)
    if let Some(ctrl) = room.structure_mut(ObjId::from_u64(1))
        && let StructureData::Controller { ref mut level, .. } = ctrl.data
    {
        *level = 7;
    }
    room.structures.push(make_lab(
        5,
        Pos::new(15, 10).unwrap(),
        U1,
        2000,
        Some((ResourceType::CatalyzedUtriumAcid, 90)),
    ));
    room.structures.push(make_lab(
        6,
        Pos::new(18, 10).unwrap(),
        U1,
        2000,
        Some((ResourceType::CatalyzedGhodiumAlkalide, 90)),
    ));

    // U1 fighter adjacent to lab 5 (XUH2O boosts ATTACK 4x!)
    let mut fighter = Creep::new(
        ObjId::from_u64(10),
        "f",
        U1,
        Pos::new(16, 10).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Move],
    );
    fighter.age_time = Some(1000);

    // U2 tank adjacent to fighter (17, 10), pre-boosted with XGHO2 on 2 TOUGH parts (0.3x damage!)
    let mut tank = Creep::new(
        ObjId::from_u64(11),
        "tank",
        U2,
        Pos::new(17, 10).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move, BodyPartType::Move],
    );
    tank.body[0].boost = Some(ResourceType::CatalyzedGhodiumAlkalide);
    tank.body[1].boost = Some(ResourceType::CatalyzedGhodiumAlkalide);
    tank.age_time = Some(1000);

    // U1 creep adjacent to lab 6 to boost 1 TOUGH part, then unboost next tick!
    let mut tester = Creep::new(
        ObjId::from_u64(12),
        "tst",
        U1,
        Pos::new(19, 10).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move],
    );
    tester.age_time = Some(1000);

    room.creeps.extend([fighter, tank, tester]);

    // Tick 1: lab 4 runs U + H -> UH; lab 5 boosts fighter's 2 ATTACK parts; lab 6 boosts 1 TOUGH on tester
    let tick1 = vec![
        (
            U1,
            Intent::Lab {
                actor: ObjId::from_u64(4),
                action: LabAction::RunReaction {
                    lab1: ObjId::from_u64(2),
                    lab2: ObjId::from_u64(3),
                },
            },
        ),
        (
            U1,
            Intent::Lab {
                actor: ObjId::from_u64(5),
                action: LabAction::BoostCreep {
                    target: ObjId::from_u64(10),
                    body_parts_count: None,
                },
            },
        ),
        (
            U1,
            Intent::Lab {
                actor: ObjId::from_u64(6),
                action: LabAction::BoostCreep {
                    target: ObjId::from_u64(12),
                    body_parts_count: Some(1),
                },
            },
        ),
    ];

    // Tick 2: boosted fighter attacks XGHO2 tank (240 raw -> reduced by 0.3x tough!); lab 6 unboosts tester!
    let tick2 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Attack(ObjId::from_u64(11)),
            },
        ),
        (
            U1,
            Intent::Lab {
                actor: ObjId::from_u64(6),
                action: LabAction::UnboostCreep(ObjId::from_u64(12)),
            },
        ),
    ];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_mineral_extractor_harvest_and_boosted_work() {
    let mut terrain = Terrain::plain();
    terrain.set(Pos::new(21, 20).unwrap(), TileTerrain::Swamp);
    let mut room = RoomState::empty("W1N1".parse().unwrap(), terrain);
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 6, None));
    room.minerals.push(Mineral {
        id: ObjId::from_u64(2),
        pos: Pos::new(15, 15).unwrap(),
        mineral_type: ResourceType::Hydrogen,
        amount: 5000,
        density: 2,
        next_regeneration_time: None,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(15, 15).unwrap(),
        owner: Some(U1),
        hits: EXTRACTOR_HITS,
        hits_max: EXTRACTOR_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Extractor { cooldown: 0 },
    });

    // Mineral miner with UO-boosted WORK (3x) and ZO-boosted MOVE (2x fatigue cooldown)
    let mut miner = Creep::new(
        ObjId::from_u64(10),
        "min",
        U1,
        Pos::new(15, 16).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    miner.body[0].boost = Some(ResourceType::UtriumOxide);
    miner.body[2].boost = Some(ResourceType::ZynthiumOxide);
    miner.age_time = Some(1000);

    // Boosted swamp runner (1 WORK + 1 ZO-boosted MOVE -> 10 fatigue - 4 cooldown = 6 fatigue!)
    let mut runner = Creep::new(
        ObjId::from_u64(11),
        "run",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Work, BodyPartType::Move],
    );
    runner.body[1].boost = Some(ResourceType::ZynthiumOxide);
    runner.age_time = Some(1000);

    room.creeps.extend([miner, runner]);

    let tick1 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Harvest(ObjId::from_u64(2)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];
    // Tick 2: extractor is on cooldown (5) -> harvest returns ERR_TIRED!
    let tick2 = vec![(
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(10),
            action: CreepAction::Harvest(ObjId::from_u64(2)),
        },
    )];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_neutral_extractor_survives_and_serves_everyone() {
    let mut room = RoomState::empty("W5N5".parse().unwrap(), Terrain::plain());
    let pos = Pos::new(15, 15).unwrap();
    let [mineral, extractor, creep] = [2, 3, 10].map(ObjId::from_u64);
    room.minerals.push(Mineral {
        id: mineral,
        pos,
        mineral_type: ResourceType::Hydrogen,
        amount: 5000,
        density: 2,
        next_regeneration_time: None,
    });
    room.structures.push(Structure {
        id: extractor,
        pos,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Extractor { cooldown: 0 },
    });
    let body = [
        BodyPartType::Work,
        BodyPartType::Carry,
        BodyPartType::Attack,
        BodyPartType::RangedAttack,
        BodyPartType::Move,
    ];
    let mut raider = Creep::new(creep, "raider", U1, Pos::new(15, 16).unwrap(), &body);
    raider.age_time = Some(1000);
    raider.store.add_unchecked(ResourceType::Energy, 10);
    room.creeps.push(raider);

    let ticks = [
        CreepAction::Dismantle(extractor),
        CreepAction::Attack(extractor),
        CreepAction::RangedAttack(extractor),
        CreepAction::RangedMassAttack,
        CreepAction::Repair(extractor),
        CreepAction::Harvest(mineral),
    ]
    .map(|action| vec![(U1, Intent::Creep { actor: creep, action })]);
    assert_parity(&room, 100, &ticks);
}

#[test]
fn diff_room_intents_sites_destroy_and_controller_safemode_unclaim_sign() {
    let mut terrain = Terrain::plain();
    terrain.set(Pos::new(15, 15).unwrap(), TileTerrain::Swamp);
    let mut room = RoomState::empty("W1N1".parse().unwrap(), terrain);
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 3,
            progress: 0,
            downgrade_time: Some(20_100),
            safe_mode: None,
            safe_mode_available: 2,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    room.structures.push(make_extension(2, Pos::new(20, 20).unwrap(), U1, 50));
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(3),
        pos: Pos::new(22, 22).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 40,
        progress_total: 300,
        name: None,
    });

    let mut signer = Creep::new(
        ObjId::from_u64(10),
        "sig",
        U1,
        Pos::new(10, 11).unwrap(),
        &[BodyPartType::Move],
    );
    signer.age_time = Some(1000);
    room.creeps.push(signer);

    // Tick 1: create road site on swamp (1500), remove site 3 (drops 20 -> decays to 19),
    // destroy extension 2 (spawns Ruin with 50 energy), sign controller, activateSafeMode!
    let tick1 = vec![
        (
            U1,
            Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(15, 15).unwrap(),
                structure_type: StructureType::Road,
                name: None,
            }),
        ),
        (U1, Intent::Room(RoomAction::RemoveConstructionSite(ObjId::from_u64(3)))),
        (U1, Intent::Room(RoomAction::DestroyStructure(ObjId::from_u64(2)))),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::SignController {
                    target: ObjId::from_u64(1),
                    text: "overtick".into(),
                },
            },
        ),
        (
            U1,
            Intent::Controller {
                actor: ObjId::from_u64(1),
                action: ControllerAction::ActivateSafeMode,
            },
        ),
    ];

    // Tick 2: unclaim controller -> resets level/owner/progress/safeMode
    let tick2 = vec![(
        U1,
        Intent::Controller { actor: ObjId::from_u64(1), action: ControllerAction::Unclaim },
    )];

    assert_parity(&room, 100, &[tick1, tick2]);
}

#[test]
fn diff_activate_safe_mode_without_downgrade_time() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 4,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    let activate = vec![(
        U1,
        Intent::Controller {
            actor: ObjId::from_u64(1),
            action: ControllerAction::ActivateSafeMode,
        },
    )];
    assert_parity(&room, 100, &[activate]);
}

#[test]
fn diff_power_spawn_and_factory_production() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 8,
            progress: 0,
            downgrade_time: Some(200_100),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    let mut ps_store =
        Store::with_capacities(overtick_types::StoreCapacity::PerResource(smallvec::smallvec![
            (ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY),
            (ResourceType::Power, POWER_SPAWN_POWER_CAPACITY),
        ]));
    ps_store.add_unchecked(ResourceType::Energy, 120);
    ps_store.add_unchecked(ResourceType::Power, 3);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(12, 10).unwrap(),
        owner: Some(U1),
        hits: POWER_SPAWN_HITS,
        hits_max: POWER_SPAWN_HITS,
        store: ps_store,
        off: false,
        data: StructureData::PowerSpawn,
    });

    let mut fac_store = Store::with_general_capacity(FACTORY_CAPACITY);
    fac_store.add_unchecked(ResourceType::Energy, 1000);
    fac_store.add_unchecked(ResourceType::Utrium, 500);
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(14, 10).unwrap(),
        owner: Some(U1),
        hits: FACTORY_HITS,
        hits_max: FACTORY_HITS,
        store: fac_store,
        off: false,
        data: StructureData::Factory { level: 0, cooldown_time: 0 },
    });

    // Tick 1: processPower (120->70 energy, 3->2 power), factory invalid Power (InvalidArgs),
    // level-1 Composite on level-0 factory (InvalidTarget), and valid Battery (600 energy -> 50 battery, cd +10)
    let tick1 = vec![
        (U1, Intent::ProcessPower { actor: ObjId::from_u64(2) }),
        (U1, Intent::FactoryProduce { actor: ObjId::from_u64(3), resource: ResourceType::Power }),
        (
            U1,
            Intent::FactoryProduce { actor: ObjId::from_u64(3), resource: ResourceType::Composite },
        ),
        (U1, Intent::FactoryProduce { actor: ObjId::from_u64(3), resource: ResourceType::Battery }),
    ];
    // Tick 2: processPower again (70->20 energy, 2->1 power), factory on cooldown -> Tired
    let tick2 = vec![
        (U1, Intent::ProcessPower { actor: ObjId::from_u64(2) }),
        (
            U1,
            Intent::FactoryProduce { actor: ObjId::from_u64(3), resource: ResourceType::UtriumBar },
        ),
    ];
    // Tick 3: processPower fails NotEnough (only 20 energy left)
    let tick3 = vec![(U1, Intent::ProcessPower { actor: ObjId::from_u64(2) })];

    assert_parity(&room, 100, &[tick1, tick2, tick3]);
}

#[test]
fn diff_nuker_launch_and_nuke_detonation_impact() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 8,
            progress: 0,
            downgrade_time: Some(200_100),
            safe_mode: Some(5000),
            safe_mode_available: 1,
            safe_mode_cooldown: Some(10_000),
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    let mut nuker_store =
        Store::with_capacities(overtick_types::StoreCapacity::PerResource(smallvec::smallvec![
            (ResourceType::Energy, NUKER_ENERGY_CAPACITY),
            (ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY),
        ]));
    nuker_store.add_unchecked(ResourceType::Energy, NUKER_ENERGY_CAPACITY);
    nuker_store.add_unchecked(ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(12, 10).unwrap(),
        owner: Some(U1),
        hits: NUKER_HITS,
        hits_max: NUKER_HITS,
        store: nuker_store,
        off: false,
        data: StructureData::Nuker { cooldown_time: 0 },
    });

    // Spawn at (25, 25) protected by a 12M-HP Rampart (center takes 10M -> rampart survives at 2M, spawn unharmed)
    let mut spawn_store =
        Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    spawn_store.add_unchecked(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: "S1".into(), spawning: None },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(U1),
        hits: 12_000_000,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 200 },
    });
    // Storage at (26, 25) (range 1 splash = 5M) under a 4,995,000-HP Rampart -> 5000 overflow damages storage (10k -> 5k)!
    room.structures.push(Structure {
        id: ObjId::from_u64(5),
        pos: Pos::new(26, 25).unwrap(),
        owner: Some(U1),
        hits: STORAGE_HITS,
        hits_max: STORAGE_HITS,
        store: Store::with_general_capacity(STORAGE_CAPACITY),
        off: false,
        data: StructureData::Storage,
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(6),
        pos: Pos::new(26, 25).unwrap(),
        owner: Some(U1),
        hits: 4_995_000,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 200 },
    });
    // Unshielded Tower at (27, 27) (range 2 splash = 5M) -> destroyed with NO Ruin!
    room.structures.push(Structure {
        id: ObjId::from_u64(7),
        pos: Pos::new(27, 27).unwrap(),
        owner: Some(U1),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store: Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY),
        off: false,
        data: StructureData::Tower,
    });
    // Creep far away at (40, 40) -> STILL killed by room-wide nuke impact with NO Tombstone!
    let mut victim =
        Creep::new(ObjId::from_u64(8), "far", U1, Pos::new(40, 40).unwrap(), &[BodyPartType::Move]);
    victim.age_time = Some(1000);
    room.creeps.push(victim);

    // Construction site + dropped resource -> wiped by nuke!
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(9),
        pos: Pos::new(35, 35).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(10),
        pos: Pos::new(36, 36).unwrap(),
        resource_type: ResourceType::Energy,
        amount: 200,
    });

    // Incoming nuke scheduled to detonate on tick 101 (land_time = 102 -> detonates at 101, removed at 102!)
    room.nukes.push(Nuke {
        id: ObjId::from_u64(11),
        pos: Pos::new(25, 25).unwrap(),
        launch_room: "W1N0".parse().unwrap(),
        land_time: 102,
    });

    // Tick 100: out-of-range launchNuke -> NotInRange; valid launchNuke into W0N0 -> Ok (creates nuke & 100k cd)
    let tick100 = vec![
        (
            U1,
            Intent::LaunchNuke {
                actor: ObjId::from_u64(2),
                target_room: "W20N0".parse().unwrap(),
                target_pos: Pos::new(10, 10).unwrap(),
            },
        ),
        (
            U1,
            Intent::LaunchNuke {
                actor: ObjId::from_u64(2),
                target_room: "W0N0".parse().unwrap(),
                target_pos: Pos::new(30, 30).unwrap(),
            },
        ),
    ];
    // Tick 101 (detonation tick!): spawnCreep accepted synchronously by Game API, then cancelled by nukes/pretick!
    let tick101 = vec![(
        U1,
        Intent::Spawn {
            actor: ObjId::from_u64(3),
            action: SpawnAction::SpawnCreep {
                name: "doomed".into(),
                body: vec![BodyPartType::Move],
                directions: None,
                energy_structures: None,
            },
        },
    )];
    // Tick 102 (land_time): nuke object removed cleanly
    let tick102 = vec![];

    assert_parity(&room, 100, &[tick100, tick101, tick102]);
}

#[test]
fn diff_randomized_multi_tick_fuzzing() {
    // Deterministic SplitMix64 PRNG driving multi-user chaotic arena ticks against official @screeps/engine.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn pick(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    for seed in 0x5eed_0001u64..=0x5eed_000a {
        let mut rng = Rng(seed);
        let mut terrain = Terrain::plain();
        terrain.set(Pos::new(24, 24).unwrap(), TileTerrain::Swamp);
        terrain.set(Pos::new(26, 26).unwrap(), TileTerrain::Wall);
        let mut room = RoomState::empty("W0N0".parse().unwrap(), terrain);

        room.sources.push(Source {
            id: ObjId::from_u64(1),
            pos: Pos::new(23, 25).unwrap(),
            energy: 3000,
            energy_capacity: 3000,
            next_regeneration_time: None,
            invader_harvested: 0,
        });
        room.structures.push(Structure {
            id: ObjId::from_u64(2),
            pos: Pos::new(25, 23).unwrap(),
            owner: Some(U1),
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Controller {
                level: 2,
                progress: 0,
                downgrade_time: Some(10_100),
                safe_mode: None,
                safe_mode_available: 1,
                safe_mode_cooldown: None,
                upgrade_blocked: None,
                reservation: None,
                sign: None,
            },
        });
        let mut cont_store = Store::with_general_capacity(CONTAINER_CAPACITY);
        cont_store.add_unchecked(ResourceType::Energy, 400);
        room.structures.push(Structure {
            id: ObjId::from_u64(3),
            pos: Pos::new(25, 25).unwrap(),
            owner: None,
            hits: CONTAINER_HITS - 500,
            hits_max: CONTAINER_HITS,
            store: cont_store,
            off: false,
            data: StructureData::Container { next_decay_time: 150 },
        });
        room.sites.push(ConstructionSite {
            id: ObjId::from_u64(4),
            pos: Pos::new(24, 26).unwrap(),
            owner: U1,
            structure_type: StructureType::Road,
            progress: 0,
            progress_total: 300,
            name: None,
        });

        let creep_specs = [
            (ObjId::from_u64(10), "a1", U1, Pos::new(24, 25).unwrap()),
            (ObjId::from_u64(11), "a2", U1, Pos::new(25, 24).unwrap()),
            (ObjId::from_u64(12), "b1", U2, Pos::new(26, 25).unwrap()),
            (ObjId::from_u64(13), "b2", U2, Pos::new(25, 26).unwrap()),
        ];
        for (id, name, owner, pos) in creep_specs {
            let mut c = Creep::new(
                id,
                name,
                owner,
                pos,
                &[
                    BodyPartType::Work,
                    BodyPartType::Carry,
                    BodyPartType::Attack,
                    BodyPartType::RangedAttack,
                    BodyPartType::Heal,
                    BodyPartType::Move,
                    BodyPartType::Move,
                ],
            );
            c.store.add_unchecked(ResourceType::Energy, 25);
            c.age_time = Some(1000);
            room.creeps.push(c);
        }

        let targets = [
            ObjId::from_u64(1),
            ObjId::from_u64(2),
            ObjId::from_u64(3),
            ObjId::from_u64(4),
            ObjId::from_u64(10),
            ObjId::from_u64(11),
            ObjId::from_u64(12),
            ObjId::from_u64(13),
        ];

        let mut all_ticks = Vec::new();
        for _tick in 0..12 {
            let mut batch = Vec::new();
            for &(actor, _, owner, _) in &creep_specs {
                // Issue 1 move + 2 random actions per creep to stress conflict pruning & simultaneous resolution.
                let mv = if rng.pick(6) == 0 {
                    CreepAction::MoveToCreep(targets[4 + rng.pick(4)])
                } else {
                    CreepAction::Move(Direction::ALL[rng.pick(Direction::ALL.len())])
                };
                batch.push((owner, Intent::Creep { actor, action: mv }));
                for _ in 0..2 {
                    let target = targets[rng.pick(targets.len())];
                    let action = match rng.pick(14) {
                        0 => CreepAction::Harvest(target),
                        1 => CreepAction::Attack(target),
                        2 => CreepAction::RangedAttack(target),
                        3 => CreepAction::RangedMassAttack,
                        4 => CreepAction::Heal(target),
                        5 => CreepAction::RangedHeal(target),
                        6 => CreepAction::Build(target),
                        7 => CreepAction::Repair(target),
                        8 => CreepAction::UpgradeController(target),
                        9 => CreepAction::Transfer {
                            target,
                            resource: ResourceType::Energy,
                            amount: Some(10),
                        },
                        10 => CreepAction::Withdraw {
                            target,
                            resource: ResourceType::Energy,
                            amount: Some(10),
                        },
                        11 => CreepAction::Dismantle(target),
                        12 => CreepAction::Drop { resource: ResourceType::Energy, amount: Some(5) },
                        _ => CreepAction::Pull(target),
                    };
                    batch.push((owner, Intent::Creep { actor, action }));
                }
            }
            all_ticks.push(batch);
        }

        assert_parity(&room, 100, &all_ticks);
    }
}

#[test]
fn diff_keeper_lair_and_source_keeper_ai() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.sources.push(Source {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        energy: 4000,
        energy_capacity: 4000,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    // Lair with next_spawn_time = 102 -> spawns exact 50-part Source Keeper at tick 101!
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(21, 20).unwrap(),
        owner: Some(UserId::SOURCE_KEEPER),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: Some(102) },
    });
    // Second lair with no keeper and no timer -> schedules next_spawn_time = 100 + 300 = 400 on tick 100!
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(35, 35).unwrap(),
        owner: Some(UserId::SOURCE_KEEPER),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    // Two player creeps next to the spawned keeper at (21, 20):
    // range 1 + range 1 -> massDamage = 10 + 10 = 20 > 13 -> keeper uses melee (lowest hits) + rangedMassAttack!
    let mut p1 = Creep::new(
        ObjId::from_u64(10),
        "p1",
        U1,
        Pos::new(22, 20).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move, BodyPartType::Move],
    );
    p1.hits = 350;
    p1.age_time = Some(1000);
    let mut p2 = Creep::new(
        ObjId::from_u64(11),
        "p2",
        U1,
        Pos::new(21, 21).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move, BodyPartType::Move],
    );
    p2.hits = 400;
    p2.age_time = Some(1000);
    room.creeps.push(p1);
    room.creeps.push(p2);

    // Tick 100: lair 3 schedules timer (+300); tick 101: lair 2 spawns exact 50-part Keeper!
    assert_parity(&room, 100, &[vec![], vec![]]);

    // Also verify Source Keeper combat AI (known ID so EventLog objectId matches exact ID):
    let mut combat_room = room;
    let mut parts = Vec::with_capacity(50);
    parts.extend(std::iter::repeat_n(BodyPartType::Tough, 17));
    parts.extend(std::iter::repeat_n(BodyPartType::Move, 13));
    for _ in 0..10 {
        parts.push(BodyPartType::Attack);
        parts.push(BodyPartType::RangedAttack);
    }
    let mut keeper = Creep::new(
        ObjId::from_u64(50),
        format!("Keeper{}", ObjId::from_u64(2)),
        UserId::SOURCE_KEEPER,
        Pos::new(21, 20).unwrap(),
        &parts,
    );
    keeper.age_time = Some(1500);
    combat_room.creeps.push(keeper);
    assert_parity(&combat_room, 100, &[vec![]]);
}

#[test]
fn diff_invader_attacker_and_healer_ai() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 3,
            progress: 0,
            downgrade_time: Some(20_100),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    // Injured melee+ranged Invader adjacent to player target + Invader Healer adjacent to Invader.
    let mut inv_atk = Creep::new(
        ObjId::from_u64(10),
        "invAtk",
        UserId::INVADER,
        Pos::new(25, 25).unwrap(),
        &[BodyPartType::Attack, BodyPartType::RangedAttack, BodyPartType::Move, BodyPartType::Move],
    );
    inv_atk.hits = 350;
    inv_atk.age_time = Some(1000);

    let mut inv_heal = Creep::new(
        ObjId::from_u64(11),
        "invHeal",
        UserId::INVADER,
        Pos::new(24, 25).unwrap(),
        &[BodyPartType::Heal, BodyPartType::Move],
    );
    inv_heal.age_time = Some(1000);

    let mut player_creep = Creep::new(
        ObjId::from_u64(20),
        "def",
        U1,
        Pos::new(26, 25).unwrap(),
        &[BodyPartType::Tough, BodyPartType::Tough, BodyPartType::Move],
    );
    player_creep.age_time = Some(1000);

    room.creeps.push(inv_atk);
    room.creeps.push(inv_heal);
    room.creeps.push(player_creep);

    // 2 ticks: Invader attacker hits + shoots player creep; Invader healer heals injured attacker!
    assert_parity(&room, 100, &[vec![], vec![]]);
}

#[test]
fn diff_claim_controller_and_generate_safe_mode() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    let claimer_id = ObjId::from_u64(10);
    let mut claimer = Creep::new(
        claimer_id,
        "claimer",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Carry, BodyPartType::Move],
    );
    claimer.age_time = Some(600);

    let g_carrier_id = ObjId::from_u64(11);
    let mut g_carrier = Creep::new(
        g_carrier_id,
        "ghodium",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Carry; 20],
    );
    g_carrier.store.add(ResourceType::Ghodium, 1000);
    g_carrier.age_time = Some(1000);

    room.creeps.push(claimer);
    room.creeps.push(g_carrier);

    // Tick 0: claimController succeeds; generateSafeMode on neutral controller fails or succeeds?
    // Test claim on tick 0, then generateSafeMode on tick 1 (and not-enough-G on tick 2).
    assert_parity(
        &room,
        100,
        &[
            vec![(
                U1,
                Intent::Creep { actor: claimer_id, action: CreepAction::ClaimController(ctrl_id) },
            )],
            vec![
                (
                    U1,
                    Intent::Creep {
                        actor: claimer_id,
                        action: CreepAction::ClaimController(ctrl_id),
                    },
                ),
                (
                    U1,
                    Intent::Creep {
                        actor: g_carrier_id,
                        action: CreepAction::GenerateSafeMode(ctrl_id),
                    },
                ),
            ],
            vec![(
                U1,
                Intent::Creep {
                    actor: g_carrier_id,
                    action: CreepAction::GenerateSafeMode(ctrl_id),
                },
            )],
        ],
    );
}

#[test]
fn diff_lab_reverse_reaction_and_spawn_set_directions() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 8,
            progress: 0,
            downgrade_time: Some(200_000),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    let lab_src = ObjId::from_u64(20);
    let lab_out1 = ObjId::from_u64(21);
    let lab_out2 = ObjId::from_u64(22);

    let mut src_store = Store::with_resource_capacity(ResourceType::Energy, LAB_ENERGY_CAPACITY);
    src_store.set_resource_capacity(ResourceType::Hydroxide, LAB_MINERAL_CAPACITY);
    src_store.add(ResourceType::Hydroxide, 20);

    room.structures.push(Structure {
        id: lab_src,
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: LAB_HITS,
        hits_max: LAB_HITS,
        store: src_store,
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    room.structures.push(Structure {
        id: lab_out1,
        pos: Pos::new(21, 20).unwrap(),
        owner: Some(U1),
        hits: LAB_HITS,
        hits_max: LAB_HITS,
        store: Store::with_resource_capacity(ResourceType::Energy, LAB_ENERGY_CAPACITY),
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    room.structures.push(Structure {
        id: lab_out2,
        pos: Pos::new(20, 21).unwrap(),
        owner: Some(U1),
        hits: LAB_HITS,
        hits_max: LAB_HITS,
        store: Store::with_resource_capacity(ResourceType::Energy, LAB_ENERGY_CAPACITY),
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    });
    // Add PWR_OPERATE_LAB level 1 (+2 reaction amount -> 7 per reverseReaction)
    room.effects.insert(
        lab_src,
        SmallVec::from_slice(&[Effect { id: EffectId::PWR_OPERATE_LAB, level: 1, end_time: 500 }]),
    );

    let spawn_id = ObjId::from_u64(30);
    let mut spawn_store =
        Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    spawn_store.add(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    room.structures.push(Structure {
        id: spawn_id,
        pos: Pos::new(30, 30).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: "S1".into(), spawning: None },
    });

    let mut dirs = SmallVec::new();
    dirs.push(Direction::BottomRight);
    dirs.push(Direction::Right);
    dirs.push(Direction::BottomRight);

    // Tick 0: reverseReaction splits 7 OH -> 7 O + 7 H (or H + O) and Spawn starts 1-part creep (3 ticks).
    // Tick 1: reverseReaction is on cooldown (Tired); Spawn calls setDirections([BottomRight, Right, BottomRight]).
    // Tick 2-3: Creep is born onto BottomRight (31, 31)!
    assert_parity(
        &room,
        100,
        &[
            vec![
                (
                    U1,
                    Intent::Lab {
                        actor: lab_src,
                        action: LabAction::ReverseReaction { lab1: lab_out1, lab2: lab_out2 },
                    },
                ),
                (
                    U1,
                    Intent::Spawn {
                        actor: spawn_id,
                        action: SpawnAction::SpawnCreep {
                            name: "Scout".into(),
                            body: vec![BodyPartType::Move],
                            directions: None,
                            energy_structures: None,
                        },
                    },
                ),
            ],
            vec![
                (
                    U1,
                    Intent::Lab {
                        actor: lab_src,
                        action: LabAction::ReverseReaction { lab1: lab_out1, lab2: lab_out2 },
                    },
                ),
                (U1, Intent::Spawn { actor: spawn_id, action: SpawnAction::SetDirections(dirs) }),
            ],
            vec![],
            vec![],
        ],
    );
}

#[test]
fn diff_deposit_harvest_power_bank_hitback_and_portal_decay() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());

    // 1. Active deposit (pre-harvested to 2000 so cooldown = ceil(0.001 * 2005^1.2) = 10 > 1)
    let dep_id = ObjId::from_u64(1);
    room.deposits.push(Deposit {
        id: dep_id,
        pos: Pos::new(10, 10).unwrap(),
        deposit_type: ResourceType::Silicon,
        harvested: 2000,
        cooldown_time: 0,
        decay_time: 50_000,
    });
    // 2. Expiring deposit
    room.deposits.push(Deposit {
        id: ObjId::from_u64(2),
        pos: Pos::new(12, 10).unwrap(),
        deposit_type: ResourceType::Metal,
        harvested: 10,
        cooldown_time: 0,
        decay_time: 101,
    });

    let harvester_id = ObjId::from_u64(10);
    let mut harvester = Creep::new(
        harvester_id,
        "harv",
        U1,
        Pos::new(11, 10).unwrap(),
        &[
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Work,
            BodyPartType::Carry,
            BodyPartType::Move,
        ],
    );
    harvester.age_time = Some(1000);
    room.creeps.push(harvester);

    // 3. Low-HP PowerBank (will take melee hit + rangedMassAttack and break into a Ruin!)
    let pb_id = ObjId::from_u64(3);
    let mut pb_store = Store::default();
    pb_store.add_unchecked(ResourceType::Power, 5000);
    room.structures.push(Structure {
        id: pb_id,
        pos: Pos::new(25, 25).unwrap(),
        owner: None,
        hits: 80,
        hits_max: POWER_BANK_HITS,
        store: pb_store,
        off: false,
        data: StructureData::PowerBank { decay_time: 5000 },
    });
    // 4. Expiring PowerBank (decays cleanly without spawning a Ruin)
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(28, 25).unwrap(),
        owner: None,
        hits: POWER_BANK_HITS,
        hits_max: POWER_BANK_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::PowerBank { decay_time: 101 },
    });

    let melee_id = ObjId::from_u64(11);
    let mut melee = Creep::new(
        melee_id,
        "melee",
        U1,
        Pos::new(24, 25).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Move],
    );
    melee.age_time = Some(1000);
    room.creeps.push(melee);

    let ranger_id = ObjId::from_u64(12);
    let mut ranger = Creep::new(
        ranger_id,
        "ranger",
        U1,
        Pos::new(26, 25).unwrap(),
        &[BodyPartType::RangedAttack, BodyPartType::RangedAttack, BodyPartType::Move],
    );
    ranger.age_time = Some(1000);
    room.creeps.push(ranger);

    // 5. Expiring Portal + adjacent ConstructedWall at (x+1, y+1)
    room.structures.push(Structure {
        id: ObjId::from_u64(5),
        pos: Pos::new(35, 35).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Portal {
            destination_room: "W1N0".parse().unwrap(),
            destination_pos: Pos::new(20, 20).unwrap(),
            decay_time: Some(100),
            unstable_time: None,
        },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(6),
        pos: Pos::new(36, 36).unwrap(),
        owner: None,
        hits: 1000,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::wall(),
    });

    // Tick 100: harvest deposit (sets cooldown & decay), melee + rangedMassAttack break PowerBank,
    //           expiring deposit & powerBank vanish.
    // Tick 101: harvest deposit returns Tired; portal (decay_time 100 < 101) vanishes + removes (36,36) wall!
    assert_parity(
        &room,
        100,
        &[
            vec![
                (U1, Intent::Creep { actor: harvester_id, action: CreepAction::Harvest(dep_id) }),
                (U1, Intent::Creep { actor: melee_id, action: CreepAction::Attack(pb_id) }),
                (U1, Intent::Creep { actor: ranger_id, action: CreepAction::RangedMassAttack }),
            ],
            vec![(U1, Intent::Creep { actor: harvester_id, action: CreepAction::Harvest(dep_id) })],
        ],
    );
}

#[test]
fn diff_fortified_wall_immunity() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let wall_id = ObjId::from_u64(1);
    let rampart_id = ObjId::from_u64(2);
    room.structures.push(Structure {
        id: wall_id,
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 10_000,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::wall(),
    });
    room.structures.push(Structure {
        id: rampart_id,
        pos: Pos::new(22, 20).unwrap(),
        owner: Some(U2),
        hits: 10_000,
        hits_max: 1_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    // Wall is fortified until tick 101 (immune on tick 100, vulnerable on tick 101).
    room.effects.insert(
        wall_id,
        SmallVec::from_slice(&[Effect { id: EffectId::PWR_FORTIFY, level: 1, end_time: 101 }]),
    );
    // Rampart has INVULNERABILITY until tick 101.
    room.effects.insert(
        rampart_id,
        SmallVec::from_slice(&[Effect { id: EffectId::INVULNERABILITY, level: 1, end_time: 101 }]),
    );

    let atk_id = ObjId::from_u64(10);
    let mut atk = Creep::new(
        atk_id,
        "atk",
        U1,
        Pos::new(21, 20).unwrap(),
        &[
            BodyPartType::Attack,
            BodyPartType::RangedAttack,
            BodyPartType::Work,
            BodyPartType::Carry,
            BodyPartType::Move,
        ],
    );
    atk.age_time = Some(1000);
    room.creeps.push(atk);

    let dism_id = ObjId::from_u64(11);
    let mut dism = Creep::new(
        dism_id,
        "dism",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Work, BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    dism.age_time = Some(1000);
    room.creeps.push(dism);

    // Tick 100: both wall & rampart are immune (no hits lost, no energy gained from dismantle, no attack events).
    // Tick 101: effects expired -> attacks & dismantle damage normally!
    assert_parity(
        &room,
        100,
        &[
            vec![
                (U1, Intent::Creep { actor: atk_id, action: CreepAction::Attack(rampart_id) }),
                (U1, Intent::Creep { actor: atk_id, action: CreepAction::RangedMassAttack }),
                (U1, Intent::Creep { actor: dism_id, action: CreepAction::Dismantle(wall_id) }),
            ],
            vec![
                (U1, Intent::Creep { actor: atk_id, action: CreepAction::Attack(rampart_id) }),
                (U1, Intent::Creep { actor: dism_id, action: CreepAction::Dismantle(wall_id) }),
            ],
        ],
    );
}

#[test]
fn diff_portal_teleport_and_world_delivery() {
    let dest_room: RoomName = "W1N0".parse().unwrap();
    let dest_pos = Pos::new(15, 15).unwrap();
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(21, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Portal {
            destination_room: dest_room,
            destination_pos: dest_pos,
            decay_time: None,
            unstable_time: None,
        },
    });
    let creep_id = ObjId::from_u64(10);
    let mut creep =
        Creep::new(creep_id, "traveler", U1, Pos::new(20, 20).unwrap(), &[BodyPartType::Move]);
    creep.age_time = Some(1000);
    room.creeps.push(creep);

    let tick0 =
        vec![(U1, Intent::Creep { actor: creep_id, action: CreepAction::Move(Direction::Right) })];

    // 1. Differential parity against official @screeps/engine
    let oracle = run_oracle(&room, 100, std::slice::from_ref(&tick0));
    let mut rust_room = Room::from(room.clone());
    let (codes, outbox) = process_room(&mut rust_room, 100, &tick0);
    assert_eq!(codes, vec![ErrorCode::Ok]);
    assert!(rust_room.events.is_empty(), "portal teleport must not emit EVENT_EXIT");
    assert!(
        oracle["ticks"][0]["eventLog"].as_array().unwrap().is_empty(),
        "oracle portal teleport emitted unexpected event"
    );
    assert_eq!(outbox.exits.len(), 1);
    assert_eq!(outbox.exits[0].dest_room, dest_room);
    assert_eq!(outbox.exits[0].dest_pos, dest_pos);

    let oracle_creep =
        oracle["objects"].as_array().unwrap().iter().find(|o| o["type"] == "creep").unwrap();
    assert_eq!(oracle_creep["interRoom"]["room"], "W1N0");
    assert_eq!(oracle_creep["interRoom"]["x"], 15);
    assert_eq!(oracle_creep["interRoom"]["y"], 15);

    // 2. End-to-end multi-room World delivery
    let mut world = World::new(100);
    world.insert_room(room);
    world.insert_room(RoomState::empty(dest_room, Terrain::plain()));
    let mut intents = BTreeMap::new();
    intents.insert("W0N0".parse().unwrap(), tick0);
    world.step(&intents);

    assert!(world.rooms.get(&"W0N0".parse().unwrap()).unwrap().creeps.is_empty());
    let arrived = &world.rooms.get(&dest_room).unwrap().creeps;
    assert_eq!(arrived.len(), 1);
    assert_eq!(arrived[0].name, "traveler");
    assert_eq!(arrived[0].pos, dest_pos);
}

#[test]
fn diff_rcl8_boosted_upgrade_renew_overflow_rampart_site_and_exit_kill() {
    let rname: RoomName = "W0N0".parse().unwrap();
    let mut room = RoomState::empty(rname, Terrain::plain());
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 8,
            progress: 0,
            downgrade_time: Some(200_000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    // 1. RCL8 boosted upgrader with 20 XGH2O-boosted WORK parts -> must gain 15 + 15 = 30 (NOT 15 + 20 = 35)!
    let upgrader_id = ObjId::from_u64(10);
    let mut upgrader =
        Creep::new(upgrader_id, "up8", U1, Pos::new(21, 20).unwrap(), &[BodyPartType::Work; 20]);
    for p in &mut upgrader.body {
        p.boost = Some(ResourceType::CatalyzedGhodiumAcid);
    }
    upgrader.body.push(overtick_types::BodyPart::fresh(BodyPartType::Carry));
    upgrader.hits_max = (upgrader.body.len() as u32) * 100;
    upgrader.hits = upgrader.hits_max;
    upgrader.store = Store::with_general_capacity(50);
    upgrader.store.add(ResourceType::Energy, 50);
    upgrader.age_time = Some(1000);
    room.creeps.push(upgrader);

    // 2. Spawn renewing an XKH2O-boosted CARRY creep holding 180 energy -> strips boost, drops 130 energy!
    let spawn_id = ObjId::from_u64(2);
    let mut spawn_store =
        Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    spawn_store.add(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: spawn_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: "Sp1".into(), spawning: None },
    });
    let hauler_id = ObjId::from_u64(11);
    let mut hauler = Creep::new(
        hauler_id,
        "hauler",
        U1,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    hauler.body[0].boost = Some(ResourceType::CatalyzedKeaniumAcid);
    hauler.store = Store::with_general_capacity(200);
    hauler.store.add(ResourceType::Energy, 180);
    hauler.age_time = Some(200);
    room.creeps.push(hauler);

    // 3. Own Rampart construction site at (15, 15) must NOT block own creep moving onto it!
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(30),
        pos: Pos::new(15, 15).unwrap(),
        owner: U1,
        structure_type: StructureType::Rampart,
        progress: 0,
        progress_total: 1,
        name: None,
    });
    let walker_id = ObjId::from_u64(12);
    let mut walker =
        Creep::new(walker_id, "walker", U1, Pos::new(14, 15).unwrap(), &[BodyPartType::Move]);
    walker.age_time = Some(1000);
    room.creeps.push(walker);

    // 4. Container under U1's closed Rampart at (30, 30): U2 must NOT be able to withdraw!
    let cont_id = ObjId::from_u64(3);
    let mut cont_store = Store::with_general_capacity(CONTAINER_CAPACITY);
    cont_store.add(ResourceType::Energy, 500);
    room.structures.push(Structure {
        id: cont_id,
        pos: Pos::new(30, 30).unwrap(),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: cont_store,
        off: false,
        data: StructureData::Container { next_decay_time: 500 },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(4),
        pos: Pos::new(30, 30).unwrap(),
        owner: Some(U1),
        hits: 10_000,
        hits_max: overtick_types::constants::RAMPART_HITS_MAX[8],
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    let thief_id = ObjId::from_u64(13);
    let mut thief = Creep::new(
        thief_id,
        "thief",
        U2,
        Pos::new(31, 30).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    thief.age_time = Some(1000);
    room.creeps.push(thief);

    // 5. Exiting creep taking lethal damage on the exit tick dies in source room instead of escaping!
    let runner_id = ObjId::from_u64(14);
    let mut runner =
        Creep::new(runner_id, "runner", U1, Pos::new(1, 25).unwrap(), &[BodyPartType::Move]);
    runner.age_time = Some(1000);
    room.creeps.push(runner);
    let killer_id = ObjId::from_u64(15);
    let mut killer = Creep::new(
        killer_id,
        "killer",
        U2,
        Pos::new(2, 25).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack],
    );
    killer.age_time = Some(1000);
    room.creeps.push(killer);

    let tick0 = vec![
        (U1, Intent::Creep { actor: upgrader_id, action: CreepAction::UpgradeController(ctrl_id) }),
        (U1, Intent::Spawn { actor: spawn_id, action: SpawnAction::RenewCreep(hauler_id) }),
        (U1, Intent::Creep { actor: walker_id, action: CreepAction::Move(Direction::Right) }),
        (
            U2,
            Intent::Creep {
                actor: thief_id,
                action: CreepAction::Withdraw {
                    target: cont_id,
                    resource: ResourceType::Energy,
                    amount: Some(50),
                },
            },
        ),
        (U1, Intent::Creep { actor: runner_id, action: CreepAction::Move(Direction::Left) }),
        (U2, Intent::Creep { actor: killer_id, action: CreepAction::Attack(runner_id) }),
    ];

    assert_parity(&room, 100, std::slice::from_ref(&tick0));
    let mut after = Room::from(room);
    let (_codes, outbox) = process_room(&mut after, 100, &tick0);
    // Walker moved onto own Rampart construction site
    assert_eq!(after.creep(walker_id).unwrap().pos, Pos::new(15, 15).unwrap());
    // Thief blocked by hostile closed rampart over Container
    assert_eq!(after.creep(thief_id).unwrap().store.amount(ResourceType::Energy), 0);
    // Renewed hauler lost boost, dropped 130 overflow energy (decays by 1 to 129 same tick)
    assert_eq!(after.creep(hauler_id).unwrap().store.amount(ResourceType::Energy), 50);
    assert!(after.resources.iter().any(|r| r.pos == Pos::new(11, 10).unwrap() && r.amount == 129));
    // Runner died in source room despite stepping onto exit tile (no escape!)
    assert!(after.creep(runner_id).is_none());
    assert!(outbox.exits.is_empty());
    assert!(after.tombstones.iter().any(|t| t.creep_id == runner_id));
}

#[test]
fn gcl_claim_cap_structure_ticks_and_market_stage_order() {
    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");
    world.users.get_mut(&U1).unwrap().credits_milli = 10_000_000;
    world.users.get_mut(&U2).unwrap().credits_milli = 10_000_000;

    // Room 0 already claimed by U1 at RCL 1 (GCL 1 cap = 1 room): Wall hitsMax->0, Terminal cap->0, Ext cap->50.
    let mut room0 = RoomState::empty(r0, Terrain::plain());
    room0.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: Some(20_000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    let wall_id = ObjId::from_u64(2);
    room0.structures.push(Structure {
        id: wall_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: None,
        hits: 1000,
        hits_max: overtick_types::constants::WALL_HITS_MAX,
        store: Store::default(),
        off: false,
        data: StructureData::wall(),
    });
    let term_id = ObjId::from_u64(3);
    room0.structures.push(Structure {
        id: term_id,
        pos: Pos::new(11, 10).unwrap(),
        owner: Some(U1),
        hits: overtick_types::constants::TERMINAL_HITS,
        hits_max: overtick_types::constants::TERMINAL_HITS,
        store: Store::with_general_capacity(overtick_types::constants::TERMINAL_CAPACITY),
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    world.insert_room(room0);

    // Room 1 unowned controller + U1 claimer -> must fail with GclNotEnough!
    let mut room1 = RoomState::empty(r1, Terrain::plain());
    let ctrl1_id = ObjId::from_u64(10);
    room1.structures.push(Structure {
        id: ctrl1_id,
        pos: Pos::new(20, 20).unwrap(),
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 0,
            progress: 0,
            downgrade_time: None,
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    let claimer_id = ObjId::from_u64(11);
    room1.creeps.push(Creep::new(
        claimer_id,
        "claimer",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Move],
    ));
    world.insert_room(room1);

    let mut intents = BTreeMap::new();
    intents.insert(
        r1,
        vec![(
            U1,
            Intent::Creep { actor: claimer_id, action: CreepAction::ClaimController(ctrl1_id) },
        )],
    );
    let rep = world.step(&intents);
    assert_eq!(rep.codes[&r1], vec![ErrorCode::GclNotEnough]);
    assert_eq!(world.rooms[&r1].structure(ctrl1_id).unwrap().owner, None);
    // Tick handlers zeroed ConstructedWall hits_max (RCL 1) and Terminal capacity (RCL < 6)
    assert_eq!(world.rooms[&r0].structure(wall_id).unwrap().hits_max, 0);
    assert_eq!(
        world.rooms[&r0].structure(term_id).unwrap().store.capacity_for(ResourceType::Energy),
        None
    );
}

#[test]
fn diff_validation_order_mass_attack_rampart_and_mineral_regen() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(5, 5).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 6,
            progress: 0,
            downgrade_time: Some(50_000),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: Some(100), // exact time == 100 -> allowed!
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    // Deposit on cooldown at (30, 30); far creep at (20, 20) -> NotInRange before Tired!
    let dep_id = ObjId::from_u64(2);
    room.deposits.push(Deposit {
        id: dep_id,
        pos: Pos::new(30, 30).unwrap(),
        deposit_type: ResourceType::Mist,
        harvested: 100,
        cooldown_time: 120,
        decay_time: 50_000,
    });
    // Fortified rampart at (25, 25); far melee creep at (20, 20) -> InvalidTarget before NotInRange!
    let fort_rampart_id = ObjId::from_u64(3);
    room.structures.push(Structure {
        id: fort_rampart_id,
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(U2),
        hits: 10_000,
        hits_max: 10_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    room.effects.entry(fort_rampart_id).or_default().push(Effect {
        id: EffectId::PWR_FORTIFY,
        level: 1,
        end_time: 150,
    });
    // Lab with PWR_OPERATE_LAB (+2) at (10, 10) + input labs with only 5 mineral (< 7 needed!)
    let out_lab = ObjId::from_u64(4);
    let in_lab1 = ObjId::from_u64(5);
    let in_lab2 = ObjId::from_u64(6);
    room.structures.push(make_lab(out_lab.raw() as u64, Pos::new(10, 10).unwrap(), U1, 2000, None));
    room.structures.push(make_lab(
        in_lab1.raw() as u64,
        Pos::new(11, 10).unwrap(),
        U1,
        2000,
        Some((ResourceType::Hydrogen, 5)),
    ));
    room.structures.push(make_lab(
        in_lab2.raw() as u64,
        Pos::new(10, 11).unwrap(),
        U1,
        2000,
        Some((ResourceType::Oxygen, 5)),
    ));
    room.effects.entry(out_lab).or_default().push(Effect {
        id: EffectId::PWR_OPERATE_LAB,
        level: 1,
        end_time: 150,
    });
    // Fragile 1-HP enemy rampart at (21, 20) shielding enemy creep; U1 ranged attacker at (20, 20)
    let weak_rampart = ObjId::from_u64(7);
    room.structures.push(Structure {
        id: weak_rampart,
        pos: Pos::new(21, 20).unwrap(),
        owner: Some(U2),
        hits: 1,
        hits_max: 10_000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    let mut victim =
        Creep::new(ObjId::from_u64(8), "v1", U2, Pos::new(21, 20).unwrap(), &[BodyPartType::Move]);
    victim.age_time = Some(1000);
    room.creeps.push(victim);

    let mut actor = Creep::new(
        ObjId::from_u64(9),
        "a1",
        U1,
        Pos::new(20, 20).unwrap(),
        &[
            BodyPartType::Work,
            BodyPartType::Attack,
            BodyPartType::RangedAttack,
            BodyPartType::Carry,
        ],
    );
    actor.age_time = Some(1000);
    actor.store.add(ResourceType::Energy, 25);
    room.creeps.push(actor);

    // Depleted mineral regenerating at tick 100 with active PWR_REGEN_MINERAL
    let min_id = ObjId::from_u64(10);
    room.minerals.push(Mineral {
        id: min_id,
        pos: Pos::new(35, 35).unwrap(),
        mineral_type: ResourceType::Hydrogen,
        amount: 0,
        density: 2,
        next_regeneration_time: Some(101),
    });
    room.effects.entry(min_id).or_default().push(Effect {
        id: overtick_types::PowerId::RegenMineral.effect_id(),
        level: 1,
        end_time: 111, // (111 - 100 - 1) % 10 == 0 -> fires on regen tick 100!
    });

    let tick0 = vec![
        (U1, Intent::Creep { actor: ObjId::from_u64(9), action: CreepAction::Harvest(dep_id) }),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(9),
                action: CreepAction::Attack(fort_rampart_id),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(9),
                action: CreepAction::SignController { target: weak_rampart, text: "x".into() },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(9),
                action: CreepAction::Drop { resource: ResourceType::Energy, amount: Some(0) },
            },
        ),
        (U1, Intent::Creep { actor: ObjId::from_u64(9), action: CreepAction::RangedMassAttack }),
        (
            U1,
            Intent::Lab {
                actor: out_lab,
                action: LabAction::RunReaction { lab1: in_lab1, lab2: in_lab2 },
            },
        ),
        (U1, Intent::Controller { actor: ctrl_id, action: ControllerAction::ActivateSafeMode }),
    ];

    assert_parity(&room, 100, std::slice::from_ref(&tick0));
}

#[test]
fn diff_invader_fortification_breach_and_fresh_age_time() {
    // Verify:
    // 1. Invader walled off from a player creep falls through Pass 1 (incomplete) -> Pass 2
    //    (ignore_fortifications) and attacks/dismantles the blocking wall/rampart.
    // 2. Fresh Invader with `age_time: None` starts its TTL clock on tick 1.
    let mut terrain = Terrain::plain();
    for x in 20..=26u8 {
        for y in 20..=26u8 {
            if (x == 20 || x == 26 || y == 20 || y == 26) && !(x == 20 && y == 23) {
                terrain.set(Pos::new(x, y).unwrap(), TileTerrain::Wall);
            }
        }
    }
    let mut room = RoomState::empty("W0N0".parse().unwrap(), terrain);
    // Gate at (20, 23) sealed by a player rampart
    room.structures.push(Structure {
        id: ObjId::from_u64(50),
        pos: Pos::new(20, 23).unwrap(),
        owner: Some(U1),
        hits: 1000,
        hits_max: 10000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    // Player creep sealed inside the fortress at (23, 23)
    let mut target = Creep::new(
        ObjId::from_u64(60),
        "inside",
        U1,
        Pos::new(23, 23).unwrap(),
        &[BodyPartType::Move],
    );
    target.age_time = Some(1000);
    room.creeps.push(target);

    // Fresh Invader (age_time: None!) standing right outside the sealed rampart at (19, 23)
    let inv = Creep::new(
        ObjId::from_u64(70),
        "breacher",
        UserId::INVADER,
        Pos::new(19, 23).unwrap(),
        &[BodyPartType::Work, BodyPartType::Attack, BodyPartType::Move, BodyPartType::Move],
    );
    assert!(inv.age_time.is_none());
    room.creeps.push(inv);

    assert_parity(&room, 100, &[vec![], vec![]]);
}

#[test]
fn diff_spawn_birth_vacating_tile_and_actor_intent_order() {
    // 1. A creep vacating Direction::Top on a spawn's birth tick still blocks that tile in
    //    official `_born-creep.js`, so the newborn spawns at Direction::TopRight instead.
    // 2. When a user submits `spawn.spawnCreep` before `creep.transfer`, official `processor.js`
    //    executes the spawn drain before the transfer so transferred energy stays in the spawn.
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 3,
            progress: 0,
            downgrade_time: Some(20_100),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    let mut spawn_store = Store::with_resource_capacity(ResourceType::Energy, 300);
    spawn_store.add(ResourceType::Energy, 150);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(25, 10).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn {
            name: "Spawn1".into(),
            spawning: Some(overtick_types::SpawningCreep {
                name: "born1".into(),
                need_time: 3,
                spawn_time: 101,
                directions: Default::default(),
            }),
        },
    });
    let mut ext_store = Store::with_resource_capacity(ResourceType::Energy, 50);
    ext_store.add(ResourceType::Energy, 50);
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(26, 11).unwrap(),
        owner: Some(U1),
        hits: overtick_types::constants::EXTENSION_HITS,
        hits_max: overtick_types::constants::EXTENSION_HITS,
        store: ext_store,
        off: false,
        data: StructureData::Extension,
    });

    let mut spawning_creep = Creep::new(
        ObjId::from_u64(10),
        "born1",
        U1,
        Pos::new(25, 10).unwrap(),
        &[BodyPartType::Move],
    );
    spawning_creep.spawning = true;
    spawning_creep.age_time = None;

    let mut mover = Creep::new(
        ObjId::from_u64(11),
        "mover",
        U1,
        Pos::new(25, 9).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    mover.age_time = Some(1000);
    mover.store.add(ResourceType::Energy, 50);

    let mut hauler = Creep::new(
        ObjId::from_u64(12),
        "hauler",
        U1,
        Pos::new(24, 10).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    hauler.age_time = Some(1000);
    hauler.store.add(ResourceType::Energy, 50);

    room.creeps.extend([spawning_creep, mover, hauler]);

    // Tick 100: mover vacates (25, 9) while Spawn1 finishes `born1` -> `born1` must land at (26, 9).
    let tick0 = vec![(
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(11),
            action: CreepAction::Move(Direction::TopRight),
        },
    )];
    // Tick 101: Spawn1 issues SpawnCreep (cost 200) BEFORE hauler transfers 50 into Spawn1.
    // Spawn1 drains Spawn1 (150) + Ext (50), THEN hauler refills Spawn1 to 50 (+1 regen = 51).
    let tick1 = vec![
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: "born2".into(),
                    body: vec![BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
                    directions: None,
                    energy_structures: None,
                },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Transfer {
                    target: ObjId::from_u64(2),
                    resource: ResourceType::Energy,
                    amount: Some(50),
                },
            },
        ),
    ];

    assert_parity(&room, 100, &[tick0, tick1]);
}

#[test]
fn diff_disabled_invader_still_triggers_melee_hitback() {
    // Official `findAttack.js` line 101 sets an `attack` intent against its target even when
    // the Invader has 0 active ATTACK parts, triggering defender melee hit-back in `_damage.js`.
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let mut defender = Creep::new(
        ObjId::from_u64(10),
        "def",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Move],
    );
    defender.age_time = Some(1000);

    let mut inv = Creep::new(
        ObjId::from_u64(20),
        "inv",
        UserId::INVADER,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    inv.hits = 80;
    inv.body[0].hits = 0;
    inv.body[1].hits = 80;
    inv.age_time = Some(1000);

    room.creeps.extend([defender, inv]);
    assert_parity(&room, 100, &[vec![]]);
}

#[test]
fn diff_keeper_lair_timer_and_road_wearout_tick_after_damage_and_move() {
    // 1. Damaging a full-HP Source Keeper on tick 100 does not arm its lair's respawn timer
    //    until tick 101 (`nextSpawnTime = 101 + 300 = 401`) because `keeperLair` ticks before
    //    `creep` vitals settle in official `roomObjects` order.
    // 2. Stepping onto a road whose `nextDecayTime` drops below `time + 1` via `ROAD_WEAROUT`
    //    does not decay the road until the following tick.
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let lair_id = ObjId::from_u64(2);
    room.structures.push(Structure {
        id: lair_id,
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(UserId::SOURCE_KEEPER),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(11, 10).unwrap(),
        owner: None,
        hits: overtick_types::constants::ROAD_HITS,
        hits_max: overtick_types::constants::ROAD_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 103 },
    });

    let mut sk_body = Vec::with_capacity(50);
    sk_body.extend(std::iter::repeat_n(BodyPartType::Tough, 17));
    sk_body.extend(std::iter::repeat_n(BodyPartType::Move, 13));
    for _ in 0..10 {
        sk_body.push(BodyPartType::Attack);
        sk_body.push(BodyPartType::RangedAttack);
    }
    let sk = Creep::new(
        ObjId::from_u64(10),
        format!("Keeper{lair_id}"),
        UserId::SOURCE_KEEPER,
        Pos::new(20, 20).unwrap(),
        &sk_body,
    );
    let mut attacker = Creep::new(
        ObjId::from_u64(11),
        "atk",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    attacker.age_time = Some(1000);

    let mut walker = Creep::new(
        ObjId::from_u64(12),
        "walk",
        U1,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move, BodyPartType::Move, BodyPartType::Move, BodyPartType::Move],
    );
    walker.age_time = Some(1000);

    room.creeps.extend([sk, attacker, walker]);

    let tick0 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Attack(ObjId::from_u64(10)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];
    assert_parity(&room, 100, &[tick0, vec![]]);
}

#[test]
fn diff_build_visibility_controller_downgrade_and_claim_attack() {
    // 1. Completing a wall site in intents immediately blocks a creep trying to step onto it
    //    on the same tick, and completing a spawn regens +1 energy on its completion tick.
    // 2. Controller downgrade 1->0 stops spawn regen on the same tick and switches container
    //    decay timer to unowned (100 ticks).
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(Structure {
        id: ObjId::from_u64(1),
        pos: Pos::new(5, 5).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: Some(101),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    room.structures.push(make_spawn(2, Pos::new(10, 10).unwrap(), U1, "S1", 0, false));
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(12, 10).unwrap(),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: Store::with_general_capacity(CONTAINER_CAPACITY),
        off: false,
        data: StructureData::Container { next_decay_time: 101 },
    });
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(4),
        pos: Pos::new(20, 20).unwrap(),
        owner: U1,
        structure_type: StructureType::ConstructedWall,
        progress: 0,
        progress_total: 1,
        name: None,
    });

    let mut builder = Creep::new(
        ObjId::from_u64(10),
        "bld",
        U1,
        Pos::new(20, 21).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    );
    builder.store.add(ResourceType::Energy, 10);
    builder.age_time = Some(1000);

    let mut walker = Creep::new(
        ObjId::from_u64(11),
        "wlk",
        U1,
        Pos::new(19, 20).unwrap(),
        &[BodyPartType::Move],
    );
    walker.age_time = Some(1000);

    room.creeps.extend([builder, walker]);

    let tick0 = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Build(ObjId::from_u64(4)),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Move(Direction::Right),
            },
        ),
    ];
    assert_parity(&room, 100, &[tick0, vec![]]);

    // Same-tick claimController + attackController (downgradeTime unset -> immediate downgrade).
    let mut room2 = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room2.structures.push(make_controller(1, Pos::new(10, 10).unwrap(), None, 0, None));
    let mut claimer = Creep::new(
        ObjId::from_u64(10),
        "clm",
        U1,
        Pos::new(10, 11).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Move],
    );
    claimer.age_time = Some(1000);
    let mut attacker = Creep::new(
        ObjId::from_u64(11),
        "atk",
        U2,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Claim, BodyPartType::Move],
    );
    attacker.age_time = Some(1000);
    room2.creeps.extend([claimer, attacker]);

    let claim_and_attack = vec![
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::ClaimController(ObjId::from_u64(1)),
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::AttackController(ObjId::from_u64(1)),
            },
        ),
    ];
    assert_parity(&room2, 100, &[claim_and_attack, vec![]]);
}

#[test]
fn diff_safe_mode_birth_over_hostile_dead_puller_and_room_intent_phases() {
    // 1. In safe mode the owner's creep is born onto a hostile's tile; without it the exit is shut.
    // 2. Puller suiciding after `pull` still allows 0-MOVE pulled creep to move and keep fatigue.
    // 3. Room intents run `createConstructionSite` before `removeConstructionSite`.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, Some(20_000)));
    let mut sp = make_spawn(2, Pos::new(10, 10).unwrap(), U1, "S1", 300, false);
    if let StructureData::Spawn { ref mut spawning, .. } = sp.data {
        *spawning = Some(overtick_types::SpawningCreep {
            name: "born".into(),
            need_time: 3,
            spawn_time: 101,
            directions: smallvec::smallvec![Direction::Right],
        });
    }
    room.structures.push(sp);
    // Wall off all other 7 directions around (10,10), leaving only the hostile's tile (11,10).
    let mut next_id = 30u64;
    for dir in Direction::ALL {
        if dir == Direction::Right {
            continue;
        }
        let pos = Pos::new(10, 10).unwrap().step(dir).unwrap();
        room.structures.push(Structure {
            id: ObjId::from_u64(next_id),
            pos,
            owner: None,
            hits: overtick_types::constants::WALL_HITS,
            hits_max: overtick_types::constants::WALL_HITS_MAX,
            store: Store::default(),
            off: false,
            data: StructureData::wall(),
        });
        next_id += 1;
    }

    let mut baby = Creep::new(
        ObjId::from_u64(10),
        "born",
        U1,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Move],
    );
    baby.spawning = true;
    let mut hostile = Creep::new(
        ObjId::from_u64(11),
        "foe",
        U2,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Move],
    );
    hostile.age_time = Some(1000);

    let mut puller = Creep::new(
        ObjId::from_u64(12),
        "puller",
        U1,
        Pos::new(25, 25).unwrap(),
        &[BodyPartType::Move],
    );
    puller.age_time = Some(1000);
    let mut pulled = Creep::new(
        ObjId::from_u64(13),
        "pulled",
        U1,
        Pos::new(24, 25).unwrap(),
        &[BodyPartType::Work],
    );
    pulled.age_time = Some(1000);

    room.creeps.extend([baby, hostile, puller, pulled]);
    room.sites.push(ConstructionSite {
        id: ObjId::from_u64(50),
        pos: Pos::new(30, 30).unwrap(),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });

    let tick0 = vec![
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Move(Direction::Right),
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(12),
                action: CreepAction::Pull(ObjId::from_u64(13)),
            },
        ),
        (U1, Intent::Creep { actor: ObjId::from_u64(12), action: CreepAction::Suicide }),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::MoveToCreep(ObjId::from_u64(12)),
            },
        ),
        // Submit Remove before Create on same tile: official runs Create first (fails), then Remove.
        (U1, Intent::Room(RoomAction::RemoveConstructionSite(ObjId::from_u64(50)))),
        (
            U1,
            Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(30, 30).unwrap(),
                structure_type: StructureType::Container,
                name: None,
            }),
        ),
    ];

    assert_parity(&room, 100, std::slice::from_ref(&tick0));

    let mut unsafe_room = room;
    unsafe_room.structures[0] = make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None);
    assert_parity(&unsafe_room, 100, &[vec![], vec![]]);
}

#[test]
fn diff_transfer_abort_own_tombstone_rampart_overflow_and_powerbank_half_hitback() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 3, Some(20_000)));
    room.structures.push(make_spawn(2, Pos::new(10, 10).unwrap(), U1, "S1", 0, false));
    // Enemy closed rampart over U1's own tombstone at (15, 15).
    room.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(15, 15).unwrap(),
        owner: Some(U2),
        hits: 5000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 500 },
    });
    let mut tomb_store = Store::default();
    tomb_store.add_unchecked(ResourceType::Energy, 40);
    room.tombstones.push(Tombstone {
        id: ObjId::from_u64(4),
        pos: Pos::new(15, 15).unwrap(),
        creep_id: ObjId::from_u64(99),
        creep_name: "fallen".into(),
        creep_owner: U1,
        creep_body: vec![BodyPartType::Move],
        creep_ticks_to_live: Some(100),
        creep_saying: None,
        power_creep: None,
        death_time: 99,
        decay_time: 150,
        store: tomb_store,
    });
    // PowerBank at range 3 from a 3-RANGED_ATTACK attacker (deals 3 dmg -> 1.5 hit-back).
    let mut pb_store = Store::default();
    pb_store.add_unchecked(ResourceType::Power, 500);
    room.structures.push(Structure {
        id: ObjId::from_u64(5),
        pos: Pos::new(30, 30).unwrap(),
        owner: None,
        hits: 10_000,
        hits_max: 10_000,
        store: pb_store,
        off: false,
        data: StructureData::PowerBank { decay_time: 5000 },
    });

    let mut dropper = Creep::new(
        ObjId::from_u64(10),
        "drp",
        U1,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    dropper.store.add(ResourceType::Energy, 30);
    dropper.age_time = Some(1000);

    let mut scavenger = Creep::new(
        ObjId::from_u64(11),
        "scv",
        U1,
        Pos::new(15, 16).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    scavenger.age_time = Some(1000);

    // Creep holding K and L taking damage to lose 1 CARRY -> must drop K before L (RESOURCES_ALL).
    let mut mule = Creep::new(
        ObjId::from_u64(12),
        "mule",
        U1,
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
    );
    mule.store.add(ResourceType::Lemergium, 50);
    mule.store.add(ResourceType::Keanium, 50);
    mule.age_time = Some(1000);

    let mut hitter = Creep::new(
        ObjId::from_u64(13),
        "hit",
        U2,
        Pos::new(21, 20).unwrap(),
        &[
            BodyPartType::Attack,
            BodyPartType::Attack,
            BodyPartType::Attack,
            BodyPartType::Attack,
            BodyPartType::Move,
        ],
    );
    hitter.age_time = Some(1000);

    let mut pb_ranger = Creep::new(
        ObjId::from_u64(14),
        "pbr",
        U1,
        Pos::new(33, 30).unwrap(),
        &[
            BodyPartType::RangedAttack,
            BodyPartType::RangedAttack,
            BodyPartType::RangedAttack,
            BodyPartType::Move,
        ],
    );
    pb_ranger.age_time = Some(1000);

    room.creeps.extend([dropper, scavenger, mule, hitter, pb_ranger]);

    let tick0 = vec![
        // Drop 20 leaving 10, then transfer 25 -> must abort (requested > held).
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Drop { resource: ResourceType::Energy, amount: Some(20) },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(10),
                action: CreepAction::Transfer {
                    target: ObjId::from_u64(2),
                    resource: ResourceType::Energy,
                    amount: Some(25),
                },
            },
        ),
        // Withdraw from own tombstone under enemy closed rampart -> succeeds!
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(11),
                action: CreepAction::Withdraw {
                    target: ObjId::from_u64(4),
                    resource: ResourceType::Energy,
                    amount: Some(20),
                },
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(13),
                action: CreepAction::Attack(ObjId::from_u64(12)),
            },
        ),
        // Range-3 RMA with 3 RANGED_ATTACK parts -> 3 dmg on PowerBank -> 1.5 hit-back.
        (U1, Intent::Creep { actor: ObjId::from_u64(14), action: CreepAction::RangedMassAttack }),
    ];

    assert_parity(&room, 100, std::slice::from_ref(&tick0));
}

#[test]
fn diff_invader_adjacent_chase_and_ranged_wall_restraint() {
    // 1. Adjacent melee Invader steps into a retreating defender's vacated tile (`range: 0`).
    // 2. Pure ranged Invader surrounded by walls does NOT attack blocking walls.
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let mut inv_melee = Creep::new(
        ObjId::from_u64(10),
        "inv_m",
        UserId::INVADER,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    inv_melee.age_time = Some(1000);
    let mut defender = Creep::new(
        ObjId::from_u64(11),
        "def",
        U1,
        Pos::new(11, 10).unwrap(),
        &[BodyPartType::Move, BodyPartType::Move],
    );
    defender.age_time = Some(1000);

    // Box in a pure ranged Invader at (30, 30) with constructedWalls.
    let mut inv_ranged = Creep::new(
        ObjId::from_u64(12),
        "inv_r",
        UserId::INVADER,
        Pos::new(30, 30).unwrap(),
        &[BodyPartType::RangedAttack, BodyPartType::Move],
    );
    inv_ranged.age_time = Some(1000);
    for (wall_id, dir) in (30u64..).zip(Direction::ALL) {
        let pos = Pos::new(30, 30).unwrap().step(dir).unwrap();
        room.structures.push(Structure {
            id: ObjId::from_u64(wall_id),
            pos,
            owner: None,
            hits: 1000,
            hits_max: overtick_types::constants::WALL_HITS_MAX,
            store: Store::default(),
            off: false,
            data: StructureData::wall(),
        });
    }

    room.creeps.extend([inv_melee, defender, inv_ranged]);

    let tick0 = vec![(
        U1,
        Intent::Creep { actor: ObjId::from_u64(11), action: CreepAction::Move(Direction::Right) },
    )];
    assert_parity(&room, 100, &[tick0, vec![]]);
}

#[test]
fn diff_phase4_downgrade_remainder_link_abort_frozen_amount_and_ruin_cleanup() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    // RCL 3 controller with tiny downgradeTime = 100 (so 20 CLAIM parts = 6000 subtraction
    // drives downgradeTime deeply negative and must carry remainder across downgrade!).
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 3,
            progress: 100,
            downgrade_time: Some(100),
            safe_mode: None,
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });

    // Two links: link1 starts with 100 energy, requests transferEnergy(link2, 100),
    // but a creep withdraws 50 from link1 BEFORE link1 transfers -> link1 has 50 < 100 -> ABORT!
    let link1 = ObjId::from_u64(2);
    let link2 = ObjId::from_u64(3);
    let mut l1_store = Store::with_resource_capacity(ResourceType::Energy, 800);
    l1_store.add(ResourceType::Energy, 100);
    room.structures.push(Structure {
        id: link1,
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: 1000,
        hits_max: 1000,
        store: l1_store,
        off: false,
        data: StructureData::Link { cooldown: 0 },
    });
    room.structures.push(Structure {
        id: link2,
        pos: Pos::new(25, 20).unwrap(),
        owner: Some(U1),
        hits: 1000,
        hits_max: 1000,
        store: Store::with_resource_capacity(ResourceType::Energy, 800),
        off: false,
        data: StructureData::Link { cooldown: 0 },
    });

    // Storage to destroy (verify Ruin.store capacity reset & effect cleanup)
    let storage_id = ObjId::from_u64(4);
    let mut st_store = Store::with_general_capacity(overtick_types::constants::STORAGE_CAPACITY);
    st_store.add(ResourceType::Energy, 200);
    room.structures.push(Structure {
        id: storage_id,
        pos: Pos::new(30, 30).unwrap(),
        owner: Some(U1),
        hits: 100,
        hits_max: 10_000,
        store: st_store,
        off: false,
        data: StructureData::Storage,
    });
    room.effects.insert(
        storage_id,
        smallvec::smallvec![overtick_types::Effect {
            id: overtick_types::PowerId::OperateStorage.effect_id(),
            level: 1,
            end_time: 500,
        }],
    );

    // U2 attacker on controller with 20 CLAIM parts -> 6000 downgrade subtraction
    let claimer = ObjId::from_u64(10);
    let mut claim_body = vec![BodyPartType::Claim; 20];
    claim_body.push(BodyPartType::Move);
    let mut c_claim = Creep::new(claimer, "c_claim", U2, Pos::new(11, 10).unwrap(), &claim_body);
    c_claim.age_time = Some(500);

    // U1 creep withdraws 50 from link1 before link1 executes transfer(100)
    let withdrawer = ObjId::from_u64(11);
    let mut c_wd = Creep::new(
        withdrawer,
        "c_wd",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
    );
    c_wd.age_time = Some(500);

    // U1 creep A gives 40 energy to creep B; creep B started with 10 energy and transfers omitted amount to link2.
    // Official pre-freezes creep B's omitted transfer to 10 (not 50)!
    let giver = ObjId::from_u64(12);
    let mut c_give = Creep::new(
        giver,
        "c_give",
        U1,
        Pos::new(24, 19).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    c_give.age_time = Some(500);
    c_give.store.add(ResourceType::Energy, 40);

    let relay = ObjId::from_u64(13);
    let mut c_relay = Creep::new(
        relay,
        "c_relay",
        U1,
        Pos::new(24, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
    );
    c_relay.age_time = Some(500);
    c_relay.store.add(ResourceType::Energy, 10);

    // U2 dismantler destroys storage
    let killer = ObjId::from_u64(14);
    let mut c_kill = Creep::new(
        killer,
        "c_kill",
        U2,
        Pos::new(31, 30).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack, BodyPartType::Attack],
    );
    c_kill.age_time = Some(500);

    room.creeps.extend([c_claim, c_wd, c_give, c_relay, c_kill]);

    let tick0 = vec![
        (
            U1,
            Intent::Creep {
                actor: withdrawer,
                action: CreepAction::Withdraw {
                    target: link1,
                    resource: ResourceType::Energy,
                    amount: Some(50),
                },
            },
        ),
        (U1, Intent::LinkTransfer { actor: link1, target: link2, amount: Some(100) }),
        (
            U1,
            Intent::Creep {
                actor: giver,
                action: CreepAction::Transfer {
                    target: relay,
                    resource: ResourceType::Energy,
                    amount: Some(40),
                },
            },
        ),
        (
            U1,
            Intent::Creep {
                actor: relay,
                action: CreepAction::Transfer {
                    target: link2,
                    resource: ResourceType::Energy,
                    amount: None,
                },
            },
        ),
        (U2, Intent::Creep { actor: claimer, action: CreepAction::AttackController(ctrl_id) }),
        (U2, Intent::Creep { actor: killer, action: CreepAction::Attack(storage_id) }),
    ];

    assert_parity(&room, 100, std::slice::from_ref(&tick0));

    // Also verify post-tick invariants directly: storage effects cleared & ruin store capacity reset to 0.
    let mut r_check = Room::from(room.clone());
    overtick_engine::processor::process_room(&mut r_check, 100, &tick0);
    assert!(!r_check.effects.contains_key(&storage_id));
    let ruin = r_check.ruins.iter().find(|r| r.structure_id == storage_id).unwrap();
    assert_eq!(ruin.store.capacity_for(ResourceType::Energy), None);
    assert_eq!(ruin.store.free_for(ResourceType::Energy), 0);
}

#[test]
fn validate_create_site_and_claim_order_match_official() {
    use overtick_engine::validate::{IntentValidationCtx, validate_intent};

    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U2),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 2,
            progress: 0,
            downgrade_time: Some(5000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    // Even with 100 existing sites (Full), official checks InvalidArgs / NotOwner / RclNotEnough / InvalidTarget FIRST!
    let mut site_counts = BTreeMap::new();
    site_counts.insert(U1, 100);
    let mut capped = std::collections::BTreeSet::new();
    capped.insert(U1);
    let ctx = IntentValidationCtx::with_world_limits(
        std::collections::BTreeSet::new(),
        capped,
        site_counts,
    );

    assert_eq!(
        validate_intent(
            &room,
            100,
            U1,
            &Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(20, 20).unwrap(),
                structure_type: StructureType::Controller,
                name: None,
            }),
            &ctx,
        ),
        Err(ErrorCode::InvalidArgs)
    );
    assert_eq!(
        validate_intent(
            &room,
            100,
            U1,
            &Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(20, 20).unwrap(),
                structure_type: StructureType::Road,
                name: None,
            }),
            &ctx,
        ),
        Err(ErrorCode::NotOwner)
    );
    // U2 owns RCL 2 room: Storage requires RCL 4 -> RclNotEnough; Road on edge -> InvalidTarget
    assert_eq!(
        validate_intent(
            &room,
            100,
            U2,
            &Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(20, 20).unwrap(),
                structure_type: StructureType::Storage,
                name: None,
            }),
            &ctx,
        ),
        Err(ErrorCode::RclNotEnough)
    );
    assert_eq!(
        validate_intent(
            &room,
            100,
            U2,
            &Intent::Room(RoomAction::CreateConstructionSite {
                pos: Pos::new(0, 20).unwrap(),
                structure_type: StructureType::Road,
                name: None,
            }),
            &ctx,
        ),
        Err(ErrorCode::InvalidTarget)
    );
    // ClaimController checks GclNotEnough BEFORE InvalidTarget/NoBodypart/NotInRange
    let c_id = ObjId::from_u64(9);
    room.creeps.push(Creep::new(
        c_id,
        "no_claim",
        U1,
        Pos::new(30, 30).unwrap(),
        &[BodyPartType::Move],
    ));
    assert_eq!(
        validate_intent(
            &room,
            100,
            U1,
            &Intent::Creep {
                actor: c_id,
                action: CreepAction::ClaimController(ObjId::from_u64(999)),
            },
            &ctx,
        ),
        Err(ErrorCode::GclNotEnough)
    );
}

#[test]
fn diff_audit_tower_dual_power_withdraw_lab_spawn_empty_opts_and_nuke_ruin_order() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let ctrl_id = ObjId::from_u64(1);
    room.structures.push(Structure {
        id: ctrl_id,
        pos: Pos::new(5, 5).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 8,
            progress: 0,
            downgrade_time: Some(50_000),
            safe_mode: Some(200),
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    // Tower with BOTH PWR_OPERATE_TOWER L4 (1.4x) and PWR_DISRUPT_TOWER L2 (0.8x):
    // Official sequential: Math.floor((600 * 1.4) * 0.8) = 672 (not 600 * (1.4 * 0.8) = 671).
    let tower_id = ObjId::from_u64(2);
    let mut t_store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    t_store.add(ResourceType::Energy, 500);
    room.structures.push(Structure {
        id: tower_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store: t_store,
        off: false,
        data: StructureData::Tower,
    });
    room.effects.insert(
        tower_id,
        smallvec::smallvec![
            Effect { id: EffectId::PWR_OPERATE_TOWER, level: 4, end_time: 200 },
            Effect { id: EffectId::PWR_DISRUPT_TOWER, level: 2, end_time: 200 },
        ],
    );
    let mut target = Creep::new(
        ObjId::from_u64(3),
        "tank",
        U2,
        Pos::new(13, 10).unwrap(),
        &[BodyPartType::Tough; 10],
    );
    target.age_time = Some(1000);
    room.creeps.push(target);

    // Lab bound to Hydrogen: withdraw Oxygen must return ERR_INVALID_TARGET (-7)
    let lab_id = ObjId::from_u64(4);
    room.structures.push(make_lab(
        lab_id.raw() as u64,
        Pos::new(20, 20).unwrap(),
        U1,
        1000,
        Some((ResourceType::Hydrogen, 100)),
    ));
    let mut hauler = Creep::new(
        ObjId::from_u64(5),
        "h1",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    hauler.age_time = Some(1000);
    room.creeps.push(hauler);

    // Enemy creep trying withdraw on storeless Controller under U1 safeMode -> InvalidTarget (-7), not NotOwner (-1)
    let mut enemy = Creep::new(
        ObjId::from_u64(6),
        "e1",
        U2,
        Pos::new(6, 5).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    );
    enemy.age_time = Some(1000);
    room.creeps.push(enemy);

    // Spawn with 300 energy: explicit empty energy_structures -> NotEnough; explicit empty directions -> InvalidArgs
    let spawn_id = ObjId::from_u64(7);
    let mut s_store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    s_store.add(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: spawn_id,
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: s_store,
        off: false,
        data: StructureData::Spawn { name: "Spawn1".into(), spawning: None },
    });

    // Expiring ruin (decay_time = 101 -> expires on tick 100) on a Container outside nuke 5x5 blast zone,
    // with nuke landing on tick 100 (land_time = 101): nuke destroys the ruin BEFORE it can dump into Container!
    // A nuke is launched 50 000 ticks before it lands, so it is older (lower id) than any ruin.
    let cont_id = ObjId::from_u64(8);
    room.structures.push(Structure {
        id: cont_id,
        pos: Pos::new(40, 40).unwrap(),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: Store::with_general_capacity(CONTAINER_CAPACITY),
        off: false,
        data: StructureData::Container { next_decay_time: 500 },
    });
    let mut ruin_store = Store::default();
    ruin_store.add_unchecked(ResourceType::Energy, 500);
    room.ruins.push(Ruin {
        id: ObjId::from_u64(10),
        pos: Pos::new(40, 40).unwrap(),
        structure_id: ObjId::from_u64(90),
        structure_type: StructureType::Storage,
        structure_owner: Some(U1),
        structure_hits_max: STORAGE_HITS,
        destroy_time: 50,
        decay_time: 101,
        store: ruin_store,
    });
    room.nukes.push(Nuke {
        id: ObjId::from_u64(9),
        pos: Pos::new(30, 30).unwrap(),
        launch_room: "W2N1".parse().unwrap(),
        land_time: 101,
    });

    let tick0 = vec![
        (U1, Intent::Tower { actor: tower_id, action: TowerAction::Attack(ObjId::from_u64(3)) }),
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(5),
                action: CreepAction::Withdraw {
                    target: lab_id,
                    resource: ResourceType::Oxygen,
                    amount: Some(10),
                },
            },
        ),
        (
            U2,
            Intent::Creep {
                actor: ObjId::from_u64(6),
                action: CreepAction::Withdraw {
                    target: ctrl_id,
                    resource: ResourceType::Energy,
                    amount: Some(10),
                },
            },
        ),
        (
            U1,
            Intent::Spawn {
                actor: spawn_id,
                action: SpawnAction::SpawnCreep {
                    name: "c_empty_es".into(),
                    body: vec![BodyPartType::Move],
                    directions: None,
                    energy_structures: Some(vec![]),
                },
            },
        ),
        (
            U1,
            Intent::Spawn {
                actor: spawn_id,
                action: SpawnAction::SpawnCreep {
                    name: "c_empty_dir".into(),
                    body: vec![BodyPartType::Move],
                    directions: Some(SmallVec::new()),
                    energy_structures: None,
                },
            },
        ),
    ];

    assert_parity(&room, 100, &[tick0]);
}

#[test]
fn world_audit_global_names_novice_gcl_nuke_expiry_intershard_and_sk_raids() {
    use overtick_types::{
        GlobalIntent, MarketAction, OrderType, RoomStatusKind, constants::GCL_NOVICE,
    };

    let mut world = World::new(100);
    world.register_user(U1, "p1");
    world.register_user(U2, "p2");
    if let Some(u) = world.users.get_mut(&U1) {
        u.gcl = 100_000_000; // GCL > 5
        u.credits_milli = 10_000_000;
        u.resources.insert(ResourceType::Pixel, 10);
    }
    if let Some(u) = world.users.get_mut(&U2) {
        u.credits_milli = 10_000_000;
    }

    // 3 already-claimed rooms for U1 + 1 novice room to test GCL_NOVICE cap in step_world
    let mut rooms_vec = Vec::new();
    for i in 0..=GCL_NOVICE {
        let rn = RoomName::from_coords(i as i16, -1);
        let mut r = RoomState::empty(rn, Terrain::plain());
        r.structures.push(Structure {
            id: ObjId::from_u64(100 + u64::from(i)),
            pos: Pos::new(5, 5).unwrap(),
            owner: (i < GCL_NOVICE).then_some(U1),
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Controller {
                level: if i < GCL_NOVICE { 8 } else { 0 },
                progress: 0,
                downgrade_time: (i < GCL_NOVICE).then_some(50_000),
                safe_mode: None,
                safe_mode_available: 0,
                safe_mode_cooldown: None,
                upgrade_blocked: None,
                reservation: None,
                sign: None,
            },
        });
        if i == 0 {
            let mut st = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
            st.add(ResourceType::Energy, 300);
            r.structures.push(Structure {
                id: ObjId::from_u64(200),
                pos: Pos::new(10, 10).unwrap(),
                owner: Some(U1),
                hits: SPAWN_HITS,
                hits_max: SPAWN_HITS,
                store: st,
                off: false,
                data: StructureData::Spawn { name: "Spawn1".into(), spawning: None },
            });
            let mut c = Creep::new(
                ObjId::from_u64(201),
                "DupName",
                U1,
                Pos::new(12, 12).unwrap(),
                &[BodyPartType::Move],
            );
            c.age_time = Some(1000);
            r.creeps.push(c);
        } else if i == 1 {
            let mut st = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
            st.add(ResourceType::Energy, 300);
            r.structures.push(Structure {
                id: ObjId::from_u64(202),
                pos: Pos::new(10, 10).unwrap(),
                owner: Some(U1),
                hits: SPAWN_HITS,
                hits_max: SPAWN_HITS,
                store: st,
                off: false,
                data: StructureData::Spawn { name: "Spawn2".into(), spawning: None },
            });
            // Player-built permanent wall at inner ring x=1 + newbie wall at x=0
            r.structures.push(Structure {
                id: ObjId::from_u64(203),
                pos: Pos::new(1, 25).unwrap(),
                owner: None,
                hits: 1000,
                hits_max: overtick_types::constants::WALL_HITS_MAX,
                store: Store::default(),
                off: false,
                data: StructureData::wall(),
            });
            r.structures.push(Structure {
                id: ObjId::from_u64(204),
                pos: Pos::new(0, 25).unwrap(),
                owner: None,
                hits: 1000,
                hits_max: overtick_types::constants::WALL_HITS_MAX,
                store: Store::default(),
                off: false,
                data: StructureData::ConstructedWall { decay_time: Some(100), newbie_wall: true },
            });
            let mut n_store = Store::with_capacities(overtick_types::StoreCapacity::PerResource(
                smallvec::smallvec![
                    (ResourceType::Energy, NUKER_ENERGY_CAPACITY),
                    (ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY),
                ],
            ));
            n_store.add(ResourceType::Energy, NUKER_ENERGY_CAPACITY);
            n_store.add(ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY);
            r.structures.push(Structure {
                id: ObjId::from_u64(205),
                pos: Pos::new(20, 20).unwrap(),
                owner: Some(U1),
                hits: NUKER_HITS,
                hits_max: NUKER_HITS,
                store: n_store,
                off: false,
                data: StructureData::Nuker { cooldown_time: 0 },
            });
        } else if i == GCL_NOVICE {
            let mut claimer = Creep::new(
                ObjId::from_u64(210),
                "claimer",
                U1,
                Pos::new(6, 5).unwrap(),
                &[BodyPartType::Claim, BodyPartType::Move],
            );
            claimer.age_time = Some(1000);
            r.creeps.push(claimer);
        }
        world.insert_room(r);
        rooms_vec.push(rn);
    }
    // Room 3 is active Novice (end_time = 200); Room 1 is expiring Novice (end_time == 100)
    world.set_room_status(rooms_vec[3], RoomStatusKind::Novice, Some(200));
    world.set_room_status(rooms_vec[1], RoomStatusKind::Novice, Some(100));

    let mut intents = BTreeMap::new();
    intents.insert(
        rooms_vec[1],
        vec![
            // Duplicate creep name from room 0 -> NameExists
            (
                U1,
                Intent::Spawn {
                    actor: ObjId::from_u64(202),
                    action: SpawnAction::SpawnCreep {
                        name: "DupName".into(),
                        body: vec![BodyPartType::Move],
                        directions: None,
                        energy_structures: None,
                    },
                },
            ),
            // Duplicate spawn site name from room 0 -> InvalidArgs
            (
                U1,
                Intent::Room(RoomAction::CreateConstructionSite {
                    pos: Pos::new(15, 15).unwrap(),
                    structure_type: StructureType::Spawn,
                    name: Some("Spawn1".into()),
                }),
            ),
            // Launch nuke at expiring Novice room (time == end_time == 100) -> delivered, not dropped!
            (
                U1,
                Intent::LaunchNuke {
                    actor: ObjId::from_u64(205),
                    target_room: rooms_vec[1],
                    target_pos: Pos::new(25, 25).unwrap(),
                },
            ),
        ],
    );
    intents.insert(
        rooms_vec[3],
        vec![(
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(210),
                action: CreepAction::ClaimController(ObjId::from_u64(103)),
            },
        )],
    );

    // Intershard Pixel market order creation + deal
    let globals_t0 = vec![(
        U1,
        GlobalIntent::Market(MarketAction::CreateOrder {
            order_type: OrderType::Sell,
            resource_type: ResourceType::Pixel,
            price_milli: 5_000,
            total_amount: 4,
            room_name: None,
        }),
    )];
    let rep = world.step_with_global(&intents, &globals_t0);
    assert_eq!(
        rep.codes[&rooms_vec[1]],
        vec![ErrorCode::NameExists, ErrorCode::InvalidArgs, ErrorCode::Ok]
    );
    assert_eq!(rep.codes[&rooms_vec[3]], vec![ErrorCode::Full], "GCL_NOVICE cap enforced");
    assert_eq!(rep.global_codes, vec![ErrorCode::Ok]);
    assert_eq!(world.rooms[&rooms_vec[1]].nukes.len(), 1, "nuke delivered on exact expiry tick");
    assert!(
        world.rooms[&rooms_vec[1]].structure(ObjId::from_u64(203)).is_some(),
        "player permanent wall at x=1 preserved on novice expiry"
    );
    assert!(
        world.rooms[&rooms_vec[1]].structure(ObjId::from_u64(204)).is_none(),
        "newbie wall removed on novice expiry"
    );

    // Activate order on tick 101 then deal on tick 102
    world.step(&BTreeMap::new());
    let order_id = *world.orders.keys().next().unwrap();
    assert!(world.orders[&order_id].active);
    let rep2 = world.step_with_global(
        &BTreeMap::new(),
        &[(
            U2,
            GlobalIntent::Market(MarketAction::Deal { order_id, amount: 3, target_room: None }),
        )],
    );
    assert_eq!(rep2.global_codes, vec![ErrorCode::Ok]);
    assert_eq!(world.users[&U1].resources.get(&ResourceType::Pixel).copied(), Some(7));
    assert_eq!(world.users[&U2].resources.get(&ResourceType::Pixel).copied(), Some(3));
}

#[test]
fn diff_p1_npc_order_spawn_validation_intershard_drop_and_ctrl_sleep_parity() {
    let rname: RoomName = "E0N0".parse().unwrap();
    // 1. Official oracle diff: Invader (user "2") executes before player on contested move tile
    let mut room = RoomState::empty(rname, Terrain::plain());
    let mut inv = Creep::new(
        ObjId::from_u64(3001),
        "inv1",
        UserId::INVADER,
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    inv.age_time = Some(1500);
    room.creeps.push(inv);
    let mut p1 = Creep::new(
        ObjId::from_u64(3002),
        "p1",
        U1,
        Pos::new(12, 10).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    p1.age_time = Some(1500);
    room.creeps.push(p1);
    let intents = vec![(
        U1,
        Intent::Creep { actor: ObjId::from_u64(3002), action: CreepAction::Move(Direction::Left) },
    )];
    // Both want (11,10): Invader attacks/moves toward p1 -> Invader ("2") must win tile (11,10)
    assert_parity(&room, 100, &[intents]);

    // 2. Validation parity: Spawn.spawnCreep checks !my/Busy/RclNotEnough before empty body;
    //    Creep drop/transfer/withdraw reject intershard Pixel with InvalidArgs;
    //    Unnamed Spawn site reserves "Spawn1" intra-tick.
    let mut vroom = RoomState::empty(rname, Terrain::plain());
    vroom.structures.push(make_controller(
        4000,
        Pos::new(5, 5).unwrap(),
        Some(U1),
        7,
        Some(20_000),
    ));
    vroom.structures.push(Structure {
        id: ObjId::from_u64(4001),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY),
        off: true,
        data: StructureData::Spawn { name: "BusyOff".into(), spawning: None },
    });
    vroom.creeps.push(Creep::new(
        ObjId::from_u64(4002),
        "worker",
        U1,
        Pos::new(21, 20).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Move],
    ));
    let mut ctx = overtick_engine::IntentValidationCtx::default();
    assert_eq!(
        overtick_engine::validate_intent(
            &vroom,
            100,
            U2,
            &Intent::Spawn {
                actor: ObjId::from_u64(4001),
                action: SpawnAction::SpawnCreep {
                    name: "c1".into(),
                    body: vec![],
                    directions: None,
                    energy_structures: None,
                },
            },
            &ctx,
        ),
        Err(ErrorCode::NotOwner)
    );
    assert_eq!(
        overtick_engine::validate_intent(
            &vroom,
            100,
            U1,
            &Intent::Spawn {
                actor: ObjId::from_u64(4001),
                action: SpawnAction::SpawnCreep {
                    name: "c1".into(),
                    body: vec![],
                    directions: None,
                    energy_structures: None,
                },
            },
            &ctx,
        ),
        Err(ErrorCode::RclNotEnough)
    );
    assert_eq!(
        overtick_engine::validate_intent(
            &vroom,
            100,
            U1,
            &Intent::Creep {
                actor: ObjId::from_u64(4002),
                action: CreepAction::Drop { resource: ResourceType::Pixel, amount: None },
            },
            &ctx,
        ),
        Err(ErrorCode::InvalidArgs)
    );
    let unnamed_spawn = Intent::Room(RoomAction::CreateConstructionSite {
        pos: Pos::new(10, 10).unwrap(),
        structure_type: StructureType::Spawn,
        name: None,
    });
    assert_eq!(overtick_engine::validate_intent(&vroom, 100, U1, &unnamed_spawn, &ctx), Ok(()));
    ctx.record_accepted_intent(&vroom, U1, &unnamed_spawn);
    let named_spawn1 = Intent::Room(RoomAction::CreateConstructionSite {
        pos: Pos::new(11, 10).unwrap(),
        structure_type: StructureType::Spawn,
        name: Some("Spawn1".into()),
    });
    assert_eq!(
        overtick_engine::validate_intent(&vroom, 100, U1, &named_spawn1, &ctx),
        Err(ErrorCode::InvalidArgs)
    );

    // 3. Controller unclaim schedules follow-up tick so spawn.off flips to true on T+1
    let mut w = World::new(100);
    w.register_user(U1, "u1");
    let mut r = RoomState::empty(rname, Terrain::plain());
    r.structures.push(Structure {
        id: ObjId::from_u64(5001),
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: Some(20_000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    r.structures.push(Structure {
        id: ObjId::from_u64(5002),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY),
        off: false,
        data: StructureData::Spawn { name: "S1".into(), spawning: None },
    });
    w.insert_room(r);
    let mut unclaim = BTreeMap::new();
    unclaim.insert(
        rname,
        vec![(
            U1,
            Intent::Controller { actor: ObjId::from_u64(5001), action: ControllerAction::Unclaim },
        )],
    );
    w.step(&unclaim);
    assert!(w.active_rooms.contains(&rname), "unclaimed room must stay active for T+1 off sync");
    w.step(&BTreeMap::new());
    assert!(
        w.rooms[&rname].structure(ObjId::from_u64(5002)).unwrap().off,
        "spawn.off must become true after unclaim without waking externally"
    );
}

#[test]
fn diff_cross_room_targets_resolve_globally_then_fail_range() {
    use overtick_engine::validate::{IntentValidationCtx, VisibleRooms, validate_visible_intent};

    let home: RoomName = "W1N1".parse().unwrap();
    let away: RoomName = "W2N1".parse().unwrap();
    let mut a = RoomState::empty(home, Terrain::plain());
    let mut b = RoomState::empty(away, Terrain::plain());
    let at = |x, y| Pos::new(x, y).unwrap();

    let mut worker = Creep::new(
        ObjId::from_u64(10),
        "w",
        U1,
        at(25, 25),
        &[
            BodyPartType::Work,
            BodyPartType::Carry,
            BodyPartType::Carry,
            BodyPartType::Attack,
            BodyPartType::RangedAttack,
            BodyPartType::Heal,
            BodyPartType::Claim,
            BodyPartType::Move,
        ],
    );
    worker.store.add(ResourceType::Energy, 50);
    a.creeps.push(worker);
    a.structures.push(make_spawn(30, at(40, 40), U2, "Foe1", 300, false));

    let src = |id, energy| Source {
        id: ObjId::from_u64(id),
        pos: at(25, 25),
        energy,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 0,
    };
    b.sources.push(src(20, 0));
    b.sources.push(src(21, 100));
    b.minerals.push(Mineral {
        id: ObjId::from_u64(22),
        pos: at(24, 24),
        mineral_type: ResourceType::Hydrogen,
        amount: 0,
        density: 2,
        next_regeneration_time: None,
    });
    b.structures.push(make_controller(23, at(26, 26), None, 0, None));
    b.creeps.push(Creep::new(ObjId::from_u64(24), "foe", U2, at(25, 24), &[BodyPartType::Move]));
    let mut unborn =
        Creep::new(ObjId::from_u64(25), "unborn", U2, at(24, 25), &[BodyPartType::Move]);
    unborn.spawning = true;
    b.creeps.push(unborn);
    let mut cont_store = Store::with_general_capacity(CONTAINER_CAPACITY);
    cont_store.add(ResourceType::Energy, 100);
    b.structures.push(Structure {
        id: ObjId::from_u64(26),
        pos: at(26, 25),
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store: cont_store,
        off: false,
        data: StructureData::Container { next_decay_time: 500 },
    });
    b.sites.push(ConstructionSite {
        id: ObjId::from_u64(27),
        pos: at(27, 25),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    });
    b.resources.push(DroppedResource {
        id: ObjId::from_u64(28),
        pos: at(27, 26),
        resource_type: ResourceType::Energy,
        amount: 10,
    });
    b.structures.push(make_extension(29, at(28, 25), U2, 0));

    let id = |n: u64| ObjId::from_u64(n);
    let cases: Vec<(&str, CreepAction)> = vec![
        ("harvest(o(20))", CreepAction::Harvest(id(20))),
        ("harvest(o(21))", CreepAction::Harvest(id(21))),
        ("harvest(o(22))", CreepAction::Harvest(id(22))),
        ("upgradeController(o(23))", CreepAction::UpgradeController(id(23))),
        ("claimController(o(23))", CreepAction::ClaimController(id(23))),
        ("reserveController(o(23))", CreepAction::ReserveController(id(23))),
        ("attackController(o(23))", CreepAction::AttackController(id(23))),
        (
            "signController(o(23), 'x')",
            CreepAction::SignController { target: id(23), text: "x".into() },
        ),
        ("attack(o(24))", CreepAction::Attack(id(24))),
        ("rangedAttack(o(24))", CreepAction::RangedAttack(id(24))),
        ("heal(o(24))", CreepAction::Heal(id(24))),
        ("rangedHeal(o(24))", CreepAction::RangedHeal(id(24))),
        ("pull(o(24))", CreepAction::Pull(id(24))),
        ("move(o(24))", CreepAction::MoveToCreep(id(24))),
        ("pull(o(25))", CreepAction::Pull(id(25))),
        (
            "transfer(o(25), 'energy')",
            CreepAction::Transfer { target: id(25), resource: ResourceType::Energy, amount: None },
        ),
        (
            "withdraw(o(26), 'energy')",
            CreepAction::Withdraw { target: id(26), resource: ResourceType::Energy, amount: None },
        ),
        (
            "transfer(o(26), 'energy')",
            CreepAction::Transfer { target: id(26), resource: ResourceType::Energy, amount: None },
        ),
        (
            "transfer(o(23), 'energy')",
            CreepAction::Transfer { target: id(23), resource: ResourceType::Energy, amount: None },
        ),
        (
            "transfer(o(29), 'H')",
            CreepAction::Transfer {
                target: id(29),
                resource: ResourceType::Hydrogen,
                amount: None,
            },
        ),
        ("dismantle(o(26))", CreepAction::Dismantle(id(26))),
        ("repair(o(26))", CreepAction::Repair(id(26))),
        ("build(o(27))", CreepAction::Build(id(27))),
        ("pickup(o(28))", CreepAction::Pickup(id(28))),
    ];

    let mut objs = room_to_oracle_objects(&a);
    objs.extend(room_to_oracle_objects(&b));
    let room_objs: Map =
        objs.into_iter().map(|o| (o.get_str("_id").unwrap().to_owned(), o)).collect();
    let mut cases: Vec<(String, Intent)> = cases
        .into_iter()
        .map(|(js, action)| (format!("c.{js}"), Intent::Creep { actor: id(10), action }))
        .collect();
    // `spawnCreep` rejects empty `directions` before the ownership check.
    cases.push((
        "o(30).spawnCreep([MOVE], 'x', {directions: []})".to_owned(),
        Intent::Spawn {
            actor: id(30),
            action: SpawnAction::SpawnCreep {
                name: "x".into(),
                body: vec![BodyPartType::Move],
                directions: Some(SmallVec::new()),
                energy_structures: None,
            },
        },
    ));
    let calls = cases.iter().map(|(js, _)| js.as_str()).collect::<Vec<_>>().join(",");
    let probe_fn = format!(
        "function() {{ const o = (n) => Game.getObjectById(n.toString(16).padStart(24, '0')); \
         const c = Game.creeps.w; return [{calls}]; }}"
    );
    assert_eq!(id(28).to_string(), format!("{:024x}", 28), "probe id encoding");
    let req = json!({
        "mode": "game_api",
        "time": 100,
        "roomName": home.to_string(),
        "extraRooms": [{ "name": away.to_string(), "terrain": b.terrain.to_screeps_str() }],
        "userId": uid_str(U1),
        "users": {
            uid_str(U1): { "_id": uid_str(U1), "username": "p1", "gcl": 1_000_000_000, "power": 0, "rooms": [] },
            uid_str(U2): { "_id": uid_str(U2), "username": "p2", "gcl": 0, "power": 0, "rooms": [] }
        },
        "terrain": a.terrain.to_screeps_str(),
        "roomObjects": Value::from(room_objs),
        "probeFn": probe_fn,
    })
    .encode();
    let mut child = Command::new("node")
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/api_diff_probe.cjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle stderr: {}", String::from_utf8_lossy(&out.stderr));
    let mut bytes = out.stdout;
    let oracle = simd_json::to_owned_value(&mut bytes).unwrap();

    let codes: Vec<i64> =
        oracle.as_array().unwrap().iter().filter_map(ValueAsScalar::as_i64).collect();
    for code in [-6, -7, -9] {
        assert!(codes.contains(&code), "oracle probe lacks {code}: {codes:?}");
    }
    let visible: BTreeMap<RoomName, RoomState> = [(home, a.clone()), (away, b)].into();
    let object_rooms = overtick_rules::ObjectRooms::default();
    let ctx = IntentValidationCtx::default();
    for (i, (js, intent)) in cases.into_iter().enumerate() {
        let [ours, indexed] =
            [&visible as &dyn VisibleRooms, &object_rooms.of(&visible)].map(|v| {
                let refusal = validate_visible_intent(&a, v, 100, U1, &intent, &ctx, None).err();
                refusal.map_or(0, |e| i64::from(e.as_i8()))
            });
        assert_eq!(ours, indexed, "{js}");
        assert_eq!(Some(ours), oracle[i].as_i64(), "{js}");
    }
}

#[test]
fn diff_timed_walls_hits_max_unowned_controller_removal_and_any_hit_clears() {
    let timed = |id, x, owner| Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(x, 30).unwrap(),
        owner,
        hits: 1000,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::ConstructedWall { decay_time: Some(5000), newbie_wall: false },
    };

    // Owned RCL2 room: timed walls get WALL_HITS_MAX; hitting an ownerless one clears owned ones.
    let mut owned = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    owned.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, None));
    owned.structures.push(timed(2, 10, None));
    owned.structures.push(timed(3, 20, Some(U2)));
    let mut atk = Creep::new(
        ObjId::from_u64(4),
        "atk",
        U1,
        Pos::new(10, 31).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    atk.age_time = Some(1000);
    owned.creeps.push(atk);
    assert_parity(&owned, 100, &[vec![]]);
    assert_parity(
        &owned,
        100,
        &[vec![(
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(4),
                action: CreepAction::Attack(ObjId::from_u64(2)),
            },
        )]],
    );

    // Unowned controller removes every timed wall, owned or not.
    let mut unowned = RoomState::empty("W2N1".parse().unwrap(), Terrain::plain());
    unowned.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), None, 0, None));
    unowned.structures.push(timed(2, 10, None));
    unowned.structures.push(timed(3, 20, Some(U2)));
    assert_parity(&unowned, 100, &[vec![]]);

    // No controller: timed walls stay until decay.
    let mut bare = RoomState::empty("W3N1".parse().unwrap(), Terrain::plain());
    bare.structures.push(timed(2, 10, None));
    bare.structures.push(timed(3, 20, Some(U2)));
    assert_parity(&bare, 100, &[vec![]]);
}

#[test]
fn diff_summoned_invader_empty_corpse_and_despawn_on_foreign_creeps() {
    let p = |x, y| Pos::new(x, y).unwrap();
    let creep = |id, name: &str, owner, pos, parts: &[BodyPartType]| {
        let mut c = Creep::new(ObjId::from_u64(id), name, owner, pos, parts);
        c.age_time = Some(1000);
        c
    };
    let invader = |id, name, pos, summoner| {
        let mut c =
            creep(id, name, UserId::INVADER, pos, &[BodyPartType::Work, BodyPartType::Move]);
        c.body[0].boost = Some(ResourceType::ZynthiumHydride);
        c.body[1].hits = 0;
        c.hits = 100;
        c.user_summoned = summoner;
        c
    };
    let attack = |actor, target| {
        (
            U1,
            Intent::Creep {
                actor: ObjId::from_u64(actor),
                action: CreepAction::Attack(ObjId::from_u64(target)),
            },
        )
    };

    // A killed summoned invader leaves an empty tombstone despite its boosted part.
    let mut owned = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    owned.structures.push(make_controller(1, p(5, 5), Some(U1), 3, None));
    owned.creeps.push(invader(2, "summoned", p(20, 20), Some(U1)));
    for (id, x) in [(4, 20), (5, 21), (6, 22)] {
        let name = format!("a{id}");
        owned.creeps.push(creep(id, &name, U1, p(x, 21), &[BodyPartType::Attack]));
    }
    assert_parity(&owned, 100, &[(4..7).map(|a| attack(a, 2)).collect()]);

    // A foreign creep makes the summoned invader vanish; the owner's own creeps do not.
    let mut visited = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    visited.structures.push(make_controller(1, p(5, 5), Some(U1), 3, None));
    visited.creeps.push(invader(2, "summoned", p(20, 20), Some(U1)));
    visited.creeps.push(creep(4, "mine", U1, p(40, 40), &[BodyPartType::Move]));
    assert_parity(&visited, 100, &[vec![]]);
    visited.creeps.push(creep(5, "guest", U2, p(45, 45), &[BodyPartType::Move]));
    assert_parity(&visited, 100, &[vec![]]);

    // Reserved room: the controller has no owner, so even the summoner's creeps count.
    let mut reserved = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    reserved.structures.push(make_controller(1, p(5, 5), None, 0, None));
    reserved.creeps.push(invader(2, "summoned", p(20, 20), Some(U1)));
    reserved.creeps.push(creep(4, "mine", U1, p(40, 40), &[BodyPartType::Move]));
    assert_parity(&reserved, 100, &[vec![]]);
}

#[test]
fn diff_calc_spawns_off_takes_effect_next_tick() {
    // RCL2 allows 5 extensions; all 6 start `off: false`, so the farthest is still drained this
    // tick and only switched off for the next one.
    let p = |x, y| Pos::new(x, y).unwrap();
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, p(5, 5), Some(U1), 2, None));
    room.structures.push(make_spawn(2, p(25, 25), U1, "Spawn1", 0, false));
    for i in 0..6 {
        room.structures.push(make_extension(10 + i, p(10 + i as u8 * 3, 10), U1, 50));
    }
    let spawn = (
        U1,
        Intent::Spawn {
            actor: ObjId::from_u64(2),
            action: SpawnAction::SpawnCreep {
                name: "c".into(),
                body: vec![
                    BodyPartType::Work,
                    BodyPartType::Work,
                    BodyPartType::Carry,
                    BodyPartType::Move,
                ],
                directions: None,
                energy_structures: None,
            },
        },
    );
    assert_parity(&room, 100, &[vec![spawn], vec![]]);

    // Level-up: newly allowed extensions stay off (undrained) for one more tick.
    let mut capped = room.clone();
    for s in &mut capped.structures {
        s.off = s.id == ObjId::from_u64(15);
        if let StructureData::Controller { level, .. } = &mut s.data {
            *level = 3;
        }
    }
    let spawn_all = |name: &str| {
        (
            U1,
            Intent::Spawn {
                actor: ObjId::from_u64(2),
                action: SpawnAction::SpawnCreep {
                    name: name.into(),
                    body: vec![BodyPartType::Work; 3],
                    directions: None,
                    energy_structures: None,
                },
            },
        )
    };
    assert_parity(&capped, 100, &[vec![spawn_all("a")], vec![], vec![spawn_all("b")]]);
}

#[test]
fn diff_ownerless_timed_walls_keep_hits_under_every_attack() {
    let p = |x, y| Pos::new(x, y).unwrap();
    let wall = |id, pos| Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: None,
        hits: 1000,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::ConstructedWall { decay_time: Some(5000), newbie_wall: false },
    };
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, p(5, 5), Some(U1), 3, None));
    room.structures.push(make_tower(2, p(40, 40), U1, 1000));
    room.structures.extend([wall(3, p(10, 10)), wall(4, p(20, 20)), wall(5, p(30, 30))]);
    room.structures.push(wall(6, p(25, 25)));
    room.nukes.push(Nuke {
        id: ObjId::from_u64(7),
        pos: p(25, 25),
        launch_room: "W1N0".parse().unwrap(),
        land_time: 101,
    });
    let mut ranged =
        Creep::new(ObjId::from_u64(8), "r", U1, p(10, 12), &[BodyPartType::RangedAttack]);
    ranged.age_time = Some(1000);
    let mut mass =
        Creep::new(ObjId::from_u64(9), "m", U1, p(20, 21), &[BodyPartType::RangedAttack]);
    mass.age_time = Some(1000);
    room.creeps.extend([ranged, mass]);

    let tick = || {
        vec![
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(8),
                    action: CreepAction::RangedAttack(ObjId::from_u64(3)),
                },
            ),
            (
                U1,
                Intent::Creep { actor: ObjId::from_u64(9), action: CreepAction::RangedMassAttack },
            ),
            (
                U1,
                Intent::Tower {
                    actor: ObjId::from_u64(2),
                    action: TowerAction::Attack(ObjId::from_u64(5)),
                },
            ),
        ]
    };
    assert_parity(&room, 100, &[tick(), tick()]);

    // Divergence: official grants dismantle energy every tick from such a wall; overtick none.
    let mut dismantler = Creep::new(
        ObjId::from_u64(10),
        "d",
        U1,
        p(11, 11),
        &[BodyPartType::Work, BodyPartType::Carry],
    );
    dismantler.age_time = Some(1000);
    room.nukes.clear();
    room.creeps.push(dismantler);
    let dismantle = Intent::Creep {
        actor: ObjId::from_u64(10),
        action: CreepAction::Dismantle(ObjId::from_u64(3)),
    };
    let mut room = Room::from(room);
    let (codes, _) = process_room(&mut room, 100, &[(U1, dismantle)]);
    assert_eq!(codes, [ErrorCode::Ok]);
    assert_eq!(room.structure(ObjId::from_u64(3)).map(|s| s.hits), Some(1000));
    assert_eq!(room.creep(ObjId::from_u64(10)).map(|c| c.store.used()), Some(0));
}

/// What the calls of U1 return, one after the other, with both rooms in sight. `o(5)` is the object
/// with id 5.
fn official_codes(
    home: &RoomState,
    away: &RoomState,
    power_creep: Option<(Value, Value)>,
    calls: &[String],
) -> Vec<i64> {
    let (accounts, in_room) = power_creep.unzip();
    let mut objs = room_to_oracle_objects(home);
    objs.extend(room_to_oracle_objects(away));
    objs.extend(in_room);
    let room_objs: Map =
        objs.into_iter().map(|o| (o.get_str("_id").unwrap().to_owned(), o)).collect();
    let probe_fn = format!(
        "function() {{ const o = (n) => Game.getObjectById(n.toString(16).padStart(24, '0')); \
         return [{}]; }}",
        calls.join(",")
    );
    let req = json!({
        "mode": "game_api",
        "time": 100,
        "roomName": home.name.to_string(),
        "extraRooms": [{ "name": away.name.to_string(), "terrain": away.terrain.to_screeps_str() }],
        "userId": uid_str(U1),
        "users": {
            uid_str(U1): { "_id": uid_str(U1), "username": "p1", "gcl": 1_000_000_000, "power": 1_000_000, "rooms": [] },
            uid_str(U2): { "_id": uid_str(U2), "username": "p2", "gcl": 0, "power": 0, "rooms": [] }
        },
        "userPowerCreeps": accounts.unwrap_or_else(|| json!({})),
        "terrain": home.terrain.to_screeps_str(),
        "roomObjects": Value::from(room_objs),
        "probeFn": probe_fn,
    })
    .encode();
    let mut child = Command::new("node")
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/api_diff_probe.cjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(req.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle stderr: {}", String::from_utf8_lossy(&out.stderr));
    let mut bytes = out.stdout;
    let codes = simd_json::to_owned_value(&mut bytes).unwrap();
    codes.as_array().unwrap().iter().map(|code| code.as_i64().unwrap()).collect()
}

#[test]
fn diff_structures_and_site_names_look_into_other_visible_rooms() {
    use overtick_engine::{IntentSink, UnlimitedMeter, WorldSnapshot};

    let (home, away): (RoomName, RoomName) = ("W1N1".parse().unwrap(), "W2N1".parse().unwrap());
    let at = |x, y| Pos::new(x, y).unwrap();
    let id = ObjId::from_u64;
    let mut a = RoomState::empty(home, Terrain::plain());
    let mut b = RoomState::empty(away, Terrain::plain());
    let (h, o) = (ResourceType::Hydrogen, ResourceType::Oxygen);
    a.structures.push(make_controller(1, at(40, 40), Some(U1), 8, None));
    a.structures.push(make_tower(2, at(20, 20), U1, 1000));
    a.structures.push(make_lab(3, at(25, 25), U1, 2000, Some((ResourceType::UtriumHydride, 100))));
    a.structures.push(make_lab(4, at(25, 26), U1, 2000, Some((h, 100))));
    a.structures.push(make_lab(5, at(26, 26), U1, 2000, None));
    a.structures.push(make_link(6, at(30, 30), U1, 400, 0));
    a.structures.push(make_spawn(7, at(35, 35), U1, "Mine", 300, false));
    b.structures.push(make_controller(20, at(40, 40), Some(U1), 8, None));
    b.structures.push(make_tower(21, at(21, 20), U2, 0));
    b.structures.push(make_lab(22, at(25, 24), U1, 0, Some((o, 100))));
    b.structures.push(make_link(23, at(31, 30), U1, 0, 0));
    b.structures.push(make_link(24, at(32, 30), U2, 0, 0));
    b.structures.push(make_link(25, at(33, 30), U1, 800, 0));
    b.structures.push(make_spawn(26, at(10, 10), U2, "Spawn1", 300, false));
    let body = [BodyPartType::Attack, BodyPartType::Move];
    let mut mine = Creep::new(id(30), "near", U1, at(36, 36), &body);
    mine.age_time = Some(500);
    b.creeps.push(mine);
    let mut boosted = Creep::new(id(31), "boosted", U1, at(24, 24), &body);
    boosted.age_time = Some(500);
    boosted.body[0].boost = Some(ResourceType::UtriumHydride);
    b.creeps.push(boosted);

    let tower = |action| Intent::Tower { actor: id(2), action };
    let lab = |actor, action| Intent::Lab { actor: id(actor), action };
    let spawn = |action| Intent::Spawn { actor: id(7), action };
    let link = |target, amount| Intent::LinkTransfer { actor: id(6), target: id(target), amount };
    let site = |x, name: Option<&str>| {
        Intent::Room(RoomAction::CreateConstructionSite {
            pos: at(x, 5),
            structure_type: StructureType::Spawn,
            name: name.map(Into::into),
        })
    };
    let run = |lab1, lab2| LabAction::RunReaction { lab1: id(lab1), lab2: id(lab2) };
    let reverse = |lab1, lab2| LabAction::ReverseReaction { lab1: id(lab1), lab2: id(lab2) };
    let cases = [
        ("o(2).attack(o(30))", tower(TowerAction::Attack(id(30)))),
        ("o(2).attack(o(21))", tower(TowerAction::Attack(id(21)))),
        ("o(2).heal(o(30))", tower(TowerAction::Heal(id(30)))),
        ("o(2).repair(o(23))", tower(TowerAction::Repair(id(23)))),
        ("o(5).runReaction(o(4), o(22))", lab(5, run(4, 22))),
        ("o(5).runReaction(o(22), o(23))", lab(5, run(22, 23))),
        ("o(3).reverseReaction(o(4), o(22))", lab(3, reverse(4, 22))),
        ("o(3).reverseReaction(o(22), o(22))", lab(3, reverse(22, 22))),
        (
            "o(3).boostCreep(o(30))",
            lab(3, LabAction::BoostCreep { target: id(30), body_parts_count: None }),
        ),
        ("o(3).unboostCreep(o(30))", lab(3, LabAction::UnboostCreep(id(30)))),
        ("o(3).unboostCreep(o(31))", lab(3, LabAction::UnboostCreep(id(31)))),
        ("o(6).transferEnergy(o(23))", link(23, None)),
        ("o(6).transferEnergy(o(24))", link(24, None)),
        ("o(6).transferEnergy(o(25), 100)", link(25, Some(100))),
        ("o(7).renewCreep(o(30))", spawn(SpawnAction::RenewCreep(id(30)))),
        ("o(7).recycleCreep(o(30))", spawn(SpawnAction::RecycleCreep(id(30)))),
        ("site(5, 5, 'spawn', 'Spawn1')", site(5, Some("Spawn1"))),
        ("site(5, 5, 'spawn')", site(5, None)),
        ("site(8, 5, 'spawn', 'Spawn2')", site(8, Some("Spawn2"))),
        ("site(8, 5, 'spawn', 'Spawn3')", site(8, Some("Spawn3"))),
    ];

    let room = format!("Game.rooms.{home}.createConstructionSite");
    let calls: Vec<_> = cases.iter().map(|(js, _)| js.replace("site", &room)).collect();
    let official = official_codes(&a, &b, None, &calls);
    let mut world = World::new(100);
    world.register_user(U1, "p1");
    world.register_user(U2, "p2");
    world.users.get_mut(&U1).unwrap().gcl = 1_000_000_000;
    world.insert_room(a);
    world.insert_room(b);
    let snapshot = WorldSnapshot::for_user(&world, U1);
    let mut meter = UnlimitedMeter::default();
    let mut sink = IntentSink::new(&snapshot, &mut meter);
    let ours = |intent| i64::from(sink.submit(home, intent).err().map_or(0, ErrorCode::as_i8));
    let (names, intents): (Vec<_>, Vec<_>) = cases.into_iter().unzip();
    let ours: Vec<_> = names.iter().zip(intents.into_iter().map(ours)).collect();
    assert_eq!(ours, names.iter().zip(official).collect::<Vec<_>>());

    let sites: Vec<_> = sink.into_output().intents[&home]
        .iter()
        .filter_map(|(_, intent)| match intent {
            Intent::Room(RoomAction::CreateConstructionSite { name, .. }) => name.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(sites, ["Spawn2", "Spawn3"], "an unnamed site is named when the bot calls");
}

#[test]
fn diff_power_creep_cross_room_targets_fail_range() {
    use overtick_engine::validate::{IntentValidationCtx, VisibleRooms, validate_visible_intent};
    use overtick_types::{PowerCreep, PowerCreepAction, PowerId, PowerState};

    let home: RoomName = "W1N1".parse().unwrap();
    let away: RoomName = "W2N1".parse().unwrap();
    let at = |x, y| Pos::new(x, y).unwrap();
    let id = |n: u64| ObjId::from_u64(n);
    let mut a = RoomState::empty(home, Terrain::plain());
    let mut b = RoomState::empty(away, Terrain::plain());
    let mut store = Store::with_general_capacity(1000);
    store.add(ResourceType::Ops, 100);
    a.power_creeps.push(PowerCreep {
        level: 1,
        hits: 1000,
        hits_max: 1000,
        store,
        powers: [(PowerId::OperateSpawn, PowerState { level: 1, cooldown_time: 0 })].into(),
        ..operator(10, at(25, 25))
    });
    b.structures.push(make_controller(20, at(25, 26), Some(U2), 8, None));
    b.structures.push(make_spawn(21, at(25, 25), U2, "Foe1", 300, false));
    b.structures.push(Structure {
        id: id(22),
        pos: at(24, 25),
        owner: None,
        hits: POWER_BANK_HITS,
        hits_max: POWER_BANK_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::PowerBank { decay_time: 5000 },
    });
    b.structures.push(Structure {
        id: id(23),
        pos: at(26, 25),
        owner: Some(U2),
        hits: POWER_SPAWN_HITS,
        hits_max: POWER_SPAWN_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::PowerSpawn,
    });
    b.creeps.push(Creep::new(id(24), "near", U1, at(25, 24), &[BodyPartType::Move]));

    let cases = [
        (
            "usePower(PWR_OPERATE_SPAWN, o(21))",
            PowerCreepAction::UsePower { power: PowerId::OperateSpawn, target: Some(id(21)) },
        ),
        ("enableRoom(o(20))", PowerCreepAction::EnableRoom(id(20))),
        ("renew(o(22))", PowerCreepAction::Renew(id(22))),
        ("renew(o(23))", PowerCreepAction::Renew(id(23))),
        ("move(o(24))", PowerCreepAction::MoveToCreep(id(24))),
    ];

    let account = json!({
        id(10).to_string(): {
            "_id": id(10).to_string(), "name": "pc", "className": "operator", "user": uid_str(U1),
            "level": 1, "hitsMax": 1000, "storeCapacity": 1000,
            "powers": { "2": { "level": 1 } },
        }
    });
    let in_room = json!({
        "_id": id(10).to_string(), "type": "powerCreep", "room": home.to_string(), "x": 25, "y": 25,
        "user": uid_str(U1), "name": "pc", "hits": 1000, "hitsMax": 1000, "ageTime": 5000,
        "store": { "ops": 100 }, "storeCapacity": 1000,
    });
    let calls: Vec<_> = cases.iter().map(|(js, _)| format!("Game.powerCreeps.pc.{js}")).collect();
    let oracle = official_codes(&a, &b, Some((account, in_room)), &calls);

    let visible: BTreeMap<RoomName, RoomState> = [(home, a.clone()), (away, b)].into();
    let object_rooms = overtick_rules::ObjectRooms::default();
    let ctx = IntentValidationCtx::default();
    for (i, (js, action)) in cases.into_iter().enumerate() {
        let intent = Intent::PowerCreep { actor: id(10), action };
        let [ours, indexed] =
            [&visible as &dyn VisibleRooms, &object_rooms.of(&visible)].map(|v| {
                let refusal = validate_visible_intent(&a, v, 100, U1, &intent, &ctx, None).err();
                refusal.map_or(0, |e| i64::from(e.as_i8()))
            });
        assert_eq!(ours, indexed, "{js}");
        assert_eq!(ours, oracle[i], "{js}");
        assert_eq!(ours, i64::from(ErrorCode::NotInRange.as_i8()), "{js}");
    }
}

#[test]
fn diff_link_frozen_zero_amount_still_transfers_zero_with_cooldown() {
    // l1 freezes 0 against a full hub that l2 empties first in the same tick.
    let p = |x, y| Pos::new(x, y).unwrap();
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, p(10, 10), Some(U1), 6, None));
    room.structures.push(make_link(3, p(25, 20), U1, 800, 0));
    room.structures.push(make_link(4, p(30, 20), U1, 0, 0));
    room.structures.push(make_link(2, p(20, 20), U1, 400, 0));
    let transfer = |actor, target| {
        (
            U1,
            Intent::LinkTransfer {
                actor: ObjId::from_u64(actor),
                target: ObjId::from_u64(target),
                amount: None,
            },
        )
    };
    assert_parity(&room, 100, &[vec![transfer(3, 4), transfer(2, 3)]]);
}

#[test]
fn diff_orphaned_spawning_creep_uses_busy_spawn_directions() {
    let p = |x, y| Pos::new(x, y).unwrap();
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, p(10, 10), Some(U1), 2, None));
    let mut spawn = make_spawn(2, p(25, 25), U1, "S", 300, false);
    spawn.data = StructureData::Spawn {
        name: "S".into(),
        spawning: Some(overtick_types::SpawningCreep {
            name: "b".into(),
            need_time: 30,
            spawn_time: 120,
            directions: SmallVec::from_slice(&[Direction::Bottom]),
        }),
    };
    room.structures.push(spawn);
    for (id, name) in [(3, "a"), (4, "b")] {
        let mut c = Creep::new(ObjId::from_u64(id), name, U1, p(25, 25), &[BodyPartType::Move]);
        c.spawning = true;
        room.creeps.push(c);
    }
    assert_parity(&room, 100, &[vec![]]);
}

const CORE_ID: u64 = 2;

/// An unowned room with a deployed `bunker{level}` core at (25,25), far from collapse.
fn stronghold_room(level: u8) -> RoomState {
    stronghold_room_with_core(level, CORE_ID)
}

fn stronghold_room_with_core(level: u8, core_id: u64) -> RoomState {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), None, 0, None));
    let core = ObjId::from_u64(core_id);
    room.structures.push(Structure {
        id: core,
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(UserId::INVADER),
        hits: INVADER_CORE_HITS,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level,
            deploy_time: None,
            template_name: Some(format!("bunker{level}").into()),
            deposit_type: None,
            spawning: None,
            stronghold_id: Some(core),
            next_expand_time: None,
        },
    });
    let collapse = Effect { id: EffectId::COLLAPSE_TIMER, level: 0, end_time: 50_000 };
    room.effects.insert(core, SmallVec::from_elem(collapse, 1));
    room
}

fn invader_rampart(id: u64, pos: Pos, hits: u32) -> Structure {
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(UserId::INVADER),
        hits,
        hits_max: RAMPART_HITS_MAX[8],
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 50_000 },
    }
}

fn invader(id: u64, name: &str, pos: Pos, parts: &[BodyPartType]) -> Creep {
    let mut c = Creep::new(ObjId::from_u64(id), name, UserId::INVADER, pos, parts);
    c.age_time = Some(50_000);
    c
}

fn player_creep(id: u64, pos: Pos) -> Creep {
    hostile(id, (pos.x(), pos.y()), &[BodyPartType::Work, BodyPartType::Move])
}

#[test]
fn diff_core_spawning_this_tick_skips_attack_controller() {
    let mut room = stronghold_room(2);
    if let StructureData::Controller { reservation, .. } = &mut room.structures[0].data {
        *reservation = Some(Reservation { user: U1, end_time: 3000 });
    }
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_core_refills_tower_from_its_energy_before_the_tick() {
    let mut room = stronghold_room(4);
    let pos = Pos::new(25, 22).unwrap();
    room.structures.push(make_tower(3, pos, UserId::INVADER, 22));
    room.structures.push(invader_rampart(4, pos, 10_000));
    room.creeps.push(player_creep(20, Pos::new(28, 20).unwrap()));
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_core_refills_creep_up_to_its_stored_capacity() {
    let mut room = stronghold_room(4);
    let parts = [BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move];
    let mut raider = invader(10, "raider", Pos::new(30, 30).unwrap(), &parts);
    for part in &mut raider.body[..3] {
        part.hits = 0;
    }
    raider.hits = 100;
    raider.store.add_unchecked(ResourceType::Energy, 40);
    room.creeps.push(raider);
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_simple_melee_ignores_a_hostile_it_has_no_path_to() {
    let mut room = stronghold_room(2);
    let mut defender = invader(
        10,
        "defender0",
        Pos::new(20, 20).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    defender.stronghold_id = Some(ObjId::from_u64(CORE_ID));
    room.creeps.push(defender);
    room.creeps.push(player_creep(20, Pos::new(23, 20).unwrap()));
    assert_parity(&room, 1000, &[vec![], vec![]]);
}

#[test]
fn diff_stronghold_ranger_walks_through_a_stuck_fortifier() {
    // Core 5's population is [boostedDefender, boostedRanger, boostedDefender, fortifier].
    let core = ObjId::from_u64(5);
    let mut room = stronghold_room_with_core(4, 5);
    let full = STRONGHOLD_RAMPART_HITS[4];
    // A V-shaped corridor through the fortifier's tile; the ranger's spot (28,21) is the oldest
    // rampart within 3 of the hostile.
    let corridor = [(28, 21), (27, 21), (26, 21), (25, 20), (24, 21)];
    for (i, (x, y)) in corridor.into_iter().enumerate() {
        room.structures.push(invader_rampart(6 + i as u64, Pos::new(x, y).unwrap(), full));
    }
    // The fortifier's own tile is the corridor's closest to this damaged rampart.
    room.structures.push(invader_rampart(40, Pos::new(25, 14).unwrap(), 1000));
    let population = stronghold_population(4, core);
    for (i, pos) in [(1, Pos::new(24, 21).unwrap()), (3, Pos::new(25, 20).unwrap())] {
        let kinds: Vec<BodyPartType> = population[i].body.iter().map(|p| p.kind).collect();
        let mut c = invader(50 + i as u64, &format!("defender{i}"), pos, &kinds);
        c.body.clone_from(&population[i].body);
        c.stronghold_id = Some(core);
        c.store.add_unchecked(ResourceType::Energy, 100);
        room.creeps.push(c);
    }
    room.creeps.push(player_creep(60, Pos::new(29, 18).unwrap()));
    assert_parity(&room, 1000, &[vec![]]);
}

fn hostile(id: u64, pos: (u8, u8), parts: &[BodyPartType]) -> Creep {
    let mut c = Creep::new(
        ObjId::from_u64(id),
        format!("p{id}"),
        U1,
        Pos::new(pos.0, pos.1).unwrap(),
        parts,
    );
    c.age_time = Some(1500);
    c
}

fn guard(id: u64, pos: (u8, u8), parts: &[BodyPartType]) -> Creep {
    let mut c = invader(id, &format!("g{id}"), Pos::new(pos.0, pos.1).unwrap(), parts);
    c.stronghold_id = Some(ObjId::from_u64(CORE_ID));
    c
}

fn operator(id: u64, pos: Pos) -> PowerCreep {
    PowerCreep {
        id: ObjId::from_u64(id),
        name: format!("op{id}").into(),
        owner: U1,
        class: PowerClass::Operator,
        pos,
        level: 0,
        hits: POWER_CREEP_HITS,
        hits_max: POWER_CREEP_HITS,
        age_time: 5000,
        store: Store::with_general_capacity(POWER_CREEP_CARRY),
        powers: BTreeMap::new(),
        say: None,
    }
}

fn tower_disruptor(id: u64, pos: (u8, u8), hits: u32) -> PowerCreep {
    PowerCreep {
        level: 1,
        hits,
        powers: [(PowerId::DisruptTower, PowerState { level: 1, cooldown_time: 0 })].into(),
        ..operator(id, Pos::new(pos.0, pos.1).unwrap())
    }
}

#[test]
fn diff_bunker4_ignores_harmless_hostiles_but_not_tower_disruptors() {
    let mut room = stronghold_room(4);
    room.structures.push(make_tower(3, Pos::new(25, 22).unwrap(), UserId::INVADER, 500));
    room.creeps.push(hostile(30, (27, 22), &[BodyPartType::Carry, BodyPartType::Move]));
    room.power_creeps.push(tower_disruptor(21, (23, 22), 500));
    room.power_creeps.push(PowerCreep { hits: 500, ..operator(22, Pos::new(22, 22).unwrap()) });
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_bunker5_ignores_harmless_hostiles_and_a_power_creep_the_volley_cannot_kill() {
    let mut room = stronghold_room(5);
    room.structures.push(make_tower(3, Pos::new(25, 22).unwrap(), UserId::INVADER, 500));
    room.creeps.push(hostile(20, (27, 22), &[BodyPartType::Work, BodyPartType::Move]));
    room.power_creeps.push(tower_disruptor(21, (23, 22), 1000));
    room.creeps.push(hostile(22, (26, 21), &[BodyPartType::Carry, BodyPartType::Move]));
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_bunker4_focuses_a_hostile_its_volley_kills_through_heal_and_tough() {
    use BodyPartType::{Attack, Heal, Move, RangedAttack, Tough, Work};
    let mut room = stronghold_room(4);
    room.structures.push(make_tower(3, Pos::new(25, 22).unwrap(), UserId::INVADER, 500));
    room.creeps.extend([
        hostile(20, (25, 18), &[Work; 10]),
        // Dies to the 600 volley only if its healer's 24 is ignored.
        hostile(21, (28, 22), &[Work, Work, Work, Work, Work, Move]),
        hostile(
            22,
            (28, 23),
            &[Tough, Tough, Tough, Tough, Tough, Tough, Tough, Tough, Heal, Heal],
        ),
        hostile(23, (21, 22), &[Work, Move]),
        hostile(25, (24, 20), &[Work]),
        guard(30, (25, 15), &[RangedAttack, Move]),
        guard(31, (25, 17), &[Attack, Move]),
    ]);
    // Boosted TOUGH soaks most of the volley off an otherwise killable 400 hits.
    let mut tough = hostile(24, (22, 24), &[Tough, Tough, Work, Move]);
    for part in &mut tough.body[..2] {
        part.boost = Some(ResourceType::CatalyzedGhodiumAlkalide);
    }
    room.creeps.push(tough);
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_bunker4_spreads_damage_when_no_hostile_dies() {
    use BodyPartType::{Attack, Move, RangedAttack, Work};
    let mut room = stronghold_room(4);
    room.structures.push(make_tower(3, Pos::new(25, 22).unwrap(), UserId::INVADER, 500));
    room.creeps.extend([
        hostile(20, (30, 30), &[Work; 10]),
        hostile(21, (31, 30), &[Work; 10]),
        hostile(22, (32, 30), &[Work; 10]),
        guard(30, (31, 27), &[RangedAttack, Move]),
        guard(31, (31, 31), &[Attack, Move]),
        guard(32, (34, 30), &[RangedAttack, Move]),
    ]);
    assert_parity(&room, 1000, &[vec![]]);
}

/// A `bunker{level}` core at `center` that deploys on tick `deploy_time - 1`.
fn deploying_room(level: u8, center: Pos, deploy_time: u32) -> RoomState {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), None, 0, None));
    let core = ObjId::from_u64(CORE_ID);
    room.structures.push(Structure {
        id: core,
        pos: center,
        owner: Some(UserId::INVADER),
        hits: INVADER_CORE_HITS,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level,
            deploy_time: Some(deploy_time),
            template_name: Some(format!("bunker{level}").into()),
            deposit_type: None,
            spawning: None,
            stronghold_id: Some(core),
            next_expand_time: None,
        },
    });
    let mut next = 100;
    place_deploying_stronghold(&mut room, core, center, level, deploy_time, &mut || {
        next += 1;
        ObjId::from_u64(next)
    });
    room
}

#[test]
fn diff_structures_deployed_this_tick_take_no_damage() {
    let mut room = deploying_room(1, Pos::new(25, 25).unwrap(), 1001);
    let mut c = Creep::new(
        ObjId::from_u64(20),
        "p",
        U1,
        Pos::new(25, 29).unwrap(),
        &[BodyPartType::RangedAttack, BodyPartType::Move],
    );
    c.age_time = Some(1500);
    room.creeps.push(c);
    let rma =
        (U1, Intent::Creep { actor: ObjId::from_u64(20), action: CreepAction::RangedMassAttack });
    assert_parity(&room, 1000, &[vec![rma.clone()], vec![rma]]);
}

/// A creep with energy on a container in the way of a deploying stronghold.
fn deploy_over_a_container(container: u64, creep: u64) -> RoomState {
    let center = Pos::new(25, 25).unwrap();
    let mut room = deploying_room(1, center, 1001);
    let tile = stronghold_tiles(center, 1, StructureType::Tower)[0];
    let mut store = Store::with_general_capacity(CONTAINER_CAPACITY);
    store.add_unchecked(ResourceType::Energy, 1900);
    room.structures.push(Structure {
        id: ObjId::from_u64(container),
        pos: tile,
        owner: None,
        hits: CONTAINER_HITS,
        hits_max: CONTAINER_HITS,
        store,
        off: false,
        data: StructureData::Container { next_decay_time: 1500 },
    });
    let body = [BodyPartType::Claim, BodyPartType::Carry, BodyPartType::Move];
    let mut c = Creep::new(ObjId::from_u64(creep), "p", U1, tile, &body);
    c.age_time = Some(1500);
    c.store.add_unchecked(ResourceType::Energy, 40);
    room.creeps.push(c);
    room
}

#[test]
fn diff_deploy_clears_a_tile_in_creation_order() {
    // An older container is wrecked before the creep dies; a newer one catches what it drops
    // first, and its ruin keeps that.
    assert_parity(&deploy_over_a_container(15, 20), 1000, &[vec![]]);
    assert_parity(&deploy_over_a_container(20, 15), 1000, &[vec![]]);
}

#[test]
fn diff_ruin_of_a_neutral_extractor_has_no_hits_max() {
    let center = Pos::new(25, 25).unwrap();
    let mut room = deploying_room(1, center, 1001);
    let pos = stronghold_tiles(center, 1, StructureType::Rampart)[0];
    let data = StructureData::Extractor { cooldown: 0 };
    let store = Store::default();
    room.structures.push(Structure {
        id: ObjId::from_u64(15),
        pos,
        owner: None,
        hits: 0,
        hits_max: 0,
        store,
        off: false,
        data,
    });
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_roads_deployed_this_tick_do_not_wear() {
    // The invader heads for the hostile and steps onto a road of the bunker deploying on 1002.
    let mut room = deploying_room(4, Pos::new(25, 23).unwrap(), 1003);
    room.creeps.push(invader(
        10,
        "invader1",
        Pos::new(26, 18).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Move],
    ));
    let mut hostile = player_creep(20, Pos::new(30, 29).unwrap());
    hostile.body = Creep::new(
        hostile.id,
        "p",
        U1,
        hostile.pos,
        &[BodyPartType::Move, BodyPartType::RangedAttack, BodyPartType::Move],
    )
    .body;
    room.creeps.push(hostile);
    assert_parity(&room, 1000, &[vec![], vec![], vec![]]);
}

#[test]
fn diff_deploy_kills_a_keeper_before_it_is_born() {
    let mut room = deploying_room(1, Pos::new(25, 25).unwrap(), 1002);
    let lair = stronghold_tiles(Pos::new(25, 25).unwrap(), 1, StructureType::Road)[0];
    room.structures.push(Structure {
        id: ObjId::from_u64(30),
        pos: lair,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: Some(1001) },
    });
    assert_parity(&room, 1000, &[vec![], vec![]]);
}

fn incoming_nuke(id: u64, pos: Pos, land_time: u32) -> Nuke {
    Nuke { id: ObjId::from_u64(id), pos, launch_room: "W3N3".parse().unwrap(), land_time }
}

#[test]
fn diff_spawns_tick_before_a_landing_nuke() {
    // RCL 2 allows one spawn; until the nuke lands, Spawn1 (nearer the controller) is the one
    // that refills, so Spawn0 must not refill on the landing tick either.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(25, 30).unwrap(), Some(U1), 2, None));
    room.structures.push(make_spawn(2, Pos::new(23, 19).unwrap(), U1, "Spawn0", 109, false));
    room.structures.push(make_spawn(3, Pos::new(24, 29).unwrap(), U1, "Spawn1", 200, false));
    room.nukes.push(incoming_nuke(10, Pos::new(22, 29).unwrap(), 1002));
    assert_parity(&room, 1000, &[vec![], vec![]]);
}

#[test]
fn diff_landing_nuke_spares_a_site_placed_that_tick() {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(22, 27).unwrap(), Some(U1), 7, None));
    room.nukes.push(incoming_nuke(10, Pos::new(26, 21).unwrap(), 1001));
    let site = Intent::Room(RoomAction::CreateConstructionSite {
        pos: Pos::new(30, 31).unwrap(),
        structure_type: StructureType::Road,
        name: None,
    });
    assert_parity(&room, 1000, &[vec![(U1, site)]]);
}

#[test]
fn diff_landing_nuke_spares_structures_deployed_that_tick() {
    let mut room = deploying_room(1, Pos::new(25, 25).unwrap(), 1001);
    room.nukes.push(incoming_nuke(90, Pos::new(26, 25).unwrap(), 1001));
    assert_parity(&room, 1000, &[vec![]]);
}

#[test]
fn diff_npc_paths_over_a_road_newer_than_the_wall_under_it() {
    // The keeper's way to its source is a long detour round the wall, or the road laid over
    // the wall at (24,25) later.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), None, 0, None));
    room.sources.push(Source {
        id: ObjId::from_u64(2),
        pos: Pos::new(27, 25).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    for y in 10..=40 {
        room.structures.push(Structure {
            id: ObjId::from_u64(10 + u64::from(y)),
            pos: Pos::new(24, y).unwrap(),
            owner: None,
            hits: 10_000,
            hits_max: overtick_types::constants::WALL_HITS_MAX,
            store: Store::default(),
            off: false,
            data: StructureData::ConstructedWall { decay_time: None, newbie_wall: false },
        });
    }
    let road = |id: u64| Structure {
        id: ObjId::from_u64(id),
        pos: Pos::new(24, 25).unwrap(),
        owner: None,
        hits: overtick_types::constants::ROAD_HITS,
        hits_max: overtick_types::constants::ROAD_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 5000 },
    };
    room.structures.push(road(60));
    let lair = Pos::new(22, 25).unwrap();
    room.structures.push(Structure {
        id: ObjId::from_u64(61),
        pos: lair,
        owner: None,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::KeeperLair { next_spawn_time: None },
    });
    let mut keeper = Creep::new(
        ObjId::from_u64(70),
        "Keeper00000000000000000000003d",
        UserId::SOURCE_KEEPER,
        lair,
        &[BodyPartType::Attack, BodyPartType::Move],
    );
    keeper.age_time = Some(1300);
    room.creeps.push(keeper);
    assert_parity(&room, 1000, &[vec![]]);
}

fn observer_room() -> RoomState {
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(22, 27).unwrap(), Some(U1), 8, None));
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(26, 21).unwrap(),
        owner: Some(U1),
        hits: OBSERVER_HITS,
        hits_max: OBSERVER_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Observer,
    });
    room
}

fn observe(room: &str) -> (UserId, Intent) {
    (U1, Intent::ObserveRoom { actor: ObjId::from_u64(2), target_room: room.parse().unwrap() })
}

#[test]
fn diff_observer_destroyed_by_a_landing_nuke_grants_no_vision() {
    let mut room = observer_room();
    room.nukes.push(incoming_nuke(10, Pos::new(26, 21).unwrap(), 1001));
    assert_parity(&room, 1000, &[vec![observe("W3N1")]]);
}

#[test]
fn diff_observer_sees_the_tick_its_room_is_unclaimed() {
    let unclaim =
        Intent::Controller { actor: ObjId::from_u64(1), action: ControllerAction::Unclaim };
    assert_parity(&observer_room(), 1000, &[vec![(U1, unclaim), observe("W3N1")]]);
}

#[test]
fn diff_spawn_due_the_tick_it_starts_hatches_after_older_creeps_move() {
    // A one-part creep under a level 5 `PWR_OPERATE_SPAWN` is due the tick it is ordered, before
    // official inserts it, so it hatches itself next tick in its own place in the object loop.
    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(25, 20).unwrap(), Some(U1), 8, None));
    room.structures.push(make_spawn(3, Pos::new(28, 27).unwrap(), U1, "Spawn1", 300, false));
    let operate = Effect { id: EffectId::PWR_OPERATE_SPAWN, level: 5, end_time: 1010 };
    room.effects.insert(ObjId::from_u64(3), SmallVec::from_elem(operate, 1));
    let body = [BodyPartType::Move];
    let mut older = Creep::new(ObjId::from_u64(20), "c0", U1, Pos::new(29, 26).unwrap(), &body);
    older.age_time = Some(1600);
    room.creeps.push(older);
    let mut hostile = Creep::new(ObjId::from_u64(21), "c3", U2, Pos::new(28, 26).unwrap(), &body);
    hostile.age_time = Some(1600);
    room.creeps.push(hostile);
    // The directions die with the spawn's `spawning`: the creep hatches by the default order.
    let action = SpawnAction::SpawnCreep {
        name: "n".into(),
        body: vec![BodyPartType::Move],
        directions: Some(SmallVec::from_slice(&[Direction::Bottom])),
        energy_structures: None,
    };
    let first = (U1, Intent::Spawn { actor: ObjId::from_u64(3), action });
    let step = (
        U1,
        Intent::Creep {
            actor: ObjId::from_u64(20),
            action: CreepAction::Move(Direction::BottomRight),
        },
    );
    assert_parity(&room, 1004, &[vec![first], vec![step]]);
}

/// A creep back from a walk off the map, or arrived from the next room, keeps its creation slot:
/// the older creep a newer one pulls onto the edge adds its fatigue before the edge clears it.
#[test]
fn diff_creeps_keep_creation_order_across_rooms() {
    let home: RoomName = "W0N1".parse().unwrap();
    let west: RoomName = "W1N1".parse().unwrap();
    let at = |x, y| Pos::new(x, y).unwrap();
    let creep = |id, name: &str, pos, parts: &[BodyPartType]| {
        let mut c = Creep::new(ObjId::from_u64(id), name, U1, pos, parts);
        c.age_time = Some(2000);
        c
    };
    let heavy = [
        BodyPartType::Tough,
        BodyPartType::Tough,
        BodyPartType::Tough,
        BodyPartType::Work,
        BodyPartType::Claim,
        BodyPartType::Move,
    ];
    let puller = [BodyPartType::Move, BodyPartType::Move, BodyPartType::Carry];
    let pull = |dir| {
        vec![
            (U1, Intent::Creep { actor: ObjId::from_u64(2), action: CreepAction::Move(dir) }),
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(2),
                    action: CreepAction::Pull(ObjId::from_u64(1)),
                },
            ),
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(1),
                    action: CreepAction::MoveToCreep(ObjId::from_u64(2)),
                },
            ),
        ]
    };
    let tick = |room, batch| WorldTick { room: [(room, batch)].into(), global: Vec::new() };

    // North of W0N1 is no room: the older creep stays on the edge.
    let mut lone = RoomState::empty(home, Terrain::plain());
    lone.creeps.push(creep(1, "old", at(20, 0), &heavy));
    lone.creeps.push(creep(2, "new", at(20, 1), &puller));
    let world = world_of(&lone, 100);
    let ticks = [WorldTick::default(), tick(home, pull(Direction::Top))];
    assert_eq!(world_parity_diff(&world, &ticks), None);

    // The older creep crosses from W0N1 into W1N1, where the newer one waits.
    let mut east = RoomState::empty(home, Terrain::plain());
    east.creeps.push(creep(1, "old", at(0, 20), &heavy));
    let mut room = RoomState::empty(west, Terrain::plain());
    room.creeps.push(creep(2, "new", at(48, 20), &puller));
    let mut world = world_of(&east, 100);
    world.insert_room(room);
    let ticks = [WorldTick::default(), tick(west, pull(Direction::Right))];
    assert_eq!(world_parity_diff(&world, &ticks), None);
}

/// `createFlag` without a name takes it when called, against the tick's start: `Flag1` stays
/// taken though the same tick removes it.
#[test]
fn diff_unnamed_flag_is_named_against_the_ticks_start() {
    use overtick_types::{Color, Flag, FlagAction};
    let home: RoomName = "W1N1".parse().unwrap();
    let mut world = world_of(&RoomState::empty(home, Terrain::plain()), 100);
    let flag = Flag {
        name: "Flag1".into(),
        owner: U1,
        room: home,
        pos: Pos::new(5, 5).unwrap(),
        color: Color::Red,
        secondary_color: Color::Red,
    };
    world.flags.insert((U1, flag.name.clone()), flag);
    let create = FlagAction::Create {
        room: home,
        pos: Pos::new(9, 9).unwrap(),
        name: None,
        color: Color::Blue,
        secondary_color: Color::Blue,
    };
    let tick = WorldTick {
        room: BTreeMap::new(),
        global: vec![
            (U1, GlobalIntent::Flag(FlagAction::Remove { name: "Flag1".into() })),
            (U1, GlobalIntent::Flag(create.clone())),
            (U1, GlobalIntent::Flag(create)),
        ],
    };
    assert_eq!(world_parity_diff(&world, &[tick]), None);
}

/// A cancelled deletion and a new one in the same tick: official cancels by id, so the delete
/// still sees the stored `deleteTime` and does nothing.
#[test]
fn diff_power_creep_delete_after_cancel_in_one_tick_stays_cancelled() {
    use overtick_types::{PowerClass, PowerCreepAccount, PowerCreepGlobalAction};
    let home: RoomName = "W1N1".parse().unwrap();
    let mut world = world_of(&RoomState::empty(home, Terrain::plain()), 100);
    let id = ObjId::from_u64(7);
    let account = |delete_time| PowerCreepAccount {
        id,
        name: "op".into(),
        owner: U1,
        class: PowerClass::Operator,
        level: 0,
        hits_max: POWER_CREEP_HITS,
        store_capacity: POWER_CREEP_CARRY,
        powers: BTreeMap::new(),
        spawn_cooldown_time: Some(0),
        delete_time,
        room: None,
    };
    let pc = |a| GlobalIntent::PowerCreep(a);
    for (deleting, order) in [
        (
            Some(30_000),
            [PowerCreepGlobalAction::CancelDelete { id }, PowerCreepGlobalAction::Delete { id }],
        ),
        (
            None,
            [PowerCreepGlobalAction::Delete { id }, PowerCreepGlobalAction::CancelDelete { id }],
        ),
    ] {
        world.power_creeps.insert(id, account(deleting));
        let global = order.into_iter().map(|a| (U1, pc(a))).collect();
        let tick = WorldTick { room: BTreeMap::new(), global };
        assert_eq!(world_parity_diff(&world, &[tick]), None);
    }
}

#[test]
fn a_refused_spawn_site_leaves_the_hundredth_site_to_another_room() {
    let (first, second): (RoomName, RoomName) = ("E1N1".parse().unwrap(), "E2N1".parse().unwrap());
    let at = |x, y| Pos::new(x, y).unwrap();
    let mut a = RoomState::empty(first, Terrain::plain());
    a.structures.push(make_controller(1, at(5, 5), Some(U1), 8, None));
    let mut b = RoomState::empty(second, Terrain::plain());
    b.structures.push(make_controller(2, at(5, 5), Some(U1), 8, None));
    b.structures.push(make_spawn(3, at(10, 10), U1, "S1", 300, false));
    b.sites.extend((0..99).map(|i| ConstructionSite {
        id: ObjId::from_u64(100 + u64::from(i)),
        pos: at(2 + i % 40, 20 + i / 40),
        owner: U1,
        structure_type: StructureType::Road,
        progress: 0,
        progress_total: 300,
        name: None,
    }));
    let mut world = world_of(&a, 100);
    world.insert_room(b);
    let site = |pos, structure_type, name: Option<&str>| {
        let name = name.map(Into::into);
        vec![(U1, Intent::Room(RoomAction::CreateConstructionSite { pos, structure_type, name }))]
    };
    let intents = [
        (first, site(at(30, 30), StructureType::Spawn, Some("S1"))),
        (second, site(at(30, 30), StructureType::Road, None)),
    ];
    let codes = world.step(&intents.into()).codes;
    assert_eq!(codes[&first], [ErrorCode::InvalidArgs]);
    assert_eq!(codes[&second], [ErrorCode::Ok]);
}

#[test]
fn a_room_without_intents_ends_the_tick_as_one_whose_intent_was_refused() {
    use overtick_types::RoomStatusKind;

    let name: RoomName = "E1N1".parse().unwrap();
    for status in [RoomStatusKind::Novice, RoomStatusKind::Respawn, RoomStatusKind::Normal] {
        let mut room = RoomState::empty(name, Terrain::plain());
        room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, Some(101)));
        room.structures.push(make_spawn(2, Pos::new(24, 25).unwrap(), U1, "S1", 300, false));
        room.nukes.push(Nuke {
            id: ObjId::from_u64(3),
            pos: Pos::new(25, 25).unwrap(),
            launch_room: "E2N1".parse().unwrap(),
            land_time: 101,
        });
        let mut quiet = world_of(&room, 100);
        quiet.set_room_status(name, status, Some(200));
        let mut busy = quiet.clone();
        let refused = Intent::Creep { actor: ObjId::from_u64(9), action: CreepAction::Suicide };
        quiet.step(&BTreeMap::new());
        busy.step(&BTreeMap::from([(name, vec![(U1, refused)])]));
        assert_eq!(quiet.rooms[&name], busy.rooms[&name], "{status:?}");
        let struck = quiet.rooms[&name].structure(ObjId::from_u64(2)).is_none();
        assert_eq!(struck, status == RoomStatusKind::Normal, "{status:?}");
    }
}

/// Two creeps want one tile. The first is the faster of them once it has built with all its
/// energy, and is gone by the time the moves are decided.
fn contested_tile() -> (RoomState, Vec<(UserId, Intent)>) {
    use BodyPartType::{Carry, Move, Work};

    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), Some(U1), 2, Some(20_000)));
    room.structures.push(make_spawn(2, Pos::new(9, 8).unwrap(), U1, "S1", 300, false));
    let site = ObjId::from_u64(3);
    room.sites.push(ConstructionSite {
        id: site,
        pos: Pos::new(13, 10).unwrap(),
        owner: U1,
        structure_type: StructureType::Extension,
        progress: 0,
        progress_total: 3000,
        name: None,
    });
    let builder = ObjId::from_u64(10);
    let mut c = Creep::new(builder, "b", U1, Pos::new(10, 9).unwrap(), &[Work, Carry, Move]);
    c.age_time = Some(1500);
    c.store.add_unchecked(ResourceType::Energy, 5);
    room.creeps.push(c);
    let rival = ObjId::from_u64(11);
    let body = [Work, Work, Work, Move, Move];
    let mut c = Creep::new(rival, "r", U1, Pos::new(10, 11).unwrap(), &body);
    c.age_time = Some(1500);
    room.creeps.push(c);
    let intents = [
        (builder, CreepAction::Move(Direction::Bottom)),
        (builder, CreepAction::Build(site)),
        (rival, CreepAction::Move(Direction::Top)),
    ]
    .map(|(actor, action)| (U1, Intent::Creep { actor, action }));
    (room, intents.to_vec())
}

#[test]
fn diff_a_creep_that_dies_competes_for_its_tile_as_it_was_at_its_death() {
    let (room, intents) = contested_tile();
    let builder = ObjId::from_u64(10);
    let suicide = Intent::Creep { actor: builder, action: CreepAction::Suicide };
    let recycle =
        Intent::Spawn { actor: ObjId::from_u64(2), action: SpawnAction::RecycleCreep(builder) };
    for death in [suicide, recycle] {
        let mut tick = intents.clone();
        tick.push((U1, death));
        assert_parity(&room, 1000, &[tick]);
    }
}

#[test]
fn diff_boosted_tough_rounds_what_it_absorbs() {
    use BodyPartType::{Move, RangedAttack, Tough};

    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let mut tank =
        Creep::new(ObjId::from_u64(10), "t", U2, Pos::new(10, 10).unwrap(), &[Tough, Move]);
    tank.age_time = Some(1500);
    tank.body[0].boost = Some(ResourceType::GhodiumOxide);
    room.creeps.push(tank);
    // From three tiles away each part does 1 damage: 0.6 of the 2 is absorbed.
    let shooter = ObjId::from_u64(11);
    let body = [RangedAttack, RangedAttack, Move];
    let mut c = Creep::new(shooter, "s", U1, Pos::new(13, 10).unwrap(), &body);
    c.age_time = Some(1500);
    room.creeps.push(c);
    let volley = Intent::Creep { actor: shooter, action: CreepAction::RangedMassAttack };
    assert_parity(&room, 1000, &[vec![(U1, volley)]]);
}

#[test]
fn diff_a_wounded_creep_drops_energy_before_minerals() {
    use BodyPartType::{Attack, Carry, Move};

    let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
    let hauler = ObjId::from_u64(10);
    let mut c = Creep::new(hauler, "h", U2, Pos::new(10, 10).unwrap(), &[Carry, Carry, Move]);
    c.age_time = Some(1500);
    c.store.add_unchecked(ResourceType::Oxygen, 60);
    c.store.add_unchecked(ResourceType::Energy, 40);
    room.creeps.push(c);
    let attacker = ObjId::from_u64(11);
    let mut c = Creep::new(attacker, "a", U1, Pos::new(11, 10).unwrap(), &[Attack; 4]);
    c.age_time = Some(1500);
    room.creeps.push(c);
    let attack = Intent::Creep { actor: attacker, action: CreepAction::Attack(hauler) };
    assert_parity(&room, 1000, &[vec![(U1, attack)]]);
}

#[test]
fn diff_a_fresh_deposit_cools_down_from_two_ticks_on() {
    let mut room = RoomState::empty("W0N0".parse().unwrap(), Terrain::plain());
    let miner = ObjId::from_u64(10);
    let body = [BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move];
    let mut c = Creep::new(miner, "m", U1, Pos::new(10, 10).unwrap(), &body);
    c.age_time = Some(1500);
    room.creeps.push(c);
    // The next unit gives the first a cooldown of 1, which officially is none, and the second one of 2.
    for (id, harvested, y) in [(1, 300, 9), (2, 400, 11)] {
        room.deposits.push(Deposit {
            id: ObjId::from_u64(id),
            pos: Pos::new(10, y).unwrap(),
            deposit_type: ResourceType::Mist,
            harvested,
            cooldown_time: 0,
            decay_time: 50_000,
        });
    }
    let harvest = |id| {
        vec![(
            U1,
            Intent::Creep { actor: miner, action: CreepAction::Harvest(ObjId::from_u64(id)) },
        )]
    };
    assert_parity(&room, 1000, &[harvest(1), harvest(1), harvest(2), harvest(2), harvest(2)]);
}
