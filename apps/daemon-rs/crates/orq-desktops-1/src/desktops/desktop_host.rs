//! Port of apps/daemon/src/desktops/desktop-host.ts
//!
//! Where a desktop runs (desktop spec §5, boxes: Linux VM desktops). The manager does every operation on a desktop's machine (its tmux
//! service session, the files of its directory, the watches on them, signals to its process groups) through a [`DesktopHost`]:
//! [`LocalDesktopHost`] is this machine (the behaviour desktops always had), a box's host (boxes/remote/desktop) is the same operations over
//! the box link.
use super::audio::DesktopAudioSpawn;
use super::host_env::{DESKTOP_APP_SCRIPT, DESKTOP_HOST_SCRIPT, DesktopLayout};
use super::manager::DesktopTmux;
use super::voxl::{ReadVoxlStatus, VOXL_SCRIPT};
use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopHostStatus, DesktopVoxlStatus};
use orq_config_3::config_pkg::desktop_runtime_dir;
use orq_desktops_x11_1::desktops::windows::DesktopWindowTrackerOptions;
use rt::env::Env;
use rt::events::Subscription;
use rt::process::Signal;
use rt::stream::Duplex;
use rt::{Error, LocalBoxFuture, Promise, Result};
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
    /// voxl-run.sh (spec 2026-11-10 §5).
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
    /// An app's whole environment there (§5.5): that machine's base, the desktop wiring, the user's variables.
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
    // voxl (spec 2026-11-10 §5)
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
        todo!()
    }
    async fn scripts(&self) -> Result<DesktopScripts> {
        Ok(DesktopScripts { host: DESKTOP_HOST_SCRIPT.clone(), app: DESKTOP_APP_SCRIPT.clone(), voxl: VOXL_SCRIPT.clone() })
    }
    async fn prepare_dirs(&self, dirs: &[String]) -> Result<()> {
        todo!()
    }
    async fn read_text(&self, path: &str) -> Result<Option<String>> {
        todo!()
    }
    async fn read_tail(&self, path: &str, bytes: i64) -> Result<String> {
        todo!()
    }
    async fn write_file(&self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        todo!()
    }
    async fn rm(&self, path: &str, options: DesktopRmOptions) -> Result<()> {
        todo!()
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        todo!()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        todo!()
    }
    fn watch(&self, dir: &str, on_change: DesktopWatchChange, on_error: DesktopWatchError) -> Result<Rc<dyn DesktopWatch>> {
        todo!()
    }
    async fn signal_group(&self, pgid: i64, signal: Signal, _owner: Option<DesktopGroupOwner>) -> Result<()> {
        todo!()
    }
    async fn leader_belongs_to(&self, pid: i64, xauthority: &str) -> Result<bool> {
        todo!()
    }
    async fn app_env(&self, options: DesktopAppEnvOptions) -> Result<Env> {
        todo!()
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
        todo!()
    }
}

/// [`wait_for`]'s condition; an error counts as false.
pub type WaitCondition = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>;

/// Resolve true once `done()` holds, re-checked on every watch event in `dir` (one check at a time), or false after `timeout_ms` (or when
/// `dir` cannot be watched and the condition is not already true). No polling. The wait starts at once.
pub fn wait_for(machine: &Rc<dyn DesktopHost>, dir: &str, done: WaitCondition, timeout_ms: i64) -> Promise<bool> {
    todo!()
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
    /// (409 DESKTOP_UNAVAILABLE, with a hint) when it cannot.
    async fn ensure(&self, box_id: &str, on_progress: Rc<dyn Fn(&str)>) -> Result<DesktopHostStatus>;
    /// A box connected, dropped its link, or changed state (destroyed included): `listener(box_id)`. The subscription's `off()` ends it.
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription;
}
