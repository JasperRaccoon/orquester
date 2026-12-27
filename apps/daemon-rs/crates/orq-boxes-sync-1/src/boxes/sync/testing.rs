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
use orq_api_5::api_pkg::{
    BoxChannelKind, BoxChannelSpec, BoxDetachedProcInfo, BoxForwardSpec, BoxPathMap, BoxSysInfo, BoxTarCompression, box_to_host_path,
    host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxExecOptions, BoxFileData, BoxForwardOutcome, BoxForwardToHostOptions, BoxHostForward, BoxHub, BoxProcess,
    BoxRawRequestHandler, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::testing::{
    BoxSysInfoOverrides, LocalBoxCall, LocalBoxConnection, LocalBoxConnectionOptions, LocalExec, LocalReadFile, LocalReadTar, LocalRequest,
    LocalWriteFile, LocalWriteTar, local_box_connection,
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
    mapping: Rc<Mapping>,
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

/// How the box's paths stand for local ones.
struct Mapping {
    paths: BoxPathMap,
    box_root: String,
    realpaths: IndexMap<String, String>,
}
impl Mapping {
    fn to_local(&self, box_path: &str) -> Result<String> {
        let Some(host) = box_to_host_path(&self.paths, box_path) else {
            return Err(Error::new(format!("not a box path of this map: {box_path}")));
        };
        Ok(format!("{}{}", self.box_root, if host == "/" { "" } else { &host }))
    }
    fn from_local(&self, local: &str) -> Result<String> {
        match local.strip_prefix(&self.box_root) {
            None => Ok(local.to_owned()),
            Some("") => host_to_box_path(&self.paths, "/"),
            Some(host) => host_to_box_path(&self.paths, host),
        }
    }
    fn is_box_path(&self, value: &str) -> bool {
        box_to_host_path(&self.paths, value).is_some() && (self.paths != BoxPathMap::Identity || value.starts_with('/'))
    }
    fn map_params(&self, method: &str, mut params: Value) -> Result<Value> {
        let Some(out) = params.as_object_mut() else { return Ok(params) };
        for key in ["path", "from", "to"] {
            if let Some(Value::String(path)) = out.get_mut(key) {
                *path = self.to_local(path)?;
            }
        }
        if let Some(Value::Array(paths)) = out.get_mut("paths") {
            for path in paths {
                *path = self.to_local(path.as_str().unwrap_or_default())?.into();
            }
        }
        // A link the sync makes in the box names a box path: it points inside this box too.
        if method == "fs.symlink"
            && let Some(Value::String(target)) = out.get_mut("target")
            && self.is_box_path(target)
        {
            *target = self.to_local(target)?;
        }
        Ok(params)
    }
    fn realpath_override(&self, box_path: &str) -> Option<String> {
        self.realpaths.iter().find_map(|(from, to)| {
            let below = box_path.strip_prefix(from.as_str())?;
            (below.is_empty() || below.starts_with('/')).then(|| format!("{to}{below}"))
        })
    }
}

/// A box over a directory of this machine.
pub fn mapped_box_connection(options: MappedBoxConnectionOptions) -> Rc<MappedBoxConnection> {
    let paths = options.paths.unwrap_or(BoxPathMap::Identity);
    let inner = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some(options.box_id.clone()),
        sys: options.sys,
        paths: Some(paths.clone()),
        ..Default::default()
    });
    let mapping = Rc::new(Mapping { paths, box_root: options.box_root, realpaths: options.realpaths });
    let calls: Rc<RefCell<Vec<LocalBoxCall>>> = Rc::default();
    let writes: Rc<RefCell<Vec<String>>> = Rc::default();
    let tars: Rc<RefCell<Vec<MappedBoxTar>>> = Rc::default();

    let (map, to, made) = (mapping.clone(), inner.clone(), calls.clone());
    let request: LocalRequest = Rc::new(move |method, params, options| {
        made.borrow_mut().push(LocalBoxCall { method: method.clone(), params: params.clone() });
        let (map, to) = (map.clone(), to.clone());
        Box::pin(async move {
            let path = params.get("path").and_then(Value::as_str).unwrap_or_default().to_owned();
            if method == "fs.realpath"
                && let Some(over) = map.realpath_override(&path)
            {
                return Ok(over.into());
            }
            let result = to.request_value(&method, map.map_params(&method, params)?, options).await?;
            match (method.as_str(), result) {
                ("fs.realpath", Value::String(local)) => Ok(map.from_local(&local)?.into()),
                ("fs.stat", Value::Object(mut stat)) => {
                    stat.insert("path".to_owned(), path.into());
                    Ok(stat.into())
                }
                (_, result) => Ok(result),
            }
        })
    });
    let (map, to) = (mapping.clone(), inner.clone());
    let exec: LocalExec = Rc::new(move |options| {
        let cwd = options.cwd.as_deref().map(|cwd| map.to_local(cwd)).transpose()?;
        let args = options.args.iter().map(|arg| if map.is_box_path(arg) { map.to_local(arg) } else { Ok(arg.clone()) });
        let args = args.collect::<Result<Vec<_>>>()?;
        to.exec(BoxExecOptions { cwd, args, ..options })
    });
    let (map, to) = (mapping.clone(), inner.clone());
    let read_file: LocalReadFile = Rc::new(move |path, options| {
        let (map, to) = (map.clone(), to.clone());
        Box::pin(async move { to.read_file(&map.to_local(&path)?, options).await })
    });
    let (map, to, made) = (mapping.clone(), inner.clone(), writes.clone());
    let write_file: LocalWriteFile = Rc::new(move |path, data, options| {
        made.borrow_mut().push(path.clone());
        let (map, to) = (map.clone(), to.clone());
        Box::pin(async move { to.write_file(&map.to_local(&path)?, data, options).await })
    });
    let (map, to) = (mapping.clone(), inner.clone());
    let read_tar: LocalReadTar = Rc::new(move |path, options| {
        let (map, to) = (map.clone(), to.clone());
        Box::pin(async move { to.read_tar(&map.to_local(&path)?, options).await })
    });
    let (map, to, made) = (mapping.clone(), inner.clone(), tars.clone());
    let write_tar: LocalWriteTar = Rc::new(move |path, tar, options| {
        made.borrow_mut().push(MappedBoxTar { path: path.clone(), compression: options.compression });
        let (map, to) = (map.clone(), to.clone());
        Box::pin(async move { to.write_tar(&map.to_local(&path)?, tar, options).await })
    });
    Rc::new(MappedBoxConnection {
        box_id: options.box_id,
        mapping,
        calls,
        writes,
        tars,
        inner,
        request: RefCell::new(request),
        exec: RefCell::new(exec),
        read_file: RefCell::new(read_file),
        write_file: RefCell::new(write_file),
        read_tar: RefCell::new(read_tar),
        write_tar: RefCell::new(write_tar),
    })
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
        let local = host_to_box_path(&self.mapping.paths, host_path).and_then(|box_path| self.mapping.to_local(&box_path));
        local.unwrap_or_else(|error| panic!("{error}"))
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
        self.mapping.paths.clone()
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
