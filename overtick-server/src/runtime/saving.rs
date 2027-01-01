use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use overtick_types::{RoomName, UserId};
use simd_json::{OwnedValue as Value, prelude::*};

use super::{ServerState, extend_set, take_set};
use crate::persistence::{
    EncodedSave, NewAccount, PersistedUserExtras, StorageError, WorldSave, WorldStore,
};

/// Ticks can be so short that a healthy disk is late, but never this late.
const STUCK: Duration = Duration::from_secs(10);

/// The periodic save. A tick only encodes it: a thread writes it, as a disk takes several ticks
/// to confirm one.
#[derive(Default)]
pub(super) struct PeriodicSave {
    /// Set and taken only with the store locked, so that no later save is written before it.
    pending: Mutex<Option<PendingSave>>,
    /// Since when the last one, still being written, has kept back the next.
    overdue: Mutex<Option<Instant>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    /// A backup takes as long as the file is large, and keeps back the saves meanwhile.
    pub(super) is_copying: AtomicBool,
    pub(super) is_failing: AtomicBool,
    /// Zero before the first.
    pub(super) last_write_us: AtomicU64,
}

struct PendingSave {
    time: u32,
    save: EncodedSave,
    marks: UnsavedMarks,
}

/// What a save took off the lists of what to save, to go back there if it fails.
struct UnsavedMarks {
    rooms: BTreeSet<RoomName>,
    memories: BTreeSet<UserId>,
    segments: BTreeSet<UserId>,
    extras: bool,
}

impl ServerState {
    /// Returns once everything is on the disk, the periodic save included.
    pub fn flush_snapshot(&self) -> Result<(), StorageError> {
        let Some(ref store) = self.inner.store else {
            return Ok(());
        };
        // Its thread holds the state, and with it the file, a moment longer than the lock.
        let writer = self.inner.periodic_save.writer.lock().map_or(None, |mut w| w.take());
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        let mut db = store.lock().map_err(|_| StorageError::LockPoisoned)?;
        self.save_or_reopen(&mut db, None)
    }

    pub(super) fn save_or_reopen(
        &self,
        db: &mut WorldStore,
        account: Option<&NewAccount<'_>>,
    ) -> Result<(), StorageError> {
        self.write_pending(db);
        let save = self.take_unsaved()?;
        self.write_save(db, save, account)
    }

    pub(super) fn save_on_tick(&self, time: u32) {
        let interval = self.inner.config.snapshot_interval;
        let is_overdue = || self.inner.periodic_save.overdue.lock().is_ok_and(|o| o.is_some());
        if interval > 0 && (time.is_multiple_of(interval) || is_overdue()) {
            self.save_in_background();
        }
    }

    /// Later if the store is busy, mostly with the last save.
    pub(super) fn save_in_background(&self) {
        let is_begun = self.try_save_in_background();
        let Ok(mut overdue) = self.inner.periodic_save.overdue.lock() else {
            return;
        };
        if is_begun {
            *overdue = None;
        } else if self.inner.periodic_save.is_copying.load(Ordering::Relaxed) {
            *overdue = Some(Instant::now());
        } else if overdue.get_or_insert_with(Instant::now).elapsed() > STUCK {
            self.report_save(self.time(), Err("the disk is still busy with the last save"));
        }
    }

    fn try_save_in_background(&self) -> bool {
        let Some(ref store) = self.inner.store else {
            return true;
        };
        {
            let Ok(_store) = store.try_lock() else {
                return false;
            };
            let Ok(mut pending) = self.inner.periodic_save.pending.lock() else {
                return false;
            };
            if pending.is_some() {
                return false;
            }
            match self.take_unsaved() {
                Ok(save) => *pending = Some(save),
                Err(e) => {
                    self.report_save(self.time(), Err(e));
                    return true;
                }
            }
        }
        let Ok(mut writer) = self.inner.periodic_save.writer.lock() else {
            return true;
        };
        // Joined by the next one, for `flush_snapshot` to wait for both. The tick must not: it may
        // have found nothing left to write, and write this save.
        let (state, last) = (self.clone(), writer.take());
        let thread = thread::Builder::new().name("world-save".to_owned()).spawn(move || {
            state.lock_and_write_pending();
            if let Some(last) = last {
                let _ = last.join();
            }
        });
        match thread {
            Ok(thread) => *writer = Some(thread),
            Err(_) => self.lock_and_write_pending(),
        }
        true
    }

    fn lock_and_write_pending(&self) {
        if let Some(Ok(mut db)) = self.inner.store.as_ref().map(Mutex::lock) {
            self.write_pending(&mut db);
        }
    }

    fn write_pending(&self, db: &mut WorldStore) {
        let pending = self.inner.periodic_save.pending.lock().map_or(None, |mut p| p.take());
        if let Some(pending) = pending {
            let (time, start) = (pending.time, Instant::now());
            let saved = self.write_save(db, pending, None);
            if saved.is_ok() {
                let took = start.elapsed().as_micros() as u64;
                self.inner.periodic_save.last_write_us.store(took, Ordering::Relaxed);
            }
            self.report_save(time, saved);
        }
    }

    /// Reports the first failure and the recovery; what a failed save left out stays queued.
    fn report_save(&self, time: u32, result: Result<(), impl Display>) {
        let is_failing = &self.inner.periodic_save.is_failing;
        let was_failing = is_failing.swap(result.is_err(), Ordering::Relaxed);
        match result {
            Err(e) if !was_failing => eprintln!(
                "SAVE FAILED at tick {time}: {e}. Progress since the last save is lost if the server stops; retrying."
            ),
            Ok(()) if was_failing => eprintln!("Saving works again at tick {time}."),
            _ => {}
        }
    }

    /// Only with the store locked: a save taken later must not be written earlier.
    fn take_unsaved(&self) -> Result<PendingSave, StorageError> {
        let already_persisted = self.inner.persisted_once.load(Ordering::Relaxed);
        // The copy and the marks of what to save from it are taken under one lock: a change in
        // between would count as saved without being in the copy.
        let (world, marks, memories, segments) = {
            let world = self.inner.world.hold().map_err(|_| StorageError::LockPoisoned)?;
            let unsaved = &self.inner.segments;
            let marks = UnsavedMarks {
                rooms: take_set(&self.inner.dirty_rooms),
                memories: take_set(&self.inner.dirty_memories),
                segments: unsaved
                    .write()
                    .map_or_default(|mut s| s.take_unsaved(!already_persisted)),
                extras: self.inner.extras_dirty.swap(false, Ordering::Relaxed),
            };
            let memories = self.collect_memories_to_write(already_persisted, &marks.memories);
            // Locked for one player at a time: requests go on while many are encoded.
            let encode = |&user| {
                let bytes = postcard::to_allocvec(unsaved.read().ok()?.of(user)?);
                Some(bytes.map(|bytes| (user, bytes)))
            };
            let segments: Result<_, _> = marks.segments.iter().filter_map(encode).collect();
            (Arc::clone(&world), marks, memories, segments)
        };
        let extras = (marks.extras || !already_persisted).then(|| self.snapshot_extras());
        let save = segments.map_err(StorageError::from).and_then(|segments| {
            let dirty_rooms = already_persisted.then_some(&marks.rooms);
            let extras = extras.as_ref();
            let start = self.inner.start.as_ref();
            WorldSave { world: &world, start, dirty_rooms, memories, segments, extras }.encode()
        });
        match save {
            Ok(save) => Ok(PendingSave { time: world.time, save, marks }),
            Err(e) => {
                self.mark_again(marks);
                Err(e)
            }
        }
    }

    fn write_save(
        &self,
        db: &mut WorldStore,
        PendingSave { save, marks, .. }: PendingSave,
        account: Option<&NewAccount<'_>>,
    ) -> Result<(), StorageError> {
        let saved = db.save_atomic(&save, account).or_else(|_| {
            db.reopen()?;
            db.save_atomic(&save, account)
        });
        if saved.is_ok() {
            self.inner.persisted_once.store(true, Ordering::Relaxed);
        } else {
            self.mark_again(marks);
        }
        saved
    }

    fn mark_again(&self, marks: UnsavedMarks) {
        extend_set(&self.inner.dirty_rooms, marks.rooms);
        extend_set(&self.inner.dirty_memories, marks.memories);
        if let Ok(mut unsaved) = self.inner.segments.write() {
            unsaved.mark_unsaved(marks.segments);
        }
        self.inner.extras_dirty.fetch_or(marks.extras, Ordering::Relaxed);
    }

    fn snapshot_extras(&self) -> PersistedUserExtras {
        let encode_all = |lock: &RwLock<BTreeMap<UserId, Value>>| {
            lock.read().map_or_default(|m| m.iter().map(|(&u, v)| (u, v.encode())).collect())
        };
        PersistedUserExtras {
            badges: encode_all(&self.inner.user_badges),
            notify_prefs: encode_all(&self.inner.user_notify_prefs),
            branch_timestamps: self
                .inner
                .branch_timestamps
                .read()
                .map_or_default(|m| m.iter().map(|((u, b), &t)| (*u, b.clone(), t)).collect()),
            messages: self.inner.messages.lock().map_or_default(|m| m.clone()),
            next_message_seq: self.inner.next_message_seq.load(Ordering::Relaxed),
        }
    }

    fn collect_memories_to_write(
        &self,
        already_persisted: bool,
        dirty: &BTreeSet<UserId>,
    ) -> BTreeMap<UserId, Vec<u8>> {
        self.inner.user_memories.read().map_or_default(|m| {
            if already_persisted {
                dirty.iter().filter_map(|uid| m.get(uid).map(|v| (*uid, v.clone()))).collect()
            } else {
                m.clone()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use overtick_engine::World;

    use super::*;
    use crate::runtime::ServerConfig;

    fn saved_every(snapshot_interval: u32, name: &str) -> (PathBuf, ServerState) {
        let db = std::env::temp_dir().join(format!("overtick-{name}-{}.redb", std::process::id()));
        let config = ServerConfig { snapshot_interval, ..ServerConfig::default() };
        let store = WorldStore::open(&db).unwrap();
        (db, ServerState::new(World::new(1), Some(store), config).unwrap())
    }

    fn wait_for_the_thread(state: &ServerState) {
        let writer = state.inner.periodic_save.writer.lock().unwrap().take();
        writer.unwrap().join().unwrap();
    }

    #[test]
    fn ticks_go_on_while_the_disk_is_busy() {
        let (db, state) = saved_every(6, "busy");
        let store = state.inner.store.as_ref().unwrap();
        let disk = store.lock().unwrap();
        let times: Vec<u32> = (0..6).map(|_| state.step_once()).collect();
        assert_eq!(times, [2, 3, 4, 5, 6, 7]);
        drop(disk);
        assert_eq!(state.step_once(), 8);
        wait_for_the_thread(&state);
        assert_eq!(store.lock().unwrap().load_world().unwrap().unwrap().time, 8);
        std::fs::remove_file(&db).unwrap();
    }

    #[test]
    fn only_a_backup_may_keep_the_disk_busy_for_long() {
        let (db, state) = saved_every(1, "copying");
        let store = state.inner.store.as_ref().unwrap();
        let disk = store.lock().unwrap();
        let save = &state.inner.periodic_save;
        let long_ago = Instant::now().checked_sub(2 * STUCK).unwrap();
        for is_copying in [true, false] {
            save.is_copying.store(is_copying, Ordering::Relaxed);
            *save.overdue.lock().unwrap() = Some(long_ago);
            state.step_once();
            assert_eq!(state.is_save_failing(), !is_copying);
        }
        drop(disk);
        std::fs::remove_file(&db).unwrap();
    }

    #[test]
    fn an_account_is_saved_after_the_disk_failed_once() {
        let (db, state) = saved_every(0, "reopen");
        let fails_once = std::cell::Cell::new(true);
        let save = |db: &WorldStore| {
            if fails_once.replace(false) {
                Err(StorageError::LockPoisoned)
            } else {
                db.save_email("a@b.cd", UserId(7))
            }
        };
        state.with_store(save).unwrap();
        drop(state);
        let emails = WorldStore::open(&db).unwrap().list_emails().unwrap();
        assert_eq!(emails, [("a@b.cd".to_owned(), UserId(7))]);
        std::fs::remove_file(&db).unwrap();
    }

    #[test]
    fn a_save_waiting_for_its_thread_does_not_undo_a_later_one() {
        let (db, state) = saved_every(0, "order");
        let user = UserId(10);
        state.flush_snapshot().unwrap();
        state.set_user_segment(user, 1, Some("old".into())).unwrap();
        *state.inner.periodic_save.pending.lock().unwrap() = Some(state.take_unsaved().unwrap());
        state.set_user_segment(user, 1, Some("new".into())).unwrap();
        state.register_or_signin("alice").unwrap();
        state.lock_and_write_pending();
        drop(state);
        let saved = WorldStore::open(&db).unwrap().list_user_segments().unwrap();
        assert_eq!(saved[0].1.segments[&1], "new");
        std::fs::remove_file(&db).unwrap();
    }

    #[test]
    fn what_a_failed_save_took_is_saved_later() {
        let (db, state) = saved_every(1, "fail");
        let dir = db.with_extension("dir");
        state.flush_snapshot().unwrap();
        // `reopen` finds a directory in the place of the file.
        std::fs::rename(&db, &dir).unwrap();
        std::fs::create_dir(&db).unwrap();
        assert!(state.inner.store.as_ref().unwrap().lock().unwrap().reopen().is_err());
        state.set_user_segment(UserId(10), 1, Some("kept".into())).unwrap();
        state.step_once();
        wait_for_the_thread(&state);
        assert!(state.is_save_failing());
        std::fs::remove_dir(&db).unwrap();
        std::fs::rename(&dir, &db).unwrap();
        state.step_once();
        state.flush_snapshot().unwrap();
        assert!(!state.is_save_failing());
        drop(state);
        let saved = WorldStore::open(&db).unwrap().list_user_segments().unwrap();
        assert_eq!(saved[0].1.segments[&1], "kept");
        std::fs::remove_file(&db).unwrap();
    }
}
