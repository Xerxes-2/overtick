//! What clients were sent last, so that a frame holds only what changed since.

use std::collections::BTreeMap;

use overtick_engine::World;
use overtick_types::{RoomName, UserId};
use simd_json::{OwnedValue as Value, StaticNode};

use crate::diff::{RoomDiffTracker, private_says_for_user};

#[derive(Debug, Default)]
pub(crate) struct SentFrames {
    rooms: RoomDiffTracker,
    room_visuals: BTreeMap<(u64, RoomName), String>,
    private_says: BTreeMap<(u64, RoomName), BTreeMap<String, Value>>,
    map_visuals: BTreeMap<UserId, String>,
}

impl SentFrames {
    pub(crate) fn tracked_rooms(&self) -> usize {
        self.rooms.tracked_rooms()
    }

    pub(crate) fn first_room_frame(
        &mut self,
        world: &World,
        client_id: u64,
        user: Option<UserId>,
        room: RoomName,
        badges: &BTreeMap<UserId, Value>,
    ) -> Option<Value> {
        self.private_says.remove(&(client_id, room));
        if let Some(user) = user {
            self.private_says_update(world, client_id, user, room);
        }
        self.rooms.snapshot_for_viewer(world, room, user, badges)
    }

    pub(crate) fn room_diff(
        &mut self,
        world: &World,
        room: RoomName,
        badges: &BTreeMap<UserId, Value>,
    ) -> Option<Value> {
        self.rooms.diff_and_advance_world_public(world, room, badges)
    }

    pub(crate) fn room_visual_update(
        &mut self,
        client_id: u64,
        room: RoomName,
        visual: String,
    ) -> Option<String> {
        if visual.is_empty() {
            return self.room_visuals.remove(&(client_id, room)).map(|_| visual);
        }
        self.room_visuals.insert((client_id, room), visual.clone());
        Some(visual)
    }

    pub(crate) fn private_says_update(
        &mut self,
        world: &World,
        client_id: u64,
        user: UserId,
        room: RoomName,
    ) -> BTreeMap<String, Value> {
        let says = world.rooms.get(&room).map_or_default(|r| private_says_for_user(r, user));
        let before = self.private_says.remove(&(client_id, room)).unwrap_or_default();
        let gone = before.keys().filter(|id| !says.contains_key(*id));
        let mut patch: BTreeMap<String, Value> =
            gone.map(|id| (id.clone(), Value::Static(StaticNode::Null))).collect();
        let changed = says.iter().filter(|&(id, say)| before.get(id) != Some(say));
        patch.extend(changed.map(|(id, say)| (id.clone(), say.clone())));
        if !says.is_empty() {
            self.private_says.insert((client_id, room), says);
        }
        patch
    }

    /// Whether to send it: one that is gone is sent empty once.
    pub(crate) fn map_visual_update(&mut self, user: UserId, visual: &str) -> bool {
        if visual.is_empty() {
            return self.map_visuals.remove(&user).is_some();
        }
        self.map_visuals.insert(user, visual.to_owned());
        true
    }

    pub(crate) fn forget_client(&mut self, client_id: u64) {
        self.room_visuals.retain(|&(id, _), _| id != client_id);
        self.private_says.retain(|&(id, _), _| id != client_id);
    }

    pub(crate) fn forget_client_room(&mut self, client_id: u64, room: RoomName) {
        self.room_visuals.remove(&(client_id, room));
        self.private_says.remove(&(client_id, room));
    }

    /// For a room without observers.
    pub(crate) fn forget_room(&mut self, room: RoomName) {
        self.rooms.evict(room);
        self.room_visuals.retain(|&(_, r), _| r != room);
        self.private_says.retain(|&(_, r), _| r != room);
    }

    pub(crate) fn keep_map_visuals(&mut self, observed: impl Fn(&UserId) -> bool) {
        self.map_visuals.retain(|user, _| observed(user));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_visual_that_is_gone_is_sent_empty_once() {
        let mut sent = SentFrames::default();
        let room: RoomName = "W1N1".parse().unwrap();
        let updates = ["", "a", "a", "", ""].map(|v| sent.room_visual_update(1, room, v.into()));
        assert_eq!(
            updates.each_ref().map(Option::as_deref),
            [None, Some("a"), Some("a"), Some(""), None]
        );
        let user = UserId(10);
        let updates = ["", "a", "a", "", ""].map(|v| sent.map_visual_update(user, v));
        assert_eq!(updates, [false, true, true, true, false]);
    }
}
