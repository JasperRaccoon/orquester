//! Port of packages/api/src/agent-chat/re-emitted.ts
//!
//! Re-emitted assistant copies in an old Claude log (spec §7.3): one rule for every reader that shows a thread's
//! messages. Hosts before the pre-turn-stream fix wrote a CLI-started Claude turn's opening paragraph a SECOND time at
//! `result`, and `events.ndjson` is never rewritten, so those logs keep the copy. Two readers leave it out, both in the
//! parent view only: the GUI's timeline and the Orquester MCP (`last_reply`, `reply`, the transcript's rows).

use super::thread::ThreadItem;
use indexmap::IndexSet;

/// Whether a thread of this adapter gets the [`re_emitted_assistant_copies`] repair: exactly a Claude thread. Only a
/// Claude log can hold a re-emitted copy; Codex narration may legitimately repeat itself. The one place that decision
/// lives. Takes the spelling: `Some(head.adapter.as_str())`.
pub fn repairs_re_emitted_assistant_copies(_adapter: Option<&str>) -> bool {
    todo!()
}

/// The ids of the re-emitted assistant copies in one view: `owner_agent_id`'s messages, so one author's (`None` is the
/// parent's view; an item's empty `agent_id` is the parent's too). Per turn, its LAST assistant message when it is
/// finished and repeats the turn's FIRST finished one word for word: exactly where the copy sits and what it copies.
/// Nothing else is dropped, because a long Claude turn may well repeat itself, or end two rounds on the same words:
/// dropping the later one would take the turn's real answer. Counted in the view the caller hands in: a view that starts
/// mid-turn (retention, a history page) compares with its own first message.
///
/// "Finished" is the message's raw `streaming` flag as the log left it, never its read-side liveness, on purpose: the
/// rule can then fail to drop a copy, never drop a message that might still be live.
pub fn re_emitted_assistant_copies(_items: &[ThreadItem], _owner_agent_id: Option<&str>) -> IndexSet<String> {
    todo!()
}
