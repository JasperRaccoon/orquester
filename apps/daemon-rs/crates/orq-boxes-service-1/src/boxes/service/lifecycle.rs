//! Port of apps/daemon/src/boxes/service/lifecycle.ts
//!
//! The box lifecycle: create → connect → setup → ready, and destroy.
//!
//! - The record is written (state `provisioning`, its `orq-<installationId>-<id>` instance name) before any provider call, so a crash
//!   mid-create leaves something the reconciler can match. The instance also carries the `orquester-box` and `orquester-install` tags
//!   where the provider has tags; the installation id keeps another appdir's reconciler (same provider account) off it.
//! - Setup runs in the background, one step at a time; every step's state is persisted (and so broadcast) as it changes, and its progress
//!   goes to the box's setup log. A temporary box runs create, connect and ready only; a device host create, connect, `devices` (the
//!   device service's [`DeviceHostPreparer`]) and ready.
//! - Failing to create, connect, make the host paths or (device host) prepare the devices tears the box down (`provisioning-failed`); any
//!   other step fails on its own and the box still becomes ready, its `state_reason` naming the step. A pipeline resumed after a restart
//!   skips the steps already finished.
//! - Destroy aborts setup, asks the provider to destroy the instance and waits until the provider reports it gone; anything less leaves
//!   `destroy-failed` (the box may still bill) and fails. A provider create call already sent is never aborted: destroy waits for it and
//!   destroys what it returned. A record without an instance ref whose create was sent (it failed, or a restart cut it off) is looked up
//!   by its name and tags first; a lookup that fails leaves `destroy-failed`.
//! - Bring-your-own machines (`provider: "byo"`, `service/byo.rs`) are never created or destroyed here: a project or chat using one runs
//!   setup from `connect` on, and "destroying" it releases it back to the owner (`purpose: "machine"`, [`BoxLifecycle::release`]). A
//!   machine is `ready` while `orq-agent` is connected and `offline` otherwise; a failed setup on one never tears it down.
use super::git_setup::{BoxGitConfigCommand, BoxGitConfigInput, BoxGitIdentity, box_git_config_commands, box_known_hosts_path};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxAgentEnsurePathsParams, BoxAgentShutdownParams, BoxConnectionMode, BoxDestroyedReason, BoxErrorCode, BoxFsKind, BoxFsStatParams, BoxKind, BoxNoParams, BoxOs, BoxPathMap,
    BoxProcSignalParams, BoxProviderId, BoxPurpose, BoxSetupStepId, BoxSetupStepState, BoxSysInfo, box_methods, host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    BootstrapInput, BoxAgentId, BoxConfigSync, BoxConnection, BoxConnectionExt, BoxEnsureSyncedOptions, BoxHub, BoxProviderAdapter, BoxProviderRegistry,
    BoxReadFileOptions, BoxRequestOptions, BoxSyncProgress, BoxSyncScope, BoxToolingProvisioner, BoxWaitConnectedOptions, BoxWriteFileOptions, BuildBootstrap,
    ProviderCallOptions, ProviderCreateRequest, ProviderCredentials, ProviderInstanceRef, ProviderInstanceState, ProviderPrepare, TailscaleKeys,
    TailscaleMintAuthKeyOptions, TailscaleRemoveNodeOptions,
};
use orq_boxes_remote_2::boxes::remote::git_auth::{BoxGitEndpoint, box_clone_url, box_git_config, box_git_ssh_target};
use orq_config_3::config_pkg::{StoredBox, StoredBoxSetupStep, agent_accounts_dir, agent_chat_threads_dir, session_profile_prepared_root_dir};
use orq_root_1::abortable::abortable;
use orq_root_3::workflows::git_remote::{clone_args, is_full_sha, is_missing_remote_ref, may_be_abbreviated_sha};
use orq_root_4::boxes::service::box_exec::{BoxCommandResult, BoxCommandSpec, BoxSetupLog, RunBoxCommandOptions, run_box_command};
use orq_root_4::boxes::service::errors::{BoxError, BoxServiceErrorCode, error_line, is_abort_error};
use orq_root_4::boxes::service::store::BoxStore;
use orq_root_4::boxes::service::summary::{SETUP_STEP_LABELS, initial_stored_setup};
use orq_root_4::boxes::service::toolchain::{
    NodeScriptOptions, SWAP_FSTAB, SWAP_PATH, TOOLCHAIN_PROBE_FILES, TOOLCHAIN_READ_FILES, ToolchainInput, ToolchainPlanMode, box_swap_gi_b, bubblewrap_script,
    git_client_script, node_script, plan_toolchain, swap_script,
};
use rt::abort::{AbortController, AbortSignal, node_abort_error};
use rt::console::Logger;
use rt::path::{basename, dirname};
use rt::promise::{self, Deferred};
use rt::stream::Readable;
use rt::time::{Timer, set_timeout};
use rt::{Error, LocalBoxFuture, Promise, Result, base64, crypto, date, intl, json, re, str16};
use serde_json::Value;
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

/// The route a new box is told to dial.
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
        if let Some(reason) = signal.reason() {
            return Err(node_abort_error(Some(reason)));
        }
        let waited = Deferred::<Result<()>>::new();
        let (elapsed, aborted) = (waited.clone(), waited.clone());
        let timer = set_timeout(ms, move || {
            elapsed.resolve(Ok(()));
        });
        let listener = signal.on_abort(move |reason| {
            aborted.reject(node_abort_error(Some(reason.clone())));
        });
        let result = waited.promise().await;
        timer.clear();
        signal.off(listener);
        result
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
    async fn ensure(&self, connection: Rc<dyn BoxConnection>, agent: BoxAgentId, on_progress: Rc<dyn for<'l> Fn(&'l str)>) -> Result<BoxAgentCliEnsured>;
}

/// What a [`DeviceHostPreparer`] prepares.
#[derive(Clone)]
pub struct DeviceHostPrepareInput {
    pub box_id: String,
    pub connection: Rc<dyn BoxConnection>,
    pub signal: AbortSignal,
    pub log: Rc<dyn Fn(&str)>,
}

/// The `devices` setup step of a device-host box: the device service installs the device tools and starts its helpers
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
/// The waits before each new try of a failed clean-up after a vanished instance; then it stays owed until the next start.
const CLEANUP_RETRY_MS: &[i64] = &[60_000, 5 * 60_000, 15 * 60_000, 60 * 60_000];
const CLONE_TIMEOUT_MS: i64 = 30 * 60_000;
const TOOLCHAIN_COMMAND_TIMEOUT_MS: i64 = 30 * 60_000;
const FILE_READ_MAX: usize = 64 * 1024;

/// A field (in `StoredBox.extra`) kept on a record while a destroy is in flight, so a destroy interrupted by a restart resumes with its
/// reason.
pub const PENDING_DESTROY_REASON: &str = "pendingDestroyReason";
pub const PENDING_DESTROY_MESSAGE: &str = "pendingDestroyMessage";
/// Written (in `StoredBox.extra`) just before the provider's create call: an instance may exist even without a `provider_ref`.
pub const CREATE_REQUESTED_AT: &str = "createRequestedAt";
/// On a `destroyed` record (in `StoredBox.extra`) whose instance vanished at the provider: what was made beside the instance is still to be
/// removed.
const CLEANUP_OWED: &str = "cleanupOwed";

/// The workspace's git hosting account (in `StoredBoxProject.extra`).
pub(super) const GIT_ACCOUNT_ID: &str = "gitAccountId";
/// The time limit in minutes (in `StoredBox.extra`), for a box that has one.
const LIFETIME_MINUTES: &str = "lifetimeMinutes";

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
    let marked_id = |text: &str| {
        let found = re!(r"^(?:([0-9a-f]{8})-)?([0-9a-f]{12})$").exec(text)?;
        Some((found.get(1).map(str::to_owned), found.str(2).to_owned()))
    };
    let from_name = re!(r"^orq-(.+)$").exec(name).map(|found| found.str(1).to_owned());
    let named = from_name.and_then(|id| marked_id(&id));
    let tag = box_id.filter(|id| !id.is_empty());
    let tagged = tag.and_then(marked_id);
    if tag.is_some() && tagged.is_none() {
        return None;
    }
    let box_id = tagged.as_ref().or(named.as_ref())?.1.clone();
    // A name that disagrees with the tag says nothing about the installation.
    let name_installation = named.filter(|(_, id)| *id == box_id).and_then(|(installation, _)| installation);
    Some(InstanceMarker { box_id, installation_id: tagged.and_then(|(installation, _)| installation).or(name_installation) })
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
    let raw = base64::decode(crypto::generate_key_pair_ed25519().public_key.export_jwk().get("x").and_then(Value::as_str).unwrap_or_default());
    let mut blob = Vec::new();
    for part in [b"ssh-ed25519".as_slice(), &raw] {
        blob.extend((part.len() as u32).to_be_bytes());
        blob.extend(part);
    }
    format!("ssh-ed25519 {} orquester-box", base64::encode(blob))
}

/// A Windows administrator password meeting the usual complexity rules (all four classes, 24 chars).
pub fn generate_windows_password() -> String {
    const CLASSES: [&[u8]; 4] = [b"ABCDEFGHJKLMNPQRSTUVWXYZ", b"abcdefghijkmnopqrstuvwxyz", b"23456789", b"!#%+-=?@^_"];
    let all = CLASSES.concat();
    let below = |max: usize| crypto::random_int(0, max as i64) as usize;
    let mut chars: Vec<u8> = CLASSES.iter().map(|set| set[below(set.len())]).collect();
    while chars.len() < 24 {
        chars.push(all[below(all.len())]);
    }
    for i in (1..chars.len()).rev() {
        chars.swap(i, below(i + 1));
    }
    chars.into_iter().map(char::from).collect()
}

/// A random box id: 12 hex digits.
pub fn new_box_id() -> String {
    rt::crypto::random_hex(6)
}

const BYO_OFFLINE_REASON: &str = "Offline: orq-agent on this machine is not connected.";

/// A bring-your-own machine's record after `orq-agent` connected or dropped: the first connect ends `pairing` (the pairing code is spent
/// by then; any left is dropped); later ones toggle `ready` ⇄ `offline`. A setup in progress keeps `provisioning`.
fn byo_connection_changed(record: &mut StoredBox, connected: bool, at: &str, sys: Option<&BoxSysInfo>) {
    if connected {
        if let Some(sys) = sys {
            record_sys(record, sys);
        }
        if record.state == "pairing" {
            record.ready_at = Some(Some(at.to_owned()));
            record.pairing_code_hash = None;
            record.pairing_expires_at = None;
        }
        if matches!(record.state.as_str(), "pairing" | "offline" | "unreachable") {
            record.state = "ready".into();
            record.state_reason = Some(None);
        }
        return;
    }
    if matches!(record.state.as_str(), "ready" | "unreachable") {
        record.state = "offline".into();
        record.state_reason = Some(Some(BYO_OFFLINE_REASON.into()));
    }
}

/// What the box reported about itself.
fn record_sys(record: &mut StoredBox, sys: &BoxSysInfo) {
    record.os = Some(Some(sys.os.as_str().into()));
    record.arch = Some(Some(sys.arch.as_str().into()));
    record.libc = Some(sys.libc.map(|libc| libc.as_str().into()));
    // Older orq-agents do not report KVM: leave it unknown.
    if sys.kvm.is_some() {
        record.kvm = sys.kvm;
    }
}

/// How long `orq-agent` may take to connect to a record's box; a kind this build does not know gets Linux's time.
fn record_deadline_ms(record: &StoredBox) -> i64 {
    connect_deadline_ms(BoxKind::parse(&record.kind).unwrap_or(BoxKind::Linux))
}

/// The step `id` of a record.
fn step_of(record: &StoredBox, id: BoxSetupStepId) -> Option<&StoredBoxSetupStep> {
    record.setup.iter().flatten().find(|step| step.id == id.as_str())
}

/// How a setup step ended when it did not fail.
struct StepOutcome {
    state: BoxSetupStepState,
    message: Option<String>,
}
impl StepOutcome {
    fn done() -> Self {
        Self { state: BoxSetupStepState::Done, message: None }
    }
    fn done_with(message: impl Into<String>) -> Self {
        Self { state: BoxSetupStepState::Done, message: Some(message.into()) }
    }
    fn skipped(message: impl Into<String>) -> Self {
        Self { state: BoxSetupStepState::Skipped, message: Some(message.into()) }
    }
}

/// What [`BoxLifecycle::patch_step`] writes; an absent field is left as it is.
struct StepPatch {
    state: BoxSetupStepState,
    started_at: Option<String>,
    finished_at: Option<String>,
    message: Option<String>,
}

/// Writes one line of a step to the box's setup log.
type StepLog = Rc<dyn Fn(&str)>;

/// The last line of a command's output.
fn last_line(tail: &str) -> &str {
    str16::trim(tail).rsplit('\n').next().unwrap_or_default()
}

/// TS `${result.code ?? result.signal}`.
fn exit_text(result: &BoxCommandResult) -> String {
    result.code.map(|code| code.to_string()).or_else(|| result.signal.clone()).unwrap_or_else(|| "null".into())
}

fn request_options(signal: Option<&AbortSignal>, timeout_ms: Option<i64>) -> BoxRequestOptions {
    BoxRequestOptions { signal: signal.cloned(), timeout_ms }
}

/// `signal`, or a timeout of its own.
fn bounded(signal: &AbortSignal, timeout_ms: i64) -> AbortSignal {
    AbortSignal::any(&[signal.clone(), AbortSignal::timeout(timeout_ms)])
}

/// A shell script of the setup.
fn script(command: String) -> BoxCommandSpec {
    BoxCommandSpec { command, shell: true, ..Default::default() }
}

/// The text of a stream, at most `max` UTF-16 units of it.
async fn read_text(stream: Readable, max: usize) -> Result<String> {
    let mut text = String::new();
    let mut chunks = stream.set_encoding_utf8().iter();
    while let Some(chunk) = chunks.next().await {
        text.push_str(&String::from_utf8_lossy(&chunk?));
        if str16::len(&text) > max {
            stream.destroy();
            return Ok(str16::slice(&text, 0, max as i64).into_owned());
        }
    }
    Ok(text)
}

/// A running step's progress line: written to the record at most once per [`STEP_PROGRESS_INTERVAL_MS`] (the newest line wins), and only
/// while the step still runs.
struct StepProgress {
    store: Rc<BoxStore>,
    clock: Rc<dyn BoxClock>,
    box_id: String,
    step: BoxSetupStepId,
    last: Cell<Option<i64>>,
    pending: RefCell<Option<String>>,
    timer: RefCell<Option<Timer>>,
    writes: RefCell<Promise<()>>,
}
impl StepProgress {
    fn write(self: &Rc<Self>) {
        self.timer.replace(None);
        let Some(message) = self.pending.take() else { return };
        self.last.set(Some(self.clock.now()));
        let (this, previous) = (self.clone(), self.writes.borrow().clone());
        let write = rt::spawn(async move {
            previous.await;
            let step = this.step;
            let written = this.store.update(&this.box_id, move |record| {
                let running = record.setup.iter_mut().flatten().find(|candidate| candidate.id == step.as_str()).filter(|step| step.state == "running");
                if let Some(running) = running {
                    running.message = Some(Some(message));
                }
                Ok(())
            });
            let _ = written.await;
        });
        self.writes.replace(write);
    }
    fn set(self: &Rc<Self>, message: String) {
        self.pending.replace(Some(message));
        if self.timer.borrow().is_some() {
            return;
        }
        let wait = self.last.get().map_or(0, |last| last + STEP_PROGRESS_INTERVAL_MS - self.clock.now());
        if wait <= 0 {
            self.write();
        } else {
            let this = self.clone();
            self.timer.replace(Some(set_timeout(wait, move || this.write()).unref()));
        }
    }
    /// Drops what is not written yet and waits for what is being written.
    async fn close(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        self.pending.take();
        let writes = self.writes.borrow().clone();
        writes.await;
    }
}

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
        let route = self.deps.connectivity.route(Some(spec.provider))?;
        // A box that cannot download orq-agent never connects: refuse before anything is billed.
        if let Some(current) = &self.deps.agent_builds
            && !matches!(current().await, Ok(Some(_)))
        {
            let message = "orq-agent builds are unavailable on this daemon: install Go 1.24 or later on the host (or deploy prebuilt builds) and restart the daemon.";
            return Err(BoxError::new(503, BoxServiceErrorCode::BoxesUnavailable, message).into());
        }
        let installation_id = self.deps.store.ensure_installation_id().await?;
        let mut id = new_box_id();
        while self.deps.store.get(&id).is_some() {
            id = new_box_id();
        }
        let now = self.deps.clock.now();
        let deadline_at = match spec.lifetime_minutes {
            Some(minutes) => Some(date::Date::from_ms(now.saturating_add(minutes.saturating_mul(60_000))).to_iso_string()?),
            None => None,
        };
        let mut record = StoredBox {
            id: id.clone(),
            purpose: spec.purpose.as_str().into(),
            kind: spec.kind.as_str().into(),
            provider: spec.provider.as_str().into(),
            region: spec.region,
            region_label: Some(spec.region_label.clone()),
            size: spec.size,
            size_label: Some(spec.size_label.clone()),
            image: Some(spec.image),
            name: format!("orq-{installation_id}-{id}"),
            os: Some(None),
            arch: Some(None),
            libc: Some(None),
            hourly_usd: Some(spec.hourly_usd),
            created_at: date::iso(now),
            ready_at: Some(None),
            deadline_at: Some(deadline_at),
            destroyed_at: Some(None),
            last_seen_at: Some(None),
            state: "provisioning".into(),
            state_reason: Some(Some("Setting up…".into())),
            destroyed_reason: Some(None),
            project: Some(spec.project),
            thread_id: Some(spec.thread_id),
            purpose_note: Some(spec.purpose_note),
            connect_route: Some(route.mode.as_str().into()),
            setup: Some(initial_stored_setup(spec.purpose)),
            ..Default::default()
        };
        if let Some(minutes) = spec.lifetime_minutes {
            record.extra.insert(LIFETIME_MINUTES.into(), minutes.into());
        }
        let line = format!("Box {}: {} at {}, {} in {}.", record.name, spec.kind, spec.provider, spec.size_label, spec.region_label);
        let stored = self.deps.store.insert(record).await?;
        self.deps.setup_log.append(&id, &line).detach();
        self.start_provisioning(&id);
        Ok(stored)
    }

    /// Continue a `provisioning` record's setup (a restart interrupted it), attaching the instance the reconciler found.
    pub async fn resume(&self, box_id: &str, ref_: Option<ProviderInstanceRef>) -> Result<()> {
        if self.busy(box_id) || self.stopped.get() {
            return Ok(());
        }
        if let Some(ref_) = ref_ {
            self.deps
                .store
                .update(box_id, move |record| {
                    record.provider_ref = Some(ref_);
                    Ok(())
                })
                .await?;
        }
        self.deps.setup_log.append(box_id, "Resuming setup after a restart.").detach();
        self.start_provisioning(box_id);
        Ok(())
    }

    /// Start setup of a bring-your-own machine a project was just placed on (its record already says so: `purpose: "project"`, state
    /// `provisioning`, the `create` step done).
    pub fn provision_leased(&self, box_id: &str) {
        if self.busy(box_id) || self.stopped.get() {
            return;
        }
        self.start_provisioning(box_id);
    }

    /// Continue the clean-ups an earlier run of the daemon left owed. Call once, after the store is loaded.
    pub fn resume_cleanups(&self) {
        for record in self.deps.store.list() {
            if record.state == "destroyed" && record.extra.get(CLEANUP_OWED) == Some(&true.into()) {
                self.clean_up_after(&record);
            }
        }
    }

    /// Resolves once the box's setup (and a teardown after a failure) has finished.
    pub async fn when_provisioned(&self, box_id: &str) {
        let done = self.runs.borrow().get(box_id).map(|run| run.done.clone());
        if let Some(done) = done {
            done.await;
        }
    }

    /// Every setup and destroy started so far has finished (tests).
    pub async fn settled(&self) {
        loop {
            let running: Vec<Promise<()>> = self.inflight.borrow().values().cloned().collect();
            if running.is_empty() {
                return;
            }
            for run in running {
                run.await;
            }
        }
    }

    /// Abort running setups (their records stay `provisioning`; the next start resumes them).
    pub fn stop(&self) {
        self.stopped.set(true);
        let running: Vec<AbortController> = self.runs.borrow().values().map(|run| run.abort.clone()).collect();
        for abort in running {
            abort.abort();
        }
        self.shutdown.abort();
    }

    /// Destroy the box and wait for the provider to confirm it is gone. It starts at once; concurrent calls share one destroy. Fails with
    /// `BOX_PROVIDER_ERROR` (state `destroy-failed`) when that cannot be confirmed.
    pub fn destroy(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Promise<Result<Rc<StoredBox>>> {
        if let Some(existing) = self.destroys.borrow().get(box_id) {
            return existing.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Err(Error::new("the box lifecycle is gone"))) };
        let byo = self.deps.store.get(box_id).is_some_and(|record| record.provider == "byo");
        let ended = Deferred::new();
        let run = ended.promise();
        self.destroys.borrow_mut().insert(box_id.to_owned(), run.clone());
        self.track(run.clone());
        let (id, message) = (box_id.to_owned(), message.map(str::to_owned));
        rt::spawn(async move {
            let result = if byo { this.release(&id, reason).await } else { this.run_destroy(&id, reason, message.as_deref()).await };
            this.destroys.borrow_mut().shift_remove(&id);
            ended.resolve(result);
        })
        .detach();
        run
    }

    /// The hub saw the box connect or drop.
    pub async fn connection_changed(&self, box_id: &str, connected: bool) -> Result<()> {
        let Some(record) = self.deps.store.get(box_id).filter(|record| record.state != "destroyed") else { return Ok(()) };
        let at = date::iso(self.deps.clock.now());
        let sys = if connected && record.provider == "byo" { self.deps.hub.get(box_id).map(|connection| connection.sys()) } else { None };
        self.deps
            .store
            .update(box_id, move |next| {
                next.last_seen_at = Some(Some(at.clone()));
                if next.provider == "byo" {
                    byo_connection_changed(next, connected, &at, sys.as_deref());
                } else if connected && next.state == "unreachable" {
                    next.state = "ready".into();
                    next.state_reason = Some(None);
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Give a bring-your-own machine back to its owner (what "destroy" means for one): the chat's background jobs stop, and the record
    /// becomes an idle `machine` again: `ready` while connected, else `offline`. The machine itself, its files and its `orq-agent` are left
    /// alone.
    pub async fn release(&self, box_id: &str, reason: BoxDestroyedReason) -> Result<Rc<StoredBox>> {
        let before = self.require(box_id)?;
        if before.purpose == "machine" {
            return Ok(before);
        }
        self.stop_setup(box_id).await;
        let connection = self.deps.hub.get(box_id);
        if before.purpose == "temporary"
            && let Some(connection) = connection.as_ref().filter(|connection| connection.connected())
        {
            self.stop_chat_jobs(connection).await;
        }
        let label = self.deps.providers.get(&BoxProviderId::Byo).map_or("byo", |adapter| adapter.label());
        self.deps.setup_log.append(box_id, &format!("Released ({}); the machine is free again.", destroyed_reason_text(reason, label))).detach();
        let released = self.deps.store.update(box_id, move |record| {
            record.purpose = "machine".into();
            record.thread_id = Some(None);
            record.purpose_note = Some(None);
            record.project = Some(None);
            record.deadline_at = Some(None);
            record.setup = Some(Vec::new());
            json::delete(&mut record.extra, LIFETIME_MINUTES);
            let connected = connection.is_some_and(|connection| connection.connected());
            record.state = if connected { "ready" } else { "offline" }.into();
            record.state_reason = Some((!connected).then(|| BYO_OFFLINE_REASON.into()));
            Ok(())
        });
        match released.await? {
            Some(released) => Ok(released),
            None => self.require(box_id),
        }
    }

    /// `ready` → `unreachable` (the reconciler saw it disconnected for long while the provider says it runs).
    pub async fn mark_unreachable(&self, box_id: &str) -> Result<()> {
        self.deps
            .store
            .update(box_id, |record| {
                if record.state == "ready" {
                    record.state = "unreachable".into();
                    record.state_reason = Some(Some("Reconnecting…".into()));
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// The provider no longer has the instance: the box is `destroyed` at once, and what was made with the instance is cleaned up after that.
    pub async fn mark_gone(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Result<()> {
        if self.busy(box_id) {
            return Ok(());
        }
        let Some(record) = self.deps.store.get(box_id).filter(|record| record.state != "destroyed") else { return Ok(()) };
        let adapter = self.adapter_of(&record);
        let label = adapter.as_ref().map_or(record.provider.as_str(), |adapter| adapter.label());
        let owed = record.provider_ref.is_some();
        let text = message.map_or_else(|| destroyed_reason_text(reason, label), str::to_owned);
        self.revoke(box_id).await;
        self.finish_destroyed(box_id, reason, &text, owed).await?;
        self.deps.setup_log.append(box_id, &format!("Destroyed: {text}")).detach();
        self.clean_up_after(&record);
        Ok(())
    }

    /// Starts [`Self::remove_leftovers`] in the background when there is an instance ref and an adapter for it.
    fn clean_up_after(&self, record: &StoredBox) {
        if let (Some(this), Some(adapter), Some(ref_)) = (self.this.upgrade(), self.adapter_of(record), record.provider_ref.clone()) {
            let box_id = record.id.clone();
            self.track(rt::spawn(async move { this.remove_leftovers(&box_id, &*adapter, &ref_).await }));
        }
    }

    /// An instance deleted outside Orquester leaves what `create` made beside it (an SSH key, a setup script); the adapter's destroy removes
    /// that too. Tried again with a backoff; while it did not succeed the record keeps [`CLEANUP_OWED`].
    async fn remove_leftovers(&self, box_id: &str, adapter: &dyn BoxProviderAdapter, ref_: &ProviderInstanceRef) {
        let mut waits = CLEANUP_RETRY_MS.iter().copied();
        loop {
            let removed: Result<()> = async {
                let Some(credentials) = self.deps.connectivity.credentials(adapter.id()).await? else { return Ok(()) };
                adapter.destroy(&credentials, ref_, &ProviderCallOptions { signal: AbortSignal::timeout(DESTROY_CONFIRM_MS) }).await?;
                let settle = |record: &mut StoredBox| {
                    json::delete(&mut record.extra, CLEANUP_OWED);
                    Ok(())
                };
                self.deps.store.update(box_id, settle).await?;
                Ok(())
            }
            .await;
            let Err(error) = removed else { return };
            self.deps.logger.warn(&format!("Could not clean up at {} after box {box_id} {}", adapter.label(), error_line(&error)));
            let Some(wait) = waits.next() else { return };
            if self.deps.clock.wait(wait, self.shutdown.signal()).await.is_err() {
                return;
            }
        }
    }

    // Provisioning

    fn start_provisioning(&self, box_id: &str) {
        let Some(this) = self.this.upgrade() else { return };
        let abort = AbortController::new();
        let id = box_id.to_owned();
        let pipeline = rt::spawn({
            let (this, id, signal) = (this.clone(), id.clone(), abort.signal());
            async move { this.provision(&id, &signal).await }
        });
        let ended = Deferred::new();
        let run = ProvisioningRun { abort: abort.clone(), pipeline: pipeline.clone(), done: ended.promise() };
        self.runs.borrow_mut().insert(id.clone(), run);
        self.track(ended.promise());
        rt::spawn(async move {
            if let Some(fatal) = pipeline.clone().await
                && !abort.signal().aborted()
            {
                if this.deps.store.get(&id).is_some_and(|record| record.provider == "byo") {
                    // The owner's machine stays with its project: deleting the project releases it.
                    this.leased_setup_failed(&id, &fatal).await;
                } else {
                    let _ = this.destroy(&id, BoxDestroyedReason::ProvisioningFailed, Some(&fatal)).await;
                }
            }
            let mut runs = this.runs.borrow_mut();
            if runs.get(&id).is_some_and(|run| run.pipeline.ptr_eq(&pipeline)) {
                runs.shift_remove(&id);
            }
            drop(runs);
            ended.resolve(());
        })
        .detach();
    }

    /// Runs setup; resolves the fatal failure's message (the box must be torn down), or `None`.
    async fn provision(&self, box_id: &str, signal: &AbortSignal) -> Option<String> {
        match self.run_setup(box_id, signal).await {
            Ok(fatal) => fatal,
            Err(error) if signal.aborted() || is_abort_error(&error) => None,
            Err(error) => {
                let line = error_line(&error);
                self.deps.logger.error(&format!("Box {box_id} setup failed {line}"));
                Some(line)
            }
        }
    }

    async fn run_setup(&self, box_id: &str, signal: &AbortSignal) -> Result<Option<String>> {
        use BoxSetupStepId as Step;
        let Some(initial) = self.deps.store.get(box_id) else { return Ok(None) };
        let Some(adapter) = self.adapter_of(&initial) else {
            return Ok(Some(format!("This build has no adapter for the provider \"{}\".", initial.provider)));
        };
        let temporary = initial.purpose == "temporary";

        if !self.run_step(box_id, Step::Create, signal, async |_| self.create_instance(box_id, &adapter, signal).await).await? {
            return Ok(Some(self.step_message(box_id, Step::Create)));
        }
        let linked: RefCell<Option<Rc<dyn BoxConnection>>> = RefCell::default();
        let connect = async |log: StepLog| {
            let connection = self.wait_for_agent(box_id, signal, &log).await?;
            let sys = connection.sys();
            let (reported, clock) = (sys.clone(), self.deps.clock.clone());
            self.deps
                .store
                .update(box_id, move |next| {
                    record_sys(next, &reported);
                    next.last_seen_at = Some(Some(date::iso(clock.now())));
                    Ok(())
                })
                .await?;
            let message = format!("{}, {}, orq-agent {}", sys.os_release, sys.arch, connection.agent_version());
            linked.replace(Some(connection));
            Ok(StepOutcome::done_with(message))
        };
        let connected = self.run_step(box_id, Step::Connect, signal, connect).await?;
        let mut link = linked.take();
        if link.is_none() && connected {
            // A setup resumed after its connect step finished (a restart) has no link yet: wait for it.
            let log = self.step_log(box_id, Step::Connect);
            match self.wait_for_agent(box_id, signal, &log).await {
                Ok(connection) => link = Some(connection),
                Err(error) if signal.aborted() => return Err(error),
                Err(error) => self.fail_step(box_id, Step::Connect, &error, &log).await?,
            }
        }
        let Some(link) = link.filter(|_| connected) else { return Ok(Some(self.step_message(box_id, Step::Connect))) };

        if initial.purpose == "device-host" {
            // A device host that cannot run devices is of no use: a failed `devices` step tears it down.
            if !self.run_step(box_id, Step::Devices, signal, async |log| self.prepare_devices(box_id, &link, signal, log).await).await? {
                return Ok(Some(self.step_message(box_id, Step::Devices)));
            }
        } else if !temporary {
            if !self.run_step(box_id, Step::Paths, signal, async |_| self.ensure_paths(box_id, &link, signal).await).await? {
                return Ok(Some(self.step_message(box_id, Step::Paths)));
            }
            self.run_step(box_id, Step::Config, signal, async |_| self.sync_config(box_id, signal).await).await?;
            let tooling = async |_| {
                let Some(tooling) = &self.deps.tooling else { return Ok(StepOutcome::skipped("Plugin tooling is not available in this build.")) };
                tooling.provision(box_id, signal.clone()).await?;
                Ok(StepOutcome::done())
            };
            self.run_step(box_id, Step::Tooling, signal, tooling).await?;
            self.run_step(box_id, Step::Clone, signal, async |log| self.clone_repository(box_id, &link, signal, log).await).await?;
            self.run_step(box_id, Step::Toolchain, signal, async |log| self.install_toolchain(box_id, &link, signal, log).await).await?;
            self.run_step(box_id, Step::Agents, signal, async |log| self.install_agent_clis(&link, signal, log).await).await?;
        }

        let ready = async |_| {
            let record = self.require(box_id)?;
            let failed: Vec<&str> = record.setup.iter().flatten().filter(|step| step.state == "failed").map(|step| step.label.as_str()).collect();
            let reason = (!failed.is_empty()).then(|| format!("Ready; setup step failed: {}.", failed.join(", ")));
            let at = self.iso();
            self.deps
                .store
                .update(box_id, move |record| {
                    if record.state == "provisioning" {
                        record.state = "ready".into();
                        record.ready_at = Some(Some(at));
                        record.state_reason = Some(reason);
                    }
                    Ok(())
                })
                .await?;
            Ok(StepOutcome::done())
        };
        self.run_step(box_id, Step::Ready, signal, ready).await?;
        Ok(None)
    }

    /// The box's link, waited for up to its kind's connect deadline.
    async fn wait_for_agent(&self, box_id: &str, signal: &AbortSignal, log: &StepLog) -> Result<Rc<dyn BoxConnection>> {
        let timeout_ms = record_deadline_ms(&*self.require(box_id)?);
        let minutes = timeout_ms / 60_000;
        log(&format!("Waiting up to {minutes} min for orq-agent to connect."));
        let options = BoxWaitConnectedOptions { signal: Some(signal.clone()), timeout_ms: Some(timeout_ms) };
        match self.deps.hub.wait_connected(box_id, options).await {
            Err(error) if !signal.aborted() => Err(Error::new(format!("orq-agent did not connect within {minutes} min ({}).", error_line(&error)))),
            waited => waited,
        }
    }

    async fn create_instance(&self, box_id: &str, adapter: &Rc<dyn BoxProviderAdapter>, signal: &AbortSignal) -> Result<StepOutcome> {
        let record = self.require(box_id)?;
        if record.provider_ref.is_some() {
            return Ok(StepOutcome::done_with("Created before a restart."));
        }
        let Some(kind) = BoxKind::parse(&record.kind) else {
            return Err(Error::new(format!("This build does not know the box kind \"{}\".", record.kind)));
        };
        let provider = adapter.id();
        let route = self.deps.connectivity.route(Some(provider))?;
        let Some(credentials) = self.deps.connectivity.credentials(provider).await? else {
            return Err(Error::new(format!("{} is not connected.", adapter.label())));
        };
        let token_ttl_ms = connect_deadline_ms(kind) + 15 * 60_000;
        let bootstrap_token = self.deps.hub.issue_bootstrap_token(box_id, token_ttl_ms).await?;
        let tailscale_auth_key = match &route.tailscale {
            Some(tailscale) => {
                // The token's time is whole seconds.
                let options = TailscaleMintAuthKeyOptions { box_id: box_id.to_owned(), ttl_seconds: token_ttl_ms / 1000, signal: signal.clone() };
                Some(tailscale.mint_auth_key(options).await?)
            }
            None => None,
        };
        let bootstrap = (self.deps.build_bootstrap)(&BootstrapInput {
            box_id: box_id.to_owned(),
            daemon_url: route.daemon_url,
            bootstrap_token,
            tailscale_auth_key,
            container: CONTAINER_PROVIDERS.contains(&provider.as_str()),
        })?;
        let mut windows_password = None;
        if matches!(kind, BoxKind::Windows | BoxKind::WindowsGpu) {
            let password = generate_windows_password();
            self.deps.store.set_windows_password(box_id, Some(&password)).await?;
            windows_password = Some(password);
        }
        let lifetime_minutes = record.extra.get(LIFETIME_MINUTES).and_then(json::int);
        let installation_id = self.deps.store.installation_id();
        // Past this point an instance may exist: a destroy waits for the call instead of aborting it.
        signal.throw_if_aborted()?;
        let clock = self.deps.clock.clone();
        self.deps
            .store
            .update(box_id, move |next| {
                next.extra.insert(CREATE_REQUESTED_AT.into(), date::iso(clock.now()).into());
                Ok(())
            })
            .await?;
        let mut tags = IndexMap::from([(BOX_TAG.to_owned(), box_id.to_owned())]);
        if let Some(installation_id) = installation_id {
            tags.insert(INSTALLATION_TAG.into(), installation_id);
        }
        let created = async {
            let request = ProviderCreateRequest {
                box_id: box_id.to_owned(),
                name: record.name.clone(),
                kind,
                size: record.size.clone(),
                region: record.region.clone(),
                image: record.image.clone().flatten(),
                tags,
                bootstrap,
                ssh_public_key: throwaway_ssh_public_key(),
                windows_password,
                lifetime_minutes,
                // Device hosts start from the device caches.
                prepare: (record.purpose == "device-host").then_some(ProviderPrepare::Devices),
            };
            // Not `signal`: aborting a create the provider may already have accepted leaves an instance without a ref.
            let result = adapter.create(&credentials, &request, &ProviderCallOptions { signal: self.shutdown.signal() }).await?;
            let (ref_, hourly_usd, deadline_at) = (result.ref_, result.hourly_usd, result.deadline_at.filter(|at| !at.is_empty()));
            self.deps
                .store
                .update(box_id, move |next| {
                    next.provider_ref = Some(ref_);
                    if hourly_usd.is_some() {
                        next.hourly_usd = Some(hourly_usd);
                    }
                    if deadline_at.is_some() {
                        next.deadline_at = Some(deadline_at);
                    }
                    Ok(())
                })
                .await?;
            if let Some(password) = result.windows_password.filter(|password| !password.is_empty()) {
                self.deps.store.set_windows_password(box_id, Some(&password)).await?;
            }
            Ok(StepOutcome::done())
        };
        let created = created.await;
        if created.is_err() && !self.shutdown.signal().aborted() {
            (self.deps.on_provider_error)(provider.as_str());
        }
        created
    }

    /// The `devices` step: the device service's preparer, its progress lines shown on the step.
    async fn prepare_devices(&self, box_id: &str, connection: &Rc<dyn BoxConnection>, signal: &AbortSignal, log: StepLog) -> Result<StepOutcome> {
        let Some(preparer) = self.deps.device_host_preparer.as_ref().and_then(|preparer| preparer()) else {
            return Ok(StepOutcome::skipped("Device simulators is off: the device service prepares the box when it starts."));
        };
        let progress = self.step_progress(box_id, BoxSetupStepId::Devices);
        let shown = progress.clone();
        let prepared = preparer(DeviceHostPrepareInput {
            box_id: box_id.to_owned(),
            connection: connection.clone(),
            signal: signal.clone(),
            log: Rc::new(move |line| {
                log(line);
                shown.set(line.to_owned());
            }),
        })
        .await;
        progress.close().await;
        prepared.map(|()| StepOutcome::done())
    }

    async fn ensure_paths(&self, box_id: &str, connection: &Rc<dyn BoxConnection>, signal: &AbortSignal) -> Result<StepOutcome> {
        let project = self.project_of(box_id)?;
        let base_dir = &self.deps.base_dir;
        let map = connection.paths();
        let host_paths = [project.path, agent_accounts_dir(base_dir), agent_chat_threads_dir(base_dir), session_profile_prepared_root_dir(base_dir)];
        let paths = host_paths.iter().map(|path| host_to_box_path(&map, path)).collect::<Result<_>>()?;
        connection.request(box_methods::AgentEnsurePaths, BoxAgentEnsurePathsParams { paths }, request_options(Some(signal), Some(60_000))).await?;
        Ok(StepOutcome::done())
    }

    async fn sync_config(&self, box_id: &str, signal: &AbortSignal) -> Result<StepOutcome> {
        let Some(sync) = &self.deps.config_sync else { return Ok(StepOutcome::skipped("Config sync is not available in this build.")) };
        let homes = (self.deps.managed_agent_homes)();
        if homes.is_empty() {
            return Ok(StepOutcome::skipped("No managed agent accounts to sync."));
        }
        let count = homes.len();
        let mut failures: Vec<String> = Vec::new();
        // "Claude account 2 of 5 · 1,240 of 2,000 files" while it runs.
        let progress = self.step_progress(box_id, BoxSetupStepId::Config);
        let mut by_agent: IndexMap<BoxAgentId, Vec<ManagedAgentHome>> = IndexMap::new();
        for home in homes {
            by_agent.entry(home.agent).or_default().push(home);
        }
        let synced = async {
            // One call per agent: the dirs its homes share are compared and sent once, not per home.
            for (&agent, group) in &by_agent {
                signal.throw_if_aborted()?;
                let numbered: Vec<(usize, &ManagedAgentHome)> = group.iter().enumerate().collect();
                let Err(error) = self.sync_homes(&**sync, box_id, agent, &numbered, group.len(), signal, &progress).await else { continue };
                if signal.aborted() {
                    return Err(error);
                }
                // Home by home, to say which ones fail.
                for home in &numbered {
                    signal.throw_if_aborted()?;
                    if let Err(error) = self.sync_homes(&**sync, box_id, agent, &[*home], group.len(), signal, &progress).await {
                        if signal.aborted() {
                            return Err(error);
                        }
                        failures.push(format!("{agent} {}: {}", home.1.account_id, error_line(&error)));
                    }
                }
            }
            Ok(())
        };
        let synced = synced.await;
        progress.close().await;
        synced?;
        if let Some(first) = failures.first() {
            return Err(Error::new(format!("Could not sync {} of {count} account homes ({first}).", failures.len())));
        }
        Ok(StepOutcome::done_with(format!("{count} account home{} synced.", if count == 1 { "" } else { "s" })))
    }

    /// Syncs some homes of one agent, each with its place among the agent's `total`.
    #[allow(clippy::too_many_arguments)]
    async fn sync_homes(
        &self,
        sync: &dyn BoxConfigSync,
        box_id: &str,
        agent: BoxAgentId,
        homes: &[(usize, &ManagedAgentHome)],
        total: usize,
        signal: &AbortSignal,
        progress: &Rc<StepProgress>,
    ) -> Result<()> {
        let name = sync_agent_name(agent);
        let labels: IndexMap<String, String> = homes.iter().map(|(index, home)| (home.home.clone(), format!("{name} account {} of {total}", index + 1))).collect();
        // A shared dir the homes link to is passed after them, once (labelled as shared).
        let label_of = move |root: &str| labels.get(root).cloned().unwrap_or_else(|| format!("{name} shared config"));
        if let Some((_, first)) = homes.first() {
            progress.set(format!("{} · comparing files", label_of(&first.home)));
        }
        let scope = BoxSyncScope { agent: agent.into(), config_roots: homes.iter().map(|(_, home)| home.home.clone()).collect(), thread_id: None };
        let progress = progress.clone();
        let on_progress = move |BoxSyncProgress { root, done, total }: BoxSyncProgress| {
            let count = |value: i64| intl::to_locale_string(value as f64);
            progress.set(if total == 0 {
                format!("{} · comparing files", label_of(&root))
            } else {
                format!("{} · {} of {} files", label_of(&root), count(done), count(total))
            });
        };
        sync.ensure_synced(box_id, &scope, signal.clone(), BoxEnsureSyncedOptions { on_progress: Some(Rc::new(on_progress)) }).await
    }

    async fn git(&self, connection: &Rc<dyn BoxConnection>, args: Vec<String>, cwd: Option<&str>, signal: &AbortSignal, log: &StepLog) -> Result<BoxCommandResult> {
        let spec = BoxCommandSpec {
            command: "git".into(),
            args,
            cwd: cwd.map(str::to_owned),
            env: Some(IndexMap::from([("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())])),
            shell: false,
        };
        run_box_command(&**connection, spec, RunBoxCommandOptions { signal: signal.clone(), on_line: Some(log.clone()) }).await
    }

    /// Runs a setup command within [`TOOLCHAIN_COMMAND_TIMEOUT_MS`].
    async fn run_script(&self, connection: &Rc<dyn BoxConnection>, spec: BoxCommandSpec, signal: &AbortSignal, log: &StepLog) -> Result<BoxCommandResult> {
        let options = RunBoxCommandOptions { signal: bounded(signal, TOOLCHAIN_COMMAND_TIMEOUT_MS), on_line: Some(log.clone()) };
        run_box_command(&**connection, spec, options).await
    }

    async fn clone_repository(&self, box_id: &str, connection: &Rc<dyn BoxConnection>, signal: &AbortSignal, log: StepLog) -> Result<StepOutcome> {
        let project = self.project_of(box_id)?;
        let sys = connection.sys();

        if sys.os == BoxOs::Linux {
            let client = self.run_script(connection, script(git_client_script()), signal, &log).await?;
            if client.code != Some(0) {
                let line = last_line(&client.tail);
                return Err(Error::new(if line.is_empty() { format!("Installing git failed (exit {}).", exit_text(&client)) } else { line.to_owned() }));
            }
        }

        // Git in the box is SSH only: the account's HTTPS URLs rewritten to SSH, the host keys the box may trust for its SSH host,
        // no credential helper, and the workspace identity.
        let known_hosts_path = box_known_hosts_path(sys.os, &sys.home);
        let account_id = project.extra.get(GIT_ACCOUNT_ID).and_then(Value::as_str).filter(|id| !id.is_empty());
        let endpoint = match account_id {
            Some(account_id) => self.deps.git.endpoint(account_id).await?,
            None => None,
        };
        let target = endpoint.as_ref().and_then(box_git_ssh_target);
        let git_config = match (&endpoint, target) {
            (Some(endpoint), Some(target)) => box_git_config(endpoint, &self.deps.git.known_hosts(&target.host, target.port).await?),
            _ => None,
        };
        let known_hosts = git_config.as_ref().map(|config| config.known_hosts.clone()).unwrap_or_default();
        let strict_host_keys = !str16::trim(&known_hosts).is_empty();
        connection.write_file(&known_hosts_path, known_hosts.into(), BoxWriteFileOptions { mode: Some(0o644), mkdirs: Some(true) }).await?;
        let identity = match account_id {
            Some(account_id) => self.deps.git.identity(account_id).await?,
            None => None,
        };
        let auth_note = match (&git_config, account_id) {
            (None, Some(_)) => "; the account has no SSH endpoint, so git in the box has no authenticated access",
            _ => "",
        };
        let commands = box_git_config_commands(&BoxGitConfigInput {
            os: sys.os,
            known_hosts_path,
            strict_host_keys,
            entries: git_config.map(|config| config.entries).unwrap_or_default(),
            identity: identity.clone(),
        });
        for BoxGitConfigCommand { args, may_be_missing } in commands {
            let shown = args.iter().take(3).cloned().collect::<Vec<_>>().join(" ");
            let result = self.git(connection, args, None, signal, &log).await?;
            // `--unset-all` exits 5 when there was nothing to unset.
            if result.code != Some(0) && !(may_be_missing && result.code == Some(5)) {
                return Err(Error::new(format!("git {shown} failed (exit {}): {}", exit_text(&result), last_line(&result.tail))));
            }
        }
        let identity_note = match &identity {
            Some(identity) => format!("git identity {} <{}>", identity.name, identity.email),
            None => "no git identity (the workspace has no git account)".into(),
        };

        let url = project.remote_url.as_deref().filter(|url| !url.is_empty());
        let (Some(url), false) = (url, matches!(project.source.as_deref(), Some("empty" | "template"))) else {
            let what = if project.source.as_deref() == Some("template") {
                "the template command runs in the first terminal"
            } else {
                "empty project, nothing to clone"
            };
            return Ok(StepOutcome::done_with(format!("Git configured ({identity_note}{auth_note}); {what}.")));
        };

        let map = connection.paths();
        let box_dir = host_to_box_path(&map, &project.path)?;
        let git_dir = if map == BoxPathMap::Identity { format!("{box_dir}/.git") } else { format!("{box_dir}\\.git") };
        let stat = BoxFsStatParams { path: git_dir, follow_symlinks: None };
        if connection.request(box_methods::FsStat, stat, request_options(Some(signal), None)).await?.is_some() {
            return Ok(StepOutcome::done_with("Already cloned."));
        }
        let clone_signal = bounded(signal, CLONE_TIMEOUT_MS);
        let parent = host_to_box_path(&map, &dirname(&project.path))?;
        let dest = basename(&project.path);
        let ref_ = project.r#ref.as_deref().filter(|ref_| !ref_.is_empty());
        let at_ref = |before: &str, after: &str| ref_.map(|ref_| format!("{before}{ref_}{after}")).unwrap_or_default();
        // The SSH form of the account's HTTPS URLs: the box has no token to clone over HTTPS with.
        let clone_url = endpoint.as_ref().map_or_else(|| url.to_owned(), |endpoint| box_clone_url(endpoint, url));
        log(&format!("git clone {clone_url}{}", at_ref(" (", ")")));
        let mut commit = ref_.filter(|ref_| is_full_sha(ref_));
        let branch = if commit.is_none() { ref_ } else { None };
        let mut result = self.git(connection, clone_args(&clone_url, &dest, branch), Some(&parent), &clone_signal, &log).await?;
        if result.code != Some(0)
            && commit.is_none()
            && let Some(ref_) = ref_
            && may_be_abbreviated_sha(ref_)
            && is_missing_remote_ref(&result.tail)
        {
            commit = Some(ref_);
            result = self.git(connection, clone_args(&clone_url, &dest, None), Some(&parent), &clone_signal, &log).await?;
        }
        if result.code != Some(0) {
            return Err(Error::new(format!("git clone failed (exit {}): {}", exit_text(&result), last_line(&result.tail))));
        }
        if let Some(commit) = commit {
            let checkout = |commit: &str| ["checkout", "--detach", commit].map(str::to_owned).to_vec();
            let mut checked_out = self.git(connection, checkout(commit), Some(&box_dir), &clone_signal, &log).await?;
            if checked_out.code != Some(0) && is_full_sha(commit) {
                // Not among the cloned refs (a fork's PR head): fetch it by id, as the host clone does.
                let fetch = ["fetch", "origin", commit].map(str::to_owned).to_vec();
                let fetched = self.git(connection, fetch, Some(&box_dir), &clone_signal, &log).await?;
                if fetched.code == Some(0) {
                    checked_out = self.git(connection, checkout("FETCH_HEAD"), Some(&box_dir), &clone_signal, &log).await?;
                }
            }
            if checked_out.code != Some(0) {
                return Err(Error::new(format!("Cloned, but could not check out {commit}.")));
            }
        }
        Ok(StepOutcome::done_with(format!("Cloned{}; {identity_note}{auth_note}.", at_ref(" at ", ""))))
    }

    async fn install_toolchain(&self, box_id: &str, connection: &Rc<dyn BoxConnection>, signal: &AbortSignal, log: StepLog) -> Result<StepOutcome> {
        let project = self.project_of(box_id)?;
        let sys = connection.sys();
        if sys.os == BoxOs::Win32 {
            return Ok(StepOutcome::skipped("Automatic toolchain setup is not available on Windows boxes."));
        }
        let box_dir = host_to_box_path(&connection.paths(), &project.path)?;
        if self.require(box_id)?.provider == "byo" {
            log("Your own machine: system packages and swap are left as they are.");
        } else if sys.os == BoxOs::Linux && !(sys.is_root || sys.can_elevate) {
            log("No root access in the box: skipped installing bubblewrap (Codex's sandbox).");
        } else if sys.os == BoxOs::Linux {
            // Codex's sandbox needs bubblewrap; best effort, never the step's failure.
            log("Checking bubblewrap (Codex's sandbox).");
            let bwrap = self.run_script(connection, script(bubblewrap_script()), signal, &log).await?;
            if bwrap.code != Some(0) {
                log(&format!("Could not install bubblewrap (exit {}); Codex runs without its sandbox here.", exit_text(&bwrap)));
            }
            if !sys.container {
                // Test runs the agents start can exhaust memory; best effort, never the step's failure.
                log("Checking swap.");
                let swap = script(swap_script(box_swap_gi_b(sys.mem_bytes as f64), SWAP_PATH, SWAP_FSTAB));
                let swap = self.run_script(connection, swap, signal, &log).await?;
                if swap.code != Some(0) {
                    log(&format!("Could not add swap (exit {}); a run that exhausts memory meets the OOM killer at once.", exit_text(&swap)));
                }
            }
        }
        // Before the repo's own tools: a version file it has still decides the global Node.js.
        log("Checking Node.js (npm-installed agent CLIs and npx MCP servers).");
        let system_packages = sys.os == BoxOs::Linux && self.require(box_id)?.provider != "byo";
        let node = self.run_script(connection, script(node_script(NodeScriptOptions { system_packages })), signal, &log).await?;
        // Fails the step once the repo's own commands had their chance: they may not need Node.js.
        let node_failure = (node.code != Some(0)).then(|| {
            format!("Could not install Node.js (exit {}), so Codex, Grok and OpenCode cannot be installed with npm; see the setup log.", exit_text(&node))
        });
        if let Some(failure) = &node_failure {
            log(failure);
        }
        let mut input = ToolchainInput { os: sys.os, docker: sys.docker, project_dir: box_dir.clone(), present: Default::default(), contents: Default::default() };
        for &file in TOOLCHAIN_PROBE_FILES {
            let path = format!("{box_dir}/{file}");
            let stat = BoxFsStatParams { path: path.clone(), follow_symlinks: None };
            let info = connection.request(box_methods::FsStat, stat, request_options(Some(signal), None)).await?;
            if info.is_none_or(|info| info.kind != BoxFsKind::File) {
                continue;
            }
            input.present.insert(file.to_owned());
            if TOOLCHAIN_READ_FILES.contains(&file) {
                let options = BoxReadFileOptions { offset: None, length: Some(FILE_READ_MAX as i64), signal: Some(signal.clone()) };
                input.contents.insert(file.to_owned(), read_text(connection.read_file(&path, options).await?, FILE_READ_MAX).await?);
            }
        }
        let plan = plan_toolchain(&input);
        for note in &plan.notes {
            log(note);
        }
        for command in &plan.commands {
            log(&format!("$ {}", command.label));
            let spec = BoxCommandSpec { cwd: Some(box_dir.clone()), ..script(command.script.clone()) };
            let result = self.run_script(connection, spec, signal, &log).await?;
            if result.code != Some(0) {
                return Err(Error::new(format!("{} failed (exit {}).", command.label, exit_text(&result))));
            }
        }
        if let Some(failure) = node_failure {
            return Err(Error::new(failure));
        }
        Ok(match plan.mode {
            ToolchainPlanMode::None => StepOutcome::done_with("Nothing to install."),
            ToolchainPlanMode::Devcontainer => StepOutcome::done_with("The devcontainer is up."),
            _ => StepOutcome::done_with(plan.commands.iter().map(|command| command.label.as_str()).collect::<Vec<_>>().join("; ")),
        })
    }

    /// The CLI of every agent with a managed account, so a chat's first turn does not wait for (or fail at) its install. A failure fails
    /// the step, not the box; the chat tries the install again.
    async fn install_agent_clis(&self, connection: &Rc<dyn BoxConnection>, signal: &AbortSignal, log: StepLog) -> Result<StepOutcome> {
        let Some(clis) = &self.deps.agent_clis else {
            return Ok(StepOutcome::skipped("Installing agent CLIs is not available in this build."));
        };
        let agents: IndexSet<BoxAgentId> = (self.deps.managed_agent_homes)().iter().map(|home| home.agent).collect();
        if agents.is_empty() {
            return Ok(StepOutcome::skipped("No agent accounts; a CLI is installed when its first chat starts."));
        }
        let (mut installed, mut present, mut failures) = (Vec::new(), Vec::new(), Vec::new());
        for agent in agents {
            signal.throw_if_aborted()?;
            let name = sync_agent_name(agent);
            // The install itself is bounded (`BOX_INSTALL_TIMEOUT_MS`); an abort stops waiting for it.
            let (clis, connection, on_progress) = (clis.clone(), connection.clone(), log.clone());
            let ensured = rt::spawn(async move { clis.ensure(connection, agent, on_progress).await });
            match abortable(ensured, signal, |reason| reason).await {
                Ok(result) if result.installed => installed.push(name),
                Ok(_) => present.push(name),
                Err(error) if signal.aborted() => return Err(error),
                Err(error) => {
                    log(&format!("{name}: {}", error_line(&error)));
                    failures.push(name);
                }
            }
        }
        if !failures.is_empty() {
            return Err(Error::new(format!("Could not install {}; see the setup log.", failures.join(", "))));
        }
        let mut parts = Vec::new();
        if !installed.is_empty() {
            parts.push(format!("Installed {}", installed.join(", ")));
        }
        if !present.is_empty() {
            parts.push(format!("{} already there", present.join(", ")));
        }
        Ok(StepOutcome::done_with(format!("{}.", parts.join("; "))))
    }

    /// Run one setup step: skipped when a resumed setup finished it already; otherwise `running`, then `done`/`skipped` or `failed` (its
    /// message). Resolves whether setup may go on past it.
    async fn run_step(&self, box_id: &str, id: BoxSetupStepId, signal: &AbortSignal, run: impl AsyncFnOnce(StepLog) -> Result<StepOutcome>) -> Result<bool> {
        signal.throw_if_aborted()?;
        let record = self.require(box_id)?;
        match step_of(&record, id).map(|step| step.state.as_str()) {
            Some("done" | "skipped") => return Ok(true),
            Some("failed") if !matches!(id, BoxSetupStepId::Create | BoxSetupStepId::Connect | BoxSetupStepId::Paths) => return Ok(true),
            _ => {}
        }
        let log = self.step_log(box_id, id);
        let running = StepPatch { state: BoxSetupStepState::Running, started_at: Some(self.iso()), finished_at: None, message: None };
        self.patch_step(box_id, id, running).await?;
        log(&format!("{}…", &SETUP_STEP_LABELS[id]));
        let ended = async {
            let outcome = run(log.clone()).await?;
            signal.throw_if_aborted()?;
            let patch = StepPatch { state: outcome.state, started_at: None, finished_at: Some(self.iso()), message: outcome.message.clone() };
            self.patch_step(box_id, id, patch).await?;
            let message = outcome.message.unwrap_or_default();
            log(&if outcome.state == BoxSetupStepState::Skipped {
                format!("Skipped: {message}")
            } else if message.is_empty() {
                "Done.".into()
            } else {
                format!("Done: {message}")
            });
            Ok(())
        };
        let Err(error) = ended.await else { return Ok(true) };
        if signal.aborted() || is_abort_error(&error) {
            return Err(error);
        }
        self.fail_step(box_id, id, &error, &log).await?;
        Ok(false)
    }

    fn step_log(&self, box_id: &str, id: BoxSetupStepId) -> StepLog {
        let (setup_log, box_id) = (self.deps.setup_log.clone(), box_id.to_owned());
        Rc::new(move |line| setup_log.append(&box_id, &format!("[{id}] {line}")).detach())
    }

    async fn fail_step(&self, box_id: &str, id: BoxSetupStepId, error: &Error, log: &StepLog) -> Result<()> {
        let message = error_line(error);
        log(&format!("Failed: {message}"));
        let failed = StepPatch { state: BoxSetupStepState::Failed, started_at: None, finished_at: Some(self.iso()), message: Some(message) };
        self.patch_step(box_id, id, failed).await
    }

    fn step_message(&self, box_id: &str, id: BoxSetupStepId) -> String {
        let record = self.deps.store.get(box_id);
        let message = record.as_ref().and_then(|record| step_of(record, id)?.message.as_ref()?.as_deref()).filter(|message| !message.is_empty());
        let label = &SETUP_STEP_LABELS[id];
        message.map_or_else(|| format!("{label} failed."), |message| format!("{label} failed: {message}"))
    }

    fn step_progress(&self, box_id: &str, step: BoxSetupStepId) -> Rc<StepProgress> {
        Rc::new(StepProgress {
            store: self.deps.store.clone(),
            clock: self.deps.clock.clone(),
            box_id: box_id.to_owned(),
            step,
            last: Cell::new(None),
            pending: RefCell::default(),
            timer: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
        })
    }

    /// A `running` patch clears the step's end; every patch sets its message.
    async fn patch_step(&self, box_id: &str, id: BoxSetupStepId, patch: StepPatch) -> Result<()> {
        self.deps
            .store
            .update(box_id, move |record| {
                let purpose = if record.purpose == "temporary" { BoxPurpose::Temporary } else { BoxPurpose::Project };
                let steps = record.setup.get_or_insert_with(|| initial_stored_setup(purpose));
                let index = steps.iter().position(|step| step.id == id.as_str()).unwrap_or_else(|| {
                    steps.push(StoredBoxSetupStep {
                        id: id.as_str().into(),
                        label: SETUP_STEP_LABELS[id].into(),
                        started_at: Some(None),
                        ..Default::default()
                    });
                    steps.len() - 1
                });
                if let Some(step) = steps.get_mut(index) {
                    step.state = patch.state.as_str().into();
                    if patch.started_at.is_some() {
                        step.started_at = Some(patch.started_at);
                    }
                    step.finished_at = Some(patch.finished_at);
                    step.message = Some(patch.message);
                }
                Ok(())
            })
            .await?;
        Ok(())
    }

    // Destroy

    async fn run_destroy(&self, box_id: &str, reason: BoxDestroyedReason, message: Option<&str>) -> Result<Rc<StoredBox>> {
        let before = self.require(box_id)?;
        if before.state == "destroyed" {
            return Ok(before);
        }
        // Stop setup first; its create may still land a provider ref.
        self.stop_setup(box_id).await;
        let given = message.filter(|message| !message.is_empty());
        let pending = given.map(str::to_owned);
        self.deps
            .store
            .update(box_id, move |record| {
                record.state = "destroying".into();
                record.state_reason = Some(Some("Destroying…".into()));
                record.extra.insert(PENDING_DESTROY_REASON.into(), reason.as_str().into());
                match pending {
                    Some(message) => _ = record.extra.insert(PENDING_DESTROY_MESSAGE.into(), message.into()),
                    None => _ = json::delete(&mut record.extra, PENDING_DESTROY_MESSAGE),
                }
                Ok(())
            })
            .await?;
        let record = self.require(box_id)?;
        let adapter = self.adapter_of(&record);
        let label = adapter.as_ref().map_or(record.provider.as_str(), |adapter| adapter.label());
        let why = given.map(|message| format!(": {message}")).unwrap_or_default();
        self.deps.setup_log.append(box_id, &format!("Destroying ({reason}){why}.")).detach();
        if let Err(error) = self.destroy_instance(&record, adapter.as_deref()).await {
            let line = error_line(&error);
            self.deps.logger.error(&format!("Box {box_id} destroy failed {line}"));
            self.deps.setup_log.append(box_id, &format!("Destroy failed: {line}")).detach();
            let state_reason = format!("Destroy failed: {line} It may still be billing — retry.");
            let written = self.deps.store.update(box_id, move |next| {
                next.state = "destroy-failed".into();
                next.state_reason = Some(Some(state_reason));
                Ok(())
            });
            if let Err(error) = written.await {
                self.deps.logger.error(&format!("Box {box_id}: could not record the failed destroy {}", error_line(&error)));
            }
            (self.deps.on_provider_error)(&record.provider);
            return Err(BoxError::new(502, BoxErrorCode::BoxProviderError, format!("Could not destroy the box at {label}: {line}")).into());
        }
        self.revoke(box_id).await;
        if record.connect_route.as_deref() == Some("tailscale")
            && let Some(keys) = self.deps.connectivity.tailscale_keys()
        {
            let options = TailscaleRemoveNodeOptions { box_id: box_id.to_owned(), signal: AbortSignal::timeout(30_000) };
            if let Err(error) = keys.remove_node(options).await {
                self.deps.logger.warn(&format!("Could not remove the tailnet node of box {box_id} {}", error_line(&error)));
            }
        }
        let text = message.map_or_else(|| destroyed_reason_text(reason, label), str::to_owned);
        let destroyed = self.finish_destroyed(box_id, reason, &text, false).await?;
        self.deps.setup_log.append(box_id, &format!("Destroyed: {text}")).detach();
        Ok(destroyed)
    }

    /// Destroys what a record may have at its provider.
    async fn destroy_instance(&self, record: &StoredBox, adapter: Option<&dyn BoxProviderAdapter>) -> Result<()> {
        if record.kind == "macos" {
            self.shutdown_agent(&record.id).await;
        }
        // A create that was sent but returned no ref (it failed, or a restart cut it off) may have made an instance.
        let create_running = step_of(record, BoxSetupStepId::Create).is_some_and(|step| step.state == "running");
        let unconfirmed = record.extra.contains_key(CREATE_REQUESTED_AT) || create_running;
        if record.provider_ref.is_none() && !unconfirmed {
            return Ok(());
        }
        let Some(adapter) = adapter else {
            return Err(Error::new(format!("This build has no adapter for the provider \"{}\".", record.provider)));
        };
        let Some(credentials) = self.deps.connectivity.credentials(adapter.id()).await? else {
            return Err(Error::new(format!("{} is not connected any more; reconnect it to destroy this box.", adapter.label())));
        };
        let mut ref_ = record.provider_ref.clone();
        if ref_.is_none() {
            ref_ = self.find_instance(adapter, &credentials, record).await?;
            if let Some(found) = ref_.clone() {
                self.deps
                    .store
                    .update(&record.id, move |next| {
                        next.provider_ref.get_or_insert(found);
                        Ok(())
                    })
                    .await?;
            }
        }
        match ref_ {
            Some(ref_) => self.destroy_and_confirm(adapter, &credentials, &ref_).await,
            None => Ok(()),
        }
    }

    async fn finish_destroyed(&self, box_id: &str, reason: BoxDestroyedReason, text: &str, cleanup_owed: bool) -> Result<Rc<StoredBox>> {
        let _ = self.deps.store.set_windows_password(box_id, None).await;
        let (at, text) = (self.iso(), text.to_owned());
        let destroyed = self.deps.store.update(box_id, move |record| {
            record.state = "destroyed".into();
            record.destroyed_at = Some(Some(at));
            record.destroyed_reason = Some(Some(reason.as_str().into()));
            record.state_reason = Some(Some(text));
            if cleanup_owed {
                record.extra.insert(CLEANUP_OWED.into(), true.into());
            }
            json::delete(&mut record.extra, PENDING_DESTROY_REASON);
            json::delete(&mut record.extra, PENDING_DESTROY_MESSAGE);
            Ok(())
        });
        match destroyed.await? {
            Some(destroyed) => Ok(destroyed),
            None => self.require(box_id),
        }
    }

    /// Destroy, then poll the provider (with backoff, bounded) until it reports the instance gone. A failed status poll is retried like a
    /// "not gone yet" answer until the deadline.
    async fn destroy_and_confirm(&self, adapter: &dyn BoxProviderAdapter, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef) -> Result<()> {
        let signal = AbortSignal::timeout(DESTROY_CONFIRM_MS);
        let options = ProviderCallOptions { signal: signal.clone() };
        adapter.destroy(credentials, ref_, &options).await?;
        let mut last_error = None;
        let mut backoff = DESTROY_POLL_MS.iter().copied();
        let mut wait = 0;
        loop {
            match adapter.status(credentials, ref_, &options).await {
                Ok(status) if status.state == ProviderInstanceState::Gone => return Ok(()),
                Ok(_) => last_error = None,
                Err(error) => last_error = Some(error),
            }
            if signal.aborted() {
                break;
            }
            // The last wait repeats.
            wait = backoff.next().unwrap_or(wait);
            if self.deps.clock.wait(wait, signal.clone()).await.is_err() {
                break;
            }
        }
        let why = last_error.map(|error| format!(" (last check: {})", error_line(&error))).unwrap_or_default();
        Err(Error::new(format!("{} did not confirm the instance is gone within {} min{why}.", adapter.label(), DESTROY_CONFIRM_MS / 60_000)))
    }

    /// The instance a record without a ref may have, looked up by its marker. `None` when the provider lists none; fails when the listing
    /// does (nothing is confirmed then).
    async fn find_instance(&self, adapter: &dyn BoxProviderAdapter, credentials: &ProviderCredentials, record: &StoredBox) -> Result<Option<ProviderInstanceRef>> {
        let options = ProviderCallOptions { signal: AbortSignal::timeout(DESTROY_CONFIRM_MS) };
        let instances = adapter
            .list_managed(credentials, &options)
            .await
            .map_err(|error| Error::new(format!("Could not check whether {} created the machine ({}).", adapter.label(), error_line(&error))))?;
        let found = instances.into_iter().find(|instance| {
            let marked = || instance_marker(&instance.name, instance.box_id.as_deref()).is_some_and(|marker| marker.box_id == record.id);
            instance.state != ProviderInstanceState::Gone && (instance.name == record.name || marked())
        });
        Ok(found.map(|instance| instance.ref_))
    }

    /// macOS runners: ask `orq-agent` to exit so the job ends successfully before it is cancelled.
    async fn shutdown_agent(&self, box_id: &str) {
        let Some(connection) = self.deps.hub.get(box_id).filter(|connection| connection.connected()) else { return };
        let params = BoxAgentShutdownParams { reason: "destroyed".into(), uninstall: None };
        let _ = connection.request(box_methods::AgentShutdown, params, request_options(None, Some(10_000))).await;
    }

    /// A project's setup on a bring-your-own machine failed: the machine stays with the project, saying why.
    async fn leased_setup_failed(&self, box_id: &str, fatal: &str) {
        let connected = self.deps.hub.get(box_id).is_some_and(|connection| connection.connected());
        let reason = format!("{fatal} Delete the project to free the machine.");
        let written = self.deps.store.update(box_id, move |record| {
            if record.state == "provisioning" {
                record.state = if connected { "ready" } else { "offline" }.into();
                record.state_reason = Some(Some(reason));
            }
            Ok(())
        });
        if let Err(error) = written.await {
            self.deps.logger.warn(&format!("Box {box_id}: could not record the failed setup {}", error_line(&error)));
        }
    }

    /// The background jobs a chat started on a lent machine (`box_exec` with background: true).
    async fn stop_chat_jobs(&self, connection: &Rc<dyn BoxConnection>) {
        let procs = match connection.request(box_methods::ProcList, BoxNoParams {}, request_options(None, Some(10_000))).await {
            Ok(procs) => procs,
            Err(error) => {
                self.deps.logger.warn(&format!("Box {}: could not stop the chat's jobs {}", connection.box_id(), error_line(&error)));
                return;
            }
        };
        let jobs = procs.into_iter().filter(|proc| proc.proc_id.starts_with("job-") && proc.running);
        promise::all_settled(jobs.map(|proc| {
            let connection = connection.clone();
            async move {
                let params = BoxProcSignalParams { proc_id: proc.proc_id, signal: "SIGKILL".into() };
                let _ = connection.request(box_methods::ProcSignal, params, request_options(None, Some(10_000))).await;
            }
        }))
        .await;
    }

    // Helpers

    /// Aborts the box's running setup, if any, and waits until it stopped.
    async fn stop_setup(&self, box_id: &str) {
        let run = self.runs.borrow().get(box_id).cloned();
        if let Some(run) = run {
            run.abort.abort();
            run.pipeline.await;
        }
    }

    async fn revoke(&self, box_id: &str) {
        if let Err(error) = self.deps.hub.revoke(box_id).await {
            self.deps.logger.warn(&format!("Could not revoke box {box_id} {}", error_line(&error)));
        }
    }

    fn adapter_of(&self, record: &StoredBox) -> Option<Rc<dyn BoxProviderAdapter>> {
        self.deps.providers.get(&BoxProviderId::parse(&record.provider)?).cloned()
    }

    fn require(&self, box_id: &str) -> Result<Rc<StoredBox>> {
        self.deps.store.get(box_id).ok_or_else(|| BoxError::new(404, BoxErrorCode::BoxNotFound, format!("No box {box_id}.")).into())
    }

    fn project_of(&self, box_id: &str) -> Result<StoredBoxProject> {
        self.require(box_id)?.project.clone().flatten().ok_or_else(|| Error::new("The box has no project."))
    }

    fn iso(&self) -> String {
        date::iso(self.deps.clock.now())
    }

    /// [`Self::settled`] waits for `run`.
    fn track<T: Clone + 'static>(&self, run: Promise<T>) {
        let id = self.next_inflight.replace(self.next_inflight.get() + 1);
        let Some(this) = self.this.upgrade() else { return };
        let ended = Deferred::new();
        self.inflight.borrow_mut().insert(id, ended.promise());
        rt::spawn(async move {
            run.await;
            this.inflight.borrow_mut().shift_remove(&id);
            ended.resolve(());
        })
        .detach();
    }
}
