//! Port of apps/daemon/src/session-stream.ts
//!
//! One client's multiplexed terminal stream (`/ws`): subscriptions, input, resizes, and the output of every terminal it watches, over one
//! WebSocket. The frames are `TerminalStreamClientFrame` / `TerminalStreamServerFrame`.
//!
//! Output is bounded per socket. Live output is sent only while the socket's send buffer is below [`SEND_HIGH_WATER`]. Past it, a terminal's
//! output is held, up to the same budget, and sent as one frame once the buffer drains below [`SEND_LOW_WATER`] (seen from the socket's own
//! write callbacks). Only when the held output outgrows its budget (the link cannot keep up with the terminal) is it dropped and the
//! terminal marked overflowed; after the drain it is resynced: `reset`, then a fresh snapshot (tmux capture-pane, or the replay ring on the
//! direct backend), then live output again. A slow phone watching a noisy build sees the build's current state rather than a growing
//! backlog in daemon memory.
//!
//! A snapshot's own bytes fill the send buffer too (a full capture can be about as large as the budget), so the output that follows one is
//! held while it drains, never treated as a new overflow: one resync, not a loop of them.
//!
//! While a snapshot is being taken, live output is held and sent after it, so nothing produced during the capture is lost.
use crate::sessions::ISessionManager;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{SessionStatus, SessionSummary, TerminalStreamServerFrame as Frame};
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Value};
use rt::{Result, str16};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

// Adapted from T3 Code (MIT): apps/server/src/terminal/OutputProtocol.ts
/// Socket send-buffer size above which live terminal output is held instead of sent; also the most a terminal holds before it is dropped
/// and resynced.
const SEND_HIGH_WATER: usize = 1024 * 1024;
/// Send-buffer size a backed-up socket must drain below before held output is sent or terminals are resynced.
const SEND_LOW_WATER: usize = 256 * 1024;

/// Runs once a frame has been written out, or with why it was not.
pub type SocketSent = Box<dyn FnOnce(Result<()>)>;

/// The part of a WebSocket the stream uses (a [`ws::WebSocket`] satisfies it).
pub trait SessionStreamSocket {
    /// Bytes queued to send and not yet written to the network.
    fn buffered_amount(&self) -> usize;
    /// Queue a text frame. `Err`: the socket is closing.
    fn send(&self, data: &str, cb: Option<SocketSent>) -> Result<()>;
}
impl SessionStreamSocket for ws::WebSocket {
    fn buffered_amount(&self) -> usize {
        ws::WebSocket::buffered_amount(self)
    }
    fn send(&self, data: &str, cb: Option<SocketSent>) -> Result<()> {
        match cb {
            Some(cb) => self.send_cb(data, ws::SendOptions::default(), cb),
            None => ws::WebSocket::send(self, data),
        }
    }
}

/// The part of [`ISessionManager`] the stream uses, which every session manager has.
#[async_trait(?Send)]
pub trait SessionStreamSessions {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    async fn scrollback(&self, id: &str) -> String;
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> rt::events::Subscription;
    fn input(&self, id: &str, data: &str);
    fn resize(&self, id: &str, cols: i64, rows: i64);
    /// Optional in TS: by default there is nothing to wait for.
    async fn settle_resize(&self, _id: &str, _signal: Option<AbortSignal>) {}
}
#[async_trait(?Send)]
impl<T: ISessionManager> SessionStreamSessions for T {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ISessionManager::get(self, id)
    }
    async fn scrollback(&self, id: &str) -> String {
        ISessionManager::scrollback(self, id).await
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> rt::events::Subscription {
        ISessionManager::subscribe(self, id, on_output, on_exit)
    }
    fn input(&self, id: &str, data: &str) {
        ISessionManager::input(self, id, data);
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        ISessionManager::resize(self, id, cols, rows);
    }
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        ISessionManager::settle_resize(self, id, signal).await;
    }
}

/// The send-buffer marks, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionStreamLimits {
    pub high_water: usize,
    pub low_water: usize,
}
impl Default for SessionStreamLimits {
    fn default() -> Self {
        Self { high_water: SEND_HIGH_WATER, low_water: SEND_LOW_WATER }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubscriptionMode {
    /// Output is sent.
    Live,
    /// The socket is backed up; output is held until it drains.
    Draining,
    /// Held output outgrew its budget; output is dropped until the socket drains, then a snapshot follows.
    Overflowed,
    /// A snapshot is being taken; output is held for after it.
    Snapshot,
}

/// One watched terminal; told apart by identity (its `Rc`).
struct Subscription {
    mode: Cell<SubscriptionMode>,
    held: RefCell<Vec<String>>,
    /// UTF-16 units in `held`.
    held_chars: Cell<usize>,
    /// Held output outgrew the high-water mark during a snapshot and was dropped: resync again after it.
    stale: Cell<bool>,
    /// The session exited while output was held or dropped; `end` follows the held output or the snapshot.
    ended: Cell<bool>,
    end_sent: Cell<bool>,
    /// The first resize after the subscribe snapshot re-snapshots at the client's real size.
    resize_resync: Cell<bool>,
    abort: AbortController,
    unsubscribe: RefCell<Option<rt::events::Subscription>>,
}

impl Subscription {
    /// The held output, which is held no more.
    fn take_held(&self) -> String {
        self.held_chars.set(0);
        self.held.take().concat()
    }
}

/// One client's stream, made by [`create_session_stream`].
pub struct SessionStream {
    /// For the write callbacks and the resyncs they start.
    me: Weak<SessionStream>,
    socket: Rc<dyn SessionStreamSocket>,
    sessions: Rc<dyn SessionStreamSessions>,
    limits: SessionStreamLimits,
    subs: RefCell<IndexMap<String, Rc<Subscription>>>,
    closed: Cell<bool>,
}
impl SessionStream {
    /// Handle one text frame from the client. TS does not await it: `rt::spawn` it, so that an `unsub` drained behind a `sub` runs during
    /// the capture.
    pub async fn on_message(&self, raw: &str) {
        let Ok(msg) = json::parse(raw) else { return };
        let text = |key: &str| msg.get(key).and_then(Value::as_str);
        let number = |key: &str| msg.get(key).and_then(Value::as_f64).map(|n| n as i64);
        // Liveness probe: mobile browsers kill a backgrounded tab's socket without a close frame, so the client pings on wake and treats a
        // missing pong as a dead socket.
        if text("t") == Some("ping") {
            self.send(&Frame::Pong);
            return;
        }
        let Some(id) = json::non_empty(text("id")) else { return };
        match text("t") {
            Some("sub") => self.subscribe(id).await,
            Some("unsub") => self.cancel(id),
            Some("input") => {
                if let Some(data) = text("data") {
                    self.sessions.input(id, data);
                }
            }
            Some("resize") => {
                if let (Some(cols), Some(rows)) = (number("cols"), number("rows")) {
                    self.resize(id, cols, rows).await;
                }
            }
            _ => {}
        }
    }
    /// The socket closed: drop every subscription.
    pub fn on_close(&self) {
        self.closed.set(true);
        let ids: Vec<String> = self.subs.borrow().keys().cloned().collect();
        for id in ids {
            self.cancel(&id);
        }
    }

    fn send(&self, frame: &Frame) {
        if self.closed.get() {
            return;
        }
        let me = self.me.clone();
        let sent: SocketSent = Box::new(move |_| {
            if let Some(me) = me.upgrade() {
                me.resume_drained();
            }
        });
        // An error: the socket is closing.
        let _ = self.socket.send(&json::stringify(frame), Some(sent));
    }
    fn send_out(&self, id: &str, data: String, replay: bool) {
        self.send(&Frame::Out { id: id.to_owned(), data, replay });
    }
    fn send_end(&self, id: &str, sub: &Subscription) {
        sub.end_sent.set(true);
        self.send(&Frame::End { id: id.to_owned() });
    }
    /// Whether `sub` is still the one watching `id`.
    fn is_current(&self, id: &str, sub: &Rc<Subscription>) -> bool {
        self.subs.borrow().get(id).is_some_and(|current| Rc::ptr_eq(current, sub))
    }
    /// Every frame's write callback lands here; it is how a drain is noticed.
    fn resume_drained(&self) {
        if self.closed.get() || self.socket.buffered_amount() > self.limits.low_water {
            return;
        }
        let subs: Vec<_> = self.subs.borrow().iter().map(|(id, sub)| (id.clone(), sub.clone())).collect();
        for (id, sub) in subs {
            if !self.is_current(&id, &sub) {
                continue;
            }
            match sub.mode.get() {
                SubscriptionMode::Draining => self.flush_held(&id, &sub),
                SubscriptionMode::Overflowed => {
                    if let Some(me) = self.me.upgrade() {
                        rt::spawn(async move {
                            me.snapshot(&id, &sub, true).await;
                        })
                        .detach();
                    }
                }
                SubscriptionMode::Live | SubscriptionMode::Snapshot => {}
            }
        }
    }
    /// Hold output while draining or snapshotting; past the budget, drop it (and resync later).
    fn hold(&self, sub: &Subscription, data: &str) {
        if sub.stale.get() {
            return;
        }
        sub.held_chars.set(sub.held_chars.get() + str16::len(data));
        if sub.held_chars.get() <= self.limits.high_water {
            sub.held.borrow_mut().push(data.to_owned());
            return;
        }
        sub.take_held();
        if sub.mode.get() == SubscriptionMode::Snapshot {
            sub.stale.set(true);
        } else {
            sub.mode.set(SubscriptionMode::Overflowed);
        }
    }
    /// The socket drained: send what was held while it was backed up, then carry on live.
    fn flush_held(&self, id: &str, sub: &Subscription) {
        let held = sub.take_held();
        sub.mode.set(SubscriptionMode::Live);
        if !held.is_empty() {
            self.send_out(id, held, false);
        }
        if sub.ended.get() && !sub.end_sent.get() {
            self.send_end(id, sub);
        }
    }
    fn output(&self, id: &str, sub: &Rc<Subscription>, data: &str) {
        if !self.is_current(id, sub) || sub.mode.get() == SubscriptionMode::Overflowed {
            return;
        }
        if sub.mode.get() == SubscriptionMode::Live && self.socket.buffered_amount() > self.limits.high_water {
            // The socket's write callbacks (`resume_drained`) bring it back.
            sub.mode.set(SubscriptionMode::Draining);
        }
        if sub.mode.get() != SubscriptionMode::Live {
            self.hold(sub, data);
            return;
        }
        self.send_out(id, data.to_owned(), false);
    }
    fn exited(&self, id: &str, sub: &Rc<Subscription>) {
        if !self.is_current(id, sub) {
            return;
        }
        if sub.mode.get() == SubscriptionMode::Live {
            self.send_end(id, sub);
        } else {
            sub.ended.set(true);
        }
    }
    /// Send a fresh snapshot of `id`, preceded by `reset` when the client's terminal already has content, then what was held while it was
    /// taken. False when the subscription went away meanwhile.
    async fn snapshot(&self, id: &str, sub: &Rc<Subscription>, reset: bool) -> bool {
        sub.mode.set(SubscriptionMode::Snapshot);
        sub.take_held();
        sub.stale.set(false);
        let data = self.sessions.scrollback(id).await;
        if self.closed.get() || !self.is_current(id, sub) {
            return false;
        }
        if reset {
            self.send(&Frame::Reset { id: id.to_owned() });
        }
        self.send_out(id, data, true);
        let held = sub.take_held();
        sub.mode.set(SubscriptionMode::Live);
        if sub.stale.get() {
            sub.stale.set(false);
            sub.mode.set(SubscriptionMode::Overflowed);
        } else if !held.is_empty() {
            // Behind a large snapshot this is held (draining) until it has gone out.
            self.output(id, sub, &held);
        }
        if sub.mode.get() == SubscriptionMode::Live && sub.ended.get() && !sub.end_sent.get() {
            self.send_end(id, sub);
        }
        if sub.mode.get() != SubscriptionMode::Live {
            self.resume_drained();
        }
        true
    }
    fn cancel(&self, id: &str) {
        let sub = self.subs.borrow_mut().shift_remove(id);
        if let Some(sub) = sub {
            sub.abort.abort();
            let unsubscribe = sub.unsubscribe.take();
            if let Some(unsubscribe) = unsubscribe {
                unsubscribe.off();
            }
        }
    }
    async fn subscribe(&self, id: &str) {
        if self.sessions.get(id).is_none() {
            self.send(&Frame::End { id: id.to_owned() });
            return;
        }
        // Replace any prior subscription SYNCHRONOUSLY, before the await below. A back-to-back `unsub` (fast tab close) runs DURING the
        // capture; the identity check in `snapshot` then lets that unsub (or a newer sub) win.
        self.cancel(id);
        let sub = Rc::new(Subscription {
            mode: Cell::new(SubscriptionMode::Snapshot),
            held: RefCell::default(),
            held_chars: Cell::new(0),
            stale: Cell::new(false),
            ended: Cell::new(false),
            end_sent: Cell::new(false),
            resize_resync: Cell::new(false),
            abort: AbortController::new(),
            unsubscribe: RefCell::new(None),
        });
        self.subs.borrow_mut().insert(id.to_owned(), sub.clone());
        // Listening before the capture holds output produced during it, and an exit during it, for after the snapshot.
        let watching = {
            let (me, sub, id) = (self.me.clone(), Rc::downgrade(&sub), id.to_owned());
            Rc::new(move |act: &dyn Fn(&SessionStream, &str, &Rc<Subscription>)| {
                if let (Some(me), Some(sub)) = (me.upgrade(), sub.upgrade()) {
                    act(&me, &id, &sub);
                }
            })
        };
        let exiting = watching.clone();
        let unsubscribe = self.sessions.subscribe(
            id,
            Rc::new(move |data| watching(&|me, id, sub| me.output(id, sub, data))),
            Rc::new(move |_| exiting(&|me, id, sub| me.exited(id, sub))),
        );
        *sub.unsubscribe.borrow_mut() = Some(unsubscribe);
        if !self.snapshot(id, &sub, false).await {
            return;
        }
        // Re-read the LIVE status: a session that had already exited (or was closed) before we subscribed will never emit an exit, so end it
        // here.
        if self.sessions.get(id).is_none_or(|current| current.status == SessionStatus::Exited) {
            if sub.mode.get() == SubscriptionMode::Draining {
                self.flush_held(id, &sub);
            }
            if !sub.end_sent.get() {
                self.send_end(id, &sub);
            }
            self.cancel(id);
            return;
        }
        sub.resize_resync.set(true);
    }
    async fn resize(&self, id: &str, cols: i64, rows: i64) {
        self.sessions.resize(id, cols, rows);
        let sub = self.subs.borrow().get(id).cloned();
        let Some(sub) = sub.filter(|sub| sub.resize_resync.get()) else { return };
        // The first resize after a sub is the client's REAL terminal size. The subscribe snapshot was captured before the client fit (often at
        // the 80-col default), so an alt-screen TUI grid landed wrapped/garbled. Once the backend has applied the size, snapshot again at it:
        // reliable whether or not the program emits more output (an idle agent would stay garbled).
        sub.resize_resync.set(false);
        self.sessions.settle_resize(id, Some(sub.abort.signal())).await;
        if self.is_current(id, &sub) && matches!(sub.mode.get(), SubscriptionMode::Live | SubscriptionMode::Draining) {
            self.snapshot(id, &sub, true).await;
        }
    }
}

/// The stream of `socket` over `sessions`. The caller feeds it the socket's messages and its close.
pub fn create_session_stream(socket: Rc<dyn SessionStreamSocket>, sessions: Rc<dyn SessionStreamSessions>, limits: SessionStreamLimits) -> Rc<SessionStream> {
    Rc::new_cyclic(|me| SessionStream { me: me.clone(), socket, sessions, limits, subs: RefCell::default(), closed: Cell::new(false) })
}

#[cfg(test)]
#[path = "session_stream_test.rs"]
mod session_stream_test;
