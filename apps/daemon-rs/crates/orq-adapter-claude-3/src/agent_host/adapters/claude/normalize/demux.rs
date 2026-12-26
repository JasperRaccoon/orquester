//! `normalize.ts` 1308–1543, 2499–2827, 4735–4790 and 4919–4947: the demux, thread identity, compaction and the `system` frames.
use super::ClaudeNormalizer;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventRaw};
use rt::json::Value;

/// Wire-only frames that are real but absent from the SDK's exported union. `command_lifecycle` alone is two or three frames per turn
/// (fixtures README observation 6); without this they would each become a spurious `runtime.warning`.
const UNDECLARED_TOP_LEVEL_TYPES: [&str; 2] = ["command_lifecycle", "keep_alive"];
const UNDECLARED_SYSTEM_SUBTYPES: [&str; 2] = ["vcs_state_changed", "code_change_published"];

/// The opening sentence of the CLI's own compaction summary. Only ever used when a boundary named no `anchor_uuid`: the anchor is the real
/// join.
const COMPACT_SUMMARY_PREAMBLE: &str = "This session is being continued from a previous conversation that ran out of context.";

/// What [`describe_unknown_sdk_message`]'s preview leaves out.
const SDK_MESSAGE_NOISE_KEYS: [&str; 5] = ["type", "subtype", "uuid", "session_id", "parent_tool_use_id"];

/// `<kind> is not handled`, with a preview of what it carried.
fn describe_unknown_sdk_message(kind: &str, message: &Value) -> String {
    todo!()
}

/// A JSON array's non-empty strings; empty for anything else.
pub(super) fn read_string_array(value: Option<&Value>) -> Vec<String> {
    todo!()
}

impl ClaudeNormalizer {
    /// One SDK message in, the runtime events it means out.
    pub fn handle_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// A call's heartbeat, owned by the CALL: the in-flight tool's owner, else the agent its frame's `parent_tool_use_id` names. `task_id`
    /// counts only for a surfaced subagent, and only when neither the call nor the frame names an owner (fixtures README observation 22). It
    /// rides the call's own turn, as every event of the call does.
    fn tool_progress_event(&self, message: &SDKMessage) -> RuntimeEvent {
        todo!()
    }

    /// The text of the synthetic summary frame the held boundary is waiting for, or `None` for every other frame. The anchor is the join; the
    /// preamble match is only the fallback for a boundary that named no anchor (fixtures README observation 20).
    fn compaction_summary_of(&self, message: &SDKMessage) -> Option<String> {
        todo!()
    }

    /// Emit a held compaction marker, with the summary when one was found. Every exit from the one-frame hold goes through here: the next
    /// frame, a turn end and a closing session alike, so the marker can never be lost.
    pub(super) fn release_pending_compaction(&self, summary: Option<&str>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `thread.started`, once, and the CLI's session id whenever a frame carries one. A `hook_*` frame carries no durable session id and must
    /// not move the resume cursor (§4.5 "Traps").
    fn ensure_thread_id(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The `system` subtypes.
    fn handle_system_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `system/init` is emitted once **per turn**, not once per session (fixtures README observation 5), so it is treated as idempotent state
    /// and diffed: only a model that differs from the one this adapter asked for becomes an event, and that is a real reroute.
    fn handle_init(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        todo!()
    }
}
