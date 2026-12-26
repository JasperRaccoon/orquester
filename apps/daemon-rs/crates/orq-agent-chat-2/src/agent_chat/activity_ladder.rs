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
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentChatSessionSummaryFields;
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
    todo!()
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
    todo!()
}
