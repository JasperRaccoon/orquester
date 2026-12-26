//! Port of apps/daemon/src/agent-host/adapters/claude/prompt-queue.ts
//!
//! Claude adapter: the long-lived streaming input (spec §4.5).
//!
//! One unbounded queue per session becomes the SDK prompt. `send_turn` only offers onto it and `query()` is never re-made per turn, which is
//! what makes steering (§4.1) an injection into the running loop rather than a second turn.
//!
//! Closing the queue ends the stream, which is how a session's input is shut without touching the query, **never** by breaking out of the
//! message loop, which would close the query and kill the CLI (fixtures/claude README, "Breaking out of `for await (… of query)`").
use super::async_queue::{Deferred, create_deferred};
use claude_sdk::SDKUserMessage;
use futures::Stream;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// A session's prompt. Used as `Rc<PromptQueue>`; read by one stream.
#[derive(Default)]
pub struct PromptQueue {
    items: RefCell<VecDeque<SDKUserMessage>>,
    waiter: RefCell<Option<Deferred<()>>>,
    closed: Cell<bool>,
}

impl PromptQueue {
    /// `new PromptQueue()`: empty and open.
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    /// Offers a message; nothing once closed.
    pub fn push(&self, message: SDKUserMessage) {
        if self.closed.get() {
            return;
        }
        self.items.borrow_mut().push_back(message);
        self.wake();
    }

    /// Ends the stream after the messages it holds. Idempotent.
    pub fn close(&self) {
        if !self.closed.replace(true) {
            self.wake();
        }
    }

    /// The queue as the SDK prompt reads it (`Prompt::stream(queue.messages())`).
    pub fn messages(self: &Rc<Self>) -> impl Stream<Item = SDKUserMessage> + use<> {
        futures::stream::unfold(self.clone(), |queue| async move {
            loop {
                let next = queue.items.borrow_mut().pop_front();
                if let Some(message) = next {
                    return Some((message, queue));
                }
                if queue.closed.get() {
                    return None;
                }
                let waiter = create_deferred::<()>();
                queue.waiter.replace(Some(waiter.clone()));
                waiter.promise().await;
            }
        })
    }

    fn wake(&self) {
        let waiter = self.waiter.take();
        if let Some(waiter) = waiter {
            waiter.resolve(());
        }
    }
}
