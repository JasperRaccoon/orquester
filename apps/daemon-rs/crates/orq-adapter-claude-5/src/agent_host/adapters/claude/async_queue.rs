//! Port of apps/daemon/src/agent-host/adapters/claude/async-queue.ts
//!
//! The adapter event stream and the deferred promises used by its SDK session.
use async_trait::async_trait;
use orq_agent_host_boxes_1::agent_host::adapter::RuntimeEventStream;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::Result;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// A promise with its resolver exposed. A clone settles the same one.
pub use rt::Deferred;

/// A fresh, unsettled [`Deferred`].
pub fn create_deferred<T: Clone>() -> Deferred<T> {
    Deferred::new()
}

/// An unbounded queue read as a stream: closing it ends the stream once what it holds was read.
pub struct AsyncEventQueue<T> {
    items: RefCell<VecDeque<T>>,
    /// The readers waiting for an item. An item stays in `items` until a reader takes it, so a dropped reader loses none.
    waiters: RefCell<Vec<Deferred<()>>>,
    closed: Cell<bool>,
}

impl<T> Default for AsyncEventQueue<T> {
    fn default() -> Self {
        Self { items: RefCell::default(), waiters: RefCell::default(), closed: Cell::new(false) }
    }
}

impl<T> AsyncEventQueue<T> {
    /// `new AsyncEventQueue()`: empty and open.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an item; nothing once closed.
    pub fn push(&self, item: T) {
        if self.closed.get() {
            return;
        }
        self.items.borrow_mut().push_back(item);
        self.wake();
    }

    /// [`Self::push`] for each item, in order.
    pub fn push_all(&self, items: impl IntoIterator<Item = T>) {
        for item in items {
            self.push(item);
        }
    }

    /// Ends the stream after the items it holds. Idempotent.
    pub fn close(&self) {
        if !self.closed.replace(true) {
            self.wake();
        }
    }

    /// The iterator's `next()`: the next item, `None` at the end. A call whose future is dropped loses no item.
    pub async fn next(&self) -> Option<T> {
        loop {
            let item = self.items.borrow_mut().pop_front();
            if item.is_some() || self.closed.get() {
                return item;
            }
            let waiter = Deferred::new();
            self.waiters.borrow_mut().push(waiter.clone());
            waiter.promise().await;
        }
    }

    fn wake(&self) {
        let waiters = self.waiters.take();
        for waiter in waiters {
            waiter.resolve(());
        }
    }
}

/// The adapter's canonical event stream. A consumer that breaks out of its loop does not close the queue.
#[async_trait(?Send)]
impl RuntimeEventStream for AsyncEventQueue<RuntimeEvent> {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        Ok(AsyncEventQueue::next(self).await)
    }
}
