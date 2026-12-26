//! Port of packages/api/src/agent-chat/fold.ts
//!
//! The shared thread fold (spec §5.1). The host projects `meta.json` and the §6.3 snapshot with this, and the client applies
//! the same reducer to stream frames, so there is exactly one definition of "what the thread looks like after these events".
//! From T3 Code (MIT): `apps/server/src/orchestration/projector.ts`.
//!
//! Rules (§5.1) both callers depend on:
//! - a `thread.message-sent` with `streaming: true` **appends** its text to the existing id; with `streaming: false`, empty
//!   text keeps the accumulated body and non-empty text replaces it;
//! - a turn is settled **by session status**, not by `turn.completed`, so a late checkpoint or diff never extends the recorded
//!   duration;
//! - the fold retains the last [`ACTIVITY_RETENTION_LIMIT`] parent-visible activities (agent-owned rows have their own window,
//!   see [`AGENT_ACTIVITY_RETENTION_LIMIT`]), plus every unresolved async question and any long-lived singleton row regardless
//!   of age, and the opening row of the most recently active work still running ([`OPEN_WORK_RETENTION_LIMIT`]), in BATCHES: a
//!   class grows past its limit by its slack before one pass cuts every class back to its limit (design
//!   `2026-09-23-fold-performance-design.md`, B);
//! - a revert (§5.5) keeps the first `turn_count` STARTED turns, by turn ORDER (`turns`); the checkpoint list decides only for
//!   a log that recorded no started turn at all, the legacy fallback;
//! - the thread's goal is the last `goal.updated` row that parses (goals §4.4), and neither retention nor a revert touches it;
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
//! **What the fold derives to go fast lives beside the state, never on it** (design A1/A2): the id → position index, the
//! retention counters and the roster engine ride in [`FoldSideTable`], which no comparison, no debug output and no
//! serialisation shows, and which is rebuilt from the arrays whenever it was not built for the very arrays the state holds.

use orq_api_agent_chat_1::api_pkg::agent_chat::goal::ThreadGoal;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    Checkpoint, PendingRequests, RuntimeSubagent, ThreadActivityItem, ThreadHead, ThreadItem, ThreadSessionStatus, ThreadSnapshotPayload, Turn,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::DomainEvent;
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::fmt;
use std::rc::Rc;

/// §5.1: the fold retains this many activities per thread.
pub const ACTIVITY_RETENTION_LIMIT: usize = 500;
/// Rows an agent owns (`agent_id` set: a subagent's own tool calls, a shell's output) are retained PER AGENT, outside the
/// parent window: they render only in that agent's drill-in, and counting them against the parent's 500 evicted the parent's own
/// rows within minutes on a subagent-heavy thread. The launch and terminal rows of an agent (`task.started` /
/// `task.completed` with `agentKind: "agent"`) are never evicted: they anchor the agent's row in the timeline, and an anchor
/// that ages out re-anchors the row on whatever progress tick survived.
pub const AGENT_ACTIVITY_RETENTION_LIMIT: usize = 200;
/// Across every agent, so a thousand short-lived shells still bound memory.
pub const AGENT_ACTIVITY_TOTAL_LIMIT: usize = 2_000;
/// §5.1: message retention.
pub const MESSAGE_RETENTION_LIMIT: usize = 2_000;
/// §5.1: checkpoint retention.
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
    /// The activity subset of `items`, same objects, same order. Kept beside `items` because both derivations (§5.1 pending,
    /// §7.6 roster) and the retention window are activity-only.
    pub activities: Rc<Vec<Rc<ThreadActivityItem>>>,
    pub turns: Rc<Vec<Turn>>,
    pub checkpoints: Rc<Vec<Checkpoint>>,
    /// Derived from the activity fold, never stored separately (§5.1).
    pub pending: Rc<PendingRequests>,
    pub roster: Rc<Vec<Rc<RuntimeSubagent>>>,
    /// The provider's goal as the last `goal.updated` row that parsed left it (goals §4.4), `Some(None)` when the thread has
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
/// background work must not read as working (§7.6). The roster's session-death pass reads it, and so does a message's liveness
/// (`message_liveness`): no process, no stream. `None` is a thread with no head.
pub const fn is_session_live(status: Option<ThreadSessionStatus>) -> bool {
    matches!(status, Some(ThreadSessionStatus::Starting | ThreadSessionStatus::Ready | ThreadSessionStatus::Running))
}

/// Apply one persisted event. `state` comes back untouched when the event is not for it: `event.seq <= state.seq` (which makes
/// the overlapping snapshot/replay/live windows of §6.6 safe) or another thread's event. Keep the old state with
/// `state.clone()`.
///
/// An event whose `type` this build does not know folds to a no-op and still advances `seq` (§8): the log outlives a rollback,
/// so a newer host's event type must be inert here, never fatal and never a reason to stop folding.
pub fn apply_domain_event(_state: ThreadFoldState, _event: &DomainEvent) -> ThreadFoldState {
    todo!()
}

/// Replay complete message history for a durable item read outside the resident window. Activity retention stays bounded;
/// message merging, turn claims and rewinds keep their usual rules.
pub fn apply_full_history_event(_state: ThreadFoldState, _event: &DomainEvent) -> ThreadFoldState {
    todo!()
}

/// The rows retention dropped in the [`apply_domain_event`] call that returned `state`, in list order: empty when it dropped
/// none, and for any state that was not produced by a trimming step.
pub fn items_dropped_by_retention(state: &ThreadFoldState) -> &[ThreadItem] {
    state.side.dropped.as_deref().map_or(&[], Vec::as_slice)
}

/// A logged `profileId` as the fold reads it (Agent Profiles): a non-empty string names a profile, `""` is Global (`Some(None)`
/// here; on `thread.meta-updated`, an explicit switch back to it), anything else (`None`: absent, or a value no build writes,
/// which the payload already reads as absent) says nothing.
pub fn profile_id_of(value: Option<&str>) -> Option<Option<&str>> {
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
///   one, §5.4);
/// - a rewind on a log with no started turn keeps none (the fold's legacy fallback reads the checkpoints and synthesises the
///   latest turn).
///
/// No sequence or thread guard, unlike [`apply_domain_event`]: feed it one thread's log, in order, once. Never writes to
/// `turns`, and returns the same `Rc` when the event touches no turn (`Rc::ptr_eq` is TS's `next === turns`).
pub fn apply_turn_event(_turns: &Rc<Vec<Turn>>, _event: &DomainEvent) -> Rc<Vec<Turn>> {
    todo!()
}

/// Project a fold state onto the §6.3 read shape. `seq` is the floor, not the ceiling (§6.3): every projection here is folded to
/// the same sequence, so it is the state's own.
///
/// `Err` for a state with no `thread.created`: the read shape requires a head, and a headless directory is a thread the host
/// must mark `error` (§5.1) rather than serve.
pub fn to_thread_snapshot(_state: &ThreadFoldState) -> rt::Result<ThreadSnapshotPayload> {
    todo!()
}
