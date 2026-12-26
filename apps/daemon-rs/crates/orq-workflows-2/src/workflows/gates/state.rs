//! Port of apps/daemon/src/workflows/gates/state.ts
//!
//! Gates (spec 2026-11-10 §6): the pure rules. A gate's record (`WorkflowGateState`, kept in `PersistedRun.gates`) is the authority for
//! its phase, deadlines, escalation and decision; the gate block's [`GateWait`] mirrors the phase fields and carries the executor's own
//! resume state (the reviewer agent's, the launcher message's).
//!
//! Phases (§6.1): an agent or launcher decider has an AGENT phase bounded by `decider.maxMinutes`; the PERSON phase (decider human, or
//! after escalation) is bounded by `timeout.minutes` counted from its start, else by the 7-day maximum. `timeout` never applies to the
//! agent phase.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DecideWorkflowGateRequest, GateBlockConfig, WorkflowErrorCode, WorkflowGateChoiceView, WorkflowGateDecidedBy, WorkflowGateDecision,
    WorkflowGateOutput, WorkflowGateState, is_gate_waiting,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::WorkflowGateTimeout;
use orq_workflows_1::workflows::contracts::{AgentWait, GateWait, GateWaitLauncher, GateWaitLoopLimit, WaitingOn};
use rt::date::Date;
use rt::json::{Map, Value};
use rt::{ErrorClass, Result};
use std::borrow::Cow;

/// The longest comment a decision keeps (UTF-16 units).
pub const GATE_COMMENT_MAX_CHARS: usize = 4_000;

/// A gate's wait: `WaitingOn::from(wait)` where a [`WaitingOn`] is asked for.
pub type GateWaitingOn = GateWait;

/// The executor's own part of the wait: what only it resumes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GateExtras {
    pub agent: Option<AgentWait>,
    pub reminders: Option<i64>,
    /// Absent or `true`.
    pub turn_ended: Option<bool>,
    pub launcher: Option<GateWaitLauncher>,
    pub loop_limit: Option<GateWaitLoopLimit>,
}

/// The label of the person, as decisions and deciders name them.
pub const PERSON_LABEL: &str = "you";

/// The choices as served: config defaults applied.
pub fn choice_views(config: &GateBlockConfig) -> Vec<WorkflowGateChoiceView> {
    todo!("{}", config.choices.len())
}

/// The person phase's deadline: `timeout.minutes` from its start, else the 7-day maximum.
pub fn person_deadline(phase_started_at: Date, timeout: Option<&WorkflowGateTimeout>) -> Date {
    todo!("{} {}", phase_started_at.get_time(), timeout.is_some())
}

/// The agent phase's deadline: `max_minutes` from its start (default 60, at most the agent block's maximum).
pub fn agent_deadline(phase_started_at: Date, max_minutes: Option<i64>) -> Date {
    todo!("{} {max_minutes:?}", phase_started_at.get_time())
}

/// The block's wait for a gate record, with the executor's extras.
pub fn waiting_on_for(gate: &WorkflowGateState, extras: &GateExtras) -> GateWaitingOn {
    todo!("{} {extras:?}", gate.gate_id)
}

/// The extras a persisted gate wait carries; empty for any other wait.
pub fn extras_of(waiting_on: Option<&WaitingOn>) -> GateExtras {
    todo!("{waiting_on:?}")
}

/// A loop-limit gate's wait (§7.2) and its `loopLimit`: the engine's own, never a block executor's. `None` for any other wait (TS's
/// type guard).
pub fn is_loop_limit_wait(waiting_on: Option<&WaitingOn>) -> Option<(&GateWaitingOn, &GateWaitLoopLimit)> {
    let wait = waiting_on?.as_gate()?;
    Some((wait, wait.loop_limit.as_ref()?))
}

/// The gate's output (§6.2). Call it only on a decided gate.
pub fn gate_output(gate: &WorkflowGateState) -> WorkflowGateOutput {
    WorkflowGateOutput { decision: gate.decision.clone().unwrap_or_default(), escalated: gate.escalated }
}

/// The pending counts of a run's own gates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GateCounts {
    pub pending: i64,
    /// Of those, the ones waiting for the person (never a test gate: no attention row).
    pub person: i64,
}

/// Counts the waiting gates of a run (`run.gates.as_ref()`).
pub fn own_gate_counts(gates: Option<&IndexMap<String, WorkflowGateState>>) -> GateCounts {
    todo!("{}", gates.map_or(0, IndexMap::len))
}

/// Neither decided, cancelled nor expired.
pub fn is_waiting(gate: &WorkflowGateState) -> bool {
    is_gate_waiting(gate)
}

// Deciding (the route and the MCP)

/// A refusal of a decide call: the route maps it onto its wire code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateRefusal {
    pub status_code: i64,
    /// `GateNotFound`, `GateNotDecider`, `InvalidRequest`, `RunNotActive` or `EngineUnavailable`.
    pub code: WorkflowErrorCode,
    pub message: String,
}
impl GateRefusal {
    pub fn new(status_code: i64, code: WorkflowErrorCode, message: impl Into<String>) -> Self {
        Self { status_code, code, message: message.into() }
    }
}
impl ErrorClass for GateRefusal {
    fn name(&self) -> Cow<'static, str> {
        "GateRefusal".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("statusCode".to_owned(), self.status_code.into())])
    }
}

/// Who a decide call's principal is, for this gate: from the daemon's records, never the request.
#[derive(Clone, Debug, PartialEq)]
pub enum GateActor {
    Person { decided_by: WorkflowGateDecidedBy },
    Decider { decided_by: WorkflowGateDecidedBy },
}
impl GateActor {
    /// `actor.decidedBy`.
    pub fn decided_by(&self) -> &WorkflowGateDecidedBy {
        match self {
            Self::Person { decided_by } | Self::Decider { decided_by } => decided_by,
        }
    }
    /// `actor.kind === "decider"`.
    pub fn is_decider(&self) -> bool {
        matches!(self, Self::Decider { .. })
    }
}

/// The principal's standing on this gate (§6.3): an in-chat agent is the assigned decider only when the gate's record names its chat (the
/// reviewer agent's session, or the launcher's thread) and the gate is still in its agent phase; every other agent is refused
/// ([`GateRefusal`]). The person (the GUI, a direct REST client, an external MCP client) may always decide.
pub fn actor_for(gate: &WorkflowGateState, principal: &CallerPrincipal) -> Result<GateActor> {
    todo!("{} {principal:?}", gate.gate_id)
}

/// The comment as kept: trimmed, `None` when empty; too long is a [`GateRefusal`]. That it is a string is checked where the request's JSON
/// is read (the route).
pub fn normalize_comment(comment: Option<&str>) -> Result<Option<String>> {
    todo!("{comment:?}")
}

/// A decision a request asks for, checked against the gate's choices and comment rules ([`GateRefusal`]).
pub fn decision_from(gate: &WorkflowGateState, request: &DecideWorkflowGateRequest, actor: &GateActor, now: Date) -> Result<WorkflowGateDecision> {
    todo!("{} {request:?} {actor:?} {}", gate.gate_id, now.get_time())
}

/// [`clip_chars`]'s and [`clip_bytes`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clipped {
    pub text: String,
    pub clipped: bool,
}

/// Text clipped to `max` characters (code points), with an ellipsis.
pub fn clip_chars(text: &str, max: usize) -> Clipped {
    todo!("{} {max}", text.len())
}

/// Text clipped to `max_bytes` UTF-8 bytes (never splitting a character), with an ellipsis line.
pub fn clip_bytes(text: &str, max_bytes: usize) -> Clipped {
    todo!("{} {max_bytes}", text.len())
}
