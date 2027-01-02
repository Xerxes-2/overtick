use bot::StarterBot;
use overtick_engine::{RoomState, SimRunner, load_screeps_world_str};
use overtick_sdk::{
    BodyPartType, Creep, NativeBotAdapter, ObjId, Pos, StructureData, StructureType, UserId,
};

struct Game {
    sim: SimRunner,
    me: UserId,
}

impl Game {
    /// A room with nothing but a spawn.
    fn new() -> Self {
        let saved = load_screeps_world_str(include_str!("room.json")).unwrap();
        let me = saved.user_ids["me"];
        let mut sim = SimRunner::new(saved.world);
        sim.seat_bot(me, "me", Box::new(NativeBotAdapter::new(StarterBot::default())));
        Self { sim, me }
    }

    fn run(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.sim.run_ticks(1);
            for line in self.sim.last_logs(self.me) {
                println!("{}: {line}", self.sim.world().time);
            }
        }
        let room = self.room();
        println!(
            "tick {}: level {}, {} creeps, {} extensions",
            self.sim.world().time,
            self.level(),
            room.creeps.len(),
            self.count(StructureType::Extension),
        );
    }

    fn room(&self) -> &RoomState {
        self.sim.world().rooms.values().next().unwrap()
    }

    fn level(&self) -> u8 {
        match self.room().controller().unwrap().data {
            StructureData::Controller { level, .. } => level,
            _ => unreachable!(),
        }
    }

    fn count(&self, kind: StructureType) -> usize {
        self.room().structures.iter().filter(|s| s.structure_type() == kind).count()
    }
}

/// `cargo test the_room_grows -- --nocapture` shows how it goes.
#[test]
fn the_room_grows() {
    let mut game = Game::new();
    for _ in 0..10 {
        game.run(1_000);
    }
    assert!(game.level() >= 3);
    assert_eq!(game.count(StructureType::Extension), 10);
    assert_eq!(game.count(StructureType::Tower), 1);
    assert_eq!(game.count(StructureType::Container), 2);
}

#[test]
fn it_recovers_when_all_creeps_die() {
    let mut game = Game::new();
    game.run(3_000);
    game.sim.world_mut().rooms.values_mut().for_each(|room| room.creeps.clear());
    game.run(1_500);
    assert!(game.room().creeps.len() >= 6);
}

#[test]
fn the_tower_kills_an_invader() {
    let mut game = Game::new();
    game.run(10_000);
    assert_eq!(game.count(StructureType::Tower), 1);
    let id = ObjId::from_u64(1);
    let body = [BodyPartType::Attack, BodyPartType::Move];
    let invader = Creep::new(id, "invader", UserId::INVADER, Pos::new(20, 42).unwrap(), &body);
    game.sim.world_mut().rooms.values_mut().for_each(|room| room.creeps.push(invader.clone()));
    game.run(20);
    assert!(game.room().creep(id).is_none());
}
