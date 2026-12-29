//! Port of apps/daemon/src/agent-host/adapters/event-queue.ts
//!
//! An adapter's single event stream (`events`): Codex's, Claude's and Antigravity's. A Claude session's prompt is one too.
//!
//! `AgentAdapter::events` has exactly **one** consumer, the host's ingestion, so this is a plain FIFO rather than a
//! broadcast. Its cap matters: ingestion batches and a wedged consumer must cost a bounded amount of memory, not the host.
//!
//! Dropping from the FRONT rather than refusing at the back is deliberate: the newest events are the ones the UI needs, and a drop is reported
//! so the adapter can log it.
use async_trait::async_trait;
use orq_agent_host_boxes_1::agent_host::adapter::RuntimeEventStream;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::{Deferred, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// [`AsyncEventQueue::new`]'s options.
#[derive(Clone)]
pub struct EventQueueOptions {
    /// How many values wait for the consumer before the oldest are dropped; 10,000 by default.
    pub max_buffered: usize,
    /// Told how many of the oldest values a push over the cap dropped.
    pub on_drop: Option<Rc<dyn Fn(usize)>>,
}
impl Default for EventQueueOptions {
    fn default() -> Self {
        Self { max_buffered: 10_000, on_drop: None }
    }
}
impl EventQueueOptions {
    /// `{ onDrop }`.
    pub fn on_drop(f: impl Fn(usize) + 'static) -> Self {
        Self { on_drop: Some(Rc::new(f)), ..Self::default() }
    }
}

/// One parked `next()`. A push hands it the value, which then does not count towards the cap; a `next()` dropped with a value it never
/// answered puts it back at the front, so none is lost.
struct Waiter<T> {
    value: RefCell<Option<T>>,
    /// Settled by the push that filled `value`, or by the close.
    ready: Deferred<()>,
}

/// A parked `next()` for as long as its future lives.
struct Parked<'a, T> {
    queue: &'a AsyncEventQueue<T>,
    waiter: Rc<Waiter<T>>,
}
impl<T> Drop for Parked<'_, T> {
    fn drop(&mut self) {
        self.queue.waiters.borrow_mut().retain(|waiter| !Rc::ptr_eq(waiter, &self.waiter));
        if let Some(value) = self.waiter.value.take() {
            self.queue.buffer.borrow_mut().push_front(value);
        }
    }
}

/// The FIFO. Shared as `Rc<AsyncEventQueue<T>>`; one of [`RuntimeEvent`]s is an adapter's [`RuntimeEventStream`].
pub struct AsyncEventQueue<T> {
    buffer: RefCell<VecDeque<T>>,
    waiters: RefCell<VecDeque<Rc<Waiter<T>>>>,
    max_buffered: usize,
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
        Self { buffer: RefCell::default(), waiters: RefCell::default(), max_buffered: options.max_buffered, on_drop: options.on_drop, closed: Cell::new(false) }
    }

    /// Hand `value` to the longest-parked `next()`, else buffer it, dropping the oldest over the cap. Ignored once closed.
    pub fn push(&self, value: T) {
        if self.closed.get() {
            return;
        }
        let waiter = self.waiters.borrow_mut().pop_front();
        if let Some(waiter) = waiter {
            waiter.value.replace(Some(value));
            waiter.ready.resolve(());
            return;
        }
        let dropped: Vec<T> = {
            let mut buffer = self.buffer.borrow_mut();
            buffer.push_back(value);
            let over = buffer.len().saturating_sub(self.max_buffered);
            buffer.drain(..over).collect()
        };
        if !dropped.is_empty()
            && let Some(on_drop) = &self.on_drop
        {
            on_drop(dropped.len());
        }
    }

    /// Stop accepting values and release every waiter; what is buffered is still read. Idempotent. The TS iterator's `return()` too.
    pub fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        for waiter in self.waiters.take() {
            waiter.ready.resolve(());
        }
    }

    /// The next value, `None` once the queue is closed and read empty. A call whose future is dropped loses no value. TS's `next()` parks at
    /// the call: `rt::spawn` it where that matters.
    pub async fn next(&self) -> Option<T> {
        let buffered = self.buffer.borrow_mut().pop_front();
        if buffered.is_some() || self.closed.get() {
            return buffered;
        }
        let parked = Parked { queue: self, waiter: Rc::new(Waiter { value: RefCell::new(None), ready: Deferred::new() }) };
        self.waiters.borrow_mut().push_back(parked.waiter.clone());
        parked.waiter.ready.promise().await;
        parked.waiter.value.take()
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

#[cfg(test)]
#[path = "event_queue_test.rs"]
mod event_queue_test;
