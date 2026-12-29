#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeMap,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use overtick_engine::{RoomState, World};
use overtick_types::{
    BodyPartType, Color, ControllerAction, Creep, CreepAction, Direction, Effect, EffectId,
    ErrorCode, EventKind, FlagAction, GlobalIntent, Intent, Mineral, ObjId, Pos, PowerClass,
    PowerCreep, PowerCreepAccount, PowerCreepAction, PowerCreepGlobalAction, PowerId, PowerState,
    ResourceType, RoomEvent, RoomName, Source, SpawnAction, Store, Structure, StructureData,
    StructureType, Terrain, TowerAction, UserId,
    constants::{
        EXTENSION_HITS, FACTORY_CAPACITY, FACTORY_HITS, OBSERVER_HITS, POWER_SPAWN_ENERGY_CAPACITY,
        POWER_SPAWN_HITS, POWER_SPAWN_POWER_CAPACITY, SOURCE_ENERGY_CAPACITY,
        SPAWN_ENERGY_CAPACITY, SPAWN_HITS, STORAGE_CAPACITY, STORAGE_HITS, TERMINAL_CAPACITY,
        TERMINAL_COOLDOWN, TERMINAL_HITS, TOWER_CAPACITY, TOWER_HITS, terminal_energy_cost,
    },
};
use simd_json::{OwnedValue as Value, StaticNode, json, owned::Object as Map, prelude::*};
use smallvec::SmallVec;

#[path = "oracle/action_log.rs"]
mod action_log;

const U1: UserId = UserId(10);
const U2: UserId = UserId(20);

type TickBatch = (Vec<(UserId, Intent)>, Vec<(UserId, GlobalIntent)>);

fn uid_str(u: UserId) -> String {
    format!("u{}", u.0)
}

fn oracle_power_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/power_step.cjs")
}

fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            let inner = entries
                .into_iter()
                .map(|(k, val)| format!("{}:{}", json!(k).encode(), canonical_json(val)))
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{inner}}}")
        }
        Value::Array(arr) => {
            let inner = arr.iter().map(canonical_json).collect::<Vec<_>>().join(",");
            format!("[{inner}]")
        }
        other => other.encode(),
    }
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

fn powers_to_json(powers: &BTreeMap<PowerId, PowerState>) -> Value {
    let mut map = Map::new();
    for (&pid, st) in powers {
        map.insert(
            pid.as_u16().to_string(),
            json!({ "level": st.level, "cooldownTime": st.cooldown_time }),
        );
    }
    Value::from(map)
}

fn world_to_oracle(world: &World, room_name: RoomName) -> Value {
    let room = world.rooms.get(&room_name).unwrap();
    let rname_str = room_name.to_string();

    let mut users = Map::new();
    for (&uid, u) in &world.users {
        users.insert(
            uid_str(uid),
            json!({ "_id": uid_str(uid), "username": u.username, "power": u.power }),
        );
    }

    let mut objects = Vec::new();
    for s in &room.sources {
        let mut obj = json!({
            "_id": s.id.to_string(),
            "type": "source",
            "room": rname_str,
            "x": s.pos.x(),
            "y": s.pos.y(),
            "energy": s.energy,
            "energyCapacity": s.energy_capacity,
        });
        if let Some(regen) = s.next_regeneration_time {
            obj.insert("nextRegenerationTime", regen).unwrap();
        }
        objects.push(obj);
    }

    for m in &room.minerals {
        let mut obj = json!({
            "_id": m.id.to_string(),
            "type": "mineral",
            "room": rname_str,
            "x": m.pos.x(),
            "y": m.pos.y(),
            "mineralType": simd_json::serde::to_owned_value(m.mineral_type).unwrap(),
            "mineralAmount": m.amount,
            "density": m.density,
        });
        if let Some(regen) = m.next_regeneration_time {
            obj.insert("nextRegenerationTime", regen).unwrap();
        }
        objects.push(obj);
    }

    for c in &room.creeps {
        objects.push(json!({
            "_id": c.id.to_string(),
            "type": "creep",
            "room": rname_str,
            "x": c.pos.x(),
            "y": c.pos.y(),
            "user": uid_str(c.owner),
            "name": c.name,
            "hits": c.hits,
            "hitsMax": c.hits_max,
            "fatigue": c.fatigue,
            "spawning": c.spawning,
            "ageTime": c.age_time,
            "store": store_to_json(&c.store),
            "storeCapacity": c.store.capacity_for(ResourceType::Energy).unwrap_or(0),
            "body": c.body.iter().map(|p| json!({ "type": p.kind.screeps_name(), "hits": p.hits })).collect::<Vec<_>>(),
        }));
    }

    for pc in &room.power_creeps {
        objects.push(json!({
            "_id": pc.id.to_string(),
            "type": "powerCreep",
            "room": rname_str,
            "x": pc.pos.x(),
            "y": pc.pos.y(),
            "user": uid_str(pc.owner),
            "name": pc.name,
            "className": pc.class.screeps_name(),
            "level": pc.level,
            "hits": pc.hits,
            "hitsMax": pc.hits_max,
            "ageTime": pc.age_time,
            "store": store_to_json(&pc.store),
            "storeCapacity": pc.store.capacity_for(ResourceType::Ops).unwrap_or(0),
            "powers": powers_to_json(&pc.powers),
            "shard": "shard0",
            "spawnCooldownTime": Value::Static(StaticNode::Null),
        }));
    }

    for st in &room.structures {
        let mut obj = json!({
            "_id": st.id.to_string(),
            "type": st.structure_type().screeps_name(),
            "room": rname_str,
            "x": st.pos.x(),
            "y": st.pos.y(),
            "hits": st.hits,
            "hitsMax": st.hits_max,
            "off": st.off,
        });
        if let Some(owner) = st.owner {
            obj.insert("user", uid_str(owner)).unwrap();
        }
        match &st.data {
            StructureData::Controller { level, progress, downgrade_time, .. } => {
                obj.insert("level", *level).unwrap();
                obj.insert("progress", *progress).unwrap();
                obj.insert("isPowerEnabled", room.power_enabled).unwrap();
                if let Some(dt) = downgrade_time {
                    obj.insert("downgradeTime", *dt).unwrap();
                }
            }
            StructureData::PowerSpawn => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert(
                    "storeCapacityResource",
                    json!({
                        "energy": POWER_SPAWN_ENERGY_CAPACITY,
                        "power": POWER_SPAWN_POWER_CAPACITY,
                    }),
                )
                .unwrap();
            }
            StructureData::Storage => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacity", STORAGE_CAPACITY).unwrap();
            }
            StructureData::Extension => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                let cap = st.store.capacity_for(ResourceType::Energy).unwrap_or(200);
                obj.insert("storeCapacityResource", json!({ "energy": cap })).unwrap();
            }
            StructureData::Tower => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacityResource", json!({ "energy": TOWER_CAPACITY })).unwrap();
            }
            StructureData::Factory { level, cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacity", FACTORY_CAPACITY).unwrap();
                obj.insert("level", *level).unwrap();
                obj.insert("cooldownTime", *cooldown_time).unwrap();
            }
            StructureData::Spawn { name, spawning } => {
                obj.insert("name", name.as_str()).unwrap();
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacityResource", json!({ "energy": SPAWN_ENERGY_CAPACITY }))
                    .unwrap();
                if let Some(sp) = spawning {
                    obj.insert(
                        "spawning",
                        json!({
                            "name": sp.name,
                            "needTime": sp.need_time,
                            "spawnTime": sp.spawn_time,
                        }),
                    )
                    .unwrap();
                }
            }
            StructureData::Terminal { cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacity", TERMINAL_CAPACITY).unwrap();
                obj.insert("cooldownTime", *cooldown_time).unwrap();
            }
            StructureData::Rampart { is_public, next_decay_time } => {
                obj.insert("isPublic", *is_public).unwrap();
                obj.insert("nextDecayTime", *next_decay_time).unwrap();
            }
            StructureData::Road { next_decay_time } => {
                obj.insert("nextDecayTime", *next_decay_time).unwrap();
            }
            _ => {}
        }
        if let Some(effs) = room.effects.get(&st.id) {
            obj.insert(
                "effects",
                json!(
                    effs.iter()
                        .map(
                            |e| json!({ "power": e.id.0, "level": e.level, "endTime": e.end_time })
                        )
                        .collect::<Vec<_>>()
                ),
            )
            .unwrap();
        }
        objects.push(obj);
    }

    let user_pcs: Vec<Value> = world
        .power_creeps
        .values()
        .map(|pc| {
            json!({
                "_id": pc.id.to_string(),
                "user": uid_str(pc.owner),
                "name": pc.name,
                "className": pc.class.screeps_name(),
                "level": pc.level,
                "hitsMax": pc.hits_max,
                "store": {},
                "storeCapacity": pc.store_capacity,
                "powers": powers_to_json(&pc.powers),
                "spawnCooldownTime": if pc.room.is_some() { Value::Static(StaticNode::Null) } else { json!(0) },
                "shard": if pc.room.is_some() { json!("shard0") } else { Value::Static(StaticNode::Null) },
            })
        })
        .collect();

    json!({
        "time": world.time,
        "roomName": rname_str,
        "terrain": room.terrain.to_screeps_str(),
        "users": Value::from(users),
        "objects": objects,
        "userPowerCreeps": user_pcs,
    })
}

fn room_intent_to_oracle(user: UserId, intent: &Intent) -> Value {
    match intent {
        Intent::PowerCreep { actor, action } => {
            let (method, payload) = match action {
                PowerCreepAction::Move(dir) => ("move", json!({ "direction": dir.as_u8() })),
                PowerCreepAction::MoveToCreep(id) => ("move", json!({ "target": id.to_string() })),
                PowerCreepAction::EnableRoom(id) => ("enableRoom", json!({ "id": id.to_string() })),
                PowerCreepAction::Renew(id) => ("renew", json!({ "id": id.to_string() })),
                PowerCreepAction::UsePower { power, target } => (
                    "usePower",
                    json!({ "power": power.as_u16(), "id": target.map(|id| id.to_string()) }),
                ),
                PowerCreepAction::Transfer { target, resource, amount } => (
                    "transfer",
                    json!({
                        "id": target.to_string(),
                        "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                        "amount": amount,
                    }),
                ),
                PowerCreepAction::Withdraw { target, resource, amount } => (
                    "withdraw",
                    json!({
                        "id": target.to_string(),
                        "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                        "amount": amount,
                    }),
                ),
                PowerCreepAction::Pickup(id) => ("pickup", json!({ "id": id.to_string() })),
                PowerCreepAction::Drop { resource, amount } => (
                    "drop",
                    json!({
                        "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                        "amount": amount,
                    }),
                ),
                PowerCreepAction::Say { message, is_public } => {
                    ("say", json!({ "message": message, "isPublic": is_public }))
                }
            };
            json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": method,
                "payload": payload,
            })
        }
        Intent::Tower { actor, action: TowerAction::Attack(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "towerAttack",
            "payload": { "id": id.to_string() },
        }),
        Intent::Tower { actor, action: TowerAction::Heal(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "towerHeal",
            "payload": { "id": id.to_string() },
        }),
        Intent::Creep { actor, action: CreepAction::Move(dir) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "move",
            "payload": { "direction": dir.as_u8() },
        }),
        Intent::Creep { actor, action: CreepAction::Attack(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "attack",
            "payload": { "id": id.to_string() },
        }),
        Intent::Creep { actor, action: CreepAction::RangedAttack(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "rangedAttack",
            "payload": { "id": id.to_string() },
        }),
        Intent::Creep { actor, action: CreepAction::RangedMassAttack } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "rangedMassAttack",
            "payload": {},
        }),
        Intent::Creep { actor, action: CreepAction::Heal(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "heal",
            "payload": { "id": id.to_string() },
        }),
        Intent::Creep { actor, action: CreepAction::Transfer { target, resource, amount } } => {
            json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "transfer",
                "payload": {
                    "id": target.to_string(),
                    "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                    "amount": amount,
                },
            })
        }
        Intent::Spawn { actor, action: SpawnAction::SpawnCreep { name, body, .. } } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "spawnCreep",
            "payload": {
                "name": name,
                "body": body.iter().map(|b| b.screeps_name()).collect::<Vec<_>>(),
            },
        }),
        Intent::Creep { actor, action: CreepAction::UpgradeController(id) } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "upgradeController",
            "payload": { "id": id.to_string() },
        }),
        Intent::Creep { actor, action: CreepAction::Withdraw { target, resource, amount } } => {
            json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "withdraw",
                "payload": {
                    "id": target.to_string(),
                    "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                    "amount": amount,
                },
            })
        }
        Intent::ObserveRoom { actor, target_room } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "observeRoom",
            "payload": { "roomName": target_room.to_string() },
        }),
        _ => panic!("unsupported intent in power_creep_oracle_diff"),
    }
}

fn global_intent_to_oracle(user: UserId, intent: &GlobalIntent) -> Value {
    let GlobalIntent::PowerCreep(action) = intent else {
        panic!("expected PowerCreep global intent");
    };
    let (method, payload) = match action {
        PowerCreepGlobalAction::Create { name, class } => {
            ("createPowerCreep", json!({ "name": name, "className": class.screeps_name() }))
        }
        PowerCreepGlobalAction::Upgrade { id, power } => {
            ("upgradePowerCreep", json!({ "id": id.to_string(), "power": power.as_u16() }))
        }
        PowerCreepGlobalAction::Spawn { name, power_spawn_id, .. } => {
            ("spawnPowerCreep", json!({ "name": name, "powerSpawnId": power_spawn_id.to_string() }))
        }
        PowerCreepGlobalAction::Suicide(id) => {
            ("suicidePowerCreep", json!({ "id": id.to_string() }))
        }
        PowerCreepGlobalAction::Delete { id } => {
            ("deletePowerCreep", json!({ "id": id.to_string() }))
        }
        PowerCreepGlobalAction::CancelDelete { id } => {
            ("deletePowerCreep", json!({ "id": id.to_string(), "cancel": true }))
        }
        PowerCreepGlobalAction::Rename { id, name } => {
            ("renamePowerCreep", json!({ "id": id.to_string(), "name": name }))
        }
    };
    json!({
        "user": uid_str(user),
        "method": method,
        "payload": payload,
    })
}

fn normalize_event(ev: &RoomEvent) -> Value {
    match &ev.kind {
        EventKind::Attack { target_id, damage, attack_type } => json!({
            "event": 1,
            "objectId": ev.object_id.to_string(),
            "data": { "targetId": target_id.to_string(), "damage": damage, "attackType": *attack_type as u8 },
        }),
        EventKind::UpgradeController { amount, energy_spent } => json!({
            "event": 9,
            "objectId": ev.object_id.to_string(),
            "data": { "amount": amount, "energySpent": energy_spent },
        }),
        EventKind::Power { power, target_id } => {
            let mut data = Map::new();
            data.insert("power".to_owned(), json!(power.as_u16()));
            if let Some(tid) = target_id {
                data.insert("targetId".to_owned(), json!(tid.to_string()));
            }
            json!({
                "event": 11,
                "objectId": ev.object_id.to_string(),
                "data": Value::from(data),
            })
        }
        EventKind::Heal { target_id, amount, heal_type } => json!({
            "event": 6,
            "objectId": ev.object_id.to_string(),
            "data": {
                "targetId": target_id.to_string(),
                "amount": amount,
                "healType": *heal_type as u8,
            },
        }),
        EventKind::Transfer { target_id, resource_type, amount } => json!({
            "event": 12,
            "objectId": ev.object_id.to_string(),
            "data": {
                "targetId": target_id.to_string(),
                "resourceType": simd_json::serde::to_owned_value(resource_type).unwrap(),
                "amount": amount,
            },
        }),
        EventKind::Exit { room, pos } => json!({
            "event": 10,
            "objectId": ev.object_id.to_string(),
            "data": { "room": room.to_string(), "x": pos.x(), "y": pos.y() },
        }),
        _ => panic!("unexpected event in power_creep_oracle_diff: {ev:?}"),
    }
}

fn run_power_oracle(world: &World, room_name: RoomName, ticks: &[TickBatch]) -> Value {
    let mut payload = world_to_oracle(world, room_name);
    payload
        .insert(
            "ticks",
            json!(
                ticks
                    .iter()
                    .map(|(r, g)| json!({
                        "roomIntents": r.iter().map(|(u, i)| room_intent_to_oracle(*u, i)).collect::<Vec<_>>(),
                        "globalIntents": g.iter().map(|(u, i)| global_intent_to_oracle(*u, i)).collect::<Vec<_>>(),
                    }))
                    .collect::<Vec<_>>()
            ),
        )
        .unwrap();

    let mut child = Command::new("node")
        .arg(oracle_power_script())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn power oracle");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(simd_json::to_string(&payload).unwrap().as_bytes())
        .unwrap();

    let mut output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "power oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    simd_json::to_owned_value(&mut output.stdout).unwrap()
}

fn assert_power_parity(initial: &World, room_name: RoomName, ticks: &[TickBatch]) -> World {
    let oracle = run_power_oracle(initial, room_name, ticks);
    let mut world = initial.clone();

    for (tick_idx, (room_intents, global_intents)) in ticks.iter().enumerate() {
        let mut by_room = BTreeMap::new();
        if !room_intents.is_empty() {
            by_room.insert(room_name, room_intents.clone());
        }
        let report = world.step_with_global(&by_room, global_intents);

        let rust_room_codes: Vec<i64> = report
            .codes
            .get(&room_name)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|c| i64::from(c.as_i8()))
            .collect();
        let oracle_room_codes: Vec<i64> = oracle["ticks"][tick_idx]["roomCodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(rust_room_codes, oracle_room_codes, "tick {tick_idx} room codes diverged");

        let rust_global_codes: Vec<i64> =
            report.global_codes.iter().map(|c| i64::from(c.as_i8())).collect();
        let oracle_global_codes: Vec<i64> = oracle["ticks"][tick_idx]["globalCodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(rust_global_codes, oracle_global_codes, "tick {tick_idx} global codes diverged");

        let room = world.rooms.get(&room_name).unwrap();
        let mut rust_events: Vec<Value> = room.events.iter().map(normalize_event).collect();
        let mut oracle_events: Vec<Value> =
            oracle["ticks"][tick_idx]["eventLog"].as_array().unwrap().clone();
        rust_events.sort_by_key(canonical_json);
        oracle_events.sort_by_key(canonical_json);
        assert_eq!(rust_events, oracle_events, "tick {tick_idx} eventLog diverged");
        let (rust_logs, oracle_logs) = action_log::logged_actions(
            room,
            &oracle["ticks"][tick_idx]["actionLogs"],
            |id| id,
            canonical_json,
        );
        assert_eq!(rust_logs, oracle_logs, "tick {tick_idx} actionLog diverged");
    }

    // Compare account-level power creeps (by name)
    let mut rust_accs: Vec<Value> = world
        .power_creeps
        .values()
        .map(|pc| {
            let pmap: Map =
                pc.powers.iter().map(|(k, v)| (k.as_u16().to_string(), json!(v.level))).collect();
            json!({
                "name": pc.name,
                "user": uid_str(pc.owner),
                "className": pc.class.screeps_name(),
                "level": pc.level,
                "hitsMax": pc.hits_max,
                "storeCapacity": pc.store_capacity,
                "spawned": pc.room.is_some(),
                "powers": Value::from(pmap),
            })
        })
        .collect();
    let mut oracle_accs: Vec<Value> = oracle["userPowerCreeps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pc| {
            let mut pmap = Map::new();
            if let Some(obj) = pc.get("powers").and_then(Value::as_object) {
                for (k, v) in obj {
                    let lvl = v.get("level").and_then(Value::as_u64).unwrap_or(0);
                    if lvl > 0 {
                        pmap.insert(k.clone(), json!(lvl));
                    }
                }
            }
            json!({
                "name": pc["name"].clone(),
                "user": pc["user"].clone(),
                "className": pc["className"].clone(),
                "level": pc["level"].clone(),
                "hitsMax": pc["hitsMax"].clone(),
                "storeCapacity": pc["storeCapacity"].clone(),
                "spawned": !pc.get("shard").is_none_or(Value::is_null),
                "powers": Value::from(pmap),
            })
        })
        .collect();
    rust_accs.sort_by_key(|v| v["name"].as_str().unwrap().to_owned());
    oracle_accs.sort_by_key(|v| v["name"].as_str().unwrap().to_owned());
    assert_eq!(rust_accs, oracle_accs, "account powerCreeps diverged");

    // Compare live room power creeps
    let room = world.rooms.get(&room_name).unwrap();
    let oracle_objs = oracle["objects"].as_array().unwrap();
    let mut rust_live: Vec<Value> = room
        .power_creeps
        .iter()
        .map(|pc| {
            json!({
                "name": pc.name,
                "x": pc.pos.x(),
                "y": pc.pos.y(),
                "level": pc.level,
                "hits": pc.hits,
                "hitsMax": pc.hits_max,
                "ageTime": pc.age_time,
                "ops": pc.store.amount(ResourceType::Ops),
                "energy": pc.store.amount(ResourceType::Energy),
            })
        })
        .collect();
    let mut oracle_live: Vec<Value> = oracle_objs
        .iter()
        .filter(|o| o["type"] == "powerCreep")
        .map(|o| {
            json!({
                "name": o["name"].clone(),
                "x": o["x"].clone(),
                "y": o["y"].clone(),
                "level": o["level"].clone(),
                "hits": o["hits"].clone(),
                "hitsMax": o["hitsMax"].clone(),
                "ageTime": o["ageTime"].clone(),
                "ops": o.get("store").and_then(|s| s.get("ops")).and_then(Value::as_u64).unwrap_or(0),
                "energy": o.get("store").and_then(|s| s.get("energy")).and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .collect();
    rust_live.sort_by_key(|v| v["name"].as_str().unwrap().to_owned());
    oracle_live.sort_by_key(|v| v["name"].as_str().unwrap().to_owned());
    assert_eq!(rust_live, oracle_live, "room powerCreeps diverged");

    // Compare controller power_enabled
    if let Some(o_ctrl) = oracle_objs.iter().find(|o| o["type"] == "controller") {
        assert_eq!(
            room.power_enabled,
            o_ctrl.get("isPowerEnabled").and_then(Value::as_bool).unwrap_or(false),
            "controller isPowerEnabled diverged"
        );
    }

    // Compare extensions energy + storage energy + factory level + source energy + enemy creep hits
    for st in &room.structures {
        if let Some(o) = oracle_objs.iter().find(|v| v["_id"].as_str() == Some(&st.id.to_string()))
        {
            let o_energy =
                o.get("store").and_then(|s| s.get("energy")).and_then(Value::as_u64).unwrap_or(0);
            assert_eq!(
                u64::from(st.store.amount(ResourceType::Energy)),
                o_energy,
                "structure {:?} energy diverged",
                st.structure_type()
            );
            if let StructureData::Factory { level, .. } = st.data {
                assert_eq!(
                    u64::from(level),
                    o.get("level").and_then(Value::as_u64).unwrap_or(0),
                    "factory level diverged"
                );
            }
        }
    }
    for s in &room.sources {
        let o = oracle_objs.iter().find(|v| v["_id"].as_str() == Some(&s.id.to_string())).unwrap();
        assert_eq!(u64::from(s.energy), o["energy"].as_u64().unwrap(), "source energy diverged");
    }
    for m in &room.minerals {
        let o = oracle_objs.iter().find(|v| v["_id"].as_str() == Some(&m.id.to_string())).unwrap();
        assert_eq!(
            u64::from(m.amount),
            o["mineralAmount"].as_u64().unwrap(),
            "mineral amount diverged"
        );
    }
    for s in &room.structures {
        if let Some(o) = oracle_objs.iter().find(|v| v["_id"].as_str() == Some(&s.id.to_string())) {
            if s.structure_type() == StructureType::Storage {
                assert_eq!(
                    s.store.capacity_for(ResourceType::Energy).map(u64::from),
                    o.get("storeCapacity").and_then(Value::as_u64),
                    "storage capacity diverged"
                );
            }
            if let StructureData::Spawn { spawning: Some(sp), .. } = &s.data {
                let osp = o.get("spawning").and_then(Value::as_object).expect("oracle spawning");
                assert_eq!(u64::from(sp.need_time), osp["needTime"].as_u64().unwrap());
                assert_eq!(u64::from(sp.spawn_time), osp["spawnTime"].as_u64().unwrap());
            }
        }
    }
    for c in &room.creeps {
        let o = oracle_objs
            .iter()
            .find(|v| v["type"] == "creep" && v["name"].as_str() == Some(c.name.as_str()))
            .unwrap();
        assert_eq!(u64::from(c.hits), o["hits"].as_u64().unwrap(), "creep hits diverged");
        assert_eq!(c.spawning, o["spawning"].as_bool().unwrap_or(false), "creep spawning diverged");
    }

    // Compare tombstones count & decayTime
    let rust_tombs: Vec<u32> = room.tombstones.iter().map(|t| t.decay_time).collect();
    let oracle_tombs: Vec<u32> = oracle_objs
        .iter()
        .filter(|o| o["type"] == "tombstone")
        .map(|o| o["decayTime"].as_u64().unwrap() as u32)
        .collect();
    assert_eq!(rust_tombs, oracle_tombs, "tombstones diverged");

    world
}

fn rcl8_room_with_power_spawn(room_name: RoomName) -> (RoomState, ObjId, ObjId) {
    let mut room = RoomState::empty(room_name, Terrain::plain());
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
            safe_mode_available: 1,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    });
    let ps_id = ObjId::from_u64(2);
    let mut ps_caps = SmallVec::new();
    ps_caps.push((ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY));
    ps_caps.push((ResourceType::Power, POWER_SPAWN_POWER_CAPACITY));
    room.structures.push(Structure {
        id: ps_id,
        pos: Pos::new(22, 20).unwrap(),
        owner: Some(U1),
        hits: POWER_SPAWN_HITS,
        hits_max: POWER_SPAWN_HITS,
        store: Store::with_capacities(overtick_types::StoreCapacity::PerResource(ps_caps)),
        off: false,
        data: StructureData::PowerSpawn,
    });
    (room, ctrl_id, ps_id)
}

/// Renames its power creep 60 times.
struct Renamer(ObjId);

impl overtick_engine::Bot for Renamer {
    fn tick(
        &mut self,
        _: &overtick_engine::WorldSnapshot<'_>,
        sink: &mut overtick_engine::IntentSink<'_>,
    ) {
        for n in 1..=60 {
            let rename =
                PowerCreepGlobalAction::Rename { id: self.0, name: format!("Op{n}").into() };
            assert_eq!(sink.submit_global(GlobalIntent::PowerCreep(rename)), Ok(()));
        }
    }
}

/// Not in the oracle's processor: official `pushByName` in the player's runtime drops the rest.
#[test]
fn account_calls_on_power_creeps_past_50_a_tick_do_nothing() {
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    let id = ObjId::from_u64(500);
    let account = PowerCreepAccount {
        id,
        name: "Op".into(),
        owner: U1,
        class: PowerClass::Operator,
        level: 0,
        hits_max: 1000,
        store_capacity: 100,
        powers: BTreeMap::new(),
        spawn_cooldown_time: Some(0),
        delete_time: None,
        room: None,
    };
    world.power_creeps.insert(id, account);
    let mut runner = overtick_engine::SimRunner::new(world);
    runner.seat_bot(U1, "alice", Box::new(Renamer(id)));
    runner.run_ticks(1);
    assert_eq!(runner.world().power_creeps[&id].name, "Op50");
}

#[test]
fn diff_power_creep_global_lifecycle_create_upgrade_rename_spawn_suicide() {
    let rname: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    // GPL 4 (4^2 * 1000 = 16_000 power) -> 4 total power levels
    world.users.get_mut(&U1).unwrap().power = 16_000;
    let (room, _, ps_id) = rcl8_room_with_power_spawn(rname);
    world.insert_room(room);

    let pc0_id = ObjId::from_u64(500);
    world.power_creeps.insert(
        pc0_id,
        PowerCreepAccount {
            id: pc0_id,
            name: "Op0".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 0,
            hits_max: 1000,
            store_capacity: 100,
            powers: BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );

    // Tick 100: create Op1, duplicate Op0 -> NameExists, rename Op0 -> Alpha, upgrade Alpha (GenerateOps -> lvl 1), spawn Alpha
    // Tick 101: rename spawned Alpha -> Busy, delete spawned Alpha -> Busy, suicide Alpha -> dies & spawns tombstone
    assert_power_parity(
        &world,
        rname,
        &[
            (
                vec![],
                vec![
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Create {
                            name: "Op1".into(),
                            class: PowerClass::Operator,
                        }),
                    ),
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Create {
                            name: "Op0".into(),
                            class: PowerClass::Operator,
                        }),
                    ),
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Rename {
                            id: pc0_id,
                            name: "Alpha".into(),
                        }),
                    ),
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Upgrade {
                            id: pc0_id,
                            power: PowerId::GenerateOps,
                        }),
                    ),
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Spawn {
                            name: "Op0".into(),
                            power_spawn_id: ps_id,
                            room: rname,
                        }),
                    ),
                ],
            ),
            (
                vec![],
                vec![
                    (
                        U1,
                        GlobalIntent::PowerCreep(PowerCreepGlobalAction::Rename {
                            id: pc0_id,
                            name: "Beta".into(),
                        }),
                    ),
                    (U1, GlobalIntent::PowerCreep(PowerCreepGlobalAction::Delete { id: pc0_id })),
                    (U1, GlobalIntent::PowerCreep(PowerCreepGlobalAction::Suicide(pc0_id))),
                ],
            ),
        ],
    );
}

#[test]
fn diff_power_creep_enable_room_renew_and_operator_powers() {
    let rname: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");
    let (mut room, ctrl_id, ps_id) = rcl8_room_with_power_spawn(rname);

    let storage_id = ObjId::from_u64(3);
    let mut st_store = Store::with_general_capacity(STORAGE_CAPACITY);
    st_store.add(ResourceType::Energy, 5000);
    room.structures.push(Structure {
        id: storage_id,
        pos: Pos::new(22, 22).unwrap(),
        owner: Some(U1),
        hits: STORAGE_HITS,
        hits_max: STORAGE_HITS,
        store: st_store,
        off: false,
        data: StructureData::Storage,
    });

    // 2 empty RCL8 extensions (200 cap each -> 400 total; lvl 1 OperateExtension = 0.2 * 400 = 80 energy)
    for (i, pos) in [(23, 22), (24, 22)].into_iter().enumerate() {
        room.structures.push(Structure {
            id: ObjId::from_u64(10 + i as u64),
            pos: Pos::new(pos.0, pos.1).unwrap(),
            owner: Some(U1),
            hits: EXTENSION_HITS,
            hits_max: EXTENSION_HITS,
            store: Store::with_resource_capacity(ResourceType::Energy, 200),
            off: false,
            data: StructureData::Extension,
        });
    }

    let wall_id = ObjId::from_u64(20);
    room.structures.push(Structure {
        id: wall_id,
        pos: Pos::new(23, 21).unwrap(),
        owner: None,
        hits: 1000,
        hits_max: 300_000_000,
        store: Store::default(),
        off: false,
        data: StructureData::wall(),
    });

    let factory_id = ObjId::from_u64(21);
    room.structures.push(Structure {
        id: factory_id,
        pos: Pos::new(21, 22).unwrap(),
        owner: Some(U1),
        hits: FACTORY_HITS,
        hits_max: FACTORY_HITS,
        store: Store::with_general_capacity(FACTORY_CAPACITY),
        off: false,
        data: StructureData::Factory { level: 0, cooldown_time: 0 },
    });

    let tower_id = ObjId::from_u64(22);
    let mut t_store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    t_store.add(ResourceType::Energy, 1000);
    room.structures.push(Structure {
        id: tower_id,
        pos: Pos::new(20, 22).unwrap(),
        owner: Some(U1),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store: t_store,
        off: false,
        data: StructureData::Tower,
    });

    let source_id = ObjId::from_u64(30);
    room.sources.push(Source {
        id: source_id,
        pos: Pos::new(22, 19).unwrap(),
        energy: 1000,
        energy_capacity: SOURCE_ENERGY_CAPACITY,
        next_regeneration_time: Some(350),
        invader_harvested: 0,
    });

    let enemy_id = ObjId::from_u64(40);
    let mut enemy =
        Creep::new(enemy_id, "intruder", U2, Pos::new(20, 26).unwrap(), &[BodyPartType::Tough; 10]);
    enemy.age_time = Some(1000);
    room.creeps.push(enemy);

    let pc_id = ObjId::from_u64(600);
    let mut powers = BTreeMap::new();
    for pid in [
        PowerId::GenerateOps,
        PowerId::OperateExtension,
        PowerId::Fortify,
        PowerId::OperateFactory,
        PowerId::OperateTower,
        PowerId::RegenSource,
        PowerId::Shield,
    ] {
        powers.insert(pid, PowerState { level: 1, cooldown_time: 0 });
    }
    let mut pc_store = Store::with_general_capacity(1100);
    pc_store.add(ResourceType::Ops, 500);
    room.power_creeps.push(PowerCreep {
        id: pc_id,
        name: "Prime".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(21, 20).unwrap(),
        level: 10,
        hits: 11_000,
        hits_max: 11_000,
        age_time: 4000,
        store: pc_store,
        powers: powers.clone(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "Prime".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 10,
            hits_max: 11_000,
            store_capacity: 1100,
            powers,
            spawn_cooldown_time: None,
            delete_time: None,
            room: Some(rname),
        },
    );
    world.insert_room(room);

    // Tick 100: usePower(GenerateOps) -> InvalidArgs (not enabled); enableRoom(ctrl); renew(ps)
    // Tick 101: usePower(GenerateOps) succeeds (+1 Ops, cd=50); move(Bottom) to (21,21)
    // Tick 102: usePower(GenerateOps) -> Tired; usePower(OperateExtension, storage) fills 80 energy
    // Tick 103: usePower(Fortify, wall) + usePower(OperateFactory, factory)
    // Tick 104: usePower(OperateTower, tower)
    // Tick 105: tower.attack(enemy) deals 1.1x boosted damage (660 vs 600!) + usePower(Shield)
    let after = assert_power_parity(
        &world,
        rname,
        &[
            (
                vec![
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::UsePower {
                                power: PowerId::GenerateOps,
                                target: None,
                            },
                        },
                    ),
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::EnableRoom(ctrl_id),
                        },
                    ),
                    (
                        U1,
                        Intent::PowerCreep { actor: pc_id, action: PowerCreepAction::Renew(ps_id) },
                    ),
                ],
                vec![],
            ),
            (
                vec![
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::UsePower {
                                power: PowerId::GenerateOps,
                                target: None,
                            },
                        },
                    ),
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::Move(Direction::Bottom),
                        },
                    ),
                ],
                vec![],
            ),
            (
                vec![
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::UsePower {
                                power: PowerId::GenerateOps,
                                target: None,
                            },
                        },
                    ),
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::UsePower {
                                power: PowerId::OperateExtension,
                                target: Some(storage_id),
                            },
                        },
                    ),
                ],
                vec![],
            ),
            (
                vec![(
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::OperateFactory,
                            target: Some(factory_id),
                        },
                    },
                )],
                vec![],
            ),
            (
                vec![(
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::OperateTower,
                            target: Some(tower_id),
                        },
                    },
                )],
                vec![],
            ),
            (
                vec![
                    (U1, Intent::Tower { actor: tower_id, action: TowerAction::Attack(enemy_id) }),
                    (
                        U1,
                        Intent::PowerCreep {
                            actor: pc_id,
                            action: PowerCreepAction::UsePower {
                                power: PowerId::Shield,
                                target: None,
                            },
                        },
                    ),
                ],
                vec![],
            ),
        ],
    );

    // Verify shielded rampart was created at PowerCreep's tile (21, 21) with 5000 hits!
    let final_room = after.rooms.get(&rname).unwrap();
    let shield = final_room
        .structures
        .iter()
        .find(|s| {
            s.structure_type() == StructureType::Rampart && s.pos == Pos::new(21, 21).unwrap()
        })
        .expect("PWR_SHIELD rampart created");
    assert_eq!(shield.hits, 5000);
    // Verify Tower dealt 1.1x boosted damage (660 out of 1000 -> 340 hits left)
    assert_eq!(final_room.creep(enemy_id).unwrap().hits, 340);
}

#[test]
fn diff_power_creep_regen_source_and_logistics() {
    let rname: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(U1, "alice");
    let (mut room, ..) = rcl8_room_with_power_spawn(rname);
    room.power_enabled = true;

    let storage_id = ObjId::from_u64(3);
    let mut st_store = Store::with_general_capacity(STORAGE_CAPACITY);
    st_store.add(ResourceType::Energy, 1000);
    room.structures.push(Structure {
        id: storage_id,
        pos: Pos::new(22, 22).unwrap(),
        owner: Some(U1),
        hits: STORAGE_HITS,
        hits_max: STORAGE_HITS,
        store: st_store,
        off: false,
        data: StructureData::Storage,
    });

    let source_id = ObjId::from_u64(30);
    room.sources.push(Source {
        id: source_id,
        pos: Pos::new(22, 20).unwrap(),
        energy: 1000,
        energy_capacity: SOURCE_ENERGY_CAPACITY,
        next_regeneration_time: Some(450),
        invader_harvested: 0,
    });

    let pc_id = ObjId::from_u64(601);
    let mut powers = BTreeMap::new();
    powers.insert(PowerId::RegenSource, PowerState { level: 2, cooldown_time: 0 });
    room.power_creeps.push(PowerCreep {
        id: pc_id,
        name: "RegenOp".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(22, 21).unwrap(),
        level: 11,
        hits: 12_000,
        hits_max: 12_000,
        age_time: 5000,
        store: Store::with_general_capacity(1200),
        powers: powers.clone(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "RegenOp".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 11,
            hits_max: 12_000,
            store_capacity: 1200,
            powers,
            spawn_cooldown_time: None,
            delete_time: None,
            room: Some(rname),
        },
    );
    world.insert_room(room);

    // Tick 200: withdraw 50 Energy from Storage + usePower(RegenSource, source) (lvl 2 = +100 every 15 ticks!)
    // Tick 201: transfer 20 Energy back to Storage + drop 10 Energy
    // Ticks 202..216: advance through 15 ticks so PWR_REGEN_SOURCE triggers (+100 energy on source!)
    let mut ticks = vec![
        (
            vec![
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::Withdraw {
                            target: storage_id,
                            resource: ResourceType::Energy,
                            amount: Some(50),
                        },
                    },
                ),
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::RegenSource,
                            target: Some(source_id),
                        },
                    },
                ),
            ],
            vec![],
        ),
        (
            vec![(
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::Transfer {
                        target: storage_id,
                        resource: ResourceType::Energy,
                        amount: Some(20),
                    },
                },
            )],
            vec![],
        ),
    ];
    for _ in 0..16 {
        ticks.push((vec![], vec![]));
    }
    let after = assert_power_parity(&world, rname, &ticks);
    assert_eq!(after.rooms.get(&rname).unwrap().source(source_id).unwrap().energy, 1100);
}

#[test]
fn diff_remaining_eight_operator_powers_downstream_effects() {
    let rname: RoomName = "W0N0".parse().unwrap();
    let far_room: RoomName = "E25N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");
    let (mut room, ctrl_id, _) = rcl8_room_with_power_spawn(rname);
    room.power_enabled = true;

    let spawn1_id = ObjId::from_u64(30);
    let mut sp1_store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    sp1_store.add(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: spawn1_id,
        pos: Pos::new(21, 21).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: sp1_store,
        off: false,
        data: StructureData::Spawn { name: "Sp1".into(), spawning: None },
    });

    let spawn2_id = ObjId::from_u64(31);
    let mut sp2_store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    sp2_store.add(ResourceType::Energy, 300);
    room.structures.push(Structure {
        id: spawn2_id,
        pos: Pos::new(23, 21).unwrap(),
        owner: Some(U1),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store: sp2_store,
        off: false,
        data: StructureData::Spawn {
            name: "Sp2".into(),
            spawning: Some(overtick_types::SpawningCreep {
                name: "Paused".into(),
                need_time: 18,
                spawn_time: 217,
                directions: SmallVec::new(),
            }),
        },
    });
    let mut paused_creep = Creep::new(
        ObjId::from_u64(42),
        "Paused",
        U1,
        Pos::new(23, 21).unwrap(),
        &[BodyPartType::Move],
    );
    paused_creep.spawning = true;
    room.creeps.push(paused_creep);

    let storage_id = ObjId::from_u64(32);
    room.structures.push(Structure {
        id: storage_id,
        pos: Pos::new(22, 22).unwrap(),
        owner: Some(U1),
        hits: STORAGE_HITS,
        hits_max: STORAGE_HITS,
        store: Store::with_general_capacity(STORAGE_CAPACITY),
        off: false,
        data: StructureData::Storage,
    });

    let obs_id = ObjId::from_u64(33);
    room.structures.push(Structure {
        id: obs_id,
        pos: Pos::new(22, 23).unwrap(),
        owner: Some(U1),
        hits: OBSERVER_HITS,
        hits_max: OBSERVER_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Observer,
    });

    let term_id = ObjId::from_u64(34);
    let mut t_store = Store::with_general_capacity(TERMINAL_CAPACITY);
    t_store.add(ResourceType::Energy, 5000);
    room.structures.push(Structure {
        id: term_id,
        pos: Pos::new(24, 22).unwrap(),
        owner: Some(U1),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store: t_store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });

    let mineral_id = ObjId::from_u64(35);
    room.minerals.push(Mineral {
        id: mineral_id,
        pos: Pos::new(21, 23).unwrap(),
        mineral_type: ResourceType::Hydrogen,
        amount: 1000,
        density: 2,
        next_regeneration_time: None,
    });

    let shield_id = ObjId::from_u64(36);
    room.structures.push(Structure {
        id: shield_id,
        pos: Pos::new(26, 20).unwrap(),
        owner: Some(U1),
        hits: 5000,
        hits_max: 5000,
        store: Store::default(),
        off: false,
        data: StructureData::Rampart { is_public: false, next_decay_time: 200 },
    });
    room.effects.insert(
        shield_id,
        SmallVec::from_slice(&[Effect { id: EffectId::PWR_SHIELD, level: 1, end_time: 202 }]),
    );

    // Upgrader with 30 WORK + 50 Energy near RCL8 controller (normally capped at 15/tick, +10 with OperateController lvl1 = 25!)
    let upgrader_id = ObjId::from_u64(40);
    let mut up_body = vec![BodyPartType::Work; 25];
    up_body.push(BodyPartType::Carry);
    let mut upgrader = Creep::new(upgrader_id, "up", U1, Pos::new(20, 21).unwrap(), &up_body);
    upgrader.store.add(ResourceType::Energy, 50);
    upgrader.age_time = Some(1500);
    room.creeps.push(upgrader);

    // Hauler adjacent to Terminal to verify DisruptTerminal blocks withdraw with ERR_INVALID_TARGET (-7)
    let hauler_id = ObjId::from_u64(41);
    let mut hauler =
        Creep::new(hauler_id, "haul", U1, Pos::new(25, 22).unwrap(), &[BodyPartType::Carry]);
    hauler.age_time = Some(1500);
    room.creeps.push(hauler);

    let pc_id = ObjId::from_u64(500);
    let mut powers = BTreeMap::new();
    for p in [
        PowerId::OperateSpawn,
        PowerId::DisruptSpawn,
        PowerId::OperateStorage,
        PowerId::OperateObserver,
        PowerId::OperateController,
        PowerId::DisruptTerminal,
        PowerId::RegenMineral,
    ] {
        powers.insert(p, PowerState { level: 1, cooldown_time: 0 });
    }
    let mut pc_store = Store::with_general_capacity(1200);
    pc_store.add(ResourceType::Ops, 1000);
    room.power_creeps.push(PowerCreep {
        id: pc_id,
        name: "FullOp".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(22, 21).unwrap(),
        level: 10,
        hits: 11_000,
        hits_max: 11_000,
        age_time: 5000,
        store: pc_store,
        powers: powers.clone(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "FullOp".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 10,
            hits_max: 11_000,
            store_capacity: 1200,
            powers,
            spawn_cooldown_time: None,
            delete_time: None,
            room: Some(rname),
        },
    );
    world.insert_room(room);

    // Tick 200: apply OperateSpawn to Sp1 + observer beyond range fails (-9); Shield rampart does NOT decay!
    // Tick 201: Sp1 spawns 3-part creep (9 * 0.9 = 8.1 -> ceil 9 -> wait: 5 parts = 15 * 0.9 = 13.5 -> ceil 14!),
    //           PC applies DisruptSpawn to Sp2
    // Tick 202: Shield rampart endTime == 202 -> removed cleanly! PC applies OperateStorage to storage
    // Tick 203: PC applies OperateObserver to observer
    // Tick 204: Observer observes E25N0 (dist 25 > 10 -> Ok!), PC applies OperateController to ctrl
    // Tick 205: Upgrader upgrades RCL8 ctrl by 25 (15 + 10!), PC applies DisruptTerminal to terminal
    // Tick 206: Hauler tries withdraw from disrupted terminal -> ERR_INVALID_TARGET (-7)!, PC applies RegenMineral to mineral
    // Ticks 207..216: advance 10 ticks so RegenMineral period=10 triggers (+2 mineral -> 1002!)
    let mut ticks: Vec<TickBatch> = vec![
        (
            vec![
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::OperateSpawn,
                            target: Some(spawn1_id),
                        },
                    },
                ),
                (U1, Intent::ObserveRoom { actor: obs_id, target_room: far_room }),
            ],
            vec![],
        ),
        (
            vec![
                (
                    U1,
                    Intent::Spawn {
                        actor: spawn1_id,
                        action: SpawnAction::SpawnCreep {
                            name: "Fast".into(),
                            body: vec![
                                BodyPartType::Move,
                                BodyPartType::Move,
                                BodyPartType::Move,
                                BodyPartType::Move,
                                BodyPartType::Move,
                            ],
                            directions: None,
                            energy_structures: None,
                        },
                    },
                ),
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::DisruptSpawn,
                            target: Some(spawn2_id),
                        },
                    },
                ),
            ],
            vec![],
        ),
        (
            vec![(
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::UsePower {
                        power: PowerId::OperateStorage,
                        target: Some(storage_id),
                    },
                },
            )],
            vec![],
        ),
        (
            vec![(
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::UsePower {
                        power: PowerId::OperateObserver,
                        target: Some(obs_id),
                    },
                },
            )],
            vec![],
        ),
        (
            vec![
                (U1, Intent::ObserveRoom { actor: obs_id, target_room: far_room }),
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::OperateController,
                            target: Some(ctrl_id),
                        },
                    },
                ),
            ],
            vec![],
        ),
        (
            vec![
                (
                    U1,
                    Intent::Creep {
                        actor: upgrader_id,
                        action: CreepAction::UpgradeController(ctrl_id),
                    },
                ),
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::DisruptTerminal,
                            target: Some(term_id),
                        },
                    },
                ),
            ],
            vec![],
        ),
        (
            vec![
                (
                    U1,
                    Intent::Creep {
                        actor: hauler_id,
                        action: CreepAction::Withdraw {
                            target: term_id,
                            resource: ResourceType::Energy,
                            amount: Some(50),
                        },
                    },
                ),
                (
                    U1,
                    Intent::PowerCreep {
                        actor: pc_id,
                        action: PowerCreepAction::UsePower {
                            power: PowerId::RegenMineral,
                            target: Some(mineral_id),
                        },
                    },
                ),
            ],
            vec![],
        ),
    ];
    for _ in 0..10 {
        ticks.push((vec![], vec![]));
    }

    let after = assert_power_parity(&world, rname, &ticks);
    let r = after.rooms.get(&rname).unwrap();

    // 1. PWR_OPERATE_SPAWN: 5-part creep took 14 ticks (ceil(15 * 0.9)) instead of 15 -> born on tick 201+14=215
    assert!(r.creeps.iter().any(|c| c.name == "Fast" && !c.spawning));
    // 2. PWR_DISRUPT_SPAWN lvl 1 (duration 1 tick): Sp2 paused by 1 tick (217 -> 218)
    match &r.structure(spawn2_id).unwrap().data {
        StructureData::Spawn { spawning: Some(sp), .. } => assert_eq!(sp.spawn_time, 218),
        other => panic!("expected Sp2 still spawning under DisruptSpawn, got {other:?}"),
    }
    // 3. PWR_SHIELD: expired on tick 202 and removed without leaving a Ruin
    assert!(r.structure(shield_id).is_none());
    // 4. PWR_OPERATE_STORAGE: storage capacity expanded by +500_000 (lvl 1) -> 1_500_000
    assert_eq!(
        r.structure(storage_id).unwrap().store.capacity_for(ResourceType::Energy),
        Some(1_500_000)
    );
    // 5. PWR_OPERATE_CONTROLLER: upgrader spent 25 energy (15 + 10) on RCL8 controller!
    assert_eq!(r.creep(upgrader_id).unwrap().store.amount(ResourceType::Energy), 25);
    // 6. PWR_DISRUPT_TERMINAL: hauler withdrew 0 energy
    assert_eq!(r.creep(hauler_id).unwrap().store.amount(ResourceType::Energy), 0);
    // 7. PWR_REGEN_MINERAL: mineral regenerated +2 (lvl 1) -> 1002!
    assert_eq!(r.minerals[0].amount, 1002);
}

#[test]
fn operate_terminal_send_cross_room_safemode_and_flags() {
    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");

    let (mut room0, ctrl0_id, _) = rcl8_room_with_power_spawn(r0);
    let term0_id = ObjId::from_u64(11);
    let mut t0_store = Store::with_general_capacity(TERMINAL_CAPACITY);
    t0_store.add(ResourceType::Energy, 50_000);
    t0_store.add(ResourceType::Hydrogen, 1000);
    room0.structures.push(Structure {
        id: term0_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store: t0_store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    // Level 5 OperateTerminal -> factor 0.5 (half energy cost & half cooldown = 5!)
    room0.effects.insert(
        term0_id,
        SmallVec::from_slice(&[Effect {
            id: EffectId::PWR_OPERATE_TERMINAL,
            level: 5,
            end_time: 200,
        }]),
    );
    world.insert_room(room0);

    let (mut room1, ctrl1_id, _) = rcl8_room_with_power_spawn(r1);
    if let StructureData::Controller { ref mut safe_mode, .. } =
        room1.structure_mut(ctrl1_id).unwrap().data
    {
        *safe_mode = Some(500);
    }
    let term1_id = ObjId::from_u64(21);
    room1.structures.push(Structure {
        id: term1_id,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store: Store::with_general_capacity(TERMINAL_CAPACITY),
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    world.insert_room(room1);

    let mut room_intents: BTreeMap<RoomName, Vec<(UserId, Intent)>> = BTreeMap::new();
    room_intents.insert(
        r0,
        vec![
            (
                U1,
                Intent::Controller { actor: ctrl0_id, action: ControllerAction::ActivateSafeMode },
            ),
            (
                U1,
                Intent::TerminalSend {
                    actor: term0_id,
                    resource: ResourceType::Hydrogen,
                    amount: 1000,
                    target_room: r1,
                    description: None,
                },
            ),
        ],
    );
    let globals_t0 = vec![
        (
            U1,
            GlobalIntent::Flag(FlagAction::Create {
                room: r0,
                pos: Pos::new(12, 12).unwrap(),
                name: Some("Flag1".into()),
                color: Color::Red,
                secondary_color: Color::White,
            }),
        ),
        (
            U1,
            GlobalIntent::Flag(FlagAction::Create {
                room: r0,
                pos: Pos::new(13, 13).unwrap(),
                name: Some("Flag1".into()),
                color: Color::Blue,
                secondary_color: Color::Blue,
            }),
        ),
    ];

    let rep0 = world.step_with_global(&room_intents, &globals_t0);
    // Cross-room SafeMode exclusivity -> Busy (-4), TerminalSend -> Ok
    assert_eq!(rep0.codes[&r0], vec![ErrorCode::Busy, ErrorCode::Ok]);
    // Duplicate flag name -> NameExists (-3)
    assert_eq!(rep0.global_codes, vec![ErrorCode::Ok, ErrorCode::NameExists]);

    // Verify PWR_OPERATE_TERMINAL lvl 5 (0.5x) reduced both energy cost and cooldown!
    let base_cost = terminal_energy_cost(1000, r0.distance_to(r1));
    let expected_cost = (f64::from(base_cost) * 0.5).ceil() as u32;
    let t0 = world.rooms[&r0].structure(term0_id).unwrap();
    assert_eq!(t0.store.amount(ResourceType::Energy), 50_000 - expected_cost);
    assert_eq!(
        t0.data,
        StructureData::Terminal {
            cooldown_time: 100 + (f64::from(TERMINAL_COOLDOWN) * 0.5).round() as u32
        }
    );
    assert_eq!(
        world.rooms[&r1].structure(term1_id).unwrap().store.amount(ResourceType::Hydrogen),
        1000
    );

    // Tick 101: move Flag1 to r1 and change color, then tick 102 remove it
    let rep1 = world.step_with_global(
        &BTreeMap::new(),
        &[
            (
                U1,
                GlobalIntent::Flag(FlagAction::SetPosition {
                    name: "Flag1".into(),
                    room: r1,
                    pos: Pos::new(30, 30).unwrap(),
                }),
            ),
            (
                U1,
                GlobalIntent::Flag(FlagAction::SetColor {
                    name: "Flag1".into(),
                    color: Color::Green,
                    secondary_color: Color::Yellow,
                }),
            ),
        ],
    );
    assert_eq!(rep1.global_codes, vec![ErrorCode::Ok, ErrorCode::Ok]);
    let flag = &world.flags[&(U1, "Flag1".into())];
    assert_eq!(flag.room, r1);
    assert_eq!(flag.pos, Pos::new(30, 30).unwrap());
    assert_eq!((flag.color, flag.secondary_color), (Color::Green, Color::Yellow));

    let rep2 = world.step_with_global(
        &BTreeMap::new(),
        &[(U1, GlobalIntent::Flag(FlagAction::Remove { name: "Flag1".into() }))],
    );
    assert_eq!(rep2.global_codes, vec![ErrorCode::Ok]);
    assert!(world.flags.is_empty());
}

#[test]
fn diff_power_creep_combat_swap_road_and_dedup() {
    let rname: RoomName = "E0N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(U1, "alice");
    world.register_user(U2, "bob");

    let (mut room, _ctrl_id, _ps_id) = rcl8_room_with_power_spawn(rname);
    let pc_id = ObjId::from_u64(500);
    let pc_pos = Pos::new(30, 30).unwrap();
    room.power_creeps.push(overtick_types::PowerCreep {
        id: pc_id,
        name: "Op".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: pc_pos,
        level: 2,
        hits: 3000,
        hits_max: 3000,
        age_time: 5000,
        store: Store::with_general_capacity(300),
        powers: BTreeMap::new(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        overtick_types::PowerCreepAccount {
            id: pc_id,
            name: "Op".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 2,
            hits_max: 3000,
            store_capacity: 300,
            powers: BTreeMap::new(),
            room: Some(rname),
            spawn_cooldown_time: None,
            delete_time: None,
        },
    );

    // Road at (31, 30) where a friendly creep stands (will swap with PowerCreep).
    let road_id = ObjId::from_u64(501);
    room.structures.push(Structure {
        id: road_id,
        pos: Pos::new(31, 30).unwrap(),
        owner: None,
        hits: overtick_types::constants::ROAD_HITS,
        hits_max: overtick_types::constants::ROAD_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::Road { next_decay_time: 1000 },
    });

    // Friendly creep adjacent to PC: transfers energy, heals PC, and swaps tiles with PC.
    let helper_id = ObjId::from_u64(502);
    let mut helper = Creep::new(
        helper_id,
        "Helper",
        U1,
        Pos::new(31, 30).unwrap(),
        &[BodyPartType::Carry, BodyPartType::Heal, BodyPartType::Move],
    );
    helper.store.add(ResourceType::Energy, 25);
    room.creeps.push(helper);

    // Friendly tower heals PC.
    let tower_id = ObjId::from_u64(503);
    let mut tower_store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    tower_store.add(ResourceType::Energy, 500);
    room.structures.push(Structure {
        id: tower_id,
        pos: Pos::new(30, 34).unwrap(),
        owner: Some(U1),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store: tower_store,
        off: false,
        data: StructureData::Tower,
    });

    // Enemy attacker adjacent to PC: melee attack + rangedMassAttack.
    let enemy_id = ObjId::from_u64(504);
    let enemy = Creep::new(
        enemy_id,
        "Raider",
        U2,
        Pos::new(29, 30).unwrap(),
        &[
            BodyPartType::Attack,
            BodyPartType::Attack,
            BodyPartType::RangedAttack,
            BodyPartType::Move,
        ],
    );
    room.creeps.push(enemy);
    world.insert_room(room);

    let ticks = vec![(
        vec![
            // Duplicate Move on PC: only last (Right -> (31,30)) executes, swapping with Helper!
            (
                U1,
                Intent::PowerCreep { actor: pc_id, action: PowerCreepAction::Move(Direction::Top) },
            ),
            (
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::Move(Direction::Right),
                },
            ),
            (U1, Intent::Creep { actor: helper_id, action: CreepAction::Move(Direction::Left) }),
            (
                U1,
                Intent::Creep {
                    actor: helper_id,
                    action: CreepAction::Transfer {
                        target: pc_id,
                        resource: ResourceType::Energy,
                        amount: Some(20),
                    },
                },
            ),
            (U1, Intent::Creep { actor: helper_id, action: CreepAction::Heal(pc_id) }),
            (U1, Intent::Tower { actor: tower_id, action: TowerAction::Heal(pc_id) }),
            (U2, Intent::Creep { actor: enemy_id, action: CreepAction::Attack(pc_id) }),
            (U2, Intent::Creep { actor: enemy_id, action: CreepAction::RangedMassAttack }),
        ],
        vec![],
    )];

    let after = assert_power_parity(&world, rname, &ticks);
    let r = &after.rooms[&rname];
    let pc = r.power_creep(pc_id).unwrap();
    // Swapped to (31, 30), received 20 energy, took 60+10=70 damage and healed 12+400 (clamped to 3000)
    assert_eq!(pc.pos, Pos::new(31, 30).unwrap());
    assert_eq!(r.creep(helper_id).unwrap().pos, Pos::new(30, 30).unwrap());
    assert_eq!(pc.store.amount(ResourceType::Energy), 20);
    assert_eq!(pc.hits, 3000);
    // Road wore down by ROAD_WEAROUT_POWER_CREEP (100)
    assert_eq!(r.structure(road_id).unwrap().data, StructureData::Road { next_decay_time: 900 });
}

#[test]
fn structure_dedup_terminal_clamp_and_nuke_power_creep() {
    let r0: RoomName = "E0N0".parse().unwrap();
    let r1: RoomName = "E1N0".parse().unwrap();
    let mut world = World::new(300);
    world.register_user(U1, "alice");

    let (mut room0, _ctrl0, ps0) = rcl8_room_with_power_spawn(r0);
    // PowerSpawn with enough resources for 2 processes, but duplicate ProcessPower must run once!
    if let Some(ps) = room0.structure_mut(ps0) {
        ps.store.add(ResourceType::Energy, 200);
        ps.store.add(ResourceType::Power, 10);
    }
    let obs0 = ObjId::from_u64(601);
    room0.structures.push(Structure {
        id: obs0,
        pos: Pos::new(12, 10).unwrap(),
        owner: Some(U1),
        hits: 500,
        hits_max: 500,
        store: Store::default(),
        off: false,
        data: StructureData::Observer,
    });
    let term0 = ObjId::from_u64(602);
    let mut t0_store = Store::with_general_capacity(TERMINAL_CAPACITY);
    t0_store.add(ResourceType::Energy, 50_000);
    t0_store.add(ResourceType::Hydrogen, 5000);
    room0.structures.push(Structure {
        id: term0,
        pos: Pos::new(14, 10).unwrap(),
        owner: Some(U1),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store: t0_store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    // PowerCreep in room0 + incoming Nuke landing on tick 301 -> killed with NO tombstone!
    let pc_id = ObjId::from_u64(603);
    let mut pc_store = Store::with_general_capacity(200);
    pc_store.add(ResourceType::Ops, 50);
    room0.power_creeps.push(overtick_types::PowerCreep {
        id: pc_id,
        name: "NukedOp".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(20, 20).unwrap(),
        level: 1,
        hits: 2000,
        hits_max: 2000,
        age_time: 5000,
        store: pc_store,
        powers: BTreeMap::new(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        overtick_types::PowerCreepAccount {
            id: pc_id,
            name: "NukedOp".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 1,
            hits_max: 2000,
            store_capacity: 200,
            powers: BTreeMap::new(),
            room: Some(r0),
            spawn_cooldown_time: None,
            delete_time: None,
        },
    );
    room0.nukes.push(overtick_types::Nuke {
        id: ObjId::from_u64(604),
        pos: Pos::new(25, 25).unwrap(),
        launch_room: r1,
        land_time: 301,
    });
    world.insert_room(room0);

    // Room1 terminal only has 400 free space -> 1000 Hydrogen send must clamp to 400!
    let (mut room1, ..) = rcl8_room_with_power_spawn(r1);
    let term1 = ObjId::from_u64(605);
    let mut t1_store = Store::with_general_capacity(TERMINAL_CAPACITY);
    t1_store.add(ResourceType::Energy, TERMINAL_CAPACITY - 400);
    room1.structures.push(Structure {
        id: term1,
        pos: Pos::new(10, 10).unwrap(),
        owner: Some(U1),
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store: t1_store,
        off: false,
        data: StructureData::Terminal { cooldown_time: 0 },
    });
    world.insert_room(room1);

    let r2: RoomName = "E2N0".parse().unwrap();
    let mut intents = BTreeMap::new();
    intents.insert(
        r0,
        vec![
            (U1, Intent::ProcessPower { actor: ps0 }),
            (U1, Intent::ProcessPower { actor: ps0 }),
            (U1, Intent::ObserveRoom { actor: obs0, target_room: r1 }),
            (U1, Intent::ObserveRoom { actor: obs0, target_room: r2 }),
            (
                U1,
                Intent::TerminalSend {
                    actor: term0,
                    resource: ResourceType::Hydrogen,
                    amount: 1000,
                    target_room: r1,
                    description: None,
                },
            ),
            (
                U1,
                Intent::TerminalSend {
                    actor: term0,
                    resource: ResourceType::Hydrogen,
                    amount: 1000,
                    target_room: r1,
                    description: None,
                },
            ),
        ],
    );

    world.step(&intents);

    // PowerSpawn processed exactly once (1 power, 50 energy)
    assert_eq!(world.users[&U1].power, 1);
    // Observer only sees the LAST room (r2), not r1
    assert_eq!(world.observed_rooms[&U1].iter().copied().collect::<Vec<_>>(), vec![r2]);
    // TerminalSend clamped to 400 free space and ran once
    assert_eq!(
        world.rooms[&r1].structure(term1).unwrap().store.amount(ResourceType::Hydrogen),
        400
    );
    // PowerCreep killed by nuke with NO tombstone and placed on spawn cooldown
    assert!(world.rooms[&r0].power_creeps.is_empty());
    assert!(world.rooms[&r0].tombstones.is_empty());
    assert!(world.power_creeps[&pc_id].room.is_none());
    assert!(world.power_creeps[&pc_id].spawn_cooldown_time.is_some());
}

#[test]
fn phase4_pc_upgrade_no_zero_pollution_and_cross_room_claim_and_safemode() {
    use overtick_types::{ControllerAction, CreepAction, ErrorCode};

    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.users.get_mut(&U1).unwrap().power = 1_000_000;
    // GCL 1 -> 1 room claim slot total
    let pc_id = ObjId::from_u64(500);
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "op1".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 0,
            hits_max: 1000,
            store_capacity: 100,
            powers: BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );

    // Attempt to upgrade OperateController (requires PC level 20) while PC is level 0 -> must reject cleanly
    let rep = world.step_with_global(
        &BTreeMap::new(),
        &[(
            U1,
            GlobalIntent::PowerCreep(PowerCreepGlobalAction::Upgrade {
                id: pc_id,
                power: PowerId::OperateController,
            }),
        )],
    );
    assert_eq!(rep.global_codes, vec![ErrorCode::Full]);
    assert!(
        !world.power_creeps[&pc_id].powers.contains_key(&PowerId::OperateController),
        "rejected upgrade must not leave level-0 entry in powers"
    );

    // Cross-room GCL claim cap: 2 unowned rooms claimed on same tick with 1 GCL slot -> only 1 succeeds
    let r1: RoomName = "E0N0".parse().unwrap();
    let r2: RoomName = "E1N0".parse().unwrap();
    let mut room1 = RoomState::empty(r1, Terrain::plain());
    let mut room2 = RoomState::empty(r2, Terrain::plain());
    let c1 = ObjId::from_u64(1);
    let c2 = ObjId::from_u64(2);
    for (rm, cid, crid) in
        [(&mut room1, c1, ObjId::from_u64(11)), (&mut room2, c2, ObjId::from_u64(12))]
    {
        rm.structures.push(Structure {
            id: cid,
            pos: Pos::new(10, 10).unwrap(),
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
        rm.creeps.push(Creep::new(
            crid,
            format!("cl_{}", crid.raw()),
            U1,
            Pos::new(11, 10).unwrap(),
            &[BodyPartType::Claim, BodyPartType::Move],
        ));
    }
    world.insert_room(room1);
    world.insert_room(room2);

    let mut intents = BTreeMap::new();
    intents.insert(
        r1,
        vec![(
            U1,
            Intent::Creep { actor: ObjId::from_u64(11), action: CreepAction::ClaimController(c1) },
        )],
    );
    intents.insert(
        r2,
        vec![(
            U1,
            Intent::Creep { actor: ObjId::from_u64(12), action: CreepAction::ClaimController(c2) },
        )],
    );
    let rep_claim = world.step(&intents);
    assert_eq!(rep_claim.codes.get(&r1), Some(&vec![ErrorCode::Ok]));
    assert_eq!(rep_claim.codes.get(&r2), Some(&vec![ErrorCode::GclNotEnough]));
    let owned = [r1, r2]
        .iter()
        .filter(|r| world.rooms[r].controller().and_then(|c| c.owner) == Some(U1))
        .count();
    assert_eq!(owned, 1, "only 1 room may be claimed at GCL 1");

    // Cross-room activateSafeMode last-call-wins: give U1 both rooms with safeModeAvailable=1
    world.users.get_mut(&U1).unwrap().gcl = 10_000_000;
    for r in [r1, r2] {
        let ctrl = world
            .rooms
            .get_mut(&r)
            .unwrap()
            .structures
            .iter_mut()
            .find(|s| s.structure_type() == StructureType::Controller)
            .unwrap();
        ctrl.owner = Some(U1);
        if let StructureData::Controller {
            ref mut level,
            ref mut safe_mode_available,
            ref mut downgrade_time,
            ..
        } = ctrl.data
        {
            *level = 2;
            *safe_mode_available = 1;
            *downgrade_time = Some(20_000);
        }
    }
    let mut sm_intents = BTreeMap::new();
    sm_intents.insert(
        r1,
        vec![(U1, Intent::Controller { actor: c1, action: ControllerAction::ActivateSafeMode })],
    );
    sm_intents.insert(
        r2,
        vec![(U1, Intent::Controller { actor: c2, action: ControllerAction::ActivateSafeMode })],
    );
    let rep_sm = world.step(&sm_intents);
    assert_eq!(rep_sm.codes.get(&r1), Some(&vec![ErrorCode::Ok]));
    assert_eq!(rep_sm.codes.get(&r2), Some(&vec![ErrorCode::Ok]));
    let active_sm: Vec<RoomName> = [r1, r2]
        .into_iter()
        .filter(|r| world.rooms[r].safe_mode_owner(world.time) == Some(U1))
        .collect();
    assert_eq!(active_sm, vec![r2], "only the last room's activateSafeMode must activate");
}

#[test]
fn diff_dying_power_creep_on_exit_tile_leaves_tombstone_in_source_room() {
    let rname: RoomName = "E0N0".parse().unwrap();
    let west: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(U1, "alice");
    let (mut room, _ctrl_id, _ps_id) = rcl8_room_with_power_spawn(rname);
    let pc_id = ObjId::from_u64(500);
    room.power_creeps.push(PowerCreep {
        id: pc_id,
        name: "Op".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(1, 25).unwrap(),
        level: 1,
        hits: 1000,
        hits_max: 1000,
        age_time: 201,
        store: Store::with_general_capacity(100),
        powers: BTreeMap::new(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "Op".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 1,
            hits_max: 1000,
            store_capacity: 100,
            powers: BTreeMap::new(),
            room: Some(rname),
            spawn_cooldown_time: None,
            delete_time: None,
        },
    );
    world.rooms.insert(rname, room.into());
    world.rooms.insert(west, RoomState::empty(west, Terrain::plain()).into());

    let after = assert_power_parity(
        &world,
        rname,
        &[(
            vec![(
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::Move(Direction::Left),
                },
            )],
            vec![],
        )],
    );
    let tomb = after.rooms[&rname].tombstones.iter().find(|t| t.creep_id == pc_id).unwrap();
    assert_eq!(tomb.pos, Pos::new(0, 25).unwrap());
    assert!(after.rooms[&west].tombstones.is_empty());
}

#[test]
fn diff_power_creep_suicide_while_exiting_leaves_tombstone_on_source_edge() {
    let rname: RoomName = "E0N0".parse().unwrap();
    let west: RoomName = "W0N0".parse().unwrap();
    let mut world = World::new(200);
    world.register_user(U1, "alice");
    let (mut room, _ctrl_id, _ps_id) = rcl8_room_with_power_spawn(rname);
    let pc_id = ObjId::from_u64(500);
    let mut store = Store::with_general_capacity(100);
    store.add(ResourceType::Ops, 40);
    room.power_creeps.push(PowerCreep {
        id: pc_id,
        name: "Op".into(),
        owner: U1,
        class: PowerClass::Operator,
        pos: Pos::new(1, 25).unwrap(),
        level: 1,
        hits: 1000,
        hits_max: 1000,
        age_time: 5000,
        store,
        powers: BTreeMap::new(),
        say: None,
    });
    world.power_creeps.insert(
        pc_id,
        PowerCreepAccount {
            id: pc_id,
            name: "Op".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 1,
            hits_max: 1000,
            store_capacity: 100,
            powers: BTreeMap::new(),
            room: Some(rname),
            spawn_cooldown_time: None,
            delete_time: None,
        },
    );
    world.rooms.insert(rname, room.into());
    world.rooms.insert(west, RoomState::empty(west, Terrain::plain()).into());

    let after = assert_power_parity(
        &world,
        rname,
        &[(
            vec![(
                U1,
                Intent::PowerCreep {
                    actor: pc_id,
                    action: PowerCreepAction::Move(Direction::Left),
                },
            )],
            vec![(U1, GlobalIntent::PowerCreep(PowerCreepGlobalAction::Suicide(pc_id)))],
        )],
    );
    let tomb = after.rooms[&rname].tombstones.iter().find(|t| t.creep_id == pc_id).unwrap();
    assert_eq!(tomb.pos, Pos::new(0, 25).unwrap());
    assert_eq!(tomb.store.amount(ResourceType::Ops), 40);
    assert!(after.rooms[&west].tombstones.is_empty());
}

#[test]
fn diff_power_creep_names_truncate_to_50_utf16_units() {
    let rname: RoomName = "E0N0".parse().unwrap();
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.users.get_mut(&U1).unwrap().power = 1_000_000;
    let (room, _ctrl, _ps) = rcl8_room_with_power_spawn(rname);
    world.rooms.insert(rname, room.into());
    let pc0 = ObjId::from_u64(500);
    world.power_creeps.insert(
        pc0,
        PowerCreepAccount {
            id: pc0,
            name: "Op0".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 0,
            hits_max: 1000,
            store_capacity: 100,
            powers: BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: None,
            room: None,
        },
    );
    // 26 astral-plane chars = 52 UTF-16 units: official `substring(0, 50)` keeps 25.
    assert_power_parity(
        &world,
        rname,
        &[(
            vec![],
            vec![
                (
                    U1,
                    GlobalIntent::PowerCreep(PowerCreepGlobalAction::Create {
                        name: "\u{1F600}".repeat(26).into(),
                        class: PowerClass::Operator,
                    }),
                ),
                (
                    U1,
                    GlobalIntent::PowerCreep(PowerCreepGlobalAction::Rename {
                        id: pc0,
                        name: "\u{1F680}".repeat(26).into(),
                    }),
                ),
            ],
        )],
    );
}

#[test]
fn deleting_power_creep_drops_gpl_like_backend_cronjob() {
    let mut world = World::new(100);
    world.register_user(U1, "alice");
    world.users.get_mut(&U1).unwrap().power = 4500;
    let pc = ObjId::from_u64(500);
    world.power_creeps.insert(
        pc,
        PowerCreepAccount {
            id: pc,
            name: "Op0".into(),
            owner: U1,
            class: PowerClass::Operator,
            level: 1,
            hits_max: 2000,
            store_capacity: 200,
            powers: BTreeMap::new(),
            spawn_cooldown_time: Some(0),
            delete_time: Some(100),
            room: None,
        },
    );
    world.step_with_global(&BTreeMap::new(), &[]);
    assert!(world.power_creeps.is_empty());
    // Backend `deletePowerCreeps`: change = round(4500 - 1000 - 500 * 3000 / 5000) = 3200.
    assert_eq!(world.users[&U1].power, 1300);
}
