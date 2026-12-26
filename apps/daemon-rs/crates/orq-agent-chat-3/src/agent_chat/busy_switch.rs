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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AgentChatCommandName, AgentChatErrorCode, ChatBusySwitchState, ChatBusySwitchStep, CommandReceiptResponse,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::console::Logger;
use rt::promise::Promise;
use rt::{ErrorClass, LocalBoxFuture, Result};
use serde_json::Value;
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
    todo!()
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
    todo!()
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
        todo!()
    }

    /// Bind the daemon's own API (built after the services): owed switches run now.
    pub fn attach_api(self: &Rc<Self>, api: Rc<dyn DaemonApi>) {
        todo!()
    }

    pub fn stop(&self) {
        todo!()
    }

    /// Resolves once every sequence started so far has ended (tests, shutdown).
    pub async fn idle(&self) {
        todo!()
    }

    /// The account route with `whileBusy: true`, its body already validated. Answers once the sequence ended: the switch's receipt, or a
    /// [`BusySwitchError`] (an ordinary switch's own error passes through). An idle chat, or the account it already runs on, switches exactly
    /// as without `whileBusy`. The sequence starts at the call and finishes whether or not anyone awaits it; a repeat of a running command
    /// shares its answer.
    pub fn run(self: &Rc<Self>, id: &str, input: BusySwitchRequest) -> Promise<Result<CommandReceiptResponse>> {
        todo!()
    }
}
