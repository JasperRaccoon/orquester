//! Port of apps/daemon/src/agent-host/orchestration/resume.ts
//!
//! Agent host: the §6.1 create-time resume (spec §4.1 "resumeCursor", §6.1).
//!
//! `resumeCursor` is adapter-owned, but a thread created from the resume picker has only a conversation id. §4.1 pins the shapes, so the
//! host builds the minimal cursor for the adapter and refuses (400 `RESUME_UNAVAILABLE`) rather than opening a fresh thread the user
//! believes is their old one.
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use serde_json::Value;

/// Whether an id may name a provider conversation: 1 to 256 chars, never starting with `-` (it can never arrive as a flag), no `..` segment.
/// TS takes `unknown`: a value that is not a string is not usable (`value.as_str().is_some_and(is_usable_conversation_id)`).
pub fn is_usable_conversation_id(value: &str) -> bool {
    let _ = value;
    todo!()
}

/// The minimal cursor for each adapter, exactly as §4.1 documents it. Adapters must accept this partial form: Claude's full cursor
/// additionally carries `resumeSessionAt`, `turnCount` and `turnStartMessageIds`, which the adapter refreshes itself on the first turn.
pub fn resume_cursor_for(adapter: AgentAdapterId, thread_id: &str, conversation_id: &str) -> Value {
    let _ = (adapter, thread_id, conversation_id);
    todo!()
}
