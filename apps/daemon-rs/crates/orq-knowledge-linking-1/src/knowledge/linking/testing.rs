//! Port of apps/daemon/src/knowledge/linking/testing.ts
//!
//! Test doubles for the linking module: a fake worker-chat port whose "chats" work the inbox the way a real worker does (next → answer → submit … until done),
//! with per-account behaviour (a usage limit after N tasks, an invalid first answer), and helpers to write myKG-style task files.
use super::inbox::InboxBroker;
use super::runner::SpawnMykg;
use super::workers::{WorkerCandidate, WorkerLimit, WorkerOutcome, WorkerPick, WorkerSessionPort};
use crate::knowledge::ports::KnowledgeRuntime;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{KnowledgeTokenCount, KnowledgeWorkerNextResponse, KnowledgeWorkerSubmitResponse, KnowledgeWorkerTask};
use orq_workflows_agent_1::workflows::agent::failover::FailoverMemory;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// How the chats of one account behave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeAccountBehaviour {
    /// After this many accepted answers the chat reports a usage limit (resetting at `resets_at`).
    pub limit_after: Option<usize>,
    pub resets_at: Option<String>,
    /// The chat's first answer is prose (refused), then it answers properly.
    pub invalid_first: bool,
}

/// A task's `input` as a chat was shown it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeWorkerInput {
    pub step: String,
    pub input: String,
}

/// One fake chat.
pub struct FakeWorkerSession {
    pub id: String,
    pub account_id: String,
    pub run_id: String,
    pub answered: RefCell<Vec<String>>,
    pub refused: Cell<i64>,
    pub seen_instructions: RefCell<Vec<Option<String>>>,
    /// Every task's input, in order.
    pub inputs: RefCell<Vec<FakeWorkerInput>>,
    /// `Some`: closed; true: its turn was interrupted first (by `interrupt` or `stop`).
    pub stopped: Cell<Option<bool>>,
    /// The usage of the turn still running: reported (by `usage`) only once that turn ends.
    pub running_turn: Cell<Option<KnowledgeTokenCount>>,
    /// Usage of turns that ended beside the answers (an interrupted turn's).
    pub ended_turns: Cell<KnowledgeTokenCount>,
    pub interrupted: Cell<bool>,
    on_end: Rc<dyn Fn(WorkerOutcome)>,
}
impl FakeWorkerSession {
    /// The chat's work ends with `outcome` (the first one counts).
    pub fn end(&self, outcome: WorkerOutcome) {
        (self.on_end)(outcome)
    }
}

/// What a fake chat answers a task with.
pub type AnswerFor = Rc<dyn Fn(&KnowledgeWorkerTask) -> String>;

/// A plausible myKG answer: Pass 2 extractions name the entry file of the task input; a pair check is consistent.
pub fn default_answer(task: &KnowledgeWorkerTask) -> String {
    todo!()
}

/// Calls a chat's tools go through (the service's worker methods, or a broker).
#[async_trait(?Send)]
pub trait FakeWorkerTools {
    async fn next(&self, session_id: &str) -> Result<KnowledgeWorkerNextResponse>;
    async fn submit(&self, session_id: &str, task_id: &str, answer: &str) -> Result<KnowledgeWorkerSubmitResponse>;
}

rt::string_enum! {
    /// `Auto`: chats work the inbox; `Manual`: the test drives them (`end`).
    pub enum FakeWorkerMode { Auto = "auto", Manual = "manual" }
}

/// `port.coolDowns[i]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeCoolDown {
    pub account_id: String,
    pub resets_at: Option<String>,
}

/// The optional arguments of TS's `new FakeWorkerPort(…)`.
#[derive(Clone, Default)]
pub struct FakeWorkerPortOptions {
    pub behaviour: IndexMap<String, FakeAccountBehaviour>,
    /// [`default_answer`] by default.
    pub answer_for: Option<AnswerFor>,
    /// `broker`'s own calls by default.
    pub tools: Option<Rc<dyn FakeWorkerTools>>,
}

/// The fake worker chats. The fields are the test's to read and change.
pub struct FakeWorkerPort {
    pub accounts: Vec<String>,
    pub now: Rc<dyn Fn() -> Date>,
    pub behaviour: RefCell<IndexMap<String, FakeAccountBehaviour>>,
    pub answer_for: AnswerFor,
    /// Set after construction where the tools need the port's own service.
    pub tools: RefCell<Option<Rc<dyn FakeWorkerTools>>>,
    pub sessions: RefCell<Vec<Rc<FakeWorkerSession>>>,
    pub cool_downs: RefCell<Vec<FakeCoolDown>>,
    /// Account id → until when it is limited (ms).
    pub limited: RefCell<IndexMap<String, i64>>,
    /// Starts that fail (non-fatal) before one succeeds.
    pub fail_starts: Cell<i64>,
    /// Every `start` fails with this error (TS tests replace `port.start`).
    pub start_error: RefCell<Option<Error>>,
    pub mode: Cell<FakeWorkerMode>,
    pub broker: RefCell<Option<Rc<dyn Fn() -> Option<Rc<InboxBroker>>>>>,
    pub running: RefCell<IndexSet<String>>,
    /// The pool's chats by account that each pick was given.
    pub busy_seen: RefCell<Vec<IndexMap<String, i64>>>,
    /// `interrupt`, `usage` and `stop` calls in order (`interrupt:<id>`, `usage:<id>`, `stop:<id>`).
    pub calls: RefCell<Vec<String>>,
    /// Usage of chats this port did not start (a previous daemon's), until they are stopped.
    pub foreign_usage: RefCell<IndexMap<String, KnowledgeTokenCount>>,
}
impl FakeWorkerPort {
    /// `new FakeWorkerPort(accounts, now, behaviour, answerFor, tools)`.
    pub fn new(accounts: Vec<String>, now: Rc<dyn Fn() -> Date>, options: FakeWorkerPortOptions) -> Rc<Self> {
        todo!()
    }
}
/// Usage is like the daemon's port: a stopped chat's tab is deleted, and its turns' usage with it; a turn still running has not reported its usage yet.
#[async_trait(?Send)]
impl WorkerSessionPort for FakeWorkerPort {
    async fn pick(&self, memory: &RefCell<FailoverMemory>, busy: &IndexMap<String, i64>) -> Result<WorkerPick> {
        todo!()
    }
    async fn start(&self, candidate: &WorkerCandidate, run_id: &str, memory: &RefCell<FailoverMemory>) -> Result<String> {
        todo!()
    }
    async fn watch(&self, session_id: &str, signal: AbortSignal) -> Result<WorkerOutcome> {
        todo!()
    }
    async fn cool_down(&self, candidate: &WorkerCandidate, memory: &RefCell<FailoverMemory>, outcome: &WorkerLimit) -> Result<()> {
        todo!()
    }
    async fn usage(&self, session_id: &str) -> Result<KnowledgeTokenCount> {
        todo!()
    }
    async fn interrupt(&self, session_id: &str) {
        todo!()
    }
    async fn stop(&self, session_id: &str, interrupt: bool) {
        todo!()
    }
    async fn is_running(&self, session_id: &str) -> Result<bool> {
        todo!()
    }
}

/// myKG's task id (`AgentAdapter._make_task_id`).
pub fn mykg_task_id(system: &str, user: &str, context: &str) -> String {
    todo!()
}

/// The task [`write_mykg_task`] writes.
#[derive(Clone, Copy, Debug, Default)]
pub struct MykgTaskInput<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub step: &'a str,
    pub context: &'a str,
    pub created_at: &'a str,
}

/// Writes a task envelope into an inbox as myKG does (temp + rename); its id.
pub async fn write_mykg_task(inbox: &str, input: MykgTaskInput<'_>) -> Result<String> {
    todo!()
}

/// The fake `mykg extract-graph` (`fixtures/fake-mykg.mjs`).
pub static FAKE_MYKG: LazyLock<String> = LazyLock::new(|| rt::testing::fixture_path("knowledge/linking/fixtures/fake-mykg.mjs"));

/// Runs the fake myKG with Node, whatever binary path the runner was given.
pub fn fake_spawn() -> SpawnMykg {
    Rc::new(|_file, args, options| {
        let args: Vec<&str> = std::iter::once(FAKE_MYKG.as_str()).chain(args.iter().map(String::as_str)).collect();
        rt::process::spawn(&rt::process::node_path(), &args, options)
    })
}

/// A runtime that names no real file.
pub static FAKE_RUNTIME: LazyLock<KnowledgeRuntime> = LazyLock::new(|| KnowledgeRuntime {
    mykg_version: "0.4.10".to_owned(),
    mykg_bin: "/plugin/runtime/versions/0.4.10/venv/bin/mykg".to_owned(),
    python_bin: "/plugin/runtime/versions/0.4.10/venv/bin/python".to_owned(),
    embedding_model_dir: "/plugin/runtime/model".to_owned(),
    embedding_model_id: "Xenova/all-MiniLM-L6-v2".to_owned(),
    embedding_dimensions: 384,
    tiktoken_cache_dir: "/plugin/runtime/versions/0.4.10/tiktoken".to_owned(),
    ..KnowledgeRuntime::default()
});
