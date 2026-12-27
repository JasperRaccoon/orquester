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
use orq_api_5::api_pkg::{BOX_WINDOWS_PATH_PREFIX, BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxNic, BoxPathMap, BoxSummary, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions, BoxRegistry,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions, ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{LocalBoxCall, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use rt::Result;
use rt::events::Subscription;
use rt::path::posix;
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
impl BoxDisk {
    /// Box path → local path.
    fn local(&self, box_path: &str) -> String {
        if !self.windows {
            return if box_path.starts_with('/') { posix::join(&[&self.disk, box_path]) } else { box_path.to_owned() };
        }
        // The prefix is ASCII, so is what matches it.
        if !box_path.to_lowercase().starts_with(&BOX_WINDOWS_PATH_PREFIX.to_lowercase()) {
            return box_path.to_owned();
        }
        let rest = box_path[BOX_WINDOWS_PATH_PREFIX.len()..].split(['\\', '/']).filter(|segment| !segment.is_empty());
        posix::join(&std::iter::once(self.disk.as_str()).chain(rest).collect::<Vec<_>>())
    }
    /// Local path → box path (a local path outside the disk stays as it is: outside every root).
    fn boxed(&self, local_path: &str) -> String {
        let Some(rest) = local_path.strip_prefix(&self.disk).filter(|rest| rest.is_empty() || rest.starts_with('/')) else {
            return local_path.to_owned();
        };
        let rest: Vec<&str> = rest.split('/').filter(|segment| !segment.is_empty()).collect();
        if self.windows { [&[BOX_WINDOWS_PATH_PREFIX], rest.as_slice()].concat().join("\\") } else { format!("/{}", rest.join("/")) }
    }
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
        self.disk.local(box_path)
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
    let BoxDiskOptions { disk, windows, env, box_id, arg_roots } = options;
    let paths = if windows { BoxPathMap::WindowsPrefix { prefix: BOX_WINDOWS_PATH_PREFIX.to_owned() } } else { BoxPathMap::Identity };
    let box_id = box_id.unwrap_or_else(|| "box-1".to_owned());
    let inner = local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id), paths: Some(paths), ..Default::default() });
    let disk = Rc::new(BoxDisk { disk, windows });
    let base = inner.derive();
    let execs: Rc<RefCell<Vec<BoxDiskExec>>> = Rc::default();
    let calls: Rc<RefCell<Vec<LocalBoxCall>>> = Rc::default();

    let (below, at, received, link) = (inner.request.borrow().clone(), disk.clone(), calls.clone(), inner.clone());
    base.request.replace(Rc::new(move |method, params, options| {
        if link.connected() {
            received.borrow_mut().push(LocalBoxCall { method: method.clone(), params: params.clone() });
        }
        let mut translated = params.clone();
        for key in ["path", "from", "to"] {
            if let Some(Value::String(path)) = translated.get_mut(key) {
                *path = at.local(path);
            }
        }
        let (answer, at) = (below(method.clone(), translated, options), at.clone());
        Box::pin(async move {
            let mut result = answer.await?;
            if method == "fs.realpath" {
                return Ok(result.as_str().map_or(Value::Null, |real| at.boxed(real).into()));
            }
            if method == "fs.stat"
                && let Some(stat) = result.as_object_mut()
            {
                stat.insert("path".to_owned(), params["path"].clone());
                // A Windows box reports no inode identity.
                if at.windows {
                    stat.insert("identity".to_owned(), Value::Null);
                }
            }
            Ok(result)
        })
    }));
    let (below, at) = (inner.read_file.borrow().clone(), disk.clone());
    base.read_file.replace(Rc::new(move |path, options| below(at.local(&path), options)));
    let (below, at) = (inner.write_file.borrow().clone(), disk.clone());
    base.write_file.replace(Rc::new(move |path, data, options| below(at.local(&path), data, options)));
    let (below, at) = (inner.read_tar.borrow().clone(), disk.clone());
    base.read_tar.replace(Rc::new(move |path, options| below(at.local(&path), options)));
    let (below, at) = (inner.write_tar.borrow().clone(), disk.clone());
    base.write_tar.replace(Rc::new(move |path, tar, options| below(at.local(&path), tar, options)));
    let arg_roots: Vec<String> = arg_roots.iter().map(|root| root.to_lowercase()).collect();
    let (below, at, started) = (inner.exec.borrow().clone(), disk.clone(), execs.clone());
    base.exec.replace(Rc::new(move |options| {
        // Box paths in argv (an archive to list) point into the disk, like cwd. Only paths under `arg_roots` count: an rg glob such as
        // "/src/keep.ts" is not a path.
        let is_arg_path = |arg: &str| arg_roots.iter().any(|root| arg.to_lowercase().starts_with(root));
        started.borrow_mut().push(BoxDiskExec { command: options.command.clone(), args: options.args.clone(), cwd: options.cwd.clone() });
        let args = options.args.iter().map(|arg| if is_arg_path(arg) { at.local(arg) } else { arg.clone() }).collect();
        let cwd = options.cwd.as_deref().map(|cwd| at.local(cwd));
        let env = match &env {
            Some(env) => Some(options.env.into_iter().flatten().chain(env.clone()).collect()),
            None => options.env,
        };
        below(BoxExecOptions { args, cwd, env, ..options })
    }));
    Rc::new(BoxDiskConnection { base, disk, execs, calls })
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
    let FakeBoxRegistryOptions { project_path, connection, box_id, state } = options;
    let box_id = box_id.or_else(|| connection.as_ref().map(|connection| connection.box_id().to_owned())).unwrap_or_else(|| "box-1".to_owned());
    let project = StoredBoxProject { workspace: "acme".into(), name: posix::basename(&project_path), path: project_path.clone(), ..Default::default() };
    let record = StoredBox {
        purpose: "project".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        region: "fsn1".into(),
        size: "cx22".into(),
        name: format!("orq-{box_id}"),
        created_at: "1970-01-01T00:00:00.000Z".into(),
        state: state.unwrap_or_else(|| "ready".to_owned()),
        project: Some(Some(project)),
        id: box_id,
        ..Default::default()
    };
    Rc::new(FakeBoxRegistry { record: RefCell::new(record), project_path, connection })
}
impl FakeBoxRegistry {
    fn inside(&self, path: &str) -> bool {
        path.strip_prefix(&self.project_path).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
    fn stored(&self) -> Rc<StoredBox> {
        Rc::new(self.record.borrow().clone())
    }
}
#[async_trait(?Send)]
impl BoxRegistry for FakeBoxRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        vec![self.stored()]
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        Some(self.stored()).filter(|record| record.id == box_id)
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        if !self.inside(path) {
            return ProjectLocation::Host;
        }
        let record = self.stored();
        ProjectLocation::Box { box_id: record.id.clone(), record, connection: self.connection.clone() }
    }
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        Ok(self.connection.clone().filter(|_| self.inside(path)))
    }
    fn on_change(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        Subscription::new(|| ())
    }
}
