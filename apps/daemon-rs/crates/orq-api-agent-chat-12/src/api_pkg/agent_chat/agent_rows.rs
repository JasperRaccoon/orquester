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
    ACTIVE_SUBAGENT_STATUSES, RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus, ThreadItem,
    ThreadSnapshotPayload,
};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::ThreadFoldState;
use orq_api_agent_chat_11::api_pkg::agent_chat::wire::AgentRowsFrame;
use std::collections::HashMap;
use std::rc::Rc;

/// The activity kinds of an agent's own rows that its drill-in alone renders.
pub const ON_DEMAND_AGENT_ACTIVITY_KINDS: &[&str] = &["tool.started", "tool.updated", "tool.completed", "tool.output", "tool.denied"];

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
pub fn agent_call_owners_of(_items: &[ThreadItem]) -> HashMap<&str, &str> {
    todo!()
}

/// The agent `item` is an on-demand row of, or `None` when it is no on-demand row: a message the agent wrote, one of its own
/// call rows, or an unstamped chunk of one of its calls (`call_owners`: [`agent_call_owners_of`] over the same list). Ownership
/// is the drill-in's own: the top-level `agent_id`, verbatim.
pub fn on_demand_row_owner<'a>(_item: &'a ThreadItem, _call_owners: &HashMap<&'a str, &'a str>) -> Option<&'a str> {
    todo!()
}

/// The snapshot an opted-in read sends: `snapshot` without the on-demand rows of every settled agent its own roster lists
/// ([`is_on_demand_agent`]), and those agents in `omitted_agent_ids` (sorted; only the ones that had a row left out). `snapshot`
/// itself, untouched, when nothing is left out. Applied to the snapshot as it goes on the wire, after slimming, as one step of
/// the projection, so a full read stays byte-identical.
pub fn omit_on_demand_agent_rows(_snapshot: ThreadSnapshotPayload) -> ThreadSnapshotPayload {
    todo!()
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
pub fn agent_rows_frame_of(_input: AgentRowsFrameInput<'_>) -> AgentRowsFrame {
    todo!()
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
pub fn apply_agent_rows(_state: ThreadFoldState, _frame: &AgentRowsFrame) -> ThreadFoldState {
    todo!()
}
