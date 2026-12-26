//! Port of apps/daemon/src/agent-host/adapters/opencode/util.ts
//! Promise utilities for the OpenCode runtime.
use rt::Result;
use rt::abort::AbortSignal;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// `{ promise, resolve }`: `promise()` and `resolve(value)`, clonable.
pub use rt::promise::Deferred;

/// A promise with its `resolve` in hand.
pub fn deferred<T: Clone>() -> Deferred<T> {
    Deferred::new()
}

/// One-permit semaphore, FIFO. The prompt path takes it; so do compact and rollback.
#[derive(Default)]
pub struct Mutex {
    state: Rc<MutexState>,
}

#[derive(Default)]
struct MutexState {
    /// The gate of the last caller, which the next one waits for; `None` before the first.
    tail: RefCell<Option<Deferred<()>>>,
    /// Callers holding or queued for the permit.
    pending: Cell<usize>,
}

impl Mutex {
    /// An idle one.
    pub fn new() -> Self {
        Self::default()
    }

    /// True from the moment `run` is called until its work (and every queued one) settles.
    pub fn busy(&self) -> bool {
        self.state.pending.get() > 0
    }

    /// Runs `work` once every earlier caller's has settled. The place in the queue is taken by the CALL, not by the first poll, and is
    /// given up when the work settles or the returned future is dropped (`rt::spawn` it when the work has to finish). The future does
    /// not borrow the mutex. `T` is a `Result` for work that can fail: a failure releases the permit too.
    pub fn run<T, W, F>(&self, work: W) -> impl Future<Output = T> + use<T, W, F>
    where
        W: FnOnce() -> F,
        F: Future<Output = T>,
    {
        let _ = &work;
        async move {
            let _ = work;
            todo!()
        }
    }
}

/// A sleep that resolves early (not rejects) when the host is shutting down.
pub async fn delay(ms: i64, signal: Option<&AbortSignal>) {
    todo!()
}

/// Run `work` over `items` with at most `limit` in flight (at least one). Never rejects: a failed item is dropped. The first `limit`
/// items start, in order, on the first poll.
pub async fn for_each_limited<T, W, F>(items: impl IntoIterator<Item = T>, limit: usize, work: W)
where
    W: Fn(T) -> F,
    F: Future<Output = Result<()>>,
{
    todo!()
}

/// `min(base · 2^attempt, cap)`, without overflowing for any attempt.
pub fn backoff_ms(attempt: i64, base: i64, cap: i64) -> i64 {
    todo!()
}
