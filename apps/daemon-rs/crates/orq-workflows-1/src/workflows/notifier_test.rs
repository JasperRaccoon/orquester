//! The notifier cases of apps/daemon/src/workflows/{services,notifier}.test.ts, on this crate's own fakes.
use super::*;
use crate::workflows::contracts::ClockTimer;
use rt::date::Date;
use rt::json::{self, with};
use serde_json::{Value, json};
use std::cell::Cell;

struct TestClock(Cell<i64>);
impl Clock for TestClock {
    fn now(&self) -> Date {
        Date::from_ms(self.0.get())
    }
    fn set_timeout(&self, _f: Box<dyn FnOnce()>, _ms: i64) -> ClockTimer {
        ClockTimer::new(|| ())
    }
}

#[derive(Default)]
struct Push {
    runs: RefCell<Vec<WorkflowPushPayload>>,
    gates: RefCell<Vec<WorkflowGatePushPayload>>,
    fails: bool,
}
#[async_trait(?Send)]
impl WorkflowPushSender for Push {
    async fn notify_workflow_run(&self, payload: WorkflowPushPayload) -> rt::Result<()> {
        self.runs.borrow_mut().push(payload);
        if self.fails { Err(rt::Error::new("no subscription")) } else { Ok(()) }
    }
    async fn notify_workflow_gate(&self, payload: WorkflowGatePushPayload) -> rt::Result<()> {
        self.gates.borrow_mut().push(payload);
        Ok(())
    }
}

#[derive(Default)]
struct Warnings(RefCell<Vec<(String, Value)>>);
impl WorkflowLogger for Warnings {
    fn debug(&self, _msg: &str, _meta: Value) {}
    fn info(&self, _msg: &str, _meta: Value) {}
    fn warn(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push((msg.into(), meta));
    }
    fn error(&self, _msg: &str, _meta: Value) {}
}

fn wf(name: &str, on_failure: bool, on_success: bool) -> Workflow {
    json::from_value(json!({
        "id": "w1", "name": name, "enabled": true, "revision": 0, "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "keepFailedTempDays": 3,
            "notify": { "onFailure": on_failure, "onSuccess": on_success }
        },
        "nodes": [], "edges": [], "createdAt": "2026-09-28T09:00:00.000Z", "updatedAt": "2026-09-28T09:00:00.000Z"
    }))
    .unwrap()
}

fn run(status: &str, over: Value) -> WorkflowRunSummary {
    let base = json!({
        "id": "r-1", "workflowId": "w1", "workflowName": "Nightly", "status": status, "trigger": { "kind": "schedule" }, "test": false,
        "queuedAt": "2026-09-28T10:00:00.000Z", "durationMs": 125_000
    });
    json::from_value(with(base, over)).unwrap()
}

fn gate(over: Value) -> WorkflowGateState {
    let base = json!({
        "gateId": "g-1", "runId": "r-1", "workflowId": "w1", "nodeId": "G", "nodeName": "Approve", "source": "gate", "question": "Ship 1.2?",
        "choices": [{ "id": "approve", "label": "Approve", "comment": "none" }], "decider": { "kind": "human", "label": "you" }, "phase": "person",
        "openedAt": "2026-11-10T12:00:00.000Z", "escalated": false
    });
    json::from_value(with(base, over)).unwrap()
}

fn setup(push: Push) -> (Rc<Push>, Rc<TestClock>, Rc<Warnings>, Rc<dyn WorkflowNotifier>) {
    let (push, clock, logger) = (Rc::new(push), Rc::new(TestClock(Cell::new(1_790_000_000_000))), Rc::new(Warnings::default()));
    let notifier = create_workflow_notifier(WorkflowNotifierDeps { push: Some(push.clone()), clock: clock.clone(), logger: Some(logger.clone()) });
    (push, clock, logger, notifier)
}

/// pushes per settings.notify, debounced per workflow and kind
#[rt::test]
async fn pushes_per_settings_debounced_per_workflow_and_kind() {
    let (push, clock, _, notifier) = setup(Push::default());
    notifier.run_finished(&run("failed", json!({ "error": "A: boom" })), &wf("Nightly", true, false));
    notifier.run_finished(&run("failed", json!({ "error": "again" })), &wf("Nightly", true, false));
    notifier.run_finished(&run("succeeded", json!({})), &wf("Nightly", true, false));
    notifier.run_finished(&run("succeeded", json!({})), &wf("Nightly", true, true));
    notifier.run_finished(&run("cancelled", json!({})), &wf("Nightly", true, true));
    clock.0.set(clock.0.get() + 59_999);
    notifier.run_finished(&run("failed", json!({})), &wf("Nightly", true, true));
    let payload = |title: &str, body: &str| WorkflowPushPayload {
        title: title.into(),
        body: body.into(),
        tag: "workflow-w1".into(),
        workflow_id: "w1".into(),
        run_id: "r-1".into(),
    };
    assert_eq!(*push.runs.borrow(), [payload("Workflow failed: Nightly", "A: boom"), payload("Workflow finished: Nightly", "Finished in 2m 5s.")]);

    clock.0.set(clock.0.get() + 1);
    // Outside the window, so only the guards keep these two quiet.
    notifier.run_finished(&run("failed", json!({ "test": true })), &wf("Nightly", true, true));
    notifier.run_finished(&run("failed", json!({ "parentRunId": "p" })), &wf("Nightly", true, true));
    assert_eq!(push.runs.borrow().len(), 2);
    notifier.run_finished(&run("interrupted", json!({ "error": "x".repeat(241) })), &wf("Nightly", true, false));
    assert_eq!(push.runs.borrow().len(), 3);
    assert_eq!(push.runs.borrow()[2].body, format!("{}…", "x".repeat(239)));
    notifier.run_finished(&run("failed", json!({})), &wf("Nightly", false, true));
    assert_eq!(push.runs.borrow().len(), 3);
}

/// a gate waiting for the person pushes with its deep link; an escalation says who handed it over; a test gate pushes nothing
#[rt::test]
async fn a_waiting_gate_pushes_its_deep_link() {
    let (push, _, _, notifier) = setup(Push::default());
    let wf = wf("Deploy", true, false);
    notifier.gate_waiting(&gate(json!({})), &wf);
    let escalated = json!({ "gateId": "g-2", "escalated": true, "decider": { "kind": "agent", "label": "Reviewer agent (claude)" } });
    notifier.gate_waiting(&gate(escalated), &wf);
    notifier.gate_waiting(&gate(json!({ "gateId": "g-3", "test": true })), &wf);
    assert_eq!(
        json::to_value(&*push.gates.borrow()),
        json!([
            { "title": "Needs you: Deploy", "body": "Ship 1.2?", "tag": "workflow-gate-r-1-g-1", "workflowId": "w1", "runId": "r-1", "gateId": "g-1" },
            {
                "title": "Needs you: Deploy", "body": "Ship 1.2? — Reviewer agent (claude) handed it to you.", "tag": "workflow-gate-r-1-g-2",
                "workflowId": "w1", "runId": "r-1", "gateId": "g-2"
            }
        ])
    );
}

/// a long push body is never cut inside an emoji
#[rt::test]
async fn a_long_push_body_is_never_cut_inside_an_emoji() {
    let (push, _, _, notifier) = setup(Push::default());
    notifier.gate_waiting(&gate(json!({ "question": "x".repeat(238) + "😀x" })), &wf("Deploy", true, false));
    assert_eq!(push.gates.borrow()[0].body, format!("{}…", "x".repeat(238)));
}

#[rt::test]
async fn a_failed_push_is_logged() {
    let (_, _, logger, notifier) = setup(Push { fails: true, ..Push::default() });
    notifier.run_finished(&run("failed", json!({})), &wf("Nightly", true, false));
    assert_eq!(*logger.0.borrow(), [("workflow push failed".to_owned(), json!({ "error": "no subscription" }))]);
}
