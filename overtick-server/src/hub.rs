use std::{
    collections::BTreeMap,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures_channel::mpsc;
use futures_util::{FutureExt, Stream, StreamExt};
use overtick_types::{RoomName, UserId};
use simd_json::{OwnedValue as Value, json, prelude::*};

use crate::{
    diff::{RoomMap2, format_user_id},
    sent_frames::SentFrames,
};

/// A client that leaves more than this unread is dropped.
const MAX_UNREAD_BYTES: usize = 16 * 1024 * 1024;
/// The game opens a dialog with what comes here.
pub(crate) const SERVER_MESSAGE_CHANNEL: &str = "server-message";
pub(crate) const TERMINAL_GRID_CHANNEL: &str = "terminalGrid";
const MAX_MEMORY_SUBS_PER_CLIENT: usize = 100;
/// The ids of game clients start here, so that an id tells which hub has the client.
pub(crate) const FIRST_GAME_CLIENT: u64 = 1 << 63;

/// The frames on their way to one client.
#[must_use]
pub fn client_channel() -> (ClientTx, ClientRx) {
    let (tx, rx) = mpsc::unbounded();
    let unread = Arc::new(AtomicUsize::new(0));
    (ClientTx { tx, unread: Arc::clone(&unread) }, ClientRx { rx, unread })
}

#[derive(Debug, Clone)]
pub struct ClientTx {
    tx: mpsc::UnboundedSender<String>,
    unread: Arc<AtomicUsize>,
}

impl ClientTx {
    /// Returns `false` once the client is gone or too far behind, which closes the channel.
    pub fn send(&self, frame: String) -> bool {
        if self.unread.fetch_add(frame.len(), Ordering::Relaxed) > MAX_UNREAD_BYTES {
            self.tx.close_channel();
        }
        self.tx.unbounded_send(frame).is_ok()
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

#[derive(Debug)]
pub struct ClientRx {
    rx: mpsc::UnboundedReceiver<String>,
    unread: Arc<AtomicUsize>,
}

impl ClientRx {
    pub fn try_recv(&mut self) -> Option<String> {
        self.next().now_or_never().flatten()
    }
}

impl Stream for ClientRx {
    type Item = String;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<String>> {
        let frame = self.rx.poll_next_unpin(cx);
        if let Poll::Ready(Some(frame)) = &frame {
            self.unread.fetch_sub(frame.len(), Ordering::Relaxed);
        }
        frame
    }
}

pub const MAX_ROOM_SUBS_PER_CLIENT: usize = 2;

#[derive(Debug)]
struct RoomSub {
    client_id: u64,
    user: Option<UserId>,
    channel: String,
    tx: ClientTx,
    seq: u64,
    /// Official `rooms.js`: over-limit subscriptions stay tracked and get `err@` every tick.
    limited: bool,
    /// Resumed from `limited`: the next frame must be a full snapshot.
    resync: bool,
}

#[derive(Debug)]
struct MemorySub {
    client_id: u64,
    path: String,
    channel: String,
    tx: ClientTx,
}

#[derive(Debug)]
struct Map2Sub {
    client_id: u64,
    channel: String,
    tx: ClientTx,
    since: Instant,
    sent: Option<(Arc<str>, Instant)>,
}

impl Map2Sub {
    /// The game colours what a player owns when a frame comes, and learns the colour only after it
    /// has subscribed, or when its settings change.
    fn needs(&self, frame: &str, now: Instant) -> bool {
        let is_new = now.saturating_duration_since(self.since) < Duration::from_secs(2);
        is_new
            || self.sent.as_ref().is_none_or(|(sent, at)| {
                **sent != *frame || now.saturating_duration_since(*at) >= Duration::from_secs(5)
            })
    }
}

#[derive(Debug)]
struct TerminalGridSub {
    client_id: u64,
    tx: ClientTx,
    sent: Option<Value>,
}

/// Subscription hub tracking connected WebSocket/SockJS observers per room and per user channel.
#[derive(Debug, Default)]
pub struct SubscriptionHub {
    next_id: u64,
    /// As whom each has signed in.
    clients: BTreeMap<u64, Option<UserId>>,
    room_subs: BTreeMap<RoomName, Vec<RoomSub>>,
    map2_subs: BTreeMap<RoomName, Vec<Map2Sub>>,
    terminal_grid_subs: Vec<TerminalGridSub>,
    server_message_subs: Vec<(u64, ClientTx)>,
    map_visual_subs: BTreeMap<UserId, Vec<(u64, String, ClientTx)>>,
    console_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    cpu_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    code_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    branch_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    message_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    money_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    resource_subs: BTreeMap<UserId, Vec<(u64, ClientTx)>>,
    respondent_subs: BTreeMap<(UserId, UserId), Vec<(u64, ClientTx)>>,
    memory_subs: BTreeMap<UserId, Vec<MemorySub>>,
    pub(crate) sent: SentFrames,
}

impl SubscriptionHub {
    pub(crate) fn for_the_game() -> Self {
        Self { next_id: FIRST_GAME_CLIENT, ..Self::default() }
    }

    pub fn alloc_client_id(&mut self) -> u64 {
        self.next_id += 1;
        self.clients.insert(self.next_id, None);
        self.next_id
    }

    /// One entry for each client.
    pub(crate) fn client_users(&self) -> Vec<Option<UserId>> {
        self.clients.values().copied().collect()
    }

    /// Subscribes `client_id` to `room`. Returns `false` if the subscription is over the
    /// per-connection limit; it stays tracked and resumes once the client is back under it.
    pub fn subscribe_room(
        &mut self,
        client_id: u64,
        user: Option<UserId>,
        room: RoomName,
        channel: String,
        tx: ClientTx,
    ) -> bool {
        self.next_id += 1;
        let seq = self.next_id;
        let list = self.room_subs.entry(room).or_default();
        if let Some(existing) =
            list.iter_mut().find(|s| s.client_id == client_id && s.channel == channel)
        {
            existing.user = user;
            existing.tx = tx;
        } else {
            list.push(RoomSub {
                client_id,
                user,
                channel: channel.clone(),
                tx,
                seq,
                limited: false,
                resync: false,
            });
        }
        self.enforce_room_limits();
        let Some(sub) = self
            .room_subs
            .get_mut(&room)
            .and_then(|l| l.iter_mut().find(|s| s.client_id == client_id && s.channel == channel))
        else {
            return false;
        };
        // The caller sends the snapshot right away.
        sub.resync = false;
        !sub.limited
    }

    /// Oldest subscriptions of each client win; the rest are limited until older ones go.
    pub fn enforce_room_limits(&mut self) {
        let mut order: Vec<(u64, RoomName, usize)> = self
            .room_subs
            .iter()
            .flat_map(|(&room, list)| list.iter().enumerate().map(move |(i, s)| (s.seq, room, i)))
            .collect();
        order.sort_unstable();
        let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
        for (_, room, idx) in order {
            let Some(sub) = self.room_subs.get_mut(&room).and_then(|l| l.get_mut(idx)) else {
                continue;
            };
            let n = counts.entry(sub.client_id).or_default();
            *n += 1;
            let limited = *n > MAX_ROOM_SUBS_PER_CLIENT;
            sub.resync |= sub.limited && !limited;
            sub.limited = limited;
        }
    }

    pub fn unsubscribe_room(&mut self, client_id: u64, room: RoomName) {
        self.sent.forget_client_room(client_id, room);
        if let Some(list) = self.room_subs.get_mut(&room) {
            list.retain(|s| s.client_id != client_id);
            if list.is_empty() {
                self.room_subs.remove(&room);
                self.sent.forget_room(room);
            }
        }
    }

    pub fn subscribe_console(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.console_subs, client_id, user, tx);
    }

    pub fn unsubscribe_console(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.console_subs, client_id, user);
    }

    pub fn subscribe_cpu(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.cpu_subs, client_id, user, tx);
    }

    pub fn unsubscribe_cpu(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.cpu_subs, client_id, user);
    }

    pub fn subscribe_code(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.code_subs, client_id, user, tx);
    }

    pub fn unsubscribe_code(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.code_subs, client_id, user);
    }

    pub fn subscribe_branch(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.branch_subs, client_id, user, tx);
    }

    pub fn unsubscribe_branch(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.branch_subs, client_id, user);
    }

    pub fn subscribe_new_message(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.message_subs, client_id, user, tx);
    }

    pub fn unsubscribe_new_message(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.message_subs, client_id, user);
    }

    pub fn subscribe_resources(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.resource_subs, client_id, user, tx);
    }

    pub fn unsubscribe_resources(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.resource_subs, client_id, user);
    }

    pub fn subscribe_respondent(
        &mut self,
        client_id: u64,
        user: UserId,
        respondent: UserId,
        tx: ClientTx,
    ) {
        add_user_sub(&mut self.respondent_subs, client_id, (user, respondent), tx);
    }

    pub fn unsubscribe_respondent(&mut self, client_id: u64, user: UserId, respondent: UserId) {
        remove_user_sub(&mut self.respondent_subs, client_id, (user, respondent));
    }

    pub fn subscribe_map_visual(
        &mut self,
        client_id: u64,
        user: UserId,
        channel: String,
        tx: ClientTx,
    ) {
        add_channel_sub(&mut self.map_visual_subs, client_id, user, channel, tx);
    }

    pub fn unsubscribe_map_visual(&mut self, client_id: u64, user: UserId) {
        retain_subs(&mut self.map_visual_subs, user, |(id, ..)| *id != client_id);
        self.sent.keep_map_visuals(|user| self.map_visual_subs.contains_key(user));
    }

    pub fn subscribe_memory(
        &mut self,
        client_id: u64,
        user: UserId,
        path: String,
        channel: String,
        tx: ClientTx,
    ) {
        let list = self.memory_subs.entry(user).or_default();
        let mut own = <[_]>::iter(list).filter(|s| s.client_id == client_id);
        if own.clone().count() < MAX_MEMORY_SUBS_PER_CLIENT && !own.any(|s| s.channel == channel) {
            list.push(MemorySub { client_id, path, channel, tx });
        }
    }

    pub fn unsubscribe_memory(&mut self, client_id: u64, user: UserId, channel: &str) {
        retain_subs(&mut self.memory_subs, user, |s| {
            s.client_id != client_id || s.channel != channel
        });
    }

    /// The next [`Self::publish_map2`] sends the client its first frame.
    pub fn subscribe_map2(
        &mut self,
        client_id: u64,
        room: RoomName,
        channel: String,
        tx: ClientTx,
        now: Instant,
    ) {
        let list = self.map2_subs.entry(room).or_default();
        list.retain(|s| s.client_id != client_id || s.channel != channel);
        list.push(Map2Sub { client_id, channel, tx, since: now, sent: None });
    }

    pub fn unsubscribe_map2(&mut self, client_id: u64, room: RoomName) {
        retain_subs(&mut self.map2_subs, room, |s| s.client_id != client_id);
    }

    pub fn subscribe_server_message(&mut self, client_id: u64, tx: ClientTx) {
        self.unsubscribe_server_message(client_id);
        self.server_message_subs.push((client_id, tx));
    }

    pub fn unsubscribe_server_message(&mut self, client_id: u64) {
        self.server_message_subs.retain(|(id, _)| *id != client_id);
    }

    /// Returns how many clients it went to.
    pub fn publish_server_message(&mut self, text: &str) -> usize {
        let frame = json!([SERVER_MESSAGE_CHANNEL, text]).encode();
        self.server_message_subs.retain(|(_, tx)| tx.send(frame.clone()));
        self.server_message_subs.len()
    }

    /// The next [`Self::publish_terminal_grid`] sends the client its first grid.
    pub fn subscribe_terminal_grid(&mut self, client_id: u64, tx: ClientTx) {
        self.unsubscribe_terminal_grid(client_id);
        self.terminal_grid_subs.push(TerminalGridSub { client_id, tx, sent: None });
    }

    pub fn unsubscribe_terminal_grid(&mut self, client_id: u64) {
        self.terminal_grid_subs.retain(|s| s.client_id != client_id);
    }

    #[must_use]
    pub fn is_terminal_grid_observed(&self) -> bool {
        !self.terminal_grid_subs.is_empty()
    }

    pub fn publish_terminal_grid(&mut self, grid: &Value) {
        self.terminal_grid_subs.retain_mut(|s| {
            if s.sent.as_ref() == Some(grid) {
                return !s.tx.is_closed();
            }
            s.sent = Some(grid.clone());
            s.tx.send(json!([TERMINAL_GRID_CHANNEL, grid]).encode())
        });
    }

    pub fn set_client_user(&mut self, client_id: u64, user: Option<UserId>) {
        self.sent.forget_client(client_id);
        if let Some(known) = self.clients.get_mut(&client_id) {
            *known = user;
        }
        for list in self.room_subs.values_mut() {
            for sub in list {
                if sub.client_id == client_id {
                    sub.user = user;
                }
            }
        }
    }

    /// Removes a disconnected client from all channels.
    pub fn remove_client(&mut self, client_id: u64) {
        self.clients.remove(&client_id);
        self.sent.forget_client(client_id);
        self.room_subs.retain(|&room, list| {
            list.retain(|s| s.client_id != client_id);
            if list.is_empty() {
                self.sent.forget_room(room);
            }
            !list.is_empty()
        });
        self.map2_subs.retain(|_, list| {
            list.retain(|s| s.client_id != client_id);
            !list.is_empty()
        });
        self.unsubscribe_terminal_grid(client_id);
        self.unsubscribe_server_message(client_id);
        retain_non_empty_tuple(&mut self.map_visual_subs, client_id);
        retain_non_empty_pair(&mut self.console_subs, client_id);
        retain_non_empty_pair(&mut self.cpu_subs, client_id);
        retain_non_empty_pair(&mut self.code_subs, client_id);
        retain_non_empty_pair(&mut self.branch_subs, client_id);
        retain_non_empty_pair(&mut self.message_subs, client_id);
        retain_non_empty_pair(&mut self.money_subs, client_id);
        retain_non_empty_pair(&mut self.resource_subs, client_id);
        retain_non_empty_pair(&mut self.respondent_subs, client_id);
        self.memory_subs.retain(|_, list| {
            list.retain(|s| s.client_id != client_id);
            !list.is_empty()
        });
        self.sent.keep_map_visuals(|user| self.map_visual_subs.contains_key(user));
    }

    pub(crate) fn is_watched(&self, room: RoomName) -> bool {
        self.room_subs.contains_key(&room)
    }

    #[must_use]
    pub fn observed_rooms(&self) -> Vec<RoomName> {
        self.room_subs.keys().copied().collect()
    }

    #[must_use]
    pub fn observed_map2_rooms(&self) -> Vec<RoomName> {
        self.map2_subs.keys().copied().collect()
    }

    #[must_use]
    pub fn observed_map_visual_users(&self) -> Vec<UserId> {
        self.map_visual_subs.keys().copied().collect()
    }

    pub fn publish_map2(&mut self, room: RoomName, frame: &RoomMap2, now: Instant) {
        let frame: Arc<str> = simd_json::serde::to_string(frame).unwrap_or_default().into();
        retain_subs(&mut self.map2_subs, room, |s| {
            if !s.needs(&frame, now) {
                return !s.tx.is_closed();
            }
            s.sent = Some((Arc::clone(&frame), now));
            s.tx.send(format!("[{},{frame}]", Value::from(s.channel.as_str()).encode()))
        });
    }

    pub fn publish_map_visual(&mut self, user: UserId, visual: &str) {
        retain_subs(&mut self.map_visual_subs, user, |(_, channel, tx)| {
            tx.send(json!([channel, visual]).encode())
        });
    }
}

/// Per-user room overlay fields delivered privately to a single subscriber.
#[derive(Debug, Default, Clone)]
pub(crate) struct UserRoomOverlay {
    pub(crate) visual: Option<String>,
    pub(crate) flags: Option<String>,
    pub(crate) private_says: BTreeMap<String, Value>,
}

fn overlay_frame(base_frame: Option<&Value>, time: u32, overlay: UserRoomOverlay) -> Value {
    let mut frame = base_frame
        .cloned()
        .unwrap_or_else(|| json!({ "objects": {}, "gameTime": time, "info": { "mode": "world" } }));
    if let Some(vis) = overlay.visual {
        let _ = frame.insert("visual", vis);
    }
    if let Some(flags) = overlay.flags {
        let _ = frame.insert("flags", flags);
    }
    apply_private_says(&mut frame, &overlay.private_says);
    frame
}

fn apply_private_says(frame: &mut Value, private_says: &BTreeMap<String, Value>) {
    if private_says.is_empty() {
        return;
    }
    let Some(objs) = frame.get_mut("objects").and_then(Value::as_object_mut) else {
        return;
    };
    for (id, say_val) in private_says {
        let entry = objs.entry(id.clone()).or_insert_with(Value::object);
        if entry.is_null() {
            continue;
        }
        // Do not clobber a public `say` emitted on this tick when clearing a prior private `say`.
        if say_val.is_null()
            && entry
                .get("actionLog")
                .and_then(|l| l.get("say"))
                .is_some_and(|existing| !existing.is_null())
        {
            continue;
        }
        if !entry.get("actionLog").is_some_and(Value::is_object) {
            let _ = entry.insert("actionLog", Value::object());
        }
        if let Some(log) = entry.get_mut("actionLog") {
            let _ = log.insert("say", say_val.clone());
        }
    }
}

impl SubscriptionHub {
    /// Publishes a room diff frame with per-subscriber visual, flag, and private `say` isolation;
    /// limited subscriptions get `err@`, resumed ones a full `snapshot_for` frame.
    pub(crate) fn publish_room_with_overlays(
        &mut self,
        room: RoomName,
        base_frame: Option<&Value>,
        time: u32,
        overlay_for_client: impl Fn(&mut SentFrames, u64, UserId) -> UserRoomOverlay,
        snapshot_for: impl Fn(&mut SentFrames, u64, Option<UserId>) -> Option<Value>,
    ) {
        let Some(list) = self.room_subs.get_mut(&room) else {
            self.sent.forget_room(room);
            return;
        };
        list.retain_mut(|sub| {
            let msg = if sub.limited {
                json!([format!("err@{}", sub.channel), "subscribe limit reached"]).encode()
            } else if sub.resync {
                let Some(frame) = snapshot_for(&mut self.sent, sub.client_id, sub.user) else {
                    return true;
                };
                sub.resync = false;
                json!([&sub.channel, frame]).encode()
            } else {
                let overlay = sub
                    .user
                    .map_or_default(|uid| overlay_for_client(&mut self.sent, sub.client_id, uid));
                json!([&sub.channel, overlay_frame(base_frame, time, overlay)]).encode()
            };
            sub.tx.send(msg)
        });
        if list.is_empty() {
            self.room_subs.remove(&room);
            self.sent.forget_room(room);
        }
    }
}

impl SubscriptionHub {
    pub fn publish_console(
        &mut self,
        user: UserId,
        logs: &[String],
        results: &[String],
        errors: &[String],
    ) {
        if !self.console_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/console", format_user_id(user));
        let mut send = |payload| {
            let msg = json!([channel.as_str(), payload]).encode();
            broadcast_user_sub(&mut self.console_subs, user, &msg);
        };
        if !logs.is_empty() || !results.is_empty() {
            send(json!({ "messages": { "log": logs, "results": results }, "shard": "shard0" }));
        }
        // In a frame of its own: the client shows nothing else of one with an error.
        if !errors.is_empty() {
            send(json!({ "error": errors.join("\n"), "shard": "shard0" }));
        }
    }

    pub(crate) fn publish_cpu_of_all(&mut self, users: &BTreeMap<UserId, (Option<f64>, usize)>) {
        for (&user, &(cpu, memory)) in users {
            self.publish_cpu(user, cpu, memory);
        }
    }

    /// `cpu == None` reports official `cpu: 'error'` (CPU limit reached).
    pub fn publish_cpu(&mut self, user: UserId, cpu: Option<f64>, memory: usize) {
        if !self.cpu_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/cpu", format_user_id(user));
        let cpu_val = cpu.map_or_else(|| Value::from("error"), |c| Value::from(c.ceil() as u64));
        let msg = json!([channel, { "cpu": cpu_val, "memory": memory }]).encode();
        broadcast_user_sub(&mut self.cpu_subs, user, &msg);
    }

    pub fn subscribe_money(&mut self, client_id: u64, user: UserId, tx: ClientTx) {
        add_user_sub(&mut self.money_subs, client_id, user, tx);
    }

    pub fn unsubscribe_money(&mut self, client_id: u64, user: UserId) {
        remove_user_sub(&mut self.money_subs, client_id, user);
    }

    #[must_use]
    pub fn observed_resource_users(&self) -> Vec<UserId> {
        self.resource_subs.keys().copied().collect()
    }

    pub fn publish_resources(&mut self, user: UserId, resources: &Value) {
        let channel = format!("user:{}/resources", format_user_id(user));
        let msg = json!([channel, resources]).encode();
        broadcast_user_sub(&mut self.resource_subs, user, &msg);
    }

    pub fn publish_respondent_message(
        &mut self,
        user: UserId,
        respondent: UserId,
        payload: &Value,
    ) {
        let channel =
            format!("user:{}/message:{}", format_user_id(user), format_user_id(respondent));
        let msg = json!([channel, payload]).encode();
        broadcast_user_sub(&mut self.respondent_subs, (user, respondent), &msg);
    }

    pub fn publish_money(&mut self, user: UserId, credits: f64) {
        if !self.money_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/money", format_user_id(user));
        let msg = json!([channel, credits]).encode();
        broadcast_user_sub(&mut self.money_subs, user, &msg);
    }

    pub fn publish_code(&mut self, user: UserId, payload: &Value) {
        if !self.code_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/code", format_user_id(user));
        let msg = json!([channel, payload]).encode();
        broadcast_user_sub(&mut self.code_subs, user, &msg);
    }

    pub fn publish_active_branch(&mut self, user: UserId, branch: &str, active_name: &str) {
        if !self.branch_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/set-active-branch", format_user_id(user));
        let msg = json!([channel, { "activeName": active_name, "branch": branch }]).encode();
        broadcast_user_sub(&mut self.branch_subs, user, &msg);
    }

    pub fn publish_new_message(&mut self, user: UserId, payload: &Value) {
        if !self.message_subs.contains_key(&user) {
            return;
        }
        let channel = format!("user:{}/newMessage", format_user_id(user));
        let msg = json!([channel, payload]).encode();
        broadcast_user_sub(&mut self.message_subs, user, &msg);
    }

    pub fn unsubscribe_user_channels(&mut self, client_id: u64) {
        self.set_client_user(client_id, None);
        retain_non_empty_tuple(&mut self.map_visual_subs, client_id);
        self.sent.keep_map_visuals(|user| self.map_visual_subs.contains_key(user));
        retain_non_empty_pair(&mut self.console_subs, client_id);
        retain_non_empty_pair(&mut self.cpu_subs, client_id);
        retain_non_empty_pair(&mut self.code_subs, client_id);
        retain_non_empty_pair(&mut self.branch_subs, client_id);
        retain_non_empty_pair(&mut self.message_subs, client_id);
        retain_non_empty_pair(&mut self.money_subs, client_id);
        retain_non_empty_pair(&mut self.resource_subs, client_id);
        retain_non_empty_pair(&mut self.respondent_subs, client_id);
        self.memory_subs.retain(|_, list| {
            list.retain(|s| s.client_id != client_id);
            !list.is_empty()
        });
    }

    #[must_use]
    pub fn observed_memory_users(&self) -> Vec<UserId> {
        self.memory_subs.keys().copied().collect()
    }

    /// Official watch semantics: every tick, up to 50 paths per user receive `""+value`.
    pub fn publish_memory(&mut self, user: UserId, raw_memory: &[u8]) {
        let Some(list) = self.memory_subs.get_mut(&user) else {
            return;
        };
        let mut buf = raw_memory.to_vec();
        let Ok(root) = simd_json::to_owned_value(&mut buf) else {
            return;
        };
        let mut paths: Vec<String> = Vec::new();
        for sub in list.iter() {
            if !paths.contains(&sub.path) {
                paths.push(sub.path.clone());
            }
        }
        paths.truncate(MAX_MEMORY_WATCH_PATHS);
        list.retain(|sub| {
            if !paths.contains(&sub.path) {
                return true;
            }
            let text = lookup_memory_path(&root, &sub.path)
                .map_or_else(|()| "Incorrect memory path".to_owned(), js_display);
            sub.tx.send(json!([&sub.channel, text]).encode())
        });
        if list.is_empty() {
            self.memory_subs.remove(&user);
        }
    }
}

const MAX_MEMORY_WATCH_PATHS: usize = 50;

/// Official `Memory` path walk (`path.split('.')`): `Ok(None)` is JS `undefined`, `Err` is the
/// `TypeError` from reading a property of `undefined`/`null`.
pub(crate) fn lookup_memory_path<'a>(root: &'a Value, path: &str) -> Result<Option<&'a Value>, ()> {
    let mut cur = Some(root);
    for seg in path.split('.') {
        let v = cur.filter(|v| !v.is_null()).ok_or(())?;
        cur = match v.as_array() {
            Some(arr) => seg.parse::<usize>().ok().and_then(|i| arr.get(i)),
            None => v.get(seg),
        };
    }
    Ok(cur)
}

/// JS `""+value` for a parsed JSON value (`undefined` for a missing leaf).
#[must_use]
pub(crate) fn js_display(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(s)) => s.to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| if v.is_null() { String::new() } else { js_display(Some(v)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
        Some(other) => other.encode(),
    }
}

fn retain_non_empty_pair<K: Ord>(map: &mut BTreeMap<K, Vec<(u64, ClientTx)>>, client_id: u64) {
    map.retain(|_, list| {
        list.retain(|(id, _)| *id != client_id);
        !list.is_empty()
    });
}

fn retain_non_empty_tuple<K: Ord>(
    map: &mut BTreeMap<K, Vec<(u64, String, ClientTx)>>,
    client_id: u64,
) {
    map.retain(|_, list| {
        list.retain(|(id, ..)| *id != client_id);
        !list.is_empty()
    });
}

fn add_user_sub<K: Ord>(
    map: &mut BTreeMap<K, Vec<(u64, ClientTx)>>,
    client_id: u64,
    user: K,
    tx: ClientTx,
) {
    let list = map.entry(user).or_default();
    if !list.iter().any(|(id, _)| *id == client_id) {
        list.push((client_id, tx));
    }
}

fn add_channel_sub<K: Ord>(
    map: &mut BTreeMap<K, Vec<(u64, String, ClientTx)>>,
    client_id: u64,
    key: K,
    channel: String,
    tx: ClientTx,
) {
    let list = map.entry(key).or_default();
    if !list.iter().any(|(id, ch, _)| *id == client_id && *ch == channel) {
        list.push((client_id, channel, tx));
    }
}

fn retain_subs<K: Ord, S>(map: &mut BTreeMap<K, Vec<S>>, key: K, keep: impl FnMut(&mut S) -> bool) {
    if let Some(list) = map.get_mut(&key) {
        list.retain_mut(keep);
        if list.is_empty() {
            map.remove(&key);
        }
    }
}

fn remove_user_sub<K: Ord>(map: &mut BTreeMap<K, Vec<(u64, ClientTx)>>, client_id: u64, user: K) {
    retain_subs(map, user, |(id, _)| *id != client_id);
}

fn broadcast_user_sub<K: Ord>(map: &mut BTreeMap<K, Vec<(u64, ClientTx)>>, user: K, msg: &str) {
    retain_subs(map, user, |(_, tx)| tx.send(msg.to_owned()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_of_the_map_is_repeated_at_first_and_then_seldom() {
        let mut hub = SubscriptionHub::default();
        let (tx, mut rx) = client_channel();
        let room: RoomName = "W1N1".parse().unwrap();
        let start = Instant::now();
        hub.subscribe_map2(1, room, "map".to_owned(), tx, start);
        let mut sent_at = |ms: u64, x: u8| {
            let frame = RoomMap2::from([("c".to_owned(), vec![(x, 1)])]);
            hub.publish_map2(room, &frame, start + Duration::from_millis(ms));
            rx.try_recv()
        };
        assert_eq!(sent_at(0, 1).as_deref(), Some(r#"["map",{"c":[[1,1]]}]"#));
        let sent = [(200, 1), (1900, 1), (2100, 1), (2200, 2), (2400, 2), (7100, 2), (7300, 2)]
            .map(|(ms, x)| sent_at(ms, x).is_some());
        assert_eq!(sent, [true, true, false, true, false, false, true]);
    }

    #[test]
    fn who_signs_out_is_sent_everything_anew() {
        let mut hub = SubscriptionHub::default();
        let (user, room) = (UserId(10), "W1N1".parse().unwrap());
        let (tx, _rx) = client_channel();
        hub.subscribe_map_visual(1, user, String::new(), tx.clone());
        hub.subscribe_map_visual(2, user, String::new(), tx);
        hub.sent.map_visual_update(user, "a");
        hub.sent.room_visual_update(1, room, "a".into());
        hub.unsubscribe_user_channels(1);
        assert_eq!(hub.sent.room_visual_update(1, room, String::new()), None);
        assert!(hub.sent.map_visual_update(user, ""), "the other client still sees it");
        hub.sent.map_visual_update(user, "a");
        hub.unsubscribe_user_channels(2);
        assert!(!hub.sent.map_visual_update(user, ""));
    }
}
