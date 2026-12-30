#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use overtick_engine::{
    Bot, ChainedMod, DirectorConfig, IntentSink, RoomState, Season12Mod, SectorConfig, SimRunner,
    World, WorldDirectorMod, WorldSnapshot, generate_sector_world, spawn_satellite_core,
};
use overtick_pathfinder::{Goal, RoomDecision, SearchOpts, WorldPos};
use overtick_types::{
    BodyPartType, Creep, CreepAction, Effect, EffectId, ErrorCode, Intent, Nuke, ObjId, Pos,
    ResourceType, RoomName, Source, SpawnAction, Store, Structure, StructureData, StructureType,
    Terrain, UserId,
    constants::{
        CONTROLLER_RESERVE_MAX, INVADER_CORE_HITS, INVADERS_ENERGY_GOAL, OBSERVER_HITS,
        SPAWN_ENERGY_CAPACITY, SPAWN_HITS, TERMINAL_CAPACITY, TERMINAL_COOLDOWN, TERMINAL_HITS,
        TOWER_CAPACITY, TOWER_HITS, terminal_energy_cost,
    },
};
use smallvec::SmallVec;

const U1: UserId = UserId(1);
const U2: UserId = UserId(2);

fn make_controller(id: u64, pos: Pos, owner: UserId, level: u8) -> Structure {
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level,
            progress: 0,
            downgrade_time: Some(20_100),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    }
}

fn make_terminal(id: u64, pos: Pos, owner: UserId, energy: u32, hydrogen: u32) -> Structure {
    let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
    store.add(ResourceType::Energy, energy);
    store.add(ResourceType::Hydrogen, hydrogen);
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    }
}

#[test]
fn terminal_inter_room_send_and_observer_vision() {
    let w1n1: RoomName = "W1N1".parse().unwrap();
    let w2n1: RoomName = "W2N1".parse().unwrap();

    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");

    let mut r1 = RoomState::empty(w1n1, Terrain::plain());
    r1.structures.push(make_controller(1, Pos::new(5, 5).unwrap(), U1, 8));
    r1.structures.push(make_terminal(2, Pos::new(10, 10).unwrap(), U1, 5000, 1000));
    r1.structures.push(Structure {
        id: ObjId::from_u64(3),
        pos: Pos::new(12, 10).unwrap(),
        owner: Some(U1),
        hits: OBSERVER_HITS,
        hits_max: OBSERVER_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Observer,
    });

    // W2N1 is owned by U2: U1 has zero vision until Observer scans it.
    let mut r2 = RoomState::empty(w2n1, Terrain::plain());
    r2.structures.push(make_controller(10, Pos::new(5, 5).unwrap(), U2, 6));
    r2.structures.push(make_terminal(11, Pos::new(20, 20).unwrap(), U2, 1000, 0));

    world.insert_room(r1);
    world.insert_room(r2);

    assert!(WorldSnapshot::for_user(&world, U1).room(w2n1).is_none());

    let mut intents = BTreeMap::new();
    intents.insert(
        w1n1,
        vec![
            (
                U1,
                Intent::TerminalSend {
                    actor: ObjId::from_u64(2),
                    resource: ResourceType::Hydrogen,
                    amount: 1000,
                    target_room: w2n1,
                    description: None,
                },
            ),
            (U1, Intent::ObserveRoom { actor: ObjId::from_u64(3), target_room: w2n1 }),
        ],
    );

    let report = world.step(&intents);
    assert_eq!(report.codes[&w1n1], vec![ErrorCode::Ok, ErrorCode::Ok]);

    let expected_cost = terminal_energy_cost(1000, w1n1.distance_to(w2n1));
    let src_term = world.rooms[&w1n1].structure(ObjId::from_u64(2)).unwrap();
    assert_eq!(src_term.store.amount(ResourceType::Hydrogen), 0);
    assert_eq!(src_term.store.amount(ResourceType::Energy), 5000 - expected_cost);
    assert!(matches!(
        src_term.data,
        StructureData::Terminal { cooldown_time } if cooldown_time == 100 + TERMINAL_COOLDOWN
    ));

    let dst_term = world.rooms[&w2n1].structure(ObjId::from_u64(11)).unwrap();
    assert_eq!(dst_term.store.amount(ResourceType::Hydrogen), 1000);

    // Next tick: U1 now sees W2N1 via Observer!
    assert!(WorldSnapshot::for_user(&world, U1).room(w2n1).is_some());

    // Sending again while on cooldown returns ERR_TIRED; Observer vision expires when not refreshed.
    let mut tick2 = BTreeMap::new();
    tick2.insert(
        w1n1,
        vec![(
            U1,
            Intent::TerminalSend {
                actor: ObjId::from_u64(2),
                resource: ResourceType::Energy,
                amount: 100,
                target_room: w2n1,
                description: None,
            },
        )],
    );
    let report2 = world.step(&tick2);
    assert_eq!(report2.codes[&w1n1], vec![ErrorCode::Tired]);
    assert!(WorldSnapshot::for_user(&world, U1).room(w2n1).is_none());
}

#[derive(Default)]
struct ColonyBot {
    upgrading: bool,
}

impl Bot for ColonyBot {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
        let Some((&room_name, room)) = snapshot.rooms().iter().next() else {
            return;
        };
        let Some(source) = room.sources.first() else {
            return;
        };
        let Some(ctrl) = room.controller() else {
            return;
        };

        if snapshot.my_creeps().next().is_none()
            && let Some((_, spawn)) = snapshot.my_spawns().next()
        {
            let _ = sink.submit(
                room_name,
                Intent::Spawn {
                    actor: spawn.id,
                    action: SpawnAction::SpawnCreep {
                        name: "worker".into(),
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
            return;
        }

        for (rname, creep) in snapshot.my_creeps() {
            if creep.spawning {
                continue;
            }
            if creep.store.amount(ResourceType::Energy) == 0 {
                self.upgrading = false;
            } else if creep.store.free_for(ResourceType::Energy) == 0 {
                self.upgrading = true;
            }

            let (target_id, target_pos, range) =
                if self.upgrading { (ctrl.id, ctrl.pos, 3) } else { (source.id, source.pos, 1) };

            if creep.pos.in_range_to(target_pos, range) {
                let action = if self.upgrading {
                    CreepAction::UpgradeController(target_id)
                } else {
                    CreepAction::Harvest(target_id)
                };
                let _ = sink.submit(rname, Intent::Creep { actor: creep.id, action });
            } else {
                let res = snapshot.pathfind(
                    WorldPos::new(rname, creep.pos),
                    &[Goal { pos: WorldPos::new(rname, target_pos), range: u32::from(range) }],
                    &SearchOpts::default(),
                    |_| RoomDecision::Default,
                );
                if let Some(next) = res.path.first()
                    && let Some(dir) = creep.pos.direction_to(next.pos)
                {
                    let _ = sink.submit(
                        rname,
                        Intent::Creep { actor: creep.id, action: CreepAction::Move(dir) },
                    );
                }
            }
        }
    }
}

fn build_starter_world() -> World {
    let w1n1: RoomName = "W1N1".parse().unwrap();
    let mut world = World::new(0);
    let mut room = RoomState::empty(w1n1, Terrain::plain());
    room.structures.push(make_controller(1, Pos::new(28, 25).unwrap(), U1, 1));
    let mut spawn_store =
        Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    spawn_store.add(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: ObjId::from_u64(2),
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: spawn_store,
        off: false,
        data: StructureData::Spawn { name: "Spawn1".into(), spawning: None },
    });
    room.sources.push(Source {
        id: ObjId::from_u64(3),
        pos: Pos::new(22, 25).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    world.insert_room(room);
    world
}

#[test]
fn step_report_includes_processor_rejections() {
    use overtick_types::{FlagAction, GlobalIntent};

    struct Sandbox;

    impl Bot for Sandbox {
        fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
            let (room, spawn) = snapshot.my_spawns().next().unwrap();
            let cancel = Intent::Spawn { actor: spawn.id, action: SpawnAction::CancelSpawning };
            let remove = GlobalIntent::Flag(FlagAction::Remove { name: "missing".into() });
            assert_eq!(sink.submit_global(remove.clone()), Err(ErrorCode::NotFound));
            ColonyBot::default().tick(snapshot, sink);
            sink.accept_prevalidated(
                BTreeMap::from([(room, vec![(U1, cancel)])]),
                vec![(U1, remove)],
            );
            sink.set_raw_memory(vec![1]).unwrap();
        }
    }

    let mut sim = SimRunner::new(build_starter_world());
    sim.seat_bot(U1, "alice", Box::new(Sandbox));
    let report = sim.step_tick();
    let room = "W1N1".parse().unwrap();
    assert_eq!(report.codes[&room], [ErrorCode::Ok, ErrorCode::InvalidTarget]);
    assert_eq!(report.global_codes, [ErrorCode::NotFound]);
    assert_eq!(sim.raw_memory(U1), &[1]);
    assert_eq!(sim.world().time, 1);
}

#[test]
fn restored_segments_are_visible_on_the_first_tick() {
    struct Reader;

    impl Bot for Reader {
        fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
            assert_eq!(snapshot.segment(7), Some("saved"));
            assert_eq!(snapshot.segment(3), Some(""));
            assert_eq!(snapshot.segment(4), None);
            sink.set_active_segments(vec![4]).unwrap();
        }
    }

    let mut sim = SimRunner::new(World::new(100));
    sim.set_segment(U1, 7, "saved".into());
    sim.set_segment(U1, 4, "inactive".into());
    sim.set_active_segments(U1, vec![7, 3]).unwrap();
    sim.seat_bot(U1, "alice", Box::new(Reader));

    sim.step_tick();
    assert_eq!(sim.active_segments(U1), &[4]);
    assert!(sim.active_segments(U2).is_empty());
}

#[test]
fn invalid_active_segments_leave_the_selection_unchanged() {
    let mut sim = SimRunner::new(World::new(100));
    sim.set_active_segments(U1, vec![7, 3]).unwrap();
    assert_eq!(sim.set_active_segments(U1, vec![u8::MAX]), Err(ErrorCode::InvalidArgs));
    assert_eq!(sim.active_segments(U1), &[7, 3]);
}

#[test]
fn native_bot_full_colony_loop_is_deterministic_and_levels_rcl2() {
    let mut sim_a = SimRunner::new(build_starter_world());
    sim_a.seat_bot(U1, "alice", Box::new(ColonyBot::default()));
    sim_a.run_ticks(220);

    let mut sim_b = SimRunner::new(build_starter_world());
    sim_b.seat_bot(U1, "alice", Box::new(ColonyBot::default()));
    sim_b.run_ticks(220);

    let w1n1: RoomName = "W1N1".parse().unwrap();
    assert_eq!(sim_a.world().rooms[&w1n1], sim_b.world().rooms[&w1n1]);
    assert_eq!(sim_a.world().users[&U1], sim_b.world().users[&U1]);

    let ctrl = sim_a.world().rooms[&w1n1].controller().unwrap();
    let StructureData::Controller { level, .. } = ctrl.data else {
        panic!("expected controller");
    };
    assert!(level >= 2, "expected colony bot to reach RCL 2, got RCL {level}");
    assert!(sim_a.world().users[&U1].gcl >= 200);
}

#[test]
fn invader_core_reserve_tower_defense_destroy_and_collapse() {
    let rname: RoomName = "E4N4".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");

    let mut room = RoomState::empty(rname, Terrain::plain());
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
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    });
    let core_id = ObjId::from_u64(2);
    room.structures.push(Structure {
        id: core_id,
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(UserId::INVADER),
        hits: 30,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level: 1,
            deploy_time: None,
            template_name: None,
            deposit_type: None,
            spawning: None,
            stronghold_id: None,
            next_expand_time: None,
        },
    });
    room.effects.insert(
        core_id,
        SmallVec::from_slice(&[Effect { id: EffectId::COLLAPSE_TIMER, level: 1, end_time: 5000 }]),
    );
    let tower_id = ObjId::from_u64(3);
    let mut tower_store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    tower_store.add(ResourceType::Energy, 500);
    room.structures.push(Structure {
        id: tower_id,
        pos: Pos::new(24, 25).unwrap(),
        owner: Some(UserId::INVADER),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store: tower_store,
        off: false,
        data: StructureData::Tower,
    });
    let raider_id = ObjId::from_u64(4);
    room.creeps.push(Creep::new(
        raider_id,
        "raider",
        U1,
        Pos::new(26, 25).unwrap(),
        &[BodyPartType::Tough; 10],
    ));
    world.insert_room(room);

    // Tick 100: InvaderCore reserves controller (+2 ticks) and stronghold tower shoots raider!
    world.step(&BTreeMap::new());
    let r = &world.rooms[&rname];
    assert!(r.creep(raider_id).unwrap().hits < 1000, "stronghold tower should fire on raider");
    match &r.controller().unwrap().data {
        StructureData::Controller { reservation: Some(res), .. } => {
            assert_eq!(res.user, UserId::INVADER);
            assert!(res.end_time > 100);
        }
        other => panic!("expected invader reservation, got {other:?}"),
    }

    // Tick 101: melee attacker kills core -> controller reset & Ruin decay extended to 5000!
    let killer_id = ObjId::from_u64(5);
    world.rooms.get_mut(&rname).unwrap().creeps.push(Creep::new(
        killer_id,
        "killer",
        U1,
        Pos::new(25, 24).unwrap(),
        &[BodyPartType::Attack],
    ));
    let mut intents = BTreeMap::new();
    intents.insert(
        rname,
        vec![(U1, Intent::Creep { actor: killer_id, action: CreepAction::Attack(core_id) })],
    );
    world.step(&intents);
    let r = &world.rooms[&rname];
    assert!(r.structure(core_id).is_none());
    assert_eq!(r.ruins.len(), 1);
    assert_eq!(r.ruins[0].decay_time, 5000);
    assert!(r.controller().unwrap().owner.is_none());
    assert!(matches!(
        r.controller().unwrap().data,
        StructureData::Controller { level: 0, reservation: Some(_), .. }
    ));

    // Collapse timer expiry clears InvaderCore cleanly without player intervention
    let core2_id = ObjId::from_u64(6);
    let rm = world.rooms.get_mut(&rname).unwrap();
    rm.structures.push(Structure {
        id: core2_id,
        pos: Pos::new(25, 25).unwrap(),
        owner: Some(UserId::INVADER),
        hits: INVADER_CORE_HITS,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level: 1,
            deploy_time: None,
            template_name: None,
            deposit_type: None,
            spawning: None,
            stronghold_id: None,
            next_expand_time: None,
        },
    });
    rm.effects.insert(
        core2_id,
        SmallVec::from_slice(&[Effect { id: EffectId::COLLAPSE_TIMER, level: 1, end_time: 102 }]),
    );
    world.step(&BTreeMap::new());
    assert!(world.rooms[&rname].structure(core2_id).is_none());
}

#[test]
fn event_driven_room_sleep_is_bit_exact_with_forced_every_tick() {
    let build = || {
        let mut world = World::new(100);
        world.register_user(U1, "alice");

        // Room 1: Roads + Containers + Rampart + PowerBank decaying at different future ticks
        let r1: RoomName = "E0N0".parse().unwrap();
        let mut rm1 = RoomState::empty(r1, Terrain::plain());
        rm1.structures.push(Structure {
            id: ObjId::from_u64(1),
            pos: Pos::new(10, 10).unwrap(),
            owner: None,
            hits: 5000,
            hits_max: 5000,
            store: Store::default(),
            off: false,
            data: StructureData::Road { next_decay_time: 140 },
        });
        rm1.structures.push(Structure {
            id: ObjId::from_u64(2),
            pos: Pos::new(12, 12).unwrap(),
            owner: None,
            hits: 10_000,
            hits_max: 250_000,
            store: Store::with_general_capacity(2000),
            off: false,
            data: StructureData::Container { next_decay_time: 165 },
        });
        rm1.structures.push(Structure {
            id: ObjId::from_u64(3),
            pos: Pos::new(14, 14).unwrap(),
            owner: None,
            hits: 2_000_000,
            hits_max: 2_000_000,
            store: Store::default(),
            off: false,
            data: StructureData::PowerBank { decay_time: 190 },
        });
        world.insert_room(rm1);

        // Room 2: Permanent Portal (should deep-sleep with zero scheduled wake!) + decaying Portal
        let r2: RoomName = "E1N0".parse().unwrap();
        let mut rm2 = RoomState::empty(r2, Terrain::plain());
        rm2.structures.push(Structure {
            id: ObjId::from_u64(10),
            pos: Pos::new(25, 25).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Portal {
                destination_room: r1,
                destination_pos: Pos::new(25, 25).unwrap(),
                decay_time: None,
                unstable_time: None,
            },
        });
        rm2.structures.push(Structure {
            id: ObjId::from_u64(11),
            pos: Pos::new(26, 25).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Portal {
                destination_room: r1,
                destination_pos: Pos::new(26, 25).unwrap(),
                decay_time: Some(150),
                unstable_time: None,
            },
        });
        world.insert_room(rm2);

        // Room 3: KeeperLair scheduled to spawn at tick 175 + Source regenerating at 130
        let r3: RoomName = "E2N0".parse().unwrap();
        let mut rm3 = RoomState::empty(r3, Terrain::plain());
        rm3.sources.push(Source {
            id: ObjId::from_u64(20),
            pos: Pos::new(20, 20).unwrap(),
            energy: 500,
            energy_capacity: 4000,
            next_regeneration_time: Some(130),
            invader_harvested: 0,
        });
        rm3.structures.push(Structure {
            id: ObjId::from_u64(21),
            pos: Pos::new(22, 20).unwrap(),
            owner: Some(UserId::SOURCE_KEEPER),
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::KeeperLair { next_spawn_time: Some(175) },
        });
        world.insert_room(rm3);

        // Room 4: Pure empty room with permanent portal only -> sleeps immediately forever
        let r4: RoomName = "E3N0".parse().unwrap();
        world.insert_room(RoomState::empty(r4, Terrain::plain()));

        world
    };

    let mut lazy = build();
    let mut eager = build();
    let empty = BTreeMap::new();
    let mut lazy_active_room_ticks = 0usize;

    for _ in 0..120 {
        lazy_active_room_ticks += lazy.active_rooms.len();
        lazy.step(&empty);

        eager.active_rooms = eager.rooms.keys().copied().collect();
        eager.step(&empty);
    }

    assert_eq!(lazy.rooms, eager.rooms, "event-driven sleep diverged from forced every-tick");
    assert_eq!(lazy.time, eager.time);
    // 4 rooms * 120 ticks = 480 room-ticks; lazy sleep should skip the vast majority!
    assert!(
        lazy_active_room_ticks < 100,
        "expected lazy sleep to skip idle room ticks, ran {lazy_active_room_ticks}/480"
    );
}

#[test]
fn keepers_with_nobody_to_fight_do_not_keep_their_rooms_awake() {
    let [keeper_room, visited, highway] =
        ["E4N4", "E5N4", "E0N3"].map(|r| r.parse::<RoomName>().unwrap());
    let mut lazy =
        generate_sector_world(SectorConfig { enable_highway_lairs: true, ..Default::default() });
    lazy.rooms.retain(|name, _| [keeper_room, visited, highway].contains(name));
    lazy.active_rooms.retain(|name| lazy.rooms.contains_key(name));
    lazy.register_user(U1, "alice");
    lazy.rooms.get_mut(&keeper_room).unwrap().nukes.push(Nuke {
        id: ObjId::from_u64(900_000),
        pos: Pos::new(25, 25).unwrap(),
        launch_room: visited,
        land_time: 1_000,
    });
    let mut eager = lazy.clone();

    let season12 = Season12Mod::default();
    let mut awake: BTreeMap<RoomName, u32> = BTreeMap::new();
    let mut wounded = 0;
    for tick in 0..2_500 {
        // The first visitor just dies; the second one strikes back and wounds the keeper.
        if tick == 700 || tick == 1_100 {
            for world in [&mut lazy, &mut eager] {
                let room = world.rooms.get_mut(&visited).unwrap();
                let keeper = room.creeps.iter().find(|c| c.owner == UserId::SOURCE_KEEPER);
                let pos = keeper.unwrap().pos;
                let spot = room.sources.iter().find(|s| s.pos.range_to(pos) <= 1).unwrap().pos;
                let mut body = vec![BodyPartType::Move];
                if tick == 1_100 {
                    body = vec![BodyPartType::Attack; 20];
                }
                room.creeps.push(Creep::new(
                    ObjId::from_u64(900_000 + tick),
                    "visitor",
                    U1,
                    spot,
                    &body,
                ));
                world.active_rooms.insert(visited);
            }
        }
        eager.active_rooms = eager.rooms.keys().copied().collect();
        for &name in &lazy.active_rooms {
            *awake.entry(name).or_default() += 1;
        }
        lazy.step_with_mod(&BTreeMap::new(), &season12);
        eager.step_with_mod(&BTreeMap::new(), &season12);
        assert_eq!(lazy.rooms, eager.rooms, "after tick {tick}");
        wounded += u32::from(
            lazy.rooms[&visited]
                .creeps
                .iter()
                .any(|c| c.owner == UserId::SOURCE_KEEPER && c.hits < c.hits_max),
        );
    }
    assert!(wounded > 0, "no visitor wounded a keeper");
    assert!(awake[&keeper_room] < 250, "{awake:?}");
    // Its keeper tears down the terminal node.
    assert!(awake[&highway] > 1_000, "{awake:?}");
}

#[test]
fn a_satellite_core_with_a_full_reservation_does_not_keep_its_room_awake() {
    let name: RoomName = "E1N1".parse().unwrap();
    let mut lazy = generate_sector_world(SectorConfig::default());
    lazy.rooms.retain(|&n, _| n == name);
    lazy.active_rooms.retain(|&n| n == name);
    lazy.register_user(U1, "alice");
    let collapse = Effect { id: EffectId::COLLAPSE_TIMER, level: 0, end_time: 9_000 };
    spawn_satellite_core(&mut lazy, name, None, &[collapse], 7).unwrap();
    let mut eager = lazy.clone();
    let left = |world: &World| match world.rooms[&name].controller().unwrap().data {
        StructureData::Controller { reservation: Some(ref r), .. } => r.end_time - world.time,
        _ => 0,
    };

    let controller = lazy.rooms[&name].controller().unwrap().id;
    let visitor = ObjId::from_u64(900_000);
    let mut awake = 0;
    for tick in 0..9_100 {
        let mut intents = BTreeMap::new();
        if tick == 7_000 {
            for world in [&mut lazy, &mut eager] {
                let room = world.rooms.get_mut(&name).unwrap();
                let spot = room.controller().unwrap().pos;
                let body = [BodyPartType::Claim; 10];
                room.creeps.push(Creep::new(visitor, "visitor", U1, spot, &body));
            }
        }
        if (7_000..7_030).contains(&tick) {
            let action = CreepAction::AttackController(controller);
            intents.insert(name, vec![(U1, Intent::Creep { actor: visitor, action })]);
        }
        eager.active_rooms.insert(name);
        if (5_000..7_000).contains(&tick) {
            awake += lazy.active_rooms.len();
            assert!((4_900..CONTROLLER_RESERVE_MAX).contains(&left(&lazy)), "{}", left(&lazy));
        }
        lazy.step(&intents);
        eager.step(&intents);
        assert_eq!(lazy.rooms, eager.rooms, "after tick {tick}");
        if tick == 7_029 {
            assert!(left(&lazy) < 4_800, "the visitor took off too little");
        }
    }
    assert!(awake < 100, "awake for {awake} of 2000 ticks");
    let has_core = lazy.rooms[&name]
        .structures
        .iter()
        .any(|s| s.structure_type() == StructureType::InvaderCore);
    assert!(!has_core, "the core did not collapse");
}

#[test]
fn a_tick_changes_no_sleeping_room_without_waking_it() {
    let director = WorldDirectorMod::new(DirectorConfig {
        power_bank_interval: 7,
        deposit_interval: 11,
        stronghold_interval: 13,
        ..DirectorConfig::default()
    });
    let season12 = Season12Mod::default();
    let mods = ChainedMod(&[&director, &season12]);
    let mut world = generate_sector_world(SectorConfig { width: 20, ..SectorConfig::default() });
    for room in world.rooms.values_mut() {
        for source in &mut room.sources {
            source.invader_harvested = INVADERS_ENERGY_GOAL * 3;
        }
    }
    for tick in 0..400 {
        if tick == 100 {
            // Season 12 puts them back, by now into sleeping rooms.
            for room in world.rooms.values_mut() {
                room.structures.retain(|s| s.structure_type() != StructureType::Terminal);
            }
        }
        let before = world.clone();
        world.step_with_mod(&BTreeMap::new(), &mods);
        for (name, room) in &world.rooms {
            let was_due = before.scheduled_wakes.get(name).is_some_and(|&at| at <= before.time);
            if !before.active_rooms.contains(name) && !was_due && *room != before.rooms[name] {
                assert!(world.active_rooms.contains(name), "{name} at {}", before.time);
            }
        }
    }
}
