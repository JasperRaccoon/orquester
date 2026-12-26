//! Port of apps/daemon/src/workflows/testing/harness.ts
//!
//! An engine wired to in-memory fakes, for tests.
use super::fakes::{FakeProjects, FakeSandbox, InMemoryRunStore, InMemorySecretStore, InMemoryWorkflowStore, ManualClock, SilentLogger};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{Workflow, WorkflowNodeType, WorkflowRunStatus, WorkflowsEventType};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_workflows_1::workflows::contracts::{
    Clock, MintId, NodeExecutionContext, NodeExecutor, NodeExecutorRegistry, NodeResult, SandboxRunner, WorkflowNotifier,
};
use orq_workflows_3::workflows::engine::WorkflowRuntimeEngine;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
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
        todo!()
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

/// An engine over the given fakes, and new ones for the rest.
pub fn create_harness(options: HarnessOptions) -> Harness {
    todo!()
}
