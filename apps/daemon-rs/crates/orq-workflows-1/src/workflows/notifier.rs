//! Port of apps/daemon/src/workflows/notifier.ts
//!
//! Automated workflows: the Web Push for a finished run (spec §5.11), per `settings.notify`: on failure by default, on success
//! when asked. Debounced per workflow and kind, so a schedule failing every minute pushes once a window. The toast and the
//! Attention Center entry are client-side, driven by `workflowRun.finished`.
use super::contracts::{Clock, WorkflowLogger, WorkflowNotifier};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{Workflow, WorkflowGateState, WorkflowRunStatus, WorkflowRunSummary};
use rt::str16;
use serde::{Deserialize, Serialize};
use serde_json::json;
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

/// In UTF-16 units.
const MAX_BODY: i64 = 240;
const DEBOUNCE_MS: i64 = 60_000;

/// "" for an unknown duration.
fn format_duration(ms: Option<i64>) -> String {
    let Some(ms) = ms else { return String::new() };
    // `Math.round(ms / 1000)`: halves go up.
    let seconds = ms.saturating_add(500).div_euclid(1000);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m {}s", seconds % 60);
    }
    format!("{}h {}m", minutes / 60, minutes % 60)
}

fn clip_body(body: String) -> String {
    if str16::len(&body) as i64 > MAX_BODY { format!("{}…", str16::slice(&body, 0, MAX_BODY - 1)) } else { body }
}

/// Starts a push nobody waits for; its failure is logged as `failed`.
fn send(push: impl Future<Output = rt::Result<()>> + 'static, logger: Option<Rc<dyn WorkflowLogger>>, failed: &'static str) {
    rt::spawn(async move {
        if let Err(error) = push.await
            && let Some(logger) = logger
        {
            logger.warn(failed, json!({ "error": error.message() }));
        }
    })
    .detach();
}

/// `createWorkflowNotifier`'s object.
struct PushNotifier {
    deps: WorkflowNotifierDeps,
    /// `<workflowId>:<failed|finished>` → when (ms) its last push went out.
    last: RefCell<IndexMap<String, i64>>,
}

impl WorkflowNotifier for PushNotifier {
    fn run_finished(&self, run: &WorkflowRunSummary, workflow: &Workflow) {
        // A test run's user is watching; a child run's failure is its parent's to report.
        if run.test || run.parent_run_id.is_some() {
            return;
        }
        let failure = matches!(run.status, WorkflowRunStatus::Failed | WorkflowRunStatus::Interrupted);
        let success = matches!(run.status, WorkflowRunStatus::Succeeded | WorkflowRunStatus::Stopped);
        if !failure && !success {
            return;
        }
        let notify = &workflow.settings.notify;
        if !(if failure { notify.on_failure } else { notify.on_success }) {
            return;
        }
        let key = format!("{}:{}", workflow.id, if failure { "failed" } else { "finished" });
        let now = self.deps.clock.now().get_time() as i64;
        {
            let mut last = self.last.borrow_mut();
            last.retain(|_, at| now - *at < DEBOUNCE_MS);
            if last.contains_key(&key) {
                return;
            }
            last.insert(key, now);
        }
        let duration = format_duration(run.duration_ms);
        let body = if failure {
            run.error.clone().unwrap_or_else(|| "The run failed.".into())
        } else if duration.is_empty() {
            "Finished.".into()
        } else {
            format!("Finished in {duration}.")
        };
        let payload = WorkflowPushPayload {
            title: format!("{}: {}", if failure { "Workflow failed" } else { "Workflow finished" }, workflow.name),
            body: clip_body(body),
            tag: format!("workflow-{}", workflow.id),
            workflow_id: workflow.id.clone(),
            run_id: run.id.clone(),
        };
        let Some(push) = self.deps.push.clone() else { return };
        send(async move { push.notify_workflow_run(payload).await }, self.deps.logger.clone(), "workflow push failed");
    }
    /// Once per person phase (the engine records it), so never debounced: every waiting gate is told. A test run's gate is answered
    /// in the editor and pushes nothing. `settings.notify` does not apply: nobody else would ever learn the gate waits.
    fn gate_waiting(&self, gate: &WorkflowGateState, workflow: &Workflow) {
        if gate.test == Some(true) {
            return;
        }
        let Some(push) = self.deps.push.clone() else { return };
        let body = if gate.escalated {
            format!("{} — {} handed it to you.", gate.question, gate.decider.label)
        } else {
            gate.question.clone()
        };
        let payload = WorkflowGatePushPayload {
            push: WorkflowPushPayload {
                title: format!("Needs you: {}", workflow.name),
                body: clip_body(body),
                tag: format!("workflow-gate-{}-{}", gate.run_id, gate.gate_id),
                workflow_id: gate.workflow_id.clone(),
                run_id: gate.run_id.clone(),
            },
            gate_id: gate.gate_id.clone(),
        };
        send(async move { push.notify_workflow_gate(payload).await }, self.deps.logger.clone(), "workflow gate push failed");
    }
}

/// The notifier that pushes finished runs and waiting gates. It never waits for a push; a failed one is logged.
pub fn create_workflow_notifier(deps: WorkflowNotifierDeps) -> Rc<dyn WorkflowNotifier> {
    Rc::new(PushNotifier { deps, last: RefCell::default() })
}

#[cfg(test)]
#[path = "notifier_test.rs"]
mod notifier_test;
