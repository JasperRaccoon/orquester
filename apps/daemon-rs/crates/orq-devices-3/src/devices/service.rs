//! Port of apps/daemon/src/devices/service.ts: the device service (devices spec §6–§9): one per daemon while the "Device simulators"
//! plugin is on (`wiring.rs` builds and disposes it). It owns
//!
//! - the hosts, through the factories `wiring.rs` hands it ([`DeviceHostRegistry`]);
//! - the settings (`devices.json`) and the leases (`device-leases.json`, the durable record);
//! - lease placement (`pool.rs`; the pool queue, rentals, spend and drains: `pool_actor.rs`), the lease and controller rules
//!   (`leases.rs`), setup jobs, the action log (`action_log.rs`) and kept screenshots (`screenshots.rs`);
//! - the live-device reconcile: each host's `list_devices` on its changes and every [`DEVICE_SWEEP_MS`]; a ready lease whose device
//!   vanished is lost;
//! - the agent tools' operations ([`DeviceToolsPort`], reached through `DaemonApi`);
//! - port forwards from leased devices to their chat's project, Metro automatically (`forwards.rs`, tailnet machines spec §4.6),
//!   closed with the lease;
//! - visibility (tailnet machines spec §4.4.5): with the machines registry's port, a host on a Hidden machine or one with "Device
//!   simulators" off is in no summary, no placement and no tool answer, and naming it reads like an unknown host (its factory drops it
//!   too: `hosts/box_host.rs`).
//!
//! Host internals (booting, streams, agent-device) stay behind `DeviceHost` and the action executor. Every change is published on
//! `DEVICES_CHANNEL` through `publish`; [`DeviceService::events`] emits when the devices toolset's availability may have changed.
//!
//! Shared as `Rc<DeviceService>`; it keeps a `Weak` to itself, so every method takes `&self`. The operations below that change state
//! do so before their first await, as in TS: `rt::spawn` one that is not awaited at once.
use super::action_log::{DeviceActionDraft, DeviceActionLog};
use super::forwards::{DeviceForwardLink, DeviceForwards};
use super::machine_access::DeviceMachineAccess;
use super::screenshots::{DeviceScreenshotImage, DeviceScreenshots};
use super::thumbnails::DeviceThumbnails;
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AddDevicePortForwardRequest, DeviceActionEntry, DeviceActionInput, DeviceActor, DeviceCacheWarmResponse, DeviceController, DeviceHostSummary,
    DeviceLeaseCloseReason, DeviceLeaseProgress, DeviceLeaseSummary, DeviceOpenRequest, DevicePlatform, DevicePoolSummary, DevicePortForward, DeviceSetupJob,
    DeviceStreamClient, DeviceStreamTicketRequest, DeviceStreamTicketResponse, DeviceSummary, DeviceUserActionRequest, DeviceUserActionResponse,
    DevicesEventType, DevicesSettings, DevicesSettingsPatch, DevicesStateResponse,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::host::{DeviceHostFactory, DeviceHostRegistry};
use orq_devices_1::devices::pool_actor::{DeviceCacheWarmer, DevicePool, PoolSpend};
use orq_devices_1::devices::store::{DeviceLeaseStore, DevicePoolStore, DeviceSettingsStore};
use orq_devices_1::devices::tools_port::{
    DeviceOpenPlan, DeviceToolActionResult, DeviceToolCloseInput, DeviceToolCloseResult, DeviceToolForwardInput, DeviceToolForwardResult, DeviceToolInstallInput,
    DeviceToolInstallResult, DeviceToolList, DeviceToolOpenInput, DeviceToolOpenResult, DeviceToolsPort,
};
use orq_devices_2::devices::actions::DeviceActionExecutor;
use rt::Promise;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::FetchFn;
use rt::json::Value;
use rt::time::Timer;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub use orq_devices_2::devices::screenshot_image::DEVICE_SCREENSHOT_MAX_BASE64_CHARS;

/// How long `open_device` waits for a device before answering `starting` (spec §9: 9 min).
const OPEN_DEVICE_WAIT_MS: i64 = 9 * 60_000;
/// The idle sweep's period.
const IDLE_SWEEP_MS: i64 = 60_000;
/// The slow safety sweep of every host's live devices (hosts' changes trigger one per host too).
const DEVICE_SWEEP_MS: i64 = 5 * 60_000;
/// One placement wait (a host starting) at most.
const HOST_WAIT_MS: i64 = 10 * 60_000;
/// Placement rounds before giving up (wait, setup and provision each take one).
const PLACEMENT_ROUNDS: usize = 6;

/// The constructor argument of [`DeviceService`].
#[derive(Clone)]
pub struct DeviceServiceDeps {
    pub settings_store: Rc<DeviceSettingsStore>,
    pub lease_store: Rc<DeviceLeaseStore>,
    pub factories: Vec<Rc<dyn DeviceHostFactory>>,
    pub actions: Rc<dyn DeviceActionExecutor>,
    pub screenshots: Rc<DeviceScreenshots>,
    /// Publish one devices event (`DEVICES_CHANNEL`).
    pub publish: Rc<dyn Fn(DevicesEventType, Value)>,
    /// A chat's tab title (busy devices in `list_devices`); `None` when unknown.
    pub thread_title: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// A chat's project root (where `device_install` may read builds from); `None` when it has none.
    pub thread_project: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// Whether a chat still exists (a lease of a closed chat found at start is released).
    pub thread_exists: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Epoch ms; the wall clock when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// A random UUID when `None`.
    pub id: Option<Rc<dyn Fn() -> String>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// Run the idle sweep on a timer (true when `None`; tests drive `sweep_idle`).
    pub idle_timer: Option<bool>,
    /// `device-pool.json` (`None`: kept in memory).
    pub pool_store: Option<Rc<DevicePoolStore>>,
    /// The box service's device-cache runs ("Warm caches"); it answers `None` while unavailable.
    pub cache_warmer: Option<Rc<dyn Fn() -> Option<Rc<dyn DeviceCacheWarmer>>>>,
    /// Spend on device-host boxes today and this month (UTC), from the box records.
    pub pool_spend: Option<Rc<dyn Fn() -> PoolSpend>>,
    /// Tests: how thumbnails reach a hub.
    pub thumbnail_fetch: Option<FetchFn>,
    /// The machines registry's policies: hosts on Hidden machines, or with "Device simulators" off, are never used (`None`: every
    /// host is).
    pub machine_access: Option<Rc<dyn DeviceMachineAccess>>,
    /// How port forwards reach machines (`None`: forwards are refused as unavailable).
    pub forward_link: Option<Rc<dyn DeviceForwardLink>>,
}
impl DeviceServiceDeps {
    /// The required deps, every optional one absent.
    pub fn new(
        settings_store: Rc<DeviceSettingsStore>,
        lease_store: Rc<DeviceLeaseStore>,
        factories: Vec<Rc<dyn DeviceHostFactory>>,
        actions: Rc<dyn DeviceActionExecutor>,
        screenshots: Rc<DeviceScreenshots>,
        publish: Rc<dyn Fn(DevicesEventType, Value)>,
    ) -> Self {
        Self {
            settings_store,
            lease_store,
            factories,
            actions,
            screenshots,
            publish,
            thread_title: None,
            thread_project: None,
            thread_exists: None,
            now: None,
            id: None,
            logger: None,
            idle_timer: None,
            pool_store: None,
            cache_warmer: None,
            pool_spend: None,
            thumbnail_fetch: None,
            machine_access: None,
            forward_link: None,
        }
    }
}

/// What [`DeviceService::begin_open`] is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenLeaseRequest {
    pub thread_id: String,
    pub platform: DevicePlatform,
    pub profile: Option<String>,
    pub host_id: Option<String>,
    pub device_id: Option<String>,
    pub app: Option<String>,
    pub fresh: Option<bool>,
    pub opened_by: DeviceActor,
    /// A rental this open may need is approved (the panel's Open is the owner's; an agent's needs its card).
    pub rental_approved: bool,
}
impl OpenLeaseRequest {
    /// `{ threadId, platform, openedBy, rentalApproved }`.
    pub fn new(thread_id: impl Into<String>, platform: DevicePlatform, opened_by: DeviceActor, rental_approved: bool) -> Self {
        Self { thread_id: thread_id.into(), platform, profile: None, host_id: None, device_id: None, app: None, fresh: None, opened_by, rental_approved }
    }
    /// The panel's Open: `{ ...request, openedBy: "user", rentalApproved: true }`.
    pub fn from_panel(request: DeviceOpenRequest) -> Self {
        Self {
            thread_id: request.thread_id,
            platform: request.platform,
            profile: request.profile,
            host_id: request.host_id,
            device_id: request.device_id,
            app: request.app,
            fresh: request.fresh,
            opened_by: DeviceActor::User,
            rental_approved: true,
        }
    }
}

/// How [`DeviceService::begin_open`] hears that placement waits (the panel's queued Open).
#[derive(Clone, Default)]
pub struct OpenWait {
    /// The lease's id (the stand-in's, which the placed lease keeps).
    pub lease_id: Option<String>,
    /// `on_wait(step, label)`: placement waits (queue, a host starting or rented, a setup), with what it waits for.
    pub on_wait: Option<Rc<dyn Fn(&str, &str)>>,
}

/// A lease being opened: its record now, and the boot finishing.
#[derive(Clone)]
pub struct OpeningLease {
    pub lease: DeviceLeaseSummary,
    /// Resolves the ready lease; fails with a `DeviceError` (the lease is then gone).
    pub done: Promise<rt::Result<DeviceLeaseSummary>>,
}

/// The options of [`DeviceService::release_lease`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReleaseLeaseOptions {
    /// Turn the device off too.
    pub shutdown: bool,
}

/// The options of [`DeviceService::stop`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceServiceStopOptions {
    /// The plugin was turned off (factories stop what their hosts run); false: shutdown (devices keep running).
    pub teardown: bool,
}

/// Who asks for a stream ticket ([`DeviceService::stream_ticket`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamTicketContext {
    pub client: DeviceStreamClient,
    /// The asking page's origin, when known.
    pub origin: Option<String>,
}

/// One running or finished setup job, with its promise.
struct SetupRun {
    job: RefCell<DeviceSetupJob>,
    done: Promise<()>,
    abort: AbortController,
}

/// A panel Open waiting for a host: its stand-in lease (`hostId` `DEVICE_QUEUED_HOST_ID`).
struct WaitingOpen {
    lease: RefCell<DeviceLeaseSummary>,
    abort: AbortController,
}

/// A device reconcile in flight.
struct DeviceCheck {
    /// Run once more after.
    again: Cell<bool>,
    done: RefCell<Promise<()>>,
}

/// The device service.
pub struct DeviceService {
    /// `"tools"`: the devices toolset's availability may have changed.
    pub events: Emitter<()>,
    pub hosts: Rc<DeviceHostRegistry>,
    /// The pool scheduler: queue, rentals, teardown, spend, drains, cache warms.
    pub pool: Rc<DevicePool>,
    this: Weak<Self>,
    deps: DeviceServiceDeps,
    logger: Rc<dyn Logger>,
    leases: RefCell<Vec<StoredDeviceLease>>,
    action_log: DeviceActionLog,
    progress: RefCell<IndexMap<String, DeviceLeaseProgress>>,
    /// A failed `app` launch after a boot, for `open_device`'s answer (taken once).
    launch_notes: RefCell<IndexMap<String, String>>,
    /// Opens in flight, by lease id: aborting one cancels its boot (the lease was released).
    opening: RefCell<IndexMap<String, AbortController>>,
    /// Panel Opens still waiting for a host, by lease id (memory only: a restart ends the wait).
    waiting_opens: RefCell<IndexMap<String, Rc<WaitingOpen>>>,
    /// By platform; a research host's by its id (its setup key).
    setups: RefCell<IndexMap<String, Rc<SetupRun>>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    sweep_timer: RefCell<Option<Timer>>,
    device_sweep_timer: RefCell<Option<Timer>>,
    thumbnails: Rc<DeviceThumbnails>,
    forwards: Rc<DeviceForwards>,
    /// Device reconciles in flight per host (one at a time).
    device_checks: RefCell<IndexMap<String, Rc<DeviceCheck>>>,
    /// `start` finished (host changes then reconcile devices).
    running: Cell<bool>,
    started: Cell<bool>,
    stopping: Cell<bool>,
}

// Lifecycle
impl DeviceService {
    /// Nothing runs before [`DeviceService::start`].
    pub fn new(deps: DeviceServiceDeps) -> Rc<Self> {
        todo!()
    }

    /// Load the stores, start every factory (each adds the hosts it has now), then reconcile: a lease whose boot a restart
    /// interrupted, whose chat is gone or whose host did not come back is lost or released. Never fails for one factory's failure.
    pub async fn start(&self) -> rt::Result<()> {
        todo!()
    }

    /// Stop: cancel setups and opens, stop the factories (devices keep running, but for `teardown`), flush the stores.
    pub async fn stop(&self, options: DeviceServiceStopOptions) -> rt::Result<()> {
        todo!()
    }

    /// Resolves once every queued store write has landed.
    pub async fn flush(&self) {
        todo!()
    }
}

// Settings
impl DeviceService {
    /// The settings now.
    pub fn settings(&self) -> DevicesSettings {
        self.deps.settings_store.settings()
    }

    /// Apply a validated patch; the factories follow it (a platform on or off adds or removes hosts).
    pub async fn update_settings(&self, patch: &DevicesSettingsPatch) -> rt::Result<DevicesSettings> {
        todo!()
    }

    /// Whether the devices toolset is advertised: agents may use devices and a platform is on.
    pub fn tools_available(&self) -> bool {
        todo!()
    }
}

// Views
impl DeviceService {
    /// The hosts devices may use, as the wire shows them, with the pool's view.
    pub fn host_summaries(&self) -> Vec<DeviceHostSummary> {
        todo!()
    }

    /// Every device of every ready host (one host's failure leaves it out).
    pub async fn list_devices(&self, signal: Option<&AbortSignal>) -> Vec<DeviceSummary> {
        todo!()
    }

    /// Leases as the wire shows them (live and lost), oldest first; `thread_id` narrows to one chat's.
    pub fn lease_summaries(&self, thread_id: Option<&str>) -> Vec<DeviceLeaseSummary> {
        todo!()
    }

    /// One lease, or a waiting Open's stand-in.
    pub fn lease(&self, lease_id: &str) -> Option<DeviceLeaseSummary> {
        todo!()
    }

    /// Every setup job, running or finished.
    pub fn setup_jobs(&self) -> Vec<DeviceSetupJob> {
        todo!()
    }

    /// The platform's setup job.
    pub fn setup_job(&self, platform: DevicePlatform) -> Option<DeviceSetupJob> {
        todo!()
    }

    /// `GET /api/devices`: everything the panel and Settings start from.
    pub fn snapshot(&self) -> DevicesStateResponse {
        todo!()
    }

    /// A lease's action log, oldest first.
    pub fn actions(&self, lease_id: &str) -> Vec<DeviceActionEntry> {
        self.action_log.list(lease_id)
    }
}

// Setup jobs
impl DeviceService {
    /// Start (or join) the platform's install/repair job on its host: `actions` limits it to those fix actions, `host_id` to that
    /// host (a research host is set up only by name). Refuses `PLATFORM_NOT_READY` when the platform has no host to set up (iOS
    /// before a Mac host is rented: opening an iPhone rents and prepares one).
    pub fn start_setup(&self, platform: DevicePlatform, actions: Option<&[String]>, host_id: Option<&str>) -> rt::Result<DeviceSetupJob> {
        todo!()
    }
}

// Leases
impl DeviceService {
    /// Lease a device for a chat: place it (waiting for a starting host, running the setup the owner consented to by enabling the
    /// platform, renting a host when allowed), record the `starting` lease, then boot. Resolves as soon as the lease exists; `done`
    /// follows the boot, which runs whether or not it is awaited.
    pub async fn begin_open(&self, request: OpenLeaseRequest, signal: &AbortSignal, wait: OpenWait) -> rt::Result<OpeningLease> {
        todo!()
    }

    /// [`DeviceService::begin_open`] and wait for the boot.
    pub async fn open_lease(&self, request: OpenLeaseRequest, signal: &AbortSignal) -> rt::Result<DeviceLeaseSummary> {
        self.begin_open(request, signal, OpenWait::default()).await?.done.await
    }

    /// The panel's Open: answers once the lease exists or, as soon as placement has to wait (the pool's queue, a host being rented or
    /// started, a setup), at once with a stand-in lease (`starting`, `hostId` `DEVICE_QUEUED_HOST_ID`, the wait as its progress) that
    /// `devices.lease` events carry on: it becomes the placed lease (same id), or `lost` with the reason when placement fails.
    /// Releasing the stand-in ends the wait. Refusals that need no wait (limits, a platform off) still answer as errors. The agent's
    /// `open_device` keeps waiting.
    pub async fn open_queued(&self, request: OpenLeaseRequest) -> rt::Result<DeviceLeaseSummary> {
        todo!()
    }

    /// End a lease: it leaves the store, its log goes, the host tears down what it made (or turns it off with `shutdown`). Resolves
    /// the released lease, or `None` when there was none (or its platform is unknown to this build).
    pub async fn release_lease(&self, lease_id: &str, reason: DeviceLeaseCloseReason, options: ReleaseLeaseOptions) -> Option<DeviceLeaseSummary> {
        todo!()
    }

    /// Every lease ends (the plugin was turned off: nothing may keep running).
    pub async fn release_all(&self, reason: DeviceLeaseCloseReason) {
        todo!()
    }

    /// Settings → Devices "Destroy" on a box host: its box goes, its leases end lost.
    pub async fn destroy_host(&self, host_id: &str) -> rt::Result<()> {
        todo!()
    }

    /// A chat closed: every lease it holds ends, and its kept screenshots go. TS's default `reason` is `ChatClosed`.
    pub async fn release_thread(&self, thread_id: &str, reason: DeviceLeaseCloseReason) {
        todo!()
    }

    /// The panel's Take over / Give back.
    pub fn set_controller(&self, lease_id: &str, controller: DeviceController) -> rt::Result<DeviceLeaseSummary> {
        todo!()
    }

    /// The panel's buttons that are not hub input (`device_routes::user_action`, `user_actions.rs`): the user takes control first
    /// (never `DEVICE_CONTROLLED_BY_USER`), and the log shows it as theirs.
    pub async fn user_action(&self, lease_id: &str, request: &DeviceUserActionRequest, signal: &AbortSignal) -> rt::Result<DeviceUserActionResponse> {
        todo!()
    }

    /// The panel's first input on a device (the hub proxy calls it per input frame): the user takes control at once, and the idle
    /// clock restarts. `device_param` is the device's id or its stream's `device` parameter. Unknown devices are ignored.
    pub fn user_input(&self, host_id: &str, device_param: &str) {
        todo!()
    }

    /// A viewer is watching (the stream relay calls it while connected): the idle clock restarts.
    pub fn viewer_active(&self, lease_id: &str) {
        todo!()
    }

    /// The lease on a device, for the proxy's view checks: `None` when none is live.
    pub fn lease_on_device(&self, host_id: &str, device_param: &str) -> Option<DeviceLeaseSummary> {
        todo!()
    }

    /// Whether a host has a live lease (viewing its hub needs one, spec §8).
    pub fn host_has_lease(&self, host_id: &str) -> bool {
        todo!()
    }

    /// The hub origin the proxy targets for a host, or `None` (unknown host, hub not running).
    pub fn hub_origin(&self, host_id: &str) -> Option<String> {
        self.hosts.get(host_id)?.hub_origin()
    }

    /// The hub's session token the proxy adds upstream, or `None` (none, or unknown host). Never sent to clients.
    pub fn hub_token(&self, host_id: &str) -> Option<String> {
        self.hosts.get(host_id)?.hub_token()
    }

    /// The owner's viewer asks how to stream a leased device (tailnet machines spec §4.5): the routes best first and, when the host's
    /// machine offers direct ones, a ticket for that device only (`DEVICE_STREAM_TICKET_TTL_MS`), bound to the asking page's `origin`.
    /// The hub token stays here.
    pub fn stream_ticket(&self, host_id: &str, request: &DeviceStreamTicketRequest, context: StreamTicketContext) -> rt::Result<DeviceStreamTicketResponse> {
        todo!()
    }

    /// How many proxied streams of a leased device are open now: its host may recycle an unwatched capture.
    pub fn stream_viewers(&self, host_id: &str, device_param: &str, count: i64) {
        todo!()
    }

    /// Release every idle lease (spec §7: `leaseIdleMinutes` with no agent or viewer activity).
    pub async fn sweep_idle(&self) {
        todo!()
    }

    /// Append one action-log row and broadcast it; the lease's idle clock restarts.
    pub fn record_action(&self, lease_id: &str, draft: DeviceActionDraft) -> DeviceActionEntry {
        todo!()
    }

    /// A kept screenshot (`GET device_routes::screenshot`).
    pub async fn screenshot(&self, lease_id: &str, screenshot_id: &str) -> Option<DeviceScreenshotImage> {
        self.deps.screenshots.read(lease_id, screenshot_id).await
    }
}

// The pool (phase 2): drain, caches, summary
impl DeviceService {
    /// The fleet view's Drain (`draining: true`) and Undrain: no new lease on the host; a rented one is destroyed once empty.
    pub fn set_host_draining(&self, host_id: &str, draining: bool) -> rt::Result<DeviceHostSummary> {
        todo!()
    }

    /// Settings → Devices → Fleet "Warm caches": dispatch the platform's device-cache run on the box provider.
    pub async fn warm_caches(&self, platform: DevicePlatform) -> rt::Result<DeviceCacheWarmResponse> {
        todo!()
    }

    pub fn pool_summary(&self) -> DevicePoolSummary {
        self.pool.summary()
    }

    /// The fleet view's card image: the leased device's screen as a JPEG at most `width` px wide, taken through its host's hub (cached
    /// ≤ 1 s per lease). Only a ready lease on a hub stream.
    pub async fn thumbnail(&self, lease_id: &str, width: i64) -> rt::Result<Bytes> {
        todo!()
    }
}

// Live devices
impl DeviceService {
    /// Ask hosts (one, or every one) for their live devices: a ready lease whose device is gone (absent from two lists in a row)
    /// becomes lost, and the agent's next call answers `DEVICE_LOST`. A host that cannot list right now is skipped. It starts now,
    /// awaited or not.
    pub fn reconcile_devices(&self, host_id: Option<&str>) -> Promise<()> {
        todo!()
    }
}

// Port forwards
impl DeviceService {
    /// A lease's port forwards now (`GET device_routes::forwards`).
    pub fn lease_forwards(&self, lease_id: &str) -> rt::Result<Vec<DevicePortForward>> {
        todo!()
    }

    /// Forward one more port of a ready lease's device to its chat's project (`POST device_routes::forwards`, `device_forward_port`).
    pub async fn add_lease_forward(&self, lease_id: &str, request: AddDevicePortForwardRequest) -> rt::Result<Vec<DevicePortForward>> {
        todo!()
    }

    /// Stop one port forward (`DELETE device_routes::forward`).
    pub async fn remove_lease_forward(&self, lease_id: &str, device_port: i64) -> rt::Result<Vec<DevicePortForward>> {
        todo!()
    }
}

// The agent tools
#[async_trait(?Send)]
impl DeviceToolsPort for DeviceService {
    fn tool_list(&self, thread_id: &str) -> rt::Result<DeviceToolList> {
        todo!()
    }

    /// Whether `open_device` would rent a host now, and whether the owner's standing approval covers it (no card) or not (its spend
    /// card).
    fn tool_plan_open(&self, thread_id: &str, platform: DevicePlatform) -> rt::Result<DeviceOpenPlan> {
        todo!()
    }

    async fn tool_open(&self, thread_id: &str, input: DeviceToolOpenInput, signal: &AbortSignal) -> rt::Result<DeviceToolOpenResult> {
        todo!()
    }

    async fn tool_action(&self, thread_id: &str, device: Option<&str>, input: DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceToolActionResult> {
        todo!()
    }

    async fn tool_install(&self, thread_id: &str, input: DeviceToolInstallInput, signal: &AbortSignal) -> rt::Result<DeviceToolInstallResult> {
        todo!()
    }

    async fn tool_close(&self, thread_id: &str, input: DeviceToolCloseInput) -> rt::Result<DeviceToolCloseResult> {
        todo!()
    }

    /// `device_forward_port`: list, add or remove one of this chat's device's port forwards.
    async fn tool_forward(&self, thread_id: &str, input: DeviceToolForwardInput) -> rt::Result<DeviceToolForwardResult> {
        todo!()
    }
}
