//! The writer half of [`crate::screeps_json`]: a room as official `rooms.objects` documents.

use std::collections::BTreeMap;

use overtick_types::{
    Creep, Effect, EffectId, PowerCreep, ResourceType, RoomState, Ruin, Store, StoreCapacity,
    Structure, StructureData, StructureType, UserId,
    constants::{
        INVADER_CORE_CONTROLLER_DOWNGRADE, STRONGHOLD_DECAY_TICKS, STRONGHOLD_DEPLOY_TICKS,
    },
};
use simd_json::{OwnedValue as Value, StaticNode, json, owned::Object as Map, prelude::*};

type ObjectMap = BTreeMap<String, Value>;

/// Every object of `room` by its `_id`, without the `actionLog` only a running room has.
#[must_use]
pub fn room_objects(room: &RoomState) -> BTreeMap<String, Value> {
    let room_str = room.name.to_string();
    let mut out = ObjectMap::new();

    for src in &room.sources {
        let mut obj = json!({
            "_id": src.id.to_string(),
            "type": "source",
            "room": room_str,
            "x": src.pos.x(),
            "y": src.pos.y(),
            "energy": src.energy,
            "energyCapacity": src.energy_capacity,
        });
        if let Some(regen) = src.next_regeneration_time {
            let _ = obj.insert("nextRegenerationTime", regen);
        }
        out.insert(src.id.to_string(), obj);
    }

    for min in &room.minerals {
        let mut obj = json!({
            "_id": min.id.to_string(),
            "type": "mineral",
            "room": room_str,
            "x": min.pos.x(),
            "y": min.pos.y(),
            "mineralType": simd_json::serde::to_owned_value(min.mineral_type).unwrap_or(Value::Static(StaticNode::Null)),
            "mineralAmount": min.amount,
            "density": min.density,
        });
        if let Some(regen) = min.next_regeneration_time {
            let _ = obj.insert("nextRegenerationTime", regen);
        }
        out.insert(min.id.to_string(), obj);
    }

    for creep in &room.creeps {
        out.insert(creep.id.to_string(), serialize_creep(creep, &room_str));
    }

    for pc in &room.power_creeps {
        out.insert(pc.id.to_string(), serialize_power_creep(pc, &room_str));
    }

    for dep in &room.deposits {
        out.insert(
            dep.id.to_string(),
            json!({
                "_id": dep.id.to_string(),
                "type": "deposit",
                "room": room_str,
                "x": dep.pos.x(),
                "y": dep.pos.y(),
                "depositType": simd_json::serde::to_owned_value(dep.deposit_type).unwrap_or(Value::Static(StaticNode::Null)),
                "harvested": dep.harvested,
                "cooldownTime": dep.cooldown_time,
                "decayTime": dep.decay_time,
            }),
        );
    }

    for st in &room.structures {
        out.insert(st.id.to_string(), serialize_structure(st, &room_str, room.power_enabled));
    }

    serialize_ephemeral_objects(room, &room_str, &mut out);
    attach_effects(room, &mut out);
    out
}

fn attach_effects(room: &RoomState, out: &mut ObjectMap) {
    for (id, effects) in &room.effects {
        if effects.is_empty() {
            continue;
        }
        if let Some(obj) = out.get_mut(&id.to_string()) {
            let on_controller = obj.get("type").and_then(Value::as_str) == Some("controller");
            let list: Vec<Value> = effects.iter().map(|e| effect_json(e, on_controller)).collect();
            let _ = obj.insert("effects", Value::from(list));
            if let Some(collapse) = effects.iter().find(|e| e.id == EffectId::COLLAPSE_TIMER) {
                let _ = obj.insert("decayTime", collapse.end_time);
            }
        }
    }
}

/// Official effect documents: `usePower.js` (power, level), `stronghold.js` collapse timer,
/// `invader-core/upgradeController.js` controller invulnerability (no `power`), the backend's
/// deploying core.
fn effect_json(e: &Effect, on_controller: bool) -> Value {
    let mut entry = json!({ "effect": e.id.0, "endTime": e.end_time });
    if e.id.0 < 1000 {
        let _ = entry.insert("power", e.id.0);
        let _ = entry.insert("level", e.level);
    } else if e.id == EffectId::COLLAPSE_TIMER {
        let _ = entry.insert("power", e.id.0);
        let _ = entry.insert("duration", STRONGHOLD_DECAY_TICKS);
    } else if e.id == EffectId::INVULNERABILITY {
        if on_controller {
            let _ = entry.insert("duration", INVADER_CORE_CONTROLLER_DOWNGRADE);
        } else {
            // Only a deploying core is invulnerable, for the director's countdown.
            let _ = entry.insert("power", e.id.0);
            let _ = entry.insert("duration", STRONGHOLD_DEPLOY_TICKS);
        }
    }
    entry
}

fn serialize_power_creep(pc: &PowerCreep, room_str: &str) -> Value {
    let mut powers_map = Map::new();
    for (&pid, st) in &pc.powers {
        powers_map.insert(
            (pid as u16).to_string(),
            json!({ "level": st.level, "cooldownTime": st.cooldown_time }),
        );
    }
    let mut obj = json!({
        "_id": pc.id.to_string(),
        "type": "powerCreep",
        "room": room_str,
        "x": pc.pos.x(),
        "y": pc.pos.y(),
        "user": format_user_id(pc.owner),
        "name": pc.name,
        "className": pc.class.screeps_name(),
        "level": pc.level,
        "hits": pc.hits,
        "hitsMax": pc.hits_max,
        "ageTime": pc.age_time,
    });
    let _ = obj.insert("powers", Value::from(powers_map));
    attach_store_fields(&mut obj, &pc.store);
    obj
}

fn serialize_tombstone(tomb: &overtick_types::Tombstone, room_str: &str) -> Value {
    let mut obj = json!({
        "_id": tomb.id.to_string(),
        "type": "tombstone",
        "room": room_str,
        "x": tomb.pos.x(),
        "y": tomb.pos.y(),
        "user": format_user_id(tomb.creep_owner),
        "deathTime": tomb.death_time,
        "decayTime": tomb.decay_time,
    });
    let _ = obj.insert("store", serialize_store(&tomb.store));
    if let Some(ref pc) = tomb.power_creep {
        let mut powers_map = Map::new();
        for (&pid, st) in &pc.powers {
            powers_map.insert((pid as u16).to_string(), json!({ "level": st.level }));
        }
        let _ = obj.insert("powerCreepId", tomb.creep_id.to_string());
        let _ = obj.insert("powerCreepName", tomb.creep_name.as_str());
        let _ = obj.insert("powerCreepClassName", pc.class.screeps_name());
        let _ = obj.insert("powerCreepLevel", pc.level);
        if let Some(ttl) = tomb.creep_ticks_to_live {
            let _ = obj.insert("powerCreepTicksToLive", ttl);
        }
        let _ = obj.insert("powerCreepPowers", Value::from(powers_map));
        if let Some(ref saying) = tomb.creep_saying {
            let _ = obj.insert("powerCreepSaying", saying.as_str());
        }
    } else {
        let body: Vec<&str> = tomb.creep_body.iter().map(|b| b.screeps_name()).collect();
        let _ = obj.insert("creepId", tomb.creep_id.to_string());
        let _ = obj.insert("creepName", tomb.creep_name.as_str());
        if let Some(ttl) = tomb.creep_ticks_to_live {
            let _ = obj.insert("creepTicksToLive", ttl);
        }
        let _ = obj.insert("creepBody", body);
        if let Some(ref saying) = tomb.creep_saying {
            let _ = obj.insert("creepSaying", saying.as_str());
        }
    }
    obj
}

fn serialize_ephemeral_objects(room: &RoomState, room_str: &str, out: &mut ObjectMap) {
    for site in &room.sites {
        let mut obj = json!({
            "_id": site.id.to_string(),
            "type": "constructionSite",
            "room": room_str,
            "x": site.pos.x(),
            "y": site.pos.y(),
            "user": format_user_id(site.owner),
            "structureType": site.structure_type.screeps_name(),
            "progress": site.progress,
            "progressTotal": site.progress_total,
        });
        if let Some(ref name) = site.name {
            let _ = obj.insert("name", name.as_str());
        }
        out.insert(site.id.to_string(), obj);
    }
    for r in &room.resources {
        let res_key = resource_key(r.resource_type).unwrap_or_else(|| "energy".to_owned());
        let mut obj = json!({
            "_id": r.id.to_string(),
            "type": "energy",
            "room": room_str,
            "x": r.pos.x(),
            "y": r.pos.y(),
            "resourceType": res_key,
        });
        let _ = obj.insert(res_key, r.amount);
        out.insert(r.id.to_string(), obj);
    }
    for tomb in &room.tombstones {
        out.insert(tomb.id.to_string(), serialize_tombstone(tomb, room_str));
    }
    for ruin in &room.ruins {
        let mut st_obj = json!({
            "id": ruin.structure_id.to_string(),
            "type": ruin.structure_type.screeps_name(),
            "hits": 0,
        });
        if let Some(hits_max) = ruin_hits_max(ruin) {
            let _ = st_obj.insert("hitsMax", hits_max);
        }
        if let Some(uid) = ruin.structure_owner {
            let _ = st_obj.insert("user", format_user_id(uid));
        }
        let mut obj = json!({
            "_id": ruin.id.to_string(),
            "type": "ruin",
            "room": room_str,
            "x": ruin.pos.x(),
            "y": ruin.pos.y(),
            "destroyTime": ruin.destroy_time,
            "decayTime": ruin.decay_time,
        });
        let _ = obj.insert("structure", st_obj);
        let _ = obj.insert("store", serialize_store(&ruin.store));
        if let Some(uid) = ruin.structure_owner {
            let _ = obj.insert("user", format_user_id(uid));
        }
        out.insert(ruin.id.to_string(), obj);
    }
    for nuke in &room.nukes {
        out.insert(
            nuke.id.to_string(),
            json!({
                "_id": nuke.id.to_string(),
                "type": "nuke",
                "room": room_str,
                "x": nuke.pos.x(),
                "y": nuke.pos.y(),
                "launchRoomName": nuke.launch_room.to_string(),
                "landTime": nuke.land_time,
            }),
        );
    }
}

fn serialize_creep(c: &Creep, room_str: &str) -> Value {
    let body: Vec<Value> = c
        .body
        .iter()
        .map(|p| {
            let mut part = Map::new();
            part.insert("type".into(), p.kind.screeps_name().into());
            part.insert("hits".into(), p.hits.into());
            if let Some(boost) = p.boost.and_then(resource_key) {
                part.insert("boost".into(), boost.into());
            }
            Value::from(part)
        })
        .collect();
    let mut obj = json!({
        "_id": c.id.to_string(),
        "type": "creep",
        "room": room_str,
        "x": c.pos.x(),
        "y": c.pos.y(),
        "user": format_user_id(c.owner),
        "name": c.name,
        "hits": c.hits,
        "hitsMax": c.hits_max,
        "fatigue": c.fatigue,
        "spawning": c.spawning,
        "storeCapacity": c.store.capacity_for(ResourceType::Energy).unwrap_or(0),
    });
    // Built values go in whole: inside `json!` they would round-trip through serde.
    let _ = obj.insert("store", serialize_store(&c.store));
    let _ = obj.insert("body", Value::from(body));
    if let Some(age) = c.age_time {
        let _ = obj.insert("ageTime", age);
    }
    if let Some(sh) = c.stronghold_id {
        let _ = obj.insert("strongholdId", sh.to_string());
    }
    obj
}

/// `None` for a structure that had no hits, such as a neutral extractor. A rampart or wall can have
/// a real 0.
#[must_use]
pub fn ruin_hits_max(ruin: &Ruin) -> Option<u32> {
    let real = ruin.structure_hits_max > 0
        || matches!(ruin.structure_type, StructureType::Rampart | StructureType::ConstructedWall);
    real.then_some(ruin.structure_hits_max)
}

fn serialize_structure(s: &Structure, room_str: &str, power_enabled: bool) -> Value {
    let stype = s.structure_type();
    // A rampart or wall can have hits, but a `hits_max` of 0.
    let hitless = (s.hits, s.hits_max) == (0, 0)
        || matches!(s.data, StructureData::ConstructedWall { newbie_wall: true, .. });
    let mut obj = json!({
        "_id": s.id.to_string(),
        "type": stype.screeps_name(),
        "room": room_str,
        "x": s.pos.x(),
        "y": s.pos.y(),
    });
    if !hitless {
        let _ = obj.insert("hits", s.hits);
        let _ = obj.insert("hitsMax", s.hits_max);
        if s.owner.is_some() && stype.is_constructible() {
            let _ = obj.insert("off", s.off);
        }
    }
    if let Some(owner) = s.owner {
        let _ = obj.insert("user", format_user_id(owner));
    }
    if stype != overtick_types::StructureType::PowerBank {
        let always_store = matches!(
            stype,
            overtick_types::StructureType::Storage
                | overtick_types::StructureType::Terminal
                | overtick_types::StructureType::Factory
                | overtick_types::StructureType::Container
        );
        attach_store_fields_ex(&mut obj, &s.store, always_store);
    }
    attach_structure_fields(&mut obj, s, power_enabled);
    obj
}

fn attach_structure_fields(obj: &mut Value, s: &Structure, power_enabled: bool) {
    match &s.data {
        StructureData::Spawn { name, spawning } => {
            let _ = obj.insert("name", name.as_str());
            attach_spawning(obj, spawning.as_ref());
        }
        StructureData::Controller { .. } => {
            attach_controller_fields(obj, &s.data, power_enabled);
        }
        StructureData::Rampart { is_public, next_decay_time } => {
            let _ = obj.insert("isPublic", *is_public);
            let _ = obj.insert("nextDecayTime", *next_decay_time);
        }
        StructureData::Road { next_decay_time } | StructureData::Container { next_decay_time } => {
            let _ = obj.insert("nextDecayTime", *next_decay_time);
        }
        StructureData::Link { cooldown } | StructureData::Extractor { cooldown } => {
            let _ = obj.insert("cooldown", *cooldown);
        }
        StructureData::Lab { cooldown_time }
        | StructureData::Terminal { cooldown_time }
        | StructureData::Nuker { cooldown_time } => {
            let _ = obj.insert("cooldownTime", *cooldown_time);
        }
        StructureData::Factory { level, cooldown_time } => {
            if *level > 0 {
                let _ = obj.insert("level", *level);
            }
            let _ = obj.insert("cooldownTime", *cooldown_time);
        }
        _ => attach_special_structure_fields(obj, s),
    }
}

fn attach_special_structure_fields(obj: &mut Value, s: &Structure) {
    match &s.data {
        StructureData::KeeperLair { next_spawn_time: Some(t) } => {
            let _ = obj.insert("nextSpawnTime", *t);
        }
        StructureData::PowerBank { decay_time } => {
            let _ = obj.insert("store", serialize_store(&s.store));
            let _ = obj.insert("decayTime", *decay_time);
        }
        StructureData::ConstructedWall { decay_time, newbie_wall } => {
            if let Some(dt) = decay_time {
                let _ = obj.insert("decayTime", *dt);
            }
            if *newbie_wall {
                let _ = obj.insert("newbieWall", true);
            }
        }
        StructureData::Portal { destination_room, destination_pos, decay_time, unstable_time } => {
            let _ = obj.insert(
                "destination",
                json!({
                    "x": destination_pos.x(),
                    "y": destination_pos.y(),
                    "room": destination_room.to_string(),
                }),
            );
            if let Some(dt) = decay_time {
                let _ = obj.insert("decayTime", *dt);
            }
            if let Some(ut) = unstable_time {
                let _ = obj.insert("unstableDate", *ut);
            }
        }
        StructureData::TerminalNode { active } => {
            let _ = obj.insert("active", *active);
        }
        StructureData::InvaderCore { .. } => attach_invader_core_fields(obj, &s.data),
        _ => {}
    }
}

fn attach_spawning(obj: &mut Value, spawning: Option<&overtick_types::SpawningCreep>) {
    if let Some(sp) = spawning {
        let mut val = json!({
            "name": sp.name,
            "needTime": sp.need_time,
            "spawnTime": sp.spawn_time,
        });
        if !sp.directions.is_empty() {
            let dirs: Vec<u8> = sp.directions.iter().map(|d| *d as u8).collect();
            let _ = val.insert("directions", dirs);
        }
        let _ = obj.insert("spawning", val);
    }
}

fn attach_invader_core_fields(obj: &mut Value, data: &StructureData) {
    let StructureData::InvaderCore {
        level,
        deploy_time,
        template_name,
        deposit_type,
        spawning,
        stronghold_id,
        next_expand_time,
        ..
    } = data
    else {
        return;
    };
    let _ = obj.insert("level", *level);
    if let Some(dt) = deploy_time {
        let _ = obj.insert("deployTime", *dt);
    }
    if let Some(tpl) = template_name {
        let _ = obj.insert("templateName", tpl.as_str());
    }
    if let Some(dt) = deposit_type
        && let Some(key) = resource_key(*dt)
    {
        let _ = obj.insert("depositType", key);
    }
    if let Some(id) = stronghold_id {
        let _ = obj.insert("strongholdId", id.to_string());
    }
    if let Some(t) = next_expand_time {
        let _ = obj.insert("nextExpandTime", *t);
    }
    attach_spawning(obj, spawning.as_ref());
}

fn attach_controller_fields(obj: &mut Value, data: &StructureData, power_enabled: bool) {
    let StructureData::Controller {
        level,
        progress,
        downgrade_time,
        safe_mode,
        safe_mode_available,
        safe_mode_cooldown,
        upgrade_blocked,
        reservation,
        sign,
    } = data
    else {
        return;
    };
    let _ = obj.insert("level", *level);
    let _ = obj.insert("progress", *progress);
    let _ = obj.insert("safeModeAvailable", *safe_mode_available);
    let _ = obj.insert("isPowerEnabled", power_enabled);
    if let Some(dt) = downgrade_time {
        let _ = obj.insert("downgradeTime", *dt);
    }
    if let Some(sm) = safe_mode {
        let _ = obj.insert("safeMode", *sm);
    }
    if let Some(cd) = safe_mode_cooldown {
        let _ = obj.insert("safeModeCooldown", *cd);
    }
    if let Some(ub) = upgrade_blocked {
        let _ = obj.insert("upgradeBlocked", *ub);
    }
    if let Some(res) = reservation {
        let _ = obj.insert(
            "reservation",
            json!({ "user": format_user_id(res.user), "endTime": res.end_time }),
        );
    }
    if let Some(sg) = sign {
        let _ = obj.insert(
            "sign",
            json!({
                "user": format_user_id(sg.user),
                "text": sg.text,
                "time": sg.time,
                "datetime": sg.datetime_ms,
            }),
        );
    }
}

fn attach_store_fields(obj: &mut Value, store: &Store) {
    attach_store_fields_ex(obj, store, false);
}

fn attach_store_fields_ex(obj: &mut Value, store: &Store, always_general: bool) {
    match store.capacity_mode() {
        StoreCapacity::General(cap) if always_general || *cap > 0 || !store.is_empty() => {
            let _ = obj.insert("store", serialize_store(store));
            let _ = obj.insert("storeCapacity", *cap);
        }
        StoreCapacity::PerResource(caps) if !caps.is_empty() || !store.is_empty() => {
            let _ = obj.insert("store", serialize_store(store));
            let mut cap_map = Map::new();
            for &(res, cap) in caps {
                if let Some(k) = resource_key(res) {
                    cap_map.insert(k, json!(cap));
                }
            }
            let _ = obj.insert("storeCapacityResource", Value::from(cap_map));
        }
        StoreCapacity::Hybrid { total, per_resource } => {
            let _ = obj.insert("store", serialize_store(store));
            let _ = obj.insert("storeCapacity", *total);
            let mut cap_map = Map::new();
            for &(res, cap) in per_resource {
                if let Some(k) = resource_key(res) {
                    cap_map.insert(k, json!(cap));
                }
            }
            let _ = obj.insert("storeCapacityResource", Value::from(cap_map));
        }
        _ => {}
    }
}

fn resource_key(res: ResourceType) -> Option<String> {
    match simd_json::serde::to_owned_value(res) {
        Ok(Value::String(k)) => Some(k),
        _ => None,
    }
}

fn serialize_store(store: &Store) -> Value {
    let mut map = Map::new();
    for (res, amt) in store.iter() {
        if let Some(key) = resource_key(res) {
            map.insert(key, json!(amt));
        }
    }
    Value::from(map)
}

#[must_use]
pub fn format_user_id(user: UserId) -> String {
    if user == UserId::INVADER {
        "2".to_owned()
    } else if user == UserId::SOURCE_KEEPER {
        "3".to_owned()
    } else {
        format!("u{}", user.0)
    }
}

#[must_use]
pub fn parse_user_id(id: &str) -> Option<UserId> {
    match id {
        "2" => Some(UserId::INVADER),
        "3" => Some(UserId::SOURCE_KEEPER),
        other => other.strip_prefix('u').and_then(|s| s.parse::<u64>().ok()).map(UserId),
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::RoomName;

    use super::*;
    use crate::load_screeps_world_json;

    #[test]
    fn the_loader_reads_back_every_field_the_writer_writes() {
        let mut text = br#"{
            "time": 1000,
            "users": { "u1": "alice", "u7": "bob" },
            "rooms": [{ "name": "E1N1", "objects": [
                { "type": "controller", "x": 1, "y": 1, "user": "u1", "level": 4, "progress": 9, "downgradeTime": 5000, "safeMode": 1200, "safeModeAvailable": 2, "safeModeCooldown": 1300, "upgradeBlocked": 1100, "isPowerEnabled": true, "sign": { "user": "u7", "text": "hi", "time": 5, "datetime": 6000 } },
                { "type": "controller", "x": 2, "y": 1, "level": 0, "reservation": { "user": "u7", "endTime": 1400 } },
                { "type": "spawn", "x": 3, "y": 1, "user": "u1", "name": "S1", "off": true, "hits": 9, "hitsMax": 5000, "spawning": { "name": "c9", "needTime": 9, "spawnTime": 1005, "directions": [1, 4] }, "store": { "energy": 30 }, "storeCapacityResource": { "energy": 300 }, "effects": [{ "effect": 2, "power": 2, "level": 1, "endTime": 1050 }] },
                { "type": "extension", "x": 4, "y": 1, "user": "u1", "hits": 9, "hitsMax": 1000, "store": { "energy": 7 }, "storeCapacityResource": { "energy": 50 } },
                { "type": "road", "x": 5, "y": 1, "hits": 9, "hitsMax": 5000, "nextDecayTime": 1009 },
                { "type": "constructedWall", "x": 6, "y": 1, "hits": 9, "hitsMax": 300, "decayTime": 1009 },
                { "type": "rampart", "x": 7, "y": 1, "user": "u7", "hits": 9, "hitsMax": 300, "isPublic": true, "nextDecayTime": 1009 },
                { "type": "container", "x": 8, "y": 1, "hits": 9, "hitsMax": 2500, "nextDecayTime": 1009, "store": { "U": 5 }, "storeCapacity": 2000 },
                { "type": "link", "x": 9, "y": 1, "user": "u1", "hits": 9, "hitsMax": 1000, "cooldown": 4, "store": { "energy": 7 }, "storeCapacityResource": { "energy": 800 } },
                { "type": "extractor", "x": 10, "y": 1, "user": "u1", "hits": 9, "hitsMax": 500, "cooldown": 4 },
                { "type": "lab", "x": 11, "y": 1, "user": "u1", "hits": 9, "hitsMax": 500, "cooldownTime": 1009, "store": { "energy": 7, "X": 30 }, "storeCapacityResource": { "energy": 2000, "X": 3000 } },
                { "type": "terminal", "x": 12, "y": 1, "user": "u1", "hits": 9, "hitsMax": 3000, "cooldownTime": 1009, "store": { "energy": 7 }, "storeCapacity": 300000 },
                { "type": "terminal", "x": 30, "y": 1, "store": {}, "storeCapacity": 0 },
                { "type": "extractor", "x": 31, "y": 1, "cooldown": 0 },
                { "type": "rampart", "x": 32, "y": 1, "user": "u7", "hits": 9, "hitsMax": 0, "isPublic": false, "nextDecayTime": 1009 },
                { "type": "constructedWall", "x": 33, "y": 1, "hits": 9, "hitsMax": 0 },
                { "type": "factory", "x": 13, "y": 1, "user": "u1", "hits": 9, "hitsMax": 1000, "level": 2, "cooldownTime": 1009, "store": {}, "storeCapacity": 50000 },
                { "type": "nuker", "x": 14, "y": 1, "user": "u1", "hits": 9, "hitsMax": 1000, "cooldownTime": 1009, "store": { "G": 5 }, "storeCapacityResource": { "energy": 300000, "G": 5000 } },
                { "type": "keeperLair", "x": 15, "y": 1, "nextSpawnTime": 1009 },
                { "type": "powerBank", "x": 16, "y": 1, "hits": 9, "hitsMax": 2000000, "store": { "power": 700 }, "decayTime": 1009 },
                { "type": "portal", "x": 17, "y": 1, "destination": { "room": "E5N5", "x": 6, "y": 7 }, "decayTime": 1009 },
                { "type": "invaderCore", "x": 18, "y": 1, "user": "2", "hits": 9, "hitsMax": 100000, "level": 2, "deployTime": 1009, "templateName": "bunker2", "depositType": "metal", "nextExpandTime": 1100, "strongholdId": "5684fb83507f1f77bcf86cd7", "effects": [{ "effect": 1002, "power": 1002, "endTime": 5000, "duration": 75000 }] },
                { "type": "terminalNode", "x": 19, "y": 1, "active": true },
                { "type": "source", "x": 20, "y": 1, "energy": 25, "energyCapacity": 3000, "nextRegenerationTime": 1200 },
                { "type": "mineral", "x": 21, "y": 1, "mineralType": "H", "mineralAmount": 0, "density": 3, "nextRegenerationTime": 1200 },
                { "type": "deposit", "x": 22, "y": 1, "depositType": "mist", "harvested": 50, "cooldownTime": 1009, "decayTime": 9000 },
                { "type": "energy", "x": 23, "y": 1, "energy": 150, "resourceType": "energy" },
                { "type": "creep", "x": 24, "y": 1, "user": "u7", "name": "c1", "ageTime": 1500, "fatigue": 6, "hits": 140, "hitsMax": 200, "body": [{ "type": "work", "hits": 40, "boost": "UO" }, { "type": "move", "hits": 100 }], "store": { "energy": 20 }, "storeCapacity": 50 },
                { "type": "powerCreep", "x": 25, "y": 1, "user": "u1", "name": "op", "className": "operator", "level": 3, "hits": 9, "hitsMax": 4000, "ageTime": 1500, "powers": { "1": { "level": 2, "cooldownTime": 1009 } }, "store": { "ops": 5 }, "storeCapacity": 400 },
                { "type": "tombstone", "x": 26, "y": 1, "user": "u7", "deathTime": 990, "decayTime": 1009, "creepId": "507f1f77bcf86cd799439011", "creepName": "gone", "creepTicksToLive": 3, "creepBody": ["work", "move"], "store": { "energy": 5 } },
                { "type": "ruin", "x": 27, "y": 1, "destroyTime": 990, "decayTime": 1009, "structure": { "id": "507f1f77bcf86cd799439012", "type": "tower", "hits": 0, "hitsMax": 3000, "user": "u7" }, "store": { "energy": 5 } },
                { "type": "constructionSite", "x": 28, "y": 1, "user": "u1", "structureType": "spawn", "progress": 3, "progressTotal": 15000, "name": "S2" },
                { "type": "nuke", "x": 29, "y": 1, "landTime": 1009, "launchRoomName": "E2N2" }
            ] }]
        }"#.to_vec();
        let doc = simd_json::to_owned_value(&mut text).unwrap();
        let name: RoomName = "E1N1".parse().unwrap();
        let asked = doc["rooms"][0]["objects"].as_array().unwrap();
        let first = load_screeps_world_json(&doc).unwrap();
        let written = room_objects(&first.world.rooms[&name]);
        assert_eq!(written.len(), asked.len());
        for want in asked {
            let got = written.values().find(|o| o["x"] == want["x"]).unwrap();
            for (key, value) in want.as_object().unwrap() {
                if !matches!(key.as_str(), "user" | "sign" | "reservation" | "structure") {
                    assert_eq!(got.get(key.as_str()), Some(value), "{}.{key}", want["type"]);
                }
            }
            if want["type"] == "terminal" {
                assert_eq!(got.get("hits"), want.get("hits"), "an NPC terminal has none");
            }
        }

        let again = json!({
            "time": 1000,
            "users": { "u10": "alice", "u11": "bob" },
            "rooms": [{ "name": "E1N1", "objects": Value::from(written.values().cloned().collect::<Vec<_>>()) }]
        });
        let second = load_screeps_world_json(&again).unwrap();
        assert_eq!(room_objects(&second.world.rooms[&name]), written);
    }
}
