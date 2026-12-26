//! Port of apps/daemon/src/devices/hosts/vphone/host.ts: a vphone research host (phase 3 §2.3), an owner's own Mac (a `byo` box with "Use for
//! device simulators" and "Virtual iPhones (research)" on) running real iOS in vphone-cli VMs. Reached only through its `BoxConnection`.
//!
//! - Readiness (`readiness.rs`) over `exec`; the template can be built as a setup job.
//! - Each lease gets its own machine `orq-<leaseId>`, cloned from the template with a new identity, launched headless and detached with
//!   `--api-listen 127.0.0.1:0` and a host-made `VPHONE_API_TOKEN` in its environment (never argv, never logged), its API port forwarded to
//!   this machine's loopback, and released by `vm stop` + `vm delete --force`.
//! - The token and port of each running machine live in a 0600 file under the devices runtime dir, so a restarted daemon reattaches.
//! - Video and input go through the [`VphoneBridge`] (serve-sim endpoints the panel speaks); agent actions and installs map onto vphoned RPCs
//!   (`agent_actions.rs`).
use super::agent_actions::VphoneScreenSize;
use super::bridge::{VphoneBridge, VphoneBridgeDevice, VphoneBridgeOptions};
use super::guest_client::VphoneGuestClient;
use super::readiness::VphoneProbe;
use super::snapshot::VphoneSnapshot;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DeviceCapacity, DeviceHostBoxInfo, DeviceHostKind, DeviceHostReadiness, DeviceHostStreamInfo, DevicePlatform, DeviceReadinessCheck, DeviceScreen,
    DeviceSummary, VPHONE_HOST_PREFIX, VPHONE_RESEARCH_LABEL, VPHONE_RESEARCH_NOTICE,
};
use orq_boxes_1::boxes::contracts::{BoxHostForward, BoxProcess};
use orq_config_3::config_pkg::{DevicesVphoneHostSettings, StoredDeviceLease};
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::{
    DeviceActionOutcome, DeviceActionRequest, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostState, DeviceHostTool,
    DeviceInstalledApp, DeviceReleaseOptions, DeviceResearchInfo, DeviceRunOptions, DeviceUploadedFile, ProgressFn,
};
use rt::Promise;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::stream::Readable;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub use super::cli::VphoneBoxLink;

/// What [`VphoneDeviceHost::new`] takes.
#[derive(Clone)]
pub struct VphoneHostDeps {
    pub box_id: String,
    /// The machine's name ("Studio Mac").
    pub machine_name: String,
    /// The box link, when the machine has ever connected.
    pub link: Rc<dyn Fn() -> Option<Rc<VphoneBoxLink>>>,
    /// `box()`.
    pub box_info: Rc<dyn Fn() -> DeviceHostBoxInfo>,
    /// This machine's research settings (read per call).
    pub settings: Rc<dyn Fn() -> DevicesVphoneHostSettings>,
    /// Leases on this host that are active now.
    pub active_leases: Rc<dyn Fn() -> Vec<StoredDeviceLease>>,
    /// 0700 directory for this host's machine records (port + token).
    pub state_dir: String,
    /// 0700 directory builds are staged in before they go to a VM.
    pub uploads_dir: String,
    pub logger: Rc<dyn Logger>,
}

/// One running research iPhone.
struct VphoneMachineRecord {
    name: String,
    lease_id: RefCell<String>,
    /// The `--api-listen` port on the Mac.
    box_port: Cell<u16>,
    token: String,
    proc_id: String,
    os_version: RefCell<String>,
    screen: Cell<Option<DeviceScreen>>,
    forward: RefCell<Option<Rc<dyn BoxHostForward>>>,
    client: RefCell<Option<Rc<VphoneGuestClient>>>,
    process: RefCell<Option<Rc<dyn BoxProcess>>>,
    snapshot: RefCell<Option<Rc<VphoneSnapshot>>>,
}

const IPA_EXTENSIONS: &[&str] = &[".ipa", ".tipa"];
const GIB: i64 = 1024 * 1024 * 1024;

/// The host. Shared as `Rc<VphoneDeviceHost>`; it keeps a `Weak` to itself for the work it starts.
pub struct VphoneDeviceHost {
    this: Weak<Self>,
    id: String,
    label: String,
    deps: VphoneHostDeps,
    changed: Emitter<()>,
    bridge_token: String,
    bridge: Rc<VphoneBridge>,
    /// By machine name (`orq-<leaseId>`).
    machines: RefCell<IndexMap<String, Rc<VphoneMachineRecord>>>,
    checks: RefCell<Vec<DeviceReadinessCheck>>,
    checked_at: RefCell<Option<String>>,
    probe: RefCell<Option<Rc<VphoneProbe>>>,
    probing: RefCell<Option<Promise<rt::Result<DeviceHostReadiness>>>>,
    installing: Cell<bool>,
    disposed: Cell<bool>,
    unsubscribe_link: RefCell<Option<Subscription>>,
    watched_link: RefCell<Option<Rc<VphoneBoxLink>>>,
    reattached: Cell<bool>,
    sweeping: RefCell<Option<Promise<rt::Result<()>>>>,
    sweep_again: Cell<bool>,
}
impl VphoneDeviceHost {
    /// Nothing runs before [`VphoneDeviceHost::start`].
    pub fn new(deps: VphoneHostDeps) -> Rc<Self> {
        let bridge_token = rt::buffer::to_hex(&rt::crypto::random_bytes(32));
        Rc::new_cyclic(|this: &Weak<Self>| {
            let owner = this.clone();
            let bridge = VphoneBridge::new(VphoneBridgeOptions {
                token: bridge_token.clone(),
                device: Rc::new(move |id| {
                    let machine = owner.upgrade()?.machines.borrow().get(id).cloned()?;
                    let client = machine.client.borrow().clone()?;
                    Some(VphoneBridgeDevice { client, screen: machine.screen.get().as_ref().map(VphoneScreenSize::from) })
                }),
                logger: deps.logger.clone(),
            });
            Self {
                this: this.clone(),
                id: vphone_host_id(&deps.box_id),
                label: format!("{VPHONE_RESEARCH_LABEL} on {}", deps.machine_name),
                deps,
                changed: Emitter::new(),
                bridge_token,
                bridge,
                machines: RefCell::default(),
                checks: RefCell::default(),
                checked_at: RefCell::default(),
                probe: RefCell::default(),
                probing: RefCell::default(),
                installing: Cell::new(false),
                disposed: Cell::new(false),
                unsubscribe_link: RefCell::default(),
                watched_link: RefCell::default(),
                reattached: Cell::new(false),
                sweeping: RefCell::default(),
                sweep_again: Cell::new(false),
            }
        })
    }

    /// Start the bridge and the first probe (the factory calls it once after adding the host).
    pub async fn start(&self) -> rt::Result<()> {
        todo!()
    }

    /// The box record or its link changed: follow the connection, probe again when it comes back.
    pub fn link_changed(&self) {
        todo!()
    }
}
#[async_trait(?Send)]
impl DeviceHost for VphoneDeviceHost {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> DeviceHostKind {
        DeviceHostKind::Byo
    }
    fn label(&self) -> &str {
        &self.label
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
    /// A probe in flight is shared (its first caller's `signal` ends it).
    async fn refresh_readiness(&self, signal: Option<&AbortSignal>) -> rt::Result<DeviceHostReadiness> {
        todo!()
    }
    fn capacity(&self) -> DeviceCapacity {
        todo!()
    }
    fn box_info(&self) -> Option<DeviceHostBoxInfo> {
        Some((self.deps.box_info)())
    }
    fn research(&self) -> Option<DeviceResearchInfo> {
        Some(DeviceResearchInfo { notice: VPHONE_RESEARCH_NOTICE.to_owned() })
    }
    async fn ensure_ready(&self, signal: &AbortSignal, on_progress: ProgressFn, actions: Option<&[String]>) -> rt::Result<()> {
        todo!()
    }
    fn hub_origin(&self) -> Option<String> {
        self.bridge.origin()
    }
    fn hub_token(&self) -> Option<String> {
        Some(self.bridge_token.clone())
    }
    fn stream_capabilities(&self) -> Option<DeviceHostStreamInfo> {
        // vphone-vm encodes in its own process with the Mac's hardware encoder.
        Some(DeviceHostStreamInfo { ios_h264: true })
    }
    fn agent_device_config_path(&self) -> Option<String> {
        None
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
    /// A lease's clone is always deleted (`shutdown` or not): research iPhones are made per lease. Its record stays (as a 0600 tombstone
    /// without the token) until `vm delete` worked or the machine is gone: released while the Mac is offline or before the first probe found
    /// vphone-cli, the clone is deleted on the next probe instead of being orphaned.
    async fn release(&self, lease: &StoredDeviceLease, _options: DeviceReleaseOptions) -> rt::Result<()> {
        todo!()
    }
    async fn run(&self, _command: DeviceHostTool, _args: &[String], _options: DeviceRunOptions) -> rt::Result<DeviceCommandResult> {
        Err(DeviceError::new(DeviceErrorCodeOrGeneric::Unavailable, "Research iPhones have no simctl or adb: use device_action.").into())
    }
    async fn upload_file(&self, stream: Readable, name: &str, _signal: Option<&AbortSignal>) -> rt::Result<DeviceUploadedFile> {
        todo!()
    }
    fn can_install_app(&self) -> bool {
        true
    }
    async fn install_app(&self, lease: &StoredDeviceLease, uploaded_path: &str, signal: &AbortSignal) -> rt::Result<DeviceInstalledApp> {
        todo!()
    }
    async fn perform_action(&self, lease: &StoredDeviceLease, action: &DeviceActionRequest, signal: &AbortSignal) -> rt::Result<Option<DeviceActionOutcome>> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
    async fn dispose(&self) -> rt::Result<()> {
        todo!()
    }
}

/// A vphone host's id: `vphone:<boxId>` (the box's own `box:<boxId>` host runs its simulators).
pub fn vphone_host_id(box_id: &str) -> String {
    format!("{VPHONE_HOST_PREFIX}{box_id}")
}
