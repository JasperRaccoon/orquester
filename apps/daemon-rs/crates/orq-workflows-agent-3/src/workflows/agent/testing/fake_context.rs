//! Port of apps/daemon/src/workflows/agent/testing/fake-context.ts
//!
//! A fake [`NodeExecutionContext`] of an agent block and the readers the block needs, for its tests (and the engine's / MCP's / e2e builders').
//! `set_waiting_on` records every persisted value; `crash_at` fails with [`SimulatedCrash`] right AFTER a chosen persist, the moment a daemon
//! dies having written its `WaitingOn` but before the side effect it guards, so a test can resume from that value with a new executor, exactly as
//! the engine does after a restart.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, AgentAccountsResponse, ExpressionContext, ExpressionNodeState, PromptVariableName, RenderResult,
    RenderValueResult, UsageResponse, Workflow, WorkflowNode, WorkflowNodeType, WorkflowStepReport, render_prompt_template,
};
use orq_chat_client_1::chat_client::DaemonApi;
use orq_config_3::config_pkg::{AccountCooldown, workflows::WORKFLOW_RECORD_SCHEMA};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, ChatClient, Clock, CooldownStore, CreateTempProject, EngineServices, NodeExecutionContext, NodeExecutionHost, NodeRunPatch,
    ProjectContext, ProjectOps, PromptRenderInput, PromptRendered, PromptRenderer, SandboxExit, SandboxHandle, SandboxRunner,
    SandboxSpawnRequest, SandboxWaitOptions, SavedPromptBody, UsageReader, WaitingOn, WorkflowLogger, WorkflowStore,
};
use orq_workflows_agent_1::workflows::agent::families::cooldown_key;
use orq_workflows_agent_1::workflows::agent::testing::{fake_chat_host::FakeChatHost, fake_clock::FakeClock};
use rt::abort::{AbortController, AbortSignal};
use rt::events::Subscription;
use rt::{Error, ErrorClass, LocalBoxFuture, Result, crypto, date, json};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The daemon died right after persisting `waiting_on`.
#[derive(Clone, Debug, PartialEq)]
pub struct SimulatedCrash {
    pub waiting_on: Option<WaitingOn>,
}
impl ErrorClass for SimulatedCrash {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        "simulated daemon crash".into()
    }
}

/// A logger that logs nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct SilentLogger;
impl WorkflowLogger for SilentLogger {
    fn debug(&self, _msg: &str, _meta: Value) {}
    fn info(&self, _msg: &str, _meta: Value) {}
    fn warn(&self, _msg: &str, _meta: Value) {}
    fn error(&self, _msg: &str, _meta: Value) {}
}

/// TS's `silentLogger`.
pub fn silent_logger() -> Rc<dyn WorkflowLogger> {
    Rc::new(SilentLogger)
}

/// An in-memory [`CooldownStore`] shared by every block of a test (the daemon's is `workflow-state.json`).
pub struct MemoryCooldowns {
    /// Expired ones included, by `<family>:<accountId>`.
    pub entries: RefCell<IndexMap<String, AccountCooldown>>,
    clock: Rc<dyn Clock>,
}
impl MemoryCooldowns {
    /// Only `clock.now()` is used.
    pub fn new(clock: Rc<dyn Clock>) -> Rc<Self> {
        Rc::new(Self { entries: RefCell::default(), clock })
    }
    fn is_active(&self, cooldown: &AccountCooldown) -> bool {
        date::parse(&cooldown.until) > self.clock.now().get_time()
    }
}
#[async_trait(?Send)]
impl CooldownStore for MemoryCooldowns {
    fn get(&self, family: &str, account_id: &str) -> Option<AccountCooldown> {
        self.entries.borrow().get(&cooldown_key(family, account_id)).filter(|cooldown| self.is_active(cooldown)).cloned()
    }
    async fn set(&self, family: &str, account_id: &str, cooldown: AccountCooldown) -> Result<()> {
        self.entries.borrow_mut().insert(cooldown_key(family, account_id), cooldown);
        Ok(())
    }
    fn list(&self) -> IndexMap<String, AccountCooldown> {
        let entries = self.entries.borrow();
        entries.iter().filter(|(_, cooldown)| self.is_active(cooldown)).map(|(key, cooldown)| (key.clone(), cooldown.clone())).collect()
    }
}

/// A [`UsageReader`] that answers `current`, which a test may replace.
#[derive(Debug, Default)]
pub struct StaticUsage {
    pub current: RefCell<UsageResponse>,
}
impl UsageReader for StaticUsage {
    fn snapshot(&self) -> UsageResponse {
        self.current.borrow().clone()
    }
}

/// A usage cache that holds `usage` (TS's default: `UsageResponse::default()`, no agent).
pub fn static_usage(usage: UsageResponse) -> Rc<StaticUsage> {
    Rc::new(StaticUsage { current: RefCell::new(usage) })
}

struct HostAccounts(Rc<FakeChatHost>);
impl AccountsReader for HostAccounts {
    fn list(&self) -> AgentAccountsResponse {
        AgentAccountsResponse { accounts: self.0.accounts.borrow().clone(), defaults: self.0.defaults.borrow().clone() }
    }
}

/// The fake host's accounts and defaults, as they are when read.
pub fn static_accounts(host: Rc<FakeChatHost>) -> Rc<dyn AccountsReader> {
    Rc::new(HostAccounts(host))
}

/// [`fake_prompts`]' options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FakePromptsOptions {
    /// By prompt id.
    pub saved: IndexMap<String, SavedPromptBody>,
    /// The `{variable}` whose git read fails.
    pub fail_variable: Option<String>,
    /// Default `main`.
    pub branch: Option<String>,
}

/// A [`PromptRenderer`] over saved prompts in memory; `{project}` / `{branch}` render, `{diff}` can be made to fail.
pub fn fake_prompts(opts: FakePromptsOptions) -> Rc<dyn PromptRenderer> {
    Rc::new(FakePrompts(opts))
}

struct FakePrompts(FakePromptsOptions);
#[async_trait(?Send)]
impl PromptRenderer for FakePrompts {
    async fn render(&self, input: PromptRenderInput) -> Result<PromptRendered> {
        let body = &input.body;
        if let Some(name) = json::non_empty(self.0.fail_variable.as_deref())
            && body.contains(&format!("{{{name}}}"))
            && !body.contains(&format!("{{{{{name}}}}}"))
        {
            return Ok(Err(format!("{{{name}}}: the git read failed")));
        }
        let project = input.project_path.split('/').rfind(|part| !part.is_empty()).unwrap_or_default();
        // The real renderer's escape rule (`render_prompt_template`), over a few values.
        let values = [
            (PromptVariableName::Project, project.to_owned()),
            (PromptVariableName::Branch, self.0.branch.clone().unwrap_or_else(|| "main".into())),
            (PromptVariableName::Agent, input.agent_label.unwrap_or_default()),
            (PromptVariableName::Model, input.model_label.unwrap_or_default()),
        ];
        Ok(Ok(render_prompt_template(body, &values.into())))
    }
    fn saved_prompt_body(&self, prompt_id: &str) -> Option<SavedPromptBody> {
        self.0.saved.get(prompt_id).cloned()
    }
}

/// An account of `agent`; `label` defaults to its id: `account(Claude, "a1", None)`, `account(Claude, "a1", "alpha")`.
pub fn account<'a>(agent: AgentAccountAgent, id: &'a str, label: impl Into<Option<&'a str>>) -> AgentAccount {
    AgentAccount {
        id: id.into(),
        agent,
        label: label.into().unwrap_or(id).into(),
        created_at: "2026-09-01T00:00:00.000Z".into(),
        imported_at: "2026-09-01T00:00:00.000Z".into(),
        ..Default::default()
    }
}

/// An agent node with the keys of `config` (an object, or `Value::Null` for none) over sensible defaults (one chain entry: claude/opus, every
/// account). `name` defaults to the id. Panics when the result is no agent block.
pub fn agent_node<'a>(id: &'a str, config: Value, name: impl Into<Option<&'a str>>) -> WorkflowNode {
    let mut full = json!({
        "prompt": { "kind": "text", "text": "Fix the bug." },
        "session": { "kind": "new" },
        "chain": [{
            "agent": "claude",
            "model": "opus",
            "accounts": {
                "strategy": "fixed", "includeSystem": false, "soonestResetWindow": "weekly", "leastUsedMetric": "max", "unknownUsage": "last",
            },
        }],
        "autonomyNote": true,
        "whenOnlyWatchLoopsRemain": "finish",
        "whenAllBurnt": { "kind": "fail" },
        "maxMinutes": 240,
    });
    assign(&mut full, config);
    let node = json!({ "id": id, "type": "agent", "name": name.into().unwrap_or(id), "position": { "x": 0, "y": 0 }, "config": full });
    json::from_value(node).unwrap_or_else(|error| panic!("agent_node {id}: {}", error.message()))
}

/// `Object.assign(target, patch)` of two JSON objects.
fn assign(target: &mut Value, patch: Value) {
    if let (Value::Object(target), Value::Object(patch)) = (target, patch) {
        for (key, value) in patch {
            target.insert(key, value);
        }
    }
}

/// The workflow `wf-1` ("Nightly", in `/w/ws/app`) of these blocks, with the keys of `overrides` (an object, or `Value::Null`) over it. Panics when
/// that is no valid workflow.
pub fn test_workflow(nodes: Vec<WorkflowNode>, overrides: Value) -> Rc<Workflow> {
    let mut record = json!({
        "id": "wf-1",
        "name": "Nightly",
        "enabled": true,
        "revision": 1,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": json::to_value(&nodes),
        "edges": [],
        "createdAt": "2026-09-01T00:00:00.000Z",
        "updatedAt": "2026-09-01T00:00:00.000Z",
    });
    assign(&mut record, overrides);
    Rc::new(WORKFLOW_RECORD_SCHEMA.parse_as(&record).unwrap_or_else(|error| panic!("test_workflow: {}", error.message())))
}

/// When [`SimulatedCrash`] strikes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrashAt {
    /// Right after the Nth persist (1-based).
    Persist(usize),
    /// Right after the Nth persist (1-based) of an agent phase.
    Phase { phase: String, occurrence: usize },
}
impl CrashAt {
    /// Right after the first persist of `phase`: `CrashAt::phase(AgentPhase::Sending.as_str())`.
    pub fn phase(phase: &str) -> Self {
        Self::Phase { phase: phase.into(), occurrence: 1 }
    }
}

/// `git status --short` of a project path.
pub type FakeGitStatusOf = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<String>>>;

/// What the fake project's `git status --short` prints.
#[derive(Clone)]
pub enum FakeGitStatus {
    Text(String),
    /// By project path.
    By(FakeGitStatusOf),
}
impl From<&str> for FakeGitStatus {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

/// The pass's report as the engine holds it (a test sets it; TS's `{ current? }`).
pub type ReportHolder = Rc<RefCell<Option<WorkflowStepReport>>>;

/// The options of a fake context that have a default: TS's `FakeContextOptions` without `host`, `clock`, `workflow` and `nodeId`.
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Default `run-1`.
    pub run_id: Option<String>,
    pub resume_from: Option<WaitingOn>,
    /// Upstream outputs by node NAME (`nodes.<Name>.output`).
    pub upstream: IndexMap<String, Value>,
    /// Default `null`.
    pub input: Option<Value>,
    /// Default: a manual trigger with no input.
    pub trigger: Option<Value>,
    pub secrets: IndexMap<String, String>,
    pub crash_at: Option<CrashAt>,
    /// Default ` M src/app.ts`.
    pub git_status: Option<FakeGitStatus>,
    /// Default: one that [`FakeContext::abort`] aborts.
    pub signal: Option<AbortSignal>,
    /// TS's `Partial<EngineServices>`: changes the fake services, `|services| EngineServices { prompts, ..services }`.
    pub services: Option<Rc<dyn Fn(EngineServices) -> EngineServices>>,
    /// What `ctx.step_report()` reads.
    pub report: Option<ReportHolder>,
}

/// [`create_fake_context`]'s options.
#[derive(Clone)]
pub struct FakeContextOptions {
    pub host: Rc<FakeChatHost>,
    pub clock: Rc<FakeClock>,
    pub workflow: Rc<Workflow>,
    pub node_id: String,
    pub run: RunOptions,
}

/// A fake context and what the block did with it.
pub struct FakeContext {
    /// Give the executor a clone. A test changes a field with `Rc::make_mut(&mut fc.ctx).r#loop = …`.
    pub ctx: Rc<NodeExecutionContext>,
    /// Every value persisted, in order (`None` = cleared).
    pub persisted: Rc<RefCell<Vec<Option<WaitingOn>>>>,
    pub updates: Rc<RefCell<Vec<NodeRunPatch>>>,
    controller: AbortController,
}
impl FakeContext {
    /// The merged live fields: the last value of each.
    pub fn live(&self) -> NodeRunPatch {
        let mut live = serde_json::Map::new();
        for patch in self.updates.borrow().iter() {
            json::spread(&mut live, &json::to_value(patch));
        }
        json::from_value(live.into()).unwrap_or_else(|error| panic!("FakeContext::live: {}", error.message()))
    }
    /// Aborts the context's own signal (not one given in the options).
    pub fn abort(&self) {
        self.controller.abort()
    }
}

/// The fake context's methods.
struct FakeHost {
    persisted: Rc<RefCell<Vec<Option<WaitingOn>>>>,
    updates: Rc<RefCell<Vec<NodeRunPatch>>>,
    crash_at: Option<CrashAt>,
    /// How often the phase [`CrashAt::Phase`] names was persisted.
    phase_count: Cell<usize>,
    context: ExpressionContext,
    report: Option<ReportHolder>,
}
#[async_trait(?Send)]
impl NodeExecutionHost for FakeHost {
    fn render(&self, template: &str) -> RenderResult {
        RenderResult { text: template.into(), warnings: Vec::new(), truncated: None }
    }
    fn render_value(&self, template: &str) -> RenderValueResult {
        RenderValueResult { value: Some(template.into()), warnings: Vec::new(), truncated: None }
    }
    fn expression_context(&self) -> ExpressionContext {
        self.context.clone()
    }
    async fn set_waiting_on(&self, waiting_on: Option<WaitingOn>) -> Result<()> {
        let count = {
            let mut persisted = self.persisted.borrow_mut();
            persisted.push(waiting_on.clone());
            persisted.len()
        };
        let (Some(crash), Some(persisted)) = (&self.crash_at, &waiting_on) else { return Ok(()) };
        let crashes = match crash {
            CrashAt::Persist(at) => count == *at,
            CrashAt::Phase { phase, occurrence } => {
                let reached = persisted.as_agent().is_some_and(|wait| wait.phase == *phase);
                self.phase_count.set(self.phase_count.get() + usize::from(reached));
                reached && self.phase_count.get() == *occurrence
            }
        };
        if crashes { Err(SimulatedCrash { waiting_on }.into()) } else { Ok(()) }
    }
    fn update(&self, patch: NodeRunPatch) {
        self.updates.borrow_mut().push(patch);
    }
    async fn attempt_dir(&self) -> Result<String> {
        Ok("/tmp/attempt".into())
    }
    fn step_report(&self) -> Option<WorkflowStepReport> {
        self.report.as_ref()?.borrow().clone()
    }
}

struct HostChat(Rc<FakeChatHost>);
impl ChatClient for HostChat {
    fn api(&self) -> Result<Rc<dyn DaemonApi>> {
        Ok(self.0.clone())
    }
}

/// The one project of a fake context.
struct FakeProjects {
    project: ProjectContext,
    git_status: FakeGitStatus,
}
#[async_trait(?Send)]
impl ProjectOps for FakeProjects {
    async fn resolve_existing(&self, _project_path: &str) -> Result<Option<ProjectContext>> {
        Ok(Some(self.project.clone()))
    }
    async fn create_temp(&self, _input: CreateTempProject) -> Result<ProjectContext> {
        Err(not_simulated())
    }
    async fn delete_project(&self, _path: &str) -> Result<()> {
        Ok(())
    }
    fn temp_path_for(&self, workspace: &str, name: &str) -> String {
        format!("/w/{workspace}/{name}")
    }
    async fn git_status_short(&self, path: &str, _max_bytes: i64) -> Result<String> {
        match &self.git_status {
            FakeGitStatus::Text(text) => Ok(text.clone()),
            FakeGitStatus::By(status) => status(path).await,
        }
    }
    async fn current_branch(&self, _path: &str) -> Result<Option<String>> {
        Ok(Some("main".into()))
    }
}

fn not_simulated() -> Error {
    Error::new("not simulated")
}

/// The services no agent block uses (TS's `undefined as never`).
struct NotSimulated;
#[async_trait(?Send)]
impl SandboxRunner for NotSimulated {
    async fn spawn(&self, _request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        Err(not_simulated())
    }
    async fn wait(&self, _handle: &SandboxHandle, _opts: SandboxWaitOptions) -> Result<SandboxExit> {
        Err(not_simulated())
    }
    fn is_alive(&self, _handle: &SandboxHandle) -> bool {
        panic!("{}", not_simulated())
    }
    async fn read_handle(&self, _attempt_dir: &str) -> Result<Option<SandboxHandle>> {
        Err(not_simulated())
    }
    async fn read_exit(&self, _attempt_dir: &str) -> Result<Option<SandboxExit>> {
        Err(not_simulated())
    }
    async fn kill(&self, _handle: &SandboxHandle) -> Result<()> {
        Err(not_simulated())
    }
}
impl WorkflowStore for NotSimulated {
    fn list(&self) -> Vec<Rc<Workflow>> {
        panic!("{}", not_simulated())
    }
    fn get(&self, _id: &str) -> Option<Rc<Workflow>> {
        panic!("{}", not_simulated())
    }
    fn on_changed(&self, _listener: Rc<dyn Fn(&Rc<Workflow>)>) -> Subscription {
        panic!("{}", not_simulated())
    }
    fn on_deleted(&self, _listener: Rc<dyn Fn(&str)>) -> Subscription {
        panic!("{}", not_simulated())
    }
}

/// A context for one agent block of `opts.workflow`. Panics (TS throws) when it has no agent block `opts.node_id`.
pub fn create_fake_context(opts: FakeContextOptions) -> FakeContext {
    let FakeContextOptions { host, clock, workflow, node_id, run } = opts;
    let node = workflow.nodes.iter().find(|node| node.id == node_id && node.node_type() == WorkflowNodeType::Agent);
    let node = Rc::new(node.cloned().unwrap_or_else(|| panic!("no agent node {node_id}")));
    let persisted = Rc::<RefCell<Vec<Option<WaitingOn>>>>::default();
    let updates = Rc::<RefCell<Vec<NodeRunPatch>>>::default();
    let controller = AbortController::new();
    let project = ProjectContext { path: "/w/ws/app".into(), name: "app".into(), workspace: "ws".into(), temp: false };
    let run_id = run.run_id.unwrap_or_else(|| "run-1".into());
    let done = |output| ExpressionNodeState { output: Some(output), status: "succeeded".into(), error: None };
    let context = ExpressionContext {
        nodes: run.upstream.into_iter().map(|(name, output)| (name, done(output))).collect(),
        input: Some(run.input.unwrap_or_default()),
        trigger: Some(run.trigger.unwrap_or_else(|| json!({ "kind": "manual", "input": null }))),
        run: Some(json!({
            "id": run_id,
            "startedAt": "2026-09-28T12:00:00.000Z",
            "workflowId": workflow.id,
            "workflowName": workflow.name,
            "attempt": 1,
        })),
        project: Some(json!({ "path": project.path, "name": project.name, "workspace": project.workspace, "branch": "main" })),
        workflow: Some(json!({ "id": workflow.id, "name": workflow.name })),
        ..Default::default()
    };
    let services = EngineServices {
        clock: clock.clone(),
        mint_id: Rc::new(crypto::random_uuid),
        chat: Rc::new(HostChat(host.clone())),
        usage: static_usage(UsageResponse::default()),
        accounts: static_accounts(host),
        cooldowns: MemoryCooldowns::new(clock),
        sandbox: Rc::new(NotSimulated),
        projects: Rc::new(FakeProjects { project: project.clone(), git_status: run.git_status.unwrap_or_else(|| " M src/app.ts\n".into()) }),
        prompts: fake_prompts(FakePromptsOptions::default()),
        store: Rc::new(NotSimulated),
        run_child: Rc::new(|_| Box::pin(async { Err(not_simulated()) })),
        await_run: Rc::new(|_, _| Box::pin(async { Err(not_simulated()) })),
        gates: None,
        logger: silent_logger(),
    };
    let fake = FakeHost {
        persisted: persisted.clone(),
        updates: updates.clone(),
        crash_at: run.crash_at,
        phase_count: Cell::new(0),
        context,
        report: run.report,
    };
    let ctx = NodeExecutionContext {
        run_id,
        workflow,
        node,
        attempt: 1,
        signal: run.signal.unwrap_or_else(|| controller.signal()),
        project,
        secrets: Rc::new(run.secrets),
        resume_from: run.resume_from,
        r#loop: None,
        timeout_ms: 240.0 * 60_000.0,
        depth: 0,
        started_at: None,
        services: Rc::new(match run.services {
            Some(change) => change(services),
            None => services,
        }),
        log: silent_logger(),
        host: Rc::new(fake),
    };
    FakeContext { ctx: Rc::new(ctx), persisted, updates, controller }
}
