//! Port of apps/daemon/src/workflows/engine.outcomes.test.ts
//!
//! Typed outcomes in the engine: `report_step_result` finds the reporting pass from the calling chat and the pass's
//! recorded sessions (never the session's owner), validates, persists before answering and lets a later call replace an earlier one; the outcome
//! handle routes the walk and the other outcomes' edges die; a disabled agent with outcomes passes through on its first outcome; a pin picks its
//! handle with `outcome`.
use super::test_kit::*;
use super::testing::fakes::{controlled_executor, edge, edge_on, flush, node_with, workflow};
use super::testing::harness::{Harness, answers, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{ReportWorkflowStepResponse, StepReportArgs, Workflow, WorkflowBlockErrorKind as Kind, WorkflowNode};
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, WorkflowEngine};
use orq_workflows_2::workflows::run_context::WorkflowEngineError;
use rt::json::Value;
use rt::{Error, Result};
use serde_json::json;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

fn outcomes() -> Value {
    json!([{ "id": "approved", "label": "Approved" }, { "id": "changes_requested" }])
}
fn agent(id: &str, config: Value, extra: Value) -> WorkflowNode {
    let mut merged = json!({ "prompt": { "kind": "text", "text": "Review." }, "chain": [{ "agent": "claude", "model": "opus" }] });
    rt::json::spread(merged.as_object_mut().unwrap(), &config);
    node_with(id, Agent, merged, extra)
}

/// The graph Review →(approved) Ship, →(changes_requested) Fix.
fn review_graph(review_config: Value, review_extra: Value, extra: Value) -> Rc<Workflow> {
    workflow(
        "w1",
        vec![t(), agent("Review", review_config, review_extra), code_node("Ship"), code_node("Fix")],
        vec![edge("T", "Review"), edge_on("Review", "Ship", "outcome:approved"), edge_on("Review", "Fix", "outcome:changes_requested")],
        extra,
    )
}

/// Persist the agent block's WaitingOn the way the executor does once it has a session.
async fn hold_session(ctx: &NodeExecutionContext, session_id: &str, known: &[&str]) {
    let waiting_on = json!({
        "kind": "agent",
        "sessionId": session_id,
        "commandId": "c1",
        "command": "turn",
        "baseline": null,
        "deadlineAt": "2099-01-01T00:00:00.000Z",
        "phase": "watching",
        "state": { "v": 1, "knownSessionIds": known },
    });
    ctx.set_waiting_on(wait_on(waiting_on)).await.unwrap();
}

async fn wait_for(check: impl Fn() -> bool) {
    for _ in 0..200 {
        if check() {
            break;
        }
        flush().await;
    }
    assert!(check(), "condition never held");
}

async fn report(h: &Harness, session_id: &str, args: Value) -> Result<ReportWorkflowStepResponse> {
    h.engine.report_step_result(session_id, StepReportArgs::from(&args)).await
}
/// The code and the message of the refusal.
async fn refused(h: &Harness, session_id: &str, args: Value) -> (String, String) {
    let error = report(h, session_id, args).await.unwrap_err();
    let error = error.downcast_ref::<WorkflowEngineError>().unwrap_or_else(|| panic!("{}", error.message()));
    (error.code.as_str().to_owned(), error.message.clone())
}

// engine: report_step_result

/// records on the running pass, refuses others, validates precisely, replaces until settle; the outcome routes the walk
#[rt::test]
async fn records_on_the_running_pass() {
    let agents = controlled_executor(Agent);
    let code = scripted(Code, []);
    let outputs = json!([{ "name": "pr_url", "type": "string" }, { "name": "count", "type": "number", "required": false }]);
    let graph = review_graph(json!({ "outcomes": outcomes(), "outputs": outputs }), json!({}), json!({}));
    let h = harness(vec![graph], execs![agents, code]);
    let run_id = h.begin("w1", json!({})).await;
    wait_for(|| agents.count() == 1).await;
    let call = agents.call(0);

    // Before the block holds a session nobody can report.
    let (code_, message) = refused(&h, "s-1", json!({ "outcome": "approved", "summary": "x", "outputs": { "pr_url": "u" } })).await;
    assert_eq!(code_, "NOT_A_WORKFLOW_STEP");
    assert_eq!(message, "This chat is not a workflow step that reports a result.");
    // The pass's sessions: its current one and one an account failover left behind.
    hold_session(&call.ctx, "s-2", &["s-1", "s-2"]).await;
    assert_eq!(refused(&h, "stranger", json!({ "outcome": "approved", "summary": "x" })).await.0, "NOT_A_WORKFLOW_STEP");

    let (code_, message) = refused(&h, "s-2", json!({ "outcome": "lgtm", "summary": "x", "outputs": { "count": "many" } })).await;
    assert_eq!(code_, "INVALID_REPORT");
    assert_eq!(
        message,
        "The report was not recorded:\n- outcome \"lgtm\" is not one of this step's outcomes: use `approved` or `changes_requested`.\n- outputs.pr_url is required: a string.\n- outputs.count must be a number."
    );
    assert_eq!(call.ctx.step_report(), None, "a refused call stores nothing");

    let nits = json!({ "outcome": "changes_requested", "summary": "nits", "outputs": { "pr_url": "u1", "count": "2" } });
    let first = report(&h, "s-1", nits).await.unwrap();
    assert!(!first.replaced);
    assert_eq!(first.node_name, "Review");
    assert_eq!(js(&first.report)["outputs"], json!({ "pr_url": "u1", "count": 2 }), "number text is coerced");
    // Persisted before the answer.
    let stored = h.stored(&run_id).await["blocks"]["Review"]["report"].take();
    assert_eq!(stored["outcome"], "changes_requested");
    assert_eq!(stored["sessionId"], "s-1");

    let second = report(&h, "s-2", json!({ "outcome": "approved", "summary": "fixed", "outputs": { "pr_url": "u2" } })).await.unwrap();
    assert!(second.replaced);
    let reported = js(&call.ctx.step_report());
    assert_eq!(reported["outcome"], "approved");

    let output = json!({ "text": "", "outcome": reported["outcome"], "summary": reported["summary"], "outputs": reported["outputs"] });
    call.resolve(ok_on(output, &format!("outcome:{}", text(&reported["outcome"]))));
    h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["blocks"]["Review"]["handle"], "outcome:approved");
    assert_eq!(run["blocks"]["Review"]["report"]["summary"], "fixed");
    assert_eq!(code.seen(), ["Ship"]);
    assert_eq!(run["blocks"]["Fix"]["status"], "skipped", "the other outcome's edge is dead");
    assert!(has(&run["takenEdges"], "Review-outcome:approved-Ship"));
    assert!(has(&run["deadEdges"], "Review-outcome:changes_requested-Fix"));
    // A settled block takes no more reports.
    assert_eq!(refused(&h, "s-2", json!({ "outcome": "approved", "summary": "late" })).await.0, "NOT_A_WORKFLOW_STEP");
}

/// a report that cannot be saved is refused, and recorded once it can
#[rt::test]
async fn a_report_that_cannot_be_saved_is_refused() {
    let agents = controlled_executor(Agent);
    let graph = review_graph(json!({ "outcomes": outcomes() }), json!({}), json!({}));
    let h = harness(vec![graph], execs![agents, scripted(Code, [])]);
    let run_id = h.begin("w1", json!({})).await;
    wait_for(|| agents.count() == 1).await;
    hold_session(&agents.call(0).ctx, "s-1", &["s-1"]).await;
    let args = json!({ "outcome": "approved", "summary": "x" });
    h.run_store.on_save.set(|_| async { Err(Error::new("ENOSPC: no space left on device")) });
    let message = "The report could not be saved (ENOSPC: no space left on device); call report_step_result again.";
    assert_eq!(refused(&h, "s-1", args.clone()).await, ("WORKFLOWS_UNAVAILABLE".to_owned(), message.to_owned()));
    h.run_store.on_save.clear();
    assert!(report(&h, "s-1", args).await.unwrap().recorded);
    assert_eq!(h.stored(&run_id).await["blocks"]["Review"]["report"]["outcome"], "approved");
}

/// matches the pass's recorded sessions, not the session owner: a continue block reports through the chat it reuses
#[rt::test]
async fn matches_the_passs_recorded_sessions() {
    let agents = controlled_executor(Agent);
    let review = agent("Review", json!({ "outcomes": outcomes(), "session": { "kind": "continue", "fromNode": "Write" } }), json!({}));
    let wf = workflow(
        "w1",
        vec![t(), agent("Write", json!({}), json!({})), review, code_node("Ship")],
        vec![edge("T", "Write"), edge("Write", "Review"), edge_on("Review", "Ship", "outcome:approved")],
        None,
    );
    let h = harness(vec![wf], execs![agents, scripted(Code, [])]);
    let run_id = h.begin("w1", json!({})).await;
    wait_for(|| agents.count() == 1).await;
    // Write does not declare outcomes: its chat is not a reporting step.
    hold_session(&agents.call(0).ctx, "chat-1", &["chat-1"]).await;
    assert_eq!(refused(&h, "chat-1", json!({ "summary": "x" })).await.0, "NOT_A_WORKFLOW_STEP");
    agents.call(0).resolve(ok(json!({ "text": "w", "sessionId": "chat-1" })));
    wait_for(|| agents.count() == 2).await;
    hold_session(&agents.call(1).ctx, "chat-1", &["chat-1"]).await;
    let recorded = report(&h, "chat-1", json!({ "outcome": "approved", "summary": "ok" })).await.unwrap();
    assert_eq!(recorded.node_id, "Review");
    agents.call(1).resolve(ok_on(json!({}), "outcome:approved"));
    h.ended(&run_id).await;
}

/// two running passes hold one session: the most recently started pass owns the report
#[rt::test]
async fn the_most_recently_started_pass_owns_the_report() {
    let agents = controlled_executor(Agent);
    let gate = controlled_executor(Code);
    let declares = || json!({ "outcomes": outcomes() });
    let wf = workflow(
        "w1",
        vec![t(), agent("A", declares(), json!({})), code_node("X"), agent("B", declares(), json!({}))],
        vec![edge("T", "A"), edge("T", "X"), edge("X", "B")],
        None,
    );
    let h = harness(vec![wf], execs![agents, gate]);
    let run_id = h.begin("w1", json!({})).await;
    wait_for(|| agents.count() == 1 && gate.count() == 1).await;
    hold_session(&agents.call(0).ctx, "shared", &["shared"]).await;
    assert_eq!(report(&h, "shared", json!({ "outcome": "approved", "summary": "a" })).await.unwrap().node_id, "A");
    h.clock.advance(1_000).await;
    gate.call(0).resolve(ok(Value::Null));
    wait_for(|| agents.count() == 2).await;
    hold_session(&agents.call(1).ctx, "shared", &["shared"]).await;
    let recorded = report(&h, "shared", json!({ "outcome": "approved", "summary": "b" })).await.unwrap();
    assert_eq!(recorded.node_id, "B", "B started later");
    for index in 0..2 {
        agents.call(index).resolve(ok_on(json!({}), "outcome:approved"));
    }
    h.ended(&run_id).await;
}

/// a new attempt reports afresh: a retried block's earlier report is cleared
#[rt::test]
async fn a_new_attempt_reports_afresh() {
    let attempts = Rc::new(Cell::new(0));
    let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let booted: Rc<OnceCell<Harness>> = Rc::default();
    let agents = {
        let (attempts, seen, booted) = (attempts.clone(), seen.clone(), booted.clone());
        executor(Agent, move |ctx| {
            let (attempts, seen, booted) = (attempts.clone(), seen.clone(), booted.clone());
            async move {
                attempts.set(attempts.get() + 1);
                seen.borrow_mut().push(ctx.step_report().and_then(|report| report.outcome));
                let attempt = attempts.get();
                let session = format!("s-{attempt}");
                hold_session(&ctx, &session, &[&session]).await;
                if attempt == 1 {
                    report(booted.get().unwrap(), "s-1", json!({ "outcome": "approved", "summary": "x" })).await?;
                    ctx.set_waiting_on(None).await?;
                    return Ok(fail(Kind::AgentError, "boom"));
                }
                ctx.set_waiting_on(None).await?;
                Ok(fail(Kind::NoReport, "none"))
            }
        })
    };
    let graph = review_graph(json!({ "outcomes": outcomes() }), json!({ "retry": { "maxTries": 3, "delaySeconds": 0 } }), json!({}));
    let h = harness(vec![graph], execs![agents, scripted(Code, [])]);
    assert!(booted.set(h.clone()).is_ok());
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(*seen.borrow(), [None, None, None]);
    assert_eq!(attempts.get(), 3, "no_report is retried");
    assert_eq!(run["blocks"]["Review"]["error"]["kind"], "no_report");
    assert_eq!(run["blocks"]["Review"].get("report"), None);
}

// engine: disabled and pinned agent blocks with outcomes

/// a disabled agent with outcomes passes its input through on its first outcome
#[rt::test]
async fn a_disabled_agent_passes_through_on_its_first_outcome() {
    let code = scripted(Code, []);
    let graph = review_graph(json!({ "outcomes": outcomes() }), json!({ "disabled": true }), json!({}));
    let h = harness(vec![graph], execs![scripted(Agent, []), code]);
    let run = h.run_to_end("w1", json!({ "input": 7 })).await.run;
    assert_eq!(run["blocks"]["Review"]["handle"], "outcome:approved");
    assert_eq!(run["blocks"]["Review"]["output"], json!({ "kind": "manual", "input": 7 }));
    assert_eq!(code.seen(), ["Ship"]);
    assert_eq!(run["blocks"]["Fix"]["status"], "skipped");
}

/// a pin with an outcome picks that handle, in a test run and as a seed of a run from a later block
#[rt::test]
async fn a_pin_with_an_outcome_picks_that_handle() {
    let code = scripted(Code, []);
    let agents = scripted(Agent, [("Review", answers(|_| ok_on(json!({ "ran": true }), "outcome:approved")))]);
    let pinned = json!({ "pinned": { "Review": { "outcome": "changes_requested", "text": "pinned" } } });
    let h = harness(vec![review_graph(json!({ "outcomes": outcomes() }), json!({}), pinned)], execs![agents, code]);
    let run = h.run_to_end("w1", json!({ "test": true, "usePinned": true })).await.run;
    assert_eq!(run["blocks"]["Review"]["pinned"], true);
    assert_eq!(run["blocks"]["Review"]["handle"], "outcome:changes_requested");
    assert!(agents.seen().is_empty());
    assert_eq!(code.seen(), ["Fix"]);

    // "Run from here" seeds upstream from pins the same way.
    code.seen.borrow_mut().clear();
    let run = h.run_to_end("w1", json!({ "fromNodeId": "Fix" })).await.run;
    assert_eq!(run["blocks"]["Review"]["handle"], "outcome:changes_requested");
    assert_eq!(code.seen(), ["Fix"]);
}
