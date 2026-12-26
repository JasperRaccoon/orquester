//! Port of apps/daemon/src/workflows/daemon-wiring.ts
//!
//! Automated workflows: the whole runtime as the daemon wires it (spec §2 "Wiring in startDaemon"): the engine runtime (factory.rs) with the
//! agent executor and the account preview, the schedule trigger and the git poller on top of the engine (a `TriggerHost`), and the ONE summary
//! builder every `workflow.upserted` and the list route share. The end-to-end tests call it with the same stores on a temp appdir.
//!
//! Order (the invariants the daemon relies on):
//!   1. [`create_workflow_daemon`] right after the stores load: nothing runs yet.
//!   2. [`WorkflowDaemon::start`] after `agent_chat.init()` and once the unix app exists: the engine gets the daemon's own client, resumes every
//!      unfinished run (§5.8), starts its queue and sweepers, then the scheduler (boot catch-up, §6.1) and the poller (first polls spread over
//!      10 s, §6.2).
//!   3. [`WorkflowDaemon::stop`] FIRST on shutdown: triggers, then the engine (which persists and kills nothing: the sandbox children are
//!      detached and survive, §5.8); the stores flush after it.
//!
//! The summary is built here and never delegates to `engine.summarize`: the routes' `summarize_workflow` delegates TO the engine, which calls
//! this builder; a builder that called back would recurse (the engine refuses the loop and fails).
//!
//! Trigger state changes without a definition change (a scheduler reconcile computing `next_run_at` after the edit's own `workflow.upserted`
//! went out, a poll starting or stopping to fail): a small watcher republishes `workflow.upserted` when a workflow's (next_run_at, last_error)
//! moved, after every definition change once the scheduler settled, and every [`TRIGGER_STATE_CHECK_MS`]. Never on `last_poll_at` alone, which
//! moves every minute per trigger.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{Workflow, WorkflowSummary};
use orq_boxes_remote_2::boxes::remote::exec::sandbox::BoxSandboxDeps;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_root_3::broadcaster::EventPublisher;
use orq_workflows_1::workflows::contracts::{AccountsReader, ClockTimer, UsageReader, WorkflowLogger};
use orq_workflows_1::workflows::notifier::WorkflowPushSender;
use orq_workflows_1::workflows::prompt_renderer::SavedPromptLookup;
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_2::workflows::summary::TriggerState;
use orq_workflows_3::workflows::factory::{WorkflowGit, WorkflowRuntime};
use orq_workflows_agent_3::workflows::agent::validation_catalog::ValidationCatalog;
use orq_workflows_triggers_1::workflows::triggers::git_poller::{GitPoller, GitRemoteReader};
use orq_workflows_triggers_1::workflows::triggers::repo_resolve::{ReadWorkspaceMeta, RepoGit};
use orq_workflows_triggers_1::workflows::triggers::scheduler::Scheduler;
use rt::Result;
use rt::events::Subscription;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct ConsoleWorkflowLogger;
impl WorkflowLogger for ConsoleWorkflowLogger {
    fn debug(&self, _msg: &str, _meta: Value) {}
    fn info(&self, msg: &str, meta: Value) {
        rt::console::log(&log_line(msg, &meta));
    }
    fn warn(&self, msg: &str, meta: Value) {
        rt::console::warn(&log_line(msg, &meta));
    }
    fn error(&self, msg: &str, meta: Value) {
        rt::console::error(&log_line(msg, &meta));
    }
}

/// A null `meta` is TS's absent one.
fn log_line(msg: &str, meta: &Value) -> String {
    if meta.is_null() { format!("[workflows] {msg}") } else { format!("[workflows] {msg} {}", rt::json::stringify(meta)) }
}

/// TS `consoleWorkflowLogger`, the daemon's log: one `[workflows]` line per message, its meta as JSON. Debug lines are dropped.
pub fn console_workflow_logger() -> Rc<dyn WorkflowLogger> {
    Rc::new(ConsoleWorkflowLogger)
}

/// How often the trigger-state watcher looks for a moved `next_run_at` / `last_error`.
const TRIGGER_STATE_CHECK_MS: i64 = 15_000;

/// The daemon's GitService as the workflows use it ([`WorkflowGit`] and `remote_url`): [`WorkflowDaemonDeps::git`]. Every type with both halves
/// is one.
pub trait WorkflowDaemonGit: WorkflowGit + RepoGit {}
impl<T: WorkflowGit + RepoGit> WorkflowDaemonGit for T {}

/// What [`create_workflow_daemon`] runs on.
#[derive(Clone)]
pub struct WorkflowDaemonDeps {
    pub service: Rc<WorkflowService>,
    pub secrets: Rc<WorkflowSecretsService>,
    pub run_store: Rc<FileRunStore>,
    pub state: Rc<WorkflowStateStore>,
    pub broadcaster: Rc<dyn EventPublisher>,
    /// Synchronous: the usage service's latest cached reading (no I/O).
    pub usage: Rc<dyn UsageReader>,
    /// Managed agent accounts (the agent-accounts store).
    pub accounts: Rc<dyn AccountsReader>,
    /// The daemon's GitService.
    pub git: Rc<dyn WorkflowDaemonGit>,
    /// `AccountsService`: `ls_remote`, `list_pull_requests`, `list_releases`.
    pub git_remote: Rc<dyn GitRemoteReader>,
    /// A workspace's `workspaces.json` side-table entry, by NAME (its `git_account_id`).
    pub read_workspace_meta: ReadWorkspaceMeta,
    /// The saved-prompts service (`get(id)`).
    pub saved_prompts: SavedPromptLookup,
    /// Getters: `PUT /api/config/daemon` moves both in place.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
    /// `<appdir>/tmp`: the sandbox attempts' TMPDIR.
    pub appdir_tmp: Option<String>,
    /// boxes: the box registry/hub for box projects' blocks (Ephemeral AI VMs spec §8.8). Absent = host only.
    pub box_sandbox: Option<BoxSandboxDeps>,
    /// `None` disables pushes.
    pub push: Option<Rc<dyn WorkflowPushSender>>,
    pub logger: Rc<dyn WorkflowLogger>,
}

/// What the daemon, its `events` and the callbacks handed to the runtime share (the closure of TS's `createWorkflowDaemon`). It exists before
/// the runtime, whose `publish` and `summarize` it answers; the triggers, built on the runtime's engine, are set once they exist.
struct Shared {
    service: Rc<WorkflowService>,
    run_store: Rc<FileRunStore>,
    broadcaster: Rc<dyn EventPublisher>,
    logger: Rc<dyn WorkflowLogger>,
    scheduler: RefCell<Option<Rc<Scheduler>>>,
    poller: RefCell<Option<Rc<GitPoller>>>,
    /// What `validation_catalog` reads through; `None` before `start`.
    attached_api: Rc<RefCell<Option<Rc<dyn DaemonApi>>>>,
    /// workflowId → the (nodeId, nextRunAt, lastError) + errors fingerprint last published.
    published: RefCell<IndexMap<String, String>>,
    watcher_stopped: Cell<bool>,
    watcher_timer: RefCell<Option<ClockTimer>>,
    /// The definition listeners and the catalogue's event listener.
    unsubscribe_definitions: RefCell<Vec<Subscription>>,
    started: Cell<bool>,
    stopped: Cell<bool>,
}

/// The daemon's workflows. Shared as `Rc<WorkflowDaemon>`.
pub struct WorkflowDaemon {
    pub runtime: Rc<WorkflowRuntime>,
    pub scheduler: Rc<Scheduler>,
    pub poller: Rc<GitPoller>,
    /// The broadcaster the definition events go out on (`publish_workflow_events`): the daemon's own, with each `workflow.upserted` noted by
    /// the trigger-state watcher so it does not say the same twice.
    pub events: Rc<dyn EventPublisher>,
    /// The agent catalogue validation checks chains against (`unknown_agent` / `unknown_model`): the store's `agent_catalog` reads `current()`,
    /// the write routes await `ready()`. Reads through the client `start` is handed; nothing before.
    pub validation_catalog: Rc<dyn ValidationCatalog>,
    shared: Rc<Shared>,
}

impl WorkflowDaemon {
    /// The rail row: the ONE builder (never `summarize_workflow`, which delegates back to the engine).
    pub fn summarize(&self, workflow: &Rc<Workflow>) -> WorkflowSummary {
        todo!()
    }

    /// Live trigger state of one trigger node (schedule: `next_run_at`; git: `last_poll_at` / `last_error`).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<TriggerState> {
        todo!()
    }

    /// After `agent_chat.init()`, with the daemon's own client: resume, run, then arm the triggers. Fails only when the runtime does not start;
    /// a second call, or one after `stop`, does nothing.
    pub async fn start(&self, api: Rc<dyn DaemonApi>) -> Result<()> {
        todo!()
    }

    /// Fast: triggers, the watcher, then the engine (which kills nothing). Stores are the caller's to flush.
    pub async fn stop(&self) -> Result<()> {
        todo!()
    }
}

/// The workflows over `deps`: nothing runs before [`WorkflowDaemon::start`].
pub fn create_workflow_daemon(deps: WorkflowDaemonDeps) -> Rc<WorkflowDaemon> {
    todo!()
}
