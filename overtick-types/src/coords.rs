use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

pub const ROOM_SIZE: u8 = 50;
pub const TILE_COUNT: usize = (ROOM_SIZE as usize) * (ROOM_SIZE as usize);
pub const TERRAIN_BYTES: usize = TILE_COUNT / 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Direction {
    Top = 1,
    TopRight = 2,
    Right = 3,
    BottomRight = 4,
    Bottom = 5,
    BottomLeft = 6,
    Left = 7,
    TopLeft = 8,
}

impl Direction {
    pub const ALL: [Self; 8] = [
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
        Self::TopLeft,
    ];

    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Top),
            2 => Some(Self::TopRight),
            3 => Some(Self::Right),
            4 => Some(Self::BottomRight),
            5 => Some(Self::Bottom),
            6 => Some(Self::BottomLeft),
            7 => Some(Self::Left),
            8 => Some(Self::TopLeft),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn dx_dy(self) -> (i8, i8) {
        match self {
            Self::Top => (0, -1),
            Self::TopRight => (1, -1),
            Self::Right => (1, 0),
            Self::BottomRight => (1, 1),
            Self::Bottom => (0, 1),
            Self::BottomLeft => (-1, 1),
            Self::Left => (-1, 0),
            Self::TopLeft => (-1, -1),
        }
    }

    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::TopRight => Self::BottomLeft,
            Self::Right => Self::Left,
            Self::BottomRight => Self::TopLeft,
            Self::Bottom => Self::Top,
            Self::BottomLeft => Self::TopRight,
            Self::Left => Self::Right,
            Self::TopLeft => Self::BottomRight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16")]
pub struct Pos(u16);

impl TryFrom<u16> for Pos {
    type Error = &'static str;

    fn try_from(index: u16) -> Result<Self, Self::Error> {
        Self::from_index(index).ok_or("no such tile")
    }
}

impl Pos {
    #[must_use]
    pub const fn new(x: u8, y: u8) -> Option<Self> {
        if x < ROOM_SIZE && y < ROOM_SIZE {
            Some(Self((y as u16) * (ROOM_SIZE as u16) + (x as u16)))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn from_index(index: u16) -> Option<Self> {
        if (index as usize) < TILE_COUNT { Some(Self(index)) } else { None }
    }

    #[must_use]
    pub const fn x(self) -> u8 {
        (self.0 % (ROOM_SIZE as u16)) as u8
    }

    #[must_use]
    pub const fn y(self) -> u8 {
        (self.0 / (ROOM_SIZE as u16)) as u8
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[must_use]
    pub const fn range_to(self, other: Self) -> u8 {
        let dx = self.x().abs_diff(other.x());
        let dy = self.y().abs_diff(other.y());
        if dx > dy { dx } else { dy }
    }

    #[must_use]
    pub const fn is_near_to(self, other: Self) -> bool {
        self.range_to(other) <= 1
    }

    #[must_use]
    pub const fn in_range_to(self, other: Self, range: u8) -> bool {
        self.range_to(other) <= range
    }

    #[must_use]
    pub const fn is_edge(self) -> bool {
        let x = self.x();
        let y = self.y();
        x == 0 || x == ROOM_SIZE - 1 || y == 0 || y == ROOM_SIZE - 1
    }

    #[must_use]
    pub const fn step(self, dir: Direction) -> Option<Self> {
        let (dx, dy) = dir.dx_dy();
        let nx = (self.x() as i16) + (dx as i16);
        let ny = (self.y() as i16) + (dy as i16);
        if nx >= 0 && nx < ROOM_SIZE as i16 && ny >= 0 && ny < ROOM_SIZE as i16 {
            Self::new(nx as u8, ny as u8)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn direction_to(self, other: Self) -> Option<Direction> {
        let dx = (other.x() as i16) - (self.x() as i16);
        let dy = (other.y() as i16) - (self.y() as i16);
        let adx = dx.unsigned_abs();
        let ady = dy.unsigned_abs();
        if adx > ady * 2 {
            return Some(if dx > 0 { Direction::Right } else { Direction::Left });
        }
        if ady > adx * 2 {
            return Some(if dy > 0 { Direction::Bottom } else { Direction::Top });
        }
        match (dx.signum(), dy.signum()) {
            (1, 1) => Some(Direction::BottomRight),
            (1, -1) => Some(Direction::TopRight),
            (-1, 1) => Some(Direction::BottomLeft),
            (-1, -1) => Some(Direction::TopLeft),
            _ => None,
        }
    }
}

/// Packed world room coordinates: `wx` increases eastward (`W0 = -1, E0 = 0`),
/// `wy` increases southward (`N0 = -1, S0 = 0`) so crossing `y = 0` adds `-1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomName {
    pub wx: i16,
    pub wy: i16,
}

impl RoomName {
    pub const SIM: Self = Self { wx: i16::MIN, wy: i16::MIN };

    #[must_use]
    pub const fn from_coords(wx: i16, wy: i16) -> Self {
        Self { wx, wy }
    }

    #[must_use]
    pub const fn is_sim(self) -> bool {
        self.wx == i16::MIN && self.wy == i16::MIN
    }

    #[must_use]
    pub const fn sector(self) -> (i16, i16) {
        (self.wx.div_euclid(10), self.wy.div_euclid(10))
    }

    /// Room coordinates within the sector; `0` is a highway.
    #[must_use]
    pub const fn in_sector(self) -> (u16, u16) {
        const fn local(c: i16) -> u16 {
            let v = if c < 0 { -(c as i32) - 1 } else { c as i32 };
            (v % 10) as u16
        }
        (local(self.wx), local(self.wy))
    }

    #[must_use]
    pub const fn is_highway(self) -> bool {
        let (x, y) = self.in_sector();
        x == 0 || y == 0
    }

    #[must_use]
    pub const fn is_center_room(self) -> bool {
        let (x, y) = self.in_sector();
        x == 5 && y == 5
    }

    #[must_use]
    pub const fn is_keeper_room(self) -> bool {
        let (x, y) = self.in_sector();
        let dx = x.abs_diff(5);
        let dy = y.abs_diff(5);
        let d = if dx > dy { dx } else { dy };
        d == 1
    }

    #[must_use]
    pub const fn offset(self, dx: i16, dy: i16) -> Option<Self> {
        match (self.wx.checked_add(dx), self.wy.checked_add(dy)) {
            (Some(wx), Some(wy)) => Some(Self { wx, wy }),
            _ => None,
        }
    }

    #[must_use]
    pub const fn distance_to(self, other: Self) -> u32 {
        let dx = self.wx.abs_diff(other.wx) as u32;
        let dy = self.wy.abs_diff(other.wy) as u32;
        if dx > dy { dx } else { dy }
    }

    /// Official `calcWorldSize`: the side of the square the rooms span, which never stops short
    /// of `E0S0` (its legacy bound); `None` for no rooms.
    #[must_use]
    pub fn world_size(rooms: impl IntoIterator<Item = Self>) -> Option<u32> {
        let (min_x, max_x, min_y, max_y) = rooms.into_iter().fold(None, |acc, r| {
            let (x, y) = (i32::from(r.wx), i32::from(r.wy));
            Some(acc.map_or((x, x, y, y), |(a, b, c, d): (i32, i32, i32, i32)| {
                (a.min(x), b.max(x), c.min(y), d.max(y))
            }))
        })?;
        let size = (max_x - min_x + 1).max(max_y - min_y + 1).max(1 - min_x).max(1 - min_y);
        u32::try_from(size).ok()
    }

    /// Maps a room-edge tile to its matching entry tile in the adjacent room.
    #[must_use]
    pub fn exit_transition(self, pos: Pos) -> Option<(Self, Pos)> {
        let (dx, dy, nx, ny) = match (pos.x(), pos.y()) {
            (0, y) => (-1, 0, ROOM_SIZE - 1, y),
            (x, 0) => (0, -1, x, ROOM_SIZE - 1),
            (x, y) if x == ROOM_SIZE - 1 => (1, 0, 0, y),
            (x, y) if y == ROOM_SIZE - 1 => (0, 1, x, 0),
            _ => return None,
        };
        Some((self.offset(dx, dy)?, Pos::new(nx, ny)?))
    }
}

impl fmt::Display for RoomName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_sim() {
            return f.write_str("sim");
        }
        let (hx, ax) =
            if self.wx < 0 { ('W', -(i32::from(self.wx) + 1)) } else { ('E', i32::from(self.wx)) };
        let (hy, ay) =
            if self.wy < 0 { ('N', -(i32::from(self.wy) + 1)) } else { ('S', i32::from(self.wy)) };
        write!(f, "{hx}{ax}{hy}{ay}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid room name")]
pub struct RoomNameParseError;

impl FromStr for RoomName {
    type Err = RoomNameParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "sim" {
            return Ok(Self::SIM);
        }
        let bytes = s.as_bytes();
        let (hx, rest) = bytes.split_first().ok_or(RoomNameParseError)?;
        let y_pos = rest.iter().position(|&b| b == b'N' || b == b'S').ok_or(RoomNameParseError)?;
        let x_str = std::str::from_utf8(&rest[..y_pos]).map_err(|_| RoomNameParseError)?;
        let hy = rest[y_pos];
        let y_str = std::str::from_utf8(&rest[y_pos + 1..]).map_err(|_| RoomNameParseError)?;
        if x_str.is_empty()
            || y_str.is_empty()
            || !x_str.bytes().all(|b| b.is_ascii_digit())
            || !y_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(RoomNameParseError);
        }
        let ax: i32 = x_str.parse().map_err(|_| RoomNameParseError)?;
        let ay: i32 = y_str.parse().map_err(|_| RoomNameParseError)?;
        let wx_i32 = match hx {
            b'W' => ax.checked_add(1).and_then(i32::checked_neg).ok_or(RoomNameParseError)?,
            b'E' => ax,
            _ => return Err(RoomNameParseError),
        };
        let wy_i32 = match hy {
            b'N' => ay.checked_add(1).and_then(i32::checked_neg).ok_or(RoomNameParseError)?,
            b'S' => ay,
            _ => return Err(RoomNameParseError),
        };
        let wx = i16::try_from(wx_i32).map_err(|_| RoomNameParseError)?;
        let wy = i16::try_from(wy_i32).map_err(|_| RoomNameParseError)?;
        // Else it would come back as "sim".
        Some(Self { wx, wy }).filter(|&room| room != Self::SIM).ok_or(RoomNameParseError)
    }
}

impl Serialize for RoomName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.collect_str(self)
        } else {
            (self.wx, self.wy).serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for RoomName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            s.parse().map_err(de::Error::custom)
        } else {
            let (wx, wy) = <(i16, i16)>::deserialize(deserializer)?;
            Ok(Self { wx, wy })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TileTerrain {
    Plain = 0,
    Wall = 1,
    Swamp = 2,
}

impl TileTerrain {
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            1 | 3 => Self::Wall,
            2 => Self::Swamp,
            _ => Self::Plain,
        }
    }

    #[must_use]
    pub const fn fatigue_multiplier(self) -> u32 {
        match self {
            Self::Plain => 2,
            Self::Swamp => 10,
            Self::Wall => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terrain([u8; TERRAIN_BYTES]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("terrain must be 2500 characters of '0'..'3'")]
pub struct TerrainParseError;

impl Terrain {
    #[must_use]
    pub const fn plain() -> Self {
        Self([0; TERRAIN_BYTES])
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; TERRAIN_BYTES]) -> Self {
        Self(bytes)
    }

    /// From one byte of terrain bits per tile, in `Pos::index` order (`Room.Terrain.getRawBuffer`).
    #[must_use]
    pub fn from_tiles(tiles: &[u8; TILE_COUNT]) -> Self {
        let mut bytes = [0; TERRAIN_BYTES];
        for (byte, four) in bytes.iter_mut().zip(tiles.as_chunks::<4>().0) {
            *byte = four.iter().rev().fold(0, |b, t| (b << 2) | (t & 0b11));
        }
        Self(bytes)
    }

    /// Unpacks 2-bit terrain into one byte per tile (`Room.Terrain.getRawBuffer` layout).
    pub fn unpack_tiles(&self, out: &mut [u8; TILE_COUNT]) {
        for (&byte, four) in self.0.iter().zip(out.as_chunks_mut::<4>().0) {
            four[0] = byte & 0b11;
            four[1] = (byte >> 2) & 0b11;
            four[2] = (byte >> 4) & 0b11;
            four[3] = (byte >> 6) & 0b11;
        }
    }

    #[must_use]
    pub fn to_tiles(&self) -> [u8; TILE_COUNT] {
        let mut out = [0u8; TILE_COUNT];
        self.unpack_tiles(&mut out);
        out
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; TERRAIN_BYTES] {
        &self.0
    }

    /// In `Pos::index` order.
    pub fn walls(&self) -> impl Iterator<Item = Pos> {
        (0u16..)
            .zip(&self.0)
            .filter(|&(_, four)| four & 0b0101_0101 != 0)
            .flat_map(|(i, _)| (i * 4..i * 4 + 4).filter_map(Pos::from_index))
            .filter(|&p| self.get(p) == TileTerrain::Wall)
    }

    #[must_use]
    pub const fn raw_bits(&self, pos: Pos) -> u8 {
        let idx = pos.index();
        let shift = (idx & 3) * 2;
        (self.0[idx >> 2] >> shift) & 0b11
    }

    pub const fn set_raw_bits(&mut self, pos: Pos, bits: u8) {
        let idx = pos.index();
        let shift = (idx & 3) * 2;
        let byte = &mut self.0[idx >> 2];
        *byte = (*byte & !(0b11 << shift)) | ((bits & 0b11) << shift);
    }

    #[must_use]
    pub const fn get(&self, pos: Pos) -> TileTerrain {
        TileTerrain::from_bits(self.raw_bits(pos))
    }

    pub const fn set(&mut self, pos: Pos, tile: TileTerrain) {
        self.set_raw_bits(pos, tile as u8);
    }

    /// Official cumulative road cost/hits/decay multiplier (`WALL | SWAMP` = `5 * 150 = 750`).
    #[must_use]
    pub const fn road_multiplier(&self, pos: Pos) -> u32 {
        let bits = self.raw_bits(pos);
        let mut mult = 1u32;
        if bits & 0b10 != 0 {
            mult *= crate::constants::CONSTRUCTION_COST_ROAD_SWAMP_RATIO;
        }
        if bits & 0b01 != 0 {
            mult *= crate::constants::CONSTRUCTION_COST_ROAD_WALL_RATIO;
        }
        mult
    }

    pub fn from_screeps_str(s: &str) -> Result<Self, TerrainParseError> {
        let bytes = s.as_bytes();
        if bytes.len() != TILE_COUNT {
            return Err(TerrainParseError);
        }
        let mut terrain = Self::plain();
        for (i, &b) in bytes.iter().enumerate() {
            if !(b'0'..=b'3').contains(&b) {
                return Err(TerrainParseError);
            }
            if let Some(pos) = Pos::from_index(i as u16) {
                terrain.set_raw_bits(pos, b - b'0');
            }
        }
        Ok(terrain)
    }

    #[must_use]
    pub fn to_screeps_str(&self) -> String {
        let mut out = String::with_capacity(TILE_COUNT);
        for i in 0..TILE_COUNT {
            let bits = Pos::from_index(i as u16).map_or(0, |p| self.raw_bits(p));
            out.push(char::from(b'0' + bits));
        }
        out
    }
}

impl Default for Terrain {
    fn default() -> Self {
        Self::plain()
    }
}

impl Serialize for Terrain {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_screeps_str())
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

struct TerrainBytesVisitor;

impl<'de> de::Visitor<'de> for TerrainBytesVisitor {
    type Value = Terrain;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{TERRAIN_BYTES} packed terrain bytes")
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        let arr: [u8; TERRAIN_BYTES] =
            v.try_into().map_err(|_| E::invalid_length(v.len(), &self))?;
        Ok(Terrain(arr))
    }
}

impl<'de> Deserialize<'de> for Terrain {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            Self::from_screeps_str(&s).map_err(de::Error::custom)
        } else {
            deserializer.deserialize_bytes(TerrainBytesVisitor)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Direction, Pos, RoomName, TILE_COUNT, Terrain, TileTerrain};

    #[test]
    fn terrain_from_tiles_packs_each_tile() {
        let mut tiles = [0u8; TILE_COUNT];
        for (i, t) in tiles.iter_mut().enumerate() {
            *t = (i * 7 % 4) as u8;
        }
        let terrain = Terrain::from_tiles(&tiles);
        for (i, &t) in tiles.iter().enumerate() {
            assert_eq!(terrain.raw_bits(Pos::from_index(i as u16).unwrap()), t);
        }
    }

    #[test]
    fn room_name_round_trip_and_neighbors() {
        for name in ["W0N0", "E0S0", "W1N1", "E12S34", "W10S0", "E0N5"] {
            let parsed: RoomName = name.parse().unwrap();
            assert_eq!(parsed.to_string(), name);
        }
        let w0n0: RoomName = "W0N0".parse().unwrap();
        assert_eq!(w0n0.offset(1, 0).unwrap().to_string(), "E0N0");
        assert_eq!(w0n0.offset(-1, 0).unwrap().to_string(), "W1N0");
        assert_eq!(w0n0.offset(0, -1).unwrap().to_string(), "W0N1");
        assert_eq!(w0n0.offset(0, 1).unwrap().to_string(), "W0S0");
        assert_eq!("sim".parse(), Ok(RoomName::SIM));
        assert!("W32767N32767".parse::<RoomName>().is_err());
    }

    #[test]
    fn pos_step_and_range() {
        let p = Pos::new(10, 20).unwrap();
        let ne = p.step(Direction::TopRight).unwrap();
        assert_eq!((ne.x(), ne.y()), (11, 19));
        assert_eq!(p.range_to(ne), 1);
        assert_eq!(p.direction_to(ne), Some(Direction::TopRight));
        assert!(Pos::new(0, 25).unwrap().step(Direction::Left).is_none());
    }

    #[test]
    fn terrain_packs_2_bits_per_tile() {
        let mut s = vec![b'0'; 2500];
        s[0] = b'1';
        s[1] = b'2';
        s[2] = b'3';
        s[2499] = b'2';
        let terrain = Terrain::from_screeps_str(std::str::from_utf8(&s).unwrap()).unwrap();
        assert_eq!(terrain.get(Pos::new(0, 0).unwrap()), TileTerrain::Wall);
        assert_eq!(terrain.get(Pos::new(1, 0).unwrap()), TileTerrain::Swamp);
        assert_eq!(terrain.get(Pos::new(2, 0).unwrap()), TileTerrain::Wall);
        assert_eq!(terrain.raw_bits(Pos::new(2, 0).unwrap()), 3);
        assert_eq!(terrain.road_multiplier(Pos::new(0, 0).unwrap()), 150);
        assert_eq!(terrain.road_multiplier(Pos::new(1, 0).unwrap()), 5);
        assert_eq!(terrain.road_multiplier(Pos::new(2, 0).unwrap()), 750);
        assert_eq!(terrain.get(Pos::new(49, 49).unwrap()), TileTerrain::Swamp);
        assert_eq!(terrain.to_screeps_str().as_bytes()[2], b'3');
    }

    #[test]
    fn direction_to_uses_official_8_sector_rule() {
        let o = Pos::new(10, 10).unwrap();
        assert_eq!(o.direction_to(Pos::new(13, 11).unwrap()), Some(Direction::Right));
        assert_eq!(o.direction_to(Pos::new(12, 11).unwrap()), Some(Direction::BottomRight));
        assert_eq!(o.direction_to(Pos::new(11, 13).unwrap()), Some(Direction::Bottom));
        assert_eq!(o.direction_to(Pos::new(7, 9).unwrap()), Some(Direction::Left));
        assert_eq!(o.direction_to(Pos::new(9, 7).unwrap()), Some(Direction::Top));
        assert_eq!(o.direction_to(o), None);
    }

    #[test]
    fn room_name_rejects_plus_and_overflow() {
        assert!("E+5N+5".parse::<RoomName>().is_err());
        let min_w = "W32767N0".parse::<RoomName>().unwrap();
        assert_eq!(min_w, RoomName::from_coords(i16::MIN, -1));
        assert_eq!(min_w.to_string(), "W32767N0");
        assert!("W32768N0".parse::<RoomName>().is_err());
        assert!("E0N32768".parse::<RoomName>().is_err());
        assert!("E32768S0".parse::<RoomName>().is_err());
    }
}
