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
use orq_api_5::api_pkg::{
    BOX_NICS_EVENT, BoxAgentCapability, BoxAgentEnsurePathsParams, BoxArch, BoxChannelSpec, BoxDetachedProcInfo, BoxFsChange, BoxFsChangeEvent,
    BoxFsChangeType, BoxFsChmodParams, BoxFsDirEntry, BoxFsKind, BoxFsMkdirParams, BoxFsRenameParams, BoxFsRmParams, BoxFsStat, BoxFsStatParams,
    BoxFsSymlinkParams, BoxFsUnwatchParams, BoxFsWatchParams, BoxLibc, BoxNic, BoxOs, BoxPathMap, BoxPathParams, BoxStats, BoxSysInfo, BoxTarCompression,
    parse_box_nics,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, ReadStreamOptions, RmOptions, WatchOptions, WriteStreamOptions, create_read_stream, create_write_stream};
use rt::json::{from_value, to_value};
use rt::net::{ConnectOptions, ServerOptions, Socket, create_connection, create_server};
use rt::process::{ChildProcess, SIGTERM, Shell, Signal, SpawnOptions, Stdio, spawn};
use rt::stream::{Bytes, Duplex, PassThrough, Readable, Writable, pipeline};
use rt::{Deferred, Error, LocalBoxFuture, Result};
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
            origin: rt::Origin::new(),
        }
    }
}

/// This machine as `orq-agent` would report it (no tmux, no docker, no GPUs), with `overrides`.
pub fn local_sys_info(overrides: BoxSysInfoOverrides) -> BoxSysInfo {
    let os = match rt::os::platform() {
        "win32" => BoxOs::Win32,
        "darwin" => BoxOs::Darwin,
        _ => BoxOs::Linux,
    };
    overrides.apply(BoxSysInfo {
        os,
        arch: if rt::os::arch() == "arm64" { BoxArch::Arm64 } else { BoxArch::X64 },
        libc: (os == BoxOs::Linux).then_some(BoxLibc::Glibc),
        hostname: rt::os::hostname(),
        os_release: "test".into(),
        user: rt::os::user_info().map(|user| user.username).unwrap_or_default(),
        is_root: rt::process::getuid() == 0,
        can_elevate: false,
        home: rt::os::homedir(),
        shell: rt::env::get("SHELL").unwrap_or_else(|| "/bin/sh".into()),
        tmux: false,
        docker: false,
        cpus: rt::os::cpus().len() as i64,
        mem_bytes: rt::os::totalmem(),
        gpus: Vec::new(),
        agent_path: rt::process::exec_path(),
        data_dir: "/tmp".into(),
        container: false,
        kvm: None,
        origin: rt::Origin::new(),
    })
}

fn kind_of(is_file: bool, is_directory: bool, is_symbolic_link: bool) -> BoxFsKind {
    match () {
        () if is_symbolic_link => BoxFsKind::Symlink,
        () if is_directory => BoxFsKind::Dir,
        () if is_file => BoxFsKind::File,
        () => BoxFsKind::Other,
    }
}

struct LocalBoxProcess {
    child: ChildProcess,
    proc_id: Option<String>,
    events: BoxProcessEvents,
}
impl LocalBoxProcess {
    fn new(options: BoxExecOptions) -> Result<Rc<Self>> {
        let mut env = rt::env::all();
        env.extend(options.env.unwrap_or_default());
        for key in options.env_unset.unwrap_or_default() {
            env.shift_remove(&key);
        }
        let child = spawn(
            &options.command,
            &options.args,
            SpawnOptions {
                cwd: options.cwd,
                env: Some(env),
                shell: if options.shell == Some(true) { Shell::Default } else { Shell::No },
                stdio: Stdio::Pipe.into(),
                signal: options.signal,
                ..Default::default()
            },
        )?;
        let events = BoxProcessEvents::new();
        let to = events.clone();
        child.on_spawn(move || to.emit_spawn());
        let to = events.clone();
        child.on_error(move |error| to.emit_error(error));
        let to = events.clone();
        child.on_exit(move |code, signal| to.emit_exit(code, signal.map(Signal::name)));
        Ok(Rc::new(LocalBoxProcess { child, proc_id: options.detach.map(|detach| detach.proc_id), events }))
    }
}
impl BoxProcess for LocalBoxProcess {
    fn stdin(&self) -> Writable {
        self.child.stdin()
    }
    fn stdout(&self) -> Readable {
        self.child.stdout()
    }
    fn stderr(&self) -> Readable {
        self.child.stderr()
    }
    fn pid(&self) -> Option<i64> {
        self.child.pid
    }
    fn proc_id(&self) -> Option<&str> {
        self.proc_id.as_deref()
    }
    fn exit_code(&self) -> Option<i64> {
        self.child.exit_code()
    }
    fn signal_code(&self) -> Option<String> {
        self.child.signal_code().map(|signal| signal.name().to_owned())
    }
    fn killed(&self) -> bool {
        self.child.killed()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        if !self.child.is_running() {
            return false;
        }
        self.child.kill(signal.unwrap_or(SIGTERM))
    }
    fn resize(&self, _cols: i64, _rows: i64) {
        // No PTY in the local double.
    }
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// A process without a program: a test writes its output, sets its pid and exit code and emits its events. `kill` does nothing.
pub struct ScriptedProcess {
    pub pid: Cell<Option<i64>>,
    pub exit_code: Cell<Option<i64>>,
    pub stdin: PassThrough,
    pub stdout: PassThrough,
    pub stderr: PassThrough,
    pub events: BoxProcessEvents,
    proc_id: Option<String>,
}
impl ScriptedProcess {
    pub fn new(pid: Option<i64>, proc_id: Option<&str>) -> Rc<Self> {
        Rc::new(Self {
            pid: Cell::new(pid),
            exit_code: Cell::default(),
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            events: BoxProcessEvents::new(),
            proc_id: proc_id.map(str::to_owned),
        })
    }
}
impl BoxProcess for ScriptedProcess {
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
        self.pid.get()
    }
    fn proc_id(&self) -> Option<&str> {
        self.proc_id.as_deref()
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// Options of [`local_box_connection`].
#[derive(Clone, Default)]
pub struct LocalBoxConnectionOptions {
    /// Default `local-test-box`.
    pub box_id: Option<String>,
    pub sys: BoxSysInfoOverrides,
    /// Default [`BoxPathMap::Identity`].
    pub paths: Option<BoxPathMap>,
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

impl LocalBoxState {
    fn emit(&self, name: &str, data: &Value) {
        let listeners = self.events.borrow().get(name).cloned();
        if let Some(listeners) = listeners {
            listeners.emit(data);
        }
    }
    fn stop_watch(&self, watch_id: &str) {
        let watcher = self.watchers.borrow_mut().shift_remove(watch_id);
        if let Some(watcher) = watcher {
            watcher.close();
        }
    }
    fn require_connected(&self) -> Result<()> {
        if self.connected.get() { Ok(()) } else { Err(Error::new("Box is not connected").with_code("BOX_NOT_CONNECTED")) }
    }
    fn has(&self, capability: &BoxAgentCapability) -> bool {
        self.options.capabilities.as_ref().is_some_and(|capabilities| capabilities.contains(capability))
    }
    fn require(&self, capability: &BoxAgentCapability, method: &str) -> Result<Value> {
        if self.has(capability) { Ok(Value::Null) } else { Err(Error::new(format!("UNKNOWN_METHOD {method}")).with_code("UNKNOWN_METHOD")) }
    }

    /// The core methods.
    async fn handle(self: Rc<Self>, sys: Rc<BoxSysInfo>, method: String, params: Value) -> Result<Value> {
        match method.as_str() {
            "fs.stat" => {
                let BoxFsStatParams { path, follow_symlinks } = from_value(params)?;
                let stats = if follow_symlinks == Some(false) { rt::fs::lstat(&path).await } else { rt::fs::stat(&path).await };
                match stats {
                    Ok(s) => Ok(to_value(&BoxFsStat {
                        path,
                        kind: kind_of(s.is_file(), s.is_directory(), s.is_symbolic_link()),
                        size: s.size,
                        mtime_ms: s.mtime_ms(),
                        mode: s.mode,
                        identity: Some(format!("{}:{}", s.dev, s.ino)),
                    })),
                    Err(error) if error.code() == Some("ENOENT") => Ok(Value::Null),
                    Err(error) => Err(error),
                }
            }
            "fs.readdir" => {
                let BoxPathParams { path } = from_value(params)?;
                let mut out = Vec::new();
                for entry in rt::fs::readdir_types(&path).await? {
                    let stats = rt::fs::lstat(&format!("{path}/{}", entry.name)).await.ok();
                    out.push(BoxFsDirEntry {
                        kind: kind_of(entry.is_file(), entry.is_directory(), entry.is_symbolic_link()),
                        name: entry.name,
                        size: stats.map_or(0, |s| s.size),
                        mtime_ms: stats.map_or(0.0, |s| s.mtime_ms()),
                        closed: false,
                    });
                }
                Ok(to_value(&out))
            }
            "fs.realpath" => {
                let BoxPathParams { path } = from_value(params)?;
                Ok(rt::fs::realpath(&path).await?.into())
            }
            "fs.mkdir" => {
                let BoxFsMkdirParams { path, recursive, mode } = from_value(params)?;
                rt::fs::mkdir(&path, MkdirOptions::new().recursive(recursive.unwrap_or(false)).mode(mode.unwrap_or(0o777))).await?;
                Ok(Value::Null)
            }
            "fs.rename" => {
                let BoxFsRenameParams { from, to, no_replace } = from_value(params)?;
                if no_replace == Some(true) {
                    rt::fs::link(&from, &to).await?;
                    rt::fs::unlink(&from).await?;
                } else {
                    rt::fs::rename(&from, &to).await?;
                }
                Ok(Value::Null)
            }
            "fs.rm" => {
                let BoxFsRmParams { path, recursive, force } = from_value(params)?;
                rt::fs::rm(&path, RmOptions::new().recursive(recursive.unwrap_or(false)).force(force.unwrap_or(false))).await?;
                Ok(Value::Null)
            }
            "fs.chmod" => {
                let BoxFsChmodParams { path, mode } = from_value(params)?;
                rt::fs::chmod(&path, mode).await?;
                Ok(Value::Null)
            }
            "fs.symlink" => {
                let BoxFsSymlinkParams { target, path } = from_value(params)?;
                rt::fs::symlink(&target, &path).await?;
                Ok(Value::Null)
            }
            "fs.watch" => {
                if !self.options.watch {
                    return Ok(Value::Null);
                }
                let BoxFsWatchParams { watch_id, path, recursive, .. } = from_value(params)?;
                rt::fs::stat(&path).await?;
                self.stop_watch(&watch_id);
                let (this, id, root) = (Rc::downgrade(&self), watch_id.clone(), path.clone());
                let watcher = rt::fs::watch(&path, WatchOptions { recursive, ..Default::default() }, move |event| {
                    let Some(this) = this.upgrade() else { return };
                    let change = BoxFsChange { path: rt::path::join(&[root.as_str(), event.filename.as_str()]), r#type: BoxFsChangeType::Update };
                    this.emit("fs.change", &to_value(&BoxFsChangeEvent { watch_id: id.clone(), changes: vec![change] }));
                })?;
                let (this, id) = (Rc::downgrade(&self), watch_id.clone());
                watcher.on_error(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.stop_watch(&id);
                    }
                });
                self.watchers.borrow_mut().insert(watch_id, watcher);
                Ok(Value::Null)
            }
            "fs.unwatch" => {
                let BoxFsUnwatchParams { watch_id } = from_value(params)?;
                self.stop_watch(&watch_id);
                Ok(Value::Null)
            }
            "sys.info" => Ok(to_value(&*sys)),
            "sys.ports" | "proc.list" => Ok(Value::Array(Vec::new())),
            "sys.stats" => Ok(to_value(&BoxStats {
                cpu_percent: 0.0,
                mem_used_bytes: 0,
                mem_total_bytes: rt::os::totalmem(),
                disk_used_bytes: 0,
                disk_total_bytes: 0,
                uptime_seconds: 0.0,
            })),
            "agent.ensurePaths" => {
                let BoxAgentEnsurePathsParams { paths } = from_value(params)?;
                for path in paths {
                    rt::fs::mkdir(&path, MkdirOptions::RECURSIVE).await?;
                }
                Ok(Value::Null)
            }
            "proc.signal" | "proc.release" | "forward.listen" | "forward.unlisten" | "agent.update" | "agent.shutdown" => Ok(Value::Null),
            "ssh.keys" => self.require(&BoxAgentCapability::SshServer, &method),
            // Sends nothing: the call is recorded in `calls`.
            "net.wake" => self.require(&BoxAgentCapability::WakeSender, &method),
            _ => Err(Error::new(format!("UNKNOWN_METHOD {method}"))),
        }
    }

    async fn open_channel(self: Rc<Self>, spec: BoxChannelSpec) -> Result<Duplex> {
        self.require_connected()?;
        let ssh_port = self.options.ssh_server_port.filter(|_| self.has(&BoxAgentCapability::SshServer));
        let target: ConnectOptions = match &spec {
            BoxChannelSpec::Ssh => match ssh_port {
                Some(port) => (port, "127.0.0.1").into(),
                None => return Err(Error::new("UNKNOWN_CHANNEL ssh").with_code("UNKNOWN_CHANNEL")),
            },
            BoxChannelSpec::Unix { path } => path.into(),
            BoxChannelSpec::Tcp { host, port } => (*port, host.as_deref().unwrap_or("127.0.0.1")).into(),
            _ => {
                let kind = spec.kind_str().unwrap_or("undefined");
                return Err(Error::new(format!("openChannel({kind}) is not supported by the local box double")));
            }
        };
        let stream = connect(target).await?;
        if self.options.drop_channels_on_disconnect {
            self.channels.borrow_mut().push(stream.clone());
            let (this, weak) = (Rc::downgrade(&self), stream.downgrade());
            stream.once_close(move || {
                if let (Some(this), Some(stream)) = (this.upgrade(), weak.upgrade()) {
                    this.channels.borrow_mut().retain(|open| !open.ptr_eq(&stream));
                }
            });
        }
        Ok(stream)
    }
}

/// A local socket, once connected. Its first `error` is taken, as by the `once` listener TS leaves on it.
async fn connect(target: impl Into<ConnectOptions>) -> Result<Duplex> {
    let socket = rt::net::connected(target).await?;
    socket.once_error(|_| {});
    Ok(socket.into())
}

/// What `forward_to_host` listens with.
struct LocalHostForward {
    server: rt::net::Server,
    host_port: u16,
    box_port: u16,
    sockets: Rc<RefCell<Vec<Socket>>>,
}
#[async_trait(?Send)]
impl BoxHostForward for LocalHostForward {
    fn host_port(&self) -> u16 {
        self.host_port
    }
    fn box_port(&self) -> u16 {
        self.box_port
    }
    /// Open connections (a client's idle keep-alive ones too) go at once, as the hub's forward does it.
    async fn close(&self) -> Result<()> {
        let sockets = self.sockets.borrow().clone();
        for socket in sockets {
            socket.destroy();
        }
        let _ = self.server.close().await;
        Ok(())
    }
}

async fn forward_to_host(box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
    let sockets: Rc<RefCell<Vec<Socket>>> = Rc::default();
    let open = sockets.clone();
    let server = create_server(ServerOptions::default(), move |client| {
        open.borrow_mut().push(client.clone());
        let (all, weak) = (open.clone(), client.downgrade());
        client.once_close(move || {
            if let Some(client) = weak.upgrade() {
                all.borrow_mut().retain(|socket| !socket.ptr_eq(&client));
            }
        });
        let upstream = create_connection((box_port, "127.0.0.1"));
        client.pipe(&upstream).pipe(client);
        let peer = client.clone();
        upstream.on_error(move |_| peer.destroy());
        let peer = upstream.clone();
        client.on_error(move |_| peer.destroy());
        client.once_close(move || upstream.destroy());
    });
    // A taken host port (EADDRINUSE) rejects, as the hub's forward does.
    server.listen((options.host_port.unwrap_or(0), "127.0.0.1")).await?;
    Ok(Rc::new(LocalHostForward { host_port: server.port(), box_port, server, sockets }))
}

async fn write_file(path: String, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
    if options.mkdirs == Some(true) {
        rt::fs::mkdir(&rt::path::dirname(&path), MkdirOptions::RECURSIVE).await?;
    }
    let tmp = format!("{path}.orq-tmp-{}-{}", rt::process::pid(), rt::time::now_ms());
    let source = match data {
        BoxFileData::Stream(stream) => stream,
        BoxFileData::Bytes(bytes) => Readable::from_chunks([bytes]),
        BoxFileData::Text(text) => Readable::from_chunks([Bytes::from(text)]),
    };
    pipeline(&[&source, &create_write_stream(&tmp, WriteStreamOptions { mode: options.mode, ..Default::default() })]).await?;
    rt::fs::rename(&tmp, &path).await
}

fn read_tar(path: &str) -> Result<Readable> {
    let name = path.rsplit('/').next().unwrap_or(".");
    let args = ["-cf", "-", "-C", &rt::path::dirname(path), name];
    let child = spawn("tar", &args, SpawnOptions { stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into(), ..Default::default() })?;
    let out = PassThrough::new();
    child.stdout().pipe(&out);
    Ok(out.into())
}

async fn write_tar(path: String, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
    rt::fs::mkdir(&path, MkdirOptions::RECURSIVE).await?;
    // As `orq-agent` does: `tar -xf -` as the box user (umask applies), the stream inflated first.
    let flags = if options.compression == Some(BoxTarCompression::Gzip) { "-xzf" } else { "-xf" };
    let child = spawn("tar", &[flags, "-", "-C", &path], SpawnOptions { stdio: [Stdio::Pipe, Stdio::Ignore, Stdio::Ignore].into(), ..Default::default() })?;
    // Listened for before the pipeline: a tar that exits as soon as its input ends is not missed.
    let exited: Deferred<Result<()>> = Deferred::new();
    let failed = exited.clone();
    child.once_error(move |error| {
        failed.reject(error.clone());
    });
    let ended = exited.clone();
    child.once_exit(move |code, _| {
        ended.resolve(match code {
            Some(0) => Ok(()),
            code => Err(Error::new(format!("tar exited {}", code.map_or_else(|| "null".to_owned(), |code| code.to_string())))),
        });
    });
    // tar can finish at the archive's EOF blocks before the producer ends its stream. As orq-agent does, trust its exit
    // status for a closed stdin, while still consuming the source and propagating producer failures.
    let input = PassThrough::new();
    let stdin = child.stdin();
    stdin.on_error(|_| {});
    let draining = input.clone();
    stdin.once_close(move || draining.resume());
    input.pipe(&stdin);
    if let Err(error) = rt::promise::all([pipeline(&[&tar, &input]), exited.promise()]).await {
        input.destroy();
        tar.destroy();
        child.kill(SIGTERM);
        let _ = exited.promise().await;
        return Err(error);
    }
    Ok(())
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
    let sys = Rc::new(RefCell::new(Rc::new(local_sys_info(options.sys.clone()))));
    let calls: Rc<RefCell<Vec<LocalBoxCall>>> = Rc::default();
    let state = Rc::new(LocalBoxState {
        connected: Cell::new(true),
        nics: RefCell::new(options.nics.clone()),
        events: RefCell::default(),
        status: Emitter::new(),
        watchers: RefCell::default(),
        channels: RefCell::default(),
        options,
    });
    let record = |calls: &Rc<RefCell<Vec<LocalBoxCall>>>, state: &Rc<LocalBoxState>| {
        let (calls, state) = (calls.clone(), state.clone());
        move |method: &str, params: &Value| {
            state.require_connected()?;
            calls.borrow_mut().push(LocalBoxCall { method: method.to_owned(), params: params.clone() });
            Ok(())
        }
    };
    let (recorded, core, facts) = (record(&calls, &state), state.clone(), sys.clone());
    let request: LocalRequest = Rc::new(move |method, params, _| {
        let allowed: Result<()> = recorded(&method, &params);
        let handling = core.clone().handle(facts.borrow().clone(), method, params);
        Box::pin(async move {
            allowed?;
            handling.await
        })
    });
    let recorded = record(&calls, &state);
    let request_raw: LocalRequest = Rc::new(move |method, params, _| {
        let allowed: Result<()> = recorded(&method, &params);
        Box::pin(async move {
            allowed?;
            Err(Error::new(format!("UNKNOWN_METHOD {method}")))
        })
    });
    let link = state.clone();
    let exec: LocalExec = Rc::new(move |options| {
        link.require_connected()?;
        Ok(LocalBoxProcess::new(options)?)
    });
    let link = state.clone();
    let open_tcp: LocalOpenTcp = Rc::new(move |port, host| {
        let allowed = link.require_connected();
        Box::pin(async move {
            allowed?;
            connect((port, host.as_deref().unwrap_or("127.0.0.1"))).await
        })
    });
    let link = state.clone();
    let open_channel: LocalOpenChannel = Rc::new(move |spec| Box::pin(link.clone().open_channel(spec)));
    let link = state.clone();
    let read_file: LocalReadFile = Rc::new(move |path, options| {
        let allowed = link.require_connected();
        Box::pin(async move {
            allowed?;
            let start = options.offset.unwrap_or(0);
            let end = options.length.map(|length| start + length - 1);
            Ok(create_read_stream(&path, ReadStreamOptions { start: Some(start), end, ..Default::default() }).into())
        })
    });
    let link = state.clone();
    let write_file: LocalWriteFile = Rc::new(move |path, data, options| {
        let allowed = link.require_connected();
        Box::pin(async move {
            allowed?;
            write_file(path, data, options).await
        })
    });
    let link = state.clone();
    let read_tar: LocalReadTar = Rc::new(move |path, _| {
        let allowed = link.require_connected();
        Box::pin(async move {
            allowed?;
            read_tar(&path)
        })
    });
    let link = state.clone();
    let write_tar: LocalWriteTar = Rc::new(move |path, tar, options| {
        let allowed = link.require_connected();
        Box::pin(async move {
            allowed?;
            write_tar(path, tar, options).await
        })
    });
    Rc::new(LocalBoxConnection {
        box_id: state.options.box_id.clone().unwrap_or_else(|| "local-test-box".into()),
        sys,
        calls,
        request: RefCell::new(request),
        request_raw: RefCell::new(request_raw),
        exec: RefCell::new(exec),
        attach: RefCell::new(Rc::new(|_, _| Err(Error::new("attach is not supported by the local box double")))),
        open_tcp: RefCell::new(open_tcp),
        forward_to_host: RefCell::new(Rc::new(|box_port, options| Box::pin(forward_to_host(box_port, options)))),
        open_channel: RefCell::new(open_channel),
        read_file: RefCell::new(read_file),
        write_file: RefCell::new(write_file),
        read_tar: RefCell::new(read_tar),
        write_tar: RefCell::new(write_tar),
        detached_procs: RefCell::new(Rc::new(Vec::new)),
        state,
    })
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
        if self.state.connected.replace(connected) == connected {
            return;
        }
        if !connected {
            let watch_ids: Vec<_> = self.state.watchers.borrow().keys().cloned().collect();
            for watch_id in watch_ids {
                self.state.stop_watch(&watch_id);
            }
            let channels = self.state.channels.borrow().clone();
            for stream in channels {
                stream.destroy();
            }
        }
        self.state.status.emit(&connected);
    }
    /// An event from the box.
    pub fn emit_event(&self, name: &str, data: &Value) {
        if name == BOX_NICS_EVENT
            && let Some(nics) = data.get("nics").and_then(parse_box_nics)
        {
            self.state.nics.replace(Some(nics));
        }
        self.state.emit(name, data);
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

/// TS's `Object.assign(Object.create(base), { … })`: a [`BoxConnection`] that is `self.base` but for the three methods given, or all of it.
/// The types its signatures name are the caller's imports.
#[macro_export]
macro_rules! box_connection_over_base {
    ($name:ty) => {
        $crate::box_connection_over_base!($name {
            async fn request_value(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
                BoxConnection::request_value(&*self.base, method, params, options).await
            }
            async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
                BoxConnection::read_file(&*self.base, path, options).await
            }
            async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
                BoxConnection::write_file(&*self.base, path, data, options).await
            }
        });
    };
    ($name:ty { $($methods:tt)* }) => {
        #[async_trait(?Send)]
        impl BoxConnection for $name {
            fn box_id(&self) -> &str {
                BoxConnection::box_id(&*self.base)
            }
            fn sys(&self) -> Rc<BoxSysInfo> {
                BoxConnection::sys(&*self.base)
            }
            fn paths(&self) -> BoxPathMap {
                BoxConnection::paths(&*self.base)
            }
            fn connected(&self) -> bool {
                BoxConnection::connected(&*self.base)
            }
            fn agent_version(&self) -> String {
                BoxConnection::agent_version(&*self.base)
            }
            fn capabilities(&self) -> Vec<BoxAgentCapability> {
                BoxConnection::capabilities(&*self.base)
            }
            fn ssh_host_key(&self) -> Option<String> {
                BoxConnection::ssh_host_key(&*self.base)
            }
            fn nics(&self) -> Option<Vec<BoxNic>> {
                BoxConnection::nics(&*self.base)
            }
            fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
                BoxConnection::detached_procs(&*self.base)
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
            async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
                BoxConnection::read_tar(&*self.base, path, options).await
            }
            async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
                BoxConnection::write_tar(&*self.base, path, tar, options).await
            }
            fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
                BoxConnection::on_event(&*self.base, name, listener)
            }
            fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
                BoxConnection::on_status(&*self.base, listener)
            }
            $($methods)*
        }
    };
}

#[cfg(test)]
#[path = "testing_test.rs"]
mod testing_test;
