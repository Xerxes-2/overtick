use std::collections::BTreeMap;

use overtick_pathfinder::{
    CostMatrix, Goal, RoomDecision, SearchOpts, TerrainProvider, WorldPos, search,
};
use overtick_types::{
    BodyPart, BodyPartType, BoostAction, Creep, CreepAction, Effect, EffectId, EventKind,
    NPC_REUSE_PATH, ObjId, Pos, PowerCreep, PowerId, ResourceType, RoomEvent, RoomName,
    RoomStatusKind, SpawningCreep, Store, Structure, StructureData, StructureType, Terrain,
    TileTerrain, TowerAction, UserId,
    constants::{
        ATTACK_POWER, BODYPART_HITS, CARRY_CAPACITY, CONTAINER_HITS, HEAL_POWER,
        INVADER_CORE_CREEP_SPAWN_TIME, INVADER_CORE_EXPAND_TIME, INVADER_CORE_HITS,
        NUKE_DAMAGE_CENTER, NUKE_DAMAGE_SPLASH, NUKE_LAND_TIME, RAMPART_HITS_MAX,
        RANGED_ATTACK_POWER, ROAD_HITS, STRONGHOLD_DECAY_TICKS, STRONGHOLD_RAMPART_HITS,
        TOWER_CAPACITY, TOWER_ENERGY_COST, TOWER_HITS, TOWER_POWER_ATTACK, tower_effectiveness,
    },
};
use smallvec::SmallVec;

use crate::{
    processor::{
        combat::body_damage,
        intents::{CreepIntentSet, RoomIntentTable},
        movement::MovementPlanner,
        npc::{NpcMoves, closest_by_path, default_npc_matrix, flee_direction},
        spawn::{Standing, try_born_orphaned_creep},
        structures::{destroy_structure, reset_controller_after_core},
    },
    state::{RoomIdGen, RoomState, World, creation_order},
    worldgen::{RoomKind, SplitMix64, classify_room, mix64},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrongholdTile {
    pub structure_type: StructureType,
    pub dx: i8,
    pub dy: i8,
}

#[derive(Debug, Clone, Copy)]
pub struct StrongholdTemplate {
    pub name: &'static str,
    pub reward_level: u8,
    pub structures: &'static [StrongholdTile],
}

const fn tile(structure_type: StructureType, dx: i8, dy: i8) -> StrongholdTile {
    StrongholdTile { structure_type, dx, dy }
}

const BUNKER1_TILES: &[StrongholdTile] = &[
    tile(StructureType::InvaderCore, 0, 0),
    tile(StructureType::Rampart, 0, 0),
    tile(StructureType::Rampart, 1, 1),
    tile(StructureType::Tower, 1, 1),
    tile(StructureType::Road, 0, 1),
    tile(StructureType::Rampart, 0, 1),
    tile(StructureType::Container, 1, 0),
    tile(StructureType::Road, 1, 0),
    tile(StructureType::Rampart, 1, 0),
];

const BUNKER2_TILES: &[StrongholdTile] = &[
    tile(StructureType::InvaderCore, 0, 0),
    tile(StructureType::Rampart, 0, 0),
    tile(StructureType::Tower, 1, 1),
    tile(StructureType::Rampart, 1, 1),
    tile(StructureType::Tower, -1, -1),
    tile(StructureType::Rampart, -1, -1),
    tile(StructureType::Road, 0, -1),
    tile(StructureType::Rampart, 0, -1),
    tile(StructureType::Road, 1, -1),
    tile(StructureType::Rampart, 1, -1),
    tile(StructureType::Road, -1, 1),
    tile(StructureType::Rampart, -1, 1),
    tile(StructureType::Road, 0, 1),
    tile(StructureType::Rampart, 0, 1),
    tile(StructureType::Container, 1, 0),
    tile(StructureType::Road, 1, 0),
    tile(StructureType::Rampart, 1, 0),
    tile(StructureType::Container, -1, 0),
    tile(StructureType::Road, -1, 0),
    tile(StructureType::Rampart, -1, 0),
];

const BUNKER3_TILES: &[StrongholdTile] = &[
    tile(StructureType::InvaderCore, 0, 0),
    tile(StructureType::Rampart, 0, 0),
    tile(StructureType::Tower, 1, 1),
    tile(StructureType::Rampart, 1, 1),
    tile(StructureType::Tower, -1, -1),
    tile(StructureType::Rampart, -1, -1),
    tile(StructureType::Tower, -1, 1),
    tile(StructureType::Rampart, -1, 1),
    tile(StructureType::Road, -2, -1),
    tile(StructureType::Rampart, -2, -1),
    tile(StructureType::Road, 0, -1),
    tile(StructureType::Rampart, 0, -1),
    tile(StructureType::Road, -1, 0),
    tile(StructureType::Rampart, -1, 0),
    tile(StructureType::Road, 1, 0),
    tile(StructureType::Rampart, 1, 0),
    tile(StructureType::Road, -2, 1),
    tile(StructureType::Rampart, -2, 1),
    tile(StructureType::Road, 0, 1),
    tile(StructureType::Rampart, 0, 1),
    tile(StructureType::Road, -2, 2),
    tile(StructureType::Rampart, -2, 2),
    tile(StructureType::Road, -1, 2),
    tile(StructureType::Rampart, -1, 2),
    tile(StructureType::Road, 1, 2),
    tile(StructureType::Rampart, 1, 2),
    tile(StructureType::Container, 1, -1),
    tile(StructureType::Road, 1, -1),
    tile(StructureType::Rampart, 1, -1),
    tile(StructureType::Container, -2, 0),
    tile(StructureType::Road, -2, 0),
    tile(StructureType::Rampart, -2, 0),
    tile(StructureType::Container, 0, 2),
    tile(StructureType::Road, 0, 2),
    tile(StructureType::Rampart, 0, 2),
];

const BUNKER4_TILES: &[StrongholdTile] = &[
    tile(StructureType::InvaderCore, 0, 0),
    tile(StructureType::Rampart, 0, 0),
    tile(StructureType::Tower, 1, 1),
    tile(StructureType::Rampart, 1, 1),
    tile(StructureType::Tower, -1, -1),
    tile(StructureType::Rampart, -1, -1),
    tile(StructureType::Tower, -1, 1),
    tile(StructureType::Rampart, -1, 1),
    tile(StructureType::Tower, 1, -1),
    tile(StructureType::Rampart, 1, -1),
    tile(StructureType::Road, -2, -2),
    tile(StructureType::Rampart, -2, -2),
    tile(StructureType::Road, -1, -2),
    tile(StructureType::Rampart, -1, -2),
    tile(StructureType::Road, 1, -2),
    tile(StructureType::Rampart, 1, -2),
    tile(StructureType::Road, 2, -2),
    tile(StructureType::Rampart, 2, -2),
    tile(StructureType::Road, -2, -1),
    tile(StructureType::Rampart, -2, -1),
    tile(StructureType::Road, 0, -1),
    tile(StructureType::Rampart, 0, -1),
    tile(StructureType::Road, 2, -1),
    tile(StructureType::Rampart, 2, -1),
    tile(StructureType::Road, -1, 0),
    tile(StructureType::Rampart, -1, 0),
    tile(StructureType::Road, 1, 0),
    tile(StructureType::Rampart, 1, 0),
    tile(StructureType::Road, -2, 1),
    tile(StructureType::Rampart, -2, 1),
    tile(StructureType::Road, 0, 1),
    tile(StructureType::Rampart, 0, 1),
    tile(StructureType::Road, 2, 1),
    tile(StructureType::Rampart, 2, 1),
    tile(StructureType::Road, -2, 2),
    tile(StructureType::Rampart, -2, 2),
    tile(StructureType::Road, -1, 2),
    tile(StructureType::Rampart, -1, 2),
    tile(StructureType::Road, 1, 2),
    tile(StructureType::Rampart, 1, 2),
    tile(StructureType::Road, 2, 2),
    tile(StructureType::Rampart, 2, 2),
    tile(StructureType::Container, 2, 0),
    tile(StructureType::Road, 2, 0),
    tile(StructureType::Rampart, 2, 0),
    tile(StructureType::Container, -2, 0),
    tile(StructureType::Road, -2, 0),
    tile(StructureType::Rampart, -2, 0),
    tile(StructureType::Container, 0, 2),
    tile(StructureType::Road, 0, 2),
    tile(StructureType::Rampart, 0, 2),
    tile(StructureType::Container, 0, -2),
    tile(StructureType::Road, 0, -2),
    tile(StructureType::Rampart, 0, -2),
];

const BUNKER5_TILES: &[StrongholdTile] = &[
    tile(StructureType::InvaderCore, 0, 0),
    tile(StructureType::Rampart, 0, 0),
    tile(StructureType::Tower, 1, 1),
    tile(StructureType::Rampart, 1, 1),
    tile(StructureType::Tower, -1, -1),
    tile(StructureType::Rampart, -1, -1),
    tile(StructureType::Tower, -1, 1),
    tile(StructureType::Rampart, -1, 1),
    tile(StructureType::Tower, 1, -1),
    tile(StructureType::Rampart, 1, -1),
    tile(StructureType::Tower, 0, -2),
    tile(StructureType::Rampart, 0, -2),
    tile(StructureType::Tower, 0, 2),
    tile(StructureType::Rampart, 0, 2),
    tile(StructureType::Road, -2, -3),
    tile(StructureType::Rampart, -2, -3),
    tile(StructureType::Road, -1, -3),
    tile(StructureType::Rampart, -1, -3),
    tile(StructureType::Road, 0, -3),
    tile(StructureType::Rampart, 0, -3),
    tile(StructureType::Road, 1, -3),
    tile(StructureType::Rampart, 1, -3),
    tile(StructureType::Road, 2, -3),
    tile(StructureType::Rampart, 2, -3),
    tile(StructureType::Road, -3, -2),
    tile(StructureType::Rampart, -3, -2),
    tile(StructureType::Road, -1, -2),
    tile(StructureType::Rampart, -1, -2),
    tile(StructureType::Road, 1, -2),
    tile(StructureType::Rampart, 1, -2),
    tile(StructureType::Road, 3, -2),
    tile(StructureType::Rampart, 3, -2),
    tile(StructureType::Road, -3, -1),
    tile(StructureType::Rampart, -3, -1),
    tile(StructureType::Road, -2, -1),
    tile(StructureType::Rampart, -2, -1),
    tile(StructureType::Road, 0, -1),
    tile(StructureType::Rampart, 0, -1),
    tile(StructureType::Road, 2, -1),
    tile(StructureType::Rampart, 2, -1),
    tile(StructureType::Road, 3, -1),
    tile(StructureType::Rampart, 3, -1),
    tile(StructureType::Road, -3, 0),
    tile(StructureType::Rampart, -3, 0),
    tile(StructureType::Road, -2, 0),
    tile(StructureType::Rampart, -2, 0),
    tile(StructureType::Road, -1, 0),
    tile(StructureType::Rampart, -1, 0),
    tile(StructureType::Road, 1, 0),
    tile(StructureType::Rampart, 1, 0),
    tile(StructureType::Road, 2, 0),
    tile(StructureType::Rampart, 2, 0),
    tile(StructureType::Road, 3, 0),
    tile(StructureType::Rampart, 3, 0),
    tile(StructureType::Road, -3, 1),
    tile(StructureType::Rampart, -3, 1),
    tile(StructureType::Road, -2, 1),
    tile(StructureType::Rampart, -2, 1),
    tile(StructureType::Road, 0, 1),
    tile(StructureType::Rampart, 0, 1),
    tile(StructureType::Road, 2, 1),
    tile(StructureType::Rampart, 2, 1),
    tile(StructureType::Road, 3, 1),
    tile(StructureType::Rampart, 3, 1),
    tile(StructureType::Road, -3, 2),
    tile(StructureType::Rampart, -3, 2),
    tile(StructureType::Road, -1, 2),
    tile(StructureType::Rampart, -1, 2),
    tile(StructureType::Road, 1, 2),
    tile(StructureType::Rampart, 1, 2),
    tile(StructureType::Road, 3, 2),
    tile(StructureType::Rampart, 3, 2),
    tile(StructureType::Road, -2, 3),
    tile(StructureType::Rampart, -2, 3),
    tile(StructureType::Road, -1, 3),
    tile(StructureType::Rampart, -1, 3),
    tile(StructureType::Road, 0, 3),
    tile(StructureType::Rampart, 0, 3),
    tile(StructureType::Road, 1, 3),
    tile(StructureType::Rampart, 1, 3),
    tile(StructureType::Road, 2, 3),
    tile(StructureType::Rampart, 2, 3),
    tile(StructureType::Container, 2, 2),
    tile(StructureType::Road, 2, 2),
    tile(StructureType::Rampart, 2, 2),
    tile(StructureType::Container, -2, -2),
    tile(StructureType::Road, -2, -2),
    tile(StructureType::Rampart, -2, -2),
    tile(StructureType::Container, 2, -2),
    tile(StructureType::Road, 2, -2),
    tile(StructureType::Rampart, 2, -2),
    tile(StructureType::Container, -2, 2),
    tile(StructureType::Road, -2, 2),
    tile(StructureType::Rampart, -2, 2),
];

pub const STRONGHOLD_TEMPLATES: [StrongholdTemplate; 5] = [
    StrongholdTemplate { name: "bunker1", reward_level: 1, structures: BUNKER1_TILES },
    StrongholdTemplate { name: "bunker2", reward_level: 2, structures: BUNKER2_TILES },
    StrongholdTemplate { name: "bunker3", reward_level: 3, structures: BUNKER3_TILES },
    StrongholdTemplate { name: "bunker4", reward_level: 4, structures: BUNKER4_TILES },
    StrongholdTemplate { name: "bunker5", reward_level: 5, structures: BUNKER5_TILES },
];

const CORE_AMOUNTS: [u32; 6] = [0, 1_000, 16_000, 60_000, 400_000, 3_000_000];
const CORE_DENSITIES: [u32; 6] = [10, 220, 1_400, 5_100, 14_000, 31_500];
const CONTAINER_AMOUNTS: [u32; 6] = [0, 500, 4_000, 10_000, 50_000, 360_000];

const CONTAINER_REWARDS: &[(ResourceType, u32)] = &[
    (ResourceType::UtriumBar, 5),
    (ResourceType::LemergiumBar, 5),
    (ResourceType::ZynthiumBar, 5),
    (ResourceType::KeaniumBar, 5),
    (ResourceType::Oxidant, 5),
    (ResourceType::Reductant, 5),
    (ResourceType::Purifier, 5),
    (ResourceType::GhodiumMelt, 20),
    (ResourceType::Battery, 10),
    (ResourceType::Composite, 10),
    (ResourceType::Crystal, 15),
    (ResourceType::Liquid, 30),
];

#[must_use]
pub fn stronghold_template(name: &str) -> Option<&'static StrongholdTemplate> {
    STRONGHOLD_TEMPLATES.iter().find(|t| t.name == name)
}

#[must_use]
pub fn stronghold_template_for_level(level: u8) -> Option<&'static StrongholdTemplate> {
    let idx = usize::from(level).checked_sub(1)?;
    STRONGHOLD_TEMPLATES.get(idx)
}

/// Key order of official `strongholds.coreRewards`, sampled for a stronghold's `depositType`.
const DEPOSIT_TYPES: [ResourceType; 4] =
    [ResourceType::Silicon, ResourceType::Metal, ResourceType::Biomass, ResourceType::Mist];

/// `@screeps/storage` `db.js`: `depositTypes[(longitude+latitude)%4]` on the regex's string
/// captures, so the numbers are concatenated ("10"+"9" = 109), not added.
#[must_use]
pub fn highway_deposit_type(room: RoomName) -> ResourceType {
    let axis = |v: i16| u64::from((if v < 0 { -(v + 1) } else { v }).unsigned_abs());
    let (lon, lat) = (axis(room.wx), axis(room.wy));
    let concatenated = lon * 10u64.pow(lat.checked_ilog10().unwrap_or(0) + 1) + lat;
    DEPOSIT_TYPES[(concatenated % 4) as usize]
}

/// Port of `@screeps/engine/src/utils.js::calcReward` with a seeded `Math.random`.
#[must_use]
pub fn calc_reward_store(
    rewards: &[(ResourceType, u32)],
    target_density: u32,
    items_limit: Option<usize>,
    seed: u64,
) -> Store {
    let mut rng = SplitMix64::new(seed);
    let mut order: Vec<usize> = (0..rewards.len()).collect();
    seeded_shuffle(&mut order, &mut rng);
    if let Some(limit) = items_limit {
        order.truncate(limit);
    }
    let mut store = Store::default();
    let Some((&last, head)) = order.split_last() else {
        return store;
    };
    let target = f64::from(target_density);
    let mut current = 0.0;
    let add = |store: &mut Store, idx: usize, count: f64| {
        let count = count.max(0.0) as u32;
        if count > 0 {
            store.add_unchecked(rewards[idx].0, count);
        }
        f64::from(count) * f64::from(rewards[idx].1)
    };
    for &idx in head {
        let density = f64::from(rewards[idx].1.max(1));
        current += add(&mut store, idx, js_round(rng.next_f64() * (target - current) / density));
    }
    let density = f64::from(rewards[last].1.max(1));
    add(&mut store, last, js_round((target - current) / density));
    store
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

#[must_use]
pub fn core_reward_store(deposit_type: ResourceType, level: u8, seed: u64) -> Store {
    let lvl = usize::from(level.min(5));
    if lvl == 0 {
        return Store::default();
    }
    let chain = match deposit_type {
        ResourceType::Silicon => [
            ResourceType::Wire,
            ResourceType::Switch,
            ResourceType::Transistor,
            ResourceType::Microchip,
            ResourceType::Circuit,
            ResourceType::Device,
        ],
        ResourceType::Metal => [
            ResourceType::Alloy,
            ResourceType::Tube,
            ResourceType::Fixtures,
            ResourceType::Frame,
            ResourceType::Hydraulics,
            ResourceType::Machine,
        ],
        ResourceType::Biomass => [
            ResourceType::Cell,
            ResourceType::Phlegm,
            ResourceType::Tissue,
            ResourceType::Muscle,
            ResourceType::Organoid,
            ResourceType::Organism,
        ],
        _ => [
            ResourceType::Condensate,
            ResourceType::Concentrate,
            ResourceType::Extract,
            ResourceType::Spirit,
            ResourceType::Emanation,
            ResourceType::Essence,
        ],
    };
    let pairs: Vec<(ResourceType, u32)> =
        chain.iter().take(lvl + 1).copied().zip(CORE_DENSITIES.iter().copied()).collect();
    calc_reward_store(&pairs, CORE_AMOUNTS[lvl], None, seed)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StrongholdError {
    #[error("stronghold level must be 1..=5, got {0}")]
    InvalidLevel(u8),
    #[error("room {0} not found")]
    RoomNotFound(RoomName),
    #[error("no valid footprint for {template} in {room}")]
    NoValidFootprint { template: &'static str, room: RoomName },
    #[error("room {0} is occupied")]
    RoomOccupied(RoomName),
}

/// Official `spawnStronghold` rejects rooms whose controller is owned or reserved by another user.
fn check_room_free(room: &RoomState) -> Result<(), StrongholdError> {
    let occupied = room.controller().is_some_and(|c| {
        c.owner.is_some()
            || matches!(&c.data, StructureData::Controller { reservation: Some(r), .. }
                if r.user != UserId::INVADER)
    });
    if occupied { Err(StrongholdError::RoomOccupied(room.name)) } else { Ok(()) }
}

/// Spawns a Stronghold (`bunker1..5`) in `room` at a valid open footprint.
/// If `deploy_delay` is `Some(d)` with `d > 0`, places a deploying `InvaderCore` with
/// `EFFECT_INVULNERABILITY` until `world.time + d`; otherwise deploys all bunker structures immediately.
pub fn spawn_stronghold(
    world: &mut World,
    room_name: RoomName,
    level: u8,
    deploy_delay: Option<u32>,
    seed: u64,
) -> Result<ObjId, StrongholdError> {
    let tpl = stronghold_template_for_level(level).ok_or(StrongholdError::InvalidLevel(level))?;
    let room = world.rooms.get(&room_name).ok_or(StrongholdError::RoomNotFound(room_name))?;
    check_room_free(room)?;
    let center = find_stronghold_center(room, tpl, seed ^ u64::from(world.time))
        .ok_or(StrongholdError::NoValidFootprint { template: tpl.name, room: room_name })?;
    place_stronghold(world, room_name, tpl, center, deploy_delay, seed)
}

/// Official `spawnStronghold` without a template: uniform over the templates that fit the room.
pub fn spawn_random_stronghold(
    world: &mut World,
    room_name: RoomName,
    deploy_delay: u32,
    seed: u64,
) -> Result<ObjId, StrongholdError> {
    let room = world.rooms.get(&room_name).ok_or(StrongholdError::RoomNotFound(room_name))?;
    check_room_free(room)?;
    let fits: Vec<(&'static StrongholdTemplate, Pos)> = STRONGHOLD_TEMPLATES
        .iter()
        .filter_map(|tpl| {
            find_stronghold_center(room, tpl, seed ^ u64::from(world.time)).map(|c| (tpl, c))
        })
        .collect();
    if fits.is_empty() {
        return Err(StrongholdError::NoValidFootprint { template: "any", room: room_name });
    }
    let (tpl, center) = fits[(mix64(seed ^ 0x7E3) % fits.len() as u64) as usize];
    place_stronghold(world, room_name, tpl, center, Some(deploy_delay), seed)
}

fn place_stronghold(
    world: &mut World,
    room_name: RoomName,
    tpl: &'static StrongholdTemplate,
    center: Pos,
    deploy_delay: Option<u32>,
    seed: u64,
) -> Result<ObjId, StrongholdError> {
    let time = world.time;
    let core_id = world.alloc_global_id(time);
    let deposit_type = DEPOSIT_TYPES[(mix64(seed ^ 0xDE9) % DEPOSIT_TYPES.len() as u64) as usize];
    let deploy_time = deploy_delay.filter(|&d| d > 0).map(|d| time + d);
    let level = tpl.reward_level;
    let next_expand_time = deploy_time.unwrap_or(time + 1)
        + INVADER_CORE_EXPAND_TIME.get(usize::from(level)).copied().unwrap_or(0);

    let deploy_ramparts: Vec<(ObjId, Pos)> = match deploy_time {
        Some(_) => tpl
            .structures
            .iter()
            .filter(|t| t.structure_type == StructureType::Rampart)
            .filter_map(|t| offset_pos(center, t.dx, t.dy))
            .map(|pos| (world.alloc_global_id(time), pos))
            .collect(),
        None => Vec::new(),
    };
    let Some(room) = world.rooms.get_mut(&room_name) else {
        return Err(StrongholdError::RoomNotFound(room_name));
    };
    room.structures.push(Structure {
        id: core_id,
        pos: center,
        owner: Some(UserId::INVADER),
        hits: INVADER_CORE_HITS,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level,
            deploy_time,
            template_name: Some(tpl.name.into()),
            deposit_type: Some(deposit_type),
            spawning: None,
            stronghold_id: Some(core_id),
            next_expand_time: Some(next_expand_time),
        },
    });
    take_over_controller(room, deploy_time.unwrap_or(time + 1));
    if let Some(dt) = deploy_time {
        let invulnerable = Effect { id: EffectId::INVULNERABILITY, level: 0, end_time: dt };
        room.effects.insert(core_id, SmallVec::from_slice(&[invulnerable]));
        room.structures.extend(deploy_ramparts.into_iter().map(|(id, pos)| Structure {
            id,
            pos,
            owner: Some(UserId::INVADER),
            hits: 1,
            hits_max: 1,
            store: Store::default(),
            off: false,
            data: StructureData::Rampart { is_public: true, next_decay_time: dt },
        }));
    } else {
        let mut id_gen = RoomIdGen::new(room_name, time);
        deploy_stronghold_structures(room, &mut id_gen, core_id, center, tpl, time, seed);
    }
    world.active_rooms.insert(room_name);
    Ok(core_id)
}

/// Official `spawnStronghold` controller takeover, invulnerable until the deploy tick.
fn take_over_controller(room: &mut RoomState, deploy_time: u32) {
    let Some(ctrl) =
        room.structures.iter_mut().find(|s| s.structure_type() == StructureType::Controller)
    else {
        return;
    };
    ctrl.owner = Some(UserId::INVADER);
    if let StructureData::Controller { level, progress, downgrade_time, .. } = &mut ctrl.data {
        *level = 8;
        *progress = 0;
        *downgrade_time = Some(deploy_time);
    }
    let invulnerable = Effect { id: EffectId::INVULNERABILITY, level: 0, end_time: deploy_time };
    room.effects.insert(ctrl.id, SmallVec::from_slice(&[invulnerable]));
}

/// Official `_.sample` over every valid centre in 4..=44, with a seeded draw.
fn find_stronghold_center(room: &RoomState, tpl: &StrongholdTemplate, seed: u64) -> Option<Pos> {
    let spots: Vec<Pos> = (4..=44)
        .flat_map(|y| (4..=44).filter_map(move |x| Pos::new(x, y)))
        .filter(|&pos| footprint_clear(room, pos, tpl))
        .collect();
    let len = u64::try_from(spots.len()).ok().filter(|&n| n > 0)?;
    spots.get(usize::try_from(mix64(seed) % len).ok()?).copied()
}

fn footprint_clear(room: &RoomState, center: Pos, tpl: &StrongholdTemplate) -> bool {
    for tile in tpl.structures {
        let Some(pos) = offset_pos(center, tile.dx, tile.dy) else {
            return false;
        };
        if room.terrain.get(pos) == TileTerrain::Wall || holds_obstacle_or_rampart(room, pos) {
            return false;
        }
    }
    true
}

/// Official `spawnStronghold` rejects tiles holding a `rampart` or any `OBSTACLE_OBJECT_TYPES` object.
fn holds_obstacle_or_rampart(room: &RoomState, pos: Pos) -> bool {
    room.structures.iter().any(|s| {
        s.pos == pos
            && (s.structure_type().is_obstacle() || s.structure_type() == StructureType::Rampart)
    }) || room.creeps.iter().any(|c| c.pos == pos)
        || room.power_creeps.iter().any(|c| c.pos == pos)
        || room.sources.iter().any(|c| c.pos == pos)
        || room.minerals.iter().any(|c| c.pos == pos)
        || room.deposits.iter().any(|c| c.pos == pos)
}

fn offset_pos(center: Pos, dx: i8, dy: i8) -> Option<Pos> {
    let x = i16::from(center.x()) + i16::from(dx);
    let y = i16::from(center.y()) + i16::from(dy);
    if !(1..=48).contains(&x) || !(1..=48).contains(&y) {
        return None;
    }
    Pos::new(x as u8, y as u8)
}

/// Called when an `InvaderCore` has `deploy_time <= time + 1`; returns the deployed core's ID.
pub(crate) fn maybe_deploy_core(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    time: u32,
) -> Option<ObjId> {
    let due = room.structures.iter().find_map(|s| match &s.data {
        StructureData::InvaderCore { level, deploy_time: Some(dt), template_name, .. }
            if *dt <= time + 1 =>
        {
            let tpl = template_name
                .as_deref()
                .and_then(stronghold_template)
                .or_else(|| stronghold_template_for_level(*level));
            Some((s.id, s.pos, tpl))
        }
        _ => None,
    });
    let (core_id, center, Some(tpl)) = due? else {
        return None;
    };
    let seed = mix64(core_id.raw() as u64 ^ u64::from(time));
    if let Some(core) = room.structure_mut(core_id)
        && let StructureData::InvaderCore { deploy_time, .. } = &mut core.data
    {
        *deploy_time = None;
        core.hits = INVADER_CORE_HITS;
        core.hits_max = INVADER_CORE_HITS;
    }
    deploy_stronghold_structures(room, id_gen, core_id, center, tpl, time, seed);
    Some(core_id)
}

fn deploy_stronghold_structures(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    core_id: ObjId,
    center: Pos,
    tpl: &StrongholdTemplate,
    time: u32,
    seed: u64,
) {
    let decay_time = time + STRONGHOLD_DECAY_TICKS;
    // Official `stronghold.js:30-35` appends `EFFECT_COLLAPSE_TIMER` (no level) while leaving
    // `EFFECT_INVULNERABILITY` intact until it expires naturally after the deploy tick.
    let collapse = Effect { id: EffectId::COLLAPSE_TIMER, level: 0, end_time: decay_time };
    room.effects.entry(core_id).or_default().push(collapse);

    // Official deployStronghold removes Invader's own ramparts and clears objects on template tiles
    // without touching player ramparts elsewhere in the room.
    room.structures.retain(|s| {
        !(s.structure_type() == StructureType::Rampart && s.owner == Some(UserId::INVADER))
    });
    for tile in tpl.structures {
        if let Some(pos) = offset_pos(center, tile.dx, tile.dy) {
            clear_tile_for_stronghold(room, id_gen, pos, time);
        }
    }
    for (idx, tile) in tpl.structures.iter().enumerate() {
        if tile.structure_type == StructureType::InvaderCore {
            continue;
        }
        let Some(pos) = offset_pos(center, tile.dx, tile.dy) else {
            continue;
        };
        let sid = id_gen.alloc();
        let tile_seed = mix64(seed ^ (idx as u64));
        if let Some(s) = build_template_structure(
            sid,
            pos,
            tile.structure_type,
            tpl.reward_level,
            decay_time,
            tile_seed,
        ) {
            room.structures.push(s);
            room.effects.insert(sid, SmallVec::from_slice(&[collapse]));
        }
    }
}

enum Cleared {
    Structure,
    Creep,
    PowerCreep,
    Site,
}

fn clear_tile_for_stronghold(room: &mut RoomState, id_gen: &mut RoomIdGen, pos: Pos, time: u32) {
    // Official clears in creation order: a creep dying on a container newer than itself fills it
    // first, and the container's ruin then keeps what it held.
    let mut doomed: Vec<(ObjId, Cleared)> = room
        .structures
        .iter()
        .filter(|s| {
            s.pos == pos
                && s.owner != Some(UserId::INVADER)
                && s.structure_type().is_constructible()
        })
        .map(|s| (s.id, Cleared::Structure))
        .chain(
            room.creeps
                .iter()
                .filter(|c| c.pos == pos && c.stronghold_id.is_none())
                .map(|c| (c.id, Cleared::Creep)),
        )
        .chain(
            room.power_creeps.iter().filter(|c| c.pos == pos).map(|c| (c.id, Cleared::PowerCreep)),
        )
        .chain(room.sites.iter().filter(|c| c.pos == pos).map(|c| (c.id, Cleared::Site)))
        .collect();
    doomed.sort_by_key(|(id, _)| creation_order(*id));
    for (id, kind) in doomed {
        clear_object(room, id_gen, pos, time, id, kind);
    }
}

fn clear_object(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pos: Pos,
    time: u32,
    id: ObjId,
    kind: Cleared,
) {
    match kind {
        Cleared::Structure => destroy_structure(room, id_gen, id, time, false),
        Cleared::Creep => {
            if let Some(i) = room.creeps.iter().position(|c| c.id == id) {
                let creep = room.creeps.remove(i);
                let ttl = creep.age_time.map_or(0, |a| a.saturating_sub(time));
                crate::processor::combat::kill_creep(room, id_gen, creep, ttl, time);
            }
        }
        Cleared::PowerCreep => {
            if let Some(pc) = room.power_creeps.iter_mut().find(|c| c.id == id) {
                pc.hits = 0;
            }
        }
        Cleared::Site => {
            if let Some(i) = room.sites.iter().position(|c| c.id == id) {
                let site = room.sites.remove(i);
                if site.progress > 1 {
                    crate::processor::harvest::create_dropped_resource(
                        room,
                        id_gen,
                        pos,
                        ResourceType::Energy,
                        site.progress / 2,
                    );
                }
            }
        }
    }
}

fn build_template_structure(
    id: ObjId,
    pos: Pos,
    stype: StructureType,
    level: u8,
    decay_time: u32,
    seed: u64,
) -> Option<Structure> {
    let lvl = usize::from(level.min(5));
    match stype {
        StructureType::Rampart => Some(Structure {
            id,
            pos,
            owner: Some(UserId::INVADER),
            hits: STRONGHOLD_RAMPART_HITS[lvl],
            hits_max: RAMPART_HITS_MAX[8],
            store: Store::default(),
            off: false,
            data: StructureData::Rampart { is_public: false, next_decay_time: decay_time },
        }),
        StructureType::Tower => {
            let mut store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
            store.add(ResourceType::Energy, TOWER_CAPACITY);
            Some(Structure {
                id,
                pos,
                owner: Some(UserId::INVADER),
                hits: TOWER_HITS,
                hits_max: TOWER_HITS,
                store,
                off: false,
                data: StructureData::Tower,
            })
        }
        StructureType::Container => Some(Structure {
            id,
            pos,
            owner: None,
            hits: CONTAINER_HITS,
            hits_max: CONTAINER_HITS,
            store: calc_reward_store(CONTAINER_REWARDS, CONTAINER_AMOUNTS[lvl], Some(3), seed),
            off: false,
            data: StructureData::Container { next_decay_time: decay_time },
        }),
        StructureType::Road => Some(Structure {
            id,
            pos,
            owner: None,
            hits: ROAD_HITS,
            hits_max: ROAD_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::Road { next_decay_time: decay_time },
        }),
        _ => None,
    }
}

/// Official `invader-core/tick.js`: finishes spawning Stronghold defenders using the shared
/// `_born-creep` placement logic (`try_born_orphaned_creep`).
pub(crate) fn tick_stronghold_birth(room: &mut RoomState, planner: &MovementPlanner, time: u32) {
    let ready = room.structures.iter().find_map(|s| match &s.data {
        StructureData::InvaderCore { deploy_time: None, spawning: Some(sp), .. }
            if time + 1 >= sp.spawn_time =>
        {
            Some((s.id, s.pos, s.owner, sp.name.clone()))
        }
        _ => None,
    });
    let Some((core_id, core_pos, core_owner, name)) = ready else {
        return;
    };
    let standing = Standing { planner, moved: &[] };
    let born_ok = try_born_orphaned_creep(room, &standing, core_pos, core_owner, &name, time);
    if let Some(core) = room.structure_mut(core_id)
        && let StructureData::InvaderCore { spawning, .. } = &mut core.data
    {
        if born_ok {
            *spawning = None;
        } else if let Some(sp) = spawning.as_mut() {
            sp.spawn_time = time + 1;
        }
    }
}

/// Official `invader-core/create-creep.js`: starts spawning the next missing Stronghold defender
/// during the intent phase (inserting into `pending_creeps` to match `bulk.insert`).
pub(crate) fn maybe_start_defender_spawn(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_creeps: &mut Vec<Creep>,
    time: u32,
) {
    let Some((c_idx, core_id, core_pos, level)) =
        room.structures.iter().enumerate().find_map(|(i, s)| match s.data {
            StructureData::InvaderCore { level, deploy_time: None, spawning: None, .. }
                if level >= 2 =>
            {
                Some((i, s.id, s.pos, level))
            }
            _ => None,
        })
    else {
        return;
    };
    start_next_defender_spawn(room, id_gen, pending_creeps, c_idx, core_id, core_pos, level, time);
}

#[derive(Clone, Copy)]
enum DefenderKind {
    WeakMelee,
    FullMelee,
    BoostedMelee,
    BoostedRanger,
    FullBoostedMelee,
    FullBoostedRanger,
    Fortifier,
}

fn population_for_level(level: u8, core_id: ObjId) -> Vec<DefenderKind> {
    match level {
        2 => vec![DefenderKind::WeakMelee],
        3 => vec![DefenderKind::FullMelee, DefenderKind::FullMelee],
        4 => {
            let mut deck = vec![
                DefenderKind::Fortifier,
                DefenderKind::BoostedMelee,
                DefenderKind::BoostedMelee,
                DefenderKind::BoostedMelee,
                DefenderKind::BoostedMelee,
                DefenderKind::BoostedRanger,
                DefenderKind::BoostedRanger,
                DefenderKind::BoostedRanger,
            ];
            seeded_shuffle(&mut deck, &mut SplitMix64::new(core_id.raw() as u64 ^ 0xB4));
            deck.truncate(4);
            deck
        }
        5 => {
            let mut deck = vec![
                DefenderKind::Fortifier,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedMelee,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
                DefenderKind::FullBoostedRanger,
            ];
            seeded_shuffle(&mut deck, &mut SplitMix64::new(core_id.raw() as u64 ^ 0xB5));
            let mut pop = Vec::with_capacity(9);
            pop.push(DefenderKind::Fortifier);
            pop.extend_from_slice(&deck[..8]);
            pop
        }
        _ => Vec::new(),
    }
}

/// One `core.population` entry: official `creeps.js` body and behaviour names.
#[derive(Debug, Clone)]
pub struct StrongholdDefender {
    pub body_name: &'static str,
    pub behavior: &'static str,
    pub body: Vec<BodyPart>,
}

/// The defenders a deployed core of `level` keeps alive, as `defender{i}`.
#[must_use]
pub fn stronghold_population(level: u8, core_id: ObjId) -> Vec<StrongholdDefender> {
    population_for_level(level, core_id)
        .into_iter()
        .map(|kind| {
            let (body_name, behavior) = match kind {
                DefenderKind::WeakMelee => ("weakDefender", "simple-melee"),
                DefenderKind::FullMelee => ("fullDefender", "simple-melee"),
                DefenderKind::BoostedMelee => ("boostedDefender", "coordinated"),
                DefenderKind::BoostedRanger => ("boostedRanger", "coordinated"),
                DefenderKind::FullBoostedMelee => ("fullBoostedMelee", "coordinated"),
                DefenderKind::FullBoostedRanger => ("fullBoostedRanger", "coordinated"),
                DefenderKind::Fortifier => ("fortifier", "fortifier"),
            };
            StrongholdDefender { body_name, behavior, body: defender_body(kind) }
        })
        .collect()
}

fn seeded_shuffle<T>(slice: &mut [T], rng: &mut SplitMix64) {
    for i in (1..slice.len()).rev() {
        slice.swap(i, rng.below(i as u64 + 1) as usize);
    }
}

fn defender_body(kind: DefenderKind) -> Vec<BodyPart> {
    let push =
        |v: &mut Vec<BodyPart>, p: BodyPartType, count: usize, boost: Option<ResourceType>| {
            v.extend(std::iter::repeat_n(BodyPart { kind: p, hits: BODYPART_HITS, boost }, count));
        };
    let mut body = Vec::new();
    match kind {
        DefenderKind::Fortifier => {
            push(&mut body, BodyPartType::Work, 15, Some(ResourceType::CatalyzedLemergiumAcid));
            push(&mut body, BodyPartType::Carry, 15, None);
            push(&mut body, BodyPartType::Move, 15, None);
        }
        DefenderKind::WeakMelee => {
            push(&mut body, BodyPartType::Attack, 15, None);
            push(&mut body, BodyPartType::Move, 15, None);
        }
        DefenderKind::FullMelee => {
            push(&mut body, BodyPartType::Attack, 25, None);
            push(&mut body, BodyPartType::Move, 25, None);
        }
        DefenderKind::BoostedMelee => {
            push(&mut body, BodyPartType::Attack, 25, Some(ResourceType::UtriumAcid));
            push(&mut body, BodyPartType::Move, 25, None);
        }
        DefenderKind::BoostedRanger => {
            push(&mut body, BodyPartType::RangedAttack, 25, Some(ResourceType::KeaniumAlkalide));
            push(&mut body, BodyPartType::Move, 25, None);
        }
        DefenderKind::FullBoostedMelee => {
            push(&mut body, BodyPartType::Attack, 44, Some(ResourceType::CatalyzedUtriumAcid));
            push(&mut body, BodyPartType::Move, 6, Some(ResourceType::CatalyzedZynthiumAlkalide));
        }
        DefenderKind::FullBoostedRanger => {
            push(
                &mut body,
                BodyPartType::RangedAttack,
                44,
                Some(ResourceType::CatalyzedKeaniumAlkalide),
            );
            push(&mut body, BodyPartType::Move, 6, Some(ResourceType::CatalyzedZynthiumAlkalide));
        }
    }
    body
}

#[allow(clippy::too_many_arguments)]
fn start_next_defender_spawn(
    room: &mut RoomState,
    id_gen: &mut RoomIdGen,
    pending_creeps: &mut Vec<Creep>,
    c_idx: usize,
    core_id: ObjId,
    core_pos: Pos,
    level: u8,
    time: u32,
) {
    let pop = population_for_level(level, core_id);
    let missing = pop.iter().enumerate().find(|(i, _)| {
        let name = format!("defender{i}");
        !room.creeps.iter().any(|c| c.stronghold_id == Some(core_id) && c.name == name)
    });
    let Some((slot, &kind)) = missing else {
        return;
    };
    let spawn_per_part = INVADER_CORE_CREEP_SPAWN_TIME[usize::from(level.min(5))];
    if spawn_per_part == 0 {
        return;
    }
    let body = defender_body(kind);
    let need_time = spawn_per_part * (body.len() as u32);
    let hits_max = (body.len() as u32) * u32::from(BODYPART_HITS);
    let carry_cap =
        (body.iter().filter(|p| p.kind == BodyPartType::Carry).count() as u32) * CARRY_CAPACITY;
    let name = format!("defender{slot}");
    let decay_end = room
        .effects
        .get(&core_id)
        .and_then(|l| l.iter().find(|e| e.id == EffectId::COLLAPSE_TIMER))
        .map(|e| e.end_time);

    pending_creeps.push(Creep {
        id: id_gen.alloc(),
        name: name.clone().into(),
        owner: UserId::INVADER,
        pos: core_pos,
        body,
        hits: hits_max,
        hits_max,
        fatigue: 0,
        age_time: decay_end,
        spawning: true,
        store: Store::with_general_capacity(carry_cap),
        say: None,
        stronghold_id: Some(core_id),
        user_summoned: None,
    });
    if let StructureData::InvaderCore { spawning, .. } = &mut room.structures[c_idx].data {
        *spawning = Some(SpawningCreep {
            name: name.into(),
            need_time,
            spawn_time: time + need_time,
            directions: SmallVec::new(),
        });
    }
}

/// Refills undercharged Stronghold towers & fortifier creeps (official `invader-core/transfer.js`
/// which creates energy directly from the core and emits `EventKind::Transfer`).
pub(crate) fn tick_stronghold_refills(room: &mut RoomState, time: u32) {
    let Some((core_id, level)) = room.structures.iter().find_map(|s| match s.data {
        StructureData::InvaderCore { level, deploy_time: None, .. } if level >= 1 => {
            Some((s.id, level))
        }
        _ => None,
    }) else {
        return;
    };
    if refill_stronghold_tower(room, core_id, level, time) {
        return;
    }
    refill_stronghold_creep(room, core_id);
}

fn refill_stronghold_tower(room: &mut RoomState, core_id: ObjId, level: u8, time: u32) -> bool {
    let refill_mod = match level {
        1 => 100,
        2 => 10,
        3 => 3,
        _ => 1,
    };
    if !time.is_multiple_of(refill_mod) {
        return false;
    }
    let rampart_positions: Vec<Pos> = room
        .structures
        .iter()
        .filter(|s| {
            s.structure_type() == StructureType::Rampart && s.owner == Some(UserId::INVADER)
        })
        .map(|s| s.pos)
        .collect();
    let Some(t_idx) = room
        .structures
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.structure_type() == StructureType::Tower
                && s.owner == Some(UserId::INVADER)
                && s.store.amount(ResourceType::Energy) <= 2 * TOWER_ENERGY_COST
                && rampart_positions.contains(&s.pos)
        })
        .min_by_key(|(_, s)| s.store.amount(ResourceType::Energy))
        .map(|(i, _)| i)
    else {
        return false;
    };
    let target_id = room.structures[t_idx].id;
    let missing =
        TOWER_CAPACITY.saturating_sub(room.structures[t_idx].store.amount(ResourceType::Energy));
    if missing > 0 {
        room.structures[t_idx].store.add(ResourceType::Energy, missing);
        emit_core_transfer(room, core_id, target_id, missing);
    }
    true
}

/// Official `refillCreeps` reads each defender's stored `storeCapacity`; every Invader creep in
/// the room counts as a defender.
fn refill_stronghold_creep(room: &mut RoomState, core_id: ObjId) {
    let capacity = |c: &Creep| c.store.capacity_for(ResourceType::Energy).unwrap_or(0);
    let Some(c_idx) = room
        .creeps
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.owner == UserId::INVADER
                && !c.spawning
                && capacity(c) > 0
                && 2 * c.store.amount(ResourceType::Energy) <= capacity(c)
        })
        .min_by_key(|(_, c)| c.store.amount(ResourceType::Energy))
        .map(|(i, _)| i)
    else {
        return;
    };
    let creep = &mut room.creeps[c_idx];
    let (target_id, cap) = (creep.id, capacity(creep));
    let wanted = cap - creep.store.amount(ResourceType::Energy);
    let amount = wanted.min(cap.saturating_sub(creep.store.used()));
    if creep.store.used() == cap {
        return;
    }
    creep.store.add(ResourceType::Energy, amount);
    emit_core_transfer(room, core_id, target_id, amount);
}

fn emit_core_transfer(room: &mut RoomState, core_id: ObjId, target_id: ObjId, amount: u32) {
    room.events.push(RoomEvent {
        object_id: core_id,
        kind: EventKind::Transfer { target_id, resource_type: ResourceType::Energy, amount },
    });
}

/// Bits of the creep intent slots the core can fill.
fn core_slot(action: &CreepAction) -> u8 {
    match action {
        CreepAction::Attack(_) => 1,
        CreepAction::RangedAttack(_) => 2,
        CreepAction::RangedMassAttack => 4,
        CreepAction::Move(_) => 8,
        CreepAction::Repair(_) => 16,
        _ => 0,
    }
}

fn filled_core_slots(set: &CreepIntentSet) -> u8 {
    u8::from(set.attack.is_some())
        | u8::from(set.ranged_attack.is_some()) << 1
        | u8::from(set.ranged_mass_attack) << 2
        | u8::from(set.mv.is_some()) << 3
        | u8::from(set.repair.is_some()) << 4
}

/// Core-issued intents. Official `processor.js` merges them under a raid invader's own
/// (`_.assign(core, own)`), so the slots its AI already filled stay.
struct CoreIntents<'a> {
    room: &'a RoomState,
    time: u32,
    table: &'a mut RoomIntentTable,
    raid_slots: BTreeMap<ObjId, u8>,
    moves: &'a mut NpcMoves,
}

impl<'a> CoreIntents<'a> {
    fn new(room: &'a RoomState, moves: &'a mut NpcMoves, table: &'a mut RoomIntentTable) -> Self {
        let raid_slots = room
            .creeps
            .iter()
            .filter(|c| c.owner == UserId::INVADER && c.stronghold_id.is_none())
            .filter_map(|c| table.creeps.get(&c.id).map(|set| (c.id, filled_core_slots(set))))
            .collect();
        Self { room, time: moves.time, table, raid_slots, moves }
    }

    fn creep(&mut self, id: ObjId, action: &CreepAction) {
        if self.raid_slots.get(&id).is_some_and(|&m| m & core_slot(action) != 0) {
            return;
        }
        self.table.record_creep(UserId::INVADER, id, action, false);
    }

    fn tower(&mut self, id: ObjId, action: &TowerAction) {
        self.table.record_tower(UserId::INVADER, id, action);
    }

    /// Official `fake-runtime.js` `walkTo`: `moveTo`, then an idle same-owner creep ahead is
    /// ordered back into the walker's tile.
    fn walk_to(&mut self, creep: &Creep, target: Pos, range: u32, cm: &CostMatrix) {
        let room = self.room;
        let find = || find_path(room, creep.pos, target, range, cm);
        let Some(dir) = self.moves.move_to(creep, target, range, NPC_REUSE_PATH, find) else {
            return;
        };
        let ahead = creep
            .pos
            .step(dir)
            .and_then(|p| room.creeps.iter().find(|c| c.owner == creep.owner && c.pos == p));
        if let Some(ahead) = ahead
            && self.moves.is_idle(ahead.id)
        {
            self.creep(ahead.id, &CreepAction::Move(dir.opposite()));
            self.moves.pushed_back(ahead.id);
        }
        self.creep(creep.id, &CreepAction::Move(dir));
    }
}

/// Official `invader-core/pretick.js` + `stronghold.js` behaviours. `defenders` are all
/// non-spawning Invader creeps in the room, so raid invaders are commanded too.
pub(crate) fn run_stronghold_ai(
    room: &RoomState,
    moves: &mut NpcMoves,
    table: &mut RoomIntentTable,
    season12: bool,
) {
    let Some((core_id, core_pos, level, core_spawning)) =
        room.structures.iter().find_map(|s| match &s.data {
            StructureData::InvaderCore { level, deploy_time: None, spawning, .. } => {
                Some((s.id, s.pos, *level, spawning.is_some()))
            }
            _ => None,
        })
    else {
        return;
    };
    // Official bunker4/5 ignore hostiles that can't hurt them, from targeting through positioning;
    // Season 12 runs `@screeps/engine` 4.3, which has no such filter.
    let keep_harmless = level < 4 || season12;
    let mut hostiles: Vec<(ObjId, Pos)> = room
        .creeps
        .iter()
        .filter(|c| !c.spawning && !c.owner.is_npc() && (keep_harmless || is_dangerous_creep(c)))
        .map(|c| (c.id, c.pos))
        .chain(
            room.power_creeps
                .iter()
                .filter(|pc| !pc.owner.is_npc() && (keep_harmless || is_dangerous_power_creep(pc)))
                .map(|pc| (pc.id, pc.pos)),
        )
        .collect();
    // Official pretick collects them walking `roomObjects` in creation (id) order.
    hostiles.sort_unstable_by_key(|&(id, _)| id);
    let mut defenders: Vec<&Creep> =
        room.creeps.iter().filter(|c| !c.spawning && c.owner == UserId::INVADER).collect();
    defenders.sort_unstable_by_key(|c| c.id);
    let owned = |t: StructureType| {
        let mut v: Vec<&Structure> = room
            .structures
            .iter()
            .filter(|s| s.structure_type() == t && s.owner == Some(UserId::INVADER))
            .collect();
        v.sort_unstable_by_key(|s| s.id);
        v
    };
    let (towers, ramparts) = (owned(StructureType::Tower), owned(StructureType::Rampart));
    // Official `maintainPopulation` runs `defender{i}`'s behaviour in population order.
    let members: Vec<(DefenderKind, &Creep)> = population_for_level(level, core_id)
        .into_iter()
        .enumerate()
        .filter_map(|(i, kind)| {
            let name = format!("defender{i}");
            defenders.iter().find(|c| c.name == name).map(|&c| (kind, c))
        })
        .collect();

    let out = &mut CoreIntents::new(room, moves, table);
    let cm = path_matrix(room, &ramparts, !hostiles.is_empty());
    let spots = if level >= 4 {
        assign_defenders(&hostiles, &ramparts, &defenders)
    } else {
        BTreeMap::new()
    };
    for (kind, creep) in members {
        match kind {
            DefenderKind::WeakMelee | DefenderKind::FullMelee => {
                if !hostiles.is_empty() {
                    run_simple_melee(creep, &hostiles, &cm, out);
                }
            }
            DefenderKind::Fortifier => run_fortifier(level, creep, &ramparts, &cm, out),
            _ => run_coordinated(core_pos, core_spawning, &spots, &defenders, &cm, out),
        }
    }
    if level < 4 {
        focus_closest(core_pos, &hostiles, &defenders, &towers, out);
        return;
    }
    let busy_tower = run_towers_maintenance(&towers, &defenders, &ramparts, out);
    if season12 {
        focus_max(&hostiles, &defenders, &towers, busy_tower, out);
    } else {
        focus(&hostiles, &defenders, &towers, busy_tower, out);
    }
}

fn is_dangerous_creep(creep: &Creep) -> bool {
    creep.body.iter().any(|p| {
        p.hits > 0
            && matches!(
                p.kind,
                BodyPartType::Attack
                    | BodyPartType::RangedAttack
                    | BodyPartType::Work
                    | BodyPartType::Heal
            )
    })
}

fn is_dangerous_power_creep(pc: &PowerCreep) -> bool {
    pc.powers.get(&PowerId::DisruptTower).is_some_and(|p| p.level > 0)
}

fn has_part(creep: &Creep, kind: BodyPartType) -> bool {
    creep.body.iter().any(|p| p.kind == kind)
}

/// Official `creeps.js` `simple-melee`.
fn run_simple_melee(
    creep: &Creep,
    hostiles: &[(ObjId, Pos)],
    safe_cm: &CostMatrix,
    out: &mut CoreIntents<'_>,
) {
    let room = out.room;
    let search = |goals: &[Goal]| search_path(room, creep.pos, goals, safe_cm);
    let Some((target_id, target_pos)) = closest_by_path(room.name, creep.pos, hostiles, search)
    else {
        return;
    };
    if creep.pos.range_to(target_pos) <= 1 {
        out.creep(creep.id, &CreepAction::Attack(target_id));
    } else {
        out.walk_to(creep, target_pos, 0, safe_cm);
    }
}

fn attack_with_defenders(
    defenders: &[&Creep],
    target_id: ObjId,
    target_pos: Pos,
    out: &mut CoreIntents<'_>,
) {
    for d in defenders {
        if d.pos.range_to(target_pos) == 1 && has_part(d, BodyPartType::Attack) {
            out.creep(d.id, &CreepAction::Attack(target_id));
        }
    }
    for d in defenders {
        if d.pos.range_to(target_pos) <= 3 && has_part(d, BodyPartType::RangedAttack) {
            out.creep(d.id, &ranged_action(d, (target_id, target_pos)));
        }
    }
}

/// Official `focusClosest`: every tower and in-range defender hits the hostile nearest the core.
fn focus_closest(
    core_pos: Pos,
    hostiles: &[(ObjId, Pos)],
    defenders: &[&Creep],
    towers: &[&Structure],
    out: &mut CoreIntents<'_>,
) {
    let Some(&(target_id, target_pos)) = hostiles.iter().min_by_key(|(_, p)| p.range_to(core_pos))
    else {
        return;
    };
    for t in towers {
        out.tower(t.id, &TowerAction::Attack(target_id));
    }
    attack_with_defenders(defenders, target_id, target_pos, out);
}

/// Official `targeting.js`: rangers in reach of this many spread targets mass-attack.
const MASS_ATTACK_TARGETS: usize = 3;

/// Official `targeting.js` `pickRandom`, at the oracle's pinned `Math.random() = 0.5` roll
/// (docs/DIVERGENCES.md); the same roll zeroes `classify`'s estimate noise.
fn pick<T: Copy>(list: &[T]) -> Option<T> {
    list.get(list.len() / 2).copied()
}

fn active_towers(towers: &[&Structure], busy_tower: Option<ObjId>) -> Vec<(ObjId, Pos)> {
    towers
        .iter()
        .filter(|t| {
            Some(t.id) != busy_tower && t.store.amount(ResourceType::Energy) >= TOWER_ENERGY_COST
        })
        .map(|t| (t.id, t.pos))
        .collect()
}

/// `@screeps/engine` 4.3.4 `focusMax` (Season 12): every active tower and in-range defender hits
/// the hostile with the highest volley damage; `_.max` keeps the first hostile on a tie.
fn focus_max(
    hostiles: &[(ObjId, Pos)],
    defenders: &[&Creep],
    towers: &[&Structure],
    busy_tower: Option<ObjId>,
    out: &mut CoreIntents<'_>,
) {
    let active = active_towers(towers, busy_tower);
    let room = out.room;
    let mut best: Option<((ObjId, Pos), u32)> = None;
    for &hostile in hostiles {
        let damage = volley_damage(room, &active, defenders, hostile.1, out.time);
        if best.is_none_or(|(_, d)| damage > d) {
            best = Some((hostile, damage));
        }
    }
    let Some(((target_id, target_pos), _)) = best else {
        return;
    };
    for &(tid, _) in &active {
        out.tower(tid, &TowerAction::Attack(target_id));
    }
    attack_with_defenders(defenders, target_id, target_pos, out);
}

/// Official `targeting.js` `focus`: focus a hostile the volley kills (through its healers
/// first), else spread damage over them all.
fn focus(
    hostiles: &[(ObjId, Pos)],
    defenders: &[&Creep],
    towers: &[&Structure],
    busy_tower: Option<ObjId>,
    out: &mut CoreIntents<'_>,
) {
    let active = active_towers(towers, busy_tower);
    let room = out.room;
    let (mut dies_through_heal, mut dies_unhealed) = (Vec::new(), Vec::new());
    for &(id, pos) in hostiles {
        let volley = f64::from(volley_damage(room, &active, defenders, pos, out.time));
        let (damage, hits) = match room.creep(id) {
            Some(c) => (body_damage(c, volley), c.hits),
            None => (volley, room.power_creep(id).map_or(0, |pc| pc.hits)),
        };
        let hits = f64::from(hits);
        if damage - f64::from(max_heal(room, hostiles, pos)) >= hits {
            dies_through_heal.push((id, pos));
        } else if damage >= hits {
            dies_unhealed.push((id, pos));
        }
    }
    match pick(&dies_through_heal).or_else(|| pick(&dies_unhealed)) {
        Some(target) => focus_target(target, &active, defenders, hostiles, out),
        None => spread_damage(&active, defenders, hostiles, out),
    }
}

fn max_heal(room: &RoomState, hostiles: &[(ObjId, Pos)], pos: Pos) -> u32 {
    hostiles
        .iter()
        .filter(|(_, p)| p.range_to(pos) <= 1)
        .filter_map(|&(id, _)| room.creep(id))
        .map(|c| c.part_effectiveness(BodyPartType::Heal, BoostAction::Heal, HEAL_POWER, false))
        .sum()
}

fn ranged_action(d: &Creep, (id, pos): (ObjId, Pos)) -> CreepAction {
    if d.pos.range_to(pos) <= 1 {
        CreepAction::RangedMassAttack
    } else {
        CreepAction::RangedAttack(id)
    }
}

/// Official `targeting.js` order: every tower, then each defender's melee and ranged shot.
fn fire(
    tower_target: ObjId,
    towers: &[(ObjId, Pos)],
    defenders: &[&Creep],
    out: &mut CoreIntents<'_>,
    melee: impl Fn(&Creep) -> Option<ObjId>,
    ranged: impl Fn(&Creep) -> Option<CreepAction>,
) {
    for &(tid, _) in towers {
        out.tower(tid, &TowerAction::Attack(tower_target));
    }
    for &d in defenders {
        if has_part(d, BodyPartType::Attack)
            && let Some(id) = melee(d)
        {
            out.creep(d.id, &CreepAction::Attack(id));
        }
        if has_part(d, BodyPartType::RangedAttack)
            && let Some(act) = ranged(d)
        {
            out.creep(d.id, &act);
        }
    }
}

fn focus_target(
    (target_id, target_pos): (ObjId, Pos),
    towers: &[(ObjId, Pos)],
    defenders: &[&Creep],
    hostiles: &[(ObjId, Pos)],
    out: &mut CoreIntents<'_>,
) {
    let reach = |d: &Creep, r: u8| {
        if d.pos.range_to(target_pos) <= r {
            Some((target_id, target_pos))
        } else {
            hostiles
                .iter()
                .filter(|(_, p)| d.pos.range_to(*p) <= r)
                .min_by_key(|(_, p)| d.pos.range_to(*p))
                .copied()
        }
    };
    let melee = |d: &Creep| reach(d, 1).map(|(id, _)| id);
    let ranged = |d: &Creep| reach(d, 3).map(|t| ranged_action(d, t));
    fire(target_id, towers, defenders, out, melee, ranged);
}

fn spread_damage(
    towers: &[(ObjId, Pos)],
    defenders: &[&Creep],
    hostiles: &[(ObjId, Pos)],
    out: &mut CoreIntents<'_>,
) {
    let Some((tower_target, _)) = pick(hostiles) else {
        return;
    };
    let within = |d: &Creep, r: u8| -> Vec<(ObjId, Pos)> {
        hostiles.iter().filter(|(_, p)| d.pos.range_to(*p) <= r).copied().collect()
    };
    let melee = |d: &Creep| pick(&within(d, 1)).map(|(id, _)| id);
    let ranged = |d: &Creep| {
        let in_range = within(d, 3);
        if in_range.len() >= MASS_ATTACK_TARGETS {
            Some(CreepAction::RangedMassAttack)
        } else {
            pick(&in_range).map(|t| ranged_action(d, t))
        }
    };
    fire(tower_target, towers, defenders, out, melee, ranged);
}

/// Official `towersMaintenance`: the first tower (energy unchecked) heals a damaged defender on a
/// rampart, else repairs the first damaged stronghold road once any of them sits under a rampart
/// (official `stronghold.js` picks `_.first(damagedRoads)` where `protectedRoads` was meant).
fn run_towers_maintenance(
    towers: &[&Structure],
    defenders: &[&Creep],
    ramparts: &[&Structure],
    out: &mut CoreIntents<'_>,
) -> Option<ObjId> {
    let room = out.room;
    let tower = towers.first()?;
    let on_rampart = |pos: Pos| ramparts.iter().any(|r| r.pos == pos);
    if let Some(creep) = defenders.iter().find(|d| d.hits < d.hits_max && on_rampart(d.pos)) {
        out.tower(tower.id, &TowerAction::Heal(creep.id));
        return Some(tower.id);
    }
    // Deployed stronghold structures are the only roads carrying a collapse timer.
    let damaged_roads: Vec<&Structure> = room
        .structures
        .iter()
        .filter(|s| {
            s.structure_type() == StructureType::Road
                && s.hits < s.hits_max
                && room
                    .effects
                    .get(&s.id)
                    .is_some_and(|l| l.iter().any(|e| e.id == EffectId::COLLAPSE_TIMER))
        })
        .collect();
    if damaged_roads.iter().any(|r| on_rampart(r.pos)) {
        out.tower(tower.id, &TowerAction::Repair(damaged_roads[0].id));
        return Some(tower.id);
    }
    None
}

/// Official `assignDefenders`: rampart spots keyed `50 * x + y` (JS integer-key order).
fn assign_defenders(
    hostiles: &[(ObjId, Pos)],
    ramparts: &[&Structure],
    defenders: &[&Creep],
) -> BTreeMap<u16, ObjId> {
    let mut melee_spots: Vec<Pos> = Vec::new();
    let mut ranger_spots: Vec<Pos> = Vec::new();
    for &(_, h) in hostiles {
        for r in ramparts {
            if h.range_to(r.pos) <= 1 && !melee_spots.contains(&r.pos) {
                melee_spots.push(r.pos);
            }
            if h.range_to(r.pos) <= 3 && !ranger_spots.contains(&r.pos) {
                ranger_spots.push(r.pos);
            }
        }
    }
    ranger_spots.retain(|p| !melee_spots.contains(p));
    let ids_with = |kind| -> Vec<ObjId> {
        defenders.iter().filter(|d| has_part(d, kind)).map(|d| d.id).collect()
    };
    let mut spots = distribute(&melee_spots, &ids_with(BodyPartType::Attack));
    spots.extend(distribute(&ranger_spots, &ids_with(BodyPartType::RangedAttack)));
    spots
}

/// Official `defence.distribute`: greedily spreads agents over the highest-weight positions.
fn distribute(positions: &[Pos], agents: &[ObjId]) -> BTreeMap<u16, ObjId> {
    let mut weights: Vec<(Pos, i32)> = positions.iter().map(|&p| (p, 100)).collect();
    let mut result = BTreeMap::new();
    for &agent in agents.iter().take(positions.len()) {
        let mut best = 0;
        for (i, w) in weights.iter().enumerate() {
            if w.1 > weights[best].1 {
                best = i;
            }
        }
        let (place, _) = weights.remove(best);
        result.insert(50 * u16::from(place.x()) + u16::from(place.y()), agent);
        let size = weights.len() as i32;
        for w in &mut weights {
            w.1 -= (size - i32::from(w.0.range_to(place))).max(0);
        }
    }
    result
}

/// Official `creeps.js` `coordinated`: assigned defenders walk onto their spots; while the core
/// spawns, the first unassigned defender next to it steps away.
fn run_coordinated(
    core_pos: Pos,
    core_spawning: bool,
    spots: &BTreeMap<u16, ObjId>,
    defenders: &[&Creep],
    cm: &CostMatrix,
    out: &mut CoreIntents<'_>,
) {
    let room = out.room;
    let mut unassigned: Vec<&Creep> = defenders.to_vec();
    for (&key, &id) in spots {
        unassigned.retain(|c| c.id != id);
        let Some(creep) = room.creep(id) else {
            continue;
        };
        let Some(spot) = Pos::new((key / 50) as u8, (key % 50) as u8) else {
            continue;
        };
        out.walk_to(creep, spot, 0, cm);
    }
    if !core_spawning {
        return;
    }
    // Official `fakeRuntime.flee` drops its options, so the safe-matrix callback is never used.
    for creep in unassigned {
        if creep.pos.range_to(core_pos) == 1
            && let Some(dir) = flee_direction(room, UserId::INVADER, creep.pos, &[core_pos], 2)
        {
            out.creep(creep.id, &CreepAction::Move(dir));
            return;
        }
    }
}

fn volley_damage(
    room: &RoomState,
    towers: &[(ObjId, Pos)],
    defenders: &[&Creep],
    hpos: Pos,
    time: u32,
) -> u32 {
    let tower_dmg: u32 = towers
        .iter()
        .map(|&(tid, tp)| {
            let mut amt = f64::from(tower_effectiveness(TOWER_POWER_ATTACK, tp.range_to(hpos)));
            if let Some(effects) = room.effects.get(&tid) {
                for power in [PowerId::OperateTower, PowerId::DisruptTower] {
                    if let Some(eff) =
                        effects.iter().find(|e| e.id == power.effect_id() && e.end_time > time)
                    {
                        amt *= power.info().effect_for(eff.level);
                    }
                }
            }
            amt.floor() as u32
        })
        .sum();
    let def_dmg: u32 = defenders
        .iter()
        .map(|d| {
            let dist = d.pos.range_to(hpos);
            let mut dmg = 0u32;
            if dist <= 3 {
                dmg += d.part_effectiveness(
                    BodyPartType::RangedAttack,
                    BoostAction::RangedAttack,
                    RANGED_ATTACK_POWER,
                    false,
                );
            }
            if dist <= 1 {
                dmg += d.part_effectiveness(
                    BodyPartType::Attack,
                    BoostAction::Attack,
                    ATTACK_POWER,
                    false,
                );
            }
            dmg
        })
        .sum();
    tower_dmg + def_dmg
}

/// Official `antinuke` refreshes level-5 `hitsTarget` only on ticks divisible by 10, so the
/// goal reflects the nukes present at that tick.
pub fn rampart_hits_goal(room: &RoomState, level: u8, time: u32, pos: Pos) -> u32 {
    let mut goal = STRONGHOLD_RAMPART_HITS[usize::from(level.min(5))];
    if level < 5
        || room
            .structures
            .iter()
            .any(|s| s.pos == pos && s.structure_type() == StructureType::Container)
    {
        return goal;
    }
    let snapshot = time - time % 10;
    for nuke in &room.nukes {
        if nuke.land_time.saturating_sub(NUKE_LAND_TIME) >= snapshot || nuke.land_time < snapshot {
            continue;
        }
        let d = pos.range_to(nuke.pos);
        if d == 0 {
            goal = goal.saturating_add(NUKE_DAMAGE_CENTER);
        } else if d <= 2 {
            goal = goal.saturating_add(NUKE_DAMAGE_SPLASH);
        }
    }
    goal
}

/// Official `creeps.js` `fortifier`.
/// Official `creeps.js` `fortifier`.
fn run_fortifier(
    level: u8,
    def: &Creep,
    ramparts: &[&Structure],
    cm: &CostMatrix,
    out: &mut CoreIntents<'_>,
) {
    let room = out.room;
    if def.store.amount(ResourceType::Energy) == 0 {
        return;
    }
    let repair_ramparts: Vec<&Structure> = ramparts
        .iter()
        .copied()
        .filter(|r| r.hits < rampart_hits_goal(room, level, out.time, r.pos))
        .collect();
    let Some(&repair_target) = repair_ramparts.first() else {
        return;
    };
    if def.pos.range_to(repair_target.pos) <= 3 {
        out.creep(def.id, &CreepAction::Repair(repair_target.id));
        return;
    }
    out.walk_to(def, repair_target.pos, 3, cm);
    // Official `stronghold/creeps.js:89-92` repairs any damaged rampart in range while walking.
    if let Some(&near) = repair_ramparts.iter().find(|r| def.pos.range_to(r.pos) <= 3) {
        out.creep(def.id, &CreepAction::Repair(near.id));
    }
}

struct SingleTerrain<'a>(&'a RoomState);

impl TerrainProvider for SingleTerrain<'_> {
    fn terrain(&self, room: RoomName) -> Option<std::borrow::Cow<'_, Terrain>> {
        (room == self.0.name).then_some(std::borrow::Cow::Borrowed(&self.0.terrain))
    }
}

/// Official `defence.createSafeMatrixCallback` returns no callback without hostiles, leaving
/// `fake-runtime` on its default matrix.
fn path_matrix(room: &RoomState, ramparts: &[&Structure], has_hostiles: bool) -> CostMatrix {
    if has_hostiles {
        safe_matrix(room, ramparts)
    } else {
        default_npc_matrix(room, UserId::INVADER)
    }
}

fn safe_matrix(room: &RoomState, ramparts: &[&Structure]) -> CostMatrix {
    let mut cm = CostMatrix::new();
    for y in 0..50u8 {
        for x in 0..50u8 {
            if let Some(p) = Pos::new(x, y) {
                cm.set(p, CostMatrix::IMPASSABLE);
            }
        }
    }
    for r in ramparts {
        cm.set(r.pos, 1);
    }
    for s in &room.structures {
        if s.structure_type().is_obstacle() {
            cm.set(s.pos, CostMatrix::IMPASSABLE);
        }
    }
    for pos in room
        .power_creeps
        .iter()
        .map(|pc| pc.pos)
        .chain(room.sources.iter().map(|s| s.pos))
        .chain(room.minerals.iter().map(|m| m.pos))
        .chain(room.deposits.iter().map(|d| d.pos))
    {
        cm.set(pos, CostMatrix::IMPASSABLE);
    }
    cm
}

fn find_path(room: &RoomState, from: Pos, goal_pos: Pos, range: u32, cm: &CostMatrix) -> Vec<Pos> {
    search_path(room, from, &[Goal { pos: WorldPos::new(room.name, goal_pos), range }], cm)
}

/// Official `fake-runtime.js` `findPath` (roads not ignored: plain 2, swamp 10).
fn search_path(room: &RoomState, from: Pos, goals: &[Goal], cm: &CostMatrix) -> Vec<Pos> {
    let opts = SearchOpts { plain_cost: 2, swamp_cost: 10, max_rooms: 1, ..SearchOpts::default() };
    let res = search(WorldPos::new(room.name, from), goals, &opts, &SingleTerrain(room), |r| {
        if r == room.name {
            RoomDecision::Matrix(std::borrow::Cow::Borrowed(cm))
        } else {
            RoomDecision::Blocked
        }
    });
    res.path.into_iter().map(|wp| wp.pos).collect()
}

/// Spawns a level-0 satellite `InvaderCore` near `room_name`'s controller (official
/// `expandStronghold`), joining the parent's stronghold and sharing its effects.
pub fn spawn_satellite_core(
    world: &mut World,
    room_name: RoomName,
    stronghold_id: Option<ObjId>,
    parent_effects: &[Effect],
    seed: u64,
) -> Option<ObjId> {
    let time = world.time;
    let pos = {
        let room = world.rooms.get(&room_name)?;
        find_satellite_core_pos(room, room.controller()?.pos, &mut SplitMix64::new(seed))?
    };
    let id = world.alloc_global_id(time);
    let room = world.rooms.get_mut(&room_name)?;
    room.structures.push(Structure {
        id,
        pos,
        owner: Some(UserId::INVADER),
        hits: INVADER_CORE_HITS,
        hits_max: INVADER_CORE_HITS,
        store: Store::default(),
        off: false,
        data: StructureData::InvaderCore {
            level: 0,
            deploy_time: None,
            template_name: None,
            deposit_type: None,
            spawning: None,
            stronghold_id,
            next_expand_time: None,
        },
    });
    if !parent_effects.is_empty() {
        room.effects.insert(id, SmallVec::from_slice(parent_effects));
    }
    world.active_rooms.insert(room_name);
    Some(id)
}

/// Official `expandStrongholds`: deployed level 1..=5 cores whose `nextExpandTime` has passed
/// reschedule by `INVADER_CORE_EXPAND_TIME` and seed a satellite core in the nearest free room.
pub fn expand_strongholds(world: &mut World, seed: u64) -> Vec<(RoomName, ObjId)> {
    let time = world.time;
    let due: Vec<(RoomName, ObjId)> = world
        .rooms
        .iter()
        .flat_map(|(&rname, room)| {
            room.structures.iter().filter_map(move |s| match s.data {
                StructureData::InvaderCore {
                    level, deploy_time: None, next_expand_time, ..
                } if level > 0 && next_expand_time.is_none_or(|n| n < time) => Some((rname, s.id)),
                _ => None,
            })
        })
        .collect();

    let mut spawned = Vec::new();
    for (sh_room, core_id) in due {
        if world.room_status_of(sh_room).is_protected(time) {
            continue;
        }
        let Some(room) = world.rooms.get_mut(&sh_room) else {
            continue;
        };
        let effects: SmallVec<[Effect; 2]> =
            room.effects.get(&core_id).cloned().unwrap_or_default();
        let Some(core) = room.structure_mut(core_id) else {
            continue;
        };
        let StructureData::InvaderCore { level, stronghold_id, next_expand_time, .. } =
            &mut core.data
        else {
            continue;
        };
        *next_expand_time =
            Some(time + INVADER_CORE_EXPAND_TIME.get(usize::from(*level)).copied().unwrap_or(0));
        let stronghold_id = *stronghold_id;
        let mut rng = SplitMix64::new(mix64(seed ^ u64::from(time) ^ core_id.raw() as u64));
        if let Some(target) = find_expansion_room(world, sh_room, &mut rng)
            && let Some(id) =
                spawn_satellite_core(world, target, stronghold_id, &effects, rng.next_u64())
        {
            spawned.push((target, id));
        }
    }
    spawned
}

/// Official `expandStronghold` breadth-first search over the exit graph: the first non-highway
/// room with an unowned controller and no core wins; controller-less or cored rooms are crossed.
fn find_expansion_room(world: &World, from: RoomName, rng: &mut SplitMix64) -> Option<RoomName> {
    let mut open = std::collections::VecDeque::from([from]);
    let mut closed = std::collections::BTreeSet::new();
    while let Some(cur) = open.pop_front() {
        closed.insert(cur);
        let mut dirs = exit_directions(world.rooms.get(&cur)?);
        seeded_shuffle(&mut dirs, rng);
        for (dx, dy) in dirs {
            let next = RoomName::from_coords(cur.wx + dx, cur.wy + dy);
            let Some(room) = world.rooms.get(&next) else {
                continue;
            };
            if classify_room(next) == RoomKind::Highway
                || world.room_status_of(next).status == RoomStatusKind::Closed
                || world.room_status_of(next).is_protected(world.time)
            {
                continue;
            }
            let controller = room.controller();
            let has_core =
                room.structures.iter().any(|s| s.structure_type() == StructureType::InvaderCore);
            if controller.is_some_and(|c| c.owner.is_none()) && !has_core {
                return Some(next);
            }
            if (controller.is_none() || has_core)
                && !open.contains(&next)
                && !closed.contains(&next)
            {
                open.push_back(next);
            }
        }
    }
    None
}

/// Official `buildMapGrid`: a side is an exit when any of its border tiles is plain.
fn exit_directions(room: &RoomState) -> Vec<(i16, i16)> {
    type Edge = ((i16, i16), fn(u8) -> (u8, u8));
    let edges: [Edge; 4] = [
        ((0, -1), |i| (i, 0)),
        ((1, 0), |i| (49, i)),
        ((0, 1), |i| (i, 49)),
        ((-1, 0), |i| (0, i)),
    ];
    edges
        .into_iter()
        .filter(|(_, edge)| {
            (0..50u8).any(|i| {
                let (x, y) = edge(i);
                Pos::new(x, y).is_some_and(|p| room.terrain.get(p) == TileTerrain::Plain)
            })
        })
        .map(|(dir, _)| dir)
        .collect()
}

/// Official `utils.findFreePos(room, 1, controller ± 5)`: a 3×3 area without walls,
/// obstacles, ramparts or portals.
fn find_satellite_core_pos(room: &RoomState, ctrl_pos: Pos, rng: &mut SplitMix64) -> Option<Pos> {
    let x1 = ctrl_pos.x().saturating_sub(5).max(1);
    let x2 = (ctrl_pos.x() + 5).min(48);
    let y1 = ctrl_pos.y().saturating_sub(5).max(1);
    let y2 = (ctrl_pos.y() + 5).min(48);
    let blocked: Vec<Pos> = room
        .structures
        .iter()
        .filter(|s| {
            s.structure_type().is_obstacle()
                || matches!(s.structure_type(), StructureType::Rampart | StructureType::Portal)
        })
        .map(|s| s.pos)
        .chain(room.creeps.iter().map(|c| c.pos))
        .chain(room.power_creeps.iter().map(|c| c.pos))
        .chain(room.sources.iter().map(|s| s.pos))
        .chain(room.minerals.iter().map(|m| m.pos))
        .chain(room.deposits.iter().map(|d| d.pos))
        .collect();
    for _ in 0..500 {
        let x = x1 + rng.below(u64::from(x2 - x1)) as u8;
        let y = y1 + rng.below(u64::from(y2 - y1)) as u8;
        let Some(pos) = Pos::new(x, y) else {
            continue;
        };
        let free = overtick_types::Direction::ALL
            .into_iter()
            .filter_map(|d| pos.step(d))
            .chain([pos])
            .all(|p| room.terrain.get(p) != TileTerrain::Wall)
            && !blocked.iter().any(|b| b.range_to(pos) <= 1);
        if free {
            return Some(pos);
        }
    }
    None
}

/// Helper used by `structures::destroy_structure` when an `InvaderCore` is destroyed.
pub(crate) fn on_core_destroyed(room: &mut RoomState, core: &Structure, time: u32) -> Store {
    reset_controller_after_core(room);
    if let StructureData::InvaderCore {
        deploy_time: None,
        template_name: Some(ref tpl_name),
        deposit_type: Some(dep),
        ..
    } = core.data
        && let Some(tpl) = stronghold_template(tpl_name)
    {
        let seed = mix64(core.id.raw() as u64 ^ u64::from(time));
        return core_reward_store(dep, tpl.reward_level, seed);
    }
    core.store.clone()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use overtick_types::{BodyPartType, Creep, ObjId, Pos, RoomName, StructureType, UserId};

    use super::*;
    use crate::{
        processor::intents::RoomIntentTable,
        worldgen::{RoomKind, SectorConfig, classify_room, generate_sector_world},
    };

    #[test]
    fn stronghold_center_is_drawn_from_every_valid_spot() {
        let tpl = &STRONGHOLD_TEMPLATES[0];
        let spots = [Pos::new(10, 10).unwrap(), Pos::new(40, 40).unwrap()];
        let mut terrain = overtick_types::Terrain::plain();
        for x in 0..50 {
            for y in 0..50 {
                terrain.set(Pos::new(x, y).unwrap(), overtick_types::TileTerrain::Wall);
            }
        }
        for c in spots {
            for t in tpl.structures {
                terrain.set(offset_pos(c, t.dx, t.dy).unwrap(), overtick_types::TileTerrain::Plain);
            }
        }
        let room = RoomState::empty("W5N5".parse().unwrap(), terrain);
        let drawn: Vec<Pos> =
            (0..64).filter_map(|seed| find_stronghold_center(&room, tpl, seed)).collect();
        assert_eq!(drawn.len(), 64);
        // A row-major fallback would all but always pick the first spot.
        let second = drawn.iter().filter(|&&p| p == spots[1]).count();
        assert!((16..=48).contains(&second), "{second} of 64 draws took the second spot");
    }

    #[test]
    fn stronghold_bunker2_deploys_on_timer_spawns_defender_and_drops_core_rewards() {
        let mut world = generate_sector_world(SectorConfig::default());
        let sk_room = *world
            .rooms
            .keys()
            .find(|&&r| classify_room(r) == RoomKind::SourceKeeper)
            .expect("sk room");
        // Clear keeper lairs so test stays focused on the stronghold
        world.rooms.get_mut(&sk_room).unwrap().structures.clear();
        world.rooms.get_mut(&sk_room).unwrap().creeps.clear();

        let core_id = spawn_stronghold(&mut world, sk_room, 2, Some(2), 42).expect("spawn");
        let ramparts = STRONGHOLD_TEMPLATES[1]
            .structures
            .iter()
            .filter(|t| t.structure_type == StructureType::Rampart)
            .count();
        let placed = &world.rooms[&sk_room].structures;
        assert_eq!(placed.len(), 1 + ramparts);
        assert!(placed.iter().skip(1).all(|r| r.hits == 1
            && matches!(r.data, StructureData::Rampart { is_public: true, next_decay_time: 3 })));
        assert!(world.rooms[&sk_room].effects.contains_key(&core_id));

        let empty = BTreeMap::new();
        // Tick 1 -> 2 -> 3: deploy_time == 3 triggers at time 2 (time + 1 >= 3)
        world.step(&empty);
        world.step(&empty);
        let room = &world.rooms[&sk_room];
        let towers =
            room.structures.iter().filter(|s| s.structure_type() == StructureType::Tower).count();
        let containers = room
            .structures
            .iter()
            .filter(|s| s.structure_type() == StructureType::Container)
            .count();
        assert_eq!(towers, 2, "bunker2 has 2 towers");
        assert_eq!(containers, 2, "bunker2 has 2 reward containers");
        assert!(
            room.structures
                .iter()
                .filter(|s| s.structure_type() == StructureType::Container)
                .any(|c| !c.store.is_empty()),
            "stronghold containers hold rewards"
        );

        // Next tick starts spawning defender0 (weakDefender: 30 parts * 6 = 180 ticks)
        world.step(&empty);
        let defender = world.rooms[&sk_room]
            .creeps
            .iter()
            .find(|c| c.stronghold_id == Some(core_id))
            .expect("bunker2 starts spawning defender0");
        assert_eq!(defender.name.as_str(), "defender0");
        assert!(defender.spawning);

        // Destroying the core creates a ruin with core reward commodities
        let core_pos = world.rooms[&sk_room].structure(core_id).unwrap().pos;
        let killer_id = ObjId::from_u64(777);
        let killer_pos = Pos::new(core_pos.x().saturating_sub(1), core_pos.y()).unwrap();
        world.rooms.get_mut(&sk_room).unwrap().creeps.push(Creep::new(
            killer_id,
            "killer",
            UserId(10),
            killer_pos,
            &[BodyPartType::Attack],
        ));
        crate::processor::structures::destroy_structure(
            world.rooms.get_mut(&sk_room).unwrap(),
            &mut RoomIdGen::new(sk_room, world.time),
            core_id,
            world.time,
            true,
        );
        let ruin = world.rooms[&sk_room]
            .ruins
            .iter()
            .find(|r| r.structure_id == core_id)
            .expect("core ruin");
        assert!(!ruin.store.is_empty(), "destroyed stronghold core drops commodity rewards");
        assert_eq!(
            STRONGHOLD_TEMPLATES.iter().map(|t| t.reward_level).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        let deposit = |name: &str| highway_deposit_type(name.parse::<RoomName>().unwrap());
        // Values from running the official db.js expression in node.
        assert_eq!(deposit("W10N10"), ResourceType::Biomass);
        assert_eq!(deposit("W10N9"), ResourceType::Metal);
        assert_eq!(deposit("W10N8"), ResourceType::Silicon);
        assert_eq!(deposit("W10N7"), ResourceType::Mist);
        assert_eq!(deposit("W0N5"), ResourceType::Metal);
        assert_eq!(deposit("E10S3"), ResourceType::Mist);
        assert_eq!(deposit("E123S0"), ResourceType::Biomass);
        assert_eq!(deposit("W5N130"), ResourceType::Biomass);
    }

    fn sk_room(world: &World) -> RoomName {
        *world.rooms.keys().find(|&&r| classify_room(r) == RoomKind::SourceKeeper).expect("sk room")
    }

    fn cramped_world(controller: Option<Structure>) -> (World, RoomName) {
        let name: RoomName = "W5N5".parse().unwrap();
        let mut terrain = Terrain::plain();
        for x in 8..50u8 {
            for y in 0..50u8 {
                terrain.set(Pos::new(x, y).unwrap(), TileTerrain::Wall);
            }
        }
        let mut room = RoomState::empty(name, terrain);
        // Lairs are not obstacles; a keeper creep is.
        for y in 1..49u8 {
            room.structures.push(Structure {
                id: ObjId::from_u64(500 + u64::from(y)),
                pos: Pos::new(1, y).unwrap(),
                owner: None,
                hits: 0,
                hits_max: 0,
                store: Store::default(),
                off: false,
                data: StructureData::KeeperLair { next_spawn_time: None },
            });
        }
        room.creeps.push(Creep::new(
            ObjId::from_u64(600),
            "Keeper",
            UserId::SOURCE_KEEPER,
            Pos::new(4, 10).unwrap(),
            &[BodyPartType::Move],
        ));
        room.structures.extend(controller);
        let mut world = World::default();
        world.rooms.insert(name, room);
        (world, name)
    }

    fn controller(owner: Option<UserId>, reservation: Option<UserId>) -> Structure {
        Structure {
            id: ObjId::from_u64(700),
            pos: Pos::new(6, 45).unwrap(),
            owner,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Controller {
                level: u8::from(owner.is_some()),
                progress: 0,
                downgrade_time: None,
                safe_mode: None,
                safe_mode_available: 0,
                safe_mode_cooldown: None,
                upgrade_blocked: None,
                reservation: reservation
                    .map(|user| overtick_types::Reservation { user, end_time: 5000 }),
                sign: None,
            },
        }
    }

    #[test]
    fn placement_follows_backend_spot_rules_and_takes_over_the_controller() {
        let (mut world, name) = cramped_world(Some(controller(None, None)));
        world.time = 10;
        let core_id = spawn_stronghold(&mut world, name, 5, Some(5000), 7).expect("fits at x=4");
        let room = &world.rooms[&name];
        let center = room.structure(core_id).unwrap().pos;
        assert_eq!(center.x(), 4, "only x=4 fits west of the wall");
        let footprint: Vec<Pos> = STRONGHOLD_TEMPLATES[4]
            .structures
            .iter()
            .filter_map(|t| offset_pos(center, t.dx, t.dy))
            .collect();
        assert!(!footprint.contains(&Pos::new(4, 10).unwrap()), "keeper creep tile is rejected");
        let ctrl = room.controller().unwrap();
        assert_eq!(ctrl.owner, Some(UserId::INVADER));
        assert!(matches!(
            ctrl.data,
            StructureData::Controller { level: 8, downgrade_time: Some(5010), .. }
        ));
        assert!(room.effects[&ctrl.id].iter().any(|e| e.id == EffectId::INVULNERABILITY));

        for (owner, reservation) in [(Some(UserId(10)), None), (None, Some(UserId(10)))] {
            let (mut world, name) = cramped_world(Some(controller(owner, reservation)));
            assert_eq!(
                spawn_stronghold(&mut world, name, 5, Some(5000), 7),
                Err(StrongholdError::RoomOccupied(name))
            );
        }
        let (mut world, name) = cramped_world(Some(controller(None, Some(UserId::INVADER))));
        assert!(spawn_stronghold(&mut world, name, 5, Some(5000), 7).is_ok());
    }

    #[test]
    fn calc_reward_spends_target_density_within_item_limit() {
        for seed in 0..50 {
            let store = calc_reward_store(CONTAINER_REWARDS, 4_000, Some(3), seed);
            let kinds: Vec<(ResourceType, u32)> = CONTAINER_REWARDS
                .iter()
                .filter(|(r, _)| store.amount(*r) > 0)
                .map(|&(r, d)| (r, store.amount(r) * d))
                .collect();
            assert!((1..=3).contains(&kinds.len()));
            let spent: u32 = kinds.iter().map(|&(_, v)| v).sum();
            // Each `Math.round` may move at most half a unit of the densest pick.
            assert!(spent.abs_diff(4_000) <= 30, "seed {seed} spent {spent}");
        }
        assert_eq!(
            calc_reward_store(CONTAINER_REWARDS, 4_000, Some(3), 7),
            calc_reward_store(CONTAINER_REWARDS, 4_000, Some(3), 7)
        );
    }

    #[test]
    fn random_strongholds_roll_levels_and_deposit_types_with_full_core_hits() {
        let mut levels = std::collections::BTreeSet::new();
        let mut deposits = std::collections::BTreeSet::new();
        for seed in 0..40 {
            let mut world = generate_sector_world(SectorConfig::default());
            let sk = sk_room(&world);
            world.rooms.get_mut(&sk).unwrap().structures.clear();
            let id = spawn_random_stronghold(&mut world, sk, 5_000, seed).expect("spawn");
            let core = world.rooms[&sk].structure(id).unwrap();
            assert_eq!((core.hits, core.hits_max), (INVADER_CORE_HITS, INVADER_CORE_HITS));
            if let StructureData::InvaderCore { level, deposit_type, .. } = &core.data {
                levels.insert(*level);
                deposits.insert(format!("{deposit_type:?}"));
            }
        }
        assert_eq!(levels.len(), 5, "all bunker templates are rolled: {levels:?}");
        assert_eq!(deposits.len(), 4, "all deposit types are rolled: {deposits:?}");
    }

    #[test]
    fn stronghold_expands_on_next_expand_time_with_parent_effects() {
        let mut world = generate_sector_world(SectorConfig::default());
        let sk = sk_room(&world);
        world.rooms.get_mut(&sk).unwrap().structures.clear();
        let core_id = spawn_stronghold(&mut world, sk, 1, None, 3).expect("spawn");
        let deploy_time = world.time + 1;
        let parent_effects = world.rooms[&sk].effects[&core_id].clone();

        world.time = deploy_time + INVADER_CORE_EXPAND_TIME[1];
        assert!(expand_strongholds(&mut world, 9).is_empty(), "nextExpandTime not yet passed");
        world.time += 1;
        let spawned = expand_strongholds(&mut world, 9);
        assert_eq!(spawned.len(), 1);
        let (target, sat_id) = spawned[0];
        assert_ne!(classify_room(target), RoomKind::Highway);
        let room = &world.rooms[&target];
        let sat = room.structure(sat_id).unwrap();
        assert!(matches!(sat.data, StructureData::InvaderCore { level: 0, .. }));
        assert_eq!(room.effects[&sat_id], parent_effects, "satellite shares the collapse timer");
        for dy in -1..=1i16 {
            for dx in -1..=1i16 {
                let p = Pos::new(
                    (i16::from(sat.pos.x()) + dx) as u8,
                    (i16::from(sat.pos.y()) + dy) as u8,
                )
                .unwrap();
                assert_ne!(room.terrain.get(p), TileTerrain::Wall);
            }
        }
        world.time += 1;
        assert!(expand_strongholds(&mut world, 9).is_empty());
    }

    #[test]
    fn distribute_spreads_agents_and_drops_extras() {
        let p = |x, y| Pos::new(x, y).unwrap();
        let agents = [ObjId::from_u64(1), ObjId::from_u64(2), ObjId::from_u64(3)];
        let spots = distribute(&[p(10, 10), p(11, 10), p(20, 20)], &agents[..2]);
        // After (10,10) is taken its neighbour loses weight, so the far spot wins.
        assert_eq!(
            spots.into_iter().collect::<Vec<_>>(),
            vec![(510, agents[0]), (1020, agents[1])]
        );
        assert_eq!(distribute(&[p(5, 5)], &agents).len(), 1);
    }

    #[test]
    fn antinuke_goal_only_sees_nukes_present_at_the_last_tenth_tick() {
        let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
        let pos = Pos::new(20, 20).unwrap();
        room.nukes.push(overtick_types::Nuke {
            id: ObjId::from_u64(1),
            pos,
            launch_room: "W2N2".parse().unwrap(),
            land_time: 13 + NUKE_LAND_TIME,
        });
        let base = STRONGHOLD_RAMPART_HITS[5];
        assert_eq!(rampart_hits_goal(&room, 5, 15, pos), base);
        assert_eq!(rampart_hits_goal(&room, 5, 20, pos), base + NUKE_DAMAGE_CENTER);
        assert_eq!(rampart_hits_goal(&room, 4, 20, pos), STRONGHOLD_RAMPART_HITS[4]);
    }

    #[test]
    fn stronghold_commands_raid_invaders_and_maintains_with_empty_tower() {
        let p = |x, y| Pos::new(x, y).unwrap();
        let mut room = RoomState::empty("W5N5".parse().unwrap(), Terrain::plain());
        let core = Structure {
            id: ObjId::from_u64(1),
            pos: p(25, 25),
            owner: Some(UserId::INVADER),
            hits: INVADER_CORE_HITS,
            hits_max: INVADER_CORE_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::InvaderCore {
                level: 0,
                deploy_time: None,
                template_name: None,
                deposit_type: None,
                spawning: None,
                stronghold_id: None,
                next_expand_time: None,
            },
        };
        room.structures.push(core);
        let raider = Creep::new(
            ObjId::from_u64(2),
            "invader_x",
            UserId::INVADER,
            p(10, 10),
            &[BodyPartType::Attack],
        );
        let hostile =
            Creep::new(ObjId::from_u64(3), "h", UserId(10), p(11, 10), &[BodyPartType::Move]);
        room.creeps.extend([raider, hostile]);
        let mut table = RoomIntentTable::default();
        run_stronghold_ai(
            &room,
            &mut NpcMoves { time: 1, mem: BTreeMap::new() },
            &mut table,
            false,
        );
        assert_eq!(table.creeps[&ObjId::from_u64(2)].attack, Some(ObjId::from_u64(3)));

        // bunker4-level core: the first tower heals even when it has no energy.
        if let StructureData::InvaderCore { level, .. } = &mut room.structures[0].data {
            *level = 4;
        }
        let tower_id = ObjId::from_u64(4);
        room.structures.push(Structure {
            id: tower_id,
            pos: p(30, 30),
            owner: Some(UserId::INVADER),
            hits: TOWER_HITS,
            hits_max: TOWER_HITS,
            store: Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY),
            off: false,
            data: StructureData::Tower,
        });
        room.structures.push(Structure {
            id: ObjId::from_u64(5),
            pos: p(10, 10),
            owner: Some(UserId::INVADER),
            hits: 1,
            hits_max: RAMPART_HITS_MAX[8],
            store: Store::default(),
            off: false,
            data: StructureData::Rampart { is_public: false, next_decay_time: 100 },
        });
        room.creeps[0].hits -= 1;
        let mut table = RoomIntentTable::default();
        run_stronghold_ai(
            &room,
            &mut NpcMoves { time: 1, mem: BTreeMap::new() },
            &mut table,
            false,
        );
        assert_eq!(table.towers[&tower_id].heal, Some(ObjId::from_u64(2)));
    }

    #[test]
    fn season12_bunker4_focuses_max_volley_hostile() {
        let p = |x, y| Pos::new(x, y).unwrap();
        let mut room = RoomState::empty("W5N5".parse().unwrap(), Terrain::plain());
        room.structures.push(Structure {
            id: ObjId::from_u64(1),
            pos: p(25, 25),
            owner: Some(UserId::INVADER),
            hits: INVADER_CORE_HITS,
            hits_max: INVADER_CORE_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::InvaderCore {
                level: 4,
                deploy_time: None,
                template_name: None,
                deposit_type: None,
                spawning: None,
                stronghold_id: None,
                next_expand_time: None,
            },
        });
        let mut tower_store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
        tower_store.add(ResourceType::Energy, TOWER_CAPACITY);
        room.structures.push(Structure {
            id: ObjId::from_u64(4),
            pos: p(25, 20),
            owner: Some(UserId::INVADER),
            hits: TOWER_HITS,
            hits_max: TOWER_HITS,
            store: tower_store,
            off: false,
            data: StructureData::Tower,
        });
        // 30+ parts put both fighters' hits above one tower volley, so the 4.4 rule spreads
        // damage and its pinned pick lands on the far hostile.
        let fighter = |id, pos| {
            let mut body = vec![BodyPartType::Attack; 30];
            body.push(BodyPartType::Move);
            Creep::new(id, "h", UserId(10), pos, &body)
        };
        room.creeps.extend([
            Creep::new(
                ObjId::from_u64(9),
                "harmless",
                UserId(10),
                p(25, 19),
                &[BodyPartType::Move],
            ),
            fighter(ObjId::from_u64(10), p(25, 21)),
            fighter(ObjId::from_u64(11), p(25, 5)),
        ]);
        // 4.3.4 `focusMax`: no harmless filter, first max-volley hostile (id 9, range 1) wins.
        let mut table = RoomIntentTable::default();
        run_stronghold_ai(&room, &mut NpcMoves { time: 1, mem: BTreeMap::new() }, &mut table, true);
        assert_eq!(table.towers[&ObjId::from_u64(4)].attack, Some(ObjId::from_u64(9)));
        // 4.4 `targeting.focus`: harmless id 9 is filtered out, nothing is killable, spread pick.
        let mut table = RoomIntentTable::default();
        run_stronghold_ai(
            &room,
            &mut NpcMoves { time: 1, mem: BTreeMap::new() },
            &mut table,
            false,
        );
        assert_eq!(table.towers[&ObjId::from_u64(4)].attack, Some(ObjId::from_u64(11)));
    }
}
