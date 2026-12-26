//! Port of apps/daemon/src/boxes/lends/service.ts
//!
//! Lending managed agent accounts to a box (lending spec 2026-11-03): the lend records on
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
use orq_api_5::api_pkg::{
    AccountLendsResponse, CallerPrincipal, LendAccountsPreviewResponse, LendAccountsResponse, RegistryKind, SessionStatus, SessionSummary, ThreadSessionStatus,
};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, BoxHub, BoxRegistry};
use orq_boxes_github_1::boxes::broker::credentials::CredentialFiles;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_4::boxes::service::store::BoxRecordStore;
use orq_root_4::boxes::service::summary::BoxLendRuntimeLookup;
use rt::console::Logger;
use rt::events::Subscription;
use rt::{ErrorClass, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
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
}

/// Whether an active lend gives `record`'s box the account at `now` (epoch ms); what the broker's authorization reads.
pub fn has_active_lend(record: Option<&StoredBox>, account_id: &str, now: i64) -> bool {
    todo!()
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

/// The lends of every box (see the module doc). What a method started carries on to its end even when the caller drops it.
pub struct AccountLends {
    this: Weak<Self>,
    deps: AccountLendsDeps,
}
impl AccountLends {
    /// Starts nothing.
    pub fn new(deps: AccountLendsDeps) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), deps })
    }

    // Lifecycle of the service

    /// Load every record: end what ran out or lost its chat while the daemon was down, resume the rest.
    pub async fn start(&self) {
        todo!()
    }
    /// Daemon stop: keepers and timers stop; the records stay for the next start.
    pub async fn stop(&self) {
        todo!()
    }
    /// Every background end, cleanup and keeper pass has finished (a drain, for tests and shutdown).
    pub async fn settled(&self) {
        todo!()
    }

    // What the routes call; every failure they answer is an [`AccountLendError`]. Request bodies come as the JSON sent (`Value::Null`: none).

    /// The caller's active lends: an agent its chat's on every box, a person every lend.
    pub fn list(&self, principal: &CallerPrincipal) -> Result<AccountLendsResponse> {
        todo!()
    }
    /// Resolves and validates for the approval card; changes nothing.
    pub async fn preview(&self, principal: &CallerPrincipal, box_id: &str, body: &Value) -> Result<LendAccountsPreviewResponse> {
        todo!()
    }
    /// An APPROVED lend, all or nothing: the records are persisted, the logins and the index written, then the keepers start; any failure ends every
    /// lend this call created. An account this chat already has on the box only gets the new end time, once everything else succeeded. One at a time per
    /// box, so a second call for an account never answers with the first's unfinished install. Starts when called.
    pub fn lend(&self, principal: &CallerPrincipal, box_id: &str, body: &Value) -> Promise<Result<LendAccountsResponse>> {
        todo!()
    }
    /// End one lend: an agent only its own chat's (another's reads as not found), a person any.
    pub async fn end_one(&self, principal: &CallerPrincipal, box_id: &str, lend_id: &str) -> Result<AccountLendsResponse> {
        todo!()
    }
    /// End every lend the caller may end on this box; `thread_id` limits a person to one chat's.
    pub async fn end_all(&self, principal: &CallerPrincipal, box_id: &str, thread_id: Option<&str>) -> Result<AccountLendsResponse> {
        todo!()
    }
    /// A chat closed: its lends end. Never fails.
    pub fn chat_closed(&self, thread_id: &str) {
        todo!()
    }
    /// What `BoxSummary::lent_accounts` shows of a lend beyond its record (`StoreBoxRegistry::set_lend_runtime`). Holds the service weakly.
    pub fn runtime_of(&self) -> BoxLendRuntimeLookup {
        todo!()
    }
}
