//! Port of apps/daemon/src/devices/hosts/vphone/testing.ts: test doubles for the vphone host (no Mac needed):
//!
//! - [`start_fake_vphoned`]: a loopback server shaped like a VM's `--api-listen` proxy and vphoned (`Research/vphoned_http_api.md`): bearer
//!   token admission (401), `Origin` refused (403), `/v1/health`, `/v1/rpc` (JSON only, 415 otherwise), `PUT /v1/files/content`, the
//!   `/v1/events` WebSocket, and `/v1/host/screen` answering each pull with a frame built per the protocol (4-byte LE header length, JSON
//!   header, length-prefixed NALs; `record` on key frames).
//! - [`FakeMacLink`]: a `BoxConnection` whose `exec` answers scripted vphone-cli and probe commands, and whose `vm launch` starts a fake
//!   vphoned with the token it was given in its environment and prints the API address as vphone-vm does.
//! - [`avcc_demux`]: the panel's `AvccDemuxer` parse loop, replicated from `packages/ui/src/components/device/stream/avcc.ts`.
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxChannelSpec, BoxDetachedProcInfo, BoxOs, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use rt::events::{Emitter, Subscription};
use rt::http::{HttpHeaders, IncomingMessage, Server, ServerResponse, create_server};
use rt::json::{Map, Value};
use rt::process::{SIGTERM, Signal};
use rt::stream::{Duplex, PassThrough, Readable, Writable};
use rt::url::Url;
use rt::{Deferred, Error, Promise};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use ws::{SendOptions, ServerOptions, WebSocket, WebSocketServer};

// Recorded-shape H.264 (an iPhone screen at 738×1600, High profile)

/// An AVCDecoderConfigurationRecord: version 1, High 3.1, 4-byte NAL lengths, one SPS, one PPS.
pub const FIXTURE_AVCC: &[u8] = &[
    0x01, 0x64, 0x00, 0x1f, 0xff, 0xe1, 0x00, 0x1a, 0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9, 0x40, 0x50, 0x05, 0xbb, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00,
    0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60, 0x01, 0x00, 0x06, 0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0,
];
/// One IDR access unit (an SEI and an IDR slice), 4-byte length-prefixed.
pub const FIXTURE_KEY_AU: &[u8] = &[
    0x00, 0x00, 0x00, 0x1e, 0x06, 0x05, 0x1a, 0x47, 0x56, 0x4a, 0xdc, 0x5c, 0x4c, 0x43, 0x3f, 0x94, 0xef, 0xc5, 0x11, 0x3c, 0xd1, 0x43, 0xa8, 0x01, 0xff, 0xcc,
    0xcc, 0xff, 0x02, 0x00, 0x04, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x10, 0x65, 0x88, 0x84, 0x00, 0x33, 0x7f, 0xf8, 0xec, 0x1d, 0xe7, 0xc2, 0xc8, 0xa0, 0x7a,
    0x0b, 0x7e,
];
/// One P slice.
pub const FIXTURE_DELTA_AU: &[u8] = &[0x00, 0x00, 0x00, 0x06, 0x41, 0x9a, 0x2c, 0x4c, 0x43, 0xff];

/// NAL units as one access unit, each after its 4-byte big-endian length.
pub fn length_prefixed(nals: &[&[u8]]) -> Bytes {
    let mut out = Vec::new();
    for nal in nals {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out.into()
}

/// A `/v1/host/screen` answer as vphone-vm builds it (`VPhoneHostScreenProtocol.message`).
pub fn encode_screen_reply(header: &Value, payload: &[u8]) -> Bytes {
    let json = rt::json::stringify(header);
    [&(json.len() as u32).to_le_bytes(), json.as_bytes(), payload].concat().into()
}

/// A tiny JPEG-looking image (SOI … EOI).
pub const FIXTURE_JPEG: &[u8] =
    &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xd9];

// The panel's demuxer, replicated

rt::string_enum! {
    /// [`AvccChunk::type_`].
    pub enum AvccChunkType { Description = "description", Keyframe = "keyframe", Delta = "delta", Seed = "seed" }
}

/// One envelope the panel's decoder gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvccChunk {
    pub type_: AvccChunkType,
    pub payload: Bytes,
}

/// [`avcc_demux`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvccDemuxed {
    pub chunks: Vec<AvccChunk>,
    /// Bytes of an envelope still incomplete.
    pub rest: usize,
}

/// `AvccDemuxer.push` over one buffer (same loop, same tags, unknown tags skipped).
pub fn avcc_demux(bytes: &[u8]) -> AvccDemuxed {
    let mut out = AvccDemuxed::default();
    let mut rest = bytes;
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let length = u32::from_be_bytes(*length) as usize;
        if after.len() < length {
            break;
        }
        let (envelope, next) = after.split_at(length);
        if let Some((tag, payload)) = envelope.split_first() {
            let type_ = match tag {
                1 => Some(AvccChunkType::Description),
                2 => Some(AvccChunkType::Keyframe),
                3 => Some(AvccChunkType::Delta),
                4 => Some(AvccChunkType::Seed),
                _ => None,
            };
            out.chunks.extend(type_.map(|type_| AvccChunk { type_, payload: Bytes::copy_from_slice(payload) }));
        }
        rest = next;
    }
    out.rest = rest.len();
    out
}

// Fake vphoned

rt::string_enum! {
    /// [`FakeVphonedCall::via`].
    pub enum FakeVphonedVia { Http = "http", Ws = "ws" }
}

/// One RPC the fake answered.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeVphonedCall {
    pub method: String,
    pub params: Map<String, Value>,
    pub via: FakeVphonedVia,
}

/// A method's result, or a function of its params.
#[derive(Clone)]
pub enum FakeRpc {
    Value(Value),
    Call(Rc<dyn Fn(&Map<String, Value>) -> Value>),
}
impl From<Value> for FakeRpc {
    fn from(value: Value) -> Self {
        Self::Value(value)
    }
}

/// A screen answer: its header and payload (`None`: empty).
#[derive(Clone, Debug)]
pub struct FakeScreenReply {
    pub header: Value,
    pub payload: Option<Bytes>,
}

/// `screen(request, index)`.
pub type FakeScreen = Rc<dyn Fn(&Map<String, Value>, usize) -> FakeScreenReply>;

/// What [`start_fake_vphoned`] takes.
#[derive(Clone, Default)]
pub struct FakeVphonedOptions {
    pub token: String,
    /// Method → result; unknown methods answer `unknown_method`.
    pub rpc: IndexMap<String, FakeRpc>,
    /// Answer health with 503 this many times first (a guest still booting).
    pub unhealthy_first: i64,
    /// Told of each such 503 (TS wraps the real client's `health` to see its failures).
    pub on_unhealthy: Option<Rc<dyn Fn()>>,
    /// Override the screen answers. Default: a key frame with its avcC first, then deltas, an `unchanged` every fourth.
    pub screen: Option<FakeScreen>,
}

/// A running fake vphoned. The lists grow as requests arrive.
pub struct FakeVphoned {
    pub port: u16,
    pub calls: Rc<RefCell<Vec<FakeVphonedCall>>>,
    pub screen_requests: Rc<RefCell<Vec<Map<String, Value>>>>,
    /// Guest path → the bytes put there.
    pub uploads: Rc<RefCell<IndexMap<String, Bytes>>>,
    /// Requests refused for an Origin header (should stay empty).
    pub origin_refusals: Rc<RefCell<Vec<String>>>,
    /// Requests refused for a missing or wrong token.
    pub token_refusals: Rc<RefCell<Vec<String>>>,
    /// Every request head's headers, for assertions.
    pub heads: Rc<RefCell<Vec<Rc<HttpHeaders>>>>,
    /// Emits each call as it is made.
    made: Emitter<FakeVphonedCall>,
    server: Server,
    wss: WebSocketServer,
}
impl FakeVphoned {
    /// Resolves with the first call to `method` from now on (or already made, after `since`; TS's default 0).
    pub fn wait_for_call(&self, method: &str, since: usize) -> Promise<FakeVphonedCall> {
        if let Some(made) = self.calls.borrow().iter().skip(since).find(|call| call.method == method) {
            return Promise::resolved(made.clone());
        }
        let (made, method) = (Deferred::new(), method.to_owned());
        let promise = made.promise();
        self.made.on(move |call: &FakeVphonedCall| {
            if call.method == method {
                made.resolve(call.clone());
            }
        });
        promise
    }
    /// Stop serving.
    pub async fn close(&self) {
        for client in self.wss.clients() {
            client.terminate();
        }
        self.server.close_all_connections();
        let _ = self.server.close().await;
    }
}

/// The default screen answers: a key frame with its avcC first, then deltas, an `unchanged` every fourth.
fn default_screen(request: &Map<String, Value>, index: usize) -> FakeScreenReply {
    let mut header = json!({
        "id": request.get("id"), "session": 1, "width": 738, "height": 1600, "sourceWidth": 1290, "sourceHeight": 2796, "scale": 3, "captureUs": 900,
        "encodeUs": 2100
    });
    let mut add = |more: Value| rt::json::spread(header.as_object_mut().expect("an object"), &more);
    let payload = if request.get("key") == Some(&Value::Bool(true)) || index == 0 {
        add(json!({ "status": "frame", "key": true, "record": rt::base64::encode(FIXTURE_AVCC) }));
        Some(Bytes::from_static(FIXTURE_KEY_AU))
    } else if index % 4 == 3 {
        add(json!({ "status": "unchanged" }));
        None
    } else {
        add(json!({ "status": "frame", "key": false }));
        Some(Bytes::from_static(FIXTURE_DELTA_AU))
    };
    FakeScreenReply { header, payload }
}

/// What a [`FakeVphoned`]'s listeners share.
struct FakeGuest {
    options: FakeVphonedOptions,
    unhealthy: Cell<i64>,
    calls: Rc<RefCell<Vec<FakeVphonedCall>>>,
    screen_requests: Rc<RefCell<Vec<Map<String, Value>>>>,
    uploads: Rc<RefCell<IndexMap<String, Bytes>>>,
    origin_refusals: Rc<RefCell<Vec<String>>>,
    token_refusals: Rc<RefCell<Vec<String>>>,
    heads: Rc<RefCell<Vec<Rc<HttpHeaders>>>>,
    made: Emitter<FakeVphonedCall>,
}
impl FakeGuest {
    /// The status a request is refused with.
    fn refusal(&self, request: &IncomingMessage) -> Option<i64> {
        self.heads.borrow_mut().push(request.headers());
        if request.header("authorization") != Some(format!("Bearer {}", self.options.token)) {
            self.token_refusals.borrow_mut().push(request.url());
            return Some(401);
        }
        if request.headers().has("origin") {
            self.origin_refusals.borrow_mut().push(request.url());
            return Some(403);
        }
        None
    }
    /// Records the RPC and answers it.
    fn respond(&self, message: &Value, via: FakeVphonedVia) -> String {
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").and_then(Value::as_object).cloned().unwrap_or_default();
        let call = FakeVphonedCall { method: method.clone(), params: params.clone(), via };
        self.calls.borrow_mut().push(call.clone());
        self.made.emit(&call);
        let mut response = json!({ "type": "response", "id": message["id"] });
        let (key, answer) = if params.contains_key("force") {
            ("error", json!({ "code": "invalid_request", "message": "force methods are refused by this fake" }))
        } else {
            match self.options.rpc.get(&method) {
                None => ("error", json!({ "code": "unknown_method", "message": format!("Unknown method: {method}") })),
                Some(FakeRpc::Value(value)) => ("result", value.clone()),
                Some(FakeRpc::Call(answer)) => ("result", answer(&params)),
            }
        };
        response[key] = answer;
        rt::json::stringify(&response)
    }
    fn serve(&self, request: &IncomingMessage, body: Vec<u8>, response: &ServerResponse) -> rt::Result<()> {
        let url = Url::parse_with_base(&request.url(), "http://vphoned")?;
        let json_type = || HttpHeaders::from([("content-type", "application/json")]);
        match (request.method().as_str(), url.pathname()) {
            ("GET", "/v1/health") => {
                if self.unhealthy.get() > 0 {
                    self.unhealthy.set(self.unhealthy.get() - 1);
                    response.write_head(503, ())?.end();
                    if let Some(on_unhealthy) = &self.options.on_unhealthy {
                        on_unhealthy();
                    }
                    return Ok(());
                }
                let health = json!({ "ok": true, "instance": "fake", "capabilities": ["screen_unlock"] });
                response.write_head(200, json_type())?.end_with(rt::json::stringify(&health));
            }
            ("POST", "/v1/rpc") => {
                if request.header("content-type").as_deref() != Some("application/json") {
                    response.write_head(415, ())?.end();
                    return Ok(());
                }
                let answer = self.respond(&rt::json::parse_bytes(&body)?, FakeVphonedVia::Http);
                response.write_head(200, json_type())?.end_with(answer);
            }
            ("PUT", "/v1/files/content") => {
                self.uploads.borrow_mut().insert(url.search_params().get("path").unwrap_or_default().to_owned(), body.into());
                response.write_head(200, json_type())?.end_with(rt::json::stringify(&json!({ "ok": true })));
            }
            _ => response.write_head(404, ())?.end(),
        }
        Ok(())
    }
    /// A WebSocket on `path`.
    fn socket(self: &Rc<Self>, path: &str, ws: &WebSocket) {
        let (this, peer) = (self.clone(), ws.downgrade());
        match path {
            "/v1/events" => {
                let _ = ws.send(rt::json::stringify(&json!({ "type": "event", "event": "connected", "data": {} })));
                ws.on_message(move |data, _| {
                    let message = rt::json::parse_bytes(data).unwrap_or_default();
                    let answer = this.respond(&message, FakeVphonedVia::Ws);
                    if let Some(ws) = peer.upgrade() {
                        let _ = ws.send(answer);
                    }
                });
            }
            "/v1/host/screen" => {
                let index = Cell::new(0);
                ws.on_message(move |data, binary| {
                    let Some(ws) = peer.upgrade() else { return };
                    if binary {
                        let _ = ws.close_with(1003, "");
                        return;
                    }
                    let Ok(Value::Object(request)) = rt::json::parse_bytes(data) else { return };
                    this.screen_requests.borrow_mut().push(request.clone());
                    let at = index.replace(index.get() + 1);
                    let reply = this.options.screen.as_ref().map_or_else(|| default_screen(&request, at), |screen| screen(&request, at));
                    let _ = ws.send_with(encode_screen_reply(&reply.header, &reply.payload.unwrap_or_default()), SendOptions::binary(true));
                });
            }
            _ => {
                let _ = ws.close_with(1008, "");
            }
        }
    }
}

/// Listen on a loopback port the OS chose.
pub async fn start_fake_vphoned(options: FakeVphonedOptions) -> rt::Result<Rc<FakeVphoned>> {
    let guest = Rc::new(FakeGuest {
        unhealthy: Cell::new(options.unhealthy_first),
        options,
        calls: Rc::default(),
        screen_requests: Rc::default(),
        uploads: Rc::default(),
        origin_refusals: Rc::default(),
        token_refusals: Rc::default(),
        heads: Rc::default(),
        made: Emitter::new(),
    });
    let serving = guest.clone();
    let server = create_server(move |request, response| {
        if let Some(status) = serving.refusal(request) {
            if let Ok(response) = response.write_head(status, ()) {
                response.end();
            }
            return;
        }
        let chunks = Rc::new(RefCell::new(Vec::<u8>::new()));
        let into = chunks.clone();
        request.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
        let (serving, whole, response) = (serving.clone(), request.downgrade(), response.clone());
        request.on_end(move || {
            if let Some(request) = whole.upgrade()
                && let Err(error) = serving.serve(&request, chunks.take(), &response)
            {
                rt::tick::uncaught(&error);
            }
        });
    });
    let wss = WebSocketServer::new(ServerOptions { no_server: true, ..Default::default() })?;
    let (sockets, upgrading) = (wss.clone(), guest.clone());
    server.on_upgrade(move |request, socket, head| {
        if let Some(status) = upgrading.refusal(request) {
            socket.end_with(format!("HTTP/1.1 {status} Refused\r\nConnection: close\r\n\r\n"));
            return;
        }
        let url = request.url();
        let path = url.split('?').next().unwrap_or_default().to_owned();
        let guest = upgrading.clone();
        if let Err(error) = sockets.handle_upgrade(request, socket, head, move |ws, _| guest.socket(&path, ws)) {
            rt::tick::uncaught(&error);
        }
    });
    server.listen((0, "127.0.0.1")).await?;
    Ok(Rc::new(FakeVphoned {
        port: server.port(),
        calls: guest.calls.clone(),
        screen_requests: guest.screen_requests.clone(),
        uploads: guest.uploads.clone(),
        origin_refusals: guest.origin_refusals.clone(),
        token_refusals: guest.token_refusals.clone(),
        heads: guest.heads.clone(),
        made: guest.made.clone(),
        server,
        wss,
    }))
}

// Fake Mac (box link)

/// What a fake process prints and how it ends ([`FakeProcess::answer`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeAnswer {
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    /// 0 when `None`.
    pub exit_code: Option<i64>,
    /// It runs on, printing nothing, until it is killed.
    pub hangs: bool,
}
impl FakeAnswer {
    /// `{ stdout }`.
    pub fn stdout(text: impl Into<String>) -> Self {
        Self { stdout: Some(text.into()), ..Self::default() }
    }
    /// `{ exitCode }`.
    pub fn exit(code: i64) -> Self {
        Self { exit_code: Some(code), ..Self::default() }
    }
    /// `{ exitCode, stderr }`.
    pub fn failed(code: i64, stderr: impl Into<String>) -> Self {
        Self { stderr: Some(stderr.into()), exit_code: Some(code), ..Self::default() }
    }
}

/// Rounds of the event loop after which what was ready has run (`setImmediate`).
const TURN: usize = 20;

/// A process on the fake Mac.
pub struct FakeProcess {
    pub stdin: PassThrough,
    pub stdout: PassThrough,
    pub stderr: PassThrough,
    pub proc_id: Option<String>,
    events: BoxProcessEvents,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
}
impl FakeProcess {
    pub fn new(proc_id: Option<String>) -> Rc<Self> {
        Rc::new(Self {
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            proc_id,
            events: BoxProcessEvents::new(),
            exit_code: Cell::default(),
            signal_code: RefCell::default(),
            killed: Cell::default(),
        })
    }
    /// Write output, then exit (on a later tick).
    pub fn answer(self: &Rc<Self>, result: FakeAnswer) {
        let this = self.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(TURN).await;
            if let Some(text) = result.stdout.filter(|text| !text.is_empty()) {
                this.stdout.write(text);
            }
            if let Some(text) = result.stderr.filter(|text| !text.is_empty()) {
                this.stderr.write(text);
            }
            this.finish(Some(result.exit_code.unwrap_or(0)), None);
        })
        .detach();
    }
    /// End it: the outputs end now, `exit` is emitted on a later tick. Nothing once it ended.
    pub fn finish(&self, code: Option<i64>, signal: Option<&str>) {
        if self.exit_code.get().is_some() || self.signal_code.borrow().is_some() {
            return;
        }
        self.exit_code.set(code);
        *self.signal_code.borrow_mut() = signal.map(str::to_owned);
        self.stdout.end();
        self.stderr.end();
        let (events, signal) = (self.events.clone(), signal.map(str::to_owned));
        rt::spawn(async move {
            rt::promise::after_microtasks(TURN).await;
            events.emit_exit(code, signal.as_deref());
        })
        .detach();
    }
}
impl BoxProcess for FakeProcess {
    fn stdin(&self) -> Writable {
        self.stdin.as_writable().clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.as_readable().clone()
    }
    fn stderr(&self) -> Readable {
        self.stderr.as_readable().clone()
    }
    fn pid(&self) -> Option<i64> {
        Some(4242)
    }
    fn proc_id(&self) -> Option<&str> {
        self.proc_id.as_deref()
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        self.signal_code.borrow().clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        if self.exit_code.get().is_some() {
            return false;
        }
        self.killed.set(true);
        self.finish(None, Some(signal.unwrap_or(SIGTERM).name()));
        true
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// `answer(command, args)`: `None` falls back to the defaults.
pub type FakeMacAnswer = Rc<dyn Fn(&str, &[String]) -> Option<FakeAnswer>>;

/// What [`FakeMacLink::new`] takes.
#[derive(Clone, Default)]
pub struct FakeMacOptions {
    pub sys: BoxSysInfoOverrides,
    /// Answers for probe and vphone-cli commands. Default: what a ready Mac answers.
    pub answer: Option<FakeMacAnswer>,
    /// vphoned options for machines `vm launch` starts (its `token` is not read: it comes from the launch's env).
    pub vphoned: FakeVphonedOptions,
}

pub const VPHONE_CLI_PATH: &str = "/opt/homebrew/bin/vphone-cli";

/// What a ready Mac answers (captured shapes).
fn default_mac_answer(command: &str, args: &[String]) -> FakeAnswer {
    let joined = args.join(" ");
    let arg = |index: usize| args.get(index).map_or("undefined", String::as_str);
    let document = |value: Value| FakeAnswer::stdout(rt::json::stringify(&value));
    match (command, joined.as_str()) {
        ("/usr/bin/printenv", _) | ("/usr/bin/which", "vphone-launchpad-cli") => FakeAnswer::exit(1),
        ("/usr/bin/which", "vphone-cli") => FakeAnswer::stdout(format!("{VPHONE_CLI_PATH}\n")),
        ("/bin/test", _) => FakeAnswer::exit(if arg(1) == VPHONE_CLI_PATH { 0 } else { 1 }),
        ("/usr/bin/sw_vers", _) => FakeAnswer::stdout("26.1\n"),
        ("/usr/sbin/sysctl", _) => FakeAnswer::stdout("0\n"),
        ("/usr/bin/csrutil", _) => FakeAnswer::stdout("Allow Research Guests status: enabled.\n"),
        ("/usr/sbin/nvram", _) => FakeAnswer::stdout("boot-args\tamfi_get_out_of_my_way=1 -v\n"),
        ("/bin/ps", _) => FakeAnswer::stdout("/sbin/launchd\n/usr/libexec/amfid\n"),
        (VPHONE_CLI_PATH, "host preflight") => FakeAnswer::stdout("host preflight: ok\n"),
        (VPHONE_CLI_PATH, "vm template list --json") => document(json!({
            "templates": [{ "id": "3f2a91c0d4e7", "key": { "summary": "iPhone17,3 iOS 26.1 standard" }, "stale": false, "machines": [] }],
            "building": [],
            "damaged": []
        })),
        (VPHONE_CLI_PATH, "vm list --json") => {
            document(json!([{ "name": "orq-base", "cpuCount": 8, "memoryMB": 8192, "restoreInfo": { "ios": { "version": "26.1", "build": "23B85" } } }]))
        }
        (VPHONE_CLI_PATH, _) if arg(0) == "vm" && arg(1) == "info" => document(json!({
            "name": args.get(2),
            "cpuCount": 8,
            "memoryMB": 8192,
            "restoreInfo": { "ios": { "version": "26.1", "build": "23B85" }, "cloudOS": { "version": "26.1", "build": "x" } },
            "template": "3f2a91c0d4e7"
        })),
        (VPHONE_CLI_PATH, _) if arg(0) == "vm" && matches!(arg(1), "create" | "clone" | "stop" | "delete") => {
            FakeAnswer::stdout(format!("{} {}: done\n", arg(1), arg(2)))
        }
        _ => FakeAnswer::failed(127, format!("{command}: not found\n")),
    }
}

/// One `exec` the fake Mac ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeMacExec {
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<IndexMap<String, String>>,
    /// The detached process's id.
    pub detach: Option<String>,
}

/// One request the fake Mac was sent.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeMacRequest {
    pub method: String,
    pub params: Value,
}

/// A port forwarded from the fake Mac (to itself).
pub struct FakeMacForward {
    pub box_port: u16,
    pub closed: Cell<bool>,
}
#[async_trait(?Send)]
impl BoxHostForward for FakeMacForward {
    fn host_port(&self) -> u16 {
        self.box_port
    }
    fn box_port(&self) -> u16 {
        self.box_port
    }
    async fn close(&self) -> rt::Result<()> {
        self.closed.set(true);
        Ok(())
    }
}

/// A connected Mac whose `exec` answers like vphone-cli and macOS would. What the vphone host never uses fails.
pub struct FakeMacLink {
    this: Weak<Self>,
    pub sys: Rc<BoxSysInfo>,
    pub execs: RefCell<Vec<FakeMacExec>>,
    pub requests: RefCell<Vec<FakeMacRequest>>,
    pub forwards: RefCell<Vec<Rc<FakeMacForward>>>,
    pub vphoneds: RefCell<Vec<Rc<FakeVphoned>>>,
    pub launches: RefCell<Vec<Rc<FakeProcess>>>,
    /// The commands whose answer [`FakeAnswer::hangs`].
    pub hanging: RefCell<Vec<Rc<FakeProcess>>>,
    options: FakeMacOptions,
    connected: Cell<bool>,
    status: Emitter<bool>,
}
impl FakeMacLink {
    /// A connected Apple Silicon Mac `mac1` with 32 GB, its agent neither root nor able to elevate.
    pub fn new(options: FakeMacOptions) -> Rc<Self> {
        let sys = options.sys.clone();
        let sys = BoxSysInfoOverrides {
            os: sys.os.or(Some(BoxOs::Darwin)),
            mem_bytes: sys.mem_bytes.or(Some(32 * 1024 * 1024 * 1024)),
            is_root: sys.is_root.or(Some(false)),
            can_elevate: sys.can_elevate.or(Some(false)),
            ..sys
        };
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            sys: Rc::new(local_sys_info(sys)),
            execs: RefCell::default(),
            requests: RefCell::default(),
            forwards: RefCell::default(),
            vphoneds: RefCell::default(),
            launches: RefCell::default(),
            hanging: RefCell::default(),
            options,
            connected: Cell::new(true),
            status: Emitter::new(),
        })
    }
    /// The link drops or comes back.
    pub fn set_connected(&self, connected: bool) {
        self.connected.set(connected);
        self.status.emit(&connected);
    }
    /// End every launched machine and its vphoned.
    pub async fn close(&self) {
        let launches = self.launches.borrow().clone();
        for process in launches {
            process.finish(Some(0), None);
        }
        let vphoneds = self.vphoneds.borrow().clone();
        rt::promise::all_settled(vphoneds.into_iter().map(|vphoned| async move { vphoned.close().await })).await;
    }
}
fn unused(name: &str) -> Error {
    Error::type_error(format!("link.{name} is not a function"))
}
#[async_trait(?Send)]
impl BoxConnection for FakeMacLink {
    fn box_id(&self) -> &str {
        "mac1"
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.sys.clone()
    }
    fn paths(&self) -> BoxPathMap {
        BoxPathMap::Identity
    }
    fn connected(&self) -> bool {
        self.connected.get()
    }
    fn agent_version(&self) -> String {
        String::new()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        Vec::new()
    }
    async fn request_raw(&self, method: &str, params: Value, _options: BoxRequestOptions) -> rt::Result<Value> {
        self.requests.borrow_mut().push(FakeMacRequest { method: method.to_owned(), params });
        Ok(Value::Null)
    }
    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        let BoxExecOptions { command, args, env, detach, .. } = options;
        let proc_id = detach.map(|detach| detach.proc_id);
        self.execs.borrow_mut().push(FakeMacExec { command: command.clone(), args: args.clone(), env: env.clone(), detach: proc_id.clone() });
        let process = FakeProcess::new(proc_id);
        if let [first, second, rest @ ..] = &args[..]
            && first == "vm"
            && second == "launch"
        {
            self.launches.borrow_mut().push(process.clone());
            let token = env.and_then(|env| env.get("VPHONE_API_TOKEN").cloned()).unwrap_or_default();
            let options = FakeVphonedOptions { token: token.clone(), ..self.options.vphoned.clone() };
            let (this, out, name) = (self.this.clone(), process.stdout.clone(), rest.first().cloned().unwrap_or_default());
            rt::spawn(async move {
                let Ok(vphoned) = start_fake_vphoned(options).await else { return };
                let port = vphoned.port;
                if let Some(this) = this.upgrade() {
                    this.vphoneds.borrow_mut().push(vphoned);
                }
                out.write(format!(
                    "[vm] starting {name}\n[api] HTTP/WebSocket API: http://127.0.0.1:{port}\n[api] token: {token}\n[api] send it as: Authorization: Bearer {token}\n"
                ));
            })
            .detach();
            return Ok(process);
        }
        let scripted = self.options.answer.as_ref().and_then(|answer| answer(&command, &args));
        let answer = scripted.unwrap_or_else(|| default_mac_answer(&command, &args));
        if answer.hangs {
            self.hanging.borrow_mut().push(process.clone());
        } else {
            process.answer(answer);
        }
        Ok(process)
    }
    fn attach(&self, _proc_id: &str, _from_offset: i64) -> rt::Result<Rc<dyn BoxProcess>> {
        Err(unused("attach"))
    }
    async fn open_tcp(&self, _port: u16, _host: Option<&str>) -> rt::Result<Duplex> {
        Err(unused("openTcp"))
    }
    async fn forward_to_host(&self, box_port: u16, _options: BoxForwardToHostOptions) -> rt::Result<Rc<dyn BoxHostForward>> {
        let forward = Rc::new(FakeMacForward { box_port, closed: Cell::new(false) });
        self.forwards.borrow_mut().push(forward.clone());
        Ok(forward)
    }
    async fn open_channel(&self, _spec: BoxChannelSpec) -> rt::Result<Duplex> {
        Err(unused("openChannel"))
    }
    async fn read_file(&self, _path: &str, _options: BoxReadFileOptions) -> rt::Result<Readable> {
        Err(unused("readFile"))
    }
    async fn write_file(&self, _path: &str, _data: BoxFileData, _options: BoxWriteFileOptions) -> rt::Result<()> {
        Err(unused("writeFile"))
    }
    async fn read_tar(&self, _path: &str, _options: BoxReadTarOptions) -> rt::Result<Readable> {
        Err(unused("readTar"))
    }
    async fn write_tar(&self, _path: &str, _tar: Readable, _options: BoxWriteTarOptions) -> rt::Result<()> {
        Err(unused("writeTar"))
    }
    fn on_event(&self, _name: &str, _listener: Rc<dyn Fn(&Value)>) -> Subscription {
        Subscription::new(|| {})
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.status.on(move |connected| listener(*connected))
    }
}
