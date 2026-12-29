use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, VecDeque},
    pin::pin,
    rc::Rc,
    time::{Duration, Instant, UNIX_EPOCH},
};

use axum::http::{HeaderMap, StatusCode};
use compio_ws::{connect_async, tungstenite::Message};
use cyper::Client;
use futures_util::{
    Stream, StreamExt,
    future::{Either, select},
};
use overtick_wire::{
    ChannelId,
    frame::{decode_room_status, decode_tick_frame_cached},
    record::{KEYFRAME_EXPRESSION, decode_record_packet},
};
use serde_json::Value;

use crate::{
    BlackboxError,
    reassemble::Reassembler,
    schema::ConsoleRow,
    store::{Pushed, Store, now_ms},
};

const KEYFRAME_TRIGGER_COOLDOWN: Duration = Duration::from_secs(300);
const WS_READ_TIMEOUT: Duration = Duration::from_secs(30);
const ROOM_RESUB_AFTER: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
const RETRY_PAUSE: Duration = Duration::from_secs(60);
/// The official limits count by the hour, so a longer wait comes from a wrong clock.
const MAX_WINDOW_SECS: u64 = 3600;
/// Half of the 120 requests a minute that a token has for the whole official API.
const MIN_PAUSE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct CollectorConfig {
    pub api_url: String,
    pub shard: String,
    pub sink_room: String,
    pub token: String,
    pub trigger_keyframe_on_connect: bool,
}

#[derive(Debug)]
struct SessionState {
    last_trigger: Option<Instant>,
    /// Nothing can be read from the recording until one comes.
    needs_keyframe: bool,
    terrains: Rc<TerrainQueue>,
}

pub async fn run_collector(
    cfg: CollectorConfig,
    store: Store,
    stop: Rc<Cell<bool>>,
) -> Result<(), BlackboxError> {
    let client = Client::new()?;
    let mut backoff = Duration::from_secs(2);
    let mut session =
        SessionState { last_trigger: None, needs_keyframe: true, terrains: Rc::default() };

    while !stop.get() {
        let started = Instant::now();
        let res = run_once(&client, &cfg, &store, &mut session, &stop).await;
        if started.elapsed() >= WS_READ_TIMEOUT {
            backoff = Duration::from_secs(2);
        }
        match res {
            Ok(()) => {
                if !stop.get() {
                    eprintln!(
                        "blackbox: ws closed cleanly; reconnecting in {}s",
                        backoff.as_secs()
                    );
                    sleep_or_stop(backoff, &stop).await;
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
            Err(e) => {
                eprintln!(
                    "blackbox: ws session ended ({e}); reconnecting in {}s",
                    backoff.as_secs()
                );
                sleep_or_stop(backoff, &stop).await;
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
    store.flush_all().await
}

async fn run_once(
    client: &Client,
    cfg: &CollectorConfig,
    store: &Store,
    session: &mut SessionState,
    stop: &Rc<Cell<bool>>,
) -> Result<(), BlackboxError> {
    let ws_url = build_ws_url(&cfg.api_url);
    let connect = async {
        let user_id = fetch_user_id(client, cfg).await?;
        let (ws, _) = connect_async(&ws_url).await.map_err(|e| BlackboxError::Ws(e.to_string()))?;
        Ok::<_, BlackboxError>((user_id, ws))
    };
    let (user_id, mut ws) = compio::time::timeout(WS_READ_TIMEOUT, connect)
        .await
        .map_err(|_| BlackboxError::Ws("connect timeout".into()))??;

    ws.send(Message::Text(format!("auth {}", cfg.token).into()))
        .await
        .map_err(|e| BlackboxError::Ws(e.to_string()))?;
    wait_for_auth(&mut ws, stop).await?;

    let room_ch = format!("room:{}/{}", cfg.shard, cfg.sink_room);
    let console_ch = format!("user:{user_id}/console");
    ws.send(Message::Text(format!("subscribe {room_ch}").into()))
        .await
        .map_err(|e| BlackboxError::Ws(e.to_string()))?;
    ws.send(Message::Text(format!("subscribe {console_ch}").into()))
        .await
        .map_err(|e| BlackboxError::Ws(e.to_string()))?;

    eprintln!("blackbox: connected to {ws_url} ({room_ch})");
    session.needs_keyframe = true;
    maybe_trigger_keyframe(client, cfg, session).await;

    let mut reassembler = Reassembler::new();
    let mut last_visual = Instant::now();
    let mut last_resub = Instant::now();
    while !stop.get() {
        let Some(msg) = next_ws_msg(&mut ws, stop).await? else {
            break;
        };
        if let Message::Ping(payload) = msg {
            let _ = ws.send(Message::Pong(payload)).await;
            continue;
        }
        if handle_ws_msg(msg, client, cfg, store, &mut reassembler, session).await? {
            last_visual = Instant::now();
        } else if last_visual.elapsed() >= ROOM_RESUB_AFTER
            && last_resub.elapsed() >= ROOM_RESUB_AFTER
        {
            last_resub = Instant::now();
            eprintln!(
                "blackbox: no room visual for {}s; re-subscribing {room_ch}",
                last_visual.elapsed().as_secs()
            );
            ws.send(Message::Text(format!("unsubscribe {room_ch}").into()))
                .await
                .map_err(|e| BlackboxError::Ws(e.to_string()))?;
            ws.send(Message::Text(format!("subscribe {room_ch}").into()))
                .await
                .map_err(|e| BlackboxError::Ws(e.to_string()))?;
        }
    }
    Ok(())
}

async fn next_ws_msg(
    ws: &mut (impl Stream<Item = Result<Message, compio_ws::tungstenite::Error>> + Unpin),
    stop: &Rc<Cell<bool>>,
) -> Result<Option<Message>, BlackboxError> {
    let mut next = pin!(ws.next());
    let deadline = Instant::now() + WS_READ_TIMEOUT;
    while !stop.get() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(BlackboxError::Ws("read timeout".into()));
        }
        let timer = pin!(compio::time::sleep(remaining.min(Duration::from_secs(1))));
        match select(next.as_mut(), timer).await {
            Either::Left((Some(Ok(msg)), _)) => return Ok(Some(msg)),
            Either::Left((Some(Err(e)), _)) => return Err(BlackboxError::Ws(e.to_string())),
            Either::Left((None, _)) => return Ok(None),
            Either::Right(((), _)) => {}
        }
    }
    Ok(None)
}

async fn handle_ws_msg(
    msg: Message,
    client: &Client,
    cfg: &CollectorConfig,
    store: &Store,
    reassembler: &mut Reassembler,
    session: &mut SessionState,
) -> Result<bool, BlackboxError> {
    let Message::Text(text) = msg else {
        return Ok(false);
    };
    let Ok(Value::Array(pair)) = serde_json::from_str::<Value>(&text) else {
        return Ok(false);
    };
    if pair.len() < 2 {
        return Ok(false);
    }
    let channel = pair[0].as_str().unwrap_or("");
    let data = &pair[1];
    if channel.starts_with("room:") {
        return handle_room_event(data, client, cfg, store, reassembler, session).await;
    }
    if channel.ends_with("/console") {
        handle_console_event(data, &cfg.shard, store).await?;
    }
    Ok(false)
}

async fn handle_room_event(
    data: &Value,
    client: &Client,
    cfg: &CollectorConfig,
    store: &Store,
    reassembler: &mut Reassembler,
    session: &mut SessionState,
) -> Result<bool, BlackboxError> {
    let Some(visual) = data.get("visual").and_then(Value::as_str) else {
        return Ok(false);
    };
    if visual.is_empty() {
        return Ok(false);
    }
    let rows = match reassembler.feed_visual_text(visual, now_ms()) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("blackbox: skipping malformed visual frame: {e}");
            return Ok(true);
        }
    };
    for row in rows {
        let is_keyframe = row.meta.is_keyframe;
        let rooms = if is_keyframe { extract_packet_rooms(&row.packet) } else { Vec::new() };
        match store.push_tick(row).await? {
            Pushed::Repeat => continue,
            Pushed::Next => session.needs_keyframe &= !is_keyframe,
            Pushed::AfterGap => session.needs_keyframe = !is_keyframe,
        }
        maybe_trigger_keyframe(client, cfg, session).await;
        cache_missing_terrains(client, cfg, store, rooms, &session.terrains).await;
    }
    Ok(true)
}

async fn handle_console_event(
    data: &Value,
    default_shard: &str,
    store: &Store,
) -> Result<(), BlackboxError> {
    let shard = data.get("shard").and_then(Value::as_str).unwrap_or(default_shard);
    let ts = now_ms();
    if let Some(err) = data.get("error").and_then(Value::as_str) {
        store
            .push_console(ConsoleRow {
                ts_ms: ts,
                shard: shard.to_owned(),
                kind: "error".into(),
                message: err.to_owned(),
            })
            .await?;
    }
    let Some(msgs) = data.get("messages") else {
        return Ok(());
    };
    push_console_list(msgs.get("log"), "log", shard, ts, store).await?;
    push_console_list(msgs.get("results"), "result", shard, ts, store).await?;
    Ok(())
}

async fn push_console_list(
    list: Option<&Value>,
    kind: &str,
    shard: &str,
    ts_ms: i64,
    store: &Store,
) -> Result<(), BlackboxError> {
    let Some(arr) = list.and_then(Value::as_array) else {
        return Ok(());
    };
    for item in arr {
        if let Some(msg) = item.as_str() {
            store
                .push_console(ConsoleRow {
                    ts_ms,
                    shard: shard.to_owned(),
                    kind: kind.to_owned(),
                    message: msg.to_owned(),
                })
                .await?;
        }
    }
    Ok(())
}

/// The rooms whose terrain is still to be fetched, by one task at a time.
#[derive(Debug, Default)]
struct TerrainQueue {
    rooms: RefCell<VecDeque<String>>,
    /// Rooms the server has no terrain of.
    absent: RefCell<BTreeSet<String>>,
    is_running: Cell<bool>,
}

async fn cache_missing_terrains(
    client: &Client,
    cfg: &CollectorConfig,
    store: &Store,
    rooms: Vec<String>,
    queue: &Rc<TerrainQueue>,
) {
    let mut seen = queue.absent.borrow().clone();
    let mut next = VecDeque::new();
    let waiting = queue.rooms.take();
    // At an hour per 360 rooms on the official server, those of the newest frame go first.
    for name in rooms.into_iter().chain(waiting) {
        if seen.insert(name.clone()) && !store.has_terrain(&name).await {
            next.push_back(name);
        }
    }
    let has_work = !next.is_empty();
    queue.rooms.replace(next);
    if !has_work || queue.is_running.replace(true) {
        return;
    }
    let (client, cfg, store, queue) = (client.clone(), cfg.clone(), store.clone(), queue.clone());
    compio::runtime::spawn(async move {
        fetch_terrains(&client, &cfg, &store, &queue).await;
        queue.is_running.set(false);
    })
    .detach();
}

async fn fetch_terrains(
    client: &Client,
    cfg: &CollectorConfig,
    store: &Store,
    queue: &TerrainQueue,
) {
    loop {
        let Some(name) = queue.rooms.borrow_mut().pop_front() else {
            return;
        };
        // The one being fetched when a keyframe came is queued again.
        if queue.absent.borrow().contains(&name) || store.has_terrain(&name).await {
            continue;
        }
        let pause = match fetch_terrain(client, cfg, &name).await {
            Ok(Answer::Terrain(terrain, pause)) => {
                if let Some(encoded) = terrain {
                    let _ = store.save_terrain(&name, &encoded).await;
                } else {
                    queue.absent.borrow_mut().insert(name);
                }
                pause
            }
            Ok(Answer::Refused(pause)) => {
                let mut rooms = queue.rooms.borrow_mut();
                rooms.push_front(name);
                eprintln!(
                    "blackbox: over the API's rate limit; the terrain of {} rooms waits {}s",
                    rooms.len(),
                    pause.as_secs()
                );
                pause
            }
            // The next keyframe asks for the room again.
            Err(_) => RETRY_PAUSE,
        };
        compio::time::sleep(pause).await;
    }
}

#[derive(Debug)]
enum Answer {
    /// `None` for a room that has none, and how long to wait before the next request.
    Terrain(Option<String>, Duration),
    Refused(Duration),
}

/// How long the limit's window still runs, and the requests left in it. A server without limits
/// names neither.
fn rate_limit(headers: &HeaderMap, local_secs: u64) -> Option<(Duration, u32)> {
    let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    let number = |name: &str| text(name)?.parse::<u64>().ok();
    // The reset is told by the server's clock, which the local one may be ahead of.
    let date = text("date").and_then(|d| httpdate::parse_http_date(d).ok());
    let server_secs = date.and_then(|d| Some(d.duration_since(UNIX_EPOCH).ok()?.as_secs()));
    let now_secs = server_secs.unwrap_or(local_secs);
    let window = number("x-ratelimit-reset")?.saturating_sub(now_secs).min(MAX_WINDOW_SECS);
    let left = number("x-ratelimit-remaining").unwrap_or(0);
    // The second in which the window ends still belongs to it.
    Some((Duration::from_secs(window + 1), u32::try_from(left).unwrap_or(u32::MAX)))
}

/// The rooms in sight, then the others the record names.
fn extract_packet_rooms(raw_packet: &[u8]) -> Vec<String> {
    let mut rooms = Vec::new();
    let Ok(pkt) = decode_record_packet(raw_packet) else {
        return rooms;
    };
    let mut pool = Vec::new();
    if let Ok((frame, _)) = decode_tick_frame_cached(&pkt.tick_frame, &mut pool, None) {
        rooms.extend(frame.rooms.keys().map(ToString::to_string));
    }
    for (ch, bytes) in &pkt.channels {
        if *ch == ChannelId::RoomStatus
            && let Ok(statuses) = decode_room_status(bytes)
        {
            rooms.extend(statuses.keys().map(ToString::to_string));
        }
    }
    rooms
}

async fn wait_for_auth(
    ws: &mut (impl Stream<Item = Result<Message, compio_ws::tungstenite::Error>> + Unpin),
    stop: &Rc<Cell<bool>>,
) -> Result<(), BlackboxError> {
    while let Some(msg) = next_ws_msg(ws, stop).await? {
        if let Message::Text(text) = msg {
            if text.starts_with("auth ok") {
                return Ok(());
            }
            if text.starts_with("auth failed") {
                return Err(BlackboxError::Msg("Screeps WS auth failed".into()));
            }
        }
    }
    Err(BlackboxError::Msg("Screeps WS closed before auth".into()))
}

async fn fetch_user_id(client: &Client, cfg: &CollectorConfig) -> Result<String, BlackboxError> {
    let url = format!("{}/api/auth/me", cfg.api_url.trim_end_matches('/'));
    let resp = client.get(&url)?.header("X-Token", &cfg.token)?.send().await?;
    let v: Value = resp.json().await?;
    v.get("_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| BlackboxError::Msg(format!("missing _id from /api/auth/me: {v}")))
}

async fn fetch_terrain(
    client: &Client,
    cfg: &CollectorConfig,
    room: &str,
) -> Result<Answer, BlackboxError> {
    compio::time::timeout(REQUEST_TIMEOUT, ask_terrain(client, cfg, room))
        .await
        .map_err(|_| BlackboxError::Msg(format!("terrain of {room}: no answer")))?
}

async fn ask_terrain(
    client: &Client,
    cfg: &CollectorConfig,
    room: &str,
) -> Result<Answer, BlackboxError> {
    let base = cfg.api_url.trim_end_matches('/');
    let url = format!("{base}/api/game/room-terrain?room={room}&encoded=1&shard={}", cfg.shard);
    let resp = client.get(&url)?.header("X-Token", &cfg.token)?.send().await?;
    let limit = rate_limit(resp.headers(), now_ms().cast_unsigned() / 1000);
    if resp.status() == StatusCode::TOO_MANY_REQUESTS {
        return Ok(Answer::Refused(limit.map_or(RETRY_PAUSE, |(window, _)| window)));
    }
    if !resp.status().is_success() {
        return Err(BlackboxError::Msg(format!("terrain of {room}: {}", resp.status())));
    }
    let v: Value = resp.json().await?;
    let terrain = v
        .get("terrain")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|x| x.get("terrain"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    // Spread over the window, so that other tools on the token find requests left at any time.
    let pause =
        limit.map_or(Duration::ZERO, |(window, left)| (window / left.max(1)).max(MIN_PAUSE));
    Ok(Answer::Terrain(terrain, pause))
}

async fn maybe_trigger_keyframe(
    client: &Client,
    cfg: &CollectorConfig,
    session: &mut SessionState,
) {
    let is_cooling = session.last_trigger.is_some_and(|t| t.elapsed() < KEYFRAME_TRIGGER_COOLDOWN);
    if !cfg.trigger_keyframe_on_connect || !session.needs_keyframe || is_cooling {
        return;
    }
    session.last_trigger = Some(Instant::now());
    let base = cfg.api_url.trim_end_matches('/');
    let url = format!("{base}/api/user/console");
    let body = serde_json::json!({
        "expression": KEYFRAME_EXPRESSION,
        "shard": cfg.shard,
    });
    if let Ok(req) = client.post(&url)
        && let Ok(req) = req.header("X-Token", &cfg.token)
        && let Ok(req) = req.json(&body)
    {
        // No message is read until this ends.
        let _ = compio::time::timeout(REQUEST_TIMEOUT, req.send()).await;
    }
}

fn build_ws_url(api_url: &str) -> String {
    let trimmed = api_url.trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_owned()
    };
    format!("{ws_base}/socket/websocket")
}

async fn sleep_or_stop(dur: Duration, stop: &Rc<Cell<bool>>) {
    let step = Duration::from_millis(250);
    let mut left = dur;
    while !stop.get() && !left.is_zero() {
        let d = left.min(step);
        compio::time::sleep(d).await;
        left = left.saturating_sub(d);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    use axum::{Router, extract::Query, response::IntoResponse, routing::get};
    use overtick_types::{RoomName, RoomStatusInfo, RoomStatusKind};
    use overtick_wire::{
        ChannelId,
        codec::Writer,
        frame::encode_room_status,
        record::{RECORD_FLAG_KEYFRAME, RecordPacket, encode_record_packet},
    };

    use super::*;
    use crate::store::StoreConfig;

    #[test]
    fn a_rate_limit_is_read_from_the_headers() {
        let limit = |headers: &[(&'static str, &'static str)]| {
            let mut named = HeaderMap::new();
            for &(name, value) in headers {
                named.insert(name, value.parse().unwrap());
            }
            rate_limit(&named, 1_000_000)
        };
        let whole = [("x-ratelimit-remaining", "359"), ("x-ratelimit-reset", "1003599")];
        assert_eq!(limit(&whole), Some((Duration::from_secs(3600), 359)));
        assert_eq!(limit(&[("x-ratelimit-reset", "5")]), Some((Duration::from_secs(1), 0)));
        assert_eq!(limit(&[("x-ratelimit-reset", "9000000")]).unwrap().0.as_secs(), 3601);
        assert_eq!(limit(&[]), None);
        let date = ("date", "Thu, 01 Jan 1970 00:10:00 GMT");
        let by_server_clock = limit(&[date, ("x-ratelimit-reset", "660")]).unwrap();
        assert_eq!(by_server_clock.0, Duration::from_secs(61));
    }

    type Asked = Arc<Mutex<Vec<(String, Instant)>>>;

    /// Refuses the second request for two seconds by a clock far behind ours, and has no terrain of
    /// E9N9.
    async fn serve_terrain(asked: Asked) -> String {
        let listener = compio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answer = move |Query(q): Query<BTreeMap<String, String>>| {
            let mut asked = asked.lock().unwrap();
            asked.push((q["room"].clone(), Instant::now()));
            let status =
                if asked.len() == 2 { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::OK };
            let body = match q["room"].as_str() {
                "E9N9" => r#"{"ok":1,"terrain":[]}"#,
                _ => r#"{"ok":1,"terrain":[{"terrain":"0"}]}"#,
            };
            let limit = [
                ("date", "Thu, 01 Jan 1970 00:10:00 GMT"),
                ("x-ratelimit-reset", "601"),
                ("x-ratelimit-remaining", "1000"),
            ];
            std::future::ready((status, limit, body).into_response())
        };
        let app = Router::new().route("/api/game/room-terrain", get(answer));
        compio::runtime::spawn(async move { cyper_axum::serve(listener, app).await }).detach();
        url
    }

    fn config(api_url: String) -> CollectorConfig {
        CollectorConfig {
            api_url,
            shard: "shard0".into(),
            sink_room: "E1N1".into(),
            token: "t".into(),
            trigger_keyframe_on_connect: true,
        }
    }

    #[compio::test]
    async fn a_server_that_never_answers_is_given_up_on() {
        let silent = compio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = config(format!("http://{}", silent.local_addr().unwrap()));
        let client = Client::new().unwrap();
        let mut session =
            SessionState { last_trigger: None, needs_keyframe: true, terrains: Rc::default() };
        let asks = async {
            maybe_trigger_keyframe(&client, &cfg, &mut session).await;
            assert!(fetch_terrain(&client, &cfg, "E1N1").await.is_err());
        };
        compio::time::timeout(Duration::from_secs(20), asks).await.unwrap();
        assert!(session.last_trigger.is_some());
    }

    #[compio::test]
    async fn terrain_is_fetched_once_paced_and_after_a_refusal_waits() {
        let asked = Asked::default();
        let cfg = config(serve_terrain(asked.clone()).await);
        let dir = std::env::temp_dir().join(format!("otbb-terrain-{}", now_ms()));
        let (shard, client) = (cfg.shard.clone(), Client::new().unwrap());
        let limits = StoreConfig { dir, shard, flush_ticks: 9, max_days: 0, max_bytes: 0 };
        let store = Store::open(limits.clone()).await.unwrap();
        let queue = Rc::<TerrainQueue>::default();
        let want = async |rooms: &[&str]| {
            let rooms = rooms.iter().map(ToString::to_string).collect();
            cache_missing_terrains(&client, &cfg, &store, rooms, &queue).await;
        };

        want(&["E5N5", "E9N9"]).await;
        let refused = async {
            while asked.lock().unwrap().len() < 2 || queue.rooms.borrow().is_empty() {
                compio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        compio::time::timeout(Duration::from_secs(20), refused).await.unwrap();
        // Another keyframe during the pause, with a room that came into sight.
        want(&["E2N2", "E5N5", "E9N9"]).await;
        while queue.is_running.get() {
            compio::time::sleep(Duration::from_millis(10)).await;
        }
        want(&["E2N2", "E5N5", "E9N9"]).await;
        assert!(!queue.is_running.get());
        // Queued again while it was asked for.
        queue.rooms.borrow_mut().push_back("E9N9".into());
        fetch_terrains(&client, &cfg, &store, &queue).await;

        let asked = asked.lock().unwrap();
        let rooms: Vec<_> = asked.iter().map(|(room, _)| room.as_str()).collect();
        assert_eq!(rooms, ["E5N5", "E9N9", "E2N2", "E9N9"]);
        let waits: Vec<_> = asked.windows(2).map(|w| (w[1].1 - w[0].1).as_secs()).collect();
        assert_eq!(waits, [1, 2, 1]);
        std::fs::remove_dir_all(limits.dir).unwrap();
    }

    #[test]
    fn extract_packet_rooms_includes_room_status_channel() {
        let mut status_bytes = Vec::new();
        let mut statuses = std::collections::BTreeMap::new();
        let r1: RoomName = "E14N14".parse().unwrap();
        let r2: RoomName = "E12N25".parse().unwrap();
        statuses.insert(r1, RoomStatusInfo { status: RoomStatusKind::Normal, end_time: None });
        statuses.insert(r2, RoomStatusInfo { status: RoomStatusKind::Closed, end_time: None });
        encode_room_status(&mut Writer::new(&mut status_bytes), &statuses);
        let pkt = RecordPacket {
            tick: 100,
            flags: RECORD_FLAG_KEYFRAME,
            tick_frame: Vec::new(),
            channels: vec![(ChannelId::RoomStatus, status_bytes)],
            host_exts: Vec::new(),
            extra_segments: Vec::new(),
            out_hash: 0,
            mem_hash: 0,
            refusals: Vec::new(),
            obs_json: String::new(),
        };
        let mut raw = Vec::new();
        encode_record_packet(&pkt, &mut raw);
        let rooms = extract_packet_rooms(&raw);
        assert_eq!(rooms, ["E12N25", "E14N14"]);
    }
}
