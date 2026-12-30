use overtick_types::{Pos, RoomName};

use crate::search::WorldPos;

pub(crate) const MAX_ROOMS_HARD_CAP: usize = 64;
pub(crate) const TILE_COUNT: usize = 2500;
/// A node is `room << 12 | y << 6 | x`.
pub(crate) const NODES_PER_ROOM: usize = 64 * 64;
pub(crate) const WALL: u8 = 255;

// Shifts signed `i16` room coordinates onto a positive `u32` plane so `(0, 0)` never collides
// with any real tile and `±1` room offsets never underflow.
const ROOM_OFFSET: i64 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WPos {
    pub(crate) x: u32,
    pub(crate) y: u32,
}

impl WPos {
    // `(0, 0)` is a border tile, which jumps never return, so it doubles as a null sentinel.
    pub(crate) const NULL: Self = Self { x: 0, y: 0 };

    #[inline]
    pub(crate) const fn from_world(wp: WorldPos) -> Self {
        let x = ((wp.room.wx as i64 + ROOM_OFFSET) * 50 + wp.pos.x() as i64) as u32;
        let y = ((wp.room.wy as i64 + ROOM_OFFSET) * 50 + wp.pos.y() as i64) as u32;
        Self { x, y }
    }

    #[inline]
    pub(crate) fn to_world(self) -> Option<WorldPos> {
        let room = room_name_from_plane(self.x / 50, self.y / 50)?;
        let pos = Pos::new((self.x % 50) as u8, (self.y % 50) as u8)?;
        Some(WorldPos::new(room, pos))
    }

    #[inline]
    pub(crate) const fn add(self, dx: i32, dy: i32) -> Self {
        Self { x: self.x.wrapping_add_signed(dx), y: self.y.wrapping_add_signed(dy) }
    }

    #[inline]
    pub(crate) const fn range_to(self, other: Self) -> u32 {
        let dx = self.x.abs_diff(other.x);
        let dy = self.y.abs_diff(other.y);
        if dx > dy { dx } else { dy }
    }
}

#[inline]
pub(crate) fn room_name_from_plane(rx: u32, ry: u32) -> Option<RoomName> {
    let wx = i16::try_from(i64::from(rx) - ROOM_OFFSET).ok()?;
    let wy = i16::try_from(i64::from(ry) - ROOM_OFFSET).ok()?;
    Some(RoomName::from_coords(wx, wy))
}
