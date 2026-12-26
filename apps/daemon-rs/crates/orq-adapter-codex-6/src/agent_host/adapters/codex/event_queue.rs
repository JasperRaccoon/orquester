//! Port of apps/daemon/src/agent-host/adapters/codex/event-queue.ts
//!
//! Codex adapter: the adapter's single event stream (spec §4.1 `events`).
//!
//! `AgentAdapter::events` has exactly **one** consumer, the host's ingestion, so this is a plain unbounded-but-capped FIFO rather than a
//! broadcast. The cap matters: ingestion batches (§5.6) and a wedged consumer must cost a bounded amount of memory, not the host.
//!
//! Dropping from the FRONT rather than refusing at the back is deliberate: the newest events are the ones the UI needs, and a drop is reported
//! so the adapter can emit a `runtime.warning` about it.
use async_trait::async_trait;
use orq_agent_host_boxes_1::agent_host::adapter::RuntimeEventStream;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::{Deferred, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// The most values that wait for the consumer.
const MAX_BUFFERED: usize = 10_000;

/// [`AsyncEventQueue::new`]'s options.
#[derive(Clone, Default)]
pub struct EventQueueOptions {
    /// Told how many of the oldest values a push over the cap dropped.
    pub on_drop: Option<Rc<dyn Fn(usize)>>,
}
impl EventQueueOptions {
    /// `{ onDrop }`.
    pub fn on_drop(f: impl Fn(usize) + 'static) -> Self {
        Self { on_drop: Some(Rc::new(f)) }
    }
}

/// One parked `next()`. A push hands it the value, which then does not count towards the cap; a `next()` dropped with a value it never
/// answered puts it back at the front, so none is lost.
struct Waiter<T> {
    value: RefCell<Option<T>>,
    /// Settled by the push that filled `value`, or by the close.
    ready: Deferred<()>,
}

/// The FIFO. Shared as `Rc<AsyncEventQueue<T>>`; one of [`RuntimeEvent`]s is an adapter's [`RuntimeEventStream`].
pub struct AsyncEventQueue<T> {
    buffer: RefCell<VecDeque<T>>,
    waiters: RefCell<VecDeque<Rc<Waiter<T>>>>,
    on_drop: Option<Rc<dyn Fn(usize)>>,
    closed: Cell<bool>,
}
impl<T> Default for AsyncEventQueue<T> {
    fn default() -> Self {
        Self::new(EventQueueOptions::default())
    }
}
impl<T> AsyncEventQueue<T> {
    /// An open, empty queue.
    pub fn new(options: EventQueueOptions) -> Self {
        Self { buffer: RefCell::default(), waiters: RefCell::default(), on_drop: options.on_drop, closed: Cell::new(false) }
    }

    /// Hand `value` to the longest-parked `next()`, else buffer it, dropping the oldest over the cap. Ignored once closed.
    pub fn push(&self, value: T) {
        todo!()
    }

    /// Stop accepting values and release every waiter; what is buffered is still read. Idempotent. The TS iterator's `return()` too.
    pub fn close(&self) {
        todo!()
    }

    /// The next value, `None` once the queue is closed and read empty. A call whose future is dropped loses no value. TS's `next()` parks at
    /// the call: `rt::spawn` it where that matters.
    pub async fn next(&self) -> Option<T> {
        todo!()
    }
}
#[async_trait(?Send)]
impl RuntimeEventStream for AsyncEventQueue<RuntimeEvent> {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        Ok(AsyncEventQueue::next(self).await)
    }
    fn return_(&self) {
        self.close();
    }
}
