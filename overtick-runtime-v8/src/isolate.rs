use std::{collections::BTreeMap, sync::Once};

use overtick_engine::ThreadClock;
use overtick_types::{
    BotOutput,
    constants::{cpu_loop_timeout_ms, cpu_tick_limit},
};
use v8::script_compiler::{self, CompileOptions, NoCacheReason, Source};

use crate::{
    callbacks::{ActiveV8Tick, V8HostSlot, capped_error, install_host_callbacks, note_rejection},
    config::{JsModule, V8Error, V8SandboxConfig, V8TickOutcome},
    constants_bridge::screeps_constants_json,
    heap::{HeapGuard, near_heap_limit, restore_limit},
    intents::IntentQueue,
    memory::{WASM_PAGE_BYTES, buffer_allocator, check_memory},
    protocol::{TickInput, TickReport},
    snapshot_json::snapshot_json,
    watchdog::Watchdog,
};

const LODASH_SOURCE: &str = include_str!("lodash-3.10.1.min.js");
const SHIM_SOURCE: &str = include_str!("shim.js");

/// For saving Memory after the loop, which the bot can slow down with a `toJSON`.
const FINISH_LIMIT_MS: u64 = 1000;

/// Initializes the global V8 platform once per process, with a thread per core for `0` threads.
pub(crate) fn init_v8_platform(max_memory_bytes: usize, threads: u32) {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // One `memory.fill` cannot be stopped, so no memory may be much larger than the limit.
        let max = max_memory_bytes.max(V8SandboxConfig::default().max_heap_bytes);
        v8::V8::set_flags_from_string(&format!("--wasm-max-mem-pages={}", max / WASM_PAGE_BYTES));
        // Where it unrolls the inner loop of `for (;;) new Array(1000).fill(1)`, the outer one no
        // longer looks for interrupts: no limit of time or memory would stop it.
        v8::V8::set_flags_from_string("--no-turboshaft-loop-unrolling");
        let platform = v8::new_default_platform(threads, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

pub(crate) struct BotIsolate {
    // `isolate` comes last so all v8::Global handles release before Isolate teardown.
    context: v8::Global<v8::Context>,
    run_tick: v8::Global<v8::Function>,
    finish_tick: v8::Global<v8::Function>,
    isolate: v8::OwnedIsolate,
    config: V8SandboxConfig,
    watchdog: Watchdog,
}

impl Drop for BotIsolate {
    fn drop(&mut self) {
        // The last GC of an isolate still visits weak handles, freed by then if left in the slot.
        if let Some(slot) = self.isolate.get_slot_mut::<V8HostSlot>() {
            slot.wasm_memories.clear();
            slot.rejections.clear();
        }
    }
}

impl BotIsolate {
    /// Runs no code of the bot, for which no limit of time holds between ticks. Needs `--expose-gc`.
    pub(crate) fn collect_garbage(&mut self) {
        self.isolate.request_garbage_collection_for_testing(v8::GarbageCollectionType::Minor);
        restore_limit(&mut self.isolate);
    }

    pub(crate) fn new(
        modules: &BTreeMap<String, JsModule>,
        config: V8SandboxConfig,
    ) -> Result<Self, V8Error> {
        init_v8_platform(config.max_heap_bytes, 0);
        let params = v8::CreateParams::default()
            .heap_limits(0, config.max_heap_bytes)
            .array_buffer_allocator(buffer_allocator(config.max_heap_bytes).make_shared());
        let mut isolate = v8::Isolate::new(params);
        isolate.set_slot(V8HostSlot {
            config,
            active: None,
            wasm_memories: Vec::new(),
            uncounted_instance: false,
            path_finder: None,
            rejections: Vec::new(),
        });
        isolate.set_promise_reject_callback(note_rejection);
        isolate.add_near_heap_limit_callback(near_heap_limit, std::ptr::null_mut());

        let heap = HeapGuard::enter(&isolate);
        let loaded = load_context(&mut isolate, modules, config.code_timestamp);
        if heap.exhausted() {
            return Err(V8Error::HeapExhausted);
        }
        let LoadedShim { context, run_tick, finish_tick } = loaded?;
        let watchdog = Watchdog::new(isolate.thread_safe_handle());
        Ok(Self { context, run_tick, finish_tick, isolate, config, watchdog })
    }

    pub(crate) fn run(&mut self, input: TickInput) -> Result<TickReport, V8Error> {
        let snapshot_json = snapshot_json(&input.snapshot)?;
        let console_json = simd_json::to_string(&input.console)?;
        let tick_limit = cpu_tick_limit(input.cpu_bucket, self.config.cpu_limit);
        let wall_ms = self.config.timeout_ms;
        let slot = self.isolate.get_slot_mut::<V8HostSlot>().ok_or_else(no_slot)?;
        slot.rejections.clear();
        slot.active = Some(ActiveV8Tick {
            queue: IntentQueue::new(&input.snapshot),
            snapshot: input.snapshot,
            raw_memory: input.raw_memory,
            out: BotOutput::default(),
            inter_shard_memory: input.inter_shard_memory,
            updated_inter_shard_memory: None,
            segments: input.segments,
            foreign_segment: input.foreign_segment,
            terrains: input.terrains,
            cpu_limit: self.config.cpu_limit,
            cpu_bucket: input.cpu_bucket.max(0.0),
            tick_limit,
            halt_requested: false,
            html_log_indices: Vec::new(),
            console_results: Vec::new(),
            console_error: None,
            clock: ThreadClock::start(),
        });

        let heap = HeapGuard::enter(&self.isolate);
        let outcome = run_guarded(self, cpu_loop_timeout_ms(tick_limit), wall_ms, |st| {
            let run_tick = st.run_tick.clone();
            invoke_shim(st, &run_tick, &[&snapshot_json, &console_json])
        });
        let halted = self
            .isolate
            .get_slot::<V8HostSlot>()
            .and_then(|s| s.active.as_ref())
            .is_some_and(|a| a.halt_requested);
        let in_time = outcome != V8TickOutcome::TimedOut;
        let mut finish = if halted || heap.exhausted() {
            V8TickOutcome::Ok
        } else {
            run_guarded(self, FINISH_LIMIT_MS, wall_ms, |st| {
                let finish_tick = st.finish_tick.clone();
                match invoke_shim(st, &finish_tick, &[]) {
                    V8TickOutcome::Ok if in_time => {
                        unhandled_rejection(st).unwrap_or(V8TickOutcome::Ok)
                    }
                    failed => failed,
                }
            })
        };
        if !heap.exhausted() {
            check_memory_after_tick(self);
        }
        let exhausted = heap.exhausted();
        if exhausted {
            finish = V8TickOutcome::Exception(V8Error::HeapExhausted.to_string());
        }
        let slot = self.isolate.get_slot_mut::<V8HostSlot>().ok_or_else(no_slot)?;
        let spent = halted || exhausted || slot.uncounted_instance;
        let active = slot.active.take().ok_or_else(no_slot)?;
        let (cpu_used, compute_ms) = (active.billed_cpu(), active.compute_ms());
        Ok(TickReport {
            outcome,
            finish,
            halted,
            spent,
            cpu_used,
            compute_ms,
            accepted_intents: active.queue.count,
            intents: active.queue.accepted,
            global_intents: active.queue.global_accepted,
            output: active.out,
            inter_shard_memory: active.updated_inter_shard_memory,
            html_log_indices: active.html_log_indices,
            console_results: active.console_results,
            console_error: active.console_error,
        })
    }
}

fn no_slot() -> V8Error {
    V8Error::Runtime("the isolate lost its tick".to_owned())
}

/// Runs `f` under a watchdog and clears any pending termination before returning,
/// so a late watchdog fire cannot poison the next call.
fn run_guarded(
    state: &mut BotIsolate,
    cpu_ms: u64,
    wall_ms: u64,
    f: impl FnOnce(&mut BotIsolate) -> V8TickOutcome,
) -> V8TickOutcome {
    state.watchdog.start(cpu_ms, wall_ms);
    let outcome = f(state);
    state.watchdog.stop();
    state.isolate.cancel_terminate_execution();
    outcome
}

fn check_memory_after_tick(state: &mut BotIsolate) {
    {
        v8::scope!(let handle_scope, &mut state.isolate);
        let ctx = v8::Local::new(handle_scope, &state.context);
        check_memory(&mut v8::ContextScope::new(handle_scope, ctx));
    }
    state.isolate.cancel_terminate_execution();
}

struct LoadedShim {
    context: v8::Global<v8::Context>,
    run_tick: v8::Global<v8::Function>,
    finish_tick: v8::Global<v8::Function>,
}

fn load_context(
    isolate: &mut v8::OwnedIsolate,
    modules: &BTreeMap<String, JsModule>,
    code_timestamp: u64,
) -> Result<LoadedShim, V8Error> {
    v8::scope!(let handle_scope, isolate);
    let ctx = v8::Context::new(handle_scope, v8::ContextOptions::default());
    let scope = &mut v8::ContextScope::new(handle_scope, ctx);
    let host = v8::Object::new(scope);
    install_host_callbacks(scope, host);
    v8::tc_scope!(let tc, scope);
    eval_script(tc, LODASH_SOURCE, CompileOptions::NoCompileOptions)?;
    eval_script(
        tc,
        &format!("Object.assign(globalThis, {});", screeps_constants_json()),
        CompileOptions::NoCompileOptions,
    )?;
    // The first API call should not bill the bot for compiling the shim.
    let init = eval_script(tc, SHIM_SOURCE, CompileOptions::EagerCompile)?;
    let init = v8::Local::<v8::Function>::try_from(init)
        .map_err(|_| V8Error::Init("the shim is not a function".to_owned()))?;
    let code_timestamp = v8::Number::new(tc, code_timestamp as f64).into();
    let shim = call(tc, init, &[host.into(), code_timestamp])?
        .to_object(tc)
        .ok_or_else(|| V8Error::Init("the shim returned no functions".to_owned()))?;
    let register_text = shim_fn(tc, shim, "registerModule")?;
    let register_binary = shim_fn(tc, shim, "registerBinaryModule")?;
    for (name, entry) in modules {
        let key = new_string(tc, name)?.into();
        match entry {
            JsModule::Text(src) => {
                let src = new_string(tc, src)?.into();
                call(tc, register_text, &[key, src])?;
            }
            JsModule::Binary { binary } => {
                let bytes = new_byte_array(tc, name, binary)?.into();
                call(tc, register_binary, &[key, bytes])?;
            }
        }
    }
    let run_tick = shim_fn(tc, shim, "runTick")?;
    let finish_tick = shim_fn(tc, shim, "finishTick")?;
    Ok(LoadedShim {
        context: v8::Global::new(tc, ctx),
        run_tick: v8::Global::new(tc, run_tick),
        finish_tick: v8::Global::new(tc, finish_tick),
    })
}

fn invoke_shim(
    state: &mut BotIsolate,
    func: &v8::Global<v8::Function>,
    args: &[&str],
) -> V8TickOutcome {
    v8::scope!(let handle_scope, &mut state.isolate);
    let ctx = v8::Local::new(handle_scope, &state.context);
    let scope = &mut v8::ContextScope::new(handle_scope, ctx);
    v8::tc_scope!(let tc, scope);

    let func = v8::Local::new(tc, func);
    let mut call_args: Vec<v8::Local<'_, v8::Value>> = Vec::with_capacity(args.len());
    for arg in args {
        let Some(s) = v8::String::new(tc, arg) else {
            return V8TickOutcome::Exception("failed to allocate argument string".to_owned());
        };
        call_args.push(s.into());
    }
    let _ = func.call(tc, v8::undefined(tc).into(), &call_args);

    if tc.is_execution_terminating() {
        return V8TickOutcome::TimedOut;
    }
    if tc.has_caught() {
        return V8TickOutcome::Exception(extract_tc_error(tc));
    }
    V8TickOutcome::Ok
}

fn unhandled_rejection(state: &mut BotIsolate) -> Option<V8TickOutcome> {
    let slot = state.isolate.get_slot_mut::<V8HostSlot>()?;
    let (_, error) = std::mem::take(&mut slot.rejections).into_iter().next()?;
    v8::scope!(let handle_scope, &mut state.isolate);
    let ctx = v8::Local::new(handle_scope, &state.context);
    let scope = &mut v8::ContextScope::new(handle_scope, ctx);
    v8::tc_scope!(let tc, scope);
    let error = v8::Local::new(tc, error);
    tc.throw_exception(error);
    let text = extract_tc_error(tc);
    let is_over = tc.is_execution_terminating();
    Some(if is_over { V8TickOutcome::TimedOut } else { V8TickOutcome::Exception(text) })
}

type Scope<'p, 's, 'o, 'i> = v8::PinnedRef<'p, v8::TryCatch<'s, 'o, v8::HandleScope<'i>>>;

fn eval_script<'i>(
    tc: &Scope<'_, '_, 'i, '_>,
    source: &str,
    options: CompileOptions,
) -> Result<v8::Local<'i, v8::Value>, V8Error> {
    let mut source = Source::new(new_string(tc, source)?, None);
    let script = script_compiler::compile(tc, &mut source, options, NoCacheReason::NoReason)
        .ok_or_else(|| V8Error::Compile(extract_tc_error(tc)))?;
    script.run(tc).ok_or_else(|| V8Error::Runtime(extract_tc_error(tc)))
}

fn new_string<'i>(
    tc: &Scope<'_, '_, 'i, '_>,
    text: &str,
) -> Result<v8::Local<'i, v8::String>, V8Error> {
    v8::String::new(tc, text).ok_or_else(|| V8Error::Init("string alloc".to_owned()))
}

fn call<'i>(
    tc: &Scope<'_, '_, 'i, '_>,
    func: v8::Local<'_, v8::Function>,
    args: &[v8::Local<'_, v8::Value>],
) -> Result<v8::Local<'i, v8::Value>, V8Error> {
    let this = v8::undefined(tc).into();
    func.call(tc, this, args).ok_or_else(|| V8Error::Runtime(extract_tc_error(tc)))
}

fn shim_fn<'i>(
    tc: &Scope<'_, '_, 'i, '_>,
    shim: v8::Local<'_, v8::Object>,
    name: &str,
) -> Result<v8::Local<'i, v8::Function>, V8Error> {
    let key = new_string(tc, name)?;
    shim.get(tc, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .ok_or_else(|| V8Error::Init(format!("missing {name}")))
}

fn new_byte_array<'i>(
    tc: &Scope<'_, '_, 'i, '_>,
    name: &str,
    b64: &str,
) -> Result<v8::Local<'i, v8::Uint8Array>, V8Error> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let clean: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = STANDARD
        .decode(&clean)
        .map_err(|e| V8Error::Init(format!("invalid base64 in binary module `{name}`: {e}")))?;
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(tc, &store);
    v8::Uint8Array::new(tc, buffer, 0, len)
        .ok_or_else(|| V8Error::Init("alloc Uint8Array".to_owned()))
}

fn extract_tc_error(tc: &Scope<'_, '_, '_, '_>) -> String {
    if let Some(stack) = tc.stack_trace() {
        let s = stack.to_rust_string_lossy(tc);
        if !s.is_empty() {
            return capped_error(s);
        }
    }
    tc.exception()
        .map_or_else(|| "unknown v8 error".to_owned(), |e| capped_error(e.to_rust_string_lossy(tc)))
}
