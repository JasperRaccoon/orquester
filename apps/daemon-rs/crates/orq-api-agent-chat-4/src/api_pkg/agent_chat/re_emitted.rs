//! Port of packages/api/src/agent-chat/re-emitted.ts
//!
//! Re-emitted assistant copies in an old Claude log: one rule for every reader that shows a thread's messages. Hosts before
//! the pre-turn-stream fix wrote a CLI-started Claude turn's opening paragraph a SECOND time at `result`, and
//! `events.ndjson` is never rewritten, so those logs keep the copy. The GUI's timeline, the Orquester MCP (`last_reply`,
//! `reply`, the transcript's rows) and the workflow agent block's final text leave it out, in the parent view only.

use super::thread::{ThreadItem, ThreadMessageItem, ThreadMessageRole};
use indexmap::{IndexMap, IndexSet};
use rt::{json, str16};
use std::collections::HashMap;

/// Whether a thread of this adapter gets the [`re_emitted_assistant_copies`] repair: exactly a Claude thread. Only a
/// Claude log can hold a re-emitted copy; Codex narration may legitimately repeat itself. The one place that decision
/// lives. Takes the spelling: `Some(head.adapter.as_str())`.
pub fn repairs_re_emitted_assistant_copies(adapter: Option<&str>) -> bool {
    adapter == Some("claude")
}

/// The ids of the re-emitted assistant copies in one view: `owner_agent_id`'s messages, so one author's (`None` is the
/// parent's view; an item's empty `agent_id` is the parent's too). Per turn, its LAST assistant message when it is
/// finished and repeats the turn's FIRST finished one word for word: exactly where the copy sits and what it copies.
/// Nothing else is dropped, because a long Claude turn (a goal run is one turn of many rounds) may well repeat itself, or
/// end two rounds on the same words: dropping the later one would take the turn's real answer. Counted in the view the
/// caller hands in: a view that starts mid-turn (retention, a history page) compares with its own first message.
///
/// "Finished" is the message's raw `streaming` flag as the log left it, never its read-side liveness, on purpose: the
/// rule can then fail to drop a copy, never drop a message that might still be live.
pub fn re_emitted_assistant_copies(items: &[ThreadItem], owner_agent_id: Option<&str>) -> IndexSet<String> {
    let mut first_finished: HashMap<&str, &ThreadMessageItem> = HashMap::new();
    let mut last: IndexMap<&str, &ThreadMessageItem> = IndexMap::new();
    for message in items.iter().filter_map(ThreadItem::as_message) {
        if message.role != ThreadMessageRole::Assistant {
            continue;
        }
        let Some(turn_id) = message.turn_id.as_deref() else {
            continue;
        };
        if json::non_empty(message.agent_id.as_deref()) != owner_agent_id {
            continue;
        }
        last.insert(turn_id, message);
        if !message.streaming && !str16::trim(&message.text).is_empty() {
            first_finished.entry(turn_id).or_insert(message);
        }
    }
    let mut copies = IndexSet::new();
    for (turn_id, message) in last {
        if let Some(opening) = first_finished.get(turn_id)
            && !message.streaming
            && message.id != opening.id
            && message.text == opening.text
        {
            copies.insert(message.id.clone());
        }
    }
    copies
}

#[cfg(test)]
#[path = "re_emitted_test.rs"]
mod re_emitted_test;
