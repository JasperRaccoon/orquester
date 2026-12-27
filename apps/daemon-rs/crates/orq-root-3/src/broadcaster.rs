//! Port of apps/daemon/src/broadcaster.ts
use orq_api_5::api_pkg::EventMessage;
use rt::json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// One `/events` client.
pub trait Sink {
    /// An error drops the sink from the broadcaster (TS: `send` throws).
    fn send(&self, data: &str) -> rt::Result<()>;
}

/// A [`Sink`] of one function: TS's `{ send: (data) => … }`. Keep the `Rc` to [`Broadcaster::remove`] it.
pub fn sink(send: impl Fn(&str) -> rt::Result<()> + 'static) -> Rc<dyn Sink> {
    struct FnSink<F>(F);
    impl<F: Fn(&str) -> rt::Result<()>> Sink for FnSink<F> {
        fn send(&self, data: &str) -> rt::Result<()> {
            (self.0)(data)
        }
    }
    Rc::new(FnSink(send))
}

/// `Pick<Broadcaster, "publish">`: what a service that announces its changes takes, as `Rc<dyn EventPublisher>`.
pub trait EventPublisher {
    /// See [`Broadcaster::publish`].
    fn publish(&self, channel: &str, r#type: &str, payload: Value);
}

/// Fan-out for daemon events to every connected `/events` client, so multiple clients (or reconnects) stay in sync on session
/// lifecycle changes. Shared as `Rc<Broadcaster>`.
#[derive(Default)]
pub struct Broadcaster {
    /// A set by identity, in insertion order.
    sinks: RefCell<Vec<Rc<dyn Sink>>>,
}

impl Broadcaster {
    /// No client yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a client; adding the same `Rc` again changes nothing.
    pub fn add(&self, sink: Rc<dyn Sink>) {
        let mut sinks = self.sinks.borrow_mut();
        if !sinks.iter().any(|known| Rc::ptr_eq(known, &sink)) {
            sinks.push(sink);
        }
    }

    /// Removes the client added with this very `Rc`.
    pub fn remove(&self, sink: &Rc<dyn Sink>) {
        self.sinks.borrow_mut().retain(|known| !Rc::ptr_eq(known, sink));
    }

    /// Sends an `EventMessage` (a new id, stamped now) to every client, in the order they were added.
    pub fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        let event = EventMessage {
            id: rt::crypto::random_uuid(),
            channel: channel.to_owned(),
            r#type: r#type.to_owned(),
            created_at: rt::date::now_iso(),
            payload,
        };
        let data = rt::json::stringify(&event);
        // As a JS Set iterates: a sink removed meanwhile is not called, one added meanwhile is.
        let mut called: Vec<Rc<dyn Sink>> = Vec::new();
        loop {
            let next = self.sinks.borrow().iter().find(|sink| !called.iter().any(|done| Rc::ptr_eq(done, sink))).cloned();
            let Some(sink) = next else { return };
            called.push(sink.clone());
            if sink.send(&data).is_err() {
                self.remove(&sink);
            }
        }
    }
}

impl EventPublisher for Broadcaster {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        Broadcaster::publish(self, channel, r#type, payload)
    }
}
