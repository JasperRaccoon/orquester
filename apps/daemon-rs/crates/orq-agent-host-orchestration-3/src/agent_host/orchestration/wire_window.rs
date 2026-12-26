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
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CALL_CLOSER_KINDS, CALL_OPENER_KINDS, REQUEST_ACTIVITY_KINDS, StartedTurn, ThreadActivityItem, ThreadItem, ThreadMessageRole, Turn,
    is_agent_owned_activity, is_compaction_activity, is_plan_implementation_message, open_work_of, started_turns,
};
use rt::{json, str16};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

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
    let started = started_turns(turns);
    if started.len() <= WIRE_WINDOW_MIN_TURNS {
        return None;
    }
    // Nothing at or after an unsettled turn goes: its rows are live.
    let floor = started.iter().position(|turn| !turn.turn.state.is_settled()).unwrap_or(started.len());
    let mut prompt_turn = HashMap::new();
    for turn in &started {
        if let Some(user_message_id) = turn.turn.user_message_id.as_deref() {
            prompt_turn.insert(user_message_id, turn.turn_id);
        }
    }
    // Grouped by turn first; only the turns the walk below reaches are measured.
    let mut rows_by_turn: HashMap<&str, Vec<&ThreadItem>> = started.iter().map(|turn| (turn.turn_id, Vec::new())).collect();
    for item in items {
        if let Some(rows) = turn_of(&prompt_turn, item).and_then(|turn_id| rows_by_turn.get_mut(turn_id))
            && !owned_by_agent(item)
        {
            rows.push(item);
        }
    }
    let mut oldest = started.len();
    let mut kept = 0;
    let mut bytes = 0;
    while oldest > 0 {
        if kept >= WIRE_WINDOW_MIN_TURNS && (kept >= WIRE_WINDOW_MAX_TURNS || bytes >= WIRE_WINDOW_BUDGET_BYTES) {
            break;
        }
        oldest -= 1;
        kept += 1;
        bytes += rows_by_turn[started[oldest].turn_id].iter().map(|item| str16::len(&json::stringify(item))).sum::<usize>();
    }
    drop(rows_by_turn);
    oldest = oldest.min(floor);
    if oldest == 0 {
        return None;
    }
    Some(WireWindowCut { oldest_kept: started[oldest], trimmable: started[..oldest].iter().map(|turn| turn.turn_id).collect(), prompt_turn })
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
    let activities: Vec<Rc<ThreadActivityItem>> = items.iter().filter_map(ThreadItem::as_activity).cloned().collect();
    let open = open_work_of(&activities);
    let open_calls: HashSet<&str> = open.calls.iter().map(|call| call.tool_use_id.as_str()).collect();
    let open_tasks: HashSet<&str> = open.tasks.iter().map(|task| task.task_id.as_str()).collect();
    // A subagent's calls: an unstamped output chunk of one is the agent's (`agent_item_filter`).
    let agent_calls: HashSet<&str> = activities
        .iter()
        .filter(|activity| is_call_lifecycle(activity) && is_agent_owned_activity(activity))
        .filter_map(|activity| id_in(activity, "toolUseId"))
        .collect();
    // Requests no `*.resolved` row closed: the client re-derives pending cards from these rows.
    let resolved: HashSet<&str> =
        activities.iter().filter(|activity| activity.activity_kind.ends_with(".resolved")).filter_map(|activity| request_id_of(activity)).collect();
    // The newest parent row of each kind and the newest parent message of each role, but never a request row (the rule above decides those as a pair: a
    // lone `*.requested` would reopen as pending on the client) nor a plan's streamed delta (it is read only with its plan, below).
    let mut newest: HashSet<RowId> = HashSet::new();
    let mut newest_plan = None;
    let (mut seen_kinds, mut seen_roles) = (HashSet::new(), HashSet::new());
    for item in items.iter().rev() {
        if owned_by_agent(item) {
            continue;
        }
        let first = match item {
            ThreadItem::Activity(activity) => {
                let kind = activity.activity_kind.as_str();
                if REQUEST_ACTIVITY_KINDS.contains(&kind) || kind == PLAN_DELTA_KIND {
                    continue;
                }
                let first = seen_kinds.insert(kind);
                if first && kind == PLAN_COMPLETED_KIND {
                    newest_plan = Some(activity);
                }
                first
            }
            ThreadItem::Message(message) => seen_roles.insert(message.role.as_str()),
        };
        if first {
            newest.insert(row_id(item));
        }
    }
    // The newest plan proposal is kept only while nothing implemented it: the client retires a plan by the first later prompt that implements it, which a
    // trimmed turn takes with it, and a kept plan without it would offer "Implement" again. Implemented, it goes with its turn like any row; the composer
    // then offers nothing, as it does for an implemented plan. A plan that streamed its text keeps its turn's deltas, which hold it.
    if let Some(plan) = newest_plan {
        let implemented = items.iter().any(|other| {
            !owned_by_agent(other)
                && other.as_message().is_some_and(|message| {
                    message.role == ThreadMessageRole::User
                        && str16::compare(&message.created_at, &plan.created_at).is_gt()
                        && is_plan_implementation_message(&message.text)
                })
        });
        if implemented {
            newest.remove(&activity_id(plan));
        } else if json::get_str(&plan.payload, &["planMarkdown"]).is_none() {
            newest.extend(activities.iter().filter(|delta| delta.activity_kind == PLAN_DELTA_KIND && delta.turn_id == plan.turn_id).map(activity_id));
        }
    }
    let is_protected = |item: &ThreadItem| {
        if owned_by_agent(item) || newest.contains(&row_id(item)) {
            return true;
        }
        let ThreadItem::Activity(item) = item else { return false };
        let kind = item.activity_kind.as_str();
        if kind.starts_with("task.") || kind == "tool.progress" || kind.starts_with("goal.") || is_compaction_activity(item) {
            return true;
        }
        if REQUEST_ACTIVITY_KINDS.contains(&kind) {
            return request_id_of(item).is_none_or(|request_id| !resolved.contains(request_id));
        }
        id_in(item, "toolUseId").is_some_and(|call_id| open_calls.contains(call_id) || agent_calls.contains(call_id))
            || id_in(item, "taskId").is_some_and(|task_id| open_tasks.contains(task_id))
    };

    let candidates: Vec<ThreadItem> = items
        .iter()
        .filter(|item| cut.turn_of(item).is_some_and(|turn_id| cut.trimmable.contains(turn_id)) && !is_protected(item))
        .cloned()
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let placed = place_below(&candidates);
    let mut dropped: HashSet<RowId> = candidates.iter().zip(placed).filter(|(_, placed)| *placed).map(|(item, _)| row_id(item)).collect();
    if dropped.is_empty() {
        return None;
    }
    // A call goes whole or not at all: one row it keeps keeps every row of it.
    let kept_calls: HashSet<&str> = activities
        .iter()
        .filter(|activity| !dropped.contains(&activity_id(activity)))
        .filter_map(|activity| id_in(activity, "toolUseId"))
        .collect();
    for activity in &activities {
        if id_in(activity, "toolUseId").is_some_and(|call_id| kept_calls.contains(call_id)) {
            dropped.remove(&activity_id(activity));
        }
    }
    (!dropped.is_empty()).then(|| items.iter().filter(|item| !dropped.contains(&row_id(item))).cloned().collect())
}

/// A row by its identity, as TS's `Set<ThreadItem>` holds it.
type RowId = *const ();

fn row_id(item: &ThreadItem) -> RowId {
    match item {
        ThreadItem::Message(message) => Rc::as_ptr(message).cast(),
        ThreadItem::Activity(activity) => activity_id(activity),
    }
}

fn activity_id(activity: &Rc<ThreadActivityItem>) -> RowId {
    Rc::as_ptr(activity).cast()
}

fn id_in<'a>(activity: &'a ThreadActivityItem, key: &str) -> Option<&'a str> {
    json::get_str(&activity.payload, &[key]).filter(|id| !str16::trim(id).is_empty())
}

fn request_id_of(activity: &ThreadActivityItem) -> Option<&str> {
    json::get_str(&activity.payload, &["requestId"]).filter(|id| !id.is_empty())
}

fn is_call_lifecycle(activity: &ThreadActivityItem) -> bool {
    let kind = activity.activity_kind.as_str();
    CALL_OPENER_KINDS.contains(&kind) || CALL_CLOSER_KINDS.contains(&kind)
}

/// A subagent's row: it renders only in that agent's drill-in, which reads the window alone.
fn owned_by_agent(item: &ThreadItem) -> bool {
    match item {
        ThreadItem::Activity(activity) => is_agent_owned_activity(activity),
        ThreadItem::Message(message) => message.agent_id.as_deref().is_some_and(|agent_id| !str16::trim(agent_id).is_empty()),
    }
}

#[cfg(test)]
#[path = "wire_window_test.rs"]
mod wire_window_test;
