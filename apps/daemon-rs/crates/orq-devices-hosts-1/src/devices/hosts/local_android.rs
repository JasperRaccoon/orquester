//! Port of apps/daemon/src/devices/hosts/local-android.ts: the local Android host, Android emulators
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
use super::android_common::{
    golden_record, helper_apks, not_prepared, not_started, preparing_device, running_device, safe_file_name, shutdown_device,
};
use async_trait::async_trait;
use futures::try_join;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    ANDROID_SYSTEM_IMAGE, DeviceCapacity, DeviceCapacityBasis, DeviceHostAccel, DeviceHostKind, DeviceHostReadiness, DeviceHostStatus, DeviceHostStreamInfo,
    DevicePlatform, DeviceProfile, DeviceReadinessCheck, DeviceReadinessState, DeviceStreamInfo, DeviceStreamKind, DeviceSummary, DevicesSettings,
    LOCAL_DEVICE_HOST_ID, LOCAL_DEVICE_HOST_LABEL, device_key, device_profile,
};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::android::agent_device_daemon::{AgentDeviceDaemon, AgentDeviceDaemonDeps};
use orq_devices_1::devices::android::avd_config::{avd_hardware, avd_name, avd_screen};
use orq_devices_1::devices::android::capacity::{CapacityInput, LocalCapacity, local_capacity};
use orq_devices_1::devices::android::emulator::{
    BootWaitDeps, EmulatorLaunch, EmulatorStop, KvmMode, ProcessMarker, SpawnEmulatorOptions, StopEmulatorDeps, allocate_emulator_ports, find_qemu_pid,
    serial_of, signal_launcher, spawn_emulator, stop_emulator, verify_emulator, wait_for_boot_completed,
};
use orq_devices_1::devices::android::env::{AndroidLayout, appdir_marker};
use orq_devices_1::devices::android::exec::{ExecFn, ExecOptions, ExecResult, exec_file_fn, last_line};
use orq_devices_1::devices::android::executor::local_executor;
use orq_devices_1::devices::android::golden::{GoldenBootRecord, GoldenDeps, LEASE_BOOT_SCRIPT, ReservedPorts, create_golden_snapshot};
use orq_devices_1::devices::android::hub::{HUB_LAUNCHER, HubDeps, HubStatus, HubSupervisor};
use orq_devices_1::devices::android::procs::{
    ProcSource, delay, is_process_alive, list_proc_stats, process_matches, read_mem_available, signal_group, wait_for_exit,
};
use orq_devices_1::devices::android::readiness::{
    AvdProbe, FfmpegProbe, KvmProbe, ReadinessProbe, SdkPackagesProbe, ToolProbe, evaluate_readiness, ffmpeg_has_libx264, fix_actions, group_members,
};
use orq_devices_1::devices::android::state::{
    EmulatorRecord, HostStateFile, HubRecord, ReattachHub, empty_host_state, plan_reattach, read_host_state, write_host_state,
};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric as Code, refuse, released_while_booting, unavailable};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostFactory, DeviceHostFactoryContext,
    DeviceHostFactoryStopOptions, DeviceHostProgress, DeviceHostProgressState, DeviceHostState, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions,
    DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::android_sdk::{adb_path, clear_golden, golden_ready, read_avd_marker, write_golden_marker};
use orq_devices_2::devices::toolchain::{DEVICE_TOOL_NAMES, DeviceToolName, EnsureAvdOptions, LocalDeviceToolchain};
use orq_root_1::keyed_queue::KeyedQueue;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::crypto::random_uuid;
use rt::events::{Emitter, Subscription};
use rt::fs::{self, MkdirOptions, RmOptions, WriteStreamOptions, create_write_stream};
use rt::json::{Map, Value};
use rt::path::{basename, dirname, join};
use rt::process::{SIGKILL, SIGTERM};
use rt::stream::{PipelineOptions, Readable, pipeline_with};
use rt::time::{Timer, now_ms, set_interval, set_timeout};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, num, str16};
use std::cell::{Cell, RefCell};
use std::future::Future;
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
}
impl LocalAndroidHostDeps {
    /// The daemon's: every seam at its default.
    pub fn new(toolchain: Rc<dyn LocalDeviceToolchain>, logger: Rc<dyn Logger>) -> Self {
        Self { toolchain, logger, exec: None, probe_kvm: None }
    }
}

const BOOT_TIMEOUT_MS: i64 = 5 * 60_000;
/// How long a teardown waits for boots in flight (they are aborted first) before stopping everything anyway.
const TEARDOWN_BOOT_WAIT_MS: i64 = 2 * 60_000;
const SAMPLE_MS: i64 = 15_000;
const AGENT_DEVICE_CHECK_MS: i64 = 30_000;
const UPLOAD_MAX_AGE_MS: i64 = 24 * 60 * 60_000;
const RECORD_UNREAD: &str = "The record of the emulators running on this machine cannot be read; Orquester keeps trying.";

/// How this process can open /dev/kvm (directly, or through `sg kvm`). Absent: `exec_file`, and `$USER`.
pub async fn probe_kvm_access(exec: Option<&ExecFn>, user: Option<&str>) -> rt::Result<KvmProbe> {
    let opened = async { fs::open("/dev/kvm", "r+").await?.close().await };
    match opened.await {
        Ok(()) => return Ok(KvmProbe::Direct),
        Err(error) if error.code() == Some("ENOENT") => return Ok(KvmProbe::Missing),
        Err(_) => {}
    }
    let user = user.map_or_else(|| rt::env::get("USER").unwrap_or_default(), str::to_owned);
    let listed = group_members(&fs::read_file_to_string("/etc/group").await.unwrap_or_default(), "kvm").contains(&user);
    if listed {
        let args = ["kvm", "-c", "test -r /dev/kvm -a -w /dev/kvm"].map(str::to_owned).into();
        let options = ExecOptions { timeout_ms: Some(10_000), ..Default::default() };
        let via_sg = exec.cloned().unwrap_or_else(exec_file_fn)("sg".to_owned(), args, options).await?;
        if via_sg.exit_code == 0 {
            return Ok(KvmProbe::Sg);
        }
    }
    let or = |fallback: &'static str| if user.is_empty() { fallback } else { &user };
    let detail = if listed {
        "/dev/kvm is not usable even through the kvm group. Check its permissions (ls -l /dev/kvm).".to_owned()
    } else {
        format!(
            "The Orquester user ({}) cannot open /dev/kvm: add it to the kvm group (usermod -aG kvm {}) and restart Orquester (SupplementaryGroups=kvm).",
            or("unknown"),
            or("<user>")
        )
    };
    Ok(KvmProbe::Denied { detail })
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

fn placeholder_checks(profiles: &[String]) -> Vec<DeviceReadinessCheck> {
    let pending = |id: String, label: String, fix_action_id: Option<String>| DeviceReadinessCheck {
        id,
        label,
        state: DeviceReadinessState::Missing,
        detail: Some("Not checked yet".to_owned()),
        fix_action_id,
    };
    let fixed = [
        ("kvm", "Hardware virtualization (/dev/kvm)", None),
        ("node", "Node.js 22 or newer", None),
        ("ffmpeg", "ffmpeg with libx264", None),
        ("android-sdk", "Android SDK (platform-tools, emulator)", Some(fix_actions::SDK)),
        ("system-image", "Android 15 system image", Some(fix_actions::SYSTEM_IMAGE)),
    ];
    let avds = profiles.iter().map(|profile| {
        let label = device_profile(profile).map_or(profile, |known| &known.label);
        pending(format!("avd:{profile}"), format!("Emulator for {label}"), Some(fix_actions::avd(profile)))
    });
    let tools = DEVICE_TOOL_NAMES.iter().map(|name| pending(format!("tool:{name}"), name.to_string(), Some(fix_actions::tool(name.as_str()))));
    let fixed = fixed.into_iter().map(|(id, label, fix)| pending(id.to_owned(), label.to_owned(), fix.map(str::to_owned)));
    fixed.chain(avds).chain(tools).collect()
}

/// A failed check's own words, else its state.
fn check_detail(check: &DeviceReadinessCheck) -> &str {
    check.detail.as_deref().unwrap_or(check.state.as_str())
}

fn android_profiles(settings: &DevicesSettings) -> Vec<String> {
    let android = |id: &&String| device_profile(id).is_some_and(|profile| profile.platform == DevicePlatform::Android);
    settings.android.profiles.iter().filter(android).cloned().collect()
}

fn require_profile(id: &str) -> rt::Result<&'static DeviceProfile> {
    match device_profile(id).filter(|profile| profile.platform == DevicePlatform::Android) {
        Some(profile) => Ok(profile),
        None => refuse(Code::InvalidArgument, format!("{id} is not an Android profile.")),
    }
}

/// What one install step does ([`Step`]).
#[derive(Clone, Copy)]
enum StepWork {
    Tool(DeviceToolName),
    AndroidSdk,
    SystemImage,
    Avd(&'static DeviceProfile),
    Snapshot(&'static DeviceProfile),
}
/// One install step of a setup.
struct Step {
    id: String,
    label: String,
    weight: i64,
    work: StepWork,
}

/// The install steps for a set of fix actions, in dependency order.
fn plan_steps(actions: &IndexSet<String>) -> rt::Result<Vec<Step>> {
    let mut steps = Vec::new();
    let mut add = |id: String, label: String, weight: i64, work: StepWork| steps.push(Step { id, label, weight, work });
    for name in DEVICE_TOOL_NAMES {
        if actions.contains(&fix_actions::tool(name.as_str())) {
            add(format!("tool:{name}"), format!("Installing {name}"), 5, StepWork::Tool(*name));
        }
    }
    if actions.contains(fix_actions::SDK) {
        add("android-sdk".to_owned(), "Installing the Android SDK".to_owned(), 20, StepWork::AndroidSdk);
    }
    if actions.contains(fix_actions::SYSTEM_IMAGE) {
        add("system-image".to_owned(), "Downloading the Android 15 system image".to_owned(), 40, StepWork::SystemImage);
    }
    for id in actions.iter().filter_map(|action| action.strip_prefix("create-avd:")) {
        let profile = require_profile(id)?;
        add(format!("avd:{id}"), format!("Creating the {} emulator", profile.label), 2, StepWork::Avd(profile));
    }
    for id in actions.iter().filter_map(|action| action.strip_prefix("create-snapshot:")) {
        let profile = require_profile(id)?;
        add(format!("snapshot:{id}"), format!("Preparing {} for first use", profile.label), 30, StepWork::Snapshot(profile));
    }
    Ok(steps)
}

fn needs_java(actions: &IndexSet<String>) -> bool {
    actions.iter().any(|action| action == fix_actions::SDK || action == fix_actions::SYSTEM_IMAGE || action.starts_with("create-avd:"))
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
    reserved: Rc<RefCell<IndexSet<i64>>>,
    profile_queue: KeyedQueue,
    hub_record: RefCell<Option<HubRecord>>,
    /// `hub.json` could not be read: what it records may run, so until it is read nothing is started, stopped or written over it.
    record_unread: Cell<bool>,
    /// The reattach under way after `record_unread`.
    reattaching: RefCell<Option<Promise<()>>>,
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
        let ctx = ctx.into();
        let exec = deps.exec.clone().unwrap_or_else(exec_file_fn);
        let node_path = rt::process::node_path();
        let (env, layout) = (deps.toolchain.env().clone(), deps.toolchain.layout().clone());
        let marker = appdir_marker(&layout);
        let checks = placeholder_checks(&android_profiles(&(ctx.settings)()));
        let tools = deps.toolchain.clone();
        let entry = |name: DeviceToolName| -> Rc<dyn Fn() -> Option<String>> {
            let toolchain = tools.clone();
            Rc::new(move || toolchain.tool_entry(name))
        };
        Rc::new_cyclic(|this: &Weak<Self>| {
            let (persisting, changing) = (this.clone(), this.clone());
            let hub = HubSupervisor::new(HubDeps {
                node_path: node_path.clone(),
                cli: entry(DeviceToolName::ExpoDeviceHub),
                env: env.clone(),
                hub_state_dir: layout.hub_state.clone(),
                log_path: join(&[&layout.logs, "hub.log"]),
                marker: marker.clone(),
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
                        host.changed();
                    }
                }),
                logger: deps.logger.clone(),
                executor: None,
                launcher: None,
                endpoint: None,
            });
            let agent_device = AgentDeviceDaemon::new(AgentDeviceDaemonDeps {
                exec: exec.clone(),
                node_path: node_path.clone(),
                entry: entry(DeviceToolName::AgentDevice),
                env,
                state_dir: layout.agent_device_state.clone(),
                config_path: layout.agent_device_config.clone(),
                logger: deps.logger.clone(),
                executor: None,
                endpoint: None,
            });
            Self {
                this: this.clone(),
                deps,
                ctx,
                events: Emitter::new(),
                exec,
                marker,
                node_path,
                hub,
                agent_device,
                emulators: RefCell::default(),
                viewers: RefCell::default(),
                reserved: Rc::default(),
                profile_queue: KeyedQueue::default(),
                hub_record: RefCell::default(),
                record_unread: Cell::new(false),
                reattaching: RefCell::default(),
                state_extra: RefCell::default(),
                state_writes: RefCell::new(Promise::resolved(())),
                checks: RefCell::new(checks),
                checked_at: RefCell::default(),
                kvm: Cell::new(None),
                installing: Cell::new(false),
                services_starting: RefCell::default(),
                mem_available: Cell::new(None),
                disk_free: Cell::new(None),
                sampled_at: RefCell::default(),
                timers: RefCell::default(),
                disposed: Cell::new(false),
                tearing_down: Cell::new(false),
                in_flight: RefCell::default(),
                threads: rt::os::available_parallelism(),
            }
        })
    }

    /// Reattach to what a previous daemon left running and reap the rest. Fast (no installs). A failed read of the record is an error;
    /// [`Self::reattach_pending`] tries it again.
    pub async fn reattach(self: &Rc<Self>) -> rt::Result<()> {
        let layout = self.layout();
        let _ = fs::mkdir(&layout.devices, MkdirOptions::RECURSIVE.mode(0o700)).await;
        self.record_unread.set(true);
        let state = read_host_state(&layout.state_file).await?;
        self.state_extra.replace(state.extra.clone());
        let mut ours: IndexSet<i64> = IndexSet::new();
        for emulator in &state.emulators {
            // A check that got no answer says nothing about the process: it stays, and the next sample (or hub start) asks again.
            if verify_emulator(&*local_executor(), emulator.pid, &self.marker, emulator.start_ticks).await.is_ok_and(|stat| stat.is_none()) {
                continue;
            }
            ours.insert(emulator.pid);
        }
        if let Some(hub) = &state.hub
            && process_matches(hub.pid, &self.marker, &[&HUB_LAUNCHER], None).await.unwrap_or(true)
        {
            ours.insert(hub.pid);
        }
        let live: IndexSet<String> = (self.ctx.active_leases)(LOCAL_DEVICE_HOST_ID).into_iter().map(|lease| lease.id).collect();
        let plan = plan_reattach(&state, &ours, &live);
        // One to stop stays recorded until it is stopped.
        for emulator in plan.reap.iter().chain(&plan.keep) {
            self.emulators.borrow_mut().insert(emulator.serial.clone(), emulator.clone());
        }
        self.record_unread.set(false);
        if !plan.keep.is_empty() {
            self.deps.logger.info(&format!("[devices] reattached to {} running emulator(s)", plan.keep.len()));
        }
        if let Some(hub) = &state.hub
            && plan.hub == ReattachHub::Reattach
            && !self.hub.attach(hub.clone()).await.unwrap_or(false)
            // Ours but not answering: stop it; the services start a fresh one. One that cannot be stopped stays recorded.
            && let Err(error) = self.hub.stop().await
        {
            self.deps.logger.warn(&format!("[devices] stopping the device hub failed {}", error.message()));
        }
        self.hub_record.replace(state.hub.filter(|_| self.hub.pid().is_some()));
        self.persist_state().await;
        for emulator in &plan.reap {
            self.deps.logger.info(&format!("[devices] stopping {} ({}): no lease holds it after the restart", emulator.serial, emulator.profile));
            let _ = self.stop_record(emulator).await;
        }
        self.reap_strays().await
    }

    /// Reattach when the record could not be read before.
    fn reattach_pending(&self) -> Promise<()> {
        if let Some(reattaching) = &*self.reattaching.borrow() {
            return reattaching.clone();
        }
        if !self.record_unread.get() {
            return Promise::resolved(());
        }
        let host = self.rc();
        let reattaching = rt::spawn(async move {
            // The promise below is in place by the time this ends.
            rt::promise::after_microtasks(1).await;
            if let Err(error) = host.reattach().await {
                host.deps.logger.warn(&format!("[devices] reattaching to running emulators failed {}", error.message()));
            }
            host.reattaching.replace(None);
        });
        self.reattaching.replace(Some(reattaching.clone()));
        reattaching
    }
    async fn require_record(&self) -> rt::Result<()> {
        self.reattach_pending().await;
        if self.record_unread.get() {
            return refuse(Code::Unavailable, RECORD_UNREAD);
        }
        Ok(())
    }

    /// Probe, then start the hub and agent-device when everything is installed (not awaited by the factory).
    pub async fn start(self: &Rc<Self>) -> rt::Result<()> {
        let every = |ms: i64, run: fn(Rc<Self>)| {
            let host = self.this.clone();
            let tick = move || {
                if let Some(host) = host.upgrade() {
                    run(host);
                }
            };
            set_interval(ms, tick).unref()
        };
        self.timers.borrow_mut().extend([
            every(SAMPLE_MS, |host| rt::spawn(async move { host.sample().await }).detach()),
            every(AGENT_DEVICE_CHECK_MS, |host| {
                rt::spawn(async move { host.check_agent_device().await }).detach();
            }),
        ]);
        self.sample().await;
        let _ = self.prune_uploads().await;
        let readiness = self.probe_readiness().await?;
        if readiness.ready
            && let Err(error) = self.start_services(None).await
        {
            self.deps.logger.warn(&format!("[devices] the local device services did not start {}", error.message()));
        }
        Ok(())
    }

    /// Android (or the plugin) was switched off: no new boot starts; boots in flight finish or fail (bounded); then every emulator,
    /// the hub, the agent-device daemon and the adb server stop.
    pub async fn teardown(self: &Rc<Self>) -> rt::Result<()> {
        self.tearing_down.set(true);
        let in_flight = self.in_flight.borrow().clone();
        if !in_flight.is_empty() {
            let waited = Deferred::new();
            let expired = waited.clone();
            let timer = set_timeout(TEARDOWN_BOOT_WAIT_MS, move || {
                expired.resolve(());
            });
            let settled = rt::spawn(async move {
                rt::promise::all_settled(in_flight).await;
            });
            rt::promise::race([settled, waited.promise()]).await;
            timer.clear();
        }
        self.reattach_pending().await;
        let records: Vec<EmulatorRecord> = self.emulators.borrow().values().cloned().collect();
        for record in &records {
            if let Err(error) = self.stop_record(record).await {
                self.deps.logger.warn(&format!("[devices] stopping {} failed {}", record.serial, error.message()));
            }
        }
        self.disposed.set(true);
        self.clear_timers();
        // A start still in flight (the host was just added) would start the hub or agent-device after the stops below.
        let starting = self.services_starting.borrow().clone();
        if let Some(starting) = starting {
            let _ = starting.await;
        }
        self.stop_services(self.agent_device.stop()).await;
        self.close_state().await;
        Ok(())
    }

    /// Settings → Devices changed: probes again, in the background.
    pub fn settings_changed(self: &Rc<Self>) {
        let host = self.clone();
        rt::spawn(async move { host.probe_readiness().await.map(drop) }).detach();
    }

    /// The pinned agent-device CLI under the daemon's node, with this host's private environment (no secrets: the token is in
    /// `--config`); refused until it is installed. The [`DeviceHost`] methods split the answer: `agent_device_command`, and the
    /// refusal in `agent_device_command_error`.
    pub fn agent_device_command(&self) -> rt::Result<AgentDeviceCommand> {
        let Some(entry) = self.deps.toolchain.tool_entry(DeviceToolName::AgentDevice) else {
            return refuse(Code::Unavailable, "agent-device is not installed on this machine yet. Ask the owner to set devices up in Settings → Devices.");
        };
        Ok(AgentDeviceCommand { command: self.node_path.clone(), args: vec![entry], env: self.env().clone() })
    }

    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().expect("the host is only used through its Rc")
    }
    fn layout(&self) -> &AndroidLayout {
        self.deps.toolchain.layout()
    }
    fn env(&self) -> &Env {
        self.deps.toolchain.env()
    }
    fn adb(&self) -> String {
        adb_path(&self.layout().sdk)
    }
    async fn run_adb(&self, args: &[&str], timeout_ms: i64) -> rt::Result<ExecResult> {
        let options = ExecOptions { env: Some(self.env().clone()), timeout_ms: Some(timeout_ms), ..Default::default() };
        (self.exec)(self.adb(), args.iter().map(|arg| (*arg).to_owned()).collect(), options).await
    }

    // Lifecycle

    fn clear_timers(&self) {
        for timer in self.timers.take() {
            timer.clear();
        }
    }
    /// The hub, the agent-device daemon (by `stop_agent_device`) and the adb server.
    async fn stop_services(&self, stop_agent_device: impl Future<Output = rt::Result<()>>) {
        let _ = self.hub.stop().await;
        let _ = stop_agent_device.await;
        let _ = self.run_adb(&["kill-server"], 10_000).await;
    }
    async fn close_state(&self) {
        let writes = self.state_writes.borrow().clone();
        writes.await;
        self.events.remove_all();
    }

    // Status and readiness

    async fn probe_readiness(&self) -> rt::Result<DeviceHostReadiness> {
        let probe = self.probe().await?;
        self.checks.replace(evaluate_readiness(&probe));
        self.checked_at.replace(Some(rt::date::now_iso()));
        self.changed();
        Ok(self.readiness())
    }

    async fn probe(&self) -> rt::Result<ReadinessProbe> {
        let profiles = android_profiles(&(self.ctx.settings)());
        let run = |command: &str, args: &[&str]| {
            let options = ExecOptions { env: Some(self.env().clone()), timeout_ms: Some(15_000), ..Default::default() };
            rt::spawn((self.exec)(command.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect(), options))
        };
        let kvm = match &self.deps.probe_kvm {
            Some(probe) => rt::spawn(probe()),
            None => {
                let (exec, user) = (self.exec.clone(), self.env().get("USER").cloned());
                rt::spawn(async move { probe_kvm_access(Some(&exec), user.as_deref()).await })
            }
        };
        let (ffmpeg, java) = (run("ffmpeg", &["-hide_banner", "-encoders"]), run("java", &["-version"]));
        let toolchain = self.deps.toolchain.clone();
        let status = rt::spawn(async move { toolchain.android_status(&profiles).await });
        let toolchain = self.deps.toolchain.clone();
        let tools = rt::spawn(async move { toolchain.tools().await });
        let (kvm, ffmpeg, java, status, tools) = try_join!(kvm, ffmpeg, java, status, tools)?;
        self.kvm.set(match kvm {
            KvmProbe::Direct => Some(KvmMode::Direct),
            KvmProbe::Sg => Some(KvmMode::Sg),
            _ => None,
        });
        let installed = |id: &str| status.packages.iter().find(|entry| entry.id == id).is_some_and(|entry| entry.installed);
        Ok(ReadinessProbe {
            kvm,
            node_version: rt::process::node_version(),
            ffmpeg: match ffmpeg.exit_code {
                -1 => FfmpegProbe::Missing,
                _ if ffmpeg_has_libx264(&ffmpeg.stdout) => FfmpegProbe::Libx264,
                _ => FfmpegProbe::NoLibx264,
            },
            java: java.exit_code == 0,
            packages: SdkPackagesProbe {
                cmdline_tools: installed("cmdline-tools"),
                platform_tools: installed("platform-tools"),
                emulator: installed("emulator"),
                system_image: installed(ANDROID_SYSTEM_IMAGE),
            },
            avds: status
                .avds
                .into_iter()
                .map(|avd| AvdProbe {
                    label: device_profile(&avd.profile).map_or(&avd.profile, |profile| &profile.label).clone(),
                    profile: avd.profile,
                    created: avd.status.created,
                    snapshot: avd.status.snapshot,
                    outdated: avd.status.outdated,
                })
                .collect(),
            tools: tools.into_iter().map(|tool| ToolProbe { name: tool.name.to_string(), version: tool.version, installed: tool.installed }).collect(),
            system_image: None,
        })
    }

    fn capacity_numbers(&self) -> LocalCapacity {
        local_capacity(&CapacityInput {
            max_local_devices: (self.ctx.settings)().android.max_local_devices,
            mem_available_bytes: self.mem_available.get(),
            running: self.live().len() as i64,
            threads: self.threads,
            ..Default::default()
        })
    }

    /// The emulators but those that only wait to be stopped.
    fn live(&self) -> Vec<EmulatorRecord> {
        self.emulators.borrow().values().filter(|record| !record.stopping).cloned().collect()
    }

    fn leased_count(&self) -> i64 {
        self.live().iter().filter(|record| record.lease_id.is_some()).count() as i64
    }

    /// Refuses when a lease's boot would overrun the capacity.
    fn require_slot(&self) -> rt::Result<()> {
        let (total, leased) = (self.capacity_numbers().total, self.leased_count());
        if leased + self.reserved.borrow().len() as i64 >= total {
            return refuse(Code::DeviceCapacity, format!("This machine runs {leased} of at most {total} emulators now. Release a device first."));
        }
        Ok(())
    }

    async fn sample(&self) {
        if self.record_unread.get() {
            self.reattach_pending().await;
            if !self.record_unread.get() && self.readiness().ready {
                let host = self.rc();
                rt::spawn(async move {
                    if let Err(error) = host.start_services(None).await {
                        host.deps.logger.warn(&format!("[devices] the local device services did not start {}", error.message()));
                    }
                })
                .detach();
            }
        }
        if let Err(error) = self.drop_dead().await {
            self.deps.logger.warn(&format!("[devices] checking the running emulators failed {}", error.message()));
        }
        let before = self.capacity_numbers().total;
        self.mem_available.set(read_mem_available().await);
        if let Ok(disk) = fs::statfs(&self.layout().devices).await {
            self.disk_free.set(Some(disk.bavail * disk.bsize));
        }
        self.sampled_at.replace(Some(rt::date::now_iso()));
        if self.capacity_numbers().total != before {
            self.changed();
        }
    }

    /// An emulator that died by itself frees its slot, and its lease becomes lost: `list_devices` no longer has it. One whose stop failed is
    /// stopped again.
    async fn drop_dead(&self) -> rt::Result<()> {
        // A golden boot watches its own process.
        let records: Vec<EmulatorRecord> = self.emulators.borrow().values().filter(|record| !record.golden || record.stopping).cloned().collect();
        for record in records {
            if record.stopping {
                if let Err(error) = self.stop_record(&record).await {
                    self.deps.logger.warn(&format!("[devices] stopping {} failed {}", record.serial, error.message()));
                }
                continue;
            }
            let runs = verify_emulator(&*local_executor(), record.pid, &self.marker, record.start_ticks).await?.is_some();
            if runs || self.emulators.borrow().get(&record.serial).is_none_or(|current| current.pid != record.pid) {
                continue;
            }
            self.deps.logger.warn(&format!("[devices] {} ({}) is no longer running (log: {})", record.serial, record.profile, record.log_path));
            self.stop_record(&record).await?;
        }
        Ok(())
    }

    // Setup

    async fn set_up(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<Vec<String>>) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running};
        self.require_record().await?;
        self.probe_readiness().await?;
        let failing = |check: &&DeviceReadinessCheck| check.state != DeviceReadinessState::Ok;
        let missing: Vec<DeviceReadinessCheck> = self.checks.borrow().iter().filter(failing).cloned().collect();
        let fixes = || missing.iter().filter_map(|check| check.fix_action_id.clone()).filter(|fix| !fix.is_empty()).collect();
        let wanted: IndexSet<String> = actions.map_or_else(fixes, |actions| actions.into_iter().collect());
        // Java is the one owner-fixed item the installs themselves need; KVM, Node and ffmpeg only matter at run time, so the installs
        // go ahead and readiness names them at the end.
        if let Some(java) = missing.iter().find(|check| check.id == "java")
            && needs_java(&wanted)
        {
            return refuse(Code::PlatformNotReady, format!("{}: {}", java.label, java.detail.as_deref().unwrap_or("missing")));
        }
        let plan = plan_steps(&wanted)?;
        let total = plan.iter().map(|step| step.weight).sum::<i64>().max(1);
        let percent = |done: i64| Some(num::round(done as f64 / total as f64 * 100.0));
        let mut done = 0;
        for step in &plan {
            signal.throw_if_aborted()?;
            let base = percent(done);
            on_progress(DeviceHostProgress { percent: base, ..DeviceHostProgress::new(&step.id, &step.label, Running) });
            let (report, id, label) = (on_progress.clone(), step.id.clone(), step.label.clone());
            let progress: ProgressFn = Rc::new(move |progress| {
                let label = if progress.label.is_empty() { label.clone() } else { progress.label };
                report(DeviceHostProgress { step: id.clone(), label, percent: base, ..progress });
            });
            self.run_step(step.work, signal, progress).await?;
            done += step.weight;
            on_progress(DeviceHostProgress { percent: percent(done), ..DeviceHostProgress::new(&step.id, &step.label, Done) });
        }
        let readiness = self.probe_readiness().await?;
        if !readiness.ready {
            let left: Vec<String> = readiness.checks.iter().filter(failing).map(|check| format!("{} ({})", check.label, check_detail(check))).collect();
            return refuse(Code::PlatformNotReady, format!("Still missing: {}.", left.join("; ")));
        }
        let hub = |state| DeviceHostProgress::new("start-hub", "Starting the device hub", state);
        on_progress(hub(Running));
        self.installing.set(false);
        self.start_services(Some(signal)).await?;
        on_progress(DeviceHostProgress { percent: Some(100.0), ..hub(Done) });
        Ok(())
    }

    async fn run_step(&self, work: StepWork, signal: &AbortSignal, progress: ProgressFn) -> rt::Result<()> {
        let toolchain = &self.deps.toolchain;
        match work {
            StepWork::Tool(name) => toolchain.ensure_tool(name, signal, Some(progress)).await.map(drop),
            StepWork::AndroidSdk => toolchain.ensure_android_sdk(signal, Some(progress)).await,
            StepWork::SystemImage => toolchain.ensure_system_image(signal, Some(progress)).await,
            StepWork::Avd(profile) => {
                let (host, signal) = (self.rc(), signal.clone());
                let made = async move {
                    let (id, check) = (&profile.id, format!("avd:{}", profile.id));
                    // Asked for an AVD that is fine: a repair, made again from scratch.
                    let repair = host.checks.borrow().iter().find(|entry| entry.id == check).is_some_and(|entry| entry.state == DeviceReadinessState::Ok);
                    if host.instances_of(id) > 0 {
                        if repair {
                            return refuse(Code::DeviceBusy, format!("{} devices are running; release them before repairing its emulator.", profile.label));
                        }
                        return Ok(());
                    }
                    host.deps.toolchain.ensure_avd(id, &signal, EnsureAvdOptions { force: repair }).await
                };
                self.profile_queue.run(&profile.id, made).await
            }
            StepWork::Snapshot(profile) => self.ensure_golden(profile.clone(), signal, progress, true).await,
        }
    }

    /// The hub, then the agent-device daemon (whose failure leaves streaming working).
    fn start_services(&self, signal: Option<&AbortSignal>) -> Promise<rt::Result<()>> {
        if let Some(starting) = &*self.services_starting.borrow() {
            return starting.clone();
        }
        let (host, signal) = (self.rc(), signal.cloned());
        let work = rt::spawn({
            let host = host.clone();
            async move { host.start_services_now(signal).await }
        });
        let starting = rt::spawn(async move {
            let started = work.await;
            // `.finally` never runs on the caller's stack: the promise below is in place by then.
            rt::promise::after_microtasks(1).await;
            host.services_starting.replace(None);
            started
        });
        self.services_starting.replace(Some(starting.clone()));
        starting
    }
    async fn start_services_now(&self, signal: Option<AbortSignal>) -> rt::Result<()> {
        self.require_record().await?;
        fs::mkdir(&self.layout().logs, MkdirOptions::RECURSIVE).await?;
        fs::mkdir(&self.layout().runtime, MkdirOptions::RECURSIVE.mode(0o700)).await?;
        self.changed();
        // Android was switched off meanwhile: nothing more starts (the teardown waits for this).
        if self.tearing_down.get() {
            return Ok(());
        }
        self.hub.start().await?;
        if self.tearing_down.get() {
            return Ok(());
        }
        if let Err(error) = self.agent_device.ensure(signal.as_ref()).await {
            self.deps.logger.warn(&format!("[devices] agent-device did not start {}", error.message()));
        }
        self.changed();
        Ok(())
    }

    async fn check_agent_device(&self) {
        if self.disposed.get() || self.tearing_down.get() || self.hub.status() != HubStatus::Running {
            return;
        }
        if self.agent_device.check().await || self.disposed.get() {
            return;
        }
        let _ = self.agent_device.ensure(None).await;
        self.changed();
    }

    // Golden snapshots

    /// Make the profile's AVD and golden snapshot when missing (the first open of a profile).
    fn ensure_golden(&self, profile: DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn, force: bool) -> Promise<rt::Result<()>> {
        let (host, signal, id) = (self.rc(), signal.clone(), profile.id.clone());
        self.profile_queue.run(&id, async move { host.ensure_golden_now(&profile, &signal, on_progress, force).await })
    }
    async fn ensure_golden_now(self: &Rc<Self>, profile: &DeviceProfile, signal: &AbortSignal, on_progress: ProgressFn, force: bool) -> rt::Result<()> {
        let (toolchain, layout) = (&self.deps.toolchain, self.layout());
        if !toolchain.avd_status(&profile.id).await?.created {
            if self.instances_of(&profile.id) > 0 {
                return Ok(());
            }
            on_progress(DeviceHostProgress::new("prepare-device", format!("Creating the {} emulator", profile.label), DeviceHostProgressState::Running));
            toolchain.ensure_avd(&profile.id, signal, EnsureAvdOptions::default()).await?;
        }
        let revision = toolchain.emulator_revision().await?;
        if !force && golden_ready(&layout.avd, profile, revision.as_deref(), None).await? {
            return Ok(());
        }
        // A snapshot is taken from a writable boot: never while read-only instances of the AVD run.
        if self.instances_of(&profile.id) > 0 {
            if force {
                return refuse(Code::DeviceBusy, format!("{} devices are running; release them before preparing it again.", profile.label));
            }
            return Ok(());
        }
        let kvm = self.require_kvm()?;
        clear_golden(&layout.avd, &profile.id, None).await?;
        let device_density = read_avd_marker(&layout.avd, &profile.id, None).await.and_then(|marker| marker.device_density);
        let (reserving, tracking, untracking, id) = (self.clone(), self.clone(), self.clone(), profile.id.clone());
        let deps = GoldenDeps {
            exec: self.exec.clone(),
            sdk: layout.sdk.clone(),
            avd_home: layout.avd.clone(),
            logs: layout.logs.clone(),
            env: self.env().clone(),
            kvm,
            reserve_ports: Rc::new(move || Box::pin(reserving.reserve_ports(false))),
            track: Rc::new(move |record| {
                let (host, record) = (tracking.clone(), golden_record(record, &id));
                Box::pin(async move {
                    host.emulators.borrow_mut().insert(record.serial.clone(), record);
                    host.persist_state().await;
                    Ok(())
                })
            }),
            untrack: Rc::new(move |serial: String, stopped| {
                let host = untracking.clone();
                Box::pin(async move {
                    if stopped {
                        host.emulators.borrow_mut().shift_remove(&serial);
                    } else if let Some(record) = host.emulators.borrow_mut().get_mut(&serial) {
                        record.stopping = true;
                    }
                    host.persist_state().await;
                    Ok(())
                })
            }),
            helper_apks: match toolchain.tool_entry(DeviceToolName::AgentDevice) {
                Some(entry) => helper_apks(&*local_executor(), &dirname(&dirname(&entry))).await,
                None => Vec::new(),
            },
            marker: self.marker.clone(),
            density: Some(avd_hardware(profile).density as f64),
            cutout_density: device_density.filter(|density| *density != 0.0),
            logger: self.deps.logger.clone(),
            executor: None,
            gpu: None,
            snapshot_name: None,
            boot_timeout_ms: None,
            check_render: None,
        };
        create_golden_snapshot(profile, &deps, signal, on_progress).await?;
        write_golden_marker(&layout.avd, profile, revision.as_deref(), None).await?;
        // The profile's check reads "Ready" now, not "prepared on first use" (a first open makes it).
        self.settings_changed();
        Ok(())
    }

    fn require_kvm(&self) -> rt::Result<KvmMode> {
        match self.kvm.get() {
            Some(kvm) => Ok(kvm),
            None => refuse(Code::PlatformNotReady, "/dev/kvm is not usable; see Settings → Devices."),
        }
    }

    fn instances_of(&self, profile_id: &str) -> usize {
        self.emulators.borrow().values().filter(|record| record.profile == profile_id).count()
    }

    // Devices

    fn tell_viewers(&self) {
        let open = self.viewers.borrow().values().sum();
        self.hub.set_viewers(open);
    }

    async fn boot_now(self: Rc<Self>, request: DeviceBootRequest, signal: AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        let progress = |step: &str, label: String| {
            if let Some(on_progress) = &on_progress {
                on_progress(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        };
        let profile = &request.profile;
        if profile.platform != DevicePlatform::Android {
            return refuse(Code::InvalidArgument, format!("{} is not an Android profile.", profile.label));
        }
        let readiness = self.readiness();
        if !readiness.ready {
            let missing: Vec<&str> =
                readiness.checks.iter().filter(|check| check.state != DeviceReadinessState::Ok).map(|check| check.label.as_str()).collect();
            let message = format!("Android emulators on this machine need setup first: {}. Ask the owner to open Settings → Devices.", missing.join(", "));
            return refuse(Code::PlatformNotReady, message);
        }
        self.require_record().await?;
        if let Some(device_id) = &request.device_id {
            return self.attach_existing(device_id, &request).await;
        }
        if self.hub.status() != HubStatus::Running {
            progress("start-hub", "Starting the device hub".to_owned());
            self.start_services(Some(&signal)).await?;
        }
        self.require_slot()?;
        if !self.deps.toolchain.avd_status(&profile.id).await?.snapshot {
            progress("prepare-device", format!("Preparing {} for first use (about 4 minutes, once)", profile.label));
            if let Err(error) = self.ensure_golden(profile.clone(), &signal, preparing_device(&on_progress), false).await {
                if signal.aborted() {
                    return Err(released_while_booting());
                }
                if error.is::<DeviceError>() {
                    return Err(error);
                }
                // The details (paths, emulator output) go to the daemon log; the agent gets what to do next.
                self.deps.logger.warn(&format!("[devices] preparing {} failed: {}", profile.id, error.message()));
                return Err(not_prepared(profile));
            }
        }
        signal.throw_if_aborted()?;
        progress("start-device", format!("Starting {}", profile.label));
        let reserved = self.reserve_ports(true).await?;
        let ports = reserved.ports;
        let serial = serial_of(ports.console_port);
        let log_path = join(&[&self.layout().logs, &format!("{serial}.log")]);
        let booted: RefCell<Option<EmulatorRecord>> = RefCell::default();
        let launched: Cell<Option<i64>> = Cell::new(None);
        let started: rt::Result<EmulatorRecord> = async {
            fs::rm(&log_path, RmOptions::FORCE).await?;
            let kvm = self.require_kvm()?;
            self.run_adb(&["start-server"], 30_000).await?;
            let launch =
                EmulatorLaunch { avd: avd_name(&profile.id), console_port: ports.console_port, grpc_port: ports.grpc_port, ..Default::default() };
            let options =
                SpawnEmulatorOptions { sdk: self.layout().sdk.clone(), env: self.env().clone(), kvm, launch, log_path: log_path.clone(), executor: None };
            let pgid = spawn_emulator(options).await?.pgid;
            launched.set(Some(pgid));
            let mut found = None;
            for _ in 0..150 {
                found = find_qemu_pid(pgid, None).await?;
                if found.is_some() || !is_process_alive(pgid, None).await? {
                    break;
                }
                delay(200, Some(&signal)).await?;
            }
            let Some(pid) = found else {
                return Err(Error::new(format!("the emulator exited at start: {}", log_tail(&log_path).await)));
            };
            let start_ticks = local_executor().proc_stat(pid).await?.and_then(|stat| stat.start_ticks);
            let record = EmulatorRecord {
                serial: serial.clone(),
                pid,
                pgid: Some(pgid),
                start_ticks,
                console_port: ports.console_port,
                grpc_port: ports.grpc_port,
                profile: profile.id.clone(),
                avd: avd_name(&profile.id),
                lease_id: Some(request.lease_id.clone()),
                golden: false,
                stopping: false,
                started_at: rt::date::now_iso(),
                log_path: log_path.clone(),
            };
            booted.replace(Some(record.clone()));
            self.emulators.borrow_mut().insert(serial.clone(), record.clone());
            reserved.release();
            self.persist_state().await;
            self.changed();
            progress("wait-boot", format!("Waiting for {} to boot", profile.label));
            wait_for_boot_completed(BootWaitDeps {
                exec: self.exec.clone(),
                adb: self.adb(),
                env: self.env().clone(),
                serial: serial.clone(),
                alive: Rc::new(move || Box::pin(is_process_alive(pid, None))),
                failed: None,
                signal: signal.clone(),
                timeout_ms: BOOT_TIMEOUT_MS,
            })
            .await?;
            self.run_adb(&["-s", &serial, "shell", LEASE_BOOT_SCRIPT], 30_000).await?;
            Ok(record)
        }
        .await;
        let error = match started {
            Ok(record) => return Ok(boot_result(&record)),
            Err(error) => error,
        };
        reserved.release();
        if let Some(record) = booted.take() {
            let _ = self.stop_record(&record).await;
        } else if let Some(pgid) = launched.get() {
            let _ = signal_launcher(&*local_executor(), pgid, &self.marker, SIGKILL).await;
        }
        self.changed();
        if signal.aborted() {
            return Err(released_while_booting());
        }
        if error.is::<DeviceError>() {
            return Err(error);
        }
        // The details (the log path, emulator output) go to the daemon log only.
        self.deps.logger.warn(&format!("[devices] {} on {serial} did not boot: {} (log: {log_path})", profile.id, error.message()));
        Err(not_started(profile))
    }

    async fn attach_existing(&self, device_id: &str, request: &DeviceBootRequest) -> rt::Result<DeviceBootResult> {
        let free = |record: &EmulatorRecord| {
            !record.golden && !record.stopping && record.lease_id.as_ref().is_none_or(|lease| *lease == request.lease_id) && !request.fresh
        };
        let record = self.emulators.borrow().get(device_id).filter(|record| free(record)).cloned();
        let Some(record) = record else {
            return refuse(Code::DeviceNotFound, format!("{device_id} is not a free emulator on this machine. Open a new device instead."));
        };
        if !is_process_alive(record.pid, None).await? {
            return refuse(Code::DeviceNotFound, format!("{device_id} is no longer running."));
        }
        if let Some(current) = self.emulators.borrow_mut().get_mut(device_id).filter(|current| current.pid == record.pid) {
            current.lease_id = Some(request.lease_id.clone());
        }
        self.persist_state().await;
        self.changed();
        Ok(boot_result(&record))
    }

    async fn stop_record(&self, record: &EmulatorRecord) -> rt::Result<()> {
        let serial = &record.serial;
        let how = stop_emulator(StopEmulatorDeps {
            exec: self.exec.clone(),
            adb: self.adb(),
            env: self.env().clone(),
            serial: serial.clone(),
            pid: record.pid,
            pgid: record.pgid,
            marker: self.marker.clone(),
            start_ticks: record.start_ticks,
            grace_ms: None,
            executor: None,
        })
        .await;
        let how = match how {
            Ok(how) => how,
            Err(error) => {
                self.keep_stopping(record).await;
                return Err(error);
            }
        };
        if how == EmulatorStop::Sigkill {
            self.deps.logger.warn(&format!("[devices] {serial} needed SIGKILL to stop"));
        }
        if self.emulators.borrow().get(serial).is_some_and(|current| current.pid == record.pid) {
            self.emulators.borrow_mut().shift_remove(serial);
        }
        let watched = self.viewers.borrow_mut().shift_remove(serial);
        if watched.is_some() {
            self.tell_viewers();
        }
        self.persist_state().await;
        self.changed();
        Ok(())
    }

    /// `record`'s stop failed: the next samples try it again.
    async fn keep_stopping(&self, record: &EmulatorRecord) {
        let marked = match self.emulators.borrow_mut().get_mut(&record.serial).filter(|held| held.pid == record.pid && !held.stopping) {
            Some(held) => {
                held.stopping = true;
                true
            }
            None => false,
        };
        if marked {
            self.persist_state().await;
            self.changed();
        }
    }

    /// [`Self::stop_record`] that a caller who leaves does not cut short: the emulator would live on, or stay recorded.
    async fn stop_to_the_end(&self, record: EmulatorRecord) -> rt::Result<()> {
        let host = self.rc();
        rt::spawn(async move { host.stop_record(&record).await }).await
    }

    // Internals

    fn changed(&self) {
        if !self.disposed.get() {
            self.events.emit(&());
        }
    }

    /// One allocation at a time: two boots probing the same free port concurrently would both take it. A lease's slot is re-checked
    /// against capacity here, in the same queue, so concurrent boots never overrun it (the check at the start of a boot may be minutes
    /// old).
    fn reserve_ports(&self, for_lease: bool) -> Promise<rt::Result<ReservedPorts>> {
        let host = self.rc();
        self.profile_queue.run(" ports", async move {
            if for_lease {
                host.require_slot()?;
            }
            host.reserve_ports_now().await
        })
    }
    async fn reserve_ports_now(&self) -> rt::Result<ReservedPorts> {
        let mut taken = self.reserved.borrow().clone();
        taken.extend(self.emulators.borrow().values().map(|record| record.console_port));
        let Some(ports) = allocate_emulator_ports(&taken, None).await? else {
            return refuse(Code::DeviceCapacity, "No free emulator port (5554–5682) is left on this machine.");
        };
        self.reserved.borrow_mut().insert(ports.console_port);
        let (reserved, released) = (self.reserved.clone(), Cell::new(false));
        Ok(ReservedPorts::new(ports, move || {
            if !released.replace(true) {
                reserved.borrow_mut().shift_remove(&ports.console_port);
            }
        }))
    }

    /// Writes the state as it is once the writes before it ended.
    fn persist_state(&self) -> Promise<()> {
        if self.record_unread.get() {
            return self.state_writes.borrow().clone();
        }
        let (host, previous) = (self.rc(), self.state_writes.borrow().clone());
        let write = rt::spawn(async move {
            previous.await;
            rt::promise::after_microtasks(1).await;
            if let Err(error) = host.write_state().await {
                host.deps.logger.warn(&format!("[devices] writing the device host state failed {}", error.message()));
            }
        });
        self.state_writes.replace(write.clone());
        write
    }
    async fn write_state(&self) -> rt::Result<()> {
        let file = &self.layout().state_file;
        fs::mkdir(&dirname(file), MkdirOptions::RECURSIVE.mode(0o700)).await?;
        let state = HostStateFile {
            hub: self.hub_record.borrow().clone(),
            emulators: self.emulators.borrow().values().cloned().collect(),
            extra: self.state_extra.borrow().clone(),
            ..empty_host_state()
        };
        write_host_state(file, &state).await
    }

    /// Emulators and hubs of this appdir that no record names (a crash between spawn and record).
    async fn reap_strays(&self) -> rt::Result<()> {
        let known: IndexSet<i64> = self.emulators.borrow().values().map(|record| record.pid).collect();
        let hub_pid = self.hub.pid();
        for stat in list_proc_stats().await? {
            let is_qemu = stat.comm.starts_with("qemu-system");
            if known.contains(&stat.pid) || Some(stat.pid) == hub_pid || stat.pid == rt::process::pid() {
                continue;
            }
            let ours = if is_qemu {
                process_matches(stat.pid, &self.marker, &[], None).await?
            } else {
                stat.comm == "node" && process_matches(stat.pid, &self.marker, &[&HUB_LAUNCHER], None).await?
            };
            if !ours {
                continue;
            }
            let what = if is_qemu { "emulator" } else { "device hub" };
            self.deps.logger.warn(&format!("[devices] stopping a stray {what} (pid {}) left by an earlier run", stat.pid));
            signal_group(None, stat.pid, SIGTERM);
            if !wait_for_exit(stat.pid, 10_000, None, None).await? {
                signal_group(None, stat.pid, SIGKILL);
            }
        }
        Ok(())
    }

    async fn prune_uploads(&self) -> rt::Result<()> {
        let (now, uploads) = (now_ms(), &self.layout().uploads);
        for entry in fs::readdir(uploads).await.unwrap_or_default() {
            let path = join(&[uploads, &entry]);
            if let Ok(info) = fs::stat(&path).await
                && now as f64 - info.mtime_ms() > UPLOAD_MAX_AGE_MS as f64
            {
                fs::rm(&path, RmOptions::RECURSIVE_FORCE).await?;
            }
        }
        Ok(())
    }
}

fn boot_result(record: &EmulatorRecord) -> DeviceBootResult {
    let profile = device_profile(&record.profile);
    DeviceBootResult {
        device_id: record.serial.clone(),
        name: profile.map_or(&record.avd, |profile| &profile.label).clone(),
        os_version: profile.map_or("Android", |profile| &profile.os).to_owned(),
        screen: profile.map(|profile| avd_screen(&avd_hardware(profile))),
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeEmu, device_param: record.serial.clone() },
    }
}

async fn log_tail(path: &str) -> String {
    let text = fs::read_file_to_string(path).await.unwrap_or_default();
    let lines: Vec<&str> = text.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
    if tail.is_empty() { "no output".to_owned() } else { tail }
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
        let answer = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        if self.installing.get() {
            return answer(DeviceHostStatus::Installing, "Installing device tools".to_owned());
        }
        if let Some(check) = self.checks.borrow().iter().find(|check| check.state != DeviceReadinessState::Ok) {
            return answer(DeviceHostStatus::NeedsSetup, format!("{}: {}", check.label, check_detail(check)));
        }
        if self.record_unread.get() {
            return answer(DeviceHostStatus::Failed, RECORD_UNREAD.to_owned());
        }
        match self.hub.status() {
            HubStatus::Failed => return DeviceHostState { status: DeviceHostStatus::Failed, detail: self.hub.detail() },
            HubStatus::Running => {}
            _ => return answer(DeviceHostStatus::Starting, "Starting the device hub".to_owned()),
        }
        let LocalCapacity { total, active } = self.capacity_numbers();
        let agent = if self.agent_device.config_path().is_none() {
            let why = self.agent_device.error().unwrap_or_else(|| "agent-device is starting".to_owned());
            format!(" Agent tools are unavailable: {why}.")
        } else {
            String::new()
        };
        let plural = if total == 1 { "" } else { "s" };
        answer(DeviceHostStatus::Ready, format!("Up to {total} device{plural} at once; about {active} can be actively driven at the same time.{agent}"))
    }
    fn readiness(&self) -> DeviceHostReadiness {
        let checks = self.checks.borrow().clone();
        DeviceHostReadiness { ready: checks.iter().all(|check| check.state == DeviceReadinessState::Ok), checks, checked_at: self.checked_at.borrow().clone() }
    }
    async fn refresh_readiness(&self, _signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        let host = self.rc();
        rt::spawn(async move { host.probe_readiness().await }).await
    }
    fn capacity(&self) -> DeviceCapacity {
        let basis = self.sampled_at.borrow().clone().map(|probed_at| DeviceCapacityBasis {
            cpus: self.threads,
            free_mem_bytes: self.mem_available.get().unwrap_or(0),
            free_disk_bytes: self.disk_free.get(),
            accel: self.kvm.get().map(|_| DeviceHostAccel::Kvm),
            probed_at,
        });
        DeviceCapacity { used: self.leased_count(), total: self.capacity_numbers().total, basis }
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()> {
        if self.installing.get() {
            return refuse(Code::DeviceBusy, "A device setup is already running on this machine.");
        }
        self.installing.set(true);
        self.changed();
        let (host, signal, actions) = (self.rc(), signal.clone(), actions.map(<[String]>::to_vec));
        rt::spawn(async move {
            let done = host.set_up(&signal, on_progress, actions).await.map_err(|error| {
                if signal.aborted() {
                    return DeviceError::new(Code::Cancelled, "The setup was cancelled.").into();
                }
                if error.is::<DeviceError>() {
                    return error;
                }
                unavailable(error.message())
            });
            host.installing.set(false);
            host.changed();
            done
        })
        .await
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
    fn agent_device_command_error(&self) -> Option<Error> {
        LocalAndroidHost::agent_device_command(self).err()
    }
    /// The proxy's open streams of one device; the hub recycles its capture sessions once no device is watched.
    fn viewers_changed(&self, device_id: &str, count: i64) {
        if count > 0 {
            self.viewers.borrow_mut().insert(device_id.to_owned(), count);
        } else {
            self.viewers.borrow_mut().shift_remove(device_id);
        }
        self.tell_viewers();
    }
    async fn list_devices(&self, _signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        let mut devices = Vec::new();
        for profile_id in android_profiles(&(self.ctx.settings)()) {
            let Some(profile) = device_profile(&profile_id) else { continue };
            let status = self.deps.toolchain.avd_status(&profile_id).await?;
            if !status.created && !status.outdated {
                continue;
            }
            devices.push(shutdown_device(LOCAL_DEVICE_HOST_ID, profile));
        }
        devices.extend(self.live().iter().filter(|record| !record.golden).map(|record| running_device(LOCAL_DEVICE_HOST_ID, record)));
        Ok(devices)
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        if self.tearing_down.get() {
            return refuse(Code::Unavailable, "Android emulators on this machine are being turned off.");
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
            Some(record) => self.stop_to_the_end(record).await,
            None => Ok(()),
        }
    }
    /// Every lease's emulator is a read-only instance made for it: it always goes, whatever `shutdown` says.
    async fn release(&self, lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        let Some(device_id) = &lease.device_id else { return Ok(()) };
        // Only the emulator booted for THIS lease: a lost lease's serial may name a golden boot or another lease's emulator now (console
        // ports are reused).
        let record = self.emulators.borrow().get(device_id).cloned();
        match record.filter(|record| !record.golden && record.lease_id.as_ref() == Some(&lease.id)) {
            Some(record) => self.stop_to_the_end(record).await,
            None => Ok(()),
        }
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        if command != DeviceHostTool::Adb {
            return refuse(Code::InvalidArgument, format!("{command} does not run on an Android host."));
        }
        let exec_options =
            ExecOptions { env: Some(self.env().clone()), timeout_ms: Some(options.timeout_ms.unwrap_or(120_000)), signal: options.signal, ..Default::default() };
        let result = (self.exec)(self.adb(), args.to_vec(), exec_options).await?;
        if result.exit_code == -1 {
            return refuse(Code::Unavailable, format!("adb could not run: {}", last_line(&result)));
        }
        Ok(DeviceCommandResult { exit_code: result.exit_code, stdout: result.stdout, stderr: result.stderr })
    }
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        let (host, name, signal) = (self.rc(), name.to_owned(), signal.cloned());
        rt::spawn(async move {
            let dir = join(&[&host.layout().uploads, &random_uuid()]);
            fs::mkdir(&dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
            let path = join(&[&dir, &safe_file_name(&name)]);
            let file = create_write_stream(&path, WriteStreamOptions { mode: Some(0o600), ..Default::default() });
            if let Err(error) = pipeline_with(&[&stream, &file], PipelineOptions { signal }).await {
                fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await?;
                return Err(error);
            }
            Ok(DeviceUploadedFile { path })
        })
        .await
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// With no emulator running, the hub, the agent-device daemon and the adb server stop too: there is nothing to reattach to.
    async fn dispose(&self) -> rt::Result<()> {
        self.disposed.set(true);
        self.clear_timers();
        if self.emulators.borrow().is_empty() && !self.record_unread.get() {
            // Nothing to reattach to: leave nothing running.
            self.stop_services(self.agent_device.close()).await;
        } else {
            self.hub.detach();
        }
        self.close_state().await;
        Ok(())
    }
}

/// [`create_local_android_host_factory`]'s.
struct LocalAndroidHostFactory {
    this: Weak<Self>,
    deps: LocalAndroidHostDeps,
    ctx: RefCell<Option<Rc<dyn DeviceHostFactoryContext>>>,
    host: RefCell<Option<Rc<LocalAndroidHost>>>,
    /// Settings are followed one after another.
    queue: RefCell<Promise<()>>,
}
impl LocalAndroidHostFactory {
    async fn follow(&self, settings: DevicesSettings) {
        let logger = &self.deps.logger;
        let (ctx, host) = (self.ctx.borrow().clone(), self.host.borrow().clone());
        let Some(ctx) = ctx else { return };
        match host {
            None if settings.android.enabled => {
                let next = LocalAndroidHost::new(self.deps.clone(), ctx.clone());
                self.host.replace(Some(next.clone()));
                if let Err(error) = next.reattach().await {
                    logger.warn(&format!("[devices] reattaching to running emulators failed {}", error.message()));
                }
                // Stopped meanwhile (settings that changed while the factory was stopping): it is neither added nor started.
                let ctx = self.ctx.borrow().clone();
                let Some(ctx) = ctx else { return };
                ctx.add_host(next.clone());
                let logger = logger.clone();
                rt::spawn(async move {
                    if let Err(error) = next.start().await {
                        logger.warn(&format!("[devices] the local Android host did not start {}", error.message()));
                    }
                })
                .detach();
            }
            Some(current) if !settings.android.enabled => {
                self.host.replace(None);
                ctx.remove_host(current.id());
                if let Err(error) = current.teardown().await {
                    logger.warn(&format!("[devices] stopping the local Android host failed {}", error.message()));
                }
            }
            Some(host) => host.settings_changed(),
            None => {}
        }
    }
    fn enqueue(&self, settings: DevicesSettings) -> Promise<()> {
        let (factory, previous) = (self.this.upgrade(), self.queue.borrow().clone());
        let next = rt::spawn(async move {
            previous.await;
            rt::promise::after_microtasks(1).await;
            if let Some(factory) = factory {
                factory.follow(settings).await;
            }
        });
        self.queue.replace(next.clone());
        next
    }
}
#[async_trait(?Send)]
impl DeviceHostFactory for LocalAndroidHostFactory {
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Local
    }
    fn platforms(&self) -> &[DevicePlatform] {
        &[DevicePlatform::Android]
    }
    async fn start(&self, ctx: Rc<dyn DeviceHostFactoryContext>) -> rt::Result<()> {
        self.ctx.replace(Some(ctx.clone()));
        self.enqueue(ctx.settings()).await;
        Ok(())
    }
    fn settings_changed(&self, settings: &DevicesSettings) {
        self.enqueue(settings.clone()).detach();
    }
    async fn stop(&self, options: DeviceHostFactoryStopOptions) -> rt::Result<()> {
        let queue = self.queue.borrow().clone();
        queue.await;
        let (ctx, current) = (self.ctx.borrow().clone(), self.host.take());
        if let Some(current) = current {
            if let Some(ctx) = ctx {
                ctx.remove_host(current.id());
            }
            // Plugin off: nothing keeps running; a shutdown leaves devices for the next start.
            if options.teardown {
                current.teardown().await?;
            } else {
                current.dispose().await?;
            }
        }
        self.ctx.take();
        Ok(())
    }
}

/// Adds the local host while Android is enabled in Settings → Devices; switching Android off stops its emulators, hub and agent-device
/// daemon. `start` reattaches before it resolves (the service's reconcile runs next); probing and starting the hub continue in the
/// background.
pub fn create_local_android_host_factory(deps: LocalAndroidHostDeps) -> Rc<dyn DeviceHostFactory> {
    Rc::new_cyclic(|this| LocalAndroidHostFactory {
        this: this.clone(),
        deps,
        ctx: RefCell::default(),
        host: RefCell::default(),
        queue: RefCell::new(Promise::resolved(())),
    })
}

#[cfg(test)]
#[path = "local_android_test.rs"]
mod local_android_test;
