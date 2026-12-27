//! Port of apps/daemon/src/agent-profile/adapters/claude/claude-json.ts
//!
//! `~/.claude.json` edits under Claude Code's own lock (spec §4.1).
//!
//! `~/.claude.json` is Claude's live state file: every running session rewrites it (startup counters, per-project state, caches). Claude
//! 2.1.280 guards its own writes with `proper-lockfile` on `<file>.lock` (the path as given, not resolved). We take the SAME lock,
//! re-read the file inside it, change only `mcpServers` (every other key is written back exactly as parsed), write it atomically through
//! the infra (mode kept, the file is 0600; backup first, re-parse verified), and release. A read outside the lock is only ever used for
//! display and revision checks.
use super::settings::parse_json_text;
use lockfile::{LockOptions, Retries, RetryOptions, lock};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{BackupStore, ProfileWriteOptions, read_text_if_exists, write_profile_file_verified};
use rt::json::{self, Map, Value};
use std::cell::Cell;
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
    match parse_json_text(text)? {
        Value::Object(doc) => Ok(doc),
        _ => Err(rt::Error::new("the top level is not a JSON object")),
    }
}

/// A copy of `mcpServers`; empty when absent. Fails when it is there but not an object.
pub fn mcp_servers_of(doc: &ClaudeJsonDoc) -> rt::Result<Map<String, Value>> {
    match doc.get("mcpServers") {
        None => Ok(Map::new()),
        Some(Value::Object(servers)) => Ok(servers.clone()),
        Some(_) => Err(rt::Error::new("mcpServers is not an object")),
    }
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
    // The default `on_compromised` throws from a timer: an uncaught exception that would end the daemon. Record it instead (as Claude's
    // own writer logs it) and refuse to write.
    let compromised = Rc::new(Cell::new(false));
    let lost = compromised.clone();
    let lock_options = LockOptions { lockfile_path: Some(format!("{path}.lock")), ..claude_json_lock_options() }
        .merge(options.lock_options.clone().unwrap_or_default())
        .merge(LockOptions { on_compromised: Some(Rc::new(move |_| lost.set(true))), ..Default::default() });
    let release = lock(path, lock_options).await.map_err(|error| {
        if error.code() == Some("ELOCKED") {
            profile_errors::conflict_with(format!("{path} stayed locked by a running Claude session. Try again in a moment.")).into()
        } else {
            error
        }
    })?;
    let updated = update_locked(path, mutate, &options, &compromised).await;
    let _ = release.release().await;
    updated
}

/// The part of [`update_claude_json_mcp_servers`] that runs inside the lock.
async fn update_locked<T>(
    path: &str,
    mutate: impl FnOnce(&mut Map<String, Value>) -> rt::Result<T>,
    options: &ClaudeJsonUpdateOptions,
    compromised: &Cell<bool>,
) -> rt::Result<T> {
    let text = read_text_if_exists(path).await?;
    let parsed = text.as_deref().map_or_else(|| Ok(ClaudeJsonDoc::new()), parse_claude_json).and_then(|doc| Ok((mcp_servers_of(&doc)?, doc)));
    let (mut servers, mut doc) = parsed.map_err(|error| profile_errors::unreadable(path, error.message()))?;
    let before = json::stringify(&servers);
    let result = mutate(&mut servers)?;
    if json::stringify(&servers) == before {
        return Ok(result);
    }
    if compromised.get() {
        let message = format!("{path}'s lock was taken over by another process; nothing was written. Try again.");
        return Err(profile_errors::conflict_with(message).into());
    }
    // Replace the one key in place: every other key, and their order, stays as parsed.
    doc.insert("mcpServers".to_owned(), servers.into());
    let trailing_newline = if text.is_none_or(|text| text.ends_with('\n')) { "\n" } else { "" };
    let write = ProfileWriteOptions::new(options.backups.clone(), options.agent.clone())
        .with_default_mode(0o600)
        .verified(|written| mcp_servers_of(&parse_claude_json(written)?).map(drop));
    write_profile_file_verified(path, format!("{}{trailing_newline}", json::stringify_pretty(&doc, 2)), &write).await?;
    Ok(result)
}

#[cfg(test)]
#[path = "claude_json_test.rs"]
mod claude_json_test;
