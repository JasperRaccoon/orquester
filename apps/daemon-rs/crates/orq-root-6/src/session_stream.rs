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
use orq_api_5::api_pkg::SessionSummary;
use rt::Result;
use rt::abort::{AbortController, AbortSignal};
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
        todo!()
    }
    /// The socket closed: drop every subscription.
    pub fn on_close(&self) {
        todo!()
    }
}

/// The stream of `socket` over `sessions`. The caller feeds it the socket's messages and its close.
pub fn create_session_stream(socket: Rc<dyn SessionStreamSocket>, sessions: Rc<dyn SessionStreamSessions>, limits: SessionStreamLimits) -> Rc<SessionStream> {
    Rc::new_cyclic(|me| SessionStream { me: me.clone(), socket, sessions, limits, subs: RefCell::default(), closed: Cell::new(false) })
}
