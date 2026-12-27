//! Copies of a session with ids of their own.
use super::{SessionKey, SessionStore, disk, is_transcript, is_uuid, telemetry_safe, title};
use indexmap::IndexMap;
use rt::crypto::random_uuid;
use rt::json::{self, Map, Value};
use rt::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::rc::Rc;

/// Options of [`fork_session`].
#[derive(Clone, Default)]
pub struct ForkSessionOptions {
    /// The project to find the session in, or in one of its git worktrees; every project without it.
    pub dir: Option<String>,
    /// The last message copied, by its `uuid`; all of them without it. It cuts in file order, not along the conversation.
    pub up_to_message_id: Option<String>,
    /// Otherwise the session's own title and ` (fork)`.
    pub title: Option<String>,
    /// Reads from here and writes there, instead of the disk.
    pub session_store: Option<Rc<dyn SessionStore>>,
}
/// What [`fork_session`] gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionResult {
    /// The new session, to resume.
    pub session_id: String,
}

/// Copies a session into a new one. Every message gets another `uuid`, its `parentUuid` with it, and `forkedFrom` says what it
/// is a copy of; `compactMetadata` still names the messages of the original.
pub async fn fork_session(session_id: &str, options: ForkSessionOptions) -> Result<ForkSessionResult> {
    let not_found = || Err(Error::new(format!("Session {session_id} not found")));
    if let Some(store) = &options.session_store {
        if !is_uuid(session_id) {
            return Err(telemetry_safe(format!("Invalid sessionId: {session_id}"), "forkSession: invalid sessionId (must be a UUID)"));
        }
        let key = SessionKey { project_key: disk::key_of(options.dir.as_deref()).await, session_id: session_id.into(), subpath: None };
        let entries = store.load(&key).await?.unwrap_or_default();
        if entries.is_empty() {
            return not_found();
        }
        let (id, copy) = copy(&entries, session_id, &options, || title::of_entries(&entries))?;
        store.append(&SessionKey { session_id: id.clone(), ..key }, copy).await?;
        return Ok(ForkSessionResult { session_id: id });
    }
    if !is_uuid(session_id) {
        return Err(telemetry_safe(format!("Invalid sessionId: {session_id}"), "forkSession: invalid sessionId (not a UUID)"));
    }
    let dir = options.dir.as_deref().filter(|d| !d.is_empty());
    let Some(found) = disk::find(session_id, dir).await else {
        return match dir {
            Some(dir) => Err(Error::new(format!("Session {session_id} not found in project directory for {dir}"))),
            None => not_found(),
        };
    };
    let bytes = rt::fs::read_file(&found.path()).await?;
    let (id, copy) = copy(&disk::parse(&String::from_utf8_lossy(&bytes)), session_id, &options, || {
        let (head, tail) = disk::ends(&bytes);
        title::of_file(&head, &tail)
    })?;
    let text: String = copy.iter().map(|e| json::stringify(e) + "\n").collect();
    let private = rt::fs::WriteFileOptions::new().flag("wx").mode(0o600);
    rt::fs::write_file_with(&rt::path::join(&[&found.dir, &format!("{id}.jsonl")]), text, private).await?;
    Ok(ForkSessionResult { session_id: id })
}

fn copy(entries: &[Value], session_id: &str, options: &ForkSessionOptions, title: impl Fn() -> Option<String>) -> Result<(String, Vec<Value>)> {
    let nothing = || Error::new(format!("Session {session_id} has no messages to fork"));
    let mut messages: Vec<&Value> = entries.iter().filter(|e| is_transcript(e) && !json::truthy(&e["isSidechain"])).collect();
    if messages.is_empty() {
        return Err(nothing());
    }
    if let Some(last) = options.up_to_message_id.as_deref().filter(|id| !id.is_empty()) {
        let Some(at) = messages.iter().position(|e| e["uuid"] == last) else {
            return Err(telemetry_safe(format!("Message {last} not found in session {session_id}"), "forkSession: upToMessageId not found in session"));
        };
        messages.truncate(at + 1);
    }
    let mut copies: IndexMap<&str, (String, &Value)> = IndexMap::new();
    for e in &messages {
        copies.insert(e["uuid"].as_str().unwrap_or_default(), (random_uuid(), e));
    }
    messages.retain(|e| e["type"] != "progress");
    if messages.is_empty() {
        return Err(nothing());
    }
    let (id, now) = (random_uuid(), rt::date::now_iso());
    let mut lines: Vec<Value> = vec![];
    for (i, original) in messages.iter().enumerate() {
        let Value::Object(fields) = original else { continue };
        let mut e: Map<String, Value> = fields.clone();
        let new_id = |id: &str| copies.get(id).map(|(new, _)| new.as_str());
        e.insert("uuid".into(), original["uuid"].as_str().and_then(new_id).into());
        // Progress is not copied: its children hang from what it hung from.
        let mut parent = original["parentUuid"].as_str();
        let mut seen = 0;
        while let Some((_, above)) = parent.and_then(|p| copies.get(p))
            && above["type"] == "progress"
            && seen <= copies.len()
        {
            parent = above["parentUuid"].as_str();
            seen += 1;
        }
        e.insert("parentUuid".into(), parent.and_then(new_id).into());
        if let Some(logical) = original.get("logicalParentUuid") {
            e.insert("logicalParentUuid".into(), logical.as_str().and_then(new_id).into());
        }
        e.insert("sessionId".into(), id.as_str().into());
        // On resume the CLI goes on from the latest one.
        if i == messages.len() - 1 {
            e.insert("timestamp".into(), now.as_str().into());
        }
        e.insert("isSidechain".into(), false.into());
        e.insert("forkedFrom".into(), json!({ "sessionId": session_id, "messageUuid": original["uuid"] }));
        for key in ["teamName", "agentName", "slug", "sourceToolAssistantUUID"] {
            json::delete(&mut e, key);
        }
        lines.push(e.into());
    }
    let replaced: Vec<&Value> = entries.iter().filter(|e| e["type"] == "content-replacement" && e["sessionId"] == session_id).filter_map(|e| e["replacements"].as_array()).flatten().collect();
    if !replaced.is_empty() {
        lines.push(json!({ "type": "content-replacement", "sessionId": id, "replacements": replaced, "uuid": random_uuid(), "timestamp": now }));
    }
    let given = options.title.as_deref().map(rt::str16::trim).filter(|t| !t.is_empty()).map(String::from);
    let title = given.unwrap_or_else(|| format!("{} (fork)", title().unwrap_or_else(|| "Forked session".into())));
    lines.push(json!({ "type": "custom-title", "sessionId": id, "customTitle": title, "uuid": random_uuid(), "timestamp": now }));
    Ok((id, lines))
}
