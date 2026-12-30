use std::collections::BTreeMap;

use overtick_types::{
    BodyPartType, Color, Direction, ObjId, OrderType, Pos, PowerClass, PowerId, PowerState,
    ResourceType, RoomName, RoomStatusKind, Store, StoreCapacity, StructureType, UserId,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::WireError;

/// Reusable little-endian wire writer backed by an existing `Vec<u8>`.
#[derive(Debug)]
pub struct Writer<'a> {
    buf: &'a mut Vec<u8>,
}

impl<'a> Writer<'a> {
    pub fn new(buf: &'a mut Vec<u8>) -> Self {
        Self { buf }
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn i8(&mut self, v: i8) {
        self.buf.push(v.cast_unsigned());
    }

    pub fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }

    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u128(&mut self, v: u128) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn obj_id(&mut self, id: ObjId) {
        for w in id.to_u96_words() {
            self.u32(w);
        }
    }

    pub fn user_id(&mut self, id: UserId) {
        self.u64(id.0);
    }

    pub fn room_name(&mut self, r: RoomName) {
        self.i16(r.wx);
        self.i16(r.wy);
    }

    pub fn pos(&mut self, p: Pos) {
        self.u16(p.index() as u16);
    }

    pub fn resource(&mut self, r: ResourceType) {
        let (tag, custom) = r.to_wire();
        self.u8(tag);
        if tag == ResourceType::WIRE_CUSTOM_TAG {
            self.u16(custom);
        }
    }

    pub fn store(&mut self, s: &Store) {
        let mut count = 0u32;
        for _ in s.iter() {
            count += 1;
        }
        self.u32(count);
        for (res, amt) in s.iter() {
            self.resource(res);
            self.u32(amt);
        }
        match s.capacity_mode() {
            StoreCapacity::General(cap) => {
                self.u8(0);
                self.u32(*cap);
            }
            StoreCapacity::PerResource(per) => {
                self.u8(1);
                self.u32(per.len() as u32);
                for &(res, cap) in per {
                    self.resource(res);
                    self.u32(cap);
                }
            }
            StoreCapacity::Hybrid { total, per_resource } => {
                self.u8(2);
                self.u32(*total);
                self.u32(per_resource.len() as u32);
                for &(res, cap) in per_resource {
                    self.resource(res);
                    self.u32(cap);
                }
            }
        }
    }

    pub fn opt<T>(&mut self, v: Option<&T>, f: impl FnOnce(&mut Self, &T)) {
        match v {
            Some(inner) => {
                self.u8(1);
                f(self, inner);
            }
            None => self.u8(0),
        }
    }

    pub fn opt_u32(&mut self, v: Option<u32>) {
        self.opt(v.as_ref(), |w, &n| w.u32(n));
    }

    pub fn opt_i32(&mut self, v: Option<i32>) {
        self.opt(v.as_ref(), |w, &n| w.i32(n));
    }

    pub fn opt_obj_id(&mut self, v: Option<ObjId>) {
        self.opt(v.as_ref(), |w, &id| w.obj_id(id));
    }

    pub fn opt_user_id(&mut self, v: Option<UserId>) {
        self.opt(v.as_ref(), |w, &id| w.user_id(id));
    }

    pub fn opt_room(&mut self, v: Option<RoomName>) {
        self.opt(v.as_ref(), |w, &r| w.room_name(r));
    }

    pub fn opt_str(&mut self, v: Option<&str>) {
        self.opt(v.as_ref(), |w, s| w.str(s));
    }

    pub fn order_type(&mut self, t: OrderType) {
        self.u8(u8::from(t == OrderType::Sell));
    }

    pub fn room_status_kind(&mut self, k: RoomStatusKind) {
        self.u8(match k {
            RoomStatusKind::Normal => 0,
            RoomStatusKind::Closed => 1,
            RoomStatusKind::Novice => 2,
            RoomStatusKind::Respawn => 3,
        });
    }

    pub fn powers_map(&mut self, map: &std::collections::BTreeMap<PowerId, PowerState>) {
        self.u32(map.len() as u32);
        for (&pid, st) in map {
            self.u16(pid as u16);
            self.u8(st.level);
            self.u32(st.cooldown_time);
        }
    }
}

/// Zero-copy sequential little-endian wire reader over a byte slice.
#[derive(Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// The part not read yet.
    #[must_use]
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    /// Passes `bytes` if they come next.
    #[inline]
    pub(crate) fn skip(&mut self, bytes: &[u8]) -> bool {
        // In WASM `==` of slices goes byte by byte.
        let is_next = self.rest().get(..bytes.len()).is_some_and(|next| {
            let ((a, a_end), (b, b_end)) = (next.as_chunks::<8>(), bytes.as_chunks::<8>());
            a.iter().zip(b).all(|(a, b)| u64::from_le_bytes(*a) == u64::from_le_bytes(*b))
                && a_end.iter().zip(b_end).all(|(a, b)| a == b)
        });
        self.pos += if is_next { bytes.len() } else { 0 };
        is_next
    }

    #[inline]
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.data.len() - self.pos < n {
            return Err(WireError::UnexpectedEof);
        }
        let start = self.pos;
        self.pos = start + n;
        Ok(&self.data[start..self.pos])
    }

    #[inline]
    pub fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    pub fn i8(&mut self) -> Result<i8, WireError> {
        Ok(self.u8()?.cast_signed())
    }

    #[inline]
    pub fn bool(&mut self) -> Result<bool, WireError> {
        Ok(self.u8()? != 0)
    }

    #[inline]
    pub fn u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn i16(&mut self) -> Result<i16, WireError> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn i32(&mut self) -> Result<i32, WireError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn u64(&mut self) -> Result<u64, WireError> {
        let b: [u8; 8] = self.take(8)?.try_into().map_err(|_| WireError::UnexpectedEof)?;
        Ok(u64::from_le_bytes(b))
    }

    #[inline]
    pub fn i64(&mut self) -> Result<i64, WireError> {
        let b: [u8; 8] = self.take(8)?.try_into().map_err(|_| WireError::UnexpectedEof)?;
        Ok(i64::from_le_bytes(b))
    }

    #[inline]
    pub fn u128(&mut self) -> Result<u128, WireError> {
        let b: [u8; 16] = self.take(16)?.try_into().map_err(|_| WireError::UnexpectedEof)?;
        Ok(u128::from_le_bytes(b))
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], WireError> {
        let len = self.u32()? as usize;
        self.take(len)
    }

    pub fn str(&mut self) -> Result<&'a str, WireError> {
        std::str::from_utf8(self.bytes()?).map_err(|_| WireError::InvalidUtf8)
    }

    pub fn string(&mut self) -> Result<String, WireError> {
        Ok(self.str()?.to_owned())
    }

    pub fn smol_str(&mut self) -> Result<SmolStr, WireError> {
        Ok(SmolStr::new(self.str()?))
    }

    #[inline]
    pub fn obj_id(&mut self) -> Result<ObjId, WireError> {
        let b = self.take(12)?;
        Ok(ObjId::from_u96_words([
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        ]))
    }

    #[inline]
    pub fn user_id(&mut self) -> Result<UserId, WireError> {
        Ok(UserId(self.u64()?))
    }

    #[inline]
    pub fn room_name(&mut self) -> Result<RoomName, WireError> {
        Ok(RoomName::from_coords(self.i16()?, self.i16()?))
    }

    #[inline]
    pub fn pos(&mut self) -> Result<Pos, WireError> {
        let idx = self.u16()?;
        Pos::from_index(idx).ok_or(WireError::InvalidTag("pos", u32::from(idx)))
    }

    pub fn direction(&mut self) -> Result<Direction, WireError> {
        let v = self.u8()?;
        Direction::from_u8(v).ok_or(WireError::InvalidTag("direction", u32::from(v)))
    }

    pub fn color(&mut self) -> Result<Color, WireError> {
        let v = self.u8()?;
        Color::from_u8(v).ok_or(WireError::InvalidTag("color", u32::from(v)))
    }

    pub fn body_part(&mut self) -> Result<BodyPartType, WireError> {
        let v = self.u8()?;
        BodyPartType::from_u8(v).ok_or(WireError::InvalidTag("body_part", u32::from(v)))
    }

    pub fn structure_type(&mut self) -> Result<StructureType, WireError> {
        let v = self.u8()?;
        StructureType::from_u8(v).ok_or(WireError::InvalidTag("structure_type", u32::from(v)))
    }

    pub fn resource(&mut self) -> Result<ResourceType, WireError> {
        let tag = self.u8()?;
        let custom = if tag == ResourceType::WIRE_CUSTOM_TAG { self.u16()? } else { 0 };
        ResourceType::from_wire(tag, custom)
            .ok_or(WireError::InvalidTag("resource", u32::from(tag)))
    }

    pub fn power_id(&mut self) -> Result<PowerId, WireError> {
        let v = self.u16()?;
        PowerId::from_u16(v).ok_or(WireError::InvalidTag("power_id", u32::from(v)))
    }

    pub fn power_class(&mut self) -> Result<PowerClass, WireError> {
        match self.u8()? {
            0 => Ok(PowerClass::Operator),
            v => Err(WireError::InvalidTag("power_class", u32::from(v))),
        }
    }

    pub fn order_type(&mut self) -> Result<OrderType, WireError> {
        match self.u8()? {
            0 => Ok(OrderType::Buy),
            1 => Ok(OrderType::Sell),
            v => Err(WireError::InvalidTag("order_type", u32::from(v))),
        }
    }

    pub fn room_status_kind(&mut self) -> Result<RoomStatusKind, WireError> {
        match self.u8()? {
            0 => Ok(RoomStatusKind::Normal),
            1 => Ok(RoomStatusKind::Closed),
            2 => Ok(RoomStatusKind::Novice),
            3 => Ok(RoomStatusKind::Respawn),
            v => Err(WireError::InvalidTag("room_status", u32::from(v))),
        }
    }

    pub fn opt<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, WireError>,
    ) -> Result<Option<T>, WireError> {
        if self.bool()? { Ok(Some(f(self)?)) } else { Ok(None) }
    }

    pub fn opt_u32(&mut self) -> Result<Option<u32>, WireError> {
        self.opt(Self::u32)
    }

    pub fn opt_i32(&mut self) -> Result<Option<i32>, WireError> {
        self.opt(Self::i32)
    }

    pub fn opt_obj_id(&mut self) -> Result<Option<ObjId>, WireError> {
        self.opt(Self::obj_id)
    }

    pub fn opt_user_id(&mut self) -> Result<Option<UserId>, WireError> {
        self.opt(Self::user_id)
    }

    pub fn opt_room(&mut self) -> Result<Option<RoomName>, WireError> {
        self.opt(Self::room_name)
    }

    pub fn opt_smol_str(&mut self) -> Result<Option<SmolStr>, WireError> {
        self.opt(Self::smol_str)
    }

    pub fn map<K: Ord, V>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> Result<(K, V), WireError>,
    ) -> Result<BTreeMap<K, V>, WireError> {
        let n = self.u32()?;
        (0..n).map(|_| f(self)).collect()
    }

    pub fn vec<T>(
        &mut self,
        f: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let n = self.u32()? as usize;
        self.vec_of(n, f)
    }

    /// Like [`Self::vec`] for a count read earlier.
    pub fn vec_of<T>(
        &mut self,
        n: usize,
        mut f: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let mut out = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            out.push(f(self)?);
        }
        Ok(out)
    }

    pub fn fill_vec<T>(
        &mut self,
        out: &mut Vec<T>,
        mut f: impl FnMut(&mut Self) -> Result<T, WireError>,
    ) -> Result<(), WireError> {
        out.clear();
        let n = self.u32()? as usize;
        out.reserve(n.min(4096));
        for _ in 0..n {
            out.push(f(self)?);
        }
        Ok(())
    }

    #[inline]
    pub fn store(&mut self) -> Result<Store, WireError> {
        let held_n = self.u32()? as usize;
        if held_n == 0 {
            return Ok(Store::with_capacities(self.store_capacity()?));
        }
        let mut store = Store::with_general_capacity(0);
        for _ in 0..held_n {
            let res = self.resource()?;
            let amt = self.u32()?;
            store.add_unchecked(res, amt);
        }
        store.set_capacity(self.store_capacity()?);
        Ok(store)
    }

    #[inline]
    fn store_capacity(&mut self) -> Result<StoreCapacity, WireError> {
        match self.u8()? {
            0 => Ok(StoreCapacity::General(self.u32()?)),
            1 => Ok(StoreCapacity::PerResource(self.per_resource_caps()?)),
            2 => Ok(StoreCapacity::Hybrid {
                total: self.u32()?,
                per_resource: self.per_resource_caps()?,
            }),
            v => Err(WireError::InvalidTag("store_cap", u32::from(v))),
        }
    }

    fn per_resource_caps(&mut self) -> Result<SmallVec<[(ResourceType, u32); 2]>, WireError> {
        let n = self.u32()? as usize;
        let mut out = SmallVec::with_capacity(n.min(64));
        for _ in 0..n {
            out.push((self.resource()?, self.u32()?));
        }
        Ok(out)
    }

    pub fn powers_map(
        &mut self,
    ) -> Result<std::collections::BTreeMap<PowerId, PowerState>, WireError> {
        let n = self.u32()? as usize;
        let mut map = std::collections::BTreeMap::new();
        for _ in 0..n {
            let pid = self.power_id()?;
            let level = self.u8()?;
            let cooldown_time = self.u32()?;
            map.insert(pid, PowerState { level, cooldown_time });
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_passes_only_the_same_bytes() {
        let data: Vec<u8> = (0..24).collect();
        for len in 0..data.len() {
            let mut r = Reader::new(&data);
            assert!(r.skip(&data[..len]));
            assert_eq!(r.rest(), &data[len..]);
            for at in 0..len {
                let mut other = data[..len].to_vec();
                other[at] ^= 1;
                let mut r = Reader::new(&data);
                assert!(!r.skip(&other), "{len} {at}");
                assert_eq!(r.rest(), data);
            }
        }
        assert!(!Reader::new(&data[1..]).skip(&data[1..].repeat(2)));
    }
}
