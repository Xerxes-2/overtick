use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use overtick_engine::CpuDeadline;

use crate::memory::check_limits;

const CHECK_EVERY: Duration = Duration::from_millis(5);

thread_local! {
    static PENDING: RefCell<Arc<AtomicBool>> = RefCell::default();
    static DEADLINE: Cell<Option<CpuDeadline>> = const { Cell::new(None) };
}

/// Terminates the isolate that runs on this thread once it used `cpu_ms`, or after `wall_ms`,
/// or when it holds too much memory.
pub(crate) struct Watchdog {
    /// Sent at the start and at the end of each run.
    toggle: mpsc::Sender<()>,
    pending: Arc<AtomicBool>,
}

impl Watchdog {
    pub(crate) fn new(isolate: v8::IsolateHandle) -> Self {
        let pending = Arc::new(AtomicBool::new(false));
        let (toggle, toggled) = mpsc::channel();
        let is_pending = Arc::clone(&pending);
        thread::spawn(move || {
            while toggled.recv().is_ok() {
                while toggled.recv_timeout(CHECK_EVERY) == Err(RecvTimeoutError::Timeout) {
                    // V8 runs interrupts until none is left, so a check slower than
                    // `CHECK_EVERY` would never let the bot go on.
                    if !is_pending.swap(true, Ordering::Relaxed) {
                        isolate.request_interrupt(check_limits, std::ptr::null_mut());
                    }
                }
            }
        });
        Self { toggle, pending }
    }

    pub(crate) fn start(&self, cpu_ms: u64, wall_ms: u64) {
        DEADLINE.set(Some(CpuDeadline::start(cpu_ms, wall_ms)));
        PENDING.set(Arc::clone(&self.pending));
        let _ = self.toggle.send(());
    }

    pub(crate) fn stop(&self) {
        DEADLINE.set(None);
        let _ = self.toggle.send(());
    }
}

pub(crate) fn deadline_passed() -> bool {
    DEADLINE.get().is_some_and(|deadline| deadline.passed())
}

pub(crate) fn check_done() {
    PENDING.with_borrow(|pending| pending.store(false, Ordering::Relaxed));
}
