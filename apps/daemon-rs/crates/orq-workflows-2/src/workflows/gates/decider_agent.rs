//! Port of apps/daemon/src/workflows/gates/decider-agent.ts
//!
//! Gates (spec 2026-11-10 §6.3): the reviewer agent. It runs on the agent block's own machinery: the agent executor, handed a
//! synthetic agent node built from the gate's decider (its chain, accounts, Agent Profile, unattended, `maxMinutes` = what is left of
//! the agent phase) under the gate's own node id, so its chat's owner names the gate's node. The executor's agent wait is kept inside
//! the gate's (`GateWait::agent`), so a restart resumes the reviewer exactly like an agent block. The one reminder is a follow-up turn
//! into the same chat (`session: continue`, the chat found through the gate's own name in the expression context). In a loop's later
//! pass the reviewer gets the gate's `ctx.loop`, so the loop's session option applies.
use orq_api_5::api_pkg::{AgentChainEntry, AgentPrompt, WorkflowGateState, WorkflowNode};
use orq_config_3::config_pkg::WorkflowGateDecider;
use orq_workflows_1::workflows::contracts::{AgentWait, NodeExecutionContext, NodeExecutor, NodeResult};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{ErrorClass, LocalBoxFuture, Result};
use std::borrow::Cow;
use std::rc::Rc;

/// The agent executor's resume state, as the gate's wait keeps it.
pub type AgentResume = AgentWait;

/// A gate's decider, when it is an agent.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewerDecider {
    pub prompt: AgentPrompt,
    pub chain: Vec<AgentChainEntry>,
    pub profile_id: Option<String>,
    pub max_minutes: i64,
}
impl ReviewerDecider {
    /// The decider, when it is an agent (TS: `decider.kind === "agent"`).
    pub fn of(decider: &WorkflowGateDecider) -> Option<Self> {
        let WorkflowGateDecider::Agent { prompt, chain, profile_id, max_minutes, .. } = decider else { return None };
        Some(Self { prompt: prompt.clone(), chain: chain.clone(), profile_id: profile_id.clone(), max_minutes: *max_minutes })
    }
}

/// Returned into the agent executor once the gate no longer needs it: nothing more is recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GateSettledError;
impl ErrorClass for GateSettledError {
    fn name(&self) -> Cow<'static, str> {
        "GateSettledError".into()
    }
    fn message(&self) -> String {
        "The gate was decided; the reviewer agent's state is no longer recorded.".into()
    }
}

rt::string_enum! {
    /// Which turn of the reviewer runs.
    pub enum ReviewerMode {
        New = "new",
        /// The follow-up turn into [`ReviewerRunInput::session_id`].
        Reminder = "reminder",
    }
}

/// What [`run_reviewer`] takes.
#[derive(Clone)]
pub struct ReviewerRunInput {
    /// The gate block's own execution.
    pub ctx: Rc<NodeExecutionContext>,
    /// The agent blocks' executor.
    pub agent: Rc<dyn NodeExecutor>,
    pub decider: ReviewerDecider,
    /// The gate's record when the turn starts.
    pub gate: WorkflowGateState,
    pub mode: ReviewerMode,
    pub session_id: Option<String>,
    /// The agent phase's deadline.
    pub deadline_at: Date,
    pub resume: Option<AgentResume>,
    /// Aborting interrupts the reviewer's turn (the agent executor's cancel).
    pub signal: AbortSignal,
    /// Persist the agent's resume state inside the gate's wait (`None` clears it).
    pub persist: Rc<dyn Fn(Option<AgentResume>) -> LocalBoxFuture<'static, Result<()>>>,
    /// The reviewer's chat changed (created, or a failover's new one): it is the assigned decider now.
    pub on_session: Rc<dyn Fn(&str)>,
    /// True once the gate no longer waits for the reviewer.
    pub settled: Rc<dyn Fn() -> bool>,
}

/// The synthetic agent node. Reads `ctx`, `decider`, `gate`, `mode` and `deadline_at`; fails when the agent config schema refuses them.
pub fn reviewer_node(input: &ReviewerRunInput, now: Date) -> Result<WorkflowNode> {
    todo!("{} {}", input.mode, now.get_time())
}

/// Run (or resume) the reviewer agent's turn; resolves with the agent executor's result.
pub async fn run_reviewer(input: ReviewerRunInput) -> Result<NodeResult> {
    todo!("{}", input.mode)
}
