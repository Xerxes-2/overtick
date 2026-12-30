use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

use crate::RoomName;

/// 4-connected component grid of rooms with active `StructureTerminalNode`s,
/// matching official `@screeps/engine/src/terminal-network.js` semantics.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TerminalNetwork {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub ids: Vec<u32>,
    pub components: u32,
}

impl TerminalNetwork {
    /// Builds the component grid over the bounding box of `world_rooms`, marking
    /// each room in `active_node_rooms` as an active terminal node.
    #[must_use]
    pub fn build(
        world_rooms: impl IntoIterator<Item = RoomName>,
        active_node_rooms: impl IntoIterator<Item = RoomName>,
    ) -> Self {
        let mut min_x = i16::MAX;
        let mut max_x = i16::MIN;
        let mut min_y = i16::MAX;
        let mut max_y = i16::MIN;
        let mut any = false;
        for r in world_rooms {
            any = true;
            min_x = min_x.min(r.wx);
            max_x = max_x.max(r.wx);
            min_y = min_y.min(r.wy);
            max_y = max_y.max(r.wy);
        }
        if !any {
            return Self::default();
        }
        let width = (i32::from(max_x) - i32::from(min_x) + 1) as u16;
        let height = (i32::from(max_y) - i32::from(min_y) + 1) as u16;
        Self::build_with_bounds(min_x, min_y, width, height, active_node_rooms)
    }

    #[must_use]
    pub fn build_with_bounds(
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        active_node_rooms: impl IntoIterator<Item = RoomName>,
    ) -> Self {
        let size = usize::from(width) * usize::from(height);
        let mut active = vec![false; size];
        let mut grid = Self { x, y, width, height, ids: vec![0; size], components: 0 };

        for r in active_node_rooms {
            if let Some(idx) = grid.cell_index(r) {
                active[idx] = true;
            }
        }

        let w = usize::from(width);
        let mut stack = Vec::new();
        for start in 0..size {
            if !active[start] || grid.ids[start] != 0 {
                continue;
            }
            grid.components += 1;
            let comp_id = grid.components;
            grid.ids[start] = comp_id;
            stack.push(start);
            while let Some(idx) = stack.pop() {
                flood_push_neighbors(idx, w, size, &active, &mut grid.ids, comp_id, &mut stack);
            }
        }
        grid
    }

    /// Official `terminalNetwork.packActive`: the active cells for the world map, one bit each.
    #[must_use]
    pub fn pack_active(&self) -> Vec<u8> {
        self.ids
            .chunks(8)
            .map(|ids| ids.iter().rev().fold(0, |byte, &id| byte << 1 | u8::from(id != 0)))
            .collect()
    }

    fn cell_index(&self, room: RoomName) -> Option<usize> {
        let cx = i32::from(room.wx) - i32::from(self.x);
        let cy = i32::from(room.wy) - i32::from(self.y);
        if cx < 0 || cy < 0 || cx >= i32::from(self.width) || cy >= i32::from(self.height) {
            return None;
        }
        Some(cy as usize * usize::from(self.width) + cx as usize)
    }

    fn neighbor_components(&self, room: RoomName) -> SmallVec<[u32; 4]> {
        let mut result = SmallVec::new();
        for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
            if let Some(adj) = room.offset(dx, dy)
                && let Some(idx) = self.cell_index(adj)
            {
                let id = self.ids[idx];
                if id != 0 && !result.contains(&id) {
                    result.push(id);
                }
            }
        }
        result
    }

    /// Official `terminalNetwork.isConnected`: rooms are connected if both are within
    /// shard bounds and either share a side (Manhattan distance `<= 1`) or each has an
    /// orthogonal neighbor in the same active `TerminalNode` component.
    #[must_use]
    pub fn is_connected(&self, origin: RoomName, target: RoomName) -> bool {
        if self.cell_index(origin).is_none() || self.cell_index(target).is_none() {
            return false;
        }
        let manhattan = i32::from(origin.wx).abs_diff(i32::from(target.wx))
            + i32::from(origin.wy).abs_diff(i32::from(target.wy));
        if manhattan <= 1 {
            return true;
        }
        let from_ids = self.neighbor_components(origin);
        if from_ids.is_empty() {
            return false;
        }
        let to_ids = self.neighbor_components(target);
        to_ids.iter().any(|id| from_ids.contains(id))
    }
}

fn flood_push_neighbors(
    idx: usize,
    w: usize,
    size: usize,
    active: &[bool],
    ids: &mut [u32],
    comp_id: u32,
    stack: &mut Vec<usize>,
) {
    let cx = idx % w;
    let neighbors = [
        (cx > 0).then(|| idx - 1),
        (cx + 1 < w).then(|| idx + 1),
        idx.checked_sub(w),
        (idx + w < size).then(|| idx + w),
    ];
    for next in neighbors.into_iter().flatten() {
        if active[next] && ids[next] == 0 {
            ids[next] = comp_id;
            stack.push(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connectivity_matches_official_component_rules() {
        let [r00, r10, r20, r30, r40] = [0, 1, 2, 3, 4].map(|x| RoomName::from_coords(x, -1));
        // Active nodes in E1N0, E2N0, E3N0 bridge E0N0 <-> E4N0!
        let net = TerminalNetwork::build([r00, r10, r20, r30, r40], [r10, r20, r30]);
        assert!(net.is_connected(r00, r40));
        assert!(net.is_connected(r00, r10));

        // Destroying the middle node in E2N0 severs E0N0 <-> E4N0, while E0N0 <-> E2N0 stays connected via E1N0!
        let severed = TerminalNetwork::build([r00, r10, r20, r30, r40], [r10, r30]);
        assert!(!severed.is_connected(r00, r40));
        assert!(severed.is_connected(r00, r20));
        assert!(severed.is_connected(r20, r40));
    }
}
