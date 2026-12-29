//! Port of apps/daemon/src/workflows/testing/daemon-harness.ts
//!
//! The workflow runtime booted the way the daemon boots it (the REAL stores on a temp appdir, the REAL routes on a Fastify app, the REAL wiring
//! (`create_workflow_daemon`), the daemon's own client ([`InjectDaemonApi`]) and the event bus) for the end-to-end tests. Nothing listens on a port.
//!
//! [`boot`] twice over the same root is a daemon restart: a new set of stores reads what the last one flushed, and a new runtime resumes the runs it
//! left.
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccountsResponse, EventMessage, UsageResponse};
use orq_config_3::config_pkg::{workflow_runs_dir, workflow_secrets_path, workflow_state_path, workflows_path};
use orq_mcp_6::mcp::daemon_api::{DaemonApi, InjectDaemonApi, InjectDaemonApiOptions, LivePath};
use orq_mcp_6::mcp::principal::register_principal_hook;
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, PullRequestInfo, ReleaseInfo};
use orq_root_3::broadcaster::{Broadcaster, sink};
use orq_root_3::git::GitService;
use orq_root_3::recent_projects::describe_project_path;
use orq_root_3::workflows::git_remote::{LsRemoteResult, LsRemoteTag};
use orq_root_6::accounts::LsRemoteOptions;
use orq_workflows_1::workflows::contracts::{AccountsReader, UsageReader, WorkflowEngine};
use orq_workflows_2::workflows::routes::{ProjectPathTarget, WorkflowRouteDeps, register_workflow_routes};
use orq_workflows_2::workflows::run_store::{FileRunStore, RunStoreOptions};
use orq_workflows_2::workflows::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use orq_workflows_2::workflows::service::{WorkflowEventsInput, WorkflowService, WorkflowServiceOptions, publish_workflow_events};
use orq_workflows_2::workflows::state_store::{WorkflowStateStore, WorkflowStateStoreOptions};
use orq_workflows_4::workflows::daemon_wiring::{WorkflowDaemon, WorkflowDaemonDeps, create_workflow_daemon};
use orq_workflows_agent_3::workflows::agent::validation_catalog::ValidationCatalog;
use orq_workflows_testing_1::workflows::testing::fakes::silent_logger;
use orq_workflows_triggers_1::workflows::triggers::git_poller::GitRemoteReader;
use rt::abort::AbortSignal;
use rt::console::silent;
use rt::fs::{self, MkdirOptions, RmOptions, WatchOptions};
use rt::path::{dirname, join};
use rt::promise::all_settled;
use rt::time::Timer;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, os};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// What [`temp_appdir`] makes.
#[derive(Clone, Debug)]
pub struct TempAppdir {
    pub root: String,
    /// `<root>/workspaces`.
    pub workspaces_dir: String,
}
impl TempAppdir {
    /// Removes the whole tree.
    pub async fn cleanup(&self) -> Result<()> {
        fs::rm(&self.root, RmOptions::RECURSIVE_FORCE).await
    }
}

/// A temp appdir: `<root>/daemon`, `<root>/tmp`, and `<root>/workspaces/<ws>/<project>` for each project named (TS's default: `["acme/app"]`).
pub async fn temp_appdir(projects: &[&str]) -> Result<TempAppdir> {
    let root = fs::realpath(&fs::mkdtemp(&join(&[&os::tmpdir(), "orq-wf-e2e-"])).await?).await?;
    let workspaces_dir = join(&[&root, "workspaces"]);
    fs::mkdir(&join(&[&root, "daemon"]), MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&join(&[&root, "tmp"]), MkdirOptions::RECURSIVE).await?;
    for project in projects {
        fs::mkdir(&join(&[&workspaces_dir, project]), MkdirOptions::RECURSIVE).await?;
    }
    Ok(TempAppdir { root, workspaces_dir })
}

/// A git remote nobody polls unless a test says so. A test moves its fields between polls.
pub struct FakeGitRemote {
    pub heads: RefCell<IndexMap<String, String>>,
    pub tags: RefCell<IndexMap<String, LsRemoteTag>>,
    /// `main` at first.
    pub default_branch: RefCell<Option<String>>,
    /// While set, `ls_remote` fails with it.
    pub ls_error: RefCell<Option<Error>>,
}
impl FakeGitRemote {
    /// No refs, `main` as the default branch.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            heads: RefCell::default(),
            tags: RefCell::default(),
            default_branch: RefCell::new(Some("main".to_owned())),
            ls_error: RefCell::default(),
        })
    }
}
#[async_trait(?Send)]
impl GitRemoteReader for FakeGitRemote {
    async fn ls_remote(&self, _account_id: Option<&str>, _url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        if let Some(error) = self.ls_error.borrow().clone() {
            return Err(error);
        }
        let default_branch = if opts.default_branch == Some(true) { self.default_branch.borrow().clone() } else { None };
        Ok(LsRemoteResult { heads: self.heads.borrow().clone(), tags: self.tags.borrow().clone(), default_branch: default_branch.filter(|name| !name.is_empty()) })
    }
    async fn list_pull_requests(
        &self,
        _account_id: Option<&str>,
        _url: &str,
        _opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<PullRequestInfo>> {
        Ok(ConditionalPage::Page { etag: None, items: Vec::new(), unsupported: false })
    }
    async fn list_releases(&self, _account_id: Option<&str>, _url: &str, _opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        Ok(ConditionalPage::Page { etag: None, items: Vec::new(), unsupported: false })
    }
}

/// [`BootOptions::engine_api`].
pub type EngineApi = Box<dyn FnOnce(Rc<InjectDaemonApi>) -> Rc<dyn DaemonApi>>;

/// [`boot`]'s options.
#[derive(Default)]
pub struct BootOptions {
    /// The engine's client, given the daemon's own over this app (default: that one).
    pub engine_api: Option<EngineApi>,
    /// Default: a [`FakeGitRemote`].
    pub git_remote: Option<Rc<dyn GitRemoteReader>>,
    /// Default: no agent's usage.
    pub usage: Option<Rc<dyn UsageReader>>,
    /// Default: no account.
    pub accounts: Option<Rc<dyn AccountsReader>>,
}

/// No agent's usage.
pub(crate) struct NoUsage;
impl UsageReader for NoUsage {
    fn snapshot(&self) -> UsageResponse {
        UsageResponse::default()
    }
}

/// No managed account.
pub(crate) struct NoAccounts;
impl AccountsReader for NoAccounts {
    fn list(&self) -> AgentAccountsResponse {
        AgentAccountsResponse::default()
    }
}

struct BusWaiter {
    matches: Box<dyn Fn(&EventMessage) -> bool>,
    settled: Deferred<Result<EventMessage>>,
    timer: RefCell<Option<Timer>>,
}

/// TS's `Set.delete`.
fn drop_waiter(waiters: &RefCell<Vec<Rc<BusWaiter>>>, waiter: &Rc<BusWaiter>) {
    waiters.borrow_mut().retain(|other| !Rc::ptr_eq(other, waiter));
}

/// A booted runtime, used as `Rc<Booted>`.
pub struct Booted {
    pub root: String,
    pub workspaces_dir: String,
    pub app: Fastify,
    /// The daemon's own client over this app (what the MCP tools and the engine ride).
    pub api: Rc<InjectDaemonApi>,
    pub wf: Rc<WorkflowDaemon>,
    pub service: Rc<WorkflowService>,
    pub secrets: Rc<WorkflowSecretsService>,
    pub run_store: Rc<FileRunStore>,
    pub state: Rc<WorkflowStateStore>,
    pub broadcaster: Rc<Broadcaster>,
    /// Every event on the bus, in order.
    pub events: Rc<RefCell<Vec<EventMessage>>>,
    waiters: Rc<RefCell<Vec<Rc<BusWaiter>>>>,
    closed: Cell<bool>,
}
impl Booted {
    /// `app.inject(options)`.
    pub async fn inject(&self, options: impl Into<Inject>) -> Result<InjectResponse> {
        self.app.inject(options).await
    }
    /// The first event (already seen or future) that `matches`, within 20 s.
    pub fn wait_event(&self, matches: impl Fn(&EventMessage) -> bool + 'static) -> Promise<Result<EventMessage>> {
        self.wait_event_since(matches, 20_000, 0)
    }
    /// [`Self::wait_event`] within `timeout_ms`, over the events from index `since` of [`Self::events`] on (TS's second and third arguments). It
    /// watches from the call on.
    pub fn wait_event_since(
        &self,
        matches: impl Fn(&EventMessage) -> bool + 'static,
        timeout_ms: i64,
        since: usize,
    ) -> Promise<Result<EventMessage>> {
        let events = self.events.borrow().clone();
        if let Some(seen) = events.into_iter().skip(since).find(|event| matches(event)) {
            return Promise::resolved(Ok(seen));
        }
        let waiter = Rc::new(BusWaiter { matches: Box::new(matches), settled: Deferred::new(), timer: RefCell::default() });
        let timer = rt::time::set_timeout(timeout_ms, {
            let (events, waiters, waiter) = (self.events.clone(), self.waiters.clone(), waiter.clone());
            move || {
                drop_waiter(&waiters, &waiter);
                let saw = events.borrow().iter().map(|event| event.r#type.clone()).collect::<Vec<_>>().join(", ");
                waiter.settled.reject(Error::new(format!("no matching workflow event within {timeout_ms} ms; saw: {saw}")));
            }
        });
        waiter.timer.replace(Some(timer));
        self.waiters.borrow_mut().push(waiter.clone());
        waiter.settled.promise()
    }
    /// The whole shutdown: the runtime first (kills nothing), the stores flushed, the app closed. A second call does nothing.
    pub async fn close(&self) -> Result<()> {
        if self.closed.replace(true) {
            return Ok(());
        }
        self.wf.stop().await?;
        flush_stores(&self.service, &self.secrets, &self.run_store, &self.state).await;
        self.app.close().await
    }
}

/// The four stores' writes, waited for at once.
pub(crate) async fn flush_stores(
    service: &Rc<WorkflowService>,
    secrets: &Rc<WorkflowSecretsService>,
    run_store: &Rc<FileRunStore>,
    state: &Rc<WorkflowStateStore>,
) {
    let (service, secrets, run_store, state) = (service.clone(), secrets.clone(), run_store.clone(), state.clone());
    let flushes: [LocalBoxFuture<'static, ()>; 4] = [
        Box::pin(async move { service.flush().await }),
        Box::pin(async move { secrets.flush().await }),
        Box::pin(async move { run_store.flush().await }),
        Box::pin(async move { state.flush().await }),
    ];
    all_settled(flushes).await;
}

/// The runtime over the appdir at `root`, started.
pub async fn boot(root: &str, opts: BootOptions) -> Result<Rc<Booted>> {
    let workspaces_dir = join(&[root, "workspaces"]);
    let broadcaster = Rc::new(Broadcaster::new());
    let events: Rc<RefCell<Vec<EventMessage>>> = Rc::default();
    let waiters: Rc<RefCell<Vec<Rc<BusWaiter>>>> = Rc::default();
    broadcaster.add(sink({
        let (events, waiters) = (events.clone(), waiters.clone());
        move |data| {
            let event: EventMessage = rt::json::parse_as(data)?;
            events.borrow_mut().push(event.clone());
            let watching = waiters.borrow().clone();
            for waiter in watching {
                if (waiter.matches)(&event) {
                    drop_waiter(&waiters, &waiter);
                    if let Some(timer) = waiter.timer.take() {
                        timer.clear();
                    }
                    waiter.settled.resolve(Ok(event.clone()));
                }
            }
            Ok(())
        }
    }));

    let catalog_ref: Rc<RefCell<Option<Rc<dyn ValidationCatalog>>>> = Rc::default();
    let secrets = WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: workflow_secrets_path(root), logger: Some(silent()) });
    secrets.load().await;
    let service = WorkflowService::new(WorkflowServiceOptions {
        file: workflows_path(root),
        logger: Some(silent()),
        secret_names: Some({
            let secrets = secrets.clone();
            Rc::new(move |workflow_id| secrets.names(workflow_id))
        }),
        saved_prompt_ids: Some(Rc::new(Vec::new)),
        session_profile_ids: None,
        // Late-bound as in the daemon: the workflow daemon below owns the catalogue.
        agent_catalog: Some({
            let catalog_ref = catalog_ref.clone();
            Rc::new(move || {
                let catalog = catalog_ref.borrow().clone();
                catalog.and_then(|catalog| catalog.current())
            })
        }),
    });
    service.load().await?;
    let run_store = FileRunStore::new(RunStoreOptions { dir: workflow_runs_dir(root), logger: Some(silent()) });
    run_store.init().await;
    let state = WorkflowStateStore::new(WorkflowStateStoreOptions { path: workflow_state_path(root), logger: Some(silent()) });
    state.load().await;

    let engine: Rc<RefCell<Option<Rc<dyn WorkflowEngine>>>> = Rc::default();
    let app = Fastify::new(FastifyOptions::default());
    // As both daemon apps do: a request's principal (an in-chat tool call's agent) is resolved first.
    register_principal_hook(&app);
    register_workflow_routes(
        &app,
        WorkflowRouteDeps {
            service: service.clone(),
            secrets: secrets.clone(),
            run_store: run_store.clone(),
            engine: {
                let engine = engine.clone();
                Rc::new(move || engine.borrow().clone())
            },
            saved_prompt_ids: Rc::new(Vec::new),
            project_path_filter: {
                let root = workspaces_dir.clone();
                Rc::new(move |path| {
                    let described = describe_project_path(&root, path)?;
                    Some(ProjectPathTarget { path: join(&[&root, &described.workspace, &described.name]), workspace: described.workspace })
                })
            },
            projects: None,
            agent_catalog_ready: Some({
                let catalog_ref = catalog_ref.clone();
                Rc::new(move || {
                    let catalog = catalog_ref.borrow().clone();
                    Box::pin(async move {
                        if let Some(catalog) = catalog {
                            catalog.ready().await;
                        }
                    })
                })
            }),
        },
    );
    app.ready().await?;
    let live_dir = || {
        let dir = workspaces_dir.clone();
        Rc::new(move || dir.clone()) as Rc<dyn Fn() -> String>
    };
    let api = InjectDaemonApi::new(InjectDaemonApiOptions::new(
        &app,
        broadcaster.clone(),
        LivePath::Live(live_dir()),
        LivePath::Live(live_dir()),
    ));

    let wf = create_workflow_daemon(WorkflowDaemonDeps {
        service: service.clone(),
        secrets: secrets.clone(),
        run_store: run_store.clone(),
        state: state.clone(),
        broadcaster: broadcaster.clone(),
        usage: opts.usage.unwrap_or_else(|| Rc::new(NoUsage)),
        accounts: opts.accounts.unwrap_or_else(|| Rc::new(NoAccounts)),
        git: GitService::new(),
        git_remote: opts.git_remote.unwrap_or_else(|| FakeGitRemote::new()),
        read_workspace_meta: Rc::new(|_| Box::pin(async { Ok(None) })),
        saved_prompts: Rc::new(|_| None),
        workspaces_dir: live_dir(),
        fs_root: live_dir(),
        appdir_tmp: Some(join(&[root, "tmp"])),
        box_sandbox: None,
        push: None,
        logger: silent_logger(),
    });
    catalog_ref.replace(Some(wf.validation_catalog.clone()));
    publish_workflow_events(WorkflowEventsInput {
        service: &service,
        secrets: Some(&secrets),
        broadcaster: wf.events.clone(),
        summarize: {
            let wf = wf.clone();
            Rc::new(move |workflow| Ok(wf.summarize(workflow)))
        },
    });
    engine.replace(Some(wf.runtime.engine.clone()));
    let client: Rc<dyn DaemonApi> = match opts.engine_api {
        Some(engine_api) => engine_api(api.clone()),
        None => api.clone(),
    };
    wf.start(client).await?;

    Ok(Rc::new(Booted {
        root: root.to_owned(),
        workspaces_dir,
        app,
        api,
        wf,
        service,
        secrets,
        run_store,
        state,
        broadcaster,
        events,
        waiters,
        closed: Cell::new(false),
    }))
}

/// A run's end on the bus.
pub fn run_finished(run_id: &str) -> impl Fn(&EventMessage) -> bool + Clone + 'static + use<> {
    let run_id = run_id.to_owned();
    move |event: &EventMessage| {
        event.channel == "workflows"
            && event.r#type == "workflowRun.finished"
            && event.payload.get("run").and_then(|run| run.get("id")).and_then(|id| id.as_str()) == Some(&run_id)
    }
}

/// Await a persisted-state change without sleeps: `read` again at each change in the directory of `file` until its value is `ready`. It watches before
/// the first read, so no change is missed. Fails after 20 s, or as soon as `read` does.
pub async fn wait_for_file_state<T, F>(file: &str, read: impl Fn() -> F, ready: impl Fn(&T) -> bool) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let wake: Rc<RefCell<Option<Deferred<()>>>> = Rc::default();
    let changed = Rc::new(Cell::new(false));
    let awaken = {
        let wake = wake.clone();
        move || {
            if let Some(wake) = wake.borrow().clone() {
                wake.resolve(());
            }
        }
    };
    let watcher = fs::watch(&dirname(file), WatchOptions::default(), {
        let (changed, awaken) = (changed.clone(), awaken.clone());
        move |_| {
            changed.set(true);
            awaken();
        }
    })?;
    let deadline = AbortSignal::timeout(20_000);
    let on_abort = deadline.on_abort(move |_| awaken());
    let outcome = async {
        loop {
            changed.set(false);
            let value = read().await?;
            if ready(&value) {
                return Ok(value);
            }
            deadline.throw_if_aborted()?;
            if !changed.get() {
                let woken = Deferred::new();
                wake.replace(Some(woken.clone()));
                woken.promise().await;
            }
            wake.take();
            deadline.throw_if_aborted()?;
        }
    }
    .await;
    watcher.close();
    deadline.off(on_abort);
    outcome
}

#[cfg(test)]
#[path = "daemon_harness_test.rs"]
mod daemon_harness_test;
