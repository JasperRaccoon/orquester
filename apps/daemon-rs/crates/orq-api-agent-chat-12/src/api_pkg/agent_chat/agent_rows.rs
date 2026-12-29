//! Port of packages/api/src/agent-chat/agent-rows.ts
//!
//! On-demand agent rows: what a cold snapshot may leave out, and how the client puts it back (opt-in `?agentRows=on-demand`,
//! `wire`'s `AGENT_ROWS_QUERY_PARAM`).
//!
//! On a subagent-heavy thread nearly all of a snapshot is the agents' own rows (97% of the biggest real one), which only that
//! agent's drill-in renders. So a snapshot that opted in leaves out the ON-DEMAND rows ([`on_demand_row_owner`]) of every agent
//! its own roster shows SETTLED ([`is_on_demand_agent`]), lists those agents (`ThreadSnapshotPayload::omitted_agent_ids`), and
//! the client loads one agent's rows when its drill-in opens or it comes back to life: the host writes them into the client's
//! own stream as one [`AgentRowsFrame`], in order with its events ([`agent_rows_frame_of`]), and the client replaces that
//! agent's on-demand rows with them ([`apply_agent_rows`]).
//!
//! An on-demand row is one nothing but the drill-in reads, never one the parent's view or the fold's own derivations read:
//!
//! - a message an agent wrote (`agent_id` set): the parent's timeline drops it, and the head, the prompt list, the MCP's
//!   replies and the re-emitted-copy repair read the parent's alone;
//! - an agent's own tool call rows ([`ON_DEMAND_AGENT_ACTIVITY_KINDS`], `agent_id` set): agent-internal to the parent;
//! - an older log's unstamped output chunk of such a call: it inherits the call's owner on the read side, and only while the
//!   call's own rows are there, so it goes and comes back with them, or the parent's timeline would show it as a stray "Tool
//!   output" row.
//!
//! Never left out: every `task.*` and `tool.progress` row (the roster is rebuilt from them, and an agent's launch and terminal
//! rows place it in the parent's timeline), every request row (pending is derived from them, and a snapshot re-tombstones from
//! them), every other kind (goal, plan, compaction, warning rows, …: not drill-in-only, or not worth the doubt), a call a
//! pending approval names (its card joins the call's rows), a background shell's or a monitor's rows (their drill-in is one row
//! and the roster reads their output), a loop's or a goal's, and the rows of an agent the roster does not list.
//!
//! The fold, `state.json`, the log and the index are never touched: the omission is the snapshot's projection only.

use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ACTIVE_SUBAGENT_STATUSES, PendingRequests, RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus,
    ThreadActivityItem, ThreadItem, ThreadSnapshotPayload,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::open_work::{CALL_CLOSER_KINDS, CALL_OPENER_KINDS};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{FoldSideTable, ThreadFoldState};
use orq_api_agent_chat_11::api_pkg::agent_chat::wire::AgentRowsFrame;
use rt::{json, str16};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The activity kinds of an agent's own rows that its drill-in alone renders.
pub const ON_DEMAND_AGENT_ACTIVITY_KINDS: &[&str] = &["tool.started", "tool.updated", "tool.completed", "tool.output", "tool.denied"];

fn is_call_lifecycle_kind(activity_kind: &str) -> bool {
    CALL_OPENER_KINDS.contains(&activity_kind) || CALL_CLOSER_KINDS.contains(&activity_kind)
}

/// A string that is not blank, as written: untrimmed, since views compare ids verbatim.
pub fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|id| !str16::trim(id).is_empty())
}

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str16::trim).filter(|text| !text.is_empty())
}

fn payload_str<'a>(activity: &'a ThreadActivityItem, key: &str) -> Option<&'a str> {
    json::get_str(&activity.payload, &[key])
}

fn sorted_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut sorted: Vec<String> = ids.into_iter().map(str::to_owned).collect();
    sorted.sort_by(|a, b| str16::compare(a, b));
    sorted
}

/// Whether the roster row of these kinds is an agent whose on-demand rows a snapshot may leave out at all
/// ([`is_on_demand_agent`] adds that it is settled): an agent, not a background shell or monitor, and not a loop or a goal,
/// which drive work and do none.
pub fn may_omit_agent_rows(agent_kind: RuntimeSubagentAgentKind, kind: RuntimeSubagentKind) -> bool {
    agent_kind == RuntimeSubagentAgentKind::Agent && !matches!(kind, RuntimeSubagentKind::Loop | RuntimeSubagentKind::Goal)
}

/// A SETTLED agent per the roster: not at work (`pending`, `running` and `waiting` are, the notion every client reader shares:
/// [`ACTIVE_SUBAGENT_STATUSES`]). A row the session-death pass already turned `interrupted` is settled, and so is an `idle`
/// one: when it runs again its first live row loads it back.
pub fn is_on_demand_agent(agent_kind: RuntimeSubagentAgentKind, kind: RuntimeSubagentKind, status: RuntimeSubagentStatus) -> bool {
    may_omit_agent_rows(agent_kind, kind) && !ACTIVE_SUBAGENT_STATUSES.contains(&status)
}

/// `toolUseId` (trimmed) → the agent that owns the call, read off its lifecycle rows: the last owned lifecycle row of a call in
/// list order names its owner, top-level `agent_id` first, then `payload.agentId`. Borrows from `items`; its order says nothing.
pub fn agent_call_owners_of(items: &[ThreadItem]) -> HashMap<&str, &str> {
    let mut owners = HashMap::new();
    for activity in items.iter().filter_map(ThreadItem::as_activity) {
        if !is_call_lifecycle_kind(&activity.activity_kind) {
            continue;
        }
        let owner = non_blank(activity.agent_id.as_deref()).or_else(|| non_blank(payload_str(activity, "agentId")));
        if let (Some(call_id), Some(owner)) = (trimmed(payload_str(activity, "toolUseId")), owner) {
            owners.insert(call_id, owner);
        }
    }
    owners
}

/// A `tool.output` row with no owner of its own.
fn is_unstamped_chunk(activity: &ThreadActivityItem) -> bool {
    activity.activity_kind == "tool.output"
        && non_blank(activity.agent_id.as_deref()).is_none()
        && non_blank(payload_str(activity, "agentId")).is_none()
}

/// The agent `item` is an on-demand row of, or `None` when it is no on-demand row: a message the agent wrote, one of its own
/// call rows, or an unstamped chunk of one of its calls (`call_owners`: [`agent_call_owners_of`] over the same list). Ownership
/// is the drill-in's own: the top-level `agent_id`, verbatim.
pub fn on_demand_row_owner<'a>(item: &'a ThreadItem, call_owners: &HashMap<&'a str, &'a str>) -> Option<&'a str> {
    let activity = match item {
        ThreadItem::Message(message) => return non_blank(message.agent_id.as_deref()),
        ThreadItem::Activity(activity) => activity,
    };
    if !ON_DEMAND_AGENT_ACTIVITY_KINDS.contains(&activity.activity_kind.as_str()) {
        return None;
    }
    if let Some(owner) = non_blank(activity.agent_id.as_deref()) {
        return Some(owner);
    }
    if !is_unstamped_chunk(activity) {
        return None;
    }
    call_owners.get(trimmed(payload_str(activity, "toolUseId"))?).copied()
}

/// The calls a pending approval names: their rows stay, the card joins them.
fn calls_pending_approval(pending: &PendingRequests) -> HashSet<&str> {
    pending.approvals.iter().filter_map(|approval| trimmed(approval.tool_use_id.as_deref())).collect()
}

fn call_id_of(item: &ThreadItem) -> Option<&str> {
    trimmed(payload_str(item.as_activity()?, "toolUseId"))
}

/// The snapshot an opted-in read sends: `snapshot` without the on-demand rows of every settled agent its own roster lists
/// ([`is_on_demand_agent`]), and those agents in `omitted_agent_ids` (sorted; only the ones that had a row left out). `snapshot`
/// itself, untouched, when nothing is left out. Applied to the snapshot as it goes on the wire, after slimming, as one step of
/// the projection, so a full read stays byte-identical.
pub fn omit_on_demand_agent_rows(snapshot: ThreadSnapshotPayload) -> ThreadSnapshotPayload {
    let settled: HashSet<&str> = snapshot
        .roster
        .iter()
        .filter(|row| is_on_demand_agent(row.agent_kind, row.kind, row.status))
        .map(|row| row.id.as_str())
        .collect();
    if settled.is_empty() {
        return snapshot;
    }
    let call_owners = agent_call_owners_of(&snapshot.items);
    let pending_calls = calls_pending_approval(&snapshot.pending);
    let mut omitted = HashSet::new();
    let mut items = Vec::new();
    for item in &snapshot.items {
        if let Some(owner) = on_demand_row_owner(item, &call_owners)
            && settled.contains(owner)
            && call_id_of(item).is_none_or(|call_id| !pending_calls.contains(call_id))
        {
            omitted.insert(owner);
            continue;
        }
        items.push(item.clone());
    }
    if omitted.is_empty() {
        return snapshot;
    }
    let omitted_agent_ids = Some(sorted_ids(omitted));
    ThreadSnapshotPayload { items, omitted_agent_ids, ..snapshot }
}

/// What [`agent_rows_frame_of`] reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentRowsFrameInput<'a> {
    /// The snapshot's own projection of the window (slimmed).
    pub items: &'a [ThreadItem],
    /// The fold's roster.
    pub roster: &'a [Rc<RuntimeSubagent>],
    pub seq: i64,
    pub agent_ids: &'a [String],
    /// The frame's line stays under this many UTF-8 bytes (`AGENT_ROWS_FRAME_MAX_BYTES`): past it the oldest rows go and the
    /// frame says `truncated`. `None`: no cap.
    pub max_bytes: Option<usize>,
}

/// The [`AgentRowsFrame`] of `agent_ids` over the host's window at `seq`: every on-demand row those agents own, in list order,
/// each with its placement: the nearest row before it that every opted-in client holds. A row no snapshot ever leaves out is
/// one; an on-demand row of an agent a snapshot may leave out ([`may_omit_agent_rows`], whatever its status now) is not, since
/// that client may not hold it.
pub fn agent_rows_frame_of(input: AgentRowsFrameInput<'_>) -> AgentRowsFrame {
    let requested: HashSet<&str> = input.agent_ids.iter().map(String::as_str).collect();
    let omittable: HashSet<&str> =
        input.roster.iter().filter(|row| may_omit_agent_rows(row.agent_kind, row.kind)).map(|row| row.id.as_str()).collect();
    let call_owners = agent_call_owners_of(input.items);
    let (mut items, mut after) = (Vec::new(), Vec::new());
    let mut anchor: Option<&str> = None;
    for item in input.items {
        let owner = on_demand_row_owner(item, &call_owners);
        if owner.is_some_and(|owner| requested.contains(owner)) {
            items.push(item.clone());
            after.push(anchor.map(str::to_owned));
        } else if owner.is_none_or(|owner| !omittable.contains(owner)) {
            anchor = Some(item.id());
        }
    }
    let frame = AgentRowsFrame { seq: input.seq, agent_ids: sorted_ids(requested), items, after, truncated: false };
    match input.max_bytes {
        None => frame,
        Some(max_bytes) => within_bytes(frame, max_bytes),
    }
}

/// `frame` under `max_bytes` as one JSON line: whole, or its newest rows that fit, `truncated`. The frame with no row at all
/// always fits (its agents' rows are then on no client, and its drill-in says so).
fn within_bytes(mut frame: AgentRowsFrame, max_bytes: usize) -> AgentRowsFrame {
    if json::stringify(&frame).len() <= max_bytes {
        return frame;
    }
    let (mut items, mut after) = (std::mem::take(&mut frame.items), std::mem::take(&mut frame.after));
    frame.truncated = true;
    let mut size = json::stringify(&frame).len();
    let mut start = items.len();
    // What each row adds to the line: its JSON, its placement's, two commas.
    for (item, anchor) in items.iter().zip(&after).rev() {
        size += json::stringify(item).len() + json::stringify(anchor).len() + 2;
        if size > max_bytes {
            break;
        }
        start -= 1;
    }
    frame.items = items.split_off(start);
    frame.after = after.split_off(start);
    frame
}

/// Whether `item` is a launch or an anchor row of one of `agent_ids` (a kept row, never on demand).
fn is_launch_row_of(item: &ThreadItem, agent_ids: &HashSet<&str>) -> bool {
    let Some(activity) = item.as_activity() else { return false };
    if !matches!(activity.activity_kind.as_str(), "task.started" | "task.completed") {
        return false;
    }
    trimmed(payload_str(activity, "taskId")).is_some_and(|task_id| agent_ids.contains(task_id))
        || activity.agent_id.as_deref().is_some_and(|agent_id| agent_ids.contains(agent_id))
}

/// The client's fold once an [`AgentRowsFrame`] landed: the frame's agents' on-demand rows ([`on_demand_row_owner`], over the
/// client's own window) and any row the frame carries again are replaced by the frame's `items`, each placed after its `after`
/// row. The frame is the host's state at the very position the client has applied (it rides the stream in order), so this is
/// what a full snapshot at that position would hold for these agents: rows the host's retention evicted meanwhile go, a message
/// streaming meanwhile is whole. Reads the frame's `agent_ids`, `items` and `after` only.
///
/// A placement row this client does not hold (its own retention trims at other moments than the host's, and a bounded snapshot
/// left the older turns' parent rows to "load older") falls back to the agent's latest launch or anchor row created before it
/// (kept rows, never on demand, and never trimmed), else the window's head; placements never move backwards, so the agent's own
/// rows keep the host's order, and each run after its own launch. Past its placement row a row also goes after the other agents'
/// on-demand rows this client holds that were created before it (the host names no such row as a placement: a client may lack
/// it). So what can differ from the host's window is only where its rows sit among OTHER agents' rows, and only where the log's
/// arrival order and `created_at` disagree.
///
/// Nothing else moves: turns, checkpoints, pending, the roster (no on-demand row feeds them) and `seq`. The fold's caches are
/// rebuilt from the new lists on first use, and its retention runs on the next step as on any other. `state` comes back
/// untouched when there is nothing to replace.
pub fn apply_agent_rows(state: ThreadFoldState, frame: &AgentRowsFrame) -> ThreadFoldState {
    let requested: HashSet<&str> = frame.agent_ids.iter().map(String::as_str).collect();
    if requested.is_empty() {
        return state;
    }
    let frame_ids: HashSet<&str> = frame.items.iter().map(ThreadItem::id).collect();
    let call_owners = agent_call_owners_of(&state.items);
    let replaced = |item: &&ThreadItem| {
        frame_ids.contains(item.id()) || on_demand_row_owner(item, &call_owners).is_some_and(|owner| requested.contains(owner))
    };
    let kept: Vec<&ThreadItem> = state.items.iter().filter(|item| !replaced(item)).collect();
    if kept.len() == state.items.len() && frame.items.is_empty() {
        return state;
    }
    let positions: HashMap<&str, usize> = kept.iter().enumerate().map(|(index, item)| (item.id(), index)).collect();
    // The frame's agents' launch and anchor rows (kept rows, never on demand), in list order.
    let launches: Vec<usize> = (0..kept.len()).filter(|&index| is_launch_row_of(kept[index], &requested)).collect();
    let launch_before =
        |created_at: &str| launches.iter().rev().copied().find(|&at| str16::compare(kept[at].created_at(), created_at).is_le());
    // Where each frame row goes: after `kept[slot]`, `None` for the head (which orders before every row).
    let mut slots: Vec<Option<usize>> = Vec::with_capacity(frame.items.len());
    let mut previous: Option<usize> = None;
    for (index, item) in frame.items.iter().enumerate() {
        // A placement not held here: after the agent's latest launch or ending created before it.
        let placed = frame
            .after
            .get(index)
            .and_then(Option::as_deref)
            .and_then(|anchor| positions.get(anchor).copied().or_else(|| launch_before(item.created_at())));
        let mut slot = placed.max(previous);
        // The placement row is the nearest one EVERY client holds, so other agents' on-demand rows this client holds may follow
        // it: the row goes after those created before it, as the log wrote them in arrival order.
        loop {
            let next = slot.map_or(0, |at| at + 1);
            let Some(following) = kept.get(next) else { break };
            if on_demand_row_owner(following, &call_owners).is_none()
                || str16::compare(following.created_at(), item.created_at()).is_gt()
            {
                break;
            }
            slot = Some(next);
        }
        slots.push(slot);
        previous = slot;
    }
    let mut items: Vec<ThreadItem> = Vec::with_capacity(kept.len() + frame.items.len());
    let mut rows = frame.items.iter().zip(&slots).peekable();
    while let Some((row, _)) = rows.next_if(|(_, slot)| slot.is_none()) {
        items.push(row.clone());
    }
    for (at, item) in kept.iter().enumerate() {
        items.push(ThreadItem::clone(item));
        while let Some((row, _)) = rows.next_if(|(_, slot)| **slot == Some(at)) {
            items.push(row.clone());
        }
    }
    let activities = items.iter().filter_map(ThreadItem::as_activity).cloned().collect();
    // A new state in TS: nothing the fold keeps beside the old one (its caches, what retention dropped to make it) is its own.
    ThreadFoldState { items: Rc::new(items), activities: Rc::new(activities), side: FoldSideTable::default(), ..state }
}

#[cfg(test)]
#[path = "agent_rows_test.rs"]
mod agent_rows_test;
