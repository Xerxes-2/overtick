use std::collections::{BTreeMap, BTreeSet};

use overtick_types::{
    BodyPartType, Color, ConstructionSite, ControllerAction, CpuInfo, Creep, CreepAction, Deposit,
    Direction, DroppedResource, Effect, EffectId, ErrorCode, EventKind, Flag, FlagAction,
    ForeignSegment, GlobalIntent, Intent, IntentRefusal, LabAction, MarketAction, MarketOrder,
    Mineral, Nuke, ObjId, OrderType, Pos, PowerClass, PowerCreepAction, PowerCreepGlobalAction,
    PowerId, Reservation, ResourceType, RoomAction, RoomEvent, RoomName, RoomState, RoomStatusInfo,
    RoomStatusKind, ServerRules, Source, SpawnAction, Store, Structure, StructureData,
    StructureType, TerminalNetwork, Terrain, TileTerrain, TowerAction, UserId, UserState,
    constants::{
        CARRY_CAPACITY, DEPOSIT_EXHAUST_MULTIPLY, DEPOSIT_EXHAUST_POW, FIND_CONSTANTS,
        GCL_MULTIPLY, GCL_POW, POWER_CREEP_CARRY, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW,
    },
};
use overtick_wire::{
    CHANNEL_COUNT, TickBatch, TickHeader,
    codec::{Reader, Writer},
    frame::{
        decode_custom_resources, decode_flags, decode_market_orders, decode_my_sites,
        decode_own_order, decode_room_status, decode_rules, decode_segments,
        decode_terminal_network, decode_tick_frame, decode_usernames, encode_custom_resources,
        encode_flags, encode_market_orders, encode_my_sites, encode_own_order, encode_room_status,
        encode_rules, encode_segments, encode_terminal_network, encode_tick_frame,
        encode_usernames,
    },
    intent::{
        decode_global_intent, decode_intent, decode_refusals, decode_tick_batch,
        encode_global_intent, encode_intent, encode_refusals, encode_tick_batch,
    },
};
use smallvec::smallvec;
use smol_str::SmolStr;

#[test]
fn tick_frame_and_room_round_trip() {
    let rname: RoomName = "W1N2".parse().unwrap();
    let mut terrain = Terrain::plain();
    terrain.set(Pos::new(5, 6).unwrap(), TileTerrain::Wall);
    terrain.set(Pos::new(7, 8).unwrap(), TileTerrain::Swamp);
    let mut room = RoomState::empty(rname, terrain);
    room.power_enabled = true;
    room.creeps.push(Creep::new(
        ObjId::from_u64(10),
        "c1",
        UserId(1),
        Pos::new(10, 10).unwrap(),
        &[BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move],
    ));
    room.structures.push(Structure {
        id: ObjId::from_u64(20),
        pos: Pos::new(20, 20).unwrap(),
        owner: Some(UserId(1)),
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level: 4,
            progress: 1234,
            downgrade_time: Some(5000),
            safe_mode: None,
            safe_mode_available: 2,
            safe_mode_cooldown: Some(100),
            upgrade_blocked: None,
            reservation: Some(Reservation { user: UserId(1), end_time: 999 }),
            sign: None,
        },
    });
    room.sources.push(Source {
        id: ObjId::from_u64(30),
        pos: Pos::new(12, 13).unwrap(),
        energy: 3000,
        energy_capacity: 3000,
        next_regeneration_time: Some(250),
        invader_harvested: 0,
    });
    room.minerals.push(Mineral {
        id: ObjId::from_u64(31),
        pos: Pos::new(14, 15).unwrap(),
        mineral_type: ResourceType::Hydrogen,
        amount: 50_000,
        density: 3,
        next_regeneration_time: None,
    });
    room.deposits.push(Deposit {
        id: ObjId::from_u64(32),
        pos: Pos::new(16, 17).unwrap(),
        deposit_type: ResourceType::Metal,
        harvested: 12,
        cooldown_time: 105,
        decay_time: 40_000,
    });
    room.resources.push(DroppedResource {
        id: ObjId::from_u64(33),
        pos: Pos::new(18, 19).unwrap(),
        resource_type: ResourceType::Energy,
        amount: 420,
    });
    room.nukes.push(Nuke {
        id: ObjId::from_u64(34),
        pos: Pos::new(25, 25).unwrap(),
        launch_room: RoomName::from_coords(0, 0),
        land_time: 50_100,
    });
    room.effects.insert(
        ObjId::from_u64(20),
        smallvec![Effect { id: EffectId::PWR_FORTIFY, level: 2, end_time: 200 }],
    );
    room.events.push(RoomEvent {
        object_id: ObjId::from_u64(10),
        kind: EventKind::Harvest { target_id: ObjId::from_u64(30), amount: 2 },
    });
    room.unknown_obstacles.push(Pos::new(33, 34).unwrap());

    let header = TickHeader {
        time: 100,
        user: UserId(1),
        user_state: Some(UserState {
            id: UserId(1),
            username: "tester".into(),
            gcl: 1_500_000,
            power: 500,
            credits_milli: 123_456,
            resources: BTreeMap::from([(ResourceType::Pixel, 7)]),
            cpu_bucket_milli: 9_800_000,
        }),
        cpu: CpuInfo { limit: 20.0, tick_limit: 500.0, bucket: 9800.0 },
        season12_score: 42,
        user_site_count: 3,
        channel_revs: [1; CHANNEL_COUNT],
    };
    let loaded_ids = [2u8, 6u8];
    let foreign = ForeignSegment { username: "ally".into(), id: 7, data: "secret".to_owned() };

    let mut buf = Vec::new();
    encode_tick_frame(
        &mut Writer::new(&mut buf),
        &header,
        &loaded_ids,
        Some(&foreign),
        [(&room, true)],
        1,
    );
    let mut pool = Vec::new();
    let (decoded, missing) = decode_tick_frame(&buf, &mut pool).unwrap();
    assert!(missing.is_empty());
    assert_eq!(decoded.header, header);
    assert_eq!(decoded.loaded_segment_ids, loaded_ids);
    assert_eq!(decoded.foreign_segment, Some(foreign));
    assert_eq!(decoded.rooms.get(&rname), Some(&room));

    let segments = BTreeMap::from([(2u8, "intel".to_owned()), (6u8, "plans".to_owned())]);
    buf.clear();
    encode_segments(&mut Writer::new(&mut buf), &segments);
    assert_eq!(decode_segments(&buf).unwrap(), segments);
}

#[test]
fn tick_batch_refusals_and_channels_round_trip() {
    let r = RoomName::from_coords(-2, -2);
    let batch = TickBatch {
        intents: vec![
            (
                r,
                Intent::Creep {
                    actor: ObjId::from_u64(1),
                    action: CreepAction::Move(Direction::Top),
                },
            ),
            (
                r,
                Intent::Creep {
                    actor: ObjId::from_u64(1),
                    action: CreepAction::Transfer {
                        target: ObjId::from_u64(2),
                        resource: ResourceType::Energy,
                        amount: Some(50),
                    },
                },
            ),
            (
                r,
                Intent::Spawn {
                    actor: ObjId::from_u64(3),
                    action: SpawnAction::SpawnCreep {
                        name: "w1".into(),
                        body: vec![BodyPartType::Work, BodyPartType::Move],
                        directions: Some(smallvec![Direction::Right]),
                        energy_structures: None,
                    },
                },
            ),
            (
                r,
                Intent::Tower {
                    actor: ObjId::from_u64(4),
                    action: TowerAction::Attack(ObjId::from_u64(5)),
                },
            ),
            (
                r,
                Intent::Lab {
                    actor: ObjId::from_u64(6),
                    action: LabAction::BoostCreep {
                        target: ObjId::from_u64(1),
                        body_parts_count: Some(-1),
                    },
                },
            ),
            (
                r,
                Intent::Controller {
                    actor: ObjId::from_u64(7),
                    action: ControllerAction::ActivateSafeMode,
                },
            ),
            (
                r,
                Intent::PowerCreep {
                    actor: ObjId::from_u64(8),
                    action: PowerCreepAction::UsePower {
                        power: PowerId::GenerateOps,
                        target: None,
                    },
                },
            ),
            (
                r,
                Intent::Room(RoomAction::CreateConstructionSite {
                    pos: Pos::new(10, 10).unwrap(),
                    structure_type: StructureType::Road,
                    name: None,
                }),
            ),
        ],
        global_intents: vec![
            GlobalIntent::Market(MarketAction::Deal {
                order_id: ObjId::from_u64(9),
                amount: 100,
                target_room: Some(r),
            }),
            GlobalIntent::PowerCreep(PowerCreepGlobalAction::Create {
                name: "pc1".into(),
                class: PowerClass::Operator,
            }),
            GlobalIntent::Flag(FlagAction::Create {
                room: r,
                pos: Pos::new(5, 5).unwrap(),
                name: Some("F1".into()),
                color: Color::Blue,
                secondary_color: Color::White,
            }),
        ],
        updated_raw_memory: Some(b"{\"v2\":{}}".to_vec()),
        updated_segments: vec![(1, "obs".into())],
        active_segments: Some(vec![1, 2, 6]),
        public_segments: Some(vec![7]),
        default_public_segment: Some(Some(7)),
        active_foreign_segment: Some(("ally".into(), Some(7))),
        visuals: vec![("W1N1".into(), "{\"t\":\"c\"}".into())],
        map_visual: Some("{\"t\":\"t\"}".into()),
        logs: vec!["hello".into()],
    };

    let mut buf = Vec::new();
    encode_tick_batch(&mut Writer::new(&mut buf), &batch);
    assert_eq!(decode_tick_batch(&buf).unwrap(), batch);

    let refusals = vec![
        IntentRefusal { index: 0, code: ErrorCode::NotInRange },
        IntentRefusal { index: 3, code: ErrorCode::Busy },
    ];
    buf.clear();
    encode_refusals(&mut Writer::new(&mut buf), &refusals);
    assert_eq!(decode_refusals(&buf).unwrap(), refusals);

    let orders = vec![MarketOrder {
        id: ObjId::from_u64(99),
        user: None,
        order_type: OrderType::Buy,
        resource_type: ResourceType::Energy,
        room_name: Some(r),
        price_milli: 500,
        total_amount: 1000,
        remaining_amount: 800,
        amount: 800,
        active: true,
        created: 10,
    }];
    buf.clear();
    encode_market_orders(&mut Writer::new(&mut buf), &orders);
    assert_eq!(decode_market_orders(&buf).unwrap(), orders);

    let flags = vec![Flag {
        name: "F1".into(),
        owner: UserId(1),
        room: r,
        pos: Pos::new(3, 4).unwrap(),
        color: Color::Red,
        secondary_color: Color::Green,
    }];
    buf.clear();
    encode_flags(&mut Writer::new(&mut buf), &flags);
    assert_eq!(decode_flags(&buf).unwrap(), flags);

    let status = BTreeMap::from([(
        r,
        RoomStatusInfo { status: RoomStatusKind::Closed, end_time: Some(999) },
    )]);
    buf.clear();
    encode_room_status(&mut Writer::new(&mut buf), &status);
    assert_eq!(decode_room_status(&buf).unwrap(), status);

    let names = BTreeMap::from([(UserId(1), "alice".into()), (UserId::INVADER, "Invader".into())]);
    buf.clear();
    encode_usernames(&mut Writer::new(&mut buf), &names);
    assert_eq!(decode_usernames(&buf).unwrap(), names);

    let sites = vec![(
        r,
        ConstructionSite {
            id: ObjId::from_u64(55),
            pos: Pos::new(9, 9).unwrap(),
            owner: UserId(1),
            structure_type: StructureType::Spawn,
            progress: 0,
            progress_total: 15000,
            name: Some("Spawn1".into()),
        },
    )];
    buf.clear();
    encode_my_sites(&mut Writer::new(&mut buf), &sites);
    assert_eq!(decode_my_sites(&buf).unwrap(), sites);

    let order = vec![ObjId::from_u64(9), ObjId::from_u128(u128::MAX), ObjId::from_u64(1)];
    buf.clear();
    encode_own_order(&mut Writer::new(&mut buf), &order);
    assert_eq!(decode_own_order(&buf).unwrap(), order);

    let names = vec![SmolStr::new("thorium"), SmolStr::new("score")];
    buf.clear();
    encode_custom_resources(&mut Writer::new(&mut buf), &names);
    assert_eq!(decode_custom_resources(&buf).unwrap(), names);

    let net = TerminalNetwork::build([r], [r]);
    buf.clear();
    encode_terminal_network(&mut Writer::new(&mut buf), Some(&net));
    assert_eq!(decode_terminal_network(&buf).unwrap(), Some(net));

    let mut controller_structures = BTreeMap::new();
    controller_structures.insert(StructureType::Spawn, [0, 1, 1, 1, 1, 1, 1, 2, 3]);
    controller_structures.insert(StructureType::Road, [2500; 9]);
    let rules = ServerRules { world_size: 20, is_season12: true, controller_structures };
    buf.clear();
    encode_rules(&mut Writer::new(&mut buf), &rules);
    assert_eq!(decode_rules(&buf).unwrap(), rules);
    assert_eq!(rules.controller_structures(StructureType::Road, 0), 2500);
    assert_eq!(rules.controller_structures(StructureType::Tower, 8), 6);
}

#[test]
fn decode_refusals_rejects_ok_and_unknown_codes_and_bridge_js_tables_match_types() {
    use overtick_types::{
        BodyPartType,
        constants::{
            ACCOUNT_RESOURCES, RESOURCES_ALL, validate_raw_memory, validate_segment_write,
        },
    };
    use overtick_wire::WireError;

    // 0 (ErrorCode::Ok) and -100 (unknown) must be rejected as InvalidTag, not silently coerced.
    for bad in [0i8, -100i8, 42i8] {
        let mut buf = Vec::new();
        let mut w = Writer::new(&mut buf);
        w.u32(1);
        w.u32(0);
        w.i8(bad);
        assert!(matches!(
            decode_refusals(&buf),
            Err(WireError::InvalidTag("refusal_error_code", _))
        ));
    }

    // UTF-16 code unit memory validation rejects >2MB ASCII and validates segment IDs < 100.
    assert!(validate_raw_memory(&vec![b'a'; 2 * 1024 * 1024]).is_ok());
    assert!(validate_raw_memory(&vec![b'a'; 2 * 1024 * 1024 + 1]).is_err());
    assert!(validate_segment_write(99, "ok", []).is_ok());
    assert!(validate_segment_write(100, "bad", []).is_err());
    let loaded = 0..10u8;
    assert!(validate_segment_write(5, "rewrite", loaded.clone()).is_ok());
    assert!(validate_segment_write(10, "eleventh", loaded).is_err());

    // Parity check: bridge.js enum tables match overtick-types wire indices exactly.
    let js = include_str!("../../overtick-bridge-js/bridge.js");
    let extract = |decl: &str| -> Vec<String> {
        let start = js.find(decl).expect("table decl in bridge.js") + decl.len();
        let body = &js[start..];
        let end = body.find("];").expect("closing ];");
        body[..end].split('"').skip(1).step_by(2).map(ToOwned::to_owned).collect()
    };
    let js_parts = extract("const BODY_PARTS = [");
    let rs_parts: Vec<String> = BodyPartType::ALL.iter().map(ToString::to_string).collect();
    assert_eq!(js_parts, rs_parts);

    let js_structs = extract("const STRUCTURES = [");
    let rs_structs: Vec<String> = StructureType::ALL.iter().map(ToString::to_string).collect();
    assert_eq!(js_structs, rs_structs);

    let js_res = extract("const RESOURCES = [");
    let rs_res: Vec<String> =
        RESOURCES_ALL.iter().chain(&ACCOUNT_RESOURCES).map(ToString::to_string).collect();
    assert_eq!(js_res, rs_res);

    let js_number = |name: &str| -> f64 {
        let rest = js.split_once(&format!("const {name} = ")).expect(name).1;
        let literal = rest.split(';').next().unwrap();
        literal.strip_prefix("0x").map_or_else(
            || literal.parse().expect("decimal literal"),
            |hex| i64::from_str_radix(hex, 16).expect("hex literal") as f64,
        )
    };
    let finds: Vec<&str> = js
        .lines()
        .filter_map(|line| line.strip_prefix("const ")?.split_once(' '))
        .filter_map(|(name, _)| name.starts_with("FIND_").then_some(name))
        .collect();
    assert_eq!(finds.len(), 11);
    for name in finds {
        let value = FIND_CONSTANTS.iter().find(|(n, _)| *n == name).expect(name).1;
        assert_eq!(js_number(name), f64::from(value), "{name}");
    }
    let same = [
        ("CARRY_CAPACITY", f64::from(CARRY_CAPACITY)),
        ("DEPOSIT_EXHAUST_MULTIPLY", DEPOSIT_EXHAUST_MULTIPLY),
        ("DEPOSIT_EXHAUST_POW", DEPOSIT_EXHAUST_POW),
        ("GCL_POW", GCL_POW),
        ("GCL_MULTIPLY", f64::from(GCL_MULTIPLY)),
        ("POWER_CREEP_CARRY", f64::from(POWER_CREEP_CARRY)),
        ("POWER_LEVEL_POW", f64::from(POWER_LEVEL_POW)),
        ("POWER_LEVEL_MULTIPLY", f64::from(POWER_LEVEL_MULTIPLY)),
    ];
    for (name, value) in same {
        assert_eq!(js_number(name), value, "{name}");
    }
    let structure_ids = js.split_once("const ST_SPAWN").expect("ids").1.split(';').next().unwrap();
    let js_ids: Vec<(String, usize)> = format!("ST_SPAWN{structure_ids}")
        .split(',')
        .map(|id| id.trim().split_once(" = ").unwrap())
        .map(|(name, id)| (name.replace("ST_", "").replace('_', ""), id.parse().unwrap()))
        .collect();
    let upper = |s: &StructureType| s.to_string().to_uppercase().replace("CONSTRUCTEDWALL", "WALL");
    let rs_ids: Vec<(String, usize)> =
        StructureType::ALL.iter().map(upper).enumerate().map(|(id, name)| (name, id)).collect();
    assert_eq!(js_ids, rs_ids);

    assert_eq!(js_number("WIRE_MAGIC"), f64::from(overtick_wire::WIRE_MAGIC));
    assert_eq!(js_number("CHANNEL_COUNT"), overtick_wire::CHANNEL_COUNT as f64);
    assert_eq!(js_number("HOST_EXT_ROOM_STATUS"), f64::from(overtick_wire::HOST_EXT_ROOM_STATUS));
    assert_eq!(js_number("FLUSH_ERR_REFUSAL_CAP"), f64::from(overtick_wire::FLUSH_ERR_REFUSAL_CAP));
}

const INTENT_SHAPE: [usize; 14] = [24, 5, 3, 4, 2, 1, 1, 1, 1, 1, 1, 1, 10, 3];
const GLOBAL_INTENT_SHAPE: [usize; 3] = [5, 7, 4];

const fn creep_tag(a: &CreepAction) -> usize {
    match a {
        CreepAction::Move(_) => 0,
        CreepAction::MoveToCreep(_) => 1,
        CreepAction::Pull(_) => 2,
        CreepAction::Harvest(_) => 3,
        CreepAction::Attack(_) => 4,
        CreepAction::RangedAttack(_) => 5,
        CreepAction::RangedMassAttack => 6,
        CreepAction::Heal(_) => 7,
        CreepAction::RangedHeal(_) => 8,
        CreepAction::Build(_) => 9,
        CreepAction::Repair(_) => 10,
        CreepAction::Dismantle(_) => 11,
        CreepAction::UpgradeController(_) => 12,
        CreepAction::ClaimController(_) => 13,
        CreepAction::ReserveController(_) => 14,
        CreepAction::AttackController(_) => 15,
        CreepAction::GenerateSafeMode(_) => 16,
        CreepAction::SignController { .. } => 17,
        CreepAction::Drop { .. } => 18,
        CreepAction::Pickup(_) => 19,
        CreepAction::Transfer { .. } => 20,
        CreepAction::Withdraw { .. } => 21,
        CreepAction::Say { .. } => 22,
        CreepAction::Suicide => 23,
    }
}

const fn spawn_tag(a: &SpawnAction) -> usize {
    match a {
        SpawnAction::SpawnCreep { .. } => 0,
        SpawnAction::RenewCreep(_) => 1,
        SpawnAction::RecycleCreep(_) => 2,
        SpawnAction::CancelSpawning => 3,
        SpawnAction::SetDirections(_) => 4,
    }
}

const fn tower_tag(a: &TowerAction) -> usize {
    match a {
        TowerAction::Attack(_) => 0,
        TowerAction::Heal(_) => 1,
        TowerAction::Repair(_) => 2,
    }
}

const fn lab_tag(a: &LabAction) -> usize {
    match a {
        LabAction::RunReaction { .. } => 0,
        LabAction::ReverseReaction { .. } => 1,
        LabAction::BoostCreep { .. } => 2,
        LabAction::UnboostCreep(_) => 3,
    }
}

const fn controller_tag(a: &ControllerAction) -> usize {
    match a {
        ControllerAction::Unclaim => 0,
        ControllerAction::ActivateSafeMode => 1,
    }
}

const fn room_tag(a: &RoomAction) -> usize {
    match a {
        RoomAction::CreateConstructionSite { .. } => 0,
        RoomAction::RemoveConstructionSite(_) => 1,
        RoomAction::DestroyStructure(_) => 2,
    }
}

const fn power_creep_tag(a: &PowerCreepAction) -> usize {
    match a {
        PowerCreepAction::Move(_) => 0,
        PowerCreepAction::MoveToCreep(_) => 1,
        PowerCreepAction::UsePower { .. } => 2,
        PowerCreepAction::EnableRoom(_) => 3,
        PowerCreepAction::Renew(_) => 4,
        PowerCreepAction::Transfer { .. } => 5,
        PowerCreepAction::Withdraw { .. } => 6,
        PowerCreepAction::Pickup(_) => 7,
        PowerCreepAction::Drop { .. } => 8,
        PowerCreepAction::Say { .. } => 9,
    }
}

const fn intent_tag(i: &Intent) -> (usize, usize) {
    match i {
        Intent::Creep { action, .. } => (0, creep_tag(action)),
        Intent::Spawn { action, .. } => (1, spawn_tag(action)),
        Intent::Tower { action, .. } => (2, tower_tag(action)),
        Intent::Lab { action, .. } => (3, lab_tag(action)),
        Intent::Controller { action, .. } => (4, controller_tag(action)),
        Intent::LinkTransfer { .. } => (5, 0),
        Intent::TerminalSend { .. } => (6, 0),
        Intent::ObserveRoom { .. } => (7, 0),
        Intent::ProcessPower { .. } => (8, 0),
        Intent::LaunchNuke { .. } => (9, 0),
        Intent::FactoryProduce { .. } => (10, 0),
        Intent::SetPublic { .. } => (11, 0),
        Intent::PowerCreep { action, .. } => (12, power_creep_tag(action)),
        Intent::Room(action) => (13, room_tag(action)),
    }
}

const fn global_intent_tag(g: &GlobalIntent) -> (usize, usize) {
    match g {
        GlobalIntent::Market(a) => (
            0,
            match a {
                MarketAction::CreateOrder { .. } => 0,
                MarketAction::CancelOrder(_) => 1,
                MarketAction::ChangeOrderPrice { .. } => 2,
                MarketAction::ExtendOrder { .. } => 3,
                MarketAction::Deal { .. } => 4,
            },
        ),
        GlobalIntent::PowerCreep(a) => (
            1,
            match a {
                PowerCreepGlobalAction::Create { .. } => 0,
                PowerCreepGlobalAction::Upgrade { .. } => 1,
                PowerCreepGlobalAction::Spawn { .. } => 2,
                PowerCreepGlobalAction::Suicide(_) => 3,
                PowerCreepGlobalAction::Delete { .. } => 4,
                PowerCreepGlobalAction::CancelDelete { .. } => 5,
                PowerCreepGlobalAction::Rename { .. } => 6,
            },
        ),
        GlobalIntent::Flag(a) => (
            2,
            match a {
                FlagAction::Create { .. } => 0,
                FlagAction::Remove { .. } => 1,
                FlagAction::SetPosition { .. } => 2,
                FlagAction::SetColor { .. } => 3,
            },
        ),
    }
}

fn assert_covers(shape: &[usize], seen: impl IntoIterator<Item = (usize, usize)>) {
    let seen: BTreeSet<_> = seen.into_iter().collect();
    let want: BTreeSet<_> =
        shape.iter().enumerate().flat_map(|(top, &n)| (0..n).map(move |sub| (top, sub))).collect();
    assert_eq!(seen, want);
}

fn intent_samples(pos: Pos) -> Vec<Intent> {
    let id = ObjId::from_u64;
    let a = id(1);
    let t = id(2);
    let room = RoomName::from_coords(-3, 7);
    let custom = ResourceType::Custom(u16::MAX);
    let mut creep: Vec<CreepAction> = Direction::ALL.into_iter().map(CreepAction::Move).collect();
    creep.extend([
        CreepAction::MoveToCreep(t),
        CreepAction::Pull(t),
        CreepAction::Harvest(t),
        CreepAction::Attack(t),
        CreepAction::RangedAttack(t),
        CreepAction::RangedMassAttack,
        CreepAction::Heal(t),
        CreepAction::RangedHeal(t),
        CreepAction::Build(t),
        CreepAction::Repair(t),
        CreepAction::Dismantle(t),
        CreepAction::UpgradeController(t),
        CreepAction::ClaimController(t),
        CreepAction::ReserveController(t),
        CreepAction::AttackController(t),
        CreepAction::GenerateSafeMode(t),
        CreepAction::SignController { target: t, text: "ünï 署名".into() },
        CreepAction::SignController { target: t, text: "".into() },
        CreepAction::Drop { resource: ResourceType::Energy, amount: None },
        CreepAction::Drop { resource: custom, amount: Some(u32::MAX) },
        CreepAction::Pickup(t),
        CreepAction::Transfer { target: t, resource: ResourceType::Pixel, amount: None },
        CreepAction::Transfer { target: t, resource: custom, amount: Some(0) },
        CreepAction::Withdraw { target: t, resource: ResourceType::Hydrogen, amount: None },
        CreepAction::Withdraw { target: t, resource: ResourceType::Custom(0), amount: Some(7) },
        CreepAction::Say { message: "hi".into(), is_public: true },
        CreepAction::Say { message: "".into(), is_public: false },
        CreepAction::Suicide,
    ]);
    let spawn = [
        SpawnAction::SpawnCreep {
            name: "w1".into(),
            body: BodyPartType::ALL.to_vec(),
            directions: Some(Direction::ALL.into_iter().collect()),
            energy_structures: Some(vec![id(3), id(4)]),
        },
        SpawnAction::SpawnCreep {
            name: "w2".into(),
            body: Vec::new(),
            directions: Some(smallvec![]),
            energy_structures: Some(Vec::new()),
        },
        SpawnAction::SpawnCreep {
            name: "w3".into(),
            body: vec![BodyPartType::Move],
            directions: None,
            energy_structures: None,
        },
        SpawnAction::RenewCreep(t),
        SpawnAction::RecycleCreep(t),
        SpawnAction::CancelSpawning,
        SpawnAction::SetDirections(smallvec![]),
        SpawnAction::SetDirections(smallvec![Direction::TopLeft, Direction::Bottom]),
    ];
    let tower = [TowerAction::Attack(t), TowerAction::Heal(t), TowerAction::Repair(t)];
    let lab = [
        LabAction::RunReaction { lab1: id(3), lab2: id(4) },
        LabAction::ReverseReaction { lab1: id(3), lab2: id(4) },
        LabAction::BoostCreep { target: t, body_parts_count: None },
        LabAction::BoostCreep { target: t, body_parts_count: Some(i8::MIN) },
        LabAction::BoostCreep { target: t, body_parts_count: Some(i8::MAX) },
        LabAction::UnboostCreep(t),
    ];
    let pc = [
        PowerCreepAction::Move(Direction::BottomRight),
        PowerCreepAction::MoveToCreep(t),
        PowerCreepAction::UsePower { power: PowerId::GenerateOps, target: None },
        PowerCreepAction::UsePower { power: PowerId::OperateFactory, target: Some(t) },
        PowerCreepAction::EnableRoom(t),
        PowerCreepAction::Renew(t),
        PowerCreepAction::Transfer { target: t, resource: ResourceType::Ops, amount: None },
        PowerCreepAction::Transfer { target: t, resource: custom, amount: Some(5) },
        PowerCreepAction::Withdraw { target: t, resource: ResourceType::Energy, amount: None },
        PowerCreepAction::Withdraw { target: t, resource: custom, amount: Some(u32::MAX) },
        PowerCreepAction::Pickup(t),
        PowerCreepAction::Drop { resource: ResourceType::Power, amount: None },
        PowerCreepAction::Drop { resource: custom, amount: Some(1) },
        PowerCreepAction::Say { message: "op".into(), is_public: true },
        PowerCreepAction::Say { message: "".into(), is_public: false },
    ];
    let rooms = [
        RoomAction::CreateConstructionSite {
            pos,
            structure_type: StructureType::Spawn,
            name: Some("Spawn1".into()),
        },
        RoomAction::CreateConstructionSite { pos, structure_type: StructureType::Road, name: None },
        RoomAction::RemoveConstructionSite(t),
        RoomAction::DestroyStructure(t),
    ];

    let mut out: Vec<Intent> =
        creep.into_iter().map(|action| Intent::Creep { actor: a, action }).collect();
    out.extend(spawn.into_iter().map(|action| Intent::Spawn { actor: a, action }));
    out.extend(tower.into_iter().map(|action| Intent::Tower { actor: a, action }));
    out.extend(lab.into_iter().map(|action| Intent::Lab { actor: a, action }));
    out.extend(
        [ControllerAction::Unclaim, ControllerAction::ActivateSafeMode]
            .into_iter()
            .map(|action| Intent::Controller { actor: a, action }),
    );
    out.extend([
        Intent::LinkTransfer { actor: a, target: t, amount: None },
        Intent::LinkTransfer { actor: a, target: t, amount: Some(800) },
        Intent::TerminalSend {
            actor: a,
            resource: ResourceType::Energy,
            amount: 1000,
            target_room: room,
            description: None,
        },
        Intent::TerminalSend {
            actor: a,
            resource: custom,
            amount: u32::MAX,
            target_room: room,
            description: Some("trade 交易".into()),
        },
        Intent::ObserveRoom { actor: a, target_room: room },
        Intent::ProcessPower { actor: a },
        Intent::LaunchNuke { actor: a, target_room: room, target_pos: pos },
        Intent::FactoryProduce { actor: a, resource: ResourceType::Battery },
        Intent::FactoryProduce { actor: a, resource: custom },
        Intent::SetPublic { actor: a, is_public: true },
        Intent::SetPublic { actor: a, is_public: false },
    ]);
    out.extend(pc.into_iter().map(|action| Intent::PowerCreep { actor: a, action }));
    out.extend(rooms.into_iter().map(Intent::Room));
    out
}

fn global_intent_samples(pos: Pos) -> Vec<GlobalIntent> {
    let id = ObjId::from_u64;
    let room = RoomName::from_coords(5, -6);
    let market = [
        MarketAction::CreateOrder {
            order_type: OrderType::Buy,
            resource_type: ResourceType::Energy,
            price_milli: u64::MAX,
            total_amount: 1,
            room_name: Some(room),
        },
        MarketAction::CreateOrder {
            order_type: OrderType::Sell,
            resource_type: ResourceType::Custom(9),
            price_milli: 0,
            total_amount: u32::MAX,
            room_name: None,
        },
        MarketAction::CancelOrder(id(1)),
        MarketAction::ChangeOrderPrice { order_id: id(1), new_price_milli: 1_500 },
        MarketAction::ExtendOrder { order_id: id(1), add_amount: 250 },
        MarketAction::Deal { order_id: id(1), amount: 100, target_room: Some(room) },
        MarketAction::Deal { order_id: id(1), amount: 100, target_room: None },
    ];
    let pc = [
        PowerCreepGlobalAction::Create { name: "pc1".into(), class: PowerClass::Operator },
        PowerCreepGlobalAction::Upgrade { id: id(2), power: PowerId::OperateController },
        PowerCreepGlobalAction::Spawn { name: "pc1".into(), power_spawn_id: id(3), room },
        PowerCreepGlobalAction::Suicide(id(2)),
        PowerCreepGlobalAction::Delete { id: id(2) },
        PowerCreepGlobalAction::CancelDelete { id: id(2) },
        PowerCreepGlobalAction::Rename { id: id(2), name: "新名".into() },
    ];
    let flags = [
        FlagAction::Create {
            room,
            pos,
            name: Some("F1".into()),
            color: Color::Red,
            secondary_color: Color::White,
        },
        FlagAction::Create {
            room,
            pos,
            name: None,
            color: Color::White,
            secondary_color: Color::Red,
        },
        FlagAction::Remove { name: "F1".into() },
        FlagAction::SetPosition { name: "F1".into(), room, pos },
        FlagAction::SetColor {
            name: "F1".into(),
            color: Color::Brown,
            secondary_color: Color::Grey,
        },
    ];
    market
        .into_iter()
        .map(GlobalIntent::Market)
        .chain(pc.into_iter().map(GlobalIntent::PowerCreep))
        .chain(flags.into_iter().map(GlobalIntent::Flag))
        .collect()
}

#[test]
fn every_intent_and_global_intent_variant_round_trips() {
    let intents = intent_samples(Pos::new(49, 0).unwrap());
    let globals = global_intent_samples(Pos::new(0, 49).unwrap());
    assert_covers(&INTENT_SHAPE, intents.iter().map(intent_tag));
    assert_covers(&GLOBAL_INTENT_SHAPE, globals.iter().map(global_intent_tag));

    let mut buf = Vec::new();
    for intent in &intents {
        buf.clear();
        encode_intent(&mut Writer::new(&mut buf), intent);
        let mut r = Reader::new(&buf);
        assert_eq!(&decode_intent(&mut r).unwrap(), intent);
        assert!(r.take(1).is_err(), "trailing bytes after {intent:?}");
    }
    for global in &globals {
        buf.clear();
        encode_global_intent(&mut Writer::new(&mut buf), global);
        let mut r = Reader::new(&buf);
        assert_eq!(&decode_global_intent(&mut r).unwrap(), global);
        assert!(r.take(1).is_err(), "trailing bytes after {global:?}");
    }

    let room = RoomName::from_coords(0, 0);
    let batch = TickBatch {
        intents: intents.into_iter().map(|i| (room, i)).collect(),
        global_intents: globals,
        ..TickBatch::default()
    };
    buf.clear();
    encode_tick_batch(&mut Writer::new(&mut buf), &batch);
    assert_eq!(decode_tick_batch(&buf).unwrap(), batch);
}
