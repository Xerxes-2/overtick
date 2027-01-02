//! A bot in a process of its own. A bot that broke out of V8 speaks for the whole process, so the
//! server believes nothing that it reads from one.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    mem,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use overtick_engine::{ThreadClock, add_bot_output};
use overtick_types::{
    BotOutput, RoomName, TERRAIN_BYTES, Terrain, TickSnapshot,
    constants::INTER_SHARD_MEMORY_MAX_LENGTH,
};
use overtick_wire::{
    TickBatch, WireError,
    codec::{Reader, Writer},
    intent::{decode_tick_batch, encode_tick_batch},
};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};

use crate::{
    callbacks::{capped_error, capped_message},
    config::{ForeignSegment, JsModule, V8Error, V8SandboxConfig, V8TickOutcome, WorkerCommand},
    intents::IntentQueue,
    isolate::{BotIsolate, init_v8_platform},
    protocol::{TickInput, TickReport},
};

/// More than the visuals, Memory and segments of a tick can hold.
const MAX_REPORT_BYTES: usize = 32 << 20;
const START_LIMIT: Duration = Duration::from_secs(20);
/// For what a tick does outside the two runs that `timeout_ms` stops.
const TICK_GRACE: Duration = Duration::from_secs(2);
const V8_THREADS: u32 = 4;
/// What visuals may take up of a report, as in a flush of a `.wasm` bot.
const MAX_VISUAL_BYTES: usize = 16 << 20;

pub(crate) struct BotProcess {
    child: Child,
    stream: UnixStream,
    config: V8SandboxConfig,
    /// The process keeps them, as they hardly ever change.
    terrains: Arc<BTreeMap<RoomName, Terrain>>,
    held_up: Duration,
    /// All its CPU time so far, and what of it `unbilled` has seen.
    cpu: Duration,
    counted_cpu: Duration,
}

impl Drop for BotProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl BotProcess {
    fn new(child: Child, stream: UnixStream, config: V8SandboxConfig) -> Self {
        let none = Duration::ZERO;
        let terrains = Arc::default();
        Self { child, stream, config, terrains, held_up: none, cpu: none, counted_cpu: none }
    }

    pub(crate) fn start(
        command: &WorkerCommand,
        modules: &BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
    ) -> Result<Self, V8Error> {
        let start = || {
            let (stream, theirs) = UnixStream::pair()?;
            let child = Command::new(&command.program)
                .args(&command.args)
                .env_clear()
                .current_dir("/")
                .stdin(Stdio::from(OwnedFd::from(theirs)))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok((child, stream))
        };
        let (child, stream) = start()
            .map_err(|e: io::Error| V8Error::Init(format!("no process for the bot: {e}")))?;
        let mut process = Self::new(child, stream, config);
        let until = Instant::now() + START_LIMIT;
        let reply = process.ask(&encode_start(modules, &config), until)?;
        match Reader::new(&reply).opt(Reader::string).map_err(malformed)? {
            None => Ok(process),
            Some(error) => Err(V8Error::Process(capped_error(error))),
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn run(&mut self, input: &TickInput) -> Result<TickReport, V8Error> {
        let limit = Duration::from_millis(self.config.timeout_ms) * 2 + TICK_GRACE;
        let start = Instant::now();
        let report = self.run_until(start + limit, input);
        // The whole server may have stood still, too.
        self.held_up = start.elapsed().min(limit);
        report
    }

    fn run_until(&mut self, until: Instant, input: &TickInput) -> Result<TickReport, V8Error> {
        // `Arc`s of one map compare as pointers.
        let is_new = input.terrains != self.terrains;
        self.terrains = Arc::clone(&input.terrains);
        let reply = self.ask(&encode_input(input, is_new)?, until)?;
        let (report, batch) = decode_report(&reply).map_err(malformed)?;
        checked(report, batch, &input.snapshot, &self.config, until)
    }

    /// What the last tick took beyond the `charged` CPU: the time that it held up the server, and
    /// CPU since the tick before that not even all threads of an honest bot use in that time, apart
    /// from `collect_garbage`.
    pub(crate) fn unbilled(&mut self, charged: Duration) -> Duration {
        self.count_cpu();
        let used = self.cpu - mem::replace(&mut self.counted_cpu, self.cpu);
        // On a small machine the bot waits for the threads that collect its garbage.
        self.held_up.saturating_sub(charged * V8_THREADS)
            + used.saturating_sub(self.held_up * V8_THREADS)
    }

    fn count_cpu(&mut self) {
        self.cpu = cpu_of(&self.child).unwrap_or_default().max(self.cpu);
    }

    fn ask(&mut self, message: &[u8], until: Instant) -> Result<Vec<u8>, V8Error> {
        let mut stream = TimedStream { stream: &self.stream, until };
        write_frame(&mut stream, message)
            .and_then(|()| read_frame(&mut stream, MAX_REPORT_BYTES))
            .and_then(|reply| reply.ok_or_else(|| ErrorKind::UnexpectedEof.into()))
            .map_err(|e| self.explain(&e))
    }

    fn explain(&mut self, error: &io::Error) -> V8Error {
        let text = match error.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => return too_late(),
            ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => {
                self.exit_status().unwrap_or_else(|| "it closed its connection".to_owned())
            }
            _ => error.to_string(),
        };
        V8Error::Process(format!("The process of the bot ended: {text}"))
    }

    /// The connection of a dying process closes a little before its status is there.
    fn exit_status(&mut self) -> Option<String> {
        self.count_cpu();
        for _ in 0..50 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status.to_string());
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }
}

fn too_late() -> V8Error {
    V8Error::Process("The process of the bot ended: it did not answer in time".to_owned())
}

/// The CPU time of all its threads, where the system tells (Linux).
fn cpu_of(child: &Child) -> Option<Duration> {
    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).ok()?;
    // The name of the program, in brackets, may hold spaces.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    let mut next = || fields.next()?.parse::<u64>().ok();
    // Linux counts in hundredths of a second for programs, whatever it does itself.
    Some(Duration::from_millis((next()? + next()?) * 10))
}

fn malformed(error: WireError) -> V8Error {
    V8Error::Process(format!("The process of the bot sent nonsense: {error}"))
}

/// Gives a whole exchange one limit: a timeout of the socket starts anew with every byte.
struct TimedStream<'a> {
    stream: &'a UnixStream,
    until: Instant,
}

impl TimedStream<'_> {
    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(ErrorKind::TimedOut.into()) } else { Ok(Some(left)) }
    }
}

impl Read for TimedStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(buf)
    }
}

impl Write for TimedStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_frame(stream: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let len = u32::try_from(frame.len()).map_err(|_| ErrorKind::InvalidData)?;
    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(frame)
}

/// `None` where the other side closed the connection instead.
fn read_frame(stream: &mut impl Read, max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    match stream.read_exact(&mut len) {
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    let len = u32::from_le_bytes(len);
    if len as usize > max {
        return Err(io::Error::other(format!("a message of {len} bytes")));
    }
    let mut frame = Vec::with_capacity(len as usize);
    stream.take(u64::from(len)).read_to_end(&mut frame)?;
    if frame.len() < len as usize {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(frame))
}

fn encode_start(modules: &BTreeMap<String, JsModule>, config: &V8SandboxConfig) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf);
    w.u64(config.cpu_limit.to_bits());
    w.u64(config.timeout_ms);
    w.u64(config.max_heap_bytes as u64);
    w.u64(config.max_logs_per_tick as u64);
    w.u64(config.max_log_bytes as u64);
    w.u64(config.code_timestamp);
    w.u32(modules.len() as u32);
    for (name, module) in modules {
        let (is_binary, text) = match module {
            JsModule::Text(text) => (false, text),
            JsModule::Binary { binary } => (true, binary),
        };
        w.str(name);
        w.bool(is_binary);
        w.str(text);
    }
    buf
}

fn decode_start(bytes: &[u8]) -> Result<(BTreeMap<String, JsModule>, V8SandboxConfig), WireError> {
    let mut r = Reader::new(bytes);
    let config = V8SandboxConfig {
        cpu_limit: f64::from_bits(r.u64()?),
        timeout_ms: r.u64()?,
        max_heap_bytes: r.u64()? as usize,
        max_logs_per_tick: r.u64()? as usize,
        max_log_bytes: r.u64()? as usize,
        code_timestamp: r.u64()?,
    };
    let modules = r.map(|r| {
        let (name, is_binary, text) = (r.string()?, r.bool()?, r.string()?);
        let module =
            if is_binary { JsModule::Binary { binary: text } } else { JsModule::Text(text) };
        Ok((name, module))
    })?;
    Ok((modules, config))
}

fn encode_input(input: &TickInput, with_terrains: bool) -> Result<Vec<u8>, V8Error> {
    let snapshot = postcard::to_allocvec(&input.snapshot).map_err(unreadable)?;
    let len = snapshot.len() + input.raw_memory.len() + 4096;
    let mut buf = Vec::with_capacity(len);
    let mut w = Writer::new(&mut buf);
    w.bytes(&snapshot);
    write_strings(&mut w, &input.console);
    w.bytes(&input.raw_memory);
    w.opt_str(input.inter_shard_memory.as_deref());
    w.u32(input.segments.len() as u32);
    for (&id, data) in &input.segments {
        w.u8(id);
        w.str(data);
    }
    w.opt(input.foreign_segment.as_ref(), |w, segment| {
        w.str(&segment.username);
        w.u8(segment.id);
        w.opt_str(segment.data.as_deref());
    });
    w.u64(input.cpu_bucket.to_bits());
    w.opt(with_terrains.then_some(&input.terrains), |w, terrains| {
        w.u32(terrains.len() as u32);
        for (&room, terrain) in terrains.iter() {
            w.room_name(room);
            w.raw(terrain.as_bytes());
        }
    });
    Ok(buf)
}

fn unreadable(error: postcard::Error) -> V8Error {
    V8Error::Process(format!("The snapshot does not reach the process of the bot: {error}"))
}

fn decode_input(
    bytes: &[u8],
    terrains: &mut Arc<BTreeMap<RoomName, Terrain>>,
) -> Result<TickInput, V8Error> {
    let mut r = Reader::new(bytes);
    let snapshot = postcard::from_bytes(r.bytes().map_err(malformed)?).map_err(unreadable)?;
    let read_rest = || {
        Ok(TickInput {
            snapshot,
            console: r.vec(Reader::string)?,
            raw_memory: r.bytes()?.to_vec(),
            inter_shard_memory: r.opt(Reader::string)?,
            segments: r.map(|r| Ok((r.u8()?, r.string()?)))?,
            foreign_segment: r.opt(|r| {
                Ok(ForeignSegment {
                    username: r.string()?,
                    id: r.u8()?,
                    data: r.opt(Reader::string)?,
                })
            })?,
            cpu_bucket: f64::from_bits(r.u64()?),
            terrains: {
                if let Some(sent) = r.opt(|r| r.map(|r| Ok((r.room_name()?, read_terrain(r)?))))? {
                    *terrains = Arc::new(sent);
                }
                Arc::clone(terrains)
            },
        })
    };
    read_rest().map_err(malformed)
}

fn read_terrain(r: &mut Reader<'_>) -> Result<Terrain, WireError> {
    let bytes = r.take(TERRAIN_BYTES)?.try_into().map_err(|_| WireError::UnexpectedEof)?;
    Ok(Terrain::from_bytes(bytes))
}

fn write_strings(w: &mut Writer<'_>, strings: &[String]) {
    w.u32(strings.len() as u32);
    for text in strings {
        w.str(text);
    }
}

fn write_outcome(w: &mut Writer<'_>, outcome: &V8TickOutcome) {
    let (tag, text) = match outcome {
        V8TickOutcome::Ok => (0, ""),
        V8TickOutcome::TimedOut => (1, ""),
        V8TickOutcome::Exception(text) => (2, text.as_str()),
    };
    w.u8(tag);
    w.str(text);
}

fn read_outcome(r: &mut Reader<'_>) -> Result<V8TickOutcome, WireError> {
    let (tag, text) = (r.u8()?, r.string()?);
    match tag {
        0 => Ok(V8TickOutcome::Ok),
        1 => Ok(V8TickOutcome::TimedOut),
        2 => Ok(V8TickOutcome::Exception(text)),
        _ => Err(WireError::InvalidTag("outcome", tag.into())),
    }
}

fn encode_report(report: TickReport) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut w = Writer::new(&mut buf);
    write_outcome(&mut w, &report.outcome);
    write_outcome(&mut w, &report.finish);
    w.bool(report.halted);
    w.bool(report.spent);
    w.u64(report.cpu_used.to_bits());
    w.u64(report.compute_ms.to_bits());
    w.u32(report.accepted_intents);
    w.opt(report.inter_shard_memory.as_ref(), |w, memory| w.opt_str(memory.as_deref()));
    w.u32(report.html_log_indices.len() as u32);
    for &line in &report.html_log_indices {
        w.u32(line);
    }
    write_strings(&mut w, &report.console_results);
    w.opt_str(report.console_error.as_deref());
    let out = report.output;
    let of_room = |(room, list): (RoomName, Vec<_>)| list.into_iter().map(move |(_, i)| (room, i));
    let mut visual_bytes = 0;
    let visuals = out.visuals.into_iter().filter(|(_, data)| {
        visual_bytes += data.len();
        visual_bytes <= MAX_VISUAL_BYTES
    });
    let batch = TickBatch {
        intents: report.intents.into_iter().flat_map(of_room).collect(),
        global_intents: report.global_intents.into_iter().map(|(_, intent)| intent).collect(),
        updated_raw_memory: out.raw_memory,
        updated_segments: out.segments.into_iter().collect(),
        active_segments: out.active_segments,
        public_segments: out.public_segments,
        default_public_segment: out.default_public_segment,
        active_foreign_segment: out.foreign_request,
        visuals: visuals.collect(),
        map_visual: out.map_visual,
        logs: out.logs,
    };
    encode_tick_batch(&mut w, &batch);
    buf
}

fn decode_report(bytes: &[u8]) -> Result<(TickReport, TickBatch), WireError> {
    let mut r = Reader::new(bytes);
    let report = TickReport {
        outcome: read_outcome(&mut r)?,
        finish: read_outcome(&mut r)?,
        halted: r.bool()?,
        spent: r.bool()?,
        cpu_used: f64::from_bits(r.u64()?),
        compute_ms: f64::from_bits(r.u64()?),
        accepted_intents: r.u32()?,
        inter_shard_memory: r.opt(|r| r.opt(Reader::string))?,
        html_log_indices: r.vec(Reader::u32)?,
        console_results: r.vec(Reader::string)?,
        console_error: r.opt(Reader::string)?,
        intents: BTreeMap::new(),
        global_intents: Vec::new(),
        output: BotOutput::default(),
    };
    Ok((report, decode_tick_batch(r.rest())?))
}

/// The report with only what the bot could also have done through its API.
fn checked(
    mut report: TickReport,
    batch: TickBatch,
    snapshot: &TickSnapshot,
    config: &V8SandboxConfig,
    until: Instant,
) -> Result<TickReport, V8Error> {
    let mut queue = IntentQueue::new(snapshot);
    let in_time = || if Instant::now() < until { Ok(()) } else { Err(too_late()) };
    for (room, intent) in batch.intents {
        in_time()?;
        let _ = queue.submit(snapshot, room, intent);
    }
    for intent in batch.global_intents {
        in_time()?;
        let _ = queue.submit_global(snapshot, intent);
    }
    report.accepted_intents = queue.count;
    report.cpu_used = report.cpu_used.max(queue.cpu.billed());
    report.intents = queue.accepted;
    report.global_intents = queue.global_accepted;
    let out = BotOutput {
        raw_memory: batch.updated_raw_memory,
        segments: batch.updated_segments.into_iter().collect(),
        active_segments: batch.active_segments,
        public_segments: batch.public_segments,
        default_public_segment: batch.default_public_segment,
        foreign_request: batch.active_foreign_segment,
        visuals: batch.visuals.into_iter().collect(),
        map_visual: batch.map_visual,
        logs: capped_messages(batch.logs, config),
    };
    // A script may delete the loaded segments to save ten others.
    add_bot_output(&mut report.output, &BTreeMap::new(), out);
    report.html_log_indices.truncate(config.max_logs_per_tick);
    report.console_results = capped_messages(report.console_results, config);
    report.console_error = report.console_error.map(capped_error);
    report.outcome = capped_outcome(report.outcome);
    report.finish = capped_outcome(report.finish);
    if !(0.0..=f64::MAX).contains(&report.cpu_used) {
        report.cpu_used = config.cpu_limit;
    }
    if !(0.0..=report.cpu_used).contains(&report.compute_ms) {
        report.compute_ms = report.cpu_used;
    }
    report.inter_shard_memory.take_if(|memory| {
        memory
            .as_ref()
            .is_some_and(|text| text.encode_utf16().count() > INTER_SHARD_MEMORY_MAX_LENGTH)
    });
    Ok(report)
}

fn capped_messages(messages: Vec<String>, config: &V8SandboxConfig) -> Vec<String> {
    let messages = messages.into_iter().take(config.max_logs_per_tick);
    messages.map(|text| capped_message(text, config.max_log_bytes)).collect()
}

fn capped_outcome(outcome: V8TickOutcome) -> V8TickOutcome {
    match outcome {
        V8TickOutcome::Exception(text) => V8TickOutcome::Exception(capped_error(text)),
        other => other,
    }
}

/// Runs the bot that the server sends to the standard input of this process, until it closes.
///
/// On Linux no thread of the process can open a file, a connection or a process by the time the
/// first line of the bot runs.
pub fn serve_bot() -> Result<(), V8Error> {
    let lost = |e: io::Error| V8Error::Process(format!("lost the server: {e}"));
    // Ctrl-C, a terminal that closes and service managers signal every process, but the server runs
    // ticks until it is done.
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        flag::register(signal, Arc::default()).map_err(lost)?;
    }
    let stdin = std::os::fd::AsFd::as_fd(&io::stdin()).try_clone_to_owned().map_err(lost)?;
    let mut stream = File::from(stdin);
    let Some(start) = read_frame(&mut stream, usize::MAX).map_err(lost)? else {
        return Ok(());
    };
    let (modules, config) = decode_start(&start).map_err(malformed)?;
    drop(start);
    // A tick seldom fills this much, so its garbage waits until the server has its report.
    v8::V8::set_flags_from_string("--min-semi-space-size=16 --no-freeze-flags-after-init");
    init_v8_platform(config.max_heap_bytes, V8_THREADS);
    // The first clock of a process looks for the vDSO in `/proc`.
    let _ = ThreadClock::start();
    let started = BotIsolate::new(&modules, config).and_then(|isolate| {
        lock(&config, &stream)?;
        Ok(isolate)
    });
    let error = started.as_ref().err().map(ToString::to_string);
    let mut reply = Vec::new();
    Writer::new(&mut reply).opt_str(error.as_deref());
    write_frame(&mut stream, &reply).map_err(lost)?;
    let mut isolate = started?;
    // Only now, or the bot would see a global `gc`.
    v8::V8::set_flags_from_string("--expose-gc");
    let mut terrains = Arc::default();
    while let Some(frame) = read_frame(&mut stream, usize::MAX).map_err(lost)? {
        let report = isolate.run(decode_input(&frame, &mut terrains)?)?;
        write_frame(&mut stream, &encode_report(report)).map_err(lost)?;
        isolate.collect_garbage();
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn lock(config: &V8SandboxConfig, connection: &File) -> Result<(), V8Error> {
    crate::jail::lock(config.max_heap_bytes, connection)
}

#[cfg(not(target_os = "linux"))]
fn lock(_config: &V8SandboxConfig, _connection: &File) -> Result<(), V8Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use overtick_engine::{RoomState, World, WorldSnapshot};
    use overtick_types::{
        BodyPartType, Creep, CreepAction, Direction, FlagAction, GlobalIntent, Intent,
        MarketHistoryEntry, ObjId, Pos, ResourceType, UserId,
    };

    use super::*;
    use crate::sandbox::charged_ms;

    const USER: UserId = UserId(1);

    fn snapshot() -> TickSnapshot {
        let mut world = World::new(1);
        let mut room = RoomState::empty("W1N1".parse().unwrap(), Terrain::plain());
        for id in [1, 2] {
            let owner = UserId(id);
            world.register_user(owner, format!("player{id}"));
            let at = Pos::new(20 + id as u8, 20).unwrap();
            let body = [BodyPartType::Move];
            room.creeps.push(Creep::new(ObjId::from_u64(id), "c", owner, at, &body));
        }
        world.insert_room(room);
        WorldSnapshot::for_user(&world, USER).to_tick_snapshot()
    }

    #[test]
    fn the_process_gets_the_same_snapshot() {
        let mut snapshot = snapshot();
        snapshot.market_history.push(MarketHistoryEntry {
            resource_type: ResourceType::Energy,
            date: "2026-12-30".into(),
            transactions: 1,
            volume: 1,
            avg_price_milli: 5_000_000_000,
            stddev_price_milli: 0,
            sum_price_milli: 5_000_000_000,
            // More than `simd_json` can read.
            sum_price_milli_sq: 25_000_000_000_000_000_000,
        });
        let input = TickInput {
            snapshot,
            console: Vec::new(),
            raw_memory: Vec::new(),
            inter_shard_memory: None,
            segments: BTreeMap::new(),
            foreign_segment: None,
            terrains: Arc::default(),
            cpu_bucket: 1.0,
        };
        let sent = encode_input(&input, true).unwrap();
        assert_eq!(decode_input(&sent, &mut Arc::default()).unwrap().snapshot, input.snapshot);
    }

    fn report() -> TickReport {
        TickReport {
            outcome: V8TickOutcome::Ok,
            finish: V8TickOutcome::Ok,
            halted: false,
            spent: false,
            cpu_used: 0.0,
            compute_ms: 0.0,
            accepted_intents: 0,
            intents: BTreeMap::new(),
            global_intents: Vec::new(),
            output: BotOutput::default(),
            inter_shard_memory: None,
            html_log_indices: Vec::new(),
            console_results: Vec::new(),
            console_error: None,
        }
    }

    fn move_of(id: u64) -> (RoomName, Intent) {
        let action = CreepAction::Move(Direction::Top);
        ("W1N1".parse().unwrap(), Intent::Creep { actor: ObjId::from_u64(id), action })
    }

    #[test]
    fn a_report_is_not_believed() {
        let lie = TickReport {
            cpu_used: f64::NAN,
            compute_ms: f64::NAN,
            accepted_intents: 9,
            inter_shard_memory: Some(Some("x".repeat(INTER_SHARD_MEMORY_MAX_LENGTH + 1))),
            html_log_indices: vec![0; 1 << 20],
            console_results: vec!["x".repeat(1 << 20); 1000],
            ..report()
        };
        let batch = TickBatch {
            intents: vec![move_of(1), move_of(2), move_of(3)],
            updated_raw_memory: Some(vec![b'x'; 3 << 20]),
            updated_segments: vec![(1, "kept".to_owned()), (100, String::new())],
            logs: vec!["x".repeat(1 << 20); 1000],
            ..TickBatch::default()
        };
        let config = V8SandboxConfig::default();
        let until = Instant::now() + Duration::from_secs(60);
        let result = checked(lie, batch, &snapshot(), &config, until).unwrap();
        let (room, intent) = move_of(1);
        assert_eq!(result.intents, BTreeMap::from([(room, vec![(USER, intent)])]));
        assert_eq!(result.accepted_intents, 1);
        assert!(result.cpu_used >= 0.2, "{}", result.cpu_used);
        assert!(result.compute_ms <= result.cpu_used, "{}", result.compute_ms);
        assert_eq!(result.output.raw_memory, None);
        assert_eq!(result.output.segments, BTreeMap::from([(1, "kept".to_owned())]));
        assert_eq!(result.inter_shard_memory, None);
        assert!(result.html_log_indices.len() <= config.max_logs_per_tick);
        for lines in [&result.console_results, &result.output.logs] {
            assert!(lines.len() <= config.max_logs_per_tick);
            assert!(lines.iter().all(|line| line.len() <= config.max_log_bytes + 100));
        }
    }

    #[test]
    fn time_is_excused_only_by_cpu_that_the_bucket_loses() {
        let config = V8SandboxConfig::default();
        let charged = |report: TickReport| charged_ms(&report, 10_000.0, &config);
        let lie = || TickReport { cpu_used: 1e300, ..report() };
        assert_eq!(charged(lie()), 500.0);
        assert_eq!(charged(TickReport { halted: true, ..lie() }), 0.0);
        assert_eq!(charged(TickReport { finish: V8TickOutcome::TimedOut, ..lie() }), 500.0);
        let failed = V8TickOutcome::Exception(String::new());
        assert_eq!(charged(TickReport { finish: failed, ..lie() }), 0.0);
        assert_eq!(charged(TickReport { cpu_used: 7.0, ..report() }), 7.0);
    }

    #[test]
    fn checking_a_report_ends_in_time() {
        let flag = |n: u32| GlobalIntent::Flag(FlagAction::Remove { name: n.to_string().into() });
        let batch = TickBatch {
            global_intents: (0..1_000_000).map(flag).collect(),
            ..TickBatch::default()
        };
        let until = Instant::now() + Duration::from_millis(1);
        let config = V8SandboxConfig::default();
        assert!(checked(report(), batch, &snapshot(), &config, until).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_goes_on_between_ticks_is_noticed() {
        let child = Command::new("yes").stdout(Stdio::null()).spawn().unwrap();
        let (stream, _theirs) = UnixStream::pair().unwrap();
        let mut bot = BotProcess::new(child, stream, V8SandboxConfig::default());
        let until = Instant::now() + Duration::from_secs(20);
        while cpu_of(&bot.child).unwrap() < Duration::from_millis(300) && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        bot.child.kill().unwrap();
        assert!(bot.exit_status().is_some());
        assert!(bot.unbilled(Duration::ZERO) >= Duration::from_millis(300));
        assert_eq!(bot.unbilled(Duration::ZERO), Duration::ZERO);
    }
}
