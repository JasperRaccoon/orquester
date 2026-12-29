//! Port of apps/daemon/src/devices/hosts/box/host.test.ts. `Setup` and its helpers also serve `simslim_host_test.rs`.
use super::super::testing::{FakeArchiveListing, FakeMacBox, FakeMacBoxOptions, FakeSim, FakeSimState};
use super::*;
use orq_boxes_1::boxes::contracts::BoxProcess;
use orq_config_3::config_pkg::DEFAULT_DEVICES_SETTINGS;
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolStatus};
use rt::abort::AbortController;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};

pub(super) const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-0";

/// The agent-device CLI "installed" on this machine.
struct LocalCli(String);
#[async_trait(?Send)]
impl DeviceToolchain for LocalCli {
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

fn box_record(overrides: &Value) -> Rc<StoredBox> {
    let mut record = json!({
        "id": "mac1",
        "purpose": "device-host",
        "kind": "macos",
        "provider": "blacksmith",
        "region": "blacksmith",
        "size": "6vcpu",
        "sizeLabel": "6 vCPU M4 · 24 GB",
        "name": "orq-mac1",
        "hourlyUsd": 4.8,
        "createdAt": "2026-10-27T10:00:00.000Z",
        "readyAt": "2026-10-27T10:02:00.000Z",
        "deadlineAt": "2026-10-27T14:00:00.000Z",
        "state": "ready"
    });
    for (key, value) in overrides.as_object().unwrap() {
        record[key] = value.clone();
    }
    Rc::new(json::from_value(record).unwrap())
}

pub(super) fn lease(id: &str, device_id: &str) -> StoredDeviceLease {
    json::from_value(json!({
        "id": id,
        "threadId": "t1",
        "hostId": "box:mac1",
        "deviceId": device_id,
        "platform": "ios",
        "profile": "iphone-17-pro",
        "name": "iPhone 17 Pro",
        "osVersion": "iOS 27.0",
        "state": "ready",
        "controller": "agent",
        "openedBy": "agent",
        "createdAt": "2026-10-27T10:05:00.000Z",
        "lastUsedAt": "2026-10-27T10:05:00.000Z"
    }))
    .unwrap()
}

/// `setImmediate`: what is ready runs.
pub(super) async fn turn() {
    rt::promise::after_microtasks(20).await;
}

pub(super) async fn until(check: impl Fn() -> bool, what: &str) {
    for _ in 0..500 {
        if check() {
            return;
        }
        turn().await;
    }
    panic!("timed out waiting for {what}");
}

pub(super) fn boot_request(lease_id: &str, profile: &str) -> DeviceBootRequest {
    DeviceBootRequest { lease_id: lease_id.to_owned(), profile: device_profile(profile).unwrap().clone(), device_id: None, fresh: true }
}

pub(super) fn signal() -> AbortSignal {
    AbortController::new().signal()
}

/// One progress step after another.
pub(super) fn steps() -> (Rc<RefCell<Vec<String>>>, Option<ProgressFn>) {
    let steps: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = steps.clone();
    (steps, Some(Rc::new(move |progress: DeviceHostProgress| sink.borrow_mut().push(progress.step))))
}

/// A fake Mac and what its hosts see here; the clock starts at 2026-10-27T11:00Z.
pub(super) struct Setup {
    app_dir: TempDir,
    pub(super) mac: Rc<FakeMacBox>,
    pub(super) leases: Rc<RefCell<Vec<StoredDeviceLease>>>,
    pub(super) settings: Rc<RefCell<DevicesSettings>>,
    local_cli: String,
}
impl Setup {
    pub(super) fn new(options: FakeMacBoxOptions) -> Self {
        rt::time::mock_now(rt::date::parse_ms("2026-10-27T11:00:00.000Z").unwrap());
        let app_dir = temp_dir("orq-box-host-");
        let local_cli = app_dir.write("agent-device.mjs", "");
        let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
        settings.ios.enabled = true;
        Self { app_dir, mac: FakeMacBox::new(options), leases: Rc::default(), settings: Rc::new(RefCell::new(settings)), local_cli }
    }
    fn deps(&self, record: &Value) -> BoxDeviceHostDeps {
        let (connection, record) = (self.mac.connection(), box_record(record));
        let (settings, leases) = (self.settings.clone(), self.leases.clone());
        BoxDeviceHostDeps {
            box_id: "mac1".to_owned(),
            kind: DeviceHostKind::Box,
            label: "Mac host (Blacksmith, 6 vCPU M4)".to_owned(),
            app_dir: self.app_dir.path().to_owned(),
            toolchain: Some(Rc::new(LocalCli(self.local_cli.clone()))),
            record: Rc::new(move || Some(record.clone())),
            connection: Rc::new(move || Some(connection.clone())),
            settings: Rc::new(move || settings.borrow().clone()),
            active_leases: Rc::new(move || leases.borrow().clone()),
            destroy_box: None,
            logger: rt::console::silent(),
            fetch: Some(self.mac.fetch()),
            sibling_load: None,
            direct_gate: None,
            predecessor: None,
        }
    }
    pub(super) fn host(&self) -> Rc<BoxDeviceHost> {
        BoxDeviceHost::new(self.deps(&json!({})))
    }
    /// The owner's own Mac.
    pub(super) fn own(&self) -> Rc<BoxDeviceHost> {
        let deps = self.deps(&json!({ "provider": "byo", "purpose": "machine" }));
        BoxDeviceHost::new(BoxDeviceHostDeps { kind: DeviceHostKind::Byo, label: "Studio (your Mac)".to_owned(), ..deps })
    }
    /// The runner warm-up persisted its marker.
    pub(super) async fn warmed(&self) {
        until(|| self.mac.files.borrow().keys().any(|path| path.ends_with("/apple-runner-warmed")), "the persisted runner warmup").await;
    }
    pub(super) fn logged(&self, line: &str) -> bool {
        self.log_has(|entry| entry == line)
    }
    pub(super) fn log_has(&self, check: impl Fn(&str) -> bool) -> bool {
        self.mac.log.borrow().iter().any(|line| check(line))
    }
    pub(super) fn clear_log(&self) {
        self.mac.log.borrow_mut().clear();
    }
    pub(super) fn sim(&self, udid: &str) -> FakeSim {
        self.mac.sims.borrow().get(udid).cloned().unwrap()
    }
    pub(super) fn add_sim(&self, udid: &str, name: &str, state: FakeSimState, slim: bool) {
        let sim = FakeSim { udid: udid.to_owned(), name: name.to_owned(), state, runtime_id: RUNTIME.to_owned(), slim };
        self.mac.sims.borrow_mut().insert(udid.to_owned(), sim);
    }
    async fn prepared(&self, host: &BoxDeviceHost) -> Vec<DeviceHostProgress> {
        let progress: Rc<RefCell<Vec<DeviceHostProgress>>> = Rc::default();
        let sink = progress.clone();
        host.ensure_ready(&signal(), Rc::new(move |entry| sink.borrow_mut().push(entry)), None).await.unwrap();
        self.warmed().await;
        progress.take()
    }
    fn first(&self, check: impl Fn(&str) -> bool) -> Option<usize> {
        self.mac.log.borrow().iter().position(|line| check(line))
    }
    fn last(&self, line: &str) -> Option<usize> {
        self.mac.log.borrow().iter().rposition(|entry| entry == line)
    }
}

fn code_of(error: &Error) -> DeviceErrorCodeOrGeneric {
    error.downcast_ref::<DeviceError>().unwrap().code
}

/// prepares a fresh Mac: probe, tool install, hub, agent-device, then warms the runner
#[rt::test(paused)]
async fn prepares_a_fresh_mac_probe_tool_install_hub_agent_device_then_warms_the_runner() {
    let setup = Rc::new(Setup::new(FakeMacBoxOptions::default()));
    let mac = setup.mac.clone();
    let publish_hub = Deferred::new();
    *mac.hub_state_ready.borrow_mut() = Some(publish_hub.promise());
    let host = setup.host();
    assert_eq!(host.state().status, DeviceHostStatus::Starting);
    let preparing = {
        let (setup, host) = (setup.clone(), host.clone());
        rt::spawn(async move { setup.prepared(&host).await })
    };
    until(|| mac.hub.borrow().as_ref().is_some_and(|hub| hub.running), "the hub process start").await;
    turn().await;
    assert_eq!(host.state().status, DeviceHostStatus::Starting, "a process without a published hub endpoint is not ready");
    publish_hub.resolve(());
    turn().await;
    rt::time::advance(500).await;
    let progress = preparing.await;

    assert!(setup.logged("install-tools"));
    assert_eq!(host.state().status, DeviceHostStatus::Ready);
    assert!(host.readiness().ready);
    assert_eq!(host.hub_origin(), Some(format!("http://127.0.0.1:{}", mac.hub_port + 1000)));
    assert_eq!(host.hub_token().as_deref(), Some(mac.hub_token));
    assert_eq!(host.stream_capabilities(), Some(DeviceHostStreamInfo { ios_h264: false }));
    assert!(progress.iter().any(|entry| entry.step == "ready" && entry.percent == Some(100.0)));
    // The actions layer runs agent-device here, against the box's daemon through the config file.
    let command = AgentDeviceCommand { command: rt::process::node_path(), args: vec![setup.local_cli.clone()], ..Default::default() };
    assert_eq!(BoxDeviceHost::agent_device_command(&host).unwrap(), command);

    // Warm-up: a scratch simulator opens Settings and snapshots through this host's daemon, then goes.
    let started = setup.last("agent-device-start").unwrap();
    let warm = mac.log.borrow()[started + 1..].to_vec();
    let create = "simctl create orq-warm-runner com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max com.apple.CoreSimulator.SimRuntime.iOS-27-0";
    assert!(warm.iter().any(|line| line.starts_with(create)));
    assert!(warm.iter().any(|line| line.starts_with("agent-device open com.apple.Preferences --platform ios --udid ")));
    assert!(warm.iter().any(|line| line == "agent-device snapshot -i --session orq-warm"));
    assert_eq!(mac.sims.borrow().len(), 0);

    // Once per box: a restarted daemon's host does not warm again.
    host.dispose().await.unwrap();
    setup.clear_log();
    let again = setup.host();
    setup.prepared(&again).await;
    mac.drain().await;
    assert!(!setup.log_has(|line| line.contains("orq-warm-runner")), "warmed once per box");
}

/// skips the runner build on a Blacksmith box that restored the runner cache
#[rt::test(paused)]
async fn skips_the_runner_build_on_a_blacksmith_box_that_restored_the_runner_cache() {
    let setup = Setup::new(FakeMacBoxOptions { tools_installed: true, ..Default::default() });
    setup.mac.dirs.borrow_mut().insert("/Users/runner/.agent-device/apple-runner/derived/ios-simulator".to_owned());
    let host = setup.host();
    setup.prepared(&host).await;
    assert!(!setup.log_has(|line| line.contains("orq-warm-runner")));
    let files = setup.mac.files.borrow();
    let marker = &files["/var/lib/orquester/devices/apple-runner-warmed"];
    assert!(rt::re!(r"^agent-device \S+; Xcode 26\.6").test(marker), "{marker}");
}

/// never puts a token in argv or env, and writes the agent-device config 0600
#[rt::test(paused)]
async fn never_puts_a_token_in_argv_or_env_and_writes_the_agent_device_config_0600() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let mac = &setup.mac;
    let host = setup.host();
    setup.prepared(&host).await;
    for exec in &*mac.execs.borrow() {
        let text = json::stringify(&json!({ "args": exec.args, "env": exec.env, "command": exec.command }));
        assert!(!text.contains(mac.hub_token) && !text.contains(mac.agent_token), "a token leaked into {}", exec.command);
    }
    let execs = mac.execs.borrow().clone();
    let hub = execs.iter().find(|exec| exec.detach.as_ref().is_some_and(|detach| detach.proc_id == "orq-devices-hub")).unwrap();
    assert!(hub.env_unset.as_ref().unwrap().iter().any(|name| name == "EXPO_DEVICE_HUB_SESSION_TOKEN"));

    let file = host.agent_device_config_path().unwrap();
    assert_eq!(file, setup.app_dir.join("daemon/devices/hosts/box-mac1/agent-device.json"));
    let config = json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap();
    let base_url = format!("http://127.0.0.1:{}", mac.agent_port + 1000);
    assert_eq!(config, json!({ "daemonBaseUrl": base_url, "daemonAuthToken": mac.agent_token }));
    assert_eq!(sync::stat(&file).unwrap().mode & 0o777, 0o600);
    assert_eq!(sync::stat(&posix::dirname(&file)).unwrap().mode & 0o777, 0o700);

    host.dispose().await.unwrap();
    assert!(!sync::exists(&file));
}

/// skips the install when the cache restored the tools, and reattaches a running hub after a restart
#[rt::test(paused)]
async fn skips_the_install_when_the_cache_restored_the_tools_and_reattaches_a_running_hub_after_a_restart() {
    let setup = Setup::new(FakeMacBoxOptions { tools_installed: true, ..Default::default() });
    let first = setup.host();
    setup.prepared(&first).await;
    assert!(!setup.logged("install-tools"));
    first.dispose().await.unwrap();

    setup.clear_log();
    let second = setup.host();
    second.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap();
    assert!(!setup.log_has(|line| line.starts_with("hub-start")), "the running hub is reused");
    assert_eq!(second.hub_token().as_deref(), Some(setup.mac.hub_token));
    assert_eq!(second.state().status, DeviceHostStatus::Ready);
}

/// boots a lease's simulator: create from the profile, boot, bootstatus, a real frame, serve-sim
#[rt::test(paused)]
async fn boots_a_leases_simulator_create_from_the_profile_boot_bootstatus_a_real_frame_serve_sim() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    setup.clear_log();
    *setup.mac.frames.borrow_mut() = vec![24_000];
    let pending = {
        let host = host.clone();
        rt::spawn(async move { host.boot(boot_request("L1", "iphone-17-pro"), &signal(), None).await })
    };
    until(|| setup.log_has(|line| line.starts_with("frame ")), "the host checking for a rendered frame").await;
    // Let that command finish; otherwise even an early-ready regression is still awaiting I/O.
    turn().await;
    turn().await;
    assert!(!pending.is_settled(), "the boot logo does not make the lease ready");
    *setup.mac.frames.borrow_mut() = vec![2_400_000];
    rt::time::advance(TIMING.frame_poll_ms as u64).await;
    let result = pending.await.unwrap();
    let udid = &result.device_id;
    assert!(setup.logged("simctl create orq-L1 com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro com.apple.CoreSimulator.SimRuntime.iOS-27-0"));
    let start = format!("hub /vendor/serve-sim/grid/api/start {udid}");
    assert!(setup.first(|line| line == start).unwrap() > setup.last(&format!("frame {udid}")).unwrap());
    assert_eq!(result.stream, DeviceStreamInfo { kind: DeviceStreamKind::ServeSim, device_param: udid.clone() });
    assert_eq!(result.os_version, "iOS 27.0");
    assert_eq!(setup.sim(udid).state, FakeSimState::Booted);

    let mine = lease("L1", udid);
    *setup.leases.borrow_mut() = vec![mine.clone()];
    let devices = host.list_devices(None).await.unwrap();
    let shown: Vec<_> = devices.iter().map(|device| (device.id.as_str(), device.profile.as_deref(), device.booted)).collect();
    assert_eq!(shown, [(udid.as_str(), Some("iphone-17-pro"), true)]);
    assert_eq!((host.capacity().used, host.capacity().total), (1, 3));

    setup.clear_log();
    host.release(&mine, DeviceReleaseOptions { shutdown: false }).await.unwrap();
    assert_eq!(setup.mac.sims.borrow().len(), 0);
}

/// boots one simulator at a time per host
#[rt::test(paused)]
async fn boots_one_simulator_at_a_time_per_host() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    setup.clear_log();
    let (steps, on_progress) = steps();
    let boot = |lease_id: &'static str, on_progress: Option<ProgressFn>| {
        let host = host.clone();
        rt::spawn(async move { host.boot(boot_request(lease_id, "iphone-17-pro"), &signal(), on_progress).await })
    };
    let (a, b) = (boot("A", None), boot("B", on_progress));
    let (a, b) = (a.await.unwrap(), b.await.unwrap());
    // The second boot starts after the first one's last frame check.
    let second = setup.first(|line| line == format!("simctl boot {}", b.device_id)).unwrap();
    assert!(second > setup.last(&format!("frame {}", a.device_id)).unwrap());
    assert!(steps.borrow().iter().any(|step| step == "boot-queue"));
}

/// refuses a profile this Xcode has no simulator for, and cleans up a failed boot
#[rt::test(paused)]
async fn refuses_a_profile_this_xcode_has_no_simulator_for_and_cleans_up_a_failed_boot() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    let refused = host.boot(boot_request("L2", "iphone-duo"), &signal(), None).await.unwrap_err();
    assert_eq!(code_of(&refused), DeviceErrorCodeOrGeneric::PlatformNotReady);
    assert!(refused.message().contains("iPhone Duo"), "{refused:?}");
    *setup.mac.fail_next.borrow_mut() = Some("boot".to_owned());
    let failed = host.boot(boot_request("L3", "iphone-17-pro"), &signal(), None).await.unwrap_err();
    assert!(failed.message().contains("simctl boot failed"), "{failed:?}");
    assert_eq!(setup.mac.sims.borrow().len(), 0, "the failed lease's simulator was deleted");
}

/// deletes leftover simulators of leases that are gone when it prepares
#[rt::test(paused)]
async fn deletes_leftover_simulators_of_leases_that_are_gone_when_it_prepares() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    setup.add_sim("OLD", "orq-gone-lease", FakeSimState::Booted, false);
    setup.add_sim("KEEP", "orq-L9", FakeSimState::Booted, false);
    setup.add_sim("MINE", "My iPhone", FakeSimState::Shutdown, false);
    *setup.leases.borrow_mut() = vec![lease("L9", "KEEP")];
    let host = setup.host();
    setup.prepared(&host).await;
    let mut left: Vec<String> = setup.mac.sims.borrow().keys().cloned().collect();
    left.sort();
    assert_eq!(left, ["KEEP", "MINE"]);
}

/// uploads a zipped build and resolves the .app inside
#[rt::test(paused)]
async fn uploads_a_zipped_build_and_resolves_the_app_inside() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    setup.clear_log();
    let DeviceUploadedFile { path } = host.upload_file(Readable::from_chunks(["zip"]), "../Demo App.zip", None).await.unwrap();
    let written = setup.mac.log.borrow()[0].trim_start_matches("write ").to_owned();
    assert!(rt::re!(r"^\/var\/lib\/orquester\/devices\/uploads\/[0-9a-f-]{36}\/Demo_App\.zip$").test(&written), "{written}");
    assert!(path.starts_with(&format!("{}/unpacked/", posix::dirname(&written))), "{path}");
    assert!(path.ends_with("/unpacked/Payload/Demo.app"), "{path}");
}

/// refuses an archive with an entry or a link outside it, before unpacking anything
#[rt::test(paused)]
async fn refuses_an_archive_with_an_entry_or_a_link_outside_it_before_unpacking_anything() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    let outside = "drwxr-xr-x  0 runner staff 0 Oct 27 07:32 Payload/\nlrwxr-xr-x  0 runner staff 0 Oct 27 07:32 Payload/Demo.app/evil -> /Users/runner/.ssh\n";
    *setup.mac.archive_listing.borrow_mut() =
        FakeArchiveListing { names: "Payload/\nPayload/Demo.app/evil\n".to_owned(), verbose: outside.to_owned() };
    setup.clear_log();
    let refused = host.upload_file(Readable::from_chunks(["zip"]), "Evil.ipa", None).await.unwrap_err();
    assert_eq!(code_of(&refused), DeviceErrorCodeOrGeneric::InvalidArgument);
    assert!(refused.message().contains("points outside"), "{refused:?}");
    assert!(!setup.log_has(|line| ["ditto", "mkdir", "tar"].iter().any(|command| line.starts_with(command))));
    *setup.mac.archive_listing.borrow_mut() = FakeArchiveListing {
        names: "../../Library/LaunchAgents/x.plist\n".to_owned(),
        verbose: "-rw-r--r--  0 runner staff 3 Oct 27 07:32 ../../Library/LaunchAgents/x.plist\n".to_owned(),
    };
    let refused = host.upload_file(Readable::from_chunks(["tar"]), "Evil.tar.gz", None).await.unwrap_err();
    assert!(is_device_error(&refused) && refused.message().contains("points outside"), "{refused:?}");
    assert!(!setup.log_has(|line| line.starts_with("ditto") || line.starts_with("tar")));
}

/// runs simctl, refuses adb, and reports unreachable while the link is down
#[rt::test(paused)]
async fn runs_simctl_refuses_adb_and_reports_unreachable_while_the_link_is_down() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    let listed = host.run(DeviceHostTool::Simctl, &strings(&["list", "-j", "devices"]), DeviceRunOptions::default()).await.unwrap();
    assert_eq!(listed.exit_code, 0);
    let refused = host.run(DeviceHostTool::Adb, &strings(&["devices"]), DeviceRunOptions::default()).await.unwrap_err();
    assert_eq!(code_of(&refused), DeviceErrorCodeOrGeneric::InvalidArgument);
    setup.mac.set_connected(false);
    assert_eq!(host.state().status, DeviceHostStatus::Unreachable);
    let refused = host.boot(boot_request("L4", "iphone-17-pro"), &signal(), None).await.unwrap_err();
    assert!(refused.message().contains("unreachable"), "{refused:?}");
    setup.mac.set_connected(true);
    assert_eq!(host.state().status, DeviceHostStatus::Ready);
}

/// streams H.264 on a physical Mac and fails clearly without Node 22
#[rt::test(paused)]
async fn streams_h264_on_a_physical_mac_and_fails_clearly_without_node_22() {
    let setup = Setup::new(FakeMacBoxOptions { vm: Some(false), ..Default::default() });
    let physical = setup.own();
    setup.prepared(&physical).await;
    assert_eq!(physical.stream_capabilities(), Some(DeviceHostStreamInfo { ios_h264: true }));
    assert!(setup.log_has(|line| line.starts_with("hub-start") && line.ends_with("--transport h264")));
    physical.stop_helpers().await.unwrap();
    assert_eq!(physical.state().status, DeviceHostStatus::NeedsSetup);
    assert_eq!(physical.hub_origin(), None);
    assert!(!setup.mac.agent_running.get());

    let setup = Setup::new(FakeMacBoxOptions { node_version: Some(Some("v20.1.0".to_owned())), ..Default::default() });
    let old = setup.host();
    let refused = old.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap_err();
    assert!(refused.message().contains("Node.js 22 or newer (it has v20.1.0)"), "{refused:?}");
    assert_eq!(old.state().status, DeviceHostStatus::Failed);
}

/// stopped while it prepares, ends the prepare and leaves no helper, forward or config behind
#[rt::test(paused)]
async fn stopped_while_it_prepares_ends_the_prepare_and_leaves_no_helper_forward_or_config_behind() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.own();
    let stopped: Rc<RefCell<Option<Promise<()>>>> = Rc::default();
    let (stopping, mac_host) = (stopped.clone(), host.clone());
    let on_progress: ProgressFn = Rc::new(move |entry| {
        if entry.step == "hub" && stopping.borrow().is_none() {
            let host = mac_host.clone();
            let stop = rt::spawn(async move {
                host.stop_helpers().await.unwrap();
                host.dispose().await.unwrap();
            });
            *stopping.borrow_mut() = Some(stop);
        }
    });
    let error = host.ensure_ready(&signal(), on_progress, None).await.unwrap_err();
    assert_eq!(code_of(&error), DeviceErrorCodeOrGeneric::Cancelled);
    let stopped = stopped.take().unwrap();
    stopped.await;
    assert!(setup.mac.hub.borrow().is_none());
    assert_eq!((setup.mac.agent_running.get(), setup.mac.forwards()), (false, vec![]));
    assert!(!sync::exists(&setup.app_dir.join("daemon/devices/hosts/box-mac1/agent-device.json")));
    let error = host.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap_err();
    assert!(error.message().contains("no longer a device host"), "{error}");
}

/// stopped while it warms the runner, ends the warm-up: nothing starts agent-device again
#[rt::test(paused)]
async fn stopped_while_it_warms_the_runner_ends_the_warm_up_nothing_starts_agent_device_again() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.own();
    let release = Deferred::new();
    *setup.mac.hold_boot_status.borrow_mut() = Some(release.promise());
    host.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap();
    until(|| setup.log_has(|line| line.starts_with("simctl bootstatus ")), "the warm-up's simulator boot").await;
    let stopping = host.clone();
    let stopped = rt::spawn(async move { stopping.stop_helpers().await.unwrap() });
    turn().await;
    release.resolve(());
    stopped.await;
    setup.mac.drain().await;
    let log = setup.mac.log.borrow();
    let agent_device: Vec<&String> = log.iter().filter(|line| line.starts_with("agent-device ")).collect();
    assert!(matches!(&agent_device[..], [stop] if stop.starts_with("agent-device daemon stop ")), "{agent_device:?}");
    assert_eq!(setup.mac.sims.borrow().len(), 0);
}

/// drains near its box's time limit
#[rt::test(paused)]
async fn drains_near_its_boxs_time_limit() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = BoxDeviceHost::new(setup.deps(&json!({ "deadlineAt": "2026-10-27T11:10:00.000Z" })));
    let draining = DeviceHostPoolInfo { draining: true, drain_reason: Some(DeviceHostDrainReason::Deadline), warm: false, idle_since: None };
    assert_eq!(host.pool(), Some(draining));
    assert_eq!(setup.host().pool(), None);
}

/// Not in the TS suite: the link reports the hub's pid after the exec, and its exit still ends the host's readiness.
#[rt::test(paused)]
async fn the_hub_stopping_later_leaves_the_host_needing_setup_until_it_starts_again() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    let host = setup.host();
    setup.prepared(&host).await;
    let hub = setup.mac.hub.borrow().clone().unwrap();
    hub.proc.kill(None);
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    let detail = "The device hub stopped (exit SIGTERM). It starts again when a device is opened.";
    assert_eq!(host.state().detail.as_deref(), Some(detail));
    assert_eq!(host.hub_origin(), None);

    host.ensure_ready(&signal(), Rc::new(|_| ()), None).await.unwrap();
    assert_eq!(host.state().status, DeviceHostStatus::Ready);
    assert!(host.hub_origin().is_some());
}

/// Not in the TS suite: a cancelled wait for the hub answers what Node's timers do, with the reason as its cause.
#[rt::test(paused)]
async fn cancelling_while_the_hub_starts_answers_the_abort_of_nodes_timers() {
    let setup = Setup::new(FakeMacBoxOptions::default());
    *setup.mac.hub_state_ready.borrow_mut() = Some(Deferred::new().promise());
    let (host, abort) = (setup.host(), AbortController::new());
    let preparing = {
        let (host, signal) = (host.clone(), abort.signal());
        rt::spawn(async move { host.ensure_ready(&signal, Rc::new(|_| ()), None).await })
    };
    until(|| setup.mac.hub.borrow().as_ref().is_some_and(|hub| hub.running), "the hub process start").await;
    turn().await;
    turn().await;
    abort.abort_with(Error::new("closed"));
    let cancelled = preparing.await.unwrap_err();
    assert_eq!((cancelled.name(), cancelled.message()), ("AbortError", "The operation was aborted"));
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    assert_eq!(host.state().detail.as_deref(), Some("Preparing the host was cancelled."));
}
