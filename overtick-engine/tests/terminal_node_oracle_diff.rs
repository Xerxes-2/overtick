#![allow(clippy::unwrap_used, clippy::expect_used)]

mod oracle;

use std::{
    collections::BTreeMap,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use oracle::intent_to_oracle;
use overtick_engine::{RoomState, World};
use overtick_types::{
    BodyPartType, Creep, CreepAction, ErrorCode, GlobalIntent, Intent, MarketAction, MarketOrder,
    Nuke, ObjId, OrderType, Pos, ResourceType, RoomName, Ruin, Source, Store, Structure,
    StructureData, StructureType, Terrain, TileTerrain, UserId,
    constants::{
        ENERGY_REGEN_TIME, RUIN_DECAY, SOURCE_ENERGY_CAPACITY, TERMINAL_CAPACITY, TERMINAL_HITS,
        TERMINAL_NODE_HITS, TERMINAL_NODE_REPAIR_PER_TICK,
    },
};
use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};

const U1: UserId = UserId(10);
const U2: UserId = UserId(20);

fn uid_str(u: UserId) -> String {
    format!("u{}", u.0)
}

fn oracle_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/world_step.cjs")
}

fn terrain_to_str(terrain: &Terrain) -> String {
    let mut s = String::with_capacity(2500);
    for y in 0..50u8 {
        for x in 0..50u8 {
            let ch = match terrain.get(Pos::new(x, y).unwrap()) {
                TileTerrain::Plain => '0',
                TileTerrain::Wall => '1',
                TileTerrain::Swamp => '2',
            };
            s.push(ch);
        }
    }
    s
}

fn terrain_with_wall_ridge() -> Terrain {
    let mut t = Terrain::plain();
    for x in 10..=40u8 {
        t.set(Pos::new(x, 25).unwrap(), TileTerrain::Wall);
    }
    t
}

fn store_to_json(store: &Store) -> Value {
    let mut map = Map::new();
    for (res, amt) in store.iter() {
        let key = simd_json::serde::to_owned_value(res).unwrap().as_str().unwrap().to_owned();
        map.insert(key, json!(amt));
    }
    if !map.contains_key("energy") {
        map.insert("energy".to_owned(), json!(0));
    }
    Value::from(map)
}

fn room_objects_to_oracle(rname: RoomName, room: &RoomState, out: &mut Vec<Value>) {
    let rstr = rname.to_string();
    for st in &room.structures {
        let mut obj = json!({
            "_id": st.id.to_string(),
            "type": st.structure_type().screeps_name(),
            "room": rstr,
            "x": st.pos.x(),
            "y": st.pos.y(),
            "hits": st.hits,
            "hitsMax": st.hits_max,
        });
        if let Some(owner) = st.owner {
            obj.insert("user", uid_str(owner)).unwrap();
        }
        match st.data {
            StructureData::Terminal { cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacity", TERMINAL_CAPACITY).unwrap();
                obj.insert("cooldownTime", cooldown_time).unwrap();
            }
            StructureData::TerminalNode { active } => {
                obj.insert("active", active).unwrap();
            }
            StructureData::Controller { level, .. } => {
                obj.insert("level", level).unwrap();
            }
            _ => {}
        }
        out.push(obj);
    }
    for c in &room.creeps {
        let body: Vec<Value> = c
            .body
            .iter()
            .map(|p| json!({ "type": p.kind.screeps_name(), "hits": p.hits }))
            .collect();
        out.push(json!({
            "_id": c.id.to_string(),
            "type": "creep",
            "room": rstr,
            "x": c.pos.x(),
            "y": c.pos.y(),
            "user": uid_str(c.owner),
            "name": c.name,
            "hits": c.hits,
            "hitsMax": c.hits_max,
            "fatigue": c.fatigue,
            "spawning": c.spawning,
            "ageTime": c.age_time.unwrap_or(5000),
            "body": body,
            "store": store_to_json(&c.store),
            "storeCapacity": c.store.capacity_for(ResourceType::Energy).unwrap_or(0),
        }));
    }
    for s in &room.sources {
        out.push(json!({
            "_id": s.id.to_string(),
            "type": "source",
            "room": rstr,
            "x": s.pos.x(),
            "y": s.pos.y(),
            "energy": s.energy,
            "energyCapacity": s.energy_capacity,
        }));
    }
    for r in &room.ruins {
        out.push(json!({
            "_id": r.id.to_string(),
            "type": "ruin",
            "room": rstr,
            "x": r.pos.x(),
            "y": r.pos.y(),
            "destroyTime": r.destroy_time,
            "decayTime": r.decay_time,
            "store": store_to_json(&r.store),
            "structure": {
                "id": r.structure_id.to_string(),
                "type": r.structure_type.screeps_name(),
                "hits": 0,
                "hitsMax": TERMINAL_NODE_HITS,
            },
        }));
    }
    for n in &room.nukes {
        out.push(json!({
            "_id": n.id.to_string(),
            "type": "nuke",
            "room": rstr,
            "x": n.pos.x(),
            "y": n.pos.y(),
            "launchRoomName": n.launch_room.to_string(),
            "landTime": n.land_time,
        }));
    }
}

fn world_to_oracle(world: &World) -> Value {
    let mut rooms = Map::new();
    let mut objects = Vec::new();
    for (&rname, room) in &world.rooms {
        rooms.insert(rname.to_string(), json!(terrain_to_str(&room.terrain)));
        room_objects_to_oracle(rname, room, &mut objects);
    }
    let mut users = Map::new();
    for (&uid, u) in &world.users {
        users.insert(
            uid_str(uid),
            json!({
                "_id": uid_str(uid),
                "username": u.username,
                "money": u.credits_milli,
                "resources": {},
            }),
        );
    }
    let orders: Vec<Value> = world
        .orders
        .values()
        .map(|o| {
            let mut v = json!({
                "_id": o.id.to_string(),
                "created": o.created,
                "createdTimestamp": 1_900_000_000_000_i64,
                "active": o.active,
                "type": simd_json::serde::to_owned_value(o.order_type).unwrap(),
                "resourceType": simd_json::serde::to_owned_value(o.resource_type).unwrap(),
                "roomName": o.room_name.map(|r| r.to_string()),
                "price": o.price_milli,
                "totalAmount": o.total_amount,
                "remainingAmount": o.remaining_amount,
                "amount": o.amount,
            });
            if let Some(u) = o.user {
                v.insert("user", uid_str(u)).unwrap();
            }
            v
        })
        .collect();

    json!({
        "time": world.time,
        "rooms": rooms,
        "users": users,
        "objects": objects,
        "orders": orders,
    })
}

fn global_intent_to_oracle(user: UserId, intent: &GlobalIntent) -> Value {
    match intent {
        GlobalIntent::Market(MarketAction::Deal { order_id, amount, target_room }) => json!({
            "user": uid_str(user),
            "method": "deal",
            "payload": {
                "orderId": order_id.to_string(),
                "amount": amount,
                "targetRoomName": target_room.map(|r| r.to_string()),
            },
        }),
        other => panic!("unsupported global intent in test: {other:?}"),
    }
}

fn run_oracle(mut payload: Value, ticks: Vec<Value>, pos_checks: Vec<Value>) -> Value {
    payload.insert("ticks", Value::from(ticks)).unwrap();
    payload.insert("posChecks", Value::from(pos_checks)).unwrap();

    let mut child = Command::new("node")
        .arg(oracle_script())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn terminal_node oracle");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(simd_json::to_string(&payload).unwrap().as_bytes())
        .unwrap();

    let mut output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "terminal_node oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    simd_json::to_owned_value(&mut output.stdout).unwrap()
}

fn make_terminal(id: u64, owner: UserId, pos: Pos, resources: &[(ResourceType, u32)]) -> Structure {
    let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
    for &(res, amt) in resources {
        store.add(res, amt);
    }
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

fn make_controller(id: u64, owner: UserId, pos: Pos, level: u8) -> Structure {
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
            downgrade_time: Some(50_000),
            safe_mode: None,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            reservation: None,
            upgrade_blocked: None,
            sign: None,
        },
    }
}

fn make_node(id: u64, pos: Pos, hits: u32, active: bool) -> Structure {
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: None,
        hits,
        hits_max: TERMINAL_NODE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::TerminalNode { active },
    }
}

#[test]
fn diff_terminal_network_connectivity_send_deal_and_bridge_destruction() {
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");
    world.users.get_mut(&U1).unwrap().credits_milli = 10_000_000;
    world.users.get_mut(&U2).unwrap().credits_milli = 10_000_000;

    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let r2: RoomName = "E2N0".parse().unwrap();
    let r3: RoomName = "E3N0".parse().unwrap();
    let r4: RoomName = "E4N0".parse().unwrap();

    let mut room0 = RoomState::empty(r0, terrain_with_wall_ridge());
    room0.structures.push(make_controller(10, U1, Pos::new(5, 5).unwrap(), 6));
    room0.structures.push(make_terminal(
        11,
        U1,
        Pos::new(10, 10).unwrap(),
        &[(ResourceType::Energy, 50_000), (ResourceType::Hydrogen, 1000)],
    ));
    world.insert_room(room0);

    let mut room1 = RoomState::empty(r1, terrain_with_wall_ridge());
    room1.structures.push(make_node(21, Pos::new(15, 25).unwrap(), TERMINAL_NODE_HITS, true));
    world.insert_room(room1);

    let mut room2 = RoomState::empty(r2, terrain_with_wall_ridge());
    room2.structures.push(make_node(31, Pos::new(15, 25).unwrap(), 30, true));
    let mut attacker = Creep::new(
        ObjId::from_u64(32),
        "raider",
        U1,
        Pos::new(15, 24).unwrap(),
        &[BodyPartType::Attack, BodyPartType::Work, BodyPartType::Carry],
    );
    attacker.store.add(ResourceType::Energy, 50);
    room2.creeps.push(attacker);
    world.insert_room(room2);

    let mut room3 = RoomState::empty(r3, terrain_with_wall_ridge());
    room3.structures.push(make_node(41, Pos::new(15, 25).unwrap(), TERMINAL_NODE_HITS, true));
    world.insert_room(room3);

    let mut room4 = RoomState::empty(r4, terrain_with_wall_ridge());
    room4.structures.push(make_controller(50, U2, Pos::new(5, 5).unwrap(), 6));
    room4.structures.push(make_terminal(
        51,
        U2,
        Pos::new(10, 10).unwrap(),
        &[(ResourceType::Energy, 50_000)],
    ));
    world.insert_room(room4);

    let order_id = ObjId::from_u64(900);
    world.orders.insert(
        order_id,
        MarketOrder {
            id: order_id,
            user: Some(U1),
            created: 90,
            active: true,
            order_type: OrderType::Sell,
            resource_type: ResourceType::Hydrogen,
            room_name: Some(r0),
            price_milli: 2_000,
            total_amount: 500,
            remaining_amount: 500,
            amount: 500,
        },
    );

    let pairs = [(r0, r4), (r0, r2), (r0, r1), (r2, r4), (r4, r0)];

    // Tick 0: E0N0->E4N0 connected via E1N0-E2N0-E3N0; send succeeds; repair/dismantle rejected;
    // melee attack kills bridge node in E2N0 -> Ruin created.
    let mut tick0_room: BTreeMap<RoomName, Vec<(UserId, Intent)>> = BTreeMap::new();
    tick0_room.insert(
        r0,
        vec![(
            U1,
            Intent::TerminalSend {
                actor: ObjId::from_u64(11),
                resource: ResourceType::Hydrogen,
                amount: 100,
                target_room: r4,
                description: None,
            },
        )],
    );
    tick0_room.insert(
        r2,
        vec![
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(32),
                    action: CreepAction::Repair(ObjId::from_u64(31)),
                },
            ),
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(32),
                    action: CreepAction::Dismantle(ObjId::from_u64(31)),
                },
            ),
            (
                U1,
                Intent::Creep {
                    actor: ObjId::from_u64(32),
                    action: CreepAction::Attack(ObjId::from_u64(31)),
                },
            ),
        ],
    );

    // Tick 1: bridge is dead (Ruin exists); E4N0->E0N0 send (not on cooldown!) and market deal
    // both fail with ERR_NO_PATH (-2), while E0N0 is on cooldown (ERR_TIRED = -11).
    let mut tick1_room: BTreeMap<RoomName, Vec<(UserId, Intent)>> = BTreeMap::new();
    tick1_room.insert(
        r4,
        vec![(
            U2,
            Intent::TerminalSend {
                actor: ObjId::from_u64(51),
                resource: ResourceType::Hydrogen,
                amount: 50,
                target_room: r0,
                description: None,
            },
        )],
    );
    tick1_room.insert(
        r0,
        vec![(
            U1,
            Intent::TerminalSend {
                actor: ObjId::from_u64(11),
                resource: ResourceType::Hydrogen,
                amount: 50,
                target_room: r4,
                description: None,
            },
        )],
    );
    let tick1_global = vec![(
        U2,
        GlobalIntent::Market(MarketAction::Deal { order_id, amount: 50, target_room: Some(r4) }),
    )];

    let oracle_payload = world_to_oracle(&world);
    let make_tick_json = |room_map: &BTreeMap<RoomName, Vec<(UserId, Intent)>>,
                          globals: &[(UserId, GlobalIntent)]| {
        let mut rj = Map::new();
        for (&rname, list) in room_map {
            rj.insert(
                rname.to_string(),
                Value::from(list.iter().map(|(u, i)| intent_to_oracle(*u, i)).collect::<Vec<_>>()),
            );
        }
        json!({
            "roomIntents": rj,
            "globalIntents": globals.iter().map(|(u, i)| global_intent_to_oracle(*u, i)).collect::<Vec<_>>(),
            "queries": {
                "connections": pairs.iter().map(|(a, b)| json!([a.to_string(), b.to_string()])).collect::<Vec<_>>(),
                "ordersFor": [{ "user": uid_str(U2), "roomName": r4.to_string() }],
            },
        })
    };

    let oracle = run_oracle(
        oracle_payload,
        vec![make_tick_json(&tick0_room, &[]), make_tick_json(&tick1_room, &tick1_global)],
        vec![],
    );

    // Step Rust world and compare tick-by-tick
    for (idx, (room_map, globals)) in
        [(&tick0_room, &[][..]), (&tick1_room, &tick1_global[..])].into_iter().enumerate()
    {
        let rust_conns: Vec<bool> =
            pairs.iter().map(|&(a, b)| world.has_terminal_connection(a, b)).collect();
        let oracle_conns: Vec<bool> = oracle["ticks"][idx]["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_bool().unwrap())
            .collect();
        assert_eq!(rust_conns, oracle_conns, "tick {idx} hasTerminalConnection diverged");

        let rust_orders_for_r4: Vec<String> = world
            .orders
            .values()
            .filter(|o| {
                o.active && o.room_name.is_none_or(|rn| world.has_terminal_connection(r4, rn))
            })
            .map(|o| o.id.to_string())
            .collect();
        let oracle_orders_for_r4: Vec<String> = oracle["ticks"][idx]["ordersFor"][0]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(rust_orders_for_r4, oracle_orders_for_r4, "tick {idx} getAllOrders diverged");

        let report = world.step_with_global(room_map, globals);
        for &rname in room_map.keys() {
            let rust_codes: Vec<i64> = report
                .codes
                .get(&rname)
                .map_or_default(|v| v.iter().map(|c| i64::from(c.as_i8())).collect());
            let oracle_codes: Vec<i64> = oracle["ticks"][idx]["roomCodes"]
                [rname.to_string().as_str()]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
            assert_eq!(rust_codes, oracle_codes, "tick {idx} room {rname} error codes diverged");
        }
        let rust_gcodes: Vec<i64> =
            report.global_codes.iter().map(|c| i64::from(c.as_i8())).collect();
        let oracle_gcodes: Vec<i64> = oracle["ticks"][idx]["globalCodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(rust_gcodes, oracle_gcodes, "tick {idx} global error codes diverged");
    }

    // Confirm exact post-tick state
    assert!(!world.has_terminal_connection(r0, r4));
    assert!(world.has_terminal_connection(r0, r2));
    assert!(world.has_terminal_connection(r0, r1));
    assert!(world.has_terminal_connection(r2, r4));

    let t4 = world.rooms[&r4].structure(ObjId::from_u64(51)).unwrap();
    let oracle_t4 = oracle["objects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["_id"].as_str() == Some(&ObjId::from_u64(51).to_string()))
        .unwrap();
    assert_eq!(
        u64::from(t4.store.amount(ResourceType::Hydrogen)),
        oracle_t4["store"]["H"].as_u64().unwrap_or(0)
    );
    assert_eq!(t4.store.amount(ResourceType::Hydrogen), 100);

    // E2N0 must have 0 TerminalNode structures and 1 TerminalNode Ruin with RUIN_DECAY = 500
    let r2_state = &world.rooms[&r2];
    assert!(r2_state.structures.iter().all(|s| s.structure_type() != StructureType::TerminalNode));
    assert_eq!(r2_state.ruins.len(), 1);
    assert_eq!(r2_state.ruins[0].structure_type, StructureType::TerminalNode);
    assert_eq!(r2_state.ruins[0].decay_time, 100 + RUIN_DECAY);
    let oracle_ruins: Vec<&Value> = oracle["objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["type"].as_str() == Some("ruin") && o["room"].as_str() == Some("E2N0"))
        .collect();
    assert_eq!(oracle_ruins.len(), 1);
    assert_eq!(oracle_ruins[0]["decayTime"].as_u64().unwrap(), u64::from(100 + RUIN_DECAY));

    // Verify tick 1 sync error codes: E4N0 send -> ERR_NO_PATH (-2), E0N0 send -> ERR_TIRED (-11),
    // and U2 market.deal -> ERR_NO_PATH (-2).
    assert_eq!(
        oracle["ticks"][1]["roomCodes"]["E4N0"][0].as_i64(),
        Some(i64::from(ErrorCode::NoPath.as_i8()))
    );
    assert_eq!(
        oracle["ticks"][1]["roomCodes"]["E0N0"][0].as_i64(),
        Some(i64::from(ErrorCode::Tired.as_i8()))
    );
    assert_eq!(
        oracle["ticks"][1]["globalCodes"][0].as_i64(),
        Some(i64::from(ErrorCode::NoPath.as_i8()))
    );
}

#[test]
fn diff_terminal_node_repair_activation_nuke_and_respawn() {
    let mut world = World::new(100);
    world.register_user(U1, "alice");

    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let r2: RoomName = "E2N0".parse().unwrap();

    // E0N0: damaged ACTIVE node (stays active while repairing!) + nuke landing on tick 101 (land_time = 102)
    let mut room0 = RoomState::empty(r0, terrain_with_wall_ridge());
    room0.structures.push(make_node(101, Pos::new(10, 25).unwrap(), 1_500_000, true));
    room0.sources.push(Source {
        id: ObjId::from_u64(102),
        pos: Pos::new(20, 24).unwrap(),
        energy: SOURCE_ENERGY_CAPACITY,
        energy_capacity: SOURCE_ENERGY_CAPACITY,
        next_regeneration_time: Some(100 + ENERGY_REGEN_TIME),
        invader_harvested: 0,
    });
    room0.nukes.push(Nuke {
        id: ObjId::from_u64(103),
        pos: Pos::new(10, 25).unwrap(),
        launch_room: r2,
        land_time: 102,
    });
    world.insert_room(room0);

    // E1N0: INACTIVE node 1 tick away from activation (1_999_600 -> 2_000_000, active -> true)
    let mut room1 = RoomState::empty(r1, terrain_with_wall_ridge());
    room1.structures.push(make_node(
        201,
        Pos::new(15, 25).unwrap(),
        TERMINAL_NODE_HITS - TERMINAL_NODE_REPAIR_PER_TICK,
        false,
    ));
    world.insert_room(room1);

    // E2N0: no node, but has a TerminalNode Ruin expiring at tick 101 (decay_time = 102:
    // blocks respawn on ticks 100 & 101, decays on tick 101, respawns on tick 102)
    let mut room2 = RoomState::empty(r2, terrain_with_wall_ridge());
    room2.ruins.push(Ruin {
        id: ObjId::from_u64(301),
        pos: Pos::new(30, 25).unwrap(),
        structure_id: ObjId::from_u64(300),
        structure_type: StructureType::TerminalNode,
        structure_owner: None,
        structure_hits_max: 0,
        destroy_time: 50,
        decay_time: 102,
        store: Store::default(),
    });
    world.insert_room(room2);

    // E4N0: its only wall is 2 tiles from a source, so the node settles for less clearance.
    let r4: RoomName = "E4N0".parse().unwrap();
    let mut terrain = Terrain::plain();
    terrain.set(Pos::new(25, 25).unwrap(), TileTerrain::Wall);
    let mut room4 = RoomState::empty(r4, terrain);
    room4.sources.push(Source {
        id: ObjId::from_u64(401),
        pos: Pos::new(27, 25).unwrap(),
        energy: SOURCE_ENERGY_CAPACITY,
        energy_capacity: SOURCE_ENERGY_CAPACITY,
        next_regeneration_time: None,
        invader_harvested: 0,
    });
    world.insert_room(room4);

    let pairs = [(r0, r2), (r0, r1), (r1, r2)];
    let initial_oracle = world_to_oracle(&world);
    let empty_ticks: Vec<Value> = (0..4)
        .map(|_| {
            json!({
                "roomIntents": {},
                "globalIntents": [],
                "queries": {
                    "connections": pairs.iter().map(|(a, b)| json!([a.to_string(), b.to_string()])).collect::<Vec<_>>(),
                },
            })
        })
        .collect();

    // Step Rust 4 ticks (100, 101, 102, 103) and capture per-tick connectivity + node active snapshots
    let mut rust_conns_by_tick = Vec::new();
    let mut rust_r0_hits = Vec::new();
    let mut rust_r1_active = Vec::new();
    let mut rust_r2_node_counts = Vec::new();
    let empty_intents = BTreeMap::new();

    for _ in 0..4 {
        rust_conns_by_tick.push(
            pairs.iter().map(|&(a, b)| world.has_terminal_connection(a, b)).collect::<Vec<_>>(),
        );
        world.step(&empty_intents);
        rust_r0_hits.push(
            world.rooms[&r0]
                .structures
                .iter()
                .find(|s| s.structure_type() == StructureType::TerminalNode)
                .map(|s| (s.hits, matches!(s.data, StructureData::TerminalNode { active: true }))),
        );
        rust_r1_active.push(
            world.rooms[&r1]
                .structures
                .iter()
                .find(|s| s.structure_type() == StructureType::TerminalNode)
                .map(|s| (s.hits, matches!(s.data, StructureData::TerminalNode { active: true }))),
        );
        rust_r2_node_counts.push(
            world.rooms[&r2]
                .structures
                .iter()
                .filter(|s| s.structure_type() == StructureType::TerminalNode)
                .count(),
        );
    }

    // Collect Rust respawned positions in E0N0 and E2N0 to verify with official placement rules
    let r0_respawned = world.rooms[&r0]
        .structures
        .iter()
        .find(|s| s.structure_type() == StructureType::TerminalNode)
        .expect("E0N0 should have respawned node");
    let r2_respawned = world.rooms[&r2]
        .structures
        .iter()
        .find(|s| s.structure_type() == StructureType::TerminalNode)
        .expect("E2N0 should have respawned node");

    let pos_checks = vec![
        json!({ "room": "E0N0", "x": r0_respawned.pos.x(), "y": r0_respawned.pos.y() }),
        json!({ "room": "E2N0", "x": r2_respawned.pos.x(), "y": r2_respawned.pos.y() }),
    ];

    let oracle = run_oracle(initial_oracle, empty_ticks, pos_checks);

    // 1. Connectivity parity on every tick (tick 0: E0N0-E2N0 false; ticks 1..3: E0N0-E2N0 true via active E1N0!)
    for (idx, rust_conns) in rust_conns_by_tick.iter().enumerate() {
        let oracle_conns: Vec<bool> = oracle["ticks"][idx]["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_bool().unwrap())
            .collect();
        assert_eq!(rust_conns, &oracle_conns, "tick {idx} connectivity diverged");
    }
    assert_eq!(rust_conns_by_tick[0], vec![false, true, true]);
    assert_eq!(rust_conns_by_tick[1], vec![true, true, true]);

    // 2. E0N0 timeline: tick 100 repairs to 1_500_400 (active); tick 101 nuked (None, no Ruin);
    //    tick 102 respawns (400, false); tick 103 repairs to (800, false).
    assert_eq!(
        rust_r0_hits,
        vec![Some((1_500_400, true)), None, Some((400, false)), Some((800, false))]
    );
    assert!(world.rooms[&r0].ruins.is_empty(), "nuke-killed node must not leave a Ruin");

    // 3. E1N0 timeline: activates on tick 100 and stays at 2_000_000 active.
    assert_eq!(
        rust_r1_active,
        vec![
            Some((TERMINAL_NODE_HITS, true)),
            Some((TERMINAL_NODE_HITS, true)),
            Some((TERMINAL_NODE_HITS, true)),
            Some((TERMINAL_NODE_HITS, true)),
        ]
    );

    // 4. E2N0 timeline: ruin blocks ticks 100 & 101, respawns on tick 102, repairs to 800 on tick 103.
    assert_eq!(rust_r2_node_counts, vec![0, 0, 1, 1]);
    assert_eq!(r2_respawned.hits, 800);
    assert!(matches!(r2_respawned.data, StructureData::TerminalNode { active: false }));

    // 5. Compare final oracle node counts, hits, and active flags in every room
    let cramped = world.rooms[&r4]
        .structures
        .iter()
        .find(|s| s.structure_type() == StructureType::TerminalNode)
        .expect("E4N0 should have a node");
    let oracle_objs = oracle["objects"].as_array().unwrap();
    for (rname, expected_hits, expected_active) in [
        ("E0N0", 800u64, false),
        ("E1N0", u64::from(TERMINAL_NODE_HITS), true),
        ("E2N0", 800u64, false),
        ("E4N0", u64::from(cramped.hits), false),
    ] {
        let nodes: Vec<&Value> = oracle_objs
            .iter()
            .filter(|o| {
                o["type"].as_str() == Some("terminalNode") && o["room"].as_str() == Some(rname)
            })
            .collect();
        assert_eq!(nodes.len(), 1, "oracle should have 1 node in {rname}");
        assert_eq!(nodes[0]["hits"].as_u64(), Some(expected_hits), "oracle hits in {rname}");
        assert_eq!(nodes[0]["active"].as_bool(), Some(expected_active), "oracle active in {rname}");
    }

    // 6. Official @screeps/common placement predicate must accept both Rust respawn positions!
    let pos_results: Vec<bool> =
        oracle["posChecks"].as_array().unwrap().iter().map(|v| v.as_bool().unwrap()).collect();
    assert_eq!(
        pos_results,
        vec![true, true],
        "Rust respawned position failed official placement rule"
    );
}

#[test]
fn diff_packed_terminal_grid() {
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    for (i, (wy, wx)) in (-1..2).flat_map(|wy| (-6..5).map(move |wx| (wy, wx))).enumerate() {
        let mut room = RoomState::empty(RoomName::from_coords(wx, wy), terrain_with_wall_ridge());
        if i % 3 != 1 {
            let active = i % 5 != 0;
            let id = 1000 + i as u64;
            let pos = Pos::new(15, 25).unwrap();
            room.structures.push(make_node(id, pos, TERMINAL_NODE_HITS, active));
        }
        world.insert_room(room);
    }
    let oracle = run_oracle(world_to_oracle(&world), vec![json!({})], vec![]);
    let packed = world.terminal_network.pack_active();
    let hex: String = packed.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(packed.len(), 5);
    assert_eq!(oracle["ticks"][0]["packedGrid"].as_str(), Some(hex.as_str()));
}
