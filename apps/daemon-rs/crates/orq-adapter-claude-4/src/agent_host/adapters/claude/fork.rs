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
use super::history::ClaudeHistoryReader;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{ClaudeResumeCursor, ClaudeTurnBoundary};
use rt::Result;
use serde::{Deserialize, Serialize};

/// The refusal of a thread whose transcript is still empty.
pub const CLAUDE_FORK_EMPTY_HISTORY: &str = "Claude has no saved conversation for this thread yet, so there is nothing to fork.";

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
    todo!()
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
    todo!()
}

/// The same cut and validation for a rewind and a child tab. Run beside the transcript when possible
/// ([`ClaudeHistoryReader::fork_at_turn`]), so only the turn ids go through the worker pipe.
pub async fn fork_claude_at_turn(history: &dyn ClaudeHistoryReader, input: &ClaudeForkRequest) -> Result<ClaudeForkResult> {
    todo!()
}
