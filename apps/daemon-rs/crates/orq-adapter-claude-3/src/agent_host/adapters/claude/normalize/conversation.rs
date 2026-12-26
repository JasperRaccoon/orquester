//! `normalize.ts` 1978–2497 and 4728–4733: the complete `user`, `assistant` and `result` messages.
use super::ClaudeNormalizer;
use super::state::ToolInFlight;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::json::{Map, Value};
use std::rc::Rc;

/// The model id the CLI stamps on every message it wrote itself rather than streamed.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// The frame's `tool_use_result`, when it is an object.
fn read_tool_use_result(message: &SDKMessage) -> Option<&Map<String, Value>> {
    message.get("tool_use_result")?.as_object()
}

/// What `tool_denied_event` writes.
struct ToolDenied<'a> {
    tool_name: &'a str,
    tool_use_id: &'a str,
    text: &'a str,
    message: &'a SDKMessage,
    tool: Option<&'a ToolInFlight>,
    /// The owner of a denied call the adapter never saw start: its frame's.
    agent_id: Option<&'a str>,
}

impl ClaudeNormalizer {
    /// A `user` frame: a goal frame, or the results of calls.
    pub(super) fn handle_user_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A `user` frame's `tool_result` blocks, each completing the call it answers. `workflow_agent` marks a record read from a workflow agent's
    /// transcript: its background shells are not the session's to tail, and its step list is not the parent's plan.
    pub(super) fn tool_result_events(&self, message: &SDKMessage, nested_owner: Option<&str>, workflow_agent: bool) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `tool.denied` for a call the CLI's own policy refused.
    fn tool_denied_event(&self, input: ToolDenied<'_>) -> RuntimeEvent {
        todo!()
    }

    /// The subagent a tool call belongs to, while the call is in flight; `None` for the main agent's.
    pub fn tool_use_owner(&self, tool_use_id: &str) -> Option<String> {
        todo!()
    }

    /// The in-flight call with this `tool_use_id`, and its key: a parent call is keyed by its stream content index, a subagent's by a negative
    /// synthetic key, so the id is the only lookup that finds both.
    pub(super) fn in_flight_entry(&self, tool_use_id: &str) -> Option<(i64, Rc<ToolInFlight>)> {
        todo!()
    }

    /// A complete `assistant` frame: a subagent's (attributed to its task), or the parent's, which opens a synthetic turn when none is open.
    pub(super) fn handle_assistant_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A text block that never streamed (no `includePartialMessages`, or a block the stream closed before the deltas arrived) is backfilled from
    /// the assistant snapshot so it is never an empty bubble. With `complete` the block is also finished here, text and all, instead of at the
    /// `result`.
    fn backfill_assistant_text_from_snapshot(&self, message: &SDKMessage, complete: bool) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The `result`: the CLI's run is over.
    pub(super) fn handle_result_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }
}
