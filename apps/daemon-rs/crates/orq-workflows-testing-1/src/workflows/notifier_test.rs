//! Port of apps/daemon/src/workflows/notifier.test.ts
//!
//! The gate push (spec 2026-11-10 §6.4): one per person phase, deep-linking to the run and gate; none for a test run's gate.
use super::test_kit::*;
use super::testing::fakes::{ManualClock, flush, workflow};
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowGateState;
use orq_workflows_1::workflows::notifier::{
    WorkflowGatePushPayload, WorkflowNotifierDeps, WorkflowPushPayload, WorkflowPushSender, create_workflow_notifier,
};
use rt::Result;
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Pushed(RefCell<Vec<WorkflowGatePushPayload>>);
#[async_trait(?Send)]
impl WorkflowPushSender for Pushed {
    async fn notify_workflow_run(&self, _payload: WorkflowPushPayload) -> Result<()> {
        Ok(())
    }
    async fn notify_workflow_gate(&self, payload: WorkflowGatePushPayload) -> Result<()> {
        self.0.borrow_mut().push(payload);
        Ok(())
    }
}

fn gate(over: Value) -> WorkflowGateState {
    let mut gate = json!({
        "gateId": "g-1", "runId": "r-1", "workflowId": "w1", "nodeId": "G", "nodeName": "Approve", "source": "gate", "question": "Ship 1.2?",
        "choices": [{ "id": "approve", "label": "Approve", "comment": "none" }], "decider": { "kind": "human", "label": "you" }, "phase": "person",
        "openedAt": "2026-11-10T12:00:00.000Z", "escalated": false,
    });
    rt::json::spread(gate.as_object_mut().unwrap(), &over);
    of(gate)
}

/// a gate waiting for the person pushes with its deep link; an escalation says who handed it over; a test gate pushes nothing
#[rt::test]
async fn a_gate_waiting_for_the_person_pushes_with_its_deep_link() {
    let pushed = Rc::new(Pushed::default());
    let notifier = create_workflow_notifier(WorkflowNotifierDeps { push: Some(pushed.clone()), clock: ManualClock::new(), logger: None });
    let wf = workflow("w1", vec![t()], vec![], json!({ "name": "Deploy" }));
    notifier.gate_waiting(&gate(json!({})), &wf);
    let handed = json!({ "gateId": "g-2", "escalated": true, "decider": { "kind": "agent", "label": "Reviewer agent (claude)" } });
    notifier.gate_waiting(&gate(handed), &wf);
    notifier.gate_waiting(&gate(json!({ "gateId": "g-3", "test": true })), &wf);
    flush().await;
    let push = |gate_id: &str, body: &str| WorkflowGatePushPayload {
        push: WorkflowPushPayload {
            title: "Needs you: Deploy".into(),
            body: body.into(),
            tag: format!("workflow-gate-r-1-{gate_id}"),
            workflow_id: "w1".into(),
            run_id: "r-1".into(),
        },
        gate_id: gate_id.into(),
    };
    assert_eq!(*pushed.0.borrow(), [push("g-1", "Ship 1.2?"), push("g-2", "Ship 1.2? — Reviewer agent (claude) handed it to you.")]);
}
