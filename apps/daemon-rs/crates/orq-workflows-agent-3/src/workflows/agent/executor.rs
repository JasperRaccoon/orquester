//! Port of apps/daemon/src/workflows/agent/executor.ts
//!
//! The agent block.
//!
//! One block = one resumable state machine. Every phase that has a side effect persists its `WaitingOn {kind:"agent", …}` FIRST (the command id
//! minted and written before its POST), so a daemon restart at any point re-enters the right phase with the same ids (the host's receipts dedupe
//! a re-posted command) and the same baseline. The phases are [`AgentPhase`]'s.
//!
//! The invariant: a usage limit or an auth failure never fails the block while an eligible candidate remains in its chain.
use super::loop_turn::{LoopSessionChoice, LoopSessionHost, LoopSessionInput, LoopTurnMode, choose_loop_session, loop_template, new_chat_note};
use super::secret_text::{protect_secrets, reveal_secrets, secret_expression_marker};
use super::step_report::{no_report_message, reminder_message, report_handle, report_output_fields, with_step_protocol};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    AccountSelectionChoice, AccountSelectionDecision, AccountSkip, AccountSkipReason, AgentFailureReason, AgentHop, AgentHopVia,
    SYSTEM_ACCOUNT_ID, SessionSummary, WORKFLOW_LIMITS, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowNodeType, WorkflowSessionOwner,
    report_required,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountFailureReason, ActivityFailureReason, AgentChatCommandName, ProviderOptionSelection, ProviderOptionSelectionValue,
    SETTLED_TURN_STATES, ThreadItem, ThreadMessageRole, ThreadSnapshotPayload, assistant_text_for_turn, build_plan_implementation_prompt,
    failure_reason_of_activity, latest_context_window_tokens, re_emitted_assistant_copies, repairs_re_emitted_assistant_copies,
};
use orq_chat_client_1::chat_client::{
    DaemonApi, SendCommandName, SendCommandOptions, ToolError, list_sessions, read_thread, send_command,
};
use orq_config_3::config_pkg::{
    AccountCooldownReason, AccountPolicy, AgentBlockConfig, AgentChainEntry, AgentModelOption, AgentModelOptionValue, AgentSessionMode,
    AgentWhenAllBurnt, workflows::read_account_policy,
};
use orq_mcp_7::workflows::agent::create::{
    AgentCatalog, CreateBodyInput, build_create_body, create_session, find_owned_session, profile_refusal_message, render_session_title,
    session_title,
};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, AgentWait, AgentWaitCommand, Clock, CooldownStore, MintId, NodeExecutionContext, NodeExecutor, NodeResult, NodeRunPatch,
    PromptRenderer, UsageReader, WaitingOn,
};
use orq_workflows_2::workflows::run_context::sleep_until;
use orq_workflows_agent_1::workflows::agent::failover::{
    AccountFailure, AgentCandidate, CandidateCheck, FailoverDeps, FailoverMemory, PickResult, ResetWaitInput, candidate_key, cool_down, describe_hops,
    hop_cap_reached, is_accountful, pick_candidate, reset_wait_until,
};
use orq_workflows_agent_1::workflows::agent::families::cooldown_subject;
use orq_workflows_agent_1::workflows::agent::prompt::{
    ClippedText, HandoffMessagesBudgetInput, HandoffPromptInput, RenderVariablesInput, build_handoff_prompt, clip_utf8,
    continue_after_reset_message, continue_message, handoff_messages_budget, prompt_source, render_expressions, render_variables,
    with_autonomy_note,
};
use orq_workflows_agent_1::workflows::agent::select::describe_skips;
use orq_workflows_agent_2::workflows::agent::classify::{AgentBaseline, parse_baseline, take_baseline};
use orq_workflows_agent_2::workflows::agent::watch::{
    GoalResumeWait, IdleWaitResult, WaitForIdleInput, WatchInput, WatchOutcome, autonomous_answers, autonomous_decision, observe, wait_for_idle, watch_agent,
};
use rt::date::{self, Date};
use rt::serde_ext::{lenient, lenient_vec};
use rt::{Error, ErrorClass, Result, crypto, intl, json, num, sort, str16};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// The agent block's output.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentBlockOutput {
    /// The parent's final assistant text of the latest settled turn, ≤ `WORKFLOW_LIMITS.max_agent_text_bytes`.
    pub text: String,
    pub session_id: String,
    pub agent: String,
    pub model: String,
    pub account_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub duration_ms: i64,
    pub hops: Vec<AgentHop>,
    /// `Some(true)` only when `text` was cut at the cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_truncated: Option<bool>,
    /// The reported outcome id (a block with `outcomes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The report's summary (a block with `outcomes` / `outputs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The reported typed values (a block with `outputs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map<String, Value>>,
}

rt::string_enum! {
    /// Where the block is (`WaitingOn.phase`).
    #[derive(Default)]
    pub enum AgentPhase {
        /// Choose the first candidate and render the prompt; no side effect yet.
        #[default]
        Selecting = "selecting",
        /// `POST /api/sessions` for `next` (idempotent through the session's `owner`).
        Creating = "creating",
        /// `POST …/turn {commandId, input, interactionMode:"default"}` (baseline persisted with it).
        Sending = "sending",
        /// The unattended watcher from the persisted baseline.
        Watching = "watching",
        /// `POST …/answer | …/approval` for an open request, then back to watching.
        Answering = "answering",
        /// `POST …/interrupt {commandId}` (no turnId), for a failover or a timeout.
        Interrupting = "interrupting",
        /// Until the session is idle (no turn, request, queued turn or background work).
        WaitingIdle = "waiting-idle",
        /// Pick the next candidate: same entry → switching; else handing-off.
        FailingOver = "failing-over",
        /// `POST …/account {commandId, accountId}`, then the continue message.
        Switching = "switching",
        /// Build the handoff prompt (last messages + git status), then creating.
        HandingOff = "handing-off",
        /// Every candidate is burnt and `whenAllBurnt` waits: until the earliest reset.
        WaitingReset = "waiting-reset",
        /// Read the final answer (before anything could close the tab) and finish. A block that declares outcomes/outputs (step_report.rs) needs
        /// the agent's report here: with none, ONE reminder turn goes back through `sending` (`reminder_sent` persisted with it), and a second
        /// report-less settle fails the block `no_report`.
        Output = "output",
    }
}

rt::string_enum! {
    /// Why the block interrupts its session.
    pub enum AgentInterruptReason { Failover = "failover", Timeout = "timeout" }
}

/// How long to wait for a session to go idle after an interrupt (then once more, then hand off).
const IDLE_WAIT_MS: f64 = 120_000.0;
/// The pause before retrying a daemon call that answered HOST_UNAVAILABLE.
const RETRY_MS: f64 = 5_000.0;

/// A plan card is implemented at most this many times per block; after that the plan is the answer.
const MAX_PLAN_IMPLEMENTATIONS: i64 = 5;

/// What the agent block runs on.
#[derive(Clone)]
pub struct AgentExecutorDeps {
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub prompts: Rc<dyn PromptRenderer>,
    pub clock: Rc<dyn Clock>,
    pub mint_id: MintId,
}

/// Everything the block persists in `WaitingOn.state`. One that does not deserialize (another `v`, an unknown phase, no start or
/// deadline, no chain, an unreadable baseline) is not one this version wrote; TS only casts the rest, so any other field may be missing, and an odd
/// one costs only itself.
///
/// One execution owns its state (`&mut`); only `memory` is a cell, because the failover functions share it across their awaits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBlockState {
    /// Always 1.
    #[serde(deserialize_with = "version_1")]
    pub v: i64,
    pub phase: AgentPhase,
    pub started_at: String,
    /// Wall clock: `maxMinutes` from the start, pushed out by every wait for a reset.
    pub deadline_at: String,
    /// The prompt after `{{…}}` (before `{variables}`). Like `prompt`, `pending_input` and `command_body.input`, it never holds a secret's value:
    /// each is kept with the secret's marker (`protect_secrets`) and revealed only in the body POSTed (this state lands in `run.json`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The original rendered prompt, without the autonomy note (secrets as markers).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub warnings: Vec<String>,
    /// The chain failover walks: the block's own, or, continuing a session, the creating block's.
    #[serde(deserialize_with = "chain")]
    pub chain: Vec<AgentChainEntry>,
    /// The Agent Profile of the chat this block continues (`Some(None)`: Global): a handoff's new chat keeps it. Absent: the block's own.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub continued_profile_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub current: Option<AgentCandidate>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub next: Option<AgentCandidate>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub hop_via: Option<AgentHopVia>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The latest turn of the session when this block first sent into it (the output never reads before it); `Some(None)`: it had none.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub session_start_turn_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub known_session_ids: Vec<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub creating_since: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub pending_input: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command: Option<AgentWaitCommand>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command_body: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "baseline", skip_serializing_if = "Option::is_none")]
    pub baseline: Option<AgentBaseline>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub answered: Vec<String>,
    /// The goal a busy account switch paused, while the block waits for it to go on.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub goal_resume: Option<GoalResumeWait>,
    #[serde(default, deserialize_with = "lenient")]
    pub plans_implemented: i64,
    #[serde(default = "empty_memory", deserialize_with = "memory")]
    pub memory: RefCell<FailoverMemory>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub hops: Vec<AgentHop>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub selection: Option<AccountSelectionDecision>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interrupt_for: Option<AgentInterruptReason>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub idle_attempts: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub switch_retries: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub switch_refused: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub after_reset: bool,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub first_wait_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub wait_until: Option<String>,
    /// The one reminder to call `report_step_result` was sent. Absent = false.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub reminder_sent: Option<bool>,
    /// A later loop pass (`ctx.loop`): how it talks to its agent, chosen once before anything is sent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub loop_mode: Option<LoopTurnMode>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A state of another version is not read.
fn version_1<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<i64, D::Error> {
    match rt::serde_ext::int::deserialize(deserializer)? {
        1 => Ok(1),
        other => Err(serde::de::Error::custom(format!("agent block state version {other}"))),
    }
}

/// A baseline that is there but does not read (`null` too) makes the whole state unreadable.
fn baseline<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<AgentBaseline>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    parse_baseline(&value).map(Some).ok_or_else(|| serde::de::Error::custom("unreadable baseline"))
}

fn empty_memory() -> RefCell<FailoverMemory> {
    RefCell::new(orq_workflows_agent_1::workflows::agent::failover::empty_memory())
}

/// `null`, or anything that is no memory, is a new one.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<RefCell<FailoverMemory>, D::Error> {
    let memory: Option<FailoverMemory> = lenient(deserializer)?;
    Ok(memory.map_or_else(empty_memory, RefCell::new))
}

/// A `null` is there: the session had no turn, the chat no profile.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<Option<String>>, D::Error> {
    lenient(deserializer).map(Some)
}

/// Every entry keeps its place (candidates name their entry by index), whatever another build wrote in it.
fn chain<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Vec<AgentChainEntry>, D::Error> {
    Ok(Vec::<Value>::deserialize(deserializer)?.into_iter().map(chain_entry).collect())
}

fn chain_entry(entry: Value) -> AgentChainEntry {
    json::from_ref(&entry).unwrap_or_else(|_| {
        let text = |key: &str| json::get_str(&entry, &[key]).unwrap_or_default().to_owned();
        let options = entry.get("options").and_then(Value::as_array);
        let known = ["agent", "model", "options", "accounts"];
        AgentChainEntry {
            agent: text("agent"),
            model: text("model"),
            options: options.map(|options| options.iter().filter_map(|option| json::from_ref(option).ok()).collect()),
            accounts: read_account_policy(entry.get("accounts")).unwrap_or_default(),
            extra: match entry {
                Value::Object(fields) => fields.into_iter().filter(|(key, _)| !known.contains(&key.as_str())).collect(),
                _ => Map::new(),
            },
        }
    })
}

/// The executor of the `agent` blocks.
pub fn create_agent_executor(deps: AgentExecutorDeps) -> Rc<dyn NodeExecutor> {
    Rc::new(AgentExecutor(deps))
}

struct AgentExecutor(AgentExecutorDeps);

#[async_trait(?Send)]
impl NodeExecutor for AgentExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Agent
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        let config = ctx.config::<AgentBlockConfig>()?.clone();
        let state = match &ctx.resume_from {
            None => initial_state(&config, self.0.clock.now())?,
            Some(resume_from) => match parse_state(resume_from) {
                Some(state) => state,
                None => {
                    ctx.set_waiting_on(None).await?;
                    return Ok(NodeResult::failed(WorkflowBlockError::new(
                        WorkflowBlockErrorKind::Interrupted,
                        "The agent block's saved state could not be read after a restart.",
                    )));
                }
            },
        };
        AgentBlockRun::new(self.0.clone(), ctx, config, state)?.run().await
    }
}

// State

fn initial_state(config: &AgentBlockConfig, now: Date) -> Result<AgentBlockState> {
    let max_minutes = config.max_minutes.min(WORKFLOW_LIMITS.agent_max_minutes.max);
    Ok(AgentBlockState {
        v: 1,
        phase: AgentPhase::Selecting,
        started_at: now.to_iso_string()?,
        deadline_at: Date::new(now.get_time() + max_minutes as f64 * 60_000.0).to_iso_string()?,
        template: None,
        prompt: None,
        warnings: Vec::new(),
        chain: config.chain.clone(),
        continued_profile_id: None,
        current: None,
        next: None,
        hop_via: None,
        session_id: None,
        session_start_turn_id: None,
        known_session_ids: Vec::new(),
        creating_since: None,
        pending_input: None,
        command: None,
        command_id: None,
        command_body: None,
        baseline: None,
        answered: Vec::new(),
        goal_resume: None,
        plans_implemented: 0,
        memory: empty_memory(),
        hops: Vec::new(),
        selection: None,
        interrupt_for: None,
        idle_since: None,
        idle_attempts: 0,
        switch_retries: 0,
        switch_refused: false,
        after_reset: false,
        first_wait_at: None,
        wait_started_at: None,
        wait_until: None,
        reminder_sent: None,
        loop_mode: None,
        extra: Map::new(),
    })
}

/// The persisted state of a [`WaitingOn`], or `None` when it is not one this version wrote.
fn parse_state(waiting_on: &WaitingOn) -> Option<AgentBlockState> {
    json::from_value(Value::Object(waiting_on.as_agent()?.state.clone())).ok()
}

macro_rules! marker_error {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        struct $name;
        impl ErrorClass for $name {
            fn name(&self) -> Cow<'static, str> {
                "Error".into()
            }
            fn message(&self) -> String {
                String::new()
            }
            fn class_name(&self) -> Cow<'static, str> {
                stringify!($name).into()
            }
        }
    };
}
marker_error!(
    /// The run's signal aborted.
    Cancelled
);
marker_error!(
    /// `maxMinutes` ran out while waiting.
    DeadlinePassed
);

/// A fresh frame id for untrusted text this block inserts itself (the loop's feedback).
fn random_frame_id() -> String {
    crypto::random_hex(6)
}

// The run

/// What a phase answers: the block's result, or `None` to go on with the (new) phase.
type Step = Option<NodeResult>;

/// One execution of one block. Its `st` is only ever changed by the phase that runs.
struct AgentBlockRun {
    deps: AgentExecutorDeps,
    ctx: Rc<NodeExecutionContext>,
    config: AgentBlockConfig,
    st: AgentBlockState,
    api: Rc<dyn DaemonApi>,
    catalog: AgentCatalog,
    failover_deps: FailoverDeps,
}

impl AgentBlockRun {
    fn new(deps: AgentExecutorDeps, ctx: Rc<NodeExecutionContext>, config: AgentBlockConfig, st: AgentBlockState) -> Result<Self> {
        let api = ctx.services.chat.api()?;
        let failover_deps = FailoverDeps {
            usage: deps.usage.clone(),
            accounts: deps.accounts.clone(),
            cooldowns: deps.cooldowns.clone(),
            clock: deps.clock.clone(),
        };
        Ok(Self { catalog: AgentCatalog::new(api.clone()), api, failover_deps, deps, ctx, config, st })
    }

    fn now(&self) -> Date {
        self.deps.clock.now()
    }
    fn now_iso(&self) -> Result<String> {
        self.now().to_iso_string()
    }
    /// The chat this block works in. The phases that ask have one; a state without it asks for no chat at all.
    fn session_id(&self) -> String {
        self.st.session_id.clone().unwrap_or_default()
    }
    /// The candidate this block runs as, in the phases that have one.
    fn current(&self) -> Result<AgentCandidate> {
        self.st.current.clone().ok_or_else(|| Error::type_error("The agent block's state has no current candidate."))
    }

    async fn run(mut self) -> Result<NodeResult> {
        if self.ctx.resume_from.is_none() {
            self.persist().await?;
        } else {
            self.publish_live();
        }
        loop {
            let error = match self.steps().await {
                Ok(result) => return Ok(result),
                Err(error) => error,
            };
            if error.is::<Cancelled>() {
                return Ok(self.cancelled().await);
            }
            if !error.is::<DeadlinePassed>() {
                return Err(error);
            }
            if let Some(timed_out) = self.on_deadline().await? {
                return Ok(timed_out);
            }
        }
    }

    async fn steps(&mut self) -> Result<NodeResult> {
        loop {
            if self.ctx.signal.aborted() {
                return Ok(self.cancelled().await);
            }
            let result = if self.deadline_applies() && self.past_deadline() { self.on_deadline().await? } else { self.step().await? };
            if let Some(result) = result {
                return Ok(result);
            }
        }
    }

    fn deadline_applies(&self) -> bool {
        match self.st.phase {
            AgentPhase::WaitingReset | AgentPhase::Output => false,
            AgentPhase::Interrupting => self.st.interrupt_for != Some(AgentInterruptReason::Timeout),
            _ => true,
        }
    }

    fn past_deadline(&self) -> bool {
        self.now().get_time() >= date::parse(&self.st.deadline_at)
    }

    /// `maxMinutes` ran out: interrupt the work (persisted first), else fail at once.
    async fn on_deadline(&mut self) -> Result<Step> {
        if json::non_empty(self.st.session_id.as_deref()).is_none() {
            return self.timeout_result().await;
        }
        self.enter_interrupting(AgentInterruptReason::Timeout);
        self.persist().await?;
        Ok(None)
    }

    async fn step(&mut self) -> Result<Step> {
        match self.st.phase {
            AgentPhase::Selecting => self.selecting().await,
            AgentPhase::Creating => self.creating().await,
            AgentPhase::Sending => self.sending().await,
            AgentPhase::Watching => self.watching().await,
            AgentPhase::Answering => self.answering().await,
            AgentPhase::Interrupting => self.interrupting().await,
            AgentPhase::WaitingIdle => self.waiting_idle().await,
            AgentPhase::FailingOver => self.failing_over().await,
            AgentPhase::Switching => self.switching().await,
            AgentPhase::HandingOff => self.handing_off().await,
            AgentPhase::WaitingReset => self.waiting_reset().await,
            AgentPhase::Output => self.output().await,
        }
    }

    /// Persists the new phase and goes on with it.
    async fn enter(&mut self, phase: AgentPhase) -> Result<Step> {
        self.st.phase = phase;
        self.persist().await?;
        Ok(None)
    }

    // Phases

    async fn selecting(&mut self) -> Result<Step> {
        if let AgentSessionMode::Continue { from_node, .. } = &self.config.session {
            let from_node = from_node.clone();
            // A later loop pass keeps continuing the configured upstream chat, with the loop's text.
            if self.ctx.r#loop.is_some() {
                self.st.loop_mode = Some(LoopTurnMode::Continue);
            }
            return self.start_continue(&from_node).await;
        }
        if self.ctx.r#loop.is_some()
            && self.st.loop_mode.is_none()
            && let Some(continued) = self.start_loop_continue().await?
        {
            return Ok(continued);
        }
        if let Some(refused) = self.render_template() {
            return self.fail(WorkflowBlockErrorKind::Validation, refused, None).await;
        }
        self.catalog.invalidate();
        let pick = self.pick(0).await?;
        self.record_selection(pick.decision().clone());
        let c = match pick {
            PickResult::None { decision } => return self.exhausted(decision).await,
            PickResult::Chosen { candidate, .. } => candidate,
        };
        let prompt = match self.render_prompt(&c.agent, &c.model).await? {
            Ok(prompt) => prompt,
            Err(refused) => return self.fail(WorkflowBlockErrorKind::Expression, refused, None).await,
        };
        self.st.next = Some(c);
        self.st.pending_input = Some(self.protect(&self.first_message(&prompt)));
        self.st.hop_via = Some(AgentHopVia::Initial);
        self.st.creating_since = Some(self.now_iso()?);
        self.enter(AgentPhase::Creating).await
    }

    /// The first eligible candidate from chain entry `from` on, retried while the daemon is unavailable.
    async fn pick(&self, from: usize) -> Result<PickResult> {
        let check = async |c: AgentCandidate| self.catalog.check(c).await;
        self.transient(async || pick_candidate(&self.failover_deps, &self.st.chain, &self.st.memory, from, check).await, false).await
    }

    /// The original prompt, its `{variables}` rendered once per block; the inner `Err` is the message the block fails with.
    async fn render_prompt(&mut self, agent: &str, model: &str) -> Result<std::result::Result<String, String>> {
        if let Some(prompt) = &self.st.prompt {
            return Ok(Ok(prompt.clone()));
        }
        let labels = self.catalog.labels(agent, model).await;
        let input = RenderVariablesInput {
            prompts: self.deps.prompts.as_ref(),
            project_path: &self.ctx.project.path,
            time_zone: &self.ctx.workflow.settings.timezone,
            agent_label: Some(&labels.agent_label),
            model_label: Some(&labels.model_label),
        };
        let template = self.st.template.clone().unwrap_or_default();
        Ok(match render_variables(&template, input).await? {
            Ok(text) => {
                let prompt = self.protect(&text);
                self.st.prompt = Some(prompt.clone());
                Ok(prompt)
            }
            Err(reason) => Err(format!("The prompt's variables could not be rendered: {reason}")),
        })
    }

    /// `session.kind: "continue"`: a follow-up turn into the session an upstream block created.
    async fn start_continue(&mut self, from_node: &str) -> Result<Step> {
        let upstream = self.ctx.expression_context().nodes.swap_remove(from_node);
        let session_id = upstream.and_then(|upstream| upstream.output);
        let session_id = json::non_empty(session_id.as_ref().and_then(|output| json::get_str(output, &["sessionId"])));
        let Some(session_id) = session_id else {
            let refused = format!("\"{from_node}\" has no agent session to continue (it did not succeed in this run).");
            return self.fail(WorkflowBlockErrorKind::Validation, refused, None).await;
        };
        let creating = self.ctx.workflow.nodes.iter().find(|n| n.name == from_node && n.config_of::<AgentBlockConfig>().is_some());
        let chain = creating.and_then(|n| n.config_of::<AgentBlockConfig>()).unwrap_or(&self.config).chain.clone();
        let sessions = self.transient(async || list_sessions(self.api.as_ref(), None).await, false).await?;
        let Some(summary) = sessions.into_iter().find(|s| s.id == session_id) else {
            return self.fail(WorkflowBlockErrorKind::AgentError, format!("The session \"{from_node}\" created was closed."), None).await;
        };
        self.continue_session(summary, chain, &format!("the session \"{from_node}\" created")).await
    }

    /// A later loop pass with `session: "continue"`: a follow-up turn in its previous pass's chat; `None` (recording why, when it could
    /// not continue) for a new chat.
    async fn start_loop_continue(&mut self) -> Result<Option<Step>> {
        let ctx = self.ctx.clone();
        let Some(r#loop) = &ctx.r#loop else { return Ok(None) };
        let input = LoopSessionInput {
            r#loop,
            api: self.api.clone(),
            clock: self.deps.clock.clone(),
            signal: ctx.signal.clone(),
            logger: ctx.log.clone(),
        };
        let choice = choose_loop_session(input, self).await?;
        if ctx.signal.aborted() {
            return Err(Cancelled.into());
        }
        match choice {
            LoopSessionChoice::New { reason } => {
                self.st.loop_mode = Some(LoopTurnMode::New);
                if let Some(reason) = reason {
                    ctx.update(NodeRunPatch { session_note: Some(new_chat_note(&reason)), ..Default::default() });
                }
                Ok(None)
            }
            LoopSessionChoice::Continue { summary, .. } => {
                self.st.loop_mode = Some(LoopTurnMode::Continue);
                self.continue_session(*summary, self.config.chain.clone(), "its previous pass's session").await.map(Some)
            }
        }
    }

    /// The candidate a chat runs as (`thread`: as its thread reads), and the chain failover walks from it: the chat's agent first when `chain`
    /// lacks it.
    fn session_candidate(
        &self,
        summary: &SessionSummary,
        mut chain: Vec<AgentChainEntry>,
        thread: &ThreadSnapshotPayload,
    ) -> (AgentCandidate, Vec<AgentChainEntry>) {
        let agent = &summary.ref_id;
        let selection = &thread.head.model_selection;
        let options: Vec<AgentModelOption> = selection.options.iter().flatten().map(model_option).collect();
        let account_id = json::non_empty(summary.account_id.as_deref())
            .or(json::non_empty(Some(&thread.head.account_id)))
            .unwrap_or(SYSTEM_ACCOUNT_ID)
            .to_owned();
        let index = chain.iter().position(|e| e.agent == *agent && e.model == selection.model);
        let chain_index = index.or_else(|| chain.iter().position(|e| e.agent == *agent)).unwrap_or_else(|| {
            let entry = AgentChainEntry {
                agent: agent.clone(),
                model: selection.model.clone(),
                options: Some(options.clone()),
                accounts: AccountPolicy::default(),
                extra: Map::new(),
            };
            chain.insert(0, entry);
            0
        });
        let entry = AgentCandidate { chain_index, agent: agent.clone(), model: selection.model.clone(), options, ..Default::default() };
        (self.candidate_on(entry, account_id), chain)
    }

    /// The candidate that runs `entry`'s agent and model on `account_id`.
    fn candidate_on(&self, entry: AgentCandidate, account_id: String) -> AgentCandidate {
        let label = self.deps.accounts.list().accounts.into_iter().find(|a| a.id == account_id).map(|a| a.label);
        let system = || (account_id == SYSTEM_ACCOUNT_ID).then(|| "System".to_owned());
        let subject = cooldown_subject(&entry.agent, &entry.model, &account_id);
        AgentCandidate {
            chain_index: entry.chain_index,
            agent: entry.agent,
            model: entry.model,
            options: entry.options,
            account_label: label.filter(|label| !label.is_empty()).or_else(system),
            account_id,
            family: subject.family,
            cooldown_account: Some(subject.account),
            ..Default::default()
        }
    }

    /// A follow-up turn into an existing chat (`continue` from an upstream block, or a loop's previous pass).
    async fn continue_session(&mut self, summary: SessionSummary, owner_chain: Vec<AgentChainEntry>, whose: &str) -> Result<Step> {
        let session_id = summary.id.clone();
        let snap = self.transient(async || read_thread(self.api.as_ref(), &session_id).await, false).await?;
        let (current, chain) = self.session_candidate(&summary, owner_chain, &snap);
        self.st.chain = chain;
        self.st.continued_profile_id = Some(summary.profile_id.clone().flatten());
        if let Some(refused) = self.render_template() {
            return self.fail(WorkflowBlockErrorKind::Validation, refused, None).await;
        }
        let prompt = match self.render_prompt(&current.agent, &current.model).await? {
            Ok(prompt) => prompt,
            Err(refused) => return self.fail(WorkflowBlockErrorKind::Expression, refused, None).await,
        };
        self.st.current = Some(current.clone());
        self.know_session(&session_id);
        self.st.session_start_turn_id = Some(snap.turns.last().and_then(|turn| turn.turn_id.clone()));
        self.record_selection(AccountSelectionDecision {
            chosen: Some(AccountSelectionChoice {
                agent: current.agent.clone(),
                model: current.model.clone(),
                options: (!current.options.is_empty()).then(|| current.options.clone()),
                account_id: current.account_id.clone(),
                account_label: current.account_label.clone(),
                chain_index: current.chain_index,
                origin: rt::Origin::new(),
            }),
            reason: format!("Continues {whose} ({}/{}).", current.agent, current.account_label.as_ref().unwrap_or(&current.account_id)),
            ..Default::default()
        });
        self.push_hop(&current, &session_id, AgentHopVia::Initial)?;
        self.ctx.update(NodeRunPatch { session_id: Some(session_id), hops: Some(self.st.hops.clone()), ..Default::default() });
        let input = self.first_message(&prompt);
        self.enter_sending(&input).await
    }

    /// The block works in this chat from now on.
    fn know_session(&mut self, session_id: &str) {
        self.st.session_id = Some(session_id.to_owned());
        if !self.st.known_session_ids.iter().any(|known| known == session_id) {
            self.st.known_session_ids.push(session_id.to_owned());
        }
    }

    async fn creating(&mut self) -> Result<Step> {
        let (Some(c), Some(pending_input)) = (self.st.next.clone(), self.st.pending_input.clone()) else {
            return self.fail(WorkflowBlockErrorKind::Internal, "The agent block lost its next candidate.", None).await;
        };
        let ctx = self.ctx.clone();
        let owner =
            WorkflowSessionOwner { workflow_id: ctx.workflow.id.clone(), run_id: ctx.run_id.clone(), node_id: ctx.node.id.clone() };
        let since = self.st.creating_since.clone().unwrap_or_else(|| self.st.started_at.clone());
        let configured = match &self.config.session {
            AgentSessionMode::New { title, .. } => render_session_title(title.as_deref(), || Ok(ctx.expression_context()), &ctx.secrets),
            AgentSessionMode::Continue { .. } | AgentSessionMode::Other(_) => None,
        };
        let title = session_title(&ctx.workflow.name, &ctx.node.name, configured.as_deref());
        let profile_id = self.st.continued_profile_id.clone().unwrap_or_else(|| self.config.profile_id.clone());
        let body = build_create_body(CreateBodyInput {
            candidate: &c,
            project_path: &ctx.project.path,
            title: &title,
            owner: &owner,
            profile_id: profile_id.as_deref(),
        });
        let summary = loop {
            // A create whose answer was lost (a restart, a dropped response) left its session behind: adopt it.
            let find = async || find_owned_session(self.api.as_ref(), &owner, &since, &self.st.known_session_ids).await;
            if let Some(found) = self.transient(find, false).await? {
                break found;
            }
            let error = match create_session(self.api.as_ref(), &body).await {
                Ok(created) => break created,
                Err(error) => error,
            };
            let Some(refused) = error.downcast_ref::<ToolError>() else { return Err(error) };
            if refused.code == "HOST_UNAVAILABLE" {
                self.pause(false).await?;
                continue;
            }
            // The block's Agent Profile is gone or cannot be prepared: an unattended run fails, never Global.
            if let Some(message) = profile_refusal_message(&refused.code, &refused.message, profile_id.as_deref()) {
                let kind = if refused.code == "PROFILE_NOT_FOUND" {
                    WorkflowBlockErrorKind::Validation
                } else {
                    WorkflowBlockErrorKind::AgentError
                };
                return self.fail(kind, message, Some(json!({ "code": refused.code, "profileId": profile_id }))).await;
            }
            // The daemon refused this launch (a gate, a missing account): the candidate is unusable.
            self.rule_out(&c, format!("the session could not be created: {}", refused.message));
            self.st.next = None;
            let phase = if self.st.current.is_some() { AgentPhase::FailingOver } else { AgentPhase::Selecting };
            return self.enter(phase).await;
        };
        let session_id = summary.id;
        self.know_session(&session_id);
        self.st.current = Some(c.clone());
        self.st.next = None;
        self.st.switch_refused = false;
        self.st.switch_retries = 0;
        self.st.idle_attempts = 0;
        self.st.after_reset = false;
        self.st.session_start_turn_id = Some(None);
        self.push_hop(&c, &session_id, self.st.hop_via.unwrap_or(AgentHopVia::Initial))?;
        ctx.update(NodeRunPatch { session_id: Some(session_id), hops: Some(self.st.hops.clone()), ..Default::default() });
        self.enter_sending(&pending_input).await
    }

    /// The daemon refuses to run `candidate`: it is passed over for the rest of the block, and every selection says why.
    fn rule_out(&self, candidate: &AgentCandidate, detail: String) {
        let mut memory = self.st.memory.borrow_mut();
        memory.unusable.push(candidate_key(candidate));
        memory.extra_skips.push(AccountSkip {
            agent: candidate.agent.clone(),
            account_id: candidate.account_id.clone(),
            label: json::non_empty(candidate.account_label.as_deref()).map(str::to_owned),
            why: AccountSkipReason::Unavailable,
            detail,
            origin: rt::Origin::new(),
        });
    }

    /// Take the baseline, mint the turn's command id, persist; then `sending` posts it.
    async fn enter_sending(&mut self, input: &str) -> Result<Step> {
        let Some((summary, snapshot)) = self.read_session(&self.session_id()).await? else {
            return self.fail(WorkflowBlockErrorKind::AgentError, "The agent's session was closed.", None).await;
        };
        self.st.baseline = Some(take_baseline(Some(&summary), Some(&snapshot), self.now()));
        self.st.goal_resume = None;
        let kept = self.protect(input);
        self.st.pending_input = Some(kept.clone());
        self.mint_command(AgentWaitCommand::Turn, json!({ "input": kept, "interactionMode": "default" }));
        self.enter(AgentPhase::Sending).await
    }

    /// The command the next phase posts: persisted, with its id, before it is sent.
    fn mint_command(&mut self, command: AgentWaitCommand, body: Value) {
        self.st.command = Some(command);
        self.st.command_id = Some((self.deps.mint_id)());
        self.st.command_body = match body {
            Value::Object(body) => Some(body),
            _ => None,
        };
    }

    async fn sending(&mut self) -> Result<Step> {
        if let Some(refused) = refusal(self.post(AgentWaitCommand::Turn).await)? {
            let message = format!("The message could not be sent: {}", refused.message);
            return self.fail(WorkflowBlockErrorKind::AgentError, message, None).await;
        }
        self.enter(AgentPhase::Watching).await
    }

    async fn watching(&mut self) -> Result<Step> {
        let Some(baseline) = self.st.baseline.clone() else {
            return Err(Error::type_error("The agent block's state has no baseline."));
        };
        let live = self.ctx.clone();
        let outcome = watch_agent(WatchInput {
            api: self.api.clone(),
            session_id: self.session_id(),
            baseline,
            clock: self.deps.clock.clone(),
            signal: self.ctx.signal.clone(),
            deadline_at: Date::parse(&self.st.deadline_at),
            when_only_watch_loops_remain: self.config.when_only_watch_loops_remain,
            handled: self.st.answered.iter().cloned().collect(),
            account_id: self.st.current.as_ref().filter(|current| is_accountful(current)).map(|current| current.account_id.clone()),
            goal_resume: self.st.goal_resume.clone(),
            on_activity: Some(Rc::new(move |activity| {
                live.update(NodeRunPatch { activity: Some(activity.to_owned()), ..Default::default() });
            })),
            logger: Some(self.ctx.log.clone()),
        });
        match outcome.await {
            WatchOutcome::Done => self.enter(AgentPhase::Output).await,
            WatchOutcome::Account { account_id } => {
                // A user moved the chat: what happens from here on is the new account's.
                let current = self.candidate_on(self.current()?, account_id);
                self.push_hop(&current, &self.session_id(), AgentHopVia::Switched)?;
                self.st.current = Some(current);
                self.ctx.update(NodeRunPatch { hops: Some(self.st.hops.clone()), ..Default::default() });
                self.enter(AgentPhase::Watching).await
            }
            WatchOutcome::GoalResume { wait } => {
                self.st.goal_resume = wait;
                self.enter(AgentPhase::Watching).await
            }
            WatchOutcome::Failure { failure } => self.on_account_failure(failure).await,
            WatchOutcome::Question { request } => {
                let answers = autonomous_answers(&request);
                self.mint_command(AgentWaitCommand::Answer, json!({ "requestId": request.request_id, "answers": answers }));
                self.enter(AgentPhase::Answering).await
            }
            WatchOutcome::Approval { request } => {
                let decision = autonomous_decision(&request);
                self.mint_command(AgentWaitCommand::Approval, json!({ "requestId": request.request_id, "decision": decision }));
                self.enter(AgentPhase::Answering).await
            }
            WatchOutcome::Plan { .. } if self.st.plans_implemented >= MAX_PLAN_IMPLEMENTATIONS => self.enter(AgentPhase::Output).await,
            WatchOutcome::Plan { markdown } => {
                self.st.plans_implemented += 1;
                let input = with_autonomy_note(&build_plan_implementation_prompt(&markdown), self.config.autonomy_note);
                self.enter_sending(&input).await
            }
            WatchOutcome::Failed { message } => self.fail(WorkflowBlockErrorKind::AgentError, message, None).await,
            WatchOutcome::Closed => {
                self.fail(WorkflowBlockErrorKind::AgentError, "The agent's session was closed before it finished.", None).await
            }
            WatchOutcome::Timeout => {
                self.enter_interrupting(AgentInterruptReason::Timeout);
                self.persist().await?;
                Ok(None)
            }
            WatchOutcome::Cancelled => Err(Cancelled.into()),
        }
    }

    async fn answering(&mut self) -> Result<Step> {
        let request_id = self.st.command_body.as_ref().and_then(|body| body.get("requestId")).filter(|id| !id.is_null());
        let request_id = request_id.map(json::string).unwrap_or_default();
        let command =
            if self.st.command == Some(AgentWaitCommand::Approval) { AgentWaitCommand::Approval } else { AgentWaitCommand::Answer };
        if let Some(refused) = refusal(self.post(command).await)? {
            // The request settled meanwhile (the turn ended, the host closed it): nothing left to answer.
            let meta = json!({ "requestId": request_id, "code": refused.code, "message": refused.message });
            self.ctx.log.debug("agent block: answer refused", meta);
        }
        if !request_id.is_empty() && !self.st.answered.contains(&request_id) {
            self.st.answered.push(request_id);
        }
        self.enter(AgentPhase::Watching).await
    }

    /// Cool the account down, close its hop, and stop its work (persisted first).
    async fn on_account_failure(&mut self, failure: ActivityFailureReason) -> Result<Step> {
        let current = self.current()?;
        let (cooldown, reason, activity) = match failure.reason {
            AccountFailureReason::UsageLimit => {
                (AccountCooldownReason::UsageLimit, AgentFailureReason::UsageLimit, "Usage limit — switching account")
            }
            AccountFailureReason::Auth => (AccountCooldownReason::Auth, AgentFailureReason::Auth, "Sign-in refused — switching account"),
        };
        let resets_at = failure.resets_at.filter(|at| !at.is_empty());
        let recorded = AccountFailure { reason: cooldown, resets_at: resets_at.clone(), message: Some(failure.message) };
        cool_down(&self.failover_deps, &self.st.memory, &current, recorded).await?;
        let now = self.now_iso()?;
        if let Some(hop) = open_hop(&mut self.st.hops) {
            hop.ended_at = Some(now);
            hop.reason = Some(reason);
            if resets_at.is_some() {
                hop.resets_at = resets_at;
            }
        }
        self.ctx.update(NodeRunPatch { hops: Some(self.st.hops.clone()), activity: Some(activity.into()), ..Default::default() });
        self.enter_interrupting(AgentInterruptReason::Failover);
        self.persist().await?;
        Ok(None)
    }

    fn enter_interrupting(&mut self, reason: AgentInterruptReason) {
        self.st.interrupt_for = Some(reason);
        self.mint_command(AgentWaitCommand::Interrupt, json!({}));
        self.st.phase = AgentPhase::Interrupting;
    }

    async fn interrupting(&mut self) -> Result<Step> {
        if self.st.interrupt_for == Some(AgentInterruptReason::Timeout) {
            let command_id = self.st.command_id.clone().unwrap_or_default();
            if let Err(error) = self.interrupt(command_id).await {
                self.ctx.log.warn("agent block: the timeout's interrupt failed", json!({ "error": error.to_string() }));
            }
            return self.timeout_result().await;
        }
        if let Some(refused) = refusal(self.post(AgentWaitCommand::Interrupt).await)? {
            // A closed session or a thread with nothing to interrupt: the idle wait decides.
            self.ctx.log.debug("agent block: interrupt refused", json!({ "code": refused.code, "message": refused.message }));
        }
        self.st.idle_since = Some(self.now_iso()?);
        self.enter(AgentPhase::WaitingIdle).await
    }

    /// One interrupt of the whole thread (no turn named), not retried past the command's own retries.
    async fn interrupt(&self, command_id: String) -> Result<()> {
        let opts = SendCommandOptions { command_id: Some(command_id), ..SendCommandOptions::without_delay() };
        send_command(self.api.as_ref(), &self.session_id(), AgentChatCommandName::Interrupt, json!({}), opts).await.map(drop)
    }

    async fn waiting_idle(&mut self) -> Result<Step> {
        let idle_since = self.st.idle_since.as_deref().map_or_else(|| self.now().get_time(), date::parse);
        let until = num::min(idle_since + IDLE_WAIT_MS, date::parse(&self.st.deadline_at));
        let result = wait_for_idle(WaitForIdleInput {
            api: self.api.clone(),
            session_id: self.session_id(),
            clock: self.deps.clock.clone(),
            signal: self.ctx.signal.clone(),
            until: Date::new(until),
            logger: Some(self.ctx.log.clone()),
        });
        match result.await {
            IdleWaitResult::Cancelled => return Err(Cancelled.into()),
            // The deadline takes over.
            IdleWaitResult::Timeout if self.past_deadline() => return Ok(None),
            IdleWaitResult::Idle => self.st.phase = AgentPhase::FailingOver,
            IdleWaitResult::Timeout if self.st.idle_attempts < 1 => {
                // Still busy: interrupt once more, then wait again.
                self.st.idle_attempts += 1;
                self.enter_interrupting(AgentInterruptReason::Failover);
            }
            // The session closed, or will not settle: leave it and hand off to a new one.
            IdleWaitResult::Closed | IdleWaitResult::Timeout => {
                self.st.switch_refused = true;
                self.st.phase = AgentPhase::FailingOver;
            }
        }
        self.persist().await?;
        Ok(None)
    }

    async fn failing_over(&mut self) -> Result<Step> {
        let current = self.current()?;
        if let Some(chosen) = self.user_account(&current).await? {
            self.st.next = None;
            return self.continue_on(self.candidate_on(current, chosen), AgentHopVia::Switched).await;
        }
        if hop_cap_reached(&self.st.hops) {
            let message = format!("Gave up after {} account hops: {}.", WORKFLOW_LIMITS.max_agent_hops, describe_hops(&self.st.hops));
            let detail = json!({ "hops": self.st.hops });
            return self.fail(WorkflowBlockErrorKind::LimitExceeded, message, Some(detail)).await;
        }
        let from = if self.st.after_reset { 0 } else { current.chain_index };
        self.catalog.invalidate();
        let mut pick = self.pick(from).await?;
        if from > 0 && matches!(pick, PickResult::None { .. }) {
            // Nothing from here on: an earlier entry whose cooldown ran out meanwhile still counts, and an exhausted chain reports every entry's
            // skips and its earliest reset.
            pick = self.pick(0).await?;
        }
        self.record_selection(pick.decision().clone());
        let c = match pick {
            PickResult::None { decision } => return self.exhausted(decision).await,
            PickResult::Chosen { candidate, .. } => candidate,
        };
        let same_entry = self.st.session_id.is_some()
            && c.chain_index == current.chain_index
            && c.agent == current.agent
            && c.model == current.model;
        if same_entry && !self.st.switch_refused && c.account_id == current.account_id {
            // Resumed after a reset on the very account that hit it: the same session goes on.
            self.st.current = Some(c.clone());
            self.st.after_reset = false;
            self.push_hop(&c, &self.session_id(), AgentHopVia::Resumed)?;
            self.ctx.update(NodeRunPatch { hops: Some(self.st.hops.clone()), ..Default::default() });
            return self.enter_sending(&continue_after_reset_message(self.config.autonomy_note)).await;
        }
        if same_entry && !self.st.switch_refused && is_accountful(&c) {
            self.mint_command(AgentWaitCommand::Account, json!({ "accountId": c.account_id }));
            self.st.next = Some(c);
            return self.enter(AgentPhase::Switching).await;
        }
        self.st.next = Some(c);
        self.st.hop_via = Some(if self.st.after_reset { AgentHopVia::Resumed } else { AgentHopVia::Handoff });
        self.enter(AgentPhase::HandingOff).await
    }

    async fn switching(&mut self) -> Result<Step> {
        let Some(next) = self.st.next.clone() else { return self.enter(AgentPhase::FailingOver).await };
        if let Some(refused) = refusal(self.post(AgentWaitCommand::Account).await)? {
            self.st.next = None;
            if refused.code == "COMMAND_REJECTED" || refused.code == "SESSION_BUSY" {
                if self.st.switch_retries < 1 {
                    // Something is still in flight: wait for idle once more, then try again.
                    self.st.switch_retries += 1;
                    self.st.idle_attempts = 0;
                    self.st.idle_since = Some(self.now_iso()?);
                    return self.enter(AgentPhase::WaitingIdle).await;
                }
                self.st.switch_refused = true;
                return self.enter(AgentPhase::FailingOver).await;
            }
            // The account itself is refused (the family / seed gate): pass over it.
            self.rule_out(&next, format!("the account switch was refused: {}", refused.message));
            return self.enter(AgentPhase::FailingOver).await;
        }
        self.st.next = None;
        self.continue_on(next, if self.st.after_reset { AgentHopVia::Resumed } else { AgentHopVia::Switched }).await
    }

    /// The account a user moved the chat to since the block last looked, unless the block is leaving the chat; `None` when none did.
    async fn user_account(&self, current: &AgentCandidate) -> Result<Option<String>> {
        let Some(session_id) = self.st.session_id.as_deref().filter(|_| !self.st.switch_refused && is_accountful(current)) else { return Ok(None) };
        let Some((_, snapshot)) = self.read_session(session_id).await? else { return Ok(None) };
        let account_id = json::non_empty(Some(snapshot.head.account_id.as_str())).unwrap_or(SYSTEM_ACCOUNT_ID);
        Ok((account_id != current.account_id).then(|| account_id.to_owned()))
    }

    /// The same chat goes on, on the account it was moved to.
    async fn continue_on(&mut self, moved: AgentCandidate, via: AgentHopVia) -> Result<Step> {
        self.push_hop(&moved, &self.session_id(), via)?;
        self.st.current = Some(moved);
        self.st.switch_retries = 0;
        self.st.after_reset = false;
        self.ctx.update(NodeRunPatch { hops: Some(self.st.hops.clone()), ..Default::default() });
        self.enter_sending(&continue_message(self.config.autonomy_note, self.last_hop_reason())).await
    }

    /// Why the previous account's hop ended (its account failure), when it ended on one.
    fn last_hop_reason(&self) -> Option<AgentFailureReason> {
        self.st.hops.iter().rev().find(|hop| json::non_empty(hop.ended_at.as_deref()).is_some())?.reason
    }

    async fn handing_off(&mut self) -> Result<Step> {
        let previous = self.current()?;
        let next = self.st.next.clone();
        let mut previous_messages = String::new();
        // The next model's window sizes the handoff: its catalogue entry's, else (the same agent and model on another account) the previous
        // session's own reading, else the fallback.
        let mut context_window = match &next {
            Some(next) => self.catalog.context_window(&next.agent, &next.model).await,
            None => None,
        };
        if let Some(session_id) = json::non_empty(self.st.session_id.as_deref()) {
            match read_thread(self.api.as_ref(), session_id).await {
                Ok(snap) => {
                    previous_messages = parent_assistant_text(&snap, self.session_start_turn_id());
                    if context_window.is_none() && next.as_ref().is_some_and(|next| same_model(next, &previous)) {
                        context_window = latest_context_window_tokens(&snap.items);
                    }
                }
                Err(error) => {
                    let meta = json!({ "error": error.to_string() });
                    self.ctx.log.debug("agent block: the previous session could not be read for the handoff", meta);
                }
            }
        }
        let max_bytes = WORKFLOW_LIMITS.handoff_git_status_bytes as i64;
        let git_status = match self.ctx.services.projects.git_status_short(&self.ctx.project.path, max_bytes).await {
            Ok(status) => Some(status),
            Err(error) => {
                self.ctx.log.debug("agent block: git status for the handoff failed", json!({ "error": error.to_string() }));
                None
            }
        };
        let original_prompt = self.st.prompt.clone().unwrap_or_default();
        let handoff = build_handoff_prompt(HandoffPromptInput {
            // A new session: it learns the reporting protocol again.
            original_prompt: &with_step_protocol(&original_prompt, &(&self.config).into()),
            previous_agent: &previous.agent,
            previous_reason: self.last_hop_reason(),
            previous_messages: &previous_messages,
            git_status: git_status.as_deref(),
            autonomy_note: self.config.autonomy_note,
            messages_budget_bytes: handoff_messages_budget(HandoffMessagesBudgetInput {
                context_window: context_window.map(|window| window as f64),
                original_prompt: &original_prompt,
                git_status: git_status.as_deref(),
            }),
        });
        self.st.pending_input = Some(self.protect(&handoff));
        self.st.creating_since = Some(self.now_iso()?);
        self.enter(AgentPhase::Creating).await
    }

    async fn waiting_reset(&mut self) -> Result<Step> {
        let until = self.st.wait_until.as_deref().map_or_else(|| self.now().get_time(), date::parse);
        self.ctx.update(NodeRunPatch {
            waiting_until: Some(Some(Date::new(until).to_iso_string()?)),
            activity: Some("Every account is burnt — waiting for a reset".into()),
            ..Default::default()
        });
        self.sleep_until(until).await?;
        let started = self.st.wait_started_at.as_deref().map_or_else(|| self.now().get_time(), date::parse);
        let waited = num::max(0.0, self.now().get_time() - started);
        // A wait for a reset does not count toward `maxMinutes`.
        self.st.deadline_at = Date::new(date::parse(&self.st.deadline_at) + waited).to_iso_string()?;
        self.st.wait_until = None;
        self.st.wait_started_at = None;
        self.st.after_reset = true;
        self.st.phase = if self.st.current.is_some() { AgentPhase::FailingOver } else { AgentPhase::Selecting };
        self.ctx.update(NodeRunPatch { waiting_until: Some(None), ..Default::default() });
        self.persist().await?;
        Ok(None)
    }

    async fn output(&mut self) -> Result<Step> {
        let reports = report_required(&(&self.config).into());
        let report = if reports { self.ctx.step_report() } else { None };
        if reports && report.is_none() {
            // One reminder turn in the same session (persisted with `sending`, before the post).
            if self.st.reminder_sent != Some(true) {
                self.st.reminder_sent = Some(true);
                self.ctx.update(NodeRunPatch { activity: Some("No report yet — reminding the agent".into()), ..Default::default() });
                let input = with_autonomy_note(&reminder_message(&(&self.config).into()), self.config.autonomy_note);
                return self.enter_sending(&input).await;
            }
            return self.fail(WorkflowBlockErrorKind::NoReport, no_report_message(), None).await;
        }
        let session_id = self.session_id();
        let snap = self.transient(async || read_thread(self.api.as_ref(), &session_id).await, true).await?;
        let answer = final_text(&snap, self.session_start_turn_id());
        let current = self.current()?;
        self.close_hop()?;
        let reported = report.as_ref().map(report_output_fields);
        let (outcome, summary, outputs) = reported.map_or((None, None, None), |r| (r.outcome, Some(r.summary), r.outputs));
        let output = AgentBlockOutput {
            text: answer.text,
            session_id,
            agent: current.agent,
            model: current.model,
            account_id: current.account_id,
            duration_ms: num::max(0.0, self.now().get_time() - date::parse(&self.st.started_at)) as i64,
            hops: self.st.hops.clone(),
            text_truncated: answer.truncated.then_some(true),
            outcome,
            summary,
            outputs,
        };
        self.ctx.update(NodeRunPatch { hops: Some(output.hops.clone()), ..Default::default() });
        self.ctx.set_waiting_on(None).await?;
        Ok(Some(NodeResult::Succeeded {
            output: Some(json::to_value(&output)),
            handle: report.as_ref().map(report_handle),
            warnings: (!self.st.warnings.is_empty()).then(|| self.st.warnings.clone()),
        }))
    }

    /// The first message of the block's work: the prompt, the reporting protocol when it reports, the autonomy note.
    fn first_message(&self, prompt: &str) -> String {
        with_autonomy_note(&with_step_protocol(prompt, &(&self.config).into()), self.config.autonomy_note)
    }

    // Helpers

    /// The turn the output never reads before; `None` when the session had none (or the state does not say).
    fn session_start_turn_id(&self) -> Option<&str> {
        self.st.session_start_turn_id.as_ref()?.as_deref()
    }

    /// `{{…}}` once per block; a missing saved prompt fails it (its message returned).
    fn render_template(&mut self) -> Option<String> {
        if self.st.template.is_some() {
            return None;
        }
        let source = match prompt_source(&self.config, self.deps.prompts.as_ref()) {
            Ok(source) => source,
            Err(message) => return Some(message),
        };
        self.ctx.own_redact_secrets(Some(&source));
        let rendered = render_expressions(&source, &self.ctx, &secret_expression_marker);
        // A later loop pass: the loop's header, feedback and (a new chat) the previous pass, around it.
        let mode = self.st.loop_mode.unwrap_or(LoopTurnMode::New);
        self.st.template = Some(self.protect(&loop_template(self.ctx.r#loop.as_ref(), mode, &rendered.text, &random_frame_id())));
        if !rendered.warnings.is_empty() {
            let warnings: Vec<String> = rendered.warnings.iter().map(|warning| self.protect(warning)).collect();
            self.st.warnings.extend(warnings);
            self.ctx.update(NodeRunPatch { warnings: Some(self.st.warnings.clone()), ..Default::default() });
        }
        None
    }

    /// Every candidate is burnt.
    async fn exhausted(&mut self, decision: AccountSelectionDecision) -> Result<Step> {
        let detail = json!({ "hops": self.st.hops, "skipped": decision.skipped, "reason": decision.reason });
        let hops = if self.st.hops.is_empty() { String::new() } else { format!(" Hops: {}.", describe_hops(&self.st.hops)) };
        let skips = json::non_empty(Some(&describe_skips(&decision.skipped))).map_or(String::new(), |skips| format!("\n{skips}"));
        let message = format!("Every account of every agent in the chain is burnt.{hops}{skips}");
        let (max_wait_hours, hours) = match &self.config.when_all_burnt {
            AgentWhenAllBurnt::Fail { .. } => return self.fail(WorkflowBlockErrorKind::AllBurnt, message, Some(detail)).await,
            AgentWhenAllBurnt::WaitForReset { max_wait_hours, .. } => (*max_wait_hours, num::to_string(*max_wait_hours)),
            // Every kind but `fail` waits; with no limit of its own, for as long as it takes.
            AgentWhenAllBurnt::Other(policy) => {
                let hours = policy.get("maxWaitHours");
                (hours.and_then(Value::as_f64).unwrap_or(f64::NAN), hours.map_or("undefined".to_owned(), json::string))
            }
        };
        let now = self.now();
        let first_wait_at = json::non_empty(self.st.first_wait_at.as_deref()).map_or(now, Date::parse);
        let Some(until) = reset_wait_until(&decision, ResetWaitInput { now, first_wait_at, max_wait_hours }) else {
            let message = format!("{message}\nNo account frees up within {hours} h.");
            return self.fail(WorkflowBlockErrorKind::AllBurnt, message, Some(detail)).await;
        };
        let now = now.to_iso_string()?;
        self.st.first_wait_at.get_or_insert_with(|| now.clone());
        self.st.wait_started_at = Some(now);
        self.st.wait_until = Some(until.to_iso_string()?);
        self.enter(AgentPhase::WaitingReset).await
    }

    fn push_hop(&mut self, c: &AgentCandidate, session_id: &str, via: AgentHopVia) -> Result<()> {
        self.close_hop()?;
        self.st.hops.push(AgentHop {
            agent: c.agent.clone(),
            model: c.model.clone(),
            account_id: c.account_id.clone(),
            account_label: json::non_empty(c.account_label.as_deref()).map(str::to_owned),
            session_id: session_id.to_owned(),
            started_at: self.now_iso()?,
            ended_at: None,
            reason: None,
            resets_at: None,
            via,
            origin: rt::Origin::new(),
        });
        Ok(())
    }

    fn close_hop(&mut self) -> Result<()> {
        let now = self.now();
        if let Some(hop) = open_hop(&mut self.st.hops) {
            hop.ended_at = Some(now.to_iso_string()?);
        }
        Ok(())
    }

    fn record_selection(&mut self, decision: AccountSelectionDecision) {
        self.st.selection = Some(decision.clone());
        self.ctx.update(NodeRunPatch { selection: Some(decision), ..Default::default() });
    }

    /// On a resume: the live fields the run view shows, as the state has them.
    fn publish_live(&self) {
        let waiting_until = json::non_empty(self.st.wait_until.as_deref()).filter(|_| self.st.phase == AgentPhase::WaitingReset);
        self.ctx.update(NodeRunPatch {
            selection: self.st.selection.clone(),
            session_id: json::non_empty(self.st.session_id.as_deref()).map(str::to_owned),
            hops: Some(self.st.hops.clone()),
            waiting_until: waiting_until.map(|until| Some(until.to_owned())),
            ..Default::default()
        });
    }

    async fn post(&self, command: AgentWaitCommand) -> Result<()> {
        let name = match command {
            AgentWaitCommand::Turn => AgentChatCommandName::Turn.into(),
            AgentWaitCommand::Interrupt => AgentChatCommandName::Interrupt.into(),
            AgentWaitCommand::Answer => AgentChatCommandName::Answer.into(),
            AgentWaitCommand::Approval => AgentChatCommandName::Approval.into(),
            AgentWaitCommand::Account => SendCommandName::Account,
        };
        let session_id = self.session_id();
        let command_id = Some(self.st.command_id.clone().unwrap_or_default());
        let opts = SendCommandOptions { command_id, ..SendCommandOptions::without_delay() };
        let mut body = self.st.command_body.clone().unwrap_or_default();
        // The real secret values exist only in the body sent, never in the state kept (`protect_secrets`).
        if let Some(Value::String(input)) = body.get_mut("input") {
            *input = reveal_secrets(input, &self.ctx.secrets);
        }
        self.transient(async || send_command(self.api.as_ref(), &session_id, name, &body, opts.clone()).await.map(drop), false).await
    }

    /// The session's summary and thread, retried while the host is unavailable; `None` once it is closed.
    async fn read_session(&self, session_id: &str) -> Result<Option<(SessionSummary, ThreadSnapshotPayload)>> {
        loop {
            if let Some(obs) = observe(self.api.as_ref(), session_id, Some(self.ctx.log.as_ref())).await {
                if obs.gone {
                    return Ok(None);
                }
                if let (Some(summary), Some(snapshot)) = (obs.summary, obs.snapshot) {
                    return Ok(Some((summary, snapshot)));
                }
            }
            self.pause(false).await?;
        }
    }

    /// Runs `f` (a read, or a command re-posted under its persisted id), retrying a HOST_UNAVAILABLE (a host restart, a deploy) and an INTERNAL
    /// read failure every [`RETRY_MS`] until the deadline (`ignore_deadline`: 60 times).
    async fn transient<T>(&self, f: impl AsyncFn() -> Result<T>, ignore_deadline: bool) -> Result<T> {
        let mut attempt = 0;
        loop {
            let error = match f().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let transient = error.downcast_ref::<ToolError>().is_some_and(|error| error.code == "HOST_UNAVAILABLE" || error.code == "INTERNAL");
            if !transient || (ignore_deadline && attempt >= 60) {
                return Err(error);
            }
            self.ctx.log.debug("agent block: daemon unavailable, retrying", json!({ "error": error.message() }));
            self.pause(ignore_deadline).await?;
            attempt += 1;
        }
    }

    async fn pause(&self, ignore_deadline: bool) -> Result<()> {
        if self.ctx.signal.aborted() {
            return Err(Cancelled.into());
        }
        if !ignore_deadline && self.deadline_applies() && self.past_deadline() {
            return Err(DeadlinePassed.into());
        }
        self.sleep_until(self.now().get_time() + RETRY_MS).await
    }

    async fn sleep_until(&self, at: f64) -> Result<()> {
        if sleep_until(&self.deps.clock, Date::new(at), &self.ctx.signal).await { Ok(()) } else { Err(Cancelled.into()) }
    }

    /// A text as the state may keep it: every secret value as its marker.
    fn protect(&self, text: &str) -> String {
        protect_secrets(text, &self.ctx.secrets, &self.ctx.own_redact_secrets(None))
    }

    async fn persist(&self) -> Result<()> {
        let st = &self.st;
        let state = json::object_of(st);
        let wait = AgentWait {
            session_id: self.session_id(),
            command_id: st.command_id.clone().unwrap_or_default(),
            command: st.command.unwrap_or_default(),
            baseline: json::to_value(&st.baseline),
            deadline_at: st.deadline_at.clone(),
            phase: st.phase.as_str().to_owned(),
            state,
            extra: Map::new(),
        };
        self.ctx.set_waiting_on(Some(wait.into())).await
    }

    async fn timeout_result(&mut self) -> Result<Step> {
        let message = format!("The agent did not finish within {} min.", self.config.max_minutes);
        let detail = json!({ "hops": self.st.hops });
        self.fail(WorkflowBlockErrorKind::Timeout, message, Some(detail)).await
    }

    async fn fail(&mut self, kind: WorkflowBlockErrorKind, message: impl Into<String>, detail: Option<Value>) -> Result<Step> {
        let message = message.into();
        self.close_hop()?;
        if !self.st.hops.is_empty() {
            self.ctx.update(NodeRunPatch { hops: Some(self.st.hops.clone()), ..Default::default() });
        }
        self.ctx.set_waiting_on(None).await?;
        let session_id = json::non_empty(self.st.session_id.as_deref());
        let output = session_id.map(|session_id| json!({ "sessionId": session_id, "hops": self.st.hops }));
        Ok(Some(NodeResult::Failed { error: WorkflowBlockError { detail, ..WorkflowBlockError::new(kind, message) }, output }))
    }

    async fn cancelled(&mut self) -> NodeResult {
        let busy = matches!(
            self.st.phase,
            AgentPhase::Sending
                | AgentPhase::Watching
                | AgentPhase::Answering
                | AgentPhase::WaitingIdle
                | AgentPhase::Switching
                | AgentPhase::Interrupting
        );
        if busy
            && json::non_empty(self.st.session_id.as_deref()).is_some()
            && let Err(error) = self.interrupt((self.deps.mint_id)()).await
        {
            self.ctx.log.debug("agent block: the cancel's interrupt failed", json!({ "error": error.to_string() }));
        }
        let _hop = self.close_hop();
        if let Err(error) = self.ctx.set_waiting_on(None).await {
            self.ctx.log.debug("agent block: clearing waitingOn on cancel failed", json!({ "error": error.to_string() }));
        }
        NodeResult::Cancelled
    }
}

impl LoopSessionHost for AgentBlockRun {
    async fn agent_usable(&self, summary: &SessionSummary) -> Result<Option<String>> {
        // The chat's agent, model and account as they are now (failover may have moved them).
        let snap = self.transient(async || read_thread(self.api.as_ref(), &summary.id).await, false).await?;
        let (current, _) = self.session_candidate(summary, self.config.chain.clone(), &snap);
        self.catalog.invalidate();
        Ok(match self.transient(async || self.catalog.check(current.clone()).await, false).await? {
            CandidateCheck::Ok(_) => None,
            CandidateCheck::Refused { skip, .. } => Some(format!("{} cannot take the turn: {}", summary.ref_id, skip.detail)),
        })
    }
    async fn retry<T>(&self, f: impl AsyncFn() -> Result<T>) -> Result<T> {
        self.transient(f, false).await
    }
}

/// The daemon's refusal of a command (`Some`), or that it took it; any other error is thrown on.
fn refusal(posted: Result<()>) -> Result<Option<ToolError>> {
    match posted {
        Ok(()) => Ok(None),
        Err(error) => match error.downcast_ref::<ToolError>() {
            Some(refused) => Ok(Some(refused.clone())),
            None => Err(error),
        },
    }
}

/// The latest hop, while it has not ended.
fn open_hop(hops: &mut [AgentHop]) -> Option<&mut AgentHop> {
    hops.last_mut().filter(|hop| json::non_empty(hop.ended_at.as_deref()).is_none())
}

/// A chat's model option as a chain entry's.
fn model_option(option: &ProviderOptionSelection) -> AgentModelOption {
    let value = match &option.value {
        ProviderOptionSelectionValue::String(value) => AgentModelOptionValue::String(value.clone()),
        ProviderOptionSelectionValue::Boolean(value) => AgentModelOptionValue::Boolean(*value),
    };
    AgentModelOption { id: option.id.clone(), value, extra: Map::new() }
}

// Reading what the agent said

/// The parent's final assistant text of the latest settled turn (re-emitted Claude copies dropped, the MCP's rule; commentary only
/// when it is all there is), uncapped by the MCP's view cap and cut at `max_agent_text_bytes`. A settled turn with no text (a woken turn that only
/// ran tools) falls back to the newest earlier one this block owns; never to a turn from before the block.
fn final_text(snap: &ThreadSnapshotPayload, session_start_turn_id: Option<&str>) -> ClippedText {
    let repairs = repairs_re_emitted_assistant_copies(Some(snap.head.adapter.as_str()));
    let copies = repairs.then(|| re_emitted_assistant_copies(&snap.items, None));
    for turn in snap.turns.iter().rev() {
        if session_start_turn_id.is_some() && turn.turn_id.as_deref() == session_start_turn_id {
            break;
        }
        let Some(turn_id) = json::non_empty(turn.turn_id.as_deref()).filter(|_| SETTLED_TURN_STATES.contains(&turn.state)) else { continue };
        let text = assistant_text_for_turn(&snap.items, turn_id, copies.as_ref());
        if !text.is_empty() {
            return clip_utf8(&text, WORKFLOW_LIMITS.max_agent_text_bytes);
        }
    }
    ClippedText::default()
}

/// Two candidates on the same agent, model and options (their accounts aside).
fn same_model(a: &AgentCandidate, b: &AgentCandidate) -> bool {
    fn options(c: &AgentCandidate) -> Vec<(&str, &AgentModelOptionValue)> {
        let mut options: Vec<_> = c.options.iter().map(|option| (option.id.as_str(), &option.value)).collect();
        sort::sort_by(&mut options, |(x, _), (y, _)| intl::locale_compare(x, y));
        options
    }
    a.agent == b.agent && a.model == b.model && options(a) == options(b)
}

/// The parent's assistant messages since the block began in this session, oldest first, for a handoff.
fn parent_assistant_text(snap: &ThreadSnapshotPayload, session_start_turn_id: Option<&str>) -> String {
    let start = session_start_turn_id.and_then(|start| snap.items.iter().rposition(|item| item.turn_id() == Some(start)));
    let items = snap.items.get(start.map_or(0, |last| last + 1)..).unwrap_or_default();
    // A provider phrases a refused login as an assistant message of its own (Claude's synthetic "Invalid API key · Please run /login"): that is not
    // the agent's work and never reaches the next agent. It is the parent message of the failing turn right before an auth failure row (reasoning and
    // a subagent's rows in between do not count), because a real answer is never followed by a refused login with nothing in between, as the request
    // that was refused produced nothing; or a message that repeats any account failure's own words.
    let mut dropped: HashSet<usize> = HashSet::new();
    let mut failure_texts: HashSet<String> = HashSet::new();
    let mut last_parent_message: Option<usize> = None;
    for (i, item) in items.iter().enumerate() {
        if json::non_empty(item.agent_id()).is_some() {
            continue;
        }
        let activity = match item {
            ThreadItem::Message(message) => {
                match message.role {
                    ThreadMessageRole::Reasoning => {}
                    ThreadMessageRole::Assistant => last_parent_message = Some(i),
                    _ => last_parent_message = None,
                }
                continue;
            }
            ThreadItem::Activity(activity) => activity,
        };
        let before = last_parent_message.take();
        let Some(failure) = failure_reason_of_activity(activity) else { continue };
        if failure.reason == AccountFailureReason::Auth
            && let Some(before) = before
        {
            let failed = json::non_empty(activity.turn_id.as_deref());
            let said = json::non_empty(items.get(before).and_then(ThreadItem::turn_id));
            if failed.is_none() || said.is_none() || said == failed {
                dropped.insert(before);
            }
        }
        let message = str16::trim(&failure.message);
        if !message.is_empty() {
            failure_texts.insert(message.to_owned());
        }
    }
    let mut texts: Vec<&str> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(message) = item.as_message().filter(|message| message.role == ThreadMessageRole::Assistant) else { continue };
        if json::non_empty(message.agent_id.as_deref()).is_some() || dropped.contains(&i) {
            continue;
        }
        let text = str16::trim(&message.text);
        if !text.is_empty() && !failure_texts.contains(text) {
            texts.push(text);
        }
    }
    texts.join("\n\n")
}

#[cfg(test)]
#[path = "executor_test.rs"]
mod executor_test;
#[cfg(test)]
#[path = "failover_test.rs"]
mod failover_test;
#[cfg(test)]
#[path = "helpers_test.rs"]
mod helpers_test;
#[cfg(test)]
#[path = "resume_test.rs"]
mod resume_test;
