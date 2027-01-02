//! Shared oracle harness: exports overtick rooms and intents to the official engine
//! (`oracle/step.cjs` for one room, `oracle/world_step.cjs` for several rooms and the market)
//! and compares codes, events and full object state.
#![allow(dead_code, unused_imports)]

pub(crate) mod action_log;

pub(crate) use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

pub(crate) use overtick_engine::{
    Room, RoomState, World, processor::process_room, rampart_hits_goal, ruin_hits_max,
    stronghold_population, stronghold_template_for_level,
};
pub(crate) use overtick_types::{
    BodyPartType, ConstructionSite, ControllerAction, Creep, CreepAction, Deposit,
    DestroyedObjectType, Direction, DroppedResource, Effect, EffectId, ErrorCode, EventKind,
    FlagAction, GlobalIntent, Intent, KEEPER_REUSE_PATH, LabAction, MarketAction, MarketOrder,
    Mineral, NPC_REUSE_PATH, Nuke, ObjId, OrderType, Pos, PowerClass, PowerCreep,
    PowerCreepAccount, PowerCreepAction, PowerCreepGlobalAction, PowerId, PowerState, Reservation,
    ResourceType, RoomAction, RoomEvent, RoomName, Ruin, Source, SpawnAction, Store, Structure,
    StructureData, StructureType, Terrain, TileTerrain, Tombstone, TowerAction, UserId,
    constants::{
        CONTAINER_CAPACITY, CONTAINER_HITS, EXTRACTOR_HITS, FACTORY_CAPACITY, FACTORY_HITS,
        LAB_ENERGY_CAPACITY, LAB_HITS, LAB_MINERAL_CAPACITY, LINK_CAPACITY, LINK_HITS,
        NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, NUKER_HITS, OBSERVER_HITS, POWER_BANK_HITS,
        POWER_SPAWN_ENERGY_CAPACITY, POWER_SPAWN_HITS, POWER_SPAWN_POWER_CAPACITY,
        SPAWN_ENERGY_CAPACITY, SPAWN_HITS, STORAGE_CAPACITY, STORAGE_HITS, TERMINAL_NODE_HITS,
        TOWER_CAPACITY, TOWER_HITS,
    },
};
pub(crate) use simd_json::{OwnedValue as Value, json, owned::Object as Map, prelude::*};
pub(crate) use smallvec::SmallVec;

pub(crate) const U1: UserId = UserId(10);
pub(crate) const U2: UserId = UserId(20);
const PLAYER_GCL: u64 = 1_000_000;

pub(crate) fn uid_str(u: UserId) -> String {
    if u == UserId::INVADER {
        "2".to_owned()
    } else if u == UserId::SOURCE_KEEPER {
        "3".to_owned()
    } else {
        format!("u{}", u.0)
    }
}

pub(crate) fn oracle_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/step.cjs")
}

pub(crate) fn canonical_json(v: &Value) -> String {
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

pub(crate) fn store_to_json(store: &Store) -> Value {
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

pub(crate) fn effects_to_json(effects: &[Effect]) -> Value {
    effects
        .iter()
        .map(|e| {
            // Natural effects (`EFFECT_*` >= 1000) carry no `power` key; power effects carry both.
            if e.id.0 >= 1000 {
                json!({ "effect": e.id.0, "level": e.level, "endTime": e.end_time })
            } else {
                json!({ "effect": e.id.0, "power": e.id.0, "level": e.level, "endTime": e.end_time })
            }
        })
        .collect::<Vec<_>>()
        .into()
}

pub(crate) fn powers_to_json(powers: &BTreeMap<PowerId, PowerState>) -> Value {
    let mut map = Map::new();
    for (&pid, st) in powers {
        map.insert(
            pid.as_u16().to_string(),
            json!({ "level": st.level, "cooldownTime": st.cooldown_time }),
        );
    }
    Value::from(map)
}

fn collapse_end(room: &RoomState, id: ObjId) -> Option<u32> {
    room.effects.get(&id)?.iter().find(|e| e.id == EffectId::COLLAPSE_TIMER).map(|e| e.end_time)
}

/// The room's stronghold core: its id, level and official `strongholdId`.
fn stronghold_core(room: &RoomState) -> Option<(ObjId, u8, ObjId)> {
    room.structures.iter().find_map(|s| match s.data {
        StructureData::InvaderCore { level, stronghold_id, .. } => {
            Some((s.id, level, stronghold_id.unwrap_or(s.id)))
        }
        _ => None,
    })
}

/// [`room_to_oracle_objects`] with what only a running room has: its NPC creeps' `memory_move`.
pub(crate) fn live_room_objects(room: &Room) -> Vec<Value> {
    let mut objs = room_to_oracle_objects(room);
    for (id, mem) in &room.npc_move {
        let id = id.to_string();
        if let Some(o) = objs.iter_mut().find(|o| o.get_str("_id") == Some(id.as_str())) {
            o.insert("memory_move", memory_move_to_json(mem)).unwrap();
        }
    }
    objs
}

pub(crate) fn room_to_oracle_objects(room: &RoomState) -> Vec<Value> {
    let room_name = room.name.to_string();
    let mut objs = Vec::new();
    let stronghold_id = stronghold_core(room).map(|(_, _, sid)| sid.to_string());

    for s in &room.sources {
        let mut obj = json!({
            "_id": s.id.to_string(),
            "type": "source",
            "room": room_name,
            "x": s.pos.x(),
            "y": s.pos.y(),
            "energy": s.energy,
            "energyCapacity": s.energy_capacity,
        });
        if let Some(regen) = s.next_regeneration_time {
            obj.insert("nextRegenerationTime", regen).unwrap();
        }
        if s.invader_harvested > 0 {
            obj.insert("invaderHarvested", s.invader_harvested).unwrap();
        }
        if let Some(effects) = room.effects.get(&s.id) {
            obj.insert("effects", effects_to_json(effects)).unwrap();
        }
        objs.push(obj);
    }

    for m in &room.minerals {
        let mut obj = json!({
            "_id": m.id.to_string(),
            "type": "mineral",
            "room": room_name,
            "x": m.pos.x(),
            "y": m.pos.y(),
            "mineralType": simd_json::serde::to_owned_value(m.mineral_type).unwrap(),
            "mineralAmount": m.amount,
            "density": m.density,
        });
        if let Some(regen) = m.next_regeneration_time {
            obj.insert("nextRegenerationTime", regen).unwrap();
        }
        if let Some(effects) = room.effects.get(&m.id) {
            obj.insert("effects", effects_to_json(effects)).unwrap();
        }
        objs.push(obj);
    }

    for d in &room.deposits {
        let mut obj = json!({
            "_id": d.id.to_string(),
            "type": "deposit",
            "room": room_name,
            "x": d.pos.x(),
            "y": d.pos.y(),
            "depositType": simd_json::serde::to_owned_value(d.deposit_type).unwrap(),
            "harvested": d.harvested,
        });
        if d.cooldown_time > 0 {
            obj.insert("cooldownTime", d.cooldown_time).unwrap();
        }
        if d.decay_time > 0 {
            obj.insert("decayTime", d.decay_time).unwrap();
        }
        objs.push(obj);
    }

    for st in &room.structures {
        let mut obj = json!({
            "_id": st.id.to_string(),
            "type": st.structure_type().screeps_name(),
            "room": room_name,
            "x": st.pos.x(),
            "y": st.pos.y(),
            "hits": st.hits,
            "hitsMax": st.hits_max,
            "off": st.off,
        });
        if matches!(
            st.data,
            StructureData::KeeperLair { .. }
                | StructureData::Portal { .. }
                | StructureData::Controller { .. }
        ) || st.is_neutral_fixture()
        {
            // These have no hits officially, not zero of them.
            obj.remove("hits").unwrap();
            obj.remove("hitsMax").unwrap();
        }
        if let Some(owner) = st.owner {
            obj.insert("user", uid_str(owner)).unwrap();
        }
        match &st.data {
            StructureData::Spawn { name, spawning } => {
                obj.insert("name", name.as_str()).unwrap();
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacityResource", json!({ "energy": SPAWN_ENERGY_CAPACITY }))
                    .unwrap();
                if let Some(sp) = spawning {
                    let mut sp_val = json!({
                        "name": sp.name,
                        "needTime": sp.need_time,
                        "spawnTime": sp.spawn_time,
                    });
                    if !sp.directions.is_empty() {
                        sp_val
                            .insert(
                                "directions",
                                sp.directions.iter().map(|d| d.as_u8()).collect::<Vec<_>>(),
                            )
                            .unwrap();
                    }
                    obj.insert("spawning", sp_val).unwrap();
                }
            }
            StructureData::Extension => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                let cap = match st.store.capacity_mode() {
                    overtick_types::StoreCapacity::PerResource(caps) => caps
                        .iter()
                        .find(|&&(r, _)| r == ResourceType::Energy)
                        .map_or(50, |&(_, c)| c),
                    _ => st.store.capacity_for(ResourceType::Energy).unwrap_or(0),
                };
                obj.insert("storeCapacityResource", json!({ "energy": cap })).unwrap();
            }
            StructureData::Road { next_decay_time } => {
                obj.insert("nextDecayTime", *next_decay_time).unwrap();
            }
            StructureData::TerminalNode { active } => {
                obj.insert("active", *active).unwrap();
            }
            StructureData::Container { next_decay_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                let cap = match st.store.capacity_mode() {
                    overtick_types::StoreCapacity::General(c) => *c,
                    _ => CONTAINER_CAPACITY,
                };
                obj.insert("storeCapacity", cap).unwrap();
                obj.insert("nextDecayTime", *next_decay_time).unwrap();
            }
            StructureData::Storage => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                let cap = match st.store.capacity_mode() {
                    overtick_types::StoreCapacity::General(c) => *c,
                    _ => STORAGE_CAPACITY,
                };
                obj.insert("storeCapacity", cap).unwrap();
            }
            StructureData::Terminal { cooldown_time } => {
                obj.insert("cooldownTime", *cooldown_time).unwrap();
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert(
                    "storeCapacity",
                    st.store.capacity_for(ResourceType::Energy).unwrap_or(0),
                )
                .unwrap();
            }
            StructureData::Tower => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacityResource", json!({ "energy": TOWER_CAPACITY })).unwrap();
            }
            StructureData::Link { cooldown } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("storeCapacityResource", json!({ "energy": LINK_CAPACITY })).unwrap();
                obj.insert("cooldown", *cooldown).unwrap();
            }
            StructureData::Extractor { cooldown } => {
                obj.insert("cooldown", *cooldown).unwrap();
            }
            StructureData::Lab { cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                let mut cap_res = Map::new();
                cap_res.insert("energy".to_owned(), json!(LAB_ENERGY_CAPACITY));
                let mineral = st.store.iter().find(|&(r, a)| r != ResourceType::Energy && a > 0);
                if let Some((m, _)) = mineral {
                    let key =
                        simd_json::serde::to_owned_value(m).unwrap().as_str().unwrap().to_owned();
                    cap_res.insert(key, json!(LAB_MINERAL_CAPACITY));
                } else {
                    obj.insert("storeCapacity", LAB_ENERGY_CAPACITY + LAB_MINERAL_CAPACITY)
                        .unwrap();
                }
                obj.insert("storeCapacityResource", Value::from(cap_res)).unwrap();
                obj.insert("cooldownTime", *cooldown_time).unwrap();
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
            StructureData::Nuker { cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert(
                    "storeCapacityResource",
                    json!({
                        "energy": NUKER_ENERGY_CAPACITY,
                        "G": NUKER_GHODIUM_CAPACITY,
                    }),
                )
                .unwrap();
                obj.insert("cooldownTime", *cooldown_time).unwrap();
            }
            StructureData::Factory { level, cooldown_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert(
                    "storeCapacity",
                    st.store.capacity_for(ResourceType::Energy).unwrap_or(0),
                )
                .unwrap();
                // A factory gets a level only when first operated (`creeps/build.js`).
                if *level > 0 {
                    obj.insert("level", *level).unwrap();
                }
                obj.insert("cooldownTime", *cooldown_time).unwrap();
            }
            StructureData::KeeperLair { next_spawn_time: Some(t) } => {
                obj.insert("nextSpawnTime", *t).unwrap();
            }
            StructureData::PowerBank { decay_time } => {
                obj.insert("store", store_to_json(&st.store)).unwrap();
                obj.insert("decayTime", *decay_time).unwrap();
            }
            StructureData::ConstructedWall { decay_time, newbie_wall } => {
                if let Some(dt) = decay_time {
                    obj.insert("decayTime", *dt).unwrap();
                }
                if *newbie_wall {
                    obj.insert("newbieWall", true).unwrap();
                }
            }
            StructureData::Portal { destination_room, destination_pos, decay_time, .. } => {
                obj.insert(
                    "destination",
                    json!({
                        "room": destination_room.to_string(),
                        "x": destination_pos.x(),
                        "y": destination_pos.y(),
                    }),
                )
                .unwrap();
                if let Some(dt) = decay_time {
                    obj.insert("decayTime", *dt).unwrap();
                }
            }
            StructureData::Rampart { is_public, next_decay_time } => {
                obj.insert("isPublic", *is_public).unwrap();
                obj.insert("nextDecayTime", *next_decay_time).unwrap();
            }
            StructureData::InvaderCore {
                level,
                deploy_time,
                template_name,
                deposit_type,
                spawning,
                stronghold_id,
                next_expand_time,
            } => {
                obj.insert("level", *level).unwrap();
                obj.insert("strongholdId", stronghold_id.unwrap_or(st.id).to_string()).unwrap();
                if let Some(t) = template_name {
                    // Official templates name their core's behaviour after themselves.
                    obj.insert("templateName", t.as_str()).unwrap();
                    obj.insert("strongholdBehavior", t.as_str()).unwrap();
                }
                if let Some(t) = deploy_time {
                    obj.insert("deployTime", *t).unwrap();
                }
                // Official rolls a population on the first tick after deploying; overtick's is
                // seeded by the core (docs/DIVERGENCES.md), so hand that one over.
                let population: Vec<Value> = stronghold_population(*level, st.id)
                    .iter()
                    .map(|d| json!({ "body": d.body_name, "behavior": d.behavior }))
                    .collect();
                if !population.is_empty() {
                    obj.insert("population", population).unwrap();
                }
                if let Some(d) = deposit_type {
                    obj.insert("depositType", simd_json::serde::to_owned_value(d).unwrap())
                        .unwrap();
                }
                if let Some(t) = next_expand_time {
                    obj.insert("nextExpandTime", *t).unwrap();
                }
                if let Some(sp) = spawning {
                    obj.insert(
                        "spawning",
                        json!({ "name": sp.name, "needTime": sp.need_time, "spawnTime": sp.spawn_time }),
                    )
                    .unwrap();
                }
            }
            StructureData::Controller {
                level,
                progress,
                downgrade_time,
                safe_mode,
                safe_mode_available,
                safe_mode_cooldown,
                upgrade_blocked,
                reservation,
                sign,
            } => {
                obj.insert("level", *level).unwrap();
                obj.insert("progress", *progress).unwrap();
                obj.insert("safeModeAvailable", *safe_mode_available).unwrap();
                obj.insert("isPowerEnabled", room.power_enabled).unwrap();
                if let Some(dt) = downgrade_time {
                    obj.insert("downgradeTime", *dt).unwrap();
                }
                if let Some(sm) = safe_mode {
                    obj.insert("safeMode", *sm).unwrap();
                }
                if let Some(smc) = safe_mode_cooldown {
                    obj.insert("safeModeCooldown", *smc).unwrap();
                }
                if let Some(ub) = upgrade_blocked {
                    obj.insert("upgradeBlocked", *ub).unwrap();
                }
                if let Some(res) = reservation {
                    obj.insert(
                        "reservation",
                        json!({ "user": uid_str(res.user), "endTime": res.end_time }),
                    )
                    .unwrap();
                }
                if let Some(sg) = sign {
                    obj.insert(
                        "sign",
                        json!({ "user": uid_str(sg.user), "text": sg.text, "time": sg.time }),
                    )
                    .unwrap();
                }
            }
            _ => {}
        }
        if let Some(effects) = room.effects.get(&st.id) {
            obj.insert("effects", effects_to_json(effects)).unwrap();
        }
        // Deployed stronghold structures carry the collapse timer and their stronghold's id.
        if let Some(end) = collapse_end(room, st.id) {
            obj.insert("decayTime", end).unwrap();
            if let Some(sid) = &stronghold_id
                && !matches!(st.data, StructureData::InvaderCore { .. })
            {
                obj.insert("strongholdId", sid.as_str()).unwrap();
            }
        }
        objs.push(obj);
    }

    for pc in &room.power_creeps {
        let mut obj = json!({
            "_id": pc.id.to_string(),
            "type": "powerCreep",
            "room": room_name,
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
        });
        if let Some(effects) = room.effects.get(&pc.id) {
            obj.insert("effects", effects_to_json(effects)).unwrap();
        }
        objs.push(obj);
    }

    for c in &room.creeps {
        let body: Vec<Value> = c
            .body
            .iter()
            .map(|p| match p.boost {
                Some(b) => json!({ "type": p.kind.screeps_name(), "hits": p.hits, "boost": simd_json::serde::to_owned_value(b).unwrap() }),
                None => json!({ "type": p.kind.screeps_name(), "hits": p.hits }),
            })
            .collect();
        let mut obj = json!({
            "_id": c.id.to_string(),
            "type": "creep",
            "room": room_name,
            "x": c.pos.x(),
            "y": c.pos.y(),
            "user": uid_str(c.owner),
            "name": c.name,
            "hits": c.hits,
            "hitsMax": c.hits_max,
            "fatigue": c.fatigue,
            "spawning": c.spawning,
            "store": store_to_json(&c.store),
            "storeCapacity": c.store.capacity_for(ResourceType::Energy).unwrap_or(0),
            "body": body,
        });
        if let Some(age) = c.age_time {
            obj.insert("ageTime", age).unwrap();
        }
        if let Some(u) = c.user_summoned {
            obj.insert("userSummoned", uid_str(u)).unwrap();
        }
        if let Some(core) = c.stronghold_id {
            let sid = stronghold_id.clone().unwrap_or_else(|| core.to_string());
            obj.insert("strongholdId", sid).unwrap();
        }
        objs.push(obj);
    }

    for site in &room.sites {
        let mut obj = json!({
            "_id": site.id.to_string(),
            "type": "constructionSite",
            "room": room_name,
            "x": site.pos.x(),
            "y": site.pos.y(),
            "user": uid_str(site.owner),
            "structureType": site.structure_type.screeps_name(),
            "progress": site.progress,
            "progressTotal": site.progress_total,
        });
        if let Some(ref name) = site.name {
            obj.insert("name", name.as_str()).unwrap();
        }
        objs.push(obj);
    }

    for n in &room.nukes {
        objs.push(json!({
            "_id": n.id.to_string(),
            "type": "nuke",
            "room": room_name,
            "x": n.pos.x(),
            "y": n.pos.y(),
            "launchRoomName": n.launch_room.to_string(),
            "landTime": n.land_time,
        }));
    }

    for tomb in &room.tombstones {
        let mut obj = json!({
            "_id": tomb.id.to_string(),
            "type": "tombstone",
            "room": room_name,
            "x": tomb.pos.x(),
            "y": tomb.pos.y(),
            "user": uid_str(tomb.creep_owner),
            "deathTime": tomb.death_time,
            "decayTime": tomb.decay_time,
            "store": store_to_json(&tomb.store),
        });
        let saying = tomb.creep_saying.as_deref().map_or(Value::null(), Value::from);
        let fields = if let Some(pc) = &tomb.power_creep {
            let powers: Map = pc
                .powers
                .iter()
                .map(|(p, st)| (p.as_u16().to_string(), json!({ "level": st.level })))
                .collect();
            json!({
                "powerCreepId": tomb.creep_id.to_string(),
                "powerCreepName": tomb.creep_name,
                "powerCreepTicksToLive": tomb.creep_ticks_to_live,
                "powerCreepClassName": pc.class.screeps_name(),
                "powerCreepLevel": pc.level,
                "powerCreepPowers": powers,
                "powerCreepSaying": saying,
            })
        } else {
            json!({
                "creepId": tomb.creep_id.to_string(),
                "creepName": tomb.creep_name,
                "creepBody": tomb.creep_body.iter().map(|p| p.screeps_name()).collect::<Vec<_>>(),
                "creepTicksToLive": tomb.creep_ticks_to_live,
                "creepSaying": saying,
            })
        };
        for (k, v) in fields.as_object().unwrap() {
            obj.insert(k.clone(), v.clone()).unwrap();
        }
        objs.push(obj);
    }

    for ruin in &room.ruins {
        let mut s = json!({
            "id": ruin.structure_id.to_string(),
            "type": ruin.structure_type.screeps_name(),
            "hits": 0,
        });
        if let Some(hits_max) = ruin_hits_max(ruin) {
            s.insert("hitsMax", hits_max).unwrap();
        }
        if let Some(owner) = ruin.structure_owner {
            s.insert("user", uid_str(owner)).unwrap();
        }
        let mut obj = json!({
            "_id": ruin.id.to_string(),
            "type": "ruin",
            "room": room_name,
            "x": ruin.pos.x(),
            "y": ruin.pos.y(),
            "structure": s,
            "destroyTime": ruin.destroy_time,
            "decayTime": ruin.decay_time,
            "store": store_to_json(&ruin.store),
        });
        if let Some(owner) = ruin.structure_owner {
            obj.insert("user", uid_str(owner)).unwrap();
        }
        objs.push(obj);
    }

    for r in &room.resources {
        let key =
            simd_json::serde::to_owned_value(r.resource_type).unwrap().as_str().unwrap().to_owned();
        let mut obj = json!({
            "_id": r.id.to_string(),
            "type": "energy",
            "room": room_name,
            "x": r.pos.x(),
            "y": r.pos.y(),
            "resourceType": key,
        });
        obj.insert(key, r.amount).unwrap();
        objs.push(obj);
    }

    objs
}

pub(crate) fn intent_to_oracle(user: UserId, intent: &Intent) -> Value {
    match intent {
        Intent::Creep { actor, action } => {
            let (method, payload) = match action {
                CreepAction::Move(dir) => ("move", json!({ "direction": dir.as_u8() })),
                CreepAction::MoveToCreep(id) => ("moveToCreep", json!({ "id": id.to_string() })),
                CreepAction::Pull(id) => ("pull", json!({ "id": id.to_string() })),
                CreepAction::Harvest(id) => ("harvest", json!({ "id": id.to_string() })),
                CreepAction::Attack(id) => ("attack", json!({ "id": id.to_string() })),
                CreepAction::RangedAttack(id) => ("rangedAttack", json!({ "id": id.to_string() })),
                CreepAction::RangedMassAttack => ("rangedMassAttack", json!({})),
                CreepAction::Heal(id) => ("heal", json!({ "id": id.to_string() })),
                CreepAction::RangedHeal(id) => ("rangedHeal", json!({ "id": id.to_string() })),
                CreepAction::Drop { resource, amount } => {
                    let key = simd_json::serde::to_owned_value(resource).unwrap();
                    ("drop", json!({ "resourceType": key, "amount": amount }))
                }
                CreepAction::Pickup(id) => ("pickup", json!({ "id": id.to_string() })),
                CreepAction::Transfer { target, resource, amount } => {
                    let key = simd_json::serde::to_owned_value(resource).unwrap();
                    (
                        "transfer",
                        json!({ "id": target.to_string(), "resourceType": key, "amount": amount }),
                    )
                }
                CreepAction::Withdraw { target, resource, amount } => {
                    let key = simd_json::serde::to_owned_value(resource).unwrap();
                    (
                        "withdraw",
                        json!({ "id": target.to_string(), "resourceType": key, "amount": amount }),
                    )
                }
                CreepAction::Build(id) => ("build", json!({ "id": id.to_string() })),
                CreepAction::Repair(id) => ("repair", json!({ "id": id.to_string() })),
                CreepAction::Dismantle(id) => ("dismantle", json!({ "id": id.to_string() })),
                CreepAction::ClaimController(id) => {
                    ("claimController", json!({ "id": id.to_string() }))
                }
                CreepAction::UpgradeController(id) => {
                    ("upgradeController", json!({ "id": id.to_string() }))
                }
                CreepAction::ReserveController(id) => {
                    ("reserveController", json!({ "id": id.to_string() }))
                }
                CreepAction::AttackController(id) => {
                    ("attackController", json!({ "id": id.to_string() }))
                }
                CreepAction::GenerateSafeMode(id) => {
                    ("generateSafeMode", json!({ "id": id.to_string() }))
                }
                CreepAction::SignController { target, text } => {
                    ("signController", json!({ "id": target.to_string(), "text": text }))
                }
                CreepAction::Suicide => ("suicide", json!({})),
                CreepAction::Say { message, is_public } => {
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
        Intent::Spawn { actor, action } => match action {
            SpawnAction::SpawnCreep { name, body, directions, energy_structures } => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "spawnCreep",
                "payload": {
                    "name": name,
                    "body": body.iter().map(|p| p.screeps_name()).collect::<Vec<_>>(),
                    "directions": directions.as_ref().map(|v| v.iter().map(|d| d.as_u8()).collect::<Vec<_>>()),
                    "energyStructures": energy_structures.as_ref().map(|v| v.iter().map(ToString::to_string).collect::<Vec<_>>()),
                },
            }),
            SpawnAction::CancelSpawning => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "cancelSpawning",
                "payload": {},
            }),
            SpawnAction::SetDirections(dirs) => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "setDirections",
                "payload": { "directions": dirs.iter().map(|d| d.as_u8()).collect::<Vec<_>>() },
            }),
            SpawnAction::RenewCreep(id) => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "renewCreep",
                "payload": { "id": id.to_string() },
            }),
            SpawnAction::RecycleCreep(id) => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "recycleCreep",
                "payload": { "id": id.to_string() },
            }),
        },
        Intent::Tower { actor, action } => {
            let (method, id) = match *action {
                TowerAction::Attack(id) => ("towerAttack", id),
                TowerAction::Heal(id) => ("towerHeal", id),
                TowerAction::Repair(id) => ("towerRepair", id),
            };
            json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": method,
                "payload": { "id": id.to_string() },
            })
        }
        Intent::LinkTransfer { actor, target, amount } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "linkTransfer",
            "payload": { "id": target.to_string(), "amount": amount },
        }),
        Intent::TerminalSend { actor, resource, amount, target_room, .. } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "terminalSend",
            "payload": {
                "resourceType": simd_json::serde::to_owned_value(resource).unwrap(),
                "amount": amount,
                "targetRoomName": target_room.to_string(),
            },
        }),
        Intent::ObserveRoom { actor, target_room } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "observeRoom",
            "payload": { "roomName": target_room.to_string() },
        }),
        Intent::ProcessPower { actor } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "processPower",
            "payload": {},
        }),
        Intent::LaunchNuke { actor, target_room, target_pos } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "launchNuke",
            "payload": {
                "roomName": target_room.to_string(),
                "x": target_pos.x(),
                "y": target_pos.y(),
            },
        }),
        Intent::FactoryProduce { actor, resource } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "produce",
            "payload": { "resourceType": simd_json::serde::to_owned_value(resource).unwrap() },
        }),
        Intent::SetPublic { actor, is_public } => json!({
            "user": uid_str(user),
            "actor": actor.to_string(),
            "method": "setPublic",
            "payload": { "isPublic": is_public },
        }),
        Intent::Lab { actor, action } => match *action {
            LabAction::RunReaction { lab1, lab2 } => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "runReaction",
                "payload": { "lab1": lab1.to_string(), "lab2": lab2.to_string() },
            }),
            LabAction::ReverseReaction { lab1, lab2 } => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "reverseReaction",
                "payload": { "lab1": lab1.to_string(), "lab2": lab2.to_string() },
            }),
            LabAction::BoostCreep { target, body_parts_count } => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "boostCreep",
                "payload": { "id": target.to_string(), "bodyPartsCount": body_parts_count },
            }),
            LabAction::UnboostCreep(target) => json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": "unboostCreep",
                "payload": { "id": target.to_string() },
            }),
        },
        Intent::Controller { actor, action } => {
            let method = match action {
                ControllerAction::Unclaim => "unclaim",
                ControllerAction::ActivateSafeMode => "activateSafeMode",
            };
            json!({
                "user": uid_str(user),
                "actor": actor.to_string(),
                "method": method,
                "payload": {},
            })
        }
        Intent::PowerCreep { actor, action } => {
            let id = |id: &ObjId| json!({ "id": id.to_string() });
            let res = |r: &ResourceType| simd_json::serde::to_owned_value(r).unwrap();
            let (method, payload) = match action {
                PowerCreepAction::Move(dir) => ("move", json!({ "direction": dir.as_u8() })),
                PowerCreepAction::MoveToCreep(t) => ("moveToCreep", id(t)),
                PowerCreepAction::EnableRoom(t) => ("enableRoom", id(t)),
                PowerCreepAction::Renew(t) => ("renew", id(t)),
                PowerCreepAction::UsePower { power, target } => (
                    "usePower",
                    json!({ "power": power.as_u16(), "id": target.map(|t| t.to_string()) }),
                ),
                PowerCreepAction::Transfer { target, resource, amount } => (
                    "transfer",
                    json!({ "id": target.to_string(), "resourceType": res(resource), "amount": amount }),
                ),
                PowerCreepAction::Withdraw { target, resource, amount } => (
                    "withdraw",
                    json!({ "id": target.to_string(), "resourceType": res(resource), "amount": amount }),
                ),
                PowerCreepAction::Pickup(t) => ("pickup", id(t)),
                PowerCreepAction::Drop { resource, amount } => {
                    ("drop", json!({ "resourceType": res(resource), "amount": amount }))
                }
                PowerCreepAction::Say { message, is_public } => {
                    ("say", json!({ "message": message, "isPublic": is_public }))
                }
            };
            json!({ "user": uid_str(user), "actor": actor.to_string(), "method": method, "payload": payload })
        }
        Intent::Room(action) => match action {
            RoomAction::CreateConstructionSite { pos, structure_type, name } => json!({
                "user": uid_str(user),
                "actor": "room",
                "method": "createConstructionSite",
                "payload": {
                    "x": pos.x(),
                    "y": pos.y(),
                    "structureType": structure_type.screeps_name(),
                    "name": name,
                },
            }),
            RoomAction::RemoveConstructionSite(id) => json!({
                "user": uid_str(user),
                "actor": "room",
                "method": "removeConstructionSite",
                "payload": { "id": id.to_string() },
            }),
            RoomAction::DestroyStructure(id) => json!({
                "user": uid_str(user),
                "actor": "room",
                "method": "destroyStructure",
                "payload": { "id": id.to_string() },
            }),
        },
    }
}

/// Official stronghold ramparts store `hitsTarget`, which overtick derives when it needs it.
pub(crate) fn with_rampart_hits_targets(
    room: &RoomState,
    mut objs: Vec<Value>,
    time: u32,
) -> Vec<Value> {
    let Some((_, level, _)) = stronghold_core(room) else {
        return objs;
    };
    for o in &mut objs {
        if o["type"] == "rampart" && o["user"] == uid_str(UserId::INVADER).as_str() {
            let pos = Pos::new(o["x"].as_u8().unwrap(), o["y"].as_u8().unwrap()).unwrap();
            o.insert("hitsTarget", rampart_hits_goal(room, level, time, pos)).unwrap();
        }
    }
    objs
}

/// The `users.power_creeps` document behind a spawned power creep.
pub(crate) fn power_creep_account(pc: &PowerCreep) -> Value {
    json!({
        "_id": pc.id.to_string(),
        "user": uid_str(pc.owner),
        "name": pc.name,
        "className": pc.class.screeps_name(),
        "level": pc.level,
        "hitsMax": pc.hits_max,
        "store": {},
        "storeCapacity": pc.store.capacity_for(ResourceType::Ops).unwrap_or(0),
        "powers": powers_to_json(&pc.powers),
        "shard": "shard0",
    })
}

/// Registers the accounts of `room`'s power creeps, as spawning them would have.
pub(crate) fn register_power_creeps(world: &mut World, room: &RoomState) {
    for pc in &room.power_creeps {
        world.power_creeps.insert(
            pc.id,
            PowerCreepAccount {
                id: pc.id,
                name: pc.name.clone(),
                owner: pc.owner,
                class: pc.class,
                level: pc.level,
                hits_max: pc.hits_max,
                store_capacity: pc.store.capacity_for(ResourceType::Ops).unwrap_or(0),
                powers: pc.powers.clone(),
                spawn_cooldown_time: None,
                delete_time: None,
                room: Some(room.name),
            },
        );
    }
}

/// `None` in `oracle`: the official API threw (docs/DIVERGENCES.md §4); any error code matches it.
fn codes_agree(rust: &[i64], oracle: Option<&Value>) -> bool {
    let oracle = oracle.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    rust.len() == oracle.len()
        && rust.iter().zip(oracle).all(|(r, o)| match o.as_i64() {
            Some(o) => o == *r,
            None if o.as_str() == Some("throw") => *r < 0,
            None => panic!("bad code {o}"),
        })
}

/// The users of a `world_of` room, as the official db holds them.
pub(crate) fn room_users() -> Value {
    let mut users = Map::new();
    for (user, name) in [(U1, "alice"), (U2, "bob")] {
        let id = uid_str(user);
        users.insert(
            id.clone(),
            json!({ "_id": id, "username": name, "gcl": PLAYER_GCL, "rooms": [] }),
        );
    }
    for (npc, name) in [(UserId::INVADER, "Invader"), (UserId::SOURCE_KEEPER, "Source Keeper")] {
        users.insert(uid_str(npc), json!({ "_id": uid_str(npc), "username": name }));
    }
    users.into()
}

pub(crate) fn run_oracle(
    room: &RoomState,
    start_time: u32,
    tick_intents: &[Vec<(UserId, Intent)>],
) -> Value {
    let payload = json!({
        "time": start_time,
        "roomName": room.name.to_string(),
        "terrain": room.terrain.to_screeps_str(),
        "users": room_users(),
        "objects": with_rampart_hits_targets(room, room_to_oracle_objects(room), start_time),
        "userPowerCreeps": room.power_creeps.iter().map(power_creep_account).collect::<Vec<_>>(),
        "tickIntents": tick_intents
            .iter()
            .map(|batch| batch.iter().map(|(u, i)| intent_to_oracle(*u, i)).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
    });

    let mut child = Command::new("node")
        .arg(oracle_script())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node oracle");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(simd_json::to_string(&payload).unwrap().as_bytes())
        .unwrap();

    let mut output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "oracle failed: {}", String::from_utf8_lossy(&output.stderr));
    simd_json::to_owned_value(&mut output.stdout).unwrap_or_else(|e| {
        panic!("oracle JSON parse failed ({e}): {}", String::from_utf8_lossy(&output.stdout))
    })
}

/// A power bank's hit-back is half the hit; overtick's integer hits drop the odd half
/// (docs/DIVERGENCES.md §3).
fn floor_hit_back(mut e: Value) -> Value {
    let hit_back = u64::from(overtick_types::AttackType::HitBack as u8);
    if let Some(data) = e.get_mut("data").and_then(Value::as_object_mut)
        && data.get("attackType").and_then(Value::as_u64) == Some(hit_back)
        && let Some(d) = data.get("damage").and_then(Value::as_f64)
    {
        data.insert("damage".into(), Value::from(d.floor() as u64));
    }
    e
}

/// The creep a power bank hit back for a fractional amount.
fn odd_hit_back(e: &Value) -> Option<String> {
    let data = e.get("data")?;
    let hit_back = u64::from(overtick_types::AttackType::HitBack as u8);
    let damage = data.get("damage")?.cast_f64()?;
    (data.get("attackType")?.as_u64() == Some(hit_back) && damage.fract() != 0.0)
        .then(|| data.get("targetId")?.as_str().map(str::to_owned))?
}

/// Each fractional hit-back costs overtick's integer hits up to half a point more than the
/// official float hits (docs/DIVERGENCES.md §3); within that, the official hits are overtick's.
fn with_hit_back_rounding(
    mut objs: Vec<Value>,
    room: &RoomState,
    odd_hit_backs: &BTreeMap<String, u64>,
) -> Vec<Value> {
    for c in &room.creeps {
        let Some(&n) = odd_hit_backs.get(&c.id.to_string()) else {
            continue;
        };
        let slack = n.div_ceil(2) as f64;
        let id = c.id.to_string();
        let Some(o) = objs.iter_mut().find(|o| o.get_str("_id") == Some(id.as_str())) else {
            continue;
        };
        let within = |official: Option<f64>, ours: u32| {
            official.is_some_and(|h| (0.0..=slack).contains(&(h.floor() - f64::from(ours))))
        };
        let parts = o.get("body").and_then(Value::as_array).map(Vec::len);
        let body_within = parts == Some(c.body.len())
            && c.body.iter().enumerate().all(|(i, p)| {
                within(
                    o["body"][i].get("hits").and_then(ValueAsScalar::cast_f64),
                    u32::from(p.hits),
                )
            });
        if within(o.get("hits").and_then(ValueAsScalar::cast_f64), c.hits) && body_within {
            o.insert("hits", c.hits).unwrap();
            for (i, p) in c.body.iter().enumerate() {
                o["body"][i].insert("hits", p.hits).unwrap();
            }
        }
    }
    objs
}

pub(crate) fn normalize_event(ev: &RoomEvent) -> Value {
    match &ev.kind {
        EventKind::Attack { target_id, damage, attack_type } => json!({
            "event": 1,
            "objectId": ev.object_id.to_string(),
            "data": { "targetId": target_id.to_string(), "damage": damage, "attackType": *attack_type as u8 },
        }),
        EventKind::ObjectDestroyed { object_type } => {
            let t = match object_type {
                DestroyedObjectType::Creep => "creep",
                DestroyedObjectType::Structure(st) => st.screeps_name(),
            };
            json!({
                "event": 2,
                "objectId": ev.object_id.to_string(),
                "data": { "type": t },
            })
        }
        EventKind::AttackController => json!({
            "event": 3,
            "objectId": ev.object_id.to_string(),
        }),
        EventKind::Build { target_id, amount, structure_type, pos, incomplete } => json!({
            "event": 4,
            "objectId": ev.object_id.to_string(),
            "data": {
                "targetId": target_id.to_string(),
                "amount": amount,
                "structureType": structure_type.screeps_name(),
                "x": pos.x(),
                "y": pos.y(),
                "incomplete": incomplete,
            },
        }),
        EventKind::Harvest { target_id, amount } => json!({
            "event": 5,
            "objectId": ev.object_id.to_string(),
            "data": { "targetId": target_id.to_string(), "amount": amount },
        }),
        EventKind::Heal { target_id, amount, heal_type } => json!({
            "event": 6,
            "objectId": ev.object_id.to_string(),
            "data": { "targetId": target_id.to_string(), "amount": amount, "healType": *heal_type as u8 },
        }),
        EventKind::Repair { target_id, amount, energy_spent } => json!({
            "event": 7,
            "objectId": ev.object_id.to_string(),
            "data": { "targetId": target_id.to_string(), "amount": amount, "energySpent": energy_spent },
        }),
        EventKind::ReserveController { amount } => json!({
            "event": 8,
            "objectId": ev.object_id.to_string(),
            "data": { "amount": amount },
        }),
        EventKind::UpgradeController { amount, energy_spent } => json!({
            "event": 9,
            "objectId": ev.object_id.to_string(),
            "data": { "amount": amount, "energySpent": energy_spent },
        }),
        EventKind::Exit { room, pos } => json!({
            "event": 10,
            "objectId": ev.object_id.to_string(),
            "data": { "room": room.to_string(), "x": pos.x(), "y": pos.y() },
        }),
        EventKind::Power { power, target_id } => {
            let mut data = json!({ "power": power.as_u16() });
            if let Some(id) = target_id {
                data.insert("targetId", id.to_string()).unwrap();
            }
            json!({ "event": 11, "objectId": ev.object_id.to_string(), "data": data })
        }
        EventKind::Transfer { target_id, resource_type, amount } => json!({
            "event": 12,
            "objectId": ev.object_id.to_string(),
            "data": {
                "targetId": target_id.to_string(),
                "resourceType": simd_json::serde::to_owned_value(resource_type).unwrap(),
                "amount": amount,
            },
        }),
    }
}

pub(crate) fn assert_parity(
    initial: &RoomState,
    start_time: u32,
    tick_intents: &[Vec<(UserId, Intent)>],
) {
    if let Some(diff) = parity_diff(initial, start_time, tick_intents) {
        panic!("{diff}");
    }
}

/// `None` when overtick and the official engine agree on codes, events and full state.
/// A one-room world, so the global phase (power creep deaths, nuke landings) runs as in
/// the official `global.js` the oracle also runs.
pub(crate) fn world_of(room: &RoomState, start_time: u32) -> World {
    let mut world = World::new(start_time);
    for (user, name) in [(U1, "alice"), (U2, "bob")] {
        world.register_user(user, name);
        if let Some(u) = world.users.get_mut(&user) {
            u.gcl = PLAYER_GCL;
        }
    }
    register_power_creeps(&mut world, room);
    world.insert_room(room.clone());
    world
}

/// A regenerating mineral rerolls its density with `Math.random()` officially and a seed in
/// overtick (docs/DIVERGENCES.md §2), so the density of one that regenerated is overtick's.
fn with_rolled_densities(
    oracle_objs: &[Value],
    initial: &RoomState,
    now: &RoomState,
    end_time: u64,
) -> Vec<Value> {
    let mut objs = oracle_objs.to_vec();
    for m in &initial.minerals {
        let regenerated = m.next_regeneration_time.is_some_and(|t| u64::from(t) <= end_time);
        let rolled = now.minerals.iter().find(|n| n.id == m.id).map(|n| n.density);
        let id = m.id.to_string();
        if let (true, Some(density)) = (regenerated, rolled)
            && let Some(o) = objs.iter_mut().find(|o| o.get_str("_id") == Some(id.as_str()))
        {
            o.insert("density", density).unwrap();
        }
    }
    objs
}

pub(crate) fn parity_diff(
    initial: &RoomState,
    start_time: u32,
    tick_intents: &[Vec<(UserId, Intent)>],
) -> Option<String> {
    let oracle = run_oracle(initial, start_time, tick_intents);
    let name = initial.name;
    let mut world = world_of(initial, start_time);
    let known: Vec<Value> =
        room_to_oracle_objects(initial).into_iter().map(|o| o["_id"].clone()).collect();
    let mut odd_hit_backs: BTreeMap<String, u64> = BTreeMap::new();

    for (tick_idx, batch) in tick_intents.iter().enumerate() {
        let report = step_room(&mut world, name, batch);
        let room = &world.rooms[&name];

        let rust_codes: Vec<i64> = report
            .codes
            .get(&name)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|c| i64::from(c.as_i8()))
            .collect();
        let oracle_codes = oracle["ticks"][tick_idx].get("codes");
        if !codes_agree(&rust_codes, oracle_codes) {
            return Some(format!(
                "tick {tick_idx} sync error codes diverged: rust={rust_codes:?} oracle={oracle_codes:?}"
            ));
        }

        let mut rust_events: Vec<Value> =
            room.events.iter().map(|e| mask_new_ids(normalize_event(e), &known)).collect();
        for target in oracle["ticks"][tick_idx]["eventLog"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(odd_hit_back)
        {
            *odd_hit_backs.entry(target).or_default() += 1;
        }
        let mut oracle_events: Vec<Value> = oracle["ticks"][tick_idx]["eventLog"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| mask_new_ids(floor_hit_back(e.clone()), &known))
            .collect();
        rust_events.sort_by_key(canonical_json);
        oracle_events.sort_by_key(canonical_json);
        if rust_events != oracle_events {
            return Some(format!(
                "tick {tick_idx} eventLog diverged:\n rust={}\n oracle={}",
                canonical_json(&Value::from(rust_events)),
                canonical_json(&Value::from(oracle_events))
            ));
        }

        let rust_observed: BTreeSet<(String, String)> = world
            .observed_rooms
            .iter()
            .flat_map(|(&u, rooms)| rooms.iter().map(move |r| (uid_str(u), r.to_string())))
            .collect();
        let oracle_observed: BTreeSet<(String, String)> = oracle["ticks"][tick_idx]["observed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (pair[0].as_str().unwrap().to_owned(), pair[1].as_str().unwrap().to_owned())
            })
            .collect();
        if rust_observed != oracle_observed {
            return Some(format!(
                "tick {tick_idx} observed rooms diverged: rust={rust_observed:?} oracle={oracle_observed:?}"
            ));
        }
        let (rust_logs, oracle_logs) = action_log::logged_actions(
            &world.rooms[&name],
            &oracle["ticks"][tick_idx]["actionLogs"],
            |id| mask_new_id(Value::from(id), &known).as_str().unwrap_or_default().to_owned(),
            canonical_json,
        );
        if rust_logs != oracle_logs {
            return Some(format!(
                "tick {tick_idx} actionLog diverged: rust={rust_logs:?} oracle={oracle_logs:?}"
            ));
        }
    }

    let oracle_objs = with_rolled_densities(
        oracle["objects"].as_array().unwrap(),
        initial,
        &world.rooms[&name],
        oracle["time"].as_u64().unwrap(),
    );
    let oracle_objs = with_hit_back_rounding(oracle_objs, &world.rooms[&name], &odd_hit_backs);
    let mut diffs = full_state_diffs(
        &world.rooms[&name],
        &oracle_objs,
        oracle["time"].as_u64().unwrap(),
        &known,
    );
    for user in [U1, U2] {
        let (rust, official) = (&world.users[&user], &oracle["users"][uid_str(user).as_str()]);
        for (key, value) in [("power", rust.power), ("gcl", rust.gcl)] {
            let official = official.get(key).and_then(ValueAsScalar::cast_f64).unwrap_or(0.0);
            if official != value as f64 {
                diffs.push(format!("{} {key}: rust={value} oracle={official}", uid_str(user)));
            }
        }
    }
    (!diffs.is_empty()).then(|| format!("full state diverged:\n{}", diffs.join("\n")))
}

/// Runs one tick of `name` on overtick as the oracle runs it.
pub(crate) fn step_room(
    world: &mut World,
    name: RoomName,
    batch: &[(UserId, Intent)],
) -> overtick_engine::TickReport {
    let room = &world.rooms[&name];
    let batch = as_runtime_sees(room, &map_ids(batch, |id| resolve_late_ref(room, id)));
    world.step(&BTreeMap::from([(name, batch)]))
}

/// Each engine numbers what a run creates its own way, so an intent names such an object as the
/// newest of a kind on a tile, which each side resolves before the tick (`oracle/step.cjs`
/// mirrors this).
const LATE_TAG: u128 = 0x1a7e;
const LATE_KINDS: [LateKind; 6] = [
    LateKind::Creep,
    LateKind::Tombstone,
    LateKind::Ruin,
    LateKind::Pile,
    LateKind::Structure,
    LateKind::Site,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum LateKind {
    Creep = 1,
    Tombstone,
    Ruin,
    Pile,
    /// Anything that can be built (what a site or a stronghold leaves behind) or a terminal node.
    Structure,
    Site,
}

fn late_objects(room: &RoomState, kind: LateKind) -> Vec<(ObjId, Pos)> {
    match kind {
        LateKind::Creep => room.creeps.iter().map(|o| (o.id, o.pos)).collect(),
        LateKind::Tombstone => room.tombstones.iter().map(|o| (o.id, o.pos)).collect(),
        LateKind::Ruin => room.ruins.iter().map(|o| (o.id, o.pos)).collect(),
        LateKind::Pile => room.resources.iter().map(|o| (o.id, o.pos)).collect(),
        LateKind::Structure => room
            .structures
            .iter()
            .filter(|o| {
                let t = o.structure_type();
                t.is_constructible() || t == StructureType::TerminalNode
            })
            .map(|o| (o.id, o.pos))
            .collect(),
        LateKind::Site => room.sites.iter().map(|o| (o.id, o.pos)).collect(),
    }
}

/// How an intent names `id`, an object of `room` created during the run.
pub(crate) fn late_ref(room: &RoomState, id: ObjId) -> Option<ObjId> {
    LATE_KINDS.iter().find_map(|&kind| {
        let (_, pos) = late_objects(room, kind).into_iter().find(|(o, _)| *o == id)?;
        let tile = u128::from(pos.x()) << 8 | u128::from(pos.y());
        Some(ObjId::from_u128(LATE_TAG << 80 | (kind as u128) << 16 | tile))
    })
}

/// Ids grow with creation on both sides, so the newest is the largest.
fn resolve_late_ref(room: &RoomState, id: ObjId) -> ObjId {
    let raw = id.raw();
    let kind = LATE_KINDS.iter().find(|&&k| k as u128 == (raw >> 16) & 0xff);
    let pos = Pos::new((raw >> 8) as u8, raw as u8);
    match (raw >> 80 == LATE_TAG, kind, pos) {
        (true, Some(&kind), Some(pos)) => late_objects(room, kind)
            .into_iter()
            .filter(|(_, p)| *p == pos)
            .map(|(o, _)| o)
            .max()
            .unwrap_or(id),
        _ => id,
    }
}

/// Rewrites every object id in `batch`.
pub(crate) fn map_ids(
    batch: &[(UserId, Intent)],
    f: impl Fn(ObjId) -> ObjId,
) -> Vec<(UserId, Intent)> {
    fn walk(v: &mut Value, f: &dyn Fn(ObjId) -> ObjId) {
        match v {
            Value::String(s) if s.len() == 24 => {
                if let Ok(id) = s.parse::<ObjId>() {
                    *s = f(id).to_string();
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|i| walk(i, f)),
            Value::Object(fields) => fields.values_mut().for_each(|i| walk(i, f)),
            _ => {}
        }
    }
    batch
        .iter()
        .map(|(user, intent)| {
            let mut v = simd_json::serde::to_owned_value(intent).unwrap();
            walk(&mut v, &f);
            (*user, simd_json::serde::from_owned_value(v).unwrap())
        })
        .collect()
}

/// `usePower` takes `Game.getObjectById(id)`, so a target that no longer exists reaches the
/// official API as `undefined`; a shrunk case can leave such dangling ids behind.
pub(crate) fn as_runtime_sees(
    room: &RoomState,
    batch: &[(UserId, Intent)],
) -> Vec<(UserId, Intent)> {
    let live: Vec<Value> =
        room_to_oracle_objects(room).into_iter().map(|o| o["_id"].clone()).collect();
    batch
        .iter()
        .cloned()
        .map(|(user, mut intent)| {
            if let Intent::PowerCreep { action: PowerCreepAction::UsePower { target, .. }, .. } =
                &mut intent
                && target.is_some_and(|t| !live.contains(&Value::from(t.to_string())))
            {
                *target = None;
            }
            (user, intent)
        })
        .collect()
}

/// Objects created during the run get different ids on each side.
fn mask_new_id(id: Value, known: &[Value]) -> Value {
    if id.is_str() && !known.contains(&id) { Value::from("<new>") } else { id }
}

fn mask_new_ids(mut event: Value, known: &[Value]) -> Value {
    let mask = |slot: Option<&mut Value>| {
        if let Some(slot) = slot {
            *slot = mask_new_id(slot.clone(), known);
        }
    };
    mask(event.get_mut("objectId"));
    mask(event.get_mut("data").and_then(|d| d.get_mut("targetId")));
    event
}

/// Objects created during the run get different ids on each side.
pub(crate) fn object_identity(o: &Value) -> String {
    let field = |k: &str| o.get(k).map_or_else(String::new, canonical_json);
    format!(
        "{}@{},{}#{}{}{}{}{}",
        field("type"),
        field("x"),
        field("y"),
        field("name"),
        field("creepName"),
        field("powerCreepName"),
        field("structureType"),
        field("resourceType")
    )
}

/// Official `fake-runtime.js` `packLocal`.
fn pack_local(p: Pos) -> char {
    char::from_u32(32 + (u32::from(p.x()) << 6 | u32::from(p.y()))).unwrap()
}

fn memory_move_to_json(mem: &overtick_engine::NpcMoveMemory) -> Value {
    let mut out = json!({});
    if let Some(r) = &mem.route {
        out.insert("dest", pack_local(r.dest).to_string()).unwrap();
        out.insert("time", r.time).unwrap();
        out.insert("path", r.path.iter().copied().map(pack_local).collect::<String>()).unwrap();
    }
    if let Some(t) = mem.last_move {
        out.insert("lastMove", t).unwrap();
    }
    out
}

/// Keys that differ by design (`docs/DIVERGENCES.md`) and are therefore not compared:
/// `notifyWhenAttacked` is validated but not stored; stronghold `hitsTarget` is derived;
/// a keeper's `memory_sourceId` is derived
/// from its lair instead.
pub(crate) fn ignored_key(key: &str) -> bool {
    // `observeRoom`: overtick's vision lives in `World::observed_rooms`, compared per tick.
    matches!(key, "notifyWhenAttacked" | "hitsTarget" | "observeRoom")
        || (key.starts_with("memory_") && key != "memory_move")
}

fn has_collapse_timer(o: &Value) -> bool {
    let Some(effects) = o.get("effects") else {
        return false;
    };
    let list: Vec<&Value> = effects.as_array().map_or_else(
        || effects.as_object().map_or_else(Vec::new, |m| m.values().collect()),
        |a| a.iter().collect(),
    );
    let collapse = u64::from(EffectId::COLLAPSE_TIMER.0);
    list.iter().any(|e| {
        ["effect", "power"].iter().any(|k| e.get(*k).and_then(Value::as_u64) == Some(collapse))
    })
}

/// Official storage keeps `null` fields, zero store entries and expired effects; overtick
/// drops them. Sign `datetime` is wall-clock in official code.
pub(crate) fn normalize_object(o: &Value, time: u64, known: &[Value]) -> Map {
    let mut out = Map::new();
    for (k, v) in o.as_object().unwrap() {
        let k = k.as_str();
        if matches!(k, "_id" | "room") || ignored_key(k) || v.is_null() {
            continue;
        }
        let v = match k {
            "memory_move" => {
                // overtick keeps only the path head a creep can reach before the cache expires.
                let reuse = if o["user"] == "3" { KEEPER_REUSE_PATH } else { NPC_REUSE_PATH };
                let kept: Map = v
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(_, f)| !f.is_null())
                    .map(|(f, x)| match (f.as_str(), x.as_str()) {
                        ("path", Some(p)) => (
                            f.clone(),
                            Value::from(p.chars().take(reuse as usize + 1).collect::<String>()),
                        ),
                        _ => (f.clone(), x.clone()),
                    })
                    .collect();
                Value::from(kept)
            }
            "off" | "isPowerEnabled" | "isPublic" if v.as_bool() == Some(false) => continue,
            // Stronghold loot is a random roll on both sides (docs/DIVERGENCES.md).
            "store" if o.get_str("type") == Some("container") && has_collapse_timer(o) => continue,
            "store" | "storeCapacityResource" => {
                let kept: Map = v
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(_, a)| a.as_u64() != Some(0) && !a.is_null())
                    .map(|(r, a)| (r.clone(), a.clone()))
                    .collect();
                Value::from(kept)
            }
            "effects" => {
                // Official bulk diffs store a rewritten array as an index-keyed object.
                let list: Vec<&Value> = v.as_array().map_or_else(
                    || v.as_object().unwrap().values().collect(),
                    |a| a.iter().collect(),
                );
                let live: Vec<Value> = list
                    .into_iter()
                    .filter(|e| e["endTime"].as_u64().is_some_and(|t| t > time))
                    // The game API reads `effect || power` and `level || 0`; `duration` is unused.
                    .map(|e| {
                        let effect = e.get("effect").filter(|x| !x.is_null()).or(e.get("power"));
                        let level = e.get("level").and_then(Value::as_u64).unwrap_or(0);
                        json!({ "effect": effect, "level": level, "endTime": e["endTime"] })
                    })
                    .collect();
                if live.is_empty() {
                    continue;
                }
                Value::from(live)
            }
            // A power creep below 0 hits dies in the same tick's global phase, which a room run
            // skips; overtick's unsigned hits stop at 0.
            "hits" if v.as_i64().is_some_and(|h| h < 0) => Value::from(0),
            // Power bank hit-back halves land on integer hits in overtick (docs/DIVERGENCES.md §3).
            "hits" if v.as_f64().is_some_and(|h| h.fract() != 0.0) => {
                Value::from(v.as_f64().unwrap().floor().max(1.0) as u64)
            }
            "body" => Value::from(
                v.as_array()
                    .unwrap()
                    .iter()
                    .map(|part| {
                        let mut part = part.clone();
                        if let Some(h) = part.get("hits").and_then(Value::as_f64) {
                            part.insert("hits", h.floor() as u64).unwrap();
                        }
                        part
                    })
                    .collect::<Vec<_>>(),
            ),
            "creepId" | "powerCreepId" => mask_new_id(v.clone(), known),
            "structure" => {
                let mut st = v.clone();
                if let Some(id) = st.get_mut("id") {
                    *id = mask_new_id(id.clone(), known);
                }
                st
            }
            "sign" => {
                let mut sign = v.clone();
                sign.as_object_mut().unwrap().remove("datetime");
                sign
            }
            _ => v.clone(),
        };
        out.insert(k.to_owned(), v);
    }
    out
}

/// Every field of every object must match, not only the ones a test looks at.
pub(crate) fn full_state_diffs(
    room: &Room,
    oracle_objs: &[Value],
    time: u64,
    known: &[Value],
) -> Vec<String> {
    let rust = live_room_objects(room);
    let mut oracle_left: Vec<&Value> = oracle_objs.iter().collect();
    let mut diffs = Vec::new();
    for r in &rust {
        let pos = oracle_left
            .iter()
            .position(|o| o["_id"] == r["_id"])
            .or_else(|| oracle_left.iter().position(|o| object_identity(o) == object_identity(r)));
        let Some(i) = pos else {
            diffs.push(format!("rust-only {}", canonical_json(r)));
            continue;
        };
        let o = oracle_left.remove(i);
        let (ro, mut oo) = (normalize_object(r, time, known), normalize_object(o, time, known));
        // overtick ties a structure to its stronghold through the core only; once the core is
        // gone, official reads the leftover's `strongholdId` only when clearing a new deploy's
        // tiles, where overtick goes by owner.
        if stronghold_core(room).is_none() && o.get_str("type") != Some("creep") {
            oo.remove("strongholdId");
        }
        let mut keys: Vec<&String> = ro.keys().chain(oo.keys()).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            let (a, b) =
                (ro.get(k.as_str()).map(canonical_json), oo.get(k.as_str()).map(canonical_json));
            if a != b {
                diffs.push(format!(
                    "{} {k}: rust={} oracle={}",
                    object_identity(r),
                    a.unwrap_or_else(|| "-".into()),
                    b.unwrap_or_else(|| "-".into())
                ));
            }
        }
    }
    diffs.extend(oracle_left.into_iter().map(|o| format!("oracle-only {}", canonical_json(o))));
    diffs
}

/// Fills the world's bounding box with rooms and gives every room an active terminal node, so
/// that all of them are connected.
pub(crate) fn connect_all_rooms(world: &mut World) {
    let span = |axis: fn(&RoomName) -> i16| {
        let coords = world.rooms.keys().map(axis);
        coords.clone().min().unwrap()..=coords.max().unwrap()
    };
    let (xs, ys) = (span(|r| r.wx), span(|r| r.wy));
    let names = ys.flat_map(|y| xs.clone().map(move |x| RoomName::from_coords(x, y)));
    for (i, name) in names.enumerate() {
        let mut room = world
            .rooms
            .remove(&name)
            .unwrap_or_else(|| RoomState::empty(name, Terrain::plain()).into());
        room.structures.push(Structure {
            id: ObjId::from_u64(900_000_000 + i as u64),
            pos: Pos::new(40, 40).unwrap(),
            owner: None,
            hits: TERMINAL_NODE_HITS,
            hits_max: TERMINAL_NODE_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::TerminalNode { active: true },
        });
        world.insert_room(room);
    }
}

pub(crate) fn make_controller(
    id: u64,
    pos: Pos,
    owner: Option<UserId>,
    level: u8,
    safe_mode: Option<u32>,
) -> Structure {
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner,
        hits: 0,
        hits_max: 0,
        store: Store::default(),
        off: false,
        data: StructureData::Controller {
            level,
            progress: 0,
            downgrade_time: None,
            safe_mode,
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        },
    }
}

pub(crate) fn make_spawn(
    id: u64,
    pos: Pos,
    owner: UserId,
    name: &str,
    energy: u32,
    off: bool,
) -> Structure {
    let mut store = Store::with_resource_capacity(ResourceType::Energy, SPAWN_ENERGY_CAPACITY);
    store.add(ResourceType::Energy, energy);
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        store,
        off,
        data: StructureData::Spawn { name: name.into(), spawning: None },
    }
}

pub(crate) fn make_extension(id: u64, pos: Pos, owner: UserId, energy: u32) -> Structure {
    let mut store = Store::with_resource_capacity(ResourceType::Energy, 50);
    store.add(ResourceType::Energy, energy);
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: 1000,
        hits_max: 1000,
        store,
        off: false,
        data: StructureData::Extension,
    }
}

pub(crate) fn make_tower(id: u64, pos: Pos, owner: UserId, energy: u32) -> Structure {
    let mut store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
    store.add(ResourceType::Energy, energy);
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: TOWER_HITS,
        hits_max: TOWER_HITS,
        store,
        off: false,
        data: StructureData::Tower,
    }
}

pub(crate) fn make_link(id: u64, pos: Pos, owner: UserId, energy: u32, cooldown: u16) -> Structure {
    let mut store = Store::with_resource_capacity(ResourceType::Energy, LINK_CAPACITY);
    store.add(ResourceType::Energy, energy);
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: LINK_HITS,
        hits_max: LINK_HITS,
        store,
        off: false,
        data: StructureData::Link { cooldown },
    }
}

pub(crate) fn make_lab(
    id: u64,
    pos: Pos,
    owner: UserId,
    energy: u32,
    mineral: Option<(ResourceType, u32)>,
) -> Structure {
    let mut store = Store::for_empty_lab();
    store.add(ResourceType::Energy, energy);
    if let Some((res, amt)) = mineral {
        store.bind_lab_mineral(res);
        store.add(res, amt);
    }
    Structure {
        id: ObjId::from_u64(id),
        pos,
        owner: Some(owner),
        hits: LAB_HITS,
        hits_max: LAB_HITS,
        store,
        off: false,
        data: StructureData::Lab { cooldown_time: 0 },
    }
}

/// Tiles of `level`'s stronghold template holding `kind`, as deployed around `core`.
pub(crate) fn stronghold_tiles(core: Pos, level: u8, kind: StructureType) -> Vec<Pos> {
    let Some(template) = stronghold_template_for_level(level) else {
        return Vec::new();
    };
    template
        .structures
        .iter()
        .filter(|t| t.structure_type == kind)
        .filter_map(|t| shift(core, t.dx.into(), t.dy.into()))
        .filter(|p| (1..=48).contains(&p.x()) && (1..=48).contains(&p.y()))
        .collect()
}

pub(crate) fn shift(pos: Pos, dx: i16, dy: i16) -> Option<Pos> {
    let (x, y) = (i16::from(pos.x()) + dx, i16::from(pos.y()) + dy);
    Pos::new(u8::try_from(x).ok()?, u8::try_from(y).ok()?)
}

/// What `spawnStronghold` leaves until the deploy tick: an invulnerable core and controller (if
/// any) taken over by the Invader, and 1-hit public ramparts on the template's rampart tiles.
pub(crate) fn place_deploying_stronghold(
    room: &mut RoomState,
    core_id: ObjId,
    core_pos: Pos,
    level: u8,
    deploy_time: u32,
    next_id: &mut dyn FnMut() -> ObjId,
) {
    let invulnerable = Effect { id: EffectId::INVULNERABILITY, level: 0, end_time: deploy_time };
    room.effects.insert(core_id, SmallVec::from_elem(invulnerable, 1));
    if let Some(controller) =
        room.structures.iter_mut().find(|s| s.structure_type() == StructureType::Controller)
    {
        controller.owner = Some(UserId::INVADER);
        if let StructureData::Controller { level, progress, downgrade_time, reservation, .. } =
            &mut controller.data
        {
            *level = 8;
            *progress = 0;
            *downgrade_time = Some(deploy_time);
            *reservation = None;
        }
        room.effects.insert(controller.id, SmallVec::from_elem(invulnerable, 1));
    }
    for pos in stronghold_tiles(core_pos, level, StructureType::Rampart) {
        room.structures.push(Structure {
            id: next_id(),
            pos,
            owner: Some(UserId::INVADER),
            hits: 1,
            hits_max: 1,
            store: Store::default(),
            off: false,
            data: StructureData::Rampart { is_public: true, next_decay_time: deploy_time },
        });
    }
}

fn world_step_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/world_step.cjs")
}

pub(crate) fn orders_to_oracle(world: &World) -> Vec<Value> {
    world
        .orders
        .values()
        .map(|o| {
            let mut obj = json!({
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
                obj.insert("user", uid_str(u)).unwrap();
            }
            obj
        })
        .collect()
}

/// An order's state without its `_id`, which a new order gets differently on each side.
fn order_state(o: &Value) -> String {
    let fields = [
        "user",
        "type",
        "resourceType",
        "roomName",
        "price",
        "totalAmount",
        "remainingAmount",
        "amount",
        "active",
        "created",
    ];
    let kept: Map = fields
        .iter()
        .filter_map(|&k| o.get(k).filter(|v| !v.is_null()).map(|v| (k.to_owned(), v.clone())))
        .collect();
    canonical_json(&Value::from(kept))
}

fn power_creep_global_to_oracle(action: &PowerCreepGlobalAction) -> (&'static str, Value) {
    match action {
        PowerCreepGlobalAction::Create { name, class } => (
            "createPowerCreep",
            json!({ "name": name.as_str(), "className": class.screeps_name() }),
        ),
        PowerCreepGlobalAction::Upgrade { id, power } => {
            ("upgradePowerCreep", json!({ "id": id.to_string(), "power": power.as_u16() }))
        }
        PowerCreepGlobalAction::Spawn { name, power_spawn_id, .. } => (
            "spawnPowerCreep",
            json!({ "name": name.as_str(), "powerSpawnId": power_spawn_id.to_string() }),
        ),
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
            ("renamePowerCreep", json!({ "id": id.to_string(), "newName": name.as_str() }))
        }
    }
}

fn flag_to_oracle(action: &FlagAction) -> (&'static str, Value) {
    match action {
        FlagAction::Create { room, pos, name, color, secondary_color } => (
            "createFlag",
            json!({
                "roomName": room.to_string(),
                "x": pos.x(),
                "y": pos.y(),
                "flagName": name.as_ref().map(ToString::to_string),
                "color": color.as_u8(),
                "secondaryColor": secondary_color.as_u8(),
            }),
        ),
        FlagAction::Remove { name } => ("removeFlag", json!({ "name": name.as_str() })),
        FlagAction::SetPosition { name, room, pos } => (
            "setFlagPosition",
            json!({ "name": name.as_str(), "roomName": room.to_string(), "x": pos.x(), "y": pos.y() }),
        ),
        FlagAction::SetColor { name, color, secondary_color } => (
            "setFlagColor",
            json!({
                "name": name.as_str(),
                "color": color.as_u8(),
                "secondaryColor": secondary_color.as_u8(),
            }),
        ),
    }
}

pub(crate) fn global_intent_to_oracle(user: UserId, intent: &GlobalIntent) -> Value {
    let action = match intent {
        GlobalIntent::Market(action) => action,
        GlobalIntent::PowerCreep(action) => {
            let (method, payload) = power_creep_global_to_oracle(action);
            return json!({ "user": uid_str(user), "method": method, "payload": payload });
        }
        GlobalIntent::Flag(action) => {
            let (method, payload) = flag_to_oracle(action);
            return json!({ "user": uid_str(user), "method": method, "payload": payload });
        }
    };
    let (method, payload) = match action {
        MarketAction::CreateOrder {
            order_type,
            resource_type,
            price_milli,
            total_amount,
            room_name,
        } => (
            "createOrder",
            json!({
                "type": simd_json::serde::to_owned_value(order_type).unwrap(),
                "resourceType": simd_json::serde::to_owned_value(resource_type).unwrap(),
                "price": (*price_milli as f64) / 1000.0,
                "totalAmount": total_amount,
                "roomName": room_name.map(|r| r.to_string()),
            }),
        ),
        MarketAction::CancelOrder(id) => ("cancelOrder", json!({ "orderId": id.to_string() })),
        MarketAction::ChangeOrderPrice { order_id, new_price_milli } => (
            "changeOrderPrice",
            json!({
                "orderId": order_id.to_string(),
                "newPrice": (*new_price_milli as f64) / 1000.0,
            }),
        ),
        MarketAction::ExtendOrder { order_id, add_amount } => {
            ("extendOrder", json!({ "orderId": order_id.to_string(), "addAmount": add_amount }))
        }
        MarketAction::Deal { order_id, amount, target_room } => (
            "deal",
            json!({
                "orderId": order_id.to_string(),
                "amount": amount,
                "targetRoomName": target_room.map(|r| r.to_string()),
            }),
        ),
    };
    json!({ "user": uid_str(user), "method": method, "payload": payload })
}

/// One tick of a several-room world: each room's intents, then the global ones.
#[derive(Clone, Default)]
pub(crate) struct WorldTick {
    pub room: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub global: Vec<(UserId, GlobalIntent)>,
}

/// Official cooldowns are wall-clock (docs/DIVERGENCES.md §1): a tick cooldown still running
/// becomes one far in the future, and an expired one zero.
const FAR_FUTURE_MS: u64 = 9_999_999_999_999;

fn account_to_oracle(a: &PowerCreepAccount, time: u32) -> Value {
    let pending = |t: Option<u32>| match t {
        None => Value::null(),
        Some(t) if t <= time => json!(0),
        Some(_) => json!(FAR_FUTURE_MS),
    };
    let mut doc = json!({
        "_id": a.id.to_string(),
        "user": uid_str(a.owner),
        "name": a.name.as_str(),
        "className": a.class.screeps_name(),
        "level": a.level,
        "hitsMax": a.hits_max,
        "store": {},
        "storeCapacity": a.store_capacity,
        "powers": powers_to_json(&a.powers),
        "spawnCooldownTime": pending(a.spawn_cooldown_time),
        "shard": a.room.map_or(Value::null(), |_| json!("shard0")),
    });
    if a.delete_time.is_some() {
        doc.insert("deleteTime", FAR_FUTURE_MS).unwrap();
    }
    doc
}

/// An account as both sides can state it: cooldowns only as spawned, ready or waiting.
fn account_state(doc: &Value, now_ms: Option<u64>) -> String {
    let cooldown = match doc.get("spawnCooldownTime") {
        None => "spawned",
        Some(v) if v.is_null() => "spawned",
        Some(v) => match (v.cast_f64(), now_ms) {
            (Some(t), Some(now)) if t > now as f64 => "waiting",
            (Some(t), None) if t > 0.0 => "waiting",
            _ => "ready",
        },
    };
    let levels: Map = doc.get("powers").and_then(Value::as_object).map_or_else(Map::new, |p| {
        p.iter()
            .filter_map(|(k, v)| {
                v.get("level")
                    .and_then(Value::as_u64)
                    .filter(|l| *l > 0)
                    .map(|l| (k.clone(), json!(l)))
            })
            .collect()
    });
    let deleting = doc.get("deleteTime").is_some_and(|d| !d.is_null() && d.cast_f64() != Some(0.0));
    canonical_json(&json!({
        "user": doc["user"].clone(),
        "name": doc["name"].clone(),
        "className": doc["className"].clone(),
        "level": doc["level"].clone(),
        "hitsMax": doc["hitsMax"].clone(),
        "storeCapacity": doc["storeCapacity"].clone(),
        "powers": Value::from(levels),
        "cooldown": cooldown,
        "deleting": deleting,
    }))
}

/// Official flags live in one `rooms.flags` document per room and user.
fn flags_to_oracle(world: &World) -> Vec<Value> {
    let mut docs: BTreeMap<(RoomName, UserId), Vec<String>> = BTreeMap::new();
    for f in world.flags.values() {
        docs.entry((f.room, f.owner)).or_default().push(format!(
            "{}~{}~{}~{}~{}",
            f.name,
            f.color.as_u8(),
            f.secondary_color.as_u8(),
            f.pos.x(),
            f.pos.y()
        ));
    }
    docs.into_iter()
        .map(|((room, user), data)| {
            json!({ "room": room.to_string(), "user": uid_str(user), "data": data.join("|") })
        })
        .collect()
}

fn flag_states(docs: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = docs
        .iter()
        .flat_map(|d| {
            let head =
                format!("{}@{}", d.get_str("user").unwrap_or(""), d.get_str("room").unwrap_or(""));
            d.get_str("data")
                .unwrap_or("")
                .split('|')
                .filter(|f| !f.is_empty())
                .map(move |f| format!("{head}:{f}"))
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out
}

pub(crate) fn run_world_oracle(world: &World, ticks: &[WorldTick]) -> Value {
    let mut users = Map::new();
    for (&uid, u) in &world.users {
        users.insert(
            uid_str(uid),
            json!({
                "_id": uid_str(uid),
                "username": u.username.as_str(),
                "gcl": u.gcl,
                "money": u.credits_milli,
                "power": u.power,
                "rooms": [],
            }),
        );
    }
    let objects: Vec<Value> = world.rooms.values().flat_map(live_room_objects).collect();
    let power_creeps: Vec<Value> =
        world.power_creeps.values().map(|a| account_to_oracle(a, world.time)).collect();
    let payload = json!({
        "userPowerCreeps": power_creeps,
        "flags": flags_to_oracle(world),
        "time": world.time,
        "rooms": world
            .rooms
            .iter()
            .map(|(name, room)| (name.to_string(), Value::from(room.terrain.to_screeps_str())))
            .collect::<Map>(),
        "users": Value::from(users),
        "objects": objects,
        "orders": orders_to_oracle(world),
        "ticks": ticks.iter().map(|t| json!({
            "roomIntents": t
                .room
                .iter()
                .map(|(name, batch)| {
                    let list: Vec<Value> = batch.iter().map(|(u, i)| intent_to_oracle(*u, i)).collect();
                    (name.to_string(), Value::from(list))
                })
                .collect::<Map>(),
            "globalIntents": t.global.iter().map(|(u, i)| global_intent_to_oracle(*u, i)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    let mut child = Command::new("node")
        .arg(world_step_script())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node oracle");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(simd_json::to_string(&payload).unwrap().as_bytes())
        .unwrap();
    let mut output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "oracle failed: {}", String::from_utf8_lossy(&output.stderr));
    simd_json::to_owned_value(&mut output.stdout).unwrap()
}

/// What no API reads apart: `interRoom` towards a room the shard does not have (global.js skips
/// it), a power creep's `fatigue` from a walk onto the edge, and a power's absent `cooldownTime`
/// (`upgradePowerCreep` adds powers without one), which reads as 0.
fn unseen_fields(mut o: Value) -> Value {
    if let Some(map) = o.as_object_mut() {
        map.remove("interRoom");
        if map.get("type").and_then(|t| t.as_str()) == Some("powerCreep") {
            map.remove("fatigue");
            if let Some(powers) = map.get_mut("powers").and_then(Value::as_object_mut) {
                for p in powers.values_mut().filter_map(Value::as_object_mut) {
                    p.entry("cooldownTime".into()).or_insert(Value::from(0));
                }
            }
        }
    }
    o
}

/// `None` when overtick and the official engine agree on every room's and the global phase's
/// codes, every room's full state, credits and orders.
pub(crate) fn world_parity_diff(initial: &World, ticks: &[WorldTick]) -> Option<String> {
    let oracle = run_world_oracle(initial, ticks);
    let mut world = initial.clone();
    let known: Vec<Value> =
        initial.rooms.values().flat_map(live_room_objects).map(|o| o["_id"].clone()).collect();
    for (i, tick) in ticks.iter().enumerate() {
        let room_intents = tick
            .room
            .iter()
            .map(|(name, batch)| (*name, as_runtime_sees(&world.rooms[name], batch)))
            .collect();
        let report = world.step_with_global(&room_intents, &tick.global);
        let oracle_tick = &oracle["ticks"][i];
        for name in tick.room.keys() {
            let rust: Vec<i64> = report
                .codes
                .get(name)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|c| i64::from(c.as_i8()))
                .collect();
            let official = oracle_tick["roomCodes"].get(name.to_string().as_str());
            if !codes_agree(&rust, official) {
                return Some(format!(
                    "tick {i} {name} codes diverged: rust={rust:?} oracle={official:?}"
                ));
            }
        }
        let rust: Vec<i64> = report.global_codes.iter().map(|c| i64::from(c.as_i8())).collect();
        let official = oracle_tick.get("globalCodes");
        if !codes_agree(&rust, official) {
            return Some(format!(
                "tick {i} global codes diverged: rust={rust:?} oracle={official:?}"
            ));
        }
    }

    let time = oracle["time"].as_u64().unwrap();
    let oracle_objs = oracle["objects"].as_array().unwrap();
    let mut diffs = Vec::new();
    for (name, room) in &world.rooms {
        let here: Vec<Value> = oracle_objs
            .iter()
            .filter(|o| o.get_str("room") == Some(name.to_string().as_str()))
            .cloned()
            .map(unseen_fields)
            .collect();
        diffs.extend(
            full_state_diffs(room, &here, time, &known).into_iter().map(|d| format!("{name} {d}")),
        );
    }
    for (&uid, u) in &world.users {
        let official = oracle["users"][uid_str(uid).as_str()]["money"].cast_f64();
        if official != Some(u.credits_milli as f64) {
            diffs.push(format!(
                "{} money: rust={} oracle={official:?}",
                uid_str(uid),
                u.credits_milli
            ));
        }
    }
    let mut rust_accounts: Vec<String> = world
        .power_creeps
        .values()
        .map(|a| account_state(&account_to_oracle(a, world.time), None))
        .collect();
    let now_ms = oracle["nowMs"].as_u64();
    let mut oracle_accounts: Vec<String> = oracle["userPowerCreeps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| account_state(d, now_ms))
        .collect();
    rust_accounts.sort();
    oracle_accounts.sort();
    if rust_accounts != oracle_accounts {
        diffs.push(format!("power creeps: rust={rust_accounts:?}\n oracle={oracle_accounts:?}"));
    }
    let rust_flags = flag_states(&flags_to_oracle(&world));
    let oracle_flags = flag_states(oracle["flags"].as_array().unwrap());
    if rust_flags != oracle_flags {
        diffs.push(format!("flags: rust={rust_flags:?}\n oracle={oracle_flags:?}"));
    }
    for (&uid, u) in &world.users {
        let official = oracle["users"][uid_str(uid).as_str()]["power"].cast_f64();
        if official.unwrap_or(0.0) != u.power as f64 {
            diffs.push(format!("{} power: rust={} oracle={official:?}", uid_str(uid), u.power));
        }
    }
    let mut rust_orders: Vec<String> = orders_to_oracle(&world).iter().map(order_state).collect();
    let mut oracle_orders: Vec<String> =
        oracle["orders"].as_array().unwrap().iter().map(order_state).collect();
    rust_orders.sort();
    oracle_orders.sort();
    if rust_orders != oracle_orders {
        diffs.push(format!("orders: rust={rust_orders:?}\n oracle={oracle_orders:?}"));
    }
    (!diffs.is_empty()).then(|| format!("full state diverged:\n{}", diffs.join("\n")))
}
