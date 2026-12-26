//! Port of apps/daemon/src/workflows/testing/daemon-harness.ts
//!
//! The workflow runtime booted the way the daemon boots it (the REAL stores on a temp appdir, the REAL routes on a Fastify app, the REAL wiring
//! (`create_workflow_daemon`), the daemon's own client ([`InjectDaemonApi`]) and the event bus) for the end-to-end tests. Nothing listens on a port.
//!
//! [`boot`] twice over the same root is a daemon restart: a new set of stores reads what the last one flushed, and a new runtime resumes the runs it
//! left.
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use indexmap::IndexMap;
use orq_api_5::api_pkg::EventMessage;
use orq_mcp_6::mcp::daemon_api::{DaemonApi, InjectDaemonApi};
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, PullRequestInfo, ReleaseInfo};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_3::workflows::git_remote::{LsRemoteResult, LsRemoteTag};
use orq_root_6::accounts::LsRemoteOptions;
use orq_workflows_1::workflows::contracts::{AccountsReader, UsageReader};
use orq_workflows_2::workflows::run_store::FileRunStore;
use orq_workflows_2::workflows::secrets::WorkflowSecretsService;
use orq_workflows_2::workflows::service::WorkflowService;
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_4::workflows::daemon_wiring::WorkflowDaemon;
use orq_workflows_triggers_1::workflows::triggers::git_poller::GitRemoteReader;
use rt::{Error, Promise, Result};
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
        todo!()
    }
}

/// A temp appdir: `<root>/daemon`, `<root>/tmp`, and `<root>/workspaces/<ws>/<project>` for each project named (TS's default: `["acme/app"]`).
pub async fn temp_appdir(projects: &[&str]) -> Result<TempAppdir> {
    todo!()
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
    async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        todo!()
    }
    async fn list_pull_requests(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<PullRequestInfo>> {
        todo!()
    }
    async fn list_releases(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        todo!()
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

struct BusWaiter {
    id: u64,
    matches: Box<dyn Fn(&EventMessage) -> bool>,
    resolve: Box<dyn FnOnce(EventMessage)>,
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
    waiters: Rc<RefCell<Vec<BusWaiter>>>,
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
        todo!()
    }
    /// The whole shutdown: the runtime first (kills nothing), the stores flushed, the app closed. A second call does nothing.
    pub async fn close(&self) -> Result<()> {
        todo!()
    }
}

/// The runtime over the appdir at `root`, started.
pub async fn boot(root: &str, opts: BootOptions) -> Result<Rc<Booted>> {
    todo!()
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
    todo!()
}
