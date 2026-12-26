//! Port of apps/daemon/src/agent-chat/activity-ladder.ts
//!
//! The ONE activity ladder of spec §6.4: "this ladder, and no per-surface variant of it".
//!
//! Ported from T3 Code (MIT): `packages/shared/src/agentAwareness.ts:76-113` (the ladder and both race fallbacks) and
//! `apps/web/src/components/Sidebar.logic.ts:835-864` (error outranks lingering background liveness; working vs monitoring).
//!
//! `session.activity` keeps its three states, so a surface that wants to say "Monitoring" reads `background_liveness` off the
//! summary rather than inventing a fourth state. The `goal-continuing` rung is Orquester's own (goals §4.7) and follows the
//! liveness rungs' rule: work that is still going on is never "finished".
use orq_api_5::api_pkg::{SessionActivityState, SessionAttention};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatSessionSummaryFields, BackgroundLiveness, ThreadSessionStatus, TurnState};
use serde::{Deserialize, Serialize};

rt::string_enum! {
    /// Which rung the ladder stopped on. Carried beside the three-state result so the push gate can pick its copy and the status
    /// line can label a monitoring thread without re-deriving anything.
    pub enum ChatActivityRung {
        Approval = "approval",
        Question = "question",
        Error = "error",
        Starting = "starting",
        Running = "running",
        /// Between two turns of a goal the provider drives by itself (goals §4.7): the latest turn settled, and the next one is
        /// the provider's to start.
        GoalContinuing = "goal-continuing",
        /// A settled turn left an unimplemented plan proposal on the table.
        PlanReady = "plan-ready",
        BackgroundWorking = "background-working",
        Monitoring = "monitoring",
        Completed = "completed",
        /// Nothing in the summary says anything yet: a brand-new tab.
        Unknown = "unknown",
    }
}

/// What the ladder answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatActivityResolution {
    pub rung: ChatActivityRung,
    pub state: SessionActivityState,
    pub attention: Option<SessionAttention>,
}

/// The rung, activity state and attention a set of summary fields stands for.
pub fn resolve_chat_activity(fields: &AgentChatSessionSummaryFields) -> ChatActivityResolution {
    use ChatActivityRung as Rung;
    use SessionActivityState::{Idle, Waiting, Working};
    use SessionAttention::{Finished, NeedsInput};
    let at = |rung, state, attention| ChatActivityResolution { rung, state, attention };
    let turn = fields.latest_turn.as_ref().and_then(Option::as_ref);
    let turn_state = turn.map(|t| t.state);
    let session = fields.chat_session_status;
    let liveness = fields.background_liveness.flatten();
    // Trust the host's continuation flag, including a goal awaiting resume after a restart.
    let goal_continues = fields.goal.as_ref().and_then(Option::as_ref).is_some_and(|goal| goal.continuing);

    if fields.has_pending_approvals == Some(true) {
        return at(Rung::Approval, Waiting, Some(NeedsInput));
    }
    if fields.has_pending_user_input == Some(true) {
        return at(Rung::Question, Waiting, Some(NeedsInput));
    }
    // A failed turn does not by itself end a continuing goal: continuation is the provider's, at every turn's end, interrupted
    // ones included (Codex fixtures README, observation 23), so what ends it is the goal's own status. A provider that stops its
    // goal says so in a goal update, which ends `continuing`, and this rung then shows the failure. An errored session likewise,
    // while the host still reports the goal continuing: that is the restart gap of goals §5.5, and the host ends it either way.
    if (session == Some(ThreadSessionStatus::Error) || turn_state == Some(TurnState::Failed)) && !goal_continues {
        return at(Rung::Error, Idle, Some(Finished));
    }
    if session == Some(ThreadSessionStatus::Starting) {
        return at(Rung::Starting, Working, None);
    }
    if session == Some(ThreadSessionStatus::Running) || matches!(turn_state, Some(TurnState::Running | TurnState::Pending)) {
        return at(Rung::Running, Working, None);
    }
    if goal_continues {
        return at(Rung::GoalContinuing, Working, None);
    }
    // A settled plan needs a decision even after switching out of plan mode, and outranks lingering background work. Pending
    // input and running turns have already returned above (T3: Sidebar.logic.ts:1049-1066).
    let stamped = |stamp: &Option<String>| stamp.as_deref().is_some_and(|s| !s.is_empty());
    if fields.has_actionable_proposed_plan == Some(true) && turn.is_some_and(|t| stamped(&t.started_at) && stamped(&t.completed_at)) {
        return at(Rung::PlanReady, Waiting, Some(NeedsInput));
    }
    if liveness == Some(BackgroundLiveness::Working) {
        return at(Rung::BackgroundWorking, Working, None);
    }
    if liveness == Some(BackgroundLiveness::Monitoring) {
        // Deliberately no "finished" stamp: work is still live in the thread.
        return at(Rung::Monitoring, Idle, None);
    }
    if turn_state == Some(TurnState::Completed) {
        return at(Rung::Completed, Idle, Some(Finished));
    }
    // Race fallback 1: `interrupted` + a completion timestamp means it finished, whatever the state column says.
    if turn.is_some_and(|t| t.state == TurnState::Interrupted && t.completed_at.is_some()) {
        return at(Rung::Completed, Idle, Some(Finished));
    }
    // Race fallback 2: a live session at `ready`/`idle` with nothing pending and nothing running: the agent finished and is
    // waiting for the next prompt.
    if matches!(session, Some(ThreadSessionStatus::Ready | ThreadSessionStatus::Idle)) {
        return at(Rung::Completed, Idle, Some(Finished));
    }
    at(Rung::Unknown, Idle, None)
}

rt::string_enum! {
    /// The push kinds a chat thread produces. `plan-ready` is its own kind: a finished turn that left a plan on the table is
    /// neither blocked ("needs your input") nor finished.
    pub enum ChatPushType {
        NeedsInput = "needs-input",
        Finished = "finished",
        PlanReady = "plan-ready",
    }
}

/// The push a set of fields produces, with §6.4's hard suppression: never a "finished" push while `background_liveness` is
/// non-null (the `error` rung outranks liveness, so an errored thread whose watch loop still runs would push otherwise).
pub fn push_type_for_fields(fields: &AgentChatSessionSummaryFields) -> Option<ChatPushType> {
    use ChatActivityRung as Rung;
    match resolve_chat_activity(fields).rung {
        Rung::Approval | Rung::Question => Some(ChatPushType::NeedsInput),
        Rung::PlanReady => Some(ChatPushType::PlanReady),
        Rung::Completed | Rung::Error => fields.background_liveness.flatten().is_none().then_some(ChatPushType::Finished),
        _ => None,
    }
}

#[cfg(test)]
#[path = "activity_ladder_test.rs"]
mod activity_ladder_test;
