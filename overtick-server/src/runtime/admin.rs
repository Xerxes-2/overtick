//! What a server owner does to a running server.

use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, SystemTime},
};

use overtick_types::{RoomName, UserId, constants::gcl_level};

use super::{SeatedBot, ServerError, ServerState};
use crate::persistence::WorldStore;

const SHOWN_TOKEN_CHARS: usize = 8;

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
            for (token, user) in tokens.iter() {
                if let Some(player) = players.iter_mut().find(|p| p.user == *user) {
                    player.tokens.push(token.chars().take(SHOWN_TOKEN_CHARS).collect());
                }
            }
        }
        players
    }

    /// Revokes the one token of `user` that starts with `prefix`; connections using it close.
    pub fn revoke_token(&self, user: UserId, prefix: &str) -> Result<(), ServerError> {
        let _accounts = self.lock_accounts()?;
        let mut matching = self.tokens_of(user)?;
        matching.retain(|t| t.starts_with(prefix));
        let [token] = matching.as_slice() else {
            return Err(ServerError::Rejected("not exactly one token starts like this"));
        };
        self.with_store(|db| db.remove_credentials(&matching, None))?;
        self.inner.tokens.write().map_err(|_| ServerError::LockPoisoned)?.remove(token);
        Ok(())
    }

    /// Revokes every token of `user` and their password, returning how many tokens there were.
    /// A linked Steam account can still sign in.
    pub fn revoke_credentials(&self, user: UserId) -> Result<usize, ServerError> {
        let _accounts = self.lock_accounts()?;
        let revoked = self.tokens_of(user)?;
        self.with_store(|db| db.remove_credentials(&revoked, Some(user)))?;
        self.inner.passwords.write().map_err(|_| ServerError::LockPoisoned)?.remove(&user);
        self.inner.tokens.write().map_err(|_| ServerError::LockPoisoned)?.retain(|_, u| *u != user);
        Ok(revoked.len())
    }

    fn tokens_of(&self, user: UserId) -> Result<Vec<String>, ServerError> {
        let tokens = self.inner.tokens.read().map_err(|_| ServerError::LockPoisoned)?;
        Ok(tokens.iter().filter(|(_, u)| **u == user).map(|(t, _)| t.clone()).collect())
    }

    /// Writes a copy of the world as it is now to `to`, a path without a file.
    pub fn backup(&self, to: &Path) -> Result<(), ServerError> {
        if self.inner.store.is_none() {
            return Err(ServerError::Rejected("the server runs without a database"));
        }
        self.flush_snapshot()?;
        self.with_store(|db| db.copy_file(to))?;
        // The copy looks like one after a crash; opening it repairs it.
        drop(WorldStore::open(to)?);
        Ok(())
    }

    pub(super) fn with_store(
        &self,
        f: impl FnOnce(&WorldStore) -> Result<(), crate::StorageError>,
    ) -> Result<(), ServerError> {
        let Some(store) = &self.inner.store else {
            return Ok(());
        };
        Ok(f(&*store.lock().map_err(|_| ServerError::LockPoisoned)?)?)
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
    }

    /// Whether the last save failed, so that stopping now would lose progress.
    #[must_use]
    pub fn is_save_failing(&self) -> bool {
        self.inner.save_failing.load(Ordering::Relaxed)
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

    /// How long `ServerConfig::start_at` still holds the world, by the system clock.
    #[must_use]
    pub fn time_to_start(&self) -> Option<Duration> {
        let left = self.config().start_at?.duration_since(SystemTime::now()).ok()?;
        (!left.is_zero()).then_some(left)
    }
}
