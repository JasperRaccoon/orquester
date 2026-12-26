//! Port of apps/daemon/src/boxes/client/connection.ts
//!
//! [`BoxConnection`] over a [`BoxMux`] that can be swapped as the link drops and returns (contracts.rs: "the object
//! stays valid across reconnects"). Used by the hub (mux over the box's WebSocket) and by `connect_box_relay` (mux over
//! a relay socket). Requests made while disconnected wait for the next link until their timeout.
use super::mux::{BoxMux, MuxChannel};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::process::Signal;
use rt::promise::{Deferred, Promise};
use rt::stream::{Duplex, Readable, Writable};
use rt::time::Timer;
use rt::{Error, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub const DEFAULT_REQUEST_TIMEOUT_MS: i64 = 30_000;
/// How long exec/attach/open wait for a link before failing.
pub const CHANNEL_OPEN_TIMEOUT_MS: i64 = 30_000;

/// What the latest hello said.
#[derive(Clone, Debug)]
pub struct LinkInfo {
    pub sys: Rc<BoxSysInfo>,
    pub paths: BoxPathMap,
    pub agent_version: String,
    pub procs: Vec<BoxDetachedProcInfo>,
    /// The latest hello's `capabilities` (absent: none, or not told: the relay does not carry them).
    pub capabilities: Option<Vec<BoxAgentCapability>>,
    /// The latest hello's `sshHostKey` (with `ssh-server`).
    pub ssh_host_key: Option<String>,
    /// The latest NIC report (hello, then `sys.nics`); absent: not reported.
    pub nics: Option<Vec<BoxNic>>,
}

/// A Duplex over a channel: writes → stream 0, reads ← stream 1.
pub fn channel_duplex(channel: &Rc<MuxChannel>) -> Duplex {
    todo!()
}

/// A process in the box. [`BoxProcess::output_offset`] is the detached-output offset reached so far (stdout + stderr
/// bytes, plus any `droppedBytes` an attach reported), for a later `attach`.
///
/// A detached process (`proc_id` set) whose channel is lost with the link (also before it opened, or when no link came
/// back in time to open it) emits `detached`, never `error`: the process may be running in the box.
pub struct RemoteBoxProcess {
    stdin: Writable,
    stdout: Readable,
    stderr: Readable,
    proc_id: Option<String>,
    pid: Cell<Option<i64>>,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
    output_offset: Cell<i64>,
    events: BoxProcessEvents,

    channel: RefCell<Option<Rc<MuxChannel>>>,
    done: Cell<bool>,
    pending_size: Cell<Option<(i64, i64)>>,
    pending_signals: RefCell<Vec<String>>,
}
impl RemoteBoxProcess {
    /// Opens `spec` (`exec` or `attach`) on the connection's current or next link. The link's callbacks keep the process
    /// alive while it runs, whether or not the caller holds it.
    pub fn new(connection: &Rc<LinkedBoxConnection>, spec: BoxChannelSpec, proc_id: Option<String>, from_offset: i64, signal: Option<AbortSignal>) -> Rc<Self> {
        todo!()
    }
}
impl BoxProcess for RemoteBoxProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone()
    }
    fn pid(&self) -> Option<i64> {
        self.pid.get()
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
    fn output_offset(&self) -> Option<i64> {
        Some(self.output_offset.get())
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        todo!()
    }
    fn resize(&self, cols: i64, rows: i64) {
        todo!()
    }
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// Someone waiting for a link.
struct Waiter {
    link: Deferred<Result<Rc<BoxMux>>>,
    timer: Timer,
    /// The abort listener to take off once settled.
    abort: Option<(AbortSignal, u64)>,
}

/// Options of [`LinkedBoxConnection::new`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkedBoxConnectionOptions {
    /// Re-issue active `fs.watch` / `forward.listen` requests on every new link (default false).
    pub replay: Option<bool>,
}

/// The connection to one box, whatever its link is right now.
pub struct LinkedBoxConnection {
    this: Weak<LinkedBoxConnection>,
    box_id: String,
    info: RefCell<LinkInfo>,
    mux: RefCell<Option<Rc<BoxMux>>>,
    /// By number, in the order they came.
    waiters: RefCell<IndexMap<u64, Waiter>>,
    next_waiter: Cell<u64>,
    events: RefCell<IndexMap<String, Emitter<Value>>>,
    status: Emitter<bool>,
    any_event: Emitter<(String, Value)>,
    /// Active `fs.watch` params by `watchId`.
    watches: RefCell<IndexMap<String, Value>>,
    /// Active `forward.listen` specs by box port.
    forwards: RefCell<IndexMap<i64, Value>>,
    replay: bool,
}
impl LinkedBoxConnection {
    /// A connection without a link yet.
    pub fn new(box_id: &str, info: LinkInfo, options: LinkedBoxConnectionOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| LinkedBoxConnection {
            this: this.clone(),
            box_id: box_id.to_owned(),
            info: RefCell::new(info),
            mux: RefCell::default(),
            waiters: RefCell::default(),
            next_waiter: Cell::new(0),
            events: RefCell::default(),
            status: Emitter::new(),
            any_event: Emitter::new(),
            watches: RefCell::default(),
            forwards: RefCell::default(),
            replay: options.replay.unwrap_or(false),
        })
    }

    /// Whether `mux` is the link this connection is attached to.
    pub fn current_link_is(&self, mux: &Rc<BoxMux>) -> bool {
        self.mux.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, mux))
    }
    /// The live mux, if any (the relay passes channels through it).
    pub fn current_mux(&self) -> Option<Rc<BoxMux>> {
        self.mux.borrow().clone().filter(|mux| !mux.is_shut_down())
    }
    /// A link is up. `replay` re-issues active watches/forwards on it (`None`: as [`LinkedBoxConnectionOptions`] said).
    pub fn attach_link(&self, mux: &Rc<BoxMux>, info: LinkInfo, replay: Option<bool>) {
        todo!()
    }
    /// Update what the latest hello said without a reconnect.
    pub fn update_info(&self, info: LinkInfo) {
        self.info.replace(info);
    }
    /// The link dropped. With `mux`, only when it is still the current link.
    pub fn detach_link(&self, mux: Option<&Rc<BoxMux>>) {
        todo!()
    }

    /// Feed a box event (from the mux's `on_event`).
    pub fn emit_event(&self, name: &str, data: &Value) {
        todo!()
    }
    /// Every event, for the relay: `listener(name, data)`.
    pub fn on_any_event(&self, listener: Rc<dyn Fn(&str, &Value)>) -> Subscription {
        self.any_event.on(move |(name, data)| listener(name, data))
    }

    /// Wait for a link until `deadline` (epoch ms). Waits from this call on, polled or not.
    pub fn wait_mux(&self, deadline: i64, signal: Option<AbortSignal>) -> Promise<Result<Rc<BoxMux>>> {
        todo!()
    }
    /// Fail every waiter (the connection is being thrown away).
    pub fn reject_waiters(&self, error: Error) {
        todo!()
    }
    /// Internal: open a channel on the current (or next) link.
    pub async fn open_mux_channel(&self, spec: BoxChannelSpec, timeout_ms: i64) -> Result<Rc<MuxChannel>> {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxConnection for LinkedBoxConnection {
    fn box_id(&self) -> &str {
        &self.box_id
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.info.borrow().sys.clone()
    }
    fn paths(&self) -> BoxPathMap {
        self.info.borrow().paths.clone()
    }
    fn connected(&self) -> bool {
        self.current_mux().is_some()
    }
    fn agent_version(&self) -> String {
        self.info.borrow().agent_version.clone()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.info.borrow().capabilities.clone().unwrap_or_default()
    }
    fn ssh_host_key(&self) -> Option<String> {
        self.info.borrow().ssh_host_key.clone()
    }
    fn nics(&self) -> Option<Vec<BoxNic>> {
        self.info.borrow().nics.clone()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        self.info.borrow().procs.clone()
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        todo!()
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        todo!()
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        todo!()
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        todo!()
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        todo!()
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        todo!()
    }
    /// With a `length` it never yields more than `length` bytes: a box that sends more ends the stream with `TOO_LONG`
    /// instead of growing the host's buffers.
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        todo!()
    }
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
        todo!()
    }
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
        todo!()
    }
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
        let emitter = self.events.borrow_mut().entry(name.to_owned()).or_default().clone();
        emitter.on(move |data| listener(data))
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.status.on(move |connected| listener(*connected))
    }
}
