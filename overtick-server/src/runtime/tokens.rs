//! The tokens an account has: listed, made and revoked.

use overtick_types::UserId;

use super::{ServerError, ServerState};
use crate::auth;

/// The id under which a player sees all their other sign-ins: the game leaves one behind each time.
const SIGN_INS: &str = "sign-ins";
const MAX_NOTED: usize = 20;
const MAX_NOTE_CHARS: usize = 100;

pub(super) struct AuthToken {
    pub user: UserId,
    /// What it is for. A sign-in has none, nor does a token from before there were notes.
    pub note: Option<String>,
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
