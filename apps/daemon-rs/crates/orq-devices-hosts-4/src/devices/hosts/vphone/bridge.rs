//! Port of apps/daemon/src/devices/hosts/vphone/bridge.ts: the vphone streaming bridge, a loopback HTTP + WebSocket server in the daemon, one
//! per vphone host, that speaks the serve-sim endpoints the Device panel already uses, so a research VM streams and takes input through the
//! ordinary hub proxy (`DeviceHost::hub_origin` points here; the proxy adds `hub_token` as `Authorization: Bearer`, which every request must
//! carry).
//!
//! | serve-sim (panel side) | vphone (VM side, through the box forward) |
//! |---|---|
//! | `GET /vendor/serve-sim/helper/<id>/stream.avcc` | `WS /v1/host/screen`: one `{codec:"h264", box, fps, bitrate, key}` pull per frame; each answer re-emitted as avcc envelopes (`screen_protocol.rs`) |
//! | `GET /vendor/serve-sim/helper/<id>/stream.mjpeg` | `screen.screenshot` JPEGs as `multipart/x-mixed-replace` parts |
//! | `POST /vendor/serve-sim/api/screenshot?device=<id>` | one `screen.screenshot` JPEG (the fleet view's thumbnail, through the daemon or the hub proxy) |
//! | `WS /vendor/serve-sim/helper/ws?device=<id>` | `WS /v1/events`: `0x83` admitted and `0x82` screen config down; `0x03` touch → `input.touch {phase, x, y, normalized: true}`, `0x04` button → `input.button`, `0x06` key → `input.hid {page: 7, usage, down}`, a text frame `{"type":"text","text"}` → `input.type` (the screen config's `acceptsText` tells the panel so: a paste is one frame per chunk, not hundreds of keys) |
//!
//! Input is sent one request at a time (vphoned runs requests concurrently; touches must stay in order), and queued moves collapse into the
//! latest. Frames are pulled only while the client keeps up, so a slow viewer never builds a backlog.
use super::agent_actions::VphoneScreenSize;
use super::guest_client::{VphoneCallOptions, VphoneGuestClient, VphoneSocketPath, record_of};
use super::screen_protocol::{
    HostScreenCodec, HostScreenRequest, HostScreenStatus, HostScreenToAvcc, MJPEG_BOUNDARY, decode_screen_reply, encode_screen_request, mjpeg_part,
};
use bytes::Bytes;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::crypto::timing_safe_equal;
use rt::http::{HttpHeaders, IncomingMessage, Server, ServerResponse, Socket, create_server};
use rt::json::{Map, Value, number, truthy_opt};
use rt::time::{Timer, now_ms, set_interval, timeout};
use rt::uri::decode_uri_component;
use rt::url::Url;
use rt::{Deferred, Error, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use ws::{PerMessageDeflate, ReadyState, ServerOptions, WebSocket, WebSocketServer};

/// serve-sim helper socket tags (`packages/ui/src/components/device/stream/serveSimInput.ts`).
const TAG_TOUCH: u8 = 0x03;
const TAG_BUTTON: u8 = 0x04;
const TAG_KEY: u8 = 0x06;
const TAG_SCREEN_CONFIG: u8 = 0x82;
const TAG_INPUT_ADMITTED: u8 = 0x83;

/// USB HID keyboard page.
const HID_KEYBOARD_PAGE: i64 = 7;

/// A VM the bridge serves.
#[derive(Clone)]
pub struct VphoneBridgeDevice {
    pub client: Rc<VphoneGuestClient>,
    /// The screen in points (portrait), when known.
    pub screen: Option<VphoneScreenSize>,
}

/// The box frames are fitted into (no enlarging).
const FRAME_BOX: [i64; 2] = [1600, 1600];
const STREAM_FPS: i64 = 30;
const STREAM_BITRATE: i64 = 6_000_000;
/// Least time between two MJPEG screenshots.
const MJPEG_INTERVAL_MS: i64 = 250;

/// What [`VphoneBridge::new`] takes.
#[derive(Clone)]
pub struct VphoneBridgeOptions {
    /// What the proxy sends as `Authorization: Bearer`.
    pub token: String,
    /// A device the bridge serves (`orq-<leaseId>`), or `None`.
    pub device: Rc<dyn Fn(&str) -> Option<VphoneBridgeDevice>>,
    pub logger: Rc<dyn Logger>,
}

/// Pulls in flight at once on `/v1/host/screen` (vphoned refuses more than 16 waiting).
const MAX_IN_FLIGHT: i64 = 2;
const MAX_INPUT_QUEUE: usize = 256;
const INPUT_PATH: &str = "/vendor/serve-sim/helper/ws";
const SCREENSHOT_PATH: &str = "/vendor/serve-sim/api/screenshot";
const SCREENSHOT_TIMEOUT_MS: i64 = 30_000;

/// A stream or input socket being served.
trait BridgeSession {
    fn close(&self);
}

/// The bridge of one vphone host.
pub struct VphoneBridge {
    this: Weak<Self>,
    options: VphoneBridgeOptions,
    server: RefCell<Option<Server>>,
    /// No server of its own, no compression, messages of 64 KiB at most; made by `start`.
    wss: RefCell<Option<WebSocketServer>>,
    origin: RefCell<Option<String>>,
    closed: Cell<bool>,
    sessions: RefCell<Vec<Rc<dyn BridgeSession>>>,
}
impl VphoneBridge {
    /// Nothing listens before [`VphoneBridge::start`].
    pub fn new(options: VphoneBridgeOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            server: RefCell::default(),
            wss: RefCell::default(),
            origin: RefCell::default(),
            closed: Cell::new(false),
            sessions: RefCell::default(),
        })
    }

    /// Listen on 127.0.0.1 (an OS-chosen port); answers the origin. Fails once closed.
    pub async fn start(&self) -> rt::Result<String> {
        if let Some(origin) = self.origin() {
            return Ok(origin);
        }
        if self.closed.get() {
            return Err(Error::new("the vphone bridge is closed"));
        }
        let wss = WebSocketServer::new(ServerOptions {
            no_server: true,
            per_message_deflate: PerMessageDeflate::Off,
            max_payload: Some(64 * 1024),
            ..Default::default()
        })?;
        self.wss.replace(Some(wss));
        let this = self.this.clone();
        let server = create_server(move |request, response| {
            if let Some(this) = this.upgrade()
                && let Err(error) = this.handle_http(request, response)
            {
                rt::tick::uncaught(&error);
            }
        });
        let this = self.this.clone();
        server.on_upgrade(move |request, socket, head| {
            if let Some(this) = this.upgrade()
                && let Err(error) = this.handle_upgrade(request, socket, head)
            {
                rt::tick::uncaught(&error);
            }
        });
        server.listen((0, "127.0.0.1")).await?;
        if self.closed.get() {
            // Closed while it was starting.
            let _ = server.close().await;
            return Err(Error::new("the vphone bridge is closed"));
        }
        let origin = format!("http://127.0.0.1:{}", server.port());
        self.server.replace(Some(server));
        self.origin.replace(Some(origin.clone()));
        Ok(origin)
    }

    /// `http://127.0.0.1:<port>` while listening.
    pub fn origin(&self) -> Option<String> {
        self.origin.borrow().clone()
    }

    /// End every stream and socket and stop listening, for good.
    pub async fn close(&self) {
        self.closed.set(true);
        self.origin.replace(None);
        let sessions = self.sessions.borrow().clone();
        for session in sessions {
            session.close();
        }
        let clients = self.wss.borrow().as_ref().map(WebSocketServer::clients).unwrap_or_default();
        for client in clients {
            client.terminate();
        }
        if let Some(server) = self.server.take() {
            server.close_all_connections();
            let _ = server.close().await;
        }
    }

    /// The session ended: it is not kept any more.
    fn ended(&self, session: *const ()) {
        self.sessions.borrow_mut().retain(|kept| Rc::as_ptr(kept).cast::<()>() != session);
    }

    fn authorized(&self, request: &IncomingMessage) -> bool {
        let Some(given) = request.header("authorization") else { return false };
        let expected = format!("Bearer {}", self.options.token);
        given.len() == expected.len() && timing_safe_equal(given.as_bytes(), expected.as_bytes()).unwrap_or(false)
    }

    fn handle_http(&self, request: &IncomingMessage, response: &ServerResponse) -> rt::Result<()> {
        if !self.authorized(request) {
            return answer(response, 401, "unauthorized");
        }
        let url = Url::parse_with_base(&request.url(), "http://bridge")?;
        if url.pathname() == SCREENSHOT_PATH {
            let (options, request, response) = (self.options.clone(), request.clone(), response.clone());
            let id = url.search_params().get("device").unwrap_or_default().to_owned();
            rt::spawn(async move {
                if let Err(error) = screenshot(options, request, response, id).await {
                    rt::tick::uncaught(&error);
                }
            })
            .detach();
            return Ok(());
        }
        let Some(found) = rt::re!(r"^\/vendor\/serve-sim\/helper\/([^/]+)\/(stream\.avcc|stream\.mjpeg)$").exec(url.pathname()) else {
            return answer(response, 404, "not found");
        };
        let method = request.method();
        if method != "GET" && method != "HEAD" {
            response.write_head(405, HttpHeaders::from([("allow", "GET, HEAD")]))?.end();
            return Ok(());
        }
        let id = decode_uri_component(found.str(1))?;
        let Some(device) = (self.options.device)(&id) else { return answer(response, 404, "unknown device") };
        let avcc = found.str(2) == "stream.avcc";
        let type_ = if avcc { "application/octet-stream".to_owned() } else { format!("multipart/x-mixed-replace; boundary={MJPEG_BOUNDARY}") };
        response.write_head(200, HttpHeaders::from([("content-type", type_), ("cache-control", "no-store, no-transform".to_owned())]))?;
        if method == "HEAD" {
            response.end();
            return Ok(());
        }
        let (bridge, logger) = (self.this.clone(), self.options.logger.clone());
        if avcc {
            let pump = H264Pump::new(&device, response, logger, bridge)?;
            self.sessions.borrow_mut().push(pump.clone());
            pump.start();
        } else {
            let pump = Rc::new(MjpegPump { abort: AbortController::new(), device, out: response.clone(), logger, bridge });
            self.sessions.borrow_mut().push(pump.clone());
            pump.start();
        }
        Ok(())
    }

    fn handle_upgrade(&self, request: &IncomingMessage, socket: &Socket, head: &Bytes) -> rt::Result<()> {
        let refuse = |status: i64, text: &str| {
            socket.end_with(format!("HTTP/1.1 {status} {text}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"));
            Ok(())
        };
        if !self.authorized(request) {
            return refuse(401, "Unauthorized");
        }
        let url = Url::parse_with_base(&request.url(), "http://bridge")?;
        if url.pathname() != INPUT_PATH {
            return refuse(404, "Not Found");
        }
        let Some(device) = (self.options.device)(url.search_params().get("device").unwrap_or_default()) else { return refuse(404, "Not Found") };
        let Some(wss) = self.wss.borrow().clone() else { return refuse(404, "Not Found") };
        let this = self.this.clone();
        wss.handle_upgrade(request, socket, head, move |panel, _| {
            let Some(bridge) = this.upgrade() else { return };
            match InputRelay::new(device, panel, bridge.options.logger.clone(), this) {
                Ok(relay) => {
                    bridge.sessions.borrow_mut().push(relay.clone());
                    relay.start();
                }
                Err(error) => rt::tick::uncaught(&error),
            }
        })
    }
}

/// A plain-text answer.
fn answer(response: &ServerResponse, status: i64, text: &str) -> rt::Result<()> {
    response.write_head(status, HttpHeaders::from([("content-type", "text/plain")]))?.end_with(text);
    Ok(())
}

/// The JPEG of a `screen.screenshot` result.
fn jpeg_of(result: &Map<String, Value>) -> Option<Vec<u8>> {
    let jpeg = rt::base64::decode(result.get("data")?.as_str()?);
    (jpeg.len() >= 3 && jpeg.starts_with(&[0xff, 0xd8])).then_some(jpeg)
}

/// serve-sim's `POST /api/screenshot?device=`: the device's screen as one JPEG (`screen.screenshot`).
async fn screenshot(options: VphoneBridgeOptions, request: IncomingMessage, response: ServerResponse, id: String) -> rt::Result<()> {
    request.resume();
    if request.method() != "POST" {
        response.write_head(405, HttpHeaders::from([("allow", "POST")]))?.end();
        return Ok(());
    }
    if id.is_empty() {
        return answer(&response, 400, "name the device");
    }
    let Some(device) = (options.device)(&id) else { return answer(&response, 404, "unknown device") };
    let abort = AbortController::new();
    let signal = abort.signal();
    response.once_close(move || abort.abort());
    let call = VphoneCallOptions { signal: Some(signal.clone()), timeout_ms: Some(SCREENSHOT_TIMEOUT_MS) };
    let answered = match device.client.call("screen.screenshot", Map::new(), call).await {
        Ok(result) => match jpeg_of(&result) {
            None => answer(&response, 502, "the research iPhone answered no JPEG"),
            Some(jpeg) => {
                let length = jpeg.len().to_string();
                let headers = HttpHeaders::from([("content-type", "image/jpeg"), ("content-length", &*length), ("cache-control", "no-store")]);
                response.write_head(200, headers).map(|response| response.end_with(jpeg))
            }
        },
        Err(error) => Err(error),
    };
    let Err(error) = answered else { return Ok(()) };
    if signal.aborted() || response.headers_sent() {
        response.destroy();
        return Ok(());
    }
    options.logger.warn(&format!("[devices] vphone screenshot failed {}", error.message()));
    answer(&response, 502, "the research iPhone did not answer")
}

/// One `stream.avcc` subscriber: its own `/v1/host/screen` socket (its own encoder, session 1, a key frame first). The bridge's sessions
/// keep it until it closes; its listeners do not.
struct H264Pump {
    this: Weak<Self>,
    guest: WebSocket,
    out: ServerResponse,
    logger: Rc<dyn Logger>,
    bridge: Weak<VphoneBridge>,
    convert: HostScreenToAvcc,
    timer: RefCell<Option<Timer>>,
    in_flight: Cell<i64>,
    next_id: Cell<i64>,
    want_key: Cell<bool>,
    closed: Cell<bool>,
}
impl H264Pump {
    fn new(device: &VphoneBridgeDevice, out: &ServerResponse, logger: Rc<dyn Logger>, bridge: Weak<VphoneBridge>) -> rt::Result<Rc<Self>> {
        let guest = device.client.open_socket(VphoneSocketPath::HostScreen)?;
        Ok(Rc::new_cyclic(|this| Self {
            this: this.clone(),
            guest,
            out: out.clone(),
            logger,
            bridge,
            convert: HostScreenToAvcc::new(),
            timer: RefCell::default(),
            in_flight: Cell::new(0),
            next_id: Cell::new(1),
            want_key: Cell::new(true),
            closed: Cell::new(false),
        }))
    }

    /// Runs `f` on the pump while it is kept.
    fn listener(&self, f: impl Fn(&Self) + 'static) -> impl Fn() + 'static {
        let this = self.this.clone();
        move || {
            if let Some(this) = this.upgrade() {
                f(&this);
            }
        }
    }

    fn start(&self) {
        let every = (rt::num::round(1000.0 / STREAM_FPS as f64) as i64).max(5);
        self.guest.on_open(self.listener(move |this| {
            this.timer.replace(Some(set_interval(every, this.listener(Self::pull))));
            this.pull();
        }));
        let this = self.this.clone();
        self.guest.on_message(move |data, binary| {
            if let Some(this) = this.upgrade() {
                this.on_reply(data, binary);
            }
        });
        let close = self.listener(Self::close);
        self.guest.on_error(move |_| close());
        let close = self.listener(Self::close);
        self.guest.on_close(move |_, _| close());
        let this = self.this.clone();
        self.guest.on_unexpected_response(move |_, response| {
            if let Some(this) = this.upgrade() {
                this.logger.warn(&format!("[devices] vphone screen socket refused ({})", response.status_code()));
                this.close();
            }
        });
        self.out.on_close(self.listener(Self::close));
    }

    fn pull(&self) {
        if self.closed.get() || !self.guest.is_open() || self.in_flight.get() >= MAX_IN_FLIGHT || self.out.writable_need_drain() {
            return;
        }
        let key = self.want_key.replace(false);
        self.in_flight.set(self.in_flight.get() + 1);
        let id = self.next_id.replace(self.next_id.get() + 1);
        let request = HostScreenRequest { id, codec: HostScreenCodec::H264, box_: FRAME_BOX, fps: STREAM_FPS, bitrate: STREAM_BITRATE, key };
        let _ = self.guest.send(encode_screen_request(&request));
    }

    fn on_reply(&self, data: &Bytes, binary: bool) {
        if !binary || self.closed.get() {
            return;
        }
        self.in_flight.set((self.in_flight.get() - 1).max(0));
        let reply = match decode_screen_reply(data) {
            Ok(reply) => reply,
            Err(error) => {
                self.logger.warn(&format!("[devices] vphone sent a malformed screen frame {}", error.message()));
                self.close();
                return;
            }
        };
        if let Some(error) = &reply.header.error {
            match error.code.as_str() {
                "encoder_failed" => {
                    self.want_key.set(true);
                    self.convert.reset_key();
                }
                "too_many_requests" | "display_unavailable" => {}
                // codec_unavailable (no H.264 encoder) or bad_request: the panel falls back to MJPEG.
                code => {
                    self.logger.warn(str16::trim(&format!("[devices] vphone screen stream ended: {code} {}", error.message)));
                    self.close();
                }
            }
            return;
        }
        let envelopes = self.convert.convert(&reply);
        if reply.header.status == Some(HostScreenStatus::Frame) && envelopes.is_empty() {
            // A delta before the first key frame, or an unusable frame: start over from a key frame.
            self.want_key.set(true);
            self.convert.reset_key();
            return;
        }
        for envelope in envelopes {
            self.out.write(envelope);
        }
    }
}
impl BridgeSession for H264Pump {
    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        if let Some(bridge) = self.bridge.upgrade() {
            bridge.ended(self.this.as_ptr().cast());
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if matches!(self.guest.ready_state(), ReadyState::Open | ReadyState::Connecting) {
            self.guest.terminate();
        }
        if !self.out.writable_ended() {
            self.out.end();
        }
    }
}

/// One `stream.mjpeg` subscriber: screenshots, one at a time, no faster than the client reads them.
struct MjpegPump {
    abort: AbortController,
    device: VphoneBridgeDevice,
    out: ServerResponse,
    logger: Rc<dyn Logger>,
    bridge: Weak<VphoneBridge>,
}
impl MjpegPump {
    fn start(self: &Rc<Self>) {
        let abort = self.abort.clone();
        self.out.on_close(move || abort.abort());
        let this = self.clone();
        rt::spawn(async move {
            this.run().await;
            if let Some(bridge) = this.bridge.upgrade() {
                bridge.ended(Rc::as_ptr(&this).cast());
            }
        })
        .detach();
    }

    async fn run(&self) {
        let signal = self.abort.signal();
        let mut failures = 0;
        while !signal.aborted() {
            let started = now_ms();
            let call = VphoneCallOptions { signal: Some(signal.clone()), timeout_ms: Some(SCREENSHOT_TIMEOUT_MS) };
            match self.device.client.call("screen.screenshot", Map::new(), call).await {
                Ok(result) => match jpeg_of(&result) {
                    Some(jpeg) => {
                        failures = 0;
                        if !self.out.write(mjpeg_part(&jpeg)) {
                            drained(&self.out, &signal).await;
                        }
                    }
                    None => failures += 1,
                },
                Err(error) => {
                    if signal.aborted() {
                        break;
                    }
                    failures += 1;
                    if failures == 1 {
                        self.logger.warn(&format!("[devices] vphone screenshot failed {}", error.message()));
                    }
                }
            }
            if failures >= 5 {
                break;
            }
            let interval = MJPEG_INTERVAL_MS * if failures > 0 { 4 } else { 1 };
            timeout((interval - (now_ms() - started)).max(0), signal.wait()).await;
        }
        if !self.out.writable_ended() {
            self.out.end();
        }
    }
}
impl BridgeSession for MjpegPump {
    fn close(&self) {
        self.abort.abort();
    }
}

/// `out` drained, closed, or nobody waits for it any more.
async fn drained(out: &ServerResponse, signal: &AbortSignal) {
    let done = Deferred::new();
    let resolver = || {
        let done = done.clone();
        move || {
            done.resolve(());
        }
    };
    let (drain, close, aborted) = (out.once_drain(resolver()), out.once_close(resolver()), resolver());
    let abort = signal.on_abort(move |_| aborted());
    done.promise().await;
    drain.off();
    close.off();
    signal.off(abort);
}

/// An input on its way to the VM.
struct GuestInput {
    method: &'static str,
    params: Map<String, Value>,
    move_: bool,
}

/// One panel input socket, relayed to the VM's `/v1/events` socket. The bridge's sessions keep it until it closes; its listeners do not.
struct InputRelay {
    this: Weak<Self>,
    device: VphoneBridgeDevice,
    panel: WebSocket,
    guest: WebSocket,
    logger: Rc<dyn Logger>,
    bridge: Weak<VphoneBridge>,
    pending: RefCell<HashMap<String, Deferred<()>>>,
    queue: RefCell<VecDeque<GuestInput>>,
    sending: Cell<bool>,
    next_id: Cell<i64>,
    closed: Cell<bool>,
    warned: Cell<bool>,
    warned_full: Cell<bool>,
    /// What is pressed on the VM once the queue is sent: `None` the touch, else a key's usage.
    held: RefCell<HashSet<Option<i64>>>,
}
impl InputRelay {
    fn new(device: VphoneBridgeDevice, panel: &WebSocket, logger: Rc<dyn Logger>, bridge: Weak<VphoneBridge>) -> rt::Result<Rc<Self>> {
        let guest = device.client.open_socket(VphoneSocketPath::Events)?;
        Ok(Rc::new_cyclic(|this| Self {
            this: this.clone(),
            device,
            panel: panel.clone(),
            guest,
            logger,
            bridge,
            pending: RefCell::default(),
            queue: RefCell::default(),
            sending: Cell::new(false),
            next_id: Cell::new(1),
            closed: Cell::new(false),
            warned: Cell::new(false),
            warned_full: Cell::new(false),
            held: RefCell::default(),
        }))
    }

    /// Runs `f` on the relay while it is kept.
    fn listener(&self, f: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let this = self.this.clone();
        move || {
            if let Some(this) = this.upgrade() {
                f(&this);
            }
        }
    }

    fn start(&self) {
        self.guest.on_open(self.listener(|this| {
            if this.closed.get() {
                return;
            }
            let screen = this.device.screen.unwrap_or(VphoneScreenSize { width: 402.0, height: 874.0 });
            let _ = this.panel.send(vec![TAG_INPUT_ADMITTED]);
            let config = json!({ "width": number(screen.width), "height": number(screen.height), "orientation": "portrait", "acceptsText": true });
            let _ = this.panel.send(tagged(TAG_SCREEN_CONFIG, &config));
        }));
        let this = self.this.clone();
        self.guest.on_message(move |data, binary| {
            if let Some(this) = this.upgrade().filter(|_| !binary) {
                this.on_guest(data);
            }
        });
        let close = self.listener(|this| this.close_with(1011, "device input unavailable"));
        self.guest.on_error(move |_| close());
        let close = self.listener(|this| this.close_with(1011, "device input closed"));
        self.guest.on_close(move |_, _| close());
        let close = self.listener(|this| this.close_with(1011, "device input refused"));
        self.guest.on_unexpected_response(move |_, _| close());
        let this = self.this.clone();
        self.panel.on_message(move |data, binary| {
            if let Some(this) = this.upgrade() {
                this.on_panel(data, binary);
            }
        });
        let close = self.listener(|this| this.close());
        self.panel.on_close(move |_, _| close());
        let close = self.listener(|this| this.close());
        self.panel.on_error(move |_| close());
    }

    fn on_guest(&self, data: &[u8]) {
        let Some(message) = record_of(data) else { return };
        let Some(id) = message.get("id").and_then(Value::as_str).filter(|_| message.get("type").and_then(Value::as_str) == Some("response")) else { return };
        let done = self.pending.borrow_mut().remove(id);
        if truthy_opt(message.get("error")) && !self.warned.replace(true) {
            let text = message.get("error").and_then(|error| error.get("message")?.as_str()).unwrap_or("error");
            self.logger.warn(&format!("[devices] vphone refused input: {text}"));
        }
        if let Some(done) = done {
            done.resolve(());
        }
    }

    fn on_panel(&self, bytes: &[u8], binary: bool) {
        if !binary {
            let Some(message) = record_of(bytes).filter(|message| message.get("type").and_then(Value::as_str) == Some("text")) else { return };
            if let Some(text) = message.get("text").and_then(Value::as_str).filter(|text| !text.is_empty() && str16::len(text) <= 4000) {
                self.enqueue("input.type", params([("text", text.into())]));
            }
            return;
        }
        let Some((tag, payload)) = bytes.split_first() else { return };
        let Some(payload) = record_of(payload) else { return };
        for (method, params) in map_panel_input(*tag, &payload) {
            self.enqueue(method, params);
        }
    }

    fn enqueue(&self, method: &'static str, params: Map<String, Value>) {
        if self.closed.get() {
            return;
        }
        let move_ = method == "input.touch" && params.get("phase").and_then(Value::as_str) == Some("move");
        {
            let mut queue = self.queue.borrow_mut();
            let room = queue.len() < MAX_INPUT_QUEUE;
            match queue.back_mut() {
                Some(last) if move_ && last.move_ => last.params = params,
                _ if self.admits(&params, room) => queue.push_back(GuestInput { method, params, move_ }),
                _ => {}
            }
        }
        self.drain();
    }

    /// Whether the queue takes this input. A full one takes only the release of what is held, so nothing stays pressed on the VM.
    fn admits(&self, params: &Map<String, Value>, room: bool) -> bool {
        let name = params.get("usage").and_then(Value::as_i64);
        let is = |down: bool, phase: &str| params.get("down") == Some(&Value::Bool(down)) || params.get("phase").and_then(Value::as_str) == Some(phase);
        if is(false, "up") && self.held.borrow_mut().remove(&name) {
            return true;
        }
        if room {
            if is(true, "down") {
                self.held.borrow_mut().insert(name);
            }
        } else if !self.warned_full.replace(true) {
            self.logger.warn("[devices] vphone input dropped: the research iPhone is not keeping up");
        }
        room
    }

    fn drain(&self) {
        if self.sending.replace(true) {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        rt::spawn(async move {
            while !this.closed.get() && this.guest.is_open() {
                let Some(next) = this.queue.borrow_mut().pop_front() else { break };
                let id = format!("in-{}", this.next_id.replace(this.next_id.get() + 1));
                let answered = Deferred::new();
                this.pending.borrow_mut().insert(id.clone(), answered.clone());
                let _ = this.guest.send(rt::json::stringify(&json!({ "id": id, "method": next.method, "params": next.params })));
                answered.promise().await;
            }
            this.sending.set(false);
            // Input that arrived before the VM socket opened.
            if !this.closed.get() && !this.queue.borrow().is_empty() && this.guest.ready_state() == ReadyState::Connecting {
                this.guest.once_open(this.listener(|this| this.drain()));
            }
        })
        .detach();
    }

    fn close_with(&self, code: u16, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        if let Some(bridge) = self.bridge.upgrade() {
            bridge.ended(self.this.as_ptr().cast());
        }
        for done in self.pending.take().into_values() {
            done.resolve(());
        }
        self.queue.borrow_mut().clear();
        if matches!(self.guest.ready_state(), ReadyState::Open | ReadyState::Connecting) {
            self.guest.terminate();
        }
        if self.panel.is_open() {
            let _ = self.panel.close_with(code, reason);
        }
    }
}
impl BridgeSession for InputRelay {
    fn close(&self) {
        self.close_with(1001, "closing");
    }
}

fn params<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

/// A panel input message (tag + JSON) as vphoned requests; none for anything not understood: 0x07 orientation and anything newer too (vphone
/// rotates with the guest's own Settings).
fn map_panel_input(tag: u8, payload: &Map<String, Value>) -> Vec<(&'static str, Map<String, Value>)> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let button = |name: &str| ("input.button", params([("name", name.into())]));
    match tag {
        TAG_TOUCH => {
            let phase = match text("type") {
                Some("begin") => "down",
                Some("move") => "move",
                Some("end") => "up",
                _ => return Vec::new(),
            };
            let (Some(x), Some(y)) = (unit(payload.get("x")), unit(payload.get("y"))) else { return Vec::new() };
            vec![("input.touch", params([("phase", phase.into()), ("x", x), ("y", y), ("normalized", true.into())]))]
        }
        TAG_BUTTON => match text("button") {
            Some("home") => vec![button("home")],
            Some("lock") => vec![button("power")],
            Some("app_switcher") => vec![button("home"), button("home")],
            _ => Vec::new(),
        },
        TAG_KEY => {
            let down = match text("type") {
                Some("down") => true,
                Some("up") => false,
                _ => return Vec::new(),
            };
            let Some(usage) = payload.get("usage").and_then(rt::json::int).filter(|usage| (0..=0xffff).contains(usage)) else { return Vec::new() };
            vec![("input.hid", params([("page", HID_KEYBOARD_PAGE.into()), ("usage", usage.into()), ("down", down.into())]))]
        }
        _ => Vec::new(),
    }
}

fn unit(value: Option<&Value>) -> Option<Value> {
    let value = value.and_then(rt::json::num).filter(|value| value.is_finite())?;
    Some(number(value.clamp(0.0, 1.0)))
}

fn tagged(tag: u8, payload: &Value) -> Vec<u8> {
    [&[tag][..], rt::json::stringify(payload).as_bytes()].concat()
}

#[cfg(test)]
#[path = "bridge_test.rs"]
mod bridge_test;
