//! Port of apps/daemon/src/knowledge/linking/daemon-workers.ts
//!
//! Knowledge Graph linking: worker chats through the daemon's own API (`DaemonApi`), exactly the way the workflow Agent block starts its unattended
//! chats (`workflows/agent/create.rs`, `executor.rs`): `POST /api/sessions` with
//!
//! - `kind: "agent-chat"`, `refId: "claude"`, an EXPLICIT `accountId` (the selection's), the indexing model, `runtimeMode: "full-access"`,
//!   `unattended: true`;
//! - `owner: {kind: "knowledge-indexer", runId}`: the session is the plugin's (never pushed, never a recent project, its usage-limit recovery left to
//!   this pool, hidden from the sidebar because its project is no project);
//! - `projectPath` = `cwd` = the plugin's empty workers dir (no project files, no CLAUDE.md);
//! - `profileId` = the managed "Knowledge indexer" profile (no items, no built-in tools).
//!
//! Then one turn (`KNOWLEDGE_WORKER_PROMPT`); the chat works through the worker tools inside it. Accounts come from the Agent block's selection and
//! failover (`select.rs`, `failover.rs`) over the settings' account policy (`KnowledgeSettings::account_policy`: strategy, allow-list or fixed order,
//! System login, usage caps, unknown usage; a legacy `accountId` read as its policy), with the workflows' shared cooldowns. The watch is the Agent
//! block's unattended watcher (`watch.rs`); an open question or approval (none is expected) is answered the way a workflow answers it.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{KnowledgeSettings, KnowledgeTokenCount};
use orq_chat_client_1::chat_client::DaemonApi;
use orq_knowledge_linking_1::knowledge::linking::inbox::KnowledgeLinkingLogger;
use orq_knowledge_linking_1::knowledge::linking::workers::{WorkerCandidate, WorkerLimit, WorkerOutcome, WorkerPick, WorkerSessionPort};
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use orq_workflows_agent_1::workflows::agent::failover::FailoverMemory;
use orq_workflows_agent_2::workflows::agent::classify::AgentBaseline;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// The indexing model when the settings name none (a Sonnet-class model).
const DEFAULT_KNOWLEDGE_MODEL: &str = "sonnet";
/// A worker's turn never runs this long; past it the chat is treated as failed.
const WATCH_DEADLINE_MS: i64 = 24 * 60 * 60_000;
/// How long an interrupted turn may take to end (the session's events end the wait sooner).
const INTERRUPT_WAIT_MS: i64 = 60_000;

/// The candidate this port picks: a [`WorkerCandidate`] whose `agent` is set.
pub type DaemonWorkerCandidate = WorkerCandidate;

/// Dependencies of [`create_daemon_worker_sessions`].
#[derive(Clone)]
pub struct DaemonWorkerSessionsDeps {
    /// The always-on unix-socket app's client (`create_internal_daemon_api`).
    pub api: Rc<dyn DaemonApi>,
    pub accounts: Rc<dyn AccountsReader>,
    pub usage: Rc<dyn UsageReader>,
    /// The workflows' shared cooldown store: a limit hit here cools the account for them too.
    pub cooldowns: Rc<dyn CooldownStore>,
    pub clock: Rc<dyn Clock>,
    /// Read again for every pick.
    pub settings: Rc<dyn Fn() -> KnowledgeSettings>,
    /// `knowledge_workers_dir(appdir)`, created by the caller.
    pub work_dir: String,
    /// Ensures the managed "Knowledge indexer" profile; answers its id.
    pub ensure_profile: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>,
    pub logger: Option<Rc<dyn KnowledgeLinkingLogger>>,
}

struct DaemonWorkerSessions {
    deps: DaemonWorkerSessionsDeps,
    /// Each chat's state before its turn was sent, by session id.
    baselines: RefCell<IndexMap<String, AgentBaseline>>,
}

/// The pool's port onto real chats of this daemon.
pub fn create_daemon_worker_sessions(deps: DaemonWorkerSessionsDeps) -> Rc<dyn WorkerSessionPort> {
    Rc::new(DaemonWorkerSessions { deps, baselines: RefCell::default() })
}

#[async_trait(?Send)]
impl WorkerSessionPort for DaemonWorkerSessions {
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
