//! Port of apps/daemon/src/devices/hosts/box-host.test.ts.
use super::*;
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec, MachineCapabilities, MachineProblemCode, MachineVisibility};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxForwardOutcome, BoxRawRequestHandler, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    ProjectLocation,
};
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolName, DeviceToolStatus};
use orq_devices_3::devices::testing::{FakeMachineAccess, FakeMachinePolicy};
use orq_devices_hosts_2::devices::hosts::r#box::testing::{FakeMacBox, FakeMacBoxOptions};
use rt::events::Emitter;
use rt::testing::{TempDir, temp_dir};
use rt::time::{advance, mock_now};
use serde_json::{Value, json};
use std::cell::Cell;

const HOUR: i64 = 3_600_000;
const MINUTE: i64 = 60_000;
fn t0() -> i64 {
    rt::date::parse_ms("2026-10-27T10:00:00.000Z").unwrap()
}
fn iso(ms: i64) -> String {
    rt::date::iso(ms)
}

fn record(id: &str, overrides: Value) -> StoredBox {
    let mut record = json!({
        "id": id,
        "purpose": "device-host",
        "kind": "macos",
        "provider": "blacksmith",
        "region": "blacksmith",
        "size": "6vcpu",
        "sizeLabel": "6 vCPU M4 · 24 GB",
        "name": format!("orq-{id}"),
        "os": "darwin",
        "hourlyUsd": 4.8,
        "createdAt": iso(t0()),
        "readyAt": iso(t0()),
        "deadlineAt": iso(t0() + 4 * HOUR),
        "state": "ready"
    });
    merge(&mut record, overrides);
    rt::json::from_value(record).unwrap()
}
fn merge(record: &mut Value, overrides: Value) {
    let Value::Object(overrides) = overrides else { panic!("overrides are an object") };
    for (key, value) in overrides {
        record[key] = value;
    }
}
/// The owner's own machine.
fn own(id: &str, overrides: Value) -> StoredBox {
    let mut machine = json!({ "provider": "byo", "purpose": "machine", "deviceHost": true });
    merge(&mut machine, overrides);
    record(id, machine)
}

fn lease(id: &str, host_id: &str) -> StoredDeviceLease {
    rt::json::from_value(json!({
        "id": id, "threadId": "t1", "hostId": host_id, "deviceId": id, "platform": "ios", "profile": "iphone-17-pro", "name": "Device",
        "osVersion": "1", "state": "ready", "controller": "agent", "openedBy": "agent", "createdAt": iso(t0()), "lastUsedAt": iso(t0())
    }))
    .unwrap()
}

/// The device tools "installed" on this machine.
struct LocalTools(String);
#[async_trait(?Send)]
impl DeviceToolchain for LocalTools {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        Err(Error::new("not in this test"))
    }
    async fn ensure_tool(&self, _: DeviceToolName, _: &AbortSignal, _: Option<ProgressFn>) -> rt::Result<String> {
        Err(Error::new("not in this test"))
    }
    fn tool_bin(&self, _: DeviceToolName) -> Option<String> {
        Some(self.0.clone())
    }
    async fn android_status(&self, _: &[String]) -> rt::Result<AndroidSdkStatus> {
        Err(Error::new("not in this test"))
    }
}

#[derive(Debug, PartialEq)]
struct Destroyed {
    box_id: String,
    reason: BoxDestroyedReason,
    message: Option<String>,
}

/// The parts of the box wiring the factory uses, over in-memory records and fake Macs.
#[derive(Default)]
struct FakeBoxes {
    records: RefCell<IndexMap<String, Rc<StoredBox>>>,
    macs: RefCell<IndexMap<String, Rc<FakeMacBox>>>,
    connections: RefCell<IndexMap<String, Rc<dyn BoxConnection>>>,
    registry_events: Emitter<String>,
    hub_events: Emitter<(String, bool)>,
    preparer: RefCell<Option<DeviceHostPreparer>>,
    started: RefCell<Vec<CreateDeviceHostBoxRequest>>,
    destroyed: RefCell<Vec<Destroyed>>,
    unconfigured: Cell<bool>,
}
impl FakeBoxes {
    fn mac(&self, box_id: &str) -> Rc<FakeMacBox> {
        self.mac_with(box_id, FakeMacBoxOptions { tools_installed: true, ..Default::default() })
    }
    fn mac_with(&self, box_id: &str, options: FakeMacBoxOptions) -> Rc<FakeMacBox> {
        let mac = FakeMacBox::new(options);
        self.macs.borrow_mut().insert(box_id.to_owned(), mac.clone());
        self.connections.borrow_mut().insert(box_id.to_owned(), mac.connection());
        mac
    }
    /// Before the factory runs: nobody is told.
    fn put(&self, next: StoredBox) {
        self.records.borrow_mut().insert(next.id.clone(), Rc::new(next));
    }
    fn set(&self, next: StoredBox) {
        let id = next.id.clone();
        self.put(next);
        self.registry_events.emit(&id);
    }
    /// `set({ ...records.get(boxId), ...overrides })`.
    fn change(&self, box_id: &str, overrides: Value) {
        let mut record = rt::json::to_value(&*self.records.borrow()[box_id]);
        merge(&mut record, overrides);
        self.set(rt::json::from_value(record).unwrap());
    }
    fn set_connected(&self, box_id: &str, connected: bool) {
        let mac = self.macs.borrow()[box_id].clone();
        mac.set_connected(connected);
        self.hub_events.emit(&(box_id.to_owned(), connected));
    }
    fn fetch(self: &Rc<Self>) -> FetchFn {
        let boxes = self.clone();
        rt::fetch::fetch_fn(move |url, init| {
            let port = rt::url::Url::parse(&url).ok().and_then(|url| url.port().parse::<u16>().ok());
            let mac = boxes.macs.borrow().values().find(|mac| port.is_some_and(|port| mac.forwards().contains(&port))).cloned();
            async move {
                let mac = mac.ok_or_else(|| Error::type_error("fetch failed"))?;
                mac.fetch()(url, init).await
            }
        })
    }
    /// The box service runs the `devices` step of `box_id`.
    async fn run_devices_step(&self, box_id: &str) -> rt::Result<()> {
        let preparer = self.preparer.borrow().clone().unwrap();
        let connection = self.connections.borrow()[box_id].clone();
        preparer(DeviceHostPrepareInput { box_id: box_id.to_owned(), connection, signal: signal(), log: Rc::new(|_| ()) }).await
    }
}
fn summary(id: &str) -> BoxSummary {
    rt::json::from_value(json!({
        "id": id, "purpose": "device-host", "kind": "macos", "provider": "blacksmith", "providerLabel": "Blacksmith", "region": "blacksmith",
        "regionLabel": "Blacksmith", "size": "6vcpu", "sizeLabel": "6 vCPU M4", "image": null, "os": null, "arch": null,
        "state": "provisioning", "stateReason": null, "destroyedReason": null, "hourlyUsd": 4.8, "estimatedCostUsd": 0.0, "createdAt": iso(t0()),
        "readyAt": null, "deadlineAt": null, "destroyedAt": null, "connected": false, "lastSeenAt": null, "project": null, "threadId": null,
        "purposeNote": null, "setup": []
    }))
    .unwrap()
}
#[async_trait(?Send)]
impl BoxHostService for FakeBoxes {
    fn enabled(&self) -> bool {
        true
    }
    fn provider(&self, id: &str) -> rt::Result<BoxHostProvider> {
        if id != "blacksmith" {
            return Err(Error::new("no such provider"));
        }
        Ok(BoxHostProvider { id: BoxProviderId::Blacksmith, label: "Blacksmith".to_owned() })
    }
    fn provider_configured(&self, _: &str) -> bool {
        !self.unconfigured.get()
    }
    async fn size_offers(&self, _: &str, _: BoxKind) -> rt::Result<Vec<BoxSizeOffer>> {
        Ok(Vec::new())
    }
    fn set_device_host_preparer(&self, preparer: Option<DeviceHostPreparer>) {
        *self.preparer.borrow_mut() = preparer;
    }
    async fn start_device_host_box(&self, request: CreateDeviceHostBoxRequest) -> rt::Result<BoxSummary> {
        self.started.borrow_mut().push(request);
        let id = format!("new{}", self.started.borrow().len());
        let create = json!([{ "id": "create", "label": "Create", "state": "running", "startedAt": null, "finishedAt": null, "message": null }]);
        self.set(record(&id, json!({ "state": "provisioning", "readyAt": null, "setup": create })));
        Ok(summary(&id))
    }
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> rt::Result<BoxSummary> {
        self.destroyed.borrow_mut().push(Destroyed { box_id: box_id.to_owned(), reason, message: message.map(str::to_owned) });
        self.change(box_id, json!({ "state": "destroyed" }));
        Ok(summary(box_id))
    }
}
#[async_trait(?Send)]
impl BoxRegistry for FakeBoxes {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().values().cloned().collect()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.records.borrow().get(box_id).cloned()
    }
    fn summary(&self, _: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, _: &str) -> ProjectLocation {
        ProjectLocation::Host
    }
    async fn require_connected(&self, _: &str) -> rt::Result<Option<Rc<dyn BoxConnection>>> {
        Err(Error::new("not modelled"))
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.registry_events.on(move |box_id| listener(box_id))
    }
}
#[async_trait(?Send)]
impl BoxHub for FakeBoxes {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.connections.borrow().get(box_id).cloned()
    }
    async fn wait_connected(&self, _: &str, _: BoxWaitConnectedOptions) -> rt::Result<Rc<dyn BoxConnection>> {
        Err(Error::new("not modelled"))
    }
    async fn issue_bootstrap_token(&self, _: &str, _: i64) -> rt::Result<String> {
        Err(Error::new("not modelled"))
    }
    async fn revoke(&self, _: &str) -> rt::Result<()> {
        Err(Error::new("not modelled"))
    }
    async fn set_forwards(&self, _: &str, _: Vec<BoxForwardSpec>, _: BoxSetForwardsOptions) -> rt::Result<Vec<BoxForwardOutcome>> {
        Err(Error::new("not modelled"))
    }
    fn handle_raw(&self, _: &str, _: BoxRawRequestHandler) {}
    fn handle_channel(&self, _: BoxChannelKind, _: BoxChannelHandler) {}
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        self.hub_events.on(move |(box_id, connected)| listener(box_id, *connected))
    }
}

/// What the device service is to the factory.
struct Context {
    settings: RefCell<DevicesSettings>,
    leases: RefCell<Vec<StoredDeviceLease>>,
    added: RefCell<IndexMap<String, Rc<dyn DeviceHost>>>,
    host_changes: Rc<Emitter<()>>,
}
impl DeviceHostFactoryContext for Context {
    fn settings(&self) -> DevicesSettings {
        self.settings.borrow().clone()
    }
    fn active_leases(&self, host_id: &str) -> Vec<StoredDeviceLease> {
        self.leases.borrow().iter().filter(|lease| lease.host_id == host_id).cloned().collect()
    }
    fn add_host(&self, host: Rc<dyn DeviceHost>) {
        self.added.borrow_mut().insert(host.id().to_owned(), host.clone());
        let changes = self.host_changes.clone();
        host.on_change(Rc::new(move || {
            changes.emit(&());
        }));
        self.host_changes.emit(&());
    }
    fn remove_host(&self, host_id: &str) {
        self.added.borrow_mut().shift_remove(host_id);
        self.host_changes.emit(&());
    }
}

fn signal() -> AbortSignal {
    AbortController::new().signal()
}
/// `setImmediate`: what is ready runs.
async fn turn() {
    rt::promise::after_microtasks(20).await;
}
fn request(platform: DevicePlatform, approved: bool) -> DeviceHostProvisionRequest {
    DeviceHostProvisionRequest { platform, approved, on_progress: None }
}
fn code(error: &Error) -> Option<DeviceErrorCodeOrGeneric> {
    error.downcast_ref::<DeviceError>().map(|error| error.code)
}

struct World {
    _app_dir: TempDir,
    boxes: Rc<FakeBoxes>,
    context: Rc<Context>,
    factory: Rc<dyn DeviceHostFactory>,
}
impl World {
    fn new() -> Self {
        Self::with(None)
    }
    /// The clock starts a minute after the records' `createdAt`.
    fn with(machine_access: Option<Rc<dyn DeviceMachineAccess>>) -> Self {
        mock_now(t0() + MINUTE);
        let app_dir = temp_dir("orq-box-factory-");
        let boxes = Rc::new(FakeBoxes::default());
        let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
        settings.ios.enabled = true;
        let context = Context { settings: settings.into(), leases: RefCell::default(), added: RefCell::default(), host_changes: Rc::default() };
        let tools = Rc::new(LocalTools(app_dir.write("tool.mjs", "")));
        let wiring = boxes.clone();
        let wiring = Rc::new(move || Some(BoxHostBoxes { service: wiring.clone(), registry: wiring.clone(), hub: wiring.clone() }));
        let deps = BoxHostDeps::new(app_dir.path(), wiring, tools, rt::console::silent());
        let factory = create_box_host_factory(BoxHostDeps { fetch: Some(boxes.fetch()), machine_access, ..deps });
        Self { _app_dir: app_dir, boxes, context: Rc::new(context), factory }
    }
    async fn start(&self) {
        self.factory.start(self.context.clone()).await.unwrap();
    }
    async fn stop(&self) {
        self.factory.stop(DeviceHostFactoryStopOptions::default()).await.unwrap();
    }
    fn set_settings(&self, change: impl FnOnce(&mut DevicesSettings)) {
        change(&mut self.context.settings.borrow_mut());
    }
    /// The ids of the hosts added now, sorted.
    fn added(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.context.added.borrow().keys().cloned().collect();
        ids.sort();
        ids
    }
    fn host(&self, id: &str) -> Rc<dyn DeviceHost> {
        self.context.added.borrow()[id].clone()
    }
    fn status(&self, id: &str) -> DeviceHostStatus {
        self.host(id).state().status
    }
    fn needs_approval(&self) -> bool {
        self.factory.provision_quote(DevicePlatform::Ios).unwrap().needs_approval
    }
    fn destroyed(&self) -> Vec<String> {
        self.boxes.destroyed.borrow().iter().map(|entry| entry.box_id.clone()).collect()
    }
    fn provision(&self, request: DeviceHostProvisionRequest, signal: AbortSignal) -> Promise<rt::Result<Rc<dyn DeviceHost>>> {
        let factory = self.factory.clone();
        rt::spawn(async move { factory.provision(request, &signal).await })
    }
    /// Looks again at each change of the hosts.
    async fn eventually(&self, check: impl Fn() -> bool, what: &str) {
        let timed_out = Rc::new(Cell::new(false));
        let next: Rc<RefCell<Deferred<()>>> = Rc::new(RefCell::new(Deferred::new()));
        let wake = {
            let next = next.clone();
            move || {
                next.borrow().resolve(());
            }
        };
        let (changed, expired) = (wake.clone(), timed_out.clone());
        let subscription = self.context.host_changes.on(move |()| changed());
        let timer = rt::time::set_timeout(5_000, move || {
            expired.set(true);
            wake();
        });
        loop {
            let woken = Deferred::new();
            *next.borrow_mut() = woken.clone();
            if check() {
                break;
            }
            assert!(!timed_out.get(), "timed out waiting for {what}");
            woken.promise().await;
        }
        timer.clear();
        subscription.off();
    }
}
/// `setTime(Date.now() + ms)`: no timer fires.
fn skip(ms: i64) {
    mock_now(now_ms() + ms);
}

#[test]
fn knows_which_boxes_are_device_hosts() {
    let role = |record: StoredBox| device_host_of_record(&record, None).map(|role| (role.kind, role.platform));
    let ios = Some((DeviceHostKind::Byo, DevicePlatform::Ios));
    let android = Some((DeviceHostKind::Byo, DevicePlatform::Android));
    assert_eq!(role(record("a", json!({}))), Some((DeviceHostKind::Box, DevicePlatform::Ios)));
    assert_eq!(role(record("a", json!({ "state": "destroyed" }))), None);
    assert_eq!(role(record("a", json!({ "purpose": "temporary" }))), None);
    assert_eq!(role(own("b", json!({}))), ios);
    assert_eq!(role(own("b", json!({ "deviceHost": false }))), None);
    // Linux: rented device hosts run Android; an own Linux machine only with a usable /dev/kvm.
    assert_eq!(role(own("c", json!({ "os": "linux", "kind": "linux", "kvm": true }))), android);
    assert_eq!(role(own("c", json!({ "os": "linux", "kind": "linux", "kvm": false }))), None);
    assert_eq!(role(own("c", json!({ "os": "linux", "kind": "linux" }))), None);
    assert_eq!(role(record("d", json!({ "kind": "linux" }))), Some((DeviceHostKind::Box, DevicePlatform::Android)));
    assert_eq!(role(record("d", json!({ "kind": "windows" }))), None);
    // An own Windows machine runs Android (WHPX is its probe's to check), paired as one or reported win32.
    assert_eq!(role(own("e", json!({ "kind": "windows", "os": null }))), android);
    assert_eq!(role(own("e", json!({ "kind": "linux", "os": "win32" }))), android);
    assert_eq!(role(own("e", json!({ "deviceHost": false, "kind": "windows", "os": "win32" }))), None);
}

/// "an own Windows machine is one Android host, streamed through the daemon (no direct gate)"
#[rt::test(paused)]
async fn an_own_windows_machine_is_one_android_host_streamed_through_the_daemon() {
    let world = World::new();
    world.set_settings(|settings| settings.android.enabled = true);
    world.boxes.put(own("w", json!({ "kind": "windows", "os": "win32", "machineName": "minipc" })));
    world.start().await;
    assert_eq!(world.added(), ["box:w"]);
    let host = world.host("box:w");
    assert_eq!((host.kind(), host.platforms(), host.label()), (DeviceHostKind::Byo, &[DevicePlatform::Android][..], "minipc (your Windows machine)"));
    assert!(host.direct_stream().is_none());
    // Never connected: offline, with the fix.
    assert_eq!(host.state().status, DeviceHostStatus::Unreachable);
    assert_eq!(host.problems().iter().map(|problem| problem.code).collect::<Vec<_>>(), [MachineProblemCode::MachineAsleep]);
    world.boxes.change("w", json!({ "deviceHost": false }));
    assert!(world.added().is_empty());
    world.stop().await;
}

#[rt::test(paused)]
async fn adopts_rented_device_hosts_and_own_macs_at_start_and_follows_their_boxes() {
    let world = World::new();
    let boxes = &world.boxes;
    boxes.put(record("a", json!({})));
    boxes.put(own("b", json!({ "machineName": "Studio" })));
    boxes.put(record("d", json!({ "state": "destroyed" })));
    boxes.put(record("e", json!({ "purpose": "temporary" })));
    boxes.mac("a");
    boxes.mac("b");
    world.start().await;

    assert_eq!(world.added(), ["box:a", "box:b"]);
    assert_eq!(world.host("box:a").kind(), DeviceHostKind::Box);
    assert_eq!(world.host("box:b").kind(), DeviceHostKind::Byo);
    let ready = |id: &str| world.status(id) == DeviceHostStatus::Ready;
    world.eventually(|| ready("box:a") && ready("box:b"), "both hosts ready").await;
    assert!(boxes.preparer.borrow().is_some(), "the devices setup step is the factory's");
    assert_eq!(world.host("box:a").box_info().unwrap().hourly_usd, Some(4.8));
    assert_eq!(world.host("box:b").box_info().unwrap().hourly_usd, Some(0.0));

    // The link drops: unreachable (the service suspends its leases); back: ready again.
    boxes.set_connected("a", false);
    assert_eq!(world.status("box:a"), DeviceHostStatus::Unreachable);
    boxes.set_connected("a", true);
    world.eventually(|| ready("box:a"), "reattached").await;

    // The box goes: its host goes (the service marks its leases lost).
    boxes.change("a", json!({ "state": "destroyed" }));
    assert_eq!(world.added(), ["box:b"]);
    // The owner unticks "Use for device simulators".
    boxes.change("b", json!({ "deviceHost": false }));
    assert!(world.added().is_empty());

    world.stop().await;
    assert!(boxes.preparer.borrow().is_none());
}

/// "stopping the device service while a rented host is set up does not fail its setup"
#[rt::test(paused)]
async fn stopping_the_device_service_while_a_rented_host_is_set_up_does_not_fail_its_setup() {
    let world = Rc::new(World::new());
    world.boxes.put(record("a", json!({ "state": "provisioning" })));
    world.boxes.mac("a");
    world.start().await;
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let (seen, stopping) = (lines.clone(), world.clone());
    let log = Rc::new(move |line: &str| {
        seen.borrow_mut().push(line.to_owned());
        if seen.borrow().len() == 1 {
            let world = stopping.clone();
            rt::spawn(async move { world.stop().await }).detach();
        }
    });
    let preparer = world.boxes.preparer.borrow().clone().unwrap();
    let connection = world.boxes.connections.borrow()["a"].clone();
    preparer(DeviceHostPrepareInput { box_id: "a".to_owned(), connection, signal: signal(), log }).await.unwrap();
    assert!(lines.borrow().last().unwrap().contains("was stopped while it was being prepared"), "{lines:?}");
}

/// "follows the machines registry: a Hidden machine or one with Device simulators off is no device host, whatever the box's own flag"
#[rt::test(paused)]
async fn follows_the_machines_registry_whatever_the_boxs_own_flag() {
    let access = FakeMachineAccess::new();
    let policy = |visibility| FakeMachinePolicy { machine_id: None, visibility, capabilities: None };
    access.set("b", policy(MachineVisibility::Hidden));
    access.set("c", policy(MachineVisibility::Free));
    let world = World::with(Some(access.clone()));
    world.boxes.put(own("b", json!({})));
    world.boxes.put(own("c", json!({ "deviceHost": false })));
    world.boxes.mac("b");
    world.boxes.mac("c");
    world.start().await;
    assert_eq!(world.added(), ["box:c"]);

    access.set("b", policy(MachineVisibility::Ask));
    let no_devices = MachineCapabilities { devices: false, commands: true, chats: true };
    access.set("c", FakeMachinePolicy { capabilities: Some(no_devices), ..policy(MachineVisibility::Free) });
    access.changed();
    assert_eq!(world.added(), ["box:b"]);
    world.stop().await;
}

/// "an Apple Silicon Mac is an iOS host and an Android host that share it; an Intel Mac runs iOS only"
#[rt::test(paused)]
async fn an_apple_silicon_mac_is_an_ios_and_an_android_host_that_share_it_an_intel_mac_runs_ios_only() {
    let world = World::new();
    let boxes = &world.boxes;
    boxes.put(own("b", json!({ "machineName": "Studio", "arch": "arm64" })));
    boxes.put(own("c", json!({ "machineName": "Old", "arch": "x64" })));
    let mac = boxes.mac("b");
    boxes.mac("c");
    world.start().await;
    assert_eq!(world.added(), ["box:b", "box:b:android", "box:c"]);
    let android = world.host("box:b:android");
    assert_eq!((android.kind(), android.platforms()), (DeviceHostKind::Byo, &[DevicePlatform::Android][..]));
    assert_eq!(android.box_info().unwrap().box_id, "b");

    let (ios, intel) = (world.host("box:b"), world.host("box:c"));
    // Ready, with the Macs' RAM read (24 GB: three stock simulators).
    let ready = |host: &Rc<dyn DeviceHost>| host.state().status == DeviceHostStatus::Ready && host.capacity().total == 3;
    world.eventually(|| ready(&ios) && ready(&intel), "both Macs' iOS hosts ready").await;
    // Two emulators leased on the same Mac: their memory comes off the simulators' room.
    *world.context.leases.borrow_mut() = vec![lease("A1", "box:b:android"), lease("A2", "box:b:android")];
    assert_eq!(ios.capacity().total, 1);
    assert_eq!(intel.capacity().total, 3);

    // Android is off in Settings → Devices: the Mac never starts preparing it (no SDK download); turned on, it does.
    assert_eq!(android.state().status, DeviceHostStatus::Disabled);
    let probes = || mac.log.borrow().iter().filter(|line| *line == "sh probe").count();
    boxes.set_connected("b", false);
    boxes.set_connected("b", true);
    assert_eq!(probes(), 0);
    world.set_settings(|settings| settings.android.enabled = true);
    let settings = world.context.settings();
    world.factory.settings_changed(&settings);
    world.eventually(|| probes() > 0 && android.state().status != DeviceHostStatus::Starting, "the Mac's Android host prepared").await;

    // Device simulators off for the Mac: both of its hosts go.
    boxes.change("b", json!({ "deviceHost": false }));
    assert_eq!(world.added(), ["box:c"]);
    world.stop().await;
}

/// "quotes a rental from Settings → Devices and the month's spending"
#[rt::test(paused)]
async fn quotes_a_rental_from_settings_and_the_months_spending() {
    let world = World::new();
    world.start().await;
    let quote = |platform| {
        let quote = world.factory.provision_quote(platform).unwrap();
        (quote.platform, quote.provider, quote.size, quote.hourly_usd, quote.lifetime_minutes, quote.needs_approval)
    };
    let blacksmith = || "blacksmith".to_owned();
    assert_eq!(quote(DevicePlatform::Ios), (DevicePlatform::Ios, blacksmith(), "6vcpu".to_owned(), Some(4.8), 240, true));
    world.set_settings(|settings| {
        settings.pool.rent_without_asking = true;
        settings.pool.monthly_cap_usd = 100.0;
    });
    assert!(!world.needs_approval());
    // A device host that ran 17 h this month ($81.6) leaves no room for 4 h more ($19.2) under $100.
    let ran = json!({ "state": "destroyed", "providerRef": { "runId": 1 }, "createdAt": iso(t0() - 17 * HOUR), "destroyedAt": iso(t0()) });
    world.boxes.put(record("old", ran));
    assert!(world.needs_approval());
    // Android: a Blacksmith Linux runner of `pool.androidSize` (default 16 vCPU).
    assert_eq!(quote(DevicePlatform::Android), (DevicePlatform::Android, blacksmith(), "16vcpu".to_owned(), Some(1.92), 240, false));
    // Each platform's hosts keep their own time limit.
    world.set_settings(|settings| {
        settings.ios.lifetime_minutes = 120;
        settings.pool.android_lifetime_minutes = 60;
    });
    assert_eq!(quote(DevicePlatform::Ios).4, 120);
    assert_eq!(quote(DevicePlatform::Android).4, 60);
    world.boxes.unconfigured.set(true);
    assert!(world.factory.provision_quote(DevicePlatform::Ios).is_none());
    world.stop().await;
}

#[rt::test(paused)]
async fn counts_what_running_macs_are_committed_to_until_their_deadline_against_the_monthly_cap() {
    let world = World::new();
    world.set_settings(|settings| {
        settings.pool.rent_without_asking = true;
        settings.pool.monthly_cap_usd = 40.0;
    });
    world.start().await;
    assert!(!world.needs_approval());
    // A live Mac with 4 h left at $4.80/h: $19.20 committed (plus the new one's $19.20 > $30).
    world.boxes.put(record("live", json!({ "createdAt": iso(now_ms()), "deadlineAt": iso(now_ms() + 4 * HOUR) })));
    world.set_settings(|settings| settings.pool.monthly_cap_usd = 30.0);
    assert!(world.needs_approval());
    // And `provision` re-checks it while holding the rental slot.
    let refused = world.provision(request(DevicePlatform::Ios, false), signal()).await.err().unwrap();
    assert!(refused.message().contains("approval"), "{refused}");
    assert!(world.boxes.started.borrow().is_empty());
    world.stop().await;
}

#[rt::test(paused)]
async fn one_caller_cancelling_stops_only_its_own_wait_the_shared_rental_goes_on_for_the_others() {
    let world = World::new();
    world.start().await;
    let first = AbortController::new();
    let cancelled = world.provision(request(DevicePlatform::Ios, true), first.signal());
    let joined = world.provision(request(DevicePlatform::Ios, true), signal());
    world.eventually(|| world.added().contains(&"box:new1".to_owned()), "the renting host").await;
    first.abort();
    turn().await;
    assert!(cancelled.is_settled(), "cancellation settles after the abort event");
    assert_eq!(code(&cancelled.await.err().unwrap()), Some(DeviceErrorCodeOrGeneric::Cancelled));
    world.boxes.mac_with("new1", FakeMacBoxOptions::default());
    world.boxes.run_devices_step("new1").await.unwrap();
    world.boxes.change("new1", json!({ "state": "ready", "setup": [] }));
    assert_eq!(joined.await.unwrap().id(), "box:new1");
    assert_eq!(world.boxes.started.borrow().len(), 1);
    world.stop().await;
}

/// "a failed rented host with no lease goes at once; idle rented hosts are left to the pool (whatever their state)"
#[rt::test(paused)]
async fn a_failed_rented_host_with_no_lease_goes_at_once_idle_rented_hosts_are_left_to_the_pool() {
    let world = World::new();
    world.boxes.put(record("a", json!({})));
    world.boxes.put(record("f", json!({})));
    world.boxes.mac_with("f", FakeMacBoxOptions { node_version: Some(Some("v20.1.0".to_owned())), ..Default::default() });
    world.start().await;
    world.eventually(|| world.status("box:f") == DeviceHostStatus::Failed, "f failed readiness").await;
    // `a` never connects (unreachable): the pool's idle teardown handles it, not this sweep.
    assert_eq!(world.status("box:a"), DeviceHostStatus::Unreachable);
    advance(60_000).await;
    world.eventually(|| world.destroyed().len() == 1, "the failed host destroyed").await;
    assert_eq!(world.destroyed(), ["f"]);
    let message = world.boxes.destroyed.borrow()[0].message.clone().unwrap();
    assert!(message.contains("Node.js 22 or newer"), "{message}");
    for _ in 0..2 {
        skip(25 * MINUTE);
        advance(60_000).await;
    }
    assert_eq!(world.destroyed(), ["f"]);
    world.stop().await;
}

#[rt::test(paused)]
async fn rents_a_mac_host_refuses_without_approval_then_rents_prepares_and_resolves_it_ready() {
    let world = World::new();
    let boxes = &world.boxes;
    world.start().await;
    let refused = world.provision(request(DevicePlatform::Ios, false), signal());
    turn().await;
    assert!(boxes.started.borrow().is_empty(), "an unapproved request cannot start a rental");
    let refused = refused.await.err().unwrap();
    assert_eq!(code(&refused), Some(DEVICE_ERROR_PLATFORM));
    assert!(refused.message().contains("approval"), "{refused}");

    let progress: Rc<RefCell<Vec<String>>> = Rc::default();
    let steps = progress.clone();
    let on_progress: ProgressFn = Rc::new(move |entry| steps.borrow_mut().push(entry.step));
    let pending = world.provision(DeviceHostProvisionRequest { on_progress: Some(on_progress), ..request(DevicePlatform::Ios, true) }, signal());
    world.eventually(|| world.added().contains(&"box:new1".to_owned()), "the renting host").await;
    let started = boxes.started.borrow().clone();
    let expected = CreateDeviceHostBoxRequest {
        kind: BoxKind::Macos,
        provider: BoxProviderId::Blacksmith,
        size: "6vcpu".to_owned(),
        image: Some("macos-26".to_owned()),
        lifetime_minutes: 240,
        purpose_note: started[0].purpose_note.clone(),
    };
    assert_eq!(started, [expected]);
    let host = world.host("box:new1");
    assert_eq!(host.state().status, DeviceHostStatus::Starting);

    // The box service connects it and runs its `devices` step (the factory's preparer), then marks it ready.
    let mac = boxes.mac_with("new1", FakeMacBoxOptions::default());
    let devices = json!([{ "id": "devices", "label": "Prepare", "state": "running", "startedAt": null, "finishedAt": null, "message": null }]);
    boxes.change("new1", json!({ "setup": devices }));
    boxes.run_devices_step("new1").await.unwrap();
    assert!(mac.log.borrow().iter().any(|line| line == "install-tools"));
    boxes.change("new1", json!({ "state": "ready", "setup": [] }));

    assert_eq!(pending.await.unwrap().id(), host.id());
    assert_eq!(boxes.started.borrow().len(), 1);
    assert_eq!(host.state().status, DeviceHostStatus::Ready);
    assert!(progress.borrow().iter().any(|step| step == "rent-host"));
    assert!(progress.borrow().iter().any(|step| step == "prepare-host"));
    world.stop().await;
}

#[rt::test(paused)]
async fn fails_a_rental_whose_box_is_torn_down() {
    let world = World::new();
    world.start().await;
    let pending = world.provision(request(DevicePlatform::Ios, true), signal());
    world.eventually(|| world.added().contains(&"box:new1".to_owned()), "the renting host").await;
    world.boxes.change("new1", json!({ "state": "destroyed", "stateReason": "Setup failed; the box was torn down." }));
    let error = pending.await.err().unwrap();
    assert!(error.message().contains("Setup failed; the box was torn down"), "{error}");
    world.stop().await;
}

/// "never destroys an idle rented host (the pool does); an own Mac's helpers stop after pool.idleTeardownMinutes"
#[rt::test(paused)]
async fn never_destroys_an_idle_rented_host_an_own_macs_helpers_stop_after_the_pools_idle_teardown_minutes() {
    let world = World::new();
    world.set_settings(|settings| {
        settings.ios.idle_teardown_minutes = 60;
        settings.pool.idle_teardown_minutes = 20;
    });
    world.boxes.put(record("a", json!({})));
    world.boxes.put(own("b", json!({})));
    let own_mac = world.boxes.mac("b");
    world.boxes.mac("a");
    world.start().await;
    let ready = |id: &str| world.status(id) == DeviceHostStatus::Ready;
    world.eventually(|| ready("box:a") && ready("box:b"), "both hosts ready").await;

    *world.context.leases.borrow_mut() = vec![lease("L1", "box:b")];
    advance(60_000).await;
    skip(30 * MINUTE);
    advance(60_000).await;
    assert!(ready("box:b"), "a host with a lease keeps its helpers");

    world.context.leases.borrow_mut().clear();
    advance(60_000).await;
    skip(18 * MINUTE);
    advance(60_000).await;
    assert!(ready("box:b"));
    skip(2 * MINUTE);
    advance(60_000).await;
    assert!(world.destroyed().is_empty(), "the idle rented host is the pool's");
    assert!(world.added().contains(&"box:a".to_owned()));
    // The own Mac is never destroyed: its helpers stop.
    world.eventually(|| world.status("box:b") == DeviceHostStatus::NeedsSetup, "the idle helpers stopped").await;
    assert!(own_mac.hub.borrow().is_none());
    assert!(!own_mac.agent_running.get());
    world.stop().await;
}

/// "a teardown (the plugin off) stops an own Mac's helpers; a shutdown leaves them running"
#[rt::test(paused)]
async fn a_teardown_stops_an_own_macs_helpers_a_shutdown_leaves_them_running() {
    for teardown in [false, true] {
        let world = World::new();
        world.boxes.put(own("b", json!({})));
        let own_mac = world.boxes.mac("b");
        world.start().await;
        world.eventually(|| world.status("box:b") == DeviceHostStatus::Ready, "the Mac ready").await;
        world.factory.stop(DeviceHostFactoryStopOptions { teardown }).await.unwrap();
        assert_eq!((own_mac.hub.borrow().is_none(), own_mac.agent_running.get()), (teardown, !teardown));
    }
}

/// "devices turned off and quickly on again: the new host prepares after the old one stopped, and keeps its hub and agent-device config"
#[rt::test(paused)]
async fn devices_turned_off_and_quickly_on_again_the_new_host_prepares_after_the_old_one_stopped() {
    let world = World::new();
    world.boxes.put(own("b", json!({})));
    let own_mac = world.boxes.mac("b");
    world.start().await;
    world.eventually(|| world.status("box:b") == DeviceHostStatus::Ready, "the Mac ready").await;

    let released: Deferred<()> = Deferred::new();
    own_mac.hold_hub_signal.replace(Some(released.promise()));
    world.boxes.change("b", json!({ "deviceHost": false }));
    world.boxes.change("b", json!({ "deviceHost": true }));
    own_mac.drain().await;
    assert_eq!(own_mac.log.borrow().iter().filter(|line| *line == "probe").count(), 1, "the new host waits");
    released.resolve(());
    world.eventually(|| world.status("box:b") == DeviceHostStatus::Ready, "the new host ready").await;
    own_mac.drain().await;
    assert!(own_mac.hub.borrow().as_ref().is_some_and(|hub| hub.running));
    assert!(own_mac.agent_running.get());
    let config = world.host("box:b").agent_device_config_path().unwrap();
    assert!(rt::fs::read_file_to_string(&config).await.unwrap().contains("daemonAuthToken"));
    world.stop().await;
}

#[rt::test(paused)]
async fn destroys_a_rented_host_on_the_owners_destroy_and_refuses_for_an_own_mac() {
    let world = World::new();
    world.boxes.put(record("a", json!({})));
    world.boxes.put(own("b", json!({})));
    world.boxes.mac("a");
    world.boxes.mac("b");
    world.start().await;
    let (rented, own_mac) = (world.host("box:a"), world.host("box:b"));
    rented.destroy().await.unwrap();
    assert_eq!(world.boxes.destroyed.borrow().iter().map(|entry| (entry.box_id.as_str(), entry.reason)).collect::<Vec<_>>(), [("a", BoxDestroyedReason::Deleted)]);
    let refused = own_mac.destroy().await.unwrap_err();
    assert!(refused.message().contains("never destroyed"), "{refused}");
    world.stop().await;
}
