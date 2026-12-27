//! Port of apps/daemon/src/agent-host/adapters/opencode/util.ts
//! Promise utilities for the OpenCode runtime.
use futures::stream::{self, StreamExt};
use rt::Result;
use rt::abort::AbortSignal;
use rt::time::{sleep, timeout};
use std::cell::RefCell;
use std::collections::VecDeque;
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
    queue: Rc<Queue>,
}

/// One gate for each caller, the first one's open: it holds the permit.
#[derive(Default)]
struct Queue(RefCell<VecDeque<Deferred<()>>>);

/// A caller's place in the queue, left when dropped.
struct Place {
    queue: Rc<Queue>,
    gate: Deferred<()>,
}

impl Place {
    fn take(queue: Rc<Queue>) -> Self {
        let gate = Deferred::new();
        let mut waiting = queue.0.borrow_mut();
        if waiting.is_empty() {
            gate.resolve(());
        }
        waiting.push_back(gate.clone());
        drop(waiting);
        Self { queue, gate }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let next = {
            let mut waiting = self.queue.0.borrow_mut();
            waiting.retain(|gate| !gate.promise().ptr_eq(&self.gate.promise()));
            waiting.front().cloned()
        };
        // Already open when a caller behind the holder gave up.
        if let Some(next) = next {
            next.resolve(());
        }
    }
}

impl Mutex {
    /// An idle one.
    pub fn new() -> Self {
        Self::default()
    }

    /// True from the moment `run` is called until its work (and every queued one) settles.
    pub fn busy(&self) -> bool {
        !self.queue.0.borrow().is_empty()
    }

    /// Runs `work` once every earlier caller's has settled. The place in the queue is taken by the CALL, not by the first poll, and is
    /// given up when the work settles or the returned future is dropped (`rt::spawn` it when the work has to finish). The future does
    /// not borrow the mutex. `T` is a `Result` for work that can fail: a failure releases the permit too.
    pub fn run<T, W, F>(&self, work: W) -> impl Future<Output = T> + use<T, W, F>
    where
        W: FnOnce() -> F,
        F: Future<Output = T>,
    {
        let place = Place::take(self.queue.clone());
        async move {
            place.gate.promise().await;
            let result = work().await;
            drop(place);
            result
        }
    }
}

/// A sleep that resolves early (not rejects) when the host is shutting down.
pub async fn delay(ms: i64, signal: Option<&AbortSignal>) {
    match signal {
        Some(signal) => {
            timeout(ms, signal.wait()).await;
        }
        None => sleep(ms).await,
    }
}

/// Run `work` over `items` with at most `limit` in flight (at least one). Never rejects: a failed item is dropped. The first `limit`
/// items start, in order, on the first poll.
pub async fn for_each_limited<T, W, F>(items: impl IntoIterator<Item = T>, limit: usize, work: W)
where
    W: Fn(T) -> F,
    F: Future<Output = Result<()>>,
{
    let work = &work;
    stream::iter(items)
        .for_each_concurrent(limit.max(1), |item| async move {
            let _ = work(item).await;
        })
        .await;
}

/// `min(base · 2^attempt, cap)`, without overflowing for any attempt.
pub fn backoff_ms(attempt: i64, base: i64, cap: i64) -> i64 {
    (base as f64 * 2f64.powf(attempt as f64)).min(cap as f64) as i64
}

#[cfg(test)]
#[path = "util_test.rs"]
mod util_test;
