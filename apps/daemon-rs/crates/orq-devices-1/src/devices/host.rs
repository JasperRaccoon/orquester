//! Port of apps/daemon/src/devices/host.ts: the device-host seam (devices spec §6.1), what the device service needs from a
//! machine that runs devices, and how host implementations plug in without editing the service.
//!
//! - [`DeviceHost`]: one machine, `local` (this host, Android emulators) or `box:<boxId>` (a rented Mac running iOS simulators,
//!   a Linux pool box, an owner's own machine).
//! - [`DeviceHostFactory`]: makes and keeps a kind of host. The service starts every factory the wiring hands it; a factory
//!   adds and removes its hosts through [`DeviceHostFactoryContext`], and box factories rent one more host on request
//!   ([`DeviceHostFactory::provision`]).
//! - [`DeviceHostRegistry`]: the hosts that exist now, with one change signal.
//!
//! Hosts own their processes (hub, emulators, agent-device daemon) and their readiness probes; the service owns leases,
//! controller handoff and the action log. A host never sees a chat.
//!
//! TS's optional methods are methods with a default that means "absent". Where the TS reader looks at the method's presence
//! itself, a second method says so ([`DeviceHost::can_install_app`], [`DeviceHost::can_destroy`],
//! [`DeviceHostFactory::can_provision`]): an implementation overrides both.
//!
//! Rust futures are lazy: a caller that does not await a host call at once wraps it in `rt::spawn` with its own `Rc` of the
//! host. An implementation that needs `this` in later work keeps a `Weak<Self>`.
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DeviceActionInput, DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness, DeviceHostStatus,
    DeviceHostStreamInfo, DeviceHostSummary, DevicePlatform, DevicePoint, DeviceProfile, DeviceScreen, DeviceStreamInfo, DeviceSummary,
    DevicesSettings, MachineProblem,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::stream::Readable;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

rt::string_enum! {
    /// [`DeviceHostProgress::state`].
    pub enum DeviceHostProgressState {
        Running = "running",
        Done = "done",
        Failed = "failed",
        Skipped = "skipped",
    }
}

/// One step of `ensure_ready` or `boot`, for the setup job and the booting panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHostProgress {
    /// The readiness check or boot phase it works on (`android-sdk`, `avd:pixel-9`, `boot`, …).
    pub step: String,
    pub label: String,
    pub state: DeviceHostProgressState,
    /// 0–100 within the whole job, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// The latest output line (no secrets).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_line: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
impl DeviceHostProgress {
    /// `{ step, label, state }`.
    pub fn new(step: impl Into<String>, label: impl Into<String>, state: DeviceHostProgressState) -> Self {
        Self { step: step.into(), label: label.into(), state, percent: None, log_line: None, detail: None }
    }
}

/// `onProgress`.
pub type ProgressFn = Rc<dyn Fn(DeviceHostProgress)>;

/// What `boot` is asked for: a new device for `lease_id` from `profile`, or an existing one (the service launches an app itself,
/// through the action executor).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceBootRequest {
    pub lease_id: String,
    pub profile: DeviceProfile,
    /// Lease this existing device (the panel's picker on a booted device).
    pub device_id: Option<String>,
    /// Never hand back an already-booted device.
    pub fresh: bool,
}

/// A booted device, as the lease records it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceBootResult {
    pub device_id: String,
    pub name: String,
    pub os_version: String,
    pub screen: Option<DeviceScreen>,
    pub stream: DeviceStreamInfo,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceCommandResult {
    pub exit_code: i64,
    pub stdout: String,
    pub stderr: String,
}

/// How to run the agent-device CLI against a host ([`DeviceHost::agent_device_command`]): `command` and the `args` before
/// agent-device's own (`node`, `<pinned entry>`), and the environment the host needs on top of the daemon's
/// (`ANDROID_ADB_SERVER_PORT`, `PATH`, …). Never a secret: those stay in the `--config` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentDeviceCommand {
    pub command: String,
    pub args: Vec<String>,
    pub env: IndexMap<String, String>,
}

/// A validated `device_action` input, as a host that drives devices itself receives it.
pub type DeviceActionRequest = DeviceActionInput;

/// A screen rectangle in device points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

rt::string_enum! {
    /// The image types a device screenshot comes in.
    pub enum DeviceImageMimeType {
        Png = "image/png",
        Jpeg = "image/jpeg",
    }
}

/// [`DeviceActionOutcome::image`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceActionImage {
    pub mime_type: DeviceImageMimeType,
    pub data: Bytes,
    pub width: i64,
    pub height: i64,
}

/// What one action did (`actions.rs` builds it from agent-device; [`DeviceHost::perform_action`] may answer it directly). Points
/// are device points (dp on Android), in the current orientation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceActionOutcome {
    /// Compact text for the agent: the snapshot tree, the settle diff, log lines.
    pub text: Option<String>,
    /// The action log's line; absent: a default one per action kind.
    pub summary: Option<String>,
    pub image: Option<DeviceActionImage>,
    /// Where a tap or press landed (the panel's overlay).
    pub point: Option<DevicePoint>,
    /// A swipe's start.
    pub from: Option<DevicePoint>,
    /// A swipe's end.
    pub to: Option<DevicePoint>,
    /// The target's label ("@e7 Search").
    pub target: Option<String>,
    /// A snapshot's refs (`e7` → frame), kept per lease to resolve later ref taps to points.
    pub refs: Option<IndexMap<String, DeviceRect>>,
    pub details: Option<Map<String, Value>>,
}

/// What [`DeviceDirectStream::issue_ticket`] signs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceTicketInput {
    /// The hub's `device` parameter.
    pub device: String,
    /// Epoch ms.
    pub expires_at: i64,
    /// The page's origin, when known: the ticket is bound to it.
    pub origin: Option<String>,
}

/// The direct routes of an owner's machine (tailnet machines spec §4.5): its stream gate in front of the hub, and how to sign
/// tickets for it. The secret stays inside; only tickets leave.
#[derive(Clone)]
pub struct DeviceDirectStream {
    /// `https://<machine>.ts.net:<port>`: the gate behind the machine's own `tailscale serve`; `None` while not served.
    pub tailnet_url: Option<String>,
    /// `http://<LAN IPv4>:<port>` per LAN address the machine reports (the desktop app's route).
    pub lan_urls: Vec<String>,
    /// A ticket for one device.
    pub issue_ticket: Rc<dyn Fn(DeviceTicketInput) -> String>,
}

/// The status line a host reports for its summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceHostState {
    pub status: DeviceHostStatus,
    pub detail: Option<String>,
}

rt::string_enum! {
    /// [`DeviceHost::cache_state`].
    pub enum DeviceHostCacheState {
        Hit = "hit",
        Miss = "miss",
        Unknown = "unknown",
    }
}

rt::string_enum! {
    /// The platform tools [`DeviceHost::run`] runs.
    pub enum DeviceHostTool {
        Simctl = "simctl",
        Adb = "adb",
    }
}

/// The options of [`DeviceHost::run`].
#[derive(Clone, Debug, Default)]
pub struct DeviceRunOptions {
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<i64>,
}

/// What [`DeviceHost::install_app`] installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInstalledApp {
    /// The bundle id or package, when known.
    pub app_id: Option<String>,
    pub summary: String,
}

/// Where [`DeviceHost::upload_file`] put a build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceUploadedFile {
    pub path: String,
}

/// [`DeviceHost::research`]: a research host's notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceResearchInfo {
    pub notice: String,
}

/// The options of [`DeviceHost::release`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceReleaseOptions {
    pub shutdown: bool,
}

/// One machine that runs devices. Every method may be called concurrently with others; a host serializes what must be
/// serialized (boots of one AVD, its hub's restarts) itself.
#[async_trait(?Send)]
pub trait DeviceHost {
    /// `local` or `box:<boxId>`.
    fn id(&self) -> &str;
    fn kind(&self) -> DeviceHostKind;
    /// "This machine", "Mac host (Blacksmith, 6 vCPU)".
    fn label(&self) -> &str;
    fn platforms(&self) -> &[DevicePlatform];

    /// The status line, now (cheap; no I/O).
    fn state(&self) -> DeviceHostState;
    /// The last readiness probe (cheap; `refresh_readiness` probes again).
    fn readiness(&self) -> DeviceHostReadiness;
    /// Probe every readiness check now.
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness>;
    /// How many devices it may run at once, and how many run under a lease.
    fn capacity(&self) -> DeviceCapacity;
    /// `box()`: a box host's box.
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        None
    }
    /// Phase 2: its pool role.
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        None
    }
    /// Phase 2: whether the host's device caches were restored when it started (`miss`: it built them from scratch, slowly). The
    /// pool dispatches a cache warm on a miss, at most once a day.
    fn cache_state(&self) -> Option<DeviceHostCacheState> {
        None
    }

    /// Install or repair what readiness names, then start the hub (and agent-device daemon). `actions` limits it to those fix
    /// action ids; absent: everything missing. Resolves once ready; rejects with a message written for the owner.
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()>;
    /// The hub's loopback origin (`http://127.0.0.1:<port>`) the proxy targets; `None` while it is not running.
    fn hub_origin(&self) -> Option<String>;
    /// The hub's session token (it runs with `--require-token`); the proxy adds it to every upstream request and strips any
    /// client-supplied one. `None` when the hub needs none. Never sent to clients.
    fn hub_token(&self) -> Option<String> {
        None
    }
    /// An owner's machine: its direct stream routes while its stream gate runs; `None`: only the daemon's proxy.
    fn direct_stream(&self) -> Option<DeviceDirectStream> {
        None
    }
    /// What the host's hub can stream for iOS: serve-sim H.264 fails in Apple VMs (no H.264 encoder).
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        None
    }
    /// A viewer is watching one of its devices (the service relays `viewerActive`): a host may keep or end stream sessions by it.
    fn viewer_active(&self, _device_id: &str) {}
    /// The agent-device config file pinned to this host's daemon (token inside, never returned); `None` while not running.
    fn agent_device_config_path(&self) -> Option<String>;
    /// How to run agent-device for this host; absent: the toolchain's pinned CLI with the daemon's environment.
    fn agent_device_command(&self) -> Option<AgentDeviceCommand> {
        None
    }
    /// Why [`DeviceHost::agent_device_command`] answered `None` although the host brings its own (where TS throws from it): the client
    /// fails with it instead of trying the toolchain's CLI.
    fn agent_device_command_error(&self) -> Option<rt::Error> {
        None
    }
    /// How many proxied streams of a device are open changed; 0: the last viewer left, so the host may recycle the device's
    /// capture session.
    fn viewers_changed(&self, _device_id: &str, _count: i64) {}
    /// Drive a device without agent-device (a host with its own automation): the action's outcome, or `None` to let the action
    /// executor run it through agent-device (what a host without this method does).
    async fn perform_action(&self, _lease: &StoredDeviceLease, _action: &DeviceActionRequest, _signal: &AbortSignal) -> rt::Result<Option<DeviceActionOutcome>> {
        Ok(None)
    }
    /// Whether the host installs builds itself (`host.installApp` is there).
    fn can_install_app(&self) -> bool {
        false
    }
    /// Install a build `upload_file` put at `uploaded_path` on the host (instead of agent-device's `install`). Only called when
    /// [`DeviceHost::can_install_app`].
    async fn install_app(&self, _lease: &StoredDeviceLease, _uploaded_path: &str, _signal: &AbortSignal) -> rt::Result<DeviceInstalledApp> {
        Err(rt::Error::type_error("host.installApp is not a function"))
    }
    /// Phase 3: a research host (vphone VMs). Placement never picks it unless asked by id; its notice is shown with it.
    fn research(&self) -> Option<DeviceResearchInfo> {
        None
    }
    /// The owner's own machine: environment problems its probes found (KVM permission, linger, Xcode path, developer mode,
    /// asleep), each with its fix. Empty: none.
    fn problems(&self) -> Vec<MachineProblem> {
        Vec::new()
    }

    async fn list_devices(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>>;
    /// Boot (or attach to) a device; resolves once the OS finished booting.
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult>;
    /// Turn a device off.
    async fn shutdown(&self, device_id: &str, signal: Option<&AbortSignal>) -> rt::Result<()>;
    /// A lease ended: tear down what it made (an iOS lease's simulator is deleted), or just stop it with `shutdown`.
    async fn release(&self, lease: &StoredDeviceLease, options: DeviceReleaseOptions) -> rt::Result<()>;
    /// Run a platform tool on the host, never through a shell.
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult>;
    /// Stream a build to the host; resolves the path it landed at there.
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile>;

    /// Whether the host can be destroyed (`typeof host.destroy === "function"`: a box host).
    fn can_destroy(&self) -> bool {
        false
    }
    /// A box host: destroy its box (the owner's Destroy in Settings → Devices); its leases end lost. Only called when
    /// [`DeviceHost::can_destroy`].
    async fn destroy(&self) -> rt::Result<()> {
        Err(rt::Error::type_error("host.destroy is not a function"))
    }

    /// Status, readiness, capacity or devices changed. `off()` on the answer unsubscribes.
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription;
    /// Stop watching; running devices are left running (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()>;
}

/// What a factory needs from the service.
pub trait DeviceHostFactoryContext {
    /// The current settings (read per call: Settings → Devices changes them).
    fn settings(&self) -> DevicesSettings;
    /// Leases on `host_id` that are active now (capacity, idle teardown, reconcile).
    fn active_leases(&self, host_id: &str) -> Vec<StoredDeviceLease>;
    fn add_host(&self, host: Rc<dyn DeviceHost>);
    fn remove_host(&self, host_id: &str);
    fn logger(&self) -> Rc<dyn Logger>;
}

/// What renting one more host would cost, for the spend card and Settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRentalQuote {
    pub platform: DevicePlatform,
    /// Box provider id.
    pub provider: String,
    pub provider_label: String,
    /// Provider size id.
    pub size: String,
    pub size_label: String,
    /// Estimated $/h; `None` when the provider reports none.
    pub hourly_usd: Option<f64>,
    /// Its time limit.
    #[serde(with = "rt::serde_ext::int")]
    pub lifetime_minutes: i64,
    /// No standing approval covers it ("Rent … without asking" off, or over its cap): a `spend` card is needed.
    pub needs_approval: bool,
    /// Phase 2: the pool's caps and spend when quoted (the device service fills it; the spend card shows it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caps: Option<DeviceRentalCaps>,
}

/// The pool's hard caps and this month's spend, next to a rental quote.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRentalCaps {
    /// Rented pool hosts now.
    #[serde(with = "rt::serde_ext::int")]
    pub hosts: i64,
    /// `pool.maxHosts`.
    #[serde(with = "rt::serde_ext::int")]
    pub max_hosts: i64,
    /// The pool's summed $/h now.
    pub hourly_usd: f64,
    /// `pool.maxHourlyUsd`.
    pub max_hourly_usd: f64,
    /// Spend on device hosts this month (UTC) plus what running ones are committed to until their deadline.
    pub month_spent_usd: f64,
    /// `pool.monthlyCapUsd`.
    pub monthly_cap_usd: f64,
}

/// A request to rent (or prepare) one more host for a platform.
#[derive(Clone)]
pub struct DeviceHostProvisionRequest {
    pub platform: DevicePlatform,
    /// The owner approved the rental (its spend card, or the panel's own Open).
    pub approved: bool,
    /// The chat whose lease needs it (its spend card, its booting steps).
    pub thread_id: String,
    pub on_progress: Option<ProgressFn>,
}

/// The options of [`DeviceHostFactory::stop`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceHostFactoryStopOptions {
    /// The plugin was turned off.
    pub teardown: bool,
}

/// Makes and keeps one kind of host. `start` adds the hosts it has now (the local host when its platform is enabled; box hosts
/// recorded before a restart); `settings_changed` follows Settings → Devices (a platform switched on or off adds or removes
/// hosts).
#[async_trait(?Send)]
pub trait DeviceHostFactory {
    fn kind(&self) -> DeviceHostKind;
    /// The platforms its hosts run.
    fn platforms(&self) -> &[DevicePlatform];
    async fn start(&self, ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()>;
    /// Whether the factory can rent or prepare hosts (`factory.provision !== undefined`).
    fn can_provision(&self) -> bool {
        false
    }
    /// Rent or prepare one more host for `request.platform`. Only called when [`DeviceHostFactory::can_provision`]: otherwise
    /// this kind never grows on demand.
    async fn provision(&self, _request: DeviceHostProvisionRequest, _signal: &AbortSignal) -> rt::Result<Rc<dyn DeviceHost>> {
        Err(rt::Error::type_error("factory.provision is not a function"))
    }
    /// What `provision` would rent for `platform` now (the spend card shows it); `None` when it cannot.
    fn provision_quote(&self, _platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        None
    }
    fn settings_changed(&self, _settings: &DevicesSettings) {}
    /// Stop: dispose every host it added (devices keep running; a restart reattaches). `teardown`: wait for boots in flight, then
    /// stop everything its hosts run (devices, hub, agent-device daemon, adb server) so nothing of the plugin keeps running.
    async fn stop(&self, options: DeviceHostFactoryStopOptions) -> rt::Result<()>;
}

struct RegisteredHost {
    host: Rc<dyn DeviceHost>,
    subscription: Subscription,
}

/// The hosts that exist now.
#[derive(Default)]
pub struct DeviceHostRegistry {
    hosts: RefCell<IndexMap<String, RegisteredHost>>,
    /// `change`, with the host's id.
    events: Emitter<String>,
}
impl DeviceHostRegistry {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    /// Add a host (in place of one with the same id).
    pub fn add(&self, host: Rc<dyn DeviceHost>) {
        let id = host.id().to_owned();
        self.remove(&id);
        let (events, changed) = (self.events.clone(), id.clone());
        let subscription = host.on_change(Rc::new(move || {
            events.emit(&changed);
        }));
        self.hosts.borrow_mut().insert(id.clone(), RegisteredHost { host, subscription });
        self.events.emit(&id);
    }

    /// Forget a host (its factory disposes it).
    pub fn remove(&self, host_id: &str) {
        let Some(subscription) = self.hosts.borrow().get(host_id).map(|entry| entry.subscription.clone()) else { return };
        subscription.off();
        let removed = self.hosts.borrow_mut().shift_remove(host_id);
        drop(removed);
        self.events.emit(&host_id.to_owned());
    }

    pub fn get(&self, host_id: &str) -> Option<Rc<dyn DeviceHost>> {
        self.hosts.borrow().get(host_id).map(|entry| entry.host.clone())
    }

    /// Every host, the local one first, then by id.
    pub fn list(&self) -> Vec<Rc<dyn DeviceHost>> {
        let mut hosts: Vec<Rc<dyn DeviceHost>> = self.hosts.borrow().values().map(|entry| entry.host.clone()).collect();
        rt::sort::sort_by(&mut hosts, |a, b| {
            if a.kind() == DeviceHostKind::Local {
                Ordering::Less
            } else if b.kind() == DeviceHostKind::Local {
                Ordering::Greater
            } else {
                rt::intl::locale_compare(a.id(), b.id())
            }
        });
        hosts
    }

    /// A host was added, removed or reported a change. `off()` on the answer unsubscribes.
    pub fn on_change(&self, listener: impl Fn(&str) + 'static) -> Subscription {
        self.events.on(move |id| listener(id))
    }

    pub fn clear(&self) {
        let ids: Vec<String> = self.hosts.borrow().keys().cloned().collect();
        for id in ids {
            self.remove(&id);
        }
    }
}

/// A host as `devices.hosts` and the routes show it.
pub fn device_host_summary(host: &dyn DeviceHost) -> DeviceHostSummary {
    let state = host.state();
    let box_info = host.box_info();
    let pool = host.pool();
    let research = host.research();
    let stream = host.stream_capabilities();
    let problems = host.problems();
    DeviceHostSummary {
        id: host.id().to_owned(),
        kind: host.kind(),
        label: host.label().to_owned(),
        platforms: host.platforms().to_vec(),
        status: state.status,
        status_detail: state.detail,
        readiness: host.readiness(),
        capacity: host.capacity(),
        box_: box_info,
        pool,
        research: research.as_ref().map(|_| true),
        notice: research.map(|research| research.notice),
        stream,
        machine_id: None,
        problems: (!problems.is_empty()).then_some(problems),
    }
}
