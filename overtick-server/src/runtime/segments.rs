use std::collections::{BTreeMap, BTreeSet};

use overtick_engine::World;
use overtick_runtime_v8::ForeignSegment;
use overtick_types::{BotOutput, UserId};

use crate::persistence::PersistedUserSegments;

#[derive(Debug, Default)]
pub(super) struct Segments {
    players: BTreeMap<UserId, PersistedUserSegments>,
    unsaved: BTreeSet<UserId>,
    /// Written over HTTP since this tick's bots started; they win over the bots' saves.
    http_writes: BTreeSet<(UserId, u8)>,
    /// The same, for the JS bots to hear of before they run: they keep their own copy.
    unsynced: BTreeSet<(UserId, u8)>,
}

/// What a bot asked of `RawMemory` segments in one tick.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SegmentCalls {
    written: BTreeMap<u8, String>,
    active: Option<Vec<u8>>,
    public: Option<Vec<u8>>,
    default_public: Option<Option<u8>>,
    foreign: Option<(String, Option<u8>)>,
}

impl SegmentCalls {
    pub(super) fn take(out: &mut BotOutput) -> Self {
        Self {
            written: std::mem::take(&mut out.segments),
            active: out.active_segments.take(),
            public: out.public_segments.take(),
            default_public: out.default_public_segment.take(),
            foreign: out.foreign_request.take(),
        }
    }
}

impl Segments {
    pub(super) fn new(saved: Vec<(UserId, PersistedUserSegments)>) -> Self {
        Self { players: saved.into_iter().collect(), ..Self::default() }
    }

    pub(super) fn of(&self, user: UserId) -> Option<&PersistedUserSegments> {
        self.players.get(&user)
    }

    pub(super) fn active_of(&self, user: UserId) -> BTreeMap<u8, String> {
        self.of(user).map_or_default(|own| {
            let data = |id| own.segments.get(id).cloned().unwrap_or_default();
            own.active_segments.iter().map(|id| (*id, data(id))).collect()
        })
    }

    pub(super) fn foreign_for(&self, world: &World, requester: UserId) -> Option<ForeignSegment> {
        let (username, requested) = self.of(requester)?.foreign_request.as_ref()?;
        let owner = self.of(world.users.values().find(|u| u.username == *username)?.id)?;
        let is_public = |id| owner.public_segments.contains(&id);
        let id = overtick_rules::foreign_segment_id(
            *requested,
            owner.default_public_segment,
            is_public,
        )?;
        let data = owner.segments.get(&id).cloned();
        Some(ForeignSegment { username: username.clone(), id, data })
    }

    pub(super) fn write_from_http(&mut self, user: UserId, id: u8, data: Option<String>) {
        let own = &mut self.players.entry(user).or_default().segments;
        match data {
            Some(data) => own.insert(id, data),
            None => own.remove(&id),
        };
        self.http_writes.insert((user, id));
        self.unsynced.insert((user, id));
        self.unsaved.insert(user);
    }

    pub(super) fn forget_http_writes(&mut self) {
        self.http_writes.clear();
    }

    pub(super) fn take_unsynced(&mut self) -> BTreeSet<(UserId, u8)> {
        std::mem::take(&mut self.unsynced)
    }

    pub(super) fn apply(&mut self, calls: BTreeMap<UserId, SegmentCalls>) {
        for (user, calls) in calls {
            let own = self.players.entry(user).or_default();
            let mut written = calls.written;
            written.retain(|&id, data| {
                !self.http_writes.contains(&(user, id)) && own.segments.get(&id) != Some(data)
            });
            // A loaded segment without data is written on every tick.
            let is_only_written = calls.active.is_none()
                && calls.public.is_none()
                && calls.default_public.is_none()
                && calls.foreign.is_none();
            if is_only_written && written.is_empty() {
                continue;
            }
            own.segments.extend(written);
            if let Some(ids) = calls.active {
                own.active_segments = ids;
            }
            if let Some(ids) = calls.public {
                own.public_segments = ids.into_iter().collect();
            }
            if let Some(id) = calls.default_public {
                own.default_public_segment = id;
            }
            if let Some(request) = calls.foreign {
                own.foreign_request = Some(request).filter(|(username, _)| !username.is_empty());
            }
            self.unsaved.insert(user);
        }
    }

    pub(super) fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    /// Whom to save; they go back to `mark_unsaved` if that fails.
    pub(super) fn take_unsaved(&mut self, all: bool) -> BTreeSet<UserId> {
        let unsaved = std::mem::take(&mut self.unsaved);
        if all { self.players.keys().copied().collect() } else { unsaved }
    }

    pub(super) fn mark_unsaved(&mut self, users: impl IntoIterator<Item = UserId>) {
        self.unsaved.extend(users);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: UserId = UserId(10);
    const BOB: UserId = UserId(11);

    fn tick(segments: &mut Segments, user: UserId, calls: SegmentCalls) {
        segments.apply(BTreeMap::from([(user, calls)]));
    }

    fn written(id: u8, data: &str) -> SegmentCalls {
        SegmentCalls { written: BTreeMap::from([(id, data.to_owned())]), ..SegmentCalls::default() }
    }

    #[test]
    fn a_write_over_http_wins_over_the_bots_of_that_tick_only() {
        let mut segments = Segments::default();
        tick(&mut segments, ALICE, written(2, "kept"));
        segments.write_from_http(ALICE, 1, Some("player".into()));
        assert_eq!(segments.take_unsynced(), [(ALICE, 1)].into());
        assert!(segments.take_unsynced().is_empty());
        tick(&mut segments, ALICE, written(1, "bot"));
        let own = &segments.of(ALICE).unwrap().segments;
        assert_eq!((own[&1].as_str(), own[&2].as_str()), ("player", "kept"));
        segments.forget_http_writes();
        tick(&mut segments, ALICE, written(1, "bot"));
        assert_eq!(segments.of(ALICE).unwrap().segments[&1], "bot");
    }

    #[test]
    fn a_save_takes_what_changed_and_the_first_one_everything() {
        let mut segments = Segments::new(vec![(ALICE, PersistedUserSegments::default())]);
        assert!(!segments.has_unsaved());
        tick(&mut segments, BOB, written(1, "x"));
        assert_eq!(segments.take_unsaved(false), [BOB].into());
        assert!(!segments.has_unsaved());
        assert_eq!(segments.take_unsaved(true), [ALICE, BOB].into());
    }

    #[test]
    fn a_foreign_segment_is_seen_while_it_is_public_and_asked_for() {
        let mut world = World::new(1);
        world.register_user(ALICE, "alice");
        let mut segments = Segments::default();
        tick(&mut segments, ALICE, written(3, "news"));
        let ask = |name: &str| SegmentCalls {
            foreign: Some((name.to_owned(), None)),
            ..SegmentCalls::default()
        };
        tick(&mut segments, BOB, ask("alice"));
        assert_eq!(segments.foreign_for(&world, BOB), None);
        let share =
            SegmentCalls { public: Some(vec![3]), default_public: Some(Some(3)), ..written(4, "") };
        tick(&mut segments, ALICE, share);
        assert_eq!(segments.foreign_for(&world, BOB).unwrap().data.unwrap(), "news");
        tick(&mut segments, ALICE, SegmentCalls { public: Some(vec![5]), ..written(4, "") });
        let unwritten = SegmentCalls { foreign: Some(("alice".to_owned(), Some(5))), ..ask("") };
        tick(&mut segments, BOB, unwritten);
        assert_eq!(segments.foreign_for(&world, BOB).unwrap().data, None);
        tick(&mut segments, BOB, ask(""));
        assert_eq!(segments.of(BOB).unwrap().foreign_request, None);
    }
}
