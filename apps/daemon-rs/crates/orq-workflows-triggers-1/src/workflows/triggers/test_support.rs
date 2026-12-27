//! Port of apps/daemon/src/workflows/triggers/test-support.ts
//!
//! Test helpers for the trigger modules (fake [`TriggerHost`], workflows, temporary state files).
use async_trait::async_trait;
use orq_api_5::api_pkg::{RunWorkflowResponse, Workflow, WorkflowNode, WorkflowNodeType, WorkflowRunSkipReason};
use orq_config_3::config_pkg::WORKFLOW_RECORD_SCHEMA;
use orq_workflows_1::workflows::contracts::{EnabledTrigger, FireRequest, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::{WorkflowStateStore, WorkflowStateStoreOptions};
use orq_workflows_testing_1::workflows::testing::manual_trigger_clock::ManualClock;
use rt::Result;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// A run the [`FakeHost`] was told not to start.
#[derive(Clone, Debug, PartialEq)]
pub struct SkippedFire {
    pub request: FireRequest,
    pub reason: WorkflowRunSkipReason,
}

/// [`FakeHost::on_fire`].
pub type OnFire = Rc<dyn Fn(&FireRequest)>;

/// A host that keeps what it is asked for. Shared as `Rc<FakeHost>`, which is an `Rc<dyn TriggerHost>` too.
pub struct FakeHost {
    pub workflows: RefCell<Vec<Rc<Workflow>>>,
    pub fired: RefCell<Vec<FireRequest>>,
    pub skipped: RefCell<Vec<SkippedFire>>,
    /// Called inside `fire` (to observe the state at fire time).
    pub on_fire: RefCell<Option<OnFire>>,
    listeners: Emitter<()>,
}
impl FakeHost {
    /// Replaces a workflow (by id) and notifies listeners.
    pub fn put(&self, workflow: Rc<Workflow>) {
        let mut workflows = self.workflows.borrow_mut();
        workflows.retain(|other| other.id != workflow.id);
        workflows.push(workflow);
        drop(workflows);
        self.changed();
    }
    /// Deletes a workflow and notifies listeners.
    pub fn remove(&self, id: &str) {
        self.workflows.borrow_mut().retain(|workflow| workflow.id != id);
        self.changed();
    }
    /// Notifies listeners.
    pub fn changed(&self) {
        self.listeners.emit(&());
    }
    /// A copy of [`FakeHost::fired`].
    pub fn fired(&self) -> Vec<FireRequest> {
        self.fired.borrow().clone()
    }
    /// A copy of [`FakeHost::skipped`].
    pub fn skipped(&self) -> Vec<SkippedFire> {
        self.skipped.borrow().clone()
    }
}
#[async_trait(?Send)]
impl TriggerHost for FakeHost {
    fn enabled_triggers(&self, r#type: WorkflowNodeType) -> Vec<EnabledTrigger> {
        let workflows = self.workflows.borrow();
        let enabled = workflows.iter().filter(|workflow| workflow.enabled);
        let triggers = enabled.flat_map(|workflow| {
            let nodes = workflow.nodes.iter().filter(|node| node.node_type() == r#type);
            nodes.map(|node| EnabledTrigger { workflow: workflow.clone(), node: Rc::new(node.clone()) })
        });
        triggers.collect()
    }
    async fn fire(&self, request: FireRequest) -> Result<RunWorkflowResponse> {
        let on_fire = self.on_fire.borrow().clone();
        if let Some(on_fire) = on_fire {
            on_fire(&request);
        }
        self.fired.borrow_mut().push(request);
        Ok(RunWorkflowResponse { run_id: Some(format!("run-{}", self.fired.borrow().len())), ..Default::default() })
    }
    async fn record_skipped(&self, request: FireRequest, reason: WorkflowRunSkipReason) -> Result<()> {
        self.skipped.borrow_mut().push(SkippedFire { request, reason });
        Ok(())
    }
    fn on_definitions_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.listeners.on(move |()| listener())
    }
}

/// A [`FakeHost`] with these definitions.
pub fn fake_host(workflows: Vec<Rc<Workflow>>) -> Rc<FakeHost> {
    Rc::new(FakeHost {
        workflows: RefCell::new(workflows),
        fired: RefCell::default(),
        skipped: RefCell::default(),
        on_fire: RefCell::default(),
        listeners: Emitter::new(),
    })
}

/// `{ ...record, ...extra }`.
#[track_caller]
fn spread(record: &mut Value, extra: Option<Value>) {
    let Some(extra) = extra else { return };
    let (Value::Object(record), Value::Object(extra)) = (record, extra) else { panic!("not an object") };
    record.extend(extra);
}

/// A block named after its id; `extra` (`None` or an object) holds its other wire keys (`disabled`, …). Panics when `config` does not fit the
/// type.
#[track_caller]
pub fn node(id: &str, r#type: WorkflowNodeType, config: Value, extra: impl Into<Option<Value>>) -> WorkflowNode {
    let name = rt::re!(r"^[^A-Za-z]").replace(&rt::re!(r"[^A-Za-z0-9_]", "g").replace(id, "_"), "N");
    let mut block = json!({ "id": id, "type": r#type, "name": name, "position": { "x": 0, "y": 0 }, "config": config });
    spread(&mut block, extra.into());
    json::from_value(block).unwrap_or_else(|error| panic!("node {id}: {error}"))
}

/// The enabled workflow `id` (in `/w/ws/app`, UTC) of these blocks. The keys of `overrides` (`None` or an object) replace the record's. Panics
/// when that is no valid workflow.
#[track_caller]
pub fn workflow(id: &str, nodes: Vec<WorkflowNode>, overrides: impl Into<Option<Value>>) -> Rc<Workflow> {
    let mut record = json!({
        "id": id,
        "name": id,
        "enabled": true,
        "revision": 1,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": nodes,
        "edges": [],
        "createdAt": "2026-09-28T10:00:00.000Z",
        "updatedAt": "2026-09-28T10:00:00.000Z",
    });
    spread(&mut record, overrides.into());
    Rc::new(WORKFLOW_RECORD_SCHEMA.parse_as(&record).unwrap_or_else(|error| panic!("workflow {id}: {error}")))
}

/// A [`WorkflowStateStore`] on a file of its own, removed when this is dropped. It derefs to the store: `state.get()`, and `state.clone()` is
/// the `Rc<WorkflowStateStore>`.
pub struct MemoryState {
    store: Rc<WorkflowStateStore>,
    _root: TempDir,
}
impl Deref for MemoryState {
    type Target = Rc<WorkflowStateStore>;
    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

/// An empty state in a temporary directory. Keep it for as long as the state is written.
#[track_caller]
pub fn memory_state() -> MemoryState {
    let root = temp_dir("orq-trigger-state-");
    MemoryState { store: WorkflowStateStore::new(WorkflowStateStoreOptions { path: root.join("state.json"), logger: None }), _root: root }
}

struct SilentLogger;
impl WorkflowLogger for SilentLogger {
    fn debug(&self, _msg: &str, _meta: Value) {}
    fn info(&self, _msg: &str, _meta: Value) {}
    fn warn(&self, _msg: &str, _meta: Value) {}
    fn error(&self, _msg: &str, _meta: Value) {}
}

/// TS's `silentLogger`: a logger that does nothing.
pub fn silent_logger() -> Rc<dyn WorkflowLogger> {
    Rc::new(SilentLogger)
}

/// Moves the manual clock forward by `ms`, one due timer at a time, waiting for the async work each timer starts (`idle`) before looking for the
/// next one: `advance(&clock, || poller.idle(), 5_000)`.
pub async fn advance(clock: &ManualClock, idle: impl AsyncFn(), ms: i64) {
    let mut remaining = ms;
    idle().await;
    while let Some(next) = clock.pending().first().copied().filter(|next| *next <= remaining) {
        clock.advance(next);
        remaining -= next;
        idle().await;
    }
    clock.advance(remaining);
    idle().await;
}
