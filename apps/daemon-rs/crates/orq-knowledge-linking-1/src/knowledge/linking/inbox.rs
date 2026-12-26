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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_WORKER_PART_MAX, KnowledgeWorkerDoneReason, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask,
    knowledge_worker_text_size,
};
use orq_workflows_1::workflows::contracts::Clock;
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::json::{Value, parse, stringify};
use rt::{Deferred, LocalBoxFuture, Promise, Result, crypto, fs, json, path, re, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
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
        fs::readdir(dir).await
    }
    async fn read_file(&self, path: &str) -> Result<String> {
        fs::read_file_to_string(path).await
    }
    async fn write_file(&self, path: &str, text: &str) -> Result<()> {
        fs::write_file_with(path, text, fs::WriteFileOptions::new().mode(0o600)).await
    }
    async fn append_file(&self, path: &str, text: &str) -> Result<()> {
        fs::append_file_with(path, text, fs::WriteFileOptions::new().mode(0o600)).await
    }
    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        fs::rename(from, to).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        Ok(fs::stat(path).await.is_ok())
    }
    async fn mkdir(&self, dir: &str) -> Result<()> {
        fs::mkdir(dir, fs::MkdirOptions::RECURSIVE).await.map(drop)
    }
}

/// `(dir, on_event)`: watches `dir`; the subscription's `off()` closes the watcher. Fails as `fs.watch` throws.
pub type InboxWatch = Rc<dyn Fn(&str, Rc<dyn Fn()>) -> Result<Subscription>>;

fn node_watch() -> InboxWatch {
    Rc::new(|dir, on_event| {
        let watcher = fs::watch(dir, fs::WatchOptions::default(), move |_| on_event())?;
        watcher.on_error(|_| {});
        Ok(Subscription::new(move || watcher.close()))
    })
}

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
    let (Some(nodes), Some(edges)) = (json::get_array(value, &["nodes"]), json::get_array(value, &["edges"])) else {
        return Some(r#"The answer must be an object with a "nodes" array and an "edges" array."#.to_owned());
    };
    let missing = |item: &Value, keys: &[&str]| -> Option<String> {
        if item.is_null() {
            return None;
        }
        let Some(item) = item.as_object() else { return Some("is not an object".to_owned()) };
        let key = keys.iter().find(|name| !item.get(**name).is_some_and(Value::is_string))?;
        Some(format!(r#"has no string "{key}""#))
    };
    let named = |item: &Value, index: usize| match item.get("id").and_then(Value::as_str) {
        Some(id) => format!(r#"{} ("{}")"#, index + 1, str16::slice(id, 0, 80)),
        None => (index + 1).to_string(),
    };
    for (index, node) in nodes.iter().enumerate() {
        if let Some(problem) = missing(node, &["type"]) {
            return Some(format!(r#"Node {} {problem}. Every node needs its "type"."#, named(node, index)));
        }
    }
    for (index, edge) in edges.iter().enumerate() {
        if let Some(problem) = missing(edge, &["type", "from", "to"]) {
            return Some(format!(r#"Edge {} {problem}. Every edge needs "type", "from" and "to" (node ids)."#, named(edge, index)));
        }
    }
    None
}

/// The answer as myKG will read it: trimmed, an optional ```json fence removed, valid JSON.
pub fn parse_worker_answer(raw: &str) -> ParsedAnswer {
    let mut text = str16::trim(raw);
    if let Some(fenced) = re!(r"^```[ \t]*(?:json|JSON)?[ \t]*\r?\n([\s\S]*?)\r?\n?[ \t]*```$").exec(text) {
        text = str16::trim(fenced.str(1));
    }
    if text.is_empty() {
        return Err("The answer is empty.".to_owned());
    }
    match parse(text) {
        Err(error) => Err(format!("The answer is not valid JSON: {}", error.message())),
        Ok(Value::Object(_) | Value::Array(_)) => Ok(text.to_owned()),
        Ok(_) => Err("The answer must be the JSON object (or array) the instructions describe, not a bare value.".to_owned()),
    }
}

/// What the chats are shown of a task.
struct Shown {
    /// With the graph's own system prompt, when it has one.
    envelope: Rc<InboxTaskEnvelope>,
    instructions_hash: String,
}

struct TaskEntry {
    id: String,
    /// `None`: it was answered before this broker saw it.
    shown: Option<Shown>,
    /// What the worker is shown (the envelope's `user` plus any context); `None` until first prepared.
    input: RefCell<Option<Rc<str>>>,
    leased_to: RefCell<Option<String>>,
    done: Cell<bool>,
    /// Being written (an accepted answer in flight).
    writing: Cell<bool>,
    /// Chats that gave up on it while the run went on ([`InboxBrokerOptions::max_give_ups_per_task`]).
    give_ups: RefCell<IndexSet<String>>,
    /// Handed out no more: too many chats gave up on it.
    abandoned: Cell<bool>,
}
impl TaskEntry {
    fn new(id: &str, shown: Option<Shown>) -> Rc<Self> {
        Rc::new(Self {
            id: id.to_owned(),
            done: Cell::new(shown.is_none()),
            shown,
            input: RefCell::default(),
            leased_to: RefCell::default(),
            writing: Cell::new(false),
            give_ups: RefCell::default(),
            abandoned: Cell::new(false),
        })
    }
    fn is_leased(&self) -> bool {
        self.leased_to.borrow().is_some()
    }
    fn is_leased_to(&self, session_id: &str) -> bool {
        self.leased_to.borrow().as_deref() == Some(session_id)
    }
    fn step(&self) -> Option<&str> {
        self.shown.as_ref().map(|shown| shown.envelope.step.as_str())
    }
}

#[derive(Default)]
struct SessionEntry {
    id: String,
    tasks: Cell<i64>,
    tokens: Cell<i64>,
    /// Instructions hash → the task they were first sent with.
    seen: RefCell<IndexMap<String, String>>,
    lease: RefCell<Option<String>>,
    /// Refused answers to the task it holds now.
    refusals: Cell<i64>,
    retired: Cell<bool>,
    /// It ended (or was retired) while holding a task it did not answer.
    gave_up: Cell<bool>,
}
impl SessionEntry {
    fn holds(&self, task_id: &str) -> bool {
        self.lease.borrow().as_deref() == Some(task_id)
    }
    fn lease(&self) -> Option<String> {
        self.lease.borrow().clone()
    }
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
    clock: Rc<dyn Clock>,
    budget: SessionBudget,
    next_wait_ms: i64,
    files: Rc<dyn InboxFiles>,
    watch: Option<InboxWatch>,
    logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
    context_for: Option<InboxContextFor>,
    system_prompt_for: Option<InboxSystemPromptFor>,
    validate: Option<InboxValidate>,
    max_give_ups: usize,
    dirs: RefCell<Option<Rc<Dirs>>>,
    /// Step and prompt hash ([`reuse_key`]) → a done task with that prompt (reusable steps only).
    reusable: RefCell<IndexMap<String, String>>,
    /// Task ids the reuse index lists (every answered task of a reusable step it has read).
    indexed_tasks: RefCell<IndexSet<String>>,
    reused: Cell<i64>,
    watcher: RefCell<Option<Subscription>>,
    disposed: Cell<bool>,
    tasks: RefCell<IndexMap<String, Rc<TaskEntry>>>,
    sessions: RefCell<IndexMap<String, Rc<SessionEntry>>>,
    /// The parked `next` calls, oldest first.
    wakers: RefCell<Vec<(u64, Rc<dyn Fn()>)>>,
    next_waker: Cell<u64>,
    waiting: RefCell<IndexSet<String>>,
    finished: Cell<Option<KnowledgeWorkerDoneReason>>,
    scanning: RefCell<Option<Promise<Result<()>>>>,
    rescan_again: Cell<bool>,
    answered: Cell<i64>,
}

/// The attached session's files.
struct Dirs {
    inbox: String,
    outbox: String,
    reuse_index: String,
}
impl Dirs {
    fn done(&self, task_id: &str) -> String {
        path::join(&[&self.outbox, &format!("{task_id}.done")])
    }
    fn answer(&self, task_id: &str) -> String {
        path::join(&[&self.outbox, &format!("{task_id}.answer.json")])
    }
}

impl InboxBroker {
    pub fn new(options: InboxBrokerOptions) -> Rc<Self> {
        Rc::new(Self {
            events: InboxBrokerEvents::default(),
            clock: options.clock,
            budget: options.budget.unwrap_or(DEFAULT_SESSION_BUDGET),
            next_wait_ms: options.next_wait_ms.unwrap_or(DEFAULT_NEXT_WAIT_MS),
            files: options.files.unwrap_or_else(|| Rc::new(NodeInboxFiles)),
            watch: options.watch.unwrap_or_else(|| Some(node_watch())),
            logger: options.logger,
            context_for: options.context_for,
            system_prompt_for: options.system_prompt_for,
            validate: options.validate,
            max_give_ups: options.max_give_ups_per_task.unwrap_or(usize::MAX),
            dirs: RefCell::default(),
            reusable: RefCell::default(),
            indexed_tasks: RefCell::default(),
            reused: Cell::new(0),
            watcher: RefCell::default(),
            disposed: Cell::new(false),
            tasks: RefCell::default(),
            sessions: RefCell::default(),
            wakers: RefCell::default(),
            next_waker: Cell::new(0),
            waiting: RefCell::default(),
            finished: Cell::new(None),
            scanning: RefCell::default(),
            rescan_again: Cell::new(false),
            answered: Cell::new(0),
        })
    }
    /// Points the broker at a myKG session's `intermediate/` directory and starts watching.
    pub async fn attach(self: &Rc<Self>, intermediate_dir: &str) -> Result<()> {
        let dirs = Rc::new(Dirs {
            inbox: path::join(&[intermediate_dir, INBOX_DIR]),
            outbox: path::join(&[intermediate_dir, OUTBOX_DIR]),
            reuse_index: path::join(&[intermediate_dir, REUSE_INDEX_FILE]),
        });
        self.dirs.replace(Some(dirs.clone()));
        self.files.mkdir(&dirs.inbox).await?;
        self.files.mkdir(&dirs.outbox).await?;
        self.load_reuse_index(&dirs).await;
        self.index_answered_tasks(&dirs).await?;
        // The run may have ended while the dirs were made: no watcher outlives it.
        if self.disposed.get() {
            return Ok(());
        }
        self.close_watcher();
        if let Some(watch) = &self.watch {
            let broker = Rc::downgrade(self);
            let watcher = watch(
                &dirs.inbox,
                Rc::new(move || {
                    if let Some(broker) = broker.upgrade() {
                        broker.rescan().detach();
                    }
                }),
            )?;
            self.watcher.replace(Some(watcher));
        }
        self.rescan().await
    }
    pub fn attached(&self) -> bool {
        self.dirs.borrow().is_some()
    }
    /// The run ended (`finish`): no task is handed out any more.
    pub fn is_finished(&self) -> bool {
        self.finished.get().is_some()
    }
    /// The chat registered with (or called) this broker.
    pub fn knows(&self, session_id: &str) -> bool {
        self.sessions.borrow().contains_key(session_id)
    }
    /// A worker chat of this run (also implicit on its first call).
    pub fn register(&self, session_id: &str) {
        self.registered(session_id);
    }
    fn registered(&self, session_id: &str) -> Rc<SessionEntry> {
        let mut sessions = self.sessions.borrow_mut();
        let new = || Rc::new(SessionEntry { id: session_id.to_owned(), ..SessionEntry::default() });
        sessions.entry(session_id.to_owned()).or_insert_with(new).clone()
    }
    fn session(&self, session_id: &str) -> Option<Rc<SessionEntry>> {
        self.sessions.borrow().get(session_id).cloned()
    }
    fn task(&self, task_id: &str) -> Option<Rc<TaskEntry>> {
        self.tasks.borrow().get(task_id).cloned()
    }
    /// The chat ended or failed: its lease goes back to the queue, and it gets no more work. `blame` (TS's default is true): it gave up on the task it
    /// held; false when the account, not the task, ended it (a usage limit) or the run was stopped under it.
    pub fn release(&self, session_id: &str, blame: bool) {
        let Some(session) = self.session(session_id) else { return };
        session.retired.set(true);
        if let Some(lease) = session.lease() {
            session.gave_up.set(true);
            if blame {
                self.gave_up_on(&lease, &session.id);
            }
        }
        self.drop_lease(&session);
        self.changed();
    }
    /// How many chats gave up on this task while the run went on (0 for an unknown one).
    pub fn give_ups_of(&self, task_id: &str) -> usize {
        self.task(task_id).map_or(0, |task| task.give_ups.borrow().len())
    }
    /// The chat ended, or was retired, holding a task it never answered (the pool counts it as a failure).
    pub fn gave_up(&self, session_id: &str) -> bool {
        self.session(session_id).is_some_and(|session| session.gave_up.get())
    }
    /// The chat holds a task or is waiting in `next` (so it needs no new chat beside it).
    pub fn engaged(&self, session_id: &str) -> bool {
        self.session(session_id)
            .is_some_and(|session| !session.retired.get() && (session.lease.borrow().is_some() || self.waiting.borrow().contains(session_id)))
    }
    /// Tasks served (accepted answers) by one chat.
    pub fn tasks_of(&self, session_id: &str) -> i64 {
        self.session(session_id).map_or(0, |session| session.tasks.get())
    }
    /// The run ended: every waiting and later call answers `done` with this reason (`RunFinished` or `RunCancelled`). The first reason stays.
    pub fn finish(&self, reason: KnowledgeWorkerDoneReason) {
        if self.finished.get().is_some() {
            return;
        }
        self.finished.set(Some(reason));
        self.changed();
    }
    /// Closes the watcher and finishes the run as cancelled unless it finished already.
    pub fn dispose(&self) {
        self.disposed.set(true);
        self.close_watcher();
        if self.finished.get().is_none() {
            self.finish(KnowledgeWorkerDoneReason::RunCancelled);
        }
    }
    fn close_watcher(&self) {
        let watcher = self.watcher.take();
        if let Some(watcher) = watcher {
            watcher.off();
        }
    }
    pub fn counts(&self) -> InboxCounts {
        let mut pending = 0;
        let mut leased = 0;
        let tasks = self.tasks.borrow();
        for task in tasks.values() {
            if task.done.get() || task.abandoned.get() || task.shown.is_none() {
                continue;
            }
            if task.is_leased() {
                leased += 1;
            } else {
                pending += 1;
            }
        }
        InboxCounts {
            known: tasks.len() as i64,
            pending,
            leased,
            answered: self.answered.get(),
            reused: self.reused.get(),
            waiting: self.waiting.borrow().len() as i64,
        }
    }
    /// Pending tasks no waiting chat will pick up: what new chats are needed for.
    pub fn demand(&self) -> i64 {
        if self.finished.get().is_some() {
            return 0;
        }
        let InboxCounts { pending, waiting, .. } = self.counts();
        (pending - waiting).max(0)
    }
    /// Rescans the inbox (serialized; a request during a scan scans once more after it).
    pub fn rescan(self: &Rc<Self>) -> Promise<Result<()>> {
        if !self.attached() {
            return Promise::resolved(Ok(()));
        }
        let scanning = self.scanning.borrow().clone();
        if let Some(scanning) = scanning {
            self.rescan_again.set(true);
            return scanning;
        }
        let this = self.clone();
        let scan = rt::spawn(async move {
            let scanned = loop {
                this.rescan_again.set(false);
                let scanned = this.scan_once().await;
                if scanned.is_err() || !this.rescan_again.get() {
                    break scanned;
                }
            };
            this.scanning.replace(None);
            scanned
        });
        // Injected files may answer at once: the scan is then over already.
        if !scan.is_settled() {
            self.scanning.replace(Some(scan.clone()));
        }
        scan
    }
    /// The next task for `session_id` (its current lease first), else wait; see the module header.
    pub async fn next(self: &Rc<Self>, session_id: &str, signal: Option<AbortSignal>) -> Result<KnowledgeWorkerNextResponse> {
        let session = self.registered(session_id);
        let done = |reason| Ok(KnowledgeWorkerNextResponse::Done { reason });
        let deadline = self.now_ms() + self.next_wait_ms;
        loop {
            if let Some(reason) = self.finished.get() {
                return done(reason);
            }
            if session.retired.get() {
                return done(KnowledgeWorkerDoneReason::SessionBudget);
            }
            let held = session.lease().and_then(|lease| self.task(&lease));
            if let Some(held) = held.filter(|held| !held.done.get() && held.is_leased_to(&session.id))
                && let Some(shown) = &held.shown
            {
                return Ok(KnowledgeWorkerNextResponse::Task { task: self.view(&session, &held, shown, true) });
            }
            session.lease.replace(None);
            if session.tasks.get() >= self.budget.tasks || session.tokens.get() >= self.budget.tokens {
                session.retired.set(true);
                return done(KnowledgeWorkerDoneReason::SessionBudget);
            }
            self.rescan().await?;
            // The run may have ended, or the chat been released, while the scan ran.
            if self.finished.get().is_some() || session.retired.get() {
                continue;
            }
            if let Some(task) = self.first_pending()
                && let Some(shown) = &task.shown
            {
                if task.input.borrow().is_none() {
                    // Its view is prepared once, before the lease; then everything is checked again.
                    self.prepare(&task, &shown.envelope).await;
                    continue;
                }
                task.leased_to.replace(Some(session.id.clone()));
                session.lease.replace(Some(task.id.clone()));
                session.refusals.set(0);
                return Ok(KnowledgeWorkerNextResponse::Task { task: self.view(&session, &task, shown, true) });
            }
            let left = deadline - self.now_ms();
            if left <= 0 || signal.as_ref().is_some_and(AbortSignal::aborted) {
                session.retired.set(true);
                self.changed();
                return done(KnowledgeWorkerDoneReason::SessionBudget);
            }
            self.wait_for_change(&session.id, left, signal.as_ref()).await;
        }
    }
    /// The task this chat holds, read again for a later part of a task shown in parts: it never waits, leases, re-leases or counts anything (a chat still
    /// holds its lease until it answers or ends). `Err` (what to tell the chat) when the chat does not hold that task; `Done` once the run ended or the
    /// chat was retired, as `next` would answer.
    pub fn held(&self, session_id: &str, task_id: &str) -> std::result::Result<KnowledgeWorkerNextResponse, String> {
        if let Some(reason) = self.finished.get() {
            return Ok(KnowledgeWorkerNextResponse::Done { reason });
        }
        let session = self.session(session_id);
        if session.as_ref().is_some_and(|session| session.retired.get()) {
            return Ok(KnowledgeWorkerNextResponse::Done { reason: KnowledgeWorkerDoneReason::SessionBudget });
        }
        if let Some(session) = session.as_ref().filter(|session| session.holds(task_id))
            && let Some(task) = self.task(task_id)
            && let Some(shown) = &task.shown
            && !task.done.get()
            && task.is_leased_to(&session.id)
        {
            return Ok(KnowledgeWorkerNextResponse::Task { task: self.view(session, &task, shown, false) });
        }
        let quoted = str16::slice(task_id, 0, 80);
        let yours = match session.and_then(|session| session.lease()) {
            Some(lease) if lease != task_id => format!(" Your task is {lease}."),
            _ => String::new(),
        };
        Err(format!(
            r#"You do not hold task "{quoted}", so it has no parts to read.{yours} Call knowledge_worker_next_task without a taskId for your task."#
        ))
    }
    /// Validates and writes one answer, then hands out the next task (see the module header).
    pub async fn submit(
        self: &Rc<Self>,
        session_id: &str,
        task_id: &str,
        answer: &str,
        signal: Option<AbortSignal>,
    ) -> Result<KnowledgeWorkerSubmitResponse> {
        let session = self.registered(session_id);
        let refused = |error: String| Ok(KnowledgeWorkerSubmitResponse::Refused { error });
        let mut task = self.task(task_id);
        if task.is_none() {
            self.rescan().await?;
            task = self.task(task_id);
        }
        let Some(task) = task else {
            return refused(format!(
                r#"There is no task "{}". Call knowledge_worker_next_task for your next task."#,
                str16::slice(task_id, 0, 80)
            ));
        };
        // A task without an envelope is one answered before this broker saw it.
        let Some(shown) = task.shown.as_ref().filter(|_| !task.done.get() && !task.writing.get()) else {
            // Answered already (by this chat's earlier call, or another chat's): nothing to redo.
            if session.holds(&task.id) {
                session.lease.replace(None);
            }
            return Ok(KnowledgeWorkerSubmitResponse::Accepted { next: self.next(session_id, signal).await? });
        };
        let envelope = &shown.envelope;
        let mut parsed = parse_worker_answer(answer);
        if let (Ok(text), Some(validate)) = (&parsed, &self.validate)
            && let Some(error) = validate(&envelope.step, &parse(text)?, &task.id)
        {
            parsed = Err(error);
        }
        let text = match parsed {
            Ok(text) => text,
            Err(error) => {
                // The chat keeps the task and redoes it.
                if !task.is_leased() {
                    task.leased_to.replace(Some(session.id.clone()));
                }
                if task.is_leased_to(&session.id) {
                    session.lease.replace(Some(task.id.clone()));
                }
                session.refusals.set(session.refusals.get() + 1);
                if session.refusals.get() >= MAX_REFUSALS && session.holds(&task.id) {
                    // This chat cannot answer it: the task goes to a fresh chat (or no more), this one ends.
                    session.retired.set(true);
                    session.gave_up.set(true);
                    self.gave_up_on(&task.id, &session.id);
                    self.drop_lease(&session);
                    self.changed();
                    return refused(format!("{error} This task goes to another worker: end your turn now."));
                }
                return refused(format!("{error} Answer with only the JSON the task's instructions ask for, then submit it again."));
            }
        };
        task.writing.set(true);
        let written = self.write_answer(&task.id, &text).await;
        task.writing.set(false);
        if let Err(error) = written {
            self.warn("knowledge inbox: an answer could not be written", json!({ "taskId": task.id, "error": error.to_string() }));
            return refused("The answer could not be stored. Submit it again.".to_owned());
        }
        task.done.set(true);
        let holder = task.leased_to.take().and_then(|holder| self.session(&holder));
        if let Some(holder) = holder.filter(|holder| holder.holds(&task.id)) {
            holder.lease.replace(None);
        }
        if session.holds(&task.id) {
            session.lease.replace(None);
        }
        session.tasks.set(session.tasks.get() + 1);
        let input_tokens = estimate_tokens(task.input.borrow().as_deref().unwrap_or(&envelope.user));
        session.tokens.set(session.tokens.get() + input_tokens + estimate_tokens(&text));
        self.answered.set(self.answered.get() + 1);
        self.index_for_reuse(&task.id, envelope).await;
        self.events.answered.emit(&InboxAnswered {
            session_id: session_id.to_owned(),
            task_id: task.id.clone(),
            step: envelope.step.clone(),
            answer: text,
        });
        self.changed();
        Ok(KnowledgeWorkerSubmitResponse::Accepted { next: self.next(session_id, signal).await? })
    }

    // Internals

    fn now_ms(&self) -> i64 {
        self.clock.now().get_time() as i64
    }
    fn warn(&self, message: &str, meta: Value) {
        if let Some(logger) = &self.logger {
            logger.warn(message, meta);
        }
    }

    /// Computes what the worker is shown (`context_for`); a context that fails costs only the context. The context gets only the room the task leaves in
    /// one worker tool result: it never puts a task in parts; a task already in parts gets at most one more part for it ([`context_room`]).
    async fn prepare(&self, task: &TaskEntry, envelope: &Rc<InboxTaskEnvelope>) {
        let mut extra: Option<String> = None;
        let room = context_room(envelope);
        if let Some(context_for) = &self.context_for
            && room > 0
        {
            match context_for(envelope.clone(), room).await {
                Ok(context) => extra = context,
                Err(error) => {
                    self.warn("knowledge inbox: a task's context could not be built", json!({ "taskId": task.id, "error": error.to_string() }));
                }
            }
        }
        // Another chat's call may have prepared it meanwhile: the first view stays.
        task.input.borrow_mut().get_or_insert_with(|| match extra {
            Some(extra) if !extra.is_empty() => format!("{}{CONTEXT_SEPARATOR}{extra}", envelope.user).into(),
            _ => envelope.user.as_str().into(),
        });
    }

    /// What the chat is shown of a task; `record` (handing it out): note the instructions as sent and count them.
    fn view(&self, session: &SessionEntry, task: &TaskEntry, shown: &Shown, record: bool) -> KnowledgeWorkerTask {
        let envelope = &shown.envelope;
        let first = session.seen.borrow().get(&shown.instructions_hash).cloned();
        let mut instructions = Some(envelope.system.clone());
        let mut same_as = None;
        match first {
            Some(first) if first != task.id => {
                instructions = None;
                same_as = Some(first);
            }
            None if record => {
                session.seen.borrow_mut().insert(shown.instructions_hash.clone(), task.id.clone());
                session.tokens.set(session.tokens.get() + estimate_tokens(&envelope.system));
            }
            _ => {}
        }
        let input = task.input.borrow().as_deref().unwrap_or(&envelope.user).to_owned();
        if record {
            let size = estimate_tokens(&input) + instructions.as_deref().map_or(0, estimate_tokens);
            if size > MAX_TASK_TOKENS {
                // myKG's chunk and batch sizes (`mykg_config.rs`) keep tasks far below this; say so if one is not.
                self.warn(
                    "knowledge inbox: a task is far larger than one worker tool result (it is shown in many parts)",
                    json!({ "taskId": task.id, "step": envelope.step, "tokens": size }),
                );
            }
        }
        KnowledgeWorkerTask {
            task_id: task.id.clone(),
            step: envelope.step.clone(),
            instructions,
            same_instructions_as: same_as,
            input,
            max_tokens: envelope.max_tokens,
            remaining: self.counts().pending,
        }
    }

    /// A chat gave up on a task while the run goes on: after `max_give_ups` chats did, it is handed out no more.
    fn gave_up_on(&self, task_id: &str, session_id: &str) {
        let Some(task) = self.task(task_id).filter(|task| !task.done.get() && self.finished.get().is_none()) else { return };
        let give_ups = {
            let mut give_ups = task.give_ups.borrow_mut();
            give_ups.insert(session_id.to_owned());
            give_ups.len()
        };
        if give_ups < self.max_give_ups || task.abandoned.get() {
            return;
        }
        task.abandoned.set(true);
        self.warn("knowledge inbox: chats keep giving up on a task; it is handed out no more this run", json!({ "taskId": task_id, "step": task.step() }));
        self.events.abandoned.emit(&InboxAbandoned { task_id: task_id.to_owned(), step: task.step().unwrap_or_default().to_owned() });
    }

    fn first_pending(&self) -> Option<Rc<TaskEntry>> {
        let tasks = self.tasks.borrow();
        let mut best: Option<(&Rc<TaskEntry>, &InboxTaskEnvelope)> = None;
        for task in tasks.values() {
            let Some(shown) = &task.shown else { continue };
            if task.done.get() || task.writing.get() || task.abandoned.get() || task.is_leased() {
                continue;
            }
            if best.is_none_or(|(_, first)| compare_tasks(&shown.envelope, first) == Ordering::Less) {
                best = Some((task, &shown.envelope));
            }
        }
        best.map(|(task, _)| task.clone())
    }

    fn drop_lease(&self, session: &SessionEntry) {
        let Some(lease) = session.lease.take() else { return };
        if let Some(task) = self.task(&lease).filter(|task| task.is_leased_to(&session.id)) {
            task.leased_to.replace(None);
        }
    }

    /// The task as the chats are shown it: the graph's own system prompt instead of myKG's (`system_prompt_for`); myKG's stays when the swap failed.
    fn shown(&self, mut envelope: InboxTaskEnvelope, task_id: &str) -> InboxTaskEnvelope {
        if let Some(system_prompt_for) = &self.system_prompt_for {
            match system_prompt_for(&envelope.system) {
                Ok(system) => envelope.system = system,
                Err(error) => self.warn(
                    "knowledge inbox: a task's prompt could not be swapped for the graph's own",
                    json!({ "taskId": task_id, "error": error.to_string() }),
                ),
            }
        }
        envelope
    }

    /// The task file `name` of `inbox`, or `None` when it does not read.
    async fn read_task(&self, inbox: &str, name: &str, id: &str) -> Option<InboxTaskEnvelope> {
        let text = self.files.read_file(&path::join(&[inbox, name])).await.ok()?;
        read_envelope(&parse(&text).ok()?, id)
    }

    async fn scan_once(&self) -> Result<()> {
        let dirs = self.dirs.borrow().clone();
        let Some(dirs) = dirs else { return Ok(()) };
        let Ok(names) = self.files.readdir(&dirs.inbox).await else { return Ok(()) };
        let mut added = false;
        for name in names {
            let Some(id) = name.strip_suffix(TASK_SUFFIX) else { continue };
            if id.is_empty() || self.tasks.borrow().contains_key(id) {
                continue;
            }
            if self.files.exists(&dirs.done(id)).await? {
                self.tasks.borrow_mut().insert(id.to_owned(), TaskEntry::new(id, None));
                continue;
            }
            let Some(envelope) = self.read_task(&dirs.inbox, &name, id).await else {
                // A task file this broker cannot read: left for a later scan (never answered blindly).
                self.warn("knowledge inbox: a task file did not read", json!({ "taskId": id }));
                continue;
            };
            let envelope = Rc::new(self.shown(envelope, id));
            let instructions_hash = crypto::sha256_hex(&envelope.system);
            let entry = TaskEntry::new(id, Some(Shown { envelope: envelope.clone(), instructions_hash }));
            self.tasks.borrow_mut().insert(id.to_owned(), entry.clone());
            if self.answer_from_reuse(&entry, &envelope).await {
                continue;
            }
            added = true;
        }
        if added {
            self.changed();
        }
        Ok(())
    }

    async fn write_answer(&self, task_id: &str, text: &str) -> Result<()> {
        let dirs = self.dirs.borrow().clone();
        let Some(dirs) = dirs else { return Err(rt::Error::new("The inbox is not attached.")) };
        let answer_path = dirs.answer(task_id);
        let answer_tmp = format!("{answer_path}.{}.tmp", crypto::random_uuid());
        self.files.write_file(&answer_tmp, &stringify(&json!({ "task_id": task_id, "answer": text }))).await?;
        self.files.rename(&answer_tmp, &answer_path).await?;
        let done_path = dirs.done(task_id);
        let done_tmp = format!("{done_path}.{}.tmp", crypto::random_uuid());
        self.files.write_file(&done_tmp, "").await?;
        self.files.rename(&done_tmp, &done_path).await
    }

    async fn load_reuse_index(&self, dirs: &Dirs) {
        let Ok(text) = self.files.read_file(&dirs.reuse_index).await else { return };
        for line in text.split('\n') {
            if str16::trim(line).is_empty() {
                continue;
            }
            // A torn last line (a crash mid-append): the rest still counts.
            let Ok(value) = parse(line) else { continue };
            let field = |key: &str| value.get(key).and_then(Value::as_str);
            if let (Some(prompt), Some(task_id)) = (field("prompt"), field("taskId"))
                && is_task_id(task_id)
            {
                // A line without a step is from when name normalization was the only reusable step. The latest answer to a prompt wins: an earlier one may
                // have been cleared for a re-link.
                self.indexed_tasks.borrow_mut().insert(task_id.to_owned());
                self.reusable.borrow_mut().insert(reuse_key(field("step").unwrap_or("normalize_names"), prompt), task_id.to_owned());
            }
        }
    }

    /// Indexes the answered tasks of reusable steps the index does not list yet (see the module header): each is read once, then listed, so a later
    /// attach reads none of them again.
    async fn index_answered_tasks(&self, dirs: &Dirs) -> Result<()> {
        let Ok(names) = self.files.readdir(&dirs.inbox).await else { return Ok(()) };
        let mut lines = String::new();
        for name in names {
            let Some(id) = name.strip_suffix(TASK_SUFFIX) else { continue };
            if !is_task_id(id) || self.indexed_tasks.borrow().contains(id) {
                continue;
            }
            if !self.files.exists(&dirs.done(id)).await? {
                continue;
            }
            let Some(envelope) = self.read_task(&dirs.inbox, &name, id).await.filter(|envelope| is_reusable(&envelope.step)) else { continue };
            let envelope = self.shown(envelope, id);
            let prompt = prompt_hash(&envelope);
            self.indexed_tasks.borrow_mut().insert(id.to_owned());
            self.reusable.borrow_mut().entry(reuse_key(&envelope.step, &prompt)).or_insert_with(|| id.to_owned());
            lines.push_str(&reuse_line(&prompt, id, &envelope.step));
        }
        if !lines.is_empty() {
            let _ = self.files.append_file(&dirs.reuse_index, &lines).await;
        }
        Ok(())
    }

    /// Records an accepted answer of a reusable step (best effort: a lost line only costs a later re-ask).
    async fn index_for_reuse(&self, task_id: &str, envelope: &InboxTaskEnvelope) {
        let dirs = self.dirs.borrow().clone();
        let Some(dirs) = dirs.filter(|_| is_reusable(&envelope.step)) else { return };
        let prompt = prompt_hash(envelope);
        let key = reuse_key(&envelope.step, &prompt);
        if self.reusable.borrow().get(&key).is_some_and(|known| known == task_id) {
            return;
        }
        self.indexed_tasks.borrow_mut().insert(task_id.to_owned());
        self.reusable.borrow_mut().insert(key, task_id.to_owned());
        let _ = self.files.append_file(&dirs.reuse_index, &reuse_line(&prompt, task_id, &envelope.step)).await;
    }

    /// A new task of a reusable step whose exact prompt was answered before: answered with that answer.
    async fn answer_from_reuse(&self, task: &TaskEntry, envelope: &InboxTaskEnvelope) -> bool {
        let dirs = self.dirs.borrow().clone();
        let Some(dirs) = dirs.filter(|_| is_reusable(&envelope.step)) else { return false };
        let source = self.reusable.borrow().get(&reuse_key(&envelope.step, &prompt_hash(envelope))).cloned();
        let Some(source) = source.filter(|source| *source != task.id) else { return false };
        let Some(answer) = self.earlier_answer(&dirs, &source, task, envelope).await else { return false };
        task.writing.set(true);
        let written = self.write_answer(&task.id, &answer).await;
        task.writing.set(false);
        if written.is_err() {
            return false;
        }
        task.done.set(true);
        self.reused.set(self.reused.get() + 1);
        true
    }

    /// The answer of the done task `source`, when it is still there and passes the check of `task`'s step.
    async fn earlier_answer(&self, dirs: &Dirs, source: &str, task: &TaskEntry, envelope: &InboxTaskEnvelope) -> Option<String> {
        if !self.files.exists(&dirs.done(source)).await.ok()? {
            return None;
        }
        let value = parse(&self.files.read_file(&dirs.answer(source)).await.ok()?).ok()?;
        let answer = value.get("answer").and_then(Value::as_str)?.to_owned();
        // An answer kept from before a stricter check (`validate`) is asked again instead.
        if let Some(validate) = &self.validate
            && validate(&envelope.step, &parse(&answer).ok()?, &task.id).is_some()
        {
            return None;
        }
        Some(answer)
    }

    fn changed(&self) {
        let wakers = self.wakers.take();
        for (_, wake) in wakers {
            wake();
        }
        self.events.change.emit(&());
    }

    /// Until something changed, `ms` passed or `signal` aborted.
    async fn wait_for_change(self: &Rc<Self>, session_id: &str, ms: i64, signal: Option<&AbortSignal>) {
        let woken = Deferred::new();
        let promise = woken.promise();
        self.waiting.borrow_mut().insert(session_id.to_owned());
        let id = self.next_waker.replace(self.next_waker.get() + 1);
        // What ends the wait early lets go of the timer and the abort listener.
        let cleanup: Rc<RefCell<Vec<Box<dyn FnOnce()>>>> = Rc::default();
        let wake: Rc<dyn Fn()> = {
            let (this, session_id, cleanup) = (Rc::downgrade(self), session_id.to_owned(), cleanup.clone());
            Rc::new(move || {
                if woken.is_settled() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.waiting.borrow_mut().shift_remove(&session_id);
                    this.wakers.borrow_mut().retain(|(waker, _)| *waker != id);
                }
                for clean in cleanup.take() {
                    clean();
                }
                woken.resolve(());
            })
        };
        let timer = {
            let wake = wake.clone();
            self.clock.set_timeout(Box::new(move || wake()), ms)
        };
        cleanup.borrow_mut().push(Box::new(move || timer.cancel()));
        self.wakers.borrow_mut().push((id, wake.clone()));
        if let Some(signal) = signal {
            let listener = signal.on_abort(move |_| wake());
            let signal = signal.clone();
            cleanup.borrow_mut().push(Box::new(move || signal.off(listener)));
        }
        // The pool counts waiting chats when it decides how many to start.
        self.events.change.emit(&());
        promise.await
    }
}

/// Removes the task files of a session's inbox (`<intermediate>/agent_inbox`) that have no `.done` (see the module header). Only while no myKG process
/// runs on the session: the caller runs it before spawning one. Answers its ids. A missing inbox clears nothing.
pub async fn clear_unanswered_tasks(intermediate_dir: &str) -> Result<Vec<String>> {
    let inbox = path::join(&[intermediate_dir, INBOX_DIR]);
    let outbox = path::join(&[intermediate_dir, OUTBOX_DIR]);
    let Ok(names) = fs::readdir(&inbox).await else { return Ok(Vec::new()) };
    let mut removed = Vec::new();
    for name in names {
        let Some(id) = name.strip_suffix(TASK_SUFFIX) else { continue };
        if id.is_empty() || NodeInboxFiles.exists(&path::join(&[&outbox, &format!("{id}.done")])).await? {
            continue;
        }
        fs::rm(&path::join(&[&inbox, &name]), fs::RmOptions::FORCE).await?;
        removed.push(id.to_owned());
    }
    Ok(removed)
}

/// Removes the answered tasks whose envelope `matches` (their `.done`, answer and task file), so myKG asks again instead of reusing the cached answer
/// (phase 2 spec, "Automatic re-linking": an unchanged entry re-linked with neighbour context). Only while no myKG process runs on the session: the
/// caller runs it before spawning one. Answers the ids removed.
pub async fn clear_answered_tasks(intermediate_dir: &str, matches: &dyn Fn(&InboxTaskEnvelope) -> bool) -> Result<Vec<String>> {
    let inbox = path::join(&[intermediate_dir, INBOX_DIR]);
    let outbox = path::join(&[intermediate_dir, OUTBOX_DIR]);
    let Ok(names) = fs::readdir(&inbox).await else { return Ok(Vec::new()) };
    let mut removed = Vec::new();
    for name in names {
        let Some(id) = name.strip_suffix(TASK_SUFFIX).filter(|id| !id.is_empty()) else { continue };
        let task_file = path::join(&[&inbox, &name]);
        let Ok(value) = fs::read_file_to_string(&task_file).await.and_then(|text| parse(&text)) else { continue };
        if !read_envelope(&value, id).is_some_and(|envelope| matches(&envelope)) {
            continue;
        }
        // `.done` first: myKG only reads an answer whose `.done` exists.
        fs::rm(&path::join(&[&outbox, &format!("{id}.done")]), fs::RmOptions::FORCE).await?;
        fs::rm(&path::join(&[&outbox, &format!("{id}.answer.json")]), fs::RmOptions::FORCE).await?;
        fs::rm(&task_file, fs::RmOptions::FORCE).await?;
        removed.push(id.to_owned());
    }
    Ok(removed)
}

fn compare_tasks(a: &InboxTaskEnvelope, b: &InboxTaskEnvelope) -> Ordering {
    str16::compare(&a.created_at, &b.created_at).then_with(|| str16::compare(&a.task_id, &b.task_id))
}

/// The envelope of task `id` in a parsed task file, its odd fields at their defaults; `None` when it has no prompt or names another task.
pub fn read_envelope(value: &Value, id: &str) -> Option<InboxTaskEnvelope> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let (system, user) = (text("system")?, text("user")?);
    if text("task_id").is_some_and(|task_id| task_id != id) {
        return None;
    }
    let number = |key: &str, default: i64| value.get(key).and_then(Value::as_f64).map_or(default, |number| number as i64);
    Some(InboxTaskEnvelope {
        task_id: id.to_owned(),
        step: text("step").unwrap_or_default().to_owned(),
        context_label: text("context_label").unwrap_or_default().to_owned(),
        system: system.to_owned(),
        user: user.to_owned(),
        max_tokens: number("max_tokens", 32000),
        timeout_seconds: number("timeout_seconds", 0),
        created_at: text("created_at").unwrap_or_default().to_owned(),
    })
}

/// A task's id is a sha256.
fn is_task_id(id: &str) -> bool {
    re!(r"^[0-9a-f]{64}$").test(id)
}

fn is_reusable(step: &str) -> bool {
    REUSABLE_STEPS.contains(&step)
}

/// What the model is shown (myKG's task id adds the label to it).
fn prompt_hash(envelope: &InboxTaskEnvelope) -> String {
    crypto::sha256_hex(format!("{}\n--user--\n{}", envelope.system, envelope.user))
}

/// A reused answer only ever answers a task of its own step.
fn reuse_key(step: &str, prompt: &str) -> String {
    format!("{step}\n{prompt}")
}

/// A line of [`REUSE_INDEX_FILE`].
fn reuse_line(prompt: &str, task_id: &str, step: &str) -> String {
    format!("{}\n", stringify(&json!({ "prompt": prompt, "taskId": task_id, "step": step })))
}

/// Between myKG's prompt and the context block in a worker's input.
const CONTEXT_SEPARATOR: &str = "\n\n";
/// The labels the worker tool puts around a task's instructions and input (`worker_task_body` in `mcp/tools/knowledge.rs`).
const VIEW_LABELS: &str = "Instructions:\n\n\nInput:\n";

/// The most a context block may take for a task (`knowledge_worker_text_size`); only its `system` and `user` count. A task that fits one worker tool
/// result gets what it leaves there, so the context never puts it in parts. A task already in parts (a Pass 2 prompt carries the whole schema: a grown one
/// alone passes one result) gets up to one more part: without it, no Pass 2 task of a large schema would ever show one.
pub fn context_room(envelope: &InboxTaskEnvelope) -> usize {
    let base = knowledge_worker_text_size(&envelope.system) + knowledge_worker_text_size(&envelope.user) + knowledge_worker_text_size(VIEW_LABELS);
    let part = KNOWLEDGE_WORKER_PART_MAX - knowledge_worker_text_size(CONTEXT_SEPARATOR);
    if base < part { part - base } else { part }
}

/// A rough token count (4 characters a token) for the session budget.
fn estimate_tokens(text: &str) -> i64 {
    str16::len(text).div_ceil(4) as i64
}

#[cfg(test)]
#[path = "inbox_test.rs"]
mod inbox_test;
