//! What `shim.js` reads of a snapshot. The rest it asks for: terrain, segments, terminals.

use std::{collections::BTreeMap, fmt::Write, ops::Not};

use overtick_engine::ruin_hits_max;
use overtick_types::{
    ConstructionSite, Creep, Deposit, DroppedResource, Effect, Flag, MarketHistoryEntry,
    MarketOrder, MarketTransaction, Mineral, Nuke, ObjId, Pos, PowerCreep, PowerCreepAccount,
    RoomEvent, RoomName, RoomState, RoomStatusInfo, Ruin, Source, Store, Structure, StructureData,
    StructureType, TickSnapshot, Tombstone, UserId, UserState,
};
use serde::Serialize;
use smallvec::SmallVec;
use smol_str::SmolStr;

#[derive(Serialize)]
struct Snapshot<'a> {
    time: u32,
    user: UserId,
    user_state: &'a Option<UserState>,
    rooms: BTreeMap<RoomName, Room<'a>>,
    orders: &'a [MarketOrder],
    transactions: &'a [MarketTransaction],
    power_creeps: &'a [PowerCreepAccount],
    flags: &'a [Flag],
    room_status: &'a BTreeMap<RoomName, RoomStatusInfo>,
    season12_score: u64,
    usernames: &'a BTreeMap<UserId, SmolStr>,
    my_construction_sites: &'a [(RoomName, ConstructionSite)],
    own_order: &'a [ObjId],
    market_history: &'a [MarketHistoryEntry],
}

#[derive(Serialize)]
struct Room<'a> {
    creeps: &'a [Creep],
    power_creeps: &'a [PowerCreep],
    structures: Vec<RoomStructure<'a>>,
    sources: &'a [Source],
    minerals: &'a [Mineral],
    deposits: &'a [Deposit],
    resources: &'a [DroppedResource],
    tombstones: &'a [Tombstone],
    ruins: Vec<RoomRuin<'a>>,
    sites: &'a [ConstructionSite],
    nukes: &'a [Nuke],
    effects: &'a BTreeMap<ObjId, SmallVec<[Effect; 2]>>,
    power_enabled: bool,
    events: &'a [RoomEvent],
}

impl<'a> From<&'a RoomState> for Room<'a> {
    fn from(room: &'a RoomState) -> Self {
        Self {
            creeps: &room.creeps,
            power_creeps: &room.power_creeps,
            structures: room.structures.iter().map(Into::into).collect(),
            sources: &room.sources,
            minerals: &room.minerals,
            deposits: &room.deposits,
            resources: &room.resources,
            tombstones: &room.tombstones,
            ruins: room.ruins.iter().map(Into::into).collect(),
            sites: &room.sites,
            nukes: &room.nukes,
            effects: &room.effects,
            power_enabled: room.power_enabled,
            events: &room.events,
        }
    }
}

#[derive(Serialize)]
struct RoomRuin<'a> {
    #[serde(flatten)]
    ruin: &'a Ruin,
    #[serde(skip_serializing_if = "Option::is_none")]
    hits_max: Option<u32>,
}

impl<'a> From<&'a Ruin> for RoomRuin<'a> {
    fn from(ruin: &'a Ruin) -> Self {
        Self { ruin, hits_max: ruin_hits_max(ruin) }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum RoomStructure<'a> {
    /// The type, id, tile, hits, most hits and decay of a road or wall: most of a snapshot.
    Short(StructureType, ObjId, Pos, u32, u32, Option<u32>),
    /// The same of a rampart, its owner, and whether it is public.
    Rampart(StructureType, ObjId, Pos, u32, u32, u32, Option<UserId>, bool),
    Other(OtherStructure<'a>),
}

/// Leaves out what most structures do not have.
#[derive(Serialize)]
struct OtherStructure<'a> {
    id: ObjId,
    pos: Pos,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<UserId>,
    hits: u32,
    hits_max: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<&'a Store>,
    #[serde(skip_serializing_if = "Not::not")]
    off: bool,
    data: &'a StructureData,
}

impl<'a> From<&'a Structure> for RoomStructure<'a> {
    fn from(structure: &'a Structure) -> Self {
        let &Structure { id, pos, owner, hits, hits_max, ref store, off, ref data } = structure;
        let kind = data.structure_type();
        match *data {
            StructureData::Road { next_decay_time } => {
                Self::Short(kind, id, pos, hits, hits_max, Some(next_decay_time))
            }
            StructureData::ConstructedWall { decay_time, .. } => {
                Self::Short(kind, id, pos, hits, hits_max, decay_time)
            }
            StructureData::Rampart { is_public, next_decay_time } => {
                Self::Rampart(kind, id, pos, hits, hits_max, next_decay_time, owner, is_public)
            }
            _ => {
                let store = Some(store).filter(|store| **store != Store::default());
                Self::Other(OtherStructure { id, pos, owner, hits, hits_max, store, off, data })
            }
        }
    }
}

pub(crate) fn snapshot_json(snapshot: &TickSnapshot) -> Result<String, simd_json::Error> {
    let json = simd_json::to_string(&Snapshot {
        time: snapshot.time,
        user: snapshot.user,
        user_state: &snapshot.user_state,
        rooms: snapshot.rooms.iter().map(|(&name, room)| (name, room.into())).collect(),
        orders: &snapshot.orders,
        transactions: &snapshot.transactions,
        power_creeps: &snapshot.power_creeps,
        flags: &snapshot.flags,
        room_status: &snapshot.room_status,
        season12_score: snapshot.season12_score,
        usernames: &snapshot.usernames,
        my_construction_sites: &snapshot.my_construction_sites,
        own_order: &snapshot.own_order,
        market_history: &snapshot.market_history,
    })?;
    Ok(ascii(json))
}

/// One other character, as in what a creep says, would make V8 hold and read all of it as UTF-16.
fn ascii(json: String) -> String {
    if json.is_ascii() {
        return json;
    }
    let mut out = String::with_capacity(json.len() + 256);
    for part in json.split_inclusive(|c: char| !c.is_ascii()) {
        let plain = part.trim_end_matches(|c: char| !c.is_ascii());
        out.push_str(plain);
        for unit in part[plain.len()..].encode_utf16() {
            let _ = write!(out, "\\u{unit:04x}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::ascii;

    #[test]
    fn other_characters_are_escaped() {
        let json = r#"{"é":"a🍊🍊b\n","c":"中文"}"#;
        let escaped = ascii(json.to_owned());
        assert_eq!(escaped, r#"{"\u00e9":"a\ud83c\udf4a\ud83c\udf4ab\n","c":"\u4e2d\u6587"}"#);
        let mut bytes = escaped.into_bytes();
        let value = simd_json::to_owned_value(&mut bytes).unwrap();
        assert_eq!(value, simd_json::to_owned_value(&mut json.to_owned().into_bytes()).unwrap());
    }
}
