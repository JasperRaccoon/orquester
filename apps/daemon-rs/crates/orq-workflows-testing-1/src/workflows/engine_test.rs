//! Port of apps/daemon/src/workflows/engine.test.ts
use super::test_kit::*;
use super::testing::fakes::{controlled_executor, edge, edge_on, flush, flush_rounds, node, node_with, workflow};
use super::testing::harness::{Harness, NotifiedRun, ScriptedBehavior, answers, answers_async, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{
    Workflow, WorkflowBlockError, WorkflowBlockErrorKind as Kind, WorkflowEdge, WorkflowNode, WorkflowNodeType, WorkflowRunSkipReason, WorkflowRunStatus, WorkflowTriggerKind,
};
use orq_workflows_1::workflows::contracts::{
    ListRunsOptions, NodeExecutionContext, NodeOutput, NodeResult, RunStore, TempProjectSource, TriggerHost, WorkflowEngine, WorkflowStore,
};
use orq_workflows_2::workflows::run_context::WorkflowEngineError;
use rt::Error;
use rt::json::Value;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn notified(status: WorkflowRunStatus) -> Vec<NotifiedRun> {
    vec![NotifiedRun { status, workflow_id: "w1".into() }]
}
fn page(limit: i64) -> ListRunsOptions {
    ListRunsOptions { before: None, limit }
}
fn prompt() -> Value {
    json!({ "prompt": { "kind": "text", "text": "go" } })
}

// engine: the graph walk

/// IF takes one branch; the other is skipped with its edges dead
#[rt::test]
async fn if_takes_one_branch() {
    let code = scripted(Code, []);
    let rules = json!({ "combine": "all", "rules": [{ "left": "{{ trigger.input.go }}", "op": "isTrue" }] });
    let wf = workflow(
        "w1",
        vec![t(), node("If", If, rules), code_node("Yes"), code_node("No"), code_node("After")],
        vec![edge("T", "If"), edge_on("If", "Yes", "true"), edge_on("If", "No", "false"), edge("No", "After")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let run = h.run_to_end("w1", json!({ "input": { "go": true } })).await.run;
    let blocks = &run["blocks"];
    assert_eq!(run["status"], "succeeded");
    assert_eq!(blocks["If"]["handle"], "true");
    assert_eq!(blocks["Yes"]["status"], "succeeded");
    assert_eq!(blocks["No"]["status"], "skipped");
    assert_eq!(blocks["After"]["status"], "skipped", "dead paths propagate");
    assert_eq!(code.seen(), ["Yes"]);
    assert!(has(&run["deadEdges"], "If-false-No") && has(&run["deadEdges"], "No-success-After"));
    assert!(has(&run["takenEdges"], "If-true-Yes"));
    // The IF passes its input through.
    assert_eq!(blocks["If"]["output"], json!({ "kind": "manual", "input": { "go": true } }));
    let other = h.run_to_end("w1", json!({ "input": { "go": false } })).await.run;
    let blocks = &other["blocks"];
    assert_eq!(blocks["If"]["handle"], "false");
    assert_eq!(blocks["Yes"]["status"], "skipped");
    assert_eq!(blocks["No"]["status"], "succeeded");
    assert_eq!(blocks["After"]["status"], "succeeded");
}

/// Switch: the first matching case wins, the fallback takes the rest, no fallback kills every edge
#[rt::test]
async fn switch_cases_and_fallback() {
    let code = scripted(Code, []);
    let build = |fallback: bool| {
        let cases = json!([
            { "label": "a", "combine": "all", "rules": [{ "left": "{{ trigger.input.k }}", "op": "equals", "right": "a" }] },
            { "label": "b", "combine": "all", "rules": [{ "left": "{{ trigger.input.k }}", "op": "equals", "right": "b" }] },
        ]);
        let mut edges = vec![edge("T", "Sw"), edge_on("Sw", "A", "case:0"), edge_on("Sw", "B", "case:1")];
        if fallback {
            edges.push(edge_on("Sw", "D", "default"));
        }
        let switch = node("Sw", Switch, json!({ "cases": cases, "fallback": fallback }));
        workflow("w1", vec![t(), switch, code_node("A"), code_node("B"), code_node("D")], edges, None)
    };
    let h = harness(vec![build(true)], execs![code]);
    let run = h.run_to_end("w1", json!({ "input": { "k": "b" } })).await.run;
    assert_eq!(run["blocks"]["Sw"]["handle"], "case:1");
    assert_eq!(run["blocks"]["B"]["status"], "succeeded");
    assert_eq!(run["blocks"]["A"]["status"], "skipped");
    let run = h.run_to_end("w1", json!({ "input": { "k": "zzz" } })).await.run;
    assert_eq!(run["blocks"]["Sw"]["handle"], "default");
    assert_eq!(run["blocks"]["D"]["status"], "succeeded");
    h.store.put(build(false));
    let run = h.run_to_end("w1", json!({ "input": { "k": "zzz" } })).await.run;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["blocks"]["A"]["status"], "skipped");
    assert_eq!(run["blocks"]["B"]["status"], "skipped");
    assert_eq!(run["blocks"]["D"]["status"], "skipped", "D has no edge in: never runs");
}

/// independent branches run concurrently; Merge (all) waits for every live input
#[rt::test]
async fn merge_all_waits_for_every_live_input() {
    let code = controlled_executor(Code);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), node("M", Merge, json!({ "mode": "all" })), node("After", Stop, json!({ "value": "{{ input }}" }))],
        vec![edge("T", "A"), edge("T", "B"), edge("A", "M"), edge("B", "M"), edge("M", "After")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(code.count(), 2, "both branches started");
    code.call_of("A").resolve(ok("a"));
    flush().await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["M"]["status"], "pending", "Merge waits for B");
    code.call_of("B").resolve(ok("b"));
    let result = h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["M"]["output"], json!({ "A": "a", "B": "b" }));
    assert_eq!(result["status"], "stopped", "a Stop ends the run as stopped");
    assert_eq!(result["finalOutput"], json!({ "A": "a", "B": "b" }));
}

/// Merge (first) runs on the first arrival and ignores the later one
#[rt::test]
async fn merge_first_runs_on_the_first_arrival() {
    let code = controlled_executor(Code);
    let merged = scripted(Http, []);
    let wf = workflow(
        "w1",
        vec![
            t(),
            code_node("A"),
            code_node("B"),
            node("M", Merge, json!({ "mode": "first" })),
            node("After", Http, json!({ "url": "https://example.test" })),
        ],
        vec![edge("T", "A"), edge("T", "B"), edge("A", "M"), edge("B", "M"), edge("M", "After")],
        None,
    );
    let h = harness(vec![wf], execs![code, merged]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    code.call_of("B").resolve(ok("b"));
    flush().await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["M"]["status"], "succeeded");
    assert_eq!(run["blocks"]["M"]["output"], json!({ "B": "b" }));
    assert_eq!(merged.seen(), ["After"]);
    code.call_of("A").resolve(ok("a"));
    h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["M"]["output"], json!({ "B": "b" }), "not re-run");
    assert_eq!(merged.seen(), ["After"]);
    assert_eq!(run["status"], "succeeded");
}

/// a block with several live inputs and no Merge reads the merge object
#[rt::test]
async fn several_live_inputs_read_as_the_merge_object() {
    let seen: Rc<RefCell<Value>> = Rc::default();
    let sees = seen.clone();
    let code = scripted(
        Code,
        [(
            "C",
            answers(move |ctx| {
                *sees.borrow_mut() = js(&ctx.expression_context().input);
                ok(1)
            }),
        )],
    );
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), code_node("C")],
        vec![edge("T", "A"), edge("T", "B"), edge("A", "C"), edge("B", "C")],
        None,
    );
    harness(vec![wf], execs![code]).run_to_end("w1", json!({})).await;
    assert_eq!(sorted_keys(&seen.borrow()), ["A", "B"]);
}

/// a failure with an error edge routes down it and the run succeeds
#[rt::test]
async fn a_failure_with_an_error_edge_routes_down_it() {
    let failed = NodeResult::Failed {
        error: WorkflowBlockError::new(Kind::Exception, "boom"),
        output: Some(json!({ "partial": true })),
    };
    let code = scripted(Code, [("A", answers(move |_| failed.clone()))]);
    let handler_input = Rc::new(RefCell::new(None));
    let sees = handler_input.clone();
    let handler = scripted(
        Http,
        [(
            "Handler",
            answers(move |ctx| {
                *sees.borrow_mut() = Some(ctx.expression_context());
                ok("handled")
            }),
        )],
    );
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("Ok"), node("Handler", Http, json!({ "url": "https://x.test" }))],
        vec![edge("T", "A"), edge("A", "Ok"), edge_on("A", "Handler", "error")],
        None,
    );
    let h = harness(vec![wf], execs![code, handler]);
    let run = h.run_to_end("w1", json!({})).await.run;
    let blocks = &run["blocks"];
    assert_eq!(run["status"], "succeeded");
    assert_eq!(blocks["A"]["status"], "failed");
    assert_eq!(blocks["A"]["handle"], "error");
    assert_eq!(blocks["A"]["output"], json!({ "partial": true }), "the failed block's output is kept");
    assert_eq!(blocks["Ok"]["status"], "skipped");
    assert_eq!(blocks["Handler"]["status"], "succeeded");
    let ctx = handler_input.take().expect("the handler ran");
    assert_eq!(ctx.input, Some(json!({ "partial": true })));
    assert_eq!(ctx.nodes["A"].status, "failed");
    assert_eq!(js(&ctx.nodes["A"].error)["message"], "boom");
}

/// a failure without an error edge fails the run and cancels the running siblings
#[rt::test]
async fn a_failure_without_an_error_edge_fails_the_run() {
    let slow = controlled_executor(Http);
    let code = scripted(Code, [("A", answers(|_| fail(Kind::ExitCode, "exit 2")))]);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), node("Slow", Http, json!({ "url": "https://x.test" })), code_node("Later")],
        vec![edge("T", "A"), edge("T", "Slow"), edge("Slow", "Later")],
        None,
    );
    let h = harness(vec![wf], execs![code, slow]);
    let Ended { run, result, .. } = h.run_to_end("w1", json!({})).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["error"], "A: exit 2");
    assert_eq!(run["blocks"]["Slow"]["status"], "cancelled");
    assert!(slow.call(0).ctx.signal.aborted(), "its signal was aborted");
    assert_eq!(run["blocks"]["Later"]["status"], "cancelled", "never started");
    assert_eq!(*h.notified.borrow(), notified(WorkflowRunStatus::Failed));
}

/// retries wait their delay on a persisted timer, then succeed
#[rt::test]
async fn retries_wait_their_delay_on_a_persisted_timer() {
    let calls = Rc::new(Cell::new(0));
    let counts = calls.clone();
    let code = scripted(
        Code,
        [(
            "A",
            answers(move |_| {
                counts.set(counts.get() + 1);
                if counts.get() < 3 { boom(&format!("try {}", counts.get())) } else { ok("third") }
            }),
        )],
    );
    let retried = node_with("A", Code, json!({}), json!({ "retry": { "maxTries": 3, "delaySeconds": 30 } }));
    let h = harness(vec![workflow("w1", vec![t(), retried], vec![edge("T", "A")], None)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let block = h.stored(&run_id).await["blocks"]["A"].take();
    assert_eq!(block["status"], "waiting");
    assert_eq!(block["attempt"], 1);
    assert_eq!(block["error"]["message"], "try 1");
    assert_eq!(block["waitingOn"], json!({ "kind": "timer", "until": "2026-09-28T10:00:30.000Z", "purpose": "retry-delay" }));
    h.clock.advance(29_000).await;
    assert_eq!(calls.get(), 1, "not before the delay");
    h.clock.advance(1_000).await;
    assert_eq!(calls.get(), 2);
    h.clock.advance(30_000).await;
    let result = h.ended(&run_id).await;
    let block = h.stored(&run_id).await["blocks"]["A"].take();
    assert_eq!(result["status"], "succeeded");
    assert_eq!(block["attempt"], 3);
    assert_eq!(block.get("error"), None, "a later success clears the error");
    assert_eq!(block["output"], "third");
}

/// all_burnt and limit_exceeded failures are never retried
#[rt::test]
async fn all_burnt_and_limit_exceeded_are_never_retried() {
    for kind in [Kind::AllBurnt, Kind::LimitExceeded] {
        let name = kind.as_str().to_owned();
        let failed = fail(kind, &name);
        let agent = scripted(Agent, [("A", answers(move |_| failed.clone()))]);
        let retried = node_with("A", Agent, prompt(), json!({ "retry": { "maxTries": 3, "delaySeconds": 0 } }));
        let h = harness(vec![workflow("w1", vec![t(), retried], vec![edge("T", "A")], None)], execs![agent]);
        let run = h.run_to_end("w1", json!({})).await.run;
        assert_eq!(agent.seen(), ["A"], "{name}: one attempt");
        assert_eq!(run["blocks"]["A"]["attempt"], 1);
        assert_eq!(run["blocks"]["A"]["error"]["kind"], name);
    }
}

/// an agent waiting for a usage reset (kind agent, phase waiting-reset) reads waiting and resumes as such
#[rt::test]
async fn an_agent_waiting_for_a_usage_reset_reads_waiting() {
    let agent = controlled_executor(Agent);
    let h = harness(vec![workflow("w1", vec![t(), node("A", Agent, prompt())], vec![edge("T", "A")], None)], execs![agent]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let waiting_on = |phase: &str| {
        wait_on(json!({
            "kind": "agent",
            "sessionId": "s1",
            "commandId": "c1",
            "command": "turn",
            "baseline": null,
            "deadlineAt": "2026-09-28T20:00:00.000Z",
            "phase": phase,
            "state": {},
        }))
    };
    let ctx = agent.call(0).ctx.clone();
    ctx.set_waiting_on(waiting_on("waiting-reset")).await.unwrap();
    ctx.update(of(json!({ "waitingUntil": "2026-09-28T12:00:00.000Z" })));
    flush().await;
    let block = h.stored(&run_id).await["blocks"]["A"].take();
    assert_eq!(block["status"], "waiting");
    assert_eq!(block["waitingUntil"], "2026-09-28T12:00:00.000Z");
    ctx.set_waiting_on(waiting_on("watch")).await.unwrap();
    let block = h.stored(&run_id).await["blocks"]["A"].take();
    assert_eq!(block["status"], "running");
    assert_eq!(block.get("waitingUntil"), None);
    agent.call(0).resolve(ok(1));
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

/// retries exhausted: the last failure stands
#[rt::test]
async fn retries_exhausted_the_last_failure_stands() {
    let code = scripted(Code, [("A", answers(|_| boom("nope")))]);
    let retried = node_with("A", Code, json!({}), json!({ "retry": { "maxTries": 2, "delaySeconds": 0 } }));
    let h = harness(vec![workflow("w1", vec![t(), retried], vec![edge("T", "A")], None)], execs![code]);
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["status"], "failed");
    assert_eq!(run["blocks"]["A"]["attempt"], 2);
    assert_eq!(code.seen(), ["A", "A"]);
}

/// a disabled block passes its input through as success without running
#[rt::test]
async fn a_disabled_block_passes_its_input_through() {
    let code = scripted(Code, []);
    let nodes = vec![t(), node_with("A", Code, json!({}), json!({ "disabled": true })), code_node("B")];
    let h = harness(vec![workflow("w1", nodes, vec![edge("T", "A"), edge("A", "B")], None)], execs![code]);
    let run = h.run_to_end("w1", json!({ "input": 5 })).await.run;
    assert_eq!(code.seen(), ["B"]);
    assert_eq!(run["blocks"]["A"]["status"], "succeeded");
    assert_eq!(run["blocks"]["A"]["output"], json!({ "kind": "manual", "input": 5 }));
}

/// Stop as failure fails the run with its message and value
#[rt::test]
async fn stop_as_failure_fails_the_run() {
    let slow = controlled_executor(Code);
    let stop = json!({ "as": "failure", "message": "No tickets for {{ trigger.input.who }}", "value": "{{ trigger.input }}" });
    let wf = workflow("w1", vec![t(), node("S", Stop, stop), code_node("Slow")], vec![edge("T", "S"), edge("T", "Slow")], None);
    let h = harness(vec![wf], execs![slow]);
    let Ended { run, result, .. } = h.run_to_end("w1", json!({ "input": { "who": "Ada" } })).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["error"], "No tickets for Ada");
    assert_eq!(result["finalOutput"], json!({ "who": "Ada" }));
    assert_eq!(run["blocks"]["S"]["status"], "failed");
    assert_eq!(run["blocks"]["S"]["error"]["kind"], "stopped");
    assert_eq!(run["blocks"]["Slow"]["status"], "cancelled");
}

/// code's stop() ends the run as stopped
#[rt::test]
async fn codes_stop_ends_the_run_as_stopped() {
    let code = scripted(Code, [("A", answers(|_| stopped("nothing to do")))]);
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let h = harness(vec![wf], execs![code]);
    let Ended { run, result, .. } = h.run_to_end("w1", json!({})).await;
    assert_eq!(result["status"], "stopped");
    assert_eq!(result["error"], "nothing to do");
    assert_eq!(run["blocks"]["B"]["status"], "cancelled");
    assert_eq!(*h.notified.borrow(), notified(WorkflowRunStatus::Stopped));
}

/// a trigger-less workflow starts at its roots with the manual input
#[rt::test]
async fn a_trigger_less_workflow_starts_at_its_roots() {
    let code = scripted(Code, []);
    let h = harness(vec![workflow("w1", vec![code_node("A"), code_node("B")], vec![edge("A", "B")], None)], execs![code]);
    let run = h.run_to_end("w1", json!({ "input": { "hello": 1 } })).await.run;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["blocks"]["A"]["output"], json!({ "node": "A", "input": { "hello": 1 } }));
    assert_eq!(code.seen(), ["A", "B"]);
}

fn every_5() -> Value {
    json!({ "preset": { "kind": "minutes", "every": 5 }, "cron": "*/5 * * * *" })
}

/// a fired trigger runs; the others are skipped
#[rt::test]
async fn a_fired_trigger_runs_the_others_are_skipped() {
    let code = scripted(Code, []);
    let wf = workflow(
        "w1",
        vec![node("Sched", TriggerSchedule, every_5()), t_named("Manual"), code_node("A"), code_node("B")],
        vec![edge("Sched", "A"), edge("Manual", "B")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let payload = json!({ "kind": "schedule", "firedAt": "2026-09-28T10:00:00.000Z", "scheduledFor": "2026-09-28T10:00:00.000Z" });
    let fired = h.fire("w1", Some("Sched"), WorkflowTriggerKind::Schedule, payload, Some("Every 5 min")).await;
    let result = h.ended(&fired).await;
    let run = h.seen(&fired).await;
    assert_eq!(result["status"], "succeeded");
    assert_eq!(run["trigger"]["kind"], "schedule");
    assert_eq!(run["trigger"]["text"], "Every 5 min");
    assert_eq!(run["blocks"]["Manual"]["status"], "skipped");
    assert_eq!(run["blocks"]["B"]["status"], "skipped");
    assert_eq!(code.seen(), ["A"]);
    assert_eq!(run["blocks"]["Sched"]["output"]["kind"], "schedule");
}

/// a run with validation errors is refused (manual) or recorded as failed (trigger)
#[rt::test]
async fn a_run_with_validation_errors_is_refused_or_recorded() {
    let h = harness(vec![workflow("w1", vec![t(), node("H", Http, json!({ "url": "" }))], vec![edge("T", "H")], None)], execs![]);
    let error = h.run("w1", json!({})).await.unwrap_err();
    let error = error.downcast_ref::<WorkflowEngineError>().expect("a WorkflowEngineError");
    assert_eq!(error.code.as_str(), "INVALID_WORKFLOW");
    assert!(error.problems.as_ref().is_some_and(|problems| !problems.is_empty()));
    let payload = json!({ "kind": "schedule", "firedAt": "x", "scheduledFor": "x" });
    let fired = h.fire("w1", None, WorkflowTriggerKind::Schedule, payload, None).await;
    let stub = h.stored(&fired).await;
    assert_eq!(stub["status"], "failed");
    assert_ne!(text(&stub["error"]), "");
    assert_eq!(h.refused("nope", json!({})).await.1, "WORKFLOW_NOT_FOUND");
}

/// expectedRevision: a manual run starts only on that revision, refused before any block otherwise
#[rt::test]
async fn expected_revision() {
    let code = scripted(Code, []);
    let wf = workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None);
    let revision = wf.revision;
    let h = harness(vec![wf], execs![code]);
    assert_eq!(h.refused("w1", json!({ "expectedRevision": revision + 1 })).await, (409, "REVISION_CONFLICT".into()));
    assert_eq!(h.refused("w1", json!({ "expectedRevision": -1 })).await.1, "INVALID_REQUEST");
    assert!(code.seen().is_empty(), "no block started");
    let run = h.run_to_end("w1", json!({ "expectedRevision": revision })).await.run;
    assert_eq!(run["definition"]["revision"], revision);
    assert_eq!(code.seen(), ["A"]);
}

/// a projectOverride block runs in that project; a missing one fails the block
#[rt::test]
async fn a_project_override_block_runs_in_that_project() {
    let seen_path: Rc<RefCell<String>> = Rc::default();
    let sees = seen_path.clone();
    let code = scripted(
        Code,
        [(
            "A",
            answers(move |ctx| {
                *sees.borrow_mut() = ctx.project.path.clone();
                ok(1)
            }),
        )],
    );
    let elsewhere = node_with("A", Code, json!({}), json!({ "projectOverride": "/w/ws/other" }));
    let h = harness(vec![workflow("w1", vec![t(), elsewhere], vec![edge("T", "A")], None)], execs![code]);
    h.projects.existing.borrow_mut().insert("/w/ws/other".into());
    h.run_to_end("w1", json!({})).await;
    assert_eq!(*seen_path.borrow(), "/w/ws/other");
    h.projects.existing.borrow_mut().shift_remove("/w/ws/other");
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["blocks"]["A"]["error"]["kind"], "project_missing");
}

/// an executor that throws or answers nonsense fails its block as internal (nonsense: NOT_PORTED.md)
#[rt::test]
async fn an_executor_that_throws_fails_its_block_as_internal() {
    let code = scripted(Code, [("A", answers_async(|_| async { Err(Error::new("kaput")) }))]);
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge_on("A", "B", "error")], None);
    let h = harness(vec![wf], execs![code]);
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["blocks"]["A"]["error"], json!({ "kind": "internal", "message": "kaput" }));
}

// engine: limits, outputs and redaction

/// a big output goes to a file with an inline preview; downstream and nodeOutput read it whole
#[rt::test]
async fn a_big_output_goes_to_a_file() {
    let big = json!({ "big": "x".repeat(100_000) });
    let downstream: Rc<RefCell<Option<Value>>> = Rc::default();
    let (output, sees) = (big.clone(), downstream.clone());
    let code = scripted(
        Code,
        [
            ("A", answers(move |_| ok(output.clone()))),
            (
                "B",
                answers(move |ctx| {
                    *sees.borrow_mut() = ctx.expression_context().input;
                    ok(1)
                }),
            ),
        ],
    );
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let h = harness(vec![wf], execs![code]);
    let Ended { run, run_id, .. } = h.run_to_end("w1", json!({})).await;
    let block = &run["blocks"]["A"];
    assert_eq!(block["outputTruncated"], true);
    assert!(block["output"].as_str().expect("a string").len() <= 64 * 1024);
    assert_eq!(block.get("outputFile"), None, "the file path never crosses the wire");
    assert_eq!(*downstream.borrow(), Some(big.clone()));
    assert_eq!(h.engine.node_output(&run_id, "A").await.unwrap(), NodeOutput { found: true, output: Some(big) });
    assert_eq!(h.engine.node_output(&run_id, "nope").await.unwrap(), NodeOutput { found: false, output: None });
    assert_ne!(text(&h.stored(&run_id).await["blocks"]["A"]["outputFile"]), "");
}

/// an output over the hard cap fails the block with limit_exceeded
#[rt::test]
async fn an_output_over_the_hard_cap_fails_the_block() {
    let code = scripted(Code, [("A", answers(|_| ok("y".repeat(16 * 1024 * 1024))))]);
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![code]);
    let Ended { run, result, .. } = h.run_to_end("w1", json!({})).await;
    assert_eq!(run["blocks"]["A"]["error"]["kind"], "limit_exceeded");
    assert_eq!(result["status"], "failed");
}

/// a secret appearing in an output, an error or a warning is redacted everywhere
#[rt::test]
async fn a_secret_is_redacted_everywhere() {
    let code = scripted(
        Code,
        [
            (
                "A",
                answers(|ctx| {
                    let token = &ctx.secrets["API_TOKEN"];
                    NodeResult::Succeeded {
                        output: Some(json!({ "token": token, "text": format!("Bearer {token}") })),
                        handle: None,
                        warnings: Some(vec![format!("saw {token}")]),
                    }
                }),
            ),
            ("B", answers(|ctx| boom(&format!("bad {}", ctx.render("{{ secrets.API_TOKEN }}").text)))),
        ],
    );
    let downstream: Rc<RefCell<Option<Value>>> = Rc::default();
    let sees = downstream.clone();
    let code2 = scripted(
        Http,
        [(
            "C",
            answers(move |ctx| {
                *sees.borrow_mut() = ctx.expression_context().nodes["A"].output.clone();
                ok(1)
            }),
        )],
    );
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), node("C", Http, json!({ "url": "https://x.test" }))],
        vec![edge("T", "A"), edge("A", "B"), edge_on("B", "C", "error")],
        None,
    );
    let h = harness(vec![wf], execs![code, code2]);
    h.secrets.set("API_TOKEN", "s3cr3t-value", None).await.unwrap();
    let Ended { run, run_id, .. } = h.run_to_end("w1", json!({})).await;
    let redacted = json!({ "token": "«secret:API_TOKEN»", "text": "Bearer «secret:API_TOKEN»" });
    assert_eq!(run["blocks"]["A"]["output"], redacted);
    assert_eq!(run["blocks"]["A"]["warnings"], json!(["saw «secret:API_TOKEN»"]));
    assert_eq!(run["blocks"]["B"]["error"]["message"], "bad «secret:API_TOKEN»");
    assert_eq!(*downstream.borrow(), Some(redacted));
    let published: Vec<_> = h.events.borrow().iter().map(|event| event.payload.clone()).collect();
    let everything = json!([published, js(&*h.run_store.runs.borrow()), js(&*h.run_store.events.borrow())]).to_string();
    assert!(everything.contains("API_TOKEN"));
    assert!(!everything.contains("s3cr3t-value"), "nothing persisted or published holds the value");
    assert!(has(&h.stored(&run_id).await["blocks"]["B"]["error"]["message"], "«secret:API_TOKEN»"));
}

/// the per-run update events are throttled; the final state is always published
#[rt::test]
async fn the_update_events_are_throttled() {
    let code = controlled_executor(Code);
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let updates = || h.published("workflowRun.updated");
    let block_a = |update: &Value| {
        let blocks = update["blocks"].as_array().expect("blocks");
        blocks.iter().find(|block| block["nodeId"] == "A").cloned().unwrap_or_default()
    };
    let before = updates().len();
    for i in 0..50 {
        code.call(0).ctx.update(of(json!({ "activity": format!("step {i}") })));
        flush_rounds(2).await;
    }
    let burst = updates().len() - before;
    assert!(burst <= 1, "at most one update in the same instant (got {burst})");
    h.clock.advance(250).await;
    let last = updates().pop().expect("an update");
    assert_eq!(block_a(&last)["activity"], "step 49", "the latest state is what goes out");
    code.call(0).ctx.update(of(json!({ "activity": "final words" })));
    code.call(0).resolve(ok(1));
    h.ended(&run_id).await;
    let last = updates().pop().expect("an update");
    assert_eq!(last["run"]["status"], "succeeded");
    assert_eq!(block_a(&last)["status"], "succeeded");
    assert_eq!(block_a(&last)["activity"], "final words");
    let events = h.events.borrow();
    let finished = events.iter().position(|event| event.r#type.as_str() == "workflowRun.finished").expect("it finished");
    assert!(finished > events.iter().rposition(|event| event.r#type.as_str() == "workflowRun.updated").expect("an update"));
}

// engine: cancel and run timeout

/// cancel mid-block aborts it and ends the run cancelled
#[rt::test]
async fn cancel_mid_block() {
    let code = controlled_executor(Code);
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let h = harness(vec![wf], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert!(h.cancel(&run_id).await);
    let result = h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(result["status"], "cancelled");
    assert_eq!(run["blocks"]["A"]["status"], "cancelled");
    assert_eq!(run["blocks"]["B"]["status"], "cancelled");
    assert!(!h.cancel(&run_id).await, "not twice");
    assert_eq!(*h.notified.borrow(), notified(WorkflowRunStatus::Cancelled));
}

/// a block that ignores its abort cannot hold a cancelled run forever
#[rt::test]
async fn a_block_that_ignores_its_abort_cannot_hold_a_cancelled_run() {
    let stubborn = executor(Code, |_| std::future::pending());
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![stubborn]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    h.cancel(&run_id).await;
    h.clock.advance(30_000).await;
    assert_eq!(h.ended(&run_id).await["status"], "cancelled");
    assert_eq!(h.seen(&run_id).await["blocks"]["A"]["status"], "cancelled");
}

/// the run timeout fails the run and cancels what runs
#[rt::test]
async fn the_run_timeout_fails_the_run() {
    let code = controlled_executor(Code);
    let settings = json!({ "settings": { "runTimeoutMinutes": 2 } });
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], settings)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    h.clock.advance(119_000).await;
    assert_eq!(h.seen(&run_id).await["status"], "running");
    h.clock.advance(1_000).await;
    let result = h.ended(&run_id).await;
    assert_eq!(result["status"], "failed");
    assert_ne!(text(&result["error"]), "");
    assert_eq!(h.seen(&run_id).await["blocks"]["A"]["status"], "cancelled");
}

// engine: overlap and global caps

fn slow_workflow(id: &str, overlap: &str) -> Rc<Workflow> {
    let settings = json!({ "settings": { "overlap": overlap, "maxConcurrent": 2 } });
    workflow(id, vec![t(), code_node("A")], vec![edge("T", "A")], settings)
}

/// skip: a second fire records a skipped stub; force runs anyway
#[rt::test]
async fn overlap_skip() {
    let code = controlled_executor(Code);
    let h = harness(vec![slow_workflow("w1", "skip")], execs![code]);
    let first = h.begin("w1", json!({})).await;
    let second = h.run("w1", json!({})).await.unwrap();
    assert_eq!(js(&second), json!({ "runId": null, "skipped": "overlap" }));
    let runs = js(&h.engine.list_runs("w1", page(10)).await.unwrap().runs);
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 2);
    let stub = runs.iter().find(|run| run["id"] != first.as_str()).unwrap();
    assert_eq!(stub["status"], "skipped");
    assert_eq!(stub["skipReason"], "overlap");
    h.begin("w1", json!({ "force": true })).await;
    flush().await;
    assert_eq!(code.count(), 2);
}

/// queue: one pending fire waits for the active run; a further fire is skipped
#[rt::test]
async fn overlap_queue() {
    let code = controlled_executor(Code);
    let h = harness(vec![slow_workflow("w1", "queue")], execs![code]);
    let first = h.begin("w1", json!({})).await;
    let second = h.begin("w1", json!({})).await;
    let third = h.run("w1", json!({})).await.unwrap();
    assert_eq!(js(&third), json!({ "runId": null, "skipped": "overlap" }));
    flush().await;
    let queued = h.stored(&second).await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["queuedFor"], "overlap");
    assert_eq!(code.count(), 1);
    code.call(0).resolve(ok(1));
    h.ended(&first).await;
    flush().await;
    let queued = h.stored(&second).await;
    assert_eq!(queued["status"], "running");
    assert_eq!(queued.get("queuedFor"), None);
    assert_eq!(code.count(), 2);
}

/// parallel: up to maxConcurrent, then skipped
#[rt::test]
async fn overlap_parallel() {
    let code = controlled_executor(Code);
    let h = harness(vec![slow_workflow("w1", "parallel")], execs![code]);
    h.begin("w1", json!({})).await;
    h.begin("w1", json!({})).await;
    assert_eq!(h.run("w1", json!({})).await.unwrap().skipped, Some(WorkflowRunSkipReason::Overlap));
    flush().await;
    assert_eq!(code.count(), 2);
}

/// the global run cap queues runs beyond it, FIFO
#[rt::test]
async fn the_global_run_cap_queues_runs_fifo() {
    let code = controlled_executor(Code);
    let ids = ["a", "b", "c", "d", "e", "f"];
    let h = harness(ids.map(|id| slow_workflow(id, "skip")).into(), execs![code]);
    let mut started = Vec::new();
    for id in ids {
        started.push(h.begin(id, json!({})).await);
    }
    flush().await;
    assert_eq!(code.count(), 4);
    for id in &started[4..] {
        let waiting = h.stored(id).await;
        assert_eq!(waiting["status"], "queued");
        assert_eq!(waiting["queuedFor"], "capacity");
    }
    code.call(0).resolve(ok(1));
    h.ended(&started[0]).await;
    flush().await;
    assert_eq!(code.count(), 5);
    assert_eq!(code.call(4).ctx.run_id, started[4]);
    assert_eq!(h.stored(&started[5]).await["status"], "queued");
}

/// a queued run can be cancelled before it starts
#[rt::test]
async fn a_queued_run_can_be_cancelled_before_it_starts() {
    let code = controlled_executor(Code);
    let ids = ["a", "b", "c", "d", "queued"];
    let h = harness(ids.map(|id| slow_workflow(id, "skip")).into(), execs![code]);
    for id in &ids[..4] {
        h.begin(id, json!({})).await;
    }
    let queued = h.begin("queued", json!({})).await;
    assert!(h.cancel(&queued).await);
    let result = h.ended(&queued).await;
    assert_eq!(result["status"], "cancelled");
    assert_eq!(result.get("startedAt"), None);
}

/// agent blocks and sandbox processes wait behind their global caps
#[rt::test]
async fn agent_blocks_and_sandbox_processes_wait_behind_their_caps() {
    let agent = controlled_executor(Agent);
    let code = controlled_executor(Code);
    let mut nodes = vec![t()];
    nodes.extend((0..5).map(|i| node(&format!("A{i}"), Agent, prompt())));
    nodes.extend((0..9).map(|i| code_node(&format!("C{i}"))));
    let edges = nodes[1..].iter().map(|block| edge("T", &block.id)).collect();
    let h = harness(vec![workflow("w1", nodes, edges, None)], execs![agent, code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(agent.count(), 4);
    assert_eq!(code.count(), 8);
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["A4"]["status"], "queued");
    assert_eq!(run["blocks"]["C8"]["status"], "queued");
    agent.call(0).resolve(ok(1));
    code.call(0).resolve(ok(1));
    flush().await;
    assert_eq!(agent.count(), 5);
    assert_eq!(code.count(), 9);
    for call in [agent.calls.borrow().clone(), code.calls.borrow().clone()].concat() {
        call.resolve(ok(1));
    }
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

/// an agent block's timer wait releases its slot; waking takes it back
#[rt::test]
async fn an_agent_blocks_timer_wait_releases_its_slot() {
    let agent = controlled_executor(Agent);
    let mut nodes = vec![t()];
    nodes.extend((0..5).map(|i| node(&format!("A{i}"), Agent, prompt())));
    let edges = nodes[1..].iter().map(|block| edge("T", &block.id)).collect();
    let h = harness(vec![workflow("w1", nodes, edges, None)], execs![agent]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(agent.count(), 4);
    let first = agent.call(0).ctx.clone();
    let timer = json!({ "kind": "timer", "until": "2026-09-28T12:00:00.000Z", "purpose": "wait-for-reset" });
    first.set_waiting_on(wait_on(timer)).await.unwrap();
    flush().await;
    assert_eq!(agent.count(), 5, "the queued agent block got the released slot");
    assert_eq!(h.seen(&run_id).await["blocks"]["A0"]["status"], "waiting");
    let retaking = rt::spawn(async move { first.set_waiting_on(None).await });
    agent.call(4).resolve(ok(1));
    retaking.await.unwrap();
    assert_eq!(h.seen(&run_id).await["blocks"]["A0"]["status"], "running");
    for index in 0..4 {
        agent.call(index).resolve(ok(1));
    }
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
}

// engine: test runs, pins and retries

/// usePinned: a pinned block is not executed and downstream reads its pin
#[rt::test]
async fn use_pinned() {
    let code = scripted(Code, []);
    let pinned = json!({ "pinned": { "A": { "pinned": "yes" } } });
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], pinned);
    let h = harness(vec![wf], execs![code]);
    let run = h.run_to_end("w1", json!({ "test": true, "usePinned": true })).await.run;
    assert_eq!(code.seen(), ["B"]);
    assert_eq!(run["blocks"]["A"]["pinned"], true);
    assert_eq!(run["blocks"]["A"]["output"], json!({ "pinned": "yes" }));
    assert_eq!(run["blocks"]["B"]["output"], json!({ "node": "B", "input": { "pinned": "yes" } }));
    assert_eq!(run["test"], true);
    assert_eq!(run["trigger"]["kind"], "test");
}

/// without usePinned, pins are ignored
#[rt::test]
async fn without_use_pinned_pins_are_ignored() {
    let code = scripted(Code, []);
    let wf = workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], json!({ "pinned": { "A": 1 } }));
    harness(vec![wf], execs![code]).run_to_end("w1", json!({})).await;
    assert_eq!(code.seen(), ["A"]);
}

/// fromNodeId runs that block and its downstream; upstream from pins, else the latest run
#[rt::test]
async fn from_node_id_runs_the_block_and_its_downstream() {
    let code = scripted(
        Code,
        [(
            "B",
            answers(|ctx| {
                let nodes = ctx.expression_context().nodes;
                let output = |name: &str| nodes.get(name).and_then(|node| node.output.clone()).unwrap_or_default();
                ok(json!({ "fromA": output("A"), "x": output("X") }))
            }),
        )],
    );
    let nodes = vec![t(), code_node("A"), code_node("X"), code_node("B"), code_node("C")];
    let edges = vec![edge("T", "A"), edge("A", "X"), edge("X", "B"), edge("B", "C")];
    let h = harness(vec![workflow("w1", nodes.clone(), edges.clone(), None)], execs![code]);
    h.run_to_end("w1", json!({ "input": 1 })).await;
    code.seen.borrow_mut().clear();
    h.store.put(workflow("w1", nodes, edges, json!({ "pinned": { "X": "pinned-x" } })));
    let run = h.run_to_end("w1", json!({ "fromNodeId": "B" })).await.run;
    assert_eq!(code.seen(), ["B", "C"]);
    assert_eq!(run["test"], true);
    let from_a = json!({ "node": "A", "input": { "kind": "manual", "input": 1 } });
    assert_eq!(run["blocks"]["B"]["output"], json!({ "fromA": from_a, "x": "pinned-x" }));
    assert_eq!(run["blocks"]["X"]["pinned"], true);
    assert_eq!(run["blocks"]["A"]["status"], "succeeded", "seeded from the latest run");
    assert_eq!(run["blocks"]["C"]["status"], "succeeded");
    assert_eq!(h.refused("w1", json!({ "fromNodeId": "nope" })).await.1, "NODE_NOT_FOUND");
}

/// testNode executes only that block, even with no upstream data
#[rt::test]
async fn test_node_executes_only_that_block() {
    let code = scripted(Code, []);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), code_node("C")],
        vec![edge("T", "A"), edge("A", "B"), edge("B", "C")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let run_id = h.engine.test_node("w1", "B").await.unwrap().run_id.unwrap();
    let result = h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(code.seen(), ["B"]);
    assert_eq!(result["status"], "succeeded");
    assert_eq!(run["blocks"]["A"]["status"], "skipped");
    assert_eq!(run["blocks"]["C"]["status"], "skipped");
    assert_eq!(result["finalOutput"], json!({ "node": "B", "input": null }));
}

/// testNode seeds only the tested block's upstream: downstream and side branches stay skipped
#[rt::test]
async fn test_node_seeds_only_the_upstream() {
    let code = scripted(Code, []);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), code_node("C"), code_node("S")],
        vec![edge("T", "A"), edge("A", "B"), edge("B", "C"), edge("T", "S")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let first = h.run_to_end("w1", json!({ "input": 1 })).await;
    assert_eq!(first.run["blocks"]["C"]["status"], "succeeded");
    code.seen.borrow_mut().clear();
    let run_id = h.engine.test_node("w1", "B").await.unwrap().run_id.unwrap();
    let result = h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(code.seen(), ["B"]);
    assert_eq!(run["blocks"]["A"]["status"], "succeeded", "the upstream is seeded from the latest run");
    assert_eq!(run["blocks"]["C"]["status"], "skipped", "the downstream is not filled from the earlier run");
    assert_eq!(run["blocks"]["C"].get("output"), None);
    assert_eq!(run["blocks"]["S"]["status"], "skipped", "an unrelated branch is not seeded");
    assert_eq!(result["finalOutput"], json!({ "node": "B", "input": first.run["blocks"]["A"]["output"] }));
    assert!(has(&run["takenEdges"], "A-success-B"));
    assert!(!has(&run["takenEdges"], "B-success-C"), "the tested block's outgoing edge did not run");
    assert!(!has(&run["takenEdges"], "T-success-S"));
}

/// Fails with `message` until `fail` is cleared, then answers `then`.
fn flaky(
    fail: &Rc<Cell<bool>>,
    message: &'static str,
    then: impl Fn(&Rc<NodeExecutionContext>) -> NodeResult + 'static,
) -> ScriptedBehavior {
    let fail = fail.clone();
    answers(move |ctx| if fail.get() { boom(message) } else { then(ctx) })
}

/// retryOf reuses the succeeded blocks and re-runs the failed ones
#[rt::test]
async fn retry_of_reuses_the_succeeded_blocks() {
    let fail = Rc::new(Cell::new(true));
    let code = scripted(Code, [("B", flaky(&fail, "flaky", |ctx| ok(json!({ "b": ctx.expression_context().input }))))]);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), code_node("C")],
        vec![edge("T", "A"), edge("A", "B"), edge("B", "C")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let first = h.run_to_end("w1", json!({ "input": "payload" })).await;
    assert_eq!(first.result["status"], "failed");
    fail.set(false);
    code.seen.borrow_mut().clear();
    let retry = h.run_to_end("w1", json!({ "retryOf": first.run_id })).await;
    assert_eq!(retry.result["status"], "succeeded");
    assert_eq!(code.seen(), ["B", "C"], "A was not re-run");
    assert_eq!(retry.run["retryOf"], first.run_id.as_str());
    assert_eq!(retry.run["trigger"]["kind"], "retry");
    assert_eq!(retry.run["blocks"]["A"]["output"], first.run["blocks"]["A"]["output"]);
    assert_eq!(retry.run["triggerPayload"], json!({ "kind": "manual", "input": "payload" }));
    assert_eq!(h.refused("w1", json!({ "retryOf": "missing" })).await.1, "RUN_NOT_FOUND");
}

/// retryOf + fromNodeId on the fired trigger re-runs everything with the same event
#[rt::test]
async fn retry_of_from_the_fired_trigger_re_runs_everything() {
    let fail = Rc::new(Cell::new(true));
    let sha = |ctx: &Rc<NodeExecutionContext>| {
        ok(json!({ "sha": js(&ctx.expression_context().trigger)["sha"] }))
    };
    let code = scripted(Code, [("B", flaky(&fail, "flaky", sha))]);
    let git = node("G", TriggerGit, json!({ "repo": { "kind": "url", "url": "https://git.test/r.git" }, "event": { "kind": "tag" } }));
    let wf = workflow(
        "w1",
        vec![git, t_named("Manual"), code_node("A"), code_node("B"), code_node("M")],
        vec![edge("G", "A"), edge("A", "B"), edge("Manual", "M")],
        None,
    );
    let h = harness(vec![wf], execs![code]);
    let payload = json!({
        "kind": "git",
        "event": "tag",
        "repo": { "url": "https://git.test/r.git", "name": "r" },
        "ref": "refs/tags/v1",
        "sha": "abc",
        "tag": "v1",
    });
    let fired = h.fire("w1", Some("G"), WorkflowTriggerKind::Git, payload.clone(), None).await;
    assert_eq!(h.ended(&fired).await["status"], "failed");
    fail.set(false);
    code.seen.borrow_mut().clear();
    let retry = h.run_to_end("w1", json!({ "retryOf": fired, "fromNodeId": "G" })).await;
    assert_eq!(retry.result["status"], "succeeded");
    assert_eq!(code.seen(), ["A", "B"], "A ran again: nothing reused");
    assert_eq!(retry.run["triggerPayload"], payload);
    assert_eq!(retry.run["trigger"]["kind"], "retry");
    assert_eq!(retry.run["trigger"]["nodeId"], "G");
    assert_eq!(retry.run["retryOf"], fired.as_str());
    assert_eq!(retry.run["test"], false);
    assert_eq!(h.stored(&retry.run_id).await.get("fromNodeId"), None);
    assert_eq!(retry.run["blocks"]["Manual"]["status"], "skipped", "only the retried trigger fires");
    assert_eq!(retry.run["blocks"]["M"]["status"], "skipped");
    assert_eq!(retry.run["blocks"]["B"]["output"], json!({ "sha": "abc" }));
}

/// retryOf + a non-trigger fromNodeId runs from there on that run's upstream outputs
#[rt::test]
async fn retry_of_from_a_block_uses_that_runs_outputs() {
    let calls = Cell::new(0);
    let counted = move |_: &_| {
        calls.set(calls.get() + 1);
        ok(format!("a{}", calls.get()))
    };
    let code = scripted(Code, [("A", answers(counted))]);
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let h = harness(vec![wf], execs![code]);
    let source = h.run_to_end("w1", json!({})).await;
    h.run_to_end("w1", json!({})).await; // a later run with another A output
    code.seen.borrow_mut().clear();
    let retry = h.run_to_end("w1", json!({ "retryOf": source.run_id, "fromNodeId": "B" })).await;
    assert_eq!(code.seen(), ["B"]);
    assert_eq!(retry.run["blocks"]["B"]["output"], json!({ "node": "B", "input": "a1" }), "the retried run's A, not the latest");
    assert_eq!(retry.run["trigger"]["kind"], "retry");
}

/// retryOf does not reuse a success that sits below a block being re-run
#[rt::test]
async fn retry_of_does_not_reuse_a_success_below_a_re_run_block() {
    let fail_a = Rc::new(Cell::new(true));
    let code = scripted(Code, [("A", flaky(&fail_a, "x", |_| ok("a2")))]);
    let handler = scripted(Http, []);
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), node("E", Http, json!({ "url": "https://x.test" })), code_node("B")],
        vec![edge("T", "A"), edge_on("A", "E", "error"), edge("A", "B")],
        None,
    );
    let h = harness(vec![wf], execs![code, handler]);
    let first = h.run_to_end("w1", json!({})).await;
    assert_eq!(first.run["blocks"]["E"]["status"], "succeeded");
    fail_a.set(false);
    let retry = h.run_to_end("w1", json!({ "retryOf": first.run_id })).await;
    assert_eq!(retry.run["blocks"]["A"]["status"], "succeeded");
    assert_eq!(retry.run["blocks"]["E"]["status"], "skipped", "the error branch is not carried over");
    assert_eq!(retry.run["blocks"]["B"]["status"], "succeeded");
}

// engine: temporary projects

fn temp_workflow(source: Value, nodes: Vec<WorkflowNode>, edges: Vec<WorkflowEdge>) -> Rc<Workflow> {
    let project = json!({ "name": "Nightly Fix!", "project": { "kind": "temp", "workspace": "ws", "source": source } });
    workflow("w1", nodes, edges, project)
}

fn clone_of(r#ref: &str) -> TempProjectSource {
    TempProjectSource::Clone { url: "https://git.test/r.git".into(), r#ref: Some(r#ref.into()) }
}

/// created per run, deleted when the run succeeds
#[rt::test]
async fn a_temporary_project_is_created_per_run() {
    let code = scripted(Code, []);
    let source = json!({ "kind": "clone", "url": "https://git.test/r.git", "ref": "main" });
    let h = harness(vec![temp_workflow(source, vec![t(), code_node("A")], vec![edge("T", "A")])], execs![code]);
    let Ended { run, run_id, .. } = h.run_to_end("w1", json!({})).await;
    let created: Vec<_> = h.projects.created.borrow().iter().map(|request| (request.workspace.clone(), request.source.clone())).collect();
    assert_eq!(created, [("ws".to_owned(), clone_of("main"))]);
    let path = text(&run["projectPath"]);
    assert!(path.starts_with("/w/ws/"));
    assert_eq!(*h.projects.deleted.borrow(), [path.as_str()]);
    assert_eq!(run["tempProject"], json!({ "path": path, "deleted": true }));
    assert!(!h.engine.delete_temp_project(&run_id).await.unwrap(), "already gone");
}

/// kept keepFailedTempDays when the run fails; Delete now removes it
#[rt::test]
async fn a_temporary_project_is_kept_when_the_run_fails() {
    let code = scripted(Code, [("A", answers(|_| boom("x")))]);
    let h = harness(vec![temp_workflow(json!({ "kind": "empty" }), vec![t(), code_node("A")], vec![edge("T", "A")])], execs![code]);
    let Ended { run, run_id, .. } = h.run_to_end("w1", json!({})).await;
    assert!(h.projects.deleted.borrow().is_empty());
    assert_eq!(run["tempProject"]["deleted"], false);
    assert_eq!(run["tempProject"]["deleteAfter"], "2026-10-01T10:00:00.000Z");
    assert!(h.engine.delete_temp_project(&run_id).await.unwrap());
    assert_eq!(*h.projects.deleted.borrow(), [text(&run["projectPath"])]);
    assert_eq!(h.stored(&run_id).await["tempProject"]["deleted"], true);
}

/// a git trigger on the project repo clones at the event's sha
#[rt::test]
async fn a_git_trigger_on_the_project_repo_clones_at_the_events_sha() {
    let code = scripted(Code, []);
    let git = node("G", TriggerGit, json!({ "repo": { "kind": "project" }, "event": { "kind": "push", "branches": ["main"] } }));
    let source = json!({ "kind": "clone", "url": "https://git.test/r.git", "ref": "main" });
    let h = harness(vec![temp_workflow(source, vec![git, code_node("A")], vec![edge("G", "A")])], execs![code]);
    let payload = json!({
        "kind": "git",
        "event": "push",
        "repo": { "url": "https://git.test/r.git", "name": "r" },
        "ref": "refs/heads/main",
        "sha": "abc123",
        "branch": "main",
    });
    let fired = h.fire("w1", Some("G"), WorkflowTriggerKind::Git, payload, None).await;
    h.ended(&fired).await;
    assert_eq!(h.projects.created.borrow()[0].source, clone_of("abc123"));
}

// engine: sub-workflows

fn child(id: &str) -> Rc<Workflow> {
    workflow(id, vec![t(), code_node("X")], vec![edge("T", "X")], None)
}
fn calls_workflow(id: &str, workflow_id: &str) -> WorkflowNode {
    node(id, WORKFLOW, json!({ "workflowId": workflow_id }))
}
/// The block type, whose name is the record's too.
const WORKFLOW: WorkflowNodeType = WorkflowNodeType::Workflow;

/// the child's final output is the block's output; runs are linked both ways
#[rt::test]
async fn the_childs_final_output_is_the_blocks_output() {
    let doubled = |input: &Value| input.as_i64().expect("a number") * 2;
    let code = scripted(Code, [("X", answers(move |ctx| ok(json!({ "doubled": doubled(&js(&ctx.expression_context().trigger)["input"]) }))))]);
    let sub = node("S", WORKFLOW, json!({ "workflowId": "c", "input": "{{ trigger.input }}" }));
    let h = harness(vec![workflow("p", vec![t(), sub], vec![edge("T", "S")], None), child("c")], execs![code]);
    let Ended { run, result, .. } = h.run_to_end("p", json!({ "input": 21 })).await;
    assert_eq!(result["status"], "succeeded");
    assert_eq!(run["blocks"]["S"]["output"], json!({ "doubled": 42 }));
    let child_run = h.seen(&text(&run["blocks"]["S"]["childRunId"])).await;
    assert_eq!(child_run["parentRunId"], run["id"]);
    assert_eq!(child_run["trigger"]["kind"], "subworkflow");
    let payload = json!({ "kind": "subworkflow", "input": 21, "parentRunId": run["id"], "parentNodeId": "S" });
    assert_eq!(child_run["triggerPayload"], payload);
}

/// a child given text someone else wrote is marked untrusted, so its prompts frame it
#[rt::test]
async fn a_child_given_foreign_text_is_marked_untrusted() {
    async fn child_payload_for(input: &str) -> Value {
        let code = scripted(Code, [("X", answers(|_| ok(Value::Null)))]);
        let git = json!({ "repo": { "kind": "url", "url": "https://git.test/r.git" }, "event": { "kind": "push", "branches": ["main"] } });
        let sub = node("S", WORKFLOW, json!({ "workflowId": "c", "input": input }));
        let parent = workflow("p", vec![node("G", TriggerGit, git), sub], vec![edge("G", "S")], None);
        let h = harness(vec![parent, child("c")], execs![code]);
        let payload = json!({
            "kind": "git",
            "event": "push",
            "repo": { "url": "https://git.test/r.git", "name": "r" },
            "ref": "refs/heads/main",
            "sha": "abc",
            "branch": "main",
        });
        let fired = h.fire("p", Some("G"), WorkflowTriggerKind::Git, payload, None).await;
        h.ended(&fired).await;
        let run = h.seen(&fired).await;
        h.seen(&text(&run["blocks"]["S"]["childRunId"])).await["triggerPayload"].take()
    }
    assert_eq!(child_payload_for("{{ trigger.branch }}").await["untrusted"], true, "a branch name is free text");
    let payload = child_payload_for("{{ trigger.sha }}").await;
    assert!(payload.is_object());
    assert_eq!(payload.get("untrusted"), None, "a sha is not");
}

/// a secret a filter changed is redacted in the child it is passed to, and in the refusal of its input
#[rt::test]
async fn a_filtered_secret_is_redacted_in_the_child() {
    async fn run(input: &str, target: Rc<Workflow>) -> (Harness, Value) {
        let sub = node("S", WORKFLOW, json!({ "workflowId": "c", "input": input }));
        let h = harness(vec![workflow("p", vec![t(), sub], vec![edge("T", "S")], None), target], execs![scripted(Code, [])]);
        h.secrets.set("KEY", " s3cret \"value\"\n", None).await.unwrap();
        let run_id = h.run_to_end("p", json!({})).await.run_id;
        let block = h.stored(&run_id).await["blocks"]["S"].take();
        (h, block)
    }
    let input = r#"{{ secrets.KEY | trim | json }} {{ secrets.KEY | upper }} {{ secrets.NONE | default("dev") }}"#;
    let (h, block) = run(input, child("c")).await;
    let payload = h.stored(&text(&block["childRunId"])).await["triggerPayload"].take();
    assert_eq!(payload["input"], "«secret:KEY | trim | json» «secret:KEY | upper» dev");

    let typed = node("T", TriggerManual, json!({ "inputs": [{ "name": "n", "type": "number" }] }));
    let typed = workflow("c", vec![typed, code_node("X")], vec![edge("T", "X")], None);
    let (_, block) = run(r#"{"n": {{ secrets.KEY | trim | upper | json }}}"#, typed).await;
    assert_eq!(block["error"]["kind"], "validation");
    assert!(!rt::re!("s3cret", "i").test(&block["error"].to_string()));

    // Two workflows of the chain filter a secret of the same name.
    let pass_on = |id: &str, to: &str| {
        let sub = node("S", WORKFLOW, json!({ "workflowId": to, "input": "{{ secrets.KEY | upper }}" }));
        workflow(id, vec![t(), sub], vec![edge("T", "S")], None)
    };
    let h = harness(vec![pass_on("p", "c"), pass_on("c", "d"), child("d")], execs![scripted(Code, [])]);
    h.secrets.set("KEY", "outer-key", Some("p")).await.unwrap();
    h.secrets.set("KEY", "inner-key", Some("c")).await.unwrap();
    let run_id = h.run_to_end("p", json!({})).await.run_id;
    let middle = h.stored(&run_id).await["blocks"]["S"]["childRunId"].take();
    let inner = h.stored(&text(&middle)).await["blocks"]["S"]["childRunId"].take();
    assert_eq!(h.stored(&text(&inner)).await["triggerPayload"]["input"], "«secret:KEY | upper»");
}

/// a failing child fails the block with child_run_failed
#[rt::test]
async fn a_failing_child_fails_the_block() {
    let code = scripted(Code, [("X", answers(|_| boom("inner")))]);
    let parent = workflow("p", vec![t(), calls_workflow("S", "c")], vec![edge("T", "S")], None);
    let h = harness(vec![parent, child("c")], execs![code]);
    let run = h.run_to_end("p", json!({})).await.run;
    assert_eq!(run["blocks"]["S"]["error"]["kind"], "child_run_failed");
    assert!(has(&run["blocks"]["S"]["error"]["message"], "inner"));
}

/// `w0` … `w<last>`, each running the next; the last runs a code block.
fn chain(last: usize) -> Vec<Rc<Workflow>> {
    let link = |i: usize| {
        let block = if i < last { calls_workflow("S", &format!("w{}", i + 1)) } else { code_node("X") };
        let edges = vec![edge("T", &block.id)];
        workflow(&format!("w{i}"), vec![t(), block], edges, None)
    };
    (0..=last).map(link).collect()
}

/// the depth limit and cycles are refused at run time
#[rt::test]
async fn the_depth_limit_and_cycles_are_refused_at_run_time() {
    let h = harness(chain(6), execs![scripted(Code, [])]);
    let run = h.run_to_end("w0", json!({})).await.run;
    assert_eq!(run["status"], "failed");
    let mut deepest = run;
    for _ in 0..5 {
        deepest = h.seen(&text(&deepest["blocks"]["S"]["childRunId"])).await;
    }
    assert_eq!(deepest["blocks"]["S"]["error"]["kind"], "limit_exceeded");

    let cycle = vec![
        workflow("x", vec![t(), calls_workflow("S", "y")], vec![edge("T", "S")], None),
        workflow("y", vec![t(), calls_workflow("S", "x")], vec![edge("T", "S")], None),
    ];
    let h2 = harness(cycle, execs![]);
    let run = h2.run_to_end("x", json!({})).await.run;
    let y_run = h2.seen(&text(&run["blocks"]["S"]["childRunId"])).await;
    assert_eq!(y_run["blocks"]["S"]["error"]["kind"], "validation");
    assert!(has(&y_run["blocks"]["S"]["error"]["message"], "cycle"));
}

/// cancelling the parent cancels the child
#[rt::test]
async fn cancelling_the_parent_cancels_the_child() {
    let code = controlled_executor(Code);
    let parent = workflow("p", vec![t(), calls_workflow("S", "c")], vec![edge("T", "S")], None);
    let h = harness(vec![parent, child("c")], execs![code]);
    let run_id = h.begin("p", json!({})).await;
    flush().await;
    assert_eq!(code.count(), 1, "the child is running");
    let child_run_id = code.call(0).ctx.run_id.clone();
    h.cancel(&run_id).await;
    assert_eq!(h.ended(&child_run_id).await["status"], "cancelled");
    assert_eq!(h.ended(&run_id).await["status"], "cancelled");
}

/// sub-workflow definitions are frozen when the top-level run starts: a child (and a grandchild) edited mid-run runs as it was
#[rt::test]
async fn sub_workflow_definitions_are_frozen_when_the_run_starts() {
    let gate = controlled_executor(Shell);
    let code = scripted(Code, [("X", answers(|ctx| ok(js(&ctx.node)["config"]["source"].take())))]);
    let parent = workflow("p", vec![t(), node("A", Shell, None), calls_workflow("S", "c")], vec![edge("T", "A"), edge("A", "S")], None);
    let mid = workflow("c", vec![t(), calls_workflow("S2", "g")], vec![edge("T", "S2")], None);
    let source = |version: &str| vec![t(), node("X", Code, json!({ "source": version }))];
    let grand = workflow("g", source("v1"), vec![edge("T", "X")], json!({ "pinned": { "X": "a big pinned test output" } }));
    let h = harness(vec![parent, mid.clone(), grand.clone()], execs![code, gate]);
    let run_id = h.begin("p", json!({})).await;
    flush().await;
    assert_eq!(gate.count(), 1, "the parent waits at A, before its sub-workflow block");
    let revisions = json!({ "c": mid.revision, "g": grand.revision });
    assert_eq!(h.seen(&run_id).await["subWorkflowRevisions"], revisions, "the wire names what it froze");
    // Edited after the run started: the run keeps what it started with.
    let edited = Workflow { revision: grand.revision + 1, nodes: source("v2"), ..(*grand).clone() };
    h.store.put(edited);
    h.store.put(Workflow { revision: mid.revision + 1, name: "Mid v2".into(), ..(*mid).clone() });
    gate.call(0).resolve(ok(Value::Null));
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["S"]["output"], "v1", "the frozen grandchild ran");
    let child_run = h.seen(&text(&run["blocks"]["S"]["childRunId"])).await;
    assert_eq!(child_run["definition"]["revision"], mid.revision);
    assert_eq!(child_run["definition"]["name"], mid.name.as_str());
    assert_eq!(child_run["subWorkflowRevisions"], json!({ "g": grand.revision }), "a child carries only its own subtree");
    let on_disk = |id: &Value| js(&h.run_store.runs.borrow()[&text(id)]);
    let stored = on_disk(&run["id"]);
    assert_eq!(sorted_keys(&stored["subWorkflows"]), ["c", "g"]);
    assert_eq!(stored["subWorkflows"]["g"].get("pinned"), None, "pinned test data is not frozen");
    assert_eq!(sorted_keys(&on_disk(&child_run["id"])["subWorkflows"]), ["g"]);
    let grand_run = on_disk(&child_run["blocks"]["S2"]["childRunId"]);
    assert!(sorted_keys(&grand_run["subWorkflows"]).is_empty(), "a leaf child stores nothing");
    // A run started after the edit runs the new definitions.
    let next_id = h.begin("p", json!({})).await;
    flush().await;
    gate.call(1).resolve(ok(Value::Null));
    h.ended(&next_id).await;
    assert_eq!(h.seen(&next_id).await["blocks"]["S"]["output"], "v2");
}

/// a sub-workflow deleted after the run started fails its block; none frozen when there are no sub-workflows
#[rt::test]
async fn a_sub_workflow_deleted_after_the_run_started_fails_its_block() {
    let gate = controlled_executor(Shell);
    let parent = workflow("p", vec![t(), node("A", Shell, None), calls_workflow("S", "c")], vec![edge("T", "A"), edge("A", "S")], None);
    let h = harness(vec![parent, child("c"), child("plain")], execs![scripted(Code, []), gate]);
    let run_id = h.begin("p", json!({})).await;
    flush().await;
    h.store.remove("c");
    gate.call(0).resolve(ok(Value::Null));
    h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["S"]["status"], "failed");
    assert!(has(&run["blocks"]["S"]["error"]["message"], "deleted after this run started"));
    let plain = h.run_to_end("plain", json!({})).await.run;
    assert_eq!(plain.get("subWorkflowRevisions"), None);
}

/// child runs bypass the global run cap (no deadlock)
#[rt::test]
async fn child_runs_bypass_the_global_run_cap() {
    let h = harness(chain(4), execs![scripted(Code, [])]);
    assert_eq!(h.run_to_end("w0", json!({})).await.result["status"], "succeeded");
}

// engine: deletion and triggers

/// deleting a workflow cancels its runs and stops writing them
#[rt::test]
async fn deleting_a_workflow_cancels_its_runs() {
    let code = controlled_executor(Code);
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    h.store.remove("w1");
    h.run_store.delete_for_workflow("w1", None).await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "cancelled");
    code.call(0).resolve(ok("late"));
    flush().await;
    assert_eq!(h.stored(&run_id).await, Value::Null, "late execution must not recreate deleted run data");
    assert!(h.notified.borrow().is_empty());
}

/// enabledTriggers lists enabled workflows' live trigger nodes; definition changes are forwarded
#[rt::test]
async fn enabled_triggers_and_definition_changes() {
    let sched = |id: &str, disabled: bool| node_with(id, TriggerSchedule, every_5(), json!({ "disabled": disabled }));
    let h = harness(
        vec![
            workflow("on", vec![sched("S1", false), sched("S2", true), code_node("A")], vec![edge("S1", "A"), edge("S2", "A")], None),
            workflow("off", vec![sched("S1", false), code_node("A")], vec![edge("S1", "A")], json!({ "enabled": false })),
        ],
        execs![],
    );
    let found = h.engine.enabled_triggers(TriggerSchedule);
    let found: Vec<_> = found.iter().map(|entry| format!("{}:{}", entry.workflow.id, entry.node.id)).collect();
    assert_eq!(found, ["on:S1"]);
    let calls = Rc::new(Cell::new(0));
    let counts = calls.clone();
    let listening = h.engine.on_definitions_changed(Rc::new(move || counts.set(counts.get() + 1)));
    h.store.put(h.store.get("off").unwrap());
    h.store.remove("off");
    listening.off();
    h.store.remove("on");
    assert_eq!(calls.get(), 2);
}

/// recordSkipped writes a visible stub
#[rt::test]
async fn record_skipped_writes_a_visible_stub() {
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![]);
    let payload = json!({ "kind": "schedule", "firedAt": "a", "scheduledFor": "b" });
    let request = fire_request("w1", None, WorkflowTriggerKind::Schedule, payload, Some("Every hour"));
    h.engine.record_skipped(request, WorkflowRunSkipReason::Missed).await.unwrap();
    let runs = js(&h.engine.list_runs("w1", page(5)).await.unwrap().runs);
    assert_eq!(runs[0]["status"], "skipped");
    assert_eq!(runs[0]["skipReason"], "missed");
    assert_eq!(runs[0]["trigger"]["text"], "Every hour");
    assert_eq!(h.published("workflowRun.finished").len(), 1);
}
