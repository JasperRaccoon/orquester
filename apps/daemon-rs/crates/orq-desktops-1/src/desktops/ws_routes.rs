//! Port of apps/daemon/src/desktops/ws-routes.ts
//!
//! Desktop WebSockets (spec §7.2), following the `/ws-devtools` proxy pattern: a child context under the root WebSocket plugin, `?token=`
//! checked after the upgrade (close 1008), a bounded pre-open queue and high-water-mark backpressure.
//!
//! - `/ws-desktop/:id`: opaque RFB relay to the desktop's `vnc.sock`. Binary frames are RFB bytes both ways; client text frames are a control
//!   side channel (`{type:"ping",t}` → `{type:"pong",t}`), never forwarded to the VNC socket.
//! - `/ws-desktop-audio/:id`: the desktop's Opus stream from the audio hub.
//! - `/ws-desktop-voxl/:id` (spec 2026-11-10 §5, R4.4): a `voxl` desktop's voxl `/ws`, frames 1:1 (type and boundaries kept) both ways. The
//!   daemon dials voxl itself on 127.0.0.1 (a VM's through the box link's `tcp` channel) with its password as a Bearer token, a loopback Host
//!   and no Origin; the browser never sees voxl or its password. A viewer's `sz,w,h` is clamped to the desktop size limits. The first viewer
//!   starts voxl, the last one leaving lets it stop.
//!
//! boxes: a VM desktop's RFB socket is in its VM; the relay's upstream is then a stream through the box link (`vnc_stream`) instead of a local
//! connection.
use super::audio::{DesktopAudioSink, DesktopAudioSource, DesktopAudioSubscribe, desktop_audio_state};
use super::voxl::filter_voxl_client_text;
use super::voxl_streams::{AcquireVoxl, VoxlLease};
use bytes::Bytes;
use fastify::{Fastify, Request};
use orq_api_5::api_pkg::{DesktopAudioAvailability, DesktopAudioPong, DesktopAudioStateMessage};
use rt::events::Subscription;
use rt::http::{HttpHeaders, RequestOptions};
use rt::stream::Duplex;
use rt::{LocalBoxFuture, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, PerMessageDeflate, ReadyState, SendOptions, WebSocket};

/// Opens a VM desktop's RFB stream (through its box link).
pub type OpenVncStream = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>;

/// What the desktop sockets reach the desktops through. Each function takes the desktop's id, but `authorize`.
#[derive(Clone)]
pub struct DesktopWsDeps {
    /// True when the token (the `?token=` query value) is a valid credential. The socket is the accepted connection, so the caller can close it
    /// when that credential is revoked.
    pub authorize: Rc<dyn Fn(Option<&str>, &WebSocket) -> bool>,
    /// Path of a RUNNING desktop's RFB unix socket; `None` when unknown or not running.
    pub vnc_socket_path: Rc<dyn Fn(&str) -> Option<String>>,
    /// boxes: how to open a RUNNING VM desktop's RFB stream; answers `None` when it is not one.
    pub vnc_stream: Option<Rc<dyn Fn(&str) -> Option<OpenVncStream>>>,
    /// Audio source of a desktop: its pulse socket when it is running with audio (and, in a VM, how to start the encoder there), the reason
    /// when running without audio, `None` when unknown or not running.
    pub audio_source: Rc<dyn Fn(&str) -> Option<DesktopAudioSource>>,
    pub audio: Rc<dyn DesktopAudioSubscribe>,
    /// voxl: how to get a RUNNING `voxl` desktop's voxl (started for the viewer); answers `None` when it is not one.
    pub voxl_upstream: Option<Rc<dyn Fn(&str) -> Option<AcquireVoxl>>>,
}

/// RFB is stateful: never drop bytes; pause and resume on a high-water mark instead.
const SEND_HWM: usize = 8 * 1024 * 1024;
/// The pre-open client queue is bounded by bytes AND count (fail-closed).
const PENDING_MAX_BYTES: usize = 8 * 1024 * 1024;
const PENDING_MAX_MSGS: usize = 512;
const NOT_RUNNING: &str = "desktop not running";
/// voxl's own cap on one message.
const VOXL_MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const VOXL_UNAVAILABLE: &str = "voxl unavailable";
/// voxl's answer to the relay's upgrade. With the streams' 30 s acquire budget (voxl_streams.rs) the relay has given up before the browser
/// client's 45 s wait for `hello` ends.
const VOXL_HANDSHAKE_TIMEOUT_MS: i64 = 10_000;

/// A client text frame as a JSON object, else `None`.
fn parse_control(data: &[u8]) -> Option<Map<String, Value>> {
    match rt::json::parse(&String::from_utf8_lossy(data)) {
        Ok(Value::Object(message)) => Some(message),
        _ => None,
    }
}

/// A close code that may be sent on: voxl's (or the viewer's) own, else 1000 for "no status" and 1011 for an abnormal end (1005/1006/1015 are
/// never sent on the wire).
fn relay_close_code(code: u16) -> u16 {
    match code {
        1005 => 1000,
        1000..=1003 | 1007..=1014 | 3000..=4999 => code,
        _ => 1011,
    }
}

/// The `?token=` check, after the upgrade; false when the socket was closed (1008).
fn authorized(deps: &DesktopWsDeps, socket: &WebSocket, request: &Request) -> Result<bool> {
    if (deps.authorize)(request.query().get("token"), socket) {
        return Ok(true);
    }
    socket.close_with(1008, "unauthorized")?;
    Ok(false)
}

/// Register the desktop WebSocket routes on a child context (`fastify::register_websocket` already loaded on `app`).
pub async fn register_desktop_ws_routes(app: &Fastify, deps: DesktopWsDeps) -> Result<()> {
    let deps = Rc::new(deps);
    let _ = app.register(move |instance| async move {
        // Each route attaches its client listeners before it returns: a message that arrives before a listener exists is dropped.
        let vnc = deps.clone();
        instance.get_ws("/ws-desktop/:id", move |socket, request| {
            let served = serve_vnc(&vnc, &socket, &request);
            async { served }
        });
        let voxl = deps.clone();
        instance.get_ws("/ws-desktop-voxl/:id", move |socket, request| {
            let served = serve_voxl(&voxl, &socket, &request);
            async { served }
        });
        instance.get_ws("/ws-desktop-audio/:id", move |socket, request| {
            let served = serve_audio(&deps, &socket, &request);
            async { served }
        });
        Ok(())
    });
    Ok(())
}

// /ws-desktop/:id

struct VncRelay {
    socket: WebSocket,
    upstream: RefCell<Option<Duplex>>,
    upstream_open: Cell<bool>,
    closed: Cell<bool>,
    client_paused: Cell<bool>,
    upstream_paused: Cell<bool>,
    /// What the client sent before the upstream was open, bounded.
    pending: RefCell<Vec<Bytes>>,
    pending_bytes: Cell<usize>,
}

fn serve_vnc(deps: &DesktopWsDeps, socket: &WebSocket, request: &Request) -> Result<()> {
    if !authorized(deps, socket, request)? {
        return Ok(());
    }
    let relay = Rc::new(VncRelay {
        socket: socket.clone(),
        upstream: RefCell::default(),
        upstream_open: Cell::new(false),
        closed: Cell::new(false),
        client_paused: Cell::new(false),
        upstream_paused: Cell::new(false),
        pending: RefCell::default(),
        pending_bytes: Cell::new(0),
    });
    let (on_message, on_close, on_error) = (relay.clone(), relay.clone(), relay.clone());
    socket.on_message(move |data, binary| on_message.client_message(data, binary));
    socket.on_close(move |_, _| on_close.close_both(1000, "client closed"));
    socket.on_error(move |_| on_error.close_both(1011, "client error"));

    let id = request.param("id");
    if let Some(path) = (deps.vnc_socket_path)(id) {
        if relay.closed.get() {
            return Ok(());
        }
        let conn = rt::net::create_connection(path);
        relay.follow(conn.as_duplex());
        conn.on_connect(move || relay.opened());
        return Ok(());
    }
    let Some(open_remote) = deps.vnc_stream.as_ref().and_then(|vnc_stream| vnc_stream(id)) else {
        relay.close_both(1011, NOT_RUNNING);
        return Ok(());
    };
    if relay.closed.get() {
        return Ok(());
    }
    // A VM desktop: the stream is open once the box answered the channel.
    let opening = open_remote();
    rt::spawn(async move {
        match opening.await {
            Ok(conn) if relay.closed.get() => conn.destroy(),
            Ok(conn) => {
                relay.follow(&conn);
                if conn.destroyed() {
                    relay.close_both(1011, NOT_RUNNING);
                } else {
                    relay.opened();
                }
            }
            Err(_) => relay.close_both(1011, NOT_RUNNING),
        }
    })
    .detach();
    Ok(())
}

impl VncRelay {
    fn close_both(&self, code: u16, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        _ = self.socket.close_with(code, reason);
        let upstream = self.upstream.take();
        if let Some(upstream) = upstream {
            upstream.destroy();
        }
    }

    fn client_message(self: &Rc<Self>, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        if !binary {
            // Control side channel. The pong is queued behind any RFB bytes already sent, so its round trip includes the video backlog (spec
            // §11.2).
            let Some(message) = parse_control(data) else { return };
            if message.get("type").and_then(Value::as_str) == Some("ping")
                && let Some(t) = message.get("t").filter(|t| t.as_f64().is_some_and(f64::is_finite))
            {
                _ = self.socket.send(rt::json::stringify(&json!({ "type": "pong", "t": t })));
            }
            return;
        }
        if self.upstream_open.get() {
            self.write_upstream(data);
            return;
        }
        self.pending_bytes.set(self.pending_bytes.get() + data.len());
        self.pending.borrow_mut().push(data.clone());
        let messages = self.pending.borrow().len();
        if messages > PENDING_MAX_MSGS || self.pending_bytes.get() > PENDING_MAX_BYTES {
            self.close_both(1011, "desktop buffer overflow");
        }
    }

    /// Client → VNC: pause the client above the HWM until the unix socket drains.
    fn write_upstream(self: &Rc<Self>, data: &Bytes) {
        let Some(upstream) = self.upstream.borrow().clone() else { return };
        upstream.write(data.clone());
        if !self.client_paused.get() && upstream.writable_length() > SEND_HWM {
            self.client_paused.set(true);
            self.socket.pause();
            let relay = self.clone();
            upstream.once_drain(move || {
                relay.client_paused.set(false);
                if !relay.closed.get() {
                    relay.socket.resume();
                }
            });
        }
    }

    fn opened(self: &Rc<Self>) {
        if self.closed.get() {
            return;
        }
        self.upstream_open.set(true);
        for bytes in self.pending.take() {
            self.write_upstream(&bytes);
        }
        self.pending_bytes.set(0);
    }

    /// `conn` is the desktop's RFB stream from here on.
    fn follow(self: &Rc<Self>, conn: &Duplex) {
        *self.upstream.borrow_mut() = Some(conn.clone());
        let relay = self.clone();
        conn.on_data(move |chunk| {
            if relay.closed.get() {
                return;
            }
            // VNC → client: pause the unix socket above the HWM; resume from the send callbacks once the WebSocket has flushed below it.
            let flushed = relay.clone();
            _ = relay.socket.send_cb(chunk.clone(), SendOptions::binary(true), move |_| flushed.client_flushed());
            if !relay.upstream_paused.get() && relay.socket.buffered_amount() > SEND_HWM {
                relay.upstream_paused.set(true);
                relay.with_upstream(|conn| conn.pause());
            }
        });
        let relay = self.clone();
        conn.on_close(move || match relay.upstream_open.get() {
            true => relay.close_both(1000, "desktop closed"),
            false => relay.close_both(1011, NOT_RUNNING),
        });
        let relay = self.clone();
        conn.on_error(move |_| relay.close_both(1011, if relay.upstream_open.get() { "desktop connection error" } else { NOT_RUNNING }));
    }

    fn client_flushed(&self) {
        if self.upstream_paused.get() && !self.closed.get() && self.socket.buffered_amount() <= SEND_HWM {
            self.upstream_paused.set(false);
            self.with_upstream(|conn| conn.resume());
        }
    }

    fn with_upstream(&self, f: impl FnOnce(&Duplex)) {
        let upstream = self.upstream.borrow().clone();
        if let Some(upstream) = upstream {
            f(&upstream);
        }
    }
}

// /ws-desktop-voxl/:id

/// A frame on its way to voxl.
#[derive(Clone)]
struct VoxlFrame {
    data: Bytes,
    binary: bool,
}

struct VoxlRelay {
    socket: WebSocket,
    upstream: RefCell<Option<WebSocket>>,
    lease: RefCell<Option<VoxlLease>>,
    closed: Cell<bool>,
    client_paused: Cell<bool>,
    upstream_paused: Cell<bool>,
    /// What the viewer sent before voxl answered, bounded.
    pending: RefCell<Vec<VoxlFrame>>,
    pending_bytes: Cell<usize>,
}

fn serve_voxl(deps: &DesktopWsDeps, socket: &WebSocket, request: &Request) -> Result<()> {
    if !authorized(deps, socket, request)? {
        return Ok(());
    }
    let relay = Rc::new(VoxlRelay {
        socket: socket.clone(),
        upstream: RefCell::default(),
        lease: RefCell::default(),
        closed: Cell::new(false),
        client_paused: Cell::new(false),
        upstream_paused: Cell::new(false),
        pending: RefCell::default(),
        pending_bytes: Cell::new(0),
    });
    let (on_message, on_close, on_error) = (relay.clone(), relay.clone(), relay.clone());
    socket.on_message(move |data, binary| on_message.client_message(data, binary));
    socket.on_close(move |code, reason| on_close.close_both(code, &String::from_utf8_lossy(reason)));
    socket.on_error(move |_| on_error.close_both(1011, "client error"));

    let Some(acquire) = deps.voxl_upstream.as_ref().and_then(|voxl_upstream| voxl_upstream(request.param("id"))) else {
        relay.close_both(1011, VOXL_UNAVAILABLE);
        return Ok(());
    };
    rt::spawn(async move { relay.dial(acquire).await }).detach();
    Ok(())
}

impl VoxlRelay {
    fn close_both(&self, code: u16, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        _ = self.socket.close_with(relay_close_code(code), reason);
        let upstream = self.upstream.take();
        if let Some(upstream) = upstream {
            if upstream.is_open() {
                _ = upstream.close_with(relay_close_code(code), reason);
            } else {
                upstream.terminate();
            }
        }
        let lease = self.lease.take();
        if let Some(lease) = lease {
            (lease.release)();
        }
    }

    fn client_message(self: &Rc<Self>, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        let data = if binary {
            data.clone()
        } else {
            match filter_voxl_client_text(&String::from_utf8_lossy(data)) {
                Some(text) => text.into(),
                None => return,
            }
        };
        let frame = VoxlFrame { data, binary };
        let upstream = self.upstream.borrow().clone();
        if let Some(upstream) = upstream.filter(WebSocket::is_open) {
            self.send_upstream(&upstream, frame);
            return;
        }
        self.pending_bytes.set(self.pending_bytes.get() + frame.data.len());
        self.pending.borrow_mut().push(frame);
        let messages = self.pending.borrow().len();
        if messages > PENDING_MAX_MSGS || self.pending_bytes.get() > PENDING_MAX_BYTES {
            self.close_both(1011, "desktop buffer overflow");
        }
    }

    /// Viewer → voxl: pause the viewer above the HWM until voxl's socket has flushed.
    fn send_upstream(self: &Rc<Self>, upstream: &WebSocket, frame: VoxlFrame) {
        let relay = self.clone();
        _ = upstream.send_cb(frame.data, SendOptions::binary(frame.binary), move |_| relay.upstream_flushed());
        if !self.client_paused.get() && upstream.buffered_amount() > SEND_HWM {
            self.client_paused.set(true);
            self.socket.pause();
        }
    }

    fn upstream_flushed(&self) {
        let flushed = self.upstream.borrow().as_ref().is_some_and(|upstream| upstream.buffered_amount() <= SEND_HWM);
        if self.client_paused.get() && !self.closed.get() && flushed {
            self.client_paused.set(false);
            self.socket.resume();
        }
    }

    /// Gets the viewer its voxl, connects to it and relays.
    async fn dial(self: &Rc<Self>, acquire: AcquireVoxl) {
        let Ok(held) = acquire().await else { return self.close_both(1011, VOXL_UNAVAILABLE) };
        if self.closed.get() {
            (held.release)();
            return;
        }
        *self.lease.borrow_mut() = Some(held.clone());
        let Ok(stream) = (held.connect)().await else { return self.close_both(1011, VOXL_UNAVAILABLE) };
        if self.closed.get() {
            stream.destroy();
            return;
        }
        let connected = stream.clone();
        // Host: 127.0.0.1:<port> (voxl answers IPs and localhost); no Origin (any foreign one is refused).
        let options = ClientOptions {
            headers: HttpHeaders::from([("Authorization", format!("Bearer {}", held.password))]).into(),
            per_message_deflate: PerMessageDeflate::Off,
            max_payload: Some(VOXL_MAX_PAYLOAD as i64),
            handshake_timeout: Some(VOXL_HANDSHAKE_TIMEOUT_MS),
            // The stream is already connected (this machine's TCP, or a VM's `tcp` channel).
            request: RequestOptions { create_connection: Some(Rc::new(move |_| Ok(connected.clone().into()))), ..Default::default() },
            ..Default::default()
        };
        let Ok(ws) = WebSocket::new(&format!("ws://127.0.0.1:{}/ws", held.port), options) else {
            stream.destroy();
            return self.close_both(1011, VOXL_UNAVAILABLE);
        };
        *self.upstream.borrow_mut() = Some(ws.clone());
        let relay = self.clone();
        ws.on_open(move || {
            if relay.closed.get() {
                return;
            }
            let Some(upstream) = relay.upstream.borrow().clone() else { return };
            for frame in relay.pending.take() {
                relay.send_upstream(&upstream, frame);
            }
            relay.pending_bytes.set(0);
        });
        let relay = self.clone();
        ws.on_message(move |data, binary| relay.voxl_message(data, binary));
        let relay = self.clone();
        ws.on_close(move |code, reason| {
            let reason = String::from_utf8_lossy(reason);
            relay.close_both(code, if reason.is_empty() { "voxl closed" } else { &reason });
        });
        let relay = self.clone();
        ws.on_unexpected_response(move |_, _| relay.close_both(1011, VOXL_UNAVAILABLE));
        let relay = self.clone();
        ws.on_error(move |_| relay.close_both(1011, VOXL_UNAVAILABLE));
    }

    /// voxl → viewer: pause voxl's socket above the HWM; resume from the send callbacks once the viewer's socket has flushed below it.
    fn voxl_message(self: &Rc<Self>, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        let relay = self.clone();
        _ = self.socket.send_cb(data.clone(), SendOptions::binary(binary), move |_| relay.client_flushed());
        if !self.upstream_paused.get() && self.socket.buffered_amount() > SEND_HWM {
            self.upstream_paused.set(true);
            self.with_upstream(WebSocket::pause);
        }
    }

    fn client_flushed(&self) {
        if self.upstream_paused.get() && !self.closed.get() && self.socket.buffered_amount() <= SEND_HWM {
            self.upstream_paused.set(false);
            self.with_upstream(WebSocket::resume);
        }
    }

    fn with_upstream(&self, f: impl FnOnce(&WebSocket)) {
        let upstream = self.upstream.borrow().clone();
        if let Some(upstream) = upstream {
            f(&upstream);
        }
    }
}

// /ws-desktop-audio/:id

struct AudioSocket {
    socket: WebSocket,
    unsubscribe: RefCell<Option<Subscription>>,
    closed: Cell<bool>,
}

fn serve_audio(deps: &DesktopWsDeps, socket: &WebSocket, request: &Request) -> Result<()> {
    if !authorized(deps, socket, request)? {
        return Ok(());
    }
    let audio = Rc::new(AudioSocket { socket: socket.clone(), unsubscribe: RefCell::default(), closed: Cell::new(false) });
    let (on_message, on_close, on_error) = (audio.clone(), audio.clone(), audio.clone());
    socket.on_message(move |data, binary| {
        if !binary && parse_control(data).is_some_and(|message| message.get("type").and_then(Value::as_str) == Some("ping")) {
            on_message.send_text(&DesktopAudioPong {});
        }
    });
    socket.on_close(move |_, _| on_close.finish());
    socket.on_error(move |_| {
        on_error.finish();
        _ = on_error.socket.close_with(1011, "client error");
    });

    let id = request.param("id");
    let (pulse_socket_path, spawn) = match (deps.audio_source)(id) {
        None => {
            audio.closed.set(true);
            return socket.close_with(1011, NOT_RUNNING);
        }
        Some(DesktopAudioSource::Unavailable(reason)) => {
            // Stay open: the client keeps pinging, and the tab shows the reason.
            audio.send_text(&desktop_audio_state(DesktopAudioAvailability::Unavailable, Some(&reason)));
            return Ok(());
        }
        Some(DesktopAudioSource::Pulse { pulse_socket_path, spawn }) => (pulse_socket_path, spawn),
    };
    let off = deps.audio.subscribe(id, &pulse_socket_path, audio.clone(), spawn);
    if audio.closed.get() {
        off.off();
    } else {
        *audio.unsubscribe.borrow_mut() = Some(off);
    }
    Ok(())
}

impl AudioSocket {
    fn is_open(&self) -> bool {
        !self.closed.get() && self.socket.ready_state() == ReadyState::Open
    }
    fn send_text(&self, message: &impl Serialize) {
        if self.is_open() {
            _ = self.socket.send(rt::json::stringify(message));
        }
    }
    fn finish(&self) {
        if self.closed.replace(true) {
            return;
        }
        let unsubscribe = self.unsubscribe.take();
        if let Some(unsubscribe) = unsubscribe {
            unsubscribe.off();
        }
    }
}
impl DesktopAudioSink for AudioSocket {
    fn send(&self, packet: Bytes) -> Result<()> {
        if !self.is_open() {
            return Ok(());
        }
        self.socket.send_with(packet, SendOptions::binary(true))
    }
    fn buffered_amount(&self) -> usize {
        self.socket.buffered_amount()
    }
    fn send_state(&self, state: &DesktopAudioStateMessage) -> Result<()> {
        self.send_text(state);
        Ok(())
    }
    fn close(&self) {
        self.finish();
        _ = self.socket.close_with(1011, NOT_RUNNING);
    }
}

#[cfg(test)]
#[path = "ws_routes_test.rs"]
mod ws_routes_test;
#[cfg(test)]
#[path = "ws_routes_voxl_test.rs"]
mod ws_routes_voxl_test;
