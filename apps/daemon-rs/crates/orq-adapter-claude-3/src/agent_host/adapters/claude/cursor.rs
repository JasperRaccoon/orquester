//! Port of apps/daemon/src/agent-host/adapters/claude/cursor.ts
//!
//! Claude adapter: the resume cursor (spec §4.1).
//!
//! `resume_cursor` is a bare JSON value by contract: this adapter owns its shape and it is the only thing persisted for resume. **A cursor
//! that fails its own shape check means "no resume", never an error**: a thread with a corrupt cursor starts a fresh session rather than
//! refusing to open.
//!
//! The boundaries are the whole basis of rollback: every turn stamps its own `turnId` as the `SDKUserMessage.uuid`, so the native
//! transcript id equals our turn id and a fork can be anchored on it (fixtures/claude README observation 8).
//!
//! `turnBoundaries` pairs each of our turn ids with the transcript uuid its turn starts at (a synthetic turn, background output between
//! prompts, starts at the assistant message that opened it). For a turn `send_turn` opened the two are equal until the first rewind: a
//! fork rewrites every uuid, so only the pair still says which turn a fork uuid starts, and a rewind names its cut by turn id (fixtures
//! README observation 21). `turnStartMessageIds` is the legacy positional list of the same uuids; it is still written, because an older
//! host reads nothing else.
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};

/// The same shape rule the host's §6.1 create-time resume (`orchestration/resume.ts`) and the terminal launch path (`resumeLaunchArgs`)
/// apply: the leading character excludes `-`, so an id can never arrive as a flag, and no `..` segment survives.
///
/// It is deliberately **not** a uuid check: the cursor also arrives in the minimal `{threadId, resume}` form the resume picker builds, and a
/// uuid-only rule would silently degrade a perfectly good resume into a fresh session, the one outcome §6.1 exists to prevent.
fn resume_id(value: Option<&Value>) -> Option<&str> {
    let id = value?.as_str().filter(|id| !id.is_empty() && rt::str16::len(id) <= 256)?;
    if !rt::re!(r"^[\w.][\w.\-/]*$").test(id) {
        return None;
    }
    (!id.split('/').any(|segment| segment == "..")).then_some(id)
}

/// A string that is not empty.
fn non_empty(value: Option<&Value>) -> Option<&str> {
    json::non_empty(value?.as_str())
}

/// One turn boundary: OUR turn id (the fold's, the one a `RollbackTarget` names) and the native transcript uuid that turn starts at.
/// `uuid: None` (written as `null`): the turn is known but where it starts is not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeTurnBoundary {
    pub turn_id: String,
    pub uuid: Option<String>,
}

/// The cursor this adapter persists. Read one with [`read_claude_resume_cursor`], never with serde: it validates field by field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeResumeCursor {
    /// Our thread id, so a cursor copied onto the wrong thread is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The native Claude session id to resume.
    pub resume: String,
    /// A transcript uuid to resume at, set only by a rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_session_at: Option<String>,
    /// How many turns the cursor covers.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<i64>,
    /// One native message uuid per turn start, in order. `None` (`null`) is unknown. The legacy positional list: an older host reads only
    /// this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_start_message_ids: Option<Vec<Option<String>>>,
    /// The same boundaries paired with the turn ids they start, in start order, re-paired onto the fork's uuids by every rewind. Absent
    /// from a cursor written before the pairs existed: [`claude_turn_boundaries_from_cursor`] derives them from the legacy list then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_boundaries: Option<Vec<ClaudeTurnBoundary>>,
}

/// Validate a persisted cursor. Anything that does not check out is `None`, which the caller reads as "start a fresh session".
///
/// Both the **full** cursor this adapter writes and the **minimal** `{threadId, resume}` form the host builds for a create-time resume
/// (§6.1) are accepted: every field beyond `resume` is optional and the adapter refreshes them itself on the first turn.
///
/// `expected_thread_id` is the thread the cursor is about to be used for: a cursor that names a DIFFERENT thread is rejected ("one live
/// session per thread, a resume cursor must never be advanced by two processes", §3.1). `None` when the caller only validates a shape.
pub fn read_claude_resume_cursor(value: Option<&Value>, expected_thread_id: Option<&str>) -> Option<ClaudeResumeCursor> {
    let record = json::record(value)?;
    let resume = resume_id(record.get("resume"))?;
    let thread_id = record.get("threadId").and_then(Value::as_str);
    if let (Some(expected), Some(thread_id)) = (expected_thread_id, thread_id)
        && thread_id != expected
    {
        return None;
    }
    let ids = record.get("turnStartMessageIds").and_then(Value::as_array);
    Some(ClaudeResumeCursor {
        thread_id: thread_id.map(str::to_owned),
        resume: resume.to_owned(),
        resume_session_at: resume_id(record.get("resumeSessionAt")).map(str::to_owned),
        turn_count: record.get("turnCount").and_then(json::int).filter(|count| *count >= 0),
        turn_start_message_ids: ids.map(|ids| ids.iter().map(|id| non_empty(Some(id)).map(str::to_owned)).collect()),
        turn_boundaries: read_turn_boundaries(record.get("turnBoundaries")),
    })
}

/// `turnBoundaries`, validated field-wise. An entry without a non-empty string `turnId` names no turn and is dropped; a `uuid` that is not a
/// non-empty string becomes `null`, as the legacy list treats its own entries. A field that is not an array is absent, so the session falls
/// back to the legacy list.
fn read_turn_boundaries(value: Option<&Value>) -> Option<Vec<ClaudeTurnBoundary>> {
    let boundary = |entry: &Value| {
        let entry = entry.as_object()?;
        let turn_id = non_empty(entry.get("turnId"))?.to_owned();
        Some(ClaudeTurnBoundary { turn_id, uuid: non_empty(entry.get("uuid")).map(str::to_owned) })
    };
    Some(value?.as_array()?.iter().filter_map(boundary).collect())
}

/// The pairs a session starts from: the cursor's own `turnBoundaries` when it carries them, else identity pairs over the legacy
/// `turnStartMessageIds`: for a turn this adapter started the uuid IS the turn id. A `null` there pairs with nothing and is skipped.
pub fn claude_turn_boundaries_from_cursor(cursor: Option<&ClaudeResumeCursor>) -> Vec<ClaudeTurnBoundary> {
    let Some(cursor) = cursor else {
        return Vec::new();
    };
    if let Some(boundaries) = &cursor.turn_boundaries {
        return boundaries.clone();
    }
    let ids = cursor.turn_start_message_ids.iter().flatten().flatten();
    ids.map(|uuid| ClaudeTurnBoundary { turn_id: uuid.clone(), uuid: Some(uuid.clone()) }).collect()
}

/// What [`build_claude_resume_cursor`] builds from.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuildClaudeResumeCursorInput<'a> {
    pub thread_id: &'a str,
    pub session_id: &'a str,
    pub resume_session_at: Option<&'a str>,
    pub turn_start_message_ids: &'a [Option<String>],
    pub turn_boundaries: Option<&'a [ClaudeTurnBoundary]>,
}

/// The full cursor of a session; `turnCount` is the number of start ids.
pub fn build_claude_resume_cursor(input: BuildClaudeResumeCursorInput<'_>) -> ClaudeResumeCursor {
    ClaudeResumeCursor {
        thread_id: Some(input.thread_id.to_owned()),
        resume: input.session_id.to_owned(),
        resume_session_at: input.resume_session_at.map(str::to_owned),
        turn_count: Some(input.turn_start_message_ids.len() as i64),
        turn_start_message_ids: Some(input.turn_start_message_ids.to_vec()),
        turn_boundaries: input.turn_boundaries.map(<[_]>::to_vec),
    }
}
