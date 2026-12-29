//! Port of apps/daemon/src/boxes/lends/service.ts
//!
//! Lending managed agent accounts to a box: the lend records on
//! `StoredBox::account_lends`, resolving and validating what an agent asks for, the all-or-nothing
//! install, one [`LendKeeper`](super::keeper::LendKeeper) per active lend, and every way a lend ends.
//!
//! - **Nothing reaches a box but an access token.** The files on a box come from `box_login_file`, built
//!   from the broker's grant, which holds no refresh token and no id token. Records hold names and
//!   times only. No log line, response or error names a token.
//! - **Records first.** A lend is persisted before the box is touched; ended, it stays with `ended_at`
//!   until its files were removed, so a restart or an offline box loses no cleanup.
//! - **A real login is never touched.** A bring-your-own machine may be a real install at the same
//!   appdir, even this host. Our files carry `BOX_FILE_MARKER` (`is_own_box_login`); anything else at
//!   those paths is refused with `LEND_APPDIR_IN_USE` in the preview, the install and every rewrite,
//!   and is never removed.
//! - **What a cleanup keeps.** A login file stays only while another active lend of that account is on
//!   the box, or a live Claude chat in the project box reads it. In the second case the ended record
//!   stays too, so the file goes when that session does.
//! - **A lend always ends, on the host:** returned, its time limit, its chat closing, its box destroyed
//!   or released. An end does not revoke anything: a forced refresh is what this feature must not do.
//! - **One writer per box.** Everything written to or removed from one box runs in one queue, and what
//!   a cleanup keeps is decided inside it, so a cleanup and a new lend of the same account cannot
//!   cross. A keeper's write is skipped once its lend ended.
//! - **Tolerant.** Records are rewritten through the box store (unknown fields survive). A lend that
//!   does not parse, of an agent this build does not know, or with an id of the wrong shape is left
//!   alone, unread (`usable_lends`).
//! - **The plugin switch** stops new lends (`BOXES_DISABLED`). Existing ones can still be ended and
//!   still reach their time limit; with the plugin off their boxes are away, so nothing is asked.
use super::keeper::{LendKeeper, LendKeeperDeps, LendKeeperState, LendStoppedError, token_agent};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_boxes_1::agent_host::boxes::token_policy::BoxTokenTracker;
use orq_api_5::api_pkg::{
    AccountLend, AccountLendsResponse, BOX_LEND_AGENTS, BOX_LEND_DEFAULT_MINUTES, BOX_LEND_MAX_ACCOUNTS, BOX_LEND_MAX_MINUTES, BOX_LEND_MIN_MINUTES,
    BoxAgentEnsurePathsParams, BoxFsRmParams, BoxLendAgent, BoxLentAccountStatus, BoxOs, BoxPathMap, CallerPrincipal, LendAccountPlan,
    LendAccountsPreviewResponse, LendAccountsResponse, RegistryKind, SYSTEM_ACCOUNT_ID, SessionStatus, SessionSummary, TEMPORARY_BOX_PURPOSE_MAX_CHARS,
    ThreadSessionStatus, box_methods, box_path_map_for, host_to_box_path,
};
use orq_boxes_1::boxes::contracts::{
    AgentTokenBroker, AgentTokenGrant, BoxConnection, BoxConnectionExt, BoxHub, BoxRegistry, BoxRequestOptions, BoxWriteFileOptions, ProjectLocation,
};
use orq_boxes_github_1::boxes::broker::broker::{AgentTokenError, AgentTokenErrorCode, GONE_STATES};
use orq_boxes_github_1::boxes::broker::credentials::{
    BOX_FILE_MARKER, CredentialFiles, OwnBoxFile, box_login_file, credential_path, grant_from_credentials, is_own_box_login, read_own_box_file,
};
use orq_config_3::config_pkg::{AgentAccountAgent, AgentAccountRecord, StoredAccountLend, StoredBox, agent_accounts_file, create_default_agent_accounts};
use orq_root_4::agent_account_paths::ACCOUNT_ID_PATTERN;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_4::boxes::service::errors::error_line;
use orq_root_4::boxes::service::store::BoxRecordStore;
use orq_root_4::boxes::service::summary::{BoxLendRuntime, BoxLendRuntimeLookup, lent_accounts_of, usable_lends};
use rt::console::Logger;
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::path::{dirname, join};
use rt::promise::{all_settled, tick};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, ErrorClass, Promise, Result, crypto, json, num, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How long a time limit that could not be recorded waits before it tries again.
const END_RETRY_MS: i64 = 60_000;
/// `setTimeout`'s range; a later time limit (a record from elsewhere) looks again then.
const MAX_TIMER_MS: i64 = (1 << 31) - 1;
/// A chat's session statuses with no CLI running: the next start installs its own login.
const CHAT_NOT_RUNNING: &[ThreadSessionStatus] = &[ThreadSessionStatus::Idle, ThreadSessionStatus::Stopped, ThreadSessionStatus::Error];

/// A refusal the routes answer verbatim, written for the agent. Never names a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountLendError {
    /// 400, 403, 404, 409, 502 or 503.
    pub status: i64,
    pub code: String,
    pub message: String,
}
impl AccountLendError {
    pub fn new(status: i64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into() }
    }
}
impl ErrorClass for AccountLendError {
    fn name(&self) -> Cow<'static, str> {
        "AccountLendError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

rt::string_enum! {
    /// What `StoredAccountLend::end_reason` says of an ended lend.
    enum LendEndReason {
        Returned = "returned",
        TimeLimit = "time-limit",
        ChatClosed = "chat-closed",
        BoxReleased = "box-released",
        InstallFailed = "install-failed",
    }
}

/// Whether an active lend gives `record`'s box the account at `now` (epoch ms); what the broker's authorization reads.
pub fn has_active_lend(record: Option<&StoredBox>, account_id: &str, now: i64) -> bool {
    active_lends(record).iter().any(|lend| lend.account_id == account_id && date::parse_ms(&lend.expires_at).is_some_and(|at| at > now))
}

fn has_ended(lend: &StoredAccountLend) -> bool {
    lend.ended_at.as_ref().and_then(Option::as_deref).is_some_and(|at| !at.is_empty())
}

fn active_lends(record: Option<&StoredBox>) -> Vec<StoredAccountLend> {
    usable_lends(record).into_iter().filter(|lend| !has_ended(lend)).collect()
}

/// The chat a lend is for, when its record names one.
fn thread_of(lend: &StoredAccountLend) -> Option<&str> {
    lend.thread_id.as_ref()?.as_deref()
}

/// The agent of a [`usable_lends`] one.
fn agent_of(lend: &StoredAccountLend) -> BoxLendAgent {
    BoxLendAgent::parse(&lend.agent).unwrap_or(BoxLendAgent::Claude)
}

/// Whether the record holds any raw entry: what cannot be read counts too.
fn has_raw_lends(record: &StoredBox) -> bool {
    record.account_lends.as_ref().and_then(Value::as_array).is_some_and(|lends| !lends.is_empty())
}

/// A record's raw entries, taken out for rewriting: what cannot be read goes back as it came.
fn take_raw_lends(record: &mut StoredBox) -> Vec<Value> {
    match record.account_lends.take() {
        Some(Value::Array(lends)) => lends,
        _ => Vec::new(),
    }
}

/// The fields of each raw entry with one of these ids that has not ended.
fn raw_active<'r>(record: &'r mut StoredBox, ids: &'r IndexSet<String>) -> impl Iterator<Item = &'r mut Map<String, Value>> {
    let entries = record.account_lends.as_mut().and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut);
    entries.filter(|entry| entry.get("id").and_then(Value::as_str).is_some_and(|id| ids.contains(id)) && !json::truthy_opt(entry.get("endedAt")))
}

/// An account as lending reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LendAccountRow {
    pub id: String,
    pub agent: String,
    pub label: String,
    pub needs_reauth: bool,
}

/// The slice of [`AgentAccountsService`] lending reads.
pub trait LendAccounts {
    /// TS `list().accounts`.
    fn list(&self) -> Vec<LendAccountRow>;
    fn home_path(&self, agent: &str, id: &str) -> String;
}
impl LendAccounts for AgentAccountsService {
    fn list(&self) -> Vec<LendAccountRow> {
        let accounts = AgentAccountsService::list(self).accounts.into_iter();
        accounts.map(|account| LendAccountRow { id: account.id, agent: account.agent.to_string(), label: account.label, needs_reauth: account.needs_reauth }).collect()
    }
    fn home_path(&self, agent: &str, id: &str) -> String {
        AgentAccountsService::home_path(self, agent, id)
    }
}

/// What lending reads of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct LendSession {
    pub id: String,
    pub kind: RegistryKind,
    pub ref_id: String,
    pub account_id: Option<String>,
    pub project_path: String,
    pub status: SessionStatus,
    pub chat_session_status: Option<ThreadSessionStatus>,
}
impl From<SessionSummary> for LendSession {
    fn from(summary: SessionSummary) -> Self {
        Self {
            id: summary.id,
            kind: summary.kind,
            ref_id: summary.ref_id,
            account_id: summary.account_id,
            project_path: summary.project_path,
            status: summary.status,
            chat_session_status: summary.chat.chat_session_status,
        }
    }
}

/// The constructor argument of [`AccountLends`].
#[derive(Clone)]
pub struct AccountLendsDeps {
    /// The appdir base (the index's path, and the appdir an eval is told).
    pub base_dir: String,
    pub accounts: Rc<dyn LendAccounts>,
    pub records: Rc<dyn BoxRecordStore>,
    /// Only `get`, `list`, `locate`, `summary` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Only `get_lent_token` is used.
    pub broker: Rc<dyn AgentTokenBroker>,
    /// Only `read` and `watch` are used.
    pub files: Rc<dyn CredentialFiles>,
    /// Every session (PTY and chat): a live Claude chat in a project box keeps its account's login file there.
    pub sessions: Rc<dyn Fn() -> Vec<LendSession>>,
    /// Fires when a session is created, updated, exits or closes.
    pub on_sessions_changed: Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription>,
    /// False when the session index failed to load: an empty list then says nothing about any chat.
    pub sessions_loaded: Rc<dyn Fn() -> bool>,
    /// `(thread_id)`.
    pub chat_open: Rc<dyn Fn(&str) -> bool>,
    /// The plugin switch: new lends only while it is on.
    pub enabled: Rc<dyn Fn() -> bool>,
    /// A status changed with no record changing: clients get the box list again.
    pub publish_changed: Rc<dyn Fn()>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` is used.
    pub logger: Rc<dyn Logger>,
}

/// One active lend in this process.
struct LendRuntime {
    box_id: String,
    lend_id: String,
    keeper: Rc<LendKeeper>,
    deadline: RefCell<Option<Timer>>,
}
impl LendRuntime {
    fn clear_deadline(&self) {
        if let Some(deadline) = self.deadline.take() {
            deadline.clear();
        }
    }
}

/// One watch per login file on the host, however many boxes borrow that account.
struct HostWatch {
    listeners: Rc<RefCell<IndexMap<u64, Rc<dyn Fn()>>>>,
    stop: Subscription,
}

#[derive(Clone)]
struct LendTarget {
    agent: BoxLendAgent,
    account_id: String,
}

/// A [`LendAccountsRequest`](orq_api_5::api_pkg::LendAccountsRequest) after its checks; `minutes` as sent.
struct ParsedLend {
    accounts: Vec<LendTarget>,
    minutes: Value,
    purpose_note: String,
}

/// Work chained per box: each entry is the tail of its queue, gone once nothing runs.
type Queues = RefCell<IndexMap<String, Promise<()>>>;

fn invalid(message: impl Into<String>) -> Error {
    AccountLendError::new(400, "BOX_INVALID_REQUEST", message).into()
}

fn not_lendable() -> Error {
    AccountLendError::new(409, "ACCOUNT_NOT_LENDABLE", "The System login is never lent; name a managed account.").into()
}

fn needs_login(label: &str) -> AccountLendError {
    AccountLendError::new(409, "ACCOUNT_NEEDS_LOGIN", format!("Account {label} needs its owner to sign in again in Settings → Agent accounts."))
}

fn not_connected() -> Error {
    AccountLendError::new(409, "BOX_NOT_READY", "The VM is not connected.").into()
}

fn stopping() -> Error {
    AccountLendError::new(503, "BOXES_DISABLED", "Lending is not available: the daemon is stopping.").into()
}

fn appdir_in_use(path: &str) -> Error {
    let message = format!(
        "{path} on this machine is a real login or account index, not a lent one, so lending here would overwrite it. It may be a real Orquester install at the same appdir; lend to a VM without one."
    );
    AccountLendError::new(409, "LEND_APPDIR_IN_USE", message).into()
}

fn external_refusal() -> Error {
    AccountLendError::new(403, "PERMISSION_DENIED", "Lent logins are for agent chats and their owner only.").into()
}

fn capitalized(agent: BoxLendAgent) -> &'static str {
    if agent == BoxLendAgent::Claude { "Claude" } else { "Codex" }
}

/// Whether what is at the index's path is an index of ours.
fn is_own_index(found: &OwnBoxFile) -> bool {
    let OwnBoxFile::Text(text) = found else { return false };
    json::parse(text).is_ok_and(|parsed| json::get_str(&parsed, &["lentBy"]) == Some(BOX_FILE_MARKER.lent_by))
}

/// The account named `wanted`: a label, the label's part before `@`, or an id prefix, as evals name them (`evals/tool-use/accounts.ts`).
fn resolve_name<'a>(accounts: &'a [LendAccountRow], agent: BoxLendAgent, wanted: &str) -> Result<&'a LendAccountRow> {
    let query = str16::trim(wanted).to_lowercase();
    if query.is_empty() {
        return Err(invalid("An account name is empty."));
    }
    if query == SYSTEM_ACCOUNT_ID {
        return Err(not_lendable());
    }
    let of_agent: Vec<_> = accounts.iter().filter(|account| account.agent == agent.as_str()).collect();
    let named = |account: &LendAccountRow| {
        let label = account.label.to_lowercase();
        account.id.to_lowercase().starts_with(&query) || label == query || label.split('@').next() == Some(&query)
    };
    let hits: Vec<_> = of_agent.iter().copied().filter(|account| named(account)).collect();
    if let [hit] = hits[..] {
        return Ok(hit);
    }
    if hits.is_empty() {
        let known = of_agent.iter().map(|account| account.label.as_str()).collect::<Vec<_>>().join(", ");
        let known = if known.is_empty() { "none" } else { &known };
        let message = format!("No managed {} account \"{wanted}\". Known: {known}.", capitalized(agent));
        return Err(AccountLendError::new(404, "ACCOUNT_NOT_FOUND", message).into());
    }
    let matches = hits.iter().map(|account| format!("{} ({})", account.label, str16::slice(&account.id, 0, 8))).collect::<Vec<_>>().join(", ");
    let message = format!("\"{wanted}\" names {} accounts; use more of the id. Matches: {matches}.", hits.len());
    Err(AccountLendError::new(409, "ACCOUNT_AMBIGUOUS", message).into())
}

fn parse_lend(body: &Value) -> Result<ParsedLend> {
    let Some(entries) = body.as_object().and_then(|body| body.get("accounts")).and_then(Value::as_array) else {
        return Err(invalid("The request must list the approved accounts."));
    };
    let Some(purpose_note) = json::get_str(body, &["purposeNote"]).filter(|note| !str16::trim(note).is_empty()) else {
        return Err(invalid("purposeNote is required."));
    };
    if str16::len(purpose_note) > TEMPORARY_BOX_PURPOSE_MAX_CHARS {
        return Err(invalid(format!("purposeNote is limited to {TEMPORARY_BOX_PURPOSE_MAX_CHARS} characters.")));
    }
    let mut accounts: IndexMap<String, LendTarget> = IndexMap::new();
    for entry in entries {
        let agent = entry.get("agent").and_then(BoxLendAgent::from_value);
        let (Some(agent), Some(account_id)) = (agent, json::get_str(entry, &["accountId"])) else {
            return Err(invalid("Each account needs its agent (claude or codex) and id."));
        };
        if account_id == SYSTEM_ACCOUNT_ID {
            return Err(not_lendable());
        }
        if !ACCOUNT_ID_PATTERN.test(account_id) {
            let message = format!("No managed {} account has that id.", capitalized(agent));
            return Err(AccountLendError::new(404, "ACCOUNT_NOT_FOUND", message).into());
        }
        accounts.insert(account_id.to_owned(), LendTarget { agent, account_id: account_id.to_owned() });
    }
    if accounts.is_empty() {
        return Err(invalid("Name at least one account."));
    }
    if accounts.len() > BOX_LEND_MAX_ACCOUNTS {
        return Err(invalid(format!("At most {BOX_LEND_MAX_ACCOUNTS} accounts can be lent at once.")));
    }
    let minutes = body.get("minutes").cloned().unwrap_or_default();
    Ok(ParsedLend { accounts: accounts.into_values().collect(), minutes, purpose_note: str16::trim(purpose_note).to_owned() })
}

fn install_error(lend: &StoredAccountLend, error: Error, connection: &dyn BoxConnection) -> Error {
    let label = &lend.label;
    let refusal = if error.is::<AccountLendError>() {
        return error;
    } else if error.is::<LendStoppedError>() {
        AccountLendError::new(409, "LEND_ENDED", format!("The lend of {label} was ended while it was being installed."))
    } else if let Some(refused) = error.downcast_ref::<AgentTokenError>() {
        if refused.code == AgentTokenErrorCode::NeedsReauth {
            needs_login(label)
        } else {
            AccountLendError::new(503, refused.code.as_str(), format!("Could not get a login for {label}: {}", refused.message))
        }
    } else if !connection.connected() {
        AccountLendError::new(409, "BOX_NOT_READY", format!("The VM disconnected while {label} was being installed."))
    } else {
        AccountLendError::new(502, "LEND_INSTALL_FAILED", format!("The VM refused the login of {label}: {}", error_line(&error)))
    };
    refusal.into()
}

/// The lends of every box (see the module doc). What a method started carries on to its end even when the caller drops it.
pub struct AccountLends {
    this: Weak<Self>,
    deps: AccountLendsDeps,
    now: Rc<dyn Fn() -> i64>,
    tracker: Rc<BoxTokenTracker>,
    /// Lend id → its runtime.
    runtimes: RefCell<IndexMap<String, Rc<LendRuntime>>>,
    queues: Queues,
    /// One `lend` at a time per box: a second one finds the first's lends installed, or gone.
    lending: Queues,
    /// Boxes with an ended lend whose login a live chat still reads.
    kept_for_chats: RefCell<IndexSet<String>>,
    /// Box id → the lends the `lend` in progress there gives a new end time: their deadline waits for its outcome.
    extending: RefCell<IndexMap<String, IndexSet<String>>>,
    host_watches: RefCell<IndexMap<String, Rc<HostWatch>>>,
    next_listener: Cell<u64>,
    background: RefCell<Vec<Promise<()>>>,
    unsubscribers: RefCell<Vec<Subscription>>,
    stopped: Cell<bool>,
}
impl AccountLends {
    /// Starts nothing.
    pub fn new(deps: AccountLendsDeps) -> Rc<Self> {
        let now = deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms));
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            deps,
            tracker: Rc::new(BoxTokenTracker::new(now.clone())),
            now,
            runtimes: RefCell::default(),
            queues: Queues::default(),
            lending: Queues::default(),
            kept_for_chats: RefCell::default(),
            extending: RefCell::default(),
            host_watches: RefCell::default(),
            next_listener: Cell::default(),
            background: RefCell::default(),
            unsubscribers: RefCell::default(),
            stopped: Cell::default(),
        })
    }

    fn rc(&self) -> Rc<Self> {
        self.this.upgrade().unwrap_or_else(|| unreachable!("a borrowed AccountLends is owned by an Rc"))
    }
    fn now(&self) -> i64 {
        (self.now)()
    }

    // Lifecycle of the service

    /// Load every record: end what ran out or lost its chat while the daemon was down, resume the rest.
    pub async fn start(&self) {
        let (links, records, sessions) = (self.this.clone(), self.this.clone(), self.this.clone());
        let subscriptions = [
            self.deps.hub.on_connection_change(Rc::new(move |box_id, connected| {
                if let Some(this) = links.upgrade() {
                    this.connection_changed(box_id, connected);
                }
            })),
            self.deps.registry.on_change(Rc::new(move |box_id| {
                if let Some(this) = records.upgrade() {
                    this.record_changed(box_id);
                }
            })),
            (self.deps.on_sessions_changed)(Rc::new(move || {
                if let Some(this) = sessions.upgrade() {
                    this.sessions_changed();
                }
            })),
        ];
        self.unsubscribers.borrow_mut().extend(subscriptions);
        for record in self.deps.registry.list() {
            if !has_raw_lends(&record) {
                continue;
            }
            if GONE_STATES.contains(&record.state.as_str()) {
                self.drop_records_quietly(&record.id);
                continue;
            }
            let mut ending: IndexMap<LendEndReason, Vec<String>> = IndexMap::new();
            for lend in active_lends(Some(&record)) {
                let reason = if date::parse_ms(&lend.expires_at).is_some_and(|at| at <= self.now()) {
                    LendEndReason::TimeLimit
                } else if self.chat_gone(thread_of(&lend)) {
                    LendEndReason::ChatClosed
                } else if record.purpose == "machine" {
                    LendEndReason::BoxReleased
                } else {
                    if !self.runtimes.borrow().contains_key(&lend.id) {
                        self.open(&record.id, &lend, BoxLentAccountStatus::WaitingForVm).keeper.start();
                    }
                    continue;
                };
                ending.entry(reason).or_default().push(lend.id);
            }
            if ending.is_empty() {
                self.track(self.clean_up(&record.id));
            }
            for (reason, ids) in ending {
                self.end_quietly(&record.id, ids, reason);
            }
        }
        (self.deps.publish_changed)();
    }
    /// Daemon stop: keepers and timers stop; the records stay for the next start.
    pub async fn stop(&self) {
        self.stopped.set(true);
        for unsubscribe in self.unsubscribers.take() {
            unsubscribe.off();
        }
        let closing: Vec<_> = self.all_runtimes().iter().map(|runtime| self.close(runtime)).collect();
        all_settled(closing).await;
        self.settled().await;
        for watch in self.host_watches.take().into_values() {
            watch.stop.off();
        }
    }
    /// Every background end, cleanup and keeper pass has finished (a drain, for tests and shutdown).
    pub async fn settled(&self) {
        loop {
            let pending = self.pending();
            all_settled(pending.clone()).await;
            // A pass may have queued another while these settled.
            tick().await;
            if self.pending().iter().all(|work| pending.iter().any(|seen| seen.ptr_eq(work))) {
                return;
            }
        }
    }
    fn pending(&self) -> Vec<Promise<()>> {
        let mut pending = self.background.borrow().clone();
        pending.extend(self.queues.borrow().values().cloned());
        pending.extend(self.all_runtimes().iter().map(|runtime| runtime.keeper.idle()));
        pending
    }
    fn all_runtimes(&self) -> Vec<Rc<LendRuntime>> {
        self.runtimes.borrow().values().cloned().collect()
    }
    fn runtime(&self, lend_id: &str) -> Option<Rc<LendRuntime>> {
        self.runtimes.borrow().get(lend_id).cloned()
    }

    // What the routes call; every failure they answer is an [`AccountLendError`]. Request bodies come as the JSON sent (`Value::Null`: none).

    /// The caller's active lends: an agent its chat's on every box, a person every lend.
    pub fn list(&self, principal: &CallerPrincipal) -> Result<AccountLendsResponse> {
        let thread_id = match principal {
            CallerPrincipal::External { .. } => return Err(external_refusal()),
            CallerPrincipal::Agent(agent) => Some(agent.thread_id.as_str()),
            CallerPrincipal::User => None,
        };
        let runtime_of = self.runtime_of();
        let mut lends = Vec::new();
        for record in self.deps.registry.list() {
            for lent in lent_accounts_of(&record, &runtime_of) {
                if thread_id.is_none() || lent.thread_id.as_deref() == thread_id {
                    lends.push(AccountLend { lent, box_id: record.id.clone() });
                }
            }
        }
        Ok(AccountLendsResponse { lends })
    }
    /// Resolves and validates for the approval card; changes nothing.
    pub async fn preview(&self, principal: &CallerPrincipal, box_id: &str, body: &Value) -> Result<LendAccountsPreviewResponse> {
        self.require_enabled()?;
        let record = self.owned_box(principal, box_id)?;
        let connection = self.require_connection(&record)?;
        let Some(body) = body.as_object() else { return Err(invalid("The request must name accounts.")) };
        let accounts = self.deps.accounts.list();
        let mut resolved: IndexMap<&str, (BoxLendAgent, &LendAccountRow)> = IndexMap::new();
        let mut names = 0;
        for agent in BOX_LEND_AGENTS.iter().copied() {
            let Some(wanted) = body.get(agent.as_str()) else { continue };
            let wanted: Option<Vec<&str>> = wanted.as_array().and_then(|wanted| wanted.iter().map(Value::as_str).collect());
            let Some(wanted) = wanted else { return Err(invalid(format!("{agent} must be a list of account names."))) };
            names += wanted.len();
            if names > BOX_LEND_MAX_ACCOUNTS {
                return Err(invalid(format!("At most {BOX_LEND_MAX_ACCOUNTS} accounts can be asked for at once.")));
            }
            for name in wanted {
                let account = resolve_name(&accounts, agent, name)?;
                resolved.entry(&account.id).or_insert((agent, account));
            }
        }
        if resolved.is_empty() {
            return Err(invalid("Name at least one account."));
        }
        let default = Value::from(BOX_LEND_DEFAULT_MINUTES);
        let asked = body.get("minutes").filter(|minutes| !minutes.is_null()).unwrap_or(&default);
        let (minutes, expires_at) = self.lend_window(&record, asked)?;
        let targets: Vec<_> = resolved.values().map(|(agent, account)| LendTarget { agent: *agent, account_id: account.id.clone() }).collect();
        self.serial(box_id, move |this| async move { this.assert_appdir_free(&*connection, &targets).await }).await?;
        let thread_id = match principal {
            CallerPrincipal::Agent(agent) => Some(agent.thread_id.as_str()),
            _ => None,
        };
        let mut plans = Vec::new();
        for (agent, account) in resolved.into_values() {
            let token_expires_at = self.check_lendable(agent, &account.id).await?;
            let same = |lend: &StoredAccountLend| lend.account_id == account.id && (thread_id.is_none() || thread_of(lend) == thread_id);
            plans.push(LendAccountPlan {
                account_id: account.id.clone(),
                agent,
                label: account.label.clone(),
                token_expires_at: token_expires_at.map(|at| Date::from_ms(at).to_iso_string()).transpose()?,
                already_lent: active_lends(Some(&record)).iter().any(same),
            });
        }
        Ok(LendAccountsPreviewResponse { accounts: plans, minutes, expires_at: date::iso(expires_at), box_label: self.box_label(&record) })
    }
    /// An APPROVED lend, all or nothing: the records are persisted, the logins and the index written, then the keepers start; any failure ends every
    /// lend this call created. An account this chat already has on the box only gets the new end time, once everything else succeeded; its old one does
    /// not end it meanwhile. One at a time per box, so a second call for an account never answers with the first's unfinished install. Starts when called.
    pub fn lend(&self, principal: &CallerPrincipal, box_id: &str, body: &Value) -> Promise<Result<LendAccountsResponse>> {
        let (this, id, principal, body) = (self.rc(), box_id.to_owned(), principal.clone(), body.clone());
        let run = self.chain(|this| &this.lending, box_id, async move {
            let lent = this.lend_now(&principal, &id, &body).await;
            this.release_deadlines(&id);
            lent
        });
        self.track_result(run.clone());
        run
    }

    async fn lend_now(&self, principal: &CallerPrincipal, box_id: &str, body: &Value) -> Result<LendAccountsResponse> {
        self.require_enabled()?;
        let CallerPrincipal::Agent(agent) = principal else {
            return Err(AccountLendError::new(403, "PERMISSION_DENIED", "Only an agent chat asks for a lend, on the owner's approval.").into());
        };
        let thread_id = &agent.thread_id;
        let record = self.owned_box(principal, box_id)?;
        let connection = self.require_connection(&record)?;
        let request = parse_lend(body)?;
        let (_, expires_at) = self.lend_window(&record, &request.minutes)?;
        let expires_iso = date::iso(expires_at);
        for account in &request.accounts {
            self.check_lendable(account.agent, &account.account_id).await?;
        }
        let (link, targets) = (connection.clone(), request.accounts.clone());
        self.serial(box_id, move |this| async move { this.assert_appdir_free(&*link, &targets).await }).await?;
        if self.stopped.get() {
            return Err(stopping());
        }

        let (created, extended) = self.record_lends(box_id, thread_id, request, &expires_iso).await?;

        let installing: RefCell<Vec<(StoredAccountLend, Rc<LendRuntime>)>> = RefCell::default();
        let created_ids: Vec<String> = created.iter().map(|lend| lend.id.clone()).collect();
        if let Err(error) = self.install(box_id, thread_id, &connection, created, &installing).await {
            // Whatever ended them already (a person, the chat closing), this finishes the same.
            if let Err(end_error) = self.end(box_id, created_ids, LendEndReason::InstallFailed).await {
                self.warn_box(box_id, "could not record the end of a failed lend", &end_error);
            }
            if error.is::<AccountLendError>() {
                return Err(error);
            }
            let message = format!("The VM refused the login files: {}", error_line(&error));
            return Err(AccountLendError::new(502, "LEND_INSTALL_FAILED", message).into());
        }
        let installing = installing.take();
        for (_, runtime) in &installing {
            runtime.keeper.start();
        }
        all_settled(installing.iter().map(|(_, runtime)| runtime.keeper.idle())).await;

        let lent_ids: IndexSet<String> = created_ids.into_iter().chain(extended.iter().cloned()).collect();
        if !extended.is_empty() {
            self.extend(box_id, extended, &expires_iso).await?;
        }
        (self.deps.publish_changed)();
        let mut lent = match self.deps.registry.get(box_id) {
            Some(current) => lent_accounts_of(&current, &self.runtime_of()),
            None => Vec::new(),
        };
        lent.retain(|lent| lent_ids.contains(&lent.id));
        Ok(LendAccountsResponse { box_id: box_id.to_owned(), appdir: host_to_box_path(&connection.paths(), &self.deps.base_dir)?, lent })
    }

    /// Persists the lends of a request: the new ones, and the ids of those this chat already has on the box.
    async fn record_lends(&self, box_id: &str, thread_id: &str, request: ParsedLend, expires_iso: &str) -> Result<(Vec<StoredAccountLend>, IndexSet<String>)> {
        let accounts = self.deps.accounts.list();
        let created_at = date::iso(self.now());
        let recorded: Rc<RefCell<(Vec<StoredAccountLend>, IndexSet<String>)>> = Rc::default();
        let (out, thread_id, expires_iso) = (recorded.clone(), thread_id.to_owned(), expires_iso.to_owned());
        let (this, id) = (self.rc(), box_id.to_owned());
        let mutate = move |next: &mut StoredBox| {
            let active = active_lends(Some(next));
            let mut lends = take_raw_lends(next);
            let mut out = out.borrow_mut();
            for account in request.accounts {
                if let Some(existing) = active.iter().find(|lend| lend.account_id == account.account_id && thread_of(lend) == Some(&*thread_id)) {
                    out.1.insert(existing.id.clone());
                    this.extending.borrow_mut().entry(id.clone()).or_default().insert(existing.id.clone());
                    continue;
                }
                let label = accounts.iter().find(|candidate| candidate.id == account.account_id).map_or(&account.account_id, |known| &known.label).clone();
                let lend = StoredAccountLend {
                    id: crypto::random_uuid(),
                    account_id: account.account_id,
                    agent: account.agent.to_string(),
                    label,
                    thread_id: Some(Some(thread_id.clone())),
                    purpose_note: Some(request.purpose_note.clone()),
                    created_at: created_at.clone(),
                    expires_at: expires_iso.clone(),
                    ..Default::default()
                };
                lends.push(json::to_value(&lend));
                out.0.push(lend);
            }
            next.account_lends = Some(Value::Array(lends));
            Ok(())
        };
        if self.deps.records.update(box_id, Box::new(mutate)).await?.is_none() {
            return Err(AccountLendError::new(404, "BOX_NOT_FOUND", "No such box.").into());
        }
        Ok(recorded.take())
    }

    /// Opens and installs the new lends, then writes the index.
    async fn install(
        &self,
        box_id: &str,
        thread_id: &str,
        connection: &Rc<dyn BoxConnection>,
        created: Vec<StoredAccountLend>,
        installing: &RefCell<Vec<(StoredAccountLend, Rc<LendRuntime>)>>,
    ) -> Result<()> {
        if self.stopped.get() {
            return Err(stopping());
        }
        // Closed before the records landed: its `closed` event found nothing to end.
        if self.chat_gone(Some(thread_id)) {
            return Err(AccountLendError::new(409, "LEND_ENDED", "This chat was closed.").into());
        }
        let opened: Vec<_> = created.iter().map(|lend| (lend.clone(), self.open(box_id, lend, BoxLentAccountStatus::Installing))).collect();
        installing.replace(opened.clone());
        let link = connection.clone();
        self.serial(box_id, move |this| async move { this.ensure_folders(&*link, &created).await }).await?;
        for (lend, runtime) in opened {
            runtime.keeper.install().await.map_err(|error| install_error(&lend, error, &**connection))?;
        }
        self.write_index_in_turn(box_id).await?;
        if self.stopped.get() { Err(stopping()) } else { Ok(()) }
    }

    /// End one lend: an agent only its own chat's (another's reads as not found), a person any.
    pub async fn end_one(&self, principal: &CallerPrincipal, box_id: &str, lend_id: &str) -> Result<AccountLendsResponse> {
        let record = self.owned_box(principal, box_id)?;
        let lend = usable_lends(Some(&record)).into_iter().find(|candidate| candidate.id == lend_id);
        let theirs = |lend: &StoredAccountLend| match principal {
            CallerPrincipal::Agent(agent) => thread_of(lend) == Some(&agent.thread_id),
            _ => true,
        };
        if !lend.as_ref().is_some_and(theirs) {
            return Err(AccountLendError::new(404, "LEND_NOT_FOUND", "This box has no such lend.").into());
        }
        self.end(box_id, vec![lend_id.to_owned()], LendEndReason::Returned).await?;
        self.list(principal)
    }
    /// End every lend the caller may end on this box; `thread_id` limits a person to one chat's.
    pub async fn end_all(&self, principal: &CallerPrincipal, box_id: &str, thread_id: Option<&str>) -> Result<AccountLendsResponse> {
        let record = self.owned_box(principal, box_id)?;
        let owner = match principal {
            CallerPrincipal::Agent(agent) => Some(agent.thread_id.as_str()),
            _ => thread_id,
        };
        let ids = active_lends(Some(&record)).into_iter().filter(|lend| owner.is_none() || thread_of(lend) == owner).map(|lend| lend.id).collect();
        self.end(box_id, ids, LendEndReason::Returned).await?;
        self.list(principal)
    }
    /// A chat closed: its lends end. Never fails.
    pub fn chat_closed(&self, thread_id: &str) {
        for record in self.deps.registry.list() {
            let ids: Vec<_> = active_lends(Some(&record)).into_iter().filter(|lend| thread_of(lend) == Some(thread_id)).map(|lend| lend.id).collect();
            if !ids.is_empty() {
                self.end_quietly(&record.id, ids, LendEndReason::ChatClosed);
            }
        }
    }
    /// What `BoxSummary::lent_accounts` shows of a lend beyond its record (`StoreBoxRegistry::set_lend_runtime`). Holds the service weakly.
    pub fn runtime_of(&self) -> BoxLendRuntimeLookup {
        let this = self.this.clone();
        Rc::new(move |record, lend| {
            let this = this.upgrade();
            let state = this.as_ref().and_then(|this| this.runtime(&lend.id)).map(|runtime| runtime.keeper.current());
            let state = state.unwrap_or(LendKeeperState { status: BoxLentAccountStatus::WaitingForVm, status_message: None, token_expires_at: None });
            let paths = this.as_ref().and_then(|this| this.deps.hub.get(&record.id)).map(|connection| connection.paths());
            let paths = paths.unwrap_or_else(|| {
                // A box not connected now answers from its record: the OS it reported, else its kind.
                let reported = record.os.as_ref().and_then(Option::as_deref);
                let windows = reported.map_or_else(|| record.kind.starts_with("windows"), |os| os == "win32");
                if windows { box_path_map_for(BoxOs::Win32) } else { BoxPathMap::Identity }
            });
            let home = this.map_or_else(String::new, |this| this.home_of(lend));
            BoxLendRuntime {
                status: state.status,
                status_message: state.status_message,
                token_expires_at: state.token_expires_at.map(date::iso),
                home: host_to_box_path(&paths, &home).unwrap_or(home),
            }
        })
    }

    // Asking

    fn require_enabled(&self) -> Result<()> {
        if self.stopped.get() {
            return Err(stopping());
        }
        if !(self.deps.enabled)() {
            let message = "Lending is not available: the Ephemeral AI VMs plugin is off or still starting.";
            return Err(AccountLendError::new(503, "BOXES_DISABLED", message).into());
        }
        Ok(())
    }

    /// The ownership rule: an agent reaches its chat's project box and its own temporary boxes; a person every box.
    fn owned_box(&self, principal: &CallerPrincipal, box_id: &str) -> Result<Rc<StoredBox>> {
        if matches!(principal, CallerPrincipal::External { .. }) {
            return Err(external_refusal());
        }
        let not_found = || AccountLendError::new(404, "BOX_NOT_FOUND", "This chat has no VM with that id.");
        let record = self.deps.registry.get(box_id).ok_or_else(not_found)?;
        let CallerPrincipal::Agent(agent) = principal else { return Ok(record) };
        if record.purpose == "temporary" && record.thread_id.as_ref().and_then(Option::as_ref) == Some(&agent.thread_id) {
            return Ok(record);
        }
        if !agent.project_path.is_empty() && self.is_in_box(&agent.project_path, box_id) {
            return Ok(record);
        }
        Err(not_found().into())
    }

    fn is_in_box(&self, project_path: &str, box_id: &str) -> bool {
        matches!(self.deps.registry.locate(project_path), ProjectLocation::Box { box_id: found, .. } if found == box_id)
    }

    fn require_connection(&self, record: &StoredBox) -> Result<Rc<dyn BoxConnection>> {
        self.connection(&record.id).filter(|_| record.state == "ready").ok_or_else(not_connected)
    }

    /// The box's connection while it is up.
    fn connection(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.deps.hub.get(box_id).filter(|connection| connection.connected())
    }

    /// The asked minutes within the limits and the box's own time limit, and the end time they give.
    fn lend_window(&self, record: &StoredBox, asked: &Value) -> Result<(i64, i64)> {
        let Some(asked) = asked.as_f64().filter(|asked| asked.is_finite()) else { return Err(invalid("minutes must be a number.")) };
        let mut minutes = num::round_i64(asked).clamp(BOX_LEND_MIN_MINUTES, BOX_LEND_MAX_MINUTES);
        let now = self.now();
        let deadline = json::non_empty(record.deadline_at.as_ref().and_then(Option::as_deref)).and_then(date::parse_ms);
        if let Some(deadline) = deadline {
            let left = (deadline - now).div_euclid(60_000);
            if left < 1 {
                return Err(AccountLendError::new(409, "BOX_NOT_READY", "The VM reaches its time limit in under a minute.").into());
            }
            minutes = minutes.min(left);
        }
        Ok((minutes, now + minutes * 60_000))
    }

    /// Fails unless the account can be lent; answers its current token's expiry (epoch ms; `None` when unknown).
    async fn check_lendable(&self, agent: BoxLendAgent, account_id: &str) -> Result<Option<i64>> {
        if account_id == SYSTEM_ACCOUNT_ID {
            return Err(not_lendable());
        }
        let accounts = self.deps.accounts.list();
        let Some(account) = accounts.into_iter().find(|candidate| candidate.id == account_id && candidate.agent == agent.as_str()) else {
            let message = format!("No managed {} account has the id {account_id}.", capitalized(agent));
            return Err(AccountLendError::new(404, "ACCOUNT_NOT_FOUND", message).into());
        };
        if account.needs_reauth {
            return Err(needs_login(&account.label).into());
        }
        let text = self.deps.files.read(&self.login_path(agent, account_id)).await.unwrap_or(None);
        let grant = text.and_then(|text| grant_from_credentials(token_agent(agent), &text));
        grant.map(|grant| grant.expires_at).ok_or_else(|| needs_login(&account.label).into())
    }

    fn box_label(&self, record: &StoredBox) -> String {
        match self.deps.registry.summary(&record.id) {
            None => record.name.clone(),
            Some(summary) => match summary.project {
                Some(project) => project.name,
                None => format!("{} · {}", summary.provider_label, summary.size_label),
            },
        }
    }

    // Keeping

    /// Start tracking an active lend in this process: its keeper (not started yet) and its time limit.
    fn open(&self, box_id: &str, lend: &StoredAccountLend, status: BoxLentAccountStatus) -> Rc<LendRuntime> {
        let agent = agent_of(lend);
        let host_path = self.login_path(agent, &lend.account_id);
        let keeper = LendKeeper::new(self.keeper_deps(box_id, lend, agent, host_path), status);
        let runtime = Rc::new(LendRuntime { box_id: box_id.to_owned(), lend_id: lend.id.clone(), keeper, deadline: RefCell::default() });
        self.runtimes.borrow_mut().insert(lend.id.clone(), runtime.clone());
        self.arm_deadline(&runtime, date::parse_ms(&lend.expires_at));
        runtime
    }

    /// What a lend's keeper reaches the world with. It holds the service weakly: the service owns the keeper.
    fn keeper_deps(&self, box_id: &str, lend: &StoredAccountLend, agent: BoxLendAgent, host_path: String) -> LendKeeperDeps {
        let account_id = lend.account_id.clone();
        LendKeeperDeps {
            lend_id: lend.id.clone(),
            box_id: box_id.to_owned(),
            agent,
            account_id: account_id.clone(),
            broker: self.deps.broker.clone(),
            read_host_login: {
                let (files, path) = (self.deps.files.clone(), host_path.clone());
                Rc::new(move || {
                    let (files, path) = (files.clone(), path.clone());
                    Box::pin(async move { files.read(&path).await })
                })
            },
            watch_host_login: {
                let this = self.this.clone();
                Rc::new(move |on_change| match this.upgrade() {
                    Some(this) => this.watch_host(&host_path, on_change),
                    None => Subscription::new(|| {}),
                })
            },
            tracker: self.tracker.clone(),
            connected: {
                let (hub, box_id) = (self.deps.hub.clone(), box_id.to_owned());
                Rc::new(move || hub.get(&box_id).is_some_and(|connection| connection.connected()))
            },
            account_needs_login: {
                let (accounts, account_id) = (self.deps.accounts.clone(), account_id.clone());
                Rc::new(move || accounts.list().iter().any(|account| account.id == account_id && account.needs_reauth))
            },
            check_box_login: {
                let (this, box_id, account_id) = (self.this.clone(), box_id.to_owned(), account_id.clone());
                Rc::new(move || {
                    let Some(this) = this.upgrade() else { return Box::pin(async { Err(stopping()) }) };
                    let (id, account_id) = (box_id.clone(), account_id.clone());
                    Box::pin(this.serial(&box_id, move |this| async move {
                        let connection = this.connection(&id).ok_or_else(not_connected)?;
                        this.assert_login_free(&*connection, agent, &account_id).await
                    }))
                })
            },
            write_login: {
                let (this, box_id) = (self.this.clone(), box_id.to_owned());
                Rc::new(move |grant, wanted| {
                    let Some(this) = this.upgrade() else { return Box::pin(async { Err(stopping()) }) };
                    let (id, account_id) = (box_id.clone(), account_id.clone());
                    Box::pin(this.serial(&box_id, move |this| async move { this.write_login(&id, agent, &account_id, &grant, &*wanted).await }))
                })
            },
            on_state_change: {
                let (this, box_id) = (self.this.clone(), box_id.to_owned());
                Rc::new(move |state, previous| {
                    if let Some(this) = this.upgrade() {
                        this.state_changed(&box_id, state, previous);
                    }
                })
            },
            warn: {
                let logger = self.deps.logger.clone();
                Rc::new(move |message| logger.warn(&format!("[boxes] {message}")))
            },
        }
    }

    /// Call inside [`Self::serial`].
    async fn write_login(&self, box_id: &str, agent: BoxLendAgent, account_id: &str, grant: &AgentTokenGrant, wanted: &dyn Fn() -> bool) -> Result<()> {
        if !wanted() {
            return Ok(());
        }
        let connection = self.connection(box_id).ok_or_else(not_connected)?;
        self.assert_login_free(&*connection, agent, account_id).await?;
        if !wanted() {
            return Ok(());
        }
        let file = box_login_file(agent, grant, self.now());
        let path = join(&[&self.deps.accounts.home_path(agent.as_str(), account_id), file.filename]);
        let options = BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) };
        connection.write_file(&host_to_box_path(&connection.paths(), &path)?, file.content.into(), options).await
    }

    fn state_changed(&self, box_id: &str, state: &LendKeeperState, previous: &LendKeeperState) {
        // The index says which logins need a new sign-in, so an eval refuses them with its usual message.
        if (state.status == BoxLentAccountStatus::NeedsLogin) != (previous.status == BoxLentAccountStatus::NeedsLogin) {
            let (this, id, written) = (self.rc(), box_id.to_owned(), self.write_index_in_turn(box_id));
            self.track(async move {
                if let Err(error) = written.await {
                    this.warn_box(&id, "could not update the lent accounts' index", &error);
                }
            });
        }
        (self.deps.publish_changed)();
    }

    /// `expires_at`: epoch ms; `None` (it cannot be read) is now.
    fn arm_deadline(&self, runtime: &Rc<LendRuntime>, expires_at: Option<i64>) {
        runtime.clear_deadline();
        let delay = expires_at.map_or(0, |at| (at - self.now()).max(0));
        let (this, late) = (self.this.clone(), Rc::downgrade(runtime));
        let deadline = set_timeout(delay.min(MAX_TIMER_MS), move || {
            if let (Some(this), Some(runtime)) = (this.upgrade(), late.upgrade()) {
                this.deadline_reached(runtime);
            }
        });
        runtime.deadline.replace(Some(deadline.unref()));
    }

    fn deadline_reached(&self, runtime: Rc<LendRuntime>) {
        runtime.deadline.replace(None);
        // An approved new end time is on its way: `lend` arms this again once it is over.
        if self.extending.borrow().get(&runtime.box_id).is_some_and(|ids| ids.contains(&runtime.lend_id)) {
            return;
        }
        // Read again: an extension may have landed since this was armed, or be landing now.
        let record = self.deps.registry.get(&runtime.box_id);
        let lend = active_lends(record.as_deref()).into_iter().find(|lend| lend.id == runtime.lend_id);
        let limit = lend.and_then(|lend| date::parse_ms(&lend.expires_at));
        if limit.is_some_and(|limit| limit > self.now()) {
            self.arm_deadline(&runtime, limit);
            return;
        }
        let (this, ended) = (self.rc(), self.end(&runtime.box_id, vec![runtime.lend_id.clone()], LendEndReason::TimeLimit));
        self.track(async move {
            if let Err(error) = ended.await {
                this.warn_box(&runtime.box_id, "could not record a lend's time limit", &error);
                if this.runtime(&runtime.lend_id).is_some() {
                    this.arm_deadline(&runtime, Some(this.now() + END_RETRY_MS));
                }
            }
        });
    }

    fn watch_host(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        let known = self.host_watches.borrow().get(path).cloned();
        let watch = known.unwrap_or_else(|| {
            let listeners: Rc<RefCell<IndexMap<u64, Rc<dyn Fn()>>>> = Rc::default();
            let heard = listeners.clone();
            let changed = Rc::new(move || {
                let listeners: Vec<_> = heard.borrow().values().cloned().collect();
                for listener in listeners {
                    listener();
                }
            });
            let watch = Rc::new(HostWatch { listeners, stop: self.deps.files.watch(path, changed) });
            self.host_watches.borrow_mut().insert(path.to_owned(), watch.clone());
            watch
        });
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        watch.listeners.borrow_mut().insert(id, on_change);
        let (this, path) = (self.this.clone(), path.to_owned());
        Subscription::new(move || {
            watch.listeners.borrow_mut().shift_remove(&id);
            let Some(this) = this.upgrade().filter(|_| watch.listeners.borrow().is_empty()) else { return };
            if this.host_watches.borrow().get(&path).is_some_and(|current| Rc::ptr_eq(current, &watch)) {
                watch.stop.off();
                this.host_watches.borrow_mut().shift_remove(&path);
            }
        })
    }

    async fn extend(&self, box_id: &str, ids: IndexSet<String>, expires_at: &str) -> Result<()> {
        let (wanted, until) = (ids.clone(), expires_at.to_owned());
        let mutate = move |next: &mut StoredBox| {
            for lend in raw_active(next, &wanted) {
                lend.insert("expiresAt".into(), until.clone().into());
            }
            Ok(())
        };
        self.deps.records.update(box_id, Box::new(mutate)).await?;
        for id in &ids {
            if let Some(runtime) = self.runtime(id) {
                self.arm_deadline(&runtime, date::parse_ms(expires_at));
            }
        }
        Ok(())
    }

    /// The box's `lend` is over: a lend whose deadline passed during it goes by the end time its record has.
    fn release_deadlines(&self, box_id: &str) {
        let Some(ids) = self.extending.borrow_mut().shift_remove(box_id) else { return };
        for lend in active_lends(self.deps.registry.get(box_id).as_deref()) {
            let runtime = ids.contains(&lend.id).then(|| self.runtime(&lend.id)).flatten();
            if let Some(runtime) = runtime.filter(|runtime| runtime.deadline.borrow().is_none()) {
                self.arm_deadline(&runtime, date::parse_ms(&lend.expires_at));
            }
        }
    }

    // Ending

    /// Persist the end, stop the keepers (nothing is written after this), then clean up on the box. Starts when called.
    fn end(&self, box_id: &str, ids: Vec<String>, reason: LendEndReason) -> Promise<Result<()>> {
        let (this, box_id) = (self.rc(), box_id.to_owned());
        rt::spawn(async move { this.end_now(&box_id, ids, reason).await })
    }
    async fn end_now(&self, box_id: &str, ids: Vec<String>, reason: LendEndReason) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let wanted: IndexSet<String> = ids.iter().cloned().collect();
        let ended_at = date::iso(self.now());
        let mutate = move |next: &mut StoredBox| {
            for lend in raw_active(next, &wanted) {
                lend.insert("endedAt".into(), ended_at.clone().into());
                lend.insert("endReason".into(), reason.as_str().into());
            }
            Ok(())
        };
        self.deps.records.update(box_id, Box::new(mutate)).await?;
        let closing: Vec<_> = ids.iter().filter_map(|id| self.runtime(id)).map(|runtime| self.close(&runtime)).collect();
        all_settled(closing).await;
        (self.deps.publish_changed)();
        self.clean_up(box_id).await;
        Ok(())
    }

    /// An end nobody is waiting for: a failure is logged, and a restart ends those lends again.
    fn end_quietly(&self, box_id: &str, ids: Vec<String>, reason: LendEndReason) {
        let (this, id, ended) = (self.rc(), box_id.to_owned(), self.end(box_id, ids, reason));
        self.track(async move {
            if let Err(error) = ended.await {
                this.warn_box(&id, &format!("could not end lends ({reason})"), &error);
            }
        });
    }

    /// Resolves when the keeper's pass in flight is over.
    fn close(&self, runtime: &Rc<LendRuntime>) -> Promise<()> {
        if self.runtime(&runtime.lend_id).is_some_and(|current| Rc::ptr_eq(&current, runtime)) {
            self.runtimes.borrow_mut().shift_remove(&runtime.lend_id);
        }
        runtime.clear_deadline();
        runtime.keeper.stop()
    }

    /// Remove what ended lends left on the box, while it is connected: a login file unless another active lend of that account is there or a live chat
    /// reads it, and never one that is a real login; the index rewritten, or removed with the last lend. A record goes once that worked. One whose login
    /// a chat reads stays, and is looked at again when sessions change and on reconnect; one that failed waits for the next reconnect. Never fails;
    /// starts when called.
    fn clean_up(&self, box_id: &str) -> Promise<()> {
        if self.stopped.get() {
            return Promise::resolved(());
        }
        let (this, id) = (self.rc(), box_id.to_owned());
        let cleaned = self.serial(box_id, move |this| async move { this.clean_up_now(&id).await });
        let id = box_id.to_owned();
        rt::spawn(async move {
            if let Err(error) = cleaned.await {
                this.warn_box(&id, "could not clean up after a lend; it is tried again when the VM reconnects", &error);
            }
        })
    }
    async fn clean_up_now(&self, box_id: &str) -> Result<()> {
        let Some(record) = self.deps.registry.get(box_id) else { return Ok(()) };
        let ended: Vec<_> = usable_lends(Some(&record)).into_iter().filter(has_ended).collect();
        let Some(connection) = self.connection(box_id) else { return Ok(()) };
        if ended.is_empty() || GONE_STATES.contains(&record.state.as_str()) {
            return Ok(());
        }
        let active = active_lends(Some(&record));
        let mut by_account: IndexMap<&str, Vec<&StoredAccountLend>> = IndexMap::new();
        for lend in &ended {
            by_account.entry(&lend.account_id).or_default().push(lend);
        }
        let mut cleaned: IndexSet<String> = IndexSet::new();
        for (account_id, lends) in by_account {
            let Some(agent) = lends.first().map(|lend| agent_of(lend)) else { continue };
            if !active.iter().any(|lend| lend.account_id == account_id) {
                if self.chat_reads_login(&record, agent, account_id) {
                    continue;
                }
                self.remove_login(&*connection, agent, account_id).await?;
            }
            cleaned.extend(lends.iter().map(|lend| lend.id.clone()));
        }
        if let Err(error) = self.write_index(box_id).await {
            // A real index appeared: nothing of ours is there to clean up.
            if error.code() != Some("LEND_APPDIR_IN_USE") {
                return Err(error);
            }
            self.warn_box(box_id, "left a real account index alone", &error);
        }
        let all_cleaned = cleaned.len() == ended.len();
        if !cleaned.is_empty() {
            let mutate = move |next: &mut StoredBox| {
                let mut lends = take_raw_lends(next);
                lends.retain(|entry| !json::get_str(entry, &["id"]).is_some_and(|id| cleaned.contains(id)));
                next.account_lends = Some(Value::Array(lends));
                Ok(())
            };
            self.deps.records.update(box_id, Box::new(mutate)).await?;
        }
        if all_cleaned {
            self.kept_for_chats.borrow_mut().shift_remove(box_id);
        } else {
            self.kept_for_chats.borrow_mut().insert(box_id.to_owned());
        }
        Ok(())
    }

    /// Whether a live Claude chat running in this project box reads the account's login file. Codex chats log in with their own token and never read
    /// `auth.json`; a temporary box's chat runs on the host; a chat with no CLI running installs its own login when it next starts. A status not known yet
    /// (just after a restart) counts as running, and with no session list every chat might be.
    fn chat_reads_login(&self, record: &StoredBox, agent: BoxLendAgent, account_id: &str) -> bool {
        if agent != BoxLendAgent::Claude || record.purpose != "project" {
            return false;
        }
        if !(self.deps.sessions_loaded)() {
            return true;
        }
        (self.deps.sessions)().iter().any(|session| {
            session.kind == RegistryKind::AgentChat
                && session.ref_id == "claude"
                && session.account_id.as_deref() == Some(account_id)
                && session.status == SessionStatus::Running
                && !session.chat_session_status.is_some_and(|status| CHAT_NOT_RUNNING.contains(&status))
                && self.is_in_box(&session.project_path, &record.id)
        })
    }

    /// A kept login's chat may have gone: clean up once one has. Session updates are many, so this reads no box otherwise.
    fn sessions_changed(&self) {
        let kept: Vec<_> = self.kept_for_chats.borrow().iter().cloned().collect();
        for box_id in kept {
            let Some(record) = self.deps.registry.get(&box_id) else {
                self.kept_for_chats.borrow_mut().shift_remove(&box_id);
                continue;
            };
            let released = |lend: &StoredAccountLend| has_ended(lend) && !self.chat_reads_login(&record, agent_of(lend), &lend.account_id);
            if usable_lends(Some(&record)).iter().any(released) {
                self.track(self.clean_up(&box_id));
            }
        }
    }

    /// The box is gone: its lends' records go with it, nothing to clean up.
    fn drop_records_quietly(&self, box_id: &str) {
        let (this, box_id) = (self.rc(), box_id.to_owned());
        self.track(async move {
            let mutate = |next: &mut StoredBox| {
                next.account_lends = None;
                Ok(())
            };
            if let Err(error) = this.deps.records.update(&box_id, Box::new(mutate)).await {
                this.warn_box(&box_id, "could not drop a destroyed box's lends", &error);
            }
        });
    }

    fn record_changed(&self, box_id: &str) {
        let record = self.deps.registry.get(box_id);
        let Some(record) = record.as_ref().filter(|record| !GONE_STATES.contains(&record.state.as_str())) else {
            for runtime in self.all_runtimes() {
                if runtime.box_id == box_id {
                    self.track(self.close(&runtime));
                }
            }
            self.kept_for_chats.borrow_mut().shift_remove(box_id);
            if record.is_some_and(|record| has_raw_lends(&record)) {
                self.drop_records_quietly(box_id);
            }
            return;
        };
        // A machine given back to its owner stays up: the logins must leave it.
        if record.purpose == "machine" {
            let ids: Vec<_> = active_lends(Some(record)).into_iter().map(|lend| lend.id).collect();
            if !ids.is_empty() {
                self.end_quietly(box_id, ids, LendEndReason::BoxReleased);
            } else if self.kept_for_chats.borrow().contains(box_id) {
                // Its project's chats read no login there any more.
                self.track(self.clean_up(box_id));
            }
        }
    }

    fn connection_changed(&self, box_id: &str, connected: bool) {
        let keepers: Vec<_> = self.all_runtimes().iter().filter(|runtime| runtime.box_id == box_id).map(|runtime| runtime.keeper.clone()).collect();
        if !connected {
            for keeper in keepers {
                keeper.disconnected();
            }
            return;
        }
        if usable_lends(self.deps.registry.get(box_id).as_deref()).is_empty() {
            return;
        }
        let (this, box_id) = (self.rc(), box_id.to_owned());
        self.track(async move {
            if let Err(error) = this.reconnected(&box_id).await {
                this.warn_box(&box_id, "could not bring the lent logins' folders back", &error);
            }
            for keeper in keepers {
                keeper.reconnected();
            }
        });
    }

    /// The box is back: the folders (a fresh disk has none), what ended while it was away, the index.
    async fn reconnected(&self, box_id: &str) -> Result<()> {
        self.clean_up(box_id).await;
        let id = box_id.to_owned();
        self.serial(box_id, move |this| async move {
            let active = active_lends(this.deps.registry.get(&id).as_deref());
            let Some(connection) = this.connection(&id).filter(|_| !active.is_empty()) else { return Ok(()) };
            // Giving a folder to the box's working user is a write too: nothing of a real install's.
            this.assert_index_free(&*connection).await?;
            let mut free = Vec::new();
            for lend in active {
                if this.login_free(&*connection, agent_of(&lend), &lend.account_id).await? {
                    free.push(lend);
                }
            }
            this.ensure_folders(&*connection, &free).await?;
            this.write_index(&id).await
        })
        .await
    }

    // Files on the box

    /// The account homes and the index's folder, created for the box's working user: its appdir may not be writable by that user.
    async fn ensure_folders(&self, connection: &dyn BoxConnection, lends: &[StoredAccountLend]) -> Result<()> {
        let mut folders: IndexSet<String> = lends.iter().map(|lend| self.home_of(lend)).collect();
        folders.insert(dirname(&agent_accounts_file(&self.deps.base_dir)));
        let paths = folders.iter().map(|folder| host_to_box_path(&connection.paths(), folder)).collect::<Result<_>>()?;
        connection.request(box_methods::AgentEnsurePaths, BoxAgentEnsurePathsParams { paths }, BoxRequestOptions::default()).await
    }

    /// [`read_own_box_file`], with a lost link said the way the routes say it.
    async fn read_box_file(&self, connection: &dyn BoxConnection, path: &str) -> Result<OwnBoxFile> {
        read_own_box_file(connection, path).await.map_err(|_| not_connected())
    }

    fn login_box_path(&self, connection: &dyn BoxConnection, agent: BoxLendAgent, account_id: &str) -> Result<String> {
        host_to_box_path(&connection.paths(), &self.login_path(agent, account_id))
    }

    fn index_box_path(&self, connection: &dyn BoxConnection) -> Result<String> {
        host_to_box_path(&connection.paths(), &agent_accounts_file(&self.deps.base_dir))
    }

    /// Whether the login's path holds nothing, or a login of ours.
    async fn login_free(&self, connection: &dyn BoxConnection, agent: BoxLendAgent, account_id: &str) -> Result<bool> {
        let found = match self.read_box_file(connection, &self.login_box_path(connection, agent, account_id)?).await? {
            OwnBoxFile::Absent => return Ok(true),
            OwnBoxFile::NotOurs => return Ok(false),
            OwnBoxFile::Text(found) => found,
        };
        let host_login = self.deps.files.read(&self.login_path(agent, account_id)).await.unwrap_or(None);
        Ok(is_own_box_login(&found, host_login.as_deref()))
    }

    /// Fails with `LEND_APPDIR_IN_USE` unless the login's path holds nothing, or a login of ours.
    async fn assert_login_free(&self, connection: &dyn BoxConnection, agent: BoxLendAgent, account_id: &str) -> Result<()> {
        if self.login_free(connection, agent, account_id).await? { Ok(()) } else { Err(appdir_in_use(&self.login_box_path(connection, agent, account_id)?)) }
    }

    /// Fails with `LEND_APPDIR_IN_USE` unless the index's path holds nothing, or an index of ours.
    async fn assert_index_free(&self, connection: &dyn BoxConnection) -> Result<()> {
        let path = self.index_box_path(connection)?;
        let found = self.read_box_file(connection, &path).await?;
        if found == OwnBoxFile::Absent || is_own_index(&found) { Ok(()) } else { Err(appdir_in_use(&path)) }
    }

    async fn assert_appdir_free(&self, connection: &dyn BoxConnection, accounts: &[LendTarget]) -> Result<()> {
        self.assert_index_free(connection).await?;
        for account in accounts {
            self.assert_login_free(connection, account.agent, &account.account_id).await?;
        }
        Ok(())
    }

    /// Remove a lent login; a real one stays. Call inside [`Self::serial`].
    async fn remove_login(&self, connection: &dyn BoxConnection, agent: BoxLendAgent, account_id: &str) -> Result<()> {
        if !self.login_free(connection, agent, account_id).await? {
            let box_id = connection.box_id();
            self.deps.logger.warn(&format!("[boxes] Box {box_id}: account {account_id} has a real login at its lent login's path; it is left alone"));
            return Ok(());
        }
        self.remove_box_file(connection, self.login_box_path(connection, agent, account_id)?).await
    }

    async fn remove_box_file(&self, connection: &dyn BoxConnection, path: String) -> Result<()> {
        connection.request(box_methods::FsRm, BoxFsRmParams { path, recursive: Some(false), force: Some(true) }, BoxRequestOptions::default()).await
    }

    /// The eval's `agent-accounts.json`: only the accounts lent to this box, marked as ours. Removed with the last one, unless what is there is not ours.
    /// Call inside [`Self::serial`].
    async fn write_index(&self, box_id: &str) -> Result<()> {
        let Some(connection) = self.connection(box_id) else { return Ok(()) };
        let path = self.index_box_path(&*connection)?;
        let active = active_lends(self.deps.registry.get(box_id).as_deref());
        if active.is_empty() {
            let found = self.read_box_file(&*connection, &path).await?;
            if found == OwnBoxFile::Absent {
                return Ok(());
            }
            if !is_own_index(&found) {
                self.warn_box(box_id, "left a real account index alone", &Error::new(path));
                return Ok(());
            }
            return self.remove_box_file(&*connection, path).await;
        }
        self.assert_index_free(&*connection).await?;
        let mut index = create_default_agent_accounts();
        let needs_login = |lend: &&StoredAccountLend| {
            self.runtime(&lend.id).is_some_and(|runtime| runtime.keeper.current().status == BoxLentAccountStatus::NeedsLogin)
        };
        let needing_login: IndexSet<&str> = active.iter().filter(needs_login).map(|lend| lend.account_id.as_str()).collect();
        let mut listed: IndexSet<&str> = IndexSet::new();
        for lend in &active {
            if !listed.insert(&lend.account_id) {
                continue;
            }
            index.accounts.push(AgentAccountRecord {
                id: lend.account_id.clone(),
                agent: match agent_of(lend) {
                    BoxLendAgent::Claude => AgentAccountAgent::Claude,
                    BoxLendAgent::Codex => AgentAccountAgent::Codex,
                },
                label: lend.label.clone(),
                email: None,
                plan: None,
                needs_reauth: needing_login.contains(lend.account_id.as_str()),
                created_at: lend.created_at.clone(),
                imported_at: lend.created_at.clone(),
            });
        }
        let mut content = json::to_value(&index);
        if let Some(content) = content.as_object_mut() {
            json::spread(content, &json::to_value(&BOX_FILE_MARKER));
        }
        let options = BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) };
        connection.write_file(&path, format!("{}\n", json::stringify_pretty(&content, 2)).into(), options).await
    }

    /// [`Self::write_index`] in the box's queue.
    fn write_index_in_turn(&self, box_id: &str) -> Promise<Result<()>> {
        let id = box_id.to_owned();
        self.serial(box_id, move |this| async move { this.write_index(&id).await })
    }

    fn home_of(&self, lend: &StoredAccountLend) -> String {
        self.deps.accounts.home_path(&lend.agent, &lend.account_id)
    }

    fn login_path(&self, agent: BoxLendAgent, account_id: &str) -> String {
        credential_path(&self.deps.accounts.home_path(agent.as_str(), account_id), token_agent(agent))
    }

    /// Run `job` after the box's earlier file work; a failure is the caller's, not the queue's.
    fn serial<F: Future<Output = Result<()>> + 'static>(&self, box_id: &str, job: impl FnOnce(Rc<Self>) -> F + 'static) -> Promise<Result<()>> {
        let this = self.rc();
        // Nothing reaches a box once the service stopped.
        self.chain(|this| &this.queues, box_id, async move { if this.stopped.get() { Err(stopping()) } else { job(this).await } })
    }

    /// Runs `job` after what `queues` holds for `key`, never inside this call.
    fn chain<T: Clone + 'static>(&self, queues: fn(&Self) -> &Queues, key: &str, job: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        let previous = queues(self).borrow().get(key).cloned();
        let run = rt::spawn(async move {
            tick().await;
            if let Some(previous) = previous {
                previous.await;
            }
            job.await
        });
        let done = Deferred::new();
        let tail = done.promise();
        queues(self).borrow_mut().insert(key.to_owned(), tail.clone());
        let (this, key, finished) = (self.rc(), key.to_owned(), run.clone());
        rt::spawn(async move {
            _ = finished.await;
            done.resolve(());
            let mut queues = queues(&this).borrow_mut();
            if queues.get(&key).is_some_and(|current| current.ptr_eq(&tail)) {
                queues.shift_remove(&key);
            }
        })
        .detach();
        run
    }

    /// The chat is known to be gone: with no session list, nothing is known.
    fn chat_gone(&self, thread_id: Option<&str>) -> bool {
        thread_id.is_none_or(|thread_id| (self.deps.sessions_loaded)() && !(self.deps.chat_open)(thread_id))
    }

    /// Runs `work` in the background, for [`Self::settled`] to wait on.
    fn track(&self, work: impl Future<Output = ()> + 'static) {
        let done = Deferred::new();
        let tracked = done.promise();
        self.background.borrow_mut().push(tracked.clone());
        let this = self.rc();
        rt::spawn(async move {
            work.await;
            this.background.borrow_mut().retain(|entry| !entry.ptr_eq(&tracked));
            done.resolve(());
        })
        .detach();
    }
    fn track_result<T: Clone + 'static>(&self, work: Promise<Result<T>>) {
        self.track(async move {
            _ = work.await;
        });
    }

    /// A box id and an error's first line: box errors name paths, never file contents.
    fn warn_box(&self, box_id: &str, what: &str, error: &Error) {
        self.deps.logger.warn(&format!("[boxes] Box {box_id}: {what} ({})", error_line(error)));
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
