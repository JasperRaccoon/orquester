//! Port of apps/daemon/src/agent-host/adapters/grok/history.ts
//!
//! Grok adapter: projecting a provider-side transcript into runtime events (E6, `AgentAdapter.projectHistory`).
//!
//! A thread resumed from a conversation the host has never seen has an empty timeline while the provider happily knows the whole
//! conversation. This module turns what Grok replays into the §4.2 events a timeline is built from, stamped so the fold can tell
//! reconstructed history from live traffic.
//!
//! **What Grok actually gives us.** There is no transcript RPC. The one source is the `session/load` replay (README 10): ordinary
//! `session/update` frames with `_meta.isReplay: true`, plus the xAI-private ones under `_x.ai/session/update`, a method name T3 does
//! not register at all, which is why an adapter that only knows `_x.ai/session_notification` sees none of the `turn_completed` rows
//! that delimit the turns.
//!
//! **What the replay holds.** The session's persisted update log with its streamed chunks already coalesced: a turn comes back as its
//! prompt, its reasoning and answer text in the order they were written, and every tool call, which this module folds into one row per
//! call, as the live path does. Token usage is still reported `unavailable` for every projected turn even when a replayed
//! `turn_completed` carries a usage block: the cost line belongs to the turns that ran in this thread.
use super::normalizer_state::GrokEventStamp;
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderThreadTurnSnapshot, RuntimeEvent, RuntimeTaskCompletedStatus, ThreadSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::rc::Rc;

/// The method stamped on every projected event's `raw`. The SOURCE is `HISTORICAL_RAW_SOURCE`, which is what a consumer keys on to know
/// the event describes something that already happened. The method is kept alongside it because it names *which* provider channel the
/// row was reconstructed from, the only way to tell a Grok projection from any other once the source is shared.
const GROK_HISTORY_RAW_METHOD: &str = "_x.ai/session/update#replay";

/// `_meta["x.ai/tool"]`: the CLI's own name, kind and namespace for a replayed call's tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryVendor {
    pub name: String,
    pub kind: String,
    pub namespace: String,
    pub read_only: bool,
}

/// A [`GrokHistoryItem::ToolCall`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryToolCall {
    pub tool_call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// ACP's `kind`, as the latest frame that named one said it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<GrokHistoryVendor>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub locations: Option<Value>,
}

/// A [`GrokHistoryItem::TaskCompleted`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokHistoryTaskCompleted {
    pub task_id: String,
    pub status: RuntimeTaskCompletedStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

/// A [`GrokHistoryItem::ObservedTurn`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryObservedTurn {
    pub provider_prompt_id: Option<String>,
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation_category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// One opaque item of a `ThreadSnapshot` turn (§4.1 calls these opaque; this is the shape THIS adapter puts in them, as JSON:
/// `rt::json::to_value(&item)`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrokHistoryItem {
    UserMessage { text: String },
    AssistantMessage { text: String },
    Reasoning { text: String },
    ToolCall(GrokHistoryToolCall),
    /// A background task's end the replay recorded (`subagent_finished`, `task_completed`): the live path's `task.completed` row.
    TaskCompleted(GrokHistoryTaskCompleted),
    /// A turn this process observed live; it carries no restorable content.
    ObservedTurn(GrokHistoryObservedTurn),
}

/// What [`project_grok_history`] is given.
#[derive(Clone)]
pub struct ProjectHistoryDeps {
    pub thread_id: String,
    pub stamp: Rc<dyn Fn() -> GrokEventStamp>,
}

/// Project a `ThreadSnapshot` into the events a timeline is rebuilt from.
///
/// Per turn: `turn.started`, then an `item.completed` for each restorable item, then `turn.completed {state:"completed", tokenUsage:
/// unavailable}`. A turn with nothing restorable (the `observed_turn` marker, i.e. a turn this process ran and already streamed)
/// contributes nothing, because its events are already in the host's log and projecting them again would double them.
///
/// Empty when there is nothing to project.
pub fn project_grok_history(snapshot: &ThreadSnapshot, deps: &ProjectHistoryDeps) -> Vec<RuntimeEvent> {
    todo!()
}

/// The text item a chunk kind accumulates into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextKind {
    UserMessage,
    AssistantMessage,
    Reasoning,
}

/// Accumulates the frames `session/load` replays into turns.
///
/// The delimiter is the private channel's `turn_completed`, which names its `prompt_id`, the provider's own turn id. Items keep the
/// order the replay wrote them in: consecutive chunks of one kind are one message, a chunk of another kind or a tool call ends it. A
/// tool call's frames fold into the one item its first frame opened. Anything left over at the end is a turn the agent never finished
/// recording, and is kept under a synthetic id so it is not silently lost.
#[derive(Default)]
pub struct GrokHistoryCollector {
    turns: Vec<ProviderThreadTurnSnapshot>,
    pending: Vec<GrokHistoryItem>,
    /// The open turn's calls by id, each at its index in `pending`.
    calls: IndexMap<String, usize>,
    segment: Option<(TextKind, String)>,
}

impl GrokHistoryCollector {
    /// `new GrokHistoryCollector()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// One replayed `session/update` body.
    pub fn observe_acp_update(&mut self, update: &Map<String, Value>) {
        todo!()
    }

    /// One replayed `_x.ai/session/update` body.
    pub fn observe_xai_update(&mut self, update: &Map<String, Value>) {
        todo!()
    }

    /// Every turn the replay produced, oldest first. Closes the open one.
    pub fn snapshot_turns(&mut self) -> Vec<ProviderThreadTurnSnapshot> {
        todo!()
    }
}
