//! Port of apps/daemon/src/agent-host/adapters/codex/testing.ts
//!
//! Codex adapter, test support (spec §9): a deterministic [`AdapterContext`], so an event stream is byte-stable, and a **scripted mock peer**, a
//! real child process launched through the same `support/spawn` path as the real CLI, speaking the same NDJSON framing. Lifecycle tests drive that,
//! never a stubbed method on the session object, so the transport is under test too.
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, RuntimeEventStream};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventType};
use rt::abort::AbortController;
use rt::{Promise, Result};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

// A deterministic context

/// A frame the adapter handed to `log_raw_frame`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RawFrame {
    pub thread_id: String,
    pub frame: Value,
}

/// A line the adapter logged.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FakeLog {
    /// `debug`, `info`, `warn` or `error`.
    pub level: &'static str,
    pub message: String,
    /// The detail; one with an error in it as the text the console would print.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// What [`create_fake_context`] makes.
#[derive(Clone)]
pub struct FakeContext {
    pub context: AdapterContext,
    /// `context.signal` is its signal, unless the overrides replaced it.
    pub abort: AbortController,
    pub raw_frames: Rc<RefCell<Vec<RawFrame>>>,
    pub logs: Rc<RefCell<Vec<FakeLog>>>,
}

/// A context with a clock that ticks a second at each `now()`, counted ids (`ev-1`, `<prefix>-2` off one counter, `uuid-1` off another), the
/// process's own PATH, the system temp dir and no binary to resolve.
///
/// `overrides` is TS's `Partial<AdapterContext>`: it replaces fields of the finished context (`|c| c.resolve_bin = …`); `|_| {}` replaces none.
pub fn create_fake_context(overrides: impl FnOnce(&mut AdapterContext)) -> FakeContext {
    todo!()
}

// The scripted mock peer

rt::string_enum! {
    /// One frame of a [`MockParentAskEnd`].
    pub enum MockParentAskStep {
        TurnInterrupted = "turn-interrupted",
        TurnFailed = "turn-failed",
        Resolved = "resolved",
        Exit = "exit",
    }
}

/// What the server does with the parent's own card instead of waiting for its answer, one frame per step, in order: the turn's `turn/completed`
/// with that status (`TurnInterrupted`, `TurnFailed`), or its own `serverRequest/resolved` naming the request. `[Resolved]` resolves it mid-turn: the
/// turn runs on until a Stop. `Exit` is a crash: the process exits (code 1) with the card still open, and no step after it runs.
pub type MockParentAskEnd = Vec<MockParentAskStep>;

/// [`MockTurnScript::Text`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockTextTurn {
    pub text: String,
}

/// [`MockTurnScript::CommandApproval`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockCommandApprovalTurn {
    pub command: String,
    /// Codex's own "why", as fixture `05-…` carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_asking: Option<MockParentAskEnd>,
}

/// [`MockTurnScript::FileChangeApproval`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockFileChangeApprovalTurn {
    pub path: String,
    pub diff: String,
    /// Stay silent after the answer, until a wire notification or interrupt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_after_approval: Option<bool>,
}

/// An option of a [`MockUserInputTurn`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MockUserInputOption {
    pub label: String,
    pub description: String,
}

/// [`MockTurnScript::UserInput`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockUserInputTurn {
    pub question_id: String,
    pub header: String,
    pub question: String,
    /// `None` is sent as null.
    pub options: Option<Vec<MockUserInputOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_other: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_secret: Option<bool>,
    /// `true` when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_blocking: Option<bool>,
    /// Append a question the filter must drop, to exercise the partial-refusal rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_unrenderable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_asking: Option<MockParentAskEnd>,
}

/// [`MockTurnScript::Elicitation`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockElicitationTurn {
    pub server_name: String,
    pub message: String,
    /// Sent with `turnId: null`, as an MCP server may ask outside any turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turnless: Option<bool>,
}

/// [`MockTurnScript::McpForm`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockMcpFormTurn {
    pub server_name: String,
    pub message: String,
}

/// [`MockTurnScript::AsyncQuestions`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockAsyncQuestionsTurn {
    pub title: String,
    pub options: Vec<String>,
}

/// [`MockTurnScript::SpawnChild`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockSpawnChildTurn {
    pub child_thread_id: String,
    /// Leave the PARENT turn running too, so a turn-scoped Stop has both a live child and a live parent (the R3 finding 4 shape).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_parent_running: Option<bool>,
}

rt::string_enum! {
    /// [`MockChildApprovalTurn::item`].
    pub enum MockChildItem { Command = "command", FileChange = "file-change", Question = "question" }
}
rt::string_enum! {
    /// [`MockChildApprovalTurn::parent_settles`].
    pub enum MockParentSettles { BeforeAsking = "before-asking", WhileAsking = "while-asking" }
}
rt::string_enum! {
    /// One frame of [`MockChildApprovalTurn::after_asking`].
    pub enum MockChildAskStep {
        TurnInterrupted = "turn-interrupted",
        TurnFailed = "turn-failed",
        TurnCompleted = "turn-completed",
        ThreadClosed = "thread-closed",
        Resolved = "resolved",
    }
}

/// [`MockTurnScript::ChildApproval`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockChildApprovalTurn {
    pub child_thread_id: String,
    /// `Question` asks instead (`item/tool/requestUserInput`, one question `branch` with the options `main` and `dev`), and the child's turn ends once
    /// it is answered.
    pub item: MockChildItem,
    /// Ends the PARENT's turn while the child works on, as a parent whose `wait` returned does: `BeforeAsking` between the child's `item/started` and
    /// its request, `WhileAsking` right after the request, with the card still open. `None`: the parent's turn ends after the child's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_settles: Option<MockParentSettles>,
    /// Ends the CHILD's side with the card still open instead of waiting for the answer, one frame per step, in order: the child's own
    /// `turn/completed` with that status, its `thread/closed`, or the server's own `serverRequest/resolved` naming the request. The item the card
    /// asked about never completes, and an answer that comes anyway is only logged. `[TurnInterrupted, Resolved]` is the likelier reading of the
    /// installed server: it resolves a thread's pending requests itself when that thread's turn ends, and says so after the turn's end. Read from
    /// its binary, not captured (fixtures README observation 20).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_asking: Option<Vec<MockChildAskStep>>,
}
impl MockChildApprovalTurn {
    /// `{ childThreadId, item }` alone.
    pub fn new(child_thread_id: impl Into<String>, item: MockChildItem) -> Self {
        Self { child_thread_id: child_thread_id.into(), item, parent_settles: None, after_asking: None }
    }
}

/// [`MockTurnScript::ExitMidTurn`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockExitMidTurn {
    pub exit_code: i64,
}

/// One programmed turn, as the mock reads it (`{ kind, … }`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MockTurnScript {
    Text(MockTextTurn),
    CommandApproval(MockCommandApprovalTurn),
    FileChangeApproval(MockFileChangeApprovalTurn),
    UserInput(MockUserInputTurn),
    Elicitation(MockElicitationTurn),
    McpForm(MockMcpFormTurn),
    AsyncQuestions(MockAsyncQuestionsTurn),
    /// Spawn a collab child that keeps running after the parent turn settles: §3.1's "background work outlives the turn". The child is a separate
    /// thread on the SAME connection, which is what R3 finding 2 and R6 are about.
    SpawnChild(MockSpawnChildTurn),
    /// A collab child asks the user about one of ITS items: the launch, the child's own turn and `item/started`, an approval request naming the
    /// child's thread, then the item's end as the answer decides it, and the child's turn. The child's item carries the raw id the parent's own item
    /// would in this turn: only the child's namespace tells the two apart.
    ChildApproval(MockChildApprovalTurn),
    Silent,
    /// Start a tool call and go silent: the liveness watchdog's WIDER window.
    OpenTool,
    ExitMidTurn(MockExitMidTurn),
}
impl MockTurnScript {
    /// `{ kind: "text", text }`.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(MockTextTurn { text: text.into() })
    }
}

/// A goal as the mock's goal store holds it: the app-server's own `ThreadGoal` without `threadId`, which the mock stamps. Unset counters start at 0,
/// and `created_at`/`updated_at` at 1 789 950 000 (unix seconds).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockGoal {
    pub objective: String,
    /// The app-server's spelling: `active`, `paused`, `blocked`, `usageLimited`, `budgetLimited`, `complete`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_used_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// A JSON-RPC error the mock answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MockRpcError {
    pub code: i64,
    pub message: String,
}
impl MockRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// [`MockMcpApps::contents`].
#[derive(Clone, Debug, PartialEq)]
pub enum MockMcpAppContents {
    /// Never answers (`"hang"`).
    Hang,
    Contents(Vec<Value>),
}
impl Serialize for MockMcpAppContents {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Hang => serializer.serialize_str("hang"),
            Self::Contents(contents) => contents.serialize(serializer),
        }
    }
}

/// [`MockConfig::mcp_apps`].
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MockMcpApps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contents: Option<MockMcpAppContents>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Map<String, Value>>,
}

rt::string_enum! {
    /// [`MockConfig::history_mode`].
    pub enum MockHistoryMode { Paginated = "paginated", Legacy = "legacy" }
}

/// What the mock does. TS's `logPath` is not here: [`write_mock_codex_server`] sets it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockConfig {
    /// `codex debug models`' rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_models: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_catalog: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    /// `skills/list`'s skills (`SkillMetadata`), instead of the one demo skill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Never answer `initialize`, to exercise the handshake deadline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hang_on_initialize: Option<bool>,
    /// Exit this many ms after start without answering anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Number this server's turns after it (`<thread>-turn-<n>`, the first one `first_turn_seq + 1`). Every mock process counts from its start, so a
    /// second host resuming a thread would otherwise mint the id of the first host's turn again, as no real server does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_turn_seq: Option<i64>,
    /// `thread/resume` answers an error, exercising the fresh-thread fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_resume: Option<bool>,
    /// The id `thread/fork` answers (thread lineage).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_thread_id: Option<String>,
    /// `thread/fork` answers an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_fork: Option<bool>,
    /// `turn/interrupt` answers THIS error instead of acting, whatever the turn id, so a test can drive a failure that is NOT the benign "no active
    /// turn" race the adapter is allowed to swallow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt_error: Option<MockRpcError>,
    /// Consumed in order; the last one repeats. `None`: one text turn, `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns: Option<Vec<MockTurnScript>>,
    /// Turn ids handed back by `thread/turns/list`, newest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_turn_ids: Option<Vec<String>>,
    /// Older (`Legacy`) rollouts can only rewind by forking before the target turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_mode: Option<MockHistoryMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_history_turn_ids: Option<Vec<String>>,
    /// Page `thread/turns/list` like the real server: at most this many turns (fewer when the request's `limit` is smaller) and a `nextCursor` while
    /// history remains. `None`: every list answers the whole history in one page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_page_size: Option<i64>,
    /// What the thread's goal store (`goals_1.sqlite`) holds at start. The mock answers `thread/goal/get|set|clear` against it the way the app-server
    /// does (reply first, then `thread/goal/updated {turnId: null}` after a set and `thread/goal/cleared` after a clear that removed something) and
    /// sends it as the snapshot after every `thread/resume`. It starts no continuation turns: a test starts its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<MockGoal>,
    /// `thread/resume` sends no goal snapshot at all: the store unreadable, say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_resume_goal_snapshot: Option<bool>,
    /// Every `thread/goal/*` request answers THIS error instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_error: Option<MockRpcError>,
    /// `thread/goal/set` is never answered: a wedged goal store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hang_goal_set: Option<bool>,
    /// Every `thread/goal/*` request is handled this many ms late: a slow goal store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_reply_delay_ms: Option<i64>,
    /// The resume's goal snapshot goes out this many ms after the resume's reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_goal_snapshot_delay_ms: Option<i64>,
    /// A `thread/goal/set`'s reply goes out alone; 30 ms later an `updated` carrying the goal as it was BEFORE the set (a progress flush queued
    /// earlier, trailing the reply), and only then the set's own `updated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_goal_update_after_set: Option<bool>,
    /// A `thread/goal/set`'s reply goes out alone, and its notifications wait for the next `thread/goal/get`: the stale `updated` (the goal as it was
    /// BEFORE the set) goes out before that get's reply, the set's own `updated` 30 ms after it. The tracker then reads the stale goal just as the
    /// reply carries the real one, and still does once the reply has been acted on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_updates_straddle_next_get: Option<bool>,
    /// `thread/settings/update` answers THIS error instead of `{}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<MockRpcError>,
    /// `thread/goal/get` is overtaken by a change: the stored goal moves to this status and its `thread/goal/updated` goes out BEFORE the reply, which
    /// still carries the goal as it was when the request was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_moves_during_get: Option<String>,
    /// MCP Apps (spec 2026-10-14 §3): what `mcpServer/resource/read` answers as its `contents`, and the tools `mcpServerStatus/list` lists for the
    /// server `apps`. `mcpServer/tool/call` echoes the tool and its arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_apps: Option<MockMcpApps>,
    /// `config/read`'s effective `mcp_servers` (the thread's config: home + trusted project layers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Map<String, Value>>,
}
impl MockConfig {
    /// `{ turns }` alone.
    pub fn turns(turns: impl IntoIterator<Item = MockTurnScript>) -> Self {
        Self { turns: Some(turns.into_iter().collect()), ..Self::default() }
    }
}

/// A mock written to disk by [`write_mock_codex_server`]; each launch of `bin` is one server.
#[derive(Clone, Debug)]
pub struct MockCodexServer {
    /// An executable with a shebang, so `spawn_provider_child` launches it exactly as it launches `codex`, argv and all.
    pub bin: String,
    /// Its temp dir, the caller's to remove.
    pub dir: String,
    /// Everything the mock received, appended as NDJSON.
    pub log_path: String,
    notification_path: String,
}
impl MockCodexServer {
    /// Queue a notification; the mock sends it at its next `thread/turns/list`, before the answer.
    pub fn notify(&self, method: &str, params: impl Serialize) -> Result<()> {
        todo!()
    }
    /// Every frame the mock received so far; none before it ran. Fails on a line cut short by a write in progress.
    pub fn received(&self) -> Result<Vec<MockReceived>> {
        todo!()
    }
}

/// Write the mock to a fresh temp dir.
pub fn write_mock_codex_server(config: MockConfig) -> Result<MockCodexServer> {
    todo!()
}

/// A frame the mock received.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MockReceived {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// A number or a string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

// Waiting on events, never on sleeps (§9)

struct EventWaiter {
    id: u64,
    matches: Box<dyn Fn(&RuntimeEvent) -> bool>,
    resolve: Box<dyn FnOnce(Rc<RuntimeEvent>)>,
}

/// Collects runtime events and lets a test await a predicate. The pump holds the shared state, so the stream is read to its end even when the
/// collector is dropped.
pub struct EventCollector {
    state: Rc<EventCollectorState>,
}
#[derive(Default)]
struct EventCollectorState {
    events: RefCell<Vec<Rc<RuntimeEvent>>>,
    waiters: RefCell<Vec<EventWaiter>>,
}
impl EventCollector {
    /// Starts reading `source` now. `on_event` runs after an event is kept and before the waiters see it.
    pub fn new(source: Rc<dyn RuntimeEventStream>, on_event: Option<Rc<dyn Fn()>>) -> Self {
        todo!()
    }

    /// Every event so far, in order.
    pub fn events(&self) -> Vec<Rc<RuntimeEvent>> {
        self.state.events.borrow().clone()
    }

    /// The first (already seen or future) event that `matches`; waits from the call on. Fails after 15 s, naming `label` and what came instead.
    pub fn wait_for(&self, matches: impl Fn(&RuntimeEvent) -> bool + 'static, label: &str) -> Promise<Result<Rc<RuntimeEvent>>> {
        todo!()
    }

    /// [`Self::wait_for`] the first event of one type.
    pub fn wait_for_type(&self, r#type: RuntimeEventType) -> Promise<Result<Rc<RuntimeEvent>>> {
        self.wait_for(move |event| event.event_type() == r#type, r#type.as_str())
    }

    /// The types of the events so far, in order.
    pub fn types(&self) -> Vec<RuntimeEventType> {
        self.state.events.borrow().iter().map(|event| event.event_type()).collect()
    }
}

/// The mock's source: a minimal, scripted `codex app-server` peer. NDJSON, one JSON object per line, NO `jsonrpc` field (the real framing).
/// `__CONFIG_PATH__` is filled in by [`write_mock_codex_server`].
const MOCK_SERVER_SOURCE: &str = include_str!("mock_codex_server.mjs");
