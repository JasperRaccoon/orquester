//! Port of apps/daemon/src/workflows/agent/watch.ts
//!
//! Watching an unattended agent (spec §5.5).
//!
//! Event-driven: the watcher subscribes to the daemon bus (`api.subscribe`) and re-reads the session summary and thread on every event
//! about its session, plus a safety re-read every 10 s: a parked Claude turn writes its usage-limit warning without moving the summary.
//! No sleeps: every wait is the injected clock's timer or a bus event.
//!
//! What it decides, in order, on every observation (only rows / turns after the block's baseline):
//!   1. an account failure (usage limit / auth, `failure_reason_of_activity`) → the failover loop (§5.4);
//!   2. an open question → answer it (never /dismiss), message-mode ones too;
//!   3. an open approval (should not happen under full access) → accept;
//!   4. a plan card on a settled turn (the model called ExitPlanMode anyway) → implement it;
//!   5. a failed / interrupted new turn, or a session that went `error` → `agent_error`;
//!   6. done = the latest turn settled after the baseline AND the ladder's rung is `completed` (no background work, no continuing goal,
//!      nothing pending), or `monitoring` (only watch loops, e.g. a dev server) after a 60 s grace when `whenOnlyWatchLoopsRemain:
//!      "finish"`, held for a 5 s quiet window, because a background agent finishing can wake the parent into a provider-started turn.
//!      After background work ENDED with no turn settling since (`background_ended_at`), the window is 90 s (`wake_quiet_ms`): the woken
//!      reply may take longer than 5 s to become a turn. The Claude CLI streams its first block (a long thinking block: many seconds)
//!      before the frame that opens the turn, and a host from before the adapter's wake signal (`session.state.changed {running}` at the
//!      held `message_start`) showed the thread idle and finished all that time, so the block ended with the launch message as its
//!      output. The adapter's signal is the fix at the source; this is the guard for a host without it and for any provider whose wake
//!      lags. Done without the long window once a turn settled after the background work ended: that turn IS the wake;
//!
//! and `maxMinutes` / the run's cancel end the watch from outside.
//!
//! The watcher itself performs NO side effect: it returns what to do, and the executor persists its `WaitingOn` before doing it (§5.8).
use super::classify::AgentBaseline;
use indexmap::IndexSet;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ActivityFailureReason, PendingApproval, PendingUserInput, ThreadSnapshotPayload};
use orq_chat_client_1::chat_client::DaemonApi;
use orq_config_3::config_pkg::AgentWatchLoopsPolicy;
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use rt::abort::AbortSignal;
use rt::date::Date;
use serde_json::{Map, Value};
use std::rc::Rc;

/// What [`watch_agent`] ends on: what the executor does next.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchOutcome {
    Done,
    Failure { failure: ActivityFailureReason },
    Question { request: PendingUserInput },
    Approval { request: PendingApproval },
    /// A proposed plan to implement, whole.
    Plan { markdown: String },
    Failed { message: String },
    /// The session is no longer listed.
    Closed,
    Timeout,
    Cancelled,
}

/// What [`watch_agent`] watches and until when.
#[derive(Clone)]
pub struct WatchInput {
    pub api: Rc<dyn DaemonApi>,
    pub session_id: String,
    pub baseline: AgentBaseline,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    /// Wall clock: `maxMinutes` from the block's start (waits for a reset excluded).
    pub deadline_at: Date,
    pub when_only_watch_loops_remain: AgentWatchLoopsPolicy,
    /// Request ids this block already answered (a snapshot may list one for a moment longer).
    pub handled: IndexSet<String>,
    pub on_activity: Option<Rc<dyn Fn(&str)>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// One read of a session. `summary` and `snapshot` are both set, or neither and `gone`.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub summary: Option<SessionSummary>,
    pub snapshot: Option<ThreadSnapshotPayload>,
    /// The session is no longer listed (closed).
    pub gone: bool,
}

/// One read of the session's summary and thread. A failed read is no observation (`None`), never a verdict.
pub async fn observe(api: &dyn DaemonApi, session_id: &str, logger: Option<&dyn WorkflowLogger>) -> Option<Observation> {
    todo!()
}

/// The newest proposed plan the thread has not implemented yet, whole (read past the wire cap when cut). With a baseline, only one
/// proposed after it: a plan an earlier block left is not this block's.
pub async fn actionable_plan_markdown(
    api: &dyn DaemonApi,
    session_id: &str,
    snap: &ThreadSnapshotPayload,
    baseline: Option<&AgentBaseline>,
) -> Option<String> {
    todo!()
}

/// §5.5: the answers an unattended block gives, by question id: a custom answer where allowed, else "(Recommended)", else the first
/// option.
pub fn autonomous_answers(request: &PendingUserInput) -> Map<String, Value> {
    todo!()
}

/// §5.5: an approval is accepted (a one-shot grant, never "always": OpenCode's is directory-wide).
pub fn autonomous_decision(request: &PendingApproval) -> String {
    todo!()
}

/// Watches a session until something needs doing, the work is done, the deadline passes or the run is cancelled.
pub async fn watch_agent(input: WatchInput) -> WatchOutcome {
    todo!()
}

/// What [`wait_for_idle`] waits on.
#[derive(Clone)]
pub struct WaitForIdleInput {
    pub api: Rc<dyn DaemonApi>,
    pub session_id: String,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    pub until: Date,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

rt::string_enum! {
    /// What [`wait_for_idle`] ends on.
    pub enum IdleWaitResult {
        Idle = "idle",
        Closed = "closed",
        Timeout = "timeout",
        Cancelled = "cancelled",
    }
}

/// Waits until nothing of the session is in flight, it closes, `until` passes or the signal aborts.
pub async fn wait_for_idle(input: WaitForIdleInput) -> IdleWaitResult {
    todo!()
}
