//! Port of apps/daemon/src/devices/pool-actor.ts: the device pool actor (phase 2 spec goals 3, 5, 6, 10; §4), which runs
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
use super::host::{DeviceHost, DeviceHostFactory, DeviceHostRegistry, DeviceRentalQuote, ProgressFn};
use super::pool::{PoolDecision, PoolFailureCode, PoolQueued, PoolRentalOffer, PoolRequest};
use super::store::DevicePoolStore;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{DeviceHostPoolInfo, DevicePlatform, DevicePoolSummary, DeviceSetupJob, DevicesSettings};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::time::Timer;
use rt::{Deferred, ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The periodic tick (spend, idle teardown, warm minimum, cache refresh).
const POOL_TICK_MS: i64 = 30_000;
/// After a failed rental, no rental ahead of demand for this long.
const RENTAL_BACKOFF_MS: i64 = 5 * 60_000;
/// Caches older than this are refreshed while the pool rents without asking (evicted after 7 days unused).
const CACHE_REFRESH_MS: i64 = 6 * 24 * 60 * 60_000;
/// A cache miss warms at most once in this long.
const CACHE_MISS_WARM_MS: i64 = 24 * 60 * 60_000;
/// A failed automatic warm is retried after this long.
const CACHE_RETRY_MS: i64 = 60 * 60_000;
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
    /// Overrides the 20 s between cache polls (tests).
    pub cache_poll_ms: Option<i64>,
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

/// The device pool.
pub struct DevicePool {
    deps: DevicePoolDeps,
    waiters: RefCell<IndexMap<String, Rc<Waiter>>>,
    reserved: RefCell<IndexMap<String, i64>>,
    pending: RefCell<IndexMap<String, Rc<PendingRental>>>,
    /// Hosts whose `destroy` is in flight.
    destroying: RefCell<IndexSet<String>>,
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
        todo!()
    }

    /// Stop: queued requests fail, rentals in flight are aborted, timers end; the record is flushed.
    pub async fn stop(self: &Rc<Self>) {
        todo!()
    }

    /// Something changed (a host, a lease, the settings): tick once soon.
    pub fn kick(self: &Rc<Self>) {
        todo!()
    }

    // Requests

    /// Queue a lease request, now: resolves once a host has a slot for it (reserved until `done()`), or rejects with a
    /// [`PoolRefusal`].
    pub fn acquire(self: &Rc<Self>, input: PoolAcquireRequest, signal: &AbortSignal, hooks: PoolWaitHooks) -> Promise<rt::Result<PoolAcquired>> {
        todo!()
    }

    /// What opening a device on `platform` would rent now, for the spend card: the quote (its `needs_approval` is the pool's view,
    /// `caps` filled) when this request would need a new host; `None` when an existing or starting host takes it, or nothing can
    /// be rented.
    pub fn plan_rental(&self, platform: DevicePlatform, thread_id: &str, profile: &str) -> Option<DeviceRentalQuote> {
        todo!()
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
        todo!()
    }

    pub fn undrain(self: &Rc<Self>, host_id: &str) {
        todo!()
    }

    /// A host's place in the fleet (`DeviceHostSummary.pool`): `None` for this host while it is not drained.
    pub fn pool_info(&self, host: &dyn DeviceHost) -> Option<DeviceHostPoolInfo> {
        todo!()
    }

    // Cache warming

    /// "Warm caches" for a platform: dispatch its cache run, or report the one already running. A `DeviceError` when the box
    /// service is unavailable.
    pub async fn warm_caches(self: &Rc<Self>, platform: DevicePlatform) -> rt::Result<WarmCachesResult> {
        todo!()
    }

    /// Copies of the tracked cache runs' jobs.
    pub fn cache_jobs(&self) -> Vec<DeviceSetupJob> {
        self.cache_runs.borrow().values().map(|run| run.job.borrow().clone()).collect()
    }

    /// Read the platform's cache run's state once (the timer does it; tests too).
    pub async fn poll_cache_run(self: &Rc<Self>, warmer: Rc<dyn DeviceCacheWarmer>, platform: DevicePlatform) {
        todo!()
    }

    // The tick

    /// Decide and act once (synchronous; rentals and teardowns run on in the background).
    pub fn tick(self: &Rc<Self>) {
        todo!()
    }

    /// The platforms a new host can be rented for now: placement may rent, a factory quotes one, and the pool's caps
    /// (`decide_pool`) allow it.
    pub fn rentable_platforms(&self) -> Vec<DevicePlatform> {
        todo!()
    }

    // The summary

    pub fn summary(&self) -> DevicePoolSummary {
        todo!()
    }

    /// Publish the summary when it changed (its clock aside).
    pub fn publish(&self) {
        todo!()
    }
}
