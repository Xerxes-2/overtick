use std::collections::{BTreeMap, BTreeSet};

use overtick_rules::{active_effect, terminal_cooldown_time};
use overtick_types::{
    EffectId, GlobalIntent, MarketAction, MarketHistoryEntry, MarketOrder, MarketTransaction,
    ObjId, OrderType, PowerId, ResourceType, RoomName, RoomState, StructureType, UserId,
    constants::{
        MARKET_MAX_MODS_PER_TICK, MARKET_ORDER_LIFE_TIME_TICKS, TERMINAL_COOLDOWN,
        market_fee_milli, terminal_energy_cost,
    },
};

use crate::state::World;

struct PendingDeal {
    user: UserId,
    order_id: ObjId,
    amount: u32,
    target_room: Option<RoomName>,
}

#[derive(Default)]
struct MarketTickScratch {
    skipped_orders: BTreeSet<ObjId>,
    cancelled_orders: BTreeSet<ObjId>,
    new_orders: Vec<MarketOrder>,
    deals: Vec<PendingDeal>,
    cancel_counts: BTreeMap<UserId, usize>,
    price_counts: BTreeMap<UserId, usize>,
    extend_counts: BTreeMap<UserId, usize>,
}

pub(crate) fn process_global_market(
    world: &mut World,
    time: u32,
    intents: &[(UserId, GlobalIntent)],
) {
    let mut scratch = MarketTickScratch::default();
    // Official global-intents/market.js executes per-tick stages in fixed order:
    // createOrder -> changeOrderPrice -> extendOrder -> cancelOrder -> deal.
    let mut ordered: Vec<(u8, UserId, &MarketAction)> = intents
        .iter()
        .filter_map(|(user, intent)| match intent {
            GlobalIntent::Market(action) => Some((market_action_stage(action), *user, action)),
            _ => None,
        })
        .collect();
    ordered.sort_by_key(|&(stage, ..)| stage);
    for (_, user, action) in ordered {
        dispatch_market_action(world, time, user, action, &mut scratch);
    }

    scratch.deals.sort_by_key(|d| {
        world.orders.get(&d.order_id).map_or((2u8, u32::MAX), |o| {
            if o.resource_type.is_intershard() {
                (1u8, 0)
            } else {
                match (d.target_room, o.room_name) {
                    (Some(tr), Some(or)) => (0u8, tr.distance_to(or)),
                    _ => (0u8, u32::MAX),
                }
            }
        })
    });

    for deal in scratch.deals {
        exec_deal(world, time, &deal);
    }

    refresh_existing_orders(world, time, &scratch.cancelled_orders);

    // Newly created orders enter the book inactive and activate on the next tick (official parity).
    for order in scratch.new_orders {
        world.orders.insert(order.id, order);
    }

    if time.is_multiple_of(TRANSACTION_PURGE_INTERVAL) {
        purge_transactions(&mut world.transactions);
    }
}

/// The hour between official purges, at 3.6 s a tick.
const TRANSACTION_PURGE_INTERVAL: u32 = 1000;

/// Backend `purgeTransactions`: the last 100 of each sender and of each recipient stay.
fn purge_transactions(transactions: &mut Vec<MarketTransaction>) {
    const KEPT: u32 = 100;
    let (mut sent, mut received) = (BTreeMap::new(), BTreeMap::new());
    let mut counts = |t: &MarketTransaction| {
        let sent: &mut u32 = sent.entry(t.sender).or_default();
        let received: &mut u32 = received.entry(t.recipient).or_default();
        let keep = *sent < KEPT || *received < KEPT;
        *sent += 1;
        *received += 1;
        keep
    };
    transactions.reverse();
    transactions.retain(|t| counts(t));
    transactions.reverse();
}

fn market_action_stage(action: &MarketAction) -> u8 {
    match action {
        MarketAction::CreateOrder { .. } => 0,
        MarketAction::ChangeOrderPrice { .. } => 1,
        MarketAction::ExtendOrder { .. } => 2,
        MarketAction::CancelOrder { .. } => 3,
        MarketAction::Deal { .. } => 4,
    }
}

fn bump_capped(counts: &mut BTreeMap<UserId, usize>, user: UserId) -> bool {
    let entry = counts.entry(user).or_default();
    if *entry >= MARKET_MAX_MODS_PER_TICK {
        return false;
    }
    *entry += 1;
    true
}

fn queue_market_deal(
    world: &World,
    user: UserId,
    order_id: ObjId,
    amount: u32,
    target_room: Option<RoomName>,
    scratch: &mut MarketTickScratch,
) {
    let Some(order) = world.orders.get(&order_id) else {
        return;
    };
    let valid_actor = order.resource_type.is_intershard()
        || target_room.is_some_and(|r| room_terminal_owner(world, r) == Some(user));
    if amount > 0 && !scratch.skipped_orders.contains(&order_id) && valid_actor {
        scratch.deals.push(PendingDeal { user, order_id, amount, target_room });
    }
}

fn dispatch_market_action(
    world: &mut World,
    time: u32,
    user: UserId,
    action: &MarketAction,
    scratch: &mut MarketTickScratch,
) {
    match action {
        MarketAction::CreateOrder {
            order_type,
            resource_type,
            price_milli,
            total_amount,
            room_name,
        } => {
            if let Some(order) = exec_create_order(
                world,
                time,
                user,
                *order_type,
                *resource_type,
                *price_milli,
                *total_amount,
                *room_name,
            ) {
                scratch.new_orders.push(order);
            }
        }
        MarketAction::ChangeOrderPrice { order_id, new_price_milli } => {
            if bump_capped(&mut scratch.price_counts, user) {
                exec_change_order_price(
                    world,
                    user,
                    *order_id,
                    *new_price_milli,
                    &mut scratch.skipped_orders,
                );
            }
        }
        MarketAction::ExtendOrder { order_id, add_amount } => {
            if bump_capped(&mut scratch.extend_counts, user) {
                exec_extend_order(world, user, *order_id, *add_amount);
            }
        }
        MarketAction::CancelOrder(order_id) => {
            if bump_capped(&mut scratch.cancel_counts, user)
                && let Some(order) = world.orders.get_mut(order_id)
                && order.user == Some(user)
            {
                order.remaining_amount = 0;
                scratch.cancelled_orders.insert(*order_id);
            }
        }
        MarketAction::Deal { order_id, amount, target_room } => {
            queue_market_deal(world, user, *order_id, *amount, *target_room, scratch);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_create_order(
    world: &mut World,
    time: u32,
    user: UserId,
    order_type: OrderType,
    resource_type: ResourceType,
    price_milli: u64,
    total_amount: u32,
    room_name: Option<RoomName>,
) -> Option<MarketOrder> {
    if price_milli == 0 || total_amount == 0 {
        return None;
    }
    let stored_room = if resource_type.is_intershard() {
        None
    } else {
        let rn = room_name?;
        if room_terminal_owner(world, rn) != Some(user) {
            return None;
        }
        Some(rn)
    };
    let fee = market_fee_milli(price_milli, total_amount);
    let u = world.users.get_mut(&user)?;
    if u.credits_milli < fee {
        return None;
    }
    u.credits_milli -= fee;
    let id = world.alloc_global_id(time);
    Some(MarketOrder {
        id,
        user: Some(user),
        order_type,
        resource_type,
        room_name: stored_room,
        price_milli,
        total_amount,
        remaining_amount: total_amount,
        amount: 0,
        active: false,
        created: time,
    })
}

fn exec_change_order_price(
    world: &mut World,
    user: UserId,
    order_id: ObjId,
    new_price_milli: u64,
    skipped_orders: &mut BTreeSet<ObjId>,
) {
    if new_price_milli == 0 {
        return;
    }
    let Some((old_price, remaining)) = world
        .orders
        .get(&order_id)
        .filter(|o| o.user == Some(user))
        .map(|o| (o.price_milli, o.remaining_amount))
    else {
        return;
    };
    if new_price_milli != old_price {
        skipped_orders.insert(order_id);
    }
    if new_price_milli > old_price {
        let fee = market_fee_milli(new_price_milli - old_price, remaining);
        let Some(u) = world.users.get_mut(&user) else {
            return;
        };
        if u.credits_milli < fee {
            return;
        }
        u.credits_milli -= fee;
    }
    if let Some(order) = world.orders.get_mut(&order_id) {
        order.price_milli = new_price_milli;
    }
}

fn exec_extend_order(world: &mut World, user: UserId, order_id: ObjId, add_amount: u32) {
    if add_amount == 0 {
        return;
    }
    let Some(price_milli) =
        world.orders.get(&order_id).filter(|o| o.user == Some(user)).map(|o| o.price_milli)
    else {
        return;
    };
    let fee = market_fee_milli(price_milli, add_amount);
    let Some(u) = world.users.get_mut(&user) else {
        return;
    };
    if u.credits_milli < fee {
        return;
    }
    u.credits_milli -= fee;
    if let Some(order) = world.orders.get_mut(&order_id) {
        order.remaining_amount = order.remaining_amount.saturating_add(add_amount);
        order.total_amount = order.total_amount.saturating_add(add_amount);
    }
}

struct DealPlan {
    order_id: ObjId,
    order_type: OrderType,
    order_price_milli: u64,
    seller_room: RoomName,
    buyer_room: RoomName,
    fee_room: RoomName,
    seller_user: Option<UserId>,
    buyer_user: Option<UserId>,
    resource: ResourceType,
    amount: u32,
    deal_cost: u64,
    transfer_cost: u32,
    cooldown: u32,
}

fn exec_deal(world: &mut World, time: u32, deal: &PendingDeal) {
    if world.orders.get(&deal.order_id).is_some_and(|o| o.resource_type.is_intershard()) {
        exec_intershard_deal(world, time, deal);
        return;
    }
    let Some(plan) = plan_deal(world, time, deal) else {
        return;
    };
    commit_deal(world, time, &plan);
}

fn exec_intershard_deal(world: &mut World, time: u32, deal: &PendingDeal) {
    let Some(order) = world.orders.get(&deal.order_id).cloned() else {
        return;
    };
    let (seller_user, buyer_user) = match order.order_type {
        OrderType::Sell => (order.user, Some(deal.user)),
        OrderType::Buy => (Some(deal.user), order.user),
    };
    let mut amount = deal.amount.min(order.amount).min(order.remaining_amount);
    if let Some(seller) = seller_user {
        let stock = world
            .users
            .get(&seller)
            .and_then(|u| u.resources.get(&order.resource_type).copied())
            .unwrap_or(0);
        amount = amount.min(stock);
    }
    if amount == 0 {
        return;
    }
    let deal_cost = (u128::from(amount) * u128::from(order.price_milli)) as u64;
    if let Some(buyer) = buyer_user {
        let credits = world.users.get(&buyer).map_or(0, |u| u.credits_milli);
        if credits < deal_cost {
            return;
        }
    }
    if let Some(seller) = seller_user
        && let Some(u) = world.users.get_mut(&seller)
    {
        let entry = u.resources.entry(order.resource_type).or_default();
        *entry = entry.saturating_sub(amount);
        u.credits_milli = u.credits_milli.saturating_add(deal_cost);
    }
    if let Some(buyer) = buyer_user
        && let Some(u) = world.users.get_mut(&buyer)
    {
        *u.resources.entry(order.resource_type).or_default() += amount;
        u.credits_milli = u.credits_milli.saturating_sub(deal_cost);
    }
    if let Some(order_mut) = world.orders.get_mut(&order.id) {
        order_mut.amount = order_mut.amount.saturating_sub(amount);
        order_mut.remaining_amount = order_mut.remaining_amount.saturating_sub(amount);
    }
    record_market_history(world, time, order.resource_type, amount, order.price_milli);
}

fn plan_deal(world: &World, time: u32, deal: &PendingDeal) -> Option<DealPlan> {
    let order = world.orders.get(&deal.order_id)?;
    let target_room = deal.target_room?;
    let order_room = order.room_name?;
    let target_term = find_room_terminal(world, target_room)?;
    let order_term = find_room_terminal(world, order_room)?;
    if terminal_cooldown_time(target_term) > time {
        return None;
    }
    let (seller_room, buyer_room, seller_term, buyer_term) = match order.order_type {
        OrderType::Sell => (order_room, target_room, Some(order_term), Some(target_term)),
        OrderType::Buy => (target_room, order_room, Some(target_term), Some(order_term)),
    };
    if !world.has_terminal_connection(seller_room, buyer_room) {
        return None;
    }
    let seller_user = seller_term.and_then(|t| t.owner);
    let buyer_user = buyer_term.and_then(|t| t.owner);
    let amount = clamp_terminal_capacity(
        seller_term,
        buyer_term,
        order.resource_type,
        deal.amount.min(order.remaining_amount),
    );
    if amount == 0 {
        return None;
    }
    let (amount, deal_cost) = clamp_by_buyer_credits(world, buyer_user, amount, order.price_milli)?;
    let mult = operate_terminal_multiplier(world.rooms.get(&target_room)?, target_term.id, time);
    let dist = seller_room.distance_to(buyer_room);
    let base_cost = terminal_energy_cost(amount, dist);
    let transfer_cost = (f64::from(base_cost) * mult).ceil() as u32;
    let cooldown = (f64::from(TERMINAL_COOLDOWN) * mult).round() as u32;

    let fee_is_seller = target_room == seller_room;
    let required_energy = if fee_is_seller && order.resource_type == ResourceType::Energy {
        amount.saturating_add(transfer_cost)
    } else {
        transfer_cost
    };
    if target_term.store.amount(ResourceType::Energy) < required_energy {
        return None;
    }

    Some(DealPlan {
        order_id: order.id,
        order_type: order.order_type,
        order_price_milli: order.price_milli,
        seller_room,
        buyer_room,
        fee_room: target_room,
        seller_user,
        buyer_user,
        resource: order.resource_type,
        amount,
        deal_cost,
        transfer_cost,
        cooldown,
    })
}

fn clamp_terminal_capacity(
    seller: Option<&overtick_types::Structure>,
    buyer: Option<&overtick_types::Structure>,
    resource: ResourceType,
    mut amount: u32,
) -> u32 {
    if let Some(st) = seller
        && st.owner.is_some()
    {
        amount = amount.min(st.store.amount(resource));
    }
    if let Some(bt) = buyer
        && bt.owner.is_some()
    {
        amount = amount.min(bt.store.free_for(resource));
    }
    amount
}

fn clamp_by_buyer_credits(
    world: &World,
    buyer_user: Option<UserId>,
    amount: u32,
    price_milli: u64,
) -> Option<(u32, u64)> {
    let mut deal_cost = u64::from(amount).saturating_mul(price_milli);
    let mut final_amount = amount;
    if let Some(uid) = buyer_user {
        let money = world.users.get(&uid).map_or(0, |u| u.credits_milli);
        deal_cost = deal_cost.min(money);
        final_amount = deal_cost.checked_div(price_milli)? as u32;
        deal_cost = u64::from(final_amount).saturating_mul(price_milli);
        if final_amount == 0 {
            return None;
        }
    }
    Some((final_amount, deal_cost))
}

fn settle_deal_credits(world: &mut World, plan: &DealPlan) {
    if let Some(uid) = plan.seller_user
        && let Some(u) = world.users.get_mut(&uid)
    {
        u.credits_milli = u.credits_milli.saturating_add(plan.deal_cost);
    }
    if let Some(uid) = plan.buyer_user
        && let Some(u) = world.users.get_mut(&uid)
    {
        u.credits_milli = u.credits_milli.saturating_sub(plan.deal_cost);
    }
}

fn commit_deal(world: &mut World, time: u32, plan: &DealPlan) {
    // Official `executeTransfer` debits an unowned seller terminal too, but never credits an
    // unowned buyer one.
    if let Some(seller) = find_room_terminal_mut(world, plan.seller_room) {
        seller.store.remove(plan.resource, plan.amount);
    }
    if plan.buyer_user.is_some()
        && let Some(buyer) = find_room_terminal_mut(world, plan.buyer_room)
    {
        buyer.store.add(plan.resource, plan.amount);
    }
    if let Some(fee_term) = find_room_terminal_mut(world, plan.fee_room) {
        fee_term.store.remove(ResourceType::Energy, plan.transfer_cost);
        if let overtick_types::StructureData::Terminal { ref mut cooldown_time } = fee_term.data {
            *cooldown_time = time + plan.cooldown;
        }
    }
    settle_deal_credits(world, plan);
    if let Some(order) = world.orders.get_mut(&plan.order_id) {
        order.amount = order.amount.saturating_sub(plan.amount);
        order.remaining_amount = order.remaining_amount.saturating_sub(plan.amount);
    }
    world.active_rooms.insert(plan.seller_room);
    world.active_rooms.insert(plan.buyer_room);
    // Backend `calcMarketStats` aggregates only users' `market.sell` money entries.
    if plan.seller_user.is_some() {
        record_market_history(world, time, plan.resource, plan.amount, plan.order_price_milli);
    }
    let id = world.alloc_global_id(time);
    world.transactions.push(MarketTransaction {
        id,
        time,
        sender: plan.seller_user,
        recipient: plan.buyer_user,
        resource_type: plan.resource,
        amount: plan.amount,
        from: Some(plan.seller_room),
        to: Some(plan.buyer_room),
        order_id: Some(plan.order_id),
        order_type: Some(plan.order_type),
        order_price_milli: Some(plan.order_price_milli),
        description: None,
    });
}

/// Backend `calcMarketStats`: volume-weighted mean and standard deviation of the day's sell
/// prices, each rounded to 3 decimals (one milli).
fn record_market_history(
    world: &mut World,
    time: u32,
    resource_type: ResourceType,
    amount: u32,
    price_milli: u64,
) {
    // Deterministic day bucket (~28,800 ticks/day at 3s/tick).
    let day = time / 28_800;
    let date = smol_str::SmolStr::from(format!("day-{day:04}"));
    let same_bucket = |h: &MarketHistoryEntry| h.resource_type == resource_type && h.date == date;
    if !world.market_history.iter().any(same_bucket) {
        world.market_history.push(MarketHistoryEntry {
            resource_type,
            date: date.clone(),
            transactions: 0,
            volume: 0,
            avg_price_milli: 0,
            stddev_price_milli: 0,
            sum_price_milli: 0,
            sum_price_milli_sq: 0,
        });
        trim_resource_history(&mut world.market_history, resource_type);
    }
    let Some(entry) = world.market_history.iter_mut().find(|h| same_bucket(h)) else {
        return;
    };
    let (amt, price) = (u128::from(amount), u128::from(price_milli));
    entry.transactions = entry.transactions.saturating_add(1);
    entry.volume = entry.volume.saturating_add(u64::from(amount));
    entry.sum_price_milli = entry.sum_price_milli.saturating_add(amt * price);
    entry.sum_price_milli_sq =
        entry.sum_price_milli_sq.saturating_add(amt.saturating_mul(price * price));
    let vol = u128::from(entry.volume);
    let Some(two_vol) = vol.checked_mul(2).filter(|&v| v > 0) else {
        return;
    };
    // round(x / v) == (2x + v) / 2v, and round(√n / v) == (√(4n) + v) / 2v in integers.
    let sum = entry.sum_price_milli;
    entry.avg_price_milli = (sum.saturating_mul(2).saturating_add(vol) / two_vol) as u64;
    let spread =
        entry.sum_price_milli_sq.saturating_mul(vol).saturating_sub(sum.saturating_mul(sum));
    entry.stddev_price_milli =
        (spread.saturating_mul(4).isqrt().saturating_add(vol) / two_vol) as u64;
}

fn trim_resource_history(history: &mut Vec<MarketHistoryEntry>, resource: ResourceType) {
    let count = history.iter().filter(|h| h.resource_type == resource).count();
    if count <= 14 {
        return;
    }
    let mut to_drop = count - 14;
    history.retain(|h| {
        if h.resource_type == resource && to_drop > 0 {
            to_drop -= 1;
            false
        } else {
            true
        }
    });
}

fn refresh_existing_orders(world: &mut World, time: u32, cancelled: &BTreeSet<ObjId>) {
    for id in cancelled {
        world.orders.remove(id);
    }
    let ids: Vec<ObjId> = world.orders.keys().copied().collect();
    for id in ids {
        let Some(order) = world.orders.get(&id) else {
            continue;
        };
        let Some(owner) = order.user else {
            continue;
        };
        if time.saturating_sub(order.created) > MARKET_ORDER_LIFE_TIME_TICKS {
            let refund =
                (u128::from(order.remaining_amount) * u128::from(order.price_milli) / 20) as u64;
            if refund > 0
                && let Some(u) = world.users.get_mut(&owner)
            {
                u.credits_milli = u.credits_milli.saturating_add(refund);
            }
            world.orders.remove(&id);
            continue;
        }
        let (new_active, new_amount) = compute_order_availability(world, owner, order);
        // Official refresh leaves an inactive sell order with nothing to sell untouched.
        if order.order_type == OrderType::Sell && !order.active && !new_active {
            continue;
        }
        if let Some(order_mut) = world.orders.get_mut(&id) {
            order_mut.active = new_active;
            order_mut.amount = new_amount;
        }
    }
}

fn compute_order_availability(world: &World, owner: UserId, order: &MarketOrder) -> (bool, u32) {
    if order.resource_type.is_intershard() {
        return match order.order_type {
            OrderType::Sell => {
                let stock = world
                    .users
                    .get(&owner)
                    .and_then(|u| u.resources.get(&order.resource_type).copied())
                    .unwrap_or(0);
                let avail = stock.min(order.remaining_amount);
                (avail > 0, avail)
            }
            OrderType::Buy => {
                let money = world.users.get(&owner).map_or(0, |u| u.credits_milli);
                let affordable =
                    money.checked_div(order.price_milli).unwrap_or(0).min(u64::from(u32::MAX))
                        as u32;
                let avail = affordable.min(order.remaining_amount);
                (avail > 0, avail)
            }
        };
    }
    let Some(room_name) = order.room_name else {
        return (false, 0);
    };
    let term = find_room_terminal(world, room_name);
    let owned_term = term.filter(|t| t.owner == Some(owner));
    match order.order_type {
        OrderType::Sell => {
            let stock = owned_term.map_or(0, |t| t.store.amount(order.resource_type));
            let avail = stock.min(order.remaining_amount);
            (avail > 0, avail)
        }
        OrderType::Buy => {
            let money = world.users.get(&owner).map_or(0, |u| u.credits_milli);
            let affordable =
                money.checked_div(order.price_milli).unwrap_or(0).min(u64::from(u32::MAX)) as u32;
            let mut amount = affordable.min(order.remaining_amount);
            if let Some(t) = term
                && t.owner.is_some()
            {
                amount = amount.min(t.store.free_for(order.resource_type));
            }
            (owned_term.is_some() && amount > 0, amount)
        }
    }
}

pub(crate) fn find_room_terminal(
    world: &World,
    room_name: RoomName,
) -> Option<&overtick_types::Structure> {
    world
        .rooms
        .get(&room_name)?
        .structures
        .iter()
        .find(|s| s.structure_type() == StructureType::Terminal)
}

fn find_room_terminal_mut(
    world: &mut World,
    room_name: RoomName,
) -> Option<&mut overtick_types::Structure> {
    world
        .rooms
        .get_mut(&room_name)?
        .structures
        .iter_mut()
        .find(|s| s.structure_type() == StructureType::Terminal)
}

pub(crate) fn room_terminal_owner(world: &World, room_name: RoomName) -> Option<UserId> {
    find_room_terminal(world, room_name).and_then(|t| t.owner)
}

/// Official global-intents/market.js checks strict `endTime > gameTime` on execution.
pub(crate) fn operate_terminal_multiplier(room: &RoomState, term_id: ObjId, time: u32) -> f64 {
    active_effect(room, term_id, EffectId::PWR_OPERATE_TERMINAL, time)
        .filter(|e| e.level >= 1)
        .map_or(1.0, |e| PowerId::OperateTerminal.info().effect_for(e.level))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_purge_keeps_the_last_hundred_each_way() {
        let deal = |time, sender, recipient| MarketTransaction {
            id: ObjId::from_u64(u64::from(time)),
            time,
            sender: Some(UserId(sender)),
            recipient: Some(UserId(recipient)),
            resource_type: ResourceType::Energy,
            amount: 1,
            from: None,
            to: None,
            order_id: None,
            order_type: None,
            order_price_milli: None,
            description: None,
        };
        let mut world = World::new(1000);
        world.transactions.push(deal(0, 1, 3));
        world.transactions.extend((1..=150).map(|t| deal(t, 1, 2)));
        process_global_market(&mut world, 999, &[]);
        assert_eq!(world.transactions.len(), 151);
        process_global_market(&mut world, 1000, &[]);
        let times: Vec<u32> = world.transactions.iter().map(|t| t.time).collect();
        // The first is the only one its recipient ever got.
        assert_eq!(times, std::iter::once(0).chain(51..=150).collect::<Vec<_>>());
    }
}
