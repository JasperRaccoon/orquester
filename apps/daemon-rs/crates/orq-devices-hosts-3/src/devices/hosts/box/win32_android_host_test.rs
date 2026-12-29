//! Port of apps/daemon/src/devices/hosts/box/win32-android-host.test.ts.
use super::super::win32_remote::WIN_DETACH_SCRIPT;
use super::*;
use orq_api_5::api_pkg::{
    BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxExecSession, BoxPathMap, BoxSysInfo, DEFAULT_DEVICES_SETTINGS, DeviceHostAccel, MachineProblemCode,
    device_profile,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::state::{HostStateFile, HubRecord, empty_host_state, serialize_host_state};
use orq_devices_1::devices::host::DeviceBootRequest;
use orq_devices_1::devices::toolchain::npm_tools::scrcpy_jar_path;
use orq_devices_2::devices::toolchain::android_sdk::profile_hash;
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolStatus, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT};
use orq_devices_hosts_2::devices::hosts::r#box::testing::FakeProcess;
use rt::abort::AbortController;
use rt::console::silent;
use rt::events::Subscription;
use rt::http::{Server, create_server};
use rt::stream::{Duplex, Readable};
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::Cell;

const ROOT: &str = "C:/Users/user/.orquester/devices";
const EMULATOR_EXE: &str = r"C:\Users\user\.orquester\devices\android-sdk\emulator\qemu.exe";

/// The agent-device CLI "installed" on this machine.
struct LocalCli;
#[async_trait(?Send)]
impl DeviceToolchain for LocalCli {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        unreachable!()
    }
    async fn ensure_tool(&self, _: DeviceToolName, _: &AbortSignal, _: Option<ProgressFn>) -> rt::Result<String> {
        unreachable!()
    }
    fn tool_bin(&self, _: DeviceToolName) -> Option<String> {
        Some(rt::process::node_path())
    }
    async fn android_status(&self, _: &[String]) -> rt::Result<AndroidSdkStatus> {
        unreachable!()
    }
}

struct Forward {
    host_port: u16,
    box_port: u16,
}
#[async_trait(?Send)]
impl BoxHostForward for Forward {
    fn host_port(&self) -> u16 {
        self.host_port
    }
    fn box_port(&self) -> u16 {
        self.box_port
    }
    async fn close(&self) -> rt::Result<()> {
        Ok(())
    }
}

/// The mini PC's link: the probe answers `probe`; no emulator starts in its desktop session.
struct MiniPcLink {
    probe: String,
    capabilities: RefCell<Vec<BoxAgentCapability>>,
    /// By path.
    files: RefCell<IndexMap<String, String>>,
    /// Its emulator starts: the command line, and whether in the desktop session.
    launches: RefCell<Vec<(String, bool)>>,
    /// This machine's port for every forward.
    host_port: Cell<u16>,
    /// Who signed in after the probe.
    console_user: RefCell<String>,
    /// The machine's processes (`WIN_PROCESSES_SCRIPT` rows).
    processes: RefCell<Vec<Value>>,
    leases: RefCell<Vec<StoredDeviceLease>>,
    scripts: RefCell<Vec<String>>,
}
#[async_trait(?Send)]
impl BoxConnection for MiniPcLink {
    fn box_id(&self) -> &str {
        "minipc"
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        unreachable!()
    }
    fn paths(&self) -> BoxPathMap {
        unreachable!()
    }
    fn connected(&self) -> bool {
        true
    }
    fn agent_version(&self) -> String {
        unreachable!()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.capabilities.borrow().clone()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        unreachable!()
    }
    async fn request_raw(&self, method: &str, params: Value, _: BoxRequestOptions) -> rt::Result<Value> {
        let exists = method == "fs.stat" && self.files.borrow().contains_key(params["path"].as_str().unwrap());
        Ok(if exists { json!({}) } else { Value::Null })
    }
    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        if options.args.iter().any(|arg| arg == "emu") {
            self.processes.borrow_mut().clear();
        }
        let script = match options.args.last() {
            Some(encoded) if options.command == "powershell.exe" => rt::buffer::to_utf16le(&rt::base64::decode(encoded)),
            _ => options.command.clone(),
        };
        let process = FakeProcess::new(1, None, None);
        if script.ends_with(WIN_DETACH_SCRIPT) {
            let desktop = options.session == Some(BoxExecSession::Desktop);
            self.launches.borrow_mut().push((options.env.as_ref().unwrap()["ORQ_ARGS"].clone(), desktop));
            if desktop {
                let refused = process.clone();
                rt::spawn(async move {
                    rt::promise::tick().await;
                    refused.events().emit_error(&Error::new("nobody is signed in").with_code("NO_DESKTOP_SESSION"));
                })
                .detach();
                return Ok(process);
            }
            self.processes.borrow_mut().push(json!([5001, 1, "qemu-system-x86_64.exe", 1_795_329_177_591_i64, 0, EMULATOR_EXE, ""]));
        }
        let stdout = if options.args.iter().any(|arg| arg == "sys.boot_completed") {
            "1\n".to_owned()
        } else if script.contains("Win32_OptionalFeature") {
            self.probe.clone()
        } else {
            json::stringify(&json!({ "processes": *self.processes.borrow(), "sockets": [], "pid": 5001, "consoleUser": *self.console_user.borrow() }))
        };
        self.scripts.borrow_mut().push(script);
        process.finish(0, stdout, "");
        Ok(process)
    }
    fn attach(&self, _: &str, _: i64) -> rt::Result<Rc<dyn BoxProcess>> {
        unreachable!()
    }
    async fn open_tcp(&self, _: u16, _: Option<&str>) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn forward_to_host(&self, box_port: u16, _: BoxForwardToHostOptions) -> rt::Result<Rc<dyn BoxHostForward>> {
        Ok(Rc::new(Forward { host_port: self.host_port.get(), box_port }))
    }
    async fn open_channel(&self, _: BoxChannelSpec) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn read_file(&self, path: &str, _: BoxReadFileOptions) -> rt::Result<Readable> {
        let text = self.files.borrow().get(path).cloned().ok_or_else(|| Error::new("ENOENT"))?;
        Ok(Readable::from_chunks([text]))
    }
    async fn write_file(&self, _: &str, _: BoxFileData, _: BoxWriteFileOptions) -> rt::Result<()> {
        Ok(())
    }
    async fn read_tar(&self, _: &str, _: BoxReadTarOptions) -> rt::Result<Readable> {
        unreachable!()
    }
    async fn write_tar(&self, _: &str, _: Readable, _: BoxWriteTarOptions) -> rt::Result<()> {
        unreachable!()
    }
    fn on_event(&self, _: &str, _: Rc<dyn Fn(&Value)>) -> Subscription {
        unreachable!()
    }
    fn on_status(&self, _: Rc<dyn Fn(bool)>) -> Subscription {
        unreachable!()
    }
}

/// The mini PC (the probe fixture with `overrides`) and its host.
fn mini_pc(overrides: Value) -> (Rc<BoxWindowsAndroidHost>, Rc<MiniPcLink>) {
    mini_pc_in("/nonexistent-appdir", overrides)
}
fn mini_pc_in(app_dir: &str, overrides: Value) -> (Rc<BoxWindowsAndroidHost>, Rc<MiniPcLink>) {
    let mut probe: Value = json::parse(&rt::testing::fixture("devices/fixtures/win32/probe-minipc.txt")).unwrap();
    for (key, value) in overrides.as_object().unwrap() {
        probe[key] = value.clone();
    }
    let link = Rc::new(MiniPcLink {
        probe: json::stringify(&probe),
        capabilities: RefCell::default(),
        files: RefCell::default(),
        launches: RefCell::default(),
        host_port: Cell::default(),
        console_user: RefCell::default(),
        processes: RefCell::default(),
        leases: RefCell::default(),
        scripts: RefCell::default(),
    });
    let record: StoredBox = json::from_value(json!({
        "id": "minipc",
        "provider": "byo",
        "purpose": "machine",
        "kind": "windows",
        "os": "win32",
        "state": "ready",
        "machineName": "minipc",
        "createdAt": "2026-11-22T00:00:00.000Z",
        "region": "",
        "size": "",
        "name": ""
    }))
    .unwrap();
    let (record, connected, leasing) = (Rc::new(record), link.clone(), link.clone());
    let host = BoxWindowsAndroidHost::new(BoxAndroidHostBaseDeps {
        box_id: "minipc".to_owned(),
        label: "minipc (your Windows machine)".to_owned(),
        app_dir: app_dir.to_owned(),
        toolchain: Some(Rc::new(LocalCli)),
        record: Rc::new(move || Some(record.clone())),
        connection: Rc::new(move || Some(connected.clone())),
        settings: Rc::new(|| {
            let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
            settings.android.enabled = true;
            settings.android.profiles = vec!["pixel-9".to_owned()];
            settings
        }),
        active_leases: Rc::new(move || leasing.leases.borrow().clone()),
        logger: silent(),
        direct_gate: None,
        predecessor: None,
    });
    (host, link)
}

/// Everything a prepare installs or makes, in place: the first profile's golden snapshot made with `-gpu host`, the hub and agent-device
/// running.
fn prepared_files() -> IndexMap<String, String> {
    let mut files = IndexMap::new();
    let mut put = |path: String, text: String| {
        files.insert(posix::join(&[ROOT, &path]), text);
    };
    for artifact in WINDOWS_ANDROID_ARTIFACTS {
        put(format!("{}/.orq-pin", artifact.dest), artifact.sha256.to_string());
        put(format!("{}/{}", artifact.dest, artifact.check), String::new());
    }
    put("android-sdk/emulator/package.xml".into(), String::new());
    put("android-sdk/emulator/source.properties".into(), "Pkg.Revision=37.3.10\n".into());
    for name in [DeviceToolName::ExpoDeviceHub, DeviceToolName::AgentDevice] {
        let package = json!({ "name": name.as_str(), "version": DEVICE_TOOL_VERSIONS[&name] });
        put(format!("tools/node_modules/{name}/package.json"), json::stringify(&package));
    }
    let config_hash = profile_hash(device_profile("pixel-9").unwrap());
    let golden = json!({ "snapshot": BOX_GOLDEN_SNAPSHOT, "gpu": "host", "configHash": config_hash, "emulatorRevision": "37.3.10" });
    put("avd/orq-pixel-9.ini".into(), String::new());
    put("avd/orq-pixel-9.avd/config.ini".into(), "hw.ramSize=1536\n".into());
    put("avd/orq-pixel-9.avd/orq-avd.json".into(), json::stringify(&json!({ "configHash": config_hash })));
    put(format!("avd/orq-pixel-9.avd/snapshots/{BOX_GOLDEN_SNAPSHOT}/snapshot.pb"), String::new());
    put(format!("avd/orq-pixel-9.avd/{BOX_GOLDEN_MARKER}"), json::stringify(&golden));
    let layout = android_layout_at(ROOT);
    let hub = Some(HubRecord { pid: 4001, port: 4100, started_at: String::new() });
    files.insert(scrcpy_jar_path(&layout.tools), String::new());
    files.insert(layout.state_file, serialize_host_state(&HostStateFile { hub, ..empty_host_state() }));
    files.insert(format!("{}/server-4100.json", layout.hub_state), json::stringify(&json!({ "pid": 4001, "token": "hub-token" })));
    files.insert(format!("{}/daemon.json", layout.agent_device_state), json::stringify(&json!({ "httpPort": 4200, "token": "agent-token" })));
    files
}

/// stops at WHPX turned off, names the exact fix and installs nothing
#[rt::test]
async fn stops_at_whpx_turned_off() {
    let (host, link) = mini_pc(json!({ "hypervisorPlatform": 2, "hypervisorPresent": false }));
    let error = host.prepare(link.clone(), &AbortController::new().signal(), None).await.unwrap_err();
    let fix = "Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All, then restart minipc";
    assert!(is_device_error(&error) && error.message().contains(fix), "{error:?}");
    assert_eq!(link.scripts.borrow().len(), 1);
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    // No desktop-session helper on this box either: named too.
    let problems: Vec<MachineProblemCode> = host.problems().into_iter().map(|problem| problem.code).collect();
    assert_eq!(problems, [MachineProblemCode::WhpxOff, MachineProblemCode::NoDesktopSession]);
    let capacity = host.capacity();
    assert_eq!((capacity.total, capacity.basis.unwrap().accel), (0, None));
    let readiness = host.readiness();
    assert_eq!(readiness.checks.iter().find(|check| check.id == "whpx").unwrap().state, DeviceReadinessState::Error);
    host.dispose().await.unwrap();
}

/// asks for disk room before downloading the toolchain; capacity reads the probe
#[rt::test]
async fn asks_for_disk_room_first() {
    let disk = 3 * 1024 * 1024 * 1024_i64;
    let (host, link) = mini_pc(json!({ "diskFreeBytes": disk }));
    let error = host.prepare(link.clone(), &AbortController::new().signal(), None).await.unwrap_err();
    assert!(is_device_error(&error) && error.message().contains("needs about 12.0 GB free"), "{error:?}");
    assert!(!link.scripts.borrow().iter().any(|script| script.contains("ORQ_SHA256")), "no archive was fetched");
    assert_eq!(host.state().status, DeviceHostStatus::NeedsSetup);
    let capacity = host.capacity();
    // 4.4 GB free would fit one emulator; 3 GB of disk fits none.
    assert_eq!(capacity.total, 0);
    let basis = capacity.basis.unwrap();
    assert_eq!((basis.cpus, basis.accel, basis.free_disk_bytes), (16, Some(DeviceHostAccel::Whpx), Some(disk)));
    host.dispose().await.unwrap();
}

/// an emulator stopped on reattach because no lease holds it is no longer listed and frees its slot
#[rt::test]
async fn an_emulator_stopped_on_reattach_frees_its_slot() {
    // Too little disk: each prepare reattaches, then stops before it downloads anything.
    let (host, link) = mini_pc(json!({ "diskFreeBytes": 3 * 1024 * 1024 * 1024_i64 }));
    let signal = AbortController::new().signal();
    let record = EmulatorRecord {
        serial: "emulator-5554".into(),
        pid: 5001,
        pgid: None,
        start_ticks: None,
        console_port: 5554,
        grpc_port: 8554,
        profile: "pixel-9".into(),
        avd: "orq-pixel-9".into(),
        lease_id: Some("ended".into()),
        golden: false,
        stopping: false,
        started_at: String::new(),
        log_path: String::new(),
    };
    let state = serialize_host_state(&HostStateFile { emulators: vec![record], ..empty_host_state() });
    link.files.borrow_mut().insert(android_layout_at(ROOT).state_file, state);
    link.processes.borrow_mut().push(json!([5001, 5000, "qemu-system-x86_64-headless.exe", 1_795_329_177_591_i64, 0, EMULATOR_EXE, ""]));
    let lease = json!({
        "id": "ended", "threadId": "t", "hostId": "box:minipc", "deviceId": null, "platform": "android", "profile": "pixel-9", "name": "Pixel 9",
        "osVersion": "Android 15", "state": "ready", "controller": "agent", "openedBy": "agent", "createdAt": "a", "lastUsedAt": "b"
    });
    link.leases.borrow_mut().push(json::from_value(lease).unwrap());
    assert!(host.prepare(link.clone(), &signal, None).await.unwrap_err().message().contains("GB free"));
    assert_eq!(host.capacity().used, 1);
    link.leases.borrow_mut().clear();
    assert!(host.prepare(link.clone(), &signal, None).await.unwrap_err().message().contains("GB free"));
    assert!(link.processes.borrow().is_empty());
    assert_eq!(host.capacity().used, 0);
    assert!(!host.list_devices(None).await.unwrap().iter().any(|device| device.booted));
    host.dispose().await.unwrap();
}

/// A mini PC with everything a prepare needs in place and orq-agent's desktop helper installed; its hub and agent-device answer at the server.
async fn prepared_pc(app_dir: &str, overrides: Value) -> (Rc<BoxWindowsAndroidHost>, Rc<MiniPcLink>, Server) {
    // The hub and the agent-device daemon, both healthy.
    let helpers = create_server(|_, response| {
        response.end_with("ok");
    });
    helpers.listen((0, "127.0.0.1")).await.unwrap();
    let (host, link) = mini_pc_in(app_dir, overrides);
    link.capabilities.replace(vec![BoxAgentCapability::DesktopSession]);
    link.files.replace(prepared_files());
    link.host_port.set(helpers.port());
    let node = format!("{ROOT}/node/node.exe");
    let command_line = format!("{node} {ROOT}/hub-launcher.mjs");
    link.processes.borrow_mut().push(json!([4001, 1, "node.exe", 1_795_329_177_591_i64, 0, node, command_line]));
    (host, link, helpers)
}

/// somebody who signs in after the probe ends the missing desktop session
#[rt::test]
async fn somebody_who_signs_in_after_the_probe_ends_the_missing_desktop_session() {
    let app_dir = temp_dir("orq-windows-host-");
    let (host, link, helpers) = prepared_pc(app_dir.path(), json!({ "consoleUser": null })).await;
    let signal = AbortController::new().signal();
    host.prepare(link.clone(), &signal, None).await.unwrap();
    assert_eq!(host.problems().iter().map(|problem| problem.code).collect::<Vec<_>>(), [MachineProblemCode::NoDesktopSession]);
    link.console_user.replace(r"MINIPC\user".to_owned());
    host.prepare(link.clone(), &signal, None).await.unwrap();
    assert_eq!(host.problems(), []);
    host.dispose().await.unwrap();
    helpers.close_all_connections();
    helpers.close().await.unwrap();
}

/// a lease whose -gpu host start finds nobody signed in at the desktop boots cold in a service session's mode
#[rt::test]
async fn a_lease_whose_host_gpu_start_finds_no_desktop_session_boots_cold_in_a_service_sessions_mode() {
    let app_dir = temp_dir("orq-windows-host-");
    let (host, link, helpers) = prepared_pc(app_dir.path(), json!({})).await;
    let signal = AbortController::new().signal();
    host.prepare(link.clone(), &signal, None).await.unwrap();

    let request = DeviceBootRequest { lease_id: "L1".to_owned(), profile: device_profile("pixel-9").unwrap().clone(), device_id: None, fresh: false };
    let booted = host.boot(request, &signal, None).await.unwrap();
    assert_eq!(booted.device_id, "emulator-5586");
    let launches = link.launches.take();
    assert_eq!(launches.iter().map(|(_, desktop)| *desktop).collect::<Vec<_>>(), [true, false]);
    assert!(launches[0].0.contains(" -gpu host ") && launches[0].0.contains(" -snapshot orq-golden "), "{launches:?}");
    assert!(launches[1].0.contains(" -gpu angle_indirect ") && launches[1].0.contains(" -no-snapshot-load "), "{launches:?}");
    host.dispose().await.unwrap();
    helpers.close_all_connections();
    helpers.close().await.unwrap();
}
