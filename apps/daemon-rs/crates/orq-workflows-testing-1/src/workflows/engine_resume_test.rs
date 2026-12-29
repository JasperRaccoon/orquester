//! Port of apps/daemon/src/workflows/engine-resume.test.ts
//!
//! Two engines over the same disk ([`Env`]): the first one "crashes" (stops), the second resumes.
use super::test_kit::*;
use super::testing::fakes::{InMemoryRunStore, controlled_executor, edge, edge_on, flush, node, node_with, workflow};
use super::testing::harness::{Harness, answers, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowNode, WorkflowNodeType};
use orq_root_3::workflows::nodes::http::create_http_executor;
use orq_workflows_1::workflows::contracts::{PersistedRun, RunStore, SandboxResult, WorkflowEngine};
use rt::Error;
use rt::fetch::{Response, fetch_fn, override_fetch};
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

async fn block_of(h: &Harness, run_id: &str, node_id: &str) -> Value {
    h.stored(run_id).await["blocks"][node_id].take()
}
fn ten_minutes() -> WorkflowNode {
    node("W", Wait, json!({ "kind": "duration", "minutes": 10 }))
}
/// T → A(retry) for a code block, or T → A.
fn one_code_block(retry: Value) -> Rc<Workflow> {
    let extra = if retry.is_null() { json!({}) } else { json!({ "retry": retry }) };
    workflow("w1", vec![t(), node_with("A", Code, json!({}), extra)], vec![edge("T", "A")], None)
}
/// `p` runs `c` (T → X) in its block S.
fn parent_and_child(extra: Value) -> Vec<Rc<Workflow>> {
    let sub = node_with("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c" }), extra);
    vec![workflow("p", vec![t(), sub], vec![edge("T", "S")], None), leaf("c")]
}
fn leaf(id: &str) -> Rc<Workflow> {
    workflow(id, vec![t(), code_node("X")], vec![edge("T", "X")], None)
}
fn eager_retries() -> Value {
    json!({ "retry": { "maxTries": 3, "delaySeconds": 0 } })
}

/// `engine.stop()`, called now and awaited later.
fn stopping(h: &Harness) -> rt::Promise<rt::Result<()>> {
    let engine = h.engine.clone();
    rt::spawn(async move { engine.stop().await })
}
/// Rewinds the block to "running, with nothing recorded of what it did".
fn cut_off(store: &InMemoryRunStore, run_id: &str, node_id: &str) {
    rewrite_json(store, run_id, |saved| {
        let block = &mut saved["blocks"][node_id];
        block["status"] = "running".into();
        forget(block, &["output", "handle", "endedAt", "waitingOn"]);
    });
}
/// Rewinds an ended run to "running".
fn reopen(store: &InMemoryRunStore, run_id: &str) {
    rewrite_json(store, run_id, |saved| {
        saved["status"] = "running".into();
        forget(saved, &["endedAt"]);
    });
}
/// The runs of `workflow_id` on disk.
fn runs_of(store: &InMemoryRunStore, workflow_id: &str) -> Vec<Value> {
    store.runs.borrow().values().filter(|run| run.workflow_id == workflow_id).map(js).collect()
}
/// The run on disk the parent's block started.
fn child_of(store: &InMemoryRunStore, run_id: &str, node_id: &str) -> String {
    let started = |run: &Value| run["parentRunId"] == run_id && run["triggerPayload"]["parentNodeId"] == node_id;
    text(&store.runs.borrow().values().map(js).find(started).expect("a child run")["id"])
}
/// Re-keys the child as an older build recorded it: a minted id, no `parentAttempt`.
fn make_legacy(store: &InMemoryRunStore, bound: &str) {
    let mut child = store.runs.borrow_mut().shift_remove(bound).expect("the child run");
    child.parent_attempt = None;
    child.summary.id = "legacy-child".into();
    store.runs.borrow_mut().insert("legacy-child".into(), child);
}

/// a Wait block's timer resumes at the same wall-clock instant
#[rt::test]
async fn a_wait_blocks_timer_resumes_at_the_same_instant() {
    let wf = workflow("w1", vec![t(), ten_minutes(), code_node("A")], vec![edge("T", "W"), edge("W", "A")], None);
    let env = Env::new(vec![wf], "run");
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("w1", json!({ "input": 7 })).await;
    flush().await;
    let waiting = block_of(&first, &run_id, "W").await;
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["waitingOn"], json!({ "kind": "timer", "until": "2026-09-28T10:10:00.000Z", "purpose": "wait" }));
    assert_eq!(waiting["waitingUntil"], "2026-09-28T10:10:00.000Z");
    first.engine.stop().await.unwrap();
    first.clock.jump(4 * 60_000);

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    second.clock.advance(5 * 60_000).await;
    assert_eq!(second.stored(&run_id).await["status"], "running", "not before the original instant");
    second.clock.advance(60_000).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["A"]);
    assert_eq!(block_of(&second, &run_id, "W").await["output"], json!({ "kind": "manual", "input": 7 }));
}

/// a retry delay resumes, then the next attempt runs
#[rt::test]
async fn a_retry_delay_resumes() {
    let env = Env::new(vec![one_code_block(json!({ "maxTries": 2, "delaySeconds": 120 }))], "run");
    let first = env.boot(execs![scripted(Code, [("A", answers(|_| boom("once")))])]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(block_of(&first, &run_id, "A").await["waitingOn"]["kind"], "timer");
    first.engine.stop().await.unwrap();

    let second = env.boot(execs![scripted(Code, [("A", answers(|ctx| ok(ctx.attempt)))])]);
    second.engine.resume().await.unwrap();
    second.clock.advance(120_000).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    let block = block_of(&second, &run_id, "A").await;
    assert_eq!(block["attempt"], 2);
    assert_eq!(block["output"], 2);
}

/// a code process that ended while the daemon was down: its exit.json is read
#[rt::test]
async fn a_code_process_that_ended_while_the_daemon_was_down() {
    let env = Env::new(vec![one_code_block(Value::Null)], "run");
    let first = env.boot(execs![]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    let thrown = exit_with(SandboxResult::Error { message: "thrown".into(), stack: Some("at x".into()) });
    first.sandbox.vanish(first.sandbox.last().handle.pid, Some(thrown));
    let second = env.boot(execs![]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "failed");
    let error = json!({ "kind": "exception", "message": "thrown", "detail": { "stack": "at x" } });
    assert_eq!(block_of(&second, &run_id, "A").await["error"], error);
}

/// a process gone without a record is interrupted — retried when the policy allows
#[rt::test]
async fn a_process_gone_without_a_record_is_interrupted() {
    for retry in [Value::Null, json!({ "maxTries": 2, "delaySeconds": 0 })] {
        let env = Env::new(vec![one_code_block(retry.clone())], "run");
        let first = env.boot(execs![]);
        let run_id = first.begin("w1", json!({})).await;
        flush().await;
        first.engine.stop().await.unwrap();
        let sandbox = first.sandbox.clone();
        sandbox.vanish(sandbox.last().handle.pid, None);
        let second = env.boot(execs![]);
        second.engine.resume().await.unwrap();
        flush().await;
        if retry.is_null() {
            assert_eq!(second.ended(&run_id).await["status"], "failed");
            assert_eq!(block_of(&second, &run_id, "A").await["error"]["kind"], "interrupted");
        } else {
            assert_eq!(sandbox.processes.borrow().len(), 2, "a second attempt spawned");
            sandbox.finish(sandbox.last().handle.pid, exit_with(SandboxResult::Ok { value: "second".into() }));
            assert_eq!(second.ended(&run_id).await["status"], "succeeded");
            assert_eq!(block_of(&second, &run_id, "A").await["attempt"], 2);
        }
    }
}

/// a filtered secret stays redacted in a child that was running over the restart
#[rt::test]
async fn a_filtered_secret_stays_redacted_in_a_child_that_was_running_over_the_restart() {
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c", "input": "{{ secrets.KEY | upper }}" }));
    let workflows = vec![
        workflow("p", vec![t(), sub], vec![edge("T", "S")], None),
        workflow("c", vec![t(), code_node("A")], vec![edge("T", "A")], None),
    ];
    let env = Env::new(workflows, "run");
    let first = env.boot(execs![]);
    first.secrets.set("KEY", "s3cret-key", Some("p")).await.unwrap();
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    first.sandbox.vanish(first.sandbox.last().handle.pid, Some(exit_with(SandboxResult::Ok { value: "given S3CRET-KEY".into() })));
    let second = env.boot(execs![]);
    second.engine.resume().await.unwrap();
    second.ended(&run_id).await;
    assert_eq!(block_of(&second, &run_id, "S").await["output"], "given «secret:KEY | upper»");
}

/// a secret a saved prompt filters stays redacted after a restart, in the run and in a child it starts
#[rt::test]
async fn a_secret_a_saved_prompt_filters_stays_redacted_after_a_restart() {
    let wait = node("W", Wait, json!({ "kind": "duration", "minutes": 1 }));
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c" }));
    let edges = vec![edge("T", "A"), edge("A", "W"), edge("W", "S")];
    let env = Env::new(vec![workflow("p", vec![t(), code_node("A"), wait, sub], edges, None), leaf("c")], "run");
    let said = |_: &Rc<_>| ok("used S3CRET-KEY");
    let renders = answers(move |ctx| {
        ctx.own_redact_secrets(Some("Use {{ secrets.KEY | upper }}"));
        said(ctx)
    });
    let code = scripted(Code, [("A", renders), ("X", answers(said))]);
    let first = env.boot(execs![code]);
    first.secrets.set("KEY", "s3cret-key", Some("p")).await.unwrap();
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    let redacted = "used «secret:KEY | upper»";
    assert_eq!(block_of(&first, &run_id, "A").await["output"], redacted);
    first.engine.stop().await.unwrap();

    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    second.clock.advance(60_000).await;
    second.ended(&run_id).await;
    let child = child_of(&second.run_store, &run_id, "S");
    assert_eq!(block_of(&second, &child, "X").await["output"], redacted);
    assert_eq!(block_of(&second, &run_id, "S").await["output"], redacted);
}

/// a child run is re-subscribed by its parent
#[rt::test]
async fn a_child_run_is_re_subscribed_by_its_parent() {
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c" }));
    let wait = node("W", Wait, json!({ "kind": "duration", "minutes": 1 }));
    let workflows = vec![
        workflow("p", vec![t(), sub, code_node("After")], vec![edge("T", "S"), edge("S", "After")], None),
        workflow("c", vec![t(), wait], vec![edge("T", "W")], None),
    ];
    let env = Env::new(workflows, "run");
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({ "input": "hi" })).await;
    flush().await;
    assert_eq!(block_of(&first, &run_id, "S").await["waitingOn"]["kind"], "child-run");
    first.engine.stop().await.unwrap();

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    second.clock.advance(60_000).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    let output = json!({ "kind": "subworkflow", "input": { "kind": "manual", "input": "hi" }, "parentRunId": run_id, "parentNodeId": "S" });
    assert_eq!(block_of(&second, &run_id, "S").await["output"], output);
    assert_eq!(code.seen(), ["After"]);
}

/// an HTTP GET is re-issued; a POST fails interrupted
#[rt::test]
async fn an_http_get_is_re_issued_a_post_fails_interrupted() {
    for method in ["GET", "POST"] {
        let request = node("H", Http, json!({ "method": method, "url": "https://api.test/x" }));
        let env = Env::new(vec![workflow("w1", vec![t(), request], vec![edge("T", "H")], None)], "run");
        let hangs = override_fetch(fetch_fn(|_, _| std::future::pending()));
        let first = env.boot(execs![create_http_executor()]);
        let run_id = first.begin("w1", json!({})).await;
        flush().await;
        assert_eq!(block_of(&first, &run_id, "H").await["waitingOn"]["kind"], "http");
        first.engine.stop().await.unwrap();
        drop(hangs);

        let calls: Rc<RefCell<Vec<String>>> = Rc::default();
        let sent = calls.clone();
        let _fetch = override_fetch(fetch_fn(move |url, _| {
            sent.borrow_mut().push(url);
            async { Response::from_json(&json!({ "ok": 1 }), ()) }
        }));
        let second = env.boot(execs![create_http_executor()]);
        second.engine.resume().await.unwrap();
        let result = second.ended(&run_id).await;
        let block = block_of(&second, &run_id, "H").await;
        if method == "GET" {
            assert_eq!(result["status"], "succeeded");
            assert_eq!(*calls.borrow(), ["https://api.test/x"]);
            assert_eq!(block["output"]["body"], json!({ "ok": 1 }));
        } else {
            assert_eq!(result["status"], "failed");
            assert!(calls.borrow().is_empty());
            assert_eq!(block["error"]["kind"], "interrupted");
        }
    }
}

/// a block running without a WaitingOn: a pure block re-runs as the same attempt
#[rt::test]
async fn a_pure_block_running_without_a_wait_re_runs_as_the_same_attempt() {
    let check = node("If", If, json!({ "combine": "all", "rules": [{ "left": "{{ input }}", "op": "exists" }] }));
    let wf = workflow("w1", vec![t(), code_node("A"), check, code_node("B")], vec![edge("T", "A"), edge("A", "If"), edge_on("If", "B", "true")], None);
    let env = Env::new(vec![wf], "run");
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("w1", json!({})).await;
    first.ended(&run_id).await;
    first.engine.stop().await.unwrap();
    // Rewind the record to "If was running when the daemon died".
    reopen(&env.runs(), &run_id);
    rewrite_json(&env.runs(), &run_id, |saved| {
        for (id, status) in [("If", "running"), ("B", "pending")] {
            let block = &mut saved["blocks"][id];
            block["status"] = status.into();
            forget(block, &["output", "handle", "endedAt"]);
        }
    });

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    let run = second.stored(&run_id).await;
    assert_eq!(run["blocks"]["If"]["attempt"], 1, "the same attempt");
    assert_eq!(run["blocks"]["If"]["handle"], "true");
    assert_eq!(code.seen(), ["B"], "A was not re-run");
}

/// the engine stopping while a block persists its wait state: the run is not failed, and resumes after the restart
#[rt::test]
async fn the_engine_stopping_while_a_block_persists_its_wait() {
    let wf = workflow("w1", vec![t(), ten_minutes(), code_node("B")], vec![edge("T", "W"), edge("W", "B")], None);
    let env = Env::new(vec![wf], "run");
    let saves = Hold::default();
    saves.hold_saves(&env.runs());
    // A Wait block already running when the stop begins, whose first act — persisting its timer — lands in the stop window (and is refused there
    // with EngineStoppedError).
    let persisting = Hold::default();
    persisting.hold();
    let refused: Rc<RefCell<Option<Error>>> = Rc::default();
    let (waits, catches) = (persisting.clone(), refused.clone());
    let wait = executor(Wait, move |ctx| {
        let (waits, catches) = (waits.clone(), catches.clone());
        async move {
            waits.passed().await;
            let timer = json!({ "kind": "timer", "until": "2026-09-28T10:10:00.000Z", "purpose": "wait" });
            if let Err(error) = ctx.set_waiting_on(wait_on(timer)).await {
                *catches.borrow_mut() = Some(error.clone());
                return Err(error);
            }
            Ok(ok(Value::Null))
        }
    });
    let first = env.boot(execs![wait]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(block_of(&first, &run_id, "W").await["status"], "running", "W is running");
    saves.hold();
    let stopping = stopping(&first);
    persisting.release();
    flush().await;
    flush().await;
    saves.release();
    stopping.await.unwrap();
    assert_eq!(refused.borrow().as_ref().map(|error| error.name()), Some("EngineStoppedError"));
    let saved = first.stored(&run_id).await;
    assert_eq!(saved["status"], "running", "not failed");
    assert_eq!(saved["blocks"]["W"]["status"], "running", "an engine stop is no block failure: W resumes");
    assert_eq!(saved["blocks"]["B"]["status"], "pending", "the walk did not go past W");

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    flush().await;
    second.clock.advance(10 * 60_000).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["B"]);
}

/// a block reached while the engine stops never starts: it stays pending and runs after the restart (not interrupted)
#[rt::test]
async fn a_block_reached_while_the_engine_stops_never_starts() {
    let wf = workflow("w1", vec![t(), node("A", Shell, None), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let env = Env::new(vec![wf], "run");
    let saves = Hold::default();
    saves.hold_saves(&env.runs());
    let gate = controlled_executor(Shell);
    // B uses the real Code executor (its first act is persisting a WaitingOn), and has no retries.
    let first = env.boot(execs![gate]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    saves.hold();
    let stopping = stopping(&first);
    gate.call(0).resolve(ok(Value::Null));
    flush().await;
    flush().await;
    saves.release();
    stopping.await.unwrap();
    let saved = first.stored(&run_id).await;
    assert_eq!(saved["blocks"]["A"]["status"], "succeeded");
    assert_ne!(saved["blocks"]["B"]["status"], "running", "never marked running");
    assert_eq!(saved["blocks"]["B"]["attempt"], 0, "no attempt started");

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(block_of(&second, &run_id, "B").await["status"], "succeeded", "not interrupted");
    assert_eq!(code.seen(), ["B"]);
}

/// a Run workflow block whose child the stopping engine refused (ENGINE_UNAVAILABLE) is no validation failure: it runs again after the restart
#[rt::test]
async fn a_child_the_stopping_engine_refused_is_no_validation_failure() {
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c" }));
    let parent = workflow("p", vec![t(), node("A", Shell, None), sub], vec![edge("T", "A"), edge("A", "S")], None);
    let env = Env::new(vec![parent, leaf("c")], "run");
    let saves = Hold::default();
    saves.hold_saves(&env.runs());
    // The branch read can be held: the block is marked running, then the stop begins before it asks for its child.
    let branch = Hold::default();
    let waits = branch.clone();
    env.projects.as_ref().unwrap().on_current_branch.set(move |_| {
        let waits = waits.clone();
        async move {
            waits.passed().await;
            Ok(None)
        }
    });
    let gate = controlled_executor(Shell);
    let first = env.boot(execs![gate, scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    branch.hold();
    gate.call(0).resolve(ok(Value::Null));
    flush().await;
    assert_eq!(block_of(&first, &run_id, "S").await["status"], "running", "S is marked running, waiting on its branch read");
    saves.hold();
    let stopping = stopping(&first);
    branch.release();
    flush().await;
    flush().await;
    saves.release();
    stopping.await.unwrap();
    let saved = first.stored(&run_id).await;
    assert_eq!(saved["status"], "running", "not failed");
    assert_eq!(saved["blocks"]["S"]["status"], "running");
    assert_eq!(saved["blocks"]["S"].get("error"), None, "no validation failure");
    assert_eq!(runs_of(&env.runs(), "c").len(), 0, "no child was started");

    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["X"], "the child ran once, after the restart");
    assert_eq!(runs_of(&env.runs(), "c").len(), 1);
}

/// a Run workflow block found running without its WaitingOn adopts the child it did start (never a second one)
#[rt::test]
async fn a_run_workflow_block_adopts_the_child_it_did_start() {
    let env = Env::new(parent_and_child(json!({})), "run");
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    first.ended(&run_id).await;
    first.engine.stop().await.unwrap();
    // Rewind the parent to "S launched its child but died before recording it".
    reopen(&env.runs(), &run_id);
    cut_off(&env.runs(), &run_id, "S");
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert!(code.seen().is_empty(), "the finished child was adopted, not run again");
    assert_eq!(runs_of(&env.runs(), "c").len(), 1);
}

/// a Run workflow block's child is bound to its attempt: attempt 2, cut off before its launch, runs its own child — never adopts attempt 1's
#[rt::test]
async fn a_child_is_bound_to_its_attempt() {
    let env = Env::new(parent_and_child(json!({ "retry": { "maxTries": 2, "delaySeconds": 30 } })), "run");
    let first = env.boot(execs![scripted(Code, [("X", answers(|_| boom("attempt 1 fails")))])]);
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    flush().await;
    let children = runs_of(&env.runs(), "c");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["status"], "failed", "attempt 1's child failed");
    assert_eq!(children[0]["parentAttempt"], 1);
    first.engine.stop().await.unwrap();
    // Rewind the parent to "attempt 2 was marked running, then the daemon died before its launch".
    rewrite_json(&env.runs(), &run_id, |saved| {
        let block = &mut saved["blocks"]["S"];
        block["status"] = "running".into();
        block["attempt"] = 2.into();
        forget(block, &["waitingOn", "waitingUntil", "error"]);
    });
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["X"], "attempt 2 ran its own child");
    let children = runs_of(&env.runs(), "c");
    let mut attempts: Vec<_> = children.iter().map(|run| (run["parentAttempt"].as_i64(), text(&run["status"]))).collect();
    attempts.sort();
    assert_eq!(attempts, [(Some(1), "failed".to_owned()), (Some(2), "succeeded".to_owned())]);
    assert_ne!(children[0]["id"], children[1]["id"], "each attempt owns a distinct child");
}

/// a child recorded by an older build (no binding) is still adopted when it was queued since the attempt started
#[rt::test]
async fn a_child_recorded_by_an_older_build_is_still_adopted() {
    let env = Env::new(parent_and_child(json!({})), "run");
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    first.ended(&run_id).await;
    first.engine.stop().await.unwrap();
    let runs = env.runs();
    make_legacy(&runs, &child_of(&runs, &run_id, "S"));
    cut_off(&runs, &run_id, "S");
    reopen(&runs, &run_id);
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert!(code.seen().is_empty(), "adopted, not run again");
    assert_eq!(runs_of(&runs, "c").len(), 1);
}

/// whether the attempt started a child cannot be read: the block is interrupted, never re-run — even with retries left
#[rt::test]
async fn an_unreadable_child_lookup_interrupts_the_block() {
    let env = Env::new(parent_and_child(eager_retries()), "run");
    let runs = env.runs();
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    first.ended(&run_id).await;
    first.engine.stop().await.unwrap();
    cut_off(&runs, &run_id, "S");
    reopen(&runs, &run_id);
    runs.on_exists.set(|_| async { Err(Error::new("EIO")) });
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "failed");
    let block = block_of(&second, &run_id, "S").await;
    assert_eq!(block["status"], "failed");
    assert_eq!(block["error"]["kind"], "interrupted");
    assert!(code.seen().is_empty(), "no second child");
    assert_eq!(runs_of(&runs, "c").len(), 1);
}

/// a failed child lookup fails the run only after its children are linked: a sibling block's live child is cancelled with it
#[rt::test]
async fn a_failed_child_lookup_fails_the_run_after_its_children_are_linked() {
    let sub = |id: &str, child: &str| node(id, WorkflowNodeType::Workflow, json!({ "workflowId": child }));
    let wait = node("W", Wait, json!({ "kind": "duration", "minutes": 60 }));
    let workflows = vec![
        workflow("p", vec![t(), sub("S1", "c1"), sub("S2", "c2")], vec![edge("T", "S1"), edge("T", "S2")], None),
        leaf("c1"),
        workflow("c2", vec![t(), wait], vec![edge("T", "W")], None),
    ];
    let env = Env::new(workflows, "run");
    let runs = env.runs();
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    flush().await;
    let c2_run = child_of(&runs, &run_id, "S2");
    assert_eq!(first.stored(&c2_run).await["status"], "running", "S2's child waits on its timer");
    first.engine.stop().await.unwrap();
    // S1 cut off as "running, child unrecorded"; its lookup will fail.
    cut_off(&runs, &run_id, "S1");
    let fail_for = child_of(&runs, &run_id, "S1");
    runs.on_exists.set(move |id| {
        let failing = id == fail_for;
        async move { if failing { Err(Error::new("EIO")) } else { Ok(None) } }
    });
    let second = env.boot(execs![scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "failed");
    flush().await;
    flush().await;
    assert_eq!(second.seen(&c2_run).await["status"], "cancelled", "the sibling's child is not left running");
}

/// a run cancelled before the resume walks it stops the process it left running
#[rt::test]
async fn a_run_cancelled_before_the_resume_walks_it_stops_its_process() {
    let sub = |id: &str, child: &str| node(id, WorkflowNodeType::Workflow, json!({ "workflowId": child }));
    let workflows = vec![
        workflow("p", vec![t(), sub("S1", "c1"), sub("S2", "c2")], vec![edge("T", "S1"), edge("T", "S2")], None),
        workflow("c1", vec![t()], vec![], None),
        leaf("c2"),
    ];
    let env = Env::new(workflows, "run");
    let runs = env.runs();
    let first = env.boot(execs![]);
    let run_id = first.begin("p", json!({})).await;
    flush().await;
    flush().await;
    let pid = first.sandbox.last().handle.pid;
    let child = child_of(&runs, &run_id, "S2");
    first.engine.stop().await.unwrap();
    // The lookup of S1's child fails: the parent ends, and cancels S2's child, before either is walked.
    cut_off(&runs, &run_id, "S1");
    runs.on_exists.set(|_| async { Err(Error::new("EIO")) });
    let second = env.boot(execs![]);
    second.engine.resume().await.unwrap();
    second.ended(&child).await;
    assert_eq!(*second.sandbox.killed.borrow(), [pid]);
    assert_eq!(second.stored(&child).await["status"], "cancelled");
}

/// runChild cannot tell whether the attempt's child exists: the block fails interrupted, never retried, no child started
#[rt::test]
async fn run_child_cannot_tell_whether_the_child_exists() {
    let env = Env::new(parent_and_child(eager_retries()), "run");
    env.runs().on_exists.set(|_| async { Err(Error::new("EIO")) });
    let code = scripted(Code, []);
    let h = env.boot(execs![code]);
    let run_id = h.begin("p", json!({})).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let block = block_of(&h, &run_id, "S").await;
    assert_eq!(block["error"]["kind"], "interrupted", "not a (retryable) validation failure");
    assert_eq!(block["attempt"], 1, "never retried");
    assert!(code.seen().is_empty());
    assert_eq!(runs_of(&env.runs(), "c").len(), 0);
}

/// an older build's child listed but unreadable is no definite absence: the block is interrupted, not re-run
#[rt::test]
async fn an_older_builds_child_listed_but_unreadable() {
    let env = Env::new(parent_and_child(eager_retries()), "run");
    let runs = env.runs();
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("p", json!({})).await;
    first.ended(&run_id).await;
    first.engine.stop().await.unwrap();
    make_legacy(&runs, &child_of(&runs, &run_id, "S"));
    cut_off(&runs, &run_id, "S");
    reopen(&runs, &run_id);
    runs.on_load.set(|id| async move { Ok((id == "legacy-child").then_some(None)) });
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "failed");
    assert_eq!(block_of(&second, &run_id, "S").await["error"]["kind"], "interrupted");
    assert!(code.seen().is_empty(), "no second child");
}

/// a side-effecting block running without a WaitingOn is interrupted (no retry)
#[rt::test]
async fn a_side_effecting_block_running_without_a_wait_is_interrupted() {
    let wf = workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge_on("A", "B", "error")], None);
    let env = Env::new(vec![wf], "run");
    let first = env.boot(execs![controlled_executor(Code)]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    let code = scripted(Code, []);
    let second = env.boot(execs![code]);
    second.engine.resume().await.unwrap();
    let result = second.ended(&run_id).await;
    let block = block_of(&second, &run_id, "A").await;
    assert_eq!(block["error"]["kind"], "interrupted");
    assert_eq!(block["status"], "failed");
    assert_eq!(code.seen(), ["B"], "the failure edge still routes");
    assert_eq!(result["status"], "succeeded");
}

/// queued runs start after a restart; a run whose definition cannot be read is marked interrupted
#[rt::test]
async fn queued_runs_start_after_a_restart() {
    let ids = ["a", "b", "c", "d", "queued"];
    let env = Env::new(ids.map(|id| workflow(id, vec![t(), code_node("A")], vec![edge("T", "A")], None)).into(), "run");
    let first = env.boot(execs![controlled_executor(Code)]);
    let a = first.begin("a", json!({})).await;
    for id in ["b", "c", "d"] {
        first.begin(id, json!({})).await;
    }
    let b = first.begin("queued", json!({})).await;
    flush().await;
    assert_eq!(first.stored(&b).await["status"], "queued");
    first.engine.stop().await.unwrap();
    // A broken record beside them.
    let mut broken = first.stored(&b).await;
    broken["id"] = "broken".into();
    broken["definition"] = Value::Null;
    env.runs().create(&of(broken)).await.unwrap();

    let second = env.boot(execs![scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(second.ended(&a).await["status"], "failed", "A's code block was cut by the restart (no retry)");
    assert_eq!(second.ended(&b).await["status"], "succeeded");
    assert_eq!(second.stored("broken").await["status"], "interrupted");
}

/// Not in the TS suite: TS walks whatever definition a run froze. A block of a type this build has no executor for fails as it is reached, and
/// what this build does not know of the definition stays on record.
#[rt::test]
async fn a_run_another_version_froze_goes_on_to_the_block_it_cannot_run() {
    let env = Env::new(vec![one_code_block(Value::Null)], "run");
    let first = env.boot(execs![controlled_executor(Code)]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    let mut foreign = Value::Null;
    rewrite_json(&env.runs(), &run_id, |run| {
        run["definition"]["nodes"][1]["type"] = "telepathy".into();
        run["definition"]["nodes"][1]["config"] = json!({ "wave": "alpha" });
        run["definition"]["settings"]["overlap"] = "interleave".into();
        run["definition"]["futureKey"] = json!([1]);
        run["blocks"]["A"] = json!({ "nodeId": "A", "name": "A", "type": "telepathy", "status": "pending", "attempt": 0 });
        foreign = run["definition"].clone();
    });

    let second = env.boot(execs![scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    let ended = second.ended(&run_id).await;
    assert_eq!((&ended["status"], &ended["error"]), (&json!("failed"), &json!("A: No executor is installed for \"telepathy\" blocks.")));
    let run = second.stored(&run_id).await;
    assert_eq!((&run["definition"], &run["blocks"]["A"]["type"]), (&foreign, &json!("telepathy")));
}

/// Not in the TS suite: a queued run another version wrote starts here. Its reason to wait goes, known or not, and its trigger is read whole, by a
/// retry of it too.
#[rt::test]
async fn a_queued_run_another_version_wrote_starts_with_its_whole_trigger() {
    let env = Env::new(vec![one_code_block(Value::Null)], "run");
    let first = env.boot(execs![controlled_executor(Code)]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    let mut trigger = Value::Null;
    rewrite_json(&env.runs(), &run_id, |run| {
        run["status"] = "queued".into();
        run["queuedFor"] = "quota".into();
        for id in ["T", "A"] {
            run["blocks"][id] = json!({ "nodeId": id, "name": id, "type": run["blocks"][id]["type"], "status": "pending", "attempt": 0 });
        }
        run["triggerPayload"]["deployment"] = json!({ "id": 7 });
        trigger = run["triggerPayload"].clone();
    });

    let seen = answers(|ctx| ok(js(&ctx.expression_context().trigger)));
    let second = env.boot(execs![scripted(Code, [("A", seen)])]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    let run = second.stored(&run_id).await;
    assert_eq!((run.get("queuedFor"), &run["blocks"]["A"]["output"]), (None, &trigger));
    let again = second.begin("w1", json!({ "retryOf": run_id })).await;
    second.ended(&again).await;
    assert_eq!(second.stored(&again).await["triggerPayload"], trigger);
}

/// stop() persists the last state and writes nothing after
#[rt::test]
async fn stop_persists_the_last_state_and_writes_nothing_after() {
    let code = controlled_executor(Code);
    let h = harness(vec![one_code_block(Value::Null)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    code.call(0).ctx.update(of(json!({ "activity": "last words" })));
    h.engine.stop().await.unwrap();
    let handover = h.stored(&run_id).await;
    assert_eq!(handover["status"], "running");
    assert_eq!(handover["blocks"]["A"]["activity"], "last words");
    rewrite_json(&h.run_store, &run_id, |run| run["blocks"]["A"]["activity"] = "successor owns the run".into());
    let events_after_stop = h.events.borrow().len();
    code.call(0).resolve(ok(1));
    flush().await;
    assert_eq!(h.events.borrow().len(), events_after_stop);
    let saved = h.stored(&run_id).await;
    assert_eq!(saved["status"], "running");
    assert_eq!(saved["blocks"]["A"]["activity"], "successor owns the run");
    let error = h.run("w1", json!({})).await.unwrap_err();
    assert!(error.message().contains("stopping"), "{}", error.message());
}

/// Not in TS: a block of a frozen definition whose config lacks what its executor reads fails with what TS's trips over.
#[rt::test]
async fn a_block_with_an_unreadable_config_fails_as_typescript_does() {
    let wf = workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None);
    let at = "2026-09-28T10:00:00.000Z";
    let undefined = |key: &str| format!("Cannot read properties of undefined (reading '{key}')");
    let cases = [
        ("code", Value::Null, "internal", undefined("timeoutMinutes")),
        ("shell", json!({}), "internal", "config.env is not iterable".to_owned()),
        ("http", json!({}), "validation", "\"\" is not a valid URL.".to_owned()),
        ("http", json!({ "method": "GET", "url": "https://x.test", "headers": [], "query": 7 }), "internal", "config.query is not iterable".to_owned()),
        ("if", json!({}), "internal", "rules is not iterable".to_owned()),
        ("switch", json!({}), "internal", undefined("length")),
        ("stop", json!({ "as": 7 }), "internal", "The stop block returned an invalid result.".to_owned()),
        ("wait", Value::Null, "internal", undefined("kind")),
        ("wait", json!({ "kind": "duration" }), "internal", "Invalid time value".to_owned()),
        ("wait", json!({}), "internal", undefined("split")),
        ("workflow", json!({}), "validation", "No workflow with id \"undefined\".".to_owned()),
        ("gate", json!({}), "internal", undefined("kind")),
        ("gate", json!({ "question": "q", "decider": { "kind": "human" }, "choices": 7 }), "internal", "config.choices.map is not a function".to_owned()),
    ];
    for (r#type, config, kind, message) in cases {
        let env = Env::new(vec![wf.clone()], "run");
        let mut definition = js(&*wf);
        definition["nodes"][1]["type"] = r#type.into();
        definition["nodes"][1]["config"] = config;
        let run: PersistedRun = of(json!({
            "version": 1, "id": "r1", "workflowId": "w1", "workflowName": "W", "status": "running",
            "trigger": { "kind": "manual", "nodeId": "T" }, "test": false, "queuedAt": at, "startedAt": at,
            "definition": definition, "triggerPayload": { "kind": "manual", "input": null }, "depth": 0, "takenEdges": ["T-A"], "deadEdges": [],
            "blocks": {
                "T": { "nodeId": "T", "name": "T", "type": "trigger.manual", "status": "succeeded", "attempt": 1, "output": 1, "handle": "success" },
                "A": { "nodeId": "A", "name": "A", "type": r#type, "status": "pending", "attempt": 0 },
            },
        }));
        env.runs().create(&run).await.unwrap();
        let h = env.boot(execs![]);
        h.engine.resume().await.unwrap();
        h.ended("r1").await;
        assert_eq!(h.seen("r1").await["blocks"]["A"]["error"], json!({ "kind": kind, "message": message }), "{type}");
    }
}
