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
    WorkflowGateDecidedByKind, WorkflowGateDeciderKind, WorkflowGateOutput, WorkflowGatePhase, WorkflowGateState, GATE_NOT_DECIDER_MESSAGE,
    WORKFLOW_LIMITS, is_gate_waiting,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::{WorkflowGateChoice, WorkflowGateCommentMode, WorkflowGateTimeout};
use orq_workflows_1::workflows::contracts::{AgentWait, GateWait, GateWaitDecider, GateWaitLauncher, GateWaitLoopLimit, WaitingOn};
use rt::date::Date;
use rt::json::{Map, Value};
use rt::{ErrorClass, Result, str16};
use std::borrow::Cow;

const MINUTE: f64 = 60_000.0;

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
    let view = |choice: &WorkflowGateChoice| WorkflowGateChoiceView {
        id: choice.id.clone(),
        label: choice.label.clone(),
        color: choice.color,
        comment: choice.comment,
        origin: rt::Origin::new(),
    };
    config.choices.iter().map(view).collect()
}

/// The person phase's deadline: `timeout.minutes` from its start, else the 7-day maximum.
pub fn person_deadline(phase_started_at: Date, timeout: Option<&WorkflowGateTimeout>) -> Date {
    let max = WORKFLOW_LIMITS.gate_person_phase_max_minutes as f64;
    let minutes = timeout.filter(|timeout| timeout.minutes > 0.0).map_or(max, |timeout| timeout.minutes.min(max));
    Date::new(phase_started_at.get_time() + minutes * MINUTE)
}

/// The agent phase's deadline: `max_minutes` from its start (default 60, at most the agent block's maximum).
pub fn agent_deadline(phase_started_at: Date, max_minutes: Option<i64>) -> Date {
    let minutes = max_minutes.filter(|minutes| *minutes > 0).unwrap_or(WORKFLOW_LIMITS.gate_agent_phase_default_minutes);
    Date::new(phase_started_at.get_time() + minutes.min(WORKFLOW_LIMITS.agent_max_minutes.max) as f64 * MINUTE)
}

/// The block's wait for a gate record, with the executor's extras.
pub fn waiting_on_for(gate: &WorkflowGateState, extras: &GateExtras) -> GateWaitingOn {
    let phase_started_at = gate.phase_started_at.clone().unwrap_or_else(|| gate.opened_at.clone());
    GateWait {
        gate_id: gate.gate_id.clone(),
        opened_at: gate.opened_at.clone(),
        phase: gate.phase,
        phase_deadline_at: gate
            .phase_deadline_at
            .clone()
            .unwrap_or_else(|| person_deadline(Date::parse(&phase_started_at), None).to_iso_string().unwrap_or_default()),
        phase_started_at,
        decider: GateWaitDecider { kind: gate.decider.kind, label: gate.decider.label.clone() },
        decider_session_id: gate.decider.session_id.clone(),
        escalated_at: gate.escalated_at.clone(),
        agent: extras.agent.clone(),
        reminders: extras.reminders,
        turn_ended: extras.turn_ended.filter(|ended| *ended),
        launcher: extras.launcher.clone(),
        loop_limit: extras.loop_limit.clone(),
        extra: Map::new(),
    }
}

/// The extras a persisted gate wait carries; empty for any other wait.
pub fn extras_of(waiting_on: Option<&WaitingOn>) -> GateExtras {
    let Some(wait) = waiting_on.and_then(WaitingOn::as_gate) else { return GateExtras::default() };
    GateExtras {
        agent: wait.agent.clone(),
        reminders: wait.reminders,
        turn_ended: wait.turn_ended.filter(|ended| *ended),
        launcher: wait.launcher.clone(),
        loop_limit: wait.loop_limit.clone(),
    }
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
    let mut counts = GateCounts::default();
    for gate in gates.into_iter().flat_map(IndexMap::values).filter(|gate| is_waiting(gate)) {
        counts.pending += 1;
        if gate.phase == WorkflowGatePhase::Person && gate.test != Some(true) {
            counts.person += 1;
        }
    }
    counts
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
    fn own_keys(&self) -> &'static [&'static str] {
        &["statusCode", "code", "name"]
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
    let person = |kind, label: String| GateActor::Person { decided_by: WorkflowGateDecidedBy { kind, label, ..Default::default() } };
    let agent = match principal {
        CallerPrincipal::Agent(agent) => agent,
        CallerPrincipal::External { .. } => {
            return Ok(person(WorkflowGateDecidedByKind::External, format!("{PERSON_LABEL} (MCP client)")));
        }
        CallerPrincipal::User => return Ok(person(WorkflowGateDecidedByKind::Human, PERSON_LABEL.into())),
    };
    let refuse = |message: &str| Err(GateRefusal::new(403, WorkflowErrorCode::GateNotDecider, message).into());
    let kind = match gate.decider.kind {
        WorkflowGateDeciderKind::Agent => WorkflowGateDecidedByKind::Agent,
        WorkflowGateDeciderKind::Launcher => WorkflowGateDecidedByKind::Launcher,
        // Never the decider's label: another project's chat title is not this chat's to read.
        WorkflowGateDeciderKind::Human | WorkflowGateDeciderKind::Unknown(_) => return refuse(GATE_NOT_DECIDER_MESSAGE),
    };
    if gate.decider.session_id.as_ref() != Some(&agent.thread_id) {
        return refuse(GATE_NOT_DECIDER_MESSAGE);
    }
    if gate.phase != WorkflowGatePhase::Agent && is_waiting(gate) {
        return refuse("This gate was handed to the person (escalated): only they may decide it now. End your turn.");
    }
    let session_id = Some(agent.thread_id.clone());
    Ok(GateActor::Decider { decided_by: WorkflowGateDecidedBy { kind, label: gate.decider.label.clone(), session_id, ..Default::default() } })
}

fn invalid(message: impl Into<String>) -> rt::Error {
    GateRefusal::new(400, WorkflowErrorCode::InvalidRequest, message).into()
}

/// The comment as kept: trimmed, `None` when empty; too long is a [`GateRefusal`]. That it is a string is checked where the request's JSON
/// is read (the route).
pub fn normalize_comment(comment: Option<&str>) -> Result<Option<String>> {
    let Some(comment) = comment else { return Ok(None) };
    let trimmed = str16::trim(comment);
    if str16::len(trimmed) > GATE_COMMENT_MAX_CHARS {
        return Err(invalid(format!("A comment is at most {GATE_COMMENT_MAX_CHARS} characters.")));
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

/// A decision a request asks for, checked against the gate's choices and comment rules ([`GateRefusal`]).
pub fn decision_from(gate: &WorkflowGateState, request: &DecideWorkflowGateRequest, actor: &GateActor, now: Date) -> Result<WorkflowGateDecision> {
    let Some(choice) = gate.choices.iter().find(|candidate| Some(&candidate.id) == request.choice.as_ref()) else {
        let ids: Vec<&str> = gate.choices.iter().map(|choice| choice.id.as_str()).collect();
        return Err(invalid(format!("choice must be one of: {}.", ids.join(", "))));
    };
    let comment = normalize_comment(request.comment.as_deref())?;
    if comment.is_none() && actor.is_decider() {
        return Err(invalid("An agent must explain its decision: pass comment (why this choice)."));
    }
    if comment.is_none() && choice.comment == WorkflowGateCommentMode::Required {
        return Err(invalid(format!("\"{}\" needs a comment.", choice.label)));
    }
    Ok(WorkflowGateDecision { choice: choice.id.clone(), comment, decided_by: actor.decided_by().clone(), decided_at: now.to_iso_string()?, ..Default::default() })
}

/// [`clip_chars`]'s and [`clip_bytes`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clipped {
    pub text: String,
    pub clipped: bool,
}

/// Text clipped to `max` characters (code points), with an ellipsis.
pub fn clip_chars(text: &str, max: usize) -> Clipped {
    if text.chars().count() <= max {
        return Clipped { text: text.to_owned(), clipped: false };
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    Clipped { text: format!("{kept}…"), clipped: true }
}

/// Text clipped to `max_bytes` UTF-8 bytes (never splitting a character), with an ellipsis line.
pub fn clip_bytes(text: &str, max_bytes: usize) -> Clipped {
    if text.len() <= max_bytes {
        return Clipped { text: text.to_owned(), clipped: false };
    }
    let note = "\n\n… (cut)";
    let end = text.floor_char_boundary(max_bytes.saturating_sub(note.len()));
    Clipped { text: format!("{}{note}", &text[..end]), clipped: true }
}
