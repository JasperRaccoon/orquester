//! Port of apps/daemon/src/knowledge/linking/inbox.ts
//!
//! Knowledge Graph linking: the inbox broker between myKG's agent provider and the worker chats (spec "Indexing on the subscription"; myKG 0.4.10
//! `llm/agent_adapter.py`, `docs/agent-mode.md`).
//!
//! myKG writes every LLM call as `intermediate/agent_inbox/<task_id>.task.json` (temp + rename) and polls `intermediate/agent_outbox/<task_id>.done`;
//! it then reads `<task_id>.answer.json` (`{"task_id", "answer"}`) and strips code fences itself. A task file stays in the inbox after it is
//! answered: "pending" is "no `.done` yet". Answered tasks are cached by myKG (same id → same answer), so a resumed run never asks again.
//!
//! The broker:
//! - finds tasks with a watch on the inbox plus a rescan whenever a worker asks for work;
//! - leases each pending task to ONE worker chat; a chat that ends or fails gets its lease released (`release`) and the task goes to the next asker;
//! - checks every answer: it must parse as JSON (an object or an array) once trimmed and stripped of an optional ```json fence, else it is refused
//!   with the parse error and the chat keeps the task to redo it; after [`MAX_REFUSALS`] refusals of one task the chat is retired and the task goes to
//!   another chat (a chat that cannot answer it must not loop); an accepted answer is written as `<id>.answer.json` (temp + rename) and only THEN
//!   `<id>.done` (temp + rename), so myKG never reads half an answer;
//! - sends a task's instructions (myKG's system prompt) only the first time a chat sees that exact text; afterwards `instructions: null,
//!   sameInstructionsAs: <the task it came with>`;
//! - retires a chat at its budget (tasks served, or an estimate of the tokens its context took on): `done` with `session-budget`, and the pool starts a
//!   fresh one while tasks remain;
//! - answers `done` with `run-finished` / `run-cancelled` once the run ends;
//! - answers a name-normalization or Pass 2 task ([`REUSABLE_STEPS`]) from an answer a chat already gave to the very same prompt (system + user) in
//!   this session, without asking a chat again. myKG's own cache keys a task by its prompt AND its label, and both label their calls by position:
//!   `normalize_names batch i/n`, and `pass2 chunk <batch index>` over the changed entries in an order that changes from one myKG process to the next (a
//!   Python set). So an interrupted run that starts again, or a type added, moves the labels and myKG would ask again for prompts already answered. The
//!   answer reused is the one a Claude Code chat gave to exactly that prompt: what myKG's cache would return had the label stayed put. Answers of these
//!   steps are indexed in `intermediate/orquester-answer-reuse.ndjson` (prompt hash → task id), so the index outlives the run; the answered tasks it does
//!   not list yet (answered before Pass 2 was reusable) are indexed when the broker attaches.
//!
//! A new myKG process on a session first gets an inbox with only answered tasks ([`clear_unanswered_tasks`], before it is spawned): a task the
//! previous process (failed, cancelled, or left by a restart) asked for and nobody answered may never be asked again (its entry was edited or deleted, a
//! batch label moved), and a worker answering it would spend tokens on nothing. myKG names a task by its prompt and label (`_make_task_id`), first
//! returns a cached answer (`.done` + `.answer.json`) and otherwise (re)writes the task file, so every task the new process waits for reappears under the
//! same id; the answers (the cache) are never touched.
//!
//! `next` long-polls: with no task waiting it holds the call until one appears, the run ends, or `next_wait_ms` passes (then the chat is retired; the
//! pool restarts one when work appears). Every wait is an event or the injected clock: no sleeps.
//!
//! What a worker sees of a task may say more than myKG's prompt: `context_for` adds a block after it (phase 2 spec, "Neighbour context": the concepts of
//! similar entries for a Pass 2 task). The block only gets the room the task leaves in one worker tool result ([`context_room`]): it is shortened to
//! fit; a task already too large for one result gets it in at most one more part (the worker tool shows such a task in parts; `held` reads the held task
//! again for them, with no side effect on leases or budgets). The task file, its id and so myKG's cache key stay as myKG wrote them. A step can have a
//! stricter answer check than "parses as JSON" (`validate`: the daemon's own pair-check tasks).
use async_trait::async_trait;
use orq_api_5::api_pkg::{KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse};
use orq_workflows_1::workflows::contracts::Clock;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::{LocalBoxFuture, Promise, Result};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

pub const INBOX_DIR: &str = "agent_inbox";
pub const OUTBOX_DIR: &str = "agent_outbox";
const TASK_SUFFIX: &str = ".task.json";
/// Steps whose answers are reused for an identical prompt under another label (see the module header).
pub const REUSABLE_STEPS: &[&str] = &["normalize_names", "pass2"];
pub const REUSE_INDEX_FILE: &str = "orquester-answer-reuse.ndjson";

/// How much one worker chat takes on before it is retired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionBudget {
    pub tasks: i64,
    pub tokens: i64,
}
/// Defaults for one worker chat's life (spec: "Each session is retired before its context grows large"). Every tool round trip re-reads the whole
/// conversation (prompt-cached), so a task's cost grows with the tasks before it, while a fresh chat pays its fixed prompt (Claude Code's system
/// prompt, the tool list, the step instructions) once. With a ~10–20k token fixed part and ~4k tokens per task (input + answer), the per-task cost under
/// caching is lowest around 8–12 tasks; 12 tasks or ~60k tokens of task text, whichever comes first, keeps it flat and far from the window.
pub const DEFAULT_SESSION_BUDGET: SessionBudget = SessionBudget { tasks: 12, tokens: 60_000 };
/// A task view above this estimate is logged: the worker tool shows it in many parts (each result stays under `KNOWLEDGE_WORKER_RESULT_MAX`), and
/// myKG's chunk and batch sizes should not make one.
pub const MAX_TASK_TOKENS: i64 = 45_000;
/// Answers of one task a chat may have refused before it is retired and the task handed on.
pub const MAX_REFUSALS: i64 = 3;
/// How long `next` holds a call with nothing to hand out before it retires the chat.
pub const DEFAULT_NEXT_WAIT_MS: i64 = 10 * 60_000;

/// myKG's task envelope (`TaskEnvelope` in `llm/agent_adapter.py`). A file is read with [`read_envelope`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxTaskEnvelope {
    pub task_id: String,
    pub step: String,
    pub context_label: String,
    pub system: String,
    pub user: String,
    pub max_tokens: i64,
    pub timeout_seconds: i64,
    pub created_at: String,
}

/// The fs operations the broker uses (tests record their order).
#[async_trait(?Send)]
pub trait InboxFiles {
    async fn readdir(&self, dir: &str) -> Result<Vec<String>>;
    async fn read_file(&self, path: &str) -> Result<String>;
    async fn write_file(&self, path: &str, text: &str) -> Result<()>;
    async fn append_file(&self, path: &str, text: &str) -> Result<()>;
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
    async fn exists(&self, path: &str) -> Result<bool>;
    async fn mkdir(&self, dir: &str) -> Result<()>;
}

/// TS `nodeInboxFiles`: the real files (new ones 0600).
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeInboxFiles;
#[async_trait(?Send)]
impl InboxFiles for NodeInboxFiles {
    async fn readdir(&self, dir: &str) -> Result<Vec<String>> {
        todo!()
    }
    async fn read_file(&self, path: &str) -> Result<String> {
        todo!()
    }
    async fn write_file(&self, path: &str, text: &str) -> Result<()> {
        todo!()
    }
    async fn append_file(&self, path: &str, text: &str) -> Result<()> {
        todo!()
    }
    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        todo!()
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        todo!()
    }
    async fn mkdir(&self, dir: &str) -> Result<()> {
        todo!()
    }
}

/// `(dir, on_event)`: watches `dir`; the subscription's `off()` closes the watcher. Fails as `fs.watch` throws.
pub type InboxWatch = Rc<dyn Fn(&str, Rc<dyn Fn()>) -> Result<Subscription>>;

/// The log of the linking modules (the broker, the worker pool, the linking service). `meta` is an object (`json!({ "taskId": id })`), or
/// `Value::Null` where TS passes none.
pub trait KnowledgeLinkingLogger {
    fn info(&self, _message: &str, _meta: Value) {}
    fn warn(&self, message: &str, meta: Value);
}

/// [`InboxBrokerOptions::context_for`]: `(envelope, room)`.
pub type InboxContextFor = Rc<dyn Fn(Rc<InboxTaskEnvelope>, usize) -> LocalBoxFuture<'static, Result<Option<String>>>>;
/// [`InboxBrokerOptions::system_prompt_for`]. An `Err` keeps myKG's prompt (logged).
pub type InboxSystemPromptFor = Rc<dyn Fn(&str) -> Result<String>>;
/// [`InboxBrokerOptions::validate`]: `(step, value, task_id)`.
pub type InboxValidate = Rc<dyn Fn(&str, &Value, &str) -> Option<String>>;

/// Options of [`InboxBroker::new`].
#[derive(Clone)]
pub struct InboxBrokerOptions {
    pub clock: Rc<dyn Clock>,
    /// [`DEFAULT_SESSION_BUDGET`] by default.
    pub budget: Option<SessionBudget>,
    /// [`DEFAULT_NEXT_WAIT_MS`] by default.
    pub next_wait_ms: Option<i64>,
    /// [`NodeInboxFiles`] by default.
    pub files: Option<Rc<dyn InboxFiles>>,
    /// `None`: `rt::fs::watch`; `Some(None)`: no watcher (rescans on demand only).
    pub watch: Option<Option<InboxWatch>>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
    /// Extra input shown to the worker after myKG's prompt (`None`: none), computed once per task before it is first handed out. Never changes the task
    /// file, its id, or myKG's cache. `room`: the most the block may take (`knowledge_worker_text_size`, see [`context_room`]): a larger one would put
    /// the task in parts; it is not asked at all when the task leaves no room. The block it answers is the one shown.
    pub context_for: Option<InboxContextFor>,
    /// The system prompt worker chats are shown for a task, given the one myKG wrote (multiple graphs spec, "Indexing prompts": a graph other than the
    /// root graph is indexed with subject-neutral prompts and its own subject). Applied as a task is read, so the instructions sent, their sizes and the
    /// answers reused within the run are all of the prompt shown. The task file, its id and myKG's answer cache are untouched. `None`: myKG's own prompt.
    pub system_prompt_for: Option<InboxSystemPromptFor>,
    /// A stricter check of a parsed answer for some steps (or tasks): an error message refuses it like a parse error.
    pub validate: Option<InboxValidate>,
    /// Chats that may give up on one task (refused [`MAX_REFUSALS`] times, or ended holding it) before the broker hands it out no more (`abandoned`): one
    /// task no chat can answer then cannot end every chat of the run. `None`: no limit (myKG waits for every task of a linking run).
    pub max_give_ups_per_task: Option<usize>,
}
impl InboxBrokerOptions {
    /// `{ clock }`: everything else at its default.
    pub fn new(clock: Rc<dyn Clock>) -> Self {
        Self {
            clock,
            budget: None,
            next_wait_ms: None,
            files: None,
            watch: None,
            logger: None,
            context_for: None,
            system_prompt_for: None,
            validate: None,
            max_give_ups_per_task: None,
        }
    }
}

/// `Ok`: the answer's JSON text as myKG will read it; `Err`: what is wrong with it, told to the chat.
pub type ParsedAnswer = std::result::Result<String, String>;

/// Why a parsed Pass 2 answer would fail its batch in myKG, or `None`. myKG 0.4.10 reads every node's `type` and every edge's `type`, `from` and `to`
/// without a check (`pass2.py` `validate_extraction`) and gives a failed batch no retry, so one edge without `to` leaves the entry out of the graph.
/// Refused, the chat redoes the answer. Null items are fine: myKG drops them first.
pub fn pass2_answer_problem(value: &Value) -> Option<String> {
    todo!()
}

/// The answer as myKG will read it: trimmed, an optional ```json fence removed, valid JSON.
pub fn parse_worker_answer(raw: &str) -> ParsedAnswer {
    todo!()
}

/// [`InboxBroker::counts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InboxCounts {
    /// Tasks seen this run (answered ones from before included).
    pub known: i64,
    pub pending: i64,
    pub leased: i64,
    /// Answers accepted by this broker.
    pub answered: i64,
    /// Tasks answered from an identical earlier prompt (no chat asked).
    pub reused: i64,
    /// Chats blocked in `next` right now.
    pub waiting: i64,
}

/// [`InboxBrokerEvents::answered`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxAnswered {
    pub session_id: String,
    pub task_id: String,
    pub step: String,
    /// The JSON text written.
    pub answer: String,
}

/// [`InboxBrokerEvents::abandoned`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxAbandoned {
    pub task_id: String,
    pub step: String,
}

/// The broker's events, one emitter each.
#[derive(Clone, Default)]
pub struct InboxBrokerEvents {
    /// Tasks appeared, were answered, or a lease was released.
    pub change: Emitter<()>,
    /// One accepted answer.
    pub answered: Emitter<InboxAnswered>,
    /// A task too many chats gave up on is handed out no more ([`InboxBrokerOptions::max_give_ups_per_task`]).
    pub abandoned: Emitter<InboxAbandoned>,
}

/// The broker of one run (or round); see the module header. Never drop a pending `next` or `submit` call: run it inside `rt::spawn` (a dropped
/// `submit` could leave an answer half recorded).
pub struct InboxBroker {
    pub events: InboxBrokerEvents,
    options: InboxBrokerOptions,
}
impl InboxBroker {
    pub fn new(options: InboxBrokerOptions) -> Rc<Self> {
        todo!()
    }
    /// Points the broker at a myKG session's `intermediate/` directory and starts watching.
    pub async fn attach(self: &Rc<Self>, intermediate_dir: &str) -> Result<()> {
        todo!()
    }
    pub fn attached(&self) -> bool {
        todo!()
    }
    /// The run ended (`finish`): no task is handed out any more.
    pub fn is_finished(&self) -> bool {
        todo!()
    }
    /// The chat registered with (or called) this broker.
    pub fn knows(&self, session_id: &str) -> bool {
        todo!()
    }
    /// A worker chat of this run (also implicit on its first call).
    pub fn register(&self, session_id: &str) {
        todo!()
    }
    /// The chat ended or failed: its lease goes back to the queue, and it gets no more work. `blame` (TS's default is true): it gave up on the task it
    /// held; false when the account, not the task, ended it (a usage limit) or the run was stopped under it.
    pub fn release(&self, session_id: &str, blame: bool) {
        todo!()
    }
    /// How many chats gave up on this task while the run went on (0 for an unknown one).
    pub fn give_ups_of(&self, task_id: &str) -> usize {
        todo!()
    }
    /// The chat ended, or was retired, holding a task it never answered (the pool counts it as a failure).
    pub fn gave_up(&self, session_id: &str) -> bool {
        todo!()
    }
    /// The chat holds a task or is waiting in `next` (so it needs no new chat beside it).
    pub fn engaged(&self, session_id: &str) -> bool {
        todo!()
    }
    /// Tasks served (accepted answers) by one chat.
    pub fn tasks_of(&self, session_id: &str) -> i64 {
        todo!()
    }
    /// The run ended: every waiting and later call answers `done` with this reason (`RunFinished` or `RunCancelled`). The first reason stays.
    pub fn finish(&self, reason: KnowledgeWorkerDoneReason) {
        todo!()
    }
    /// Closes the watcher and finishes the run as cancelled unless it finished already.
    pub fn dispose(&self) {
        todo!()
    }
    pub fn counts(&self) -> InboxCounts {
        todo!()
    }
    /// Pending tasks no waiting chat will pick up: what new chats are needed for.
    pub fn demand(&self) -> i64 {
        todo!()
    }
    /// Rescans the inbox (serialized; a request during a scan scans once more after it).
    pub fn rescan(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }
    /// The next task for `session_id` (its current lease first), else wait; see the module header.
    pub async fn next(self: &Rc<Self>, session_id: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerNextResponse> {
        todo!()
    }
    /// The task this chat holds, read again for a later part of a task shown in parts: it never waits, leases, re-leases or counts anything (a chat still
    /// holds its lease until it answers or ends). `Err` (what to tell the chat) when the chat does not hold that task; `Done` once the run ended or the
    /// chat was retired, as `next` would answer.
    pub fn held(&self, session_id: &str, task_id: &str) -> std::result::Result<KnowledgeWorkerNextResponse, String> {
        todo!()
    }
    /// Validates and writes one answer, then hands out the next task (see the module header).
    pub async fn submit(
        self: &Rc<Self>,
        session_id: &str,
        task_id: &str,
        answer: &str,
        signal: Option<AbortSignal>,
    ) -> Result<KnowledgeWorkerSubmitResponse> {
        todo!()
    }
}

/// Removes the task files of a session's inbox (`<intermediate>/agent_inbox`) that have no `.done` (see the module header). Only while no myKG process
/// runs on the session: the caller runs it before spawning one. Answers its ids. A missing inbox clears nothing.
pub async fn clear_unanswered_tasks(intermediate_dir: &str) -> Result<Vec<String>> {
    todo!()
}

/// Removes the answered tasks whose envelope `matches` (their `.done`, answer and task file), so myKG asks again instead of reusing the cached answer
/// (phase 2 spec, "Automatic re-linking": an unchanged entry re-linked with neighbour context). Only while no myKG process runs on the session: the
/// caller runs it before spawning one. Answers the ids removed.
pub async fn clear_answered_tasks(intermediate_dir: &str, matches: &dyn Fn(&InboxTaskEnvelope) -> bool) -> Result<Vec<String>> {
    todo!()
}

/// The envelope of task `id` in a parsed task file, its odd fields at their defaults; `None` when it has no prompt or names another task.
pub fn read_envelope(value: &Value, id: &str) -> Option<InboxTaskEnvelope> {
    todo!()
}

/// The most a context block may take for a task (`knowledge_worker_text_size`); only its `system` and `user` count. A task that fits one worker tool
/// result gets what it leaves there, so the context never puts it in parts. A task already in parts (a Pass 2 prompt carries the whole schema: a grown one
/// alone passes one result) gets up to one more part: without it, no Pass 2 task of a large schema would ever show one.
pub fn context_room(envelope: &InboxTaskEnvelope) -> usize {
    todo!()
}
