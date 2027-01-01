//! Connections that do nothing for long are closed, and what clients do not read is limited.
//! That needs HTTP/1: over one connection of HTTP/2 a client can ask for any number of answers, and
//! keep it alive without taking one.

use std::{
    cell::{Cell, RefCell},
    convert::Infallible,
    io,
    net::SocketAddr,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, Bytes, HttpBody as _, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use compio::{
    BufResult,
    buf::{IoBuf, IoBufMut},
    io::{AsyncRead, AsyncWrite, util::Splittable},
    net::{TcpListener, TcpStream},
    runtime::JoinHandle,
};
use futures_util::{StreamExt as _, stream};

/// How long a client may take to read something of what waits for it.
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    sending: Duration,
    idle: Duration,
    /// How long a request may take to arrive, with a second more for each `slowest` bytes of it, and
    /// how many bytes all that arrive may hold.
    receiving: Duration,
    slowest: usize,
    unread: usize,
    /// With more bytes than this waiting for clients, requests are refused. From half of it on, who
    /// has taken nothing for the longest is cut off.
    unsent: usize,
    /// One more closes one that is idle. Each takes up to 180 KB.
    connections: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sending: SEND_TIMEOUT,
            // Longer than proxies keep a connection for the next request: Caddy does for 2 minutes.
            idle: Duration::from_secs(150),
            receiving: Duration::from_secs(120),
            slowest: 8 << 10,
            unread: 128 << 20,
            unsent: 128 << 20,
            connections: 1024.min(max_files() / 2),
        }
    }
}

fn max_files() -> usize {
    #[cfg(unix)]
    let max = rustix::process::getrlimit(rustix::process::Resource::Nofile).current;
    #[cfg(not(unix))]
    let max: Option<u64> = None;
    max.map_or(usize::MAX, |max| max as usize)
}

/// Bytes that wait for clients, of all connections.
type Unsent = Arc<AtomicUsize>;

/// One byte now and then would keep the connection, and all that came before it, for ever.
async fn limit_unread(
    State((unread, limits)): State<(Arc<AtomicUsize>, Limits)>,
    req: Request,
    next: Next,
) -> Response {
    if req.body().is_end_stream() {
        return next.run(req).await;
    }
    let (since, mut arrived) = (Instant::now(), 0);
    let req = req.map(|body| {
        Body::from_stream(body.into_data_stream().map(move |chunk| {
            let chunk = chunk.map_err(io::Error::other)?;
            arrived += chunk.len();
            let time = limits.receiving + Duration::from_secs((arrived / limits.slowest) as u64);
            // What a chunk of one byte takes until the request is complete.
            let size = chunk.len().max(256);
            let held = unread.fetch_add(size, Ordering::Relaxed) + size;
            let chunk = Bytes::from_owner(Waiting(chunk, size, Arc::clone(&unread)));
            if held > limits.unread || since.elapsed() > time {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            Ok(chunk)
        }))
    });
    next.run(req).await
}

/// Counted with this size.
struct Waiting(Bytes, usize, Arc<AtomicUsize>);

impl AsRef<[u8]> for Waiting {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.2.fetch_sub(self.1, Ordering::Relaxed);
    }
}

fn busy() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "the server is busy, try again").into_response()
}

async fn limit_unsent(
    State((unsent, max)): State<(Unsent, usize)>,
    req: Request,
    next: Next,
) -> Response {
    /// compio copies what it gets to a buffer that it keeps as long as the connection.
    const CHUNK: usize = 32 << 10;
    if unsent.load(Ordering::Relaxed) > max {
        return busy();
    }
    let is_read = req.method().is_safe();
    let response = next.run(req).await;
    if response.body().size_hint().exact().is_none_or(|len| len <= CHUNK as u64) {
        return response;
    }
    // Others may have got theirs while this one waited for its turn.
    if is_read && unsent.load(Ordering::Relaxed) > max {
        return busy();
    }
    let (mut parts, body) = response.into_parts();
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    parts.headers.insert(header::CONTENT_LENGTH, body.len().into());
    let size = body.len();
    unsent.fetch_add(size, Ordering::Relaxed);
    let mut rest = Bytes::from_owner(Waiting(body, size, unsent));
    let chunks = std::iter::from_fn(move || {
        (!rest.is_empty()).then(|| Ok::<_, Infallible>(rest.split_to(CHUNK.min(rest.len()))))
    });
    Response::from_parts(parts, Body::from_stream(stream::iter(chunks)))
}

type Connections = Rc<RefCell<Vec<Weak<Connection>>>>;

/// Puts both under `limits`.
pub(crate) fn guard(listener: TcpListener, app: Router, limits: Limits) -> (Listener, Router) {
    let unsent = Unsent::default();
    let limiting = from_fn_with_state((Arc::clone(&unsent), limits.unsent), limit_unsent);
    let connections = Connections::default();
    let closing = compio::runtime::spawn(close_stuck(Rc::clone(&connections), unsent, limits));
    (
        Listener { inner: listener, max: limits.connections, connections, _closing: closing },
        app.layer(limiting).layer(from_fn_with_state((Arc::default(), limits), limit_unread)),
    )
}

pub(crate) struct Listener {
    inner: TcpListener,
    max: usize,
    connections: Connections,
    _closing: JoinHandle<()>,
}

async fn close_stuck(connections: Connections, unsent: Unsent, limits: Limits) {
    let pause = limits.sending / 120;
    loop {
        compio::time::sleep(pause).await;
        let mut connections = connections.borrow_mut();
        connections.retain(|c| c.upgrade().is_some_and(|c| !c.close_if_stuck(limits)));
        let unsent = unsent.load(Ordering::Relaxed);
        if unsent > limits.unsent / 2 {
            // On a slow line one write takes a second or so.
            let patience = if unsent > limits.unsent { pause } else { limits.sending / 10 };
            let waits = |c: &Connection| c.is_sending.get() && c.moved.get().elapsed() > patience;
            let waiting = connections.iter().filter_map(Weak::upgrade).filter(|c| waits(c)).count();
            // A single one may have a large answer and a slow line.
            for _ in 0..waiting.div_ceil(8).min(waiting.saturating_sub(1)) {
                close_first(&mut connections, waits, |c| c.moved.get());
            }
        }
    }
}

/// It no longer counts from now on, though its task needs a moment to end.
fn close_first<K: Ord>(
    connections: &mut Vec<Weak<Connection>>,
    may_go: impl Fn(&Connection) -> bool,
    order: impl Fn(&Connection) -> K,
) {
    let open = connections.iter().enumerate().filter_map(|(i, c)| Some((i, c.upgrade()?)));
    if let Some((i, first)) = open.filter(|(_, c)| may_go(c)).min_by_key(|(_, c)| order(c)) {
        first.close();
        connections.swap_remove(i);
    }
}

impl cyper_axum::Listener for Listener {
    type Addr = SocketAddr;
    type Io = Stream;

    async fn accept(&mut self) -> (Stream, SocketAddr) {
        let (stream, addr) = cyper_axum::Listener::accept(&mut self.inner).await;
        // Linux would let it grow to megabytes, and a client on a slow line take longer than
        // `SEND_TIMEOUT` until there is room again.
        let _ = socket2::SockRef::from(&stream).set_send_buffer_size(256 << 10);
        let connection = Rc::new(Connection {
            stream,
            moved: Cell::new(Instant::now()),
            is_sending: Cell::new(false),
            first_bytes: Cell::new(0),
            since: Instant::now(),
            served: Cell::new(Served::Nothing),
        });
        let mut connections = self.connections.borrow_mut();
        connections.retain(|c| c.strong_count() > 0);
        if connections.len() >= self.max {
            close_first(&mut connections, |_| true, |c| (c.rank(), c.moved.get()));
        }
        connections.push(Rc::downgrade(&connection));
        drop(connections);
        (Stream(connection), addr)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

/// Who is cut off first, in this order, when there are too many.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Served {
    Nothing,
    /// Pings keep it open, and anyone can have it.
    AnonymousSocket,
    /// Nothing yet, but it is new.
    Young,
    Answer,
    Player,
}

const HTTP2_START: &[u8] = b"PRI ";

struct Connection {
    stream: TcpStream,
    /// When anything was last read or written.
    moved: Cell<Instant>,
    is_sending: Cell<bool>,
    /// How many of them are those of HTTP/2, or `usize::MAX` once one is not.
    first_bytes: Cell<usize>,
    since: Instant,
    served: Cell<Served>,
}

impl Connection {
    fn rank(&self) -> Served {
        match self.served.get() {
            Served::Nothing if self.since.elapsed() < Duration::from_secs(2) => Served::Young,
            served => served,
        }
    }

    fn note_answer(&self, sent: &[u8]) {
        let served = match self.served.get() {
            Served::Nothing | Served::Answer if sent.starts_with(b"HTTP/1.1 101") => {
                Served::AnonymousSocket
            }
            // `http::handle_command` says so to who has signed in, and to no one else.
            Served::AnonymousSocket if sent.windows(8).any(|w| w == b"auth ok ") => Served::Player,
            Served::AnonymousSocket => Served::AnonymousSocket,
            Served::Player => Served::Player,
            _ => Served::Answer,
        };
        self.served.set(served);
    }

    fn close_if_stuck(&self, limits: Limits) -> bool {
        let limit = if self.is_sending.get() { limits.sending } else { limits.idle };
        let is_stuck = self.moved.get().elapsed() > limit;
        if is_stuck {
            self.close();
        }
        is_stuck
    }

    fn starts_http2(&self, read: &[u8]) -> bool {
        let seen = self.first_bytes.get();
        // Nothing is left to compare after `usize::MAX`.
        let rest = HTTP2_START.get(seen..).unwrap_or_default();
        let is_same = rest.iter().zip(read).all(|(wanted, byte)| wanted == byte);
        let seen =
            if is_same { seen.saturating_add(rest.len().min(read.len())) } else { usize::MAX };
        self.first_bytes.set(seen);
        seen == HTTP2_START.len()
    }

    /// Not by dropping what runs on it: a write would take its buffer along.
    fn close(&self) {
        let _ = socket2::SockRef::from(&self.stream).shutdown(std::net::Shutdown::Both);
    }
}

pub(crate) struct Stream(Rc<Connection>);
pub(crate) struct Half(Rc<Connection>);

impl Splittable for Stream {
    type ReadHalf = Half;
    type WriteHalf = Half;

    fn split(self) -> (Half, Half) {
        (Half(Rc::clone(&self.0)), Half(self.0))
    }
}

impl AsyncRead for Half {
    async fn read<B: IoBufMut>(&mut self, buf: B) -> BufResult<usize, B> {
        let BufResult(read, buf) = (&self.0.stream).read(buf).await;
        self.0.moved.set(Instant::now());
        if self.0.starts_http2(buf.as_init()) {
            self.0.close();
            return BufResult(Err(io::ErrorKind::InvalidData.into()), buf);
        }
        BufResult(read, buf)
    }
}

impl AsyncWrite for Half {
    async fn write<T: IoBuf>(&mut self, buf: T) -> BufResult<usize, T> {
        self.0.moved.set(Instant::now());
        self.0.is_sending.set(true);
        self.0.note_answer(buf.as_init());
        let written = (&self.0.stream).write(buf).await;
        self.0.moved.set(Instant::now());
        self.0.is_sending.set(false);
        written
    }

    async fn flush(&mut self) -> io::Result<()> {
        (&self.0.stream).flush().await
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        (&self.0.stream).shutdown().await
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use axum::routing::get;

    use super::*;

    const ASK: &[u8] = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";

    fn first_line(stream: &mut std::net::TcpStream) -> String {
        let mut start = [0; 12];
        stream.read_exact(&mut start).unwrap();
        String::from_utf8_lossy(&start).into_owned()
    }

    async fn with_server(
        limits: Limits,
        client: impl FnOnce(&dyn Fn() -> std::net::TcpStream) + Send + 'static,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/", get(|| async { vec![0u8; 32 << 20] }))
            .route("/small", get(|| async { "small" }).post(|_: Bytes| async { "small" }));
        let (listener, app) = guard(listener, app, limits);
        compio::runtime::spawn(async { cyper_axum::serve(listener, app).await }).detach();
        let connect = move || {
            let stream = std::net::TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            stream
        };
        compio::runtime::spawn_blocking(move || client(&connect)).await.unwrap();
    }

    const LIMITS: Limits = Limits {
        sending: Duration::from_millis(600),
        idle: Duration::from_millis(1200),
        receiving: Duration::from_millis(600),
        slowest: 1 << 30,
        unread: 1 << 20,
        unsent: 1 << 20,
        connections: 4,
    };

    #[compio::test]
    async fn a_crowd_that_takes_no_answers_does_not_stop_the_others() {
        let limits = Limits { unsent: 96 << 20, sending: Duration::from_secs(6), ..LIMITS };
        with_server(Limits { connections: 100, ..limits }, |connect| {
            let crowd = (0..12).map(|_| {
                let mut client = connect();
                client.write_all(ASK).unwrap();
                assert_eq!(first_line(&mut client), "HTTP/1.1 200");
                std::thread::sleep(Duration::from_millis(200));
                client
            });
            let crowd: Vec<_> = crowd.collect();
            assert_eq!(crowd.len(), 12);
        })
        .await;
    }

    #[compio::test]
    async fn many_new_connections_do_not_push_out_who_was_served() {
        let limits = Limits { idle: Duration::from_secs(60), ..LIMITS };
        with_server(limits, |connect| {
            let ask = b"GET /small HTTP/1.1\r\nHost: x\r\n\r\n";
            let mut player = connect();
            let mut answers = || {
                player.write_all(ask).unwrap();
                assert_eq!(first_line(&mut player), "HTTP/1.1 200");
                let mut rest = Vec::new();
                while !rest.ends_with(b"small") {
                    let mut byte = [0];
                    player.read_exact(&mut byte).unwrap();
                    rest.extend(byte);
                }
            };
            answers();
            let crowd: Vec<_> = (0..40).map(|_| connect()).collect();
            answers();
            std::thread::sleep(Duration::from_millis(200));
            let is_open = |mut c: &std::net::TcpStream| {
                c.set_nonblocking(true).unwrap();
                c.read(&mut [0]).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
            };
            assert_eq!(crowd.iter().filter(|c| is_open(c)).count(), 3);
        })
        .await;
    }

    #[compio::test]
    async fn only_who_has_signed_in_ranks_above_the_others() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let connection = Connection {
            stream: client,
            moved: Cell::new(Instant::now()),
            is_sending: Cell::new(false),
            first_bytes: Cell::new(0),
            since: Instant::now(),
            served: Cell::new(Served::Nothing),
        };
        assert!(connection.rank() == Served::Young);
        for (sent, rank) in [
            (&b"HTTP/1.1 200 OK"[..], Served::Answer),
            (b"HTTP/1.1 101 Switching Protocols", Served::AnonymousSocket),
            (b"\x81\x0aauth failed", Served::AnonymousSocket),
            (b"\x81\x0aa[\"auth ok 1234\"]", Served::Player),
            (b"\x89\x00", Served::Player),
        ] {
            connection.note_answer(sent);
            assert!(connection.rank() == rank, "{}", String::from_utf8_lossy(sent));
        }
    }

    #[compio::test]
    async fn requests_that_arrive_slowly_or_hold_too_much_end() {
        let limits = Limits { idle: Duration::from_secs(60), ..LIMITS };
        with_server(limits, |connect| {
            let post = |length: usize| {
                let mut client = connect();
                let head =
                    format!("POST /small HTTP/1.1\r\nHost: x\r\nContent-Length: {length}\r\n");
                client.write_all(format!("{head}\r\n").as_bytes()).unwrap();
                client
            };
            let mut slow = post(1 << 20);
            slow.write_all(&[0; 700 << 10]).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            let mut too_much = post(700 << 10);
            too_much.write_all(&[0; 700 << 10]).unwrap();
            assert_eq!(first_line(&mut too_much), "HTTP/1.1 400");
            std::thread::sleep(Duration::from_millis(700));
            slow.write_all(&[0]).unwrap();
            assert_eq!(first_line(&mut slow), "HTTP/1.1 400");
            let mut after = post(700 << 10);
            after.write_all(&[0; 700 << 10]).unwrap();
            assert_eq!(first_line(&mut after), "HTTP/1.1 200", "what they held is free again");
        })
        .await;
    }

    #[compio::test]
    async fn http2_is_refused() {
        with_server(LIMITS, |connect| {
            let mut client = connect();
            client.write_all(b"PR").unwrap();
            std::thread::sleep(Duration::from_millis(100));
            client.write_all(b"I * HTTP/2.0\r\n\r\nSM\r\n\r\n").unwrap();
            let asked = Instant::now();
            assert!(!client.read(&mut [0]).is_ok_and(|n| n > 0));
            assert!(asked.elapsed() < Duration::from_millis(500));
        })
        .await;
    }

    #[compio::test]
    async fn who_does_not_read_or_send_is_cut_off() {
        with_server(LIMITS, |connect| {
            let mut idle = connect();
            let mut stuck = connect();
            stuck.write_all(ASK).unwrap();
            assert_eq!(first_line(&mut stuck), "HTTP/1.1 200");
            let mut refused = connect();
            refused.write_all(ASK).unwrap();
            assert_eq!(first_line(&mut refused), "HTTP/1.1 503");
            assert_eq!(idle.read(&mut [0]).unwrap(), 0, "an idle connection ends");
            let mut served = connect();
            served.write_all(ASK).unwrap();
            assert_eq!(first_line(&mut served), "HTTP/1.1 200");
            let all = std::iter::from_fn(|| served.read(&mut [0; 1 << 16]).ok().filter(|&n| n > 0));
            assert!(all.sum::<usize>() > 32 << 20);

            let mut crowd = [connect(), connect(), connect(), connect(), connect()];
            assert_eq!(crowd[0].read(&mut [0]).unwrap(), 0, "the first makes room for the last");
            crowd[4].write_all(ASK).unwrap();
            assert_eq!(first_line(&mut crowd[4]), "HTTP/1.1 200");
        })
        .await;
    }
}
