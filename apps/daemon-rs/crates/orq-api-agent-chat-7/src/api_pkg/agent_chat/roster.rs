//! Port of packages/api/src/agent-chat/roster.ts
//!
//! The subagent roster fold (spec §7.6), from T3 Code (MIT): `packages/client-runtime/src/state/subagentRuntime.ts`.
//!
//! Rules the implementation owes:
//! - the fold is keyed by `taskId` and carries the linkage bundle the task events repeat on **every** row, so it survives
//!   activity retention even if the `task.started` row aged out;
//! - metadata is **never downgraded to null** by a later partial event;
//! - a `task.completed {status: "stopped"}` folds to `interrupted`;
//! - when the session is not live, every still-**active** row becomes `interrupted`, while an `idle` row is left alone (a
//!   resumable child stays resumable);
//! - the roster is capped at [`ROSTER_LIMIT`], evicting live rows last and newest-settled
//!   first, and updates must **never reshuffle rows that remain visible**.
//!
//! Differs from T3 in one deliberate way (§7.6): T3 drops background rows, this fold keeps them and stamps
//! [`RuntimeSubagent::agent_kind`].
//!
//! Sharing in Rust: activities and roster rows are `Rc`s, and `Rc::ptr_eq` is TS's `===`. A row whose task did not change
//! comes back as the same `Rc` on every read; nobody may write one.

use indexmap::IndexMap;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{AgentPanelModel, RuntimeSubagent, RuntimeSubagentKind, ThreadActivityItem, ROSTER_LIMIT};
use std::cell::RefCell;
use std::rc::Rc;

/// A row that drives work (a loop or a goal) and is no work of its own.
pub fn is_driver_kind(kind: RuntimeSubagentKind) -> bool {
    matches!(kind, RuntimeSubagentKind::Loop | RuntimeSubagentKind::Goal)
}

/// What a roster read is told about the thread, for [`fold_subagent_activities`] and [`roster_from_engine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RosterOptions {
    /// `Some(false)` derives interruption: background tasks die with their provider session. `None` reads as live.
    pub session_live: Option<bool>,
}

/// Fold the thread's `task.*` activities into roster rows. Tolerant by construction: malformed rows are skipped one by one,
/// unknown kinds are ignored. Pure. It is a fresh [`RosterEngine`] read once, so the engine's invariant holds by
/// construction for a fresh engine.
///
/// `session_live: Some(false)` derives interruption: agents whose terminal rows were lost (host restart, crash) must not read
/// as running forever. `idle` is preserved.
pub fn fold_subagent_activities(_activities: &[Rc<ThreadActivityItem>], _options: RosterOptions) -> Vec<Rc<RuntimeSubagent>> {
    todo!()
}

// --- The incremental roster (design `2026-09-23-fold-performance-design.md` §A3) ---

/// The incremental form of [`fold_subagent_activities`]: what the thread fold keeps between events so a task row costs that
/// task's rows, not the whole activity list. **Opaque** and **immutable**, used as `Rc<RosterEngine>`: no operation mutates
/// its input engine or any row. Each returns a new engine, or the same `Rc` when the change is nothing the roster reads.
///
/// The invariant every operation keeps: for the activity list L an engine stands for (the list it was created from, with
/// every append applied at the end and every replacement applied in place), `roster_from_engine(engine, options)` equals
/// `fold_subagent_activities(L, options)`.
#[derive(Debug)]
pub struct RosterEngine {
    /// Every task that has an agent, by creation ordinal: the roster's order before the cap. Never needs re-sorting: an
    /// append creates its agent last, and a replacement keeps the row's kind and task.
    created: Vec<Rc<TaskFold>>,
    /// Task id → ordinal for every created task. Copied only when an agent is created.
    ordinals: Rc<IndexMap<String, usize>>,
    /// Tasks with rows but no agent yet: only `tool.progress` rows so far.
    uncreated: Rc<IndexMap<String, Rc<TaskFold>>>,
    /// The last cap ranking of this lineage (every engine grown from one [`create_roster_engine`] call shares it). It only
    /// speeds the next sort up; it never changes a result.
    cap_ranking: Rc<RefCell<Vec<usize>>>,
}

/// One task's share of the list an engine stands for: its roster rows and their fold. Never mutated once an engine holds it,
/// because every engine derived from the one that made it shares it.
#[derive(Debug)]
struct TaskFold {
    task_id: String,
    /// Every roster row of this task, in list order, by identity.
    rows: Vec<Rc<ThreadActivityItem>>,
    /// The fold of `rows`; `None` while only `tool.progress` rows are known.
    agent: Option<Rc<RuntimeSubagent>>,
    /// The launching tool call of the task's latest run, read off `task.started` rows only.
    last_tool_use_id: Option<String>,
    /// Whether the list holds a `task.started` of the task at all, naming a launching call or not.
    start_seen: bool,
    /// The last roster row the post-passes produced for `agent`, reused while they give the same result.
    moved_row: RefCell<Option<Rc<RuntimeSubagent>>>,
}

/// An engine standing for `activities` (it keeps the rows, not the list).
pub fn create_roster_engine(_activities: &[Rc<ThreadActivityItem>]) -> Rc<RosterEngine> {
    todo!()
}

/// `activity` was appended at the END of the list the engine stands for. The same `Rc` when the roster never reads the row.
pub fn roster_engine_append(_engine: &Rc<RosterEngine>, _activity: &Rc<ThreadActivityItem>) -> Rc<RosterEngine> {
    todo!()
}

/// `previous` (a row of the engine's list, by identity) was replaced IN PLACE by `next`: same list position. `None` when the
/// engine cannot apply that change incrementally; the caller then rebuilds with [`create_roster_engine`] over its current
/// list.
///
/// Applied only when both rows are roster rows of the SAME kind and the SAME task, so the same row still creates the agent and
/// the creation order stands. `None` for a change of roster relevance, of task or of kind, and for a `previous` the engine
/// does not hold, or holds twice. A change between two rows the roster ignores is no change at all: the same `Rc`.
pub fn roster_engine_replace(
    _engine: &Rc<RosterEngine>,
    _previous: &Rc<ThreadActivityItem>,
    _next: &Rc<ThreadActivityItem>,
) -> Option<Rc<RosterEngine>> {
    todo!()
}

/// The roster the engine's list folds to: `fold_subagent_activities(list, options)`.
///
/// O(tasks): only the cross-task post-passes run here (the workflow cascade, session-death interruption, the
/// [`ROSTER_LIMIT`] cap), on copies of the three fields they may move (`status`, `completed_at`,
/// `updated_at`). A row they leave alone IS its task's fold, the same `Rc` on every read; a row they move is reused while the
/// same fold gets the same result.
pub fn roster_from_engine(_engine: &RosterEngine, _options: RosterOptions) -> Vec<Rc<RuntimeSubagent>> {
    todo!()
}

/// The empty panel model, returned when a thread has no agents.
pub fn empty_agent_panel_model() -> AgentPanelModel {
    AgentPanelModel::default()
}

/// Group roster rows into the view model the panel and the spawn row read.
pub fn derive_agent_panel_model(_agents: &[Rc<RuntimeSubagent>]) -> AgentPanelModel {
    todo!()
}

/// Why `/task/stop` cannot stop the roster row `task_id` names, or `None` when it can. One rule for both sides: the host
/// refuses the command with this message, and the client offers a row's Stop only where it answers `None`. The provider's own
/// capability (`supportsTaskStop`) is the caller's to check.
///
/// Refused: a row the roster does not list, a row no longer at work, a loop or a goal, and a workflow's member: a row whose
/// parent is a workflow row, or a Claude member's synthetic `<workflowTaskId>:wf:<index>` id even with its coordinator
/// evicted. A provider runs a workflow as ONE task, so the run can be stopped, never one of its agents.
pub fn task_stop_refusal(_roster: &[Rc<RuntimeSubagent>], _task_id: &str) -> Option<&'static str> {
    todo!()
}
