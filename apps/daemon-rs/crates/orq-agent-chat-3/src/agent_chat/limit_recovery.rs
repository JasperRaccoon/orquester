//! Port of apps/daemon/src/agent-chat/limit-recovery.ts
//!
//! Usage-limit recovery for interactive chats (`usage_limit.rs` of the agent-chat API).
//!
//! The host reports each thread's CURRENT usage limit on its summary (`usage_limit_notice_of`); the summary poll hands every change here
//! ([`ChatLimitRecovery::on_notice`]). For a chat that hit its limit this service:
//!
//! 1. **records** the limit on the tab record (`SessionSummary.usage_limit`, persisted in `sessions.json`): the reset (the provider's stamp,
//!    else the reset of the account's burnt window in the usage snapshot, else none), the account and the turn; and cools the account down in
//!    the workflows' shared cooldown store (`build_cooldown`), so workflows and chats agree about which accounts are spent;
//! 2. **arms** the automatic resume when the reset is known and the setting (`autoResumeLimitedChats`) is on: at the reset plus
//!    `USAGE_LIMIT_RESUME_MARGIN_MS` it sends `USAGE_LIMIT_CONTINUE_MESSAGE` through the chat's own `/turn` route, under the idempotent command
//!    id `limit-resume:<sessionId>:<turn>:<resetAt>` (the host's receipts make a re-post after a crash a no-op). A limit with no known reset,
//!    or one already past when it is first seen, is never resumed on its own;
//! 3. with the opt-in `switchAccountOnUsageLimit`, **fails over**: the chat moves to the best other account of its family that is not cooling
//!    down (the workflows' `select_account`) through the ordinary account route, and goes on with the workflows' continue message. With every
//!    account cooling down it falls back to the automatic resume, woken at the earliest reset of any of them. Never for an agent without
//!    managed accounts (OpenCode).
//!
//! A chat stopped on the provider's capacity (`kind: "overloaded"`: Codex "Selected model is at capacity", Claude's 529) is no account's
//! fault: no cooldown, no account switch. It is retried on the same schedule machinery, `OVERLOAD_RETRY_BASE_MS` after the failure, doubling
//! for each retry that met the error again (up to `OVERLOAD_RETRY_MAX_MS`); `reset_at` is then the retry's time. A Codex goal the failure
//! blocked is set going again with `/goal resume` instead of the continue message.
//!
//! A resume is skipped, and the schedule disarmed, when the chat was closed, the user wrote to it (the notice clears), it is busy, or it waits
//! on an approval or a question. A parked turn (the Claude SDK holds a turn on a rejected window instead of failing it) is interrupted first,
//! and the resume waits for it to settle on the bus, never on a sleep.
//!
//! Every side effect goes through `DaemonApi` (the daemon's own routes, in process), so each one is gated, receipted and broadcast exactly as
//! the GUI's. What the service is about to do is persisted on the tab record BEFORE it does it (`ChatUsageLimitState.action`); a daemon
//! restart in between re-runs it under the same command ids. Timers are only the scheduled wake: [`ChatLimitRecovery::start`] rebuilds them
//! from the persisted state, and a reset that passed while the daemon was down resumes at once. Workflow-owned chats are left to the workflow
//! engine's own failover.
use super::chat_sessions::ChatSessionManager;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatErrorCode, ChatLimitFailover, ChatUsageLimitState, ThreadUsageLimitNotice, UsageLimitActionResponse,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, ClockTimer, CooldownStore, UsageReader};
use rt::console::Logger;
use rt::events::Subscription;
use rt::promise::Promise;
use rt::{ErrorClass, LocalBoxFuture, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A limit row older than this with no known reset is history (a chat that stopped long ago), not a limit to act on.
pub const STALE_LIMIT_MS: i64 = 6 * 60 * 60_000;
/// A provider reset further out than this is not believed (the cooldown store's own bound).
const MAX_RESET_AHEAD_MS: i64 = 8 * 24 * 60 * 60_000;
/// A resume the host could not take (restarting, daemon API not bound yet) is tried again after this.
const DEFAULT_RETRY_MS: i64 = 60_000;
/// How long an interrupted parked turn may take to settle before the resume gives up.
const DEFAULT_SETTLE_TIMEOUT_MS: i64 = 60_000;
/// A resume or switch that went out but whose limit the host still reports after this long (its message never showed up) stops holding the
/// banner's actions, so the user can act again.
const RESUMING_STUCK_MS: i64 = 2 * 60_000;
/// An overload met again within this long of the last retry continues its streak (the next wait doubles).
const OVERLOAD_STREAK_MS: i64 = 10 * 60_000;
/// What the retry sends into a chat whose Codex goal the overload blocked.
const GOAL_RESUME_COMMAND: &str = "/goal resume";
/// The longest command id this service mints (the routes refuse past 200).
const MAX_COMMAND_ID: usize = 160;
const BOX_ACCOUNT_REFUSAL: &str =
    "This chat has a VM that does not use that account yet, so it did not move there by itself. Switch to it yourself, or wait for the reset.";

/// A refusal the routes map onto the §6.2 envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageLimitError {
    pub message: String,
    pub code: AgentChatErrorCode,
}
impl UsageLimitError {
    pub fn new(message: impl Into<String>, code: AgentChatErrorCode) -> Self {
        Self { message: message.into(), code }
    }
}
impl ErrorClass for UsageLimitError {
    fn name(&self) -> Cow<'static, str> {
        "UsageLimitError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The tab records the service reads and writes ([`ChatSessionManager`]).
pub trait LimitRecoveryChat {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self) -> Vec<SessionSummary>;
    fn usage_limit_of(&self, id: &str) -> Option<ChatUsageLimitState>;
    fn set_usage_limit(&self, id: &str, state: Option<ChatUsageLimitState>);
    fn limit_failover_of(&self, id: &str) -> Option<ChatLimitFailover>;
    fn set_limit_failover(&self, id: &str, failover: Option<ChatLimitFailover>);
    /// Only `closed` is listened to.
    fn lifecycle(&self) -> &SessionLifecycle;
}
impl LimitRecoveryChat for ChatSessionManager {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ChatSessionManager::get(self, id)
    }
    fn list(&self) -> Vec<SessionSummary> {
        ChatSessionManager::list(self, None)
    }
    fn usage_limit_of(&self, id: &str) -> Option<ChatUsageLimitState> {
        ChatSessionManager::usage_limit_of(self, id)
    }
    fn set_usage_limit(&self, id: &str, state: Option<ChatUsageLimitState>) {
        ChatSessionManager::set_usage_limit(self, id, state);
    }
    fn limit_failover_of(&self, id: &str) -> Option<ChatLimitFailover> {
        ChatSessionManager::limit_failover_of(self, id)
    }
    fn set_limit_failover(&self, id: &str, failover: Option<ChatLimitFailover>) {
        ChatSessionManager::set_limit_failover(self, id, failover);
    }
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
}

/// The two settings (`AgentPrefs.auto_resume_limited_chats`, `.switch_account_on_usage_limit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitRecoveryPrefs {
    pub auto_resume: bool,
    pub switch_account: bool,
}

/// The constructor argument of [`ChatLimitRecovery`].
#[derive(Clone)]
pub struct LimitRecoveryOptions {
    pub chat: Rc<dyn LimitRecoveryChat>,
    /// The workflows' shared cooldown store (`create_cooldown_store` over `workflow-state.json`).
    pub cooldowns: Rc<dyn CooldownStore>,
    /// The usage service's cached reading (no I/O).
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    /// The settings as they are now (`app.json`), read at every decision.
    pub prefs: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<LimitRecoveryPrefs>>>,
    /// A registry entry's chat adapter, or `None`.
    pub adapter_of: Rc<dyn Fn(&str) -> Option<AgentAdapterId>>,
    pub clock: Rc<dyn Clock>,
    /// `warn` and `error` are used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// 60 s when `None`.
    pub retry_ms: Option<i64>,
    /// 60 s when `None`.
    pub settle_timeout_ms: Option<i64>,
}

/// The limit `state` records is the one `notice` reports: the same turn, else the same row.
pub fn same_limit(state: &ChatUsageLimitState, notice: &ThreadUsageLimitNotice) -> bool {
    if state.turn_id.is_some() && notice.turn_id.is_some() {
        return state.turn_id == notice.turn_id;
    }
    state.notice_id == notice.activity_id
}

/// A command id of at most 160 characters: the identity itself, or its hash when too long.
pub fn limit_command_id(prefix: &str, session_id: &str, parts: &[&str]) -> String {
    todo!()
}

/// The automatic overload retries sent in a row and when the last went out (pacing only).
#[derive(Clone, Copy)]
struct OverloadStreak {
    count: i64,
    sent_at: i64,
}

/// The argument of [`ChatLimitRecovery::switch_and_continue`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwitchAndContinueInput {
    pub command_id: String,
    /// The best other account of the family when `None` or blank.
    pub account_id: Option<String>,
}

/// The recovery service. The four banner actions answer a [`Promise`]: they are queued in the chat's lane at the call and finish whether or
/// not anyone awaits them; a refusal is a [`UsageLimitError`].
pub struct ChatLimitRecovery {
    opts: LimitRecoveryOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// Told apart by their number (TS compares the timer objects).
    timers: RefCell<IndexMap<String, (u64, ClockTimer)>>,
    next_timer: Cell<u64>,
    /// One lane per chat: every decision about a chat runs in it, one after another. The value is its tail.
    lanes: RefCell<IndexMap<String, Promise<()>>>,
    /// Chats whose persisted action must be re-run once the daemon's API is bound.
    owed: RefCell<IndexSet<String>>,
    overload_streaks: RefCell<IndexMap<String, OverloadStreak>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
    on_closed: RefCell<Option<Subscription>>,
}
impl ChatLimitRecovery {
    pub fn new(opts: LimitRecoveryOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            timers: RefCell::default(),
            next_timer: Cell::default(),
            lanes: RefCell::default(),
            owed: RefCell::default(),
            overload_streaks: RefCell::default(),
            started: Cell::default(),
            stopped: Cell::default(),
            on_closed: RefCell::default(),
        })
    }

    /// Boot, once the tab records are loaded: re-arm every persisted schedule (a reset that passed while the daemon was down fires at once)
    /// and remember every action that was in flight.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }

    /// Bind the daemon's own API (built after the services, on the unix app): owed actions run now, and every schedule is set again, so one
    /// that came due before the API existed fires at once.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    pub fn stop(&self) {
        todo!()
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// The summary poll's report of a chat's current usage limit (`None`: none).
    pub fn on_notice(self: &Rc<Self>, id: &str, notice: Option<ThreadUsageLimitNotice>) {
        todo!()
    }

    /// Arm (`armed: true`) or cancel the automatic resume: the banner's toggle.
    pub fn set_auto_resume(self: &Rc<Self>, id: &str, armed: bool) -> Promise<Result<UsageLimitActionResponse>> {
        todo!()
    }

    /// "Resume now": send the continue message at once, whatever the reset.
    pub fn resume_now(self: &Rc<Self>, id: &str, command_id: &str) -> Promise<Result<UsageLimitActionResponse>> {
        todo!()
    }

    /// "Switch account & continue": the given account, else the best other one of the family.
    pub fn switch_and_continue(self: &Rc<Self>, id: &str, input: SwitchAndContinueInput) -> Promise<Result<UsageLimitActionResponse>> {
        todo!()
    }

    /// Clear the "switched account" notice.
    pub fn dismiss_failover(self: &Rc<Self>, id: &str) -> Promise<Result<UsageLimitActionResponse>> {
        todo!()
    }

    /// The settings changed (`PUT /api/config/app`): turning the automatic resume off disarms every armed chat; turning it on arms every chat
    /// whose reset is still ahead and whose resume the user did not cancel.
    pub fn prefs_changed(self: &Rc<Self>, prefs: LimitRecoveryPrefs) {
        todo!()
    }
}

/// The options of [`wait_for_chat`].
#[derive(Clone)]
pub struct WaitForChatOptions {
    /// `chat.get(id)`: the tab record as it is now.
    pub get: Rc<dyn Fn(&str) -> Option<SessionSummary>>,
    pub clock: Rc<dyn Clock>,
    pub timeout_ms: i64,
}

/// Resolve once `ready` holds for the chat's tab record, checked now and again on each of its `sessions` events on the bus (never a sleep or a
/// poll); false when the tab goes away, or when `ready` still fails at `timeout_ms`. Limit recovery's settle wait, and the busy account
/// switch's. It watches from the call on, awaited or not.
pub fn wait_for_chat(api: &dyn DaemonApi, opts: WaitForChatOptions, id: &str, ready: impl Fn(&SessionSummary) -> bool + 'static) -> Promise<bool> {
    todo!()
}
