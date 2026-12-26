//! Port of packages/api/src/agent-chat/call-anchor.ts
//!
//! A tool call is visible only if a row names a turn, has an agent owner, or closes the call. Legacy logs can retain
//! unanchored start/update rows after a rewind or session stop; showing or closing those would resurrect work from a
//! removed turn.
//!
//! Shared by the GUI timeline, MCP transcript, and host orphan reconciliation. Reconciliation must not add a closer to an
//! unanchored call: that closer would make the call visible again.

use super::open_work::CALL_CLOSER_KINDS;
use orq_api_agent_chat_4::api_pkg::agent_chat::{compaction::is_agent_owned_activity, thread::ThreadActivityItem};

/// The rows of a tool call the rule reads: `CALL_OPENER_KINDS`, `CALL_CLOSER_KINDS` and its streamed output chunks.
pub const CALL_ROW_KINDS: &[&str] = &["tool.started", "tool.updated", "tool.completed", "tool.denied", "tool.output"];

/// Whether `row`, a row of a tool call, anchors the call: it names a turn, an agent owns it, or it closes the call.
pub fn anchors_call(row: &ThreadActivityItem) -> bool {
    row.turn_id.as_deref().is_some_and(|id| !id.is_empty())
        || is_agent_owned_activity(row)
        || CALL_CLOSER_KINDS.contains(&row.activity_kind.as_str())
}
