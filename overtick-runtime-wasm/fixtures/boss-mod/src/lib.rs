//! A boss in the room without a controller. Who kills it can take the boosts it leaves.

use overtick_sdk::{
    BodyPart, BodyPartType, Creep, ObjId, Pos, ResourceType, Tombstone, UserId,
    constants::CREEP_LIFE_TIME,
    mods::{ModCommand, ModInput, ModOutput},
};

const FIRST: u32 = 10_000;
/// From the death of one boss to the next.
const PAUSE: u32 = 3_000;
const NAME: &str = "boss";
/// Takes 8 creeps of 10 RANGED_ATTACK and 10 MOVE, or 6 with boosts of tier 1. With a HEAL, it would flee.
const BODY: [(BodyPartType, usize, ResourceType); 4] = [
    (BodyPartType::Tough, 10, ResourceType::CatalyzedGhodiumAlkalide),
    (BodyPartType::Move, 15, ResourceType::CatalyzedZynthiumAlkalide),
    (BodyPartType::Attack, 10, ResourceType::CatalyzedUtriumAcid),
    (BodyPartType::RangedAttack, 15, ResourceType::CatalyzedKeaniumAlkalide),
];
const LOOT: [ResourceType; 5] = [
    ResourceType::CatalyzedUtriumAcid,
    ResourceType::CatalyzedKeaniumAlkalide,
    ResourceType::CatalyzedLemergiumAlkalide,
    ResourceType::CatalyzedZynthiumAlkalide,
    ResourceType::CatalyzedGhodiumAlkalide,
];
const LOOT_AMOUNT: u32 = 600;

overtick_sdk::export_mod!(turn);

pub fn turn(input: &ModInput<'_>) -> ModOutput {
    let (time, mut output) = (input.time, ModOutput::default());
    let Some(room) = input.rooms.iter().find(|room| room.controller().is_none()) else {
        return output;
    };
    // The tick of the next boss, or one byte while a boss lives.
    let due = match *input.state {
        [] => Some(FIRST),
        [a, b, c, d] => Some(u32::from_le_bytes([a, b, c, d])),
        _ => None,
    };
    let boss = room.creeps.iter().find(|c| c.owner == UserId::INVADER && c.name == NAME);
    output.state = vec![1];
    if let Some(boss) = boss {
        // It waits until someone kills it.
        if boss.ticks_to_live(time).is_some_and(|ticks| ticks < 100) {
            let creep = Creep { age_time: Some(time + CREEP_LIFE_TIME), ..boss.clone() };
            output.commands.push(ModCommand::Creep { room: room.name, creep: Box::new(creep) });
        }
    } else if let Some(due) = due {
        if time < due {
            output.state = due.to_le_bytes().into();
        } else {
            output.logs.push(format!("a boss in {}", room.name));
            output
                .commands
                .push(ModCommand::Creep { room: room.name, creep: Box::new(new_boss()) });
        }
    } else {
        output.logs.push(format!("the boss in {} is dead", room.name));
        output.state = (time + PAUSE).to_le_bytes().into();
        let is_boss = |t: &&Tombstone| t.creep_owner == UserId::INVADER && t.creep_name == NAME;
        let tombstones = room.tombstones.iter().filter(is_boss);
        if let Some(tombstone) = tombstones.max_by_key(|t| t.death_time) {
            output.commands.extend(LOOT.map(|resource| ModCommand::Drop {
                room: room.name,
                pos: tombstone.pos,
                resource,
                amount: LOOT_AMOUNT,
            }));
        }
    }
    output
}

fn new_boss() -> Creep {
    let parts = BODY.iter().flat_map(|&(kind, count, boost)| {
        std::iter::repeat_n(BodyPart { boost: Some(boost), ..BodyPart::fresh(kind) }, count)
    });
    let pos = Pos::new(25, 25).unwrap();
    let mut boss = Creep::new(ObjId::from_u64(0), NAME, UserId::INVADER, pos, &[]);
    boss.body = parts.collect();
    boss.hits_max = boss.body.len() as u32 * 100;
    boss.hits = boss.hits_max;
    boss
}
