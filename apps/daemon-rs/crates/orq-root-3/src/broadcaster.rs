//! Port of apps/daemon/src/broadcaster.ts
use orq_api_5::api_pkg::{EventMessage, EventsHelloPayload, EventsPosition};
use rt::json::Value;
use rt::{num, str16};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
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

/// What is kept for a client that reconnects: the latest events, up to this many and this much text (UTF-16 units).
const REPLAY_MAX_EVENTS: usize = 2000;
const REPLAY_MAX_CHARS: usize = 4 * 1024 * 1024;

/// The latest events, consecutive, ending at the last one published.
#[derive(Default)]
struct Replay {
    events: VecDeque<Rc<str>>,
    chars: usize,
}

/// What [`Broadcaster::resume`] answers.
pub struct Resumed {
    pub hello: EventsHelloPayload,
    pub missed: Vec<Rc<str>>,
}

/// Fan-out for daemon events to every connected `/events` client, so multiple clients (or reconnects) stay in sync on session
/// lifecycle changes. Events are numbered, and the recent ones kept, so a client whose stream dropped for a moment gets what it missed
/// instead of loading everything again ([`Broadcaster::resume`]). Shared as `Rc<Broadcaster>`.
pub struct Broadcaster {
    /// A set by identity, in insertion order.
    sinks: RefCell<Vec<Rc<dyn Sink>>>,
    /// Names this numbering: another daemon process starts over at 1.
    epoch: String,
    seq: Cell<i64>,
    recent: RefCell<Replay>,
}

impl Default for Broadcaster {
    fn default() -> Self {
        Self { sinks: RefCell::default(), epoch: rt::crypto::random_uuid(), seq: Cell::new(0), recent: RefCell::default() }
    }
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

    /// The numbering and its last event.
    pub fn position(&self) -> EventsPosition {
        EventsPosition { epoch: self.epoch.clone(), seq: self.seq.get() }
    }

    /// What a client that last saw event `after` of `epoch` is told first, and the events it missed.
    pub fn resume(&self, after: f64, epoch: Option<&str>) -> Resumed {
        let recent = self.recent.borrow();
        let kept = recent.events.len();
        let count = num::safe_int(after).filter(|_| epoch == Some(self.epoch.as_str())).map(|after| self.seq.get() - after);
        let first = count.and_then(|count| usize::try_from(count).ok()).and_then(|count| kept.checked_sub(count));
        let EventsPosition { epoch, seq } = self.position();
        Resumed {
            hello: EventsHelloPayload { epoch, seq, resumed: first.is_some() },
            missed: first.map(|first| recent.events.range(first..).cloned().collect()).unwrap_or_default(),
        }
    }

    /// Keeps `data` for [`Self::resume`], and lets go of the oldest events past the limits.
    fn keep(&self, data: Rc<str>) {
        let mut recent = self.recent.borrow_mut();
        recent.chars += str16::len(&data);
        recent.events.push_back(data);
        while recent.events.len() > REPLAY_MAX_EVENTS || recent.chars > REPLAY_MAX_CHARS {
            let Some(oldest) = recent.events.pop_front() else { return };
            recent.chars -= str16::len(&oldest);
        }
    }

    /// Sends an `EventMessage` (a new id, the next number, stamped now) to every client, in the order they were added.
    pub fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let event = EventMessage {
            id: rt::crypto::random_uuid(),
            channel: channel.to_owned(),
            r#type: r#type.to_owned(),
            created_at: rt::date::now_iso(),
            payload,
            seq: Some(seq),
        };
        let data: Rc<str> = rt::json::stringify(&event).into();
        self.keep(data.clone());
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
