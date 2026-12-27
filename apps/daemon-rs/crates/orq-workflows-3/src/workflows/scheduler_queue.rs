//! Port of apps/daemon/src/workflows/scheduler-queue.ts
//!
//! The engine's global concurrency caps (spec §3.4, §5.9): a FIFO slot pool per resource (agent blocks, sandbox processes). Pure and
//! synchronous apart from the promise a waiter gets; no timers.
use rt::abort::AbortSignal;
use rt::{Deferred, ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// The signal aborted before a slot was free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotAbortedError;
impl ErrorClass for SlotAbortedError {
    fn name(&self) -> Cow<'static, str> {
        "SlotAbortedError".into()
    }
    fn message(&self) -> String {
        "Aborted while waiting for a free slot.".into()
    }
}

/// Gives the slot back; again is harmless. Dropping it keeps the slot, as in TS.
pub type SlotRelease = Rc<dyn Fn()>;

/// [`SlotPool::acquire`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcquireOptions {
    /// Take a slot at once even past the cap: for work that is already running (a resumed process) and cannot wait.
    pub force: bool,
}

/// One in the queue. Shared with its abort listener.
struct SlotWaiter {
    granted: Deferred<Result<SlotRelease>>,
    signal: AbortSignal,
    /// Its abort listener's id.
    on_abort: Cell<Option<u64>>,
}

/// A FIFO pool of slots.
pub struct SlotPool {
    cap: usize,
    held: Cell<usize>,
    queue: RefCell<VecDeque<Rc<SlotWaiter>>>,
}

/// A pool of `size` slots, at least one.
pub fn create_slot_pool(size: usize) -> Rc<SlotPool> {
    Rc::new(SlotPool { cap: size.max(1), held: Cell::new(0), queue: RefCell::default() })
}

impl SlotPool {
    /// A slot, FIFO behind earlier waiters: taken or queued by this call, awaited or not. Fails with [`SlotAbortedError`] when `signal`
    /// aborts first.
    pub fn acquire(self: &Rc<Self>, signal: &AbortSignal, opts: AcquireOptions) -> Promise<Result<SlotRelease>> {
        if signal.aborted() {
            return Promise::resolved(Err(SlotAbortedError.into()));
        }
        if opts.force || (self.held.get() < self.cap && self.queue.borrow().is_empty()) {
            self.held.set(self.held.get() + 1);
            return Promise::resolved(Ok(self.make_release()));
        }
        let entry = Rc::new(SlotWaiter { granted: Deferred::new(), signal: signal.clone(), on_abort: Cell::new(None) });
        let granted = entry.granted.promise();
        self.queue.borrow_mut().push_back(entry.clone());
        let (pool, waiter) = (self.clone(), entry.clone());
        entry.on_abort.set(Some(signal.on_abort(move |_| {
            pool.queue.borrow_mut().retain(|other| !Rc::ptr_eq(other, &waiter));
            waiter.granted.reject(SlotAbortedError.into());
        })));
        granted
    }

    fn make_release(self: &Rc<Self>) -> SlotRelease {
        let (pool, released) = (self.clone(), Cell::new(false));
        Rc::new(move || {
            if released.replace(true) {
                return;
            }
            pool.held.set(pool.held.get().saturating_sub(1));
            pool.drain();
        })
    }

    fn drain(self: &Rc<Self>) {
        while self.held.get() < self.cap {
            let next = self.queue.borrow_mut().pop_front();
            let Some(next) = next else { return };
            if let Some(id) = next.on_abort.take() {
                next.signal.off(id);
            }
            self.held.set(self.held.get() + 1);
            next.granted.resolve(Ok(self.make_release()));
        }
    }
}

#[cfg(test)]
#[path = "scheduler_queue_test.rs"]
mod scheduler_queue_test;
