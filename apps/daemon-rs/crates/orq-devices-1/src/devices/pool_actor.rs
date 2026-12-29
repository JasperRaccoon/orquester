//! Port of apps/daemon/src/devices/pool-actor.ts: the device pool actor, which runs
//! [`decide_pool`](super::pool::decide_pool) over the queued lease requests and the hosts, and does what it answers:
//!
//! - **Queue.** `acquire` queues one request (its deadline is the decision's); a placement resolves it with the host and a slot
//!   reserved until the service has recorded the lease (`done()`); a failure rejects it with a [`PoolRefusal`] the service words
//!   for the agent or the panel.
//! - **Scale up.** `provision` on the factory that rents the platform (it owns the rental: provider, size, its spend rules), one
//!   rental in flight per platform (factories rent one at a time); while in flight it is a `pending` host whose future slots
//!   count, and the decision's further hosts follow once it resolves. A host the factory adds while renting takes the pending
//!   one's place. A failed rental fails the requests it was for, and holds back rentals ahead of demand for a while.
//! - **Scale down.** `destroy()` on idle and drained rented hosts (the one idle teardown of rented hosts:
//!   `pool.idleTeardownMinutes`; the factories only clean up failed ones), sparing the platform's `minWarmHosts`.
//! - **Spend.** Read from `deps.spend` (the box records: the factories' own source), never counted twice.
//! - **Learned capacity.** A host the pool rented reports its capacity once ready: recorded per platform + provider + size, and
//!   new hosts are planned with it.
//! - **Drain.** Drained host ids persist; a drained rented host is destroyed once empty.
//! - **Cache warming.** `warm_caches` dispatches the box provider's cache run per OS, tracked as a `cache-warm` setup job; a pool
//!   host's cache miss warms at most once a day; while the pool may rent without asking, caches older than 6 days are refreshed
//!   (the provider evicts caches unused for 7 days). A run's id is persisted when dispatched (`cache.<os>.lastRunId`, no
//!   conclusion yet): after a restart its polling resumes.
//!
//! Every change is published as a `DevicePoolSummary` (`devices.pool`) when it differs. Ticks run on every host or lease change
//! (`kick`), at each queue deadline, and every 30 s (spend, idle teardown, warm minimum, cache refresh).
use super::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use super::host::{
    DeviceHost, DeviceHostCacheState, DeviceHostFactory, DeviceHostProvisionRequest, DeviceHostRegistry, DeviceRentalCaps, DeviceRentalQuote, ProgressFn,
};
use super::pool::{
    EPSILON, PoolApproval, PoolDecision, PoolFailureCode, PoolHost, PoolInput, PoolLearnedCapacity, PoolOffers, PoolQueued, PoolRentalOffer, PoolRequest,
    PoolScaleDownReason, PoolScaleUpReason, decide_pool, host_cap,
};
use super::store::DevicePoolStore;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DEVICE_PLATFORM_LABELS, DEVICE_PLATFORMS, DeviceCapacity, DeviceHostDrainReason, DeviceHostKind, DeviceHostPoolInfo, DeviceHostStatus,
    DevicePlacementMode, DevicePlatform, DevicePoolLearnedCapacity, DevicePoolPlatformSummary, DevicePoolSpend, DevicePoolSummary, DevicePoolWaitReason,
    DevicePoolWaiter, DeviceSetupJob, DeviceSetupJobKind, DeviceSetupJobState, DeviceSetupStep, DeviceSetupStepState, DevicesSettings,
};
use orq_config_3::config_pkg::{DeviceLearnedCapacity, DevicePoolCacheState, DevicePoolRental};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::json::{Map, Value};
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The periodic tick (spend, idle teardown, warm minimum, cache refresh).
const POOL_TICK_MS: i64 = 30_000;
/// After a failed rental, no rental ahead of demand for this long.
const RENTAL_BACKOFF_MS: i64 = 5 * 60_000;
/// A host whose teardown failed is not torn down again for this long.
const TEARDOWN_BACKOFF_MS: i64 = 5 * 60_000;
/// Caches older than this are refreshed while the pool rents without asking (evicted after 7 days unused).
const CACHE_REFRESH_MS: i64 = 6 * 24 * 60 * 60_000;
/// A cache miss warms at most once in this long.
const CACHE_MISS_WARM_MS: i64 = 24 * 60 * 60_000;
/// No automatic warm for this long after the last run was started.
const CACHE_RETRY_MS: i64 = 60 * 60_000;
/// A refresh whose run failed is tried again after an hour, then after twice as long each time, at most this (each run is billed).
const CACHE_RETRY_MAX_MS: i64 = 24 * 60 * 60_000;
/// How often a running cache warm's state is read.
const CACHE_POLL_MS: i64 = 20_000;
/// A cache warm still running after this long is given up on.
const CACHE_POLL_LIMIT_MS: i64 = 3 * 60 * 60_000;

rt::string_enum! {
    /// A device cache's box OS.
    pub enum DeviceCacheOs {
        Linux = "linux",
        Macos = "macos",
    }
}

/// `DEVICE_CACHE_OS[platform]`: which box OS a platform's device hosts run.
pub const fn device_cache_os(platform: DevicePlatform) -> DeviceCacheOs {
    match platform {
        DevicePlatform::Android => DeviceCacheOs::Linux,
        DevicePlatform::Ios => DeviceCacheOs::Macos,
    }
}

/// A cache run [`DeviceCacheWarmer::dispatch`] started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCacheDispatched {
    pub run_id: String,
    pub html_url: Option<String>,
}

rt::string_enum! {
    /// [`DeviceCacheRunStatus::state`].
    pub enum DeviceCacheRunState {
        Queued = "queued",
        Running = "running",
        Completed = "completed",
        Gone = "gone",
    }
}

/// A cache run as [`DeviceCacheWarmer::status`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCacheRunStatus {
    pub state: DeviceCacheRunState,
    pub conclusion: Option<String>,
    pub html_url: Option<String>,
}

/// The box service's device-cache runs (Blacksmith `orquester-device-cache.yml`).
#[async_trait(?Send)]
pub trait DeviceCacheWarmer {
    async fn dispatch(&self, os: DeviceCacheOs) -> rt::Result<DeviceCacheDispatched>;
    async fn status(&self, run_id: &str) -> rt::Result<DeviceCacheRunStatus>;
}

rt::string_enum! {
    /// [`PoolRefusal::code`].
    pub enum PoolRefusalCode {
        DeviceCapacity = "DEVICE_CAPACITY",
        Budget = "budget",
        Approval = "approval",
        Disabled = "disabled",
        Cancelled = "cancelled",
        Stopped = "stopped",
        RentalFailed = "rental-failed",
    }
}
impl From<PoolFailureCode> for PoolRefusalCode {
    fn from(code: PoolFailureCode) -> Self {
        match code {
            PoolFailureCode::DeviceCapacity => Self::DeviceCapacity,
            PoolFailureCode::Budget => Self::Budget,
            PoolFailureCode::Approval => Self::Approval,
            PoolFailureCode::Disabled => Self::Disabled,
        }
    }
}

/// Why a queued request was refused (the service words it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolRefusal {
    pub code: PoolRefusalCode,
    pub platform: DevicePlatform,
    pub detail: Option<String>,
}
impl PoolRefusal {
    /// `new PoolRefusal(code, platform)`; `detail` is a public field.
    pub fn new(code: impl Into<PoolRefusalCode>, platform: DevicePlatform) -> Self {
        Self { code: code.into(), platform, detail: None }
    }
}
impl ErrorClass for PoolRefusal {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        format!("device pool: {}", self.code)
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("platform".to_string(), Value::from(self.platform.as_str()))]);
        props.extend(self.detail.iter().map(|detail| ("detail".to_string(), detail.as_str().into())));
        props
    }
    fn class_name(&self) -> Cow<'static, str> {
        "PoolRefusal".into()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "platform", "detail"]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolAcquireRequest {
    pub thread_id: String,
    pub platform: DevicePlatform,
    pub profile: String,
    pub rental_approved: bool,
}

/// What a queued request hears while it waits (the panel's booting steps).
#[derive(Clone, Default)]
pub struct PoolWaitHooks {
    /// It waits in the queue (called again when its reason, host or estimate changes).
    pub on_queued: Option<Rc<dyn Fn(&PoolQueued)>>,
    /// A host the pool rents for it reports progress (`rent-host`, `prepare-host`, …).
    pub on_progress: Option<ProgressFn>,
}

/// A placed request: its host, and the slot held until the lease exists.
#[derive(Clone)]
pub struct PoolAcquired {
    pub host: Rc<dyn DeviceHost>,
    /// It holds one of the pool's reserved slots on `host` (until `done()`).
    pub reserved: bool,
    done: Rc<dyn Fn()>,
}
impl PoolAcquired {
    pub fn new(host: Rc<dyn DeviceHost>, reserved: bool, done: impl Fn() + 'static) -> Self {
        Self { host, reserved, done: Rc::new(done) }
    }
    /// The lease was recorded (or the open gave up): the reserved slot is freed. Only the first call counts.
    pub fn done(&self) {
        (self.done)()
    }
}

/// Spend on device-host boxes (UTC days and months).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PoolSpend {
    pub today_usd: f64,
    pub month_usd: f64,
    /// What running boxes are committed to until their deadline; `None`: 0.
    pub committed_usd: Option<f64>,
}

/// The constructor argument of [`DevicePool`].
#[derive(Clone)]
pub struct DevicePoolDeps {
    pub store: Rc<DevicePoolStore>,
    pub hosts: Rc<DeviceHostRegistry>,
    pub factories: Vec<Rc<dyn DeviceHostFactory>>,
    pub settings: Rc<dyn Fn() -> DevicesSettings>,
    /// Live leases on a host.
    pub leases_on: Rc<dyn Fn(&str) -> i64>,
    /// Publish the summary (`devices.pool`).
    pub publish: Rc<dyn Fn(DevicePoolSummary)>,
    /// Spend from the box records (`device_host_spend`); absent: 0.
    pub spend: Option<Rc<dyn Fn() -> PoolSpend>>,
    /// The box service's cache runs; `None` (or a `None` answer) while unavailable.
    pub cache_warmer: Option<Rc<dyn Fn() -> Option<Rc<dyn DeviceCacheWarmer>>>>,
    pub now: Rc<dyn Fn() -> i64>,
    /// A random UUID when `None`.
    pub id: Option<Rc<dyn Fn() -> String>>,
    pub logger: Rc<dyn Logger>,
    /// Run the periodic tick and cache polls (true when `None`; tests call `tick()` / `poll_cache_run`). Queue deadlines always run.
    pub timers: Option<bool>,
    /// Whether the pool may place on a host now (a Hidden machine's, or one with "Device simulators" off, it may not); absent:
    /// every host.
    pub placeable: Option<Rc<dyn Fn(&dyn DeviceHost) -> bool>>,
}

/// What [`DevicePool::warm_caches`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct WarmCachesResult {
    pub started: bool,
    pub message: Option<String>,
    pub job: DeviceSetupJob,
}

struct Waiter {
    request: PoolRequest,
    settle: Deferred<rt::Result<PoolAcquired>>,
    queued: RefCell<Option<PoolQueued>>,
    signal: AbortSignal,
    /// Its `abort` listener on `signal`.
    on_abort: Cell<Option<u64>>,
    hooks: PoolWaitHooks,
}

struct PendingRental {
    id: String,
    platform: DevicePlatform,
    started_at: i64,
    offer: PoolRentalOffer,
    /// The host the factory added while renting (it stands in for this placeholder).
    host_id: RefCell<Option<String>>,
}

struct CacheRun {
    job: RefCell<DeviceSetupJob>,
    run_id: RefCell<Option<String>>,
    timer: RefCell<Option<Timer>>,
    started_at: i64,
}
impl CacheRun {
    /// A copy of its job.
    fn job(&self) -> DeviceSetupJob {
        self.job.borrow().clone()
    }
    fn is_running(&self) -> bool {
        self.job.borrow().state == DeviceSetupJobState::Running
    }
}

/// What asked for a cache run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheRunTrigger {
    Owner,
    Miss,
    Refresh,
}

fn round(usd: f64) -> f64 {
    rt::num::round(usd * 1e4) / 1e4
}
fn parse_ms(iso: Option<&str>) -> Option<i64> {
    iso.filter(|iso| !iso.is_empty()).and_then(rt::date::parse_ms)
}
/// When the caches were last warmed: the last run that succeeded (`last_warm_at` is any dispatched run's).
fn warmed_at(cache: &DevicePoolCacheState) -> Option<&str> {
    if cache.last_conclusion.as_deref() == Some("success") { cache.last_warm_at.as_deref() } else { cache.last_success_at.as_deref() }
}
fn setup_step(id: &str, label: String, state: DeviceSetupStepState, detail: Option<&str>) -> DeviceSetupStep {
    DeviceSetupStep { id: id.to_owned(), label, state, detail: detail.map(str::to_owned) }
}
/// The pool's summed $/h.
fn hourly_usd<'a>(hosts: impl IntoIterator<Item = &'a PoolHost>) -> f64 {
    hosts.into_iter().fold(0.0, |sum, host| sum + host.hourly_usd.unwrap_or(0.0))
}

/// The device pool.
pub struct DevicePool {
    deps: DevicePoolDeps,
    waiters: RefCell<IndexMap<String, Rc<Waiter>>>,
    reserved: RefCell<IndexMap<String, i64>>,
    pending: RefCell<IndexMap<String, Rc<PendingRental>>>,
    /// Hosts whose `destroy` is in flight.
    destroying: RefCell<IndexSet<String>>,
    /// When each host's last teardown failed (ms).
    teardown_failed_at: RefCell<IndexMap<String, i64>>,
    /// Since when each host has had no lease (ms).
    idle_since: RefCell<IndexMap<String, i64>>,
    /// Hosts present at the last tick (a new box host may be a pending rental's).
    seen: RefCell<IndexSet<String>>,
    rental_failed_at: RefCell<IndexMap<DevicePlatform, i64>>,
    cache_runs: RefCell<IndexMap<DevicePlatform, Rc<CacheRun>>>,
    cache_attempt_at: RefCell<IndexMap<DevicePlatform, i64>>,
    last_decision: RefCell<Option<PoolDecision>>,
    last_published: RefCell<String>,
    tick_timer: RefCell<Option<Timer>>,
    deadline_timer: RefCell<Option<Timer>>,
    kicked: Cell<bool>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    abort: AbortController,
}
impl DevicePool {
    pub fn new(deps: DevicePoolDeps) -> Rc<Self> {
        Rc::new(Self {
            deps,
            waiters: RefCell::default(),
            reserved: RefCell::default(),
            pending: RefCell::default(),
            destroying: RefCell::default(),
            teardown_failed_at: RefCell::default(),
            idle_since: RefCell::default(),
            seen: RefCell::default(),
            rental_failed_at: RefCell::default(),
            cache_runs: RefCell::default(),
            cache_attempt_at: RefCell::default(),
            last_decision: RefCell::default(),
            last_published: RefCell::default(),
            tick_timer: RefCell::default(),
            deadline_timer: RefCell::default(),
            kicked: Cell::default(),
            started: Cell::default(),
            stopped: Cell::default(),
            abort: AbortController::new(),
        })
    }

    // Lifecycle

    /// Load `device-pool.json`, forget rentals and drains of hosts that did not come back, tick.
    pub async fn start(self: &Rc<Self>) {
        if self.started.get() {
            return;
        }
        self.deps.store.load().await;
        self.started.set(true);
        let present: IndexSet<String> = self.deps.hosts.list().iter().map(|host| host.id().to_owned()).collect();
        let changed = {
            let mut state = self.deps.store.state_mut();
            let before = (state.rentals.len(), state.draining_host_ids.len());
            state.rentals.retain(|rental| present.contains(&rental.host_id));
            state.draining_host_ids.retain(|id| present.contains(id));
            before != (state.rentals.len(), state.draining_host_ids.len())
        };
        if changed {
            self.deps.store.persist().detach();
        }
        self.seen.borrow_mut().extend(present);
        self.resume_cache_runs();
        if self.deps.timers != Some(false) {
            let this = self.clone();
            *self.tick_timer.borrow_mut() = Some(set_interval(POOL_TICK_MS, move || this.tick()).unref());
        }
        self.tick();
    }

    /// Stop: queued requests fail, rentals in flight are aborted, timers end; the record is flushed.
    pub async fn stop(self: &Rc<Self>) {
        self.stopped.set(true);
        for timer in [self.tick_timer.take(), self.deadline_timer.take()].into_iter().flatten() {
            timer.clear();
        }
        self.abort.abort();
        for run in self.cache_runs.borrow().values() {
            if let Some(timer) = &*run.timer.borrow() {
                timer.clear();
            }
        }
        let waiters: Vec<Rc<Waiter>> = self.waiters.borrow().values().cloned().collect();
        for waiter in waiters {
            self.refuse(&waiter, PoolRefusal::new(PoolRefusalCode::Stopped, waiter.request.platform));
        }
        if self.started.get() {
            self.deps.store.persist().await;
        }
    }

    /// Something changed (a host, a lease, the settings): tick once soon.
    pub fn kick(self: &Rc<Self>) {
        if !self.started.get() || self.stopped.get() || self.kicked.get() {
            return;
        }
        self.kicked.set(true);
        let this = self.clone();
        rt::next_tick(move || {
            this.kicked.set(false);
            this.tick();
        });
    }

    // Requests

    /// Queue a lease request, now: resolves once a host has a slot for it (reserved until `done()`), or rejects with a
    /// [`PoolRefusal`].
    pub fn acquire(self: &Rc<Self>, input: PoolAcquireRequest, signal: &AbortSignal, hooks: PoolWaitHooks) -> Promise<rt::Result<PoolAcquired>> {
        if !self.started.get() || self.stopped.get() {
            return Promise::resolved(Err(PoolRefusal::new(PoolRefusalCode::Stopped, input.platform).into()));
        }
        if signal.aborted() {
            return Promise::resolved(Err(PoolRefusal::new(PoolRefusalCode::Cancelled, input.platform).into()));
        }
        let request = PoolRequest {
            id: self.new_id(),
            requested_at: (self.deps.now)(),
            thread_id: input.thread_id,
            platform: input.platform,
            profile: input.profile,
            rental_approved: input.rental_approved,
        };
        let id = request.id.clone();
        let settle = Deferred::new();
        let promise = settle.promise();
        let waiter = Rc::new(Waiter { request, settle, queued: RefCell::default(), signal: signal.clone(), on_abort: Cell::default(), hooks });
        self.waiters.borrow_mut().insert(id.clone(), waiter.clone());
        let this = self.clone();
        waiter.on_abort.set(Some(signal.on_abort(move |_| {
            let Some(waiter) = this.waiter(&id) else { return };
            this.refuse(&waiter, PoolRefusal::new(PoolRefusalCode::Cancelled, waiter.request.platform));
            this.kick();
        })));
        self.tick();
        promise
    }

    /// What opening a device on `platform` would rent now, for the spend card: the quote (its `needs_approval` is the pool's view,
    /// `caps` filled) when this request would need a new host; `None` when an existing or starting host takes it, or nothing can
    /// be rented.
    pub fn plan_rental(&self, platform: DevicePlatform, thread_id: &str, profile: &str) -> Option<DeviceRentalQuote> {
        if !self.started.get() || self.stopped.get() {
            return None;
        }
        let factory = self.provisioner(platform)?;
        let probe = PoolRequest {
            id: "plan".into(),
            platform,
            profile: profile.to_owned(),
            thread_id: thread_id.to_owned(),
            requested_at: (self.deps.now)(),
            rental_approved: false,
        };
        let mut requests = self.requests();
        requests.push(probe);
        let decision = self.decide(&requests);
        let needs_approval = decision.failures.iter().find(|entry| entry.request_id == "plan").is_some_and(|entry| entry.code == PoolFailureCode::Approval);
        let rented = decision.scale_up.iter().any(|entry| entry.request_ids.iter().any(|id| id == "plan"));
        if !needs_approval && !rented {
            return None;
        }
        let quote = factory.provision_quote(platform)?;
        Some(DeviceRentalQuote { needs_approval, caps: Some(self.caps()), ..quote })
    }

    // Drain

    /// Slots the pool holds on a host for placed requests whose lease is not recorded yet.
    pub fn reserved_on(&self, host_id: &str) -> i64 {
        self.reserved.borrow().get(host_id).copied().unwrap_or(0)
    }

    pub fn is_draining(&self, host_id: &str) -> bool {
        self.deps.store.state().draining_host_ids.iter().any(|id| id == host_id)
    }

    /// No new leases on the host; a rented one is destroyed once its leases end.
    pub fn drain(self: &Rc<Self>, host_id: &str) {
        if self.is_draining(host_id) {
            return;
        }
        self.deps.store.state_mut().draining_host_ids.push(host_id.to_owned());
        self.deps.store.persist().detach();
        self.kick();
    }

    pub fn undrain(self: &Rc<Self>, host_id: &str) {
        if !self.is_draining(host_id) {
            return;
        }
        self.deps.store.state_mut().draining_host_ids.retain(|id| id != host_id);
        self.deps.store.persist().detach();
        self.kick();
    }

    /// A host's place in the fleet (`DeviceHostSummary.pool`): `None` for this host while it is not drained.
    pub fn pool_info(&self, host: &dyn DeviceHost) -> Option<DeviceHostPoolInfo> {
        let draining = self.is_draining(host.id());
        if host.kind() == DeviceHostKind::Local && !draining {
            return None;
        }
        let since = self.idle_since.borrow().get(host.id()).copied();
        let warm = self.last_decision.borrow().as_ref().is_some_and(|decision| decision.warm_host_ids.iter().any(|id| id == host.id()));
        Some(DeviceHostPoolInfo {
            draining,
            drain_reason: draining.then_some(DeviceHostDrainReason::Owner),
            warm,
            idle_since: since.filter(|_| (self.deps.leases_on)(host.id()) == 0).map(rt::date::iso),
        })
    }

    // Cache warming

    /// "Warm caches" for a platform: dispatch its cache run, or report the one already running. A `DeviceError` when the box
    /// service is unavailable.
    pub async fn warm_caches(self: &Rc<Self>, platform: DevicePlatform) -> rt::Result<WarmCachesResult> {
        let Some(warmer) = self.warmer() else {
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "Warming device caches needs Ephemeral AI VMs on, with Blacksmith set up.").into());
        };
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        if let Some(running) = self.running_cache_run(platform) {
            return Ok(WarmCachesResult { started: false, message: Some(format!("A {label} cache run is already running.")), job: running.job() });
        }
        let job = rt::spawn(self.clone().start_cache_run(warmer, platform, CacheRunTrigger::Owner)).await.job();
        if job.state == DeviceSetupJobState::Failed {
            return Ok(WarmCachesResult { started: false, message: job.error.clone(), job });
        }
        Ok(WarmCachesResult { started: true, message: Some(format!("Building the {label} device caches (a few minutes; billed by the box provider).")), job })
    }

    /// Cache runs dispatched before a restart and not concluded (`last_run_id` with no `last_conclusion`): tracked again as running
    /// jobs and polled now.
    fn resume_cache_runs(self: &Rc<Self>) {
        let now = (self.deps.now)();
        for &platform in DEVICE_PLATFORMS {
            let cache = self.deps.store.state().cache.get(device_cache_os(platform).as_str()).cloned();
            let Some(cache) = cache.filter(|cache| cache.last_conclusion.is_none()) else { continue };
            let Some(run_id) = cache.last_run_id.filter(|id| !id.is_empty()) else { continue };
            if self.cache_runs.borrow().contains_key(&platform) {
                continue;
            }
            let started_at = parse_ms(cache.last_warm_at.as_deref()).unwrap_or(now);
            let label = DEVICE_PLATFORM_LABELS.get(platform);
            let steps = vec![
                setup_step("dispatch", format!("Start the {label} cache run"), DeviceSetupStepState::Done, Some("Resumed after Orquester restarted.")),
                setup_step("run", "Build and save the caches".into(), DeviceSetupStepState::Running, None),
            ];
            let job = self.new_cache_job(platform, steps, Some("Reading the run"), started_at);
            self.deps.logger.info(&format!("[devices] resuming the {label} cache run {run_id}"));
            let run = Rc::new(CacheRun { job: RefCell::new(job), run_id: RefCell::new(Some(run_id)), timer: RefCell::default(), started_at });
            self.cache_runs.borrow_mut().insert(platform, run.clone());
            self.cache_attempt_at.borrow_mut().insert(platform, started_at);
            match self.warmer() {
                Some(warmer) => rt::spawn(self.clone().poll_run(warmer, platform, run)).detach(),
                None => self.schedule_cache_poll(platform, run),
            }
        }
    }

    fn new_cache_job(&self, platform: DevicePlatform, steps: Vec<DeviceSetupStep>, log_line: Option<&str>, started_at: i64) -> DeviceSetupJob {
        DeviceSetupJob {
            id: self.new_id(),
            kind: Some(DeviceSetupJobKind::CacheWarm),
            url: Some(None),
            platform,
            host_id: "pool".into(),
            state: DeviceSetupJobState::Running,
            steps,
            percent: None,
            log_line: log_line.map(str::to_owned),
            error: None,
            started_at: rt::date::iso(started_at),
            finished_at: None,
        }
    }

    /// `deps.cacheWarmer?.() ?? null`: the box service's warmer as it is now (it may come and go).
    fn warmer(&self) -> Option<Rc<dyn DeviceCacheWarmer>> {
        self.deps.cache_warmer.as_ref().and_then(|warmer| warmer())
    }

    fn running_cache_run(&self, platform: DevicePlatform) -> Option<Rc<CacheRun>> {
        self.cache_runs.borrow().get(&platform).filter(|run| run.is_running()).cloned()
    }

    /// Copies of the tracked cache runs' jobs.
    pub fn cache_jobs(&self) -> Vec<DeviceSetupJob> {
        self.cache_runs.borrow().values().map(|run| run.job()).collect()
    }

    async fn start_cache_run(self: Rc<Self>, warmer: Rc<dyn DeviceCacheWarmer>, platform: DevicePlatform, trigger: CacheRunTrigger) -> Rc<CacheRun> {
        let now = (self.deps.now)();
        let detail = match trigger {
            CacheRunTrigger::Owner => None,
            CacheRunTrigger::Miss => Some("A pool host started without caches."),
            CacheRunTrigger::Refresh => Some("Weekly refresh."),
        };
        let steps = vec![
            setup_step("dispatch", format!("Start the {} cache run", DEVICE_PLATFORM_LABELS.get(platform)), DeviceSetupStepState::Running, detail),
            setup_step("run", "Build and save the caches".into(), DeviceSetupStepState::Pending, None),
        ];
        let job = self.new_cache_job(platform, steps, None, now);
        let run = Rc::new(CacheRun { job: RefCell::new(job), run_id: RefCell::default(), timer: RefCell::default(), started_at: now });
        self.cache_runs.borrow_mut().insert(platform, run.clone());
        self.cache_attempt_at.borrow_mut().insert(platform, now);
        self.publish();
        match warmer.dispatch(device_cache_os(platform)).await {
            Ok(started) => {
                *run.run_id.borrow_mut() = Some(started.run_id.clone());
                {
                    let mut job = run.job.borrow_mut();
                    job.url = Some(started.html_url);
                    for (step, state) in job.steps.iter_mut().zip([DeviceSetupStepState::Done, DeviceSetupStepState::Running]) {
                        step.state = state;
                    }
                }
                let dispatched_at = rt::date::iso((self.deps.now)());
                self.edit_cache_state(platform, |cache| {
                    cache.last_success_at = warmed_at(cache).map(str::to_owned);
                    cache.last_warm_at = Some(dispatched_at.clone());
                    cache.last_run_id = Some(started.run_id);
                    cache.last_conclusion = None;
                    if trigger == CacheRunTrigger::Miss {
                        cache.last_auto_warm_at = Some(dispatched_at);
                    }
                });
                self.deps.store.persist().detach();
                self.schedule_cache_poll(platform, run.clone());
            }
            Err(error) => self.finish_cache_run(&run, false, Some(format!("The cache run could not start: {}", error.message()))),
        }
        self.publish();
        run
    }

    /// The next poll, with the box service's warmer as it is then.
    fn schedule_cache_poll(self: &Rc<Self>, platform: DevicePlatform, run: Rc<CacheRun>) {
        if self.stopped.get() || self.deps.timers == Some(false) {
            return;
        }
        let (this, polled) = (self.clone(), run.clone());
        let timer = set_timeout(CACHE_POLL_MS, move || {
            if let Some(warmer) = this.warmer() {
                rt::spawn(this.clone().poll_run(warmer, platform, polled)).detach();
                return;
            }
            if this.give_up_cache_run(&polled) {
                this.publish();
            } else {
                this.schedule_cache_poll(platform, polled);
            }
        });
        *run.timer.borrow_mut() = Some(timer.unref());
    }

    /// A run past [`CACHE_POLL_LIMIT_MS`] is failed (and concluded, so a restart does not resume it).
    fn give_up_cache_run(&self, run: &CacheRun) -> bool {
        if (self.deps.now)() - run.started_at <= CACHE_POLL_LIMIT_MS {
            return false;
        }
        let platform = run.job.borrow().platform;
        self.edit_cache_state(platform, |cache| cache.last_conclusion = Some("timed-out".into()));
        self.deps.store.persist().detach();
        self.finish_cache_run(run, false, Some("The cache run did not finish in 3 hours.".into()));
        true
    }

    /// Read the platform's cache run's state once (the timer does it; tests too).
    pub async fn poll_cache_run(self: &Rc<Self>, warmer: Rc<dyn DeviceCacheWarmer>, platform: DevicePlatform) {
        let run = self.cache_runs.borrow().get(&platform).cloned();
        if let Some(run) = run {
            self.clone().poll_run(warmer, platform, run).await;
        }
    }

    async fn poll_run(self: Rc<Self>, warmer: Rc<dyn DeviceCacheWarmer>, platform: DevicePlatform, run: Rc<CacheRun>) {
        let run_id = run.run_id.borrow().clone().filter(|id| !id.is_empty());
        let Some(run_id) = run_id.filter(|_| run.is_running() && !self.stopped.get()) else { return };
        match warmer.status(&run_id).await {
            Ok(status) => {
                if let Some(url) = status.html_url.filter(|url| !url.is_empty()) {
                    run.job.borrow_mut().url = Some(Some(url));
                }
                if matches!(status.state, DeviceCacheRunState::Completed | DeviceCacheRunState::Gone) {
                    let gone = status.state == DeviceCacheRunState::Gone;
                    let ok = !gone && status.conclusion.as_deref() == Some("success");
                    let conclusion = status.conclusion.clone().unwrap_or_else(|| status.state.as_str().to_owned());
                    self.edit_cache_state(platform, |cache| cache.last_conclusion = Some(conclusion));
                    self.deps.store.persist().detach();
                    let error = if ok {
                        None
                    } else if gone {
                        Some("The cache run is gone.".to_owned())
                    } else {
                        Some(format!("The cache run ended: {}.", status.conclusion.as_deref().unwrap_or("unknown")))
                    };
                    self.finish_cache_run(&run, ok, error);
                    self.publish();
                    return;
                }
                let line = if status.state == DeviceCacheRunState::Queued { "Waiting for a runner" } else { "Building the caches" };
                run.job.borrow_mut().log_line = Some(line.to_owned());
            }
            Err(error) => run.job.borrow_mut().log_line = Some(format!("Could not read the run: {}", error.message())),
        }
        if !self.give_up_cache_run(&run) {
            self.schedule_cache_poll(platform, run);
        }
        self.publish();
    }

    /// The run is `done`, or `failed` with `error`.
    fn finish_cache_run(&self, run: &CacheRun, done: bool, error: Option<String>) {
        let finished_at = rt::date::iso((self.deps.now)());
        let mut job = run.job.borrow_mut();
        job.state = if done { DeviceSetupJobState::Done } else { DeviceSetupJobState::Failed };
        job.error = error;
        if done {
            job.percent = Some(100.0);
        }
        job.finished_at = Some(finished_at);
        for step in &mut job.steps {
            step.state = match step.state {
                DeviceSetupStepState::Running | DeviceSetupStepState::Pending if done => DeviceSetupStepState::Done,
                DeviceSetupStepState::Running => DeviceSetupStepState::Failed,
                DeviceSetupStepState::Pending => DeviceSetupStepState::Skipped,
                state => state,
            };
        }
    }

    /// Change a platform's cache record (made empty when there is none).
    fn edit_cache_state(&self, platform: DevicePlatform, edit: impl FnOnce(&mut DevicePoolCacheState)) {
        let os = device_cache_os(platform);
        let mut state = self.deps.store.state_mut();
        let mut cache = state.cache.get(os.as_str()).cloned().unwrap_or_default();
        edit(&mut cache);
        state.cache.set(os.as_str(), cache);
    }

    /// A cache miss (once a day) and the weekly refresh while the pool rents without asking.
    fn auto_warm(self: &Rc<Self>, now: i64, settings: &DevicesSettings) {
        let Some(warmer) = self.warmer() else { return };
        for &platform in DEVICE_PLATFORMS {
            if self.running_cache_run(platform).is_some() {
                continue;
            }
            let cache = self.deps.store.state().cache.get(device_cache_os(platform).as_str()).cloned().unwrap_or_default();
            let attempted = self.cache_attempt_at.borrow().get(&platform).copied().or_else(|| parse_ms(cache.last_warm_at.as_deref()));
            if attempted.is_some_and(|attempted| now - attempted < CACHE_RETRY_MS) {
                continue;
            }
            let missed = self.deps.hosts.list().iter().any(|host| {
                host.kind() == DeviceHostKind::Box && host.platforms().contains(&platform) && host.cache_state() == Some(DeviceHostCacheState::Miss)
            });
            let last_auto = parse_ms(cache.last_auto_warm_at.as_deref());
            if missed && last_auto.is_none_or(|last| now - last >= CACHE_MISS_WARM_MS) {
                rt::spawn(self.clone().start_cache_run(warmer.clone(), platform, CacheRunTrigger::Miss)).detach();
                continue;
            }
            let enabled = match platform {
                DevicePlatform::Android => settings.android.enabled,
                DevicePlatform::Ios => settings.ios.enabled,
            };
            let rents = enabled
                && settings.pool.placement != DevicePlacementMode::LocalOnly
                && settings.pool.rent_without_asking
                && self.provisioner(platform).is_some();
            let last = parse_ms(warmed_at(&cache));
            let last_run = parse_ms(cache.last_warm_at.as_deref());
            // The pause grows with the time the runs have been failing since the refresh was due.
            let pause = last.zip(last_run).map_or(CACHE_RETRY_MAX_MS, |(last, run)| CACHE_RETRY_MAX_MS.min(run - last - CACHE_REFRESH_MS));
            if rents && last.is_none_or(|last| now - last >= CACHE_REFRESH_MS) && last_run.is_none_or(|run| now - run >= pause) {
                rt::spawn(self.clone().start_cache_run(warmer.clone(), platform, CacheRunTrigger::Refresh)).detach();
            }
        }
    }

    // The tick

    /// Decide and act once (synchronous; rentals and teardowns run on in the background).
    pub fn tick(self: &Rc<Self>) {
        if !self.started.get() || self.stopped.get() {
            return;
        }
        let now = (self.deps.now)();
        let settings = (self.deps.settings)();
        self.track(now);
        self.learn(now);
        let decision = self.decide(&self.requests());
        *self.last_decision.borrow_mut() = Some(decision.clone());
        self.act(&decision, now);
        self.auto_warm(now, &settings);
        self.schedule_deadline(&decision, now);
        self.publish();
    }

    fn waiter(&self, id: &str) -> Option<Rc<Waiter>> {
        self.waiters.borrow().get(id).cloned()
    }

    fn requests(&self) -> Vec<PoolRequest> {
        self.waiters.borrow().values().map(|waiter| waiter.request.clone()).collect()
    }

    fn decide(&self, requests: &[PoolRequest]) -> PoolDecision {
        let now = (self.deps.now)();
        let settings = (self.deps.settings)();
        let mut offers = PoolOffers::default();
        for &platform in DEVICE_PLATFORMS {
            offers.set(platform, self.offer(platform));
        }
        let learned: Vec<PoolLearnedCapacity> = self
            .deps
            .store
            .state()
            .learned_capacity
            .iter()
            .map(|entry| PoolLearnedCapacity {
                platform: entry.platform.clone(),
                provider: entry.provider.clone(),
                size: entry.size.clone(),
                capacity: entry.capacity,
            })
            .collect();
        let hosts = self.pool_hosts();
        let spent = self.spent();
        decide_pool(PoolInput {
            settings: &settings,
            hosts: &hosts,
            requests,
            now,
            offers,
            learned: &learned,
            // Spent this month plus what running hosts are committed to (the factories' rule too).
            month_spent_usd: spent.month_usd + spent.committed_usd.unwrap_or(0.0),
        })
    }

    fn spent(&self) -> PoolSpend {
        self.deps.spend.as_ref().map(|spend| spend()).unwrap_or_default()
    }

    fn offer(&self, platform: DevicePlatform) -> Option<PoolRentalOffer> {
        // A factory that cannot quote now cannot rent now (its provider is off or not set up).
        let quote = self.provisioner(platform)?.provision_quote(platform)?;
        Some(PoolRentalOffer {
            provider: quote.provider,
            size: quote.size,
            hourly_usd: quote.hourly_usd,
            lifetime_minutes: quote.lifetime_minutes,
            pre_approved: !quote.needs_approval,
        })
    }

    fn provisioner(&self, platform: DevicePlatform) -> Option<Rc<dyn DeviceHostFactory>> {
        self.deps.factories.iter().find(|factory| factory.can_provision() && factory.platforms().contains(&platform)).cloned()
    }

    /// The platforms a new host can be rented for now: placement may rent, a factory quotes one, and the pool's caps
    /// (`decide_pool`) allow it.
    pub fn rentable_platforms(&self) -> Vec<DevicePlatform> {
        let pool = (self.deps.settings)().pool;
        if pool.placement == DevicePlacementMode::LocalOnly {
            return Vec::new();
        }
        let hosts = self.pool_hosts();
        let rented: Vec<&PoolHost> = hosts.iter().filter(|host| host.kind == DeviceHostKind::Box).collect();
        if rented.len() as i64 + 1 > pool.max_hosts {
            return Vec::new();
        }
        let hourly = hourly_usd(rented);
        DEVICE_PLATFORMS
            .iter()
            .copied()
            .filter(|&platform| self.offer(platform).is_some_and(|offer| hourly + offer.hourly_usd.unwrap_or(0.0) <= pool.max_hourly_usd + EPSILON))
            .collect()
    }

    fn pool_hosts(&self) -> Vec<PoolHost> {
        let mut out = Vec::new();
        for host in self.deps.hosts.list() {
            let id = host.id();
            let destroying = self.destroying.borrow().contains(id);
            if destroying || self.deps.placeable.as_ref().is_some_and(|placeable| !placeable(&*host)) {
                continue;
            }
            let kind = host.kind();
            let capacity = host.capacity();
            let leases = (self.deps.leases_on)(id);
            let (rental, drained) = {
                let state = self.deps.store.state();
                (state.rentals.iter().find(|entry| entry.host_id == id).cloned(), state.draining_host_ids.iter().any(|entry| entry == id))
            };
            let box_info = host.box_info();
            let status = host.state().status;
            let pending_for = self.pending.borrow().values().find(|entry| entry.host_id.borrow().as_deref() == Some(id)).cloned();
            let rented_as = rental
                .as_ref()
                .map(|rental| (&rental.provider, &rental.size))
                .or_else(|| pending_for.as_ref().map(|pending| (&pending.offer.provider, &pending.offer.size)));
            out.push(PoolHost {
                id: id.to_owned(),
                kind,
                platforms: host.platforms().to_vec(),
                // A host the factory added while renting is still starting until the rental resolves.
                status: if pending_for.is_some() && status == DeviceHostStatus::Ready { DeviceHostStatus::Starting } else { status },
                used: capacity.used.max(leases) + self.reserved_on(id),
                total: capacity.total,
                draining: drained || host.pool().is_some_and(|pool| pool.draining),
                hourly_usd: if kind == DeviceHostKind::Box {
                    box_info.as_ref().and_then(|info| info.hourly_usd).or_else(|| rental.as_ref().and_then(|rental| rental.hourly_usd))
                } else {
                    Some(0.0)
                },
                started_at: parse_ms(box_info.as_ref().map(|info| info.started_at.as_str()))
                    .or_else(|| parse_ms(rental.as_ref().map(|rental| rental.rented_at.as_str())))
                    .or_else(|| pending_for.as_ref().map(|pending| pending.started_at)),
                idle_since: self.idle_since.borrow().get(id).copied(),
                destroyable: kind == DeviceHostKind::Box && host.can_destroy(),
                provider: rented_as.map(|(provider, _)| provider.clone()).or_else(|| box_info.as_ref().map(|info| info.provider.clone())),
                size: rented_as.map(|(_, size)| size.clone()),
                pending: false,
                research: host.research().is_some(),
            });
        }
        for rental in self.pending.borrow().values() {
            if rental.host_id.borrow().as_ref().is_some_and(|id| !id.is_empty()) {
                continue;
            }
            out.push(PoolHost {
                id: rental.id.clone(),
                kind: DeviceHostKind::Box,
                platforms: vec![rental.platform],
                status: DeviceHostStatus::Starting,
                used: 0,
                total: 0,
                draining: false,
                hourly_usd: rental.offer.hourly_usd,
                started_at: Some(rental.started_at),
                idle_since: None,
                destroyable: false,
                provider: Some(rental.offer.provider.clone()),
                size: Some(rental.offer.size.clone()),
                pending: true,
                research: false,
            });
        }
        out
    }

    /// Idle clocks, new hosts standing in for rentals, drains of hosts that went.
    fn track(&self, now: i64) {
        let mut present: IndexSet<String> = IndexSet::new();
        for host in self.deps.hosts.list() {
            let id = host.id().to_owned();
            present.insert(id.clone());
            if (self.deps.leases_on)(&id) + self.reserved_on(&id) > 0 {
                self.idle_since.borrow_mut().shift_remove(&id);
            } else {
                self.idle_since.borrow_mut().entry(id.clone()).or_insert(now);
            }
            let new = self.seen.borrow_mut().insert(id.clone());
            if new && host.kind() == DeviceHostKind::Box {
                // A box host that appears while a rental of its platform is in flight is that rental's.
                let platforms = host.platforms();
                let pending = self.pending.borrow();
                if let Some(rental) = pending.values().find(|entry| entry.host_id.borrow().is_none() && platforms.contains(&entry.platform)) {
                    *rental.host_id.borrow_mut() = Some(id);
                }
            }
        }
        let went: Vec<String> = self.seen.borrow().iter().filter(|id| !present.contains(*id)).cloned().collect();
        let mut changed = false;
        for id in went {
            self.seen.borrow_mut().shift_remove(&id);
            self.idle_since.borrow_mut().shift_remove(&id);
            self.destroying.borrow_mut().shift_remove(&id);
            self.teardown_failed_at.borrow_mut().shift_remove(&id);
            {
                let mut state = self.deps.store.state_mut();
                let before = (state.draining_host_ids.len(), state.rentals.len());
                state.draining_host_ids.retain(|entry| *entry != id);
                state.rentals.retain(|rental| rental.host_id != id);
                changed |= before != (state.draining_host_ids.len(), state.rentals.len());
            }
            for rental in self.pending.borrow().values() {
                rental.host_id.borrow_mut().take_if(|host_id| *host_id == id);
            }
        }
        if changed {
            self.deps.store.persist().detach();
        }
    }

    /// A ready host the pool rented reports its capacity once: recorded for its provider + size.
    fn learn(&self, now: i64) {
        let rentals = self.deps.store.state().rentals.clone();
        let mut changed = false;
        for (index, rental) in rentals.into_iter().enumerate() {
            let Some(platform) = DevicePlatform::from_name(&rental.platform).filter(|_| !rental.measured) else { continue };
            let Some(host) = self.deps.hosts.get(&rental.host_id).filter(|host| host.state().status == DeviceHostStatus::Ready) else { continue };
            let total = host.capacity().total;
            if total <= 0 {
                continue;
            }
            let capacity = host_cap(platform, total);
            let measured_at = rt::date::iso(now);
            let mut state = self.deps.store.state_mut();
            let same = |entry: &&mut DeviceLearnedCapacity| entry.platform == rental.platform && entry.provider == rental.provider && entry.size == rental.size;
            if let Some(existing) = state.learned_capacity.iter_mut().find(same) {
                existing.capacity = capacity;
                existing.measured_at = measured_at;
                existing.samples += 1;
            } else {
                state.learned_capacity.push(DeviceLearnedCapacity {
                    platform: rental.platform,
                    provider: rental.provider,
                    size: rental.size,
                    capacity,
                    measured_at,
                    samples: 1,
                    extra: Map::new(),
                });
            }
            if let Some(rental) = state.rentals.get_mut(index) {
                rental.measured = true;
            }
            changed = true;
        }
        if changed {
            self.deps.store.persist().detach();
        }
    }

    fn act(self: &Rc<Self>, decision: &PoolDecision, now: i64) {
        for placement in &decision.placements {
            let (Some(waiter), Some(host)) = (self.waiter(&placement.request_id), self.deps.hosts.get(&placement.host_id)) else { continue };
            let host_id = host.id().to_owned();
            *self.reserved.borrow_mut().entry(host_id.clone()).or_insert(0) += 1;
            self.idle_since.borrow_mut().shift_remove(&host_id);
            self.finish(&waiter);
            let (this, held) = (self.clone(), Cell::new(true));
            waiter.settle.resolve(Ok(PoolAcquired::new(host, true, move || {
                if !held.replace(false) {
                    return;
                }
                let left = this.reserved.borrow().get(&host_id).copied().unwrap_or(1) - 1;
                if left > 0 {
                    this.reserved.borrow_mut().insert(host_id.clone(), left);
                } else {
                    this.reserved.borrow_mut().shift_remove(&host_id);
                }
                this.kick();
            })));
        }
        for failure in &decision.failures {
            if let Some(waiter) = self.waiter(&failure.request_id) {
                self.refuse(&waiter, PoolRefusal::new(failure.code, waiter.request.platform));
            }
        }
        for queued in &decision.queue {
            let Some(waiter) = self.waiter(&queued.request_id) else { continue };
            let before = waiter.queued.replace(Some(queued.clone()));
            let same = before.is_some_and(|before| before.reason == queued.reason && before.host_id == queued.host_id && before.eta_seconds == queued.eta_seconds);
            if let Some(on_queued) = waiter.hooks.on_queued.as_ref().filter(|_| !same) {
                on_queued(queued);
            }
        }
        for up in &decision.scale_up {
            // Right after a failed rental, nothing is rented ahead of demand.
            let failed = self.rental_failed_at.borrow().get(&up.platform).copied();
            if up.reason != PoolScaleUpReason::Demand && failed.is_some_and(|failed| now - failed < RENTAL_BACKOFF_MS) {
                continue;
            }
            let per = decision.per_host_capacity.get(up.platform).max(1) as usize;
            for index in 0..up.count as usize {
                let ids = if up.approved_by == PoolApproval::Request {
                    up.request_ids.clone()
                } else {
                    up.request_ids.iter().skip(index * per).take(per).cloned().collect()
                };
                self.rent(up.platform, ids, now);
            }
        }
        for down in &decision.scale_down {
            self.teardown(&down.host_id, down.reason, now);
        }
    }

    fn rent(self: &Rc<Self>, platform: DevicePlatform, request_ids: Vec<String>, now: i64) {
        // Factories rent one host at a time: the next waits for this one (the decision asks again).
        if self.pending.borrow().values().any(|entry| entry.platform == platform) {
            return;
        }
        let (Some(factory), Some(offer)) = (self.provisioner(platform), self.offer(platform)) else { return };
        let label = DEVICE_PLATFORM_LABELS.get(platform);
        let rental =
            Rc::new(PendingRental { id: format!("pending:{}", self.new_id()), platform, started_at: now, offer: offer.clone(), host_id: RefCell::default() });
        self.pending.borrow_mut().insert(rental.id.clone(), rental.clone());
        self.deps.logger.info(&format!("[devices] renting a {label} pool host ({} {})", offer.provider, offer.size));
        // The rental's progress reaches the requests it is for (their booting steps).
        let (this, ids) = (self.clone(), request_ids.clone());
        let on_progress: ProgressFn = Rc::new(move |progress| {
            for id in &ids {
                if let Some(on_progress) = this.waiter(id).and_then(|waiter| waiter.hooks.on_progress.clone()) {
                    on_progress(progress.clone());
                }
            }
        });
        let request = DeviceHostProvisionRequest { platform, approved: true, on_progress: Some(on_progress) };
        let this = self.clone();
        rt::spawn(async move {
            let provisioned = factory.provision(request, &this.abort.signal()).await;
            // As a promise's `then`: never within the tick that rents, whatever the factory answers at once.
            rt::promise::tick().await;
            match provisioned {
                Ok(host) => {
                    let host_id = host.id().to_owned();
                    {
                        let mut state = this.deps.store.state_mut();
                        // A factory renting one at a time may answer an earlier rental's host: recorded once.
                        if !state.rentals.iter().any(|entry| entry.host_id == host_id) {
                            state.rentals.push(DevicePoolRental {
                                host_id: host_id.clone(),
                                platform: platform.as_str().to_owned(),
                                provider: offer.provider,
                                size: offer.size,
                                hourly_usd: offer.hourly_usd,
                                rented_at: rt::date::iso(rental.started_at),
                                measured: false,
                                extra: Map::new(),
                            });
                        }
                    }
                    this.seen.borrow_mut().insert(host_id);
                    this.deps.store.persist().detach();
                }
                Err(error) if !this.stopped.get() => {
                    this.rental_failed_at.borrow_mut().insert(platform, (this.deps.now)());
                    let detail = error.message();
                    this.deps.logger.warn(&format!("[devices] renting a {label} pool host failed {detail}"));
                    for waiter in request_ids.iter().filter_map(|id| this.waiter(id)) {
                        this.refuse(&waiter, PoolRefusal { code: PoolRefusalCode::RentalFailed, platform, detail: Some(detail.to_owned()) });
                    }
                }
                Err(_) => {}
            }
            this.pending.borrow_mut().shift_remove(&rental.id);
            this.kick();
        })
        .detach();
    }

    fn teardown(self: &Rc<Self>, host_id: &str, reason: PoolScaleDownReason, now: i64) {
        if self.teardown_failed_at.borrow().get(host_id).is_some_and(|failed| now - failed < TEARDOWN_BACKOFF_MS) {
            return;
        }
        let Some(host) = self.deps.hosts.get(host_id).filter(|host| host.can_destroy()) else { return };
        if !self.destroying.borrow_mut().insert(host_id.to_owned()) {
            return;
        }
        self.deps.logger.info(&format!("[devices] destroying {}: {reason}", host.label()));
        let (this, host_id) = (self.clone(), host_id.to_owned());
        rt::spawn(async move {
            let destroyed = host.destroy().await;
            rt::promise::tick().await;
            if let Err(error) = destroyed {
                this.destroying.borrow_mut().shift_remove(&host_id);
                this.teardown_failed_at.borrow_mut().insert(host_id, (this.deps.now)());
                this.deps.logger.warn(&format!("[devices] destroying {} failed {}", host.label(), error.message()));
            }
            this.kick();
        })
        .detach();
    }

    fn schedule_deadline(self: &Rc<Self>, decision: &PoolDecision, now: i64) {
        if let Some(timer) = self.deadline_timer.take() {
            timer.clear();
        }
        // Always armed (even with `timers: false`): a queued request must not outlive its deadline.
        let Some(next) = decision.queue.iter().map(|entry| entry.deadline_at).min() else { return };
        let this = self.clone();
        *self.deadline_timer.borrow_mut() = Some(set_timeout((next - now + 10).max(10), move || this.tick()).unref());
    }

    /// Take a waiter off the queue.
    fn finish(&self, waiter: &Waiter) {
        let removed = self.waiters.borrow_mut().shift_remove(&waiter.request.id);
        drop(removed);
        if let Some(listener) = waiter.on_abort.take() {
            waiter.signal.off(listener);
        }
    }

    /// Take a waiter off the queue and reject it.
    fn refuse(&self, waiter: &Waiter, refusal: PoolRefusal) {
        self.finish(waiter);
        waiter.settle.reject(refusal.into());
    }

    // The summary

    fn caps(&self) -> DeviceRentalCaps {
        let pool = (self.deps.settings)().pool;
        let hosts = self.pool_hosts();
        let rented: Vec<&PoolHost> = hosts.iter().filter(|host| host.kind == DeviceHostKind::Box).collect();
        let spent = self.spent();
        DeviceRentalCaps {
            hosts: rented.len() as i64,
            max_hosts: pool.max_hosts,
            hourly_usd: round(hourly_usd(rented)),
            max_hourly_usd: pool.max_hourly_usd,
            month_spent_usd: round(spent.month_usd + spent.committed_usd.unwrap_or(0.0)),
            monthly_cap_usd: pool.monthly_cap_usd,
        }
    }

    /// The hosts' slots, reserved ones not counted as used; on `platform` when given.
    fn capacity_of<'a>(&self, hosts: impl IntoIterator<Item = &'a PoolHost>, platform: Option<DevicePlatform>) -> DeviceCapacity {
        let mut sum = DeviceCapacity::default();
        for host in hosts {
            let used = (host.used - self.reserved_on(&host.id)).max(0);
            sum.used += used;
            sum.total += if host.draining {
                used
            } else if let Some(platform) = platform {
                host_cap(platform, host.total)
            } else if host.platforms.contains(&DevicePlatform::Android) {
                host_cap(DevicePlatform::Android, host.total)
            } else {
                host.total
            };
        }
        sum
    }

    pub fn summary(&self) -> DevicePoolSummary {
        let now = (self.deps.now)();
        let pool = (self.deps.settings)().pool;
        let hosts = self.pool_hosts();
        let rented: Vec<&PoolHost> = hosts.iter().filter(|host| host.kind == DeviceHostKind::Box).collect();
        let is_ready = |host: &&PoolHost| host.status == DeviceHostStatus::Ready && !host.pending;
        let capacity = self.capacity_of(rented.iter().copied().filter(is_ready), None);
        let mut waiters: Vec<Rc<Waiter>> = self.waiters.borrow().values().cloned().collect();
        waiters.sort_by_key(|waiter| waiter.request.requested_at);
        let waiting: Vec<DevicePoolWaiter> = waiters
            .iter()
            .map(|waiter| {
                let request = &waiter.request;
                let queued = waiter.queued.borrow().clone();
                let deadline_at = queued.as_ref().map_or(request.requested_at + pool.capacity_wait_seconds * 1000, |queued| queued.deadline_at);
                DevicePoolWaiter {
                    id: request.id.clone(),
                    thread_id: request.thread_id.clone(),
                    platform: request.platform,
                    profile: request.profile.clone(),
                    requested_at: rt::date::iso(request.requested_at),
                    deadline_at: rt::date::iso(deadline_at),
                    reason: queued.as_ref().map_or(DevicePoolWaitReason::Capacity, |queued| queued.reason),
                    host_id: queued.as_ref().and_then(|queued| queued.host_id.clone()),
                    eta_seconds: queued.and_then(|queued| queued.eta_seconds),
                }
            })
            .collect();
        let per_host_capacity = self.last_decision.borrow().as_ref().map(|decision| decision.per_host_capacity).unwrap_or_default();
        let platforms = DEVICE_PLATFORMS
            .iter()
            .map(|&platform| {
                let mine: Vec<&PoolHost> = rented.iter().copied().filter(|host| host.platforms.contains(&platform)).collect();
                let local = hosts.iter().find(|host| host.kind == DeviceHostKind::Local && host.platforms.contains(&platform));
                let is_starting = |host: &&&PoolHost| host.pending || matches!(host.status, DeviceHostStatus::Starting | DeviceHostStatus::Installing);
                DevicePoolPlatformSummary {
                    platform,
                    hosts: mine.len() as i64,
                    starting: mine.iter().filter(is_starting).count() as i64,
                    capacity: self.capacity_of(mine.iter().copied().filter(is_ready), Some(platform)),
                    local: local.map(|local| DeviceCapacity {
                        used: (local.used - self.reserved_on(&local.id)).max(0),
                        total: host_cap(platform, local.total),
                        basis: None,
                    }),
                    queue: waiting.iter().filter(|entry| entry.platform == platform).count() as i64,
                    min_warm_hosts: match platform {
                        DevicePlatform::Ios => pool.min_warm_hosts.ios,
                        DevicePlatform::Android => pool.min_warm_hosts.android,
                    },
                    per_host_capacity: per_host_capacity.get(platform),
                }
            })
            .collect();
        let (draining_host_ids, learned_capacity, cache_warmed_at) = {
            let state = self.deps.store.state();
            let learned = state.learned_capacity.iter().filter_map(|entry| {
                Some(DevicePoolLearnedCapacity {
                    platform: DevicePlatform::from_name(&entry.platform)?,
                    provider: entry.provider.clone(),
                    size: entry.size.clone(),
                    capacity: entry.capacity,
                    measured_at: entry.measured_at.clone(),
                })
            });
            let warmed = DEVICE_PLATFORMS
                .iter()
                .map(|&platform| (platform, state.cache.get(device_cache_os(platform).as_str()).and_then(warmed_at).map(str::to_owned)));
            (state.draining_host_ids.clone(), learned.collect(), warmed.collect())
        };
        let spent = self.spent();
        let today = rt::date::iso(now);
        DevicePoolSummary {
            hosts: rented.len() as i64,
            hourly_usd: round(hourly_usd(rented.iter().copied())),
            queue: waiting.len() as i64,
            utilization: Some(if capacity.total > 0 { (capacity.used as f64 / capacity.total as f64).min(1.0) } else { 0.0 }),
            capacity,
            host_ids: Some(rented.iter().filter(|host| !host.pending).map(|host| host.id.clone()).collect()),
            draining_host_ids: Some(draining_host_ids),
            platforms: Some(platforms),
            spend: Some(DevicePoolSpend {
                day: today.chars().take(10).collect(),
                today_usd: round(spent.today_usd),
                month: today.chars().take(7).collect(),
                month_usd: round(spent.month_usd),
                committed_usd: Some(round(spent.committed_usd.unwrap_or(0.0))),
                monthly_cap_usd: pool.monthly_cap_usd,
                max_hourly_usd: pool.max_hourly_usd,
            }),
            waiting: Some(waiting),
            learned_capacity: Some(learned_capacity),
            cache_jobs: Some(self.cache_jobs()),
            cache_warmed_at: Some(cache_warmed_at),
            rentable: Some(self.rentable_platforms()),
            updated_at: Some(today),
        }
    }

    /// Publish the summary when it changed (its clock aside).
    pub fn publish(&self) {
        if !self.started.get() || self.stopped.get() {
            return;
        }
        let mut summary = self.summary();
        let updated_at = summary.updated_at.take();
        let key = rt::json::stringify(&summary);
        if key == *self.last_published.borrow() {
            return;
        }
        *self.last_published.borrow_mut() = key;
        summary.updated_at = updated_at;
        (self.deps.publish)(summary);
    }

    fn new_id(&self) -> String {
        self.deps.id.as_ref().map_or_else(rt::crypto::random_uuid, |id| id())
    }
}

#[cfg(test)]
#[path = "pool_actor_test.rs"]
mod pool_actor_test;
