//! Port of apps/daemon/src/knowledge/linking/workers.ts
//!
//! Knowledge Graph linking: the worker chats that answer myKG's inbox (spec "Indexing on the subscription").
//!
//! Every LLM call myKG needs is answered inside an ordinary Orquester agent chat running the real Claude Code CLI on one of the user's accounts: never a proxy,
//! a gateway or a raw completion. The pool runs up to `concurrency` of them for one linking run:
//!
//! - it starts a chat only when the inbox has a task no running chat will pick up (`InboxBroker::demand`), so an empty inbox costs nothing;
//! - each chat loops through the two worker tools inside ONE turn and ends it when the broker says `done` (its budget, or the run ended); the pool then closes it
//!   and starts a fresh one while tasks remain: the cost per task stays flat;
//! - a chat that hits a usage limit (or a refused sign-in) cools its account down through the workflow Agent block's failover (`workflows/agent/failover.rs`) and
//!   the next start picks another account; when no account is left the pool pauses until the earliest reset (`resumes_at`) and says so;
//! - a chat that ends or fails has its lease released, so another chat answers its task;
//! - repeated failures to start or run a chat (no task answered, or a task given up on: the chat ended its turn holding it, or kept giving answers that do not
//!   parse) stop the pool with an error, so a task no chat can answer never starts chat after chat.
//!
//! The chats themselves are behind [`WorkerSessionPort`] (`daemon_workers.rs`: the daemon's own session create, the same way the Agent block creates its chats);
//! tests use a fake. TS's type parameter (the port's own candidate type) is [`WorkerCandidate::agent`] here.
use super::inbox::{InboxBroker, KnowledgeLinkingLogger};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgePauseReason, KnowledgeTokenCount};
use orq_config_3::config_pkg::{AccountCooldownReason, KnowledgeWorkerRecord};
use orq_workflows_1::workflows::contracts::Clock;
use orq_workflows_agent_1::workflows::agent::failover::{AgentCandidate, FailoverMemory};
use rt::abort::AbortSignal;
use rt::{ErrorClass, Promise, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// The account (and model) one worker chat runs on. Opaque to the pool.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerCandidate {
    pub account_id: String,
    pub account_label: Option<String>,
    pub model: String,
    /// What the daemon's port chose it from (TS `DaemonWorkerCandidate.agent`); `None` from another port.
    pub agent: Option<AgentCandidate>,
}

rt::string_enum! {
    /// Why no account can run a worker chat now.
    pub enum WorkerPauseReason { UsageLimit = "usage-limit", NoAccount = "no-account" }
}
impl From<WorkerPauseReason> for KnowledgePauseReason {
    fn from(reason: WorkerPauseReason) -> Self {
        match reason {
            WorkerPauseReason::UsageLimit => KnowledgePauseReason::UsageLimit,
            WorkerPauseReason::NoAccount => KnowledgePauseReason::NoAccount,
        }
    }
}

/// No account for the next chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerPause {
    pub reason: WorkerPauseReason,
    /// The earliest reset, when known.
    pub resumes_at: Option<String>,
    pub message: String,
}

/// What [`WorkerSessionPort::pick`] answers.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerPick {
    Chosen(WorkerCandidate),
    None(WorkerPause),
}

/// The account ran out (`UsageLimit`), or its sign-in was refused (`Auth`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerLimit {
    pub reason: AccountCooldownReason,
    pub resets_at: Option<String>,
    pub message: String,
}

/// How a chat's work ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerOutcome {
    /// The chat's turn ended normally (the broker told it `done`).
    Done,
    /// Fail over to another account.
    Limit(WorkerLimit),
    Failed { message: String },
    Closed,
    Cancelled,
}

/// Returned by `start` when no account can help (e.g. the indexer profile cannot be prepared).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerStartError {
    pub message: String,
    /// Every start would fail the same way: the pool stops with this error.
    pub fatal: bool,
}
impl WorkerStartError {
    /// `new WorkerStartError(message, fatal)`.
    pub fn new(message: impl Into<String>, fatal: bool) -> Self {
        Self { message: message.into(), fatal }
    }
}
impl ErrorClass for WorkerStartError {
    fn name(&self) -> Cow<'static, str> {
        "WorkerStartError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("fatal".to_owned(), self.fatal.into())])
    }
}

/// The worker chats. `memory` is the run's failover memory, shared by its chats: never hold a borrow of it across an await.
#[async_trait(?Send)]
pub trait WorkerSessionPort {
    /// The account to start the next chat on (failover-aware). `busy`: this pool's chats running or starting, by account id, so the chats spread over the
    /// accounts.
    async fn pick(&self, memory: &RefCell<FailoverMemory>, busy: &IndexMap<String, i64>) -> Result<WorkerPick>;
    /// Creates the chat and sends its first turn; its session id. Fails with a [`WorkerStartError`].
    async fn start(&self, candidate: &WorkerCandidate, run_id: &str, memory: &RefCell<FailoverMemory>) -> Result<String>;
    /// Until the chat's work ends (or `signal` aborts: `Cancelled`).
    async fn watch(&self, session_id: &str, signal: AbortSignal) -> Result<WorkerOutcome>;
    /// Cools the candidate's account down after a limit (shared with the workflows).
    async fn cool_down(&self, candidate: &WorkerCandidate, memory: &RefCell<FailoverMemory>, outcome: &WorkerLimit) -> Result<()>;
    /// Tokens the chat's turns used (provider-reported; 0 when unknown). Read it BEFORE `stop`: closing the tab deletes the chat and its usage; and AFTER
    /// `interrupt`: a running turn reports its usage when it ends.
    async fn usage(&self, session_id: &str) -> Result<KnowledgeTokenCount>;
    /// Interrupts the chat's turn and resolves once it ended (through the chat's own events, never a fixed wait; bounded), so its usage is recorded.
    async fn interrupt(&self, session_id: &str);
    /// Ends the chat: interrupts its turn when asked, then closes (deletes) the tab.
    async fn stop(&self, session_id: &str, interrupt: bool);
    /// A chat from before a restart still has a turn running (it may ask for work again).
    async fn is_running(&self, session_id: &str) -> Result<bool>;
}

/// What a pool tells its run.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerPoolEvent {
    Worker { record: KnowledgeWorkerRecord },
    Tokens { session_id: String, tokens: KnowledgeTokenCount },
    Paused(WorkerPause),
    Resumed,
    Error { message: String },
}

/// Options of [`WorkerPool::new`].
#[derive(Clone)]
pub struct WorkerPoolOptions {
    pub port: Rc<dyn WorkerSessionPort>,
    pub broker: Rc<InboxBroker>,
    pub run_id: String,
    pub concurrency: i64,
    pub clock: Rc<dyn Clock>,
    pub on_event: Rc<dyn Fn(WorkerPoolEvent)>,
    /// Wait before trying again with no account and no known reset (5 min).
    pub retry_ms: Option<i64>,
    /// Chats in a row that ended or failed without answering a task before the pool gives up (3).
    pub max_consecutive_failures: Option<i64>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
}

const DEFAULT_RETRY_MS: i64 = 5 * 60_000;
const START_RETRY_MS: i64 = 5_000;

/// The worker chats of one run; see the module header.
pub struct WorkerPool {
    options: WorkerPoolOptions,
}
impl WorkerPool {
    /// Follows the broker's events from now on; `reconcile` starts the first chats.
    pub fn new(options: WorkerPoolOptions) -> Rc<Self> {
        todo!()
    }
    /// Worker chats running or starting.
    pub fn size(&self) -> usize {
        todo!()
    }
    pub fn is_paused(&self) -> bool {
        todo!()
    }
    pub fn set_concurrency(self: &Rc<Self>, concurrency: i64) {
        todo!()
    }
    /// Chats a previous daemon process started for this run: watched again when still working, else closed.
    pub async fn adopt(self: &Rc<Self>, records: &[KnowledgeWorkerRecord]) {
        todo!()
    }
    /// Starts chats while tasks wait for one (see the module header).
    pub fn reconcile(self: &Rc<Self>) {
        todo!()
    }
    /// The run ended: resolves once no chat runs or starts, or after `timeout_ms` (then the rest are stopped). Either way the pool is done: no pause or retry
    /// timer, nor its broker listener, outlives it.
    pub fn settle(self: &Rc<Self>, timeout_ms: i64) -> Promise<()> {
        todo!()
    }
    /// Ends every chat (interrupted, closed) and starts no more. It runs whether or not the promise is awaited.
    pub fn stop(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
    /// The daemon is stopping: stop watching and starting, but leave the chats alone: they live in the agent host, and the next start adopts them (`adopt`).
    pub fn detach(&self) {
        todo!()
    }
}
