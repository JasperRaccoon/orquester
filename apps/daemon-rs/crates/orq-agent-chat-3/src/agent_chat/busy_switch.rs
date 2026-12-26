//! Port of apps/daemon/src/agent-chat/busy-switch.ts
//!
//! Switching a chat's account while it is busy (spec
//! `docs/superpowers/specs/2026-11-14-per-task-stop-and-live-account-switch-design.md` §3–§4, `busy_switch.rs` of the agent-chat API).
//!
//! The account route with `whileBusy: true` lands here ([`ChatBusySwitch::run`]). For a chat that is busy (a turn, live background work, an
//! open approval or question, a continuing goal or one held for an Orquester update) the daemon runs one sequence:
//!
//! 1. `stopping`: the session-scoped interrupt with `cascade: false` (the chats this one delegated keep running; the interrupt's own settle
//!    step cancels open approvals and questions, and a continuing goal is paused before anything is interrupted);
//! 2. `settling`: wait on the bus until the turn settled, then, when background work outlived the turn's interrupt (Codex's subagents, Grok's
//!    shells), interrupt again with nothing running, which ends a session's background work, and wait until nothing is live;
//! 3. `switching`: the ordinary account switch, with the host's goal refusals lifted (`SetThreadIdentityRequest.busy_switch`) and every other
//!    refusal standing;
//! 4. `continuing`: the continue message (`BUSY_SWITCH_CONTINUE_MESSAGE` for Claude, the plain one for Codex and Grok), or `/goal resume` for
//!    a continuing goal, through the chat's own `/turn` route.
//!
//! Before anything is stopped, the host's live head read refuses a running compaction (its own words) and names an adapter that continues goals
//! by itself, whose `active` goal the Stop pauses and the switch therefore resumes, whatever the summary's grace says.
//!
//! A goal held for an update skips the stop (a Stop would take the hold back): the switch waits for anything still running, applies, keeps the
//! head's hold marks and sends nothing; the goal resumes by itself on the new account after the update.
//!
//! The step is persisted on the tab record (`SessionSummary.account_switch`) BEFORE its side effect, and every side effect goes out under a
//! command id derived from the switch's own and a private nonce kept on the record (never published), so a daemon restart re-runs the sequence
//! from its step, the host's receipts make repeats no-ops ([`ChatBusySwitch::start`]), and no client can post under one of them. While the
//! record stands, the chat's routes refuse every other turn, answer, compaction and revert ([`busy_switch_command_refusal`]). A failure after
//! the stop lifts the fence, sends nothing more and writes a warning row on the chat's timeline; the failure is that command's final answer (a
//! retry of it never switches anew).
use super::chat_sessions::ChatSessionManager;
use super::limit_recovery::{WaitForChatOptions, limit_command_id, wait_for_chat};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{SYSTEM_ACCOUNT_ID, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatCommandName, AgentChatErrorCode, AgentChatGoalSummary, AgentGoalStatus, BUSY_SWITCH_CONTINUE_MESSAGE,
    BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN, ChatBusySwitchGoal, ChatBusySwitchState, ChatBusySwitchStep, CommandReceiptResponse, ThreadHeadQuery,
    ThreadHeadResponse, ThreadSessionStatus, TurnState, agent_chat_command_path,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_4::mcp::reads::{SendCommandOptions, post_idempotent, read_thread_head, send_command};
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::{Logger, inspect_fields};
use rt::promise::{Promise, all_settled};
use rt::{Error, ErrorClass, LocalBoxFuture, Result, date, str16};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// How long the stopped work may take to settle before the switch gives up (limit recovery's bound).
pub const BUSY_SWITCH_SETTLE_TIMEOUT_MS: i64 = 60_000;
/// A switch found after a restart past its stop and settle (`switching`, `continuing`) is finished while it is younger than this: the host's
/// receipts make the repeat safe. Older, it is abandoned.
const RESUME_LIMIT_MS: i64 = 10 * 60_000;
/// A restarted switch whose host was unavailable is tried again after this.
const DEFAULT_RETRY_MS: i64 = 30_000;
/// Answered switches remembered for a repeat of their `commandId`.
const MAX_REMEMBERED: usize = 200;
const GOAL_RESUME_COMMAND: &str = "/goal resume";

/// The host's own refusal for a running compaction (`identity_switch_refusal`), which a busy switch keeps.
const COMPACTION_REFUSAL: &str = "Wait for the context compaction to finish before switching accounts.";
const GOAL_RESUME_OWED_REFUSAL: &str = "The goal is resuming after an Orquester update. Switch accounts once it is running again.";

/// The words the `/turn` fence refuses with.
pub const BUSY_SWITCH_FENCE_MESSAGE: &str = "This chat is moving to another account. Send the message again once the switch is done.";

/// A refusal or a failure the account route maps onto the §6.2 envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusySwitchError {
    pub message: String,
    pub code: AgentChatErrorCode,
    /// Owed, not answered: the switch is still persisted (a restarted one waiting for its host) or nothing happened yet (the preflight read
    /// failed), so a repeat of its command may run it.
    owed: bool,
}
impl BusySwitchError {
    pub fn new(message: impl Into<String>, code: AgentChatErrorCode) -> Self {
        Self { message: message.into(), code, owed: false }
    }
}
impl ErrorClass for BusySwitchError {
    fn name(&self) -> Cow<'static, str> {
        "BusySwitchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
}

/// The tab records the switch reads and writes ([`ChatSessionManager`]).
pub trait BusySwitchChat {
    fn get(&self, id: &str) -> Option<SessionSummary>;
    fn list(&self) -> Vec<SessionSummary>;
    fn account_switch_of(&self, id: &str) -> Option<ChatBusySwitchState>;
    /// The switch's private nonce: persisted on the tab record, never published.
    fn account_switch_nonce_of(&self, id: &str) -> Option<String>;
    fn set_account_switch(&self, id: &str, state: Option<SwitchState>);
}
impl BusySwitchChat for ChatSessionManager {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        ChatSessionManager::get(self, id)
    }
    fn list(&self) -> Vec<SessionSummary> {
        ChatSessionManager::list(self, None)
    }
    fn account_switch_of(&self, id: &str) -> Option<ChatBusySwitchState> {
        ChatSessionManager::account_switch_of(self, id)
    }
    fn account_switch_nonce_of(&self, id: &str) -> Option<String> {
        ChatSessionManager::account_switch_nonce_of(self, id)
    }
    fn set_account_switch(&self, id: &str, state: Option<SwitchState>) {
        ChatSessionManager::set_account_switch(self, id, state);
    }
}

/// What [`BusySwitchOptions::switch_account`] is given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusySwitchAccountInput {
    pub command_id: String,
    /// A managed account's id, or `SYSTEM_ACCOUNT_ID`.
    pub account_id: String,
    /// Lifts only the host's two goal refusals.
    pub busy_switch: bool,
}

/// What [`BusySwitchOptions::append_notice`] is given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusySwitchNotice {
    pub command_id: String,
    pub summary: String,
    pub detail: String,
}

/// The constructor argument of [`ChatBusySwitch`].
#[derive(Clone)]
pub struct BusySwitchOptions {
    pub chat: Rc<dyn BusySwitchChat>,
    /// `(session_id, input)`: the ordinary account switch (`AgentChatService::switch_account_now`) under `command_id`.
    pub switch_account: Rc<dyn Fn(String, BusySwitchAccountInput) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>,
    /// `(session_id, notice)`: one warning row on the chat's timeline (the host's `notice` route). A failure is only logged.
    pub append_notice: Rc<dyn Fn(String, BusySwitchNotice) -> LocalBoxFuture<'static, Result<()>>>,
    /// A registry entry's chat adapter, or `None`.
    pub adapter_of: Rc<dyn Fn(&str) -> Option<AgentAdapterId>>,
    pub clock: Rc<dyn Clock>,
    /// Only `warn` is used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
    /// [`BUSY_SWITCH_SETTLE_TIMEOUT_MS`] when `None`.
    pub settle_timeout_ms: Option<i64>,
    /// 30 s when `None`.
    pub retry_ms: Option<i64>,
}

/// A switch as the daemon holds it: the published state plus its private nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchState {
    pub state: ChatBusySwitchState,
    pub nonce: Option<String>,
}
impl SwitchState {
    /// [`busy_switch_command_id`] of this switch.
    fn command_id(&self, session_id: &str, part: SwitchPart) -> String {
        busy_switch_command_id(session_id, &self.state.command_id, self.nonce.as_deref(), part)
    }
}
impl From<ChatBusySwitchState> for SwitchState {
    fn from(state: ChatBusySwitchState) -> Self {
        Self { state, nonce: None }
    }
}
impl Deref for SwitchState {
    type Target = ChatBusySwitchState;
    fn deref(&self) -> &ChatBusySwitchState {
        &self.state
    }
}
impl DerefMut for SwitchState {
    fn deref_mut(&mut self) -> &mut ChatBusySwitchState {
        &mut self.state
    }
}

/// The side effect a derived command id names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchPart {
    Interrupt,
    InterruptBackground,
    Account,
    Continue,
    /// The warning row of a switch that ended at this step.
    Notice(ChatBusySwitchStep),
}
impl SwitchPart {
    /// Its spelling in the id.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::InterruptBackground => "interrupt-background",
            Self::Account => "account",
            Self::Continue => "continue",
            Self::Notice(ChatBusySwitchStep::Stopping) => "notice-stopping",
            Self::Notice(ChatBusySwitchStep::Settling) => "notice-settling",
            Self::Notice(ChatBusySwitchStep::Switching) => "notice-switching",
            Self::Notice(ChatBusySwitchStep::Continuing) => "notice-continuing",
        }
    }
}

/// The command id of one of the side effects of the switch `command_id` (its `nonce` beside it): stable for the switch (a restart re-posts it),
/// within the id cap, and built on the switch's private nonce, which the summary never publishes, so no client can post under it (and get past
/// the fence, or answer the daemon's own command with its receipt).
pub fn busy_switch_command_id(session_id: &str, command_id: &str, nonce: Option<&str>, part: SwitchPart) -> String {
    let identity = nonce.map_or_else(|| command_id.to_owned(), |nonce| format!("{command_id}:{nonce}"));
    limit_command_id("busy-switch", session_id, &[&identity, part.as_str()])
}

/// Why a chat's command route refuses a command right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRefusal {
    /// `TurnNotIdle` or `CommandRejected`.
    pub code: AgentChatErrorCode,
    pub message: String,
}

/// The chat commands the fence holds back: each starts (or rewrites) agent work.
const FENCED_COMMANDS: &[(AgentChatCommandName, AgentChatErrorCode, &str)] = &[
    (AgentChatCommandName::Turn, AgentChatErrorCode::TurnNotIdle, BUSY_SWITCH_FENCE_MESSAGE),
    // A message-mode answer starts a turn; a compaction started now would fail the switch.
    (AgentChatCommandName::Answer, AgentChatErrorCode::TurnNotIdle, "This chat is moving to another account. Answer again once the switch is done."),
    (AgentChatCommandName::Compact, AgentChatErrorCode::TurnNotIdle, "This chat is moving to another account. Compact once the switch is done."),
    (AgentChatCommandName::Revert, AgentChatErrorCode::CommandRejected, "This chat is moving to another account. Revert once the switch is done."),
];

/// The fence: why the chat's command route refuses this command now, or `None`. While a busy switch stands on the tab record, `turn`,
/// `answer`, `compact` and `revert` are refused, whoever sends them, except the switch's own continue turn, matched by its nonce-bearing
/// command id.
pub fn busy_switch_command_refusal(session_id: &str, state: Option<&SwitchState>, name: AgentChatCommandName, body: &Value) -> Option<CommandRefusal> {
    let state = state?;
    let (_, code, message) = FENCED_COMMANDS.iter().find(|(fenced, ..)| *fenced == name)?;
    let command_id = body.get("commandId").and_then(Value::as_str);
    if name == AgentChatCommandName::Turn && command_id == Some(state.command_id(session_id, SwitchPart::Continue).as_str()) {
        return None;
    }
    Some(CommandRefusal { code: *code, message: (*message).to_owned() })
}

/// The argument of [`ChatBusySwitch::run`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BusySwitchRequest {
    pub command_id: String,
    /// An account of the chat's family, or `SYSTEM_ACCOUNT_ID`.
    pub account_id: String,
}

/// A sequence running on a chat; told apart by its `answer` (`Promise::ptr_eq`).
#[derive(Clone)]
struct RunningSwitch {
    command_id: String,
    answer: Promise<Result<CommandReceiptResponse>>,
}

const IN_PROGRESS: &str = "An account switch is already in progress in this chat.";
const NO_SUCH_CHAT: &str = "No chat session with that id.";
const GOAL_STAYS_PAUSED: &str = "The goal stays paused; send /goal resume to set it going again.";

fn goal_of(tab: &SessionSummary) -> Option<&AgentChatGoalSummary> {
    tab.goal.as_ref().and_then(Option::as_ref)
}

/// The goal the summary says is going on (a held goal, or one just set going again, reads `paused` and continuing).
fn summary_goal_busy(tab: &SessionSummary) -> bool {
    goal_of(tab).is_some_and(|goal| goal.continuing)
}

/// The goal the switch handles (§4), decided from the host's live head before anything happens:
/// - `Held` only when the head carries an update's hold (`goal_held_for_handover`) on a goal that may still go on; a goal the host has just set
///   going again reads `paused` and continuing too, but it is going, not held;
/// - `Continuing` for any goal going on by itself: `active` on an adapter that continues goals across turns (the Stop pauses it, whatever the
///   summary's grace says), or one the summary reads continuing (just resumed). The switch ends with `/goal resume`.
///
/// An older host names neither the hold-less adapter capability nor the compaction: the summary's verdict then decides as before.
fn goal_to_handle(tab: &SessionSummary, head: &ThreadHeadResponse) -> Option<ChatBusySwitchGoal> {
    let live = head.goal.as_ref().map(|goal| goal.status);
    let status = live.or_else(|| goal_of(tab).map(|goal| goal.status));
    if head.head.goal_held_for_handover && matches!(status, Some(AgentGoalStatus::Paused | AgentGoalStatus::Active)) {
        return Some(ChatBusySwitchGoal::Held);
    }
    let continues = live == Some(AgentGoalStatus::Active) && head.goal_continues_across_turns;
    (continues || summary_goal_busy(tab)).then_some(ChatBusySwitchGoal::Continuing)
}

/// No turn running or starting, nothing waiting on an answer.
fn turn_settled(tab: &SessionSummary) -> bool {
    let turn = tab.latest_turn.as_ref().and_then(Option::as_ref).map(|turn| turn.state);
    !matches!(turn, Some(TurnState::Running | TurnState::Pending))
        && !matches!(tab.chat_session_status, Some(ThreadSessionStatus::Running | ThreadSessionStatus::Starting))
        && tab.has_pending_approvals != Some(true)
        && tab.has_pending_user_input != Some(true)
}

/// Idle enough for the host's identity gate: settled, no live background work, no goal going on.
fn idle_for_switch(tab: &SessionSummary, goal: Option<ChatBusySwitchGoal>) -> bool {
    if !turn_settled(tab) || tab.background_liveness.flatten().is_some() {
        return false;
    }
    let active = goal_of(tab).filter(|goal| goal.status == AgentGoalStatus::Active);
    match goal {
        // A held goal reads continuing until the next host resumes it; the switch keeps it so.
        Some(ChatBusySwitchGoal::Held) => true,
        // A goal the stop pauses: wait for its pause to land (the host refuses an active one).
        Some(ChatBusySwitchGoal::Continuing) => active.is_none(),
        None => !active.is_some_and(|goal| goal.continuing),
    }
}

/// The account route's id for a stored account ("" is the system login).
fn route_account_id(account_id: &str) -> &str {
    if account_id.is_empty() { SYSTEM_ACCOUNT_ID } else { account_id }
}

/// A failure inside the sequence: what to tell the caller, and whether the host was only away.
struct StepFailure {
    reason: String,
    code: AgentChatErrorCode,
}
impl StepFailure {
    fn new(reason: impl Into<String>, code: AgentChatErrorCode) -> Self {
        Self { reason: reason.into(), code }
    }
    fn saying(self, what: &str) -> Self {
        Self { reason: format!("{what}: {}", self.reason), ..self }
    }
}

fn describe(error: &Error) -> StepFailure {
    let unavailable = error.code() == Some("HOST_UNAVAILABLE");
    StepFailure::new(error.message(), if unavailable { AgentChatErrorCode::HostUnavailable } else { AgentChatErrorCode::CommandRejected })
}

/// The sentence a reason ends with.
fn sentence(reason: &str) -> String {
    let trimmed = str16::trim(reason);
    if trimmed.ends_with(['.', '!', '?']) { trimmed.to_owned() } else { format!("{trimmed}.") }
}

/// What the route answers for a failed switch.
fn failure_answer(state: &SwitchState, reason: &str) -> String {
    let stopping = if state.goal == Some(ChatBusySwitchGoal::Held) { "" } else { " after stopping the work" };
    format!("The account was not switched{stopping}: {reason}")
}

/// The busy account switch.
pub struct ChatBusySwitch {
    opts: BusySwitchOptions,
    api: RefCell<Option<Rc<dyn DaemonApi>>>,
    /// By session id.
    running: RefCell<IndexMap<String, RunningSwitch>>,
    /// Answered switches by `sessionId\0commandId`, so a repeat answers the same (bounded).
    answered: RefCell<IndexMap<String, std::result::Result<CommandReceiptResponse, BusySwitchError>>>,
    /// Chats whose persisted switch must be re-run once the daemon's API is bound.
    owed: RefCell<IndexSet<String>>,
    /// Told apart by their number (TS compares the timer objects).
    retries: RefCell<IndexMap<String, (u64, ClockTimer)>>,
    next_retry: Cell<u64>,
    started: Cell<bool>,
    stopped: Cell<bool>,
}
impl ChatBusySwitch {
    pub fn new(opts: BusySwitchOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            api: RefCell::default(),
            running: RefCell::default(),
            answered: RefCell::default(),
            owed: RefCell::default(),
            retries: RefCell::default(),
            next_retry: Cell::default(),
            started: Cell::default(),
            stopped: Cell::default(),
        })
    }

    /// Boot, once the tab records are loaded: every persisted switch is owed its finish.
    pub fn start(self: &Rc<Self>) {
        if self.started.get() || self.stopped.get() {
            return;
        }
        self.started.set(true);
        for tab in self.opts.chat.list() {
            if self.opts.chat.account_switch_of(&tab.id).is_some() {
                self.owed.borrow_mut().insert(tab.id);
            }
        }
        if self.api.borrow().is_some() {
            self.pay_owed();
        }
    }

    /// Bind the daemon's own API (built after the services): owed switches run now.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        *self.api.borrow_mut() = Some(api);
        if self.started.get() {
            self.pay_owed();
        }
    }

    pub fn stop(&self) {
        self.stopped.set(true);
        self.owed.borrow_mut().clear();
        let retries = std::mem::take(&mut *self.retries.borrow_mut());
        for (_, retry) in retries.values() {
            retry.cancel();
        }
    }

    /// Resolves once every sequence started so far has ended (tests, shutdown).
    pub async fn idle(&self) {
        loop {
            let answers: Vec<_> = self.running.borrow().values().map(|entry| entry.answer.clone()).collect();
            if answers.is_empty() {
                return;
            }
            all_settled(answers).await;
        }
    }

    fn pay_owed(self: &Rc<Self>) {
        let owed = std::mem::take(&mut *self.owed.borrow_mut());
        for id in owed {
            self.resume_owed(&id);
        }
    }

    fn settle_timeout_ms(&self) -> i64 {
        self.opts.settle_timeout_ms.unwrap_or(BUSY_SWITCH_SETTLE_TIMEOUT_MS)
    }

    fn now_ms(&self) -> i64 {
        self.opts.clock.now().get_time() as i64
    }

    fn warn(&self, line: &str, id: &str, error: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(&format!("{line} {}", inspect_fields(&[("sessionId", id.into()), ("error", error.into())])));
        }
    }

    /// Finish (or abandon) the switch a restart found on the chat.
    fn resume_owed(self: &Rc<Self>, id: &str) {
        if self.stopped.get() || self.running.borrow().contains_key(id) {
            return;
        }
        let Some(state) = self.state_of(id).filter(|_| self.opts.chat.get(id).is_some()) else { return };
        let past = matches!(state.step, ChatBusySwitchStep::Switching | ChatBusySwitchStep::Continuing);
        let limit = if past { RESUME_LIMIT_MS } else { self.settle_timeout_ms() };
        let young = date::parse_ms(&state.started_at).is_some_and(|started| self.now_ms() - started <= limit);
        let (this, chat, command_id) = (self.clone(), id.to_owned(), state.state.command_id.clone());
        let answer = rt::spawn(async move {
            if young { this.sequence(&chat, state, true).await } else { this.abandon(&chat, &state).await }.map_err(Into::into)
        });
        let answer = self.track(id, command_id, answer);
        let (this, chat) = (self.clone(), id.to_owned());
        rt::spawn(async move {
            if let Err(error) = answer.await {
                this.warn("[busy-switch] a switch resumed after a restart failed", &chat, error.message());
            }
        })
        .detach();
    }

    fn track(self: &Rc<Self>, id: &str, command_id: String, answer: Promise<Result<CommandReceiptResponse>>) -> Promise<Result<CommandReceiptResponse>> {
        self.running.borrow_mut().insert(id.to_owned(), RunningSwitch { command_id: command_id.clone(), answer: answer.clone() });
        let (this, chat, settled) = (self.clone(), id.to_owned(), answer.clone());
        rt::spawn(async move {
            let outcome = match settled.clone().await {
                Ok(receipt) => Some(Ok(receipt)),
                Err(error) => {
                    let failure = error.downcast_ref::<BusySwitchError>().cloned().unwrap_or_else(|| {
                        let StepFailure { reason, code } = describe(&error);
                        BusySwitchError::new(reason, code)
                    });
                    // Every answer is final for its command (a repeat gets the same) except one still owed.
                    (!failure.owed).then_some(Err(failure))
                }
            };
            if let Some(outcome) = outcome {
                this.remember(&chat, &command_id, outcome);
            }
            let mut running = this.running.borrow_mut();
            if running.get(&chat).is_some_and(|entry| entry.answer.ptr_eq(&settled)) {
                running.shift_remove(&chat);
            }
        })
        .detach();
        answer
    }

    fn remember(&self, id: &str, command_id: &str, outcome: std::result::Result<CommandReceiptResponse, BusySwitchError>) {
        let mut answered = self.answered.borrow_mut();
        answered.insert(format!("{id}\0{command_id}"), outcome);
        while answered.len() > MAX_REMEMBERED {
            answered.shift_remove_index(0);
        }
    }

    /// The account route with `whileBusy: true`, its body already validated. Answers once the sequence ended: the switch's receipt, or a
    /// [`BusySwitchError`] (an ordinary switch's own error passes through). An idle chat, or the account it already runs on, switches exactly
    /// as without `whileBusy`. The sequence starts at the call and finishes whether or not anyone awaits it; a repeat of a running command
    /// shares its answer.
    pub fn run(self: &Rc<Self>, id: &str, input: BusySwitchRequest) -> Promise<Result<CommandReceiptResponse>> {
        let refuse = |message: &str, code| Promise::resolved(Err(BusySwitchError::new(message, code).into()));
        let in_progress = || refuse(IN_PROGRESS, AgentChatErrorCode::CommandRejected);
        let flying = self.running.borrow().get(id).cloned();
        if let Some(flying) = flying {
            return if flying.command_id == input.command_id { flying.answer } else { in_progress() };
        }
        let answered = self.answered.borrow().get(&format!("{id}\0{}", input.command_id)).cloned();
        if let Some(answered) = answered {
            return Promise::resolved(answered.map_err(Into::into));
        }
        if let Some(persisted) = self.opts.chat.account_switch_of(id) {
            if persisted.command_id != input.command_id {
                return in_progress();
            }
            // Owed after a restart: a repeat of its command joins its finish.
            if self.api.borrow().is_some() {
                self.resume_owed(id);
                if let Some(resumed) = self.running.borrow().get(id) {
                    return resumed.answer.clone();
                }
            }
            return refuse("The daemon is still starting. Retry the same commandId in a moment.", AgentChatErrorCode::HostUnavailable);
        }
        let Some(tab) = self.opts.chat.get(id) else { return refuse(NO_SUCH_CHAT, AgentChatErrorCode::ThreadNotFound) };
        let from = tab.account_id.clone().unwrap_or_default();
        let to = if input.account_id == SYSTEM_ACCOUNT_ID { String::new() } else { input.account_id.clone() };
        // The account it runs on (a receipt, nothing else), or an idle chat: today's switch.
        if to == from || (!summary_goal_busy(&tab) && idle_for_switch(&tab, None)) {
            return rt::spawn(self.switch_idle(id, input));
        }
        let api = self.api.borrow().clone();
        let Some(api) = api else {
            return refuse("The daemon is still starting. Try again in a moment.", AgentChatErrorCode::HostUnavailable);
        };
        let (this, chat, command_id) = (self.clone(), id.to_owned(), input.command_id.clone());
        let answer = rt::spawn(async move { this.begin(&*api, &chat, input, from, to).await });
        self.track(id, command_id, answer)
    }

    /// The switch of an idle chat, exactly as without `whileBusy`.
    fn switch_idle(&self, id: &str, input: BusySwitchRequest) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>> {
        let BusySwitchRequest { command_id, account_id } = input;
        (self.opts.switch_account)(id.to_owned(), BusySwitchAccountInput { command_id, account_id, busy_switch: false })
    }

    fn state_of(&self, id: &str) -> Option<SwitchState> {
        let state = self.opts.chat.account_switch_of(id)?;
        Some(SwitchState { state, nonce: self.opts.chat.account_switch_nonce_of(id) })
    }

    /// Ask the host what the summary cannot tell, before anything is stopped: a running compaction refuses the switch (the host's own words),
    /// and on an adapter that continues goals by itself an `active` goal is one the Stop pauses, so the switch resumes it, whatever the
    /// summary's grace says. An older host answers neither: nothing is refused, the summary's goal stands.
    async fn begin(self: &Rc<Self>, api: &dyn DaemonApi, id: &str, input: BusySwitchRequest, from: String, to: String) -> Result<CommandReceiptResponse> {
        let refuse = |message: &str, code| Err(BusySwitchError::new(message, code).into());
        let head = read_thread_head(api, id, &ThreadHeadQuery::default()).await.map_err(|error| {
            let StepFailure { reason, code } = describe(&error);
            // Nothing happened yet: a repeat of the command may try again.
            BusySwitchError { owed: true, ..BusySwitchError::new(format!("The chat could not be read, so nothing was stopped: {reason}"), code) }
        })?;
        if head.compacting {
            return refuse(COMPACTION_REFUSAL, AgentChatErrorCode::CommandRejected);
        }
        let Some(tab) = self.opts.chat.get(id) else { return refuse(NO_SUCH_CHAT, AgentChatErrorCode::ThreadNotFound) };
        let goal = goal_to_handle(&tab, &head);
        let held = goal == Some(ChatBusySwitchGoal::Held);
        // A goal an Orquester restart still owes its resume (`resumeGoalAfterRestart`) has no session to stop and pause, and the host refuses
        // its switch until the resume ran: say so now rather than stopping what else runs and timing out.
        if head.head.resume_goal_after_restart && !held {
            return refuse(GOAL_RESUME_OWED_REFUSAL, AgentChatErrorCode::CommandRejected);
        }
        // It went idle while the head was read: today's switch, nothing stopped, nothing sent.
        if goal.is_none() && idle_for_switch(&tab, None) {
            return self.switch_idle(id, input).await;
        }
        if tab.chat_session_status == Some(ThreadSessionStatus::Starting) && !held {
            return refuse("Wait for the agent to start before switching accounts.", AgentChatErrorCode::CommandRejected);
        }
        if self.opts.chat.account_switch_of(id).is_some() {
            return refuse(IN_PROGRESS, AgentChatErrorCode::CommandRejected);
        }
        let state = SwitchState {
            state: ChatBusySwitchState {
                command_id: input.command_id,
                from_account_id: from,
                to_account_id: to,
                started_at: date::iso(self.now_ms()),
                // A held goal is not stopped: a Stop would take the update's hold back.
                step: if held { ChatBusySwitchStep::Settling } else { ChatBusySwitchStep::Stopping },
                goal,
            },
            nonce: Some(rt::crypto::random_hex(16)),
        };
        self.opts.chat.set_account_switch(id, Some(state.clone()));
        Ok(self.sequence(id, state, false).await?)
    }

    // The sequence

    fn advance(&self, id: &str, state: &mut SwitchState, step: ChatBusySwitchStep) {
        state.step = step;
        self.opts.chat.set_account_switch(id, Some(state.clone()));
    }

    /// From `state.step` to the end of the switch. `state` is left at the step it failed on.
    async fn sequence(self: &Rc<Self>, id: &str, mut state: SwitchState, restarted: bool) -> std::result::Result<CommandReceiptResponse, BusySwitchError> {
        let seq = match self.move_account(id, &mut state).await {
            Ok(seq) => seq,
            Err(StepFailure { reason, code }) => {
                let unavailable = code == AgentChatErrorCode::HostUnavailable;
                if restarted && unavailable && self.retry_later(id) {
                    return Err(BusySwitchError { owed: true, ..BusySwitchError::new(reason, code) });
                }
                self.sequence_failed(id, &state, &reason).await;
                // The switch is over (fence lifted, row written): a final answer, never one to retry; a repeat of the command gets it again
                // rather than switching anew.
                let code = if unavailable { AgentChatErrorCode::CommandRejected } else { code };
                return Err(BusySwitchError::new(failure_answer(&state, &reason), code));
            }
        };
        // Switched: whatever comes of the continue turn, the switch itself succeeded.
        if let Err(StepFailure { reason, code }) = self.continue_turn(id, &state).await {
            if restarted && code == AgentChatErrorCode::HostUnavailable && self.retry_later(id) {
                return Err(BusySwitchError { owed: true, ..BusySwitchError::new(reason, code) });
            }
            self.continue_failed(id, &state, &reason).await;
            return Ok(CommandReceiptResponse { seq });
        }
        self.opts.chat.set_account_switch(id, None);
        Ok(CommandReceiptResponse { seq })
    }

    /// The steps before the continue turn; the switch's receipt (0 when a restart found it already switched).
    async fn move_account(self: &Rc<Self>, id: &str, state: &mut SwitchState) -> std::result::Result<i64, StepFailure> {
        let mut seq = 0;
        if state.step == ChatBusySwitchStep::Stopping {
            self.interrupt(id, state, SwitchPart::Interrupt).await?;
            self.advance(id, state, ChatBusySwitchStep::Settling);
        }
        if state.step == ChatBusySwitchStep::Settling {
            self.settle(id, state).await?;
            self.advance(id, state, ChatBusySwitchStep::Switching);
        }
        if state.step == ChatBusySwitchStep::Switching {
            let input = BusySwitchAccountInput {
                command_id: state.command_id(id, SwitchPart::Account),
                account_id: route_account_id(&state.to_account_id).to_owned(),
                busy_switch: true,
            };
            let switched = (self.opts.switch_account)(id.to_owned(), input).await;
            seq = switched.map_err(|error| describe(&error).saying("The agent host refused the switch"))?.seq;
            self.advance(id, state, ChatBusySwitchStep::Continuing);
        }
        Ok(seq)
    }

    /// The session-scoped interrupt, `cascade: false`, under the switch's derived command id.
    async fn interrupt(&self, id: &str, state: &SwitchState, part: SwitchPart) -> std::result::Result<(), StepFailure> {
        let api = self.require_api()?;
        let opts = SendCommandOptions { command_id: Some(state.command_id(id, part)), ..SendCommandOptions::without_delay() };
        match send_command(&*api, id, AgentChatCommandName::Interrupt, json!({"cascade": false}), opts).await {
            Ok(_) => Ok(()),
            Err(error) => Err(describe(&error).saying("The running work could not be stopped")),
        }
    }

    /// Wait until the thread can take the switch: the turn settled and nothing waits on an answer, then no background work. Work that outlived
    /// the turn's interrupt is ended by a second one with nothing running (it ends the session's background work); a held goal is never
    /// interrupted, so its switch only waits. Bounded as a whole by the settle timeout.
    async fn settle(&self, id: &str, state: &SwitchState) -> std::result::Result<(), StepFailure> {
        let api = self.require_api()?;
        let deadline = self.now_ms() + self.settle_timeout_ms();
        let chat = self.opts.chat.clone();
        let get: Rc<dyn Fn(&str) -> Option<SessionSummary>> = Rc::new(move |id| chat.get(id));
        let within = || WaitForChatOptions { get: get.clone(), clock: self.opts.clock.clone(), timeout_ms: (deadline - self.now_ms()).max(0) };
        let gave_up = || match self.opts.chat.get(id) {
            Some(_) => {
                let seconds = rt::num::round_i64(self.settle_timeout_ms() as f64 / 1000.0);
                StepFailure::new(format!("The stopped work did not settle within {seconds} seconds."), AgentChatErrorCode::CommandRejected)
            }
            None => StepFailure::new("The chat was closed.", AgentChatErrorCode::ThreadNotFound),
        };
        let goal = state.goal;
        if goal != Some(ChatBusySwitchGoal::Held) {
            if !wait_for_chat(&*api, within(), id, turn_settled).await {
                return Err(gave_up());
            }
            if self.opts.chat.get(id).is_some_and(|tab| !idle_for_switch(&tab, goal)) {
                self.interrupt(id, state, SwitchPart::InterruptBackground).await?;
            }
        }
        if !wait_for_chat(&*api, within(), id, move |tab| idle_for_switch(tab, goal)).await {
            return Err(gave_up());
        }
        Ok(())
    }

    /// The continue turn, or `/goal resume`, through the chat's own `/turn`; nothing for a held goal.
    async fn continue_turn(&self, id: &str, state: &SwitchState) -> std::result::Result<(), StepFailure> {
        if state.goal == Some(ChatBusySwitchGoal::Held) {
            return Ok(());
        }
        let api = self.require_api()?;
        let Some(tab) = self.opts.chat.get(id) else {
            return Err(StepFailure::new("The chat was closed.", AgentChatErrorCode::CommandRejected));
        };
        let head = read_thread_head(&*api, id, &ThreadHeadQuery::default()).await.map_err(|error| describe(&error))?;
        let input = if state.goal == Some(ChatBusySwitchGoal::Continuing) {
            GOAL_RESUME_COMMAND
        } else if (self.opts.adapter_of)(&tab.ref_id) == Some(AgentAdapterId::Claude) {
            BUSY_SWITCH_CONTINUE_MESSAGE
        } else {
            BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN
        };
        let body = json!({"input": input, "interactionMode": head.interaction_mode, "ifIdle": true});
        let opts = SendCommandOptions { command_id: Some(state.command_id(id, SwitchPart::Continue)), ..SendCommandOptions::without_delay() };
        let posted = post_idempotent::<Value>(&*api, &agent_chat_command_path(id, AgentChatCommandName::Turn), body, opts).await;
        posted.map(drop).map_err(|error| describe(&error))
    }

    /// A restarted switch whose host was away goes on later, while it is young enough.
    fn retry_later(self: &Rc<Self>, id: &str) -> bool {
        if self.stopped.get() {
            return false;
        }
        let waiting = self.retries.borrow_mut().shift_remove(id);
        if let Some((_, retry)) = waiting {
            retry.cancel();
        }
        let number = self.next_retry.get();
        self.next_retry.set(number + 1);
        let (this, chat) = (self.clone(), id.to_owned());
        let again = move || {
            if this.retries.borrow().get(&chat).is_some_and(|(set, _)| *set == number) {
                this.retries.borrow_mut().shift_remove(&chat);
            }
            this.resume_owed(&chat);
        };
        let retry = self.opts.clock.set_timeout(Box::new(again), self.opts.retry_ms.unwrap_or(DEFAULT_RETRY_MS));
        self.retries.borrow_mut().insert(id.to_owned(), (number, retry));
        true
    }

    /// A switch a restart found too old to finish: given up, as a failure at its step.
    async fn abandon(&self, id: &str, state: &SwitchState) -> std::result::Result<CommandReceiptResponse, BusySwitchError> {
        let reason = "Orquester restarted while it was switching the account, and the switch was given up.";
        let on_target = || self.opts.chat.get(id).and_then(|tab| tab.account_id).unwrap_or_default() == state.to_account_id;
        let moved = state.step == ChatBusySwitchStep::Continuing || (state.step == ChatBusySwitchStep::Switching && on_target());
        if moved {
            self.continue_failed(id, state, reason).await;
            return Ok(CommandReceiptResponse { seq: 0 });
        }
        self.sequence_failed(id, state, reason).await;
        Err(BusySwitchError::new(failure_answer(state, reason), AgentChatErrorCode::CommandRejected))
    }

    /// Switched, but the continue turn did not go out: the fence lifts and the timeline says so.
    async fn continue_failed(&self, id: &str, state: &SwitchState, reason: &str) {
        self.opts.chat.set_account_switch(id, None);
        let advice = match state.goal {
            Some(ChatBusySwitchGoal::Held) => return,
            Some(ChatBusySwitchGoal::Continuing) => GOAL_STAYS_PAUSED,
            None => "Tell the agent to continue.",
        };
        let detail = format!("{} The chat runs on the new account now. {advice}", sentence(reason));
        self.notice(id, state, "Moved to the other account, but could not continue", detail).await;
    }

    /// The switch failed before it applied: the fence lifts, nothing is sent, the timeline says so.
    async fn sequence_failed(&self, id: &str, state: &SwitchState, reason: &str) {
        self.opts.chat.set_account_switch(id, None);
        let held = state.goal == Some(ChatBusySwitchGoal::Held);
        let summary = match state.step {
            _ if held => "Account switch failed",
            ChatBusySwitchStep::Stopping => "Account switch failed while stopping the work",
            _ => "Account switch failed after stopping the work",
        };
        let stays = "The chat stays on its current account and was not asked to continue. Switch accounts again, or tell the agent to continue.";
        let advice = match state.goal {
            Some(ChatBusySwitchGoal::Held) => {
                "Nothing was stopped: the chat stays on its current account, and its goal still resumes by itself after the Orquester update."
                    .to_owned()
            }
            Some(ChatBusySwitchGoal::Continuing) => format!("{stays} {GOAL_STAYS_PAUSED}"),
            None => stays.to_owned(),
        };
        self.notice(id, state, summary, format!("{} {advice}", sentence(reason))).await;
    }

    async fn notice(&self, id: &str, state: &SwitchState, summary: &str, detail: String) {
        // One row per switch and step it ended at: a later switch (its own command and nonce) gets its own.
        let command_id = state.command_id(id, SwitchPart::Notice(state.step));
        let row = BusySwitchNotice { command_id, summary: summary.to_owned(), detail };
        if let Err(error) = (self.opts.append_notice)(id.to_owned(), row).await {
            self.warn("[busy-switch] the warning row could not be written", id, error.message());
        }
    }

    fn require_api(&self) -> std::result::Result<Rc<dyn DaemonApi>, StepFailure> {
        let api = self.api.borrow().clone();
        api.ok_or_else(|| StepFailure::new("The daemon is still starting.", AgentChatErrorCode::HostUnavailable))
    }
}
