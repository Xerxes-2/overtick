use serde::{Deserialize, Serialize};
use strum::{Display, EnumDiscriminants, EnumString, FromRepr, IntoStaticStr, VariantArray};

pub const INTENT_CPU_COST: f64 = 0.2;
pub const RAW_MEMORY_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MEMORY_SEGMENT_COUNT: usize = 100;
pub const MEMORY_SEGMENT_MAX_LENGTH: usize = 100 * 1024;
pub const INTER_SHARD_MEMORY_MAX_LENGTH: usize = 100 * 1024;
/// The tick length assumed where a date is needed and no server says how long its ticks are.
pub const NOMINAL_TICK_MS: u64 = 3000;
/// Both the active-segment and the saved-per-tick limit.
pub const MEMORY_SEGMENTS_PER_TICK: usize = 10;
/// Official per-tick `Game.cpu.limit` of a fresh account.
pub const CPU_DEFAULT_LIMIT: f64 = 20.0;
/// Official driver's `memoryLimit` of a player's isolate, which holds JS and WASM memory alike.
pub const BOT_MEMORY_MB: u32 = 256;
pub const CPU_BUCKET_SIZE: f64 = 10_000.0;
pub const CPU_MAX_PER_TICK: f64 = 500.0;

/// `Game.cpu.tickLimit` (driver `data.js`): a negative bucket counts as empty.
#[must_use]
pub fn cpu_tick_limit(bucket: f64, limit: f64) -> f64 {
    (bucket.max(0.0) + limit).min(CPU_MAX_PER_TICK)
}

/// Driver runtime-driver.js: the loop gets `tickLimit + 5` ms of wall clock, at least 30.
#[must_use]
pub fn cpu_loop_timeout_ms(tick_limit: f64) -> u64 {
    (tick_limit.ceil() as u64 + 5).max(30)
}

/// Bucket after a run (driver `make.js`): usage rounds up and may drive it negative.
#[must_use]
pub fn cpu_bucket_after_run(bucket: f64, limit: f64, used: f64) -> f64 {
    (bucket + limit - used.ceil()).min(CPU_BUCKET_SIZE)
}

/// `None` when the tick runs; otherwise the bucket after the skipped
/// "CPU bucket is empty" tick, floored at `-2 * limit` (driver `make.js`).
#[must_use]
pub fn cpu_bucket_after_skip(bucket: f64, limit: f64) -> Option<f64> {
    if bucket >= 0.0 {
        return None;
    }
    Some(if bucket < -2.0 * limit { -2.0 * limit } else { bucket + limit })
}

pub const CREEP_LIFE_TIME: u32 = 1500;
pub const CREEP_CLAIM_LIFE_TIME: u32 = 600;
pub const CREEP_CORPSE_RATE: f64 = 0.2;
pub const CREEP_PART_MAX_ENERGY: f64 = 125.0;
pub const CREEP_SPAWN_TIME: u32 = 3;
pub const MAX_CREEP_SIZE: usize = 50;
pub const BODYPART_HITS: u8 = 100;
pub const CARRY_CAPACITY: u32 = 50;

pub const HARVEST_POWER: u32 = 2;
pub const HARVEST_MINERAL_POWER: u32 = 1;
pub const HARVEST_DEPOSIT_POWER: u32 = 1;
pub const REPAIR_POWER: u32 = 100;
pub const REPAIR_COST: f64 = 0.01;
pub const DISMANTLE_POWER: u32 = 50;
pub const DISMANTLE_COST: f64 = 0.005;
pub const BUILD_POWER: u32 = 5;
pub const ATTACK_POWER: u32 = 30;
pub const UPGRADE_CONTROLLER_POWER: u32 = 1;
pub const RANGED_ATTACK_POWER: u32 = 10;
pub const HEAL_POWER: u32 = 12;
pub const RANGED_HEAL_POWER: u32 = 4;

pub const SOURCE_ENERGY_CAPACITY: u32 = 3000;
pub const SOURCE_ENERGY_NEUTRAL_CAPACITY: u32 = 1500;
pub const SOURCE_ENERGY_KEEPER_CAPACITY: u32 = 4000;
pub const ENERGY_REGEN_TIME: u32 = 300;
pub const ENERGY_DECAY: u32 = 1000;

pub const SPAWN_HITS: u32 = 5000;
pub const SPAWN_ENERGY_START: u32 = 300;
pub const SPAWN_ENERGY_CAPACITY: u32 = 300;
pub const EXTENSION_HITS: u32 = 1000;
pub const ROAD_HITS: u32 = 5000;
pub const ROAD_WEAROUT: u32 = 1;
pub const ROAD_WEAROUT_POWER_CREEP: u32 = 100;
pub const ROAD_DECAY_AMOUNT: u32 = 100;
pub const ROAD_DECAY_TIME: u32 = 1000;
pub const CONSTRUCTION_COST_ROAD_SWAMP_RATIO: u32 = 5;
pub const CONSTRUCTION_COST_ROAD_WALL_RATIO: u32 = 150;
pub const WALL_HITS: u32 = 1;
pub const WALL_HITS_MAX: u32 = 300_000_000;
pub const RAMPART_HITS: u32 = 1;
pub const RAMPART_DECAY_AMOUNT: u32 = 300;
pub const RAMPART_DECAY_TIME: u32 = 100;
pub const CONTAINER_HITS: u32 = 250_000;
pub const CONTAINER_CAPACITY: u32 = 2000;
pub const CONTAINER_DECAY: u32 = 5000;
pub const CONTAINER_DECAY_TIME: u32 = 100;
pub const CONTAINER_DECAY_TIME_OWNED: u32 = 500;
pub const STORAGE_HITS: u32 = 10_000;
pub const STORAGE_CAPACITY: u32 = 1_000_000;
pub const TOWER_HITS: u32 = 3000;
pub const TOWER_CAPACITY: u32 = 1000;
pub const TOWER_ENERGY_COST: u32 = 10;
pub const TOWER_POWER_ATTACK: u32 = 600;
pub const TOWER_POWER_HEAL: u32 = 400;
pub const TOWER_POWER_REPAIR: u32 = 800;
pub const TOWER_OPTIMAL_RANGE: u8 = 5;
pub const TOWER_FALLOFF_RANGE: u8 = 20;
pub const TOWER_FALLOFF: f64 = 0.75;
pub const LINK_HITS: u32 = 1000;
pub const LINK_HITS_MAX: u32 = 1000;
pub const LINK_CAPACITY: u32 = 800;
pub const LINK_COOLDOWN: u16 = 1;
pub const LINK_LOSS_RATIO: f64 = 0.03;
pub const SPAWN_RENEW_RATIO: f64 = 1.2;
pub const OBSERVER_HITS: u32 = 500;
pub const EXTRACTOR_HITS: u32 = 500;
pub const LAB_HITS: u32 = 500;
pub const LAB_ENERGY_CAPACITY: u32 = 2000;
pub const LAB_MINERAL_CAPACITY: u32 = 3000;
pub const LAB_BOOST_ENERGY: u32 = 20;
pub const LAB_BOOST_MINERAL: u32 = 30;
pub const LAB_UNBOOST_ENERGY: u32 = 0;
pub const LAB_UNBOOST_MINERAL: u32 = 15;
pub const LAB_REACTION_AMOUNT: u32 = 5;
pub const LAB_COOLDOWN: u32 = 10;
pub const EXTRACTOR_COOLDOWN: u16 = 5;
pub const MINERAL_REGEN_TIME: u32 = 50_000;
pub const MINERAL_MIN_AMOUNT_VALUE: u32 = 35_000;
pub const MINERAL_RANDOM_FACTOR: u32 = 2;
pub const MINERAL_DENSITY: [u32; 5] = [0, 15_000, 35_000, 70_000, 100_000];
pub const MINERAL_DENSITY_PROBABILITY: [f64; 5] = [0.0, 0.1, 0.5, 0.9, 1.0];
pub const MINERAL_DENSITY_CHANGE: f64 = 0.05;
pub const DENSITY_LOW: u8 = 1;
pub const DENSITY_MODERATE: u8 = 2;
pub const DENSITY_HIGH: u8 = 3;
pub const DENSITY_ULTRA: u8 = 4;
pub const CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD: u32 = 5000;
pub const TERMINAL_HITS: u32 = 3000;
pub const TERMINAL_CAPACITY: u32 = 300_000;
pub const TERMINAL_COOLDOWN: u32 = 10;
pub const TERMINAL_SEND_COST: f64 = 0.1;
pub const TERMINAL_MIN_SEND: u32 = 100;
pub const TERMINAL_NODE_HITS: u32 = 2_000_000;
pub const TERMINAL_NODE_REPAIR_PER_TICK: u32 = 400;
pub const TERMINAL_NODE_BLOCKER_CLEARANCE: u8 = 3;
/// For a room with no spot at `TERMINAL_NODE_BLOCKER_CLEARANCE`.
pub const TERMINAL_NODE_CRAMPED_CLEARANCE: u8 = 2;
pub const OBSERVER_RANGE: u32 = 10;
pub const GCL_MULTIPLY: u32 = 1_000_000;
pub const GCL_POW: f64 = 2.4;
pub const GCL_NOVICE: u32 = 3;
pub const MAX_CONSTRUCTION_SITES: usize = 100;
pub const POWER_SPAWN_HITS: u32 = 5000;
pub const POWER_SPAWN_ENERGY_CAPACITY: u32 = 5000;
pub const POWER_SPAWN_POWER_CAPACITY: u32 = 100;
pub const POWER_SPAWN_ENERGY_RATIO: u32 = 50;
pub const NUKER_HITS: u32 = 1000;
pub const NUKER_ENERGY_CAPACITY: u32 = 300_000;
pub const NUKER_GHODIUM_CAPACITY: u32 = 5000;
pub const NUKER_COOLDOWN: u32 = 100_000;
pub const NUKE_LAND_TIME: u32 = 50_000;
pub const NUKE_RANGE: u32 = 10;
pub const NUKE_DAMAGE_CENTER: u32 = 10_000_000;
pub const NUKE_DAMAGE_SPLASH: u32 = 5_000_000;
pub const CONTROLLER_NUKE_BLOCKED_UPGRADE: u32 = 200;
pub const FACTORY_HITS: u32 = 1000;
pub const FACTORY_CAPACITY: u32 = 50_000;

pub const RUIN_DECAY: u32 = 500;
pub const RUIN_DECAY_POWER_BANK: u32 = 10;
pub const TOMBSTONE_DECAY_PER_PART: u32 = 5;
pub const TOMBSTONE_DECAY_POWER_CREEP: u32 = 500;
pub const ROAD_FATIGUE_MULTIPLIER: u32 = 1;

pub const CONTROLLER_RESERVE: u32 = 1;
pub const CONTROLLER_RESERVE_MAX: u32 = 5000;
pub const CONTROLLER_MAX_UPGRADE_PER_TICK: u32 = 15;
pub const CONTROLLER_ATTACK_BLOCKED_UPGRADE: u32 = 1000;
pub const CONTROLLER_CLAIM_DOWNGRADE: u32 = 300;
pub const CONTROLLER_DOWNGRADE_RESTORE: u32 = 100;
pub const SAFE_MODE_DURATION: u32 = 20_000;
pub const SAFE_MODE_COOLDOWN: u32 = 50_000;
pub const SAFE_MODE_COST: u32 = 1000;
pub const DEPOSIT_EXHAUST_MULTIPLY: f64 = 0.001;
pub const DEPOSIT_EXHAUST_POW: f64 = 1.2;
pub const DEPOSIT_DECAY_TIME: u32 = 50_000;

#[must_use]
pub fn deposit_cooldown(harvested: u32) -> u32 {
    (DEPOSIT_EXHAUST_MULTIPLY * f64::from(harvested).powf(DEPOSIT_EXHAUST_POW)).ceil() as u32
}
pub const POWER_BANK_HITS: u32 = 2_000_000;
pub const POWER_BANK_CAPACITY_MIN: u32 = 500;
pub const POWER_BANK_CAPACITY_MAX: u32 = 5_000;
pub const POWER_BANK_CAPACITY_CRIT: f64 = 0.3;
pub const POWER_BANK_DECAY: u32 = 5_000;
pub const POWER_BANK_HIT_BACK: f64 = 0.5;
pub const POWER_BANK_RESPAWN_TIME: u32 = 50_000;
pub const INVADERS_ENERGY_GOAL: u32 = 100_000;
/// Backend `place-spawn` `invaderGoal` for a newly placed spawn.
pub const NEWBIE_INVADER_GOAL: u32 = 1_000_000;
/// Backend `respawnUser` ruin lifetime.
pub const RESPAWN_RUIN_DECAY: u32 = 500_000;
/// Backend `place-spawn` lifetime of ruins left by other users' structures.
pub const PLACE_SPAWN_RUIN_DECAY: u32 = 100_000;
pub const INVADER_CORE_HITS: u32 = 100_000;
pub const INVADER_CORE_CONTROLLER_POWER: u32 = 2;
pub const INVADER_CORE_CONTROLLER_DOWNGRADE: u32 = 5_000;
pub const INVADER_CORE_EXPAND_TIME: [u32; 6] = [0, 4_000, 3_500, 3_000, 2_500, 2_000];
pub const INVADER_CORE_CREEP_SPAWN_TIME: [u32; 6] = [0, 0, 6, 3, 2, 1];
pub const STRONGHOLD_DECAY_TICKS: u32 = 75_000;
/// Official backend `genStrongholds` deploy countdown (a literal there).
pub const STRONGHOLD_DEPLOY_TICKS: u32 = 5_000;
pub const STRONGHOLD_RAMPART_HITS: [u32; 6] = [0, 100_000, 200_000, 500_000, 1_000_000, 2_000_000];
pub const PORTAL_DECAY: u32 = 30_000;
pub const PORTAL_UNSTABLE: u64 = 864_000_000;
pub const PORTAL_MIN_TIMEOUT: u64 = 1_036_800_000;
pub const PORTAL_MAX_TIMEOUT: u64 = 1_900_800_000;
pub const MARKET_FEE: f64 = 0.05;
pub const MARKET_MAX_ORDERS: usize = 300;
pub const MARKET_MAX_DEALS_PER_TICK: usize = 10;
/// For each kind of order edit, and of account call on power creeps.
pub const MARKET_MAX_MODS_PER_TICK: usize = 50;
pub const MARKET_ORDER_LIFE_TIME: u64 = 2_592_000_000;
/// Deterministic tick equivalent of official 30-day `MARKET_ORDER_LIFE_TIME` (at ~3s/tick).
pub const MARKET_ORDER_LIFE_TIME_TICKS: u32 = 30 * MARKET_DAY_TICKS;
/// A day of the market's history, at 3 s a tick.
pub const MARKET_DAY_TICKS: u32 = 28_800;
pub const PIXEL_CPU_COST: u32 = 10_000;
pub const POWER_LEVEL_MULTIPLY: u32 = 1000;
pub const POWER_LEVEL_POW: u32 = 2;
pub const POWER_CREEP_SPAWN_COOLDOWN: u64 = 28_800_000;
pub const POWER_CREEP_DELETE_COOLDOWN: u64 = 86_400_000;
pub const POWER_CREEP_MAX_LEVEL: u8 = 25;
pub const POWER_CREEP_LIFE_TIME: u32 = 5000;
/// Official `POWER_CREEP_HITS` per level (`hitsMax = 1000 * (level + 1)`).
pub const POWER_CREEP_HITS: u32 = 1000;
/// Official `POWER_CREEP_CARRY` per level (`storeCapacity = 100 * (level + 1)`).
pub const POWER_CREEP_CARRY: u32 = 100;
/// Official `fake-runtime.js` `moveTo` default `reusePath`.
pub const NPC_REUSE_PATH: u32 = 5;
/// Official `keepers/pretick.js` `reusePath`.
pub const KEEPER_REUSE_PATH: u32 = 50;
pub const WORLD_WIDTH: u32 = 202;
pub const WORLD_HEIGHT: u32 = 202;
pub const TERRAIN_MASK_WALL: u8 = 1;
pub const TERRAIN_MASK_SWAMP: u8 = 2;
pub const TERRAIN_MASK_LAVA: u8 = 4;
pub const CREEP_RANGED_ACTION_RANGE: u8 = 3;
pub const LAB_REACTION_RANGE: u8 = 2;
pub const INVADER_USERNAME: &str = "Invader";
pub const SOURCE_KEEPER_USERNAME: &str = "Source Keeper";
pub const SYSTEM_USERNAME: &str = "Screeps";
pub const SIGN_PLANNED_AREA: &str = "A new Novice or Respawn Area is being planned somewhere in this sector. Please make sure all important rooms are reserved.";
pub const FLAGS_LIMIT: usize = 10_000;
pub const FLAG_NAME_MAX_LEN: usize = 100;

pub const CONTROLLER_LEVELS: [u32; 9] =
    [0, 200, 45_000, 135_000, 405_000, 1_215_000, 3_645_000, 10_935_000, 0];

pub const CONTROLLER_DOWNGRADE: [u32; 9] =
    [0, 20_000, 10_000, 20_000, 40_000, 80_000, 120_000, 150_000, 200_000];

pub const RAMPART_HITS_MAX: [u32; 9] =
    [0, 0, 300_000, 1_000_000, 3_000_000, 10_000_000, 30_000_000, 100_000_000, 300_000_000];

pub const EXTENSION_ENERGY_CAPACITY: [u32; 9] = [50, 50, 50, 50, 50, 50, 50, 100, 200];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, FromRepr)]
#[repr(i8)]
pub enum ErrorCode {
    Ok = 0,
    NotOwner = -1,
    NoPath = -2,
    NameExists = -3,
    Busy = -4,
    NotFound = -5,
    NotEnough = -6,
    InvalidTarget = -7,
    Full = -8,
    NotInRange = -9,
    InvalidArgs = -10,
    Tired = -11,
    NoBodypart = -12,
    RclNotEnough = -14,
    GclNotEnough = -15,
    AccessDenied = -16,
}

impl ErrorCode {
    #[must_use]
    pub const fn as_i8(self) -> i8 {
        self as i8
    }

    #[must_use]
    pub const fn from_i8(code: i8) -> Option<Self> {
        Self::from_repr(code)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Color {
    Red = 1,
    Purple = 2,
    Blue = 3,
    Cyan = 4,
    Green = 5,
    Yellow = 6,
    Orange = 7,
    Brown = 8,
    Grey = 9,
    White = 10,
}

impl Color {
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Red),
            2 => Some(Self::Purple),
            3 => Some(Self::Blue),
            4 => Some(Self::Cyan),
            5 => Some(Self::Green),
            6 => Some(Self::Yellow),
            7 => Some(Self::Orange),
            8 => Some(Self::Brown),
            9 => Some(Self::Grey),
            10 => Some(Self::White),
            _ => None,
        }
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[repr(u8)]
pub enum BodyPartType {
    Move = 0,
    Work = 1,
    Carry = 2,
    Attack = 3,
    RangedAttack = 4,
    Tough = 5,
    Heal = 6,
    Claim = 7,
}

impl BodyPartType {
    pub const ALL: &'static [Self] = Self::VARIANTS;

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        if (v as usize) < Self::ALL.len() { Some(Self::ALL[v as usize]) } else { None }
    }

    #[must_use]
    pub const fn cost(self) -> u32 {
        match self {
            Self::Move | Self::Carry => 50,
            Self::Work => 100,
            Self::Attack => 80,
            Self::RangedAttack => 150,
            Self::Tough => 10,
            Self::Heal => 250,
            Self::Claim => 600,
        }
    }

    #[must_use]
    pub fn screeps_name(self) -> &'static str {
        self.into()
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    IntoStaticStr,
    EnumDiscriminants,
)]
#[strum_discriminants(name(ResourceDiscriminant))]
#[strum(serialize_all = "snake_case")]
pub enum ResourceType {
    #[serde(rename = "energy")]
    Energy,
    #[serde(rename = "power")]
    Power,
    #[serde(rename = "H")]
    #[strum(serialize = "H")]
    Hydrogen,
    #[serde(rename = "O")]
    #[strum(serialize = "O")]
    Oxygen,
    #[serde(rename = "U")]
    #[strum(serialize = "U")]
    Utrium,
    #[serde(rename = "K")]
    #[strum(serialize = "K")]
    Keanium,
    #[serde(rename = "L")]
    #[strum(serialize = "L")]
    Lemergium,
    #[serde(rename = "Z")]
    #[strum(serialize = "Z")]
    Zynthium,
    #[serde(rename = "X")]
    #[strum(serialize = "X")]
    Catalyst,
    #[serde(rename = "G")]
    #[strum(serialize = "G")]
    Ghodium,
    #[serde(rename = "OH")]
    #[strum(serialize = "OH")]
    Hydroxide,
    #[serde(rename = "ZK")]
    #[strum(serialize = "ZK")]
    ZynthiumKeanite,
    #[serde(rename = "UL")]
    #[strum(serialize = "UL")]
    UtriumLemergite,
    #[serde(rename = "UH")]
    #[strum(serialize = "UH")]
    UtriumHydride,
    #[serde(rename = "UO")]
    #[strum(serialize = "UO")]
    UtriumOxide,
    #[serde(rename = "KH")]
    #[strum(serialize = "KH")]
    KeaniumHydride,
    #[serde(rename = "KO")]
    #[strum(serialize = "KO")]
    KeaniumOxide,
    #[serde(rename = "LH")]
    #[strum(serialize = "LH")]
    LemergiumHydride,
    #[serde(rename = "LO")]
    #[strum(serialize = "LO")]
    LemergiumOxide,
    #[serde(rename = "ZH")]
    #[strum(serialize = "ZH")]
    ZynthiumHydride,
    #[serde(rename = "ZO")]
    #[strum(serialize = "ZO")]
    ZynthiumOxide,
    #[serde(rename = "GH")]
    #[strum(serialize = "GH")]
    GhodiumHydride,
    #[serde(rename = "GO")]
    #[strum(serialize = "GO")]
    GhodiumOxide,
    #[serde(rename = "UH2O")]
    #[strum(serialize = "UH2O")]
    UtriumAcid,
    #[serde(rename = "UHO2")]
    #[strum(serialize = "UHO2")]
    UtriumAlkalide,
    #[serde(rename = "KH2O")]
    #[strum(serialize = "KH2O")]
    KeaniumAcid,
    #[serde(rename = "KHO2")]
    #[strum(serialize = "KHO2")]
    KeaniumAlkalide,
    #[serde(rename = "LH2O")]
    #[strum(serialize = "LH2O")]
    LemergiumAcid,
    #[serde(rename = "LHO2")]
    #[strum(serialize = "LHO2")]
    LemergiumAlkalide,
    #[serde(rename = "ZH2O")]
    #[strum(serialize = "ZH2O")]
    ZynthiumAcid,
    #[serde(rename = "ZHO2")]
    #[strum(serialize = "ZHO2")]
    ZynthiumAlkalide,
    #[serde(rename = "GH2O")]
    #[strum(serialize = "GH2O")]
    GhodiumAcid,
    #[serde(rename = "GHO2")]
    #[strum(serialize = "GHO2")]
    GhodiumAlkalide,
    #[serde(rename = "XUH2O")]
    #[strum(serialize = "XUH2O")]
    CatalyzedUtriumAcid,
    #[serde(rename = "XUHO2")]
    #[strum(serialize = "XUHO2")]
    CatalyzedUtriumAlkalide,
    #[serde(rename = "XKH2O")]
    #[strum(serialize = "XKH2O")]
    CatalyzedKeaniumAcid,
    #[serde(rename = "XKHO2")]
    #[strum(serialize = "XKHO2")]
    CatalyzedKeaniumAlkalide,
    #[serde(rename = "XLH2O")]
    #[strum(serialize = "XLH2O")]
    CatalyzedLemergiumAcid,
    #[serde(rename = "XLHO2")]
    #[strum(serialize = "XLHO2")]
    CatalyzedLemergiumAlkalide,
    #[serde(rename = "XZH2O")]
    #[strum(serialize = "XZH2O")]
    CatalyzedZynthiumAcid,
    #[serde(rename = "XZHO2")]
    #[strum(serialize = "XZHO2")]
    CatalyzedZynthiumAlkalide,
    #[serde(rename = "XGH2O")]
    #[strum(serialize = "XGH2O")]
    CatalyzedGhodiumAcid,
    #[serde(rename = "XGHO2")]
    #[strum(serialize = "XGHO2")]
    CatalyzedGhodiumAlkalide,
    #[serde(rename = "ops")]
    Ops,
    #[serde(rename = "silicon")]
    Silicon,
    #[serde(rename = "metal")]
    Metal,
    #[serde(rename = "biomass")]
    Biomass,
    #[serde(rename = "mist")]
    Mist,
    #[serde(rename = "utrium_bar")]
    UtriumBar,
    #[serde(rename = "lemergium_bar")]
    LemergiumBar,
    #[serde(rename = "zynthium_bar")]
    ZynthiumBar,
    #[serde(rename = "keanium_bar")]
    KeaniumBar,
    #[serde(rename = "ghodium_melt")]
    GhodiumMelt,
    #[serde(rename = "oxidant")]
    Oxidant,
    #[serde(rename = "reductant")]
    Reductant,
    #[serde(rename = "purifier")]
    Purifier,
    #[serde(rename = "battery")]
    Battery,
    #[serde(rename = "composite")]
    Composite,
    #[serde(rename = "crystal")]
    Crystal,
    #[serde(rename = "liquid")]
    Liquid,
    #[serde(rename = "wire")]
    Wire,
    #[serde(rename = "switch")]
    Switch,
    #[serde(rename = "transistor")]
    Transistor,
    #[serde(rename = "microchip")]
    Microchip,
    #[serde(rename = "circuit")]
    Circuit,
    #[serde(rename = "device")]
    Device,
    #[serde(rename = "cell")]
    Cell,
    #[serde(rename = "phlegm")]
    Phlegm,
    #[serde(rename = "tissue")]
    Tissue,
    #[serde(rename = "muscle")]
    Muscle,
    #[serde(rename = "organoid")]
    Organoid,
    #[serde(rename = "organism")]
    Organism,
    #[serde(rename = "alloy")]
    Alloy,
    #[serde(rename = "tube")]
    Tube,
    #[serde(rename = "fixtures")]
    Fixtures,
    #[serde(rename = "frame")]
    Frame,
    #[serde(rename = "hydraulics")]
    Hydraulics,
    #[serde(rename = "machine")]
    Machine,
    #[serde(rename = "condensate")]
    Condensate,
    #[serde(rename = "concentrate")]
    Concentrate,
    #[serde(rename = "extract")]
    Extract,
    #[serde(rename = "spirit")]
    Spirit,
    #[serde(rename = "emanation")]
    Emanation,
    #[serde(rename = "essence")]
    Essence,
    #[serde(rename = "token")]
    #[strum(serialize = "token")]
    SubscriptionToken,
    #[serde(rename = "cpuUnlock")]
    #[strum(serialize = "cpuUnlock")]
    CpuUnlock,
    #[serde(rename = "pixel")]
    Pixel,
    #[serde(rename = "accessKey")]
    #[strum(serialize = "accessKey")]
    AccessKey,
    /// Escape hatch for Season / RuleMod custom resources.
    #[strum(to_string = "custom_{0}")]
    Custom(u16),
}

/// By hand, as the derive cannot read the number of a `Custom`.
impl std::str::FromStr for ResourceType {
    type Err = strum::ParseError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let custom = || {
            let id = name.strip_prefix("custom_")?.parse().ok()?;
            Some(Self::Custom(id)).filter(|r| r.to_string() == name)
        };
        let mut known = RESOURCES_ALL.iter().chain(&ACCOUNT_RESOURCES);
        known
            .find(|r| r.screeps_name() == Some(name))
            .copied()
            .or_else(custom)
            .ok_or(strum::ParseError::VariantNotFound)
    }
}

impl TryFrom<&str> for ResourceType {
    type Error = strum::ParseError;

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        name.parse()
    }
}

/// Official `@screeps/common` `RESOURCES_ALL` order.
pub const RESOURCES_ALL: [ResourceType; 84] = [
    ResourceType::Energy,
    ResourceType::Power,
    ResourceType::Hydrogen,
    ResourceType::Oxygen,
    ResourceType::Utrium,
    ResourceType::Keanium,
    ResourceType::Lemergium,
    ResourceType::Zynthium,
    ResourceType::Catalyst,
    ResourceType::Ghodium,
    ResourceType::Hydroxide,
    ResourceType::ZynthiumKeanite,
    ResourceType::UtriumLemergite,
    ResourceType::UtriumHydride,
    ResourceType::UtriumOxide,
    ResourceType::KeaniumHydride,
    ResourceType::KeaniumOxide,
    ResourceType::LemergiumHydride,
    ResourceType::LemergiumOxide,
    ResourceType::ZynthiumHydride,
    ResourceType::ZynthiumOxide,
    ResourceType::GhodiumHydride,
    ResourceType::GhodiumOxide,
    ResourceType::UtriumAcid,
    ResourceType::UtriumAlkalide,
    ResourceType::KeaniumAcid,
    ResourceType::KeaniumAlkalide,
    ResourceType::LemergiumAcid,
    ResourceType::LemergiumAlkalide,
    ResourceType::ZynthiumAcid,
    ResourceType::ZynthiumAlkalide,
    ResourceType::GhodiumAcid,
    ResourceType::GhodiumAlkalide,
    ResourceType::CatalyzedUtriumAcid,
    ResourceType::CatalyzedUtriumAlkalide,
    ResourceType::CatalyzedKeaniumAcid,
    ResourceType::CatalyzedKeaniumAlkalide,
    ResourceType::CatalyzedLemergiumAcid,
    ResourceType::CatalyzedLemergiumAlkalide,
    ResourceType::CatalyzedZynthiumAcid,
    ResourceType::CatalyzedZynthiumAlkalide,
    ResourceType::CatalyzedGhodiumAcid,
    ResourceType::CatalyzedGhodiumAlkalide,
    ResourceType::Ops,
    ResourceType::Silicon,
    ResourceType::Metal,
    ResourceType::Biomass,
    ResourceType::Mist,
    ResourceType::UtriumBar,
    ResourceType::LemergiumBar,
    ResourceType::ZynthiumBar,
    ResourceType::KeaniumBar,
    ResourceType::GhodiumMelt,
    ResourceType::Oxidant,
    ResourceType::Reductant,
    ResourceType::Purifier,
    ResourceType::Battery,
    ResourceType::Composite,
    ResourceType::Crystal,
    ResourceType::Liquid,
    ResourceType::Wire,
    ResourceType::Switch,
    ResourceType::Transistor,
    ResourceType::Microchip,
    ResourceType::Circuit,
    ResourceType::Device,
    ResourceType::Cell,
    ResourceType::Phlegm,
    ResourceType::Tissue,
    ResourceType::Muscle,
    ResourceType::Organoid,
    ResourceType::Organism,
    ResourceType::Alloy,
    ResourceType::Tube,
    ResourceType::Fixtures,
    ResourceType::Frame,
    ResourceType::Hydraulics,
    ResourceType::Machine,
    ResourceType::Condensate,
    ResourceType::Concentrate,
    ResourceType::Extract,
    ResourceType::Spirit,
    ResourceType::Emanation,
    ResourceType::Essence,
];

pub const ACCOUNT_RESOURCES: [ResourceType; 4] = [
    ResourceType::SubscriptionToken,
    ResourceType::CpuUnlock,
    ResourceType::Pixel,
    ResourceType::AccessKey,
];

impl ResourceType {
    /// Total dense slots returned by [`Self::index`] (`0..84` standard, `84..88` account, `88` custom).
    pub const COUNT: usize = RESOURCES_ALL.len() + ACCOUNT_RESOURCES.len() + 1;
    /// Wire tag of `Custom`; a `u16` custom id follows it.
    pub const WIRE_CUSTOM_TAG: u8 = 255;

    /// O(1) dense index matching `RESOURCES_ALL` (`0..84`), `ACCOUNT_RESOURCES` (`84..88`), and `Custom` (`88`).
    #[must_use]
    pub fn index(self) -> usize {
        ResourceDiscriminant::from(self) as usize
    }

    /// Returns `(tag, custom_id)`: `0..84` = `RESOURCES_ALL`, `84..88` = account resources.
    #[must_use]
    pub fn to_wire(self) -> (u8, u16) {
        match self {
            Self::Custom(id) => (Self::WIRE_CUSTOM_TAG, id),
            other => (other.index() as u8, 0),
        }
    }

    #[must_use]
    pub const fn from_wire(tag: u8, custom_id: u16) -> Option<Self> {
        let idx = tag as usize;
        if idx < RESOURCES_ALL.len() {
            return Some(RESOURCES_ALL[idx]);
        }
        let acc = idx - RESOURCES_ALL.len();
        if acc < ACCOUNT_RESOURCES.len() {
            return Some(ACCOUNT_RESOURCES[acc]);
        }
        if tag == Self::WIRE_CUSTOM_TAG { Some(Self::Custom(custom_id)) } else { None }
    }

    #[must_use]
    pub fn screeps_name(self) -> Option<&'static str> {
        (!matches!(self, Self::Custom(_))).then(|| self.into())
    }

    #[must_use]
    pub fn reaction_components(self) -> Option<[Self; 2]> {
        crate::boosts::reaction_components(self)
    }

    #[must_use]
    pub const fn reaction_time(self) -> Option<u32> {
        crate::boosts::reaction_time(self)
    }

    #[must_use]
    pub fn commodity_recipe(self) -> Option<&'static crate::commodities::CommodityRecipe> {
        crate::commodities::commodity_recipe(self)
    }

    #[must_use]
    pub const fn is_boost(self) -> bool {
        crate::boosts::is_boost(self)
    }
}

/// JS `FIND_*` query constants (`@screeps/common`).
pub const FIND_CONSTANTS: [(&str, u8); 28] = [
    ("FIND_EXIT_TOP", 1),
    ("FIND_EXIT_RIGHT", 3),
    ("FIND_EXIT_BOTTOM", 5),
    ("FIND_EXIT_LEFT", 7),
    ("FIND_EXIT", 10),
    ("FIND_CREEPS", 101),
    ("FIND_MY_CREEPS", 102),
    ("FIND_HOSTILE_CREEPS", 103),
    ("FIND_SOURCES_ACTIVE", 104),
    ("FIND_SOURCES", 105),
    ("FIND_DROPPED_RESOURCES", 106),
    ("FIND_STRUCTURES", 107),
    ("FIND_MY_STRUCTURES", 108),
    ("FIND_HOSTILE_STRUCTURES", 109),
    ("FIND_FLAGS", 110),
    ("FIND_CONSTRUCTION_SITES", 111),
    ("FIND_MY_SPAWNS", 112),
    ("FIND_HOSTILE_SPAWNS", 113),
    ("FIND_MY_CONSTRUCTION_SITES", 114),
    ("FIND_HOSTILE_CONSTRUCTION_SITES", 115),
    ("FIND_MINERALS", 116),
    ("FIND_NUKES", 117),
    ("FIND_TOMBSTONES", 118),
    ("FIND_POWER_CREEPS", 119),
    ("FIND_MY_POWER_CREEPS", 120),
    ("FIND_HOSTILE_POWER_CREEPS", 121),
    ("FIND_DEPOSITS", 122),
    ("FIND_RUINS", 123),
];

/// JS `LOOK_*` constants (`@screeps/common`).
pub const LOOK_CONSTANTS: [(&str, &str); 14] = [
    ("LOOK_CREEPS", "creep"),
    ("LOOK_ENERGY", "energy"),
    ("LOOK_RESOURCES", "resource"),
    ("LOOK_SOURCES", "source"),
    ("LOOK_MINERALS", "mineral"),
    ("LOOK_DEPOSITS", "deposit"),
    ("LOOK_STRUCTURES", "structure"),
    ("LOOK_FLAGS", "flag"),
    ("LOOK_CONSTRUCTION_SITES", "constructionSite"),
    ("LOOK_NUKES", "nuke"),
    ("LOOK_TERRAIN", "terrain"),
    ("LOOK_TOMBSTONES", "tombstone"),
    ("LOOK_POWER_CREEPS", "powerCreep"),
    ("LOOK_RUINS", "ruin"),
];

pub const INTERSHARD_RESOURCES: [ResourceType; 4] = [
    ResourceType::SubscriptionToken,
    ResourceType::CpuUnlock,
    ResourceType::Pixel,
    ResourceType::AccessKey,
];

impl ResourceType {
    #[must_use]
    pub const fn is_intershard(self) -> bool {
        matches!(self, Self::SubscriptionToken | Self::CpuUnlock | Self::Pixel | Self::AccessKey)
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase")]
#[repr(u8)]
pub enum StructureType {
    Spawn = 0,
    Extension = 1,
    Road = 2,
    ConstructedWall = 3,
    Rampart = 4,
    KeeperLair = 5,
    Portal = 6,
    Controller = 7,
    Link = 8,
    Storage = 9,
    Tower = 10,
    Observer = 11,
    PowerBank = 12,
    PowerSpawn = 13,
    Extractor = 14,
    Lab = 15,
    Terminal = 16,
    Container = 17,
    Nuker = 18,
    Factory = 19,
    InvaderCore = 20,
    TerminalNode = 21,
}

impl StructureType {
    pub const ALL: &'static [Self] = Self::VARIANTS;

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        if (v as usize) < Self::ALL.len() { Some(Self::ALL[v as usize]) } else { None }
    }

    #[must_use]
    pub const fn is_constructible(self) -> bool {
        self.construction_cost() > 0
    }

    #[must_use]
    pub const fn construction_cost(self) -> u32 {
        match self {
            Self::Spawn => 15_000,
            Self::Extension => 3000,
            Self::Road => 300,
            Self::ConstructedWall => 1,
            Self::Rampart => 1,
            Self::Link => 5000,
            Self::Storage => 30_000,
            Self::Tower => 5000,
            Self::Observer => 8000,
            Self::PowerSpawn => 100_000,
            Self::Extractor => 5000,
            Self::Lab => 50_000,
            Self::Terminal => 100_000,
            Self::Container => 5000,
            Self::Nuker => 100_000,
            Self::Factory => 100_000,
            Self::KeeperLair
            | Self::Portal
            | Self::Controller
            | Self::PowerBank
            | Self::InvaderCore
            | Self::TerminalNode => 0,
        }
    }

    #[must_use]
    pub const fn is_obstacle(self) -> bool {
        !matches!(
            self,
            Self::Road
                | Self::Container
                | Self::Portal
                | Self::Rampart
                | Self::KeeperLair
                | Self::Extractor
                | Self::TerminalNode
        )
    }

    #[must_use]
    pub const fn is_always_walkable(self) -> bool {
        !self.is_obstacle() && !matches!(self, Self::Rampart)
    }

    #[must_use]
    pub const fn is_attackable(self) -> bool {
        !matches!(self, Self::Controller | Self::KeeperLair | Self::Portal)
    }

    #[must_use]
    pub fn screeps_name(self) -> &'static str {
        self.into()
    }
}

#[must_use]
pub fn body_cost(body: &[BodyPartType]) -> u32 {
    body.iter().map(|p| p.cost()).sum()
}

#[must_use]
pub const fn creep_spawn_time(body_len: usize) -> u32 {
    (body_len as u32) * CREEP_SPAWN_TIME
}

#[must_use]
pub fn creep_life_time(body: &[BodyPartType]) -> u32 {
    if body.contains(&BodyPartType::Claim) { CREEP_CLAIM_LIFE_TIME } else { CREEP_LIFE_TIME }
}

#[must_use]
pub const fn ranged_mass_attack_power(distance: u8) -> u32 {
    match distance {
        0 | 1 => 10,
        2 => 4,
        3 => 1,
        _ => 0,
    }
}

#[must_use]
pub const fn tombstone_decay_time(body_len: usize) -> u32 {
    (body_len as u32) * TOMBSTONE_DECAY_PER_PART
}

#[must_use]
pub fn tower_effectiveness(base_power: u32, range: u8) -> u32 {
    let mut amount = f64::from(base_power);
    if range > TOWER_OPTIMAL_RANGE {
        let clamped = range.min(TOWER_FALLOFF_RANGE);
        let span = f64::from(TOWER_FALLOFF_RANGE - TOWER_OPTIMAL_RANGE);
        let delta = f64::from(clamped - TOWER_OPTIMAL_RANGE);
        amount -= amount * TOWER_FALLOFF * delta / span;
    }
    amount.floor() as u32
}

#[must_use]
pub fn renew_creep_effect(body_len: usize) -> u32 {
    // Official divides by the body's length: an empty body renews by `Infinity`, always too much.
    if body_len == 0 {
        return u32::MAX;
    }
    (SPAWN_RENEW_RATIO * f64::from(CREEP_LIFE_TIME)
        / f64::from(CREEP_SPAWN_TIME)
        / (body_len as f64))
        .floor() as u32
}

#[must_use]
pub fn renew_creep_cost(body: &[BodyPartType]) -> u32 {
    if body.is_empty() {
        return 0;
    }
    (SPAWN_RENEW_RATIO * f64::from(body_cost(body))
        / f64::from(CREEP_SPAWN_TIME)
        / (body.len() as f64))
        .ceil() as u32
}

#[must_use]
pub fn terminal_energy_cost(amount: u32, range: u32) -> u32 {
    (f64::from(amount) * (1.0 - (-f64::from(range) / 30.0).exp())).ceil() as u32
}

#[must_use]
pub fn gcl_level(gcl: u64) -> u32 {
    ((gcl as f64) / f64::from(GCL_MULTIPLY)).powf(1.0 / GCL_POW).floor() as u32 + 1
}

#[must_use]
pub fn needed_gcl(level: u32) -> u64 {
    if level <= 1 {
        return 0;
    }
    (f64::from(GCL_MULTIPLY) * f64::from(level - 1).powf(GCL_POW)).ceil() as u64
}

pub fn validate_raw_memory(bytes: &[u8]) -> Result<(), ErrorCode> {
    // UTF-16 never counts more than the bytes of UTF-8, and counting takes long.
    if bytes.len() <= RAW_MEMORY_MAX_BYTES {
        return Ok(());
    }
    let len = std::str::from_utf8(bytes).map_or(bytes.len(), |s| s.encode_utf16().count());
    if len > RAW_MEMORY_MAX_BYTES { Err(ErrorCode::InvalidArgs) } else { Ok(()) }
}

/// `occupied` is this tick's loaded active segments plus queued writes: official
/// `RawMemory.segments` starts pre-filled with the former, so both count toward the limit.
pub fn validate_segment_write(
    id: u8,
    data: &str,
    occupied: impl IntoIterator<Item = u8>,
) -> Result<(), ErrorCode> {
    if usize::from(id) >= MEMORY_SEGMENT_COUNT
        || data.encode_utf16().count() > MEMORY_SEGMENT_MAX_LENGTH
    {
        return Err(ErrorCode::InvalidArgs);
    }
    let occupied: std::collections::BTreeSet<u8> = occupied.into_iter().collect();
    if !occupied.contains(&id) && occupied.len() >= MEMORY_SEGMENTS_PER_TICK {
        return Err(ErrorCode::Full);
    }
    Ok(())
}

/// Official `console.addVisual` caps in UTF-16 units: 500 KB per room, 1000 KB for the map.
pub const ROOM_VISUAL_MAX_LENGTH: usize = 500 * 1024;
pub const MAP_VISUAL_MAX_LENGTH: usize = 1000 * 1024;

/// Appends one NDJSON visual chunk; over `max_len` it is refused (official throws).
pub fn append_visual(target: &mut String, data: &str, max_len: usize) -> Result<(), ErrorCode> {
    if data.is_empty() {
        return Ok(());
    }
    let sep = usize::from(!target.is_empty() && !target.ends_with('\n'));
    if target.len() + sep + data.len() > max_len
        && target.encode_utf16().count() + sep + data.encode_utf16().count() > max_len
    {
        return Err(ErrorCode::Full);
    }
    if sep == 1 {
        target.push('\n');
    }
    target.push_str(data);
    Ok(())
}

pub fn validate_active_segments(ids: &[u8]) -> Result<(), ErrorCode> {
    if ids.len() > MEMORY_SEGMENTS_PER_TICK {
        return Err(ErrorCode::InvalidArgs);
    }
    validate_segment_ids(ids)
}

pub fn validate_segment_ids(ids: &[u8]) -> Result<(), ErrorCode> {
    if ids.len() > MEMORY_SEGMENT_COUNT
        || ids.iter().any(|&id| usize::from(id) >= MEMORY_SEGMENT_COUNT)
    {
        Err(ErrorCode::InvalidArgs)
    } else {
        Ok(())
    }
}

/// A name no account can have is not worth keeping for the ticks to come.
pub const fn validate_foreign_segment(username: &str, id: Option<u8>) -> Result<(), ErrorCode> {
    if username.len() > 100 { Err(ErrorCode::InvalidArgs) } else { validate_segment_id(id) }
}

pub const fn validate_segment_id(id: Option<u8>) -> Result<(), ErrorCode> {
    match id {
        Some(i) if (i as usize) >= MEMORY_SEGMENT_COUNT => Err(ErrorCode::InvalidArgs),
        _ => Ok(()),
    }
}

/// Official `utils.calcRoomsDistance` / `Game.cpu.tickLimit` helpers live above.
#[must_use]
pub fn market_fee_milli(price_milli: u64, amount: u32) -> u64 {
    ((price_milli.saturating_mul(u64::from(amount)) as f64) * MARKET_FEE).ceil() as u64
}

#[must_use]
pub const fn controller_structures(structure_type: StructureType, rcl: u8) -> u16 {
    let lvl = if rcl > 8 { 8 } else { rcl } as usize;
    match structure_type {
        StructureType::Spawn => [0, 1, 1, 1, 1, 1, 1, 2, 3][lvl],
        StructureType::Extension => [0, 0, 5, 10, 20, 30, 40, 50, 60][lvl],
        StructureType::Tower => [0, 0, 0, 1, 1, 2, 2, 3, 6][lvl],
        StructureType::Link => [0, 0, 0, 0, 0, 2, 3, 4, 6][lvl],
        StructureType::Storage => [0, 0, 0, 0, 1, 1, 1, 1, 1][lvl],
        StructureType::Observer => [0, 0, 0, 0, 0, 0, 0, 0, 1][lvl],
        StructureType::PowerSpawn => [0, 0, 0, 0, 0, 0, 0, 0, 1][lvl],
        StructureType::Extractor => [0, 0, 0, 0, 0, 0, 1, 1, 1][lvl],
        StructureType::Lab => [0, 0, 0, 0, 0, 0, 3, 6, 10][lvl],
        StructureType::Terminal => [0, 0, 0, 0, 0, 0, 1, 1, 1][lvl],
        StructureType::Nuker => [0, 0, 0, 0, 0, 0, 0, 0, 1][lvl],
        StructureType::Factory => [0, 0, 0, 0, 0, 0, 0, 1, 1][lvl],
        StructureType::Container => 5,
        StructureType::Road => 2500,
        StructureType::ConstructedWall | StructureType::Rampart => {
            if lvl >= 2 {
                2500
            } else {
                0
            }
        }
        StructureType::KeeperLair
        | StructureType::Portal
        | StructureType::Controller
        | StructureType::PowerBank
        | StructureType::InvaderCore
        | StructureType::TerminalNode => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_structure_and_part_names_round_trip_and_match_wire_index() {
        for (i, &r) in RESOURCES_ALL.iter().chain(&ACCOUNT_RESOURCES).enumerate() {
            assert_eq!(r.index(), i);
            assert_eq!(r.to_wire(), (i as u8, 0));
            assert_eq!(ResourceType::from_wire(i as u8, 0), Some(r));
            let name = r.screeps_name().expect("standard resource has name");
            assert_eq!(r.to_string(), name);
            assert_eq!(name.parse::<ResourceType>(), Ok(r));
        }
        assert_eq!(ResourceType::Custom(7).index(), 88);
        assert_eq!(ResourceType::Custom(7).to_wire(), (255, 7));
        assert_eq!(ResourceType::Custom(7).to_string(), "custom_7");
        assert_eq!("custom_7".parse(), Ok(ResourceType::Custom(7)));
        assert!("custom_007".parse::<ResourceType>().is_err());
        assert!("custom_70000".parse::<ResourceType>().is_err());
        for &s in StructureType::ALL {
            assert_eq!(s.to_string().parse::<StructureType>(), Ok(s));
        }
        for &p in BodyPartType::ALL {
            assert_eq!(p.to_string().parse::<BodyPartType>(), Ok(p));
        }
    }
}
