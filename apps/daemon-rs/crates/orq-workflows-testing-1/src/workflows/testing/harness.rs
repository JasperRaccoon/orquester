//! Port of apps/daemon/src/workflows/testing/harness.ts
//!
//! An engine wired to in-memory fakes, for tests.
use super::fakes::{
    FakeProjects, FakeSandbox, InMemoryRunStore, InMemorySecretStore, InMemoryWorkflowStore, ManualClock, SilentLogger, sequential_ids, silent_logger,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentAccountsResponse, HtmlRenderReference, UsageResponse, Workflow, WorkflowNodeType, WorkflowRunStatus, WorkflowRunSummary, WorkflowSummary,
    WorkflowsEventType,
};
use orq_config_3::config_pkg::AccountCooldown;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRefusal, DaemonRequestOptions, DaemonResponse, HtmlPreview,
    HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, ChatClient, Clock, CooldownStore, MintId, NodeExecutionContext, NodeExecutor, NodeExecutorRegistry, NodeResult,
    PromptRenderInput, PromptRendered, PromptRenderer, RunStore, SandboxRunner, SavedPromptBody, UsageReader, WorkflowNotifier,
};
use orq_workflows_3::workflows::engine::{EngineServiceDeps, WorkflowEngineOptions, WorkflowRuntimeEngine, create_workflow_engine};
use orq_workflows_nodes_1::workflows::nodes::{NodeExecutorsOptions, create_node_executors};
use rt::events::Subscription;
use rt::json::Value;
use rt::stream::Readable;
use rt::{LocalBoxFuture, Result};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// An event the engine published.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedEvent {
    pub r#type: WorkflowsEventType,
    pub payload: Value,
}

/// What a [`ScriptedExecutor`] answers for one block name: [`answers`] or [`answers_async`].
pub type ScriptedBehavior = Rc<dyn Fn(Rc<NodeExecutionContext>) -> LocalBoxFuture<'static, Result<NodeResult>>>;

/// A behavior that answers at once.
pub fn answers(f: impl Fn(&Rc<NodeExecutionContext>) -> NodeResult + 'static) -> ScriptedBehavior {
    Rc::new(move |ctx| {
        // Runs when called, as in TS, not when the future is first polled.
        let result = f(&ctx);
        Box::pin(async move { Ok(result) })
    })
}

/// A behavior that waits, or fails (TS throws).
pub fn answers_async<F: Future<Output = Result<NodeResult>> + 'static>(f: impl Fn(Rc<NodeExecutionContext>) -> F + 'static) -> ScriptedBehavior {
    Rc::new(move |ctx| Box::pin(f(ctx)))
}

/// An executor answering per node NAME; unnamed nodes echo `{node, input}`.
pub struct ScriptedExecutor {
    r#type: WorkflowNodeType,
    behaviors: IndexMap<String, ScriptedBehavior>,
    /// The name of every block it ran, in order.
    pub seen: RefCell<Vec<String>>,
}
impl ScriptedExecutor {
    /// A copy of [`ScriptedExecutor::seen`], to compare: `assert_eq!(code.seen(), ["A", "B"])`.
    pub fn seen(&self) -> Vec<String> {
        self.seen.borrow().clone()
    }
}
#[async_trait(?Send)]
impl NodeExecutor for ScriptedExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        self.r#type
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        self.seen.borrow_mut().push(ctx.node.name.clone());
        if let Some(behavior) = self.behaviors.get(&ctx.node.name) {
            return behavior(ctx).await;
        }
        Ok(NodeResult::succeeded(json!({ "node": ctx.node.name, "input": ctx.expression_context().input })))
    }
}

/// A [`ScriptedExecutor`] of the blocks of one type: `scripted(Code, [])`, `scripted(Code, [("A", answers(|ctx| …))])`.
pub fn scripted<'a>(r#type: WorkflowNodeType, behaviors: impl IntoIterator<Item = (&'a str, ScriptedBehavior)>) -> Rc<ScriptedExecutor> {
    let behaviors = behaviors.into_iter().map(|(name, behavior)| (name.to_owned(), behavior)).collect();
    Rc::new(ScriptedExecutor { r#type, behaviors, seen: RefCell::default() })
}

/// [`create_harness`]'s options. Two harnesses over the same fakes (`HarnessOptions { executors, ..shared.clone() }`) are a daemon and its
/// restart.
#[derive(Clone, Default)]
pub struct HarnessOptions {
    /// The definitions of the default `store`.
    pub workflows: Vec<Rc<Workflow>>,
    /// Over the real executors (`create_node_executors`): `NodeExecutorRegistry::from([(Code, code.clone() as _)])`.
    pub executors: NodeExecutorRegistry,
    pub clock: Option<Rc<ManualClock>>,
    /// The engine's clock instead of `clock` (TS: `clock: realClock as never`).
    pub engine_clock: Option<Rc<dyn Clock>>,
    pub run_store: Option<Rc<InMemoryRunStore>>,
    pub store: Option<Rc<InMemoryWorkflowStore>>,
    pub secrets: Option<Rc<InMemorySecretStore>>,
    pub projects: Option<Rc<FakeProjects>>,
    pub sandbox: Option<Rc<FakeSandbox>>,
    /// The engine's sandbox instead of `sandbox` (TS: `sandbox: createSandboxRunner(…) as never`).
    pub engine_sandbox: Option<Rc<dyn SandboxRunner>>,
    /// Default: `sequential_ids("run")`.
    pub mint_id: Option<MintId>,
    /// Default: one that fills [`Harness::notified`].
    pub notifier: Option<Rc<dyn WorkflowNotifier>>,
    /// The engine's DaemonApi (default: one that answers HOST_UNAVAILABLE).
    pub chat_api: Option<Rc<dyn DaemonApi>>,
}

/// A finished run the default notifier was told of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifiedRun {
    pub status: WorkflowRunStatus,
    pub workflow_id: String,
}

/// An engine, and the fakes it runs on.
#[derive(Clone)]
pub struct Harness {
    pub engine: Rc<WorkflowRuntimeEngine>,
    pub clock: Rc<ManualClock>,
    pub run_store: Rc<InMemoryRunStore>,
    pub store: Rc<InMemoryWorkflowStore>,
    pub secrets: Rc<InMemorySecretStore>,
    pub projects: Rc<FakeProjects>,
    pub sandbox: Rc<FakeSandbox>,
    /// Everything published, in order.
    pub events: Rc<RefCell<Vec<PublishedEvent>>>,
    pub logger: Rc<SilentLogger>,
    /// Empty when the options bring a notifier.
    pub notified: Rc<RefCell<Vec<NotifiedRun>>>,
}
impl Harness {
    /// The payloads of the events of one type.
    pub fn events_of(&self, r#type: WorkflowsEventType) -> Vec<Value> {
        self.events.borrow().iter().filter(|event| event.r#type == r#type).map(|event| event.payload.clone()).collect()
    }
}

/// `nullDaemonApi`.
struct NullDaemonApi;
fn unavailable<T>() -> Result<DaemonOutcome<T>> {
    Ok(Err(DaemonRefusal::new("UNAVAILABLE", "no pages in tests")))
}
#[async_trait(?Send)]
impl DaemonApi for NullDaemonApi {
    async fn request(&self, _method: DaemonMethod, _path: &str, _opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        Ok(DaemonResponse { status: 503, body: json!({ "code": "HOST_UNAVAILABLE", "message": "no daemon in tests" }) })
    }
    async fn upload_attachment(&self, _session_id: &str, _meta: UploadAttachmentMeta, _bytes: Readable) -> Result<UploadAttachmentResponse> {
        Ok(UploadAttachmentResponse { status: 503, value: Value::Null })
    }
    fn subscribe(&self, _listener: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        unavailable()
    }
    async fn preview_html_render(&self, _request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        unavailable()
    }
    fn fs_root(&self) -> String {
        "/w".into()
    }
    fn workspaces_dir(&self) -> String {
        "/w".into()
    }
}

/// The harness's `services` object, but the chat's: no usage, no accounts, no cooldowns, prompts rendered as written.
struct NullServices;
impl UsageReader for NullServices {
    fn snapshot(&self) -> UsageResponse {
        UsageResponse::default()
    }
}
impl AccountsReader for NullServices {
    fn list(&self) -> AgentAccountsResponse {
        AgentAccountsResponse::default()
    }
}
#[async_trait(?Send)]
impl CooldownStore for NullServices {
    fn get(&self, _family: &str, _account_id: &str) -> Option<AccountCooldown> {
        None
    }
    async fn set(&self, _family: &str, _account_id: &str, _cooldown: AccountCooldown) -> Result<()> {
        Ok(())
    }
    fn list(&self) -> IndexMap<String, AccountCooldown> {
        IndexMap::new()
    }
}
#[async_trait(?Send)]
impl PromptRenderer for NullServices {
    async fn render(&self, input: PromptRenderInput) -> Result<PromptRendered> {
        Ok(Ok(input.body))
    }
    fn saved_prompt_body(&self, _prompt_id: &str) -> Option<SavedPromptBody> {
        None
    }
}

/// `{ api }`.
struct Chat(Rc<dyn DaemonApi>);
impl ChatClient for Chat {
    fn api(&self) -> Result<Rc<dyn DaemonApi>> {
        Ok(self.0.clone())
    }
}

/// The default notifier.
struct Notified(Rc<RefCell<Vec<NotifiedRun>>>);
impl WorkflowNotifier for Notified {
    fn run_finished(&self, run: &WorkflowRunSummary, _workflow: &Workflow) {
        self.0.borrow_mut().push(NotifiedRun { status: run.status, workflow_id: run.workflow_id.clone() });
    }
}

/// An engine over the given fakes, and new ones for the rest.
pub fn create_harness(options: HarnessOptions) -> Harness {
    let clock = options.clock.unwrap_or_else(ManualClock::new);
    let run_store = options.run_store.unwrap_or_else(InMemoryRunStore::new);
    let store = options.store.unwrap_or_else(|| InMemoryWorkflowStore::new(options.workflows));
    let secrets = options.secrets.unwrap_or_else(InMemorySecretStore::new);
    let projects = options.projects.unwrap_or_else(FakeProjects::new);
    let sandbox = options.sandbox.unwrap_or_else(FakeSandbox::new);
    let logger = silent_logger();
    let events: Rc<RefCell<Vec<PublishedEvent>>> = Rc::default();
    let notified: Rc<RefCell<Vec<NotifiedRun>>> = Rc::default();
    let mut executors = create_node_executors(NodeExecutorsOptions::default());
    executors.extend(options.executors);
    let runs = run_store.clone();
    let summarize = move |workflow: &Rc<Workflow>| {
        Ok(WorkflowSummary {
            id: workflow.id.clone(),
            name: workflow.name.clone(),
            description: None,
            enabled: workflow.enabled,
            revision: workflow.revision,
            project: workflow.project.clone(),
            triggers: Vec::new(),
            node_count: workflow.nodes.len(),
            error_count: 0,
            errors: None,
            errors_omitted: None,
            last_run: runs.latest_for_workflow(&workflow.id),
            active_runs: runs.active_for_workflow(&workflow.id),
            notify: None,
            created_at: workflow.created_at.clone(),
            updated_at: workflow.updated_at.clone(),
        })
    };
    let published = events.clone();
    let engine = create_workflow_engine(WorkflowEngineOptions {
        store: store.clone(),
        run_store: run_store.clone(),
        secrets: secrets.clone(),
        executors,
        services: EngineServiceDeps {
            chat: Rc::new(Chat(options.chat_api.unwrap_or_else(|| Rc::new(NullDaemonApi)))),
            usage: Rc::new(NullServices),
            accounts: Rc::new(NullServices),
            cooldowns: Rc::new(NullServices),
            sandbox: options.engine_sandbox.unwrap_or_else(|| sandbox.clone()),
            projects: projects.clone(),
            prompts: Rc::new(NullServices),
        },
        publish: Rc::new(move |r#type, payload| published.borrow_mut().push(PublishedEvent { r#type, payload })),
        notifier: Some(options.notifier.unwrap_or_else(|| Rc::new(Notified(notified.clone())))),
        summarize: Rc::new(summarize),
        account_preview: None,
        clock: options.engine_clock.unwrap_or_else(|| clock.clone()),
        mint_id: options.mint_id.unwrap_or_else(|| sequential_ids("run")),
        logger: logger.clone(),
    });
    Harness { engine, clock, run_store, store, secrets, projects, sandbox, events, logger, notified }
}
