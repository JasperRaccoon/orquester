//! Port of apps/daemon/src/devices/hosts/box/android-host.ts: one Linux box device host running Android emulators,
//! a rented Blacksmith x64 Linux runner (`kind: "box"`, box purpose `device-host`, its `devices` setup step) or an owner's own
//! Linux machine with KVM marked for devices (`kind: "byo"`). The same Android modules as the local host (`devices/android/*`,
//! `toolchain/android_sdk.rs`) run in the box through its [`DeviceExecutor`] (`android_executor.rs`: `BoxConnection` exec, `setsid`
//! detached processes with log files, files, `/proc`).
//!
//! Preparing ([`BoxAndroidHost::prepare`]; idempotent, reuses what runs):
//! 1. probe (Node ≥ 22, KVM (the record's `kvm: false` or no usable `/dev/kvm` fails at once), ffmpeg, Java, sudo); reattach to what the
//!    box's state file (`android-host.json`) records;
//! 2. ffmpeg with libx264 (`sudo apt-get install` when missing and sudo works);
//! 3. the pinned tools in the box (from the shipped lockfile; skipped when the cache restored them);
//! 4. the SDK, system image and the profiles' AVDs (skipped when the cache restored them);
//! 5. the first profile's golden snapshot `orq-golden` (the cache's, or made here: cold boot, settle, guest settings, dp cutout, named
//!    save; GPU modes tried in order, the working one recorded. An own machine with a usable GPU and an X display it can open tries
//!    `-gpu host` first (launched with that `DISPLAY`), and a `host` boot that fails, renders in software or draws a blank screen while a
//!    software mode works is remembered in `android-host.json` for that GPU and emulator, so later goldens go straight to those);
//! 6. the hub (detached through `hub-launcher.mjs`, uploaded; `--require-token`, the token read from its 0600 state file in the box,
//!    never argv or logs) and the agent-device daemon, both forwarded to this machine; the local 0600 `--config`; agent-device on this
//!    machine.
//!
//! Leases: a read-only instance of the profile's AVD from `orq-golden` with that snapshot's GPU mode; `release` stops it
//! (`adb emu kill` → signals, only to the verified process).
//!
//! An owner's Apple Silicon Mac (`os: Darwin`, host `box:<boxId>:android` beside the Mac's iOS host): the same steps with the Mac's
//! parts (`android_darwin.rs`, `android_executor_darwin.rs`): its own device root, `ps`/`netstat`/`vm_stat` and Node-detached processes
//! instead of `/proc` and `setsid`, Hypervisor.framework instead of KVM, the macOS cmdline-tools and arm64-v8a images, the pinned ffmpeg
//! and JRE when the Mac has none (no sudo), `-gpu host` first on its Metal GPU, and a capacity that counts what the Mac's iOS simulators
//! hold.
use super::android_executor::{BoxLinkFn, box_executor};
use super::android_executor_darwin::box_darwin_executor;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, AndroidAbi, DEVICE_PLATFORM_LABELS, DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness,
    DeviceHostStatus, DeviceHostStreamInfo, DevicePlatform, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState, DeviceStreamInfo, DeviceStreamKind,
    DeviceSummary, DevicesSettings, MachineProblem, box_device_host_id, device_key, device_profile,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxWriteFileOptions};
use orq_boxes_github_1::boxes::github::device_cache::DEVICE_TOOL_VERSIONS;
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::agent_device_daemon::{AgentDeviceDaemon, AgentDeviceDaemonDeps};
use orq_devices_1::devices::android::avd_config::{avd_hardware, avd_name};
use orq_devices_1::devices::android::emulator::{
    BootWaitDeps, EmulatorLaunch, EmulatorStop, KvmMode, ProcessMarker, SpawnEmulatorOptions, StopEmulatorDeps, allocate_emulator_ports,
    emulator_log_failure, find_qemu_pid, serial_of, signal_launcher, spawn_emulator, stop_emulator, verify_emulator, wait_for_boot_completed,
};
use orq_devices_1::devices::android::env::{AndroidEnvOptions, AndroidLayout, adb_server_port, android_layout_at, appdir_marker, build_android_env};
use orq_devices_1::devices::android::exec::{ExecOptions, ExecResult, last_line};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::golden::{GoldenBootRecord, GoldenDeps, LEASE_BOOT_SCRIPT, ReservedPorts, create_golden_snapshot};
use orq_devices_1::devices::android::hub::{HUB_LAUNCHER, HubDeps, HubEndpoint, HubStatus, HubSupervisor};
use orq_devices_1::devices::android::procs::{delay, process_matches};
use orq_devices_1::devices::android::readiness::{
    AvdProbe, FfmpegProbe, KvmProbe, ReadinessProbe, SdkPackagesProbe, ToolProbe, evaluate_readiness, fix_actions,
};
use orq_devices_1::devices::android::state::{
    EmulatorRecord, HostStateFile, HubRecord, ReattachHub, empty_host_state, parse_host_state, plan_reattach, serialize_host_state,
};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric as Code, is_device_error};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost, DeviceHostCacheState, DeviceHostProgress,
    DeviceHostProgressState, DeviceHostState, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_1::devices::toolchain::download::DownloadOptions;
use orq_devices_1::devices::toolchain::npm_tools::{SCRCPY_SERVER, scrcpy_jar_path};
use orq_devices_2::devices::toolchain::android_sdk::{
    CreateAvdDeps, SDK_PACKAGES, SdkDeps, SdkHostPlatform, SdkPaths, SdkProgressFn, accept_licenses, adb_path, avd_dir, clear_golden, create_avd,
    install_cmdline_tools, install_sdk_packages, package_installed_on, package_revision, profile_hash, read_avd_marker,
};
use orq_devices_2::devices::toolchain::macos::{MacInstallDeps, install_mac_ffmpeg, install_mac_jre};
use orq_devices_2::devices::toolchain::{DeviceToolName, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{
    ANDROID_PROBE_SCRIPT, AndroidBoxProbe, BOX_EMULATOR_BYTES, BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT, BoxAndroidCapacityInput, BoxAvdState, BoxGolden,
    BoxGoldenMarker, BoxGoldenSource, FFMPEG_INSTALL_SCRIPT, FRAME_BYTES_SCRIPT, HOST_GPU_MODE, HostGpu, android_capacity_basis, android_probe_problems,
    box_android_capacity, box_android_root, box_avd_state, box_base_env, box_golden, box_gpu_modes, gpu_signature, host_render_problem,
    parse_android_probe, profile_abi, screen_of_config, usable_host_gpu,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{INSTALL_TOOLS_SCRIPT, installed_tool_version, output_tail, write_box_tool_locks};
use orq_devices_hosts_2::devices::direct::machine_gate::{DirectStreamGate, GatePlace};
use orq_devices_hosts_2::devices::hosts::r#box::agent_device_config::{box_agent_device_config_path, remove_agent_device_config};
use orq_devices_hosts_2::devices::hosts::r#box::android_darwin::{
    MAC_ANDROID_PROBE_SCRIPT, MAC_ANDROID_SYSTEM_IMAGE, MacAndroidCapacityInput, MacAndroidProbe, mac_android_blocker, mac_android_capacity,
    mac_android_capacity_basis, mac_android_checks, mac_android_root, mac_base_env, mac_basics_detail, mac_profile, mac_unchecked_checks,
    parse_mac_android_probe,
};
use orq_devices_hosts_2::devices::hosts::r#box::host::{DEADLINE_MARGIN_MS, provisioning_detail};
use orq_devices_hosts_2::devices::hosts::r#box::local_agent_device::{EnsureLocalAgentDeviceInput, ensure_local_agent_device, local_agent_device_entry};
use orq_devices_hosts_2::devices::hosts::r#box::problems::{UnreachableOs, unreachable_problem};
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::{MachineDeviceLoad, NO_LOAD};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::crypto::random_uuid;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Map, Value};
use rt::path::posix;
use rt::process::SIGKILL;
use rt::stream::Readable;
use rt::time::{Timer, now_ms, set_interval, set_timeout};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, num, str16};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::rc::{Rc, Weak};

// Command and polling deadlines.
const COMMAND_MS: i64 = 2 * 60_000;
const INSTALL_MS: i64 = 15 * 60_000;
/// The SDK and system image download and install.
const SDK_MS: i64 = 45 * 60_000;
/// A lease's boot to `sys.boot_completed`.
const BOOT_MS: i64 = 5 * 60_000;
/// A golden snapshot's cold boot (per GPU mode tried).
const GOLDEN_BOOT_MS: i64 = 4 * 60_000;
const SAMPLE_MS: i64 = 15_000;
const AGENT_CHECK_MS: i64 = 30_000;
/// A teardown's wait for boots in flight.
const TEARDOWN_WAIT_MS: i64 = 2 * 60_000;

rt::string_enum! {
    /// [`BoxAndroidHostDeps::os`].
    pub enum BoxAndroidOs {
        Linux = "linux",
        Darwin = "darwin",
    }
}

/// What [`BoxAndroidHost::new`] needs.
#[derive(Clone)]
pub struct BoxAndroidHostDeps {
    pub box_id: String,
    /// `Box` or `Byo`.
    pub kind: DeviceHostKind,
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
    /// Rented hosts: destroy the box.
    pub destroy_box: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>>,
    pub logger: Rc<dyn Logger>,
    /// The machine's OS: `Darwin` is an owner's Apple Silicon Mac (arm64-v8a, Hypervisor.framework); absent: Linux.
    pub os: Option<BoxAndroidOs>,
    /// Its host id (absent: `box:<boxId>`; a Mac's Android host is `box:<boxId>:android`).
    pub host_id: Option<String>,
    /// What the machine's other device host holds now (a Mac's iOS simulators); absent: nothing else runs there.
    pub sibling_load: Option<Rc<dyn Fn() -> MachineDeviceLoad>>,
    /// An own machine: the stream gate for the viewer's direct routes.
    pub direct_gate: Option<Rc<DirectStreamGate>>,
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

/// One at a time per key.
#[derive(Default)]
pub(super) struct KeyedQueue {
    tails: Rc<RefCell<IndexMap<String, Promise<()>>>>,
}
impl KeyedQueue {
    /// Starts `work` once everything before it under `key` ended, never on the caller's stack.
    pub(super) fn run<T: Clone + 'static>(&self, key: &str, work: impl Future<Output = rt::Result<T>> + 'static) -> Promise<rt::Result<T>> {
        let previous = self.tails.borrow().get(key).cloned();
        let next = rt::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            rt::promise::after_microtasks(1).await;
            work.await
        });
        let running = next.clone();
        let tail = rt::spawn(async move {
            let _ = running.await;
        });
        self.tails.borrow_mut().insert(key.to_owned(), tail.clone());
        let (tails, key) = (self.tails.clone(), key.to_owned());
        rt::spawn(async move {
            tail.clone().await;
            let mut tails = tails.borrow_mut();
            if tails.get(&key).is_some_and(|last| last.ptr_eq(&tail)) {
                tails.shift_remove(&key);
            }
        })
        .detach();
        next
    }
}

/// What prepare found restored (the device-host workflow restores the device caches before `orq-agent` starts).
#[derive(Clone, Copy)]
struct CacheFinding {
    tools: bool,
    sdk: bool,
    golden: bool,
}

/// What the probe found: a Mac's holds more. Derefs to what both have.
#[derive(Clone)]
enum HostProbe {
    Linux(AndroidBoxProbe),
    Mac(MacAndroidProbe),
}
impl Deref for HostProbe {
    type Target = AndroidBoxProbe;
    fn deref(&self) -> &AndroidBoxProbe {
        match self {
            Self::Linux(probe) => probe,
            Self::Mac(probe) => probe,
        }
    }
}
impl DerefMut for HostProbe {
    fn deref_mut(&mut self) -> &mut AndroidBoxProbe {
        match self {
            Self::Linux(probe) => probe,
            Self::Mac(probe) => probe,
        }
    }
}

/// A box's Android emulators. Its [`DeviceHost`] methods take `&self`; what outlives a call upgrades `this`.
pub struct BoxAndroidHost {
    this: Weak<Self>,
    id: String,
    deps: BoxAndroidHostDeps,
    /// `change`.
    events: Emitter<()>,
    /// Where the Android tooling runs: the machine.
    x: Rc<dyn DeviceExecutor>,
    phase: Cell<Phase>,
    detail: RefCell<Option<String>>,
    /// The readiness check being worked on while preparing.
    working: RefCell<Option<String>>,
    probe: RefCell<Option<HostProbe>>,
    readiness_probe: RefCell<Option<ReadinessProbe>>,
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
    cache: Cell<Option<CacheFinding>>,
    tearing_down: Cell<bool>,
    disposed: Cell<bool>,
}
impl BoxAndroidHost {
    /// Nothing runs in the box before [`Self::prepare`].
    pub fn new(deps: BoxAndroidHostDeps) -> Rc<Self> {
        let id = deps.host_id.clone().unwrap_or_else(|| box_device_host_id(&deps.box_id));
        Rc::new_cyclic(|this: &Weak<Self>| {
            let connection = deps.connection.clone();
            let label = deps.label.clone();
            let link: BoxLinkFn = Rc::new(move || connection().ok_or_else(|| rt::Error::new(format!("{label} has never connected"))));
            let x = if deps.os == Some(BoxAndroidOs::Darwin) { box_darwin_executor(link) } else { box_executor(link) };
            if let Some(gate) = &deps.direct_gate {
                let this = this.clone();
                gate.on_change(move || {
                    if let Some(host) = this.upgrade() {
                        host.emit_change();
                    }
                });
            }
            Self {
                this: this.clone(),
                id,
                events: Emitter::default(),
                x,
                phase: Cell::new(Phase::Pending),
                detail: RefCell::default(),
                working: RefCell::default(),
                probe: RefCell::default(),
                readiness_probe: RefCell::default(),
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
                cache: Cell::new(None),
                tearing_down: Cell::new(false),
                disposed: Cell::new(false),
                deps,
            }
        })
    }

    /// An owner's Apple Silicon Mac (not Linux).
    fn mac(&self) -> bool {
        self.deps.os == Some(BoxAndroidOs::Darwin)
    }

    pub fn box_id(&self) -> &str {
        &self.deps.box_id
    }

    /// What this host's emulators hold of the machine now (its active leases, booting ones too): the Mac's iOS host counts it.
    pub fn device_load(&self) -> MachineDeviceLoad {
        let devices = ((self.deps.active_leases)().len() as i64).max(self.leased_count());
        MachineDeviceLoad { devices, bytes: devices as f64 * BOX_EMULATOR_BYTES }
    }

    /// The machine's other device host changed what it holds: capacity may have changed.
    pub fn sibling_changed(&self) {
        self.emit_change();
    }

    /// Whether its box's time limit is near: no new lease is placed on it.
    pub fn draining(&self) -> bool {
        let deadline = (self.deps.record)().and_then(|record| record.deadline_at.clone().flatten()).filter(|deadline| !deadline.is_empty());
        deadline.and_then(|deadline| rt::date::parse_ms(&deadline)).is_some_and(|at| at - now_ms() < DEADLINE_MARGIN_MS)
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
        if let Some(gate) = &self.deps.direct_gate {
            gate.stop().await;
        }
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
            let _ = self.exec(&adb_path(&layout.sdk), &["kill-server"], self.limits(None, 10_000)).await;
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
impl DeviceHost for BoxAndroidHost {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        self.deps.kind
    }
    fn label(&self) -> &str {
        &self.deps.label
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Android]
    }
    fn state(&self) -> DeviceHostState {
        let state = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        if !(self.deps.settings)().android.enabled {
            return state(DeviceHostStatus::Disabled, format!("{} is off in Settings → Devices.", DEVICE_PLATFORM_LABELS.android));
        }
        let Some(record) = (self.deps.record)().filter(|record| !matches!(record.state.as_str(), "destroyed" | "destroying" | "destroy-failed")) else {
            return state(DeviceHostStatus::Stopping, "The host is being torn down.".to_owned());
        };
        if record.state == "pairing" {
            return state(DeviceHostStatus::NeedsSetup, "Pair this machine first (Settings → Ephemeral AI VMs).".to_owned());
        }
        let phase = self.phase.get();
        if record.state == "provisioning" && phase != Phase::Preparing {
            return state(DeviceHostStatus::Starting, provisioning_detail(&record));
        }
        if !self.connected() {
            let offline = if self.is_byo() { "Your machine is offline (its orq-agent is not connected)." } else { "Reconnecting to the host…" };
            return state(DeviceHostStatus::Unreachable, offline.to_owned());
        }
        let detail = self.detail.borrow().clone();
        match phase {
            Phase::Pending => state(DeviceHostStatus::Starting, "Connecting to the host…".to_owned()),
            Phase::Preparing => state(DeviceHostStatus::Starting, detail.unwrap_or_else(|| "Preparing the host…".to_owned())),
            Phase::Ready => state(DeviceHostStatus::Ready, ready_detail(self.capacity().total)),
            Phase::NeedsSetup => DeviceHostState { status: DeviceHostStatus::NeedsSetup, detail },
            Phase::Stopped => state(DeviceHostStatus::NeedsSetup, "Idle: its device helpers start again when a device is opened.".to_owned()),
            Phase::Failed => DeviceHostState { status: DeviceHostStatus::Failed, detail },
        }
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks();
        let ready = checks.iter().all(|check| check.state == DeviceReadinessState::Ok);
        DeviceHostReadiness { ready, checks, checked_at: self.checked_at.borrow().clone() }
    }
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        if self.connected()
            && self.phase.get() != Phase::Preparing
            && self.layout.borrow().is_some()
            && let Err(error) = self.probe_again(signal).await
        {
            self.warn(format!("probing {} failed {}", self.id, error.message()));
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
        let basis = match &probe {
            HostProbe::Mac(probe) => mac_android_capacity_basis(probe, self.mem_available.get(), &probed_at),
            HostProbe::Linux(probe) => android_capacity_basis(probe, self.mem_available.get(), &probed_at),
        };
        DeviceCapacity { used, total: self.capacity_total(), basis: Some(basis) }
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        let record = (self.deps.record)()?;
        Some(DeviceHostBoxInfo {
            box_id: record.id.clone(),
            provider: record.provider.clone(),
            hourly_usd: if record.provider == "byo" { Some(0.0) } else { record.hourly_usd.flatten() },
            started_at: record.ready_at.clone().flatten().unwrap_or_else(|| record.created_at.clone()),
            deadline_at: record.deadline_at.clone().flatten(),
        })
    }
    /// Near its time limit a rented host drains: no new lease is placed on it.
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        self.draining().then_some(DeviceHostPoolInfo { draining: true, warm: false, idle_since: None, drain_reason: None })
    }
    /// Whether the device caches the box workflow restored covered this host (tools, SDK and system image, the first profile's AVD and
    /// golden snapshot): `Miss` when any had to be built here. Own machines have no cache.
    fn cache_state(&self) -> Option<DeviceHostCacheState> {
        Some(match self.cache.get() {
            Some(cache) if self.deps.kind != DeviceHostKind::Byo => {
                if cache.tools && cache.sdk && cache.golden {
                    DeviceHostCacheState::Hit
                } else {
                    DeviceHostCacheState::Miss
                }
            }
            _ => DeviceHostCacheState::Unknown,
        })
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else {
            let hint = if self.is_byo() { ": start orq-agent on it" } else { "" };
            return refuse(Code::PlatformNotReady, format!("{} is not connected{hint}.", self.deps.label));
        };
        self.prepare(link, signal, Some(on_progress)).await
    }
    fn hub_origin(&self) -> Option<String> {
        self.hub()?.origin()
    }
    fn hub_token(&self) -> Option<String> {
        self.hub()?.token()
    }
    fn direct_stream(&self) -> Option<DeviceDirectStream> {
        self.hub().filter(|hub| hub.status() == HubStatus::Running)?;
        self.deps.direct_gate.as_ref()?.stream()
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
        BoxAndroidHost::agent_device_command(self).ok()
    }
    fn agent_device_command_error(&self) -> Option<rt::Error> {
        BoxAndroidHost::agent_device_command(self).err()
    }
    /// An own machine's environment problems, each with its fix: what its probe found, and being asleep or offline.
    fn problems(&self) -> Vec<MachineProblem> {
        if !self.is_byo() {
            return Vec::new();
        }
        let machine = self.machine_name();
        if !self.connected() && (self.deps.record)().is_some_and(|record| record.state == "ready") {
            return vec![unreachable_problem(&machine, if self.mac() { UnreachableOs::Macos } else { UnreachableOs::Linux })];
        }
        let gate = self.deps.direct_gate.as_ref().map(|gate| gate.problems()).unwrap_or_default();
        // A Mac's environment problems (Xcode, developer mode) are its iOS host's; what stops Android there is a readiness check.
        if self.mac() {
            return gate;
        }
        let mut problems = self.probe.borrow().as_ref().map(|probe| android_probe_problems(probe, &machine)).unwrap_or_default();
        problems.extend(gate);
        problems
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
    /// Every lease's emulator is a read-only instance made for it: it always goes. Unreachable: the next prepare reaps it (no live lease
    /// holds it then).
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
        let Some(destroy_box) = &self.deps.destroy_box else {
            return refuse(Code::InvalidArgument, format!("{} is your own machine: it is never destroyed.", self.deps.label));
        };
        destroy_box().await
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// Stop watching: the hub, agent-device and emulators keep running there (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()> {
        self.disposed.set(true);
        self.stop_preparing().await;
        self.stop_timers();
        if let Some(gate) = &self.deps.direct_gate {
            gate.dispose().await;
        }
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

// Preparing
impl BoxAndroidHost {
    async fn run_prepare(&self, signal: &AbortSignal) -> rt::Result<()> {
        self.set_phase(Phase::Preparing, Some("Checking the host…"));
        let Err(error) = self.prepare_steps(signal).await else { return Ok(()) };
        let failed_check = self.working.take();
        self.checked_at.replace(Some(rt::date::now_iso()));
        if let Some(reason) = signal.reason() {
            self.set_phase(Phase::NeedsSetup, Some("Preparing the host was cancelled."));
            return Err(if is_device_error(&reason) { reason } else { error });
        }
        let known = is_device_error(&error);
        let message = if known { error.message().to_owned() } else { format!("Preparing {} failed: {}", self.deps.label, error.message()) };
        if let Some(check) = &failed_check {
            self.emit_progress(&failed_step(check, &message));
        }
        self.warn(format!("preparing {} failed: {message}", self.id));
        // A fix action can retry an install or a helper; no KVM or Node needs the owner.
        self.set_phase(if failed_check.is_some() { Phase::NeedsSetup } else { Phase::Failed }, Some(&message));
        Err(if known { error } else { not_ready(message) })
    }

    async fn prepare_steps(&self, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running, Skipped};
        let basics = if self.mac() { "hvf" } else { "kvm" };
        self.step(basics, "Checking the host", Running, 2, None);
        let mut probe = self.probe_box(Some(signal)).await?;
        let node_path = self.require_basics(&probe)?;
        let layout = self.layout()?;
        let detail = match &probe {
            HostProbe::Mac(probe) => mac_basics_detail(probe),
            HostProbe::Linux(probe) => format!(
                "Node {}, KVM {}, {} CPUs",
                probe.node_version.as_deref().unwrap_or("null"),
                if probe.kvm == KvmProbe::Sg { "through the kvm group" } else { "available" },
                probe.cpus
            ),
        };
        self.step(basics, "Checking the host", Done, 5, Some(&detail));
        self.x.mkdir(&layout.devices, Some(0o700)).await?;
        for dir in [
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
        ] {
            self.x.mkdir(dir, None).await?;
        }
        self.x.mkdir(&layout.runtime, Some(0o700)).await?;
        self.reattach().await?;
        let mut finding = CacheFinding { tools: true, sdk: true, golden: true };

        if probe.ffmpeg != FfmpegProbe::Libx264 {
            if self.mac() {
                self.install_mac_ffmpeg(&mut probe, signal).await?;
            } else {
                self.install_ffmpeg(&mut probe, signal).await?;
            }
        }

        if self.tools_current() {
            self.step("tools", "Device tools", Skipped, 20, Some("Already installed"));
        } else {
            finding.tools = false;
            self.install_tools(signal).await?;
        }
        // The hub's scrcpy-server jar, pinned (a restored cache may lack it; the hub would fetch it on first stream).
        let jar = scrcpy_jar_path(&layout.tools);
        if !self.x.exists(&jar).await?
            && let Err(error) = (self.x.download())(SCRCPY_SERVER.download, jar, DownloadOptions { signal: signal.clone(), on_progress: None }).await
        {
            self.warn(format!("seeding scrcpy-server on {} failed (the hub fetches it on first stream) {}", self.id, error.message()));
        }

        finding.sdk = self.ensure_sdk(&mut probe, signal).await?;
        self.ensure_avds(&mut probe, signal).await?;

        if let Some(first) = self.profiles().into_iter().next() {
            self.work_on("golden");
            let label = format!("Preparing {} for first use", first.label);
            self.step("golden", &label, Running, 60, None);
            let state = box_avd_state(&*self.x, &layout.avd, &first).await?;
            let revision = self.emulator_revision().await?;
            let before = box_golden(&*self.x, &layout.avd, &first, state, revision.as_deref()).await?;
            finding.golden = before.is_some_and(|golden| golden.source == BoxGoldenSource::Cache);
            let host = self.rc();
            let report: ProgressFn = Rc::new(move |progress| {
                host.emit_progress(&DeviceHostProgress { step: "golden".to_owned(), percent: Some(60.0), ..progress });
            });
            let golden = self.ensure_golden(first, signal, report).await?;
            self.step("golden", &label, Done, 80, Some(&golden_detail(golden.as_ref())));
        }
        self.cache.set(Some(finding));

        self.work_on("hub");
        self.step("hub", "Starting the device hub", Running, 82, None);
        self.set_detail("Starting the device hub…");
        self.exec(&adb_path(&layout.sdk), &["start-server"], self.limits(None, 30_000)).await?;
        self.ensure_hub(&node_path).await?;
        // The viewer's direct routes (best effort: without them it streams through the daemon).
        if let Some(gate) = &self.deps.direct_gate {
            let place = GatePlace {
                node_path: node_path.clone(),
                root: layout.devices.clone(),
                hub_state_dir: layout.hub_state.clone(),
                env: box_base_env(&probe),
            };
            gate.ensure(place).detach();
        }
        self.step("hub", "Starting the device hub", Done, 88, None);

        self.work_on("agent-device");
        self.step("agent-device", "Starting agent-device", Running, 90, None);
        self.set_detail("Starting agent-device…");
        self.ensure_agent_device(&node_path, signal).await?;
        self.step("agent-device", "Starting agent-device", Done, 94, None);

        self.work_on("tool:agent-device-local");
        self.step("tool:agent-device-local", "agent-device on this machine", Running, 95, None);
        let input = EnsureLocalAgentDeviceInput { app_dir: self.deps.app_dir.clone(), toolchain: self.deps.toolchain.clone(), signal: signal.clone() };
        let cli = ensure_local_agent_device(input).await;
        let cli = cli.map_err(|error| not_ready(format!("Installing agent-device on this machine failed: {}", error.message())))?;
        self.local_cli.replace(Some(cli));
        self.step("tool:agent-device-local", "agent-device on this machine", Done, 98, None);

        self.working.replace(None);
        self.refresh_status().await?;
        self.sample().await;
        signal.throw_if_aborted()?;
        self.start_timers();
        self.checked_at.replace(Some(rt::date::now_iso()));
        self.set_phase(Phase::Ready, None);
        self.step("ready", "Ready", Done, 100, None);
        Ok(())
    }

    /// The machine's Node, once it can run emulators.
    fn require_basics(&self, probe: &HostProbe) -> rt::Result<String> {
        let label = &self.deps.label;
        if let HostProbe::Mac(probe) = probe {
            if let Some(blocker) = mac_android_blocker(probe, label) {
                return Err(not_ready(blocker));
            }
            return Ok(probe.node_path.clone().unwrap_or_default());
        }
        if probe.os != "Linux" {
            return refuse(Code::PlatformNotReady, format!("{label} is not a Linux machine: Android emulators need Linux with KVM."));
        }
        let no_kvm = (self.deps.record)().is_some_and(|record| record.kvm == Some(false));
        if no_kvm || matches!(probe.kvm, KvmProbe::Missing | KvmProbe::Denied { .. }) {
            let reason = match &probe.kvm {
                KvmProbe::Denied { detail } => detail.as_str(),
                _ => "it has no usable /dev/kvm (hardware virtualization)",
            };
            return refuse(Code::PlatformNotReady, format!("{label} cannot run Android emulators: {reason}"));
        }
        let Some(node_path) = probe.node_path.clone().filter(|_| probe.node_major.is_some_and(|major| major >= 22)) else {
            let has = probe.node_version.as_ref().filter(|version| !version.is_empty()).map(|version| format!(" (it has {version})"));
            let message = format!("{label} needs Node.js 22 or newer{}: install it there, then try again.", has.unwrap_or_default());
            return refuse(Code::PlatformNotReady, message);
        };
        Ok(node_path)
    }

    /// What a readiness refresh does while the machine is reachable.
    async fn probe_again(&self, signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.probe_box(signal).await?;
        self.refresh_status().await?;
        if let Some(agent) = self.agent()
            && !agent.check().await
        {
            let _ = agent.ensure(signal).await;
        }
        Ok(())
    }

    async fn probe_box(&self, signal: Option<&AbortSignal>) -> rt::Result<HostProbe> {
        let home = self.link()?.sys().home.clone();
        let (root, script) = if self.mac() {
            (mac_android_root(&home), MAC_ANDROID_PROBE_SCRIPT.as_str())
        } else {
            let provider = (self.deps.record)().map_or_else(|| "byo".to_owned(), |record| record.provider.clone());
            (box_android_root(&provider, &home), ANDROID_PROBE_SCRIPT)
        };
        let limits = ExecOptions { signal: signal.cloned(), timeout_ms: Some(COMMAND_MS), ..Default::default() };
        let result = self.exec("/bin/sh", &["-c", script, "probe", &root], limits).await?;
        if result.exit_code != 0 {
            return Err(Error::new(format!("the probe did not run: {}", or_exit(output_tail(&result.stderr, None), result.exit_code))));
        }
        let probe = if self.mac() {
            HostProbe::Mac(parse_mac_android_probe(&result.stdout))
        } else {
            HostProbe::Linux(parse_android_probe(&result.stdout))
        };
        let before = self.probe.borrow().is_some().then(|| self.problems());
        self.probe.replace(Some(probe.clone()));
        self.sampled_at.replace(Some(rt::date::now_iso()));
        if probe.mem_available_bytes.is_some() {
            self.mem_available.set(probe.mem_available_bytes);
        }
        if before.is_some_and(|before| before != self.problems()) {
            self.emit_change();
        }
        let has_node = probe.node_path.as_ref().is_some_and(|path| !path.is_empty());
        if self.layout.borrow().is_none() && has_node {
            self.layout.replace(Some(Rc::new(android_layout_at(&root))));
        }
        if self.layout.borrow().is_some() && has_node {
            self.build_env(&probe)?;
            self.read_tool_versions().await?;
        }
        Ok(probe)
    }

    /// The tools' environment from the probe (the Mac's after installing its JRE again).
    fn build_env(&self, probe: &HostProbe) -> rt::Result<()> {
        let layout = self.layout()?;
        let base = if self.mac() { mac_base_env(probe) } else { box_base_env(probe) };
        let options = AndroidEnvOptions {
            user: probe.user.clone(),
            node_path: probe.node_path.clone().unwrap_or_default(),
            adb_port: adb_server_port(&layout.devices),
        };
        self.env.replace(Some(build_android_env(&layout, &base, &options)));
        Ok(())
    }

    /// What an install changed of the probe. TS shares one probe object: the host's copy changes with the caller's.
    fn update_probe(&self, probe: &mut HostProbe, change: impl Fn(&mut HostProbe)) {
        change(probe);
        if let Some(current) = &mut *self.probe.borrow_mut() {
            change(current);
        }
    }

    /// What the Mac installers need.
    fn mac_install(&self, layout: &AndroidLayout, signal: &AbortSignal) -> MacInstallDeps {
        MacInstallDeps {
            executor: self.x.clone(),
            root: layout.devices.clone(),
            downloads: layout.downloads.clone(),
            env: self.env(),
            signal: signal.clone(),
        }
    }

    /// A Mac without ffmpeg with libx264 on its PATH: the pinned build, in the device root's `ffmpeg/bin` (first on the tools' PATH).
    async fn install_mac_ffmpeg(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        self.work_on("ffmpeg");
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Running, 8, None);
        self.set_detail("Installing ffmpeg…");
        if let Err(error) = install_mac_ffmpeg(&self.mac_install(&layout, signal)).await {
            if signal.aborted() {
                return Err(error);
            }
            return refuse(Code::PlatformNotReady, format!("Installing ffmpeg on {} failed: {}", self.deps.label, error.message()));
        }
        let binary = posix::join(&[&layout.devices, "ffmpeg", "bin", "ffmpeg"]);
        self.update_probe(probe, |probe| {
            probe.ffmpeg = FfmpegProbe::Libx264;
            if let HostProbe::Mac(probe) = probe {
                probe.ffmpeg_path = Some(binary.clone());
            }
        });
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Done, 12, None);
        Ok(())
    }

    /// Java for the SDK tools: there already, or (a Mac) the pinned JRE installed into the device root now; a Linux machine without it
    /// needs the owner (`missing` names the step that needs it).
    async fn ensure_java(&self, probe: &mut HostProbe, signal: &AbortSignal, missing: String) -> rt::Result<()> {
        if probe.java {
            return Ok(());
        }
        if !self.mac() {
            return refuse(Code::PlatformNotReady, missing);
        }
        let layout = self.layout()?;
        let previous = self.working.borrow().clone();
        self.work_on("java");
        self.step("java", "Installing Java", DeviceHostProgressState::Running, 18, None);
        self.set_detail("Installing Java for the Android SDK tools…");
        let home = match install_mac_jre(&self.mac_install(&layout, signal)).await {
            Ok(home) => home,
            Err(error) if signal.aborted() => return Err(error),
            Err(error) => return refuse(Code::PlatformNotReady, format!("Installing Java on {} failed: {}", self.deps.label, error.message())),
        };
        self.update_probe(probe, |probe| {
            probe.java = true;
            probe.java_home = Some(home.clone());
        });
        self.build_env(probe)?;
        self.step("java", "Installing Java", DeviceHostProgressState::Done, 20, None);
        self.working.replace(previous);
        Ok(())
    }

    /// The system image this host's AVDs use (arm64-v8a on a Mac).
    fn system_image(&self) -> &'static str {
        if self.mac() { MAC_ANDROID_SYSTEM_IMAGE.as_str() } else { ANDROID_SYSTEM_IMAGE }
    }

    /// A profile as this host runs it (a Mac: its arm64-v8a image).
    fn host_profile(&self, profile: &DeviceProfile) -> DeviceProfile {
        if self.mac() { mac_profile(profile) } else { profile.clone() }
    }

    async fn install_ffmpeg(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        // Missing ffmpeg is fixable (by the owner without sudo): the host needs setup, it has not failed.
        self.work_on("ffmpeg");
        let label = &self.deps.label;
        if !probe.sudo {
            let message =
                format!("{label} needs ffmpeg with libx264 to stream emulators: install it there (sudo apt install ffmpeg), then try again.");
            return refuse(Code::PlatformNotReady, message);
        }
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Running, 8, None);
        self.set_detail("Installing ffmpeg…");
        let options = ExecOptions {
            signal: Some(signal.clone()),
            timeout_ms: Some(INSTALL_MS),
            on_line: Some(self.line_reporter("ffmpeg", "Installing ffmpeg")),
            ..Default::default()
        };
        let result = self.exec("/bin/sh", &["-c", FFMPEG_INSTALL_SCRIPT], options).await?;
        if result.exit_code != 0 {
            return refuse(Code::PlatformNotReady, format!("Installing ffmpeg on {label} failed: {}", failure_of(&result)));
        }
        self.update_probe(probe, |probe| probe.ffmpeg = FfmpegProbe::Libx264);
        self.step("ffmpeg", "Installing ffmpeg", DeviceHostProgressState::Done, 12, None);
        Ok(())
    }

    async fn install_tools(&self, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let label = "Installing the device tools";
        self.work_on("tools");
        self.step("tools", label, DeviceHostProgressState::Running, 12, None);
        self.set_detail("Installing the device tools…");
        write_box_tool_locks(&*self.link()?, &layout.tools).await?;
        let mut options = self.limits(Some(signal), INSTALL_MS);
        options.env.get_or_insert_default().insert("TOOLS".to_owned(), layout.tools.clone());
        options.on_line = Some(self.line_reporter("tools", label));
        let result = self.exec("/bin/sh", &["-c", &INSTALL_TOOLS_SCRIPT], options).await?;
        self.read_tool_versions().await?;
        if result.exit_code != 0 || !self.tools_current() {
            return refuse(Code::PlatformNotReady, format!("{label} on {} failed: {}", self.deps.label, failure_of(&result)));
        }
        self.step("tools", label, DeviceHostProgressState::Done, 20, None);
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

    /// The SDK packages and system image; resolves whether everything was there already (the cache).
    async fn ensure_sdk(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<bool> {
        let layout = self.layout()?;
        let image = self.system_image();
        let host = &self.deps.label;
        let mut missing = Vec::new();
        for id in std::iter::once("cmdline-tools").chain(SDK_PACKAGES).chain([image]) {
            if !package_installed_on(&*self.x, &layout.sdk, id).await? {
                missing.push(id);
            }
        }
        if missing.is_empty() {
            self.step("android-sdk", "Android SDK", DeviceHostProgressState::Skipped, 50, Some("Already installed"));
            return Ok(true);
        }
        let java = format!(
            "{host} needs Java 17 or newer for the Android SDK tools: install it there (sudo apt install openjdk-17-jre-headless), then try again."
        );
        self.ensure_java(probe, signal, java).await?;
        if missing.contains(&"cmdline-tools") && !probe.unzip {
            let how = if self.mac() { "" } else { " (sudo apt install unzip)" };
            return refuse(Code::PlatformNotReady, format!("{host} needs unzip for the Android SDK: install it there{how}, then try again."));
        }
        self.work_on("android-sdk");
        let label = "Installing the Android SDK and system image";
        self.set_detail(&format!("{label}…"));
        let reporting = self.rc();
        let report: SdkProgressFn = Rc::new(move |percent, line| {
            let running = DeviceHostProgress::new("android-sdk", label, DeviceHostProgressState::Running);
            reporting.emit_progress(&DeviceHostProgress {
                log_line: Some(line.to_owned()),
                detail: percent.map(|percent| format!("{percent} %")),
                percent: Some(20.0 + num::round(percent.unwrap_or(0) as f64 / 100.0 * 30.0)),
                ..running
            });
        });
        self.step("android-sdk", label, DeviceHostProgressState::Running, 20, None);
        let deps = SdkDeps {
            exec: self.x.exec(),
            download: self.x.download(),
            env: self.env(),
            downloads: layout.downloads.clone(),
            executor: Some(self.x.clone()),
            platform: self.mac().then_some(SdkHostPlatform::DarwinArm64),
        };
        let signal = AbortSignal::any(&[signal.clone(), AbortSignal::timeout(SDK_MS)]);
        let paths = sdk_paths(&layout);
        install_cmdline_tools(&paths, &deps, &signal, report.clone()).await?;
        accept_licenses(&paths, &deps, &signal).await?;
        let ids: Vec<&str> = SDK_PACKAGES.into_iter().chain([image]).collect();
        install_sdk_packages(&paths, &ids, &deps, &signal, report).await?;
        self.step("android-sdk", label, DeviceHostProgressState::Done, 50, None);
        Ok(false)
    }

    /// An AVD for every configured profile (the cache's are kept; outdated ones of ours are made again while none of their instances
    /// runs).
    async fn ensure_avds(&self, probe: &mut HostProbe, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        for profile in self.profiles() {
            match box_avd_state(&*self.x, &layout.avd, &profile).await? {
                BoxAvdState::Cache | BoxAvdState::Built => continue,
                BoxAvdState::Outdated if self.instances_of(&profile.id) > 0 => continue,
                _ => {}
            }
            let java = format!("{} needs Java 17 or newer to create emulators: install it there, then try again.", self.deps.label);
            self.ensure_java(probe, signal, java).await?;
            self.work_on("avds");
            let label = format!("Creating the {} emulator", profile.label);
            self.step("avds", &label, DeviceHostProgressState::Running, 52, None);
            let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
            self.queue.run(&id, async move { host.create_avd(&profile, &signal).await }).await?;
            self.step("avds", &label, DeviceHostProgressState::Done, 58, None);
        }
        Ok(())
    }

    async fn create_avd(&self, profile: &DeviceProfile, signal: &AbortSignal) -> rt::Result<()> {
        let deps = CreateAvdDeps { exec: self.x.exec(), env: self.env(), executor: Some(self.x.clone()) };
        create_avd(&sdk_paths(&*self.layout()?), profile, &deps, signal).await
    }

    async fn emulator_revision(&self) -> rt::Result<Option<String>> {
        package_revision(&self.layout()?.sdk, "emulator", Some(&*self.x)).await
    }

    /// The profile's usable golden snapshot, made here when missing (its AVD made first). `None` when it cannot be made now (instances
    /// of an older AVD run): the lease then boots cold.
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> Promise<rt::Result<Option<BoxGolden>>> {
        let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
        self.queue.run(&id, async move { host.ensure_golden_now(&profile, &signal, on_progress).await })
    }
    async fn ensure_golden_now(&self, profile: &DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> rt::Result<Option<BoxGolden>> {
        let layout = self.layout()?;
        let mut state = box_avd_state(&*self.x, &layout.avd, profile).await?;
        if matches!(state, BoxAvdState::Missing | BoxAvdState::Outdated) {
            if self.instances_of(&profile.id) > 0 {
                return Ok(None);
            }
            on_progress(creating_avd(profile));
            self.create_avd(profile, signal).await?;
            state = BoxAvdState::Built;
        }
        let revision = self.emulator_revision().await?;
        let found = box_golden(&*self.x, &layout.avd, profile, state, revision.as_deref()).await?;
        if found.is_some() {
            return Ok(found);
        }
        // A snapshot is taken from a writable boot: never while read-only instances of the AVD run.
        if self.instances_of(&profile.id) > 0 {
            return Ok(None);
        }
        let device_density = read_avd_marker(&layout.avd, &profile.id, Some(&*self.x)).await.and_then(|marker| marker.device_density);
        let modes = self.gpu_modes(revision.as_deref());
        let host_gpu = self.usable_gpu();
        let (mut failures, mut host_failed) = (Vec::new(), None);
        for gpu in modes {
            clear_golden(&layout.avd, &profile.id, Some(&*self.x)).await?;
            let gpu_env = host_gpu.as_ref().filter(|_| gpu == HOST_GPU_MODE);
            let made = self.make_golden(profile, gpu, gpu_env, device_density, revision.as_deref(), signal, on_progress.clone());
            let error = match made.await {
                Ok(()) => {
                    // `host` failed where a software mode works: later goldens skip it on this GPU and emulator. When no mode works, the
                    // machine has another problem (a full disk, a lost link).
                    if let Some(host_gpu) = host_failed {
                        self.remember_host_gpu(Some(gpu_signature(host_gpu, revision.as_deref()))).await;
                    }
                    self.deps.logger.info(&format!("[devices] golden {} on {}: made with -gpu {gpu}", profile.id, self.id));
                    return Ok(Some(BoxGolden { snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(), gpu: gpu.to_owned(), source: BoxGoldenSource::Built }));
                }
                Err(error) => error,
            };
            if signal.aborted() {
                return Err(error);
            }
            host_failed = host_failed.or(gpu_env);
            failures.push(format!("{gpu}: {}", error.message()));
            self.warn(format!("golden {} on {} with -gpu {gpu} failed: {}", profile.id, self.id, error.message()));
        }
        Err(Error::new(failures.join("; ")))
    }

    /// One golden boot with `gpu` (rendering through `host_gpu`'s environment), and its marker.
    #[allow(clippy::too_many_arguments)]
    async fn make_golden(
        &self,
        profile: &DeviceProfile,
        gpu: &str,
        host_gpu: Option<&HostGpu>,
        device_density: Option<f64>,
        revision: Option<&str>,
        signal: &AbortSignal,
        on_progress: ProgressFn,
    ) -> rt::Result<()> {
        let layout = self.layout()?;
        let hardware = gpu == HOST_GPU_MODE;
        let (reserving, tracking, untracking, checking, id) = (self.rc(), self.rc(), self.rc(), self.rc(), profile.id.clone());
        let mut env = self.env();
        env.extend(host_gpu.iter().flat_map(|gpu| gpu.env.clone()));
        let deps = GoldenDeps {
            exec: self.x.exec(),
            sdk: layout.sdk.clone(),
            avd_home: layout.avd.clone(),
            logs: layout.logs.clone(),
            env,
            kvm: self.kvm_mode(),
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
            gpu: Some(gpu.to_owned()),
            snapshot_name: Some(BOX_GOLDEN_SNAPSHOT.to_owned()),
            boot_timeout_ms: Some(GOLDEN_BOOT_MS),
            density: Some(avd_hardware(profile).density as f64),
            cutout_density: device_density.filter(|density| *density != 0.0),
            check_render: hardware.then(|| -> CheckRenderFn {
                Rc::new(move |serial, signal| {
                    let host = checking.clone();
                    Box::pin(async move { host.check_hardware_render(&serial, &signal).await })
                })
            }),
        };
        create_golden_snapshot(profile, &deps, signal, on_progress).await?;
        if hardware {
            self.remember_host_gpu(None).await;
        }
        let abi = profile_abi(profile);
        let marker = BoxGoldenMarker {
            snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(),
            gpu: gpu.to_owned(),
            config_hash: profile_hash(profile),
            emulator_revision: revision.map(str::to_owned),
            created_at: rt::date::now_iso(),
            source: None,
            abi: (abi != AndroidAbi::X86_64).then_some(abi),
        };
        write_golden_marker(&*self.x, &layout.avd, &profile.id, &marker).await
    }

    /// The GPU `-gpu host` can render on now, from the probe.
    fn usable_gpu(&self) -> Option<HostGpu> {
        self.probe.borrow().as_ref().and_then(|probe| usable_host_gpu(&probe.gpu))
    }

    /// The GPU modes a golden made here tries now, best first ([`box_gpu_modes`]).
    fn gpu_modes(&self, emulator_revision: Option<&str>) -> Vec<&'static str> {
        let extra = self.state_extra.borrow();
        let failed = extra.get(GPU_HOST_FAILED_KEY).and_then(Value::as_str);
        box_gpu_modes(self.deps.kind, self.usable_gpu().as_ref(), failed, emulator_revision)
    }

    /// A `host` golden boot must render on the GPU ([`host_render_problem`]): the emulator silently falls back to SwiftShader for a GPU
    /// it blocklists.
    async fn check_hardware_render(&self, serial: &str, signal: &AbortSignal) -> rt::Result<()> {
        let adb = adb_path(&self.layout()?.sdk);
        let dump = self.exec(&adb, &["-s", serial, "shell", "dumpsys SurfaceFlinger"], self.limits(Some(signal), 30_000)).await?;
        let frame = self.exec(&adb, &["-s", serial, "shell", FRAME_BYTES_SCRIPT], self.limits(Some(signal), 30_000)).await?;
        match host_render_problem(stdout_of(&dump), stdout_of(&frame)) {
            Some(problem) => Err(Error::new(problem)),
            None => Ok(()),
        }
    }

    /// The software GPU mode a `host` lease falls back to.
    fn software_gpu_mode(&self) -> &'static str {
        box_gpu_modes(self.deps.kind, None, None, None).first().copied().unwrap_or_default()
    }

    /// Remember (or, with `None`, forget) the GPU and emulator `-gpu host` failed on, in the box's state file.
    async fn remember_host_gpu(&self, signature: Option<String>) {
        {
            let mut extra = self.state_extra.borrow_mut();
            let current = extra.get(GPU_HOST_FAILED_KEY).filter(|value| !value.is_null());
            let next = signature.map(Value::String);
            if current == next.as_ref() {
                return;
            }
            match next {
                Some(next) => extra.insert(GPU_HOST_FAILED_KEY.to_owned(), next),
                None => extra.shift_remove(GPU_HOST_FAILED_KEY),
            };
        }
        self.persist_state().await;
    }

    async fn ensure_hub(&self, node_path: &str) -> rt::Result<()> {
        let layout = self.layout()?;
        let launcher = posix::join(&[&layout.devices, HUB_LAUNCHER_FILE]);
        let text = rt::fs::sync::read_file_to_string(&HUB_LAUNCHER)?;
        if self.x.read_text(&launcher).await?.as_ref() != Some(&text) {
            self.x.write_text(&launcher, &text, Some(0o600)).await?;
        }
        let known = self.hub();
        let hub = known.unwrap_or_else(|| {
            let hub = self.make_hub(&layout, node_path, launcher);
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
    fn make_hub(&self, layout: &AndroidLayout, node_path: &str, launcher: String) -> Rc<HubSupervisor> {
        let (persisting, changing, forwarding) = (self.this.clone(), self.this.clone(), self.this.clone());
        let cli = posix::join(&[&layout.tools, "node_modules", "expo-device-hub", "dist", "server", "cli.mjs"]);
        HubSupervisor::new(HubDeps {
            node_path: node_path.to_owned(),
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
                    let link = host.ok_or_else(host_gone)?.link()?;
                    let forward = link.forward_to_host(box_port(port)?, BoxForwardToHostOptions::default()).await?;
                    Ok(hub_endpoint(forward))
                })
            })),
        })
    }

    async fn ensure_agent_device(&self, node_path: &str, signal: &AbortSignal) -> rt::Result<()> {
        let layout = self.layout()?;
        let known = self.agent();
        let agent = known.unwrap_or_else(|| {
            let agent = self.make_agent_device(&layout, node_path);
            self.agent.replace(Some(agent.clone()));
            agent
        });
        agent.ensure(Some(signal)).await
    }
    fn make_agent_device(&self, layout: &AndroidLayout, node_path: &str) -> Rc<AgentDeviceDaemon> {
        let forwarding = self.this.clone();
        let entry = posix::join(&[&layout.tools, "node_modules", "agent-device", "bin", "agent-device.mjs"]);
        AgentDeviceDaemon::new(AgentDeviceDaemonDeps {
            exec: self.x.exec(),
            node_path: node_path.to_owned(),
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
                    let forward = host.link()?.forward_to_host(box_port(port)?, BoxForwardToHostOptions::default()).await?;
                    let url = format!("http://127.0.0.1:{}", forward.host_port());
                    host.agent_forward.replace(Some(forward));
                    Ok(url)
                })
            })),
        })
    }

    /// Reattach to what the box's state file records (a daemon restart, a dropped link): keep what a live lease holds, stop the rest.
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

/// The state file's key for the GPU and emulator `-gpu host` failed on.
const GPU_HOST_FAILED_KEY: &str = "gpuHostFailed";

// Devices
impl BoxAndroidHost {
    async fn boot_now(&self, request: DeviceBootRequest, signal: AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        let progress = |step: &str, label: String| {
            if let Some(on_progress) = &on_progress {
                on_progress(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        };
        let profile = self.host_profile(&request.profile);
        if profile.platform != DevicePlatform::Android {
            return refuse(Code::InvalidArgument, format!("{} runs Android emulators: {} is not one.", self.deps.label, profile.label));
        }
        self.require_ready()?;
        if let Some(device_id) = &request.device_id {
            return self.attach_existing(device_id, &request);
        }
        self.require_room()?;
        progress("prepare-device", format!("Preparing {}", profile.label));
        let mut golden = match self.ensure_golden(profile.clone(), &signal, preparing_device(&on_progress)).await {
            Ok(golden) => golden,
            Err(_) if signal.aborted() => return released_early(),
            Err(error) if is_device_error(&error) => return Err(error),
            Err(error) => {
                self.warn(format!("preparing {} on {} failed: {}", profile.id, self.id, error.message()));
                return Err(not_prepared(&profile));
            }
        };
        signal.throw_if_aborted()?;
        progress("start-device", format!("Starting {}", profile.label));
        // A `host` snapshot renders through the X display it was made with: none now (logged out), boot cold in software.
        if golden.as_ref().is_some_and(|golden| golden.gpu == HOST_GPU_MODE) && self.usable_gpu().is_none() {
            golden = None;
        }
        let gpu = match &golden {
            Some(golden) => golden.gpu.clone(),
            None => self.gpu_modes(self.emulator_revision().await?.as_deref()).first().copied().unwrap_or_default().to_owned(),
        };
        let how = EmulatorLaunch {
            gpu: Some(gpu.clone()),
            snapshot: golden.as_ref().map(|golden| golden.snapshot.clone()),
            cold_boot: golden.is_none(),
            ..Default::default()
        };
        let mut started = self.launch(&profile, &request.lease_id, how, &signal, &progress).await;
        if let Err(error) = &started
            && !signal.aborted()
            && !is_device_error(error)
            && (golden.is_some() || gpu == HOST_GPU_MODE)
        {
            // The snapshot did not load (another emulator build, a broken restore), or the GPU renderer did not start (the display went
            // away): boot it cold, in software instead of on the GPU.
            let retry = if gpu == HOST_GPU_MODE { self.software_gpu_mode() } else { &gpu };
            let from = golden.as_ref().map(|golden| format!(" from {}", golden.snapshot)).unwrap_or_default();
            self.warn(format!(
                "{} on {} did not boot{from} with -gpu {gpu} ({}); booting it cold with -gpu {retry}",
                profile.id,
                self.id,
                error.message()
            ));
            progress("start-device", format!("Starting {} (cold boot)", profile.label));
            let how = EmulatorLaunch { gpu: Some(retry.to_owned()), cold_boot: true, ..Default::default() };
            started = self.launch(&profile, &request.lease_id, how, &signal, &progress).await;
        }
        let record = match started {
            Ok(record) => record,
            Err(_) if signal.aborted() => return released_early(),
            Err(error) if is_device_error(&error) => return Err(error),
            Err(error) => {
                self.warn(format!("{} on {} did not boot: {}", profile.id, self.id, error.message()));
                return Err(not_started(&profile));
            }
        };
        booted_device(&*self.x, &self.layout()?.avd, &profile, record).await
    }

    /// One emulator launch (`how`: its `gpu`, `snapshot` and `cold_boot`) to `sys.boot_completed`; on failure nothing of it keeps running.
    async fn launch(
        &self,
        profile: &DeviceProfile,
        lease_id: &str,
        how: EmulatorLaunch,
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
            let host_gpu = if how.gpu.as_deref() == Some(HOST_GPU_MODE) { self.usable_gpu() } else { None };
            let mut spawn_env = env.clone();
            spawn_env.extend(host_gpu.into_iter().flat_map(|gpu| gpu.env));
            let options = SpawnEmulatorOptions {
                sdk: layout.sdk.clone(),
                env: spawn_env,
                kvm: self.kvm_mode(),
                launch: EmulatorLaunch { avd: avd_name(&profile.id), console_port: ports.console_port, grpc_port: ports.grpc_port, ..how },
                log_path: log_path.clone(),
                executor: Some(self.x.clone()),
            };
            let pgid = spawn_emulator(options).await?.pgid;
            launched.set(Some(pgid));
            let pid = started_qemu(&*self.x, pgid, 300, &log_path, signal).await?;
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
                    Box::pin(async move { Ok(emulator_log_failure(&x.read_text(&log).await?.unwrap_or_default())) })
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
impl BoxAndroidHost {
    fn rc(&self) -> Rc<Self> {
        // `new` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    fn is_byo(&self) -> bool {
        self.deps.kind == DeviceHostKind::Byo
    }

    fn link(&self) -> rt::Result<Rc<dyn BoxConnection>> {
        (self.deps.connection)().ok_or_else(|| Error::new(format!("{} has never connected", self.deps.label)))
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

    /// The machine's own name ("jasper"), for problem messages.
    fn machine_name(&self) -> String {
        let name = (self.deps.record)().and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
        name.unwrap_or_else(|| if self.mac() { "Your Mac" } else { "Your Linux machine" }.to_owned())
    }

    fn kvm_mode(&self) -> KvmMode {
        if self.probe.borrow().as_ref().is_some_and(|probe| probe.kvm == KvmProbe::Sg) { KvmMode::Sg } else { KvmMode::Direct }
    }

    fn profiles(&self) -> Vec<DeviceProfile> {
        android_profiles(&(self.deps.settings)()).map(|profile| self.host_profile(profile)).collect()
    }

    fn instances_of(&self, profile_id: &str) -> usize {
        self.emulators.borrow().values().filter(|record| record.profile == profile_id).count()
    }

    fn leased_count(&self) -> i64 {
        self.emulators.borrow().values().filter(|record| record.lease_id.is_some() && !record.golden).count() as i64
    }

    /// From the probe: CPUs, free memory, and on an own machine its free disk too (rented runners have room to spare); on a Mac what its
    /// simulators hold too.
    fn capacity_total(&self) -> i64 {
        let running = self.emulators.borrow().values().filter(|record| !record.golden).count() as i64;
        let mem_available_bytes = self.mem_available.get();
        if self.mac() {
            let ios = self.deps.sibling_load.as_ref().map_or(NO_LOAD, |load| load());
            let probe = self.probe.borrow();
            let probe = probe.as_ref().and_then(|probe| if let HostProbe::Mac(probe) = probe { Some(probe) } else { None });
            return mac_android_capacity(&MacAndroidCapacityInput {
                cpus: probe.map_or(1, |probe| probe.cpus),
                host_bytes: probe.and_then(|probe| probe.mem_total_bytes),
                mem_available_bytes,
                free_disk_bytes: probe.and_then(|probe| probe.disk_free_bytes),
                running,
                ios,
            });
        }
        let probe = self.probe.borrow();
        box_android_capacity(&BoxAndroidCapacityInput {
            cpus: probe.as_ref().map_or(1, |probe| probe.cpus),
            mem_available_bytes,
            running,
            free_disk_bytes: probe.as_ref().filter(|_| self.is_byo()).and_then(|probe| probe.disk_free_bytes),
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

    /// A lease's slot is free (checked again under the port queue: [`Self::reserve_ports`]).
    fn require_room(&self) -> rt::Result<()> {
        let (total, leased) = (self.capacity_total(), self.leased_count());
        if leased + self.reserved.borrow().len() as i64 >= total {
            let message = format!("{} runs {leased} of at most {total} emulators now. Release a device first.", self.deps.label);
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

    /// The SDK / AVD / tool part of readiness, from the box.
    async fn refresh_status(&self) -> rt::Result<()> {
        let (probe, layout) = (self.probe.borrow().clone(), self.layout.borrow().clone());
        let (Some(probe), Some(layout)) = (probe, layout) else { return Ok(()) };
        let installed = |id: &'static str| package_installed_on(&*self.x, &layout.sdk, id);
        let revision = self.emulator_revision().await?;
        let mut avds = Vec::new();
        for profile in self.profiles() {
            let state = box_avd_state(&*self.x, &layout.avd, &profile).await?;
            let golden = match state {
                BoxAvdState::Missing => None,
                state => box_golden(&*self.x, &layout.avd, &profile, state, revision.as_deref()).await?,
            };
            avds.push(AvdProbe {
                profile: profile.id,
                label: profile.label,
                created: matches!(state, BoxAvdState::Cache | BoxAvdState::Built),
                snapshot: golden.is_some(),
                outdated: state == BoxAvdState::Outdated,
            });
        }
        let packages = SdkPackagesProbe {
            cmdline_tools: installed("cmdline-tools").await?,
            platform_tools: installed("platform-tools").await?,
            emulator: installed("emulator").await?,
            system_image: installed(self.system_image()).await?,
        };
        let versions = self.tool_versions.borrow().clone();
        let tools = [DeviceToolName::ExpoDeviceHub, DeviceToolName::AgentDevice].map(|name| ToolProbe {
            name: name.to_string(),
            version: DEVICE_TOOL_VERSIONS[&name].clone(),
            installed: tool_current(versions.as_ref(), name),
        });
        self.readiness_probe.replace(Some(ReadinessProbe {
            kvm: probe.kvm.clone(),
            node_version: probe.node_version.clone().unwrap_or_else(|| "none".to_owned()),
            ffmpeg: probe.ffmpeg,
            java: probe.java,
            packages,
            avds,
            tools: tools.into(),
            system_image: self.mac().then(|| self.system_image().to_owned()),
        }));
        self.emit_change();
        Ok(())
    }

    fn checks(&self) -> Vec<DeviceReadinessCheck> {
        let evaluated = self.readiness_probe.borrow().as_ref().map(evaluate_readiness);
        let mut checks = match evaluated {
            Some(evaluated) => {
                let checks = match &*self.probe.borrow() {
                    Some(HostProbe::Mac(probe)) => mac_android_checks(&evaluated, probe),
                    _ => evaluated,
                };
                let sdk = |check: DeviceReadinessCheck| {
                    let fix_action_id = check.fix_action_id.filter(|fix| !fix.is_empty()).map(|_| fix_actions::SDK.to_owned());
                    DeviceReadinessCheck { fix_action_id, ..check }
                };
                checks.into_iter().map(sdk).collect()
            }
            None if self.mac() => mac_unchecked_checks(),
            None => vec![
                readiness_check("kvm", "Hardware virtualization (/dev/kvm)", false, "Not checked yet", None),
                readiness_check("node", "Node.js 22 or newer", false, "Not checked yet", None),
            ],
        };
        checks.extend(helper_checks(self.local_cli.borrow().is_some(), self.hub().as_deref(), self.agent().as_deref()));
        mark_working(checks, self.working.borrow().as_deref())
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

// What this host and the Windows one (`win32_android_host.rs`) do alike (part of `BoxAndroidHostBase` in android-host-base.ts, whose
// other members and `BoxAndroidHostBaseDeps` each host here has itself, and whose `errorText` is `Error::message`).

pub(super) type CheckRenderFn = Rc<dyn Fn(String, AbortSignal) -> LocalBoxFuture<'static, rt::Result<()>>>;

pub(super) fn released_early<T>() -> rt::Result<T> {
    refuse(Code::Cancelled, "The device was released before it finished starting.")
}

pub(super) fn refuse<T>(code: Code, message: impl Into<String>) -> rt::Result<T> {
    Err(DeviceError::new(code, message).into())
}

pub(super) fn not_ready(message: String) -> Error {
    DeviceError::new(Code::PlatformNotReady, message).into()
}

pub(super) fn host_gone() -> Error {
    Error::new("the device host is gone")
}

pub(super) fn or_exit(tail: String, exit_code: i64) -> String {
    if tail.is_empty() { format!("exit {exit_code}") } else { tail }
}

/// The end of what a failed command said: its stderr, else its stdout, else its exit code.
pub(super) fn failure_of(result: &ExecResult) -> String {
    let output = if result.stderr.is_empty() { &result.stdout } else { &result.stderr };
    or_exit(output_tail(output, None), result.exit_code)
}

/// A command's stdout; empty when it failed.
pub(super) fn stdout_of(result: &ExecResult) -> &str {
    if result.exit_code == 0 { &result.stdout } else { "" }
}

pub(super) fn box_port(port: i64) -> rt::Result<u16> {
    u16::try_from(port).map_err(|_| Error::new(format!("{port} is not a port")))
}

pub(super) fn sdk_paths(layout: &AndroidLayout) -> SdkPaths {
    SdkPaths { sdk: layout.sdk.clone(), avd: layout.avd.clone() }
}

/// The hub's forwarded port here.
pub(super) fn hub_endpoint(forward: Rc<dyn BoxHostForward>) -> HubEndpoint {
    HubEndpoint {
        origin: format!("http://127.0.0.1:{}", forward.host_port()),
        close: Rc::new(move || {
            let forward = forward.clone();
            Box::pin(async move { forward.close().await })
        }),
    }
}

/// The Android profiles the settings name.
pub(super) fn android_profiles(settings: &DevicesSettings) -> impl Iterator<Item = &'static DeviceProfile> {
    settings.android.profiles.iter().filter_map(|id| device_profile(id)).filter(|profile| profile.platform == DevicePlatform::Android)
}

/// A host's uploaded file keeps its base name, made safe.
pub(super) fn safe_file_name(name: &str) -> String {
    let base = rt::re!(r"[^A-Za-z0-9._-]", "g").replace(&posix::basename(name), "_");
    let base = str16::slice(base.trim_start_matches('.'), 0, 120).into_owned();
    if base.is_empty() { "upload".to_owned() } else { base }
}

/// The hub's and agent-device's installed versions under `tools`.
pub(super) async fn installed_tool_versions(x: &Rc<dyn DeviceExecutor>, tools: &str) -> rt::Result<(Option<String>, Option<String>)> {
    let read = |name: DeviceToolName| {
        let (x, file) = (x.clone(), posix::join(&[tools, "node_modules", name.as_str(), "package.json"]));
        async move { Ok(installed_tool_version(x.read_text(&file).await?.as_deref())) }
    };
    let mut versions = rt::promise::all([read(DeviceToolName::ExpoDeviceHub), read(DeviceToolName::AgentDevice)]).await?.into_iter();
    Ok((versions.next().flatten(), versions.next().flatten()))
}

/// Whether the installed version of one tool is the pinned one.
pub(super) fn tool_current(versions: Option<&(Option<String>, Option<String>)>, name: DeviceToolName) -> bool {
    let installed = versions.and_then(|(hub, agent)| if name == DeviceToolName::AgentDevice { agent.as_ref() } else { hub.as_ref() });
    installed == Some(&DEVICE_TOOL_VERSIONS[&name])
}

pub(super) fn tools_current(versions: Option<&(Option<String>, Option<String>)>) -> bool {
    tool_current(versions, DeviceToolName::ExpoDeviceHub) && tool_current(versions, DeviceToolName::AgentDevice)
}

/// agent-device's Android helper APKs, installed into golden snapshots.
pub(super) async fn helper_apks(x: &dyn DeviceExecutor, tools: &str) -> Vec<String> {
    let mut apks = Vec::new();
    for helper in ["snapshot-helper", "ime-helper"] {
        let dir = posix::join(&[tools, "node_modules", "agent-device", "android", helper, "dist"]);
        let files = x.list(&dir).await.unwrap_or_default();
        apks.extend(files.iter().filter(|file| file.ends_with(".apk")).map(|file| posix::join(&[&dir, file])));
    }
    apks
}

/// A golden boot as the state file records it: no lease holds it.
pub(super) fn golden_record(record: GoldenBootRecord, profile_id: &str) -> EmulatorRecord {
    EmulatorRecord {
        serial: record.serial,
        pid: record.pid,
        pgid: Some(record.pgid),
        start_ticks: record.start_ticks,
        console_port: record.console_port,
        grpc_port: record.grpc_port,
        profile: profile_id.to_owned(),
        avd: avd_name(profile_id),
        lease_id: None,
        golden: true,
        started_at: rt::date::now_iso(),
        log_path: record.log_path,
    }
}

pub(super) async fn write_golden_marker(x: &dyn DeviceExecutor, avd_home: &str, profile_id: &str, marker: &BoxGoldenMarker) -> rt::Result<()> {
    let path = posix::join(&[&avd_dir(avd_home, profile_id), BOX_GOLDEN_MARKER]);
    x.write_text(&path, &format!("{}\n", json::stringify(marker)), None).await
}

pub(super) fn golden_detail(golden: Option<&BoxGolden>) -> String {
    let Some(golden) = golden else { return "Later".to_owned() };
    let made = if golden.source == BoxGoldenSource::Cache { "From the cache" } else { "Made here" };
    format!("{made} (GPU {})", golden.gpu)
}

pub(super) fn ready_detail(total: i64) -> String {
    format!("Up to {total} Android device{} at once.", if total == 1 { "" } else { "s" })
}

pub(super) fn failed_step(check: &str, message: &str) -> DeviceHostProgress {
    DeviceHostProgress { detail: Some(message.to_owned()), ..DeviceHostProgress::new(check, check, DeviceHostProgressState::Failed) }
}

pub(super) fn creating_avd(profile: &DeviceProfile) -> DeviceHostProgress {
    DeviceHostProgress::new("prepare-device", format!("Creating the {} emulator", profile.label), DeviceHostProgressState::Running)
}

/// A boot's progress while its golden snapshot is made: all of it is the `prepare-device` step.
pub(super) fn preparing_device(on_progress: &Option<ProgressFn>) -> ProgressFn {
    let on_progress = on_progress.clone();
    Rc::new(move |progress| {
        if let Some(on_progress) = &on_progress {
            on_progress(DeviceHostProgress { step: "prepare-device".to_owned(), ..progress });
        }
    })
}

/// What the agent reads; the details (paths, emulator output) go to the daemon log.
pub(super) fn not_prepared(profile: &DeviceProfile) -> Error {
    let message = format!(
        "Preparing {} for first use failed. Try again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).",
        profile.label
    );
    DeviceError::new(Code::Unavailable, message).into()
}
pub(super) fn not_started(profile: &DeviceProfile) -> Error {
    let message = format!(
        "{} did not start. Try opening it again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).",
        profile.label
    );
    DeviceError::new(Code::Unavailable, message).into()
}

/// A profile's AVD in the device list.
pub(super) fn shutdown_device(host_id: &str, profile: &DeviceProfile) -> DeviceSummary {
    let name = avd_name(&profile.id);
    DeviceSummary {
        key: device_key(host_id, &name),
        host_id: host_id.to_owned(),
        id: name,
        platform: DevicePlatform::Android,
        name: profile.label.clone(),
        os_version: profile.os.clone(),
        profile: Some(profile.id.clone()),
        booted: false,
        lease_id: None,
    }
}

/// A running emulator in the device list.
pub(super) fn running_device(host_id: &str, record: &EmulatorRecord) -> DeviceSummary {
    let profile = device_profile(&record.profile);
    DeviceSummary {
        key: device_key(host_id, &record.serial),
        host_id: host_id.to_owned(),
        id: record.serial.clone(),
        platform: DevicePlatform::Android,
        name: profile.map_or(&record.avd, |profile| &profile.label).clone(),
        os_version: profile.map_or("Android", |profile| &profile.os).to_owned(),
        profile: Some(record.profile.clone()),
        booted: true,
        lease_id: record.lease_id.clone(),
    }
}

/// The QEMU process of a launch, looked for every `poll_ms` (100 times at most) while its launcher lives.
pub(super) async fn started_qemu(x: &dyn DeviceExecutor, pgid: i64, poll_ms: i64, log_path: &str, signal: &AbortSignal) -> rt::Result<i64> {
    for _ in 0..100 {
        if let Some(pid) = find_qemu_pid(pgid, Some(x)).await? {
            return Ok(pid);
        }
        if x.proc_stat(pgid).await?.is_none() {
            break;
        }
        delay(poll_ms, Some(signal)).await?;
    }
    Err(Error::new(format!("the emulator exited at start (log: {log_path})")))
}

/// Whether `pid` still is this appdir's emulator ([`verify_emulator`]).
pub(super) fn still_ours(
    x: &Rc<dyn DeviceExecutor>,
    pid: i64,
    marker: &ProcessMarker,
    start_ticks: Option<i64>,
) -> Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<bool>>> {
    let (x, marker) = (x.clone(), marker.clone());
    Rc::new(move || {
        let (x, marker) = (x.clone(), marker.clone());
        Box::pin(async move { Ok(verify_emulator(&*x, pid, &marker, start_ticks).await?.is_some()) })
    })
}

/// What a finished lease boot answers: the screen is the AVD's config's. The device runs: a link lost here only leaves its screen
/// unnamed.
pub(super) async fn booted_device(x: &dyn DeviceExecutor, avd_home: &str, profile: &DeviceProfile, record: EmulatorRecord) -> rt::Result<DeviceBootResult> {
    let config = x.read_text(&posix::join(&[&avd_dir(avd_home, &profile.id), "config.ini"])).await.ok().flatten().unwrap_or_default();
    Ok(DeviceBootResult {
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeEmu, device_param: record.serial.clone() },
        device_id: record.serial,
        name: profile.label.clone(),
        os_version: profile.os.clone(),
        screen: screen_of_config(&config),
    })
}

/// Gives a running emulator no other lease holds to `request`'s; `None`: it is not free (or a fresh one was asked for).
pub(super) fn attach_record(emulators: &mut IndexMap<String, EmulatorRecord>, device_id: &str, request: &DeviceBootRequest) -> Option<DeviceBootResult> {
    let record = emulators.get_mut(device_id)?;
    let free = record.lease_id.as_ref().is_none_or(|lease| *lease == request.lease_id);
    if record.golden || !free || request.fresh {
        return None;
    }
    record.lease_id = Some(request.lease_id.clone());
    let profile = device_profile(&record.profile);
    Some(DeviceBootResult {
        device_id: record.serial.clone(),
        name: profile.map_or(&record.avd, |profile| &profile.label).clone(),
        os_version: profile.map_or("Android", |profile| &profile.os).to_owned(),
        screen: None,
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeEmu, device_param: record.serial.clone() },
    })
}

/// A console port nothing listens on there and no emulator holds, reserved until released.
pub(super) async fn allocate_ports(
    x: &dyn DeviceExecutor,
    reserved: &Rc<RefCell<IndexSet<i64>>>,
    emulators: &RefCell<IndexMap<String, EmulatorRecord>>,
    label: &str,
) -> rt::Result<ReservedPorts> {
    let listening: IndexSet<i64> = x.tcp_rows().await?.into_iter().filter(|row| row.state == "0A").map(|row| row.local_port).collect();
    let mut taken = reserved.borrow().clone();
    taken.extend(emulators.borrow().values().map(|record| record.console_port));
    let is_free = Rc::new(move |port| -> LocalBoxFuture<'static, rt::Result<bool>> {
        let free = !listening.contains(&port);
        Box::pin(async move { Ok(free) })
    });
    let Some(ports) = allocate_emulator_ports(&taken, Some(is_free)).await? else {
        return refuse(Code::DeviceCapacity, format!("No free emulator port (5554–5682) is left on {label}."));
    };
    reserved.borrow_mut().insert(ports.console_port);
    let (reserved, released) = (reserved.clone(), Cell::new(false));
    Ok(ReservedPorts::new(ports, move || {
        if !released.replace(true) {
            reserved.borrow_mut().shift_remove(&ports.console_port);
        }
    }))
}

pub(super) fn readiness_check(id: &str, label: &str, ok: bool, detail: &str, fix_action_id: Option<&str>) -> DeviceReadinessCheck {
    DeviceReadinessCheck {
        id: id.to_owned(),
        label: label.to_owned(),
        state: if ok { DeviceReadinessState::Ok } else { DeviceReadinessState::Missing },
        detail: Some(detail.to_owned()),
        fix_action_id: fix_action_id.map(str::to_owned),
    }
}

/// agent-device here, and the hub and the agent-device daemon there.
pub(super) fn helper_checks(local_cli: bool, hub: Option<&HubSupervisor>, agent: Option<&AgentDeviceDaemon>) -> [DeviceReadinessCheck; 3] {
    let fix = Some(fix_actions::SDK);
    let hub_ok = hub.is_some_and(|hub| hub.status() == HubStatus::Running);
    let agent_ok = agent.is_some_and(|agent| agent.config_path().is_some());
    let running = |ok: bool, why: Option<String>| if ok { "Running".to_owned() } else { why.unwrap_or_else(|| "Not running".to_owned()) };
    let local = if local_cli { &DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice] } else { "Not installed" };
    [
        readiness_check("tool:agent-device-local", "agent-device on this machine", local_cli, local, fix),
        readiness_check("hub", "Device hub", hub_ok, &running(hub_ok, hub.and_then(HubSupervisor::detail)), fix),
        readiness_check("agent-device", "agent-device daemon", agent_ok, &running(agent_ok, agent.and_then(AgentDeviceDaemon::error)), fix),
    ]
}

/// Whether `step` works on the check `id`: some steps are not named like their checks.
fn works_on(step: &str, id: &str) -> bool {
    match step {
        "tools" => id == "tool:expo-device-hub" || id == "tool:agent-device",
        "android-sdk" => id == "android-sdk" || id == "system-image",
        "avds" => id.starts_with("avd:"),
        _ => id.starts_with(step),
    }
}

/// The checks of what is being worked on now read `working`.
pub(super) fn mark_working(mut checks: Vec<DeviceReadinessCheck>, step: Option<&str>) -> Vec<DeviceReadinessCheck> {
    if let Some(step) = step {
        for check in checks.iter_mut().filter(|check| works_on(step, &check.id)) {
            check.state = DeviceReadinessState::Working;
        }
    }
    checks
}

#[cfg(test)]
#[path = "android_host_test.rs"]
mod android_host_test;
