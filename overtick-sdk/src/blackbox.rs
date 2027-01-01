use overtick_types::RoomName;

/// What `TickOut::set_blackbox` records of a tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlackboxConfig {
    /// Its room visuals carry the recording, so the bot can draw little else there.
    pub sink_room: RoomName,
    /// A replay can start at any keyframe, which holds all that the bot can read. 0: only the first
    /// tick, and when the collector asks for one.
    pub keyframe_every: u32,
    /// The bot's own notes on the tick, which `inspect --obs` shows.
    pub obs_json: String,
    /// What segments hold, which goes into keyframes only.
    pub keyframe_segments: Vec<(u8, Vec<u8>)>,
}

#[cfg(all(feature = "blackbox", target_arch = "wasm32"))]
pub(crate) mod capture {
    use std::{io::Write, rc::Rc};

    use base64::{Engine, engine::general_purpose::STANDARD};
    use flate2::{Compression, write::DeflateEncoder};
    use overtick_types::constants::ROOM_VISUAL_MAX_LENGTH;
    use overtick_wire::{
        ChannelId,
        codec::Writer,
        record::{
            HostExtRecord, KeyframeFlags, RECORD_FLAG_PANICKED, RecordPacket, combine_hash,
            encode_record_packet, fnv1a64, format_visual_lines, hash_batch_decisions,
        },
    };

    use super::BlackboxConfig;

    #[derive(Debug, Default)]
    pub(crate) struct CaptureState {
        /// Where the last tick was recorded to, for one that panics before it says so itself.
        pub sink: Option<BlackboxConfig>,
        pub last_written_memory: Option<Vec<u8>>,
        /// The running tick. Here and not on its stack, so that the panic hook can record it.
        pub tick: Option<TickCapture>,
    }

    #[derive(Debug, Default)]
    pub(crate) struct TickCapture {
        pub time: u32,
        pub kf_flags: KeyframeFlags,
        pub cfg: Option<BlackboxConfig>,
        /// Off on a tick whose bot may not want it recorded, of which only `cfg` is kept.
        pub on: bool,
        /// Raw Memory held from an earlier tick, so not among `channels`.
        pub held_memory: Option<Rc<Vec<u8>>>,
        pub panicked: bool,
        pub channels: Vec<(ChannelId, Vec<u8>)>,
        pub host_exts: Vec<HostExtRecord>,
        pub out_hash: u64,
        pub written_mem: Option<Vec<u8>>,
        pub refusals: Vec<Vec<u8>>,
    }

    impl TickCapture {
        pub(crate) fn record_flush(
            &mut self,
            batch: &overtick_wire::TickBatch,
            refusal_bytes: &[u8],
        ) {
            self.out_hash = combine_hash(self.out_hash, hash_batch_decisions(batch));
            self.refusals.push(refusal_bytes.to_vec());
            if batch.updated_raw_memory.is_some() {
                self.written_mem.clone_from(&batch.updated_raw_memory);
            }
        }

        fn read_memory(&self) -> &[u8] {
            let fetched = self.channels.iter().find(|(ch, _)| *ch == ChannelId::RawMemory);
            let held = || self.held_memory.as_deref().map_or(&[][..], Vec::as_slice);
            fetched.map_or_else(held, |(_, data)| data.as_slice())
        }
    }

    #[must_use]
    pub(crate) fn encode_control_payload(keyframe_every: u32, request_next_kf: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        let mut w = Writer::new(&mut out);
        w.u32(keyframe_every);
        w.u8(u8::from(request_next_kf));
        w.str("");
        w.str("");
        out
    }

    /// `None` for a record over what one room's visuals hold.
    #[must_use]
    pub(crate) fn encode_emit_payload(
        cfg: BlackboxConfig,
        tick_frame: &[u8],
        mut cap: TickCapture,
        prev_written: Option<&[u8]>,
    ) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let (tick, kf_flags) = (cap.time, cap.kf_flags);
        let mem_hash = fnv1a64(cap.written_mem.as_deref().unwrap_or_else(|| cap.read_memory()));
        let next_written = cap
            .written_mem
            .take()
            .or_else(|| kf_flags.keyframe.then(|| cap.read_memory().to_vec()));
        let mut mem_elided = false;
        if !kf_flags.keyframe
            && let Some(prev) = prev_written
        {
            let before = cap.channels.len();
            cap.channels
                .retain(|(ch, data)| !(*ch == ChannelId::RawMemory && data.as_slice() == prev));
            mem_elided = cap.channels.len() < before;
        }
        let panicked = if cap.panicked { RECORD_FLAG_PANICKED } else { 0 };
        let flags = kf_flags.to_flags_byte(mem_elided) | panicked;
        let pkt = RecordPacket {
            tick,
            flags,
            tick_frame: tick_frame.to_vec(),
            channels: cap.channels,
            host_exts: cap.host_exts,
            extra_segments: if kf_flags.keyframe { cfg.keyframe_segments } else { Vec::new() },
            out_hash: cap.out_hash,
            mem_hash,
            refusals: cap.refusals,
            obs_json: cfg.obs_json,
        };
        let mut raw_pkt = Vec::with_capacity(tick_frame.len() + 256);
        encode_record_packet(&pkt, &mut raw_pkt);
        let compressed = deflate_fast(&raw_pkt);
        let b64 = STANDARD.encode(compressed);
        let visual = format_visual_lines(tick, flags, &b64);
        if visual.len() > ROOM_VISUAL_MAX_LENGTH {
            return None;
        }
        let mut out = Vec::with_capacity(visual.len() + 32);
        let mut w = Writer::new(&mut out);
        w.u32(cfg.keyframe_every);
        w.u8(0);
        w.str(&cfg.sink_room.to_string());
        w.str(&visual);
        Some((out, next_written))
    }

    fn deflate_fast(data: &[u8]) -> Vec<u8> {
        let mut enc = DeflateEncoder::new(Vec::with_capacity(data.len() / 2), Compression::fast());
        let _ = enc.write_all(data);
        enc.finish().unwrap_or_default()
    }
}
