use overtick_sdk::{
    CreepAction, ObjId, Pos, ResourceType::Energy, RoomView, Store, Structure, StructureType,
};

/// Kept in the storage for new creeps.
const STORAGE_RESERVE: u32 = 5_000;

/// Energy a creep can take.
#[derive(Debug, Clone, Copy)]
pub struct Supply {
    pub id: ObjId,
    pub pos: Pos,
    pub amount: u32,
    /// It lies on the ground.
    pub is_dropped: bool,
}

impl Supply {
    pub fn take(&self) -> CreepAction {
        if self.is_dropped {
            CreepAction::Pickup(self.id)
        } else {
            CreepAction::Withdraw { target: self.id, resource: Energy, amount: None }
        }
    }
}

/// A structure that wants energy.
#[derive(Debug, Clone, Copy)]
pub struct Demand {
    pub id: ObjId,
    pub pos: Pos,
    pub free: u32,
}

/// The energy of a room. It shrinks as jobs are given out, so that no two creeps go for the same.
#[derive(Debug, Default)]
pub struct Board {
    /// On the ground, and in containers, ruins and tombstones.
    pub supplies: Vec<Supply>,
    pub storage: Option<Supply>,
    /// The part of the storage that workers may use.
    pub surplus: Option<Supply>,
    /// What new creeps are made from.
    pub spawning: Vec<Demand>,
    pub towers: Vec<Demand>,
    /// The storage, while it has space.
    pub stock: Option<Demand>,
}

impl Board {
    pub fn of(room: RoomView<'_>) -> Self {
        let state = room.state;
        let dropped = state.resources.iter().filter(|r| r.resource_type == Energy);
        let dropped = dropped.map(|r| (r.id, r.pos, r.amount, true));
        let held = |id, pos, store: &Store| (id, pos, store.amount(Energy), false);
        let containers = room.structures(StructureType::Container);
        let ruins = state.ruins.iter().map(|r| held(r.id, r.pos, &r.store));
        let tombstones = state.tombstones.iter().map(|t| held(t.id, t.pos, &t.store));
        let supplies = dropped.chain(containers.map(|c| held(c.id, c.pos, &c.store)));
        let supply = |(id, pos, amount, is_dropped)| Supply { id, pos, amount, is_dropped };
        let supplies = supplies.chain(ruins).chain(tombstones).map(supply);

        let storage =
            room.my_structures(StructureType::Storage).find(|s| state.is_structure_active(s));
        let stock = storage.and_then(|s| demand(s, 1));
        let storage = storage.map(|s| supply(held(s.id, s.pos, &s.store)));
        let above = |s: Supply| s.amount.checked_sub(STORAGE_RESERVE);
        let spawns = room.my_structures(StructureType::Spawn);
        let extensions = room.my_structures(StructureType::Extension);
        let towers = room.my_structures(StructureType::Tower);
        Self {
            supplies: supplies.filter(|s| s.amount > 0).collect(),
            storage,
            surplus: storage.and_then(|s| Some(Supply { amount: above(s)?, ..s })),
            spawning: spawns.chain(extensions).filter_map(|s| demand(s, 1)).collect(),
            towers: towers.filter_map(|s| demand(s, 200)).collect(),
            stock,
        }
    }

    /// The energy for workers.
    pub fn spare(&self) -> u32 {
        self.supplies.iter().chain(&self.surplus).map(|supply| supply.amount).sum()
    }
}

fn demand(s: &Structure, least: u32) -> Option<Demand> {
    let free = s.store.free_for(Energy);
    (!s.off && free >= least).then_some(Demand { id: s.id, pos: s.pos, free })
}
