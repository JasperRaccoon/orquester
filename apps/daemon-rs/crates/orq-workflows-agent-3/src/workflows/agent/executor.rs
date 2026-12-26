//! Port of apps/daemon/src/workflows/agent/executor.ts
//!
//! The agent block (spec §5.1–§5.5, §5.8).
//!
//! One block = one resumable state machine. Every phase that has a side effect persists its `WaitingOn {kind:"agent", …}` FIRST (the command id
//! minted and written before its POST), so a daemon restart at any point re-enters the right phase with the same ids (the host's receipts dedupe
//! a re-posted command) and the same baseline. The phases are [`AgentPhase`]'s.
//!
//! The invariant (§5.4): a usage limit or an auth failure never fails the block while an eligible candidate remains in its chain.
use super::loop_turn::LoopTurnMode;
use orq_api_5::api_pkg::{AccountSelectionDecision, AgentHop, AgentHopVia};
use orq_config_3::config_pkg::AgentChainEntry;
use orq_workflows_1::workflows::contracts::{
    AccountsReader, AgentWaitCommand, Clock, CooldownStore, MintId, NodeExecutor, PromptRenderer, UsageReader, WorkflowLogger,
};
use orq_workflows_agent_1::workflows::agent::failover::{AgentCandidate, FailoverMemory};
use orq_workflows_agent_2::workflows::agent::classify::{AgentBaseline, parse_baseline};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// The agent block's output (spec §3.2).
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
    /// The reported outcome id (a block with `outcomes`, spec 2026-11-10 §5.4).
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
        /// Choose the first candidate (§5.2) and render the prompt; no side effect yet.
        #[default]
        Selecting = "selecting",
        /// `POST /api/sessions` for `next` (idempotent through the session's `owner`).
        Creating = "creating",
        /// `POST …/turn {commandId, input, interactionMode:"default"}` (baseline persisted with it).
        Sending = "sending",
        /// The unattended watcher (§5.5) from the persisted baseline.
        Watching = "watching",
        /// `POST …/answer | …/approval` for an open request, then back to watching.
        Answering = "answering",
        /// `POST …/interrupt {commandId}` (no turnId), for a failover or a timeout.
        Interrupting = "interrupting",
        /// Until the session is idle (no turn, request, queued turn or background work).
        WaitingIdle = "waiting-idle",
        /// Pick the next candidate (§5.4): same entry → switching; else handing-off.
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

/// What the agent block runs on.
#[derive(Clone)]
pub struct AgentExecutorDeps {
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub prompts: Rc<dyn PromptRenderer>,
    pub clock: Rc<dyn Clock>,
    pub mint_id: MintId,
    pub logger: Rc<dyn WorkflowLogger>,
}

/// Everything the block persists in `WaitingOn.state` (§5.8). One that does not deserialize (another `v`, an unknown phase, no chain, an
/// unreadable baseline) is not one this version wrote; every other field may be missing.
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
    /// each is kept with the secret's marker (`protect_secrets`) and revealed only in the body POSTed (§5.7: this state lands in `run.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The original rendered prompt, without the autonomy note (secrets as markers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub warnings: Vec<String>,
    /// The chain failover walks: the block's own, or, continuing a session, the creating block's.
    pub chain: Vec<AgentChainEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<AgentCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<AgentCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop_via: Option<AgentHopVia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The latest turn of the session when this block first sent into it (the output never reads before it); `Some(None)`: it had none.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub session_start_turn_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub known_session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creating_since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<AgentWaitCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_body: Option<Map<String, Value>>,
    #[serde(default, deserialize_with = "baseline", skip_serializing_if = "Option::is_none")]
    pub baseline: Option<AgentBaseline>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub answered: Vec<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub plans_implemented: i64,
    #[serde(default = "empty_memory", deserialize_with = "memory")]
    pub memory: RefCell<FailoverMemory>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub hops: Vec<AgentHop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<AccountSelectionDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_for: Option<AgentInterruptReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub idle_attempts: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub switch_retries: i64,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub switch_refused: bool,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub after_reset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_wait_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_until: Option<String>,
    /// The one reminder to call `report_step_result` was sent (spec 2026-11-10 §5.3). Absent = false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder_sent: Option<bool>,
    /// A later loop pass (spec 2026-11-10 §7.3, `ctx.loop`): how it talks to its agent, chosen once before anything is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_mode: Option<LoopTurnMode>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A state of another version is not read.
fn version_1<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    match rt::serde_ext::int::deserialize(deserializer)? {
        1 => Ok(1),
        other => Err(serde::de::Error::custom(format!("agent block state version {other}"))),
    }
}

/// A baseline that is there but does not read (`null` too) makes the whole state unreadable.
fn baseline<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<AgentBaseline>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    parse_baseline(&value).map(Some).ok_or_else(|| serde::de::Error::custom("unreadable baseline"))
}

fn empty_memory() -> RefCell<FailoverMemory> {
    RefCell::new(orq_workflows_agent_1::workflows::agent::failover::empty_memory())
}

/// `null` is a new memory.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RefCell<FailoverMemory>, D::Error> {
    Ok(Option::deserialize(deserializer)?.map_or_else(empty_memory, RefCell::new))
}

/// The executor of the `agent` blocks.
pub fn create_agent_executor(deps: AgentExecutorDeps) -> Rc<dyn NodeExecutor> {
    todo!()
}
