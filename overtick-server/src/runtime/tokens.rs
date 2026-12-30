//! The tokens an account has: listed, made and revoked.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use overtick_types::UserId;

use super::{ServerError, ServerState};
use crate::auth;

/// The id under which a player sees all their other sign-ins: the game leaves one behind each time.
const SIGN_INS: &str = "sign-ins";
const MAX_NOTED: usize = 20;
const MAX_NOTE_CHARS: usize = 100;
const MAX_SEEN_TICKETS: usize = 1024;
/// The game leaves its token behind when it closes, so an old one must not be good for ever. A
/// restart of the server starts the day anew.
const MAX_IDLE: Duration = Duration::from_hours(24);
/// Ends a token that was sent over plain HTTP. Whoever read it there must not turn it into one
/// that lasts.
pub(super) const EXPOSED: &str = "-http";

pub(super) struct AuthToken {
    pub user: UserId,
    /// What it is for. A sign-in has none, nor does a token from before there were notes.
    pub note: Option<String>,
    known_since: Instant,
    /// In seconds after `known_since`.
    last_used: AtomicU64,
}

impl AuthToken {
    pub(super) fn new(user: UserId, note: Option<String>) -> Self {
        Self { user, note, known_since: Instant::now(), last_used: AtomicU64::new(0) }
    }

    fn has_expired(&self, now: Instant) -> bool {
        let last_used = Duration::from_secs(self.last_used.load(Ordering::Relaxed));
        self.note.is_none() && now.duration_since(self.known_since) > last_used + MAX_IDLE
    }
}

/// Whether others may have read `token` on its way to the player.
pub(crate) fn is_exposed(token: &str) -> bool {
    token.ends_with(EXPOSED)
}

/// Ends when dropped, also by a lost connection, unless Steam took the ticket: else anyone could
/// push out the real ones with others.
pub(crate) struct TicketClaim {
    state: ServerState,
    ticket: String,
    pub is_spent: bool,
}

impl Drop for TicketClaim {
    fn drop(&mut self) {
        if !self.is_spent
            && let Ok(mut seen) = self.state.inner.seen_tickets.lock()
        {
            seen.retain(|t| *t != self.ticket);
        }
    }
}

/// One line of a player's own list.
pub(crate) struct ListedToken {
    pub id: String,
    pub title: String,
    pub note: String,
}

/// The first characters, enough to tell a token by.
pub(super) fn shown(token: &str) -> String {
    token.chars().take(8).collect()
}

impl ServerState {
    #[must_use]
    pub fn authenticate(&self, token: &str) -> Option<UserId> {
        self.authenticate_at(token, Instant::now())
    }

    fn authenticate_at(&self, token: &str, now: Instant) -> Option<UserId> {
        let tokens = self.inner.tokens.read().ok()?;
        let token = tokens.get(token).filter(|t| !t.has_expired(now))?;
        token.last_used.store(now.duration_since(token.known_since).as_secs(), Ordering::Relaxed);
        Some(token.user)
    }

    /// `None` the second time: whoever read a ticket on its way must not sign in with it too. The
    /// game takes a new one each time.
    pub(crate) fn claim_ticket(&self, ticket: &str) -> Option<TicketClaim> {
        let mut seen = self.inner.seen_tickets.lock().ok()?;
        if seen.iter().any(|t| t == ticket) {
            return None;
        }
        seen.truncate(MAX_SEEN_TICKETS - 1);
        seen.push_front(ticket.to_owned());
        Some(TicketClaim { state: self.clone(), ticket: ticket.to_owned(), is_spent: false })
    }

    /// The caller has locked the accounts.
    pub(super) fn forget_expired_tokens(&self, now: Instant) -> Result<(), ServerError> {
        let expired: Vec<_> = {
            let tokens = self.inner.tokens.read().map_err(|_| ServerError::LockPoisoned)?;
            let expired = tokens.iter().filter(|(_, t)| t.has_expired(now));
            expired.map(|(token, _)| (token.clone(), None)).collect()
        };
        if expired.is_empty() { Ok(()) } else { self.forget_tokens(expired, None) }
    }

    /// As [`Self::issue_token`], with a `note` that the player sees beside it.
    pub fn issue_noted_token(&self, user: UserId, note: &str) -> Result<String, ServerError> {
        let token = auth::generate_token()?;
        let _accounts = self.lock_accounts()?;
        self.save_token(&token, user, Some(note))?;
        Ok(token)
    }

    pub(crate) fn own_tokens(&self, current: &str) -> Result<Vec<ListedToken>, ServerError> {
        let user = self.authenticate(current).ok_or(ServerError::InvalidCredentials)?;
        let mut sign_ins = 0;
        let mut listed = Vec::new();
        for (token, note) in self.tokens_of(user)? {
            match note {
                Some(note) => {
                    let id = shown(&token);
                    listed.push(ListedToken { title: format!("{id}…"), id, note });
                }
                None if token != current => sign_ins += 1,
                None => {}
            }
        }
        if sign_ins > 0 {
            listed.push(ListedToken {
                id: SIGN_INS.to_owned(),
                title: format!("Other sign-ins: {sign_ins}"),
                note: "From the game, and tokens made by an older version of the server".to_owned(),
            });
        }
        Ok(listed)
    }

    pub(crate) fn make_own_token(&self, current: &str, note: &str) -> Result<String, ServerError> {
        if is_exposed(current) {
            return Err(ServerError::Rejected("others may have read your sign-in: use HTTPS"));
        }
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(ServerError::Rejected("the description is too long"));
        }
        let token = auth::generate_token()?;
        let _accounts = self.lock_accounts()?;
        // Read under the lock: a token being revoked must not leave another behind.
        let user = self.authenticate(current).ok_or(ServerError::InvalidCredentials)?;
        if self.tokens_of(user)?.iter().filter(|(_, note)| note.is_some()).count() >= MAX_NOTED {
            return Err(ServerError::Rejected("too many tokens, remove one first"));
        }
        self.save_token(&token, user, Some(note))?;
        Ok(token)
    }

    /// Revokes what [`Self::own_tokens`] listed as `id`.
    pub(crate) fn remove_own_token(&self, current: &str, id: &str) -> Result<(), ServerError> {
        let _accounts = self.lock_accounts()?;
        let user = self.authenticate(current).ok_or(ServerError::InvalidCredentials)?;
        let mut tokens = self.tokens_of(user)?;
        tokens.retain(|(token, note)| match note {
            Some(_) => shown(token) == id,
            None => id == SIGN_INS && token != current,
        });
        if tokens.is_empty() {
            return Err(ServerError::Rejected("no such token"));
        }
        self.forget_tokens(tokens, None)
    }

    /// Revokes the one token of `user` that starts with `prefix`; connections using it close.
    pub fn revoke_token(&self, user: UserId, prefix: &str) -> Result<(), ServerError> {
        let _accounts = self.lock_accounts()?;
        let mut matching = self.tokens_of(user)?;
        matching.retain(|(token, _)| token.starts_with(prefix));
        if matching.len() != 1 {
            return Err(ServerError::Rejected("not exactly one token starts like this"));
        }
        self.forget_tokens(matching, None)
    }

    /// Revokes every token of `user` and their password, returning how many tokens there were.
    /// A linked Steam account can still sign in.
    pub fn revoke_credentials(&self, user: UserId) -> Result<usize, ServerError> {
        let _accounts = self.lock_accounts()?;
        let tokens = self.tokens_of(user)?;
        let revoked = tokens.len();
        self.forget_tokens(tokens, Some(user))?;
        self.inner.passwords.write().map_err(|_| ServerError::LockPoisoned)?.remove(&user);
        Ok(revoked)
    }

    fn tokens_of(&self, user: UserId) -> Result<Vec<(String, Option<String>)>, ServerError> {
        let tokens = self.inner.tokens.read().map_err(|_| ServerError::LockPoisoned)?;
        let own = tokens.iter().filter(|(_, t)| t.user == user);
        Ok(own.map(|(token, t)| (token.clone(), t.note.clone())).collect())
    }

    /// The caller has locked the accounts.
    fn forget_tokens(
        &self,
        tokens: Vec<(String, Option<String>)>,
        password_of: Option<UserId>,
    ) -> Result<(), ServerError> {
        let tokens: Vec<String> = tokens.into_iter().map(|(token, _)| token).collect();
        self.with_store(|db| db.remove_credentials(&tokens, password_of))?;
        let mut known = self.inner.tokens.write().map_err(|_| ServerError::LockPoisoned)?;
        for token in &tokens {
            known.remove(token);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use overtick_engine::World;
    use overtick_types::UserId;

    use super::{MAX_IDLE, MAX_SEEN_TICKETS};
    use crate::runtime::{ServerConfig, ServerState};

    #[test]
    fn only_a_ticket_that_steam_took_stays_claimed() {
        let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
        state.claim_ticket("real").unwrap().is_spent = true;
        let checked = state.claim_ticket("checked").unwrap();
        assert!(state.claim_ticket("checked").is_none());
        drop(checked);
        for i in 0..2 * MAX_SEEN_TICKETS {
            assert!(state.claim_ticket(&format!("junk {i}")).is_some());
        }
        assert!(state.claim_ticket("checked").is_some() && state.claim_ticket("real").is_none());
    }

    #[test]
    fn a_sign_in_expires_a_day_after_its_last_use_and_a_made_token_never() {
        let state = ServerState::new(World::new(1), None, ServerConfig::default()).unwrap();
        let user = UserId(1);
        let sign_in = state.issue_token(user).unwrap();
        let unused = state.issue_token(user).unwrap();
        let made = state.make_own_token(&sign_in, "").unwrap();
        let start = Instant::now();
        let is_known = |token: &str, now| state.authenticate_at(token, now) == Some(user);

        let first_day = start + MAX_IDLE - Duration::from_secs(60);
        assert!(is_known(&sign_in, first_day));
        let second_day = start + MAX_IDLE + Duration::from_secs(60);
        assert!(is_known(&sign_in, second_day) && !is_known(&unused, second_day));

        state.forget_expired_tokens(second_day).unwrap();
        assert!(!is_known(&unused, start), "it is gone, not only refused");
        let much_later = start + 100 * MAX_IDLE;
        assert!(!is_known(&sign_in, much_later) && is_known(&made, much_later));
    }
}
