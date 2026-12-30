use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use overtick_engine::{Bot, IntentSink, World, WorldSnapshot};
use overtick_types::{
    BotOutput, RoomName, Terrain, TickSnapshot, UserId,
    constants::{CPU_BUCKET_SIZE, cpu_bucket_after_run, cpu_bucket_after_skip, cpu_tick_limit},
};

#[cfg(unix)]
use crate::process::BotProcess;
use crate::{
    config::{
        ForeignSegment, JsModule, V8Error, V8SandboxConfig, V8TickOutcome, V8TickResult,
        WorkerCommand,
    },
    isolate::BotIsolate,
    protocol::{TickInput, TickReport},
};

enum Host {
    Here(Box<BotIsolate>),
    #[cfg(unix)]
    Process(BotProcess),
}

impl Host {
    fn start(
        modules: &BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
        command: Option<&WorkerCommand>,
    ) -> Result<Self, V8Error> {
        let Some(command) = command else {
            return Ok(Self::Here(Box::new(BotIsolate::new(modules, config)?)));
        };
        #[cfg(unix)]
        return Ok(Self::Process(BotProcess::start(command, modules, config)?));
        #[cfg(not(unix))]
        Err(V8Error::Init(format!("{command:?} needs a Unix system")))
    }
}

/// A JavaScript bot: its isolate, here or in a process of its own, and all that outlives it.
pub struct V8BotInstance {
    host: Option<Host>,
    command: Option<WorkerCommand>,
    modules: BTreeMap<String, JsModule>,
    config: V8SandboxConfig,
    cpu_bucket: f64,
    inter_shard_memory: Option<String>,
    segments: BTreeMap<u8, String>,
    active_segments: Vec<u8>,
}

impl std::fmt::Debug for V8BotInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("V8BotInstance").field("config", &self.config).finish_non_exhaustive()
    }
}

impl V8BotInstance {
    pub fn from_main_js(main_source: &str, config: V8SandboxConfig) -> Result<Self, V8Error> {
        let mut modules = BTreeMap::new();
        modules.insert("main".to_owned(), main_source.to_owned());
        Self::new(&modules, config)
    }

    pub fn new(
        modules: &BTreeMap<String, String>,
        config: V8SandboxConfig,
    ) -> Result<Self, V8Error> {
        let bundle: BTreeMap<String, JsModule> =
            modules.iter().map(|(k, v)| (k.clone(), JsModule::Text(v.clone()))).collect();
        Self::new_bundle(&bundle, config)
    }

    pub fn new_bundle(
        modules: &BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
    ) -> Result<Self, V8Error> {
        Self::launch(modules, config, None)
    }

    /// With a `command`, the bot runs in a process of its own (Unix only).
    pub fn launch(
        modules: &BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
        command: Option<WorkerCommand>,
    ) -> Result<Self, V8Error> {
        Ok(Self {
            host: Some(Host::start(modules, config, command.as_ref())?),
            command,
            modules: modules.clone(),
            config,
            cpu_bucket: CPU_BUCKET_SIZE,
            inter_shard_memory: None,
            segments: BTreeMap::new(),
            active_segments: Vec::new(),
        })
    }

    pub fn sync_segments(&mut self, segments: BTreeMap<u8, String>, active: Option<Vec<u8>>) {
        for (id, val) in segments {
            self.segments.insert(id, val);
        }
        if let Some(act) = active {
            self.active_segments = act;
        }
    }

    pub fn sync_segment_updates(
        &mut self,
        updates: BTreeMap<u8, Option<String>>,
        active: Option<Vec<u8>>,
    ) {
        for (id, val) in updates {
            match val {
                Some(s) => {
                    self.segments.insert(id, s);
                }
                None => {
                    self.segments.remove(&id);
                }
            }
        }
        if let Some(act) = active {
            self.active_segments = act;
        }
    }

    pub fn set_cpu_bucket(&mut self, bucket: f64) {
        self.cpu_bucket = bucket.min(CPU_BUCKET_SIZE);
    }

    pub fn run_tick(&mut self, world: &World, user: UserId) -> Result<V8TickResult, V8Error> {
        let snapshot = WorldSnapshot::for_user(world, user);
        self.run_snapshot(&snapshot)
    }

    pub fn run_snapshot(&mut self, snapshot: &WorldSnapshot<'_>) -> Result<V8TickResult, V8Error> {
        let tick_snapshot = snapshot.to_tick_snapshot();
        let terrains = Arc::new(snapshot.all_terrains());
        let raw_memory = snapshot.raw_memory().to_vec();
        self.run_owned_snapshot(tick_snapshot, terrains, raw_memory)
    }

    pub fn run_owned_snapshot(
        &mut self,
        tick_snapshot: TickSnapshot,
        terrains: Arc<BTreeMap<RoomName, Terrain>>,
        raw_memory: Vec<u8>,
    ) -> Result<V8TickResult, V8Error> {
        self.run_owned_snapshot_with_console(tick_snapshot, terrains, raw_memory, &[])
    }

    pub fn run_owned_snapshot_with_console(
        &mut self,
        tick_snapshot: TickSnapshot,
        terrains: Arc<BTreeMap<RoomName, Terrain>>,
        raw_memory: Vec<u8>,
        console_commands: &[String],
    ) -> Result<V8TickResult, V8Error> {
        self.run_owned_snapshot_full(tick_snapshot, terrains, raw_memory, console_commands, None)
    }

    pub fn run_owned_snapshot_full(
        &mut self,
        snapshot: TickSnapshot,
        terrains: Arc<BTreeMap<RoomName, Terrain>>,
        raw_memory: Vec<u8>,
        console_commands: &[String],
        foreign_segment: Option<ForeignSegment>,
    ) -> Result<V8TickResult, V8Error> {
        if let Some(next) = cpu_bucket_after_skip(self.cpu_bucket, self.config.cpu_limit) {
            self.cpu_bucket = next;
            return Ok(self.empty_result(V8TickOutcome::Exception(
                "Script execution has been terminated: CPU bucket is empty".to_owned(),
            )));
        }
        let input = TickInput {
            snapshot,
            console: console_commands.to_vec(),
            raw_memory,
            inter_shard_memory: self.inter_shard_memory.clone(),
            segments: self.loaded_segments(),
            foreign_segment,
            terrains,
            cpu_bucket: self.cpu_bucket,
        };
        self.prepare()?;
        let ran = match &mut self.host {
            Some(Host::Here(isolate)) => isolate.run(input),
            #[cfg(unix)]
            Some(Host::Process(process)) => process.run(&input),
            None => Err(V8Error::Runtime("v8 isolate unavailable".to_owned())),
        };
        let report = match ran {
            Ok(report) => report,
            Err(e) => {
                // A bot that ends its process on every tick costs the server a new one each time.
                let cpu_used = cpu_tick_limit(self.cpu_bucket, self.config.cpu_limit);
                self.cpu_bucket =
                    cpu_bucket_after_run(self.cpu_bucket, self.config.cpu_limit, cpu_used);
                let unbilled = self.unbilled(cpu_used);
                self.host = None;
                let result = self.empty_result(V8TickOutcome::Exception(e.to_string()));
                return Ok(V8TickResult { cpu_used, unbilled, ..result });
            }
        };
        let unbilled = self.unbilled(charged_ms(&report, self.cpu_bucket, &self.config));
        if report.spent {
            self.host = None;
        }
        Ok(V8TickResult { unbilled, ..self.apply_report(report) })
    }

    fn unbilled(&mut self, charged_ms: f64) -> Duration {
        match &mut self.host {
            #[cfg(unix)]
            Some(Host::Process(process)) => {
                process.unbilled(Duration::from_secs_f64(charged_ms / 1000.0))
            }
            _ => Duration::ZERO,
        }
    }

    fn process_id(&self) -> Option<u32> {
        match &self.host {
            #[cfg(unix)]
            Some(Host::Process(process)) => Some(process.id()),
            _ => None,
        }
    }

    /// Starts the bot again if its last tick ended it: V8 wants the old isolate gone by then.
    pub(crate) fn prepare(&mut self) -> Result<(), V8Error> {
        if self.host.is_none() {
            self.host = Some(Host::start(&self.modules, self.config, self.command.as_ref())?);
        }
        Ok(())
    }

    /// Driver data.js loads every active segment, "" when never written.
    fn loaded_segments(&self) -> BTreeMap<u8, String> {
        let load = |id| (id, self.segments.get(&id).cloned().unwrap_or_default());
        self.active_segments.iter().copied().map(load).collect()
    }

    /// A halt or a throw after the loop (driver make.js rejects) leaves the bucket
    /// untouched and drops intents, Memory, and segments; `InterShardMemory`
    /// survives a halt. A loop error or timeout keeps everything.
    fn apply_report(&mut self, report: TickReport) -> V8TickResult {
        if report.halted || report.finish != V8TickOutcome::Ok {
            let outcome = if report.halted {
                if let Some(next) = report.inter_shard_memory {
                    self.inter_shard_memory = next;
                }
                V8TickOutcome::Ok
            } else {
                report.finish
            };
            return V8TickResult {
                cpu_used: report.cpu_used,
                output: BotOutput { logs: report.output.logs, ..BotOutput::default() },
                html_log_indices: report.html_log_indices,
                console_results: report.console_results,
                console_error: report.console_error,
                ..self.empty_result(outcome)
            };
        }
        self.cpu_bucket =
            cpu_bucket_after_run(self.cpu_bucket, self.config.cpu_limit, report.cpu_used);
        self.segments.extend(report.output.segments.clone());
        if let Some(next) = &report.output.active_segments {
            self.active_segments.clone_from(next);
        }
        if let Some(next) = report.inter_shard_memory {
            self.inter_shard_memory = next;
        }
        V8TickResult {
            outcome: report.outcome,
            cpu_used: report.cpu_used,
            cpu_bucket: self.cpu_bucket,
            accepted_intents: report.accepted_intents,
            intents: report.intents,
            global_intents: report.global_intents,
            output: report.output,
            html_log_indices: report.html_log_indices,
            console_results: report.console_results,
            console_error: report.console_error,
            unbilled: Duration::ZERO,
            process: self.process_id(),
        }
    }

    fn empty_result(&self, outcome: V8TickOutcome) -> V8TickResult {
        V8TickResult {
            outcome,
            cpu_used: 0.0,
            cpu_bucket: self.cpu_bucket,
            accepted_intents: 0,
            intents: BTreeMap::new(),
            global_intents: Vec::new(),
            output: BotOutput::default(),
            html_log_indices: Vec::new(),
            console_results: Vec::new(),
            console_error: None,
            unbilled: Duration::ZERO,
            process: self.process_id(),
        }
    }
}

/// What the bucket loses for the report, whatever CPU that claims.
pub(crate) fn charged_ms(report: &TickReport, bucket: f64, config: &V8SandboxConfig) -> f64 {
    if report.halted || report.finish != V8TickOutcome::Ok {
        return 0.0;
    }
    report.cpu_used.min(cpu_tick_limit(bucket, config.cpu_limit)).max(0.0)
}

impl Bot for V8BotInstance {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
        let Ok(res) = self.run_snapshot(snapshot) else {
            return;
        };
        forward_v8_result(res, sink);
    }
}

fn forward_v8_result(res: V8TickResult, sink: &mut IntentSink<'_>) {
    if let Some(mem) = res.output.raw_memory {
        let _ = sink.set_raw_memory(mem);
    }
    for (room_name, list) in res.intents {
        for (_user, intent) in list {
            let _ = sink.submit(room_name, intent);
        }
    }
    for (_user, intent) in res.global_intents {
        let _ = sink.submit_global(intent);
    }
}

enum WorkerCmd {
    RunTick(Box<TickReq>),
    SyncSegments(BTreeMap<u8, String>, Option<Vec<u8>>),
    SyncSegmentUpdates(BTreeMap<u8, Option<String>>, Option<Vec<u8>>),
    SetCpuBucket(f64),
    Stop,
}

type TickReq = (
    TickSnapshot,
    Arc<BTreeMap<RoomName, Terrain>>,
    Vec<u8>,
    Vec<String>,
    Option<ForeignSegment>,
    mpsc::SyncSender<Result<V8TickResult, V8Error>>,
);

/// Thread-safe (`Send`) handle owning a `V8BotInstance` pinned to its own OS thread,
/// avoiding cross-thread V8 isolate migration.
pub struct V8BotWorker {
    tx: Option<mpsc::SyncSender<WorkerCmd>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for V8BotWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("V8BotWorker").finish_non_exhaustive()
    }
}

impl V8BotWorker {
    pub fn spawn(
        modules: BTreeMap<String, String>,
        config: V8SandboxConfig,
    ) -> Result<Self, V8Error> {
        let bundle: BTreeMap<String, JsModule> =
            modules.into_iter().map(|(k, v)| (k, JsModule::Text(v))).collect();
        Self::spawn_bundle(bundle, config, None)
    }

    pub fn spawn_bundle(
        modules: BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
        command: Option<WorkerCommand>,
    ) -> Result<Self, V8Error> {
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), V8Error>>(1);
        let (req_tx, req_rx) = mpsc::sync_channel::<WorkerCmd>(8);
        let handle = thread::spawn(move || {
            let mut inst = match V8BotInstance::launch(&modules, config, command) {
                Ok(i) => {
                    let _ = init_tx.send(Ok(()));
                    i
                }
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            while let Ok(cmd) = req_rx.recv() {
                match cmd {
                    WorkerCmd::SyncSegments(segs, act) => inst.sync_segments(segs, act),
                    WorkerCmd::SyncSegmentUpdates(updates, act) => {
                        inst.sync_segment_updates(updates, act);
                    }
                    WorkerCmd::SetCpuBucket(bucket) => inst.set_cpu_bucket(bucket),
                    WorkerCmd::Stop => inst.host = None,
                    WorkerCmd::RunTick(req) => {
                        let (snap, terrains, raw_memory, console_cmds, foreign, reply) = *req;
                        let _ = reply.send(inst.run_owned_snapshot_full(
                            snap,
                            terrains,
                            raw_memory,
                            &console_cmds,
                            foreign,
                        ));
                        // The next tick would wait for it; it also tries again if this fails.
                        let _ = inst.prepare();
                    }
                }
            }
        });
        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self { tx: Some(req_tx), thread: Some(handle) }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(V8Error::Init("v8 worker exited during startup".to_owned()))
            }
        }
    }

    pub fn run_snapshot(&self, snapshot: &WorldSnapshot<'_>) -> Result<V8TickResult, V8Error> {
        self.run_snapshot_with_console(snapshot, Vec::new())
    }

    pub fn run_snapshot_with_console(
        &self,
        snapshot: &WorldSnapshot<'_>,
        console_cmds: Vec<String>,
    ) -> Result<V8TickResult, V8Error> {
        self.run_snapshot_full(snapshot, console_cmds, None)
    }

    pub fn sync_segments(&self, segments: BTreeMap<u8, String>, active: Option<Vec<u8>>) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkerCmd::SyncSegments(segments, active));
        }
    }

    pub fn sync_segment_updates(
        &self,
        updates: BTreeMap<u8, Option<String>>,
        active: Option<Vec<u8>>,
    ) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkerCmd::SyncSegmentUpdates(updates, active));
        }
    }

    pub fn set_cpu_bucket(&self, bucket: f64) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkerCmd::SetCpuBucket(bucket));
        }
    }

    /// Ends the isolate or process of the bot; its next tick starts another.
    pub fn stop(&self) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(WorkerCmd::Stop);
        }
    }

    pub fn run_snapshot_full(
        &self,
        snapshot: &WorldSnapshot<'_>,
        console_cmds: Vec<String>,
        foreign_segment: Option<ForeignSegment>,
    ) -> Result<V8TickResult, V8Error> {
        self.run_owned_snapshot_full(
            snapshot.to_tick_snapshot(),
            Arc::new(snapshot.all_terrains()),
            snapshot.raw_memory().to_vec(),
            console_cmds,
            foreign_segment,
        )
    }

    pub fn run_owned_snapshot_full(
        &self,
        tick_snapshot: TickSnapshot,
        terrains: Arc<BTreeMap<RoomName, Terrain>>,
        raw_memory: Vec<u8>,
        console_cmds: Vec<String>,
        foreign_segment: Option<ForeignSegment>,
    ) -> Result<V8TickResult, V8Error> {
        self.start_owned_snapshot(
            tick_snapshot,
            terrains,
            raw_memory,
            console_cmds,
            foreign_segment,
        )?
        .wait()
    }

    /// Starts the tick on the worker's thread, so that several bots can run at once.
    pub fn start_owned_snapshot(
        &self,
        tick_snapshot: TickSnapshot,
        terrains: Arc<BTreeMap<RoomName, Terrain>>,
        raw_memory: Vec<u8>,
        console_cmds: Vec<String>,
        foreign_segment: Option<ForeignSegment>,
    ) -> Result<RunningTick, V8Error> {
        let Some(ref tx) = self.tx else {
            return Err(V8Error::Runtime("v8 worker closed".to_owned()));
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::RunTick(Box::new((
            tick_snapshot,
            terrains,
            raw_memory,
            console_cmds,
            foreign_segment,
            reply_tx,
        ))))
        .map_err(|_| V8Error::Runtime("v8 worker channel closed".to_owned()))?;
        Ok(RunningTick(reply_rx))
    }
}

/// A tick started by [`V8BotWorker::start_owned_snapshot`].
#[derive(Debug)]
pub struct RunningTick(mpsc::Receiver<Result<V8TickResult, V8Error>>);

impl RunningTick {
    pub fn wait(self) -> Result<V8TickResult, V8Error> {
        self.0.recv().map_err(|_| V8Error::Runtime("v8 worker dropped response".to_owned()))?
    }
}

impl Drop for V8BotWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Bot for V8BotWorker {
    fn tick(&mut self, snapshot: &WorldSnapshot<'_>, sink: &mut IntentSink<'_>) {
        let Ok(res) = self.run_snapshot(snapshot) else {
            return;
        };
        forward_v8_result(res, sink);
    }
}
