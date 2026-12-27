//! Port of apps/daemon/src/boxes/client/index.ts
//!
//! [`connect_box_relay`]: a [`BoxConnection`] for local processes (the agent host) over the daemon's per-box relay
//! socket (`relay_codec.rs`). It reconnects to the socket on its own (daemon restarts), and mirrors the box's link
//! state: `connected` is true only while both the relay and the box link are up. Requests made meanwhile wait for the
//! link until their timeout.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSysInfo, parse_control_message};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions,
    BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::net::Socket;
use rt::stream::{Bytes, Duplex, Readable};
use rt::time::Timer;
use rt::{Deferred, Promise, Result};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub mod connection;
pub mod mux;
pub mod relay_codec;

pub use connection::{LinkedBoxConnection, RemoteBoxProcess};
pub use mux::{BOX_DISCONNECTED, BoxError};

use connection::{LinkInfo, LinkedBoxConnectionOptions};
use mux::{BoxMux, MuxHandlers, MuxTransport};
use relay_codec::{
    RELAY_FRAME_BINARY, RELAY_PROTOCOL_VERSION, RelayBoxState, RelayCancel, RelayFrame, RelayFrameDecoder, RelayHello, RelayLocalMessage, encode_relay_frame,
    encode_relay_text, parse_relay_json,
};

/// What [`connect_box_relay`] returns; an `Rc` of it is also an `Rc<dyn BoxConnection>`. It lives, and reconnects, until
/// `close()`, whether or not anyone holds it.
pub trait BoxRelayConnection: BoxConnection {
    /// Stop reconnecting and drop the socket; waiting requests fail with `BOX_RELAY_CLOSED`.
    fn close(&self);
}

/// Options of [`connect_box_relay`].
#[derive(Clone, Default)]
pub struct ConnectBoxRelayOptions {
    pub box_id: String,
    /// How long the first connect may take (the socket may not exist yet). Default 30 s.
    pub timeout_ms: Option<i64>,
    pub signal: Option<AbortSignal>,
}

const RETRY_MIN_MS: i64 = 100;
const RETRY_MAX_MS: i64 = 5_000;

fn info_of(state: RelayBoxState) -> LinkInfo {
    LinkInfo {
        sys: Rc::new(state.sys),
        paths: state.paths,
        agent_version: state.agent_version,
        procs: state.procs,
        capabilities: None,
        ssh_host_key: None,
        nics: None,
    }
}

/// The box state of a `relay-welcome` or `relay-status`, when it is one for `box_id`. As in TS, only its box, `connected`
/// and that `sys` and `paths` are there decide; any other odd field reads as an empty one.
fn box_state(mut value: Map<String, Value>, box_id: &str) -> Option<RelayBoxState> {
    if value.get("boxId").and_then(Value::as_str) != Some(box_id) {
        return None;
    }
    let connected = value.get("connected")?.as_bool()?;
    let sys = value.remove("sys").filter(|sys| sys.is_object() || sys.is_array())?;
    let paths = value.remove("paths").filter(|paths| paths.is_object() || paths.is_array() || paths.is_null())?;
    let procs = match value.remove("procs") {
        Some(Value::Array(procs)) => procs.into_iter().filter_map(|proc| rt::json::from_value(proc).ok()).collect(),
        _ => Vec::new(),
    };
    Some(RelayBoxState {
        box_id: box_id.to_owned(),
        connected,
        sys: rt::json::from_value(sys).unwrap_or_default(),
        paths: rt::json::from_value(paths).unwrap_or(BoxPathMap::Identity),
        agent_version: value.get("agentVersion").and_then(Value::as_str).unwrap_or_default().to_owned(),
        procs,
    })
}

/// The first connect, for [`connect_box_relay`].
struct FirstResult {
    connection: Deferred<Result<Rc<LinkedBoxConnection>>>,
    timer: Timer,
    /// The abort listener to take off once settled.
    abort: Option<(AbortSignal, u64)>,
}
impl FirstResult {
    fn settle(self, result: Result<Rc<LinkedBoxConnection>>) {
        self.timer.clear();
        if let Some((signal, listener)) = self.abort {
            signal.off(listener);
        }
        self.connection.resolve(result);
    }
}

/// A mux's frames over one relay socket.
struct RelayTransport(Duplex);
impl MuxTransport for RelayTransport {
    fn send_text(&self, text: String) {
        self.0.write(encode_relay_text(&text));
    }
    fn send_binary(&self, frame: Vec<u8>) {
        self.0.write(encode_relay_frame(RELAY_FRAME_BINARY, &frame));
    }
}

/// Kept alive by its socket and timers until `close`.
struct RelayClient {
    connection: RefCell<Option<Rc<LinkedBoxConnection>>>,
    socket_path: String,
    box_id: String,
    socket: RefCell<Option<Socket>>,
    mux: RefCell<Option<Rc<BoxMux>>>,
    closed: Cell<bool>,
    retry_ms: Cell<i64>,
    retry_timer: RefCell<Option<Timer>>,
    ever_connected: Cell<bool>,
    first_result: RefCell<Option<FirstResult>>,
}
impl RelayClient {
    fn new(socket_path: &str, box_id: &str) -> Rc<Self> {
        Rc::new(RelayClient {
            connection: RefCell::default(),
            socket_path: socket_path.to_owned(),
            box_id: box_id.to_owned(),
            socket: RefCell::default(),
            mux: RefCell::default(),
            closed: Cell::new(false),
            retry_ms: Cell::new(RETRY_MIN_MS),
            retry_timer: RefCell::default(),
            ever_connected: Cell::new(false),
            first_result: RefCell::default(),
        })
    }

    fn start(self: &Rc<Self>, timeout_ms: i64, signal: Option<AbortSignal>) -> Promise<Result<Rc<LinkedBoxConnection>>> {
        let first = Deferred::new();
        let promise = first.promise();
        let (this, late) = (self.clone(), first.clone());
        let timer = rt::time::set_timeout(timeout_ms, move || {
            this.first_result.take();
            this.close();
            late.reject(BoxError::new("BOX_RELAY_UNAVAILABLE", format!("No relay for box {} at {}", this.box_id, this.socket_path)).into());
        });
        let abort = signal.map(|signal| {
            let (this, aborted, timer) = (self.clone(), first.clone(), timer.clone());
            let listener = signal.on_abort(move |_| {
                timer.clear();
                this.first_result.take();
                this.close();
                aborted.reject(BoxError::new("ABORTED", "Aborted").into());
            });
            (signal, listener)
        });
        self.first_result.replace(Some(FirstResult { connection: first, timer, abort }));
        self.dial();
        promise
    }

    fn settle_first(&self, result: Result<Rc<LinkedBoxConnection>>) {
        let first = self.first_result.take();
        if let Some(first) = first {
            first.settle(result);
        }
    }

    fn dial(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        let socket = rt::net::create_connection(self.socket_path.as_str());
        self.socket.replace(Some(socket.clone()));
        let link: Rc<RelayLink> = Rc::new(RelayLink { client: self.clone(), decoder: RelayFrameDecoder::new(), welcomed: Cell::new(false), mux: RefCell::default() });
        let (box_id, weak) = (self.box_id.clone(), socket.downgrade());
        socket.once_connect(move || {
            if let Some(socket) = weak.upgrade() {
                let hello = RelayLocalMessage::Hello(RelayHello { protocol: RELAY_PROTOCOL_VERSION, box_id: box_id.clone() });
                socket.write(encode_relay_text(&rt::json::stringify(&hello)));
            }
        });
        let (receiving, weak) = (link.clone(), socket.downgrade());
        socket.on_data(move |chunk| {
            if let Some(socket) = weak.upgrade() {
                receiving.receive(&socket, chunk);
            }
        });
        socket.on_error(|_| {});
        let weak = socket.downgrade();
        socket.once_close(move || {
            let client = &link.client;
            let current = client.socket.borrow().clone();
            if let (Some(current), Some(socket)) = (current, weak.upgrade())
                && current.ptr_eq(&socket)
            {
                client.socket.take();
            }
            let mux = link.mux.take();
            if let Some(mux) = mux {
                let connection = client.connection.borrow().clone();
                if let Some(connection) = connection {
                    connection.detach_link(Some(&mux));
                }
                mux.shutdown();
                client.mux.borrow_mut().take_if(|current| Rc::ptr_eq(current, &mux));
            }
            client.schedule_retry();
        });
    }

    fn on_state(&self, mux: &Rc<BoxMux>, state: RelayBoxState, from_welcome: bool) {
        let connected = state.connected;
        let info = info_of(state);
        let existing = self.connection.borrow().clone();
        let connection = existing.unwrap_or_else(|| {
            let connection = LinkedBoxConnection::new(&self.box_id, info.clone(), LinkedBoxConnectionOptions::default());
            self.connection.replace(Some(connection.clone()));
            connection
        });
        if connected {
            // A new relay socket means a new daemon (or hub) that knows nothing of our watches/forwards: replay them. Box
            // reconnects are replayed by the hub.
            connection.attach_link(mux, info, Some(from_welcome && self.ever_connected.get()));
        } else {
            connection.update_info(info);
            connection.detach_link(Some(mux));
        }
        if from_welcome {
            self.ever_connected.set(true);
            self.settle_first(Ok(connection));
        }
    }

    fn schedule_retry(self: &Rc<Self>) {
        if self.closed.get() || self.retry_timer.borrow().is_some() {
            return;
        }
        let delay = self.retry_ms.get();
        self.retry_ms.set((delay * 2).min(RETRY_MAX_MS));
        let this = self.clone();
        let timer = rt::time::set_timeout(delay, move || {
            this.retry_timer.take();
            this.dial();
        });
        self.retry_timer.replace(Some(timer));
    }

    /// Stop for good: no more reconnects; waiting requests fail.
    fn close(&self) {
        self.closed.set(true);
        if let Some(timer) = self.retry_timer.take() {
            timer.clear();
        }
        let socket = self.socket.take();
        if let Some(socket) = socket {
            socket.destroy();
        }
        let connection = self.connection.borrow().clone();
        if let Some(connection) = connection {
            connection.reject_waiters(BoxError::new("BOX_RELAY_CLOSED", "The relay connection was closed").into());
        }
    }
}

/// What one relay socket has seen.
struct RelayLink {
    client: Rc<RelayClient>,
    decoder: RelayFrameDecoder,
    welcomed: Cell<bool>,
    mux: RefCell<Option<Rc<BoxMux>>>,
}
impl RelayLink {
    fn receive(&self, socket: &Duplex, chunk: &Bytes) {
        let Ok(frames) = self.decoder.push(chunk) else { return socket.destroy() };
        for frame in frames {
            let mux = self.mux.borrow().clone();
            let text = match frame {
                RelayFrame::Binary { data } => {
                    if let Some(mux) = mux {
                        mux.receive_binary(data);
                    }
                    continue;
                }
                RelayFrame::Text { text } => text,
            };
            let Some(raw) = parse_relay_json(&text) else { continue };
            let kind = raw.get("t").and_then(Value::as_str).unwrap_or_default().to_owned();
            if !self.welcomed.get() {
                if kind == "relay-reject" {
                    let message = raw.get("message").and_then(Value::as_str).unwrap_or("Relay refused");
                    self.client.settle_first(Err(BoxError::new("BOX_RELAY_REJECTED", message).into()));
                    self.client.close();
                    return;
                }
                let welcome = kind == "relay-welcome";
                let Some(state) = box_state(raw, &self.client.box_id).filter(|_| welcome) else { return socket.destroy() };
                self.welcomed.set(true);
                let mux = self.open_mux(socket);
                self.mux.replace(Some(mux.clone()));
                self.client.mux.replace(Some(mux.clone()));
                self.client.retry_ms.set(RETRY_MIN_MS);
                self.client.on_state(&mux, state, true);
                continue;
            }
            let Some(mux) = mux else { continue };
            if kind == "relay-status" {
                if let Some(state) = box_state(raw, &self.client.box_id) {
                    self.client.on_state(&mux, state, false);
                }
                continue;
            }
            if let Some(message) = parse_control_message(&text) {
                mux.receive_control(message);
            }
        }
    }
    fn open_mux(&self, socket: &Duplex) -> Rc<BoxMux> {
        let (client, abandoning) = (self.client.clone(), socket.clone());
        BoxMux::new(
            Rc::new(RelayTransport(socket.clone())),
            MuxHandlers {
                on_event: Some(Rc::new(move |name, data| {
                    let connection = client.connection.borrow().clone();
                    if let Some(connection) = connection {
                        connection.emit_event(name, data);
                    }
                })),
                on_abandon: Some(Rc::new(move |id| {
                    let cancel = RelayLocalMessage::Cancel(RelayCancel { id });
                    abandoning.write(encode_relay_text(&rt::json::stringify(&cancel)));
                })),
                ..Default::default()
            },
        )
    }
}

/// The connection with the client's `close`.
struct RelayConnection {
    client: Rc<RelayClient>,
    connection: Rc<LinkedBoxConnection>,
}
impl BoxRelayConnection for RelayConnection {
    fn close(&self) {
        self.client.close();
    }
}
#[async_trait(?Send)]
impl BoxConnection for RelayConnection {
    fn box_id(&self) -> &str {
        self.connection.box_id()
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.connection.sys()
    }
    fn paths(&self) -> BoxPathMap {
        self.connection.paths()
    }
    fn connected(&self) -> bool {
        self.connection.connected()
    }
    fn agent_version(&self) -> String {
        self.connection.agent_version()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.connection.capabilities()
    }
    fn ssh_host_key(&self) -> Option<String> {
        self.connection.ssh_host_key()
    }
    fn nics(&self) -> Option<Vec<BoxNic>> {
        self.connection.nics()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        self.connection.detached_procs()
    }
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.connection.request_value(method, params, options).await
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.connection.request_raw(method, params, options).await
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        self.connection.exec(options)
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        self.connection.attach(proc_id, from_offset)
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        self.connection.open_tcp(port, host).await
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        self.connection.forward_to_host(box_port, options).await
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        self.connection.open_channel(spec).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.connection.read_file(path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.connection.write_file(path, data, options).await
    }
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
        self.connection.read_tar(path, options).await
    }
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
        self.connection.write_tar(path, tar, options).await
    }
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
        self.connection.on_event(name, listener)
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.connection.on_status(listener)
    }
}

/// A [`BoxConnection`] over the daemon's relay socket for `box_id`.
pub async fn connect_box_relay(socket_path: &str, options: ConnectBoxRelayOptions) -> Result<Rc<dyn BoxRelayConnection>> {
    let client = RelayClient::new(socket_path, &options.box_id);
    let connection = client.start(options.timeout_ms.unwrap_or(30_000), options.signal).await?;
    Ok(Rc::new(RelayConnection { client, connection }))
}

#[cfg(test)]
#[path = "relay_client_test.rs"]
mod relay_client_test;
