use std::collections::{BTreeMap, HashSet};

use overtick_types::{
    ControllerAction, CreepAction, GlobalIntent, Intent, LabAction, MarketAction, ObjId,
    PowerCreepAction, PowerCreepGlobalAction, SpawnAction, TowerAction,
    constants::{INTENT_CPU_COST, MARKET_MAX_MODS_PER_TICK},
};

/// Official runtime `intents` CPU: per-object intents replace each other and
/// `say`/`pull` are free; room and global pushes are charged each time.
#[derive(Debug, Default)]
pub struct IntentCpu {
    running: f64,
    slots: HashSet<(ObjId, &'static str)>,
    pushes: u32,
    globals: GlobalPushes,
    safe_mode: Option<ObjId>,
}

/// Of one bot in one tick. Official answers OK to a call past the limit and drops it.
#[derive(Debug, Default)]
pub struct GlobalPushes(BTreeMap<&'static str, usize>);

impl GlobalPushes {
    #[must_use]
    pub fn take(&mut self, intent: &GlobalIntent) -> bool {
        let Some(name) = capped_global_name(intent) else { return true };
        let pushed = self.0.entry(name).or_default();
        *pushed += 1;
        *pushed <= MARKET_MAX_MODS_PER_TICK
    }
}

impl IntentCpu {
    pub fn charge(&mut self, intent: &Intent) {
        // Official withdraws the one before.
        if intent.is_safe_mode_activation()
            && let Some((actor, name)) = intent_cpu_slot(intent)
            && let Some(prev) = self.safe_mode.replace(actor)
        {
            self.refund(prev, name);
        }
        match intent_cpu_slot(intent) {
            Some((_, "say" | "pull")) => {}
            Some(key) => {
                if self.slots.insert(key) {
                    self.running += INTENT_CPU_COST;
                }
            }
            None => self.charge_push(),
        }
    }

    /// `false` if the intent is to be dropped, see [`GlobalPushes`].
    #[must_use]
    pub fn charge_global(&mut self, intent: &GlobalIntent) -> bool {
        let is_taken = self.globals.take(intent);
        if is_taken {
            self.charge_push();
        }
        is_taken
    }

    pub fn charge_push(&mut self) {
        self.pushes += 1;
        self.running += INTENT_CPU_COST;
    }

    /// `Game.cpu.getUsed()` share, refunds included (runtime.js).
    #[must_use]
    pub const fn running(&self) -> f64 {
        self.running
    }

    /// `intents.remove` refunds even free methods.
    pub fn refund(&mut self, actor: ObjId, name: &'static str) {
        self.slots.remove(&(actor, name));
        self.running -= INTENT_CPU_COST;
    }

    /// Bucket charge: intents still standing at tick end (make.js `intentsCount`).
    #[must_use]
    pub fn billed(&self) -> f64 {
        (self.slots.len() + self.pushes as usize) as f64 * INTENT_CPU_COST
    }
}

const fn capped_global_name(intent: &GlobalIntent) -> Option<&'static str> {
    Some(match intent {
        GlobalIntent::Market(action) => match action {
            MarketAction::CancelOrder(_) => "cancelOrder",
            MarketAction::ChangeOrderPrice { .. } => "changeOrderPrice",
            MarketAction::ExtendOrder { .. } => "extendOrder",
            MarketAction::CreateOrder { .. } | MarketAction::Deal { .. } => return None,
        },
        GlobalIntent::PowerCreep(action) => match action {
            PowerCreepGlobalAction::Create { .. } => "createPowerCreep",
            PowerCreepGlobalAction::Upgrade { .. } => "upgradePowerCreep",
            PowerCreepGlobalAction::Spawn { .. } => "spawnPowerCreep",
            PowerCreepGlobalAction::Suicide(_) => "suicidePowerCreep",
            PowerCreepGlobalAction::Delete { .. } | PowerCreepGlobalAction::CancelDelete { .. } => {
                "deletePowerCreep"
            }
            PowerCreepGlobalAction::Rename { .. } => "renamePowerCreep",
        },
        GlobalIntent::Flag(_) => return None,
    })
}

/// Official `intents.set(id, name)` key; `None` for `push`/`pushByName` intents.
#[must_use]
pub fn intent_cpu_slot(intent: &Intent) -> Option<(ObjId, &'static str)> {
    let (actor, name) = match intent {
        Intent::Creep { actor, action } => (*actor, creep_action_name(action)),
        Intent::PowerCreep { actor, action } => (*actor, power_creep_action_name(action)),
        Intent::Spawn { actor, action } => (
            *actor,
            match action {
                SpawnAction::SpawnCreep { .. } => "createCreep",
                SpawnAction::RenewCreep(_) => "renewCreep",
                SpawnAction::RecycleCreep(_) => "recycleCreep",
                SpawnAction::CancelSpawning => "cancelSpawning",
                SpawnAction::SetDirections(_) => "setSpawnDirections",
            },
        ),
        Intent::Tower { actor, action } => (
            *actor,
            match action {
                TowerAction::Attack(_) => "attack",
                TowerAction::Heal(_) => "heal",
                TowerAction::Repair(_) => "repair",
            },
        ),
        Intent::Lab { actor, action } => (
            *actor,
            match action {
                LabAction::RunReaction { .. } => "runReaction",
                LabAction::ReverseReaction { .. } => "reverseReaction",
                LabAction::BoostCreep { .. } => "boostCreep",
                LabAction::UnboostCreep(_) => "unboostCreep",
            },
        ),
        Intent::Controller { actor, action } => (
            *actor,
            match action {
                ControllerAction::Unclaim => "unclaim",
                ControllerAction::ActivateSafeMode => "activateSafeMode",
            },
        ),
        Intent::LinkTransfer { actor, .. } => (*actor, "transfer"),
        Intent::TerminalSend { actor, .. } => (*actor, "send"),
        Intent::ObserveRoom { actor, .. } => (*actor, "observeRoom"),
        Intent::ProcessPower { actor } => (*actor, "processPower"),
        Intent::LaunchNuke { actor, .. } => (*actor, "launchNuke"),
        Intent::FactoryProduce { actor, .. } => (*actor, "produce"),
        Intent::SetPublic { actor, .. } => (*actor, "setPublic"),
        Intent::Room(_) => return None,
    };
    Some((actor, name))
}

#[must_use]
pub const fn creep_action_name(action: &CreepAction) -> &'static str {
    match action {
        CreepAction::Move(_) | CreepAction::MoveToCreep(_) => "move",
        CreepAction::Pull(_) => "pull",
        CreepAction::Harvest(_) => "harvest",
        CreepAction::Attack(_) => "attack",
        CreepAction::RangedAttack(_) => "rangedAttack",
        CreepAction::RangedMassAttack => "rangedMassAttack",
        CreepAction::Heal(_) => "heal",
        CreepAction::RangedHeal(_) => "rangedHeal",
        CreepAction::Build(_) => "build",
        CreepAction::Repair(_) => "repair",
        CreepAction::Dismantle(_) => "dismantle",
        CreepAction::Transfer { .. } => "transfer",
        CreepAction::Withdraw { .. } => "withdraw",
        CreepAction::Drop { .. } => "drop",
        CreepAction::Pickup(_) => "pickup",
        CreepAction::UpgradeController(_) => "upgradeController",
        CreepAction::ClaimController(_) => "claimController",
        CreepAction::ReserveController(_) => "reserveController",
        CreepAction::AttackController(_) => "attackController",
        CreepAction::SignController { .. } => "signController",
        CreepAction::GenerateSafeMode(_) => "generateSafeMode",
        CreepAction::Say { .. } => "say",
        CreepAction::Suicide => "suicide",
    }
}

#[must_use]
pub const fn power_creep_action_name(action: &PowerCreepAction) -> &'static str {
    match action {
        PowerCreepAction::Move(_) | PowerCreepAction::MoveToCreep(_) => "move",
        PowerCreepAction::UsePower { .. } => "usePower",
        PowerCreepAction::EnableRoom(_) => "enableRoom",
        PowerCreepAction::Renew(_) => "renew",
        PowerCreepAction::Transfer { .. } => "transfer",
        PowerCreepAction::Withdraw { .. } => "withdraw",
        PowerCreepAction::Drop { .. } => "drop",
        PowerCreepAction::Pickup(_) => "pickup",
        PowerCreepAction::Say { .. } => "say",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_and_free_intents_are_not_charged() {
        let creep = |action| Intent::Creep { actor: ObjId::from_u64(1), action };
        let mut cpu = IntentCpu::default();
        cpu.charge(&creep(CreepAction::Say { message: "hi".into(), is_public: true }));
        assert!(cpu.billed().abs() < 1e-9);
        cpu.charge(&creep(CreepAction::RangedMassAttack));
        cpu.charge(&creep(CreepAction::RangedMassAttack));
        cpu.charge_push();
        cpu.charge_push();
        assert!((cpu.billed() - 3.0 * INTENT_CPU_COST).abs() < 1e-9);
        assert!((cpu.running() - cpu.billed()).abs() < 1e-9);
    }

    #[test]
    fn a_global_list_is_charged_up_to_its_limit_and_safe_mode_once() {
        let order = ObjId::from_u64(1);
        let mut cpu = IntentCpu::default();
        let cancel = GlobalIntent::Market(MarketAction::CancelOrder(order));
        assert_eq!((0..60).filter(|_| cpu.charge_global(&cancel)).count(), 50);
        let extend = MarketAction::ExtendOrder { order_id: order, add_amount: 1 };
        assert!(cpu.charge_global(&GlobalIntent::Market(extend)));
        for actor in [2, 3, 3] {
            let (actor, action) = (ObjId::from_u64(actor), ControllerAction::ActivateSafeMode);
            cpu.charge(&Intent::Controller { actor, action });
        }
        assert!((cpu.billed() - 52.0 * INTENT_CPU_COST).abs() < 1e-9);
        assert!((cpu.running() - cpu.billed()).abs() < 1e-9);
    }
}
