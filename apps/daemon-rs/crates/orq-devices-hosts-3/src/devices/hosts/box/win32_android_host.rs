//! Port of apps/daemon/src/devices/hosts/box/win32-android-host.ts: an owner's Windows machine running Android emulators (tailnet machines
//! spec §4.4 item 3), a paired `windows` machine (its orq-agent reports `win32`) with Device simulators on. The shared Android modules
//! (`devices/android/*`, `create_avd`) run there through the Windows executor (`win32_executor.rs`); what is Windows-specific is in
//! `win32_remote.rs`.
//!
//! Preparing ([`BoxWindowsAndroidHost::prepare`]; idempotent, reuses what runs):
//! 1. the PowerShell probe: the device root in the signed-in user's profile, WHPX (the feature on and the hypervisor running, else the
//!    host needs the owner, with the exact fix), memory, CPUs, disk, GPUs, desktop sessions; reattach to what `android-host.json`
//!    records;
//! 2. the pinned archives (Node, the Temurin JRE, platform-tools, the emulator with its `package.xml`, cmdline-tools, the x86_64
//!    `google_apis` image), each checked by SHA-256 there; then `emulator -accel-check` must report WHPX usable;
//! 3. the pinned npm tools (the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node), the scrcpy-server jar;
//! 4. the profiles' AVDs (1536 MB guest RAM) and the first profile's golden snapshot `orq-golden`, trying `-gpu host` in the desktop
//!    session (only with orq-agent's desktop-session helper), `-gpu angle_indirect` from the service session, then
//!    `swiftshader_indirect`; a hardware mode that fails or renders in software is remembered in `android-host.json`
//!    (`windowsGpuFailed`) for that GPU, driver and emulator;
//! 5. adb's server, the hub (`hub-launcher.mjs` uploaded, `--require-token`, its token read from its state file there) and the
//!    agent-device daemon, both forwarded here; agent-device on this machine.
//!
//! Leases boot read-only from `orq-golden` with its GPU mode; cold, with the best service-session mode, when that mode needs a desktop
//! session the box has none of now. Video goes through the daemon's hub proxy (the direct stream gate does not run on Windows yet).
use super::android_executor::BoxLinkFn;
use super::win32_executor::{WindowsExecutorOptions, windows_box_executor};
use super::win32_remote::{WindowsAndroidProbe, WindowsArtifactId};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostReadiness, DeviceHostStreamInfo, DevicePlatform, DeviceSummary,
    DevicesSettings, MachineProblem, box_device_host_id,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHostForward};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::agent_device_daemon::AgentDeviceDaemon;
use orq_devices_1::devices::android::env::AndroidLayout;
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::hub::HubSupervisor;
use orq_devices_1::devices::android::state::{EmulatorRecord, HubRecord};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostState, DeviceHostTool,
    DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::DeviceToolchain;
use orq_devices_hosts_2::devices::hosts::r#box::shared_load::MachineDeviceLoad;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::stream::Readable;
use rt::time::Timer;
use rt::{Env, Promise};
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

/// One at a time per key.
#[derive(Default)]
struct KeyedQueue {
    tails: Rc<RefCell<IndexMap<String, Promise<()>>>>,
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
    tearing_down: Cell<bool>,
    disposed: Cell<bool>,
}
impl BoxWindowsAndroidHost {
    /// The host `box:<boxId>`; nothing runs there before [`Self::prepare`].
    pub fn new(deps: BoxWindowsAndroidHostDeps) -> Rc<Self> {
        let id = box_device_host_id(&deps.box_id);
        Rc::new_cyclic(|this: &Weak<Self>| {
            let connection = deps.connection.clone();
            let label = deps.label.clone();
            let link: BoxLinkFn = Rc::new(move || connection().ok_or_else(|| rt::Error::new(format!("{label} has never connected"))));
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
        todo!()
    }

    /// The machine's other device host changed what it holds: capacity may have changed.
    pub fn sibling_changed(&self) {
        self.emit_change();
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
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        todo!()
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
        todo!()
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
