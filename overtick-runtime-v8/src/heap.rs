use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
};

/// Lets the allocation in flight finish: V8 aborts the process if it still does not fit.
const UNWIND_HEADROOM_BYTES: usize = 4 << 30;

// V8 calls back on the isolate's own thread; its `data` pointer would need `unsafe` to read.
thread_local! {
    static RUNNING: RefCell<Option<v8::IsolateHandle>> = const { RefCell::new(None) };
    static EXHAUSTED: Cell<bool> = const { Cell::new(false) };
    static RAISED_FROM: Cell<Option<usize>> = const { Cell::new(None) };
}

/// While alive, an isolate reaching its heap limit is terminated instead of aborting the process.
pub(crate) struct HeapGuard;

impl HeapGuard {
    pub(crate) fn enter(isolate: &v8::Isolate) -> Self {
        EXHAUSTED.set(false);
        RUNNING.set(Some(isolate.thread_safe_handle()));
        Self
    }

    pub(crate) fn exhausted(&self) -> bool {
        EXHAUSTED.get()
    }
}

impl Drop for HeapGuard {
    fn drop(&mut self) {
        RUNNING.set(None);
    }
}

pub(crate) fn exhaust() {
    EXHAUSTED.set(true);
    RUNNING.with_borrow(|running| {
        if let Some(isolate) = running {
            isolate.terminate_execution();
        }
    });
}

/// Takes the headroom of [`near_heap_limit`] back from an isolate that lives on: V8 would collect its
/// garbage too late, and `check_memory` then has to within a tick.
pub(crate) fn restore_limit(isolate: &mut v8::Isolate) {
    if let Some(limit) = RAISED_FROM.take() {
        isolate.remove_near_heap_limit_callback(near_heap_limit, limit);
        isolate.add_near_heap_limit_callback(near_heap_limit, std::ptr::null_mut());
    }
}

pub(crate) extern "C" fn near_heap_limit(
    _data: *mut c_void,
    current_limit: usize,
    initial_limit: usize,
) -> usize {
    exhaust();
    RAISED_FROM.set(Some(initial_limit));
    current_limit.saturating_add(UNWIND_HEADROOM_BYTES)
}
