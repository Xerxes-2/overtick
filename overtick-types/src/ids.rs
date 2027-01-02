use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ObjId(u128);

impl ObjId {
    const MASK_96: u128 = (1u128 << 96) - 1;

    #[must_use]
    pub const fn from_u64(value: u64) -> Self {
        Self(value as u128)
    }

    #[must_use]
    pub const fn from_u128(value: u128) -> Self {
        Self(value & Self::MASK_96)
    }

    #[must_use]
    pub const fn raw(self) -> u128 {
        self.0
    }

    #[must_use]
    pub const fn from_u96_words(words: [u32; 3]) -> Self {
        Self(((words[0] as u128) << 64) | ((words[1] as u128) << 32) | (words[2] as u128))
    }

    #[must_use]
    pub const fn to_u96_words(self) -> [u32; 3] {
        [(self.0 >> 64) as u32, (self.0 >> 32) as u32, self.0 as u32]
    }

    #[must_use]
    pub const fn as_hex_buf(self) -> [u8; 24] {
        let mut hex = [0u8; 24];
        let mut i = 0;
        while i < 24 {
            hex[i] = b"0123456789abcdef"[((self.0 >> (4 * (23 - i))) & 0xf) as usize];
            i += 1;
        }
        hex
    }
}

impl fmt::Display for ObjId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = self.as_hex_buf();
        f.write_str(std::str::from_utf8(&hex).map_err(|_| fmt::Error)?)
    }
}

/// In hex, as the game and its API write it.
impl fmt::Debug for ObjId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjId({self})")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected 1..=24 hex digits for ObjId")]
pub struct ObjIdParseError;

impl FromStr for ObjId {
    type Err = ObjIdParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() || s.len() > 24 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ObjIdParseError);
        }
        let raw = u128::from_str_radix(s, 16).map_err(|_| ObjIdParseError)?;
        Ok(Self(raw & Self::MASK_96))
    }
}

impl Serialize for ObjId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.collect_str(self)
        } else {
            serializer.serialize_u128(self.0)
        }
    }
}

impl<'de> Deserialize<'de> for ObjId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            s.parse().map_err(de::Error::custom)
        } else {
            let raw = u128::deserialize(deserializer)?;
            Ok(Self::from_u128(raw))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UserId(pub u64);

impl UserId {
    pub const INVADER: Self = Self(2);
    pub const NOBODY: Self = Self(0);
    pub const NPCS: [Self; 2] = [Self::INVADER, Self::SOURCE_KEEPER];
    pub const SOURCE_KEEPER: Self = Self(3);

    #[must_use]
    pub const fn is_npc(self) -> bool {
        matches!(self, Self::INVADER | Self::SOURCE_KEEPER)
    }

    #[must_use]
    pub const fn npc_username(self) -> Option<&'static str> {
        match self {
            Self::INVADER => Some(crate::constants::INVADER_USERNAME),
            Self::SOURCE_KEEPER => Some(crate::constants::SOURCE_KEEPER_USERNAME),
            _ => None,
        }
    }

    /// Case-insensitive, like official username lookups.
    #[must_use]
    pub fn npc_by_username(name: &str) -> Option<Self> {
        Self::NPCS
            .into_iter()
            .find(|id| id.npc_username().is_some_and(|n| n.eq_ignore_ascii_case(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::ObjId;

    #[test]
    fn obj_id_round_trips_24_hex() {
        let hex = "5bbcab129099fc012e632b8d";
        let id: ObjId = hex.parse().unwrap();
        assert_eq!(id.to_string(), hex);
        assert_eq!(ObjId::from_u64(1).to_string(), "000000000000000000000001");
    }

    #[test]
    fn obj_id_rejects_invalid_strings() {
        assert!("".parse::<ObjId>().is_err());
        assert!("zzzz".parse::<ObjId>().is_err());
        assert!("0".repeat(25).parse::<ObjId>().is_err());
    }
}
