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
use orq_api_5::api_pkg::{
    BOX_PROVIDERS_CHANGED_EVENT, BOXES_CHANGED_EVENT, BOXES_CHANNEL, BlacksmithSetupStepId, BlacksmithSetupStepState, BoxDestroyedReason, BoxErrorCode, BoxKind,
    BoxProviderId, BoxPurpose, BoxSummary, BoxesResponse,
};
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxHub, BoxProviderRegistry, BoxRegistry, BoxToolingProvisioner, BuildBootstrap, TailscaleKeys};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxAgentClis, BoxClock, BoxLifecycle, BoxLifecycleDeps, CreateBoxSpec, CurrentAgentBuild, system_clock};
use orq_boxes_service_1::boxes::service::placement::{Placement, PlacementRequest, resolve_placement};
use orq_boxes_service_1::boxes::service::projects::{BoxProjects, BoxProjectsDeps};
use orq_boxes_service_1::boxes::service::settings::{BoxSettings, BoxSettingsDeps, StoredStep};
use orq_boxes_service_1::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::box_exec::BoxSetupLog;
use orq_root_4::boxes::service::errors::{BoxServiceErrorCode, error_line};
use orq_root_4::boxes::service::registry::{StoreBoxRegistry, project_deleted};
use orq_root_4::boxes::service::store::{BlacksmithSettingsRecord, BoxStore, BoxStoreOptions, SectionChange};
use orq_root_4::boxes::service::summary::{boxes_totals, is_active_record, utc_month_start};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::Subscription;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, json, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::machines::ports::MachineAccessPort;
use byo::{ByoMachines, ByoMachinesDeps, TemporaryLease};
use reconciler::{BoxReconciler, BoxReconcilerDeps};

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

fn disabled() -> Error {
    BoxError::new(409, BoxErrorCode::BoxesDisabled, "Ephemeral AI VMs is turned off in Settings → Plugins.").into()
}

fn invalid(message: &str) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

/// One line, cut to [`MAX_PURPOSE_NOTE`].
fn purpose_note(note: &str) -> String {
    str16::slice(&rt::re!(r"\s+", "g").replace(str16::trim(note), " "), 0, MAX_PURPOSE_NOTE as i64).into_owned()
}

fn id_value(id: Option<String>) -> Value {
    id.map_or(Value::Null, Value::from)
}

/// The spec of a box at `placement`, for a purpose other than a project.
fn rental_spec(purpose: BoxPurpose, placement: Placement, thread_id: Option<String>, purpose_note: Option<String>) -> CreateBoxSpec {
    CreateBoxSpec {
        purpose,
        kind: placement.kind,
        provider: placement.adapter.id(),
        size: placement.size.id,
        size_label: placement.size.label,
        region: placement.region.id,
        region_label: placement.region.label,
        image: placement.image,
        hourly_usd: placement.size.hourly_usd,
        lifetime_minutes: placement.lifetime_minutes,
        project: None,
        thread_id,
        purpose_note,
    }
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
        self.store.load().await;
        self.prune_old_records().await;
        let this = Rc::downgrade(self);
        let changed = self.registry.on_change(Rc::new(move |_| {
            let Some(this) = this.upgrade() else { return };
            this.publish_changed();
            this.follow_activity();
            this.reconciler.arm_deadline();
        }));
        let this = Rc::downgrade(self);
        let linked = self.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
            let Some(this) = this.upgrade() else { return };
            this.reconciler.connection_changed(box_id, connected);
            let box_id = box_id.to_owned();
            rt::spawn(async move {
                if let Err(error) = this.lifecycle.connection_changed(&box_id, connected).await {
                    this.logger.warn(&format!("Box {box_id}: could not record the connection change {}", error_line(&error)));
                }
            })
            .detach();
        }));
        let this = Rc::downgrade(self);
        let switched = (self.deps.on_plugin_change)(Rc::new(move |enabled| {
            if let Some(this) = this.upgrade() {
                this.set_enabled(enabled);
            }
        }));
        self.unsubscribers.borrow_mut().extend([changed, linked, switched]);
        self.started.set(true);
        self.enabled.set((self.deps.plugin_enabled)().await.unwrap_or(false));
        self.follow_activity();
        self.publish_changed();
        self.publish_providers();
    }
    /// The reconciler runs while the plugin is on, or while any box may still bill: no box is left unmanaged.
    fn follow_activity(&self) {
        if self.started.get() && (self.enabled.get() || self.store.list().iter().any(|record| is_active_record(record))) {
            self.reconciler.start();
        } else {
            self.reconciler.stop();
        }
    }
    fn set_enabled(&self, next: bool) {
        if self.enabled.replace(next) == next {
            return;
        }
        self.follow_activity();
        self.publish_changed();
        self.publish_providers();
    }
    /// Destroyed boxes from before last month whose project (if any) is gone too: no total counts them any more.
    async fn prune_old_records(&self) {
        let last_month = utc_month_start(utc_month_start(self.clock.now()) - 1);
        let old = |record: &Rc<StoredBox>| {
            let destroyed_at = record.destroyed_at.as_ref().and_then(Option::as_deref).filter(|at| record.state == "destroyed" && !at.is_empty());
            destroyed_at.and_then(rt::date::parse_ms).is_some_and(|at| at < last_month)
                && (record.purpose != BoxPurpose::Project.as_str() || project_deleted(record))
        };
        let ids: Vec<String> = self.store.list().iter().filter(|record| old(record)).map(|record| record.id.clone()).collect();
        if let Err(error) = self.store.remove(&ids).await {
            self.logger.warn(&format!("Could not prune old box records {}", error_line(&error)));
        }
    }
    /// Stop timers and setup runs (records stay; the next start resumes them); queued writes land.
    pub async fn stop(&self) {
        for unsubscribe in self.unsubscribers.take() {
            unsubscribe.off();
        }
        self.started.set(false);
        self.reconciler.stop();
        self.lifecycle.stop();
        self.enabled.set(false);
        self.store.flush().await;
        self.log.flush().await;
    }
    /// The plugin page's list and totals.
    pub fn boxes_response(&self) -> BoxesResponse {
        BoxesResponse { boxes: self.registry.summaries(), totals: boxes_totals(&self.store.list(), self.clock.now()) }
    }
    /// Tell clients the box list changed without a record changing (a lent login's status). Coalesced.
    pub fn publish_changed(&self) {
        self.publish_soon(&self.boxes_queued, BOXES_CHANGED_EVENT, |this| json::to_value(&this.boxes_response()));
    }
    fn publish_providers(&self) {
        self.publish_soon(&self.providers_queued, BOX_PROVIDERS_CHANGED_EVENT, |this| json::to_value(&this.settings.providers_response()));
    }
    /// Publishes `payload` once this turn's work is done, once per `queued`.
    fn publish_soon(&self, queued: &Rc<Cell<bool>>, event: &'static str, payload: fn(&Self) -> Value) {
        if queued.replace(true) {
            return;
        }
        let (this, queued) = (self.this.clone(), queued.clone());
        rt::spawn(async move {
            // `setImmediate`.
            rt::promise::tick().await;
            queued.set(false);
            if let Some(this) = this.upgrade() {
                (this.deps.publish)(BOXES_CHANNEL, event, payload(&this));
            }
        })
        .detach();
    }
    /// The box's setup log.
    pub async fn setup_log(&self, box_id: &str) -> Result<String> {
        self.log.read(box_id).await
    }
    /// Persist a temporary box's record and start its setup in the background; resolves with its summary once the record exists (readiness and failure
    /// arrive as registry changes).
    pub async fn start_temporary_box(&self, request: CreateTemporaryBoxRequest) -> Result<BoxSummary> {
        if !self.enabled.get() {
            return Err(disabled());
        }
        if request.thread_id.as_deref() == Some("") {
            return Err(invalid("`threadId` must be the chat's id."));
        }
        let note = purpose_note(&request.purpose_note);
        if note.is_empty() {
            return Err(invalid("Say in a few words what the box is for."));
        }
        let placement = PlacementRequest {
            kind: request.kind.as_str().into(),
            provider: request.provider.map_or(Value::Null, |provider| provider.as_str().into()),
            size: id_value(request.size),
            region: id_value(request.region),
            image: id_value(request.image),
            lifetime_minutes: request.lifetime_minutes.into(),
            explicit: false,
            lifetime_required: true,
        };
        let placement = resolve_placement(&self.settings, &placement).await?;
        if placement.adapter.id() == BoxProviderId::Byo {
            // The owner's own machine, lent to the chat until its time limit (the owner approved it on the card).
            let lease = TemporaryLease { thread_id: request.thread_id, purpose_note: note, lifetime_minutes: placement.lifetime_minutes };
            let leased = self.byo.lease_temporary(&placement.size.id, lease).await?;
            return self.shown(&leased, "The machine's record cannot be shown.");
        }
        let record = self.lifecycle.create(rental_spec(BoxPurpose::Temporary, placement, request.thread_id, Some(note))).await?;
        self.shown(&record, "The new box's record cannot be shown.")
    }
    /// The record's summary; a 500 saying `problem` when it has none.
    fn shown(&self, record: &StoredBox, problem: &str) -> Result<BoxSummary> {
        self.registry.summarize(record).ok_or_else(|| BoxError::new(500, BoxServiceErrorCode::BoxesUnavailable, problem).into())
    }
    /// Create a temporary box and resolve once it is ready (fails, torn down, when setup fails). Aborting destroys it.
    pub async fn create_temporary_box(&self, request: CreateTemporaryBoxRequest, signal: Option<AbortSignal>) -> Result<BoxSummary> {
        let throw_if_aborted = || signal.as_ref().map_or(Ok(()), AbortSignal::throw_if_aborted);
        throw_if_aborted()?;
        let id = self.start_temporary_box(request).await?.id;
        let aborting = signal.as_ref().map(|signal| {
            let (lifecycle, id) = (self.lifecycle.clone(), id.clone());
            signal.on_abort(move |_| lifecycle.destroy(&id, BoxDestroyedReason::Agent, None).detach())
        });
        self.lifecycle.when_provisioned(&id).await;
        if let (Some(signal), Some(listener)) = (&signal, aborting) {
            signal.off(listener);
        }
        throw_if_aborted()?;
        let last = self.store.get(&id);
        match last.as_ref().filter(|last| last.state == "ready") {
            Some(ready) => self.shown(ready, "The new box's record cannot be shown."),
            None => {
                let reason = last.and_then(|last| last.state_reason.clone().flatten()).unwrap_or_else(|| "The box could not be set up.".into());
                Err(BoxError::new(502, BoxErrorCode::BoxProviderError, reason).into())
            }
        }
    }
    /// `message`: the destroyed box's reason line instead of the reason's own (a device host torn down for idleness).
    pub async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Result<BoxSummary> {
        let Some(existing) = self.store.get(box_id) else {
            return Err(BoxError::new(404, BoxErrorCode::BoxNotFound, "No such box.").into());
        };
        // An idle machine of the owner's is removed (Remove machine), never destroyed; a lent one is released below.
        if existing.provider == BoxProviderId::Byo.as_str() && existing.purpose == BoxPurpose::Machine.as_str() {
            let message = "This is one of your own machines: remove it from its row instead.";
            return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, message).into());
        }
        let record = self.lifecycle.destroy(box_id, reason, message).await?;
        self.shown(&record, "The destroyed box's record cannot be shown.")
    }
    /// Devices: persist a device-host box's record and start its setup (create, connect, `devices`, ready) in the background; resolves with its summary
    /// once the record exists.
    pub async fn start_device_host_box(&self, request: CreateDeviceHostBoxRequest) -> Result<BoxSummary> {
        if !self.enabled.get() {
            return Err(disabled());
        }
        if request.provider == BoxProviderId::Byo {
            return Err(invalid("Your own machines become device hosts from their own row, not by renting."));
        }
        let placement = PlacementRequest {
            kind: request.kind.as_str().into(),
            provider: request.provider.as_str().into(),
            size: request.size.into(),
            region: Value::Null,
            image: id_value(request.image),
            lifetime_minutes: request.lifetime_minutes.into(),
            explicit: false,
            lifetime_required: true,
        };
        let placement = resolve_placement(&self.settings, &placement).await?;
        let note = Some(purpose_note(&request.purpose_note)).filter(|note| !note.is_empty());
        let record = self.lifecycle.create(rental_spec(BoxPurpose::DeviceHost, placement, None, note)).await?;
        self.shown(&record, "The new box's record cannot be shown.")
    }
    /// Devices: who runs the `devices` setup step of device-host boxes (the device service while it runs; `None`: nobody).
    pub fn set_device_host_preparer(&self, preparer: Option<DeviceHostPreparer>) {
        self.device_host_preparer.replace(preparer);
    }
    /// Start the setup's test run: a macOS box made and destroyed in the background; the `test` step tells how it goes.
    pub async fn start_blacksmith_test(self: &Rc<Self>) -> Result<()> {
        if !self.settings.blacksmith_ready() {
            return Err(BoxError::new(409, BoxErrorCode::BoxProviderNotConfigured, "Finish the Blacksmith setup steps first.").into());
        }
        if self.blacksmith_test.borrow().is_some() {
            return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, "A test run is already in progress.").into());
        }
        self.test_step(BlacksmithSetupStepState::Running, "Starting a test macOS box…").await?;
        let done = Deferred::new();
        self.blacksmith_test.replace(Some(done.promise()));
        let id = self.track(done.promise());
        let this = self.clone();
        rt::spawn(async move {
            if let Err(error) = this.run_blacksmith_test().await {
                _ = this.test_step(BlacksmithSetupStepState::Failed, &error_line(&error)).await;
            }
            this.blacksmith_test.replace(None);
            this.background.borrow_mut().retain(|(tracked, _)| *tracked != id);
            done.resolve(());
        })
        .detach();
        Ok(())
    }
    async fn test_step(&self, state: BlacksmithSetupStepState, message: &str) -> Result<()> {
        self.settings.set_blacksmith_step(BlacksmithSetupStepId::Test, StoredStep { state, message: Some(message.into()), action_url: None }).await
    }
    async fn run_blacksmith_test(&self) -> Result<()> {
        let request = CreateTemporaryBoxRequest {
            thread_id: None,
            kind: BoxKind::Macos,
            provider: Some(BoxProviderId::Blacksmith),
            size: None,
            region: None,
            image: None,
            lifetime_minutes: 30,
            purpose_note: "Blacksmith setup test run".into(),
        };
        let created = self.create_temporary_box(request, None).await?;
        self.destroy_box(&created.id, BoxDestroyedReason::Deleted, None).await?;
        let at = rt::date::iso(self.clock.now());
        let tested = move |setup: &mut BlacksmithSettingsRecord| {
            setup.tested_at = Some(at);
            Ok(SectionChange::Keep)
        };
        self.store.update_blacksmith(tested).await?;
        self.test_step(BlacksmithSetupStepState::Ok, "orq-agent connected from the runner; the test box was destroyed.").await
    }
    /// Work [`Self::settled`] waits for; whoever settles `promise` first takes the returned id out of `background`.
    fn track(&self, promise: Promise<()>) -> u64 {
        let mut background = self.background.borrow_mut();
        let id = background.last().map_or(0, |(id, _)| id + 1);
        background.push((id, promise));
        id
    }
    /// Start the Blacksmith device-cache workflow for one OS (the device service's "Warm caches"); resolves its run id. Bills the org for the run.
    pub async fn dispatch_device_cache_warm(&self, request: &DeviceCacheWarmRequest) -> Result<DeviceCacheWarmRun> {
        if !self.enabled.get() {
            return Err(disabled());
        }
        self.settings.dispatch_device_cache_warm(request).await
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
        loop {
            let running: Vec<Promise<()>> = self.background.borrow().iter().map(|(_, promise)| promise.clone()).collect();
            rt::promise::all_settled(running).await;
            self.lifecycle.settled().await;
            self.reconciler.settled().await;
            self.settings.blacksmith_checks_settled().await;
            self.store.flush().await;
            self.log.flush().await;
            if self.background.borrow().is_empty() {
                return;
            }
        }
    }
}

/// The service over `deps`; nothing runs until [`BoxService::start`].
pub fn create_box_service(deps: BoxServiceDeps) -> Rc<BoxService> {
    Rc::new_cyclic(|this: &Weak<BoxService>| {
        let clock = deps.clock.clone().unwrap_or_else(system_clock);
        let logger = deps.logger.clone().unwrap_or_else(rt::console::console);
        let now: Rc<dyn Fn() -> i64> = {
            let clock = clock.clone();
            Rc::new(move || clock.now())
        };
        let store = BoxStore::new(BoxStoreOptions { base_dir: deps.base_dir.clone(), logger: Some(logger.clone()), now: Some(now.clone()) });
        let registry = StoreBoxRegistry::new(store.clone(), deps.hub.clone(), deps.providers.clone(), now.clone());
        let log = Rc::new(BoxSetupLog::new(&deps.base_dir, Some(logger.clone())));
        let enabled = Rc::new(Cell::new(false));
        let is_enabled: Rc<dyn Fn() -> bool> = {
            let enabled = enabled.clone();
            Rc::new(move || enabled.get())
        };
        // `f(service)` for the parts the service is made of.
        let with_service = |f: fn(&BoxService)| -> Rc<dyn Fn()> {
            let this = this.clone();
            Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    f(&this);
                }
            })
        };
        let connected: Rc<dyn Fn(&str) -> bool> = {
            let hub = deps.hub.clone();
            Rc::new(move |box_id| hub.get(box_id).is_some_and(|connection| connection.connected()))
        };
        let settings = BoxSettings::new(BoxSettingsDeps {
            store: store.clone(),
            providers: deps.providers.clone(),
            tailscale: deps.tailscale.clone(),
            accounts: deps.accounts.clone(),
            blacksmith: deps.blacksmith.clone(),
            public_origin: deps.public_origin.clone(),
            local_tailscale: deps.local_tailscale.clone(),
            daemon_http: deps.daemon_http.clone(),
            clock: clock.clone(),
            logger: logger.clone(),
            providers_changed: with_service(BoxService::publish_providers),
            connected: Some(connected),
        });
        let device_host_preparer: Rc<RefCell<Option<DeviceHostPreparer>>> = Rc::default();
        let run_soon = with_service(|service| service.reconciler.request_run().detach());
        let preparer = device_host_preparer.clone();
        let lifecycle = BoxLifecycle::new(BoxLifecycleDeps {
            base_dir: deps.base_dir.clone(),
            store: store.clone(),
            providers: deps.providers.clone(),
            hub: deps.hub.clone(),
            build_bootstrap: deps.build_bootstrap.clone(),
            connectivity: settings.clone(),
            config_sync: deps.config_sync.clone(),
            tooling: deps.tooling.clone(),
            git: deps.git.clone(),
            managed_agent_homes: deps.managed_agent_homes.clone(),
            agent_clis: deps.agent_clis.clone(),
            setup_log: log.clone(),
            clock: clock.clone(),
            logger: logger.clone(),
            on_provider_error: Rc::new(move |_| run_soon()),
            agent_builds: deps.agent_builds.clone(),
            device_host_preparer: Some(Rc::new(move || preparer.borrow().clone())),
        });
        let reconciler = BoxReconciler::new(BoxReconcilerDeps {
            store: store.clone(),
            providers: deps.providers.clone(),
            hub: deps.hub.clone(),
            lifecycle: lifecycle.clone(),
            connectivity: settings.clone(),
            clock: clock.clone(),
            logger: logger.clone(),
            enabled: is_enabled.clone(),
            publish_changed: with_service(BoxService::publish_changed),
        });
        let summaries = registry.clone();
        let byo = ByoMachines::new(ByoMachinesDeps {
            store: store.clone(),
            hub: deps.hub.clone(),
            settings: settings.clone(),
            lifecycle: lifecycle.clone(),
            setup_log: log.clone(),
            clock: clock.clone(),
            logger: logger.clone(),
            enabled: is_enabled.clone(),
            summarize: Rc::new(move |record| summaries.summarize(record)),
        });
        let machines = byo.clone();
        let projects = BoxProjects::new(BoxProjectsDeps {
            store: store.clone(),
            registry: registry.clone(),
            lifecycle: lifecycle.clone(),
            settings: settings.clone(),
            accounts: deps.accounts.clone(),
            enabled: is_enabled,
            now,
            lease_machine: Rc::new(move |box_id, project| {
                let machines = machines.clone();
                Box::pin(async move { machines.lease_project(&box_id, project).await })
            }),
        });
        BoxService {
            registry,
            byo,
            records: store.clone(),
            projects,
            settings,
            this: this.clone(),
            deps,
            clock,
            logger,
            store,
            log,
            lifecycle,
            reconciler,
            enabled,
            started: Cell::new(false),
            boxes_queued: Rc::default(),
            providers_queued: Rc::default(),
            device_host_preparer,
            machine_access: RefCell::default(),
            unsubscribers: RefCell::default(),
            blacksmith_test: RefCell::default(),
            background: RefCell::default(),
        }
    })
}

#[cfg(test)]
#[path = "blacksmith_route_test.rs"]
mod blacksmith_route_test;
#[cfg(test)]
#[path = "lifecycle_test.rs"]
mod lifecycle_test;
#[cfg(test)]
#[path = "summary_test.rs"]
mod summary_test;
