use std::panic::{AssertUnwindSafe, catch_unwind};

use overtick_engine::{stronghold_population, stronghold_template_for_level};
use overtick_types::{
    COMMODITIES, Color, CommodityRecipe, Flag, SpawningCreep,
    boosts::{REACTIONS, can_boost_part},
    constants::{
        CARRY_CAPACITY, CONTAINER_DECAY, CREEP_SPAWN_TIME, DEPOSIT_DECAY_TIME, EXTENSION_HITS,
        INVADER_CORE_HITS, LAB_ENERGY_CAPACITY, LAB_MINERAL_CAPACITY, MINERAL_DENSITY,
        MINERAL_REGEN_TIME, NUKE_LAND_TIME, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY,
        NUKER_HITS, OBSERVER_HITS, POWER_BANK_HITS, POWER_CREEP_CARRY, POWER_CREEP_HITS,
        RAMPART_DECAY_AMOUNT, RAMPART_DECAY_TIME, RAMPART_HITS_MAX, RESOURCES_ALL,
        ROAD_DECAY_AMOUNT, ROAD_DECAY_TIME, ROAD_HITS, SOURCE_ENERGY_CAPACITY,
        SOURCE_ENERGY_KEEPER_CAPACITY, SPAWN_ENERGY_CAPACITY, STRONGHOLD_RAMPART_HITS,
        TERMINAL_CAPACITY, TERMINAL_HITS, TERMINAL_NODE_HITS, TERMINAL_NODE_REPAIR_PER_TICK,
        TOWER_ENERGY_COST, WALL_HITS_MAX, controller_structures,
    },
};
use smol_str::SmolStr;

use crate::oracle::*;

pub(crate) const START: u32 = 1000;
const ARENA: std::ops::RangeInclusive<u8> = 18..=31;

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    pub(crate) fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + self.below(u64::from(hi - lo + 1)) as u32
    }

    pub(crate) fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    pub(crate) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        *self.pick_ref(items)
    }

    pub(crate) fn pick_ref<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

type Ticks = Vec<Vec<(UserId, Intent)>>;

#[derive(Clone)]
pub(crate) struct Case {
    room: RoomState,
    ticks: Ticks,
}

struct Gen {
    rng: Rng,
    free: Vec<Pos>,
    next_id: u64,
}

impl Gen {
    fn raw_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn id(&mut self) -> ObjId {
        ObjId::from_u64(self.raw_id())
    }

    fn tile(&mut self) -> Pos {
        let i = self.rng.below(self.free.len() as u64) as usize;
        self.free.swap_remove(i)
    }

    /// A free tile within `range` of `center`, or anywhere if none is left there.
    fn tile_near(&mut self, center: Pos, range: u8) -> Pos {
        let near: Vec<usize> =
            (0..self.free.len()).filter(|&i| self.free[i].in_range_to(center, range)).collect();
        if near.is_empty() {
            return self.tile();
        }
        let i = near[self.rng.below(near.len() as u64) as usize];
        self.free.swap_remove(i)
    }
}

const MINERALS: [ResourceType; 5] = [
    ResourceType::Hydrogen,
    ResourceType::Oxygen,
    ResourceType::Utrium,
    ResourceType::Hydroxide,
    ResourceType::UtriumHydride,
];

const PARTS: [BodyPartType; 8] = [
    BodyPartType::Work,
    BodyPartType::Carry,
    BodyPartType::Move,
    BodyPartType::Attack,
    BodyPartType::RangedAttack,
    BodyPartType::Heal,
    BodyPartType::Tough,
    BodyPartType::Claim,
];

/// A boost for the part; carry stays unboosted so the store capacity stays exact.
fn boost_for(rng: &mut Rng, part: BodyPartType) -> Option<ResourceType> {
    let fits = |r: &ResourceType| part != BodyPartType::Carry && can_boost_part(part, *r);
    let fitting: Vec<_> = RESOURCES_ALL.into_iter().filter(fits).collect();
    (!fitting.is_empty()).then(|| rng.pick(&fitting))
}

fn gen_terrain(rng: &mut Rng) -> Terrain {
    let mut terrain = Terrain::plain();
    for x in ARENA {
        for y in ARENA {
            let pos = Pos::new(x, y).unwrap();
            match rng.below(100) {
                0..=6 => terrain.set(pos, TileTerrain::Wall),
                7..=14 => terrain.set(pos, TileTerrain::Swamp),
                _ => {}
            }
        }
    }
    terrain
}

fn gen_creep(g: &mut Gen, i: usize, owner: UserId) -> Creep {
    let len = g.rng.range(1, 6) as usize;
    let mut parts: Vec<BodyPartType> = (0..len).map(|_| g.rng.pick(&PARTS)).collect();
    if g.rng.chance(70) {
        parts.push(BodyPartType::Move);
    }
    let mut c = Creep::new(g.id(), format!("c{i}"), owner, g.tile(), &parts);
    for p in &mut c.body {
        if g.rng.chance(20) {
            p.boost = boost_for(&mut g.rng, p.kind);
        }
    }
    // Damage always eats the body front to back, which official `_hasActiveBodypart` relies on.
    if g.rng.chance(30) {
        let mut damage = g.rng.range(1, c.hits_max - 1);
        for p in &mut c.body {
            let taken = damage.min(u32::from(p.hits));
            p.hits -= taken as u8;
            damage -= taken;
        }
    }
    c.hits = c.body.iter().map(|p| u32::from(p.hits)).sum();
    let cap = c.store.capacity_for(ResourceType::Energy).unwrap_or(0);
    let energy = g.rng.range(0, cap);
    c.store.add_unchecked(ResourceType::Energy, energy);
    if g.rng.chance(20) {
        c.store.add_unchecked(g.rng.pick(&MINERALS), g.rng.range(0, cap - energy));
    }
    c.age_time = Some(START + g.rng.range(1, 1500));
    c.fatigue = if g.rng.chance(20) { g.rng.range(1, 6) * 2 } else { 0 };
    c
}

/// Spends `level` points like `upgradePowerCreep` does: each power level needs the
/// creep level its `POWER_INFO` row names.
fn gen_powers(rng: &mut Rng, level: u8) -> (u8, BTreeMap<PowerId, PowerState>) {
    let mut powers: BTreeMap<PowerId, PowerState> = BTreeMap::new();
    let mut spent = 0u8;
    for _ in 0..level {
        let open: Vec<PowerId> = (1..=19u16)
            .filter_map(PowerId::from_u16)
            .filter(|p| {
                let have = powers.get(p).map_or(0, |s| s.level);
                have < 5 && p.info().level[usize::from(have)] <= spent
            })
            .collect();
        if open.is_empty() {
            break;
        }
        let pid = rng.pick(&open);
        powers.entry(pid).or_insert(PowerState { level: 0, cooldown_time: 0 }).level += 1;
        spent += 1;
    }
    for st in powers.values_mut() {
        if rng.chance(30) {
            st.cooldown_time = START + rng.range(1, 50);
        }
    }
    (spent, powers)
}

fn gen_power_creep(g: &mut Gen, i: usize, owner: UserId) -> PowerCreep {
    let points = g.rng.range(0, 25) as u8;
    let (level, powers) = gen_powers(&mut g.rng, points);
    let per_level = u32::from(level) + 1;
    let hits_max = POWER_CREEP_HITS * per_level;
    let mut store = Store::with_general_capacity(POWER_CREEP_CARRY * per_level);
    store.add_unchecked(ResourceType::Ops, g.rng.range(0, POWER_CREEP_CARRY * per_level));
    PowerCreep {
        id: g.id(),
        name: format!("pc{i}").into(),
        owner,
        class: PowerClass::Operator,
        pos: g.tile(),
        level,
        hits: if g.rng.chance(30) { g.rng.range(1, hits_max) } else { hits_max },
        hits_max,
        age_time: START + g.rng.range(1, 5000),
        store,
        powers,
        say: None,
    }
}

fn gen_npcs(g: &mut Gen, room: &mut RoomState, invaders: bool) {
    for i in 0..if invaders { g.rng.range(0, 2) } else { 0 } {
        let parts = [
            BodyPartType::Attack,
            BodyPartType::RangedAttack,
            BodyPartType::Heal,
            BodyPartType::Work,
        ];
        let mut body: Vec<BodyPartType> =
            (0..g.rng.range(1, 4)).map(|_| g.rng.pick(&parts)).collect();
        body.push(BodyPartType::Move);
        let mut c = Creep::new(g.id(), format!("invader{i}"), UserId::INVADER, g.tile(), &body);
        c.age_time = Some(START + g.rng.range(1, 1500));
        room.creeps.push(c);
    }
    let lairs: Vec<(ObjId, Pos)> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::KeeperLair)
        .map(|s| (s.id, s.pos))
        .collect();
    for (id, pos) in lairs {
        // Spawned on its lair and named after it (`keeper-lairs/tick.js`).
        if g.rng.chance(70) {
            let body = [
                BodyPartType::Tough,
                BodyPartType::Attack,
                BodyPartType::RangedAttack,
                BodyPartType::Move,
            ];
            let mut c =
                Creep::new(g.id(), format!("Keeper{id}"), UserId::SOURCE_KEEPER, pos, &body);
            c.age_time = Some(START + g.rng.range(1, 300));
            room.creeps.push(c);
        }
    }
}

fn gen_lair(g: &mut Gen, room: &mut RoomState) {
    let (id, pos) = (g.id(), g.tile());
    let next_spawn_time = g.rng.chance(50).then(|| START + g.rng.range(1, 5));
    let data = StructureData::KeeperLair { next_spawn_time };
    room.structures.push(plain_structure(id, pos, None, 0, 0, data));
}

/// A stronghold core, deployed with towers and ramparts or still deploying.
/// Level 0 cores reserve plain rooms; strongholds of level 1..=5 hold keeper rooms.
fn gen_stronghold(g: &mut Gen, room: &mut RoomState, levels: std::ops::RangeInclusive<u32>) {
    let level = g.rng.range(*levels.start(), *levels.end()) as u8;
    let (core_id, core_pos) = (g.id(), g.tile());
    let deploy_time = (level > 0 && g.rng.chance(40)).then(|| START + g.rng.range(1, 4));
    let data = StructureData::InvaderCore {
        level,
        deploy_time,
        template_name: stronghold_template_for_level(level).map(|t| t.name.into()),
        deposit_type: None,
        spawning: None,
        stronghold_id: Some(core_id),
        next_expand_time: None,
    };
    let mut core = plain_structure(
        core_id,
        core_pos,
        Some(UserId::INVADER),
        INVADER_CORE_HITS,
        INVADER_CORE_HITS,
        data,
    );
    core.hits =
        if g.rng.chance(20) { g.rng.range(1, INVADER_CORE_HITS) } else { INVADER_CORE_HITS };
    room.structures.push(core);
    if let Some(deploy_time) = deploy_time {
        place_deploying_stronghold(room, core_id, core_pos, level, deploy_time, &mut || g.id());
        return;
    }
    let collapse = if g.rng.chance(15) { START + g.rng.range(1, 6) } else { START + 50_000 };
    let collapse_timer = Effect { id: EffectId::COLLAPSE_TIMER, level: 0, end_time: collapse };
    room.effects.insert(core_id, SmallVec::from_elem(collapse_timer, 1));

    let rampart_at = |g: &mut Gen, room: &mut RoomState, pos: Pos| {
        let id = g.id();
        let hits_goal = STRONGHOLD_RAMPART_HITS[usize::from(level)].max(1000);
        let data = StructureData::Rampart { is_public: false, next_decay_time: collapse };
        let hits = g.rng.range(1, hits_goal + hits_goal / 5);
        room.structures.push(plain_structure(
            id,
            pos,
            Some(UserId::INVADER),
            hits,
            RAMPART_HITS_MAX[8],
            data,
        ));
        room.effects.insert(id, SmallVec::from_elem(collapse_timer, 1));
    };
    for _ in 0..g.rng.range(0, 2) {
        let (id, pos) = (g.id(), g.tile());
        let mut tower = plain_structure(
            id,
            pos,
            Some(UserId::INVADER),
            TOWER_HITS,
            TOWER_HITS,
            StructureData::Tower,
        );
        tower.store = Store::with_resource_capacity(ResourceType::Energy, TOWER_CAPACITY);
        // Below level 4 official refills towers on a `Math.random()` roll (docs/DIVERGENCES.md);
        // keep them full enough that no roll matters within a case.
        let low = if (1..=3).contains(&level) { (2 + LONGEST_RUN) * TOWER_ENERGY_COST } else { 0 };
        tower.store.add_unchecked(ResourceType::Energy, g.rng.range(low, TOWER_CAPACITY));
        room.structures.push(tower);
        room.effects.insert(id, SmallVec::from_elem(collapse_timer, 1));
        if g.rng.chance(60) {
            rampart_at(g, room, pos);
        }
    }
    for _ in 0..g.rng.range(0, 3) {
        let pos = g.tile();
        rampart_at(g, room, pos);
    }
}

/// Part of a deployed core's `defender{i}` population, one of them perhaps mid-spawn.
fn gen_stronghold_defenders(g: &mut Gen, room: &mut RoomState) {
    let core = room.structures.iter().find_map(|s| match s.data {
        StructureData::InvaderCore { level, deploy_time: None, .. } => Some((s.id, s.pos, level)),
        _ => None,
    });
    let Some((core_id, core_pos, level)) = core else {
        return;
    };
    let collapse = room.effects[&core_id][0].end_time;
    let mut spawning = None;
    for (i, d) in stronghold_population(level, core_id).into_iter().enumerate() {
        if !g.rng.chance(70) {
            if spawning.is_none() && g.rng.chance(50) {
                let mut c =
                    Creep::new(g.id(), format!("defender{i}"), UserId::INVADER, core_pos, &[]);
                c.body = d.body;
                c.hits_max = 100 * c.body.len() as u32;
                c.hits = c.hits_max;
                c.spawning = true;
                c.stronghold_id = Some(core_id);
                c.age_time = Some(collapse);
                spawning = Some(SpawningCreep {
                    name: c.name.clone(),
                    need_time: 150,
                    spawn_time: START + g.rng.range(1, 4),
                    directions: SmallVec::new(),
                });
                room.creeps.push(c);
            }
            continue;
        }
        let kinds: Vec<BodyPartType> = d.body.iter().map(|p| p.kind).collect();
        let mut c = Creep::new(g.id(), format!("defender{i}"), UserId::INVADER, g.tile(), &kinds);
        c.body = d.body;
        c.stronghold_id = Some(core_id);
        c.age_time = Some(collapse);
        let carry = c.store.capacity_for(ResourceType::Energy).unwrap_or(0);
        c.store.add_unchecked(ResourceType::Energy, g.rng.range(0, carry));
        if g.rng.chance(30) {
            c.hits = g.rng.range(1, c.hits_max);
            let mut left = c.hits;
            for part in c.body.iter_mut().rev() {
                part.hits = left.min(100) as u8;
                left = left.saturating_sub(100);
            }
        }
        room.creeps.push(c);
    }
    if let Some(core) = room.structure_mut(core_id)
        && let StructureData::InvaderCore { spawning: slot, .. } = &mut core.data
    {
        *slot = spawning;
    }
}

fn plain_structure(
    id: ObjId,
    pos: Pos,
    owner: Option<UserId>,
    hits: u32,
    hits_max: u32,
    data: StructureData,
) -> Structure {
    Structure { id, pos, owner, hits, hits_max, store: Store::default(), off: false, data }
}

/// Up to four labs within reaction range of the first, stocked around one reaction: its two
/// reagents, its product (for `reverseReaction`) and a boost.
fn gen_labs(g: &mut Gen) -> Vec<Structure> {
    let (a, b, product) = g.rng.pick(REACTIONS);
    let mut out = Vec::new();
    let mut center = None;
    for i in 0..g.rng.range(0, 4) {
        let pos = match center {
            Some(c) => g.tile_near(c, 2),
            None => *center.insert(g.tile()),
        };
        let mineral = match i {
            0 => a,
            1 => b,
            2 => product,
            _ => {
                let part = g.rng.pick(&PARTS);
                boost_for(&mut g.rng, part).unwrap_or(product)
            }
        };
        let amount = if g.rng.chance(70) {
            5 * g.rng.range(0, LAB_MINERAL_CAPACITY / 5)
        } else {
            g.rng.range(0, LAB_MINERAL_CAPACITY)
        };
        let stock = (amount > 0 && g.rng.chance(85)).then_some((mineral, amount));
        let (id, energy) = (g.raw_id(), g.rng.range(0, LAB_ENERGY_CAPACITY));
        let mut lab = make_lab(id, pos, U1, energy, stock);
        if g.rng.chance(30) {
            lab.data = StructureData::Lab { cooldown_time: START + g.rng.range(0, 3) };
        }
        out.push(lab);
    }
    out
}

/// Roads, tunnels through walls among them; returns the bare road tiles creeps may stand on.
fn gen_roads(g: &mut Gen, room: &mut RoomState, mut walls: Vec<Pos>) -> Vec<Pos> {
    let mut trails = Vec::new();
    for _ in 0..g.rng.range(0, 5) {
        let pos = match g.rng.below(10) {
            0 if !walls.is_empty() => walls.swap_remove(g.rng.below(walls.len() as u64) as usize),
            1..4 => match room.structures.iter().find(|s| {
                matches!(s.data, StructureData::Rampart { .. } | StructureData::Container { .. })
                    && !room
                        .structures
                        .iter()
                        .any(|o| o.pos == s.pos && o.structure_type() == StructureType::Road)
            }) {
                Some(s) => s.pos,
                None => continue,
            },
            _ => {
                let pos = g.tile();
                trails.push(pos);
                pos
            }
        };
        let hits_max = ROAD_HITS * room.terrain.road_multiplier(pos);
        let hits = if g.rng.chance(20) {
            g.rng.range(1, 2 * ROAD_DECAY_AMOUNT)
        } else {
            g.rng.range(1, hits_max)
        };
        let next_decay_time = if g.rng.chance(30) {
            START + g.rng.range(0, 12)
        } else {
            START + g.rng.range(1, ROAD_DECAY_TIME)
        };
        let data = StructureData::Road { next_decay_time };
        room.structures.push(plain_structure(
            g.id(),
            pos,
            None,
            hits.min(hits_max),
            hits_max,
            data,
        ));
    }
    trails
}

/// Sites the room allows: anything in an owned room, roads and containers elsewhere.
fn gen_sites(g: &mut Gen, room: &mut RoomState, kind: RoomKind, owned: bool) {
    let types: &[StructureType] = if owned {
        &[
            StructureType::Road,
            StructureType::Extension,
            StructureType::Rampart,
            StructureType::Container,
            StructureType::Tower,
            StructureType::Spawn,
            StructureType::ConstructedWall,
            StructureType::Link,
            StructureType::Storage,
        ]
    } else {
        &[StructureType::Road, StructureType::Container]
    };
    let max = if kind == RoomKind::Highway || kind == RoomKind::Center { 1 } else { 3 };
    for i in 0..g.rng.range(0, max) {
        let structure_type = g.rng.pick(types);
        let owner = if owned && g.rng.chance(85) { U1 } else { g.rng.pick(&[U1, U2]) };
        let covered = room
            .structures
            .iter()
            .filter(|s| s.owner == Some(owner) && s.structure_type() != StructureType::Rampart)
            .map(|s| s.pos)
            .find(|p| {
                !room
                    .structures
                    .iter()
                    .any(|o| o.pos == *p && o.structure_type() == StructureType::Rampart)
            });
        let pos = match covered {
            Some(p) if structure_type == StructureType::Rampart && g.rng.chance(50) => p,
            _ => g.tile(),
        };
        let multiplier = if structure_type == StructureType::Road {
            room.terrain.road_multiplier(pos)
        } else {
            1
        };
        let progress_total = structure_type.construction_cost() * multiplier;
        let progress = match g.rng.chance(30) {
            true => progress_total - g.rng.range(0, 10).min(progress_total - 1) - 1,
            false => g.rng.range(0, progress_total),
        };
        let name = (structure_type == StructureType::Spawn).then(|| format!("Site{i}").into());
        let id = g.id();
        room.sites.push(ConstructionSite {
            id,
            pos,
            owner,
            structure_type,
            progress,
            progress_total,
            name,
        });
    }
}

/// Gives the creep a `kind` part in place of one that is neither that nor a carry, so the store
/// it holds still fits; a new carry widens the store.
fn fit_part(c: &mut Creep, kind: BodyPartType) {
    if c.body.iter().any(|p| p.kind == kind) {
        return;
    }
    let spare =
        c.body.iter_mut().find(|p| !matches!(p.kind, BodyPartType::Work | BodyPartType::Carry));
    if let Some(part) = spare {
        part.kind = kind;
        part.boost = None;
    }
    let carries = c.body.iter().filter(|p| p.kind == BodyPartType::Carry).count() as u32;
    c.store.set_general_capacity(carries * CARRY_CAPACITY);
}

/// A builder or upgrader carries a working part and the energy to use it.
fn make_builder(g: &mut Gen, c: &mut Creep) {
    fit_part(c, BodyPartType::Work);
    fit_part(c, BodyPartType::Carry);
    let cap = c.store.capacity_for(ResourceType::Energy).unwrap_or(0);
    let free = cap.saturating_sub(c.store.used());
    c.store.add_unchecked(ResourceType::Energy, g.rng.range(0, free));
}

/// A hauler carries some energy, and often room for more.
fn make_hauler(g: &mut Gen, c: &mut Creep) {
    fit_part(c, BodyPartType::Carry);
    let free =
        c.store.capacity_for(ResourceType::Energy).unwrap_or(0).saturating_sub(c.store.used());
    if free > 0 && g.rng.chance(60) {
        c.store.add_unchecked(ResourceType::Energy, g.rng.range(1, free));
    }
}

/// Some spawns are mid-spawn: the creep sits on its spawn until born.
fn gen_spawning(g: &mut Gen, room: &mut RoomState) {
    let spawns: Vec<(ObjId, Pos)> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::Spawn)
        .map(|s| (s.id, s.pos))
        .collect();
    for (id, pos) in spawns {
        if !g.rng.chance(40) {
            continue;
        }
        let parts: Vec<BodyPartType> = (0..g.rng.range(1, 6)).map(|_| g.rng.pick(&PARTS)).collect();
        let need_time = CREEP_SPAWN_TIME * parts.len() as u32;
        let creep_id = g.id();
        let name = format!("s{creep_id}");
        let mut c = Creep::new(creep_id, name.clone(), U1, pos, &parts);
        c.spawning = true;
        c.age_time = None;
        let directions = if g.rng.chance(50) {
            SmallVec::new()
        } else {
            (0..g.rng.range(1, 4)).map(|_| g.rng.pick(&Direction::ALL)).collect()
        };
        let spawn_time = START + g.rng.range(0, 4.min(need_time));
        room.creeps.push(c);
        if let Some(s) = room.structure_mut(id)
            && let StructureData::Spawn { spawning, .. } = &mut s.data
        {
            *spawning =
                Some(SpawningCreep { name: name.into(), need_time, spawn_time, directions });
        }
    }
}

/// What creeps harvest: sources, minerals and deposits.
fn harvestable(room: &RoomState) -> Vec<(ObjId, Pos)> {
    let sources = room.sources.iter().map(|s| (s.id, s.pos));
    let minerals = room.minerals.iter().map(|m| (m.id, m.pos));
    sources.chain(minerals).chain(room.deposits.iter().map(|d| (d.id, d.pos))).collect()
}

fn harvest_spots(room: &RoomState) -> Vec<Pos> {
    harvestable(room).into_iter().map(|(_, p)| p).collect()
}

/// Deposits appear only in highway rooms; heavy harvesting has stretched their cooldown.
fn gen_deposit(g: &mut Gen, room: &mut RoomState) {
    let (id, pos) = (g.id(), g.tile());
    let deposit_type = g.rng.pick(&[
        ResourceType::Silicon,
        ResourceType::Metal,
        ResourceType::Biomass,
        ResourceType::Mist,
    ]);
    let harvested = if g.rng.chance(30) { g.rng.range(0, 100) } else { g.rng.range(0, 60_000) };
    let cooldown_time = if g.rng.chance(50) { 0 } else { START + g.rng.range(0, 5) };
    let decay_time = if g.rng.chance(20) {
        START + g.rng.range(1, 5)
    } else {
        START + g.rng.range(100, DEPOSIT_DECAY_TIME)
    };
    room.deposits.push(Deposit { id, pos, deposit_type, harvested, cooldown_time, decay_time });
}

/// Containers stand anywhere, most beside what gets harvested, holding what was mined there.
fn gen_containers(g: &mut Gen, room: &mut RoomState) {
    let spots = harvest_spots(room);
    let mined: Vec<ResourceType> = room
        .minerals
        .iter()
        .map(|m| m.mineral_type)
        .chain(room.deposits.iter().map(|d| d.deposit_type))
        .collect();
    for _ in 0..g.rng.range(0, 2) {
        let id = g.id();
        let pos = if spots.is_empty() || g.rng.chance(30) {
            g.tile()
        } else {
            let spot = g.rng.pick(&spots);
            g.tile_near(spot, 1)
        };
        let decaying = g.rng.chance(20);
        let hits = if decaying {
            g.rng.range(1, 2 * CONTAINER_DECAY)
        } else {
            g.rng.range(1, CONTAINER_HITS)
        };
        let next_decay_time =
            if decaying { START + g.rng.range(0, 3) } else { START + g.rng.range(1, 500) };
        let data = StructureData::Container { next_decay_time };
        let mut s = plain_structure(id, pos, None, hits, CONTAINER_HITS, data);
        s.store = Store::with_general_capacity(CONTAINER_CAPACITY);
        // A collapsing container keeps room for whatever lands on it: official ticks it before a
        // pile created on its tile this case, overtick after (docs/DIVERGENCES.md §2).
        let full = if decaying { CONTAINER_CAPACITY / 2 } else { CONTAINER_CAPACITY };
        let fill = if g.rng.chance(20) { full } else { g.rng.range(0, full) };
        let energy = g.rng.range(0, fill);
        s.store.add_unchecked(ResourceType::Energy, energy);
        if let Some(&r) = mined.first().filter(|_| g.rng.chance(50)) {
            let r = if mined.len() > 1 { g.rng.pick(&mined) } else { r };
            s.store.add_unchecked(r, fill - energy);
        }
        room.structures.push(s);
    }
}

/// `extractor` holds the owner of one built on the mineral.
fn gen_mineral(g: &mut Gen, room: &mut RoomState, extractor: Option<Option<UserId>>) {
    let (id, pos) = (g.id(), g.tile());
    let regenerates = g.rng.chance(25);
    let density = g.rng.range(1, 4) as u8;
    let amount = match g.rng.below(3) {
        _ if regenerates => 0,
        0 => g.rng.range(1, 20),
        1 => g.rng.range(1, MINERAL_DENSITY[usize::from(density)]),
        _ => 0,
    };
    let next_regeneration_time = match amount {
        0 if regenerates => Some(START + g.rng.range(0, 6)),
        0 if g.rng.chance(50) => Some(START + g.rng.range(10, MINERAL_REGEN_TIME)),
        _ => None,
    };
    let mineral_type = g.rng.pick(&[
        ResourceType::Hydrogen,
        ResourceType::Oxygen,
        ResourceType::Utrium,
        ResourceType::Lemergium,
        ResourceType::Keanium,
        ResourceType::Zynthium,
        ResourceType::Catalyst,
    ]);
    room.minerals.push(Mineral { id, pos, mineral_type, amount, density, next_regeneration_time });
    if g.rng.chance(15) {
        let effect = Effect {
            id: EffectId::PWR_REGEN_MINERAL,
            level: g.rng.range(1, 5) as u8,
            end_time: START + g.rng.range(0, 60),
        };
        room.effects.insert(id, SmallVec::from_elem(effect, 1));
    }
    if let Some(owner) = extractor {
        let cooldown = if g.rng.chance(40) { g.rng.range(1, 5) as u16 } else { 0 };
        let data = StructureData::Extractor { cooldown };
        let hits = if owner.is_some() { EXTRACTOR_HITS } else { 0 };
        room.structures.push(plain_structure(g.id(), pos, owner, hits, hits, data));
    }
}

/// A factory of level 0..=5, stocked for one recipe, maybe operated.
fn gen_factory(g: &mut Gen, room: &mut RoomState) {
    let level = if g.rng.chance(50) { 0 } else { g.rng.range(1, 5) as u8 };
    let cooldown_time = if g.rng.chance(70) { 0 } else { START + g.rng.range(0, 3) };
    let (id, pos) = (g.id(), g.tile());
    let data = StructureData::Factory { level, cooldown_time };
    let mut s = plain_structure(id, pos, Some(U1), FACTORY_HITS, FACTORY_HITS, data);
    s.store = Store::with_general_capacity(FACTORY_CAPACITY);
    let fits: Vec<&CommodityRecipe> =
        COMMODITIES.iter().filter(|r| r.level.is_none_or(|l| l == level)).collect();
    let recipe =
        if g.rng.chance(80) { *g.rng.pick_ref(&fits) } else { g.rng.pick_ref(COMMODITIES) };
    for &(res, amount) in recipe.components {
        let have =
            if g.rng.chance(75) { amount * g.rng.range(1, 2) } else { g.rng.range(0, amount) };
        s.store.add_unchecked(res, have);
    }
    if g.rng.chance(30) {
        s.store.add_unchecked(ResourceType::Energy, g.rng.range(0, 1000));
    }
    room.structures.push(s);
    if level > 0 && g.rng.chance(70) {
        let end_time = START + g.rng.range(1, 1000);
        let effect = Effect { id: EffectId::PWR_OPERATE_FACTORY, level, end_time };
        room.effects.insert(id, SmallVec::from_elem(effect, 1));
    }
}

fn gen_structures(g: &mut Gen, level: u8) -> Vec<Structure> {
    let mut out = Vec::new();
    let n = |g: &mut Gen, max: u32| g.rng.range(0, max);
    // A room that lost levels keeps spawns over its limit; official runs only the nearest.
    let spawns = controller_structures(StructureType::Spawn, level) + u16::from(g.rng.chance(10));
    for _ in 0..spawns {
        let id = g.raw_id();
        let pos = g.tile();
        let e = if g.rng.chance(30) {
            SPAWN_ENERGY_CAPACITY
        } else {
            g.rng.range(0, SPAWN_ENERGY_CAPACITY)
        };
        out.push(make_spawn(id, pos, U1, &format!("Spawn{}", out.len()), e, false));
    }
    for _ in 0..n(g, 4) {
        let (id, pos, e) = (g.raw_id(), g.tile(), g.rng.range(0, 50));
        out.push(make_extension(id, pos, U1, e));
    }
    for _ in 0..controller_structures(StructureType::Tower, level) + u16::from(g.rng.chance(10)) {
        let (id, pos) = (g.raw_id(), g.tile());
        let e = match g.rng.below(10) {
            0..2 => g.rng.range(0, TOWER_ENERGY_COST),
            2..5 => TOWER_CAPACITY,
            _ => g.rng.range(0, TOWER_CAPACITY),
        };
        out.push(make_tower(id, pos, U1, e));
    }
    for _ in 0..n(g, 3) {
        let (id, pos, e, cd) =
            (g.raw_id(), g.tile(), g.rng.range(0, 800), g.rng.range(0, 2) as u16);
        out.push(make_link(id, pos, U1, e, cd));
    }
    out.extend(gen_labs(g));
    for _ in 0..n(g, 2) {
        let (id, pos) = (g.id(), g.tile());
        let hits = g.rng.range(1, 50_000);
        out.push(plain_structure(
            id,
            pos,
            None,
            hits,
            WALL_HITS_MAX,
            StructureData::ConstructedWall { decay_time: None, newbie_wall: false },
        ));
    }
    // Ramparts cover structures or stand alone; a hostile one outlived its builder's claim.
    let covered: Vec<Pos> = out
        .iter()
        .filter(|s| s.structure_type() != StructureType::ConstructedWall)
        .map(|s| s.pos)
        .collect();
    for _ in 0..n(g, 4) {
        let id = g.id();
        let pos = match covered.is_empty() || g.rng.chance(50) {
            true => g.tile(),
            false => g.rng.pick(&covered),
        };
        if out.iter().any(|s| s.pos == pos && s.structure_type() == StructureType::Rampart) {
            continue;
        }
        let owner = if g.rng.chance(85) { U1 } else { U2 };
        let hits_max = RAMPART_HITS_MAX[usize::from(level.max(2))];
        let hits = match g.rng.below(10) {
            0..2 => g.rng.range(1, RAMPART_DECAY_AMOUNT),
            2..4 => hits_max - g.rng.range(0, 2000).min(hits_max - 1),
            _ => g.rng.range(1, 30_000).min(hits_max),
        };
        let next_decay_time = START + g.rng.range(1, RAMPART_DECAY_TIME);
        let data = StructureData::Rampart { is_public: g.rng.chance(30), next_decay_time };
        out.push(plain_structure(id, pos, Some(owner), hits, hits_max, data));
    }
    out
}

/// The kinds of room on the official map, each with only the objects it really holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomKind {
    /// A controller, one or two sources, a mineral; invaders.
    Normal,
    /// Keeper lairs, sources and a mineral, maybe a stronghold; no controller.
    Keeper,
    /// A sector's centre: three sources and a mineral under a neutral extractor; no controller.
    Center,
    /// Power banks; no controller, sources or mineral.
    Highway,
}

impl RoomKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Normal => "W1N1",
            Self::Keeper => "W4N5",
            Self::Center => "W5N5",
            Self::Highway => "W10N1",
        }
    }
}

pub(crate) fn gen_room(rng: Rng) -> RoomState {
    let mut rng = rng;
    let terrain = gen_terrain(&mut rng);
    let mut free = Vec::new();
    for x in ARENA {
        for y in ARENA {
            let pos = Pos::new(x, y).unwrap();
            if terrain.get(pos) != TileTerrain::Wall {
                free.push(pos);
            }
        }
    }
    let walls = wall_tiles(&terrain);
    let mut g = Gen { rng, free, next_id: 0 };
    let owned = g.rng.chance(60);
    let kind = match g.rng.below(100) {
        _ if owned => RoomKind::Normal,
        0..25 => RoomKind::Normal,
        25..60 => RoomKind::Keeper,
        60..75 => RoomKind::Center,
        _ => RoomKind::Highway,
    };
    let mut room = RoomState::empty(kind.name().parse().unwrap(), terrain);

    // Power spawns and observers work only at RCL 8.
    let level = match owned {
        true if g.rng.chance(40) => 8,
        true => g.rng.range(1, 8) as u8,
        false => 0,
    };
    let (cid, cpos) = (g.raw_id(), g.tile());
    let mut controller = make_controller(cid, cpos, owned.then_some(U1), level, None);
    if let StructureData::Controller {
        downgrade_time,
        safe_mode_available,
        safe_mode,
        reservation,
        progress,
        ..
    } = &mut controller.data
    {
        if owned {
            *downgrade_time = Some(START + g.rng.range(100, 20_000));
            *safe_mode_available = g.rng.range(0, 2) as u16;
            *progress = g.rng.range(0, 1000);
            if g.rng.chance(10) {
                *safe_mode = Some(START + g.rng.range(1, 50));
            }
        } else {
            *downgrade_time = None;
            if g.rng.chance(50) {
                let user = g.rng.pick(&[U1, U2]);
                *reservation = Some(Reservation { user, end_time: START + g.rng.range(1, 3000) });
            }
        }
    }
    if kind == RoomKind::Normal {
        room.structures.push(controller);
    }
    if owned {
        room.structures.extend(gen_structures(&mut g, level));
    }
    if owned && g.rng.chance(40) {
        let (id, pos) = (g.id(), g.tile());
        let mut s = plain_structure(
            id,
            pos,
            Some(U1),
            POWER_SPAWN_HITS,
            POWER_SPAWN_HITS,
            StructureData::PowerSpawn,
        );
        s.store = Store::with_resource_capacity(ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY);
        s.store.set_resource_capacity(ResourceType::Power, POWER_SPAWN_POWER_CAPACITY);
        s.store.add_unchecked(ResourceType::Energy, g.rng.range(0, POWER_SPAWN_ENERGY_CAPACITY));
        s.store.add_unchecked(ResourceType::Power, g.rng.range(0, POWER_SPAWN_POWER_CAPACITY));
        room.structures.push(s);
    }
    if owned && g.rng.chance(40) {
        gen_factory(&mut g, &mut room);
    }
    if owned && g.rng.chance(40) {
        let (id, pos) = (g.id(), g.tile());
        let data = StructureData::Observer;
        room.structures.push(plain_structure(
            id,
            pos,
            Some(U1),
            OBSERVER_HITS,
            OBSERVER_HITS,
            data,
        ));
    }
    for s in &room.structures {
        let operated = match s.data {
            StructureData::Lab { .. } => EffectId::PWR_OPERATE_LAB,
            StructureData::PowerSpawn => EffectId::PWR_OPERATE_POWER,
            StructureData::Observer => EffectId::PWR_OPERATE_OBSERVER,
            StructureData::Spawn { .. } if g.rng.chance(50) => EffectId::PWR_DISRUPT_SPAWN,
            StructureData::Spawn { .. } => EffectId::PWR_OPERATE_SPAWN,
            StructureData::Tower if g.rng.chance(50) => EffectId::PWR_DISRUPT_TOWER,
            StructureData::Tower => EffectId::PWR_OPERATE_TOWER,
            StructureData::Rampart { .. } | StructureData::ConstructedWall { .. } => {
                EffectId::PWR_FORTIFY
            }
            _ => continue,
        };
        if g.rng.chance(20) {
            let level = g.rng.range(1, 5) as u8;
            let end_time = START + g.rng.range(0, 10);
            let effect = Effect { id: operated, level, end_time };
            room.effects.insert(s.id, SmallVec::from_elem(effect, 1));
        }
    }
    if owned && level >= 4 && g.rng.chance(50) {
        let (id, pos) = (g.id(), g.tile());
        let mut s =
            plain_structure(id, pos, Some(U1), STORAGE_HITS, STORAGE_HITS, StructureData::Storage);
        s.store = Store::with_general_capacity(STORAGE_CAPACITY);
        s.store.add_unchecked(ResourceType::Energy, g.rng.range(0, 5000));
        s.store.add_unchecked(g.rng.pick(&MINERALS), g.rng.range(0, 500));
        room.structures.push(s);
    }
    if owned && g.rng.chance(40) {
        let (id, pos) = (g.id(), g.tile());
        let cooldown_time = if g.rng.chance(70) { 0 } else { START + g.rng.range(0, 3) };
        let data = StructureData::Nuker { cooldown_time };
        let mut s = plain_structure(id, pos, Some(U1), NUKER_HITS, NUKER_HITS, data);
        s.store = Store::with_resource_capacity(ResourceType::Energy, NUKER_ENERGY_CAPACITY);
        s.store.set_resource_capacity(ResourceType::Ghodium, NUKER_GHODIUM_CAPACITY);
        let fill = |g: &mut Gen, cap: u32| if g.rng.chance(70) { cap } else { g.rng.range(0, cap) };
        let (energy, ghodium) =
            (fill(&mut g, NUKER_ENERGY_CAPACITY), fill(&mut g, NUKER_GHODIUM_CAPACITY));
        s.store.add_unchecked(ResourceType::Energy, energy);
        s.store.add_unchecked(ResourceType::Ghodium, ghodium);
        room.structures.push(s);
    }
    if kind == RoomKind::Highway && g.rng.chance(80) {
        let (id, pos) = (g.id(), g.tile());
        let decay_time = if g.rng.chance(30) {
            START + g.rng.range(1, 5)
        } else {
            START + g.rng.range(100, 5000)
        };
        let hits = if g.rng.chance(50) { g.rng.range(1, 2000) } else { POWER_BANK_HITS };
        let data = StructureData::PowerBank { decay_time };
        let mut s = plain_structure(id, pos, None, hits, POWER_BANK_HITS, data);
        s.store.add_unchecked(ResourceType::Power, g.rng.range(500, 5000));
        room.structures.push(s);
    }
    for _ in 0..g.rng.range(0, 1) {
        let (id, pos) = (g.id(), g.tile());
        let mut store = Store::default();
        store.add_unchecked(ResourceType::Energy, g.rng.range(0, 200));
        store.add_unchecked(g.rng.pick(&MINERALS), g.rng.range(0, 50));
        let creep_owner = g.rng.pick(&[U1, U2]);
        room.tombstones.push(Tombstone {
            id,
            pos,
            creep_id: ObjId::from_u64(0xdead),
            creep_name: "dead".into(),
            creep_owner,
            creep_body: vec![BodyPartType::Move],
            creep_ticks_to_live: Some(100),
            creep_saying: None,
            power_creep: None,
            death_time: START - 5,
            decay_time: START + g.rng.range(1, 10),
            store,
        });
    }
    for _ in 0..g.rng.range(0, 1) {
        let (id, pos) = (g.id(), g.tile());
        let mut store = Store::default();
        store.add_unchecked(ResourceType::Energy, g.rng.range(0, 300));
        room.ruins.push(Ruin {
            id,
            pos,
            structure_id: ObjId::from_u64(0xbeef),
            structure_type: StructureType::Extension,
            structure_owner: Some(U2),
            structure_hits_max: EXTENSION_HITS,
            destroy_time: START - 5,
            decay_time: START + g.rng.range(1, 10),
            store,
        });
    }

    let (sources, capacity) = match kind {
        RoomKind::Normal => (g.rng.range(1, 2), SOURCE_ENERGY_CAPACITY),
        RoomKind::Keeper => (g.rng.range(1, 3), SOURCE_ENERGY_KEEPER_CAPACITY),
        RoomKind::Center => (3, SOURCE_ENERGY_KEEPER_CAPACITY),
        RoomKind::Highway => (0, 0),
    };
    for _ in 0..sources {
        let (sid, spos) = (g.id(), g.tile());
        room.sources.push(Source {
            id: sid,
            pos: spos,
            energy: g.rng.range(0, capacity),
            energy_capacity: capacity,
            next_regeneration_time: g.rng.chance(50).then(|| START + g.rng.range(1, 300)),
            invader_harvested: 0,
        });
    }
    // Every room off the highways has a mineral; keeper and centre rooms' carry a neutral extractor.
    let extractor = match kind {
        RoomKind::Keeper | RoomKind::Center => Some(None),
        _ if owned && g.rng.chance(70) => Some(Some(U1)),
        _ => None,
    };
    if kind != RoomKind::Highway {
        gen_mineral(&mut g, &mut room, extractor);
    }
    if kind == RoomKind::Highway {
        for _ in 0..g.rng.range(0, 2) {
            gen_deposit(&mut g, &mut room);
        }
    }
    gen_containers(&mut g, &mut room);
    let trails = gen_roads(&mut g, &mut room, walls);
    gen_sites(&mut g, &mut room, kind, owned);

    // Like every structure here a core predates the room's other creeps: overtick ticks
    // structures first (docs/DIVERGENCES.md).
    match kind {
        RoomKind::Normal if !owned && g.rng.chance(30) => gen_stronghold(&mut g, &mut room, 0..=0),
        RoomKind::Keeper if g.rng.chance(60) => gen_stronghold(&mut g, &mut room, 1..=5),
        _ => {}
    }
    if kind == RoomKind::Keeper {
        for _ in 0..g.rng.range(1, 2) {
            gen_lair(&mut g, &mut room);
        }
    }
    // A nuke flies 50 000 ticks: it is newer than the room's structures and older than any
    // creep, the order overtick's typed phases assume (docs/DIVERGENCES.md).
    for _ in 0..g.rng.range(0, 2) {
        let (id, pos) = (g.id(), g.tile());
        // Official throws when a nuke hits a power bank (docs/DIVERGENCES.md §4).
        let bank = |s: &Structure| s.structure_type() == StructureType::PowerBank;
        if room.structures.iter().any(|s| bank(s) && s.pos.in_range_to(pos, 2)) {
            continue;
        }
        let land_time = if g.rng.chance(60) {
            START + g.rng.range(1, 4)
        } else {
            START + g.rng.range(10, NUKE_LAND_TIME)
        };
        room.nukes.push(Nuke { id, pos, launch_room: "W3N3".parse().unwrap(), land_time });
    }
    gen_stronghold_defenders(&mut g, &mut room);
    gen_spawning(&mut g, &mut room);
    let mut trails = trails;
    let spots = harvest_spots(&room);
    let spawns: Vec<Pos> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::Spawn)
        .map(|s| s.pos)
        .collect();
    let mut seats: Vec<Pos> = room
        .structures
        .iter()
        .filter(|s| s.structure_type() == StructureType::Container)
        .map(|s| s.pos)
        .collect();
    // Ramparts on their own tile, which their owner's creeps (anyone's, if public) may stand on.
    let mut bastions: Vec<(Pos, Option<UserId>, bool)> = room
        .structures
        .iter()
        .filter_map(|s| match s.data {
            StructureData::Rampart { is_public, .. }
                if room.structures.iter().filter(|o| o.pos == s.pos).count() == 1 =>
            {
                Some((s.pos, s.owner, is_public))
            }
            _ => None,
        })
        .collect();
    // What a creep can hand energy to or take it from.
    let depots: Vec<Pos> = room
        .structures
        .iter()
        .filter(|s| s.store.capacity_for(ResourceType::Energy).is_some_and(|c| c > 0))
        .map(|s| s.pos)
        .chain(room.tombstones.iter().map(|t| t.pos))
        .chain(room.ruins.iter().map(|r| r.pos))
        .collect();
    for i in 0..g.rng.range(2, 7) as usize {
        let owner = if g.rng.chance(60) { U1 } else { U2 };
        let mut c = gen_creep(&mut g, i, owner);
        let labs: Vec<Pos> = room
            .structures
            .iter()
            .filter(|s| matches!(s.data, StructureData::Lab { .. }))
            .map(|s| s.pos)
            .collect();
        let bastion = bastions.iter().position(|&(_, o, public)| public || o == Some(owner));
        let site = room.sites.iter().filter(|s| s.owner == owner).map(|s| s.pos).next();
        let foreign = room.sites.iter().filter(|s| s.owner != owner).map(|s| s.pos).next();
        if let Some(foreign) = foreign
            && g.rng.chance(30)
        {
            c.pos = g.tile_near(foreign, 1);
        } else if owned && g.rng.chance(35) {
            c.pos = g.tile_near(cpos, 3);
            make_builder(&mut g, &mut c);
        } else if !depots.is_empty() && g.rng.chance(30) {
            let depot = g.rng.pick(&depots);
            c.pos = g.tile_near(depot, 1);
            make_hauler(&mut g, &mut c);
        } else if !labs.is_empty() && g.rng.chance(40) {
            let lab = g.rng.pick(&labs);
            c.pos = g.tile_near(lab, 1);
        } else if let Some(b) = bastion
            && g.rng.chance(40)
        {
            c.pos = bastions.swap_remove(b).0;
        } else if !trails.is_empty() && g.rng.chance(25) {
            let i = g.rng.below(trails.len() as u64) as usize;
            c.pos = trails.swap_remove(i);
        } else if let Some(site) = site
            && g.rng.chance(40)
        {
            c.pos = g.tile_near(site, 3);
            make_builder(&mut g, &mut c);
        } else if !spawns.is_empty() && g.rng.chance(30) {
            let spawn = g.rng.pick(&spawns);
            c.pos = g.tile_near(spawn, 1);
        } else if !spots.is_empty() && g.rng.chance(50) {
            let spot = g.rng.pick(&spots);
            // Miners park on a container, which catches what overflows their store.
            let seat = seats.iter().position(|p| p.is_near_to(spot));
            match seat {
                Some(i) if g.rng.chance(60) => c.pos = seats.swap_remove(i),
                _ => c.pos = g.tile_near(spot, 1),
            }
            fit_part(&mut c, BodyPartType::Work);
            if g.rng.chance(40) {
                let cap = c.store.capacity_for(ResourceType::Energy).unwrap_or(0);
                let free = cap.saturating_sub(c.store.used());
                c.store.add_unchecked(ResourceType::Energy, free.saturating_sub(g.rng.range(0, 2)));
            }
        }
        room.creeps.push(c);
    }
    for _ in 0..g.rng.range(0, 2) {
        let (id, pos) = (g.id(), g.tile());
        room.resources.push(DroppedResource {
            id,
            pos,
            resource_type: ResourceType::Energy,
            amount: g.rng.range(1, 500),
        });
    }
    gen_npcs(&mut g, &mut room, kind == RoomKind::Normal);
    // Official deploy kills a power creep on a template tile through creeps/_die, which throws.
    let deploying = room
        .structures
        .iter()
        .any(|s| matches!(s.data, StructureData::InvaderCore { deploy_time: Some(_), .. }));
    for i in 0..if deploying { 0 } else { g.rng.range(0, 2) as usize } {
        let owner = if g.rng.chance(70) { U1 } else { U2 };
        let pc = gen_power_creep(&mut g, i, owner);
        room.power_creeps.push(pc);
    }
    room.power_enabled = g.rng.chance(60);
    room
}

fn room_ids(room: &RoomState) -> Vec<ObjId> {
    room.structures
        .iter()
        .map(|s| s.id)
        .chain(room.creeps.iter().map(|c| c.id))
        .chain(room.power_creeps.iter().map(|c| c.id))
        .chain(room.sources.iter().map(|s| s.id))
        .chain(room.sites.iter().map(|s| s.id))
        .chain(room.resources.iter().map(|r| r.id))
        .chain(room.tombstones.iter().map(|t| t.id))
        .chain(room.ruins.iter().map(|r| r.id))
        .collect()
}

fn creep_action(rng: &mut Rng, target: ObjId) -> CreepAction {
    let resource = if rng.chance(75) { ResourceType::Energy } else { rng.pick(&MINERALS) };
    match rng.below(24) {
        16 => CreepAction::ClaimController(target),
        17 => CreepAction::ReserveController(target),
        18 => CreepAction::AttackController(target),
        19 => CreepAction::GenerateSafeMode(target),
        20 => CreepAction::SignController { target, text: "fuzz".into() },
        21 => CreepAction::Say { message: "hi".into(), is_public: rng.chance(50) },
        22 => CreepAction::Suicide,
        0 => CreepAction::Harvest(target),
        1 => CreepAction::Attack(target),
        2 => CreepAction::RangedAttack(target),
        3 => CreepAction::RangedMassAttack,
        4 => CreepAction::Heal(target),
        5 => CreepAction::RangedHeal(target),
        6 => CreepAction::Build(target),
        7 => CreepAction::Repair(target),
        8 => CreepAction::UpgradeController(target),
        9 => CreepAction::Transfer {
            target,
            resource,
            amount: rng.chance(50).then(|| rng.range(1, 60)),
        },
        10 => CreepAction::Withdraw {
            target,
            resource,
            amount: rng.chance(50).then(|| rng.range(1, 60)),
        },
        11 => CreepAction::Dismantle(target),
        12 => CreepAction::Drop { resource, amount: rng.chance(50).then(|| rng.range(1, 30)) },
        13 => CreepAction::Pickup(target),
        14 => CreepAction::Pull(target),
        _ => CreepAction::MoveToCreep(target),
    }
}

/// Mostly the sensible target: a hostile to shoot, a hurt friend to heal, a worn structure.
fn tower_action(rng: &mut Rng, room: &RoomState, tower: &Structure, target: ObjId) -> TowerAction {
    let owner = tower.owner;
    let sensible = |ids: Vec<ObjId>, rng: &mut Rng| match ids.is_empty() || rng.chance(25) {
        true => target,
        false => rng.pick(&ids),
    };
    let creeps = room.creeps.iter().map(|c| (c.id, c.owner, c.hits < c.hits_max));
    let pcs = room.power_creeps.iter().map(|p| (p.id, p.owner, p.hits < p.hits_max));
    let units: Vec<(ObjId, UserId, bool)> = creeps.chain(pcs).collect();
    match rng.below(3) {
        0 => {
            let foes = units.iter().filter(|u| Some(u.1) != owner).map(|u| u.0).collect();
            TowerAction::Attack(sensible(foes, rng))
        }
        1 => {
            let hurt = units.iter().filter(|u| Some(u.1) == owner && u.2).map(|u| u.0).collect();
            TowerAction::Heal(sensible(hurt, rng))
        }
        _ => {
            let worn =
                room.structures.iter().filter(|s| s.hits < s.hits_max).map(|s| s.id).collect();
            TowerAction::Repair(sensible(worn, rng))
        }
    }
}

fn gen_directions(rng: &mut Rng) -> SmallVec<[Direction; 8]> {
    let len = if rng.chance(10) { 0 } else { rng.range(1, 4) };
    (0..len).map(|_| rng.pick(&Direction::ALL)).collect()
}

/// Names sometimes clash with a live creep; bodies are sometimes long or unaffordable, and the
/// energy may be drawn from a chosen list that can hold the wrong structures.
fn spawn_creep(rng: &mut Rng, room: &RoomState, tick: usize, actor: ObjId) -> SpawnAction {
    let name = match room.creeps.first() {
        Some(c) if rng.chance(10) => c.name.clone(),
        _ => format!("n{tick}{actor}").into(),
    };
    let len = if rng.chance(10) { rng.range(1, 50) } else { rng.range(1, 6) };
    let body = (0..len).map(|_| rng.pick(&PARTS)).collect();
    let directions = rng.chance(50).then(|| gen_directions(rng));
    let energy_structures = rng.chance(40).then(|| {
        let mut ids: Vec<ObjId> = room
            .structures
            .iter()
            .filter(|s| match s.structure_type() {
                StructureType::Spawn | StructureType::Extension => true,
                _ => rng.chance(10),
            })
            .map(|s| s.id)
            .collect();
        for i in (1..ids.len()).rev() {
            ids.swap(i, rng.below(i as u64 + 1) as usize);
        }
        ids.truncate(rng.range(0, ids.len() as u32) as usize + usize::from(!ids.is_empty()));
        ids
    });
    SpawnAction::SpawnCreep { name, body, directions, energy_structures }
}

fn structure_intent(
    rng: &mut Rng,
    s: &Structure,
    room: &RoomState,
    targets: &[ObjId],
    labs: &[ObjId],
    tick: usize,
) -> Option<Intent> {
    let actor = s.id;
    let mut target = rng.pick(targets);
    // Labs boost and unboost only creeps next to them.
    let adjacent: Vec<ObjId> =
        room.creeps.iter().filter(|c| c.pos.is_near_to(s.pos)).map(|c| c.id).collect();
    if matches!(s.data, StructureData::Lab { .. }) && !adjacent.is_empty() && rng.chance(70) {
        target = rng.pick(&adjacent);
    }
    Some(match &s.data {
        StructureData::Spawn { .. } if rng.chance(40) => {
            Intent::Spawn { actor, action: spawn_creep(rng, room, tick, actor) }
        }
        StructureData::Spawn { .. } if rng.chance(40) => {
            let target =
                if !adjacent.is_empty() && rng.chance(70) { rng.pick(&adjacent) } else { target };
            Intent::Spawn { actor, action: SpawnAction::RenewCreep(target) }
        }
        StructureData::Spawn { .. } if rng.chance(30) => {
            let target =
                if !adjacent.is_empty() && rng.chance(50) { rng.pick(&adjacent) } else { target };
            Intent::Spawn { actor, action: SpawnAction::RecycleCreep(target) }
        }
        StructureData::Spawn { .. } if rng.chance(30) => {
            Intent::Spawn { actor, action: SpawnAction::SetDirections(gen_directions(rng)) }
        }
        StructureData::Spawn { spawning: Some(_), .. } if rng.chance(30) => {
            Intent::Spawn { actor, action: SpawnAction::CancelSpawning }
        }
        StructureData::Controller { .. } if rng.chance(10) => Intent::Controller {
            actor,
            action: if rng.chance(20) {
                ControllerAction::Unclaim
            } else {
                ControllerAction::ActivateSafeMode
            },
        },
        StructureData::Rampart { .. } => Intent::SetPublic { actor, is_public: rng.chance(50) },
        StructureData::Tower => Intent::Tower { actor, action: tower_action(rng, room, s, target) },
        StructureData::Link { .. } => Intent::LinkTransfer {
            actor,
            target: match links(room) {
                links if rng.chance(75) => rng.pick(&links),
                _ => target,
            },
            amount: rng.chance(50).then(|| rng.range(1, 400)),
        },
        StructureData::PowerSpawn => Intent::ProcessPower { actor },
        // W1N1's observer reaches ten rooms out; W12N1 and E9N1 lie eleven away.
        StructureData::Observer => Intent::ObserveRoom {
            actor,
            target_room: rng
                .pick(&["W1N1", "W5N3", "W11N1", "W12N1", "W1N11", "E8S8", "E9N1", "W40N40"])
                .parse()
                .unwrap(),
        },
        StructureData::Nuker { .. } => Intent::LaunchNuke {
            actor,
            target_room: rng.pick(&["W1N1", "W2N1", "W20N1"]).parse().unwrap(),
            target_pos: Pos::new(rng.range(18, 31) as u8, rng.range(18, 31) as u8).unwrap(),
        },
        StructureData::Lab { .. } if labs.len() >= 2 && rng.chance(60) => {
            // `labs[0]` and `labs[1]` hold the reagents of the product in `labs[2]`.
            let (lab1, lab2) =
                if rng.chance(60) { (labs[0], labs[1]) } else { (rng.pick(labs), rng.pick(labs)) };
            let action = if rng.chance(70) {
                LabAction::RunReaction { lab1, lab2 }
            } else {
                LabAction::ReverseReaction { lab1, lab2 }
            };
            Intent::Lab { actor, action }
        }
        StructureData::Lab { .. } if rng.chance(30) => {
            Intent::Lab { actor, action: LabAction::UnboostCreep(target) }
        }
        StructureData::Factory { .. } => {
            let stocked = COMMODITIES
                .iter()
                .find(|r| r.components.iter().all(|&(res, amount)| s.store.amount(res) >= amount));
            let recipe = match stocked {
                Some(r) if rng.chance(80) => r,
                _ => rng.pick_ref(COMMODITIES),
            };
            Intent::FactoryProduce { actor, resource: recipe.resource }
        }
        StructureData::Lab { .. } => Intent::Lab {
            actor,
            action: LabAction::BoostCreep {
                target,
                body_parts_count: rng.chance(50).then(|| rng.range(0, 6) as i8 - 3),
            },
        },
        _ => return None,
    })
}

fn links(room: &RoomState) -> Vec<ObjId> {
    let link = |s: &&Structure| matches!(s.data, StructureData::Link { .. });
    room.structures.iter().filter(link).map(|s| s.id).collect()
}

/// `remove()` exists only on sites and `destroy()` only on structures, so targets match.
fn wall_tiles(terrain: &Terrain) -> Vec<Pos> {
    ARENA
        .flat_map(|x| ARENA.map(move |y| Pos::new(x, y).unwrap()))
        .filter(|&p| terrain.get(p) == TileTerrain::Wall)
        .collect()
}

fn room_action(rng: &mut Rng, room: &RoomState) -> RoomAction {
    match rng.below(3) {
        0 => {
            let x = rng.range(u32::from(*ARENA.start()), u32::from(*ARENA.end())) as u8;
            let y = rng.range(u32::from(*ARENA.start()), u32::from(*ARENA.end())) as u8;
            // Often on something already there: a structure, a site or a creep.
            let taken: Vec<Pos> = room
                .structures
                .iter()
                .map(|s| s.pos)
                .chain(room.sites.iter().map(|s| s.pos))
                .chain(room.creeps.iter().map(|c| c.pos))
                .collect();
            let walls = wall_tiles(&room.terrain);
            let pos = match rng.below(10) {
                0 => {
                    let edge = rng.pick(&[0, 1, 2, 47, 48, 49]);
                    if rng.chance(50) { Pos::new(edge, y) } else { Pos::new(x, edge) }.unwrap()
                }
                1 if !walls.is_empty() => rng.pick(&walls),
                2..6 if !taken.is_empty() => rng.pick(&taken),
                _ => Pos::new(x, y).unwrap(),
            };
            let structure_type = rng.pick(&[
                StructureType::Road,
                StructureType::Extension,
                StructureType::Rampart,
                StructureType::Tower,
                StructureType::Container,
                StructureType::Spawn,
                StructureType::ConstructedWall,
                StructureType::Link,
                StructureType::Extractor,
                StructureType::Storage,
            ]);
            let name = (structure_type == StructureType::Spawn).then(|| "Fuzz".into());
            RoomAction::CreateConstructionSite { pos, structure_type, name }
        }
        1 if !room.sites.is_empty() => {
            RoomAction::RemoveConstructionSite(rng.pick_ref(&room.sites).id)
        }
        _ if room.structures.is_empty() => RoomAction::DestroyStructure(ObjId::from_u64(0xdead)),
        _ => RoomAction::DestroyStructure(rng.pick_ref(&room.structures).id),
    }
}

fn power_creep_action(
    rng: &mut Rng,
    room: &RoomState,
    pc: &PowerCreep,
    targets: &[ObjId],
) -> PowerCreepAction {
    let target = rng.pick(targets);
    let resource = if rng.chance(70) { ResourceType::Ops } else { ResourceType::Energy };
    let amount = rng.chance(50).then(|| rng.range(1, 50));
    match rng.below(12) {
        9 => {
            let pile = room.resources.iter().find(|r| r.pos.is_near_to(pc.pos) && rng.chance(80));
            PowerCreepAction::Pickup(pile.map_or(target, |p| p.id))
        }
        10 => PowerCreepAction::Say { message: "op".into(), is_public: rng.chance(50) },
        11 => PowerCreepAction::MoveToCreep(target),
        0..=3 => {
            let owned: Vec<PowerId> = pc.powers.keys().copied().collect();
            let power = if owned.is_empty() || rng.chance(10) {
                PowerId::from_u16(rng.range(1, 19) as u16).unwrap()
            } else {
                rng.pick(&owned)
            };
            PowerCreepAction::UsePower { power, target: rng.chance(85).then_some(target) }
        }
        4 => PowerCreepAction::EnableRoom(target),
        5 => PowerCreepAction::Renew(target),
        6 => PowerCreepAction::Transfer { target, resource, amount },
        7 => PowerCreepAction::Withdraw { target, resource, amount },
        _ => PowerCreepAction::Drop { resource, amount },
    }
}

/// Mostly onto a road or a site next door (wearing the road, trampling or bumping the site),
/// else anywhere. Directions come from where the mover started, so later ticks drift.
fn step(rng: &mut Rng, room: &RoomState, from: Pos) -> Direction {
    let roads = room.structures.iter().filter(|s| s.structure_type() == StructureType::Road);
    let marks: Vec<Pos> = roads
        .map(|s| s.pos)
        .chain(room.sites.iter().map(|s| s.pos))
        .filter(|p| p.is_near_to(from) && *p != from)
        .collect();
    match marks.is_empty() || rng.chance(40) {
        true => rng.pick(&Direction::ALL),
        false => from.direction_to(rng.pick(&marks)).unwrap_or(Direction::Top),
    }
}

/// Mostly a few ticks; now and then long enough for timers (decay, regeneration, cooldowns)
/// to come round inside one case.
fn run_length(rng: &mut Rng, lo: u32, hi: u32) -> usize {
    (if rng.chance(15) { rng.range(20, LONGEST_RUN) } else { rng.range(lo, hi) }) as usize
}

const LONGEST_RUN: u32 = 40;

fn gen_case(seed: u64) -> Case {
    let room = gen_room(Rng(seed));
    let mut rng = Rng(seed ^ 0x5151_5151);
    // Each tick is drawn against overtick's room as it then stands, so what the run creates
    // (piles, tombstones, ruins, newborn creeps, new structures) acts and is acted on.
    let known = room_ids(&room);
    let mut world = world_of(&room, START);
    let mut ticks = Vec::new();
    for tick in 0..run_length(&mut rng, 1, 8) {
        let now = world.rooms[&room.name].clone();
        let mut batch = gen_tick(&mut rng, &now, tick);
        batch.retain(|i| !names_a_twin_pile(&now, i, &known));
        step_room(&mut world, room.name, &batch);
        if feeds_a_newer_pile(&world.rooms[&room.name]) {
            break;
        }
        let named = |id| if known.contains(&id) { id } else { late_ref(&now, id).unwrap_or(id) };
        ticks.push(map_ids(&batch, named));
    }
    Case { room, ticks }
}

/// A tombstone or ruin rotting onto a newer pile feeds it before that pile decays officially,
/// after it in overtick (docs/DIVERGENCES.md, room tick phase ordering).
fn feeds_a_newer_pile(room: &RoomState) -> bool {
    let graves = room.tombstones.iter().map(|t| (t.id, t.pos));
    let mut graves = graves.chain(room.ruins.iter().map(|r| (r.id, r.pos)));
    graves.any(|(id, pos)| room.resources.iter().any(|p| p.pos == pos && p.id > id))
}

/// Piles spilled together on one tile come in store order, which differs officially
/// (docs/DIVERGENCES.md), so the newest of them is not the same pile on both sides.
fn names_a_twin_pile(room: &RoomState, intent: &(UserId, Intent), known: &[ObjId]) -> bool {
    let fresh = |p: &&DroppedResource| !known.contains(&p.id);
    let named = std::cell::RefCell::new(Vec::new());
    map_ids(std::slice::from_ref(intent), |id| {
        named.borrow_mut().push(id);
        id
    });
    named.take().into_iter().any(|id| {
        room.resources.iter().filter(fresh).find(|p| p.id == id).is_some_and(|pile| {
            room.resources.iter().filter(fresh).filter(|p| p.pos == pile.pos).count() > 1
        })
    })
}

/// What a creep next to `pos` most likely does with what lies there: picks up a pile, empties
/// a tombstone or ruin, repairs a worn structure.
fn gather(rng: &mut Rng, room: &RoomState, pos: Pos) -> Option<CreepAction> {
    let resource = if rng.chance(75) { ResourceType::Energy } else { rng.pick(&MINERALS) };
    let amount = rng.chance(30).then(|| rng.range(1, 60));
    let pile = room.resources.iter().find(|r| r.pos.is_near_to(pos));
    let grave = room
        .tombstones
        .iter()
        .map(|t| (t.id, t.pos))
        .chain(room.ruins.iter().map(|r| (r.id, r.pos)));
    let grave = grave.filter(|(_, p)| p.is_near_to(pos)).map(|(id, _)| id).next();
    let worn = room.structures.iter().find(|s| s.hits < s.hits_max && s.pos.in_range_to(pos, 3));
    match rng.below(3) {
        0 => pile.map(|p| CreepAction::Pickup(p.id)),
        1 => grave.map(|target| CreepAction::Withdraw { target, resource, amount }),
        _ => worn.map(|s| CreepAction::Repair(s.id)),
    }
}

fn gen_tick(rng: &mut Rng, room: &RoomState, tick: usize) -> Vec<(UserId, Intent)> {
    let targets = room_ids(room);
    let labs: Vec<ObjId> = room
        .structures
        .iter()
        .filter(|s| matches!(s.data, StructureData::Lab { .. }))
        .map(|s| s.id)
        .collect();
    let mut batch = Vec::new();
    let mut steps = Vec::new();
    // NPCs act only through the processor's pretick AI.
    for c in room.creeps.iter().filter(|c| matches!(c.owner, U1 | U2)) {
        if rng.chance(60) {
            let dir = step(rng, room, c.pos);
            steps.extend(c.pos.step(dir));
            batch.push((c.owner, Intent::Creep { actor: c.id, action: CreepAction::Move(dir) }));
        }
        for _ in 0..rng.range(0, 2) {
            let target = rng.pick(&targets);
            let mut action = creep_action(rng, target);
            if let Some(&(id, _)) = harvestable(room).iter().find(|(_, p)| p.is_near_to(c.pos))
                && rng.chance(50)
            {
                action = CreepAction::Harvest(id);
            } else if let Some(site) = room.sites.iter().find(|s| s.pos.in_range_to(c.pos, 3))
                && rng.chance(50)
            {
                action = CreepAction::Build(site.id);
            } else if rng.chance(40)
                && let Some(chosen) = gather(rng, room, c.pos)
            {
                action = chosen;
            }
            batch.push((c.owner, Intent::Creep { actor: c.id, action }));
        }
    }
    for pc in &room.power_creeps {
        if rng.chance(50) {
            let dir = step(rng, room, pc.pos);
            batch.push((
                pc.owner,
                Intent::PowerCreep { actor: pc.id, action: PowerCreepAction::Move(dir) },
            ));
        }
        let action = power_creep_action(rng, room, pc, &targets);
        batch.push((pc.owner, Intent::PowerCreep { actor: pc.id, action }));
    }
    for s in room.structures.iter().filter(|s| matches!(s.owner, None | Some(U1 | U2))) {
        if rng.chance(50)
            && let Some(intent) = structure_intent(rng, s, room, &targets, &labs, tick)
        {
            batch.push((s.owner.unwrap_or(U1), intent));
        }
    }
    if rng.chance(30) {
        let user = if rng.chance(80) { U1 } else { U2 };
        let mut action = room_action(rng, room);
        // A site placed where a creep steps the same tick is trampled before it has an `_id`.
        if let RoomAction::CreateConstructionSite { pos, .. } = &mut action
            && !steps.is_empty()
            && rng.chance(30)
        {
            *pos = rng.pick(&steps);
        }
        // Officially another player's visible spawn names are taken too (docs/DIVERGENCES.md §4).
        if let RoomAction::CreateConstructionSite { name: Some(name), .. } = &mut action
            && user == U2
        {
            *name = "Fuzz2".into();
        }
        batch.push((user, Intent::Room(action)));
    }
    batch
}

thread_local! {
    static PANIC_AT: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn caught(diff: impl FnOnce() -> Option<String>) -> Option<String> {
    catch_unwind(AssertUnwindSafe(diff)).unwrap_or_else(|e| {
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        let at = PANIC_AT.with(std::cell::Cell::take).unwrap_or_default();
        Some(format!("harness panicked at {at}: {}", msg.unwrap_or_default()))
    })
}

/// Variants of `case` with one thing removed, smallest first.
fn reductions(case: &Case) -> Vec<Case> {
    let mut out = Vec::new();
    if case.ticks.len() > 1 {
        let mut c = case.clone();
        c.ticks.pop();
        out.push(c);
    }
    for t in 0..case.ticks.len() {
        for i in 0..case.ticks[t].len() {
            let mut c = case.clone();
            c.ticks[t].remove(i);
            out.push(c);
        }
    }
    macro_rules! drop_each {
        ($($field:ident),*) => {$(
            for i in 0..case.room.$field.len() {
                let mut c = case.clone();
                c.room.$field.remove(i);
                out.push(c);
            }
        )*};
    }
    drop_each!(creeps, power_creeps, nukes);
    // The controller stays: the room's rules depend on it; lairs anchor their keepers.
    for i in 0..case.room.structures.len() {
        if matches!(
            case.room.structures[i].data,
            StructureData::Controller { .. } | StructureData::KeeperLair { .. }
        ) {
            continue;
        }
        let mut c = case.clone();
        c.room.structures.remove(i);
        out.push(c);
    }
    drop_each!(sites, resources, tombstones, ruins, sources, minerals, deposits);
    for c in &mut out {
        pair_spawning(&mut c.room);
    }
    out
}

/// A spawning creep and the spawn or core hatching it go together: a reduction that drops one
/// drops the other.
fn pair_spawning(room: &mut RoomState) {
    let hatching = |s: &Structure| match &s.data {
        StructureData::Spawn { spawning: Some(sp), .. }
        | StructureData::InvaderCore { spawning: Some(sp), .. } => Some((sp.name.clone(), s.pos)),
        _ => None,
    };
    let hatched: Vec<(_, Pos)> = room.structures.iter().filter_map(hatching).collect();
    room.creeps.retain(|c| !c.spawning || hatched.iter().any(|(n, p)| *n == c.name && *p == c.pos));
    let creeps = &room.creeps;
    for s in &mut room.structures {
        let pos = s.pos;
        if let StructureData::Spawn { spawning, .. } | StructureData::InvaderCore { spawning, .. } =
            &mut s.data
            && spawning.as_ref().is_some_and(|sp| {
                !creeps.iter().any(|c| c.spawning && c.name == sp.name && c.pos == pos)
            })
        {
            *spawning = None;
        }
    }
}

/// A randomly generated scenario run against both engines.
pub(crate) trait FuzzCase: Clone + Send {
    /// How many seeds a test runs by default.
    const CASES: u64 = 64;

    fn generate(seed: u64) -> Self;
    fn check(&self) -> Option<String>;
    /// Variants with one thing removed, smallest first.
    fn reductions(&self) -> Vec<Self>;
    fn describe(&self) -> String;
}

impl FuzzCase for Case {
    fn generate(seed: u64) -> Self {
        gen_case(seed)
    }

    fn check(&self) -> Option<String> {
        caught(|| parity_diff(&self.room, START, &self.ticks))
    }

    fn reductions(&self) -> Vec<Self> {
        reductions(self)
    }

    fn describe(&self) -> String {
        format!(
            "minimal objects: {}\nminimal intents: {:#?}",
            canonical_json(&Value::from(room_to_oracle_objects(&self.room))),
            self.ticks
        )
    }
}

fn shrink<C: FuzzCase>(mut case: C, mut diff: String) -> (C, String) {
    'outer: loop {
        for candidate in case.reductions() {
            if let Some(d) = candidate.check() {
                (case, diff) = (candidate, d);
                continue 'outer;
            }
        }
        return (case, diff);
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub(crate) fn run_fuzz<C: FuzzCase>() {
    // The panic hook is process-wide, and each run already uses every core. `.config/nextest.toml`
    // makes them take turns under nextest, where each test is a process of its own.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let first = env_u64("OVERTICK_FUZZ_SEED", 1);
    let count = env_u64("OVERTICK_FUZZ_CASES", C::CASES);
    let workers =
        std::thread::available_parallelism().map_or(4, |n| n.get() as u64).min(count.max(1));
    let next = std::sync::atomic::AtomicU64::new(first);
    let failure = std::sync::Mutex::new(None::<(u64, C, String)>);
    let broken = std::sync::Mutex::new(None::<(u64, String)>);
    // Harness panics are caught and reported as divergences; their default output is noise.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info| {
        PANIC_AT.with(|p| p.set(info.location().map(ToString::to_string)));
    }));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= first + count || failure.lock().unwrap().is_some() {
                        return;
                    }
                    let Ok(case) = catch_unwind(AssertUnwindSafe(|| C::generate(seed))) else {
                        let at = PANIC_AT.with(std::cell::Cell::take).unwrap_or_default();
                        broken.lock().unwrap().get_or_insert((seed, at));
                        return;
                    };
                    if let Some(diff) = case.check() {
                        let mut slot = failure.lock().unwrap();
                        if slot.as_ref().is_none_or(|(s, ..)| seed < *s) {
                            *slot = Some((seed, case, diff));
                        }
                    }
                }
            });
        }
    });
    let found = failure.into_inner().unwrap().map(|(seed, case, diff)| {
        if env_u64("OVERTICK_FUZZ_SHRINK", 1) == 0 {
            return (seed, (case, diff));
        }
        let shrunk = catch_unwind(AssertUnwindSafe(|| shrink(case.clone(), diff.clone())));
        let at = PANIC_AT.with(std::cell::Cell::take).unwrap_or_default();
        (seed, shrunk.unwrap_or_else(|_| (case, format!("{diff}\n(shrinking panicked at {at})"))))
    });
    std::panic::set_hook(hook);
    if let Some((seed, at)) = broken.into_inner().unwrap() {
        panic!("generating seed {seed} panicked at {at}");
    }
    if let Some((seed, (min, diff))) = found {
        panic!(
            "seed {seed} diverged (replay: OVERTICK_FUZZ_SEED={seed} OVERTICK_FUZZ_CASES=1)\n{}\n{diff}",
            min.describe()
        );
    }
}

/// Several rooms with terminals, two players' credits and a market, driven by `terminal.send`
/// and every market method.
#[derive(Clone)]
pub(crate) struct MarketCase {
    world: World,
    ticks: Vec<WorldTick>,
}

const TERMINAL_POWERS: [PowerId; 4] = [
    PowerId::OperateTerminal,
    PowerId::DisruptTerminal,
    PowerId::OperateExtension,
    PowerId::GenerateOps,
];
const MARKET_ROOMS: [&str; 6] = ["W1N1", "W2N1", "W1N3", "W4N2", "E2S1", "E0N0"];
const TRADED: [ResourceType; 4] =
    [ResourceType::Energy, ResourceType::Hydrogen, ResourceType::Utrium, ResourceType::Hydroxide];

fn gen_terminal_room(g: &mut Gen, name: RoomName, owner: Option<UserId>) -> RoomState {
    let mut room = RoomState::empty(name, Terrain::plain());
    let terminal_pos = Pos::new(25, 25).unwrap();
    g.free = ARENA
        .flat_map(|x| ARENA.map(move |y| Pos::new(x, y).unwrap()))
        .filter(|&p| p != terminal_pos)
        .collect();
    room.power_enabled = g.rng.chance(85);
    let level = owner.map_or(0, |_| g.rng.range(5, 8) as u8);
    room.structures.push(make_controller(
        g.raw_id(),
        Pos::new(10, 10).unwrap(),
        owner,
        level,
        None,
    ));
    let id = g.id();
    let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
    // NPC sell deals debit an unowned terminal without a stock check; official stock goes
    // negative or NaN where overtick's stops at zero, so NPC terminals hold enough.
    if owner.is_none() {
        for r in TRADED {
            store.add_unchecked(r, 30_000);
        }
    } else if g.rng.chance(85) {
        store.add_unchecked(ResourceType::Energy, g.rng.range(0, 150_000));
    }
    for _ in 0..g.rng.range(0, 2).min(if owner.is_some() { 2 } else { 0 }) {
        store.add_unchecked(g.rng.pick(&TRADED[1..]), g.rng.range(0, 5000));
    }
    let cooldown_time = if g.rng.chance(75) { 0 } else { START + g.rng.range(0, 3) };
    room.structures.push(Structure {
        id,
        pos: Pos::new(25, 25).unwrap(),
        owner,
        hits: TERMINAL_HITS,
        hits_max: TERMINAL_HITS,
        store,
        off: false,
        data: StructureData::Terminal { cooldown_time },
    });
    for (effect, percent) in
        [(EffectId::PWR_OPERATE_TERMINAL, 20), (EffectId::PWR_DISRUPT_TERMINAL, 15)]
    {
        if g.rng.chance(percent) {
            let effect = Effect {
                id: effect,
                level: g.rng.range(1, 5) as u8,
                end_time: START + g.rng.range(0, 15),
            };
            room.effects.entry(id).or_default().push(effect);
        }
    }
    if let Some(owner) = owner {
        for _ in 0..g.rng.range(0, 3) {
            let (eid, pos) = (g.raw_id(), g.tile_near(terminal_pos, 4));
            room.structures.push(make_extension(eid, pos, owner, g.rng.range(0, 50)));
        }
    }
    for i in 0..g.rng.range(0, 2) as usize {
        let pc_owner = owner.filter(|_| g.rng.chance(70)).unwrap_or_else(|| g.rng.pick(&[U1, U2]));
        let near = if g.rng.chance(85) { 3 } else { 10 };
        let pos = g.tile_near(terminal_pos, near);
        room.power_creeps.push(gen_terminal_operator(g, &format!("{name}pc{i}"), pc_owner, pos));
    }
    for i in 0..g.rng.range(0, 2) as usize {
        let c_owner = owner.filter(|_| g.rng.chance(70)).unwrap_or_else(|| g.rng.pick(&[U1, U2]));
        let pos = g.tile_near(terminal_pos, 1);
        let mut c = Creep::new(
            g.id(),
            format!("{name}c{i}"),
            c_owner,
            pos,
            &[BodyPartType::Carry, BodyPartType::Carry, BodyPartType::Move],
        );
        c.store.add_unchecked(g.rng.pick(&TRADED), g.rng.range(0, 100));
        c.age_time = Some(START + g.rng.range(1, 1500));
        room.creeps.push(c);
    }
    room
}

/// A terminal node active, repairing towards activation, or just destroyed: the network a
/// terminal reaches through, each room keeping one or its ruin so none respawns elsewhere.
fn gen_terminal_node(g: &mut Gen, rng: &mut Rng, room: &mut RoomState) {
    let pos = Pos::new(40, 40).unwrap();
    let (id, structure_id) = (g.id(), g.id());
    let (hits, active) = match rng.below(5) {
        0 | 1 => (TERMINAL_NODE_HITS, true),
        2 => (rng.range(1, TERMINAL_NODE_HITS), true),
        3 => (TERMINAL_NODE_HITS - TERMINAL_NODE_REPAIR_PER_TICK * rng.range(0, 3), false),
        _ => {
            room.ruins.push(Ruin {
                id,
                pos,
                structure_id,
                structure_type: StructureType::TerminalNode,
                structure_owner: None,
                structure_hits_max: TERMINAL_NODE_HITS,
                destroy_time: START - 1,
                decay_time: START + 500,
                store: Store::default(),
            });
            return;
        }
    };
    let data = StructureData::TerminalNode { active };
    room.structures.push(plain_structure(id, pos, None, hits, TERMINAL_NODE_HITS, data));
}

/// An operator with the powers that act on terminals, at levels its own level allows.
fn gen_terminal_operator(g: &mut Gen, name: &str, owner: UserId, pos: Pos) -> PowerCreep {
    let mut powers = BTreeMap::new();
    let mut level = 0u8;
    for power in TERMINAL_POWERS {
        if g.rng.chance(60) {
            let have = g.rng.range(1, 5) as u8;
            level = level.saturating_add(have).max(power.info().level[usize::from(have - 1)]);
            let cooldown_time = if g.rng.chance(25) { START + g.rng.range(1, 30) } else { 0 };
            powers.insert(power, PowerState { level: have, cooldown_time });
        }
    }
    let level = level.min(25);
    let per_level = u32::from(level) + 1;
    let mut store = Store::with_general_capacity(POWER_CREEP_CARRY * per_level);
    store.add_unchecked(ResourceType::Ops, g.rng.range(0, POWER_CREEP_CARRY * per_level));
    PowerCreep {
        id: g.id(),
        name: name.into(),
        owner,
        class: PowerClass::Operator,
        pos,
        level,
        hits: POWER_CREEP_HITS * per_level,
        hits_max: POWER_CREEP_HITS * per_level,
        age_time: START + g.rng.range(1, 5000),
        store,
        powers,
        say: None,
    }
}

/// What a creep or power creep next to `room`'s terminal does with it this tick.
fn terminal_room_intents(rng: &mut Rng, room: &RoomState) -> Vec<(UserId, Intent)> {
    let terminal = &room.structures[1];
    let stocked: Vec<ResourceType> = terminal.store.iter().map(|(r, _)| r).collect();
    let resource = |rng: &mut Rng, held: &Store| {
        let held: Vec<ResourceType> = held.iter().map(|(r, _)| r).collect();
        match rng.below(3) {
            0 if !held.is_empty() => rng.pick(&held),
            1 if !stocked.is_empty() => rng.pick(&stocked),
            _ => rng.pick(&TRADED),
        }
    };
    let mut out = Vec::new();
    for pc in &room.power_creeps {
        if !rng.chance(70) {
            continue;
        }
        let amount = rng.chance(50).then(|| rng.range(1, 200));
        let target = terminal.id;
        let action = match rng.below(5) {
            0..=2 => {
                let power = rng.pick(&TERMINAL_POWERS);
                let target =
                    if rng.chance(85) { terminal.id } else { rng.pick_ref(&room.structures).id };
                PowerCreepAction::UsePower { power, target: Some(target) }
            }
            3 => PowerCreepAction::Withdraw { target, resource: resource(rng, &pc.store), amount },
            _ => PowerCreepAction::Transfer { target, resource: resource(rng, &pc.store), amount },
        };
        out.push((pc.owner, Intent::PowerCreep { actor: pc.id, action }));
    }
    for c in &room.creeps {
        if !rng.chance(70) {
            continue;
        }
        let amount = rng.chance(50).then(|| rng.range(1, 100));
        let (target, resource) = (terminal.id, resource(rng, &c.store));
        let action = if rng.chance(60) {
            CreepAction::Withdraw { target, resource, amount }
        } else {
            CreepAction::Transfer { target, resource, amount }
        };
        out.push((c.owner, Intent::Creep { actor: c.id, action }));
    }
    out
}

/// Official deals read the terminal owner's account only when that user has an order or a
/// deal of their own, so an order sits in its owner's room or in one no other player holds.
fn gen_order(g: &mut Gen, rooms: &[(RoomName, Option<UserId>)]) -> MarketOrder {
    let (room, owner) = g.rng.pick(rooms);
    let room_name = match owner {
        Some(user) if g.rng.chance(15) => {
            let elsewhere: Vec<RoomName> = MARKET_ROOMS
                .iter()
                .map(|n| n.parse().unwrap())
                .filter(|n| rooms.iter().all(|(r, o)| r != n || o.is_none_or(|o| o == user)))
                .collect();
            g.rng.pick(&elsewhere)
        }
        _ => room,
    };
    let user = owner;
    let total_amount = g.rng.range(100, 10_000);
    let remaining_amount = g.rng.range(0, total_amount);
    // The global refresh skips NPC orders, so theirs stays what every deal keeps it: the rest.
    let amount = if user.is_some() { g.rng.range(0, remaining_amount) } else { remaining_amount };
    let id = g.id();
    MarketOrder {
        id,
        user,
        order_type: g.rng.pick(&[OrderType::Buy, OrderType::Sell]),
        resource_type: g.rng.pick(&TRADED),
        room_name: Some(room_name),
        price_milli: u64::from(g.rng.range(1, 3000)),
        total_amount,
        remaining_amount,
        amount,
        active: amount > 0 && g.rng.chance(85),
        created: START - g.rng.range(1, 100),
    }
}

fn market_action(
    rng: &mut Rng,
    user_rooms: &[RoomName],
    orders: &[ObjId],
    all_rooms: &[RoomName],
) -> MarketAction {
    let own_room = |rng: &mut Rng| {
        if !user_rooms.is_empty() && rng.chance(95) {
            rng.pick(user_rooms)
        } else {
            rng.pick(all_rooms)
        }
    };
    let price = |rng: &mut Rng| u64::from(rng.range(0, 3000));
    match rng.below(if orders.is_empty() { 1 } else { 7 }) {
        0 => MarketAction::CreateOrder {
            order_type: rng.pick(&[OrderType::Buy, OrderType::Sell]),
            resource_type: rng.pick(&TRADED),
            price_milli: price(rng),
            total_amount: rng.range(0, 5000),
            room_name: Some(own_room(rng)),
        },
        1 => MarketAction::CancelOrder(rng.pick(orders)),
        2 => MarketAction::ChangeOrderPrice {
            order_id: rng.pick(orders),
            new_price_milli: price(rng),
        },
        3 => {
            MarketAction::ExtendOrder { order_id: rng.pick(orders), add_amount: rng.range(0, 3000) }
        }
        _ => MarketAction::Deal {
            order_id: rng.pick(orders),
            amount: rng.range(1, 2000),
            target_room: Some(own_room(rng)),
        },
    }
}

/// Overtick runs every user's price changes before anyone's deals; official runs each user's
/// whole list in turn, so another user's deal on an order repriced that tick may still go
/// through (docs/DIVERGENCES.md §2).
fn drop_deals_on_repriced_orders(world: &World, global: &mut Vec<(UserId, GlobalIntent)>) {
    let owner = |id: &ObjId| world.orders.get(id).and_then(|o| o.user);
    let repriced: Vec<ObjId> = global
        .iter()
        .filter_map(|(user, intent)| match intent {
            GlobalIntent::Market(MarketAction::ChangeOrderPrice { order_id, .. })
                if owner(order_id) == Some(*user) =>
            {
                Some(*order_id)
            }
            _ => None,
        })
        .collect();
    global.retain(|(user, intent)| {
        !matches!(intent, GlobalIntent::Market(MarketAction::Deal { order_id, .. })
            if repriced.contains(order_id) && owner(order_id) != Some(*user))
    });
}

impl FuzzCase for MarketCase {
    fn generate(seed: u64) -> Self {
        let mut g = Gen { rng: Rng(seed), free: Vec::new(), next_id: 0 };
        let mut world = World::new(START);
        for (user, name) in [(U1, "alice"), (U2, "bob")] {
            world.register_user(user, name);
            let credits = if g.rng.chance(20) {
                g.rng.range(0, 5000)
            } else {
                g.rng.range(1_000_000, 50_000_000)
            };
            world.users.get_mut(&user).unwrap().credits_milli = u64::from(credits);
        }
        let mut names: Vec<RoomName> = MARKET_ROOMS.iter().map(|n| n.parse().unwrap()).collect();
        let mut rooms = Vec::new();
        for _ in 0..g.rng.range(2, 4) {
            let name = names.swap_remove(g.rng.below(names.len() as u64) as usize);
            let owner = g.rng.pick(&[Some(U1), Some(U2), None]);
            let room = gen_terminal_room(&mut g, name, owner);
            register_power_creeps(&mut world, &room);
            world.insert_room(room);
            rooms.push((name, owner));
        }
        for _ in 0..g.rng.range(0, 6) {
            let order = gen_order(&mut g, &rooms);
            world.orders.insert(order.id, order);
        }
        let mut n = Rng(seed ^ 0x4e4e_4e4e);
        if n.chance(40) {
            for room in world.rooms.values_mut() {
                gen_terminal_node(&mut g, &mut n, room);
            }
        } else {
            connect_all_rooms(&mut world);
        }

        let all_rooms: Vec<RoomName> = MARKET_ROOMS.iter().map(|n| n.parse().unwrap()).collect();
        let order_ids: Vec<ObjId> = world.orders.keys().copied().collect();
        let mut rng = Rng(seed ^ 0x7a7a_7a7a);
        let mut ticks = Vec::new();
        for _ in 0..rng.range(1, 3) {
            let mut tick = WorldTick::default();
            for &(name, owner) in &rooms {
                let mut batch = terminal_room_intents(&mut rng, &world.rooms[&name]);
                let Some(owner) = owner.filter(|_| rng.chance(40)) else {
                    if !batch.is_empty() {
                        tick.room.insert(name, batch);
                    }
                    continue;
                };
                let terminal = &world.rooms[&name].structures[1];
                let stocked: Vec<ResourceType> = terminal.store.iter().map(|(r, _)| r).collect();
                let resource = if !stocked.is_empty() && rng.chance(80) {
                    rng.pick(&stocked)
                } else {
                    rng.pick(&TRADED)
                };
                let target_room =
                    if rng.chance(70) { rng.pick(&rooms).0 } else { rng.pick(&all_rooms) };
                let send = Intent::TerminalSend {
                    actor: terminal.id,
                    resource,
                    amount: rng.range(1, 3000),
                    target_room,
                    description: None,
                };
                batch.insert(rng.below(batch.len() as u64 + 1) as usize, (owner, send));
                tick.room.insert(name, batch);
            }
            for _ in 0..rng.range(0, 4) {
                let user = rng.pick(&[U1, U2]);
                let mine: Vec<RoomName> =
                    rooms.iter().filter(|(_, o)| *o == Some(user)).map(|(n, _)| *n).collect();
                let action = market_action(&mut rng, &mine, &order_ids, &all_rooms);
                tick.global.push((user, GlobalIntent::Market(action)));
            }
            // The server appends each user's global intents as one batch.
            let first: Vec<UserId> = tick.global.iter().map(|(u, _)| *u).collect();
            tick.global.sort_by_key(|(u, _)| first.iter().position(|f| f == u));
            drop_deals_on_repriced_orders(&world, &mut tick.global);
            ticks.push(tick);
        }
        Self { world, ticks }
    }

    fn check(&self) -> Option<String> {
        caught(|| world_parity_diff(&self.world, &self.ticks))
    }

    fn reductions(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.ticks.len() > 1 {
            let mut c = self.clone();
            c.ticks.pop();
            out.push(c);
        }
        for t in 0..self.ticks.len() {
            for (&name, batch) in &self.ticks[t].room {
                let mut c = self.clone();
                c.ticks[t].room.remove(&name);
                out.push(c);
                for i in (0..batch.len()).filter(|_| batch.len() > 1) {
                    let mut c = self.clone();
                    c.ticks[t].room.get_mut(&name).unwrap().remove(i);
                    out.push(c);
                }
            }
            for i in 0..self.ticks[t].global.len() {
                let mut c = self.clone();
                c.ticks[t].global.remove(i);
                out.push(c);
            }
        }
        for &id in self.world.orders.keys() {
            let mut c = self.clone();
            c.world.orders.remove(&id);
            out.push(c);
        }
        // The orders need the terminals, and a room without its terminal node would grow another.
        let spare = |s: &Structure| s.structure_type() == StructureType::Extension;
        out.extend(
            smaller_worlds(&self.world, spare)
                .into_iter()
                .map(|world| Self { world, ticks: self.ticks.clone() }),
        );
        out
    }

    fn describe(&self) -> String {
        let rooms: Vec<Value> = self.world.rooms.values().flat_map(live_room_objects).collect();
        let credits: Vec<(UserId, u64)> =
            self.world.users.iter().map(|(&u, s)| (u, s.credits_milli)).collect();
        format!(
            "minimal objects: {}\nminimal orders: {}\ncredits: {credits:?}\nminimal intents: {:#?}",
            canonical_json(&Value::from(rooms)),
            canonical_json(&Value::from(orders_to_oracle(&self.world))),
            self.ticks.iter().map(|t| (&t.room, &t.global)).collect::<Vec<_>>()
        )
    }
}

/// `world` with one creep, power creep or `spare` structure less.
fn smaller_worlds(world: &World, spare: impl Fn(&Structure) -> bool) -> Vec<World> {
    let mut out = Vec::new();
    for (&name, room) in &world.rooms {
        let without = |remove: &dyn Fn(&mut RoomState)| {
            let mut w = world.clone();
            remove(w.rooms.get_mut(&name).unwrap());
            w
        };
        out.extend((0..room.creeps.len()).map(|i| {
            without(&|r| {
                r.creeps.remove(i);
            })
        }));
        for (i, pc) in room.power_creeps.iter().enumerate() {
            let mut w = without(&|r| {
                r.power_creeps.remove(i);
            });
            w.power_creeps.remove(&pc.id);
            out.push(w);
        }
        let spared = (0..room.structures.len()).filter(|&i| spare(&room.structures[i]));
        out.extend(spared.map(|i| {
            without(&|r| {
                r.structures.remove(i);
            })
        }));
    }
    out
}

/// Up to four rooms in a block, with creeps and power creeps by their shared or open borders,
/// roads, swamps and portals there, walking out and fighting across the border.
#[derive(Clone)]
pub(crate) struct BorderCase {
    world: World,
    ticks: Vec<WorldTick>,
}

const BORDER_ROOMS: [&str; 4] = ["W1N1", "W0N1", "W1N0", "W0N0"];

fn edge_distance(p: Pos) -> u8 {
    p.x().min(p.y()).min(49 - p.x()).min(49 - p.y())
}

/// Exits along each edge in runs; a neighbour already generated dictates the shared edge.
/// An edge's tile at `k`, the way to the neighbour, and the neighbour's facing tile.
type Edge = (fn(u8) -> Pos, i16, i16, fn(u8) -> Pos);

fn gen_border_terrain(
    rng: &mut Rng,
    name: RoomName,
    done: &BTreeMap<RoomName, RoomState>,
) -> Terrain {
    let mut terrain = Terrain::plain();
    for x in 0..50u8 {
        for y in 0..50u8 {
            let pos = Pos::new(x, y).unwrap();
            if (1..=4).contains(&edge_distance(pos)) {
                match rng.below(100) {
                    0..=7 => terrain.set(pos, TileTerrain::Wall),
                    8..=22 => terrain.set(pos, TileTerrain::Swamp),
                    _ => {}
                }
            }
        }
    }
    let edges: [Edge; 4] = [
        (|k| Pos::new(0, k).unwrap(), -1, 0, |k| Pos::new(49, k).unwrap()),
        (|k| Pos::new(49, k).unwrap(), 1, 0, |k| Pos::new(0, k).unwrap()),
        (|k| Pos::new(k, 0).unwrap(), 0, -1, |k| Pos::new(k, 49).unwrap()),
        (|k| Pos::new(k, 49).unwrap(), 0, 1, |k| Pos::new(k, 0).unwrap()),
    ];
    for (here, dx, dy, there) in edges {
        let neighbour = name.offset(dx, dy).and_then(|n| done.get(&n));
        let mut wall = true;
        for k in 0..50u8 {
            let tile = if let Some(n) = neighbour {
                n.terrain.get(there(k))
            } else {
                if rng.chance(15) {
                    wall = !wall;
                }
                if wall || k == 0 || k == 49 { TileTerrain::Wall } else { TileTerrain::Plain }
            };
            terrain.set(here(k), tile);
        }
    }
    terrain
}

fn gen_border_room(g: &mut Gen, name: RoomName, done: &BTreeMap<RoomName, RoomState>) -> RoomState {
    let terrain = gen_border_terrain(&mut g.rng, name, done);
    let mut room = RoomState::empty(name, terrain);
    g.free = (0..50u8)
        .flat_map(|x| (0..50u8).map(move |y| Pos::new(x, y).unwrap()))
        .filter(|&p| edge_distance(p) <= 3 && room.terrain.get(p) != TileTerrain::Wall)
        .collect();
    let elsewhere: RoomName = "W5N5".parse().unwrap();
    for _ in 0..if g.rng.chance(30) { g.rng.range(1, 2) } else { 0 } {
        let pos = g.tile();
        if pos.is_edge() {
            continue;
        }
        let destination_room = if g.rng.chance(80) {
            BORDER_ROOMS[g.rng.below(4) as usize].parse().unwrap()
        } else {
            elsewhere
        };
        let destination_pos = Pos::new(g.rng.range(2, 47) as u8, g.rng.range(2, 47) as u8).unwrap();
        let decay_time = g.rng.chance(20).then(|| START + g.rng.range(0, 5));
        let data = StructureData::Portal {
            destination_room,
            destination_pos,
            decay_time,
            unstable_time: None,
        };
        room.structures.push(plain_structure(g.id(), pos, None, 0, 0, data));
    }
    for _ in 0..g.rng.range(0, 4) {
        let pos = g.tile();
        let hits_max = ROAD_HITS * room.terrain.road_multiplier(pos);
        let data = StructureData::Road { next_decay_time: START + g.rng.range(1, ROAD_DECAY_TIME) };
        room.structures.push(plain_structure(g.id(), pos, None, hits_max, hits_max, data));
    }
    for i in 0..g.rng.range(1, 6) as usize {
        let owner = if g.rng.chance(70) { U1 } else { U2 };
        let mut c = gen_creep(g, i, owner);
        c.name = format!("{name}c{i}").into();
        if g.rng.chance(30) {
            c.fatigue = g.rng.range(1, 10) * 2;
        }
        room.creeps.push(c);
    }
    let npcs = room.creeps.len();
    let invaders = g.rng.chance(25);
    gen_npcs(g, &mut room, invaders);
    for c in &mut room.creeps[npcs..] {
        c.name = format!("{name}{}", c.name).into();
    }
    for i in 0..usize::from(g.rng.chance(30)) {
        let owner = if g.rng.chance(70) { U1 } else { U2 };
        let mut pc = gen_power_creep(g, i, owner);
        pc.name = format!("{name}pc{i}").into();
        room.power_creeps.push(pc);
    }
    room
}

/// Mostly towards (and past) the nearest edge.
fn outward(rng: &mut Rng, from: Pos) -> Direction {
    if rng.chance(30) {
        return rng.pick(&Direction::ALL);
    }
    let (x, y) = (from.x(), from.y());
    let dx = i8::from(x >= 46) - i8::from(x <= 3);
    let dy = i8::from(y >= 46) - i8::from(y <= 3);
    let (dx, dy) = match (dx, dy) {
        (0, 0) => return rng.pick(&Direction::ALL),
        (dx, dy) if dx != 0 && dy != 0 => match rng.below(3) {
            0 => (dx, 0),
            1 => (0, dy),
            _ => (dx, dy),
        },
        d => d,
    };
    Direction::ALL.into_iter().find(|d| d.dx_dy() == (dx, dy)).unwrap_or(Direction::Top)
}

fn border_tick(rng: &mut Rng, world: &World, known: &[ObjId]) -> WorldTick {
    let mut tick = WorldTick::default();
    for (&name, room) in &world.rooms {
        let here: Vec<ObjId> = room_ids(room).into_iter().filter(|id| known.contains(id)).collect();
        let mut batch = Vec::new();
        for c in room.creeps.iter().filter(|c| matches!(c.owner, U1 | U2)) {
            if rng.chance(70) {
                let dir = outward(rng, c.pos);
                batch
                    .push((c.owner, Intent::Creep { actor: c.id, action: CreepAction::Move(dir) }));
                let mate = room.creeps.iter().find(|m| {
                    m.owner == c.owner && m.id != c.id && m.pos.is_near_to(c.pos) && !m.spawning
                });
                if let Some(m) = mate.filter(|_| rng.chance(30)) {
                    batch.push((
                        c.owner,
                        Intent::Creep { actor: c.id, action: CreepAction::Pull(m.id) },
                    ));
                    let follow = CreepAction::MoveToCreep(c.id);
                    batch.push((c.owner, Intent::Creep { actor: m.id, action: follow }));
                }
            }
            if rng.chance(40) && !here.is_empty() {
                // Targets in other rooms fail in the runtime's validation, which `World::step` skips.
                let target = rng.pick(&here);
                let action = creep_action(rng, target);
                batch.push((c.owner, Intent::Creep { actor: c.id, action }));
            }
        }
        for pc in &room.power_creeps {
            if rng.chance(70) {
                let dir = outward(rng, pc.pos);
                batch.push((
                    pc.owner,
                    Intent::PowerCreep { actor: pc.id, action: PowerCreepAction::Move(dir) },
                ));
            }
        }
        if !batch.is_empty() {
            tick.room.insert(name, batch);
        }
    }
    tick
}

/// Each intent under the room its actor stands in at that tick, as the server stores them, and
/// none aimed into another room (the runtime's validation rejects those): a shrunk case can keep
/// home a creep that crossed when the case was drawn.
fn rehome(world: &World, ticks: &[WorldTick]) -> Vec<WorldTick> {
    let mut now = world.clone();
    let mut out = Vec::new();
    for tick in ticks {
        let room_of =
            |id: ObjId| now.rooms.iter().find_map(|(n, r)| room_ids(r).contains(&id).then_some(*n));
        let mut moved = WorldTick { room: BTreeMap::new(), global: tick.global.clone() };
        for (&listed, batch) in &tick.room {
            for (user, intent) in batch {
                let ids = std::cell::RefCell::new(Vec::new());
                map_ids(&[(*user, intent.clone())], |id| {
                    ids.borrow_mut().push(id);
                    id
                });
                let rooms: Vec<RoomName> = ids.take().into_iter().filter_map(room_of).collect();
                let home = rooms.first().copied().unwrap_or(listed);
                if rooms.iter().all(|&r| r == home) {
                    moved.room.entry(home).or_default().push((*user, intent.clone()));
                }
            }
        }
        let room_intents = moved
            .room
            .iter()
            .map(|(name, batch)| (*name, as_runtime_sees(&now.rooms[name], batch)))
            .collect();
        now.step_with_global(&room_intents, &[]);
        out.push(moved);
    }
    out
}

impl FuzzCase for BorderCase {
    fn generate(seed: u64) -> Self {
        let mut g = Gen { rng: Rng(seed), free: Vec::new(), next_id: 0 };
        let mut rooms = BTreeMap::new();
        for (i, name) in BORDER_ROOMS.iter().enumerate() {
            if i >= 2 && g.rng.chance(50) {
                continue;
            }
            let name: RoomName = name.parse().unwrap();
            let room = gen_border_room(&mut g, name, &rooms);
            rooms.insert(name, room);
        }
        // Every room's structures predate every creep: one newer than a creep that wears it
        // ticks after it officially (docs/DIVERGENCES.md, room tick phase ordering).
        let later = |id: ObjId| ObjId::from_u64(id.raw() as u64 | 1 << 40);
        for room in rooms.values_mut() {
            room.creeps.iter_mut().for_each(|c| c.id = later(c.id));
            room.power_creeps.iter_mut().for_each(|c| c.id = later(c.id));
        }
        let mut rooms = rooms.into_values();
        let mut world = world_of(&rooms.next().unwrap(), START);
        for room in rooms {
            register_power_creeps(&mut world, &room);
            world.insert_room(room);
        }
        let known: Vec<ObjId> = world.rooms.values().flat_map(|r| room_ids(r)).collect();
        let mut rng = Rng(seed ^ 0x6b6b_6b6b);
        let mut ticks = Vec::new();
        let mut now = world.clone();
        for _ in 0..run_length(&mut rng, 2, 8) {
            let tick = border_tick(&mut rng, &now, &known);
            let room_intents = tick
                .room
                .iter()
                .map(|(name, batch)| (*name, as_runtime_sees(&now.rooms[name], batch)))
                .collect();
            now.step_with_global(&room_intents, &[]);
            ticks.push(tick);
        }
        Self { world, ticks }
    }

    fn check(&self) -> Option<String> {
        caught(|| world_parity_diff(&self.world, &rehome(&self.world, &self.ticks)))
    }

    fn reductions(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.ticks.len() > 1 {
            let mut c = self.clone();
            c.ticks.pop();
            out.push(c);
        }
        for t in 0..self.ticks.len() {
            for (&name, batch) in &self.ticks[t].room {
                for i in 0..batch.len() {
                    let mut c = self.clone();
                    let b = c.ticks[t].room.get_mut(&name).unwrap();
                    b.remove(i);
                    if b.is_empty() {
                        c.ticks[t].room.remove(&name);
                    }
                    out.push(c);
                }
            }
        }
        out.extend(
            smaller_worlds(&self.world, |_| true)
                .into_iter()
                .map(|world| Self { world, ticks: self.ticks.clone() }),
        );
        out
    }

    fn describe(&self) -> String {
        let rooms: Vec<Value> = self.world.rooms.values().flat_map(live_room_objects).collect();
        format!(
            "rooms: {:?}\nminimal objects: {}\nminimal intents: {:#?}",
            self.world.rooms.keys().map(ToString::to_string).collect::<Vec<_>>(),
            canonical_json(&Value::from(rooms)),
            self.ticks.iter().map(|t| &t.room).collect::<Vec<_>>()
        )
    }
}

/// Two players' power creep accounts (spawned, cooling down, being deleted) and flags, driven by
/// every `PowerCreep` account method and every flag method.
#[derive(Clone)]
pub(crate) struct AccountCase {
    world: World,
    ticks: Vec<WorldTick>,
}

const ACCOUNT_ROOMS: [&str; 3] = ["W1N1", "W2N1", "W1N3"];
const PC_NAMES: [&str; 4] = ["ann", "bo", "cy", "dee"];
const FLAG_NAMES: [&str; 4] = ["Flag1", "Flag2", "home", "x"];

fn gen_power_spawn(g: &mut Gen, room: &mut RoomState, owner: UserId) {
    let mut s = plain_structure(
        g.id(),
        Pos::new(30, 30).unwrap(),
        Some(owner),
        POWER_SPAWN_HITS,
        POWER_SPAWN_HITS,
        StructureData::PowerSpawn,
    );
    s.store = Store::with_resource_capacity(ResourceType::Energy, POWER_SPAWN_ENERGY_CAPACITY);
    s.store.set_resource_capacity(ResourceType::Power, POWER_SPAWN_POWER_CAPACITY);
    room.structures.push(s);
}

/// An account at rest: cooled down or still cooling, maybe queued for deletion. Cooldowns sit
/// far from the run, since the official ones are wall-clock.
fn gen_resting_account(g: &mut Gen, owner: UserId, name: &str) -> PowerCreepAccount {
    let points = g.rng.range(0, 6) as u8;
    let (level, powers) = gen_powers(&mut g.rng, points);
    let per_level = u32::from(level) + 1;
    PowerCreepAccount {
        id: g.id(),
        name: name.into(),
        owner,
        class: PowerClass::Operator,
        level,
        hits_max: POWER_CREEP_HITS * per_level,
        store_capacity: POWER_CREEP_CARRY * per_level,
        powers,
        spawn_cooldown_time: Some(if g.rng.chance(70) { 0 } else { START + 9600 }),
        delete_time: g.rng.chance(20).then_some(START + 28_800),
        room: None,
    }
}

fn gen_flag(g: &mut Gen, owner: UserId, name: &str, rooms: &[RoomName]) -> Flag {
    Flag {
        name: name.into(),
        owner,
        room: g.rng.pick(rooms),
        pos: Pos::new(g.rng.range(0, 49) as u8, g.rng.range(0, 49) as u8).unwrap(),
        color: Color::from_u8(g.rng.range(1, 10) as u8).unwrap(),
        secondary_color: Color::from_u8(g.rng.range(1, 10) as u8).unwrap(),
    }
}

fn pc_global(
    rng: &mut Rng,
    world: &World,
    user: UserId,
    known: &[ObjId],
) -> PowerCreepGlobalAction {
    let mine: Vec<&PowerCreepAccount> =
        world.power_creeps.values().filter(|a| a.owner == user).collect();
    // New accounts get different ids on each side, so ids name only the generated ones.
    let own: Vec<ObjId> =
        known.iter().copied().filter(|id| mine.iter().any(|a| a.id == *id)).collect();
    let id = match rng.below(10) {
        0 => ObjId::from_u64(999),
        1..=7 if !own.is_empty() => rng.pick(&own),
        _ if !known.is_empty() => rng.pick(known),
        _ => ObjId::from_u64(999),
    };
    let name = |rng: &mut Rng| match mine.is_empty() || rng.chance(40) {
        true => SmolStr::from(rng.pick(&PC_NAMES)),
        false => rng.pick_ref(&mine).name.clone(),
    };
    match rng.below(8) {
        0 => PowerCreepGlobalAction::Create { name: name(rng), class: PowerClass::Operator },
        1 => {
            let have: Vec<PowerId> = world
                .power_creeps
                .get(&id)
                .map_or_else(Vec::new, |a| a.powers.keys().copied().collect());
            let power = if have.is_empty() || rng.chance(50) {
                PowerId::from_u16(rng.range(1, 19) as u16).unwrap()
            } else {
                rng.pick(&have)
            };
            PowerCreepGlobalAction::Upgrade { id, power }
        }
        2 | 3 => {
            let spawns: Vec<(ObjId, RoomName, bool)> = world
                .rooms
                .values()
                .flat_map(|r| {
                    r.structures
                        .iter()
                        .filter(|s| s.structure_type() == StructureType::PowerSpawn)
                        .map(|s| (s.id, r.name, s.owner == Some(user)))
                })
                .collect();
            let mine: Vec<(ObjId, RoomName, bool)> =
                spawns.iter().copied().filter(|s| s.2).collect();
            let pool = if mine.is_empty() || rng.chance(20) { &spawns } else { &mine };
            let (power_spawn_id, room) = if pool.is_empty() {
                (ObjId::from_u64(999), world.rooms.keys().next().copied().unwrap())
            } else {
                let (id, room, _) = rng.pick(pool);
                (id, room)
            };
            PowerCreepGlobalAction::Spawn { name: name(rng), power_spawn_id, room }
        }
        4 => PowerCreepGlobalAction::Suicide(id),
        5 => PowerCreepGlobalAction::Delete { id },
        6 => PowerCreepGlobalAction::CancelDelete { id },
        _ => PowerCreepGlobalAction::Rename { id, name: name(rng) },
    }
}

/// At most one change to each flag a tick: official turns two into a remove and two creates
/// (docs/DIVERGENCES.md).
fn flag_global(
    rng: &mut Rng,
    world: &World,
    user: UserId,
    touched: &mut Vec<SmolStr>,
) -> Option<FlagAction> {
    let rooms: Vec<RoomName> = world.rooms.keys().copied().collect();
    let pos = |rng: &mut Rng| Pos::new(rng.range(0, 49) as u8, rng.range(0, 49) as u8).unwrap();
    let color = |rng: &mut Rng| Color::from_u8(rng.range(1, 10) as u8).unwrap();
    let mine: Vec<SmolStr> = world
        .flags
        .values()
        .filter(|f| f.owner == user && !touched.contains(&f.name))
        .map(|f| f.name.clone())
        .collect();
    if mine.is_empty() || rng.chance(40) {
        let name = rng.chance(70).then(|| SmolStr::from(rng.pick(&FLAG_NAMES)));
        let (color, secondary_color) = (color(rng), color(rng));
        return Some(FlagAction::Create {
            room: rng.pick(&rooms),
            pos: pos(rng),
            name,
            color,
            secondary_color,
        });
    }
    let name = rng.pick_ref(&mine).clone();
    touched.push(name.clone());
    Some(match rng.below(3) {
        0 => FlagAction::Remove { name },
        1 => FlagAction::SetPosition { name, room: rng.pick(&rooms), pos: pos(rng) },
        _ => FlagAction::SetColor { name, color: color(rng), secondary_color: color(rng) },
    })
}

impl FuzzCase for AccountCase {
    fn generate(seed: u64) -> Self {
        let mut g = Gen { rng: Rng(seed), free: Vec::new(), next_id: 0 };
        let mut world = World::new(START);
        for (user, name) in [(U1, "alice"), (U2, "bob")] {
            world.register_user(user, name);
            let u = world.users.get_mut(&user).unwrap();
            u.power = u64::from(g.rng.range(0, 150)) * 1000;
        }
        let mut names: Vec<RoomName> = ACCOUNT_ROOMS.iter().map(|n| n.parse().unwrap()).collect();
        for _ in 0..g.rng.range(1, 3) {
            let name = names.swap_remove(g.rng.below(names.len() as u64) as usize);
            let owner = g.rng.pick(&[Some(U1), Some(U2), None]);
            let mut room = gen_terminal_room(&mut g, name, owner);
            if let Some(owner) = owner.filter(|_| g.rng.chance(85)) {
                gen_power_spawn(&mut g, &mut room, owner);
            }
            register_power_creeps(&mut world, &room);
            world.insert_room(room);
        }
        let rooms: Vec<RoomName> = world.rooms.keys().copied().collect();
        for user in [U1, U2] {
            for name in PC_NAMES {
                let taken = world.power_creeps.values().any(|a| a.owner == user && a.name == name);
                if !taken && g.rng.chance(30) {
                    let account = gen_resting_account(&mut g, user, name);
                    world.power_creeps.insert(account.id, account);
                }
            }
            for name in FLAG_NAMES {
                if g.rng.chance(30) {
                    let flag = gen_flag(&mut g, user, name, &rooms);
                    world.flags.insert((user, flag.name.clone()), flag);
                }
            }
        }

        let known: Vec<ObjId> = world.power_creeps.keys().copied().collect();
        let mut rng = Rng(seed ^ 0x3c3c_3c3c);
        let mut now = world.clone();
        let mut ticks = Vec::new();
        for _ in 0..rng.range(1, 5) {
            let mut tick = WorldTick::default();
            for (&name, room) in &now.rooms {
                let mut batch = Vec::new();
                for pc in &room.power_creeps {
                    if !known.contains(&pc.id) || !rng.chance(40) {
                        continue;
                    }
                    let action = PowerCreepAction::Move(rng.pick(&Direction::ALL));
                    batch.push((pc.owner, Intent::PowerCreep { actor: pc.id, action }));
                }
                if !batch.is_empty() {
                    tick.room.insert(name, batch);
                }
            }
            // Official bugs, not replicated (docs/DIVERGENCES.md §4), stay out: one
            // user's flags undone by another's, a spawn's room object missing a same-tick
            // upgrade, and two accounts given one name.
            let flagger = rng.pick(&[U1, U2]);
            for user in [U1, U2] {
                let (mut touched, mut named) = (Vec::new(), Vec::new());
                let mut stages = Vec::new();
                for _ in 0..rng.range(0, 4) {
                    let intent = if user != flagger || rng.chance(55) {
                        let action = pc_global(&mut rng, &now, user, &known);
                        let stage = matches!(action, PowerCreepGlobalAction::Spawn { .. });
                        if matches!(
                            action,
                            PowerCreepGlobalAction::Spawn { .. }
                                | PowerCreepGlobalAction::Upgrade { .. }
                        ) {
                            if stages.iter().any(|&s| s != stage) {
                                continue;
                            }
                            stages.push(stage);
                        }
                        if let PowerCreepGlobalAction::Create { name, .. }
                        | PowerCreepGlobalAction::Rename { name, .. } = &action
                        {
                            if named.contains(name) {
                                continue;
                            }
                            named.push(name.clone());
                        }
                        GlobalIntent::PowerCreep(action)
                    } else {
                        match flag_global(&mut rng, &now, user, &mut touched) {
                            Some(action) => GlobalIntent::Flag(action),
                            None => continue,
                        }
                    };
                    tick.global.push((user, intent));
                }
            }
            let room_intents = tick
                .room
                .iter()
                .map(|(name, batch)| (*name, as_runtime_sees(&now.rooms[name], batch)))
                .collect();
            now.step_with_global(&room_intents, &tick.global);
            ticks.push(tick);
        }
        Self { world, ticks }
    }

    fn check(&self) -> Option<String> {
        caught(|| world_parity_diff(&self.world, &self.ticks))
    }

    fn reductions(&self) -> Vec<Self> {
        let mut out = Vec::new();
        if self.ticks.len() > 1 {
            let mut c = self.clone();
            c.ticks.pop();
            out.push(c);
        }
        for t in 0..self.ticks.len() {
            for i in 0..self.ticks[t].global.len() {
                let mut c = self.clone();
                c.ticks[t].global.remove(i);
                out.push(c);
            }
            for &name in self.ticks[t].room.keys() {
                let mut c = self.clone();
                c.ticks[t].room.remove(&name);
                out.push(c);
            }
        }
        for key in self.world.flags.keys() {
            let mut c = self.clone();
            c.world.flags.remove(key);
            out.push(c);
        }
        for (&id, a) in &self.world.power_creeps {
            let mut c = self.clone();
            c.world.power_creeps.remove(&id);
            if let Some(room) = a.room.and_then(|r| c.world.rooms.get_mut(&r)) {
                room.power_creeps.retain(|pc| pc.id != id);
            }
            out.push(c);
        }
        out
    }

    fn describe(&self) -> String {
        let rooms: Vec<Value> = self.world.rooms.values().flat_map(live_room_objects).collect();
        format!(
            "minimal objects: {}\naccounts: {:#?}\nflags: {:?}\npower: {:?}\nminimal intents: {:#?}",
            canonical_json(&Value::from(rooms)),
            self.world.power_creeps.values().collect::<Vec<_>>(),
            self.world.flags.values().collect::<Vec<_>>(),
            self.world.users.iter().map(|(u, s)| (u, s.power)).collect::<Vec<_>>(),
            self.ticks.iter().map(|t| (&t.room, &t.global)).collect::<Vec<_>>()
        )
    }
}

/// Random searches by `overtick-pathfinder` and the official native PathFinder.
pub(crate) use pathfinding::PathCase;

mod pathfinding {
    use overtick_pathfinder::{
        CostMatrix, Goal, PathFinder, RoomDecision, SearchAbort, SearchOpts, WorldPos,
    };
    use overtick_types::{Terrain, TileTerrain};

    use super::*;

    #[derive(Clone, Debug)]
    enum Callback {
        Blocked,
        Matrix(Vec<(u8, u8, u8)>),
    }

    #[derive(Clone)]
    pub(crate) struct PathCase {
        rooms: Vec<(RoomName, Terrain)>,
        /// `None`: no `roomCallback`; rooms it leaves out get terrain costs.
        callbacks: Option<Vec<(RoomName, Callback)>>,
        origin: WorldPos,
        goals: Vec<Goal>,
        opts: SearchOpts,
    }

    /// The native module's world coordinate of a room: W127N127 is 0.
    fn native_room(room: RoomName) -> (i32, i32) {
        (128 + i32::from(room.wx), 128 + i32::from(room.wy))
    }

    fn native_pos(p: WorldPos) -> Value {
        let (rx, ry) = native_room(p.room);
        json!({ "xx": rx * 50 + i32::from(p.pos.x()), "yy": ry * 50 + i32::from(p.pos.y()) })
    }

    /// Like `Rng::pick`, for choices that themselves draw from `rng`.
    fn one_of<T: Copy, const N: usize>(items: [T; N], rng: &mut Rng) -> T {
        rng.pick(&items)
    }

    fn gen_terrain(rng: &mut Rng) -> Terrain {
        let mut t = Terrain::plain();
        let walls = rng.pick(&[0, 5, 15, 30, 42]);
        let swamps = rng.pick(&[0, 10, 30]);
        let set = |t: &mut Terrain, x: u32, y: u32, tile| {
            t.set(Pos::new(x as u8, y as u8).unwrap(), tile);
        };
        for x in 0..50 {
            for y in 0..50 {
                if rng.chance(walls) {
                    set(&mut t, x, y, TileTerrain::Wall);
                } else if rng.chance(swamps) {
                    set(&mut t, x, y, TileTerrain::Swamp);
                }
            }
        }
        for _ in 0..rng.range(0, 6) {
            let tile = rng.pick(&[TileTerrain::Wall, TileTerrain::Swamp, TileTerrain::Plain]);
            let (x0, y0) = (rng.range(0, 49), rng.range(0, 49));
            for x in x0..=(x0 + rng.range(0, 15)).min(49) {
                for y in y0..=(y0 + rng.range(0, 15)).min(49) {
                    set(&mut t, x, y, tile);
                }
            }
        }
        // Real rooms are walled at the edge but for their exits.
        if rng.chance(60) {
            for i in 0..50 {
                for (x, y) in [(i, 0), (i, 49), (0, i), (49, i)] {
                    set(&mut t, x, y, TileTerrain::Wall);
                }
            }
            for _ in 0..rng.range(1, 8) {
                let (from, len) = (rng.range(1, 45), rng.range(1, 8));
                let edge = rng.below(4);
                for i in from..(from + len).min(49) {
                    let (x, y) = [(i, 0), (i, 49), (0, i), (49, i)][edge as usize];
                    set(&mut t, x, y, TileTerrain::Plain);
                }
            }
        }
        t
    }

    fn gen_matrix(rng: &mut Rng) -> Vec<(u8, u8, u8)> {
        let mut cells = std::collections::BTreeMap::new();
        for _ in 0..rng.pick(&[0, 5, 40, 300]) {
            let cost = rng.pick(&[0, 1, 2, 255, 255]).max(if rng.chance(30) {
                rng.range(1, 255) as u8
            } else {
                0
            });
            cells.insert((rng.range(0, 49) as u8, rng.range(0, 49) as u8), cost);
        }
        if rng.chance(30) {
            let (x, cost) = (rng.range(0, 49) as u8, rng.pick(&[255, 20]));
            (0..50).for_each(|y| _ = cells.insert((x, y), cost));
        }
        cells.into_iter().map(|((x, y), c)| (x, y, c)).collect()
    }

    fn gen_pos(rng: &mut Rng, rooms: &[RoomName]) -> WorldPos {
        let room = rng.pick(rooms);
        let (mut x, mut y) = (rng.range(0, 49) as u8, rng.range(0, 49) as u8);
        match rng.below(10) {
            0 => x = rng.pick(&[0, 49]),
            1 => y = rng.pick(&[0, 49]),
            _ => {}
        }
        WorldPos::new(room, Pos::new(x, y).unwrap())
    }

    fn near(rng: &mut Rng, p: WorldPos) -> WorldPos {
        let x = (i32::from(p.pos.x()) + rng.range(0, 10) as i32 - 5).clamp(0, 49);
        let y = (i32::from(p.pos.y()) + rng.range(0, 10) as i32 - 5).clamp(0, 49);
        WorldPos::new(p.room, Pos::new(x as u8, y as u8).unwrap())
    }

    fn gen_opts(rng: &mut Rng) -> SearchOpts {
        SearchOpts {
            plain_cost: one_of([1, 1, 2, rng.range(1, 254) as u8], rng),
            swamp_cost: one_of([5, 5, 1, 10, rng.range(1, 254) as u8], rng),
            flee: rng.chance(20),
            max_ops: one_of([2000, 2000, rng.range(1, 300), rng.range(300, 20_000), 100_000], rng),
            max_rooms: one_of([16, 1, 2, rng.range(1, 64)], rng) as usize,
            max_cost: one_of([u32::MAX, u32::MAX, rng.range(1, 500), rng.range(1, 5000)], rng),
            heuristic_weight: one_of(
                [
                    1.2,
                    1.0,
                    f64::from(rng.range(10, 90)) / 10.0,
                    f64::from(rng.range(1000, 9000)) / 1000.0,
                ],
                rng,
            ),
        }
    }

    impl PathCase {
        fn generate(seed: u64) -> Self {
            let mut rng = Rng(seed ^ 0x5041_5448);
            // Around E0/W0 and N0/S0, so names change sign within one search.
            let (bx, by) = (rng.range(0, 4) as i16 - 3, rng.range(0, 4) as i16 - 3);
            let (w, h) = rng.pick(&[(1, 1), (2, 1), (2, 2), (3, 3), (5, 1), (4, 4)]);
            let mut grid = Vec::new();
            for dx in 0..w {
                for dy in 0..h {
                    grid.push(RoomName::from_coords(bx + dx, by + dy));
                }
            }
            // The world goes on past the rooms the search starts and ends in.
            let mut rooms: Vec<(RoomName, Terrain)> = Vec::new();
            for dx in -1..=w {
                for dy in -1..=h {
                    rooms.push((RoomName::from_coords(bx + dx, by + dy), gen_terrain(&mut rng)));
                }
            }
            if rng.chance(10) {
                rooms.remove(rng.below(rooms.len() as u64) as usize);
            }
            let opts = gen_opts(&mut rng);
            let origin = gen_pos(&mut rng, &grid);
            // A flee goal only matters near the origin, and a search toward one already in
            // range ends before it starts.
            let goals = (0..rng.pick(&[1, 1, 1, 2, 4, 12]))
                .map(|_| {
                    if opts.flee {
                        Goal {
                            pos: near(&mut rng, origin),
                            range: one_of([rng.range(2, 12), rng.range(0, 60)], &mut rng),
                        }
                    } else {
                        let pos = if rng.chance(10) {
                            near(&mut rng, origin)
                        } else {
                            gen_pos(&mut rng, &grid)
                        };
                        Goal { pos, range: one_of([0, 0, 1, 1, 3, rng.range(0, 60)], &mut rng) }
                    }
                })
                .collect();
            let callbacks = rng.chance(70).then(|| {
                rooms
                    .iter()
                    .map(|(r, _)| r)
                    .filter_map(|&r| match rng.below(100) {
                        0..65 => None,
                        65..73 => Some((r, Callback::Blocked)),
                        _ => Some((r, Callback::Matrix(gen_matrix(&mut rng)))),
                    })
                    .collect()
            });
            Self { rooms, callbacks, origin, goals, opts }
        }

        fn payload(&self) -> Value {
            let o = &self.opts;
            json!({
                "rooms": self.rooms.iter()
                    .map(|(r, t)| json!({ "room": r.to_string(), "terrain": t.to_screeps_str() }))
                    .collect::<Vec<_>>(),
                "callbacks": self.callbacks.as_ref().map(|cbs| {
                    let mut m = Map::new();
                    for (r, cb) in cbs {
                        let (rx, ry) = native_room(*r);
                        let v = match cb {
                            Callback::Blocked => Value::from(false),
                            Callback::Matrix(cells) => cells.iter()
                                .map(|&(x, y, c)| json!([x, y, c]))
                                .collect::<Vec<_>>()
                                .into(),
                        };
                        m.insert(format!("{rx},{ry}"), v);
                    }
                    Value::from(m)
                }),
                "origin": native_pos(self.origin),
                "goals": self.goals.iter()
                    .map(|g| json!({ "range": g.range, "pos": native_pos(g.pos) }))
                    .collect::<Vec<_>>(),
                "opts": {
                    "plainCost": o.plain_cost, "swampCost": o.swamp_cost, "flee": o.flee,
                    "maxOps": o.max_ops, "maxRooms": o.max_rooms, "maxCost": o.max_cost,
                    "heuristicWeight": o.heuristic_weight,
                },
            })
        }

        fn overtick(&self) -> Value {
            let terrains: BTreeMap<RoomName, Terrain> = self.rooms.iter().cloned().collect();
            let mut calls = Vec::new();
            // One finder for every case, so its memory carried between searches is checked too.
            thread_local!(static FINDER: std::cell::RefCell<PathFinder> = std::cell::RefCell::new(PathFinder::new()));
            let res = FINDER.with_borrow_mut(|finder| {
                finder.search_checked(self.origin, &self.goals, &self.opts, &terrains, |room| {
                    let Some(cbs) = &self.callbacks else {
                        return RoomDecision::Default;
                    };
                    calls.push(json!(native_room(room)));
                    match cbs.iter().find(|(r, _)| *r == room).map(|(_, cb)| cb) {
                        None => RoomDecision::Default,
                        Some(Callback::Blocked) => RoomDecision::Blocked,
                        Some(Callback::Matrix(cells)) => {
                            let mut m = CostMatrix::new();
                            for &(x, y, c) in cells {
                                m.set(Pos::new(x, y).unwrap(), c);
                            }
                            RoomDecision::Matrix(std::borrow::Cow::Owned(m))
                        }
                    }
                })
            });
            let mut out = match res {
                Ok(r) => json!({
                    "path": r.path.iter().map(|&p| {
                        let n = native_pos(p);
                        json!([n["xx"].clone(), n["yy"].clone()])
                    }).collect::<Vec<_>>(),
                    "ops": r.ops, "cost": r.cost, "incomplete": r.incomplete,
                }),
                Err(SearchAbort::MissingTerrain(_)) => {
                    json!({ "error": SearchAbort::MISSING_TERRAIN })
                }
                Err(e) => json!({ "error": format!("{e:?}") }),
            };
            out.insert("calls", calls).unwrap();
            out
        }

        fn official(&self) -> Value {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../oracle/path_step.cjs");
            let mut child = Command::new("node")
                .arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn node");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(simd_json::to_string(&self.payload()).unwrap().as_bytes())
                .unwrap();
            let mut output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            simd_json::to_owned_value(&mut output.stdout).unwrap()
        }
    }

    impl FuzzCase for PathCase {
        const CASES: u64 = 512;

        fn generate(seed: u64) -> Self {
            Self::generate(seed)
        }

        fn check(&self) -> Option<String> {
            caught(|| {
                let (ours, theirs) =
                    (canonical_json(&self.overtick()), canonical_json(&self.official()));
                (ours != theirs).then(|| format!("rust={ours}\noracle={theirs}"))
            })
        }

        fn reductions(&self) -> Vec<Self> {
            let mut out = Vec::new();
            for i in (0..self.goals.len()).filter(|_| self.goals.len() > 1) {
                let mut c = self.clone();
                c.goals.remove(i);
                out.push(c);
            }
            if let Some(cbs) = &self.callbacks {
                for (i, (_, cb)) in cbs.iter().enumerate() {
                    let mut c = self.clone();
                    c.callbacks.as_mut().unwrap().remove(i);
                    out.push(c);
                    if let Callback::Matrix(cells) = cb
                        && cells.len() > 1
                    {
                        for half in [&cells[..cells.len() / 2], &cells[cells.len() / 2..]] {
                            let mut c = self.clone();
                            c.callbacks.as_mut().unwrap()[i].1 = Callback::Matrix(half.to_vec());
                            out.push(c);
                        }
                    }
                }
            }
            for i in 0..self.rooms.len() {
                let mut c = self.clone();
                c.rooms.remove(i);
                out.push(c);
                if self.rooms[i].1 != Terrain::plain() {
                    let mut c = self.clone();
                    c.rooms[i].1 = Terrain::plain();
                    out.push(c);
                }
            }
            out
        }

        fn describe(&self) -> String {
            format!("minimal search: {}", canonical_json(&self.payload()))
        }
    }
}
