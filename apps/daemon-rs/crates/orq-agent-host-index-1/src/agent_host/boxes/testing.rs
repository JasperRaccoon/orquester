//! Port of apps/daemon/src/agent-host/boxes/testing.ts
//!
//! Agent host: test doubles for agent CLIs in boxes.
//!
//! - [`reattachable_box_connection`]: `local_box_connection()` plus what it does not model, a detached process surviving a dropped link and
//!   a reattach from a byte offset (the protocol's own semantics).
//! - [`redirected_box_connection`]: every box file write lands under a temp root, recorded, so a test of "copied into the box at its mapped
//!   path" never touches the real path.
//! - [`rooted_reads_box_connection`]: the box's file reads see a temp root: the box's own files, apart from this machine's same paths (a box
//!   project's host directory is an empty stub).
//! - [`recording_tokens`] / [`recording_sync`]: the broker and the sync seams, recording.
//! - [`write_login_shell`] / [`hide_host_bin_dirs`]: a box where this machine's agent CLIs are out of reach.
//! - [`write_replay_peer`]: a stdio peer that answers each request with the frames a recorded provider fixture shows after that request
//!   (`apps/daemon/test/fixtures/<provider>/`), so a box launch test is tied to observed frames.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::boxes::daemon_client::{BoxSyncClient, BoxTokenSource};
use orq_agent_host_support_1::agent_host::host_protocol::BoxTokenRequest;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    AgentTokenGrant, BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions,
    BoxExit, BoxProcessEvents, BoxProcessExt, BoxReadTarOptions, BoxRequestOptions, BoxSyncScope, BoxTranscriptRequest, BoxWriteFileOptions,
    BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, LocalRequest, local_box_connection};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, sync};
use rt::process::{SIGKILL, SIGTERM, Signal, SpawnSyncOptions, node_path, spawn_sync};
use rt::promise::tick;
use rt::stream::{Bytes, Duplex, PassThrough, Readable, Writable};
use rt::{Deferred, Error, Promise, Result, json};
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// TS's `Object.assign(Object.create(base), { … })`: a [`BoxConnection`] that is `self.base` but for the four methods given.
macro_rules! box_connection_over_base {
    ($name:ty { $($methods:tt)* }) => {
        #[async_trait(?Send)]
        impl BoxConnection for $name {
            fn box_id(&self) -> &str {
                self.base.box_id()
            }
            fn sys(&self) -> Rc<BoxSysInfo> {
                self.base.sys()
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
            async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
                self.base.request_raw(method, params, options).await
            }
            fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
                self.base.exec(options)
            }
            fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
                self.base.attach(proc_id, from_offset)
            }
            async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
                self.base.open_tcp(port, host).await
            }
            async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
                self.base.forward_to_host(box_port, options).await
            }
            async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
                self.base.open_channel(spec).await
            }
            async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
                self.base.read_tar(path, options).await
            }
            async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
                self.base.write_tar(path, tar, options).await
            }
            fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
                self.base.on_event(name, listener)
            }
            fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
                self.base.on_status(listener)
            }
            $($methods)*
        }
    };
}

// Detach and reattach

struct DetachedRecord {
    real: Rc<dyn BoxProcess>,
    /// Every output byte so far with whether it went to stdout, both streams in emission order.
    chunks: RefCell<Vec<(bool, Bytes)>>,
    exit: RefCell<Option<BoxExit>>,
    /// The proxy currently attached, if any.
    proxy: RefCell<Option<Rc<ProxyProcess>>>,
    /// Set by [`ReattachableBoxConnection::restart_agent`] (`Lose`): the box's `lost` reason.
    lost: Option<String>,
}
impl DetachedRecord {
    fn text(&self) -> String {
        let chunks = self.chunks.borrow();
        rt::buffer::into_utf8(chunks.iter().flat_map(|(_, data)| data.iter().copied()).collect())
    }
    fn output_bytes(&self) -> usize {
        self.chunks.borrow().iter().map(|(_, data)| data.len()).sum()
    }
    fn attached(&self) -> Option<Rc<ProxyProcess>> {
        self.proxy.borrow().clone()
    }
}

/// What a caller of `exec` or `attach` holds of a detached process.
struct ProxyProcess {
    /// `None`: an attach to a process the box does not hold.
    record: Option<Rc<DetachedRecord>>,
    proc_id: String,
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl ProxyProcess {
    fn new(record: Option<Rc<DetachedRecord>>, proc_id: &str) -> Rc<Self> {
        let proxy = Rc::new(ProxyProcess {
            record,
            proc_id: proc_id.to_owned(),
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            events: BoxProcessEvents::new(),
        });
        let this = Rc::downgrade(&proxy);
        // The process this proxy is attached to, while it is.
        let attached = move || {
            let this = this.upgrade()?;
            let record = this.record.as_ref()?;
            record.attached().is_some_and(|current| Rc::ptr_eq(&current, &this)).then(|| record.real.clone())
        };
        let to = attached.clone();
        proxy.stdin.on_data(move |chunk| {
            if let Some(real) = to() {
                real.stdin().write(chunk);
            }
        });
        proxy.stdin.on_end(move || {
            if let Some(real) = attached() {
                real.stdin().end();
            }
        });
        proxy
    }
    fn output(&self, out: bool) -> &PassThrough {
        if out { &self.stdout } else { &self.stderr }
    }
    fn exit(&self) -> Option<BoxExit> {
        self.record.as_ref()?.exit.borrow().clone()
    }
}
impl BoxProcess for ProxyProcess {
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
        self.record.as_ref()?.real.pid()
    }
    fn proc_id(&self) -> Option<&str> {
        Some(&self.proc_id)
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit()?.code
    }
    fn signal_code(&self) -> Option<String> {
        self.exit()?.signal
    }
    fn killed(&self) -> bool {
        self.record.as_ref().is_some_and(|record| record.real.killed())
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        self.record.as_ref().is_some_and(|record| record.real.kill(signal))
    }
    fn resize(&self, _cols: i64, _rows: i64) {
        // No PTY here.
    }
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// `queueMicrotask`.
fn later(task: impl FnOnce() + 'static) {
    rt::spawn(async move {
        tick().await;
        task();
    })
    .detach();
}

/// The output from `from_offset` on, and the end of a process that is over.
fn feed(record: &Rc<DetachedRecord>, proxy: &Rc<ProxyProcess>, from_offset: i64) {
    let from = usize::try_from(from_offset).unwrap_or(0);
    let mut offset = 0;
    let chunks = record.chunks.borrow().clone();
    for (out, data) in chunks {
        let end = offset + data.len();
        if end > from {
            proxy.output(out).write(data.slice(from.saturating_sub(offset)..));
        }
        offset = end;
    }
    let exit = record.exit.borrow().clone();
    if let Some(exit) = exit {
        proxy.stdout.end();
        proxy.stderr.end();
        let proxy = proxy.clone();
        later(move || {
            proxy.events.exit.emit(&exit);
        });
    }
}

/// `procId` → its output so far, on every chunk.
type OutputEvents = Rc<RefCell<IndexMap<String, Emitter<String>>>>;

fn output_of(output: &OutputEvents, proc_id: &str) -> Emitter<String> {
    output.borrow_mut().entry(proc_id.to_owned()).or_default().clone()
}

type DetachedRecords = Rc<RefCell<IndexMap<String, Rc<DetachedRecord>>>>;

/// Wire a started process to its record: every output byte is kept and goes to whatever proxy is attached.
fn follow(record: &Rc<DetachedRecord>, proc_id: &str, output: &OutputEvents) {
    let real = &record.real;
    for (out, stream) in [(true, real.stdout()), (false, real.stderr())] {
        let (record, told) = (record.clone(), output_of(output, proc_id));
        stream.on_data(move |data| {
            record.chunks.borrow_mut().push((out, data.clone()));
            if let Some(proxy) = record.attached() {
                proxy.output(out).write(data);
            }
            told.emit(&record.text());
        });
    }
    let to = record.clone();
    real.on_spawn(move || {
        if let Some(proxy) = to.attached() {
            proxy.events.emit_spawn();
        }
    });
    let to = record.clone();
    real.on_error(move |error| {
        if let Some(proxy) = to.attached() {
            proxy.events.error.emit(error);
        }
    });
    let to = record.clone();
    real.on_exit(move |code, signal| {
        let exit = BoxExit { code, signal: signal.map(str::to_owned) };
        to.exit.replace(Some(exit.clone()));
        if let Some(proxy) = to.attached() {
            proxy.stdout.end();
            proxy.stderr.end();
            proxy.events.exit.emit(&exit);
        }
    });
}

/// Send `signal` and wait for the exit it causes.
async fn end_process(real: &Rc<dyn BoxProcess>, signal: Signal) {
    let exited = Deferred::new();
    let ended = exited.clone();
    real.once_exit(move |_, _| {
        ended.resolve(());
    });
    real.kill(Some(signal));
    exited.promise().await;
}

/// One `attach` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxAttachCall {
    pub proc_id: String,
    pub from_offset: i64,
}

/// How [`ReattachableBoxConnection::restart_agent`] leaves its detached processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartAgentMode {
    /// As an `orq-agent` that records them (`procstate.go`): listed as ended and `lost` with the reason, an attach refused with `LOST`.
    Lose,
    /// As one that does not: no trace of them.
    Forget,
    /// Listed as ended with neither an exit code nor a signal (an `orq-agent` that could not tell how it ended), and an attach replays that.
    Unrecorded,
}

/// A [`LocalBoxConnection`] (reached by deref) whose `exec`, `attach` and `request` model detached processes. They are replaced on the
/// double itself, so a test can still replace any method: `connection.exec.replace(..)`.
pub struct ReattachableBoxConnection {
    base: Rc<LocalBoxConnection>,
    detached: DetachedRecords,
    /// Every process this double started.
    started: Rc<RefCell<Vec<Rc<dyn BoxProcess>>>>,
    output: OutputEvents,
    attaches: Rc<RefCell<Vec<BoxAttachCall>>>,
    releases: Rc<RefCell<Vec<String>>>,
}
impl Deref for ReattachableBoxConnection {
    type Target = LocalBoxConnection;
    fn deref(&self) -> &LocalBoxConnection {
        &self.base
    }
}
impl ReattachableBoxConnection {
    /// The link drops: every attached detached process emits `detached`; the processes run on.
    pub fn drop_link(&self) {
        self.base.set_connected(false);
        let records: Vec<_> = self.detached.borrow().values().cloned().collect();
        for record in records {
            if record.exit.borrow().is_some() {
                continue;
            }
            let proxy = record.proxy.take();
            if let Some(proxy) = proxy {
                proxy.events.detached.emit(&());
            }
        }
    }
    /// The link is back.
    pub fn restore_link(&self) {
        self.base.set_connected(true);
    }
    /// `attach` calls made, for assertions.
    pub fn attaches(&self) -> Vec<BoxAttachCall> {
        self.attaches.borrow().clone()
    }
    /// Detached processes released (`proc.release` of an ended one), in order.
    pub fn releases(&self) -> Vec<String> {
        self.releases.borrow().clone()
    }
    /// Resolves once a detached process's whole output so far satisfies `predicate` (attached or not). Listens from the call on.
    pub fn output_seen(&self, proc_id: &str, predicate: impl Fn(&str) -> bool + 'static) -> Promise<()> {
        let record = self.detached.borrow().get(proc_id).cloned();
        if record.is_some_and(|record| predicate(&record.text())) {
            return Promise::resolved(());
        }
        let seen = Deferred::new();
        let promise = seen.promise();
        let listening: Rc<Cell<Option<Subscription>>> = Rc::default();
        let own = listening.clone();
        listening.set(Some(output_of(&self.output, proc_id).on(move |text| {
            if !predicate(text) {
                return;
            }
            if let Some(listening) = own.take() {
                listening.off();
            }
            seen.resolve(());
        })));
        promise
    }
    /// SIGKILL every process this double started (a test's cleanup).
    pub async fn kill_all(&self) {
        let started = self.started.borrow().clone();
        rt::promise::all_settled(started.into_iter().map(|process| async move {
            if process.exit_code().is_none() && process.signal_code().is_none() {
                end_process(&process, SIGKILL).await;
            }
        }))
        .await;
    }
    /// `orq-agent` restarts in the box while the link is down; its detached processes end. `reason`: of [`RestartAgentMode::Lose`]; `None`:
    /// `orq-agent restarted in the box; it was stopped`.
    pub async fn restart_agent(&self, mode: RestartAgentMode, reason: Option<&str>) {
        let reason = reason.unwrap_or("orq-agent restarted in the box; it was stopped");
        let records = self.detached.borrow().clone();
        for (proc_id, record) in records {
            let running = record.exit.borrow().is_none();
            if running {
                end_process(&record.real, SIGTERM).await;
            }
            let ended = |chunks: Vec<(bool, Bytes)>, signal: Option<&str>, lost: Option<&str>| {
                Rc::new(DetachedRecord {
                    real: record.real.clone(),
                    chunks: RefCell::new(chunks),
                    exit: RefCell::new(Some(BoxExit { code: None, signal: signal.map(str::to_owned) })),
                    proxy: RefCell::default(),
                    lost: lost.map(str::to_owned),
                })
            };
            let left = match mode {
                RestartAgentMode::Forget => None,
                RestartAgentMode::Unrecorded => Some(ended(record.chunks.borrow().clone(), None, None)),
                // Its output went with the old orq-agent: nothing to replay.
                RestartAgentMode::Lose => Some(ended(Vec::new(), Some("SIGTERM"), Some(reason))),
            };
            let mut detached = self.detached.borrow_mut();
            match left {
                None => detached.shift_remove(&proc_id),
                Some(record) => detached.insert(proc_id, record),
            };
        }
    }
}
box_connection_over_base!(ReattachableBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.base.request_value(method, params, options).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.base.read_file(path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.base.write_file(path, data, options).await
    }
});

/// A connection to this machine whose detached processes outlive a dropped link.
pub fn reattachable_box_connection(options: LocalBoxConnectionOptions) -> Rc<ReattachableBoxConnection> {
    let base = local_box_connection(options);
    let detached = DetachedRecords::default();
    let started: Rc<RefCell<Vec<Rc<dyn BoxProcess>>>> = Rc::default();
    let output = OutputEvents::default();
    let attaches: Rc<RefCell<Vec<BoxAttachCall>>> = Rc::default();
    let releases: Rc<RefCell<Vec<String>>> = Rc::default();

    let base_exec = base.exec.borrow().clone();
    let (records, running, outputs) = (detached.clone(), started.clone(), output.clone());
    base.exec.replace(Rc::new(move |options| {
        let proc_id = options.detach.as_ref().map(|detach| detach.proc_id.clone());
        let real = base_exec(options)?;
        running.borrow_mut().push(real.clone());
        let Some(proc_id) = proc_id else { return Ok(real) };
        let record = Rc::new(DetachedRecord {
            real,
            chunks: RefCell::default(),
            exit: RefCell::default(),
            proxy: RefCell::default(),
            lost: None,
        });
        let proxy = ProxyProcess::new(Some(record.clone()), &proc_id);
        record.proxy.replace(Some(proxy.clone()));
        records.borrow_mut().insert(proc_id.clone(), record.clone());
        follow(&record, &proc_id, &outputs);
        Ok(proxy)
    }));

    // The link state is the double's own; a `Weak`, since the connection holds this closure.
    let (records, calls, link) = (detached.clone(), attaches.clone(), Rc::downgrade(&base));
    base.attach.replace(Rc::new(move |proc_id, from_offset| {
        calls.borrow_mut().push(BoxAttachCall {
            proc_id: proc_id.clone(),
            from_offset,
        });
        if !link.upgrade().is_some_and(|base| base.connected()) {
            return Err(Error::new("Box is not connected").with_code("BOX_NOT_CONNECTED"));
        }
        let record = records.borrow().get(&proc_id).cloned();
        let proxy = ProxyProcess::new(record.clone(), &proc_id);
        let attached = proxy.clone();
        let Some(record) = record else {
            later(move || {
                attached.events.error.emit(&Error::new(format!("no detached process {}", attached.proc_id)).with_code("NOT_FOUND"));
            });
            return Ok(proxy);
        };
        if let Some(lost) = record.lost.clone() {
            later(move || {
                attached.events.error.emit(&Error::new(lost).with_code("LOST"));
            });
            return Ok(proxy);
        }
        record.proxy.replace(Some(proxy.clone()));
        later(move || {
            attached.events.emit_spawn();
            feed(&record, &attached, from_offset);
        });
        Ok(proxy)
    }));

    let base_request = base.request.borrow().clone();
    let (records, released) = (detached.clone(), releases.clone());
    let request: LocalRequest = Rc::new(move |method, params, options| {
        let answer = match method.as_str() {
            "proc.list" => Ok(records.borrow().iter().map(|(proc_id, record)| listed(proc_id, record)).collect()),
            "proc.signal" => {
                let record = records.borrow().get(json::get_str(&params, &["procId"]).unwrap_or_default()).cloned();
                if let Some(record) = record {
                    record.real.kill(json::get_str(&params, &["signal"]).and_then(Signal::from_name));
                }
                Ok(Value::Null)
            }
            "proc.release" => {
                let proc_id = json::get_str(&params, &["procId"]).unwrap_or_default();
                // As the box agent (`procs.go`): a process that still runs is not released.
                if records.borrow().get(proc_id).is_some_and(|record| record.exit.borrow().is_none()) {
                    Err(Error::new("the process is still running; signal it first").with_code("BUSY"))
                } else {
                    records.borrow_mut().shift_remove(proc_id);
                    released.borrow_mut().push(proc_id.to_owned());
                    Ok(Value::Null)
                }
            }
            _ => return base_request(method, params, options),
        };
        Box::pin(async move { answer })
    });
    base.request.replace(request);

    Rc::new(ReattachableBoxConnection {
        base,
        detached,
        started,
        output,
        attaches,
        releases,
    })
}

/// A detached process's `proc.list` entry.
fn listed(proc_id: &str, record: &DetachedRecord) -> Value {
    let exit = record.exit.borrow().clone();
    let running = exit.is_none();
    let BoxExit { code, signal } = exit.unwrap_or_default();
    let mut entry = json!({
        "procId": proc_id,
        "pid": record.real.pid(),
        "running": running,
        "exitCode": code,
        "signal": signal,
        "outputBytes": record.output_bytes(),
        "bufferStart": 0,
    });
    if let Some(lost) = &record.lost {
        entry["lost"] = lost.as_str().into();
    }
    entry
}

// File writes into the "box", redirected

/// `join(root, boxPath)` without its drive, separators normalised.
fn under_root(root: &str, box_path: &str) -> String {
    let drive = matches!(box_path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    let path = if drive { &box_path[2..] } else { box_path };
    rt::path::join(&[root, &path.replace('\\', "/")])
}

/// What [`redirected_box_connection`] makes.
pub struct RedirectedBoxConnection {
    base: Rc<dyn BoxConnection>,
    root: String,
    writes: RefCell<Vec<String>>,
}
impl RedirectedBoxConnection {
    /// Every box path written, in order.
    pub fn writes(&self) -> Vec<String> {
        self.writes.borrow().clone()
    }
    /// Where a box path's bytes landed.
    pub fn local_path_of(&self, box_path: &str) -> String {
        under_root(&self.root, box_path)
    }
}
box_connection_over_base!(RedirectedBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.base.request_value(method, params, options).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.base.read_file(path, options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.writes.borrow_mut().push(path.to_owned());
        let target = self.local_path_of(path);
        rt::fs::mkdir(&rt::path::dirname(&target), MkdirOptions::RECURSIVE).await?;
        self.base.write_file(&target, data, BoxWriteFileOptions { mkdirs: Some(true), ..options }).await
    }
});

/// A connection whose file writes land under `root` (box path → `root` + the path, separators normalised).
pub fn redirected_box_connection(base: Rc<dyn BoxConnection>, root: &str) -> Rc<RedirectedBoxConnection> {
    Rc::new(RedirectedBoxConnection {
        base,
        root: root.to_owned(),
        writes: RefCell::default(),
    })
}

struct RootedReadsBoxConnection {
    base: Rc<dyn BoxConnection>,
    root: String,
}
box_connection_over_base!(RootedReadsBoxConnection {
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        let mut params = params;
        if (method == "fs.stat" || method == "fs.readdir")
            && let Some(path) = json::get_str(&params, &["path"])
        {
            params["path"] = under_root(&self.root, path).into();
        }
        self.base.request_value(method, params, options).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.base.read_file(&under_root(&self.root, path), options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        self.base.write_file(path, data, options).await
    }
});

/// A connection whose file reads (`fs.stat`, `fs.readdir`, `read_file`) see `root` + the box path.
pub fn rooted_reads_box_connection(base: Rc<dyn BoxConnection>, root: &str) -> Rc<dyn BoxConnection> {
    Rc::new(RootedReadsBoxConnection { base, root: root.to_owned() })
}

// The broker and the sync seams

/// A token broker that records what it is asked.
pub struct RecordingTokens {
    pub requests: RefCell<Vec<BoxTokenRequest>>,
    /// The grant the next requests answer.
    pub grant: RefCell<AgentTokenGrant>,
}
#[async_trait(?Send)]
impl BoxTokenSource for RecordingTokens {
    async fn get_token(&self, request: &BoxTokenRequest, _signal: Option<&AbortSignal>) -> Result<AgentTokenGrant> {
        self.requests.borrow_mut().push(request.clone());
        Ok(self.grant.borrow().clone())
    }
}

/// A broker that answers `grant`.
pub fn recording_tokens(grant: AgentTokenGrant) -> Rc<RecordingTokens> {
    Rc::new(RecordingTokens {
        requests: RefCell::default(),
        grant: RefCell::new(grant),
    })
}

/// One call on [`RecordingSync`].
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedSyncCall {
    /// TS's method name: `ensureSynced`, `pushForResume`, `pullAfterTurn`, `turnEnded`, `turnStarted`.
    pub op: &'static str,
    pub box_id: String,
    /// The scope or request as JSON, or the thread id.
    pub detail: Value,
}

/// The sync seams, recording.
#[derive(Default)]
pub struct RecordingSync {
    pub calls: RefCell<Vec<RecordedSyncCall>>,
}
impl RecordingSync {
    fn record(&self, op: &'static str, box_id: &str, detail: Value) -> Result<()> {
        self.calls.borrow_mut().push(RecordedSyncCall {
            op,
            box_id: box_id.to_owned(),
            detail,
        });
        Ok(())
    }
}
#[async_trait(?Send)]
impl BoxSyncClient for RecordingSync {
    async fn ensure_synced(&self, box_id: &str, scope: &BoxSyncScope, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("ensureSynced", box_id, rt::json::to_value(scope))
    }
    async fn push_for_resume(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("pushForResume", box_id, rt::json::to_value(request))
    }
    async fn pull_after_turn(&self, box_id: &str, request: &BoxTranscriptRequest, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("pullAfterTurn", box_id, rt::json::to_value(request))
    }
    async fn turn_ended(&self, box_id: &str, thread_id: &str, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("turnEnded", box_id, thread_id.into())
    }
    async fn turn_started(&self, box_id: &str, thread_id: &str, _signal: Option<&AbortSignal>) -> Result<()> {
        self.record("turnStarted", box_id, thread_id.into())
    }
}

/// Sync seams that do nothing but record.
pub fn recording_sync() -> Rc<RecordingSync> {
    Rc::new(RecordingSync::default())
}

// This machine's CLIs, out of the box's reach

/// Writes an executable through another process: a child forked by a parallel test would briefly hold our own write descriptor, and running the
/// file then fails with ETXTBSY.
#[track_caller]
pub fn write_executable(path: &str, text: &str) {
    let options = SpawnSyncOptions { input: Some(text.as_bytes().to_vec()), ..Default::default() };
    let written = spawn_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", path], options).unwrap();
    assert_eq!(written.status, Some(0), "{path} was not written");
}

/// What the stand-in CLIs and install commands of the box tests run.
const LOGIN_TOOLS: [&str; 4] = ["sh", "env", "mkdir", "chmod"];

/// A login shell (`<home>/sh`) that reports a PATH of the few tools above and Node.js, never a system bin dir (this machine may have an agent CLI
/// there), and an empty `~/.local/bin`. The shell's path.
#[track_caller]
pub fn write_login_shell(home: &str) -> String {
    let tools = rt::path::join(&[home, "login-tools"]);
    sync::mkdir(&tools, MkdirOptions::RECURSIVE).unwrap();
    sync::mkdir(&rt::path::join(&[home, ".local", "bin"]), MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(&node_path(), &format!("{tools}/node")).unwrap();
    for tool in LOGIN_TOOLS {
        let found = ["/bin", "/usr/bin"].map(|dir| format!("{dir}/{tool}")).into_iter().find(|file| sync::exists(file));
        sync::symlink(&found.unwrap_or_else(|| panic!("no {tool} on this machine")), &format!("{tools}/{tool}")).unwrap();
    }
    let shell = rt::path::join(&[home, "sh"]);
    write_executable(&shell, &format!("#!/bin/sh\nprintf \"%s\" \"{tools}\"\n"));
    shell
}

/// Takes the system bin dirs a launch looks in beside the login PATH off every command's PATH, for a box that must have no CLI.
pub fn hide_host_bin_dirs(connection: &LocalBoxConnection) {
    let exec = connection.exec.borrow().clone();
    connection.exec.replace(Rc::new(move |mut options: BoxExecOptions| {
        if let Some(path) = options.env.as_mut().and_then(|env| env.get_mut("PATH")) {
            *path = path.split(':').filter(|dir| !["/usr/local/bin", "/opt/homebrew/bin"].contains(dir)).collect::<Vec<_>>().join(":");
        }
        exec(options)
    }));
}

// A fixture replay peer

/// What a replay peer does beyond its fixture.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPeerExtras {
    /// Answers for methods the fixture never shows (`account/login/start` …), by method.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<IndexMap<String, Value>>,
    /// Frames to send right after answering `method` (server requests or notifications).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<IndexMap<String, Vec<Value>>>,
    /// What `<peer> --version` prints (a launch's version probe).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What `<peer> inspect --json` prints (Grok's own inventory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspect: Option<Value>,
}

/// [`write_replay_peer`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayPeer {
    /// The executable (any argv: it reads the config beside itself).
    pub bin: String,
    /// Every frame it received, one JSON per line.
    pub log_path: String,
    pub dir: String,
}

const REPLAY_PEER_SOURCE: &str = r#"#!/usr/bin/env node
// Generated by agent-host/boxes/testing.ts: answers each request with the frames a recorded
// fixture shows after the same request; logs everything it receives.
import { appendFileSync, readFileSync } from "node:fs";
const config = JSON.parse(readFileSync(new URL("./config.json", import.meta.url), "utf8"));
if (process.argv.includes("--version")) {
  process.stdout.write((config.version ?? "replay-peer 0.0.0") + "\n");
  process.exit(0);
}
if (process.argv[2] === "inspect") {
  process.stdout.write(JSON.stringify(config.inspect ?? {}) + "\n");
  process.exit(0);
}
const frames = readFileSync(config.fixture, "utf8").split("\n").filter((l) => l.trim().length > 0).map((l) => JSON.parse(l));
const log = (record) => { try { appendFileSync(config.logPath, JSON.stringify(record) + "\n"); } catch {} };
const send = (frame) => process.stdout.write(JSON.stringify(frame) + "\n");
let cursor = 0;
let serverId = 1000;
const answer = (frame) => {
  for (let i = cursor; i < frames.length; i += 1) {
    const f = frames[i];
    if (f.dir !== "send" || f.frame.method !== frame.method) continue;
    cursor = i + 1;
    for (let j = cursor; j < frames.length && frames[j].dir !== "send"; j += 1) {
      if (frames[j].dir !== "recv") continue;
      const out = { ...frames[j].frame };
      if (out.id !== undefined && out.method === undefined && out.id === f.frame.id) out.id = frame.id;
      send(out);
    }
    return true;
  }
  return false;
};
let buffer = "";
process.stdin.on("data", (chunk) => {
  buffer += chunk.toString("utf8");
  let index;
  while ((index = buffer.indexOf("\n")) !== -1) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    if (line.length === 0) continue;
    const frame = JSON.parse(line);
    log(frame);
    if (frame.method === undefined) continue;
    if (!answer(frame) && frame.id !== undefined) {
      if (config.results && Object.prototype.hasOwnProperty.call(config.results, frame.method)) {
        send({ id: frame.id, result: config.results[frame.method] });
      } else {
        send({ id: frame.id, error: { code: -32601, message: "Method not found: " + frame.method } });
      }
    }
    for (const extra of (config.after && config.after[frame.method]) || []) {
      send(extra.method !== undefined && extra.id === "next" ? { ...extra, id: serverId++ } : extra);
    }
  }
});
process.stdin.on("end", () => process.exit(0));
"#;

/// Write the replay peer for the fixture file `fixture` as an executable, in a temp dir of its own.
pub fn write_replay_peer(fixture: &str, extras: ReplayPeerExtras) -> Result<ReplayPeer> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Config<'a> {
        fixture: &'a str,
        log_path: &'a str,
        #[serde(flatten)]
        extras: ReplayPeerExtras,
    }
    let dir = sync::mkdtemp(&rt::path::join(&[&rt::os::tmpdir(), "box-replay-peer-"]))?;
    let log_path = rt::path::join(&[&dir, "received.ndjson"]);
    sync::write_file(&log_path, "")?;
    let config = Config { fixture, log_path: &log_path, extras };
    sync::write_file(&rt::path::join(&[&dir, "config.json"]), json::stringify(&config))?;
    let bin = rt::path::join(&[&dir, "peer.mjs"]);
    write_executable(&bin, REPLAY_PEER_SOURCE);
    Ok(ReplayPeer { bin, log_path, dir })
}
