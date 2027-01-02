use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use overtick_engine::{format_user_id, room_objects};
use overtick_types::{Pos, RoomEvent, RoomName, RoomState, Terrain, UserId};
use overtick_wire::{TickFrame, record::decode_record_packet};
use serde_json::{Map, Value, json};

use crate::{
    BlackboxError,
    inspect::{EntityLabels, FrameDecoder},
    store::{load_tick_rows, read_terrain},
};

/// What the bridge writes as 0 or empty for a bot that opts out of it. The key is left out
/// instead: the engine and official code take a tick of 0 as long past.
const OPTIONAL: [&str; 7] = [
    "nextDecayTime",
    "decayTime",
    "deathTime",
    "destroyTime",
    "creepName",
    "creepBody",
    "structure",
];

fn is_placeholder(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.as_u64() == Some(0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.get("hitsMax").is_some_and(is_placeholder),
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub tick: u32,
    /// Empty: every room in sight.
    pub rooms: Vec<RoomName>,
    pub terrain_dir: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Export {
    /// Loads with `overtick_engine::load_screeps_world_str`.
    pub world: Value,
    pub rooms: usize,
    pub without_terrain: Vec<RoomName>,
    pub terrain_only: Vec<RoomName>,
    /// How many objects lack a field the recording left out, by `type.key`.
    pub left_out: BTreeMap<String, usize>,
    /// Obstacles of a type overtick does not know: the recording has only their positions.
    pub unknown_obstacles: Vec<(RoomName, Vec<Pos>)>,
    /// What happened on the tick before. A world file has no place for it.
    pub events: Vec<(RoomName, Vec<RoomEvent>)>,
}

/// The world as the bot saw it at `opts.tick`. Memory and segments never go in.
pub fn export_parquet(input: &Path, opts: &ExportOptions) -> Result<Export, BlackboxError> {
    let rows = load_tick_rows(input, Some(opts.tick), Some(opts.tick))?;
    if rows.last().is_none_or(|r| r.meta.tick != opts.tick) {
        return Err(BlackboxError::Msg(format!("t{} is not in the recording", opts.tick)));
    }
    let mut decoder = FrameDecoder::default();
    let mut last = None;
    for row in &rows {
        let pkt = decode_record_packet(&row.packet)?;
        last = decoder.decode_with_labels(&pkt, |frame, labels| {
            (pkt.tick == opts.tick).then(|| (frame.clone(), labels.clone()))
        })?;
    }
    let (frame, labels) = last.ok_or_else(|| BlackboxError::Msg("empty recording".into()))?;
    let terrain = |room| {
        decoder
            .terrains
            .get(&room)
            .cloned()
            .or_else(|| read_terrain(opts.terrain_dir.as_deref()?, room))
    };
    build_export(&frame, &labels, &opts.rooms, terrain)
}

fn build_export(
    frame: &TickFrame,
    labels: &EntityLabels,
    wanted: &[RoomName],
    terrain: impl Fn(RoomName) -> Option<Terrain>,
) -> Result<Export, BlackboxError> {
    let names: BTreeSet<RoomName> = if wanted.is_empty() {
        frame.rooms.keys().copied().collect()
    } else {
        wanted.iter().copied().collect()
    };
    let mut out = Export {
        world: Value::Null,
        rooms: 0,
        without_terrain: Vec::new(),
        terrain_only: Vec::new(),
        left_out: BTreeMap::new(),
        unknown_obstacles: Vec::new(),
        events: Vec::new(),
    };
    let (mut rooms, mut ring) = (Vec::new(), Vec::new());
    for name in names {
        let mut doc = Map::from_iter([("name".to_owned(), json!(name.to_string()))]);
        let terrain = terrain(name).map(|t| json!(t.to_screeps_str()));
        match (frame.rooms.get(&name), terrain) {
            (Some(room), terrain) => {
                match terrain {
                    Some(t) => drop(doc.insert("terrain".to_owned(), t)),
                    None => out.without_terrain.push(name),
                }
                doc.insert("objects".to_owned(), objects(room, &mut out.left_out)?);
                if !room.unknown_obstacles.is_empty() {
                    out.unknown_obstacles.push((name, room.unknown_obstacles.clone()));
                }
                out.events.push((name, room.events.clone()));
                rooms.push(doc);
            }
            (None, Some(t)) => {
                doc.insert("terrain".to_owned(), t);
                ring.push(doc);
                out.terrain_only.push(name);
            }
            (None, None) => {
                return Err(BlackboxError::Msg(format!(
                    "{name} was not in sight and its terrain is not known"
                )));
            }
        }
    }
    out.rooms = rooms.len();
    let me = frame.header.user;
    let state = frame.header.user_state.as_ref();
    let mut users: BTreeMap<UserId, &str> =
        labels.users.iter().map(|(&id, name)| (id, name.as_str())).collect();
    if let Some(state) = state {
        users.insert(me, &state.username);
    }
    out.world = json!({
        "time": frame.header.time,
        "username": users.get(&me),
        "userId": format_user_id(me),
        "gcl": state.map(|s| s.gcl),
        "users": users.iter().map(|(&id, name)| (format_user_id(id), json!(name))).collect::<Map<_, _>>(),
        "rooms": rooms,
        "terrain": ring,
    });
    Ok(out)
}

fn objects(
    room: &RoomState,
    left_out: &mut BTreeMap<String, usize>,
) -> Result<Value, BlackboxError> {
    let mut objects = Vec::new();
    for object in room_objects(room).values() {
        let mut object = serde_json::to_value(object)?;
        if let Some(fields) = object.as_object_mut() {
            for key in OPTIONAL {
                if fields.get(key).is_some_and(is_placeholder) {
                    fields.remove(key);
                    let kind = fields.get("type").and_then(Value::as_str).unwrap_or_default();
                    *left_out.entry(format!("{kind}.{key}")).or_default() += 1;
                }
            }
        }
        objects.push(object);
    }
    Ok(Value::Array(objects))
}

#[cfg(test)]
mod tests {
    use overtick_types::{
        BodyPartType, CpuInfo, Creep, ObjId, ResourceType, Store, Structure, StructureData,
        StructureType, Tombstone,
    };
    use overtick_wire::TickHeader;

    use super::*;

    fn structure(id: u64, data: StructureData) -> Structure {
        Structure {
            id: ObjId::from_u64(id),
            pos: Pos::new(20, 20).unwrap(),
            owner: None,
            hits: 4000,
            hits_max: 5000,
            store: Store::default(),
            off: false,
            data,
        }
    }

    #[test]
    fn exports_what_the_bot_saw_and_leaves_out_what_was_not_recorded() {
        let (me, foe) = (UserId(1), UserId(4));
        let name: RoomName = "E8N19".parse().unwrap();
        let ring: RoomName = "E8N20".parse().unwrap();
        let mut room = RoomState::empty(name, Terrain::plain());
        let mut tug = Creep::new(
            ObjId::from_u64(1),
            "tug",
            me,
            Pos::new(24, 18).unwrap(),
            &[BodyPartType::Carry, BodyPartType::Move],
        );
        tug.fatigue = 2;
        tug.age_time = Some(700);
        tug.store.add(ResourceType::Energy, 30);
        room.creeps.push(tug);
        room.structures.push(structure(2, StructureData::Road { next_decay_time: 0 }));
        room.structures.push(structure(3, StructureData::Container { next_decay_time: 650 }));
        room.tombstones.push(Tombstone {
            id: ObjId::from_u64(4),
            pos: Pos::new(9, 9).unwrap(),
            creep_id: ObjId::from_u64(5),
            creep_name: "".into(),
            creep_owner: foe,
            creep_body: vec![],
            creep_ticks_to_live: None,
            creep_saying: None,
            power_creep: None,
            death_time: 0,
            decay_time: 0,
            store: Store::default(),
        });
        let frame = TickFrame {
            header: TickHeader {
                time: 600,
                user: me,
                user_state: None,
                cpu: CpuInfo { limit: 20.0, tick_limit: 500.0, bucket: 10_000.0 },
                season12_score: 0,
                user_site_count: 0,
                channel_revs: [0; overtick_wire::CHANNEL_COUNT],
            },
            loaded_segment_ids: vec![],
            foreign_segment: None,
            rooms: [(name, room)].into(),
        };
        let mut labels = EntityLabels::default();
        labels.users.insert(foe, "Shibdib".into());

        let out = build_export(&frame, &labels, &[name, ring], |_| Some(Terrain::plain())).unwrap();
        assert_eq!(out.terrain_only, [ring]);
        assert_eq!(out.world["terrain"][0]["name"], "E8N20");
        let left: Vec<_> = out.left_out.keys().map(String::as_str).collect();
        assert_eq!(
            left,
            [
                "road.nextDecayTime",
                "tombstone.creepBody",
                "tombstone.creepName",
                "tombstone.deathTime",
                "tombstone.decayTime",
            ]
        );

        let text = out.world.to_string();
        let loaded = overtick_engine::load_screeps_world_str(&text).unwrap();
        assert_eq!(loaded.world.time, 600);
        let back = &loaded.world.rooms[&name];
        let tug = &back.creeps[0];
        assert_eq!((tug.pos, tug.fatigue, tug.age_time), (Pos::new(24, 18).unwrap(), 2, Some(700)));
        assert_eq!(tug.store.amount(ResourceType::Energy), 30);
        assert!(back.structures.iter().any(|s| {
            s.structure_type() == StructureType::Container
                && matches!(s.data, StructureData::Container { next_decay_time: 650 })
        }));
        assert_eq!(loaded.world.users[&back.tombstones[0].creep_owner].username, "Shibdib");

        let blind = build_export(&frame, &labels, &[ring], |_| None);
        assert!(blind.is_err_and(|e| e.to_string().contains("E8N20")));
        let no_terrain = build_export(&frame, &labels, &[], |_| None).unwrap();
        assert_eq!(no_terrain.without_terrain, [name]);
    }
}
