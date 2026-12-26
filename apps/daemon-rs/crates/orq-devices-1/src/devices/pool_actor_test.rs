//! The pool actor over a minimal host and factory. `pool-actor.test.ts` drives it through the device service: its port is with the
//! service (orq-devices-3).
use super::super::host::{
    DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHostFactoryContext, DeviceHostFactoryStopOptions, DeviceHostState, DeviceHostTool,
    DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile,
};
use super::super::store::DevicePoolStoreOptions;
use super::*;
use orq_api_5::api_pkg::{DeviceHostReadiness, DeviceSummary};
use orq_config_3::config_pkg::{DEFAULT_DEVICES_SETTINGS, StoredDeviceLease};
use rt::events::{Emitter, Subscription};
use rt::promise::after_microtasks;
use rt::stream::Readable;

/// 2026-10-27T12:00:00.000Z
const T0: i64 = 1_793_102_400_000;
const MIN: i64 = 60_000;
const ANDROID: DevicePlatform = DevicePlatform::Android;

struct Host {
    id: String,
    kind: DeviceHostKind,
    total: i64,
    hosts: Rc<DeviceHostRegistry>,
    changes: Emitter<()>,
}
#[async_trait(?Send)]
impl DeviceHost for Host {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        self.kind
    }
    fn label(&self) -> &str {
        "Linux host"
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[ANDROID]
    }
    fn state(&self) -> DeviceHostState {
        DeviceHostState { status: DeviceHostStatus::Ready, detail: None }
    }
    fn readiness(&self) -> DeviceHostReadiness {
        DeviceHostReadiness::default()
    }
    async fn refresh_readiness(&self, _signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        DeviceCapacity { total: self.total, ..Default::default() }
    }
    async fn ensure_ready(&self, _signal: &AbortSignal, _on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        Ok(())
    }
    fn hub_origin(&self) -> Option<String> {
        None
    }
    fn agent_device_config_path(&self) -> Option<String> {
        None
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        Ok(Vec::new())
    }
    async fn boot(&self, _request: DeviceBootRequest, _signal: &AbortSignal, _on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        Err(rt::Error::new("not scripted"))
    }
    async fn shutdown(&self, _device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        Ok(())
    }
    async fn release(&self, _lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        Ok(())
    }
    async fn run(&self, _command: DeviceHostTool, _args: &[String], _options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        Err(rt::Error::new("not scripted"))
    }
    async fn upload_file(&self, _stream: Readable, _name: &str, _signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        Err(rt::Error::new("not scripted"))
    }
    fn can_destroy(&self) -> bool {
        self.kind == DeviceHostKind::Box
    }
    async fn destroy(&self) -> rt::Result<()> {
        self.hosts.remove(&self.id);
        Ok(())
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changes.on(move |()| listener())
    }
    async fn dispose(&self) -> rt::Result<()> {
        Ok(())
    }
}

/// Rents `box:b1`, `box:b2`, … at once, or fails with `refuse`.
struct Factory {
    hosts: Rc<DeviceHostRegistry>,
    rented: Cell<i64>,
    refuse: RefCell<Option<String>>,
}
#[async_trait(?Send)]
impl DeviceHostFactory for Factory {
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Box
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[ANDROID]
    }
    async fn start(&self, _ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()> {
        Ok(())
    }
    fn can_provision(&self) -> bool {
        true
    }
    async fn provision(&self, _request: DeviceHostProvisionRequest, _signal: &AbortSignal) -> rt::Result<Rc<dyn DeviceHost>> {
        if let Some(why) = self.refuse.borrow().clone() {
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, why).into());
        }
        self.rented.set(self.rented.get() + 1);
        let host = host(&self.hosts, &format!("box:b{}", self.rented.get()), 8);
        self.hosts.add(host.clone());
        Ok(host)
    }
    fn provision_quote(&self, platform: DevicePlatform) -> Option<DeviceRentalQuote> {
        Some(DeviceRentalQuote {
            platform,
            provider: "blacksmith".into(),
            provider_label: "Blacksmith".into(),
            size: "16vcpu".into(),
            size_label: "16 vCPU Linux".into(),
            hourly_usd: Some(1.92),
            lifetime_minutes: 240,
            needs_approval: true,
            caps: None,
        })
    }
    async fn stop(&self, _options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        Ok(())
    }
}

fn host(hosts: &Rc<DeviceHostRegistry>, id: &str, total: i64) -> Rc<dyn DeviceHost> {
    let kind = if id == "local" { DeviceHostKind::Local } else { DeviceHostKind::Box };
    Rc::new(Host { id: id.into(), kind, total, hosts: hosts.clone(), changes: Emitter::new() })
}

struct Bench {
    pool: Rc<DevicePool>,
    factory: Rc<Factory>,
    store: Rc<DevicePoolStore>,
    hosts: Rc<DeviceHostRegistry>,
    now: Rc<Cell<i64>>,
    settings: Rc<RefCell<DevicesSettings>>,
    published: Rc<RefCell<Vec<DevicePoolSummary>>>,
}
/// A started pool over a one-slot local host and a factory.
async fn bench(patch: impl FnOnce(&mut DevicesSettings)) -> Bench {
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    settings.android.enabled = true;
    settings.pool.max_hosts = 4;
    settings.pool.max_hourly_usd = 20.0;
    settings.pool.monthly_cap_usd = 100.0;
    patch(&mut settings);
    let hosts = DeviceHostRegistry::new();
    hosts.add(host(&hosts, "local", 1));
    let factory = Rc::new(Factory { hosts: hosts.clone(), rented: Cell::new(0), refuse: RefCell::default() });
    let store = DevicePoolStore::new(DevicePoolStoreOptions::default());
    let (now, settings, published) = (Rc::new(Cell::new(T0)), Rc::new(RefCell::new(settings)), Rc::new(RefCell::new(Vec::new())));
    let (clock, current, events) = (now.clone(), settings.clone(), published.clone());
    let pool = DevicePool::new(DevicePoolDeps {
        store: store.clone(),
        hosts: hosts.clone(),
        factories: vec![factory.clone()],
        settings: Rc::new(move || current.borrow().clone()),
        leases_on: Rc::new(|_| 0),
        publish: Rc::new(move |summary| events.borrow_mut().push(summary)),
        spend: None,
        cache_warmer: None,
        now: Rc::new(move || clock.get()),
        id: None,
        logger: rt::console::silent(),
        timers: Some(false),
        cache_poll_ms: None,
        placeable: None,
    });
    let weak = Rc::downgrade(&pool);
    hosts.on_change(move |_| {
        if let Some(pool) = weak.upgrade() {
            pool.kick();
        }
    });
    pool.start().await;
    Bench { pool, factory, store, hosts, now, settings, published }
}
impl Bench {
    fn acquire(&self, thread: &str, rental_approved: bool) -> Promise<rt::Result<PoolAcquired>> {
        let request = PoolAcquireRequest { thread_id: thread.into(), platform: ANDROID, profile: "pixel-9".into(), rental_approved };
        self.pool.acquire(request, &AbortSignal::never(), PoolWaitHooks::default())
    }
}
fn refusal(answer: Option<rt::Result<PoolAcquired>>) -> PoolRefusal {
    match answer {
        Some(Err(error)) => error.downcast_ref::<PoolRefusal>().unwrap().clone(),
        Some(Ok(acquired)) => panic!("placed on {}", acquired.host.id()),
        None => panic!("still queued"),
    }
}

#[rt::test]
async fn a_full_host_queues_the_next_request_until_its_slot_is_freed_or_its_deadline_passes() {
    let t = bench(|s| s.pool.placement = DevicePlacementMode::LocalOnly).await;
    let first = t.acquire("t1", false).await.unwrap();
    assert_eq!((first.host.id(), t.pool.reserved_on("local")), ("local", 1));
    // A reserved slot is no use yet, and it alone makes the host worth waiting for.
    let second = t.acquire("t2", false);
    let summary = t.published.borrow().last().cloned().unwrap();
    let waiting = summary.waiting.unwrap_or_default();
    assert_eq!(waiting.iter().map(|entry| (entry.thread_id.as_str(), entry.reason)).collect::<Vec<_>>(), [("t2", DevicePoolWaitReason::Capacity)]);
    first.done();
    first.done();
    let second = second.await.unwrap();
    assert_eq!((second.host.id(), t.pool.reserved_on("local")), ("local", 1));

    let late = t.acquire("t3", false);
    let abort = AbortController::new();
    let request = PoolAcquireRequest { thread_id: "t4".into(), platform: ANDROID, profile: "pixel-9".into(), rental_approved: false };
    let aborted = t.pool.acquire(request, &abort.signal(), PoolWaitHooks::default());
    abort.abort();
    assert_eq!(refusal(aborted.peek()).code, PoolRefusalCode::Cancelled);
    t.now.set(T0 + t.settings.borrow().pool.capacity_wait_seconds * 1000);
    t.pool.tick();
    assert_eq!(refusal(late.peek()).code, PoolRefusalCode::DeviceCapacity);
    let stopped = t.acquire("t5", false);
    t.settings.borrow_mut().pool.capacity_wait_seconds = 0;
    assert_eq!(stopped.peek().map(|answer| answer.is_ok()), None);
    t.pool.stop().await;
    assert_eq!(refusal(stopped.peek()).code, PoolRefusalCode::Stopped);
    assert_eq!(refusal(t.acquire("t6", false).peek()).code, PoolRefusalCode::Stopped);
}

#[rt::test]
async fn a_rental_is_one_at_a_time_recorded_learned_and_torn_down_when_idle() {
    let t = bench(|s| {
        s.pool.placement = DevicePlacementMode::PoolOnly;
        s.pool.idle_teardown_minutes = 5;
    })
    .await;
    assert_eq!(refusal(t.acquire("t1", false).peek()).code, PoolRefusalCode::Approval);
    let plan = t.pool.plan_rental(ANDROID, "t1", "pixel-9").unwrap();
    assert!(plan.needs_approval);
    assert_eq!(plan.caps.unwrap().max_hosts, 4);
    // Two approved cards, one factory call: the second takes the rented host's next slot.
    let (first, second) = (t.acquire("t1", true), t.acquire("t2", true));
    let summary = t.pool.summary();
    let starting = summary.platforms.unwrap_or_default().iter().map(|entry| entry.starting).sum::<i64>();
    assert_eq!((summary.hosts, summary.queue, starting), (1, 2, 1), "the host the factory added stands in for the rental, starting until it resolves");
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    assert_eq!((first.host.id(), second.host.id(), t.factory.rented.get()), ("box:b1", "box:b1", 1));
    {
        let state = t.store.state();
        assert_eq!(state.rentals.iter().map(|rental| (rental.host_id.as_str(), rental.measured)).collect::<Vec<_>>(), [("box:b1", true)]);
        assert_eq!(state.learned_capacity.iter().map(|entry| (entry.size.as_str(), entry.capacity, entry.samples)).collect::<Vec<_>>(), [("16vcpu", 8, 1)]);
    }
    assert!(t.pool.plan_rental(ANDROID, "t3", "pixel-9").is_none(), "the new host has room");
    first.done();
    second.done();
    after_microtasks(3).await;
    t.now.set(T0 + 4 * MIN);
    t.pool.tick();
    assert!(t.hosts.get("box:b1").is_some());
    t.now.set(T0 + 5 * MIN);
    t.pool.tick();
    after_microtasks(5).await;
    assert!(t.hosts.get("box:b1").is_none());
    assert!(t.store.state().rentals.is_empty(), "forgotten with its host");
}

#[rt::test]
async fn a_failed_rental_fails_its_requests_and_a_drained_empty_host_goes() {
    let t = bench(|s| {
        s.pool.placement = DevicePlacementMode::PoolOnly;
        s.pool.rent_without_asking = true;
    })
    .await;
    *t.factory.refuse.borrow_mut() = Some("the provider is out of runners".into());
    let failed = refusal(Some(t.acquire("t1", false).await));
    assert_eq!((failed.code, failed.detail.as_deref()), (PoolRefusalCode::RentalFailed, Some("the provider is out of runners")));
    t.factory.refuse.borrow_mut().take();
    t.hosts.add(host(&t.hosts, "box:x", 8));
    t.pool.drain("box:x");
    assert!(t.pool.is_draining("box:x"));
    after_microtasks(5).await;
    assert!(t.hosts.get("box:x").is_none());
    assert!(!t.pool.is_draining("box:x"));
}

struct Warmer {
    log: RefCell<Vec<String>>,
    status: RefCell<DeviceCacheRunStatus>,
}
#[async_trait(?Send)]
impl DeviceCacheWarmer for Warmer {
    async fn dispatch(&self, os: DeviceCacheOs) -> rt::Result<DeviceCacheDispatched> {
        self.log.borrow_mut().push(format!("dispatch {os}"));
        Ok(DeviceCacheDispatched { run_id: "run-8".into(), html_url: None })
    }
    async fn status(&self, run_id: &str) -> rt::Result<DeviceCacheRunStatus> {
        self.log.borrow_mut().push(format!("status {run_id}"));
        Ok(self.status.borrow().clone())
    }
}

#[rt::test]
async fn cache_runs_in_flight_at_a_restart_are_resumed_polled_to_their_end_and_can_run_again() {
    let dir = rt::testing::temp_dir("orq-pool-resume-");
    let run = |ago: i64, id: &str| serde_json::json!({ "lastWarmAt": rt::date::iso(T0 - ago), "lastRunId": id });
    let cache = serde_json::json!({ "linux": run(10 * MIN, "run-7"), "macos": run(4 * 60 * MIN, "run-9") });
    let file = dir.write("device-pool.json", serde_json::json!({ "version": 1, "cache": cache }).to_string());
    let running = DeviceCacheRunStatus { state: DeviceCacheRunState::Running, conclusion: None, html_url: Some("https://github.test/runs/7".into()) };
    let warmer = Rc::new(Warmer { log: RefCell::default(), status: RefCell::new(running) });
    let given: Rc<dyn DeviceCacheWarmer> = warmer.clone();
    let pool = DevicePool::new(DevicePoolDeps {
        store: DevicePoolStore::new(DevicePoolStoreOptions { file: Some(file.clone()), logger: Some(rt::console::silent()) }),
        hosts: DeviceHostRegistry::new(),
        factories: vec![],
        settings: Rc::new(|| DEFAULT_DEVICES_SETTINGS.clone()),
        leases_on: Rc::new(|_| 0),
        publish: Rc::new(|_| {}),
        spend: None,
        cache_warmer: Some(Rc::new(move || Some(given.clone()))),
        now: Rc::new(|| T0),
        id: None,
        logger: rt::console::silent(),
        timers: Some(false),
        cache_poll_ms: None,
        placeable: None,
    });
    pool.start().await;
    let states = |pool: &DevicePool| pool.cache_jobs().iter().map(|job| (job.platform, job.state)).collect::<Vec<_>>();
    // The Mac one is past the 3 h limit.
    assert_eq!(states(&pool), [(DevicePlatform::Ios, DeviceSetupJobState::Failed), (ANDROID, DeviceSetupJobState::Running)]);
    assert_eq!(*warmer.log.borrow(), ["status run-9", "status run-7"]);
    let again = pool.warm_caches(ANDROID).await.unwrap();
    assert!(!again.started && again.message.unwrap().contains("already running"));
    assert_eq!(again.job.url, Some(Some("https://github.test/runs/7".into())));
    *warmer.status.borrow_mut() = DeviceCacheRunStatus { state: DeviceCacheRunState::Completed, conclusion: Some("success".into()), html_url: None };
    pool.poll_cache_run(warmer.clone(), ANDROID).await;
    assert_eq!(states(&pool)[1], (ANDROID, DeviceSetupJobState::Done));
    assert!(pool.warm_caches(DevicePlatform::Ios).await.unwrap().started);
    assert_eq!(warmer.log.borrow().last().unwrap(), "dispatch macos");
    pool.stop().await;
    let saved = rt::json::parse(&rt::fs::read_file_to_string(&file).await.unwrap()).unwrap();
    assert_eq!((&saved["cache"]["linux"]["lastConclusion"], &saved["cache"]["linux"]["lastRunId"]), (&"success".into(), &"run-7".into()));
    assert_eq!((&saved["cache"]["macos"]["lastConclusion"], &saved["cache"]["macos"]["lastRunId"]), (&Value::Null, &"run-8".into()));
}
