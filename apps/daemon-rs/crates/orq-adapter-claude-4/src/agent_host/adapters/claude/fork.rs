//! Port of apps/daemon/src/agent-host/adapters/claude/fork.ts
//!
//! Claude adapter: forking a conversation into ANOTHER thread (thread lineage, spec 2026-10-14 §6).
//!
//! Native: the SDK's `fork_session(session_id, { up_to_message_id })` copies the source transcript, sliced inclusively at a message uuid, into
//! a NEW session file in the same config dir, the very call a rewind makes (`history.rs`, fixtures/claude README observation 8). Unlike a
//! rewind, nothing about the source changes: no session is stopped, no cursor moves, and the fork is a different session id the child resumes
//! through its minimal `{threadId, resume}` cursor, whose history the host then replays into the child's timeline (§4.1 `projectHistory`).
//!
//! The cut is resolved by turn ID through the rewind planner (`plan_claude_rollback_by_id`): the boundary pairs the source's cursor carries,
//! merged with the transcript's own human turn starts, so a projected history turn and a live one resolve alike, and a cut a later compaction
//! made unreachable refuses before any file is written.
use super::history::{ClaudeHistoryForkInput, ClaudeHistoryReadInput, ClaudeHistoryReader};
use super::rollback::{
    ClaudeHistoryMessage, PlanClaudeRollbackByIdInput, ROLLBACK_BOUNDARY_UNAVAILABLE, ROLLBACK_FORK_MISALIGNED, plan_claude_rollback_by_id,
    remap_claude_fork_turn_boundaries,
};
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{
    BuildClaudeResumeCursorInput, ClaudeResumeCursor, ClaudeTurnBoundary, build_claude_resume_cursor, claude_turn_boundaries_from_cursor,
};
use rt::{Error, Result};
use serde::{Deserialize, Serialize};

/// The refusal of a thread whose transcript is still empty.
pub const CLAUDE_FORK_EMPTY_HISTORY: &str = "Claude has no saved conversation for this thread yet, so there is nothing to fork.";

/// The transcript as the source cursor sees it: a cursor that resumes AT a message (`resume_session_at`) ends its conversation there, whatever
/// was written after it.
fn visible_messages<'a>(messages: &'a [ClaudeHistoryMessage], resume_session_at: Option<&str>) -> Result<&'a [ClaudeHistoryMessage]> {
    let Some(resume_session_at) = resume_session_at else { return Ok(messages) };
    match messages.iter().position(|message| message.uuid == resume_session_at) {
        Some(index) => Ok(&messages[..=index]),
        None => Err(Error::new(ROLLBACK_BOUNDARY_UNAVAILABLE)),
    }
}

/// [`fork_claude_conversation`]'s argument.
#[derive(Clone, Copy)]
pub struct ForkClaudeConversationInput<'a> {
    pub history: &'a dyn ClaudeHistoryReader,
    pub cursor: &'a ClaudeResumeCursor,
    /// The CHILD thread the returned cursor belongs to.
    pub thread_id: &'a str,
    pub cwd: &'a str,
    /// `None`: nothing is removed, the whole conversation is copied.
    pub first_removed_turn_id: Option<&'a str>,
    /// The live source session's compaction record, when one is live.
    pub preserved_uuids: Option<&'a [String]>,
}

/// Fork `cursor`'s session through the turns before `first_removed_turn_id` (the whole conversation when `None`) and answer the child's
/// cursor. Fails with the rewind planner's own refusals for a cut the transcript cannot place.
pub async fn fork_claude_conversation(input: ForkClaudeConversationInput<'_>) -> Result<ClaudeResumeCursor> {
    let ForkClaudeConversationInput { history, cursor, thread_id, cwd, first_removed_turn_id, preserved_uuids } = input;
    let request = ClaudeForkRequest {
        session_id: cursor.resume.clone(),
        cwd: cwd.to_owned(),
        resume_session_at: cursor.resume_session_at.clone(),
        boundaries: claude_turn_boundaries_from_cursor(Some(cursor)),
        first_removed_turn_id: first_removed_turn_id.map(str::to_owned),
        preserved_uuids: preserved_uuids.map(<[_]>::to_vec),
    };
    let Some(session_id) = fork_claude_at_turn(history, &request).await?.session_id else {
        return Err(Error::new(CLAUDE_FORK_EMPTY_HISTORY));
    };
    // A new child projects its own turn ids on resume. A rewind needs the pairs of `claude_rewind_cursor`.
    Ok(ClaudeResumeCursor { thread_id: Some(thread_id.to_owned()), resume: session_id, ..Default::default() })
}

/// A cut of one session. Its JSON goes to the history worker on stdin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeForkRequest {
    pub session_id: String,
    pub cwd: String,
    /// The conversation ends AT this message, whatever was written after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_session_at: Option<String>,
    pub boundaries: Vec<ClaudeTurnBoundary>,
    /// `None` (`null`): nothing is removed.
    pub first_removed_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_uuids: Option<Vec<String>>,
}

/// What a cut left. The history worker prints it as JSON, whose shape `history.rs` checks before it is read into this.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeForkResult {
    /// `None` (`null`) only for a rewind that removed every turn.
    pub session_id: Option<String>,
    /// The turns kept, on the fork's uuids.
    pub retained: Vec<ClaudeTurnBoundary>,
    pub dropped_turn_ids: Vec<String>,
}

/// A rewind preserves the host's ids across the fork, including on a cold start. `None` when every turn went.
pub fn claude_rewind_cursor(thread_id: &str, fork: &ClaudeForkResult) -> Option<ClaudeResumeCursor> {
    let turn_start_message_ids: Vec<_> = fork.retained.iter().map(|boundary| boundary.uuid.clone()).collect();
    Some(build_claude_resume_cursor(BuildClaudeResumeCursorInput {
        thread_id,
        session_id: fork.session_id.as_deref()?,
        resume_session_at: None,
        turn_start_message_ids: &turn_start_message_ids,
        turn_boundaries: Some(&fork.retained),
    }))
}

/// The same cut and validation for a rewind and a child tab. Run beside the transcript when possible
/// ([`ClaudeHistoryReader::fork_at_turn`]), so only the turn ids go through the worker pipe.
pub async fn fork_claude_at_turn(history: &dyn ClaudeHistoryReader, input: &ClaudeForkRequest) -> Result<ClaudeForkResult> {
    if let Some(local) = history.fork_at_turn(input).await? {
        return Ok(local);
    }
    let ClaudeForkRequest { session_id, cwd, .. } = input;
    let read = |session_id: &str| history.read_messages(ClaudeHistoryReadInput { session_id: session_id.to_owned(), cwd: Some(cwd.clone()) });
    let all = read(session_id).await?;
    let messages = visible_messages(&all, input.resume_session_at.as_deref())?;
    let Some(last) = messages.last() else {
        return Err(Error::new(CLAUDE_FORK_EMPTY_HISTORY));
    };
    let plan = match &input.first_removed_turn_id {
        None => None,
        Some(first_removed_turn_id) => Some(plan_claude_rollback_by_id(PlanClaudeRollbackByIdInput {
            messages,
            boundaries: &input.boundaries,
            first_removed_turn_id,
            preserved_uuids: input.preserved_uuids.as_deref(),
        })?),
    };
    let dropped_turn_ids = plan.iter().flat_map(|plan| &plan.dropped).map(|boundary| boundary.turn_id.clone()).collect();
    let up_to_message_id = match &plan {
        None => Some(last.uuid.clone()),
        Some(plan) => plan.rollback_at.clone(),
    };
    let Some(up_to_message_id) = up_to_message_id else {
        return Ok(ClaudeForkResult { session_id: None, retained: vec![], dropped_turn_ids });
    };

    let fork = history.fork(ClaudeHistoryForkInput { session_id: session_id.clone(), up_to_message_id, cwd: Some(cwd.clone()) }).await?;
    let first_removed = plan.as_ref().map_or(messages.len(), |plan| plan.first_removed);
    let retained = plan.map(|plan| plan.retained).unwrap_or_default();
    let uuids: Vec<_> = retained.iter().map(|boundary| Some(boundary.uuid.clone())).collect();
    let fork_messages = read(&fork.session_id).await?;
    let Some(remapped) = remap_claude_fork_turn_boundaries(messages, &fork_messages, first_removed, &uuids) else {
        return Err(Error::new(ROLLBACK_FORK_MISALIGNED));
    };
    Ok(ClaudeForkResult {
        session_id: Some(fork.session_id),
        retained: retained.into_iter().zip(remapped).map(|(boundary, uuid)| ClaudeTurnBoundary { turn_id: boundary.turn_id, uuid }).collect(),
        dropped_turn_ids,
    })
}

#[cfg(test)]
#[path = "fork_test.rs"]
mod fork_test;
