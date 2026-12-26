//! Port of apps/daemon/src/agent-profile/adapters/claude/claude-json.ts
//!
//! `~/.claude.json` edits under Claude Code's own lock (spec §4.1).
//!
//! `~/.claude.json` is Claude's live state file: every running session rewrites it (startup counters, per-project state, caches). Claude
//! 2.1.280 guards its own writes with `proper-lockfile` on `<file>.lock` (the path as given, not resolved). We take the SAME lock,
//! re-read the file inside it, change only `mcpServers` (every other key is written back exactly as parsed), write it atomically through
//! the infra (mode kept, the file is 0600; backup first, re-parse verified), and release. A read outside the lock is only ever used for
//! display and revision checks.
use lockfile::{LockOptions, Retries, RetryOptions};
use orq_agent_profile_infra_2::agent_profile::infra::BackupStore;
use rt::json::{Map, Value};
use std::rc::Rc;

/// The lock settings Claude's own writers are compatible with (see the module header).
fn claude_json_lock_options() -> LockOptions {
    LockOptions {
        realpath: Some(false),
        retries: Some(Retries::Options(RetryOptions { retries: Some(20), min_timeout: Some(50), max_timeout: Some(500), ..Default::default() })),
        stale: Some(10_000),
        ..Default::default()
    }
}

/// The parsed file, every key and their order included.
pub type ClaudeJsonDoc = Map<String, Value>;

/// Parses the file's text; fails naming the problem (never quoting the file) when it is not a JSON object.
pub fn parse_claude_json(text: &str) -> rt::Result<ClaudeJsonDoc> {
    todo!()
}

/// A copy of `mcpServers`; empty when absent. Fails when it is there but not an object.
pub fn mcp_servers_of(doc: &ClaudeJsonDoc) -> rt::Result<Map<String, Value>> {
    todo!()
}

/// [`update_claude_json_mcp_servers`]'s options.
#[derive(Clone)]
pub struct ClaudeJsonUpdateOptions {
    /// An `Rc<ProfileBackups>`.
    pub backups: Rc<dyn BackupStore>,
    pub agent: String,
    /// Test seam: extra lock options (a custom `fs`, shorter retries), laid over the module's own. Its `on_compromised` is ignored.
    pub lock_options: Option<LockOptions>,
}
impl ClaudeJsonUpdateOptions {
    /// `{ backups, agent }`.
    pub fn new(backups: Rc<dyn BackupStore>, agent: impl Into<String>) -> Self {
        Self { backups, agent: agent.into(), lock_options: None }
    }
}

/// Runs `mutate` on a fresh copy of `mcpServers`, read INSIDE Claude's lock, and writes the file back with only that key replaced.
/// `mutate` may fail (a conflict found on the fresh copy): nothing is written then; nor when it leaves the servers unchanged. Answers
/// whatever `mutate` answered.
///
/// A file that does not parse is refused with 409 `CONFIG_UNREADABLE`; a lock that cannot be taken in ~10 s, or that was taken over
/// before the write (compromised), is a 409 `PROFILE_CONFLICT`.
pub async fn update_claude_json_mcp_servers<T>(
    path: &str,
    mutate: impl FnOnce(&mut Map<String, Value>) -> rt::Result<T>,
    options: ClaudeJsonUpdateOptions,
) -> rt::Result<T> {
    todo!()
}
