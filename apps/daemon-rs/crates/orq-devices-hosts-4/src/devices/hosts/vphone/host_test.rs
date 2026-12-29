//! Port of apps/daemon/src/devices/hosts/vphone/host.test.ts
use super::super::testing::{FakeAnswer, FakeMacLink, FakeMacOptions, FakeRpc, FakeVphonedOptions, FakeVphonedVia, VPHONE_CLI_PATH, start_fake_vphoned};
use super::*;
use orq_api_5::api_pkg::device_profile;
use orq_boxes_client_1::boxes::testing::BoxSysInfoOverrides;
use orq_devices_1::devices::host::{DeviceRect, device_host_summary};
use rt::abort::AbortController;
use rt::testing::{TempDir, read_json, temp_dir};

fn rpc() -> IndexMap<String, FakeRpc> {
    let about = json!({ "label": "About", "identifier": "", "role": "button", "value": "", "enabled": true, "clickable": true, "frame": { "x": 20, "y": 380, "width": 390, "height": 52 } });
    let install = |params: &Map<String, Value>| json!({ "bundle_id": "com.example.app", "path": params["path"], "msg": "Installed com.example.app as a User app." });
    IndexMap::from([
        ("device.screen".to_owned(), json!({ "width": 1206, "height": 2622, "scale": 3 }).into()),
        ("ui.tree".to_owned(), json!({ "count": 1, "elements": [about] }).into()),
        ("apps.install".to_owned(), FakeRpc::Call(Rc::new(install))),
        ("apps.foreground".to_owned(), json!({ "bundle_id": "com.example.app", "name": "Example", "pid": 7, "verified": true, "source": "runningboard" }).into()),
        ("input.tap".to_owned(), json!({}).into()),
    ])
}

fn lease(id: &str, device_id: &str) -> StoredDeviceLease {
    json::from_value(json!({
        "id": id, "threadId": "t1", "hostId": "vphone:mac1", "deviceId": device_id, "platform": "ios", "profile": "iphone-17-pro",
        "name": "Research iPhone", "osVersion": "iOS 26.1", "state": "ready", "controller": "agent", "openedBy": "agent",
        "createdAt": "2026-10-27T10:00:00.000Z", "lastUsedAt": "2026-10-27T10:00:00.000Z"
    }))
    .unwrap()
}

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Lines {
    fn text(&self) -> String {
        self.0.borrow().join("\n")
    }
}
impl Logger for Lines {
    fn info(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
    fn warn(&self, line: &str) {
        self.info(line);
    }
    fn error(&self, line: &str) {
        self.info(line);
    }
}

#[derive(Default)]
struct SetupOptions {
    mac: FakeMacOptions,
    iphone_source: Option<&'static str>,
    cloudos_source: Option<&'static str>,
    leases: Vec<StoredDeviceLease>,
    dir: Option<TempDir>,
    /// The host is neither started nor probed.
    no_probe: bool,
}
struct World {
    host: Rc<VphoneDeviceHost>,
    mac: Rc<FakeMacLink>,
    logs: Rc<Lines>,
    dir: TempDir,
}
async fn setup(options: SetupOptions) -> World {
    let dir = options.dir.unwrap_or_else(|| temp_dir("orq-vphone-"));
    let mac = FakeMacLink::new(FakeMacOptions { vphoned: FakeVphonedOptions { rpc: rpc(), ..options.mac.vphoned }, ..options.mac });
    let logs = Rc::new(Lines::default());
    let (link, leases) = (mac.clone(), options.leases);
    let settings = DevicesVphoneHostSettings {
        enabled: true,
        iphone_source: options.iphone_source.map(str::to_owned),
        cloudos_source: options.cloudos_source.map(str::to_owned),
        extra: Default::default(),
    };
    let box_info = json!({ "boxId": "mac1", "provider": "byo", "hourlyUsd": 0, "startedAt": "2026-10-27T09:00:00.000Z", "deadlineAt": null });
    let host = VphoneDeviceHost::new(VphoneHostDeps {
        box_id: "mac1".into(),
        machine_name: "Studio Mac".into(),
        link: Rc::new(move || Some(link.clone())),
        box_info: Rc::new(move || json::from_value(box_info.clone()).unwrap()),
        settings: Rc::new(move || settings.clone()),
        active_leases: Rc::new(move || leases.clone()),
        state_dir: dir.join("state"),
        uploads_dir: dir.join("uploads"),
        logger: logs.clone(),
    });
    if !options.no_probe {
        host.start().await.unwrap();
        host.refresh_readiness(None).await.unwrap();
    }
    World { host, mac, logs, dir }
}
impl World {
    async fn close(self) {
        self.host.dispose().await.unwrap();
        self.mac.close().await;
    }
    async fn boot(&self, lease_id: &str) -> rt::Result<DeviceBootResult> {
        self.host.boot(boot_request(lease_id), &signal(), None).await
    }
    async fn act(&self, lease: &StoredDeviceLease, action: Value) -> rt::Result<DeviceActionOutcome> {
        let action = json::from_value(action).unwrap();
        Ok(self.host.perform_action(lease, &action, &signal()).await?.unwrap())
    }
    fn exec_count(&self) -> usize {
        self.mac.execs.borrow().len()
    }
    fn cli_calls(&self, from: usize) -> Vec<String> {
        self.mac.execs.borrow()[from..].iter().filter(|exec| exec.command == VPHONE_CLI_PATH).map(|exec| exec.args.join(" ")).collect()
    }
    fn launched(&self) -> bool {
        self.mac.execs.borrow().iter().any(|exec| exec.args.get(1).is_some_and(|arg| arg == "launch"))
    }
    /// The token the VM was launched with.
    fn launch_token(&self) -> String {
        let execs = self.mac.execs.borrow();
        let launch = execs.iter().find(|exec| exec.args.get(1).is_some_and(|arg| arg == "launch")).unwrap();
        launch.env.as_ref().unwrap()["VPHONE_API_TOKEN"].clone()
    }
    fn template_fix(&self) -> Option<String> {
        self.host.readiness().checks.into_iter().find(|check| check.id == "template").and_then(|check| check.fix_action_id)
    }
}
fn boot_request(lease_id: &str) -> DeviceBootRequest {
    DeviceBootRequest { lease_id: lease_id.to_owned(), profile: device_profile("iphone-17-pro").unwrap().clone(), device_id: None, fresh: true }
}
fn signal() -> AbortSignal {
    AbortController::new().signal()
}
/// A refusal's code and message.
fn refusal<T: std::fmt::Debug>(answer: rt::Result<T>) -> (String, String) {
    let error = answer.unwrap_err();
    let error = error.downcast_ref::<DeviceError>().unwrap_or_else(|| panic!("no DeviceError: {error:?}"));
    (error.code.to_string(), error.message.clone())
}
async fn mode_of(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
/// Resolves once `check` holds, looked at now and whenever the host changes.
async fn until(host: Rc<VphoneDeviceHost>, check: impl AsyncFn() -> bool) {
    loop {
        let changed = Deferred::<()>::new();
        let told = changed.clone();
        let watch = host.on_change(Rc::new(move || {
            told.resolve(());
        }));
        let ready = check().await;
        if !ready {
            changed.promise().await;
        }
        watch.off();
        if ready {
            return;
        }
    }
}
/// `state/<name>.json`, as a daemon that booted it left it.
fn write_record(dir: &TempDir, lease_id: &str, box_port: u16, token: &str) -> String {
    let name = format!("orq-{lease_id}");
    let record = json!({ "name": name, "leaseId": lease_id, "boxPort": box_port, "token": token, "procId": format!("vphone-{name}"), "osVersion": "iOS 26.1" });
    dir.write(&format!("state/{name}.json"), json::stringify(&record))
}
/// A Mac whose answers are `answer`'s, by command and joined arguments.
fn answering(answer: impl Fn(&str, &str) -> Option<FakeAnswer> + 'static) -> FakeMacOptions {
    FakeMacOptions { answer: Some(Rc::new(move |command, args| answer(command, &args.join(" ")))), ..Default::default() }
}
fn progress_log() -> (Rc<RefCell<Vec<DeviceHostProgress>>>, ProgressFn) {
    let steps: Rc<RefCell<Vec<DeviceHostProgress>>> = Rc::default();
    let into = steps.clone();
    (steps, Rc::new(move |step| into.borrow_mut().push(step)))
}

/// "a ready research Mac retries guest health and boots an isolated lease VM"
#[rt::test]
async fn a_ready_research_mac_retries_guest_health_and_boots_an_isolated_lease_vm() {
    // Whether the lease was ready at each health refusal. The retries wait on the real clock: guest and host talk over real sockets.
    let (booted, refusals) = (Rc::new(Cell::new(false)), Rc::new(RefCell::new(Vec::new())));
    let (ready, seen) = (booted.clone(), refusals.clone());
    let on_unhealthy: Rc<dyn Fn()> = Rc::new(move || seen.borrow_mut().push(ready.get()));
    let vphoned = FakeVphonedOptions { unhealthy_first: 2, on_unhealthy: Some(on_unhealthy), ..Default::default() };
    let w = setup(SetupOptions { mac: FakeMacOptions { vphoned, ..Default::default() }, ..Default::default() }).await;
    assert_eq!(w.host.state().status, DeviceHostStatus::Ready);
    let summary = device_host_summary(&*w.host);
    assert_eq!(summary.kind, DeviceHostKind::Byo);
    assert_eq!(summary.research, Some(true));
    assert_eq!(json::to_value(&summary.capacity), json!({ "used": 0, "total": 2 }));
    assert!(w.host.stream_capabilities().unwrap().ios_h264);
    assert!(w.host.hub_origin().unwrap().starts_with("http://127.0.0.1:"));

    let before = w.exec_count();
    let (progress, on_progress) = progress_log();
    let result = w.host.boot(boot_request("lease1"), &signal(), Some(on_progress)).await.unwrap();
    booted.set(true);
    assert_eq!(*refusals.borrow(), [false, false], "an unhealthy guest is not a ready lease");
    let expected = DeviceBootResult {
        device_id: "orq-lease1".into(),
        name: "Research iPhone".into(),
        os_version: "iOS 26.1".into(),
        screen: Some(DeviceScreen { width: 402.0, height: 874.0, scale: 3.0 }),
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeSim, device_param: "orq-lease1".into() },
    };
    assert_eq!(result, expected);
    let calls = w.cli_calls(before);
    assert!(calls.contains(&"vm create orq-lease1 --template 3f2a91c0d4e7 --skip-first-boot".to_owned()), "{calls:?}");
    assert!(calls.contains(&"vm launch orq-lease1 --headless --api-listen 127.0.0.1:0".to_owned()), "{calls:?}");
    let token = w.launch_token();
    assert!(rt::re!("^[0-9a-f]{64}$").test(&token));
    {
        let execs = w.mac.execs.borrow();
        let launch = execs.iter().find(|exec| exec.args.get(1).is_some_and(|arg| arg == "launch")).unwrap();
        assert_eq!(launch.detach.as_deref(), Some("vphone-orq-lease1"));
        // The token: only in the launch's environment and the 0600 record, never argv, logs or progress.
        assert!(execs.iter().all(|exec| !exec.args.join(" ").contains(&token)));
    }
    let forwarded: Vec<_> = w.mac.forwards.borrow().iter().map(|forward| forward.box_port).collect();
    assert_eq!(forwarded, [w.mac.vphoneds.borrow()[0].port]);
    assert!(!w.logs.text().contains(&token));
    assert!(!format!("{:?}", progress.borrow()).contains(&token));
    assert!(!json::stringify(&device_host_summary(&*w.host)).contains(&token));

    let devices = w.host.list_devices(None).await.unwrap();
    let devices: Vec<_> = devices.iter().map(|device| (device.id.as_str(), device.lease_id.as_deref(), device.booted)).collect();
    assert_eq!(devices, [("orq-lease1", Some("lease1"), true)]);
    w.close().await;
}

/// "agent actions and installs go to the VM's vphoned; release stops and deletes the clone"
#[rt::test]
async fn agent_actions_and_installs_go_to_the_vms_vphoned_release_stops_and_deletes_the_clone() {
    let w = setup(Default::default()).await;
    let booted = w.boot("lease2").await.unwrap();
    let active = lease("lease2", &booted.device_id);
    let vphoned = w.mac.vphoneds.borrow()[0].clone();

    let record = w.dir.join("state/orq-lease2.json");
    assert_eq!(mode_of(&record).await, 0o600);
    assert_eq!(read_json(&record)["token"], w.launch_token());

    let snapshot = w.act(&active, json!({ "action": "snapshot" })).await.unwrap();
    assert!(snapshot.text.unwrap().contains("About"));
    assert_eq!(snapshot.refs, Some(IndexMap::from([("e1".to_owned(), DeviceRect { x: 20.0, y: 380.0, width: 390.0, height: 52.0 })])));
    let tap = w.act(&active, json!({ "action": "tap", "ref": "@e1" })).await.unwrap();
    assert_eq!(tap.point.map(|point| (point.x, point.y)), Some((215.0, 406.0)));
    {
        let calls = vphoned.calls.borrow();
        let last = calls.last().unwrap();
        assert_eq!((last.method.as_str(), last.via), ("input.tap", FakeVphonedVia::Http));
        assert_eq!(Value::Object(last.params.clone()), json!({ "x": 215, "y": 406 }));
    }
    assert_eq!(refusal(w.act(&active, json!({ "action": "rotate", "orientation": "landscape" })).await).0, "INVALID_ARGUMENT");
    assert!(refusal(w.act(&active, json!({ "action": "close_app", "app": "x" })).await).1.contains("refused apps.terminate"));
    assert_eq!(w.host.front_app(&active, &signal()).await.unwrap().as_deref(), Some("com.example.app"));
    assert_eq!(refusal(w.act(&lease("other", "orq-nope"), json!({ "action": "snapshot" })).await).0, "DEVICE_LOST");

    let ipa = b"PK\x03\x04 fake ipa bytes".to_vec();
    let uploaded = w.host.upload_file(Readable::from_chunks([ipa.clone()]), "My App.ipa", None).await.unwrap();
    let installed = w.host.install_app(&active, &uploaded.path, &signal()).await.unwrap();
    assert_eq!(installed.app_id.as_deref(), Some("com.example.app"));
    let (guest_path, bytes) = vphoned.uploads.borrow().get_index(0).map(|(path, bytes)| (path.clone(), bytes.clone())).unwrap();
    assert!(rt::re!(r"^/private/var/tmp/orq-[0-9a-f-]+\.ipa$").test(&guest_path), "{guest_path}");
    assert_eq!(bytes, ipa);
    let install = vphoned.calls.borrow().iter().find(|call| call.method == "apps.install").map(|call| Value::Object(call.params.clone()));
    assert_eq!(install, Some(json!({ "path": guest_path })));
    assert!(!fs::exists(&uploaded.path).await);
    let app = w.host.upload_file(Readable::from_chunks(["tar"]), "Sim.app.tar", None).await.unwrap();
    assert!(refusal(w.host.install_app(&active, &app.path, &signal()).await).1.contains(".ipa"));
    assert_eq!(refusal(w.host.install_app(&active, "/etc/passwd", &signal()).await).0, "INVALID_ARGUMENT");

    let before = w.exec_count();
    w.host.release(&active, DeviceReleaseOptions { shutdown: false }).await.unwrap();
    assert_eq!(w.cli_calls(before), ["vm stop orq-lease2", "vm delete orq-lease2 --force"]);
    assert!(w.mac.launches.borrow()[0].killed());
    assert!(w.mac.forwards.borrow()[0].closed.get());
    assert!(!fs::exists(&record).await);
    assert_eq!(w.host.list_devices(None).await.unwrap(), []);

    // Never touches machines it did not make.
    let count = w.exec_count();
    w.host.release(&lease("x", "orq-base"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    w.host.release(&lease("y", "my-phone"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert_eq!(w.exec_count(), count);
    w.close().await;
}

/// "a release before the first probe finds vphone-cli first and deletes the clone"
#[rt::test]
async fn a_release_before_the_first_probe_finds_vphone_cli_first_and_deletes_the_clone() {
    let dir = temp_dir("orq-vphone-");
    let record = write_record(&dir, "lease7", 1, &"t".repeat(64));
    let w = setup(SetupOptions { dir: Some(dir), no_probe: true, ..Default::default() }).await;
    w.host.release(&lease("lease7", "orq-lease7"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    let calls: Vec<_> = w.cli_calls(0).into_iter().filter(|call| call.contains(" orq-lease7")).collect();
    assert_eq!(calls, ["vm stop orq-lease7", "vm delete orq-lease7 --force"]);
    assert!(!fs::exists(&record).await, "deleted: the record goes");
    w.close().await;
}

/// "released while the Mac is offline, or a delete that failed: a tombstone (no token) until the next check deletes the clone"
#[rt::test]
async fn released_while_the_mac_is_offline_or_a_delete_that_failed_a_tombstone_until_the_next_check_deletes_the_clone() {
    let dir = temp_dir("orq-vphone-");
    let record = write_record(&dir, "lease8", 1, &"t".repeat(64));
    let delete_works = Rc::new(Cell::new(false));
    let works = delete_works.clone();
    let mac = answering(move |command, args| match (command, args) {
        (VPHONE_CLI_PATH, "vm delete orq-lease8 --force") if !works.get() => Some(FakeAnswer::failed(1, "error: machine is busy\n")),
        (VPHONE_CLI_PATH, "vm info orq-lease8 --json") if works.get() => Some(FakeAnswer::failed(1, "not found\n")),
        (VPHONE_CLI_PATH, "vm info orq-lease8 --json") => Some(FakeAnswer::stdout(r#"{"name":"orq-lease8"}"#)),
        _ => None,
    });
    let w = setup(SetupOptions { mac, dir: Some(dir), ..Default::default() }).await;
    let tombstone = json!({ "name": "orq-lease8", "procId": "vphone-orq-lease8", "released": true });
    w.mac.set_connected(false);
    let before = w.exec_count();
    w.host.release(&lease("lease8", "orq-lease8"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert_eq!(w.exec_count(), before, "offline: nothing runs on the Mac");
    assert_eq!(read_json(&record), tombstone);
    assert_eq!(mode_of(&record).await, 0o600);

    // Back online: the next check tries; the delete fails while the machine is still there, so the tombstone stays.
    let (logs, file) = (w.logs.clone(), record.clone());
    let busy = async move || logs.text().contains("machine is busy") && read_json(&file)["released"] == true;
    let remembered = rt::spawn(until(w.host.clone(), busy));
    w.mac.set_connected(true);
    w.host.refresh_readiness(None).await.unwrap();
    remembered.await;
    assert_eq!(read_json(&record), tombstone);

    // The next check deletes it, and the tombstone goes.
    let file = record.clone();
    let deleted = rt::spawn(until(w.host.clone(), async move || !fs::exists(&file).await));
    delete_works.set(true);
    w.host.refresh_readiness(None).await.unwrap();
    deleted.await;
    w.close().await;
}

/// "a boot cancelled while it clones deletes the clone"
#[rt::test]
async fn a_boot_cancelled_while_it_clones_deletes_the_clone() {
    let released = Rc::new(AbortController::new());
    let abort = released.clone();
    let mac = answering(move |command, args| {
        if command != VPHONE_CLI_PATH || args.split(' ').nth(1) != Some("create") {
            return None;
        }
        let abort = abort.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(20).await;
            abort.abort();
        })
        .detach();
        Some(FakeAnswer { hangs: true, ..Default::default() })
    });
    let w = setup(SetupOptions { mac, ..Default::default() }).await;
    let before = w.exec_count();
    assert_eq!(refusal(w.host.boot(boot_request("lease5"), &released.signal(), None).await).0, "CANCELLED");
    let calls = w.cli_calls(before);
    assert!(calls.contains(&"vm delete orq-lease5 --force".to_owned()), "{calls:?}");
    w.close().await;
}

/// "a daemon that died during a boot deletes its VM after the restart"
#[rt::test]
async fn a_daemon_that_died_during_a_boot_deletes_its_vm_after_the_restart() {
    let dir = temp_dir("orq-vphone-");
    let deleted = "vm delete orq-lease6 --force".to_owned();
    let vphoned = FakeVphonedOptions { unhealthy_first: i64::MAX, ..Default::default() };
    let died = setup(SetupOptions { mac: FakeMacOptions { vphoned, ..Default::default() }, dir: Some(dir), ..Default::default() }).await;
    let (boot, waiting) = (AbortController::new(), Deferred::<()>::new());
    let (host, stop, told) = (died.host.clone(), boot.signal(), waiting.clone());
    let on_progress: ProgressFn = Rc::new(move |step| {
        if step.step == "boot" {
            told.resolve(());
        }
    });
    let booting = rt::spawn(async move { host.boot(boot_request("lease6"), &stop, Some(on_progress)).await });
    waiting.promise().await;
    died.host.refresh_readiness(None).await.unwrap();
    assert!(!died.cli_calls(0).contains(&deleted), "a boot still running is left alone");

    let record = died.dir.join("state/orq-lease6.json");
    assert_eq!(mode_of(&record).await, 0o600);
    // The restarted daemon has its own copy of what the dead one left.
    let dir = temp_dir("orq-vphone-");
    dir.write("state/orq-lease6.json", fs::read_file_to_string(&record).await.unwrap());
    let left = dir.join("state/orq-lease6.json");
    let w = setup(SetupOptions { dir: Some(dir), ..Default::default() }).await;
    until(w.host.clone(), async || !fs::exists(&left).await).await;
    assert!(w.cli_calls(0).contains(&deleted));
    boot.abort();
    booting.await.unwrap_err();
    w.close().await;
    died.close().await;
}

/// "a state file that is not JSON does not keep the released clones after it"
#[rt::test]
async fn a_state_file_that_is_not_json_does_not_keep_the_released_clones_after_it() {
    let dir = temp_dir("orq-vphone-");
    let bad = dir.write("state/orq-a.json", format!(r#"{{"name":"orq-a","token":"{}"#, "s".repeat(64)));
    let released = ["orq-b", "orq-c", "orq-d"].map(|name| dir.write(&format!("state/{name}.json"), r#"{"released":true}"#));
    let w = setup(SetupOptions { dir: Some(dir), ..Default::default() }).await;
    let gone = async || {
        for path in &released {
            if fs::exists(path).await {
                return false;
            }
        }
        true
    };
    until(w.host.clone(), gone).await;
    assert!(fs::exists(&bad).await);
    assert!(!w.logs.text().contains("ssss"), "the log does not quote the file");
    w.close().await;
}

/// "a failed clone is deleted and reports the CLI reason"
#[rt::test]
async fn a_failed_clone_is_deleted_and_reports_the_cli_reason() {
    let mac = answering(|command, args| {
        (command == VPHONE_CLI_PATH && args.split(' ').nth(1) == Some("create")).then(|| FakeAnswer::failed(1, "error: template 3f2a91c0d4e7 is busy\n"))
    });
    let w = setup(SetupOptions { mac, ..Default::default() }).await;
    let before = w.exec_count();
    assert!(refusal(w.boot("lease3").await).1.contains("template 3f2a91c0d4e7 is busy"));
    let calls = w.cli_calls(before);
    assert!(calls.contains(&"vm delete orq-lease3 --force".to_owned()), "{calls:?}");
    assert!(!calls.iter().any(|call| call.contains("launch")));
    w.close().await;
}

/// A refused `vm list` ends the boot at once: `Promise.all` does not wait for the template list still running.
#[rt::test]
async fn a_refused_machine_list_ends_the_boot_while_the_template_list_still_runs() {
    let booting = Rc::new(Cell::new(false));
    let now = booting.clone();
    let mac = answering(move |command, args| match args {
        _ if command != VPHONE_CLI_PATH || !now.get() => None,
        "vm template list --json" => Some(FakeAnswer { hangs: true, ..Default::default() }),
        "vm list --json" => Some(FakeAnswer::failed(1, "error: the library is locked\n")),
        _ => None,
    });
    let w = setup(SetupOptions { mac, ..Default::default() }).await;
    booting.set(true);
    let (code, message) = refusal(w.boot("lease4").await);
    assert_eq!(code, "UNAVAILABLE");
    assert!(message.contains("vphone-cli vm list failed: error: the library is locked"), "{message}");
    // Waiting for it would have run it into its time limit, which kills it.
    let killed: Vec<_> = w.mac.hanging.borrow().iter().map(|process| process.killed()).collect();
    assert_eq!(killed, [false]);
    w.close().await;
}

/// "not ready: boot refuses with the failing check; ensureReady names every fix"
#[rt::test]
async fn not_ready_boot_refuses_with_the_failing_check_ensure_ready_names_every_fix() {
    let mac = answering(|command, _| (command == "/usr/bin/csrutil").then(|| FakeAnswer::stdout("Allow Research Guests status: disabled.\n")));
    let w = setup(SetupOptions { mac, ..Default::default() }).await;
    assert_eq!(w.host.state().status, DeviceHostStatus::NeedsSetup);
    assert_eq!(refusal(w.boot("l").await).0, "PLATFORM_NOT_READY");
    let ensured = w.host.ensure_ready(&signal(), Rc::new(|_| {}), None).await;
    assert!(refusal(ensured).1.contains("csrutil allow-research-guests enable"));
    w.mac.set_connected(false);
    assert_eq!(w.host.state().status, DeviceHostStatus::Unreachable);
    w.close().await;
}

fn elevated(mac: FakeMacOptions) -> FakeMacOptions {
    FakeMacOptions { sys: BoxSysInfoOverrides { can_elevate: Some(true), ..Default::default() }, ..mac }
}

/// "the template setup job runs vphone-cli through sudo -n and turns stage banners into progress"
#[rt::test]
async fn the_template_setup_job_runs_vphone_cli_through_sudo_n_and_turns_stage_banners_into_progress() {
    let built = Cell::new(false);
    let mac = elevated(answering(move |command, args| match (command, args) {
        (VPHONE_CLI_PATH, "vm template list --json") => {
            let templates = if built.get() { json!([{ "id": "aa11bb22", "key": { "summary": "new" }, "stale": false }]) } else { json!([]) };
            Some(FakeAnswer::stdout(json::stringify(&json!({ "templates": templates }))))
        }
        (VPHONE_CLI_PATH, "vm list --json") => Some(FakeAnswer::stdout("[]")),
        ("/usr/bin/sudo", _) => {
            built.set(true);
            Some(FakeAnswer::stdout("=== fw prepare ===\ndownloading 10%\n=== Restore phase ===\n=== CFW install (host-mount) ===\nok\n"))
        }
        _ => None,
    }));
    const IPHONE: &str = "/Users/me/iPhone17,3.ipsw";
    const CLOUDOS: &str = "https://example.test/cloudOS.ipsw";
    let w = setup(SetupOptions { mac, iphone_source: Some(IPHONE), cloudos_source: Some(CLOUDOS), ..Default::default() }).await;
    assert_eq!(w.template_fix().as_deref(), Some("vphone-template"));
    let (progress, on_progress) = progress_log();
    w.host.ensure_ready(&signal(), on_progress, Some(&["vphone-template".to_owned()])).await.unwrap();
    let sudo = w.mac.execs.borrow().iter().find(|exec| exec.command == "/usr/bin/sudo").map(|exec| exec.args.clone()).unwrap();
    let expected = ["-n", VPHONE_CLI_PATH, "vm", "create", "orq-base", "--iphone-source", IPHONE, "--cloudos-source", CLOUDOS, "--skip-first-boot"];
    assert_eq!(sudo, expected);
    assert!(progress.borrow().iter().any(|step| step.log_line.as_deref() == Some("downloading 10%")));
    assert_eq!(progress.borrow().last().map(|step| step.state), Some(DeviceHostProgressState::Done));
    assert!(w.host.readiness().ready);
    w.close().await;
}

/// "the template job refuses an IPSW source vphone-cli could read as an option, before anything runs"
#[rt::test]
async fn the_template_job_refuses_an_ipsw_source_vphone_cli_could_read_as_an_option_before_anything_runs() {
    let mac = elevated(answering(|command, args| match (command, args) {
        (VPHONE_CLI_PATH, "vm template list --json") => Some(FakeAnswer::stdout(r#"{"templates":[]}"#)),
        (VPHONE_CLI_PATH, "vm list --json") => Some(FakeAnswer::stdout("[]")),
        _ => None,
    }));
    let sources = (Some("--help"), Some("https://example.test/cloudOS.ipsw"));
    let w = setup(SetupOptions { mac, iphone_source: sources.0, cloudos_source: sources.1, ..Default::default() }).await;
    assert_eq!(w.template_fix().as_deref(), Some("vphone-template"));
    let ensured = w.host.ensure_ready(&signal(), Rc::new(|_| {}), Some(&["vphone-template".to_owned()])).await;
    assert!(refusal(ensured).1.contains("absolute path on the Mac or an https:// URL"));
    assert!(!w.mac.execs.borrow().iter().any(|exec| exec.command == "/usr/bin/sudo"));
    w.close().await;
}

/// "after a restart the host reattaches to a running VM from its record"
#[rt::test]
async fn after_a_restart_the_host_reattaches_to_a_running_vm_from_its_record() {
    let dir = temp_dir("orq-vphone-");
    let token = "a".repeat(64);
    let vphoned = start_fake_vphoned(FakeVphonedOptions { token: token.clone(), rpc: rpc(), ..Default::default() }).await.unwrap();
    write_record(&dir, "lease9", vphoned.port, &token);
    let active = lease("lease9", "orq-lease9");
    let w = setup(SetupOptions { leases: vec![active.clone()], dir: Some(dir), ..Default::default() }).await;
    let host = w.host.clone();
    until(w.host.clone(), async || host.list_devices(None).await.unwrap().iter().any(|device| device.id == "orq-lease9" && device.booted)).await;
    let snapshot = w.act(&active, json!({ "action": "snapshot" })).await.unwrap();
    assert!(snapshot.text.unwrap().contains("About"));
    assert!(snapshot.refs.unwrap().contains_key("e1"));
    assert!(!w.launched());
    w.close().await;
    vphoned.close().await;
}

/// "a VM that does not answer after a restart keeps neither the others nor a cancelled list waiting"
#[rt::test]
async fn a_vm_that_does_not_answer_after_a_restart_keeps_nobody_waiting() {
    let dir = temp_dir("orq-vphone-");
    let token = "a".repeat(64);
    let answer = Deferred::new();
    let options = || FakeVphonedOptions { token: token.clone(), rpc: rpc(), ..Default::default() };
    let silent = start_fake_vphoned(FakeVphonedOptions { health_after: Some(answer.clone()), ..options() }).await.unwrap();
    let live = start_fake_vphoned(options()).await.unwrap();
    write_record(&dir, "lease11", silent.port, &token);
    write_record(&dir, "lease12", live.port, &token);
    let leases = vec![lease("lease11", "orq-lease11"), lease("lease12", "orq-lease12")];
    let w = setup(SetupOptions { leases, dir: Some(dir), ..Default::default() }).await;
    live.wait_for_call("device.screen", 0).await;
    assert!(!w.logs.text().contains("did not answer after a restart"), "the silent VM was still being tried");
    let caller = AbortController::new();
    caller.abort_with(Error::new("gone"));
    assert_eq!(w.host.list_devices(Some(&caller.signal())).await.unwrap_err().message(), "gone");
    answer.resolve(());
    let mut devices: Vec<_> = w.host.list_devices(None).await.unwrap().into_iter().map(|device| device.id).collect();
    devices.sort();
    assert_eq!(devices, ["orq-lease11", "orq-lease12"]);
    w.close().await;
    silent.close().await;
    live.close().await;
}

/// "a VM that did not answer once after a restart is attached the next time the devices are listed"
#[rt::test]
async fn a_vm_that_did_not_answer_once_after_a_restart_is_attached_the_next_time_the_devices_are_listed() {
    let dir = temp_dir("orq-vphone-");
    let token = "a".repeat(64);
    let options = FakeVphonedOptions { token: token.clone(), rpc: rpc(), unhealthy_first: 1, ..Default::default() };
    let vphoned = start_fake_vphoned(options).await.unwrap();
    write_record(&dir, "lease10", vphoned.port, &token);
    let w = setup(SetupOptions { leases: vec![lease("lease10", "orq-lease10")], dir: Some(dir), ..Default::default() }).await;
    // The first attempt may still be running: this joins it.
    w.host.list_devices(None).await.unwrap();
    let devices = w.host.list_devices(None).await.unwrap();
    assert_eq!(devices.iter().map(|device| (device.id.as_str(), device.booted)).collect::<Vec<_>>(), [("orq-lease10", true)]);
    assert!(w.logs.text().contains("did not answer after a restart"));
    w.close().await;
    vphoned.close().await;
}
