//! Port of apps/daemon/src/desktops/desktop-host.ts
//!
//! Where a desktop runs (boxes: Linux VM desktops). The manager does every operation on a desktop's machine (its tmux
//! service session, the files of its directory, the watches on them, signals to its process groups) through a [`DesktopHost`]:
//! [`LocalDesktopHost`] is this machine (the behaviour desktops always had), a box's host (boxes/remote/desktop) is the same operations over
//! the box link.
use super::audio::DesktopAudioSpawn;
use super::host_env::{
    AppEnvOptions, DESKTOP_APP_SCRIPT, DESKTOP_HOST_SCRIPT, DesktopLayout, FallbackSocketHost, build_app_env, fallback_socket_dir,
};
use super::host_status::has_render_node;
use super::manager::DesktopTmux;
use super::voxl::{ReadVoxlStatus, VOXL_SCRIPT};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopHostStatus, DesktopVoxlStatus};
use orq_config_3::config_pkg::desktop_runtime_dir;
use orq_desktops_x11_1::desktops::windows::DesktopWindowTrackerOptions;
use orq_html_preview_1::plugins::session_env::session_node_options;
use orq_root_5::tmux::{session_env_base, session_path};
use rt::abort::AbortSignal;
use rt::env::Env;
use rt::events::Subscription;
use rt::fs::{self, FsWatcher, MkdirOptions, RmOptions, WatchOptions, WriteFileOptions};
use rt::process::{self, Signal};
use rt::stream::Duplex;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A directory watch; `close()` ends it (dropping it does not).
pub trait DesktopWatch {
    fn close(&self);
}

/// [`DesktopHost::watch`]'s `on_change`: the changed entry, or `None` when anything may have changed (check everything again).
pub type DesktopWatchChange = Rc<dyn Fn(Option<&str>)>;
/// [`DesktopHost::watch`]'s `on_error`.
pub type DesktopWatchError = Rc<dyn Fn(&Error)>;

/// What marks a process group's leader as a desktop's own (see [`DesktopHost::signal_group`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopGroupOwner {
    /// Its environment holds this (`XAUTHORITY=…`).
    Environ(String),
    /// Its arguments hold this (the desktop dir).
    Argument(String),
}

/// The shipped scripts, as paths on the desktop's machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopScripts {
    pub host: String,
    pub app: String,
    /// voxl-run.sh.
    pub voxl: String,
}

/// Options of [`DesktopHost::rm`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopRmOptions {
    pub recursive: bool,
}

/// Options of [`DesktopHost::voxl`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopVoxlOptions {
    /// Only an existing copy is checked (status reads never copy).
    pub probe_only: bool,
}

/// Options of [`DesktopHost::app_env`] (`AppEnvOptions` without the machine's own `base` and `render_node`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopAppEnvOptions {
    pub layout: DesktopLayout,
    pub display: i64,
    pub render_threads: i64,
    /// The user's variables, applied last.
    pub user: Env,
}

/// [`DesktopHost::connect_unix`]: opens a stream to the Unix socket at a path there.
pub type ConnectUnix = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Duplex>>>;

/// The machine a desktop runs on.
#[async_trait(?Send)]
pub trait DesktopHost {
    /// The box this is, `None` for this machine.
    fn box_id(&self) -> Option<&str>;
    /// The machine can be reached now (a box link can drop; this machine always can).
    fn connected(&self) -> bool;
    fn tmux(&self) -> Rc<dyn DesktopTmux>;
    /// Cores on that machine (the render-thread clamp).
    fn parallelism(&self) -> i64;
    /// A new desktop's directory there.
    fn desktop_dir(&self, desktop_id: &str) -> String;
    /// The short socket dir for a desktop whose dir is too long for sun_path (that machine's tmp dir and uid), else `None`.
    async fn socket_fallback(&self, dir: &str, desktop_id: &str) -> Result<Option<String>>;
    /// desktop-host.sh, app-run.sh and voxl-run.sh there.
    async fn scripts(&self) -> Result<DesktopScripts>;
    /// Create each directory (with parents) 0700, refusing one that is not a directory owned by the desktop's user: a symlink, or one someone
    /// else made in the shared tmp dir.
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()>;
    /// The file's text, or `None` when there is none.
    async fn read_text(&self, path: &str) -> Result<Option<String>>;
    /// The last `bytes` of a file as UTF-8 ("" when it does not exist).
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String>;
    /// Create (with `mode`) or overwrite a file.
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()>;
    /// Remove a file (or a tree with `recursive`); a missing one is fine.
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()>;
    async fn exists(&self, path: &str) -> Result<bool>;
    /// Names in a directory (empty when it does not exist).
    async fn readdir(&self, path: &str) -> Result<Vec<String>>;
    /// Watch a directory's own entries. Fails when the directory cannot be watched.
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>>;
    /// Signal a whole process group; a gone group (or a nonsense pgid) is ignored. `owner` (boxes): signal only while the group's leader is
    /// still the desktop's process, so a pid reused while the VM was out of sight (a reboot) is never hit. This machine's groups are followed
    /// without a gap, and are signalled as they always were.
    async fn signal_group(&self, pgid: i64, signal: Signal, owner: Option<DesktopGroupOwner>) -> Result<()>;
    /// Whether the process `pid` carries `XAUTHORITY=<xauthority>` (a desktop app's leader, not a recycled pid).
    async fn leader_belongs_to(&self, pid: i64, xauthority: &str) -> Result<bool>;
    /// An app's whole environment there: that machine's base, the desktop wiring, the user's variables.
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env>;
    /// The window tracker's options for a display there.
    fn tracker_options(&self, options: DesktopWindowTrackerOptions) -> DesktopWindowTrackerOptions;
    /// A stream to a Unix socket there (the desktop's RFB socket). `None`: this machine (connect to the path).
    fn connect_unix(&self) -> Option<ConnectUnix> {
        None
    }
    /// Starts the audio encoder there. `None`: this machine's ffmpeg (the audio hub's own).
    fn audio_spawn(&self) -> Option<DesktopAudioSpawn> {
        None
    }
    // voxl
    /// The voxl binary there and whether it runs (`--version`). A box gets the host's binary copied in first (content-hashed, once).
    async fn voxl(&self, options: DesktopVoxlOptions) -> Result<DesktopVoxlStatus>;
    /// A 127.0.0.1 port there for voxl to listen on (a taken one fails voxl's bind; the start retries).
    async fn allocate_port(&self) -> Result<u16>;
    /// A TCP stream to 127.0.0.1:`port` there (connected).
    async fn connect_tcp(&self, port: u16) -> Result<Duplex>;
}

#[derive(Clone)]
pub struct LocalDesktopHostOptions {
    /// `<appdir>`: the config path helpers take it.
    pub base_dir: String,
    pub tmux: Rc<dyn DesktopTmux>,
    /// The env apps start from (default: the session base env with the session PATH).
    pub base_env: Option<Rc<dyn Fn() -> Env>>,
    /// Whether a `/dev/dri/renderD*` node exists (default: probed).
    pub render_node: Option<Rc<dyn Fn() -> bool>>,
    /// Where the short socket fallback dirs go (default `os::tmpdir()`).
    pub tmp_dir: Option<String>,
    /// This host's voxl (default: none).
    pub voxl: Option<ReadVoxlStatus>,
}
impl LocalDesktopHostOptions {
    /// Every optional one left to its default.
    pub fn new(base_dir: impl Into<String>, tmux: Rc<dyn DesktopTmux>) -> Self {
        Self { base_dir: base_dir.into(), tmux, base_env: None, render_node: None, tmp_dir: None, voxl: None }
    }
}

fn no_voxl() -> DesktopVoxlStatus {
    DesktopVoxlStatus { available: false, version: None, path: None, reason: Some("voxl is not configured on this daemon.".into()) }
}

/// This machine: its files, the daemon's tmux, `process::kill`.
pub struct LocalDesktopHost {
    options: LocalDesktopHostOptions,
    parallelism: i64,
}
impl LocalDesktopHost {
    pub fn new(options: LocalDesktopHostOptions) -> Rc<Self> {
        Rc::new(Self { options, parallelism: rt::os::available_parallelism() as i64 })
    }
}
#[async_trait(?Send)]
impl DesktopHost for LocalDesktopHost {
    fn box_id(&self) -> Option<&str> {
        None
    }
    fn connected(&self) -> bool {
        true
    }
    fn tmux(&self) -> Rc<dyn DesktopTmux> {
        self.options.tmux.clone()
    }
    fn parallelism(&self) -> i64 {
        self.parallelism
    }
    fn desktop_dir(&self, desktop_id: &str) -> String {
        desktop_runtime_dir(&self.options.base_dir, desktop_id)
    }
    async fn socket_fallback(&self, dir: &str, desktop_id: &str) -> Result<Option<String>> {
        let host = FallbackSocketHost { tmp_dir: self.options.tmp_dir.clone().unwrap_or_else(rt::os::tmpdir), uid: process::getuid() };
        Ok(fallback_socket_dir(dir, desktop_id, &host))
    }
    async fn scripts(&self) -> Result<DesktopScripts> {
        Ok(DesktopScripts { host: DESKTOP_HOST_SCRIPT.clone(), app: DESKTOP_APP_SCRIPT.clone(), voxl: VOXL_SCRIPT.clone() })
    }
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()> {
        for dir in dirs {
            fs::mkdir(dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
            // The socket fallback lives in the shared tmp dir under a recorded name: refuse one someone else created (or a symlink) rather than
            // put our sockets in it.
            let info = fs::lstat(dir).await?;
            if !info.is_directory() || info.uid != process::getuid() {
                return Err(Error::new(format!("{dir} is not a directory owned by the daemon's user")));
            }
            fs::chmod(dir, 0o700).await?;
        }
        Ok(())
    }
    async fn read_text(&self, path: &str) -> Result<Option<String>> {
        Ok(fs::read_file_to_string(path).await.ok())
    }
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String> {
        let Ok(handle) = fs::open(path, "r").await else { return Ok(String::new()) };
        let tail = async {
            let size = handle.stat().await?.size;
            let length = size.min(bytes);
            let mut buffer = vec![0; usize::try_from(length).unwrap_or(0)];
            handle.read(&mut buffer, Some(size - length)).await?;
            Ok(String::from_utf8_lossy(&buffer).into_owned())
        }
        .await;
        handle.close().await?;
        tail
    }
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        fs::write_file_with(path, data, WriteFileOptions::new().mode(i64::from(mode))).await
    }
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()> {
        fs::rm(path, RmOptions::FORCE.recursive(options.recursive)).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        Ok(fs::sync::exists(path))
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        Ok(fs::readdir(path).await.unwrap_or_default())
    }
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>> {
        let watcher = fs::watch(dir, WatchOptions::default(), move |event| on_change(Some(&event.filename)))?;
        watcher.on_error(move |error| on_error(error));
        Ok(Rc::new(watcher))
    }
    async fn signal_group(&self, pgid: i64, signal: Signal, _owner: Option<DesktopGroupOwner>) -> Result<()> {
        // > 1: never the caller's own group (0) or init's.
        if pgid > 1 {
            // An error: already gone.
            _ = process::kill(-pgid, signal);
        }
        Ok(())
    }
    async fn leader_belongs_to(&self, pid: i64, xauthority: &str) -> Result<bool> {
        let Ok(environ) = fs::read_file_to_string(&format!("/proc/{pid}/environ")).await else { return Ok(false) };
        Ok(environ.split('\0').any(|entry| entry.strip_prefix("XAUTHORITY=") == Some(xauthority)))
    }
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env> {
        let base = match &self.options.base_env {
            Some(base_env) => base_env(),
            None => {
                let mut base = session_env_base();
                base.insert("PATH".to_owned(), session_path());
                base
            }
        };
        let mut env = build_app_env(&AppEnvOptions {
            base,
            layout: options.layout,
            display: options.display,
            render_node: self.options.render_node.as_ref().map_or_else(has_render_node, |render_node| render_node()),
            render_threads: options.render_threads,
            user: options.user,
        });
        // An app is a user command like a terminal's: the plugins' NODE_OPTIONS preload goes after the app's own
        // NODE_OPTIONS.
        if let Some(node_options) = session_node_options(env.get("NODE_OPTIONS").map(String::as_str)) {
            env.insert("NODE_OPTIONS".to_owned(), node_options);
        }
        Ok(env)
    }
    fn tracker_options(&self, options: DesktopWindowTrackerOptions) -> DesktopWindowTrackerOptions {
        options
    }
    async fn voxl(&self, _options: DesktopVoxlOptions) -> Result<DesktopVoxlStatus> {
        match &self.options.voxl {
            Some(voxl) => voxl().await,
            None => Ok(no_voxl()),
        }
    }
    async fn allocate_port(&self) -> Result<u16> {
        super::voxl::allocate_loopback_port().await
    }
    async fn connect_tcp(&self, port: u16) -> Result<Duplex> {
        rt::net::connected((port, "127.0.0.1")).await.map(Duplex::from)
    }
}
impl DesktopWatch for FsWatcher {
    fn close(&self) {
        FsWatcher::close(self);
    }
}

/// [`wait_for`]'s condition; an error counts as false.
pub type WaitCondition = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>;

/// Resolve true once `done()` holds, re-checked on every watch event in `dir` (one check at a time), or false after `timeout_ms` (or when
/// `dir` cannot be watched and the condition is not already true). No polling. The wait starts at once.
pub fn wait_for(machine: &Rc<dyn DesktopHost>, dir: &str, done: WaitCondition, timeout_ms: i64) -> Promise<bool> {
    let wait = Rc::new(Wait {
        done,
        result: Deferred::new(),
        timer: RefCell::default(),
        watcher: RefCell::default(),
        checking: Cell::new(false),
        again: Cell::new(false),
    });
    let promise = wait.result.promise();
    let expired = wait.clone();
    *wait.timer.borrow_mut() = Some(set_timeout(timeout_ms, move || expired.last_look()));
    let (changed, failed) = (wait.clone(), wait.clone());
    match machine.watch(dir, Rc::new(move |_| changed.check()), Rc::new(move |_| failed.last_look())) {
        Ok(watcher) if wait.result.is_settled() => watcher.close(),
        Ok(watcher) => *wait.watcher.borrow_mut() = Some(watcher),
        Err(_) => {
            wait.last_look();
            return promise;
        }
    }
    wait.check();
    promise
}

/// One [`wait_for`] under way.
struct Wait {
    done: WaitCondition,
    result: Deferred<bool>,
    timer: RefCell<Option<Timer>>,
    watcher: RefCell<Option<Rc<dyn DesktopWatch>>>,
    checking: Cell<bool>,
    /// Something changed while it was checking.
    again: Cell<bool>,
}
impl Wait {
    async fn holds(&self) -> bool {
        (self.done)().await.unwrap_or(false)
    }
    fn finish(&self, value: bool) {
        if self.result.is_settled() {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some(watcher) = self.watcher.take() {
            watcher.close();
        }
        self.result.resolve(value);
    }
    /// The answer is whatever holds now.
    fn last_look(self: &Rc<Self>) {
        let wait = self.clone();
        rt::spawn(async move { wait.finish(wait.holds().await) }).detach();
    }
    fn check(self: &Rc<Self>) {
        if self.result.is_settled() {
            return;
        }
        if self.checking.replace(true) {
            self.again.set(true);
            return;
        }
        let wait = self.clone();
        rt::spawn(async move {
            loop {
                wait.again.set(false);
                if wait.holds().await {
                    wait.finish(true);
                }
                if !wait.again.get() || wait.result.is_settled() {
                    break;
                }
            }
            wait.checking.set(false);
        })
        .detach();
    }
}

/// What the manager needs from Ephemeral AI VMs to run desktops in Linux boxes (implemented in boxes/remote/desktop; absent: every desktop is
/// this machine's).
#[async_trait(?Send)]
pub trait DesktopBoxes {
    /// The box's desktop host, or `None` when the box is gone for good (destroyed, unknown).
    fn host(&self, box_id: &str) -> Option<Rc<dyn DesktopHost>>;
    /// The desktop stack in the box as it is now (never installs).
    async fn status(&self, box_id: &str) -> Result<DesktopHostStatus>;
    /// Install what the box is missing (once per box), then its status; `on_progress` gets its output's lines. Fails with a `DesktopError`
    /// (409 DESKTOP_UNAVAILABLE, with a hint) when it cannot. `signal` gives up the wait; the install ends with the last one waiting for it.
    async fn ensure(&self, box_id: &str, on_progress: Rc<dyn for<'l> Fn(&'l str)>, signal: Option<AbortSignal>) -> Result<DesktopHostStatus>;
    /// A box connected, dropped its link, or changed state (destroyed included): `listener(box_id)`. The subscription's `off()` ends it.
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription;
}
