use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use overtick_engine::World;
use overtick_types::{RoomName, Terrain};

use super::ServerError;

/// Bots and requests read a copy of the pointer: a change waits for none of them, and copies the
/// world only while one still reads it.
pub(super) struct SharedWorld(RwLock<Current>);

pub(super) struct WorldChange<'a>(RwLockWriteGuard<'a, Current>);

pub(super) struct Current {
    world: Arc<World>,
    /// Only [`WorldChange::replace`] changes terrain or adds rooms.
    terrains: Arc<AllTerrains>,
}

/// A copy for JS bots, made when the first one asks.
pub(super) type AllTerrains = OnceLock<Arc<BTreeMap<RoomName, Terrain>>>;

impl Current {
    fn new(world: World) -> Self {
        Self { world: Arc::new(world), terrains: Arc::default() }
    }
}

impl SharedWorld {
    pub(super) fn new(world: World) -> Self {
        Self(RwLock::new(Current::new(world)))
    }

    pub(super) fn now(&self) -> Result<Arc<World>, ServerError> {
        self.hold().map(|current| Arc::clone(&current.world))
    }

    pub(super) fn now_with_terrains(&self) -> Result<(Arc<World>, Arc<AllTerrains>), ServerError> {
        self.hold().map(|current| (Arc::clone(&current.world), Arc::clone(&current.terrains)))
    }

    /// Keeps the world from changing. For moments only: ticks and requests wait.
    pub(super) fn hold(&self) -> Result<RwLockReadGuard<'_, Current>, ServerError> {
        self.0.read().map_err(|_| ServerError::LockPoisoned)
    }

    pub(super) fn change(&self) -> Result<WorldChange<'_>, ServerError> {
        self.0.write().map(WorldChange).map_err(|_| ServerError::LockPoisoned)
    }

    pub(super) fn is_poisoned(&self) -> bool {
        self.0.is_poisoned()
    }
}

impl WorldChange<'_> {
    pub(super) fn replace(&mut self, world: World) {
        *self.0 = Current::new(world);
    }
}

impl Deref for Current {
    type Target = Arc<World>;

    fn deref(&self) -> &Arc<World> {
        &self.world
    }
}

impl Deref for WorldChange<'_> {
    type Target = World;

    fn deref(&self) -> &World {
        &self.0.world
    }
}

impl DerefMut for WorldChange<'_> {
    fn deref_mut(&mut self) -> &mut World {
        Arc::make_mut(&mut self.0.world)
    }
}
