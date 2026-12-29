//! Port of apps/daemon/src/devices/hosts/box/android-host-base.ts: what the Android device hosts on another machine share
//! (`android_host.rs` for Linux and an Apple Silicon Mac, `win32_android_host.rs` for Windows): reattaching to what runs there, the hub and
//! the agent-device daemon with their forwards, golden boots, emulator launches and stops, the capacity gate, the machine's state file, and
//! phase, progress and timers. A host adds its probe, its installs, its GPU modes and what a lease boots with ([`BoxAndroidHostHooks`]).
use super::android_executor::BoxLinkFn;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AndroidAbi, DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness, DeviceHostStatus, DeviceHostStreamInfo,
    DevicePlatform, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState, DeviceStreamInfo, DeviceStreamKind, DeviceSummary, DevicesSettings,
    MachineProblem, device_key, device_profile,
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
use orq_devices_1::devices::android::env::{AndroidLayout, appdir_marker};
use orq_devices_1::devices::android::exec::{ExecOptions, ExecResult, last_line};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::android::golden::{GoldenBootRecord, GoldenDeps, LEASE_BOOT_SCRIPT, ReservedPorts, create_golden_snapshot};
use orq_devices_1::devices::android::hub::{HUB_LAUNCHER, HubDeps, HubEndpoint, HubStatus, HubSupervisor};
use orq_devices_1::devices::android::procs::{delay, process_matches};
use orq_devices_1::devices::android::readiness::fix_actions;
use orq_devices_1::devices::android::state::{
    EmulatorRecord, HostStateFile, HubRecord, ReattachHub, empty_host_state, parse_host_state, plan_reattach, serialize_host_state,
};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric as Code, is_device_error};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost, DeviceHostCacheState,
    DeviceHostProgress, DeviceHostProgressState, DeviceHostState, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile,
    ProgressFn,
};
use orq_devices_1::devices::toolchain::download::DownloadOptions;
use orq_devices_1::devices::toolchain::npm_tools::{SCRCPY_SERVER, scrcpy_jar_path};
use orq_devices_2::devices::toolchain::android_sdk::{SdkPaths, adb_path, avd_dir, package_revision, profile_hash, read_avd_marker};
use orq_devices_2::devices::toolchain::{DeviceToolName, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::android_remote::{
    BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT, BoxAvdState, BoxGolden, BoxGoldenMarker, BoxGoldenSource, box_avd_state, profile_abi, screen_of_config,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{installed_tool_version, output_tail};
use orq_devices_hosts_2::devices::direct::machine_gate::DirectStreamGate;
use orq_devices_hosts_2::devices::hosts::r#box::agent_device_config::{box_agent_device_config_path, remove_agent_device_config};
use orq_devices_hosts_2::devices::hosts::r#box::local_agent_device::{EnsureLocalAgentDeviceInput, ensure_local_agent_device, local_agent_device_entry};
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
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, str16};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};

const COMMAND_MS: i64 = 2 * 60_000;
const AGENT_CHECK_MS: i64 = 30_000;
/// A teardown's wait for boots in flight.
const TEARDOWN_WAIT_MS: i64 = 2 * 60_000;
/// The hub's launcher script under the device root.
const HUB_LAUNCHER_FILE: &str = "hub-launcher.mjs";

/// What every [`BoxAndroidHostBase`] needs.
#[derive(Clone)]
pub struct BoxAndroidHostBaseDeps {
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
    /// An own machine: the stream gate for the viewer's direct routes.
    pub direct_gate: Option<Rc<DirectStreamGate>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Pending,
    Preparing,
    Ready,
    NeedsSetup,
    Failed,
    Stopped,
}

/// Reports a launch's step under way.
pub type LaunchProgress = Rc<dyn Fn(&str, String)>;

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

/// What each kind of host answers for itself.
#[async_trait(?Send)]
pub trait BoxAndroidHostHooks {
    /// A lease's boot to `sys.boot_completed`.
    const BOOT_MS: i64;
    /// A golden snapshot's cold boot (per GPU mode tried).
    const GOLDEN_BOOT_MS: i64;
    /// `adb start-server`.
    const START_SERVER_MS: i64;
    const SAMPLE_MS: i64;
    /// Between looks for the emulator process its launcher starts.
    const PID_POLL_MS: i64;
    const KILL_SERVER_MS: i64;
    /// What the status and progress texts call it.
    const PLACE: &'static str;
    /// The memory one emulator holds.
    const EMULATOR_BYTES: f64;

    fn host_kind(&self) -> DeviceHostKind;
    fn host_state(&self) -> DeviceHostState;
    /// Probe the machine again when it is there.
    async fn refresh_host(&self, signal: Option<&AbortSignal>);
    fn host_capacity(&self) -> DeviceCapacity;
    fn host_problems(&self) -> Vec<MachineProblem>;
    fn host_pool(&self) -> Option<DeviceHostPoolInfo> {
        None
    }
    fn host_cache_state(&self) -> Option<DeviceHostCacheState> {
        None
    }
    async fn destroy_host(&self) -> rt::Result<()>;

    /// The probe, the installs and the first profile's golden snapshot; the hub and agent-device follow.
    async fn prepare_steps(&self, signal: &AbortSignal) -> rt::Result<()>;
    /// The profile's usable golden snapshot, made now when missing; `None` when it cannot be made now: the lease then boots cold.
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn) -> Promise<rt::Result<Option<BoxGolden>>>;
    /// Launch a lease's emulator from `golden`, or cold.
    async fn launch_lease(
        &self,
        profile: &DeviceProfile,
        golden: Option<BoxGolden>,
        lease_id: &str,
        signal: &AbortSignal,
        progress: &LaunchProgress,
    ) -> rt::Result<EmulatorRecord>;
    fn checks(&self) -> Vec<DeviceReadinessCheck>;
    fn capacity_total(&self) -> i64;
    /// The Node the hub and the agent-device daemon run with there.
    fn node_path(&self) -> String;
    fn kvm_mode(&self) -> KvmMode {
        KvmMode::Direct
    }
    /// The environment an emulator with this GPU mode starts in.
    fn launch_env(&self, gpu: &str) -> Env;
    /// The files an emulator logs to.
    fn log_files(&self, log_path: &str) -> Vec<String>;
    async fn emulator_log(&self, log_path: &str) -> rt::Result<String>;
    /// A profile as this host runs it.
    fn host_profile(&self, profile: &DeviceProfile) -> DeviceProfile {
        profile.clone()
    }
    /// The capacity, in the message that refuses a device beyond it.
    fn capacity_limit(&self, total: i64) -> String {
        format!("{total} emulators now")
    }
    /// The hub runs: start what goes with it.
    fn hub_started(&self) -> rt::Result<()> {
        Ok(())
    }
    /// Read the installed parts of readiness again.
    async fn refresh_status(&self) -> rt::Result<()> {
        Ok(())
    }
}

/// A machine's Android emulators; `K` holds what only one kind of host keeps. Its [`DeviceHost`] methods take `&self`; what outlives a
/// call upgrades `this`.
pub struct BoxAndroidHostBase<K> {
    pub(super) this: Weak<Self>,
    pub(super) id: String,
    pub(super) deps: BoxAndroidHostBaseDeps,
    /// What only this kind of host keeps.
    pub(super) own: K,
    /// `change`.
    pub(super) events: Emitter<()>,
    /// Where the Android tooling runs: the machine.
    pub(super) x: Rc<dyn DeviceExecutor>,
    pub(super) phase: Cell<Phase>,
    pub(super) detail: RefCell<Option<String>>,
    /// The readiness check being worked on while preparing.
    pub(super) working: RefCell<Option<String>>,
    pub(super) checked_at: RefCell<Option<String>>,
    pub(super) preparing: RefCell<Option<Promise<rt::Result<()>>>>,
    /// Aborts the prepare in progress ([`Self::stop_preparing`]).
    pub(super) prepare_abort: RefCell<AbortController>,
    pub(super) progress_listeners: RefCell<Vec<ProgressFn>>,
    pub(super) layout: RefCell<Option<Rc<AndroidLayout>>>,
    pub(super) env: RefCell<Option<Env>>,
    pub(super) hub: RefCell<Option<Rc<HubSupervisor>>>,
    pub(super) hub_record: RefCell<Option<HubRecord>>,
    pub(super) agent: RefCell<Option<Rc<AgentDeviceDaemon>>>,
    pub(super) agent_forward: RefCell<Option<Rc<dyn BoxHostForward>>>,
    /// The agent-device CLI on this machine (entry script), once found or installed.
    pub(super) local_cli: RefCell<Option<String>>,
    /// The hub's and agent-device's installed versions; `None` until read.
    pub(super) tool_versions: RefCell<Option<(Option<String>, Option<String>)>>,
    /// By serial. Whoever changes a record changes it here: what callers hold are copies.
    pub(super) emulators: RefCell<IndexMap<String, EmulatorRecord>>,
    /// Open proxied streams per device.
    pub(super) viewers: RefCell<IndexMap<String, i64>>,
    /// Console ports being booted (not yet in `emulators`).
    pub(super) reserved: Rc<RefCell<IndexSet<i64>>>,
    pub(super) queue: KeyedQueue,
    /// Boots in flight (a teardown waits for them).
    pub(super) in_flight: RefCell<Vec<Promise<()>>>,
    /// Keys of the state file this build does not know, and what is remembered of the GPU.
    pub(super) state_extra: RefCell<Map<String, Value>>,
    /// The last write of the state file; writes run one after another.
    pub(super) state_writes: RefCell<Promise<()>>,
    pub(super) mem_available: Cell<Option<i64>>,
    /// When the probe or the memory sample last ran (the capacity basis's `probed_at`).
    pub(super) sampled_at: RefCell<Option<String>>,
    pub(super) timers: RefCell<Vec<Timer>>,
    pub(super) tearing_down: Cell<bool>,
    pub(super) disposed: Cell<bool>,
}
impl<K: 'static> BoxAndroidHostBase<K>
where
    Self: BoxAndroidHostHooks,
{
    /// Nothing runs there before [`Self::prepare`].
    pub(super) fn create(
        id: String,
        deps: BoxAndroidHostBaseDeps,
        own: K,
        executor: impl FnOnce(BoxLinkFn, &Weak<Self>) -> Rc<dyn DeviceExecutor>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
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
                x: executor(link_fn(&deps), this),
                phase: Cell::new(Phase::Pending),
                detail: RefCell::default(),
                working: RefCell::default(),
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
                tearing_down: Cell::new(false),
                disposed: Cell::new(false),
                deps,
                own,
            }
        })
    }

    pub fn box_id(&self) -> &str {
        &self.deps.box_id
    }

    /// What this host's emulators hold of the machine now (its active leases, booting ones too).
    pub fn device_load(&self) -> MachineDeviceLoad {
        let devices = ((self.deps.active_leases)().len() as i64).max(self.leased_count());
        MachineDeviceLoad { devices, bytes: devices as f64 * Self::EMULATOR_BYTES }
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

    /// The state while the machine is there and connected.
    pub(super) fn phase_state(&self) -> DeviceHostState {
        let state = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        let detail = self.detail.borrow().clone();
        match self.phase.get() {
            Phase::Pending => state(DeviceHostStatus::Starting, format!("Connecting to the {}…", Self::PLACE)),
            Phase::Preparing => state(DeviceHostStatus::Starting, detail.unwrap_or_else(|| format!("Preparing the {}…", Self::PLACE))),
            Phase::Ready => {
                let total = self.capacity().total;
                state(DeviceHostStatus::Ready, format!("Up to {total} Android device{} at once.", if total == 1 { "" } else { "s" }))
            }
            Phase::NeedsSetup => DeviceHostState { status: DeviceHostStatus::NeedsSetup, detail },
            Phase::Stopped => state(DeviceHostStatus::NeedsSetup, "Idle: its device helpers start again when a device is opened.".to_owned()),
            Phase::Failed => DeviceHostState { status: DeviceHostStatus::Failed, detail },
        }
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
            let _ = self.exec(&adb_path(&layout.sdk), &["kill-server"], self.limits(None, Self::KILL_SERVER_MS)).await;
        }
        self.dispose().await
    }

    pub(super) fn hub(&self) -> Option<Rc<HubSupervisor>> {
        self.hub.borrow().clone()
    }

    pub(super) fn agent(&self) -> Option<Rc<AgentDeviceDaemon>> {
        self.agent.borrow().clone()
    }

    pub(super) fn connected(&self) -> bool {
        (self.deps.connection)().is_some_and(|link| link.connected())
    }

    pub(super) fn emit_change(&self) {
        if !self.disposed.get() {
            self.events.emit(&());
        }
    }

    // Preparing

    async fn run_prepare(&self, signal: &AbortSignal) -> rt::Result<()> {
        self.set_phase(Phase::Preparing, Some(&format!("Checking the {}…", Self::PLACE)));
        let Err(error) = self.prepare_all(signal).await else { return Ok(()) };
        let failed_check = self.working.take();
        self.checked_at.replace(Some(rt::date::now_iso()));
        if let Some(reason) = signal.reason() {
            self.set_phase(Phase::NeedsSetup, Some(&format!("Preparing the {} was cancelled.", Self::PLACE)));
            return Err(if is_device_error(&reason) { reason } else { error });
        }
        let known = is_device_error(&error);
        let message = if known { error.message().to_owned() } else { format!("Preparing {} failed: {}", self.deps.label, error.message()) };
        if let Some(check) = &failed_check {
            self.emit_progress(&failed_step(check, &message));
        }
        self.warn(format!("preparing {} failed: {message}", self.id));
        // What stopped at a check can be fixed (by a fix action or the owner) and tried again.
        self.set_phase(if failed_check.is_some() { Phase::NeedsSetup } else { Phase::Failed }, Some(&message));
        Err(if known { error } else { not_ready(message) })
    }

    /// This host's own steps, then the hub, the agent-device pair and the first sample.
    async fn prepare_all(&self, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running};
        self.prepare_steps(signal).await?;

        self.work_on("hub");
        self.step("hub", "Starting the device hub", Running, 82, None);
        self.set_detail("Starting the device hub…");
        self.exec(&adb_path(&self.layout()?.sdk), &["start-server"], self.limits(None, Self::START_SERVER_MS)).await?;
        self.ensure_hub().await?;
        self.hub_started()?;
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
        self.refresh_status().await?;
        self.sample().await;
        signal.throw_if_aborted()?;
        self.start_timers();
        self.checked_at.replace(Some(rt::date::now_iso()));
        self.set_phase(Phase::Ready, None);
        self.step("ready", "Ready", Done, 100, None);
        Ok(())
    }

    /// The golden snapshot of the first profile, so its first lease boots fast.
    pub(super) async fn prepare_golden(&self, first: DeviceProfile, signal: &AbortSignal) -> rt::Result<Option<BoxGolden>> {
        self.work_on("golden");
        let label = format!("Preparing {} for first use", first.label);
        self.step("golden", &label, DeviceHostProgressState::Running, 60, None);
        let host = self.rc();
        let report: ProgressFn = Rc::new(move |progress| {
            host.emit_progress(&DeviceHostProgress { step: "golden".to_owned(), percent: Some(60.0), ..progress });
        });
        let golden = self.ensure_golden(first, signal, report).await?;
        self.step("golden", &label, DeviceHostProgressState::Done, 80, Some(&golden_detail(golden.as_ref())));
        Ok(golden)
    }

    /// The hub's scrcpy-server jar, pinned (a restored cache may lack it; the hub would fetch it on first stream).
    pub(super) async fn seed_scrcpy_server(&self, signal: &AbortSignal) -> rt::Result<()> {
        let jar = scrcpy_jar_path(&self.layout()?.tools);
        if !self.x.exists(&jar).await?
            && let Err(error) = (self.x.download())(SCRCPY_SERVER.download, jar, DownloadOptions { signal: signal.clone(), on_progress: None }).await
        {
            self.warn(format!("seeding scrcpy-server on {} failed (the hub fetches it on first stream) {}", self.id, error.message()));
        }
        Ok(())
    }

    /// One golden boot of `profile` with `gpu`; `check_render` checks what a hardware mode draws.
    pub(super) async fn make_golden(
        &self,
        profile: &DeviceProfile,
        gpu: &str,
        check_render: Option<CheckRenderFn>,
        signal: &AbortSignal,
        on_progress: ProgressFn,
    ) -> rt::Result<()> {
        let layout = self.layout()?;
        let device_density = read_avd_marker(&layout.avd, &profile.id, Some(&*self.x)).await.and_then(|marker| marker.device_density);
        let (reserving, tracking, untracking, id) = (self.rc(), self.rc(), self.rc(), profile.id.clone());
        let deps = GoldenDeps {
            exec: self.x.exec(),
            sdk: layout.sdk.clone(),
            avd_home: layout.avd.clone(),
            logs: layout.logs.clone(),
            env: self.launch_env(gpu),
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
            boot_timeout_ms: Some(Self::GOLDEN_BOOT_MS),
            density: Some(avd_hardware(profile).density as f64),
            cutout_density: device_density.filter(|density| *density != 0.0),
            check_render,
        };
        create_golden_snapshot(profile, &deps, signal, on_progress).await
    }

    /// Records the golden snapshot just made with `gpu` beside its AVD.
    pub(super) async fn write_golden_marker(&self, profile: &DeviceProfile, gpu: &str, emulator_revision: Option<&str>) -> rt::Result<BoxGolden> {
        let abi = profile_abi(profile);
        let marker = BoxGoldenMarker {
            snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(),
            gpu: gpu.to_owned(),
            config_hash: profile_hash(profile),
            emulator_revision: emulator_revision.map(str::to_owned),
            created_at: rt::date::now_iso(),
            source: None,
            abi: (abi != AndroidAbi::X86_64).then_some(abi),
        };
        let path = posix::join(&[&avd_dir(&self.layout()?.avd, &profile.id), BOX_GOLDEN_MARKER]);
        self.x.write_text(&path, &format!("{}\n", json::stringify(&marker)), None).await?;
        Ok(BoxGolden { snapshot: marker.snapshot, gpu: marker.gpu, source: BoxGoldenSource::Built })
    }

    pub(super) async fn read_tool_versions(&self) -> rt::Result<()> {
        let versions = installed_tool_versions(&self.x, &self.layout()?.tools).await?;
        self.tool_versions.replace(Some(versions));
        Ok(())
    }

    pub(super) fn tools_current(&self) -> bool {
        tools_current(self.tool_versions.borrow().as_ref())
    }

    pub(super) async fn emulator_revision(&self) -> rt::Result<Option<String>> {
        package_revision(&self.layout()?.sdk, "emulator", Some(&*self.x)).await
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
            node_path: self.node_path(),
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
            node_path: self.node_path(),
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
    pub(super) async fn reattach(&self) -> rt::Result<()> {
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

    // Devices

    async fn boot_now(&self, request: DeviceBootRequest, signal: AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        let report = on_progress.clone();
        let progress: LaunchProgress = Rc::new(move |step, label| {
            if let Some(report) = &report {
                report(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        });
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
        let golden = match self.ensure_golden(profile.clone(), &signal, preparing_device(&on_progress)).await {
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
        let started = self.launch_lease(&profile, golden, &request.lease_id, &signal, &progress).await;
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
    pub(super) async fn launch(
        &self,
        profile: &DeviceProfile,
        lease_id: &str,
        how: EmulatorLaunch,
        signal: &AbortSignal,
        progress: &LaunchProgress,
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
            for path in self.log_files(&log_path) {
                self.x.remove(&path).await?;
            }
            let options = SpawnEmulatorOptions {
                sdk: layout.sdk.clone(),
                env: self.launch_env(how.gpu.as_deref().unwrap_or_default()),
                kvm: self.kvm_mode(),
                launch: EmulatorLaunch { avd: avd_name(&profile.id), console_port: ports.console_port, grpc_port: ports.grpc_port, ..how },
                log_path: log_path.clone(),
                executor: Some(self.x.clone()),
            };
            let pgid = spawn_emulator(options).await?.pgid;
            launched.set(Some(pgid));
            let pid = started_qemu(&*self.x, pgid, Self::PID_POLL_MS, &log_path, signal).await?;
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
            let (host, log) = (self.rc(), log_path.clone());
            wait_for_boot_completed(BootWaitDeps {
                exec: self.x.exec(),
                adb: adb_path(&layout.sdk),
                env: env.clone(),
                serial: serial.clone(),
                alive: still_ours(&self.x, pid, &marker, start_ticks),
                failed: Some(Rc::new(move || {
                    let (host, log) = (host.clone(), log.clone());
                    Box::pin(async move { Ok(emulator_log_failure(&host.emulator_log(&log).await?)) })
                })),
                signal: signal.clone(),
                timeout_ms: Self::BOOT_MS,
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

    // Internals

    pub(super) fn rc(&self) -> Rc<Self> {
        // `new` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    /// The machine's link, up or down; fails before it ever connected.
    pub(super) fn link(&self) -> rt::Result<Rc<dyn BoxConnection>> {
        link_fn(&self.deps)()
    }

    pub(super) fn layout(&self) -> rt::Result<Rc<AndroidLayout>> {
        self.layout.borrow().clone().ok_or_else(|| not_ready(format!("{} is not prepared yet.", self.deps.label)))
    }

    /// The tools' environment; set together with the layout.
    pub(super) fn env(&self) -> Env {
        self.env.borrow().clone().unwrap_or_default()
    }

    /// Options of a command with the tools' environment.
    pub(super) fn limits(&self, signal: Option<&AbortSignal>, timeout_ms: i64) -> ExecOptions {
        ExecOptions { env: self.env.borrow().clone(), signal: signal.cloned(), timeout_ms: Some(timeout_ms), ..Default::default() }
    }

    pub(super) async fn exec(&self, command: &str, args: &[&str], options: ExecOptions) -> rt::Result<ExecResult> {
        (self.x.exec())(command.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect(), options).await
    }

    pub(super) fn warn(&self, what: String) {
        self.deps.logger.warn(&format!("[devices] {what}"));
    }

    pub(super) fn work_on(&self, check: &str) {
        self.working.replace(Some(check.to_owned()));
    }

    pub(super) fn profiles(&self) -> Vec<DeviceProfile> {
        android_profiles(&(self.deps.settings)()).map(|profile| self.host_profile(profile)).collect()
    }

    pub(super) fn instances_of(&self, profile_id: &str) -> usize {
        self.emulators.borrow().values().filter(|record| record.profile == profile_id).count()
    }

    pub(super) fn leased_count(&self) -> i64 {
        self.emulators.borrow().values().filter(|record| record.lease_id.is_some() && !record.golden).count() as i64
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
            let state = self.host_state();
            let why = state.detail.unwrap_or_else(|| state.status.as_str().to_owned());
            return refuse(Code::PlatformNotReady, format!("{} is not ready yet ({why}).", self.deps.label));
        }
        Ok(())
    }

    /// A lease's slot is free (checked again under the port queue: [`Self::reserve_ports`]).
    fn require_room(&self) -> rt::Result<()> {
        let (total, leased) = (self.capacity_total(), self.leased_count());
        if leased + self.reserved.borrow().len() as i64 >= total {
            let limit = self.capacity_limit(total);
            let message = format!("{} runs {leased} of at most {limit}. Release a device first.", self.deps.label);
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
    pub(super) fn persist_state(&self) -> Promise<()> {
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

    fn start_timers(&self) {
        if !self.timers.borrow().is_empty() {
            return;
        }
        let (sampling, checking) = (self.this.clone(), self.this.clone());
        let sample = set_interval(Self::SAMPLE_MS, move || {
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

    pub(super) async fn sample(&self) {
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

    pub(super) fn set_detail(&self, detail: &str) {
        self.detail.replace(Some(detail.to_owned()));
        self.emit_change();
    }

    pub(super) fn step(&self, step: &str, label: &str, state: DeviceHostProgressState, percent: i64, detail: Option<&str>) {
        let progress = DeviceHostProgress::new(step, label, state);
        self.emit_progress(&DeviceHostProgress { percent: Some(percent as f64), detail: detail.map(str::to_owned), ..progress });
    }

    /// Reports each output line of a running step.
    pub(super) fn line_reporter(&self, step: &'static str, label: &'static str) -> Rc<dyn Fn(&str)> {
        let host = self.rc();
        Rc::new(move |line| {
            let running = DeviceHostProgress::new(step, label, DeviceHostProgressState::Running);
            host.emit_progress(&DeviceHostProgress { log_line: Some(line.to_owned()), ..running });
        })
    }

    pub(super) fn emit_progress(&self, progress: &DeviceHostProgress) {
        let listeners = self.progress_listeners.borrow().clone();
        for listener in listeners {
            listener(progress.clone());
        }
    }
}
#[async_trait(?Send)]
impl<K: 'static> DeviceHost for BoxAndroidHostBase<K>
where
    Self: BoxAndroidHostHooks,
{
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        self.host_kind()
    }
    fn label(&self) -> &str {
        &self.deps.label
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Android]
    }
    fn state(&self) -> DeviceHostState {
        self.host_state()
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks();
        let ready = checks.iter().all(|check| check.state == DeviceReadinessState::Ok);
        DeviceHostReadiness { ready, checks, checked_at: self.checked_at.borrow().clone() }
    }
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        self.refresh_host(signal).await;
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        self.host_capacity()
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
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        self.host_pool()
    }
    fn cache_state(&self) -> Option<DeviceHostCacheState> {
        self.host_cache_state()
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else {
            let hint = if self.host_kind() == DeviceHostKind::Byo { ": start orq-agent on it" } else { "" };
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
        BoxAndroidHostBase::agent_device_command(self).ok()
    }
    fn agent_device_command_error(&self) -> Option<rt::Error> {
        BoxAndroidHostBase::agent_device_command(self).err()
    }
    fn problems(&self) -> Vec<MachineProblem> {
        self.host_problems()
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
        self.destroy_host().await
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

pub(super) fn golden_detail(golden: Option<&BoxGolden>) -> String {
    let Some(golden) = golden else { return "Later".to_owned() };
    let made = if golden.source == BoxGoldenSource::Cache { "From the cache" } else { "Made here" };
    format!("{made} (GPU {})", golden.gpu)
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

/// The machine's link, or that it never connected.
pub(super) fn link_fn(deps: &BoxAndroidHostBaseDeps) -> BoxLinkFn {
    let (connection, label) = (deps.connection.clone(), deps.label.clone());
    Rc::new(move || connection().ok_or_else(|| Error::new(format!("{label} has never connected"))))
}
