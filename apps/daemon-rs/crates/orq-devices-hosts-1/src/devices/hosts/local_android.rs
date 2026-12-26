//! Port of apps/daemon/src/devices/hosts/local-android.ts: the local Android host (devices spec §6.2, spikes §2), Android emulators
//! on this machine.
//!
//! - Readiness: /dev/kvm openable (directly, or through `sg kvm` while the daemon process lacks the group /etc/group gives its user),
//!   Node ≥ 22, ffmpeg with libx264, the SDK and system image, an AVD per configured profile, the pinned tools; each fixable item
//!   with a fix action the setup job (`ensure_ready`) runs through the toolchain.
//! - Orquester launches and supervises the emulators itself (`android/emulator.rs`): a read-only instance of the profile's AVD per
//!   lease, booted from its golden snapshot (made the first time the profile is opened, `android/golden.rs`), on a free console port
//!   in 5554–5682, logs in `logs/<serial>.log`, ready at `sys.boot_completed=1`; stopped `adb emu kill` → SIGTERM → SIGKILL.
//! - The hub (`android/hub.rs`) only streams and drives emulators by serial; the agent-device daemon
//!   (`android/agent_device_daemon.rs`) backs the agent tools through a 0600 `--config`.
//! - Everything runs with the appdir's private environment (`android/env.rs`: SDK, AVD, adb server port, runtime dir, caches) and is
//!   recorded in `hub.json`, so a restarted daemon reattaches (pid + environment check) and reaps what no live lease holds.
//! - Capacity: `min(maxLocalDevices, running + floor((MemAvailable − 8 GB) / 3.2 GB))`; the status line adds how many can be
//!   actively driven at once (`threads / 8`).
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DeviceCapacity, DeviceHostKind, DeviceHostReadiness, DeviceHostStreamInfo, DevicePlatform, DeviceReadinessCheck, DeviceSummary, DevicesSettings,
    LOCAL_DEVICE_HOST_ID, LOCAL_DEVICE_HOST_LABEL,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::android::agent_device_daemon::AgentDeviceDaemon;
use orq_devices_1::devices::android::emulator::{KvmMode, ProcessMarker};
use orq_devices_1::devices::android::exec::ExecFn;
use orq_devices_1::devices::android::hub::HubSupervisor;
use orq_devices_1::devices::android::readiness::KvmProbe;
use orq_devices_1::devices::android::state::{EmulatorRecord, HubRecord};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostState,
    DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::LocalDeviceToolchain;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use rt::stream::Readable;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// A KVM probe ([`LocalAndroidHostDeps::probe_kvm`]).
pub type ProbeKvmFn = Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<KvmProbe>>>;

#[derive(Clone)]
pub struct LocalAndroidHostDeps {
    /// Its `layout()` and `env()` are the host's.
    pub toolchain: Rc<dyn LocalDeviceToolchain>,
    pub logger: Rc<dyn Logger>,
    /// Tests: the program runner (absent: `exec_file`) and the KVM probe (absent: [`probe_kvm_access`]).
    pub exec: Option<ExecFn>,
    pub probe_kvm: Option<ProbeKvmFn>,
    /// Absent: `rt::process::node_path()`.
    pub node_path: Option<String>,
}
impl LocalAndroidHostDeps {
    /// The daemon's: every seam at its default.
    pub fn new(toolchain: Rc<dyn LocalDeviceToolchain>, logger: Rc<dyn Logger>) -> Self {
        Self { toolchain, logger, exec: None, probe_kvm: None, node_path: None }
    }
}

/// How this process can open /dev/kvm (directly, or through `sg kvm`). Absent: `exec_file`, and `$USER`.
pub async fn probe_kvm_access(exec: Option<&ExecFn>, user: Option<&str>) -> rt::Result<KvmProbe> {
    todo!()
}

/// What the host needs of a [`DeviceHostFactoryContext`].
#[derive(Clone)]
pub struct LocalAndroidHostContext {
    /// The current settings (read per call).
    pub settings: Rc<dyn Fn() -> DevicesSettings>,
    /// The active leases on a host id.
    pub active_leases: Rc<dyn Fn(&str) -> Vec<StoredDeviceLease>>,
}
impl From<Rc<dyn DeviceHostFactoryContext>> for LocalAndroidHostContext {
    fn from(ctx: Rc<dyn DeviceHostFactoryContext>) -> Self {
        let leases = ctx.clone();
        Self { settings: Rc::new(move || ctx.settings()), active_leases: Rc::new(move |host_id| leases.active_leases(host_id)) }
    }
}

/// One at a time per key.
#[derive(Default)]
struct KeyedQueue {
    tails: RefCell<IndexMap<String, Promise<()>>>,
}

/// The local host. Its [`DeviceHost`] methods take `&self`; what outlives a call upgrades `this`.
pub struct LocalAndroidHost {
    this: Weak<Self>,
    deps: LocalAndroidHostDeps,
    ctx: LocalAndroidHostContext,
    /// `change`.
    events: Emitter<()>,
    exec: ExecFn,
    marker: ProcessMarker,
    node_path: String,
    hub: Rc<HubSupervisor>,
    agent_device: Rc<AgentDeviceDaemon>,
    /// By serial. TS shares one record object: whoever changes a record changes it here, and "still this record" compares the pid.
    emulators: RefCell<IndexMap<String, EmulatorRecord>>,
    /// Open proxied streams per device (`viewers_changed`).
    viewers: RefCell<IndexMap<String, i64>>,
    /// Console ports being booted (not yet in `emulators`).
    reserved: RefCell<IndexSet<i64>>,
    profile_queue: KeyedQueue,
    hub_record: RefCell<Option<HubRecord>>,
    /// Keys of the state file this build does not know.
    state_extra: RefCell<Map<String, Value>>,
    /// The last write of the state file; writes run one after another.
    state_writes: RefCell<Promise<()>>,
    checks: RefCell<Vec<DeviceReadinessCheck>>,
    checked_at: RefCell<Option<String>>,
    kvm: Cell<Option<KvmMode>>,
    installing: Cell<bool>,
    services_starting: RefCell<Option<Promise<rt::Result<()>>>>,
    mem_available: Cell<Option<i64>>,
    /// Free disk under the devices dir, and when it and `mem_available` were last sampled.
    disk_free: Cell<Option<i64>>,
    sampled_at: RefCell<Option<String>>,
    timers: RefCell<Vec<Timer>>,
    disposed: Cell<bool>,
    tearing_down: Cell<bool>,
    /// Boots in flight (a teardown waits for them).
    in_flight: RefCell<Vec<Promise<()>>>,
    threads: i64,
}
impl LocalAndroidHost {
    /// Starts nothing: [`Self::reattach`], then [`Self::start`].
    pub fn new(deps: LocalAndroidHostDeps, ctx: impl Into<LocalAndroidHostContext>) -> Rc<Self> {
        todo!()
    }

    /// Reattach to what a previous daemon left running and reap the rest. Fast (no installs).
    pub async fn reattach(self: &Rc<Self>) -> rt::Result<()> {
        todo!()
    }

    /// Probe, then start the hub and agent-device when everything is installed (not awaited by the factory).
    pub async fn start(self: &Rc<Self>) -> rt::Result<()> {
        todo!()
    }

    /// Android (or the plugin) was switched off: no new boot starts; boots in flight finish or fail (bounded); then every emulator,
    /// the hub, the agent-device daemon and the adb server stop.
    pub async fn teardown(self: &Rc<Self>) -> rt::Result<()> {
        todo!()
    }

    /// Settings → Devices changed: probes again, in the background.
    pub fn settings_changed(self: &Rc<Self>) {
        todo!()
    }

    /// The pinned agent-device CLI under the daemon's node, with this host's private environment (no secrets: the token is in
    /// `--config`); refused until it is installed. The [`DeviceHost`] method answers `None` for that refusal: the agent-device client
    /// then looks in the same toolchain and refuses with the same words.
    pub fn agent_device_command(&self) -> rt::Result<AgentDeviceCommand> {
        todo!()
    }
}

#[async_trait(?Send)]
impl DeviceHost for LocalAndroidHost {
    fn id(&self) -> &str {
        LOCAL_DEVICE_HOST_ID
    }
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Local
    }
    fn label(&self) -> &str {
        LOCAL_DEVICE_HOST_LABEL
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
    async fn refresh_readiness(&self, _signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        todo!()
    }
    fn capacity(&self) -> DeviceCapacity {
        todo!()
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()> {
        todo!()
    }
    fn hub_origin(&self) -> Option<String> {
        self.hub.origin()
    }
    fn hub_token(&self) -> Option<String> {
        self.hub.token()
    }
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        Some(DeviceHostStreamInfo { ios_h264: false })
    }
    /// The service's viewer signal for a leased device: the hub's capture sessions are in use.
    fn viewer_active(&self, _device_id: &str) {
        self.hub.note_viewer();
    }
    fn agent_device_config_path(&self) -> Option<String> {
        self.agent_device.config_path()
    }
    fn agent_device_command(&self) -> Option<AgentDeviceCommand> {
        LocalAndroidHost::agent_device_command(self).ok()
    }
    /// The proxy's open streams of one device; the hub recycles its capture sessions once no device is watched.
    fn viewers_changed(&self, device_id: &str, count: i64) {
        todo!()
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        todo!()
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        todo!()
    }
    async fn shutdown(&self, device_id: &str, _signal: Option<&AbortSignal>) -> rt::Result<()> {
        todo!()
    }
    /// Every lease's emulator is a read-only instance made for it: it always goes, whatever `shutdown` says.
    async fn release(&self, lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        todo!()
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        todo!()
    }
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// With no emulator running, the hub, the agent-device daemon and the adb server stop too: there is nothing to reattach to.
    async fn dispose(&self) -> rt::Result<()> {
        todo!()
    }
}

/// Adds the local host while Android is enabled in Settings → Devices; switching Android off stops its emulators, hub and agent-device
/// daemon. `start` reattaches before it resolves (the service's reconcile runs next); probing and starting the hub continue in the
/// background.
pub fn create_local_android_host_factory(deps: LocalAndroidHostDeps) -> Rc<dyn DeviceHostFactory> {
    todo!()
}
