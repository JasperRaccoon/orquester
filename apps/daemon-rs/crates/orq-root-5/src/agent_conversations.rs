//! Port of apps/daemon/src/agent-conversations.ts
//!
//! Past Claude, Codex and Grok conversations, scoped to one project. Each CLI keeps its own history in its own home dir and format, so
//! there is one lister per agent and a common [`AgentConversationSummary`] out. Everything here reads OTHER tools' private files: every
//! lister is best-effort, so a missing dir, a half-written JSON line or a permission error can only shrink the result, never fail the
//! request.
use indexmap::IndexSet;
use orq_api_5::api_pkg::AgentConversationSummary;

/// Max chars (code points) of any title or preview we hand back.
const MAX_TITLE: usize = 80;
/// Lines of a claude transcript scanned for a title before giving up.
const CLAUDE_TITLE_LINES: usize = 40;
/// Transcripts opened per agent, newest first. Bounds a long-lived host.
const CLAUDE_MAX_FILES: usize = 500;
/// Longest transcript dir name the claude CLI writes verbatim; a longer one is cut to this and suffixed "-<hash of the path>".
const CLAUDE_DIR_NAME_MAX: usize = 200;
/// Codex organizes transcripts by DATE, not project, so listing one project means opening every file's first line: bounded to the most
/// recent N files (newest date dirs first).
const CODEX_MAX_FILES: usize = 500;
/// Lines of a matched codex transcript scanned for the first human message.
const CODEX_TITLE_LINES: usize = 400;
/// Session dirs read per grok project dir, newest first.
const GROK_MAX_SESSIONS: usize = 500;
/// Files opened at once while scanning transcripts.
const READ_CONCURRENCY: usize = 16;

/// [`list_agent_conversations`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentConversationOptions {
    /// `<appdir>/daemon`. Supplying it lets the scan see MANAGED agent homes as well as the daemon's own HOME.
    pub daemon_dir: Option<String>,
    /// The managed account ids the daemon has registered. When given, only their homes are scanned: a home left behind by a deleted
    /// account (a CLI still running under it re-creates the path) is not an account, and a resume offered under it would name an id the
    /// daemon cannot launch.
    pub account_ids: Option<IndexSet<String>>,
}

/// Every agent's conversations for `project_path` (an absolute path), newest first. Listers run concurrently; a failing one contributes
/// nothing.
pub async fn list_agent_conversations(project_path: &str, opts: AgentConversationOptions) -> Vec<AgentConversationSummary> {
    todo!()
}
