//! Port of apps/daemon/src/boxes/service/settings.ts
//!
//! The plugin's settings: provider credentials and their offers, the "Runs on" kinds, the connection route boxes
//! dial, and the Blacksmith macOS setup. Secret values go into box-secrets.json and never come back out: responses carry a `key_hint`
//! (last four characters) at most.
//!
//! Request bodies come as the JSON sent (`Value::Null`: none), so each field is checked here with its own message.
use super::connection_check::{CheckContext, fetch_failure_message, status_failure_message};
use super::lifecycle::{BoxClock, BoxConnectivity, ConnectRoute};
use crate::boxes::tailscale::local::{ChangeRefusalReason, DEFAULT_TAILSCALE_SERVE_PORT, DaemonHttpAddress, LocalTailscale, LocalTailscaleReadOptions, tailnet_url};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSummary, BOX_KIND_LABELS, BOX_KINDS, BlacksmithSetupResponse, BlacksmithSetupStep, BlacksmithSetupStepId, BlacksmithSetupStepState, BoxConnectionMode,
    BoxConnectionSettings, BoxConnectionTailscale, BoxErrorCode, BoxKind, BoxKindAvailability, BoxOffersResponse, BoxProviderId, BoxProviderInfo, BoxProviderStatus,
    BoxProvidersResponse, BoxReachable, BoxTailscaleWorkloadIdentity, GitProviderId, RepoVisibility,
};
use orq_boxes_1::boxes::contracts::{BoxProviderAdapter, BoxProviderRegistry, ProviderCallOptions, ProviderCredentials, ProviderInstanceState, ProviderOffers, TailscaleKeys};
use orq_boxes_providers_2::boxes::providers::blacksmith::{DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
use orq_boxes_providers_2::boxes::providers::byo::byo_offers;
use orq_config_3::config_pkg::{BoxConnectionLastCheck, StoredBox};
use orq_root_4::boxes::service::errors::{BoxError, error_line};
use orq_root_4::boxes::service::store::{BlacksmithSettingsRecord, BoxStore, SectionChange, TailscaleSecrets};
use orq_root_4::boxes::service::summary::is_active_record;
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::fetch::{Redirect, RequestInit};
use rt::promise::Deferred;
use rt::url::Url;
use rt::{Error, Promise, Result, date, num, promise, re, sort, str16};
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

/// The values the workflow's Tailscale step takes (workflow_template.rs checks the same).
fn is_workload_value(value: &str) -> bool {
    re!(r"^[A-Za-z0-9._:/-]{1,200}$").test(value)
}

/// `(box id)`: whether an agent's request may use that machine of the owner's (a Hidden machine, or one with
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

/// An empty string reads as a missing one (TS's truthiness).
fn filled(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn key_hint(value: Option<&str>) -> Option<String> {
    value.filter(|value| str16::len(value) >= 8).map(|value| str16::slice_from(value, -4).into_owned())
}

fn invalid(message: impl Into<String>) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

fn not_configured(message: &str) -> Error {
    BoxError::new(409, BoxErrorCode::BoxConnectionNotConfigured, message).into()
}

/// `https://host[:port]` without a trailing slash, or `None` when `value` is not an http(s) origin.
pub fn normalize_origin(value: &str) -> Option<String> {
    let url = Url::parse(str16::trim(value)).ok()?;
    if url.protocol() != "https:" && url.protocol() != "http:" {
        return None;
    }
    if !url.username().is_empty() || !url.password().is_empty() || !url.search().is_empty() || !url.hash().is_empty() {
        return None;
    }
    Some(format!("{}//{}{}", url.protocol(), url.host(), url.pathname().trim_end_matches('/')))
}

/// `<name>.ts.net` from a MagicDNS URL (`https://host.<name>.ts.net:port`), or `None`.
pub fn tailnet_of(url: Option<&str>) -> Option<String> {
    let url = Url::parse(url.filter(|url| !url.is_empty())?).ok()?;
    let found = re!(r"^[^.]+\.(.+\.ts\.net)$", "i").exec(url.hostname())?;
    Some(found.str(1).to_lowercase())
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
    let mut port = local.map_or(DEFAULT_TAILSCALE_SERVE_PORT, |local| local.serve_port).to_string();
    // An unreadable URL keeps the serve port.
    if let Some(Ok(url)) = daemon_url.filter(|url| !url.is_empty()).map(Url::parse) {
        port = match url.port() {
            "" if url.protocol() == "http:" => "80".into(),
            "" => "443".into(),
            port => port.into(),
        };
    }
    let ip = local.and_then(|local| local.tailnet_ip).filter(|ip| re!(r"^[0-9a-f:.]+$", "i").test(ip));
    let mut lines = vec!["// Lets Orquester boxes reach only Orquester's port on the daemon machine.".to_owned()];
    if ip.is_none() {
        lines.push("// Replace <daemon-tailscale-ip> with that machine's Tailscale IP (or a host alias).".into());
    }
    lines.push(r#""tagOwners": { "tag:orq-box": ["autogroup:admin"] },"#.into());
    let ip = ip.unwrap_or("<daemon-tailscale-ip>");
    lines.push(format!(r#""grants": [{{ "src": ["tag:orq-box"], "dst": ["{ip}"], "ip": ["tcp:{port}"] }}]"#));
    lines.join("\n")
}

/// One provider's cached offers for a kind.
#[derive(Clone)]
struct CachedOffers {
    at: i64,
    value: Promise<Result<BoxOffersResponse>>,
}

/// A URL field of a request: `None` when absent, `Some(None)` to clear it.
fn url_field(value: Option<&Value>, name: &str) -> Result<Option<Option<String>>> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(url)) if url.is_empty() => Ok(Some(None)),
        Some(Value::String(url)) => match normalize_origin(url) {
            Some(origin) => Ok(Some(Some(origin))),
            None => Err(invalid(format!("`{name}` must be an http(s) URL without credentials, query or fragment."))),
        },
        Some(_) => Err(invalid(format!("`{name}` must be a URL."))),
    }
}

/// A credential field of a request, as sent.
fn text_field(value: Option<&Value>, name: &str) -> Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) if !str16::trim(text).is_empty() && str16::len(text) <= MAX_CREDENTIAL_CHARS => Ok(Some(text.clone())),
        Some(_) => Err(invalid(format!("`{name}` must be non-empty text."))),
    }
}

/// A federated identity field of a request: `None` when absent, `Some(None)` to clear it.
fn workload_field(value: Option<&Value>, name: &str) -> Result<Option<Option<String>>> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(text)) if str16::trim(text).is_empty() => Ok(Some(None)),
        Some(Value::String(text)) if is_workload_value(str16::trim(text)) => Ok(Some(Some(str16::trim(text).to_owned()))),
        Some(_) => Err(invalid(format!("`{name}` must be up to 200 letters, digits and . _ : / -."))),
    }
}

/// "1 box at X still exists", "2 boxes at X still exist".
fn still_exist(count: usize, label: &str) -> String {
    if count == 1 { format!("1 box at {label} still exists") } else { format!("{count} boxes at {label} still exist") }
}

fn step(state: BlacksmithSetupStepState, message: Option<&str>, action_url: Option<&str>) -> StoredStep {
    StoredStep { state, message: message.map(str::to_owned), action_url: action_url.map(str::to_owned) }
}

/// What one run of the automatic Blacksmith steps found so far.
#[derive(Default)]
struct BlacksmithFindings {
    steps: IndexMap<BlacksmithSetupStepId, StoredStep>,
    control_repo: Option<BlacksmithControlRepo>,
}
impl BlacksmithFindings {
    fn stop(&mut self, id: BlacksmithSetupStepId, state: BlacksmithSetupStepState, message: &str, action_url: Option<&str>) {
        self.steps.insert(id, step(state, Some(message), action_url));
    }
    /// Records a check; whether the run goes on past it.
    fn check(&mut self, id: BlacksmithSetupStepId, result: Result<BlacksmithCheck>) -> bool {
        match result {
            Ok(Ok(message)) => {
                self.steps.insert(id, StoredStep { state: BlacksmithSetupStepState::Ok, message, action_url: None });
                return true;
            }
            Ok(Err(needed)) => self.stop(id, BlacksmithSetupStepState::ActionNeeded, &needed.message, needed.action_url.as_deref()),
            Err(error) => self.stop(id, BlacksmithSetupStepState::Failed, &error_line(&error), None),
        }
        false
    }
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
        let adapter = BoxProviderId::parse(id).and_then(|id| self.deps.providers.get(&id));
        adapter
            .cloned()
            .ok_or_else(|| BoxError::new(404, BoxErrorCode::BoxInvalidRequest, format!("No box provider \"{}\".", str16::slice(id, 0, 64))).into())
    }

    /// Every provider that rents something.
    pub fn providers_response(&self) -> BoxProvidersResponse {
        // An adapter that rents no kind (Thunder: it cannot bootstrap without SSH) is not offered.
        let offered = self.deps.providers.values().filter(|adapter| !adapter.kinds().is_empty());
        BoxProvidersResponse { providers: offered.map(|adapter| self.provider_info(&**adapter)).collect() }
    }

    /// One provider's row, without any secret.
    pub fn provider_info(&self, adapter: &dyn BoxProviderAdapter) -> BoxProviderInfo {
        let id = adapter.id();
        let credentials = self.deps.store.provider_credentials(id.as_str());
        let mut error = None;
        let mut hint = None;
        let status = if id == BoxProviderId::Byo {
            // Nothing to connect: the owner's machines are there whenever the plugin is on.
            BoxProviderStatus::Connected
        } else if id == BoxProviderId::Blacksmith {
            let failed = self.blacksmith_steps().into_iter().find(|step| step.state == BlacksmithSetupStepState::Failed);
            let status = if self.blacksmith_ready() {
                BoxProviderStatus::Connected
            } else if failed.is_some() {
                BoxProviderStatus::Error
            } else {
                BoxProviderStatus::NotConfigured
            };
            error = failed.and_then(|step| step.message);
            status
        } else if self.checking.borrow().contains(&id) {
            BoxProviderStatus::Checking
        } else if let Some(credentials) = credentials {
            let fields = adapter.credential_fields();
            let secret = fields.iter().find(|field| field.secret).or_else(|| fields.first());
            hint = secret.and_then(|secret| key_hint(credentials.get(&secret.id).map(String::as_str)));
            BoxProviderStatus::Connected
        } else {
            BoxProviderStatus::NotConfigured
        };
        BoxProviderInfo {
            id,
            label: adapter.label().to_owned(),
            kinds: adapter.kinds().to_vec(),
            website: adapter.website().to_owned(),
            credentials_url: adapter.credentials_url().to_owned(),
            credential_fields: adapter.credential_fields().to_vec(),
            status,
            error: error.filter(|_| status == BoxProviderStatus::Error),
            key_hint: hint,
            account_note: adapter.account_note().map(str::to_owned),
            max_lifetime_minutes: adapter.max_lifetime_minutes(),
            windows_image: None,
        }
    }

    /// Validate with a cheap read, then save. Bad credentials are refused (400) and nothing is saved. `body`: a
    /// `SetBoxProviderCredentialsRequest`.
    pub async fn set_credentials(&self, id: &str, body: &Value) -> Result<BoxProviderInfo> {
        let adapter = self.adapter(id)?;
        let label = adapter.label();
        if adapter.id() == BoxProviderId::Blacksmith {
            let message = "Blacksmith is set up through its own steps (a Git hosting account and an org).";
            return Err(BoxError::new(409, BoxErrorCode::BoxUnsupported, message).into());
        }
        if adapter.id() == BoxProviderId::Byo {
            let message = "Your own machines need no credentials: add one with Add your machine.";
            return Err(BoxError::new(409, BoxErrorCode::BoxUnsupported, message).into());
        }
        let Some(raw) = body.get("credentials").filter(|raw| raw.is_object() || raw.is_array()) else {
            return Err(invalid("Send `credentials`: field id → value."));
        };
        let mut credentials = ProviderCredentials::new();
        for field in adapter.credential_fields() {
            let value = match raw.get(&field.id) {
                None => "",
                Some(Value::String(value)) => value,
                Some(_) => return Err(invalid(format!("\"{}\" must be text.", field.label))),
            };
            let trimmed = str16::trim(value);
            if str16::len(trimmed) > MAX_CREDENTIAL_CHARS {
                return Err(invalid(format!("\"{}\" is too long.", field.label)));
            }
            if trimmed.is_empty() {
                if field.optional != Some(true) {
                    return Err(invalid(format!("\"{}\" is required.", field.label)));
                }
                continue;
            }
            credentials.insert(field.id.clone(), trimmed.to_owned());
        }
        self.checking.borrow_mut().insert(adapter.id());
        (self.deps.providers_changed)();
        let result = adapter.validate(&credentials, &self.call_options()).await;
        self.checking.borrow_mut().shift_remove(&adapter.id());
        (self.deps.providers_changed)();
        let result = result.map_err(|error| {
            let message = format!("Could not reach {label} to check the key: {}", error_line(&error));
            BoxError::new(502, BoxErrorCode::BoxProviderError, message)
        })?;
        if let Err(message) = result {
            return Err(BoxError::new(400, BoxErrorCode::BoxProviderError, format!("{label} refused the credentials: {message}")).into());
        }
        self.assert_sees_live_boxes(&*adapter, &credentials).await?;
        self.deps.store.set_provider_credentials(adapter.id().as_str(), Some(credentials)).await?;
        self.invalidate_offers(adapter.id());
        (self.deps.providers_changed)();
        Ok(self.provider_info(&*adapter))
    }

    /// The provider's records that may still have an instance.
    fn live_boxes(&self, provider: BoxProviderId) -> Vec<Rc<StoredBox>> {
        self.deps.store.list().into_iter().filter(|record| record.provider == provider.as_str() && is_active_record(record)).collect()
    }

    /// Replacing the credentials of a provider with live boxes is allowed only when the new ones see every one of them: a key for another
    /// account would make them read as gone (the record destroyed, the box billing on). A box still being created with the stored key (no
    /// instance ref yet) blocks it; without a stored key (box-secrets.json was lost) such a box cannot be checked and does not.
    async fn assert_sees_live_boxes(&self, adapter: &dyn BoxProviderAdapter, credentials: &ProviderCredentials) -> Result<()> {
        let live = self.live_boxes(adapter.id());
        if live.is_empty() {
            return Ok(());
        }
        let stored = self.deps.store.provider_credentials(adapter.id().as_str()).is_some();
        let refuse = |detail: String| -> Error {
            let message = format!(
                "{}, and {detail} New credentials must belong to the account the boxes run in; destroy the boxes first to switch accounts.",
                still_exist(live.len(), adapter.label())
            );
            BoxError::new(409, BoxErrorCode::BoxInvalidRequest, message).into()
        };
        for record in &live {
            let Some(provider_ref) = &record.provider_ref else {
                if stored {
                    return Err(refuse(format!("box {} is still being created.", record.name)));
                }
                continue;
            };
            match adapter.status(credentials, provider_ref, &self.call_options()).await {
                Err(error) => {
                    return Err(refuse(format!("the new credentials could not be checked against box {} ({}).", record.name, error_line(&error))));
                }
                Ok(status) if status.state == ProviderInstanceState::Gone => {
                    return Err(refuse(format!("the new credentials cannot see box {}.", record.name)));
                }
                Ok(_) => {}
            }
        }
        Ok(())
    }

    /// Forget a provider's credentials. Refused while a box of it may still exist (it could not be destroyed without them).
    pub async fn delete_credentials(&self, id: &str) -> Result<BoxProviderInfo> {
        let adapter = self.adapter(id)?;
        let provider = adapter.id();
        if provider == BoxProviderId::Byo {
            let message = "Your own machines have no credentials: remove a machine from its row.";
            return Err(BoxError::new(409, BoxErrorCode::BoxUnsupported, message).into());
        }
        let live = self.live_boxes(provider).len();
        if live > 0 {
            let message = format!("{}; destroy {} first.", still_exist(live, adapter.label()), if live == 1 { "it" } else { "them" });
            return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, message).into());
        }
        if provider == BoxProviderId::Blacksmith {
            self.deps.store.update_blacksmith(|_| Ok(SectionChange::Remove)).await?;
        } else {
            self.deps.store.set_provider_credentials(provider.as_str(), None).await?;
        }
        self.invalidate_offers(provider);
        (self.deps.providers_changed)();
        Ok(self.provider_info(&*adapter))
    }

    /// Whether the provider can rent boxes now.
    pub fn configured(&self, id: BoxProviderId) -> bool {
        match id {
            BoxProviderId::Byo => true,
            BoxProviderId::Blacksmith => self.blacksmith_ready(),
            _ => self.deps.store.provider_credentials(id.as_str()).is_some(),
        }
    }

    /// [`BoxConnectivity::credentials`].
    pub async fn credentials(&self, provider: BoxProviderId) -> Result<Option<ProviderCredentials>> {
        if provider != BoxProviderId::Blacksmith {
            return Ok(self.deps.store.provider_credentials(provider.as_str()));
        }
        let setup = self.deps.store.blacksmith();
        let (Some(driver), Some(account), Some(org), Some(repo), Some(workflow_file)) =
            (&self.deps.blacksmith, filled(setup.git_account_id), filled(setup.org), filled(setup.repo), filled(setup.workflow_file))
        else {
            return Ok(None);
        };
        let Some(token) = filled(self.deps.accounts.token(&account).await?) else { return Ok(None) };
        // No route: creates fail on it before they need the workflow.
        let tailscale = self.blacksmith_route().ok().and_then(|route| route.join);
        Ok(Some(driver.adapter_credentials(&BlacksmithAdapterSetup { token, org, repo, workflow_file, tailscale })))
    }

    // Offers and kinds

    /// A provider's offers for a kind, cached [`OFFERS_TTL_MS`] (a failed fetch is not cached). `kind` as asked: anything but a box kind
    /// (`None` when it is not even a string) is refused. `machine_allowed` (an agent's request): only the owner's machines it may use are
    /// offered.
    pub async fn offers(&self, id: &str, kind: Option<&str>, machine_allowed: Option<MachineAllowed>) -> Result<BoxOffersResponse> {
        let adapter = self.adapter(id)?;
        let provider = adapter.id();
        let Some(kind) = kind.and_then(BoxKind::parse) else { return Err(invalid("`kind` must be a box kind.")) };
        if !adapter.kinds().contains(&kind) {
            let message = format!("{} does not rent {} boxes.", adapter.label(), &BOX_KIND_LABELS[kind]);
            return Err(BoxError::new(400, BoxErrorCode::BoxUnsupported, message).into());
        }
        if provider == BoxProviderId::Byo {
            // The machines free right now (never cached: they come and go with their connections).
            let offers = self.free_machines(machine_allowed.as_ref(), kind);
            return Ok(BoxOffersResponse {
                provider,
                kind,
                sizes: offers.sizes,
                regions: offers.regions,
                images: offers.images,
                price_source: offers.price_source,
                fetched_at: date::iso(self.deps.clock.now()),
            });
        }
        let key = (provider, kind);
        let cached = self.offers_cache.borrow().get(&key).cloned();
        if let Some(cached) = cached
            && self.deps.clock.now() - cached.at < OFFERS_TTL_MS
        {
            return cached.value.await;
        }
        let Some(credentials) = self.credentials(provider).await? else {
            return Err(BoxError::new(409, BoxErrorCode::BoxProviderNotConfigured, format!("{} is not connected.", adapter.label())).into());
        };
        // Cached before the call can settle: a failed one takes itself out again.
        let fetched = Deferred::<Result<BoxOffersResponse>>::new();
        let value = fetched.promise();
        self.offers_cache.borrow_mut().insert(key, CachedOffers { at: self.deps.clock.now(), value: value.clone() });
        let (this, clock, options) = (self.this.clone(), self.deps.clock.clone(), self.call_options());
        rt::spawn(async move {
            let result = match adapter.offers(&credentials, kind, &options).await {
                Ok(offers) => Ok(BoxOffersResponse {
                    provider,
                    kind,
                    sizes: offers.sizes,
                    regions: offers.regions,
                    images: offers.images,
                    price_source: offers.price_source,
                    fetched_at: date::iso(clock.now()),
                }),
                Err(error) => {
                    if let Some(this) = this.upgrade() {
                        this.offers_cache.borrow_mut().shift_remove(&key);
                    }
                    let message = format!("Could not load {}'s offers: {}", adapter.label(), error_line(&error));
                    Err(BoxError::new(502, BoxErrorCode::BoxProviderError, message).into())
                }
            };
            fetched.resolve(result);
        })
        .detach();
        value.await
    }

    /// Forget the provider's cached offers.
    pub fn invalidate_offers(&self, provider_id: BoxProviderId) {
        self.offers_cache.borrow_mut().retain(|(provider, _), _| *provider != provider_id);
    }

    /// Why no box (of `provider`) can be created right now (no route to this daemon), or `None`.
    pub fn route_problem(&self, provider: Option<BoxProviderId>) -> Option<String> {
        self.route(provider).err().map(|error| error_line(&error))
    }

    /// The cheapest priced size of a provider's offers for a kind (`None` when none has a price or the fetch failed).
    pub async fn cheapest(&self, adapter: &dyn BoxProviderAdapter, kind: BoxKind) -> Option<f64> {
        let offers = self.offers(adapter.id().as_str(), Some(kind.as_str()), None).await.ok()?;
        offers.sizes.iter().filter_map(|size| size.hourly_usd).reduce(num::min)
    }

    /// The owner's machines of the kind that are free right now, less those `machine_allowed` refuses (an agent's view).
    fn free_machines(&self, machine_allowed: Option<&MachineAllowed>, kind: BoxKind) -> ProviderOffers {
        let mut records = self.deps.store.list();
        if let Some(machine_allowed) = machine_allowed {
            records.retain(|record| record.provider != "byo" || machine_allowed(&record.id));
        }
        byo_offers(records.iter().map(|record| &**record), kind, |box_id| self.deps.connected.as_ref().is_some_and(|connected| connected(box_id)))
    }

    /// Every kind's providers; `machine_allowed` as in [`Self::offers`].
    pub async fn kinds(&self, machine_allowed: Option<MachineAllowed>) -> Vec<BoxKindAvailability> {
        let Some(this) = self.this.upgrade() else { return Vec::new() };
        promise::all_settled(BOX_KINDS.iter().map(|&kind| {
            let (this, machine_allowed) = (this.clone(), machine_allowed.clone());
            async move { this.kind_availability(kind, machine_allowed.as_ref()).await }
        }))
        .await
    }

    async fn kind_availability(self: &Rc<Self>, kind: BoxKind, machine_allowed: Option<&MachineAllowed>) -> BoxKindAvailability {
        // The owner's machines count only while one of the kind is free, and come after every rented provider: they are never the default
        // pick unless nothing else is connected.
        let free_machine = |adapter: &dyn BoxProviderAdapter| adapter.id() != BoxProviderId::Byo || !self.free_machines(machine_allowed, kind).sizes.is_empty();
        let renting: Vec<Rc<dyn BoxProviderAdapter>> = self
            .deps
            .providers
            .values()
            .filter(|adapter| adapter.kinds().contains(&kind) && self.configured(adapter.id()) && free_machine(&***adapter))
            .cloned()
            .collect();
        let mut priced: Vec<(BoxProviderId, Option<f64>)> = promise::all_settled(renting.iter().map(|adapter| {
            let (this, adapter) = (self.clone(), adapter.clone());
            async move { (adapter.id(), this.cheapest(&*adapter, kind).await) }
        }))
        .await;
        sort::sort_by_num(&mut priced, |(a, a_price), (b, b_price)| {
            let own = |id: &BoxProviderId| f64::from(u8::from(*id == BoxProviderId::Byo));
            let difference = own(a) - own(b);
            if difference != 0.0 { difference } else { a_price.unwrap_or(f64::INFINITY) - b_price.unwrap_or(f64::INFINITY) }
        });
        // A kind caps lifetimes only when every provider does: Blacksmith's Linux runners (5 days) next to clouds without a cap must not
        // put a deadline on every Linux box. A box still gets its own provider's maximum (placement).
        let caps: Option<Vec<i64>> = renting.iter().map(|adapter| adapter.max_lifetime_minutes()).collect();
        // macOS runners route differently: a kind is blocked only when none of its providers has a route.
        let route_problems: Option<Vec<String>> = renting.iter().map(|adapter| self.route_problem(Some(adapter.id()))).collect();
        let route_problem = route_problems.and_then(|problems| filled(problems.into_iter().next()));
        let unavailable_reason =
            if renting.is_empty() { Some(format!("No connected provider rents {} boxes.", &BOX_KIND_LABELS[kind])) } else { route_problem };
        BoxKindAvailability {
            kind,
            providers: priced.iter().map(|(id, _)| *id).collect(),
            from_hourly_usd: priced.iter().filter_map(|(_, price)| *price).reduce(num::min),
            max_lifetime_minutes: caps.and_then(|caps| caps.into_iter().min()),
            unavailable_reason,
        }
    }

    /// Keep the existing endpoint's refusal: every provider bootstraps Windows boxes directly.
    pub async fn prepare_windows_image(&self, id: &str) -> Result<()> {
        let adapter = self.adapter(id)?;
        Err(BoxError::new(409, BoxErrorCode::BoxUnsupported, format!("{} needs no prepared Windows image.", adapter.label())).into())
    }

    // Connection

    fn mode(&self) -> BoxConnectionMode {
        if self.deps.store.connection().mode.as_deref() == Some("tailscale") { BoxConnectionMode::Tailscale } else { BoxConnectionMode::PublicUrl }
    }

    fn public_url(&self) -> Option<String> {
        if let Some(stored) = self.deps.store.connection().public_url {
            return stored;
        }
        filled((self.deps.public_origin)()).and_then(|origin| normalize_origin(&origin))
    }

    /// The daemon's tailnet URL as saved, `""` included.
    fn tailscale_daemon_url(&self) -> Option<String> {
        self.deps.store.connection().tailscale_daemon_url.flatten()
    }

    /// The settings with Tailscale on this machine as last read (see [`Self::load_connection_settings`]).
    pub fn connection_settings(&self) -> BoxConnectionSettings {
        self.connection_settings_with(self.deps.local_tailscale.as_ref().and_then(|local| local.cached()))
    }

    fn connection_settings_with(&self, local: Option<orq_api_5::api_pkg::BoxLocalTailscale>) -> BoxConnectionSettings {
        let stored = self.deps.store.connection();
        let secrets = self.deps.store.tailscale();
        let daemon_url = stored.tailscale_daemon_url.flatten();
        let last_check = stored.last_check;
        BoxConnectionSettings {
            mode: self.mode(),
            public_url: self.public_url(),
            tailscale: BoxConnectionTailscale {
                configured: secrets.is_some(),
                key_hint: key_hint(secrets.as_ref().and_then(|secrets| secrets.api_token.as_deref().or(secrets.oauth_client_secret.as_deref()))),
                tailnet: stored.tailnet.flatten().or_else(|| tailnet_of(daemon_url.as_deref())),
                policy_snippet: tailscale_policy_snippet(daemon_url.as_deref(), local.as_ref().map(PolicySnippetLocal::from)),
                daemon_url,
                local,
                workload_identity: Some(
                    self.workload_identity().map(|identity| BoxTailscaleWorkloadIdentity { client_id: identity.oauth_client_id, audience: identity.audience }),
                ),
            },
            reachable: match &last_check {
                None => BoxReachable::Unknown,
                Some(check) if check.ok => BoxReachable::Ok,
                Some(_) => BoxReachable::Failed,
            },
            reachable_message: last_check.as_ref().and_then(|check| check.message.clone().flatten()),
            checked_at: last_check.map(|check| check.at),
        }
    }

    /// [`Self::connection_settings`] after reading Tailscale on this machine (cached briefly).
    pub async fn load_connection_settings(&self) -> BoxConnectionSettings {
        // Not from the cache: a serve change made meanwhile empties it.
        let local = match &self.deps.local_tailscale {
            Some(local) => Some(local.state(LocalTailscaleReadOptions::default()).await),
            None => None,
        };
        self.connection_settings_with(local)
    }

    /// Save the parts of `body` (a `SetBoxConnectionRequest`) that are there.
    pub async fn set_connection(&self, body: &Value) -> Result<BoxConnectionSettings> {
        let mode = match body.get("mode") {
            None => None,
            Some(mode) => match BoxConnectionMode::from_value(mode) {
                Some(mode) => Some(mode),
                None => return Err(invalid("`mode` must be \"public-url\" or \"tailscale\".")),
            },
        };
        let public_url = url_field(body.get("publicUrl"), "publicUrl")?;
        let tailscale_url = url_field(body.get("tailscaleDaemonUrl"), "tailscaleDaemonUrl")?;
        if let Some(Some(url)) = &public_url
            && !url.starts_with("https://")
        {
            return Err(invalid("Boxes reach the public URL over the internet: it must be https."));
        }
        let api_token = text_field(body.get("tailscaleApiToken"), "tailscaleApiToken")?;
        let client_id = text_field(body.get("tailscaleOAuthClientId"), "tailscaleOAuthClientId")?;
        let client_secret = text_field(body.get("tailscaleOAuthClientSecret"), "tailscaleOAuthClientSecret")?;
        if client_id.is_none() != client_secret.is_none() {
            return Err(invalid("Send the Tailscale OAuth client id and secret together."));
        }
        let clear_tailscale = body.get("clearTailscale");
        if clear_tailscale.is_some_and(|clear| !clear.is_boolean()) {
            return Err(invalid("`clearTailscale` must be a boolean."));
        }
        let workload_client_id = workload_field(body.get("tailscaleWorkloadClientId"), "tailscaleWorkloadClientId")?;
        let workload_audience = workload_field(body.get("tailscaleWorkloadAudience"), "tailscaleWorkloadAudience")?;
        if workload_client_id.is_none() != workload_audience.is_none() || (workload_client_id == Some(None)) != (workload_audience == Some(None)) {
            return Err(invalid("Send the Tailscale federated identity's client id and audience together."));
        }

        let trimmed = |value: String| str16::trim(&value).to_owned();
        if clear_tailscale == Some(&Value::Bool(true)) {
            self.deps.store.set_tailscale(None).await?;
        } else if let Some(api_token) = api_token {
            self.deps.store.set_tailscale(Some(TailscaleSecrets { api_token: Some(trimmed(api_token)), ..Default::default() })).await?;
        } else if client_id.is_some() {
            let secrets = TailscaleSecrets { api_token: None, oauth_client_id: client_id.map(trimmed), oauth_client_secret: client_secret.map(trimmed) };
            self.deps.store.set_tailscale(Some(secrets)).await?;
        }
        self.deps
            .store
            .update_connection(move |settings| {
                // The route changed: the last reachability check says nothing about the new one.
                if mode.is_some() || public_url.is_some() || tailscale_url.is_some() {
                    settings.last_check = None;
                }
                if let Some(mode) = mode {
                    settings.mode = Some(mode.as_str().into());
                }
                if let Some(public_url) = public_url {
                    settings.public_url = Some(public_url);
                }
                if let Some(tailscale_url) = tailscale_url {
                    settings.tailnet = Some(tailnet_of(tailscale_url.as_deref()));
                    settings.tailscale_daemon_url = Some(tailscale_url);
                }
                if let Some(client_id) = workload_client_id {
                    settings.tailscale_workload_client_id = Some(client_id);
                    settings.tailscale_workload_audience = Some(workload_audience.flatten());
                }
                Ok(SectionChange::Keep)
            })
            .await?;
        // The Blacksmith control repo step depends on the route: check it again.
        self.rerun_blacksmith_checks();
        Ok(self.load_connection_settings().await)
    }

    /// The route a Check tries.
    fn checked_route(&self) -> (BoxConnectionMode, Option<String>) {
        let mode = self.mode();
        (mode, filled(if mode == BoxConnectionMode::Tailscale { self.tailscale_daemon_url() } else { self.public_url() }))
    }

    /// Fetch `<url>/api/boxes/agent/linux-x64` without credentials: Orquester's own route answers 401.
    pub async fn test_connection(&self) -> Result<BoxConnectionSettings> {
        let route = self.checked_route();
        let (mode, url) = route.clone();
        let tailscale = mode == BoxConnectionMode::Tailscale;
        // The remedy depends on what Tailscale serves right now.
        let local = match &self.deps.local_tailscale {
            Some(local) if tailscale => Some(local.state(LocalTailscaleReadOptions { fresh: true }).await),
            _ => None,
        };
        let context = CheckContext { mode, local, daemon_port: self.deps.daemon_http.as_ref().map(|address| address().port) };
        let mut ok = false;
        let message = if let Some(url) = url {
            let init = RequestInit {
                method: Some("GET".into()),
                redirect: Some(Redirect::Manual),
                signal: Some(AbortSignal::timeout(15_000)),
                ..Default::default()
            };
            match rt::fetch(format!("{url}/api/boxes/agent/linux-x64"), init).await {
                Ok(response) => {
                    if let Some(body) = response.body() {
                        let _ = body.cancel(None).await;
                    }
                    ok = response.status() == 401;
                    if ok { format!("Reachable: {url} answers as Orquester.") } else { status_failure_message(&url, response.status(), &context) }
                }
                Err(error) => fetch_failure_message(&url, &error, &context),
            }
        } else if tailscale {
            "Enter the daemon's tailnet URL first.".into()
        } else {
            "Enter the daemon's public URL first.".into()
        };
        let at = date::iso(self.deps.clock.now());
        let this = self.this.clone();
        self.deps
            .store
            .update_connection(move |settings| {
                // A route saved while this Check waited was not the one it tried.
                if this.upgrade().is_some_and(|this| this.checked_route() == route) {
                    settings.last_check = Some(BoxConnectionLastCheck { at, ok, message: Some(Some(message)), extra: Default::default() });
                }
                Ok(SectionChange::Keep)
            })
            .await?;
        if ok {
            self.rerun_blacksmith_checks();
        }
        Ok(self.load_connection_settings().await)
    }

    /// "Set up for me": serve the daemon on an HTTPS port of this machine's tailnet name (unless it is served already), switch to
    /// Tailscale mode with that URL, and check it. It starts at once; concurrent calls share one run.
    pub fn setup_tailscale_serve(&self) -> Promise<Result<BoxConnectionSettings>> {
        if let Some(serving) = &*self.serving.borrow() {
            return serving.clone();
        }
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Err(Error::new("the box settings are gone"))) };
        let done = Deferred::new();
        let serving = done.promise();
        self.serving.replace(Some(serving.clone()));
        rt::spawn(async move {
            let result = this.run_tailscale_serve().await;
            this.serving.replace(None);
            done.resolve(result);
        })
        .detach();
        serving
    }

    async fn run_tailscale_serve(&self) -> Result<BoxConnectionSettings> {
        let Some(local_tailscale) = &self.deps.local_tailscale else {
            return Err(BoxError::new(409, BoxErrorCode::BoxUnsupported, "This daemon can't run Tailscale commands.").into());
        };
        let fresh = LocalTailscaleReadOptions { fresh: true };
        let local = local_tailscale.state(fresh).await;
        if !local.installed {
            return Err(not_configured("Tailscale isn't installed on this machine: install it and log in, then try again."));
        }
        if !local.running {
            return Err(not_configured("Tailscale isn't running on this machine: start it and log in (`tailscale up`), then try again."));
        }
        let Some(dns_name) = filled(local.dns_name) else {
            return Err(not_configured(
                "This machine has no MagicDNS name: turn on MagicDNS and HTTPS certificates in the Tailscale admin console (DNS), then try again.",
            ));
        };
        let mut port = local.serve_port;
        if !local.serving {
            if filled(local.serve_command).is_none() {
                return Err(not_configured(
                    "Tailscale didn't answer `tailscale serve status` on this machine, so a free port can't be told: check that tailscaled is running (`tailscale status`), then try again.",
                ));
            }
            port = match local_tailscale.serve(port).await {
                Ok(served) => served.port,
                Err(refusal) if refusal.reason == ChangeRefusalReason::Permission => {
                    return Err(BoxError::new(409, BoxErrorCode::BoxTailscaleNeedsPermission, refusal.message).with_commands(refusal.commands).into());
                }
                Err(refusal) => return Err(not_configured(&format!("Tailscale could not serve Orquester: {}", refusal.message))),
            };
            let after = local_tailscale.state(fresh).await;
            if after.serving {
                port = after.serve_port;
            }
        }
        let daemon_url = normalize_origin(&tailnet_url(&dns_name, port));
        self.deps
            .store
            .update_connection(move |settings| {
                settings.mode = Some("tailscale".into());
                settings.tailnet = Some(tailnet_of(daemon_url.as_deref()));
                settings.tailscale_daemon_url = Some(daemon_url);
                settings.last_check = None;
                Ok(SectionChange::Keep)
            })
            .await?;
        self.test_connection().await
    }

    /// [`BoxConnectivity::route`].
    pub fn route(&self, provider: Option<BoxProviderId>) -> Result<ConnectRoute> {
        if provider == Some(BoxProviderId::Byo) {
            // The owner's machine dials the configured URL as it is: in Tailscale mode it must already be on the tailnet (Orquester never
            // joins someone's own machine to it with an ephemeral key).
            if self.mode() == BoxConnectionMode::Tailscale {
                let Some(daemon_url) = filled(self.tailscale_daemon_url()) else {
                    return Err(not_configured("Set the daemon's tailnet URL in Connection first."));
                };
                return Ok(ConnectRoute { mode: BoxConnectionMode::Tailscale, daemon_url, tailscale: None });
            }
            let Some(daemon_url) = filled(self.public_url()) else {
                return Err(not_configured("Your machine has no way to reach this daemon: set its public URL (or Tailscale) in Connection."));
            };
            return Ok(ConnectRoute { mode: BoxConnectionMode::PublicUrl, daemon_url, tailscale: None });
        }
        if provider == Some(BoxProviderId::Blacksmith) {
            let route = self.blacksmith_route()?;
            // The runner joins the tailnet itself (federated identity): no auth key is minted for it.
            return Ok(ConnectRoute { mode: route.mode, daemon_url: route.daemon_url, tailscale: None });
        }
        if self.mode() == BoxConnectionMode::Tailscale {
            let (Some(daemon_url), Some(secrets)) = (filled(self.tailscale_daemon_url()), self.deps.store.tailscale()) else {
                return Err(not_configured("Tailscale is not set up on this daemon: add its credentials and tailnet URL in Connection."));
            };
            let tailscale = Some(self.tailscale_client(secrets, Some(&daemon_url)));
            return Ok(ConnectRoute { mode: BoxConnectionMode::Tailscale, daemon_url, tailscale });
        }
        let Some(daemon_url) = filled(self.public_url()) else {
            return Err(not_configured("Boxes have no way to reach this daemon: set its public URL (or Tailscale) in Connection."));
        };
        Ok(ConnectRoute { mode: BoxConnectionMode::PublicUrl, daemon_url, tailscale: None })
    }

    fn tailscale_client(&self, secrets: TailscaleSecrets, daemon_url: Option<&str>) -> Rc<dyn TailscaleKeys> {
        let TailscaleSecrets { api_token, oauth_client_id, oauth_client_secret } = secrets;
        (self.deps.tailscale)(TailscaleCredentials { api_token, oauth_client_id, oauth_client_secret, tailnet: tailnet_of(daemon_url) })
    }

    fn workload_identity(&self) -> Option<BlacksmithTailnetJoin> {
        let stored = self.deps.store.connection();
        let value = |value: Option<Option<String>>| value.flatten().filter(|value| is_workload_value(value));
        let (oauth_client_id, audience) = (value(stored.tailscale_workload_client_id)?, value(stored.tailscale_workload_audience)?);
        Some(BlacksmithTailnetJoin { oauth_client_id, audience })
    }

    /// macOS runners are GitHub Actions jobs outside the tailnet: they dial the public URL whenever one is known (whatever the mode), else
    /// the tailnet URL only when they can join it (federated identity).
    pub fn blacksmith_route(&self) -> Result<BlacksmithRoute> {
        if let Some(daemon_url) = filled(self.public_url()) {
            return Ok(BlacksmithRoute { mode: BoxConnectionMode::PublicUrl, daemon_url, join: None });
        }
        match (filled(self.tailscale_daemon_url()), self.workload_identity()) {
            (Some(daemon_url), Some(join)) => Ok(BlacksmithRoute { mode: BoxConnectionMode::Tailscale, daemon_url, join: Some(join) }),
            _ => Err(not_configured(MACOS_ROUTE_MESSAGE)),
        }
    }

    /// [`BoxConnectivity::tailscale_keys`].
    pub fn tailscale_keys(&self) -> Option<Rc<dyn TailscaleKeys>> {
        let secrets = self.deps.store.tailscale()?;
        Some(self.tailscale_client(secrets, self.tailscale_daemon_url().as_deref()))
    }

    // Blacksmith

    /// Start the Blacksmith device-cache workflow: builds and saves the device caches of `request.os` that are
    /// missing. Resolves the run id for [`Self::device_cache_warm_status`].
    pub async fn dispatch_device_cache_warm(&self, request: &DeviceCacheWarmRequest) -> Result<DeviceCacheWarmRun> {
        let (driver, credentials) = self.blacksmith_calls().await?;
        driver.dispatch_device_cache_warm(&credentials, request, AbortSignal::timeout(DEVICE_CACHE_CALL_TIMEOUT_MS)).await.map_err(|error| {
            let message = format!("Could not start the device cache run: {}", error_line(&error));
            BoxError::new(502, BoxErrorCode::BoxProviderError, message).into()
        })
    }

    /// A device-cache run's state (`queued` → `running` → `completed`, `conclusion: "success"` when the caches exist).
    pub async fn device_cache_warm_status(&self, run_id: &str) -> Result<DeviceCacheWarmStatus> {
        if !re!(r"^\d{1,20}$").test(run_id) {
            return Err(invalid("`runId` must be a workflow run id."));
        }
        let (driver, credentials) = self.blacksmith_calls().await?;
        driver.device_cache_warm_status(&credentials, run_id, AbortSignal::timeout(PROVIDER_CALL_TIMEOUT_MS)).await.map_err(|error| {
            let message = format!("Could not read the device cache run: {}", error_line(&error));
            BoxError::new(502, BoxErrorCode::BoxProviderError, message).into()
        })
    }

    async fn blacksmith_calls(&self) -> Result<(Rc<dyn BlacksmithSetupDriver>, ProviderCredentials)> {
        let credentials = self.credentials(BoxProviderId::Blacksmith).await?;
        match (&self.deps.blacksmith, credentials) {
            (Some(driver), Some(credentials)) => Ok((driver.clone(), credentials)),
            _ => Err(BoxError::new(409, BoxErrorCode::BoxProviderNotConfigured, "Finish the Blacksmith setup steps first.").into()),
        }
    }

    /// The setup is finished: macOS boxes can be created.
    pub fn blacksmith_ready(&self) -> bool {
        let setup = self.deps.store.blacksmith();
        self.deps.blacksmith.is_some() && [setup.git_account_id, setup.org, setup.repo, setup.workflow_file].into_iter().all(|value| filled(value).is_some())
    }

    /// The steps as stored, less any this build cannot read.
    fn stored_steps(&self) -> IndexMap<BlacksmithSetupStepId, StoredStep> {
        let setup = self.deps.store.blacksmith();
        let Some(raw) = setup.extra.get("steps") else { return IndexMap::new() };
        let read = |&(id, _): &(BlacksmithSetupStepId, &str)| {
            let stored = raw.get(id.as_str())?;
            let text = |key: &str| stored.get(key).and_then(Value::as_str);
            Some((id, step(BlacksmithSetupStepState::from_value(stored.get("state")?)?, text("message"), text("actionUrl"))))
        };
        BLACKSMITH_STEPS.iter().filter_map(read).collect()
    }

    /// Every setup step, in order.
    pub fn blacksmith_steps(&self) -> Vec<BlacksmithSetupStep> {
        let mut stored = self.stored_steps();
        let tested_at = filled(self.deps.store.blacksmith().tested_at);
        let shown = |&(id, label): &(BlacksmithSetupStepId, &str)| {
            let StoredStep { state, message, action_url } = match (stored.shift_remove(&id), &tested_at) {
                (Some(stored), _) => stored,
                (None, Some(at)) if id == BlacksmithSetupStepId::Test => step(BlacksmithSetupStepState::Ok, Some(&format!("Last test run {at}.")), None),
                _ => step(BlacksmithSetupStepState::Todo, None, None),
            };
            BlacksmithSetupStep { id, label: label.to_owned(), state, message, action_url }
        };
        BLACKSMITH_STEPS.iter().map(shown).collect()
    }

    /// The whole setup.
    pub fn blacksmith_response(&self) -> BlacksmithSetupResponse {
        let setup = self.deps.store.blacksmith();
        BlacksmithSetupResponse { git_account_id: setup.git_account_id, org: setup.org, repo: setup.repo, steps: self.blacksmith_steps() }
    }

    /// Store one step's state and announce it.
    pub async fn set_blacksmith_step(&self, id: BlacksmithSetupStepId, step: StoredStep) -> Result<()> {
        self.deps
            .store
            .update_blacksmith(move |settings| {
                let mut steps = settings.extra.get("steps").and_then(Value::as_object).cloned().unwrap_or_default();
                steps.insert(id.as_str().into(), rt::json::to_value(&step));
                settings.extra.insert("steps".into(), steps.into());
                Ok(SectionChange::Keep)
            })
            .await?;
        (self.deps.providers_changed)();
        Ok(())
    }

    /// At start no step is running: one stored so was cut off by the daemon's end. Failed, it can be run again.
    pub async fn fail_interrupted_blacksmith_steps(&self) -> Result<()> {
        for stored in self.blacksmith_steps() {
            if stored.state == BlacksmithSetupStepState::Running {
                let message = "The daemon stopped before this step finished. Run it again.";
                self.set_blacksmith_step(stored.id, step(BlacksmithSetupStepState::Failed, Some(message), None)).await?;
            }
        }
        Ok(())
    }

    /// Save the account and org (`body`: a `SetBlacksmithSetupRequest`), then run the automatic steps in order, stopping at the first that
    /// needs the owner.
    pub async fn set_blacksmith(&self, body: &Value) -> Result<BlacksmithSetupResponse> {
        let account = match body.get("gitAccountId") {
            None => None,
            Some(Value::String(account)) if !account.is_empty() && str16::len(account) <= 200 => Some(account.clone()),
            Some(_) => return Err(invalid("`gitAccountId` must be a Git hosting account id.")),
        };
        let org = match body.get("org") {
            None => None,
            Some(Value::String(org)) if re!(r"^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$").test(org) => Some(org.clone()),
            Some(_) => return Err(invalid("`org` must be a GitHub organization name.")),
        };
        let current = self.deps.store.blacksmith();
        let account = account.filter(|account| Some(account) != current.git_account_id.as_ref());
        let org = org.filter(|org| Some(org) != current.org.as_ref());
        let changed = account.is_some() || org.is_some();
        if changed && !self.live_boxes(BoxProviderId::Blacksmith).is_empty() {
            let message = "A macOS box is still running on the current setup; destroy it first.";
            return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, message).into());
        }
        self.deps
            .store
            .update_blacksmith(move |settings| {
                if account.is_some() {
                    settings.git_account_id = account;
                }
                if org.is_some() {
                    settings.org = org;
                }
                if changed {
                    settings.repo = None;
                    settings.workflow_file = None;
                    settings.tested_at = None;
                    rt::json::delete(&mut settings.extra, "steps");
                }
                Ok(SectionChange::Keep)
            })
            .await?;
        self.run_blacksmith_checks().await?;
        (self.deps.providers_changed)();
        Ok(self.blacksmith_response())
    }

    /// The connection changed (or a Check passed): run the automatic steps again in the background, so a step that failed for want of a
    /// route does not keep its old error. Nothing to do before an account is picked.
    pub fn rerun_blacksmith_checks(&self) {
        if self.deps.blacksmith.is_none() || filled(self.deps.store.blacksmith().git_account_id).is_none() {
            return;
        }
        let Some(this) = self.this.upgrade() else { return };
        // Shown at once (the client re-reads the setup while a step runs); the checks queue behind any run.
        let marking = this.clone();
        let marked = rt::spawn(async move {
            let running = step(BlacksmithSetupStepState::Running, Some("Checking again with the new connection…"), None);
            let _ = marking.set_blacksmith_step(BlacksmithSetupStepId::Repo, running).await;
        });
        let previous = self.blacksmith_runs.borrow().clone();
        let run = rt::spawn(async move {
            previous.await;
            marked.await;
            if let Err(error) = this.check_blacksmith_steps().await {
                this.deps.logger.warn(&format!("Blacksmith setup re-check failed {}", error_line(&error)));
            }
            (this.deps.providers_changed)();
        });
        self.blacksmith_runs.replace(run);
    }

    /// Every background Blacksmith re-check has finished.
    pub async fn blacksmith_checks_settled(&self) {
        loop {
            let current = self.blacksmith_runs.borrow().clone();
            current.clone().await;
            if current.ptr_eq(&self.blacksmith_runs.borrow()) {
                return;
            }
        }
    }

    /// One run of the automatic steps at a time.
    fn run_blacksmith_checks(&self) -> Promise<Result<()>> {
        let Some(this) = self.this.upgrade() else { return Promise::resolved(Err(Error::new("the box settings are gone"))) };
        let previous = self.blacksmith_runs.borrow().clone();
        let run = rt::spawn(async move {
            previous.await;
            this.check_blacksmith_steps().await
        });
        let ended = run.clone();
        let settled = rt::spawn(async move {
            let _ = ended.await;
        });
        self.blacksmith_runs.replace(settled);
        run
    }

    async fn check_blacksmith_steps(&self) -> Result<()> {
        let setup = self.deps.store.blacksmith();
        let mut findings = BlacksmithFindings::default();
        if let Err(error) = self.find_blacksmith_steps(&setup, &mut findings).await {
            findings.stop(BlacksmithSetupStepId::Account, BlacksmithSetupStepState::Failed, &error_line(&error), None);
        }
        self.deps
            .store
            .update_blacksmith(move |settings| {
                // Another account or org picked meanwhile (or the setup removed): its own check is queued, and nothing found here holds for it.
                if settings.git_account_id != setup.git_account_id || settings.org != setup.org {
                    return Ok(SectionChange::Keep);
                }
                if let Some(BlacksmithControlRepo { repo, workflow_file }) = findings.control_repo {
                    settings.repo = Some(repo);
                    settings.workflow_file = Some(workflow_file);
                }
                // The test step keeps its last result; every other step is what this run found (or todo).
                let test = settings.extra.get("steps").and_then(|steps| steps.get("test")).filter(|test| rt::json::truthy(test)).cloned();
                let mut steps: serde_json::Map<String, Value> = test.map(|test| ("test".to_owned(), test)).into_iter().collect();
                steps.extend(findings.steps.iter().map(|(id, step)| (id.as_str().to_owned(), rt::json::to_value(step))));
                settings.extra.insert("steps".into(), steps.into());
                Ok(SectionChange::Keep)
            })
            .await
    }

    /// The automatic steps in order, up to the first that does not pass.
    async fn find_blacksmith_steps(&self, setup: &BlacksmithSettingsRecord, findings: &mut BlacksmithFindings) -> Result<()> {
        use BlacksmithSetupStepId::{Account, App, Org, Repo};
        use BlacksmithSetupStepState::{ActionNeeded, Failed};
        let signal = AbortSignal::timeout(5 * 60_000);
        let Some(account_id) = filled(setup.git_account_id.clone()) else {
            findings.stop(Account, ActionNeeded, "Pick one of the GitHub accounts connected in Settings → Git hosting.", None);
            return Ok(());
        };
        let Some(driver) = &self.deps.blacksmith else {
            findings.stop(Account, Failed, "The Blacksmith setup is not available in this build.", None);
            return Ok(());
        };
        let Some(account) = self.deps.accounts.list().await?.into_iter().find(|candidate| candidate.id == account_id) else {
            findings.stop(Account, Failed, "That Git hosting account is no longer connected.", None);
            return Ok(());
        };
        if account.provider != GitProviderId::Github {
            findings.stop(Account, ActionNeeded, "Blacksmith runs through GitHub: pick a GitHub account.", None);
            return Ok(());
        }
        let Some(token) = filled(self.deps.accounts.token(&account.id).await?) else {
            findings.stop(Account, ActionNeeded, "This account has no API token; add one with the repo and workflow scopes.", Some(TOKENS_URL));
            return Ok(());
        };
        if !findings.check(Account, driver.check_account(&token, signal.clone()).await) {
            return Ok(());
        }
        let Some(org) = filled(setup.org.clone()) else {
            findings.stop(Org, ActionNeeded, "Pick an organization (Blacksmith works only with organizations).", Some(NEW_ORG_URL));
            return Ok(());
        };
        if !findings.check(Org, driver.check_org(&token, &org, signal.clone()).await) {
            return Ok(());
        }
        if !findings.check(App, driver.check_app(&token, &org, signal.clone()).await) {
            return Ok(());
        }
        let route = match self.blacksmith_route() {
            Ok(route) => route,
            Err(error) => {
                findings.stop(Repo, ActionNeeded, &error_line(&error), None);
                return Ok(());
            }
        };
        let options = EnsureControlRepoOptions { daemon_url: route.daemon_url, tailscale: route.join, signal };
        let ensured = driver.ensure_control_repo(&token, &org, options).await.map(|found| {
            let repo = found.repo.clone();
            findings.control_repo = Some(found);
            Ok(Some(repo))
        });
        findings.check(Repo, ensured);
        Ok(())
    }

    fn call_options(&self) -> ProviderCallOptions {
        ProviderCallOptions { signal: AbortSignal::timeout(PROVIDER_CALL_TIMEOUT_MS) }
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
