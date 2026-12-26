//! Port of apps/daemon/src/agent-host/adapters/grok/segments.ts
//!
//! Grok adapter: the segments a turn's words and thinking stream into (§4.5): the parent's assistant bubbles, and a subagent's own
//! words and thinking, which its child session streams as that agent's rows. `normalize.rs` routes the chunks here.
use super::normalizer_state::GrokNormalizerState;
use super::subagents::ChildSession;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::ContentBlock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeContentStreamKind, RuntimeEvent, RuntimeEventRaw};
use serde_json::Value;

/// A child's words: the agent's assistant message, a segment of its own (`assistant:…:agent:<task>:…`, so a turnless one can be
/// closed by its own `item.completed`: ingestion's `handleTurnlessCompletion`). Visible text ends the agent's thinking block; a
/// segment whose turn has ended is closed and a new one opens on the turn live now.
pub fn child_text(state: &GrokNormalizerState, child: &ChildSession, content: &ContentBlock, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// A child's thinking: the agent's reasoning row, one block per run of chunks.
pub fn child_reasoning(state: &GrokNormalizerState, child: &ChildSession, content: &ContentBlock, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    todo!()
}

/// The turn whose segments [`close_child_segments`] closes; `None` means the turnless ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentsOfTurn {
    pub turn_id: Option<String>,
}

/// Close a child's open segments: every one, or (`only` given) those riding that turn.
pub fn close_child_segments(state: &GrokNormalizerState, child: &ChildSession, only: Option<&SegmentsOfTurn>) -> Vec<RuntimeEvent> {
    todo!()
}

/// A chunk of the parent's words or thinking. `params` is the whole notification: the `raw` payload, and the prompt id in its
/// `_meta`. Reasoning is never attached to an assistant item and never opens or closes a segment; text of another prompt closes the
/// open bubble before it opens its own.
pub fn content_delta(
    state: &GrokNormalizerState,
    content: &ContentBlock,
    stream_kind: RuntimeContentStreamKind,
    params: &Value,
) -> Vec<RuntimeEvent> {
    todo!()
}

/// Close the parent's open assistant bubble, if any: a text-less `item.completed`.
pub fn close_assistant_segment(state: &GrokNormalizerState) -> Vec<RuntimeEvent> {
    todo!()
}
