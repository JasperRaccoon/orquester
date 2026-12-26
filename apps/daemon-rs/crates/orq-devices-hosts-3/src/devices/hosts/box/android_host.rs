//! Port of apps/daemon/src/devices/hosts/box/android-host.ts: one Linux box device host running Android emulators (devices phase 2
//! §2.1), a rented Blacksmith x64 Linux runner (`kind: "box"`, box purpose `device-host`, its `devices` setup step) or an owner's own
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
//!    `-gpu host` first (launched with that `DISPLAY`), and a `host` boot that fails, renders in software or draws a blank screen is
//!    remembered in `android-host.json` for that GPU and emulator, so later goldens go straight to the software modes);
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
    DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness, DeviceHostStreamInfo, DevicePlatform, DeviceSummary,
    DevicesSettings, MachineProblem, box_device_host_id,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHostForward};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::agent_device_daemon::AgentDeviceDaemon;
use orq_devices_1::devices::android::env::AndroidLayout;
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::hub::{HubStatus, HubSupervisor};
use orq_devices_1::devices::android::readiness::ReadinessProbe;
use orq_devices_1::devices::android::state::{EmulatorRecord, HubRecord};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost, DeviceHostCacheState, DeviceHostState, DeviceHostTool,
    DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::DeviceToolchain;
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::AndroidBoxProbe;
use orq_devices_hosts_2::devices::direct::machine_gate::DirectStreamGate;
use orq_devices_hosts_2::devices::hosts::r#box::android_darwin::MacAndroidProbe;
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::MachineDeviceLoad;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::stream::Readable;
use rt::time::Timer;
use rt::{Env, LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::ops::{Deref, DerefMut};
use std::rc::{Rc, Weak};

/// Production command and polling deadlines.
#[derive(Clone, Copy)]
struct BoxAndroidTiming {
    command_ms: i64,
    install_ms: i64,
    /// The SDK and system image download and install.
    sdk_ms: i64,
    /// A lease's boot to `sys.boot_completed`.
    boot_ms: i64,
    /// A golden snapshot's cold boot (per GPU mode tried).
    golden_boot_ms: i64,
    sample_ms: i64,
    agent_check_ms: i64,
    /// A teardown's wait for boots in flight.
    teardown_wait_ms: i64,
}

const TIMING: BoxAndroidTiming = BoxAndroidTiming {
    command_ms: 2 * 60_000,
    install_ms: 15 * 60_000,
    sdk_ms: 45 * 60_000,
    boot_ms: 5 * 60_000,
    golden_boot_ms: 4 * 60_000,
    sample_ms: 15_000,
    agent_check_ms: 30_000,
    teardown_wait_ms: 2 * 60_000,
};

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
    /// An own machine: the stream gate for the viewer's direct routes (tailnet machines spec §4.5).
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
struct KeyedQueue {
    tails: Rc<RefCell<IndexMap<String, Promise<()>>>>,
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
    /// By serial. TS shares one record object: whoever changes a record changes it here, and "still this record" compares the pid.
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
        todo!()
    }

    /// The machine's other device host changed what it holds: capacity may have changed.
    pub fn sibling_changed(&self) {
        self.emit_change();
    }

    /// Whether its box's time limit is near: no new lease is placed on it.
    pub fn draining(&self) -> bool {
        todo!()
    }

    /// agent-device runs on this machine and reaches the box's daemon through the `--config` file's forwarded URL; refused until it is
    /// installed. The [`DeviceHost`] methods split the answer: `agent_device_command`, and the refusal in `agent_device_command_error`.
    pub fn agent_device_command(&self) -> rt::Result<AgentDeviceCommand> {
        todo!()
    }

    pub fn is_ready(&self) -> bool {
        self.phase.get() == Phase::Ready && (self.deps.connection)().is_some_and(|link| link.connected())
    }

    /// Install and start what is missing (joins a run in progress). It runs whether or not the answer is awaited. Fails with a
    /// `DeviceError` for the owner; the host is then `needs-setup` (a fix action can retry) or `failed`.
    pub fn prepare(&self, link: Rc<dyn BoxConnection>, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> Promise<rt::Result<()>> {
        todo!()
    }

    // Lifecycle (the factory calls these)

    /// The box's link came back or dropped, or its record changed. A drop forgets the forwards (the hub and devices keep running there).
    pub fn link_changed(&self) {
        todo!()
    }

    /// Idle: stop the hub and the agent-device daemon there (the next prepare starts them).
    pub async fn stop_helpers(&self) -> rt::Result<()> {
        todo!()
    }

    /// The plugin, Android or the machine's devices went off: no new boot; boots in flight end (bounded); every emulator and helper there
    /// stops, then the host is disposed. From its first poll on, `boot` refuses.
    pub async fn teardown(&self) -> rt::Result<()> {
        todo!()
    }

    fn hub(&self) -> Option<Rc<HubSupervisor>> {
        self.hub.borrow().clone()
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
        todo!()
    }
    fn readiness(&self) -> DeviceHostReadiness {
        todo!()
    }
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        todo!()
    }
    fn capacity(&self) -> DeviceCapacity {
        todo!()
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        todo!()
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
        todo!()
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
        todo!()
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
    fn problems(&self) -> Vec<MachineProblem> {
        todo!()
    }
    async fn list_devices(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        todo!()
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        todo!()
    }
    async fn shutdown(&self, device_id: &str, signal: Option<&AbortSignal>) -> rt::Result<()> {
        todo!()
    }
    async fn release(&self, lease: &StoredDeviceLease, options: DeviceReleaseOptions) -> rt::Result<()> {
        todo!()
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        todo!()
    }
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        todo!()
    }
    /// TS always has the method (it refuses on an owner's machine).
    fn can_destroy(&self) -> bool {
        true
    }
    async fn destroy(&self) -> rt::Result<()> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// Stop watching: the hub, agent-device and emulators keep running there (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()> {
        todo!()
    }
}
