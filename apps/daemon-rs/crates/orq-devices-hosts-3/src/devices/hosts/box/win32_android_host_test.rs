//! Port of apps/daemon/src/devices/hosts/box/win32-android-host.test.ts.
use super::*;
use orq_api_5::api_pkg::{BoxChannelSpec, BoxDetachedProcInfo, BoxPathMap, BoxSysInfo, DEFAULT_DEVICES_SETTINGS, DeviceHostAccel, MachineProblemCode};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::state::{HostStateFile, empty_host_state, serialize_host_state};
use orq_devices_hosts_2::devices::hosts::r#box::testing::FakeProcess;
use rt::abort::AbortController;
use rt::console::silent;
use rt::events::Subscription;
use rt::stream::{Duplex, Readable};
use serde_json::json;

/// The mini PC's link: the probe answers `probe`; the device root holds at most a state file.
struct MiniPcLink {
    probe: String,
    /// The state file's text.
    state_file: RefCell<Option<String>>,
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
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        unreachable!()
    }
    async fn request_raw(&self, _: &str, _: Value, _: BoxRequestOptions) -> rt::Result<Value> {
        Ok(Value::Null)
    }
    fn exec(&self, options: BoxExecOptions) -> rt::Result<Rc<dyn BoxProcess>> {
        if options.args.iter().any(|arg| arg == "emu") {
            self.processes.borrow_mut().clear();
        }
        let script = match options.args.last() {
            Some(encoded) if options.command == "powershell.exe" => rt::buffer::to_utf16le(&rt::base64::decode(encoded)),
            _ => options.command,
        };
        let stdout = if script.contains("Win32_OptionalFeature") { self.probe.clone() } else { json::stringify(&json!({ "processes": *self.processes.borrow() })) };
        self.scripts.borrow_mut().push(script);
        let process = FakeProcess::new(1, None, None);
        process.finish(0, stdout, "");
        Ok(process)
    }
    fn attach(&self, _: &str, _: i64) -> rt::Result<Rc<dyn BoxProcess>> {
        unreachable!()
    }
    async fn open_tcp(&self, _: u16, _: Option<&str>) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn forward_to_host(&self, _: u16, _: BoxForwardToHostOptions) -> rt::Result<Rc<dyn BoxHostForward>> {
        unreachable!()
    }
    async fn open_channel(&self, _: BoxChannelSpec) -> rt::Result<Duplex> {
        unreachable!()
    }
    async fn read_file(&self, path: &str, _: BoxReadFileOptions) -> rt::Result<Readable> {
        if let Some(text) = self.state_file.borrow().clone().filter(|_| path.ends_with("/android-host.json")) {
            return Ok(Readable::from_chunks([text]));
        }
        Err(Error::new("ENOENT"))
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
    let mut probe: Value = json::parse(&rt::testing::fixture("devices/fixtures/win32/probe-minipc.txt")).unwrap();
    for (key, value) in overrides.as_object().unwrap() {
        probe[key] = value.clone();
    }
    let link = Rc::new(MiniPcLink { probe: json::stringify(&probe), scripts: RefCell::default(), state_file: RefCell::default(), processes: RefCell::default(), leases: RefCell::default() });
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
        app_dir: "/nonexistent-appdir".to_owned(),
        toolchain: None,
        record: Rc::new(move || Some(record.clone())),
        connection: Rc::new(move || Some(connected.clone())),
        settings: Rc::new(|| {
            let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
            settings.android.enabled = true;
            settings
        }),
        active_leases: Rc::new(move || leasing.leases.borrow().clone()),
        logger: silent(),
        direct_gate: None,
    });
    (host, link)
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
        started_at: String::new(),
        log_path: String::new(),
    };
    *link.state_file.borrow_mut() = Some(serialize_host_state(&HostStateFile { emulators: vec![record], ..empty_host_state() }));
    let exe = r"C:\Users\user\.orquester\devices\android-sdk\emulator\qemu.exe";
    link.processes.borrow_mut().push(json!([5001, 5000, "qemu-system-x86_64-headless.exe", 1_795_329_177_591_i64, 0, exe, ""]));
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
