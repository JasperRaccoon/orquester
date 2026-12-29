//! Port of apps/daemon/src/devices/pool-actor.test.ts (`pool_actor.rs` is in orq-devices-1; the service and fakes are here).
use super::service::{OpenLeaseRequest, OpenWait, ReleaseLeaseOptions};
use super::test_support::{act, close, code_of, factory, immediate, matches, next_lease, of, open, open_android, open_with, refused, status};
use super::testing::{FakeDeviceHost, FakeHostFactory, FakeProvisioned, TestDeviceService, TestDeviceServiceOptions, start_test_device_service};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    DEFAULT_DEVICES_SETTINGS, DEVICE_QUEUED_HOST_ID, DeviceActor, DeviceHostDrainReason, DeviceHostKind, DeviceHostPoolInfo, DeviceHostStatus, DeviceLeaseCloseReason,
    DeviceLeaseState, DeviceLeaseSummary, DevicePlatform, DeviceSetupJobKind, DeviceSetupJobState, DevicesEventType,
};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{
    DeviceHost, DeviceHostCacheState, DeviceHostFactory, DeviceHostProgress, DeviceHostProgressState, DeviceHostRegistry, DeviceRentalCaps,
    DeviceRentalQuote,
};
use orq_devices_1::devices::pool_actor::{
    DeviceCacheDispatched, DeviceCacheOs, DeviceCacheRunState, DeviceCacheRunStatus, DeviceCacheWarmer, DevicePool, DevicePoolDeps, PoolSpend,
};
use orq_devices_1::devices::store::{DevicePoolStore, DevicePoolStoreOptions};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use rt::abort::{AbortController, AbortSignal};
use rt::console::silent;
use rt::date::iso;
use rt::json::Value;
use rt::testing::temp_dir;
use rt::{Deferred, Promise, fs};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const ANDROID: DevicePlatform = DevicePlatform::Android;
/// 2026-10-27T12:00:00.000Z
const T0: i64 = 1_793_102_400_000;
const MIN: i64 = 60_000;

fn quote() -> DeviceRentalQuote {
    of(json!({
        "platform": "android", "provider": "blacksmith", "providerLabel": "Blacksmith", "size": "16vcpu", "sizeLabel": "16 vCPU Linux",
        "hourlyUsd": 1.92, "lifetimeMinutes": 240, "needsApproval": true
    }))
}

/// Rented Linux box hosts the factory adds (destroyable: one removes itself).
struct BoxFactory {
    factory: Rc<FakeHostFactory>,
    destroyed: Rc<RefCell<Vec<String>>>,
}
impl BoxFactory {
    fn new() -> Rc<Self> {
        Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let (this, count) = (this.clone(), Cell::new(0));
            let factory = FakeHostFactory::with_rentable(DeviceHostKind::Box, &[ANDROID], Vec::new(), move || {
                count.set(count.get() + 1);
                this.upgrade().unwrap().make(&format!("box:b{}", count.get()))
            });
            factory.quote.replace(Some(quote()));
            Self { factory, destroyed: Rc::default() }
        })
    }
    fn make(&self, id: &str) -> Rc<FakeDeviceHost> {
        let host = FakeDeviceHost::new(id, DeviceHostKind::Box, &[ANDROID], "Linux host");
        host.total.set(8);
        let (factory, destroyed, id) = (Rc::downgrade(&self.factory), self.destroyed.clone(), id.to_owned());
        host.destroy.replace(Some(Rc::new(move || {
            destroyed.borrow_mut().push(id.clone());
            let ctx = factory.upgrade().and_then(|factory| factory.ctx.borrow().clone());
            if let Some(ctx) = ctx {
                ctx.remove_host(&id);
            }
            Box::pin(async { Ok(()) })
        })));
        host
    }
    /// A host the factory adds at its start.
    fn existing(&self, id: &str) -> Rc<FakeDeviceHost> {
        let host = self.make(id);
        self.factory.hosts.borrow_mut().push(host.clone());
        host
    }
    fn add(&self, host: Rc<FakeDeviceHost>) {
        let ctx = self.factory.ctx.borrow().clone().unwrap();
        ctx.add_host(host);
    }
    fn remove(&self, id: &str) {
        let ctx = self.factory.ctx.borrow().clone().unwrap();
        ctx.remove_host(id);
    }
    fn destroyed(&self) -> Vec<String> {
        self.destroyed.borrow().clone()
    }
    fn provisioned(&self) -> usize {
        self.factory.provisioned.borrow().len()
    }
}

#[derive(Default)]
struct Start {
    /// The slots of this machine's Android host; `None`: no such host.
    local: Option<i64>,
    r#box: Option<Rc<BoxFactory>>,
    pool: Value,
    clock: Option<Rc<Cell<i64>>>,
    warmer: Option<Rc<Warmer>>,
    spend: Option<PoolSpend>,
}
async fn start(options: Start) -> (TestDeviceService, Rc<FakeDeviceHost>) {
    let local = FakeDeviceHost::local();
    let mut factories: Vec<Rc<dyn DeviceHostFactory>> = Vec::new();
    if let Some(total) = options.local {
        local.total.set(total);
        factories.push(factory(DeviceHostKind::Local, ANDROID, &[&local]));
    }
    if let Some(rented) = &options.r#box {
        factories.push(rented.factory.clone());
    }
    let mut pool = json!({ "maxHosts": 4, "maxHourlyUsd": 20, "monthlyCapUsd": 100 });
    if let Value::Object(over) = options.pool {
        pool.as_object_mut().unwrap().extend(over);
    }
    let (clock, warmer, spend) = (options.clock, options.warmer, options.spend);
    let options = TestDeviceServiceOptions::new(factories).settings(json!({ "android": { "enabled": true }, "pool": pool })).deps(move |deps| {
        if let Some(clock) = clock {
            deps.now = Some(Rc::new(move || clock.get()));
        }
        if let Some(warmer) = warmer {
            deps.cache_warmer = Some(Rc::new(move || Some(warmer.clone())));
        }
        if let Some(spend) = spend {
            deps.pool_spend = Some(Rc::new(move || spend));
        }
    });
    (start_test_device_service(options).await.unwrap(), local)
}
fn clock() -> Rc<Cell<i64>> {
    Rc::new(Cell::new(T0))
}
fn pass(clock: &Cell<i64>, ms: i64) {
    clock.set(clock.get() + ms);
}

/// The payload of the last `devices.pool` event.
fn last_pool(t: &TestDeviceService) -> Value {
    t.events.borrow().iter().rev().find(|event| event.r#type == DevicesEventType::Pool).unwrap().payload.clone()
}
/// The next `devices.pool` event with `count` requests queued.
fn queued(t: &TestDeviceService, count: i64) -> Promise<Value> {
    t.next_event(move |kind, payload| kind == DevicesEventType::Pool && payload["queue"] == count)
}
/// The panel's Open for a chat.
async fn panel_open(t: &TestDeviceService, thread: &str) -> rt::Result<DeviceLeaseSummary> {
    t.service.open_queued(OpenLeaseRequest::new(thread, ANDROID, DeviceActor::User, true)).await
}
async fn release(t: &TestDeviceService, lease_id: &str) -> Option<DeviceLeaseState> {
    t.service.release_lease(lease_id, DeviceLeaseCloseReason::User, ReleaseLeaseOptions::default()).await.map(|lease| lease.state)
}
/// What the `devices.lease` events of a lease carried.
fn lease_events(t: &TestDeviceService, id: &str) -> Vec<DeviceLeaseSummary> {
    let events = t.events.borrow();
    let leases = events.iter().filter(|event| event.r#type == DevicesEventType::Lease).map(|event| &event.payload["lease"]);
    leases.filter(|lease| lease["id"] == id).map(|lease| of(lease.clone())).collect()
}
fn leases_of(t: &TestDeviceService, thread: &str) -> Vec<String> {
    t.service.lease_summaries(Some(thread)).into_iter().map(|lease| lease.id).collect()
}
fn first_state(t: &TestDeviceService) -> DeviceLeaseState {
    t.service.lease_summaries(None)[0].state
}
fn pool_of(t: &TestDeviceService, host_id: &str) -> DeviceHostPoolInfo {
    t.service.host_summaries().into_iter().find(|host| host.id == host_id).unwrap().pool.unwrap()
}
fn draining(t: &TestDeviceService) -> Vec<String> {
    t.service.pool_summary().draining_host_ids.unwrap()
}
async fn read_json(path: &str) -> Value {
    rt::json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}
fn plucked(list: &Value, keys: &[&str]) -> Value {
    list.as_array().unwrap().iter().map(|entry| keys.iter().map(|key| entry[*key].clone()).collect::<Value>()).collect()
}

/// a full host queues the next open (published with its reason); a release hands it the slot
#[rt::test]
async fn a_full_host_queues_the_next_open() {
    let (t, _) = start(Start { local: Some(1), ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    let waiting = queued(&t, 1);
    let second = open_android(&t, "t2");
    let summary = waiting.await;
    assert_eq!(summary["waiting"][0]["threadId"], "t2");
    assert_eq!(summary["waiting"][0]["reason"], "capacity");
    let platforms = summary["platforms"].as_array().unwrap();
    assert_eq!(platforms.iter().find(|entry| entry["platform"] == "android").unwrap()["queue"], 1);
    close(&t, "t1", json!({})).await.unwrap();
    assert_eq!(second.await.unwrap().lease.host_id, "local");
    assert_eq!(last_pool(&t)["queue"], 0);
    t.cleanup().await.unwrap();
}

/// the panel's Open answers at once while queued: a stand-in lease (hostId pool) with the wait as progress, then the placed lease
/// with the same id
#[rt::test]
async fn the_panels_open_answers_a_stand_in_while_queued() {
    let (t, _) = start(Start { local: Some(1), pool: json!({ "capacityWaitSeconds": 600 }), ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    // The panel's request does not wait for the queue.
    let lease = panel_open(&t, "t2").await.unwrap();
    assert_eq!(lease.state, DeviceLeaseState::Starting);
    assert_eq!(lease.host_id, DEVICE_QUEUED_HOST_ID);
    let progress = lease.progress.unwrap();
    assert_eq!((progress.step.as_str(), progress.label.as_str()), ("queue", "Waiting for a free Android device"));
    assert_eq!(last_pool(&t)["queue"], 1);
    assert_eq!(leases_of(&t, "t2"), [lease.id.as_str()]);
    assert_eq!(t.service.lease(&lease.id).unwrap().host_id, DEVICE_QUEUED_HOST_ID);
    assert_eq!(lease_events(&t, &lease.id)[0].host_id, DEVICE_QUEUED_HOST_ID, "published for the panel");
    // A release frees the slot: the stand-in becomes the placed lease (same id) and boots.
    let ready = next_lease(&t, Some(&lease.id), "ready");
    close(&t, "t1", json!({})).await.unwrap();
    ready.await;
    let placed = t.service.lease(&lease.id).unwrap();
    assert_eq!((placed.host_id.as_str(), placed.state, placed.opened_by), ("local", DeviceLeaseState::Ready, DeviceActor::User));
    assert_eq!(leases_of(&t, "t2"), [lease.id.as_str()], "no stand-in left");
    // A placement that needs no wait answers the lease itself.
    let _ = close(&t, "t2", json!({})).await;
    release(&t, &lease.id).await;
    assert_eq!(panel_open(&t, "t3").await.unwrap().host_id, "local");
    t.cleanup().await.unwrap();
}

/// a waiting panel Open: Release withdraws it from the queue; a deadline turns it lost with the reason; refusals with no wait still
/// answer as errors
#[rt::test]
async fn a_waiting_panel_open_is_released_lost_or_refused() {
    let clock = clock();
    let options = Start { local: Some(1), clock: Some(clock.clone()), pool: json!({ "capacityWaitSeconds": 30 }), ..Default::default() };
    let (t, _) = start(options).await;
    open_android(&t, "t1").await.unwrap();
    let released = panel_open(&t, "t2").await.unwrap();
    assert_eq!(last_pool(&t)["queue"], 1);
    assert_eq!(release(&t, &released.id).await, Some(DeviceLeaseState::Released));
    immediate().await;
    assert_eq!(last_pool(&t)["queue"], 0, "its pool request is withdrawn");
    assert_eq!(t.service.lease(&released.id), None);
    assert!(t.events.borrow().iter().any(|event| event.r#type == DevicesEventType::LeaseClosed && event.payload["leaseId"] == released.id.as_str()));

    let failing = panel_open(&t, "t3").await.unwrap();
    let lost = next_lease(&t, Some(&failing.id), "lost");
    pass(&clock, 31_000);
    t.service.pool.tick();
    let event = lost.await;
    matches(event["lease"]["error"].as_str().unwrap_or_default(), "in use: ");
    assert_eq!(event["lease"].get("progress"), None);
    assert_eq!(t.service.lease(&failing.id).unwrap().state, DeviceLeaseState::Lost, "kept for the panel until released");
    assert_eq!(release(&t, &failing.id).await, Some(DeviceLeaseState::Released));
    assert_eq!(t.service.lease(&failing.id), None);

    // The chat's limit refuses at once (no stand-in).
    t.service.update_settings(&of(json!({ "maxLeasesPerChat": 1 }))).await.unwrap();
    assert_eq!(code_of(panel_open(&t, "t1").await), Some("DEVICE_LEASE_LIMIT"));
    t.cleanup().await.unwrap();
}

/// a waiting panel Open shows the rental's own progress, and closing its chat ends the wait
#[rt::test]
async fn a_waiting_panel_open_shows_the_rentals_progress() {
    let rented = BoxFactory::new();
    let finish: Deferred<()> = Deferred::new();
    let (finished, renting) = (finish.promise(), Rc::downgrade(&rented));
    rented.factory.provision.replace(Some(Rc::new(move |request, _| {
        let (finished, renting) = (finished.clone(), renting.upgrade().unwrap());
        Box::pin(async move {
            if let Some(on_progress) = request.on_progress {
                on_progress(DeviceHostProgress::new("rent-host", "Renting a Blacksmith Linux host", DeviceHostProgressState::Running));
            }
            finished.await;
            let host = renting.make("box:r1");
            renting.add(host.clone());
            Ok(host as Rc<dyn DeviceHost>)
        })
    })));
    let pool = json!({ "rentWithoutAsking": true, "capacityWaitSeconds": 600 });
    let (t, _) = start(Start { local: Some(1), r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    let lease = panel_open(&t, "t2").await.unwrap();
    assert_eq!(lease.host_id, DEVICE_QUEUED_HOST_ID);
    immediate().await;
    let labels: Vec<String> = lease_events(&t, &lease.id).into_iter().map(|entry| entry.progress.map(|progress| progress.label).unwrap_or_default()).collect();
    matches(&labels[0], "^Renting a host for Android"); // the queue's own words first
    assert_eq!(labels.last().unwrap(), "Renting a Blacksmith Linux host", "then the rental's");
    assert_eq!(t.service.lease(&lease.id).unwrap().progress.unwrap().label, "Renting a Blacksmith Linux host");
    t.service.release_thread("t2").await;
    assert_eq!(t.service.lease(&lease.id), None);
    finish.resolve(());
    immediate().await;
    assert_eq!(leases_of(&t, "t2").len(), 0, "no lease after the wait ended");
    t.cleanup().await.unwrap();
}

/// a queued request fails DEVICE_CAPACITY at its deadline, naming the leases; an aborted open leaves the queue
#[rt::test]
async fn a_queued_request_fails_at_its_deadline_or_abort() {
    let clock = clock();
    let options = Start { local: Some(1), clock: Some(clock.clone()), pool: json!({ "capacityWaitSeconds": 30 }), ..Default::default() };
    let (t, _) = start(options).await;
    open_android(&t, "t1").await.unwrap();
    let waiting = queued(&t, 1);
    let failing = open_android(&t, "t2");
    waiting.await;
    pass(&clock, 31_000);
    t.service.pool.tick();
    refused(failing.await, "DEVICE_CAPACITY", "in use: ");
    let abort = AbortController::new();
    let waiting = queued(&t, 1);
    let aborted = open_with(&t, "t3", json!({ "platform": "android" }), &abort.signal());
    waiting.await;
    let left = queued(&t, 0);
    abort.abort();
    assert_eq!(code_of(aborted.await), Some("CANCELLED"));
    left.await;
    t.cleanup().await.unwrap();
}

/// standing approval: the pool rents through the factory, records the rental and learns its capacity
#[rt::test]
async fn standing_approval_rents_records_and_learns() {
    let rented = BoxFactory::new();
    let (t, _) = start(Start { local: Some(1), r#box: Some(rented.clone()), pool: json!({ "rentWithoutAsking": true }), ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    // No card: the pool's standing approval covers it.
    assert!(!t.service.tool_plan_open("t2", ANDROID).unwrap().rental.unwrap().needs_approval);
    assert_eq!(open_android(&t, "t2").await.unwrap().lease.host_id, "box:b1");
    assert_eq!(*rented.factory.provisioned.borrow(), [FakeProvisioned { platform: ANDROID, approved: true }]);
    t.service.pool.tick();
    t.service.flush().await;
    let file = read_json(&rt::path::join(&[&t.dir, "device-pool.json"])).await;
    assert_eq!(plucked(&file["rentals"], &["hostId", "provider", "size", "measured"]), json!([["box:b1", "blacksmith", "16vcpu", true]]));
    let learned = plucked(&file["learnedCapacity"], &["platform", "provider", "size", "capacity"]);
    assert_eq!(learned, json!([["android", "blacksmith", "16vcpu", 8]]));
    let summary = t.service.pool_summary();
    assert_eq!(summary.hosts, 1);
    assert_eq!(rt::json::to_value(&summary.capacity), json!({ "used": 1, "total": 8 }));
    assert_eq!(summary.hourly_usd, 1.92);
    assert_eq!(summary.utilization, Some(1.0 / 8.0));
    assert_eq!(summary.host_ids.unwrap(), ["box:b1"]);
    assert_eq!(summary.learned_capacity.unwrap()[0].capacity, 8);
    // `GET /api/devices` carries it too.
    assert_eq!(t.service.snapshot().pool.unwrap().hosts, 1);
    t.cleanup().await.unwrap();
}

/// no standing approval: the spend card's plan shows the price and caps; unapproved fails, approved rents one host
#[rt::test]
async fn without_standing_approval_the_spend_card_decides() {
    let rented = BoxFactory::new();
    let spend = PoolSpend { today_usd: 1.5, month_usd: 12.5, committed_usd: None };
    let (t, _) = start(Start { local: Some(1), r#box: Some(rented.clone()), spend: Some(spend), ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    let plan = t.service.tool_plan_open("t2", ANDROID).unwrap().rental.unwrap();
    assert!(plan.needs_approval);
    assert_eq!(plan.hourly_usd, Some(1.92));
    let caps = DeviceRentalCaps { hosts: 0, max_hosts: 4, hourly_usd: 0.0, max_hourly_usd: 20.0, month_spent_usd: 12.5, monthly_cap_usd: 100.0 };
    assert_eq!(plan.caps, Some(caps));
    refused(open_android(&t, "t2").await, "PLATFORM_NOT_READY", "approval");
    let opened = open(&t, "t2", json!({ "platform": "android", "rentalApproved": true })).await.unwrap();
    assert_eq!(opened.lease.host_id, "box:b1");
    assert_eq!(rented.provisioned(), 1);
    // The new host has room: no card for the next one.
    assert_eq!(t.service.tool_plan_open("t3", ANDROID).unwrap().rental, None);
    let spend = t.service.pool_summary().spend.unwrap();
    assert_eq!(spend.month_usd, 12.5);
    assert_eq!(spend.today_usd, 1.5);
    t.cleanup().await.unwrap();
}

/// caps: maxHourlyUsd refuses with the cap named; a failed rental fails its request
#[rt::test]
async fn a_cap_refuses_and_a_failed_rental_fails_its_request() {
    let rented = BoxFactory::new();
    let pool = json!({ "rentWithoutAsking": true, "maxHourlyUsd": 1, "capacityWaitSeconds": 0 });
    let (t, _) = start(Start { local: Some(1), r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    refused(open_android(&t, "t2").await, "DEVICE_CAPACITY", r"\$1\/h cap");
    assert_eq!(rented.provisioned(), 0);
    t.service.update_settings(&of(json!({ "pool": { "maxHourlyUsd": 20 } }))).await.unwrap();
    rented.factory.provision.replace(Some(Rc::new(|_, _| {
        Box::pin(async { Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "the provider is out of runners").into()) })
    })));
    refused(open_android(&t, "t2").await, "UNAVAILABLE", "out of runners");
    t.cleanup().await.unwrap();
}

/// the pool is the one idle teardown of rented hosts: an unreachable one with no device goes after the same time (never a warm
/// slot); a failed one is left to its factory
#[rt::test]
async fn an_unreachable_idle_host_goes_a_failed_one_stays() {
    let clock = clock();
    let rented = BoxFactory::new();
    let (lost, failed) = (rented.existing("box:lost"), rented.existing("box:failed"));
    let pool = json!({ "idleTeardownMinutes": 5, "minWarmHosts": { "android": 1 } });
    let (t, _) = start(Start { r#box: Some(rented.clone()), clock: Some(clock.clone()), pool, ..Default::default() }).await;
    lost.status.replace(status(DeviceHostStatus::Unreachable, None));
    failed.status.replace(status(DeviceHostStatus::Failed, Some("its hub crashed")));
    t.service.pool.tick();
    pass(&clock, 4 * MIN);
    t.service.pool.tick();
    assert_eq!(rented.destroyed(), [""; 0]);
    pass(&clock, 2 * MIN);
    t.service.pool.tick();
    immediate().await;
    assert_eq!(rented.destroyed(), ["box:lost"]);
    t.cleanup().await.unwrap();
}

/// drain: no new lease on the host, destroyed once its last lease ends; undrain takes it back
#[rt::test]
async fn a_drained_host_takes_no_lease_and_goes_once_empty() {
    let rented = BoxFactory::new();
    rented.existing("box:x");
    let pool = json!({ "placement": "pool-only", "capacityWaitSeconds": 0 });
    let (t, _) = start(Start { r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    assert!(t.service.set_host_draining("box:x", true).unwrap().pool.unwrap().draining);
    assert_eq!(draining(&t), ["box:x"]);
    // Drained: the next open cannot land there (and nothing may be rented).
    assert_eq!(code_of(open_android(&t, "t2").await), Some("PLATFORM_NOT_READY"));
    assert_eq!(rented.destroyed(), [""; 0]);
    t.service.set_host_draining("box:x", false).unwrap();
    assert!(!pool_of(&t, "box:x").draining);
    t.service.set_host_draining("box:x", true).unwrap();
    close(&t, "t1", json!({})).await.unwrap();
    t.service.pool.tick();
    immediate().await;
    assert_eq!(rented.destroyed(), ["box:x"]);
    assert!(t.service.hosts.get("box:x").is_none());
    assert_eq!(draining(&t), [""; 0]);
    refused(t.service.set_host_draining("box:nope", true), "HOST_NOT_FOUND", "");
    t.cleanup().await.unwrap();
}

/// a host drained near its deadline reads `deadline`: Resume is refused with the reason; the pool destroys it once empty
#[rt::test]
async fn a_host_near_its_deadline_cannot_be_resumed() {
    let rented = BoxFactory::new();
    let host = rented.existing("box:x");
    let near_deadline = Rc::new(Cell::new(false));
    let near = near_deadline.clone();
    host.pool.replace(Some(Rc::new(move || {
        let info = DeviceHostPoolInfo { draining: true, drain_reason: Some(DeviceHostDrainReason::Deadline), warm: false, idle_since: None };
        near.get().then_some(info)
    })));
    let pool = json!({ "placement": "pool-only", "capacityWaitSeconds": 0 });
    let (t, _) = start(Start { r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    let reason = || pool_of(&t, "box:x").drain_reason;
    open_android(&t, "t1").await.unwrap();
    t.service.set_host_draining("box:x", true).unwrap();
    assert_eq!(reason(), Some(DeviceHostDrainReason::Owner));
    t.service.set_host_draining("box:x", false).unwrap();
    assert_eq!(reason(), None);
    near_deadline.set(true);
    assert!(pool_of(&t, "box:x").draining);
    assert_eq!(reason(), Some(DeviceHostDrainReason::Deadline));
    // The owner's drain on top of it still reads as the deadline (no Resume undoes that).
    t.service.set_host_draining("box:x", true).unwrap();
    assert_eq!(reason(), Some(DeviceHostDrainReason::Deadline));
    let resume = || t.service.set_host_draining("box:x", false);
    refused(resume(), "INVALID_ARGUMENT", "ending soon");
    refused(resume(), "INVALID_ARGUMENT", "cannot be resumed");
    assert_eq!(draining(&t), ["box:x"], "a refused Resume changes nothing");
    close(&t, "t1", json!({})).await.unwrap();
    t.service.pool.tick();
    immediate().await;
    assert_eq!(rented.destroyed(), ["box:x"]);
    t.cleanup().await.unwrap();
}

/// a drained host whose teardown fails is destroyed again only after a pause, not at once
#[rt::test]
async fn a_failed_teardown_is_tried_again_after_a_pause() {
    let clock = clock();
    let rented = BoxFactory::new();
    let attempts = Rc::new(Cell::new(0));
    let count = attempts.clone();
    rented.existing("box:x").destroy.replace(Some(Rc::new(move || {
        count.set(count.get() + 1);
        // Without a pause the attempts follow each other without end: the third never answers.
        if count.get() < 3 { Box::pin(async { Err(rt::Error::new("the provider answered 401")) }) } else { Box::pin(std::future::pending()) }
    })));
    let (t, _) = start(Start { r#box: Some(rented.clone()), clock: Some(clock.clone()), ..Default::default() }).await;
    t.service.set_host_draining("box:x", true).unwrap();
    t.service.pool.tick();
    immediate().await;
    t.service.pool.tick();
    immediate().await;
    assert_eq!(attempts.get(), 1);
    pass(&clock, 5 * MIN);
    t.service.pool.tick();
    immediate().await;
    assert_eq!(attempts.get(), 2);
    t.cleanup().await.unwrap();
}

/// idle teardown after idleTeardownMinutes, sparing minWarmHosts
#[rt::test]
async fn idle_teardown_spares_the_warm_hosts() {
    let clock = clock();
    let rented = BoxFactory::new();
    rented.existing("box:x");
    let pool = json!({ "idleTeardownMinutes": 5, "minWarmHosts": { "android": 1 } });
    let (t, _) = start(Start { r#box: Some(rented.clone()), clock: Some(clock.clone()), pool, ..Default::default() }).await;
    pass(&clock, 6 * MIN);
    t.service.pool.tick();
    assert_eq!(rented.destroyed(), [""; 0]);
    assert!(pool_of(&t, "box:x").warm);
    t.service.update_settings(&of(json!({ "pool": { "minWarmHosts": { "android": 0 } } }))).await.unwrap();
    t.service.pool.tick();
    immediate().await;
    assert_eq!(rented.destroyed(), ["box:x"]);
    t.cleanup().await.unwrap();
}

/// host loss: its leases are lost (DEVICE_LOST names open_device) and a queued request gets replacement capacity
#[rt::test]
async fn a_lost_host_is_replaced_for_the_queue() {
    let rented = BoxFactory::new();
    rented.existing("box:x").total.set(1);
    let pool = json!({ "placement": "pool-only", "rentWithoutAsking": true, "maxHosts": 1 });
    let (t, _) = start(Start { r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    let waiting = queued(&t, 1);
    let second = open_android(&t, "t2");
    assert_eq!(waiting.await["waiting"][0]["reason"], "capacity");
    rented.remove("box:x");
    refused(act(&t, "t1", None, json!({ "action": "snapshot" })).await, "DEVICE_LOST", "open_device");
    assert_eq!(second.await.unwrap().lease.host_id, "box:b1");
    assert_eq!(*rented.factory.provisioned.borrow(), [FakeProvisioned { platform: ANDROID, approved: true }]);
    t.cleanup().await.unwrap();
}

/// live devices: a ready lease whose device vanished (twice in a row) is lost; a failed or glitched list changes nothing
#[rt::test]
async fn a_lease_whose_device_vanished_twice_is_lost() {
    let (t, local) = start(Start { local: Some(2), ..Default::default() }).await;
    open_android(&t, "t1").await.unwrap();
    let real = local.list_impl.borrow().clone();
    local.list_impl.replace(Rc::new(|| Box::pin(async { Err(rt::Error::new("adb is down")) })));
    t.service.reconcile_devices(None).await;
    assert_eq!(first_state(&t), DeviceLeaseState::Ready);
    let (calls, listed) = (Cell::new(0), real.clone());
    local.list_impl.replace(Rc::new(move || {
        calls.set(calls.get() + 1);
        if calls.get() == 1 { Box::pin(async { Ok(Vec::new()) }) } else { listed() }
    }));
    t.service.reconcile_devices(Some("local")).await;
    assert_eq!(first_state(&t), DeviceLeaseState::Ready);
    // Event-driven: the host reports a change, the device is gone.
    local.running.borrow_mut().clear();
    local.list_impl.replace(real);
    local.changed();
    t.service.reconcile_devices(Some("local")).await;
    let lease = t.service.lease_summaries(None).remove(0);
    assert_eq!(lease.state, DeviceLeaseState::Lost);
    matches(&lease.error.unwrap_or_default(), "device is gone");
    assert_eq!(code_of(act(&t, "t1", None, json!({ "action": "snapshot" })).await), Some("DEVICE_LOST"));
    t.cleanup().await.unwrap();
}

/// The box service's cache runs, scripted.
struct Warmer {
    /// The OSes of the runs it was asked for; the nth is run `n`.
    dispatched: RefCell<Vec<DeviceCacheOs>>,
    /// The runs whose state was read.
    polled: RefCell<Vec<String>>,
    /// Refuses every dispatch.
    closed: bool,
    status: RefCell<DeviceCacheRunStatus>,
}
impl Warmer {
    fn new(closed: bool, html_url: Option<&str>) -> Rc<Self> {
        Rc::new(Self { dispatched: RefCell::default(), polled: RefCell::default(), closed, status: RefCell::new(run(DeviceCacheRunState::Running, None, html_url)) })
    }
    /// Every run is done from now on.
    fn complete(&self) {
        self.conclude("success");
    }
    fn conclude(&self, conclusion: &str) {
        self.status.replace(run(DeviceCacheRunState::Completed, Some(conclusion), None));
    }
}
fn run(state: DeviceCacheRunState, conclusion: Option<&str>, html_url: Option<&str>) -> DeviceCacheRunStatus {
    DeviceCacheRunStatus { state, conclusion: conclusion.map(str::to_owned), html_url: html_url.map(str::to_owned) }
}
#[async_trait(?Send)]
impl DeviceCacheWarmer for Warmer {
    async fn dispatch(&self, os: DeviceCacheOs) -> rt::Result<DeviceCacheDispatched> {
        if self.closed {
            return Err(rt::Error::new("no new run"));
        }
        self.dispatched.borrow_mut().push(os);
        let run_id = self.dispatched.borrow().len().to_string();
        Ok(DeviceCacheDispatched { html_url: Some(format!("https://github.test/runs/{run_id}")), run_id })
    }
    async fn status(&self, run_id: &str) -> rt::Result<DeviceCacheRunStatus> {
        self.polled.borrow_mut().push(run_id.to_owned());
        Ok(self.status.borrow().clone())
    }
}

/// cache warming: the owner's Warm caches, a cache miss (once a day) and the weekly refresh
#[rt::test]
async fn caches_warm_on_request_on_a_miss_and_weekly() {
    const LINUX: DeviceCacheOs = DeviceCacheOs::Linux;
    let clock = clock();
    let (warmer, rented) = (Warmer::new(false, None), BoxFactory::new());
    let options = Start { local: Some(1), r#box: Some(rented.clone()), clock: Some(clock.clone()), warmer: Some(warmer.clone()), ..Default::default() };
    let (t, _) = start(options).await;
    let job = || t.service.pool_summary().cache_jobs.unwrap().remove(0);
    let dispatched = || warmer.dispatched.borrow().len();
    assert!(t.service.warm_caches(ANDROID).await.unwrap().started);
    assert_eq!(*warmer.dispatched.borrow(), [LINUX]);
    assert!(!t.service.warm_caches(ANDROID).await.unwrap().started);
    assert_eq!(job().kind, Some(DeviceSetupJobKind::CacheWarm));
    assert_eq!(job().state, DeviceSetupJobState::Running);
    assert_eq!(job().url, Some(Some("https://github.test/runs/1".to_owned())));
    warmer.complete();
    t.service.pool.poll_cache_run(warmer.clone(), ANDROID).await;
    assert_eq!(job().state, DeviceSetupJobState::Done);
    let summary = rt::json::to_value(&t.service.pool_summary());
    assert_eq!(summary["cacheWarmedAt"]["android"], iso(T0));

    // A pool host that started without caches: one warm (an hour after the last attempt), then not again that day.
    let host = rented.make("box:m");
    host.cache_state.replace(Some(Rc::new(|| Some(DeviceHostCacheState::Miss))));
    rented.add(host);
    pass(&clock, 61 * MIN);
    t.service.pool.tick();
    assert_eq!(*warmer.dispatched.borrow(), [LINUX, LINUX]);
    immediate().await;
    t.service.pool.poll_cache_run(warmer.clone(), ANDROID).await;
    assert_eq!(job().state, DeviceSetupJobState::Done);
    pass(&clock, 2 * 60 * MIN);
    t.service.pool.tick();
    assert_eq!(dispatched(), 2);

    // Weekly: only while the pool rents without asking.
    pass(&clock, 7 * 24 * 60 * MIN);
    rented.remove("box:m");
    t.service.pool.tick();
    assert_eq!(dispatched(), 2);
    t.service.update_settings(&of(json!({ "pool": { "rentWithoutAsking": true } }))).await.unwrap();
    t.service.pool.tick();
    assert_eq!(dispatched(), 3);
    t.service.flush().await;
    let file = read_json(&rt::path::join(&[&t.dir, "device-pool.json"])).await;
    assert_eq!(file["cache"]["linux"]["lastRunId"], "3");
    assert_eq!(file["cache"]["linux"]["lastConclusion"], Value::Null, "a new run has no conclusion yet");
    t.cleanup().await.unwrap();
}

/// a weekly refresh whose run fails is no warm: cacheWarmedAt keeps the last good one, and it runs again after an hour, then after ever longer pauses
#[rt::test]
async fn a_failed_refresh_is_no_warm_and_runs_again_after_an_hour() {
    let clock = clock();
    let warmer = Warmer::new(false, None);
    warmer.complete();
    let pool = json!({ "rentWithoutAsking": true });
    let options = Start { local: Some(1), r#box: Some(BoxFactory::new()), clock: Some(clock.clone()), warmer: Some(warmer.clone()), pool, ..Default::default() };
    let (t, _) = start(options).await;
    let after = async |minutes: i64| {
        pass(&clock, minutes * MIN);
        t.service.pool.tick();
        immediate().await;
        t.service.pool.poll_cache_run(warmer.clone(), ANDROID).await;
        warmer.dispatched.borrow().len()
    };
    let warmed_at = || rt::json::to_value(&t.service.pool_summary())["cacheWarmedAt"]["android"].clone();
    assert_eq!(after(0).await, 1);
    assert_eq!(warmed_at(), iso(T0));
    warmer.conclude("failure");
    assert_eq!(after(6 * 24 * 60).await, 2);
    assert_eq!(warmed_at(), iso(T0));
    assert_eq!(after(59).await, 2);
    assert_eq!(after(1).await, 3);
    assert_eq!(after(60).await, 4);
    assert_eq!(after(60).await, 4);
    warmer.complete();
    assert_eq!(after(60).await, 5);
    assert_eq!(warmed_at(), iso(clock.get()));
    assert_eq!(after(24 * 60).await, 5);
    t.cleanup().await.unwrap();
}

/// A pool over `file` with no hosts, whose clock stands at `T0`.
fn bare_pool(file: &str, warmer: &Rc<Warmer>) -> Rc<DevicePool> {
    let warmer = warmer.clone();
    DevicePool::new(DevicePoolDeps {
        store: DevicePoolStore::new(DevicePoolStoreOptions { file: Some(file.to_owned()), logger: Some(silent()) }),
        hosts: DeviceHostRegistry::new(),
        factories: Vec::new(),
        settings: Rc::new(|| DEFAULT_DEVICES_SETTINGS.clone()),
        leases_on: Rc::new(|_| 0),
        publish: Rc::new(|_| {}),
        spend: None,
        cache_warmer: Some(Rc::new(move || Some(warmer.clone()))),
        now: Rc::new(|| T0),
        id: None,
        logger: silent(),
        timers: Some(false),
        placeable: None,
    })
}

/// a cache run in flight at a restart is resumed from device-pool.json and polled to its end; a concluded one is not
#[rt::test]
async fn a_cache_run_in_flight_at_a_restart_is_resumed() {
    let dir = temp_dir("orq-pool-resume-");
    let stored = json!({
        "version": 1, "rentals": [], "learnedCapacity": [], "drainingHostIds": [],
        "cache": {
            "linux": { "lastWarmAt": iso(T0 - 10 * MIN), "lastAutoWarmAt": null, "lastRunId": "run-7", "lastConclusion": null },
            "macos": { "lastWarmAt": iso(T0 - 60 * MIN), "lastAutoWarmAt": null, "lastRunId": "run-3", "lastConclusion": "success" }
        }
    });
    let file = dir.write("device-pool.json", rt::json::stringify(&stored));
    let warmer = Warmer::new(true, Some("https://github.test/runs/7"));
    let pool = bare_pool(&file, &warmer);
    pool.start().await;
    immediate().await;
    assert_eq!(*warmer.polled.borrow(), ["run-7"], "only the unconcluded run");
    let job = pool.cache_jobs().remove(0);
    assert_eq!((job.platform, job.state), (ANDROID, DeviceSetupJobState::Running));
    assert_eq!(job.url, Some(Some("https://github.test/runs/7".to_owned())));
    assert_eq!(job.started_at, iso(T0 - 10 * MIN));
    matches(&pool.warm_caches(ANDROID).await.unwrap().message.unwrap_or_default(), "already running");
    warmer.complete();
    pool.poll_cache_run(warmer.clone(), ANDROID).await;
    assert_eq!(pool.cache_jobs()[0].state, DeviceSetupJobState::Done);
    pool.stop().await;
    let saved = read_json(&file).await;
    assert_eq!(saved["cache"]["linux"]["lastConclusion"], "success");
    assert_eq!(saved["cache"]["linux"]["lastRunId"], "run-7");
}

/// a resumed cache run past the 3 h limit fails and is concluded (a later restart does not resume it)
#[rt::test]
async fn a_resumed_cache_run_past_its_limit_fails() {
    let dir = temp_dir("orq-pool-resume-");
    let cache = json!({ "macos": { "lastWarmAt": iso(T0 - 4 * 60 * MIN), "lastAutoWarmAt": null, "lastRunId": "run-9", "lastConclusion": null } });
    let file = dir.write("device-pool.json", rt::json::stringify(&json!({ "version": 1, "cache": cache })));
    let pool = bare_pool(&file, &Warmer::new(false, None));
    pool.start().await;
    immediate().await;
    let job = pool.cache_jobs().remove(0);
    assert_eq!((job.platform, job.state), (DevicePlatform::Ios, DeviceSetupJobState::Failed));
    assert!(job.error.is_some_and(|error| !error.is_empty()));
    pool.stop().await;
    assert_eq!(read_json(&file).await["cache"]["macos"]["lastConclusion"], "timed-out");
}

/// no host and none rentable (the factory cannot quote): PLATFORM_NOT_READY, not a full fleet
#[rt::test]
async fn no_host_and_none_rentable_is_not_ready() {
    let rented = BoxFactory::new();
    rented.factory.quote.replace(None);
    let pool = json!({ "placement": "pool-only", "rentWithoutAsking": true });
    let (t, _) = start(Start { r#box: Some(rented.clone()), pool, ..Default::default() }).await;
    assert_eq!(t.service.tool_plan_open("t1", ANDROID).unwrap().rental, None);
    refused(open_android(&t, "t1").await, "PLATFORM_NOT_READY", "can be rented");
    assert_eq!(rented.provisioned(), 0);
    t.cleanup().await.unwrap();
}

/// placement is atomic with the lease: concurrent opens never put more leases on a host than it has slots
#[rt::test]
async fn concurrent_opens_never_overfill_a_host() {
    let (t, local) = start(Start { local: Some(2), pool: json!({ "capacityWaitSeconds": 0 }), ..Default::default() }).await;
    let opened = rt::promise::all_settled(["t1", "t2", "t3"].map(|thread| settled(open_android(&t, thread)))).await;
    assert_eq!(sorted(opened), [None, None, Some("DEVICE_CAPACITY")]);
    assert_eq!(t.service.lease_summaries(None).iter().filter(|lease| lease.host_id == "local").count(), 2);
    // A named host too (the panel's picker): the second of two concurrent opens is refused.
    for thread in ["t1", "t2", "t3"] {
        t.service.release_thread(thread).await;
    }
    local.total.set(1);
    let named = ["u1", "u2"].map(|thread| {
        let request = OpenLeaseRequest { host_id: Some("local".into()), ..OpenLeaseRequest::new(thread, ANDROID, DeviceActor::User, true) };
        let service = t.service.clone();
        rt::spawn(async move { service.begin_open(request, &AbortSignal::never(), OpenWait::default()).await?.done.await })
    });
    let named = rt::promise::all_settled(named.map(settled)).await;
    assert_eq!(sorted(named), [None, Some("DEVICE_CAPACITY")]);
    assert_eq!(t.service.lease_summaries(None).len(), 1);
    t.cleanup().await.unwrap();
}
/// The code an open ends with, `None` for a lease.
async fn settled<T: Clone + 'static>(open: Promise<rt::Result<T>>) -> Option<&'static str> {
    code_of(open.await)
}
fn sorted(mut codes: Vec<Option<&'static str>>) -> Vec<Option<&'static str>> {
    codes.sort_unstable();
    codes
}
