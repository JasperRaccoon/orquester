//! Port of apps/daemon/src/desktops/manager.ts
use super::audio::{DesktopAudioSource, DesktopAudioStop};
use super::desktop_host::{
    DesktopAppEnvOptions, DesktopBoxes, DesktopGroupOwner, DesktopHost, DesktopRmOptions, DesktopWatch, LocalDesktopHost, LocalDesktopHostOptions, wait_for,
};
use super::host_env::{
    AppFileExt, CLIENT_CONF_CONTENT, DESKTOP_HOST_WINDOW, DESKTOP_SESSION_PREFIX, DesktopLayout, app_env_file_content, app_file, app_window_name,
    default_pa_content, desktop_layout, desktop_session_name, host_script_args,
};
use super::host_status::{DesktopHostInstallError, DesktopHostInstallErrorReason};
use super::reconcile::{AppExits, ReconcileInput, ReconciledAppStatus, ReconciledDesktop, ReconciledDesktopStatus, reconcile};
use super::store::{DesktopStore, DesktopStoreOptions, DesktopsSnapshot};
use super::voxl::{ReadVoxlStatus, VOXL_WINDOW};
use super::voxl_streams::{AcquireVoxl, DesktopVoxlStreams, DesktopVoxlStreamsOptions, VoxlAttachOptions, VoxlDesktop, VoxlDetachOptions, parse_int_text};
use super::ws_routes::OpenVncStream;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DESKTOP_NOT_RUNNING_CODE, DESKTOP_UNAVAILABLE_CODE, DesktopActionEventPayload, DesktopActionLogResponse, DesktopActionResponse, DesktopAppStatus,
    DesktopAppSummary, DesktopAudioAvailability, DesktopBoxInfo, DesktopClosedPayload, DesktopController, DesktopHostStatus, DesktopSize, DesktopStatus,
    DesktopSummary, DesktopVideoBackend, DesktopVoxlStream, DesktopVoxlStreamState, DesktopWindow, DesktopWindowAction, DesktopWindowsPayload, RecentLaunch,
    UpdateDesktopRequest,
};
use orq_config_3::config_pkg::{
    DESKTOP_DEFAULT_RENDER_THREADS, DESKTOP_DEFAULT_SIZE, DESKTOP_MAX_EXITED_APPS, DESKTOP_MAX_RECENT_LAUNCHES, DESKTOP_RECORD_SCHEMA, DesktopAppRecord,
    DesktopAppStatus as DesktopAppRecordStatus, DesktopRecord, DesktopRecordVideo, DesktopSize as DesktopRecordSize, RecentLaunchRecord, desktop_record_video,
    desktop_runtime_dir,
};
use orq_desktops_automation_1::desktops::automation::types::{DesktopAutomationTarget, OpenDesktopAutomation};
use orq_desktops_automation_1::desktops::automation_service::{
    DesktopAutomationDesktop, DesktopAutomationService, DesktopAutomationServiceOptions, DesktopScreenshotEncoder, automation_engine_unavailable,
    screenshot_encoder_unavailable,
};
use orq_desktops_automation_1::desktops::screenshots::{DesktopScreenshotImage, DesktopScreenshotStore};
use orq_desktops_x11_1::desktops::windows::{DesktopWindowNotFoundError, DesktopWindowTracker, DesktopWindowTrackerOptions, WindowTracker};
use orq_desktops_x11_1::desktops::x11::connection::x11_socket_path;
use orq_desktops_x11_1::desktops::x11::xauth::new_xauthority;
use orq_root_1::keyed_queue::KeyedQueue;
use orq_root_5::tmux::Tmux;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::date::Date;
use rt::env::Env;
use rt::events::{Emitter, Subscription};
use rt::process::{SIGKILL, SIGTERM};
use rt::time::{Timer, set_timeout};
use rt::{Error, LocalBoxFuture, Promise, Result, crypto, intl, json, num, sort, str16};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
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
    // Automation (automation_service.rs). The daemon passes the engine (`automation/engine.rs`) and the image workers'
    // encoder; without them every action is refused (503 DESKTOP_AUTOMATION_UNAVAILABLE).
    /// Opens a desktop's automation engine (tests: a fake).
    pub open_automation: Option<OpenDesktopAutomation>,
    /// Encodes a capture as an action's screenshot, in the image workers.
    pub encode_screenshot: Option<DesktopScreenshotEncoder>,
    // voxl (voxl_streams.rs)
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
    /// Stops owed to an app: asked for before its pgid was known, or a kill the VM's link dropped under (app id → force).
    pending_stops: RefCell<IndexMap<String, bool>>,
    /// Lifecycle operations run one at a time per desktop.
    queue: RefCell<Promise<()>>,
    /// Bumped when a host starts, comes up or is taken down: what was seen of an older state is ignored.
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
    /// boxes: ends the wait for the VM's install when the desktop is stopped or closed.
    install: RefCell<AbortController>,
}

/// A desktop to reconcile, as it was before its machine was read: what an operation changed meanwhile is not undone.
#[derive(Clone)]
struct ReconcileTarget {
    desk: Rc<Runtime>,
    generation: i64,
    /// (An app launched meanwhile has no window in the listing yet.)
    known_apps: IndexSet<String>,
}
impl ReconcileTarget {
    fn of(desk: &Rc<Runtime>) -> Self {
        let known_apps = desk.record.borrow().apps.iter().map(|app| app.id.clone()).collect();
        Self { desk: desk.clone(), generation: desk.generation.get(), known_apps }
    }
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
/// The wait of a started host for its window manager, which a healthy one ends within a moment.
const WINDOW_MANAGER_TIMEOUT_MS: i64 = 5_000;
/// The tail of an app log the log route returns, and of host.log in an error.
const APP_LOG_TAIL_BYTES: i64 = 64 * 1024;
const HOST_LOG_ERROR_TAIL_BYTES: i64 = 2048;
/// Install progress goes out at most this often.
const PROGRESS_EMIT_MS: i64 = 250;
/// UTF-16 units.
const MAX_STATUS_DETAIL: i64 = 300;
const BOX_UNREACHABLE: &str = "The VM is not connected right now; try again once it is back.";

/// The daemon's desktops: one tmux service session per desktop (`orqsvc-desktop-<id>`) whose `host` window runs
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
    /// boxes: per box, the last link state acted on, and its passes, one at a time.
    box_states: RefCell<IndexMap<String, BoxLinkState>>,
    box_passes: KeyedQueue,
    /// boxes: boxes whose link dropped since their last pass (each such drop gets a reconcile).
    boxes_dropped: RefCell<IndexSet<String>>,
    boxes_subscription: RefCell<Option<Subscription>>,
    /// Agents' eyes and hands on running desktops, who controls each, and what they did.
    automation: Rc<DesktopAutomationService>,
    /// The voxl process of each running `voxl` desktop, started while someone watches.
    voxl: Rc<DesktopVoxlStreams>,
}
impl Runtime {
    fn new(record: DesktopRecord) -> Rc<Self> {
        Rc::new(Self {
            record: RefCell::new(record),
            status: Cell::new(DesktopStatus::Stopped),
            error: RefCell::default(),
            tracker: RefCell::default(),
            windows: RefCell::default(),
            active_window_id: RefCell::default(),
            dir_watcher: RefCell::default(),
            apps_watcher: RefCell::default(),
            kill_timers: RefCell::default(),
            pending_stops: RefCell::default(),
            queue: RefCell::new(Promise::resolved(())),
            generation: Cell::new(0),
            syncing: Cell::new(false),
            sync_again: Cell::new(false),
            awaiting_box: Cell::new(false),
            link_down: Cell::new(false),
            reconcile_pending: Cell::new(false),
            status_detail: RefCell::default(),
            progress_timer: RefCell::default(),
            install: RefCell::default(),
        })
    }
    /// The signal of a new install wait; [`Self::give_up_install`] aborts it.
    fn install_signal(&self) -> AbortSignal {
        let install = AbortController::new();
        let signal = install.signal();
        self.install.replace(install);
        signal
    }
    fn give_up_install(&self) {
        let install = self.install.borrow().clone();
        install.abort();
    }

    fn id(&self) -> String {
        self.record.borrow().id.clone()
    }
    /// The box it runs in, `None` for this machine.
    fn box_id(&self) -> Option<String> {
        self.record.borrow().r#box.as_ref().map(|r#box| r#box.id.clone())
    }
    fn set_error(&self, error: Option<String>) {
        self.error.replace(error);
    }
    fn set_status_detail(&self, detail: Option<String>) {
        self.status_detail.replace(detail);
    }
    fn bump_generation(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    /// The app as it is now; `None` once pruned.
    fn app(&self, app_id: &str) -> Option<DesktopAppRecord> {
        self.record.borrow().apps.iter().find(|app| app.id == app_id).cloned()
    }
    fn edit_app(&self, app_id: &str, edit: impl FnOnce(&mut DesktopAppRecord)) {
        if let Some(app) = self.record.borrow_mut().apps.iter_mut().find(|app| app.id == app_id) {
            edit(app);
        }
    }
    /// The next app not in `seen`, for a loop that awaits: as a JS `for…of`, it meets an app launched meanwhile.
    fn next_app(&self, seen: &mut IndexSet<String>) -> Option<DesktopAppRecord> {
        let app = self.record.borrow().apps.iter().find(|app| !seen.contains(&app.id)).cloned()?;
        seen.insert(app.id.clone());
        Some(app)
    }

    fn clear_kill_timers(&self) {
        for timer in self.kill_timers.take().into_values() {
            timer.clear();
        }
    }
    fn clear_kill_timer(&self, app_id: &str) {
        if let Some(timer) = self.kill_timers.borrow_mut().shift_remove(app_id) {
            timer.clear();
        }
    }
    fn clear_progress_timer(&self) {
        if let Some(timer) = self.progress_timer.take() {
            timer.clear();
        }
    }
    fn is_tracked_by(&self, tracker: *const ()) -> bool {
        self.tracker.borrow().as_ref().is_some_and(|current| tracker_address(current) == tracker)
    }
}

/// What tells one tracker from another.
fn tracker_address(tracker: &Rc<dyn WindowTracker>) -> *const () {
    Rc::as_ptr(tracker).cast()
}

impl DesktopManager {
    /// A manager without any desktop: [`Self::load`], then [`Self::reattach`].
    pub fn new(options: DesktopManagerOptions) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let logger = options.logger.clone().unwrap_or_else(rt::console::console);
            let now = options.now.clone().unwrap_or_else(|| Rc::new(Date::now));
            let local = LocalDesktopHost::new(LocalDesktopHostOptions {
                base_dir: options.base_dir.clone(),
                tmux: options.tmux.clone(),
                base_env: options.base_env.clone(),
                render_node: options.render_node.clone(),
                tmp_dir: options.tmp_dir.clone(),
                voxl: options.voxl_status.clone(),
            });
            // The summary of a desktop changed for a reason of the streams' or the automation's.
            let changed = |this: &Weak<Self>| -> Rc<dyn Fn(&str)> {
                let this = this.clone();
                Rc::new(move |id| {
                    if let Some(this) = this.upgrade()
                        && let Some(desk) = this.desktop(id)
                    {
                        this.emit_updated(&desk);
                    }
                })
            };
            let voxl = DesktopVoxlStreams::new(DesktopVoxlStreamsOptions {
                changed: changed(this),
                logger: logger.clone(),
                ready_timeout_ms: options.ready_timeout_ms,
                stop_grace_ms: options.stop_grace_ms,
                idle_stop_ms: options.voxl_idle_stop_ms,
            });
            let store = DesktopStore::new(DesktopStoreOptions { file: options.index_file.clone(), logger: Some(logger.clone()) });
            let manager = this.clone();
            store.set_snapshot(Rc::new(move || {
                let Some(this) = manager.upgrade() else { return DesktopsSnapshot::default() };
                let desktops = this.desktops.borrow();
                let copy = |desk: &Rc<Runtime>| {
                    let record = desk.record.borrow();
                    record.note_keys();
                    record.clone()
                };
                let desktops = desktops.values().map(copy).collect();
                DesktopsSnapshot { desktops, recent: this.recent.borrow().clone() }
            }));
            let boxes_subscription = options.boxes.as_ref().map(|boxes| {
                let this = this.clone();
                boxes.on_change(Rc::new(move |box_id| {
                    if let Some(this) = this.upgrade() {
                        this.box_changed(box_id);
                    }
                }))
            });
            let (manager, logged) = (this.clone(), this.clone());
            let automation = DesktopAutomationService::new(DesktopAutomationServiceOptions {
                open: options.open_automation.clone().unwrap_or_else(automation_engine_unavailable),
                encode: options.encode_screenshot.clone().unwrap_or_else(screenshot_encoder_unavailable),
                screenshots: DesktopScreenshotStore::new(&options.base_dir, Some(logger.clone())),
                desktop: Rc::new(move |id| {
                    let this = manager.upgrade()?;
                    let desk = this.desktop(id)?;
                    let (manager, target) = (Rc::downgrade(&this), desk.clone());
                    Some(DesktopAutomationDesktop {
                        target: Rc::new(move || manager.upgrade().ok_or_else(|| Error::from(not_running()))?.automation_target(&target)),
                        windows: Rc::new(move || desk.windows.borrow().clone()),
                    })
                }),
                control_changed: changed(this),
                action_logged: Rc::new(move |payload| {
                    if let Some(this) = logged.upgrade() {
                        this.events.action.emit(&payload);
                    }
                }),
                now: Some(now.clone()),
                logger: Some(logger.clone()),
            });
            Self {
                events: DesktopManagerEvents::default(),
                this: this.clone(),
                desktops: RefCell::default(),
                recent: RefCell::default(),
                store,
                ready_timeout_ms: options.ready_timeout_ms.unwrap_or(READY_TIMEOUT_MS),
                stop_grace_ms: options.stop_grace_ms.unwrap_or(STOP_GRACE_MS),
                logger,
                now,
                stopped: Cell::new(false),
                local,
                box_states: RefCell::default(),
                box_passes: KeyedQueue::default(),
                boxes_dropped: RefCell::default(),
                boxes_subscription: RefCell::new(boxes_subscription),
                automation,
                voxl,
                options,
            }
        })
    }

    /// The `Rc` this manager lives in: [`Self::new`] only ever hands out one.
    #[expect(clippy::expect_used, reason = "a borrowed manager is always held by its Rc")]
    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().expect("the manager lives in an Rc")
    }

    /// Read the index. Every desktop starts `stopped` until [`Self::reattach`] finds its host; a VM desktop starts `starting` until its VM
    /// connects.
    pub async fn load(&self) {
        let file = self.store.load().await;
        let mut desktops = IndexMap::new();
        for record in file.desktops {
            let (id, in_box) = (record.id.clone(), record.r#box.is_some());
            let desk = Runtime::new(record);
            if in_box {
                desk.status.set(DesktopStatus::Starting);
                desk.awaiting_box.set(true);
                desk.set_status_detail(Some("Waiting for the VM to connect…".into()));
            }
            desktops.insert(id, desk);
        }
        self.box_states.borrow_mut().clear();
        self.desktops.replace(desktops);
        self.recent.replace(file.recent);
    }

    /// This host's desktop stack.
    pub async fn host_status(&self) -> Result<DesktopHostStatus> {
        (self.options.host_status)().await
    }

    /// Installs what desktops are missing on this host (apt-get as root); the new status.
    pub async fn install_host(&self) -> Result<DesktopHostStatus> {
        let Some(install) = self.options.install_host.clone() else {
            return Err(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, "This daemon cannot install the desktop packages.").into());
        };
        install().await.map_err(|error| match error.downcast_ref::<DesktopHostInstallError>() {
            Some(refused) if refused.reason == DesktopHostInstallErrorReason::Unavailable => {
                DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, error.message()).with_hint(refused.hint.clone()).into()
            }
            Some(_) => DesktopError::new(500, "DESKTOP_INSTALL_FAILED", error.message()).into(),
            None => error,
        })
    }

    /// boxes: the desktop stack in a box as it is now (never installs).
    pub async fn box_host_status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        self.require_boxes()?.status(box_id).await
    }
    fn require_boxes(&self) -> Result<Rc<dyn DesktopBoxes>> {
        let boxes = self.options.boxes.clone();
        boxes.ok_or_else(|| DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, "VM desktops are not available on this daemon.").into())
    }

    // Reads

    /// Every desktop (of `project_path`, as the client spells it or by its realpath, when given), in tab order.
    pub fn list(&self, project_path: Option<&str>, project_real_path: Option<&str>) -> Vec<DesktopSummary> {
        let mut found: Vec<_> = self.runtimes();
        found.retain(|desk| {
            let record = desk.record.borrow();
            project_path.is_none_or(|path| record.project_path == path || project_real_path.is_some_and(|real| real_project_path(&record) == real))
        });
        sort::sort_by(&mut found, |a, b| {
            let (a, b) = (a.record.borrow(), b.record.borrow());
            a.order.partial_cmp(&b.order).unwrap_or(Ordering::Equal).then_with(|| intl::locale_compare(&a.created_at, &b.created_at))
        });
        found.iter().map(|desk| self.summary(desk)).collect()
    }

    /// One desktop, or `None`.
    pub fn get(&self, id: &str) -> Option<DesktopSummary> {
        self.desktop(id).map(|desk| self.summary(&desk))
    }

    /// The project's recent launches, newest first.
    pub fn recent_launches(&self, project_path: &str) -> Vec<RecentLaunch> {
        let recent = self.recent.borrow();
        let launch = |launch: &RecentLaunchRecord| RecentLaunch {
            command: launch.command.clone(),
            cwd: launch.cwd.clone(),
            env: launch.env.clone(),
            last_used_at: launch.last_used_at.clone(),
        };
        recent.get(project_path).into_iter().flatten().map(launch).collect()
    }

    /// The last 64 KiB of an app's output ("" when it has none yet).
    pub async fn app_log(&self, id: &str, app_id: &str) -> Result<String> {
        let desk = self.must_get(id)?;
        if desk.app(app_id).is_none() {
            return Err(app_not_found().into());
        }
        let machine = self.reachable(&desk)?;
        machine.read_tail(&app_file(&self.layout(&desk), app_id, AppFileExt::Log), APP_LOG_TAIL_BYTES).await
    }

    /// The RFB socket of a RUNNING desktop on this machine, else `None` (the relay's lookup).
    pub fn vnc_socket_path(&self, id: &str) -> Option<String> {
        let desk = self.running(id)?;
        desk.box_id().is_none().then(|| self.layout(&desk).vnc_socket)
    }

    /// boxes: how the relay reaches a RUNNING VM desktop's RFB socket (through the box link), else `None`.
    pub fn vnc_stream(&self, id: &str) -> Option<OpenVncStream> {
        let desk = self.running(id)?;
        desk.box_id()?;
        let connect = self.connected_host_of(&desk)?.connect_unix()?;
        let path = self.layout(&desk).vnc_socket;
        Some(Rc::new(move || connect(path.clone())))
    }

    /// How the voxl relay gets a running `voxl` desktop's voxl (started for the viewer, or shared), else `None` (not running, RFB, its VM out
    /// of reach). The lease's `release` goes with the viewer.
    pub fn voxl_upstream(&self, id: &str) -> Option<AcquireVoxl> {
        let desk = self.running(id)?;
        if video_of(&desk) != DesktopVideoBackend::Voxl {
            return None;
        }
        if desk.box_id().is_some() && (desk.link_down.get() || self.connected_host_of(&desk).is_none()) {
            return None;
        }
        let (voxl, id) = (self.voxl.clone(), id.to_owned());
        Some(Rc::new(move || Box::pin(voxl.acquire(&id))))
    }

    /// The pulse socket of a running desktop with audio (and, in a VM, how to start the encoder there), the reason when it has none, `None`
    /// when not running (or its VM is not connected).
    pub fn audio_source(&self, id: &str) -> Option<DesktopAudioSource> {
        let desk = self.running(id)?;
        let audio = desk.record.borrow().audio == Some(true);
        if desk.box_id().is_some() {
            let spawn = self.connected_host_of(&desk)?.audio_spawn();
            if !audio || spawn.is_none() {
                return Some(DesktopAudioSource::Unavailable(
                    "This desktop was started without sound (PulseAudio or ffmpeg with pulse and libopus is missing in the VM).".into(),
                ));
            }
            return Some(DesktopAudioSource::Pulse { pulse_socket_path: self.layout(&desk).pulse_socket, spawn });
        }
        if !audio {
            return Some(DesktopAudioSource::Unavailable(
                "This desktop was started without sound (PulseAudio or ffmpeg with pulse and libopus is missing).".into(),
            ));
        }
        Some(DesktopAudioSource::Pulse { pulse_socket_path: self.layout(&desk).pulse_socket, spawn: None })
    }

    // Lifecycle

    /// Create a desktop and start its host; resolves once it is running or has failed (status `error`, with the tail of host.log).
    /// `created` goes out first, while it is still `starting`, so every client opens the tab at once.
    ///
    /// boxes: in a VM whose desktop stack is incomplete, the missing packages are installed first while the tab shows `starting` with the
    /// install's progress (`status_detail`); an install that cannot happen drops the tab again and fails with 409 DESKTOP_UNAVAILABLE and its
    /// hint.
    pub async fn create(&self, input: CreateDesktopInput) -> Result<DesktopSummary> {
        let this = self.rc();
        rt::spawn(async move { this.create_now(input).await }).await
    }
    async fn create_now(self: &Rc<Self>, input: CreateDesktopInput) -> Result<DesktopSummary> {
        let box_id = input.box_id;
        let machine = match &box_id {
            None => self.local.clone() as Rc<dyn DesktopHost>,
            Some(box_id) => self.box_host(box_id)?,
        };
        let host = match &box_id {
            None => (self.options.host_status)().await?,
            Some(box_id) => self.box_host_status(box_id).await?,
        };
        if box_id.is_none() && !host.available {
            return Err(unavailable(&host, "on the server").into());
        }
        self.require_writable()?;
        let id = self.new_id();
        let dir = machine.desktop_dir(&id);
        let video = match input.video {
            Some(video) => video,
            None => self.default_video().await,
        };
        let siblings = self.runtimes().into_iter().filter(|desk| desk.record.borrow().project_path == input.project_path);
        let order = siblings.fold(0.0, |max, desk| num::max(max, desk.record.borrow().order + 1.0));
        let title = input.title.as_deref().map(str16::trim).filter(|title| !title.is_empty()).unwrap_or("Desktop");
        let size = input.size.unwrap_or(RequestedDesktopSize { width: DESKTOP_DEFAULT_SIZE.width as f64, height: DESKTOP_DEFAULT_SIZE.height as f64 });
        let created_at = self.now_iso()?;
        let render_threads = clamp_threads(input.render_threads.unwrap_or(DESKTOP_DEFAULT_RENDER_THREADS), machine.parallelism());
        let socket_dir = machine.socket_fallback(&dir, &id).await?;
        let record: DesktopRecord = DESKTOP_RECORD_SCHEMA.parse_as(&json!({
            "id": id,
            "projectPath": input.project_path,
            "projectRealPath": input.project_real_path,
            "title": title,
            "order": json::number(order),
            "createdAt": created_at,
            "display": null,
            "size": { "width": json::number(size.width), "height": json::number(size.height) },
            "renderThreads": render_threads,
            "socketDir": socket_dir,
            "apps": [],
            // Whether this host runs PulseAudio.
            "audio": host.audio_available,
            "box": box_id.as_ref().map(|box_id| json!({ "id": box_id, "dir": dir })),
            "video": video,
        }))?;
        let desk = Runtime::new(record);
        desk.status.set(DesktopStatus::Starting);
        self.desktops.borrow_mut().insert(id.clone(), desk.clone());
        self.persist();
        self.events.created.emit(&self.summary(&desk));
        // A stop (or close) while the VM installs bumps this: the start is then off.
        let generation = desk.generation.get();
        if let Some(box_id) = &box_id
            && needs_install(&host)
        {
            let installed = match self.install_in_box(&desk, box_id, desk.install_signal()).await {
                Ok(installed) => installed,
                Err(error) => {
                    if self.is_current(&desk) {
                        self.desktops.borrow_mut().shift_remove(&id);
                        self.persist();
                        self.events.closed.emit(&DesktopClosedPayload { id });
                    }
                    return Err(error);
                }
            };
            if let Some(host) = installed {
                desk.record.borrow_mut().audio = Some(host.audio_available);
            }
        }
        let (this, starting) = (self.clone(), desk.clone());
        self.enqueue(&desk, async move {
            // (Closed or stopped while its VM was installing.)
            if this.is_current(&starting) && starting.status.get() == DesktopStatus::Starting && starting.generation.get() == generation {
                this.start_host(&starting).await?;
            }
            Ok(())
        })
        .await?;
        if let Some(app) = input.app
            && desk.status.get() == DesktopStatus::Running
            && let Err(error) = self.launch_app(&id, app).await
        {
            self.logger.warn(&format!("Desktop {id}: first app failed to launch {error:?}"));
        }
        Ok(self.summary(&desk))
    }

    /// Stop the host and every app, keeping the record as `stopped` (the tab stays, offering Restart).
    pub async fn stop(&self, id: &str) -> Result<DesktopSummary> {
        let desk = self.must_get(id)?;
        // Before the queue, where a restart may be waiting for the install (a stop out of reach is refused below).
        if self.connected_host_of(&desk).is_some() {
            desk.give_up_install();
        }
        let (this, stopping) = (self.rc(), desk.clone());
        self.enqueue(&desk, async move {
            if !this.is_current(&stopping) {
                return Ok(());
            }
            // A VM desktop is stopped in its VM, so the VM must be reachable (close works without).
            this.reachable(&stopping)?;
            this.teardown(&stopping).await?;
            stopping.status.set(DesktopStatus::Stopped);
            stopping.set_error(None);
            this.persist();
            this.emit_updated(&stopping);
            Ok(())
        })
        .await?;
        Ok(self.summary(&desk))
    }

    /// Start a new host for a stopped (or failed) desktop, same record and size; apps are not relaunched.
    pub async fn restart(&self, id: &str) -> Result<DesktopSummary> {
        let desk = self.must_get(id)?;
        let (this, starting) = (self.rc(), desk.clone());
        self.enqueue(&desk, async move {
            if !this.is_current(&starting) {
                return Ok(());
            }
            if !matches!(starting.status.get(), DesktopStatus::Stopped | DesktopStatus::Error) {
                return Err(DesktopError::new(409, "DESKTOP_NOT_STOPPED", "Only a stopped desktop can be restarted.").into());
            }
            if let Some(box_id) = starting.box_id() {
                return this.restart_in_box(&starting, &box_id).await;
            }
            let host = (this.options.host_status)().await?;
            if !host.available {
                return Err(unavailable(&host, "on the server").into());
            }
            this.require_writable()?;
            starting.record.borrow_mut().audio = Some(host.audio_available);
            starting.status.set(DesktopStatus::Starting);
            starting.set_error(None);
            this.emit_updated(&starting);
            this.start_host(&starting).await
        })
        .await?;
        Ok(self.summary(&desk))
    }

    /// Switch the video backend (PATCH): only the stream changes. A running voxl is stopped for `rfb`; for `voxl` the stream becomes available
    /// and voxl starts with its first viewer. The desktop and its apps keep running. `voxl` on a voxl desktop whose stream is `unavailable`
    /// looks for voxl again at once (also after the streams stopped retrying a crashing one).
    pub async fn update(&self, id: &str, request: UpdateDesktopRequest) -> Result<DesktopSummary> {
        let desk = self.must_get(id)?;
        let (this, changing, id) = (self.rc(), desk.clone(), id.to_owned());
        self.enqueue(&desk, async move {
            let Some(video) = request.video.filter(|_| this.is_current(&changing)) else { return Ok(()) };
            if video == video_of(&changing) {
                if video == DesktopVideoBackend::Voxl && this.voxl.state(&id).is_some_and(|stream| stream.state == DesktopVoxlStreamState::Unavailable) {
                    this.attach_voxl(&changing, VoxlAttachOptions::default());
                }
                return Ok(());
            }
            this.require_writable()?;
            changing.record.borrow_mut().video = Some(video.as_str().into());
            this.persist();
            if video == DesktopVideoBackend::Voxl {
                this.attach_voxl(&changing, VoxlAttachOptions::default());
            } else {
                this.voxl.detach(&id, VoxlDetachOptions { kill: true }).await?;
            }
            this.emit_updated(&changing);
            Ok(())
        })
        .await?;
        Ok(self.summary(&desk))
    }

    /// A new desktop's backend when the request names none: voxl where the host has a working one.
    async fn default_video(&self) -> DesktopVideoBackend {
        match &self.options.voxl_status {
            Some(status) if status().await.is_ok_and(|voxl| voxl.available) => DesktopVideoBackend::Voxl,
            _ => DesktopVideoBackend::Rfb,
        }
    }

    /// boxes: `restart` of a VM desktop: installs what its VM is missing first (as `create` does), then starts the host there. An install that
    /// cannot happen leaves it `error` with the reason and fails with 409.
    async fn restart_in_box(self: &Rc<Self>, desk: &Rc<Runtime>, box_id: &str) -> Result<()> {
        self.reachable(desk)?;
        self.require_writable()?;
        let signal = desk.install_signal();
        let mut host = self.box_host_status(box_id).await?;
        desk.status.set(DesktopStatus::Starting);
        desk.set_error(None);
        self.emit_updated(desk);
        if needs_install(&host) {
            host = match self.install_in_box(desk, box_id, signal).await {
                Ok(Some(host)) => host,
                Ok(None) => {
                    desk.status.set(DesktopStatus::Stopped);
                    self.emit_updated(desk);
                    return Ok(());
                }
                Err(error) => {
                    let hint = error.downcast_ref::<DesktopError>().and_then(|refused| refused.hint.as_deref()).filter(|hint| !hint.is_empty());
                    let hint = hint.map(|hint| format!("\n{hint}")).unwrap_or_default();
                    desk.status.set(DesktopStatus::Error);
                    desk.set_error(Some(format!("{}{hint}", error.message())));
                    self.emit_updated(desk);
                    return Err(error);
                }
            };
        }
        desk.record.borrow_mut().audio = Some(host.audio_available);
        self.start_host(desk).await
    }

    /// boxes: install the VM's missing desktop packages for a `starting` desktop, its progress in `status_detail` (coalesced updates). Resolves
    /// with the VM's status once complete, with `None` when a stop or a close gave it up (`signal`); fails with a [`DesktopError`] when the VM
    /// cannot get them.
    async fn install_in_box(self: &Rc<Self>, desk: &Rc<Runtime>, box_id: &str, signal: AbortSignal) -> Result<Option<DesktopHostStatus>> {
        let boxes = self.require_boxes()?;
        desk.set_status_detail(Some("Checking the desktop packages in the VM…".into()));
        self.emit_updated(desk);
        let (this, installing) = (self.this.clone(), desk.clone());
        let on_progress = move |line: &str| {
            let detail = str16::slice(str16::trim(line), 0, MAX_STATUS_DETAIL).into_owned();
            if detail.is_empty() {
                return;
            }
            installing.set_status_detail(Some(detail));
            if installing.progress_timer.borrow().is_some() {
                return;
            }
            let (this, desk) = (this.clone(), installing.clone());
            let timer = set_timeout(PROGRESS_EMIT_MS, move || {
                desk.progress_timer.take();
                if desk.status.get() == DesktopStatus::Starting
                    && let Some(this) = this.upgrade()
                {
                    this.emit_updated(&desk);
                }
            });
            installing.progress_timer.replace(Some(timer.unref()));
        };
        let host = boxes.ensure(box_id, Rc::new(on_progress), Some(signal.clone())).await;
        let host = host.and_then(|host| if host.available { Ok(Some(host)) } else { Err(unavailable(&host, "in the VM").into()) });
        desk.clear_progress_timer();
        desk.set_status_detail(None);
        if host.is_err() && signal.aborted() { Ok(None) } else { host }
    }

    /// Stop everything and drop the record and its directory (tab close, project delete).
    pub async fn close(&self, id: &str) -> Result<()> {
        let desk = self.must_get(id)?;
        desk.give_up_install();
        let (this, closing, id) = (self.rc(), desk.clone(), id.to_owned());
        self.enqueue(&desk, async move {
            if !this.is_current(&closing) {
                return Ok(());
            }
            this.teardown(&closing).await?;
            this.voxl.detach(&id, VoxlDetachOptions::default()).await?;
            this.desktops.borrow_mut().shift_remove(&id);
            this.persist();
            this.automation.forget(&id).await;
            this.events.closed.emit(&DesktopClosedPayload { id });
            Ok(())
        })
        .await
    }

    /// Close every desktop of `path` or of any project under it (project, workspace and fs deletes). A desktop that fails to close is logged.
    pub async fn close_for_project(&self, path: &str) {
        let prefix = if path.ends_with('/') { path.to_owned() } else { format!("{path}/") };
        let doomed = self.runtimes().into_iter().filter(|desk| {
            let record = desk.record.borrow();
            [real_project_path(&record), &record.project_path].iter().any(|candidate| *candidate == path || candidate.starts_with(&prefix))
        });
        let doomed: Vec<_> = doomed.map(|desk| desk.id()).collect();
        let this = self.rc();
        // Every one of them is closed, also when the caller goes away meanwhile.
        rt::spawn(async move {
            for id in doomed {
                if let Err(error) = this.close(&id).await {
                    this.logger.error(&format!("Failed to close desktop {id} {error:?}"));
                }
            }
        })
        .await;
    }

    // Apps and windows

    /// Launch an app into a running desktop; it is `starting` until app-run.sh records its pgid.
    pub async fn launch_app(&self, id: &str, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        let desk = self.must_get(id)?;
        let (this, launching, id) = (self.rc(), desk.clone(), id.to_owned());
        self.enqueue(&desk, async move { this.launch_app_now(&launching, id, input).await }).await
    }
    async fn launch_app_now(self: &Rc<Self>, desk: &Rc<Runtime>, id: String, input: LaunchAppInput) -> Result<DesktopAppSummary> {
        let display = desk.record.borrow().display.filter(|_| self.is_current(desk) && desk.status.get() == DesktopStatus::Running);
        let Some(display) = display else { return Err(not_running().into()) };
        let machine = self.reachable(desk)?;
        self.require_writable()?;
        let layout = self.layout(desk);
        let app = DesktopAppRecord {
            id: new_app_id(desk),
            desktop_id: id.clone(),
            command: input.command.clone(),
            cwd: input.cwd.clone(),
            env: input.env.clone(),
            status: DesktopAppRecordStatus::Starting,
            exit_code: None,
            pgid: None,
            started_at: self.now_iso()?,
            exited_at: None,
            extra: Default::default(),
        };
        // The machine's base env, the desktop wiring and the GL rules, the user's variables last (and, on this machine, the plugins'
        // NODE_OPTIONS preload).
        let render_threads = desk.record.borrow().render_threads;
        let env = machine.app_env(DesktopAppEnvOptions { layout: layout.clone(), display, render_threads, user: input.env.clone() }).await?;
        let scripts = machine.scripts().await?;
        let env_file = app_file(&layout, &app.id, AppFileExt::Env);
        machine.write_file(&env_file, app_env_file_content(&env, &input.cwd, &input.command).as_bytes(), 0o600).await?;
        desk.record.borrow_mut().apps.push(app.clone());
        self.prune_apps(desk);
        let project = real_project_path(&desk.record.borrow()).to_owned();
        self.remember_launch(&project, &input)?;
        self.persist();
        self.emit_updated(desk);
        let window = NewServiceWindowOptions {
            session: desktop_session_name(&id),
            name: app_window_name(&app.id),
            cwd: layout.dir.clone(),
            env: Env::new(),
            bin: "/bin/sh".into(),
            args: vec![scripts.app, layout.dir, app.id.clone()],
        };
        if let Err(error) = machine.tmux().new_service_window(window).await {
            let _ = machine.rm(&env_file, DesktopRmOptions::default()).await;
            let exited_at = self.now_iso()?;
            desk.edit_app(&app.id, |app| {
                app.status = DesktopAppRecordStatus::Exited;
                app.exited_at = Some(exited_at);
            });
            self.persist();
            self.emit_updated(desk);
            return Err(DesktopError::new(500, "DESKTOP_LAUNCH_FAILED", format!("Could not launch the app: {}", error.message())).into());
        }
        // The pgid file may already be there (the watcher then saw it before the app was recorded as ours).
        self.sync_apps(desk);
        Ok(app_summary(&desk.app(&app.id).unwrap_or(app)))
    }

    /// SIGTERM the app's process group (SIGKILL with `force`, or 5 s later if it is still alive).
    pub fn stop_app(&self, id: &str, app_id: &str, force: bool) -> Result<()> {
        let desk = self.must_get(id)?;
        let Some(app) = desk.app(app_id) else { return Err(app_not_found().into()) };
        if app.status == DesktopAppRecordStatus::Exited {
            return Ok(());
        }
        self.reachable(&desk)?;
        if app.pgid.is_none() {
            // Not started yet: applied the moment its pgid appears.
            let mut pending = desk.pending_stops.borrow_mut();
            let force = force || pending.get(app_id).copied().unwrap_or(false);
            pending.insert(app_id.to_owned(), force);
            return Ok(());
        }
        self.signal_app(&desk, &app, force);
        Ok(())
    }

    /// Activate, maximize (toggle) or close a window.
    pub async fn window_action(&self, id: &str, window_id: &str, action: DesktopWindowAction) -> Result<()> {
        let desk = self.must_get(id)?;
        let tracker = desk.tracker.borrow().clone();
        let Some(tracker) = tracker.filter(|_| desk.status.get() == DesktopStatus::Running) else { return Err(not_running().into()) };
        tracker.action(window_id, action).await.map_err(|error| match error.is::<DesktopWindowNotFoundError>() {
            true => DesktopError::new(404, "DESKTOP_WINDOW_NOT_FOUND", "No such window in this desktop.").into(),
            false => error,
        })
    }

    // Automation, control and the action log (automation_service.rs)

    /// Run one automation action (`request`: a `DesktopActionRequest`, validated here) on a running desktop. 409 DESKTOP_CONTROLLED_BY_USER
    /// for input while the user controls it, DESKTOP_RESIZED, DESKTOP_NOT_RUNNING; 400 INVALID_ARGUMENT; 404 for an unknown desktop or
    /// screenshot.
    pub async fn run_action(&self, id: &str, request: &Value, signal: Option<AbortSignal>) -> Result<DesktopActionResponse> {
        self.must_get(id)?;
        self.automation.run(id, request, signal).await
    }

    /// `User` takes over, `Agent` gives back (to the last agent; none: clears), `None` clears; the summary.
    pub fn set_control(&self, id: &str, controller: Option<DesktopController>) -> Result<DesktopSummary> {
        let desk = self.must_get(id)?;
        self.automation.set_control(id, controller);
        Ok(self.summary(&desk))
    }

    /// The last automation actions, oldest first.
    pub fn action_log(&self, id: &str) -> Result<DesktopActionLogResponse> {
        self.must_get(id)?;
        Ok(DesktopActionLogResponse { entries: self.automation.entries(id) })
    }

    /// A kept automation screenshot's bytes (404 when there is no such desktop or screenshot).
    pub async fn screenshot(&self, id: &str, screenshot_id: &str) -> Result<DesktopScreenshotImage> {
        self.must_get(id)?;
        self.automation.screenshot(id, screenshot_id).await
    }

    /// How the automation engine reaches a running desktop's display, as the window tracker does: this machine's X socket and authority file,
    /// or a VM's through its box link.
    fn automation_target(&self, desk: &Rc<Runtime>) -> Result<DesktopAutomationTarget> {
        let display = desk.record.borrow().display.filter(|_| desk.status.get() == DesktopStatus::Running && !desk.link_down.get());
        let Some(display) = display else { return Err(not_running().into()) };
        let machine = self.reachable(desk)?;
        let xauthority_path = self.layout(desk).xauthority;
        let options = DesktopWindowTrackerOptions { display, xauthority_path: xauthority_path.clone(), app_for_pgid: Rc::new(|_| None), remote: None };
        Ok(match machine.tracker_options(options).remote {
            Some(remote) => {
                let authority = remote.clone();
                DesktopAutomationTarget {
                    display,
                    connect: Rc::new(move || {
                        let remote = remote.clone();
                        Box::pin(async move { remote.connect().await })
                    }),
                    read_authority: Rc::new(move || {
                        let remote = authority.clone();
                        Box::pin(async move { remote.read_authority().await })
                    }),
                }
            }
            None => DesktopAutomationTarget {
                display,
                connect: Rc::new(move || Box::pin(async move { Ok(rt::net::connect(x11_socket_path(display)).into()) })),
                read_authority: Rc::new(move || {
                    let path = xauthority_path.clone();
                    Box::pin(async move { rt::fs::read_file(&path).await })
                }),
            },
        })
    }

    // Boot and shutdown

    /// Boot reconciliation: a desktop whose session is live with `ready` and without `host.exit` is running again (watchers and window
    /// tracker reconnected); every other one is stopped. A live `orqsvc-desktop-*` session no record claims is killed, but only when the index
    /// loaded cleanly, never on an unreadable one.
    ///
    /// boxes: this machine's desktops are reconciled here; a VM desktop against its VM once that is connected (now, or when it connects).
    pub async fn reattach(&self) -> Result<()> {
        let this = self.rc();
        rt::spawn(async move {
            let local = this.runtimes().iter().filter(|desk| desk.box_id().is_none()).map(ReconcileTarget::of).collect();
            this.reconcile_on(this.local.clone(), local).await?;
            let box_ids: IndexSet<String> = this.runtimes().iter().filter_map(|desk| desk.box_id()).collect();
            for box_id in &box_ids {
                this.box_changed(box_id);
            }
            Ok(())
        })
        .await
    }

    /// Reconcile `targets` against their machine's tmux and files, and reap that machine's unclaimed desktop sessions. On this machine
    /// (boot) the outcome is applied at once. In a box (when it connects) a read that fails (the link dropped again) changes nothing (the next
    /// connect retries), and each desktop's outcome is applied in its queue. The desktops an operation (a start, a stop)
    /// ran on meanwhile are left as they are and returned: they have to be read again.
    async fn reconcile_on(self: &Rc<Self>, machine: Rc<dyn DesktopHost>, targets: Vec<ReconcileTarget>) -> Result<Vec<ReconcileTarget>> {
        let in_box = machine.box_id().is_some();
        let box_id = machine.box_id().unwrap_or("null").to_owned();
        let runtimes: Vec<_> = targets.iter().map(|target| target.desk.clone()).collect();
        let mut targets: HashMap<String, ReconcileTarget> = targets.into_iter().map(|target| (target.desk.id(), target)).collect();
        let mut overtaken = Vec::new();
        let listed = async {
            let live_sessions = machine.tmux().list_service_sessions(DESKTOP_SESSION_PREFIX).await?;
            let mut windows_by_session = IndexMap::new();
            for session in &live_sessions {
                let windows = machine.tmux().list_service_windows(session).await?;
                windows_by_session.insert(session.clone(), windows.into_iter().map(|window| window.name).collect::<Vec<_>>());
            }
            Ok::<_, Error>((live_sessions, windows_by_session))
        };
        let (live_sessions, windows_by_session) = match listed.await {
            Ok(listed) => listed,
            Err(error) if in_box => {
                self.logger.warn(&format!("Desktops in box {box_id}: reattach deferred, its tmux could not be listed {error:?}"));
                return Ok(overtaken);
            }
            Err(error) => {
                // tmux could not be read: reconciling now would stop live desktops and kill their apps. Leave every process alone; the desktops
                // show as unknown-stopped.
                self.logger.error(&format!("Desktop reattach skipped: tmux could not be listed {error:?}"));
                for desk in &runtimes {
                    desk.status.set(DesktopStatus::Error);
                    desk.set_error(Some("Could not reach tmux at startup; restart the daemon to reattach this desktop.".into()));
                    self.emit_updated(desk);
                }
                return Ok(overtaken);
            }
        };
        let read = async {
            let mut ready_files = IndexMap::new();
            let mut host_exit_files = IndexSet::new();
            let mut app_exit_files = IndexMap::new();
            for desk in &runtimes {
                let (id, layout) = (desk.id(), self.layout(desk));
                // In a box a failed read must not read as "no file": it would stop a live desktop.
                let display = if in_box { parse_int_text(machine.read_text(&layout.ready).await?.as_deref()) } else { read_int(&machine, &layout.ready).await };
                if let Some(display) = display {
                    ready_files.insert(id.clone(), display);
                }
                if machine.exists(&layout.host_exit).await? {
                    host_exit_files.insert(id.clone());
                }
                app_exit_files.insert(id, read_exit_files(&machine, &layout, in_box).await?);
            }
            Ok::<_, Error>((ready_files, host_exit_files, app_exit_files))
        };
        let (ready_files, host_exit_files, app_exit_files) = match read.await {
            Ok(read) => read,
            Err(error) => {
                // Only a box's reads fail.
                self.logger.warn(&format!("Desktops in box {box_id}: reattach deferred, the VM could not be read {error:?}"));
                return Ok(overtaken);
            }
        };
        let result = reconcile(&ReconcileInput {
            records: runtimes.iter().map(|desk| desk.record.borrow().clone()).collect(),
            live_sessions,
            windows_by_session,
            ready_files,
            host_exit_files,
            app_exit_files,
            index_loaded: self.store.loaded(),
            // Every desktop of this daemon claims its session name, wherever it runs.
            claimed_ids: self.store.rejected_ids().into_iter().chain(self.desktops.borrow().keys().cloned()).collect(),
        });

        for session in &result.reap {
            let place = if in_box { format!(" in box {box_id}") } else { String::new() };
            self.logger.warn(&format!("Reaping desktop session {session}{place}: no desktop record claims it."));
            if in_box {
                self.reap_in_box(&machine, session).await?;
            } else {
                machine.tmux().kill_service_session(session).await?;
            }
        }
        let now = self.now_iso()?;
        for reconciled in result.desktops {
            let Some(ReconcileTarget { desk, generation, known_apps }) = targets.remove(&reconciled.id).filter(|target| self.is_current(&target.desk)) else {
                continue;
            };
            if !in_box {
                self.apply_reconciled(&machine, &desk, &reconciled, &now).await?;
                continue;
            }
            let (this, machine, applying, now) = (self.clone(), machine.clone(), desk.clone(), now.clone());
            let applied = self.enqueue(&desk, async move {
                if this.stopped.get() || !this.is_current(&applying) || !machine.connected() {
                    return Ok(None);
                }
                if applying.generation.get() != generation {
                    // (Taken here, in the desktop's queue: no launch is halfway.)
                    return Ok(Some(ReconcileTarget::of(&applying)));
                }
                let mut outcome = reconciled;
                outcome.apps.retain(|app| known_apps.contains(&app.id));
                if applying.awaiting_box.get() {
                    this.apply_reconciled(&machine, &applying, &outcome, &now).await?;
                } else {
                    this.apply_reconnected(&machine, &applying, &outcome, &now).await?;
                }
                applying.awaiting_box.set(false);
                applying.reconcile_pending.set(false);
                applying.link_down.set(false);
                applying.set_status_detail(None);
                this.persist();
                this.emit_updated(&applying);
                Ok(None)
            });
            match applied.await {
                Ok(again) => overtaken.extend(again),
                Err(error) => self.logger.warn(&format!("Desktop {}: reattach in its VM failed {error:?}", desk.id())),
            }
        }
        if in_box {
            return Ok(overtaken);
        }
        self.persist();
        for desk in &runtimes {
            self.emit_updated(desk);
        }
        Ok(overtaken)
    }

    /// boxes: a VM desktop's reconciled state after its VM was out of sight (the link dropped, a kill could not reach it). A running one that
    /// still runs there carries on (watched and tracked again); one whose processes are gone (the VM restarted, they were killed) ends stopped,
    /// saying so. A stopped or failed one with leftovers there (a host that came up after its start timed out, a stop that lost the link) has
    /// them killed, and stays as it is.
    async fn apply_reconnected(self: &Rc<Self>, machine: &Rc<dyn DesktopHost>, desk: &Rc<Runtime>, reconciled: &ReconciledDesktop, now: &str) -> Result<()> {
        match desk.status.get() {
            // Starting (its VM installing): the create that is installing it decides what comes next.
            DesktopStatus::Starting => return Ok(()),
            DesktopStatus::Stopped | DesktopStatus::Error => {
                if reconciled.status != ReconciledDesktopStatus::Running && !reconciled.kill_session {
                    return Ok(());
                }
                let layout = self.layout(desk);
                for outcome in &reconciled.apps {
                    if outcome.status != ReconciledAppStatus::Running {
                        continue;
                    }
                    let pgid = match desk.app(&outcome.id).and_then(|app| app.pgid) {
                        Some(pgid) => Some(pgid),
                        None => read_int(machine, &app_file(&layout, &outcome.id, AppFileExt::Pgid)).await,
                    };
                    if let Some(pgid) = pgid {
                        machine.signal_group(pgid, SIGKILL, Some(app_owner(&layout))).await?;
                    }
                }
                return self.kill_host(desk).await;
            }
            DesktopStatus::Running => {}
        }
        self.apply_reconciled(machine, desk, reconciled, now).await?;
        // Running here: still running there, or its processes are gone.
        if reconciled.status == ReconciledDesktopStatus::Running {
            return Ok(());
        }
        self.let_go(desk);
        self.voxl.detach(&desk.id(), VoxlDetachOptions::default()).detach();
        self.stop_audio(desk);
        desk.set_error(Some("The desktop's processes in the VM ended while the VM was out of reach (did it restart?).".into()));
        self.clear_windows(desk);
        self.emit_no_windows(desk);
        Ok(())
    }

    /// One desktop's reconciled state, applied: apps, then running (watched, tracked) or stopped.
    async fn apply_reconciled(self: &Rc<Self>, machine: &Rc<dyn DesktopHost>, desk: &Rc<Runtime>, reconciled: &ReconciledDesktop, now: &str) -> Result<()> {
        let layout = self.layout(desk);
        for outcome in &reconciled.apps {
            let Some(app) = desk.app(&outcome.id) else { continue };
            if outcome.status == ReconciledAppStatus::Exited {
                let was_live = app.status != DesktopAppRecordStatus::Exited;
                if let Some(pgid) = app.pgid.filter(|_| was_live && reconciled.status == ReconciledDesktopStatus::Stopped) {
                    // The host died while the daemon was away; its apps' groups may outlive it. Kill only a group whose leader still carries
                    // this desktop's X authority path.
                    if machine.leader_belongs_to(pgid, &layout.xauthority).await? {
                        machine.signal_group(pgid, SIGKILL, Some(app_owner(&layout))).await?;
                    }
                }
                desk.edit_app(&outcome.id, |app| {
                    app.status = DesktopAppRecordStatus::Exited;
                    app.exit_code = outcome.exit_code;
                    app.exited_at.get_or_insert_with(|| now.to_owned());
                });
            } else {
                let pgid = match app.pgid {
                    Some(pgid) => Some(pgid),
                    None => read_int(machine, &app_file(&layout, &app.id, AppFileExt::Pgid)).await,
                };
                desk.edit_app(&outcome.id, |app| {
                    app.pgid = pgid;
                    app.status = if pgid.is_none() { DesktopAppRecordStatus::Starting } else { DesktopAppRecordStatus::Running };
                });
            }
        }
        if reconciled.status == ReconciledDesktopStatus::Running {
            desk.bump_generation();
            desk.status.set(DesktopStatus::Running);
            desk.record.borrow_mut().display = reconciled.display;
            self.watch(desk);
            self.start_tracker(desk).await;
            self.sync_apps(desk);
            self.attach_voxl(desk, VoxlAttachOptions { adopt: true });
        } else {
            desk.status.set(DesktopStatus::Stopped);
            desk.record.borrow_mut().display = None;
            if reconciled.kill_session {
                self.kill_host(desk).await?;
            }
        }
        Ok(())
    }

    /// boxes: take down a desktop session in a box that no record claims (a tab closed while its VM was unreachable): the app groups still
    /// carrying its authority path (out of the session's reach), the session and its host's group, then its directories.
    async fn reap_in_box(&self, machine: &Rc<dyn DesktopHost>, session: &str) -> Result<()> {
        let id = session.strip_prefix(DESKTOP_SESSION_PREFIX).unwrap_or(session);
        let dir = machine.desktop_dir(id);
        let socket_dir = machine.socket_fallback(&dir, id).await?;
        let layout = desktop_layout(&dir, socket_dir.as_deref());
        let reaped = async {
            for name in machine.readdir(&layout.apps_dir).await? {
                let Some(app_id) = name.strip_suffix(".pgid") else { continue };
                if let Some(pgid) = read_int(machine, &app_file(&layout, app_id, AppFileExt::Pgid)).await {
                    machine.signal_group(pgid, SIGKILL, Some(app_owner(&layout))).await?;
                }
            }
            let windows = machine.tmux().list_service_windows(session).await.unwrap_or_default();
            let host_window = windows.into_iter().find(|window| window.name == DESKTOP_HOST_WINDOW);
            machine.tmux().kill_service_session(session).await?;
            if let Some(host_window) = host_window {
                self.wait_for_file(machine, &layout.dir, &layout.host_exit, self.stop_grace_ms).await;
                machine.signal_group(host_window.pane_pid, SIGKILL, Some(host_owner(&layout))).await?;
            }
            remove_dirs(machine, &layout).await
        };
        if let Err(error) = reaped.await {
            self.logger.warn(&format!("Reaping desktop session {session} in box {} failed {error:?}", machine.box_id().unwrap_or("null")));
        }
        Ok(())
    }

    /// Daemon shutdown: close watchers, trackers and timers only. The desktops keep running in tmux; the next boot reattaches them.
    pub async fn shutdown(&self) {
        self.stopped.set(true);
        let subscription = self.boxes_subscription.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
        // Held buttons released and borrowed keycodes restored before the daemon exits (bounded).
        self.automation.shutdown().await;
        self.voxl.shutdown();
        for desk in self.runtimes() {
            self.unwatch(&desk);
            self.stop_tracker(&desk);
            desk.clear_kill_timers();
            desk.clear_progress_timer();
        }
        self.store.flush().await;
    }

    /// Resolves once every queued index write has run (tests, shutdown).
    pub fn flush(&self) -> Promise<()> {
        self.store.flush()
    }

    // Host

    /// Prepare the dir, open the service session, wait for `ready`. A host that does not start is no error here: the desktop
    /// is then `error`.
    async fn start_host(self: &Rc<Self>, desk: &Rc<Runtime>) -> Result<()> {
        desk.bump_generation();
        let generation = desk.generation.get();
        let layout = self.layout(desk);
        let session = desktop_session_name(&desk.id());
        let host = self.host_of(desk);
        let open = async {
            let Some(machine) = host.as_ref().filter(|machine| machine.connected()) else {
                return Err(Error::new(if host.is_some() { "the VM is not connected" } else { "its VM is gone" }));
            };
            let scripts = machine.scripts().await?;
            // The socket fallback lives in the shared tmp dir under a recorded name: refuse one someone else created (or a symlink) rather than
            // put our sockets in it.
            let dirs: IndexSet<&String> = [&layout.dir, &layout.socket_dir, &layout.pulse_dir, &layout.run_dir, &layout.apps_dir].into();
            machine.prepare_dirs(&dirs.into_iter().cloned().collect::<Vec<_>>()).await?;
            machine.rm(&layout.ready, DesktopRmOptions::default()).await?;
            machine.rm(&layout.host_exit, DesktopRmOptions::default()).await?;
            // A fresh authority file: removed first, so the new one is created 0600.
            machine.rm(&layout.xauthority, DesktopRmOptions::default()).await?;
            machine.write_file(&layout.xauthority, &new_xauthority(), 0o600).await?;
            machine.write_file(&layout.default_pa, default_pa_content(&layout).as_bytes(), 0o600).await?;
            machine.write_file(&layout.client_conf, CLIENT_CONF_CONTENT.as_bytes(), 0o600).await?;
            // A session left over from an earlier host (a failed start) must not collide.
            machine.tmux().kill_service_session(&session).await?;
            let (size, audio) = {
                let record = desk.record.borrow();
                (record.size, record.audio == Some(true))
            };
            let options = NewServiceSessionOptions {
                name: session.clone(),
                window_name: Some(DESKTOP_HOST_WINDOW.into()),
                cwd: layout.dir.clone(),
                env: Env::new(),
                bin: "/bin/sh".into(),
                args: host_script_args(&layout, &size, audio, Some(&scripts.host)),
            };
            machine.tmux().new_service_session(options).await?;
            Ok(machine.clone())
        };
        let machine = match open.await {
            Ok(machine) => machine,
            Err(error) => {
                self.fail_start(desk, &format!("Could not start the desktop host: {}", error.message())).await;
                return Ok(());
            }
        };

        let (watched, ready, host_exit) = (machine.clone(), layout.ready.clone(), layout.host_exit.clone());
        let settled = wait_for(
            &machine,
            &layout.dir,
            Rc::new(move || {
                let (machine, ready, host_exit) = (watched.clone(), ready.clone(), host_exit.clone());
                Box::pin(async move { Ok(exists(&machine, &ready).await || exists(&machine, &host_exit).await) })
            }),
            self.ready_timeout_ms,
        )
        .await;
        if generation != desk.generation.get() || !self.is_current(desk) {
            return Ok(());
        }
        let display = if settled && !exists(&machine, &layout.host_exit).await { read_int(&machine, &layout.ready).await } else { None };
        let Some(display) = display else {
            let reason = if exists(&machine, &layout.host_exit).await {
                "The desktop host exited while starting.".to_owned()
            } else {
                format!("The desktop did not start within {} s.", num::round_i64(self.ready_timeout_ms as f64 / 1000.0))
            };
            self.kill_host(desk).await?;
            self.fail_start(desk, &reason).await;
            return Ok(());
        };
        // What a reconcile read before the host was up says nothing about it.
        desk.bump_generation();
        desk.record.borrow_mut().display = Some(display);
        desk.status.set(DesktopStatus::Running);
        self.watch(desk);
        self.start_tracker(desk).await;
        // The host script writes `ready` just before it starts Openbox, and a window opened while Openbox starts may never be managed (no
        // title bar, not in the list): the desktop is said to run, and its first app starts (this step holds the desktop's queue), once the
        // window manager answers, or it takes too long.
        let tracker = desk.tracker.borrow().clone();
        if let Some(tracker) = tracker {
            let _ = rt::time::timeout(WINDOW_MANAGER_TIMEOUT_MS, tracker.window_manager()).await;
        }
        self.persist();
        self.emit_updated(desk);
        self.attach_voxl(desk, VoxlAttachOptions::default());
        Ok(())
    }

    /// A running `voxl` desktop's stream: its machine's voxl is looked for (it starts with the first viewer).
    fn attach_voxl(&self, desk: &Rc<Runtime>, options: VoxlAttachOptions) {
        let display = desk.record.borrow().display;
        if video_of(desk) != DesktopVideoBackend::Voxl || desk.status.get() != DesktopStatus::Running || self.stopped.get() {
            return;
        }
        let (Some(machine), Some(display)) = (self.host_of(desk), display) else { return };
        let id = desk.id();
        let session = desktop_session_name(&id);
        self.voxl.attach(VoxlDesktop { id, machine, layout: self.layout(desk), display, session }, options).detach();
    }

    async fn fail_start(&self, desk: &Rc<Runtime>, reason: &str) {
        let tail = tail_of(self.host_of(desk), &self.layout(desk).host_log, HOST_LOG_ERROR_TAIL_BYTES).await;
        let tail = str16::trim(&tail);
        desk.status.set(DesktopStatus::Error);
        desk.set_error(Some(if tail.is_empty() { reason.to_owned() } else { format!("{reason}\n{tail}") }));
        desk.record.borrow_mut().display = None;
        self.persist();
        self.emit_updated(desk);
    }

    /// Kill the service session and wait (bounded) for the host's trap to record `host.exit` (by then it has TERMed and reaped its children),
    /// then SIGKILL whatever is left of its process group (the pane pid leads it). A VM that cannot be reached (now, or any more by the end) is
    /// marked for the next connect, which kills what is left there.
    async fn kill_host(&self, desk: &Rc<Runtime>) -> Result<()> {
        let Some(machine) = self.host_of(desk) else { return Ok(()) };
        if !machine.connected() {
            desk.reconcile_pending.set(true);
            return Ok(());
        }
        let session = desktop_session_name(&desk.id());
        let layout = self.layout(desk);
        let windows = machine.tmux().list_service_windows(&session).await.unwrap_or_default();
        machine.tmux().kill_service_session(&session).await?;
        if let Some(host) = windows.iter().find(|window| window.name == DESKTOP_HOST_WINDOW) {
            self.wait_for_file(&machine, &layout.dir, &layout.host_exit, self.stop_grace_ms).await;
            machine.signal_group(host.pane_pid, SIGKILL, Some(host_owner(&layout))).await?;
        }
        // voxl (its own window's group) had the session's hangup; whatever ignored it goes now.
        for window in windows.iter().filter(|window| window.name == VOXL_WINDOW) {
            machine.signal_group(window.pane_pid, SIGKILL, Some(host_owner(&layout))).await?;
        }
        if !machine.connected() {
            desk.reconcile_pending.set(true);
        }
        Ok(())
    }

    /// Take a desktop down: watchers and tracker off, every live app's group SIGKILLed and its exit awaited (app-run.sh
    /// records it once it has reaped the app), then the host, the audio encoder and the directory. Apps end `exited`. A VM desktop whose VM
    /// cannot be reached (or is gone) only has its state taken down here; the next connect reaps what is left. A directory that cannot be
    /// removed is logged: nothing runs in it any more.
    async fn teardown(&self, desk: &Rc<Runtime>) -> Result<()> {
        let id = desk.id();
        self.let_go(desk);
        // The session's end takes voxl down with it.
        self.voxl.detach(&id, VoxlDetachOptions::default()).await?;
        let layout = self.layout(desk);
        let machine = self.connected_host_of(desk);
        let live: Vec<String> = {
            let record = desk.record.borrow();
            record.apps.iter().filter(|app| app.status != DesktopAppRecordStatus::Exited).map(|app| app.id.clone()).collect()
        };
        let pgid_of = |app_id: &str| desk.app(app_id).and_then(|app| app.pgid);
        if let Some(machine) = &machine {
            for app_id in &live {
                let pgid = match pgid_of(app_id) {
                    Some(pgid) => Some(pgid),
                    None => read_int(machine, &app_file(&layout, app_id, AppFileExt::Pgid)).await,
                };
                desk.edit_app(app_id, |app| app.pgid = pgid);
                if let Some(pgid) = pgid {
                    machine.signal_group(pgid, SIGKILL, Some(app_owner(&layout))).await?;
                }
            }
            let signalled = live.iter().filter(|app_id| pgid_of(app_id).is_some());
            let exits: Rc<Vec<String>> = Rc::new(signalled.map(|app_id| app_file(&layout, app_id, AppFileExt::Exit)).collect());
            if !exits.is_empty() {
                let watched = machine.clone();
                let all_exited = Rc::new(move || {
                    let (machine, exits) = (watched.clone(), exits.clone());
                    Box::pin(async move {
                        for exit in exits.iter() {
                            if !exists(&machine, exit).await {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }) as LocalBoxFuture<'static, Result<bool>>
                });
                wait_for(machine, &layout.apps_dir, all_exited, self.stop_grace_ms).await;
            }
        }
        let exited_at = self.now_iso()?;
        for app_id in &live {
            // Read first, as `sync_apps` does: never `exited` without its code.
            let exit_code = match &machine {
                Some(machine) => read_int(machine, &app_file(&layout, app_id, AppFileExt::Exit)).await,
                None => None,
            };
            desk.edit_app(app_id, |app| {
                app.status = DesktopAppRecordStatus::Exited;
                app.exit_code = exit_code;
                app.exited_at = Some(exited_at.clone());
            });
        }
        self.kill_host(desk).await?;
        self.stop_audio(desk);
        desk.record.borrow_mut().display = None;
        self.clear_windows(desk);
        desk.link_down.set(false);
        desk.awaiting_box.set(false);
        desk.set_status_detail(None);
        self.emit_no_windows(desk);
        let Some(machine) = machine else { return Ok(()) };
        if let Err(error) = remove_dirs(&machine, &layout).await {
            let place = if machine.box_id().is_some() { " in the VM" } else { "" };
            self.logger.warn(&format!("Desktop {id}: its directory{place} could not be removed {error:?}"));
        }
        Ok(())
    }

    /// Release what the daemon holds of a desktop's host (voxl aside): watches, tracker, stop timers, pending stops.
    fn let_go(&self, desk: &Runtime) {
        desk.bump_generation();
        self.unwatch(desk);
        self.stop_tracker(desk);
        desk.clear_kill_timers();
        desk.pending_stops.borrow_mut().clear();
    }

    /// The host exited on its own (Xvnc crash, host killed): "Host exit". boxes: not while the VM's reconnect reconcile is due: a box watch
    /// checks again as soon as the link is back, and a `host.exit` its trap wrote while the VM shut down is that reconcile's to report (the VM
    /// restarted). One that could not read the VM is still due, so it runs again.
    async fn on_host_exit(self: Rc<Self>, desk: Rc<Runtime>, generation: i64) {
        let (this, ended) = (self.clone(), desk.clone());
        let handled = self.enqueue(&desk, async move {
            let desk = ended;
            if generation != desk.generation.get() || !this.is_current(&desk) || desk.status.get() != DesktopStatus::Running {
                return Ok(());
            }
            if desk.reconcile_pending.get() {
                if let Some(box_id) = desk.box_id().filter(|_| this.connected_host_of(&desk).is_some()) {
                    this.box_changed(&box_id);
                }
                return Ok(());
            }
            let id = desk.id();
            desk.bump_generation();
            this.unwatch(&desk);
            this.stop_tracker(&desk);
            this.voxl.detach(&id, VoxlDetachOptions::default()).await?;
            let layout = this.layout(&desk);
            let machine = this.host_of(&desk);
            let exited_at = this.now_iso()?;
            let mut seen = IndexSet::new();
            while let Some(app) = desk.next_app(&mut seen) {
                if app.status == DesktopAppRecordStatus::Exited {
                    continue;
                }
                // Apps run in their own groups, out of the host trap's reach. A pgid written but not yet synced is read from its file, as
                // teardown does.
                let pgid = match (app.pgid, &machine) {
                    (None, Some(machine)) => read_int(machine, &app_file(&layout, &app.id, AppFileExt::Pgid)).await,
                    (pgid, _) => pgid,
                };
                desk.edit_app(&app.id, |app| app.pgid = pgid);
                if let (Some(pgid), Some(machine)) = (pgid, &machine) {
                    machine.signal_group(pgid, SIGKILL, Some(app_owner(&layout))).await?;
                }
                desk.edit_app(&app.id, |app| {
                    app.status = DesktopAppRecordStatus::Exited;
                    app.exit_code = None;
                    app.exited_at = Some(exited_at.clone());
                });
                desk.clear_kill_timer(&app.id);
            }
            desk.pending_stops.borrow_mut().clear();
            if let Some(machine) = &machine {
                machine.tmux().kill_service_session(&desktop_session_name(&id)).await?;
            }
            this.stop_audio(&desk);
            let code = match &machine {
                Some(machine) => read_int(machine, &layout.host_exit).await,
                None => None,
            };
            let tail = tail_of(machine, &layout.host_log, HOST_LOG_ERROR_TAIL_BYTES).await;
            let tail = str16::trim(&tail);
            desk.status.set(DesktopStatus::Stopped);
            let code = code.map(|code| format!(" ({code})")).unwrap_or_default();
            let tail = if tail.is_empty() { String::new() } else { format!("\n{tail}") };
            desk.set_error(Some(format!("The desktop host exited{code}.{tail}")));
            desk.record.borrow_mut().display = None;
            this.clear_windows(&desk);
            this.emit_no_windows(&desk);
            this.persist();
            this.emit_updated(&desk);
            Ok(())
        });
        if let Err(error) = handled.await {
            self.logger.error(&format!("Desktop {}: host exit handling failed {error:?}", desk.id()));
        }
    }

    // Watchers and the window tracker

    fn watch(self: &Rc<Self>, desk: &Rc<Runtime>) {
        self.unwatch(desk);
        // (After shutdown nothing is watched: a late reconcile must not leave a watch open.)
        let Some(machine) = self.host_of(desk).filter(|_| !self.stopped.get()) else { return };
        let layout = self.layout(desk);
        let generation = desk.generation.get();
        let check_host = {
            let (this, machine, desk, host_exit) = (self.this.clone(), machine.clone(), Rc::downgrade(desk), layout.host_exit.clone());
            move || {
                let Some(this) = this.upgrade().filter(|this| !this.stopped.get()) else { return };
                let (machine, desk, host_exit) = (machine.clone(), desk.clone(), host_exit.clone());
                rt::spawn(async move {
                    let exited = exists(&machine, &host_exit).await;
                    if exited
                        && !this.stopped.get()
                        && let Some(desk) = desk.upgrade()
                    {
                        this.on_host_exit(desk, generation).await;
                    }
                })
                .detach();
            }
        };
        let failed = |what: &str| -> Rc<dyn Fn(&Error)> {
            let (logger, line) = (self.logger.clone(), format!("Desktop {}: {what} watch failed", desk.id()));
            Rc::new(move |error| logger.warn(&format!("{line} {error:?}")))
        };
        let open = || -> Result<()> {
            // (A box's watch reports `None` once it is in place, again after each reconnect.)
            let check = check_host.clone();
            let dir_changed = move |name: Option<&str>| {
                if name.is_none_or(|name| name == "host.exit") {
                    check();
                }
            };
            let dir_watcher = machine.watch(&layout.dir, Rc::new(dir_changed), failed("dir"))?;
            desk.dir_watcher.replace(Some(dir_watcher));
            // App logs are appended to constantly; only the status files matter.
            let (this, watched) = (self.this.clone(), Rc::downgrade(desk));
            let apps_changed = move |name: Option<&str>| {
                if name.is_none_or(|name| name.ends_with(".pgid") || name.ends_with(".exit"))
                    && let (Some(this), Some(desk)) = (this.upgrade(), watched.upgrade())
                {
                    this.sync_apps(&desk);
                }
            };
            let apps_watcher = machine.watch(&layout.apps_dir, Rc::new(apps_changed), failed("apps"))?;
            desk.apps_watcher.replace(Some(apps_watcher));
            Ok(())
        };
        if let Err(error) = open() {
            self.logger.warn(&format!("Desktop {}: could not watch its directory {error:?}", desk.id()));
        }
        // Anything that landed before the watch existed.
        check_host();
    }

    fn unwatch(&self, desk: &Runtime) {
        for watcher in [&desk.dir_watcher, &desk.apps_watcher] {
            let watcher = watcher.take();
            if let Some(watcher) = watcher {
                watcher.close();
            }
        }
    }

    /// Apply what app-run.sh reported: `.pgid` → running, `.exit` → exited with its status; and signal the apps a stop is owed to. Coalesced:
    /// one pass at a time.
    fn sync_apps(&self, desk: &Rc<Runtime>) {
        if desk.syncing.replace(true) {
            desk.sync_again.set(true);
            return;
        }
        let (this, desk, generation) = (self.rc(), desk.clone(), desk.generation.get());
        rt::spawn(async move {
            this.sync_apps_passes(&desk, generation).await;
            desk.syncing.set(false);
        })
        .detach();
    }
    async fn sync_apps_passes(&self, desk: &Rc<Runtime>, generation: i64) {
        loop {
            desk.sync_again.set(false);
            if generation != desk.generation.get() || desk.status.get() != DesktopStatus::Running || !self.is_current(desk) {
                return;
            }
            let Some(machine) = self.host_of(desk) else { return };
            let layout = self.layout(desk);
            let mut changed = false;
            let mut seen = IndexSet::new();
            while let Some(mut app) = desk.next_app(&mut seen) {
                if app.status == DesktopAppRecordStatus::Exited {
                    continue;
                }
                if app.pgid.is_none()
                    && let Some(pgid) = read_int(&machine, &app_file(&layout, &app.id, AppFileExt::Pgid)).await
                {
                    app.pgid = Some(pgid);
                    desk.edit_app(&app.id, |app| {
                        app.pgid = Some(pgid);
                        app.status = DesktopAppRecordStatus::Running;
                    });
                    changed = true;
                }
                // (As it is now: a reconcile may have read the pgid meanwhile.)
                let Some(app) = desk.app(&app.id) else { continue };
                if app.pgid.is_some() && machine.connected() {
                    let force = desk.pending_stops.borrow_mut().shift_remove(&app.id);
                    if let Some(force) = force {
                        self.signal_app(desk, &app, force);
                    }
                }
                let exit_path = app_file(&layout, &app.id, AppFileExt::Exit);
                if exists(&machine, &exit_path).await {
                    // Read before the app turns `exited`: a summary taken during the read (`get`, another update) would show it exited with no
                    // code.
                    let exit_code = read_int(&machine, &exit_path).await;
                    let exited_at = match self.now_iso() {
                        Ok(now) => now,
                        Err(error) => return self.logger.warn(&format!("Desktop {}: app state sync failed {error:?}", desk.id())),
                    };
                    desk.edit_app(&app.id, |app| {
                        app.status = DesktopAppRecordStatus::Exited;
                        app.exit_code = exit_code;
                        app.exited_at = Some(exited_at);
                    });
                    desk.clear_kill_timer(&app.id);
                    desk.pending_stops.borrow_mut().shift_remove(&app.id);
                    changed = true;
                }
            }
            if changed && generation == desk.generation.get() {
                self.prune_apps(desk);
                let tracker = desk.tracker.borrow().clone();
                if let Some(tracker) = tracker {
                    tracker.refresh_apps();
                }
                self.persist();
                self.emit_updated(desk);
            }
            if !desk.sync_again.get() {
                return;
            }
        }
    }

    async fn start_tracker(self: &Rc<Self>, desk: &Rc<Runtime>) {
        self.stop_tracker(desk);
        let display = desk.record.borrow().display;
        let (Some(display), Some(machine)) = (display, self.connected_host_of(desk).filter(|_| !self.stopped.get())) else { return };
        let owner = Rc::downgrade(desk);
        let options = machine.tracker_options(DesktopWindowTrackerOptions {
            display,
            xauthority_path: self.layout(desk).xauthority,
            app_for_pgid: Rc::new(move |pgid| {
                let desk = owner.upgrade()?;
                let record = desk.record.borrow();
                record.apps.iter().find(|app| app.pgid == Some(pgid)).map(|app| app.id.clone())
            }),
            remote: None,
        });
        let tracker = match &self.options.create_tracker {
            Some(create) => create(options),
            None => DesktopWindowTracker::new(options) as Rc<dyn WindowTracker>,
        };
        desk.tracker.replace(Some(tracker.clone()));
        let address = tracker_address(&tracker);
        // The manager and the desktop, while this is still the desktop's tracker.
        let current = {
            let (this, desk) = (self.this.clone(), Rc::downgrade(desk));
            move || Some((this.upgrade()?, desk.upgrade().filter(|desk| desk.is_tracked_by(address))?))
        };
        let events = tracker.events();
        let of_change = current.clone();
        events.change.on(move |snapshot| {
            let Some((this, desk)) = of_change() else { return };
            desk.windows.replace(snapshot.windows.clone());
            desk.active_window_id.replace(snapshot.active_window_id.clone());
            this.events.windows.emit(&DesktopWindowsPayload {
                desktop_id: desk.id(),
                windows: snapshot.windows.clone(),
                active_window_id: snapshot.active_window_id.clone(),
            });
        });
        events.resize.on(move |size| {
            let Some((this, desk)) = current() else { return };
            let size = DesktopRecordSize { width: size.width, height: size.height };
            if desk.record.borrow().size == size {
                return;
            }
            desk.record.borrow_mut().size = size;
            this.persist();
            this.emit_updated(&desk);
        });
        let (logger, id) = (self.logger.clone(), desk.id());
        events.error.on(move |error| logger.warn(&format!("Desktop {id}: window tracker failed {error:?}")));
        match tracker.start().await {
            Ok(()) => {
                if !desk.is_tracked_by(address) {
                    return;
                }
                let snapshot = tracker.snapshot();
                desk.windows.replace(snapshot.windows);
                desk.active_window_id.replace(snapshot.active_window_id);
            }
            Err(error) => {
                self.logger.warn(&format!("Desktop {}: window tracker could not connect {error:?}", desk.id()));
                if desk.is_tracked_by(address) {
                    tracker.stop();
                    desk.tracker.replace(None);
                }
            }
        }
    }

    fn stop_tracker(&self, desk: &Runtime) {
        let tracker = desk.tracker.borrow().clone();
        if let Some(tracker) = tracker {
            tracker.stop();
        }
        desk.tracker.replace(None);
        // Its display went with the tracker's (stopped, host gone, link down): so does the automation's connection.
        self.automation.release(&desk.id()).detach();
    }

    // Helpers

    fn signal_app(&self, desk: &Rc<Runtime>, app: &DesktopAppRecord, force: bool) {
        let owner = app_owner(&self.layout(desk));
        let (Some(machine), Some(pgid)) = (self.host_of(desk), app.pgid) else { return };
        let (stopping, app_id) = (Rc::downgrade(desk), app.id.clone());
        let signal = move |signal| {
            let (machine, owner, stopping, app_id) = (machine.clone(), owner.clone(), stopping.clone(), app_id.clone());
            // A SIGKILL sent into a link that is down, or drops under it, stays owed to the app.
            let away = machine.clone();
            let owe_if_away = move || {
                let Some(desk) = stopping.upgrade().filter(|_| signal == SIGKILL && !away.connected()) else { return };
                if desk.app(&app_id).is_some_and(|app| app.status != DesktopAppRecordStatus::Exited) {
                    desk.pending_stops.borrow_mut().insert(app_id.clone(), true);
                }
            };
            owe_if_away();
            rt::spawn(async move {
                let _ = machine.signal_group(pgid, signal, Some(owner)).await;
                owe_if_away();
            })
            .detach();
        };
        signal(if force { SIGKILL } else { SIGTERM });
        if force || desk.kill_timers.borrow().contains_key(&app.id) {
            return;
        }
        let (stopping, app_id) = (Rc::downgrade(desk), app.id.clone());
        let timer = set_timeout(self.stop_grace_ms, move || {
            let Some(desk) = stopping.upgrade() else { return };
            desk.kill_timers.borrow_mut().shift_remove(&app_id);
            // (Pruned: it had exited.)
            if desk.app(&app_id).is_some_and(|app| app.status != DesktopAppRecordStatus::Exited) {
                signal(SIGKILL);
            }
        });
        desk.kill_timers.borrow_mut().insert(app.id.clone(), timer.unref());
    }

    /// Keep the newest DESKTOP_MAX_EXITED_APPS exited apps; the older ones' files go too.
    fn prune_apps(&self, desk: &Rc<Runtime>) {
        let doomed: IndexSet<String> = {
            let record = desk.record.borrow();
            let mut exited: Vec<&DesktopAppRecord> = record.apps.iter().filter(|app| app.status == DesktopAppRecordStatus::Exited).collect();
            let ended = |app: &DesktopAppRecord| app.exited_at.clone().unwrap_or_else(|| app.started_at.clone());
            sort::sort_by(&mut exited, |a, b| intl::locale_compare(&ended(b), &ended(a)));
            exited.iter().skip(DESKTOP_MAX_EXITED_APPS).map(|app| app.id.clone()).collect()
        };
        if doomed.is_empty() {
            return;
        }
        desk.record.borrow_mut().apps.retain(|app| !doomed.contains(&app.id));
        let layout = self.layout(desk);
        let Some(machine) = self.host_of(desk) else { return };
        for app_id in &doomed {
            for ext in [AppFileExt::Log, AppFileExt::Exit, AppFileExt::Pgid] {
                let (machine, file) = (machine.clone(), app_file(&layout, app_id, ext));
                rt::spawn(async move { machine.rm(&file, DesktopRmOptions::default()).await }).detach();
            }
        }
    }

    /// Newest first, one entry per command + cwd, capped per project.
    fn remember_launch(&self, project_path: &str, input: &LaunchAppInput) -> Result<()> {
        let last_used_at = self.now_iso()?;
        let mut recent = self.recent.borrow_mut();
        let launches = recent.entry(project_path.to_owned()).or_default();
        launches.retain(|launch| !(launch.command == input.command && launch.cwd == input.cwd));
        let launch = RecentLaunchRecord {
            command: input.command.clone(),
            cwd: input.cwd.clone(),
            env: input.env.clone(),
            last_used_at,
            extra: Default::default(),
        };
        launches.insert(0, launch);
        launches.truncate(DESKTOP_MAX_RECENT_LAUNCHES);
        Ok(())
    }

    fn layout(&self, desk: &Runtime) -> DesktopLayout {
        let record = desk.record.borrow();
        let socket_dir = record.socket_dir.as_deref();
        match &record.r#box {
            Some(r#box) => desktop_layout(&r#box.dir, socket_dir),
            None => desktop_layout(&desktop_runtime_dir(&self.options.base_dir, &record.id), socket_dir),
        }
    }

    /// The machine a desktop runs on: this one, or its box's host (`None` once the box is gone, or without box support).
    fn host_of(&self, desk: &Runtime) -> Option<Rc<dyn DesktopHost>> {
        match desk.box_id() {
            None => Some(self.local.clone()),
            Some(box_id) => self.box_of(&box_id),
        }
    }
    fn box_of(&self, box_id: &str) -> Option<Rc<dyn DesktopHost>> {
        self.options.boxes.as_ref()?.host(box_id)
    }
    fn connected_host_of(&self, desk: &Runtime) -> Option<Rc<dyn DesktopHost>> {
        self.host_of(desk).filter(|machine| machine.connected())
    }

    /// The desktop's machine, which must be reachable now (always, for this machine's desktops).
    fn reachable(&self, desk: &Runtime) -> Result<Rc<dyn DesktopHost>> {
        match self.host_of(desk) {
            None => Err(DesktopError::new(409, "DESKTOP_BOX_GONE", "The VM this desktop ran in is gone.").into()),
            Some(machine) if !machine.connected() => Err(box_unreachable().into()),
            Some(machine) => Ok(machine),
        }
    }

    /// boxes: a box's host for a new desktop, reachable now.
    fn box_host(&self, box_id: &str) -> Result<Rc<dyn DesktopHost>> {
        match self.box_of(box_id) {
            None => Err(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, "This project's VM cannot run desktops.").into()),
            Some(machine) if !machine.connected() => Err(box_unreachable().into()),
            Some(machine) => Ok(machine),
        }
    }

    // boxes: VM links

    /// A box connected, dropped its link or changed state: bring its desktops in line, one pass at a time per box.
    fn box_changed(&self, box_id: &str) {
        if self.stopped.get() {
            return;
        }
        // A drop is taken in now: the link may be back before the pass below runs, and what ran there meanwhile must still be checked again.
        if self.box_of(box_id).is_some_and(|machine| !machine.connected()) {
            self.boxes_dropped.borrow_mut().insert(box_id.to_owned());
            for desk in self.runtimes_in(box_id) {
                self.link_lost(&desk);
            }
        }
        let (this, id) = (self.rc(), box_id.to_owned());
        let pass = async move {
            if let Err(error) = this.sync_box(&id).await {
                this.logger.error(&format!("Desktops in box {id}: could not follow its link {error:?}"));
            }
        };
        self.box_passes.run(box_id, pass).detach();
    }

    /// Act on a change of the box's link: gone → its desktops stop for good; down → they show the outage; up → desktops not reconciled yet
    /// (since boot) are, unclaimed sessions there are reaped, and the others get their window tracker back (their watches come back on their
    /// own).
    async fn sync_box(self: &Rc<Self>, box_id: &str) -> Result<()> {
        if self.stopped.get() {
            return Ok(());
        }
        let runtimes = self.runtimes_in(box_id);
        let machine = self.box_of(box_id);
        let state = match &machine {
            None => BoxLinkState::Gone,
            Some(machine) if machine.connected() => BoxLinkState::Connected,
            Some(_) => BoxLinkState::Disconnected,
        };
        let previous = self.box_states.borrow_mut().insert(box_id.to_owned(), state);
        let Some(machine) = machine else {
            if previous == Some(state) {
                return Ok(());
            }
            let reason = match self.options.boxes {
                Some(_) => "The VM this desktop ran in is gone.",
                None => "This desktop runs in a VM, and VMs are not available on this daemon.",
            };
            for desk in &runtimes {
                let (this, gone) = (self.clone(), desk.clone());
                if let Err(error) = self.enqueue(desk, async move { this.box_gone(&gone, reason).await }).await {
                    self.logger.warn(&format!("Desktop {}: could not stop after its VM went away {error:?}", desk.id()));
                }
            }
            return Ok(());
        };
        if state == BoxLinkState::Disconnected {
            for desk in &runtimes {
                self.link_lost(desk);
            }
            return Ok(());
        }
        // Everything that ran there while it was out of sight is checked again (the VM may have restarted), and its unclaimed sessions reaped:
        // after every drop, however short.
        let dropped = self.boxes_dropped.borrow_mut().shift_remove(box_id);
        let unsure = runtimes.iter().filter(|desk| desk.awaiting_box.get() || desk.reconcile_pending.get());
        let mut unsure: Vec<_> = unsure.map(ReconcileTarget::of).collect();
        if previous == Some(state) && !dropped && unsure.is_empty() {
            return Ok(());
        }
        loop {
            unsure = self.reconcile_on(machine.clone(), unsure).await?;
            if unsure.is_empty() {
                break;
            }
        }
        for desk in &runtimes {
            // (One the reconcile left alone: the VM could not be read.)
            if desk.awaiting_box.get() || !desk.link_down.get() {
                continue;
            }
            let (this, back) = (self.clone(), desk.clone());
            let resumed = self.enqueue(desk, async move {
                this.link_back(&back).await;
                Ok(())
            });
            if let Err(error) = resumed.await {
                self.logger.warn(&format!("Desktop {}: could not resume after its VM reconnected {error:?}", desk.id()));
            }
        }
        Ok(())
    }

    /// The VM's link dropped: the desktop keeps running there; its view and window list wait for the link, and the next connect reconciles it.
    fn link_lost(&self, desk: &Rc<Runtime>) {
        if desk.awaiting_box.get() {
            return;
        }
        desk.reconcile_pending.set(true);
        if desk.link_down.replace(true) {
            return;
        }
        // Its X connection went with the link; a fresh tracker comes back with it.
        self.stop_tracker(desk);
        self.stop_audio(desk);
        self.emit_updated(desk);
    }

    /// The VM's link is back: the window tracker reconnects; app and host state catch up through the watches.
    async fn link_back(self: &Rc<Self>, desk: &Rc<Runtime>) {
        if !self.is_current(desk) || !desk.link_down.get() {
            return;
        }
        desk.link_down.set(false);
        if desk.status.get() == DesktopStatus::Running {
            self.start_tracker(desk).await;
            self.sync_apps(desk);
        }
        self.emit_updated(desk);
    }

    /// The desktop's VM is gone (destroyed, deleted with its project): it ends stopped, nothing left to reach.
    async fn box_gone(&self, desk: &Rc<Runtime>, reason: &str) -> Result<()> {
        if !self.is_current(desk) {
            return Ok(());
        }
        self.let_go(desk);
        self.voxl.detach(&desk.id(), VoxlDetachOptions::default()).await?;
        let exited_at = self.now_iso()?;
        for app in desk.record.borrow_mut().apps.iter_mut().filter(|app| app.status != DesktopAppRecordStatus::Exited) {
            app.status = DesktopAppRecordStatus::Exited;
            app.exit_code = None;
            app.exited_at = Some(exited_at.clone());
        }
        self.stop_audio(desk);
        desk.status.set(DesktopStatus::Stopped);
        desk.set_error(Some(reason.to_owned()));
        desk.set_status_detail(None);
        desk.awaiting_box.set(false);
        desk.link_down.set(false);
        desk.record.borrow_mut().display = None;
        self.clear_windows(desk);
        self.emit_no_windows(desk);
        self.persist();
        self.emit_updated(desk);
        Ok(())
    }

    fn summary(&self, desk: &Runtime) -> DesktopSummary {
        let connected = self.host_of(desk).is_some_and(|machine| machine.connected());
        let voxl = (video_of(desk) == DesktopVideoBackend::Voxl).then(|| self.voxl_summary(desk));
        let record = desk.record.borrow();
        DesktopSummary {
            id: record.id.clone(),
            project_path: record.project_path.clone(),
            title: record.title.clone(),
            order: record.order as i64,
            created_at: record.created_at.clone(),
            display: record.display,
            size: DesktopSize { width: record.size.width, height: record.size.height },
            render_threads: record.render_threads,
            status: desk.status.get(),
            error: desk.error.borrow().clone().filter(|error| !error.is_empty()),
            status_detail: desk.status_detail.borrow().clone().filter(|detail| !detail.is_empty() && desk.status.get() == DesktopStatus::Starting),
            r#box: record.r#box.as_ref().map(|r#box| DesktopBoxInfo { id: r#box.id.clone(), connected }),
            audio: if record.audio == Some(true) { DesktopAudioAvailability::Available } else { DesktopAudioAvailability::Unavailable },
            apps: record.apps.iter().map(app_summary).collect(),
            windows: desk.windows.borrow().clone(),
            active_window_id: desk.active_window_id.borrow().clone(),
            control: Some(self.automation.control(&record.id)),
            video: Some(video_of(desk)),
            voxl,
        }
    }

    /// A `voxl` desktop's stream: the streams' state while it runs; `starting` with it; else unavailable.
    fn voxl_summary(&self, desk: &Runtime) -> DesktopVoxlStream {
        let starting = DesktopVoxlStream { state: DesktopVoxlStreamState::Starting, reason: None };
        match desk.status.get() {
            DesktopStatus::Starting => starting,
            DesktopStatus::Running => self.voxl.state(&desk.id()).unwrap_or(starting),
            _ => DesktopVoxlStream { state: DesktopVoxlStreamState::Unavailable, reason: Some("The desktop is not running.".into()) },
        }
    }

    fn emit_updated(&self, desk: &Rc<Runtime>) {
        if self.is_current(desk) {
            self.events.updated.emit(&self.summary(desk));
        }
    }
    fn clear_windows(&self, desk: &Runtime) {
        desk.windows.borrow_mut().clear();
        desk.active_window_id.replace(None);
    }
    fn emit_no_windows(&self, desk: &Runtime) {
        self.events.windows.emit(&DesktopWindowsPayload { desktop_id: desk.id(), windows: Vec::new(), active_window_id: None });
    }
    fn stop_audio(&self, desk: &Runtime) {
        if let Some(audio) = &self.options.audio {
            audio.stop_desktop(&desk.id());
        }
    }
    fn persist(&self) {
        // A queued write reads the live records: they stay until it has run.
        let (this, write) = (self.rc(), self.store.persist());
        rt::spawn(async move {
            write.await;
            drop(this);
        })
        .detach();
    }
    fn now_iso(&self) -> Result<String> {
        (self.now)().to_iso_string()
    }

    fn desktop(&self, id: &str) -> Option<Rc<Runtime>> {
        self.desktops.borrow().get(id).cloned()
    }
    fn running(&self, id: &str) -> Option<Rc<Runtime>> {
        self.desktop(id).filter(|desk| desk.status.get() == DesktopStatus::Running)
    }
    fn runtimes(&self) -> Vec<Rc<Runtime>> {
        self.desktops.borrow().values().cloned().collect()
    }
    fn runtimes_in(&self, box_id: &str) -> Vec<Rc<Runtime>> {
        self.runtimes().into_iter().filter(|desk| desk.box_id().as_deref() == Some(box_id)).collect()
    }
    fn is_current(&self, desk: &Rc<Runtime>) -> bool {
        self.desktop(&desk.id()).is_some_and(|current| Rc::ptr_eq(&current, desk))
    }
    fn must_get(&self, id: &str) -> Result<Rc<Runtime>> {
        self.desktop(id).ok_or_else(|| DesktopError::new(404, "DESKTOP_NOT_FOUND", "No such desktop.").into())
    }

    fn require_writable(&self) -> Result<()> {
        match self.store.read_only_reason() {
            None => Ok(()),
            Some(reason) => Err(DesktopError::new(503, "DESKTOPS_UNAVAILABLE", format!("{reason}; restart the daemon after fixing it.")).into()),
        }
    }

    /// Run `job` after every earlier lifecycle operation of this desktop, and never within the caller's own step. It runs to its end even when
    /// the promise is dropped.
    fn enqueue<T: Clone + 'static>(&self, desk: &Runtime, job: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        let previous = desk.queue.borrow().clone();
        let run = rt::spawn(async move {
            previous.await;
            rt::promise::after_microtasks(1).await;
            job.await
        });
        let ended = run.clone();
        desk.queue.replace(rt::spawn(async move {
            let _ = ended.await;
        }));
        run
    }

    /// Wait (bounded) for `file` to appear in `dir`.
    async fn wait_for_file(&self, machine: &Rc<dyn DesktopHost>, dir: &str, file: &str, timeout_ms: i64) -> bool {
        let (watched, file) = (machine.clone(), file.to_owned());
        let there = Rc::new(move || {
            let (machine, file) = (watched.clone(), file.clone());
            Box::pin(async move { Ok(exists(&machine, &file).await) }) as LocalBoxFuture<'static, Result<bool>>
        });
        wait_for(machine, dir, there, timeout_ms).await
    }

    fn new_id(&self) -> String {
        loop {
            let id = crypto::random_hex(6);
            if !self.desktops.borrow().contains_key(&id) {
                return id;
            }
        }
    }
}

fn new_app_id(desk: &Runtime) -> String {
    loop {
        let id = crypto::random_hex(4);
        if desk.app(&id).is_none() {
            return id;
        }
    }
}

fn app_summary(app: &DesktopAppRecord) -> DesktopAppSummary {
    DesktopAppSummary {
        id: app.id.clone(),
        desktop_id: app.desktop_id.clone(),
        command: app.command.clone(),
        cwd: app.cwd.clone(),
        env: app.env.clone(),
        status: match app.status {
            DesktopAppRecordStatus::Starting => DesktopAppStatus::Starting,
            DesktopAppRecordStatus::Running => DesktopAppStatus::Running,
            DesktopAppRecordStatus::Exited => DesktopAppStatus::Exited,
        },
        exit_code: app.exit_code,
        started_at: app.started_at.clone(),
        exited_at: app.exited_at.clone(),
    }
}

fn video_of(desk: &Runtime) -> DesktopVideoBackend {
    match desktop_record_video(&desk.record.borrow()) {
        DesktopRecordVideo::Rfb => DesktopVideoBackend::Rfb,
        DesktopRecordVideo::Voxl => DesktopVideoBackend::Voxl,
    }
}

fn not_running() -> DesktopError {
    DesktopError::new(409, DESKTOP_NOT_RUNNING_CODE, "The desktop is not running.")
}
fn app_not_found() -> DesktopError {
    DesktopError::new(404, "DESKTOP_APP_NOT_FOUND", "No such app in this desktop.")
}
fn box_unreachable() -> DesktopError {
    DesktopError::new(409, "DESKTOP_BOX_UNREACHABLE", BOX_UNREACHABLE)
}

fn unavailable(host: &DesktopHostStatus, place: &str) -> DesktopError {
    let missing: Vec<&str> = host.tools.iter().filter(|tool| tool.required && tool.path.is_none()).map(|tool| tool.name.as_str()).collect();
    let message = if missing.is_empty() { format!("Desktops need tmux 3.2 or newer {place}.") } else { format!("Desktops need {} {place}.", missing.join(", ")) };
    DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, message).with_hint(host.install_hint.clone())
}

/// boxes: the VM's stack lacks something its installer would see to: a required tool, or an optional one (sound, the compositor, a terminal,
/// fonts: a hint is then given). The installer runs once per VM; what it cannot add stays optional.
fn needs_install(host: &DesktopHostStatus) -> bool {
    !host.available || host.install_hint.is_some()
}

fn clamp_threads(threads: i64, parallelism: i64) -> i64 {
    threads.max(1).min(parallelism.max(1))
}

/// An app group's leader carries the desktop's X authority path (app-run.sh exports the app's env file).
fn app_owner(layout: &DesktopLayout) -> DesktopGroupOwner {
    DesktopGroupOwner::Environ(format!("XAUTHORITY={}", layout.xauthority))
}

/// The host group's leader is desktop-host.sh, run with the desktop dir as an argument.
fn host_owner(layout: &DesktopLayout) -> DesktopGroupOwner {
    DesktopGroupOwner::Argument(layout.dir.clone())
}

/// The integer in a small status file, or `None` (also when it cannot be read: a box link that dropped).
async fn read_int(machine: &Rc<dyn DesktopHost>, path: &str) -> Option<i64> {
    parse_int_text(machine.read_text(path).await.ok().flatten().as_deref())
}

/// Whether a file exists; false when it cannot be told (a box link that dropped).
async fn exists(machine: &Rc<dyn DesktopHost>, path: &str) -> bool {
    machine.exists(path).await.unwrap_or(false)
}

/// A file's tail ("" when it cannot be read, or without a machine).
async fn tail_of(machine: Option<Rc<dyn DesktopHost>>, path: &str, bytes: i64) -> String {
    match machine {
        Some(machine) => machine.read_tail(path, bytes).await.unwrap_or_default(),
        None => String::new(),
    }
}

/// The desktop's directory, and its socket dir when that is elsewhere.
async fn remove_dirs(machine: &Rc<dyn DesktopHost>, layout: &DesktopLayout) -> Result<()> {
    machine.rm(&layout.dir, DesktopRmOptions { recursive: true }).await?;
    if layout.socket_dir != layout.dir {
        machine.rm(&layout.socket_dir, DesktopRmOptions { recursive: true }).await?;
    }
    Ok(())
}

/// Each app's exit status found in the apps dir. `strict`: a read that fails is an error instead of reading as absent.
async fn read_exit_files(machine: &Rc<dyn DesktopHost>, layout: &DesktopLayout, strict: bool) -> Result<AppExits> {
    let mut exits = AppExits::new();
    for name in machine.readdir(&layout.apps_dir).await? {
        let Some(app_id) = name.strip_suffix(".exit") else { continue };
        let path = app_file(layout, app_id, AppFileExt::Exit);
        let code = if strict { parse_int_text(machine.read_text(&path).await?.as_deref()) } else { read_int(machine, &path).await };
        exits.insert(app_id.to_owned(), code);
    }
    Ok(exits)
}

/// The record's project realpath (records from before `projectRealPath` stored the realpath as `projectPath`).
fn real_project_path(record: &DesktopRecord) -> &str {
    record.project_real_path.as_deref().unwrap_or(&record.project_path)
}

#[cfg(test)]
#[path = "manager_test.rs"]
mod manager_test;
#[cfg(test)]
#[path = "manager_box_test.rs"]
mod manager_box_test;
#[cfg(test)]
#[path = "manager_voxl_test.rs"]
mod manager_voxl_test;
#[cfg(test)]
#[path = "desktop_manager_integration_test.rs"]
mod desktop_manager_integration_test;
