//! Port of apps/daemon/src/devices/hosts/box/win32-android-host.ts: an owner's Windows machine running Android emulators,
//! a paired `windows` machine (its orq-agent reports `win32`) with Device simulators on. The shared Android modules
//! (`devices/android/*`, `create_avd`) run there through the Windows executor (`win32_executor.rs`); what is Windows-specific is in
//! `win32_remote.rs`.
//!
//! Preparing ([`BoxWindowsAndroidHost::prepare`]; idempotent, reuses what runs):
//! 1. the PowerShell probe: the device root in the signed-in user's profile, WHPX (the feature on and the hypervisor running, else the
//!    host needs the owner, with the exact fix), memory, CPUs, disk, GPUs; reattach to what `android-host.json`
//!    records;
//! 2. the pinned archives (Node, the Temurin JRE, platform-tools, the emulator with its `package.xml`, cmdline-tools, the x86_64
//!    `google_apis` image), each checked by SHA-256 there; then `emulator -accel-check` must report WHPX usable;
//! 3. the pinned npm tools (the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node), the scrcpy-server jar;
//! 4. the profiles' AVDs (1536 MB guest RAM) and the first profile's golden snapshot `orq-golden`, trying `-gpu host` in the desktop
//!    session (only with orq-agent's desktop-session helper), `-gpu angle_indirect` from the service session, then
//!    `swiftshader_indirect`; a hardware mode that fails while a later one works is remembered in
//!    `android-host.json` (`windowsGpuFailed`) for that GPU, driver and emulator;
//! 5. adb's server, the hub (`hub-launcher.mjs` uploaded, `--require-token`, its token read from its state file there) and the
//!    agent-device daemon, both forwarded here; agent-device on this machine.
//!
//! Leases boot read-only from `orq-golden` with its GPU mode; cold, with the best service-session mode, when that mode needs a desktop
//! session the box has none of now. Video goes through the daemon's hub proxy (the direct stream gate does not run on Windows yet).
use super::android_executor::BoxLinkFn;
use super::android_host::{
    CheckRenderFn, KeyedQueue, allocate_ports, android_profiles, attach_record, booted_device, box_port, creating_avd, failed_step, failure_of, golden_detail,
    golden_record, helper_apks, helper_checks, host_gone, hub_endpoint, installed_tool_versions, mark_working, not_prepared, not_ready, not_started,
    or_exit, preparing_device, readiness_check, ready_detail, refuse, released_early, running_device, safe_file_name, sdk_paths, shutdown_device,
    started_qemu, stdout_of, still_ours, tool_current, tools_current, write_golden_marker,
};
use super::win32_executor::{PowerShellOptions, WindowsExecutorOptions, run_power_shell, windows_box_executor};
use super::win32_remote::{
    WINDOWS_ANDROID_ARTIFACTS, WINDOWS_EMULATOR_BYTES, WINDOWS_EMULATOR_PACKAGE_XML, WINDOWS_HOST_GPU_MODE, WINDOWS_SOFTWARE_GPU_MODE,
    WINDOWS_TOOLCHAIN_DISK_BYTES, WIN_INSTALL_ARCHIVE_SCRIPT, WIN_PROBE_SCRIPT, NoDesktopSessionError, WindowsAndroidCapacityInput,
    WindowsAndroidEnvOptions, WindowsAndroidProbe, WindowsArtifact, WindowsArtifactId, WindowsGpuAdapter, WindowsGpuAttempt, WindowsGpuMode,
    WindowsGpuPlanInput, WindowsLeaseLaunch, WindowsProblemsInput, build_windows_android_env, has_windows_avd_ram, parse_windows_probe,
    patch_windows_avd_config, read_gpu_failures, try_gpu_modes, whpx_problem, whpx_ready, windows_android_capacity, windows_artifact_zip,
    windows_capacity_basis, windows_gpu_plan, windows_gpu_signature, windows_host_gpu, windows_lease_launch, windows_node_path, windows_npm_cli,
    windows_probe_problems, windows_renders_in_software,
};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DEVICE_PLATFORM_LABELS, DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostReadiness, DeviceHostStatus, DeviceHostStreamInfo, DevicePlatform,
    DeviceProfile, DeviceReadinessCheck, DeviceReadinessState, DeviceSummary, DevicesSettings, MachineProblem, box_device_host_id,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxWriteFileOptions};
use orq_boxes_github_1::boxes::github::device_cache::DEVICE_TOOL_VERSIONS;
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::agent_device_daemon::{AgentDeviceDaemon, AgentDeviceDaemonDeps};
use orq_devices_1::devices::android::avd_config::{avd_hardware, avd_name};
use orq_devices_1::devices::android::emulator::{
    BootWaitDeps, EmulatorLaunch, EmulatorStop, KvmMode, SpawnEmulatorOptions, StopEmulatorDeps, emulator_log_failure, read_emulator_log, serial_of,
    signal_launcher, spawn_emulator, stop_emulator, verify_emulator, wait_for_boot_completed,
};
use orq_devices_1::devices::android::env::{AndroidLayout, adb_server_port, android_layout_at, appdir_marker};
use orq_devices_1::devices::android::exec::{ExecOptions, ExecResult, last_line};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::golden::{GoldenDeps, LEASE_BOOT_SCRIPT, ReservedPorts, create_golden_snapshot};
use orq_devices_1::devices::android::hub::{HUB_LAUNCHER, HubDeps, HubStatus, HubSupervisor};
use orq_devices_1::devices::android::procs::process_matches;
use orq_devices_1::devices::android::readiness::fix_actions;
use orq_devices_1::devices::android::state::{
    EmulatorRecord, HostStateFile, HubRecord, ReattachHub, empty_host_state, parse_host_state, plan_reattach, serialize_host_state,
};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric as Code, is_device_error};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostProgress, DeviceHostProgressState, DeviceHostState,
    DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_1::devices::toolchain::download::DownloadOptions;
use orq_devices_1::devices::toolchain::npm_tools::{NATIVE_PREBUILDS, NPM_CI_ARGS, SCRCPY_SERVER, scrcpy_jar_path};
use orq_devices_2::devices::toolchain::android_sdk::{
    CreateAvdDeps, adb_path, avd_dir, clear_golden, create_avd, package_revision, profile_hash, read_avd_marker,
};
use orq_devices_2::devices::toolchain::{DeviceToolName, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{
    BOX_GOLDEN_SNAPSHOT, BoxAvdState, BoxGolden, BoxGoldenMarker, BoxGoldenSource, box_avd_state, box_golden,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::write_box_tool_locks;
use orq_devices_hosts_2::devices::hosts::r#box::agent_device_config::{box_agent_device_config_path, remove_agent_device_config};
use orq_devices_hosts_2::devices::hosts::r#box::local_agent_device::{EnsureLocalAgentDeviceInput, ensure_local_agent_device, local_agent_device_entry};
use orq_devices_hosts_2::devices::hosts::r#box::problems::{UnreachableOs, unreachable_problem};
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::MachineDeviceLoad;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::crypto::random_uuid;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::path::posix;
use rt::process::SIGKILL;
use rt::stream::Readable;
use rt::time::{Timer, set_interval, set_timeout};
use rt::{Deferred, Env, Error, Promise, num, str16};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const PROBE_MS: i64 = 3 * 60_000;
const COMMAND_MS: i64 = 2 * 60_000;
/// One archive: download (the system image is 1.7 GB), check, unpack.
const ARTIFACT_MS: i64 = 60 * 60_000;
const INSTALL_MS: i64 = 20 * 60_000;
const BOOT_MS: i64 = 6 * 60_000;
const GOLDEN_BOOT_MS: i64 = 6 * 60_000;
const SAMPLE_MS: i64 = 30_000;
const AGENT_CHECK_MS: i64 = 30_000;
const TEARDOWN_WAIT_MS: i64 = 2 * 60_000;

/// What [`BoxWindowsAndroidHost::new`] needs.
#[derive(Clone)]
pub struct BoxWindowsAndroidHostDeps {
    pub box_id: String,
    pub label: String,
    pub app_dir: String,
    /// This machine's pinned tools (the agent-device CLI the actions layer runs here).
    pub toolchain: Option<Rc<dyn DeviceToolchain>>,
    /// The box's record now.
    pub record: Rc<dyn Fn() -> Option<Rc<StoredBox>>>,
    /// Its link (whether or not connected now); `None` before it ever connected.
    pub connection: Rc<dyn Fn() -> Option<Rc<dyn BoxConnection>>>,
    pub settings: Rc<dyn Fn() -> DevicesSettings>,
    /// Leases on this host that are active now.
    pub active_leases: Rc<dyn Fn() -> Vec<StoredDeviceLease>>,
    pub logger: Rc<dyn Logger>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Pending,
    Preparing,
    Ready,
    NeedsSetup,
    Failed,
    Stopped,
}

/// The state file's key for the hardware GPU modes that failed (`WindowsGpuFailures`).
const GPU_FAILED_KEY: &str = "windowsGpuFailed";

/// An owner's Windows machine's Android emulators. Its [`DeviceHost`] methods take `&self`; what outlives a call upgrades `this`.
pub struct BoxWindowsAndroidHost {
    this: Weak<Self>,
    id: String,
    deps: BoxWindowsAndroidHostDeps,
    /// `change`.
    events: Emitter<()>,
    /// Where the Android tooling runs: the machine.
    x: Rc<dyn DeviceExecutor>,
    phase: Cell<Phase>,
    detail: RefCell<Option<String>>,
    /// The readiness check being worked on while preparing.
    working: RefCell<Option<String>>,
    probe: RefCell<Option<WindowsAndroidProbe>>,
    checked_at: RefCell<Option<String>>,
    preparing: RefCell<Option<Promise<rt::Result<()>>>>,
    /// Aborts the prepare in progress ([`Self::stop_preparing`]).
    prepare_abort: RefCell<AbortController>,
    progress_listeners: RefCell<Vec<ProgressFn>>,
    layout: RefCell<Option<Rc<AndroidLayout>>>,
    env: RefCell<Option<Env>>,
    hub: RefCell<Option<Rc<HubSupervisor>>>,
    hub_record: RefCell<Option<HubRecord>>,
    agent: RefCell<Option<Rc<AgentDeviceDaemon>>>,
    agent_forward: RefCell<Option<Rc<dyn BoxHostForward>>>,
    /// The agent-device CLI on this machine (entry script), once found or installed.
    local_cli: RefCell<Option<String>>,
    /// The hub's and agent-device's installed versions; `None` until read.
    tool_versions: RefCell<Option<(Option<String>, Option<String>)>>,
    /// What of the pinned toolchain is in place.
    installed: RefCell<IndexMap<WindowsArtifactId, bool>>,
    /// The GPU mode the first profile's golden snapshot was made with; `None`: none yet.
    golden_gpu: RefCell<Option<String>>,
    /// By serial. Whoever changes a record changes it here: what callers hold are copies.
    emulators: RefCell<IndexMap<String, EmulatorRecord>>,
    /// Open proxied streams per device.
    viewers: RefCell<IndexMap<String, i64>>,
    /// Console ports being booted (not yet in `emulators`).
    reserved: Rc<RefCell<IndexSet<i64>>>,
    queue: KeyedQueue,
    /// Boots in flight (a teardown waits for them).
    in_flight: RefCell<Vec<Promise<()>>>,
    /// Keys of the state file this build does not know, and what is remembered of the GPU.
    state_extra: RefCell<Map<String, Value>>,
    /// The last write of the state file; writes run one after another.
    state_writes: RefCell<Promise<()>>,
    mem_available: Cell<Option<i64>>,
    /// When the probe or the memory sample last ran (the capacity basis's `probed_at`).
    sampled_at: RefCell<Option<String>>,
    timers: RefCell<Vec<Timer>>,
    tearing_down: Cell<bool>,
    disposed: Cell<bool>,
}
impl BoxWindowsAndroidHost {
    /// The host `box:<boxId>`; nothing runs there before [`Self::prepare`].
    pub fn new(deps: BoxWindowsAndroidHostDeps) -> Rc<Self> {
        let id = box_device_host_id(&deps.box_id);
        Rc::new_cyclic(|this: &Weak<Self>| {
            let link = link_fn(&deps);
            let host = this.clone();
            let root = Rc::new(move || Some(host.upgrade()?.layout.borrow().as_ref()?.devices.clone()));
            let x = windows_box_executor(link, WindowsExecutorOptions { root });
            Self {
                this: this.clone(),
                id,
                events: Emitter::default(),
                x,
                phase: Cell::new(Phase::Pending),
                detail: RefCell::default(),
                working: RefCell::default(),
                probe: RefCell::default(),
                checked_at: RefCell::default(),
                preparing: RefCell::default(),
                prepare_abort: RefCell::default(),
                progress_listeners: RefCell::default(),
                layout: RefCell::default(),
                env: RefCell::default(),
                hub: RefCell::default(),
                hub_record: RefCell::default(),
                agent: RefCell::default(),
                agent_forward: RefCell::default(),
                local_cli: RefCell::default(),
                tool_versions: RefCell::default(),
                installed: RefCell::default(),
                golden_gpu: RefCell::default(),
                emulators: RefCell::default(),
                viewers: RefCell::default(),
                reserved: Rc::default(),
                queue: KeyedQueue::default(),
                in_flight: RefCell::default(),
                state_extra: RefCell::default(),
                state_writes: RefCell::new(Promise::resolved(())),
                mem_available: Cell::new(None),
                sampled_at: RefCell::default(),
                timers: RefCell::default(),
                tearing_down: Cell::new(false),
                disposed: Cell::new(false),
                deps,
            }
        })
    }

    pub fn box_id(&self) -> &str {
        &self.deps.box_id
    }

    /// What this host's emulators hold of the machine now (its active leases, booting ones too); its machine has no other device host.
    pub fn device_load(&self) -> MachineDeviceLoad {
        let devices = ((self.deps.active_leases)().len() as i64).max(self.leased_count());
        MachineDeviceLoad { devices, bytes: devices as f64 * WINDOWS_EMULATOR_BYTES }
    }

    /// The machine's other device host changed what it holds: capacity may have changed.
    pub fn sibling_changed(&self) {
        self.emit_change();
    }

    /// agent-device runs on this machine and reaches the box's daemon through the `--config` file's forwarded URL; refused until it is
    /// installed. The [`DeviceHost`] methods split the answer: `agent_device_command`, and the refusal in `agent_device_command_error`.
    pub fn agent_device_command(&self) -> rt::Result<AgentDeviceCommand> {
        let known = self.local_cli.borrow().clone();
        let Some(entry) = known.or_else(|| local_agent_device_entry(&self.deps.app_dir, self.deps.toolchain.as_deref())) else {
            let label = &self.deps.label;
            return refuse(
                Code::Unavailable,
                format!("agent-device is not installed on this machine yet; it installs when {label} is prepared. Try again shortly."),
            );
        };
        self.local_cli.replace(Some(entry.clone()));
        Ok(AgentDeviceCommand { command: rt::process::node_path(), args: vec![entry], ..Default::default() })
    }

    pub fn is_ready(&self) -> bool {
        self.phase.get() == Phase::Ready && self.connected()
    }

    /// Install and start what is missing (joins a run in progress). It runs whether or not the answer is awaited. Fails with a
    /// `DeviceError` for the owner; the host is then `needs-setup` (a fix action can retry) or `failed`.
    pub fn prepare(&self, _link: Rc<dyn BoxConnection>, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> Promise<rt::Result<()>> {
        if self.disposed.get() || self.tearing_down.get() {
            return Promise::resolved(refuse(Code::Unavailable, format!("{} is no longer a device host.", self.deps.label)));
        }
        if let Some(listener) = on_progress {
            let mut listeners = self.progress_listeners.borrow_mut();
            if !listeners.iter().any(|known| Rc::ptr_eq(known, &listener)) {
                listeners.push(listener);
            }
        }
        if let Some(preparing) = &*self.preparing.borrow() {
            return preparing.clone();
        }
        let (host, signal) = (self.rc(), AbortSignal::any(&[signal.clone(), self.prepare_abort.borrow().signal()]));
        let preparing = rt::spawn(async move {
            let prepared = host.run_prepare(&signal).await;
            host.preparing.replace(None);
            host.progress_listeners.borrow_mut().clear();
            prepared
        });
        if !preparing.is_settled() {
            self.preparing.replace(Some(preparing.clone()));
        }
        preparing
    }

    /// End the prepare in progress (it fails with `CANCELLED`) and wait for it: what it started is then known, and can be stopped.
    async fn stop_preparing(&self) {
        let message = format!("{} was stopped while it was being prepared.", self.deps.label);
        let abort = self.prepare_abort.take();
        abort.abort_with(DeviceError::new(Code::Cancelled, message).into());
        let preparing = self.preparing.borrow().clone();
        if let Some(preparing) = preparing {
            let _ = preparing.await;
        }
    }

    // Lifecycle (the factory calls these)

    /// The box's link came back or dropped, or its record changed. A drop forgets the forwards (the hub and devices keep running there).
    pub fn link_changed(&self) {
        if !self.connected() && self.phase.get() == Phase::Ready {
            if let Some(hub) = self.hub() {
                hub.forget().detach();
            }
            if let Some(agent) = self.agent() {
                agent.forget();
            }
            if let Some(forward) = self.agent_forward.take() {
                rt::spawn(async move { forward.close().await }).detach();
            }
            self.phase.set(Phase::Pending);
        }
        self.emit_change();
    }

    /// Idle: stop the hub and the agent-device daemon there (the next prepare starts them).
    pub async fn stop_helpers(&self) -> rt::Result<()> {
        self.stop_preparing().await;
        if let Some(hub) = self.hub() {
            let _ = hub.stop().await;
        }
        if let Some(agent) = self.agent() {
            let _ = agent.stop().await;
        }
        self.close_agent_forward().await;
        self.stop_timers();
        self.set_phase(Phase::Stopped, None);
        Ok(())
    }

    /// The plugin, Android or the machine's devices went off: no new boot; boots in flight end (bounded); every emulator and helper there
    /// stops, then the host is disposed. From its first poll on, `boot` refuses.
    pub async fn teardown(&self) -> rt::Result<()> {
        self.tearing_down.set(true);
        self.stop_preparing().await;
        let in_flight = self.in_flight.borrow().clone();
        if !in_flight.is_empty() {
            let waited = Deferred::new();
            let expired = waited.clone();
            let timer = set_timeout(TEARDOWN_WAIT_MS, move || {
                expired.resolve(());
            });
            let settled = rt::spawn(async move {
                rt::promise::all_settled(in_flight).await;
            });
            rt::promise::race([settled, waited.promise()]).await;
            timer.clear();
        }
        let layout = self.layout.borrow().clone();
        if let Some(layout) = layout.filter(|_| self.connected() && self.env.borrow().is_some()) {
            let records: Vec<EmulatorRecord> = self.emulators.borrow().values().cloned().collect();
            for record in &records {
                if let Err(error) = self.stop_record(record).await {
                    self.warn(format!("stopping {} on {} failed {}", record.serial, self.id, error.message()));
                }
            }
            self.stop_helpers().await?;
            let _ = self.exec(&adb_path(&layout.sdk), &["kill-server"], self.limits(None, 20_000)).await;
        }
        self.dispose().await
    }

    fn hub(&self) -> Option<Rc<HubSupervisor>> {
        self.hub.borrow().clone()
    }

    fn agent(&self) -> Option<Rc<AgentDeviceDaemon>> {
        self.agent.borrow().clone()
    }

    fn connected(&self) -> bool {
        (self.deps.connection)().is_some_and(|link| link.connected())
    }

    fn emit_change(&self) {
        if !self.disposed.get() {
            self.events.emit(&());
        }
    }
}
#[async_trait(?Send)]
impl DeviceHost for BoxWindowsAndroidHost {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Byo
    }
    fn label(&self) -> &str {
        &self.deps.label
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Android]
    }
    fn state(&self) -> DeviceHostState {
        let state = |status, detail: &str| DeviceHostState { status, detail: Some(detail.to_owned()) };
        if !(self.deps.settings)().android.enabled {
            return state(DeviceHostStatus::Disabled, &format!("{} is off in Settings → Devices.", DEVICE_PLATFORM_LABELS.android));
        }
        let Some(record) = (self.deps.record)().filter(|record| !matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed")) else {
            return state(DeviceHostStatus::Stopping, "The machine is being removed.");
        };
        if record.state == "pairing" {
            return state(DeviceHostStatus::NeedsSetup, "Pair this machine first (Settings → Machines).");
        }
        if !self.connected() {
            return state(DeviceHostStatus::Unreachable, "Your Windows machine is offline (its orq-agent is not connected).");
        }
        let detail = self.detail.borrow().clone();
        match self.phase.get() {
            Phase::Pending => state(DeviceHostStatus::Starting, "Connecting to the machine…"),
            Phase::Preparing => state(DeviceHostStatus::Starting, detail.as_deref().unwrap_or("Preparing the machine…")),
            Phase::Ready => state(DeviceHostStatus::Ready, &ready_detail(self.capacity().total)),
            Phase::NeedsSetup => DeviceHostState { status: DeviceHostStatus::NeedsSetup, detail },
            Phase::Stopped => state(DeviceHostStatus::NeedsSetup, "Idle: its device helpers start again when a device is opened."),
            Phase::Failed => DeviceHostState { status: DeviceHostStatus::Failed, detail },
        }
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks();
        let ready = checks.iter().all(|check| check.state == DeviceReadinessState::Ok);
        DeviceHostReadiness { ready, checks, checked_at: self.checked_at.borrow().clone() }
    }
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        if self.connected() && self.phase.get() != Phase::Preparing {
            if let Err(error) = self.probe_again(signal).await {
                self.warn(format!("probing {} failed {}", self.id, error.message()));
            }
            self.checked_at.replace(Some(rt::date::now_iso()));
            self.emit_change();
        }
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        let used = self.leased_count();
        let probe = self.probe.borrow().clone();
        let Some(probe) = probe.filter(|_| (self.deps.settings)().android.enabled) else {
            return DeviceCapacity { used, total: 0, basis: None };
        };
        let probed_at = self.sampled_at.borrow().clone().unwrap_or_else(rt::date::now_iso);
        DeviceCapacity { used, total: self.capacity_total(), basis: Some(windows_capacity_basis(&probe, self.mem_available.get(), &probed_at)) }
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        let record = (self.deps.record)()?;
        Some(DeviceHostBoxInfo {
            box_id: record.id.clone(),
            provider: record.provider.clone(),
            hourly_usd: Some(0.0),
            started_at: record.ready_at.clone().flatten().unwrap_or_else(|| record.created_at.clone()),
            deadline_at: None,
        })
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else {
            return refuse(Code::PlatformNotReady, format!("{} is not connected: start orq-agent on it.", self.deps.label));
        };
        self.prepare(link, signal, Some(on_progress)).await
    }
    fn hub_origin(&self) -> Option<String> {
        self.hub()?.origin()
    }
    fn hub_token(&self) -> Option<String> {
        self.hub()?.token()
    }
    /// Android streams by serial (serve-emu); there is no iOS here.
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        Some(DeviceHostStreamInfo { ios_h264: false })
    }
    fn viewer_active(&self, _device_id: &str) {
        if let Some(hub) = self.hub() {
            hub.note_viewer();
        }
    }
    fn viewers_changed(&self, device_id: &str, count: i64) {
        if count > 0 {
            self.viewers.borrow_mut().insert(device_id.to_owned(), count);
        } else {
            self.viewers.borrow_mut().shift_remove(device_id);
        }
        self.tell_viewers();
    }
    fn agent_device_config_path(&self) -> Option<String> {
        let agent = self.agent.borrow().clone();
        agent?.config_path()
    }
    fn agent_device_command(&self) -> Option<AgentDeviceCommand> {
        BoxWindowsAndroidHost::agent_device_command(self).ok()
    }
    fn agent_device_command_error(&self) -> Option<rt::Error> {
        BoxWindowsAndroidHost::agent_device_command(self).err()
    }
    fn problems(&self) -> Vec<MachineProblem> {
        let machine = self.machine_name();
        if !self.connected() && (self.deps.record)().is_some_and(|record| record.state == "ready") {
            return vec![unreachable_problem(&machine, UnreachableOs::Linux)];
        }
        let input = WindowsProblemsInput { machine, desktop_session: self.desktop_session(), golden_gpu: self.golden_gpu.borrow().clone() };
        self.probe.borrow().as_ref().map(|probe| windows_probe_problems(probe, &input)).unwrap_or_default()
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        let mut devices = Vec::new();
        let layout = self.layout.borrow().clone();
        if let Some(layout) = layout.filter(|_| self.connected()) {
            for profile in self.profiles() {
                if box_avd_state(&*self.x, &layout.avd, &profile).await? != BoxAvdState::Missing {
                    devices.push(shutdown_device(&self.id, &profile));
                }
            }
        }
        devices.extend(self.emulators.borrow().values().filter(|record| !record.golden).map(|record| running_device(&self.id, record)));
        Ok(devices)
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        if self.tearing_down.get() {
            return refuse(Code::Unavailable, format!("{} is being turned off.", self.deps.label));
        }
        let (host, signal) = (self.rc(), signal.clone());
        let run = rt::spawn(async move { host.boot_now(request, signal, on_progress).await });
        let booting = run.clone();
        let settled = rt::spawn(async move {
            let _ = booting.await;
        });
        self.in_flight.borrow_mut().push(settled.clone());
        let host = self.rc();
        rt::spawn(async move {
            settled.clone().await;
            host.in_flight.borrow_mut().retain(|other| !other.ptr_eq(&settled));
        })
        .detach();
        run.await
    }
    async fn shutdown(&self, device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        let record = self.emulators.borrow().get(device_id).cloned();
        match record {
            Some(record) => self.stop_record(&record).await,
            None => Ok(()),
        }
    }
    async fn release(&self, lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        let Some(device_id) = lease.device_id.as_ref().filter(|_| self.connected()) else { return Ok(()) };
        // Only the emulator booted for THIS lease: a lost lease's serial may name a golden boot now.
        let record = self.emulators.borrow().get(device_id).cloned();
        match record.filter(|record| !record.golden && record.lease_id.as_ref() == Some(&lease.id)) {
            Some(record) => self.stop_record(&record).await,
            None => Ok(()),
        }
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        let label = &self.deps.label;
        if command != DeviceHostTool::Adb {
            return refuse(Code::InvalidArgument, format!("{label} runs Android emulators: there is no {command} there."));
        }
        self.require_link()?;
        let layout = self.layout.borrow().clone();
        let Some(layout) = layout.filter(|_| self.env.borrow().is_some()) else {
            return refuse(Code::PlatformNotReady, format!("{label} is not ready yet."));
        };
        let limits = self.limits(options.signal.as_ref(), options.timeout_ms.unwrap_or(COMMAND_MS));
        let result = (self.x.exec())(adb_path(&layout.sdk), args.to_vec(), limits).await?;
        if result.exit_code == -1 {
            return refuse(Code::Unavailable, format!("adb could not run on {label}: {}", last_line(&result)));
        }
        Ok(DeviceCommandResult { exit_code: result.exit_code, stdout: result.stdout, stderr: result.stderr })
    }
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        let link = self.require_link()?;
        let path = posix::join(&[&self.layout()?.uploads, &random_uuid(), &safe_file_name(name)]);
        link.write_file(&path, BoxFileData::Stream(stream), BoxWriteFileOptions { mkdirs: Some(true), mode: Some(0o600) }).await?;
        if let Some(signal) = signal {
            signal.throw_if_aborted()?;
        }
        Ok(DeviceUploadedFile { path })
    }
    /// TS always has the method (it refuses on an owner's machine).
    fn can_destroy(&self) -> bool {
        true
    }
    async fn destroy(&self) -> rt::Result<()> {
        refuse(Code::InvalidArgument, format!("{} is your own machine: it is never destroyed.", self.deps.label))
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// Stop watching: the hub, agent-device and emulators keep running there (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()> {
        self.disposed.set(true);
        self.stop_preparing().await;
        self.stop_timers();
        if let Some(hub) = self.hub() {
            let _ = hub.forget().await;
        }
        if let Some(agent) = self.agent() {
            agent.forget();
        }
        self.close_agent_forward().await;
        let _ = remove_agent_device_config(&box_agent_device_config_path(&self.deps.app_dir, &self.id)).await;
        let writes = self.state_writes.borrow().clone();
        writes.await;
        self.events.remove_all();
        Ok(())
    }
}

/// The hub's launcher script under the device root.
const HUB_LAUNCHER_FILE: &str = "hub-launcher.mjs";

/// Whether an AVD can boot leases here ([`BoxWindowsAndroidHost::avd_usable`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AvdUse {
    Usable,
    Outdated,
    Missing,
}

// Preparing
impl BoxWindowsAndroidHost {
    async fn run_prepare(&self, signal: &AbortSignal) -> rt::Result<()> {
        self.set_phase(Phase::Preparing, Some("Checking the machine…"));
        let Err(error) = self.prepare_steps(signal).await else { return Ok(()) };
        let failed_check = self.working.take();
        self.checked_at.replace(Some(rt::date::now_iso()));
        if let Some(reason) = signal.reason() {
            self.set_phase(Phase::NeedsSetup, Some("Preparing the machine was cancelled."));
            return Err(if is_device_error(&reason) { reason } else { error });
        }
        let known = is_device_error(&error);
        let message = if known { error.message().to_owned() } else { format!("Preparing {} failed: {}", self.deps.label, error.message()) };
        if let Some(check) = &failed_check {
            self.emit_progress(&failed_step(check, &message));
        }
        self.warn(format!("preparing {} failed: {message}", self.id));
        // WHPX and the profile are the owner's to fix: needs setup; anything else may be retried.
        self.set_phase(if failed_check.is_some() { Phase::NeedsSetup } else { Phase::Failed }, Some(&message));
        Err(if known { error } else { not_ready(message) })
    }

    async fn prepare_steps(&self, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running, Skipped};
        self.work_on("whpx");
        self.step("whpx", "Checking the machine", Running, 2, None);
        let probe = self.probe_box(Some(signal)).await?;
        self.require_basics(&probe)?;
        let layout = self.layout()?;
        self.step("whpx", "Checking the machine", Done, 5, Some(&format!("WHPX on, {} CPUs, {} free", probe.cpus, gib(probe.free_mem_bytes))));
        for dir in [
            &layout.devices,
            &layout.tmp,
            &layout.home,
            &layout.android_user,
            &layout.logs,
            &layout.uploads,
            &layout.hub_state,
            &layout.downloads,
            &layout.npm_cache,
            &layout.agent_device_state,
            &layout.agent_device_home,
            &layout.agent_device_claims,
            &layout.runtime,
        ] {
            self.x.mkdir(dir, None).await?;
        }
        self.reattach().await?;

        self.refresh_installed().await?;
        let missing: Vec<&WindowsArtifact> = WINDOWS_ANDROID_ARTIFACTS.iter().filter(|artifact| !self.is_installed(artifact.id)).collect();
        if !missing.is_empty()
            && let Some(free) = probe.disk_free_bytes.filter(|free| *free < WINDOWS_TOOLCHAIN_DISK_BYTES)
        {
            self.work_on("disk");
            let message = format!(
                "{} needs about {} free on its system drive for the Android tools (it has {}): free some space there, then try again.",
                self.deps.label,
                gib(Some(WINDOWS_TOOLCHAIN_DISK_BYTES)),
                gib(Some(free))
            );
            return refuse(Code::PlatformNotReady, message);
        }
        for (index, artifact) in missing.iter().enumerate() {
            let percent = 6 + num::round(index as f64 / missing.len() as f64 * 40.0) as i64;
            self.install_artifact(artifact, signal, percent).await?;
        }
        if missing.iter().any(|artifact| artifact.id == WindowsArtifactId::Emulator) {
            // The emulator's own WHPX check, now that it is there.
            self.require_basics(&self.probe_box(Some(signal)).await?)?;
        }

        if self.tools_current() {
            self.step("tools", "Device tools", Skipped, 50, Some("Already installed"));
        } else {
            self.install_tools(signal).await?;
        }
        let jar = scrcpy_jar_path(&layout.tools);
        if !self.x.exists(&jar).await?
            && let Err(error) = (self.x.download())(SCRCPY_SERVER.download, jar, DownloadOptions { signal: signal.clone(), on_progress: None }).await
        {
            self.warn(format!("seeding scrcpy-server on {} failed (the hub fetches it on first stream) {}", self.id, error.message()));
        }

        self.ensure_avds(signal).await?;
        if let Some(first) = self.profiles().into_iter().next() {
            self.work_on("golden");
            let label = format!("Preparing {} for first use", first.label);
            self.step("golden", &label, Running, 60, None);
            let host = self.rc();
            let report: ProgressFn = Rc::new(move |progress| {
                host.emit_progress(&DeviceHostProgress { step: "golden".to_owned(), percent: Some(60.0), ..progress });
            });
            let golden = self.ensure_golden(first, signal, report).await?;
            self.step("golden", &label, Done, 80, Some(&golden_detail(golden.as_ref())));
        }

        self.work_on("hub");
        self.step("hub", "Starting the device hub", Running, 82, None);
        self.set_detail("Starting the device hub…");
        self.exec(&adb_path(&layout.sdk), &["start-server"], self.limits(None, 60_000)).await?;
        self.ensure_hub().await?;
        self.step("hub", "Starting the device hub", Done, 88, None);

        self.work_on("agent-device");
        self.step("agent-device", "Starting agent-device", Running, 90, None);
        self.set_detail("Starting agent-device…");
        self.ensure_agent_device(signal).await?;
        self.step("agent-device", "Starting agent-device", Done, 94, None);

        self.work_on("tool:agent-device-local");
        self.step("tool:agent-device-local", "agent-device on this machine", Running, 95, None);
        let input = EnsureLocalAgentDeviceInput { app_dir: self.deps.app_dir.clone(), toolchain: self.deps.toolchain.clone(), signal: signal.clone() };
        let cli = ensure_local_agent_device(input).await;
        let cli = cli.map_err(|error| not_ready(format!("Installing agent-device on this machine failed: {}", error.message())))?;
        self.local_cli.replace(Some(cli));
        self.step("tool:agent-device-local", "agent-device on this machine", Done, 98, None);

        self.working.replace(None);
        self.sample().await;
        signal.throw_if_aborted()?;
        self.start_timers();
        self.checked_at.replace(Some(rt::date::now_iso()));
        self.set_phase(Phase::Ready, None);
        self.step("ready", "Ready", Done, 100, None);
        Ok(())
    }

    /// What the owner must fix before anything is installed: a user profile for the device root, and WHPX.
    fn require_basics(&self, probe: &WindowsAndroidProbe) -> rt::Result<()> {
        if probe.root.as_ref().is_none_or(|root| root.is_empty()) {
            let message = format!(
                "{} has no user profile to keep the Android tools in: sign in to it once with the account that will use it, then try again.",
                self.deps.label
            );
            return refuse(Code::PlatformNotReady, message);
        }
        match whpx_problem(probe, &self.machine_name()) {
            Some(whpx) => refuse(Code::PlatformNotReady, with_fix(&whpx)),
            None => Ok(()),
        }
    }

    /// What a readiness refresh does while the machine is reachable.
    async fn probe_again(&self, signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.probe_box(signal).await?;
        if self.layout.borrow().is_some() {
            self.refresh_installed().await?;
        }
        if let Some(agent) = self.agent()
            && !agent.check().await
        {
            let _ = agent.ensure(signal).await;
        }
        Ok(())
    }

    async fn probe_box(&self, signal: Option<&AbortSignal>) -> rt::Result<WindowsAndroidProbe> {
        let options = PowerShellOptions { timeout_ms: Some(PROBE_MS), signal: signal.cloned(), ..Default::default() };
        let value = run_power_shell(&self.link(), WIN_PROBE_SCRIPT, options).await?;
        let probe = parse_windows_probe(&json::stringify(&value))?;
        let before = self.probe.borrow().is_some().then(|| self.problems());
        self.probe.replace(Some(probe.clone()));
        self.sampled_at.replace(Some(rt::date::now_iso()));
        if probe.free_mem_bytes.is_some() {
            self.mem_available.set(probe.free_mem_bytes);
        }
        if self.layout.borrow().is_none()
            && let Some(root) = probe.root.as_ref().filter(|root| !root.is_empty())
        {
            self.layout.replace(Some(Rc::new(android_layout_at(root))));
        }
        let layout = self.layout.borrow().clone();
        if let Some(layout) = layout {
            let options = WindowsAndroidEnvOptions { root: layout.devices.clone(), adb_port: adb_server_port(&layout.devices) };
            self.env.replace(Some(build_windows_android_env(&layout, &probe, &options)));
            self.read_tool_versions().await?;
        }
        if before.is_some_and(|before| before != self.problems()) {
            self.emit_change();
        }
        Ok(probe)
    }

    fn is_installed(&self, id: WindowsArtifactId) -> bool {
        self.installed.borrow().get(&id) == Some(&true)
    }

    /// Which pinned archives are in place (their pin file and marker file).
    async fn refresh_installed(&self) -> rt::Result<()> {
        let root = self.layout()?.devices.clone();
        for artifact in WINDOWS_ANDROID_ARTIFACTS {
            let dest = posix::join(&[&root, artifact.dest]);
            let pin = self.x.read_text(&posix::join(&[&dest, ".orq-pin"])).await?.unwrap_or_default();
            let mut ok = str16::trim(&pin).to_lowercase() == artifact.sha256 && self.x.exists(&posix::join(&[&dest, artifact.check])).await?;
            if ok && artifact.id == WindowsArtifactId::Emulator {
                ok = self.x.exists(&posix::join(&[&dest, "package.xml"])).await?;
            }
            self.installed.borrow_mut().insert(artifact.id, ok);
        }
        Ok(())
    }

    async fn install_artifact(&self, artifact: &WindowsArtifact, signal: &AbortSignal, percent: i64) -> rt::Result<()> {
        let layout = self.layout()?;
        let step = format!("win:{}", artifact.id);
        let label = format!("Installing {} {}", artifact.label, artifact.version);
        self.work_on(&step);
        let size = artifact.size.filter(|size| *size != 0).map(|size| format!("{} MB", num::round(size as f64 / 1e6)));
        self.step(&step, &label, DeviceHostProgressState::Running, percent, size.as_deref());
        self.set_detail(&format!("{label}…"));
        let dest = posix::join(&[&layout.devices, artifact.dest]);
        let env = [
            ("ORQ_URL", artifact.url.to_string()),
            ("ORQ_SHA256", artifact.sha256.to_string()),
            ("ORQ_ZIP", windows_artifact_zip(&layout, artifact)),
            ("ORQ_DEST", dest.clone()),
            ("ORQ_INNER", artifact.inner.to_owned()),
            ("ORQ_CHECK", artifact.check.replace('/', "\\")),
        ];
        let options = PowerShellOptions {
            env: Some(env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect()),
            timeout_ms: Some(ARTIFACT_MS),
            signal: Some(signal.clone()),
            session: None,
        };
        let value = run_power_shell(&self.link(), WIN_INSTALL_ARCHIVE_SCRIPT, options).await?;
        if value.get("ok") != Some(&Value::Bool(true)) {
            let why = value.get("error").and_then(Value::as_str).unwrap_or("no reason given");
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {why}", self.deps.label));
        }
        if artifact.id == WindowsArtifactId::Emulator {
            self.x.write_text(&posix::join(&[&dest, "package.xml"]), WINDOWS_EMULATOR_PACKAGE_XML, None).await?;
        }
        self.installed.borrow_mut().insert(artifact.id, true);
        let cached = value.get("cached") == Some(&Value::Bool(true));
        self.step(&step, &label, DeviceHostProgressState::Done, percent, cached.then_some("Already there"));
        Ok(())
    }

    /// The pinned npm tools: the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node, then the native prebuilds.
    async fn install_tools(&self, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        self.work_on("tools");
        let label = "Installing the device tools";
        self.step("tools", label, DeviceHostProgressState::Running, 48, None);
        self.set_detail(&format!("{label}…"));
        write_box_tool_locks(&*(self.link())()?, &layout.tools).await?;
        let node = windows_node_path(&layout.devices);
        let on_line = self.line_reporter("tools", label);
        let within = |cwd: &str| ExecOptions { cwd: Some(cwd.to_owned()), on_line: Some(on_line.clone()), ..self.limits(Some(signal), INSTALL_MS) };
        let npm = windows_npm_cli(&layout.devices);
        let args: Vec<&str> = std::iter::once(npm.as_str()).chain(NPM_CI_ARGS.iter().copied()).collect();
        let result = self.exec(&node, &args, within(&layout.tools)).await?;
        if result.exit_code == 0 {
            for (package, prebuild) in NATIVE_PREBUILDS {
                let dir = posix::join(&[&layout.tools, package]);
                if !self.x.exists(&dir).await? {
                    continue;
                }
                let script = posix::join(&[&layout.tools, prebuild.script]);
                let args: Vec<&str> = std::iter::once(script.as_str()).chain(prebuild.args.iter().copied()).collect();
                let built = self.exec(&node, &args, within(&dir)).await?;
                if built.exit_code != 0 {
                    on_line(&format!(
                        "warning: the prebuilt binary of {} was not installed ({}); the hub fetches it when WebRTC is first used.",
                        package.replacen("node_modules/", "", 1),
                        or_exit(last_line(&built), built.exit_code)
                    ));
                }
            }
        }
        self.read_tool_versions().await?;
        if result.exit_code != 0 || !self.tools_current() {
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {}", self.deps.label, failure_of(&result)));
        }
        self.step("tools", label, DeviceHostProgressState::Done, 50, None);
        Ok(())
    }

    async fn read_tool_versions(&self) -> rt::Result<()> {
        let versions = installed_tool_versions(&self.x, &self.layout()?.tools).await?;
        self.tool_versions.replace(Some(versions));
        Ok(())
    }

    fn tools_current(&self) -> bool {
        tools_current(self.tool_versions.borrow().as_ref())
    }

    /// An AVD for every configured profile, with the Windows guest RAM (outdated ones made again while none of their instances runs).
    async fn ensure_avds(&self, signal: &AbortSignal) -> rt::Result<()> {
        for profile in self.profiles() {
            match self.avd_usable(&profile).await? {
                AvdUse::Usable => continue,
                AvdUse::Outdated if self.instances_of(&profile.id) > 0 => continue,
                _ => {}
            }
            self.work_on("avds");
            let label = format!("Creating the {} emulator", profile.label);
            self.step("avds", &label, DeviceHostProgressState::Running, 52, None);
            let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
            self.queue.run(&id, async move { host.create_avd(&profile, &signal).await }).await?;
            self.step("avds", &label, DeviceHostProgressState::Done, 58, None);
        }
        Ok(())
    }

    /// The AVD is current (its marker names this config) and has the Windows guest RAM.
    async fn avd_usable(&self, profile: &DeviceProfile) -> rt::Result<AvdUse> {
        let layout = self.layout()?;
        match box_avd_state(&*self.x, &layout.avd, profile).await? {
            BoxAvdState::Missing => return Ok(AvdUse::Missing),
            BoxAvdState::Outdated => return Ok(AvdUse::Outdated),
            _ => {}
        }
        let config = self.x.read_text(&posix::join(&[&avd_dir(&layout.avd, &profile.id), "config.ini"])).await?.unwrap_or_default();
        Ok(if has_windows_avd_ram(&config) { AvdUse::Usable } else { AvdUse::Outdated })
    }

    async fn create_avd(&self, profile: &DeviceProfile, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let deps = CreateAvdDeps { exec: self.x.exec(), env: self.env(), executor: Some(self.x.clone()) };
        create_avd(&sdk_paths(&layout), profile, &deps, signal).await?;
        let config_path = posix::join(&[&avd_dir(&layout.avd, &profile.id), "config.ini"]);
        let config = self.x.read_text(&config_path).await?.unwrap_or_default();
        self.x.write_text(&config_path, &patch_windows_avd_config(&config), None).await
    }

    async fn emulator_revision(&self) -> rt::Result<Option<String>> {
        package_revision(&self.layout()?.sdk, "emulator", Some(&*self.x)).await
    }

    fn desktop_session(&self) -> bool {
        (self.deps.connection)().is_some_and(|link| link.capabilities().iter().any(|capability| capability.as_str() == "desktop-session"))
    }

    /// The GPU of the last probe hardware modes can use.
    fn host_gpu(&self) -> Option<WindowsGpuAdapter> {
        self.probe.borrow().as_ref().and_then(|probe| windows_host_gpu(&probe.gpus).cloned())
    }

    /// The modes a golden made now tries, best first.
    async fn gpu_plan(&self) -> rt::Result<Vec<WindowsGpuAttempt>> {
        let input = WindowsGpuPlanInput {
            desktop_session: self.desktop_session(),
            gpu: self.host_gpu(),
            failed: read_gpu_failures(self.state_extra.borrow().get(GPU_FAILED_KEY)),
            emulator_revision: None,
        };
        Ok(windows_gpu_plan(&WindowsGpuPlanInput { emulator_revision: self.emulator_revision().await?, ..input }))
    }

    /// Remembers the GPU mode of the first profile's golden snapshot.
    fn note_golden(&self, profile: &DeviceProfile, gpu: &str) {
        if self.profiles().first().is_some_and(|first| first.id == profile.id) {
            self.golden_gpu.replace(Some(gpu.to_owned()));
        }
    }

    /// The profile's usable golden snapshot, made here when missing; `None` when it cannot be made now (instances of an older AVD run).
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> Promise<rt::Result<Option<BoxGolden>>> {
        let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
        self.queue.run(&id, async move { host.ensure_golden_now(&profile, &signal, on_progress).await })
    }
    async fn ensure_golden_now(&self, profile: &DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<Option<BoxGolden>> {
        let layout = self.layout()?;
        if self.avd_usable(profile).await? != AvdUse::Usable {
            if self.instances_of(&profile.id) > 0 {
                return Ok(None);
            }
            on_progress(creating_avd(profile));
            self.create_avd(profile, signal).await?;
        }
        let revision = self.emulator_revision().await?;
        let state = box_avd_state(&*self.x, &layout.avd, profile).await?;
        if let Some(found) = box_golden(&*self.x, &layout.avd, profile, state, revision.as_deref()).await? {
            self.note_golden(profile, &found.gpu);
            return Ok(Some(found));
        }
        if self.instances_of(&profile.id) > 0 {
            return Ok(None);
        }
        let device_density = read_avd_marker(&layout.avd, &profile.id, Some(&*self.x)).await.and_then(|marker| marker.device_density);
        let gpu = self.host_gpu();
        let worked = try_gpu_modes(
            &self.gpu_plan().await?,
            async |attempt| self.make_golden(profile, attempt, device_density, signal, on_progress.clone()).await,
            async |attempt, failed| {
                if attempt.gpu == WINDOWS_SOFTWARE_GPU_MODE {
                    return Ok(());
                }
                let signature = gpu.as_ref().filter(|_| failed).map(|gpu| windows_gpu_signature(gpu, revision.as_deref()));
                self.remember_gpu(attempt.gpu, signature).await;
                if failed {
                    self.warn(format!(
                        "golden {} on {}: -gpu {} ({} session) failed; it is skipped for this GPU and emulator",
                        profile.id, self.id, attempt.gpu, attempt.session
                    ));
                }
                Ok(())
            },
            signal,
        )
        .await?;
        let marker = BoxGoldenMarker {
            snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(),
            gpu: worked.gpu.to_string(),
            config_hash: profile_hash(profile),
            emulator_revision: revision,
            created_at: rt::date::now_iso(),
            source: None,
            abi: None,
        };
        write_golden_marker(&*self.x, &layout.avd, &profile.id, &marker).await?;
        self.note_golden(profile, worked.gpu.as_str());
        let made = format!("[devices] golden {} on {}: made with -gpu {} ({} session)", profile.id, self.id, worked.gpu, worked.session);
        self.deps.logger.info(&made);
        self.emit_change();
        Ok(Some(BoxGolden { snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(), gpu: worked.gpu.to_string(), source: BoxGoldenSource::Built }))
    }

    /// One golden boot with a GPU mode.
    async fn make_golden(
        &self,
        profile: &DeviceProfile,
        attempt: WindowsGpuAttempt,
        device_density: Option<f64>,
        signal: &AbortSignal,
        on_progress: ProgressFn,
    ) -> rt::Result<()> {
        let layout = self.layout()?;
        clear_golden(&layout.avd, &profile.id, Some(&*self.x)).await?;
        let (reserving, tracking, untracking, checking, id) = (self.rc(), self.rc(), self.rc(), self.rc(), profile.id.clone());
        let deps = GoldenDeps {
            exec: self.x.exec(),
            sdk: layout.sdk.clone(),
            avd_home: layout.avd.clone(),
            logs: layout.logs.clone(),
            env: self.env(),
            kvm: KvmMode::Direct,
            reserve_ports: Rc::new(move || Box::pin(reserving.reserve_ports(false))),
            track: Rc::new(move |record| {
                let (host, record) = (tracking.clone(), golden_record(record, &id));
                Box::pin(async move {
                    host.emulators.borrow_mut().insert(record.serial.clone(), record);
                    host.persist_state().await;
                    Ok(())
                })
            }),
            untrack: Rc::new(move |serial| {
                let host = untracking.clone();
                Box::pin(async move {
                    host.emulators.borrow_mut().shift_remove(&serial);
                    host.persist_state().await;
                    Ok(())
                })
            }),
            helper_apks: helper_apks(&*self.x, &layout.tools).await,
            logger: self.deps.logger.clone(),
            marker: appdir_marker(&layout),
            executor: Some(self.x.clone()),
            gpu: Some(attempt.gpu.to_string()),
            snapshot_name: Some(BOX_GOLDEN_SNAPSHOT.to_owned()),
            boot_timeout_ms: Some(GOLDEN_BOOT_MS),
            density: Some(avd_hardware(profile).density as f64),
            cutout_density: device_density.filter(|density| *density != 0.0),
            check_render: attempt.hardware.then(|| -> CheckRenderFn {
                Rc::new(move |serial, signal| {
                    let host = checking.clone();
                    Box::pin(async move { host.check_hardware_render(&serial, &signal, attempt.gpu).await })
                })
            }),
        };
        create_golden_snapshot(profile, &deps, signal, on_progress).await
    }

    /// A hardware mode must render on the GPU: the emulator falls back to a software rasterizer (SwiftShader, Microsoft's WARP)
    /// silently.
    async fn check_hardware_render(&self, serial: &str, signal: &AbortSignal, gpu: WindowsGpuMode) -> rt::Result<()> {
        let adb = adb_path(&self.layout()?.sdk);
        let dump = self.exec(&adb, &["-s", serial, "shell", "dumpsys SurfaceFlinger"], self.limits(Some(signal), 30_000)).await?;
        // The emulator's stdout and stderr logs (Start-Process keeps them apart).
        let log_path = self.emulators.borrow().get(serial).map(|record| record.log_path.clone()).filter(|path| !path.is_empty());
        let log = match log_path {
            Some(path) => read_emulator_log(&*self.x, &path).await?,
            None => String::new(),
        };
        if windows_renders_in_software(stdout_of(&dump), &log) == Some(true) {
            return Err(Error::new(format!("-gpu {gpu} rendered in software (the emulator did not reach this GPU)")));
        }
        Ok(())
    }

    /// Remember (with a signature) or forget (`None`) a hardware mode's failure, in the machine's state file.
    async fn remember_gpu(&self, mode: WindowsGpuMode, signature: Option<String>) {
        {
            let mut extra = self.state_extra.borrow_mut();
            let mut failures = read_gpu_failures(extra.get(GPU_FAILED_KEY));
            if failures.get(&mode) == signature.as_ref() {
                return;
            }
            match signature {
                Some(signature) => failures.insert(mode, signature),
                None => failures.shift_remove(&mode),
            };
            if failures.is_empty() {
                extra.shift_remove(GPU_FAILED_KEY);
            } else {
                let failures = failures.into_iter().map(|(mode, signature)| (mode.to_string(), Value::String(signature))).collect();
                extra.insert(GPU_FAILED_KEY.to_owned(), Value::Object(failures));
            }
        }
        self.persist_state().await;
    }

    async fn ensure_hub(&self) -> rt::Result<()> {
        let layout = self.layout()?;
        let launcher = posix::join(&[&layout.devices, HUB_LAUNCHER_FILE]);
        let text = rt::fs::sync::read_file_to_string(&HUB_LAUNCHER)?;
        if self.x.read_text(&launcher).await?.as_ref() != Some(&text) {
            self.x.write_text(&launcher, &text, Some(0o600)).await?;
        }
        let known = self.hub();
        let hub = known.unwrap_or_else(|| {
            let hub = self.make_hub(&layout, launcher);
            self.hub.replace(Some(hub.clone()));
            hub
        });
        if hub.status() == HubStatus::Running {
            return Ok(());
        }
        let record = self.hub_record.borrow().clone();
        if let Some(record) = record
            && hub.attach(record).await?
        {
            return Ok(());
        }
        hub.start().await
    }
    fn make_hub(&self, layout: &AndroidLayout, launcher: String) -> Rc<HubSupervisor> {
        let (persisting, changing, forwarding) = (self.this.clone(), self.this.clone(), self.this.clone());
        let cli = posix::join(&[&layout.tools, "node_modules", "expo-device-hub", "dist", "server", "cli.mjs"]);
        HubSupervisor::new(HubDeps {
            node_path: windows_node_path(&layout.devices),
            cli: Rc::new(move || Some(cli.clone())),
            env: self.env(),
            hub_state_dir: layout.hub_state.clone(),
            log_path: posix::join(&[&layout.logs, "hub.log"]),
            marker: appdir_marker(layout),
            persist: Rc::new(move |record| {
                let host = persisting.upgrade();
                Box::pin(async move {
                    if let Some(host) = host {
                        host.hub_record.replace(record);
                        host.persist_state().await;
                    }
                    Ok(())
                })
            }),
            on_change: Rc::new(move || {
                if let Some(host) = changing.upgrade() {
                    host.emit_change();
                }
            }),
            logger: self.deps.logger.clone(),
            executor: Some(self.x.clone()),
            launcher: Some(launcher),
            endpoint: Some(Rc::new(move |port| {
                let host = forwarding.upgrade();
                Box::pin(async move {
                    let link = (host.ok_or_else(host_gone)?.link())()?;
                    let forward = link.forward_to_host(box_port(port)?, BoxForwardToHostOptions::default()).await?;
                    Ok(hub_endpoint(forward))
                })
            })),
        })
    }

    async fn ensure_agent_device(&self, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let known = self.agent();
        let agent = known.unwrap_or_else(|| {
            let agent = self.make_agent_device(&layout);
            self.agent.replace(Some(agent.clone()));
            agent
        });
        agent.ensure(Some(signal)).await
    }
    fn make_agent_device(&self, layout: &AndroidLayout) -> Rc<AgentDeviceDaemon> {
        let forwarding = self.this.clone();
        let entry = posix::join(&[&layout.tools, "node_modules", "agent-device", "bin", "agent-device.mjs"]);
        AgentDeviceDaemon::new(AgentDeviceDaemonDeps {
            exec: self.x.exec(),
            node_path: windows_node_path(&layout.devices),
            entry: Rc::new(move || Some(entry.clone())),
            env: self.env(),
            state_dir: layout.agent_device_state.clone(),
            config_path: box_agent_device_config_path(&self.deps.app_dir, &self.id),
            logger: self.deps.logger.clone(),
            executor: Some(self.x.clone()),
            endpoint: Some(Rc::new(move |port| {
                let host = forwarding.upgrade();
                Box::pin(async move {
                    let host = host.ok_or_else(host_gone)?;
                    let previous = host.agent_forward.borrow().clone();
                    if let Some(previous) = previous {
                        let _ = previous.close().await;
                    }
                    let forward = (host.link())()?.forward_to_host(box_port(port)?, BoxForwardToHostOptions::default()).await?;
                    let url = format!("http://127.0.0.1:{}", forward.host_port());
                    host.agent_forward.replace(Some(forward));
                    Ok(url)
                })
            })),
        })
    }

    /// Reattach to what the state file records: keep what a live lease holds, stop the rest.
    async fn reattach(&self) -> rt::Result<()> {
        let layout = self.layout()?;
        let state = parse_host_state(&self.x.read_text(&layout.state_file).await?.unwrap_or_default());
        self.state_extra.replace(state.extra.clone());
        let marker = appdir_marker(&layout);
        let mut ours: IndexSet<i64> = IndexSet::new();
        for emulator in &state.emulators {
            if verify_emulator(&*self.x, emulator.pid, &marker, emulator.start_ticks).await?.is_some() {
                ours.insert(emulator.pid);
            }
        }
        let launcher = posix::join(&[&layout.devices, HUB_LAUNCHER_FILE]);
        if let Some(hub) = &state.hub
            && process_matches(hub.pid, &marker, &[&launcher], Some(&*self.x)).await?
        {
            ours.insert(hub.pid);
        }
        let live: IndexSet<String> = (self.deps.active_leases)().into_iter().map(|lease| lease.id).collect();
        let plan = plan_reattach(&state, &ours, &live);
        // One to stop stays recorded until it is stopped: a link lost meanwhile leaves it to the next prepare.
        for emulator in plan.keep.iter().chain(&plan.reap) {
            self.emulators.borrow_mut().entry(emulator.serial.clone()).or_insert_with(|| emulator.clone());
        }
        for emulator in &plan.forget {
            self.emulators.borrow_mut().shift_remove(&emulator.serial);
        }
        if !plan.keep.is_empty() {
            self.deps.logger.info(&format!("[devices] {}: reattached to {} running emulator(s)", self.id, plan.keep.len()));
        }
        if self.hub().is_none_or(|hub| hub.status() != HubStatus::Running) {
            self.hub_record.replace(state.hub.filter(|_| plan.hub == ReattachHub::Reattach));
        }
        self.persist_state().await;
        for emulator in &plan.reap {
            self.deps.logger.info(&format!("[devices] {}: stopping {} ({}): no lease holds it", self.id, emulator.serial, emulator.profile));
            let _ = self.stop_record(emulator).await;
        }
        Ok(())
    }
}

// Devices
impl BoxWindowsAndroidHost {
    async fn boot_now(&self, request: DeviceBootRequest, signal: AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        let progress = |step: &str, label: String| {
            if let Some(on_progress) = &on_progress {
                on_progress(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        };
        let profile = &request.profile;
        if profile.platform != DevicePlatform::Android {
            return refuse(Code::InvalidArgument, format!("{} runs Android emulators: {} is not one.", self.deps.label, profile.label));
        }
        self.require_ready()?;
        if let Some(device_id) = &request.device_id {
            return self.attach_existing(device_id, &request);
        }
        self.require_room()?;
        progress("prepare-device", format!("Preparing {}", profile.label));
        let golden = match self.ensure_golden(profile.clone(), &signal, preparing_device(&on_progress)).await {
            Ok(golden) => golden,
            Err(_) if signal.aborted() => return released_early(),
            Err(error) if is_device_error(&error) => return Err(error),
            Err(error) => {
                self.warn(format!("preparing {} on {} failed: {}", profile.id, self.id, error.message()));
                return Err(not_prepared(profile));
            }
        };
        signal.throw_if_aborted()?;
        progress("start-device", format!("Starting {}", profile.label));
        let plan = self.gpu_plan().await?;
        let how = windows_lease_launch(golden.as_ref().map(Into::into), &plan, self.desktop_session());
        let mut started = self.launch(profile, &request.lease_id, how.clone(), &signal, &progress).await;
        if let Err(error) = &started
            && !signal.aborted()
            && (how.snapshot.is_some() || error.is::<NoDesktopSessionError>())
            && !is_device_error(error)
        {
            // The snapshot did not load (another emulator build, a broken restore): boot it cold. Nobody signed in at the desktop: in
            // a mode that does without it.
            self.warn(format!("{} on {} did not boot from {} ({}); booting it cold", profile.id, self.id, how.snapshot.as_deref().unwrap_or("a cold start"), error.message()));
            progress("start-device", format!("Starting {} (cold boot)", profile.label));
            let cold = if error.is::<NoDesktopSessionError>() {
                windows_lease_launch(golden.as_ref().map(Into::into), &plan, false)
            } else {
                WindowsLeaseLaunch { gpu: how.gpu, snapshot: None, cold_boot: true }
            };
            started = self.launch(profile, &request.lease_id, cold, &signal, &progress).await;
        }
        let record = match started {
            Ok(record) => record,
            Err(_) if signal.aborted() => return released_early(),
            Err(error) if is_device_error(&error) => return Err(error),
            Err(error) => {
                self.warn(format!("{} on {} did not boot: {}", profile.id, self.id, error.message()));
                return Err(not_started(profile));
            }
        };
        booted_device(&*self.x, &self.layout()?.avd, profile, record).await
    }

    /// One emulator launch (`how`: its `gpu`, `snapshot` and `cold_boot`) to `sys.boot_completed`; on failure nothing of it keeps running.
    async fn launch(
        &self,
        profile: &DeviceProfile,
        lease_id: &str,
        how: WindowsLeaseLaunch,
        signal: &AbortSignal,
        progress: &dyn Fn(&str, String),
    ) -> rt::Result<EmulatorRecord> {
        let layout = self.layout()?;
        let env = self.env();
        let marker = appdir_marker(&layout);
        let reserved = self.reserve_ports(true).await?;
        let ports = reserved.ports;
        let serial = serial_of(ports.console_port);
        let log_path = posix::join(&[&layout.logs, &format!("{serial}.log")]);
        let recorded: RefCell<Option<EmulatorRecord>> = RefCell::default();
        let launched: Cell<Option<i64>> = Cell::new(None);
        let started: rt::Result<EmulatorRecord> = async {
            self.x.remove(&log_path).await?;
            self.x.remove(&format!("{log_path}.err")).await?;
            let options = SpawnEmulatorOptions {
                sdk: layout.sdk.clone(),
                env: env.clone(),
                kvm: KvmMode::Direct,
                launch: EmulatorLaunch {
                    avd: avd_name(&profile.id),
                    console_port: ports.console_port,
                    grpc_port: ports.grpc_port,
                    gpu: Some(how.gpu),
                    snapshot: how.snapshot,
                    cold_boot: how.cold_boot,
                    ..Default::default()
                },
                log_path: log_path.clone(),
                executor: Some(self.x.clone()),
            };
            let pgid = spawn_emulator(options).await?.pgid;
            launched.set(Some(pgid));
            let pid = started_qemu(&*self.x, pgid, 500, &log_path, signal).await?;
            let start_ticks = self.x.proc_stat(pid).await?.and_then(|stat| stat.start_ticks);
            let record = EmulatorRecord {
                serial: serial.clone(),
                pid,
                pgid: Some(pgid),
                start_ticks,
                console_port: ports.console_port,
                grpc_port: ports.grpc_port,
                profile: profile.id.clone(),
                avd: avd_name(&profile.id),
                lease_id: Some(lease_id.to_owned()),
                golden: false,
                started_at: rt::date::now_iso(),
                log_path: log_path.clone(),
            };
            recorded.replace(Some(record.clone()));
            self.emulators.borrow_mut().insert(serial.clone(), record.clone());
            reserved.release();
            self.persist_state().await;
            self.emit_change();
            progress("wait-boot", format!("Waiting for {} to boot", profile.label));
            let (x, log) = (self.x.clone(), log_path.clone());
            wait_for_boot_completed(BootWaitDeps {
                exec: self.x.exec(),
                adb: adb_path(&layout.sdk),
                env: env.clone(),
                serial: serial.clone(),
                alive: still_ours(&self.x, pid, &marker, start_ticks),
                failed: Some(Rc::new(move || {
                    let (x, log) = (x.clone(), log.clone());
                    Box::pin(async move { Ok(emulator_log_failure(&read_emulator_log(&*x, &log).await?)) })
                })),
                signal: signal.clone(),
                timeout_ms: BOOT_MS,
            })
            .await?;
            let limits = ExecOptions { env: Some(env.clone()), timeout_ms: Some(30_000), ..Default::default() };
            self.exec(&adb_path(&layout.sdk), &["-s", &serial, "shell", LEASE_BOOT_SCRIPT], limits).await?;
            Ok(record)
        }
        .await;
        if started.is_err() {
            reserved.release();
            if let Some(record) = recorded.take() {
                let _ = self.stop_record(&record).await;
            } else if let Some(pgid) = launched.get() {
                let _ = signal_launcher(&*self.x, pgid, &marker, SIGKILL).await;
            }
            self.emit_change();
        }
        started
    }

    fn attach_existing(&self, device_id: &str, request: &DeviceBootRequest) -> rt::Result<DeviceBootResult> {
        let booted = attach_record(&mut self.emulators.borrow_mut(), device_id, request);
        let Some(booted) = booted else {
            let message = format!("{device_id} is not a free emulator on {}. Open a new device instead.", self.deps.label);
            return refuse(Code::DeviceNotFound, message);
        };
        self.persist_state().detach();
        self.emit_change();
        Ok(booted)
    }

    /// `record` may be the state file's copy of the one in `emulators`.
    async fn stop_record(&self, record: &EmulatorRecord) -> rt::Result<()> {
        let layout = self.layout()?;
        let serial = &record.serial;
        let how = stop_emulator(StopEmulatorDeps {
            exec: self.x.exec(),
            adb: adb_path(&layout.sdk),
            env: self.env(),
            serial: serial.clone(),
            pid: record.pid,
            pgid: record.pgid,
            marker: appdir_marker(&layout),
            start_ticks: record.start_ticks,
            grace_ms: None,
            executor: Some(self.x.clone()),
        })
        .await?;
        if how == EmulatorStop::Sigkill {
            self.warn(format!("{serial} on {} needed a forced stop", self.id));
        }
        if self.emulators.borrow().get(serial).is_some_and(|current| current.pid == record.pid) {
            self.emulators.borrow_mut().shift_remove(serial);
        }
        let watched = self.viewers.borrow_mut().shift_remove(serial);
        if watched.is_some() {
            self.tell_viewers();
        }
        self.persist_state().await;
        self.emit_change();
        Ok(())
    }
}

// Internals
impl BoxWindowsAndroidHost {
    fn rc(&self) -> Rc<Self> {
        // `new` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    /// The machine's link, for what takes it as a function.
    fn link(&self) -> BoxLinkFn {
        link_fn(&self.deps)
    }

    fn layout(&self) -> rt::Result<Rc<AndroidLayout>> {
        self.layout.borrow().clone().ok_or_else(|| not_ready(format!("{} is not prepared yet.", self.deps.label)))
    }

    /// The tools' environment; set together with the layout.
    fn env(&self) -> Env {
        self.env.borrow().clone().unwrap_or_default()
    }

    /// Options of a command with the tools' environment.
    fn limits(&self, signal: Option<&AbortSignal>, timeout_ms: i64) -> ExecOptions {
        ExecOptions { env: self.env.borrow().clone(), signal: signal.cloned(), timeout_ms: Some(timeout_ms), ..Default::default() }
    }

    async fn exec(&self, command: &str, args: &[&str], options: ExecOptions) -> rt::Result<ExecResult> {
        (self.x.exec())(command.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect(), options).await
    }

    fn warn(&self, what: String) {
        self.deps.logger.warn(&format!("[devices] {what}"));
    }

    fn work_on(&self, check: &str) {
        self.working.replace(Some(check.to_owned()));
    }

    fn machine_name(&self) -> String {
        let name = (self.deps.record)().and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
        name.unwrap_or_else(|| "Your Windows machine".to_owned())
    }

    fn profiles(&self) -> Vec<DeviceProfile> {
        android_profiles(&(self.deps.settings)()).cloned().collect()
    }

    fn instances_of(&self, profile_id: &str) -> usize {
        self.emulators.borrow().values().filter(|record| record.profile == profile_id).count()
    }

    fn leased_count(&self) -> i64 {
        self.emulators.borrow().values().filter(|record| record.lease_id.is_some() && !record.golden).count() as i64
    }

    fn capacity_total(&self) -> i64 {
        let probe = self.probe.borrow();
        let Some(probe) = probe.as_ref().filter(|probe| whpx_ready(probe)) else { return 0 };
        windows_android_capacity(&WindowsAndroidCapacityInput {
            cpus: probe.cpus,
            free_mem_bytes: self.mem_available.get().or(probe.free_mem_bytes),
            running: self.emulators.borrow().values().filter(|record| !record.golden).count() as i64,
            free_disk_bytes: probe.disk_free_bytes,
        })
    }

    fn require_link(&self) -> rt::Result<Rc<dyn BoxConnection>> {
        match (self.deps.connection)().filter(|link| link.connected()) {
            Some(link) => Ok(link),
            None => refuse(
                Code::Unavailable,
                format!("{} is unreachable right now; its devices keep running. Try again shortly.", self.deps.label),
            ),
        }
    }

    fn require_ready(&self) -> rt::Result<()> {
        self.require_link()?;
        if self.phase.get() != Phase::Ready || self.env.borrow().is_none() {
            let state = self.state();
            let why = state.detail.unwrap_or_else(|| state.status.as_str().to_owned());
            return refuse(Code::PlatformNotReady, format!("{} is not ready yet ({why}).", self.deps.label));
        }
        Ok(())
    }

    fn require_room(&self) -> rt::Result<()> {
        let (total, leased) = (self.capacity_total(), self.leased_count());
        if leased + self.reserved.borrow().len() as i64 >= total {
            let plural = if total == 1 { "" } else { "s" };
            let message = format!(
                "{} runs {leased} of at most {total} emulator{plural} now (its free memory decides). Release a device first.",
                self.deps.label
            );
            return refuse(Code::DeviceCapacity, message);
        }
        Ok(())
    }

    /// One allocation at a time; a lease's slot is re-checked against capacity in the same queue.
    fn reserve_ports(&self, for_lease: bool) -> Promise<rt::Result<ReservedPorts>> {
        let host = self.rc();
        self.queue.run(" ports", async move {
            if for_lease {
                host.require_room()?;
            }
            allocate_ports(&*host.x, &host.reserved, &host.emulators, &host.deps.label).await
        })
    }

    /// Writes the state as it is once the writes before it ended.
    fn persist_state(&self) -> Promise<()> {
        let layout = self.layout.borrow().clone();
        let Some(layout) = layout else { return self.state_writes.borrow().clone() };
        let (host, previous) = (self.rc(), self.state_writes.borrow().clone());
        let write = rt::spawn(async move {
            previous.await;
            rt::promise::after_microtasks(1).await;
            let text = serialize_host_state(&HostStateFile {
                hub: host.hub_record.borrow().clone(),
                emulators: host.emulators.borrow().values().cloned().collect(),
                extra: host.state_extra.borrow().clone(),
                ..empty_host_state()
            });
            if let Err(error) = host.x.write_text(&layout.state_file, &text, Some(0o600)).await {
                host.warn(format!("writing {}'s state file failed {}", host.id, error.message()));
            }
        });
        self.state_writes.replace(write.clone());
        write
    }

    fn checks(&self) -> Vec<DeviceReadinessCheck> {
        let probe = self.probe.borrow().clone();
        let fix = Some(fix_actions::SDK);
        let whpx = |ok: bool, detail: &str| readiness_check("whpx", "Windows Hypervisor Platform (WHPX)", ok, detail, None);
        let mut checks = vec![match &probe {
            None => whpx(false, "Not checked yet"),
            Some(probe) => match whpx_problem(probe, &self.machine_name()) {
                Some(problem) => DeviceReadinessCheck { state: DeviceReadinessState::Error, ..whpx(false, &with_fix(&problem)) },
                None => {
                    let said = probe.accel.as_ref().map(|accel| accel.message.as_str()).filter(|message| !message.is_empty());
                    whpx(true, said.unwrap_or("On, and the hypervisor is running"))
                }
            },
        }];
        for artifact in WINDOWS_ANDROID_ARTIFACTS {
            let ok = self.is_installed(artifact.id);
            let detail = if ok { artifact.version } else { "Not installed" };
            checks.push(readiness_check(&format!("win:{}", artifact.id), artifact.label, ok, detail, fix));
        }
        for name in [DeviceToolName::ExpoDeviceHub, DeviceToolName::AgentDevice] {
            let ok = tool_current(self.tool_versions.borrow().as_ref(), name);
            let detail = if ok { &DEVICE_TOOL_VERSIONS[&name] } else { "Not installed" };
            checks.push(readiness_check(&format!("tool:{name}"), name.as_str(), ok, detail, fix));
        }
        checks.push(readiness_check("gpu", "Graphics", true, &self.graphics(), None));
        checks.extend(helper_checks(self.local_cli.borrow().is_some(), self.hub().as_deref(), self.agent().as_deref()));
        mark_working(checks, self.working.borrow().as_deref())
    }

    /// What renders the emulators, or what will.
    fn graphics(&self) -> String {
        let gpu = self.host_gpu();
        let name = gpu.as_ref().map_or("The GPU", |gpu| &gpu.name);
        let golden = self.golden_gpu.borrow().clone().filter(|mode| !mode.is_empty());
        match (golden.as_deref().map(WindowsGpuMode::from_name), &gpu) {
            (Some(Some(WINDOWS_HOST_GPU_MODE)), _) => {
                let without = if self.desktop_session() { "" } else { "; it is not available now, so devices start cold without it" };
                format!("{name} through the desktop session (-gpu host){without}")
            }
            (Some(Some(WindowsGpuMode::AngleIndirect)), _) => format!("{name} through Direct3D (ANGLE)"),
            (Some(_), _) => "Software rendering (SwiftShader)".to_owned(),
            (None, Some(gpu)) => {
                let tried = if self.desktop_session() { "" } else { " (no desktop session: -gpu host is not tried)" };
                format!("{}; the mode is chosen when the first device is prepared{tried}", gpu.name)
            }
            (None, None) => "No GPU found: software rendering".to_owned(),
        }
    }

    fn start_timers(&self) {
        if !self.timers.borrow().is_empty() {
            return;
        }
        let (sampling, checking) = (self.this.clone(), self.this.clone());
        let sample = set_interval(SAMPLE_MS, move || {
            if let Some(host) = sampling.upgrade() {
                rt::spawn(async move { host.sample().await }).detach();
            }
        });
        let check = set_interval(AGENT_CHECK_MS, move || {
            if let Some(host) = checking.upgrade() {
                rt::spawn(async move { host.check_agent_device().await }).detach();
            }
        });
        self.timers.borrow_mut().extend([sample.unref(), check.unref()]);
    }

    fn stop_timers(&self) {
        for timer in self.timers.take() {
            timer.clear();
        }
    }

    async fn sample(&self) {
        if !self.connected() {
            return;
        }
        // A check that got no answer (the link dropped) says nothing about an emulator: the next sample asks again.
        if let Err(error) = self.drop_dead().await {
            self.warn(format!("checking the running emulators on {} failed {}", self.id, error.message()));
        }
        let before = self.capacity().total;
        if let Ok(Some(memory)) = self.x.mem_available().await {
            self.mem_available.set(Some(memory));
            self.sampled_at.replace(Some(rt::date::now_iso()));
        }
        if self.capacity().total != before {
            self.emit_change();
        }
    }

    /// An emulator that died by itself frees its slot, and its lease becomes lost: `list_devices` no longer has it.
    async fn drop_dead(&self) -> rt::Result<()> {
        // A golden boot watches its own process.
        let records: Vec<EmulatorRecord> = self.emulators.borrow().values().filter(|record| !record.golden).cloned().collect();
        for record in records {
            let layout = self.layout()?;
            let marker = appdir_marker(&layout);
            let runs = verify_emulator(&*self.x, record.pid, &marker, record.start_ticks).await?.is_some();
            if runs || self.emulators.borrow().get(&record.serial).is_none_or(|current| current.pid != record.pid) {
                continue;
            }
            self.warn(format!("{} ({}) on {} is no longer running (log: {})", record.serial, record.profile, self.id, record.log_path));
            self.stop_record(&record).await?;
        }
        Ok(())
    }

    async fn check_agent_device(&self) {
        let Some(agent) = self.agent().filter(|_| !self.disposed.get() && self.is_ready()) else { return };
        if agent.check().await {
            return;
        }
        let _ = agent.ensure(None).await;
        self.emit_change();
    }

    async fn close_agent_forward(&self) {
        let forward = self.agent_forward.borrow().clone();
        if let Some(forward) = forward {
            let _ = forward.close().await;
        }
        self.agent_forward.replace(None);
    }

    fn tell_viewers(&self) {
        let open = self.viewers.borrow().values().sum();
        if let Some(hub) = self.hub() {
            hub.set_viewers(open);
        }
    }

    fn set_phase(&self, phase: Phase, detail: Option<&str>) {
        if self.disposed.get() {
            return;
        }
        let changed = phase != self.phase.get() || detail != self.detail.borrow().as_deref();
        self.phase.set(phase);
        self.detail.replace(detail.map(str::to_owned));
        if changed {
            self.emit_change();
        }
    }

    fn set_detail(&self, detail: &str) {
        self.detail.replace(Some(detail.to_owned()));
        self.emit_change();
    }

    fn step(&self, step: &str, label: &str, state: DeviceHostProgressState, percent: i64, detail: Option<&str>) {
        let progress = DeviceHostProgress::new(step, label, state);
        self.emit_progress(&DeviceHostProgress { percent: Some(percent as f64), detail: detail.map(str::to_owned), ..progress });
    }

    /// Reports each output line of a running step.
    fn line_reporter(&self, step: &'static str, label: &'static str) -> Rc<dyn Fn(&str)> {
        let host = self.rc();
        Rc::new(move |line| {
            let running = DeviceHostProgress::new(step, label, DeviceHostProgressState::Running);
            host.emit_progress(&DeviceHostProgress { log_line: Some(line.to_owned()), ..running });
        })
    }

    fn emit_progress(&self, progress: &DeviceHostProgress) {
        let listeners = self.progress_listeners.borrow().clone();
        for listener in listeners {
            listener(progress.clone());
        }
    }
}

/// Its link, or that it never connected.
fn link_fn(deps: &BoxWindowsAndroidHostDeps) -> BoxLinkFn {
    let (connection, label) = (deps.connection.clone(), deps.label.clone());
    Rc::new(move || connection().ok_or_else(|| Error::new(format!("{label} has never connected"))))
}

/// A problem's message and its fix, in one line.
fn with_fix(problem: &MachineProblem) -> String {
    str16::trim(&format!("{} {}", problem.message, problem.fix.as_deref().unwrap_or_default())).to_owned()
}

fn gib(bytes: Option<i64>) -> String {
    bytes.map_or_else(|| "unknown".to_owned(), |bytes| format!("{} GB", num::to_fixed(bytes as f64 / 1024_f64.powi(3), 1)))
}

#[cfg(test)]
#[path = "win32_android_host_test.rs"]
mod win32_android_host_test;
