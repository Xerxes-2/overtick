//! What a server owner does to a running server.

use std::{
    path::{Path, PathBuf},
    sync::{MutexGuard, atomic::Ordering},
    time::{Duration, SystemTime},
};

use overtick_engine::World;
use overtick_types::{RoomName, UserId, constants::gcl_level};

use super::{
    SeatedBot, ServerError, ServerState,
    tokens::{AuthToken, shown},
};
use crate::{
    history_archive,
    persistence::{WorldStart, WorldStore},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerSummary {
    pub user: UserId,
    /// Empty until a player who came through Steam picks one.
    pub name: String,
    pub gcl: u32,
    pub rooms: Vec<RoomName>,
    /// `wasm`, `js` or `native`; `None` without code.
    pub bot: Option<&'static str>,
    /// The first characters of each token, enough for [`ServerState::revoke_token`].
    pub tokens: Vec<String>,
}

/// The world to come after this one; the flags of the server decide what is `None`.
#[derive(Debug, Clone)]
pub struct NextWorld {
    pub seed: u64,
    pub sectors: Option<(u8, u8)>,
    pub start: Option<WorldStart>,
}

impl ServerState {
    /// Finds a player by name. A Steam account without one yet is never found.
    #[must_use]
    pub fn find_user(&self, name: &str) -> Option<UserId> {
        self.with_world(|w| {
            let named = |u: &&overtick_types::UserState| {
                !name.is_empty() && u.username.eq_ignore_ascii_case(name)
            };
            w.users.values().find(named).map(|u| u.id)
        })
        .flatten()
    }

    #[must_use]
    pub fn players(&self) -> Vec<PlayerSummary> {
        let bots: Vec<_> = self.inner.bots.lock().map_or_default(|bots| {
            let kind = |bot: &SeatedBot| match bot {
                SeatedBot::Wasm(_) => "wasm",
                SeatedBot::V8(_) => "js",
                SeatedBot::Native(_) => "native",
            };
            bots.iter().map(|(&user, bot)| (user, kind(bot))).collect()
        });
        let mut players: Vec<PlayerSummary> = self
            .with_world(|w| {
                let summary = |u: &overtick_types::UserState| PlayerSummary {
                    user: u.id,
                    name: u.username.to_string(),
                    gcl: gcl_level(u.gcl),
                    rooms: w
                        .rooms
                        .iter()
                        .filter(|(_, r)| r.controller().is_some_and(|c| c.owner == Some(u.id)))
                        .map(|(&name, _)| name)
                        .collect(),
                    bot: bots.iter().find(|(user, _)| *user == u.id).map(|&(_, kind)| kind),
                    tokens: Vec::new(),
                };
                w.users.values().map(summary).collect()
            })
            .unwrap_or_default();
        if let Ok(tokens) = self.inner.tokens.read() {
            for (token, AuthToken { user, .. }) in tokens.iter() {
                if let Some(player) = players.iter_mut().find(|p| p.user == *user) {
                    player.tokens.push(shown(token));
                }
            }
        }
        players
    }

    /// Writes a copy of the world as it is now to `to`, a path without a file.
    pub fn backup(&self, to: &Path) -> Result<(), ServerError> {
        let mut db = self.lock_store()?;
        let is_copying = &self.inner.periodic_save.is_copying;
        is_copying.store(true, Ordering::Relaxed);
        let copied = self.copy_world(&mut db, to);
        is_copying.store(false, Ordering::Relaxed);
        drop(db);
        copied?;
        // The copy looks like one after a crash; opening it repairs it.
        drop(WorldStore::open(to)?);
        Ok(())
    }

    fn lock_store(&self) -> Result<MutexGuard<'_, WorldStore>, ServerError> {
        let store = self.inner.store.as_ref();
        let store = store.ok_or(ServerError::Rejected("the server runs without a database"))?;
        store.lock().map_err(|_| ServerError::LockPoisoned)
    }

    fn copy_world(&self, db: &mut WorldStore, to: &Path) -> Result<(), ServerError> {
        self.save_or_reopen(db, None)?;
        Ok(db.copy_file(to)?)
    }

    /// Makes [`crate::serve`] return, for the caller to go on with [`Self::start_over`].
    pub fn end_world(&self, next: NextWorld) {
        if let Ok(mut world) = self.inner.next_world.lock() {
            *world = Some(next);
        }
    }

    pub(crate) fn keep_world(&self) {
        if let Ok(mut world) = self.inner.next_world.lock() {
            *world = None;
        }
    }

    /// Set by [`Self::end_world`], unless the server was told to stop first.
    #[must_use]
    pub fn next_world(&self) -> Option<NextWorld> {
        self.inner.next_world.lock().map_or_default(|world| world.clone())
    }

    /// Puts `world` in the database in place of this one, which goes to a file beside it, and its
    /// replays to a directory among them. Accounts and code stay. Only after `serve` has returned,
    /// and this state is of no use then; an error leaves the old world in the database.
    pub fn start_over(
        &self,
        world: World,
        start: Option<WorldStart>,
    ) -> Result<PathBuf, ServerError> {
        let mut db = self.lock_store()?;
        let archive = self.replace_world(&mut db, world, start.as_ref());
        // A request that has not ended yet would save the old world over the new one.
        db.close();
        archive
    }

    fn replace_world(
        &self,
        db: &mut WorldStore,
        mut world: World,
        start: Option<&WorldStart>,
    ) -> Result<PathBuf, ServerError> {
        let replays = self.config().history.as_ref().map(|h| h.dir.as_path());
        let stem = db.path().file_stem().unwrap_or_default().to_string_lossy();
        let (name, archive) = (1u32..)
            .map(|n| format!("{stem}-{n}"))
            .map(|name| (name.clone(), db.path().with_file_name(name + ".redb")))
            .find(|(name, file)| !file.exists() && replays.is_none_or(|d| !d.join(name).exists()))
            .ok_or(ServerError::Rejected("no name is left for the old world"))?;
        // Only a whole copy gets the name.
        let copy = archive.with_extension("redb.part");
        let undo = || {
            if let Some(dir) = replays {
                let _ = history_archive::put_back(dir, &name);
            }
            let _ = std::fs::remove_file(&copy);
            let _ = std::fs::remove_file(&archive);
        };
        self.copy_world(db, &copy)
            .and_then(|()| {
                drop(WorldStore::open(&copy)?);
                std::fs::rename(&copy, &archive)?;
                replays.map_or(Ok(()), |dir| Ok(history_archive::set_aside(dir, &name)?))
            })
            .inspect_err(|_| undo())?;

        let old = self.world();
        for user in old.users.values() {
            world.register_user(user.id, user.username.clone());
        }
        if let Err(e) = db.replace_world(&world, start) {
            // A commit can reach the file and still fail. The archive is then the only old world.
            db.reopen()?;
            let time = db.load_world()?.map_or(0, |w| w.time);
            let saved = (time, db.load_start(time, None)?);
            let is_in =
                |time, start: Option<&WorldStart>| saved.0 == time && saved.1.as_ref() == start;
            if is_in(old.time, self.inner.start.as_ref()) && !is_in(world.time, start) {
                undo();
                return Err(e.into());
            }
        }
        Ok(archive)
    }

    pub(super) fn with_store(
        &self,
        f: impl Fn(&WorldStore) -> Result<(), crate::StorageError>,
    ) -> Result<(), ServerError> {
        let Some(store) = &self.inner.store else {
            return Ok(());
        };
        let mut db = store.lock().map_err(|_| ServerError::LockPoisoned)?;
        Ok(f(&db).or_else(|_| {
            db.reopen()?;
            f(&db)
        })?)
    }

    /// Shows `text` in every game that is connected now, and returns how many there are.
    pub fn say(&self, text: &str) -> usize {
        self.inner.hubs.each().map(|mut hub| hub.publish_server_message(text)).sum()
    }

    #[must_use]
    pub fn is_registration_open(&self) -> bool {
        self.inner.registration_open.load(Ordering::Relaxed)
    }

    /// Whether new accounts can be made, until the server restarts.
    pub fn set_registration_open(&self, open: bool) {
        self.inner.registration_open.store(open, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Relaxed)
    }

    /// Holds the world still, or lets it go on; players can sign in and upload code meanwhile.
    pub fn set_paused(&self, paused: bool) {
        self.inner.paused.store(paused, Ordering::Relaxed);
        // Else the pause would count as one long tick.
        self.forget_last_tick();
    }

    fn forget_last_tick(&self) {
        if let Ok(mut last) = self.inner.last_tick_at.lock() {
            *last = None;
        }
    }

    #[must_use]
    pub fn tick_interval(&self) -> Duration {
        Duration::from_micros(self.inner.tick_interval_us.load(Ordering::Relaxed))
    }

    pub fn set_tick_interval(&self, interval: Duration) {
        let us = u64::try_from(interval.as_micros()).unwrap_or(u64::MAX).max(1);
        self.inner.tick_interval_us.store(us, Ordering::Relaxed);
        // Else the old speed would count for the new one.
        self.forget_last_tick();
        if let Ok(mut perf) = self.inner.perf.lock() {
            perf.clear();
        }
    }

    /// Whether the last save failed, so that stopping now would lose progress.
    #[must_use]
    pub fn is_save_failing(&self) -> bool {
        self.inner.periodic_save.is_failing.load(Ordering::Relaxed)
    }

    /// How long to wait before asking again whether the world still stands still.
    pub(crate) fn frozen_for(&self) -> Option<Duration> {
        // The system clock may be set meanwhile, so it is read again every second.
        let recheck = Duration::from_secs(1);
        if self.is_paused() {
            return Some(recheck);
        }
        self.time_to_start().map(|left| left.min(recheck))
    }

    /// What the world still waits for.
    #[must_use]
    pub fn start(&self) -> Option<&WorldStart> {
        self.inner.start.as_ref().filter(|_| self.time_to_start().is_some())
    }

    /// How long its start still holds the world, by the system clock.
    #[must_use]
    pub fn time_to_start(&self) -> Option<Duration> {
        let left = self.inner.start.as_ref()?.at.duration_since(SystemTime::now()).ok()?;
        (!left.is_zero()).then_some(left)
    }
}
