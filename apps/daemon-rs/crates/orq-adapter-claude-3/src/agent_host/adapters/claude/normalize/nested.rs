//! `normalize.ts` 3714–3949: a subagent's own frames, attributed to its task.
use super::ClaudeNormalizer;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalItemType, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventRaw};
use rt::json::Value;

/// One complete nested block: the assistant's prose, or its reasoning summary.
struct NestedMessage<'a> {
    item_type: CanonicalItemType,
    stream_kind: RuntimeContentStreamKind,
    text: &'a str,
    owning_task_id: Option<&'a str>,
    raw: RuntimeEventRaw,
}

impl ClaudeNormalizer {
    /// The task a nested frame belongs to: by the parent id, an alias, or the `task_description` the frame carries.
    pub(super) fn resolve_nested_owner(&self, parent_tool_use_id: &str, frame: &Value) -> Option<String> {
        todo!()
    }

    /// Keep a nested frame whose owner is not known yet. Bounded: the oldest parent's frames go first.
    pub(super) fn buffer_nested(&self, parent_tool_use_id: &str, message: &SDKMessage) {
        todo!()
    }

    /// Replay every buffered nested frame whose owner can now be resolved.
    pub(super) fn flush_pending_nested(&self) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Drop every buffered nested frame.
    pub(super) fn drop_pending_nested(&self) {
        todo!()
    }

    /// The items of a subagent's complete `assistant` frame, owned by its task.
    pub(super) fn nested_assistant_events(
        &self,
        message: &SDKMessage,
        parent_tool_use_id: &str,
        owning_task_id: Option<&str>,
    ) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// One complete nested block as a settled message row owned by its agent: `item.started`, `content.delta`, `item.completed`, every one of them
    /// carrying the `agentId`. Ingestion keys its message segments by `(turn, owner, role)`, so this opens and closes the AGENT's segment and
    /// never the parent's, and because the delta comes first the completion finalises a streamed block rather than writing a second row.
    fn nested_message_events(&self, input: NestedMessage<'_>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The task launched by this tool call.
    pub(super) fn agent_id_for_parent_tool_use(&self, parent_tool_use_id: Option<&str>) -> Option<String> {
        todo!()
    }

    /// Keep a model a subagent's snapshot named before its task started, up to `MAX_PENDING_TASK_MODELS`.
    pub(super) fn remember_pending_task_model(&self, tool_use_id: &str, model: String) {
        todo!()
    }
}
