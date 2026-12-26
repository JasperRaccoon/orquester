//! Port of apps/daemon/src/boxes/service/index.ts
//!
//! The box service (spec §8, §9, §12, §13): records, registry, lifecycle, reconciler, project integration, settings and routes, behind one
//! [`create_box_service`]. The hub, provider adapters, bootstrap, Tailscale, config sync, tooling and the Blacksmith GitHub driver are injected
//! (`boxes::contracts` and the interfaces below).
//!
//! The plugin switch (`EPHEMERAL_VMS_PLUGIN_ID`): while it is off nothing new is created or changed through the routes. Boxes that exist keep running and
//! stay managed: the reconciler keeps running (time limits, destroy retries, gone instances; no setup is resumed) as long as any record is not `destroyed`,
//! the plugin page lists them, and they are destroyed through `DELETE /api/boxes/:id` (temporary boxes), their project's delete, or the programmatic
//! [`BoxService::destroy_box`] (chat close, the agent).
use fastify::Fastify;
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxKind, BoxProviderId, BoxSummary, BoxesResponse};
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxHub, BoxProviderRegistry, BoxToolingProvisioner, BuildBootstrap, TailscaleKeys};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxAgentClis, BoxClock, BoxLifecycle, CurrentAgentBuild};
use orq_boxes_service_1::boxes::service::projects::BoxProjects;
use orq_boxes_service_1::boxes::service::settings::BoxSettings;
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale};
use orq_root_4::boxes::service::box_exec::BoxSetupLog;
use orq_root_4::boxes::service::registry::StoreBoxRegistry;
use orq_root_4::boxes::service::store::BoxStore;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::Subscription;
use rt::{LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::machines::ports::MachineAccessPort;
use byo::ByoMachines;
use reconciler::BoxReconciler;

pub mod byo;
pub mod daemon_wiring;
pub mod known_hosts;
pub mod mcp_run_in_box;
pub mod reconciler;
pub mod routes;
pub mod testing;

pub use orq_boxes_providers_2::boxes::providers::blacksmith::{DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
pub use orq_boxes_service_1::boxes::service::lifecycle::{BoxGitAccess, DeviceHostPreparer, ManagedAgentHome};
pub use orq_boxes_service_1::boxes::service::projects::is_box_location;
pub use orq_boxes_service_1::boxes::service::settings::{BlacksmithCheck, BlacksmithSetupDriver, BoxHostingAccounts, TailscaleCredentials};
pub use orq_root_4::boxes::service::errors::BoxError;
pub use orq_root_4::boxes::service::store::BoxRecordStore;
pub use routes::send_box_error;

/// What [`create_box_service`] uses.
#[derive(Clone)]
pub struct BoxServiceDeps {
    pub base_dir: String,
    pub providers: BoxProviderRegistry,
    pub hub: Rc<dyn BoxHub>,
    pub build_bootstrap: BuildBootstrap,
    /// A `TailscaleKeys` over the stored Tailscale credentials.
    pub tailscale: Rc<dyn Fn(TailscaleCredentials) -> Rc<dyn TailscaleKeys>>,
    /// `None`: the `config` setup step is skipped with a message.
    pub config_sync: Option<Rc<dyn BoxConfigSync>>,
    /// `None`: the `tooling` setup step is skipped with a message.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    pub accounts: Rc<dyn BoxHostingAccounts>,
    pub git: Rc<dyn BoxGitAccess>,
    /// Every managed agent account home (the `config` step syncs each).
    pub managed_agent_homes: Rc<dyn Fn() -> Vec<ManagedAgentHome>>,
    /// `None`: the `agents` setup step is skipped with a message.
    pub agent_clis: Option<Rc<dyn BoxAgentClis>>,
    pub blacksmith: Option<Rc<dyn BlacksmithSetupDriver>>,
    /// The `orq-agent` builds boxes download; a create is refused while there are none. `None`: not checked.
    pub agent_builds: Option<CurrentAgentBuild>,
    pub plugin_enabled: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<bool>>>,
    /// The subscription's `off()` ends it.
    pub on_plugin_change: Rc<dyn Fn(Rc<dyn Fn(bool)>) -> Subscription>,
    /// `(channel, type, payload)`.
    pub publish: Rc<dyn Fn(&str, &str, Value)>,
    /// The daemon's configured public origin, when it has one (the default public URL).
    pub public_origin: Rc<dyn Fn() -> Option<String>>,
    /// Tailscale on this machine (Connection's status line and "Set up for me"). `None`: not reported.
    pub local_tailscale: Option<Rc<dyn LocalTailscale>>,
    /// Where the daemon's HTTP transport listens.
    pub daemon_http: Option<Rc<dyn Fn() -> DaemonHttpAddress>>,
    /// Default `system_clock()`.
    pub clock: Option<Rc<dyn BoxClock>>,
    /// Default the console.
    pub logger: Option<Rc<dyn Logger>>,
}

/// What an agent chat rents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateTemporaryBoxRequest {
    /// The agent-chat thread that rents it (`None`: the Blacksmith test run).
    pub thread_id: Option<String>,
    pub kind: BoxKind,
    pub provider: Option<BoxProviderId>,
    pub size: Option<String>,
    pub region: Option<String>,
    /// A `BoxImageOffer.id`, when the provider offers a choice for the kind.
    pub image: Option<String>,
    pub lifetime_minutes: i64,
    pub purpose_note: String,
}

/// A device host the device service rents (devices spec §6.3): purpose `device-host`, no chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateDeviceHostBoxRequest {
    pub kind: BoxKind,
    pub provider: BoxProviderId,
    pub size: String,
    pub image: Option<String>,
    pub lifetime_minutes: i64,
    /// "iPhone & iPad simulators".
    pub purpose_note: String,
}

const MAX_PURPOSE_NOTE: usize = 200;

/// The box service. Made by [`create_box_service`].
pub struct BoxService {
    pub registry: Rc<StoreBoxRegistry>,
    /// Bring-your-own machines: pairing, settings, removal (and the hub's pair route).
    pub byo: Rc<ByoMachines>,
    /// The record store the hub reads and updates.
    pub records: Rc<dyn BoxRecordStore>,
    pub projects: Rc<BoxProjects>,
    pub settings: Rc<BoxSettings>,
    this: Weak<Self>,
    deps: BoxServiceDeps,
    clock: Rc<dyn BoxClock>,
    logger: Rc<dyn Logger>,
    store: Rc<BoxStore>,
    log: Rc<BoxSetupLog>,
    lifecycle: Rc<BoxLifecycle>,
    reconciler: Rc<BoxReconciler>,
    /// Shared with the parts that ask whether the plugin is on.
    enabled: Rc<Cell<bool>>,
    started: Cell<bool>,
    /// Clients get the whole list after any change, coalesced per tick.
    boxes_queued: Rc<Cell<bool>>,
    providers_queued: Rc<Cell<bool>>,
    /// Shared with the lifecycle, which asks for it per setup.
    device_host_preparer: Rc<RefCell<Option<DeviceHostPreparer>>>,
    machine_access: RefCell<Option<Rc<dyn MachineAccessPort>>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    blacksmith_test: RefCell<Option<Promise<()>>>,
    background: RefCell<Vec<(u64, Promise<()>)>>,
}
impl BoxService {
    /// The plugin is on.
    pub fn enabled(&self) -> bool {
        self.enabled.get()
    }
    /// Machines (tailnet machines spec §4.1.6): the owner's per-machine policy, read by the box routes so an agent is offered only the machines it may run
    /// commands on (only `allows_box` is used). `None` (the default): every one.
    pub fn set_machine_access(&self, access: Option<Rc<dyn MachineAccessPort>>) {
        self.machine_access.replace(access);
    }
    pub fn machine_access(&self) -> Option<Rc<dyn MachineAccessPort>> {
        self.machine_access.borrow().clone()
    }
    pub fn register_routes(self: &Rc<Self>, app: &Fastify) {
        routes::register_box_routes(app, self.clone());
    }
    /// Load the stores, follow the plugin switch; the reconciler runs while it is on or any box is not destroyed.
    pub async fn start(self: &Rc<Self>) {
        todo!()
    }
    /// Stop timers and setup runs (records stay; the next start resumes them); queued writes land.
    pub async fn stop(&self) {
        todo!()
    }
    /// The plugin page's list and totals.
    pub fn boxes_response(&self) -> BoxesResponse {
        todo!()
    }
    /// Tell clients the box list changed without a record changing (a lent login's status). Coalesced.
    pub fn publish_changed(&self) {
        todo!()
    }
    /// The box's setup log.
    pub async fn setup_log(&self, box_id: &str) -> Result<String> {
        self.log.read(box_id).await
    }
    /// Persist a temporary box's record and start its setup in the background; resolves with its summary once the record exists (readiness and failure
    /// arrive as registry changes).
    pub async fn start_temporary_box(&self, request: CreateTemporaryBoxRequest) -> Result<BoxSummary> {
        todo!()
    }
    /// Create a temporary box and resolve once it is ready (fails, torn down, when setup fails). Aborting destroys it.
    pub async fn create_temporary_box(&self, request: CreateTemporaryBoxRequest, signal: Option<AbortSignal>) -> Result<BoxSummary> {
        todo!()
    }
    /// `message`: the destroyed box's reason line instead of the reason's own (a device host torn down for idleness).
    pub async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Result<BoxSummary> {
        todo!()
    }
    /// Devices: persist a device-host box's record and start its setup (create, connect, `devices`, ready) in the background; resolves with its summary
    /// once the record exists.
    pub async fn start_device_host_box(&self, request: CreateDeviceHostBoxRequest) -> Result<BoxSummary> {
        todo!()
    }
    /// Devices: who runs the `devices` setup step of device-host boxes (the device service while it runs; `None`: nobody).
    pub fn set_device_host_preparer(&self, preparer: Option<DeviceHostPreparer>) {
        self.device_host_preparer.replace(preparer);
    }
    /// Start the setup's test run: a macOS box made and destroyed in the background; the `test` step tells how it goes.
    pub async fn start_blacksmith_test(self: &Rc<Self>) -> Result<()> {
        todo!()
    }
    /// Start the Blacksmith device-cache workflow for one OS (the device service's "Warm caches"); resolves its run id. Bills the org for the run.
    pub async fn dispatch_device_cache_warm(&self, request: &DeviceCacheWarmRequest) -> Result<DeviceCacheWarmRun> {
        todo!()
    }
    /// A device-cache run's state, by the run id [`Self::dispatch_device_cache_warm`] returned.
    pub async fn device_cache_warm_status(&self, run_id: &str) -> Result<DeviceCacheWarmStatus> {
        self.settings.device_cache_warm_status(run_id).await
    }
    /// One reconcile pass now.
    pub async fn reconcile_now(&self) -> Result<()> {
        self.reconciler.run_once().await.map(drop)
    }
    /// Every background setup and destroy has finished (tests).
    pub async fn settled(&self) {
        todo!()
    }
}

/// The service over `deps`; nothing runs until [`BoxService::start`].
pub fn create_box_service(deps: BoxServiceDeps) -> Rc<BoxService> {
    todo!()
}
