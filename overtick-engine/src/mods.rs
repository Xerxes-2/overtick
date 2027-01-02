use std::borrow::Cow;

use overtick_types::{ModCommand, ModInput, ModOutput};

use crate::{
    meter::RuleMod,
    processor::harvest::create_dropped_resource,
    state::{RoomIdGen, World},
};

/// Code from outside the engine that changes a world after each tick.
pub trait ModCode: Send + Sync {
    /// `None` if the code failed: the world then goes on without this turn.
    fn turn(&self, input: &ModInput<'_>) -> Option<ModOutput>;
}

impl<F: Fn(&ModInput<'_>) -> ModOutput + Send + Sync> ModCode for F {
    fn turn(&self, input: &ModInput<'_>) -> Option<ModOutput> {
        Some(self(input))
    }
}

/// Runs a [`ModCode`] as a [`RuleMod`].
#[derive(Debug, Clone)]
pub struct CodeMod<C>(pub C);

impl<C: ModCode> RuleMod for CodeMod<C> {
    fn post_global_tick(&self, world: &mut World) {
        let output = self.0.turn(&ModInput {
            time: world.time,
            state: Cow::Borrowed(&world.mod_state),
            rooms: world.rooms.values().map(|room| Cow::Borrowed(&**room)).collect(),
            users: Cow::Borrowed(&world.users),
        });
        let Some(output) = output else { return };
        world.mod_state = output.state;
        for command in output.commands {
            run_command(world, command);
        }
    }
}

fn run_command(world: &mut World, command: ModCommand) {
    let time = world.time;
    match command {
        ModCommand::Creep { room, mut creep } => {
            let new_id = world.alloc_global_id(time);
            let Some(state) = world.rooms.get_mut(&room) else { return };
            if let Some(old) = state.creeps.iter_mut().find(|old| old.id == creep.id) {
                *old = *creep;
            } else {
                creep.id = new_id;
                state.creeps.push(*creep);
            }
            world.active_rooms.insert(room);
        }
        ModCommand::Drop { room, pos, resource, amount } => {
            let mut ids = RoomIdGen::global(world.next_global_seq(), time);
            let Some(state) = world.rooms.get_mut(&room) else { return };
            create_dropped_resource(state, &mut ids, pos, resource, amount);
            world.set_next_global_seq(ids.next_seq());
            world.active_rooms.insert(room);
        }
        ModCommand::Score { user, points } => {
            if let Some(user) = world.users.get_mut(&user) {
                user.gcl = user.gcl.saturating_add(points);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use overtick_types::{Creep, ObjId, Pos, ResourceType, RoomName, RoomState, Terrain, UserId};

    use super::*;

    #[test]
    fn commands_change_the_world_and_pass_over_what_is_not_there() {
        let (here, nowhere): (RoomName, RoomName) =
            ("W1N1".parse().unwrap(), "W9N9".parse().unwrap());
        let (user, pos) = (UserId(10), Pos::new(20, 20).unwrap());
        let code = move |input: &ModInput<'_>| {
            let creep = input.room(here).unwrap().creeps.first();
            let creep = creep.cloned().map_or_else(
                || Creep::new(ObjId::from_u64(0), "new", user, pos, &[]),
                |old| Creep { name: "changed".into(), ..old },
            );
            let in_room = |room| {
                [
                    ModCommand::Creep { room, creep: Box::new(creep.clone()) },
                    ModCommand::Drop { room, pos, resource: ResourceType::Energy, amount: 50 },
                ]
            };
            let score = |user| ModCommand::Score { user, points: 5 };
            let commands = [in_room(nowhere), in_room(here), [score(UserId(99)), score(user)]];
            ModOutput { state: vec![1], commands: commands.concat(), logs: Vec::new() }
        };
        let mut world = World::new(1);
        world.register_user(user, "alice");
        world.insert_room(RoomState::empty(here, Terrain::plain()));
        for name in ["new", "changed"] {
            CodeMod(code).post_global_tick(&mut world);
            let creeps = &world.rooms[&here].creeps;
            assert_eq!(creeps.iter().map(|c| &*c.name).collect::<Vec<_>>(), [name]);
            assert_ne!(creeps[0].id, ObjId::from_u64(0));
        }
        assert_eq!(world.rooms[&here].resources[0].amount, 100);
        assert_eq!((world.users[&user].gcl, world.mod_state), (10, vec![1]));
        assert_eq!(world.rooms.len(), 1);
    }
}
