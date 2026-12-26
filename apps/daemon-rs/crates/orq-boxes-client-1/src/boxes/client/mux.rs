//! Port of apps/daemon/src/boxes/client/mux.ts
//!
//! The host side of the box wire protocol (`api_pkg/box_protocol.rs`) over any frame transport: the hub's WebSocket to a
//! box, or a relay socket. Requests, events, and channels with the [`BOX_CHANNEL_WINDOW_BYTES`] credit window. The host
//! opens EVEN channel ids, never reused within one transport.
//!
//! Raw channels ([`BoxMux::open_raw`]) skip stream adaptation: every frame for the id goes to a sink as-is. The relay
//! uses them to pass a local client's channel through to the box end to end; the client returns the credit, and the mux
//! still counts it to hold the peer to the window.
//!
//! The receive window is enforced: a peer that sends more unacknowledged bytes on a channel than
//! [`BOX_CHANNEL_WINDOW_BYTES`] gets the channel closed with `WINDOW_EXCEEDED`, so a misbehaving box cannot make the
//! host buffer without bound.
//!
//! Every callback here (transport, handlers, channel, sink) may call back into the mux: none is called under a borrow.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BOX_CHANNEL_WINDOW_BYTES, BoxChannelOpenedInfo, BoxChannelSpec, BoxControlMessage, BoxRpcError, BoxStream};
use rt::abort::{AbortController, AbortSignal};
use rt::promise::{Deferred, Promise};
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{Error, ErrorClass, LocalBoxFuture, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An error carrying a protocol code (`ENOENT`, `BOX_DISCONNECTED`, …).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxError {
    pub code: String,
    pub message: String,
}
impl BoxError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        BoxError { code: code.into(), message: message.into() }
    }
    /// The error a peer sent.
    pub fn from(error: &BoxRpcError) -> Self {
        Self::new(&error.code, &error.message)
    }
}
impl ErrorClass for BoxError {
    fn name(&self) -> Cow<'static, str> {
        "BoxError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
}

pub const BOX_DISCONNECTED: &str = "BOX_DISCONNECTED";
/// A channel's peer sent past the credit window.
pub const WINDOW_EXCEEDED: &str = "WINDOW_EXCEEDED";

/// The [`BOX_DISCONNECTED`] error.
pub fn disconnected_error() -> BoxError {
    BoxError::new(BOX_DISCONNECTED, "The box is not connected")
}

/// Where a mux's frames go. A transport already gone drops them.
pub trait MuxTransport {
    fn send_text(&self, text: String);
    fn send_binary(&self, frame: Vec<u8>);
}

/// Options of [`BoxMux::request`].
#[derive(Clone)]
pub struct MuxRequestOptions {
    pub timeout_ms: i64,
    pub signal: Option<AbortSignal>,
}

/// `(method, params, signal)`; an error answers its `code`, or `INTERNAL`.
pub type MuxRequestHandler = Rc<dyn Fn(&str, Value, AbortSignal) -> LocalBoxFuture<'static, Result<Value>>>;
/// Called right after `opened` was sent on an accepted channel.
pub type MuxChannelStarter = Box<dyn FnOnce(Rc<MuxChannel>)>;

/// What the owner of a mux answers its peer with.
#[derive(Clone, Default)]
pub struct MuxHandlers {
    /// A request from the peer.
    pub on_request: Option<MuxRequestHandler>,
    /// A channel the peer opened (odd id): a starter accepts it, `None` refuses it.
    pub on_channel: Option<Rc<dyn Fn(&BoxChannelSpec) -> Option<MuxChannelStarter>>>,
    pub on_event: Option<Rc<dyn Fn(&str, &Value)>>,
    /// A request of ours timed out or was aborted before its answer (the relay tells the daemon).
    pub on_abandon: Option<Rc<dyn Fn(i64)>>,
}

/// Frames of a raw (pass-through) channel, delivered as they arrive.
pub trait RawChannelSink {
    /// `message.ch` is the id on this mux's transport.
    fn control(&self, message: BoxControlMessage);
    fn data(&self, stream: BoxStream, payload: Bytes);
    /// The transport went away; no more frames will come.
    fn lost(&self);
}

/// A replaceable callback of a [`MuxChannel`]: `channel.on_eof.replace(Some(Rc::new(..)))` sets it and returns the one
/// before.
pub type MuxCallback<F> = RefCell<Option<Rc<F>>>;

/// One channel with flow control. Inbound data is delivered to `on_data`; the consumer returns credit with
/// [`MuxChannel::consumed`] once it has room (stream adapters live in `connection.rs`).
pub struct MuxChannel {
    pub id: i64,
    /// Settles once the peer opened or refused it, or it ended before that.
    pub opened: Promise<Result<BoxChannelOpenedInfo>>,
    pub on_data: MuxCallback<dyn Fn(BoxStream, Bytes)>,
    pub on_eof: MuxCallback<dyn Fn(BoxStream)>,
    /// `(code, signal)`.
    pub on_exit: MuxCallback<dyn Fn(Option<i64>, Option<&str>)>,
    /// The peer closed it, or the transport is gone; not for a local [`MuxChannel::close`].
    pub on_close: MuxCallback<dyn Fn(Option<&BoxError>)>,
    /// `(cols, rows)`.
    pub on_resize: MuxCallback<dyn Fn(i64, i64)>,
    pub on_signal: MuxCallback<dyn Fn(&str)>,

    /// Strong, as in TS: the mux's own reference to the channel ends with the channel ([`BoxMux::forget`]).
    mux: Rc<BoxMux>,
    open: Deferred<Result<BoxChannelOpenedInfo>>,
    credit: Cell<i64>,
    credit_waiters: RefCell<Vec<Deferred<()>>>,
    uncredited: Cell<i64>,
    /// Bytes received and not yet credited back to the peer (at most the window).
    unacked: Cell<i64>,
    /// A credit flush is queued for the end of this turn (`setImmediate`).
    flush_queued: Cell<bool>,
    is_open: Cell<bool>,
    dead: Cell<bool>,
}
impl MuxChannel {
    /// A channel of `mux`; `already_open`: the peer opened it.
    pub fn new(mux: &Rc<BoxMux>, id: i64, already_open: bool) -> Rc<Self> {
        let open = Deferred::new();
        if already_open {
            open.resolve(Ok(BoxChannelOpenedInfo::default()));
        }
        Rc::new(MuxChannel {
            id,
            opened: open.promise(),
            on_data: RefCell::default(),
            on_eof: RefCell::default(),
            on_exit: RefCell::default(),
            on_close: RefCell::default(),
            on_resize: RefCell::default(),
            on_signal: RefCell::default(),
            mux: mux.clone(),
            open,
            credit: Cell::new(BOX_CHANNEL_WINDOW_BYTES),
            credit_waiters: RefCell::default(),
            uncredited: Cell::new(0),
            unacked: Cell::new(0),
            flush_queued: Cell::new(false),
            is_open: Cell::new(already_open),
            dead: Cell::new(false),
        })
    }
    /// It ended, from either side.
    pub fn closed(&self) -> bool {
        self.dead.get()
    }

    /// Internal: the peer's `opened`.
    pub fn handle_opened(&self, info: BoxChannelOpenedInfo) {
        todo!()
    }
    /// Internal: the peer's `open-failed`.
    pub fn handle_open_failed(&self, error: BoxRpcError) {
        todo!()
    }
    /// Internal: a data frame.
    pub fn handle_data(&self, stream: BoxStream, payload: Bytes) {
        todo!()
    }
    /// Internal: the peer's `credit`.
    pub fn handle_credit(&self, bytes: i64) {
        todo!()
    }
    /// Internal: the peer's `close`, or the transport is gone.
    pub fn handle_peer_close(&self, error: Option<BoxError>) {
        todo!()
    }

    /// Return credit for `bytes` the consumer has taken in.
    pub fn consumed(self: &Rc<Self>, bytes: i64) {
        todo!()
    }
    /// Send bytes on a stream, paced by the peer's credit. Fails once the channel is gone. Starts when polled:
    /// `rt::spawn` it to send without waiting.
    pub async fn send(&self, stream: BoxStream, data: Bytes) -> Result<()> {
        todo!()
    }
    /// Tell the peer a stream ended.
    pub fn send_eof(&self, stream: BoxStream) {
        todo!()
    }
    /// Tell the peer the process behind the channel ended.
    pub fn send_exit(&self, code: Option<i64>, signal: Option<&str>) {
        todo!()
    }
    /// Resize the peer's PTY.
    pub fn resize(&self, cols: i64, rows: i64) {
        todo!()
    }
    /// Signal the peer's process.
    pub fn signal(&self, signal: &str) {
        todo!()
    }
    /// End the channel from our side (idempotent). `on_close` does not fire for a local close.
    pub fn close(&self, error: Option<BoxRpcError>) {
        todo!()
    }
}

/// A request of ours without its answer yet.
struct Pending {
    answer: Deferred<Result<Value>>,
    timer: Timer,
    /// The abort listener to take off once answered.
    abort: Option<(AbortSignal, u64)>,
}

/// The protocol over one transport.
pub struct BoxMux {
    transport: Rc<dyn MuxTransport>,
    handlers: MuxHandlers,
    next_request_id: Cell<i64>,
    next_channel_id: Cell<i64>,
    pending: RefCell<IndexMap<i64, Pending>>,
    channels: RefCell<IndexMap<i64, Rc<MuxChannel>>>,
    raw: RefCell<IndexMap<i64, Rc<dyn RawChannelSink>>>,
    /// Raw channels: bytes received and not yet credited back by the sink's owner.
    raw_unacked: RefCell<IndexMap<i64, i64>>,
    inbound: RefCell<IndexMap<i64, AbortController>>,
    shut_down: Cell<bool>,
}
impl BoxMux {
    pub fn new(transport: Rc<dyn MuxTransport>, handlers: MuxHandlers) -> Rc<Self> {
        Rc::new(BoxMux {
            transport,
            handlers,
            next_request_id: Cell::new(1),
            next_channel_id: Cell::new(2),
            pending: RefCell::default(),
            channels: RefCell::default(),
            raw: RefCell::default(),
            raw_unacked: RefCell::default(),
            inbound: RefCell::default(),
            shut_down: Cell::new(false),
        })
    }
    /// [`BoxMux::shutdown`] was called.
    pub fn is_shut_down(&self) -> bool {
        self.shut_down.get()
    }

    /// Internal: send a control frame.
    pub fn send_control(&self, message: BoxControlMessage) {
        todo!()
    }
    /// Internal: send a data frame. `RangeError` as [`encode_data_frame`](orq_api_5::api_pkg::encode_data_frame).
    pub fn send_data(&self, channel: i64, stream: BoxStream, payload: &[u8]) -> Result<()> {
        todo!()
    }
    /// Internal: a channel ended.
    pub fn forget(&self, id: i64) {
        todo!()
    }

    /// Send a request now; the promise settles with the answer, `TIMEOUT`, `ABORTED` or [`BOX_DISCONNECTED`].
    pub fn request(self: &Rc<Self>, method: &str, params: Value, options: MuxRequestOptions) -> Promise<Result<Value>> {
        todo!()
    }
    /// Send an event.
    pub fn send_event(&self, name: &str, data: Value) {
        todo!()
    }
    /// Open a channel; frames may be written before `opened` resolves.
    pub fn open(self: &Rc<Self>, spec: BoxChannelSpec) -> Rc<MuxChannel> {
        todo!()
    }
    /// Open a pass-through channel; returns its id on this transport.
    pub fn open_raw(&self, spec: BoxChannelSpec, sink: Rc<dyn RawChannelSink>) -> i64 {
        todo!()
    }
    /// Send a control frame of a raw channel (its `ch` is replaced by `id`).
    pub fn send_raw(&self, id: i64, message: BoxControlMessage) {
        todo!()
    }
    /// Send a data frame of a raw channel. `RangeError` when `payload` is over the frame limit.
    pub fn send_raw_data(&self, id: i64, stream: BoxStream, payload: &[u8]) -> Result<()> {
        todo!()
    }

    /// Feed a binary frame from the transport.
    pub fn receive_binary(&self, frame: Bytes) {
        todo!()
    }
    /// Feed a control frame from the transport.
    pub fn receive_control(self: &Rc<Self>, message: BoxControlMessage) {
        todo!()
    }

    /// The transport is gone: fail pending work, close every channel. Idempotent.
    pub fn shutdown(&self) {
        todo!()
    }
}
