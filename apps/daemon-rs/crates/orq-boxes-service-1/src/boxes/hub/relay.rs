//! Port of apps/daemon/src/boxes/hub/relay.ts
//!
//! The per-box local relay server (protocol: `client/relay_codec.rs`). Each client's requests go through the box's
//! [`LinkedBoxConnection`] (so they wait for a reconnect like any daemon request); its channels are passed through to the box raw, with
//! ids remapped, so flow control stays end to end. When a client goes away its channels are closed and its watches and forwards are
//! removed from the box.
//!
//! A link drop reaches clients as `relay-status {connected:false}` BEFORE the `close {BOX_DISCONNECTED}` of their channels (the hub
//! detaches the link first), and an `open` while the box is away waits for the link like a request does: a detached process's viewer
//! that reattaches at once is held until the box is back instead of failing (and being taken for gone).
use super::hub::BoxHubLogger;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxChannelSpec, BoxControlMessage, BoxEventMessage, BoxRequestMessage, BoxResponseMessage, BoxRpcError, BoxStream, decode_data_frame, parse_control_message,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxRequestOptions};
use orq_boxes_client_1::boxes::client::connection::{CHANNEL_OPEN_TIMEOUT_MS, LinkedBoxConnection};
use orq_boxes_client_1::boxes::client::mux::{BOX_DISCONNECTED, BoxMux, RawChannelSink};
use orq_boxes_client_1::boxes::client::relay_codec::{
    RELAY_FRAME_BINARY, RELAY_PROTOCOL_VERSION, RelayBoxState, RelayFrame, RelayFrameDecoder, RelayLocalMessage, RelayReject, encode_relay_frame, encode_relay_text,
    parse_relay_json,
};
use rt::abort::AbortController;
use rt::events::Subscription;
use rt::fs::MkdirOptions;
use rt::net::{Server, ServerOptions, Socket, create_server};
use rt::stream::Bytes;
use rt::time::now_ms;
use rt::{Error, Result, json};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Relayed requests wait at most this long for the box (the client times out on its own).
const RELAY_REQUEST_TIMEOUT_MS: i64 = 10 * 60_000;

fn encode_data(channel: i64, stream: BoxStream, payload: &[u8]) -> Result<Vec<u8>> {
    let Ok(id) = u32::try_from(channel) else { return Err(Error::range_error(format!("Bad channel id {channel}"))) };
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.push(stream.into());
    frame.extend_from_slice(payload);
    Ok(frame)
}

/// `message.t`, also of a message that did not read as its kind.
fn is_kind(message: &BoxControlMessage, kind: &str) -> bool {
    matches!(message, BoxControlMessage::Other(frame) if frame.get("t").and_then(Value::as_str) == Some(kind))
}

/// What a client sent on a channel whose open waits for the box link.
enum Queued {
    Control(BoxControlMessage),
    Data(Bytes),
}

/// An open waiting for the box link; frames the client sends meanwhile are queued in order.
#[derive(Default)]
struct PendingOpen {
    abort: AbortController,
    queued: RefCell<Vec<Queued>>,
}

/// A client's channel on the box link.
#[derive(Clone)]
struct RelayedChannel {
    /// Its id on `mux`.
    box_id: i64,
    mux: Rc<BoxMux>,
}

/// One connected client. The relay owns it until its socket closed.
struct RelayClientSession {
    this: Weak<RelayClientSession>,
    socket: Socket,
    relay: Rc<BoxRelayServer>,
    welcomed: Cell<bool>,
    /// By client channel id.
    channels: RefCell<IndexMap<i64, RelayedChannel>>,
    /// By client channel id.
    pending_opens: RefCell<IndexMap<i64, Rc<PendingOpen>>>,
    requests: RefCell<IndexMap<i64, AbortController>>,
    watches: RefCell<IndexSet<String>>,
    /// Box ports (`None`: `NaN`).
    forwards: RefCell<IndexSet<Option<i64>>>,
    closed: Cell<bool>,
}
impl RelayClientSession {
    fn new(relay: Rc<BoxRelayServer>, socket: &Socket) -> Rc<Self> {
        let session = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            socket: socket.clone(),
            relay,
            welcomed: Cell::new(false),
            channels: RefCell::default(),
            pending_opens: RefCell::default(),
            requests: RefCell::default(),
            watches: RefCell::default(),
            forwards: RefCell::default(),
            closed: Cell::new(false),
        });
        let decoder = RelayFrameDecoder::new();
        let this = Rc::downgrade(&session);
        socket.on_data(move |chunk| {
            let Some(session) = this.upgrade() else { return };
            let Ok(frames) = decoder.push(chunk) else { return session.socket.destroy() };
            for frame in frames {
                match frame {
                    RelayFrame::Binary { data } => session.on_data(data),
                    RelayFrame::Text { text } => session.on_text(&text),
                }
            }
        });
        socket.on_error(|_| {});
        let this = Rc::downgrade(&session);
        socket.on_close(move || {
            if let Some(session) = this.upgrade() {
                session.cleanup();
            }
        });
        session
    }

    fn send_text(&self, value: &impl Serialize) {
        if !self.closed.get() {
            self.socket.write(encode_relay_text(&json::stringify(value)));
        }
    }

    fn send_state(&self, state: &RelayBoxState) {
        if self.welcomed.get() {
            self.send_text(&RelayLocalMessage::Status(state.clone()));
        }
    }

    fn send_event(&self, name: &str, data: &Value) {
        if self.welcomed.get() {
            self.send_text(&BoxControlMessage::Event(BoxEventMessage { name: name.to_owned(), data: data.clone() }));
        }
    }

    fn on_text(&self, text: &str) {
        let local = parse_relay_json(text);
        let is = |kind: &str| local.as_ref().is_some_and(|local| local.get("t").and_then(Value::as_str) == Some(kind));
        let field = |key: &str| local.as_ref().and_then(|local| local.get(key));
        if !self.welcomed.get() {
            let ours = is("relay-hello")
                && field("protocol").and_then(json::int) == Some(RELAY_PROTOCOL_VERSION)
                && field("boxId").and_then(Value::as_str) == Some(&self.relay.box_id);
            if !ours {
                self.send_text(&RelayLocalMessage::Reject(RelayReject { message: "This relay serves another box or protocol".into() }));
                self.socket.end();
                return;
            }
            self.welcomed.set(true);
            self.send_text(&RelayLocalMessage::Welcome(self.relay.state()));
            return;
        }
        if is("relay-cancel")
            && let Some(id) = field("id").filter(|id| id.is_number())
        {
            let controller = json::int(id).and_then(|id| self.requests.borrow().get(&id).cloned());
            if let Some(controller) = controller {
                controller.abort();
            }
            return;
        }
        match parse_control_message(text) {
            Some(message) => self.on_control(message),
            None => self.socket.destroy(),
        }
    }

    fn on_control(&self, message: BoxControlMessage) {
        use BoxControlMessage::*;
        match message {
            Ping { id } => self.send_text(&Pong { id }),
            Req(BoxRequestMessage { id, method, params }) => {
                if let Some(session) = self.this.upgrade() {
                    rt::spawn(session.relay_request(id, method, params)).detach();
                }
            }
            Open { ch, spec } => self.relay_open(ch, spec),
            Eof { .. } | Resize { .. } | Signal { .. } | Credit { .. } | Close { .. } | Exit { .. } => self.pass_on(message),
            // Its other fields are the box's to judge.
            Other(_) if ["eof", "resize", "signal", "credit", "close", "exit"].iter().any(|kind| is_kind(&message, kind)) => self.pass_on(message),
            _ => {}
        }
    }

    /// A frame of an open channel, or of one whose open still waits.
    fn pass_on(&self, message: BoxControlMessage) {
        let Some(ch) = message.ch() else { return };
        let is_close = matches!(message, BoxControlMessage::Close { .. }) || is_kind(&message, "close");
        let pending = self.pending_opens.borrow().get(&ch).cloned();
        if let Some(pending) = pending {
            if is_close {
                // Given up before the box came back: nothing was opened there.
                self.pending_opens.borrow_mut().shift_remove(&ch);
                pending.abort.abort();
            } else {
                pending.queued.borrow_mut().push(Queued::Control(message));
            }
            return;
        }
        let entry = if is_close { self.channels.borrow_mut().shift_remove(&ch) } else { self.channels.borrow().get(&ch).cloned() };
        if let Some(entry) = entry {
            entry.mux.send_raw(entry.box_id, message);
        }
    }

    fn on_data(&self, frame: Bytes) {
        let Ok(decoded) = decode_data_frame(&frame) else { return };
        let pending = self.pending_opens.borrow().get(&decoded.channel).cloned();
        if let Some(pending) = pending {
            pending.queued.borrow_mut().push(Queued::Data(frame.clone()));
            return;
        }
        let entry = self.channels.borrow().get(&decoded.channel).cloned();
        if let Some(entry) = entry
            && let Err(error) = entry.mux.send_raw_data(entry.box_id, decoded.stream, decoded.payload)
        {
            // TS throws it out of the socket's `data` listener.
            rt::tick::uncaught(&error);
        }
    }

    async fn relay_request(self: Rc<Self>, id: i64, method: String, params: Value) {
        let controller = AbortController::new();
        self.requests.borrow_mut().insert(id, controller.clone());
        let options = BoxRequestOptions { timeout_ms: Some(RELAY_REQUEST_TIMEOUT_MS), signal: Some(controller.signal()) };
        let response = match self.relay.connection.request_raw(&method, params.clone(), options).await {
            Ok(result) => {
                let watch_id = || params.get("watchId").map_or_else(|| "undefined".to_owned(), json::string);
                let box_port = || params.get("boxPort").and_then(|port| rt::num::safe_int(rt::num::number_value(port)));
                match method.as_str() {
                    "fs.watch" => drop(self.watches.borrow_mut().insert(watch_id())),
                    "fs.unwatch" => drop(self.watches.borrow_mut().shift_remove(&watch_id())),
                    "forward.listen" => drop(self.forwards.borrow_mut().insert(box_port())),
                    "forward.unlisten" => drop(self.forwards.borrow_mut().shift_remove(&box_port())),
                    _ => {}
                }
                BoxResponseMessage::Ok { id, result }
            }
            Err(error) => {
                let error = BoxRpcError { code: error.code().unwrap_or("INTERNAL").to_owned(), message: error.message().to_owned() };
                BoxResponseMessage::Err { id, error: Some(error) }
            }
        };
        self.send_text(&BoxControlMessage::Res(response));
        self.requests.borrow_mut().shift_remove(&id);
    }

    fn open_failed(&self, client_id: i64, code: &str, message: &str) {
        let error = BoxRpcError { code: code.to_owned(), message: message.to_owned() };
        self.send_text(&BoxControlMessage::OpenFailed { ch: client_id, error });
    }

    fn relay_open(&self, client_id: i64, spec: BoxChannelSpec) {
        if client_id % 2 != 0 || self.channels.borrow().contains_key(&client_id) || self.pending_opens.borrow().contains_key(&client_id) {
            return self.open_failed(client_id, "BAD_CHANNEL", "Channel id not allowed");
        }
        if let Some(mux) = self.relay.connection.current_mux() {
            return self.open_on(&mux, client_id, spec);
        }
        // The box is away (a reconnect in progress): wait for its link, as a relayed request would, then open; fail only once the wait
        // is over.
        let pending = Rc::new(PendingOpen::default());
        self.pending_opens.borrow_mut().insert(client_id, pending.clone());
        let link = self.relay.connection.wait_mux(now_ms() + CHANNEL_OPEN_TIMEOUT_MS, Some(pending.abort.signal()));
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            let link = link.await;
            if !this.pending_opens.borrow().get(&client_id).is_some_and(|current| Rc::ptr_eq(current, &pending)) {
                return;
            }
            this.pending_opens.borrow_mut().shift_remove(&client_id);
            let Ok(next) = link else {
                return this.open_failed(client_id, BOX_DISCONNECTED, "The box did not reconnect in time");
            };
            if this.closed.get() {
                return;
            }
            this.open_on(&next, client_id, spec);
            for item in pending.queued.take() {
                match item {
                    Queued::Data(frame) => this.on_data(frame),
                    Queued::Control(message) => this.on_control(message),
                }
            }
        })
        .detach();
    }

    fn open_on(&self, mux: &Rc<BoxMux>, client_id: i64, spec: BoxChannelSpec) {
        let box_id = mux.open_raw(spec, Rc::new(ClientSink { session: self.this.clone(), client_id }));
        self.channels.borrow_mut().insert(client_id, RelayedChannel { box_id, mux: mux.clone() });
    }

    fn cleanup(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.relay.forget_session(self);
        for controller in self.requests.take().into_values() {
            controller.abort();
        }
        for pending in self.pending_opens.take().into_values() {
            pending.abort.abort();
        }
        for entry in self.channels.take().into_values() {
            entry.mux.send_raw(entry.box_id, BoxControlMessage::Close { ch: entry.box_id, error: None });
        }
        let ask = |method: &'static str, params: Value| {
            let connection = self.relay.connection.clone();
            rt::spawn(async move { connection.request_value(method, params, BoxRequestOptions::default()).await }).detach();
        };
        for watch_id in self.watches.borrow().iter() {
            ask("fs.unwatch", json!({ "watchId": watch_id }));
        }
        for box_port in self.forwards.borrow().iter() {
            ask("forward.unlisten", json!({ "boxPort": box_port }));
        }
    }

    fn destroy(&self) {
        self.socket.destroy();
    }
}

/// The box's frames of a client's channel, with the client's id on them.
struct ClientSink {
    session: Weak<RelayClientSession>,
    client_id: i64,
}
impl RawChannelSink for ClientSink {
    fn control(&self, message: BoxControlMessage) {
        let Some(session) = self.session.upgrade() else { return };
        if matches!(message, BoxControlMessage::Close { .. } | BoxControlMessage::OpenFailed { .. }) {
            session.channels.borrow_mut().shift_remove(&self.client_id);
        }
        session.send_text(&message.with_ch(self.client_id));
    }
    fn data(&self, stream: BoxStream, payload: Bytes) {
        let Some(session) = self.session.upgrade().filter(|session| !session.closed.get()) else { return };
        match encode_data(self.client_id, stream, &payload) {
            Ok(frame) => drop(session.socket.write(encode_relay_frame(RELAY_FRAME_BINARY, &frame))),
            // TS throws it out of the box socket's `message` listener.
            Err(error) => rt::tick::uncaught(&error),
        }
    }
    fn lost(&self) {
        let Some(session) = self.session.upgrade() else { return };
        if session.channels.borrow_mut().shift_remove(&self.client_id).is_none() {
            return;
        }
        let error = BoxRpcError { code: BOX_DISCONNECTED.into(), message: "The box link dropped".into() };
        session.send_text(&BoxControlMessage::Close { ch: self.client_id, error: Some(error) });
    }
}

/// The relay socket of one box.
pub struct BoxRelayServer {
    pub box_id: String,
    pub connection: Rc<LinkedBoxConnection>,
    socket_path: String,
    logger: Option<Rc<dyn BoxHubLogger>>,
    server: RefCell<Option<Server>>,
    sessions: RefCell<Vec<Rc<RelayClientSession>>>,
    unsubscribe: RefCell<Vec<Subscription>>,
}
impl BoxRelayServer {
    /// A relay that does not listen yet.
    pub fn new(box_id: &str, connection: Rc<LinkedBoxConnection>, socket_path: &str, logger: Option<Rc<dyn BoxHubLogger>>) -> Rc<Self> {
        Rc::new(Self {
            box_id: box_id.to_owned(),
            connection,
            socket_path: socket_path.to_owned(),
            logger,
            server: RefCell::default(),
            sessions: RefCell::default(),
            unsubscribe: RefCell::default(),
        })
    }

    /// The box as a `relay-welcome` or `relay-status` tells it.
    pub fn state(&self) -> RelayBoxState {
        RelayBoxState {
            box_id: self.box_id.clone(),
            connected: self.connection.connected(),
            sys: (*self.connection.sys()).clone(),
            paths: self.connection.paths(),
            agent_version: self.connection.agent_version(),
            procs: self.connection.detached_procs(),
        }
    }

    /// Listen on the socket (mode 0600 in a 0700 directory), replacing a stale one.
    pub async fn start(self: &Rc<Self>) -> Result<()> {
        let path = &self.socket_path;
        let dir = rt::path::dirname(path);
        rt::fs::mkdir(&dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        rt::fs::chmod(&dir, 0o700).await?;
        if let Err(error) = remove_stale_socket(path).await
            && error.code() != Some("ENOENT")
        {
            return Err(error);
        }
        let this = Rc::downgrade(self);
        let server = create_server(ServerOptions::default(), move |socket| {
            let Some(relay) = this.upgrade() else { return socket.destroy() };
            let session = RelayClientSession::new(relay.clone(), socket);
            relay.sessions.borrow_mut().push(session);
        });
        server.listen(path).await?;
        rt::fs::chmod(path, 0o600).await?;
        let (logger, box_id) = (self.logger.clone(), self.box_id.clone());
        server.on_error(move |error| {
            if let Some(logger) = &logger {
                logger.warn("box relay socket error", &[("boxId", box_id.as_str().into()), ("error", error.message().into())]);
            }
        });
        self.server.replace(Some(server));
        let this = Rc::downgrade(self);
        let status = self.connection.on_status(Rc::new(move |_| {
            let Some(relay) = this.upgrade() else { return };
            let state = relay.state();
            for session in relay.current_sessions() {
                session.send_state(&state);
            }
        }));
        let this = Rc::downgrade(self);
        let events = self.connection.on_any_event(Rc::new(move |name, data| {
            let Some(relay) = this.upgrade() else { return };
            for session in relay.current_sessions() {
                session.send_event(name, data);
            }
        }));
        self.unsubscribe.borrow_mut().extend([status, events]);
        Ok(())
    }

    fn current_sessions(&self) -> Vec<Rc<RelayClientSession>> {
        self.sessions.borrow().clone()
    }

    fn forget_session(&self, session: &RelayClientSession) {
        let gone: Vec<_> = self.sessions.borrow_mut().extract_if(.., |known| std::ptr::eq(&**known, session)).collect();
        drop(gone);
    }

    /// Drop every client, stop listening and remove the socket.
    pub async fn close(&self) {
        for subscription in self.unsubscribe.take() {
            subscription.off();
        }
        for session in self.current_sessions() {
            session.destroy();
        }
        let server = self.server.take();
        if let Some(server) = server {
            let _ = server.close().await;
        }
        let _ = rt::fs::unlink(&self.socket_path).await;
    }
}

async fn remove_stale_socket(path: &str) -> Result<()> {
    if !rt::fs::lstat(path).await?.is_socket() {
        return Err(Error::new(format!("{path} exists and is not a socket")));
    }
    rt::fs::unlink(path).await
}
