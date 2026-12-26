//! Port of apps/daemon/src/boxes/broker/broker.ts
//!
//! The agent token broker (spec 2026-10-19 boxes §7): a box CLI gets the current ACCESS token of the managed account it was launched
//! with, never a refresh token, and nothing but the existing single refresher ever spends that account's refresh token.
//!
//! One request, in order:
//!
//! 1. Validate it and check the box may have the account: a live project box with a chat (or PTY session) in its project launched
//!    with that account, or a temporary box whose owning chat uses it. The System account is refused: its logins belong to CLIs
//!    outside Orquester.
//! 2. Read the account's credential file (after `assert_owned_account_home`). Enough life left (`min_valid_seconds`, default 45 min)
//!    → return it, unless it is the request's `rejected_access_token` (the provider already refused it: Codex's refresh request
//!    after a 401), which is then renewed by steps 3 and 4 like an expiring one. Within [`REFRESH_COOLDOWN_MS`] of this broker's last
//!    refresh of the account, the token that refresh produced is returned instead of refreshing again while it has over 5 minutes
//!    left; a box's own request asks for at most [`BOX_MAX_MIN_VALID_SECONDS`] (`register.rs`).
//! 3. Otherwise, when no HOST-LOCAL session holds the account, refresh through `AgentAccountsService::refresh_now` (its per-account
//!    dedupe and `invalid_grant` → `needsReauth`) and return the new token. Concurrent requests for one account share one refresh. A
//!    refresh that cannot happen (no refresh token, the sign-in service unreachable) returns the current token while it has over 5
//!    minutes left and is not the rejected one, instead of a refusal.
//! 4. When a host-local session holds it, its CLI refreshes it too. Claude, Codex and Grok CLIs adopt a credential file another
//!    process rewrote, re-reading it before spending their own refresh token ([`HOST_CLI_ADOPTS_DAEMON_REFRESH`]), so the daemon
//!    refreshes directly while the token has more than [`HELD_REFRESH_FLOOR_MS`] left: each CLI refreshes on its own only inside the
//!    last 5 minutes, so the two never post the same refresh token. Below the floor a token with over 5 minutes left that is not the
//!    rejected one is returned; with none, the daemon refreshes anyway (the box fails without a renewal, and a CLI racing it adopts
//!    the file it writes). A Claude CLI holding its refresh lock is renewing right now: no daemon refresh then, and with no usable
//!    token the request waits (the credential file is watched for the CLI's rewrite, the holder set for the session ending, then the
//!    daemon refreshes) until the request's signal ends the wait.
//!
//! `AgentTokenBroker::get_lent_token` is the same loop with its own step 1 (lending spec §7): the account is lent to the box
//! (`is_account_lent`) rather than used by a launch in it. Only the host-side lend keeper calls it, and it takes no rejected token, so
//! nothing on a box can get a lent account's token or force its renewal: `token.get` stays on `get_token`'s authorization.
//!
//! Evidence for step 4 and the per-CLI facts: docs/superpowers/specs/2026-10-19-ephemeral-ai-vms-spikes.md. Nothing here logs a
//! token; errors name codes and accounts only.
use super::credentials::CredentialFiles;
use indexmap::IndexSet;
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, BoxAgentId, BoxRegistry};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::agent_accounts::{AccountRefreshOutcome, AgentAccountsService, ManagedAgent, RefreshNowOptions};
use rt::events::Subscription;
use rt::{ErrorClass, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

pub use orq_boxes_1::boxes::contracts::AgentTokenRequest;
pub use orq_root_4::agent_account_refresh::{HELD_REFRESH_FLOOR_MS, HOST_CLI_ADOPTS_DAEMON_REFRESH};

/// The default life a token must have left when it is handed out (the box restarts or re-asks before it runs out).
pub const DEFAULT_MIN_VALID_SECONDS: i64 = 45 * 60;
/// Upper bound for `min_valid_seconds`: providers issue tokens for hours, not days.
pub const MAX_MIN_VALID_SECONDS: i64 = 24 * 60 * 60;
/// What a BOX may ask for (`token.get`, `register.rs`): a larger `min_valid_seconds` is lowered to this. A box is untrusted, and
/// asking for more life than a fresh token has would make every call spend the account's refresh token.
pub const BOX_MAX_MIN_VALID_SECONDS: i64 = 60 * 60;
/// The refresh cooldown: once this broker refreshed an account, for this long it hands out the token that refresh produced without
/// refreshing again, whatever `min_valid_seconds` or `rejected_access_token` asks, while the token has more than
/// [`COOLDOWN_MIN_LIFE_MS`] left. One box (or a burst of them) cannot turn into a refresh per request.
pub const REFRESH_COOLDOWN_MS: i64 = 10 * 60_000;
pub const COOLDOWN_MIN_LIFE_MS: i64 = 5 * 60_000;
/// Upper bound for `rejected_access_token` (UTF-16 units): access tokens (JWTs included) are a few KB.
pub const MAX_REJECTED_TOKEN_LENGTH: usize = 32 * 1024;

/// The box states in which it is given nothing any more.
pub const GONE_STATES: &[&str] = &["destroying", "destroy-failed", "destroyed"];

rt::string_enum! {
    pub enum AgentTokenErrorCode {
        InvalidRequest = "TOKEN_INVALID_REQUEST",
        Forbidden = "TOKEN_FORBIDDEN",
        AccountNotFound = "TOKEN_ACCOUNT_NOT_FOUND",
        NeedsReauth = "TOKEN_NEEDS_REAUTH",
        Unavailable = "TOKEN_UNAVAILABLE",
        WaitTimeout = "TOKEN_WAIT_TIMEOUT",
    }
}

/// A refusal the box (`res.error`) and the socket route (`{ code, message }`) get verbatim. Never names a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTokenError {
    /// 400, 403, 404, 409, 503 or 504.
    pub status: i64,
    pub code: AgentTokenErrorCode,
    pub message: String,
}
impl AgentTokenError {
    pub fn new(status: i64, code: AgentTokenErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for AgentTokenError {
    fn name(&self) -> Cow<'static, str> {
        "AgentTokenError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// A request after [`parse_token_request`]: `min_valid_seconds` defaulted. Not `Debug`: it can hold a token.
#[derive(Clone, PartialEq)]
pub struct ParsedTokenRequest {
    pub box_id: String,
    pub agent: BoxAgentId,
    pub account_id: String,
    pub min_valid_seconds: f64,
    pub rejected_access_token: Option<String>,
}
impl From<ParsedTokenRequest> for AgentTokenRequest {
    /// The request to hand to `AgentTokenBroker::get_token`.
    fn from(request: ParsedTokenRequest) -> Self {
        Self {
            box_id: request.box_id,
            agent: request.agent,
            account_id: request.account_id,
            min_valid_seconds: Some(request.min_valid_seconds),
            rejected_access_token: request.rejected_access_token,
        }
    }
}

/// Runtime check of a request from a box or the socket route (both untrusted shapes). An absent key is TS's `undefined`; `Null` for
/// `raw` stands for no body. The broker checks a typed request's values again with it.
pub fn parse_token_request(raw: &Value) -> std::result::Result<ParsedTokenRequest, AgentTokenError> {
    todo!()
}

/// What the broker reads of an account record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenBrokerAccount {
    pub id: String,
    pub agent: String,
}

/// The slice of `AgentAccountsService` the broker uses.
pub trait TokenBrokerAccounts {
    fn get_record(&self, id: &str) -> Option<TokenBrokerAccount>;
    fn home_path(&self, agent: &str, id: &str) -> String;
    /// Starts now, and finishes whether or not the promise is awaited.
    fn refresh_now(&self, agent: BoxAgentId, id: &str, options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>>;
}

/// The account service names the agents with its own enum of the same strings.
pub(crate) const fn managed_agent(agent: BoxAgentId) -> ManagedAgent {
    match agent {
        BoxAgentId::Claude => ManagedAgent::Claude,
        BoxAgentId::Codex => ManagedAgent::Codex,
        BoxAgentId::Grok => ManagedAgent::Grok,
    }
}

impl TokenBrokerAccounts for AgentAccountsService {
    fn get_record(&self, id: &str) -> Option<TokenBrokerAccount> {
        AgentAccountsService::get_record(self, id).map(|record| TokenBrokerAccount { id: record.id, agent: record.agent.to_string() })
    }
    fn home_path(&self, agent: &str, id: &str) -> String {
        AgentAccountsService::home_path(self, agent, id)
    }
    fn refresh_now(&self, agent: BoxAgentId, id: &str, options: RefreshNowOptions) -> Promise<Result<AccountRefreshOutcome>> {
        AgentAccountsService::refresh_now(self, managed_agent(agent), id, options)
    }
}

/// A session as the router lists it (`SessionSummary` has these fields).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenBrokerSession {
    pub id: String,
    pub project_path: String,
    pub account_id: Option<String>,
}

/// What [`create_agent_token_broker`] takes.
#[derive(Clone)]
pub struct AgentTokenBrokerDeps {
    pub accounts: Rc<dyn TokenBrokerAccounts>,
    /// TS `Pick<BoxRegistry, "get" | "locate">`: the broker calls nothing else.
    pub registry: Rc<dyn BoxRegistry>,
    /// Every session (PTY and chat), for the "a launch in this box uses the account" check.
    pub sessions: Rc<dyn Fn() -> Vec<TokenBrokerSession>>,
    /// `ChatAwareSessionManager::host_local_account_ids`: accounts whose CLI on this host refreshes them.
    pub host_local_account_ids: Rc<dyn Fn() -> IndexSet<String>>,
    /// Calls the listener when a session is created, updated, exits or closes (the holder set may have changed), until `off()`.
    pub on_sessions_changed: Rc<dyn Fn(Rc<dyn Fn()>) -> Subscription>,
    pub files: Rc<dyn CredentialFiles>,
    /// `(box_id, account_id)`: whether an active lend gives this box the account (`boxes/lends`).
    pub is_account_lent: Rc<dyn Fn(&str, &str) -> bool>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// Whether one of the box's own launches uses the account: a session in its project, or its owning chat. Of the box it reads `id`,
/// `purpose` and `thread_id`; of the registry only `locate`.
pub fn box_uses_account(box_: &StoredBox, account_id: &str, sessions: &[TokenBrokerSession], registry: &dyn BoxRegistry) -> bool {
    todo!()
}

/// The broker over `deps`. Its refusals are [`AgentTokenError`]s.
pub fn create_agent_token_broker(deps: AgentTokenBrokerDeps) -> Rc<dyn AgentTokenBroker> {
    todo!()
}
