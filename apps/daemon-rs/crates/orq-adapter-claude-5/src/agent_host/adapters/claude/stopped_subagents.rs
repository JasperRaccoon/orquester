//! Port of apps/daemon/src/agent-host/adapters/claude/stopped-subagents.ts
//!
//! Claude adapter: the `stoppedByUser` mark a per-task Stop leaves on a subagent (spec
//! `2026-11-14-per-task-stop-and-live-account-switch-design.md` §2).
//!
//! The SDK's `stop_task` control (`ClaudeSession::stop_task`) always stops with source "user", and the CLI then records `stoppedByUser: true`
//! on the task, and on every subagent the stop cascades to, both in its in-memory task registry and in `<CLAUDE_CONFIG_DIR>/projects/<cwd
//! slug>/<session id>/subagents/agent-<id>.meta.json`. While either says so, the main agent's `SendMessage` to that agent is refused ("was
//! stopped and won't be resumed"), and no Orquester surface stops a subagent "for good". So before every CLI start that resumes a session (the
//! process is down then, so the CLI cannot race the edit) that one key is removed from each meta file of the session; the in-memory copy dies
//! with the process (the host restarts the CLI at the next idle send after such a stop, `wants_session_restart`).
//!
//! Only the `stoppedByUser` key goes: every other field and the key order are kept, and the file is rewritten atomically (a temp file renamed
//! over it) with its mode. A file that cannot be read, is not a regular file, or does not hold a JSON object is left untouched and reported. A
//! session with no transcript, or no `subagents` directory, has nothing to clear.
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::LocateClaudeTranscriptInput;

const STOPPED_BY_USER_KEY: &str = "stoppedByUser";
/// The key as it appears in the file: a file without these bytes is never parsed.
const STOPPED_BY_USER_NEEDLE: &str = "\"stoppedByUser\"";
/// A meta file is a few hundred bytes; anything far larger is not one.
const MAX_META_FILE_BYTES: i64 = 256 * 1024;

/// What could not be checked or rewritten, left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentMarkerProblem {
    pub path: String,
    pub reason: String,
}

/// What [`clear_subagent_stop_markers`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentMarkerClear {
    /// The meta files the mark was removed from (file names).
    pub cleared: Vec<String>,
    pub problems: Vec<SubagentMarkerProblem>,
}

/// Remove `stoppedByUser` from every subagent meta file of `input.session_id`. Never fails.
pub async fn clear_subagent_stop_markers(input: &LocateClaudeTranscriptInput) -> SubagentMarkerClear {
    todo!()
}
