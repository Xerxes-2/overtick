use std::borrow::Cow;

use overtick_pathfinder::{CostMatrix, Goal, RoomDecision, SearchOpts, WorldPos};
use overtick_types::{
    BodyPartType, Color, ControllerAction, CreepAction, Direction, ErrorCode, FlagAction,
    GlobalIntent, Intent, IntentRefusal, LabAction, MarketAction, ObjId, OrderType, Pos,
    PowerClass, PowerCreepAction, PowerCreepGlobalAction, PowerId, ResourceType, RoomAction,
    RoomName, RoomState, SpawnAction, StructureType, TowerAction,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    blackbox::BlackboxConfig,
    view::{CreepView, WorldView},
};

/// Write backend implemented by Native `&mut IntentSink` and Wasm `overtick-wire` batching guest.
pub trait WriteBackend {
    /// Queues an intent without synchronous validation (fastest path for pure-core batch bots).
    fn push_intent(&mut self, room: RoomName, intent: Intent);
    /// Queues a global intent without synchronous validation.
    fn push_global(&mut self, intent: GlobalIntent);
    /// Synchronously validates (using shared `overtick-rules`) and queues if valid.
    fn try_submit(&mut self, room: RoomName, intent: Intent) -> Result<(), ErrorCode>;
    /// Synchronously validates a global intent and queues if valid.
    fn try_submit_global(&mut self, intent: GlobalIntent) -> Result<(), ErrorCode>;
    /// Flushes queued intents/outputs to host immediately and returns any refusals.
    fn flush(&mut self) -> Vec<IntentRefusal>;

    fn set_raw_memory(&mut self, bytes: &[u8]) -> Result<(), ErrorCode>;
    fn write_segment(&mut self, id: u8, data: &str) -> Result<(), ErrorCode>;
    fn set_active_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode>;
    fn set_public_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode>;
    fn set_default_public_segment(&mut self, id: Option<u8>) -> Result<(), ErrorCode>;
    fn set_active_foreign_segment(
        &mut self,
        username: Option<&str>,
        id: Option<u8>,
    ) -> Result<(), ErrorCode>;
    fn add_room_visual(&mut self, room: RoomName, data: &str);
    fn add_map_visual(&mut self, data: &str);
    fn log(&mut self, message: &str);
    fn host_ext_notify(&mut self, _tag: i32, _payload: &[u8]) {}
    fn set_blackbox(&mut self, _cfg: BlackboxConfig) {}
}

/// Write-only per-tick command sink, borrow-disjoint from [`WorldView`].
pub struct TickOut<'a> {
    backend: &'a mut dyn WriteBackend,
}

impl std::fmt::Debug for TickOut<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TickOut").finish_non_exhaustive()
    }
}

impl<'a> TickOut<'a> {
    pub fn new(backend: &'a mut dyn WriteBackend) -> Self {
        Self { backend }
    }

    /// Batch-mode zero-overhead intent push (ideal for pure-core bots that pre-verify invariants).
    pub fn push(&mut self, room: RoomName, intent: Intent) {
        self.backend.push_intent(room, intent);
    }

    /// Batch-mode zero-overhead global intent push.
    pub fn push_global(&mut self, intent: GlobalIntent) {
        self.backend.push_global(intent);
    }

    /// Checked intent submission returning official `ErrorCode` (validated locally in Wasm via `overtick-rules`).
    pub fn try_submit(&mut self, room: RoomName, intent: Intent) -> Result<(), ErrorCode> {
        self.backend.try_submit(room, intent)
    }

    pub fn try_submit_global(&mut self, intent: GlobalIntent) -> Result<(), ErrorCode> {
        self.backend.try_submit_global(intent)
    }

    /// Flushes queued batch to host and returns any rejected intent indices + codes.
    pub fn flush(&mut self) -> Vec<IntentRefusal> {
        self.backend.flush()
    }

    /// UTF-8, if the bot is to run on the official server: there Memory is a string, and
    /// `bridge.js` refuses to save other bytes.
    pub fn set_raw_memory(&mut self, bytes: &[u8]) -> Result<(), ErrorCode> {
        self.backend.set_raw_memory(bytes)
    }

    pub fn write_segment(&mut self, id: u8, data: &str) -> Result<(), ErrorCode> {
        self.backend.write_segment(id, data)
    }

    pub fn set_active_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
        self.backend.set_active_segments(ids)
    }

    pub fn set_public_segments(&mut self, ids: &[u8]) -> Result<(), ErrorCode> {
        self.backend.set_public_segments(ids)
    }

    pub fn set_default_public_segment(&mut self, id: Option<u8>) -> Result<(), ErrorCode> {
        self.backend.set_default_public_segment(id)
    }

    pub fn set_active_foreign_segment(
        &mut self,
        username: Option<&str>,
        id: Option<u8>,
    ) -> Result<(), ErrorCode> {
        self.backend.set_active_foreign_segment(username, id)
    }

    pub fn add_room_visual(&mut self, room: RoomName, data: &str) {
        self.backend.add_room_visual(room, data);
    }

    pub fn add_map_visual(&mut self, data: &str) {
        self.backend.add_map_visual(data);
    }

    pub fn log(&mut self, message: &str) {
        self.backend.log(message);
    }

    pub fn host_ext_notify(&mut self, tag: i32, payload: &[u8]) {
        self.backend.host_ext_notify(tag, payload);
    }

    /// Call it before anything that may panic: a tick that does is recorded where this or the last
    /// tick said to.
    pub fn set_blackbox(&mut self, cfg: BlackboxConfig) {
        self.backend.set_blackbox(cfg);
    }

    pub fn creep<'b>(&'b mut self, creep: CreepView<'_>) -> CreepCmd<'b, 'a> {
        CreepCmd { out: self, room: creep.room, id: creep.id(), pos: creep.pos() }
    }

    pub fn creep_by_id<'b>(&'b mut self, room: RoomName, id: ObjId, pos: Pos) -> CreepCmd<'b, 'a> {
        CreepCmd { out: self, room, id, pos }
    }

    pub fn spawn<'b>(&'b mut self, room: RoomName, id: ObjId) -> SpawnCmd<'b, 'a> {
        SpawnCmd { out: self, room, id }
    }

    pub fn tower<'b>(&'b mut self, room: RoomName, id: ObjId) -> TowerCmd<'b, 'a> {
        TowerCmd { out: self, room, id }
    }

    pub fn room<'b>(&'b mut self, room: RoomName) -> RoomCmd<'b, 'a> {
        RoomCmd { out: self, room }
    }

    pub fn market<'b>(&'b mut self) -> MarketCmd<'b, 'a> {
        MarketCmd { out: self }
    }

    pub fn link_transfer(
        &mut self,
        room: RoomName,
        actor: ObjId,
        target: ObjId,
        amount: Option<u32>,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::LinkTransfer { actor, target, amount })
    }

    pub fn terminal_send(
        &mut self,
        room: RoomName,
        actor: ObjId,
        resource: ResourceType,
        amount: u32,
        target_room: RoomName,
        description: Option<SmolStr>,
    ) -> Result<(), ErrorCode> {
        self.try_submit(
            room,
            Intent::TerminalSend { actor, resource, amount, target_room, description },
        )
    }

    pub fn lab_run_reaction(
        &mut self,
        room: RoomName,
        actor: ObjId,
        lab1: ObjId,
        lab2: ObjId,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::Lab { actor, action: LabAction::RunReaction { lab1, lab2 } })
    }

    pub fn lab_reverse_reaction(
        &mut self,
        room: RoomName,
        actor: ObjId,
        lab1: ObjId,
        lab2: ObjId,
    ) -> Result<(), ErrorCode> {
        self.try_submit(
            room,
            Intent::Lab { actor, action: LabAction::ReverseReaction { lab1, lab2 } },
        )
    }

    pub fn lab_boost_creep(
        &mut self,
        room: RoomName,
        actor: ObjId,
        target: ObjId,
        body_parts_count: Option<i8>,
    ) -> Result<(), ErrorCode> {
        self.try_submit(
            room,
            Intent::Lab { actor, action: LabAction::BoostCreep { target, body_parts_count } },
        )
    }

    pub fn lab_unboost_creep(
        &mut self,
        room: RoomName,
        actor: ObjId,
        target: ObjId,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::Lab { actor, action: LabAction::UnboostCreep(target) })
    }

    pub fn observe_room(
        &mut self,
        room: RoomName,
        actor: ObjId,
        target_room: RoomName,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::ObserveRoom { actor, target_room })
    }

    pub fn process_power(&mut self, room: RoomName, actor: ObjId) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::ProcessPower { actor })
    }

    pub fn launch_nuke(
        &mut self,
        room: RoomName,
        actor: ObjId,
        target_room: RoomName,
        target_pos: Pos,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::LaunchNuke { actor, target_room, target_pos })
    }

    pub fn factory_produce(
        &mut self,
        room: RoomName,
        actor: ObjId,
        resource: ResourceType,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::FactoryProduce { actor, resource })
    }

    pub fn set_public(
        &mut self,
        room: RoomName,
        actor: ObjId,
        is_public: bool,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::SetPublic { actor, is_public })
    }

    pub fn controller_activate_safe_mode(
        &mut self,
        room: RoomName,
        actor: ObjId,
    ) -> Result<(), ErrorCode> {
        self.try_submit(
            room,
            Intent::Controller { actor, action: ControllerAction::ActivateSafeMode },
        )
    }

    pub fn controller_unclaim(&mut self, room: RoomName, actor: ObjId) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::Controller { actor, action: ControllerAction::Unclaim })
    }

    pub fn power_creep_act(
        &mut self,
        room: RoomName,
        actor: ObjId,
        action: PowerCreepAction,
    ) -> Result<(), ErrorCode> {
        self.try_submit(room, Intent::PowerCreep { actor, action })
    }

    pub fn power_creep_global(&mut self, action: PowerCreepGlobalAction) -> Result<(), ErrorCode> {
        self.try_submit_global(GlobalIntent::PowerCreep(action))
    }

    pub fn flag_action(&mut self, action: FlagAction) -> Result<(), ErrorCode> {
        self.try_submit_global(GlobalIntent::Flag(action))
    }

    pub fn create_flag(
        &mut self,
        room: RoomName,
        pos: Pos,
        name: impl Into<SmolStr>,
        color: Color,
        secondary_color: Color,
    ) -> Result<(), ErrorCode> {
        self.flag_action(FlagAction::Create {
            room,
            pos,
            name: Some(name.into()),
            color,
            secondary_color,
        })
    }

    pub fn power_creep_create(
        &mut self,
        name: impl Into<SmolStr>,
        class: PowerClass,
    ) -> Result<(), ErrorCode> {
        self.power_creep_global(PowerCreepGlobalAction::Create { name: name.into(), class })
    }

    pub fn power_creep_use_power(
        &mut self,
        room: RoomName,
        actor: ObjId,
        power: PowerId,
        target: Option<ObjId>,
    ) -> Result<(), ErrorCode> {
        self.power_creep_act(room, actor, PowerCreepAction::UsePower { power, target })
    }
}

/// Zero-allocation fluent command builder for a single creep.
pub struct CreepCmd<'a, 'b> {
    out: &'a mut TickOut<'b>,
    room: RoomName,
    id: ObjId,
    pos: Pos,
}

impl std::fmt::Debug for CreepCmd<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreepCmd").field("room", &self.room).field("id", &self.id).finish()
    }
}

impl CreepCmd<'_, '_> {
    fn act(&mut self, action: CreepAction) -> Result<(), ErrorCode> {
        self.out.try_submit(self.room, Intent::Creep { actor: self.id, action })
    }

    pub fn move_dir(&mut self, dir: Direction) -> Result<(), ErrorCode> {
        self.act(CreepAction::Move(dir))
    }

    pub fn pull(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Pull(target))
    }

    pub fn harvest(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Harvest(target))
    }

    pub fn transfer(
        &mut self,
        target: ObjId,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<(), ErrorCode> {
        self.act(CreepAction::Transfer { target, resource, amount })
    }

    pub fn withdraw(
        &mut self,
        target: ObjId,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<(), ErrorCode> {
        self.act(CreepAction::Withdraw { target, resource, amount })
    }

    pub fn pickup(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Pickup(target))
    }

    pub fn drop_resource(
        &mut self,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<(), ErrorCode> {
        self.act(CreepAction::Drop { resource, amount })
    }

    pub fn build(&mut self, site: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Build(site))
    }

    pub fn repair(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Repair(target))
    }

    pub fn dismantle(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Dismantle(target))
    }

    pub fn upgrade_controller(&mut self, controller: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::UpgradeController(controller))
    }

    pub fn claim_controller(&mut self, controller: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::ClaimController(controller))
    }

    pub fn reserve_controller(&mut self, controller: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::ReserveController(controller))
    }

    pub fn attack_controller(&mut self, controller: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::AttackController(controller))
    }

    pub fn sign_controller(
        &mut self,
        target: ObjId,
        text: impl Into<SmolStr>,
    ) -> Result<(), ErrorCode> {
        self.act(CreepAction::SignController { target, text: text.into() })
    }

    pub fn attack(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Attack(target))
    }

    pub fn ranged_attack(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::RangedAttack(target))
    }

    pub fn ranged_mass_attack(&mut self) -> Result<(), ErrorCode> {
        self.act(CreepAction::RangedMassAttack)
    }

    pub fn heal(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::Heal(target))
    }

    pub fn ranged_heal(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::RangedHeal(target))
    }

    pub fn move_to_creep(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::MoveToCreep(target))
    }

    pub fn generate_safe_mode(&mut self, controller: ObjId) -> Result<(), ErrorCode> {
        self.act(CreepAction::GenerateSafeMode(controller))
    }

    pub fn say(&mut self, message: impl Into<SmolStr>, is_public: bool) -> Result<(), ErrorCode> {
        self.act(CreepAction::Say { message: message.into(), is_public })
    }

    pub fn suicide(&mut self) -> Result<(), ErrorCode> {
        self.act(CreepAction::Suicide)
    }

    /// One step as official `moveTo` takes it without a kept path, so it searches every tick:
    /// for long ways keep a path of your own. `Ok` without a move in `range`.
    pub fn move_towards(
        &mut self,
        world: &WorldView<'_>,
        target_room: RoomName,
        target_pos: Pos,
        range: u32,
    ) -> Result<(), ErrorCode> {
        let origin = WorldPos::new(self.room, self.pos);
        let target = WorldPos::new(target_room, target_pos);
        let distance = origin.chebyshev_distance(target);
        if distance <= range {
            return Ok(());
        }
        // The last step goes to the target whatever stands there, as it may leave.
        let step = if distance == 1 {
            target
        } else {
            let max_ops = if target_room == self.room { 2000 } else { 20_000 };
            let opts =
                SearchOpts { plain_cost: 2, swamp_cost: 10, max_ops, ..SearchOpts::default() };
            let goal = Goal { pos: target, range: range.max(1) };
            let found = world.pathfind(origin, &[goal], &opts, |name| {
                world.room(name).map_or(RoomDecision::Default, |room| {
                    RoomDecision::Matrix(Cow::Owned(move_costs(room, world)))
                })
            });
            *found.path.first().ok_or(ErrorCode::NoPath)?
        };
        let dir = (1..=8).filter_map(Direction::from_u8).find(|dir| {
            let (dx, dy) = dir.dx_dy();
            origin.global_x() + i32::from(dx) == step.global_x()
                && origin.global_y() + i32::from(dy) == step.global_y()
        });
        self.move_dir(dir.ok_or(ErrorCode::NoPath)?)
    }
}

fn move_costs(room: &RoomState, world: &WorldView<'_>) -> CostMatrix {
    let mut costs = CostMatrix::new();
    for road in room.structures.iter().filter(|s| s.structure_type() == StructureType::Road) {
        costs.set(road.pos, 1);
    }
    for pos in room.path_obstacles(world.user_id(), world.time()) {
        costs.set(pos, CostMatrix::IMPASSABLE);
    }
    costs
}

pub struct SpawnCmd<'a, 'b> {
    out: &'a mut TickOut<'b>,
    room: RoomName,
    id: ObjId,
}

impl std::fmt::Debug for SpawnCmd<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnCmd").field("room", &self.room).field("id", &self.id).finish()
    }
}

impl SpawnCmd<'_, '_> {
    pub fn spawn_creep(
        &mut self,
        name: impl Into<SmolStr>,
        body: Vec<BodyPartType>,
    ) -> Result<(), ErrorCode> {
        self.spawn_creep_with(name, body, None, None)
    }

    pub fn spawn_creep_with(
        &mut self,
        name: impl Into<SmolStr>,
        body: Vec<BodyPartType>,
        directions: Option<SmallVec<[Direction; 8]>>,
        energy_structures: Option<Vec<ObjId>>,
    ) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Spawn {
                actor: self.id,
                action: SpawnAction::SpawnCreep {
                    name: name.into(),
                    body,
                    directions,
                    energy_structures,
                },
            },
        )
    }

    pub fn renew_creep(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Spawn { actor: self.id, action: SpawnAction::RenewCreep(target) },
        )
    }

    pub fn recycle_creep(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Spawn { actor: self.id, action: SpawnAction::RecycleCreep(target) },
        )
    }

    pub fn cancel_spawning(&mut self) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Spawn { actor: self.id, action: SpawnAction::CancelSpawning },
        )
    }

    pub fn set_directions(
        &mut self,
        directions: SmallVec<[Direction; 8]>,
    ) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Spawn { actor: self.id, action: SpawnAction::SetDirections(directions) },
        )
    }
}

pub struct TowerCmd<'a, 'b> {
    out: &'a mut TickOut<'b>,
    room: RoomName,
    id: ObjId,
}

impl std::fmt::Debug for TowerCmd<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TowerCmd").field("room", &self.room).field("id", &self.id).finish()
    }
}

impl TowerCmd<'_, '_> {
    pub fn attack(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Tower { actor: self.id, action: TowerAction::Attack(target) },
        )
    }

    pub fn heal(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Tower { actor: self.id, action: TowerAction::Heal(target) },
        )
    }

    pub fn repair(&mut self, target: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Tower { actor: self.id, action: TowerAction::Repair(target) },
        )
    }
}

pub struct RoomCmd<'a, 'b> {
    out: &'a mut TickOut<'b>,
    room: RoomName,
}

impl std::fmt::Debug for RoomCmd<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomCmd").field("room", &self.room).finish()
    }
}

impl RoomCmd<'_, '_> {
    pub fn create_construction_site(
        &mut self,
        pos: Pos,
        structure_type: StructureType,
        name: Option<SmolStr>,
    ) -> Result<(), ErrorCode> {
        self.out.try_submit(
            self.room,
            Intent::Room(RoomAction::CreateConstructionSite { pos, structure_type, name }),
        )
    }

    pub fn remove_construction_site(&mut self, id: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(self.room, Intent::Room(RoomAction::RemoveConstructionSite(id)))
    }

    pub fn destroy_structure(&mut self, id: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit(self.room, Intent::Room(RoomAction::DestroyStructure(id)))
    }
}

pub struct MarketCmd<'a, 'b> {
    out: &'a mut TickOut<'b>,
}

impl std::fmt::Debug for MarketCmd<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarketCmd").finish_non_exhaustive()
    }
}

impl MarketCmd<'_, '_> {
    pub fn create_order(
        &mut self,
        order_type: OrderType,
        resource_type: ResourceType,
        price_milli: u64,
        total_amount: u32,
        room_name: impl Into<Option<RoomName>>,
    ) -> Result<(), ErrorCode> {
        // The rules take it: there it stands for the negative total official lets through.
        if total_amount == 0 {
            return Err(ErrorCode::InvalidArgs);
        }
        self.out.try_submit_global(GlobalIntent::Market(MarketAction::CreateOrder {
            order_type,
            resource_type,
            price_milli,
            total_amount,
            room_name: room_name.into(),
        }))
    }

    pub fn cancel_order(&mut self, order_id: ObjId) -> Result<(), ErrorCode> {
        self.out.try_submit_global(GlobalIntent::Market(MarketAction::CancelOrder(order_id)))
    }

    pub fn change_order_price(
        &mut self,
        order_id: ObjId,
        new_price_milli: u64,
    ) -> Result<(), ErrorCode> {
        self.out.try_submit_global(GlobalIntent::Market(MarketAction::ChangeOrderPrice {
            order_id,
            new_price_milli,
        }))
    }

    pub fn extend_order(&mut self, order_id: ObjId, add_amount: u32) -> Result<(), ErrorCode> {
        self.out.try_submit_global(GlobalIntent::Market(MarketAction::ExtendOrder {
            order_id,
            add_amount,
        }))
    }

    pub fn deal(
        &mut self,
        order_id: ObjId,
        amount: u32,
        target_room: impl Into<Option<RoomName>>,
    ) -> Result<(), ErrorCode> {
        self.out.try_submit_global(GlobalIntent::Market(MarketAction::Deal {
            order_id,
            amount,
            target_room: target_room.into(),
        }))
    }
}
