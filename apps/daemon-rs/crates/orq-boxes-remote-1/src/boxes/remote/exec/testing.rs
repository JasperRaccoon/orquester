//! Port of apps/daemon/src/boxes/remote/exec/testing.ts
//!
//! Test doubles for the remote-exec tests: a [`BoxRegistry`] + hub pair over a set of box connections, where any path under a
//! registered project root is in that box. Not used by production code.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BoxAgentCapability, BoxChannelKind, BoxChannelSpec, BoxDetachedProcInfo, BoxForwardSpec, BoxNic, BoxPathMap, BoxSummary, BoxSysInfo,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxExecOptions, BoxFileData, BoxForwardOutcome, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxProcess,
    BoxProcessEvents, BoxRawRequestHandler, BoxReadFileOptions, BoxReadTarOptions, BoxRegistry, BoxRequestOptions, BoxSetForwardsOptions,
    BoxWaitConnectedOptions, BoxWriteFileOptions, BoxWriteTarOptions, ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxCall, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_config_3::config_pkg::StoredBox;
use rt::events::{Emitter, Subscription};
use rt::json::{Value, to_value};
use rt::process::Signal;
use rt::stream::{Bytes, Duplex, PassThrough, Readable, Writable, text};
use rt::{Deferred, Error, Promise, Result};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};

/// `setImmediate(f)`: after the streams' pending work.
fn set_immediate(f: impl FnOnce() + 'static) {
    rt::spawn(async move {
        rt::promise::after_microtasks(12).await;
        f();
    })
    .detach();
}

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

#[async_trait(?Send)]
impl BoxRegistry for FakeBoxesState {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.records.borrow().get(box_id).cloned()
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        for record in self.records.borrow().values() {
            let Some(root) = record.project.as_ref().and_then(Option::as_ref).map(|project| project.path.as_str()).filter(|root| !root.is_empty()) else {
                continue;
            };
            if record.purpose == "project" && path.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
                let connection = self.connections.borrow().get(&record.id).cloned().flatten();
                return ProjectLocation::Box { box_id: record.id.clone(), record: record.clone(), connection };
            }
        }
        ProjectLocation::Host
    }
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        let ProjectLocation::Box { record, connection, .. } = self.locate(path) else { return Ok(None) };
        match connection {
            Some(connection) if connection.connected() && record.state == "ready" => Ok(Some(connection)),
            _ => Err(Error::new("The project's box is not connected.").with_code("BOX_NOT_READY").with_prop("status", 409)),
        }
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.changes.on(move |box_id| listener(box_id))
    }
}

/// The hub's half.
struct FakeHub(Rc<FakeBoxesState>);
impl FakeHub {
    fn not_modelled<T>() -> Result<T> {
        Err(Error::new("not modelled by the fake hub"))
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.0.connections.borrow().get(box_id).cloned().flatten()
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        Self::not_modelled()
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        Self::not_modelled()
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        Self::not_modelled()
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        Self::not_modelled()
    }
    fn handle_raw(&self, _method: &str, _handler: BoxRawRequestHandler) {}
    fn handle_channel(&self, _kind: BoxChannelKind, _handler: BoxChannelHandler) {}
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.0.connection_changes.on(move |(box_id, connected)| listener(box_id, *connected))
    }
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
    let state = Rc::new(FakeBoxesState::default());
    FakeBoxes { registry: state.clone(), hub: Rc::new(FakeHub(state.clone())), state }
}

impl FakeBoxes {
    /// Register a box; its record's `project.path` makes paths under it box paths. The connection's link changes are announced by the
    /// hub from then on.
    pub fn add(&self, record: StoredBox, connection: Option<Rc<dyn BoxConnection>>) {
        let box_id = record.id.clone();
        self.state.records.borrow_mut().insert(box_id.clone(), Rc::new(record));
        self.state.connections.borrow_mut().insert(box_id.clone(), connection.clone());
        // Like the hub: a connection's link changes are announced per box.
        if let Some(connection) = connection {
            let changes = self.state.connection_changes.clone();
            connection.on_status(Rc::new(move |connected| _ = changes.emit(&(box_id.clone(), connected))));
        }
    }
    /// What the hub and `locate` answer for the box from now on.
    pub fn set_connection(&self, box_id: &str, connection: Option<Rc<dyn BoxConnection>>) {
        self.state.connections.borrow_mut().insert(box_id.to_owned(), connection);
    }
    /// Update a record (state changes) and fire `on_change`. An unknown box is ignored.
    pub fn update(&self, box_id: &str, patch: impl FnOnce(&mut StoredBox)) {
        let Some(record) = self.state.get(box_id) else { return };
        let mut record = StoredBox::clone(&record);
        patch(&mut record);
        self.state.records.borrow_mut().insert(box_id.to_owned(), Rc::new(record));
        self.state.changes.emit(&box_id.to_owned());
    }
    /// Fire the hub's connection-change listeners.
    pub fn emit_connection(&self, box_id: &str, connected: bool) {
        self.state.connection_changes.emit(&(box_id.to_owned(), connected));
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
    running: Cell<bool>,
    exit_code: Cell<Option<i64>>,
    signal: RefCell<Option<String>>,
    /// Output kept for reattach, from `buffer_start`, in emission order.
    buffer: RefCell<Vec<(FakeProcStream, Bytes)>>,
    buffer_start: Cell<i64>,
    output_bytes: Cell<i64>,
    handles: RefCell<Vec<Rc<FakeHandle>>>,
    /// None for a command answered by [`FakeRunHandler`].
    control: RefCell<Weak<FakeProcControl>>,
    behavior: RefCell<FakeProcHandlers>,
    /// Set by [`FakeAgentRestart::Lose`]: the box's `lost` reason.
    lost: RefCell<Option<String>>,
}
impl FakeProc {
    fn new(proc_id: &str, pid: i64) -> Rc<Self> {
        Rc::new(Self {
            proc_id: proc_id.to_owned(),
            pid,
            running: Cell::new(true),
            exit_code: Cell::new(None),
            signal: RefCell::default(),
            buffer: RefCell::default(),
            buffer_start: Cell::new(0),
            output_bytes: Cell::new(0),
            handles: RefCell::default(),
            control: RefCell::default(),
            behavior: RefCell::default(),
            lost: RefCell::default(),
        })
    }
    fn control(&self) -> Option<Rc<FakeProcControl>> {
        self.control.borrow().upgrade()
    }
    fn handles(&self) -> Vec<Rc<FakeHandle>> {
        self.handles.borrow().clone()
    }
    fn emit_output(&self, data: Bytes, stream: FakeProcStream) {
        self.output_bytes.set(self.output_bytes.get() + data.len() as i64);
        self.buffer.borrow_mut().push((stream, data.clone()));
        for handle in self.handles() {
            handle.output(stream).write(data.clone());
        }
    }
    fn exit(&self, code: Option<i64>, signal: Option<&str>) {
        if !self.running.replace(false) {
            return;
        }
        self.exit_code.set(code);
        self.signal.replace(signal.map(str::to_owned));
        let handles = std::mem::take(&mut *self.handles.borrow_mut());
        for handle in handles {
            handle.finish(code, signal);
        }
    }
    fn signalled(&self, signal: &str) {
        if let Some(control) = self.control() {
            control.signals.borrow_mut().push(signal.to_owned());
        }
        let on_signal = self.behavior.borrow().on_signal.clone();
        match on_signal {
            Some(on_signal) => on_signal(signal),
            None => self.exit(None, Some(signal)),
        }
    }
    /// A new handle on it.
    fn open(self: &Rc<Self>) -> Rc<FakeHandle> {
        let handle = FakeHandle::new(self, false);
        self.handles.borrow_mut().push(handle.clone());
        handle
    }
}

/// A [`BoxProcess`] of a [`FakeProc`].
struct FakeHandle {
    proc: Rc<FakeProc>,
    /// A command answered by [`FakeRunHandler`]: signals do nothing.
    loose: bool,
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
    ended: Cell<bool>,
    /// False: the box has not answered its open, so it has no pid and emitted no `spawn`.
    confirmed: Cell<bool>,
    events: BoxProcessEvents,
}
impl FakeHandle {
    fn new(proc: &Rc<FakeProc>, loose: bool) -> Rc<Self> {
        let handle = Self {
            proc: proc.clone(),
            loose,
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            exit_code: Cell::new(None),
            signal_code: RefCell::default(),
            killed: Cell::new(false),
            ended: Cell::new(false),
            confirmed: Cell::new(true),
            events: BoxProcessEvents::new(),
        };
        let proc = proc.clone();
        handle.stdin.on_data(move |chunk| {
            let data = text(chunk);
            if let Some(control) = proc.control() {
                control.input.borrow_mut().push(data.clone().into_owned());
            }
            let on_input = proc.behavior.borrow().on_input.clone();
            if let Some(on_input) = on_input {
                on_input(&data);
            }
        });
        Rc::new(handle)
    }
    fn output(&self, stream: FakeProcStream) -> &PassThrough {
        match stream {
            FakeProcStream::Stdout => &self.stdout,
            FakeProcStream::Stderr => &self.stderr,
        }
    }
    fn finish(&self, code: Option<i64>, signal: Option<&str>) {
        if self.ended.replace(true) {
            return;
        }
        self.exit_code.set(code);
        self.signal_code.replace(signal.map(str::to_owned));
        self.stdout.end();
        self.stderr.end();
        let (events, signal) = (self.events.clone(), signal.map(str::to_owned));
        set_immediate(move || events.emit_exit(code, signal.as_deref()));
    }
    fn detach(&self) {
        if self.ended.replace(true) {
            return;
        }
        let events = self.events.clone();
        set_immediate(move || events.emit_detached());
    }
}
impl BoxProcess for FakeHandle {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        self.confirmed.get().then_some(self.proc.pid)
    }
    fn proc_id(&self) -> Option<&str> {
        Some(&self.proc.proc_id)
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
        if !self.proc.running.get() {
            return false;
        }
        self.killed.set(true);
        if !self.loose {
            self.proc.signalled(signal.map_or("SIGTERM", Signal::name));
        }
        true
    }
    fn resize(&self, cols: i64, rows: i64) {
        if let Some(control) = self.proc.control() {
            control.resizes.borrow_mut().push(FakeProcResize { cols, rows });
        }
    }
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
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
        if self.proc.running.get() {
            self.proc.emit_output(Bytes::copy_from_slice(data.as_ref()), stream);
        }
    }
    /// End the process: `(code, signal)`. Nothing once it has ended.
    pub fn exit(&self, code: Option<i64>, signal: Option<&str>) {
        self.proc.exit(code, signal);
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
    /// The commands [`FakeRunHandler`] is answering.
    loose: RefCell<Vec<Rc<FakeHandle>>>,
    /// `(method, params)` of each `proc.*` request.
    call_waiters: Emitter<(String, Value)>,
    exec_waiters: Emitter<BoxExecOptions>,
    /// How many opens the box still leaves unconfirmed.
    withheld: Cell<u32>,
    unconfirmed: RefCell<Vec<Rc<FakeHandle>>>,
}

impl FakeAgentState {
    fn proc(&self, proc_id: &str) -> Option<Rc<FakeProc>> {
        self.procs.borrow().get(proc_id).map(|entry| entry.proc.clone())
    }
    fn all(&self) -> Vec<Rc<FakeProc>> {
        self.procs.borrow().values().map(|entry| entry.proc.clone()).collect()
    }
    /// A handle was opened: leaves it unconfirmed while any is owed.
    fn opened(&self, handle: &Rc<FakeHandle>) {
        if let Some(left) = self.withheld.get().checked_sub(1) {
            self.withheld.set(left);
            handle.confirmed.set(false);
            self.unconfirmed.borrow_mut().push(handle.clone());
        }
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        let info = |proc: Rc<FakeProc>| BoxDetachedProcInfo {
            proc_id: proc.proc_id.clone(),
            pid: proc.running.get().then_some(proc.pid),
            running: proc.running.get(),
            exit_code: proc.exit_code.get(),
            signal: proc.signal.borrow().clone(),
            output_bytes: proc.output_bytes.get(),
            buffer_start: proc.buffer_start.get(),
            lost: proc.lost.borrow().clone(),
            origin: rt::Origin::new(),
        };
        self.all().into_iter().map(info).collect()
    }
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
    let FakeAgentConnectionOptions { box_id, sys, behavior, run } = options;
    let base = local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id.unwrap_or_else(|| "box-1".into())), sys, ..Default::default() });
    let state = Rc::new(FakeAgentState::default());
    let execs: Rc<RefCell<Vec<BoxExecOptions>>> = Rc::default();
    let next_pid = Cell::new(4000);
    let empty_proc = move |proc_id: &str| FakeProc::new(proc_id, next_pid.replace(next_pid.get() + 1));
    let link = Rc::downgrade(&base);
    let require_connected = Rc::new(move || {
        if link.upgrade().is_some_and(|link| link.connected()) { Ok(()) } else { Err(Error::new("Box is not connected").with_code("BOX_NOT_CONNECTED")) }
    });

    let local_exec = base.exec.borrow().clone();
    let (this, connected, recorded) = (state.clone(), require_connected.clone(), execs.clone());
    base.exec.replace(Rc::new(move |spec| {
        connected()?;
        recorded.borrow_mut().push(spec.clone());
        this.exec_waiters.emit(&spec);
        let Some(detach) = spec.detach.clone() else {
            let Some(answer) = run.as_ref().and_then(|run| run(&spec)) else { return local_exec(spec) };
            let proc = empty_proc("");
            let handle = FakeHandle::new(&proc, true);
            this.loose.borrow_mut().push(handle.clone());
            let (this, answered) = (this.clone(), handle.clone());
            set_immediate(move || {
                if let Some(stdout) = answer.stdout.filter(|text| !text.is_empty()) {
                    answered.stdout.write(stdout);
                }
                if let Some(stderr) = answer.stderr.filter(|text| !text.is_empty()) {
                    answered.stderr.write(stderr);
                }
                answered.proc.running.set(false);
                this.loose.borrow_mut().retain(|loose| !Rc::ptr_eq(loose, &answered));
                answered.finish(Some(answer.code), None);
            });
            return Ok(handle);
        };
        let proc_id = detach.proc_id;
        if this.proc(&proc_id).is_some_and(|proc| proc.running.get()) {
            return Err(Error::new(format!("procId {proc_id} is already running")));
        }
        let proc = empty_proc(&proc_id);
        let control = Rc::new(FakeProcControl {
            spec,
            input: RefCell::default(),
            resizes: RefCell::default(),
            signals: RefCell::default(),
            proc: proc.clone(),
        });
        proc.control.replace(Rc::downgrade(&control));
        this.procs.borrow_mut().insert(proc_id, FakeProcEntry { proc: proc.clone(), control: control.clone() });
        let handle = proc.open();
        this.opened(&handle);
        if let Some(behavior) = &behavior {
            let handlers = behavior(&control);
            proc.behavior.replace(handlers);
        }
        Ok(handle)
    }));

    let (this, connected) = (state.clone(), require_connected.clone());
    base.attach.replace(Rc::new(move |proc_id, from_offset| {
        connected()?;
        let Some(proc) = this.proc(&proc_id) else {
            return Err(Error::new(format!("UNKNOWN_PROC {proc_id}")).with_code("UNKNOWN_PROC"));
        };
        let handle = FakeHandle::new(&proc, false);
        this.opened(&handle);
        let lost = proc.lost.borrow().clone();
        if let Some(lost) = lost {
            // As orq-agent: the open fails; there is no output to replay.
            let events = handle.events.clone();
            rt::next_tick(move || events.emit_error(&Error::new(lost).with_code("LOST")));
            return Ok(handle);
        }
        // Replay what is kept from `from_offset`, each byte on the stream it was emitted on.
        let mut at = proc.buffer_start.get();
        for (stream, data) in proc.buffer.borrow().iter() {
            let end = at + data.len() as i64;
            if end > from_offset {
                handle.output(*stream).write(data.slice((from_offset - at).max(0) as usize..));
            }
            at = end;
        }
        if proc.running.get() {
            proc.handles.borrow_mut().push(handle.clone());
        } else {
            handle.finish(proc.exit_code.get(), proc.signal.borrow().as_deref());
        }
        Ok(handle)
    }));

    let this = state.clone();
    base.detached_procs.replace(Rc::new(move || this.detached_procs()));

    let local_request = base.request.borrow().clone();
    let (this, calls) = (state.clone(), base.calls.clone());
    base.request.replace(Rc::new(move |method, params, options| {
        if !matches!(method.as_str(), "proc.list" | "proc.signal" | "proc.release") {
            return local_request(method, params, options);
        }
        let answer = (|| {
            require_connected()?;
            calls.borrow_mut().push(LocalBoxCall { method: method.clone(), params: params.clone() });
            let (waiters, call) = (this.call_waiters.clone(), (method.clone(), params.clone()));
            set_immediate(move || _ = waiters.emit(&call));
            let param = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default();
            let proc_id = param("procId");
            match method.as_str() {
                "proc.list" => return Ok(to_value(&this.detached_procs())),
                "proc.signal" => {
                    if let Some(proc) = this.proc(proc_id).filter(|proc| proc.running.get()) {
                        proc.signalled(param("signal"));
                    }
                }
                _ => {
                    // As orq-agent: a running process is not released (BUSY); an unknown one is a no-op.
                    if this.proc(proc_id).is_some_and(|proc| proc.running.get()) {
                        return Err(Error::new("the process is still running; signal it first").with_code("BUSY"));
                    }
                    let released = this.procs.borrow_mut().shift_remove(proc_id);
                    drop(released);
                }
            }
            Ok(Value::Null)
        })();
        Box::pin(async move { answer })
    }));

    Rc::new(FakeAgentConnection { base, execs, state })
}

/// The next event `predicate` takes, waiting from this call on.
fn next_matching<E: Clone + 'static>(events: &Emitter<E>, predicate: impl Fn(&E) -> bool + 'static) -> Promise<E> {
    let next = Deferred::new();
    let found = next.promise();
    let listening: Rc<RefCell<Option<Subscription>>> = Rc::default();
    let own = listening.clone();
    let subscription = events.on(move |event| {
        if !predicate(event) {
            return;
        }
        if let Some(subscription) = own.borrow_mut().take() {
            subscription.off();
        }
        next.resolve(event.clone());
    });
    listening.replace(Some(subscription));
    found
}

impl FakeAgentConnection {
    /// A detached process by id.
    pub fn proc(&self, proc_id: &str) -> Option<Rc<FakeProcControl>> {
        self.state.procs.borrow().get(proc_id).map(|entry| entry.control.clone())
    }
    /// Drop the link: detached handles emit `detached`, others end with SIGHUP.
    pub fn drop_link(&self) {
        for proc in self.state.all() {
            let handles = std::mem::take(&mut *proc.handles.borrow_mut());
            handles.iter().for_each(|handle| handle.detach());
        }
        let loose = std::mem::take(&mut *self.state.loose.borrow_mut());
        loose.iter().for_each(|handle| handle.finish(None, Some("SIGHUP")));
        self.base.set_connected(false);
    }
    /// The link comes back.
    pub fn restore_link(&self) {
        self.base.set_connected(true);
    }
    /// The box does not confirm the next `count` opens of a detached process (exec or attach); it runs all the same.
    pub fn withhold_opens(&self, count: u32) {
        self.state.withheld.set(count);
    }
    /// The box confirms, late, the opens it withheld.
    pub fn confirm_opens(&self) {
        for handle in self.state.unconfirmed.take() {
            handle.confirmed.set(true);
            handle.events.emit_spawn();
        }
    }
    /// An orq-agent restart.
    pub fn restart_agent(&self, mode: FakeAgentRestart) {
        if mode == FakeAgentRestart::Forget {
            let forgotten = std::mem::take(&mut *self.state.procs.borrow_mut());
            drop(forgotten);
            return;
        }
        for proc in self.state.all() {
            if !proc.running.replace(false) {
                continue;
            }
            proc.signal.replace(Some("SIGTERM".into()));
            proc.buffer.borrow_mut().clear();
            proc.lost.replace(Some(
                "orq-agent restarted in the box, so this process's output could no longer be followed; it was stopped".into(),
            ));
        }
    }
    /// Resolves with the params of the next `proc.*` request of `method`, waiting from this call on.
    pub fn next_call(&self, method: &str) -> Promise<Value> {
        let method = method.to_owned();
        let call = next_matching(&self.state.call_waiters, move |(called, _)| *called == method);
        rt::spawn(async move { call.await.1 })
    }
    /// Resolves with the next exec matching `predicate`, waiting from this call on.
    pub fn next_exec(&self, predicate: impl Fn(&BoxExecOptions) -> bool + 'static) -> Promise<BoxExecOptions> {
        next_matching(&self.state.exec_waiters, predicate)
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
