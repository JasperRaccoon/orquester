//! Port of apps/daemon/src/devices/hosts/box/android-host.test.ts.
use super::*;
use orq_api_5::api_pkg::{
    BoxSizeOffer, DEFAULT_DEVICES_SETTINGS, DeviceHostAccel, DeviceHostStreamInfo, DeviceReadinessState, DeviceStreamInfo, DeviceStreamKind,
    DevicesSettings, device_profile,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions};
use orq_boxes_client_1::boxes::client::mux::disconnected_error;
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::executor::local_executor;
use orq_devices_1::devices::android::procs::{is_process_alive, wait_for_exit};
use orq_devices_1::devices::errors::DeviceError;
use orq_devices_1::devices::host::{DeviceBootRequest, DeviceBootResult, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions};
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolStatus, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::android_rental_spec;
use orq_devices_hosts_1::devices::hosts::r#box::android_testing::{
    FakeBoxFfmpeg, FakeBoxKvm, FakeCacheAvds, FakeLinuxBox, FakeLinuxBoxOptions, IsolatedDeviceBoxProvider, create_fake_linux_box,
};
use orq_devices_hosts_1::devices::hosts::r#box::rental::DeviceHostRentalSpec;
use rt::abort::AbortController;
use rt::console::silent;
use rt::fetch::{RequestInit, fetch};
use rt::fs::{self, sync};
use rt::json;
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const GIB: i64 = 1024 * 1024 * 1024;

/// The agent-device CLI "installed" on this machine.
struct LocalCli(String);
#[async_trait(?Send)]
impl DeviceToolchain for LocalCli {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        unreachable!()
    }
    async fn ensure_tool(&self, _: DeviceToolName, _: &AbortSignal, _: Option<ProgressFn>) -> rt::Result<String> {
        unreachable!()
    }
    fn tool_bin(&self, _: DeviceToolName) -> Option<String> {
        Some(self.0.clone())
    }
    async fn android_status(&self, _: &[String]) -> rt::Result<AndroidSdkStatus> {
        unreachable!()
    }
}

fn pixel_9() -> DeviceProfile {
    device_profile("pixel-9").unwrap().clone()
}

fn linux_record(overrides: Value) -> Rc<StoredBox> {
    let mut record = json!({
        "id": "linux-box",
        "purpose": "device-host",
        "kind": "linux",
        "provider": "blacksmith",
        "region": "blacksmith",
        "size": "16vcpu",
        "sizeLabel": "16 vCPU x64 · 64 GB",
        "name": "orq-linux-box",
        "os": "linux",
        "kvm": true,
        "hourlyUsd": 1.92,
        "createdAt": "2026-10-27T10:00:00.000Z",
        "readyAt": "2026-10-27T10:00:00.000Z",
        "state": "ready"
    });
    for (key, value) in overrides.as_object().unwrap() {
        if value.is_null() {
            record.as_object_mut().unwrap().shift_remove(key);
        } else {
            record[key] = value.clone();
        }
    }
    Rc::new(json::from_value(record).unwrap())
}

fn lease(id: &str) -> StoredDeviceLease {
    json::from_value(json!({
        "id": id,
        "threadId": "t",
        "hostId": "box:linux-box",
        "deviceId": null,
        "platform": "android",
        "profile": "pixel-9",
        "name": "Pixel 9",
        "osVersion": "Android 15",
        "state": "ready",
        "controller": "agent",
        "openedBy": "agent",
        "createdAt": "a",
        "lastUsedAt": "b"
    }))
    .unwrap()
}

/// A fake box, whatever a failed test leaves running in it included: it goes when dropped.
struct Fake(FakeLinuxBox);
impl Deref for Fake {
    type Target = FakeLinuxBox;
    fn deref(&self) -> &FakeLinuxBox {
        &self.0
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::process::Command::new("pkill").args(["-f", &self.0.root]).status();
        let _ = std::fs::remove_dir_all(rt::path::dirname(&self.0.root));
    }
}
async fn fake_box(options: FakeLinuxBoxOptions) -> Fake {
    Fake(create_fake_linux_box(options).await.unwrap())
}

struct Harness {
    r#box: Fake,
    app_dir: TempDir,
    leases: Rc<RefCell<Vec<StoredDeviceLease>>>,
    settings: Rc<RefCell<DevicesSettings>>,
    record: Rc<StoredBox>,
    cli: String,
}
impl Harness {
    fn make(&self, kind: DeviceHostKind) -> Rc<BoxAndroidHost> {
        let (record, connection, settings, leases) = (self.record.clone(), self.link(), self.settings.clone(), self.leases.clone());
        BoxAndroidHost::new(BoxAndroidHostDeps {
            base: BoxAndroidHostBaseDeps {
                box_id: "linux-box".to_owned(),
                label: "Android host (Blacksmith, 16 vCPU x64)".to_owned(),
                app_dir: self.app_dir.path().to_owned(),
                toolchain: Some(Rc::new(LocalCli(self.cli.clone()))),
                record: Rc::new(move || Some(record.clone())),
                connection: Rc::new(move || Some(connection.clone())),
                settings: Rc::new(move || settings.borrow().clone()),
                active_leases: Rc::new(move || leases.borrow().clone()),
                logger: silent(),
                direct_gate: None,
                predecessor: None,
            },
            kind,
            destroy_box: None,
            os: None,
            host_id: None,
            sibling_load: None,
        })
    }
    fn link(&self) -> Rc<dyn BoxConnection> {
        self.r#box.connection.clone()
    }
    async fn prepare(&self, host: &BoxAndroidHost) -> rt::Result<()> {
        host.prepare(self.link(), &signal(), None).await
    }
    /// Leases a fresh device; the lease names it afterwards.
    async fn boot(&self, host: &BoxAndroidHost, id: &str) -> DeviceBootResult {
        self.leases.borrow_mut().push(lease(id));
        let booted = host.boot(request(id), &signal(), None).await.unwrap();
        self.leases.borrow_mut().iter_mut().find(|lease| lease.id == id).unwrap().device_id = Some(booted.device_id.clone());
        booted
    }
    async fn pid_of(&self, serial: &str) -> i64 {
        let port = serial.strip_prefix("emulator-").unwrap();
        fs::read_file_to_string(&join(&[&self.r#box.root, &format!("emu-{port}.pid")])).await.unwrap().trim().parse().unwrap()
    }
}

async fn harness(options: FakeLinuxBoxOptions, record: Value) -> Harness {
    let provider = if record["provider"] == "byo" { IsolatedDeviceBoxProvider::Byo } else { IsolatedDeviceBoxProvider::Blacksmith };
    let r#box = fake_box(FakeLinuxBoxOptions { provider: Some(provider), ..options }).await;
    let app_dir = temp_dir("orq-android-box-app-");
    let cli = app_dir.write("agent-device.mjs", "");
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    settings.android.enabled = true;
    settings.android.profiles = vec!["pixel-9".to_owned()];
    Harness { r#box, app_dir, leases: Rc::default(), settings: Rc::new(RefCell::new(settings)), record: linux_record(record), cli }
}

fn own_machine() -> Value {
    json!({ "provider": "byo", "purpose": "machine" })
}

fn signal() -> AbortSignal {
    AbortSignal::timeout(60_000)
}

fn request(lease_id: &str) -> DeviceBootRequest {
    DeviceBootRequest { lease_id: lease_id.to_owned(), profile: pixel_9(), device_id: None, fresh: true }
}

fn used_and_total(host: &BoxAndroidHost) -> (i64, i64) {
    let capacity = host.capacity();
    (capacity.used, capacity.total)
}

/// prepares a box the device caches restored: nothing installed, hub and agent-device forwarded, the token in no argv or env
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn prepares_a_restored_box() {
    let h = harness(FakeLinuxBoxOptions { mem_available_bytes: Some(4 * GIB), ..Default::default() }, json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    let steps: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = steps.clone();
    let on_progress: ProgressFn = Rc::new(move |progress| sink.borrow_mut().push(format!("{}:{}", progress.step, progress.state)));
    host.prepare(h.link(), &signal(), Some(on_progress)).await.unwrap();
    assert_eq!(host.state().status, DeviceHostStatus::Ready);
    let readiness = host.readiness();
    assert!(readiness.ready, "{:?}", readiness.checks.iter().filter(|check| check.state != DeviceReadinessState::Ok).collect::<Vec<_>>());
    assert_eq!(host.cache_state(), Some(DeviceHostCacheState::Hit));
    assert_eq!(host.stream_capabilities(), Some(DeviceHostStreamInfo { ios_h264: false }));
    for step in ["tools:skipped", "android-sdk:skipped"] {
        assert!(steps.borrow().iter().any(|seen| seen == step), "{step}");
    }
    // Nothing installed: no npm, sdkmanager, avdmanager or apt.
    let commands = || h.r#box.execs.borrow().iter().map(|args| args.join(" ")).collect::<Vec<_>>();
    let install = rt::re!("npm ci|npm install|sdkmanager|avdmanager|apt-get install");
    assert!(!commands().iter().any(|command| install.test(command)), "{}", commands().join("\n"));
    assert_eq!(used_and_total(&host), (0, 0));
    // The hub, through its forward, wants its token.
    let origin = host.hub_origin().unwrap();
    let token = host.hub_token().unwrap();
    assert!(rt::re!(r"^http:\/\/127\.0\.0\.1:\d+$").test(&origin), "{origin}");
    let devices = format!("{origin}/api/devices");
    assert_eq!(fetch(devices.clone(), RequestInit::default()).await.unwrap().status(), 401);
    let bearer = format!("Bearer {token}");
    let with_token = RequestInit { headers: [("authorization", bearer.as_str())].into(), ..Default::default() };
    assert_eq!(fetch(devices, with_token).await.unwrap().status(), 200);
    // Secrets: never in an argument or an env value of any command; the hub log is redacted.
    let config = host.agent_device_config_path().unwrap();
    assert_eq!(sync::stat(&config).unwrap().mode & 0o777, 0o600);
    let config: Value = json::parse(&fs::read_file_to_string(&config).await.unwrap()).unwrap();
    for secret in [token.as_str(), config["daemonAuthToken"].as_str().unwrap()] {
        assert!(!h.r#box.execs.borrow().iter().flatten().any(|arg| arg.contains(secret)));
        assert!(!h.r#box.env_values.borrow().iter().any(|value| value.contains(secret)));
    }
    let hub_log = fs::read_file_to_string(&join(&[&h.r#box.root, "logs", "hub.log"])).await.unwrap();
    assert!(hub_log.contains("token=<redacted>") && !hub_log.contains(&token));
    let refused = host.boot(request("no-memory"), &signal(), None).await.unwrap_err();
    let refused = refused.downcast_ref::<DeviceError>().unwrap();
    assert_eq!((refused.code, refused.status()), (Code::DeviceCapacity, 503));
    assert!(h.r#box.emulator_args().await.is_empty(), "a refused boot never starts an emulator");
    host.teardown().await.unwrap();
}

/// boots read-only instances from orq-golden with its GPU mode; adb runs with the box's private env; release stops them
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn boots_read_only_instances_from_the_golden_snapshot() {
    let h = Rc::new(harness(FakeLinuxBoxOptions { cache_gpu: Some("swangle_indirect".to_owned()), ..Default::default() }, json!({})).await);
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    assert_eq!(used_and_total(&host), (0, 8), "the fake box's 16 CPUs and 64 GiB provide eight slots");
    let boot = |id: &'static str| {
        let (h, host) = (h.clone(), host.clone());
        async move { h.boot(&host, id).await }
    };
    let booted = rt::promise::all_settled([boot("lease-a"), boot("lease-b")]).await;
    let (a, b) = (&booted[0], &booted[1]);
    assert_ne!(a.device_id, b.device_id);
    assert_eq!(a.stream, DeviceStreamInfo { kind: DeviceStreamKind::ServeEmu, device_param: a.device_id.clone() });
    let args = h.r#box.emulator_args().await;
    assert_eq!(args.len(), 2);
    for line in &args {
        assert!(line.starts_with("-read-only -avd orq-pixel-9 "), "{line}");
        assert!(line.contains("-gpu swangle_indirect"), "{line}");
        assert!(line.ends_with("-snapshot orq-golden -no-snapshot-save"), "{line}");
    }
    assert_eq!(host.capacity().used, 2);
    let adb: Vec<String> = ["-s", &a.device_id, "shell", "getprop", "sys.boot_completed"].map(str::to_owned).into();
    let prop = host.run(DeviceHostTool::Adb, &adb, DeviceRunOptions::default()).await.unwrap();
    assert_eq!(prop.stdout.trim(), "1");
    let refused = host.run(DeviceHostTool::Simctl, &["list".to_owned()], DeviceRunOptions::default()).await.unwrap_err();
    assert!(refused.message().contains("no simctl"), "{refused:?}");
    let devices = host.list_devices(None).await.unwrap();
    let mut leased: Vec<Option<&str>> = devices.iter().filter(|device| device.booted).map(|device| device.lease_id.as_deref()).collect();
    leased.sort();
    assert_eq!(leased, [Some("lease-a"), Some("lease-b")]);
    let pid_a = h.pid_of(&a.device_id).await;
    let lease_a = h.leases.borrow().iter().find(|lease| lease.id == "lease-a").unwrap().clone();
    host.release(&lease_a, DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert!(wait_for_exit(pid_a, 5_000, None, None).await.unwrap());
    assert_eq!(host.capacity().used, 1);
    // A stale lease cannot stop another current lease using the same serial.
    let pid_b = h.pid_of(&b.device_id).await;
    let stale = StoredDeviceLease { device_id: Some(b.device_id.clone()), state: "lost".to_owned(), ..lease("lost-one") };
    host.release(&stale, DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert!(is_process_alive(pid_b, None).await.unwrap(), "the current lease emulator survives a stale release");
    host.teardown().await.unwrap();
    assert_eq!(host.capacity().used, 0);
}

/// an emulator whose stop failed holds no slot, and a later sample stops it
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn an_emulator_whose_stop_failed_is_stopped_later() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    let device_id = h.boot(&host, "lease-s").await.device_id;
    let pid = h.pid_of(&device_id).await;
    let connection = &h.r#box.connection;
    let exec = connection.exec.borrow().clone();
    let (answering, stat) = (exec.clone(), format!("/proc/{pid}/stat"));
    connection.exec.replace(Rc::new(move |spec| {
        if spec.args.first() == Some(&stat) {
            let args = ["-c", "exit 137"].map(str::to_owned).into();
            return answering(BoxExecOptions { command: "/bin/sh".to_owned(), args, ..Default::default() });
        }
        answering(spec)
    }));
    let held = h.leases.borrow()[0].clone();
    let failed = host.release(&held, DeviceReleaseOptions { shutdown: false }).await.unwrap_err();
    assert!(failed.message().contains("reading the box failed"), "{}", failed.message());
    connection.exec.replace(exec);
    assert_eq!(host.capacity().used, 0);
    assert!(host.list_devices(None).await.unwrap().iter().all(|device| !device.booted));
    assert!(is_process_alive(pid, None).await.unwrap());
    host.sample().await;
    assert!(wait_for_exit(pid, 10_000, None, None).await.unwrap());
    host.teardown().await.unwrap();
}

/// boots cold when the snapshot does not load
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn boots_cold_when_the_snapshot_does_not_load() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    h.r#box.fail_snapshot_loads().await.unwrap();
    let booted = h.boot(&host, "lease-c").await;
    let args = h.r#box.emulator_args().await;
    assert_eq!(args.len(), 2);
    assert!(args[0].contains("-snapshot orq-golden"), "{args:?}");
    assert!(args[1].ends_with("-no-snapshot-load -no-snapshot-save"), "{args:?}");
    assert!(rt::re!(r"^emulator-\d+$").test(&booted.device_id));
    host.teardown().await.unwrap();
}

/// an own machine's -gpu host snapshot boots on the probed X display; when the renderer fails or the display goes, cold in software
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_host_gpu_snapshot_boots_on_the_display_else_cold_in_software() {
    let probe_lines = ["nvidia=595.99.02", "nvidia_dev=1", "x_display=:0"].map(str::to_owned).into();
    let h = harness(FakeLinuxBoxOptions { cache_gpu: Some("host".to_owned()), probe_lines, ..Default::default() }, own_machine()).await;
    let host = h.make(DeviceHostKind::Byo);
    h.prepare(&host).await.unwrap();
    let software = rt::re!("-gpu swangle_indirect .*-no-snapshot-load -no-snapshot-save$");
    h.boot(&host, "on-gpu").await;
    let args = h.r#box.emulator_args().await;
    assert!(rt::re!("-gpu host .*-snapshot orq-golden").test(&args[0]), "{args:?}");
    assert_eq!(h.r#box.emulator_displays().await, ["DISPLAY=:0"]);
    // The renderer does not start (the emulator logs it, QEMU idles unbooted): no wait for the boot timeout.
    h.r#box.fail_renderer().await.unwrap();
    h.boot(&host, "renderer-failed").await;
    let args = h.r#box.emulator_args().await;
    assert!(software.test(&args[2]), "{args:?}");
    assert_eq!(h.r#box.emulator_displays().await[1..], ["DISPLAY=:0", "DISPLAY="]);
    // Logged out: no display to render through, so no host attempt at all.
    h.r#box.probe_lines.borrow_mut().retain(|line| line != "x_display=:0");
    host.refresh_readiness(None).await.unwrap();
    h.boot(&host, "logged-out").await;
    let args = h.r#box.emulator_args().await;
    assert_eq!(args.len(), 4);
    assert!(software.test(&args[3]), "{args:?}");
    host.teardown().await.unwrap();
}

/// reattaches after a daemon restart: the same hub and token, the leased emulator kept, an orphan stopped
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn reattaches_after_a_restart() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let first = h.make(DeviceHostKind::Box);
    h.prepare(&first).await.unwrap();
    let keep = h.boot(&first, "keep").await;
    let orphan = h.boot(&first, "orphan").await;
    let token = first.hub_token();
    assert!(token.is_some());
    let (keep_pid, orphan_pid) = (h.pid_of(&keep.device_id).await, h.pid_of(&orphan.device_id).await);
    first.dispose().await.unwrap();
    // The orphan's lease ended while the daemon was down.
    h.leases.borrow_mut().remove(1);
    let second = h.make(DeviceHostKind::Box);
    h.prepare(&second).await.unwrap();
    assert_eq!(second.hub_token(), token, "the running hub was reattached");
    assert!(is_process_alive(keep_pid, None).await.unwrap());
    assert!(wait_for_exit(orphan_pid, 5_000, None, None).await.unwrap(), "the orphan was stopped");
    assert_eq!(second.capacity().used, 1);
    second.teardown().await.unwrap();
    assert!(wait_for_exit(keep_pid, 5_000, None, None).await.unwrap());
}

/// a state file that cannot be read (a lost link, or the box refuses it) keeps the running emulators recorded
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_state_file_that_cannot_be_read_keeps_the_record() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let first = h.make(DeviceHostKind::Box);
    h.prepare(&first).await.unwrap();
    h.boot(&first, "keep").await;
    first.dispose().await.unwrap();
    let read_file = h.r#box.connection.read_file.borrow().clone();
    let failures: RefCell<Vec<rt::Error>> = RefCell::new(vec![rt::Error::new("too many open files").with_code("EMFILE"), disconnected_error().into()]);
    h.r#box.connection.read_file.replace(Rc::new(move |path, options| {
        if path.ends_with("/android-host.json")
            && let Some(failure) = failures.borrow_mut().pop()
        {
            return Box::pin(async { Err(failure) });
        }
        read_file(path, options)
    }));
    let second = h.make(DeviceHostKind::Box);
    let error = h.prepare(&second).await.unwrap_err();
    assert!(error.message().contains("not connected"), "{error:?}");
    let error = h.prepare(&second).await.unwrap_err();
    assert!(error.message().contains("cannot be read"), "{error:?}");
    h.prepare(&second).await.unwrap();
    assert_eq!(second.capacity().used, 1);
    second.teardown().await.unwrap();
}

/// an emulator stopped on reattach because no lease holds it is no longer listed and frees its slot
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn an_emulator_stopped_on_reattach_frees_its_slot() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    let booted = h.boot(&host, "ended").await;
    let pid = h.pid_of(&booted.device_id).await;
    h.leases.borrow_mut().clear();
    h.prepare(&host).await.unwrap();
    assert!(wait_for_exit(pid, 5_000, None, None).await.unwrap());
    assert_eq!(host.capacity().used, 0);
    assert!(!host.list_devices(None).await.unwrap().iter().any(|device| device.booted));
    host.teardown().await.unwrap();
}

/// an emulator that dies by itself is no longer listed and frees its slot; a link lost while it is checked keeps it
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn an_emulator_that_dies_by_itself_frees_its_slot() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    let booted = h.boot(&host, "held").await;
    let pid = h.pid_of(&booted.device_id).await;
    let exec = h.r#box.connection.exec.borrow().clone();
    let lost = Rc::new(Cell::new(true));
    let (cut, stat) = (lost.clone(), format!("/proc/{pid}/stat"));
    h.r#box.connection.exec.replace(Rc::new(move |mut spec| {
        // A link lost while a program runs reads as its SIGHUP.
        if cut.get() && spec.args.first() == Some(&stat) {
            spec.command = "/bin/sh".to_owned();
            spec.args = vec!["-c".to_owned(), "kill -HUP $$".to_owned()];
        }
        exec(spec)
    }));
    host.sample().await;
    assert_eq!(host.capacity().used, 1);
    lost.set(false);
    rt::process::kill(pid, rt::process::SIGKILL).unwrap();
    assert!(wait_for_exit(pid, 5_000, None, None).await.unwrap());
    host.sample().await;
    assert_eq!(host.capacity().used, 0);
    assert!(!host.list_devices(None).await.unwrap().iter().any(|device| device.booted));
    host.teardown().await.unwrap();
}

/// an idle machine's agent-device daemon is not started again by a check while it is stopped
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn an_idle_machines_agent_device_daemon_is_not_started_again_by_a_check() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    let checking: Rc<RefCell<Option<rt::Promise<()>>>> = Rc::default();
    let (exec, checked, checks) = (h.r#box.connection.exec.borrow().clone(), checking.clone(), Rc::downgrade(&host));
    h.r#box.connection.exec.replace(Rc::new(move |spec| {
        if spec.args.windows(2).any(|args| args == ["daemon", "stop"])
            && let Some(host) = checks.upgrade()
        {
            checked.replace(Some(rt::spawn(async move { host.check_agent_device().await })));
        }
        exec(spec)
    }));
    host.stop_helpers().await.unwrap();
    checking.take().expect("the daemon is stopped").await;
    assert_eq!(host.agent_device_config_path(), None);
    host.teardown().await.unwrap();
}

/// a link lost before an emulator no lease holds is stopped leaves it to the next prepare
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_link_lost_before_the_stop_leaves_it_to_the_next_prepare() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let first = h.make(DeviceHostKind::Box);
    h.prepare(&first).await.unwrap();
    let booted = h.boot(&first, "ended").await;
    let pid = h.pid_of(&booted.device_id).await;
    first.dispose().await.unwrap();
    h.leases.borrow_mut().clear();
    let connection = h.r#box.connection.clone();
    let write_file = connection.write_file.borrow().clone();
    let lost = Cell::new(false);
    let link = Rc::downgrade(&connection);
    connection.write_file.replace(Rc::new(move |path, data, options| {
        let drops = path.ends_with("/android-host.json") && !lost.replace(true);
        let (written, link) = (write_file(path, data, options), link.clone());
        Box::pin(async move {
            written.await?;
            if let Some(link) = link.upgrade().filter(|_| drops) {
                link.set_connected(false);
            }
            Ok(())
        })
    }));
    let second = h.make(DeviceHostKind::Box);
    h.prepare(&second).await.unwrap_err();
    connection.set_connected(true);
    h.prepare(&second).await.unwrap();
    assert!(wait_for_exit(pid, 5_000, None, None).await.unwrap());
    assert_eq!(second.capacity().used, 0);
    second.teardown().await.unwrap();
}

/// the device tools' checks read working while they install
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_tools_checks_read_working_while_they_install() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    h.prepare(&host).await.unwrap();
    let package = join(&[&h.r#box.root, "tools", "node_modules", "agent-device", "package.json"]);
    fs::write_file(&package, r#"{"name":"agent-device","version":"0.0.0"}"#).await.unwrap();
    let cancel = AbortController::new();
    let working: Rc<RefCell<Vec<String>>> = Rc::default();
    let (seen, watched, abort) = (working.clone(), host.clone(), cancel.clone());
    let on_progress: ProgressFn = Rc::new(move |progress| {
        if progress.step == "tools" && progress.state == DeviceHostProgressState::Running {
            let checks = watched.readiness().checks.into_iter().filter(|check| check.state == DeviceReadinessState::Working);
            seen.replace(checks.map(|check| check.id).collect());
            abort.abort();
        }
    });
    assert!(host.prepare(h.link(), &cancel.signal(), Some(on_progress)).await.is_err());
    working.borrow_mut().sort();
    assert_eq!(*working.borrow(), ["tool:agent-device", "tool:expo-device-hub"]);
    host.teardown().await.unwrap();
}

/// torn down while it prepares, ends the prepare and leaves no helper running
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn torn_down_while_it_prepares_ends_the_prepare_and_leaves_no_helper_running() {
    let h = harness(FakeLinuxBoxOptions::default(), json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    let teardown: Rc<RefCell<Option<Promise<()>>>> = Rc::default();
    let (stopping, watched) = (teardown.clone(), host.clone());
    let on_progress: ProgressFn = Rc::new(move |progress| {
        if progress.step == "hub" && progress.state == DeviceHostProgressState::Done && stopping.borrow().is_none() {
            let host = watched.clone();
            *stopping.borrow_mut() = Some(rt::spawn(async move { host.teardown().await.unwrap() }));
        }
    });
    let error = host.prepare(h.link(), &signal(), Some(on_progress)).await.unwrap_err();
    assert_eq!(error.downcast_ref::<DeviceError>().unwrap().code, Code::Cancelled);
    let teardown = teardown.take().unwrap();
    teardown.await;
    assert_eq!((host.hub_origin(), host.agent_device_config_path()), (None, None));
    let error = h.prepare(&host).await.unwrap_err();
    assert!(error.message().contains("no longer a device host"), "{error}");
}

/// fails at once without KVM (the box record's report or the probe), naming the reason
#[rt::test]
async fn fails_at_once_without_kvm() {
    let reported = harness(FakeLinuxBoxOptions::default(), json!({ "kvm": false })).await;
    let host = reported.make(DeviceHostKind::Box);
    let error = reported.prepare(&host).await.unwrap_err();
    assert!(error.message().contains("cannot run Android emulators: it has no usable /dev/kvm"), "{error:?}");
    assert_eq!(host.state().status, DeviceHostStatus::Failed);
    host.dispose().await.unwrap();
    let probed = harness(FakeLinuxBoxOptions { kvm: Some(FakeBoxKvm::Missing), ..Default::default() }, json!({ "kvm": null })).await;
    let other = probed.make(DeviceHostKind::Box);
    let error = probed.prepare(&other).await.unwrap_err();
    assert!(error.message().contains("no usable /dev/kvm"), "{error:?}");
    other.dispose().await.unwrap();
}

/// needs ffmpeg: without sudo it asks the owner to install it
#[rt::test]
async fn asks_the_owner_for_ffmpeg_without_sudo() {
    let h = harness(FakeLinuxBoxOptions { ffmpeg: Some(FakeBoxFfmpeg::Missing), ..Default::default() }, json!({})).await;
    let host = h.make(DeviceHostKind::Box);
    let error = h.prepare(&host).await.unwrap_err();
    assert!(error.message().contains("needs ffmpeg with libx264"), "{error:?}");
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    host.dispose().await.unwrap();
}

/// an own machine's capacity comes from its probe (CPUs, memory, disk), not a fixed setting; refuses boots while tearing down
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn an_own_machines_capacity_comes_from_its_probe() {
    let h = harness(FakeLinuxBoxOptions { cpus: Some(32), disk_free_bytes: Some(12 * GIB), ..Default::default() }, own_machine()).await;
    h.settings.borrow_mut().android.max_local_devices = 3;
    let host = h.make(DeviceHostKind::Byo);
    h.prepare(&host).await.unwrap();
    // 32 CPUs and 64 GiB would run 16; 12 GiB of disk (4 kept free, 2 per emulator) runs 4.
    let capacity = host.capacity();
    assert_eq!(capacity.total, 4);
    let basis = capacity.basis.unwrap();
    assert_eq!((basis.cpus, basis.free_disk_bytes, basis.accel), (32, Some(12 * GIB), Some(DeviceHostAccel::Kvm)));
    assert_eq!(host.cache_state(), Some(DeviceHostCacheState::Unknown));
    let ending = host.clone();
    let teardown = rt::spawn(async move { ending.teardown().await });
    let error = host.boot(request("late"), &signal(), None).await.unwrap_err();
    assert!(error.message().contains("being turned off"), "{error:?}");
    teardown.await.unwrap();
}

/// the device cache's AVDs in a box: an older cache's untuned AVD (no markers), another config or another emulator is not trusted
#[rt::test]
async fn an_older_or_other_avd_is_not_trusted() {
    let legacy = fake_box(FakeLinuxBoxOptions { cache_avds: Some(FakeCacheAvds::Legacy), ..Default::default() }).await;
    let tuned = fake_box(FakeLinuxBoxOptions::default()).await;
    let (x, profile) = (local_executor(), pixel_9());
    let (legacy_avds, tuned_avds) = (join(&[&legacy.root, "avd"]), join(&[&tuned.root, "avd"]));
    let golden = async |avds: &str, state, revision| box_golden(&*x, avds, &profile, state, Some(revision)).await.unwrap();
    assert_eq!(box_avd_state(&*x, &legacy_avds, &profile).await.unwrap(), BoxAvdState::Outdated);
    assert_eq!(golden(&legacy_avds, BoxAvdState::Outdated, "37.2.12").await, None);
    assert_eq!(box_avd_state(&*x, &tuned_avds, &profile).await.unwrap(), BoxAvdState::Cache);
    let cached = BoxGolden { snapshot: "orq-golden".to_owned(), gpu: "swiftshader_indirect".to_owned(), source: BoxGoldenSource::Cache };
    assert_eq!(golden(&tuned_avds, BoxAvdState::Cache, "37.2.12").await, Some(cached));
    assert_eq!(golden(&tuned_avds, BoxAvdState::Cache, "38.0.0").await, None, "another emulator build");
    let marker = join(&[&tuned_avds, "orq-pixel-9.avd", "orq-avd.json"]);
    let mut value: Value = json::parse(&fs::read_file_to_string(&marker).await.unwrap()).unwrap();
    value["configHash"] = json!("0000000000000000");
    fs::write_file(&marker, json::stringify(&value)).await.unwrap();
    assert_eq!(box_avd_state(&*x, &tuned_avds, &profile).await.unwrap(), BoxAvdState::Outdated);
}

/// androidRentalSpec: takes the Linux hosts' own time limit (pool.androidLifetimeMinutes), not the Mac hosts'
#[test]
fn a_rental_takes_the_linux_hosts_time_limit() {
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    settings.ios.lifetime_minutes = 600;
    settings.pool.android_lifetime_minutes = 90;
    let spec = android_rental_spec(&settings, &[]);
    assert_eq!(spec.lifetime_minutes, 90);
    assert_eq!(spec.size, "16vcpu");
    settings.pool.provider = Some("hetzner".to_owned());
    settings.pool.android_size = Some("ccx33".to_owned());
    let offer = BoxSizeOffer {
        id: "ccx33".to_owned(),
        label: "CCX33".to_owned(),
        vcpu: 8.0,
        ram_gb: 32.0,
        disk_gb: Some(240.0),
        gpu: None,
        hourly_usd: Some(0.2),
        regions: Vec::new(),
    };
    let expected = DeviceHostRentalSpec {
        provider: "hetzner".to_owned(),
        size: "ccx33".to_owned(),
        size_label: "CCX33".to_owned(),
        image: None,
        hourly_usd: Some(0.2),
        lifetime_minutes: 90,
    };
    assert_eq!(android_rental_spec(&settings, &[offer]), expected);
}
