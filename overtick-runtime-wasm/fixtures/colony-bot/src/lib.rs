use std::collections::BTreeMap;

use overtick_sdk::{
    BlackboxConfig, BodyPartType, CreepView, ErrorCode, ObjId, ResourceType, RoomName, RoomView,
    ScreepsBot, StructureData, TickOut, WorldView,
};

#[derive(Debug, Default)]
pub struct ColonyBot {
    pub ticks_run: u32,
    pub spawn_seq: u32,
    working: BTreeMap<ObjId, bool>,
    recording: bool,
    /// Reads its Memory once and never writes it.
    watching: bool,
}

impl ColonyBot {
    fn run_spawn(&mut self, room: RoomView<'_>, out: &mut TickOut<'_>) {
        if room.my_creeps().count() >= 2 || room.energy_available() < 200 {
            return;
        }
        let Some(spawn) = room.my_spawns().next() else {
            return;
        };
        if matches!(spawn.data, StructureData::Spawn { spawning: Some(_), .. }) {
            return;
        }
        self.spawn_seq += 1;
        let name = format!("w{}", self.spawn_seq);
        let body = vec![BodyPartType::Work, BodyPartType::Carry, BodyPartType::Move];
        let _ = out.spawn(room.name, spawn.id).spawn_creep(name, body);
    }

    fn run_creep(
        &mut self,
        world: &WorldView<'_>,
        room: RoomView<'_>,
        creep: CreepView<'_>,
        out: &mut TickOut<'_>,
    ) {
        let carried = creep.creep.store.amount(ResourceType::Energy);
        let free_cap = creep.creep.store.free_for(ResourceType::Energy);
        let working = self.working.entry(creep.id()).or_insert(false);
        if *working && carried == 0 {
            *working = false;
        } else if !*working && free_cap == 0 {
            *working = true;
        }

        let mut cmd = out.creep(creep);
        if !*working {
            if let Some(src) = room.sources().first()
                && cmd.harvest(src.id) == Err(ErrorCode::NotInRange)
            {
                let _ = cmd.move_towards(world, room.name, src.pos, 1);
            }
            return;
        }

        if let Some(spawn) = room.my_spawns().find(|s| s.store.free_for(ResourceType::Energy) > 0) {
            if cmd.transfer(spawn.id, ResourceType::Energy, None) == Err(ErrorCode::NotInRange) {
                let _ = cmd.move_towards(world, room.name, spawn.pos, 1);
            }
            return;
        }

        if let Some(ctrl) = room.controller()
            && cmd.upgrade_controller(ctrl.id) == Err(ErrorCode::NotInRange)
        {
            let _ = cmd.move_towards(world, room.name, ctrl.pos, 3);
        }
    }
}

impl ScreepsBot for ColonyBot {
    fn tick(&mut self, world: &WorldView<'_>, out: &mut TickOut<'_>) {
        if self.ticks_run == 0 {
            let saved = world.raw_memory();
            self.watching = saved == b"watch";
            self.recording = self.watching || saved == b"record";
            let saved = std::str::from_utf8(saved).ok();
            self.ticks_run = saved.and_then(|text| text.parse().ok()).unwrap_or(0);
        }
        if world.raw_memory() == b"status" {
            for room in ["W0N0", "W99N99"].map(|name| name.parse().unwrap()) {
                out.log(&format!("{room} {:?}", world.room_status(room).map(|r| r.status)));
            }
        }
        self.ticks_run += 1;
        if !self.watching {
            let _ = out.set_raw_memory(self.ticks_run.to_string().as_bytes());
        }

        let Some(home) = world.rooms().next() else {
            return;
        };

        if self.recording {
            out.set_blackbox(BlackboxConfig {
                sink_room: home.name,
                keyframe_every: 10,
                obs_json: String::new(),
                keyframe_segments: Vec::new(),
            });
            out.flush();
            let has_bomb = home.my_creeps().any(|c| c.name() == "boom");
            assert!(
                !has_bomb,
                "boom after {} ticks, {} flags",
                self.ticks_run,
                world.flags().len()
            );
        }

        if home.my_creeps().any(|c| c.name() == "painter") {
            let drawing = "x".repeat(450 * 1024);
            for x in 0..40 {
                out.add_room_visual(RoomName::from_coords(x, 0), &drawing);
            }
        }

        if self.ticks_run == 1 {
            out.log("colony online");
        }

        self.run_spawn(home, out);

        for creep in home.my_creeps().filter(|c| !c.creep.spawning) {
            self.run_creep(world, home, creep, out);
        }
    }
}

overtick_sdk::export_bot!(ColonyBot);
