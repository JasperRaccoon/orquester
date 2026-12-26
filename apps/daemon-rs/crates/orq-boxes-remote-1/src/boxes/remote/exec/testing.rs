//! Port of apps/daemon/src/boxes/remote/exec/testing.ts
//!
//! Test doubles for the remote-exec tests: a [`BoxRegistry`] + hub pair over a set of box connections, where any path under a
//! registered project root is in that box. Not used by production code.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxProcess, BoxReadFileOptions, BoxReadTarOptions,
    BoxRegistry, BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection};
use orq_config_3::config_pkg::StoredBox;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::stream::{Duplex, Readable};
use rt::{Promise, Result};
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// A ready Hetzner project box `id` without a project; `overrides` edits it (`|_| {}` for none).
pub fn box_record(id: &str, overrides: impl FnOnce(&mut StoredBox)) -> StoredBox {
    let mut record = StoredBox {
        id: id.into(),
        purpose: "project".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        region: "fsn1".into(),
        size: "cx22".into(),
        name: format!("orq-{id}"),
        created_at: "2026-10-20T00:00:00.000Z".into(),
        state: "ready".into(),
        project: Some(None),
        ..StoredBox::default()
    };
    overrides(&mut record);
    record
}

/// What the registry and the hub of a [`FakeBoxes`] share.
#[derive(Default)]
struct FakeBoxesState {
    records: RefCell<IndexMap<String, Rc<StoredBox>>>,
    connections: RefCell<IndexMap<String, Option<Rc<dyn BoxConnection>>>>,
    changes: Emitter<String>,
    connection_changes: Emitter<(String, bool)>,
}

/// The registry and hub pair; a clone is the same pair.
#[derive(Clone)]
pub struct FakeBoxes {
    /// `summary` answers nothing.
    pub registry: Rc<dyn BoxRegistry>,
    /// Only `get` and `on_connection_change` are modelled (TS's `Pick`): the other methods fail or do nothing.
    pub hub: Rc<dyn BoxHub>,
    state: Rc<FakeBoxesState>,
}

/// A pair without boxes.
pub fn fake_boxes() -> FakeBoxes {
    todo!()
}

impl FakeBoxes {
    /// Register a box; its record's `project.path` makes paths under it box paths. The connection's link changes are announced by the
    /// hub from then on.
    pub fn add(&self, record: StoredBox, connection: Option<Rc<dyn BoxConnection>>) {
        todo!()
    }
    /// What the hub and `locate` answer for the box from now on.
    pub fn set_connection(&self, box_id: &str, connection: Option<Rc<dyn BoxConnection>>) {
        todo!()
    }
    /// Update a record (state changes) and fire `on_change`. An unknown box is ignored.
    pub fn update(&self, box_id: &str, patch: impl FnOnce(&mut StoredBox)) {
        todo!()
    }
    /// Fire the hub's connection-change listeners.
    pub fn emit_connection(&self, box_id: &str, connected: bool) {
        todo!()
    }
}

// A connection with orq-agent's detached-process semantics

/// The stream a fake process writes to (TS's `1 | 2`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FakeProcStream {
    #[default]
    Stdout,
    Stderr,
}

/// A terminal size a fake process was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FakeProcResize {
    pub cols: i64,
    pub rows: i64,
}

/// A detached process of the fake agent.
struct FakeProc {
    proc_id: String,
    pid: i64,
}

/// What a test scripts a detached process to do.
pub struct FakeProcControl {
    pub spec: BoxExecOptions,
    /// Each write to its stdin.
    pub input: RefCell<Vec<String>>,
    pub resizes: RefCell<Vec<FakeProcResize>>,
    pub signals: RefCell<Vec<String>>,
    proc: Rc<FakeProc>,
}
impl FakeProcControl {
    /// Emit output, counted toward the attach offset. Nothing once it has ended.
    pub fn write(&self, data: impl AsRef<[u8]>, stream: FakeProcStream) {
        todo!()
    }
    /// End the process: `(code, signal)`. Nothing once it has ended.
    pub fn exit(&self, code: Option<i64>, signal: Option<&str>) {
        todo!()
    }
}

/// What a scripted process does with what it is sent.
#[derive(Clone, Default)]
pub struct FakeProcHandlers {
    pub on_input: Option<Rc<dyn Fn(&str)>>,
    /// Default: exit with the signal.
    pub on_signal: Option<Rc<dyn Fn(&str)>>,
}

/// Runs when a detached process starts, before `exec` returns. `FakeProcHandlers::default()` for no handlers.
pub type FakeProcBehavior = Rc<dyn Fn(&Rc<FakeProcControl>) -> FakeProcHandlers>;

/// The answer to a command that is not detached.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeRunAnswer {
    pub code: i64,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// Commands that are not detached (`run_in_box`): answer them, or `None` to run them on this machine.
pub type FakeRunHandler = Rc<dyn Fn(&BoxExecOptions) -> Option<FakeRunAnswer>>;

rt::string_enum! {
    /// How [`FakeAgentConnection::restart_agent`] leaves the processes.
    pub enum FakeAgentRestart {
        /// Every process is gone without a trace (TS's default).
        Forget = "forget",
        /// As an orq-agent that records them (`procstate.go`): each running one is listed ended and `lost`, and an attach to it
        /// fails with `LOST`.
        Lose = "lose",
    }
}

/// Options of [`fake_agent_connection`].
#[derive(Clone, Default)]
pub struct FakeAgentConnectionOptions {
    /// Default `box-1`.
    pub box_id: Option<String>,
    pub sys: BoxSysInfoOverrides,
    /// Default: every detached process runs until signalled.
    pub behavior: Option<FakeProcBehavior>,
    /// Default: every other command runs on this machine.
    pub run: Option<FakeRunHandler>,
    /// Output kept per process for a reattach. Default 1 MiB.
    pub buffer_bytes: Option<usize>,
}

/// A detached process and its script.
struct FakeProcEntry {
    proc: Rc<FakeProc>,
    control: Rc<FakeProcControl>,
}

/// What the replaced methods of the base connection share with the [`FakeAgentConnection`].
#[derive(Default)]
struct FakeAgentState {
    procs: RefCell<IndexMap<String, FakeProcEntry>>,
    /// `(method, params)` of each `proc.*` request.
    call_waiters: Emitter<(String, Value)>,
    exec_waiters: Emitter<BoxExecOptions>,
}

/// The connection of [`fake_agent_connection`]: a [`LocalBoxConnection`] (which it derefs to: `calls`, `sys`, `set_connected`, …)
/// whose `exec`, `attach`, `request` and `detached_procs` are the fake agent's. An `Rc` of it is an `Rc<dyn BoxConnection>`; pass that
/// same `Rc` around, not the base's.
pub struct FakeAgentConnection {
    base: Rc<LocalBoxConnection>,
    /// Every exec, detached or not, in order.
    pub execs: Rc<RefCell<Vec<BoxExecOptions>>>,
    state: Rc<FakeAgentState>,
}

/// A [`BoxConnection`] that keeps detached processes like `orq-agent` does: their output is buffered with offsets,
/// `attach(proc_id, from)` replays it and continues live, a link drop detaches instead of killing, and `proc.list`, `proc.signal`,
/// `proc.release` work on the table. Detached processes are scripted by `behavior`; other commands go to `run` or run on this
/// machine.
pub fn fake_agent_connection(options: FakeAgentConnectionOptions) -> Rc<FakeAgentConnection> {
    todo!()
}

impl FakeAgentConnection {
    /// A detached process by id.
    pub fn proc(&self, proc_id: &str) -> Option<Rc<FakeProcControl>> {
        self.state.procs.borrow().get(proc_id).map(|entry| entry.control.clone())
    }
    /// Drop the link: detached handles emit `detached`, others end with SIGHUP.
    pub fn drop_link(&self) {
        todo!()
    }
    /// The link comes back.
    pub fn restore_link(&self) {
        self.base.set_connected(true);
    }
    /// An orq-agent restart.
    pub fn restart_agent(&self, mode: FakeAgentRestart) {
        todo!()
    }
    /// Resolves with the params of the next `proc.*` request of `method`, waiting from this call on.
    pub fn next_call(&self, method: &str) -> Promise<Value> {
        todo!()
    }
    /// Resolves with the next exec matching `predicate`, waiting from this call on.
    pub fn next_exec(&self, predicate: impl Fn(&BoxExecOptions) -> bool + 'static) -> Promise<BoxExecOptions> {
        todo!()
    }
}

impl Deref for FakeAgentConnection {
    type Target = LocalBoxConnection;
    fn deref(&self) -> &LocalBoxConnection {
        &self.base
    }
}

/// The base's, whose replaceable methods hold the fake agent.
#[async_trait(?Send)]
impl BoxConnection for FakeAgentConnection {
    fn box_id(&self) -> &str {
        self.base.box_id()
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        BoxConnection::sys(&*self.base)
    }
    fn paths(&self) -> BoxPathMap {
        self.base.paths()
    }
    fn connected(&self) -> bool {
        self.base.connected()
    }
    fn agent_version(&self) -> String {
        self.base.agent_version()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.base.capabilities()
    }
    fn ssh_host_key(&self) -> Option<String> {
        self.base.ssh_host_key()
    }
    fn nics(&self) -> Option<Vec<BoxNic>> {
        self.base.nics()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        BoxConnection::detached_procs(&*self.base)
    }
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.base.request_value(method, params, options).await
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        BoxConnection::request_raw(&*self.base, method, params, options).await
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        BoxConnection::exec(&*self.base, options)
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        BoxConnection::attach(&*self.base, proc_id, from_offset)
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        BoxConnection::open_tcp(&*self.base, port, host).await
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        BoxConnection::forward_to_host(&*self.base, box_port, options).await
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        BoxConnection::open_channel(&*self.base, spec).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        BoxConnection::read_file(&*self.base, path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        BoxConnection::write_file(&*self.base, path, data, options).await
    }
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
        BoxConnection::read_tar(&*self.base, path, options).await
    }
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
        BoxConnection::write_tar(&*self.base, path, tar, options).await
    }
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
        self.base.on_event(name, listener)
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.base.on_status(listener)
    }
}
