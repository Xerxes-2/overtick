use crate::{
    ChannelId, TickBatch, WireError,
    codec::{Reader, Writer},
    intent::encode_batch_decisions,
};

pub const RECORD_MAGIC: u32 = 0x4F54_5202;
pub const RECORD_FLAG_KEYFRAME: u8 = 1;
pub const RECORD_FLAG_COLD_START: u8 = 2;
pub const RECORD_FLAG_MEM_ELIDED: u8 = 4;
pub const RECORD_FLAG_PANICKED: u8 = 8;

/// Console expression that makes the next tick a keyframe.
pub const KEYFRAME_EXPRESSION: &str = "globalThis.__otKeyframe = true;";

pub const VISUAL_PREFIX: &str = "OT1|";
pub const VISUAL_CHUNK_BYTES: usize = 380_000;

pub type HostExtRecord = (i32, Vec<u8>, Vec<u8>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyframeFlags {
    pub keyframe: bool,
    pub cold_start: bool,
}

impl KeyframeFlags {
    #[must_use]
    pub const fn to_flags_byte(self, mem_elided: bool) -> u8 {
        let mut f = 0;
        if self.keyframe {
            f |= RECORD_FLAG_KEYFRAME;
        }
        if self.cold_start {
            f |= RECORD_FLAG_COLD_START;
        }
        if mem_elided {
            f |= RECORD_FLAG_MEM_ELIDED;
        }
        f
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordPacket {
    pub tick: u32,
    pub flags: u8,
    pub tick_frame: Vec<u8>,
    pub channels: Vec<(ChannelId, Vec<u8>)>,
    pub host_exts: Vec<HostExtRecord>,
    pub extra_segments: Vec<(u8, Vec<u8>)>,
    pub out_hash: u64,
    pub mem_hash: u64,
    pub refusals: Vec<Vec<u8>>,
    pub obs_json: String,
}

impl RecordPacket {
    #[must_use]
    pub const fn is_keyframe(&self) -> bool {
        (self.flags & RECORD_FLAG_KEYFRAME) != 0
    }

    #[must_use]
    pub const fn is_cold_start(&self) -> bool {
        (self.flags & RECORD_FLAG_COLD_START) != 0
    }

    #[must_use]
    pub const fn is_mem_elided(&self) -> bool {
        (self.flags & RECORD_FLAG_MEM_ELIDED) != 0
    }

    #[must_use]
    pub const fn is_panicked(&self) -> bool {
        (self.flags & RECORD_FLAG_PANICKED) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualChunk {
    pub tick: u32,
    pub flags: u8,
    pub part: u16,
    pub parts: u16,
    pub payload: String,
}

#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Excludes telemetry segments/visuals/logs so replay hashes stay immune to wall-clock `cpu_used()`.
#[must_use]
pub fn hash_batch_decisions(batch: &TickBatch) -> u64 {
    let mut buf = Vec::with_capacity(256);
    encode_batch_decisions(&mut Writer::new(&mut buf), batch);
    fnv1a64(&buf)
}

#[must_use]
pub fn combine_hash(acc: u64, hash: u64) -> u64 {
    acc.rotate_left(13) ^ hash.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

pub fn encode_record_packet(pkt: &RecordPacket, out: &mut Vec<u8>) {
    let mut w = Writer::new(out);
    w.u32(RECORD_MAGIC);
    w.u32(pkt.tick);
    w.u8(pkt.flags);
    w.bytes(&pkt.tick_frame);
    w.u32(pkt.channels.len() as u32);
    for (ch, data) in &pkt.channels {
        w.u8(*ch as u8);
        w.bytes(data);
    }
    w.u32(pkt.host_exts.len() as u32);
    for (tag, inp, resp) in &pkt.host_exts {
        w.i32(*tag);
        w.bytes(inp);
        w.bytes(resp);
    }
    w.u32(pkt.extra_segments.len() as u32);
    for (id, data) in &pkt.extra_segments {
        w.u8(*id);
        w.bytes(data);
    }
    w.u64(pkt.out_hash);
    w.u64(pkt.mem_hash);
    w.u32(pkt.refusals.len() as u32);
    for r in &pkt.refusals {
        w.bytes(r);
    }
    w.str(&pkt.obs_json);
}

pub fn decode_record_packet(bytes: &[u8]) -> Result<RecordPacket, WireError> {
    let mut r = Reader::new(bytes);
    let magic = r.u32()?;
    if magic != RECORD_MAGIC {
        return Err(WireError::InvalidMagic(magic));
    }
    let tick = r.u32()?;
    let flags = r.u8()?;
    let tick_frame = r.bytes()?.to_vec();
    let channels = r.vec(|r| {
        let raw_id = r.u8()?;
        let ch = ChannelId::from_i32(i32::from(raw_id))
            .ok_or_else(|| WireError::InvalidTag("ChannelId", u32::from(raw_id)))?;
        Ok((ch, r.bytes()?.to_vec()))
    })?;
    let host_exts = r.vec(|r| Ok((r.i32()?, r.bytes()?.to_vec(), r.bytes()?.to_vec())))?;
    let extra_segments = r.vec(|r| Ok((r.u8()?, r.bytes()?.to_vec())))?;
    let out_hash = r.u64()?;
    let mem_hash = r.u64()?;
    let refusals = r.vec(|r| Ok(r.bytes()?.to_vec()))?;
    let obs_json = r.str()?.to_owned();
    Ok(RecordPacket {
        tick,
        flags,
        tick_frame,
        channels,
        host_exts,
        extra_segments,
        out_hash,
        mem_hash,
        refusals,
        obs_json,
    })
}

#[must_use]
pub fn format_visual_lines(tick: u32, flags: u8, b64: &str) -> String {
    let total = b64.len().div_ceil(VISUAL_CHUNK_BYTES).max(1);
    let mut out = String::with_capacity(b64.len() + total * 64);
    for part in 0..total {
        let start = part * VISUAL_CHUNK_BYTES;
        let end = (start + VISUAL_CHUNK_BYTES).min(b64.len());
        let chunk = &b64[start..end];
        out.push_str(r#"{"t":"t","text":""#);
        out.push_str(VISUAL_PREFIX);
        out.push_str(&tick.to_string());
        out.push('|');
        out.push_str(&flags.to_string());
        out.push('|');
        out.push_str(&part.to_string());
        out.push('|');
        out.push_str(&total.to_string());
        out.push('|');
        out.push_str(chunk);
        out.push_str(r#"","x":0,"y":0}"#);
        out.push('\n');
    }
    out
}

#[must_use]
pub fn parse_visual_line(line: &str) -> Option<VisualChunk> {
    let start = line.find(VISUAL_PREFIX)? + VISUAL_PREFIX.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    let mut fields = rest[..end].splitn(5, '|');
    let tick = fields.next()?.parse().ok()?;
    let flags = fields.next()?.parse().ok()?;
    let part = fields.next()?.parse().ok()?;
    let parts = fields.next()?.parse().ok()?;
    let payload = fields.next()?.to_owned();
    Some(VisualChunk { tick, flags, part, parts, payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_packet_roundtrip() {
        let pkt = RecordPacket {
            tick: 468_234,
            flags: KeyframeFlags { keyframe: true, cold_start: true }.to_flags_byte(false),
            tick_frame: vec![1, 2, 3, 4],
            channels: vec![(ChannelId::RawMemory, b"{}".to_vec())],
            host_exts: vec![(1, vec![], b"v1".to_vec())],
            extra_segments: vec![(2, b"intel-row".to_vec())],
            out_hash: fnv1a64(b"out"),
            mem_hash: fnv1a64(b"mem"),
            refusals: vec![vec![0, 0, 0, 0]],
            obs_json: r#"{"cpu":1.5}"#.into(),
        };
        let mut buf = Vec::new();
        encode_record_packet(&pkt, &mut buf);
        let decoded = decode_record_packet(&buf).unwrap();
        assert_eq!(decoded, pkt);
        assert!(decoded.is_keyframe());
        assert!(decoded.is_cold_start());
        assert!(!decoded.is_mem_elided());
    }

    #[test]
    fn visual_chunk_wrap_and_parse() {
        let payload = "A".repeat(VISUAL_CHUNK_BYTES + 123);
        let text = format_visual_lines(99, RECORD_FLAG_KEYFRAME, &payload);
        let parsed: Vec<_> = text.lines().filter_map(parse_visual_line).collect();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].part, 0);
        assert_eq!(parsed[1].part, 1);
        assert_eq!(parsed[0].parts, 2);
        let joined = format!("{}{}", parsed[0].payload, parsed[1].payload);
        assert_eq!(joined, payload);
    }
}
