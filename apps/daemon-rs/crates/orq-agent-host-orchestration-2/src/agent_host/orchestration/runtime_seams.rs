//! Port of apps/daemon/src/agent-host/orchestration/runtime-seams.ts
//!
//! Agent host: the small deterministic seams the orchestration is built on (spec §9: "Anything that reads a clock or a git repository is
//! pinned").
//!
//! [`Clock`] and [`IdGen`] are declared by `adapter`; this module carries the production implementations plus the two tiny primitives every
//! serial path uses. Keeping them here means a test can drive the whole orchestration without a timer.
use rt::crypto::random_uuid;
use rt::date::Date;
use rt::promise::after_microtasks;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

pub use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};

/// The real clock; [`system_clock`] hands it out as the seam.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Date {
        Date::now()
    }
    fn now_iso(&self) -> String {
        rt::date::now_iso()
    }
}

/// TS's `systemClock`.
pub fn system_clock() -> Rc<dyn Clock> {
    Rc::new(SystemClock)
}

/// Random UUIDs; [`system_id_gen`] hands it out as the seam.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemIdGen;

impl IdGen for SystemIdGen {
    fn event_id(&self) -> String {
        format!("evt-{}", random_uuid())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", random_uuid())
    }
    fn uuid(&self) -> String {
        random_uuid()
    }
}

/// TS's `systemIdGen`.
pub fn system_id_gen() -> Rc<dyn IdGen> {
    Rc::new(SystemIdGen)
}

/// A promise plus its settlers: the readiness gate and every hand-off use it. `resolve(Ok(value))`, `reject(error)`, `promise()`; the first
/// settle wins, and a rejection nobody awaits is harmless.
pub type Deferred<T = ()> = rt::Deferred<Result<T>>;

/// A [`Deferred`] nobody has settled.
pub fn create_deferred<T: Clone>() -> Deferred<T> {
    Deferred::new()
}

/// One task at a time, in arrival order. This is the §3.1 per-thread lock: a `/turn` that arrives during a restart or an interrupt
/// **waits** rather than racing, and it is never rejected for it.
///
/// Deliberately per thread rather than global (differs from T3's single `OrchestrationEngine` worker fiber): one slow provider must not
/// stall every other tab.
///
/// A clone is the same queue.
#[derive(Clone)]
pub struct SerialQueue {
    /// Settles when the last task queued has finished, whatever its outcome.
    tail: Rc<RefCell<Promise<()>>>,
}

/// An empty queue.
pub fn create_serial_queue() -> SerialQueue {
    SerialQueue { tail: Rc::new(RefCell::new(Promise::resolved(()))) }
}

impl SerialQueue {
    /// Queues `task`: its place is taken when this returns, and it runs to its end whether or not the promise is awaited. As in TS
    /// (`tail.then(task)`), `task` is never called on the caller's stack, even on an empty queue. A failure is the promise's alone; the
    /// next task runs regardless.
    pub fn run<T, F>(&self, task: impl FnOnce() -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let previous = self.tail.borrow().clone();
        let result = rt::spawn(async move {
            // `then` never calls back on the caller's stack, a settled tail included.
            after_microtasks(1).await;
            previous.await;
            task().await
        });
        let finished = result.clone();
        *self.tail.borrow_mut() = rt::spawn(async move {
            let _ = finished.await;
        });
        result
    }

    /// Resolves when the queue is empty and the running task has finished (§9), tasks queued by tasks included.
    pub fn drain(&self) -> Promise<()> {
        let queue = self.clone();
        rt::spawn(async move {
            // Tasks queued by tasks: keep draining until the tail stops moving.
            let mut previous: Option<Promise<()>> = None;
            loop {
                let tail = queue.tail.borrow().clone();
                if previous.as_ref().is_some_and(|seen| seen.ptr_eq(&tail)) {
                    return;
                }
                previous = Some(tail.clone());
                // Awaiting a settled promise yields too: a task queued right after this call is still waited for.
                after_microtasks(1).await;
                tail.await;
            }
        })
    }
}

#[cfg(test)]
#[path = "runtime_seams_test.rs"]
mod runtime_seams_test;
