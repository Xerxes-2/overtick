use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

use overtick_engine::{Room, World};
use overtick_types::RoomName;
use rayon::prelude::*;
use simd_json::{OwnedValue as Value, owned::Object as Map, prelude::Writable};

use crate::{
    diff::RoomReplay,
    gzip::{gunzip, gzip},
    history_archive::{self, HistoryArchive, HistoryConfig},
};

/// Official `historyChunkSize`.
pub(crate) const HISTORY_CHUNK_SIZE: u32 = 20;
/// A chunk takes 1 to 5 KB, so this is an hour or two of a 4x4 map at a tick a second.
const MAX_PACKED_BYTES: usize = 64 * 1024 * 1024;

type ChunkKey = (u32, RoomName);
/// One entry a tick from the chunk's base; `None` where the room stayed as it was.
type Snapshots = Vec<Option<Room>>;

/// Room replays. A tick only copies the rooms that changed: a thread turns finished chunks into
/// JSON, which costs many times as much.
pub(crate) struct RoomHistory {
    chunks: Arc<Mutex<Chunks>>,
    packer: Mutex<Option<Packer>>,
    dir: Option<PathBuf>,
}

struct Packer {
    finished: SyncSender<Vec<ChunkKey>>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct Chunks {
    recorded: BTreeMap<ChunkKey, Arc<Snapshots>>,
    packed: BTreeMap<ChunkKey, Vec<u8>>,
    packed_bytes: usize,
}

impl RoomHistory {
    pub(crate) fn start(config: Option<HistoryConfig>) -> io::Result<Self> {
        let dir = config.as_ref().map(|c| c.dir.clone());
        let archive = config.map(HistoryArchive::open).transpose()?;
        let chunks = Arc::new(Mutex::new(Chunks::default()));
        // Ticks faster than the packing wait for it instead of piling up snapshots.
        let (finished, inbox) = sync_channel(1);
        let shared = Arc::clone(&chunks);
        let thread = thread::Builder::new()
            .name("room-history".to_owned())
            .spawn(move || pack_finished(&shared, archive, &inbox))?;
        Ok(Self { chunks, packer: Mutex::new(Some(Packer { finished, thread })), dir })
    }

    /// Official `history.upload` needs the full snapshot at the base and stops at the first
    /// missing tick, so a chunk only grows from its base without gaps. The finished ones are to
    /// [`Self::pack`].
    #[must_use]
    pub(crate) fn record(&self, world: &World, rooms: &BTreeSet<RoomName>) -> Vec<ChunkKey> {
        let offset = world.time % HISTORY_CHUNK_SIZE;
        let base = world.time - offset;
        let Ok(mut chunks) = self.chunks.lock() else {
            return Vec::new();
        };
        let offset = offset as usize;
        let copies: Vec<_> = rooms
            .par_iter()
            .filter_map(|&name| {
                let (key, room) = ((base, name), world.rooms.get(&name)?);
                Some((key, chunks.is_change(key, offset, room).then(|| room.clone())))
            })
            .collect();
        for (key, copy) in copies {
            chunks.record_room(key, offset, copy);
        }
        if offset == 0 { chunks.recorded_before(base) } else { Vec::new() }
    }

    pub(crate) fn pack(&self, finished: Vec<ChunkKey>) {
        if !finished.is_empty()
            && let Ok(packer) = self.packer.lock()
            && let Some(packer) = packer.as_ref()
        {
            let _ = packer.finished.send(finished);
        }
    }

    /// Packs what is left, the chunk still growing included, as the server stops.
    pub(crate) fn finish(&self) {
        let left = self.chunks.lock().map_or_default(|c| c.recorded_before(u32::MAX));
        self.pack(left);
        if let Ok(mut packer) = self.packer.lock()
            && let Some(Packer { finished, thread }) = packer.take()
        {
            drop(finished);
            let _ = thread.join();
        }
    }

    /// The chunk's `ticks`, each keyed by its number.
    pub(crate) fn ticks(&self, room: RoomName, base: u32) -> Option<Value> {
        let key = (base, room);
        let (recorded, packed) = {
            let chunks = self.chunks.lock().ok()?;
            (chunks.recorded.get(&key).cloned(), chunks.packed.get(&key).cloned())
        };
        if let Some(snapshots) = recorded {
            return Some(render(base, &snapshots));
        }
        let packed = packed.or_else(|| history_archive::load(self.dir.as_deref()?, base, room))?;
        simd_json::to_owned_value(&mut gunzip(&packed).ok()?).ok()
    }
}

impl Chunks {
    fn is_change(&self, key: ChunkKey, offset: usize, room: &Room) -> bool {
        let snapshots = || self.recorded.get(&key).filter(|s| s.len() == offset);
        let last = || snapshots()?.iter().rev().flatten().next();
        offset == 0 || last().is_some_and(|last| last != room)
    }

    fn record_room(&mut self, key: ChunkKey, offset: usize, copy: Option<Room>) {
        if offset == 0 {
            self.recorded.insert(key, Arc::new(vec![copy]));
        } else if let Some(snapshots) = self.recorded.get_mut(&key).filter(|s| s.len() == offset) {
            Arc::make_mut(snapshots).push(copy);
        }
    }

    fn recorded_before(&self, base: u32) -> Vec<ChunkKey> {
        self.recorded.keys().copied().take_while(|&(b, _)| b < base).collect()
    }

    fn pack(&mut self, key: ChunkKey, bytes: Vec<u8>) {
        self.recorded.remove(&key);
        self.packed_bytes += bytes.len();
        self.packed.insert(key, bytes);
        while self.packed_bytes > MAX_PACKED_BYTES
            && let Some((_, oldest)) = self.packed.pop_first()
        {
            self.packed_bytes -= oldest.len();
        }
    }
}

fn pack_finished(
    chunks: &Mutex<Chunks>,
    mut archive: Option<HistoryArchive>,
    inbox: &Receiver<Vec<ChunkKey>>,
) {
    for batch in inbox {
        for keys in batch.chunk_by(|a, b| a.0 == b.0) {
            let packed: Vec<_> = keys.iter().filter_map(|&key| pack_chunk(chunks, key)).collect();
            if let Some(archive) = archive.as_mut()
                && !packed.is_empty()
            {
                archive.save(keys[0].0, &packed);
            }
        }
    }
}

/// `None` when an earlier batch already named the chunk.
fn pack_chunk(chunks: &Mutex<Chunks>, key: ChunkKey) -> Option<(RoomName, Vec<u8>)> {
    let snapshots = chunks.lock().ok()?.recorded.get(&key).cloned()?;
    let bytes = gzip(render(key.0, &snapshots).encode().as_bytes());
    chunks.lock().ok()?.pack(key, bytes.clone());
    Some((key.1, bytes))
}

fn render(base: u32, snapshots: &Snapshots) -> Value {
    let mut replay = RoomReplay::default();
    let mut ticks = Map::new();
    for (time, snapshot) in (base..).zip(snapshots) {
        let changes = snapshot.as_ref().map_or_else(Map::new, |room| replay.advance(room));
        ticks.insert(time.to_string(), Value::from(changes));
    }
    Value::from(ticks)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use overtick_types::{Creep, ObjId, Pos, RoomState, Terrain, UserId};
    use simd_json::prelude::*;

    use super::*;

    const ROOMS: i16 = 300;

    /// Every room's creep steps on odd ticks only.
    fn world_at(time: u32) -> World {
        let mut world = World::new(time);
        for x in 0..ROOMS {
            let mut room = RoomState::empty(RoomName::from_coords(x, 0), Terrain::plain());
            let id = ObjId::from_u64(u64::from(x.cast_unsigned()) + 1);
            let pos = Pos::new(5 + (time % 40).div_ceil(2) as u8, 5).unwrap();
            room.creeps.push(Creep::new(id, "c", UserId(1), pos, &[]));
            world.insert_room(room);
        }
        world
    }

    #[test]
    fn a_large_world_keeps_finished_chunks_of_every_room() {
        let history = RoomHistory::start(None).unwrap();
        let rooms: BTreeSet<RoomName> = (0..ROOMS).map(|x| RoomName::from_coords(x, 0)).collect();
        let (first, last) = (*rooms.first().unwrap(), *rooms.last().unwrap());
        history.pack(history.record(&world_at(19), &rooms));
        for time in 20..=60 {
            history.pack(history.record(&world_at(time), &rooms));
        }
        while history.chunks.lock().unwrap().packed.len() < 2 * rooms.len() {
            thread::sleep(Duration::from_millis(1));
        }

        assert!(history.ticks(first, 0).is_none(), "tick 0 is missing");
        for room in [first, last] {
            let ticks = history.ticks(room, 20).unwrap();
            let id = world_at(0).rooms[&room].creeps[0].id.to_string();
            assert_eq!(ticks.as_object().unwrap().len(), 20);
            assert_eq!(ticks["20"][id.as_str()]["x"], 15);
            assert_eq!(ticks["21"][id.as_str()], simd_json::json!({ "x": 16 }));
            assert_eq!(ticks["22"], Value::object());
            assert_eq!(history.ticks(room, 40).unwrap().as_object().unwrap().len(), 20);
            assert_eq!(history.ticks(room, 60).unwrap().as_object().unwrap().len(), 1);
        }
    }

    #[test]
    fn a_chunk_ends_at_the_first_missing_tick() {
        let history = RoomHistory::start(None).unwrap();
        let room = RoomName::from_coords(0, 0);
        let rooms = BTreeSet::from([room]);
        for time in [20, 21, 23, 24] {
            history.pack(history.record(&world_at(time), &rooms));
        }
        assert_eq!(history.ticks(room, 20).unwrap().as_object().unwrap().len(), 2);
    }

    #[test]
    fn a_restarted_server_serves_old_replays_from_disk() {
        let dir = std::env::temp_dir().join(format!("overtick-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = |keep_ticks| Some(HistoryConfig { dir: dir.clone(), keep_ticks });
        let rooms: BTreeSet<RoomName> = (0..3).map(|x| RoomName::from_coords(x, -1)).collect();
        let mut expected = Vec::new();
        let first = RoomHistory::start(config(None)).unwrap();
        for time in 20..=45 {
            let mut world = world_at(time);
            for x in 0..3 {
                let mut room = world.rooms[&RoomName::from_coords(x, 0)].clone();
                room.state.name = RoomName::from_coords(x, -1);
                world.rooms.insert(room.name, room);
            }
            first.pack(first.record(&world, &rooms));
        }
        for &room in &rooms {
            expected.push((first.ticks(room, 20).unwrap(), first.ticks(room, 40).unwrap()));
        }
        first.finish();

        let second = RoomHistory::start(config(None)).unwrap();
        for (&room, (whole, cut_short)) in rooms.iter().zip(&expected) {
            assert_eq!(second.ticks(room, 20).as_ref(), Some(whole));
            assert_eq!(second.ticks(room, 40).as_ref(), Some(cut_short));
        }
        assert!(second.ticks(RoomName::from_coords(9, 9), 20).is_none());
        assert!(second.ticks(RoomName::from_coords(0, -1), 60).is_none());

        let pruning = RoomHistory::start(config(Some(20))).unwrap();
        pruning.pack(pruning.record(&world_at(60), &BTreeSet::from([RoomName::from_coords(0, 0)])));
        pruning.finish();
        assert!(second.ticks(RoomName::from_coords(0, -1), 20).is_none());
        assert!(second.ticks(RoomName::from_coords(0, -1), 40).is_some());
        assert!(second.ticks(RoomName::from_coords(0, 0), 60).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
