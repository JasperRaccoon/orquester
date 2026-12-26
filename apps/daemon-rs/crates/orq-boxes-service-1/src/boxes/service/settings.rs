//! Port of apps/daemon/src/boxes/service/settings.ts
//!
//! The plugin's settings (spec §6, §11.2, §11.3): provider credentials and their offers, the "Runs on" kinds, the connection route boxes
//! dial, and the Blacksmith macOS setup. Secret values go into box-secrets.json and never come back out: responses carry a `key_hint`
//! (last four characters) at most.
//!
//! Request bodies come as the JSON sent (`Value::Null`: none), so each field is checked here with its own message.
use super::lifecycle::{BoxClock, BoxConnectivity, ConnectRoute};
use crate::boxes::tailscale::local::{DaemonHttpAddress, LocalTailscale, LocalTailscaleReadOptions};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSummary, BlacksmithSetupResponse, BlacksmithSetupStep, BlacksmithSetupStepId, BlacksmithSetupStepState, BoxConnectionMode, BoxConnectionSettings, BoxKind,
    BoxKindAvailability, BoxOffersResponse, BoxProviderId, BoxProviderInfo, BoxProvidersResponse, RepoVisibility,
};
use orq_boxes_1::boxes::contracts::{BoxProviderAdapter, BoxProviderRegistry, ProviderCredentials, TailscaleKeys};
use orq_boxes_providers_2::boxes::providers::blacksmith::{DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
use orq_root_4::boxes::service::store::BoxStore;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{Promise, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// How long a provider's offers are reused.
pub const OFFERS_TTL_MS: i64 = 10 * 60_000;
const PROVIDER_CALL_TIMEOUT_MS: i64 = 30_000;
/// A device-cache dispatch may first re-commit the workflows and wait for GitHub to index them.
const DEVICE_CACHE_CALL_TIMEOUT_MS: i64 = 120_000;
const MAX_CREDENTIAL_CHARS: usize = 16 * 1024;

/// The stored `TailscaleSecrets` with their tailnet. Not `Debug`: it holds secrets.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TailscaleCredentials {
    pub api_token: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
    /// `<name>.ts.net`, derived from the daemon's tailnet URL.
    pub tailnet: Option<String>,
}

/// What [`BoxHostingAccounts::resolve_clone`] makes of a typed repo.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedBoxClone {
    pub url: String,
    pub name: String,
}

/// What [`BoxHostingAccounts::create_repo`] creates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateBoxRepoOptions {
    pub owner: String,
    pub name: String,
    pub visibility: RepoVisibility,
    pub description: Option<String>,
}

/// The connected Git hosting accounts (Settings → Git hosting), through `AccountsService`. Tokens stay on the host.
#[async_trait(?Send)]
pub trait BoxHostingAccounts {
    async fn list(&self) -> Result<Vec<AccountSummary>>;
    /// The account's REST token, or `None` when it has none. Host-only: never returned or logged.
    async fn token(&self, account_id: &str) -> Result<Option<String>>;
    /// Parse a user-typed repo with the account's provider grammar: the clone URL (SSH unless HTTPS is needed) and the default dir name.
    async fn resolve_clone(&self, account_id: &str, input: &str) -> Result<ResolvedBoxClone>;
    /// Create a repo through the provider's API; resolves the URL to clone it over (TS `{ url }`).
    async fn create_repo(&self, account_id: &str, options: CreateBoxRepoOptions) -> Result<String>;
}

/// Options of [`BlacksmithSetupDriver::ensure_control_repo`].
#[derive(Clone)]
pub struct EnsureControlRepoOptions {
    pub daemon_url: String,
    /// The runs join the tailnet with this federated identity first.
    pub tailscale: Option<BlacksmithTailnetJoin>,
    pub signal: AbortSignal,
}

/// The control repo and the workflow file a dispatch names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlacksmithControlRepo {
    /// `owner/name`.
    pub repo: String,
    pub workflow_file: String,
}

/// What [`BlacksmithSetupDriver::adapter_credentials`] is given. Not `Debug`: it holds the token.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct BlacksmithAdapterSetup {
    pub token: String,
    pub org: String,
    pub repo: String,
    pub workflow_file: String,
    /// The identity runs join the tailnet with now (the adapter re-commits the workflow when its template changed).
    pub tailscale: Option<BlacksmithTailnetJoin>,
}

/// The GitHub side of the Blacksmith setup (boxes/github implements it). Every call takes the Git hosting account's token; none returns
/// it. Refusals carry the exact fix (`message`) and, where a browser click is needed, the page (`action_url`).
#[async_trait(?Send)]
pub trait BlacksmithSetupDriver {
    /// Token scopes (`repo`, `workflow`) and that it can create repos in orgs.
    async fn check_account(&self, token: &str, signal: AbortSignal) -> Result<BlacksmithCheck>;
    /// The org exists and the account may create repos in it.
    async fn check_org(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck>;
    /// The Blacksmith GitHub App is installed on the org.
    async fn check_app(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck>;
    /// Create the private control repo (or reuse it), commit the workflow, wait until a dispatch is accepted.
    async fn ensure_control_repo(&self, token: &str, org: &str, options: EnsureControlRepoOptions) -> Result<BlacksmithControlRepo>;
    /// The credentials the Blacksmith adapter takes for this setup.
    fn adapter_credentials(&self, setup: &BlacksmithAdapterSetup) -> ProviderCredentials;
    /// Start the device-cache workflow for one OS (Devices phase 2); resolves its run.
    async fn dispatch_device_cache_warm(&self, credentials: &ProviderCredentials, request: &DeviceCacheWarmRequest, signal: AbortSignal) -> Result<DeviceCacheWarmRun>;
    /// A device-cache run's state.
    async fn device_cache_warm_status(&self, credentials: &ProviderCredentials, run_id: &str, signal: AbortSignal) -> Result<DeviceCacheWarmStatus>;
}

/// What the owner must do before a [`BlacksmithCheck`] passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlacksmithActionNeeded {
    pub message: String,
    pub action_url: Option<String>,
}

/// TS `{ ok: true; message? } | { ok: false; message; actionUrl }`: `Ok` is a pass and its optional note, `Err` a refusal, not a failure.
pub type BlacksmithCheck = std::result::Result<Option<String>, BlacksmithActionNeeded>;

/// The Tailscale federated identity a macOS runner joins the tailnet with (`tailscale/github-action`).
pub use orq_boxes_github_1::boxes::github::workflow_template::BlacksmithTailscale as BlacksmithTailnetJoin;

/// How macOS runners (GitHub Actions, outside the tailnet) reach this daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlacksmithRoute {
    pub mode: BoxConnectionMode,
    pub daemon_url: String,
    /// Set when the runner dials the tailnet URL: the identity it joins with.
    pub join: Option<BlacksmithTailnetJoin>,
}

pub const MACOS_ROUTE_MESSAGE: &str =
    "macOS boxes run on GitHub Actions runners outside your tailnet: set a Public URL (the runner dials it), or add a Tailscale federated identity.";

/// `(box id)`: whether an agent's request may use that machine of the owner's (tailnet machines spec §4.1: a Hidden machine, or one with
/// Commands and SSH off, is unknown to it).
pub type MachineAllowed = Rc<dyn Fn(&str) -> bool>;

/// What [`BoxSettings`] uses.
#[derive(Clone)]
pub struct BoxSettingsDeps {
    pub store: Rc<BoxStore>,
    pub providers: BoxProviderRegistry,
    pub tailscale: Rc<dyn Fn(TailscaleCredentials) -> Rc<dyn TailscaleKeys>>,
    pub accounts: Rc<dyn BoxHostingAccounts>,
    pub blacksmith: Option<Rc<dyn BlacksmithSetupDriver>>,
    /// The daemon's configured public origin, when it has one (the default public URL).
    pub public_origin: Rc<dyn Fn() -> Option<String>>,
    /// Tailscale on this machine (status, `tailscale serve`). Absent: not reported.
    pub local_tailscale: Option<Rc<dyn LocalTailscale>>,
    /// Where the daemon's HTTP transport listens (the Check's reverse proxy hint names its port).
    pub daemon_http: Option<Rc<dyn Fn() -> DaemonHttpAddress>>,
    pub clock: Rc<dyn BoxClock>,
    pub logger: Rc<dyn Logger>,
    /// Provider settings changed (credentials, Blacksmith steps).
    pub providers_changed: Rc<dyn Fn()>,
    /// `(box id)`: whether a box's `orq-agent` is connected now (bring-your-own machines are offered only then). Absent: never.
    pub connected: Option<Rc<dyn Fn(&str) -> bool>>,
}

const BLACKSMITH_STEPS: &[(BlacksmithSetupStepId, &str)] = &[
    (BlacksmithSetupStepId::Account, "GitHub account"),
    (BlacksmithSetupStepId::Org, "GitHub organization"),
    (BlacksmithSetupStepId::App, "Blacksmith GitHub App"),
    (BlacksmithSetupStepId::Repo, "Control repository"),
    (BlacksmithSetupStepId::Test, "Test run"),
];
const NEW_ORG_URL: &str = "https://github.com/account/organizations/new";
const TOKENS_URL: &str = "https://github.com/settings/tokens";

/// A Blacksmith setup step as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredStep {
    pub state: BlacksmithSetupStepState,
    pub message: Option<String>,
    pub action_url: Option<String>,
}

/// `https://host[:port]` without a trailing slash, or `None` when `value` is not an http(s) origin.
pub fn normalize_origin(value: &str) -> Option<String> {
    todo!()
}

/// `<name>.ts.net` from a MagicDNS URL (`https://host.<name>.ts.net:port`), or `None`.
pub fn tailnet_of(url: Option<&str>) -> Option<String> {
    todo!()
}

/// TS `Pick<BoxLocalTailscale, "tailnetIp" | "servePort">`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicySnippetLocal<'a> {
    pub tailnet_ip: Option<&'a str>,
    pub serve_port: u16,
}
impl<'a> From<&'a orq_api_5::api_pkg::BoxLocalTailscale> for PolicySnippetLocal<'a> {
    fn from(local: &'a orq_api_5::api_pkg::BoxLocalTailscale) -> Self {
        Self { tailnet_ip: local.tailnet_ip.as_deref(), serve_port: local.serve_port }
    }
}

/// The tailnet policy lines that let boxes reach only Orquester: this machine's Tailscale IP when known, and the port of the configured
/// tailnet URL (else the port Tailscale serves Orquester on).
pub fn tailscale_policy_snippet(daemon_url: Option<&str>, local: Option<PolicySnippetLocal<'_>>) -> String {
    todo!()
}

/// One provider's cached offers for a kind.
#[derive(Clone)]
struct CachedOffers {
    at: i64,
    value: Promise<Result<BoxOffersResponse>>,
}

/// The plugin's settings over the box store. It is also the lifecycle's [`BoxConnectivity`].
pub struct BoxSettings {
    this: Weak<BoxSettings>,
    deps: BoxSettingsDeps,
    offers_cache: RefCell<IndexMap<(BoxProviderId, BoxKind), CachedOffers>>,
    checking: RefCell<IndexSet<BoxProviderId>>,
    serving: RefCell<Option<Promise<Result<BoxConnectionSettings>>>>,
    /// Blacksmith checks run one at a time; a re-run queues behind the current one.
    blacksmith_runs: RefCell<Promise<()>>,
}
impl BoxSettings {
    pub fn new(deps: BoxSettingsDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            offers_cache: RefCell::default(),
            checking: RefCell::default(),
            serving: RefCell::default(),
            blacksmith_runs: RefCell::new(Promise::resolved(())),
        })
    }

    // Providers

    /// The provider's adapter; a 404 `BoxError` for an unknown id.
    pub fn adapter(&self, id: &str) -> Result<Rc<dyn BoxProviderAdapter>> {
        todo!()
    }

    /// Every provider that rents something.
    pub fn providers_response(&self) -> BoxProvidersResponse {
        todo!()
    }

    /// One provider's row, without any secret.
    pub fn provider_info(&self, adapter: &dyn BoxProviderAdapter) -> BoxProviderInfo {
        todo!()
    }

    /// Validate with a cheap read, then save. Bad credentials are refused (400) and nothing is saved. `body`: a
    /// `SetBoxProviderCredentialsRequest`.
    pub async fn set_credentials(&self, id: &str, body: &Value) -> Result<BoxProviderInfo> {
        todo!()
    }

    /// Forget a provider's credentials. Refused while a box of it may still exist (it could not be destroyed without them).
    pub async fn delete_credentials(&self, id: &str) -> Result<BoxProviderInfo> {
        todo!()
    }

    /// Whether the provider can rent boxes now.
    pub fn configured(&self, id: BoxProviderId) -> bool {
        todo!()
    }

    /// [`BoxConnectivity::credentials`].
    pub async fn credentials(&self, provider: BoxProviderId) -> Result<Option<ProviderCredentials>> {
        todo!()
    }

    // Offers and kinds

    /// A provider's offers for a kind, cached [`OFFERS_TTL_MS`] (a failed fetch is not cached). `kind` as asked: anything but a box kind
    /// (`None` when it is not even a string) is refused. `machine_allowed` (an agent's request): only the owner's machines it may use are
    /// offered.
    pub async fn offers(&self, id: &str, kind: Option<&str>, machine_allowed: Option<MachineAllowed>) -> Result<BoxOffersResponse> {
        todo!()
    }

    /// Forget the provider's cached offers.
    pub fn invalidate_offers(&self, provider_id: BoxProviderId) {
        self.offers_cache.borrow_mut().retain(|(provider, _), _| *provider != provider_id);
    }

    /// Why no box (of `provider`) can be created right now (no route to this daemon), or `None`.
    pub fn route_problem(&self, provider: Option<BoxProviderId>) -> Option<String> {
        todo!()
    }

    /// The cheapest priced size of a provider's offers for a kind (`None` when none has a price or the fetch failed).
    pub async fn cheapest(&self, adapter: &dyn BoxProviderAdapter, kind: BoxKind) -> Option<f64> {
        todo!()
    }

    /// Every kind's providers; `machine_allowed` as in [`Self::offers`].
    pub async fn kinds(&self, machine_allowed: Option<MachineAllowed>) -> Vec<BoxKindAvailability> {
        todo!()
    }

    /// Keep the existing endpoint's refusal: every provider bootstraps Windows boxes directly.
    pub async fn prepare_windows_image(&self, id: &str) -> Result<()> {
        todo!()
    }

    // Connection

    /// The settings with Tailscale on this machine as last read (see [`Self::load_connection_settings`]).
    pub fn connection_settings(&self) -> BoxConnectionSettings {
        todo!()
    }

    /// [`Self::connection_settings`] after reading Tailscale on this machine (cached briefly).
    pub async fn load_connection_settings(&self, options: LocalTailscaleReadOptions) -> BoxConnectionSettings {
        todo!()
    }

    /// Save the parts of `body` (a `SetBoxConnectionRequest`) that are there.
    pub async fn set_connection(&self, body: &Value) -> Result<BoxConnectionSettings> {
        todo!()
    }

    /// Fetch `<url>/api/boxes/agent/linux-x64` without credentials: Orquester's own route answers 401.
    pub async fn test_connection(&self) -> Result<BoxConnectionSettings> {
        todo!()
    }

    /// "Set up for me": serve the daemon on an HTTPS port of this machine's tailnet name (unless it is served already), switch to
    /// Tailscale mode with that URL, and check it. It starts at once; concurrent calls share one run.
    pub fn setup_tailscale_serve(&self) -> Promise<Result<BoxConnectionSettings>> {
        todo!()
    }

    /// [`BoxConnectivity::route`].
    pub fn route(&self, provider: Option<BoxProviderId>) -> Result<ConnectRoute> {
        todo!()
    }

    /// macOS runners are GitHub Actions jobs outside the tailnet: they dial the public URL whenever one is known (whatever the mode), else
    /// the tailnet URL only when they can join it (federated identity).
    pub fn blacksmith_route(&self) -> Result<BlacksmithRoute> {
        todo!()
    }

    /// [`BoxConnectivity::tailscale_keys`].
    pub fn tailscale_keys(&self) -> Option<Rc<dyn TailscaleKeys>> {
        todo!()
    }

    // Blacksmith

    /// Start the Blacksmith device-cache workflow (Devices phase 2 §2 goal 6): builds and saves the device caches of `request.os` that are
    /// missing. Resolves the run id for [`Self::device_cache_warm_status`].
    pub async fn dispatch_device_cache_warm(&self, request: &DeviceCacheWarmRequest) -> Result<DeviceCacheWarmRun> {
        todo!()
    }

    /// A device-cache run's state (`queued` → `running` → `completed`, `conclusion: "success"` when the caches exist).
    pub async fn device_cache_warm_status(&self, run_id: &str) -> Result<DeviceCacheWarmStatus> {
        todo!()
    }

    /// The setup is finished: macOS boxes can be created.
    pub fn blacksmith_ready(&self) -> bool {
        todo!()
    }

    /// Every setup step, in order.
    pub fn blacksmith_steps(&self) -> Vec<BlacksmithSetupStep> {
        todo!()
    }

    /// The whole setup.
    pub fn blacksmith_response(&self) -> BlacksmithSetupResponse {
        todo!()
    }

    /// Store one step's state and announce it.
    pub async fn set_blacksmith_step(&self, id: BlacksmithSetupStepId, step: StoredStep) -> Result<()> {
        todo!()
    }

    /// Save the account and org (`body`: a `SetBlacksmithSetupRequest`), then run the automatic steps in order, stopping at the first that
    /// needs the owner.
    pub async fn set_blacksmith(&self, body: &Value) -> Result<BlacksmithSetupResponse> {
        todo!()
    }

    /// The connection changed (or a Check passed): run the automatic steps again in the background, so a step that failed for want of a
    /// route does not keep its old error. Nothing to do before an account is picked.
    pub fn rerun_blacksmith_checks(&self) {
        todo!()
    }

    /// Every background Blacksmith re-check has finished.
    pub async fn blacksmith_checks_settled(&self) {
        todo!()
    }
}

#[async_trait(?Send)]
impl BoxConnectivity for BoxSettings {
    fn route(&self, provider: Option<BoxProviderId>) -> Result<ConnectRoute> {
        BoxSettings::route(self, provider)
    }
    async fn credentials(&self, provider: BoxProviderId) -> Result<Option<ProviderCredentials>> {
        BoxSettings::credentials(self, provider).await
    }
    fn tailscale_keys(&self) -> Option<Rc<dyn TailscaleKeys>> {
        BoxSettings::tailscale_keys(self)
    }
}
