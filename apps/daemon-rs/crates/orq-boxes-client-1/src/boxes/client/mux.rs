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
use orq_api_5::api_pkg::{
    BOX_CHANNEL_WINDOW_BYTES, BOX_MAX_FRAME_PAYLOAD, BoxChannelOpenedInfo, BoxChannelSpec, BoxControlMessage, BoxEventMessage, BoxRequestMessage,
    BoxResponseMessage, BoxRpcError, BoxStream, decode_data_frame, encode_data_frame,
};
use rt::abort::{AbortController, AbortSignal};
use rt::promise::{Deferred, Promise};
use rt::stream::Bytes;
use rt::time::Timer;
use rt::{Error, ErrorClass, LocalBoxFuture, Result};
use serde_json::{Map, Value};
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

fn window_exceeded() -> BoxRpcError {
    BoxRpcError { code: WINDOW_EXCEEDED.into(), message: format!("The peer sent more than {BOX_CHANNEL_WINDOW_BYTES} unacknowledged bytes on a channel") }
}

/// Credit is returned in batches of this size (or when a reader drains).
const CREDIT_BATCH: i64 = 64 * 1024;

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

fn error_payload(error: &Error) -> BoxRpcError {
    BoxRpcError { code: error.code().unwrap_or("INTERNAL").to_owned(), message: error.message().to_owned() }
}

/// A replaceable callback of a [`MuxChannel`]: `channel.on_eof.replace(Some(Rc::new(..)))` sets it and returns the one
/// before. Once the channel ended none is called again, and it lets go of them all.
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
    /// Bumped by each flush: a queued one of an earlier turn finds it was cleared (`clearImmediate`).
    flush_turn: Cell<u64>,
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
            flush_turn: Cell::new(0),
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
        if self.is_open.get() || self.dead.get() {
            return;
        }
        self.is_open.set(true);
        self.open.resolve(Ok(info));
    }
    /// Internal: the peer's `open-failed`.
    pub fn handle_open_failed(&self, error: BoxRpcError) {
        // Reported through `opened` only: the channel never carried anything.
        self.mark_dead();
        self.open.reject(BoxError::from(&error).into());
        self.release();
    }
    /// Internal: a data frame.
    pub fn handle_data(&self, stream: BoxStream, payload: Bytes) {
        if self.dead.get() {
            return;
        }
        self.unacked.set(self.unacked.get() + payload.len() as i64);
        if self.unacked.get() > BOX_CHANNEL_WINDOW_BYTES {
            // The peer ignores flow control: stop buffering for it.
            let error = window_exceeded();
            let on_close = self.on_close.borrow().clone();
            self.close(Some(error.clone()));
            if let Some(on_close) = on_close {
                on_close(Some(&BoxError::from(&error)));
            }
            return;
        }
        let on_data = self.on_data.borrow().clone();
        if let Some(on_data) = on_data {
            on_data(stream, payload);
        }
    }
    /// Internal: the peer's `credit`.
    pub fn handle_credit(&self, bytes: i64) {
        if bytes <= 0 {
            return;
        }
        self.credit.set(self.credit.get().saturating_add(bytes));
        self.wake_senders();
    }
    /// Internal: the peer's `close`, or the transport is gone.
    pub fn handle_peer_close(&self, error: Option<BoxError>) {
        if self.dead.get() {
            return;
        }
        self.mark_dead();
        if !self.is_open.get() {
            self.open.reject(error.clone().unwrap_or_else(|| BoxError::new("CLOSED", "Channel closed before it opened")).into());
        }
        let on_close = self.on_close.borrow().clone();
        if let Some(on_close) = on_close {
            on_close(error.as_ref());
        }
        self.release();
    }

    fn wake_senders(&self) {
        for wake in self.credit_waiters.take() {
            wake.resolve(());
        }
    }
    fn mark_dead(&self) {
        self.dead.set(true);
        self.clear_flush();
        self.wake_senders();
        self.mux.forget(self.id);
    }
    /// Nothing calls them any more, and they own the streams that own this channel.
    fn release(&self) {
        self.on_data.take();
        self.on_eof.take();
        self.on_exit.take();
        self.on_close.take();
        self.on_resize.take();
        self.on_signal.take();
    }
    fn clear_flush(&self) {
        self.flush_queued.set(false);
        self.flush_turn.set(self.flush_turn.get() + 1);
    }

    /// Return credit for `bytes` the consumer has taken in.
    pub fn consumed(self: &Rc<Self>, bytes: i64) {
        if self.dead.get() || bytes <= 0 {
            return;
        }
        self.uncredited.set(self.uncredited.get() + bytes);
        if self.uncredited.get() >= CREDIT_BATCH {
            self.flush_credit();
            return;
        }
        if self.flush_queued.replace(true) {
            return;
        }
        let (this, turn) = (self.clone(), self.flush_turn.get());
        rt::spawn(async move {
            // `setImmediate`: after the event loop looked at its sockets.
            rt::promise::tick().await;
            rt::promise::tick().await;
            if this.flush_turn.get() == turn {
                this.flush_credit();
            }
        })
        .detach();
    }
    fn flush_credit(&self) {
        self.clear_flush();
        if self.dead.get() || self.uncredited.get() <= 0 {
            return;
        }
        let bytes = self.uncredited.take();
        self.unacked.set((self.unacked.get() - bytes).max(0));
        self.mux.send_control(BoxControlMessage::Credit { ch: self.id, bytes });
    }
    /// Send bytes on a stream, paced by the peer's credit. Fails once the channel is gone. Starts when polled:
    /// `rt::spawn` it to send without waiting.
    pub async fn send(&self, stream: BoxStream, data: Bytes) -> Result<()> {
        let mut offset = 0;
        while offset < data.len() {
            if self.dead.get() {
                return Err(BoxError::new("CLOSED", "Channel closed").into());
            }
            let credit = self.credit.get();
            if credit <= 0 {
                let wake = Deferred::new();
                self.credit_waiters.borrow_mut().push(wake.clone());
                wake.promise().await;
                continue;
            }
            let n = (data.len() - offset).min(BOX_MAX_FRAME_PAYLOAD).min(credit as usize);
            self.credit.set(credit - n as i64);
            self.mux.send_data(self.id, stream, &data[offset..offset + n])?;
            offset += n;
        }
        Ok(())
    }
    /// Tell the peer a stream ended.
    pub fn send_eof(&self, stream: BoxStream) {
        if !self.dead.get() {
            self.mux.send_control(BoxControlMessage::Eof { ch: self.id, stream });
        }
    }
    /// Tell the peer the process behind the channel ended.
    pub fn send_exit(&self, code: Option<i64>, signal: Option<&str>) {
        if !self.dead.get() {
            self.mux.send_control(BoxControlMessage::Exit { ch: self.id, code, signal: signal.map(str::to_owned) });
        }
    }
    /// Resize the peer's PTY.
    pub fn resize(&self, cols: i64, rows: i64) {
        if !self.dead.get() {
            self.mux.send_control(BoxControlMessage::Resize { ch: self.id, cols, rows });
        }
    }
    /// Signal the peer's process.
    pub fn signal(&self, signal: &str) {
        if !self.dead.get() {
            self.mux.send_control(BoxControlMessage::Signal { ch: self.id, signal: signal.to_owned() });
        }
    }
    /// End the channel from our side (idempotent). `on_close` does not fire for a local close.
    pub fn close(&self, error: Option<BoxRpcError>) {
        if self.dead.get() {
            return;
        }
        self.flush_credit();
        self.mark_dead();
        self.mux.send_control(BoxControlMessage::Close { ch: self.id, error });
        if !self.is_open.get() {
            self.open.reject(BoxError::new("CLOSED", "Channel closed before it opened").into());
        }
        self.release();
    }
}

/// A request of ours without its answer yet.
struct Pending {
    answer: Deferred<Result<Value>>,
    timer: Timer,
    /// The abort listener to take off once answered.
    abort: Option<(AbortSignal, u64)>,
}

impl Pending {
    fn cleanup(&self) {
        self.timer.clear();
        if let Some((signal, listener)) = &self.abort {
            signal.off(*listener);
        }
    }
}

/// A frame with malformed details still says what it says; TS never looks at them before use. An `error` that is no
/// object is still an error: a failed transfer must not read as a complete one.
fn without_odd_details(mut frame: Map<String, Value>) -> BoxControlMessage {
    let details: &[(&str, fn(&Value) -> bool)] = match frame.get("t").and_then(Value::as_str) {
        Some("res" | "open-failed" | "close") => &[("error", Value::is_object)],
        Some("opened") => &[("info", Value::is_object)],
        Some("exit") => &[("code", Value::is_i64), ("signal", Value::is_string)],
        _ => &[],
    };
    for (key, reads) in details {
        let Some(odd) = frame.get(*key).filter(|value| !reads(value)) else { continue };
        if *key == "error" && rt::json::truthy(odd) {
            frame.insert("error".into(), Value::Object(Map::new()));
        } else {
            frame.shift_remove(*key);
        }
    }
    BoxControlMessage::from_frame(frame)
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
        if self.shut_down.get() {
            return;
        }
        self.transport.send_text(rt::json::stringify(&message));
    }
    /// Internal: send a data frame. `RangeError` as [`encode_data_frame`](orq_api_5::api_pkg::encode_data_frame).
    pub fn send_data(&self, channel: i64, stream: BoxStream, payload: &[u8]) -> Result<()> {
        if self.shut_down.get() {
            return Ok(());
        }
        self.transport.send_binary(encode_data_frame(channel, stream, payload)?);
        Ok(())
    }
    /// Internal: a channel ended.
    pub fn forget(&self, id: i64) {
        let gone = self.channels.borrow_mut().shift_remove(&id);
        drop(gone);
    }

    /// Send a request now; the promise settles with the answer, `TIMEOUT`, `ABORTED` or [`BOX_DISCONNECTED`].
    pub fn request(self: &Rc<Self>, method: &str, params: Value, options: MuxRequestOptions) -> Promise<Result<Value>> {
        if self.shut_down.get() {
            return Promise::resolved(Err(disconnected_error().into()));
        }
        if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Promise::resolved(Err(BoxError::new("ABORTED", format!("{method} was aborted")).into()));
        }
        let id = self.next_request_id.get();
        self.next_request_id.set(id + 1);
        let answer = Deferred::new();
        let promise = answer.promise();
        let timeout_ms = options.timeout_ms;
        let (this, name) = (self.clone(), method.to_owned());
        let timer = rt::time::set_timeout(timeout_ms.max(1), move || this.abandon(id, BoxError::new("TIMEOUT", format!("{name} timed out after {timeout_ms} ms"))));
        let abort = options.signal.map(|signal| {
            let (this, name) = (self.clone(), method.to_owned());
            let listener = signal.on_abort(move |_| this.abandon(id, BoxError::new("ABORTED", format!("{name} was aborted"))));
            (signal, listener)
        });
        self.pending.borrow_mut().insert(id, Pending { answer, timer, abort });
        self.send_control(BoxControlMessage::Req(BoxRequestMessage { id, method: method.to_owned(), params }));
        promise
    }
    /// Give up on a request of ours without its answer.
    fn abandon(&self, id: i64, error: BoxError) {
        let Some(entry) = self.take_pending(id) else { return };
        if let Some(on_abandon) = &self.handlers.on_abandon {
            on_abandon(id);
        }
        entry.answer.reject(error.into());
    }
    fn take_pending(&self, id: i64) -> Option<Pending> {
        let entry = self.pending.borrow_mut().shift_remove(&id)?;
        entry.cleanup();
        Some(entry)
    }
    /// Send an event.
    pub fn send_event(&self, name: &str, data: Value) {
        self.send_control(BoxControlMessage::Event(BoxEventMessage { name: name.to_owned(), data }));
    }
    /// Open a channel; frames may be written before `opened` resolves.
    pub fn open(self: &Rc<Self>, spec: BoxChannelSpec) -> Rc<MuxChannel> {
        let id = self.allocate_id();
        let channel = MuxChannel::new(self, id, false);
        if self.shut_down.get() {
            channel.handle_peer_close(Some(disconnected_error()));
            return channel;
        }
        self.channels.borrow_mut().insert(id, channel.clone());
        self.send_control(BoxControlMessage::Open { ch: id, spec });
        channel
    }
    /// Open a pass-through channel; returns its id on this transport.
    pub fn open_raw(&self, spec: BoxChannelSpec, sink: Rc<dyn RawChannelSink>) -> i64 {
        let id = self.allocate_id();
        if self.shut_down.get() {
            rt::next_tick(move || sink.lost());
            return id;
        }
        self.raw.borrow_mut().insert(id, sink);
        self.raw_unacked.borrow_mut().insert(id, 0);
        self.send_control(BoxControlMessage::Open { ch: id, spec });
        id
    }
    /// Send a control frame of a raw channel (its `ch` is replaced by `id`).
    pub fn send_raw(&self, id: i64, message: BoxControlMessage) {
        if !self.raw.borrow().contains_key(&id) {
            return;
        }
        if message.kind() == "close" {
            self.forget_raw(id);
        }
        let credit = match &message {
            BoxControlMessage::Credit { bytes, .. } => *bytes,
            BoxControlMessage::Other(frame) if message.kind() == "credit" => frame.get("bytes").and_then(rt::json::int).unwrap_or(0),
            _ => 0,
        };
        if credit > 0
            && let Some(unacked) = self.raw_unacked.borrow_mut().get_mut(&id)
        {
            *unacked = unacked.saturating_sub(credit).max(0);
        }
        self.send_control(message.with_ch(id));
    }
    fn forget_raw(&self, id: i64) {
        let sink = self.raw.borrow_mut().shift_remove(&id);
        drop(sink);
        self.raw_unacked.borrow_mut().shift_remove(&id);
    }
    fn raw_sink(&self, id: i64) -> Option<Rc<dyn RawChannelSink>> {
        self.raw.borrow().get(&id).cloned()
    }
    fn channel(&self, id: i64) -> Option<Rc<MuxChannel>> {
        self.channels.borrow().get(&id).cloned()
    }
    fn allocate_id(&self) -> i64 {
        let id = self.next_channel_id.get();
        self.next_channel_id.set(id + 2);
        id
    }
    /// Send a data frame of a raw channel. `RangeError` when `payload` is over the frame limit.
    pub fn send_raw_data(&self, id: i64, stream: BoxStream, payload: &[u8]) -> Result<()> {
        if !self.raw.borrow().contains_key(&id) {
            return Ok(());
        }
        self.send_data(id, stream, payload)
    }

    /// Feed a binary frame from the transport.
    pub fn receive_binary(&self, frame: Bytes) {
        let Ok(decoded) = decode_data_frame(&frame) else { return };
        let (id, stream, payload) = (decoded.channel, decoded.stream, frame.slice_ref(decoded.payload));
        if let Some(raw) = self.raw_sink(id) {
            let unacked = self.raw_unacked.borrow().get(&id).copied().unwrap_or(0) + payload.len() as i64;
            if unacked > BOX_CHANNEL_WINDOW_BYTES {
                // Close it both ways: to the peer, and to the sink's owner as a peer close.
                let close = BoxControlMessage::Close { ch: id, error: Some(window_exceeded()) };
                self.forget_raw(id);
                self.send_control(close.clone());
                raw.control(close);
                return;
            }
            self.raw_unacked.borrow_mut().insert(id, unacked);
            raw.data(stream, payload);
            return;
        }
        // Frames for unknown or closed ids are dropped (ids are never reused).
        if let Some(channel) = self.channel(id) {
            channel.handle_data(stream, payload);
        }
    }
    /// Feed a control frame from the transport.
    pub fn receive_control(self: &Rc<Self>, message: BoxControlMessage) {
        let own = matches!(message.kind(), "ping" | "pong" | "res" | "req" | "event" | "open");
        if let Some(ch) = message.ch().filter(|_| !own)
            && let Some(raw) = self.raw_sink(ch)
        {
            if matches!(message.kind(), "close" | "open-failed") {
                self.forget_raw(ch);
            }
            return raw.control(message);
        }
        let message = match message {
            BoxControlMessage::Other(frame) => without_odd_details(frame),
            message => message,
        };
        match message {
            BoxControlMessage::Ping { id } => return self.send_control(BoxControlMessage::Pong { id }),
            BoxControlMessage::Pong { .. } => return,
            BoxControlMessage::Res(response) => {
                let Some(entry) = self.take_pending(response.id()) else { return };
                entry.answer.resolve(match response {
                    BoxResponseMessage::Ok { result, .. } => Ok(result),
                    BoxResponseMessage::Err { error, .. } => {
                        Err(error.map_or_else(|| BoxError::new("INTERNAL", "Request failed"), |error| BoxError::from(&error)).into())
                    }
                });
                return;
            }
            BoxControlMessage::Req(BoxRequestMessage { id, method, params }) => return rt::spawn(self.clone().serve_request(id, method, params)).detach(),
            BoxControlMessage::Event(BoxEventMessage { name, data }) => {
                if let Some(on_event) = &self.handlers.on_event {
                    on_event(&name, &data);
                }
                return;
            }
            BoxControlMessage::Open { ch, spec } => return self.accept_channel(ch, spec),
            _ => {}
        }
        let Some(ch) = message.ch() else { return };
        let Some(channel) = self.channel(ch) else { return };
        match message {
            BoxControlMessage::Opened { info, .. } => channel.handle_opened(info.unwrap_or_default()),
            BoxControlMessage::OpenFailed { error, .. } => channel.handle_open_failed(error),
            BoxControlMessage::Eof { stream, .. } => {
                let on_eof = channel.on_eof.borrow().clone();
                if let Some(on_eof) = on_eof {
                    on_eof(stream);
                }
            }
            BoxControlMessage::Exit { code, signal, .. } => {
                let on_exit = channel.on_exit.borrow().clone();
                if let Some(on_exit) = on_exit {
                    on_exit(code, signal.as_deref());
                }
            }
            BoxControlMessage::Credit { bytes, .. } => channel.handle_credit(bytes),
            BoxControlMessage::Resize { cols, rows, .. } => {
                let on_resize = channel.on_resize.borrow().clone();
                if let Some(on_resize) = on_resize {
                    on_resize(cols, rows);
                }
            }
            BoxControlMessage::Signal { signal, .. } => {
                let on_signal = channel.on_signal.borrow().clone();
                if let Some(on_signal) = on_signal {
                    on_signal(&signal);
                }
            }
            BoxControlMessage::Close { error, .. } => channel.handle_peer_close(error.as_ref().map(BoxError::from)),
            _ => {}
        }
    }

    fn accept_channel(self: &Rc<Self>, id: i64, spec: BoxChannelSpec) {
        let refuse = |code: &str, message: String| self.send_control(BoxControlMessage::OpenFailed { ch: id, error: BoxRpcError { code: code.to_owned(), message } });
        if id % 2 == 0 || self.channels.borrow().contains_key(&id) || self.raw.borrow().contains_key(&id) {
            return refuse("BAD_CHANNEL", "Channel id not allowed".into());
        }
        let Some(start) = self.handlers.on_channel.as_ref().and_then(|on_channel| on_channel(&spec)) else {
            return refuse("UNKNOWN_CHANNEL", format!("No handler for {} channels", spec.kind_str().unwrap_or("undefined")));
        };
        let channel = MuxChannel::new(self, id, true);
        self.channels.borrow_mut().insert(id, channel.clone());
        self.send_control(BoxControlMessage::Opened { ch: id, info: None });
        start(channel);
    }
    async fn serve_request(self: Rc<Self>, id: i64, method: String, params: Value) {
        let Some(handler) = &self.handlers.on_request else {
            let error = BoxRpcError { code: "UNKNOWN_METHOD".into(), message: format!("Unknown method {method}") };
            return self.send_control(BoxControlMessage::Res(BoxResponseMessage::Err { id, error: Some(error) }));
        };
        let controller = AbortController::new();
        self.inbound.borrow_mut().insert(id, controller.clone());
        let response = match handler(&method, params, controller.signal()).await {
            Ok(result) => BoxResponseMessage::Ok { id, result },
            Err(error) => BoxResponseMessage::Err { id, error: Some(error_payload(&error)) },
        };
        self.send_control(BoxControlMessage::Res(response));
        self.inbound.borrow_mut().shift_remove(&id);
    }

    /// The transport is gone: fail pending work, close every channel. Idempotent.
    pub fn shutdown(&self) {
        if self.shut_down.replace(true) {
            return;
        }
        for (_, entry) in self.pending.take() {
            entry.cleanup();
            entry.answer.reject(disconnected_error().into());
        }
        for (_, controller) in self.inbound.take() {
            controller.abort();
        }
        let channels: Vec<_> = self.channels.borrow().values().cloned().collect();
        for channel in channels {
            channel.handle_peer_close(Some(disconnected_error()));
        }
        self.channels.take();
        let raw = self.raw.take();
        self.raw_unacked.take();
        for (_, sink) in raw {
            sink.lost();
        }
    }
}

#[cfg(test)]
#[path = "mux_test.rs"]
mod mux_test;
