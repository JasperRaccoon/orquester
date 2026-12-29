//! Port of apps/daemon/src/devices/service.test.ts.
use super::super::test_support::{
    act, close, code_of, factory, ids, local, matches, next_lease, of, open, open_android, open_with, refusal, refused, status,
};
use super::super::testing::{
    FakeActionExecutor, FakeDeviceHost, FakeHostFactory, FakeMachineAccess, FakeMachinePolicy, TestDeviceService, TestDeviceServiceOptions,
    start_test_device_service,
};
use super::*;
use orq_api_5::api_pkg::{MachineCapabilities, MachineVisibility};
use orq_devices_1::devices::errors::unavailable;
use orq_devices_1::devices::host::{DeviceActionImage, DeviceImageMimeType};
use orq_devices_1::devices::store::DeviceStoreOptions;
use orq_devices_2::devices::actions::{DeviceActionLogFields, DeviceActionResult};
use rt::console::silent;
use rt::testing::temp_dir;
use serde_json::json;

const ANDROID: DevicePlatform = DevicePlatform::Android;
const IOS: DevicePlatform = DevicePlatform::Ios;

fn android_on() -> Value {
    json!({ "android": { "enabled": true } })
}
fn ios_on() -> Value {
    json!({ "ios": { "enabled": true } })
}
async fn start(factories: Vec<Rc<dyn DeviceHostFactory>>, settings: Value) -> TestDeviceService {
    start_test_device_service(TestDeviceServiceOptions::new(factories).settings(settings)).await.unwrap()
}
fn never() -> AbortSignal {
    AbortSignal::never()
}
fn of_type(t: &TestDeviceService, kind: DevicesEventType) -> Vec<Value> {
    t.events.borrow().iter().filter(|event| event.r#type == kind).map(|event| event.payload.clone()).collect()
}
fn state_of(t: &TestDeviceService, lease_id: &str) -> Option<DeviceLeaseState> {
    t.service.lease(lease_id).map(|lease| lease.state)
}
fn needs_setup(host: &FakeDeviceHost, check: Value) {
    host.status.replace(status(DeviceHostStatus::NeedsSetup, None));
    host.checks.replace(vec![of(check)]);
}
fn mac(id: &str) -> Rc<FakeDeviceHost> {
    FakeDeviceHost::new(id, DeviceHostKind::Box, &[IOS], "Mac host")
}

/// open → ready lease on the local host; list, release and the events they publish
#[rt::test]
async fn open_list_release_and_their_events() {
    let host = FakeDeviceHost::local();
    let t = start(local(&host), android_on()).await;
    let opened = open(&t, "t1", json!({ "platform": "android", "profile": "pixel-fold" })).await.unwrap();
    assert!(opened.ready);
    assert_eq!(opened.lease.state, DeviceLeaseState::Ready);
    assert_eq!(opened.lease.key.as_deref(), Some("local/dev-1"));
    assert_eq!(opened.lease.name, "Pixel Fold");
    assert_eq!(opened.lease.controller, DeviceController::Agent);
    assert_eq!(host.booted.borrow()[0].profile.id, "pixel-fold");
    let states = of_type(&t, DevicesEventType::Lease);
    assert_eq!(states[0]["lease"]["state"], "starting");
    assert_eq!(states[states.len() - 1]["lease"]["state"], "ready");
    // Persisted.
    t.service.flush().await;
    let stored = fs::read_file_to_string(&rt::path::join(&[&t.dir, "device-leases.json"])).await.unwrap();
    assert_eq!(rt::json::parse(&stored).unwrap()["leases"][0]["state"], "ready");

    let list = t.service.tool_list("t2").unwrap();
    assert_eq!(list.mine, []);
    assert_eq!(list.busy.iter().map(|entry| entry.key.as_deref()).collect::<Vec<_>>(), [Some("local/dev-1")]);
    let platforms: Vec<_> = list.platforms.iter().map(|entry| (entry.platform, entry.enabled, entry.ready)).collect();
    assert_eq!(platforms, [(IOS, false, false), (ANDROID, true, true)]);
    assert!(list.profiles.iter().all(|profile| profile.platform == ANDROID));

    let closed = close(&t, "t1", json!({ "device": "local/dev-1", "shutdown": true })).await.unwrap();
    assert_eq!(closed.lease.state, DeviceLeaseState::Released);
    assert_eq!(host.released.borrow().iter().map(|entry| entry.shutdown).collect::<Vec<_>>(), [true]);
    assert!(of_type(&t, DevicesEventType::LeaseClosed).iter().any(|payload| payload["leaseId"] == opened.lease.id.as_str()));
    assert_eq!(t.service.lease_summaries(None), []);
    t.cleanup().await.unwrap();
}

/// agents see and open only the profiles Settings → Devices offers (as the panel's picker)
#[rt::test]
async fn agents_open_only_the_offered_profiles() {
    let host = FakeDeviceHost::local();
    let t = start(local(&host), json!({ "android": { "enabled": true, "profiles": ["pixel-tablet", "pixel-fold"] } })).await;
    let profiles = t.service.tool_list("t1").unwrap().profiles;
    assert_eq!(profiles.iter().map(|profile| profile.id.as_str()).collect::<Vec<_>>(), ["pixel-tablet", "pixel-fold"]);
    // A disabled profile is refused with the enabled ones and how the owner enables more.
    let refused = refusal(open(&t, "t1", json!({ "platform": "android", "profile": "galaxy-s26" })).await);
    assert_eq!(refused.code, Code::InvalidArgument);
    for offered in ["pixel-tablet", "pixel-fold"] {
        assert!(refused.message.contains(offered));
    }
    assert_eq!(host.booted.borrow().len(), 0);
    // None named: the default (Pixel 9) is off, so the first enabled one.
    let opened = open_android(&t, "t1").await.unwrap();
    assert_eq!(host.booted.borrow()[0].profile.id, "pixel-tablet");
    assert_eq!(opened.lease.name, "Pixel Tablet");
    t.cleanup().await.unwrap();
}

/// limits: the chat's lease cap, a full host, a platform that is off or not set up
#[rt::test]
async fn limits_refuse_with_their_codes() {
    let host = FakeDeviceHost::local();
    host.total.set(2);
    let t = start(local(&host), json!({ "android": { "enabled": true }, "maxLeasesPerChat": 1, "pool": { "capacityWaitSeconds": 0 } })).await;
    open_android(&t, "t1").await.unwrap();
    assert_eq!(code_of(open_android(&t, "t1").await), Some("DEVICE_LEASE_LIMIT"));
    open_android(&t, "t2").await.unwrap();
    assert_eq!(code_of(open_android(&t, "t3").await), Some("DEVICE_CAPACITY"));
    assert_eq!(code_of(open(&t, "t3", json!({ "platform": "ios" })).await), Some("PLATFORM_NOT_READY"));
    let wrong = open(&t, "t3", json!({ "platform": "android", "profile": "iphone-17-pro" })).await;
    assert_eq!(code_of(wrong), Some("INVALID_ARGUMENT"));
    t.cleanup().await.unwrap();

    let broken = FakeDeviceHost::local();
    needs_setup(&broken, json!({ "id": "kvm", "label": "Hardware virtualization", "state": "missing", "detail": null }));
    broken.status.replace(status(DeviceHostStatus::NeedsSetup, Some("KVM missing")));
    let u = start(local(&broken), android_on()).await;
    refused(open_android(&u, "t1").await, "PLATFORM_NOT_READY", "Hardware virtualization");
    u.cleanup().await.unwrap();
}

/// a host the daemon can fix itself is set up first (the setup job is published), then the lease boots
#[rt::test]
async fn a_fixable_host_is_set_up_first() {
    let host = FakeDeviceHost::local();
    needs_setup(&host, json!({ "id": "android-sdk", "label": "Android SDK", "state": "missing", "detail": null, "fixActionId": "install-android-sdk" }));
    let t = start(local(&host), android_on()).await;
    let opened = open_android(&t, "t1").await.unwrap();
    assert_eq!(opened.lease.state, DeviceLeaseState::Ready);
    assert_eq!(*host.ensured.borrow(), [Some(vec!["install-android-sdk".to_owned()])]);
    let job = t.service.setup_job(ANDROID).unwrap();
    assert_eq!(job.state, DeviceSetupJobState::Done);
    assert_eq!(job.percent, Some(100.0));
    t.cleanup().await.unwrap();
}

/// open_device answers starting after its wait while boot and launch continue
#[rt::test]
async fn open_device_answers_starting_after_its_wait() {
    let host = FakeDeviceHost::local();
    let gate: Deferred<()> = Deferred::new();
    let original = host.boot_impl.borrow().clone();
    let held = gate.promise();
    host.boot_impl.replace(Rc::new(move |request, abort| {
        let (held, original) = (held.clone(), original.clone());
        Box::pin(async move {
            held.await;
            original(request, abort).await
        })
    }));
    let t = start(local(&host), android_on()).await;
    let started = next_lease(&t, None, "starting");
    let opening = open(&t, "t1", json!({ "platform": "android", "app": "com.example" }));
    started.await;
    super::super::test_support::immediate().await;
    // The documented open_device wait is nine minutes; the external host boot remains blocked.
    tokio::time::pause();
    rt::time::advance(9 * 60_000).await;
    tokio::time::resume();
    assert!(opening.is_settled());
    let opened = opening.await.unwrap();
    assert!(!opened.ready);
    assert_eq!(opened.lease.state, DeviceLeaseState::Starting);
    assert!(opened.progress.unwrap().contains("Pixel 9"));
    refused(act(&t, "t1", None, json!({ "action": "snapshot" })).await, "UNAVAILABLE", "list_devices");
    let ready = next_lease(&t, None, "ready");
    gate.resolve(());
    ready.await;
    // The boot carried on, and the app is launched once the device is ready.
    super::super::test_support::immediate().await;
    assert_eq!(*t.actions.launches.borrow(), ["com.example"]);
    t.cleanup().await.unwrap();
}

/// a boot that fails reads as its failure, not as a release
#[rt::test]
async fn a_failed_boot_reads_as_its_failure() {
    let host = FakeDeviceHost::local();
    host.boot_impl.replace(Rc::new(|_, _| Box::pin(async { Err(unavailable("Preparing Pixel 9 for first use failed.")) })));
    let t = start(local(&host), android_on()).await;
    refused(open_android(&t, "t1").await, "UNAVAILABLE", "first use failed");
    assert_eq!(t.service.lease_summaries(Some("t1")), []);
    t.cleanup().await.unwrap();
}

/// controller handoff and actions: the user's input takes control, agent input is refused, reads still run
#[rt::test]
async fn the_users_input_takes_control() {
    let host = FakeDeviceHost::local();
    let t = start(local(&host), android_on()).await;
    let lease = open_android(&t, "t1").await.unwrap().lease;
    let tapped = act(&t, "t1", None, json!({ "action": "tap", "x": 10, "y": 20 })).await.unwrap();
    assert_eq!(tapped.entry.actor, DeviceActor::Agent);
    assert!(!of_type(&t, DevicesEventType::Action).is_empty());
    assert_eq!(code_of(act(&t, "t1", None, json!({ "action": "tap" })).await), Some("INVALID_ARGUMENT"));

    let device_param = lease.stream.as_ref().map(|stream| stream.device_param.clone()).unwrap();
    t.service.user_input("local", &device_param);
    assert_eq!(t.service.lease(&lease.id).unwrap().controller, DeviceController::User);
    let before_denied = t.actions.calls.borrow().len();
    let key = lease.key.as_deref();
    let tap_ref = || json!({ "action": "tap", "ref": "@e1" });
    assert_eq!(code_of(act(&t, "t1", key, tap_ref()).await), Some("DEVICE_CONTROLLED_BY_USER"));
    assert_eq!(t.actions.calls.borrow().len(), before_denied, "refused input must never reach a device executor");
    assert_eq!(code_of(act(&t, "t1", key, json!({ "action": "snapshot" })).await), None);
    t.service.set_controller(&lease.id, DeviceController::Agent).unwrap();
    assert_eq!(code_of(act(&t, "t1", key, tap_ref()).await), None);
    let kinds: Vec<DeviceActionKind> = t.service.actions(&lease.id).iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [DeviceActionKind::Tap, DeviceActionKind::Snapshot, DeviceActionKind::Tap]);
    // Another chat cannot reach it.
    assert_eq!(code_of(act(&t, "t2", key, json!({ "action": "snapshot" })).await), Some("DEVICE_NOT_LEASED"));
    t.cleanup().await.unwrap();
}

/// screenshots are kept per lease (deviceRef), served back, and dropped when the chat closes
#[rt::test]
async fn screenshots_are_kept_until_the_chat_closes() {
    let host = FakeDeviceHost::local();
    let t = start(local(&host), android_on()).await;
    let bytes = Bytes::from_static(b"png-bytes");
    let taken = DeviceActionImage { mime_type: DeviceImageMimeType::Png, data: bytes.clone(), width: 1, height: 1 };
    t.actions.result.replace(Rc::new(move |_| {
        let log = DeviceActionLogFields { summary: "Took a screenshot".into(), ..Default::default() };
        Ok(DeviceActionResult { log, image: Some(taken.clone()), ..Default::default() })
    }));
    let lease = open_android(&t, "t1").await.unwrap().lease;
    let shoot = async || act(&t, "t1", None, json!({ "action": "screenshot" })).await.unwrap();
    let kept = async |id: &str| t.service.screenshot(&lease.id, id).await.map(|image| image.data);
    let shot = shoot().await;
    let first = shot.screenshot_id.unwrap();
    assert_eq!(shot.image.unwrap().base64, rt::base64::encode(&bytes));
    assert_eq!(kept(&first).await, Some(bytes.clone()));
    assert_eq!(kept("../../etc").await, None);
    let mut latest = first.clone();
    for _ in 0..20 {
        latest = shoot().await.screenshot_id.unwrap();
    }
    assert_eq!(kept(&first).await, None, "only the most recent twenty screenshots survive");
    close(&t, "t1", json!({})).await.unwrap();
    assert_eq!(kept(&latest).await, Some(bytes), "chat thumbnails outlive their released lease");
    t.service.release_thread("t1").await;
    assert_eq!(t.service.lease_summaries(None), []);
    assert_eq!(kept(&latest).await, None);
    t.cleanup().await.unwrap();
}

/// a screenshot still being taken or written when its chat closes is not kept
#[rt::test]
async fn a_screenshot_finishing_as_its_chat_closes_is_not_kept() {
    let gone = Rc::new(Cell::new(false));
    let closed = gone.clone();
    let options = TestDeviceServiceOptions::new(local(&FakeDeviceHost::local()))
        .settings(android_on())
        .deps(move |deps| deps.thread_exists = Some(Rc::new(move |_| !closed.get())));
    let t = start_test_device_service(options).await.unwrap();
    let data = Bytes::from_static(b"png-bytes");
    let dir = temp_dir("orq-devices-shots-");
    let shots = DeviceScreenshots::new(dir.join("shots"), Some(silent()));
    let image = DeviceScreenshotImage { mime_type: DeviceImageMimeType::Png, data: data.clone() };
    let (saved, ()) = tokio::join!(shots.save("t1", "lease", image), shots.forget_thread("t1"));
    assert_eq!(shots.read("lease", &saved.unwrap().unwrap()).await, None);

    t.actions.result.replace(Rc::new(move |_| {
        gone.set(true);
        let log = DeviceActionLogFields { summary: "Took a screenshot".into(), ..Default::default() };
        let image = DeviceActionImage { mime_type: DeviceImageMimeType::Png, data: data.clone(), width: 1, height: 1 };
        Ok(DeviceActionResult { log, image: Some(image), ..Default::default() })
    }));
    open_android(&t, "t1").await.unwrap();
    assert_eq!(act(&t, "t1", None, json!({ "action": "screenshot" })).await.unwrap().screenshot_id, None);
    t.cleanup().await.unwrap();
}

/// device_install reads only inside the chat's project
#[rt::test]
async fn device_install_reads_only_inside_the_project() {
    let project = temp_dir("orq-devices-project-");
    let apk = project.write("build/app.apk", "apk");
    let outside = temp_dir("orq-devices-outside-");
    let private = outside.write("outside.apk", "private");
    let escape = project.join("build/escape.apk");
    fs::sync::symlink(&private, &escape).unwrap();
    let host = FakeDeviceHost::local();
    let root = project.path().to_owned();
    let options = TestDeviceServiceOptions::new(local(&host))
        .settings(android_on())
        .deps(move |deps| deps.thread_project = Some(Rc::new(move |_| Some(root.clone()))));
    let t = start_test_device_service(options).await.unwrap();
    open_android(&t, "t1").await.unwrap();
    let install = async |path: &str| t.service.tool_install("t1", of(json!({ "path": path })), &never()).await;
    assert_eq!(install(&apk).await.unwrap().app_id.as_deref(), Some("com.example.app"));
    assert_eq!(*t.actions.installs.borrow(), [apk]);
    for path in [private, escape] {
        refused(install(&path).await, "INVALID_ARGUMENT", "inside this chat's project");
    }
    assert_eq!(t.actions.installs.borrow().len(), 1, "rejected paths must not reach the executor");
    assert_eq!(code_of(install(&project.join("missing.apk")).await), Some("INVALID_ARGUMENT"));
    t.cleanup().await.unwrap();
}

/// an action or install that ends after its lease was released answers with the lease as it was, and keeps no log
#[rt::test]
async fn a_call_that_outlives_its_lease_answers_with_it_and_keeps_no_log() {
    let project = temp_dir("orq-devices-project-");
    let apk = project.write("app.apk", "apk");
    let host = FakeDeviceHost::local();
    // The lease the owner releases while the next call runs.
    let releasing: Rc<RefCell<Option<(Rc<DeviceService>, String)>>> = Rc::default();
    let pending = releasing.clone();
    let release = move || {
        if let Some((service, lease_id)) = pending.take() {
            rt::spawn(async move { service.release_lease(&lease_id, DeviceLeaseCloseReason::User, ReleaseLeaseOptions::default()).await }).detach();
        }
    };
    let (root, mid_install) = (project.path().to_owned(), release.clone());
    let options = TestDeviceServiceOptions::new(local(&host)).settings(android_on()).deps(move |deps| {
        deps.thread_project = Some(Rc::new(move |_| {
            mid_install();
            Some(root.clone())
        }));
    });
    let t = start_test_device_service(options).await.unwrap();
    t.actions.result.replace(Rc::new(move |_| {
        release();
        Ok(DeviceActionResult { log: DeviceActionLogFields { summary: "Took a snapshot".into(), ..Default::default() }, ..Default::default() })
    }));
    let open_then_release_mid_call = async || {
        let lease = open_android(&t, "t1").await.unwrap().lease;
        releasing.replace(Some((t.service.clone(), lease.id.clone())));
        lease
    };

    let acted = open_then_release_mid_call().await;
    let result = act(&t, "t1", None, json!({ "action": "snapshot" })).await.unwrap();
    assert_eq!(t.service.lease(&acted.id), None);
    assert_eq!((result.lease.id, result.lease.key, result.entry.summary.as_str()), (acted.id.clone(), acted.key, "Took a snapshot"));
    assert_eq!(t.service.actions(&acted.id), []);

    let installing = open_then_release_mid_call().await;
    let installed = t.service.tool_install("t1", of(json!({ "path": apk })), &never()).await.unwrap();
    assert_eq!(t.service.lease(&installing.id), None);
    assert_eq!((installed.lease.id, installed.app_id.as_deref()), (installing.id.clone(), Some("com.example.app")));
    assert_eq!(t.service.actions(&installing.id), []);
    t.cleanup().await.unwrap();
}

/// the toolset switch, the idle sweep, and a host going away
#[rt::test]
async fn the_toolset_switch_the_idle_sweep_and_a_host_going_away() {
    let host = FakeDeviceHost::local();
    let hosts = factory(DeviceHostKind::Local, ANDROID, &[&host]);
    let now = Rc::new(Cell::new(rt::date::parse_ms("2026-10-27T10:00:00.000Z").unwrap()));
    let clock = now.clone();
    let options = TestDeviceServiceOptions::new(vec![hosts.clone()])
        .settings(android_on())
        .deps(move |deps| deps.now = Some(Rc::new(move || clock.get())));
    let t = start_test_device_service(options).await.unwrap();
    assert!(t.service.tools_available());
    let changes = Rc::new(Cell::new(0));
    let counting = changes.clone();
    t.service.events.on(move |()| counting.set(counting.get() + 1));
    let agents = async |enabled: bool| t.service.update_settings(&of(json!({ "agents": { "enabled": enabled } }))).await.unwrap();
    agents(false).await;
    assert!(!t.service.tools_available());
    assert_eq!(changes.get(), 1);
    assert_eq!(code_of(open_android(&t, "t1").await), Some("DEVICES_DISABLED"));
    agents(true).await;

    let a = open_android(&t, "t1").await.unwrap().lease;
    let b = open_android(&t, "t2").await.unwrap().lease;
    now.set(now.get() + 30 * 60_000);
    t.service.viewer_active(&b.id);
    now.set(now.get() + 40 * 60_000);
    t.service.sweep_idle().await;
    assert_eq!(ids(&t.service.lease_summaries(None)), [b.id.as_str()]);
    assert_ne!(a.id, b.id);

    // The host goes: its leases are lost, and the agent hears DEVICE_LOST.
    let ctx = hosts.ctx.borrow().clone().unwrap();
    ctx.remove_host("local");
    assert_eq!(state_of(&t, &b.id), Some(DeviceLeaseState::Lost));
    refused(act(&t, "t2", None, json!({ "action": "snapshot" })).await, "DEVICE_LOST", "open_device");
    assert_eq!(code_of(act(&t, "t2", Some(&b.id), json!({ "action": "snapshot" })).await), Some("DEVICE_LOST"));
    t.cleanup().await.unwrap();
}

/// a host that goes away while a device boots: the boot is aborted, its lease stays lost and a device that came up anyway is handed back
#[rt::test]
async fn a_host_that_goes_away_during_a_boot_loses_its_lease() {
    let host = FakeDeviceHost::local();
    let hosts = factory(DeviceHostKind::Local, ANDROID, &[&host]);
    let t = start(vec![hosts.clone()], android_on()).await;
    let ctx = hosts.ctx.borrow().clone().unwrap();
    let original = host.boot_impl.borrow().clone();
    for finish in ["boots", "fails"] {
        // The boot in flight ends once the service aborts it.
        let original = original.clone();
        host.boot_impl.replace(Rc::new(move |request, abort| {
            let original = original.clone();
            Box::pin(async move {
                abort.wait().await;
                if finish == "boots" { original(request, abort).await } else { Err(rt::Error::new("aborted")) }
            })
        }));
        let request = OpenLeaseRequest::new("t1", ANDROID, DeviceActor::User, true);
        let opening = t.service.begin_open(request, &never(), OpenWait::default()).await.unwrap();
        ctx.remove_host("local");
        refused(opening.done.await, "DEVICE_LOST", "Its host is gone");
        assert_eq!(state_of(&t, &opening.lease.id), Some(DeviceLeaseState::Lost), "{finish}");
        assert_eq!(host.released.borrow().iter().map(|entry| entry.lease.device_id.as_deref().unwrap_or_default().to_owned()).collect::<Vec<_>>(), ["dev-1"]);
        ctx.add_host(host.clone());
    }
    t.cleanup().await.unwrap();
}

/// start: a lease whose boot a restart interrupted is lost; releasing it reaches the host; one of a closed chat is released, and the screenshots of closed chats go
#[rt::test]
async fn a_restart_loses_interrupted_boots_and_releases_closed_chats() {
    let dir = temp_dir("orq-devices-restart-");
    let base = |id: &str, thread: &str, device: Option<&str>, state: &str| {
        json!({
            "hostId": "local", "platform": "android", "profile": "pixel-9", "name": "Pixel 9", "osVersion": "Android 15", "controller": "agent",
            "openedBy": "agent", "createdAt": "2026-10-27T10:00:00.000Z", "lastUsedAt": "2026-10-27T10:00:00.000Z",
            "id": id, "threadId": thread, "deviceId": device, "state": state
        })
    };
    let leases = [base("s", "open", None, "starting"), base("r", "open", Some("emulator-1"), "ready"), base("c", "closed", Some("emulator-2"), "ready")];
    dir.write("device-leases.json", rt::json::stringify(&json!({ "version": 1, "leases": leases })));
    dir.write("shots/c/thread", "closed");
    dir.write("shots/c/shot.png", "png-bytes");
    // Chats whose leases all ended earlier: one still open, one gone.
    for (lease, thread) in [("kept", "open"), ("orphan", "closed")] {
        dir.write(&format!("shots/{lease}/thread"), thread);
        dir.write(&format!("shots/{lease}/shot.png"), "png-bytes");
    }
    let host = FakeDeviceHost::local();
    let store = |name: &str| DeviceStoreOptions { file: dir.join(name), logger: Some(silent()) };
    let mut deps = DeviceServiceDeps::new(
        DeviceSettingsStore::new(store("devices.json")),
        DeviceLeaseStore::new(store("device-leases.json")),
        local(&host),
        FakeActionExecutor::new(),
        DeviceScreenshots::new(dir.join("shots"), Some(silent())),
        Rc::new(|_, _| {}),
    );
    deps.thread_exists = Some(Rc::new(|id| id != "closed"));
    deps.logger = Some(silent());
    deps.idle_timer = Some(false);
    let service = DeviceService::new(deps);
    service.start().await.unwrap();
    let leases: Vec<_> = service.lease_summaries(None).into_iter().map(|lease| (lease.id, lease.state)).collect();
    assert_eq!(leases, [("s".to_owned(), DeviceLeaseState::Lost), ("r".to_owned(), DeviceLeaseState::Ready)]);
    let released = || host.released.borrow().iter().map(|entry| entry.lease.id.clone()).collect::<Vec<_>>();
    assert_eq!(released(), ["c"]);
    for lease in ["c", "orphan"] {
        assert_eq!(service.screenshot(lease, "shot").await, None, "{lease}");
    }
    assert!(service.screenshot("kept", "shot").await.is_some());
    // Its device id was never stored: the host still hands back what the interrupted boot left.
    service.release_lease("s", DeviceLeaseCloseReason::User, ReleaseLeaseOptions::default()).await;
    assert_eq!(released(), ["c", "s"]);
    service.stop(DeviceServiceStopOptions::default()).await.unwrap();
}

/// a host whose link drops suspends its ready leases; they resume when it is ready again
#[rt::test]
async fn a_dropped_link_suspends_leases_until_the_host_is_back() {
    let host = mac("box:mac1");
    let t = start(vec![factory(DeviceHostKind::Box, IOS, &[&host])], ios_on()).await;
    let opened = open(&t, "t1", json!({ "platform": "ios" })).await.unwrap().lease;
    assert_eq!(opened.state, DeviceLeaseState::Ready);
    host.status.replace(status(DeviceHostStatus::Unreachable, Some("Reconnecting to the host…")));
    host.changed();
    assert_eq!(state_of(&t, &opened.id), Some(DeviceLeaseState::Suspended));
    assert_eq!(code_of(act(&t, "t1", None, json!({ "action": "snapshot" })).await), Some("UNAVAILABLE"));
    host.status.replace(status(DeviceHostStatus::Ready, None));
    host.changed();
    assert_eq!(state_of(&t, &opened.id), Some(DeviceLeaseState::Ready));
    t.cleanup().await.unwrap();
}

/// a lease waiting for a starting host sits through its progress lines and goes on when it is ready
#[rt::test]
async fn a_lease_waits_for_a_starting_host() {
    let host = mac("box:mac1");
    host.status.replace(status(DeviceHostStatus::Starting, Some("Preparing: installing the device tools…")));
    let t = start(vec![factory(DeviceHostKind::Box, IOS, &[&host])], ios_on()).await;
    let service = t.service.clone();
    let request = OpenLeaseRequest::new("t1", IOS, DeviceActor::User, true);
    let opening = rt::spawn(async move { service.begin_open(request, &never(), OpenWait::default()).await?.done.await });
    // More progress lines than placement has rounds: none of them is a new status.
    for i in 0..10 {
        super::super::test_support::immediate().await;
        host.status.replace(status(DeviceHostStatus::Starting, Some(&format!("Preparing: step {i}"))));
        host.changed();
    }
    assert!(!opening.is_settled());
    host.status.replace(status(DeviceHostStatus::Ready, None));
    host.changed();
    let lease = opening.await.unwrap();
    assert_eq!(lease.state, DeviceLeaseState::Ready);
    assert_eq!(lease.host_id, "box:mac1");
    t.cleanup().await.unwrap();
}

fn mac_rentals() -> Rc<FakeHostFactory> {
    FakeHostFactory::with_rentable(DeviceHostKind::Box, &[IOS], Vec::new(), || mac("box:m1"))
}
fn mac_quote() -> Value {
    json!({
        "platform": "ios", "provider": "blacksmith", "providerLabel": "Blacksmith", "size": "6vcpu", "sizeLabel": "6 vCPU macOS", "hourlyUsd": 4.8,
        "lifetimeMinutes": 240, "needsApproval": true
    })
}
fn rentable(t: &TestDeviceService) -> Vec<DevicePlatform> {
    t.service.snapshot().pool.unwrap().rentable.unwrap()
}

/// a Mac rental is promised only while one can be rented: a provider that quotes, and placement that may rent
#[rt::test]
async fn a_mac_rental_is_promised_only_while_one_can_be_rented() {
    let rentals = mac_rentals();
    let t = start(vec![rentals.clone()], ios_on()).await;
    let ios = || {
        let entry = t.service.tool_list("t1").unwrap().platforms.into_iter().find(|entry| entry.platform == IOS).unwrap();
        (entry.ready, entry.detail.unwrap_or_default())
    };
    let (ready, detail) = ios();
    assert!(!ready);
    matches(&detail, "can be rented");
    assert!(!detail.contains("rents one"));
    assert_eq!(rentable(&t), []);

    rentals.quote.replace(Some(of(mac_quote())));
    matches(&ios().1, "rents one");
    assert_eq!(rentable(&t), [IOS]);

    t.service.update_settings(&of(json!({ "pool": { "placement": "local-only" } }))).await.unwrap();
    assert!(!ios().1.contains("rents one"));
    assert_eq!(rentable(&t), []);
    t.cleanup().await.unwrap();
}

const NOTICE: &str = "Research — real iOS in a VM";
fn research_host() -> Rc<FakeDeviceHost> {
    let host = FakeDeviceHost::new("vphone:b1", DeviceHostKind::Byo, &[IOS], "Studio Mac");
    host.research_notice.replace(Some(NOTICE.to_owned()));
    host
}
fn unbuilt_research_host() -> Rc<FakeDeviceHost> {
    let host = research_host();
    needs_setup(&host, json!({ "id": "template", "label": "Template", "state": "missing", "detail": null, "fixActionId": "vphone-template" }));
    host
}
fn mac_and_research(mac: &Rc<FakeDeviceHost>, research: &Rc<FakeDeviceHost>) -> Vec<Rc<dyn DeviceHostFactory>> {
    vec![factory(DeviceHostKind::Box, IOS, &[mac]), factory(DeviceHostKind::Byo, IOS, &[research])]
}
fn template() -> Option<Vec<String>> {
    Some(vec!["vphone-template".to_owned()])
}

/// a research host neither makes its platform ready nor takes a setup that did not name it
#[rt::test]
async fn a_research_host_says_nothing_about_its_platform() {
    let t = start(vec![factory(DeviceHostKind::Byo, IOS, &[&research_host()])], ios_on()).await;
    let list = t.service.tool_list("t1").unwrap();
    assert!(!list.platforms.iter().find(|entry| entry.platform == IOS).unwrap().ready);
    refused(t.service.start_setup(IOS, None, None), "PLATFORM_NOT_READY", "");
    t.cleanup().await.unwrap();
}

/// a setup names its host: the research host runs its own fix, and an unknown host is refused
#[rt::test]
async fn a_setup_names_its_host() {
    let (mac, research) = (mac("box:m1"), unbuilt_research_host());
    let t = start(mac_and_research(&mac, &research), ios_on()).await;
    refused(t.service.start_setup(IOS, None, Some("vphone:nope")), "HOST_NOT_FOUND", "");
    let job = t.service.start_setup(IOS, template().as_deref(), Some("vphone:b1")).unwrap();
    assert_eq!(job.host_id, "vphone:b1");
    assert_eq!(*research.ensured.borrow(), [template()]);
    assert_eq!(*mac.ensured.borrow(), []);
    t.cleanup().await.unwrap();
}

/// an agent names a host to open on: any visible host of the platform; a research host only once ready
#[rt::test]
async fn an_agent_names_the_host_to_open_on() {
    let (mac, research) = (mac("box:m1"), unbuilt_research_host());
    let t = start(mac_and_research(&mac, &research), ios_on()).await;
    let on_mac = open(&t, "t1", json!({ "platform": "ios", "hostId": "box:m1" })).await.unwrap();
    assert_eq!(on_mac.lease.host_id, "box:m1");
    assert_eq!(on_mac.notice, None);
    let wrong = open(&t, "t1", json!({ "platform": "android", "hostId": "box:m1" })).await;
    assert_eq!(code_of(wrong), Some("INVALID_ARGUMENT"));
    close(&t, "t1", json!({ "device": on_mac.lease.id })).await.unwrap();
    let on_research = || open(&t, "t1", json!({ "platform": "ios", "hostId": "vphone:b1" }));
    assert_eq!(code_of(on_research().await), Some("PLATFORM_NOT_READY"));
    assert_eq!(*research.ensured.borrow(), [], "an agent's open never starts the template build");

    research.status.replace(status(DeviceHostStatus::Ready, None));
    research.checks.replace(Vec::new());
    research.changed();
    let opened = on_research().await.unwrap();
    assert_eq!(opened.lease.host_id, "vphone:b1");
    assert_eq!(opened.notice.as_deref(), Some(NOTICE));
    t.cleanup().await.unwrap();
}

/// a research host's long setup leaves the platform's own setup alone
#[rt::test]
async fn a_research_setup_leaves_the_platforms_own_alone() {
    let (mac, research) = (mac("box:m1"), unbuilt_research_host());
    needs_setup(&mac, json!({ "id": "simctl", "label": "Simulators", "state": "missing", "detail": null, "fixActionId": "install-simulators" }));
    let built: Deferred<()> = Deferred::new();
    let building = built.promise();
    research.ensure_impl.replace(Rc::new(move |_| {
        let building = building.clone();
        Box::pin(async move {
            building.await;
            Ok(())
        })
    }));
    let t = start(mac_and_research(&mac, &research), ios_on()).await;
    let on_research = || t.service.start_setup(IOS, template().as_deref(), Some("vphone:b1")).unwrap();
    assert_eq!(on_research().state, DeviceSetupJobState::Running);
    assert_eq!(t.service.start_setup(IOS, None, None).unwrap().host_id, "box:m1");
    assert_eq!(on_research().host_id, "vphone:b1", "asked again, it joins its own job");
    assert_eq!(*research.ensured.borrow(), [template()]);
    built.resolve(());
    t.cleanup().await.unwrap();
}

/// a rental the pool's caps would refuse is not promised
#[rt::test]
async fn a_rental_over_the_caps_is_not_promised() {
    let rentals = mac_rentals();
    rentals.quote.replace(Some(of(mac_quote())));
    let t = start(vec![rentals], ios_on()).await;
    assert_eq!(rentable(&t), [IOS]);
    t.service.update_settings(&of(json!({ "pool": { "maxHourlyUsd": 1 } }))).await.unwrap();
    assert_eq!(rentable(&t), []);
    t.cleanup().await.unwrap();
}

/// a Hidden machine's host is never listed, placed on or opened by id; once visible, it is preferred over a rental
#[rt::test]
async fn a_hidden_machines_host_does_not_exist_for_devices() {
    let access = FakeMachineAccess::new();
    let policy = |visibility: MachineVisibility, capabilities: Option<MachineCapabilities>| {
        access.set("jasper", FakeMachinePolicy { machine_id: Some("ts:jasper-node".into()), visibility, capabilities });
    };
    policy(MachineVisibility::Hidden, None);
    let jasper = FakeDeviceHost::new("box:jasper", DeviceHostKind::Byo, &[ANDROID], "jasper (your Linux machine)");
    let on_box = |id: &str, provider: &str, hourly: f64| {
        json!({ "boxId": id, "provider": provider, "hourlyUsd": hourly, "startedAt": "2026-11-22T00:00:00.000Z", "deadlineAt": null })
    };
    jasper.box_info.replace(Some(of(on_box("jasper", "byo", 0.0))));
    let rented = FakeDeviceHost::new("box:rented", DeviceHostKind::Box, &[ANDROID], "Android host (Blacksmith, 16 vCPU)");
    rented.box_info.replace(Some(of(on_box("rented", "blacksmith", 1.92))));
    let machines = access.clone();
    let options = TestDeviceServiceOptions::new(vec![factory(DeviceHostKind::Box, ANDROID, &[&jasper, &rented])])
        .settings(json!({ "android": { "enabled": true }, "pool": { "placement": "pool-only" } }))
        .deps(move |deps| deps.machine_access = Some(machines));
    let t = start_test_device_service(options).await.unwrap();
    let hosts = t.service.tool_list("t1").unwrap().hosts;
    assert_eq!(hosts.iter().map(|host| host.id.as_str()).collect::<Vec<_>>(), ["box:rented"]);
    let named = |thread: &str, host_id: &str| open_with(&t, thread, json!({ "platform": "android", "hostId": host_id }), &never());
    // Named, it answers exactly like an id that names no host.
    let hidden = refusal(named("t1", "box:jasper").await);
    let unknown = refusal(named("t1", "box:nothing").await);
    assert_eq!(hidden.code, Code::HostNotFound);
    assert_eq!(hidden.message.replacen("box:jasper", "<id>", 1), unknown.message.replacen("box:nothing", "<id>", 1));
    assert_eq!(open_android(&t, "t1").await.unwrap().lease.host_id, "box:rented");
    assert_eq!(jasper.booted.borrow().len(), 0);

    policy(MachineVisibility::Free, None);
    access.changed();
    let hosts = t.service.tool_list("t2").unwrap().hosts;
    let summary = hosts.iter().find(|host| host.id == "box:jasper").unwrap();
    assert_eq!(summary.machine_id.as_deref(), Some("ts:jasper-node"));
    assert_eq!(open_android(&t, "t2").await.unwrap().lease.host_id, "box:jasper");
    assert_eq!(named("t3", "box:jasper").await.unwrap().lease.host_id, "box:jasper");

    // "Device simulators" off behaves like Hidden for devices.
    policy(MachineVisibility::Free, Some(MachineCapabilities { devices: false, commands: true, chats: true }));
    access.changed();
    assert_eq!(code_of(named("t4", "box:jasper").await), Some("HOST_NOT_FOUND"));
    t.cleanup().await.unwrap();
}

/// Not in the TS suite: a host that is ready at once, or boots at once, still answers and publishes the running job and the `starting`
/// lease first.
#[rt::test]
async fn an_immediate_host_still_answers_running_and_starting_first() {
    let host = FakeDeviceHost::local();
    needs_setup(&host, json!({ "id": "android-sdk", "label": "Android SDK", "state": "missing", "detail": null, "fixActionId": "install-android-sdk" }));
    let t = start(local(&host), android_on()).await;
    let done = t.next_event(|kind, payload| kind == DevicesEventType::Setup && payload["job"]["state"] == "done");
    let job = t.service.start_setup(ANDROID, None, None).unwrap();
    assert_eq!((job.state, job.finished_at), (DeviceSetupJobState::Running, None));
    done.await;
    let states: Vec<Value> = of_type(&t, DevicesEventType::Setup).iter().map(|payload| payload["job"]["state"].clone()).collect();
    assert_eq!(states, ["running", "running", "done"], "the check's progress, the job, its end");

    let ready = next_lease(&t, None, "ready");
    let lease = t.service.open_queued(OpenLeaseRequest::new("t1", ANDROID, DeviceActor::User, true)).await.unwrap();
    assert_eq!(lease.state, DeviceLeaseState::Starting);
    assert_eq!(lease.progress.unwrap().label, "Starting Pixel 9");
    ready.await;
    t.cleanup().await.unwrap();
}

/// Not in the TS suite: handing control to who has it already, with nothing else new, writes and publishes nothing.
#[rt::test]
async fn an_unchanged_controller_publishes_nothing() {
    let host = FakeDeviceHost::local();
    let now = Rc::new(Cell::new(rt::date::parse_ms("2026-10-27T10:00:00.000Z").unwrap()));
    let clock = now.clone();
    let options = TestDeviceServiceOptions::new(local(&host)).settings(android_on()).deps(move |deps| deps.now = Some(Rc::new(move || clock.get())));
    let t = start_test_device_service(options).await.unwrap();
    let lease = open_android(&t, "t1").await.unwrap().lease;
    let published = || of_type(&t, DevicesEventType::Lease).len();
    let before = published();
    let same = t.service.set_controller(&lease.id, DeviceController::Agent).unwrap();
    assert_eq!(same.controller, DeviceController::Agent);
    assert_eq!(published(), before);
    now.set(now.get() + 1);
    t.service.set_controller(&lease.id, DeviceController::Agent).unwrap();
    assert_eq!(published(), before + 1);
    t.cleanup().await.unwrap();
}

/// Not in the TS suite: a change event only starts the device check; the lease is lost after it, not within it.
#[rt::test]
async fn a_change_event_loses_a_vanished_device_after_it() {
    let host = FakeDeviceHost::local();
    let t = start(local(&host), android_on()).await;
    let lease = open_android(&t, "t1").await.unwrap().lease;
    host.running.borrow_mut().clear();
    let gone = next_lease(&t, Some(&lease.id), "lost");
    host.changed();
    assert_eq!(state_of(&t, &lease.id), Some(DeviceLeaseState::Ready));
    gone.await;
    assert_eq!(state_of(&t, &lease.id), Some(DeviceLeaseState::Lost));
    t.cleanup().await.unwrap();
}
