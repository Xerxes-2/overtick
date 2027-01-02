use std::{borrow::Cow, collections::BTreeMap};

use serde::{Deserialize, Serialize};

use crate::{Creep, Pos, ResourceType, RoomName, RoomState, UserId, UserState};

/// What a mod sees after each tick.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModInput<'a> {
    /// The tick that bots see next.
    pub time: u32,
    /// [`ModOutput::state`] of its last turn: a mod remembers nothing else.
    pub state: Cow<'a, [u8]>,
    /// In a `.wasm`, their `unknown_obstacles` are left out.
    pub rooms: Vec<Cow<'a, RoomState>>,
    pub users: Cow<'a, BTreeMap<UserId, UserState>>,
}

impl ModInput<'_> {
    #[must_use]
    pub fn room(&self, name: RoomName) -> Option<&RoomState> {
        self.rooms.iter().find(|room| room.name == name).map(|room| &**room)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModOutput {
    /// Saved with the world.
    pub state: Vec<u8>,
    /// Done in this order. One that names an unknown room or user does nothing.
    pub commands: Vec<ModCommand>,
    /// Lines for the log of the server.
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModCommand {
    /// Takes the place of the creep with its ID in the room. If there is none, it is a new one, under
    /// an ID of its own. Once it is hit, it drops what its CARRY parts cannot hold.
    Creep {
        room: RoomName,
        creep: Box<Creep>,
    },
    Drop {
        room: RoomName,
        pos: Pos,
        resource: ResourceType,
        amount: u32,
    },
    /// Adds to the control points of the user, by which players rank.
    Score {
        user: UserId,
        points: u64,
    },
}
