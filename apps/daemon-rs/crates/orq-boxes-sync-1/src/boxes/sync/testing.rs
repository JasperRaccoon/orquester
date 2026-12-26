//! Port of apps/daemon/src/boxes/sync/testing.ts
//!
//! Test doubles for config and transcript sync.
//!
//! [`mapped_box_connection`] wraps `local_box_connection()` (whose "box" is this machine with identity paths) so the box's file system lives
//! under its own directory: a box path `P` (what the sync code computes with `host_to_box_path(paths, host_path)`) is the local file
//! `<box_root><box_to_host_path(paths, P)>`. Host and box trees then never collide on one machine, and a `windows-prefix` map checks that every
//! box path the code sends is the `C:\orq\…` form. `realpaths` simulates a box whose realpath differs from the logical path (macOS
//! `/private/var`).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelKind, BoxChannelSpec, BoxDetachedProcInfo, BoxForwardSpec, BoxNic, BoxPathMap, BoxSysInfo, BoxTarCompression};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxExecOptions, BoxFileData, BoxForwardOutcome, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxProcess,
    BoxRawRequestHandler, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{
    BoxSysInfoOverrides, LocalBoxCall, LocalBoxConnection, LocalExec, LocalReadFile, LocalReadTar, LocalRequest, LocalWriteFile, LocalWriteTar,
};
use rt::events::{Emitter, Subscription};
use rt::stream::{Duplex, Readable};
use rt::{Error, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// One bulk push (`write_tar`) into a [`MappedBoxConnection`].
#[derive(Clone, Debug, PartialEq)]
pub struct MappedBoxTar {
    /// The box dir it went to.
    pub path: String,
    pub compression: Option<BoxTarCompression>,
}

/// A box with its own file system. As on [`LocalBoxConnection`], a test replaces a method by its name and keeps the one before:
/// `let write = connection.write_file.replace(Rc::new(move |path, data, options| ..))`; the trait's methods run whatever is set. Paths these
/// take are box paths; the ones not here go to `inner` unmapped.
pub struct MappedBoxConnection {
    box_id: String,
    box_root: String,
    paths: BoxPathMap,
    /// Every request (method + params as sent, box paths), in order.
    pub calls: Rc<RefCell<Vec<LocalBoxCall>>>,
    /// Box paths of every file written, in order.
    pub writes: Rc<RefCell<Vec<String>>>,
    /// Every bulk push, in order.
    pub tars: Rc<RefCell<Vec<MappedBoxTar>>>,
    pub inner: Rc<LocalBoxConnection>,
    /// TS `request`: both the typed one and `request_value`.
    pub request: RefCell<LocalRequest>,
    pub exec: RefCell<LocalExec>,
    pub read_file: RefCell<LocalReadFile>,
    pub write_file: RefCell<LocalWriteFile>,
    pub read_tar: RefCell<LocalReadTar>,
    pub write_tar: RefCell<LocalWriteTar>,
}

/// Options of [`mapped_box_connection`].
#[derive(Clone, Default)]
pub struct MappedBoxConnectionOptions {
    pub box_id: String,
    /// Local directory holding the box's file system.
    pub box_root: String,
    /// Default [`BoxPathMap::Identity`].
    pub paths: Option<BoxPathMap>,
    pub sys: BoxSysInfoOverrides,
    /// Box path → the box path `fs.realpath` answers for it (and for paths below it).
    pub realpaths: IndexMap<String, String>,
}

/// A box over a directory of this machine.
pub fn mapped_box_connection(options: MappedBoxConnectionOptions) -> Rc<MappedBoxConnection> {
    todo!()
}

impl MappedBoxConnection {
    /// The link drops or comes back.
    pub fn set_connected(&self, connected: bool) {
        self.inner.set_connected(connected);
    }
    /// An event from the box.
    pub fn emit_event(&self, name: &str, data: &Value) {
        self.inner.emit_event(name, data);
    }
    /// The local file standing for a HOST path (an absolute one) in this box.
    pub fn local(&self, host_path: &str) -> String {
        todo!()
    }
}
#[async_trait(?Send)]
impl BoxConnection for MappedBoxConnection {
    fn box_id(&self) -> &str {
        &self.box_id
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.inner.sys()
    }
    fn paths(&self) -> BoxPathMap {
        self.paths.clone()
    }
    fn connected(&self) -> bool {
        self.inner.connected()
    }
    fn agent_version(&self) -> String {
        self.inner.agent_version()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        BoxConnection::detached_procs(&*self.inner)
    }
    async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        let request = self.request.borrow().clone();
        request(method.to_owned(), params, options).await
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        self.inner.request_raw(method, params, options).await
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        let method = self.exec.borrow().clone();
        method(options)
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        self.inner.attach(proc_id, from_offset)
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        self.inner.open_tcp(port, host).await
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        self.inner.forward_to_host(box_port, options).await
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        self.inner.open_channel(spec).await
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
        self.inner.on_event(name, listener)
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.inner.on_status(listener)
    }
}

/// A [`BoxHub`] over a set of connections: only `get` and `on_connection_change` answer.
pub struct FakeBoxHub {
    connections: RefCell<IndexMap<String, Rc<dyn BoxConnection>>>,
    changes: Emitter<(String, bool)>,
}

/// The hub of these connections, each under its own `box_id`.
pub fn fake_box_hub(connections: impl IntoIterator<Item = Rc<dyn BoxConnection>>) -> Rc<FakeBoxHub> {
    let connections = connections.into_iter().map(|connection| (connection.box_id().to_owned(), connection)).collect();
    Rc::new(FakeBoxHub { connections: RefCell::new(connections), changes: Emitter::new() })
}

fn not_faked<T>(method: &str) -> Result<T> {
    Err(Error::type_error(format!("hub.{method} is not a function")))
}

impl FakeBoxHub {
    /// Adds (or replaces) a connection and announces it as connected.
    pub fn add(&self, connection: Rc<dyn BoxConnection>) {
        let box_id = connection.box_id().to_owned();
        self.connections.borrow_mut().insert(box_id.clone(), connection);
        self.changes.emit(&(box_id, true));
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeBoxHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).cloned()
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        not_faked("waitConnected")
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        not_faked("issueBootstrapToken")
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        not_faked("revoke")
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        not_faked("setForwards")
    }
    fn handle_raw(&self, _method: &str, _handler: BoxRawRequestHandler) {}
    fn handle_channel(&self, _kind: BoxChannelKind, _handler: BoxChannelHandler) {}
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.changes.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}
