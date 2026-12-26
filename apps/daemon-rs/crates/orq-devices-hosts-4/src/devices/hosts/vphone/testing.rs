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
use orq_api_5::api_pkg::{BoxChannelSpec, BoxDetachedProcInfo, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use rt::events::{Emitter, Subscription};
use rt::http::{HttpHeaders, Server};
use rt::json::{Map, Value};
use rt::process::Signal;
use rt::stream::{Duplex, PassThrough, Readable, Writable};
use rt::{Error, Promise};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use ws::WebSocketServer;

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
    todo!()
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
        todo!()
    }
    /// Stop serving.
    pub async fn close(&self) {
        todo!()
    }
}

/// Listen on a loopback port the OS chose.
pub async fn start_fake_vphoned(options: FakeVphonedOptions) -> rt::Result<Rc<FakeVphoned>> {
    todo!()
}

// Fake Mac (box link)

/// What a fake process prints and how it ends ([`FakeProcess::answer`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeAnswer {
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    /// 0 when `None`.
    pub exit_code: Option<i64>,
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
        Self { stdout: None, stderr: Some(stderr.into()), exit_code: Some(code) }
    }
}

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
        todo!()
    }
    /// End it: the outputs end now, `exit` is emitted on a later tick. Nothing once it ended.
    pub fn finish(&self, code: Option<i64>, signal: Option<&str>) {
        todo!()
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
        todo!()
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
    options: FakeMacOptions,
    connected: Cell<bool>,
    status: Emitter<bool>,
}
impl FakeMacLink {
    /// A connected Apple Silicon Mac `mac1` with 32 GB, its agent neither root nor able to elevate.
    pub fn new(options: FakeMacOptions) -> Rc<Self> {
        todo!()
    }
    /// The link drops or comes back.
    pub fn set_connected(&self, connected: bool) {
        self.connected.set(connected);
        self.status.emit(&connected);
    }
    /// End every launched machine and its vphoned.
    pub async fn close(&self) {
        todo!()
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
        todo!()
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
