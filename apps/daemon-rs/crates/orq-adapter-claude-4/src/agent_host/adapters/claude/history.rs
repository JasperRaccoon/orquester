//! Port of apps/daemon/src/agent-host/adapters/claude/history.ts
//!
//! Claude adapter: reading and forking native history (spec §4.5).
//!
//! `get_session_messages` / `fork_session` read the process env for `CLAUDE_CONFIG_DIR`, so they are run **in a child process**
//! (`history_worker.rs`) whenever the thread's account home differs from the host's own; otherwise one thread's rollback would read another
//! account's transcripts. Forks always run in the worker: the SDK parses and rewrites even very large transcripts.
//!
//! Every wait on that child has a deadline (§3.1); an expired one kills it.
use super::config_dir::claude_config_dir;
use super::deps::ClaudeSpawnFn;
use super::fork::{ClaudeForkRequest, ClaudeForkResult};
use super::goal_transcript::{LocateClaudeTranscriptInput, locate_claude_transcript};
use super::history_worker::CLAUDE_HISTORY_WORKER_COMMAND;
use super::rollback::ClaudeHistoryMessage;
use async_trait::async_trait;
use claude_sdk::{GetSessionMessagesOptions, get_session_messages};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::json::{self, Value};
use rt::stream::Readable;
use rt::{Deferred, Env, Error, Promise, Result, path, str16};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// What [`ClaudeHistoryReader::fork`] gives: the new session's id.
pub use claude_sdk::ForkSessionResult;

/// A bounded window for one history read or fork.
const HISTORY_DEADLINE_MS: i64 = 30_000;

/// [`ClaudeHistoryReader::read_messages`]'s argument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeHistoryReadInput {
    pub session_id: String,
    pub cwd: Option<String>,
}

/// [`ClaudeHistoryReader::fork`]'s argument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeHistoryForkInput {
    pub session_id: String,
    /// The last message the fork keeps.
    pub up_to_message_id: String,
    pub cwd: Option<String>,
}

/// The native history of one account: [`create_claude_history_reader`]'s, the worker's own, or a test's.
#[async_trait(?Send)]
pub trait ClaudeHistoryReader {
    /// One local worker can do the whole operation on one snapshot. `None` when this reader cannot (no transcript found, or it has no such
    /// operation: the default): the caller then reads, plans and forks itself.
    async fn fork_at_turn(&self, _input: &ClaudeForkRequest) -> Result<Option<ClaudeForkResult>> {
        Ok(None)
    }
    /// The conversation in order, system rows included; empty when there is no such session.
    async fn read_messages(&self, input: ClaudeHistoryReadInput) -> Result<Vec<ClaudeHistoryMessage>>;
    /// Copies the session up to a message into a new one.
    async fn fork(&self, input: ClaudeHistoryForkInput) -> Result<ForkSessionResult>;
}

/// [`create_claude_history_reader`]'s argument.
#[derive(Clone)]
pub struct ClaudeHistoryReaderOptions {
    /// The complete child env; carries this thread's `CLAUDE_CONFIG_DIR`.
    pub env: Env,
    /// Where a spawned worker runs.
    pub cwd: String,
    /// The process env's `CLAUDE_CONFIG_DIR` at host start, to decide in-process vs child.
    pub host_config_dir: Option<String>,
    /// Overridden in tests; `spawn_provider_child` when `None`.
    pub spawn: Option<ClaudeSpawnFn>,
    /// The binary that runs the worker ([`super::deps::ClaudeAdapterDeps::node_path`]); this one when `None`.
    pub node_path: Option<String>,
}

/// The reader of one account's transcripts.
pub fn create_claude_history_reader(options: ClaudeHistoryReaderOptions) -> Rc<dyn ClaudeHistoryReader> {
    Rc::new(WorkerHistoryReader {
        in_process: options.env.get("CLAUDE_CONFIG_DIR") == options.host_config_dir.as_ref(),
        spawn: options.spawn.unwrap_or_else(|| Rc::new(spawn_provider_child)),
        node_path: options.node_path.unwrap_or_else(rt::process::exec_path),
        env: options.env,
        cwd: options.cwd,
    })
}

/// All of `stream` as text, settled at its end or its error with what there was.
fn collect(stream: &Readable) -> Promise<String> {
    let done: Deferred<String> = Deferred::new();
    let text = Rc::new(RefCell::new(String::new()));
    let all = text.clone();
    stream.on_text(move |chunk| all.borrow_mut().push_str(chunk));
    let (ended, all) = (done.clone(), text.clone());
    stream.on_end(move || {
        ended.resolve(all.take());
    });
    let failed = done.clone();
    stream.on_error(move |_| {
        failed.resolve(text.take());
    });
    done.promise()
}

/// A worker payload that does not parse is a **named** refusal, never a raw `SyntaxError`: a truncated or empty stdout is exactly what a
/// crashed or killed worker produces, and "Unexpected end of JSON input" tells the user nothing about their rewind.
fn parse_worker_payload(raw: &str, what: &str) -> Result<Value> {
    if str16::trim(raw).is_empty() {
        return Err(Error::new(format!("Could not {what}: the history worker produced no output.")));
    }
    json::parse(raw)
        .map_err(|_| Error::new(format!("Could not {what}: the history worker's output was incomplete ({} bytes).", str16::len(raw))))
}

struct WorkerHistoryReader {
    env: Env,
    cwd: String,
    in_process: bool,
    spawn: ClaudeSpawnFn,
    node_path: String,
}

impl WorkerHistoryReader {
    async fn run_worker(&self, method: &str, session_id: &str, args: Value, request: Option<&ClaudeForkRequest>) -> Result<String> {
        // TS's `ELECTRON_RUN_AS_NODE` has no meaning for this binary.
        let child = (self.spawn)(SpawnProviderChildOptions {
            command: self.node_path.clone(),
            args: vec![CLAUDE_HISTORY_WORKER_COMMAND.to_owned(), method.to_owned(), session_id.to_owned(), json::stringify(&args)],
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            kill_grace_ms: None,
        })?;
        let stdout = collect(&child.stdout);
        let stderr = collect(&child.stderr);
        if let Some(request) = request {
            // The boundary pairs of a long thread can exceed the OS argv limit.
            child.stdin.on_error(|_| {}); // an early exit is reported below
            child.stdin.end_with(json::stringify(request));
        }
        let exited = child.exited.clone();
        let deadline = DeadlineOptions::new(format!("claude/history/{method}"), HISTORY_DEADLINE_MS).on_timeout(move || child.kill().detach());
        let (reason, out, err) = with_deadline(async move { Ok((exited.await, stdout.await, stderr.await)) }, deadline).await?;
        if reason.code() != Some(0) {
            let err = str16::trim(&err);
            return Err(Error::new(if err.is_empty() { "Claude history command failed." } else { err }));
        }
        Ok(out)
    }

    async fn project_dir_for(&self, session_id: &str, cwd: &str) -> Option<String> {
        let input = LocateClaudeTranscriptInput { config_dir: claude_config_dir(&self.env), cwd: cwd.to_owned(), session_id: session_id.to_owned() };
        locate_claude_transcript(&input).await.map(|file| path::dirname(&file))
    }
}

/// Whether a worker's answer to `input` is one it can have given.
fn is_valid_fork(result: &Value, input: &ClaudeForkRequest) -> bool {
    let filled = |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|text| !text.is_empty());
    let (Some(retained), Some(dropped)) = (json::get_array(result, &["retained"]), json::get_array(result, &["droppedTurnIds"])) else {
        return false;
    };
    let session_is_valid = match result.get("sessionId") {
        Some(Value::Null) => input.first_removed_turn_id.is_some() && retained.is_empty(),
        Some(Value::String(session_id)) => !session_id.is_empty() && *session_id != input.session_id,
        _ => false,
    };
    retained.iter().all(|pair| filled(pair.get("turnId")) && filled(pair.get("uuid")))
        && dropped.iter().all(|id| filled(Some(id)))
        && dropped.first().and_then(Value::as_str) == input.first_removed_turn_id.as_deref()
        && session_is_valid
}

#[async_trait(?Send)]
impl ClaudeHistoryReader for WorkerHistoryReader {
    async fn fork_at_turn(&self, input: &ClaudeForkRequest) -> Result<Option<ClaudeForkResult>> {
        let Some(project_dir) = self.project_dir_for(&input.session_id, &input.cwd).await else { return Ok(None) };
        let args = json!({ "projectDir": project_dir, "dir": input.cwd });
        let raw = self.run_worker("forkAtTurn", &input.session_id, args, Some(input)).await?;
        let result = parse_worker_payload(&raw, "fork the Claude conversation")?;
        if !is_valid_fork(&result, input) {
            return Err(Error::new("Claude returned an invalid fork result."));
        }
        json::from_value(result).map(Some)
    }

    async fn read_messages(&self, ClaudeHistoryReadInput { session_id, cwd }: ClaudeHistoryReadInput) -> Result<Vec<ClaudeHistoryMessage>> {
        if self.in_process {
            let options = GetSessionMessagesOptions { dir: cwd, include_system_messages: true, ..Default::default() };
            let read = async move { get_session_messages(&session_id, options).await };
            let messages = with_deadline(read, DeadlineOptions::new("claude/history/getSessionMessages", HISTORY_DEADLINE_MS)).await?;
            return json::from_value(json::to_value(&messages));
        }
        let mut args = json::Map::new();
        if let Some(cwd) = cwd {
            args.insert("dir".into(), cwd.into());
        }
        args.insert("includeSystemMessages".into(), true.into());
        let raw = self.run_worker("getSessionMessages", &session_id, args.into(), None).await?;
        let parsed = parse_worker_payload(&raw, "read the Claude conversation history")?;
        if parsed.is_array() { json::from_value(parsed) } else { Ok(vec![]) }
    }

    async fn fork(&self, input: ClaudeHistoryForkInput) -> Result<ForkSessionResult> {
        let ClaudeHistoryForkInput { session_id, up_to_message_id, cwd } = input;
        let dir = cwd.unwrap_or_else(|| self.cwd.clone());
        let project_dir = self.project_dir_for(&session_id, &dir).await;
        let mut args = json::Map::from_iter([("dir".to_owned(), dir.into())]);
        if let Some(project_dir) = project_dir {
            args.insert("projectDir".into(), project_dir.into());
        }
        args.insert("upToMessageId".into(), up_to_message_id.into());
        let raw = self.run_worker("forkSession", &session_id, args.into(), None).await?;
        let parsed = parse_worker_payload(&raw, "fork the Claude conversation")?;
        match json::get_str(&parsed, &["sessionId"]) {
            Some(forked) if !forked.is_empty() && forked != session_id => Ok(ForkSessionResult { session_id: forked.to_owned() }),
            _ => Err(Error::new("Claude fork did not return a new session id.")),
        }
    }
}
