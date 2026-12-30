use overtick_types::{
    BodyPartType, Creep, CreepAction, EffectId, Intent, MarketOrder, ObjId, OrderType, Pos,
    ResourceType, RoomName, Store, Structure, StructureType, UserId,
    constants::STRONGHOLD_DECAY_TICKS,
};

use crate::{
    meter::RuleMod,
    state::{RoomState, TerminalTransfer, World},
    worldgen::{SplitMix64, is_highway_corridor, is_highway_crossroads, mix64, npc_terminal},
};

/// Official Season 12 live trader catalog: `(resource, price_milli, amount, commodity_tier)`.
pub const SEASON12_TRADER_CATALOG: &[(ResourceType, u64, u32, u8)] = &[
    (ResourceType::Wire, 419_000, 1500, 0),
    (ResourceType::Cell, 419_000, 1500, 0),
    (ResourceType::Alloy, 419_000, 1500, 0),
    (ResourceType::Condensate, 419_000, 1500, 0),
    (ResourceType::Composite, 284_000, 1500, 0),
    (ResourceType::Crystal, 776_000, 1000, 0),
    (ResourceType::Liquid, 869_000, 1000, 0),
    (ResourceType::Switch, 6_295_000, 68, 1),
    (ResourceType::Phlegm, 7_322_000, 68, 1),
    (ResourceType::Tube, 10_776_000, 68, 1),
    (ResourceType::Concentrate, 6_905_000, 68, 1),
    (ResourceType::Transistor, 46_395_000, 11, 2),
    (ResourceType::Tissue, 52_970_000, 11, 2),
    (ResourceType::Fixtures, 41_913_000, 11, 2),
    (ResourceType::Extract, 53_537_000, 11, 2),
    (ResourceType::Microchip, 230_485_000, 3, 3),
    (ResourceType::Muscle, 266_427_000, 3, 3),
    (ResourceType::Frame, 213_554_000, 3, 3),
    (ResourceType::Spirit, 225_878_000, 3, 3),
    (ResourceType::Circuit, 817_392_000, 1, 4),
    (ResourceType::Organoid, 1_021_779_000, 1, 4),
    (ResourceType::Hydraulics, 806_460_000, 1, 4),
    (ResourceType::Emanation, 978_871_000, 1, 4),
    (ResourceType::Device, 3_324_272_000, 5, 5),
    (ResourceType::Organism, 3_200_285_000, 5, 5),
    (ResourceType::Machine, 2_977_861_000, 5, 5),
    (ResourceType::Essence, 3_619_587_000, 5, 5),
];

/// Optional Season 12 rule toggles (isolated from standard classic Screeps rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Season12Config {
    pub seed: u64,
    /// Remove any `StructureType::Portal` when its room ticks.
    pub no_portals: bool,
    /// Strip player-owned market orders (`order.user.is_some()`), leaving NPC orders only.
    pub npc_market_only: bool,
    /// Restrict `Terminal.send` to target terminals owned by the same player.
    pub own_terminals_only: bool,
    /// Boost Highway Source Keepers (27 deterministic boost mixes) and have them attack the
    /// room's `TerminalNode` when no player creep is in range. They drop nothing.
    pub highway_keepers: bool,
    /// Rotate 1 commodity NPC buy order per crossroads room (`trader_lifetime_min..trader_lifetime_max`).
    pub rotating_traders: bool,
    pub trader_lifetime_min: u32,
    pub trader_lifetime_max: u32,
    /// Unused: a sale scores the price it was paid. Goes with the next breaking release.
    pub score_per_level: [u64; 6],
}

impl Default for Season12Config {
    fn default() -> Self {
        Self {
            seed: 0x0000_5120_0000_0001,
            no_portals: true,
            npc_market_only: true,
            own_terminals_only: true,
            highway_keepers: true,
            rotating_traders: true,
            trader_lifetime_min: 4_000,
            trader_lifetime_max: 6_000,
            score_per_level: [1, 3, 9, 27, 81, 243],
        }
    }
}

/// Dedicated optional `RuleMod` implementing Season 12's non-core rules.
#[derive(Debug, Clone, Copy, Default)]
pub struct Season12Mod {
    pub config: Season12Config,
}

impl Season12Mod {
    #[must_use]
    pub const fn new(config: Season12Config) -> Self {
        Self { config }
    }
}

impl RuleMod for Season12Mod {
    fn pre_room_tick(&self, room: &mut RoomState, _time: u32) {
        if self.config.no_portals {
            room.structures.retain(|s| s.structure_type() != StructureType::Portal);
        }
        if self.config.highway_keepers && is_highway_corridor(room.name) {
            boost_highway_keepers(room);
        }
    }

    fn extra_room_intents(&self, room: &RoomState, _time: u32, out: &mut Vec<(UserId, Intent)>) {
        if !self.config.highway_keepers || !is_highway_corridor(room.name) {
            return;
        }
        let Some(node) =
            room.structures.iter().find(|s| s.structure_type() == StructureType::TerminalNode)
        else {
            return;
        };
        for creep in &room.creeps {
            if creep.owner != UserId::SOURCE_KEEPER || creep.spawning {
                continue;
            }
            push_highway_keeper_intents(room, creep, node.id, node.pos, out);
        }
    }

    fn post_room_tick(&self, room: &mut RoomState, time: u32) {
        thin_stronghold_loot(room, time);
        if self.config.highway_keepers && is_highway_corridor(room.name) {
            boost_highway_keepers(room);
            for tomb in &mut room.tombstones {
                if tomb.creep_owner == UserId::SOURCE_KEEPER {
                    tomb.store = Store::default();
                }
            }
        }
    }

    fn allow_terminal_send(&self, world: &World, send: &TerminalTransfer) -> bool {
        if !self.config.own_terminals_only {
            return true;
        }
        let sender_owner = world
            .rooms
            .get(&send.sender_room)
            .and_then(|r| r.structure(send.sender_id))
            .and_then(|s| s.owner);
        let dest_owner = world.rooms.get(&send.target_room).and_then(|r| {
            r.structures
                .iter()
                .find(|s| s.structure_type() == StructureType::Terminal)
                .and_then(|s| s.owner)
        });
        sender_owner.is_some() && sender_owner == dest_owner
    }

    fn post_global_tick(&self, world: &mut World) {
        if self.config.npc_market_only {
            let mut refunds: Vec<(UserId, u64)> = Vec::new();
            world.orders.retain(|_, order| {
                if let Some(uid) = order.user {
                    let fee = overtick_types::constants::market_fee_milli(
                        order.price_milli,
                        order.remaining_amount,
                    );
                    refunds.push((uid, fee));
                    false
                } else {
                    true
                }
            });
            for (uid, fee) in refunds {
                if let Some(u) = world.users.get_mut(&uid) {
                    u.credits_milli = u.credits_milli.saturating_add(fee);
                }
            }
        }
        if self.config.rotating_traders {
            score_season12_sales(world);
            rotate_season12_traders(world, self.config);
        }
    }
}

/// Live Season 12 strongholds hold a fifth of the standard loot, in containers and core alike.
fn thin_stronghold_loot(room: &mut RoomState, time: u32) {
    const LOOT_DIVISOR: u32 = 5;
    let RoomState { structures, ruins, effects, .. } = room;
    let deployed = structures.iter().any(|s| {
        s.structure_type() == StructureType::InvaderCore
            && effects.get(&s.id).is_some_and(|list| {
                list.iter().any(|e| {
                    e.id == EffectId::COLLAPSE_TIMER && e.end_time == time + STRONGHOLD_DECAY_TICKS
                })
            })
    });
    let containers = structures.iter_mut().filter(|s| {
        deployed && s.structure_type() == StructureType::Container && effects.contains_key(&s.id)
    });
    let cores = ruins
        .iter_mut()
        .filter(|r| r.structure_type == StructureType::InvaderCore && r.destroy_time == time);
    for (id, store) in
        containers.map(|s| (s.id, &mut s.store)).chain(cores.map(|r| (r.id, &mut r.store)))
    {
        let mut rng = SplitMix64::new(id.raw() as u64);
        let loot: Vec<_> = store.iter().collect();
        for (resource, amount) in loot {
            let kept = (amount + rng.below(u64::from(LOOT_DIVISOR)) as u32) / LOOT_DIVISOR;
            store.remove(resource, amount - kept);
        }
    }
}

/// Returns the Season 12 commodity tier (`0..=5`) for any commodity in `SEASON12_TRADER_CATALOG`.
#[must_use]
pub fn season12_commodity_tier(resource: ResourceType) -> Option<u8> {
    SEASON12_TRADER_CATALOG.iter().find(|&&(r, ..)| r == resource).map(|&(_, _, _, tier)| tier)
}

fn score_season12_sales(world: &mut World) {
    let last_tick = world.time.saturating_sub(1);
    for tx in world.transactions.iter().rev() {
        if tx.time < last_tick {
            break;
        }
        if tx.time != last_tick || tx.recipient.is_some() {
            continue;
        }
        if let Some(seller) = tx.sender
            && season12_commodity_tier(tx.resource_type).is_some()
            && let Some(price) = tx.order_price_milli
        {
            let pts = (price / 1000).saturating_mul(u64::from(tx.amount));
            *world.season12_scores.entry(seller).or_default() += pts;
        }
    }
}

fn trader_order_lifetime(order_id: overtick_types::ObjId, cfg: Season12Config) -> u32 {
    let lo = cfg.trader_lifetime_min.max(1);
    let hi = cfg.trader_lifetime_max.max(lo);
    if hi == lo {
        return lo;
    }
    let span = u64::from(hi - lo);
    lo + (mix64(order_id.raw() as u64 ^ cfg.seed) % span) as u32
}

fn rotate_season12_traders(world: &mut World, cfg: Season12Config) {
    let time = world.time;
    // Live, a sold out order stands at 0 units to the end of its time; no other comes before.
    world.orders.retain(|&id, o| {
        o.user.is_some() || time < o.created.saturating_add(trader_order_lifetime(id, cfg))
    });

    let crossroads: Vec<RoomName> =
        world.rooms.keys().copied().filter(|&r| is_highway_crossroads(r)).collect();
    // Live Season 12 has an NPC terminal in every crossroads room; captured worlds omit it.
    for &rname in &crossroads {
        let Some(room) = world.rooms.get(&rname) else { continue };
        if room
            .structures
            .iter()
            .any(|s| s.structure_type() == StructureType::Terminal && s.owner.is_none())
        {
            continue;
        }
        let Some(terminal) = npc_terminal(room, ObjId::from_u64(0)) else { continue };
        let id = world.alloc_global_id(time);
        if let Some(room) = world.rooms.get_mut(&rname) {
            room.structures.push(Structure { id, ..terminal });
            world.active_rooms.insert(rname);
        }
    }

    for rname in crossroads {
        let has_buy = world.orders.values().any(|o| {
            o.user.is_none() && o.room_name == Some(rname) && o.order_type == OrderType::Buy
        });
        if has_buy {
            continue;
        }
        let h = mix64(
            cfg.seed
                ^ u64::from(time)
                ^ ((u64::from(rname.wx.cast_unsigned()) << 32)
                    | u64::from(rname.wy.cast_unsigned())),
        );
        let (resource_type, price_milli, amount, _) =
            SEASON12_TRADER_CATALOG[(h as usize) % SEASON12_TRADER_CATALOG.len()];
        let id = world.alloc_global_id(time);
        world.orders.insert(
            id,
            MarketOrder {
                id,
                user: None,
                order_type: OrderType::Buy,
                resource_type,
                room_name: Some(rname),
                price_milli,
                total_amount: amount,
                remaining_amount: amount,
                amount,
                active: true,
                created: time,
            },
        );
    }
}

/// Deterministic 27-mix Season 12 Highway Keeper boost tiers derived from `id`.
#[must_use]
pub fn highway_keeper_boosts(seed: u64) -> (ResourceType, ResourceType, ResourceType) {
    const TOUGH_TIERS: [ResourceType; 3] = [
        ResourceType::GhodiumOxide,
        ResourceType::GhodiumAlkalide,
        ResourceType::CatalyzedGhodiumAlkalide,
    ];
    const ATTACK_TIERS: [ResourceType; 3] =
        [ResourceType::UtriumHydride, ResourceType::UtriumAcid, ResourceType::CatalyzedUtriumAcid];
    const RANGED_TIERS: [ResourceType; 3] = [
        ResourceType::KeaniumOxide,
        ResourceType::KeaniumAlkalide,
        ResourceType::CatalyzedKeaniumAlkalide,
    ];
    let h = mix64(seed);
    (
        TOUGH_TIERS[(h % 3) as usize],
        ATTACK_TIERS[((h >> 16) % 3) as usize],
        RANGED_TIERS[((h >> 32) % 3) as usize],
    )
}

fn boost_highway_keepers(room: &mut RoomState) {
    for creep in &mut room.creeps {
        if creep.owner != UserId::SOURCE_KEEPER || creep.body.iter().any(|p| p.boost.is_some()) {
            continue;
        }
        let (tough_b, atk_b, rng_b) = highway_keeper_boosts(creep.id.raw() as u64);
        for part in &mut creep.body {
            part.boost = match part.kind {
                BodyPartType::Tough => Some(tough_b),
                BodyPartType::Attack => Some(atk_b),
                BodyPartType::RangedAttack => Some(rng_b),
                _ => part.boost,
            };
        }
    }
}

fn push_highway_keeper_intents(
    room: &RoomState,
    creep: &Creep,
    node_id: ObjId,
    node_pos: Pos,
    out: &mut Vec<(UserId, Intent)>,
) {
    // The engine's own keeper AI fights the hostiles in range; the node gets what is left.
    let players = room.creeps.iter().map(|c| (c.owner, c.pos));
    let hostile = players
        .chain(room.power_creeps.iter().map(|p| (p.owner, p.pos)))
        .filter(|(owner, _)| !owner.is_npc())
        .map(|(_, pos)| creep.pos.range_to(pos))
        .min()
        .unwrap_or(u8::MAX);
    let dist = creep.pos.range_to(node_pos);
    if dist <= 1 && hostile > 1 {
        out.push((
            UserId::SOURCE_KEEPER,
            Intent::Creep { actor: creep.id, action: CreepAction::Attack(node_id) },
        ));
    }
    if dist <= 3 && hostile > 3 {
        out.push((
            UserId::SOURCE_KEEPER,
            Intent::Creep { actor: creep.id, action: CreepAction::RangedAttack(node_id) },
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use overtick_types::{
        BodyPartType, Creep, Direction, MarketOrder, ObjId, OrderType, Pos, ResourceType, RoomName,
        Store, Structure, StructureData, StructureType, Terrain, TileTerrain, UserId,
        constants::{TERMINAL_CAPACITY, TERMINAL_HITS, TERMINAL_NODE_HITS},
    };

    use super::*;
    use crate::{
        stronghold::spawn_stronghold,
        worldgen::{SectorConfig, generate_sector_world},
    };

    #[test]
    fn season12_mod_enforces_no_portals_npc_market_own_terminals_and_highway_keepers() {
        let mut world = World::new(100);
        let u1 = UserId(10);
        let u2 = UserId(11);
        world.register_user(u1, "p1");
        world.register_user(u2, "p2");

        // Highway corridor room E0N1 (mx==0, my==1) with a portal, a TerminalNode, and an unboosted keeper
        let hw: RoomName = "E0N1".parse().unwrap();
        let mut terrain = Terrain::plain();
        terrain.set(Pos::new(10, 10).unwrap(), TileTerrain::Wall);
        let mut hw_room = RoomState::empty(hw, terrain);
        let node_id = ObjId::from_u64(1);
        hw_room.structures.push(Structure {
            id: node_id,
            pos: Pos::new(10, 10).unwrap(),
            owner: None,
            hits: TERMINAL_NODE_HITS,
            hits_max: TERMINAL_NODE_HITS,
            store: Store::default(),
            off: false,
            data: StructureData::TerminalNode { active: true },
        });
        hw_room.structures.push(Structure {
            id: ObjId::from_u64(2),
            pos: Pos::new(25, 25).unwrap(),
            owner: None,
            hits: 0,
            hits_max: 0,
            store: Store::default(),
            off: false,
            data: StructureData::Portal {
                destination_room: "E5N5".parse().unwrap(),
                destination_pos: Pos::new(25, 25).unwrap(),
                decay_time: None,
                unstable_time: None,
            },
        });
        let keeper_id = ObjId::from_u64(3);
        let mut parts = vec![BodyPartType::Tough; 17];
        parts.extend(std::iter::repeat_n(BodyPartType::Move, 13));
        for _ in 0..10 {
            parts.push(BodyPartType::Attack);
            parts.push(BodyPartType::RangedAttack);
        }
        hw_room.creeps.push(Creep::new(
            keeper_id,
            "KeeperHW",
            UserId::SOURCE_KEEPER,
            Pos::new(11, 10).unwrap(),
            &parts,
        ));
        world.insert_room(hw_room);

        // Two rooms with different terminal owners to verify own_terminals_only
        let r1: RoomName = "E1N1".parse().unwrap();
        let r2: RoomName = "E2N1".parse().unwrap();
        for (rname, owner, tid) in [(r1, u1, 20), (r2, u2, 21)] {
            let mut r = RoomState::empty(rname, Terrain::plain());
            r.structures.push(Structure {
                id: ObjId::from_u64(tid + 100),
                pos: Pos::new(5, 5).unwrap(),
                owner: Some(owner),
                hits: 0,
                hits_max: 0,
                store: Store::default(),
                off: false,
                data: StructureData::Controller {
                    level: 6,
                    progress: 0,
                    downgrade_time: Some(50_000),
                    safe_mode: None,
                    safe_mode_available: 0,
                    safe_mode_cooldown: None,
                    upgrade_blocked: None,
                    reservation: None,
                    sign: None,
                },
            });
            let mut store = Store::with_general_capacity(TERMINAL_CAPACITY);
            store.add(ResourceType::Energy, 50_000);
            r.structures.push(Structure {
                id: ObjId::from_u64(tid),
                pos: Pos::new(10, 10).unwrap(),
                owner: Some(owner),
                hits: TERMINAL_HITS,
                hits_max: TERMINAL_HITS,
                store,
                off: false,
                data: StructureData::Terminal { cooldown_time: 0 },
            });
            world.insert_room(r);
        }

        // One NPC order (kept) + one player order (stripped by npc_market_only)
        let npc_ord = ObjId::from_u64(300);
        let player_ord = ObjId::from_u64(301);
        for (oid, owner) in [(npc_ord, None), (player_ord, Some(u1))] {
            world.orders.insert(
                oid,
                MarketOrder {
                    id: oid,
                    user: owner,
                    order_type: OrderType::Buy,
                    resource_type: ResourceType::Energy,
                    room_name: Some(r1),
                    price_milli: 1000,
                    total_amount: 1000,
                    remaining_amount: 1000,
                    amount: 1000,
                    active: true,
                    created: 100,
                },
            );
        }

        let mut intents = BTreeMap::new();
        intents.insert(
            r1,
            vec![(
                u1,
                Intent::TerminalSend {
                    actor: ObjId::from_u64(20),
                    resource: ResourceType::Energy,
                    amount: 1000,
                    target_room: r2,
                    description: None,
                },
            )],
        );

        let s12 = Season12Mod::default();
        world.step_with_global_and_mod(&intents, &[], &s12);

        // 1. Portal removed
        assert!(
            !world.rooms[&hw]
                .structures
                .iter()
                .any(|s| s.structure_type() == StructureType::Portal)
        );
        // 2. Highway keeper got boosted AND damaged the TerminalNode
        let keeper = world.rooms[&hw].creep(keeper_id).unwrap();
        assert!(keeper.body.iter().any(|p| p.boost.is_some()));
        let node = world.rooms[&hw].structure(node_id).unwrap();
        assert!(node.hits < TERMINAL_NODE_HITS, "highway keeper attacked TerminalNode");
        // 3. Player order stripped, NPC order kept
        assert!(world.orders.contains_key(&npc_ord));
        assert!(!world.orders.contains_key(&player_ord));
        // 4. Cross-owner terminal send blocked by own_terminals_only
        assert_eq!(
            world.rooms[&r2]
                .structure(ObjId::from_u64(21))
                .unwrap()
                .store
                .amount(ResourceType::Energy),
            50_000
        );
    }

    #[test]
    fn season12_strongholds_hold_a_fifth_of_the_loot() {
        let loot = |rule_mod: &dyn RuleMod| {
            let mut world = generate_sector_world(SectorConfig::default());
            let name: RoomName = "E4N4".parse().unwrap();
            world.rooms.get_mut(&name).unwrap().structures.clear();
            let core = spawn_stronghold(&mut world, name, 3, Some(2), 42).unwrap();
            world.step_with_mod(&BTreeMap::new(), rule_mod);
            world.step_with_mod(&BTreeMap::new(), rule_mod);
            let count = |store: &Store| store.iter().map(|(_, n)| n).sum::<u32>();
            let room = world.rooms.get_mut(&name).unwrap();
            let containers: u32 = room
                .structures
                .iter()
                .filter(|s| s.structure_type() == StructureType::Container)
                .map(|s| count(&s.store))
                .sum();

            let hunter = ObjId::from_u64(777);
            let target = room.structure_mut(core).unwrap();
            target.hits = 1;
            let beside = target.pos.step(Direction::Left).unwrap();
            let body = [BodyPartType::Attack; 50];
            room.effects.remove(&core);
            room.structures.retain(|s| s.structure_type() != StructureType::Rampart);
            room.creeps.push(Creep::new(hunter, "c", UserId(10), beside, &body));
            let attack = Intent::Creep { actor: hunter, action: CreepAction::Attack(core) };
            let intents = BTreeMap::from([(name, vec![(UserId(10), attack)])]);
            world.step_with_mod(&intents, rule_mod);
            let ruin = world.rooms[&name].ruins.iter().find(|r| r.structure_id == core).unwrap();
            [containers, count(&ruin.store)]
        };
        let (full, thin) = (loot(&crate::NoopMod), loot(&Season12Mod::default()));
        for (full, thin) in full.into_iter().zip(thin) {
            // Each stack is rounded up or down on its own.
            assert!(full > 25 && thin.abs_diff(full / 5) <= 9, "{full} became {thin}");
        }
    }

    #[test]
    fn season12_keeper_walks_from_its_lair_to_the_node() {
        let cfg = SectorConfig { enable_highway_lairs: true, ..SectorConfig::default() };
        let mut world = generate_sector_world(cfg);
        let name = *world.rooms.keys().find(|&&r| is_highway_corridor(r)).unwrap();
        world.rooms.retain(|&r, _| r == name);
        let s12 = Season12Mod::default();
        for _ in 0..600 {
            world.step_with_mod(&BTreeMap::new(), &s12);
        }
        let room = &world.rooms[&name];
        let node =
            room.structures.iter().find(|s| s.structure_type() == StructureType::TerminalNode);
        let node = node.unwrap();
        assert_eq!(room.creeps.len(), 1);
        assert_eq!(room.creeps[0].pos.range_to(node.pos), 1);
        assert!(node.hits < TERMINAL_NODE_HITS);
    }

    #[test]
    fn season12_sold_out_order_keeps_its_place() {
        let mut world = generate_sector_world(SectorConfig::default());
        let s12 = Season12Mod::new(Season12Config {
            trader_lifetime_min: 10,
            trader_lifetime_max: 11,
            ..Season12Config::default()
        });
        world.step_with_mod(&BTreeMap::new(), &s12);
        let sold = *world.orders.keys().next().unwrap();
        world.orders.get_mut(&sold).unwrap().remaining_amount = 0;
        let count = world.orders.len();
        for _ in 0..9 {
            world.step_with_mod(&BTreeMap::new(), &s12);
            assert!(world.orders.contains_key(&sold));
        }
        world.step_with_mod(&BTreeMap::new(), &s12);
        assert!(!world.orders.contains_key(&sold));
        assert_eq!(world.orders.len(), count);
    }

    #[test]
    fn season12_highway_keepers_drop_nothing() {
        let tomb_is_empty = |room: &str, rule_mod: &dyn RuleMod| {
            let room: RoomName = room.parse().unwrap();
            let mut world = World::new(100);
            let user = UserId(10);
            world.register_user(user, "p1");
            let mut state = RoomState::empty(room, Terrain::plain());
            let (keeper, hunter) = (ObjId::from_u64(1), ObjId::from_u64(2));
            for (id, owner, x) in [(keeper, UserId::SOURCE_KEEPER, 10), (hunter, user, 11)] {
                let pos = Pos::new(x, 10).unwrap();
                let mut creep = Creep::new(id, "c", owner, pos, &[BodyPartType::RangedAttack; 10]);
                creep.age_time = Some(1600);
                state.creeps.push(creep);
            }
            state.creep_mut(keeper).unwrap().hits = 1;
            world.insert_room(state);
            let attack = Intent::Creep { actor: hunter, action: CreepAction::RangedAttack(keeper) };
            let intents = BTreeMap::from([(room, vec![(user, attack)])]);
            world.step_with_mod(&intents, rule_mod);
            let tombs = &world.rooms[&room].tombstones;
            assert_eq!(tombs.len(), 1);
            tombs[0].store.is_empty()
        };
        let s12 = Season12Mod::default();
        assert!(tomb_is_empty("E0N1", &s12));
        assert!(!tomb_is_empty("E5N4", &s12), "sector keepers still drop");
        assert!(!tomb_is_empty("E0N1", &crate::meter::NoopMod));
    }

    #[test]
    fn season12_traders_place_missing_crossroads_terminal() {
        let mut world = generate_sector_world(SectorConfig::default());
        let npc_terminal =
            |s: &Structure| s.structure_type() == StructureType::Terminal && s.owner.is_none();
        for room in world.rooms.values_mut() {
            room.structures.retain(|s| !npc_terminal(s));
        }
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &Season12Mod::default());
        let crossroads: Vec<_> =
            world.rooms.keys().copied().filter(|&r| is_highway_crossroads(r)).collect();
        assert!(!crossroads.is_empty());
        for r in crossroads {
            let term = world.rooms[&r].structures.iter().find(|s| npc_terminal(s));
            let term = term.expect("NPC terminal placed");
            assert_eq!(world.rooms[&r].terrain.get(term.pos), TileTerrain::Wall);
            assert!(world.orders.values().any(|o| o.user.is_none() && o.room_name == Some(r)));
        }
    }

    #[test]
    fn season12_rotating_traders_score_sales_and_room_status_newbie_walls_clear() {
        use overtick_types::{
            GlobalIntent, MarketAction, RoomStatusKind,
            constants::{TERMINAL_CAPACITY, TERMINAL_HITS, WALL_HITS},
        };

        let mut world = generate_sector_world(SectorConfig::default());
        let u1 = UserId(10);
        world.register_user(u1, "seller");

        let normal_room = *world
            .rooms
            .keys()
            .find(|&&r| crate::worldgen::classify_room(r) == crate::worldgen::RoomKind::Normal)
            .expect("normal room");
        // Mark normal room Novice expiring at tick 2 with a perimeter newbie wall at (0, 25)
        world.set_room_status(normal_room, RoomStatusKind::Novice, Some(2));
        {
            let room = world.rooms.get_mut(&normal_room).unwrap();
            room.structures.push(Structure {
                id: ObjId::from_u64(900),
                pos: Pos::new(0, 25).unwrap(),
                owner: None,
                hits: WALL_HITS,
                hits_max: WALL_HITS,
                store: Store::default(),
                off: false,
                data: StructureData::ConstructedWall { decay_time: Some(2), newbie_wall: true },
            });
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
            for &(res, ..) in SEASON12_TRADER_CATALOG {
                store.add(res, 200);
            }
            room.structures.push(Structure {
                id: ObjId::from_u64(901),
                pos: Pos::new(25, 25).unwrap(),
                owner: Some(u1),
                hits: TERMINAL_HITS,
                hits_max: TERMINAL_HITS,
                store,
                off: false,
                data: StructureData::Terminal { cooldown_time: 0 },
            });
        }

        let s12 = Season12Mod::new(Season12Config {
            trader_lifetime_min: 3,
            trader_lifetime_max: 4,
            ..Season12Config::default()
        });
        // Step 1: seeds 1 rotating commodity buy order on crossroads terminal
        world.step_with_global_and_mod(&BTreeMap::new(), &[], &s12);
        let buy_order = world
            .orders
            .values()
            .find(|o| o.user.is_none() && o.order_type == OrderType::Buy)
            .cloned()
            .expect("S12 rotating trader buy order");

        // Step 2 (at time == 2): newbie wall expires AND player sells 1 unit to S12 trader for points!
        let deal = GlobalIntent::Market(MarketAction::Deal {
            order_id: buy_order.id,
            amount: 1,
            target_room: Some(normal_room),
        });
        world.step_with_global_and_mod(&BTreeMap::new(), &[(u1, deal)], &s12);
        assert_eq!(world.room_status_of(normal_room).status, RoomStatusKind::Normal);
        assert!(!world.rooms[&normal_room].structures.iter().any(|s| s.id == ObjId::from_u64(900)));
        let paid = buy_order.price_milli / 1000;
        assert_eq!(world.season12_scores.get(&u1).copied(), Some(paid));
    }
}
