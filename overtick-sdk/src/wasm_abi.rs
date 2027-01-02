#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
pub(crate) mod guest {
    use std::{
        borrow::Cow,
        cell::{OnceCell, RefCell},
        collections::BTreeMap,
        rc::Rc,
        sync::Once,
    };

    use overtick_rules::ObjectRooms;
    #[cfg(feature = "local-validate")]
    use overtick_rules::{
        GlobalValidationCtx, GlobalView, IntentValidationCtx, validate_global_intent_view,
        validate_visible_intent,
    };
    use overtick_types::{
        ConstructionSite, CpuInfo, ErrorCode, Flag, ForeignSegment, GlobalIntent, Intent,
        IntentRefusal, MarketHistoryEntry, MarketOrder, MarketTransaction, ObjId,
        PowerCreepAccount, RoomName, RoomState, RoomStatusInfo, RoomStatusKind, ServerRules,
        TERRAIN_BYTES, TerminalNetwork, Terrain, UserId, UserState,
        constants::{
            ROOM_VISUAL_MAX_LENGTH, append_visual, validate_active_segments, validate_raw_memory,
            validate_segment_id, validate_segment_ids, validate_segment_write,
        },
    };
    use overtick_wire::{
        CHANNEL_COUNT, ChannelId, FrameCache, HOST_EXT_KEYFRAME_FLAG, HOST_EXT_ROOM_STATUS,
        MAX_FLUSH_BATCH_BYTES, TICK_ERR_DECODE, TICK_ERR_INVALID_PTR, TICK_OK, TickBatch,
        TickFrame,
        codec::Writer,
        frame::{
            decode_custom_resources, decode_flags, decode_market_history, decode_market_orders,
            decode_my_sites, decode_own_order, decode_power_creeps, decode_room_status,
            decode_rules, decode_segments, decode_terminal_network, decode_tick_frame_cached,
            decode_transactions, decode_usernames,
        },
        intent::{decode_refusals, encode_tick_batch},
        record::KeyframeFlags,
        refusals_capacity,
    };
    #[cfg(feature = "blackbox")]
    use overtick_wire::{HOST_EXT_RECORD_EMIT, HOST_EXT_TERMINAL_CONN};
    use smol_str::SmolStr;

    #[cfg(feature = "blackbox")]
    use crate::BlackboxConfig;
    #[cfg(feature = "blackbox")]
    use crate::blackbox::capture::{
        CaptureState, TickCapture, encode_control_payload, encode_emit_payload,
    };
    use crate::{
        ScreepsBot, TickOut, WorldView,
        out::WriteBackend,
        view::{ReadBackend, VisibleRoomsRef},
    };

    #[link(wasm_import_module = "overtick")]
    unsafe extern "C" {
        fn get_terrain(wx: i32, wy: i32, out_ptr: i32) -> i32;
        fn fetch_channel(channel_id: i32, out_ptr: i32, out_cap: i32) -> i32;
        fn flush_batch(in_ptr: i32, in_len: i32, out_ptr: i32, out_cap: i32) -> i32;
        safe fn cpu_used() -> f64;
        fn log(ptr: i32, len: i32);
        safe fn has_terminal_connection(fx: i32, fy: i32, tx: i32, ty: i32) -> i32;
        fn host_ext(tag: i32, ptr: i32, len: i32, out_ptr: i32, out_cap: i32) -> i32;
    }

    pub(crate) fn host_cpu_used() -> f64 {
        cpu_used()
    }

    pub(crate) fn host_has_terminal_connection(from: RoomName, to: RoomName) -> bool {
        let (fx, fy) = (i32::from(from.wx), i32::from(from.wy));
        has_terminal_connection(fx, fy, i32::from(to.wx), i32::from(to.wy)) != 0
    }

    fn fetch_into(ch: ChannelId, out: &mut [u8]) -> i32 {
        // SAFETY: the host writes at most `out_cap` bytes at `out_ptr`, all of them in `out`.
        unsafe { fetch_channel(ch.as_i32(), out.as_mut_ptr() as usize as i32, out.len() as i32) }
    }

    fn call_host_ext(tag: i32, input: &[u8], out: &mut [u8]) -> i32 {
        let (ptr, len) = (input.as_ptr() as usize as i32, input.len() as i32);
        // SAFETY: the host reads only `input` and writes at most `out_cap` bytes into `out`.
        unsafe { host_ext(tag, ptr, len, out.as_mut_ptr() as usize as i32, out.len() as i32) }
    }

    #[derive(Default)]
    struct ChannelCache {
        revs: [u64; CHANNEL_COUNT],
        raw_memory: Option<Rc<Vec<u8>>>,
        orders: Option<Vec<MarketOrder>>,
        market_history: Option<Vec<MarketHistoryEntry>>,
        transactions: Option<Vec<MarketTransaction>>,
        flags: Option<Vec<Flag>>,
        power_creeps: Option<Vec<PowerCreepAccount>>,
        room_status: Option<BTreeMap<RoomName, RoomStatusInfo>>,
        usernames: Option<BTreeMap<UserId, SmolStr>>,
        my_sites: Option<Vec<(RoomName, ConstructionSite)>>,
        terminal_network: Option<Option<TerminalNetwork>>,
        rules: Option<ServerRules>,
        segments: Option<BTreeMap<u8, String>>,
        own_order: Option<Vec<ObjId>>,
        custom_resources: Option<Vec<SmolStr>>,
    }

    #[derive(Default)]
    struct GuestState {
        inbound_buf: Vec<u8>,
        room_pool: Vec<RoomState>,
        frame_cache: FrameCache,
        terrains: BTreeMap<RoomName, Option<Terrain>>,
        channels: ChannelCache,
        out_buf: Vec<u8>,
        refusal_buf: Vec<u8>,
        #[cfg(feature = "blackbox")]
        blackbox: CaptureState,
    }

    thread_local! {
        static GUEST: RefCell<GuestState> = RefCell::new(GuestState::default());
    }

    pub fn wasm_alloc(len: i32) -> i32 {
        let Ok(byte_len) = usize::try_from(len) else {
            return 0;
        };
        GUEST.with(|cell| {
            let mut st = cell.borrow_mut();
            st.inbound_buf.clear();
            st.inbound_buf.resize(byte_len, 0);
            st.inbound_buf.as_mut_ptr() as usize as i32
        })
    }

    fn fetch_channel_bytes(ch: ChannelId) -> Vec<u8> {
        let mut buf = vec![0u8; 4096];
        let n = fetch_into(ch, &mut buf);
        if n >= 0 {
            buf.truncate(n as usize);
            return buf;
        }
        let need = (-n) as usize;
        buf.resize(need, 0);
        let n2 = fetch_into(ch, &mut buf);
        buf.truncate(usize::try_from(n2).unwrap_or(0));
        buf
    }

    fn fetch_terrain_raw(room: RoomName) -> Option<Terrain> {
        let mut raw = [0u8; TERRAIN_BYTES];
        // SAFETY: the host writes `TERRAIN_BYTES` bytes, the size of `raw`.
        let found = unsafe {
            get_terrain(i32::from(room.wx), i32::from(room.wy), raw.as_mut_ptr() as usize as i32)
        };
        (found != 0).then(|| Terrain::from_bytes(raw))
    }

    fn seed_cell<T>(slot: &mut Option<T>, prev_rev: u64, cur_rev: u64) -> OnceCell<T> {
        let cell = OnceCell::new();
        if prev_rev != 0
            && prev_rev == cur_rev
            && let Some(val) = slot.take()
        {
            let _ = cell.set(val);
        } else {
            *slot = None;
        }
        cell
    }

    fn parse_room_status_bytes(out: &[u8]) -> Option<RoomStatusInfo> {
        let &tag = out.first()?;
        let status = match tag {
            0 => RoomStatusKind::Normal,
            1 => RoomStatusKind::Closed,
            2 => RoomStatusKind::Novice,
            3 => RoomStatusKind::Respawn,
            _ => return None,
        };
        let end_time = if out.len() >= 6 && out[1] != 0 {
            Some(u32::from_le_bytes([out[2], out[3], out[4], out[5]]))
        } else {
            None
        };
        Some(RoomStatusInfo { status, end_time })
    }

    fn query_keyframe_flags() -> KeyframeFlags {
        let mut out = [0u8; 2];
        let n = call_host_ext(HOST_EXT_KEYFRAME_FLAG, &[], &mut out);
        if n >= 2 {
            KeyframeFlags { keyframe: out[0] != 0, cold_start: out[1] != 0 }
        } else {
            KeyframeFlags::default()
        }
    }

    struct WasmReadBackend {
        frame: TickFrame,
        is_keyframe: bool,
        is_cold_start: bool,
        terrains: RefCell<BTreeMap<RoomName, Option<Terrain>>>,
        queried_status: RefCell<BTreeMap<RoomName, Option<RoomStatusInfo>>>,
        raw_memory: OnceCell<Rc<Vec<u8>>>,
        orders: OnceCell<Vec<MarketOrder>>,
        market_history: OnceCell<Vec<MarketHistoryEntry>>,
        transactions: OnceCell<Vec<MarketTransaction>>,
        flags: OnceCell<Vec<Flag>>,
        power_creeps: OnceCell<Vec<PowerCreepAccount>>,
        room_status: OnceCell<BTreeMap<RoomName, RoomStatusInfo>>,
        usernames: OnceCell<BTreeMap<UserId, SmolStr>>,
        my_sites: OnceCell<Vec<(RoomName, ConstructionSite)>>,
        terminal_network: OnceCell<Option<TerminalNetwork>>,
        rules: OnceCell<ServerRules>,
        segments: OnceCell<BTreeMap<u8, String>>,
        own_order: OnceCell<Vec<ObjId>>,
        custom_resources: OnceCell<Vec<SmolStr>>,
        object_rooms: ObjectRooms,
    }

    impl WasmReadBackend {
        fn new(
            frame: TickFrame,
            terrains: BTreeMap<RoomName, Option<Terrain>>,
            cache: &mut ChannelCache,
            kf_flags: KeyframeFlags,
        ) -> Self {
            let revs = frame.header.channel_revs;
            let r = |ch: ChannelId| (cache.revs[ch.index()], revs[ch.index()]);
            let (pr, cr) = r(ChannelId::RawMemory);
            let raw_memory = seed_cell(&mut cache.raw_memory, pr, cr);
            let (pr, cr) = r(ChannelId::MarketOrders);
            let orders = seed_cell(&mut cache.orders, pr, cr);
            let (pr, cr) = r(ChannelId::MarketHistory);
            let market_history = seed_cell(&mut cache.market_history, pr, cr);
            let (pr, cr) = r(ChannelId::Transactions);
            let transactions = seed_cell(&mut cache.transactions, pr, cr);
            let (pr, cr) = r(ChannelId::Flags);
            let flags = seed_cell(&mut cache.flags, pr, cr);
            let (pr, cr) = r(ChannelId::PowerCreeps);
            let power_creeps = seed_cell(&mut cache.power_creeps, pr, cr);
            let (pr, cr) = r(ChannelId::RoomStatus);
            let room_status = seed_cell(&mut cache.room_status, pr, cr);
            let (pr, cr) = r(ChannelId::Usernames);
            let usernames = seed_cell(&mut cache.usernames, pr, cr);
            let (pr, cr) = r(ChannelId::MySites);
            let my_sites = seed_cell(&mut cache.my_sites, pr, cr);
            let (pr, cr) = r(ChannelId::TerminalNetwork);
            let terminal_network = seed_cell(&mut cache.terminal_network, pr, cr);
            let (pr, cr) = r(ChannelId::Rules);
            let rules = seed_cell(&mut cache.rules, pr, cr);
            let (pr, cr) = r(ChannelId::Segments);
            let segments = seed_cell(&mut cache.segments, pr, cr);
            let (pr, cr) = r(ChannelId::OwnOrder);
            let own_order = seed_cell(&mut cache.own_order, pr, cr);
            let (pr, cr) = r(ChannelId::CustomResources);
            let custom_resources = seed_cell(&mut cache.custom_resources, pr, cr);
            Self {
                frame,
                is_keyframe: kf_flags.keyframe,
                is_cold_start: kf_flags.cold_start,
                terrains: RefCell::new(terrains),
                queried_status: RefCell::new(BTreeMap::new()),
                raw_memory,
                orders,
                market_history,
                transactions,
                flags,
                power_creeps,
                room_status,
                usernames,
                my_sites,
                terminal_network,
                rules,
                segments,
                own_order,
                custom_resources,
                object_rooms: ObjectRooms::new(),
            }
        }

        fn fetch_channel(&self, ch: ChannelId) -> Vec<u8> {
            let bytes = fetch_channel_bytes(ch);
            #[cfg(feature = "blackbox")]
            capture(|cap| cap.channels.push((ch, bytes.clone())));
            bytes
        }

        fn save_back(self, st: &mut GuestState) {
            let revs = self.frame.header.channel_revs;
            st.channels.revs = revs;
            st.channels.raw_memory = self.raw_memory.into_inner();
            st.channels.orders = self.orders.into_inner();
            st.channels.market_history = self.market_history.into_inner();
            st.channels.transactions = self.transactions.into_inner();
            st.channels.flags = self.flags.into_inner();
            st.channels.power_creeps = self.power_creeps.into_inner();
            st.channels.room_status = self.room_status.into_inner();
            st.channels.usernames = self.usernames.into_inner();
            st.channels.my_sites = self.my_sites.into_inner();
            st.channels.terminal_network = self.terminal_network.into_inner();
            st.channels.rules = self.rules.into_inner();
            st.channels.segments = self.segments.into_inner();
            st.channels.own_order = self.own_order.into_inner();
            st.channels.custom_resources = self.custom_resources.into_inner();
            st.terrains = self.terrains.into_inner();
            for (_, room) in self.frame.rooms {
                st.room_pool.push(room);
            }
        }
    }

    impl ReadBackend for WasmReadBackend {
        fn time(&self) -> u32 {
            self.frame.header.time
        }

        fn user_id(&self) -> UserId {
            self.frame.header.user
        }

        fn user(&self) -> Option<&UserState> {
            self.frame.header.user_state.as_ref()
        }

        fn cpu(&self) -> CpuInfo {
            self.frame.header.cpu
        }

        fn cpu_used(&self) -> f64 {
            host_cpu_used()
        }

        fn rules(&self) -> &ServerRules {
            self.rules.get_or_init(|| {
                decode_rules(&self.fetch_channel(ChannelId::Rules)).unwrap_or_default()
            })
        }

        fn season12_score(&self) -> u64 {
            self.frame.header.season12_score
        }

        fn user_site_count(&self) -> usize {
            self.frame.header.user_site_count as usize
        }

        fn visible_rooms(&self) -> VisibleRoomsRef<'_> {
            VisibleRoomsRef::Owned(&self.frame.rooms)
        }

        fn room_of(&self, id: ObjId) -> Option<RoomName> {
            self.object_rooms.of(&self.frame.rooms).name(id)
        }

        fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
            if let Some(vis) = self.frame.rooms.get(&room) {
                return Some(Cow::Borrowed(&vis.terrain));
            }
            let mut cache = self.terrains.borrow_mut();
            if let Some(cached) = cache.get(&room) {
                return cached.clone().map(Cow::Owned);
            }
            let fetched = fetch_terrain_raw(room);
            cache.insert(room, fetched.clone());
            fetched.map(Cow::Owned)
        }

        fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool {
            let ans = host_has_terminal_connection(from, to);
            #[cfg(feature = "blackbox")]
            capture(|cap| {
                let mut inp = [0u8; 8];
                inp[0..2].copy_from_slice(&from.wx.to_le_bytes());
                inp[2..4].copy_from_slice(&from.wy.to_le_bytes());
                inp[4..6].copy_from_slice(&to.wx.to_le_bytes());
                inp[6..8].copy_from_slice(&to.wy.to_le_bytes());
                cap.host_exts.push((HOST_EXT_TERMINAL_CONN, inp.to_vec(), vec![u8::from(ans)]));
            });
            ans
        }

        fn terminal_network(&self) -> Option<&TerminalNetwork> {
            self.terminal_network
                .get_or_init(|| {
                    decode_terminal_network(&self.fetch_channel(ChannelId::TerminalNetwork))
                        .unwrap_or(None)
                })
                .as_ref()
        }

        fn orders(&self) -> &[MarketOrder] {
            self.orders.get_or_init(|| {
                decode_market_orders(&self.fetch_channel(ChannelId::MarketOrders))
                    .unwrap_or_default()
            })
        }

        fn market_history(&self) -> &[MarketHistoryEntry] {
            self.market_history.get_or_init(|| {
                decode_market_history(&self.fetch_channel(ChannelId::MarketHistory))
                    .unwrap_or_default()
            })
        }

        fn transactions(&self) -> &[MarketTransaction] {
            self.transactions.get_or_init(|| {
                decode_transactions(&self.fetch_channel(ChannelId::Transactions))
                    .unwrap_or_default()
            })
        }

        fn flags(&self) -> &[Flag] {
            self.flags.get_or_init(|| {
                decode_flags(&self.fetch_channel(ChannelId::Flags)).unwrap_or_default()
            })
        }

        fn power_creeps(&self) -> &[PowerCreepAccount] {
            self.power_creeps.get_or_init(|| {
                decode_power_creeps(&self.fetch_channel(ChannelId::PowerCreeps)).unwrap_or_default()
            })
        }

        fn my_construction_sites(&self) -> &[(RoomName, ConstructionSite)] {
            self.my_sites.get_or_init(|| {
                decode_my_sites(&self.fetch_channel(ChannelId::MySites)).unwrap_or_default()
            })
        }

        fn own_order(&self) -> &[ObjId] {
            self.own_order.get_or_init(|| {
                decode_own_order(&self.fetch_channel(ChannelId::OwnOrder)).unwrap_or_default()
            })
        }

        fn custom_resource_names(&self) -> &[SmolStr] {
            self.custom_resources.get_or_init(|| {
                decode_custom_resources(&self.fetch_channel(ChannelId::CustomResources))
                    .unwrap_or_default()
            })
        }

        fn room_status(&self, room: RoomName) -> Option<RoomStatusInfo> {
            if let Some(&info) = self.room_statuses().get(&room) {
                return Some(info);
            }
            let mut cache = self.queried_status.borrow_mut();
            if let Some(&cached) = cache.get(&room) {
                return cached;
            }
            let mut inp = [0u8; 4];
            inp[0..2].copy_from_slice(&room.wx.to_le_bytes());
            inp[2..4].copy_from_slice(&room.wy.to_le_bytes());
            let queried = self
                .host_ext_query(HOST_EXT_ROOM_STATUS, &inp)
                .and_then(|b| parse_room_status_bytes(&b));
            cache.insert(room, queried);
            queried
        }

        fn room_statuses(&self) -> &BTreeMap<RoomName, RoomStatusInfo> {
            self.room_status.get_or_init(|| {
                decode_room_status(&self.fetch_channel(ChannelId::RoomStatus)).unwrap_or_default()
            })
        }

        fn username(&self, user: UserId) -> Option<&str> {
            self.usernames
                .get_or_init(|| {
                    decode_usernames(&self.fetch_channel(ChannelId::Usernames)).unwrap_or_default()
                })
                .get(&user)
                .map(SmolStr::as_str)
        }

        fn raw_memory(&self) -> &[u8] {
            self.raw_memory.get_or_init(|| Rc::new(self.fetch_channel(ChannelId::RawMemory)))
        }

        fn segments(&self) -> &BTreeMap<u8, String> {
            self.segments.get_or_init(|| {
                if self.frame.loaded_segment_ids.is_empty() && !self.is_keyframe {
                    return BTreeMap::new();
                }
                decode_segments(&self.fetch_channel(ChannelId::Segments)).unwrap_or_default()
            })
        }

        fn segment(&self, id: u8) -> Option<&str> {
            if !self.is_keyframe && !self.frame.loaded_segment_ids.contains(&id) {
                return None;
            }
            self.segments().get(&id).map(String::as_str)
        }

        fn foreign_segment(&self) -> Option<&ForeignSegment> {
            self.frame.foreign_segment.as_ref()
        }

        fn host_ext_query(&self, tag: i32, input: &[u8]) -> Option<Vec<u8>> {
            let mut out = vec![0u8; 4096];
            let mut n = call_host_ext(tag, input, &mut out);
            if n < -1 {
                let need = (-n) as usize;
                out.resize(need, 0);
                n = call_host_ext(tag, input, &mut out);
            }
            if n < 0 {
                return None;
            }
            out.truncate(n as usize);
            #[cfg(feature = "blackbox")]
            capture(|cap| cap.host_exts.push((tag, input.to_vec(), out.clone())));
            Some(out)
        }

        fn is_keyframe(&self) -> bool {
            self.is_keyframe
        }

        fn is_cold_start(&self) -> bool {
            self.is_cold_start
        }
    }

    /// Memory, segments and the map visual may take 12.4 MB: their limits count UTF-16 units.
    const MAX_VISUAL_BYTES: usize = MAX_FLUSH_BATCH_BYTES - 13 * 1024 * 1024;

    struct WasmWriteBackend<'a> {
        /// `None` in the panic hook: the tick that owned it is dead.
        read: Option<&'a WasmReadBackend>,
        batch: TickBatch,
        room_slots: Vec<u32>,
        global_slots: Vec<u32>,
        pushed_count: u32,
        /// Of the visuals in `batch`.
        visual_bytes: usize,
        /// Of the whole tick, past what is flushed.
        written_segments: Vec<u8>,
        #[cfg(feature = "local-validate")]
        val_ctx: Option<IntentValidationCtx>,
        #[cfg(feature = "local-validate")]
        global_ctx: GlobalValidationCtx,
        out_buf: Vec<u8>,
        refusal_buf: Vec<u8>,
    }

    impl<'a> WasmWriteBackend<'a> {
        fn new(read: Option<&'a WasmReadBackend>, out_buf: Vec<u8>, refusal_buf: Vec<u8>) -> Self {
            Self {
                read,
                batch: TickBatch::default(),
                room_slots: Vec::new(),
                global_slots: Vec::new(),
                pushed_count: 0,
                visual_bytes: 0,
                written_segments: Vec::new(),
                #[cfg(feature = "local-validate")]
                val_ctx: None,
                #[cfg(feature = "local-validate")]
                global_ctx: GlobalValidationCtx::default(),
                out_buf,
                refusal_buf,
            }
        }

        #[cfg(feature = "local-validate")]
        fn init_validation_ctx<'c>(
            ctx: &'c mut Option<IntentValidationCtx>,
            read: &WasmReadBackend,
        ) -> &'c mut IntentValidationCtx {
            ctx.get_or_insert_with(|| {
                IntentValidationCtx::from_parts(
                    read.time(),
                    read.user_id(),
                    read.user().map_or(0, |u| u.gcl),
                    read.user_site_count(),
                    &read.frame.rooms,
                    read.my_construction_sites(),
                    read.room_statuses().clone(),
                )
            })
        }

        /// Hands the batch to the host and returns its refusals, `None` if it took nothing.
        fn send(&mut self) -> Option<Vec<IntentRefusal>> {
            let total_intents = self.batch.intents.len() + self.batch.global_intents.len();
            let max_refusal_bytes = refusals_capacity(total_intents).max(4096);
            if self.refusal_buf.len() < max_refusal_bytes {
                self.refusal_buf.resize(max_refusal_bytes, 0);
            }
            self.out_buf.clear();
            encode_tick_batch(&mut Writer::new(&mut self.out_buf), &self.batch);
            // SAFETY: both ranges are live buffers of the lengths given.
            let n = unsafe {
                flush_batch(
                    self.out_buf.as_ptr() as usize as i32,
                    self.out_buf.len() as i32,
                    self.refusal_buf.as_mut_ptr() as usize as i32,
                    self.refusal_buf.len() as i32,
                )
            };
            let refusal_slice = usize::try_from(n).ok().and_then(|n| self.refusal_buf.get(..n));
            #[cfg(feature = "blackbox")]
            capture(|cap| cap.record_flush(&self.batch, refusal_slice.unwrap_or(&[])));
            self.batch.clear();
            refusal_slice.and_then(|bytes| decode_refusals(bytes).ok())
        }

        fn flush_now(&mut self) -> Vec<IntentRefusal> {
            let total_intents = self.batch.intents.len() + self.batch.global_intents.len();
            let room_count = self.room_slots.len();
            let room_slots = std::mem::take(&mut self.room_slots);
            let global_slots = std::mem::take(&mut self.global_slots);
            self.pushed_count = 0;
            self.visual_bytes = 0;
            if self.batch.is_empty() {
                return Vec::new();
            }
            let Some(mut refusals) = self.send() else {
                return (0..total_intents as u32)
                    .map(|index| IntentRefusal { index, code: ErrorCode::InvalidArgs })
                    .collect();
            };
            for r in &mut refusals {
                let wire_idx = r.index as usize;
                let mapped = if wire_idx < room_count {
                    room_slots.get(wire_idx).copied()
                } else {
                    global_slots.get(wire_idx - room_count).copied()
                };
                if let Some(orig) = mapped {
                    r.index = orig;
                }
            }
            refusals.sort_by_key(|r| r.index);
            refusals
        }
    }

    impl WriteBackend for WasmWriteBackend<'_> {
        fn push_intent(&mut self, room: RoomName, intent: Intent) {
            let slot = self.pushed_count;
            self.pushed_count += 1;
            self.room_slots.push(slot);
            self.batch.intents.push((room, intent));
        }

        fn push_global(&mut self, intent: GlobalIntent) {
            let slot = self.pushed_count;
            self.pushed_count += 1;
            self.global_slots.push(slot);
            self.batch.global_intents.push(intent);
        }

        fn try_submit(&mut self, room_name: RoomName, intent: Intent) -> Result<(), ErrorCode> {
            #[cfg(feature = "local-validate")]
            if let Some(read) = self.read {
                let user = read.user_id();
                let time = read.time();
                let rooms = &read.frame.rooms;
                if let Some(room) = rooms.get(&room_name) {
                    let net = read.terminal_network();
                    let rooms = read.object_rooms.of(rooms);
                    let ctx = Self::init_validation_ctx(&mut self.val_ctx, read);
                    validate_visible_intent(room, &rooms, time, user, &intent, ctx, net)?;
                    ctx.record_accepted_intent(room, user, &intent);
                } else {
                    let sites = read.my_construction_sites().iter();
                    let sites = sites.filter(|(r, _)| *r == room_name).map(|(_, s)| s);
                    overtick_rules::validate_blind_intent(user, &intent, sites)?;
                }
            }
            self.push_intent(room_name, intent);
            Ok(())
        }

        fn try_submit_global(&mut self, intent: GlobalIntent) -> Result<(), ErrorCode> {
            #[cfg(feature = "local-validate")]
            if let Some(read) = self.read {
                let view = GlobalView {
                    time: read.time(),
                    user: read.user_id(),
                    account: read.user(),
                    room_in: |rn| read.frame.rooms.get(&rn),
                    // The host encodes the whole market for it.
                    orders: match intent {
                        GlobalIntent::Market(_) => read.orders().iter().collect(),
                        _ => Vec::new(),
                    },
                    power_creeps: read.power_creeps().iter().collect(),
                    flags: read.flags().iter().collect(),
                    terminal_network: read.terminal_network(),
                };
                validate_global_intent_view(&view, &intent, &self.global_ctx)?;
                self.global_ctx.record(read.user_id(), &intent);
            }
            self.push_global(intent);
            Ok(())
        }

        fn flush(&mut self) -> Vec<IntentRefusal> {
            self.flush_now()
        }

        fn set_raw_memory(&mut self, bytes: &[u8]) -> Result<(), ErrorCode> {
            validate_raw_memory(bytes)?;
            self.batch.updated_raw_memory = Some(bytes.to_vec());
            Ok(())
        }

        fn write_segment(&mut self, id: u8, data: &str) -> Result<(), ErrorCode> {
            let loaded =
                self.read.into_iter().flat_map(|r| r.frame.loaded_segment_ids.iter().copied());
            let written = self.written_segments.iter().copied();
            validate_segment_write(id, data, loaded.chain(written))?;
            self.written_segments.push(id);
            if let Some(slot) = self.batch.updated_segments.iter_mut().find(|(i, _)| *i == id) {
                slot.1 = data.to_owned();
            } else {
                self.batch.updated_segments.push((id, data.to_owned()));
            }
            Ok(())
        }

        fn set_active_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
            validate_active_segments(ids)?;
            self.batch.active_segments = Some(ids.to_vec());
            Ok(())
        }

        fn set_public_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
            validate_segment_ids(ids)?;
            self.batch.public_segments = Some(ids.to_vec());
            Ok(())
        }

        fn set_default_public_segment(&mut self, id: Option<u8>) -> Result<(), ErrorCode> {
            validate_segment_id(id)?;
            self.batch.default_public_segment = Some(id);
            Ok(())
        }

        fn set_active_foreign_segment(
            &mut self,
            username: Option<&str>,
            id: Option<u8>,
        ) -> Result<(), ErrorCode> {
            validate_segment_id(id)?;
            self.batch.active_foreign_segment = Some(match username {
                Some(u) => (u.to_owned(), id),
                None => (String::new(), None),
            });
            Ok(())
        }

        fn add_room_visual(&mut self, room: RoomName, data: &str) {
            // The host would refuse one over the limit, so it must not fill the batch.
            let mut visual = String::new();
            if append_visual(&mut visual, data, ROOM_VISUAL_MAX_LENGTH).is_err()
                || visual.is_empty()
            {
                return;
            }
            // Many rooms' visuals go ahead, or the batch would be too large for the host.
            if self.visual_bytes + data.len() > MAX_VISUAL_BYTES {
                let visuals = std::mem::take(&mut self.batch.visuals);
                let rest =
                    std::mem::replace(&mut self.batch, TickBatch { visuals, ..Default::default() });
                let _ = self.send();
                self.batch = rest;
                self.visual_bytes = 0;
            }
            self.visual_bytes += data.len();
            self.batch.visuals.push((room.to_string(), visual));
        }

        fn add_map_visual(&mut self, data: &str) {
            if data.is_empty() {
                return;
            }
            let entry = self.batch.map_visual.get_or_insert_with(String::new);
            let _ = append_visual(entry, data, overtick_types::constants::MAP_VISUAL_MAX_LENGTH);
        }

        fn log(&mut self, message: &str) {
            log_str(message);
        }

        fn host_ext_notify(&mut self, tag: i32, payload: &[u8]) {
            let _ = call_host_ext(tag, payload, &mut []);
        }

        #[cfg(feature = "blackbox")]
        fn set_blackbox(&mut self, cfg: BlackboxConfig) {
            with_running_tick(|cap| cap.cfg = Some(cfg));
        }
    }

    /// The panic hook may run over a borrow of the guest's state, and must not panic itself.
    #[cfg(feature = "blackbox")]
    fn with_running_tick(f: impl FnOnce(&mut TickCapture)) {
        GUEST.with(|cell| {
            if let Ok(mut st) = cell.try_borrow_mut()
                && let Some(cap) = st.blackbox.tick.as_mut()
            {
                f(cap);
            }
        });
    }

    #[cfg(feature = "blackbox")]
    fn capture(add: impl FnOnce(&mut TickCapture)) {
        with_running_tick(|cap| {
            if cap.on {
                add(cap);
            }
        });
    }

    #[cfg(feature = "blackbox")]
    fn emit_payload(payload: &[u8]) {
        let _ = call_host_ext(HOST_EXT_RECORD_EMIT, payload, &mut []);
    }

    #[cfg(feature = "blackbox")]
    fn emit_blackbox(st: &mut GuestState, mut cap: TickCapture) {
        let sink = st.blackbox.sink.take();
        let was_active = sink.is_some();
        let Some(cfg) = cap.cfg.take().or_else(|| sink.filter(|_| cap.panicked)) else {
            if was_active {
                st.blackbox.last_written_memory = None;
                emit_payload(&encode_control_payload(0, false));
            }
            return;
        };
        let keyframe_every = cfg.keyframe_every;
        st.blackbox.sink = Some(BlackboxConfig {
            sink_room: cfg.sink_room,
            keyframe_every,
            obs_json: String::new(),
            keyframe_segments: Vec::new(),
        });
        if !cap.on {
            emit_payload(&encode_control_payload(keyframe_every, true));
            return;
        }
        let (tick, is_keyframe) = (cap.time, cap.kf_flags.keyframe);
        if is_keyframe && !cap.channels.iter().any(|(c, _)| *c == ChannelId::RoomStatus) {
            cap.channels.push((ChannelId::RoomStatus, fetch_channel_bytes(ChannelId::RoomStatus)));
        }
        let prev_written = st.blackbox.last_written_memory.as_deref();
        if let Some((out, next_mem)) = encode_emit_payload(cfg, &st.inbound_buf, cap, prev_written)
        {
            if next_mem.is_some() {
                st.blackbox.last_written_memory = next_mem;
            }
            emit_payload(&out);
        } else {
            log_str(&format!("blackbox: tick {tick} is too large to record"));
            // What follows cannot build on it.
            st.blackbox.last_written_memory = None;
            emit_payload(&encode_control_payload(keyframe_every, !is_keyframe));
        }
    }

    #[cfg(feature = "blackbox")]
    fn record_panicked_tick() {
        GUEST.with(|cell| {
            if let Ok(mut st) = cell.try_borrow_mut()
                && let Some(cap) = st.blackbox.tick.take()
            {
                emit_blackbox(&mut st, TickCapture { panicked: true, ..cap });
            }
        });
    }

    fn log_str(message: &str) {
        if let Ok(len) = i32::try_from(message.len()) {
            // SAFETY: the host only reads the bytes of `message`.
            unsafe { log(message.as_ptr() as usize as i32, len) };
        }
    }

    /// Runs before the bot is built, so a panic in its `Default` is reported and a hook of its
    /// own comes later and wins.
    pub fn wasm_begin_tick<B: ScreepsBot + 'static>() {
        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            std::panic::set_hook(Box::new(|info| {
                let mut write_be = WasmWriteBackend::new(None, Vec::new(), Vec::new());
                B::on_panic(info, &mut TickOut::new(&mut write_be));
                let _ = write_be.flush_now();
                #[cfg(feature = "blackbox")]
                record_panicked_tick();
            }));
        });
        B::before_decode();
    }

    /// Decodes the `overtick-wire` frame the host wrote where [`wasm_alloc`] said, runs `bot.tick`, and flushes outputs.
    pub fn wasm_run_tick<B: ScreepsBot>(bot: &mut B, ptr: i32, len: i32) -> i32 {
        let (Ok(addr), Ok(byte_len)) = (usize::try_from(ptr), usize::try_from(len)) else {
            return TICK_ERR_INVALID_PTR;
        };
        let is_ours = GUEST.with(|cell| {
            let inbound = &cell.borrow().inbound_buf;
            inbound.as_ptr() as usize == addr && inbound.len() == byte_len
        });
        if !is_ours {
            return TICK_ERR_INVALID_PTR;
        }
        let Some((mut frame, missing_terrain, mut terrains, mut channels, out_buf, refusal_buf)) =
            GUEST.with(|cell| {
                let st = &mut *cell.borrow_mut();
                let decoded = decode_tick_frame_cached(
                    &st.inbound_buf,
                    &mut st.room_pool,
                    Some(&mut st.frame_cache),
                );
                let (frame, missing) = decoded
                    .map_err(|e| log_str(&format!("overtick: tick frame decode failed: {e}")))
                    .ok()?;
                Some((
                    frame,
                    missing,
                    std::mem::take(&mut st.terrains),
                    std::mem::take(&mut st.channels),
                    std::mem::take(&mut st.out_buf),
                    std::mem::take(&mut st.refusal_buf),
                ))
            })
        else {
            return TICK_ERR_DECODE;
        };
        let missing_count = missing_terrain.len();
        for rn in missing_terrain {
            let terrain = terrains
                .entry(rn)
                .or_insert_with(|| fetch_terrain_raw(rn))
                .clone()
                .unwrap_or_default();
            if let Some(r) = frame.rooms.get_mut(&rn) {
                r.terrain = terrain;
            }
        }
        if missing_count < frame.rooms.len() {
            for (&rn, r) in &frame.rooms {
                terrains.entry(rn).or_insert_with(|| Some(r.terrain.clone()));
            }
        }

        let kf_flags = query_keyframe_flags();
        let read_be = WasmReadBackend::new(frame, terrains, &mut channels, kf_flags);
        #[cfg(feature = "blackbox")]
        GUEST.with(|cell| {
            let mut st = cell.borrow_mut();
            st.blackbox.tick = Some(TickCapture {
                time: read_be.time(),
                kf_flags,
                on: st.blackbox.sink.is_some() || kf_flags.cold_start,
                held_memory: read_be.raw_memory.get().cloned(),
                ..TickCapture::default()
            });
        });
        let (out_buf, refusal_buf) = {
            let mut write_be = WasmWriteBackend::new(Some(&read_be), out_buf, refusal_buf);
            {
                let world = WorldView::new(&read_be);
                let mut out = TickOut::new(&mut write_be);
                bot.tick(&world, &mut out);
            }
            let _ = write_be.flush_now();
            (write_be.out_buf, write_be.refusal_buf)
        };
        GUEST.with(|cell| {
            let mut st = cell.borrow_mut();
            st.channels = channels;
            read_be.save_back(&mut st);
            st.out_buf = out_buf;
            st.refusal_buf = refusal_buf;
            #[cfg(feature = "blackbox")]
            if let Some(cap) = st.blackbox.tick.take() {
                emit_blackbox(&mut st, cap);
            }
        });
        TICK_OK
    }
}

#[cfg(target_arch = "wasm32")]
pub use guest::{wasm_alloc, wasm_begin_tick, wasm_run_tick};

/// Exports a `ScreepsBot + Default` as a unified `overtick-wire` guest module on `wasm32`,
/// runnable natively in `overtick-server` (Wasmtime) AND on Official Screeps via `bridge.js`.
#[macro_export]
macro_rules! export_bot {
    ($bot_ty:ty) => {
        #[cfg(target_arch = "wasm32")]
        #[allow(unsafe_code)]
        mod __overtick_wasm_export {
            use std::cell::RefCell;

            use super::*;

            thread_local! {
                static BOT_INSTANCE: RefCell<Option<$bot_ty>> = const { RefCell::new(None) };
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn overtick_alloc(len: i32) -> i32 {
                $crate::wasm_abi::wasm_alloc(len)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn overtick_tick(ptr: i32, len: i32) -> i32 {
                $crate::wasm_abi::wasm_begin_tick::<$bot_ty>();
                BOT_INSTANCE.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let bot = slot.get_or_insert_with(<$bot_ty as Default>::default);
                    $crate::wasm_abi::wasm_run_tick(bot, ptr, len)
                })
            }
        }
    };
}
