//! The transcripts Claude Code keeps on disk or in a [`SessionStore`]: reading, forking and importing them.
//!
//! The functions look under `CLAUDE_CONFIG_DIR` of `rt::env` (this thread's), or `~/.claude`. Another account's transcripts
//! are read as in TS, away from this thread's environment: on a thread of their own, after `rt::env::set`.
mod chain;
mod disk;
mod fork;
mod title;

pub use fork::{ForkSessionOptions, ForkSessionResult, fork_session};

use async_trait::async_trait;
use rt::json::{self, Value};
use rt::{Error, Result};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// Which transcript of a store: a session's own, or a subagent's when there is a `subpath`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionKey {
    /// The project's directory name (see [`project_key`]).
    pub project_key: String,
    pub session_id: String,
    /// `subagents/agent-<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
}
/// One line of a transcript, as it is.
pub type SessionStoreEntry = Value;

/// Where transcripts are kept instead of the disk.
#[async_trait(?Send)]
pub trait SessionStore {
    /// Adds entries at the end of a transcript.
    async fn append(&self, key: &SessionKey, entries: Vec<SessionStoreEntry>) -> Result<()>;
    /// A whole transcript; `None` for one never written.
    async fn load(&self, key: &SessionKey) -> Result<Option<Vec<SessionStoreEntry>>>;
}

/// A message of a past session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionMessage {
    /// `user`, `assistant` or `system`.
    #[serde(rename = "type")]
    pub type_: String,
    pub uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub session_id: Option<Value>,
    /// The API message, as it was recorded. System messages have none.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub message: Option<Value>,
    /// Always null here.
    pub parent_tool_use_id: Option<String>,
    /// Always null here.
    pub parent_agent_id: Option<String>,
    /// Present, and true, on the summary a compaction left.
    #[serde(rename = "isCompactSummary", default, skip_serializing_if = "Option::is_none")]
    pub is_compact_summary: Option<bool>,
    /// Goes with `is_compact_summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_meta: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub timestamp: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Value>,
}
/// A null that is there is `Some(null)`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// Options of [`get_session_messages`].
#[derive(Clone, Default)]
pub struct GetSessionMessagesOptions {
    /// The project to find the session in, or in one of its git worktrees; every project without it.
    pub dir: Option<String>,
    /// At most so many messages; 0 is no limit.
    pub limit: Option<i64>,
    /// Leaves out so many from the start.
    pub offset: Option<i64>,
    /// System messages too, compact boundaries among them.
    pub include_system_messages: bool,
    /// Reads from here instead of the disk.
    pub session_store: Option<Rc<dyn SessionStore>>,
}
/// The conversation of a session in order, along its last branch, as the user saw it. Empty when there is no such session or
/// the id is no uuid.
pub async fn get_session_messages(session_id: &str, options: GetSessionMessagesOptions) -> Result<Vec<SessionMessage>> {
    if !is_uuid(session_id) {
        return Ok(vec![]);
    }
    let entries = match &options.session_store {
        Some(store) => {
            let key = SessionKey { project_key: disk::key_of(options.dir.as_deref()).await, session_id: session_id.into(), subpath: None };
            store.load(&key).await?.unwrap_or_default()
        }
        None => match disk::read(session_id, options.dir.as_deref()).await {
            Some(text) => disk::parse(disk::after_compaction(&text)),
            None => return Ok(vec![]),
        },
    };
    let messages = chain::messages(entries.into_iter().filter(is_transcript).collect(), options.include_system_messages)?;
    let (limit, offset) = (options.limit.unwrap_or(0), options.offset.unwrap_or(0));
    Ok(match (limit > 0, offset > 0) {
        (true, _) => slice(messages, offset, offset.saturating_add(limit)),
        (false, true) => slice(messages, offset, i64::MAX),
        (false, false) => messages,
    })
}
/// `list.slice(start, end)`.
fn slice<T>(list: Vec<T>, start: i64, end: i64) -> Vec<T> {
    let at = |i: i64| usize::try_from(if i < 0 { i.saturating_add(list.len() as i64) } else { i }).unwrap_or(0);
    let (start, end) = (at(start), at(end));
    list.into_iter().take(end).skip(start).collect()
}

/// Options of [`import_session_to_store`].
#[derive(Clone, Default)]
pub struct ImportSessionToStoreOptions {
    /// As in [`GetSessionMessagesOptions`]. Names the project in the store too; the working directory does without it.
    pub dir: Option<String>,
    /// The subagents' transcripts too; true when `None`.
    pub include_subagents: Option<bool>,
    /// Entries at most in each `append`; 500 when `None`.
    pub batch_size: Option<i64>,
}
const BATCH_ENTRIES: usize = 500;
const BATCH_UNITS: usize = 1 << 20;

/// Appends a session of the disk to a store, in order, in batches of at most a megabyte. Lines that are no JSON are left out.
pub async fn import_session_to_store(session_id: &str, store: Rc<dyn SessionStore>, options: ImportSessionToStoreOptions) -> Result<()> {
    if !is_uuid(session_id) {
        return Err(telemetry_safe(format!("Invalid sessionId: {session_id}"), "importSessionToStore: invalid sessionId (must be a UUID)"));
    }
    let Some(found) = disk::find(session_id, options.dir.as_deref()).await else {
        return Err(Error::new(format!("Session {session_id} not found")));
    };
    let batch = options.batch_size.and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0).unwrap_or(BATCH_ENTRIES);
    let key = SessionKey { project_key: disk::key_of(options.dir.as_deref()).await, session_id: session_id.into(), subpath: None };
    append_file(&found.path(), &key, &*store, batch).await?;
    if options.include_subagents == Some(false) {
        return Ok(());
    }
    let base = rt::path::join(&[&found.dir, session_id]);
    for path in disk::transcripts_under(&rt::path::join(&[&base, "subagents"])).await {
        let name = path.strip_suffix(".jsonl").unwrap_or(&path).to_string();
        let key = SessionKey { subpath: Some(rt::path::relative(&base, &name)), ..key.clone() };
        append_file(&path, &key, &*store, batch).await?;
        let Ok(text) = rt::fs::read_file_to_string(&format!("{name}.meta.json")).await else { continue };
        if let Ok(Value::Object(meta)) = json::parse(&text) {
            let mut entry = json::Map::from_iter([("type".to_string(), Value::from("agent_metadata"))]);
            entry.extend(meta);
            store.append(&key, vec![entry.into()]).await?;
        }
    }
    Ok(())
}
async fn append_file(path: &str, key: &SessionKey, store: &dyn SessionStore, most: usize) -> Result<()> {
    let text = rt::fs::read_file_to_string(path).await?;
    let (mut batch, mut units) = (vec![], 0);
    for line in crate::lines::split(&text) {
        let Ok(entry) = json::parse(line) else { continue };
        batch.push(entry);
        units += rt::str16::len(line);
        if batch.len() >= most || units >= BATCH_UNITS {
            store.append(key, std::mem::take(&mut batch)).await?;
            units = 0;
        }
    }
    match batch.is_empty() {
        true => Ok(()),
        false => store.append(key, batch).await,
    }
}

/// The name of a project's directory under `projects`, and its `projectKey` in a store: `path` with every character but
/// letters and digits as a dash, cut at 200 with a hash after them.
pub fn project_key(path: &str) -> String {
    disk::sanitize(path)
}

fn is_uuid(id: &str) -> bool {
    rt::re!(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$", "i").test(id)
}
/// Whether an entry is part of the conversation's tree.
fn is_transcript(entry: &Value) -> bool {
    matches!(entry["type"].as_str(), Some("user" | "assistant" | "progress" | "system" | "attachment")) && entry["uuid"].is_string()
}
/// An error whose `telemetryMessage` says what happened without anything of the user's.
fn telemetry_safe(message: String, telemetry: &str) -> Error {
    Error::named("TelemetrySafeError", message).with_prop("telemetryMessage", telemetry)
}

#[cfg(test)]
#[path = "sessions_test.rs"]
mod sessions_test;
