//! Port of packages/api/src/agent-chat/fold-snapshot.ts
//!
//! The fold snapshot, `threads/<id>/state.json` (design `docs/superpowers/specs/2026-09-23-thread-index-and-lazy-boot-design.md`, A2).
//!
//! A thread's folded state as of one `seq`, so a cold load folds only the log's tail on top of it instead of the whole
//! `events.ndjson`. **A cache, never an authority**: the store writes it beside the log and discards it on any doubt
//! ([`parse_fold_snapshot_file`] → `None`), and the host then folds from byte 0.
//!
//! The one invariant everything here serves: a snapshot of the fold after event `n`, restored and folded forward through events
//! `n+1…`, is exactly the fold of the whole log.
//!
//! **What the serialized form leaves out, and why.**
//! - `activities` is rebuilt from `items`: the activity rows, in order, **as the same objects** (`Rc`s). The fold relies on that
//!   identity: it replaces an activity in place by finding the old object in `activities`, and retention drops a row from both lists by
//!   identity. Two separately parsed copies would make the first in-place update append a duplicate row and let the two lists drift
//!   apart under retention. It also halves the file: activities carry the fold's unslimmed payloads.
//! - `closed_request_ids` / `closed_request_at` become a string list and a list of `[requestId, resolvedAt]` pairs.
//! - The fold's caches (the id → position index, the retention counters, the roster engine: `FoldSideTable`) are not part of the state
//!   at all: the fold builds them from the arrays the first time a restored state is folded onto, so a restored state folds exactly as
//!   the one it was written from.
//!
//! **Validation.** A snapshot is read back with [`deserialize_fold_state`], field by field, never trusting the file. Every field of
//! every object the fold builds (head, items, turns, checkpoints, pending entries, roster rows) is checked against its declared type.
//! Values the fold only copies through from an event payload are checked no deeper than the fold reads them (an activity's `payload`,
//! the session's `resumeCursor`, a turn's `tokenUsage`, a message's attachment and context records, a model selection's options): the
//! log would reproduce whatever they hold, so a stricter check could only reject a state the log itself folds to. Closed string unions
//! are checked as strings for the same reason. The goal is the opposite case (goals §4.4): the fold does not copy it but BUILDS it,
//! with the goal parser, so it is checked against that parser: `null`, or a goal parsing gives back unchanged. Anything else, a missing
//! key included, rejects the file like any other malformed field.

use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::ThreadGoal;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{Checkpoint, PendingRequests, RuntimeSubagent, ThreadHead, ThreadItem, Turn};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{FoldEvictions, ThreadFoldState};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::rc::Rc;

/// The `state.json` format. **Bump it whenever the fold** (`fold` and what it calls: `compaction`, `open_work`, `pending`, `roster`,
/// `turn_state`, `turns`) **changes what it produces from the same log.** A load folds only the tail on top of a snapshot, so a
/// snapshot written by the old code would carry the old fold's answer forward for every event before its `seq`; a bumped version makes
/// the next load discard it and fold from byte 0, once.
pub const FOLD_SNAPSHOT_VERSION: i64 = 12;

/// [`ThreadFoldState`] as JSON: without `activities` (rebuilt from `items`), with the tombstone set as an array and the stamp maps as
/// arrays of `[requestId, stamp]` pairs. Shares its lists with the state it came from. Written, never read back as such:
/// [`deserialize_fold_state`] reads the JSON.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SerializedFoldState {
    pub head: Option<Rc<ThreadHead>>,
    pub items: Rc<Vec<ThreadItem>>,
    pub turns: Rc<Vec<Turn>>,
    pub checkpoints: Rc<Vec<Checkpoint>>,
    pub pending: Rc<PendingRequests>,
    pub roster: Rc<Vec<Rc<RuntimeSubagent>>>,
    /// Always written (`null` when the thread has no goal, and for a state built before goals), so a file without it is not one this
    /// build wrote.
    pub goal: Option<ThreadGoal>,
    pub closed_request_ids: Rc<IndexSet<String>>,
    /// `[requestId, resolvedAt]`; absent exactly when the state had no stamp map.
    #[serde(serialize_with = "pairs", skip_serializing_if = "Option::is_none")]
    pub closed_request_at: Option<Rc<IndexMap<String, String>>>,
    /// `[requestId, answeredAt]`; absent exactly when the state had no such map.
    #[serde(serialize_with = "pairs", skip_serializing_if = "Option::is_none")]
    pub answered_approvals: Option<Rc<IndexMap<String, String>>>,
    /// `[requestId, answeredAt]`; absent exactly when the state had no such map.
    #[serde(serialize_with = "pairs", skip_serializing_if = "Option::is_none")]
    pub answered_questions: Option<Rc<IndexMap<String, String>>>,
    pub seq: i64,
    pub deleted: bool,
    /// Absent exactly when retention never dropped anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evicted: Option<FoldEvictions>,
}

/// `[...map]`: a list of `[key, value]`.
fn pairs<S: Serializer>(map: &Option<Rc<IndexMap<String, String>>>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(map.iter().flat_map(|map| map.iter()))
}

/// `threads/<id>/state.json`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldSnapshotFile {
    pub version: i64,
    pub thread_id: String,
    /// `state.seq`: the last event the snapshot folded.
    pub seq: i64,
    /// Byte length of `events.ndjson` right after that event: where the tail starts.
    pub log_bytes: i64,
    pub written_at: String,
    pub state: SerializedFoldState,
    /// Orchestrator-owned derivations that are not part of the fold (`revertedTo`, `titleManual`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extras: Option<Map<String, Value>>,
}

/// The JSON-safe form of `state`. Shares every list and object with `state`, so this is cheap; the caller stringifies it.
pub fn serialize_fold_state(state: &ThreadFoldState) -> SerializedFoldState {
    SerializedFoldState {
        head: state.head.clone(),
        items: state.items.clone(),
        turns: state.turns.clone(),
        checkpoints: state.checkpoints.clone(),
        pending: state.pending.clone(),
        roster: state.roster.clone(),
        goal: state.goal.clone().flatten(),
        closed_request_ids: state.closed_request_ids.clone(),
        closed_request_at: state.closed_request_at.clone(),
        answered_approvals: state.answered_approvals.clone(),
        answered_questions: state.answered_questions.clone(),
        seq: state.seq,
        deleted: state.deleted,
        evicted: state.evicted,
    }
}

/// The inverse of [`serialize_fold_state`], validating field-wise; `None` when `value` is not a serialized fold state. Rebuilds
/// `activities` from `items`. Takes the parsed file and moves its strings and payloads rather than copying them. For a state that is
/// already typed (`FoldSnapshotFile::state`), use [`restore_fold_state`].
///
/// Also rejects a head folded to another sequence than the state: the fold stamps `head.seq` with every event it applies, so the two
/// can only disagree in a file that was not written from one fold.
pub fn deserialize_fold_state(value: Value) -> Option<ThreadFoldState> {
    todo!()
}

/// `deserializeFoldState(file.state)` for a state that is typed already: only the checks its types do not make (`head.seq`). The lists
/// are shared, `activities` is rebuilt.
pub fn restore_fold_state(state: &SerializedFoldState) -> Option<ThreadFoldState> {
    todo!()
}

/// A whole `state.json`, validated; `None` unless it is this build's [`FOLD_SNAPSHOT_VERSION`], it names `thread_id`, `seq`/`logBytes`
/// are non-negative integers, its state deserializes, and the state agrees with the file: folded to the file's `seq`, and headed by
/// `thread_id` (or headless).
///
/// The returned `state` is the validated state re-serialized, so it holds exactly the declared fields.
pub fn parse_fold_snapshot_file(value: Value, thread_id: &str) -> Option<FoldSnapshotFile> {
    todo!()
}
