//! Port of apps/daemon/src/agent-host/adapters/claude/history-worker.mjs
//!
//! Claude adapter: the native-history worker (spec §4.5 "Rollback").
//!
//! The SDK's history helpers (`get_session_messages`, `fork_session`) read the process env for `CLAUDE_CONFIG_DIR`. The agent host serves
//! several accounts at once, so changing its own environment to read one thread's history would move every other thread's too. This is
//! therefore run as a **child process** with that one account's env.
//!
//! Usage: `<orquester-daemon> claude-history-worker <method> <sessionId> <jsonArgs>`. The `forkAtTurn` method also reads its boundary pairs as
//! JSON on stdin. Prints the JSON result on stdout. Failures exit non-zero with a message on stderr.

use super::fork::{ClaudeForkRequest, ClaudeForkResult, fork_claude_at_turn};
use super::history::{ClaudeHistoryForkInput, ClaudeHistoryReadInput, ClaudeHistoryReader};
use super::rollback::ClaudeHistoryMessage;
use async_trait::async_trait;
use claude_sdk::{
    ForkSessionOptions, ForkSessionResult, GetSessionMessagesOptions, ImportSessionToStoreOptions, SessionKey, SessionStore, SessionStoreEntry,
    fork_session, get_session_messages, import_session_to_store,
};
use indexmap::IndexMap;
use rt::json::{self, Value};
use rt::stream::io_error;
use rt::{Error, Result, fs, path};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// The `orquester-daemon` subcommand that runs [`run_claude_history_worker`].
pub const CLAUDE_HISTORY_WORKER_COMMAND: &str = "claude-history-worker";

/// The worker's `main`. `args` are those after the subcommand: `<getSessionMessages|forkSession|forkAtTurn> <sessionId> [json]`. Resolves to
/// the exit code once its output is flushed.
pub async fn run_claude_history_worker(args: &[String]) -> i32 {
    match run(args).await {
        Ok(()) => 0,
        Err(error) => {
            rt::process::stderr_write(error.message());
            1
        }
    }
}

async fn run(args: &[String]) -> Result<()> {
    let (Some(method), Some(session_id)) = (args.first(), args.get(1)) else {
        return Err(Error::new("usage: history-worker <getSessionMessages|forkSession|forkAtTurn> <sessionId> [json]"));
    };
    let options = match args.get(2) {
        None => Value::Null,
        Some(raw) => json::parse(raw)?,
    };
    match method.as_str() {
        "getSessionMessages" => {
            let read = GetSessionMessagesOptions {
                dir: json::get_str(&options, &["dir"]).map(str::to_owned),
                limit: json::get_int(&options, &["limit"]),
                offset: json::get_int(&options, &["offset"]),
                include_system_messages: json::truthy_opt(options.get("includeSystemMessages")),
                session_store: None,
            };
            write_all(json::stringify(&get_session_messages(session_id, read).await?)).await
        }
        "forkSession" | "forkAtTurn" => {
            let request = if method == "forkAtTurn" { Some(json::parse_as::<ClaudeForkRequest>(&read_stdin().await?)?) } else { None };
            write_all(fork_history(session_id, &options, request.as_ref()).await?).await
        }
        _ => Err(Error::new(format!("unknown history method '{method}'"))),
    }
}

/// `get_session_messages` displays a preserved segment AFTER its summary, but `fork_session` cuts in file order. At the end of that segment the
/// summary must be included too, or Claude reopens the pre-compaction conversation.
fn fork_point(entries: &[Value], uuid: Option<&str>) -> Option<String> {
    let same = |value: Option<&Value>| match (value, uuid) {
        (Some(value), Some(uuid)) => value == uuid,
        (value, uuid) => value.is_none() && uuid.is_none(),
    };
    let anchor = |kept: Option<&Value>| kept.and_then(|kept| json::get_str(kept, &["anchorUuid"])).or(uuid).map(str::to_owned);
    for row in entries.iter().rev() {
        if same(row.get("uuid")) {
            break;
        }
        if !is_compact_boundary(row) {
            continue;
        }
        let messages = json::get(row, &["compactMetadata", "preservedMessages"]);
        let segment = json::get(row, &["compactMetadata", "preservedSegment"]);
        if let Some(uuids) = messages.and_then(|messages| json::get_array(messages, &["uuids"]))
            && same(uuids.last())
        {
            return anchor(messages);
        }
        if same(segment.and_then(|segment| segment.get("tailUuid"))) {
            return anchor(segment);
        }
    }
    uuid.map(str::to_owned)
}

fn is_compact_boundary(row: &Value) -> bool {
    json::get_str(row, &["type"]) == Some("system") && json::get_str(row, &["subtype"]) == Some("compact_boundary")
}

/// SDK 0.3.278 remaps `parentUuid` in a fork but leaves `compactMetadata` pointing into the parent. Both Claude and `get_session_messages` then
/// lose the preserved segment. Use the SDK's own old → new pairs, including for the summary anchor, which comes AFTER its boundary. Only touch
/// the new fork's links.
fn remap_compactions(entries: &mut [Value], source_id: &str) {
    if !entries.iter().any(is_compact_boundary) {
        return;
    }
    let mut ids: HashMap<String, Value> = HashMap::new();
    for row in entries.iter() {
        if json::get_str(row, &["forkedFrom", "sessionId"]) == Some(source_id)
            && let Some(original) = json::get_str(row, &["forkedFrom", "messageUuid"])
            && let Some(copy) = row.get("uuid").filter(|uuid| !uuid.is_null())
        {
            ids.insert(original.to_owned(), copy.clone());
        }
    }
    let remap = |id: Option<&mut Value>| {
        if let Some(id) = id
            && let Some(copy) = id.as_str().and_then(|id| ids.get(id))
        {
            *id = copy.clone();
        }
    };
    for row in entries.iter_mut().filter(|row| is_compact_boundary(row)) {
        let Some(metadata) = row.get_mut("compactMetadata") else { continue };
        if let Some(messages) = metadata.get_mut("preservedMessages")
            && messages.get("uuids").is_some_and(Value::is_array)
        {
            remap(messages.get_mut("anchorUuid"));
            for id in messages.get_mut("uuids").and_then(Value::as_array_mut).into_iter().flatten() {
                remap(Some(id));
            }
        }
        if let Some(segment) = metadata.get_mut("preservedSegment") {
            for key in ["anchorUuid", "headUuid", "tailUuid"] {
                remap(segment.get_mut(key));
            }
        }
    }
}

/// How much of a fork is written at a time.
const WRITE_CHUNK_BYTES: usize = 1024 * 1024;

/// Publish only a complete, verified fork. Keep the parent untouched.
async fn write_fork(file: &str, entries: &[Value]) -> Result<()> {
    let pending = format!("{file}.tmp");
    let handle = fs::open_with_mode(&pending, "wx", 0o600).await?;
    let published = async {
        let mut chunk = String::new();
        for entry in entries {
            chunk.push_str(&json::stringify(entry));
            chunk.push('\n');
            if chunk.len() >= WRITE_CHUNK_BYTES {
                handle.write_file(std::mem::take(&mut chunk)).await?;
            }
        }
        handle.write_file(chunk).await?;
        handle.close().await?;
        fs::rename(&pending, file).await
    }
    .await;
    if published.is_err() {
        let _ = handle.close().await;
        let _ = fs::rm(&pending, fs::RmOptions::FORCE).await;
    }
    published
}

/// The transcripts of one operation, by session id.
#[derive(Default)]
struct Transcripts(RefCell<IndexMap<String, Vec<SessionStoreEntry>>>);

#[async_trait(?Send)]
impl SessionStore for Transcripts {
    async fn load(&self, key: &SessionKey) -> Result<Option<Vec<SessionStoreEntry>>> {
        Ok(self.0.borrow().get(&key.session_id).cloned())
    }
    async fn append(&self, key: &SessionKey, entries: Vec<SessionStoreEntry>) -> Result<()> {
        self.0.borrow_mut().entry(key.session_id.clone()).or_default().extend(entries);
        Ok(())
    }
}

/// The worker's own reader: one session and its forks, all in `transcripts`.
struct SnapshotHistory<'a> {
    session_id: &'a str,
    dir: Option<String>,
    transcripts: Rc<Transcripts>,
}

impl SnapshotHistory<'_> {
    async fn fork_up_to(&self, up_to_message_id: Option<&str>) -> Result<ForkSessionResult> {
        let up_to_message_id = match self.transcripts.0.borrow().get(self.session_id) {
            Some(entries) => fork_point(entries, up_to_message_id),
            None => return Err(Error::type_error("Cannot read properties of undefined (reading 'length')")),
        };
        let options =
            ForkSessionOptions { dir: self.dir.clone(), up_to_message_id, title: None, session_store: Some(self.transcripts.clone()) };
        let result = fork_session(self.session_id, options).await?;
        let mut transcripts = self.transcripts.0.borrow_mut();
        match transcripts.get_mut(&result.session_id) {
            Some(entries) if !entries.is_empty() && result.session_id != self.session_id => remap_compactions(entries, self.session_id),
            _ => return Err(Error::new("Claude returned no fork transcript.")),
        }
        Ok(result)
    }
}

#[async_trait(?Send)]
impl ClaudeHistoryReader for SnapshotHistory<'_> {
    async fn read_messages(&self, input: ClaudeHistoryReadInput) -> Result<Vec<ClaudeHistoryMessage>> {
        let options = GetSessionMessagesOptions {
            dir: self.dir.clone(),
            include_system_messages: true,
            session_store: Some(self.transcripts.clone()),
            ..Default::default()
        };
        json::from_value(json::to_value(&get_session_messages(&input.session_id, options).await?))
    }
    async fn fork(&self, input: ClaudeHistoryForkInput) -> Result<ForkSessionResult> {
        self.fork_up_to(Some(&input.up_to_message_id)).await
    }
}

/// Read one snapshot. The SDK still selects the chain, cuts it and mints every uuid. Its `SessionStore` hook lets us repair the new batch and
/// read the fork back through the same SDK before publishing it. The answer is its JSON.
async fn fork_history(session_id: &str, options: &Value, request: Option<&ClaudeForkRequest>) -> Result<String> {
    let text = |key: &str| json::get_str(options, &[key]).map(str::to_owned);
    let (dir, up_to_message_id) = (text("dir"), text("upToMessageId"));
    let Some(project_dir) = text("projectDir") else {
        let options = ForkSessionOptions { dir, up_to_message_id, title: text("title"), session_store: None };
        return Ok(json::stringify(&fork_session(session_id, options).await?));
    };
    let transcripts = Rc::new(Transcripts::default());
    let import = ImportSessionToStoreOptions { dir: dir.clone(), include_subagents: Some(false), batch_size: None };
    import_session_to_store(session_id, transcripts.clone(), import).await?;
    let history = SnapshotHistory { session_id, dir, transcripts };
    let (forked, answer) = match request {
        None => {
            let result = history.fork_up_to(up_to_message_id.as_deref()).await?;
            let answer = json::stringify(&result);
            (Some(result.session_id), answer)
        }
        Some(request) => {
            let result: ClaudeForkResult = fork_claude_at_turn(&history, request).await?;
            let answer = json::stringify(&result);
            (result.session_id, answer)
        }
    };
    if let Some(forked) = forked {
        let entries = history.transcripts.0.borrow_mut().shift_remove(&forked).unwrap_or_default();
        write_fork(&path::join(&[&project_dir, &format!("{forked}.jsonl")]), &entries).await?;
    }
    Ok(answer)
}

async fn read_stdin() -> Result<String> {
    rt::runtime::blocking(|| {
        let mut bytes = Vec::new();
        std::io::stdin().lock().read_to_end(&mut bytes).map_err(|error| io_error(error, "read"))?;
        Ok(rt::buffer::into_utf8(bytes))
    })
    .await
}

/// The answer, flushed into the pipe before the worker may exit.
async fn write_all(text: String) -> Result<()> {
    rt::runtime::blocking(move || {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()).map_err(|error| io_error(error, "write"))
    })
    .await
}
