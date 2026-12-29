use std::{
    ops::{Deref, DerefMut},
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use overtick_engine::World;

use super::ServerError;

/// Bots and requests read a copy of the pointer: a change waits for none of them, and copies the
/// world only while one still reads it.
pub(super) struct SharedWorld(RwLock<Arc<World>>);

pub(super) struct WorldChange<'a>(RwLockWriteGuard<'a, Arc<World>>);

impl SharedWorld {
    pub(super) fn new(world: World) -> Self {
        Self(RwLock::new(Arc::new(world)))
    }

    pub(super) fn now(&self) -> Result<Arc<World>, ServerError> {
        self.hold().map(|world| Arc::clone(&world))
    }

    /// Keeps the world from changing. For moments only: ticks and requests wait.
    pub(super) fn hold(&self) -> Result<RwLockReadGuard<'_, Arc<World>>, ServerError> {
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
        *self.0 = Arc::new(world);
    }
}

impl Deref for WorldChange<'_> {
    type Target = World;

    fn deref(&self) -> &World {
        &self.0
    }
}

impl DerefMut for WorldChange<'_> {
    fn deref_mut(&mut self) -> &mut World {
        Arc::make_mut(&mut self.0)
    }
}
