//! Port of apps/daemon/src/agent-host/adapters/claude/history.test.ts
//!
//! Managed-account history is read by the shipped worker over a real OS pipe.
use orq_adapter_claude_4::agent_host::adapters::claude::deps::ClaudeSpawnFn;
use orq_adapter_claude_4::agent_host::adapters::claude::fork::{ClaudeForkRequest, fork_claude_at_turn};
use orq_adapter_claude_4::agent_host::adapters::claude::history::{
    ClaudeHistoryForkInput, ClaudeHistoryReadInput, ClaudeHistoryReader, ClaudeHistoryReaderOptions, create_claude_history_reader,
};
use orq_adapter_claude_4::agent_host::adapters::claude::rollback::ClaudeHistoryMessage;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeTurnBoundary;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, spawn_provider_child};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{Env, Error, Regex, Result, fs};
use serde_json::json;
use std::rc::Rc;

const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

struct Account {
    root: TempDir,
}

impl Account {
    fn new() -> Self {
        let account = Self { root: temp_dir("orq-claude-history-") };
        let role = |index: usize| if index.is_multiple_of(2) { "user" } else { "assistant" };
        let records: Vec<Value> = (0..512)
            .map(|index| {
                json!({
                    "type": role(index),
                    "uuid": format!("uuid-{index}"),
                    "parentUuid": index.checked_sub(1).map(|parent| format!("uuid-{parent}")),
                    "sessionId": SESSION_ID,
                    "cwd": account.cwd(),
                    "timestamp": "2026-09-21T12:00:00.000Z",
                    "message": { "role": role(index), "content": "x".repeat(64) }
                })
            })
            .collect();
        account.write_transcript(SESSION_ID, &records);
        account
    }

    fn cwd(&self) -> &str {
        self.root.path()
    }

    /// Claude's native `projects/<encoded cwd>/<session UUID>.jsonl` format.
    fn write_transcript(&self, session_id: &str, rows: &[Value]) -> String {
        let project = rt::re!("[^a-zA-Z0-9]", "g").replace(self.cwd(), "-");
        let text: String = rows.iter().map(|row| json::stringify(row) + "\n").collect();
        self.root.write(&format!("account/projects/{project}/{session_id}.jsonl"), text)
    }

    fn reader_with(&self, spawn: Option<ClaudeSpawnFn>) -> Rc<dyn ClaudeHistoryReader> {
        let env = Env::from_iter([
            ("CLAUDE_CONFIG_DIR".to_owned(), self.root.join("account")),
            ("PATH".to_owned(), rt::env::get("PATH").unwrap_or_else(|| "/usr/bin".into())),
        ]);
        create_claude_history_reader(ClaudeHistoryReaderOptions {
            env,
            cwd: self.cwd().to_owned(),
            host_config_dir: Some(self.root.join("host-account")),
            spawn,
            node_path: Some(env!("CARGO_BIN_EXE_claude_history_worker").to_owned()),
        })
    }

    fn reader(&self) -> Rc<dyn ClaudeHistoryReader> {
        self.reader_with(None)
    }

    /// Fault only the OS process boundary; the reader still consumes a real child pipe.
    fn reader_of_worker_output(&self, output: &str) -> Rc<dyn ClaudeHistoryReader> {
        let script = self.root.write("broken-worker.mjs", format!("process.stdout.write({});\n", json::quote(output)));
        self.reader_with(Some(Rc::new(move |options| {
            spawn_provider_child(SpawnProviderChildOptions { command: rt::process::node_path(), args: vec![script.clone()], ..options })
        })))
    }

    fn request(&self, session_id: &str, first_removed_turn_id: &str, boundaries: &[ClaudeTurnBoundary]) -> ClaudeForkRequest {
        ClaudeForkRequest {
            session_id: session_id.into(),
            cwd: self.cwd().into(),
            first_removed_turn_id: Some(first_removed_turn_id.into()),
            boundaries: boundaries.to_vec(),
            ..Default::default()
        }
    }

    async fn read(&self, history: &Rc<dyn ClaudeHistoryReader>, session_id: &str) -> Vec<ClaudeHistoryMessage> {
        history.read_messages(ClaudeHistoryReadInput { session_id: session_id.into(), cwd: Some(self.cwd().into()) }).await.unwrap()
    }
}

fn bodies(messages: &[ClaudeHistoryMessage]) -> Vec<Option<Value>> {
    messages.iter().map(|message| message.message.clone()).collect()
}

fn operation_failure<T>(result: Result<T>, operation: &Regex) {
    let error: Error = result.err().expect("the operation fails");
    assert_ne!(error.name(), "SyntaxError");
    assert!(operation.test(error.message()), "{}", error.message());
}

/// can rewind an ordinary conversation twice by its original turn ids
#[rt::test]
async fn can_rewind_an_ordinary_conversation_twice_by_its_original_turn_ids() {
    let account = Account::new();
    let history = account.reader();
    let first = fork_claude_at_turn(&*history, &account.request(SESSION_ID, "uuid-6", &[])).await.unwrap();
    let first_id = first.session_id.clone().unwrap();
    let second = fork_claude_at_turn(&*history, &account.request(&first_id, "uuid-2", &first.retained)).await.unwrap();
    let copy = account.read(&history, &second.session_id.unwrap()).await;
    assert_eq!(copy.iter().map(|message| message.r#type.as_str()).collect::<Vec<_>>(), ["user", "assistant"]);
    assert_eq!(second.retained, [ClaudeTurnBoundary { turn_id: "uuid-0".into(), uuid: Some(copy[0].uuid.clone()) }]);
    assert_eq!(second.dropped_turn_ids, ["uuid-2", "uuid-4"]);
}

/// never interprets a missing fork id as a rewind to an empty conversation
#[rt::test]
async fn never_interprets_a_missing_fork_id_as_a_rewind_to_an_empty_conversation() {
    let account = Account::new();
    let history = account.reader_of_worker_output(r#"{"retained":[],"droppedTurnIds":["uuid-2"]}"#);
    let error = fork_claude_at_turn(&*history, &account.request(SESSION_ID, "uuid-2", &[])).await.unwrap_err();
    assert!(error.message().contains("invalid fork"), "{}", error.message());
}

/// keeps the messages Claude linked back into the conversation across a compaction
#[rt::test]
async fn keeps_the_messages_claude_linked_back_across_a_compaction() {
    let account = Account::new();
    let session_id = "22222222-2222-4222-8222-222222222222";
    let row = |role: &str, uuid: &str, parent: Option<&str>| {
        json!({ "type": role, "uuid": uuid, "parentUuid": parent, "message": { "role": role, "content": uuid } })
    };
    let mut summary = row("user", "summary", Some("boundary"));
    summary["isCompactSummary"] = true.into();
    let mut rows = [
        row("user", "old", None),
        row("assistant", "kept", Some("old")),
        json!({
            "type": "system", "subtype": "compact_boundary", "uuid": "boundary", "parentUuid": null,
            "compactMetadata": {
                "preservedMessages": { "anchorUuid": "summary", "uuids": ["kept"] },
                "preservedSegment": { "anchorUuid": "summary", "headUuid": "kept", "tailUuid": "kept" }
            }
        }),
        summary,
        row("user", "first", Some("summary")),
        row("assistant", "reply", Some("first")),
        row("user", "second", Some("reply")),
    ];
    for row in &mut rows {
        row["sessionId"] = session_id.into();
        row["cwd"] = account.cwd().into();
    }
    let file = account.write_transcript(session_id, &rows);
    let source = fs::read_file_to_string(&file).await.unwrap();
    let history = account.reader();
    let messages = account.read(&history, session_id).await;
    let uuids: Vec<_> = messages.iter().map(|message| message.uuid.as_str()).collect();
    assert_eq!(uuids, ["boundary", "summary", "kept", "first", "reply", "second"]);
    let fork = fork_claude_at_turn(&*history, &account.request(session_id, "second", &[])).await.unwrap();
    let fork_id = fork.session_id.clone().unwrap();
    let copied = account.read(&history, &fork_id).await;
    assert_eq!(bodies(&copied), bodies(&messages[..messages.len() - 1]));
    let first = fork.retained.iter().find(|pair| pair.turn_id == "first").and_then(|pair| pair.uuid.as_deref());
    assert_eq!(first, Some(copied[3].uuid.as_str()));
    let earlier = fork_claude_at_turn(&*history, &account.request(&fork_id, "first", &fork.retained)).await.unwrap();
    let prefix = account.read(&history, &earlier.session_id.unwrap()).await;
    assert_eq!(bodies(&prefix), bodies(&messages[..3]));
    assert_eq!(fs::read_file_to_string(&file).await.unwrap(), source);
}

/// reads a transcript far larger than the pipe buffer
#[rt::test]
async fn reads_a_transcript_far_larger_than_the_pipe_buffer() {
    let account = Account::new();
    let messages = account.read(&account.reader(), SESSION_ID).await;
    assert_eq!(messages.len(), 512);
    assert_eq!(messages.last().unwrap().uuid, "uuid-511");
    assert!(json::stringify(&messages).len() > 64 * 1024);
}

/// a truncated payload is a named refusal, not a bare SyntaxError
#[rt::test]
async fn a_truncated_payload_is_a_named_refusal() {
    let account = Account::new();
    let history = account.reader_of_worker_output(r#"[{"type":"user","uuid":"incomplete""#);
    let read = history.read_messages(ClaudeHistoryReadInput { session_id: SESSION_ID.into(), cwd: None }).await;
    operation_failure(read, rt::re!("read.*history", "i"));
}

/// names an empty payload rather than throwing 'Unexpected end of JSON input'
#[rt::test]
async fn names_an_empty_payload() {
    let account = Account::new();
    let history = account.reader_of_worker_output("");
    let read = history.read_messages(ClaudeHistoryReadInput { session_id: SESSION_ID.into(), cwd: None }).await;
    operation_failure(read, rt::re!("read.*history", "i"));
}

/// names unparsable output on the fork path too
#[rt::test]
async fn names_unparsable_output_on_the_fork_path_too() {
    let account = Account::new();
    let history = account.reader_of_worker_output("{not json");
    let input = ClaudeHistoryForkInput { session_id: SESSION_ID.into(), up_to_message_id: "uuid-1".into(), cwd: None };
    operation_failure(history.fork(input).await, rt::re!("fork.*conversation", "i"));
}
