use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use overtick_types::UserId;

/// For garbage collection on a slow machine, which can take longer than the bot itself.
const FREE_PER_TICK: Duration = Duration::from_millis(500);
/// More than one tick can owe, as that may be the fault of the machine.
const MAX_OWED: Duration = Duration::from_secs(15);
const REST: Duration = Duration::from_secs(300);

/// Players whose bot holds up everyone: it broke out of V8, or calls what V8 cannot stop.
/// Kept apart from the bots, as an upload starts a new one.
#[derive(Default)]
pub(super) struct JsRests {
    owed: BTreeMap<UserId, Duration>,
    until: BTreeMap<UserId, Instant>,
}

impl JsRests {
    pub(super) fn left(&self, user: UserId, now: Instant) -> Option<Duration> {
        self.until.get(&user)?.checked_duration_since(now).filter(|left| !left.is_zero())
    }

    /// Whether the bot has to rest from now on.
    pub(super) fn charge(&mut self, user: UserId, unbilled: Duration, now: Instant) -> bool {
        self.until.remove(&user);
        let owed = self.owed.remove(&user).unwrap_or_default() + unbilled;
        let must_rest = owed > MAX_OWED + FREE_PER_TICK;
        if must_rest {
            self.until.insert(user, now + REST);
        } else if owed > FREE_PER_TICK {
            self.owed.insert(user, owed - FREE_PER_TICK);
        }
        must_rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: UserId = UserId(10);

    #[test]
    fn only_a_bot_that_goes_on_holding_up_the_server_rests() {
        let now = Instant::now();
        let mut rests = JsRests::default();
        let mut charge = |seconds| rests.charge(USER, Duration::from_secs_f64(seconds), now);
        assert!(!charge(12.0));
        assert!((0..30).all(|_| !charge(0.01)));
        assert!(!charge(12.0));
        assert!(charge(12.0));
        assert!(rests.left(USER, now).is_some());
        assert_eq!(rests.left(USER, now + REST), None);
        let mut charge = |seconds| rests.charge(USER, Duration::from_secs_f64(seconds), now);
        assert_eq!((0..100).position(|_| charge(1.9)), Some(10));
    }
}
