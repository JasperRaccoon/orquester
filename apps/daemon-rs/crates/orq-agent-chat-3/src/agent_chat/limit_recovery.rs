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
use orq_agent_chat_1::agent_chat::lineage::accepts_message;
use orq_api_5::api_pkg::{AccountSelectionDecision, AgentAccount, AgentAccountsResponse, AgentFailureReason, SYSTEM_ACCOUNT_ID, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatCommandName, AgentChatErrorCode, AgentGoalStatus, ChatAutoResumeStatus, ChatLimitFailover, ChatUsageLimitAction,
    ChatUsageLimitActionKind, ChatUsageLimitSchedule, ChatUsageLimitState, OVERLOAD_RETRY_BASE_MS, OVERLOAD_RETRY_MAX_MS, TURN_NOT_IDLE, ThreadHeadQuery, ThreadHeadResponse,
    ThreadSessionStatus, ThreadUsageLimitNotice, TurnState, USAGE_LIMIT_CONTINUE_MESSAGE, USAGE_LIMIT_RESUME_MARGIN_MS, UsageLimitActionResponse,
    UsageLimitKind, agent_chat_command_path,
};
use orq_config_3::config_pkg::{AccountCooldownReason, AccountPolicy, AgentChainEntry};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonChatBox, DaemonChatBoxTarget, DaemonMethod, DaemonRequestOptions};
use orq_mcp_4::mcp::reads::{SendCommandName, SendCommandOptions, read_thread_head, send_command};
use orq_root_1::keyed_queue::KeyedQueue;
use orq_root_6::sessions::SessionLifecycle;
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, ClockTimer, CooldownStore, UsageReader};
use orq_workflows_agent_1::workflows::agent::cooldowns::{CooldownInput, build_cooldown};
use orq_workflows_agent_1::workflows::agent::families::{account_family_of, cooldown_key, cooldown_subject};
use orq_workflows_agent_1::workflows::agent::prompt::continue_message;
use orq_workflows_agent_1::workflows::agent::select::{BurntWindowInput, SelectAccountInput, burnt_window_reset_at, format_duration, select_account};
use rt::console::{Logger, inspect_fields};
use rt::date::{self, Date};
use rt::events::Subscription;
use rt::promise::{Deferred, Promise};
use rt::{Error, ErrorClass, KeyOrder, LocalBoxFuture, Result, json, str16};
use serde_json::{Value, json};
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

/// A refusal the routes map onto the envelope.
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

/// What one attempt to post a turn came to.
enum PostOutcome {
    Sent,
    Busy,
    Unavailable,
    Refused(String),
}

/// Whose attempt [`ChatLimitRecovery::settle`] ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettleMode {
    User,
    AutoFailover,
    AutoResume,
}

/// The argument of [`ChatLimitRecovery::failover`].
struct FailoverInput {
    command_id: String,
    automatic: bool,
    /// The best other account (`pick`) when `None`.
    account_id: Option<String>,
}

/// Whether [`ChatLimitRecovery::failover`] switched, and the selection when it did not.
#[derive(Default)]
struct FailoverOutcome {
    switched: bool,
    decision: Option<AccountSelectionDecision>,
    reason: Option<String>,
}

/// The limit `state` records is the one `notice` reports: the same turn, else the same row.
pub fn same_limit(state: &ChatUsageLimitState, notice: &ThreadUsageLimitNotice) -> bool {
    if state.turn_id.is_some() && notice.turn_id.is_some() {
        return state.turn_id == notice.turn_id;
    }
    state.notice_id == notice.activity_id
}

/// A workflow run or the Knowledge Graph indexer drives this chat: its engine owns the failover, so the chat's own automatic
/// resume and account switch stay out of it.
fn engine_owned(tab: &SessionSummary) -> bool {
    tab.owner.is_some() || tab.lineage.as_ref().is_some_and(|lineage| lineage.workflow_owned)
}

fn is_busy(tab: &SessionSummary) -> bool {
    let turn = tab.latest_turn.as_ref().and_then(Option::as_ref).map(|turn| turn.state);
    matches!(turn, Some(TurnState::Running | TurnState::Pending))
        || matches!(tab.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting))
}

/// `accountId || SYSTEM_ACCOUNT_ID`.
fn or_system(account_id: &str) -> &str {
    if account_id.is_empty() { SYSTEM_ACCOUNT_ID } else { account_id }
}

/// The account key the chat runs on: a managed account's id, else the system login.
fn account_key_of(tab: &SessionSummary) -> &str {
    or_system(tab.account_id.as_deref().unwrap_or_default())
}

fn rejected(message: &str) -> UsageLimitError {
    UsageLimitError::new(message, AgentChatErrorCode::CommandRejected)
}

fn not_found() -> UsageLimitError {
    UsageLimitError::new("No chat session with that id.", AgentChatErrorCode::ThreadNotFound)
}

fn still_starting() -> UsageLimitError {
    UsageLimitError::new("The daemon is still starting. Try again in a moment.", AgentChatErrorCode::HostUnavailable)
}

const NO_OTHER_ACCOUNT: &str = "No other account of this agent is available right now: every one is cooling down or needs signing in.";

/// A command id of at most 160 characters: the identity itself, or its hash when too long.
pub fn limit_command_id(prefix: &str, session_id: &str, parts: &[&str]) -> String {
    let rest = parts.join(":");
    let plain = [prefix, session_id].into_iter().chain(parts.iter().copied()).collect::<Vec<_>>().join(":");
    if str16::len(&plain) <= MAX_COMMAND_ID {
        return plain;
    }
    let digest = rt::crypto::sha256_hex(rest);
    str16::slice(&format!("{prefix}:{session_id}:{}", &digest[..32]), 0, MAX_COMMAND_ID as i64).into_owned()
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
    /// One lane per chat: every decision about a chat runs in it, one after another.
    lanes: KeyedQueue,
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
            lanes: KeyedQueue::default(),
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
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        let this = self.clone();
        let closed = self.opts.chat.lifecycle().closed.on(move |closed| {
            this.forget(&closed.id);
            this.overload_streaks.borrow_mut().shift_remove(&closed.id);
        });
        *self.on_closed.borrow_mut() = Some(closed);
        for tab in self.opts.chat.list() {
            let Some(state) = self.opts.chat.usage_limit_of(&tab.id) else { continue };
            if state.auto_resume == ChatAutoResumeStatus::Armed {
                self.schedule(&tab.id, &state);
            } else if state.auto_resume == ChatAutoResumeStatus::Resuming && state.action.is_some() {
                self.owed.borrow_mut().insert(tab.id);
            }
        }
        if self.api().is_some() {
            self.pay_owed();
        }
    }

    /// Bind the daemon's own API (built after the services, on the unix app): owed actions run now, and every schedule is set again, so one
    /// that came due before the API existed fires at once.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        *self.api.borrow_mut() = Some(api);
        if !self.started.get() {
            return;
        }
        for tab in self.opts.chat.list() {
            if let Some(state) = self.opts.chat.usage_limit_of(&tab.id).filter(|state| state.auto_resume == ChatAutoResumeStatus::Armed) {
                self.schedule(&tab.id, &state);
            }
        }
        self.pay_owed();
    }

    pub fn stop(&self) {
        self.stopped.set(true);
        if let Some(closed) = self.on_closed.borrow_mut().take() {
            closed.off();
        }
        let timers = std::mem::take(&mut *self.timers.borrow_mut());
        for (_, timer) in timers.values() {
            timer.cancel();
        }
        self.owed.borrow_mut().clear();
    }

    /// Resolves once every decision queued so far has run (tests, shutdown).
    pub async fn idle(&self) {
        self.lanes.idle().await;
    }

    fn api(&self) -> Option<Rc<dyn DaemonApi>> {
        self.api.borrow().clone()
    }

    fn now_ms(&self) -> i64 {
        self.opts.clock.now().get_time() as i64
    }

    fn retry_ms(&self) -> i64 {
        self.opts.retry_ms.unwrap_or(DEFAULT_RETRY_MS)
    }

    fn warn(&self, line: &str, id: &str, field: &str, value: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(&format!("{line} {}", inspect_fields(&[("sessionId", id.into()), (field, value.into())])));
        }
    }

    fn error(&self, line: &str, id: &str, field: &str, value: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.error(&format!("{line} {}", inspect_fields(&[("sessionId", id.into()), (field, value.into())])));
        }
    }

    fn forget(&self, id: &str) {
        self.cancel_timer(id);
        self.owed.borrow_mut().shift_remove(id);
    }

    fn cancel_timer(&self, id: &str) {
        let timer = self.timers.borrow_mut().shift_remove(id);
        if let Some((_, timer)) = timer {
            timer.cancel();
        }
    }

    fn pay_owed(self: &Rc<Self>) {
        let owed = std::mem::take(&mut *self.owed.borrow_mut());
        for id in owed {
            let (this, chat) = (self.clone(), id.clone());
            self.lanes.run(&id, async move { this.pay(&chat).await }).detach();
        }
    }

    /// Runs the chat's persisted action again.
    async fn pay(self: &Rc<Self>, id: &str) {
        let (state, tab) = (self.opts.chat.usage_limit_of(id), self.opts.chat.get(id));
        let Some(mut before) = state.filter(|state| state.auto_resume == ChatAutoResumeStatus::Resuming && tab.is_some()) else { return };
        let Some(action) = before.action.take() else { return };
        let automatic = action.automatic == Some(true);
        // Back to the state before the action, which then runs again under its own command ids (the host's receipts answer a post that already
        // landed with its first receipt).
        ChatUsageLimitSchedule { auto_resume: before.auto_resume, resume_at: before.resume_at } = self.replaced_schedule(&before, &action).await;
        self.opts.chat.set_usage_limit(id, Some(before));
        let done = match (action.kind, action.account_id) {
            (ChatUsageLimitActionKind::Switch, Some(account_id)) => {
                self.failover(id, FailoverInput { command_id: action.command_id, automatic, account_id: Some(account_id) }).await.map(drop)
            }
            _ => self.resume(id, &action.command_id, automatic).await,
        };
        if let Err(error) = done {
            // A user's own action, cut short by a restart: nobody waits for its answer any more.
            self.warn("[limit-recovery] an action resumed after a restart failed", id, "error", error.message());
        }
    }

    /// The schedule `action` replaced. Without one on the record (an older one's), or when the reset was only named since, the setting decides
    /// for an automatic action, and a user's own arms nothing.
    async fn replaced_schedule(&self, state: &ChatUsageLimitState, action: &ChatUsageLimitAction) -> ChatUsageLimitSchedule {
        if let Some(replaced) = action.replaced.as_ref().filter(|replaced| replaced.auto_resume != ChatAutoResumeStatus::Unscheduled) {
            return standing_schedule(replaced.auto_resume, replaced.resume_at.as_deref(), state.reset_at.as_deref());
        }
        let Some(reset_at) = &state.reset_at else {
            return ChatUsageLimitSchedule { auto_resume: ChatAutoResumeStatus::Unscheduled, resume_at: None };
        };
        let armed = action.automatic == Some(true) && (self.opts.prefs)().await.is_ok_and(|prefs| prefs.auto_resume);
        ChatUsageLimitSchedule {
            auto_resume: if armed { ChatAutoResumeStatus::Armed } else { ChatAutoResumeStatus::Off },
            resume_at: resume_time(reset_at, state.kind).ok().filter(|_| armed),
        }
    }

    // Detection

    async fn apply_notice(self: &Rc<Self>, id: &str, notice: Option<ThreadUsageLimitNotice>) -> Result<()> {
        let Some(tab) = self.opts.chat.get(id).filter(|tab| !engine_owned(tab)) else { return Ok(()) };
        let current = self.opts.chat.usage_limit_of(id);
        let Some(notice) = notice else {
            // The chat spoke again (the user, a resume, a failover's continue): it is no longer limited.
            if current.is_some() {
                self.clear_limit(id);
            }
            return Ok(());
        };
        match current.filter(|current| same_limit(current, &notice)) {
            Some(current) => self.refresh(id, current, &notice).await,
            None => self.detect(id, &tab, &notice).await,
        }
    }

    fn clear_limit(&self, id: &str) {
        self.forget(id);
        self.opts.chat.set_usage_limit(id, None);
    }

    /// The same limit, seen again: its newest row, its parked state, a reset the provider only now named.
    async fn refresh(self: &Rc<Self>, id: &str, current: ChatUsageLimitState, notice: &ThreadUsageLimitNotice) -> Result<()> {
        let now = self.now_ms();
        let mut next = ChatUsageLimitState { notice_id: notice.activity_id.clone(), parked: notice.parked, ..current.clone() };
        let started = current.action.as_ref().and_then(|action| date::parse_ms(&action.started_at));
        if current.auto_resume == ChatAutoResumeStatus::Resuming && started.is_some_and(|started| now - started > RESUMING_STUCK_MS) {
            next.auto_resume = if current.reset_at.is_none() { ChatAutoResumeStatus::Unscheduled } else { ChatAutoResumeStatus::Off };
            next.resume_at = None;
            next.action = None;
        }
        let reset = future_reset(notice.resets_at.as_deref(), now);
        if let (None, Some(reset)) = (&current.reset_at, reset) {
            next.reset_at = Some(reset.clone());
            if current.auto_resume == ChatAutoResumeStatus::Unscheduled {
                let prefs = (self.opts.prefs)().await?;
                next.auto_resume = if prefs.auto_resume { ChatAutoResumeStatus::Armed } else { ChatAutoResumeStatus::Off };
                next.resume_at = if prefs.auto_resume { Some(resume_time(&reset, None)?) } else { None };
            }
        }
        self.opts.chat.set_usage_limit(id, Some(next.clone()));
        if next.auto_resume == ChatAutoResumeStatus::Armed && current.auto_resume != ChatAutoResumeStatus::Armed {
            self.schedule(id, &next);
        }
        Ok(())
    }

    async fn detect(self: &Rc<Self>, id: &str, tab: &SessionSummary, notice: &ThreadUsageLimitNotice) -> Result<()> {
        if notice.kind == Some(UsageLimitKind::Overloaded) {
            return self.detect_overload(id, tab, notice).await;
        }
        let at = self.opts.clock.now();
        let now = at.get_time() as i64;
        let usage_reset_at = account_family_of(&tab.ref_id).and_then(|family| {
            burnt_window_reset_at(BurntWindowInput {
                usage: &self.opts.usage.snapshot(),
                family: family.as_str(),
                account_id: account_key_of(tab),
                now: at,
            })
        });
        let future_at = future_reset(notice.resets_at.as_deref(), now).or_else(|| future_reset(usage_reset_at.as_deref(), now));
        let recent = date::parse_ms(&notice.at).is_some_and(|limited_at| now - limited_at <= STALE_LIMIT_MS);
        // A limit whose reset is already past, or that names none, and is old is history: the chat stopped on it long ago (or before this
        // build). It is not marked, and never resumed.
        if future_at.is_none() && !recent {
            if self.opts.chat.usage_limit_of(id).is_some() {
                self.clear_limit(id);
            }
            return Ok(());
        }
        self.cool_down(tab, notice, usage_reset_at.as_deref(), at).await;
        let prefs = (self.opts.prefs)().await?;
        self.forget(id);
        // A recent limit whose provider reset is already past keeps that stamp to show, but is never resumed on its own: an expired window
        // reported with a fresh failure must not start a loop.
        let past_at = if future_at.is_none() { past_reset(notice.resets_at.as_deref(), now) } else { None };
        let resume_at = match &future_at {
            Some(future_at) if prefs.auto_resume => Some(resume_time(future_at, None)?),
            _ => None,
        };
        let reset_at = future_at.or(past_at);
        let state = ChatUsageLimitState {
            notice_id: notice.activity_id.clone(),
            turn_id: notice.turn_id.clone(),
            detected_at: date::iso(now),
            limited_at: notice.at.clone(),
            account_id: tab.account_id.clone().unwrap_or_default(),
            parked: notice.parked,
            auto_resume: match (&reset_at, &resume_at) {
                (None, _) => ChatAutoResumeStatus::Unscheduled,
                (_, Some(_)) => ChatAutoResumeStatus::Armed,
                _ => ChatAutoResumeStatus::Off,
            },
            reset_at,
            resume_at,
            user_cancelled: false,
            message: Some(notice.message.clone()).filter(|message| !message.is_empty()),
            action: None,
            kind: None,
            key_order: KeyOrder::default(),
        };
        self.opts.chat.set_usage_limit(id, Some(state.clone()));

        // A busy account switch in flight (`busy_switch.rs`) is already moving the chat: no failover of its own on top of it.
        if prefs.switch_account && self.can_fail_over(tab) && tab.account_switch.as_ref().is_none_or(Option::is_none) {
            let command_id = limit_command_id("limit-switch", id, &[state.turn_id.as_deref().unwrap_or(&state.notice_id)]);
            let switched = match self.failover(id, FailoverInput { command_id, automatic: true, account_id: None }).await {
                Ok(switched) => switched,
                Err(error) => {
                    self.warn("[limit-recovery] the automatic account switch failed", id, "error", &error.to_string());
                    FailoverOutcome::default()
                }
            };
            if switched.switched {
                return Ok(());
            }
            // Every other account is cooling down too: wake at the earliest reset of any of them.
            let earliest = future_reset(switched.decision.and_then(|decision| decision.earliest_reset_at).as_deref(), now);
            if let (Some(after), Some(earliest)) = (self.opts.chat.usage_limit_of(id).filter(|_| prefs.auto_resume), earliest)
                && after.reset_at.as_deref().is_none_or(|reset_at| date::parse(&earliest) < date::parse(reset_at))
            {
                let resume_at = Some(resume_time(&earliest, None)?);
                self.opts.chat.set_usage_limit(id, Some(ChatUsageLimitState { auto_resume: ChatAutoResumeStatus::Armed, resume_at, ..after }));
            }
        }
        if let Some(scheduled) = self.opts.chat.usage_limit_of(id).filter(|state| state.auto_resume == ChatAutoResumeStatus::Armed) {
            self.schedule(id, &scheduled);
        }
        Ok(())
    }

    /// The provider had no capacity: retry after the streak's wait, counted from the failure (at once when that already passed: a daemon
    /// restart). Old history is not retried, as for a limit.
    async fn detect_overload(self: &Rc<Self>, id: &str, tab: &SessionSummary, notice: &ThreadUsageLimitNotice) -> Result<()> {
        let now = self.now_ms();
        let Some(limited_at) = date::parse_ms(&notice.at).filter(|limited_at| now - limited_at <= STALE_LIMIT_MS) else {
            if self.opts.chat.usage_limit_of(id).is_some() {
                self.clear_limit(id);
            }
            return Ok(());
        };
        let prefs = (self.opts.prefs)().await?;
        self.forget(id);
        let streak = self.overload_streaks.borrow().get(id).copied();
        let retries = streak.filter(|streak| now - streak.sent_at <= OVERLOAD_STREAK_MS).map_or(0, |streak| streak.count);
        let wait = OVERLOAD_RETRY_BASE_MS.saturating_mul(1 << retries.min(32)).min(OVERLOAD_RETRY_MAX_MS);
        let retry_at = date::iso((limited_at + wait).max(now));
        let state = ChatUsageLimitState {
            notice_id: notice.activity_id.clone(),
            turn_id: notice.turn_id.clone(),
            detected_at: date::iso(now),
            limited_at: notice.at.clone(),
            reset_at: Some(retry_at.clone()),
            account_id: tab.account_id.clone().unwrap_or_default(),
            parked: notice.parked,
            auto_resume: if prefs.auto_resume { ChatAutoResumeStatus::Armed } else { ChatAutoResumeStatus::Off },
            resume_at: prefs.auto_resume.then_some(retry_at),
            user_cancelled: false,
            message: Some(notice.message.clone()).filter(|message| !message.is_empty()),
            action: None,
            kind: Some(UsageLimitKind::Overloaded),
            key_order: KeyOrder::of(&[
                "noticeId", "turnId", "detectedAt", "limitedAt", "resetAt", "accountId", "parked", "autoResume", "resumeAt", "kind", "message",
            ]),
        };
        self.opts.chat.set_usage_limit(id, Some(state.clone()));
        if state.auto_resume == ChatAutoResumeStatus::Armed {
            self.schedule(id, &state);
        }
        Ok(())
    }

    /// Cool the account down in the shared store, as a workflow's failover does (`cool_down`).
    async fn cool_down(&self, tab: &SessionSummary, notice: &ThreadUsageLimitNotice, usage_reset_at: Option<&str>, now: Date) {
        let mut model = String::new();
        if account_family_of(&tab.ref_id).is_none() {
            // An accountless agent's cooldown is keyed by the provider that answered, read off the model.
            model = self.model_of(self.api(), &tab.id).await;
            if model.is_empty() {
                return;
            }
        }
        let subject = cooldown_subject(&tab.ref_id, &model, account_key_of(tab));
        let detail = str16::slice(&notice.message, 0, 500);
        let cooldown = build_cooldown(CooldownInput {
            resets_at: json::non_empty(notice.resets_at.as_deref()),
            usage_reset_at: json::non_empty(usage_reset_at),
            detail: Some(&detail),
            ..CooldownInput::new(now, AccountCooldownReason::UsageLimit)
        });
        if let Err(error) = self.opts.cooldowns.set(&subject.family, &subject.account, cooldown).await {
            self.warn("[limit-recovery] the account cooldown could not be saved", &tab.id, "error", &error.to_string());
        }
    }

    /// The thread's model, "" when it cannot be read.
    async fn model_of(&self, api: Option<Rc<dyn DaemonApi>>, id: &str) -> String {
        let Some(api) = api else { return String::new() };
        let head = read_thread_head(&*api, id, &ThreadHeadQuery::default()).await;
        head.map(|head| head.head.model_selection.model).unwrap_or_default()
    }

    // The schedule

    fn schedule(self: &Rc<Self>, id: &str, state: &ChatUsageLimitState) {
        self.cancel_timer(id);
        let Some(resume_at) = state.resume_at.as_deref().filter(|_| state.auto_resume == ChatAutoResumeStatus::Armed) else { return };
        let delay = date::parse_ms(resume_at).map_or(0, |due| (due - self.now_ms()).max(0));
        self.wake_in(id, delay, "[limit-recovery] the automatic resume failed", |this, id| Box::pin(async move { this.fire(&id).await }));
    }

    /// The chat's one timer, set to run `task` in its lane; a failure is logged as `failure`.
    fn wake_in(
        self: &Rc<Self>,
        id: &str,
        delay: i64,
        failure: &'static str,
        task: impl FnOnce(Rc<Self>, String) -> LocalBoxFuture<'static, Result<()>> + 'static,
    ) {
        self.cancel_timer(id);
        if self.stopped.get() {
            return;
        }
        let number = self.next_timer.get();
        self.next_timer.set(number + 1);
        let (this, chat) = (self.clone(), id.to_owned());
        let wake = move || {
            if this.timers.borrow().get(&chat).is_some_and(|(set, _)| *set == number) {
                this.timers.borrow_mut().shift_remove(&chat);
            }
            let (service, tab) = (this.clone(), chat.clone());
            let fired = async move {
                if let Err(error) = task(service.clone(), tab.clone()).await {
                    service.error(failure, &tab, "error", &error.to_string());
                }
            };
            this.lanes.run(&chat, fired).detach();
        };
        let timer = self.opts.clock.set_timeout(Box::new(wake), delay);
        self.timers.borrow_mut().insert(id.to_owned(), (number, timer));
    }

    /// Put the schedule back to `at` (an unavailable host, the daemon API not bound yet).
    fn retry_at(self: &Rc<Self>, id: &str, state: ChatUsageLimitState, at: i64) {
        let next = ChatUsageLimitState { auto_resume: ChatAutoResumeStatus::Armed, resume_at: Some(date::iso(at)), action: None, ..state };
        self.opts.chat.set_usage_limit(id, Some(next.clone()));
        self.schedule(id, &next);
    }

    /// No automatic resume any more: off when the reset is known, else unscheduled.
    fn disarm(&self, id: &str) {
        self.forget(id);
        let Some(state) = self.opts.chat.usage_limit_of(id) else { return };
        let auto_resume = if state.reset_at.is_none() { ChatAutoResumeStatus::Unscheduled } else { ChatAutoResumeStatus::Off };
        self.opts.chat.set_usage_limit(id, Some(ChatUsageLimitState { auto_resume, resume_at: None, action: None, ..state }));
    }

    /// The scheduled wake.
    async fn fire(self: &Rc<Self>, id: &str) -> Result<()> {
        let (state, tab) = (self.opts.chat.usage_limit_of(id), self.opts.chat.get(id));
        let (Some(state), Some(tab)) = (state.filter(|state| state.auto_resume == ChatAutoResumeStatus::Armed), tab) else { return Ok(()) };
        let Some(resume_at) = &state.resume_at else { return Ok(()) };
        let now = self.now_ms();
        let due = date::parse_ms(resume_at);
        // A timer clamped to the platform's limit (or fired a little early) waits on.
        if due.is_some_and(|due| due - now > 1_000) {
            self.schedule(id, &state);
            return Ok(());
        }
        // A busy account switch in flight (`busy_switch.rs`) fences the chat's turns: the resume waits for it instead of meeting the fence and
        // disarming.
        if tab.account_switch.as_ref().is_some_and(Option::is_some) {
            self.retry_at(id, state, now + self.retry_ms());
            return Ok(());
        }
        // The setting turning off disarms every schedule at once (`prefs_changed`): one still armed is either the setting's or the user's own
        // "Resume at reset", and goes out.
        let prefs = (self.opts.prefs)().await?;
        if self.api().is_none() {
            self.retry_at(id, state, now + self.retry_ms());
            return Ok(());
        }
        if tab.has_pending_approvals == Some(true) || tab.has_pending_user_input == Some(true) {
            self.disarm(id);
            return Ok(());
        }
        // `String(NaN)` when the stamp does not parse.
        let stamp = |ms: Option<i64>| ms.map_or_else(|| "NaN".to_owned(), |ms| ms.to_string());
        let turn = state.turn_id.as_deref().unwrap_or(&state.notice_id);
        let own_reset = state.reset_at.as_deref().and_then(date::parse_ms);
        let own_free = own_reset.is_some_and(|reset| reset <= now);
        if !own_free && state.kind != Some(UsageLimitKind::Overloaded) && prefs.switch_account && self.can_fail_over(&tab) {
            // Woken by another account's reset (every account was cooling down): move to it.
            let command_id = limit_command_id("limit-switch", id, &[turn, &stamp(due)]);
            let outcome = self.failover(id, FailoverInput { command_id, automatic: true, account_id: None }).await.unwrap_or_default();
            if outcome.switched {
                return Ok(());
            }
            let Some(after) = self.opts.chat.usage_limit_of(id) else { return Ok(()) };
            let earliest = outcome.decision.and_then(|decision| decision.earliest_reset_at).as_deref().and_then(date::parse_ms);
            match [own_reset, earliest].into_iter().flatten().filter(|at| *at > now).min() {
                Some(next) => self.retry_at(id, after, next + USAGE_LIMIT_RESUME_MARGIN_MS),
                None => self.disarm(id),
            }
            return Ok(());
        }
        let command_id = limit_command_id("limit-resume", id, &[turn, &stamp(own_reset.or(due))]);
        self.resume(id, &command_id, true).await
    }

    // Actions

    /// A busy account switch in flight (`busy_switch.rs`) owns the chat's next turn and its account.
    fn require_no_busy_switch(&self, id: &str) -> Result<()> {
        if self.opts.chat.get(id).is_some_and(|tab| tab.account_switch.as_ref().is_some_and(Option::is_some)) {
            return Err(rejected("The chat is moving to another account. Try again once the switch is done.").into());
        }
        Ok(())
    }

    fn require_api(&self) -> Result<()> {
        if self.api().is_none() { Err(still_starting().into()) } else { Ok(()) }
    }

    fn require_limited(&self, id: &str) -> Result<ChatUsageLimitState> {
        if self.opts.chat.get(id).is_none() {
            return Err(not_found().into());
        }
        self.opts.chat.usage_limit_of(id).ok_or_else(|| rejected("This chat is not stopped on a usage limit.").into())
    }

    /// Accounts of the same family can be swapped in: not OpenCode (one server identity), nor an agent without accounts.
    fn can_switch(&self, tab: &SessionSummary) -> bool {
        (self.opts.adapter_of)(&tab.ref_id) != Some(AgentAdapterId::Opencode) && account_family_of(&tab.ref_id).is_some()
    }

    /// A failover nobody asked for, so no one approved its login reaching a box: for a chat with a box, only to an account that box already
    /// has. A person's switch is that person's decision.
    fn can_fail_over(&self, tab: &SessionSummary) -> bool {
        self.can_switch(tab) && (self.boxes_of(tab).is_empty() || !self.box_accounts(tab).is_empty())
    }

    fn boxes_of(&self, tab: &SessionSummary) -> Vec<DaemonChatBox> {
        let boxes_of_chat = self.api().and_then(|api| api.optional().boxes_of_chat);
        let target = DaemonChatBoxTarget { project_path: tab.project_path.clone(), thread_id: Some(tab.id.clone()) };
        boxes_of_chat.map(|boxes_of_chat| boxes_of_chat(&target)).unwrap_or_default()
    }

    /// May this chat move to the account with no card? A box of its would gain that account's `token.get`, so only if it has it already.
    fn box_allows(&self, tab: &SessionSummary, account_id: &str) -> bool {
        self.boxes_of(tab).iter().all(|chat_box| (chat_box.uses_account)(account_id))
    }

    /// The family's other accounts every box of this chat already uses.
    fn box_accounts(&self, tab: &SessionSummary) -> Vec<AgentAccount> {
        let family = account_family_of(&tab.ref_id);
        let accounts = self.opts.accounts.list().accounts.into_iter();
        let others = accounts.filter(|account| Some(account.agent) == family && Some(account.id.as_str()) != tab.account_id.as_deref());
        others.filter(|account| self.box_allows(tab, &account.id)).collect()
    }

    /// The best other account for the chat: the workflows' least-used selection over its family.
    fn pick(&self, tab: &SessionSummary, model: &str, automatic: bool) -> AccountSelectionDecision {
        let chain = [AgentChainEntry {
            agent: tab.ref_id.clone(),
            model: if model.is_empty() { &tab.ref_id } else { model }.to_owned(),
            options: None,
            // Least used by the larger window, no system login, an account without a reading last.
            accounts: AccountPolicy::default(),
            extra: Default::default(),
        }];
        let mut accounts: AgentAccountsResponse = self.opts.accounts.list();
        if automatic && !self.boxes_of(tab).is_empty() {
            accounts.accounts = self.box_accounts(tab);
        }
        select_account(SelectAccountInput {
            chain: &chain,
            usage: &self.opts.usage.snapshot(),
            accounts: &accounts,
            cooldowns: &self.opts.cooldowns.list(),
            now: self.opts.clock.now(),
            // Its family's name is its registry id.
            exclude: Some(&IndexSet::from([cooldown_key(&tab.ref_id, account_key_of(tab))])),
            unusable: None,
            only_chain_index: None,
        })
    }

    fn view(&self, id: &str) -> UsageLimitActionResponse {
        UsageLimitActionResponse { usage_limit: self.opts.chat.usage_limit_of(id), limit_failover: self.opts.chat.limit_failover_of(id) }
    }

    /// Send the continue message. The intent is persisted first; a parked turn is interrupted and awaited; the chat must be able to take a
    /// message (idle, nothing pending). An automatic resume that cannot go out disarms (busy, refused) or retries later (host restarting); a
    /// user's fails.
    async fn resume(self: &Rc<Self>, id: &str, command_id: &str, automatic: bool) -> Result<()> {
        let Some(before) = self.opts.chat.usage_limit_of(id) else { return Ok(()) };
        let Some(api) = self.api() else { return Err(still_starting().into()) };
        self.forget(id);
        let state = ChatUsageLimitState {
            auto_resume: ChatAutoResumeStatus::Resuming,
            resume_at: None,
            action: Some(ChatUsageLimitAction {
                kind: ChatUsageLimitActionKind::Resume,
                command_id: command_id.to_owned(),
                account_id: None,
                started_at: date::iso(self.now_ms()),
                automatic: Some(automatic),
                replaced: Some(schedule_before(&before)),
            }),
            ..before.clone()
        };
        self.opts.chat.set_usage_limit(id, Some(state.clone()));
        let overloaded = before.kind == Some(UsageLimitKind::Overloaded);
        let outcome = if self.stop_parked_turn(&*api, id, &state, command_id).await {
            let input = |head: &ThreadHeadResponse| {
                let blocked = head.goal.as_ref().is_some_and(|goal| goal.status == AgentGoalStatus::Blocked);
                if overloaded && blocked { GOAL_RESUME_COMMAND } else { USAGE_LIMIT_CONTINUE_MESSAGE }.to_owned()
            };
            self.post_continue(&*api, id, command_id, input).await
        } else {
            PostOutcome::Busy
        };
        if overloaded && automatic && matches!(outcome, PostOutcome::Sent) {
            let now = self.now_ms();
            let mut streaks = self.overload_streaks.borrow_mut();
            let streak = streaks.get(id).filter(|streak| now - streak.sent_at <= OVERLOAD_STREAK_MS);
            let count = streak.map_or(1, |streak| streak.count + 1);
            streaks.insert(id.to_owned(), OverloadStreak { count, sent_at: now });
        }
        self.settle(id, &before, outcome, if automatic { SettleMode::AutoResume } else { SettleMode::User })
    }

    /// Move the chat to another account of its family and continue there. No `account_id`: the best other account (`pick`). Answers whether it
    /// switched, and the selection when it did not.
    async fn failover(self: &Rc<Self>, id: &str, input: FailoverInput) -> Result<FailoverOutcome> {
        let FailoverInput { command_id, automatic, account_id } = input;
        let (before, tab, api) = (self.opts.chat.usage_limit_of(id), self.opts.chat.get(id), self.api());
        let (Some(before), Some(tab), Some(api)) = (before, tab.filter(|tab| self.can_switch(tab)), api) else {
            return Ok(FailoverOutcome::default());
        };
        let mut decision = None;
        let target = match account_id {
            Some(target) => target,
            None => {
                let model = self.model_of(Some(api.clone()), id).await;
                let picked = self.pick(&tab, &model, automatic);
                let Some(chosen) = picked.chosen.as_ref().map(|chosen| chosen.account_id.clone()) else {
                    let reason = Some(no_candidate_reason(&picked, self.now_ms()));
                    return Ok(FailoverOutcome { switched: false, decision: Some(picked), reason });
                };
                decision = Some(picked);
                chosen
            }
        };
        if automatic && !self.box_allows(&tab, &target) {
            self.schedule(id, &before);
            return Ok(FailoverOutcome { switched: false, decision, reason: Some(BOX_ACCOUNT_REFUSAL.to_owned()) });
        }
        self.forget(id);
        let state = ChatUsageLimitState {
            auto_resume: ChatAutoResumeStatus::Resuming,
            resume_at: None,
            action: Some(ChatUsageLimitAction {
                kind: ChatUsageLimitActionKind::Switch,
                command_id: command_id.clone(),
                account_id: Some(target.clone()),
                started_at: date::iso(self.now_ms()),
                automatic: Some(automatic),
                replaced: Some(schedule_before(&before)),
            }),
            ..before.clone()
        };
        self.opts.chat.set_usage_limit(id, Some(state.clone()));
        let settled = self.stop_parked_turn(&*api, id, &state, &command_id).await;
        let mode = if automatic { SettleMode::AutoFailover } else { SettleMode::User };
        if !settled {
            self.settle(id, &before, PostOutcome::Busy, mode)?;
            return Ok(FailoverOutcome { switched: false, decision, reason: None });
        }
        let current = self.opts.chat.get(id).and_then(|tab| tab.account_id).unwrap_or_default();
        let already_moved = or_system(&current) == target;
        if !already_moved {
            let opts = SendCommandOptions { command_id: Some(format!("{command_id}:account")), ..SendCommandOptions::without_delay() };
            if let Err(error) = send_command(&*api, id, SendCommandName::Account, json!({"accountId": target}), opts).await {
                let reason = error.message().to_owned();
                let unavailable = error.code() == Some("HOST_UNAVAILABLE");
                let outcome = if unavailable { PostOutcome::Unavailable } else { PostOutcome::Refused(reason.clone()) };
                self.settle(id, &before, outcome, mode)?;
                return Ok(FailoverOutcome { switched: false, decision, reason: Some(reason) });
            }
        }
        let failover = ChatLimitFailover {
            // A repeat finds the chat on `target` already: it still came from the limited account.
            from_account_id: if already_moved { before.account_id.clone() } else { tab.account_id.clone().unwrap_or_default() },
            to_account_id: if target == SYSTEM_ACCOUNT_ID { String::new() } else { target.clone() },
            at: date::iso(self.now_ms()),
            automatic,
        };
        self.opts.chat.set_limit_failover(id, Some(failover));
        // The account moved: the turn goes out with the workflows' continue message (it names the move).
        let message = continue_message(false, Some(AgentFailureReason::UsageLimit));
        let outcome = self.post_continue(&*api, id, &format!("{command_id}:turn"), |_| message).await;
        if automatic && matches!(outcome, PostOutcome::Unavailable) {
            self.retry_switch(id, before, command_id, target);
            return Ok(FailoverOutcome { switched: true, decision, reason: None });
        }
        let switched = matches!(outcome, PostOutcome::Sent);
        self.settle(id, &before, outcome, mode)?;
        Ok(FailoverOutcome { switched, decision, reason: None })
    }

    /// The chat moved, but the host could not take the continue turn: the switch stays the persisted action, and runs again later under
    /// its own command ids (the account is not switched twice).
    fn retry_switch(self: &Rc<Self>, id: &str, before: ChatUsageLimitState, command_id: String, account_id: String) {
        let again = move |this: Rc<Self>, id: String| -> LocalBoxFuture<'static, Result<()>> {
            Box::pin(async move {
                let (Some(state), Some(tab)) = (this.opts.chat.usage_limit_of(&id), this.opts.chat.get(&id)) else { return Ok(()) };
                if state.action.as_ref().is_none_or(|action| action.command_id != command_id) {
                    return Ok(());
                }
                let restored =
                    ChatUsageLimitState { auto_resume: before.auto_resume, resume_at: before.resume_at.clone(), action: None, ..state };
                this.opts.chat.set_usage_limit(&id, Some(restored.clone()));
                // Moved elsewhere meanwhile: that choice stands, and so does the schedule.
                if account_key_of(&tab) != account_id {
                    this.schedule(&id, &restored);
                    return Ok(());
                }
                this.failover(&id, FailoverInput { command_id, automatic: true, account_id: Some(account_id) }).await.map(drop)
            })
        };
        self.wake_in(id, self.retry_ms(), "[limit-recovery] the switched chat could not be continued", again);
    }

    /// After an attempt: a sent turn is left to the notice clearing. Otherwise the state goes back to what it was before the attempt, and then:
    /// - a user's action fails with its refusal (its schedule, if any, stands);
    /// - an automatic failover keeps the schedule (the resume at the reset is the fallback), unless the chat already moved and only the turn
    ///   is missing ([`Self::retry_switch`]);
    /// - an automatic resume retries later when the host was restarting, else disarms.
    fn settle(self: &Rc<Self>, id: &str, before: &ChatUsageLimitState, outcome: PostOutcome, mode: SettleMode) -> Result<()> {
        if matches!(outcome, PostOutcome::Sent) {
            return Ok(());
        }
        if let Some(current) = self.opts.chat.usage_limit_of(id) {
            let ChatUsageLimitSchedule { auto_resume, resume_at } = schedule_before(before);
            let restored = ChatUsageLimitState { auto_resume, resume_at, action: None, ..current };
            self.opts.chat.set_usage_limit(id, Some(restored));
        }
        let state = self.opts.chat.usage_limit_of(id);
        if mode == SettleMode::AutoResume {
            if let PostOutcome::Refused(message) = &outcome {
                self.warn("[limit-recovery] the chat refused the automatic resume", id, "message", message);
            }
            match state.filter(|_| matches!(outcome, PostOutcome::Unavailable)) {
                Some(state) => self.retry_at(id, state, self.now_ms() + self.retry_ms()),
                None => self.disarm(id),
            }
            return Ok(());
        }
        if let Some(state) = state.filter(|state| state.auto_resume == ChatAutoResumeStatus::Armed) {
            self.schedule(id, &state);
        }
        if mode == SettleMode::AutoFailover {
            if let PostOutcome::Refused(message) = &outcome {
                self.warn("[limit-recovery] the automatic account switch was refused", id, "message", message);
            }
            return Ok(());
        }
        Err(match outcome {
            PostOutcome::Sent | PostOutcome::Busy => rejected("The chat is busy or waiting for an answer; nothing was sent."),
            PostOutcome::Unavailable => {
                UsageLimitError::new("The agent host is restarting. Try again in a moment.", AgentChatErrorCode::HostUnavailable)
            }
            PostOutcome::Refused(message) => rejected(&message),
        }
        .into())
    }

    /// A parked turn is interrupted (idempotently) and awaited until it settled. True when the chat is not busy.
    async fn stop_parked_turn(&self, api: &dyn DaemonApi, id: &str, state: &ChatUsageLimitState, command_id: &str) -> bool {
        let Some(tab) = self.opts.chat.get(id) else { return false };
        if !state.parked && !is_busy(&tab) {
            return true;
        }
        if state.parked {
            // `cascade: false`: clearing the parked turn is not a stop, so the chats this one delegated keep running (`delegates.rs`).
            let mut body = json!({"cascade": false});
            if let Some(turn_id) = json::non_empty(state.turn_id.as_deref()) {
                body = json!({"turnId": turn_id, "cascade": false});
            }
            let opts = SendCommandOptions { command_id: Some(format!("{command_id}:interrupt")), ..SendCommandOptions::without_delay() };
            if let Err(error) = send_command(api, id, AgentChatCommandName::Interrupt, body, opts).await {
                self.warn("[limit-recovery] the parked turn could not be interrupted", id, "error", &error.to_string());
                return false;
            }
        }
        // Resolves once the chat is not busy, on the bus (never a sleep), or false at the deadline.
        let chat = self.opts.chat.clone();
        let opts = WaitForChatOptions {
            get: Rc::new(move |id| chat.get(id)),
            clock: self.opts.clock.clone(),
            timeout_ms: self.opts.settle_timeout_ms.unwrap_or(DEFAULT_SETTLE_TIMEOUT_MS),
        };
        wait_for_chat(api, opts, id, |tab| !is_busy(tab)).await
    }

    /// Post the continue turn under `command_id`, only into a chat that can take it (`ifIdle`). A parked turn was handled before.
    async fn post_continue(&self, api: &dyn DaemonApi, id: &str, command_id: &str, input: impl FnOnce(&ThreadHeadResponse) -> String) -> PostOutcome {
        let Ok(head) = read_thread_head(api, id, &ThreadHeadQuery::default()).await else { return PostOutcome::Unavailable };
        let Some(tab) = self.opts.chat.get(id) else { return PostOutcome::Refused("The chat was closed.".to_owned()) };
        if !accepts_message(&tab, &head, false) {
            return PostOutcome::Busy;
        }
        let body = json!({"commandId": command_id, "input": input(&head), "interactionMode": head.interaction_mode, "ifIdle": true});
        let opts = DaemonRequestOptions { body: Some(body), ..Default::default() };
        let Ok(res) = api.request(DaemonMethod::Post, &agent_chat_command_path(id, AgentChatCommandName::Turn), opts).await else {
            return PostOutcome::Unavailable;
        };
        if res.status < 400 {
            return PostOutcome::Sent;
        }
        let code = json::get_str(&res.body, &["error", "code"]);
        if res.status == 503 || code == Some("HOST_UNAVAILABLE") {
            return PostOutcome::Unavailable;
        }
        if res.status == 409 && code == Some(TURN_NOT_IDLE.as_str()) {
            return PostOutcome::Busy;
        }
        let message = json::get_str(&res.body, &["error", "message"]);
        PostOutcome::Refused(message.map_or_else(|| format!("The chat refused the message ({}).", res.status), str::to_owned))
    }

    /// The summary poll's report of a chat's current usage limit (`None`: none).
    pub fn on_notice(self: &Rc<Self>, id: &str, notice: Option<ThreadUsageLimitNotice>) {
        if self.stopped.get() {
            return;
        }
        let (this, chat) = (self.clone(), id.to_owned());
        let handled = async move {
            if let Err(error) = this.apply_notice(&chat, notice).await {
                this.error("[limit-recovery] a usage limit could not be handled", &chat, "error", &error.to_string());
            }
        };
        self.lanes.run(id, handled).detach();
    }

    /// Arm (`armed: true`) or cancel the automatic resume: the banner's toggle.
    pub fn set_auto_resume(self: &Rc<Self>, id: &str, armed: bool) -> Promise<Result<UsageLimitActionResponse>> {
        let (this, chat) = (self.clone(), id.to_owned());
        self.lanes.run(id, async move {
            let id = chat.as_str();
            let state = this.require_limited(id)?;
            if state.auto_resume == ChatAutoResumeStatus::Resuming {
                return Err(rejected("The chat is already resuming.").into());
            }
            if armed {
                let Some(reset_at) = &state.reset_at else {
                    let reason = "The reset time is unknown, so the resume cannot be scheduled. Resume it yourself instead.";
                    return Err(rejected(reason).into());
                };
                let at = resume_time_ms(reset_at, state.kind)?.max(this.now_ms());
                let next = ChatUsageLimitState {
                    auto_resume: ChatAutoResumeStatus::Armed,
                    resume_at: Some(date::iso(at)),
                    user_cancelled: false,
                    ..state
                };
                this.opts.chat.set_usage_limit(id, Some(next.clone()));
                this.schedule(id, &next);
            } else {
                this.forget(id);
                let auto_resume = if state.reset_at.is_none() { ChatAutoResumeStatus::Unscheduled } else { ChatAutoResumeStatus::Off };
                this.opts.chat.set_usage_limit(id, Some(ChatUsageLimitState { auto_resume, resume_at: None, user_cancelled: true, ..state }));
            }
            Ok(this.view(id))
        })
    }

    /// "Resume now": send the continue message at once, whatever the reset.
    pub fn resume_now(self: &Rc<Self>, id: &str, command_id: &str) -> Promise<Result<UsageLimitActionResponse>> {
        let command_id = match valid_command_id(command_id) {
            Ok(command_id) => command_id,
            Err(error) => return Promise::resolved(Err(error)),
        };
        let (this, chat) = (self.clone(), id.to_owned());
        self.lanes.run(id, async move {
            this.require_limited(&chat)?;
            this.require_no_busy_switch(&chat)?;
            this.require_api()?;
            this.resume(&chat, &command_id, false).await?;
            Ok(this.view(&chat))
        })
    }

    /// "Switch account & continue": the given account, else the best other one of the family.
    pub fn switch_and_continue(self: &Rc<Self>, id: &str, input: SwitchAndContinueInput) -> Promise<Result<UsageLimitActionResponse>> {
        let command_id = match valid_command_id(&input.command_id) {
            Ok(command_id) => command_id,
            Err(error) => return Promise::resolved(Err(error)),
        };
        let (this, chat) = (self.clone(), id.to_owned());
        self.lanes.run(id, async move {
            let id = chat.as_str();
            let state = this.require_limited(id)?;
            this.require_no_busy_switch(id)?;
            this.require_api()?;
            // `require_limited` found it just now.
            if !this.opts.chat.get(id).is_some_and(|tab| this.can_switch(&tab)) {
                return Err(rejected("This agent always runs under one identity; its account cannot be switched.").into());
            }
            let account_id = input.account_id.as_deref().map(str16::trim).filter(|account_id| !account_id.is_empty()).map(str::to_owned);
            if account_id.as_deref() == Some(or_system(&state.account_id)) {
                return Err(UsageLimitError::new("The chat already runs on that account.", AgentChatErrorCode::InvalidCommand).into());
            }
            let outcome = this.failover(id, FailoverInput { command_id, automatic: false, account_id }).await?;
            if !outcome.switched {
                return Err(rejected(outcome.reason.as_deref().unwrap_or(NO_OTHER_ACCOUNT)).into());
            }
            Ok(this.view(id))
        })
    }

    /// Clear the "switched account" notice.
    pub fn dismiss_failover(self: &Rc<Self>, id: &str) -> Promise<Result<UsageLimitActionResponse>> {
        let (this, chat) = (self.clone(), id.to_owned());
        self.lanes.run(id, async move {
            if this.opts.chat.get(&chat).is_none() {
                return Err(not_found().into());
            }
            this.opts.chat.set_limit_failover(&chat, None);
            Ok(this.view(&chat))
        })
    }

    /// The settings changed (`PUT /api/config/app`): turning the automatic resume off disarms every armed chat; turning it on arms every chat
    /// whose reset is still ahead and whose resume the user did not cancel.
    pub fn prefs_changed(self: &Rc<Self>, prefs: LimitRecoveryPrefs) {
        let now = self.now_ms();
        for tab in self.opts.chat.list() {
            let (this, id) = (self.clone(), tab.id.clone());
            let change = async move {
                let Some(state) = this.opts.chat.usage_limit_of(&id) else { return };
                if !prefs.auto_resume && state.auto_resume == ChatAutoResumeStatus::Armed {
                    this.forget(&id);
                    let off = ChatUsageLimitState { auto_resume: ChatAutoResumeStatus::Off, resume_at: None, ..state };
                    this.opts.chat.set_usage_limit(&id, Some(off));
                } else if prefs.auto_resume
                    && state.auto_resume == ChatAutoResumeStatus::Off
                    && !state.user_cancelled
                    && let Some(at) = state.reset_at.as_deref().and_then(|reset_at| resume_time_ms(reset_at, state.kind).ok()).filter(|at| *at > now)
                {
                    let next = ChatUsageLimitState { auto_resume: ChatAutoResumeStatus::Armed, resume_at: Some(date::iso(at)), ..state };
                    this.opts.chat.set_usage_limit(&id, Some(next.clone()));
                    this.schedule(&id, &next);
                }
            };
            self.lanes.run(&tab.id, change).detach();
        }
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
    let (chat, get) = (id.to_owned(), opts.get);
    let holds = {
        let (chat, get) = (chat.clone(), get.clone());
        Rc::new(move || get(&chat).is_some_and(|tab| ready(&tab)))
    };
    if holds() {
        return Promise::resolved(true);
    }
    let settled = Deferred::new();
    // The bus subscription and the deadline, dropped at the first answer.
    let watches: Rc<RefCell<Option<(Subscription, ClockTimer)>>> = Rc::default();
    let finish = {
        let (settled, watches) = (settled.clone(), watches.clone());
        Rc::new(move |value: bool| {
            if !settled.resolve(value) {
                return;
            }
            if let Some((events, timer)) = watches.borrow_mut().take() {
                events.off();
                timer.cancel();
            }
        })
    };
    let (answer, ready_now) = (finish.clone(), holds.clone());
    let events = api.subscribe(Rc::new(move |event| {
        if event.channel == "sessions" && event.payload.get("id").and_then(Value::as_str) == Some(chat.as_str()) {
            if get(&chat).is_none() {
                answer(false);
            } else if ready_now() {
                answer(true);
            }
        }
        Ok(())
    }));
    let timer = opts.clock.set_timeout(Box::new(move || finish(holds())), opts.timeout_ms);
    if settled.is_settled() {
        events.off();
        timer.cancel();
    } else {
        *watches.borrow_mut() = Some((events, timer));
    }
    settled.promise()
}

/// A reset stamp in the future and believable, as ISO; `None` otherwise.
fn future_reset(stamp: Option<&str>, now: i64) -> Option<String> {
    let at = stamp.and_then(date::parse_ms)?;
    (at > now && at - now <= MAX_RESET_AHEAD_MS).then(|| date::iso(at))
}

/// A readable reset stamp at or before now, as ISO; `None` otherwise.
fn past_reset(stamp: Option<&str>, now: i64) -> Option<String> {
    stamp.and_then(date::parse_ms).filter(|at| *at <= now).map(date::iso)
}

/// The schedule that stands once an attempt over these ended: an attempt itself is not one.
fn standing_schedule(auto_resume: ChatAutoResumeStatus, resume_at: Option<&str>, reset_at: Option<&str>) -> ChatUsageLimitSchedule {
    let auto_resume = match auto_resume {
        ChatAutoResumeStatus::Resuming if reset_at.is_none() => ChatAutoResumeStatus::Unscheduled,
        ChatAutoResumeStatus::Resuming => ChatAutoResumeStatus::Off,
        stood => stood,
    };
    let resume_at = resume_at.filter(|_| auto_resume == ChatAutoResumeStatus::Armed).map(str::to_owned);
    ChatUsageLimitSchedule { auto_resume, resume_at }
}
fn schedule_before(state: &ChatUsageLimitState) -> ChatUsageLimitSchedule {
    standing_schedule(state.auto_resume, state.resume_at.as_deref(), state.reset_at.as_deref())
}

/// When the automatic resume goes out for a reset; an overload's `reset_at` is already the retry's time.
fn resume_time_ms(reset_at: &str, kind: Option<UsageLimitKind>) -> Result<i64> {
    let reset = date::parse_ms(reset_at).ok_or_else(|| Error::range_error("Invalid time value"))?;
    Ok(reset + if kind == Some(UsageLimitKind::Overloaded) { 0 } else { USAGE_LIMIT_RESUME_MARGIN_MS })
}
fn resume_time(reset_at: &str, kind: Option<UsageLimitKind>) -> Result<String> {
    resume_time_ms(reset_at, kind).map(date::iso)
}

fn valid_command_id(value: &str) -> Result<String> {
    let id = str16::trim(value);
    if id.is_empty() || str16::len(id) > 200 {
        return Err(UsageLimitError::new("commandId is required.", AgentChatErrorCode::InvalidCommand).into());
    }
    Ok(id.to_owned())
}

/// Why no other account was chosen, in the user's words.
fn no_candidate_reason(decision: &AccountSelectionDecision, now: i64) -> String {
    match decision.earliest_reset_at.as_deref().and_then(date::parse_ms) {
        Some(earliest) => {
            format!("No other account of this agent is available right now; the next one frees up in {}.", format_duration(earliest - now))
        }
        None => NO_OTHER_ACCOUNT.to_owned(),
    }
}
