//! Port of apps/daemon/src/workflows/agent/testing/fake-context.ts
//!
//! A fake [`NodeExecutionContext`] of an agent block and the readers the block needs, for its tests (and the engine's / MCP's / e2e builders').
//! `set_waiting_on` records every persisted value; `crash_at` fails with [`SimulatedCrash`] right AFTER a chosen persist, the moment a daemon
//! dies having written its `WaitingOn` but before the side effect it guards, so a test can resume from that value with a new executor, exactly as
//! the engine does after a restart.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentAccount, AgentAccountAgent, AgentAccountsResponse, UsageResponse, Workflow, WorkflowNode, WorkflowStepReport,
};
use orq_config_3::config_pkg::{AccountCooldown, workflows::WORKFLOW_RECORD_SCHEMA};
use orq_workflows_1::workflows::contracts::{
    AccountsReader, Clock, CooldownStore, EngineServices, NodeExecutionContext, NodeRunPatch, PromptRenderer, SavedPromptBody, UsageReader,
    WaitingOn, WorkflowLogger,
};
use orq_workflows_agent_1::workflows::agent::families::cooldown_key;
use orq_workflows_agent_1::workflows::agent::testing::{fake_chat_host::FakeChatHost, fake_clock::FakeClock};
use rt::abort::{AbortController, AbortSignal};
use rt::{ErrorClass, LocalBoxFuture, Result, date, json};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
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
        AgentAccountsResponse { accounts: self.0.accounts.borrow().clone(), defaults: self.0.defaults.borrow().clone(), ..Default::default() }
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
    todo!()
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

/// What the fake project's `git status --short` prints.
#[derive(Clone)]
pub enum FakeGitStatus {
    Text(String),
    /// By project path.
    By(Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<String>>>),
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
        todo!()
    }
    /// Aborts the context's own signal (not one given in the options).
    pub fn abort(&self) {
        self.controller.abort()
    }
}

/// A context for one agent block of `opts.workflow`. Panics (TS throws) when it has no agent block `opts.node_id`.
pub fn create_fake_context(opts: FakeContextOptions) -> FakeContext {
    todo!()
}
