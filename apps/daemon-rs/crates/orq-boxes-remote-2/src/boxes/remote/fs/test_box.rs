//! Port of apps/daemon/src/boxes/remote/fs/test-box.ts
//!
//! Test doubles for the box file features: a "box" whose disk is a separate directory of this machine, and a `BoxRegistry` with one
//! project box.
//!
//! [`box_disk_connection`] wraps `local_box_connection()` (boxes/testing.rs) so that box path `/x` lives at `<disk>/x` here: a test
//! can leave the host stub of a box project empty and prove that every byte it reads or writes went through the box link. With
//! `windows` the box also uses the Windows mapping (`C:\orq\…`), so the host ⇄ box path translation is exercised end to end.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSummary, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions, BoxRegistry,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions, ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxCall, LocalBoxConnection};
use orq_config_3::config_pkg::StoredBox;
use rt::Result;
use rt::events::Subscription;
use rt::stream::{Duplex, Readable};
use serde_json::Value;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// Options of [`box_disk_connection`].
#[derive(Clone, Debug, Default)]
pub struct BoxDiskOptions {
    /// Real (realpath'd) directory holding the box's whole file system.
    pub disk: String,
    /// Use the Windows path mapping (`C:\orq\…`).
    pub windows: bool,
    /// Extra env for every process the box runs (e.g. a PATH without rg).
    pub env: Option<IndexMap<String, String>>,
    /// Default `box-1`.
    pub box_id: Option<String>,
    /// Box paths (prefixes) that argv entries may name; they are mapped into the disk like `cwd`.
    pub arg_roots: Vec<String>,
}

/// One process started on a [`BoxDiskConnection`], with the box's own paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxDiskExec {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
}

/// Where box paths live on this machine. What the replaced methods share.
struct BoxDisk {
    disk: String,
    windows: bool,
}

/// The connection of [`box_disk_connection`]: a [`LocalBoxConnection`] (which it derefs to: `sys`, `set_connected`, the replaceable
/// methods, …) over the disk. An `Rc` of it is an `Rc<dyn BoxConnection>`; pass that same `Rc` around, not the base's.
pub struct BoxDiskConnection {
    /// The base's `derive()`d copy, its methods replaced by the disk's.
    base: Rc<LocalBoxConnection>,
    disk: Rc<BoxDisk>,
    /// Every process started, in order (command + args).
    pub execs: Rc<RefCell<Vec<BoxDiskExec>>>,
    /// Requests as the box received them (box paths), not as the disk double replays them. Hides the base's `calls`.
    pub calls: Rc<RefCell<Vec<LocalBoxCall>>>,
}
impl BoxDiskConnection {
    /// The local path that holds box path `box_path`.
    pub fn local(&self, box_path: &str) -> String {
        todo!()
    }
}
impl Deref for BoxDiskConnection {
    type Target = LocalBoxConnection;
    fn deref(&self) -> &LocalBoxConnection {
        &self.base
    }
}

/// A local box whose file system is `options.disk` (see the module doc).
pub fn box_disk_connection(options: BoxDiskOptions) -> Rc<BoxDiskConnection> {
    todo!()
}

/// The base's, whose replaceable methods hold the disk's.
#[async_trait(?Send)]
impl BoxConnection for BoxDiskConnection {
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

/// Options of [`fake_box_registry`].
#[derive(Clone, Default)]
pub struct FakeBoxRegistryOptions {
    /// Host path of the project.
    pub project_path: String,
    pub connection: Option<Rc<dyn BoxConnection>>,
    /// Default: the connection's, else `box-1`.
    pub box_id: Option<String>,
    /// Default `ready`.
    pub state: Option<String>,
}

/// The registry of [`fake_box_registry`].
pub struct FakeBoxRegistry {
    /// The box's record; a test may change it in place.
    pub record: RefCell<StoredBox>,
    project_path: String,
    connection: Option<Rc<dyn BoxConnection>>,
}

/// A `BoxRegistry` with one project box at `project_path`, backed by `connection`.
pub fn fake_box_registry(options: FakeBoxRegistryOptions) -> Rc<FakeBoxRegistry> {
    todo!()
}
#[async_trait(?Send)]
impl BoxRegistry for FakeBoxRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        todo!()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        todo!()
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        todo!()
    }
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        todo!()
    }
    fn on_change(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        Subscription::new(|| ())
    }
}
