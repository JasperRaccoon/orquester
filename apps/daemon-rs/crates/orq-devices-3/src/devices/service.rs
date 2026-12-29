//! Port of apps/daemon/src/devices/service.ts: the device service: one per daemon while the "Device simulators"
//! plugin is on (`wiring.rs` builds and disposes it). It owns
//!
//! - the hosts, through the factories `wiring.rs` hands it ([`DeviceHostRegistry`]);
//! - the settings (`devices.json`) and the leases (`device-leases.json`, the durable record);
//! - lease placement (`pool.rs`; the pool queue, rentals, spend and drains: `pool_actor.rs`), the lease and controller rules
//!   (`leases.rs`), setup jobs, the action log (`action_log.rs`) and kept screenshots (`screenshots.rs`);
//! - the live-device reconcile: each host's `list_devices` on its changes and every [`DEVICE_SWEEP_MS`]; a ready lease whose device
//!   vanished is lost;
//! - the agent tools' operations ([`DeviceToolsPort`], reached through `DaemonApi`);
//! - port forwards from leased devices to their chat's project, Metro automatically (`forwards.rs`),
//!   closed with the lease;
//! - visibility: with the machines registry's port, a host on a Hidden machine or one with "Device
//!   simulators" off is in no summary, no placement and no tool answer, and naming it reads like an unknown host (its factory drops it
//!   too: `hosts/box_host.rs`).
//!
//! Host internals (booting, streams, agent-device) stay behind `DeviceHost` and the action executor. Every change is published on
//! `DEVICES_CHANNEL` through `publish`; [`DeviceService::events`] emits when the devices toolset's availability may have changed.
//!
//! Shared as `Rc<DeviceService>`; it keeps a `Weak` to itself, so every method takes `&self`. The operations below that change state
//! do so before their first await, as in TS: `rt::spawn` one that is not awaited at once.
use super::action_log::{DeviceActionDraft, DeviceActionLog, DeviceActionLogOptions};
use super::forwards::{DeviceForwardLink, DeviceForwardRequest, DeviceForwardTarget, DeviceForwards, DeviceForwardsDeps, DeviceMachine, stored_forwards};
use super::machine_access::{DeviceMachineAccess, box_allows_devices, machine_id_of_box};
use super::screenshots::{DeviceScreenshotImage, DeviceScreenshots};
use super::thumbnails::{DeviceThumbnails, DeviceThumbnailsDeps, ThumbnailError, ThumbnailSource};
use super::user_actions::{UserActionContext, run_user_action};
use async_trait::async_trait;
use bytes::Bytes;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AddDevicePortForwardRequest, DEFAULT_DEVICE_PROFILE, DEVICE_PLATFORM_LABELS, DEVICE_PLATFORMS, DEVICE_PROFILES, DEVICE_QUEUED_HOST_ID,
    DEVICE_STREAM_TICKET_TTL_MS, DeviceActionEntry, DeviceActionEventPayload, DeviceActionInput, DeviceActionKind, DeviceActor, DeviceCacheWarmResponse,
    DeviceController, DeviceHostDrainReason, DeviceHostKind, DeviceHostPoolInfo, DeviceHostStatus, DeviceHostSummary, DeviceHostsResponse,
    DeviceLeaseCloseReason, DeviceLeaseClosedPayload, DeviceLeaseEventPayload, DeviceLeaseProgress, DeviceLeaseState, DeviceLeaseSummary, DeviceOpenRequest,
    DevicePlatform, DevicePoolSummary, DevicePoolWaitReason, DevicePortForward, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState,
    DeviceSetupEventPayload, DeviceSetupJob, DeviceSetupJobState, DeviceSetupStep, DeviceSetupStepState, DeviceStreamClient, DeviceStreamKind,
    DeviceStreamRouteKind, DeviceStreamTicketRequest, DeviceStreamTicketResponse, DeviceSummary, DeviceUserActionKind, DeviceUserActionRequest,
    DeviceUserActionResponse, DevicesEventType, DevicesSettings, DevicesSettingsPatch, DevicesSettingsResponse, DevicesStateResponse, device_profile,
    device_routes, validate_device_action_input,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::{DeviceErrorCodeOrGeneric as Code, is_device_error, refusal, released_while_booting};
use orq_devices_1::devices::host::{
    DeviceBootRequest, DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostFactoryStopOptions, DeviceHostProgress, DeviceHostProgressState,
    DeviceHostRegistry, DeviceHostTool, DeviceReleaseOptions, DeviceResearchInfo, DeviceRunOptions, DeviceTicketInput, ProgressFn, device_host_summary,
};
use orq_devices_1::devices::leases::{
    AcquireRequest, HostLeaseChange, LeaseLimits, NewLease, check_acquire, check_agent_action, describe_lease, host_leases_changed, idle_leases,
    is_live_lease, lease_booted, lease_key_of, lease_on_device, new_lease, resolve_lease_handle, to_lease_summary, touch_lease, user_input, with_controller,
};
use orq_devices_1::devices::pool::{Placement, PlacementHost, PlacementInput, choose_placement, host_cap};
use orq_devices_1::devices::pool_actor::{
    DeviceCacheWarmer, DevicePool, DevicePoolDeps, PoolAcquireRequest, PoolAcquired, PoolRefusal, PoolRefusalCode, PoolSpend, PoolWaitHooks,
};
use orq_devices_1::devices::store::{DeviceLeaseStore, DevicePoolStore, DevicePoolStoreOptions, DeviceSettingsStore};
use orq_devices_1::devices::tools_port::{
    DeviceOpenPlan, DeviceToolActionResult, DeviceToolBusy, DeviceToolCloseInput, DeviceToolCloseResult, DeviceToolForwardAction, DeviceToolForwardInput,
    DeviceToolForwardResult, DeviceToolImage, DeviceToolInstallInput, DeviceToolInstallResult, DeviceToolList, DeviceToolOpenInput, DeviceToolOpenResult,
    DeviceToolPlatform, DeviceToolsPort,
};
use orq_devices_2::devices::actions::{DeviceActionContext, DeviceActionExecutor};
use orq_devices_2::devices::screenshot_image::DEVICE_SCREENSHOT_MAX_BASE64_CHARS;
use orq_devices_hosts_2::devices::direct::routes::{StreamRoutesInput, stream_routes};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::FetchFn;
use rt::json::Value;
use rt::path::{is_absolute, is_inside};
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, Promise, fs};
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::Poll;

/// How long `open_device` waits for a device before answering `starting` (9 min).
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
    job: Rc<RefCell<DeviceSetupJob>>,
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
    now: Rc<dyn Fn() -> i64>,
    logger: Rc<dyn Logger>,
    /// Shared with the lease store, whose queued writes read it.
    leases: Rc<RefCell<Vec<StoredDeviceLease>>>,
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
        let logger = deps.logger.clone().unwrap_or_else(rt::console::console);
        let now = deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms));
        let hosts = DeviceHostRegistry::new();
        let leases: Rc<RefCell<Vec<StoredDeviceLease>>> = Rc::default();
        let (settings_store, on_host, publish, access) = (deps.settings_store.clone(), leases.clone(), deps.publish.clone(), deps.machine_access.clone());
        let pool = DevicePool::new(DevicePoolDeps {
            store: deps
                .pool_store
                .clone()
                .unwrap_or_else(|| DevicePoolStore::new(DevicePoolStoreOptions { file: None, logger: Some(logger.clone()) })),
            hosts: hosts.clone(),
            factories: deps.factories.clone(),
            settings: Rc::new(move || settings_store.settings()),
            leases_on: Rc::new(move |host_id| live_leases_on(&on_host.borrow(), host_id)),
            publish: Rc::new(move |summary| publish(DevicesEventType::Pool, rt::json::to_value(&summary))),
            spend: deps.pool_spend.clone(),
            cache_warmer: deps.cache_warmer.clone(),
            now: now.clone(),
            id: deps.id.clone(),
            logger: logger.clone(),
            timers: (deps.idle_timer == Some(false)).then_some(false),
            placeable: Some(Rc::new(move |host| host_allowed(host, access.as_deref()))),
        });
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (saving, holding) = (this.clone(), leases.clone());
            Self {
                events: Emitter::new(),
                hosts,
                pool,
                this: this.clone(),
                action_log: DeviceActionLog::new(DeviceActionLogOptions { now: Some(now.clone()) }),
                thumbnails: DeviceThumbnails::new(DeviceThumbnailsDeps { now: now.clone(), fetch: deps.thumbnail_fetch.clone() }),
                forwards: DeviceForwards::new(DeviceForwardsDeps {
                    link: deps.forward_link.clone(),
                    live: Rc::new(move |lease_id| holding.borrow().iter().any(|lease| lease.id == lease_id && is_live_lease(lease))),
                    logger: logger.clone(),
                    changed: Rc::new(move |lease_id, forwards| {
                        if let Some(service) = saving.upgrade() {
                            service.save_forwards(lease_id, forwards);
                        }
                    }),
                }),
                now,
                deps,
                logger,
                leases,
                progress: RefCell::default(),
                launch_notes: RefCell::default(),
                opening: RefCell::default(),
                waiting_opens: RefCell::default(),
                setups: RefCell::default(),
                unsubscribers: RefCell::default(),
                sweep_timer: RefCell::default(),
                device_sweep_timer: RefCell::default(),
                device_checks: RefCell::default(),
                running: Cell::new(false),
                started: Cell::new(false),
                stopping: Cell::new(false),
            }
        })
    }

    /// Load the stores, start every factory (each adds the hosts it has now), then reconcile: a lease whose boot a restart
    /// interrupted, whose chat is gone or whose host did not come back is lost or released. Never fails for one factory's failure.
    pub async fn start(&self) -> rt::Result<()> {
        if self.started.replace(true) {
            return Ok(());
        }
        self.deps.settings_store.load().await;
        let stored = self.deps.lease_store.load().await;
        self.leases.replace(stored);
        let leases = self.leases.clone();
        self.deps.lease_store.set_snapshot(Rc::new(move || leases.borrow().clone()));
        let this = self.this.clone();
        self.unsubscribers.borrow_mut().push(self.hosts.on_change(move |host_id| {
            if let Some(service) = this.upgrade() {
                service.host_changed(host_id);
            }
        }));
        let ctx = Rc::new(FactoryContext {
            settings: self.deps.settings_store.clone(),
            leases: self.leases.clone(),
            hosts: self.hosts.clone(),
        });
        for factory in &self.deps.factories {
            if let Err(error) = factory.start(ctx.clone()).await {
                self.logger.error(&format!("[devices] the {} host factory failed to start {}", factory.kind(), error.message()));
            }
        }
        self.reconcile().await;
        // Live leases' port forwards are made again once their hosts are ready.
        for lease in self.leases.borrow().iter().filter(|lease| is_live_lease(lease)) {
            self.forwards.restore(&lease.id, &stored_forwards(lease));
        }
        self.pool.start().await;
        if let Some(access) = &self.deps.machine_access {
            // A machine's policy changed: the host list, placement and the agents' view follow at once.
            let this = self.this.clone();
            let changes = access.on_change(Rc::new(move || {
                let Some(service) = this.upgrade().filter(|service| !service.stopping.get()) else { return };
                service.publish_hosts();
                service.pool.kick();
            }));
            self.unsubscribers.borrow_mut().push(changes);
        }
        if self.deps.idle_timer != Some(false) {
            let this = self.this.clone();
            let idle = set_interval(IDLE_SWEEP_MS, move || {
                if let Some(service) = this.upgrade() {
                    rt::spawn(async move { service.sweep_idle().await }).detach();
                }
            });
            self.sweep_timer.replace(Some(idle.unref()));
            let this = self.this.clone();
            let devices = set_interval(DEVICE_SWEEP_MS, move || {
                if let Some(service) = this.upgrade() {
                    service.reconcile_devices(None).detach();
                }
            });
            self.device_sweep_timer.replace(Some(devices.unref()));
        }
        self.running.set(true);
        for host in self.hosts.list() {
            self.ensure_forwards(host.id());
        }
        self.publish_hosts();
        self.events.emit(&());
        Ok(())
    }

    /// Stop: cancel setups and opens, stop the factories (devices keep running, but for `teardown`), flush the stores.
    pub async fn stop(&self, options: DeviceServiceStopOptions) -> rt::Result<()> {
        self.stopping.set(true);
        self.running.set(false);
        for timer in [self.sweep_timer.take(), self.device_sweep_timer.take()].into_iter().flatten() {
            timer.clear();
        }
        self.pool.stop().await;
        let setups: Vec<Rc<SetupRun>> = self.setups.borrow().values().cloned().collect();
        setups.iter().for_each(|run| run.abort.abort());
        let opening: Vec<AbortController> = self.opening.borrow().values().cloned().collect();
        opening.iter().for_each(AbortController::abort);
        let waiting: Vec<Rc<WaitingOpen>> = self.waiting_opens.borrow().values().cloned().collect();
        waiting.iter().for_each(|waiting| waiting.abort.abort());
        self.waiting_opens.borrow_mut().clear();
        for subscription in self.unsubscribers.take() {
            subscription.off();
        }
        for factory in &self.deps.factories {
            if let Err(error) = factory.stop(DeviceHostFactoryStopOptions { teardown: options.teardown }).await {
                self.logger.warn(&format!("[devices] the {} host factory failed to stop {}", factory.kind(), error.message()));
            }
        }
        self.hosts.clear();
        self.forwards.dispose().await;
        self.flush().await;
        self.events.emit(&());
        Ok(())
    }

    /// Resolves once every queued store write has landed.
    pub async fn flush(&self) {
        let writes = [Some(self.deps.lease_store.flush()), Some(self.deps.settings_store.flush()), self.deps.pool_store.as_ref().map(|store| store.flush())];
        for write in writes.into_iter().flatten() {
            write.await;
        }
    }
}

/// What the host factories get of the service.
struct FactoryContext {
    settings: Rc<DeviceSettingsStore>,
    leases: Rc<RefCell<Vec<StoredDeviceLease>>>,
    hosts: Rc<DeviceHostRegistry>,
}
impl DeviceHostFactoryContext for FactoryContext {
    fn settings(&self) -> DevicesSettings {
        self.settings.settings()
    }
    fn active_leases(&self, host_id: &str) -> Vec<StoredDeviceLease> {
        self.leases.borrow().iter().filter(|lease| lease.host_id == host_id && is_live_lease(lease)).cloned().collect()
    }
    fn add_host(&self, host: Rc<dyn DeviceHost>) {
        self.hosts.add(host);
    }
    fn remove_host(&self, host_id: &str) {
        self.hosts.remove(host_id);
    }
}

impl DeviceService {
    /// A lease whose boot a restart interrupted, or whose host did not come back, is lost; one of a closed chat is released.
    async fn reconcile(&self) {
        let now = self.iso();
        let mut changed = false;
        let leases = self.leases.borrow().clone();
        for lease in leases {
            if !self.thread_exists(&lease.thread_id) {
                self.release_thread(&lease.thread_id).await;
                continue;
            }
            if !is_live_lease(&lease) {
                continue;
            }
            let reason = if lease.state == "starting" {
                "Orquester restarted while the device was starting."
            } else if self.hosts.get(&lease.host_id).is_none() {
                "Its host did not come back after Orquester restarted."
            } else {
                continue;
            };
            self.replace(StoredDeviceLease { last_used_at: now.clone(), ..lost(lease, reason) });
            changed = true;
        }
        if changed {
            self.deps.lease_store.persist().detach();
        }
        // A chat with no lease left is only known by its screenshots.
        if let Some(thread_exists) = &self.deps.thread_exists {
            self.deps.screenshots.forget_missing_threads(thread_exists.clone()).await;
        }
    }

    /// Whether the chat still exists, as far as the daemon can tell.
    fn thread_exists(&self, thread_id: &str) -> bool {
        self.deps.thread_exists.as_ref().is_none_or(|exists| exists(thread_id))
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
        let before = self.tools_available();
        let settings = self.deps.settings_store.update(patch).await?;
        for factory in &self.deps.factories {
            factory.settings_changed(&settings);
        }
        self.publish(DevicesEventType::Settings, &DevicesSettingsResponse { settings: settings.clone() });
        self.pool.kick();
        if before != self.tools_available() {
            self.events.emit(&());
        }
        Ok(settings)
    }

    /// Whether the devices toolset is advertised: agents may use devices and a platform is on.
    pub fn tools_available(&self) -> bool {
        if !self.started.get() || self.stopping.get() {
            return false;
        }
        let settings = self.settings();
        settings.agents.enabled && (settings.android.enabled || settings.ios.enabled)
    }
}

// Views
impl DeviceService {
    /// Hosts devices may use now: none on a Hidden machine or one with "Device simulators" off.
    fn visible_hosts(&self) -> Vec<Rc<dyn DeviceHost>> {
        self.hosts.list().into_iter().filter(|host| self.host_allowed(&**host)).collect()
    }

    fn host_allowed(&self, host: &dyn DeviceHost) -> bool {
        host_allowed(host, self.deps.machine_access.as_deref())
    }

    /// A host by id, when devices may use it (else as if there were none).
    fn visible_host(&self, host_id: &str) -> Option<Rc<dyn DeviceHost>> {
        self.hosts.get(host_id).filter(|host| self.host_allowed(&**host))
    }

    /// The machine a host runs on: an own machine's registry id (`ts:` once matched to a tailnet peer, else `box:`); `None` for
    /// rentals and this host. An error when that needs a box id its box has none of.
    fn try_machine_id_of(&self, host: &dyn DeviceHost) -> rt::Result<Option<String>> {
        match host.box_info().filter(|_| host.kind() == DeviceHostKind::Byo) {
            Some(info) => machine_id_of_box(&info.box_id, self.deps.machine_access.as_deref()).map(Some),
            None => Ok(None),
        }
    }

    fn host_summary(&self, host: &dyn DeviceHost) -> DeviceHostSummary {
        let mut summary = device_host_summary(host);
        if let Ok(Some(machine_id)) = self.try_machine_id_of(host) {
            for problem in summary.problems.iter_mut().flatten() {
                problem.machine_id.get_or_insert_with(|| machine_id.clone());
            }
            summary.machine_id = Some(machine_id);
        }
        let leased = live_leases_on(&self.leases.borrow(), host.id());
        // The pool's view (drained by the owner, kept warm, idle since) over what the host reports (drained near its deadline:
        // that reason wins, no Resume undoes it).
        let own = summary.pool.take();
        let pool = self.pool.pool_info(host);
        let drained = |info: &Option<DeviceHostPoolInfo>| info.as_ref().is_some_and(|info| info.draining);
        let draining = drained(&pool) || drained(&own);
        let own_reason = own.as_ref().and_then(|own| own.drain_reason);
        let deadline = drained(&own) && own_reason == Some(DeviceHostDrainReason::Deadline);
        let reason = pool.as_ref().and_then(|pool| pool.drain_reason).or(own_reason);
        summary.pool = pool.or(own).map(|info| DeviceHostPoolInfo {
            draining,
            drain_reason: if deadline {
                Some(DeviceHostDrainReason::Deadline)
            } else {
                reason.or(draining.then_some(DeviceHostDrainReason::Owner))
            },
            ..info
        });
        summary.capacity.used = summary.capacity.used.max(leased);
        summary
    }

    /// The hosts devices may use, as the wire shows them, with the pool's view.
    pub fn host_summaries(&self) -> Vec<DeviceHostSummary> {
        self.visible_hosts().iter().map(|host| self.host_summary(&**host)).collect()
    }

    /// Every device of every ready host (one host's failure leaves it out).
    pub async fn list_devices(&self, signal: Option<&AbortSignal>) -> Vec<DeviceSummary> {
        let lists = self.visible_hosts().into_iter().map(|host| {
            let signal = signal.cloned();
            async move {
                match host.state().status {
                    DeviceHostStatus::Ready => host.list_devices(signal.as_ref()).await.unwrap_or_default(),
                    _ => Vec::new(),
                }
            }
        });
        let mut devices = rt::promise::all_settled(lists).await.concat();
        let leases = self.leases.borrow();
        for device in &mut devices {
            device.lease_id = lease_on_device(&leases, &device.host_id, &device.id).map(|lease| lease.id.clone());
        }
        devices
    }

    /// Leases as the wire shows them (live and lost), oldest first; `thread_id` narrows to one chat's.
    pub fn lease_summaries(&self, thread_id: Option<&str>) -> Vec<DeviceLeaseSummary> {
        let stored: Vec<DeviceLeaseSummary> = self.leases.borrow().iter().filter_map(|lease| self.summary(lease)).collect();
        // Panel Opens still waiting for a host show too (their stand-ins).
        let waiting = self.waiting_opens.borrow();
        let waiting = waiting.values().map(|entry| entry.lease.borrow().clone());
        let mut leases: Vec<DeviceLeaseSummary> =
            stored.into_iter().chain(waiting).filter(|lease| thread_id.is_none_or(|thread_id| lease.thread_id == thread_id)).collect();
        rt::sort::sort_by(&mut leases, |a, b| rt::intl::locale_compare(&a.created_at, &b.created_at));
        leases
    }

    /// One lease, or a waiting Open's stand-in.
    pub fn lease(&self, lease_id: &str) -> Option<DeviceLeaseSummary> {
        if let Some(lease) = self.stored_lease(lease_id) {
            return self.summary(&lease);
        }
        self.waiting_opens.borrow().get(lease_id).map(|waiting| waiting.lease.borrow().clone())
    }

    /// Every setup job, running or finished.
    pub fn setup_jobs(&self) -> Vec<DeviceSetupJob> {
        self.setups.borrow().values().map(|run| run.job.borrow().clone()).collect()
    }

    /// The platform's setup job.
    pub fn setup_job(&self, platform: DevicePlatform) -> Option<DeviceSetupJob> {
        self.setups.borrow().get(platform.as_str()).map(|run| run.job.borrow().clone())
    }

    /// `GET /api/devices`: everything the panel and Settings start from.
    pub fn snapshot(&self) -> DevicesStateResponse {
        DevicesStateResponse {
            enabled: true,
            hosts: self.host_summaries(),
            leases: self.lease_summaries(None),
            profiles: DEVICE_PROFILES.clone(),
            settings: self.settings(),
            setup_jobs: self.setup_jobs(),
            pool: Some(self.pool.summary()),
            local_streams: Some(true),
        }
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
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        let named = host_id.and_then(|host_id| self.visible_host(host_id));
        if let Some(host_id) = host_id
            && !named.as_ref().is_some_and(|named| named.platforms().contains(&platform))
        {
            return Err(refusal(Code::HostNotFound, format!("There is no {label} device host {host_id}.")));
        }
        let running = self.running_setup(&setup_key(named.as_deref(), platform));
        if let Some(running) = running {
            let job = running.job.borrow().clone();
            if named.as_ref().is_some_and(|named| job.host_id != named.id()) {
                return Err(refusal(Code::Unavailable, format!("Another {label} setup is running. Try again when it finishes.")));
            }
            return Ok(job);
        }
        let host = named.or_else(|| {
            self.visible_hosts()
                .into_iter()
                .find(|entry| entry.platforms().contains(&platform) && entry.research().is_none() && entry.state().status != DeviceHostStatus::Disabled)
        });
        let Some(host) = host else {
            return Err(refusal(
                Code::PlatformNotReady,
                match platform {
                    DevicePlatform::Ios => "There is no Mac host to set up yet: opening an iPhone or iPad rents one and prepares it.".to_owned(),
                    DevicePlatform::Android => format!("{label} is off. Turn it on in Settings → Devices first."),
                },
            ));
        };
        let job = self.run_setup(host, platform, actions.map(<[String]>::to_vec)).job.borrow().clone();
        Ok(job)
    }
}

impl DeviceService {
    fn running_setup(&self, key: &str) -> Option<Rc<SetupRun>> {
        self.setups.borrow().get(key).filter(|run| run.job.borrow().state == DeviceSetupJobState::Running).cloned()
    }

    fn run_setup(&self, host: Rc<dyn DeviceHost>, platform: DevicePlatform, actions: Option<Vec<String>>) -> Rc<SetupRun> {
        let wanted = |check: &DeviceReadinessCheck| {
            check.state != DeviceReadinessState::Ok
                && actions.as_ref().is_none_or(|actions| check.fix_action_id.as_ref().is_some_and(|action| actions.contains(action)))
        };
        let steps = host.readiness().checks.into_iter().filter(wanted);
        let job = Rc::new(RefCell::new(DeviceSetupJob {
            id: self.new_id(),
            kind: None,
            url: None,
            platform,
            host_id: host.id().to_owned(),
            state: DeviceSetupJobState::Running,
            steps: steps.map(|check| DeviceSetupStep { id: check.id, label: check.label, state: DeviceSetupStepState::Pending, detail: None }).collect(),
            percent: Some(0.0),
            log_line: None,
            error: None,
            started_at: self.iso(),
            finished_at: None,
        }));
        let abort = AbortController::new();
        let publish: Rc<dyn Fn()> = {
            let (publish, job) = (self.deps.publish.clone(), job.clone());
            Rc::new(move || {
                let payload = rt::json::to_value(&DeviceSetupEventPayload { job: job.borrow().clone() });
                publish(DevicesEventType::Setup, payload);
            })
        };
        let on_progress: ProgressFn = {
            let (publish, job) = (publish.clone(), job.clone());
            Rc::new(move |progress| {
                setup_progress(&mut job.borrow_mut(), progress);
                publish();
            })
        };
        let key = setup_key(Some(&*host), platform);
        let (this, running, signal, finished) = (self.rc(), job.clone(), abort.signal(), publish.clone());
        let done = rt::spawn(async move {
            let result = host.ensure_ready(&signal, on_progress, actions.as_deref()).await;
            // A host that was ready at once ends the job after it was answered and published as running, as an await does in TS.
            rt::promise::tick().await;
            {
                let mut job = running.borrow_mut();
                match &result {
                    Ok(()) => {
                        job.state = DeviceSetupJobState::Done;
                        job.percent = Some(100.0);
                    }
                    Err(error) => {
                        job.state = if signal.aborted() { DeviceSetupJobState::Cancelled } else { DeviceSetupJobState::Failed };
                        job.error = Some(if is_device_error(error) { error.message().to_owned() } else { "The setup failed. See the daemon log.".to_owned() });
                    }
                }
            }
            if let Err(error) = &result
                && !is_device_error(error)
            {
                this.logger.error(&format!("[devices] setup of {} failed {}", host.id(), error.message()));
            }
            {
                let mut job = running.borrow_mut();
                job.finished_at = Some(this.iso());
                let rest = if result.is_ok() { DeviceSetupStepState::Done } else { DeviceSetupStepState::Skipped };
                for step in &mut job.steps {
                    if matches!(step.state, DeviceSetupStepState::Running | DeviceSetupStepState::Pending) {
                        step.state = rest;
                    }
                }
            }
            host.refresh_readiness(None).await.ok();
            finished();
            this.publish_hosts();
        });
        let run = Rc::new(SetupRun { job, done, abort });
        self.setups.borrow_mut().insert(key, run.clone());
        publish();
        run
    }
}

// Leases
impl DeviceService {
    /// Lease a device for a chat: place it (waiting for a starting host, running the setup the owner consented to by enabling the
    /// platform, renting a host when allowed), record the `starting` lease, then boot. Resolves as soon as the lease exists; `done`
    /// follows the boot, which runs whether or not it is awaited.
    pub async fn begin_open(&self, request: OpenLeaseRequest, signal: &AbortSignal, wait: OpenWait) -> rt::Result<OpeningLease> {
        self.assert_running()?;
        if !self.thread_exists(&request.thread_id) {
            return Err(refusal(Code::InvalidArgument, "There is no such chat to lease a device to."));
        }
        let profile = resolve_profile(request.platform, request.profile.as_deref())?;
        // A named host must be one devices may use: a Hidden machine's reads like no host at all.
        if let Some(host_id) = &request.host_id
            && self.visible_host(host_id).is_none()
        {
            return Err(unknown_host(host_id));
        }
        if let (Some(host_id), Some(device_id)) = (&request.host_id, &request.device_id) {
            let existing = lease_on_device(&self.leases.borrow(), host_id, device_id).filter(|lease| lease.thread_id == request.thread_id).cloned();
            if let Some(summary) = existing.and_then(|existing| self.summary(&existing)) {
                return Ok(OpeningLease { lease: summary.clone(), done: Promise::resolved(Ok(summary)) });
            }
        }
        let limits = LeaseLimits { max_per_thread: self.settings().max_leases_per_chat };
        let check = || {
            let asked = AcquireRequest { thread_id: &request.thread_id, host_id: request.host_id.as_deref(), device_id: request.device_id.as_deref() };
            check_acquire(&self.leases.borrow(), asked, limits)
        };
        if let Some(refused) = check() {
            return Err(refused.into());
        }

        let mut placed = self.place(&request, profile, signal, wait.on_wait.as_ref()).await?;
        // Atomic with the lease's record (no await in between): the host must still have a slot; its capacity may have shrunk, or
        // another open landed there while this one waited.
        let mut round = 1;
        while !self.host_has_room(&placed) {
            placed.done();
            if round >= PLACEMENT_ROUNDS {
                return Err(self.capacity_error(request.platform, None));
            }
            placed = self.place(&request, profile, signal, wait.on_wait.as_ref()).await?;
            round += 1;
        }
        // Released (or the chat closed) while it waited: no lease.
        if signal.aborted() {
            placed.done();
            return Err(cancelled());
        }
        let host = placed.host.clone();
        // Placement may have waited: check again right before the lease exists (no await in between).
        if let Some(late) = check() {
            placed.done();
            return Err(late.into());
        }
        let lease = new_lease(NewLease {
            id: wait.lease_id.clone().unwrap_or_else(|| self.new_id()),
            thread_id: request.thread_id.clone(),
            host_id: host.id().to_owned(),
            platform: request.platform,
            profile: profile.id.clone(),
            name: profile.label.clone(),
            os_version: profile.os.clone(),
            opened_by: controller_of(request.opened_by),
            now: self.iso(),
        });
        // The placed lease takes its stand-in's place (same id).
        if let Some(lease_id) = &wait.lease_id {
            self.waiting_opens.borrow_mut().shift_remove(lease_id);
        }
        self.leases.borrow_mut().push(lease.clone());
        // The lease holds the slot now: the pool's reservation goes.
        placed.done();
        self.set_progress(&lease.id, "start-device", &format!("Starting {}", profile.label));
        self.deps.lease_store.persist().detach();
        self.publish_lease(&lease);
        self.publish_hosts();

        let abort = AbortController::new();
        let aborting = abort.clone();
        let listener = signal.on_abort(move |_| aborting.abort());
        self.opening.borrow_mut().insert(lease.id.clone(), abort.clone());
        let (this, booting, signal) = (self.rc(), lease.clone(), signal.clone());
        let done = rt::spawn(async move {
            let booted = this.boot(&booting, host, profile, &request, &abort.signal()).await;
            signal.off(listener);
            this.opening.borrow_mut().shift_remove(&booting.id);
            booted
        });
        let lease = self.summary(&lease).ok_or_else(|| unknown_platform(&lease))?;
        Ok(OpeningLease { lease, done })
    }

    /// The panel's Open: answers once the lease exists or, as soon as placement has to wait (the pool's queue, a host being rented or
    /// started, a setup), at once with a stand-in lease (`starting`, `hostId` `DEVICE_QUEUED_HOST_ID`, the wait as its progress) that
    /// `devices.lease` events carry on: it becomes the placed lease (same id), or `lost` with the reason when placement fails.
    /// Releasing the stand-in ends the wait. Refusals that need no wait (limits, a platform off) still answer as errors. The agent's
    /// `open_device` keeps waiting.
    pub async fn open_queued(&self, request: OpenLeaseRequest) -> rt::Result<DeviceLeaseSummary> {
        let lease_id = self.new_id();
        let abort = AbortController::new();
        let waiting: Deferred<()> = Deferred::new();
        let settled = Rc::new(Cell::new(false));
        let on_wait: Rc<dyn Fn(&str, &str)> = {
            let (this, lease_id, abort, waiting, settled) = (self.this.clone(), lease_id.clone(), abort.clone(), waiting.clone(), settled.clone());
            let request = request.clone();
            Rc::new(move |step, label| {
                let Some(this) = this.upgrade() else { return };
                if this.open_waits(&request, &lease_id, &abort, step, label, settled.get()) {
                    waiting.resolve(());
                }
            })
        };
        let (this, signal, wait) = (self.rc(), abort.signal(), OpenWait { lease_id: Some(lease_id.clone()), on_wait: Some(on_wait) });
        let mut opening = rt::spawn(async move { this.begin_open(request, &signal, wait).await });
        let mut waits = waiting.promise();
        // Whichever came first: placement waits, or the open is through (a wait always comes before the open's end).
        let first = std::future::poll_fn(|cx| match Pin::new(&mut waits).poll(cx) {
            Poll::Ready(()) => Poll::Ready(None),
            Poll::Pending => Pin::new(&mut opening).poll(cx).map(Some),
        })
        .await;
        settled.set(true);
        if let Some(opened) = first {
            return opened.map(|opened| opened.lease);
        }
        let (this, id) = (self.rc(), lease_id.clone());
        rt::spawn(async move {
            if let Err(error) = opening.await {
                this.waiting_open_failed(&id, &error);
            }
        })
        .detach();
        self.lease(&lease_id).ok_or_else(|| rt::Error::type_error("Cannot read properties of undefined (reading 'lease')"))
    }

    /// End a lease: it leaves the store, its log goes, the host tears down what it made (or turns it off with `shutdown`). Resolves
    /// the released lease, or `None` when there was none (or its platform is unknown to this build).
    pub async fn release_lease(&self, lease_id: &str, reason: DeviceLeaseCloseReason, options: ReleaseLeaseOptions) -> Option<DeviceLeaseSummary> {
        let waiting = self.waiting_opens.borrow_mut().shift_remove(lease_id);
        if let Some(waiting) = waiting {
            // A panel Open still waiting for a host: the wait ends (its pool request is withdrawn).
            waiting.abort.abort();
            let released = DeviceLeaseSummary { state: DeviceLeaseState::Released, last_used_at: self.iso(), progress: None, ..waiting.lease.borrow().clone() };
            self.publish(DevicesEventType::Lease, &DeviceLeaseEventPayload { lease: released.clone() });
            self.publish_closed(lease_id, &released.thread_id, reason);
            return Some(released);
        }
        let lease = self.stored_lease(lease_id)?;
        self.leases.borrow_mut().retain(|entry| entry.id != lease_id);
        let opening = self.opening.borrow().get(lease_id).cloned();
        if let Some(opening) = &opening {
            opening.abort();
        }
        self.progress.borrow_mut().shift_remove(lease_id);
        self.launch_notes.borrow_mut().shift_remove(lease_id);
        self.thumbnails.forget(lease_id);
        self.action_log.forget(lease_id);
        self.deps.lease_store.persist().detach();
        self.pool.kick();
        let released = StoredDeviceLease { state: "released".into(), last_used_at: self.iso(), ..lease.clone() };
        let summary = self.summary(&released);
        if let Some(summary) = &summary {
            self.publish(DevicesEventType::Lease, &DeviceLeaseEventPayload { lease: summary.clone() });
        }
        self.publish_closed(lease_id, &lease.thread_id, reason);
        self.publish_hosts();
        let host = self.hosts.get(&lease.host_id);
        // The device is still there while its host is.
        let target = host.as_ref().filter(|_| lease.device_id.is_some()).map(|host| self.forward_target(&lease, host));
        // Its port forwards close (and their `adb reverse` rules go while the device is still there).
        self.forwards.close(&lease.id, target).await;
        // Without a device id either its boot here still runs, and hands back what came up, or an earlier daemon died in it and only
        // the host knows what it left.
        if let Some(host) = host.filter(|_| lease.device_id.is_some() || opening.is_none()) {
            if lease.device_id.is_some() {
                // Its agent-device session ends first (Android gets its own keyboard back).
                self.deps.actions.end(&DeviceActionContext { host: host.clone(), lease: lease.clone() }).await;
            }
            if let Err(error) = host.release(&lease, DeviceReleaseOptions { shutdown: options.shutdown }).await {
                self.logger.warn(&format!("[devices] releasing {} failed {}", describe_lease(&lease), error.message()));
            }
        }
        summary
    }

    /// Every lease ends (the plugin was turned off: nothing may keep running).
    pub async fn release_all(&self, reason: DeviceLeaseCloseReason) {
        let waiting: Vec<String> = self.waiting_opens.borrow().keys().cloned().collect();
        for lease_id in waiting {
            self.release_lease(&lease_id, reason, ReleaseLeaseOptions::default()).await;
        }
        let leases: Vec<String> = self.leases.borrow().iter().map(|lease| lease.id.clone()).collect();
        for lease_id in leases {
            self.release_lease(&lease_id, reason, ReleaseLeaseOptions { shutdown: true }).await;
        }
    }

    /// Settings → Devices "Destroy" on a box host: its box goes, its leases end lost.
    pub async fn destroy_host(&self, host_id: &str) -> rt::Result<()> {
        self.assert_running()?;
        let host = self.visible_host(host_id).ok_or_else(|| no_host(host_id))?;
        if !host.can_destroy() {
            return Err(refusal(Code::InvalidArgument, format!("{} cannot be destroyed (only rented hosts can).", host.label())));
        }
        host.destroy().await
    }

    /// A chat closed: every lease it holds ends, and its kept screenshots go.
    pub async fn release_thread(&self, thread_id: &str) {
        let waiting = self.waiting_opens.borrow().values().filter(|entry| entry.lease.borrow().thread_id == thread_id).cloned().collect::<Vec<_>>();
        for waiting in waiting {
            let lease_id = waiting.lease.borrow().id.clone();
            self.release_lease(&lease_id, DeviceLeaseCloseReason::ChatClosed, ReleaseLeaseOptions::default()).await;
        }
        let leases: Vec<String> = self.leases.borrow().iter().filter(|lease| lease.thread_id == thread_id).map(|lease| lease.id.clone()).collect();
        for lease_id in leases {
            self.release_lease(&lease_id, DeviceLeaseCloseReason::ChatClosed, ReleaseLeaseOptions { shutdown: true }).await;
        }
        self.deps.screenshots.forget_thread(thread_id).await;
    }

    /// The panel's Take over / Give back.
    pub fn set_controller(&self, lease_id: &str, controller: DeviceController) -> rt::Result<DeviceLeaseSummary> {
        let lease = self.require_lease(lease_id)?;
        let next = with_controller(&lease, controller, &self.iso());
        if next != lease {
            self.commit(next.clone());
        }
        self.summary(&next).ok_or_else(|| unknown_platform(&next))
    }

    /// The panel's buttons that are not hub input (`device_routes::user_action`, `user_actions.rs`): the user takes control first
    /// (never `DEVICE_CONTROLLED_BY_USER`), and the log shows it as theirs.
    pub async fn user_action(&self, lease_id: &str, request: &DeviceUserActionRequest, signal: &AbortSignal) -> rt::Result<DeviceUserActionResponse> {
        self.assert_running()?;
        let mut lease = self.require_lease(lease_id)?;
        if request.kind() != DeviceUserActionKind::PowerOff && is_live_lease(&lease) {
            let next = user_input(&lease, &self.iso());
            if next.controller != lease.controller {
                self.commit(next.clone());
            }
            lease = next;
        }
        let (recording, powering, reading) = (self.rc(), self.rc(), self.rc());
        let id = || lease_id.to_owned();
        let (record_id, power_id, summary_id) = (id(), id(), id());
        let ctx = UserActionContext {
            host: self.hosts.get(&lease.host_id),
            lease,
            actions: self.deps.actions.clone(),
            record: Rc::new(move |row| recording.record_action(&record_id, row.into_draft(DeviceActor::User))),
            power_off: Rc::new(move || {
                let (this, lease_id) = (powering.clone(), power_id.clone());
                Box::pin(async move { Ok(this.release_lease(&lease_id, DeviceLeaseCloseReason::User, ReleaseLeaseOptions { shutdown: true }).await) })
            }),
            summary: Rc::new(move || reading.lease(&summary_id)),
            logger: self.logger.clone(),
        };
        run_user_action(&ctx, request, signal).await
    }

    /// The panel's first input on a device (the hub proxy calls it per input frame): the user takes control at once, and the idle
    /// clock restarts. `device_param` is the device's id or its stream's `device` parameter. Unknown devices are ignored.
    pub fn user_input(&self, host_id: &str, device_param: &str) {
        let Some(lease) = self.live_lease_showing(host_id, device_param) else { return };
        let next = user_input(&lease, &self.iso());
        if next.controller != lease.controller {
            self.commit(next);
        } else {
            self.replace(next);
        }
    }

    /// A viewer is watching (the stream relay calls it while connected): the idle clock restarts.
    pub fn viewer_active(&self, lease_id: &str) {
        let Some(lease) = self.stored_lease(lease_id) else { return };
        self.replace(touch_lease(&lease, &self.iso()));
        if let (Some(device_id), Some(host)) = (&lease.device_id, self.hosts.get(&lease.host_id)) {
            host.viewer_active(device_id);
        }
    }

    /// The lease on a device, for the proxy's view checks: `None` when none is live.
    pub fn lease_on_device(&self, host_id: &str, device_param: &str) -> Option<DeviceLeaseSummary> {
        self.summary(&self.live_lease_showing(host_id, device_param)?)
    }

    /// Whether a host has a live lease (viewing its hub needs one).
    pub fn host_has_lease(&self, host_id: &str) -> bool {
        live_leases_on(&self.leases.borrow(), host_id) > 0
    }

    /// The hub origin the proxy targets for a host, or `None` (unknown host, hub not running).
    pub fn hub_origin(&self, host_id: &str) -> Option<String> {
        self.hosts.get(host_id)?.hub_origin()
    }

    /// The hub's session token the proxy adds upstream, or `None` (none, or unknown host). Never sent to clients.
    pub fn hub_token(&self, host_id: &str) -> Option<String> {
        self.hosts.get(host_id)?.hub_token()
    }

    /// The owner's viewer asks how to stream a leased device: the routes best first and, when the host's
    /// machine offers direct ones, a ticket for that device only (`DEVICE_STREAM_TICKET_TTL_MS`), bound to the asking page's `origin`.
    /// The hub token stays here.
    pub fn stream_ticket(&self, host_id: &str, request: &DeviceStreamTicketRequest, context: StreamTicketContext) -> rt::Result<DeviceStreamTicketResponse> {
        let host = self.visible_host(host_id).ok_or_else(|| unknown_host(host_id))?;
        let Some(lease) = self.lease_on_device(host_id, &request.device_id) else {
            return Err(refusal(Code::DeviceNotLeased, "That device is not leased on this host."));
        };
        let device = lease.stream.map(|stream| stream.device_param).or(lease.device_id).unwrap_or_else(|| request.device_id.clone());
        let expires_at = (self.now)() + DEVICE_STREAM_TICKET_TTL_MS;
        let machine_id = self.try_machine_id_of(&*host)?;
        let direct = machine_id.as_ref().and_then(|_| host.direct_stream());
        let daemon_url = device_routes::hub(host_id, "");
        let input = StreamRoutesInput { direct: direct.as_ref(), machine_id: machine_id.as_deref(), client: context.client, daemon_url: &daemon_url };
        let routes = stream_routes(&input);
        let offers_direct = routes.iter().any(|route| route.kind != DeviceStreamRouteKind::Daemon);
        let ticket = direct.filter(|_| offers_direct).map(|direct| (direct.issue_ticket)(DeviceTicketInput { device, expires_at, origin: context.origin }));
        Ok(DeviceStreamTicketResponse { routes, ticket: ticket.unwrap_or_default(), expires_at, machine_id: machine_id.filter(|_| offers_direct) })
    }

    /// How many proxied streams of a leased device are open now: its host may recycle an unwatched capture.
    pub fn stream_viewers(&self, host_id: &str, device_param: &str, count: i64) {
        let device_id = self.leases.borrow().iter().find(|lease| shows(lease, host_id, device_param)).and_then(|lease| lease.device_id.clone());
        if let Some(host) = self.hosts.get(host_id) {
            host.viewers_changed(device_id.as_deref().unwrap_or(device_param), count);
        }
    }

    /// Release every idle lease (`leaseIdleMinutes` with no agent or viewer activity).
    pub async fn sweep_idle(&self) {
        let minutes = self.settings().lease_idle_minutes;
        let idle: Vec<String> = idle_leases(&self.leases.borrow(), (self.now)(), minutes).into_iter().map(|lease| lease.id.clone()).collect();
        for lease_id in idle {
            self.release_lease(&lease_id, DeviceLeaseCloseReason::Idle, ReleaseLeaseOptions { shutdown: true }).await;
        }
    }

    /// Append one action-log row and broadcast it; the lease's idle clock restarts.
    pub fn record_action(&self, lease_id: &str, draft: DeviceActionDraft) -> DeviceActionEntry {
        let entry = self.action_log.append(lease_id, draft);
        let Some(lease) = self.stored_lease(lease_id) else {
            // Released while the action ran: a released lease keeps no log.
            self.action_log.forget(lease_id);
            return entry;
        };
        self.replace(touch_lease(&lease, &entry.at));
        let payload = DeviceActionEventPayload { lease_id: lease_id.to_owned(), thread_id: lease.thread_id, entry: entry.clone() };
        self.publish(DevicesEventType::Action, &payload);
        entry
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
        self.assert_running()?;
        let host = self.visible_host(host_id).ok_or_else(|| no_host(host_id))?;
        let ending = |own: &DeviceHostPoolInfo| own.draining && own.drain_reason == Some(DeviceHostDrainReason::Deadline);
        if !draining && host.pool().as_ref().is_some_and(ending) {
            return Err(refusal(
                Code::InvalidArgument,
                format!(
                    "{} is ending soon: it is near its time limit, so it takes no new devices and cannot be resumed. It is destroyed once its devices end.",
                    host.label()
                ),
            ));
        }
        if draining {
            self.pool.drain(host_id);
        } else {
            self.pool.undrain(host_id);
        }
        self.publish_hosts();
        Ok(self.host_summary(&*host))
    }

    /// Settings → Devices → Fleet "Warm caches": dispatch the platform's device-cache run on the box provider.
    pub async fn warm_caches(&self, platform: DevicePlatform) -> rt::Result<DeviceCacheWarmResponse> {
        self.assert_running()?;
        let warmed = self.pool.warm_caches(platform).await?;
        Ok(DeviceCacheWarmResponse { started: warmed.started, message: warmed.message })
    }

    pub fn pool_summary(&self) -> DevicePoolSummary {
        self.pool.summary()
    }

    /// The fleet view's card image: the leased device's screen as a JPEG at most `width` px wide, taken through its host's hub (cached
    /// ≤ 1 s per lease). Only a ready lease on a hub stream.
    pub async fn thumbnail(&self, lease_id: &str, width: i64) -> rt::Result<Bytes> {
        self.assert_running()?;
        let lease = self.require_lease(lease_id)?;
        if !is_live_lease(&lease) {
            return Err(refusal(Code::DeviceLost, "The device is gone."));
        }
        let stream = lease.stream.as_ref().and_then(Option::as_ref).filter(|_| lease.state == "ready");
        let stream = stream.and_then(|stream| match DeviceStreamKind::from_name(&stream.kind)? {
            DeviceStreamKind::Vphone => None,
            kind => Some((kind, stream.device_param.clone())),
        });
        let Some((stream_kind, device_param)) = stream else { return Err(refusal(Code::Unavailable, "The device has no screen to show yet.")) };
        let host = self.hosts.get(&lease.host_id);
        let running = host.and_then(|host| Some((host.hub_origin().filter(|origin| !origin.is_empty())?, host)));
        let Some((origin, host)) = running else { return Err(refusal(Code::Unavailable, "The device hub is not running.")) };
        let source = ThumbnailSource { origin, token: host.hub_token(), stream_kind, device_param };
        self.thumbnails.get(&lease.id, source, width).await.map_err(|error| match error.is::<ThumbnailError>() {
            true => refusal(Code::Unavailable, error.message()),
            false => error,
        })
    }
}

// Live devices
impl DeviceService {
    /// Ask hosts (one, or every one) for their live devices: a ready lease whose device is gone (absent from two lists in a row)
    /// becomes lost, and the agent's next call answers `DEVICE_LOST`. A host that cannot list right now is skipped. It starts now,
    /// awaited or not.
    pub fn reconcile_devices(&self, host_id: Option<&str>) -> Promise<()> {
        let ids = match host_id {
            Some(host_id) => vec![host_id.to_owned()],
            None => self.hosts.list().iter().map(|host| host.id().to_owned()).collect(),
        };
        let checks: Vec<Promise<()>> = ids.iter().map(|id| self.check_host_devices(id)).collect();
        rt::spawn(async move {
            for check in checks {
                check.await;
            }
        })
    }
}

impl DeviceService {
    fn check_host_devices(&self, host_id: &str) -> Promise<()> {
        if let Some(current) = self.device_checks.borrow().get(host_id) {
            current.again.set(true);
            return current.done.borrow().clone();
        }
        let entry = Rc::new(DeviceCheck { again: Cell::new(false), done: RefCell::new(Promise::resolved(())) });
        let (this, id, check) = (self.rc(), host_id.to_owned(), entry.clone());
        let done = rt::spawn(async move {
            loop {
                check.again.set(false);
                this.check_host_devices_once(&id).await;
                if !check.again.get() || this.stopping.get() {
                    break;
                }
            }
            this.device_checks.borrow_mut().shift_remove(&id);
        });
        entry.done.replace(done.clone());
        // One that had nothing to ask is over already.
        if !done.is_settled() {
            self.device_checks.borrow_mut().insert(host_id.to_owned(), entry);
        }
        done
    }

    /// The host's ready leases whose device its list does not name; `None`: nothing to ask, or no answer.
    async fn missing_devices(&self, host_id: &str) -> Option<IndexSet<String>> {
        let watched = || -> Vec<StoredDeviceLease> {
            let leases = self.leases.borrow();
            leases.iter().filter(|lease| lease.host_id == host_id && lease.state == "ready" && lease.device_id.is_some()).cloned().collect()
        };
        let host = self.hosts.get(host_id)?;
        if host.state().status != DeviceHostStatus::Ready || watched().is_empty() {
            return None;
        }
        let devices = host.list_devices(Some(&AbortSignal::timeout(30_000))).await;
        // Never within the host's own change event, even when it lists at once.
        rt::promise::tick().await;
        let devices = devices.ok()?;
        let present = |id: &str| devices.iter().any(|device| device.id == id);
        let gone = |lease: &StoredDeviceLease| {
            let param = lease.stream.as_ref().and_then(Option::as_ref).map(|stream| stream.device_param.as_str()).filter(|param| !param.is_empty());
            !lease.device_id.as_deref().is_some_and(present) && !param.is_some_and(present)
        };
        Some(watched().into_iter().filter(gone).map(|lease| lease.id).collect())
    }

    async fn check_host_devices_once(&self, host_id: &str) {
        let Some(first) = self.missing_devices(host_id).await.filter(|first| !first.is_empty()) else { return };
        // Once more before calling it gone (a list taken mid-change).
        let Some(second) = self.missing_devices(host_id).await else { return };
        let mut changed = false;
        for lease_id in first.intersection(&second) {
            let Some(lease) = self.stored_lease(lease_id).filter(|lease| lease.state == "ready") else { continue };
            self.commit(StoredDeviceLease { last_used_at: self.iso(), ..lost(lease, "Its device is gone (it stopped or was deleted).") });
            changed = true;
        }
        if changed {
            self.publish_hosts();
            self.pool.kick();
        }
    }
}

// Port forwards
impl DeviceService {
    /// A lease's port forwards now (`GET device_routes::forwards`).
    pub fn lease_forwards(&self, lease_id: &str) -> rt::Result<Vec<DevicePortForward>> {
        self.assert_running()?;
        self.require_lease(lease_id)?;
        Ok(self.forwards.list(lease_id))
    }

    /// Forward one more port of a ready lease's device to its chat's project (`POST device_routes::forwards`, `device_forward_port`).
    pub async fn add_lease_forward(&self, lease_id: &str, request: AddDevicePortForwardRequest) -> rt::Result<Vec<DevicePortForward>> {
        self.assert_running()?;
        let lease = self.require_lease(lease_id)?;
        if !is_live_lease(&lease) {
            return Err(refusal(Code::DeviceLost, "The device is gone."));
        }
        if lease.state != "ready" || lease.device_id.is_none() {
            return Err(refusal(Code::InvalidArgument, "The device is not ready yet: forward ports once it has started."));
        }
        let host = self.hosts.get(&lease.host_id).ok_or_else(|| refusal(Code::DeviceLost, "Its host is gone."))?;
        let request = DeviceForwardRequest { device_port: request.device_port, target_port: request.target_port, auto: false };
        self.forwards.add(self.forward_target(&lease, &host), request).await
    }

    /// Stop one port forward (`DELETE device_routes::forward`).
    pub async fn remove_lease_forward(&self, lease_id: &str, device_port: i64) -> rt::Result<Vec<DevicePortForward>> {
        self.assert_running()?;
        let lease = self.require_lease(lease_id)?;
        let Some(host) = self.hosts.get(&lease.host_id) else {
            self.forwards.close(lease_id, None).await;
            return Ok(Vec::new());
        };
        self.forwards.remove(self.forward_target(&lease, &host), device_port).await
    }
}

// The agent tools
#[async_trait(?Send)]
impl DeviceToolsPort for DeviceService {
    fn tool_list(&self, thread_id: &str) -> rt::Result<DeviceToolList> {
        self.assert_running()?;
        let settings = self.settings();
        let hosts = self.host_summaries();
        let rentable = self.pool.rentable_platforms();
        let platforms: Vec<DeviceToolPlatform> = DEVICE_PLATFORMS
            .iter()
            .map(|&platform| {
                let enabled = platform_enabled(&settings, platform);
                // Research hosts open only by name, so they say nothing about the platform.
                let ordinary: Vec<&DeviceHostSummary> = hosts.iter().filter(|host| host.platforms.contains(&platform) && host.research != Some(true)).collect();
                let ready = ordinary.iter().any(|host| host.status == DeviceHostStatus::Ready);
                let not_set_up = match platform {
                    DevicePlatform::Ios => {
                        "No Mac host, and none can be rented: ask the owner to check Settings → Devices and Settings → Ephemeral AI VMs."
                    }
                    DevicePlatform::Android => "Not set up.",
                };
                let detail = if !enabled {
                    Some("Off in Settings → Devices.".to_owned())
                } else if ready {
                    None
                } else if platform == DevicePlatform::Ios && rentable.contains(&DevicePlatform::Ios) {
                    Some("No Mac host yet: open_device rents one.".to_owned())
                } else {
                    Some(ordinary.first().and_then(|host| host.status_detail.clone()).unwrap_or_else(|| not_set_up.to_owned()))
                };
                DeviceToolPlatform { platform, enabled, ready, detail }
            })
            .collect();
        // The profiles Settings → Devices offers (the panel's picker shows the same ones).
        let profiles = platforms.iter().filter(|entry| entry.enabled).flat_map(|entry| offered_profiles(&settings, entry.platform)).cloned().collect();
        let mine = self.lease_summaries(Some(thread_id));
        let others: Vec<StoredDeviceLease> =
            self.leases.borrow().iter().filter(|lease| lease.thread_id != thread_id && is_live_lease(lease)).cloned().collect();
        let busy = others.into_iter().filter_map(|lease| {
            let platform = DevicePlatform::from_name(&lease.platform)?;
            let chat = self.deps.thread_title.as_ref().and_then(|title| title(&lease.thread_id));
            Some(DeviceToolBusy { key: lease_key_of(&lease), platform, name: lease.name, chat })
        });
        let busy = busy.collect();
        Ok(DeviceToolList { hosts, profiles, platforms, mine, busy })
    }

    /// Whether `open_device` would rent a host now, and whether the owner's standing approval covers it (no card) or not (its spend
    /// card).
    fn tool_plan_open(&self, thread_id: &str, platform: DevicePlatform) -> rt::Result<DeviceOpenPlan> {
        self.assert_running()?;
        if self.provisioner(platform).is_none() {
            return Ok(DeviceOpenPlan { rental: None });
        }
        let settings = self.settings();
        let placement =
            choose_placement(PlacementInput { platform, hosts: &self.placement_hosts(), settings: &settings, can_provision: true, host_id: None });
        if matches!(placement, Placement::Disabled | Placement::Setup { .. } | Placement::NotReady { .. }) {
            return Ok(DeviceOpenPlan { rental: None });
        }
        let profile = default_profile(&offered_profiles(&settings, platform), platform);
        Ok(DeviceOpenPlan { rental: self.pool.plan_rental(platform, thread_id, profile) })
    }

    async fn tool_open(&self, thread_id: &str, input: DeviceToolOpenInput, signal: &AbortSignal) -> rt::Result<DeviceToolOpenResult> {
        self.assert_agents_allowed()?;
        // A platform that is off answers as such (`begin_open`); otherwise only an offered profile opens.
        let settings = self.settings();
        let profile = if platform_enabled(&settings, input.platform) {
            Some(agent_profile(&settings, input.platform, input.profile.as_deref())?)
        } else {
            input.profile
        };
        let notice = match &input.host_id {
            Some(host_id) => self.agent_host_target(input.platform, host_id)?.map(|research| research.notice),
            None => None,
        };
        let request = OpenLeaseRequest {
            thread_id: thread_id.to_owned(),
            platform: input.platform,
            profile,
            host_id: input.host_id,
            device_id: None,
            app: input.app,
            fresh: input.fresh,
            opened_by: DeviceActor::Agent,
            rental_approved: input.rental_approved == Some(true),
        };
        let opening = self.begin_open(request, signal, OpenWait::default()).await?;
        let Some(booted) = rt::time::timeout(OPEN_DEVICE_WAIT_MS, opening.done).await else {
            // Still booting: the boot carries on; the agent checks back with list_devices.
            let lease = self.lease(&opening.lease.id).unwrap_or(opening.lease);
            let progress = lease.progress.as_ref().map_or_else(|| "Starting".to_owned(), |progress| progress.label.clone());
            return Ok(DeviceToolOpenResult { lease, ready: false, progress: Some(progress), note: None, notice });
        };
        let booted = booted?;
        let note = self.launch_notes.borrow_mut().shift_remove(&booted.id).filter(|note| !note.is_empty());
        Ok(DeviceToolOpenResult { lease: self.lease(&booted.id).unwrap_or(booted), ready: true, progress: None, note, notice })
    }

    async fn tool_action(&self, thread_id: &str, device: Option<&str>, input: DeviceActionInput, signal: &AbortSignal) -> rt::Result<DeviceToolActionResult> {
        self.assert_agents_allowed()?;
        if let Some(message) = validate_device_action_input(&input) {
            return Err(refusal(Code::InvalidArgument, message));
        }
        let target = self.agent_target(thread_id, device)?;
        let action = input.action;
        if let Some(refused) = check_agent_action(&target.lease, action) {
            return Err(refused.into());
        }
        let lease_id = target.lease.id.clone();
        let result = match self.deps.actions.execute(&target, &input, signal).await {
            Ok(result) => result,
            Err(error) => {
                let refused = is_device_error(&error);
                let message = if refused { error.message() } else { "The action failed." }.to_owned();
                let row = DeviceActionDraft::new(DeviceActor::Agent, action, format!("{action} failed"), false);
                self.record_action(&lease_id, DeviceActionDraft { error: Some(message.clone()), ..row });
                if refused {
                    return Err(error);
                }
                self.logger.error(&format!("[devices] {action} on {} failed {}", describe_lease(&target.lease), error.message()));
                return Err(refusal(Code::Unavailable, message));
            }
        };
        let log = result.log;
        let row = DeviceActionDraft::new(DeviceActor::Agent, action, log.summary, true);
        let entry = self.record_action(&lease_id, DeviceActionDraft { point: log.point, from: log.from, to: log.to, target: log.target, ..row });
        let (mut screenshot_id, mut image) = (None, None);
        if let Some(taken) = result.image {
            // A chat that closed meanwhile keeps nothing: its screenshots were already deleted.
            if self.thread_exists(thread_id) {
                let kept = DeviceScreenshotImage { mime_type: taken.mime_type, data: taken.data.clone() };
                screenshot_id = self.deps.screenshots.save(thread_id, &lease_id, kept).await?;
            }
            let base64 = rt::base64::encode(&taken.data);
            if base64.len() <= DEVICE_SCREENSHOT_MAX_BASE64_CHARS as usize {
                image = Some(DeviceToolImage { mime_type: taken.mime_type, base64, width: taken.width, height: taken.height });
            }
        }
        Ok(DeviceToolActionResult { lease: self.lease_now(&target.lease)?, entry, text: result.text, image, screenshot_id, details: result.details })
    }

    async fn tool_install(&self, thread_id: &str, input: DeviceToolInstallInput, signal: &AbortSignal) -> rt::Result<DeviceToolInstallResult> {
        self.assert_agents_allowed()?;
        let target = self.agent_target(thread_id, input.device.as_deref())?;
        if let Some(refused) = check_agent_action(&target.lease, DeviceActionKind::OpenApp) {
            return Err(refused.into());
        }
        let local_path = self.project_path(thread_id, &input.path).await?;
        let result = self.deps.actions.install(&target, &local_path, signal).await?;
        let installed = result.app_id.as_deref().unwrap_or_else(|| input.path.rsplit('/').next().unwrap_or("a build"));
        let row = DeviceActionDraft::new(DeviceActor::Agent, DeviceActionKind::OpenApp, format!("Installed {installed}"), true);
        self.record_action(&target.lease.id, row);
        Ok(DeviceToolInstallResult { lease: self.lease_now(&target.lease)?, app_id: result.app_id, summary: result.summary })
    }

    async fn tool_close(&self, thread_id: &str, input: DeviceToolCloseInput) -> rt::Result<DeviceToolCloseResult> {
        self.assert_running()?;
        let lease = resolve_lease_handle(&self.leases.borrow(), thread_id, input.device.as_deref())?.clone();
        let options = ReleaseLeaseOptions { shutdown: input.shutdown == Some(true) };
        if let Some(released) = self.release_lease(&lease.id, DeviceLeaseCloseReason::Agent, options).await {
            return Ok(DeviceToolCloseResult { lease: released });
        }
        let released = StoredDeviceLease { state: "released".into(), ..lease };
        Ok(DeviceToolCloseResult { lease: self.summary(&released).ok_or_else(|| unknown_platform(&released))? })
    }

    /// `device_forward_port`: list, add or remove one of this chat's device's port forwards.
    async fn tool_forward(&self, thread_id: &str, input: DeviceToolForwardInput) -> rt::Result<DeviceToolForwardResult> {
        self.assert_agents_allowed()?;
        let lease = resolve_lease_handle(&self.leases.borrow(), thread_id, input.device.as_deref())?.clone();
        let summary = self.summary(&lease).ok_or_else(|| unknown_platform(&lease))?;
        let device_port = |what: &str| input.device_port.ok_or_else(|| refusal(Code::InvalidArgument, format!("{what} needs `device_port`.")));
        let forwards = match input.action {
            DeviceToolForwardAction::List => self.forwards.list(&lease.id),
            DeviceToolForwardAction::Add => {
                let request = AddDevicePortForwardRequest { device_port: device_port("add")?, target_port: input.target_port };
                self.add_lease_forward(&lease.id, request).await?
            }
            DeviceToolForwardAction::Remove => self.remove_lease_forward(&lease.id, device_port("remove")?).await?,
        };
        Ok(DeviceToolForwardResult { lease: summary, forwards })
    }
}

// Opening a lease
impl DeviceService {
    /// A panel Open's placement waits: its stand-in lease is made or its progress updated, and published. False when nothing
    /// changed (or the open is already answered and has no stand-in).
    fn open_waits(&self, request: &OpenLeaseRequest, lease_id: &str, abort: &AbortController, step: &str, label: &str, settled: bool) -> bool {
        let existing = self.waiting_opens.borrow().get(lease_id).cloned();
        if settled && existing.is_none() {
            return false;
        }
        let now = self.iso();
        let progress = DeviceLeaseProgress { step: step.to_owned(), label: label.to_owned(), started_at: now.clone() };
        let waiting = match existing {
            Some(existing) => {
                let mut lease = existing.lease.borrow_mut();
                if lease.progress.as_ref().is_some_and(|current| current.step == step && current.label == label) {
                    return false;
                }
                lease.progress = Some(progress);
                drop(lease);
                existing
            }
            None => {
                let Ok(profile) = resolve_profile(request.platform, request.profile.as_deref()) else { return false };
                let lease = DeviceLeaseSummary {
                    id: lease_id.to_owned(),
                    key: None,
                    thread_id: request.thread_id.clone(),
                    host_id: DEVICE_QUEUED_HOST_ID.to_owned(),
                    device_id: None,
                    platform: request.platform,
                    profile: profile.id.clone(),
                    name: profile.label.clone(),
                    os_version: profile.os.clone(),
                    state: DeviceLeaseState::Starting,
                    controller: controller_of(request.opened_by),
                    opened_by: request.opened_by,
                    screen: None,
                    stream: None,
                    created_at: now.clone(),
                    last_used_at: now,
                    error: None,
                    progress: Some(progress),
                };
                let waiting = Rc::new(WaitingOpen { lease: RefCell::new(lease), abort: abort.clone() });
                self.waiting_opens.borrow_mut().insert(lease_id.to_owned(), waiting.clone());
                waiting
            }
        };
        let lease = waiting.lease.borrow().clone();
        self.publish(DevicesEventType::Lease, &DeviceLeaseEventPayload { lease });
        true
    }

    /// A waiting panel Open could not be placed: its stand-in reads `lost` with the reason (Retry or Release in the panel).
    fn waiting_open_failed(&self, lease_id: &str, error: &rt::Error) {
        let waiting = self.waiting_opens.borrow().get(lease_id).cloned();
        // Released (or the service stopped) while it waited: nothing to show.
        let Some(waiting) = waiting.filter(|waiting| !waiting.abort.signal().aborted() && !self.stopping.get()) else { return };
        let refused = is_device_error(error);
        if !refused {
            let name = waiting.lease.borrow().name.clone();
            self.logger.error(&format!("[devices] opening {name} failed {}", error.message()));
        }
        let why = if refused { error.message() } else { "The device could not be opened. Try again." };
        let lease = DeviceLeaseSummary {
            progress: None,
            state: DeviceLeaseState::Lost,
            error: Some(why.to_owned()),
            last_used_at: self.iso(),
            ..waiting.lease.borrow().clone()
        };
        waiting.lease.replace(lease.clone());
        self.publish(DevicesEventType::Lease, &DeviceLeaseEventPayload { lease });
    }

    async fn boot(
        &self,
        lease: &StoredDeviceLease,
        host: Rc<dyn DeviceHost>,
        profile: &DeviceProfile,
        request: &OpenLeaseRequest,
        signal: &AbortSignal,
    ) -> rt::Result<DeviceLeaseSummary> {
        let boot = DeviceBootRequest {
            lease_id: lease.id.clone(),
            profile: profile.clone(),
            device_id: request.device_id.clone(),
            fresh: request.fresh == Some(true),
        };
        let (this, lease_id) = (self.this.clone(), lease.id.clone());
        let on_progress: ProgressFn = Rc::new(move |progress| {
            if let Some(this) = this.upgrade() {
                this.set_progress(&lease_id, &progress.step, &progress.label);
            }
        });
        let booted = host.boot(boot, signal, Some(on_progress)).await;
        // A host that booted at once does so after its `starting` lease was answered, as an await does in TS.
        rt::promise::tick().await;
        let booted = match booted {
            Ok(booted) => booted,
            Err(error) => {
                // Read before the release below: releasing aborts this very signal.
                let aborted = signal.aborted();
                if let Some(lost) = self.stored_lease(&lease.id).filter(|lease| !is_live_lease(lease)) {
                    return Err(lost_while_booting(&lost));
                }
                if self.stored_lease(&lease.id).is_some() {
                    self.release_lease(&lease.id, DeviceLeaseCloseReason::Failed, ReleaseLeaseOptions { shutdown: true }).await;
                }
                if aborted {
                    return Err(released_while_booting());
                }
                if is_device_error(&error) {
                    return Err(error);
                }
                self.logger.error(&format!("[devices] booting {} on {} failed {}", profile.id, host.id(), error.message()));
                let message = format!("{} did not start. Try again, or ask the owner to check Settings → Devices.", profile.label);
                return Err(refusal(Code::Unavailable, message));
            }
        };
        let stored = self.stored_lease(&lease.id);
        let Some(current) = stored.clone().filter(|lease| !signal.aborted() && is_live_lease(lease)) else {
            // Released (or the chat closed, or its host went away) while it booted: hand the device back.
            let made = StoredDeviceLease { device_id: Some(booted.device_id), ..lease.clone() };
            host.release(&made, DeviceReleaseOptions { shutdown: true }).await.ok();
            return Err(stored.filter(|lease| !is_live_lease(lease)).map_or_else(released_while_booting, |lost| lost_while_booting(&lost)));
        };
        self.progress.borrow_mut().shift_remove(&lease.id);
        let ready = lease_booted(&current, &booted, &self.iso());
        self.commit(ready.clone());
        self.publish_hosts();
        // The chat's project runs Metro on another machine: the device reaches it on its own localhost.
        self.forwards.auto_metro(self.forward_target(&ready, &host)).detach();
        if let Some(app) = request.app.as_ref().filter(|app| !app.is_empty()) {
            // Best effort: the device is ready either way; a failed launch is noted for the agent.
            let target = DeviceActionContext { host, lease: ready.clone() };
            if let Err(error) = self.deps.actions.launch(&target, app, signal).await {
                let why = if is_device_error(&error) { error.message() } else { "unknown error" };
                let note = format!("The device is ready, but {app} could not be launched: {why}.");
                self.launch_notes.borrow_mut().insert(lease.id.clone(), note);
            }
        }
        let now = self.stored_lease(&lease.id).unwrap_or(ready);
        self.summary(&now).ok_or_else(|| unknown_platform(&now))
    }

    /// Pick the host for a new lease. A request naming a host keeps the phase-1 rules (wait for it, set it up). Any other runs the
    /// setup the owner consented to (a platform switched on whose host can fix itself) or refuses (off, not ready), and otherwise
    /// queues in the pool, which places it (local first, best fit, a starting host's slot, a rented one) or refuses it after its
    /// wait.
    async fn place(&self, request: &OpenLeaseRequest, profile: &DeviceProfile, signal: &AbortSignal, on_wait: Option<&OnWait>) -> rt::Result<PoolAcquired> {
        let platform = request.platform;
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        let waits = |step: &str, label: &str| {
            if let Some(on_wait) = on_wait {
                on_wait(step, label);
            }
        };
        for _ in 0..PLACEMENT_ROUNDS {
            if signal.aborted() {
                return Err(cancelled());
            }
            let named = request.host_id.is_some();
            let placement = choose_placement(PlacementInput {
                platform,
                hosts: &self.placement_hosts(),
                settings: &self.settings(),
                can_provision: self.provisioner(platform).is_some(),
                host_id: request.host_id.as_deref(),
            });
            match placement {
                Placement::Host { host_id } if named => {
                    if let Some(host) = self.visible_host(&host_id) {
                        return Ok(PoolAcquired::new(host, false, || {}));
                    }
                }
                Placement::Wait { host_id } if named => {
                    let host = self.hosts.get(&host_id);
                    waits("prepare-host", &format!("Waiting for {} to start", host.as_ref().map_or("the host", |host| host.label())));
                    self.wait_for_host(&host_id, signal).await;
                }
                Placement::Setup { host_id, actions } => {
                    let Some(host) = self.hosts.get(&host_id) else { continue };
                    let running = self.running_setup(&setup_key(Some(&*host), platform));
                    let setup = running.unwrap_or_else(|| self.run_setup(host, platform, Some(actions)));
                    waits("prepare-host", &format!("Setting up {label}"));
                    setup.done.clone().await;
                    let job = setup.job.borrow().clone();
                    if job.state != DeviceSetupJobState::Done {
                        let why = job.error.as_deref().unwrap_or("unknown error");
                        let message = format!("Setting up {label} failed: {why}. Ask the owner to check Settings → Devices.");
                        return Err(refusal(Code::PlatformNotReady, message));
                    }
                }
                Placement::Full { host_ids } if named => return Err(self.capacity_error(platform, Some(&host_ids))),
                Placement::Host { .. } | Placement::Wait { .. } | Placement::Provision { .. } | Placement::Full { .. } => {
                    return self.acquire(request, profile, signal, on_wait).await;
                }
                Placement::NotReady { missing, .. } => {
                    let missing: Vec<String> = missing.into_iter().map(|check| check.label).collect();
                    let missing = if missing.is_empty() { String::new() } else { format!(": missing {}", missing.join(", ")) };
                    let message = format!("{label} devices are not ready{missing}. Ask the owner to set it up in Settings → Devices.");
                    return Err(refusal(Code::PlatformNotReady, message));
                }
                Placement::Disabled => return Err(platform_off(platform)),
            }
        }
        Err(refusal(Code::DeviceCapacity, format!("No {label} host became available. Try again later.")))
    }

    /// Queue in the pool; its refusal worded for the agent or the panel.
    async fn acquire(&self, request: &OpenLeaseRequest, profile: &DeviceProfile, signal: &AbortSignal, on_wait: Option<&OnWait>) -> rt::Result<PoolAcquired> {
        let platform = request.platform;
        let hooks = on_wait.map_or_else(PoolWaitHooks::default, |on_wait| {
            let (hosts, queueing, preparing) = (self.hosts.clone(), on_wait.clone(), on_wait.clone());
            PoolWaitHooks {
                on_queued: Some(Rc::new(move |queued| {
                    let host = queued.host_id.as_ref().and_then(|host_id| hosts.get(host_id));
                    let (step, label) = wait_progress(platform, queued.reason, host.as_ref().map(|host| host.label()), queued.eta_seconds);
                    queueing(step, &label);
                })),
                on_progress: Some(Rc::new(move |progress| preparing(&progress.step, &progress.label))),
            }
        });
        let asked =
            PoolAcquireRequest { thread_id: request.thread_id.clone(), platform, profile: profile.id.clone(), rental_approved: request.rental_approved };
        let error = match self.pool.acquire(asked, signal, hooks).await {
            Ok(placed) => return Ok(placed),
            Err(error) => error,
        };
        let Some(refused) = error.downcast_ref::<PoolRefusal>() else { return Err(error) };
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        Err(match refused.code {
            PoolRefusalCode::DeviceCapacity => {
                // No host of the platform at all, and none could be rented (its provider is off or not set up).
                if self.visible_hosts().iter().any(|host| host.platforms().contains(&platform) && host.research().is_none()) {
                    return Err(self.capacity_error(platform, None));
                }
                let message = format!("No {label} host can be rented right now. Ask the owner to check Settings → Devices and Settings → Ephemeral AI VMs.");
                refusal(Code::PlatformNotReady, message)
            }
            PoolRefusalCode::Budget => {
                let cap = rt::num::to_string(self.settings().pool.max_hourly_usd);
                refusal(
                    Code::DeviceCapacity,
                    format!(
                        "Every {label} host is full, and renting another would pass the device pool's ${cap}/h cap (Settings → Devices → Fleet). Close a device with close_device, or try again later."
                    ),
                )
            }
            PoolRefusalCode::Approval => {
                let quote = self.provisioner(platform).and_then(|factory| factory.provision_quote(platform));
                let what = quote.map_or_else(|| "a device host".to_owned(), |quote| format!("a {} host ({})", quote.provider_label, quote.size_label));
                let message = format!("Opening this device rents {what}, which needs the owner's approval. Call open_device again to ask them.");
                refusal(Code::PlatformNotReady, message)
            }
            PoolRefusalCode::Disabled => platform_off(platform),
            PoolRefusalCode::RentalFailed => {
                let detail = refused.detail.as_ref().filter(|detail| !detail.is_empty()).map(|detail| format!(": {detail}")).unwrap_or_default();
                let message = format!("Renting a {label} host failed{detail}. Try again, or ask the owner to check Settings → Devices.");
                refusal(Code::Unavailable, message)
            }
            PoolRefusalCode::Cancelled => cancelled(),
            PoolRefusalCode::Stopped => refusal(Code::DevicesDisabled, "Device simulators are off."),
        })
    }

    /// Whether a placed host still has a slot for one more lease: its live leases plus other pending placements stay under its
    /// capacity (Android: never above 16).
    fn host_has_room(&self, placed: &PoolAcquired) -> bool {
        let host = &placed.host;
        if self.hosts.get(host.id()).is_none() {
            return false;
        }
        let leases = live_leases_on(&self.leases.borrow(), host.id());
        let others = self.pool.reserved_on(host.id()) - i64::from(placed.reserved);
        let total = host.capacity().total;
        let total = if host.platforms().contains(&DevicePlatform::Android) { host_cap(DevicePlatform::Android, total) } else { total };
        leases + others.max(0) < total
    }

    /// `DEVICE_CAPACITY`, naming the leases on the platform's hosts (or on `host_ids`).
    fn capacity_error(&self, platform: DevicePlatform, host_ids: Option<&[String]>) -> rt::Error {
        let leases = self.leases.borrow();
        let busy = leases.iter().filter(|lease| {
            is_live_lease(lease) && host_ids.map_or_else(|| lease.platform == platform.as_str(), |host_ids| host_ids.contains(&lease.host_id))
        });
        let busy: Vec<String> = busy.map(describe_lease).collect();
        let busy = if busy.is_empty() { String::new() } else { format!(" (in use: {})", busy.join(", ")) };
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        refusal(Code::DeviceCapacity, format!("Every {label} host is full{busy}. Close a device with close_device, or try again later."))
    }

    fn placement_hosts(&self) -> Vec<PlacementHost> {
        let host = |host: DeviceHostSummary| PlacementHost {
            id: host.id,
            kind: host.kind,
            platforms: host.platforms,
            status: host.status,
            checks: host.readiness.checks,
            used: host.capacity.used,
            total: host.capacity.total,
            draining: host.pool.is_some_and(|pool| pool.draining),
            research: host.research == Some(true),
        };
        self.host_summaries().into_iter().map(host).collect()
    }

    /// The factory that rents hosts for `platform`, or `None`.
    fn provisioner(&self, platform: DevicePlatform) -> Option<&Rc<dyn DeviceHostFactory>> {
        self.deps.factories.iter().find(|factory| factory.can_provision() && factory.platforms().contains(&platform))
    }

    /// Until the host's status changes (or it goes), the call aborts, or [`HOST_WAIT_MS`] passes. Progress lines of a starting host
    /// (a rented Mac being prepared) are changes too, but only a new status is worth another placement round.
    async fn wait_for_host(&self, host_id: &str, signal: &AbortSignal) {
        let status = self.hosts.get(host_id).map(|host| host.state().status);
        let finished: Deferred<()> = Deferred::new();
        let (changing, hosts, id) = (finished.clone(), self.hosts.clone(), host_id.to_owned());
        let changes = self.hosts.on_change(move |changed| {
            if changed == id && hosts.get(&id).map(|host| host.state().status) != status {
                changing.resolve(());
            }
        });
        let late = finished.clone();
        let timer = set_timeout(HOST_WAIT_MS, move || {
            late.resolve(());
        })
        .unref();
        let aborting = finished.clone();
        let listener = signal.on_abort(move |_| {
            aborting.resolve(());
        });
        finished.promise().await;
        timer.clear();
        changes.off();
        signal.off(listener);
    }
}

// Internals
impl DeviceService {
    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().expect("the service is only used through its Rc")
    }

    /// The host an agent named: any host devices may use that runs the platform (a Hidden machine's reads like an unknown id). A
    /// research host opens only when ready (the owner starts its setup: a template build takes hours) and answers its notice; other
    /// hosts follow the named-host rules of placement (a starting one is waited for, a full one refuses).
    fn agent_host_target(&self, platform: DevicePlatform, host_id: &str) -> rt::Result<Option<DeviceResearchInfo>> {
        let host = self.visible_host(host_id).ok_or_else(|| unknown_host(host_id))?;
        if !host.platforms().contains(&platform) {
            let runs: Vec<&str> = host.platforms().iter().map(|&entry| DEVICE_PLATFORM_LABELS.get(entry)).collect();
            let message = format!("{} runs {} devices, not {}.", host.label(), runs.join(" and "), DEVICE_PLATFORM_LABELS.get(platform));
            return Err(refusal(Code::InvalidArgument, message));
        }
        let Some(research) = host.research() else { return Ok(None) };
        let state = host.state();
        if state.status != DeviceHostStatus::Ready {
            let detail = state.detail.filter(|detail| !detail.is_empty()).map(|detail| format!(": {detail}")).unwrap_or_default();
            let message = format!("{} is not ready{detail}. Ask the owner to check Settings → Devices.", host.label());
            return Err(refusal(Code::PlatformNotReady, message));
        }
        Ok(Some(research))
    }

    /// The lease a tool names and its host; a lease whose host is gone becomes lost.
    fn agent_target(&self, thread_id: &str, device: Option<&str>) -> rt::Result<DeviceActionContext> {
        let lease = resolve_lease_handle(&self.leases.borrow(), thread_id, device)?.clone();
        if let Some(host) = self.hosts.get(&lease.host_id) {
            return Ok(DeviceActionContext { host, lease });
        }
        let lease = if is_live_lease(&lease) {
            let gone = lost(lease, "Its host is gone.");
            self.commit(gone.clone());
            gone
        } else {
            lease
        };
        let refused = check_agent_action(&lease, DeviceActionKind::Snapshot);
        Err(refused.map_or_else(|| refusal(Code::DeviceLost, "The device is gone. Call open_device again."), Into::into))
    }

    /// `path` (absolute) as a real path inside the chat's project, or a refusal.
    async fn project_path(&self, thread_id: &str, path: &str) -> rt::Result<String> {
        let project = self.deps.thread_project.as_ref().and_then(|project| project(thread_id)).filter(|project| !project.is_empty());
        let Some(project) = project else {
            return Err(refusal(Code::InvalidArgument, "This chat has no project, so there is nothing to install from."));
        };
        if !is_absolute(path) {
            return Err(refusal(Code::InvalidArgument, "`path` must be absolute."));
        }
        let resolved = async || -> rt::Result<(String, String)> {
            let real = fs::realpath(path).await?;
            let root = fs::realpath(&project).await?;
            fs::stat(&real).await?;
            Ok((real, root))
        };
        let Ok((real, root)) = resolved().await else { return Err(refusal(Code::InvalidArgument, format!("{path} does not exist."))) };
        if !is_inside(&root, &real) {
            return Err(refusal(Code::InvalidArgument, "`path` must be inside this chat's project."));
        }
        Ok(real)
    }

    fn stored_lease(&self, lease_id: &str) -> Option<StoredDeviceLease> {
        self.leases.borrow().iter().find(|lease| lease.id == lease_id).cloned()
    }

    fn require_lease(&self, lease_id: &str) -> rt::Result<StoredDeviceLease> {
        self.stored_lease(lease_id).ok_or_else(|| refusal(Code::DeviceNotLeased, "There is no such lease."))
    }

    /// The live lease on a device named by its id or its stream's `device` parameter.
    fn live_lease_showing(&self, host_id: &str, device_param: &str) -> Option<StoredDeviceLease> {
        self.leases.borrow().iter().find(|lease| is_live_lease(lease) && shows(lease, host_id, device_param)).cloned()
    }

    /// A tool's lease as it is after the call: one released meanwhile reads as it was.
    fn lease_now(&self, lease: &StoredDeviceLease) -> rt::Result<DeviceLeaseSummary> {
        self.lease(&lease.id).or_else(|| self.summary(lease)).ok_or_else(|| unknown_platform(lease))
    }

    fn assert_running(&self) -> rt::Result<()> {
        if !self.started.get() || self.stopping.get() {
            return Err(refusal(Code::DevicesDisabled, "Device simulators are off."));
        }
        Ok(())
    }

    fn assert_agents_allowed(&self) -> rt::Result<()> {
        self.assert_running()?;
        if !self.settings().agents.enabled {
            return Err(refusal(Code::DevicesDisabled, "The owner turned agent access to devices off in Settings → Devices."));
        }
        Ok(())
    }

    fn summary(&self, lease: &StoredDeviceLease) -> Option<DeviceLeaseSummary> {
        let mut summary = to_lease_summary(lease)?;
        if summary.state == DeviceLeaseState::Starting {
            summary.progress = self.progress.borrow().get(&lease.id).cloned();
        }
        Some(summary)
    }

    /// Swap a lease's record in memory (no write, no event: activity stamps).
    fn replace(&self, next: StoredDeviceLease) {
        if let Some(entry) = self.leases.borrow_mut().iter_mut().find(|entry| entry.id == next.id) {
            *entry = next;
        }
    }

    /// Swap, persist and publish. A lease that lost its device loses its port forwards too.
    fn commit(&self, next: StoredDeviceLease) {
        self.replace(next.clone());
        self.deps.lease_store.persist().detach();
        self.publish_lease(&next);
        if !is_live_lease(&next) {
            self.forwards.close(&next.id, None).detach();
        }
    }

    /// The lease's wanted forwards, kept on its record (`device-leases.json`).
    fn save_forwards(&self, lease_id: &str, forwards: &[DevicePortForward]) {
        let Some(mut lease) = self.stored_lease(lease_id) else { return };
        lease.extra.shift_remove("forwards");
        if !forwards.is_empty() {
            lease.extra.insert("forwards".to_owned(), rt::json::to_value(forwards));
        }
        self.replace(lease);
        self.deps.lease_store.persist().detach();
    }

    /// The machine a host's devices run on; `None` for a host that takes no port forwards (a research VM).
    fn device_machine_of(host: &dyn DeviceHost) -> Option<DeviceMachine> {
        if host.kind() == DeviceHostKind::Local {
            return Some(DeviceMachine::Host);
        }
        if host.research().is_some() {
            return None;
        }
        host.box_info().map(|info| DeviceMachine::Box { box_id: info.box_id })
    }

    fn forward_target(&self, lease: &StoredDeviceLease, host: &Rc<dyn DeviceHost>) -> DeviceForwardTarget {
        let adb_host = host.clone();
        DeviceForwardTarget {
            lease: lease.clone(),
            machine: Self::device_machine_of(&**host),
            host_label: host.label().to_owned(),
            adb: Rc::new(move |args| {
                let host = adb_host.clone();
                Box::pin(async move { host.run(DeviceHostTool::Adb, &args, DeviceRunOptions { timeout_ms: Some(30_000), ..Default::default() }).await })
            }),
        }
    }

    /// A ready host's ready leases get their wanted forwards made again (after a restart, or a box that came back).
    fn ensure_forwards(&self, host_id: &str) {
        let Some(host) = self.hosts.get(host_id).filter(|host| host.state().status == DeviceHostStatus::Ready) else { return };
        let leases = self.leases.borrow().clone();
        for lease in leases.iter().filter(|lease| lease.host_id == host_id && lease.state == "ready" && lease.device_id.is_some()) {
            self.forwards.ensure(self.forward_target(lease, &host)).detach();
        }
    }

    fn set_progress(&self, lease_id: &str, step: &str, label: &str) {
        if self.progress.borrow().get(lease_id).is_some_and(|current| current.step == step && current.label == label) {
            return;
        }
        let progress = DeviceLeaseProgress { step: step.to_owned(), label: label.to_owned(), started_at: self.iso() };
        self.progress.borrow_mut().insert(lease_id.to_owned(), progress);
        if let Some(lease) = self.stored_lease(lease_id) {
            self.publish_lease(&lease);
        }
    }

    fn publish(&self, r#type: DevicesEventType, payload: &impl Serialize) {
        (self.deps.publish)(r#type, rt::json::to_value(payload));
    }

    fn publish_closed(&self, lease_id: &str, thread_id: &str, reason: DeviceLeaseCloseReason) {
        let payload = DeviceLeaseClosedPayload { lease_id: lease_id.to_owned(), thread_id: thread_id.to_owned(), reason };
        self.publish(DevicesEventType::LeaseClosed, &payload);
    }

    fn publish_lease(&self, lease: &StoredDeviceLease) {
        if let Some(lease) = self.summary(lease) {
            self.publish(DevicesEventType::Lease, &DeviceLeaseEventPayload { lease });
        }
    }

    fn publish_hosts(&self) {
        if self.stopping.get() {
            return;
        }
        self.publish(DevicesEventType::Hosts, &DeviceHostsResponse { hosts: self.host_summaries() });
    }

    /// A host was added, removed or changed: republish. A removed host's leases are lost (not at shutdown); an unreachable one's
    /// ready leases are suspended (its devices keep running), and resume when it is ready again.
    fn host_changed(&self, host_id: &str) {
        if self.stopping.get() {
            return;
        }
        self.pool.kick();
        if self.running.get() && self.hosts.get(host_id).is_some() {
            self.check_host_devices(host_id).detach();
        }
        let change = match self.hosts.get(host_id).map(|host| host.state().status) {
            None => Some(HostLeaseChange::Lost),
            Some(DeviceHostStatus::Unreachable) => Some(HostLeaseChange::Suspended),
            Some(DeviceHostStatus::Ready) => Some(HostLeaseChange::Ready),
            Some(_) => None,
        };
        if let Some(change) = change {
            let changed = host_leases_changed(&self.leases.borrow(), host_id, change, Some("Its host is gone."));
            for lease in changed {
                let opening = self.opening.borrow().get(&lease.id).cloned();
                self.commit(lease);
                if let Some(opening) = opening.filter(|_| change == HostLeaseChange::Lost) {
                    opening.abort();
                }
            }
        }
        if self.running.get() && change == Some(HostLeaseChange::Ready) {
            self.ensure_forwards(host_id);
        }
        self.publish_hosts();
    }

    fn iso(&self) -> String {
        rt::date::iso((self.now)())
    }

    fn new_id(&self) -> String {
        self.deps.id.as_ref().map_or_else(rt::crypto::random_uuid, |id| id())
    }
}

/// [`OpenWait::on_wait`].
type OnWait = Rc<dyn Fn(&str, &str)>;

fn cancelled() -> rt::Error {
    refusal(Code::Cancelled, "The request was cancelled.")
}
/// The answer to an open whose lease was lost (its host went away) before the device was ready.
fn lost_while_booting(lease: &StoredDeviceLease) -> rt::Error {
    let why = lease.error.as_ref().and_then(Option::as_deref).unwrap_or("Its host is gone.");
    refusal(Code::DeviceLost, format!("{} was lost before it finished starting: {why}", lease.name))
}
fn unknown_host(host_id: &str) -> rt::Error {
    refusal(Code::HostNotFound, format!("There is no device host {host_id}. Call list_devices for the hosts."))
}
fn no_host(host_id: &str) -> rt::Error {
    refusal(Code::HostNotFound, format!("There is no device host {host_id}."))
}
fn platform_off(platform: DevicePlatform) -> rt::Error {
    let label = DEVICE_PLATFORM_LABELS.get(platform);
    refusal(Code::PlatformNotReady, format!("{label} devices are off. Ask the owner to enable them in Settings → Devices."))
}
/// A stored lease this build has no summary for (TS answers `null` where a lease is promised).
fn unknown_platform(lease: &StoredDeviceLease) -> rt::Error {
    refusal(Code::Internal, format!("{} runs a platform this version does not know.", describe_lease(lease)))
}

fn host_allowed(host: &dyn DeviceHost, access: Option<&dyn DeviceMachineAccess>) -> bool {
    host.box_info().is_none_or(|info| box_allows_devices(&info.box_id, access))
}

fn live_leases_on(leases: &[StoredDeviceLease], host_id: &str) -> i64 {
    leases.iter().filter(|lease| lease.host_id == host_id && is_live_lease(lease)).count() as i64
}

/// Whether `device_param` names the lease's device on `host_id`: its id or its stream's `device` parameter.
fn shows(lease: &StoredDeviceLease, host_id: &str, device_param: &str) -> bool {
    let stream = lease.stream.as_ref().and_then(Option::as_ref);
    lease.host_id == host_id && (lease.device_id.as_deref() == Some(device_param) || stream.is_some_and(|stream| stream.device_param == device_param))
}

fn lost(lease: StoredDeviceLease, reason: &str) -> StoredDeviceLease {
    StoredDeviceLease { state: "lost".into(), error: Some(Some(reason.to_owned())), ..lease }
}

const fn controller_of(actor: DeviceActor) -> DeviceController {
    match actor {
        DeviceActor::Agent => DeviceController::Agent,
        DeviceActor::User => DeviceController::User,
    }
}

const fn platform_enabled(settings: &DevicesSettings, platform: DevicePlatform) -> bool {
    match platform {
        DevicePlatform::Android => settings.android.enabled,
        DevicePlatform::Ios => settings.ios.enabled,
    }
}

/// A research host's setup runs apart: a template build takes hours, and the platform's own setups never wait on it.
fn setup_key(host: Option<&dyn DeviceHost>, platform: DevicePlatform) -> String {
    host.filter(|host| host.research().is_some()).map_or_else(|| platform.as_str().to_owned(), |host| host.id().to_owned())
}

/// One `ensure_ready` progress on the job.
fn setup_progress(job: &mut DeviceSetupJob, progress: DeviceHostProgress) {
    let at = job.steps.iter().position(|step| step.id == progress.step).unwrap_or_else(|| {
        job.steps.push(DeviceSetupStep { id: progress.step.clone(), label: progress.label.clone(), state: DeviceSetupStepState::Pending, detail: None });
        job.steps.len() - 1
    });
    if let Some(step) = job.steps.get_mut(at) {
        step.state = match progress.state {
            DeviceHostProgressState::Running => DeviceSetupStepState::Running,
            DeviceHostProgressState::Done => DeviceSetupStepState::Done,
            DeviceHostProgressState::Failed => DeviceSetupStepState::Failed,
            DeviceHostProgressState::Skipped => DeviceSetupStepState::Skipped,
        };
        if progress.detail.is_some() {
            step.detail = progress.detail;
        }
    }
    if let Some(percent) = progress.percent {
        job.percent = Some(rt::num::max(0.0, rt::num::min(100.0, percent)));
    }
    if let Some(line) = progress.log_line {
        job.log_line = Some(rt::str16::slice(&line, 0, 500).into_owned());
    }
}

/// The profiles Settings → Devices offers on `platform` (`settings.<platform>.profiles`), in catalog order.
fn offered_profiles(settings: &DevicesSettings, platform: DevicePlatform) -> Vec<&'static DeviceProfile> {
    let offered = match platform {
        DevicePlatform::Android => &settings.android.profiles,
        DevicePlatform::Ios => &settings.ios.profiles,
    };
    DEVICE_PROFILES.iter().filter(|profile| profile.platform == platform && offered.contains(&profile.id)).collect()
}

/// The platform's default profile when offered, else the first offered (the default when none is).
fn default_profile(offered: &[&'static DeviceProfile], platform: DevicePlatform) -> &'static str {
    let default = DEFAULT_DEVICE_PROFILE.get(platform);
    if offered.iter().any(|profile| profile.id == default) {
        return default;
    }
    offered.first().map_or(default, |profile| &profile.id)
}

/// The profile an agent's `open_device` opens: the one it named, when Settings → Devices offers it (as the panel's picker); none
/// named, the platform's default when offered, else the first offered.
fn agent_profile(settings: &DevicesSettings, platform: DevicePlatform, id: Option<&str>) -> rt::Result<String> {
    let offered = offered_profiles(settings, platform);
    let label = DEVICE_PLATFORM_LABELS.get(platform);
    let how = format!("The owner can enable more in Settings → Devices → {label} → Profiles.");
    if offered.is_empty() {
        return Err(refusal(Code::PlatformNotReady, format!("No {label} profile is enabled in Settings → Devices. {how}")));
    }
    let Some(id) = id else { return Ok(default_profile(&offered, platform).to_owned()) };
    let profile = resolve_profile(platform, Some(id))?;
    if !offered.iter().any(|entry| entry.id == profile.id) {
        let enabled: Vec<&str> = offered.iter().map(|entry| entry.id.as_str()).collect();
        let message = format!(
            "{} ({}) is not enabled in Settings → Devices. Enabled {label} profiles: {}. {how}",
            profile.label,
            profile.id,
            enabled.join(", ")
        );
        return Err(refusal(Code::InvalidArgument, message));
    }
    Ok(profile.id.clone())
}

fn resolve_profile(platform: DevicePlatform, id: Option<&str>) -> rt::Result<&'static DeviceProfile> {
    let profile = device_profile(id.unwrap_or(DEFAULT_DEVICE_PROFILE.get(platform)));
    profile.filter(|profile| profile.platform == platform).ok_or_else(|| {
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        let id = id.unwrap_or("undefined");
        refusal(Code::InvalidArgument, format!("{id} is not a {label} profile. Call list_devices for the profiles."))
    })
}

/// A queued pool request's wait as a booting step: `(step, label)`.
fn wait_progress(platform: DevicePlatform, reason: DevicePoolWaitReason, host_label: Option<&str>, eta_seconds: Option<i64>) -> (&'static str, String) {
    let eta = eta_seconds.filter(|eta| *eta > 0).map(|eta| format!(" (about {} min)", rt::num::round_i64(eta as f64 / 60.0).max(1))).unwrap_or_default();
    let label = DEVICE_PLATFORM_LABELS.get(platform);
    match (reason, host_label) {
        (DevicePoolWaitReason::HostStarting, Some(host)) => ("prepare-host", format!("Waiting for {host} to start{eta}")),
        (DevicePoolWaitReason::HostStarting, None) => ("rent-host", format!("Renting a host for {label}{eta}")),
        (DevicePoolWaitReason::Budget, _) => ("queue", "Waiting for room under the device pool's hourly cap".to_owned()),
        (DevicePoolWaitReason::Capacity, _) => ("queue", format!("Waiting for a free {label} device{eta}")),
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
