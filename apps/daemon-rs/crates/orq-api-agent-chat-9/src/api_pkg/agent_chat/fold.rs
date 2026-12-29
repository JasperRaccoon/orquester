//! Port of packages/api/src/agent-chat/fold.ts
//!
//! The shared thread fold. The host projects `meta.json` and the snapshot with this, and the client applies
//! the same reducer to stream frames, so there is exactly one definition of "what the thread looks like after these events".
//! From T3 Code (MIT): `apps/server/src/orchestration/projector.ts`.
//!
//! Rules both callers depend on:
//! - a `thread.message-sent` with `streaming: true` **appends** its text to the existing id; with `streaming: false`, empty
//!   text keeps the accumulated body and non-empty text replaces it;
//! - a turn is settled **by session status**, not by `turn.completed`, so a late checkpoint or diff never extends the recorded
//!   duration;
//! - the fold retains the last [`ACTIVITY_RETENTION_LIMIT`] parent-visible activities (agent-owned rows have their own window,
//!   see [`AGENT_ACTIVITY_RETENTION_LIMIT`]), plus every unresolved async question and any long-lived singleton row regardless
//!   of age, and the opening row of the most recently active work still running ([`OPEN_WORK_RETENTION_LIMIT`]), in BATCHES: a
//!   class grows past its limit by its slack before one
//!   pass cuts every class back to its limit;
//! - a revert keeps the first `turn_count` STARTED turns, by turn ORDER (`turns`); the checkpoint list decides only for
//!   a log that recorded no started turn at all, the legacy fallback;
//! - the thread's goal is the last `goal.updated` row that parses, and neither retention nor a revert touches it;
//! - a malformed line truncates the fold at that point rather than discarding the file (the reader's job: this fold only ever
//!   sees decoded events).
//!
//! **No I/O, deterministic, structurally sharing.** An event changes only the objects it touches.
//!
//! Sharing in Rust: a state is a plain value whose every collection is an `Rc`, so `state.clone()` copies a dozen pointers and
//! is TS's "keep the old state". The reducers take the state BY VALUE and give the next one back: a collection nobody else
//! holds is changed in place, one a clone still holds is copied first, so the clone never moves. `Rc::ptr_eq` on a field is
//! TS's `===` on it: an unchanged collection keeps its `Rc`.
//!
//! **What the fold derives to go fast lives beside the state, never on it**: the id → position index, the
//! retention counters and the roster engine ride in [`FoldSideTable`], which no comparison, no debug output and no
//! serialisation shows, and which is rebuilt from the arrays whenever it was not built for the very arrays the state holds.

use super::turn_state::{apply_session_status_to_turn, is_settled_turn_state};
use super::turns::started_turns;
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::{GOAL_ACTIVITY_KIND, ThreadGoal, parse_goal_updated_payload};
use orq_api_agent_chat_4::api_pkg::agent_chat::compaction::is_compaction_activity;
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::parse_thread_lineage;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    Checkpoint, CheckpointStatus, PendingRequests, RuntimeSubagent, ThreadActivityItem, ThreadHead, ThreadItem, ThreadMessageItem,
    ThreadMessageRole, ThreadSessionState, ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{
    DomainEvent, DomainEventBody, ThreadCreatedPayload, ThreadMessageSentPayload, ThreadSessionSetPayload,
    ThreadTurnDiffCompletedPayload, ThreadTurnStartRequestedPayload,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::open_work::open_work_of;
use orq_api_agent_chat_5::api_pkg::agent_chat::thread_tools::parse_caused_by;
use orq_api_agent_chat_6::api_pkg::agent_chat::pending::{DerivePendingRequestsOptions, REQUEST_ACTIVITY_KINDS, derive_pending_requests};
use orq_api_agent_chat_7::api_pkg::agent_chat::roster::{
    RosterEngine, RosterOptions, create_roster_engine, roster_engine_append, roster_engine_replace, roster_from_engine,
};
use rt::intl::locale_compare;
use rt::str16;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// The fold retains this many activities per thread.
pub const ACTIVITY_RETENTION_LIMIT: usize = 500;
/// Rows an agent owns (`agent_id` set: a subagent's own tool calls, a shell's output) are retained PER AGENT, outside the
/// parent window: they render only in that agent's drill-in, and counting them against the parent's 500 evicted the parent's own
/// rows within minutes on a subagent-heavy thread. The launch and terminal rows of an agent (`task.started` /
/// `task.completed` with `agentKind: "agent"`) are never evicted: they anchor the agent's row in the timeline, and an anchor
/// that ages out re-anchors the row on whatever progress tick survived.
pub const AGENT_ACTIVITY_RETENTION_LIMIT: usize = 200;
/// Across every agent, so a thousand short-lived shells still bound memory.
pub const AGENT_ACTIVITY_TOTAL_LIMIT: usize = 2_000;
/// Message retention.
pub const MESSAGE_RETENTION_LIMIT: usize = 2_000;
/// Checkpoint retention.
pub const CHECKPOINT_RETENTION_LIMIT: usize = 500;

/// Batch retention: a class is trimmed back to its limit only once it holds more than its limit PLUS its slack in rows
/// retention may drop, so the expensive trim runs once per slack's worth of rows instead of on every append, and the window
/// measures between the limit and limit + slack (exempt rows aside) between trims. The limits above are what a trim cuts back
/// to; the slacks are how far past them a class may grow first.
pub const ACTIVITY_RETENTION_SLACK: usize = 50;
/// The slack of [`AGENT_ACTIVITY_RETENTION_LIMIT`].
pub const AGENT_ACTIVITY_RETENTION_SLACK: usize = 50;
/// The slack of [`AGENT_ACTIVITY_TOTAL_LIMIT`].
pub const AGENT_ACTIVITY_TOTAL_SLACK: usize = 200;
/// The slack of [`MESSAGE_RETENTION_LIMIT`].
pub const MESSAGE_RETENTION_SLACK: usize = 200;

/// Running work keeps its opening row (`open_work`): a trim keeps, whatever their age, the opening rows of the most recently
/// active open units (tool calls and background tasks together, ranked by their last activity), up to this many among the rows
/// each window's cut would drop (the parent's, each agent's: an opening among the window's newest rows survives anyway and
/// takes no slot), and under the ceiling across agents up to [`OPEN_WORK_TOTAL_RETENTION_LIMIT`] among the agents' openings
/// that survived their own window.
///
/// A long command writes one `tool.output` row per ingestion flush, each a newer row of its call's own class, so without this
/// the trim dropped the call's start (its title and command) while it still ran, and a background shell's `task.started`, a
/// parent row, aged out and took the shell off the roster.
///
/// Capped, because work can read open with nothing running it; ranked by last activity, a stream's chunks included, because
/// ranked by their opening the calls a crash left open crowded a command still printing out of the cap. Both caps sit below
/// their slacks (50, 50, 200): a kept row still counts in its class, as an open question does, so a trim frees at least its
/// slack minus the cap (and, in the parent's window, minus the old open message-mode questions, counted and kept too).
pub const OPEN_WORK_RETENTION_LIMIT: usize = 16;
/// The opening rows of running work the ceiling across agents keeps ([`OPEN_WORK_RETENTION_LIMIT`]).
pub const OPEN_WORK_TOTAL_RETENTION_LIMIT: usize = 64;

/// What retention has ever dropped from a fold. Serialized with the state (it is a function of the log, not of the retained
/// rows), never cleared: a revert does not bring an evicted row back. The host reads it to tell "the window holds more than its
/// limit" apart from "the window has lost rows": only the second has anything older to page in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldEvictions {
    /// At least one activity row was dropped by retention.
    pub activities: bool,
    /// At least one message was dropped by retention.
    pub messages: bool,
}

/// Everything a thread fold accumulates. `head` is `None` until `thread.created` lands, so a truncated or empty log is
/// representable rather than an error. `Default` is [`create_empty_thread_state`]; build a state by hand with
/// `ThreadFoldState { …, ..Default::default() }`, or `..state.clone()` for TS's `{ ...state, … }`.
///
/// Equality is TS's `deepEqual`: the thread's own state only, never [`FoldSideTable`].
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadFoldState {
    pub head: Option<Rc<ThreadHead>>,
    /// Timeline order: messages and activities interleaved by arrival.
    pub items: Rc<Vec<ThreadItem>>,
    /// The activity subset of `items`, same objects, same order. Kept beside `items` because both derivations (pending,
    /// roster) and the retention window are activity-only.
    pub activities: Rc<Vec<Rc<ThreadActivityItem>>>,
    pub turns: Rc<Vec<Turn>>,
    pub checkpoints: Rc<Vec<Checkpoint>>,
    /// Derived from the activity fold, never stored separately.
    pub pending: Rc<PendingRequests>,
    pub roster: Rc<Vec<Rc<RuntimeSubagent>>>,
    /// The provider's goal as the last `goal.updated` row that parsed left it, `Some(None)` when the thread has
    /// none. The provider's state, not the conversation's: retention and a revert never touch it, and the provider's next update
    /// corrects it. `None` (TS `undefined`: a state built before goals) reads as no goal.
    pub goal: Option<Option<ThreadGoal>>,
    /// Request ids closed by a `*.resolved` row (the tombstone set).
    pub closed_request_ids: Rc<IndexSet<String>>,
    /// When each tombstoned request was resolved, so a tombstone can be applied in order: it closes the request that PRECEDES
    /// it, while a request stamped later is a different one and opens fresh (a provider may recycle an id). Without a stamp the
    /// tombstone closes unconditionally.
    pub closed_request_at: Option<Rc<IndexMap<String, String>>>,
    /// The pending approvals someone has already answered (an `approval-response-requested` is in the log) and when, while the
    /// provider's resolution is still on its way: the card is still pending, but a second answer would answer it twice. An entry
    /// leaves when its approval stops being pending, when a newer request reuses the id, or when the response fails (the card is
    /// open to answer again). `None` reads as empty.
    pub answered_approvals: Option<Rc<IndexMap<String, String>>>,
    /// The same for pending questions: a `user-input-response-requested` is in the log and the provider's `user-input.resolved`
    /// is still on its way. Cleared as `answered_approvals` is, the failure being `provider.user-input.respond.failed`.
    pub answered_questions: Option<Rc<IndexMap<String, String>>>,
    /// Highest `seq` applied.
    pub seq: i64,
    /// True once `thread.deleted` has been applied.
    pub deleted: bool,
    /// Absent until retention first drops something ([`FoldEvictions`]).
    pub evicted: Option<FoldEvictions>,
    /// The fold's own side table: `FoldSideTable::default()` in a state built by hand or read from a file.
    pub side: FoldSideTable,
}

impl Default for ThreadFoldState {
    fn default() -> Self {
        ThreadFoldState {
            head: None,
            items: Rc::default(),
            activities: Rc::default(),
            turns: Rc::default(),
            checkpoints: Rc::default(),
            pending: Rc::default(),
            roster: Rc::default(),
            goal: Some(None),
            closed_request_ids: Rc::default(),
            closed_request_at: Some(Rc::default()),
            answered_approvals: Some(Rc::default()),
            answered_questions: Some(Rc::default()),
            seq: 0,
            deleted: false,
            evicted: None,
            side: FoldSideTable::default(),
        }
    }
}

/// What TS keeps per state in module-level `WeakMap`s: the fold's caches, and the rows retention removed in the step that
/// produced the state ([`items_dropped_by_retention`]). **Opaque**: always equal to any other, prints nothing, is never
/// serialized. A cache built for other arrays than the state's (`{ ...state, items }`) is not used but rebuilt, so replacing a
/// state's collections needs no care of this field.
#[derive(Clone, Default)]
pub struct FoldSideTable {
    caches: Option<CachesOf>,
    dropped: Option<Rc<Vec<ThreadItem>>>,
}

impl PartialEq for FoldSideTable {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for FoldSideTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FoldSideTable")
    }
}

/// A fresh, empty fold state.
pub fn create_empty_thread_state() -> ThreadFoldState {
    ThreadFoldState::default()
}

/// A session is live while a provider process is attached to it. `idle` means "no session yet", so it is NOT live: orphaned
/// background work must not read as working. The roster's session-death pass reads it, and so does the clients' rule for a
/// message still being written (`message-liveness.ts`). `None` is a thread with no head.
pub const fn is_session_live(status: Option<ThreadSessionStatus>) -> bool {
    matches!(status, Some(ThreadSessionStatus::Starting | ThreadSessionStatus::Ready | ThreadSessionStatus::Running))
}

// --- Helpers ---

/// The kinds whose arrival can change the pending set (tombstones).
fn touches_pending(activity_kind: &str) -> bool {
    REQUEST_ACTIVITY_KINDS.contains(&activity_kind)
}

/// The kinds the roster fold reads.
fn touches_roster(activity_kind: &str) -> bool {
    matches!(activity_kind, "task.started" | "task.progress" | "task.updated" | "task.completed" | "tool.progress")
}

/// `payload[key]` when the payload is an object and the value a string.
fn payload_str<'a>(activity: &'a ThreadActivityItem, key: &str) -> Option<&'a str> {
    activity.payload.as_object()?.get(key)?.as_str()
}

/// A row's identity (TS keys its sets by the object). Only ever compared, and only while the list that holds the row does.
type RowId = *const ThreadActivityItem;

/// The retention window: the rows to drop so that the last [`ACTIVITY_RETENTION_LIMIT`] activities stay, plus every
/// unresolved async question regardless of age, so a chatty turn cannot scroll a still-open question out of the pending set.
///
/// Every rule at its EXACT limit: batch retention changes when this runs ([`retention_triggered`]), never what it drops.
///
/// A compaction marker ([`is_compaction_activity`]) is exempt from the parent window. It is structure, not
/// chatter: it is where the provider's memory of the conversation begins, which "rewind to here" reads to withhold the
/// messages before it and the timeline reads to draw the divider. There is one per compaction, so keeping them all costs
/// nothing. In an agent's own window a marker is an ordinary row.
///
/// Running work keeps its opening row in every window, and under the ceiling across agents ([`OPEN_WORK_RETENTION_LIMIT`],
/// [`openings_kept`]): exactly like an open question, the row is exempt here and still counts in its class for the trigger. A
/// window's cut ranks only the openings behind its newest rows; the ceiling ranks only the openings that survived their own
/// window.
fn activities_to_drop(activities: &[Rc<ThreadActivityItem>]) -> HashSet<RowId> {
    let mut drop = HashSet::new();
    if activities.len() <= ACTIVITY_RETENTION_LIMIT {
        return drop;
    }
    let open_work = open_work_ranks(activities);
    let mut pending_by_id: HashMap<&str, RowId> = HashMap::new();
    let mut parent_rows: Vec<&Rc<ThreadActivityItem>> = Vec::new();
    let mut agent_rows: IndexMap<&str, Vec<&Rc<ThreadActivityItem>>> = IndexMap::new();
    for activity in activities {
        if let Some(request_id) = payload_str(activity, "requestId") {
            if activity.activity_kind == "user-input.requested" && payload_str(activity, "responseMode") == Some("message") {
                pending_by_id.insert(request_id, Rc::as_ptr(activity));
            } else if activity.activity_kind == "user-input.resolved" {
                pending_by_id.remove(request_id);
            }
        }
        match owner_of(activity) {
            None => parent_rows.push(activity),
            Some(owner) => agent_rows.entry(owner).or_default().push(activity),
        }
    }
    let retained_by_question: HashSet<RowId> = pending_by_id.into_values().collect();

    // The parent window: the last ACTIVITY_RETENTION_LIMIT rows the parent timeline renders, plus every open async question,
    // every agent anchor, every compaction marker and the kept openings of running work.
    let parent_start = parent_rows.len().saturating_sub(ACTIVITY_RETENTION_LIMIT);
    let parent_openings = openings_kept(&open_work, &parent_rows[..parent_start], OPEN_WORK_RETENTION_LIMIT);
    for activity in &parent_rows[..parent_start] {
        let row = Rc::as_ptr(activity);
        if retained_by_question.contains(&row)
            || parent_openings.contains(&row)
            || is_agent_anchor_row(activity)
            || is_compaction_activity(activity)
        {
            continue;
        }
        drop.insert(row);
    }

    // Each agent's window, then the ceiling across all of them (oldest first).
    let mut surviving_agent_rows: Vec<&Rc<ThreadActivityItem>> = Vec::new();
    for rows in agent_rows.values() {
        let start = rows.len().saturating_sub(AGENT_ACTIVITY_RETENTION_LIMIT);
        let agent_openings = openings_kept(&open_work, &rows[..start], OPEN_WORK_RETENTION_LIMIT);
        for (index, activity) in rows.iter().copied().enumerate() {
            if index < start && !is_agent_anchor_row(activity) && !agent_openings.contains(&Rc::as_ptr(activity)) {
                drop.insert(Rc::as_ptr(activity));
            } else {
                surviving_agent_rows.push(activity);
            }
        }
    }
    if surviving_agent_rows.len() > AGENT_ACTIVITY_TOTAL_LIMIT {
        // Its slots go to the openings that survived their own window.
        let ceiling_openings = openings_kept(&open_work, &surviving_agent_rows, OPEN_WORK_TOTAL_RETENTION_LIMIT);
        // A plain comparison, not a collation: ISO-8601 stamps order lexicographically. Stable, so ties keep the order built
        // above.
        surviving_agent_rows.sort_by(|left, right| str16::compare(&left.created_at, &right.created_at));
        let excess = surviving_agent_rows.len() - AGENT_ACTIVITY_TOTAL_LIMIT;
        let mut dropped = 0;
        for activity in surviving_agent_rows {
            if dropped == excess {
                break;
            }
            if is_agent_anchor_row(activity) || ceiling_openings.contains(&Rc::as_ptr(activity)) {
                continue;
            }
            drop.insert(Rc::as_ptr(activity));
            dropped += 1;
        }
    }
    drop
}

/// What ranks an open unit ([`open_work_ranks`]): where it opened and where it was last active.
#[derive(Clone, Copy)]
struct OpenUnitRank {
    opened_at: usize,
    active_at: usize,
}

/// Every unit [`open_work_of`] finds open, calls and background tasks together, by its opening row. A pure function of
/// `activities`, so a snapshot folded forward still trims exactly as the whole log does; and the walk runs inside a trim only,
/// never per event.
fn open_work_ranks(activities: &[Rc<ThreadActivityItem>]) -> HashMap<RowId, OpenUnitRank> {
    let work = open_work_of(activities);
    let mut units = HashMap::with_capacity(work.calls.len() + work.tasks.len());
    for call in &work.calls {
        units.insert(Rc::as_ptr(&call.opening), OpenUnitRank { opened_at: call.opening_index, active_at: call.last_active_index });
    }
    for task in &work.tasks {
        units.insert(Rc::as_ptr(&task.start), OpenUnitRank { opened_at: task.start_index, active_at: task.last_active_index });
    }
    units
}

/// The openings among `rows` (the rows a cut would drop) that it keeps whatever their age: the first `limit` by last activity,
/// newest first (one row can be the newest of a call and of a task, a shell's own output, and then the one opened later goes
/// first; two units never share an opening row, so the order is strict). An opening the cut would keep anyway takes no slot.
fn openings_kept(units: &HashMap<RowId, OpenUnitRank>, rows: &[&Rc<ThreadActivityItem>], limit: usize) -> HashSet<RowId> {
    if units.is_empty() {
        return HashSet::new();
    }
    let mut candidates: Vec<(RowId, OpenUnitRank)> = rows
        .iter()
        .filter_map(|row| {
            let row = Rc::as_ptr(row);
            Some((row, *units.get(&row)?))
        })
        .collect();
    if candidates.len() > limit {
        candidates.sort_by(|(_, left), (_, right)| right.active_at.cmp(&left.active_at).then(right.opened_at.cmp(&left.opened_at)));
        candidates.truncate(limit);
    }
    candidates.into_iter().map(|(row, _)| row).collect()
}

/// The rows that anchor an agent's presence, its launch and its terminal state, as stamped by the host (`agentKind: "agent"`).
/// Background shells and watch loops are not anchors: their rows are ordinary work-log rows.
pub fn is_agent_anchor_row(activity: &ThreadActivityItem) -> bool {
    matches!(activity.activity_kind.as_str(), "task.started" | "task.completed") && payload_str(activity, "agentKind") == Some("agent")
}

/// The agent that owns a row (its own window), or `None` for a parent row.
fn owner_of(activity: &ThreadActivityItem) -> Option<&str> {
    activity.agent_id.as_deref().filter(|id| !id.is_empty())
}

// --- Batch retention ---

/// Whether messages are held to their window, or all kept ([`apply_full_history_event`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum MessageRetention {
    Window,
    All,
}

/// The trim: every retention rule at its exact limit, in one pass ([`activities_to_drop`] over the activities and the oldest
/// messages past [`MESSAGE_RETENTION_LIMIT`]), so the result is exactly what per-event retention would have cut this window to.
/// Messages and activities are capped independently even though they share one interleaved list.
///
/// Answers the rows removed, in list order, and whether an activity went; `None` when it drops nothing (the trigger counts old
/// open questions the trim keeps), and the lists then stay the same `Rc`s.
fn trim_window(
    items: &mut Rc<Vec<ThreadItem>>,
    activities: &mut Rc<Vec<Rc<ThreadActivityItem>>>,
    message_retention: MessageRetention,
) -> Option<(Vec<ThreadItem>, bool)> {
    let drop_activities = activities_to_drop(activities);
    let mut messages_to_drop = match message_retention {
        MessageRetention::All => 0,
        MessageRetention::Window => items.len().saturating_sub(activities.len()).saturating_sub(MESSAGE_RETENTION_LIMIT),
    };
    if drop_activities.is_empty() && messages_to_drop == 0 {
        return None;
    }
    let mut next_items = Vec::with_capacity(items.len());
    let mut dropped = Vec::new();
    for item in items.iter() {
        let drop = match item {
            // The oldest messages go first, in list order.
            ThreadItem::Message(_) if messages_to_drop > 0 => {
                messages_to_drop -= 1;
                true
            }
            ThreadItem::Message(_) => false,
            ThreadItem::Activity(activity) => drop_activities.contains(&Rc::as_ptr(activity)),
        };
        if drop { &mut dropped } else { &mut next_items }.push(item.clone());
    }
    *items = Rc::new(next_items);
    if !drop_activities.is_empty() {
        *activities = Rc::new(activities.iter().filter(|activity| !drop_activities.contains(&Rc::as_ptr(activity))).cloned().collect());
    }
    Some((dropped, !drop_activities.is_empty()))
}

/// The window a row counts in for the trigger, mirroring the exemptions of [`activities_to_drop`].
///
/// An open message-mode question counts in its class although the trim keeps it: whether it is still open depends on rows
/// anywhere in the list, and a class must be a property of the row alone for the counts to move by one per row. So does the
/// opening row of running work the trim keeps ([`OPEN_WORK_RETENTION_LIMIT`]), for the same reason. Worst case, more than a
/// slack's worth of open questions and kept openings together in the old part of the window: the trim runs without dropping
/// them, which costs time, never correctness.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RetentionClass<'a> {
    /// The parent window.
    Parent,
    /// The window of the agent of this id.
    Agent(&'a str),
    /// A row no rule ever drops: an agent anchor anywhere, a compaction marker of either spelling in the parent window.
    Exempt,
}

fn retention_class_of(activity: &ThreadActivityItem) -> RetentionClass<'_> {
    if is_agent_anchor_row(activity) {
        RetentionClass::Exempt
    } else if let Some(owner) = owner_of(activity) {
        RetentionClass::Agent(owner)
    } else if is_compaction_activity(activity) {
        RetentionClass::Exempt
    } else {
        RetentionClass::Parent
    }
}

/// One agent holding more droppable rows than this trips the trigger.
const AGENT_TRIGGER: i64 = (AGENT_ACTIVITY_RETENTION_LIMIT + AGENT_ACTIVITY_RETENTION_SLACK) as i64;

/// What the trigger reads: the droppable rows per class, a pure function of `activities` ([`counts_from`]) that the fold keeps
/// in step instead of recounting the window per event. Messages need no counter: they are `items.len() - activities.len()`.
#[derive(Clone, Default)]
struct RetentionCounts {
    parent: i64,
    /// Per owning agent; an agent with no droppable row has no entry.
    agents: Rc<HashMap<String, i64>>,
    /// The sum of `agents`.
    agent_total: i64,
    /// How many entries of `agents` are past [`AGENT_TRIGGER`].
    agents_past_trigger: i64,
}

fn counts_from(activities: &[Rc<ThreadActivityItem>]) -> RetentionCounts {
    let mut counts = RetentionCounts::default();
    for activity in activities {
        counts.add(retention_class_of(activity), 1);
    }
    counts
}

impl RetentionCounts {
    /// One row joined (`delta` 1) or left (`delta` -1) `class`.
    fn add(&mut self, class: RetentionClass, delta: i64) {
        let owner = match class {
            RetentionClass::Exempt => return,
            RetentionClass::Parent => {
                self.parent += delta;
                return;
            }
            RetentionClass::Agent(owner) => owner,
        };
        let agents = Rc::make_mut(&mut self.agents);
        let before = agents.get(owner).copied().unwrap_or(0);
        let after = before + delta;
        if after <= 0 {
            agents.remove(owner);
        } else if let Some(count) = agents.get_mut(owner) {
            *count = after;
        } else {
            agents.insert(owner.to_owned(), after);
        }
        self.agent_total += delta;
        self.agents_past_trigger += i64::from(after > AGENT_TRIGGER) - i64::from(before > AGENT_TRIGGER);
    }

    /// A trim removed `dropped`.
    fn remove_all(&mut self, dropped: &[ThreadItem]) {
        for activity in dropped.iter().filter_map(ThreadItem::as_activity) {
            self.add(retention_class_of(activity), -1);
        }
    }
}

/// The trigger, evaluated after every step that changed the window: more messages than their limit plus slack, or, past
/// `activities.len() > ACTIVITY_RETENTION_LIMIT` (which is what keeps a history page of up to 400 activities lossless), an
/// activity class holding more droppable rows than its limit plus slack.
///
/// A function of the state alone, never of history such as "rows since the last trim": a snapshot at any seq, folded forward
/// through the tail, must trim exactly where the whole-log fold does.
fn retention_triggered(
    items: &[ThreadItem],
    activities: &[Rc<ThreadActivityItem>],
    counts: &RetentionCounts,
    message_retention: MessageRetention,
) -> bool {
    if message_retention == MessageRetention::Window
        && items.len().saturating_sub(activities.len()) > MESSAGE_RETENTION_LIMIT + MESSAGE_RETENTION_SLACK
    {
        return true;
    }
    activities.len() > ACTIVITY_RETENTION_LIMIT
        && (counts.parent > (ACTIVITY_RETENTION_LIMIT + ACTIVITY_RETENTION_SLACK) as i64
            || counts.agents_past_trigger > 0
            || counts.agent_total > (AGENT_ACTIVITY_TOTAL_LIMIT + AGENT_ACTIVITY_TOTAL_SLACK) as i64)
}

// --- Per-state caches ---

/// Each item id → its LAST position in `items`. `base` maps the ids of the first `base_length` rows and is shared by every state
/// since it was built. The rest of the list is the overlay: positions move only when rows leave the list (a trim or a revert,
/// which rebuild the index), while an append adds a row at the end and an in-place replacement keeps its id and position. So a
/// lookup walks the rows appended since the base was built, newest first (so the last position wins), before asking the base,
/// and an append costs the index nothing until that tail passes [`INDEX_TAIL_LIMIT`] and is compacted into the base.
#[derive(Clone)]
struct PositionIndex {
    base: Rc<HashMap<String, usize>>,
    base_length: usize,
}

/// The longest tail a lookup walks before it is compacted into the base.
const INDEX_TAIL_LIMIT: usize = 256;

fn index_from(items: &[ThreadItem]) -> PositionIndex {
    let base = items.iter().enumerate().map(|(position, item)| (item.id().to_owned(), position)).collect();
    PositionIndex { base: Rc::new(base), base_length: items.len() }
}

/// `id`'s last position in `items`, the list `index` was kept for.
fn position_of(index: &PositionIndex, items: &[ThreadItem], id: &str) -> Option<usize> {
    let tail = items.get(index.base_length..).unwrap_or_default();
    match tail.iter().rposition(|item| item.id() == id) {
        Some(at) => Some(index.base_length + at),
        None => index.base.get(id).copied(),
    }
}

impl PositionIndex {
    /// A row was appended to `items`: nothing to do until the tail is due for compaction.
    fn after_append(&mut self, items: &[ThreadItem]) {
        if items.len().saturating_sub(self.base_length) <= INDEX_TAIL_LIMIT {
            return;
        }
        let base = Rc::make_mut(&mut self.base);
        for (position, item) in items.iter().enumerate().skip(self.base_length) {
            base.insert(item.id().to_owned(), position);
        }
        self.base_length = items.len();
    }
}

/// What the fold keeps per state beside it. Every part is shared until written, so a state's clone never sees a later step.
#[derive(Clone)]
struct FoldCaches {
    index: PositionIndex,
    counts: RetentionCounts,
    /// The incremental roster, standing for `activities`. `None` until a step first derives a roster, and again
    /// after a change it cannot take incrementally (a trim, a revert, a replacement the engine refuses): the next derive builds
    /// it from the list, which is the same roster by the engine's contract.
    roster: Option<Rc<RosterEngine>>,
}

/// [`FoldCaches`] and the lists they were built for. While a `Weak` lives its address is no other list's, and it pins nothing:
/// a list changed through `Rc::make_mut` moves away from it.
#[derive(Clone)]
struct CachesOf {
    items: Weak<Vec<ThreadItem>>,
    activities: Weak<Vec<Rc<ThreadActivityItem>>>,
    caches: FoldCaches,
}

fn build_caches(items: &[ThreadItem], activities: &[Rc<ThreadActivityItem>]) -> FoldCaches {
    FoldCaches { index: index_from(items), counts: counts_from(activities), roster: None }
}

/// Takes `state`'s caches out of it; `None` when it has none or they were built for other lists. The caller puts them back
/// ([`commit`]). Taken, not borrowed: the reducers then own the lists alone and change them in place.
fn take_caches(state: &mut ThreadFoldState) -> Option<FoldCaches> {
    let of = state.side.caches.take()?;
    (std::ptr::eq(of.items.as_ptr(), Rc::as_ptr(&state.items)) && std::ptr::eq(of.activities.as_ptr(), Rc::as_ptr(&state.activities)))
        .then_some(of.caches)
}

/// How a reducer changed `items`/`activities`, which is all [`commit`] needs to carry the caches forward without walking the
/// window: a row appended at the end (of both lists, for an activity), a row replaced in place (same id, same positions), or
/// anything else, and the caches are then rebuilt from the lists.
enum WindowChange {
    MessageAppended,
    /// A message merged in place: same id, same position, no class, no roster.
    MessageReplaced,
    ActivityAppended(Rc<ThreadActivityItem>),
    ActivityReplaced { previous: Rc<ThreadActivityItem>, next: Rc<ThreadActivityItem> },
    Rebuilt,
}

/// `items` and `activities` are the lists after `change`.
fn caches_after_change(
    previous: Option<FoldCaches>,
    change: WindowChange,
    items: &[ThreadItem],
    activities: &[Rc<ThreadActivityItem>],
) -> FoldCaches {
    let Some(mut caches) = previous else { return build_caches(items, activities) };
    match change {
        WindowChange::Rebuilt => return build_caches(items, activities),
        WindowChange::MessageAppended => caches.index.after_append(items),
        WindowChange::MessageReplaced => {}
        WindowChange::ActivityAppended(activity) => {
            caches.index.after_append(items);
            caches.counts.add(retention_class_of(&activity), 1);
            caches.roster = caches.roster.map(|engine| roster_engine_append(&engine, &activity));
        }
        WindowChange::ActivityReplaced { previous, next } => {
            // Both rows' classes count: a replacement may move a row to another owner, or make it an anchor.
            let (before, after) = (retention_class_of(&previous), retention_class_of(&next));
            if before != after {
                caches.counts.add(before, -1);
                caches.counts.add(after, 1);
            }
            caches.roster = caches.roster.and_then(|engine| roster_engine_replace(&engine, &previous, &next));
        }
    }
    caches
}

/// Whether two checkpoints are of the same turn: by id, or by count when neither has one.
fn same_checkpoint(left: &Checkpoint, right: &Checkpoint) -> bool {
    match (&left.turn_id, &right.turn_id) {
        (Some(left), Some(right)) => left == right,
        (None, None) => left.checkpoint_turn_count == right.checkpoint_turn_count,
        _ => false,
    }
}

/// Sorts by turn count and keeps the last [`CHECKPOINT_RETENTION_LIMIT`].
fn order_checkpoints(checkpoints: &mut Vec<Checkpoint>) {
    checkpoints.sort_by_key(|entry| entry.checkpoint_turn_count);
    checkpoints.drain(..checkpoints.len().saturating_sub(CHECKPOINT_RETENTION_LIMIT));
}

/// `false`, and nothing moves, when `next` is refused: a `missing`
/// placeholder never clobbers a captured `ready` checkpoint.
fn fold_checkpoint(checkpoints: &mut Rc<Vec<Checkpoint>>, next: Checkpoint) -> bool {
    let existing = checkpoints.iter().find(|entry| same_checkpoint(entry, &next));
    if existing.is_some_and(|existing| existing.status != CheckpointStatus::Missing) && next.status == CheckpointStatus::Missing {
        return false;
    }
    let checkpoints = Rc::make_mut(checkpoints);
    checkpoints.retain(|entry| !same_checkpoint(entry, &next));
    checkpoints.push(next);
    order_checkpoints(checkpoints);
    true
}

/// The turn-less prompts the turn rows name through `Turn::user_message_id`, split by a revert: a live prompt is persisted
/// before the provider mints its turn id, so the row it opened is its only link to that turn.
#[derive(Default)]
struct RevertPromptClaims<'a> {
    /// Named by a retained turn: kept by the first pass.
    retained: HashSet<&'a str>,
    /// Named by a started turn the revert drops: never a fallback candidate.
    dropped: HashSet<&'a str>,
}

/// The message passes, by turn ORDER. The first keeps a message whose `turn_id` is retained, and a turn-less one a retained
/// turn names as its `user_message_id`. The second pass: a revert must never leave the thread showing fewer turns than it
/// reverted to, so up to `turn_count` user messages and up to `turn_count` assistant messages are restored in `created_at` order
/// when the first pass retained fewer.
///
/// The second pass is for the turn-less messages NO turn claims: a `/compact` prompt its synthesised turn cannot name, a replayed
/// history turn whose prompt came back `""`, a turn row that predates `user_message_id`. A prompt a dropped turn claims is never
/// a candidate: the bound alone cannot keep it out when a retained turn simply has no prompt to restore.
///
/// *T3: `projector.ts:209-277` (`retainThreadMessagesAfterRevert`).*
fn retain_messages_after_revert<'a>(
    messages: &[&'a ThreadMessageItem],
    retained_turn_ids: &HashSet<&str>,
    prompts: &RevertPromptClaims,
    turn_count: i64,
) -> HashSet<&'a str> {
    let mut retained: HashSet<&str> = messages
        .iter()
        .filter(|message| match &message.turn_id {
            Some(turn_id) => retained_turn_ids.contains(turn_id.as_str()),
            None => prompts.retained.contains(message.id.as_str()),
        })
        .map(|message| message.id.as_str())
        .collect();

    // The fallback pass, bounded at `turn_count` per role so it restores the turns that survived, never the ones it undid.
    for role in [ThreadMessageRole::User, ThreadMessageRole::Assistant] {
        let have = messages.iter().filter(|message| message.role == role && retained.contains(message.id.as_str())).count();
        let missing = usize::try_from(turn_count).unwrap_or(0).saturating_sub(have);
        if missing == 0 {
            continue;
        }
        let mut fallback: Vec<&ThreadMessageItem> = messages
            .iter()
            .copied()
            .filter(|message| {
                message.role == role
                    && !retained.contains(message.id.as_str())
                    && match &message.turn_id {
                        None => !prompts.dropped.contains(message.id.as_str()),
                        Some(turn_id) => retained_turn_ids.contains(turn_id.as_str()),
                    }
            })
            .collect();
        rt::sort::sort_by(&mut fallback, |left, right| {
            locale_compare(&left.created_at, &right.created_at).then_with(|| locale_compare(&left.id, &right.id))
        });
        retained.extend(fallback.into_iter().take(missing).map(|message| message.id.as_str()));
    }
    retained
}

// --- The reducer ---

/// What a reducer leaves for [`commit`] to derive; everything else it changes on the state itself.
///
/// There is deliberately no `turns` here: every turn change goes through [`turns_after_event`] (or, for a rewind,
/// [`plan_revert`], which that calls), the code [`apply_turn_event`] runs too.
#[derive(Default)]
struct Mutation {
    /// How `items`/`activities` changed: set exactly when either of them did.
    change: Option<WindowChange>,
    /// Re-derive `pending` from the (possibly new) activity list.
    rederive_pending: bool,
    /// Re-derive `roster` from the (possibly new) activity list.
    rederive_roster: bool,
}

fn session_status(state: &ThreadFoldState) -> Option<ThreadSessionStatus> {
    state.head.as_ref().map(|head| head.session.status)
}

fn apply_event(mut state: ThreadFoldState, event: &DomainEvent, message_retention: MessageRetention) -> ThreadFoldState {
    if event.seq <= state.seq {
        return state;
    }
    // A thread's log is its own; an event for another thread is not this fold's.
    if state.head.as_ref().is_some_and(|head| head.id != event.thread_id) {
        return state;
    }
    let was_live = is_session_live(session_status(&state));
    let mut caches = take_caches(&mut state);
    let mutation = reduce(&mut state, &mut caches, event);
    commit(&mut state, caches, event, mutation, was_live, message_retention);
    state
}

fn commit(
    state: &mut ThreadFoldState,
    mut caches: Option<FoldCaches>,
    event: &DomainEvent,
    mutation: Mutation,
    was_live: bool,
    message_retention: MessageRetention,
) {
    // The tombstone set is updated BEFORE pending is derived from it, and from the list as it stood before this step's trim: a
    // `*.resolved` row must close its request in the same step it
    // arrives, and it must keep closing it after retention drops it.
    if mutation.rederive_pending {
        close_ids_from(&state.activities, &mut state.closed_request_ids, state.closed_request_at.get_or_insert_default());
    }

    // Retention can drop an open approval or a live roster row on an append that has nothing to do with either, so a drop is its
    // own re-derive trigger: gating only on the INCOMING row's kind would leave `pending`/`roster` pointing at rows the fold no
    // longer holds.
    let mut retention_dropped = false;
    let mut dropped = Vec::new();
    if let Some(change) = mutation.change {
        let mut next = caches_after_change(caches, change, &state.items, &state.activities);
        // Batch retention: nothing is trimmed until a class holds more than its limit plus its slack, and then every class is cut
        // back to its limit at once.
        if retention_triggered(&state.items, &state.activities, &next.counts, message_retention)
            && let Some((rows, activities_dropped)) = trim_window(&mut state.items, &mut state.activities, message_retention)
        {
            retention_dropped = activities_dropped;
            dropped = rows;
            state.evicted = Some(with_evictions(state.evicted, &dropped));
            // Positions moved, so the index is rebuilt; the counts lose exactly the dropped rows; and a dropped activity always
            // re-derives the roster below, which rebuilds the engine from the trimmed list.
            next.index = index_from(&state.items);
            next.counts.remove_all(&dropped);
            if retention_dropped {
                next.roster = None;
            }
        }
        caches = Some(next);
    }

    let live = is_session_live(session_status(state));
    let pending_moved = mutation.rederive_pending || retention_dropped;
    if pending_moved {
        state.pending = Rc::new(derive_pending_requests(
            &state.activities,
            DerivePendingRequestsOptions { closed: Some(&state.closed_request_ids), closed_at: state.closed_request_at.as_deref() },
        ));
    }
    // Re-derived on a task row, a session-liveness change or a dropped activity, and otherwise kept by identity. The engine
    // carries each task's fold from step to step, so a task row does not refold the whole list.
    if mutation.rederive_roster || was_live != live || retention_dropped {
        let current = caches.get_or_insert_with(|| build_caches(&state.items, &state.activities));
        let engine = current.roster.get_or_insert_with(|| create_roster_engine(&state.activities));
        state.roster = Rc::new(roster_from_engine(engine, RosterOptions { session_live: Some(live) }));
    }

    answered_after(
        &mut state.answered_approvals,
        event,
        "provider.approval.respond.failed",
        pending_moved.then(|| state.pending.approvals.iter().map(|open| (open.request_id.as_str(), open.created_at.as_str())).collect()),
    );
    answered_after(
        &mut state.answered_questions,
        event,
        "provider.user-input.respond.failed",
        pending_moved.then(|| state.pending.user_inputs.iter().map(|open| (open.request_id.as_str(), open.created_at.as_str())).collect()),
    );

    if let Some(head) = &mut state.head {
        let head = Rc::make_mut(head);
        head.seq = event.seq;
        head.updated_at.clone_from(&event.occurred_at);
    }
    state.seq = event.seq;
    state.side = FoldSideTable {
        caches: caches.map(|caches| CachesOf {
            items: Rc::downgrade(&state.items),
            activities: Rc::downgrade(&state.activities),
            caches,
        }),
        dropped: (!dropped.is_empty()).then(|| Rc::new(dropped)),
    };
}

/// An answer to a request: remembered until the request resolves ([`ThreadFoldState::answered_approvals`],
/// [`ThreadFoldState::answered_questions`]). An answer to anything not pending (`open`) changes nothing: the provider's own
/// "unknown request" closes it.
fn remember_answer(answered: &mut Option<Rc<IndexMap<String, String>>>, open: bool, request_id: &str, at: &str) {
    if !open || answered.as_ref().is_some_and(|answered| answered.contains_key(request_id)) {
        return;
    }
    Rc::make_mut(answered.get_or_insert_default()).insert(request_id.to_owned(), at.to_owned());
}

/// The answered approvals (or questions) after one step: a failed response (`failure_kind`) forgets its answer, the card stays
/// open to answer again; and, when `pending` moved (`open_since`: its requests and when each was asked), only answers to requests
/// still pending survive, and only for the request they answered (one stamped after the answer reuses the id: a new request).
/// The same `Rc` when nothing changed.
fn answered_after(
    answered: &mut Option<Rc<IndexMap<String, String>>>,
    event: &DomainEvent,
    failure_kind: &str,
    open_since: Option<HashMap<&str, &str>>,
) {
    let Some(answered) = answered.as_mut().filter(|answered| !answered.is_empty()) else { return };
    if let DomainEventBody::ThreadActivityAppended(payload) = &event.body
        && payload.activity.activity_kind == failure_kind
        && let Some(request_id) = payload_str(&payload.activity, "requestId")
        && answered.contains_key(request_id)
    {
        Rc::make_mut(answered).shift_remove(request_id);
    }
    if let Some(open_since) = open_since {
        let still_open = |request_id: &str, answered_at: &str| {
            open_since.get(request_id).is_some_and(|created_at| str16::compare(created_at, answered_at) != Ordering::Greater)
        };
        if answered.iter().any(|(request_id, answered_at)| !still_open(request_id, answered_at)) {
            Rc::make_mut(answered).retain(|request_id, answered_at| still_open(request_id, answered_at));
        }
    }
}

/// The evictions after a trim that removed `dropped`.
fn with_evictions(previous: Option<FoldEvictions>, dropped: &[ThreadItem]) -> FoldEvictions {
    let previous = previous.unwrap_or_default();
    FoldEvictions {
        activities: previous.activities || dropped.iter().any(|item| item.as_activity().is_some()),
        messages: previous.messages || dropped.iter().any(|item| item.as_message().is_some()),
    }
}

/// The tombstone set, with the stamp that makes it order-aware.
///
/// Ids accumulate and never shrink, including across a revert, so a request whose closing row has aged out of the retention
/// window stays closed. The stamp is what keeps that from swallowing a *newer* request that happens to reuse the id: the
/// tombstone closes rows at or before the resolution it records, and a row stamped later opens as its own request.
fn close_ids_from(activities: &[Rc<ThreadActivityItem>], ids: &mut Rc<IndexSet<String>>, at: &mut Rc<IndexMap<String, String>>) {
    for activity in activities {
        if !matches!(activity.activity_kind.as_str(), "approval.resolved" | "user-input.resolved") {
            continue;
        }
        let Some(request_id) = payload_str(activity, "requestId").filter(|id| !id.is_empty()) else { continue };
        if !ids.contains(request_id) {
            Rc::make_mut(ids).insert(request_id.to_owned());
        }
        // The LATEST resolution wins: a recycled id resolved twice must not have its second request suppressed by the first
        // resolution's stamp.
        if at.get(request_id).is_none_or(|known| str16::compare(&activity.created_at, known) == Ordering::Greater) {
            Rc::make_mut(at).insert(request_id.to_owned(), activity.created_at.clone());
        }
    }
}

fn reduce(state: &mut ThreadFoldState, caches: &mut Option<FoldCaches>, event: &DomainEvent) -> Mutation {
    match &event.body {
        DomainEventBody::ThreadCreated(_) | DomainEventBody::ThreadMetaUpdated(_) | DomainEventBody::ThreadRuntimeModeSet(_) => {
            project_head(&mut state.head, event);
        }

        DomainEventBody::ThreadMessageSent(payload) => return reduce_message_sent(state, caches, event, payload),

        // The row itself is the turn arm's (`requested_turn`); a turn start that names no model inherits the head's.
        DomainEventBody::ThreadTurnStartRequested(_) => {
            turns_after_event(&mut state.turns, event, TurnEventContext { head: state.head.as_deref(), message: None });
        }

        // The turn arm (`session_set_turns`) reads only the event.
        DomainEventBody::ThreadSessionSet(_) => {
            project_head(&mut state.head, event);
            turns_after_event(&mut state.turns, event, TurnEventContext::default());
        }

        DomainEventBody::ThreadActivityAppended(payload) => return reduce_activity_appended(state, caches, &payload.activity),

        DomainEventBody::ThreadTurnDiffCompleted(payload) => reduce_turn_diff_completed(state, event, payload),

        DomainEventBody::ThreadReverted(payload) => return reduce_reverted(state, event, payload.turn_count),

        DomainEventBody::ThreadDeleted(_) => state.deleted = true,

        // Commands that record intent and project nothing of their own: the provider's answer arrives as an activity, and
        // an interrupt settles its turn through `thread.session-set`. An approval's answer is remembered until that activity
        // lands (`answered_approvals`).
        DomainEventBody::ThreadApprovalResponseRequested(payload) => {
            let open = state.pending.approvals.iter().any(|approval| approval.request_id == payload.request_id);
            remember_answer(&mut state.answered_approvals, open, &payload.request_id, &event.occurred_at);
        }
        DomainEventBody::ThreadUserInputResponseRequested(payload) => {
            let open = state.pending.user_inputs.iter().any(|question| question.request_id == payload.request_id);
            remember_answer(&mut state.answered_questions, open, &payload.request_id, &event.occurred_at);
        }

        DomainEventBody::ThreadTurnInterruptRequested(_) | DomainEventBody::ThreadCheckpointRevertRequested(_) => {}

        // The thread log is outside every rollback, so a log may hold an event type a NEWER host wrote. Such an event folds
        // to a no-op and still advances the sequence, rather than truncating the thread.
        DomainEventBody::Unknown(_) => {}
    }
    Mutation::default()
}

fn created_head(event: &DomainEvent, payload: &ThreadCreatedPayload) -> ThreadHead {
    ThreadHead {
        id: event.thread_id.clone(),
        project_path: payload.project_path.clone(),
        cwd: payload.cwd.clone(),
        title: payload.title.clone(),
        adapter: payload.adapter,
        ref_id: payload.ref_id.clone(),
        account_id: payload.account_id.clone(),
        home: payload.home,
        model_selection: payload.model_selection.clone(),
        runtime_mode: payload.runtime_mode,
        session: ThreadSessionState::new(ThreadSessionStatus::Idle),
        turn_count: 0,
        seq: event.seq,
        continue_after_restart: None,
        crash_resumed_turn: None,
        pending_wake: None,
        background_work_live: false,
        auto_continues: None,
        resume_goal_after_restart: false,
        goal_held_for_handover: false,
        // Lineage is additive: one that does not read is no lineage, never an unreadable thread. Read here
        // too, not only by the decoder: an event the host just built must fold to the head its own log line will.
        lineage: payload.lineage.as_ref().and_then(|lineage| parse_thread_lineage(&serde_json::to_value(lineage).unwrap_or(Value::Null))),
        fork_strategy: None,
        // Agent Profiles: additive too; anything but a non-empty string is Global.
        profile_id: profile_id_of(payload.profile_id.as_deref()).flatten().map(str::to_owned),
        box_id: payload.box_id.clone().filter(|id| !id.is_empty()),
        created_at: event.occurred_at.clone(),
        updated_at: event.occurred_at.clone(),
        origin: rt::Origin::new(),
    }
}

/// The head after `event`. The fold and the host's store, which advances `meta.json` without holding a timeline, both project it here;
/// `seq` and `updated_at` are the caller's to stamp. `None` until `thread.created`.
pub fn project_head(head: &mut Option<Rc<ThreadHead>>, event: &DomainEvent) {
    if let DomainEventBody::ThreadCreated(payload) = &event.body {
        *head = Some(Rc::new(created_head(event, payload)));
        return;
    }
    let Some(head) = head else { return };
    match &event.body {
        DomainEventBody::ThreadMetaUpdated(payload) => {
            let head = Rc::make_mut(head);
            if let Some(title) = &payload.title {
                head.title.clone_from(title);
            }
            if let Some(model_selection) = &payload.model_selection {
                head.model_selection.clone_from(model_selection);
            }
            // The account switch. Field-wise: a rename must not clear the identity, and an identity change must not clear the title.
            if let Some(account_id) = &payload.account_id {
                head.account_id.clone_from(account_id);
            }
            if let Some(home) = payload.home {
                head.home = home;
            }
            // Agent Profiles' switch: a profile, or `""`, back to Global.
            if let Some(profile_id) = profile_id_of(payload.profile_id.as_deref()) {
                if head.profile_id.is_none() && profile_id.is_some() {
                    head.origin = head.origin.then("profileId");
                }
                head.profile_id = profile_id.map(str::to_owned);
            }
        }
        DomainEventBody::ThreadRuntimeModeSet(payload) => Rc::make_mut(head).runtime_mode = payload.runtime_mode,
        DomainEventBody::ThreadSessionSet(payload) => {
            // The resume cursor and the provider thread id OUTLIVE any one session block: a `session-set` that names neither (a turn
            // settling to `ready`, a stop) must not erase what the start recorded, or the next host to start the session would open a
            // FRESH provider session with no memory of the conversation. Only an explicit new value replaces the old one.
            let head = Rc::make_mut(head);
            let previous = std::mem::replace(&mut head.session, payload.session.clone());
            head.session.carry_forward(&previous);
        }
        DomainEventBody::ThreadTurnDiffCompleted(payload) if head.turn_count < payload.turn_count => {
            Rc::make_mut(head).turn_count = payload.turn_count;
        }
        DomainEventBody::ThreadReverted(payload) => Rc::make_mut(head).turn_count = payload.turn_count,
        _ => {}
    }
}

fn reduce_message_sent(
    state: &mut ThreadFoldState,
    caches: &mut Option<FoldCaches>,
    event: &DomainEvent,
    payload: &ThreadMessageSentPayload,
) -> Mutation {
    let index = &caches.get_or_insert_with(|| build_caches(&state.items, &state.activities)).index;
    let existing = position_of(index, &state.items, &payload.message_id)
        .filter(|&at| state.items.get(at).is_some_and(|item| item.as_message().is_some()));

    if let Some(ThreadItem::Message(message)) = existing.and_then(|at| Rc::make_mut(&mut state.items).get_mut(at)) {
        let next = Rc::make_mut(message);
        let had = optional_keys(next);
        if payload.streaming {
            next.text.push_str(&payload.text);
        } else if !payload.text.is_empty() {
            next.text.clone_from(&payload.text);
        }
        next.streaming = payload.streaming;
        next.turn_id.clone_from(&payload.turn_id);
        next.updated_at.clone_from(&event.occurred_at);
        if payload.attachments.is_some() {
            next.attachments.clone_from(&payload.attachments);
        }
        if payload.context.is_some() {
            next.context.clone_from(&payload.context);
        }
        // Carried forward, never downgraded: a later delta that omits them (an older adapter, or a flush that could not resolve
        // the phase) must not strip a badge the first event established.
        if payload.reasoning_kind.is_some() {
            next.reasoning_kind = payload.reasoning_kind;
        }
        if payload.message_kind.is_some() {
            next.message_kind = payload.message_kind;
        }
        if payload.interaction_mode.is_some() {
            next.interaction_mode = payload.interaction_mode;
        }
        if payload.sent_by.is_some() {
            next.sent_by.clone_from(&payload.sent_by);
        }
        keys_added_last(next, had);
        // The MERGED row stamps the turn: its first role and owner, not the delta's.
        turns_after_event(&mut state.turns, event, TurnEventContext { head: None, message: Some(MessageStamp::of_item(next)) });
        return Mutation { change: Some(WindowChange::MessageReplaced), ..Mutation::default() };
    }

    let message = ThreadMessageItem {
        id: payload.message_id.clone(),
        role: payload.role,
        text: payload.text.clone(),
        attachments: payload.attachments.clone(),
        context: payload.context.clone(),
        turn_id: payload.turn_id.clone(),
        agent_id: payload.agent_id.clone(),
        reasoning_kind: payload.reasoning_kind,
        message_kind: payload.message_kind,
        interaction_mode: payload.interaction_mode,
        sent_by: payload.sent_by.clone(),
        streaming: payload.streaming,
        created_at: event.occurred_at.clone(),
        updated_at: event.occurred_at.clone(),
        origin: rt::Origin::new(),
    };
    turns_after_event(&mut state.turns, event, TurnEventContext { head: None, message: Some(MessageStamp::of_item(&message)) });
    Rc::make_mut(&mut state.items).push(message.into());
    Mutation { change: Some(WindowChange::MessageAppended), ..Mutation::default() }
}

/// The optional keys a message row has, in the order its literal lists them.
fn optional_keys(message: &ThreadMessageItem) -> [(&'static str, bool); 7] {
    [
        ("attachments", message.attachments.is_some()),
        ("context", message.context.is_some()),
        ("agentId", message.agent_id.is_some()),
        ("reasoningKind", message.reasoning_kind.is_some()),
        ("messageKind", message.message_kind.is_some()),
        ("interactionMode", message.interaction_mode.is_some()),
        ("sentBy", message.sent_by.is_some()),
    ]
}

/// A key a later delta brings comes after those the row had: said only where the literal's order differs.
fn keys_added_last(message: &mut ThreadMessageItem, had: [(&'static str, bool); 7]) {
    let has = optional_keys(message);
    let added = |at: usize| has[at].1 && !had[at].1;
    let Some(last_had) = had.iter().rposition(|(_, had)| *had) else { return };
    if (0..last_had).any(added) {
        for at in (0..had.len()).filter(|at| added(*at)) {
            message.origin = message.origin.then(had[at].0);
        }
    }
}

/// The turn's `assistant_message_id` is what "rewind to here" and the diff card anchor on. First assistant message of
/// the turn wins; a checkpoint may overwrite it with the provider's own answer.
fn stamp_assistant_message(turns: &mut Rc<Vec<Turn>>, message: MessageStamp) {
    if message.role != ThreadMessageRole::Assistant || message.agent_id.is_some() {
        return;
    }
    let index = turns.iter().position(|turn| {
        turn.assistant_message_id.is_none()
            && match message.turn_id {
                None => !is_settled_turn_state(turn.state),
                Some(turn_id) => turn.turn_id.as_deref() == Some(turn_id),
            }
    });
    if let Some(turn) = index.and_then(|index| Rc::make_mut(turns).get_mut(index)) {
        turn.assistant_message_id = Some(message.id.to_owned());
    }
}

/// The keys of a replayed turn's row: its usage comes with the request.
static REPLAYED_TURN: LazyLock<rt::Origin> = LazyLock::new(|| {
    rt::Origin::ordered(&["turnId", "state", "turnCount", "requestedAt", "startedAt", "completedAt", "assistantMessageId", "userMessageId", "tokenUsage"])
});

/// The turn arm of `thread.session-set`: stamp the settled turn's numbers, then adopt or settle.
fn session_set_turns(turns: &mut Rc<Vec<Turn>>, payload: &ThreadSessionSetPayload, at: &str) {
    let session = &payload.session;
    // The provider's final numbers for the turn this event settles. They are stamped BEFORE settlement so
    // `apply_session_status_to_turn`'s already-settled short-circuit cannot drop them, and only onto the named turn while it is
    // still unsettled: a replayed terminal event never rewrites a closed turn's cost.
    if let Some(result) = &payload.turn
        && let Some(index) = turns.iter().position(|turn| turn.turn_id.as_ref() == Some(&result.turn_id))
        && !is_settled_turn_state(turns[index].state)
        && (result.token_usage.is_some() || result.total_cost_usd.is_some())
    {
        let turn = &mut Rc::make_mut(turns)[index];
        if result.token_usage.is_some() {
            turn.token_usage.clone_from(&result.token_usage);
        }
        if result.total_cost_usd.is_some() {
            turn.total_cost_usd = result.total_cost_usd;
        }
    }

    if session.status == ThreadSessionStatus::Running
        && let Some(active_turn_id) = &session.active_turn_id
    {
        return adopt_active_turn(turns, active_turn_id, at);
    }
    // Leaving `running` is the turn-end signal: settle every unsettled turn so a duration reflects the whole turn. Only the
    // trailing run of unsettled turns can exist, but walking them all is what keeps a lost `turn.started` from stranding a
    // pending row forever.
    for index in 0..turns.len() {
        let settled = match apply_session_status_to_turn(&turns[index], session.status, at) {
            Cow::Borrowed(_) => continue,
            Cow::Owned(settled) => settled,
        };
        Rc::make_mut(turns)[index] = settled;
    }
}

/// Bind the provider's own turn id to the row the `/turn` command opened. The turn id is the provider's, never host-minted,
/// so a pending row adopts the first id the session reports while it is still unsettled.
fn adopt_active_turn(turns: &mut Rc<Vec<Turn>>, active_turn_id: &str, at: &str) {
    if let Some(index) = turns.iter().position(|turn| turn.turn_id.as_deref() == Some(active_turn_id)) {
        if turns[index].state == TurnState::Running && turns[index].started_at.is_some() {
            return;
        }
        let turn = &mut Rc::make_mut(turns)[index];
        if !is_settled_turn_state(turn.state) {
            turn.state = TurnState::Running;
        }
        turn.started_at.get_or_insert_with(|| at.to_owned());
        return;
    }

    if let Some(index) = turns.iter().position(|turn| turn.turn_id.is_none() && turn.state == TurnState::Pending) {
        let turn = &mut Rc::make_mut(turns)[index];
        turn.turn_id = Some(active_turn_id.to_owned());
        turn.state = TurnState::Running;
        turn.started_at.get_or_insert_with(|| at.to_owned());
        return;
    }

    // A turn the host never saw a command for (a continuation after restart, or a provider-initiated turn): record it rather than
    // lose it.
    Rc::make_mut(turns)
        .push(Turn { started_at: Some(at.to_owned()), ..Turn::new(Some(active_turn_id.to_owned()), TurnState::Running, at) });
}

fn reduce_activity_appended(
    state: &mut ThreadFoldState,
    caches: &mut Option<FoldCaches>,
    activity: &Rc<ThreadActivityItem>,
) -> Mutation {
    let index = &caches.get_or_insert_with(|| build_caches(&state.items, &state.activities)).index;
    let existing = position_of(index, &state.items, &activity.id)
        .and_then(|at| Some((at, state.items.get(at)?.as_activity()?.clone())));
    if let Some(goal) = goal_after_activity(activity) {
        state.goal = Some(goal);
    }

    let change = if let Some((at, previous)) = existing {
        if let Some(slot) = Rc::make_mut(&mut state.items).get_mut(at) {
            *slot = activity.clone().into();
        }
        let activity_at = activity_position_of(&state.activities, &previous, at);
        let activities = Rc::make_mut(&mut state.activities);
        if let Some(slot) = activity_at.and_then(|at| activities.get_mut(at)) {
            *slot = activity.clone();
            WindowChange::ActivityReplaced { previous, next: activity.clone() }
        } else {
            // The two lists disagree (only a hand-built state can): the row is appended to the activities, and nothing
            // incremental can describe that, so the caches are rebuilt.
            activities.push(activity.clone());
            WindowChange::Rebuilt
        }
    } else {
        Rc::make_mut(&mut state.items).push(activity.clone().into());
        Rc::make_mut(&mut state.activities).push(activity.clone());
        WindowChange::ActivityAppended(activity.clone())
    };
    Mutation {
        change: Some(change),
        rederive_pending: touches_pending(&activity.activity_kind),
        rederive_roster: touches_roster(&activity.activity_kind),
    }
}

/// A `goal.updated` row whose payload parses sets the thread's goal (`Some(None)`: none, included), stamped with the
/// row's own `updated_at`. Any other row, and one that does not parse, leaves it alone (`None`); either way the row itself is
/// appended as usual.
fn goal_after_activity(activity: &ThreadActivityItem) -> Option<Option<ThreadGoal>> {
    if activity.activity_kind != GOAL_ACTIVITY_KIND {
        return None;
    }
    let payload = parse_goal_updated_payload(&activity.payload)?;
    Some(payload.goal.map(|goal| ThreadGoal { goal, updated_at: activity.updated_at.clone() }))
}

/// Where `row`, at `item_position` in `items`, sits in `activities`. The activities are the activity subset of the items in the
/// same order, so the row is at or before its item position: walking back from there visits at most the messages before it or the
/// activities after it, whichever is fewer. A miss falls back to the whole list, so a hand-built state finds the row wherever it
/// is.
fn activity_position_of(activities: &[Rc<ThreadActivityItem>], row: &Rc<ThreadActivityItem>, item_position: usize) -> Option<usize> {
    let is_row = |activity: &Rc<ThreadActivityItem>| Rc::ptr_eq(activity, row);
    let end = activities.len().min(item_position.saturating_add(1));
    activities[..end].iter().rposition(is_row).or_else(|| activities.iter().position(is_row))
}

fn reduce_turn_diff_completed(state: &mut ThreadFoldState, event: &DomainEvent, payload: &ThreadTurnDiffCompletedPayload) {
    let checkpoint = Checkpoint {
        turn_id: payload.turn_id.clone(),
        checkpoint_turn_count: payload.turn_count,
        checkpoint_ref: payload.r#ref.clone(),
        status: payload.status,
        files: payload.files.clone(),
        assistant_message_id: payload.assistant_message_id.clone(),
        completed_at: payload.completed_at.clone(),
        origin: rt::Origin::new(),
    };
    if !fold_checkpoint(&mut state.checkpoints, checkpoint) {
        // Refused: nothing moves, the turns included.
        return;
    }
    turns_after_event(&mut state.turns, event, TurnEventContext::default());
    project_head(&mut state.head, event);
}

/// The turn arm of `thread.turn-diff-completed`. The turn keeps its own settlement (session status decides that); the
/// checkpoint only stamps the turn count and the anchor message.
fn checkpoint_turns(turns: &mut Rc<Vec<Turn>>, payload: &ThreadTurnDiffCompletedPayload) {
    if payload.turn_id.is_none() {
        return;
    }
    let Some(index) = turns.iter().position(|turn| turn.turn_id == payload.turn_id) else { return };
    let turn = &turns[index];
    let assistant_message_id = payload.assistant_message_id.as_ref().or(turn.assistant_message_id.as_ref());
    if turn.turn_count == Some(payload.turn_count) && assistant_message_id == turn.assistant_message_id.as_ref() {
        return;
    }
    let assistant_message_id = assistant_message_id.cloned();
    let turn = &mut Rc::make_mut(turns)[index];
    turn.turn_count = Some(payload.turn_count);
    turn.assistant_message_id = assistant_message_id;
}

/// Truncation, by turn ORDER. `target` is the number of STARTED turns kept ([`started_turns`]): their ids are the retained
/// set, and every message, activity, turn row and checkpoint follows its `turn_id`, never a timestamp. A turn-less prompt follows
/// the turn that names it as its `user_message_id`. Activities with no `turn_id` survive, as does a turn-less checkpoint within
/// the target count, and the fallback pass restores up to `target` user and assistant messages no turn claims, so a revert never
/// leaves the thread showing fewer turns than it reverted to.
///
/// The checkpoint list is not the numbering, which is where this departs from T3: it is sparse exactly where a rewind matters (a
/// non-git project captures nothing, a failed capture skips a turn, a resumed history has no checkpoint for any turn it replayed),
/// and an older host numbered it densely, so "the checkpoints at or below the target" retained the wrong turns. That rule survives
/// only as the legacy fallback, for a log with no started turn at all (written before turns were recorded).
///
/// *T3: `projector.ts:985-1030`.*
fn reduce_reverted(state: &mut ThreadFoldState, event: &DomainEvent, target: i64) -> Mutation {
    // Which turns survive, and with them which checkpoints.
    let RevertPlan { retained_turn_ids, checkpoints, turns } = plan_revert(&state.turns, &state.checkpoints, target);

    // Only a STARTED turn's claim is judged: a row that never got an id (a send that failed before the provider answered) is
    // neither retained nor dropped by turn order, so its prompt stays an ordinary fallback candidate.
    let mut prompts = RevertPromptClaims::default();
    for turn in state.turns.iter() {
        if let (Some(turn_id), Some(user_message_id)) = (&turn.turn_id, &turn.user_message_id) {
            let claimed = if retained_turn_ids.contains(turn_id.as_str()) { &mut prompts.retained } else { &mut prompts.dropped };
            claimed.insert(user_message_id);
        }
    }

    let messages: Vec<&ThreadMessageItem> = state.items.iter().filter_map(ThreadItem::as_message).map(Rc::as_ref).collect();
    let retained_message_ids = retain_messages_after_revert(&messages, &retained_turn_ids, &prompts, target);

    let items: Vec<ThreadItem> = state
        .items
        .iter()
        .filter(|item| match item {
            ThreadItem::Message(message) => retained_message_ids.contains(message.id.as_str()),
            ThreadItem::Activity(activity) => activity.turn_id.as_deref().is_none_or(|turn_id| retained_turn_ids.contains(turn_id)),
        })
        .cloned()
        .collect();

    state.activities = Rc::new(items.iter().filter_map(ThreadItem::as_activity).cloned().collect());
    state.items = Rc::new(items);
    state.turns = Rc::new(turns);
    state.checkpoints = Rc::new(checkpoints);
    project_head(&mut state.head, event);
    // Rows left from anywhere in the list: every position may have moved.
    Mutation { change: Some(WindowChange::Rebuilt), rederive_pending: true, rederive_roster: true }
}

/// What a rewind to `target` started turns keeps.
struct RevertPlan<'a> {
    retained_turn_ids: HashSet<&'a str>,
    checkpoints: Vec<Checkpoint>,
    /// The retained rows, in start order and whole, `user_message_id` included.
    turns: Vec<Turn>,
}

/// The turn-order half of [`reduce_reverted`], shared with the turn arm so the fold and [`apply_turn_event`] keep the same turns.
/// Pure: `turns` and `checkpoints` are the state before the rewind.
fn plan_revert<'a>(turns: &'a [Turn], checkpoints: &'a [Checkpoint], target: i64) -> RevertPlan<'a> {
    let started = started_turns(turns);
    let retained_turn_ids: HashSet<&str> = if started.is_empty() && !checkpoints.is_empty() {
        // Legacy: no turn row to order, so the checkpoints at or below the target name the retained turns, as they did for every
        // log before turn order.
        checkpoints.iter().filter(|checkpoint| checkpoint.checkpoint_turn_count <= target).filter_map(|c| c.turn_id.as_deref()).collect()
    } else {
        // Clamped: a negative target keeps nothing.
        started.iter().take(usize::try_from(target).unwrap_or(0)).map(|turn| turn.turn_id).collect()
    };

    // A checkpoint goes with its turn, never with its count, which an older host assigned densely. Only a turn-less one is judged
    // by its count.
    let mut kept_checkpoints: Vec<Checkpoint> = checkpoints
        .iter()
        .filter(|entry| match &entry.turn_id {
            Some(turn_id) => retained_turn_ids.contains(turn_id.as_str()),
            None => entry.checkpoint_turn_count <= target,
        })
        .cloned()
        .collect();
    order_checkpoints(&mut kept_checkpoints);

    let mut kept_turns: Vec<Turn> =
        turns.iter().filter(|turn| turn.turn_id.as_deref().is_some_and(|id| retained_turn_ids.contains(id))).cloned().collect();
    // The latest turn is recomputed from the last surviving checkpoint: if that checkpoint has no turn row left, synthesise
    // one so every ambient surface still reads a settled turn rather than nothing. Only the legacy fallback gets here (a retained
    // turn always keeps its own row), and a row that exists is never moved: with a sparse checkpoint list the last checkpoint is
    // rarely the last turn, and moving its row to the end would reorder the started turns under every later rewind.
    if let Some(latest) = kept_checkpoints.last()
        && latest.turn_id.is_some()
        && !kept_turns.iter().any(|turn| turn.turn_id == latest.turn_id)
    {
        let state = if latest.status == CheckpointStatus::Error { TurnState::Failed } else { TurnState::Completed };
        kept_turns.push(Turn {
            turn_count: Some(latest.checkpoint_turn_count),
            started_at: Some(latest.completed_at.clone()),
            completed_at: Some(latest.completed_at.clone()),
            assistant_message_id: latest.assistant_message_id.clone(),
            ..Turn::new(latest.turn_id.clone(), state, latest.completed_at.clone())
        });
    }

    RevertPlan { retained_turn_ids, checkpoints: kept_checkpoints, turns: kept_turns }
}

// --- The turn arms ---

/// What [`stamp_assistant_message`] reads of a message row.
#[derive(Clone, Copy)]
struct MessageStamp<'a> {
    id: &'a str,
    role: ThreadMessageRole,
    turn_id: Option<&'a str>,
    agent_id: Option<&'a str>,
}

impl<'a> MessageStamp<'a> {
    fn of_item(message: &'a ThreadMessageItem) -> Self {
        MessageStamp {
            id: &message.id,
            role: message.role,
            turn_id: message.turn_id.as_deref(),
            agent_id: message.agent_id.as_deref(),
        }
    }

    /// The row a `thread.message-sent` opens when no row has its id yet.
    fn of_payload(payload: &'a ThreadMessageSentPayload) -> Self {
        MessageStamp {
            id: &payload.message_id,
            role: payload.role,
            turn_id: payload.turn_id.as_deref(),
            agent_id: payload.agent_id.as_deref(),
        }
    }
}

/// What a turn arm reads from OUTSIDE `turns`: the rest of the fold as it stands when the event lands. Each reducer fills in what
/// its arm needs; [`apply_turn_event`] has none of it, and its doc says what that changes. (A refused checkpoint, never
/// reaches its arm, and a rewind takes the turns [`plan_revert`] kept with the checkpoints at hand.)
#[derive(Clone, Copy, Default)]
struct TurnEventContext<'a> {
    /// The head: a turn start that names no model inherits the head's.
    head: Option<&'a ThreadHead>,
    /// The row a `thread.message-sent` produced. A delta merges onto an existing row, and that row's role and owner, the first
    /// event's, decide the stamp.
    message: Option<MessageStamp<'a>>,
}

/// Every change the fold makes to `turns`; [`apply_turn_event`] is this with no context. Leaves the `Rc` itself when the event
/// touches no turn.
fn turns_after_event(turns: &mut Rc<Vec<Turn>>, event: &DomainEvent, context: TurnEventContext) {
    match &event.body {
        DomainEventBody::ThreadTurnStartRequested(payload) => {
            Rc::make_mut(turns).push(requested_turn(payload, &event.occurred_at, context.head));
        }
        DomainEventBody::ThreadMessageSent(payload) => {
            stamp_assistant_message(turns, context.message.unwrap_or_else(|| MessageStamp::of_payload(payload)));
        }
        DomainEventBody::ThreadSessionSet(payload) => session_set_turns(turns, payload, &event.occurred_at),
        DomainEventBody::ThreadTurnDiffCompleted(payload) => checkpoint_turns(turns, payload),
        DomainEventBody::ThreadReverted(payload) => *turns = Rc::new(plan_revert(turns, &[], payload.turn_count).turns),
        DomainEventBody::ThreadCreated(_)
        | DomainEventBody::ThreadMetaUpdated(_)
        | DomainEventBody::ThreadRuntimeModeSet(_)
        | DomainEventBody::ThreadActivityAppended(_)
        | DomainEventBody::ThreadTurnInterruptRequested(_)
        | DomainEventBody::ThreadApprovalResponseRequested(_)
        | DomainEventBody::ThreadUserInputResponseRequested(_)
        | DomainEventBody::ThreadCheckpointRevertRequested(_)
        | DomainEventBody::ThreadDeleted(_)
        // A type a newer host wrote is inert.
        | DomainEventBody::Unknown(_) => {}
    }
}

/// The turn arm of `thread.turn-start-requested`: the row the request opens. A turn replayed from the provider's transcript arrives
/// already over, and must never be settled from session status the way a live turn is: that would settle whatever turn is actually
/// running.
fn requested_turn(payload: &ThreadTurnStartRequestedPayload, at: &str, head: Option<&ThreadHead>) -> Turn {
    let settled = payload.settled.as_ref();
    let unsettled = if payload.turn_id.is_none() { TurnState::Pending } else { TurnState::Running };
    Turn {
        started_at: payload.turn_id.is_some().then(|| at.to_owned()),
        completed_at: settled.map(|settled| settled.completed_at.clone()),
        assistant_message_id: settled.and_then(|settled| settled.assistant_message_id.clone()),
        // The prompt that opened the turn. A replayed turn whose prompt the projection could not name carries `""`, which is no id
        // at all.
        user_message_id: Some(&payload.message_id).filter(|id| !id.is_empty()).cloned(),
        token_usage: settled.and_then(|settled| settled.token_usage.clone()),
        interaction_mode: Some(payload.interaction_mode),
        model: payload.model_selection.as_ref().or(head.map(|head| &head.model_selection)).map(|selection| selection.model.clone()),
        // Read like every persisted field: a value that does not parse is no exchange.
        caused_by: payload.caused_by.as_ref().and_then(|caused_by| parse_caused_by(&serde_json::to_value(caused_by).unwrap_or(Value::Null))),
        origin: if settled.is_some_and(|settled| settled.token_usage.is_some()) { REPLAYED_TURN.clone() } else { rt::Origin::new() },
        ..Turn::new(payload.turn_id.clone(), settled.map_or(unsettled, |settled| settled.state), at)
    }
}

// --- Entry points ---

/// Apply one persisted event. `state` comes back untouched when the event is not for it: `event.seq <= state.seq` (which makes
/// the overlapping snapshot/replay/live windows of safe) or another thread's event. Keep the old state with
/// `state.clone()`.
///
/// An event whose `type` this build does not know folds to a no-op and still advances `seq`: the log outlives a rollback,
/// so a newer host's event type must be inert here, never fatal and never a reason to stop folding.
pub fn apply_domain_event(state: ThreadFoldState, event: &DomainEvent) -> ThreadFoldState {
    apply_event(state, event, MessageRetention::Window)
}

/// Replay complete message history for a durable item read outside the resident window. Activity retention stays bounded;
/// message merging, turn claims and rewinds keep their usual rules.
pub fn apply_full_history_event(state: ThreadFoldState, event: &DomainEvent) -> ThreadFoldState {
    apply_event(state, event, MessageRetention::All)
}

/// The rows retention dropped in the [`apply_domain_event`] call that returned `state`, in list order: empty when it dropped
/// none, and for any state that was not produced by a trimming step.
pub fn items_dropped_by_retention(state: &ThreadFoldState) -> &[ThreadItem] {
    state.side.dropped.as_deref().map_or(&[], Vec::as_slice)
}

/// A logged `profileId` as the fold reads it (Agent Profiles): a non-empty string names a profile, `""` is Global (`Some(None)`
/// here; on `thread.meta-updated`, an explicit switch back to it), anything else (`None`: absent, or a value no build writes,
/// which the payload already reads as absent) says nothing.
fn profile_id_of(value: Option<&str>) -> Option<Option<&str>> {
    value.map(|id| (!id.is_empty()).then_some(id))
}

/// Fold a whole log. Equivalent to reducing [`apply_domain_event`] from empty.
pub fn fold_thread<E: Borrow<DomainEvent>>(events: impl IntoIterator<Item = E>) -> ThreadFoldState {
    events.into_iter().fold(create_empty_thread_state(), |state, event| apply_domain_event(state, event.borrow()))
}

/// The turn-only reducer: the change [`apply_domain_event`] makes to `turns` for `event`, from `turns` and `event` alone, by the
/// fold's own turn arms. The thread index numbers turns with it: ids, order, state, timestamps and prompts (what the index
/// reads) agree with the fold's on every log but the legacy one below.
///
/// Four arms also read the rest of the fold, which only the fold has. Without it they do this, and this is exactly where the
/// fold's `turns` differ:
/// - a turn start that names no model records none (the fold: the head's);
/// - a message stamps a turn's anchor by the event's own role and owner (the fold: by those of the row a delta merges onto, set
///   by its first event);
/// - a checkpoint always stamps its turn (the fold moves nothing for a capture it refuses, a `missing` placeholder over a `ready`
///   one);
/// - a rewind on a log with no started turn keeps none (the fold's legacy fallback reads the checkpoints and synthesises the
///   latest turn).
///
/// No sequence or thread guard, unlike [`apply_domain_event`]: feed it one thread's log, in order, once. Never writes to
/// `turns`, and returns the same `Rc` when the event touches no turn (`Rc::ptr_eq` is TS's `next === turns`).
pub fn apply_turn_event(turns: &Rc<Vec<Turn>>, event: &DomainEvent) -> Rc<Vec<Turn>> {
    let mut next = turns.clone();
    turns_after_event(&mut next, event, TurnEventContext::default());
    next
}

/// Project a fold state onto the read shape. `seq` is the floor, not the ceiling: every projection here is folded to
/// the same sequence, so it is the state's own.
///
/// `Err` for a state with no `thread.created`: the read shape requires a head, and a headless directory is a thread the host
/// must mark `error` rather than serve.
pub fn to_thread_snapshot(state: &ThreadFoldState) -> rt::Result<ThreadSnapshotPayload> {
    let Some(head) = &state.head else {
        return Err(rt::Error::new("agent-chat: cannot snapshot a thread with no thread.created event"));
    };
    let answered = |answers: &Option<Rc<IndexMap<String, String>>>| {
        let answers = answers.as_ref().filter(|answers| !answers.is_empty())?;
        Some(answers.iter().map(|(id, at)| (id.clone(), at.clone())).collect())
    };
    Ok(ThreadSnapshotPayload {
        head: ThreadHead::clone(head),
        items: state.items.to_vec(),
        turns: state.turns.to_vec(),
        checkpoints: state.checkpoints.to_vec(),
        pending: PendingRequests::clone(&state.pending),
        roster: state.roster.to_vec(),
        seq: state.seq,
        history: None,
        goal: Some(state.goal.clone().flatten()),
        answered_approvals: answered(&state.answered_approvals),
        answered_questions: answered(&state.answered_questions),
        omitted_agent_ids: None,
        origin: rt::Origin::new(),
    })
}

#[cfg(test)]
#[path = "fold_goal_test.rs"]
mod fold_goal_test;
#[cfg(test)]
#[path = "fold_test.rs"]
mod fold_test;
