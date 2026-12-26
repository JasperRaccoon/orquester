//! Port of apps/daemon/src/agent-host/orchestration/wire-window.ts
//!
//! The bounded snapshot: which rows of the retained window a cold `snapshot` frame leaves to "load older" (`GET …/history`), for a client that asks
//! for one (`ThreadReadWindow` `recent`, on the stream and on `GET …/thread`).
//!
//! The fold keeps up to 2 000 messages and 500 parent activities (plus every agent's own), and a cold stream used to send all of it in one line: 4 MiB
//! on a long thread, which a lossy mobile link restarts from zero every time it drops. The window a client paints first needs only the latest turns;
//! the rest is already reachable as history pages, which are blocks of the LOG ending below a cursor (`plan_history_block`). So the frame keeps the
//! newest turns whole and drops, of the settled turns before them, exactly the rows a history page serves and nothing the client derives live state
//! from. The fold, `state.json`, the fold snapshot and the log are untouched: this is a read-time projection, like the §5.6 slimming it runs after.
//!
//! Two halves, both pure:
//! - [`wire_window_cut`] picks the oldest turn the frame keeps whole: the newest [`WIRE_WINDOW_MAX_TURNS`] started turns, fewer once their rows pass
//!   [`WIRE_WINDOW_BUDGET_BYTES`], never fewer than [`WIRE_WINDOW_MIN_TURNS`], and never past a turn that has not settled;
//! - [`trim_to_wire_window`] drops the rows of the turns before it that are not protected and that the caller places wholly below the cut in the log
//!   (the host asks the thread index). What stays protected, and why:
//!   - a turnless row (bar a prompt, which belongs to the turn that names it), and any row of a kept or unknown turn;
//!   - a subagent's row (`is_agent_owned_activity`, a message's `agent_id`), and an output chunk of a call a subagent owns: an agent's drill-in reads
//!     the window and never the history, so its rows have no other way in;
//!   - every `task.*` and `tool.progress` row: the client re-derives the roster from the activities it holds (`createRosterEngine`), and a launch row
//!     anchors its agent on the timeline;
//!   - every row of a request no `*.resolved` row closed: the client re-derives pending approvals and questions from the rows it holds. A resolved
//!     request's rows go like any row; its tombstone goes with them, exactly as when retention evicts them;
//!   - compaction markers ("rewind to here" and the divider read them) and goal rows;
//!   - every row of a call or a background task still open (`open_work_of`);
//!   - the newest parent row of each activity kind and the newest parent message of each role: whatever "latest of" reading a surface makes (the plan
//!     checklist, the context meter) answers what it answered. Not where a row is only read beside another the trim may drop: request rows go by the
//!     rule above, a plan's deltas only with their plan, and the newest plan proposal only while no later prompt implemented it (a kept plan whose
//!     implementing prompt went would read as not implemented, and the composer would offer it again);
//!   - a call is dropped whole or kept whole: one kept row keeps all of its.
//!
//! The cut's cursor is one the history route already honours (`block_cursor`, a `before_seq` at the kept turn's first line), so a client of any version
//! pages the dropped turns back exactly as it pages rows retention evicted, merging above what it holds and rendering a row it already has once.
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{StartedTurn, ThreadItem, ThreadMessageRole, Turn};
use std::collections::HashMap;

/// At most this many started turns are sent whole; older ones are a "load older" away.
const WIRE_WINDOW_MAX_TURNS: usize = 10;
/// At least this many, whatever their size: the turn the user is on and the one before it.
const WIRE_WINDOW_MIN_TURNS: usize = 2;
/// Past this many bytes of the kept turns' trimmable rows (slimmed, as JSON, counted as the JSON text's `length`), no older turn is added. Measured per
/// turn, so the turn that crosses it is still kept whole; a turn is never split.
const WIRE_WINDOW_BUDGET_BYTES: usize = 512 * 1024;

const PLAN_COMPLETED_KIND: &str = "turn.proposed.completed";
const PLAN_DELTA_KIND: &str = "turn.proposed.delta";

/// Where the frame's window begins ([`wire_window_cut`]). It borrows the turns it was cut from.
#[derive(Clone, Debug)]
pub struct WireWindowCut<'a> {
    /// The oldest started turn the frame keeps whole.
    pub oldest_kept: StartedTurn<'a>,
    /// The ids of the settled turns before it, oldest first, whose unprotected rows may go.
    pub trimmable: IndexSet<&'a str>,
    /// A started turn's `user_message_id` → its turn id.
    prompt_turn: HashMap<&'a str, &'a str>,
}

impl WireWindowCut<'_> {
    /// The turn a row belongs to: its own, or, for a prompt, which is written before its turn has an id, the started turn that names it as its
    /// `user_message_id`. `None` for any other turnless row.
    pub fn turn_of<'s>(&'s self, item: &'s ThreadItem) -> Option<&'s str> {
        turn_of(&self.prompt_turn, item)
    }
}

fn turn_of<'s>(prompt_turn: &'s HashMap<&str, &str>, item: &'s ThreadItem) -> Option<&'s str> {
    item.turn_id().or_else(|| {
        let message = item.as_message().filter(|message| message.role == ThreadMessageRole::User)?;
        prompt_turn.get(message.id.as_str()).copied()
    })
}

/// The oldest turn the frame keeps, and the turns before it; `None` when every started turn is kept. `items` are the slimmed rows, sized as they go
/// out.
pub fn wire_window_cut<'a>(turns: &'a [Turn], items: &[ThreadItem]) -> Option<WireWindowCut<'a>> {
    todo!()
}

/// `items` without the trimmable rows the caller places wholly under the cut; see the module doc for what is never trimmed. `None` when nothing goes.
///
/// `place_below` is asked once, with every candidate (never with none), and answers in their order whether it places each one there: TS's
/// `new Set(candidates.filter(below))` is `candidates.iter().map(below).collect()`. A candidate past the end of the answer is not placed.
pub fn trim_to_wire_window(
    items: &[ThreadItem],
    cut: &WireWindowCut<'_>,
    place_below: impl FnOnce(&[ThreadItem]) -> Vec<bool>,
) -> Option<Vec<ThreadItem>> {
    todo!()
}
