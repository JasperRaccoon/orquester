//! Port of apps/daemon/src/boxes/service/byo.ts
//!
//! Bring-your-own machines (Devices phase 3 §2.1): pairing, settings, removal, and lending a machine to a project or a chat. The provider side is
//! `providers::byo`; the pairing script is `bootstrap::byo_pairing_script`; connection state and release live in the lifecycle
//! (`BoxLifecycle::connection_changed`, `BoxLifecycle::release`).
//!
//! - **Pairing.** "Add your machine" writes a `pairing` record (`purpose: "machine"`) and a one-time code valid [`PAIRING_TTL_MS`]; only the code's
//!   SHA-256 is kept. The owner runs `curl -fsSL <daemon URL>/api/boxes/pair/<code> | sh` (Windows: `irm <url> | iex` in an elevated PowerShell,
//!   `byo_windows_pairing_command`): the first fetch spends the code, mints the machine's single-use bootstrap token (the hub's usual path: exchanged
//!   for the box credential on the first connect) and answers the script with it. A wrong, spent or expired code answers 404 like any other, and failures
//!   are throttled per client ([`PairingThrottle`]). The code never reaches a log line.
//! - **Lending.** A project or a chat takes an idle, connected machine: its record takes their purpose (`project` with setup from `connect` on;
//!   `temporary` with the chat's time limit), and "destroying" it gives it back. A chat reaches the owner's machine only after the owner approved a "Use
//!   your machine" card (`mcp::tools::boxes`).
//! - **Removal.** A connected machine is told to uninstall its service and exit (`agent.shutdown` with `uninstall`); then its credential is revoked and
//!   the record deleted. A machine in use must be released first.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BYO_PAIRING_TTL_MINUTES, BoxAgentShutdownParams, BoxConnectionMode, BoxErrorCode, BoxProviderId, BoxPurpose, BoxSetupStepId, BoxSummary,
    ByoMachineKind, ByoPairingResponse, RemoveByoMachineResponse, box_methods,
};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxHub, BoxRequestOptions};
use orq_boxes_providers_2::boxes::providers::byo::{BYO_REGION, byo_machine_idle};
use orq_boxes_service_1::boxes::hub::auth::{hash_secret, secret_matches};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxClock, BoxLifecycle, StoredBoxProject, new_box_id};
use orq_boxes_service_1::boxes::service::settings::BoxSettings;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::{
    ByoPairingScriptInput, byo_pairing_script, byo_unpair_cleanup_script, byo_windows_pairing_command, normalize_daemon_url,
};
use orq_config_3::config_pkg::{StoredBox, StoredBoxSetupStep};
use orq_root_4::boxes::service::box_exec::{BoxCommandSpec, BoxSetupLog, RunBoxCommandOptions, run_box_command};
use orq_root_4::boxes::service::errors::{BoxError, BoxServiceErrorCode, error_line};
use orq_root_4::boxes::service::registry::PROJECT_DELETED_FIELD;
use orq_root_4::boxes::service::store::BoxStore;
use orq_root_4::boxes::service::summary::{SETUP_STEP_LABELS, initial_stored_setup};
use rt::abort::AbortSignal;
use rt::console::Logger;
use rt::{Error, LocalBoxFuture, Regex, Result, re, str16};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

const PAIRING_TTL_MS: i64 = BYO_PAIRING_TTL_MINUTES * 60_000;
/// The bootstrap token the spent code mints: the script has this long to download and connect.
const PAIRING_BOOTSTRAP_TTL_MS: i64 = 30 * 60_000;
/// 18 random bytes, base64url.
fn pairing_code_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9_-]{24}$")
}
const MAX_NAME_CHARS: usize = 60;
/// How long a removed machine gets to acknowledge the uninstall before its link is cut.
const UNINSTALL_ACK_MS: i64 = 15_000;
/// How long a removed Linux machine gets to remove what pairing added (`byo_unpair_cleanup_script`).
const UNPAIR_CLEANUP_MS: i64 = 20_000;

const PAIRING_WAITING_REASON: &str = "Waiting for the pairing command to run on the machine.";

/// "Pair over SSH" (`machines/pairing`): what the daemon runs on the machine itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByoSshPairingRequest {
    pub kind: ByoMachineKind,
    pub name: String,
    /// The URL the machine dials: the daemon's tailnet HTTPS address for a tailnet peer, else the configured route's.
    pub daemon_url: String,
    pub connect_route: BoxConnectionMode,
}

/// The `pairing` record and the unattended pairing script, which carries the machine's bootstrap token (deliver it over stdin only). `Debug` leaves the
/// script out.
#[derive(Clone, PartialEq, Eq)]
pub struct ByoSshPairing {
    pub box_id: String,
    pub script: String,
}
impl std::fmt::Debug for ByoSshPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ByoSshPairing").field("box_id", &self.box_id).finish_non_exhaustive()
    }
}

/// The pair route's answer: the script, or a refusal that says nothing about which codes exist.
#[derive(Clone, PartialEq, Eq)]
pub enum PairingScriptOutcome {
    /// `ok: true`. The script carries the machine's bootstrap token.
    Script { script: String, content_type: String },
    /// `ok: false`.
    Refused(PairingRefusal),
}
/// Why the pair route answers no script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRefusal {
    /// 404, 429 or 503.
    pub status: u16,
    pub code: String,
    pub message: String,
    pub retry_after_seconds: Option<i64>,
}

/// The throttle's key for a client address: an IPv4 address as is (an IPv4-mapped IPv6 one too), an IPv6 address by its /64 (one host usually holds a
/// whole /64, so per-address keys would let it rotate freely); anything else verbatim.
fn pairing_throttle_key(client: &str) -> String {
    let address = client.split('%').next().unwrap_or_default().to_lowercase();
    if let Some(mapped) = re!(r"^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$").exec(&address) {
        return mapped.str(1).to_owned();
    }
    if !rt::net::is_ipv6(&address) {
        return client.to_owned();
    }
    let mut text = address.clone();
    if let Some(dotted) = re!(r"^(.*:)(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$").exec(&address) {
        let byte = |i: usize| dotted.str(i).parse::<u32>().unwrap_or_default();
        text = format!("{}{:x}:{:x}", dotted.str(1), (byte(2) << 8) | byte(3), (byte(4) << 8) | byte(5));
    }
    let split = |part: &str| -> Vec<String> { if part.is_empty() { Vec::new() } else { part.split(':').map(str::to_owned).collect() } };
    let groups = match text.split_once("::") {
        None => split(&text),
        Some((head, tail)) => {
            let (mut left, right) = (split(head), split(tail));
            left.resize(8_usize.saturating_sub(right.len()).max(left.len()), "0".to_owned());
            left.extend(right);
            left
        }
    };
    let prefix: Vec<String> = groups.iter().take(4).map(|group| format!("{:x}", u32::from_str_radix(group, 16).unwrap_or_default())).collect();
    format!("{}::/64", prefix.join(":"))
}

#[derive(Clone, Copy, Debug)]
struct ThrottleWindow {
    count: i64,
    since: i64,
}

/// Failed pairing fetches per client (an IPv4 address as is, an IPv6 address by its /64): [`Self::MAX_FAILURES`] within [`Self::WINDOW_MS`], then refused
/// until the window ends. Codes carry 144 random bits, so this only keeps a guesser from making noise. At most [`Self::MAX_CLIENTS`] clients are
/// remembered: the map is ordered by window start, so expired windows leave from its front and, when full, the oldest window goes (every check O(1)
/// amortized).
pub struct PairingThrottle {
    now: Rc<dyn Fn() -> i64>,
    /// Ordered by `since`; the front leaves first.
    failures: RefCell<IndexMap<String, ThrottleWindow>>,
}
impl PairingThrottle {
    pub const MAX_FAILURES: i64 = 10;
    pub const WINDOW_MS: i64 = 15 * 60_000;
    pub const MAX_CLIENTS: usize = 4096;
    /// `now`: epoch ms.
    pub fn new(now: Rc<dyn Fn() -> i64>) -> Self {
        Self { now, failures: RefCell::default() }
    }
    /// How long `client` must wait; 0 when it may try.
    pub fn retry_after_ms(&self, client: &str) -> i64 {
        self.prune();
        let entry = self.failures.borrow().get(&pairing_throttle_key(client)).copied();
        match entry {
            Some(entry) if entry.count >= Self::MAX_FAILURES => entry.since + Self::WINDOW_MS - (self.now)(),
            _ => 0,
        }
    }
    /// `client` sent a code that is not valid.
    pub fn record_failure(&self, client: &str) {
        self.prune();
        let key = pairing_throttle_key(client);
        let since = (self.now)();
        let mut failures = self.failures.borrow_mut();
        if let Some(entry) = failures.get_mut(&key) {
            entry.count += 1;
            return;
        }
        // A new window goes last (the map stays ordered by `since`); full: the oldest window goes.
        if failures.len() >= Self::MAX_CLIENTS {
            failures.shift_remove_index(0);
        }
        failures.insert(key, ThrottleWindow { count: 1, since });
    }
    /// Drop the windows that ended (all at the front).
    fn prune(&self) {
        let now = (self.now)();
        let mut failures = self.failures.borrow_mut();
        let ended = failures.values().take_while(|entry| entry.since + Self::WINDOW_MS <= now).count();
        if ended > 0 {
            failures.drain(..ended);
        }
    }
}

fn invalid(message: impl Into<String>) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

/// A checked `name`; `None` is absent.
fn machine_name(value: Option<&Value>) -> Result<String> {
    let Some(value) = value.and_then(Value::as_str) else { return Err(invalid("Give the machine a name.")) };
    let name = re!(r"\s+", "g").replace(str16::trim(value), " ");
    if name.is_empty() || str16::len(&name) > MAX_NAME_CHARS {
        return Err(invalid(format!("The name must be 1–{MAX_NAME_CHARS} characters.")));
    }
    if name.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
        return Err(invalid("The name must be one line of text."));
    }
    Ok(name)
}

/// Who uses a lent machine, for a refusal.
fn in_use_by(record: &StoredBox) -> String {
    match &record.project {
        Some(Some(project)) if record.purpose == BoxPurpose::Project.as_str() => format!("the project {}/{}", project.workspace, project.name),
        _ => "an agent chat".to_owned(),
    }
}

fn assert_free(hub: &dyn BoxHub, record: &StoredBox) -> Result<()> {
    let name = record.machine_name.as_deref().unwrap_or("This machine");
    if record.provider != BoxProviderId::Byo.as_str() {
        return Err(invalid("That is not one of your machines."));
    }
    if record.purpose != BoxPurpose::Machine.as_str() {
        return Err(BoxError::new(409, BoxErrorCode::BoxInUse, format!("{name} is used by {}.", in_use_by(record))).into());
    }
    if record.device_host == Some(true) {
        let message = format!("{name} is used for device simulators; turn that off in its settings to lend it to a chat or project.");
        return Err(BoxError::new(409, BoxErrorCode::BoxInUse, message).into());
    }
    if !byo_machine_idle(record, hub.get(&record.id).is_some_and(|connection| connection.connected())) {
        return Err(BoxError::new(409, BoxErrorCode::BoxNotReady, format!("{name} is not connected right now.")).into());
    }
    Ok(())
}

/// What [`ByoMachines`] uses.
#[derive(Clone)]
pub struct ByoMachinesDeps {
    pub store: Rc<BoxStore>,
    pub hub: Rc<dyn BoxHub>,
    /// Only `route` is used.
    pub settings: Rc<BoxSettings>,
    /// Only `provision_leased` is used.
    pub lifecycle: Rc<BoxLifecycle>,
    pub setup_log: Rc<BoxSetupLog>,
    pub clock: Rc<dyn BoxClock>,
    pub logger: Rc<dyn Logger>,
    pub enabled: Rc<dyn Fn() -> bool>,
    pub summarize: Rc<dyn Fn(&StoredBox) -> Option<BoxSummary>>,
}

/// A chat's lease of a machine ([`ByoMachines::lease_temporary`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemporaryLease {
    pub thread_id: Option<String>,
    pub purpose_note: String,
    pub lifetime_minutes: Option<i64>,
}

/// [`ByoMachines::set_before_remove`]'s hook, called with the box id.
pub type BeforeRemoveMachine = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>;

/// What "Pair over SSH" (`machines/pairing`) needs of [`ByoMachines`] (TS `Pick<ByoMachines, "addForSsh" | "remove">`).
#[async_trait(?Send)]
pub trait ByoSshMachines {
    /// See [`ByoMachines::add_for_ssh`].
    async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing>;
    /// See [`ByoMachines::remove`].
    async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse>;
}

/// The owner's own machines. Request bodies come as the JSON sent (`Value::Null`: none).
pub struct ByoMachines {
    deps: ByoMachinesDeps,
    throttle: PairingThrottle,
    before_remove: RefCell<Option<BeforeRemoveMachine>>,
}
impl ByoMachines {
    pub fn new(deps: ByoMachinesDeps) -> Rc<Self> {
        let clock = deps.clock.clone();
        Rc::new(Self { deps, throttle: PairingThrottle::new(Rc::new(move || clock.now())), before_remove: RefCell::default() })
    }
    /// Run before a connected machine is told to uninstall (agent SSH: the keys Orquester added to it go while it can still be reached). A failure is
    /// logged; the removal goes on.
    pub fn set_before_remove(&self, hook: BeforeRemoveMachine) {
        self.before_remove.replace(Some(hook));
    }
    /// "Add your machine" (`AddByoMachineRequest`): the `pairing` record and its one-time command.
    pub async fn add(&self, body: &Value) -> Result<ByoPairingResponse> {
        let Some(kind) = body.get("kind").and_then(ByoMachineKind::from_value) else {
            return Err(invalid("`kind` must be \"linux\", \"macos\" or \"windows\"."));
        };
        let name = machine_name(body.get("name"))?;
        // No route to this daemon: the machine could never connect.
        let route = self.deps.settings.route(Some(BoxProviderId::Byo))?;
        let id = self.insert_pairing_record(kind, &name, route.mode, PAIRING_WAITING_REASON).await?;
        self.deps.setup_log.append(&id, &format!("Machine \"{name}\" ({kind}) added; waiting for its pairing command.")).detach();
        self.issue_pairing(&id, &route.daemon_url).await
    }
    /// "Pair over SSH" (tailnet machines spec §4.2): the `pairing` record and its unattended script with a fresh bootstrap token, as if its one-time code
    /// had just been spent; no code exists. The caller runs the script on the machine over SSH (stdin only) and calls [`Self::remove`] when that failed.
    pub async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing> {
        if !(self.deps.enabled)() {
            return Err(BoxError::new(409, BoxErrorCode::BoxesDisabled, "Ephemeral AI VMs is turned off in Settings → Plugins.").into());
        }
        let name = machine_name(Some(&request.name.into()))?;
        let daemon_url = normalize_daemon_url(&request.daemon_url)?;
        let kind = request.kind;
        let id = self.insert_pairing_record(kind, &name, request.connect_route, "Pairing over SSH: installing orq-agent…").await?;
        self.deps.setup_log.append(&id, &format!("Machine \"{name}\" ({kind}) added; pairing over SSH.")).detach();
        let script = async {
            let bootstrap_token = self.deps.hub.issue_bootstrap_token(&id, PAIRING_BOOTSTRAP_TTL_MS).await?;
            byo_pairing_script(&ByoPairingScriptInput { box_id: id.clone(), daemon_url, bootstrap_token, kind, name, unattended: true })
        };
        match script.await {
            Ok(script) => Ok(ByoSshPairing { box_id: id, script }),
            Err(error) => {
                _ = self.remove(&id).await;
                Err(error)
            }
        }
    }
    async fn insert_pairing_record(&self, kind: ByoMachineKind, name: &str, connect_route: BoxConnectionMode, state_reason: &str) -> Result<String> {
        let installation_id = self.deps.store.ensure_installation_id().await?;
        let mut id = new_box_id();
        while self.deps.store.get(&id).is_some() {
            id = new_box_id();
        }
        let record = StoredBox {
            id: id.clone(),
            purpose: BoxPurpose::Machine.as_str().into(),
            kind: kind.as_str().into(),
            provider: BoxProviderId::Byo.as_str().into(),
            region: BYO_REGION.id.clone(),
            region_label: Some(BYO_REGION.label.clone()),
            size: "machine".into(),
            size_label: Some(name.into()),
            image: Some(None),
            name: format!("orq-{installation_id}-{id}"),
            machine_name: Some(name.into()),
            os: Some(None),
            arch: Some(None),
            libc: Some(None),
            hourly_usd: Some(Some(0.0)),
            created_at: self.iso(),
            ready_at: Some(None),
            deadline_at: Some(None),
            destroyed_at: Some(None),
            last_seen_at: Some(None),
            state: "pairing".into(),
            state_reason: Some(Some(state_reason.into())),
            destroyed_reason: Some(None),
            project: Some(None),
            thread_id: Some(None),
            purpose_note: Some(None),
            connect_route: Some(connect_route.as_str().into()),
            setup: Some(Vec::new()),
            device_host: Some(false),
            ..Default::default()
        };
        self.deps.store.insert(record).await?;
        Ok(id)
    }
    /// A new command for a machine still `pairing`; the previous code stops working.
    pub async fn new_pairing(&self, box_id: &str) -> Result<ByoPairingResponse> {
        if self.require(box_id)?.state != "pairing" {
            return Err(BoxError::new(409, BoxErrorCode::BoxInvalidRequest, "This machine is paired already.").into());
        }
        let route = self.deps.settings.route(Some(BoxProviderId::Byo))?;
        self.issue_pairing(box_id, &route.daemon_url).await
    }
    /// Rename, or switch "Use for device simulators" (`UpdateByoMachineRequest`).
    pub async fn update(&self, box_id: &str, body: &Value) -> Result<BoxSummary> {
        self.require(box_id)?;
        let name = body.get("name").map(|name| machine_name(Some(name))).transpose()?;
        let device_host = match body.get("deviceHost") {
            None => None,
            Some(Value::Bool(device_host)) => Some(*device_host),
            Some(_) => return Err(invalid("`deviceHost` must be true or false.")),
        };
        let change = move |record: &mut StoredBox| {
            if let Some(name) = name {
                record.machine_name = Some(name.clone());
                record.size_label = Some(name);
            }
            if device_host.is_some() {
                record.device_host = device_host;
            }
            Ok(())
        };
        let updated = self.deps.store.update(box_id, change).await?;
        let updated = updated.map_or_else(|| self.require(box_id), Ok)?;
        self.summary(&updated)
    }
    /// "Remove machine": a connected machine uninstalls its service and exits first; then its credential is revoked and its record deleted. `uninstalled`
    /// is false when it was not connected (its owner removes the service by hand: `orq-agent uninstall-service`). A Windows machine's uninstall also
    /// removes its desktop-session helper's task and, once orq-agent exited, its data dir (`apps/box-agent` `Agent.uninstall`). A connected Linux machine
    /// first removes what pairing added (its OOM drop-ins, `byo_unpair_cleanup_script`); `leftovers` lists the files it could not remove (no passwordless
    /// sudo), absent when none.
    pub async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        let ByoMachinesDeps { store, hub, logger, .. } = &self.deps;
        let record = self.require(box_id)?;
        let project = record.purpose == BoxPurpose::Project.as_str();
        if project || record.purpose == BoxPurpose::Temporary.as_str() {
            let release = if project { "delete the project" } else { "release it" };
            let message = format!("This machine is used by {}: {release} first.", in_use_by(&record));
            return Err(BoxError::new(409, BoxErrorCode::BoxInUse, message).into());
        }
        let mut uninstalled = false;
        let mut leftovers = Vec::new();
        let connection = hub.get(box_id);
        // The one object, asked anew each time: it may drop in between.
        let connected = || connection.as_deref().filter(|connection| connection.connected());
        let before_remove = self.before_remove.borrow().clone();
        if let (Some(_), Some(before_remove)) = (connected(), before_remove)
            && let Err(error) = before_remove(box_id.to_owned()).await
        {
            logger.warn(&format!("Machine {box_id}: cleaning up before its removal failed {}", error_line(&error)));
        }
        if let Some(connection) = connected()
            && record.kind == ByoMachineKind::Linux.as_str()
        {
            let spec = BoxCommandSpec { command: "sh".into(), args: vec!["-c".into(), byo_unpair_cleanup_script()], ..Default::default() };
            match run_box_command(connection, spec, RunBoxCommandOptions { signal: AbortSignal::timeout(UNPAIR_CLEANUP_MS), on_line: None }).await {
                Ok(result) => {
                    let named = result.stdout.split('\n').filter_map(|line| line.strip_prefix("orq-leftover: ")).map(str16::trim);
                    leftovers = named.filter(|path| path.starts_with('/')).map(str::to_owned).collect();
                    if result.code != Some(0) && leftovers.is_empty() {
                        let exit = result.code.map(|code| code.to_string()).or(result.signal).unwrap_or_else(|| "null".into());
                        logger.warn(&format!("Machine {box_id}: removing what pairing added failed (exit {exit})"));
                    }
                }
                Err(error) => logger.warn(&format!("Machine {box_id}: removing what pairing added failed {}", error_line(&error))),
            }
        }
        if let Some(connection) = connected() {
            let params = BoxAgentShutdownParams { reason: "removed".into(), uninstall: Some(true) };
            match connection.request(box_methods::AgentShutdown, params, BoxRequestOptions { signal: None, timeout_ms: Some(UNINSTALL_ACK_MS) }).await {
                Ok(()) => uninstalled = true,
                Err(error) => logger.warn(&format!("Machine {box_id}: the uninstall request failed {}", error_line(&error))),
            }
        }
        hub.revoke(box_id).await?;
        store.remove(&[box_id.to_owned()]).await?;
        Ok(RemoveByoMachineResponse { uninstalled, leftovers: Some(leftovers).filter(|leftovers| !leftovers.is_empty()) })
    }
    /// The pair route: spend the code and answer the machine's script with a fresh bootstrap token. `client` keys the throttle (the request's address).
    pub async fn pairing_script(&self, code: &str, client: &str) -> PairingScriptOutcome {
        let not_found = || {
            PairingScriptOutcome::Refused(PairingRefusal {
                status: 404,
                code: "PAIRING_NOT_FOUND".into(),
                message: "This pairing command is not valid any more: create a new one in Orquester (Settings → Plugins → Ephemeral AI VMs).".into(),
                retry_after_seconds: None,
            })
        };
        if !(self.deps.enabled)() {
            return not_found();
        }
        let wait = self.throttle.retry_after_ms(client);
        if wait > 0 {
            let seconds = (wait + 999) / 1000;
            return PairingScriptOutcome::Refused(PairingRefusal {
                status: 429,
                code: "PAIRING_THROTTLED".into(),
                message: format!("Too many failed pairing attempts; try again in {} min.", (seconds + 59) / 60),
                retry_after_seconds: Some(seconds),
            });
        }
        let fail = || {
            self.throttle.record_failure(client);
            not_found()
        };
        if !pairing_code_pattern().test(code) {
            return fail();
        }
        let waiting = |candidate: &Rc<StoredBox>| {
            candidate.provider == BoxProviderId::Byo.as_str() && candidate.state == "pairing" && secret_matches(code, candidate.pairing_code_hash.as_deref())
        };
        let Some(record) = self.deps.store.list().into_iter().find(waiting) else { return fail() };
        let expires = record.pairing_expires_at.as_deref().and_then(rt::date::parse_ms);
        let hash = record.pairing_code_hash.clone();
        let expired = expires.is_none_or(|expires| expires <= self.deps.clock.now());
        // Single use: the code is gone in the same write that checks it is still this one.
        let spend = move |next: &mut StoredBox| {
            if next.pairing_code_hash != hash {
                return Err(Error::new("spent concurrently"));
            }
            next.pairing_code_hash = None;
            next.pairing_expires_at = None;
            if !expired {
                next.state_reason = Some(Some("The pairing script was downloaded; waiting for orq-agent to connect…".into()));
            }
            Ok(())
        };
        if self.deps.store.update(&record.id, spend).await.is_err() || expired {
            return fail();
        }
        let kind = match record.kind.as_str() {
            "macos" => ByoMachineKind::Macos,
            "windows" => ByoMachineKind::Windows,
            _ => ByoMachineKind::Linux,
        };
        let script = async {
            let daemon_url = self.deps.settings.route(Some(BoxProviderId::Byo))?.daemon_url;
            let bootstrap_token = self.deps.hub.issue_bootstrap_token(&record.id, PAIRING_BOOTSTRAP_TTL_MS).await?;
            let name = record.machine_name.clone().unwrap_or_else(|| record.name.clone());
            byo_pairing_script(&ByoPairingScriptInput { box_id: record.id.clone(), daemon_url, bootstrap_token, kind, name, unattended: false })
        };
        match script.await {
            Ok(script) => {
                self.deps.setup_log.append(&record.id, "The pairing script was downloaded.").detach();
                // `irm` hands PowerShell a text/* answer as a string.
                let content_type = if kind == ByoMachineKind::Windows { "text/plain; charset=utf-8" } else { "text/x-shellscript" };
                PairingScriptOutcome::Script { script, content_type: content_type.into() }
            }
            Err(error) => {
                self.deps.logger.warn(&format!("Machine {}: could not build its pairing script {}", record.id, error_line(&error)));
                PairingScriptOutcome::Refused(PairingRefusal {
                    status: 503,
                    code: "PAIRING_UNAVAILABLE".into(),
                    message: "Orquester could not prepare the pairing script; create a new pairing command and try again.".into(),
                    retry_after_seconds: None,
                })
            }
        }
    }
    /// Lend an idle, connected machine to a chat until its time limit (an approved `create_box`).
    pub async fn lease_temporary(&self, box_id: &str, lease: TemporaryLease) -> Result<Rc<StoredBox>> {
        let name = self.require(box_id)?.machine_name.clone().unwrap_or_else(|| box_id.to_owned());
        let at = self.iso();
        let TemporaryLease { thread_id, purpose_note, lifetime_minutes } = lease;
        let deadline_at = lifetime_minutes.map(|minutes| rt::date::iso(self.deps.clock.now() + minutes * 60_000));
        let step = move |id: BoxSetupStepId, message: Option<String>| StoredBoxSetupStep {
            id: id.as_str().into(),
            label: SETUP_STEP_LABELS[id].into(),
            state: "done".into(),
            started_at: Some(Some(at.clone())),
            finished_at: Some(Some(at.clone())),
            message: Some(message),
            extra: Default::default(),
        };
        let line = format!("Lent to an agent chat: {purpose_note}");
        let hub = self.deps.hub.clone();
        let lend = move |record: &mut StoredBox| {
            assert_free(&*hub, record)?;
            record.purpose = BoxPurpose::Temporary.as_str().into();
            record.thread_id = Some(thread_id);
            record.purpose_note = Some(Some(purpose_note));
            record.deadline_at = Some(deadline_at);
            if let Some(minutes) = lifetime_minutes {
                record.extra.insert("lifetimeMinutes".into(), minutes.into());
            }
            record.state_reason = Some(None);
            record.setup = Some(vec![
                step(BoxSetupStepId::Create, Some(format!("Your machine \"{name}\"."))),
                step(BoxSetupStepId::Connect, None),
                step(BoxSetupStepId::Ready, None),
            ]);
            Ok(())
        };
        let leased = self.deps.store.update(box_id, lend).await?;
        self.deps.setup_log.append(box_id, &line).detach();
        leased.map_or_else(|| self.require(box_id), Ok)
    }
    /// Place a new project on an idle, connected machine and start its setup (from `connect` on).
    pub async fn lease_project(&self, box_id: &str, project: StoredBoxProject) -> Result<Rc<StoredBox>> {
        let name = self.require(box_id)?.machine_name.clone().unwrap_or_else(|| box_id.to_owned());
        let at = self.iso();
        let line = format!("Project {}/{} placed on this machine.", project.workspace, project.name);
        let hub = self.deps.hub.clone();
        let place = move |record: &mut StoredBox| {
            assert_free(&*hub, record)?;
            record.purpose = BoxPurpose::Project.as_str().into();
            record.project = Some(Some(project));
            record.state = "provisioning".into();
            record.state_reason = Some(Some("Setting up…".into()));
            record.extra.shift_remove(PROJECT_DELETED_FIELD);
            let mut setup = initial_stored_setup(BoxPurpose::Project);
            for step in setup.iter_mut().filter(|step| step.id == BoxSetupStepId::Create.as_str()) {
                step.state = "done".into();
                step.started_at = Some(Some(at.clone()));
                step.finished_at = Some(Some(at.clone()));
                step.message = Some(Some(format!("Your machine \"{name}\".")));
            }
            record.setup = Some(setup);
            Ok(())
        };
        let leased = self.deps.store.update(box_id, place).await?;
        self.deps.setup_log.append(box_id, &line).detach();
        self.deps.lifecycle.provision_leased(box_id);
        leased.map_or_else(|| self.require(box_id), Ok)
    }

    async fn issue_pairing(&self, box_id: &str, daemon_url: &str) -> Result<ByoPairingResponse> {
        let windows = self.require(box_id)?.kind == ByoMachineKind::Windows.as_str();
        let code = rt::base64::encode_url(rt::crypto::random_bytes(18));
        let expires_at = rt::date::iso(self.deps.clock.now() + PAIRING_TTL_MS);
        let (code_hash, expires) = (hash_secret(&code), expires_at.clone());
        let issue = move |record: &mut StoredBox| {
            record.pairing_code_hash = Some(code_hash);
            record.pairing_expires_at = Some(expires);
            record.state_reason = Some(Some(PAIRING_WAITING_REASON.into()));
            Ok(())
        };
        let updated = self.deps.store.update(box_id, issue).await?;
        let url = format!("{}/api/boxes/pair/{code}", normalize_daemon_url(daemon_url)?);
        let command = if windows { byo_windows_pairing_command(&url)? } else { format!("curl -fsSL {url} | sh") };
        let updated = updated.map_or_else(|| self.require(box_id), Ok)?;
        Ok(ByoPairingResponse { r#box: self.summary(&updated)?, command, expires_at })
    }

    fn require(&self, box_id: &str) -> Result<Rc<StoredBox>> {
        let record = self.deps.store.get(box_id).filter(|record| record.provider == BoxProviderId::Byo.as_str());
        record.ok_or_else(|| BoxError::new(404, BoxErrorCode::BoxNotFound, "No such machine.").into())
    }

    fn summary(&self, record: &StoredBox) -> Result<BoxSummary> {
        let summary = (self.deps.summarize)(record);
        summary.ok_or_else(|| BoxError::new(500, BoxServiceErrorCode::BoxesUnavailable, "The machine's record cannot be shown.").into())
    }

    fn iso(&self) -> String {
        rt::date::iso(self.deps.clock.now())
    }
}
#[async_trait(?Send)]
impl ByoSshMachines for ByoMachines {
    async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing> {
        ByoMachines::add_for_ssh(self, request).await
    }
    async fn remove(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        ByoMachines::remove(self, box_id).await
    }
}

#[cfg(test)]
#[path = "byo_test.rs"]
mod byo_test;
