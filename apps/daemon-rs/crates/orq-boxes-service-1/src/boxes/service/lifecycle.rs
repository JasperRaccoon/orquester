//! Port of apps/daemon/src/boxes/service/lifecycle.ts
//!
//! The box lifecycle (spec §8.2, §9.1): create → connect → setup → ready, and destroy.
//!
//! - The record is written (state `provisioning`, its `orq-<installationId>-<id>` instance name) before any provider call, so a crash
//!   mid-create leaves something the reconciler can match. The instance also carries the `orquester-box` and `orquester-install` tags
//!   where the provider has tags; the installation id keeps another appdir's reconciler (same provider account) off it.
//! - Setup runs in the background, one step at a time; every step's state is persisted (and so broadcast) as it changes, and its progress
//!   goes to the box's setup log. A temporary box runs create, connect and ready only; a device host create, connect, `devices` (the
//!   device service's [`DeviceHostPreparer`]) and ready.
//! - Failing to create, connect or make the host paths tears the box down (`provisioning-failed`); any later step fails on its own and
//!   the box still becomes ready, its `state_reason` naming the step. A pipeline resumed after a restart skips the steps already finished.
//! - Destroy aborts setup, asks the provider to destroy the instance and waits until the provider reports it gone; anything less leaves
//!   `destroy-failed` (the box may still bill) and fails. A provider create call already sent is never aborted: destroy waits for it and
//!   destroys what it returned. A record without an instance ref whose create was sent (it failed, or a restart cut it off) is looked up
//!   by its name and tags first; a lookup that fails leaves `destroy-failed`.
//! - Bring-your-own machines (`provider: "byo"`, `service/byo.rs`) are never created or destroyed here: a project or chat using one runs
//!   setup from `connect` on, and "destroying" it releases it back to the owner (`purpose: "machine"`, [`BoxLifecycle::release`]). A
//!   machine is `ready` while `orq-agent` is connected and `offline` otherwise; a failed setup on one never tears it down.
use super::git_setup::BoxGitIdentity;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxConnectionMode, BoxDestroyedReason, BoxKind, BoxProviderId, BoxPurpose};
use orq_boxes_1::boxes::contracts::{
    BoxAgentId, BoxConfigSync, BoxConnection, BoxHub, BoxProviderRegistry, BoxToolingProvisioner, BuildBootstrap, ProviderCredentials, ProviderInstanceRef,
    TailscaleKeys,
};
use orq_boxes_remote_2::boxes::remote::git_auth::BoxGitEndpoint;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::box_exec::BoxSetupLog;
use orq_root_4::boxes::service::store::BoxStore;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The project of a [`StoredBox`].
pub use orq_config_3::config_pkg::StoredBoxProject;

/// The home of one managed agent account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedAgentHome {
    pub agent: BoxAgentId,
    pub account_id: String,
    /// Host path of the account home.
    pub home: String,
}

/// What setup needs from git hosting on the host. Never a token: the box asks the host per request.
#[async_trait(?Send)]
pub trait BoxGitAccess {
    /// The `user.name`/`user.email` of a connected git hosting account, or `None` when it is gone.
    async fn identity(&self, account_id: &str) -> Result<Option<BoxGitIdentity>>;
    /// Where the account's git traffic goes (its provider and hosts; no token), or `None` when it is gone.
    async fn endpoint(&self, account_id: &str) -> Result<Option<BoxGitEndpoint>>;
    /// known_hosts lines the box should trust for `host` (the daemon's pinned keys and its own entries for the host).
    async fn known_hosts(&self, host: &str, port: Option<u16>) -> Result<String>;
}

/// The route a new box is told to dial (spec §6).
#[derive(Clone)]
pub struct ConnectRoute {
    pub mode: BoxConnectionMode,
    /// The origin `orq-agent` downloads itself from and connects to.
    pub daemon_url: String,
    /// Set in `tailscale` mode: mints the box's auth key.
    pub tailscale: Option<Rc<dyn TailscaleKeys>>,
}

/// How boxes and this daemon reach each other and the providers (implemented by `BoxSettings`).
#[async_trait(?Send)]
pub trait BoxConnectivity {
    /// Fails with `BOX_CONNECTION_NOT_CONFIGURED` when boxes have no route to this daemon. With a provider: the route its boxes can use
    /// (macOS runners are outside the tailnet).
    fn route(&self, provider: Option<BoxProviderId>) -> Result<ConnectRoute>;
    /// The credentials the provider's adapter takes, or `None` when it is not connected.
    async fn credentials(&self, provider: BoxProviderId) -> Result<Option<ProviderCredentials>>;
    /// For removing a destroyed box's tailnet node; `None` without Tailscale credentials.
    fn tailscale_keys(&self) -> Option<Rc<dyn TailscaleKeys>>;
}

/// A running setup step's progress line is written to `boxes.json` at most this often.
pub const STEP_PROGRESS_INTERVAL_MS: i64 = 1000;

const fn sync_agent_name(agent: BoxAgentId) -> &'static str {
    match agent {
        BoxAgentId::Claude => "Claude",
        BoxAgentId::Codex => "Codex",
        BoxAgentId::Grok => "Grok",
    }
}

/// The box service's time.
#[async_trait(?Send)]
pub trait BoxClock {
    /// Epoch ms.
    fn now(&self) -> i64;
    /// Resolves after `ms` (a provider poll's backoff); fails when `signal` aborts.
    async fn wait(&self, ms: i64, signal: AbortSignal) -> Result<()>;
}

struct SystemClock;
#[async_trait(?Send)]
impl BoxClock for SystemClock {
    fn now(&self) -> i64 {
        rt::time::now_ms()
    }
    async fn wait(&self, ms: i64, signal: AbortSignal) -> Result<()> {
        todo!()
    }
}
/// TS's `systemClock` constant.
pub fn system_clock() -> Rc<dyn BoxClock> {
    Rc::new(SystemClock)
}

/// `BoxAgentBuilds::current` alone: the version of the `orq-agent` builds boxes download, `None` when there are none.
pub type CurrentAgentBuild = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<String>>>>;

/// What [`BoxLifecycle`] uses.
#[derive(Clone)]
pub struct BoxLifecycleDeps {
    pub base_dir: String,
    pub store: Rc<BoxStore>,
    pub providers: BoxProviderRegistry,
    pub hub: Rc<dyn BoxHub>,
    pub build_bootstrap: BuildBootstrap,
    pub connectivity: Rc<dyn BoxConnectivity>,
    pub config_sync: Option<Rc<dyn BoxConfigSync>>,
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    pub git: Rc<dyn BoxGitAccess>,
    pub managed_agent_homes: Rc<dyn Fn() -> Vec<ManagedAgentHome>>,
    /// Puts an agent's CLI in the box, installing it when missing (the `agents` step). Absent: the step is skipped.
    pub agent_clis: Option<Rc<dyn BoxAgentClis>>,
    pub setup_log: Rc<BoxSetupLog>,
    pub clock: Rc<dyn BoxClock>,
    pub logger: Rc<dyn Logger>,
    /// `(provider)`: a provider call failed; the reconciler takes a look at that provider soon.
    pub on_provider_error: Rc<dyn Fn(&str)>,
    /// The `orq-agent` builds boxes download: `None` answered means there are none (no Go toolchain to build them), and nothing billable is
    /// created. Absent: not checked.
    pub agent_builds: Option<CurrentAgentBuild>,
    /// Who prepares device-host boxes (the device service while it runs); `None` or absent: the `devices` step is skipped.
    pub device_host_preparer: Option<Rc<dyn Fn() -> Option<DeviceHostPreparer>>>,
}

/// What [`BoxAgentClis::ensure`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxAgentCliEnsured {
    /// False: it was there already.
    pub installed: bool,
}

/// Puts agent CLIs in a box.
#[async_trait(?Send)]
pub trait BoxAgentClis {
    /// Make sure the box has the agent's CLI; `on_progress` hears the install's lines.
    async fn ensure(&self, connection: Rc<dyn BoxConnection>, agent: BoxAgentId, on_progress: Rc<dyn Fn(&str)>) -> Result<BoxAgentCliEnsured>;
}

/// What a [`DeviceHostPreparer`] prepares.
#[derive(Clone)]
pub struct DeviceHostPrepareInput {
    pub box_id: String,
    pub connection: Rc<dyn BoxConnection>,
    pub signal: AbortSignal,
    pub log: Rc<dyn Fn(&str)>,
}

/// The `devices` setup step of a device-host box (devices spec §6.3): the device service installs the device tools and starts its helpers
/// over the box link. Resolves once the box can run devices; fails with a message for the owner (the box is then torn down).
pub type DeviceHostPreparer = Rc<dyn Fn(DeviceHostPrepareInput) -> LocalBoxFuture<'static, Result<()>>>;

/// What [`BoxLifecycle::create`] makes.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateBoxSpec {
    pub purpose: BoxPurpose,
    pub kind: BoxKind,
    pub provider: BoxProviderId,
    pub size: String,
    pub size_label: String,
    pub region: String,
    pub region_label: String,
    pub image: Option<String>,
    /// Recorded at creation; the provider's own figure replaces it when create reports one.
    pub hourly_usd: Option<f64>,
    /// Temporary boxes and macOS: the time limit.
    pub lifetime_minutes: Option<i64>,
    pub project: Option<StoredBoxProject>,
    pub thread_id: Option<String>,
    pub purpose_note: Option<String>,
}

/// Providers whose boxes are containers: `orq-agent` runs in the foreground, tailscaled in userspace mode.
pub const CONTAINER_PROVIDERS: &[&str] = &["vastai", "runpod", "jarvislabs", "fly", "morph"];

/// How long `orq-agent` may take to connect after create, per kind (images, GPU drivers, Windows first boot): TS's
/// `CONNECT_DEADLINE_MS[kind]`.
pub const fn connect_deadline_ms(kind: BoxKind) -> i64 {
    match kind {
        BoxKind::Linux => 10 * 60_000,
        BoxKind::LinuxGpu => 20 * 60_000,
        BoxKind::Windows => 20 * 60_000,
        BoxKind::WindowsGpu => 25 * 60_000,
        BoxKind::Macos => 15 * 60_000,
    }
}

/// How long a destroy waits for the provider to report the instance gone. Above every adapter's own destroy wait (Scaleway's volume
/// detach: 10 min; Blacksmith's cancel and force-cancel: 3.5 min).
pub const DESTROY_CONFIRM_MS: i64 = 15 * 60_000;
const DESTROY_POLL_MS: &[i64] = &[2_000, 4_000, 8_000, 15_000];
const CLONE_TIMEOUT_MS: i64 = 30 * 60_000;
const TOOLCHAIN_COMMAND_TIMEOUT_MS: i64 = 30 * 60_000;
const FILE_READ_MAX: usize = 64 * 1024;

/// A field (in `StoredBox.extra`) kept on a record while a destroy is in flight, so a destroy interrupted by a restart resumes with its
/// reason.
pub const PENDING_DESTROY_REASON: &str = "pendingDestroyReason";
const PENDING_DESTROY_MESSAGE: &str = "pendingDestroyMessage";
/// Written (in `StoredBox.extra`) just before the provider's create call: an instance may exist even without a `provider_ref`.
pub const CREATE_REQUESTED_AT: &str = "createRequestedAt";

/// The tag carrying the box id: with the `orq-` name, the reconciler's marker.
pub const BOX_TAG: &str = "orquester-box";
/// The tag carrying this appdir's installation id (`BoxStore::installation_id`).
pub const INSTALLATION_TAG: &str = "orquester-install";

/// What an instance's name and tags say about it: its box id and, for boxes made since the installation id exists, the installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceMarker {
    pub box_id: String,
    pub installation_id: Option<String>,
}

/// The marker of a listed instance, from its `name` and `box_id`: the box id from its tag (adapters report it as `box_id`), else from its
/// `orq-<boxId>` / `orq-<installationId>-<boxId>` name; the installation id from the name (adapters that read the box id from the name
/// report `<installationId>-<boxId>`). `None` for an instance without this build's id format (another tool's `orq-…`, a name cut short).
pub fn instance_marker(name: &str, box_id: Option<&str>) -> Option<InstanceMarker> {
    todo!()
}

/// The `state_reason` of a destroyed box.
pub fn destroyed_reason_text(reason: BoxDestroyedReason, provider_label: &str) -> String {
    match reason {
        BoxDestroyedReason::Deleted => "Destroyed with its project.".into(),
        BoxDestroyedReason::Agent => "Destroyed by the agent.".into(),
        BoxDestroyedReason::TimeLimit => "Its time limit was reached.".into(),
        BoxDestroyedReason::ChatClosed => "Its chat was closed.".into(),
        BoxDestroyedReason::ProviderGone => format!("Gone at {provider_label} (destroyed outside Orquester)."),
        BoxDestroyedReason::ProviderError => format!("{provider_label} reported the box failed."),
        BoxDestroyedReason::ProvisioningFailed => "Setup failed; the box was torn down.".into(),
        BoxDestroyedReason::Orphan => "Cleaned up: Orquester had no live record of it.".into(),
    }
}

/// An OpenSSH `ssh-ed25519` public key whose private half is discarded at once (providers that insist on one).
pub fn throwaway_ssh_public_key() -> String {
    todo!()
}

/// A Windows administrator password meeting the usual complexity rules (all four classes, 24 chars).
pub fn generate_windows_password() -> String {
    todo!()
}

/// A random box id: 12 hex digits.
pub fn new_box_id() -> String {
    rt::crypto::random_hex(6)
}

const BYO_OFFLINE_REASON: &str = "Offline: orq-agent on this machine is not connected.";

/// One running setup.
#[derive(Clone)]
struct ProvisioningRun {
    abort: AbortController,
    /// The setup pipeline alone (a teardown after it is not part of it): the fatal failure's message, or `None`.
    pipeline: Promise<Option<String>>,
    /// Pipeline, then teardown when it failed.
    done: Promise<()>,
}

/// Creates, sets up and destroys boxes. Its background work holds it until it is done.
pub struct BoxLifecycle {
    this: Weak<BoxLifecycle>,
    deps: BoxLifecycleDeps,
    runs: RefCell<IndexMap<String, ProvisioningRun>>,
    destroys: RefCell<IndexMap<String, Promise<Result<Rc<StoredBox>>>>>,
    /// Every setup and destroy still running, by a counter.
    inflight: RefCell<IndexMap<u64, Promise<()>>>,
    next_inflight: Cell<u64>,
    stopped: Cell<bool>,
    /// Aborts provider create calls on shutdown only: a destroy waits for a create in flight instead.
    shutdown: AbortController,
}
impl BoxLifecycle {
    pub fn new(deps: BoxLifecycleDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            runs: RefCell::default(),
            destroys: RefCell::default(),
            inflight: RefCell::default(),
            next_inflight: Cell::new(0),
            stopped: Cell::new(false),
            shutdown: AbortController::new(),
        })
    }

    /// Setup or a destroy of the box is running in this process.
    pub fn busy(&self, box_id: &str) -> bool {
        self.runs.borrow().contains_key(box_id) || self.destroys.borrow().contains_key(box_id)
    }

    /// Write the record and start setup in the background. Fails (nothing created) when there is no route to this daemon or the record
    /// cannot be written.
    pub async fn create(&self, spec: CreateBoxSpec) -> Result<Rc<StoredBox>> {
        todo!()
    }

    /// Continue a `provisioning` record's setup (a restart interrupted it), attaching the instance the reconciler found.
    pub async fn resume(&self, box_id: &str, ref_: Option<ProviderInstanceRef>) -> Result<()> {
        todo!()
    }

    /// Start setup of a bring-your-own machine a project was just placed on (its record already says so: `purpose: "project"`, state
    /// `provisioning`, the `create` step done).
    pub fn provision_leased(&self, box_id: &str) {
        todo!()
    }

    /// Resolves once the box's setup (and a teardown after a failure) has finished.
    pub async fn when_provisioned(&self, box_id: &str) {
        todo!()
    }

    /// Every setup and destroy started so far has finished (tests).
    pub async fn settled(&self) {
        todo!()
    }

    /// Abort running setups (their records stay `provisioning`; the next start resumes them).
    pub fn stop(&self) {
        todo!()
    }

    /// Destroy the box and wait for the provider to confirm it is gone. It starts at once; concurrent calls share one destroy. Fails with
    /// `BOX_PROVIDER_ERROR` (state `destroy-failed`) when that cannot be confirmed.
    pub fn destroy(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Promise<Result<Rc<StoredBox>>> {
        todo!()
    }

    /// The hub saw the box connect or drop.
    pub async fn connection_changed(&self, box_id: &str, connected: bool) -> Result<()> {
        todo!()
    }

    /// Give a bring-your-own machine back to its owner (what "destroy" means for one): the chat's background jobs stop, and the record
    /// becomes an idle `machine` again: `ready` while connected, else `offline`. The machine itself, its files and its `orq-agent` are left
    /// alone.
    pub async fn release(&self, box_id: &str, reason: BoxDestroyedReason) -> Result<Rc<StoredBox>> {
        todo!()
    }

    /// `ready` → `unreachable` (the reconciler saw it disconnected for long while the provider says it runs).
    pub async fn mark_unreachable(&self, box_id: &str) -> Result<()> {
        todo!()
    }

    /// The provider no longer has the instance: the box is `destroyed` without a destroy call.
    pub async fn mark_gone(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Result<()> {
        todo!()
    }
}
