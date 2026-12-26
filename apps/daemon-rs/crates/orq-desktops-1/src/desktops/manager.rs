//! Port of apps/daemon/src/desktops/manager.ts
use super::audio::{DesktopAudioSource, DesktopAudioStop};
use super::desktop_host::{DesktopBoxes, DesktopWatch, LocalDesktopHost};
use super::store::DesktopStore;
use super::voxl::ReadVoxlStatus;
use super::voxl_streams::{AcquireVoxl, DesktopVoxlStreams};
use super::ws_routes::OpenVncStream;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DesktopActionEventPayload, DesktopActionLogResponse, DesktopActionResponse, DesktopAppSummary, DesktopClosedPayload, DesktopController,
    DesktopHostStatus, DesktopSize, DesktopStatus, DesktopSummary, DesktopVideoBackend, DesktopWindow, DesktopWindowAction, DesktopWindowsPayload,
    RecentLaunch, UpdateDesktopRequest,
};
use orq_config_3::config_pkg::{DesktopRecord, RecentLaunchRecord};
use orq_desktops_automation_1::desktops::automation::types::OpenDesktopAutomation;
use orq_desktops_automation_1::desktops::automation_service::{DesktopAutomationService, DesktopScreenshotEncoder};
use orq_desktops_automation_1::desktops::screenshots::DesktopScreenshotImage;
use orq_desktops_x11_1::desktops::windows::{DesktopWindowTrackerOptions, WindowTracker};
use orq_root_5::tmux::Tmux;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::date::Date;
use rt::env::Env;
use rt::events::{Emitter, Subscription};
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

// (In its own module so the automation service can return it without importing the manager.)
pub use orq_desktops_automation_1::desktops::errors::DesktopError;
/// The options and rows of [`DesktopTmux`].
pub use orq_root_5::tmux::{NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow};

/// The tmux calls the manager makes (the daemon's `Tmux`, or a fake in tests).
#[async_trait(?Send)]
pub trait DesktopTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()>;
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()>;
    async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>>;
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>>;
    async fn kill_service_session(&self, name: &str) -> Result<()>;
}
#[async_trait(?Send)]
impl DesktopTmux for Tmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        Tmux::new_service_session(self, opts).await
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        Tmux::new_service_window(self, opts).await
    }
    async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        Tmux::list_service_sessions(self, prefix).await
    }
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        Tmux::list_service_windows(self, session).await
    }
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        Tmux::kill_service_session(self, name).await;
        Ok(())
    }
}

/// Reads or installs the host's desktop stack.
pub type HostStatusFn = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<DesktopHostStatus>>>;

#[derive(Clone)]
pub struct DesktopManagerOptions {
    /// `<appdir>`: the config path helpers take it.
    pub base_dir: String,
    /// `<appdir>/daemon/desktops.json`.
    pub index_file: String,
    pub tmux: Rc<dyn DesktopTmux>,
    pub host_status: HostStatusFn,
    /// Installs the host's missing desktop packages and resolves with the new status (absent: not offered).
    pub install_host: Option<HostStatusFn>,
    pub audio: Option<Rc<dyn DesktopAudioStop>>,
    /// The env apps start from (default: the session base env with the session PATH).
    pub base_env: Option<Rc<dyn Fn() -> Env>>,
    /// Whether a `/dev/dri/renderD*` node exists (default: probed).
    pub render_node: Option<Rc<dyn Fn() -> bool>>,
    /// Default: `DesktopWindowTracker::new`.
    pub create_tracker: Option<Rc<dyn Fn(DesktopWindowTrackerOptions) -> Rc<dyn WindowTracker>>>,
    /// How long a new host has to write `ready` (default 15 s).
    pub ready_timeout_ms: Option<i64>,
    /// SIGTERM → SIGKILL grace for an app, and the bound on waits while stopping (default 5 s).
    pub stop_grace_ms: Option<i64>,
    /// Where the short socket fallback dirs go (default `os::tmpdir()`).
    pub tmp_dir: Option<String>,
    /// boxes: desktops in Linux VMs (Ephemeral AI VMs). Absent: every desktop runs on this machine.
    pub boxes: Option<Rc<dyn DesktopBoxes>>,
    /// Its `warn` and `error`; default the console.
    pub logger: Option<Rc<dyn Logger>>,
    /// Default: the current time.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    // Automation (spec 2026-11-10 §2–§3; automation_service.rs). The daemon passes the engine (`automation/engine.rs`) and the image workers'
    // encoder; without them every action is refused (503 DESKTOP_AUTOMATION_UNAVAILABLE).
    /// Opens a desktop's automation engine (tests: a fake).
    pub open_automation: Option<OpenDesktopAutomation>,
    /// Encodes a capture as an action's screenshot, in the image workers.
    pub encode_screenshot: Option<DesktopScreenshotEncoder>,
    /// How long an unused automation stays open (default 5 min).
    pub automation_idle_ms: Option<i64>,
    // voxl (spec 2026-11-10 §5; voxl_streams.rs)
    /// This host's voxl (absent: none). A VM desktop gets this binary copied into its VM.
    pub voxl_status: Option<ReadVoxlStatus>,
    /// How long voxl keeps running after its last viewer left (default 30 s).
    pub voxl_idle_stop_ms: Option<i64>,
}
impl DesktopManagerOptions {
    /// Every optional one absent; set the others with `..`.
    pub fn new(base_dir: impl Into<String>, index_file: impl Into<String>, tmux: Rc<dyn DesktopTmux>, host_status: HostStatusFn) -> Self {
        Self {
            base_dir: base_dir.into(),
            index_file: index_file.into(),
            tmux,
            host_status,
            install_host: None,
            audio: None,
            base_env: None,
            render_node: None,
            create_tracker: None,
            ready_timeout_ms: None,
            stop_grace_ms: None,
            tmp_dir: None,
            boxes: None,
            logger: None,
            now: None,
            open_automation: None,
            encode_screenshot: None,
            automation_idle_ms: None,
            voxl_status: None,
            voxl_idle_stop_ms: None,
        }
    }
}

/// The manager's events, one emitter each: `manager.events.updated.on(|summary| …)`. Emitted while the manager holds no borrow.
#[derive(Clone, Default)]
pub struct DesktopManagerEvents {
    pub created: Emitter<DesktopSummary>,
    pub updated: Emitter<DesktopSummary>,
    pub closed: Emitter<DesktopClosedPayload>,
    pub windows: Emitter<DesktopWindowsPayload>,
    /// An automation action was logged (`desktop.action`).
    pub action: Emitter<DesktopActionEventPayload>,
}

/// A create request's size as sent: finite, maybe fractional or out of range (the record schema rounds and clamps it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RequestedDesktopSize {
    pub width: f64,
    pub height: f64,
}
impl From<DesktopSize> for RequestedDesktopSize {
    fn from(size: DesktopSize) -> Self {
        Self { width: size.width as f64, height: size.height as f64 }
    }
}

/// Validated create input: paths are realpaths inside the fs root (the routes' job).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateDesktopInput {
    /// As the client spells it (kept for the UI's project key).
    pub project_path: String,
    /// Its realpath inside the fs root.
    pub project_real_path: String,
    pub title: Option<String>,
    pub size: Option<RequestedDesktopSize>,
    pub render_threads: Option<i64>,
    pub app: Option<LaunchAppInput>,
    /// boxes: the Linux VM the project lives in (the routes contained the paths there); absent: this machine.
    pub box_id: Option<String>,
    /// The video backend; absent: `voxl` when the host has a working voxl, else `rfb`.
    pub video: Option<DesktopVideoBackend>,
}

/// Validated launch input: `cwd` is a realpath inside the fs root.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchAppInput {
    pub command: String,
    pub cwd: String,
    pub env: Env,
}

/// What the manager knows about one desktop beyond its record, shared as `Rc` (TS compares it by identity). Records are the only persisted
/// part.
struct Runtime {
    record: RefCell<DesktopRecord>,
    status: Cell<DesktopStatus>,
    error: RefCell<Option<String>>,
    tracker: RefCell<Option<Rc<dyn WindowTracker>>>,
    windows: RefCell<Vec<DesktopWindow>>,
    active_window_id: RefCell<Option<String>>,
    dir_watcher: RefCell<Option<Rc<dyn DesktopWatch>>>,
    apps_watcher: RefCell<Option<Rc<dyn DesktopWatch>>>,
    /// SIGKILL timers of apps asked to stop gracefully.
    kill_timers: RefCell<IndexMap<String, Timer>>,
    /// Stops asked for before the app's pgid was known (app id → force).
    pending_stops: RefCell<IndexMap<String, bool>>,
    /// Lifecycle operations run one at a time per desktop.
    queue: RefCell<Promise<()>>,
    /// Bumped by every host start and teardown: events of an older host are ignored.
    generation: Cell<i64>,
    syncing: Cell<bool>,
    sync_again: Cell<bool>,
    /// boxes: not reconciled against its VM since the daemon started (the VM was not connected yet).
    awaiting_box: Cell<bool>,
    /// boxes: the VM's link dropped while the desktop ran there (its processes keep running).
    link_down: Cell<bool>,
    /// boxes: what runs in the VM is not known for sure any more (its link dropped, the VM may have rebooted meanwhile; or a kill could not
    /// reach it), so the next connect reconciles it again: a desktop whose processes are gone ends stopped, leftovers of a stopped one are
    /// killed.
    reconcile_pending: Cell<bool>,
    /// boxes: what a `starting` desktop is waiting on (the install's latest line, the VM).
    status_detail: RefCell<Option<String>>,
    /// boxes: the pending coalesced `updated` for install progress.
    progress_timer: RefCell<Option<Timer>>,
}

/// The last state seen of a box with desktops, so only changes act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoxLinkState {
    Connected,
    Disconnected,
    Gone,
}

const READY_TIMEOUT_MS: i64 = 15_000;
const STOP_GRACE_MS: i64 = 5_000;
/// The tail of an app log the log route returns, and of host.log in an error.
const APP_LOG_TAIL_BYTES: i64 = 64 * 1024;
const HOST_LOG_ERROR_TAIL_BYTES: i64 = 2048;
/// Install progress goes out at most this often.
const PROGRESS_EMIT_MS: i64 = 250;
/// UTF-16 units.
const MAX_STATUS_DETAIL: i64 = 300;
const BOX_UNREACHABLE: &str = "The VM is not connected right now; try again once it is back.";

/// The daemon's desktops (desktop spec §5): one tmux service session per desktop (`orqsvc-desktop-<id>`) whose `host` window runs
/// desktop-host.sh and whose `app-<appId>` windows run app-run.sh. Everything the scripts report arrives through files in the desktop dir
/// (`ready`, `host.exit`, `apps/<appId>.{pgid,exit}`), watched and never polled. Desktops outlive the daemon; [`Self::reattach`] rebuilds
/// their state from tmux and those files on boot.
///
/// boxes: a desktop of a Linux box project runs entirely in the box (the same scripts, session and files, reached through the box's
/// `DesktopHost`). Its record names the box; it is reconciled once the box connects, rides out link drops (`box.connected: false`, everything
/// keeps running there), and ends stopped when the box is gone.
///
/// It keeps a `Weak` to itself for its timers, watches and queues, so its methods take `&self`: hold the `Rc` for as long as the daemon runs.
/// A lifecycle operation that started runs to its end even when its future is dropped.
pub struct DesktopManager {
    /// `created`/`updated` (the whole summary), `closed`, `windows` and `action`.
    pub events: DesktopManagerEvents,
    options: DesktopManagerOptions,
    this: Weak<DesktopManager>,
    desktops: RefCell<IndexMap<String, Rc<Runtime>>>,
    /// projectPath → launches, newest first.
    recent: RefCell<IndexMap<String, Vec<RecentLaunchRecord>>>,
    store: Rc<DesktopStore>,
    ready_timeout_ms: i64,
    stop_grace_ms: i64,
    logger: Rc<dyn Logger>,
    now: Rc<dyn Fn() -> Date>,
    stopped: Cell<bool>,
    /// This machine.
    local: Rc<LocalDesktopHost>,
    /// boxes: per box, the last link state acted on, and the pass running for it.
    box_states: RefCell<IndexMap<String, BoxLinkState>>,
    box_passes: RefCell<IndexMap<String, Promise<()>>>,
    /// boxes: boxes whose link dropped since their last pass (each such drop gets a reconcile).
    boxes_dropped: RefCell<IndexSet<String>>,
    boxes_subscription: RefCell<Option<Subscription>>,
    /// Agents' eyes and hands on running desktops, who controls each, and what they did.
    automation: Rc<DesktopAutomationService>,
    /// The voxl process of each running `voxl` desktop, started while someone watches.
    voxl: Rc<DesktopVoxlStreams>,
}
impl DesktopManager {
    /// A manager without any desktop: [`Self::load`], then [`Self::reattach`].
    pub fn new(options: DesktopManagerOptions) -> Rc<Self> {
        todo!()
    }

    /// Read the index. Every desktop starts `stopped` until [`Self::reattach`] finds its host; a VM desktop starts `starting` until its VM
    /// connects.
    pub async fn load(&self) {
        todo!()
    }

    /// This host's desktop stack.
    pub async fn host_status(&self) -> Result<DesktopHostStatus> {
        (self.options.host_status)().await
    }

    /// Installs what desktops are missing on this host (apt-get as root); the new status.
    pub async fn install_host(&self) -> Result<DesktopHostStatus> {
        todo!()
    }

    /// boxes: the desktop stack in a box as it is now (never installs).
    pub async fn box_host_status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        todo!()
    }

    // Reads

    /// Every desktop (of `project_path`, as the client spells it or by its realpath, when given), in tab order.
    pub fn list(&self, project_path: Option<&str>, project_real_path: Option<&str>) -> Vec<DesktopSummary> {
        todo!()
    }

    /// One desktop, or `None`.
    pub fn get(&self, id: &str) -> Option<DesktopSummary> {
        todo!()
    }

    /// The project's recent launches, newest first.
    pub fn recent_launches(&self, project_path: &str) -> Vec<RecentLaunch> {
        todo!()
    }

    /// The last 64 KiB of an app's output ("" when it has none yet).
    pub async fn app_log(&self, id: &str, app_id: &str) -> Result<String> {
        todo!()
    }

    /// The RFB socket of a RUNNING desktop on this machine, else `None` (the relay's lookup).
    pub fn vnc_socket_path(&self, id: &str) -> Option<String> {
        todo!()
    }

    /// boxes: how the relay reaches a RUNNING VM desktop's RFB socket (through the box link), else `None`.
    pub fn vnc_stream(&self, id: &str) -> Option<OpenVncStream> {
        todo!()
    }

    /// How the voxl relay gets a running `voxl` desktop's voxl (started for the viewer, or shared), else `None` (not running, RFB, its VM out
    /// of reach). The lease's `release` goes with the viewer.
    pub fn voxl_upstream(&self, id: &str) -> Option<AcquireVoxl> {
        todo!()
    }

    /// The pulse socket of a running desktop with audio (and, in a VM, how to start the encoder there), the reason when it has none, `None`
    /// when not running (or its VM is not connected).
    pub fn audio_source(&self, id: &str) -> Option<DesktopAudioSource> {
        todo!()
    }

    // Lifecycle

    /// Create a desktop and start its host (§5.4); resolves once it is running or has failed (status `error`, with the tail of host.log).
    /// `created` goes out first, while it is still `starting`, so every client opens the tab at once.
    ///
    /// boxes: in a VM whose desktop stack is incomplete, the missing packages are installed first while the tab shows `starting` with the
    /// install's progress (`status_detail`); an install that cannot happen drops the tab again and fails with 409 DESKTOP_UNAVAILABLE and its
    /// hint.
    pub async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary> {
        todo!()
    }

    /// Stop the host and every app, keeping the record as `stopped` (the tab stays, offering Restart).
    pub async fn stop(&self, id: &str) -> Result<DesktopSummary> {
        todo!()
    }

    /// Start a new host for a stopped (or failed) desktop, same record and size; apps are not relaunched.
    pub async fn restart(&self, id: &str) -> Result<DesktopSummary> {
        todo!()
    }

    /// Switch the video backend (PATCH): only the stream changes. A running voxl is stopped for `rfb`; for `voxl` the stream becomes available
    /// and voxl starts with its first viewer. The desktop and its apps keep running. `voxl` on a voxl desktop whose stream is `unavailable`
    /// looks for voxl again at once (also after the streams stopped retrying a crashing one).
    pub async fn update(&self, id: &str, request: UpdateDesktopRequest) -> Result<DesktopSummary> {
        todo!()
    }

    /// Stop everything and drop the record and its directory (tab close, project delete).
    pub async fn close(&self, id: &str) -> Result<()> {
        todo!()
    }

    /// Close every desktop of `path` or of any project under it (project, workspace and fs deletes). A desktop that fails to close is logged.
    pub async fn close_for_project(&self, path: &str) {
        todo!()
    }

    // Apps and windows

    /// Launch an app into a running desktop; it is `starting` until app-run.sh records its pgid.
    pub async fn launch_app(&self, id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        todo!()
    }

    /// SIGTERM the app's process group (SIGKILL with `force`, or 5 s later if it is still alive).
    pub fn stop_app(&self, id: &str, app_id: &str, force: bool) -> Result<()> {
        todo!()
    }

    /// Activate, maximize (toggle) or close a window.
    pub async fn window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        todo!()
    }

    // Automation, control and the action log (spec 2026-11-10 §2–§3; automation_service.rs)

    /// Run one automation action (`request`: a `DesktopActionRequest`, validated here) on a running desktop. 409 DESKTOP_CONTROLLED_BY_USER
    /// for input while the user controls it, DESKTOP_RESIZED, DESKTOP_NOT_RUNNING; 400 INVALID_ARGUMENT; 404 for an unknown desktop or
    /// screenshot.
    pub async fn run_action(&self, id: &str, request: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        todo!()
    }

    /// `User` takes over, `Agent` gives back (to the last agent; none: clears), `None` clears; the summary.
    pub fn set_control(&self, id: &str, controller: Option<DesktopController>) -> Result<DesktopSummary> {
        todo!()
    }

    /// The last automation actions, oldest first.
    pub fn action_log(&self, id: &str) -> Result<DesktopActionLogResponse> {
        todo!()
    }

    /// A kept automation screenshot's bytes (404 when there is no such desktop or screenshot).
    pub async fn screenshot(&self, id: &str, screenshot_id: &str) -> Result<DesktopScreenshotImage> {
        todo!()
    }

    // Boot and shutdown

    /// Boot reconciliation (§5.6): a desktop whose session is live with `ready` and without `host.exit` is running again (watchers and window
    /// tracker reconnected); every other one is stopped. A live `orqsvc-desktop-*` session no record claims is killed, but only when the index
    /// loaded cleanly, never on an unreadable one.
    ///
    /// boxes: this machine's desktops are reconciled here; a VM desktop against its VM once that is connected (now, or when it connects).
    pub async fn reattach(&self) -> Result<()> {
        todo!()
    }

    /// Daemon shutdown: close watchers, trackers and timers only. The desktops keep running in tmux; the next boot reattaches them.
    pub async fn shutdown(&self) {
        todo!()
    }

    /// Resolves once every queued index write has run (tests, shutdown).
    pub fn flush(&self) -> Promise<()> {
        self.store.flush()
    }
}
