use std::collections::BTreeMap;

use overtick_engine::{
    GlobalValidationCtx, IntentValidationCtx, validate_global_intent_snapshot,
    validate_visible_intent,
};
use overtick_rules::{
    IntentCpu, ObjectRooms, creep_action_name, intent_cpu_slot, power_creep_action_name,
};
use overtick_types::{ErrorCode, GlobalIntent, Intent, ObjId, RoomName, TickSnapshot, UserId};

/// The valid intents of a tick.
pub(crate) struct IntentQueue {
    ctx: IntentValidationCtx,
    object_rooms: ObjectRooms,
    global_ctx: GlobalValidationCtx,
    pub(crate) accepted: BTreeMap<RoomName, Vec<(UserId, Intent)>>,
    pub(crate) global_accepted: Vec<(UserId, GlobalIntent)>,
    pub(crate) count: u32,
    pub(crate) cpu: IntentCpu,
}

impl IntentQueue {
    pub(crate) fn new(snapshot: &TickSnapshot) -> Self {
        Self {
            ctx: IntentValidationCtx::from_snapshot(snapshot),
            object_rooms: ObjectRooms::default(),
            global_ctx: GlobalValidationCtx::default(),
            accepted: BTreeMap::new(),
            global_accepted: Vec::new(),
            count: 0,
            cpu: IntentCpu::default(),
        }
    }

    pub(crate) fn check(
        &self,
        snapshot: &TickSnapshot,
        room_name: RoomName,
        intent: &Intent,
    ) -> Result<(), ErrorCode> {
        validate_visible_intent(
            snapshot.rooms.get(&room_name).ok_or(ErrorCode::NotFound)?,
            &self.object_rooms.of(&snapshot.rooms),
            snapshot.time,
            snapshot.user,
            intent,
            &self.ctx,
            snapshot.terminal_network.as_ref(),
        )
    }

    pub(crate) fn submit(
        &mut self,
        snapshot: &TickSnapshot,
        room_name: RoomName,
        mut intent: Intent,
    ) -> Result<(), ErrorCode> {
        let user = snapshot.user;
        if let Some(room) = snapshot.rooms.get(&room_name) {
            intent = self.ctx.named_spawn_site(room, user, &intent).unwrap_or(intent);
            self.check(snapshot, room_name, &intent)?;
            self.ctx.record_accepted_intent(room, user, &intent);
        } else {
            let sites = snapshot.my_construction_sites.iter();
            let sites = sites.filter(|(room, _)| *room == room_name).map(|(_, site)| site);
            overtick_rules::validate_blind_intent(user, &intent, sites)?;
        }
        self.count += 1;
        self.cpu.charge(&intent);
        overtick_rules::push_accepted(&mut self.accepted, room_name, user, intent);
        Ok(())
    }

    pub(crate) fn submit_global(
        &mut self,
        snapshot: &TickSnapshot,
        intent: GlobalIntent,
    ) -> Result<(), ErrorCode> {
        validate_global_intent_snapshot(snapshot, &intent, &self.global_ctx)?;
        self.global_ctx.record(snapshot.user, &intent);
        self.count += 1;
        if self.cpu.charge_global(&intent) {
            self.global_accepted.push((snapshot.user, intent));
        }
        Ok(())
    }

    pub(crate) fn cancel(
        &mut self,
        snapshot: &TickSnapshot,
        room_name: RoomName,
        actor: ObjId,
        action_name: &str,
    ) -> bool {
        let Some(list) = self.accepted.get_mut(&room_name) else {
            return false;
        };
        let mut removed = None;
        list.retain(|(_, intent)| {
            let hit = is_action_of(intent, actor, action_name);
            if hit {
                removed = intent_cpu_slot(intent);
            }
            !hit
        });
        let Some((_, name)) = removed else {
            return false;
        };
        self.cpu.refund(actor, name);
        // Rebuilt so that a reverted intent (e.g. `claimController`) frees its GCL or site slot.
        self.ctx = IntentValidationCtx::from_snapshot(snapshot);
        for (name, intents) in &self.accepted {
            if let Some(room) = snapshot.rooms.get(name) {
                for (user, intent) in intents {
                    self.ctx.record_accepted_intent(room, *user, intent);
                }
            }
        }
        true
    }
}

fn is_action_of(intent: &Intent, actor_id: ObjId, action_name: &str) -> bool {
    match intent {
        Intent::Creep { actor, action } if *actor == actor_id => {
            creep_action_name(action) == action_name
        }
        Intent::PowerCreep { actor, action } if *actor == actor_id => {
            power_creep_action_name(action) == action_name
        }
        _ => false,
    }
}
