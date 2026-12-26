//! Port of apps/daemon/src/workflows/notifier.ts
//!
//! Automated workflows: the Web Push for a finished run (spec §5.11), per `settings.notify`: on failure by default, on success
//! when asked. Debounced per workflow and kind, so a schedule failing every minute pushes once a window. The toast and the
//! Attention Center entry are client-side, driven by `workflowRun.finished`.
use super::contracts::{Clock, WorkflowLogger, WorkflowNotifier};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{Workflow, WorkflowGateState, WorkflowRunSummary};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::ops::Deref;
use std::rc::Rc;

/// A run's push.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPushPayload {
    pub title: String,
    pub body: String,
    /// Replaces an earlier notification of the same workflow.
    pub tag: String,
    pub workflow_id: String,
    pub run_id: String,
}

/// A gate waiting for the person (spec 2026-11-10 §6.4): the push deep-links to the run with the gate selected.
/// `workflow_id`/`run_id` are the gate's own run (a sub-workflow's child run for a gate inside one).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGatePushPayload {
    #[serde(flatten)]
    pub push: WorkflowPushPayload,
    pub gate_id: String,
}
impl Deref for WorkflowGatePushPayload {
    type Target = WorkflowPushPayload;
    fn deref(&self) -> &WorkflowPushPayload {
        &self.push
    }
}

/// Sends the pushes (the daemon's PushService).
#[async_trait(?Send)]
pub trait WorkflowPushSender {
    /// `PushService::notify_workflow_run`.
    async fn notify_workflow_run(&self, payload: WorkflowPushPayload) -> rt::Result<()>;
    /// `PushService::notify_workflow_gate`. Optional in TS: sends nothing.
    async fn notify_workflow_gate(&self, _payload: WorkflowGatePushPayload) -> rt::Result<()> {
        Ok(())
    }
}

/// What [`create_workflow_notifier`] runs on.
#[derive(Clone)]
pub struct WorkflowNotifierDeps {
    /// `None` disables pushes.
    pub push: Option<Rc<dyn WorkflowPushSender>>,
    /// Only `now` is read.
    pub clock: Rc<dyn Clock>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// `createWorkflowNotifier`'s object.
#[expect(dead_code, reason = "surface stage")]
struct PushNotifier {
    deps: WorkflowNotifierDeps,
    /// `<workflowId>:<failed|finished>` → when (ms) its last push went out.
    last: RefCell<IndexMap<String, i64>>,
}

impl WorkflowNotifier for PushNotifier {
    fn run_finished(&self, run: &WorkflowRunSummary, workflow: &Workflow) {
        todo!("{} {}", run.id, workflow.id)
    }
    fn gate_waiting(&self, gate: &WorkflowGateState, workflow: &Workflow) {
        todo!("{} {}", gate.gate_id, workflow.id)
    }
}

/// The notifier that pushes finished runs and waiting gates. It never waits for a push; a failed one is logged.
pub fn create_workflow_notifier(deps: WorkflowNotifierDeps) -> Rc<dyn WorkflowNotifier> {
    Rc::new(PushNotifier { deps, last: RefCell::default() })
}
