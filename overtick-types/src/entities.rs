use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    constants::{BODYPART_HITS, BodyPartType, CARRY_CAPACITY, Color, ResourceType, StructureType},
    coords::{Direction, Pos, RoomName},
    ids::{ObjId, UserId},
    store::Store,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyPart {
    pub kind: BodyPartType,
    pub hits: u8,
    pub boost: Option<ResourceType>,
}

impl BodyPart {
    #[must_use]
    pub const fn fresh(kind: BodyPartType) -> Self {
        Self { kind, hits: BODYPART_HITS, boost: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Say {
    pub message: SmolStr,
    pub is_public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creep {
    pub id: ObjId,
    pub name: SmolStr,
    pub owner: UserId,
    pub pos: Pos,
    pub body: Vec<BodyPart>,
    pub hits: u32,
    pub hits_max: u32,
    pub fatigue: u32,
    pub age_time: Option<u32>,
    pub spawning: bool,
    pub store: Store,
    pub say: Option<Say>,
    /// Stronghold `InvaderCore` ID for Invader defenders spawned by a Stronghold.
    #[serde(default)]
    pub stronghold_id: Option<ObjId>,
    /// Official `userSummoned`: the player who summoned this test Invader.
    #[serde(default)]
    pub user_summoned: Option<UserId>,
}

impl Creep {
    #[must_use]
    pub fn new(
        id: ObjId,
        name: impl Into<SmolStr>,
        owner: UserId,
        pos: Pos,
        parts: &[BodyPartType],
    ) -> Self {
        let body: Vec<BodyPart> = parts.iter().copied().map(BodyPart::fresh).collect();
        let hits_max = (body.len() as u32) * u32::from(BODYPART_HITS);
        let carry_cap =
            (parts.iter().filter(|&&p| p == BodyPartType::Carry).count() as u32) * CARRY_CAPACITY;
        Self {
            id,
            name: name.into(),
            owner,
            pos,
            body,
            hits: hits_max,
            hits_max,
            fatigue: 0,
            age_time: None,
            spawning: false,
            store: Store::with_general_capacity(carry_cap),
            say: None,
            stronghold_id: None,
            user_summoned: None,
        }
    }

    #[must_use]
    pub fn ticks_to_live(&self, now: u32) -> Option<u32> {
        self.age_time.map(|t| t.saturating_sub(now))
    }

    #[must_use]
    pub fn active_parts(&self, kind: BodyPartType) -> u32 {
        self.body.iter().filter(|p| p.kind == kind && p.hits > 0).count() as u32
    }

    /// Official `utils.calcBodyEffectiveness`: separates base sum from boost bonus
    /// to avoid IEEE-754 accumulation drift (e.g. `25 * 1.8` on `GH2O` `UpgradeController`).
    #[must_use]
    pub fn part_effectiveness(
        &self,
        kind: BodyPartType,
        action: crate::boosts::BoostAction,
        base_power: u32,
        without_old_hits: bool,
    ) -> u32 {
        let mut base = 0u32;
        let mut bonus = 0.0_f64;
        for part in &self.body {
            if part.kind != kind || part.hits == 0 {
                continue;
            }
            let _ = without_old_hits;
            base = base.saturating_add(base_power);
            let mult = crate::boosts::boost_multiplier(kind, part.boost, action);
            if mult > 1.0 {
                bonus += (mult - 1.0) * f64::from(base_power);
            }
        }
        (f64::from(base) + bonus).floor() as u32
    }

    #[must_use]
    pub fn carry_capacity(&self) -> u32 {
        self.part_effectiveness(
            BodyPartType::Carry,
            crate::boosts::BoostAction::Capacity,
            CARRY_CAPACITY,
            true,
        )
    }

    /// Official `calcResourcesWeight` (back-to-front over live `CARRY` parts)
    /// plus all non-`MOVE`, non-`CARRY` parts (including damaged ones).
    #[must_use]
    pub fn movement_weight(&self) -> u32 {
        let body_weight = self
            .body
            .iter()
            .filter(|p| !matches!(p.kind, BodyPartType::Move | BodyPartType::Carry))
            .count() as u32;
        let mut remaining = self.store.used();
        let mut carry_weight = 0u32;
        for part in self.body.iter().rev() {
            if remaining == 0 {
                break;
            }
            if part.kind != BodyPartType::Carry || part.hits == 0 {
                continue;
            }
            let cap = (f64::from(CARRY_CAPACITY)
                * crate::boosts::boost_multiplier(
                    BodyPartType::Carry,
                    part.boost,
                    crate::boosts::BoostAction::Capacity,
                )) as u32;
            remaining = remaining.saturating_sub(cap);
            carry_weight += 1;
        }
        body_weight + carry_weight
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawningCreep {
    pub name: SmolStr,
    pub need_time: u32,
    pub spawn_time: u32,
    pub directions: SmallVec<[Direction; 8]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub user: UserId,
    pub end_time: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerSign {
    pub user: UserId,
    pub text: SmolStr,
    pub time: u32,
    #[serde(default)]
    pub datetime_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructureData {
    Spawn {
        name: SmolStr,
        spawning: Option<SpawningCreep>,
    },
    Extension,
    Road {
        next_decay_time: u32,
    },
    ConstructedWall {
        #[serde(default)]
        decay_time: Option<u32>,
        #[serde(default)]
        newbie_wall: bool,
    },
    Rampart {
        is_public: bool,
        next_decay_time: u32,
    },
    Controller {
        level: u8,
        progress: u32,
        downgrade_time: Option<u32>,
        safe_mode: Option<u32>,
        safe_mode_available: u16,
        safe_mode_cooldown: Option<u32>,
        upgrade_blocked: Option<u32>,
        reservation: Option<Reservation>,
        sign: Option<ControllerSign>,
    },
    Tower,
    Link {
        cooldown: u16,
    },
    Storage,
    Container {
        next_decay_time: u32,
    },
    Lab {
        cooldown_time: u32,
    },
    Terminal {
        cooldown_time: u32,
    },
    Observer,
    Extractor {
        cooldown: u16,
    },
    PowerSpawn,
    Nuker {
        cooldown_time: u32,
    },
    Factory {
        level: u8,
        cooldown_time: u32,
    },
    KeeperLair {
        next_spawn_time: Option<u32>,
    },
    InvaderCore {
        level: u8,
        deploy_time: Option<u32>,
        #[serde(default)]
        template_name: Option<SmolStr>,
        #[serde(default)]
        deposit_type: Option<ResourceType>,
        #[serde(default)]
        spawning: Option<SpawningCreep>,
        /// Official `strongholdId`, shared by a stronghold core and its satellite cores.
        #[serde(default)]
        stronghold_id: Option<ObjId>,
        #[serde(default)]
        next_expand_time: Option<u32>,
    },
    PowerBank {
        decay_time: u32,
    },
    Portal {
        destination_room: RoomName,
        destination_pos: Pos,
        decay_time: Option<u32>,
        #[serde(default)]
        unstable_time: Option<u32>,
    },
    TerminalNode {
        active: bool,
    },
}

impl StructureData {
    #[must_use]
    pub const fn wall() -> Self {
        Self::ConstructedWall { decay_time: None, newbie_wall: false }
    }

    #[must_use]
    pub const fn structure_type(&self) -> StructureType {
        match self {
            Self::Spawn { .. } => StructureType::Spawn,
            Self::Extension => StructureType::Extension,
            Self::Road { .. } => StructureType::Road,
            Self::ConstructedWall { .. } => StructureType::ConstructedWall,
            Self::Rampart { .. } => StructureType::Rampart,
            Self::Controller { .. } => StructureType::Controller,
            Self::Tower => StructureType::Tower,
            Self::Link { .. } => StructureType::Link,
            Self::Storage => StructureType::Storage,
            Self::Container { .. } => StructureType::Container,
            Self::Lab { .. } => StructureType::Lab,
            Self::Terminal { .. } => StructureType::Terminal,
            Self::Observer => StructureType::Observer,
            Self::Extractor { .. } => StructureType::Extractor,
            Self::PowerSpawn => StructureType::PowerSpawn,
            Self::Nuker { .. } => StructureType::Nuker,
            Self::Factory { .. } => StructureType::Factory,
            Self::KeeperLair { .. } => StructureType::KeeperLair,
            Self::InvaderCore { .. } => StructureType::InvaderCore,
            Self::PowerBank { .. } => StructureType::PowerBank,
            Self::Portal { .. } => StructureType::Portal,
            Self::TerminalNode { .. } => StructureType::TerminalNode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Structure {
    pub id: ObjId,
    pub pos: Pos,
    pub owner: Option<UserId>,
    pub hits: u32,
    pub hits_max: u32,
    pub store: Store,
    pub off: bool,
    pub data: StructureData,
}

impl Structure {
    /// Only the map has these without an owner, and they have no hits there.
    #[must_use]
    pub const fn is_neutral_fixture(&self) -> bool {
        self.owner.is_none()
            && matches!(self.data, StructureData::Terminal { .. } | StructureData::Extractor { .. })
    }

    #[must_use]
    pub const fn structure_type(&self) -> StructureType {
        self.data.structure_type()
    }

    #[must_use]
    pub const fn is_walkable_for(&self, user: UserId) -> bool {
        if self.structure_type().is_always_walkable() {
            return true;
        }
        match self.data {
            StructureData::Rampart { is_public, .. } => {
                is_public || matches!(self.owner, Some(owner) if owner.0 == user.0)
            }
            _ => false,
        }
    }

    #[must_use]
    pub const fn is_public_rampart(&self) -> bool {
        matches!(self.data, StructureData::Rampart { is_public: true, .. })
    }

    #[must_use]
    pub const fn cooldown_left(&self, now: u32) -> u32 {
        match self.data {
            StructureData::Link { cooldown } | StructureData::Extractor { cooldown } => {
                cooldown as u32
            }
            StructureData::Lab { cooldown_time }
            | StructureData::Terminal { cooldown_time }
            | StructureData::Nuker { cooldown_time }
            | StructureData::Factory { cooldown_time, .. } => cooldown_time.saturating_sub(now),
            _ => 0,
        }
    }

    #[must_use]
    /// Officially unclamped: an overdue decay timer reads negative.
    pub const fn ticks_to_decay(&self, now: u32) -> Option<i64> {
        match self.data {
            StructureData::Road { next_decay_time: t }
            | StructureData::Rampart { next_decay_time: t, .. }
            | StructureData::Container { next_decay_time: t }
            | StructureData::PowerBank { decay_time: t }
            | StructureData::ConstructedWall { decay_time: Some(t), .. }
            | StructureData::Portal { decay_time: Some(t), .. } => Some(t as i64 - now as i64),
            _ => None,
        }
    }

    #[must_use]
    pub fn ticks_to_spawn(&self, now: u32) -> Option<u32> {
        match &self.data {
            StructureData::KeeperLair { next_spawn_time: Some(t) } => Some(t.saturating_sub(now)),
            StructureData::Spawn { spawning: Some(s), .. } => {
                Some(s.spawn_time.saturating_sub(now))
            }
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub id: ObjId,
    pub pos: Pos,
    pub energy: u32,
    pub energy_capacity: u32,
    pub next_regeneration_time: Option<u32>,
    #[serde(default)]
    pub invader_harvested: u32,
}

impl Source {
    #[must_use]
    pub fn ticks_to_regeneration(&self, now: u32) -> u32 {
        self.next_regeneration_time.map_or(0, |t| t.saturating_sub(now))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mineral {
    pub id: ObjId,
    pub pos: Pos,
    pub mineral_type: ResourceType,
    pub amount: u32,
    pub density: u8,
    pub next_regeneration_time: Option<u32>,
}

impl Mineral {
    #[must_use]
    pub fn ticks_to_regeneration(&self, now: u32) -> u32 {
        self.next_regeneration_time.map_or(0, |t| t.saturating_sub(now))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deposit {
    pub id: ObjId,
    pub pos: Pos,
    pub deposit_type: ResourceType,
    pub harvested: u32,
    pub cooldown_time: u32,
    pub decay_time: u32,
}

impl Deposit {
    #[must_use]
    pub const fn cooldown_left(&self, now: u32) -> u32 {
        self.cooldown_time.saturating_sub(now)
    }

    #[must_use]
    pub fn last_cooldown(&self) -> u32 {
        crate::constants::deposit_cooldown(self.harvested)
    }

    #[must_use]
    pub const fn ticks_to_decay(&self, now: u32) -> i64 {
        self.decay_time as i64 - now as i64
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedResource {
    pub id: ObjId,
    pub pos: Pos,
    pub resource_type: ResourceType,
    pub amount: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerCreepTombstone {
    pub class: crate::power::PowerClass,
    pub level: u8,
    pub powers: std::collections::BTreeMap<crate::power::PowerId, crate::power::PowerState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub id: ObjId,
    pub pos: Pos,
    pub creep_id: ObjId,
    pub creep_name: SmolStr,
    pub creep_owner: UserId,
    pub creep_body: Vec<BodyPartType>,
    /// `None` for a creep killed before it was born: official writes `NaN` there. Negative for
    /// a creep renewed the tick it was born, whose official `ageTime` restarts from 0.
    #[serde(default)]
    pub creep_ticks_to_live: Option<i32>,
    #[serde(default)]
    pub creep_saying: Option<SmolStr>,
    #[serde(default)]
    pub power_creep: Option<PowerCreepTombstone>,
    pub death_time: u32,
    pub decay_time: u32,
    pub store: Store,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ruin {
    pub id: ObjId,
    pub pos: Pos,
    pub structure_id: ObjId,
    pub structure_type: StructureType,
    pub structure_owner: Option<UserId>,
    #[serde(default)]
    pub structure_hits_max: u32,
    pub destroy_time: u32,
    pub decay_time: u32,
    pub store: Store,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstructionSite {
    pub id: ObjId,
    pub pos: Pos,
    pub owner: UserId,
    pub structure_type: StructureType,
    pub progress: u32,
    pub progress_total: u32,
    pub name: Option<SmolStr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nuke {
    pub id: ObjId,
    pub pos: Pos,
    pub launch_room: RoomName,
    pub land_time: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flag {
    pub name: SmolStr,
    pub owner: UserId,
    pub room: RoomName,
    pub pos: Pos,
    pub color: Color,
    pub secondary_color: Color,
}
