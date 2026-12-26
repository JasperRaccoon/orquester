//! Port of apps/daemon/src/agent-host/adapters/grok/tool-calls.ts
//!
//! Grok adapter: tool calls: a call's frames coalesced into its item rows (§4.2), a finished call never started again, and the
//! one-call close the adapter writes itself (a Stop, a steer's cancel, the session's end, a subagent's end). A call's answer may
//! start or end background work: a `spawn_subagent` call is a roster agent (`subagents.rs`); a shell, a monitor, a poll or a kill
//! answer is `background_tasks.rs`'s; and a plan-mode write proposes the plan card. `normalize.rs` routes `tool_call` and
//! `tool_call_update` here, the parent session's and a child session's alike.
use super::background_tasks::TaskEndSource;
use super::normalizer_state::GrokNormalizerState;
use super::subagents::ChildSession;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{ToolCallStatus, ToolCallUpdate};
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::ToolCallSnapshot;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ToolLifecycleItemType};
use serde_json::Value;
use std::ops::{Deref, DerefMut};

/// A subagent's own call: its child session made it, and the turn it rides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOwner {
    pub agent_id: String,
    /// The turn live when the call's FIRST frame arrived, absent between parent turns, for every row of the call (AGENTS.md, "Agent
    /// rows must survive resumes and retention", rule 6).
    pub turn_id: Option<String>,
}

/// A live call. Built whole from each frame and the track before it, then never changed.
#[derive(Clone, Debug)]
pub struct ToolTrack {
    /// What emission is decided on (reached by deref).
    pub snapshot: ToolCallSnapshot,
    pub tool_call_id: String,
    pub kind: Option<String>,
    pub raw_input: Option<Value>,
    pub item_type: ToolLifecycleItemType,
    pub started: bool,
    pub last_emitted_progress_length: Option<i64>,
    pub skipped_since_emit: i64,
    /// The call is the CLI's own `spawn_subagent` (`_meta["x.ai/tool"]` names it in the `grok_build` namespace). Remembered from the
    /// frame that said so: the completion drops the vendor block altogether.
    pub spawns_subagent: bool,
    /// The call is the CLI's own `use_tool` meta-tool (an MCP call by its qualified catalog key in `rawInput.tool_name`). Remembered
    /// as [`spawns_subagent`](Self::spawns_subagent) is, and the row's `vendorTool` keeps naming it.
    pub uses_tool: bool,
    /// A subagent's own call; `None` for a parent's.
    pub owned: Option<ToolOwner>,
}

impl Deref for ToolTrack {
    type Target = ToolCallSnapshot;
    fn deref(&self) -> &ToolCallSnapshot {
        &self.snapshot
    }
}

impl DerefMut for ToolTrack {
    fn deref_mut(&mut self) -> &mut ToolCallSnapshot {
        &mut self.snapshot
    }
}

/// Who wrote a finished call's end: the CLI, or the adapter's own close (`GrokNormalizer::fail_open_tools`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishedCall {
    pub item_type: ToolLifecycleItemType,
    pub by: TaskEndSource,
}

/// How many finished call ids the normaliser remembers, oldest forgotten first. A finished call's track is dropped (a long session
/// would otherwise keep one per call), so this is what tells a late frame of a finished call from a new call's first one. The bound
/// is memory only: a resend arriving a thousand calls later has never been seen.
const FINISHED_CALLS_REMEMBERED: usize = 1_024;

/// `completed` or `failed`.
pub fn is_terminal_tool_status(status: Option<&ToolCallStatus>) -> bool {
    matches!(status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed))
}

/// The `session/update` variant a call's frame came as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCallFrame {
    ToolCall,
    ToolCallUpdate,
}

impl ToolCallFrame {
    /// Its `sessionUpdate`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolCall => "tool_call",
            Self::ToolCallUpdate => "tool_call_update",
        }
    }
}

/// One frame of a call, the parent session's (`owner: None`) or a child session's. `params` is the whole notification, the `raw`
/// payload of its rows.
pub fn tool_call(
    state: &GrokNormalizerState,
    update: &ToolCallUpdate,
    params: &Value,
    method: ToolCallFrame,
    owner: Option<&ChildSession>,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// One live call, failed by the adapter: its end, and remembered as the adapter's.
pub fn fail_tool(state: &GrokNormalizerState, tool_call_id: &str, track: &ToolTrack, reason: &str) -> Vec<RuntimeEvent> {
    todo!()
}
