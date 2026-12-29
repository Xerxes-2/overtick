//! Who gets how many frames.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use overtick_types::UserId;

use super::{CpuByUser, UserTickLogs};
use crate::hub::{FIRST_GAME_CLIENT, SubscriptionHub};

/// Official `socketUpdateThrottle`. The game's page takes in all it is sent, however far behind it
/// is, so that at a high tick rate it would fall back more and more.
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(200);

/// Two hubs, as a frame holds what changed since the last one its receivers got.
pub(super) struct Hubs {
    /// Gets every tick: `overtick-blackbox` records from it.
    pub tools: Mutex<SubscriptionHub>,
    pub game: Mutex<SubscriptionHub>,
    held: Mutex<Held>,
}

/// What the game has yet to be sent.
#[derive(Default)]
struct Held {
    next_frames: Option<Instant>,
    is_behind: bool,
    logs: BTreeMap<UserId, UserTickLogs>,
    cpu: CpuByUser,
}

impl Default for Hubs {
    fn default() -> Self {
        Self {
            tools: Mutex::default(),
            game: Mutex::new(SubscriptionHub::for_the_game()),
            held: Mutex::default(),
        }
    }
}

impl Hubs {
    pub(super) fn of(&self, client_id: u64) -> &Mutex<SubscriptionHub> {
        if client_id < FIRST_GAME_CLIENT { &self.tools } else { &self.game }
    }

    pub(super) fn each(&self) -> impl Iterator<Item = MutexGuard<'_, SubscriptionHub>> {
        [&self.tools, &self.game].into_iter().filter_map(|hub| hub.lock().ok())
    }

    pub(super) fn is_poisoned(&self) -> bool {
        self.tools.is_poisoned() || self.game.is_poisoned()
    }

    pub(super) fn publish_logs(&self, user: UserId, new: UserTickLogs) {
        if let Ok(mut hub) = self.tools.lock() {
            hub.publish_console(user, &new.logs, &new.results, &new.errors);
        }
        if let Ok(mut held) = self.held.lock() {
            let logs = held.logs.entry(user).or_default();
            logs.logs.extend(new.logs);
            logs.results.extend(new.results);
            logs.errors.extend(new.errors);
        }
    }

    pub(super) fn publish_cpu(&self, new: CpuByUser) {
        if let Ok(mut hub) = self.tools.lock() {
            hub.publish_cpu_of_all(&new);
        }
        if let Ok(mut held) = self.held.lock() {
            held.cpu.extend(new);
            held.is_behind = true;
        }
    }

    /// Whether a tick ended that the game was not sent, and it may be `now`.
    pub(super) fn game_is_due(&self, now: Instant) -> bool {
        self.held
            .lock()
            .is_ok_and(|held| held.is_behind && held.next_frames.is_none_or(|next| now >= next))
    }

    /// Sends the game what was held; its other frames have to go out `now` too.
    pub(super) fn release_held(&self, now: Instant) {
        let Ok((logs, cpu)) = self.held.lock().map(|mut held| {
            held.is_behind = false;
            held.next_frames = Some(next_after(held.next_frames, now));
            (std::mem::take(&mut held.logs), std::mem::take(&mut held.cpu))
        }) else {
            return;
        };
        if let Ok(mut hub) = self.game.lock() {
            for (user, new) in logs {
                hub.publish_console(user, &new.logs, &new.results, &new.errors);
            }
            hub.publish_cpu_of_all(&cpu);
        }
    }
}

/// Frames may come half an interval early, else one of two ticks as long as the interval would miss
/// out when it ends a little early. What is gained is taken off the next interval.
fn next_after(due: Option<Instant>, now: Instant) -> Instant {
    let soonest = now + FRAME_INTERVAL / 2;
    due.map_or(soonest, |due| soonest.max(due + FRAME_INTERVAL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_keep_their_rate_at_any_tick_length() {
        let start = Instant::now();
        let frames_in_10s = |tick_ms: &[u64]| {
            let hubs = Hubs::default();
            let mut ends = 0;
            let ticks = tick_ms.iter().cycle().map(|ms| {
                ends += ms;
                ends
            });
            ticks
                .take_while(|&end| end <= 10_000)
                .filter(|&end| {
                    let now = start + Duration::from_millis(end);
                    hubs.publish_cpu(CpuByUser::new());
                    let due = hubs.game_is_due(now);
                    if due {
                        hubs.release_held(now);
                    }
                    due
                })
                .count()
        };
        assert_eq!([1000, 200].map(|ms| frames_in_10s(&[ms])), [10, 50]);
        assert_eq!(frames_in_10s(&[160, 240]), 50, "uneven ticks");
        for ms in [1, 10, 50, 120, 150] {
            assert!((48..=51).contains(&frames_in_10s(&[ms])), "{ms} ms: {}", frames_in_10s(&[ms]));
        }
    }
}
