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
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::{ThreadGoal, parse_thread_goal};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::is_user_input_preview_format;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    Checkpoint, PendingRequests, RuntimeSubagent, ThreadActivityItem, ThreadHead, ThreadItem, Turn,
};
use orq_api_agent_chat_9::api_pkg::agent_chat::fold::{FoldEvictions, FoldSideTable, ThreadFoldState};
use serde::de::DeserializeOwned;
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
    let Value::Object(mut state) = value else { return None };
    let seq = sequence(state.get("seq"))?;
    let deleted = state.get("deleted")?.as_bool()?;
    if !FOLD_STATE.accepts_fields(&state) {
        return None;
    }
    let goal = stored_goal(state.get("goal")?)?;
    let evicted = match state.get("evicted") {
        Some(evicted) => Some(FoldEvictions { activities: evicted.get("activities")?.as_bool()?, messages: evicted.get("messages")?.as_bool()? }),
        None => None,
    };
    let head: Option<Rc<ThreadHead>> = take(&mut state, "head")?;
    if head.as_ref().is_some_and(|head| head.seq != seq) {
        return None;
    }
    state.get_mut("pending").into_iter().for_each(settle_previews);
    let items: Rc<Vec<ThreadItem>> = take(&mut state, "items")?;
    Some(ThreadFoldState {
        head,
        activities: activities_of(&items),
        items,
        turns: take(&mut state, "turns")?,
        checkpoints: take(&mut state, "checkpoints")?,
        pending: take(&mut state, "pending")?,
        roster: take(&mut state, "roster")?,
        goal: Some(goal),
        closed_request_ids: take(&mut state, "closedRequestIds")?,
        closed_request_at: take_pairs(&mut state, "closedRequestAt")?,
        answered_approvals: take_pairs(&mut state, "answeredApprovals")?,
        answered_questions: take_pairs(&mut state, "answeredQuestions")?,
        seq,
        deleted,
        evicted,
        side: FoldSideTable::default(),
    })
}

/// `deserializeFoldState(file.state)` for a state that is typed already: only the checks its types do not make (`head.seq`). The lists
/// are shared, `activities` is rebuilt.
pub fn restore_fold_state(state: &SerializedFoldState) -> Option<ThreadFoldState> {
    if state.seq < 0 || state.head.as_ref().is_some_and(|head| head.seq != state.seq) {
        return None;
    }
    Some(ThreadFoldState {
        head: state.head.clone(),
        items: state.items.clone(),
        activities: activities_of(&state.items),
        turns: state.turns.clone(),
        checkpoints: state.checkpoints.clone(),
        pending: state.pending.clone(),
        roster: state.roster.clone(),
        goal: Some(state.goal.clone()),
        closed_request_ids: state.closed_request_ids.clone(),
        closed_request_at: state.closed_request_at.clone(),
        answered_approvals: state.answered_approvals.clone(),
        answered_questions: state.answered_questions.clone(),
        seq: state.seq,
        deleted: state.deleted,
        evicted: state.evicted,
        side: FoldSideTable::default(),
    })
}

/// The stored goal (goals §4.4): `null`, or exactly a goal the fold could hold. The fold builds its goal with the goal parser
/// (`goal_after_activity`), so the parser is the check: a stored goal is valid when parsing gives back every field it has and no other,
/// nothing dropped, nothing added. Anything else is doubt (`None`), and doubt discards the snapshot: the host refolds the log.
fn stored_goal(value: &Value) -> Option<Option<ThreadGoal>> {
    if value.is_null() {
        return Some(None);
    }
    let parsed = parse_thread_goal(value)?;
    rt::json::deep_equal(&rt::json::to_value(&parsed), value).then_some(Some(parsed))
}

/// A whole `state.json`, validated; `None` unless it is this build's [`FOLD_SNAPSHOT_VERSION`], it names `thread_id`, `seq`/`logBytes`
/// are non-negative integers, its state deserializes, and the state agrees with the file: folded to the file's `seq`, and headed by
/// `thread_id` (or headless).
///
/// The returned `state` is the validated state re-serialized, so it holds exactly the declared fields.
pub fn parse_fold_snapshot_file(value: Value, thread_id: &str) -> Option<FoldSnapshotFile> {
    let Value::Object(mut file) = value else { return None };
    let version = file.get("version").and_then(rt::json::num);
    if version != Some(FOLD_SNAPSHOT_VERSION as f64) || file.get("threadId").and_then(Value::as_str) != Some(thread_id) {
        return None;
    }
    let (seq, log_bytes) = (sequence(file.get("seq"))?, sequence(file.get("logBytes"))?);
    let written_at = file.get("writtenAt")?.as_str()?.to_owned();
    let extras = match file.remove("extras") {
        None => None,
        Some(Value::Object(extras)) => Some(extras),
        Some(_) => return None,
    };
    let state = deserialize_fold_state(file.remove("state")?)?;
    if state.seq != seq || state.head.as_ref().is_some_and(|head| head.id != thread_id) {
        return None;
    }
    let state = serialize_fold_state(&state);
    Some(FoldSnapshotFile { version: FOLD_SNAPSHOT_VERSION, thread_id: thread_id.to_owned(), seq, log_bytes, written_at, state, extras })
}

// ---------------------------------------------------------------------------
// Taken from the checked file
// ---------------------------------------------------------------------------

/// The activity rows of `items`, the same objects.
fn activities_of(items: &[ThreadItem]) -> Rc<Vec<Rc<ThreadActivityItem>>> {
    Rc::new(items.iter().filter_map(ThreadItem::as_activity).cloned().collect())
}

/// Moves a checked field out as its type. `None` when the type cannot hold it (a value of a closed union only a newer build knows): doubt,
/// so the log is folded again.
fn take<T: DeserializeOwned>(state: &mut Map<String, Value>, field: &str) -> Option<T> {
    serde_json::from_value(state.remove(field)?).ok()
}

/// `new Map(pairs)`: a key given twice keeps its first place and its last value. `Some(None)` when the field is absent.
fn take_pairs(state: &mut Map<String, Value>, field: &str) -> Option<Option<Rc<IndexMap<String, String>>>> {
    if !state.contains_key(field) {
        return Some(None);
    }
    let pairs: Vec<(String, String)> = take(state, field)?;
    Some(Some(Rc::new(pairs.into_iter().collect())))
}

/// Settles the options' display-only previews, checked leniently: a preview or a format of another shape (a newer build's richer
/// preview, say) is dropped from the option rather than discarding the whole snapshot over it, and the card simply shows no preview.
fn settle_previews(pending: &mut Value) {
    fn list<'v>(value: &'v mut Value, field: &str) -> impl Iterator<Item = &'v mut Value> {
        value.get_mut(field).and_then(Value::as_array_mut).into_iter().flatten()
    }
    let questions = list(pending, "userInputs").flat_map(|input| list(input, "questions"));
    for option in questions.flat_map(|question| list(question, "options")).filter_map(Value::as_object_mut) {
        if option.get("preview").is_some_and(|preview| !preview.is_string()) {
            rt::json::delete(option, "preview");
        }
        if !option.contains_key("preview") || option.get("previewFormat").is_some_and(|format| !is_user_input_preview_format(format)) {
            rt::json::delete(option, "previewFormat");
        }
    }
}

// ---------------------------------------------------------------------------
// Field checks
// ---------------------------------------------------------------------------

/// What a field must hold, asked of the raw JSON: serde alone would let a missing `null`, or a wrong value of a lenient field, pass as
/// absent.
enum Check {
    /// Any value, or none.
    Anything,
    Str,
    Bool,
    Num,
    /// A sequence number or a byte offset.
    Sequence,
    /// `true` and nothing else.
    True,
    Literal(&'static str),
    Record,
    StringPair,
    /// The value or no field; a `null` is neither.
    Optional(&'static Check),
    /// The value or `null`; the field itself must be there.
    Nullable(&'static Check),
    ListOf(&'static Check),
    OneOf(&'static [Check]),
    /// One check per declared field, optional ones included. Other keys are not looked at.
    Shape(&'static [(&'static str, Check)]),
}

impl Check {
    /// Whether `value` passes; `None` is a field that is not there.
    fn accepts(&self, value: Option<&Value>) -> bool {
        match (self, value) {
            (Check::Anything, _) | (Check::Optional(_), None) => true,
            (Check::Optional(check), value) => check.accepts(value),
            (_, None) => false,
            (Check::Str, Some(value)) => value.is_string(),
            (Check::Bool, Some(value)) => value.is_boolean(),
            (Check::Num, Some(value)) => value.is_number(),
            (Check::Sequence, value) => sequence(value).is_some(),
            (Check::True, Some(value)) => value.as_bool() == Some(true),
            (Check::Literal(expected), Some(value)) => value.as_str() == Some(expected),
            (Check::Record, Some(value)) => value.is_object(),
            (Check::StringPair, Some(value)) => value.as_array().is_some_and(|pair| pair.len() == 2 && pair.iter().all(Value::is_string)),
            (Check::Nullable(check), Some(value)) => value.is_null() || check.accepts(Some(value)),
            (Check::ListOf(check), Some(value)) => value.as_array().is_some_and(|list| list.iter().all(|entry| check.accepts(Some(entry)))),
            (Check::OneOf(checks), value) => checks.iter().any(|check| check.accepts(value)),
            (Check::Shape(_), Some(value)) => value.as_object().is_some_and(|fields| self.accepts_fields(fields)),
        }
    }

    /// [`Self::accepts`] for the fields of a record already in hand; false for a check that is no `Shape`.
    fn accepts_fields(&self, fields: &Map<String, Value>) -> bool {
        matches!(self, Check::Shape(shape) if shape.iter().all(|(field, check)| check.accepts(fields.get(*field))))
    }
}

/// `value` as a sequence number: a non-negative integer.
fn sequence(value: Option<&Value>) -> Option<i64> {
    rt::json::int(value?).filter(|value| *value >= 0)
}

use Check::{Anything, Bool, ListOf, Literal, Nullable, Num, OneOf, Optional, Record, Sequence, Shape, Str, StringPair, True};

static FOLD_STATE: Check = Shape(&[
    ("evicted", Optional(&Shape(&[("activities", Bool), ("messages", Bool)]))),
    ("head", Nullable(&THREAD_HEAD)),
    ("items", ListOf(&OneOf(&[MESSAGE_ITEM, ACTIVITY_ITEM]))),
    ("turns", ListOf(&TURN)),
    ("checkpoints", ListOf(&CHECKPOINT)),
    ("pending", PENDING_REQUESTS),
    ("roster", ListOf(&RUNTIME_SUBAGENT)),
    ("closedRequestIds", ListOf(&Str)),
    ("closedRequestAt", Optional(&ListOf(&StringPair))),
    ("answeredApprovals", Optional(&ListOf(&StringPair))),
    ("answeredQuestions", Optional(&ListOf(&StringPair))),
]);

// --- head ------------------------------------------------------------------

const MODEL_SELECTION: Check = Shape(&[
    ("instanceId", Optional(&Str)),
    ("model", Str),
    ("options", Optional(&ListOf(&Record))),
]);

const SESSION_STATE: Check = Shape(&[
    ("status", Str),
    ("resumeCursor", Anything),
    ("providerThreadId", Optional(&Str)),
    ("activeTurnId", Nullable(&Str)),
    ("lastError", Optional(&Str)),
]);

const CONTINUE_AFTER_RESTART: Check = Shape(&[
    ("turnId", Str),
    ("prepared", Optional(&Bool)),
    ("markedAt", Optional(&Str)),
    ("crashAttempt", Optional(&Num)),
    // Host updates (spec 2026-11-01 R2, R5): only the shape is checked.
    ("revival", Optional(&True)),
    ("stoppedWork", Optional(&ListOf(&Record))),
    ("moreStoppedWork", Optional(&Num)),
    ("requestCancelled", Optional(&True)),
]);

const THREAD_HEAD: Check = Shape(&[
    ("id", Str),
    ("projectPath", Str),
    ("cwd", Str),
    ("title", Str),
    ("adapter", Str),
    ("refId", Str),
    ("accountId", Str),
    ("home", Str),
    ("modelSelection", MODEL_SELECTION),
    ("runtimeMode", Str),
    ("session", SESSION_STATE),
    ("turnCount", Num),
    ("seq", Sequence),
    ("continueAfterRestart", Optional(&CONTINUE_AFTER_RESTART)),
    // Head-only too (crash-safe resume): a fold's own head never holds it.
    ("crashResumedTurn", Optional(&Record)),
    // Head-only too (a pending wake); a fold's own head never holds it.
    ("pendingWake", Optional(&Record)),
    // Head-only too (host updates R3, R4); a fold's own head never holds either.
    ("backgroundWorkLive", Optional(&True)),
    ("autoContinues", Optional(&ListOf(&Record))),
    // Goals §5.5 and §5.7. Head-only state, so a fold's own head never holds
    // either; only the shape is checked, as for the other marker.
    ("resumeGoalAfterRestart", Optional(&True)),
    ("goalHeldForHandover", Optional(&True)),
    // Spec 2026-10-14 §6: the fold writes it only as `parse_thread_lineage` read it.
    ("lineage", Optional(&Record)),
    // Head-only too (a fork's strategy): a fold's own head never holds it.
    ("forkStrategy", Optional(&Str)),
    ("profileId", Optional(&Str)),
    ("createdAt", Str),
    ("updatedAt", Str),
]);

// --- items -----------------------------------------------------------------

const MESSAGE_ITEM: Check = Shape(&[
    ("kind", Literal("message")),
    ("id", Str),
    ("role", Str),
    ("text", Str),
    ("attachments", Optional(&ListOf(&Record))),
    ("context", Optional(&ListOf(&Record))),
    ("turnId", Nullable(&Str)),
    ("agentId", Optional(&Str)),
    ("reasoningKind", Optional(&Str)),
    ("messageKind", Optional(&Str)),
    ("interactionMode", Optional(&Str)),
    ("sentBy", Optional(&Str)),
    ("streaming", Bool),
    ("createdAt", Str),
    ("updatedAt", Str),
]);

const ACTIVITY_ITEM: Check = Shape(&[
    ("kind", Literal("activity")),
    ("id", Str),
    ("tone", Str),
    ("activityKind", Str),
    ("summary", Str),
    ("payload", Anything),
    ("turnId", Nullable(&Str)),
    ("agentId", Optional(&Str)),
    ("parentToolUseId", Optional(&Str)),
    ("status", Optional(&Str)),
    ("createdAt", Str),
    ("updatedAt", Str),
]);

// --- turns and checkpoints --------------------------------------------------

const TURN: Check = Shape(&[
    ("turnId", Nullable(&Str)),
    ("state", Str),
    ("turnCount", Nullable(&Num)),
    ("requestedAt", Str),
    ("startedAt", Nullable(&Str)),
    ("completedAt", Nullable(&Str)),
    ("assistantMessageId", Nullable(&Str)),
    ("userMessageId", Optional(&Str)),
    ("interactionMode", Optional(&Str)),
    ("model", Optional(&Str)),
    ("tokenUsage", Optional(&Record)),
    ("totalCostUsd", Optional(&Num)),
    ("stopReason", Optional(&Nullable(&Str))),
    ("errorMessage", Optional(&Str)),
    ("causedBy", Optional(&Record)),
]);

const CHECKPOINT_FILE: Check = Shape(&[
    ("path", Str),
    ("additions", Num),
    ("deletions", Num),
]);

const CHECKPOINT: Check = Shape(&[
    ("turnId", Nullable(&Str)),
    ("checkpointTurnCount", Num),
    ("checkpointRef", Str),
    ("status", Str),
    ("files", ListOf(&CHECKPOINT_FILE)),
    ("assistantMessageId", Nullable(&Str)),
    ("completedAt", Str),
]);

// --- pending requests --------------------------------------------------------

const APPROVAL_OPTION: Check = Shape(&[
    ("decision", Str),
    ("label", Str),
    ("warning", Optional(&Str)),
]);

const PENDING_APPROVAL: Check = Shape(&[
    ("requestId", Str),
    ("requestKind", Str),
    ("createdAt", Str),
    ("detail", Optional(&Str)),
    ("reason", Optional(&Str)),
    ("requestingAgentId", Optional(&Str)),
    ("appName", Optional(&Str)),
    ("toolUseId", Optional(&Str)),
    ("options", Optional(&ListOf(&APPROVAL_OPTION))),
]);

const QUESTION_OPTION: Check = Shape(&[
    ("label", Str),
    ("description", Str),
    ("value", Optional(&Str)),
    // Display-only, so never a reason to discard the file: settled by `settle_previews`.
    ("preview", Anything),
    ("previewFormat", Anything),
]);

const QUESTION: Check = Shape(&[
    ("id", Str),
    ("header", Str),
    ("question", Str),
    ("options", ListOf(&QUESTION_OPTION)),
    ("allowCustomAnswer", Optional(&Bool)),
    ("multiSelect", Optional(&Bool)),
    ("isOther", Optional(&Bool)),
    ("isSecret", Optional(&Bool)),
]);

const PENDING_USER_INPUT: Check = Shape(&[
    ("requestId", Str),
    ("createdAt", Str),
    ("questions", ListOf(&QUESTION)),
    ("responseMode", Optional(&Literal("message"))),
    ("dismissible", Bool),
    ("turnId", Optional(&Nullable(&Str))),
]);

const PENDING_REQUESTS: Check = Shape(&[
    ("approvals", ListOf(&PENDING_APPROVAL)),
    ("userInputs", ListOf(&PENDING_USER_INPUT)),
]);

// --- roster --------------------------------------------------------------------

const SUBAGENT_USAGE: Check = Shape(&[
    ("totalTokens", Num),
    ("inputTokens", Optional(&Num)),
    ("cachedInputTokens", Optional(&Num)),
    ("outputTokens", Optional(&Num)),
    ("reasoningOutputTokens", Optional(&Num)),
    ("toolUses", Optional(&Num)),
    ("durationMs", Optional(&Num)),
]);

const WORKFLOW_PHASE: Check = Shape(&[
    ("index", Num),
    ("title", Str),
]);

const RUN_HANDLES: Check = Shape(&[
    ("runId", Optional(&Str)),
    ("scriptPath", Optional(&Str)),
    ("transcriptDir", Optional(&Str)),
    ("sessionUrl", Optional(&Str)),
]);

const ACTIVITY_ENTRY: Check = Shape(&[
    ("at", Str),
    ("summary", Str),
]);

const RUNTIME_SUBAGENT: Check = Shape(&[
    ("id", Str),
    ("kind", Str),
    ("agentKind", Str),
    ("title", Str),
    ("role", Nullable(&Str)),
    ("model", Nullable(&Str)),
    ("effort", Nullable(&Str)),
    ("status", Str),
    ("activationCount", Num),
    ("usage", Nullable(&SUBAGENT_USAGE)),
    ("progress", Nullable(&Str)),
    ("lastToolName", Nullable(&Str)),
    ("result", Nullable(&Str)),
    ("error", Nullable(&Str)),
    ("outputFile", Nullable(&Str)),
    ("exitCode", Nullable(&Num)),
    ("isBackgrounded", Nullable(&Bool)),
    ("leftRunning", Optional(&Bool)),
    ("parentAgentId", Nullable(&Str)),
    ("agentIndex", Nullable(&Num)),
    ("phaseIndex", Nullable(&Num)),
    ("phaseTitle", Nullable(&Str)),
    ("attempt", Nullable(&Num)),
    ("workflowName", Nullable(&Str)),
    ("phases", ListOf(&WORKFLOW_PHASE)),
    ("runHandles", Nullable(&RUN_HANDLES)),
    ("recentActivity", ListOf(&ACTIVITY_ENTRY)),
    ("firstSeenAt", Str),
    ("startedAt", Nullable(&Str)),
    ("completedAt", Nullable(&Str)),
    ("updatedAt", Str),
]);

#[cfg(test)]
#[path = "fold_snapshot_test.rs"]
mod fold_snapshot_test;
