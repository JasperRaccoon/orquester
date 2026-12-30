//! Port of packages/api/src/boxes.ts
//!
//! Ephemeral AI VMs ("boxes"): the HTTP/UI contracts. A project box belongs to one project; a temporary box belongs
//! to the agent chat that created it. The wire protocol with `orq-agent` lives in `box_protocol`. Nothing here ever
//! carries a secret value (`keyHint` shows the last four characters at most).
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

string_enum! {
    /// What a box is.
    BoxKind { Linux = "linux", LinuxGpu = "linux-gpu", Windows = "windows", WindowsGpu = "windows-gpu", Macos = "macos" }
}
pub const BOX_KINDS: &[BoxKind] = BoxKind::ALL;

/// Whether an unknown value is a [`BoxKind`] ([`BoxKind::from_value`] gives it).
pub fn is_box_kind(value: &Value) -> bool {
    BoxKind::from_value(value).is_some()
}

/// The type of [`BOX_KIND_LABELS`]: `BOX_KIND_LABELS[kind]`.
pub struct BoxKindLabels(());
/// `Record<BoxKind, string>`: `BOX_KIND_LABELS[BoxKind::Linux]`.
pub static BOX_KIND_LABELS: BoxKindLabels = BoxKindLabels(());
impl BoxKindLabels {
    /// A kind's label.
    pub const fn get(&self, kind: BoxKind) -> &'static str {
        match kind {
            BoxKind::Linux => "Linux VM",
            BoxKind::LinuxGpu => "Linux + GPU",
            BoxKind::Windows => "Windows",
            BoxKind::WindowsGpu => "Windows + GPU",
            BoxKind::Macos => "macOS",
        }
    }
}
impl std::ops::Index<BoxKind> for BoxKindLabels {
    type Output = str;
    fn index(&self, kind: BoxKind) -> &str {
        self.get(kind)
    }
}

string_enum! {
    /// The box's operating system as `orq-agent` reports it (Node's `process.platform` names).
    #[derive(Default)]
    BoxOs { #[default] Linux = "linux", Win32 = "win32", Darwin = "darwin" }
}
string_enum! {
    #[derive(Default)]
    BoxArch { #[default] X64 = "x64", Arm64 = "arm64" }
}
string_enum! {
    BoxLibc { Glibc = "glibc", Musl = "musl" }
}

string_enum! {
    /// Every provider the plugin can rent from.
    BoxProviderId {
        // Linux (and some Windows) VMs
        Hetzner = "hetzner",
        Vultr = "vultr",
        Ionos = "ionos",
        Ovh = "ovh",
        Scaleway = "scaleway",
        Digitalocean = "digitalocean",
        Exoscale = "exoscale",
        Linode = "linode",
        Fly = "fly",
        Morph = "morph",
        Civo = "civo",
        Oracle = "oracle",
        Upcloud = "upcloud",
        // GPU marketplaces and GPU clouds
        Vastai = "vastai",
        Runpod = "runpod",
        Hyperstack = "hyperstack",
        Thunder = "thunder",
        Cloudrift = "cloudrift",
        Massed = "massed",
        Jarvislabs = "jarvislabs",
        Tensordock = "tensordock",
        // macOS through GitHub Actions
        Blacksmith = "blacksmith",
        // The owner's own machines, paired once (free; never destroyed by Orquester)
        Byo = "byo",
    }
}
pub const BOX_PROVIDER_IDS: &[BoxProviderId] = BoxProviderId::ALL;

/// Whether an unknown value is a [`BoxProviderId`].
pub fn is_box_provider_id(value: &Value) -> bool {
    BoxProviderId::from_value(value).is_some()
}

string_enum! {
    /// What a box is for. A bring-your-own machine takes the purpose of its current use.
    BoxPurpose {
        Project = "project",
        Temporary = "temporary",
        /// A device host the device service rents and owns (`threadId: null`; agents cannot `box_exec` it).
        DeviceHost = "device-host",
        /// A bring-your-own machine that is paired and not in use (or still pairing).
        Machine = "machine",
    }
}
pub const BOX_PURPOSES: &[BoxPurpose] = BoxPurpose::ALL;

/// Whether an unknown value is a [`BoxPurpose`].
pub fn is_box_purpose(value: &Value) -> bool {
    BoxPurpose::from_value(value).is_some()
}

/// The provider id of the owner's own machines.
pub const BYO_PROVIDER_ID: BoxProviderId = BoxProviderId::Byo;
string_enum! {
    /// The kinds a bring-your-own machine can be.
    ByoMachineKind { Linux = "linux", Macos = "macos", Windows = "windows" }
}
pub const BYO_MACHINE_KINDS: &[ByoMachineKind] = ByoMachineKind::ALL;
/// How long a pairing command works.
pub const BYO_PAIRING_TTL_MINUTES: i64 = 30;

string_enum! {
    BoxState {
        /// Being created and set up (see `setup`).
        Provisioning = "provisioning",
        /// `orq-agent` is connected and setup finished.
        Ready = "ready",
        /// `orq-agent` dropped while the provider still reports the instance; reconnecting.
        Unreachable = "unreachable",
        /// A destroy call is in flight.
        Destroying = "destroying",
        /// The provider refused or failed the destroy; it may still bill. Retry is offered.
        DestroyFailed = "destroy-failed",
        /// Gone (see `destroyedReason`). Terminal.
        Destroyed = "destroyed",
        /// Bring-your-own machines: waiting for the owner to run the pairing command.
        Pairing = "pairing",
        /// Bring-your-own machines: paired, not connected right now. Never destroyed for it.
        Offline = "offline",
    }
}
pub const BOX_STATES: &[BoxState] = BoxState::ALL;

string_enum! {
    /// Why a box is `destroyed`.
    BoxDestroyedReason {
        /// Its project was deleted in Orquester.
        Deleted = "deleted",
        /// The agent called `destroy_box`.
        Agent = "agent",
        /// Its time limit ran out (macOS job deadline, a temporary box's limit).
        TimeLimit = "time-limit",
        /// The temporary box's chat was closed.
        ChatClosed = "chat-closed",
        /// The provider no longer has the instance.
        ProviderGone = "provider-gone",
        /// The provider reports the instance failed.
        ProviderError = "provider-error",
        /// Creation or setup failed and the instance was torn down.
        ProvisioningFailed = "provisioning-failed",
        /// An instance Orquester had no live record for, cleaned up by the reconciler.
        Orphan = "orphan",
    }
}

/// Whether a box was destroyed by something other than Orquester or its user acting in Orquester.
pub fn box_destroyed_outside_orquester(reason: Option<BoxDestroyedReason>) -> bool {
    matches!(reason, Some(BoxDestroyedReason::ProviderGone | BoxDestroyedReason::ProviderError | BoxDestroyedReason::TimeLimit))
}

string_enum! {
    /// Setup steps, in order. A temporary box runs only `create`, `connect` and `ready`; a device host `create`,
    /// `connect`, `devices` and `ready`; a project box every other one.
    BoxSetupStepId {
        Create = "create",
        Connect = "connect",
        Devices = "devices",
        Paths = "paths",
        Config = "config",
        Tooling = "tooling",
        Clone = "clone",
        Toolchain = "toolchain",
        Agents = "agents",
        Ready = "ready",
    }
}
pub const BOX_SETUP_STEP_IDS: &[BoxSetupStepId] = BoxSetupStepId::ALL;
string_enum! {
    BoxSetupStepState { Pending = "pending", Running = "running", Done = "done", Failed = "failed", Skipped = "skipped" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSetupStep {
    pub id: BoxSetupStepId,
    pub label: String,
    pub state: BoxSetupStepState,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// One line: what failed, or what was skipped and why.
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProjectRef {
    pub workspace: String,
    pub name: String,
    /// The project's host path: identical to its path in the box (except Windows, see `box_protocol`).
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSummary {
    pub id: String,
    pub purpose: BoxPurpose,
    pub kind: BoxKind,
    pub provider: BoxProviderId,
    pub provider_label: String,
    pub region: String,
    pub region_label: String,
    pub size: String,
    pub size_label: String,
    /// The OS image chosen (Windows/macOS version), when the provider offers a choice.
    pub image: Option<String>,
    /// Known once `orq-agent` connected.
    pub os: Option<BoxOs>,
    pub arch: Option<BoxArch>,
    /// Whether the box's `/dev/kvm` is usable (absent: unknown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kvm: Option<bool>,
    pub state: BoxState,
    /// One line explaining the state.
    pub state_reason: Option<String>,
    pub destroyed_reason: Option<BoxDestroyedReason>,
    /// Price recorded at creation, USD per hour (licence fees included). Null when the provider gave none.
    pub hourly_usd: Option<f64>,
    /// Uptime × `hourlyUsd`, an estimate.
    pub estimated_cost_usd: f64,
    pub created_at: String,
    pub ready_at: Option<String>,
    /// When the box is destroyed automatically.
    pub deadline_at: Option<String>,
    pub destroyed_at: Option<String>,
    /// Whether `orq-agent` is connected right now.
    pub connected: bool,
    pub last_seen_at: Option<String>,
    pub project: Option<BoxProjectRef>,
    /// Temporary boxes: the agent-chat thread (= session id) that created it.
    pub thread_id: Option<String>,
    /// Temporary boxes: the agent's short purpose.
    pub purpose_note: Option<String>,
    pub setup: Vec<BoxSetupStep>,
    /// Whether the owner marked this machine for device simulators. Absent: not bring-your-own, or never set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_host: Option<bool>,
    /// Bring-your-own machines only (`provider: "byo"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byo: Option<BoxByoInfo>,
    /// Accounts lent to this box right now. Absent: none, or an older daemon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lent_accounts: Option<Vec<BoxLentAccount>>,
    /// The `orq-<name>` SSH alias the caller may use for this box. Absent: none for this caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_alias: Option<String>,
    /// The exact command that opens a shell on it with `sshAlias`. Present exactly when `sshAlias` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_command: Option<String>,
}

string_enum! {
    /// The agents whose accounts can be lent to a box.
    BoxLendAgent { Claude = "claude", Codex = "codex" }
}
pub const BOX_LEND_AGENTS: &[BoxLendAgent] = BoxLendAgent::ALL;
pub const BOX_LEND_DEFAULT_MINUTES: i64 = 240;
pub const BOX_LEND_MIN_MINUTES: i64 = 10;
pub const BOX_LEND_MAX_MINUTES: i64 = 1440;
/// Most accounts one `box_lend_accounts` call may ask for.
pub const BOX_LEND_MAX_ACCOUNTS: usize = 6;

/// Whether an unknown value is a [`BoxLendAgent`].
pub fn is_box_lend_agent(value: &Value) -> bool {
    BoxLendAgent::from_value(value).is_some()
}

string_enum! {
    BoxLentAccountStatus {
        /// The login is being written to the box.
        Installing = "installing",
        /// The box holds a current login.
        Active = "active",
        /// The box is offline; the login is rewritten when it returns.
        WaitingForVm = "waiting-for-vm",
        /// The last renewal failed for a transient reason; retried while the current token lasts.
        RenewalFailing = "renewal-failing",
        /// The account's login on the host ended; nothing is asked until the owner signs in again.
        NeedsLogin = "needs-login",
    }
}

/// One active lend. Never carries a token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxLentAccount {
    pub id: String,
    pub account_id: String,
    pub agent: BoxLendAgent,
    pub label: String,
    /// The chat that asked; null when that chat no longer exists.
    pub thread_id: Option<String>,
    pub purpose_note: String,
    pub created_at: String,
    /// When the lend ends by itself.
    pub expires_at: String,
    pub status: BoxLentAccountStatus,
    /// One line explaining a status other than `active`; never a secret.
    pub status_message: Option<String>,
    /// Expiry of the token on the box right now (ISO); null when unknown.
    pub token_expires_at: Option<String>,
    /// The account home on the box: its `CLAUDE_CONFIG_DIR` or `CODEX_HOME`.
    pub home: String,
}

/// What a bring-your-own machine's row shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxByoInfo {
    /// The owner's name for the machine.
    pub name: String,
    /// While `pairing`: when the current pairing command stops working (null: none issued, or it was used).
    pub pairing_expires_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxesTotals {
    /// Boxes not `destroyed`.
    pub active_count: i64,
    /// Sum of `hourlyUsd` of active boxes.
    pub hourly_usd: f64,
    /// Estimated spend this calendar month (UTC), destroyed boxes included.
    pub month_estimated_usd: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxesResponse {
    pub boxes: Vec<BoxSummary>,
    pub totals: BoxesTotals,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxResponse {
    pub r#box: BoxSummary,
}

/// The box fields a project row and its chats show (`ProjectSummary.box`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBoxInfo {
    pub box_id: String,
    pub kind: BoxKind,
    pub provider: BoxProviderId,
    pub provider_label: String,
    pub state: BoxState,
    pub state_reason: Option<String>,
    pub destroyed_reason: Option<BoxDestroyedReason>,
    pub hourly_usd: Option<f64>,
    pub deadline_at: Option<String>,
}

/// A summary's [`ProjectBoxInfo`].
pub fn project_box_info(summary: &BoxSummary) -> ProjectBoxInfo {
    ProjectBoxInfo {
        box_id: summary.id.clone(),
        kind: summary.kind,
        provider: summary.provider,
        provider_label: summary.provider_label.clone(),
        state: summary.state,
        state_reason: summary.state_reason.clone(),
        destroyed_reason: summary.destroyed_reason,
        hourly_usd: summary.hourly_usd,
        deadline_at: summary.deadline_at.clone(),
    }
}

/// `CreateProjectRequest.location` for a project that runs in a new box. Its `kind: "box"` is
/// [`ProjectLocationRequest`]'s tag: serialise it as `ProjectLocationRequest::Box(..)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxLocationRequest {
    pub box_kind: BoxKind,
    pub provider: BoxProviderId,
    /// A `BoxSizeOffer.id` from the provider's offers.
    pub size: String,
    /// A `BoxRegionOffer.id`.
    pub region: String,
    /// A `BoxImageOffer.id`, when the provider offers a choice for the kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// macOS: the job's lifetime, ≤ the provider's `maxLifetimeMinutes`. Default: the maximum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_minutes: Option<i64>,
}

/// Where a new project lives; absent = this host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ProjectLocationRequest {
    Host,
    Box(BoxLocationRequest),
}

string_enum! {
    BoxProviderStatus { NotConfigured = "not-configured", Checking = "checking", Connected = "connected", Error = "error" }
}

/// One credential input a provider needs (most need one API key; OVH and Oracle need several).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProviderCredentialField {
    pub id: String,
    pub label: String,
    /// Masked input; never echoed back.
    pub secret: bool,
    /// Optional fields may be left empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optional: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

string_enum! {
    BoxWindowsImageState { None = "none", Preparing = "preparing", Ready = "ready", Failed = "failed" }
}

/// `BoxProviderInfo.windowsImage`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxWindowsImageInfo {
    pub state: BoxWindowsImageState,
    pub message: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProviderInfo {
    pub id: BoxProviderId,
    pub label: String,
    /// The kinds this provider can rent.
    pub kinds: Vec<BoxKind>,
    pub website: String,
    /// Where to create an API key.
    pub credentials_url: String,
    pub credential_fields: Vec<BoxProviderCredentialField>,
    pub status: BoxProviderStatus,
    /// One line when `status` is `error`.
    pub error: Option<String>,
    /// Last four characters of the main key, for recognition.
    pub key_hint: Option<String>,
    /// A one-time account step the owner should know about (ID check, GPU account review).
    pub account_note: Option<String>,
    /// Hard maximum lifetime of one box (macOS: 7200 min). Null = none.
    pub max_lifetime_minutes: Option<i64>,
    /// Providers whose Windows boxes need a one-time prepared image. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_image: Option<BoxWindowsImageInfo>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxProvidersResponse {
    pub providers: Vec<BoxProviderInfo>,
}

/// Body for `PUT box_routes::provider(id)`: field id → value. Validated with a cheap read call before it is saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBoxProviderCredentialsRequest {
    pub credentials: IndexMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxGpuInfo {
    pub model: String,
    pub count: i64,
    pub vram_gb: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxSizeOffer {
    pub id: String,
    pub label: String,
    pub vcpu: f64,
    pub ram_gb: f64,
    pub disk_gb: Option<f64>,
    pub gpu: Option<BoxGpuInfo>,
    /// USD per hour including licence fees for the kind, null when unknown.
    pub hourly_usd: Option<f64>,
    /// Region ids this size is available in; empty = all of the response's regions.
    pub regions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxRegionOffer {
    pub id: String,
    pub label: String,
    pub country: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxImageOffer {
    pub id: String,
    pub label: String,
}

string_enum! {
    /// `BoxOffersResponse.priceSource`.
    BoxPriceSource {
        /// From the provider's API now.
        Live = "live",
        /// Orquester's bundled price table.
        Table = "table",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxOffersResponse {
    pub provider: BoxProviderId,
    pub kind: BoxKind,
    pub sizes: Vec<BoxSizeOffer>,
    pub regions: Vec<BoxRegionOffer>,
    pub images: Vec<BoxImageOffer>,
    pub price_source: BoxPriceSource,
    pub fetched_at: String,
}

/// One card of the New project dialog's "Runs on" row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxKindAvailability {
    pub kind: BoxKind,
    /// Connected providers that rent this kind, cheapest first.
    pub providers: Vec<BoxProviderId>,
    pub from_hourly_usd: Option<f64>,
    /// The smallest provider maximum among `providers`. Null = none, or not every provider has one.
    pub max_lifetime_minutes: Option<i64>,
    /// Why the kind is unavailable even with providers.
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxKindsResponse {
    pub kinds: Vec<BoxKindAvailability>,
}

string_enum! {
    /// How boxes reach this daemon.
    BoxConnectionMode { PublicUrl = "public-url", Tailscale = "tailscale" }
}
string_enum! {
    /// `BoxConnectionSettings.reachable`.
    BoxReachable { Unknown = "unknown", Ok = "ok", Failed = "failed" }
}

/// `BoxConnectionSettings.tailscale`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConnectionTailscale {
    /// A Tailscale API token or OAuth client is stored.
    pub configured: bool,
    pub key_hint: Option<String>,
    pub tailnet: Option<String>,
    /// The daemon's address on the tailnet boxes dial (`https://<host>.<tailnet>.ts.net:<port>`).
    pub daemon_url: Option<String>,
    /// Policy snippet for the owner to paste.
    pub policy_snippet: String,
    /// Tailscale on the daemon's own machine (absent from older daemons).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<BoxLocalTailscale>,
    /// The federated identity macOS (Blacksmith) runners join the tailnet with. Null when not set (absent from older
    /// daemons). Not secret.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub workload_identity: Option<Option<BoxTailscaleWorkloadIdentity>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConnectionSettings {
    pub mode: BoxConnectionMode,
    /// The daemon's public HTTPS origin boxes connect to (`public-url` mode).
    pub public_url: Option<String>,
    pub tailscale: BoxConnectionTailscale,
    pub reachable: BoxReachable,
    pub reachable_message: Option<String>,
    pub checked_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTailscaleWorkloadIdentity {
    /// The federated identity's client id (Tailscale admin console → Trust credentials).
    pub client_id: String,
    /// The audience it expects in the GitHub OIDC token.
    pub audience: String,
}

/// Tailscale on the daemon's machine, read from its `tailscale` CLI. The daemon listens on loopback, so boxes reach
/// it over the tailnet only where `tailscale serve` proxies an HTTPS port to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxLocalTailscale {
    /// The `tailscale` CLI is on the daemon's PATH.
    pub installed: bool,
    /// Its backend is up and logged in (`BackendState` "Running").
    pub running: bool,
    /// This machine's MagicDNS name, e.g. `my-pc.tail1234.ts.net`.
    pub dns_name: Option<String>,
    /// This machine's first Tailscale IPv4 address.
    pub tailnet_ip: Option<String>,
    /// The HTTPS port that serves Orquester, or the one "Set up for me" would use (default 10000).
    pub serve_port: u16,
    /// `tailscale serve` proxies `servePort` on this machine's name to the daemon.
    pub serving: bool,
    /// `https://<dnsName>[:<servePort>]`, the address boxes should dial; null without a MagicDNS name, or when the served ports could not be read.
    pub suggested_url: Option<String>,
    /// The command that serves Orquester on `servePort` (null when Tailscale is not installed or the served ports could not be read).
    pub serve_command: Option<String>,
    /// The daemon's user is Tailscale's operator, so `tailscale serve` changes need no sudo. Absent: not checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_ok: Option<bool>,
}

/// Body for `PUT box_routes::CONNECTION`; secret fields are write-only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBoxConnectionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<BoxConnectionMode>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub public_url: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_daemon_url: Option<Option<String>>,
    /// A Tailscale API access token (`tskey-api-…`), or
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_api_token: Option<String>,
    /// an OAuth client id + secret with `auth_keys` write scope.
    #[serde(rename = "tailscaleOAuthClientId", skip_serializing_if = "Option::is_none")]
    pub tailscale_oauth_client_id: Option<String>,
    #[serde(rename = "tailscaleOAuthClientSecret", skip_serializing_if = "Option::is_none")]
    pub tailscale_oauth_client_secret: Option<String>,
    /// Remove the stored Tailscale credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear_tailscale: Option<bool>,
    /// The federated identity macOS runners join the tailnet with: both together; null or "" clears it.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_workload_client_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub tailscale_workload_audience: Option<Option<String>>,
}

string_enum! {
    BlacksmithSetupStepId { Account = "account", Org = "org", App = "app", Repo = "repo", Test = "test" }
}
string_enum! {
    BlacksmithSetupStepState { Todo = "todo", Running = "running", Ok = "ok", ActionNeeded = "action-needed", Failed = "failed" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlacksmithSetupStep {
    pub id: BlacksmithSetupStepId,
    pub label: String,
    pub state: BlacksmithSetupStepState,
    pub message: Option<String>,
    /// A link the owner must open (create an org, install the Blacksmith app).
    pub action_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlacksmithSetupResponse {
    /// The Git hosting account (Settings → Git hosting) whose token is used.
    pub git_account_id: Option<String>,
    pub org: Option<String>,
    /// The private control repo, `owner/name`.
    pub repo: Option<String>,
    pub steps: Vec<BlacksmithSetupStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBlacksmithSetupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
}

string_enum! {
    /// `BoxConfigChangeFile.change`.
    BoxConfigChangeKind { Added = "added", Modified = "modified", Deleted = "deleted" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConfigChangeFile {
    /// Host path of the file.
    pub path: String,
    pub change: BoxConfigChangeKind,
    /// A hook, an MCP server command, a plugin or skill script, or a file with the executable bit.
    pub executable: bool,
    /// Unified diff, truncated to [`BOX_CONFIG_DIFF_MAX_CHARS`]. Empty for binary files. With `diff_omitted` it is no diff but a line
    /// saying so, which an app that does not know the flag shows.
    pub diff: String,
    pub truncated: bool,
    pub binary: bool,
    /// The file has a diff, left out here: `GET box_routes::config_change(id)` has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_omitted: Option<bool>,
}

string_enum! {
    BoxConfigChangeState { Pending = "pending", Approved = "approved", Denied = "denied", Stale = "stale" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConfigChangeSet {
    pub id: String,
    pub box_id: String,
    /// The chat whose turn made the changes, when one was running.
    pub thread_id: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub state: BoxConfigChangeState,
    pub files: Vec<BoxConfigChangeFile>,
    /// A decided set's `files` are left out here (empty): `GET box_routes::config_change(id)` has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_omitted: Option<bool>,
}

/// UTF-16 units.
pub const BOX_CONFIG_DIFF_MAX_CHARS: usize = 64 * 1024;

/// The sets as rows (also the event's payload): every pending one, its diffs left out (`diff_omitted`), and those decided within the last
/// day, their files left out (`files_omitted`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConfigChangesResponse {
    pub changes: Vec<BoxConfigChangeSet>,
}

/// One set: whole from `GET`, a row as in [`BoxConfigChangesResponse`] from `POST`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxConfigChangeResponse {
    pub change: BoxConfigChangeSet,
}

string_enum! {
    /// `DecideBoxConfigChangeRequest.decision`.
    BoxConfigChangeDecision { Approve = "approve", Deny = "deny" }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideBoxConfigChangeRequest {
    pub decision: BoxConfigChangeDecision,
}

/// TS `boxRoutes`: a constant per fixed path, a function per path with parameters (which it percent-encodes).
pub mod box_routes {
    use super::BoxKind;
    use rt::uri::encode_uri_component;

    /// `GET` → `BoxesResponse`.
    pub const LIST: &str = "/api/boxes";
    /// TS `boxRoutes.box`. `GET` → `BoxResponse`; `DELETE` destroys a box (project boxes: only through project
    /// delete → 409 `BOX_IS_PROJECT`).
    pub fn box_(id: &str) -> String {
        format!("/api/boxes/{}", encode_uri_component(id))
    }
    /// `GET` → text/plain setup log of a box (no secrets).
    pub fn setup_log(id: &str) -> String {
        format!("{}/setup-log", box_(id))
    }
    /// `GET` → `BoxStats` of a connected box; 409 `BOX_NOT_READY` while it is away.
    pub fn stats(id: &str) -> String {
        format!("{}/stats", box_(id))
    }
    /// `GET` → `BoxKindsResponse`.
    pub const KINDS: &str = "/api/boxes/kinds";
    /// `GET` → `BoxProvidersResponse`.
    pub const PROVIDERS: &str = "/api/boxes/providers";
    /// `PUT` `SetBoxProviderCredentialsRequest` → `BoxProviderInfo`; `DELETE` forgets the credentials.
    pub fn provider(id: &str) -> String {
        format!("/api/boxes/providers/{}", encode_uri_component(id))
    }
    /// `GET ?kind=` → `BoxOffersResponse`.
    pub fn offers(id: &str, kind: BoxKind) -> String {
        format!("{}/offers?kind={}", provider(id), encode_uri_component(kind.as_str()))
    }
    /// `POST` → 202; builds the provider's prepared Windows image.
    pub fn windows_image(id: &str) -> String {
        format!("{}/windows-image", provider(id))
    }
    /// `GET` → `BoxConnectionSettings`; `PUT` `SetBoxConnectionRequest` → `BoxConnectionSettings`.
    pub const CONNECTION: &str = "/api/boxes/connection";
    /// `POST` → `BoxConnectionSettings` after a reachability check.
    pub const CONNECTION_TEST: &str = "/api/boxes/connection/test";
    /// `POST` → `BoxConnectionSettings`: runs `tailscale serve` on this machine, stores that URL and checks it. 409
    /// `BOX_CONNECTION_NOT_CONFIGURED` when Tailscale isn't installed or running; 409
    /// `BOX_TAILSCALE_NEEDS_PERMISSION` (`{ code, message, commands }`) when the daemon's user may not change it.
    pub const CONNECTION_TAILSCALE_SERVE: &str = "/api/boxes/connection/tailscale-serve";
    /// `GET` → `BlacksmithSetupResponse`; `PUT` `SetBlacksmithSetupRequest` → the same (runs the automatic steps).
    pub const BLACKSMITH: &str = "/api/boxes/blacksmith";
    /// `POST` → 202; starts a test macOS box, waits for it to connect, destroys it.
    pub const BLACKSMITH_TEST: &str = "/api/boxes/blacksmith/test";
    /// `GET` → `BoxConfigChangesResponse` (pending first).
    pub const CONFIG_CHANGES: &str = "/api/boxes/config-changes";
    /// `GET` → `BoxConfigChangeResponse` with every file and diff; `POST` `DecideBoxConfigChangeRequest` → `BoxConfigChangeResponse`.
    pub fn config_change(id: &str) -> String {
        format!("/api/boxes/config-changes/{}", encode_uri_component(id))
    }
    /// "Run in box" for the agents' own MCP servers: `GET` / `PUT` `SetBoxMcpRunInBoxRequest` →
    /// `BoxMcpRunInBoxResponse`. Persisted in `<appdir>/daemon/box-mcp.json`.
    pub const MCP_RUN_IN_BOX: &str = "/api/boxes/mcp-run-in-box";
    /// REMOTE, box-authenticated (`Authorization: Bearer`), not behind the daemon's user auth: `GET` → the
    /// `orq-agent` executable for `<os>-<arch>[-musl]`.
    pub fn agent_binary(platform: &str) -> String {
        format!("/api/boxes/agent/{}", encode_uri_component(platform))
    }
    /// REMOTE, box-authenticated like [`agent_binary`]: `GET` → the second stage of a staged bootstrap (generic, no
    /// secret in it) for `posix` (VMs) or `container`.
    pub fn bootstrap_script(variant: &str) -> String {
        format!("/api/boxes/bootstrap/{}", encode_uri_component(variant))
    }
    /// REMOTE WebSocket, box-authenticated by its `hello` message.
    pub const CONNECT: &str = "/api/boxes/connect";
    /// `POST` `AddByoMachineRequest` → `ByoPairingResponse`.
    pub const BYO_MACHINES: &str = "/api/boxes/byo";
    /// `PATCH` `UpdateByoMachineRequest` → `BoxResponse`; `DELETE` → `RemoveByoMachineResponse`. 409 `BOX_IN_USE`
    /// while a project or a chat uses it.
    pub fn byo_machine(id: &str) -> String {
        format!("/api/boxes/byo/{}", encode_uri_component(id))
    }
    /// `POST` → `ByoPairingResponse`: a new pairing command for a `pairing` machine (the old one stops working).
    pub fn byo_pairing(id: &str) -> String {
        format!("/api/boxes/byo/{}/pairing", encode_uri_component(id))
    }
    /// REMOTE, NOT behind the daemon's user auth: `GET` → the pairing script for a one-time code, spent by the first
    /// fetch and expiring after `BYO_PAIRING_TTL_MINUTES`; failures are rate-limited per client. 404 for any code
    /// that is not live.
    pub fn pair(code: &str) -> String {
        format!("/api/boxes/pair/{}", encode_uri_component(code))
    }
    /// SOCKET-ONLY (registered on the unix-socket app alone, never on the remote transport): `POST`
    /// `BoxInternalTokenRequest` → `AgentTokenGrant` (an access token, never a refresh token). Refusals:
    /// `{ code, message }` with 400/403/404/409/503/504.
    pub const INTERNAL_TOKEN: &str = "/api/boxes/internal/token";
}

/// One Agent config MCP server and whether a box chat runs it inside the box (else on the host, bridged).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxMcpRunInBoxEntry {
    pub name: String,
    /// The agent whose config holds it (`claude`, `codex`, `grok`).
    pub agent: String,
    pub run_in_box: bool,
}

/// `GET`/`PUT` `box_routes::MCP_RUN_IN_BOX`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxMcpRunInBoxResponse {
    pub servers: Vec<BoxMcpRunInBoxEntry>,
}

/// `PUT` `box_routes::MCP_RUN_IN_BOX`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBoxMcpRunInBoxRequest {
    pub agent: String,
    pub name: String,
    pub run_in_box: bool,
}

string_enum! {
    /// The agent CLIs whose access tokens the daemon hands to a box (`BoxInternalTokenRequest.agent`, `token.get`).
    BoxTokenAgent { Claude = "claude", Codex = "codex", Grok = "grok" }
}

/// Body of `box_routes::INTERNAL_TOKEN`. `minValidSeconds` defaults to 45 minutes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxInternalTokenRequest {
    pub box_id: String,
    pub agent: BoxTokenAgent,
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_valid_seconds: Option<i64>,
    /// The access token the CLI was just refused with: when it is still the account's current token, the broker
    /// renews it (under its usual holder rules) instead of handing it out again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected_access_token: Option<String>,
}

/// Body of `POST box_routes::BYO_MACHINES`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddByoMachineRequest {
    pub kind: ByoMachineKind,
    /// 1–60 characters, shown in lists and on approval cards.
    pub name: String,
}

/// Body of `PATCH box_routes::byo_machine(id)`: the fields to change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateByoMachineRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// "Use for device simulators".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_host: Option<bool>,
}

/// `DELETE box_routes::byo_machine(id)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveByoMachineResponse {
    /// False when the machine was not connected: run `orq-agent uninstall-service` on it by hand.
    pub uninstalled: bool,
    /// Files pairing added that the machine could not remove (no passwordless sudo); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leftovers: Option<Vec<String>>,
}

/// A pairing command, shown once (only a hash of its code is kept).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByoPairingResponse {
    pub r#box: BoxSummary,
    /// `curl -fsSL <daemon>/api/boxes/pair/<code> | sh`; Windows: a `powershell … irm '…' | iex` command.
    pub command: String,
    pub expires_at: String,
}

/// The `/events` channel box changes go out on.
pub const BOXES_CHANNEL: &str = "boxes";
/// Payload: `BoxesResponse`.
pub const BOXES_CHANGED_EVENT: &str = "boxes.changed";
/// Payload: `BoxConfigChangesResponse`.
pub const BOX_CONFIG_CHANGES_EVENT: &str = "boxes.configChanges";
/// Payload: `BoxProvidersResponse`.
pub const BOX_PROVIDERS_CHANGED_EVENT: &str = "boxes.providersChanged";

string_enum! {
    BoxErrorCode {
        BoxesDisabled = "BOXES_DISABLED",
        BoxNotFound = "BOX_NOT_FOUND",
        BoxIsProject = "BOX_IS_PROJECT",
        BoxNotReady = "BOX_NOT_READY",
        BoxProviderNotConfigured = "BOX_PROVIDER_NOT_CONFIGURED",
        BoxProviderError = "BOX_PROVIDER_ERROR",
        BoxInvalidRequest = "BOX_INVALID_REQUEST",
        BoxConnectionNotConfigured = "BOX_CONNECTION_NOT_CONFIGURED",
        BoxUnsupported = "BOX_UNSUPPORTED",
        /// 409 from `CONNECTION_TAILSCALE_SERVE`: the body's `commands` are the two ways to fix it.
        BoxTailscaleNeedsPermission = "BOX_TAILSCALE_NEEDS_PERMISSION",
        // `POST box_routes::config_change(id)` refusals.
        BoxConfigChangeNotFound = "BOX_CONFIG_CHANGE_NOT_FOUND",
        BoxConfigChangeDecided = "BOX_CONFIG_CHANGE_DECIDED",
        /// 410: the box is destroyed (or being destroyed); a box project's files, terminals and git are gone.
        BoxDestroyed = "BOX_DESTROYED",
        /// 409: a bring-your-own machine is used by a project or a chat (release it first).
        BoxInUse = "BOX_IN_USE",
    }
}
