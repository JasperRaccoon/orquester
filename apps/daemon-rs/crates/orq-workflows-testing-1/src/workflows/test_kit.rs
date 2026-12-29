//! Shared by this crate's tests: the helpers each TS test file declares for itself, and short ways to say what TS says with plain objects.
//! Runs are read as JSON (`run["blocks"]["A"]["status"]`): an absent field is `Value::Null`, as TS's `run.blocks.A?.status`.
use super::testing::fakes::{InMemoryRunStore, Patched, edge_on, node};
use super::testing::harness::{Harness, HarnessOptions, create_harness};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    DecideWorkflowGateResponse, RunWorkflowRequest, RunWorkflowResponse, Workflow, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowEdge,
    WorkflowGateState, WorkflowNode, WorkflowNodeType, WorkflowRunStartedBy, WorkflowRunSummary, WorkflowTriggerKind,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::{StopAs, WorkflowEdgeLoop, WorkflowLoopSessionMode};
use orq_workflows_1::workflows::contracts::{
    FinishedRun, FireRequest, NodeExecutionContext, NodeExecutor, NodeExecutorRegistry, NodeResult, PersistedRun, RunCaller, RunStore, SandboxExit, SandboxResult, TriggerHost,
    WaitingOn, WorkflowEngine, WorkflowNotifier,
};
use orq_workflows_2::workflows::gates::state::GateRefusal;
use orq_workflows_2::workflows::run_context::WorkflowEngineError;
use rt::json::{self, Map, Value};
use rt::{Deferred, LocalBoxFuture, Promise, Result};
use serde::Serialize;
use serde_json::json;
use serde::de::DeserializeOwned;
use std::cell::RefCell;
use std::rc::Rc;

/// The registry of these executors, by the type of block each runs.
macro_rules! execs {
    ($($executor:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut registry = orq_workflows_1::workflows::contracts::NodeExecutorRegistry::new();
        $(
            let executor: std::rc::Rc<dyn orq_workflows_1::workflows::contracts::NodeExecutor> = $executor.clone();
            registry.insert(executor.node_type(), executor);
        )*
        registry
    }};
}
pub(crate) use execs;

/// A manual trigger: TS's `T()`.
pub fn t() -> WorkflowNode {
    t_named("T")
}
/// TS's `T(id)`.
pub fn t_named(id: &str) -> WorkflowNode {
    node(id, WorkflowNodeType::TriggerManual, None)
}
/// `node(id, "code")`.
pub fn code_node(id: &str) -> WorkflowNode {
    node(id, WorkflowNodeType::Code, None)
}

/// `{ status: "succeeded", output }`.
pub fn ok(output: impl Into<Value>) -> NodeResult {
    NodeResult::succeeded(output)
}
/// `{ status: "succeeded", output, handle }`.
pub fn ok_on(output: impl Into<Value>, handle: &str) -> NodeResult {
    NodeResult::Succeeded { output: Some(output.into()), handle: Some(handle.into()), warnings: None }
}
/// `{ status: "failed", error: { kind, message } }`.
pub fn fail(kind: WorkflowBlockErrorKind, message: &str) -> NodeResult {
    NodeResult::failed(WorkflowBlockError::new(kind, message))
}
/// `{ status: "failed", error: { kind: "exception", message } }`.
pub fn boom(message: &str) -> NodeResult {
    fail(WorkflowBlockErrorKind::Exception, message)
}
/// `{ status: "stopped", as: "success", message }`.
pub fn stopped(message: &str) -> NodeResult {
    NodeResult::Stopped { r#as: StopAs::Success, message: Some(message.into()), output: None }
}

/// A typed value written as TS writes it.
#[track_caller]
pub fn of<T: DeserializeOwned>(value: Value) -> T {
    json::from_value(value).unwrap_or_else(|error| panic!("{}", error.message()))
}
pub fn js(value: &(impl Serialize + ?Sized)) -> Value {
    json::to_value(value)
}
/// `array.map((entry) => entry[key])`.
pub fn pluck(array: &Value, key: &str) -> Vec<Value> {
    array.as_array().into_iter().flatten().map(|entry| entry[key].clone()).collect()
}
/// `Object.keys(value)`, sorted; none when it is no object.
pub fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<_> = value.as_object().into_iter().flatten().map(|(key, _)| key.clone()).collect();
    keys.sort();
    keys
}
/// `value.includes(text)`, of a string or an array of strings.
pub fn has(value: &Value, text: &str) -> bool {
    match value {
        Value::String(value) => value.contains(text),
        Value::Array(entries) => entries.iter().any(|entry| entry == text),
        _ => false,
    }
}
/// `string ?? ""`.
pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}
pub fn wait_on(value: Value) -> Option<WaitingOn> {
    Some(of(value))
}

/// A run that ended.
pub struct Ended {
    pub run_id: String,
    /// What `waitForRun` answered: the summary, with `finalOutput`.
    pub result: Value,
    /// What `getRun` answers.
    pub run: Value,
}

fn finished(ended: &FinishedRun) -> Value {
    let mut result = js(&ended.summary);
    if let (Some(result), Some(output)) = (result.as_object_mut(), &ended.final_output) {
        result.insert("finalOutput".into(), output.clone());
    }
    result
}

impl Harness {
    /// `engine.run(id, request)`.
    pub async fn run(&self, id: &str, request: Value) -> Result<RunWorkflowResponse> {
        self.engine.run(id, of::<RunWorkflowRequest>(request), RunCaller::default()).await
    }
    /// `(await engine.run(id, request)).runId!`.
    pub async fn begin(&self, id: &str, request: Value) -> String {
        self.run(id, request).await.unwrap().run_id.expect("the run started")
    }
    /// `engine.run(id, request)`, refused: `statusCode` and `code`.
    pub async fn refused(&self, id: &str, request: Value) -> (i64, String) {
        refusal(self.run(id, request).await)
    }
    /// `await engine.waitForRun(runId)`.
    pub async fn ended(&self, run_id: &str) -> Value {
        finished(&self.engine.wait_for_run(run_id).await.unwrap())
    }
    /// `engine.waitForRun(runId)`, called now and awaited later.
    pub fn ending(&self, run_id: &str) -> Promise<Value> {
        let (h, run_id) = (self.clone(), run_id.to_owned());
        rt::spawn(async move { h.ended(&run_id).await })
    }
    /// `await engine.getRun(runId)`.
    pub async fn seen(&self, run_id: &str) -> Value {
        js(&self.engine.get_run(run_id).await.unwrap())
    }
    /// `await runStore.load(runId)`.
    pub async fn stored(&self, run_id: &str) -> Value {
        js(&self.run_store.load(run_id).await.unwrap())
    }
    /// [`Harness::begin`], [`Harness::ended`] and [`Harness::seen`].
    pub async fn run_to_end(&self, id: &str, request: Value) -> Ended {
        let run_id = self.begin(id, request).await;
        let result = self.ended(&run_id).await;
        let run = self.seen(&run_id).await;
        Ended { run_id, result, run }
    }
    /// `(await engine.fire(…)).runId!`.
    pub async fn fire(&self, id: &str, node: Option<&str>, kind: WorkflowTriggerKind, payload: Value, text: Option<&str>) -> String {
        self.engine.fire(fire_request(id, node, kind, payload, text)).await.unwrap().run_id.expect("the run started")
    }
    /// `await engine.cancel(runId)`.
    pub async fn cancel(&self, run_id: &str) -> bool {
        self.engine.cancel(run_id).await.unwrap()
    }
    /// The published events of one type (its wire name).
    pub fn published(&self, r#type: &str) -> Vec<Value> {
        self.events.borrow().iter().filter(|event| event.r#type.as_str() == r#type).map(|event| event.payload.clone()).collect()
    }
}

pub fn fire_request(id: &str, node: Option<&str>, kind: WorkflowTriggerKind, payload: Value, text: Option<&str>) -> FireRequest {
    FireRequest { workflow_id: id.into(), trigger_node_id: node.map(Into::into), payload: of(payload), kind, text: text.map(Into::into) }
}

/// The `statusCode` and `code` of the engine's refusal (a `WorkflowEngineError` or a `GateRefusal`).
#[track_caller]
pub fn refusal<T>(answer: Result<T>) -> (i64, String) {
    let Err(error) = answer else { panic!("it was not refused") };
    if let Some(error) = error.downcast_ref::<WorkflowEngineError>() {
        return (error.status_code, error.code.as_str().to_owned());
    }
    let error = error.downcast_ref::<GateRefusal>().unwrap_or_else(|| panic!("no refusal: {}", error.message()));
    (error.status_code, error.code.as_str().to_owned())
}

/// An engine over new fakes.
pub fn harness(workflows: Vec<Rc<Workflow>>, executors: NodeExecutorRegistry) -> Harness {
    create_harness(HarnessOptions { workflows, executors, ..HarnessOptions::default() })
}

/// A daemon that can be started again over what it left.
#[derive(Clone)]
pub struct Env(pub HarnessOptions);
impl std::ops::Deref for Env {
    type Target = HarnessOptions;
    fn deref(&self) -> &HarnessOptions {
        &self.0
    }
}
impl Env {
    /// Run ids are `<prefix>-0001`, ….
    pub fn new(workflows: Vec<Rc<Workflow>>, prefix: &str) -> Self {
        use super::testing::fakes::*;
        Self(HarnessOptions {
            clock: Some(ManualClock::starting_at("2026-09-28T10:00:00.000Z")),
            run_store: Some(InMemoryRunStore::new()),
            store: Some(InMemoryWorkflowStore::new(workflows)),
            secrets: Some(InMemorySecretStore::new()),
            projects: Some(FakeProjects::new()),
            sandbox: Some(FakeSandbox::new()),
            mint_id: Some(sequential_ids(prefix)),
            ..HarnessOptions::default()
        })
    }
    pub fn boot(&self, executors: NodeExecutorRegistry) -> Harness {
        create_harness(HarnessOptions { executors, ..self.0.clone() })
    }
    /// What is on disk.
    pub fn runs(&self) -> Rc<InMemoryRunStore> {
        self.0.run_store.clone().unwrap()
    }
}
/// Changes a run on disk.
pub fn rewrite(store: &InMemoryRunStore, run_id: &str, change: impl FnOnce(&mut PersistedRun)) {
    change(store.runs.borrow_mut().get_mut(run_id).expect("the run is on disk"));
}
/// Changes a run on disk, as JSON.
pub fn rewrite_json(store: &InMemoryRunStore, run_id: &str, change: impl FnOnce(&mut Value)) {
    rewrite(store, run_id, |run| {
        let mut value = js(run);
        change(&mut value);
        *run = of(value);
    });
}

/// Where a call waits until the test lets it go. Open at first.
#[derive(Clone, Default)]
pub struct Hold(Rc<RefCell<Option<Deferred<()>>>>);
impl Hold {
    /// The next calls wait.
    pub fn hold(&self) {
        *self.0.borrow_mut() = Some(Deferred::new());
    }
    /// Those waiting go on; the later ones do not wait.
    pub fn release(&self) {
        if let Some(held) = self.0.take() {
            held.resolve(());
        }
    }
    pub async fn passed(&self) {
        let held = self.0.borrow().as_ref().map(Deferred::promise);
        if let Some(held) = held {
            held.await;
        }
    }
}

/// The loop edge `<source>-loop-<target>`.
pub fn loop_edge(source: &str, target: &str, handle: &str, max_loops: i64, session: WorkflowLoopSessionMode) -> WorkflowEdge {
    WorkflowEdge {
        id: format!("{source}-loop-{target}"),
        r#loop: Some(WorkflowEdgeLoop { max_loops, session, extra: Map::new() }),
        ..edge_on(source, target, handle)
    }
}

/// An executor written as one function: TS's `{ type, execute }`.
pub struct FnExecutor {
    r#type: WorkflowNodeType,
    f: Box<dyn Fn(Rc<NodeExecutionContext>) -> LocalBoxFuture<'static, Result<NodeResult>>>,
}
#[async_trait(?Send)]
impl NodeExecutor for FnExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        self.r#type
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        (self.f)(ctx).await
    }
}
pub fn executor<F: Future<Output = Result<NodeResult>> + 'static>(
    r#type: WorkflowNodeType,
    f: impl Fn(Rc<NodeExecutionContext>) -> F + 'static,
) -> Rc<FnExecutor> {
    Rc::new(FnExecutor { r#type, f: Box::new(move |ctx| Box::pin(f(ctx))) })
}

/// The id of the run's first gate.
pub async fn gate_id_of(h: &Harness, run_id: &str) -> String {
    let run = h.seen(run_id).await;
    run["gates"].as_object().and_then(|gates| gates.keys().next()).expect("the run has a gate").clone()
}
impl Harness {
    /// `engine.decideGate(runId, gateId, request, { kind: "user" })`.
    pub async fn decide(&self, run_id: &str, gate_id: &str, request: Value) -> Result<DecideWorkflowGateResponse> {
        self.decide_as(run_id, gate_id, request, &CallerPrincipal::User).await
    }
    pub async fn decide_as(&self, run_id: &str, gate_id: &str, request: Value, principal: &CallerPrincipal) -> Result<DecideWorkflowGateResponse> {
        self.engine.decide_gate(run_id, gate_id, of(request), principal).await
    }
}
impl Harness {
    /// `engine.run(id, request, { startedBy })`: the run's id.
    pub async fn begin_as(&self, id: &str, request: Value, started_by: WorkflowRunStartedBy) -> String {
        self.engine.run(id, of(request), RunCaller { started_by: Some(started_by) }).await.unwrap().run_id.expect("the run started")
    }
    /// [`Harness::decide_as`], called now and awaited later.
    pub fn deciding(&self, run_id: &str, gate_id: &str, request: Value, principal: CallerPrincipal) -> Promise<Result<DecideWorkflowGateResponse>> {
        let (h, run_id, gate_id) = (self.clone(), run_id.to_owned(), gate_id.to_owned());
        rt::spawn(async move { h.decide_as(&run_id, &gate_id, request, &principal).await })
    }
}
impl Hold {
    pub fn held(&self) -> bool {
        self.0.borrow().is_some()
    }
}
/// The chat `id` started it.
pub fn thread(id: &str) -> WorkflowRunStartedBy {
    WorkflowRunStartedBy::Thread { session_id: id.into() }
}
/// The in-chat agent of `thread_id`.
pub fn agent_principal(thread_id: &str) -> CallerPrincipal {
    of(json!({ "kind": "agent", "threadId": thread_id, "projectPath": "" }))
}
/// `new Date(Date.parse(iso) + ms).toISOString()`.
#[track_caller]
pub fn later(iso: &Value, ms: i64) -> String {
    rt::date::iso(rt::date::parse_ms(iso.as_str().expect("an instant")).expect("an instant") + ms)
}
impl Hold {
    /// Every call of a fake's `method` passes here first, then answers `answer` (`None`: goes on with the fake's own method).
    pub fn hold_calls<A: 'static, R: Clone + 'static>(&self, method: &Patched<A, R>, answer: Option<R>) {
        let held = self.clone();
        method.set(move |_| {
            let (held, answer) = (held.clone(), answer.clone());
            async move {
                held.passed().await;
                Ok(answer)
            }
        });
    }
    /// Every save of `store` passes here first (what it saves is as it was when called).
    pub fn hold_saves(&self, store: &InMemoryRunStore) {
        self.hold_calls(&store.on_save, None);
    }
}
/// `delete value[key]`, for each key.
pub fn forget(value: &mut Value, keys: &[&str]) {
    let fields = value.as_object_mut().expect("an object");
    for key in keys {
        fields.shift_remove(*key);
    }
}
/// `{ code: 0, signal: null, timedOut: false, stdoutBytes: 0, stderrBytes: 0, result }`.
pub fn exit_with(result: SandboxResult) -> SandboxExit {
    SandboxExit { code: Some(0), result: Some(result), ..SandboxExit::default() }
}

/// The gates pushed to the person, in order.
#[derive(Clone, Default)]
pub struct Pushes(pub Rc<RefCell<Vec<WorkflowGateState>>>);
impl Pushes {
    /// A notifier that collects them here.
    pub fn notifier(&self) -> Rc<dyn WorkflowNotifier> {
        Rc::new(self.clone())
    }
    pub fn gate_ids(&self) -> Vec<String> {
        self.0.borrow().iter().map(|gate| gate.gate_id.clone()).collect()
    }
}
impl WorkflowNotifier for Pushes {
    fn run_finished(&self, _run: &WorkflowRunSummary, _workflow: &Workflow) {}
    fn gate_waiting(&self, gate: &WorkflowGateState, _workflow: &Workflow) {
        self.0.borrow_mut().push(gate.clone());
    }
}
