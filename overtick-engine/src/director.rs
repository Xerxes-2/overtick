use std::collections::BTreeSet;

use overtick_types::{
    BodyPart, BodyPartType, Creep, Deposit, MarketOrder, ObjId, OrderType, Pos, ROOM_SIZE,
    ResourceType, RoomName, RoomState, RoomStatusKind, Store, Structure, StructureData,
    StructureType, TileTerrain, UserId,
    constants::{
        BODYPART_HITS, CREEP_LIFE_TIME, DEPOSIT_DECAY_TIME, INVADERS_ENERGY_GOAL,
        POWER_BANK_CAPACITY_CRIT, POWER_BANK_CAPACITY_MAX, POWER_BANK_CAPACITY_MIN,
        POWER_BANK_DECAY, POWER_BANK_HITS, STRONGHOLD_DEPLOY_TICKS,
    },
};

use crate::{
    meter::RuleMod,
    state::World,
    stronghold::{expand_strongholds, highway_deposit_type, spawn_random_stronghold},
    worldgen::{SplitMix64, mix64},
};

/// Configuration for the deterministic world ecosystem spawner (`WorldDirectorMod`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectorConfig {
    pub seed: u64,
    pub power_bank_interval: u32,
    pub deposit_interval: u32,
    pub stronghold_interval: u32,
    /// Official `genInvaders` raids once a room's `invaderHarvested` reaches its goal.
    pub invader_raids: bool,
    /// Enable `expandStrongholds` satellite level-0 `InvaderCore` spawning.
    pub expand_strongholds: bool,
    /// Official `recreateNpcOrders` on unowned terminals.
    pub npc_market: bool,
}

impl Default for DirectorConfig {
    fn default() -> Self {
        Self {
            seed: 0x00D1_EC70_0000_0001,
            power_bank_interval: 500,
            deposit_interval: 1000,
            // Officially 5 minutes.
            stronghold_interval: 100,
            invader_raids: true,
            expand_strongholds: true,
            npc_market: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvaderRole {
    Melee,
    Ranged,
    Healer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvaderSize {
    Small,
    Big,
}

use BodyPartType::{Attack as A, Heal as H, Move as M, RangedAttack as R, Tough as T, Work as W};

const BIG_HEALER: &[(BodyPartType, usize)] = &[(M, 24), (H, 25), (M, 1)];
const BIG_RANGED: &[(BodyPartType, usize)] = &[(T, 6), (M, 24), (R, 18), (W, 1), (M, 1)];
const BIG_MELEE: &[(BodyPartType, usize)] = &[(T, 16), (M, 24), (R, 3), (W, 4), (A, 2), (M, 1)];
const SMALL_HEALER: &[(BodyPartType, usize)] = &[(M, 4), (H, 5), (M, 1)];
const SMALL_RANGED: &[(BodyPartType, usize)] = &[(T, 2), (M, 4), (R, 3), (M, 1)];
const SMALL_MELEE: &[(BodyPartType, usize)] = &[(T, 2), (M, 4), (R, 1), (W, 1), (A, 1), (M, 1)];

/// Official `genInvaders` boosts: tier 1 outside, tier 3 inside SK/centre rooms.
const fn invader_boost(kind: BodyPartType, center: bool) -> Option<ResourceType> {
    Some(match (kind, center) {
        (H, false) => ResourceType::LemergiumOxide,
        (H, true) => ResourceType::CatalyzedLemergiumAlkalide,
        (R, false) => ResourceType::KeaniumOxide,
        (R, true) => ResourceType::CatalyzedKeaniumAlkalide,
        (W, false) => ResourceType::ZynthiumHydride,
        (W, true) => ResourceType::CatalyzedZynthiumAcid,
        (A, false) => ResourceType::UtriumHydride,
        (A, true) => ResourceType::CatalyzedUtriumAcid,
        (T, false) => ResourceType::GhodiumOxide,
        (T, true) => ResourceType::CatalyzedGhodiumAlkalide,
        _ => return None,
    })
}

/// Official `cronjobs.js` invader body tables.
#[must_use]
pub fn invader_body(
    role: InvaderRole,
    size: InvaderSize,
    boosted: bool,
    center: bool,
) -> Vec<BodyPart> {
    let table = match (size, role) {
        (InvaderSize::Big, InvaderRole::Healer) => BIG_HEALER,
        (InvaderSize::Big, InvaderRole::Ranged) => BIG_RANGED,
        (InvaderSize::Big, InvaderRole::Melee) => BIG_MELEE,
        (InvaderSize::Small, InvaderRole::Healer) => SMALL_HEALER,
        (InvaderSize::Small, InvaderRole::Ranged) => SMALL_RANGED,
        (InvaderSize::Small, InvaderRole::Melee) => SMALL_MELEE,
    };
    table
        .iter()
        .flat_map(|&(kind, n)| {
            let boost = if boosted { invader_boost(kind, center) } else { None };
            std::iter::repeat_n(BodyPart { kind, hits: BODYPART_HITS, boost }, n)
        })
        .collect()
}

/// Official `createRaid` squad roll; `controller_level` is `0` unless the controller is owned.
#[must_use]
pub fn plan_invader_squad(
    room: RoomName,
    controller_level: u8,
    exit_tiles: usize,
    seed: u64,
) -> Vec<Vec<BodyPart>> {
    let mut rng = SplitMix64::new(seed);
    let center = room.is_keeper_room() || room.is_center_room();
    let size = if controller_level >= 4 { InvaderSize::Big } else { InvaderSize::Small };
    let (count, boost_chance) = roll_squad_size(&mut rng, center, controller_level, exit_tiles);
    (0..count)
        .map(|i| {
            let role = roll_squad_role(&mut rng, i, count, center);
            invader_body(role, size, rng.next_f64() < boost_chance, center)
        })
        .collect()
}

fn roll_squad_size(
    rng: &mut SplitMix64,
    center: bool,
    controller_level: u8,
    exit_tiles: usize,
) -> (usize, f64) {
    let big = controller_level >= 4;
    if !(rng.next_f64() > 0.9 || center) {
        return (1, 0.5);
    }
    let (mut max, mut boost_chance) = (2, if big { 0.0 } else { 0.5 });
    if rng.next_f64() > 0.8 || center {
        (max, boost_chance) = match (big, controller_level) {
            (false, _) => (5, boost_chance),
            (true, ..=5) => (2, boost_chance),
            (true, 6) => (3, boost_chance),
            (true, 7) => (3, 0.4),
            (true, _) => (5, 0.4),
        };
    }
    ((rng.below(max - 1) as usize + 2).min(exit_tiles), boost_chance)
}

fn roll_squad_role(rng: &mut SplitMix64, i: usize, count: usize, center: bool) -> InvaderRole {
    if i == 0 && !center {
        InvaderRole::Melee
    } else if i == 0 || ((i == 1 || (i == 2 && count == 5)) && rng.next_f64() > 0.5) {
        InvaderRole::Ranged
    } else {
        InvaderRole::Healer
    }
}

/// Spawns `bodies` on `exit_tiles`: the first on a random tile, each next one on the free tile
/// closest to the previous (official `createRaid`).
pub fn spawn_invader_wave(
    world: &mut World,
    room_name: RoomName,
    bodies: &[Vec<BodyPart>],
    exit_tiles: &[Pos],
    seed: u64,
) -> Vec<ObjId> {
    let time = world.time;
    let mut rng = SplitMix64::new(seed);
    let mut squares = exit_tiles.to_vec();
    let mut last: Option<Pos> = None;
    let mut ids = Vec::with_capacity(bodies.len());
    for body in bodies {
        let idx = match last {
            Some(l) => {
                squares.iter().enumerate().min_by_key(|(_, p)| p.range_to(l)).map(|(i, _)| i)
            }
            None => (!squares.is_empty()).then(|| rng.below(squares.len() as u64) as usize),
        };
        let Some(idx) = idx else {
            break;
        };
        let pos = squares.remove(idx);
        let id = world.alloc_global_id(time);
        let hits_max = (body.len() as u32) * u32::from(BODYPART_HITS);
        let Some(room) = world.rooms.get_mut(&room_name) else {
            break;
        };
        room.creeps.push(Creep {
            id,
            name: format!("invader_{room_name}_{}", rng.below(1000)).into(),
            owner: UserId::INVADER,
            pos,
            body: body.clone(),
            hits: hits_max,
            hits_max,
            fatigue: 0,
            age_time: Some(time + CREEP_LIFE_TIME),
            spawning: false,
            store: Store::with_general_capacity(0),
            say: None,
            stronghold_id: None,
            user_summoned: None,
        });
        ids.push(id);
        last = Some(pos);
    }
    if !ids.is_empty() {
        world.active_rooms.insert(room_name);
    }
    ids
}

/// Deterministic `RuleMod` that populates Highway `PowerBank`s and `Deposit`s,
/// Source-Keeper `InvaderCore` strongholds + satellite expansion, `invaderHarvested` raids and
/// NPC market orders.
#[derive(Debug, Clone, Copy)]
pub struct WorldDirectorMod {
    pub config: DirectorConfig,
}

impl WorldDirectorMod {
    #[must_use]
    pub const fn new(config: DirectorConfig) -> Self {
        Self { config }
    }
}

impl Default for WorldDirectorMod {
    fn default() -> Self {
        Self::new(DirectorConfig::default())
    }
}

const fn is_due(time: u32, interval: u32) -> bool {
    interval > 0 && time.is_multiple_of(interval)
}

impl RuleMod for WorldDirectorMod {
    fn post_global_tick(&self, world: &mut World) {
        let t = world.time;
        if t == 0 {
            return;
        }
        let cfg = self.config;
        if is_due(t, cfg.power_bank_interval) {
            spawn_highway_power_bank(world, cfg.seed, t);
        }
        if is_due(t, cfg.deposit_interval) {
            spawn_highway_deposit(world, cfg.seed, t);
        }
        if is_due(t, cfg.stronghold_interval) {
            spawn_sk_stronghold(world, cfg.seed, t);
        }
        if cfg.expand_strongholds {
            let _ = expand_strongholds(world, cfg.seed ^ 0x5555);
        }
        if cfg.invader_raids {
            trigger_harvest_invader_raids(world, cfg.seed, t);
        }
        if cfg.npc_market {
            let _ = restock_npc_market_orders(world, cfg.seed ^ 0x6666);
        }
    }
}

fn room_key(room: RoomName) -> u64 {
    (u64::from(room.wx.cast_unsigned()) << 32) | u64::from(room.wy.cast_unsigned())
}

fn room_rng(seed: u64, room: RoomName, salt: u64) -> SplitMix64 {
    SplitMix64::new(mix64(seed ^ room_key(room) ^ mix64(salt)))
}

const NPC_MINERALS: [ResourceType; 17] = {
    use ResourceType::{
        Catalyst as X, Hydrogen as H, Keanium as K, Lemergium as L, Oxygen as O, Utrium as U,
        Zynthium as Z,
    };
    [X, Z, K, L, U, O, O, H, H, Z, K, L, U, O, O, H, H]
};
const NPC_ORDER_PERIOD: u32 = 5_000;

const fn npc_sell_price(mineral: ResourceType) -> u64 {
    match mineral {
        ResourceType::Hydrogen | ResourceType::Oxygen => 3_000,
        ResourceType::Catalyst => 18_000,
        _ => 6_000,
    }
}

/// Official `recreateNpcOrders`: every `5000 * (0.8..1.2)` ticks each unowned terminal room's
/// orders are replaced by a mineral sell order plus optional energy sell / mineral buy orders.
pub fn restock_npc_market_orders(world: &mut World, seed: u64) -> usize {
    let time = world.time;
    let npc_rooms: Vec<RoomName> = world
        .rooms
        .iter()
        .filter(|&(&name, room)| {
            world.room_status_of(name).status != RoomStatusKind::Closed
                && room
                    .structures
                    .iter()
                    .any(|s| s.structure_type() == StructureType::Terminal && s.owner.is_none())
        })
        .map(|(&name, _)| name)
        .collect();

    let mut created = 0;
    for room_name in npc_rooms {
        // The schedule is rolled from the previous batch's `created` tick, so it needs no state.
        let last = world
            .orders
            .values()
            .filter(|o| o.user.is_none() && o.room_name == Some(room_name))
            .map(|o| o.created)
            .max();
        if let Some(prev) = last {
            let jitter = room_rng(seed, room_name, u64::from(prev) | 1 << 40).next_f64();
            let delay = (f64::from(NPC_ORDER_PERIOD) * (0.8 + 0.4 * jitter) + 0.5).floor() as u32;
            if prev + delay > time {
                continue;
            }
        }
        let mut rng = room_rng(seed, room_name, u64::from(time));
        let sell = NPC_MINERALS[rng.below(NPC_MINERALS.len() as u64) as usize];
        let buy = NPC_MINERALS[rng.below(NPC_MINERALS.len() as u64) as usize];
        let mut batch = vec![(OrderType::Sell, sell, npc_sell_price(sell), NPC_ORDER_PERIOD * 40)];
        if rng.next_f64() < 0.5 {
            batch.push((OrderType::Sell, ResourceType::Energy, 1_000, NPC_ORDER_PERIOD * 40));
        }
        if rng.next_f64() < 0.25 {
            batch.push((OrderType::Buy, buy, 1_000, NPC_ORDER_PERIOD * 20));
        }
        world.orders.retain(|_, o| o.room_name != Some(room_name));
        for (order_type, resource_type, price_milli, amount) in batch {
            let id = world.alloc_global_id(time);
            world.orders.insert(
                id,
                MarketOrder {
                    id,
                    user: None,
                    order_type,
                    resource_type,
                    room_name: Some(room_name),
                    price_milli,
                    total_amount: amount,
                    remaining_amount: amount,
                    amount,
                    active: true,
                    created: time,
                },
            );
            created += 1;
        }
    }
    created
}

/// Official post-raid `invaderGoal` roll (`0` from the `×0` branch reads as the default goal).
fn roll_invader_goal(rng: &mut SplitMix64) -> u32 {
    let goal = (f64::from(INVADERS_ENERGY_GOAL) * (rng.next_f64() * 0.6 + 0.7)).floor() as u32;
    if rng.next_f64() < 0.1 { goal * if rng.next_f64() > 0.5 { 2 } else { 0 } } else { goal }
}

/// Official `genInvaders` trigger: `invaderGoal || INVADERS_ENERGY_GOAL`, where `1` forces a raid.
fn raid_due(world: &World, room: RoomName, harvested: u32) -> bool {
    let goal =
        world.invader_goal.get(&room).copied().filter(|&g| g != 0).unwrap_or(INVADERS_ENERGY_GOAL);
    goal == 1 || harvested >= goal
}

fn invader_core_sectors(world: &World) -> BTreeSet<(i16, i16)> {
    world
        .rooms
        .iter()
        .filter(|(_, room)| {
            room.structures
                .iter()
                .any(|s| matches!(s.data, StructureData::InvaderCore { level, .. } if level > 0))
        })
        .map(|(&name, _)| name.sector())
        .collect()
}

fn trigger_harvest_invader_raids(world: &mut World, seed: u64, time: u32) {
    let mut triggered: Vec<RoomName> = world
        .rooms
        .iter()
        .filter(|&(&name, room)| {
            raid_due(world, name, room.sources.iter().map(|s| s.invader_harvested).sum())
                && world.room_status_of(name).status != RoomStatusKind::Closed
                && !room.creeps.iter().any(|c| c.owner == UserId::INVADER)
        })
        .map(|(&name, _)| name)
        .collect();
    if triggered.is_empty() {
        return;
    }
    let core_sectors = invader_core_sectors(world);
    triggered.retain(|name| core_sectors.contains(&name.sector()));

    for rname in triggered {
        let Some(room) = world.rooms.get(&rname) else {
            continue;
        };
        let sides = raid_exit_sides(world, room);
        if sides.is_empty() {
            continue;
        }
        let mut rng = room_rng(seed, rname, u64::from(time));
        let squares = &sides[rng.below(sides.len() as u64) as usize];
        let bodies =
            plan_invader_squad(rname, owned_controller_level(room), squares.len(), rng.next_u64());
        let squares = squares.clone();
        let _ = spawn_invader_wave(world, rname, &bodies, &squares, rng.next_u64());
        world.invader_goal.insert(rname, roll_invader_goal(&mut rng));
        if let Some(room) = world.rooms.get_mut(&rname) {
            for src in &mut room.sources {
                src.invader_harvested = 0;
            }
        }
    }
}

/// Official `genInvaders` exits: non-wall border tiles grouped by side (in first-seen order),
/// minus sides leading into a room whose controller is owned or reserved.
fn raid_exit_sides(world: &World, room: &RoomState) -> Vec<Vec<Pos>> {
    let last = ROOM_SIZE - 1;
    let mut sides: Vec<((i16, i16), Vec<Pos>)> = Vec::new();
    for i in 0..last {
        for (dir, x, y) in [((0, -1), i, 0), ((0, 1), i, last), ((-1, 0), 0, i), ((1, 0), last, i)]
        {
            let Some(pos) = Pos::new(x, y) else {
                continue;
            };
            if room.terrain.get(pos) == TileTerrain::Wall {
                continue;
            }
            match sides.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, tiles)) => tiles.push(pos),
                None => sides.push((dir, vec![pos])),
            }
        }
    }
    sides
        .into_iter()
        .filter(|&((dx, dy), _)| {
            let next = RoomName::from_coords(room.name.wx + dx, room.name.wy + dy);
            !world.rooms.get(&next).and_then(|r| r.controller()).is_some_and(|c| {
                c.owner.is_some()
                    || matches!(c.data, StructureData::Controller { reservation: Some(_), .. })
            })
        })
        .map(|(_, tiles)| tiles)
        .collect()
}

fn owned_controller_level(room: &RoomState) -> u8 {
    room.controller().filter(|c| c.owner.is_some()).map_or(0, |c| match c.data {
        StructureData::Controller { level, .. } => level,
        _ => 0,
    })
}

fn pick_candidate_room(
    world: &World,
    seed: u64,
    time: u32,
    pred: impl Fn(RoomName, &RoomState) -> bool,
) -> Option<RoomName> {
    let candidates: Vec<RoomName> = world
        .rooms
        .iter()
        .filter(|(name, room)| pred(**name, room))
        .map(|(&name, _)| name)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    Some(candidates[(mix64(seed ^ u64::from(time)) as usize) % candidates.len()])
}

fn is_open_highway(world: &World, name: RoomName) -> bool {
    name.is_highway() && world.room_status_of(name).status != RoomStatusKind::Closed
}

fn spawn_highway_power_bank(world: &mut World, seed: u64, time: u32) {
    let Some(rname) = pick_candidate_room(world, seed ^ 0x1111, time, |name, room| {
        is_open_highway(world, name)
            && !room.structures.iter().any(|s| s.structure_type() == StructureType::PowerBank)
    }) else {
        return;
    };
    let mut rng = room_rng(seed ^ 0x1112, rname, u64::from(time));
    let Some(pos) = world.rooms.get(&rname).and_then(|r| find_wall_spot(r, &mut rng, false)) else {
        return;
    };
    let span = f64::from(POWER_BANK_CAPACITY_MAX - POWER_BANK_CAPACITY_MIN);
    let mut power_amt = (rng.next_f64() * span) as u32 + POWER_BANK_CAPACITY_MIN;
    if rng.next_f64() < POWER_BANK_CAPACITY_CRIT {
        power_amt += POWER_BANK_CAPACITY_MAX;
    }
    let id = world.alloc_global_id(time);
    let mut store = Store::with_general_capacity(0);
    store.add_unchecked(ResourceType::Power, power_amt);
    if let Some(room) = world.rooms.get_mut(&rname) {
        room.structures.push(Structure {
            id,
            pos,
            owner: None,
            hits: POWER_BANK_HITS,
            hits_max: POWER_BANK_HITS,
            store,
            off: false,
            data: StructureData::PowerBank { decay_time: time + POWER_BANK_DECAY },
        });
        world.active_rooms.insert(rname);
    }
}

fn spawn_highway_deposit(world: &mut World, seed: u64, time: u32) {
    let Some(rname) = pick_candidate_room(world, seed ^ 0x2222, time, |name, room| {
        is_open_highway(world, name) && room.deposits.is_empty()
    }) else {
        return;
    };
    let mut rng = room_rng(seed ^ 0x2223, rname, u64::from(time));
    let Some(pos) = world.rooms.get(&rname).and_then(|r| find_wall_spot(r, &mut rng, true)) else {
        return;
    };
    let id = world.alloc_global_id(time);
    let deposit_type = highway_deposit_type(rname);
    if let Some(room) = world.rooms.get_mut(&rname) {
        room.deposits.push(Deposit {
            id,
            pos,
            deposit_type,
            harvested: 0,
            cooldown_time: 0,
            decay_time: time + DEPOSIT_DECAY_TIME,
        });
        world.active_rooms.insert(rname);
    }
}

pub(crate) fn room_object_positions(room: &RoomState) -> impl Iterator<Item = Pos> + '_ {
    room.structures
        .iter()
        .map(|s| s.pos)
        .chain(room.sources.iter().map(|s| s.pos))
        .chain(room.minerals.iter().map(|m| m.pos))
        .chain(room.deposits.iter().map(|d| d.pos))
        .chain(room.creeps.iter().map(|c| c.pos))
        .chain(room.power_creeps.iter().map(|c| c.pos))
        .chain(room.resources.iter().map(|r| r.pos))
        .chain(room.tombstones.iter().map(|t| t.pos))
        .chain(room.ruins.iter().map(|r| r.pos))
        .chain(room.sites.iter().map(|s| s.pos))
        .chain(room.nukes.iter().map(|n| n.pos))
}

/// Official `genPowerBanks`/`genDeposits` spot: a wall in `5..=44` with a walkable neighbour;
/// deposits also keep 2 tiles clear of every object.
fn find_wall_spot(room: &RoomState, rng: &mut SplitMix64, deposit: bool) -> Option<Pos> {
    for _ in 0..1000 {
        let x = 5 + rng.below(40) as u8;
        let y = 5 + rng.below(40) as u8;
        let Some(pos) = Pos::new(x, y) else {
            continue;
        };
        let has_exit = overtick_types::Direction::ALL
            .into_iter()
            .filter_map(|d| pos.step(d))
            .any(|n| room.terrain.get(n) != TileTerrain::Wall);
        if room.terrain.get(pos) == TileTerrain::Wall
            && has_exit
            && !(deposit && room_object_positions(room).any(|o| o.range_to(pos) <= 2))
        {
            return Some(pos);
        }
    }
    None
}

/// Official `genStrongholds`: one stronghold for each sector whose centre room is in borders and
/// holds no core, in a keeper room of it nobody owns, reserves or brings a CLAIM part into.
fn spawn_sk_stronghold(world: &mut World, seed: u64, time: u32) {
    let busy_sectors: BTreeSet<(i16, i16)> = world
        .rooms
        .iter()
        .filter(|(_, r)| {
            r.structures.iter().any(|s| s.structure_type() == StructureType::InvaderCore)
                || r.ruins.iter().any(|s| s.structure_type == StructureType::InvaderCore)
        })
        .map(|(&name, _)| name.sector())
        .collect();
    let centres: Vec<RoomName> = world
        .rooms
        .keys()
        .copied()
        .filter(|&name| {
            name.is_center_room()
                && world.room_status_of(name).status != RoomStatusKind::Closed
                && !busy_sectors.contains(&name.sector())
        })
        .collect();
    for centre in centres {
        let sector = centre.sector();
        let Some(rname) =
            pick_candidate_room(world, seed ^ 0x3333 ^ room_key(centre), time, |name, room| {
                name.is_keeper_room()
                    && name.sector() == sector
                    && room.controller().is_none_or(|c| {
                        c.owner.is_none()
                            && !matches!(
                                c.data,
                                StructureData::Controller { reservation: Some(_), .. }
                            )
                    })
                    && !room
                        .creeps
                        .iter()
                        .any(|c| c.body.iter().any(|p| p.kind == BodyPartType::Claim))
            })
        else {
            continue;
        };
        let roll = room_rng(seed ^ 0x3334, rname, u64::from(time)).next_u64();
        let _ = spawn_random_stronghold(world, rname, STRONGHOLD_DEPLOY_TICKS, roll);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use overtick_types::{Creep, ObjId, Pos, StructureType, UserId};

    use super::*;
    use crate::worldgen::{RoomKind, SectorConfig, classify_room, generate_sector_world};

    const OFF: DirectorConfig = DirectorConfig {
        seed: 99,
        power_bank_interval: 0,
        deposit_interval: 0,
        stronghold_interval: 0,
        invader_raids: false,
        expand_strongholds: false,
        npc_market: false,
    };

    fn first_room(world: &World, kind: RoomKind) -> RoomName {
        *world.rooms.keys().find(|&&r| classify_room(r) == kind).expect("room of kind")
    }

    #[test]
    fn strongholds_go_one_to_each_sector_with_a_centre() {
        let cores = |remove_centre: bool, claim_west: bool| {
            let mut world =
                generate_sector_world(SectorConfig { width: 20, ..SectorConfig::default() });
            let east_centre: RoomName = "E15N5".parse().expect("a room");
            if remove_centre {
                world.rooms.remove(&east_centre);
            }
            let west: Vec<RoomName> = world
                .rooms
                .keys()
                .copied()
                .filter(|&r| classify_room(r) == RoomKind::SourceKeeper && r.wx < 10)
                .collect();
            for (i, r) in west.into_iter().enumerate().filter(|_| claim_west) {
                let pos = Pos::new(25, 25).expect("a tile");
                let claimer = Creep::new(
                    ObjId::from_u64(900_000 + i as u64),
                    format!("c{i}"),
                    UserId(7),
                    pos,
                    &[BodyPartType::Claim],
                );
                world.rooms.get_mut(&r).expect("a room").creeps.push(claimer);
            }
            let director = WorldDirectorMod::new(DirectorConfig {
                seed: 12345,
                stronghold_interval: 2,
                ..OFF
            });
            world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
            let mut sectors: Vec<bool> = world
                .rooms
                .iter()
                .filter(|(_, r)| {
                    r.structures.iter().any(|s| s.structure_type() == StructureType::InvaderCore)
                })
                .map(|(name, _)| name.wx >= 10)
                .collect();
            sectors.sort_unstable();
            sectors
        };
        assert_eq!(cores(false, false), [false, true]);
        assert_eq!(cores(true, false), [false]);
        assert_eq!(cores(true, true), [] as [bool; 0]);
    }

    #[test]
    fn director_spawns_power_bank_deposit_and_stronghold_deterministically() {
        let mut world = generate_sector_world(SectorConfig::default());
        let director = WorldDirectorMod::new(DirectorConfig {
            seed: 12345,
            power_bank_interval: 2,
            deposit_interval: 2,
            stronghold_interval: 2,
            ..OFF
        });
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
        let structures = || world.rooms.values().flat_map(|r| &r.structures);
        let banks: Vec<_> =
            structures().filter(|s| s.structure_type() == StructureType::PowerBank).collect();
        let deposits: Vec<_> = world.rooms.values().flat_map(|r| &r.deposits).collect();
        let cores = structures().filter(|s| s.structure_type() == StructureType::InvaderCore);
        assert_eq!((banks.len(), deposits.len(), cores.count()), (1, 1, 1));

        let power = banks[0].store.amount(ResourceType::Power);
        assert!(
            (POWER_BANK_CAPACITY_MIN..POWER_BANK_CAPACITY_MAX).contains(&power)
                || power >= POWER_BANK_CAPACITY_MAX + POWER_BANK_CAPACITY_MIN
        );
        let on_wall_spot = |room: &RoomState, pos: Pos| {
            (5..=44).contains(&pos.x())
                && (5..=44).contains(&pos.y())
                && room.terrain.get(pos) == TileTerrain::Wall
                && overtick_types::Direction::ALL
                    .into_iter()
                    .filter_map(|d| pos.step(d))
                    .any(|n| room.terrain.get(n) != TileTerrain::Wall)
        };
        for room in world.rooms.values() {
            for s in
                room.structures.iter().filter(|s| s.structure_type() == StructureType::PowerBank)
            {
                assert!(on_wall_spot(room, s.pos));
            }
            for d in &room.deposits {
                assert!(on_wall_spot(room, d.pos));
            }
        }
    }

    #[test]
    fn strongholds_differ_between_sectors() {
        let mut world = generate_sector_world(SectorConfig::multi_sector(4, 4, 1));
        spawn_sk_stronghold(&mut world, 1, 0);
        let (mut levels, mut deposits) = (BTreeSet::new(), BTreeSet::new());
        for s in world.rooms.values().flat_map(|r| &r.structures) {
            if let StructureData::InvaderCore { level, deposit_type, .. } = &s.data {
                levels.insert(*level);
                deposits.insert(format!("{deposit_type:?}"));
            }
        }
        assert!(levels.len() > 2 && deposits.len() > 2, "{levels:?} {deposits:?}");
    }

    #[test]
    fn invader_bodies_match_official_tables_and_boost_tiers() {
        let body = invader_body(InvaderRole::Melee, InvaderSize::Big, true, false);
        let kinds: Vec<BodyPartType> = body.iter().map(|p| p.kind).collect();
        assert_eq!(kinds.len(), 50);
        assert_eq!(&kinds[..17], &[[T; 16].as_slice(), &[M]].concat()[..]);
        assert_eq!(&kinds[40..], &[R, R, R, W, W, W, W, A, A, M]);
        assert_eq!(body[0].boost, Some(ResourceType::GhodiumOxide));
        assert!(body.iter().filter(|p| p.kind == M).all(|p| p.boost.is_none()));

        let center = invader_body(InvaderRole::Healer, InvaderSize::Small, true, true);
        assert_eq!(center.len(), 10);
        assert_eq!(center[4].boost, Some(ResourceType::CatalyzedLemergiumAlkalide));
        let ranged = invader_body(InvaderRole::Ranged, InvaderSize::Small, false, false);
        assert!(ranged.iter().all(|p| p.boost.is_none()));
        assert_eq!(ranged.iter().filter(|p| p.kind == R).count(), 3);
    }

    #[test]
    fn raid_squads_follow_create_raid_probability_tree() {
        let normal = RoomName::from_coords(2, -3);
        let sk = RoomName::from_coords(4, -5);
        let tier2 = [ResourceType::GhodiumAlkalide, ResourceType::UtriumAcid];
        let mut singles = 0;
        for seed in 0..2_000u64 {
            let small = plan_invader_squad(normal, 3, 40, seed);
            assert!(small.iter().all(|b| b.len() == 10));
            assert_eq!(small[0].iter().filter(|p| p.kind == A).count(), 1, "leader is melee");
            singles += usize::from(small.len() == 1);

            let big = plan_invader_squad(normal, 5, 40, seed);
            assert!(big.len() <= 2 && big.iter().all(|b| b.len() == 50));
            let rcl8 = plan_invader_squad(normal, 8, 3, seed);
            assert!(rcl8.len() <= 3, "capped by exit tiles");

            let keeper = plan_invader_squad(sk, 0, 40, seed);
            assert!((2..=5).contains(&keeper.len()));
            assert!(keeper.iter().all(|b| b.len() == 10));
            assert!(keeper[0].iter().any(|p| p.kind == R), "SK raids lead with a ranger");
            for part in keeper.iter().flatten().filter(|p| p.kind == T) {
                assert!(part.boost.is_none_or(|b| b == ResourceType::CatalyzedGhodiumAlkalide));
            }
            for part in [small, big, rcl8].iter().flatten().flatten() {
                assert!(part.boost.is_none_or(|b| !tier2.contains(&b)));
            }
        }
        assert!((1_700..=1_900).contains(&singles), "~90% single invaders, got {singles}");
    }

    #[test]
    fn harvest_raid_needs_sector_core_and_free_exit() {
        let mut world = generate_sector_world(SectorConfig::default());
        let room = first_room(&world, RoomKind::Normal);
        world.rooms.get_mut(&room).unwrap().sources[0].invader_harvested = 300_000;
        let director = WorldDirectorMod::new(DirectorConfig { invader_raids: true, ..OFF });
        let invaders =
            |w: &World| w.rooms[&room].creeps.iter().filter(|c| c.owner == UserId::INVADER).count();

        world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
        assert_eq!(invaders(&world), 0, "no invader core in the sector");
        assert_eq!(world.rooms[&room].sources[0].invader_harvested, 300_000);

        let sk = first_room(&world, RoomKind::SourceKeeper);
        crate::stronghold::spawn_stronghold(&mut world, sk, 1, Some(10), 1).expect("core");
        let mut owned = Vec::new();
        for (side, (dx, dy)) in [(0, -1), (0, 1), (-1, 0), (1, 0)].into_iter().enumerate() {
            let next = RoomName::from_coords(room.wx + dx, room.wy + dy);
            let controller = world.rooms.get(&next).and_then(|r| r.controller()).map(|c| c.id);
            if let Some(id) = controller {
                owned.push((next, id));
                continue;
            }
            let terrain = &mut world.rooms.get_mut(&room).unwrap().terrain;
            for i in 0..ROOM_SIZE {
                let (x, y) = [(i, 0), (i, 49), (0, i), (49, i)][side];
                terrain.set(Pos::new(x, y).unwrap(), TileTerrain::Wall);
            }
        }
        let set_owner = |world: &mut World, owner| {
            for (name, id) in &owned {
                world.rooms.get_mut(name).unwrap().structure_mut(*id).unwrap().owner = owner;
            }
        };
        set_owner(&mut world, Some(UserId(10)));
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
        assert_eq!(invaders(&world), 0, "every exit leads to an owned room");
        assert_eq!(world.rooms[&room].sources[0].invader_harvested, 300_000);
        set_owner(&mut world, None);
        world.rooms.get_mut(&room).unwrap().creeps.clear();
        world.rooms.get_mut(&room).unwrap().sources[0].invader_harvested = 300_000;
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
        let raiders: Vec<&Creep> =
            world.rooms[&room].creeps.iter().filter(|c| c.owner == UserId::INVADER).collect();
        assert!(!raiders.is_empty());
        assert!(raiders.iter().all(|c| c.pos.is_edge()), "raiders enter on border tiles");
        assert!(raiders.iter().all(|c| c.body.len() == 10), "unowned room gets small invaders");
        assert_eq!(world.rooms[&room].sources[0].invader_harvested, 0);
        let goal = world.invader_goal[&room];
        assert!(goal == 0 || (70_000..260_000).contains(&goal), "re-rolled goal {goal}");
    }

    #[test]
    fn npc_orders_follow_recreate_npc_orders_and_support_deals() {
        use overtick_types::{
            GlobalIntent, MarketAction,
            constants::{TERMINAL_CAPACITY, TERMINAL_HITS},
        };

        let mut world = generate_sector_world(SectorConfig::default());
        let u1 = UserId(10);
        world.register_user(u1, "trader");
        world.users.get_mut(&u1).unwrap().credits_milli = 100_000_000_000;
        let normal_room = first_room(&world, RoomKind::Normal);
        {
            let room = world.rooms.get_mut(&normal_room).unwrap();
            if let Some(ctrl) =
                room.structures.iter_mut().find(|s| s.structure_type() == StructureType::Controller)
            {
                ctrl.owner = Some(u1);
                if let StructureData::Controller { level, .. } = &mut ctrl.data {
                    *level = 6;
                }
            }
            let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
            store.add(ResourceType::Energy, 100_000);
            room.structures.push(Structure {
                id: ObjId::from_u64(888),
                pos: Pos::new(25, 25).unwrap(),
                owner: Some(u1),
                hits: TERMINAL_HITS,
                hits_max: TERMINAL_HITS,
                store,
                off: false,
                data: StructureData::Terminal { cooldown_time: 0 },
            });
        }
        world.active_rooms.insert(normal_room);

        let director = WorldDirectorMod::new(DirectorConfig { npc_market: true, ..OFF });
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &director);
        let npc: Vec<MarketOrder> =
            world.orders.values().filter(|o| o.user.is_none()).cloned().collect();
        let sell = npc
            .iter()
            .find(|o| o.order_type == OrderType::Sell && o.resource_type != ResourceType::Energy)
            .cloned()
            .expect("mineral sell order");
        assert_eq!(sell.total_amount, 200_000);
        assert_eq!(sell.price_milli, npc_sell_price(sell.resource_type));
        for o in &npc {
            let expected = match (o.order_type, o.resource_type) {
                (OrderType::Buy, _) => (100_000, 1_000),
                (_, ResourceType::Energy) => (200_000, 1_000),
                (_, r) => (200_000, npc_sell_price(r)),
            };
            assert_eq!((o.total_amount, o.price_milli), expected);
        }

        let deal = GlobalIntent::Market(MarketAction::Deal {
            order_id: sell.id,
            amount: 100,
            target_room: Some(normal_room),
        });
        let report = world.step_with_global_and_mod(&BTreeMap::new(), &[(u1, deal)], &director);
        assert_eq!(report.global_codes, vec![overtick_types::ErrorCode::Ok]);
        assert_eq!(world.orders[&sell.id].remaining_amount, sell.remaining_amount - 100);

        world.time = sell.created + 3_999;
        let _ = restock_npc_market_orders(&mut world, 99 ^ 0x6666);
        assert!(world.orders.contains_key(&sell.id), "orders live at least 4000 ticks");
        world.time = sell.created + 6_000;
        let _ = restock_npc_market_orders(&mut world, 99 ^ 0x6666);
        assert!(!world.orders.contains_key(&sell.id), "batch replaced within 6000 ticks");
    }
}
