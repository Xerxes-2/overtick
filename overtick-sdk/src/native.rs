use std::{borrow::Cow, cell::OnceCell, collections::BTreeMap};

use overtick_engine::runtime::{Bot, IntentSink, WorldSnapshot};
use overtick_rules::ObjectRooms;
use overtick_types::{
    ConstructionSite, CpuInfo, ErrorCode, Flag, ForeignSegment, GlobalIntent, Intent,
    IntentRefusal, MarketHistoryEntry, MarketOrder, MarketTransaction, ObjId, PowerCreepAccount,
    RoomName, RoomStatusInfo, ServerRules, TerminalNetwork, Terrain, UserId, UserState,
};
use smol_str::SmolStr;

use crate::{
    ScreepsBot, TickOut, WorldView,
    out::WriteBackend,
    view::{ReadBackend, VisibleRoomsRef},
};

/// Zero-copy native read backend wrapping `&WorldSnapshot` with lazy `OnceCell` slices.
pub struct NativeReadBackend<'a> {
    snapshot: &'a WorldSnapshot<'a>,
    orders: OnceCell<Vec<MarketOrder>>,
    transactions: OnceCell<Vec<MarketTransaction>>,
    flags: OnceCell<Vec<Flag>>,
    power_creeps: OnceCell<Vec<PowerCreepAccount>>,
    my_sites: OnceCell<Vec<(RoomName, ConstructionSite)>>,
    own_order: OnceCell<Vec<ObjId>>,
    object_rooms: ObjectRooms,
    is_cold_start: bool,
}

impl std::fmt::Debug for NativeReadBackend<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeReadBackend")
            .field("time", &self.snapshot.time())
            .field("user", &self.snapshot.user_id())
            .finish()
    }
}

impl<'a> NativeReadBackend<'a> {
    #[must_use]
    pub const fn new(snapshot: &'a WorldSnapshot<'a>) -> Self {
        Self {
            snapshot,
            orders: OnceCell::new(),
            transactions: OnceCell::new(),
            flags: OnceCell::new(),
            power_creeps: OnceCell::new(),
            my_sites: OnceCell::new(),
            own_order: OnceCell::new(),
            object_rooms: ObjectRooms::new(),
            is_cold_start: false,
        }
    }
}

impl ReadBackend for NativeReadBackend<'_> {
    fn time(&self) -> u32 {
        self.snapshot.time()
    }

    fn user_id(&self) -> UserId {
        self.snapshot.user_id()
    }

    fn user(&self) -> Option<&UserState> {
        self.snapshot.user()
    }

    fn cpu(&self) -> CpuInfo {
        self.snapshot.cpu_info()
    }

    fn cpu_used(&self) -> f64 {
        0.0
    }

    fn rules(&self) -> &ServerRules {
        self.snapshot.rules()
    }

    fn season12_score(&self) -> u64 {
        self.snapshot.season12_score()
    }

    fn user_site_count(&self) -> usize {
        self.my_construction_sites().len()
    }

    fn visible_rooms(&self) -> VisibleRoomsRef<'_> {
        VisibleRoomsRef::Borrowed(self.snapshot.rooms())
    }

    fn room_of(&self, id: ObjId) -> Option<RoomName> {
        self.object_rooms.of(self.snapshot.rooms()).name(id)
    }

    fn terrain(&self, room: RoomName) -> Option<Cow<'_, Terrain>> {
        self.snapshot.terrain_ref(room).map(Cow::Borrowed)
    }

    fn has_terminal_connection(&self, from: RoomName, to: RoomName) -> bool {
        self.snapshot.has_terminal_connection(from, to)
    }

    fn terminal_network(&self) -> Option<&TerminalNetwork> {
        self.snapshot.terminal_network()
    }

    fn orders(&self) -> &[MarketOrder] {
        self.orders.get_or_init(|| self.snapshot.orders())
    }

    fn market_history(&self) -> &[MarketHistoryEntry] {
        &self.snapshot.world().market_history
    }

    fn transactions(&self) -> &[MarketTransaction] {
        self.transactions.get_or_init(|| self.snapshot.my_transactions())
    }

    fn flags(&self) -> &[Flag] {
        self.flags.get_or_init(|| self.snapshot.my_flags())
    }

    fn power_creeps(&self) -> &[PowerCreepAccount] {
        self.power_creeps.get_or_init(|| self.snapshot.my_power_creeps())
    }

    fn my_construction_sites(&self) -> &[(RoomName, ConstructionSite)] {
        self.my_sites.get_or_init(|| self.snapshot.my_construction_sites())
    }

    fn own_order(&self) -> &[ObjId] {
        self.own_order.get_or_init(|| self.snapshot.own_order())
    }

    fn custom_resource_names(&self) -> &[SmolStr] {
        &[]
    }

    fn room_status(&self, room: RoomName) -> Option<RoomStatusInfo> {
        self.snapshot.room_status(room)
    }

    fn room_statuses(&self) -> &BTreeMap<RoomName, RoomStatusInfo> {
        &self.snapshot.world().room_status
    }

    fn username(&self, user: UserId) -> Option<&str> {
        if user == UserId::INVADER {
            return Some(overtick_types::constants::INVADER_USERNAME);
        }
        if user == UserId::SOURCE_KEEPER {
            return Some(overtick_types::constants::SOURCE_KEEPER_USERNAME);
        }
        self.snapshot.world().users.get(&user).map(|u| u.username.as_str())
    }

    fn raw_memory(&self) -> &[u8] {
        self.snapshot.raw_memory()
    }

    fn is_cold_start(&self) -> bool {
        self.is_cold_start
    }

    fn segments(&self) -> &BTreeMap<u8, String> {
        self.snapshot.segments()
    }

    fn foreign_segment(&self) -> Option<&ForeignSegment> {
        self.snapshot.foreign_segment()
    }
}

/// Zero-copy native write backend wrapping `&mut IntentSink`.
pub struct NativeWriteBackend<'a, 'b> {
    sink: &'a mut IntentSink<'b>,
    pending_refusals: Vec<IntentRefusal>,
    pushed_count: u32,
    logs: Vec<String>,
}

impl std::fmt::Debug for NativeWriteBackend<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeWriteBackend")
            .field("cpu_used", &self.sink.cpu_used())
            .field("logs", &self.logs.len())
            .finish()
    }
}

impl<'a, 'b> NativeWriteBackend<'a, 'b> {
    pub fn new(sink: &'a mut IntentSink<'b>) -> Self {
        Self { sink, pending_refusals: Vec::new(), pushed_count: 0, logs: Vec::new() }
    }
}

impl WriteBackend for NativeWriteBackend<'_, '_> {
    fn push_intent(&mut self, room: RoomName, intent: Intent) {
        let idx = self.pushed_count;
        self.pushed_count += 1;
        if let Err(code) = self.sink.submit(room, intent) {
            self.pending_refusals.push(IntentRefusal { index: idx, code });
        }
    }

    fn push_global(&mut self, intent: GlobalIntent) {
        let idx = self.pushed_count;
        self.pushed_count += 1;
        if let Err(code) = self.sink.submit_global(intent) {
            self.pending_refusals.push(IntentRefusal { index: idx, code });
        }
    }

    fn try_submit(&mut self, room: RoomName, intent: Intent) -> Result<(), ErrorCode> {
        self.sink.submit(room, intent)?;
        self.pushed_count += 1;
        Ok(())
    }

    fn try_submit_global(&mut self, intent: GlobalIntent) -> Result<(), ErrorCode> {
        self.sink.submit_global(intent)?;
        self.pushed_count += 1;
        Ok(())
    }

    fn flush(&mut self) -> Vec<IntentRefusal> {
        self.pushed_count = 0;
        std::mem::take(&mut self.pending_refusals)
    }

    fn set_raw_memory(&mut self, bytes: &[u8]) -> Result<(), ErrorCode> {
        self.sink.set_raw_memory(bytes.to_vec())
    }

    fn write_segment(&mut self, id: u8, data: &str) -> Result<(), ErrorCode> {
        self.sink.write_segment(id, data.to_owned())
    }

    fn set_active_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
        self.sink.set_active_segments(ids.to_vec())
    }

    fn set_public_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
        self.sink.set_public_segments(ids.to_vec())
    }

    fn set_default_public_segment(&mut self, id: Option<u8>) -> Result<(), ErrorCode> {
        self.sink.set_default_public_segment(id)
    }

    fn set_active_foreign_segment(
        &mut self,
        username: Option<&str>,
        id: Option<u8>,
    ) -> Result<(), ErrorCode> {
        self.sink.set_active_foreign_segment(username.map(str::to_owned), id)
    }

    fn add_room_visual(&mut self, room: RoomName, data: &str) {
        let _ = self.sink.add_room_visual(room, data);
    }

    fn add_map_visual(&mut self, data: &str) {
        let _ = self.sink.add_map_visual(data);
    }

    fn log(&mut self, message: &str) {
        self.sink.log(message);
        self.logs.push(message.to_owned());
    }
}

/// Adapts any `ScreepsBot` to plug directly into `overtick_engine::SimRunner` or `overtick-server`.
#[derive(Debug)]
pub struct NativeBotAdapter<B> {
    bot: B,
    has_run: bool,
}

impl<B> NativeBotAdapter<B> {
    #[must_use]
    pub const fn new(bot: B) -> Self {
        Self { bot, has_run: false }
    }
}

impl<B: ScreepsBot> Bot for NativeBotAdapter<B> {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
        let mut read_be = NativeReadBackend::new(snapshot);
        read_be.is_cold_start = !std::mem::replace(&mut self.has_run, true);
        let mut write_be = NativeWriteBackend::new(sink);
        {
            let world = WorldView::new(&read_be);
            let mut out = TickOut::new(&mut write_be);
            self.bot.tick(&world, &mut out);
        }
    }
}

#[cfg(test)]
mod tests {
    use overtick_engine::{SimRunner, UnlimitedMeter, World};
    use overtick_types::{
        BodyPartType, Color, Creep, OrderType, Pos, ResourceType, RoomState, RoomStatusKind,
        Source, Store, Structure, StructureData, TileTerrain,
    };

    use super::*;

    #[test]
    fn a_refusal_names_its_intent_after_a_checked_one() {
        let user = UserId(1);
        let mut world = World::new(1);
        world.register_user(user, "alice");
        let home: RoomName = "W1N1".parse().unwrap();
        let at = Pos::new(10, 10).unwrap();
        let mut room = overtick_types::RoomState::empty(home, Terrain::plain());
        let body = [overtick_types::BodyPartType::Move];
        room.creeps.push(overtick_types::Creep::new(ObjId::from_u64(5), "eye", user, at, &body));
        world.insert_room(room);
        world.set_room_status("W9N9".parse().unwrap(), RoomStatusKind::Novice, Some(9));
        let snapshot = WorldSnapshot::for_user(&world, user);
        let status = |name: &str| snapshot.room_status(name.parse().unwrap()).unwrap().status;
        assert_eq!(status("W1N1"), RoomStatusKind::Normal);
        assert_eq!(status("W9N9"), RoomStatusKind::Novice);
        assert_eq!(status("W5N5"), RoomStatusKind::Closed, "not in this world");
        let mut meter = UnlimitedMeter::default();
        let mut sink = IntentSink::new(&snapshot, &mut meter);
        let mut backend = NativeWriteBackend::new(&mut sink);
        let mut out = TickOut::new(&mut backend);

        let flag = |out: &mut TickOut<'_>, room: &str| {
            out.create_flag(room.parse().unwrap(), at, "here", Color::Red, Color::Red)
        };
        assert_eq!(flag(&mut out, "W5N5"), Err(ErrorCode::NotFound));
        assert_eq!(flag(&mut out, "W1N1"), Ok(()));
        out.push_global(GlobalIntent::Flag(overtick_types::FlagAction::Remove {
            name: "none".into(),
        }));
        assert_eq!(out.flush(), [IntentRefusal { index: 1, code: ErrorCode::NotFound }]);
        let order = out.market().create_order(OrderType::Buy, ResourceType::Energy, 1, 0, home);
        assert_eq!(order, Err(ErrorCode::InvalidArgs));
    }

    struct Walker(RoomName, Pos, u32);
    impl crate::ScreepsBot for Walker {
        fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
            let creep = world.my_creeps().find(|c| c.name() == "walker").unwrap();
            let moved = out.creep(creep).move_towards(world, self.0, self.1, self.2);
            out.log(&format!("{moved:?}"));
        }
    }

    const ME: UserId = UserId(1);

    #[test]
    fn an_object_is_in_the_room_that_holds_it() {
        let rooms = ["W1N1", "W2N1"].map(|name| {
            let mut room = RoomState::empty(name.parse().unwrap(), Terrain::plain());
            let id = if name == "W1N1" { 5 } else { 6 };
            room.creeps.push(creep(id, name, ME, 20));
            room
        });
        let mut world = World::new(1);
        rooms.into_iter().for_each(|room| world.insert_room(room));
        let snapshot = WorldSnapshot::for_user(&world, ME);
        let backend = NativeReadBackend::new(&snapshot);
        let view = WorldView::new(&backend);
        let room_of = |id| view.room_of(ObjId::from_u64(id)).map(|name| name.to_string());
        assert_eq!(room_of(5).as_deref(), Some("W1N1"));
        assert_eq!(room_of(6).as_deref(), Some("W2N1"));
        assert_eq!(room_of(7), None);
    }

    /// Where a creep gets from (20, 20) of the first room in `ticks`.
    fn walk(rooms: Vec<RoomState>, to: (RoomName, Pos), range: u32, ticks: u32) -> (RoomName, Pos) {
        let id = ObjId::from_u64(5);
        let mut world = World::new(1);
        let home = rooms[0].name;
        rooms.into_iter().for_each(|r| world.insert_room(r));
        world.rooms.get_mut(&home).unwrap().creeps.push(creep(5, "walker", ME, 20));
        let mut sim = SimRunner::new(world);
        sim.seat_bot(ME, "me", Box::new(NativeBotAdapter::new(Walker(to.0, to.1, range))));
        sim.run_ticks(ticks);
        assert_eq!(sim.last_logs(ME), ["Ok(())"]);
        let mut rooms = sim.world().rooms.iter();
        rooms.find_map(|(name, r)| Some((*name, r.creep(id)?.pos))).unwrap()
    }

    fn at(x: u8, y: u8) -> Pos {
        Pos::new(x, y).unwrap()
    }

    fn creep(id: u64, name: &str, owner: UserId, x: u8) -> Creep {
        Creep::new(ObjId::from_u64(id), name, owner, at(x, 20), &[BodyPartType::Move])
    }

    fn structure(x: u8, y: u8, owner: Option<UserId>, data: StructureData) -> Structure {
        Structure {
            id: ObjId::from_u64(u64::from(x) * 50 + u64::from(y) + 100),
            pos: at(x, y),
            owner,
            hits: 5000,
            hits_max: 5000,
            store: Store::default(),
            off: false,
            data,
        }
    }

    #[test]
    fn a_bot_starts_cold_once() {
        struct Starts;
        impl ScreepsBot for Starts {
            fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
                out.log(&world.is_cold_start().to_string());
            }
        }
        let mut world = World::new(1);
        world.register_user(UserId(1), "alice");
        world.insert_room(RoomState::empty("W1N1".parse().unwrap(), Terrain::plain()));
        let mut sim = SimRunner::new(world);
        sim.seat_bot(UserId(1), "alice", Box::new(NativeBotAdapter::new(Starts)));
        for expected in ["true", "false"] {
            sim.run_ticks(1);
            assert_eq!(sim.last_logs(UserId(1)), [expected]);
        }
    }

    #[test]
    fn move_towards_leaves_the_room() {
        let (west, east) = ("W0N1".parse().unwrap(), "E0N1".parse().unwrap());
        let plain = |name| RoomState::empty(name, Terrain::plain());
        let arrived = walk(vec![plain(west), plain(east)], (east, at(4, 20)), 1, 32);
        assert!(arrived.0 == east && arrived.1.is_near_to(at(4, 20)), "{arrived:?}");
    }

    #[test]
    fn move_towards_goes_around_what_official_paths_do() {
        let home: RoomName = "W1N1".parse().unwrap();
        let far = "W5N5".parse().unwrap();
        // A wall, and a road through it as the only way.
        let mut terrain = Terrain::plain();
        for y in 0..50 {
            terrain.set(at(24, y), TileTerrain::Wall);
        }
        let plain = RoomState::empty(home, Terrain::plain());
        let road = StructureData::Road { next_decay_time: 5000 };
        let mut tunnel = RoomState::empty(home, terrain);
        tunnel.structures.push(structure(24, 20, None, road.clone()));

        let mut with_portal = plain.clone();
        with_portal.structures.push(structure(
            22,
            20,
            None,
            StructureData::Portal {
                destination_room: far,
                destination_pos: at(5, 5),
                decay_time: None,
                unstable_time: None,
            },
        ));
        let mut with_source = plain.clone();
        with_source.sources.push(Source {
            id: ObjId::from_u64(8),
            pos: at(22, 20),
            energy: 0,
            energy_capacity: 0,
            next_regeneration_time: None,
            invader_harvested: 0,
        });
        let mut with_creep = tunnel.clone();
        with_creep.creeps.push(creep(6, "asleep", ME, 22));
        for (case, room) in
            [("portal", with_portal), ("source", with_source), ("creep", with_creep)]
        {
            let (name, pos) = walk(vec![room], (home, at(27, 20)), 1, 12);
            assert!(name == home && pos.range_to(at(27, 20)) == 1, "{case}: {name} {pos:?}");
        }

        // In the player's own safe mode, creeps of others can be walked through.
        let mut safe = tunnel;
        safe.creeps.push(creep(7, "foe", UserId(2), 24));
        let controller = StructureData::Controller {
            level: 1,
            progress: 0,
            downgrade_time: None,
            safe_mode: Some(1000),
            safe_mode_available: 0,
            safe_mode_cooldown: None,
            upgrade_blocked: None,
            reservation: None,
            sign: None,
        };
        safe.structures.push(structure(5, 5, Some(ME), controller));
        assert_eq!(walk(vec![safe], (home, at(27, 20)), 1, 12).1, at(26, 20));

        // The creep at the target may leave, so it waits beside it.
        let mut taken = plain;
        taken.creeps.push(creep(6, "asleep", ME, 23));
        let waits = |ticks| walk(vec![taken.clone()], (home, at(23, 20)), 0, ticks).1;
        assert!(waits(8).is_near_to(at(23, 20)) && waits(9) == waits(8));
    }
}
