//! Port of apps/daemon/src/boxes/broker/broker.ts
//!
//! The agent token broker: a box CLI gets the current ACCESS token of the managed account it was launched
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
//!    process rewrote, re-reading it before spending their own refresh token (`select_held_accounts_to_refresh`), so the daemon
//!    refreshes directly while the token has more than [`HELD_REFRESH_FLOOR_MS`] left: each CLI refreshes on its own only inside the
//!    last 5 minutes, so the two never post the same refresh token. Below the floor a token with over 5 minutes left that is not the
//!    rejected one is returned; with none, the daemon refreshes anyway (the box fails without a renewal, and a CLI racing it adopts
//!    the file it writes). A Claude CLI holding its refresh lock is renewing right now: no daemon refresh then, and with no usable
//!    token the request waits (the credential file is watched for the CLI's rewrite; the lock for its release or going stale, and the
//!    holder set for the session ending, after which the daemon refreshes) until the request's signal ends the wait.
//!
//! `AgentTokenBroker::get_lent_token` is the same loop with its own step 1: the account is lent to the box
//! (`is_account_lent`) rather than used by a launch in it. Only the host-side lend keeper calls it, and it takes no rejected token, so
//! nothing on a box can get a lent account's token or force its renewal: `token.get` stays on `get_token`'s authorization.
//!
//! The per-CLI facts were checked live. Nothing here logs
//! a token; errors name codes and accounts only.
use super::credentials::{CredentialFiles, credential_path, grant_from_credentials};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxLendAgent, SYSTEM_ACCOUNT_ID};
use orq_boxes_1::boxes::contracts::{AgentTokenBroker, AgentTokenGrant, AgentTokenRequest, BoxAgentId, BoxRegistry, LentTokenRequest, ProjectLocation};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::agent_account_paths::AgentAccountError;
use orq_root_4::agent_account_refresh::{CLAUDE_REFRESH_LOCK_STALE_MS, HELD_REFRESH_FLOOR_MS, claude_refresh_lock_paths};
use orq_root_4::agent_accounts::{AccountRefreshOutcome, AgentAccountsService, ManagedAgent, RefreshNowOptions};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::time::set_timeout;
use rt::{Deferred, ErrorClass, Promise, Result, json, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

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
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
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
    let invalid = |message: &str| AgentTokenError::new(400, AgentTokenErrorCode::InvalidRequest, message);
    if !raw.is_object() && !raw.is_array() {
        return Err(invalid("The token request must be an object."));
    }
    let text = |key: &str| raw.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
    let box_id = text("boxId").ok_or_else(|| invalid("boxId is required."))?;
    let agent = raw.get("agent").and_then(BoxAgentId::from_value).ok_or_else(|| invalid("agent must be claude, codex or grok."))?;
    let account_id = text("accountId").ok_or_else(|| invalid("accountId is required."))?;
    let min_valid_seconds = match raw.get("minValidSeconds") {
        None => DEFAULT_MIN_VALID_SECONDS as f64,
        Some(value) => json::num(value)
            .filter(|seconds| (0.0..=MAX_MIN_VALID_SECONDS as f64).contains(seconds))
            .ok_or_else(|| invalid(&format!("minValidSeconds must be between 0 and {MAX_MIN_VALID_SECONDS}.")))?,
    };
    let rejected_access_token = match raw.get("rejectedAccessToken") {
        None => None,
        Some(_) => Some(
            text("rejectedAccessToken")
                .filter(|token| str16::len(token) <= MAX_REJECTED_TOKEN_LENGTH)
                .ok_or_else(|| invalid("rejectedAccessToken must be a non-empty token."))?
                .to_owned(),
        ),
    };
    Ok(ParsedTokenRequest { box_id: box_id.to_owned(), agent, account_id: account_id.to_owned(), min_valid_seconds, rejected_access_token })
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
    for session in sessions {
        if session.account_id.as_deref() != Some(account_id) {
            continue;
        }
        if box_.purpose == "project" {
            if let ProjectLocation::Box { box_id, .. } = registry.locate(&session.project_path)
                && box_id == box_.id
            {
                return true;
            }
        } else if box_.purpose == "temporary" && matches!(&box_.thread_id, Some(Some(thread_id)) if *thread_id == session.id) {
            return true;
        }
    }
    false
}

/// A wake-up that cannot be missed: `arm()` before reading state, `wait()` after deciding to wait; a `fire()` in between makes
/// `wait()` return at once.
#[derive(Default)]
struct ChangeLatch {
    fired: Cell<bool>,
    wake: RefCell<Option<Deferred<Result<()>>>>,
}
impl ChangeLatch {
    fn fire(&self) {
        self.fired.set(true);
        let wake = self.wake.take();
        if let Some(wake) = wake {
            wake.resolve(Ok(()));
        }
    }

    fn arm(&self) {
        self.fired.set(false);
    }

    /// Fails with the signal's reason once it aborts.
    async fn wait(&self, signal: &AbortSignal) -> Result<()> {
        if self.fired.get() {
            return Ok(());
        }
        signal.throw_if_aborted()?;
        let wake = Deferred::new();
        self.wake.replace(Some(wake.clone()));
        let woken = wake.promise();
        let listener = signal.on_abort(move |reason| {
            wake.reject(reason.clone());
        });
        let result = woken.await;
        signal.off(listener);
        self.wake.take();
        result
    }
}

fn refusal<T>(status: i64, code: AgentTokenErrorCode, message: &str) -> Result<T> {
    Err(AgentTokenError::new(status, code, message).into())
}

fn wait_timeout<T>() -> Result<T> {
    refusal(
        504,
        AgentTokenErrorCode::WaitTimeout,
        "Timed out waiting for a fresh login token: a chat on this host is using the account and has not renewed its login yet.",
    )
}

/// The token this broker's last refresh of an account produced, and when (the cooldown).
struct LastRefresh {
    at: i64,
    access_token: String,
}

struct Broker {
    deps: AgentTokenBrokerDeps,
    /// Account id → the refresh this broker started for it; concurrent requests share it.
    refreshing: RefCell<IndexMap<String, Promise<Result<AccountRefreshOutcome>>>>,
    last_refresh: RefCell<IndexMap<String, LastRefresh>>,
}
impl Broker {
    fn now(&self) -> i64 {
        self.deps.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    /// `expires_at - now`. The file says when: a time far out of range must not overflow.
    fn life_left(&self, expires_at: i64) -> i64 {
        expires_at.saturating_sub(self.now())
    }

    fn refresh_once(self: &Rc<Self>, agent: BoxAgentId, account_id: &str, allow_held: bool) -> Promise<Result<AccountRefreshOutcome>> {
        let in_flight = self.refreshing.borrow().get(account_id).cloned();
        if let Some(in_flight) = in_flight {
            return in_flight;
        }
        let refresh = self.deps.accounts.refresh_now(agent, account_id, RefreshNowOptions { allow_held });
        // In the map before its end can take it out again: a refresh may already be settled here.
        let done = Deferred::new();
        let run = done.promise();
        self.refreshing.borrow_mut().insert(account_id.to_owned(), run.clone());
        let (broker, account_id) = (self.clone(), account_id.to_owned());
        rt::spawn(async move {
            let outcome = refresh.await;
            broker.refreshing.borrow_mut().shift_remove(&account_id);
            done.resolve(outcome);
        })
        .detach();
        run
    }

    /// Whether `grant` is handed out as is because it IS the token this broker refreshed moments ago (a token someone else wrote
    /// since follows the usual rules).
    fn in_cooldown(&self, account_id: &str, grant: &AgentTokenGrant) -> bool {
        let refreshed_at = self.last_refresh.borrow().get(account_id).filter(|last| last.access_token == grant.access_token).map(|last| last.at);
        if refreshed_at.is_none_or(|at| self.now() - at >= REFRESH_COOLDOWN_MS) {
            return false;
        }
        grant.expires_at.is_none_or(|at| self.life_left(at) > COOLDOWN_MIN_LIFE_MS)
    }

    /// What every request must pass: a managed account of that agent, for an active box. Answers the box.
    fn authorize_account(&self, request: &ParsedTokenRequest) -> Result<Rc<StoredBox>> {
        if request.account_id == SYSTEM_ACCOUNT_ID {
            return refusal(403, AgentTokenErrorCode::Forbidden, "Box chats use managed accounts only; the System account's logins stay on this host.");
        }
        let Some(box_) = self.deps.registry.get(&request.box_id).filter(|box_| !GONE_STATES.contains(&box_.state.as_str())) else {
            return refusal(403, AgentTokenErrorCode::Forbidden, "This box is not active.");
        };
        let Some(account) = self.deps.accounts.get_record(&request.account_id) else {
            return refusal(404, AgentTokenErrorCode::AccountNotFound, "That agent account no longer exists.");
        };
        if account.agent != request.agent.as_str() {
            return refusal(403, AgentTokenErrorCode::Forbidden, &format!("That account is not a {} account.", request.agent));
        }
        Ok(box_)
    }

    async fn read_grant(&self, agent: BoxAgentId, path: &str) -> Result<Option<AgentTokenGrant>> {
        Ok(self.deps.files.read(path).await?.and_then(|text| grant_from_credentials(agent, &text)))
    }

    /// Milliseconds until the refresh lock a Claude CLI holds goes stale; 0 when none is held. While it is held the CLI is refreshing.
    async fn refresh_lock_left(&self, lock_paths: &[String]) -> i64 {
        if lock_paths.is_empty() {
            return 0;
        }
        self.deps.files.age_of_newest(lock_paths).await.map_or(0, |age| (CLAUDE_REFRESH_LOCK_STALE_MS - age).max(0))
    }

    /// Steps 2 to 4, for a request already authorized. Runs to its end whether or not the caller still waits.
    fn issue(self: &Rc<Self>, request: ParsedTokenRequest, signal: AbortSignal) -> Promise<Result<AgentTokenGrant>> {
        let broker = self.clone();
        rt::spawn(async move {
            let ParsedTokenRequest { agent, account_id, .. } = &request;
            let home = broker.deps.accounts.home_path(agent.as_str(), account_id);
            if let Err(error) = broker.deps.files.assert_owned_home(*agent, account_id, &home).await {
                if error.is::<AgentAccountError>() {
                    return refusal(503, AgentTokenErrorCode::Unavailable, "That account's login files are missing or not where Orquester keeps them.");
                }
                return Err(error);
            }
            let path = credential_path(&home, *agent);
            let lock_paths = if *agent == BoxAgentId::Claude { claude_refresh_lock_paths(&home) } else { Vec::new() };

            // Subscribed before the first read, so a rewrite, a released lock or a session ending between a read and the wait
            // still wakes it.
            let change = Rc::new(ChangeLatch::default());
            let fire = || {
                let change = change.clone();
                Rc::new(move || change.fire()) as Rc<dyn Fn()>
            };
            let watches: Vec<_> = std::iter::once(&path).chain(&lock_paths).map(|watched| broker.deps.files.watch(watched, fire())).collect();
            let sessions = (broker.deps.on_sessions_changed)(fire());
            let result = broker.issue_loop(&request, &signal, &path, &lock_paths, &change).await;
            for watch in watches {
                watch.off();
            }
            sessions.off();
            result
        })
    }

    async fn issue_loop(
        self: &Rc<Self>,
        request: &ParsedTokenRequest,
        signal: &AbortSignal,
        path: &str,
        lock_paths: &[String],
        change: &Rc<ChangeLatch>,
    ) -> Result<AgentTokenGrant> {
        let ParsedTokenRequest { agent, account_id, .. } = request;
        let min_valid_ms = request.min_valid_seconds * 1000.0;
        let rejected = |grant: &AgentTokenGrant| Some(&grant.access_token) == request.rejected_access_token.as_ref();
        // The fallback when no renewal can happen: a token the provider has not refused, with some life left.
        let still_usable = |grant: &AgentTokenGrant| !rejected(grant) && grant.expires_at.is_none_or(|at| self.life_left(at) > COOLDOWN_MIN_LIFE_MS);
        loop {
            if signal.aborted() {
                return wait_timeout();
            }
            change.arm();
            let grant = self.read_grant(*agent, path).await?;
            let held = (self.deps.host_local_account_ids)().contains(account_id);
            if let Some(grant) = &grant {
                // The token the CLI was refused with is never handed out again: it is renewed below, or awaited from a holder's
                // CLI, like one that ran out. An unknown expiry cannot be judged: a holder's CLI owns it; otherwise refresh once.
                if !rejected(grant) && grant.expires_at.map_or(held, |at| self.life_left(at) as f64 >= min_valid_ms) {
                    return Ok(grant.clone());
                }
                // Refreshed moments ago: that token is the answer, not another refresh.
                if self.in_cooldown(account_id, grant) {
                    return Ok(grant.clone());
                }
            }
            // Step 4: while a host-local session holds the account and the box can still use the current token, only above the
            // floor; and never while a Claude CLI holds its refresh lock.
            let left_to_holder = held
                && grant
                    .as_ref()
                    .is_some_and(|grant| still_usable(grant) && grant.expires_at.is_none_or(|at| self.life_left(at) <= HELD_REFRESH_FLOOR_MS));
            let lock_left = if held && !left_to_holder { self.refresh_lock_left(lock_paths).await } else { 0 };
            if !left_to_holder && lock_left == 0 {
                let outcome = self.refresh_once(*agent, account_id, held).await?;
                match outcome {
                    AccountRefreshOutcome::Refreshed => {
                        let fresh = self.read_grant(*agent, path).await?;
                        if let Some(fresh) = fresh.filter(|fresh| fresh.expires_at.is_none_or(|at| at > self.now())) {
                            let last = LastRefresh { at: self.now(), access_token: fresh.access_token.clone() };
                            self.last_refresh.borrow_mut().insert(account_id.clone(), last);
                            return Ok(fresh);
                        }
                        return refusal(503, AgentTokenErrorCode::Unavailable, "The account was refreshed but its new login could not be read.");
                    }
                    AccountRefreshOutcome::InvalidGrant => {
                        return refusal(
                            409,
                            AgentTokenErrorCode::NeedsReauth,
                            "This account's login has expired. Sign in to it again in Settings → Agent accounts.",
                        );
                    }
                    // No renewal now (no refresh token, or the sign-in service is unreachable): a token that still works beats a
                    // refusal: the box runs until it really runs out, as a host CLI with the same file would. A rejected one never
                    // comes back this way.
                    AccountRefreshOutcome::Unavailable | AccountRefreshOutcome::Failed => {
                        if let Some(grant) = grant.filter(still_usable) {
                            return Ok(grant);
                        }
                        return refusal(
                            503,
                            AgentTokenErrorCode::Unavailable,
                            if outcome == AccountRefreshOutcome::Unavailable {
                                "This account has no login Orquester can renew. Sign in to it again in Settings → Agent accounts."
                            } else {
                                "Could not reach the sign-in service to renew this account's login. Try again in a moment."
                            },
                        );
                    }
                    // A host-local session took the account meanwhile; its CLI refreshes: wait for it.
                    AccountRefreshOutcome::Held => {}
                }
            }
            // Below the floor the holder's CLI may be renewing: a token that still works beats a wait the box gives up on. The box
            // asks again when it is refused.
            if let Some(grant) = grant.filter(still_usable) {
                return Ok(grant);
            }
            // A crashed CLI never releases its lock: the wait ends when the lock goes stale, too.
            let stale = (lock_left > 0).then(|| {
                let change = change.clone();
                set_timeout(lock_left, move || change.fire())
            });
            let woken = change.wait(signal).await;
            if let Some(stale) = stale {
                stale.clear();
            }
            if woken.is_err() {
                return wait_timeout();
            }
        }
    }
}

/// The trait hands out `&self`; the loop needs the `Rc`.
struct SharedBroker(Rc<Broker>);
#[async_trait(?Send)]
impl AgentTokenBroker for SharedBroker {
    async fn get_token(&self, request: AgentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant> {
        let broker = &self.0;
        let request = parse_token_request(&json::to_value(&request))?;
        let box_ = broker.authorize_account(&request)?;
        if !box_uses_account(&box_, &request.account_id, &(broker.deps.sessions)(), &*broker.deps.registry) {
            return refusal(403, AgentTokenErrorCode::Forbidden, "No session in this box was launched with that account.");
        }
        broker.issue(request, signal).await
    }

    async fn get_lent_token(&self, request: LentTokenRequest, signal: AbortSignal) -> Result<AgentTokenGrant> {
        let broker = &self.0;
        // Its type has no refused token: one named by a caller never reaches the loop.
        let request = parse_token_request(&json::to_value(&request))?;
        broker.authorize_account(&request)?;
        if BoxLendAgent::parse(request.agent.as_str()).is_none() || !(broker.deps.is_account_lent)(&request.box_id, &request.account_id) {
            return refusal(403, AgentTokenErrorCode::Forbidden, "That account is not lent to this box.");
        }
        broker.issue(request, signal).await
    }
}

/// The broker over `deps`. Its refusals are [`AgentTokenError`]s.
pub fn create_agent_token_broker(deps: AgentTokenBrokerDeps) -> Rc<dyn AgentTokenBroker> {
    Rc::new(SharedBroker(Rc::new(Broker { deps, refreshing: RefCell::default(), last_refresh: RefCell::default() })))
}

#[cfg(test)]
#[path = "broker_test.rs"]
mod broker_test;
