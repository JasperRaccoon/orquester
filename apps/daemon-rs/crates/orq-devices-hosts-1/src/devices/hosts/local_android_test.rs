//! Port of apps/daemon/src/devices/hosts/local-android.test.ts.
use super::*;
use orq_api_5::api_pkg::{DEFAULT_DEVICES_SETTINGS, DeviceFormFactor};
use orq_devices_2::devices::toolchain::{DEVICE_TOOL_VERSIONS, DeviceToolchainDeps, create_device_toolchain};
use rt::abort::AbortController;
use rt::console::silent;
use rt::fetch::{Response, fetch_fn, override_fetch};
use rt::process::{ChildProcess, SpawnOptions, Stdio, node_path, spawn};
use rt::testing::{TempDir, temp_dir, write as touch};

/// serial → process, for the fake `adb emu kill`; whatever is left is killed when the test ends.
#[derive(Clone, Default)]
struct Emulators(Rc<RefCell<IndexMap<String, Reaped>>>);
struct Reaped(ChildProcess);
impl Drop for Reaped {
    fn drop(&mut self) {
        self.0.kill(SIGKILL);
    }
}
impl Emulators {
    fn add(&self, serial: &str, child: &ChildProcess) {
        self.0.borrow_mut().insert(serial.to_owned(), Reaped(child.clone()));
    }
}

struct Harness {
    app_dir: TempDir,
    host: Rc<LocalAndroidHost>,
    exec: Rc<RefCell<Vec<Vec<String>>>>,
    leases: Rc<RefCell<Vec<StoredDeviceLease>>>,
    emulators: Emulators,
}
impl Harness {
    /// Another toolchain over the same appdir: its layout, env and paths.
    fn toolchain(&self) -> Rc<dyn LocalDeviceToolchain> {
        create_device_toolchain(DeviceToolchainDeps { npm_cli: Some(None), ..DeviceToolchainDeps::new(self.app_dir.path(), Env::new()) })
    }
    async fn close(self) {
        self.host.dispose().await.unwrap();
    }
}

#[derive(Default)]
struct HarnessOptions {
    no_java: bool,
    sdk: bool,
}

/// What `avdmanager create avd` leaves.
async fn make_avd(args: &[String], config: &str) {
    let after = |flag: &str| args[args.iter().position(|arg| arg == flag).unwrap() + 1].clone();
    let path = after("--path");
    touch(&join(&[&path, "config.ini"]), config);
    touch(&join(&[&dirname(&path), &format!("{}.ini", after("--name"))]), "");
}

async fn harness(options: HarnessOptions) -> Harness {
    let app_dir = temp_dir("orq-devices-local-");
    let calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let emulators = Emulators::default();
    let (seen, running) = (calls.clone(), emulators.clone());
    let exec: ExecFn = Rc::new(move |command, args, _| {
        let name = basename(&command);
        seen.borrow_mut().push(std::iter::once(&name).chain(&args).cloned().collect());
        let running = running.clone();
        Box::pin(async move {
            let answer = |exit_code: i64, stdout: &str, stderr: &str| ExecResult { exit_code, stdout: stdout.into(), stderr: stderr.into(), ..Default::default() };
            Ok(match name.as_str() {
                "ffmpeg" => answer(0, " V....D libx264  libx264 H.264", ""),
                "java" if options.no_java => answer(-1, "", "ENOENT"),
                "java" => answer(0, "", "openjdk version \"17\""),
                "adb" if args.get(2).is_some_and(|arg| arg == "emu") && args.get(3).is_some_and(|arg| arg == "kill") => {
                    if let Some(emulator) = running.0.borrow().get(&args[1]) {
                        emulator.0.kill(SIGTERM);
                    }
                    answer(0, "OK", "")
                }
                "avdmanager" => {
                    make_avd(&args, "avd.id=<build>\nhw.lcd.width=1080\nhw.lcd.height=2424\n").await;
                    answer(0, "", "")
                }
                _ => answer(0, "", ""),
            })
        })
    });
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    settings.android.enabled = true;
    settings.android.profiles = vec!["pixel-9".into()];
    let leases: Rc<RefCell<Vec<StoredDeviceLease>>> = Rc::default();
    let env = Env::from([("PATH".to_owned(), rt::env::get("PATH").unwrap())]);
    let toolchain = create_device_toolchain(DeviceToolchainDeps {
        exec: Some(exec.clone()),
        node_path: Some(node_path()),
        npm_cli: Some(None),
        ..DeviceToolchainDeps::new(app_dir.path(), env)
    });
    if options.sdk {
        let image = format!("{}/system.img", ANDROID_SYSTEM_IMAGE.replace(';', "/"));
        for file in ["cmdline-tools/latest/bin/sdkmanager", "cmdline-tools/latest/bin/avdmanager", "platform-tools/adb", "emulator/emulator", &image] {
            touch(&join(&[&toolchain.layout().sdk, file]), "");
        }
    }
    let active = leases.clone();
    let host = LocalAndroidHost::new(
        LocalAndroidHostDeps {
            exec: Some(exec),
            probe_kvm: Some(Rc::new(|| Box::pin(async { Ok(KvmProbe::Direct) }))),
            ..LocalAndroidHostDeps::new(toolchain, silent())
        },
        LocalAndroidHostContext { settings: Rc::new(move || settings.clone()), active_leases: Rc::new(move |_| active.borrow().clone()) },
    );
    Harness { app_dir, host, exec: calls, leases, emulators }
}

fn lease(id: &str, device_id: &str) -> StoredDeviceLease {
    StoredDeviceLease {
        id: id.into(),
        thread_id: "t".into(),
        host_id: "local".into(),
        device_id: Some(device_id.into()),
        platform: "android".into(),
        profile: "pixel-9".into(),
        name: "Pixel 9".into(),
        os_version: "Android 15".into(),
        state: "ready".into(),
        controller: "agent".into(),
        opened_by: "agent".into(),
        created_at: "a".into(),
        last_used_at: "b".into(),
        error: None,
        screen: None,
        stream: None,
        extra: Map::new(),
        key_order: Default::default(),
    }
}

/// A stand-in emulator: `sleep` renamed so its comm reads like QEMU, with the appdir marker in its environment.
async fn fake_emulator(app_dir: &str, avd_home: &str) -> ChildProcess {
    let binary = join(&[app_dir, "bin", "qemu-system-x86_64"]);
    fs::mkdir(&dirname(&binary), MkdirOptions::RECURSIVE).await.unwrap();
    // Copied by another process: a test forking beside this one would hold our own descriptor open, and the spawn fail with ETXTBSY.
    let _ = rt::process::exec_file("cp", &["/bin/sleep", &binary], Default::default()).await;
    let env = Env::from([("ANDROID_AVD_HOME".to_owned(), avd_home.to_owned())]);
    let child = spawn(&binary, &["60"], SpawnOptions { env: Some(env), stdio: Stdio::Ignore.into(), detached: true, ..Default::default() }).unwrap();
    child.spawned().await.unwrap();
    child
}

fn record(serial: &str, pid: i64, lease_id: &str) -> EmulatorRecord {
    EmulatorRecord {
        serial: serial.into(),
        pid,
        pgid: Some(pid),
        start_ticks: None,
        console_port: serial[9..].parse().unwrap(),
        grpc_port: 8570,
        profile: "pixel-9".into(),
        avd: "orq-pixel-9".into(),
        lease_id: Some(lease_id.into()),
        golden: false,
        stopping: false,
        started_at: String::new(),
        log_path: String::new(),
    }
}

async fn alive(pid: i64) -> bool {
    is_process_alive(pid, None).await.unwrap()
}
async fn exits(pid: i64, timeout_ms: i64) -> bool {
    wait_for_exit(pid, timeout_ms, None, None).await.unwrap()
}
fn boot_request(lease_id: &str, profile: &DeviceProfile) -> DeviceBootRequest {
    DeviceBootRequest { lease_id: lease_id.into(), profile: profile.clone(), device_id: None, fresh: true }
}
fn code<T>(result: rt::Result<T>) -> String {
    result.err().and_then(|error| error.code().map(str::to_owned)).unwrap_or_default()
}

/// readiness: a fresh appdir needs setup, with a fix action per installable item
#[rt::test]
async fn a_fresh_appdir_needs_setup() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    let readiness = host.refresh_readiness(None).await.unwrap();
    assert!(!readiness.ready);
    let check = |id: &str| readiness.checks.iter().find(|check| check.id == id).unwrap();
    assert_eq!(check("kvm").state, DeviceReadinessState::Ok);
    assert_eq!(check("ffmpeg").state, DeviceReadinessState::Ok);
    assert_eq!(check("android-sdk").fix_action_id.as_deref(), Some("install-android-sdk"));
    assert_eq!(check("avd:pixel-9").fix_action_id.as_deref(), Some("create-avd:pixel-9"));
    assert_eq!(check("tool:expo-device-hub").state, DeviceReadinessState::Missing);
    assert_eq!((host.hub_origin(), host.hub_token(), host.agent_device_config_path()), (None, None, None));
    h.close().await;
}

/// setup: runs the asked fix actions, then names what is still missing; Java blocks SDK installs
#[rt::test]
async fn setup_runs_the_asked_actions() {
    let h = harness(HarnessOptions { sdk: true, ..Default::default() }).await;
    h.host.refresh_readiness(None).await.unwrap();
    let progress: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = progress.clone();
    let on_progress: ProgressFn = Rc::new(move |p| seen.borrow_mut().push(format!("{}:{}", p.step, p.state)));
    let signal = AbortController::new().signal();
    let error = h.host.ensure_ready(&signal, on_progress, Some(&["create-avd:pixel-9".to_owned()])).await.unwrap_err();
    assert_eq!(error.code(), Some("PLATFORM_NOT_READY"));
    assert!(error.message().contains("expo-device-hub"), "{}", error.message());
    assert_eq!(*progress.borrow(), ["avd:pixel-9:running", "avd:pixel-9:done"]);
    let checks = h.host.readiness().checks;
    assert_eq!(checks.iter().find(|check| check.id == "avd:pixel-9").unwrap().state, DeviceReadinessState::Ok);
    assert_ne!(h.host.state().status, DeviceHostStatus::Installing);
    h.close().await;

    let h = harness(HarnessOptions { no_java: true, ..Default::default() }).await;
    h.host.refresh_readiness(None).await.unwrap();
    let error = h.host.ensure_ready(&signal, Rc::new(|_| {}), Some(&["install-android-sdk".to_owned()])).await.unwrap_err();
    assert!(error.message().contains("Java 17"), "{}", error.message());
    h.close().await;
}

/// boot: refused while the host is not ready, and for iOS profiles
#[rt::test]
async fn boot_is_refused_while_not_ready_and_for_ios() {
    let h = harness(HarnessOptions::default()).await;
    h.host.refresh_readiness(None).await.unwrap();
    let profile = DeviceProfile {
        id: "pixel-9".into(),
        platform: DevicePlatform::Android,
        label: "Pixel 9".into(),
        form_factor: DeviceFormFactor::Phone,
        os: "Android 15".into(),
        avd_device: None,
        system_image: None,
        sim_device_types: None,
        model_id: None,
    };
    let signal = AbortController::new().signal();
    assert_eq!(code(h.host.boot(boot_request("L", &profile), &signal, None).await), "PLATFORM_NOT_READY");
    let ios = DeviceProfile { platform: DevicePlatform::Ios, ..profile };
    assert_eq!(code(h.host.boot(boot_request("L", &ios), &signal, None).await), "INVALID_ARGUMENT");
    assert_eq!(code(h.host.run(DeviceHostTool::Simctl, &["list".to_owned()], DeviceRunOptions::default()).await), "INVALID_ARGUMENT");
    h.close().await;
}

/// restart: reattach to an emulator a live lease holds, reap one no lease holds and a stray; release stops it
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_restart_reattaches_and_reaps() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let app_dir = h.app_dir.path();
    let kept = fake_emulator(app_dir, &layout.avd).await;
    let orphan = fake_emulator(app_dir, &layout.avd).await;
    let stray = fake_emulator(app_dir, &layout.avd).await;
    let foreign = fake_emulator(app_dir, "/some/other/appdir/avd").await;
    for (serial, child) in [("emulator-5586", &kept), ("emulator-5588", &orphan), ("stray", &stray), ("foreign", &foreign)] {
        h.emulators.add(serial, child);
    }
    let [kept, orphan, stray, foreign] = [kept, orphan, stray, foreign].map(|child| child.pid.unwrap());
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    let future: Map<String, Value> = [("future".to_owned(), 1.into())].into_iter().collect();
    let state = HostStateFile {
        version: 1,
        hub: Some(HubRecord { pid: 999_999, port: 1, started_at: String::new() }),
        emulators: vec![record("emulator-5586", kept, "live"), record("emulator-5588", orphan, "released")],
        extra: future.clone(),
    };
    write_host_state(&layout.state_file, &state).await.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    host.reattach().await.unwrap();
    assert!(alive(kept).await);
    assert!(exits(orphan, 5_000).await, "the orphan was stopped");
    assert!(exits(stray, 15_000).await, "the stray was stopped");
    assert!(alive(foreign).await, "another appdir's emulator is left alone");
    let state = read_host_state(&layout.state_file).await.unwrap();
    assert_eq!(state.emulators.iter().map(|entry| entry.serial.as_str()).collect::<Vec<_>>(), ["emulator-5586"]);
    assert_eq!(state.hub, None);
    assert_eq!(state.extra, future);
    assert_eq!(host.capacity().used, 1);
    let devices = host.list_devices(None).await.unwrap();
    let listed: Vec<_> = devices.iter().map(|device| (device.id.as_str(), device.booted, device.lease_id.as_deref())).collect();
    assert_eq!(listed, [("emulator-5586", true, Some("live"))]);
    host.release(&lease("other", "emulator-5586"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert!(alive(kept).await, "another lease's release leaves it");
    host.release(&lease("live", "emulator-5586"), DeviceReleaseOptions { shutdown: true }).await.unwrap();
    assert!(exits(kept, 5_000).await);
    assert_eq!(host.capacity().used, 0);
    h.close().await;
}

/// an emulator that dies by itself is no longer listed and frees its slot
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn an_emulator_that_dies_by_itself_frees_its_slot() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let running = fake_emulator(h.app_dir.path(), &layout.avd).await;
    let dying = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &running);
    h.emulators.add("emulator-5588", &dying);
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    let emulators = vec![record("emulator-5586", running.pid.unwrap(), "a"), record("emulator-5588", dying.pid.unwrap(), "b")];
    write_host_state(&layout.state_file, &HostStateFile { emulators, ..empty_host_state() }).await.unwrap();
    h.leases.borrow_mut().extend([lease("a", "emulator-5586"), lease("b", "emulator-5588")]);
    host.reattach().await.unwrap();
    assert_eq!(host.capacity().used, 2);
    dying.kill(SIGKILL);
    assert!(exits(dying.pid.unwrap(), 5_000).await);
    host.start().await.unwrap();
    let devices = host.list_devices(None).await.unwrap();
    assert_eq!(devices.iter().map(|device| device.id.as_str()).collect::<Vec<_>>(), ["emulator-5586"]);
    assert_eq!(host.capacity().used, 1);
    let recorded = read_host_state(&layout.state_file).await.unwrap().emulators;
    assert_eq!(recorded.iter().map(|entry| entry.serial.as_str()).collect::<Vec<_>>(), ["emulator-5586"]);
    h.close().await;
}

/// Runs the test `name` in a process of its own, where few files can be open (descriptors belong to the whole process); false in that process.
fn run_with_few_files(name: &str) -> bool {
    const ALONE: &str = "ORQ_TEST_FEW_FILES";
    if std::env::var_os(ALONE).is_some() {
        return false;
    }
    let name = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let mut sh = std::process::Command::new("sh");
    sh.args(["-c", "ulimit -n 128 && exec \"$0\" \"$@\""]).arg(std::env::current_exe().unwrap()).args([&name, "--exact"]);
    let run = sh.env(ALONE, "1").output().unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
    true
}

/// a running emulator whose process cannot be read (out of file descriptors) keeps its slot and its lease
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn an_emulator_that_cannot_be_read_keeps_its_slot() {
    if run_with_few_files("an_emulator_that_cannot_be_read_keeps_its_slot") {
        return;
    }
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let running = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &running);
    let pid = running.pid.unwrap();
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    let emulators = vec![record("emulator-5586", pid, "live")];
    let hub = Some(HubRecord { pid: 999_999, port: 1, started_at: String::new() });
    write_host_state(&layout.state_file, &HostStateFile { hub: hub.clone(), emulators, ..empty_host_state() }).await.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    // The descriptors run out once the state file is read.
    let open = Rc::new(RefCell::new(Vec::new()));
    let taken = open.clone();
    let reads = rt::testing::on_file_read(move |_, _| {
        while let Ok(file) = std::fs::File::open("/dev/null") {
            taken.borrow_mut().push(file);
        }
    });
    // The records are kept; only the search for strays fails.
    assert_eq!(host.reattach().await.unwrap_err().code(), Some("EMFILE"));
    host.start().await.unwrap();
    drop(reads);
    open.borrow_mut().clear();
    let devices = host.list_devices(None).await.unwrap();
    let listed: Vec<_> = devices.iter().map(|device| (device.id.as_str(), device.lease_id.as_deref())).collect();
    assert_eq!(listed, [("emulator-5586", Some("live"))]);
    assert!(alive(pid).await);
    host.shutdown("emulator-5586", None).await.unwrap();
    assert_eq!(read_host_state(&layout.state_file).await.unwrap().hub, hub, "a hub nobody could ask about stays recorded");
    h.close().await;
}

/// a record that cannot be read at start stops, starts and overwrites nothing; it is read again and reattached to
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_record_that_cannot_be_read_is_read_again() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let running = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &running);
    let pid = running.pid.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    // A dir in its place: the read fails (EISDIR).
    fs::mkdir(&layout.state_file, MkdirOptions::RECURSIVE).await.unwrap();
    assert_eq!(host.reattach().await.unwrap_err().code(), Some("EISDIR"));
    host.start().await.unwrap();
    let refused = host.ensure_ready(&AbortController::new().signal(), Rc::new(|_| {}), Some(&[])).await.unwrap_err();
    assert_eq!(refused.code(), Some("UNAVAILABLE"));
    assert!(refused.message().contains("cannot be read"), "{}", refused.message());
    assert!(fs::stat(&layout.state_file).await.unwrap().is_directory());
    assert!(alive(pid).await);
    fs::rm(&layout.state_file, RmOptions::RECURSIVE).await.unwrap();
    let state = HostStateFile { emulators: vec![record("emulator-5586", pid, "live")], ..empty_host_state() };
    write_host_state(&layout.state_file, &state).await.unwrap();
    host.start().await.unwrap();
    let devices = host.list_devices(None).await.unwrap();
    let listed: Vec<_> = devices.iter().map(|device| (device.id.as_str(), device.lease_id.as_deref())).collect();
    assert_eq!(listed, [("emulator-5586", Some("live"))]);
    assert!(alive(pid).await);
    h.close().await;
}

/// an emulator whose stop failed holds no slot, and a later sample stops it
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn an_emulator_whose_stop_failed_is_stopped_later() {
    if run_with_few_files("an_emulator_whose_stop_failed_is_stopped_later") {
        return;
    }
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let running = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &running);
    let pid = running.pid.unwrap();
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    let state = HostStateFile { emulators: vec![record("emulator-5586", pid, "live")], ..empty_host_state() };
    write_host_state(&layout.state_file, &state).await.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    host.reattach().await.unwrap();
    let mut open = Vec::new();
    while let Ok(file) = std::fs::File::open("/dev/null") {
        open.push(file);
    }
    let failed = host.release(&lease("live", "emulator-5586"), DeviceReleaseOptions { shutdown: true }).await;
    drop(open);
    assert_eq!(failed.unwrap_err().code(), Some("EMFILE"));
    assert_eq!(host.capacity().used, 0);
    assert_eq!(host.list_devices(None).await.unwrap(), []);
    assert!(alive(pid).await);
    host.start().await.unwrap();
    assert!(exits(pid, 5_000).await);
    assert_eq!(read_host_state(&layout.state_file).await.unwrap().emulators, []);
    h.close().await;
}

/// teardown (plugin off): every emulator stops, then the hub, agent-device and the adb server; no boot starts after
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn teardown_stops_everything() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let kept = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &kept);
    let kept = kept.pid.unwrap();
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    let state = HostStateFile { emulators: vec![record("emulator-5586", kept, "live")], ..empty_host_state() };
    write_host_state(&layout.state_file, &state).await.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    host.reattach().await.unwrap();
    assert_eq!(host.capacity().used, 1);
    host.teardown().await.unwrap();
    assert!(exits(kept, 5_000).await, "the leased emulator was stopped too");
    assert!(h.exec.borrow().iter().any(|call| call.len() > 1 && call[0] == "adb" && call[1] == "kill-server"), "the adb server stops");
    assert_eq!(read_host_state(&layout.state_file).await.unwrap().emulators, []);
    let late = host.boot(boot_request("late", device_profile("pixel-9").unwrap()), &AbortController::new().signal(), None).await.unwrap_err();
    assert!(late.message().contains("being turned off"));
    h.close().await;
}

/// teardown while hub health is pending leaves no hub or later agent daemon
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn teardown_while_hub_health_is_pending() {
    struct RestoreSpawn;
    impl Drop for RestoreSpawn {
        fn drop(&mut self) {
            local_executor().mock_spawn_detached(None);
        }
    }
    let h = harness(HarnessOptions { sdk: true, ..Default::default() }).await;
    let toolchain = h.toolchain();
    let layout = toolchain.layout().clone();
    // The external SDK fixture makes a real marker through the normal toolchain entry point.
    let creator: ExecFn = Rc::new(|_, args, _| {
        Box::pin(async move {
            make_avd(&args, "hw.lcd.width=1080\nhw.lcd.height=2424\n").await;
            Ok(ExecResult::default())
        })
    });
    let avd_creator = create_device_toolchain(DeviceToolchainDeps {
        npm_cli: Some(None),
        exec: Some(creator),
        ..DeviceToolchainDeps::new(h.app_dir.path(), Env::new())
    });
    avd_creator.ensure_avd("pixel-9", &AbortController::new().signal(), EnsureAvdOptions::default()).await.unwrap();
    for (name, entry) in [
        (DeviceToolName::AgentDevice, "node_modules/agent-device/bin/agent-device.mjs"),
        (DeviceToolName::ExpoDeviceHub, "node_modules/expo-device-hub/dist/server/cli.mjs"),
    ] {
        let root = join(&[&layout.tools, &format!("{name}@{}", DEVICE_TOOL_VERSIONS[&name])]);
        touch(&join(&[&root, entry]), "");
        touch(&join(&[&root, ".install-complete"]), "");
        if name == DeviceToolName::ExpoDeviceHub {
            touch(&join(&[&root, "node_modules/expo-device-hub/vendor/serve-emu/vendor/scrcpy-server-v4.0"]), "");
        }
    }
    let child = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("hub", &child);
    let pid = child.pid.unwrap();
    let (entered, release): (Deferred<()>, Deferred<()>) = (Deferred::new(), Deferred::new());
    let hub_state = layout.hub_state.clone();
    local_executor().mock_spawn_detached(Some(Rc::new(move |_, args, _| {
        let port = args[args.iter().position(|arg| arg == "--port").unwrap() + 1].clone();
        let file = join(&[&hub_state, &format!("server-{port}.json")]);
        Box::pin(async move {
            touch(&file, &format!(r#"{{"pid":{pid},"token":"fixture-token"}}"#));
            Ok(pid)
        })
    })));
    let _restore = RestoreSpawn;
    let (checking, healthy) = (entered.clone(), release.promise());
    let _fetch = override_fetch(fetch_fn(move |_, _| {
        let (checking, healthy) = (checking.clone(), healthy.clone());
        async move {
            checking.resolve(());
            healthy.await;
            Response::new("ok", ())
        }
    }));
    let host = h.host.clone();
    let starting = rt::spawn(async move { host.start().await });
    entered.promise().await;
    let host = h.host.clone();
    let stopping = rt::spawn(async move { host.teardown().await });
    release.resolve(());
    rt::promise::all([starting, stopping]).await.unwrap();
    assert!(exits(pid, 5_000).await);
    assert_eq!(read_host_state(&layout.state_file).await.unwrap().hub, None);
    assert_eq!(h.host.agent_device_config_path(), None);
    let has = |call: &[String], arg: &str| call.iter().any(|other| other == arg);
    assert!(!h.exec.borrow().iter().any(|call| has(call, "devices") && has(call, "--json")), "agent-device never started");
    h.close().await;
}

/// uploads land in their own 0700 dir with a safe name
#[rt::test]
async fn uploads_land_in_their_own_dir() {
    let h = harness(HarnessOptions::default()).await;
    let DeviceUploadedFile { path } = h.host.upload_file(Readable::from_chunks(["apk"]), "../../evil app.apk", None).await.unwrap();
    let uploads = h.app_dir.join("daemon/devices/uploads");
    assert!(!rt::path::relative(&uploads, &path).starts_with(".."));
    assert_ne!(dirname(&path), uploads);
    assert_eq!(fs::read_file_to_string(&path).await.unwrap(), "apk");
    assert_eq!(fs::stat(&dirname(&path)).await.unwrap().mode & 0o777, 0o700);
    assert_eq!(fs::stat(&path).await.unwrap().mode & 0o777, 0o600);
    h.close().await;
}

/// agent-device: the pinned CLI under this node with the private env; refused until installed
#[rt::test]
async fn agent_device_is_the_pinned_cli() {
    let h = harness(HarnessOptions::default()).await;
    assert!(LocalAndroidHost::agent_device_command(&h.host).unwrap_err().message().contains("not installed"));
    // What the agent-device client asks: no command, and the refusal.
    let host: &dyn DeviceHost = &*h.host;
    assert_eq!(host.agent_device_command(), None);
    let refusal = host.agent_device_command_error().unwrap();
    assert_eq!(refusal.code(), Some("UNAVAILABLE"));
    assert!(refusal.message().contains("not installed"));
    let toolchain = h.toolchain();
    let name = format!("agent-device@{}", DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice]);
    let dir = join(&[&toolchain.layout().tools, &name]);
    let entry = join(&[&dir, "node_modules/agent-device/bin/agent-device.mjs"]);
    touch(&entry, "");
    touch(&join(&[&dir, ".install-complete"]), "");
    let command = LocalAndroidHost::agent_device_command(&h.host).unwrap();
    assert!(host.agent_device_command_error().is_none());
    assert_eq!(command.command, node_path());
    assert_eq!(command.args, [entry]);
    assert_eq!(command.env["ANDROID_ADB_SERVER_PORT"], toolchain.env()["ANDROID_ADB_SERVER_PORT"]);
    assert_eq!(command.env["AGENT_DEVICE_STATE_DIR"], toolchain.layout().agent_device_state);
    h.close().await;
}

/// Not in the TS suite: a caller that leaves while its lease is released does not keep the emulator running, or recorded.
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_release_ends_even_when_its_caller_leaves() {
    let h = harness(HarnessOptions::default()).await;
    let host = &h.host;
    let layout = h.toolchain().layout().clone();
    let kept = fake_emulator(h.app_dir.path(), &layout.avd).await;
    h.emulators.add("emulator-5586", &kept);
    let state = HostStateFile { emulators: vec![record("emulator-5586", kept.pid.unwrap(), "live")], ..empty_host_state() };
    fs::mkdir(&dirname(&layout.state_file), MkdirOptions::RECURSIVE).await.unwrap();
    write_host_state(&layout.state_file, &state).await.unwrap();
    h.leases.borrow_mut().push(lease("live", "emulator-5586"));
    host.reattach().await.unwrap();
    let gone: Deferred<()> = Deferred::new();
    let (watched, told) = (Rc::downgrade(host), gone.clone());
    host.on_change(Rc::new(move || {
        if watched.upgrade().is_some_and(|host| host.capacity().used == 0) {
            told.resolve(());
        }
    }));
    let live = lease("live", "emulator-5586");
    assert!(futures::poll!(host.release(&live, DeviceReleaseOptions { shutdown: true })).is_pending());
    gone.promise().await;
    assert!(exits(kept.pid.unwrap(), 5_000).await);
    assert_eq!(read_host_state(&layout.state_file).await.unwrap().emulators, []);
    h.close().await;
}

/// Not in the TS suite: a file name keeps only safe characters (one `_` per UTF-16 unit), no leading dots, 120 units.
#[test]
fn upload_names_are_safe() {
    assert_eq!(safe_file_name("/a/..b \u{1F600}é.apk"), "b____.apk");
    assert_eq!(safe_file_name("..."), "upload");
    assert_eq!(safe_file_name(&"a".repeat(200)).len(), 120);
}

/// Not in the TS suite: settings that change while the factory stops may make a host, which is neither added nor started then.
#[rt::test]
async fn settings_changed_while_stopping_add_no_host() {
    struct Ctx {
        settings: DevicesSettings,
        /// Told when a host reattaches.
        reattaching: RefCell<Option<Deferred<()>>>,
        seen: RefCell<Vec<&'static str>>,
    }
    impl DeviceHostFactoryContext for Ctx {
        fn settings(&self) -> DevicesSettings {
            self.settings.clone()
        }
        fn active_leases(&self, _host_id: &str) -> Vec<StoredDeviceLease> {
            if let Some(waiting) = self.reattaching.take() {
                waiting.resolve(());
            }
            Vec::new()
        }
        fn add_host(&self, _host: Rc<dyn DeviceHost>) {
            self.seen.borrow_mut().push("add");
        }
        fn remove_host(&self, _host_id: &str) {
            self.seen.borrow_mut().push("remove");
        }
    }
    let app_dir = temp_dir("orq-devices-local-");
    // `adb kill-server`, the last step of the stop, waits for the second host's reattach.
    let (stopping, reattaching): (Deferred<()>, Deferred<()>) = (Deferred::new(), Deferred::new());
    let (killing, go) = (stopping.clone(), reattaching.promise());
    let exec: ExecFn = Rc::new(move |_, args, _| {
        let wait = args.first().is_some_and(|arg| arg == "kill-server").then(|| (killing.clone(), go.clone()));
        Box::pin(async move {
            if let Some((killing, go)) = wait {
                killing.resolve(());
                go.await;
            }
            Ok(ExecResult::default())
        })
    });
    let toolchain = create_device_toolchain(DeviceToolchainDeps {
        exec: Some(exec.clone()),
        npm_cli: Some(None),
        ..DeviceToolchainDeps::new(app_dir.path(), Env::new())
    });
    let factory = create_local_android_host_factory(LocalAndroidHostDeps {
        exec: Some(exec),
        probe_kvm: Some(Rc::new(|| Box::pin(async { Ok(KvmProbe::Direct) }))),
        ..LocalAndroidHostDeps::new(toolchain, silent())
    });
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    settings.android.enabled = true;
    let ctx = Rc::new(Ctx { settings: settings.clone(), reattaching: RefCell::default(), seen: RefCell::default() });
    factory.start(ctx.clone()).await.unwrap();
    ctx.reattaching.replace(Some(reattaching));
    let first = factory.clone();
    let stopped = rt::spawn(async move { first.stop(DeviceHostFactoryStopOptions::default()).await });
    stopping.promise().await;
    factory.settings_changed(&settings);
    stopped.await.unwrap();
    // Waits for the settings to be followed.
    factory.stop(DeviceHostFactoryStopOptions::default()).await.unwrap();
    assert_eq!(*ctx.seen.borrow(), ["add", "remove"]);
}
