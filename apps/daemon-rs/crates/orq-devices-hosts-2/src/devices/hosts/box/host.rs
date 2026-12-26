//! Port of apps/daemon/src/devices/hosts/box/host.ts: one box device host (devices spec §6.3), a rented Mac (`kind: "box"`, box purpose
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
use super::shared_load::MachineDeviceLoad;
use super::sim_pool::SimPool;
use super::simslim::SimslimTop;
use crate::devices::direct::machine_gate::DirectStreamGate;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostPoolInfo, DeviceHostReadiness, DeviceHostStreamInfo, DevicePlatform, DeviceSummary,
    DevicesSettings, MachineProblem,
};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHostForward};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease};
use orq_devices_1::devices::host::{
    AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceDirectStream, DeviceHost, DeviceHostState, DeviceHostTool,
    DeviceReleaseOptions, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use orq_devices_2::devices::toolchain::DeviceToolchain;
use orq_devices_hosts_1::devices::hosts::r#box::remote::{RemoteLayout, RemoteProbe};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fetch::{FetchFn, global_fetch};
use rt::stream::Readable;
use rt::{LocalBoxFuture, Promise};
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
    /// An own Mac: the stream gate for the viewer's direct routes (tailnet machines spec §4.5).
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
    /// The hub's and agent-device's installed versions; `None` until read.
    tool_versions: RefCell<Option<(Option<String>, Option<String>)>>,
    hub: RefCell<Option<HubRuntime>>,
    agent: RefCell<Option<Forwarded>>,
    config_path: RefCell<Option<String>>,
    /// The agent-device CLI on this machine (entry script), once found or installed.
    local_cli: RefCell<Option<String>>,
    checked_at: RefCell<Option<String>>,
    preparing: RefCell<Option<Promise<rt::Result<()>>>>,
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

    /// The agent-device CLI runs on this machine (this daemon's Node and the pinned install under `devices_tools_dir`) and reaches the
    /// box's daemon through the `--config` file's forwarded URL; refused until it is installed. The [`DeviceHost`] methods split the
    /// answer: `agent_device_command`, and the refusal in `agent_device_command_error`.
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

    /// The box's link came back or dropped, or its record changed.
    pub fn link_changed(&self) {
        self.emit_change();
    }

    /// Stop the hub and the agent-device daemon in the box (an idle own machine: never destroyed, its helpers stop). The next
    /// `ensure_ready` starts them again.
    pub async fn stop_helpers(&self) -> rt::Result<()> {
        todo!()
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
    /// Near its time limit a rented host drains: no new lease is placed on it (no Resume undoes it).
    fn pool(&self) -> Option<DeviceHostPoolInfo> {
        todo!()
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, _actions: Option<&[String]>) -> rt::Result<()> {
        todo!()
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
        todo!()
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
    /// Stop watching: the hub and simulators keep running in the box (a restart reattaches).
    async fn dispose(&self) -> rt::Result<()> {
        todo!()
    }
}
