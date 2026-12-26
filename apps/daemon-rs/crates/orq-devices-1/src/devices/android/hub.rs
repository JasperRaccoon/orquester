//! Port of apps/daemon/src/devices/android/hub.ts: the local expo-device-hub (devices spec §6.2, spikes §2), used only to stream
//! and drive emulators by serial (`--platform android --hide-boot-device`), on a reserved loopback port with `--require-token`. It
//! runs detached (output to `logs/hub.log`, the token redacted by `hub-launcher.mjs`) so a daemon restart reattaches to it; its
//! pid and port are in the host's state file. Supervision polls (a reattached hub is not our child): a dead or unhealthy hub is
//! restarted with exponential backoff, reset after 60 s healthy.
//!
//! Capture sessions linger for minutes after the last viewer leaves (ffmpeg keeps re-encoding a still screen) and the hub has no
//! API to end one without killing the emulator, so the hub is restarted ("recycled") once it has capture children and nobody
//! watches: [`RECYCLE_AFTER_LAST_VIEWER_MS`] after the proxy reports its last stream closed (`set_viewers(0)`), or, without counts
//! (a hub reattached after a restart), after [`RECYCLE_IDLE_MS`] with no loopback connection and no viewer signal. One hub streams
//! every device, so it waits until no device is watched.
//!
//! The token: with `--require-token` the hub CLI generates its own (it overwrites `EXPO_DEVICE_HUB_SESSION_TOKEN`), and publishes
//! it in `<EXPO_DEVICE_HUB_STATE_DIR>/server-<port>.json` (0600), where this reads it. It is never in argv, logs, or anything
//! returned to a client.
use super::emulator::ProcessMarker;
use super::executor::{DeviceExecutor, local_executor};
use super::state::HubRecord;
use rt::console::Logger;
use rt::time::Timer;
use rt::{Env, LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// `hub-launcher.mjs` on this machine.
pub static HUB_LAUNCHER: LazyLock<String> = LazyLock::new(|| rt::assets::path("devices/android/hub-launcher.mjs"));
pub const HUB_READY_TIMEOUT_MS: i64 = 30_000;
pub const HUB_TICK_MS: i64 = 5_000;
pub const HUB_HEALTHY_RESET_MS: i64 = 60_000;
const HUB_BACKOFF_MAX_MS: i64 = 60_000;
pub const RECYCLE_IDLE_MS: i64 = 60_000;
/// After the proxy reports the last viewer gone: a short grace for a reconnect (a reload, a tab switch).
pub const RECYCLE_AFTER_LAST_VIEWER_MS: i64 = 15_000;

rt::string_enum! {
    pub enum HubStatus {
        Stopped = "stopped",
        Starting = "starting",
        Running = "running",
        Failed = "failed",
    }
}

#[derive(Clone)]
pub struct HubDeps {
    pub node_path: String,
    /// The installed hub's `cli.mjs`, or `None` when it is not installed.
    pub cli: Rc<dyn Fn() -> Option<String>>,
    pub env: Env,
    pub hub_state_dir: String,
    pub log_path: String,
    /// Marks this appdir's processes (`/proc/<pid>/environ`).
    pub marker: ProcessMarker,
    /// Record (or clear) the running hub in the host's state file.
    pub persist: Rc<dyn Fn(Option<HubRecord>) -> LocalBoxFuture<'static, rt::Result<()>>>,
    pub on_change: Rc<dyn Fn()>,
    pub logger: Rc<dyn Logger>,
    /// Where the hub runs (absent: this machine). Paths above are its paths.
    pub executor: Option<Rc<dyn DeviceExecutor>>,
    /// The launcher script where it runs (absent: [`HUB_LAUNCHER`]; a box host uploads it).
    pub launcher: Option<String>,
    /// How this daemon reaches the hub's port (absent: `http://127.0.0.1:<port>`); a box host forwards it over the box link. Its
    /// `close` ends the forward when the hub goes.
    pub endpoint: Option<Rc<dyn Fn(i64) -> LocalBoxFuture<'static, rt::Result<HubEndpoint>>>>,
}

/// The hub's port as this daemon reaches it.
#[derive(Clone)]
pub struct HubEndpoint {
    pub origin: String,
    pub close: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>,
}

/// The hub's arguments after the CLI path.
pub fn hub_args(port: i64) -> Vec<String> {
    ["--platform", "android", "--host", "127.0.0.1", "--port", &port.to_string(), "--require-token", "--hide-sidebar", "--hide-boot-device"].map(String::from).into()
}

/// The argument of [`should_recycle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecycleInput {
    pub capture_children: i64,
    pub connections: i64,
    /// Streams the proxy has open now; `None`: no count reported since the hub started.
    pub open_viewers: Option<i64>,
    /// When the proxy's count last dropped to 0.
    pub last_viewer_left_at: Option<i64>,
    pub last_viewer_at: Option<i64>,
    pub idle_since: Option<i64>,
    pub now: i64,
}

/// Whether a hub's capture sessions should be ended now (pure: the supervisor feeds it each tick).
pub fn should_recycle(input: &RecycleInput) -> bool {
    todo!()
}

/// Starts, watches, reattaches to and recycles one hub.
pub struct HubSupervisor {
    deps: HubDeps,
    x: Rc<dyn DeviceExecutor>,
    launcher: String,
    record: RefCell<Option<HubRecord>>,
    session_token: RefCell<Option<String>>,
    status: Cell<HubStatus>,
    detail: RefCell<Option<String>>,
    failures: Cell<i64>,
    healthy_since: Cell<Option<i64>>,
    timer: RefCell<Option<Timer>>,
    supervising: Cell<bool>,
    busy: RefCell<Promise<()>>,
    last_viewer_at: Cell<Option<i64>>,
    idle_since: Cell<Option<i64>>,
    open_viewers: Cell<Option<i64>>,
    last_viewer_left_at: Cell<Option<i64>>,
    /// The way to the hub's port, and the port (forwarded for a box).
    endpoint: RefCell<Option<(i64, HubEndpoint)>>,
}
impl HubSupervisor {
    pub fn new(deps: HubDeps) -> Rc<Self> {
        let x = deps.executor.clone().unwrap_or_else(|| local_executor());
        let launcher = deps.launcher.clone().unwrap_or_else(|| HUB_LAUNCHER.clone());
        Rc::new(Self {
            deps,
            x,
            launcher,
            record: RefCell::default(),
            session_token: RefCell::default(),
            status: Cell::new(HubStatus::Stopped),
            detail: RefCell::default(),
            failures: Cell::default(),
            healthy_since: Cell::default(),
            timer: RefCell::default(),
            supervising: Cell::default(),
            busy: RefCell::new(Promise::resolved(())),
            last_viewer_at: Cell::default(),
            idle_since: Cell::default(),
            open_viewers: Cell::default(),
            last_viewer_left_at: Cell::default(),
            endpoint: RefCell::default(),
        })
    }

    pub fn status(&self) -> HubStatus {
        self.status.get()
    }

    pub fn detail(&self) -> Option<String> {
        self.detail.borrow().clone()
    }

    /// The hub's origin as this daemon reaches it, while it runs.
    pub fn origin(&self) -> Option<String> {
        todo!()
    }

    /// The recorded hub (pid, port), while one is known.
    pub fn current(&self) -> Option<HubRecord> {
        self.record.borrow().clone()
    }

    /// The hub's session token, while it runs.
    pub fn token(&self) -> Option<String> {
        todo!()
    }

    pub fn pid(&self) -> Option<i64> {
        self.record.borrow().as_ref().map(|record| record.pid)
    }

    /// A viewer is watching a device of this hub (the service's viewer signal).
    pub fn note_viewer(&self) {
        todo!()
    }

    /// The proxy's count of open streams across every device of this hub.
    pub fn set_viewers(&self, count: i64) {
        todo!()
    }

    /// Reattach to a recorded hub that is still ours and healthy; false when it is not.
    pub async fn attach(self: &Rc<Self>, record: HubRecord) -> rt::Result<bool> {
        todo!()
    }

    /// Start (or keep) the hub, in turn with the other operations; resolves once it answers.
    pub fn start(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        todo!()
    }

    /// Stop supervising now, then stop the hub, in turn with the other operations.
    pub fn stop(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        todo!()
    }

    /// Stop supervising; the hub keeps running (a restarted daemon reattaches).
    pub fn detach(&self) {
        todo!()
    }

    /// Forget the hub without stopping it (a box link dropped: it keeps running there and `attach` finds it again); the way to its
    /// port closes. It starts now.
    pub fn forget(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        todo!()
    }
}
