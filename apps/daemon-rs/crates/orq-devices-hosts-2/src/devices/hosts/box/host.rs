//! Port of apps/daemon/src/devices/hosts/box/host.ts: one box device host, a rented Mac (`kind: "box"`, box purpose
//! `device-host`) or an owner's own Mac flagged for devices (`kind: "byo"`), running iOS simulators. Everything in the box happens over
//! its `BoxConnection` (exec, files, `forward_to_host`).
//!
//! Preparing ([`BoxDeviceHost::prepare`]; the box's `devices` setup step, `ensure_ready`, and a reconnect or daemon restart all run it —
//! it is idempotent and reuses what runs):
//! 1. probe (PATH, Node ≥ 22, Xcode + simctl, whether the Mac is a VM);
//! 2. the pinned tools under the box's tools dir (skipped when the device-tools cache restored them);
//! 3. the hub as `orq-agent` detached process `orq-devices-hub` (`--port 0 --require-token`, MJPEG on VMs), its port and token read from
//!    its state file, its port forwarded to this host;
//! 4. the agent-device daemon (state dir in the box, idle timeout off), port and token from its `daemon.json`, forwarded; the local 0600
//!    `--config` file written;
//! 5. leftover `orq-<leaseId>` simulators of leases that no longer exist are deleted, and (once per host) agent-device's XCTest runner is
//!    warmed in the background on a scratch simulator;
//! 6. simslim (pinned; `simslim.rs`), the slim profile file and the Mac's RAM; then, in the background, the pre-slimmed pool
//!    (`sim_pool.rs`) fills.
//!
//! Leases: `boot` takes a pool simulator of the profile (renamed `orq-<leaseId>`) or creates `orq-<leaseId>` (profile device type, newest
//! iOS runtime) and slims it while shut down (`simslim on`, which boots it), boots it, waits for `bootstatus -b` and then for a real
//! frame (see `simctl.rs`), attaches serve-sim through the hub, and checks the slim state (`simslim verify`) in the background; `release`
//! stops the hub's capture of it, shuts it down and deletes it. Without simslim (an Intel Mac, a runtime before iOS 18.5, a failed
//! install) simulators boot stock. `capacity` comes from host RAM and `simslim top` (`simslim_capacity.rs`).
use super::agent_device_config::{AgentDeviceEndpoint, box_agent_device_config_path, remove_agent_device_config, write_agent_device_config};
use super::local_agent_device::{EnsureLocalAgentDeviceInput, ensure_local_agent_device, local_agent_device_entry};
use super::problems::{MacEnvironment, UnreachableOs, mac_problems, unreachable_problem};
use super::shared_load::{MachineDeviceLoad, NO_LOAD};
use super::sim_pool::{PoolSim, SimPool, SimPoolDeps, SimPoolOps, pool_simulator_name, profile_of_pool_simulator};
use super::simctl::{
    FRAME_SIZE_SCRIPT, POOL_PREP_SIM_PREFIX, SimCatalog, SimDevice, SimTarget, WARM_SIM_NAME, is_real_frame, lease_id_of_simulator, lease_simulator_name,
    newest_iphone_target, parse_sim_catalog, parse_sim_devices, pick_simulator_target, sim_device_summary,
};
use super::simslim::{
    ORQ_SLIM_PROFILE_JSON, SIMSLIM_ENV, SimslimInstall, SimslimOnInput, SimslimTop, is_pinned_simslim, parse_simslim_install, parse_simslim_top,
    parse_simslim_verify, simslim_bin, simslim_on_args, simslim_profile_path, simslim_top_args, simslim_verify_args, slimmable_ios,
};
use super::simslim_capacity::{SimCapacity, SimCapacityInput, simulator_capacity};
use crate::devices::direct::machine_gate::{DirectStreamGate, GatePlace};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxDetachedProcInfo, BoxFsKind, BoxFsMkdirParams, BoxFsRmParams, BoxFsStatParams, BoxNoParams, BoxPathParams, BoxProcReleaseParams,
    BoxProcSignalParams, DEVICE_PLATFORM_LABELS, DeviceCapacity, DeviceCapacityBasis, DeviceHostAccel, DeviceHostBoxInfo, DeviceHostDrainReason,
    DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness, DeviceHostStatus, DeviceHostStreamInfo, DevicePlatform, DeviceReadinessCheck,
    DeviceReadinessState, DeviceStreamInfo, DeviceStreamKind, DeviceSummary, DevicesSettings, MachineProblem, box_methods, device_profile,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcessExt, BoxReadFileOptions,
    BoxRequestOptions, BoxWriteFileOptions,
};
use orq_boxes_github_1::boxes::github::device_cache::{DEVICE_TOOL_VERSIONS, SIMSLIM_INSTALL_SCRIPT, SIMSLIM_RELEASE};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::android::procs::delay;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric, is_device_error};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost, DeviceHostProgress,
    DeviceHostProgressState, DeviceHostState, DeviceHostTool, DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::{DeviceToolName, DeviceToolchain};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{
    AGENT_DEVICE_START_SCRIPT, ExecRemoteOptions, HUB_PROC_ID, HubCommandInput, HubState, INSTALL_TOOLS_SCRIPT, IOS_HARDWARE_STREAM_FLAGS,
    IOS_VM_STREAM_FLAGS, PROBE_SCRIPT, RemoteLayout, RemoteProbe, RemoteResult, agent_device_env, archive_listing_problem, exec_remote, hub_command,
    installed_tool_version, output_tail, parse_agent_device_start, parse_hub_state, parse_probe, remote_env, remote_layout, write_box_tool_locks,
};
use rt::abort::{AbortController, AbortSignal, node_abort_error};
use rt::console::Logger;
use rt::crypto::random_uuid;
use rt::events::{Emitter, Subscription};
use rt::fetch::{FetchFn, RequestInit, global_fetch};
use rt::json::{self, Value};
use rt::path::posix;
use rt::stream::Readable;
use rt::time::{now_ms, sleep};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Production command and polling deadlines.
#[derive(Clone, Copy)]
struct BoxHostTiming {
    /// The hub writing its state file after start.
    hub_start_ms: i64,
    /// Between looks at the hub's state file while it starts.
    hub_poll_ms: i64,
    install_ms: i64,
    agent_start_ms: i64,
    command_ms: i64,
    boot_status_ms: i64,
    /// After `bootstatus`, at most this long for a real frame (then the boot goes on regardless).
    frame_wait_ms: i64,
    frame_poll_ms: i64,
    /// serve-sim's first capture start (~6 s) and later ones.
    stream_start_ms: i64,
    warm_ms: i64,
    /// `simslim on`: a slim first boot (~35 s on a 6 vCPU Mac; simslim's own deadline is 15 min).
    slim_ms: i64,
}

const TIMING: BoxHostTiming = BoxHostTiming {
    hub_start_ms: 60_000,
    hub_poll_ms: 500,
    install_ms: 15 * 60_000,
    agent_start_ms: 4 * 60_000,
    command_ms: 2 * 60_000,
    boot_status_ms: 5 * 60_000,
    frame_wait_ms: 45_000,
    frame_poll_ms: 1_500,
    stream_start_ms: 3 * 60_000,
    warm_ms: 15 * 60_000,
    slim_ms: 10 * 60_000,
};

/// agent-device's iOS simulator runner build under the box user's home (the runner cache restores it).
const APPLE_RUNNER_BUILD_DIR: &str = ".agent-device/apple-runner/derived/ios-simulator";

/// A host whose box's time limit ends within this takes no new lease.
pub const DEADLINE_MARGIN_MS: i64 = 20 * 60_000;

/// What [`BoxDeviceHost::new`] needs.
#[derive(Clone)]
pub struct BoxDeviceHostDeps {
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
    /// Rented hosts: destroy the box (Settings → Devices "Destroy").
    pub destroy_box: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<()>>>>,
    pub logger: Rc<dyn Logger>,
    /// Absent: the real one.
    pub fetch: Option<FetchFn>,
    /// What the machine's other device host holds now (an Apple Silicon Mac's Android emulators, `shared_load.rs`); absent: nothing
    /// else runs there.
    pub sibling_load: Option<Rc<dyn Fn() -> MachineDeviceLoad>>,
    /// An own Mac: the stream gate for the viewer's direct routes.
    pub direct_gate: Option<Rc<DirectStreamGate>>,
}

/// Pool simulators per profile on a rented host.
const DEFAULT_SIM_POOL_SIZE: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Pending,
    Preparing,
    Ready,
    NeedsSetup,
    Failed,
    Stopped,
}

#[derive(Clone)]
struct Forwarded {
    token: String,
    forward: Rc<dyn BoxHostForward>,
}

#[derive(Clone)]
struct HubRuntime {
    forwarded: Forwarded,
    pid: Option<i64>,
}

/// The hub's and agent-device's installed versions.
type ToolVersions = (Option<String>, Option<String>);

/// Fix actions (a setup job's `actions`): all of them run `prepare`, which does only what is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxFixActions {
    pub tools: &'static str,
    pub hub: &'static str,
    pub agent: &'static str,
}
pub const BOX_FIX_ACTIONS: BoxFixActions = BoxFixActions { tools: "install-tools", hub: "start-hub", agent: "start-agent-device" };

/// A box's iOS simulators.
pub struct BoxDeviceHost {
    this: Weak<Self>,
    id: String,
    deps: BoxDeviceHostDeps,
    fetch: FetchFn,
    /// `change`.
    events: Emitter<()>,
    phase: Cell<Phase>,
    detail: RefCell<Option<String>>,
    /// The readiness check being worked on while preparing.
    working: RefCell<Option<String>>,
    probe: RefCell<Option<Rc<RemoteProbe>>>,
    /// When `probe` was taken (the capacity basis's `probed_at`).
    probed_at: RefCell<Option<String>>,
    layout: RefCell<Option<Rc<RemoteLayout>>>,
    /// `None` until read.
    tool_versions: RefCell<Option<ToolVersions>>,
    hub: RefCell<Option<HubRuntime>>,
    agent: RefCell<Option<Forwarded>>,
    config_path: RefCell<Option<String>>,
    /// The agent-device CLI on this machine (entry script), once found or installed.
    local_cli: RefCell<Option<String>>,
    checked_at: RefCell<Option<String>>,
    preparing: RefCell<Option<Promise<rt::Result<()>>>>,
    /// Aborts the prepare in progress and the runner warm-up ([`Self::stop_preparing`]).
    prepare_abort: RefCell<AbortController>,
    progress_listeners: RefCell<Vec<ProgressFn>>,
    warming: RefCell<Option<Promise<()>>>,
    warmed: Cell<bool>,
    /// The profile of each lease's simulator (for `list_devices`; memory only).
    lease_profiles: RefCell<IndexMap<String, String>>,
    disposed: Cell<bool>,
    /// Cold boots in line: the last one queued.
    boot_queue: RefCell<Promise<()>>,
    boots_running: Cell<i64>,
    /// Lease boots under way (from their first call, before they queue): the pool waits for them.
    lease_boots: Cell<i64>,
    /// simslim in the box, its binary and profile path (`None`: simulators boot stock).
    slim: RefCell<Option<(String, String)>>,
    /// The `tool:simslim` readiness check (ok, detail); `None` before the first prepare.
    slim_check: RefCell<Option<(bool, String)>>,
    /// `hw.memsize`; `None` until read.
    host_bytes: Cell<Option<i64>>,
    /// The latest `simslim top --json`.
    top: RefCell<Option<Rc<SimslimTop>>>,
    sampling: RefCell<Option<Promise<()>>>,
    sim_pool: RefCell<Option<Rc<SimPool>>>,
    /// Profiles the pool keeps stocked beyond the default one: those leased on this host.
    pool_profiles: RefCell<IndexSet<String>>,
}
impl BoxDeviceHost {
    /// The host `box:<boxId>`; nothing runs in the box before [`Self::prepare`].
    pub fn new(deps: BoxDeviceHostDeps) -> Rc<Self> {
        let host = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            id: format!("box:{}", deps.box_id),
            fetch: deps.fetch.clone().unwrap_or_else(global_fetch),
            events: Emitter::default(),
            phase: Cell::new(Phase::Pending),
            detail: RefCell::default(),
            working: RefCell::default(),
            probe: RefCell::default(),
            probed_at: RefCell::default(),
            layout: RefCell::default(),
            tool_versions: RefCell::default(),
            hub: RefCell::default(),
            agent: RefCell::default(),
            config_path: RefCell::default(),
            local_cli: RefCell::default(),
            checked_at: RefCell::default(),
            preparing: RefCell::default(),
            prepare_abort: RefCell::default(),
            progress_listeners: RefCell::default(),
            warming: RefCell::default(),
            warmed: Cell::new(false),
            lease_profiles: RefCell::default(),
            disposed: Cell::new(false),
            boot_queue: RefCell::new(Promise::resolved(())),
            boots_running: Cell::new(0),
            lease_boots: Cell::new(0),
            slim: RefCell::default(),
            slim_check: RefCell::default(),
            host_bytes: Cell::new(None),
            top: RefCell::default(),
            sampling: RefCell::default(),
            sim_pool: RefCell::default(),
            pool_profiles: RefCell::default(),
            deps,
        });
        if let Some(gate) = &host.deps.direct_gate {
            let this = host.this.clone();
            gate.on_change(move || {
                if let Some(host) = this.upgrade() {
                    host.emit_change();
                }
            });
        }
        host
    }

    pub fn box_id(&self) -> &str {
        &self.deps.box_id
    }

    /// What this host's simulators hold of the Mac now (its active leases × the per-simulator budget): the Mac's Android host counts it.
    pub fn device_load(&self) -> MachineDeviceLoad {
        let devices = self.leased();
        if devices == 0 {
            return NO_LOAD;
        }
        MachineDeviceLoad { devices, bytes: devices as f64 * self.simulator_capacity(devices, None).per_sim_bytes }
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

    /// The agent-device CLI runs on this machine (this daemon's Node and the pinned install under `devices_tools_dir`) and reaches the
    /// box's daemon through the `--config` file's forwarded URL; refused until it is installed. The [`DeviceHost`] methods split the
    /// answer: `agent_device_command`, and the refusal in `agent_device_command_error`.
    pub fn agent_device_command(&self) -> rt::Result<AgentDeviceCommand> {
        let known = self.local_cli.borrow().clone();
        let Some(entry) = known.or_else(|| local_agent_device_entry(&self.deps.app_dir, self.deps.toolchain.as_deref())) else {
            return Err(unavailable(format!(
                "agent-device is not installed on this machine yet; it installs when {} is prepared. Try again shortly.",
                self.deps.label
            )));
        };
        *self.local_cli.borrow_mut() = Some(entry.clone());
        Ok(AgentDeviceCommand { command: rt::process::node_path(), args: vec![entry], ..Default::default() })
    }

    pub fn is_ready(&self) -> bool {
        self.phase.get() == Phase::Ready && (self.deps.connection)().is_some_and(|link| link.connected())
    }

    /// Install and start what is missing (joins a run in progress). It runs whether or not the answer is awaited. Fails with a
    /// `DeviceError` for the owner; the host is then `needs-setup` (a fix action can retry) or `failed`.
    pub fn prepare(&self, link: Rc<dyn BoxConnection>, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> Promise<rt::Result<()>> {
        if self.disposed.get() {
            return Promise::resolved(Err(unavailable(format!("{} is no longer a device host.", self.deps.label))));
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
        let (this, signal) = (self.rc(), AbortSignal::any(&[signal.clone(), self.prepare_abort.borrow().signal()]));
        let preparing = rt::spawn(async move {
            let prepared = this.run_prepare(&link, &signal).await;
            *this.preparing.borrow_mut() = None;
            this.progress_listeners.borrow_mut().clear();
            prepared
        });
        if !preparing.is_settled() {
            *self.preparing.borrow_mut() = Some(preparing.clone());
        }
        preparing
    }

    /// End the runner warm-up and the prepare in progress (it fails with `CANCELLED`), and wait for the prepare: what it started is
    /// then known, and can be stopped.
    async fn stop_preparing(&self) {
        let message = format!("{} was stopped while it was being prepared.", self.deps.label);
        let abort = self.prepare_abort.take();
        abort.abort_with(DeviceError::new(DeviceErrorCodeOrGeneric::Cancelled, message).into());
        let preparing = self.preparing.borrow().clone();
        if let Some(preparing) = preparing {
            let _ = preparing.await;
        }
    }

    // Lifecycle (the factory calls these)

    /// The box's link came back or dropped, or its record changed.
    pub fn link_changed(&self) {
        self.emit_change();
    }

    /// Stop the hub and the agent-device daemon in the box (an idle own machine: never destroyed, its helpers stop). The next
    /// `ensure_ready` starts them again.
    pub async fn stop_helpers(&self) -> rt::Result<()> {
        self.stop_preparing().await;
        let link = (self.deps.connection)();
        let probe = self.probe.borrow().clone();
        self.with_pool(|pool| pool.stop());
        // Its commands would start the agent-device daemon again.
        let warming = self.warming.borrow().clone();
        if let Some(warming) = warming {
            warming.await;
        }
        if let Some(gate) = &self.deps.direct_gate {
            gate.stop().await;
        }
        self.close_hub().await;
        self.close_agent().await;
        if let Some(link) = link.filter(|link| link.connected()) {
            self.stop_hub_process(&*link).await;
            if let Some((probe, node)) = probe.as_ref().and_then(|probe| Some((probe, probe.node_path.clone()?))) {
                let layout = self.layout(&*link);
                let args = [&layout.agent_device_entry, "daemon", "stop", "--state-dir", &layout.agent_state];
                let env = Some(agent_device_env(&layout, &remote_env(probe)));
                let spec = BoxExecOptions { command: node, args: strings(&args), env, ..Default::default() };
                let _ = exec_remote(&*link, spec, within(None, TIMING.command_ms)).await;
            }
        }
        self.remove_config().await;
        self.set_phase(Phase::Stopped, None);
        Ok(())
    }

    fn emit_change(&self) {
        if !self.disposed.get() {
            self.events.emit(&());
        }
    }
}
#[async_trait(?Send)]
impl DeviceHost for BoxDeviceHost {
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
        &[DevicePlatform::Ios]
    }
    fn state(&self) -> DeviceHostState {
        let state = |status, detail: String| DeviceHostState { status, detail: Some(detail) };
        if !self.platform_enabled() {
            return state(DeviceHostStatus::Disabled, format!("{} is off in Settings → Devices.", DEVICE_PLATFORM_LABELS.ios));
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
        if !(self.deps.connection)().is_some_and(|link| link.connected()) {
            let offline = if self.is_byo() { "Your machine is offline (its orq-agent is not connected)." } else { "Reconnecting to the host…" };
            return state(DeviceHostStatus::Unreachable, offline.to_owned());
        }
        let detail = self.detail.borrow().clone();
        match phase {
            Phase::Pending => state(DeviceHostStatus::Starting, "Connecting to the host…".to_owned()),
            Phase::Preparing => state(DeviceHostStatus::Starting, detail.unwrap_or_else(|| "Preparing the host…".to_owned())),
            Phase::Ready => DeviceHostState { status: DeviceHostStatus::Ready, detail: None },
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
        let link = (self.deps.connection)().filter(|link| link.connected());
        if let Some(link) = link.filter(|_| self.phase.get() != Phase::Preparing)
            && let Err(error) = self.probe_again(&link, signal).await
        {
            self.warn(format!("probing {} failed", self.id), error.message());
        }
        Ok(self.readiness())
    }
    fn capacity(&self) -> DeviceCapacity {
        let used = self.leased();
        if !self.platform_enabled() {
            return DeviceCapacity { used, total: 0, basis: None };
        }
        let other = self.deps.sibling_load.as_ref().map(|load| load().bytes);
        let total = self.simulator_capacity(used, other).total;
        // What memory decides it from: the probe's numbers (simulators need no hypervisor of their own).
        let probe = self.probe.borrow();
        let basis = probe.as_ref().zip(self.probed_at.borrow().clone()).and_then(|(probe, probed_at)| {
            Some(DeviceCapacityBasis {
                cpus: probe.cpus?,
                free_mem_bytes: probe.mem_free_bytes?,
                free_disk_bytes: probe.disk_free_bytes,
                accel: (probe.vm == Some(false)).then_some(DeviceHostAccel::Hvf),
                probed_at,
            })
        });
        DeviceCapacity { used, total, basis }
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
    /// Near its time limit a rented host drains: no new lease is placed on it (no Resume undoes it).
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        self.draining().then_some(DeviceHostPoolInfo { draining: true, drain_reason: Some(DeviceHostDrainReason::Deadline), warm: false, idle_since: None })
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else {
            let hint = if self.is_byo() { ": start orq-agent on it" } else { "" };
            return Err(not_ready(format!("{} is not connected{hint}.", self.deps.label)));
        };
        self.prepare(link, signal, Some(on_progress)).await
    }
    fn hub_origin(&self) -> Option<String> {
        self.hub.borrow().as_ref().map(|hub| format!("http://127.0.0.1:{}", hub.forwarded.forward.host_port()))
    }
    fn hub_token(&self) -> Option<String> {
        self.hub.borrow().as_ref().map(|hub| hub.forwarded.token.clone())
    }
    fn direct_stream(&self) -> Option<DeviceDirectStream> {
        self.hub.borrow().as_ref()?;
        self.deps.direct_gate.as_ref()?.stream()
    }
    /// serve-sim H.264 needs a hardware encoder: Apple VMs (every Blacksmith Mac) have none.
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        Some(DeviceHostStreamInfo { ios_h264: self.probe.borrow().as_ref().is_some_and(|probe| probe.vm == Some(false)) })
    }
    fn agent_device_config_path(&self) -> Option<String> {
        self.agent.borrow().as_ref()?;
        self.config_path.borrow().clone()
    }
    fn agent_device_command(&self) -> Option<AgentDeviceCommand> {
        BoxDeviceHost::agent_device_command(self).ok()
    }
    fn agent_device_command_error(&self) -> Option<rt::Error> {
        BoxDeviceHost::agent_device_command(self).err()
    }
    /// An own Mac's environment problems, each with its fix: asleep or offline, Xcode's path, developer mode.
    fn problems(&self) -> Vec<MachineProblem> {
        if !self.is_byo() {
            return Vec::new();
        }
        let record = (self.deps.record)();
        let name = record.as_ref().and_then(|record| record.machine_name.clone()).filter(|name| !name.is_empty());
        let name = name.unwrap_or_else(|| "Your Mac".to_owned());
        if !(self.deps.connection)().is_some_and(|link| link.connected()) && record.is_some_and(|record| record.state == "ready") {
            return vec![unreachable_problem(&name, UnreachableOs::Macos)];
        }
        let probe = self.probe.borrow().clone();
        let env = probe.map(|probe| MacEnvironment { xcode_path: probe.xcode_path.clone(), dev_tools: probe.dev_tools });
        let mut problems = env.map(|env| mac_problems(&env, &name)).unwrap_or_default();
        problems.extend(self.deps.direct_gate.iter().flat_map(|gate| gate.problems()));
        problems
    }
    async fn list_devices(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<DeviceSummary>> {
        let link = self.require_link()?;
        let devices = self.sim_devices(&*link, signal).await?;
        let profiles = self.lease_profiles.borrow();
        let summary = |device| sim_device_summary(&self.id, device, |lease_id| profiles.get(lease_id).cloned());
        Ok(devices.iter().filter_map(summary).collect())
    }
    async fn boot(&self, request: DeviceBootRequest, signal: &AbortSignal, on_progress: Option<ProgressFn>) -> rt::Result<DeviceBootResult> {
        let link = self.require_ready()?;
        let progress = |step: &str, label: &str| {
            if let Some(on_progress) = &on_progress {
                on_progress(DeviceHostProgress::new(step, label, DeviceHostProgressState::Running));
            }
        };
        if let Some(device_id) = &request.device_id {
            return self.attach_existing(&link, device_id, request.fresh, signal, &progress).await;
        }
        let profile = &request.profile;
        progress("create-device", &format!("Creating the {} simulator", profile.label));
        let catalog = self.sim_catalog(&*link, signal).await?;
        let Some(target) = pick_simulator_target(&catalog, profile.sim_device_types.as_deref(), None) else {
            let looked = Some(profile.sim_device_types.as_deref().unwrap_or_default().join(", ")).filter(|types| !types.is_empty());
            return Err(not_ready(format!(
                "{} has no {} simulator in its Xcode (looked for {}). Pick another profile.",
                self.deps.label,
                profile.label,
                looked.as_deref().unwrap_or("no device type")
            )));
        };
        let name = lease_simulator_name(&request.lease_id);
        self.pool_profiles.borrow_mut().insert(profile.id.clone());
        // A refill holding the boot slot gives it up now, and none starts until this boot is done.
        self.lease_boots.set(self.lease_boots.get() + 1);
        self.with_pool(|pool| pool.preempt());
        let booted = self.boot_new(&link, &request, &target, &name, signal, &progress).await;
        self.lease_boots.set(self.lease_boots.get() - 1);
        self.with_pool(|pool| pool.kick());
        booted
    }
    async fn shutdown(&self, device_id: &str, signal: Option<&AbortSignal>) -> rt::Result<()> {
        let link = self.require_link()?;
        let signal = signal.cloned().unwrap_or_else(|| AbortSignal::timeout(TIMING.command_ms));
        self.stop_device(&*link, device_id, &signal).await
    }
    async fn release(&self, lease: &StoredDeviceLease, options: DeviceReleaseOptions) -> rt::Result<()> {
        self.lease_profiles.borrow_mut().shift_remove(&lease.id);
        let Some(udid) = lease.device_id.as_deref().filter(|udid| !udid.is_empty()) else { return Ok(()) };
        // Unreachable: the next prepare deletes the lease's simulator as a leftover.
        let Some(link) = (self.deps.connection)().filter(|link| link.connected()) else { return Ok(()) };
        let signal = AbortSignal::timeout(TIMING.command_ms * 2);
        let devices = self.sim_devices(&*link, Some(&signal)).await?;
        let Some(device) = devices.iter().find(|entry| entry.udid == udid) else { return Ok(()) };
        let owned = device.name == lease_simulator_name(&lease.id);
        if (owned || options.shutdown)
            && let Err(error) = self.stop_device(&*link, udid, &signal).await
        {
            self.warn(format!("stopping {udid} on {} failed", self.id), error.message());
        }
        if owned {
            self.delete_simulator(&*link, udid, &signal).await?;
        }
        self.emit_change();
        self.after_device_change(&link);
        Ok(())
    }
    async fn run(&self, command: DeviceHostTool, args: &[String], options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        if command != DeviceHostTool::Simctl {
            return Err(invalid(format!("{} runs iOS simulators: there is no adb there.", self.deps.label)));
        }
        let link = self.require_link()?;
        let limits = within(options.signal.as_ref(), options.timeout_ms.unwrap_or(TIMING.command_ms));
        let RemoteResult { exit_code, stdout, stderr } = self.try_simctl(&*link, args, limits).await?;
        Ok(DeviceCommandResult { exit_code, stdout, stderr })
    }
    async fn upload_file(&self, stream: Readable, name: &str, signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        let link = self.require_link()?;
        let safe = rt::re!(r"[^A-Za-z0-9._-]", "g").replace(&posix::basename(name), "_");
        let safe = rt::re!(r"^\.+").replace(&safe, "");
        let safe = if safe.is_empty() { "build".to_owned() } else { safe };
        let dir = posix::join(&[&self.layout(&*link).uploads, &random_uuid()]);
        let file = posix::join(&[&dir, &safe]);
        link.write_file(&file, BoxFileData::Stream(stream), BoxWriteFileOptions { mkdirs: Some(true), mode: Some(0o600) }).await?;
        if let Some(signal) = signal {
            signal.throw_if_aborted()?;
        }
        let zip = rt::re!(r"\.(zip|ipa)$", "i").test(&safe);
        if !zip && !rt::re!(r"\.(tar|tar\.gz|tgz)$", "i").test(&safe) {
            return Ok(DeviceUploadedFile { path: file });
        }
        let run = |command: &str, args: &[&str]| {
            let spec = BoxExecOptions { command: command.to_owned(), args: strings(args), ..Default::default() };
            exec_remote(&*link, spec, within(signal, TIMING.command_ms * 2))
        };
        let names = run("bsdtar", &["-tf", &file]).await?;
        let verbose = if names.exit_code == 0 { run("bsdtar", &["-tvf", &file]).await? } else { names.clone() };
        if names.exit_code != 0 || verbose.exit_code != 0 {
            return Err(invalid(format!("{safe} could not be read: {}", output_tail(&verbose.stderr, None))));
        }
        if let Some(problem) = archive_listing_problem(&names.stdout, &verbose.stdout) {
            return Err(invalid(format!("{safe} was refused: {problem}.")));
        }
        let target = posix::join(&[&dir, "unpacked"]);
        // `mkdir` without `-p`: the directory is new, nothing in it the archive could write through.
        let made = run("mkdir", &["-m", "700", &target]).await?;
        if made.exit_code != 0 {
            return Err(unavailable(format!("{safe} could not be unpacked: {}", output_tail(&made.stderr, None))));
        }
        let unpacked = if zip { run("ditto", &["-x", "-k", &file, &target]) } else { run("tar", &["-xf", &file, "-C", &target]) }.await?;
        if unpacked.exit_code != 0 {
            return Err(invalid(format!("{safe} could not be unpacked: {}", output_tail(&unpacked.stderr, None))));
        }
        let args = strings(&[&target, "-maxdepth", "3", "-type", "d", "-name", "*.app", "-print"]);
        let spec = BoxExecOptions { command: "find".to_owned(), args, ..Default::default() };
        let found = exec_remote(&*link, spec, within(signal, TIMING.command_ms)).await?;
        // The shortest path: the app itself, not one inside it.
        let app = found.stdout.split('\n').map(str16::trim).filter(|line| !line.is_empty()).min_by_key(|line| str16::len(line));
        Ok(DeviceUploadedFile { path: app.unwrap_or(&target).to_owned() })
    }
    /// TS always has the method (it refuses on an owner's machine).
    fn can_destroy(&self) -> bool {
        true
    }
    async fn destroy(&self) -> rt::Result<()> {
        let Some(destroy_box) = &self.deps.destroy_box else {
            return Err(invalid(format!("{} is your own machine: it is never destroyed.", self.deps.label)));
        };
        destroy_box().await
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
    /// Stop watching: the hub and simulators keep running in the box (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()> {
        self.disposed.set(true);
        self.stop_preparing().await;
        self.with_pool(|pool| pool.stop());
        if let Some(gate) = &self.deps.direct_gate {
            gate.dispose().await;
        }
        self.close_hub().await;
        self.close_agent().await;
        self.remove_config().await;
        self.events.remove_all();
        Ok(())
    }
}

// Preparing
impl BoxDeviceHost {
    async fn run_prepare(&self, link: &Rc<dyn BoxConnection>, signal: &AbortSignal) -> rt::Result<()> {
        self.set_phase(Phase::Preparing, Some("Checking the host…"));
        let Err(error) = self.prepare_steps(link, signal).await else { return Ok(()) };
        let failed_check = self.working.take();
        *self.checked_at.borrow_mut() = Some(rt::date::iso(now_ms()));
        if let Some(reason) = signal.reason() {
            self.set_phase(Phase::NeedsSetup, Some("Preparing the host was cancelled."));
            return Err(if is_device_error(&reason) { reason } else { error });
        }
        let known = is_device_error(&error);
        let message = if known { error.message().to_owned() } else { format!("Preparing {} failed: {}", self.deps.label, error.message()) };
        // What a fix action can retry leaves the host needing setup; Node or Xcode missing needs the owner.
        let phase = if failed_check.is_some() { Phase::NeedsSetup } else { Phase::Failed };
        if let Some(check) = failed_check {
            let failed = DeviceHostProgress::new(&check, &check, DeviceHostProgressState::Failed);
            self.emit_progress(&DeviceHostProgress { detail: Some(message.clone()), ..failed });
        }
        self.set_phase(phase, Some(&message));
        Err(if known { error } else { not_ready(message) })
    }

    async fn prepare_steps(&self, link: &Rc<dyn BoxConnection>, signal: &AbortSignal) -> rt::Result<()> {
        use DeviceHostProgressState::{Done, Running, Skipped};
        let label = &self.deps.label;
        self.step("node", "Checking the host", Running, 5, None);
        let probe = self.probe_box(link, Some(signal)).await?;
        let node = self.require_basics(&probe)?;
        let version = probe.node_version.as_deref().unwrap_or("null");
        self.step("node", "Checking the host", Done, 10, Some(&format!("Node {version}, {}", probe.xcode.as_deref().unwrap_or("Xcode"))));
        let layout = self.layout(&**link);
        for dir in [&layout.root, &layout.hub_state, &layout.agent_state, &layout.uploads] {
            make_dir(&**link, dir).await?;
        }

        if self.tools_current() {
            self.step("tool:expo-device-hub", "Device tools", Skipped, 45, Some("Already installed"));
        } else {
            self.work_on("tool:expo-device-hub");
            self.step("tool:expo-device-hub", "Installing the device tools", Running, 15, None);
            self.set_detail("Installing the device tools…");
            let mut env = remote_env(&probe);
            env.insert("TOOLS".to_owned(), layout.tools.clone());
            write_box_tool_locks(&**link, &layout.tools).await?;
            let this = self.this.clone();
            let on_line = move |line: &str| {
                if let Some(this) = this.upgrade() {
                    let running = DeviceHostProgress::new("tool:expo-device-hub", "Installing the device tools", Running);
                    this.emit_progress(&DeviceHostProgress { log_line: Some(line.to_owned()), ..running });
                }
            };
            let spec = shell(&[&INSTALL_TOOLS_SCRIPT], Some(env));
            let limits = ExecRemoteOptions { on_line: Some(Rc::new(on_line)), ..within(Some(signal), TIMING.install_ms) };
            let result = exec_remote(&**link, spec, limits).await?;
            self.read_tool_versions(link).await;
            if result.exit_code != 0 || !self.tools_current() {
                return Err(not_ready(format!("Installing the device tools on {label} failed: {}", failure_of(&result))));
            }
            self.step("tool:expo-device-hub", "Installing the device tools", Done, 45, None);
        }

        self.work_on("hub");
        self.step("hub", "Starting the device hub", Running, 50, None);
        self.set_detail("Starting the device hub…");
        self.ensure_hub(link, &probe, node, &layout, signal).await?;
        // The viewer's direct routes (best effort: without them it streams through the daemon).
        if let Some(gate) = &self.deps.direct_gate {
            let place = GatePlace {
                node_path: node.to_owned(),
                root: layout.root.clone(),
                hub_state_dir: layout.hub_state.clone(),
                env: remote_env(&probe),
            };
            gate.ensure(place).detach();
        }
        self.step("hub", "Starting the device hub", Done, 70, None);

        self.work_on("agent-device");
        self.step("agent-device", "Starting agent-device", Running, 75, None);
        self.set_detail("Starting agent-device…");
        self.ensure_agent_device(&**link, &probe, node, &layout, signal).await?;
        self.step("agent-device", "Starting agent-device", Done, 90, None);

        self.work_on("tool:agent-device-local");
        self.step("tool:agent-device-local", "agent-device on this machine", Running, 92, None);
        let input = EnsureLocalAgentDeviceInput {
            app_dir: self.deps.app_dir.clone(),
            toolchain: self.deps.toolchain.clone(),
            signal: signal.clone(),
        };
        let cli = ensure_local_agent_device(input).await;
        let cli = cli.map_err(|error| not_ready(format!("Installing agent-device on this machine failed: {}", error.message())))?;
        *self.local_cli.borrow_mut() = Some(cli);
        self.step("tool:agent-device-local", "agent-device on this machine", Done, 97, None);

        self.work_on("tool:simslim");
        self.step("tool:simslim", "simslim (slim simulators)", Running, 98, None);
        self.ensure_simslim(&**link, &probe, &layout, signal).await?;
        let detail = self.slim_check.borrow().as_ref().map(|(_, detail)| detail.clone());
        self.step("tool:simslim", "simslim (slim simulators)", Done, 99, detail.as_deref());

        *self.working.borrow_mut() = None;
        if let Err(error) = self.remove_leftovers(&**link, signal).await {
            self.warn(format!("cleaning {}'s leftover simulators failed", self.id), error.message());
        }
        signal.throw_if_aborted()?;
        *self.checked_at.borrow_mut() = Some(rt::date::iso(now_ms()));
        self.set_phase(Phase::Ready, None);
        self.step("ready", "Ready", Done, 100, None);
        self.start_warm(link);
        self.sample_capacity(link).detach();
        self.with_pool(|pool| {
            pool.reset();
            pool.kick();
        });
        Ok(())
    }

    /// Its Node, once Node ≥ 22 and Xcode's simulators are there.
    fn require_basics<'a>(&self, probe: &'a RemoteProbe) -> rt::Result<&'a str> {
        let label = &self.deps.label;
        let Some(node) = probe.node_path.as_deref().filter(|_| probe.node_major.is_some_and(|major| major >= 22)) else {
            let has = probe.node_version.as_ref().filter(|version| !version.is_empty()).map(|version| format!(" (it has {version})"));
            let has = has.unwrap_or_default();
            return Err(not_ready(format!("{label} needs Node.js 22 or newer{has}: install it there, then try again.")));
        };
        if probe.os != "Darwin" || !probe.simctl {
            return Err(not_ready(format!("{label} has no Xcode with iOS simulators (xcrun simctl): install Xcode there, then try again.")));
        }
        Ok(node)
    }

    async fn probe_again(&self, link: &Rc<dyn BoxConnection>, signal: Option<&AbortSignal>) -> rt::Result<()> {
        self.probe_box(link, signal).await?;
        let hub = self.hub.borrow().as_ref().map(|hub| hub.forwarded.forward.host_port());
        if let Some(port) = hub
            && !self.healthy(port, "/readyz").await
        {
            self.hub_lost("The device hub stopped responding.");
        }
        let agent = self.agent.borrow().as_ref().map(|agent| agent.forward.host_port());
        if let Some(port) = agent
            && !self.healthy(port, "/health").await
        {
            self.agent_lost();
        }
        self.sample_capacity(link).await;
        Ok(())
    }

    async fn probe_box(&self, link: &Rc<dyn BoxConnection>, signal: Option<&AbortSignal>) -> rt::Result<Rc<RemoteProbe>> {
        let result = exec_remote(&**link, shell(&[PROBE_SCRIPT], None), within(signal, TIMING.command_ms)).await?;
        let probe = Rc::new(parse_probe(&result.stdout));
        let before = self.probe.borrow().is_some().then(|| self.problems());
        *self.probe.borrow_mut() = Some(probe.clone());
        *self.probed_at.borrow_mut() = Some(rt::date::now_iso());
        if before.is_some_and(|before| before != self.problems()) {
            self.emit_change();
        }
        self.read_tool_versions(link).await;
        Ok(probe)
    }

    fn layout(&self, link: &dyn BoxConnection) -> Rc<RemoteLayout> {
        if let Some(layout) = &*self.layout.borrow() {
            return layout.clone();
        }
        let record = (self.deps.record)();
        let layout = Rc::new(remote_layout(record.as_ref().map_or("byo", |record| &record.provider), &link.sys().home));
        *self.layout.borrow_mut() = Some(layout.clone());
        layout
    }

    async fn read_tool_versions(&self, link: &Rc<dyn BoxConnection>) {
        let tools = self.layout(&**link).tools.clone();
        let read = |name: &str| {
            let (link, file) = (link.clone(), posix::join(&[&tools, "node_modules", name, "package.json"]));
            async move { installed_tool_version(read_small_file(&*link, &file).await.as_deref()) }
        };
        let mut versions = rt::promise::all_settled([read("expo-device-hub"), read("agent-device")]).await.into_iter();
        *self.tool_versions.borrow_mut() = Some((versions.next().flatten(), versions.next().flatten()));
    }

    fn tools_current(&self) -> bool {
        self.tool_versions.borrow().as_ref().is_some_and(|(hub, agent)| {
            hub.as_ref() == Some(&DEVICE_TOOL_VERSIONS[&DeviceToolName::ExpoDeviceHub])
                && agent.as_ref() == Some(&DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice])
        })
    }

    /// Reuse the running hub (after a restart: its detached process and state file), or start one.
    async fn ensure_hub(&self, link: &Rc<dyn BoxConnection>, probe: &RemoteProbe, node: &str, layout: &RemoteLayout, signal: &AbortSignal) -> rt::Result<()> {
        let (link, label) = (&**link, &self.deps.label);
        let known = self.hub.borrow().as_ref().map(|hub| hub.forwarded.forward.host_port());
        if let Some(port) = known
            && self.healthy(port, "/readyz").await
        {
            return Ok(());
        }
        self.close_hub().await;
        let existing = hub_process(link).await?;
        if let Some(existing) = &existing {
            if existing.running {
                if self.adopt_hub(link, layout, existing.pid).await? {
                    return Ok(());
                }
                self.stop_hub_process(link).await;
            } else {
                let _ = release_hub_process(link).await;
            }
        }
        self.clear_hub_states(link, layout).await;

        let stream_flags = if probe.vm == Some(false) { IOS_HARDWARE_STREAM_FLAGS } else { IOS_VM_STREAM_FLAGS };
        let env = remote_env(probe);
        let command = HubCommandInput { node_path: node, layout, platform: DevicePlatform::Ios, stream_flags, env: &env };
        let proc = link.exec(hub_command(&command))?;
        let stderr = Rc::new(RefCell::new(String::new()));
        let exited: Rc<RefCell<Option<String>>> = Rc::default();
        proc.stdout().resume();
        let tail = stderr.clone();
        proc.stderr().on_data(move |chunk| {
            let mut tail = tail.borrow_mut();
            let text = format!("{tail}{}", String::from_utf8_lossy(chunk));
            *tail = str16::slice_from(&text, -4000).into_owned();
        });
        // The link reports the pid after the exec: it is read when it is needed.
        let (this, hub_proc, ended) = (self.this.clone(), Rc::downgrade(&proc), exited.clone());
        proc.once_exit(move |code, signal| {
            let how = code.map(|code| code.to_string()).or_else(|| signal.map(str::to_owned)).unwrap_or_else(|| "?".to_owned());
            *ended.borrow_mut() = Some(format!("exit {how}"));
            let Some(this) = this.upgrade() else { return };
            let pid = hub_proc.upgrade().and_then(|proc| proc.pid());
            let ours = this.hub.borrow().as_ref().is_some_and(|hub| hub.pid.is_none() || hub.pid == pid);
            if ours {
                this.hub_lost(&format!("The device hub stopped (exit {how})."));
            }
        });
        let ended = exited.clone();
        proc.once_error(move |error| *ended.borrow_mut() = Some(error.message().to_owned()));
        let output = || Some(output_tail(&stderr.borrow(), None)).filter(|tail| !tail.is_empty()).unwrap_or_else(|| "no output".to_owned());
        let deadline = now_ms() + TIMING.hub_start_ms;
        loop {
            signal.throw_if_aborted()?;
            if let Some(exited) = &*exited.borrow() {
                return Err(not_ready(format!("The device hub on {label} exited at start ({exited}): {}", output())));
            }
            if self.adopt_hub(link, layout, proc.pid()).await? {
                return Ok(());
            }
            if now_ms() > deadline {
                self.stop_hub_process(link).await;
                let seconds = TIMING.hub_start_ms / 1000;
                return Err(not_ready(format!("The device hub on {label} did not start within {seconds} s: {}", output())));
            }
            // The hub signals readiness only through its state file: look again shortly.
            delay(TIMING.hub_poll_ms, Some(signal)).await.map_err(|reason| node_abort_error(Some(reason)))?;
        }
    }

    /// Use the hub of `pid` (any, when the pid is unknown) if its state file is there and it answers; whether it does.
    async fn adopt_hub(&self, link: &dyn BoxConnection, layout: &RemoteLayout, pid: Option<i64>) -> rt::Result<bool> {
        let Some(state) = self.find_hub_state(link, layout, pid).await else { return Ok(false) };
        let Some(token) = state.token.filter(|token| !token.is_empty()) else { return Ok(false) };
        let forward = link.forward_to_host(box_port(state.port)?, BoxForwardToHostOptions::default()).await?;
        if self.healthy(forward.host_port(), "/readyz").await {
            *self.hub.borrow_mut() = Some(HubRuntime { forwarded: Forwarded { token, forward }, pid: Some(state.pid) });
            return Ok(true);
        }
        let _ = forward.close().await;
        Ok(false)
    }

    /// The hub state file of `pid` (any, when the pid is unknown).
    async fn find_hub_state(&self, link: &dyn BoxConnection, layout: &RemoteLayout, pid: Option<i64>) -> Option<HubState> {
        for file in hub_state_files(link, layout).await {
            let state = parse_hub_state(&read_small_file(link, &file).await.unwrap_or_default());
            if let Some(state) = state.filter(|state| pid.is_none_or(|pid| state.pid == pid)) {
                return Some(state);
            }
        }
        None
    }

    async fn clear_hub_states(&self, link: &dyn BoxConnection, layout: &RemoteLayout) {
        for path in hub_state_files(link, layout).await {
            let params = BoxFsRmParams { path, force: Some(true), ..Default::default() };
            let _ = link.request(box_methods::FsRm, params, BoxRequestOptions::default()).await;
        }
    }

    async fn stop_hub_process(&self, link: &dyn BoxConnection) {
        let signal = |signal: &str| {
            let params = BoxProcSignalParams { proc_id: HUB_PROC_ID.to_owned(), signal: signal.to_owned() };
            link.request(box_methods::ProcSignal, params, BoxRequestOptions::default())
        };
        let _ = signal("SIGTERM").await;
        // serve-sim's shutdown takes a few seconds; then the process record is released.
        let deadline = now_ms() + 15_000;
        while now_ms() < deadline {
            if !hub_process(link).await.is_ok_and(|proc| proc.is_some_and(|proc| proc.running)) {
                break;
            }
            sleep(250).await;
        }
        let _ = signal("SIGKILL").await;
        let _ = release_hub_process(link).await;
    }

    async fn ensure_agent_device(&self, link: &dyn BoxConnection, probe: &RemoteProbe, node: &str, layout: &RemoteLayout, signal: &AbortSignal) -> rt::Result<()> {
        let label = &self.deps.label;
        let known = self.agent.borrow().clone();
        let healthy = match &known {
            Some(agent) => self.healthy(agent.forward.host_port(), "/health").await,
            None => false,
        };
        let agent = if let Some(agent) = known.filter(|_| healthy) {
            agent
        } else {
            self.close_agent().await;
            let mut env = agent_device_env(layout, &remote_env(probe));
            env.insert("ORQ_AD_ENTRY".to_owned(), layout.agent_device_entry.clone());
            let args = strings(&["-e", AGENT_DEVICE_START_SCRIPT]);
            let spec = BoxExecOptions { command: node.to_owned(), args, env: Some(env), cwd: Some(layout.root.clone()), ..Default::default() };
            let result = exec_remote(link, spec, within(Some(signal), TIMING.agent_start_ms)).await?;
            let started = if result.exit_code == 0 { parse_agent_device_start(&result.stdout) } else { None };
            let Some(started) = started else {
                let why = or_exit(output_tail(&result.stderr, None), result.exit_code);
                return Err(not_ready(format!("agent-device did not start on {label}: {why}")));
            };
            let forward = link.forward_to_host(box_port(started.http_port)?, BoxForwardToHostOptions::default()).await?;
            if !self.healthy(forward.host_port(), "/health").await {
                let _ = forward.close().await;
                return Err(not_ready(format!("agent-device on {label} is not reachable through the box link.")));
            }
            let agent = Forwarded { token: started.token, forward };
            *self.agent.borrow_mut() = Some(agent.clone());
            agent
        };
        let file = box_agent_device_config_path(&self.deps.app_dir, &self.id);
        let endpoint = AgentDeviceEndpoint { base_url: format!("http://127.0.0.1:{}", agent.forward.host_port()), token: agent.token };
        let written = write_agent_device_config(&file, &endpoint).await?;
        *self.config_path.borrow_mut() = Some(written);
        Ok(())
    }

    /// Simulators of leases that no longer exist (a restart, a failed release) and the warm-up one.
    async fn remove_leftovers(&self, link: &dyn BoxConnection, signal: &AbortSignal) -> rt::Result<()> {
        let live: IndexSet<String> = (self.deps.active_leases)().into_iter().map(|lease| lease.id).collect();
        let mut adopted = Vec::new();
        for device in self.sim_devices(link, Some(signal)).await? {
            let pool = self.sim_pool.borrow().clone();
            let pool_profile = profile_of_pool_simulator(&device.name);
            // A pool simulator someone booted, or one a stopped daemon left half-made, is not ready.
            let stale_pool = (pool_profile.is_some() && (device.state != "Shutdown" || pool.is_none()))
                || (device.name.starts_with(POOL_PREP_SIM_PREFIX) && !pool.is_some_and(|pool| pool.busy()));
            let stale = lease_id_of_simulator(&device.name).is_some_and(|lease| !live.contains(lease))
                || (device.name == WARM_SIM_NAME && self.warming.borrow().is_none())
                || stale_pool;
            if stale {
                self.delete_simulator(link, &device.udid, signal).await?;
            } else if let Some(profile) = pool_profile {
                adopted.push(PoolSim { profile_id: profile.to_owned(), udid: device.udid, runtime_id: device.runtime_id });
            }
        }
        self.with_pool(|pool| pool.adopt(adopted));
        let uploads = &self.layout(link).uploads;
        let params = BoxFsRmParams { path: uploads.clone(), recursive: Some(true), force: Some(true) };
        let _ = link.request(box_methods::FsRm, params, BoxRequestOptions::default()).await;
        let _ = make_dir(link, uploads).await;
        Ok(())
    }

    /// Build and launch agent-device's XCTest runner once (first use takes ~30 s): a scratch simulator opens Settings and takes an
    /// interactive snapshot through this host's agent-device daemon, then is deleted. Background; a failure only means the first agent
    /// snapshot is slow.
    fn start_warm(&self, link: &Rc<dyn BoxConnection>) {
        if self.warmed.get() || self.warming.borrow().is_some() {
            return;
        }
        let (this, link, stopped) = (self.rc(), link.clone(), self.prepare_abort.borrow().signal());
        let warming = rt::spawn(async move {
            match this.warm_runner(&*link, &stopped).await {
                Ok(()) => this.warmed.set(true),
                Err(error) => this.warn(format!("warming agent-device on {} failed", this.id), error.message()),
            }
            *this.warming.borrow_mut() = None;
            this.with_pool(|pool| pool.kick());
        });
        if !warming.is_settled() {
            *self.warming.borrow_mut() = Some(warming);
        }
    }

    async fn warm_runner(&self, link: &dyn BoxConnection, stopped: &AbortSignal) -> rt::Result<()> {
        let probe = self.probe.borrow().clone();
        let Some((probe, node)) = probe.as_ref().and_then(|probe| Some((probe, probe.node_path.as_deref()?))) else { return Ok(()) };
        let layout = self.layout(link);
        // Once per box (not per daemon start: a second warm-up beside booting leases doubles their boot time on a 6 vCPU Mac): its
        // marker names the agent-device and Xcode it was built for. A Blacksmith box that restored the runner cache (keyed by both)
        // needs none.
        let marker = posix::join(&[&layout.root, "apple-runner-warmed"]);
        let version = &DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice];
        let built = format!("agent-device {version}; {}", probe.xcode.as_deref().unwrap_or("Xcode"));
        if read_small_file(link, &marker).await.is_some_and(|text| str16::trim(&text) == built) {
            return Ok(());
        }
        let mut restored = false;
        if !self.is_byo() {
            let params = BoxFsStatParams { path: posix::join(&[&link.sys().home, APPLE_RUNNER_BUILD_DIR]), follow_symlinks: None };
            let stat = link.request(box_methods::FsStat, params, BoxRequestOptions::default()).await;
            restored = stat.ok().flatten().is_some_and(|stat| stat.kind == BoxFsKind::Dir);
        }
        if !restored {
            self.build_runner(link, probe, node, &layout, stopped).await?;
        }
        link.write_file(&marker, format!("{built}\n").into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs: None }).await
    }

    async fn build_runner(&self, link: &dyn BoxConnection, probe: &RemoteProbe, node: &str, layout: &RemoteLayout, stopped: &AbortSignal) -> rt::Result<()> {
        let signal = AbortSignal::any(&[AbortSignal::timeout(TIMING.warm_ms), stopped.clone()]);
        let catalog = self.sim_catalog(link, &signal).await?;
        let target = newest_iphone_target(&catalog).ok_or_else(|| Error::new("no iOS runtime with an iPhone simulator"))?;
        let create = ["create", WARM_SIM_NAME, &target.device_type_id, &target.runtime_id];
        signal.throw_if_aborted()?;
        // Not aborted: only its answer names the simulator to delete.
        let created = self.simctl(link, &create, None, TIMING.command_ms).await?;
        let udid = str16::trim(&created.stdout);
        let warmed = self.open_settings(link, probe, node, layout, udid, &signal).await;
        let _ = self.delete_simulator(link, udid, &AbortSignal::timeout(TIMING.command_ms)).await;
        warmed
    }

    async fn open_settings(&self, link: &dyn BoxConnection, probe: &RemoteProbe, node: &str, layout: &RemoteLayout, udid: &str, signal: &AbortSignal) -> rt::Result<()> {
        self.simctl(link, &["boot", udid], Some(signal), TIMING.command_ms).await?;
        self.simctl(link, &["bootstatus", udid, "-b"], Some(signal), TIMING.boot_status_ms).await?;
        let env = agent_device_env(layout, &remote_env(probe));
        let agent_device = async |args: &[&str]| {
            let all = [&[layout.agent_device_entry.as_str()], args].concat();
            let spec = BoxExecOptions {
                command: node.to_owned(),
                args: strings(&all),
                env: Some(env.clone()),
                cwd: Some(layout.root.clone()),
                ..Default::default()
            };
            let limits = ExecRemoteOptions { signal: Some(signal.clone()), ..Default::default() };
            let result = exec_remote(link, spec, limits).await?;
            if result.exit_code != 0 {
                return Err(Error::new(format!("agent-device {} failed: {}", args[0], output_tail(output_of(&result), None))));
            }
            Ok(())
        };
        agent_device(&["open", "com.apple.Preferences", "--platform", "ios", "--udid", udid, "--session", "orq-warm"]).await?;
        agent_device(&["snapshot", "-i", "--session", "orq-warm"]).await?;
        let _ = agent_device(&["close", "--session", "orq-warm"]).await;
        Ok(())
    }
}

/// The pool makes its simulators through its host.
struct PoolOps(Weak<BoxDeviceHost>);
#[async_trait(?Send)]
impl SimPoolOps for PoolOps {
    async fn make(&self, profile_id: &str, signal: &AbortSignal) -> rt::Result<PoolSim> {
        let host = self.0.upgrade().ok_or_else(host_gone)?;
        let link = host.require_link()?;
        host.make_pool_simulator(&*link, profile_id, signal).await
    }
}

fn host_gone() -> Error {
    Error::new("The host is gone")
}

// simslim: install, pool, capacity
impl BoxDeviceHost {
    /// Install the pinned simslim (skipped when the tools cache restored it), write the slim profile and read the Mac's RAM. Never fails
    /// the prepare: without simslim, simulators boot stock.
    async fn ensure_simslim(&self, link: &dyn BoxConnection, probe: &RemoteProbe, layout: &RemoteLayout, signal: &AbortSignal) -> rt::Result<()> {
        self.host_bytes.set(self.read_host_bytes(link, signal).await);
        if let Err(error) = self.install_simslim(link, probe, layout, signal).await {
            if signal.aborted() {
                return Err(error);
            }
            *self.slim.borrow_mut() = None;
            *self.slim_check.borrow_mut() = Some((false, format!("Not installed ({}): simulators run stock", error.message())));
            self.warn(format!("installing simslim on {} failed; simulators boot stock", self.id), error.message());
        }
        Ok(())
    }

    async fn install_simslim(&self, link: &dyn BoxConnection, probe: &RemoteProbe, layout: &RemoteLayout, signal: &AbortSignal) -> rt::Result<()> {
        let mut env = remote_env(probe);
        env.insert("TOOLS".to_owned(), layout.tools.clone());
        let spec = shell(&[&SIMSLIM_INSTALL_SCRIPT, "simslim-install"], Some(env));
        let result = exec_remote(link, spec, within(Some(signal), TIMING.command_ms)).await?;
        let install = if result.exit_code == 0 { parse_simslim_install(&result.stdout) } else { None };
        if let Some(SimslimInstall::Unsupported { reason }) = &install {
            *self.slim.borrow_mut() = None;
            *self.slim_check.borrow_mut() = Some((true, format!("Not used on this Mac ({reason}): simulators run stock")));
            return Ok(());
        }
        if !is_pinned_simslim(install.as_ref()) {
            return Err(Error::new(failure_of(&result)));
        }
        let profile_path = simslim_profile_path(&layout.root);
        link.write_file(&profile_path, ORQ_SLIM_PROFILE_JSON.to_owned().into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs: None }).await?;
        *self.slim.borrow_mut() = Some((simslim_bin(&layout.tools), profile_path));
        *self.slim_check.borrow_mut() = Some((true, SIMSLIM_RELEASE.version.to_owned()));
        if !self.is_byo() && self.sim_pool.borrow().is_none() {
            let pool = self.create_pool(DEFAULT_SIM_POOL_SIZE);
            *self.sim_pool.borrow_mut() = Some(pool);
        }
        Ok(())
    }

    async fn read_host_bytes(&self, link: &dyn BoxConnection, signal: &AbortSignal) -> Option<i64> {
        let spec = BoxExecOptions { command: "/usr/sbin/sysctl".to_owned(), args: strings(&["-n", "hw.memsize"]), ..Default::default() };
        let result = exec_remote(link, spec, within(Some(signal), TIMING.command_ms)).await.ok()?;
        let bytes = rt::num::number(str16::trim(&result.stdout));
        (result.exit_code == 0 && bytes.is_finite() && bytes > 0.0).then_some(bytes as i64)
    }

    async fn run_simslim(&self, link: &dyn BoxConnection, args: Vec<String>, signal: Option<&AbortSignal>, timeout_ms: i64) -> rt::Result<RemoteResult> {
        let bin = self.slim.borrow().as_ref().map(|(bin, _)| bin.clone());
        let command = bin.ok_or_else(|| unavailable(format!("simslim is not installed on {}.", self.deps.label)))?;
        let mut env = self.env().unwrap_or_default();
        env.extend(SIMSLIM_ENV.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        exec_remote(link, BoxExecOptions { command, args, env: Some(env), ..Default::default() }, within(signal, timeout_ms)).await
    }

    fn create_pool(&self, size: usize) -> Rc<SimPool> {
        let (targets, idle, exclusive) = (self.this.clone(), self.this.clone(), self.this.clone());
        SimPool::new(SimPoolDeps {
            size,
            logger: self.deps.logger.clone(),
            targets: Rc::new(move || {
                let Some(host) = targets.upgrade() else { return Vec::new() };
                let enabled = (host.deps.settings)().ios.profiles;
                let leased = host.pool_profiles.borrow();
                let wanted: IndexSet<&String> = enabled.first().into_iter().chain(leased.iter()).filter(|id| enabled.contains(id)).collect();
                wanted.into_iter().cloned().collect()
            }),
            idle: Rc::new(move || {
                idle.upgrade().is_some_and(|host| {
                    host.is_ready() && host.lease_boots.get() == 0 && host.boots_running.get() == 0 && host.warming.borrow().is_none() && !host.draining()
                })
            }),
            exclusive: Rc::new(move |signal, work| {
                let host = exclusive.upgrade();
                Box::pin(async move { host.ok_or_else(host_gone)?.one_boot_at_a_time(&signal, || (), work).await })
            }),
            ops: Rc::new(PoolOps(self.this.clone())),
        })
    }

    /// Create `orq-poolprep-<id>`, slim it (one boot, back to shut down), name it `orq-pool-<profile>.<id>`.
    async fn make_pool_simulator(&self, link: &dyn BoxConnection, profile_id: &str, signal: &AbortSignal) -> rt::Result<PoolSim> {
        let profile = device_profile(profile_id).filter(|_| self.slim.borrow().is_some());
        let profile = profile.ok_or_else(|| Error::new(format!("no profile {profile_id} or no simslim")))?;
        let catalog = self.sim_catalog(link, signal).await?;
        let target = pick_simulator_target(&catalog, profile.sim_device_types.as_deref(), None).filter(|target| slimmable_ios(&target.os_version));
        let target = target.ok_or_else(|| Error::new(format!("no iOS 18.5+ simulator for {}", profile.label)))?;
        let id = str16::slice(&random_uuid(), 0, 8).into_owned();
        let udid = self.create_simulator(link, &format!("{POOL_PREP_SIM_PREFIX}{id}"), &target, signal).await?;
        if let Err(error) = self.slim_for_pool(link, &udid, &pool_simulator_name(profile_id, &id), signal).await {
            let _ = self.delete_simulator(link, &udid, &AbortSignal::timeout(TIMING.command_ms)).await;
            return Err(error);
        }
        Ok(PoolSim { udid, profile_id: profile_id.to_owned(), runtime_id: target.runtime_id })
    }

    async fn slim_for_pool(&self, link: &dyn BoxConnection, udid: &str, name: &str, signal: &AbortSignal) -> rt::Result<()> {
        let profile_path = self.slim_profile_path()?;
        let input = SimslimOnInput { udid, profile_path: &profile_path, preserve_boot_state: true, no_reboot: false };
        let slimmed = self.run_simslim(link, simslim_on_args(&input), Some(signal), TIMING.slim_ms).await?;
        if slimmed.exit_code != 0 {
            return Err(Error::new(format!("simslim on failed: {}", failure_of(&slimmed))));
        }
        self.simctl(link, &["rename", udid, name], Some(signal), TIMING.command_ms).await?;
        Ok(())
    }

    /// Fails once simslim is gone (a later prepare did not find it).
    fn slim_profile_path(&self) -> rt::Result<String> {
        let path = self.slim.borrow().as_ref().map(|(_, path)| path.clone());
        path.ok_or_else(|| Error::type_error("Cannot read properties of null (reading 'profilePath')"))
    }

    /// After a lease's slim boot: its overrides match the profile, else apply what is missing live (no reboot).
    async fn verify_slim(&self, link: &dyn BoxConnection, udid: &str) {
        if self.slim.borrow().is_none() {
            return;
        }
        if let Err(error) = self.repair_slim(link, udid).await {
            self.warn(format!("verifying {udid}'s slim state on {} failed", self.id), error.message());
        }
    }

    async fn repair_slim(&self, link: &dyn BoxConnection, udid: &str) -> rt::Result<()> {
        let args = simslim_verify_args(udid, &self.slim_profile_path()?);
        let verified = parse_simslim_verify(&self.run_simslim(link, args, None, TIMING.command_ms).await?.stdout);
        let Some(verified) = verified.filter(|verified| !verified.ok) else { return Ok(()) };
        let (missing, extra) = (verified.missing.len(), verified.extra.len());
        self.deps.logger.warn(&format!("[devices] {udid} on {} is not slim ({missing} missing, {extra} extra); slimming it live", self.id));
        let profile_path = self.slim_profile_path()?;
        let input = SimslimOnInput { udid, profile_path: &profile_path, preserve_boot_state: false, no_reboot: true };
        self.run_simslim(link, simslim_on_args(&input), None, TIMING.slim_ms).await?;
        Ok(())
    }

    /// A simulator booted or went: measure again, then refill the pool.
    fn after_device_change(&self, link: &Rc<dyn BoxConnection>) {
        let (this, sampled) = (self.rc(), self.sample_capacity(link));
        rt::spawn(async move {
            sampled.await;
            this.with_pool(|pool| pool.kick());
        })
        .detach();
    }

    /// `simslim top --json` (memory of every booted simulator) for `capacity`. It runs whether or not the answer is awaited.
    fn sample_capacity(&self, link: &Rc<dyn BoxConnection>) -> Promise<()> {
        if self.slim.borrow().is_none() || !link.connected() {
            return Promise::resolved(());
        }
        if let Some(sampling) = &*self.sampling.borrow() {
            return sampling.clone();
        }
        let (this, link) = (self.rc(), link.clone());
        let sampling = rt::spawn(async move {
            match this.run_simslim(&*link, simslim_top_args(), None, TIMING.command_ms).await {
                Ok(result) => {
                    if let Some(top) = if result.exit_code == 0 { parse_simslim_top(&result.stdout) } else { None } {
                        let before = this.capacity().total;
                        *this.top.borrow_mut() = Some(Rc::new(top));
                        if this.capacity().total != before {
                            this.emit_change();
                        }
                    }
                }
                Err(error) => this.warn(format!("measuring {}'s simulators failed", this.id), error.message()),
            }
            *this.sampling.borrow_mut() = None;
        });
        if !sampling.is_settled() {
            *self.sampling.borrow_mut() = Some(sampling.clone());
        }
        sampling
    }
}

/// How [`BoxDeviceHost::boot_and_attach`] boots: `Stock` boots it; `Slim` (a new simulator) slims it while shut down, which boots it
/// (stock when slimming fails); `Pooled` boots a pool simulator, already slim.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BootMode {
    Stock,
    Slim,
    Pooled,
}

/// `(step, label)` of a boot.
type BootProgress<'a> = &'a dyn Fn(&str, &str);

// Devices
impl BoxDeviceHost {
    async fn boot_new(
        &self,
        link: &Rc<dyn BoxConnection>,
        request: &DeviceBootRequest,
        target: &SimTarget,
        name: &str,
        signal: &AbortSignal,
        progress: BootProgress<'_>,
    ) -> rt::Result<DeviceBootResult> {
        let DeviceBootRequest { lease_id, profile, .. } = request;
        // A retry after a restart may find the lease's earlier simulator.
        for device in self.sim_devices(&**link, Some(signal)).await? {
            if device.name == name {
                self.delete_simulator(&**link, &device.udid, signal).await?;
            }
        }
        let slim = self.slim.borrow().is_some() && slimmable_ios(&target.os_version);
        let pooled = if slim { self.take_pooled(&**link, &profile.id, &target.runtime_id, name, signal).await? } else { None };
        let mode = if pooled.is_some() {
            BootMode::Pooled
        } else if slim {
            BootMode::Slim
        } else {
            BootMode::Stock
        };
        let udid = match pooled {
            Some(udid) => udid,
            None => self.create_simulator(&**link, name, target, signal).await?,
        };
        self.lease_profiles.borrow_mut().insert(lease_id.clone(), profile.id.clone());
        if let Err(error) = self.boot_and_attach(&**link, &udid, signal, progress, false, mode).await {
            self.lease_profiles.borrow_mut().shift_remove(lease_id);
            let _ = self.delete_simulator(&**link, &udid, &AbortSignal::timeout(TIMING.command_ms)).await;
            return Err(error);
        }
        self.emit_change();
        if slim {
            let (this, link, udid) = (self.rc(), link.clone(), udid.clone());
            rt::spawn(async move { this.verify_slim(&*link, &udid).await }).detach();
        }
        self.after_device_change(link);
        Ok(booted(udid, &profile.label, &target.os_version))
    }

    async fn create_simulator(&self, link: &dyn BoxConnection, name: &str, target: &SimTarget, signal: &AbortSignal) -> rt::Result<String> {
        let args = ["create", name, &target.device_type_id, &target.runtime_id];
        let created = self.simctl(link, &args, Some(signal), TIMING.command_ms).await?;
        let udid = str16::trim(&created.stdout);
        if !rt::re!(r"^[0-9A-F-]{36}$", "i").test(udid) {
            return Err(unavailable(format!("simctl create returned no simulator id on {}.", self.deps.label)));
        }
        Ok(udid.to_owned())
    }

    /// A ready pool simulator of the profile renamed for the lease, or `None` (none, or the rename failed).
    async fn take_pooled(&self, link: &dyn BoxConnection, profile_id: &str, runtime_id: &str, name: &str, signal: &AbortSignal) -> rt::Result<Option<String>> {
        let taken = self.sim_pool.borrow().as_ref().and_then(|pool| pool.take(profile_id, runtime_id));
        let Some(sim) = taken else { return Ok(None) };
        let rename = strings(&["rename", &sim.udid, name]);
        let renamed = self.try_simctl(link, &rename, within(Some(signal), TIMING.command_ms)).await?;
        if renamed.exit_code == 0 {
            return Ok(Some(sim.udid));
        }
        self.warn(format!("renaming pool simulator {} on {} failed", sim.udid, self.id), &output_tail(&renamed.stderr, None));
        let _ = self.delete_simulator(link, &sim.udid, signal).await;
        Ok(None)
    }

    async fn attach_existing(
        &self,
        link: &Rc<dyn BoxConnection>,
        device_id: &str,
        fresh: bool,
        signal: &AbortSignal,
        progress: BootProgress<'_>,
    ) -> rt::Result<DeviceBootResult> {
        let device = self.sim_devices(&**link, Some(signal)).await?.into_iter().find(|entry| entry.udid == device_id);
        let device = device.ok_or_else(|| {
            let message = format!("{} has no simulator {device_id}.", self.deps.label);
            Error::from(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceNotFound, message))
        })?;
        let running = device.state == "Booted";
        if fresh && running {
            let message = format!("{} is already running; open a new one instead.", device.name);
            return Err(DeviceError::new(DeviceErrorCodeOrGeneric::DeviceBusy, message).into());
        }
        self.boot_and_attach(&**link, &device.udid, signal, progress, running, BootMode::Stock).await?;
        Ok(booted(device.udid, &device.name, &device.os_version))
    }

    async fn boot_and_attach(
        &self,
        link: &dyn BoxConnection,
        udid: &str,
        signal: &AbortSignal,
        progress: BootProgress<'_>,
        booted: bool,
        mode: BootMode,
    ) -> rt::Result<()> {
        let queued = || progress("boot-queue", "Waiting for another device on this host to finish booting");
        self.one_boot_at_a_time(signal, queued, async {
            let slim = self.slim.borrow().as_ref().map(|(_, path)| path.clone()).filter(|_| !booted && mode == BootMode::Slim);
            if let Some(profile_path) = slim {
                progress("boot", "Booting iOS (slim)");
                self.boot_slim(link, udid, &profile_path, signal).await?;
            } else if !booted {
                progress("boot", "Booting iOS");
                self.simctl(link, &["boot", udid], Some(signal), TIMING.command_ms).await?;
            }
            self.simctl(link, &["bootstatus", udid, "-b"], Some(signal), TIMING.boot_status_ms).await?;
            progress("first-frame", "Waiting for the home screen");
            self.wait_for_frame(link, udid, signal).await
        })
        .await?;
        progress("connect-video", "Connecting the video");
        self.hub_post("/vendor/serve-sim/grid/api/start", udid, signal, TIMING.stream_start_ms).await
    }

    /// Slims it while shut down, which boots it; boots it stock when that fails.
    async fn boot_slim(&self, link: &dyn BoxConnection, udid: &str, profile_path: &str, signal: &AbortSignal) -> rt::Result<()> {
        let input = SimslimOnInput { udid, profile_path, preserve_boot_state: false, no_reboot: false };
        let slimmed = self.run_simslim(link, simslim_on_args(&input), Some(signal), TIMING.slim_ms).await?;
        if slimmed.exit_code == 0 {
            return Ok(());
        }
        self.warn(format!("slimming {udid} on {} failed; booting it stock", self.id), &output_tail(output_of(&slimmed), None));
        let boot = self.try_simctl(link, &strings(&["boot", udid]), within(Some(signal), TIMING.command_ms)).await?;
        if boot.exit_code != 0 && !rt::re!(r"current state: Booted", "i").test(&boot.stderr) {
            return Err(unavailable(format!("simctl boot failed on {}: {}", self.deps.label, failure_of(&boot))));
        }
        Ok(())
    }

    /// Cold boots run one at a time per host: two at once saturate a 6 vCPU Mac (integration run: ~70 s each instead of ~37 s), so
    /// queueing gets the first device ready sooner at the same total. `run` starts only once its turn came.
    async fn one_boot_at_a_time(&self, signal: &AbortSignal, on_queued: impl FnOnce(), run: impl Future<Output = rt::Result<()>>) -> rt::Result<()> {
        let previous = self.boot_queue.borrow().clone();
        let release = Deferred::new();
        let (before, mine) = (previous.clone(), release.promise());
        *self.boot_queue.borrow_mut() = rt::spawn(async move {
            before.await;
            mine.await;
        });
        if self.boots_running.get() > 0 {
            on_queued();
        }
        self.boots_running.set(self.boots_running.get() + 1);
        // A signal aborted before this does not end the wait: the first command does.
        let turn: Deferred<rt::Result<()>> = Deferred::new();
        let cancelled = turn.clone();
        let abort = signal.on_abort(move |reason| {
            cancelled.resolve(Err(reason.clone()));
        });
        let came = turn.clone();
        rt::spawn(async move {
            previous.await;
            came.resolve(Ok(()));
        })
        .detach();
        let turn = turn.promise().await;
        signal.off(abort);
        let done = match turn {
            Ok(()) => run.await,
            Err(reason) => Err(reason),
        };
        self.boots_running.set(self.boots_running.get() - 1);
        release.resolve(());
        done
    }

    /// Until a screenshot is a rendered screen, not the boot logo (bounded: the boot goes on after [`BoxHostTiming::frame_wait_ms`]).
    async fn wait_for_frame(&self, link: &dyn BoxConnection, udid: &str, signal: &AbortSignal) -> rt::Result<()> {
        let started = now_ms();
        let file = posix::join(&[&self.layout(link).root, &format!("frame-{udid}.png")]);
        loop {
            let spec = shell(&[FRAME_SIZE_SCRIPT, "frame", udid, &file], None);
            let result = exec_remote(link, spec, within(Some(signal), TIMING.command_ms)).await?;
            let bytes = rt::num::number(str16::trim(&result.stdout));
            let bytes = if bytes.is_nan() { 0.0 } else { bytes };
            if is_real_frame(bytes) {
                return Ok(());
            }
            if now_ms() - started >= TIMING.frame_wait_ms {
                let (seconds, last) = (TIMING.frame_wait_ms / 1000, rt::num::to_string(bytes));
                let id = &self.id;
                self.deps.logger.warn(&format!("[devices] {udid} on {id} showed no rendered frame within {seconds} s (last {last} bytes); going on"));
                return Ok(());
            }
            // simctl has no "first frame" signal: look again shortly.
            delay(TIMING.frame_poll_ms, Some(signal)).await.map_err(|reason| node_abort_error(Some(reason)))?;
        }
    }

    /// Stop the hub's capture of the device (before `simctl shutdown`), then shut it down.
    async fn stop_device(&self, link: &dyn BoxConnection, udid: &str, signal: &AbortSignal) -> rt::Result<()> {
        if self.hub.borrow().is_some() {
            let _ = self.hub_post("/vendor/serve-sim/grid/api/shutdown", udid, signal, TIMING.command_ms).await;
        }
        let result = self.try_simctl(link, &strings(&["shutdown", udid]), within(Some(signal), TIMING.command_ms)).await?;
        if result.exit_code != 0 && !rt::re!(r"current state: Shutdown", "i").test(&result.stderr) {
            return Err(unavailable(format!("Shutting down {udid} failed: {}", output_tail(&result.stderr, None))));
        }
        Ok(())
    }
}

// Internals
impl BoxDeviceHost {
    fn rc(&self) -> Rc<Self> {
        // `new` only hands out an `Rc`.
        self.this.upgrade().unwrap_or_else(|| unreachable!("called through its Rc"))
    }

    fn is_byo(&self) -> bool {
        self.deps.kind == DeviceHostKind::Byo
    }

    fn platform_enabled(&self) -> bool {
        (self.deps.settings)().ios.enabled
    }

    fn leased(&self) -> i64 {
        (self.deps.active_leases)().len() as i64
    }

    fn simulator_capacity(&self, leased: i64, other_bytes: Option<f64>) -> SimCapacity {
        let top = self.top.borrow().clone();
        simulator_capacity(&SimCapacityInput {
            setting_cap: (self.deps.settings)().ios.max_simulators_per_host,
            host_bytes: self.host_bytes.get(),
            slim: self.slim.borrow().is_some(),
            top: top.as_deref(),
            leased,
            other_bytes,
        })
    }

    fn with_pool(&self, f: impl FnOnce(&SimPool)) {
        let pool = self.sim_pool.borrow().clone();
        if let Some(pool) = pool {
            f(&pool);
        }
    }

    fn warn(&self, what: String, detail: &str) {
        self.deps.logger.warn(&format!("[devices] {what} {detail}"));
    }

    fn work_on(&self, check: &str) {
        *self.working.borrow_mut() = Some(check.to_owned());
    }

    fn checks(&self) -> Vec<DeviceReadinessCheck> {
        let probe = self.probe.borrow().clone();
        let tools = self.tool_versions.borrow().clone();
        let working = self.working.borrow().clone();
        let local_cli = self.local_cli.borrow().is_some();
        let slim = self.slim_check.borrow().clone();
        let (hub, agent) = (self.hub.borrow().is_some(), self.agent.borrow().is_some());
        let check = |id: &str, label: &str, ok: bool, detail: String, fix: Option<&str>| DeviceReadinessCheck {
            id: id.to_owned(),
            label: label.to_owned(),
            state: if working.as_deref() == Some(id) {
                DeviceReadinessState::Working
            } else if ok {
                DeviceReadinessState::Ok
            } else {
                DeviceReadinessState::Missing
            },
            detail: Some(detail),
            fix_action_id: fix.map(str::to_owned),
        };
        let (not_checked, not_installed) = ("Not checked yet", "Not installed");
        let of_probe = |read: fn(&RemoteProbe) -> Option<String>| {
            probe.as_ref().map_or_else(|| not_checked.to_owned(), |probe| read(probe).unwrap_or_else(|| not_installed.to_owned()))
        };
        let tool = |name: DeviceToolName, installed: fn(&ToolVersions) -> &Option<String>| {
            let wanted = &DEVICE_TOOL_VERSIONS[&name];
            let version = tools.as_ref().and_then(|tools| installed(tools).as_ref());
            let current = version == Some(wanted);
            let detail = match version.filter(|version| !version.is_empty()) {
                Some(version) if current => version.clone(),
                Some(version) => format!("{version} (needs {wanted})"),
                None if tools.is_some() => not_installed.to_owned(),
                None => not_checked.to_owned(),
            };
            let name = name.as_str();
            let mut check = check(&format!("tool:{name}"), name, current, detail, Some(BOX_FIX_ACTIONS.tools));
            // Both are installed in one go.
            if working.as_deref() == Some("tool:expo-device-hub") {
                check.state = DeviceReadinessState::Working;
            }
            check
        };
        let node_ok = probe.as_ref().is_some_and(|probe| probe.node_major.unwrap_or(0) >= 22);
        let xcode_ok = probe.as_ref().is_some_and(|probe| probe.os == "Darwin" && probe.simctl);
        let local = if local_cli { DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice].clone() } else { not_installed.to_owned() };
        let slim_ok = slim.as_ref().is_some_and(|(ok, _)| *ok);
        let slim_detail = slim.map_or_else(|| not_checked.to_owned(), |(_, detail)| detail);
        let running = |running: bool| if running { "Running" } else { "Not running" }.to_owned();
        vec![
            check("node", "Node.js 22 or newer", node_ok, of_probe(|probe| probe.node_version.clone()), None),
            check("xcode", "Xcode with iOS simulators", xcode_ok, of_probe(|probe| probe.xcode.clone()), None),
            tool(DeviceToolName::ExpoDeviceHub, |tools| &tools.0),
            tool(DeviceToolName::AgentDevice, |tools| &tools.1),
            check("tool:agent-device-local", "agent-device on this machine", local_cli, local, Some(BOX_FIX_ACTIONS.tools)),
            check("tool:simslim", "simslim (slim simulators)", slim_ok, slim_detail, Some(BOX_FIX_ACTIONS.tools)),
            check("hub", "Device hub", hub, running(hub), Some(BOX_FIX_ACTIONS.hub)),
            check("agent-device", "agent-device daemon", agent, running(agent), Some(BOX_FIX_ACTIONS.agent)),
        ]
    }

    fn require_link(&self) -> rt::Result<Rc<dyn BoxConnection>> {
        (self.deps.connection)().filter(|link| link.connected()).ok_or_else(|| {
            unavailable(format!("{} is unreachable right now; its devices keep running. Try again shortly.", self.deps.label))
        })
    }

    fn require_ready(&self) -> rt::Result<Rc<dyn BoxConnection>> {
        let link = self.require_link()?;
        if self.phase.get() != Phase::Ready || self.hub.borrow().is_none() {
            let state = self.state();
            let why = state.detail.unwrap_or_else(|| state.status.as_str().to_owned());
            return Err(not_ready(format!("{} is not ready yet ({why}).", self.deps.label)));
        }
        Ok(link)
    }

    /// The probed environment's; `None` before a probe.
    fn env(&self) -> Option<Env> {
        self.probe.borrow().as_deref().map(remote_env)
    }

    /// `xcrun simctl …`, whatever its exit code.
    async fn try_simctl(&self, link: &dyn BoxConnection, args: &[String], limits: ExecRemoteOptions) -> rt::Result<RemoteResult> {
        let args = std::iter::once("simctl".to_owned()).chain(args.iter().cloned()).collect();
        exec_remote(link, BoxExecOptions { command: "xcrun".to_owned(), args, env: self.env(), ..Default::default() }, limits).await
    }

    async fn simctl(&self, link: &dyn BoxConnection, args: &[&str], signal: Option<&AbortSignal>, timeout_ms: i64) -> rt::Result<RemoteResult> {
        let result = self.try_simctl(link, &strings(args), within(signal, timeout_ms)).await?;
        if result.exit_code != 0 {
            return Err(unavailable(format!("simctl {} failed on {}: {}", args[0], self.deps.label, failure_of(&result))));
        }
        Ok(result)
    }

    async fn sim_catalog(&self, link: &dyn BoxConnection, signal: &AbortSignal) -> rt::Result<SimCatalog> {
        let args = ["list", "-j", "devicetypes", "runtimes"];
        parse_sim_catalog(&self.simctl(link, &args, Some(signal), TIMING.command_ms).await?.stdout)
    }

    async fn sim_devices(&self, link: &dyn BoxConnection, signal: Option<&AbortSignal>) -> rt::Result<Vec<SimDevice>> {
        parse_sim_devices(&self.simctl(link, &["list", "-j", "devices"], signal, TIMING.command_ms).await?.stdout)
    }

    async fn delete_simulator(&self, link: &dyn BoxConnection, udid: &str, signal: &AbortSignal) -> rt::Result<()> {
        for verb in ["shutdown", "delete"] {
            self.try_simctl(link, &strings(&[verb, udid]), within(Some(signal), TIMING.command_ms)).await?;
        }
        Ok(())
    }

    /// `POST {udid}` to the hub.
    async fn hub_post(&self, path: &str, udid: &str, signal: &AbortSignal, timeout_ms: i64) -> rt::Result<()> {
        let Some((origin, token)) = self.hub_origin().zip(self.hub_token().filter(|token| !token.is_empty())) else {
            return Err(unavailable(format!("The device hub on {} is not running.", self.deps.label)));
        };
        let init = RequestInit {
            method: Some("POST".to_owned()),
            headers: [("authorization", format!("Bearer {token}")), ("content-type", "application/json".to_owned())].into(),
            body: json::stringify(&json!({ "udid": udid })).into(),
            signal: Some(AbortSignal::any(&[signal.clone(), AbortSignal::timeout(timeout_ms)])),
            ..Default::default()
        };
        let response = (self.fetch)(format!("{origin}{path}"), init).await?;
        // Not JSON: judged by the status alone.
        let parsed = json::parse(&response.text().await?).unwrap_or(Value::Null);
        if !response.ok() || parsed.get("ok") == Some(&Value::Bool(false)) {
            let error = parsed.get("error").and_then(Value::as_str).map(|error| format!(": {}", str16::slice(error, 0, 300)));
            let (action, status, error) = (posix::basename(path), response.status(), error.unwrap_or_default());
            return Err(unavailable(format!("The device hub refused {action} (HTTP {status}{error}).")));
        }
        Ok(())
    }

    async fn healthy(&self, host_port: u16, route: &str) -> bool {
        let init = RequestInit { signal: Some(AbortSignal::timeout(5_000)), ..Default::default() };
        let Ok(response) = (self.fetch)(format!("http://127.0.0.1:{host_port}{route}"), init).await else { return false };
        let _ = response.bytes().await;
        response.ok()
    }

    fn hub_lost(&self, reason: &str) {
        let this = self.rc();
        rt::spawn(async move { this.close_hub().await }).detach();
        if self.phase.get() == Phase::Ready {
            self.set_phase(Phase::NeedsSetup, Some(&format!("{reason} It starts again when a device is opened.")));
        }
    }

    fn agent_lost(&self) {
        let this = self.rc();
        rt::spawn(async move { this.close_agent().await }).detach();
        if self.phase.get() == Phase::Ready {
            self.set_phase(Phase::NeedsSetup, Some("agent-device stopped. It starts again when a device is opened."));
        }
    }

    async fn close_hub(&self) {
        let hub = self.hub.take();
        if let Some(hub) = hub {
            let _ = hub.forwarded.forward.close().await;
        }
    }

    async fn close_agent(&self) {
        let agent = self.agent.take();
        if let Some(agent) = agent {
            let _ = agent.forward.close().await;
        }
    }

    async fn remove_config(&self) {
        let path = self.config_path.borrow().clone();
        if let Some(path) = path {
            let _ = remove_agent_device_config(&path).await;
        }
    }

    fn set_phase(&self, phase: Phase, detail: Option<&str>) {
        if self.disposed.get() {
            return;
        }
        let changed = phase != self.phase.get() || detail != self.detail.borrow().as_deref();
        self.phase.set(phase);
        *self.detail.borrow_mut() = detail.map(str::to_owned);
        if changed {
            self.emit_change();
        }
    }

    /// A new detail line while preparing (the host summary shows it).
    fn set_detail(&self, detail: &str) {
        *self.detail.borrow_mut() = Some(detail.to_owned());
        self.emit_change();
    }

    fn step(&self, step: &str, label: &str, state: DeviceHostProgressState, percent: i64, detail: Option<&str>) {
        let progress = DeviceHostProgress::new(step, label, state);
        self.emit_progress(&DeviceHostProgress { percent: Some(percent as f64), detail: detail.map(str::to_owned), ..progress });
    }

    fn emit_progress(&self, progress: &DeviceHostProgress) {
        let listeners = self.progress_listeners.borrow().clone();
        for listener in listeners {
            listener(progress.clone());
        }
    }
}

/// What a box being set up is doing now (its running setup step).
pub fn provisioning_detail(record: &StoredBox) -> String {
    let running = record.setup.iter().flatten().find(|step| step.state == "running");
    match running.map(|step| step.id.as_str()) {
        Some("create") => {
            let kind = if record.kind == "macos" { "Mac" } else { "Linux" };
            format!("Renting a {kind} host ({})…", record.size_label.as_ref().unwrap_or(&record.size))
        }
        Some("connect") => "Waiting for the host to start…".to_owned(),
        Some("devices") => {
            let message = running.and_then(|step| step.message.as_ref()?.as_deref()).filter(|message| !message.is_empty());
            message.map_or_else(|| "Preparing the host…".to_owned(), |message| format!("Preparing: {message}"))
        }
        _ => "Setting up the host…".to_owned(),
    }
}

fn booted(udid: String, name: &str, os_version: &str) -> DeviceBootResult {
    DeviceBootResult {
        stream: DeviceStreamInfo { kind: DeviceStreamKind::ServeSim, device_param: udid.clone() },
        device_id: udid,
        name: name.to_owned(),
        os_version: format!("iOS {os_version}"),
        screen: None,
    }
}

async fn make_dir(link: &dyn BoxConnection, path: &str) -> rt::Result<()> {
    let params = BoxFsMkdirParams { path: path.to_owned(), recursive: Some(true), mode: Some(0o700) };
    link.request(box_methods::FsMkdir, params, BoxRequestOptions::default()).await
}

/// The hub's detached process, running or not.
async fn hub_process(link: &dyn BoxConnection) -> rt::Result<Option<BoxDetachedProcInfo>> {
    let procs = link.request(box_methods::ProcList, BoxNoParams::default(), BoxRequestOptions::default()).await?;
    Ok(procs.into_iter().find(|proc| proc.proc_id == HUB_PROC_ID))
}

async fn release_hub_process(link: &dyn BoxConnection) -> rt::Result<()> {
    let params = BoxProcReleaseParams { proc_id: HUB_PROC_ID.to_owned() };
    link.request(box_methods::ProcRelease, params, BoxRequestOptions::default()).await
}

/// The paths of the hub's state files; none when its state dir cannot be read.
async fn hub_state_files(link: &dyn BoxConnection, layout: &RemoteLayout) -> Vec<String> {
    let params = BoxPathParams { path: layout.hub_state.clone() };
    let entries = link.request(box_methods::FsReaddir, params, BoxRequestOptions::default()).await.unwrap_or_default();
    let states = entries.iter().filter(|entry| rt::re!(r"^server-\d+\.json$").test(&entry.name));
    states.map(|entry| posix::join(&[&layout.hub_state, &entry.name])).collect()
}

async fn read_small_file(link: &dyn BoxConnection, path: &str) -> Option<String> {
    let options = BoxReadFileOptions { length: Some(256 * 1024), ..Default::default() };
    link.read_file(path, options).await.ok()?.collect_text().await.ok()
}

fn box_port(port: i64) -> rt::Result<u16> {
    u16::try_from(port).map_err(|_| Error::new(format!("{port} is not a port")))
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `/bin/sh -c <script> …`.
fn shell(script_and_args: &[&str], env: Option<Env>) -> BoxExecOptions {
    let args = std::iter::once("-c").chain(script_and_args.iter().copied()).map(str::to_owned).collect();
    BoxExecOptions { command: "/bin/sh".to_owned(), args, env, ..Default::default() }
}

fn within(signal: Option<&AbortSignal>, timeout_ms: i64) -> ExecRemoteOptions {
    ExecRemoteOptions { signal: signal.cloned(), timeout_ms: Some(timeout_ms), on_line: None }
}

/// What a command said: its stderr, else its stdout.
fn output_of(result: &RemoteResult) -> &str {
    if result.stderr.is_empty() { &result.stdout } else { &result.stderr }
}

fn or_exit(tail: String, exit_code: i64) -> String {
    if tail.is_empty() { format!("exit {exit_code}") } else { tail }
}

fn failure_of(result: &RemoteResult) -> String {
    or_exit(output_tail(output_of(result), None), result.exit_code)
}

fn unavailable(message: String) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, message).into()
}

fn not_ready(message: String) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::PlatformNotReady, message).into()
}

fn invalid(message: String) -> Error {
    DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, message).into()
}

#[cfg(test)]
#[path = "host_test.rs"]
mod host_test;
#[cfg(test)]
#[path = "simslim_host_test.rs"]
mod simslim_host_test;
