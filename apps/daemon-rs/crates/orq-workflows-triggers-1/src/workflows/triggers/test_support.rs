//! Port of apps/daemon/src/workflows/triggers/test-support.ts
//!
//! Test helpers for the trigger modules (fake [`TriggerHost`], workflows, temporary state files).
use async_trait::async_trait;
use orq_api_5::api_pkg::{RunWorkflowResponse, Workflow, WorkflowNode, WorkflowNodeType, WorkflowRunSkipReason};
use orq_workflows_1::workflows::contracts::{EnabledTrigger, FireRequest, TriggerHost, WorkflowLogger};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use orq_workflows_testing_1::workflows::testing::manual_trigger_clock::ManualClock;
use rt::Result;
use rt::events::{Emitter, Subscription};
use rt::json::Value;
use rt::testing::TempDir;
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// A run the [`FakeHost`] was told not to start.
#[derive(Clone, Debug, PartialEq)]
pub struct SkippedFire {
    pub request: FireRequest,
    pub reason: WorkflowRunSkipReason,
}

/// A host that keeps what it is asked for. Shared as `Rc<FakeHost>`, which is an `Rc<dyn TriggerHost>` too.
pub struct FakeHost {
    pub workflows: RefCell<Vec<Rc<Workflow>>>,
    pub fired: RefCell<Vec<FireRequest>>,
    pub skipped: RefCell<Vec<SkippedFire>>,
    /// Called inside `fire` (to observe the state at fire time).
    pub on_fire: RefCell<Option<Rc<dyn Fn(&FireRequest)>>>,
    listeners: Emitter<()>,
}
impl FakeHost {
    /// Replaces a workflow (by id) and notifies listeners.
    pub fn put(&self, workflow: Rc<Workflow>) {
        todo!()
    }
    /// Deletes a workflow and notifies listeners.
    pub fn remove(&self, id: &str) {
        todo!()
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
        todo!()
    }
    async fn fire(&self, request: FireRequest) -> Result<RunWorkflowResponse> {
        todo!()
    }
    async fn record_skipped(&self, request: FireRequest, reason: WorkflowRunSkipReason) -> Result<()> {
        todo!()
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

/// A block named after its id; `extra` (`None` or an object) holds its other wire keys (`disabled`, …). Panics when `config` does not fit the
/// type.
#[track_caller]
pub fn node(id: &str, r#type: WorkflowNodeType, config: Value, extra: impl Into<Option<Value>>) -> WorkflowNode {
    todo!()
}

/// The enabled workflow `id` (in `/w/ws/app`, UTC) of these blocks. The keys of `overrides` (`None` or an object) replace the record's. Panics
/// when that is no valid workflow.
#[track_caller]
pub fn workflow(id: &str, nodes: Vec<WorkflowNode>, overrides: impl Into<Option<Value>>) -> Rc<Workflow> {
    todo!()
}

/// A [`WorkflowStateStore`] on a file of its own, removed when this is dropped. It derefs to the store: `state.get()`, and `state.clone()` is
/// the `Rc<WorkflowStateStore>`.
pub struct MemoryState {
    store: Rc<WorkflowStateStore>,
    root: TempDir,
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
    todo!()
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
    todo!()
}
