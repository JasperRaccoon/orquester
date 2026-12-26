//! Port of apps/daemon/src/mcp/wait.ts
use indexmap::IndexMap;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ReplyWaitResponse, ThreadHeadResponse, TurnState};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::NowFn;
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::fmt;
use std::rc::Rc;

/// What a watch holds: ONE session, whose close, or absence from the first read, fails the watch with SESSION_NOT_FOUND at once
/// rather than running it to the timeout, or every session `Select` admits.
#[derive(Clone)]
pub enum WatchScope {
    /// `{sessionId}`.
    Session(String),
    /// `{select}`.
    Select(Rc<dyn Fn(&SessionSummary) -> bool>),
}

impl WatchScope {
    /// `{select}`.
    pub fn select(select: impl Fn(&SessionSummary) -> bool + 'static) -> Self {
        Self::Select(Rc::new(select))
    }

    /// `{select: () => true}`.
    pub fn all() -> Self {
        Self::select(|_| true)
    }
}

impl fmt::Debug for WatchScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(id) => f.debug_tuple("Session").field(id).finish(),
            Self::Select(_) => f.write_str("Select(..)"),
        }
    }
}

/// What the wait started from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnBaseline {
    pub turn_id: Option<String>,
    pub completed_at: Option<String>,
    pub running: bool,
    /// The session read `error` already (a start that failed earlier): only a latest turn that moves counts then.
    pub errored: bool,
}

/// The baseline of a session as its summary reads now.
pub fn turn_baseline(s: &SessionSummary) -> TurnBaseline {
    todo!()
}

rt::string_enum! {
    pub enum TurnOutcome {
        Completed = "completed",
        NeedsInput = "needs-input",
        PlanReady = "plan-ready",
        Interrupted = "interrupted",
        Failed = "failed",
        Timeout = "timeout",
    }
}

/// [`wait_for_turn`]'s options.
#[derive(Clone)]
pub struct WaitForTurnOptions {
    /// May be fractional: a caller passes what its monotonic clock leaves.
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
}

/// What a turn wait ended on.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnWaitResult {
    pub outcome: TurnOutcome,
    /// The summary that settled it; on a timeout, the last one seen.
    pub summary: Option<SessionSummary>,
}

/// §9.1's wait on one session's turn. Fails with SESSION_NOT_FOUND when the session closes, or is gone by the first read. An abort
/// ends it as `Timeout`.
pub async fn wait_for_turn(api: &dyn DaemonApi, session_id: &str, baseline: &TurnBaseline, opts: WaitForTurnOptions) -> Result<TurnWaitResult> {
    todo!()
}

/// [`wait_for_attention`]'s options.
#[derive(Clone)]
pub struct WaitForAttentionOptions {
    pub scope: WatchScope,
    /// An ISO instant, any offset: only attention after it counts.
    pub after: String,
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
}

/// What an attention wait ended on.
#[derive(Clone, Debug, PartialEq)]
pub struct AttentionWaitResult {
    pub sessions: Vec<SessionSummary>,
    /// The latest attention instant, spelled as the daemon wrote it; `after` as given when nothing was found.
    pub cursor: String,
    pub timed_out: bool,
}

/// §9.2's wait. Scoped to one session, the session closing, or being gone by the first read, fails with SESSION_NOT_FOUND; a
/// `Select` scope (a project, or every session) just stops watching a closed session.
pub async fn wait_for_attention(api: &dyn DaemonApi, opts: WaitForAttentionOptions) -> Result<AttentionWaitResult> {
    todo!()
}

// Conversation waits (unified MCP design 2026-10-15 §8): a chat's work state and final reply, waiting while chats work, and the
// reply-subscription wait with its release on cancel.

rt::string_enum! {
    /// A chat's state as the conversation tools report it.
    pub enum WorkState { Working = "working", NeedsInput = "needs-input", Idle = "idle", Failed = "failed" }
}

/// The latest finished turn of a [`WorkReport`]: its number, id and how it ended.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkReportTurn {
    pub turn: i64,
    pub turn_id: String,
    pub state: TurnState,
}

/// What a [`WorkReport`]'s chat waits on its user for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WorkReportWaitingOn {
    pub approvals: i64,
    pub questions: i64,
}

/// What a chat looks like to the conversation tools: its state, its latest finished turn and that turn's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReport {
    pub session_id: String,
    pub title: String,
    pub agent: String,
    pub state: WorkState,
    /// Turns started so far (read_transcript's numbers).
    pub turn_count: i64,
    pub last_turn: Option<WorkReportTurn>,
    /// That turn's final reply (another chat's words: content, §5.2).
    pub reply: Option<String>,
    /// `true` or absent.
    pub reply_truncated: bool,
    /// §13 d: the turn completed without a written reply; `hint` points at read_transcript. `true` or absent.
    pub empty_reply: bool,
    pub hint: Option<String>,
    /// Why the session or its latest turn failed.
    pub error: Option<String>,
    pub waiting_on: Option<WorkReportWaitingOn>,
}

/// The keys in the order [`work_report`] sets them in TS: a failed turn's `error` comes before the reply, a session's after it.
impl Serialize for WorkReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let turn_failed = self.last_turn.as_ref().is_some_and(|turn| turn.state == TurnState::Failed);
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("sessionId", &self.session_id)?;
        map.serialize_entry("title", &self.title)?;
        map.serialize_entry("agent", &self.agent)?;
        map.serialize_entry("state", &self.state)?;
        map.serialize_entry("turnCount", &self.turn_count)?;
        if let Some(turn) = &self.last_turn {
            map.serialize_entry("lastTurn", turn)?;
        }
        if let Some(error) = self.error.as_ref().filter(|_| turn_failed) {
            map.serialize_entry("error", error)?;
        }
        if let Some(reply) = &self.reply {
            map.serialize_entry("reply", reply)?;
        }
        if self.reply_truncated {
            map.serialize_entry("replyTruncated", &true)?;
        }
        if self.empty_reply {
            map.serialize_entry("emptyReply", &true)?;
        }
        if let Some(hint) = &self.hint {
            map.serialize_entry("hint", hint)?;
        }
        if let Some(error) = self.error.as_ref().filter(|_| !turn_failed) {
            map.serialize_entry("error", error)?;
        }
        if let Some(waiting_on) = &self.waiting_on {
            map.serialize_entry("waitingOn", waiting_on)?;
        }
        map.end()
    }
}

/// The reply's ceiling in UTF-8 bytes of its JSON, inside the 60 000-byte result cap.
pub const WORK_REPLY_MAX_BYTES: i64 = 40_000;
const WORK_REPLY_MAX_CHARS: i64 = 40_000;

/// A chat's state from its summary AND its thread's head just read: the summary trails the host by up to one poll, so either one
/// saying busy is busy, and the thread's own open requests are the truth about needs-input.
pub fn work_state(s: &SessionSummary, thread: &ThreadHeadResponse) -> WorkState {
    todo!()
}

/// The report of one chat, its summary and thread head (read with `reply_chars: WORK_REPLY_MAX_CHARS`) already read.
pub fn work_report(s: &SessionSummary, thread: &ThreadHeadResponse) -> WorkReport {
    todo!()
}

/// A chat's report now; `None` once it is closed. Reads the thread's head, never its whole snapshot. Without `sessions` it lists
/// them itself.
pub async fn read_work_report(api: &dyn DaemonApi, session_id: &str, sessions: Option<&[SessionSummary]>) -> Result<Option<WorkReport>> {
    todo!()
}

/// [`wait_while_working`]'s options.
#[derive(Clone)]
pub struct WaitWhileWorkingOptions {
    /// May be fractional, as [`WaitForTurnOptions::timeout_ms`].
    pub timeout_ms: f64,
    pub signal: AbortSignal,
    pub now: NowFn,
    /// The states that end the wait. Default: anything but working.
    pub until: Option<Rc<dyn Fn(WorkState) -> bool>>,
    /// Look only after the next bus event about one of them (or the safety re-check): for a caller the host just refused for a
    /// reason these reads may not see yet, so it never re-asks in a loop.
    pub after_next_event: bool,
}

impl WaitWhileWorkingOptions {
    /// With the default `until`, looking at once.
    pub fn new(timeout_ms: f64, signal: AbortSignal, now: NowFn) -> Self {
        Self { timeout_ms, signal, now, until: None, after_next_event: false }
    }
}

/// What [`wait_while_working`] ended on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitWhileWorkingResult {
    /// By session id; `None` for a closed chat.
    pub reports: IndexMap<String, Option<WorkReport>>,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// Wait while every chat of `ids` is working: until one of them reaches a state `until` accepts, closes, the timeout passes or
/// `signal` aborts. Event-driven on the daemon bus (each event about one of them re-reads them), never a polling sleep; the reads
/// are the thread's own, so a summary one poll behind never ends the wait early.
pub async fn wait_while_working(api: &dyn DaemonApi, ids: &[String], opts: WaitWhileWorkingOptions) -> Result<WaitWhileWorkingResult> {
    todo!()
}

/// Attach the caller's waiter to one reply subscription (socket-only route) until the bound turn's reply, `timeout_seconds`, or
/// that turn asking its user something (§8.1, §8.3). `DaemonApi::request` cannot abort its in-process inject, so when `signal`
/// aborts (the provider cancelled the call, the turn was stopped) the waiter is RELEASED through its own route. The router keeps a
/// release tombstone: a release that lands before the waiter attached still turns the subscription into `notify` (the late wait
/// answers at once), and a reply a waiter already took is re-delivered as a message, as is one whose tool result never reached the
/// provider (`delivered` resolving false, as `request_secret` and the approval cards read it). The release outlives this call,
/// hence the `Rc`.
pub async fn await_reply_subscription(
    api: &Rc<dyn DaemonApi>,
    target_id: &str,
    subscription_id: &str,
    timeout_seconds: i64,
    signal: &AbortSignal,
    delivered: Option<Promise<bool>>,
) -> Result<ReplyWaitResponse> {
    todo!()
}
