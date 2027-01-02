use std::num::NonZeroU32;

use overtick_types::constants::{SAFE_MODE_DURATION, TOWER_CAPACITY, needed_gcl};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

/// What a world may do differently from the official server, which is the default.
///
/// Only what a bot can see in the world belongs here: a bot is compiled with the constants.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct WorldRules {
    pub start: StartRules,
    pub tower: TowerRules,
}

/// How a player begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct StartRules {
    /// The global control level of a new player.
    pub gcl: NonZeroU32,
    /// The level, 1 to 8, of the controller in the room of a spawn that a player places.
    #[serde(deserialize_with = "controller_level")]
    pub level: u8,
    /// Ticks of safe mode in the room of a spawn that a player places.
    pub safe_mode: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct TowerRules {
    /// The energy that a tower holds which a player builds.
    pub capacity: u32,
}

impl Default for StartRules {
    fn default() -> Self {
        Self { gcl: NonZeroU32::MIN, level: 1, safe_mode: SAFE_MODE_DURATION }
    }
}

fn controller_level<'de, D: Deserializer<'de>>(from: D) -> Result<u8, D::Error> {
    let level = u8::deserialize(from)?;
    if (1..=8).contains(&level) { Ok(level) } else { Err(D::Error::custom("a level is 1 to 8")) }
}

impl StartRules {
    /// The control points of a new player.
    #[must_use]
    pub fn gcl_points(&self) -> u64 {
        needed_gcl(self.gcl.get())
    }
}

impl Default for TowerRules {
    fn default() -> Self {
        Self { capacity: TOWER_CAPACITY }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use overtick_types::{
        BodyPartType, ConstructionSite, Creep, CreepAction, Intent, ObjId, Pos, ResourceType,
        RoomName, RoomState, StructureType, Terrain, UserId,
    };

    use super::*;
    use crate::World;

    #[test]
    fn a_tower_is_built_with_the_capacity_of_the_world() {
        let (user, site) = (UserId(10), ObjId::from_u64(2));
        let name: RoomName = "W1N1".parse().unwrap();
        for capacity in [300, TOWER_CAPACITY] {
            let pos = Pos::new(20, 20).unwrap();
            let body = [BodyPartType::Work, BodyPartType::Carry];
            let mut creep = Creep::new(ObjId::from_u64(1), "b", user, pos, &body);
            creep.store.add(ResourceType::Energy, 50);
            let mut room = RoomState::empty(name, Terrain::plain());
            room.sites.push(ConstructionSite {
                id: site,
                pos: Pos::new(21, 20).unwrap(),
                owner: user,
                structure_type: StructureType::Tower,
                progress: 4_999,
                progress_total: 5_000,
                name: None,
            });
            let action = CreepAction::Build(site);
            let build = Intent::Creep { actor: creep.id, action };
            room.creeps.push(creep);
            let mut world = World::new(1);
            world.rules.tower.capacity = capacity;
            world.insert_room(room);
            world.step(&BTreeMap::from([(name, vec![(user, build)])]));
            let tower = |s: &&overtick_types::Structure| s.structure_type() == StructureType::Tower;
            let store = &world.rooms[&name].structures.iter().find(tower).unwrap().store;
            assert_eq!(store.capacity_for(ResourceType::Energy), Some(capacity));
        }
    }

    #[test]
    fn a_new_player_has_the_first_points_of_the_level() {
        let mut world = World::new(1);
        world.register_user(UserId(10), "official");
        assert_eq!(world.users[&UserId(10)].gcl, 0);
        for level in 2..=50 {
            let user = UserId(u64::from(level) + 10);
            world.rules.start.gcl = NonZeroU32::new(level).unwrap();
            world.register_user(user, "ahead");
            assert_eq!(overtick_types::constants::gcl_level(world.users[&user].gcl), level);
        }
    }
}
