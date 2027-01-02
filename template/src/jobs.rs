use std::collections::BTreeSet;

use overtick_sdk::{
    CreepAction, CreepView, Intent, ObjId, Pos, ResourceType::Energy, RoomView, Structure,
    StructureData, StructureType, WorldView,
};

use crate::board::{Board, Demand, Supply};

/// What a creep is for. It is in its name, so that it survives the loss of the heap: a new role
/// goes into `creep_name` and into `of_name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Digs at the source of this index.
    Miner(usize),
    /// Carries away what the source of this index gave.
    Hauler(usize),
    /// Builds, repairs and upgrades.
    Worker,
}

impl Role {
    /// `time` makes the name unique.
    pub fn creep_name(self, time: u32) -> String {
        match self {
            Self::Miner(source) => format!("miner-{source}-{time}"),
            Self::Hauler(source) => format!("hauler-{source}-{time}"),
            Self::Worker => format!("worker-{time}"),
        }
    }

    pub fn of(creep: CreepView<'_>) -> Option<Self> {
        Self::of_name(creep.name())
    }

    pub fn of_name(name: &str) -> Option<Self> {
        let mut words = name.split('-');
        match words.next()? {
            "miner" => Some(Self::Miner(words.next()?.parse().ok()?)),
            "hauler" => Some(Self::Hauler(words.next()?.parse().ok()?)),
            "worker" => Some(Self::Worker),
            _ => None,
        }
    }
}

/// Something to do within `range` of `pos`.
#[derive(Debug, Clone)]
pub struct Job {
    pub action: CreepAction,
    pub pos: Pos,
    pub range: u8,
    /// A tile to do it from, if not any in range will do.
    pub stand: Option<Pos>,
}

impl Job {
    fn new(action: CreepAction, pos: Pos, range: u8) -> Self {
        Self { action, pos, range, stand: None }
    }

    /// `None` while the creep is still on its way.
    pub fn intent(&self, creep: CreepView<'_>) -> Option<Intent> {
        creep
            .pos()
            .in_range_to(self.pos, self.range)
            .then(|| Intent::Creep { actor: creep.id(), action: self.action.clone() })
    }

    /// Where the creep has yet to go, and how near.
    pub fn way(&self, creep: CreepView<'_>) -> Option<(Pos, u8)> {
        let (to, range) = self.stand.map_or((self.pos, self.range), |tile| (tile, 0));
        (!creep.pos().in_range_to(to, range)).then_some((to, range))
    }
}

/// A creep spends until it is empty and fetches until it is full.
pub fn spending(world: &WorldView<'_>, before: &BTreeSet<ObjId>) -> BTreeSet<ObjId> {
    let creeps = world.rooms().flat_map(|room| room.my_creeps().collect::<Vec<_>>());
    let spends = |creep: &CreepView<'_>| {
        !creep.store.is_empty()
            && (creep.store.free_for(Energy) == 0 || before.contains(&creep.id()))
    };
    creeps.filter(spends).map(|creep| creep.id()).collect()
}

/// What each creep is to do, if anything.
pub fn assign<'a>(
    world: &WorldView<'_>,
    room: RoomView<'a>,
    mut board: Board,
    spending: &BTreeSet<ObjId>,
) -> Vec<(CreepView<'a>, Option<Job>)> {
    let mut mines = mines(room);
    let mut worn: Vec<_> = room.state.structures.iter().filter(|s| needs_repair(s)).collect();
    let mut job = |creep: CreepView<'_>| {
        let spends = spending.contains(&creep.id());
        match Role::of(creep)? {
            Role::Miner(source) => mine(room, &mut mines, creep, source),
            Role::Hauler(_) if spends => deliver(room, &mut board, creep),
            Role::Hauler(source) => collect(room, &mut board, creep, source),
            Role::Worker if spends => work(world, room, &mut worn, creep),
            Role::Worker => fetch(&mut board, creep),
        }
    };
    let creeps = room.my_creeps().filter(|creep| !creep.spawning);
    creeps.map(|creep| (creep, job(creep))).collect()
}

/// The container of each source: what its miner digs up there does not fall beside it.
pub fn mines(room: RoomView<'_>) -> Vec<Option<Pos>> {
    let mut free: Vec<_> = room.structures(StructureType::Container).map(|c| c.pos).collect();
    let mut take = |source: Pos| {
        let index = free.iter().position(|pos| pos.is_near_to(source))?;
        Some(free.swap_remove(index))
    };
    room.sources().iter().map(|source| take(source.pos)).collect()
}

fn mine(
    room: RoomView<'_>,
    mines: &mut [Option<Pos>],
    creep: CreepView<'_>,
    source: usize,
) -> Option<Job> {
    let found = room.sources().get(source)?;
    let stand = mines.get_mut(source)?.take();
    let is_waiting = found.energy == 0 && creep.pos().is_near_to(found.pos);
    (!is_waiting).then(|| Job { stand, ..Job::new(CreepAction::Harvest(found.id), found.pos, 1) })
}

fn collect(
    room: RoomView<'_>,
    board: &mut Board,
    creep: CreepView<'_>,
    source: usize,
) -> Option<Job> {
    let free = creep.store.free_for(Energy);
    if let Some(storage) = board.storage.as_mut().filter(|storage| storage.amount > 0)
        && !board.spawning.is_empty()
    {
        storage.amount = storage.amount.saturating_sub(free);
        return Some(Job::new(storage.take(), storage.pos, 1));
    }
    let source = room.sources().get(source)?.pos;
    // Else a source beside the controller gets back what was just brought there.
    let is_delivered = |pos: Pos| {
        board.spawning.is_empty()
            && board.towers.is_empty()
            && board.stock.is_none()
            && room.controller().is_some_and(|controller| pos.in_range_to(controller.pos, 2))
    };
    let here = board.supplies.iter_mut();
    let here = here.filter(|s| s.pos.in_range_to(source, 2) && !is_delivered(s.pos));
    let supply = here.max_by_key(|supply| supply.amount)?;
    supply.amount = supply.amount.saturating_sub(free);
    Some(Job::new(supply.take(), supply.pos, 1))
}

fn deliver(room: RoomView<'_>, board: &mut Board, creep: CreepView<'_>) -> Option<Job> {
    let carried = creep.store.amount(Energy);
    let give = |target| CreepAction::Transfer { target, resource: Energy, amount: None };
    let demand = fill_nearest(&mut board.spawning, creep.pos(), carried)
        .or_else(|| fill_nearest(&mut board.towers, creep.pos(), carried));
    if let Some(demand) = demand {
        return Some(Job::new(give(demand.id), demand.pos, 1));
    }
    if let Some(stock) = board.stock {
        return Some(Job::new(give(stock.id), stock.pos, 1));
    }
    // No storage with space: the workers find it beside the controller.
    let drop = CreepAction::Drop { resource: Energy, amount: None };
    Some(Job::new(drop, room.controller()?.pos, 2))
}

/// The nearest demand, now smaller by `amount`, and off the list once it is met.
fn fill_nearest(demands: &mut Vec<Demand>, from: Pos, amount: u32) -> Option<Demand> {
    let nearest = demands.iter().enumerate().min_by_key(|(_, d)| from.range_to(d.pos));
    let (index, &demand) = nearest?;
    if demand.free <= amount {
        demands.swap_remove(index);
    } else {
        demands[index].free -= amount;
    }
    Some(demand)
}

/// Of the worker: from the nearest place that has enough.
fn fetch(board: &mut Board, creep: CreepView<'_>) -> Option<Job> {
    let free = creep.store.free_for(Energy);
    let has_enough = |supply: &&mut Supply| supply.amount >= free.min(50);
    let places = board.supplies.iter_mut().chain(&mut board.surplus).filter(has_enough);
    let supply = places.min_by_key(|supply| creep.pos().range_to(supply.pos))?;
    supply.amount = supply.amount.saturating_sub(free);
    Some(Job::new(supply.take(), supply.pos, 1))
}

fn work(
    world: &WorldView<'_>,
    room: RoomView<'_>,
    worn: &mut Vec<&Structure>,
    creep: CreepView<'_>,
) -> Option<Job> {
    let controller = room.controller()?;
    let upgrade = Job::new(CreepAction::UpgradeController(controller.id), controller.pos, 3);
    if is_running_down(controller, world.time()) {
        return Some(upgrade);
    }
    let range = |pos: Pos| creep.pos().range_to(pos);
    let nearest = worn.iter().enumerate().min_by_key(|(_, s)| range(s.pos));
    if let Some((index, _)) = nearest {
        let worn = worn.swap_remove(index);
        return Some(Job::new(CreepAction::Repair(worn.id), worn.pos, 3));
    }
    let site = room.state.sites.iter().min_by_key(|site| range(site.pos));
    Some(site.map_or(upgrade, |site| Job::new(CreepAction::Build(site.id), site.pos, 3)))
}

pub fn needs_repair(s: &Structure) -> bool {
    match s.structure_type() {
        // These wear down by themselves.
        StructureType::Road | StructureType::Container => s.hits < s.hits_max / 2,
        StructureType::Spawn
        | StructureType::Extension
        | StructureType::Tower
        | StructureType::Storage => s.hits < s.hits_max,
        _ => false,
    }
}

/// At zero the controller loses a level.
fn is_running_down(controller: &Structure, now: u32) -> bool {
    matches!(controller.data, StructureData::Controller { downgrade_time: Some(t), .. }
        if t < now + 5_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_haulers_fill_two_extensions() {
        let at = |x| Pos::new(x, 10).unwrap();
        let demand = |id, x| Demand { id: ObjId::from_u64(id), pos: at(x), free: 50 };
        let mut demands = vec![demand(1, 11), demand(2, 20)];
        let first = fill_nearest(&mut demands, at(10), 50).unwrap();
        let second = fill_nearest(&mut demands, at(10), 50).unwrap();
        assert_eq!((first.pos, second.pos), (at(11), at(20)));
        assert!(fill_nearest(&mut demands, at(10), 50).is_none());
    }
}
