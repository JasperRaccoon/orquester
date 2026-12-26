//! Port of apps/daemon/src/boxes/testing.ts
//!
//! Test doubles for the box seams (`contracts.rs`).
//!
//! [`local_box_connection`] is a [`BoxConnection`] whose "box" is this machine: exec runs a local child process, the fs
//! methods use `rt::fs`, TCP opens a local socket. Modules that consume a `BoxConnection` (fs and git routing, agent
//! spawning, sync, tooling) test against it without a real box or `orq-agent`. It does not model disconnects except
//! through `set_connected`.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxArch, BoxChannelSpec, BoxDetachedProcInfo, BoxLibc, BoxNic, BoxOs, BoxPathMap, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions,
    BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::events::{Emitter, Subscription};
use rt::stream::{Duplex, Readable};
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// TS `Partial<BoxSysInfo>`: the fields a test sets.
#[derive(Clone, Debug, Default)]
pub struct BoxSysInfoOverrides {
    pub os: Option<BoxOs>,
    pub arch: Option<BoxArch>,
    pub libc: Option<Option<BoxLibc>>,
    pub hostname: Option<String>,
    pub os_release: Option<String>,
    pub user: Option<String>,
    pub is_root: Option<bool>,
    pub can_elevate: Option<bool>,
    pub home: Option<String>,
    pub shell: Option<String>,
    pub tmux: Option<bool>,
    pub docker: Option<bool>,
    pub cpus: Option<i64>,
    pub mem_bytes: Option<i64>,
    pub gpus: Option<Vec<String>>,
    pub agent_path: Option<String>,
    pub data_dir: Option<String>,
    pub container: Option<bool>,
    pub kvm: Option<bool>,
}
impl BoxSysInfoOverrides {
    /// `{ ...sys, ...overrides }`.
    pub fn apply(self, sys: BoxSysInfo) -> BoxSysInfo {
        BoxSysInfo {
            os: self.os.unwrap_or(sys.os),
            arch: self.arch.unwrap_or(sys.arch),
            libc: self.libc.unwrap_or(sys.libc),
            hostname: self.hostname.unwrap_or(sys.hostname),
            os_release: self.os_release.unwrap_or(sys.os_release),
            user: self.user.unwrap_or(sys.user),
            is_root: self.is_root.unwrap_or(sys.is_root),
            can_elevate: self.can_elevate.unwrap_or(sys.can_elevate),
            home: self.home.unwrap_or(sys.home),
            shell: self.shell.unwrap_or(sys.shell),
            tmux: self.tmux.unwrap_or(sys.tmux),
            docker: self.docker.unwrap_or(sys.docker),
            cpus: self.cpus.unwrap_or(sys.cpus),
            mem_bytes: self.mem_bytes.unwrap_or(sys.mem_bytes),
            gpus: self.gpus.unwrap_or(sys.gpus),
            agent_path: self.agent_path.unwrap_or(sys.agent_path),
            data_dir: self.data_dir.unwrap_or(sys.data_dir),
            container: self.container.unwrap_or(sys.container),
            kvm: self.kvm.or(sys.kvm),
        }
    }
}

/// This machine as `orq-agent` would report it (no tmux, no docker, no GPUs), with `overrides`.
pub fn local_sys_info(overrides: BoxSysInfoOverrides) -> BoxSysInfo {
    todo!()
}

/// A handler of [`LocalBoxConnectionOptions::raw_handlers`].
pub type LocalRawHandler = Rc<dyn Fn(Value) -> LocalBoxFuture<'static, Result<Value>>>;

/// Options of [`local_box_connection`].
#[derive(Clone, Default)]
pub struct LocalBoxConnectionOptions {
    /// Default `local-test-box`.
    pub box_id: Option<String>,
    pub sys: BoxSysInfoOverrides,
    /// Default [`BoxPathMap::Identity`].
    pub paths: Option<BoxPathMap>,
    /// Extra handlers for feature-namespace requests (`sync.*`, `tooling.*`).
    pub raw_handlers: IndexMap<String, LocalRawHandler>,
    /// `fs.watch` watches for real and emits `fs.change` events, as `orq-agent` does; `set_connected(false)` ends every
    /// watch, as a dropped link does. Off by default: `fs.watch` is then a no-op.
    pub watch: bool,
    /// `set_connected(false)` destroys every open `open_channel` stream, as a dropped link does.
    pub drop_channels_on_disconnect: bool,
    /// The hello's capabilities (`ssh-server`, …). Default: none.
    pub capabilities: Option<Vec<BoxAgentCapability>>,
    /// The hello's `sshHostKey`.
    pub ssh_host_key: Option<String>,
    /// With `ssh-server`: an `ssh` channel connects to this local TCP port (a stand-in for the built-in server).
    pub ssh_server_port: Option<u16>,
    /// The hello's NIC report; `emit_event("sys.nics", …)` replaces it, as the hub's connection does. Default: not
    /// reported.
    pub nics: Option<Vec<BoxNic>>,
}

/// One request made on a [`LocalBoxConnection`].
#[derive(Clone, Debug, PartialEq)]
pub struct LocalBoxCall {
    pub method: String,
    pub params: Value,
}

/// `(method, params, options)`.
pub type LocalRequest = Rc<dyn Fn(String, Value, BoxRequestOptions) -> LocalBoxFuture<'static, Result<Value>>>;
pub type LocalExec = Rc<dyn Fn(BoxExecOptions) -> Result<Rc<dyn BoxProcess>>>;
/// `(proc_id, from_offset)`.
pub type LocalAttach = Rc<dyn Fn(String, i64) -> Result<Rc<dyn BoxProcess>>>;
/// `(port, host)`.
pub type LocalOpenTcp = Rc<dyn Fn(u16, Option<String>) -> LocalBoxFuture<'static, Result<Duplex>>>;
/// `(box_port, options)`.
pub type LocalForwardToHost = Rc<dyn Fn(u16, BoxForwardToHostOptions) -> LocalBoxFuture<'static, Result<Rc<dyn BoxHostForward>>>>;
pub type LocalOpenChannel = Rc<dyn Fn(BoxChannelSpec) -> LocalBoxFuture<'static, Result<Duplex>>>;
/// `(path, options)`.
pub type LocalReadFile = Rc<dyn Fn(String, BoxReadFileOptions) -> LocalBoxFuture<'static, Result<Readable>>>;
/// `(path, data, options)`.
pub type LocalWriteFile = Rc<dyn Fn(String, BoxFileData, BoxWriteFileOptions) -> LocalBoxFuture<'static, Result<()>>>;
/// `(path, options)`.
pub type LocalReadTar = Rc<dyn Fn(String, BoxReadTarOptions) -> LocalBoxFuture<'static, Result<Readable>>>;
/// `(path, tar, options)`.
pub type LocalWriteTar = Rc<dyn Fn(String, Readable, BoxWriteTarOptions) -> LocalBoxFuture<'static, Result<()>>>;
pub type LocalDetachedProcs = Rc<dyn Fn() -> Vec<BoxDetachedProcInfo>>;

/// What the double's own methods share. They hold this, never the connection.
struct LocalBoxState {
    options: LocalBoxConnectionOptions,
    connected: Cell<bool>,
    nics: RefCell<Option<Vec<BoxNic>>>,
    events: RefCell<IndexMap<String, Emitter<Value>>>,
    status: Emitter<bool>,
    watchers: RefCell<IndexMap<String, rt::fs::FsWatcher>>,
    /// Open `open_channel` streams, with `drop_channels_on_disconnect`.
    channels: RefCell<Vec<Duplex>>,
}

/// The double. As on the TS object, a test replaces a method by its name and keeps the one before:
/// `let exec = connection.exec.replace(Rc::new(move |options| ..))` (or `.borrow().clone()` to only read it). The method
/// call `connection.exec(options)` runs whatever is set. A replacement that needs the connection itself holds a `Weak`.
pub struct LocalBoxConnection {
    box_id: String,
    /// A test changes a fact with `Rc::make_mut(&mut connection.sys.borrow_mut())`.
    pub sys: Rc<RefCell<Rc<BoxSysInfo>>>,
    /// Every request made, in order, for assertions.
    pub calls: Rc<RefCell<Vec<LocalBoxCall>>>,
    /// TS `request`: both the typed one and `request_value`.
    pub request: RefCell<LocalRequest>,
    pub request_raw: RefCell<LocalRequest>,
    pub exec: RefCell<LocalExec>,
    pub attach: RefCell<LocalAttach>,
    pub open_tcp: RefCell<LocalOpenTcp>,
    pub forward_to_host: RefCell<LocalForwardToHost>,
    pub open_channel: RefCell<LocalOpenChannel>,
    pub read_file: RefCell<LocalReadFile>,
    pub write_file: RefCell<LocalWriteFile>,
    pub read_tar: RefCell<LocalReadTar>,
    pub write_tar: RefCell<LocalWriteTar>,
    pub detached_procs: RefCell<LocalDetachedProcs>,
    state: Rc<LocalBoxState>,
}

/// A connection to this machine.
pub fn local_box_connection(options: LocalBoxConnectionOptions) -> Rc<LocalBoxConnection> {
    todo!()
}

impl LocalBoxConnection {
    /// `Object.create(connection)`: the same box (link state, `sys`, `calls`, events), whose methods can be replaced
    /// without touching this one's.
    pub fn derive(&self) -> Rc<LocalBoxConnection> {
        Rc::new(LocalBoxConnection {
            box_id: self.box_id.clone(),
            sys: self.sys.clone(),
            calls: self.calls.clone(),
            request: self.request.clone(),
            request_raw: self.request_raw.clone(),
            exec: self.exec.clone(),
            attach: self.attach.clone(),
            open_tcp: self.open_tcp.clone(),
            forward_to_host: self.forward_to_host.clone(),
            open_channel: self.open_channel.clone(),
            read_file: self.read_file.clone(),
            write_file: self.write_file.clone(),
            read_tar: self.read_tar.clone(),
            write_tar: self.write_tar.clone(),
            detached_procs: self.detached_procs.clone(),
            state: self.state.clone(),
        })
    }
    /// The link drops or comes back.
    pub fn set_connected(&self, connected: bool) {
        todo!()
    }
    /// An event from the box.
    pub fn emit_event(&self, name: &str, data: &Value) {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxConnection for LocalBoxConnection {
    fn box_id(&self) -> &str {
        &self.box_id
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.sys.borrow().clone()
    }
    fn paths(&self) -> BoxPathMap {
        self.state.options.paths.clone().unwrap_or(BoxPathMap::Identity)
    }
    fn connected(&self) -> bool {
        self.state.connected.get()
    }
    fn agent_version(&self) -> String {
        "test".into()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.state.options.capabilities.clone().unwrap_or_default()
    }
    fn ssh_host_key(&self) -> Option<String> {
        self.state.options.ssh_host_key.clone()
    }
    fn nics(&self) -> Option<Vec<BoxNic>> {
        self.state.nics.borrow().clone()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        let method = self.detached_procs.borrow().clone();
        method()
    }
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        let request = self.request.borrow().clone();
        request(method.to_owned(), params, options).await
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        let request = self.request_raw.borrow().clone();
        request(method.to_owned(), params, options).await
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        let method = self.exec.borrow().clone();
        method(options)
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        let method = self.attach.borrow().clone();
        method(proc_id.to_owned(), from_offset)
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        let method = self.open_tcp.borrow().clone();
        method(port, host.map(str::to_owned)).await
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        let method = self.forward_to_host.borrow().clone();
        method(box_port, options).await
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        let method = self.open_channel.borrow().clone();
        method(spec).await
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        let method = self.read_file.borrow().clone();
        method(path.to_owned(), options).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        let method = self.write_file.borrow().clone();
        method(path.to_owned(), data, options).await
    }
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
        let method = self.read_tar.borrow().clone();
        method(path.to_owned(), options).await
    }
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
        let method = self.write_tar.borrow().clone();
        method(path.to_owned(), tar, options).await
    }
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
        let emitter = self.state.events.borrow_mut().entry(name.to_owned()).or_default().clone();
        emitter.on(move |data| listener(data))
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.state.status.on(move |connected| listener(*connected))
    }
}
