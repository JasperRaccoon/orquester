//! Port of apps/daemon/src/workflows/gates/decider-agent.ts
//!
//! Gates: the reviewer agent. It runs on the agent block's own machinery: the agent executor, handed a
//! synthetic agent node built from the gate's decider (its chain, accounts, Agent Profile, unattended, `maxMinutes` = what is left of
//! the agent phase) under the gate's own node id, so its chat's owner names the gate's node. The executor's agent wait is kept inside
//! the gate's (`GateWait::agent`), so a restart resumes the reviewer exactly like an agent block. The one reminder is a follow-up turn
//! into the same chat (`session: continue`, the chat found through the gate's own name in the expression context). In a loop's later
//! pass the reviewer gets the gate's `ctx.loop`, so the loop's session option applies.
use super::prompts::{reviewer_prompt, reviewer_reminder};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentChainEntry, AgentPrompt, ExpressionContext, ExpressionNodeState, RenderResult, RenderValueResult, WORKFLOW_LIMITS, WorkflowGateState,
    WorkflowNode,
};
use orq_config_3::config_pkg::{AGENT_CONFIG_SCHEMA, AgentBlockConfig, WorkflowGateDecider};
use orq_workflows_1::workflows::contracts::{
    AgentWait, LiveInput, NodeExecutionContext, NodeExecutionHost, NodeExecutor, NodeResult, NodeRunPatch, WaitingOn,
};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Error, ErrorClass, LocalBoxFuture, Result, json};
use serde_json::json;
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
}
impl ReviewerDecider {
    /// The decider, when it is an agent (TS: `decider.kind === "agent"`).
    pub fn of(decider: &WorkflowGateDecider) -> Option<Self> {
        let WorkflowGateDecider::Agent { prompt, chain, profile_id, .. } = decider else { return None };
        Some(Self { prompt: prompt.clone(), chain: chain.clone(), profile_id: profile_id.clone() })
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

/// Minutes of the agent phase left, as the reviewer's `maxMinutes` (at least 1).
fn minutes_left(deadline_at: Date, now: Date) -> i64 {
    let left = ((deadline_at.get_time() - now.get_time()) / 60_000.0).ceil() as i64;
    left.min(WORKFLOW_LIMITS.agent_max_minutes.max).max(1)
}

/// The synthetic agent node. Reads `ctx`, `decider`, `gate`, `mode` and `deadline_at`; fails when the agent config schema refuses them.
pub fn reviewer_node(input: &ReviewerRunInput, now: Date) -> Result<WorkflowNode> {
    let ReviewerRunInput { ctx, decider, gate, mode, .. } = input;
    let max_minutes = minutes_left(input.deadline_at, now);
    let (prompt, session) = match mode {
        ReviewerMode::New => (reviewer_prompt(decider, gate, &ctx.workflow.name, max_minutes, None), json!({ "kind": "new" })),
        ReviewerMode::Reminder => (reviewer_reminder(gate), json!({ "kind": "continue", "fromNode": ctx.node.name })),
    };
    let mut config = json!({
        "prompt": prompt,
        "session": session,
        "chain": decider.chain,
        "autonomyNote": true,
        "whenOnlyWatchLoopsRemain": "finish",
        "whenAllBurnt": { "kind": "fail" },
        "maxMinutes": max_minutes,
    });
    if let Some(profile_id) = &decider.profile_id {
        config["profileId"] = profile_id.as_str().into();
    }
    let config: AgentBlockConfig = AGENT_CONFIG_SCHEMA.parse_as(&config)?;
    Ok(WorkflowNode {
        id: ctx.node.id.clone(),
        name: ctx.node.name.clone(),
        position: ctx.node.position.clone(),
        disabled: None,
        notes: None,
        retry: None,
        timeout_minutes: None,
        project_override: None,
        config: config.into(),
        extra: json::Map::new(),
    })
}

/// What the reviewer's executor asks goes to the gate block's own execution, its records kept inside the gate's.
struct ReviewerHost(ReviewerRunInput);

#[async_trait(?Send)]
impl NodeExecutionHost for ReviewerHost {
    fn render(&self, template: &str) -> RenderResult {
        self.0.ctx.render(template)
    }
    fn render_value(&self, template: &str) -> RenderValueResult {
        self.0.ctx.render_value(template)
    }
    fn expression_context(&self) -> ExpressionContext {
        let mut context = self.0.ctx.expression_context();
        if let (ReviewerMode::Reminder, Some(session_id)) = (self.0.mode, &self.0.session_id) {
            // `session: continue` reads the chat to continue from `nodes.<fromNode>.output.sessionId`.
            let output = Some(json!({ "sessionId": session_id }));
            context.nodes.insert(self.0.ctx.node.name.clone(), ExpressionNodeState { output, status: "succeeded".into(), error: None });
        }
        context
    }
    async fn set_waiting_on(&self, waiting_on: Option<WaitingOn>) -> Result<()> {
        if (self.0.settled)() {
            return Err(GateSettledError.into());
        }
        let wait = match waiting_on {
            None => None,
            Some(WaitingOn::Agent(wait)) => Some(wait),
            Some(other) => return Err(Error::new(format!("The reviewer agent recorded a \"{}\" wait.", other.kind()))),
        };
        (self.0.persist)(wait).await
    }
    fn own_redact_secrets(&self, template: Option<&str>) -> IndexMap<String, String> {
        self.0.ctx.own_redact_secrets(template)
    }
    fn update(&self, patch: NodeRunPatch) {
        if (self.0.settled)() {
            return;
        }
        if let Some(session_id) = patch.session_id.as_deref().filter(|id| !id.is_empty()) {
            (self.0.on_session)(session_id);
        }
        // The gate block shows its reviewer's chat, account selection, hops and activity.
        self.0.ctx.update(NodeRunPatch { waiting_until: None, ..patch });
    }
    async fn attempt_dir(&self) -> Result<String> {
        self.0.ctx.attempt_dir().await
    }
    fn live_inputs(&self) -> Vec<LiveInput> {
        self.0.ctx.live_inputs()
    }
}

/// Run (or resume) the reviewer agent's turn; resolves with the agent executor's result.
pub async fn run_reviewer(input: ReviewerRunInput) -> Result<NodeResult> {
    let node = reviewer_node(&input, input.ctx.services.clock.now())?;
    let max_minutes = node.config_of::<AgentBlockConfig>().map_or(0, |config| config.max_minutes);
    let (ctx, agent) = (input.ctx.clone(), input.agent.clone());
    let sub = NodeExecutionContext {
        node: Rc::new(node),
        signal: input.signal.clone(),
        timeout_ms: max_minutes as f64 * 60_000.0,
        // A gate a loop runs again: its reviewer follows the loop's session option like an agent block of the reset
        // set, `continue` in its previous pass's chat (the gate block's recorded `session_id`), else a new chat with the previous pass's
        // decision. Not the reminder: that turn always goes into this pass's own chat.
        r#loop: ctx.r#loop.clone().filter(|_| input.mode == ReviewerMode::New),
        resume_from: input.resume.clone().map(WaitingOn::Agent),
        host: Rc::new(ReviewerHost(input)),
        ..(*ctx).clone()
    };
    agent.execute(Rc::new(sub)).await
}
