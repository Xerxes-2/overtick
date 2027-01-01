//! What the ticks and the bots cost, for the server's owner.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, VecDeque},
    fs, mem,
    sync::{Mutex, PoisonError, atomic::Ordering},
    time::{Duration, Instant},
};

use overtick_types::{UserId, UserState};

use super::{FRAME_INTERVAL, ServerState};
use crate::hub::SubscriptionHub;

const KEPT_TICKS: usize = 100;

pub(super) struct TickClock {
    lap: Instant,
    /// What the frames for the game took, in a tick that sent any.
    pub game_frames: Option<Duration>,
    work: Vec<(&'static str, Duration)>,
}

impl TickClock {
    pub(super) fn start() -> Self {
        Self { lap: Instant::now(), game_frames: None, work: Vec::new() }
    }

    /// Every tick has the same phases.
    pub(super) fn end(&mut self, phase: &'static str) {
        let now = Instant::now();
        self.work.push((phase, now - mem::replace(&mut self.lap, now)));
    }
}

pub(super) struct BotRun {
    /// On the clock, with what the server does for it.
    pub took: Duration,
    /// The CPU of its code alone.
    pub compute_ms: f64,
    /// With the charge for intents. Zero if the bot was skipped, as its bucket was empty or it did
    /// not start.
    pub billed_ms: f64,
    pub timed_out: bool,
    pub process: Option<u32>,
}

pub(super) type BotRuns = BTreeMap<UserId, BotRun>;

struct TickCost {
    /// Since the tick before, unless the world was paused.
    period: Option<Duration>,
    game_frames: Option<Duration>,
    work: Vec<(&'static str, Duration)>,
    bots: BotRuns,
}

impl TickCost {
    fn total(&self) -> Duration {
        self.work.iter().map(|(_, time)| time).sum()
    }
}

/// The newest ticks, the oldest first.
#[derive(Default)]
pub(super) struct PerfLog {
    ticks: VecDeque<TickCost>,
}

impl PerfLog {
    pub(super) fn record(&mut self, period: Option<Duration>, clock: TickClock, bots: BotRuns) {
        if self.ticks.len() == KEPT_TICKS {
            self.ticks.pop_front();
        }
        let TickClock { game_frames, work, .. } = clock;
        self.ticks.push_back(TickCost { period, game_frames, work, bots });
    }

    pub(super) fn clear(&mut self) {
        self.ticks.clear();
    }

    /// Whether the bot ran or was skipped in these ticks.
    fn measure(&self, bot: &mut BotCost) -> bool {
        let ticks: Vec<_> = self.ticks.iter().filter_map(|t| t.bots.get(&bot.user)).collect();
        let ran: Vec<_> = ticks.iter().filter(|run| run.billed_ms > 0.0).collect();
        bot.compute = CpuCost::of(ran.iter().map(|run| run.compute_ms));
        bot.billed = CpuCost::of(ran.iter().map(|run| run.billed_ms));
        bot.timeouts = ticks.iter().filter(|run| run.timed_out).count();
        bot.skipped = ticks.len() - ran.len();
        !ticks.is_empty()
    }

    fn ran_last(&self, user: UserId) -> bool {
        self.ticks.back().is_some_and(|t| t.bots.contains_key(&user))
    }

    /// The average of the ticks that were not skipped.
    pub(super) fn usual_times(&self) -> BTreeMap<UserId, Duration> {
        let mut sums = BTreeMap::<_, (Duration, u32)>::new();
        let runs = self.ticks.iter().flat_map(|t| &t.bots);
        for (&user, run) in runs.filter(|(_, run)| run.billed_ms > 0.0) {
            let (sum, count) = sums.entry(user).or_default();
            *sum += run.took;
            *count += 1;
        }
        sums.into_iter().map(|(user, (sum, count))| (user, sum / count)).collect()
    }

    /// How long a tick would take if the next one started at once. More ticks do not bring the game
    /// more frames, so that fewer of them have any.
    fn shortest_period(&self) -> Option<Duration> {
        let own = |t: &TickCost| t.total().saturating_sub(t.game_frames.unwrap_or_default());
        let own = Timing::of(self.ticks.iter().map(own))?.average;
        let frames = Timing::of(self.ticks.iter().filter_map(|t| t.game_frames));
        let frames = frames.map_or(Duration::ZERO, |t| t.average);
        if own + frames >= FRAME_INTERVAL {
            return Some(own + frames);
        }
        let rest = (FRAME_INTERVAL - frames).div_duration_f64(FRAME_INTERVAL);
        Some(own.div_f64(rest))
    }

    fn processes(&self) -> BTreeMap<UserId, u32> {
        let runs = self.ticks.back().into_iter().flat_map(|t| &t.bots);
        runs.filter_map(|(&user, run)| Some((user, run.process?))).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub average: Duration,
    pub longest: Duration,
}

impl Timing {
    fn of(times: impl Iterator<Item = Duration>) -> Option<Self> {
        let (mut count, mut sum, mut longest) = (0, Duration::ZERO, Duration::ZERO);
        for time in times {
            count += 1;
            sum += time;
            longest = longest.max(time);
        }
        Some(Self { average: sum.checked_div(count)?, longest })
    }
}

/// In ms a tick, of the ticks that were not skipped.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuCost {
    pub average: f64,
    pub longest: f64,
}

impl CpuCost {
    fn of(ticks: impl ExactSizeIterator<Item = f64> + Clone) -> Self {
        let average = ticks.clone().sum::<f64>() / ticks.len().max(1) as f64;
        Self { average, longest: ticks.fold(0.0, f64::max) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotCost {
    pub user: UserId,
    pub name: String,
    /// What its code takes of the machine.
    pub compute: CpuCost,
    /// With the charge for intents.
    pub billed: CpuCost,
    pub timeouts: usize,
    /// Ticks that the bot missed, as its bucket was empty or it did not start.
    pub skipped: usize,
    pub bucket: f64,
    /// Of the bot's `Memory`.
    pub memory_len: usize,
    /// Of the process of a JavaScript bot, where the system tells (Linux).
    pub process_bytes: Option<u64>,
    /// For how long the server does not run it, as it held up the ticks.
    pub rests: Option<Duration>,
}

impl BotCost {
    fn unmeasured(user: &UserState) -> Self {
        Self {
            user: user.id,
            name: user.username.to_string(),
            compute: CpuCost::default(),
            billed: CpuCost::default(),
            timeouts: 0,
            skipped: 0,
            bucket: user.cpu_bucket(),
            memory_len: 0,
            process_bytes: None,
            rests: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Connections {
    /// How many each player has, the most first.
    pub players: Vec<(String, usize)>,
    pub not_signed_in: usize,
}

impl Connections {
    fn of(clients: Vec<Option<UserId>>, name: impl Fn(UserId) -> String) -> Self {
        let mut counts = BTreeMap::new();
        for client in clients {
            *counts.entry(client).or_default() += 1;
        }
        let not_signed_in = counts.remove(&None).unwrap_or_default();
        let named = |(user, count): (Option<UserId>, usize)| Some((name(user?), count));
        let mut players: Vec<_> = counts.into_iter().filter_map(named).collect();
        players.sort_by_key(|&(_, count)| Reverse(count));
        Self { players, not_signed_in }
    }
}

/// Costs are over the last `ticks`; the rest is as of now.
#[derive(Debug, Clone, PartialEq)]
pub struct Performance {
    pub ticks: usize,
    /// From the start of a tick to the start of the next.
    pub period: Option<Timing>,
    pub work: Option<Timing>,
    /// From tick to tick, if there were no pause between them.
    pub shortest_period: Option<Duration>,
    pub phases: Vec<(&'static str, Timing)>,
    /// The most expensive first.
    pub bots: Vec<BotCost>,
    pub rooms: usize,
    pub active_rooms: usize,
    pub game_connections: Connections,
    pub tool_connections: Connections,
    /// How long the disk took for the last save, beside the ticks.
    pub last_save: Option<Duration>,
    pub database_bytes: Option<u64>,
    pub free_disk_bytes: Option<u64>,
    /// These are from the system, where it tells (Linux). Bots in processes of their own are not in
    /// `server_bytes`.
    pub server_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    /// How many threads ran or waited for a CPU in the last minute, on average.
    pub load: Option<f64>,
    pub cpus: usize,
}

impl ServerState {
    #[must_use]
    pub fn performance(&self) -> Performance {
        let last_save_us = self.inner.periodic_save.last_write_us.load(Ordering::Relaxed);
        let database = self.inner.database.as_deref();

        // Nothing else while the world is held: a tick would have to copy it.
        let (mut bots, rooms, active_rooms) = self
            .with_world(|w| {
                let bots: Vec<_> = w.users.values().map(BotCost::unmeasured).collect();
                (bots, w.rooms.len(), w.active_rooms.len())
            })
            .unwrap_or_default();
        let names: BTreeMap<_, _> = bots.iter().map(|b| (b.user, b.name.clone())).collect();
        let connections = |hub: &Mutex<SubscriptionHub>| {
            let clients = hub.lock().map_or_default(|hub| hub.client_users());
            Connections::of(clients, |user| names.get(&user).cloned().unwrap_or_default())
        };

        let log = self.inner.perf.lock().unwrap_or_else(PoisonError::into_inner);
        let ticks = &log.ticks;
        let phases = ticks.back().map_or(&[][..], |t| &t.work);
        let phase = |(i, &(name, _)): (usize, &(&'static str, Duration))| {
            Some((name, Timing::of(ticks.iter().map(|t| t.work[i].1))?))
        };
        let phases = phases.iter().enumerate().filter_map(phase).collect();
        let period = Timing::of(ticks.iter().filter_map(|t| t.period));
        let work = Timing::of(ticks.iter().map(TickCost::total));
        let shortest_period = log.shortest_period();
        bots.retain_mut(|bot| {
            // The rest of a player whose new bot is a `.wasm` holds nothing back.
            bot.rests = self.rest_left(bot.user).filter(|_| !log.ran_last(bot.user));
            log.measure(bot) || bot.rests.is_some()
        });
        let (ticks, processes) = (ticks.len(), log.processes());
        // The next tick waits for the log.
        drop(log);
        for bot in &mut bots {
            bot.process_bytes = processes.get(&bot.user).and_then(|&id| resident_bytes(id));
            let memories = self.inner.user_memories.read();
            bot.memory_len = memories.map_or(0, |m| m.get(&bot.user).map_or(0, Vec::len));
        }
        bots.sort_by(|a, b| b.compute.average.total_cmp(&a.compute.average));
        Performance {
            ticks,
            period,
            work,
            shortest_period,
            phases,
            bots,
            rooms,
            active_rooms,
            game_connections: connections(&self.inner.hubs.game),
            tool_connections: connections(&self.inner.hubs.tools),
            last_save: (last_save_us > 0).then(|| Duration::from_micros(last_save_us)),
            database_bytes: database.and_then(|db| Some(fs::metadata(db).ok()?.len())),
            free_disk_bytes: database.and_then(|db| fs4::available_space(db).ok()),
            server_bytes: resident_bytes(std::process::id()),
            available_bytes: proc_bytes("/proc/meminfo", "MemAvailable:"),
            load: fs::read_to_string("/proc/loadavg")
                .ok()
                .and_then(|load| load.split_whitespace().next()?.parse().ok()),
            cpus: super::cpus(),
        }
    }
}

fn resident_bytes(process: u32) -> Option<u64> {
    proc_bytes(&format!("/proc/{process}/status"), "VmRSS:")
}

fn proc_bytes(file: &str, key: &str) -> Option<u64> {
    let text = fs::read_to_string(file).ok()?;
    let kib = text.lines().find_map(|line| line.strip_prefix(key))?;
    Some(kib.trim().strip_suffix("kB")?.trim_end().parse::<u64>().ok()? * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_are_over_the_newest_ticks() {
        const MS: Duration = Duration::from_millis(1);
        let mut log = PerfLog::default();
        let mut world = overtick_engine::World::new(1);
        world.register_user(UserId(7), "bot");
        let mut bot = BotCost::unmeasured(&world.users[&UserId(7)]);
        assert!(!log.measure(&mut bot));
        let mut tick = |ms: u32, billed_ms, timed_out| {
            let clock = TickClock { work: vec![("bots", MS * ms)], ..TickClock::start() };
            let run = BotRun {
                took: MS * ms,
                compute_ms: billed_ms / 2.0,
                billed_ms,
                timed_out,
                process: None,
            };
            log.record(None, clock, BotRuns::from([(UserId(7), run)]));
        };
        tick(1000, 1000.0, false);
        tick(101, 101.0, true);
        for i in 1..KEPT_TICKS {
            tick(1, if i % 2 == 0 { 0.0 } else { 1.0 }, false);
        }
        assert_eq!(log.ticks.len(), KEPT_TICKS);
        let bots = Timing::of(log.ticks.iter().map(|t| t.work[0].1));
        assert_eq!(bots, Some(Timing { average: 2 * MS, longest: 101 * MS }));
        assert_eq!(log.usual_times(), BTreeMap::from([(UserId(7), 151 * MS / 51)]));
        assert!(log.measure(&mut bot));
        assert_eq!((bot.timeouts, bot.skipped), (1, 49));
        assert_eq!(bot.billed, CpuCost { average: 151.0 / 51.0, longest: 101.0 });
        assert_eq!(bot.compute, CpuCost { average: 75.5 / 51.0, longest: 50.5 });
        assert_eq!(Timing::of(std::iter::empty()), None);
    }

    #[test]
    fn frames_of_the_game_count_as_often_as_they_go_out() {
        const MS: Duration = Duration::from_millis(1);
        let shortest = |own: u32, frames: u32, every: usize| {
            let mut log = PerfLog::default();
            for i in 0_usize..20 {
                let game_frames = i.is_multiple_of(every).then_some(MS * frames);
                let work = vec![("bots", MS * own), ("sending", game_frames.unwrap_or_default())];
                let clock = TickClock { game_frames, work, ..TickClock::start() };
                log.record(None, clock, BotRuns::new());
            }
            log.shortest_period().unwrap().as_secs_f64() * 1000.0
        };
        // Of each 200 ms, 20 are for the frames: 180 are left for ticks of 30 ms.
        for every in [1, 6] {
            assert!((shortest(30, 20, every) - 200.0 / 6.0).abs() < 1e-3);
        }
        assert!((shortest(190, 30, 1) - 220.0).abs() < 1e-3, "every tick has frames");
        assert!((shortest(30, 250, 1) - 280.0).abs() < 1e-3);
        assert_eq!(PerfLog::default().shortest_period(), None);
        let world = overtick_engine::World::new(1);
        let state = ServerState::new(world, None, crate::ServerConfig::default()).unwrap();
        state.step_once();
        assert!(state.inner.perf.lock().unwrap().ticks[0].game_frames.is_some());
    }
}
