use std::{
    fs, io,
    path::{Path, PathBuf},
};

use overtick_types::RoomName;

/// Room replays on disk; without it only the latest stay, in memory.
#[derive(Debug, Clone)]
pub struct HistoryConfig {
    pub dir: PathBuf,
    /// Deletes replays from more ticks ago than this; `None` keeps them all.
    pub keep_ticks: Option<u32>,
}

/// Replays never take the space the world itself needs to be saved.
const MIN_FREE_BYTES: u64 = 1024 * 1024 * 1024;
const TICKS_PER_DIR: u32 = 100_000;
const EXTENSION: &str = "rooms";

/// Holds one file for every chunk of ticks, with all its rooms: a file for each room would waste
/// most of its disk block. A room is `wx`, `wy` and a length, then that many bytes of gzip.
pub(crate) struct HistoryArchive {
    config: HistoryConfig,
    failing: bool,
}

impl HistoryArchive {
    pub(crate) fn open(config: HistoryConfig) -> io::Result<Self> {
        fs::create_dir_all(&config.dir).map_err(|e| {
            io::Error::new(e.kind(), format!("no replays in {}: {e}", config.dir.display()))
        })?;
        Ok(Self { config, failing: false })
    }

    /// Reports the first failure and the recovery, as saving the world does.
    pub(crate) fn save(&mut self, base: u32, rooms: &[(RoomName, Vec<u8>)]) {
        let result = self.try_save(base, rooms);
        let was_failing = std::mem::replace(&mut self.failing, result.is_err());
        match result {
            Err(e) if !was_failing => eprintln!(
                "REPLAYS ARE NOT SAVED from tick {base}: {e}. The world still is; retrying."
            ),
            Ok(()) if was_failing => eprintln!("Saving replays works again at tick {base}."),
            _ => {}
        }
    }

    fn try_save(&self, base: u32, rooms: &[(RoomName, Vec<u8>)]) -> io::Result<()> {
        self.prune(base)?;
        if fs4::available_space(&self.config.dir)? < MIN_FREE_BYTES {
            return Err(io::Error::other("less than 1 GiB of disk is free"));
        }
        let path = chunk_path(&self.config.dir, base);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let unfinished = path.with_extension("tmp");
        fs::write(&unfinished, encode(rooms)?)?;
        fs::rename(&unfinished, &path)
    }

    fn prune(&self, newest: u32) -> io::Result<()> {
        let cutoff = self.config.keep_ticks.map_or(0, |keep| newest.saturating_sub(keep));
        for (number, dir) in numbered(&self.config.dir, None)? {
            if number.saturating_mul(TICKS_PER_DIR) >= cutoff {
                break;
            }
            for (base, file) in numbered(&dir, Some(EXTENSION))? {
                if base >= cutoff {
                    return Ok(());
                }
                fs::remove_file(file)?;
            }
            // Fails, as it should, on a directory that holds anything else.
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }
}

/// Moves every replay to `dir/name`, for the ticks to start again. A server can then have that as
/// its directory.
pub(crate) fn set_aside(dir: &Path, name: &str) -> io::Result<()> {
    let to = dir.join(name);
    fs::create_dir(&to)?;
    move_all(dir, &to)
}

/// Undoes [`set_aside`], also one that failed midway.
pub(crate) fn put_back(dir: &Path, name: &str) -> io::Result<()> {
    let from = dir.join(name);
    move_all(&from, dir)?;
    fs::remove_dir(from)
}

fn move_all(from: &Path, to: &Path) -> io::Result<()> {
    for (number, path) in numbered(from, None)? {
        fs::rename(path, to.join(number.to_string()))?;
    }
    Ok(())
}

pub(crate) fn load(dir: &Path, base: u32, room: RoomName) -> Option<Vec<u8>> {
    let bytes = fs::read(chunk_path(dir, base)).ok()?;
    let mut rest = bytes.as_slice();
    loop {
        let (wx, tail) = rest.split_first_chunk()?;
        let (wy, tail) = tail.split_first_chunk()?;
        let (len, tail) = tail.split_first_chunk()?;
        let (chunk, tail) = tail.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        if (i16::from_le_bytes(*wx), i16::from_le_bytes(*wy)) == (room.wx, room.wy) {
            return Some(chunk.to_vec());
        }
        rest = tail;
    }
}

fn encode(rooms: &[(RoomName, Vec<u8>)]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for (room, chunk) in rooms {
        let len = u32::try_from(chunk.len()).map_err(io::Error::other)?;
        out.extend(room.wx.to_le_bytes());
        out.extend(room.wy.to_le_bytes());
        out.extend(len.to_le_bytes());
        out.extend(chunk);
    }
    Ok(out)
}

fn chunk_path(dir: &Path, base: u32) -> PathBuf {
    dir.join((base / TICKS_PER_DIR).to_string()).join(format!("{base}.{EXTENSION}"))
}

/// The entries of `dir` named by a number, lowest first.
fn numbered(dir: &Path, extension: Option<&str>) -> io::Result<Vec<(u32, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let number = path.file_stem().and_then(|s| s.to_str()?.parse::<u32>().ok());
        if let Some(number) = number
            && path.extension().and_then(|e| e.to_str()) == extension
        {
            found.push((number, path));
        }
    }
    found.sort_unstable();
    Ok(found)
}
