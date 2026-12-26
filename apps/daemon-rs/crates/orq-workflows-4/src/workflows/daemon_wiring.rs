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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{EventMessage, WORKFLOWS_CHANNEL, Workflow, WorkflowSummary, WorkflowUpsertedPayload, WorkflowsEventType, is_trigger_type};
use orq_boxes_remote_2::boxes::remote::exec::sandbox::BoxSandboxDeps;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_root_3::broadcaster::EventPublisher;
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, ClockTimer, UsageReader, WorkflowLogger};
use orq_workflows_1::workflows::notifier::WorkflowPushSender;
use orq_workflows_1::workflows::prompt_renderer::SavedPromptLookup;
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_2::workflows::summary::{TriggerState, WorkflowSummaryDeps, build_workflow_summary, summary_errors_of};
use orq_workflows_3::workflows::factory::{WorkflowGit, WorkflowRuntime, WorkflowRuntimeDeps, create_workflow_runtime, real_clock};
use orq_workflows_agent_1::workflows::agent::cooldowns::create_cooldown_store;
use orq_workflows_agent_3::workflows::agent::validation_catalog::{ValidationCatalog, ValidationCatalogOptions, create_validation_catalog};
use orq_workflows_triggers_1::workflows::triggers::clock::system_trigger_clock;
use orq_workflows_triggers_1::workflows::triggers::git_poller::{GitPoller, GitPollerDeps, GitRemoteReader, create_git_poller};
use orq_workflows_triggers_1::workflows::triggers::repo_resolve::{ReadWorkspaceMeta, RepoGit, RepoResolverDeps, create_repo_resolver};
use orq_workflows_triggers_1::workflows::triggers::scheduler::{Scheduler, SchedulerDeps, create_scheduler};
use rt::Result;
use rt::events::Subscription;
use serde_json::{Value, json};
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
    trigger_clock: Rc<dyn Clock>,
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

/// A field as `JSON.stringify` of `[value.field ?? null]` prints it.
fn field(value: &Value, name: &str) -> Value {
    value.get(name).cloned().unwrap_or_default()
}

/// The errors' part of a fingerprint: `errors` is a row's `errors`, null when it has none.
fn errors_print(error_count: Value, errors: &Value) -> Value {
    let problems = errors.as_array().into_iter().flatten();
    std::iter::once(error_count)
        .chain(problems.map(|problem| ["code", "nodeId", "field", "message"].into_iter().map(|name| field(problem, name)).collect()))
        .collect()
}

// The trigger-state watcher. It also re-judges each definition against the validation context as it stands, the agent catalogue above all, which
// moves without an edit (a provider probed, a CLI updated): a row whose errors changed goes out again, so the rail's problem chip follows the
// catalogue. Reading the context is what refreshes a stale catalogue reading (`current()`), so this also keeps it fresh.
impl Shared {
    fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<TriggerState> {
        let (scheduler, poller) = (self.scheduler.borrow().clone(), self.poller.borrow().clone());
        let schedule = scheduler.and_then(|scheduler| scheduler.trigger_state(workflow_id, node_id));
        let git = poller.and_then(|poller| poller.trigger_state(workflow_id, node_id));
        if schedule.is_none() && git.is_none() {
            return None;
        }
        let (last_poll_at, last_error) = git.map(|git| (git.last_poll_at, git.last_error)).unzip();
        Some(TriggerState { next_run_at: schedule.map(|schedule| schedule.next_run_at), last_poll_at, last_error })
    }

    fn summarize(self: &Rc<Self>, workflow: &Rc<Workflow>) -> WorkflowSummary {
        let this = self.clone();
        let deps = WorkflowSummaryDeps {
            run_store: self.run_store.clone(),
            trigger_state: Some(Rc::new(move |workflow_id, node_id| this.trigger_state(workflow_id, node_id))),
            project_name: None,
            validation: Some(self.service.validation_options(Some(&workflow.id))),
            now: None,
        };
        build_workflow_summary(workflow, &deps)
    }

    fn fingerprint_of(&self, workflow: &Rc<Workflow>, live: bool) -> String {
        let mut parts: Vec<Value> = Vec::new();
        for node in workflow.nodes.iter().filter(|node| is_trigger_type(node.node_type())) {
            let current = if live { self.trigger_state(&workflow.id, &node.id) } else { None }.unwrap_or_default();
            parts.push(json!([node.id, current.next_run_at.flatten(), current.last_error.flatten()]));
        }
        let errors = summary_errors_of(workflow, &self.service.validation_options(Some(&workflow.id)));
        parts.push(errors_print(json!(errors.error_count), &rt::json::to_value(&errors.errors)));
        rt::json::stringify(&parts)
    }

    fn note(&self, workflow_id: &str, fingerprint: String) {
        self.published.borrow_mut().insert(workflow_id.to_owned(), fingerprint);
    }

    /// A summary that goes out, by [`Self::fingerprint_of`]'s format. Whatever is no summary is left alone.
    fn note_summary(&self, summary: &Value) {
        let (Some(Value::String(id)), Some(Value::Array(triggers))) = (summary.get("id"), summary.get("triggers")) else { return };
        let mut parts: Vec<Value> = Vec::new();
        for trigger in triggers {
            parts.push(json!([field(trigger, "nodeId"), field(trigger, "nextRunAt"), field(trigger, "lastError")]));
        }
        parts.push(errors_print(field(summary, "errorCount"), &field(summary, "errors")));
        self.note(id, rt::json::stringify(&parts));
    }

    fn publish(&self, r#type: &str, payload: Value) {
        if r#type == WorkflowsEventType::WorkflowUpserted.as_str()
            && let Some(summary) = payload.get("workflow")
        {
            self.note_summary(summary);
        }
        self.broadcaster.publish(WORKFLOWS_CHANNEL, r#type, payload);
    }

    fn check_trigger_state(self: &Rc<Self>) {
        let mut live: IndexSet<String> = IndexSet::new();
        for workflow in self.service.list() {
            live.insert(workflow.id.clone());
            let now = self.fingerprint_of(&workflow, true);
            let published = self.published.borrow().get(&workflow.id).cloned();
            let before = published.unwrap_or_else(|| self.fingerprint_of(&workflow, false));
            if now == before {
                continue;
            }
            self.note(&workflow.id, now);
            // TS logs "workflow summary failed" when this throws; nothing in it can fail here.
            let payload = rt::json::to_value(&WorkflowUpsertedPayload { workflow: self.summarize(&workflow) });
            self.publish(WorkflowsEventType::WorkflowUpserted.as_str(), payload);
        }
        self.published.borrow_mut().retain(|id, _| live.contains(id));
    }

    fn arm_watcher(self: &Rc<Self>) {
        if self.watcher_stopped.get() {
            return;
        }
        let this = self.clone();
        let tick = move || {
            let _fired = this.watcher_timer.take();
            this.check_trigger_state();
            this.arm_watcher();
        };
        let timer = self.trigger_clock.set_timeout(Box::new(tick), TRIGGER_STATE_CHECK_MS);
        let _old = self.watcher_timer.replace(Some(timer));
    }

    /// `work`, then a look at the trigger state unless stopped by then: never within the caller's turn, even when `work` had nothing to wait for.
    fn check_after(self: &Rc<Self>, work: impl Future<Output = ()> + 'static) {
        let this = self.clone();
        rt::spawn(async move {
            work.await;
            rt::promise::tick().await;
            if !this.stopped.get() {
                this.check_trigger_state();
            }
        })
        .detach();
    }
}

/// [`WorkflowDaemon::events`].
struct WatchedEvents(Rc<Shared>);
impl EventPublisher for WatchedEvents {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        if channel == WORKFLOWS_CHANNEL {
            self.0.publish(r#type, payload);
        } else {
            self.0.broadcaster.publish(channel, r#type, payload);
        }
    }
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
        self.shared.summarize(workflow)
    }

    /// Live trigger state of one trigger node (schedule: `next_run_at`; git: `last_poll_at` / `last_error`).
    pub fn trigger_state(&self, workflow_id: &str, node_id: &str) -> Option<TriggerState> {
        self.shared.trigger_state(workflow_id, node_id)
    }

    /// After `agent_chat.init()`, with the daemon's own client: resume, run, then arm the triggers. Fails only when the runtime does not start;
    /// a second call, or one after `stop`, does nothing.
    pub async fn start(&self, api: Rc<dyn DaemonApi>) -> Result<()> {
        let shared = &self.shared;
        if shared.started.get() || shared.stopped.get() {
            return Ok(());
        }
        shared.started.set(true);
        let _none = shared.attached_api.replace(Some(api.clone()));
        self.runtime.attach_api(api.clone());
        self.runtime.start().await?;
        // Seed what clients already hold (the list route's rows) so the watcher only speaks on a change.
        for workflow in shared.service.list() {
            shared.note(&workflow.id, shared.fingerprint_of(&workflow, true));
        }
        // TS logs "workflow scheduler failed to start" / "workflow git poller failed to start" when these reject; they cannot fail here.
        self.scheduler.start().await;
        self.poller.start().await;
        let (this, scheduler) = (shared.clone(), self.scheduler.clone());
        let settled = move |_: &Rc<Workflow>| {
            if this.stopped.get() {
                return;
            }
            // The scheduler reconciles on the same change: speak once its cursors have moved.
            let scheduler = scheduler.clone();
            this.check_after(async move { scheduler.idle().await });
        };
        let this = shared.clone();
        let deleted = move |id: &str| {
            this.published.borrow_mut().shift_remove(id);
        };
        let definitions = vec![shared.service.on_changed(Rc::new(settled)), shared.service.on_deleted(Rc::new(deleted))];
        shared.unsubscribe_definitions.replace(definitions);
        // The agent catalogue moves with the registry (an install, an update) and the provider snapshots (a probe): read it again at once, then
        // re-judge the rows. The rail's problem chips follow without waiting out the refresh window.
        let (this, validation_catalog) = (shared.clone(), self.validation_catalog.clone());
        let off_catalog = api.subscribe(Rc::new(move |event: &EventMessage| {
            if event.channel != "registry" || (event.r#type != "agent.providers.changed" && event.r#type != "registry.changed") {
                return Ok(());
            }
            validation_catalog.expire();
            let catalog = validation_catalog.clone();
            this.check_after(async move { catalog.ready().await });
            Ok(())
        }));
        shared.unsubscribe_definitions.borrow_mut().push(off_catalog);
        shared.check_trigger_state();
        shared.watcher_stopped.set(false);
        shared.arm_watcher();
        Ok(())
    }

    /// Fast: triggers, the watcher, then the engine (which kills nothing). Stores are the caller's to flush.
    pub async fn stop(&self) -> Result<()> {
        let shared = &self.shared;
        if shared.stopped.replace(true) {
            return Ok(());
        }
        shared.watcher_stopped.set(true);
        if let Some(timer) = shared.watcher_timer.take() {
            timer.cancel();
        }
        for subscription in shared.unsubscribe_definitions.take() {
            subscription.off();
        }
        self.scheduler.stop();
        self.poller.stop();
        if shared.started.get() {
            self.runtime.stop().await?;
        }
        Ok(())
    }
}

/// The workflows over `deps`: nothing runs before [`WorkflowDaemon::start`].
pub fn create_workflow_daemon(deps: WorkflowDaemonDeps) -> Rc<WorkflowDaemon> {
    let WorkflowDaemonDeps { service, run_store, state, logger, .. } = deps;
    let clock = real_clock();
    let trigger_clock = system_trigger_clock();
    let cooldowns = create_cooldown_store(state.clone(), clock.clone());

    let attached_api: Rc<RefCell<Option<Rc<dyn DaemonApi>>>> = Rc::default();
    let api = attached_api.clone();
    let validation_catalog =
        create_validation_catalog(ValidationCatalogOptions { api: Rc::new(move || api.borrow().clone()), logger: Some(logger.clone()) });
    let shared = Rc::new(Shared {
        service: service.clone(),
        run_store: run_store.clone(),
        broadcaster: deps.broadcaster,
        trigger_clock: trigger_clock.clone(),
        scheduler: RefCell::default(),
        poller: RefCell::default(),
        attached_api,
        published: RefCell::default(),
        watcher_stopped: Cell::new(true),
        watcher_timer: RefCell::default(),
        unsubscribe_definitions: RefCell::default(),
        started: Cell::new(false),
        stopped: Cell::new(false),
    });

    let (publisher, summarizer) = (shared.clone(), shared.clone());
    let runtime = create_workflow_runtime(WorkflowRuntimeDeps {
        store: service,
        run_store,
        secrets: deps.secrets,
        publish: Rc::new(move |r#type, payload| publisher.publish(r#type.as_str(), payload)),
        summarize: Rc::new(move |workflow| Ok(summarizer.summarize(workflow))),
        usage: deps.usage,
        accounts: deps.accounts,
        cooldowns,
        git: deps.git.clone(),
        saved_prompts: deps.saved_prompts,
        workspaces_dir: deps.workspaces_dir.clone(),
        fs_root: deps.fs_root,
        appdir_tmp: deps.appdir_tmp,
        // boxes: box projects' shell/code blocks run in their box.
        box_sandbox: deps.box_sandbox,
        push: deps.push,
        logger: logger.clone(),
        clock: Some(clock),
    });

    let scheduler = create_scheduler(SchedulerDeps {
        host: runtime.engine.clone(),
        state: state.clone(),
        clock: trigger_clock.clone(),
        logger: logger.clone(),
    });
    let resolve_repo = create_repo_resolver(RepoResolverDeps {
        git: deps.git,
        read_workspace_meta: deps.read_workspace_meta,
        workspaces_dir: deps.workspaces_dir,
    });
    let poller = create_git_poller(GitPollerDeps {
        host: runtime.engine.clone(),
        state,
        remote: deps.git_remote,
        resolve_repo,
        clock: trigger_clock,
        logger,
    });
    shared.scheduler.replace(Some(scheduler.clone()));
    shared.poller.replace(Some(poller.clone()));
    Rc::new(WorkflowDaemon { runtime, scheduler, poller, events: Rc::new(WatchedEvents(shared.clone())), validation_catalog, shared })
}

#[cfg(test)]
#[path = "daemon_wiring_test.rs"]
mod daemon_wiring_test;
