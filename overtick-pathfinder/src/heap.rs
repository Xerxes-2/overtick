use crate::coords::NODES_PER_ROOM;

/// What a search knows of a node.
#[derive(Clone, Copy)]
struct Seen {
    /// The cost of the best way to it so far, and 0 once it is closed: no way is free.
    g_cost: u32,
    parent: u32,
}

const NEW: Seen = Seen { g_cost: u32::MAX, parent: u32::MAX };

/// Official `open_closed`, `parents` and heap in one: a 1-based binary heap matching `pf.h`
/// (`<=` up, `>=` down tie-breaking).
pub(crate) struct Open {
    heap: Vec<Entry>,
    seen: Vec<Seen>,
    /// Where an open node is in the heap.
    slot: Vec<u32>,
}

/// `priority << 32 | node`.
type Entry = u64;

const fn priority(e: Entry) -> u32 {
    (e >> 32) as u32
}

const fn node(e: Entry) -> usize {
    e as u32 as usize
}

impl Default for Open {
    fn default() -> Self {
        Self { heap: vec![0], seen: Vec::new(), slot: Vec::new() }
    }
}

impl Open {
    /// Readies room `room`'s nodes, reused from an earlier search.
    pub(crate) fn room(&mut self, room: usize) {
        let end = (room + 1) * NODES_PER_ROOM;
        if self.seen.len() < end {
            self.seen.resize(end, NEW);
            self.slot.resize(end, 0);
        }
        self.seen[room * NODES_PER_ROOM..][..50 * 64].fill(NEW);
    }

    pub(crate) fn clear(&mut self) {
        self.heap.truncate(1);
    }

    #[inline]
    pub(crate) fn parent(&self, node: u32) -> u32 {
        self.seen[node as usize].parent
    }

    /// Closes the node it returns, with its cost.
    #[inline]
    pub(crate) fn pop(&mut self) -> Option<(u32, u32)> {
        let &top = self.heap.get(1)?;
        let last = self.heap.pop()?;
        if self.heap.len() > 1 {
            self.sink(last);
        }
        let g_cost = std::mem::take(&mut self.seen[node(top)].g_cost);
        Some((node(top) as u32, g_cost))
    }

    /// Moves `last` down from the place of the first entry.
    #[inline]
    fn sink(&mut self, last: Entry) {
        let (heap, slot) = (self.heap.as_mut_slice(), self.slot.as_mut_slice());
        let mut at = 1;
        while let Some(&[left, right]) = heap.get(at * 2..).and_then(|h| h.first_chunk()) {
            let is_right = priority(left) >= priority(right);
            let least = if is_right { right } else { left };
            if priority(last) < priority(least) {
                break;
            }
            heap[at] = least;
            slot[node(least)] = at as u32;
            at = at * 2 + usize::from(is_right);
        }
        if at * 2 + 1 == heap.len() && priority(last) >= priority(heap[at * 2]) {
            heap[at] = heap[at * 2];
            slot[node(heap[at])] = at as u32;
            at *= 2;
        }
        heap[at] = last;
        slot[node(last)] = at as u32;
    }

    /// Official `push_node`: opens a new node, or moves an open one up if this way is better. By
    /// priority, not by cost: priorities wrap around for a flee range of hundreds of millions.
    #[inline(always)]
    pub(crate) fn push(
        &mut self,
        node: u32,
        parent: u32,
        g_cost: u32,
        heuristic: impl FnOnce() -> u32,
    ) {
        let seen = &mut self.seen[node as usize];
        if seen.g_cost == 0 {
            return;
        }
        let is_new = seen.g_cost == NEW.g_cost;
        let prio = heuristic().wrapping_add(g_cost);
        if !is_new && prio >= priority(self.heap[self.slot[node as usize] as usize]) {
            return;
        }
        *seen = Seen { g_cost, parent };
        let at = if is_new {
            self.heap.push(0);
            self.heap.len() - 1
        } else {
            self.slot[node as usize] as usize
        };
        self.bubble_up(at, u64::from(prio) << 32 | u64::from(node));
    }

    #[inline(never)]
    fn bubble_up(&mut self, mut at: usize, entry: Entry) {
        let (heap, slot) = (self.heap.as_mut_slice(), self.slot.as_mut_slice());
        while at > 1 {
            let above = heap[at / 2];
            if priority(entry) > priority(above) {
                break;
            }
            heap[at] = above;
            slot[node(above)] = at as u32;
            at /= 2;
        }
        heap[at] = entry;
        slot[node(entry)] = at as u32;
    }
}
