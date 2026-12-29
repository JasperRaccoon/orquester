//! Port of apps/daemon/src/workflows/engine-loops.test.ts
use super::test_kit::*;
use super::testing::fakes::{InMemoryRunStore, controlled_executor, edge, edge_on, flush, node, node_with, workflow};
use super::testing::harness::{Harness, HarnessOptions, ScriptedBehavior, answers, answers_async, create_harness, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowGateState, WorkflowNode, WorkflowNodeType, is_gate_waiting};
use orq_config_3::config_pkg::WorkflowLoopSessionMode::{self, Continue, New};
use orq_workflows_1::workflows::contracts::{NodeExecutor, NodeOutput, NodeResult, RunStore, WaitingOn, WorkflowEngine};
use orq_workflows_agent_3::workflows::agent::loop_turn::{LoopTurnMode, loop_template, previous_session_id};
use orq_workflows_nodes_1::workflows::nodes::gate::{GateExecutorOptions, create_gate_executor};
use rt::json::Value;
use rt::{Deferred, Promise, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;

fn chain() -> Value {
    json!([{ "agent": "claude", "model": "default" }])
}
fn agent_node(id: &str, config: Value, extra: Value) -> WorkflowNode {
    let mut merged = json!({ "prompt": { "kind": "text", "text": format!("Do {id}") }, "chain": chain() });
    rt::json::spread(merged.as_object_mut().unwrap(), &config);
    node_with(id, Agent, merged, extra)
}
fn reviewer(extra: Value) -> WorkflowNode {
    agent_node("Rev", json!({ "outcomes": [{ "id": "approved" }, { "id": "changes" }] }), extra)
}
fn on(handle: &str) -> NodeResult {
    ok_on(Value::Null, handle)
}
/// Counts the calls: the first, the second, ….
fn counter() -> (Rc<Cell<usize>>, impl Fn() -> usize + Clone) {
    let calls: Rc<Cell<usize>> = Rc::default();
    let count = calls.clone();
    (calls, move || {
        count.set(count.get() + 1);
        count.get()
    })
}
/// A check that answers "false" its first `times` times, then "true".
fn loops_back(times: usize) -> ScriptedBehavior {
    let (_, next) = counter();
    answers(move |_| on(if next() <= times { "false" } else { "true" }))
}

/// The one waiting loop-limit gate of a run.
async fn limit_gate(h: &Harness, run_id: &str) -> Value {
    let run = h.seen(run_id).await;
    let gates = run["gates"].as_object().into_iter().flatten().map(|(_, gate)| gate);
    let waiting: Vec<_> = gates.filter(|gate| gate["source"] == "loop_limit" && is_gate_waiting(&of::<WorkflowGateState>((*gate).clone()))).collect();
    assert_eq!(waiting.len(), 1, "one waiting loop-limit gate: {}", run["gates"]);
    waiting[0].clone()
}
fn id_of(gate: &Value) -> String {
    text(&gate["gateId"])
}
/// The person decides the waiting loop-limit gate.
async fn decide_limit(h: &Harness, run_id: &str, choice: &str) {
    let gate = id_of(&limit_gate(h, run_id).await);
    h.decide(run_id, &gate, json!({ "choice": choice })).await.unwrap();
}

/// A reviewer whose n-th pass (1-based) answers `outcomes[n - 1]` (the last one after that), with a summary.
fn reviewing(name: &'static str, outcomes: &'static [&'static str]) -> ScriptedBehavior {
    let (_, next) = counter();
    answers(move |ctx| {
        let calls = next();
        let outcome = outcomes[calls.min(outcomes.len()) - 1];
        let output = json!({
            "text": format!("{name} #{calls}"),
            "sessionId": format!("s-{name}-{calls}"),
            "outcome": outcome,
            "summary": format!("{name} says {outcome} ({calls})"),
            "pass": ctx.expression_context().r#loop.map(|r#loop| r#loop.pass),
        });
        ok_on(output, &format!("outcome:{outcome}"))
    })
}

/// Fix → Rev; Rev.changes ↺ Fix; Rev.approved → Done.
fn fix_review_of(max_loops: i64, review: WorkflowNode, error_edge: bool) -> Rc<Workflow> {
    let mut nodes = vec![t(), agent_node("Fix", json!({}), json!({})), review, code_node("Done")];
    let mut edges = vec![
        edge("T", "Fix"),
        edge("Fix", "Rev"),
        edge_on("Rev", "Done", "outcome:approved"),
        loop_edge("Rev", "Fix", "outcome:changes", max_loops, Continue),
    ];
    if error_edge {
        nodes.push(code_node("Handle"));
        edges.push(edge_on("Rev", "Handle", "error"));
    }
    workflow("w1", nodes, edges, None)
}
fn fix_review(max_loops: i64) -> Rc<Workflow> {
    fix_review_of(max_loops, reviewer(json!({})), false)
}
/// The types of the run's `loop.…` events, with their counts.
fn loop_events(h: &Harness, run_id: &str) -> Vec<(String, Value)> {
    let events = h.run_store.events.borrow();
    let events = events[run_id].iter().map(|event| (text(&event["type"]), event.get("count").cloned().unwrap_or_default()));
    events.filter(|(r#type, _)| r#type.starts_with("loop.")).collect()
}

// engine: loop edges

/// under its limit a loop edge runs its reset set again as new passes; the latest pass is what reads
#[rt::test]
async fn under_its_limit_a_loop_edge_runs_its_reset_set_again() {
    let seen: Rc<RefCell<Vec<Value>>> = Rc::default();
    let sees = seen.clone();
    let fix = answers(move |ctx| {
        let context = ctx.expression_context();
        let r#loop = js(&context.r#loop);
        sees.borrow_mut().push(json!({
            "pass": r#loop["pass"],
            "feedback": r#loop["feedback"],
            "reviewLatest": context.nodes.get("Rev").and_then(|rev| rev.output.clone()),
            "attempt": context.run.unwrap()["attempt"],
        }));
        let count = sees.borrow().len();
        ok(json!({ "text": format!("fixed {count}"), "sessionId": format!("fix-{count}") }))
    });
    let agent = scripted(Agent, [("Fix", fix), ("Rev", reviewing("Rev", &["changes", "changes", "approved"]))]);
    let done_read: Rc<RefCell<Option<Value>>> = Rc::default();
    let reads = done_read.clone();
    let done = answers(move |ctx| {
        *reads.borrow_mut() = ctx.expression_context().nodes["Fix"].output.clone();
        ok("done")
    });
    let code = scripted(Code, [("Done", done)]);
    let h = harness(vec![fix_review(3)], execs![agent, code]);
    let Ended { run_id, run, .. } = h.run_to_end("w1", json!({})).await;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(agent.seen(), ["Fix", "Rev", "Fix", "Rev", "Fix", "Rev"]);
    assert_eq!(code.seen(), ["Done"], "the approved branch runs once");
    let seen = Value::Array(seen.take());
    assert_eq!(pluck(&seen, "pass"), [1, 2, 3]);
    assert_eq!(pluck(&seen, "feedback"), [Value::Null, "Rev says changes (1)".into(), "Rev says changes (2)".into()]);
    assert_eq!(pluck(&seen, "attempt"), [1, 1, 1], "run.attempt counts within the pass");
    assert_eq!(seen[0]["reviewLatest"], Value::Null, "nothing to read before the first review");
    assert_eq!(seen[1]["reviewLatest"]["summary"], "Rev says changes (1)", "nodes.Rev reads its latest finished pass");
    assert_eq!(done_read.take(), Some(json!({ "text": "fixed 3", "sessionId": "fix-3" })), "nodes.Fix.output is the latest pass");
    assert_eq!(run["loopCounters"], json!({ "Rev-loop-Fix": 2 }));

    let fix = &run["blocks"]["Fix"];
    assert_eq!(fix["pass"], 3);
    assert_eq!(fix["loopFeedback"], "Rev says changes (2)");
    let passes: Vec<_> = fix["passes"].as_array().unwrap().iter().map(|pass| json!([pass["pass"], pass["status"], pass["output"]["text"], pass["loopFeedback"]])).collect();
    assert_eq!(passes, [json!([1, "succeeded", "fixed 1", null]), json!([2, "succeeded", "fixed 2", "Rev says changes (1)"])]);
    assert_eq!(run["blocks"]["Rev"]["pass"], 3);
    assert_eq!(pluck(&run["blocks"]["Rev"]["passes"], "handle"), ["outcome:changes", "outcome:changes"]);
    assert_eq!(run["blocks"]["T"].get("pass"), None, "the trigger is never in a reset set");
    assert_eq!(run["blocks"]["Done"].get("pass"), None, "Done never ran before the last pass: it has no earlier one");
    // Nothing internal crosses the wire.
    for (_, block) in run["blocks"].as_object().unwrap() {
        assert_eq!(block.get("passAttemptBase"), None);
        assert_eq!(block.get("loopEdgeId"), None);
    }
    // The run's events say what the loop did.
    assert_eq!(loop_events(&h, &run_id), [("loop.taken".to_owned(), json!(1)), ("loop.taken".to_owned(), json!(2))]);
    // The run's updates carried the counters.
    let updates = h.published("workflowRun.updated");
    let last = updates.iter().rfind(|payload| payload.get("loopCounters").is_some()).unwrap();
    assert_eq!(last["loopCounters"], json!({ "Rev-loop-Fix": 2 }));
}

/// Not in TS: a block's keys stand where the engine sets them, live, on disk and in the passes a loop archives (TS's own, for this run).
#[rt::test]
async fn a_blocks_keys_stand_in_the_order_the_engine_sets_them() {
    let (_, next_fix) = counter();
    let fix = answers_async(move |ctx| {
        let fix = next_fix();
        async move {
            ctx.update(of(json!({ "selection": { "chosen": null, "reason": "r", "skipped": [] }, "sessionId": "s", "hops": [], "waitingUntil": null })));
            ctx.update(of(json!({ "activity": "typing", "warnings": ["w"] })));
            ctx.set_waiting_on(wait_on(json!({ "kind": "timer", "until": "2026-09-28T10:00:01.000Z", "purpose": "wait" }))).await?;
            ctx.set_waiting_on(None).await?;
            Ok(if fix == 1 { fail(WorkflowBlockErrorKind::Network, "m") } else { ok(json!({ "n": fix })) })
        }
    });
    let agent = scripted(Agent, [("Fix", fix), ("Rev", reviewing("Rev", &["changes", "changes", "approved"]))]);
    let too_big = NodeResult::Failed { error: WorkflowBlockError::new(WorkflowBlockErrorKind::ExitCode, "m"), output: Some("o".repeat(100_000).into()) };
    let code = scripted(Code, [("Bad", answers(move |_| too_big.clone()))]);
    let nodes = vec![t(), agent_node("Fix", json!({}), json!({ "retry": { "maxTries": 2, "delaySeconds": 30 } })), reviewer(json!({})), code_node("Bad")];
    let edges =
        vec![edge("T", "Fix"), edge_on("Rev", "Bad", "outcome:approved"), edge("Fix", "Rev"), loop_edge("Rev", "Fix", "outcome:changes", 1, Continue)];
    let h = harness(vec![workflow("w1", nodes, edges, None)], execs![agent, code]);
    let keys = async |run_id: &str, id: &str| {
        let mut lines = Vec::new();
        let list = |value: &Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
        let (wire, disk) = (h.seen(run_id).await, h.stored(run_id).await);
        let blocks = [("wire", &wire["blocks"][id]), ("disk", &disk["blocks"][id])];
        lines.extend(blocks.map(|(from, block)| format!("{from} {}", list(block))));
        for (from, block) in blocks {
            lines.extend(block["passes"].as_array().into_iter().flatten().map(|pass| format!("{from} pass {}", list(pass))));
        }
        lines
    };

    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(
        keys(&run_id, "Fix").await,
        [
            "wire nodeId,name,type,status,attempt,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,error,waitingUntil",
            "disk nodeId,name,type,status,attempt,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,error,waitingOn,waitingUntil",
        ]
    );
    h.clock.advance(30_000).await;
    assert_eq!(
        keys(&run_id, "Fix").await,
        [
            "wire nodeId,name,type,status,attempt,pass,loopFeedback,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,output,handle,endedAt,passes",
            "disk nodeId,name,type,status,attempt,pass,passes,passAttemptBase,loopEdgeId,loopFeedback,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,output,handle,endedAt",
            "wire pass status,attempt,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,output,handle,endedAt,pass",
            "disk pass status,attempt,queuedAt,startedAt,selection,sessionId,hops,activity,warnings,output,handle,endedAt,pass",
        ]
    );
    assert_eq!(
        keys(&run_id, "Rev").await,
        [
            "wire nodeId,name,type,status,attempt,pass,queuedAt,startedAt,output,gateId,passes",
            "disk nodeId,name,type,status,attempt,pass,passes,passAttemptBase,loopEdgeId,queuedAt,startedAt,output,waitingOn,gateId",
            "wire pass status,attempt,queuedAt,startedAt,output,handle,endedAt,pass",
            "disk pass status,attempt,queuedAt,startedAt,output,handle,endedAt,pass",
        ]
    );
    decide_limit(&h, &run_id, "allow").await;
    h.ended(&run_id).await;
    assert_eq!(
        keys(&run_id, "Rev").await,
        [
            "wire nodeId,name,type,status,attempt,pass,queuedAt,startedAt,output,handle,endedAt,passes",
            "disk nodeId,name,type,status,attempt,pass,passes,passAttemptBase,loopEdgeId,queuedAt,startedAt,output,handle,endedAt",
            "wire pass status,attempt,queuedAt,startedAt,output,handle,endedAt,pass",
            "wire pass status,attempt,pass,queuedAt,startedAt,output,gateId,handle,endedAt",
            "disk pass status,attempt,queuedAt,startedAt,output,handle,endedAt,pass",
            "disk pass status,attempt,pass,queuedAt,startedAt,output,gateId,handle,endedAt",
        ]
    );
    assert_eq!(
        keys(&run_id, "Bad").await,
        [
            "wire nodeId,name,type,status,attempt,queuedAt,startedAt,handle,error,output,outputTruncated,endedAt",
            "disk nodeId,name,type,status,attempt,loopEdgeId,queuedAt,startedAt,handle,error,output,outputTruncated,outputFile,endedAt",
        ]
    );
    let again = h.run_to_end("w1", json!({ "retryOf": run_id })).await;
    assert_eq!(
        keys(&again.run_id, "Fix").await,
        [
            "wire nodeId,name,type,status,attempt,handle,startedAt,endedAt,output",
            "disk nodeId,name,type,status,attempt,handle,startedAt,endedAt,output",
        ]
    );
}

/// a block that ran in an earlier pass but is skipped in the latest reads as skipped, with no output (live and after a restart)
#[rt::test]
async fn a_block_skipped_in_the_latest_pass_reads_as_skipped() {
    // T → C; C.true → X, C.false → Y; X, Y → M (first) → L; L.false ↺ C. Pass 1 runs X, pass 2 runs Y.
    let wf = workflow(
        "w1",
        vec![t(), node("C", If, None), code_node("X"), code_node("Y"), node("M", Merge, json!({ "mode": "first" })), node("L", If, None), code_node("Done")],
        vec![
            edge("T", "C"),
            edge_on("C", "X", "true"),
            edge_on("C", "Y", "false"),
            edge("X", "M"),
            edge("Y", "M"),
            edge("M", "L"),
            loop_edge("L", "C", "false", 2, Continue),
            edge_on("L", "Done", "true"),
        ],
        None,
    );
    let env = Env::new(vec![wf], "run");
    let last_check = controlled_executor(If);
    let checks = last_check.clone();
    let flow = executor(If, move |ctx| {
        let checks = checks.clone();
        async move {
            if ctx.node.name == "L" {
                return checks.execute(ctx).await;
            }
            let pass = ctx.expression_context().r#loop.map_or(1, |r#loop| r#loop.pass);
            Ok(on(if pass == 1 { "true" } else { "false" }))
        }
    });
    let first = env.boot(execs![flow, scripted(Code, [("X", answers(|_| ok("x pass 1")))])]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let x_seen_by = |index: usize| js(&last_check.call(index).ctx.expression_context().nodes["X"]);
    assert_eq!(x_seen_by(0)["output"], "x pass 1");
    last_check.call(0).resolve(on("false"));
    flush().await;
    assert_eq!(last_check.count(), 2, "pass 2 reached L");
    let live = x_seen_by(1);
    assert_eq!(live["status"], "skipped");
    assert_eq!(live.get("output"), None, "skipped in pass 2: no earlier pass's output");
    let nothing = NodeOutput { found: true, output: None };
    assert_eq!(first.engine.node_output(&run_id, "X").await.unwrap(), nothing);
    first.engine.stop().await.unwrap();

    let read: Rc<RefCell<Value>> = Rc::default();
    let reads = read.clone();
    let check = answers(move |ctx| {
        *reads.borrow_mut() = js(&ctx.expression_context().nodes["X"]);
        on("true")
    });
    let second = env.boot(execs![scripted(If, [("L", check)]), scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(read.borrow()["status"], "skipped");
    assert_eq!(read.borrow().get("output"), None, "after a restart too");
    assert_eq!(second.engine.node_output(&run_id, "X").await.unwrap(), nothing);
}

/// taken at its limit, the source waits on a person gate; Stop fails the pass with loop_limit: not retried, the run fails without an error edge
#[rt::test]
async fn taken_at_its_limit_the_source_waits_on_a_person_gate() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let pushed = Pushes::default();
    let wf = fix_review_of(1, reviewer(json!({ "retry": { "maxTries": 3, "delaySeconds": 0 } })), false);
    let h = create_harness(HarnessOptions { workflows: vec![wf], executors: execs![agent], notifier: Some(pushed.notifier()), ..HarnessOptions::default() });
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(agent.seen(), ["Fix", "Rev", "Fix", "Rev"], "one loop, then the limit");
    let gate = limit_gate(&h, &run_id).await;
    let gate_id = id_of(&gate);
    assert_eq!(gate["question"], "Rev → Fix reached its limit (1).");
    assert_eq!(gate["source"], "loop_limit");
    assert_eq!(gate["edgeId"], "Rev-loop-Fix");
    assert_eq!(gate["nodeId"], "Rev");
    assert_eq!(gate["pass"], 2);
    assert_eq!(gate["decider"], json!({ "kind": "human", "label": "you" }));
    assert_eq!(gate["phase"], "person");
    let choices: Vec<_> = gate["choices"].as_array().unwrap().iter().map(|choice| json!([choice["id"], choice["label"], choice["color"]])).collect();
    assert_eq!(choices, [json!(["allow", "Allow one more loop", "primary"]), json!(["stop", "Stop", "danger"])]);
    assert_eq!(pushed.gate_ids(), [gate_id.as_str()], "the person is pushed");
    let waiting = h.stored(&run_id).await;
    let rev = &waiting["blocks"]["Rev"];
    assert_eq!(rev["status"], "waiting");
    assert_eq!(rev["gateId"], gate_id, "the block names the gate it waits on");
    assert_eq!(rev["waitingOn"]["kind"], "gate");
    assert_eq!(rev["waitingOn"]["loopLimit"], json!({ "edgeId": "Rev-loop-Fix", "handle": "outcome:changes" }));
    assert_eq!(rev["output"]["outcome"], "changes", "its output is kept while it waits");
    assert_eq!(waiting["pendingPersonGates"], 1, "Needs you");
    assert_eq!(waiting["parked"], true, "a loop-limit wait parks the run like any gate");

    let decided = h.decide(&run_id, &gate_id, json!({ "choice": "stop" })).await.unwrap();
    assert!(!decided.already_decided);
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let run = h.seen(&run_id).await;
    let stopped = &run["blocks"]["Rev"];
    assert_eq!(stopped["status"], "failed");
    assert_eq!(stopped["handle"], "error");
    assert_eq!(stopped["error"]["kind"], "loop_limit");
    assert_eq!(stopped["error"]["message"], "Rev → Fix reached its limit (1 loop); stopped.");
    assert_eq!(stopped["attempt"], 1, "never retried");
    assert_eq!(agent.seen(), ["Fix", "Rev", "Fix", "Rev"]);
    assert_eq!(stopped["output"]["outcome"], "changes", "the pass keeps its output");
    assert!(has(&run["error"], "reached its limit"));
    assert_eq!(run["loopCounters"], json!({ "Rev-loop-Fix": 1 }));
    assert_eq!(run.get("loopLimits"), None);
    assert_eq!(run["blocks"]["Done"]["status"], "cancelled", "the failing run cancels what had not run");
    assert_eq!(run["gates"][&gate_id]["decision"]["choice"], "stop");
    assert_eq!(run.get("pendingGates"), None);
}

/// Stop at the limit with an error edge: the failure is handled there
#[rt::test]
async fn stop_at_the_limit_with_an_error_edge() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let code = scripted(Code, []);
    let h = harness(vec![fix_review_of(2, reviewer(json!({})), true)], execs![agent, code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert!(has(&limit_gate(&h, &run_id).await["details"], "Rev fails and its error connection runs"));
    decide_limit(&h, &run_id, "stop").await;
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let run = h.seen(&run_id).await;
    assert_eq!(code.seen(), ["Handle"]);
    assert_eq!(run["blocks"]["Rev"]["error"]["kind"], "loop_limit");
    assert_eq!(run["blocks"]["Rev"]["pass"], 3);
}

/// Allow one more loop raises the edge's limit for the run and takes it; at the new limit the person is asked again
#[rt::test]
async fn allow_one_more_loop_raises_the_edges_limit() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes", "changes", "changes", "approved"]))]);
    let pushed = Pushes::default();
    let h = create_harness(HarnessOptions {
        workflows: vec![fix_review(1)],
        executors: execs![agent, scripted(Code, [])],
        notifier: Some(pushed.notifier()),
        ..HarnessOptions::default()
    });
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let first = id_of(&limit_gate(&h, &run_id).await);
    h.decide(&run_id, &first, json!({ "choice": "allow" })).await.unwrap();
    flush().await;
    assert_eq!(agent.seen(), ["Fix", "Rev", "Fix", "Rev", "Fix", "Rev"], "the loop was taken once more");
    let run = h.seen(&run_id).await;
    assert_eq!(run["loopLimits"], json!({ "Rev-loop-Fix": 2 }));
    assert_eq!(run["loopCounters"], json!({ "Rev-loop-Fix": 2 }));
    assert_eq!(run["blocks"]["Fix"]["pass"], 3);
    assert_eq!(run["blocks"]["Fix"]["loopFeedback"], "Rev says changes (2)", "the feedback is the pass that hit the limit");
    let archived = run["blocks"]["Rev"]["passes"].as_array().unwrap().last().unwrap();
    assert_eq!(archived["status"], "succeeded");
    assert_eq!(archived["handle"], "outcome:changes");
    assert_eq!(archived["gateId"], first, "the pass keeps the loop-limit gate it waited on");
    // At the raised limit: a new gate, its own id; the first stays decided.
    let second = limit_gate(&h, &run_id).await;
    assert_ne!(id_of(&second), first);
    assert_eq!(second["question"], "Rev → Fix reached its limit (2).");
    assert_eq!(second["pass"], 3);
    assert_eq!(h.seen(&run_id).await["gates"][&first]["decision"]["choice"], "allow");
    assert_eq!(pushed.gate_ids().len(), 2);
    decide_limit(&h, &run_id, "allow").await;
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let run = h.seen(&run_id).await;
    assert_eq!(run["loopLimits"], json!({ "Rev-loop-Fix": 3 }));
    assert_eq!(run["blocks"]["Rev"]["handle"], "outcome:approved");
    assert_eq!(run["blocks"]["Done"]["status"], "succeeded");
    let types: Vec<_> = loop_events(&h, &run_id).into_iter().map(|(r#type, _)| r#type).collect();
    assert_eq!(types, ["loop.taken", "loop.limit", "loop.taken", "loop.limit", "loop.taken"]);
}

/// a loop-limit gate nobody decides expires after 7 days: the pass fails loop_limit
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "7 days are 8 million turns of the event loop, over 15 minutes on GitHub's Intel Macs")]
async fn a_loop_limit_gate_nobody_decides_expires() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let h = harness(vec![fix_review(1)], execs![agent]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let gate = id_of(&limit_gate(&h, &run_id).await);
    h.clock.advance(7 * DAY + MIN).await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let run = h.seen(&run_id).await;
    assert_eq!(run["gates"][&gate]["expired"], true);
    assert_eq!(run["blocks"]["Rev"]["error"]["kind"], "loop_limit");
    assert!(has(&run["blocks"]["Rev"]["error"]["message"], "nobody decided"));
}

/// a test run's loop-limit gate is the editor's only: no push, no Needs you
#[rt::test]
async fn a_test_runs_loop_limit_gate_is_the_editors_only() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let pushed = Pushes::default();
    let h = create_harness(HarnessOptions {
        workflows: vec![fix_review(1)],
        executors: execs![agent],
        notifier: Some(pushed.notifier()),
        ..HarnessOptions::default()
    });
    let run_id = h.begin("w1", json!({ "test": true })).await;
    flush().await;
    assert_eq!(limit_gate(&h, &run_id).await["test"], true);
    assert_eq!(pushed.gate_ids().len(), 0);
    assert_eq!(h.seen(&run_id).await.get("pendingPersonGates"), None);
    decide_limit(&h, &run_id, "stop").await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
}

/// a loop-limit wait parks the run: it frees the run cap and its workflow's overlap skip says why; a cancel cancels its gate
#[rt::test]
async fn a_loop_limit_wait_parks_the_run() {
    let working = ["c1", "c2", "c3", "c4"];
    let mut workflows = vec![fix_review(1)];
    workflows.extend(working.map(|id| workflow(id, vec![t(), code_node("Work")], vec![edge("T", "Work")], None)));
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let code = controlled_executor(Code);
    let h = harness(workflows, execs![agent, code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    limit_gate(&h, &run_id).await;
    assert_eq!(h.seen(&run_id).await["parked"], true);
    let mut busy = Vec::new();
    for id in working {
        busy.push(h.begin(id, json!({})).await);
    }
    flush().await;
    assert_eq!(code.count(), 4, "the parked run leaves the whole cap (4) free");
    let skipped = js(&h.run("w1", json!({})).await.unwrap());
    let detail = "previous run is waiting on gate “Rev → Fix reached its limit (1).”";
    assert_eq!(skipped, json!({ "runId": null, "skipped": "overlap", "skipDetail": detail }));
    for index in 0..4 {
        code.call(index).resolve(ok(1));
    }
    for id in &busy {
        h.ended(id).await;
    }
    h.cancel(&run_id).await;
    h.ended(&run_id).await;
    let cancelled = h.seen(&run_id).await;
    assert_eq!(cancelled["status"], "cancelled");
    let gate = gate_id_of(&h, &run_id).await;
    assert_eq!(cancelled["gates"][gate]["cancelled"], true, "cancelling the run cancels its loop-limit gate");
    assert_eq!(cancelled["blocks"]["Rev"]["status"], "cancelled");
}

/// an outer loop that runs a block waiting at an inner loop's limit again cancels that gate; the next pass asks afresh
#[rt::test]
async fn an_outer_loop_cancels_the_gate_of_an_inner_loops_limit() {
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), code_node("X"), node("C", If, None), node("S", Shell, None), node("D", If, None)],
        vec![
            edge("T", "A"),
            edge("A", "X"),
            edge("X", "C"),
            loop_edge("C", "X", "false", 1, Continue),
            edge("A", "S"),
            edge("S", "D"),
            loop_edge("D", "A", "false", 1, Continue),
        ],
        None,
    );
    let flow = scripted(If, [("C", answers(|_| on("false"))), ("D", loops_back(1))]);
    let shell = controlled_executor(Shell);
    let h = harness(vec![wf], execs![scripted(Code, []), flow, shell]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let inner = limit_gate(&h, &run_id).await;
    let inner_id = id_of(&inner);
    assert_eq!(inner["nodeId"], "C");
    // The outer loop runs A again — and C with it.
    shell.call(0).resolve(ok("slow"));
    flush().await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["gates"][&inner_id]["cancelled"], true, "the moot question is cancelled");
    let of_gate = |run: &Value| run["blocks"]["C"]["passes"].as_array().unwrap().iter().find(|pass| pass["gateId"] == inner_id).unwrap().clone();
    let stopped = of_gate(&run);
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(of_gate(&h.stored(&run_id).await).get("interruptedFrom"), None, "its stopping settled");
    assert_eq!(stopped["error"]["kind"], "interrupted");
    assert_eq!(run["loopCounters"]["C-loop-X"], 1, "the outer loop gave the inner one a fresh budget, used once again");
    let again = limit_gate(&h, &run_id).await;
    assert_ne!(id_of(&again), inner_id);
    assert_eq!(again["nodeId"], "C");
    assert_eq!(run["pendingPersonGates"], 1, "only the waiting gate needs the person");
    h.cancel(&run_id).await;
}

/// a run stopped at its loop limit can be retried with a fresh budget, seeded from the latest pass
#[rt::test]
async fn a_run_stopped_at_its_loop_limit_can_be_retried() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes", "changes", "approved"]))]);
    let h = harness(vec![fix_review(1)], execs![agent, scripted(Code, [])]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    decide_limit(&h, &run_id, "stop").await;
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    assert_eq!(agent.seen(), ["Fix", "Rev", "Fix", "Rev"]);
    let retried = h.run_to_end("w1", json!({ "retryOf": run_id })).await.run;
    assert_eq!(retried["status"], "succeeded");
    assert_eq!(agent.seen()[4..], ["Rev"], "Fix's latest pass is reused; only the failed review runs again");
    assert_eq!(retried.get("loopCounters"), None, "the counters start at 0");
    assert_eq!(retried.get("loopLimits"), None, "a raised limit is not carried over");
    assert_eq!(retried.get("gates"), None, "gates are never seeded");
    assert_eq!(retried["blocks"]["Fix"].get("pass"), None);
    assert_eq!(retried["blocks"]["Fix"].get("passes"), None, "a seed carries the latest pass only");
    assert_eq!(retried["blocks"]["Rev"]["handle"], "outcome:approved");
}

/// a retry never seeds a block that ended on a loop handle: its loop decides again
#[rt::test]
async fn a_retry_never_seeds_a_block_that_ended_on_a_loop_handle() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["approved"]))]);
    let h = harness(vec![fix_review(2)], execs![agent, scripted(Code, [])]);
    let run_id = h.run_to_end("w1", json!({})).await.run_id;
    // The record of a run that ended (cancelled) right as Rev finished on its loop handle.
    rewrite_json(&h.run_store, &run_id, |stored| {
        stored["status"] = "cancelled".into();
        stored["blocks"]["Rev"]["handle"] = "outcome:changes".into();
        stored["blocks"]["Done"]["status"] = "cancelled".into();
    });
    let retried = h.run_to_end("w1", json!({ "retryOf": run_id })).await.run;
    assert_eq!(agent.seen(), ["Fix", "Rev", "Rev"], "Fix is reused, Rev runs again");
    assert_eq!(retried["blocks"]["Rev"]["handle"], "outcome:approved");
    assert_eq!(retried["status"], "succeeded");
}

/// a run that ends as a source finishes on its loop handle takes no loop
#[rt::test]
async fn a_run_that_ends_as_a_source_finishes_takes_no_loop() {
    // Its answer is ready as the run is cancelled.
    let rev = answers_async(|ctx| async move {
        let ended = Deferred::new();
        let aborted = ended.clone();
        ctx.signal.on_abort(move |_| {
            aborted.resolve(());
        });
        ended.promise().await;
        Ok(ok_on(json!({ "text": "again" }), "outcome:changes"))
    });
    let agent = scripted(Agent, [("Rev", rev)]);
    let h = harness(vec![fix_review(2)], execs![agent]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(agent.seen(), ["Fix", "Rev"]);
    h.cancel(&run_id).await;
    h.ended(&run_id).await;
    let cancelled = h.seen(&run_id).await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["blocks"]["Rev"]["handle"], "outcome:changes");
    assert_eq!(cancelled.get("loopCounters"), None);
    assert_eq!(cancelled["blocks"]["Fix"].get("pass"), None);
}

/// an outer loop gives the loops inside it a fresh budget
#[rt::test]
async fn an_outer_loop_gives_the_loops_inside_it_a_fresh_budget() {
    let (_, inner_visits) = counter();
    // Each outer pass: the inner check loops once, then passes.
    let inner = answers(move |_| on(if inner_visits() % 2 == 1 { "false" } else { "true" }));
    let flow = scripted(If, [("InnerCheck", inner), ("OuterCheck", loops_back(1))]);
    let code = scripted(Code, []);
    let wf = workflow(
        "w1",
        vec![t(), code_node("Outer"), code_node("Inner"), node("InnerCheck", If, None), node("OuterCheck", If, None), code_node("Done")],
        vec![
            edge("T", "Outer"),
            edge("Outer", "Inner"),
            edge("Inner", "InnerCheck"),
            loop_edge("InnerCheck", "Inner", "false", 1, Continue),
            edge_on("InnerCheck", "OuterCheck", "true"),
            loop_edge("OuterCheck", "Outer", "false", 1, Continue),
            edge_on("OuterCheck", "Done", "true"),
        ],
        None,
    );
    let h = harness(vec![wf], execs![code, flow]);
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["status"], "succeeded", "{}", run["error"]);
    assert_eq!(code.seen(), ["Outer", "Inner", "Inner", "Outer", "Inner", "Inner", "Done"]);
    assert_eq!(run["loopCounters"], json!({ "InnerCheck-loop-Inner": 1, "OuterCheck-loop-Outer": 1 }));
    assert_eq!(run["blocks"]["Inner"]["pass"], 4);
    assert_eq!(run["blocks"]["Outer"]["pass"], 2);
}

/// blocks of the reset set still running are stopped and run again; branches outside it go on
#[rt::test]
async fn blocks_of_the_reset_set_still_running_are_stopped_and_run_again() {
    let code = controlled_executor(Code);
    let flow = scripted(If, [("Check", loops_back(1))]);
    let wf = workflow(
        "w1",
        vec![
            t(),
            code_node("A"),
            code_node("Slow"),
            node("Check", If, None),
            node("M", Merge, json!({ "mode": "all" })),
            code_node("Side"),
            code_node("Done"),
        ],
        vec![
            edge("T", "A"),
            edge("A", "Slow"),
            edge("A", "Check"),
            loop_edge("Check", "A", "false", 2, Continue),
            edge_on("Check", "M", "true"),
            edge("Slow", "M"),
            edge("M", "Done"),
            edge("T", "Side"),
        ],
        None,
    );
    let h = harness(vec![wf], execs![code, flow]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let calls = |name: &str| code.calls.borrow().iter().filter(|call| call.ctx.node.name == name).cloned().collect::<Vec<_>>();
    calls("A")[0].resolve(ok("a1"));
    flush().await;
    // Slow is running, Check took the loop: Slow is stopped, A runs again; Side is untouched.
    assert!(calls("Slow")[0].ctx.signal.aborted());
    assert!(!calls("Side")[0].ctx.signal.aborted());
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["Slow"]["pass"], 2);
    assert_eq!(run["blocks"]["Slow"]["passes"][0]["status"], "cancelled");
    assert_eq!(run["blocks"]["Slow"]["passes"][0]["error"]["kind"], "interrupted");
    assert_eq!(run["status"], "running", "the stopped pass does not fail the run");
    calls("A")[1].resolve(ok("a2"));
    flush().await;
    assert_eq!(calls("Slow").len(), 2, "Slow's next pass started once A's finished");
    calls("Slow")[1].resolve(ok("slow2"));
    flush().await;
    calls("Side")[0].resolve(ok("side"));
    flush().await;
    calls("Done")[0].resolve(ok("done"));
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["Side"].get("pass"), None);
    assert_eq!(run["blocks"]["M"]["output"], json!({ "Check": null, "Slow": "slow2" }), "the merge read the latest passes");
}

/// child-run ids, attempt directories and output files are unique across passes
#[rt::test]
async fn child_run_ids_attempt_directories_and_output_files_are_unique() {
    let dirs: Rc<RefCell<Vec<String>>> = Rc::default();
    let attempts: Rc<RefCell<Vec<i64>>> = Rc::default();
    let (_, work_calls) = counter();
    let (writes, counts) = (dirs.clone(), attempts.clone());
    let work = answers_async(move |ctx| {
        let (flaky, writes, counts) = (work_calls() == 2, writes.clone(), counts.clone());
        async move {
            if flaky {
                return Ok(boom("flaky"));
            }
            let dir = ctx.attempt_dir().await?;
            writes.borrow_mut().push(dir);
            counts.borrow_mut().push(ctx.attempt);
            // Large: spilled to the attempt's output file.
            Ok(ok("x".repeat(70 * 1024)))
        }
    });
    let child = workflow("w2", vec![t(), code_node("Leaf")], vec![edge("T", "Leaf")], None);
    let parent = workflow(
        "w1",
        vec![
            t(),
            node_with("Work", Code, json!({}), json!({ "retry": { "maxTries": 2, "delaySeconds": 0 } })),
            node("Sub", WorkflowNodeType::Workflow, json!({ "workflowId": "w2" })),
            node("Check", If, None),
        ],
        vec![edge("T", "Work"), edge("Work", "Sub"), edge("Sub", "Check"), loop_edge("Check", "Work", "false", 2, Continue)],
        None,
    );
    let h = harness(vec![parent, child], execs![scripted(Code, [("Work", work)]), scripted(If, [("Check", loops_back(2))])]);
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["status"], "succeeded", "{}", run["error"]);
    assert_eq!(*attempts.borrow(), [1, 3, 4], "pass 2 retried once (attempt 2 failed, 3 ran): storage counts on");
    assert_eq!(dirs.borrow().iter().collect::<HashSet<_>>().len(), 3);
    let work = &run["blocks"]["Work"];
    assert_eq!(work["attempt"], 1, "the block's own attempt counts within its pass");
    assert_eq!(pluck(&work["passes"], "attempt"), [1, 2]);
    let sub = &run["blocks"]["Sub"];
    let mut children: Vec<_> = pluck(&sub["passes"], "childRunId").iter().map(text).collect();
    children.push(text(&sub["childRunId"]));
    assert_eq!(children.iter().collect::<HashSet<_>>().len(), 3, "each pass started its own child run");
    for id in &children {
        assert!(h.run_store.exists(id).await.unwrap(), "every child run is on record");
    }
    let files = h.run_store.files.borrow().keys().filter(|path| path.contains("/Work/")).count();
    assert_eq!(files, 3, "each pass's large output has its own file");
    for pass in work["passes"].as_array().unwrap() {
        assert_eq!(pass.get("outputFile"), None, "no file path on the wire");
        assert_eq!(pass["outputTruncated"], true);
    }
}

/// a disabled block passing through on its loop's handle never takes the loop
#[rt::test]
async fn a_disabled_block_never_takes_the_loop() {
    let rev = agent_node("Rev", json!({ "outcomes": [{ "id": "changes" }, { "id": "approved" }] }), json!({ "disabled": true }));
    let agent = scripted(Agent, []);
    let h = harness(vec![fix_review_of(2, rev, false)], execs![agent, scripted(Code, [])]);
    let run = h.run_to_end("w1", json!({})).await.run;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(agent.seen(), ["Fix"], "Fix ran once; the disabled review did not loop it");
    assert_eq!(run["blocks"]["Rev"]["handle"], "outcome:changes");
    assert_eq!(run.get("loopCounters"), None);
    assert_eq!(run.get("gates"), None, "no loop-limit gate either");
    let warnings = run["blocks"]["Rev"]["warnings"].as_array().expect("warnings");
    assert!(warnings.iter().any(|warning| has(warning, "loop back to Fix is not taken")));
    assert_eq!(run["blocks"]["Done"]["status"], "skipped");
}

/// a single-block test never takes a loop edge
#[rt::test]
async fn a_single_block_test_never_takes_a_loop_edge() {
    let agent = scripted(Agent, [("Rev", reviewing("Rev", &["changes"]))]);
    let h = harness(vec![fix_review(2)], execs![agent]);
    let run_id = h.engine.test_node("w1", "Rev").await.unwrap().run_id.unwrap();
    h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["Rev"]["status"], "succeeded");
    assert_eq!(run.get("loopCounters"), None);
}

/// a trigger-less workflow's root can be a loop target: it starts again on its next pass
#[rt::test]
async fn a_trigger_less_workflows_root_can_be_a_loop_target() {
    let code = scripted(Code, []);
    let edges = vec![edge("Root", "Check"), loop_edge("Check", "Root", "false", 1, Continue)];
    let wf = workflow("w1", vec![code_node("Root"), node("Check", If, None)], edges, None);
    let h = harness(vec![wf], execs![code, scripted(If, [("Check", loops_back(1))])]);
    let run = h.run_to_end("w1", json!({ "input": { "go": 1 } })).await.run;
    assert_eq!(run["status"], "succeeded", "{}", run["error"]);
    assert_eq!(code.seen(), ["Root", "Root"]);
    assert_eq!(run["blocks"]["Root"]["output"]["input"], json!({ "go": 1 }), "it reads the run's input on every pass");
}

// Restart safety

/// How one execution of a [`LongRunning`] block began and ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Execution {
    resumed: bool,
    aborted_at_start: bool,
    ended: Option<&'static str>,
}
/// A "shell" block that persists a process wait and runs until stopped; it records how each execution began and ended.
#[derive(Clone)]
struct LongRunning {
    executor: Rc<FnExecutor>,
    log: Rc<RefCell<Vec<Execution>>>,
    finish: Rc<RefCell<Vec<Deferred<NodeResult>>>>,
}
fn long_running() -> LongRunning {
    let log: Rc<RefCell<Vec<Execution>>> = Rc::default();
    let finish: Rc<RefCell<Vec<Deferred<NodeResult>>>> = Rc::default();
    let (logs, finishes) = (log.clone(), finish.clone());
    let executor = executor(Shell, move |ctx| {
        let (logs, finishes) = (logs.clone(), finishes.clone());
        async move {
            let index = logs.borrow().len();
            logs.borrow_mut().push(Execution { resumed: ctx.resume_from.is_some(), aborted_at_start: ctx.signal.aborted(), ended: None });
            if ctx.resume_from.is_none() {
                let attempt_dir = ctx.attempt_dir().await?;
                let deadline = "2026-09-28T12:00:00.000Z";
                let process = json!({ "kind": "process", "pid": 4242, "starttime": 1, "attemptDir": attempt_dir, "deadlineAt": deadline });
                ctx.set_waiting_on(wait_on(process)).await?;
            }
            let ends = Deferred::new();
            finishes.borrow_mut().push(ends.clone());
            if ctx.signal.aborted() {
                ends.resolve(NodeResult::Cancelled);
            } else {
                let ends = ends.clone();
                ctx.signal.on_abort(move |_| {
                    ends.resolve(NodeResult::Cancelled);
                });
            }
            let result = ends.promise().await;
            logs.borrow_mut()[index].ended = Some(if matches!(result, NodeResult::Cancelled) { "cancelled" } else { "succeeded" });
            let _ = ctx.set_waiting_on(None).await;
            Ok(result)
        }
    });
    LongRunning { executor, log, finish }
}

/// Holds every save, lets `loop_taken` take the loop, stops the engine, then lets the saves go: the reset is on disk, and nothing was stopped.
async fn stop_mid_reset(h: &Harness, store: &InMemoryRunStore, loop_taken: impl FnOnce()) {
    let saves = Hold::default();
    saves.hold_saves(store);
    saves.hold();
    loop_taken();
    flush().await;
    let engine = h.engine.clone();
    let stopping: Promise<Result<()>> = rt::spawn(async move { engine.stop().await });
    saves.release();
    stopping.await.unwrap();
}

/// between passes: the counters, passes and the next pass's wait resume where they were
#[rt::test]
async fn between_passes_the_state_resumes_where_it_was() {
    let (reviews, next) = counter();
    let review = || {
        let next = next.clone();
        let rev = answers(move |_| {
            let round = next();
            ok_on(json!({ "text": "r", "summary": format!("round {round}") }), if round == 1 { "outcome:changes" } else { "outcome:approved" })
        });
        scripted(Agent, [("Rev", rev)])
    };
    let wf = workflow(
        "w1",
        vec![t(), node("W", Wait, json!({ "kind": "duration", "minutes": 1 })), reviewer(json!({})), code_node("Done")],
        vec![edge("T", "W"), edge("W", "Rev"), edge_on("Rev", "Done", "outcome:approved"), loop_edge("Rev", "W", "outcome:changes", 2, Continue)],
        None,
    );
    let env = Env::new(vec![wf], "run");
    let first = env.boot(execs![review(), scripted(Code, [])]);
    let run_id = first.begin("w1", json!({})).await;
    first.clock.advance(60_000).await;
    let stored = first.stored(&run_id).await;
    assert_eq!(stored["blocks"]["W"]["pass"], 2, "the loop was taken");
    assert_eq!(stored["blocks"]["W"]["status"], "waiting");
    assert_eq!(stored["blocks"]["W"]["loopFeedback"], "round 1");
    assert_eq!(stored["loopCounters"], json!({ "Rev-loop-W": 1 }));
    first.engine.stop().await.unwrap();

    let second = env.boot(execs![review(), scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    second.clock.advance(60_000).await;
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    let stored = second.stored(&run_id).await;
    assert_eq!(reviews.get(), 2);
    assert_eq!(stored["loopCounters"], json!({ "Rev-loop-W": 1 }));
    assert_eq!(stored["blocks"]["W"]["passes"].as_array().unwrap().len(), 1);
    assert_eq!(stored["blocks"]["Rev"]["passes"][0]["handle"], "outcome:changes");
    assert_eq!(stored["blocks"]["Done"]["status"], "succeeded");
}

/// at a loop's limit: the gate is re-awaited (not re-pushed) after a restart, and Allow then loops on
#[rt::test]
async fn at_a_loops_limit_the_gate_is_re_awaited_after_a_restart() {
    let pushed = Pushes::default();
    let mut env = Env::new(vec![fix_review(1)], "run");
    env.0.notifier = Some(pushed.notifier());
    let rev = reviewing("Rev", &["changes", "changes", "approved"]);
    let first = env.boot(execs![scripted(Agent, [("Rev", rev.clone())]), scripted(Code, [])]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let gate = id_of(&limit_gate(&first, &run_id).await);
    assert_eq!(pushed.gate_ids().len(), 1);
    first.engine.stop().await.unwrap();

    let agent = scripted(Agent, [("Rev", rev)]);
    let second = env.boot(execs![agent, scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(id_of(&limit_gate(&second, &run_id).await), gate, "the same gate");
    assert_eq!(pushed.gate_ids().len(), 1, "the person is not pushed again");
    assert!(agent.seen().is_empty(), "the waiting block's executor is not resumed");
    second.decide(&run_id, &gate, json!({ "choice": "allow" })).await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(agent.seen(), ["Fix", "Rev"], "the loop ran once more");
    let run = second.seen(&run_id).await;
    assert_eq!(run["loopLimits"], json!({ "Rev-loop-Fix": 2 }));
    assert_eq!(run["blocks"]["Fix"]["loopFeedback"], "Rev says changes (2)", "the feedback survives the restart (the output is reloaded)");
    assert_eq!(run["blocks"]["Rev"]["handle"], "outcome:approved");
}

/// at a loop's limit: a restart before the gate's record was stored opens that same gate, then pushes
#[rt::test]
async fn at_a_loops_limit_a_restart_before_the_gates_record_opens_that_same_gate() {
    let pushed = Pushes::default();
    let mut env = Env::new(vec![fix_review(1)], "run");
    let rev = reviewing("Rev", &["changes", "changes"]);
    let first = env.boot(execs![scripted(Agent, [("Rev", rev.clone())])]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let gate = id_of(&limit_gate(&first, &run_id).await);
    first.engine.stop().await.unwrap();
    // The record as the block's finish left it, before `open_person_gate` stored the gate.
    rewrite_json(&env.runs(), &run_id, |stored| forget(stored, &["gates", "gateNotices", "pendingGates", "pendingPersonGates"]));

    env.0.notifier = Some(pushed.notifier());
    let second = env.boot(execs![scripted(Agent, [("Rev", rev)])]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(id_of(&limit_gate(&second, &run_id).await), gate, "the id persisted with the wait");
    assert_eq!(pushed.gate_ids().len(), 1);
    assert_eq!(second.stored(&run_id).await["pendingPersonGates"], 1);
    second.decide(&run_id, &gate, json!({ "choice": "stop" })).await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "failed");
    assert_eq!(second.seen(&run_id).await["blocks"]["Rev"]["error"]["kind"], "loop_limit");
}

/// mid-reset: a reset saved before its running blocks were stopped stops them after the restart, then runs their next pass
#[rt::test]
async fn mid_reset_the_running_blocks_are_stopped_after_the_restart() {
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), node("Long", Shell, None), node("Check", If, None), node("M", Merge, json!({ "mode": "all" }))],
        vec![
            edge("T", "A"),
            edge("A", "Long"),
            edge("A", "Check"),
            loop_edge("Check", "A", "false", 2, Continue),
            edge_on("Check", "M", "true"),
            edge("Long", "M"),
        ],
        None,
    );
    let env = Env::new(vec![wf], "run");
    let long = long_running();
    let check_gate = controlled_executor(If);
    let first = env.boot(execs![scripted(Code, []), long.executor, check_gate]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(long.log.borrow().len(), 1, "Long is running");
    // Check takes the loop while every save is held: the reset is recorded, nothing is stopped yet…
    stop_mid_reset(&first, &env.runs(), || check_gate.call(0).resolve(on("false"))).await;
    assert_eq!(long.log.borrow()[0].ended, None, "…and a stopping engine stops nothing");
    let stored = first.stored(&run_id).await;
    assert_eq!(stored["blocks"]["Long"]["pass"], 2);
    assert_eq!(stored["blocks"]["Long"]["passes"][0]["interruptedFrom"]["kind"], "process", "the stopped pass's wait is on disk");

    let second = env.boot(execs![scripted(Code, []), long.executor, scripted(If, [("Check", answers(|_| on("true")))])]);
    second.engine.resume().await.unwrap();
    flush().await;
    // The restart resumed the stopped pass's wait under an aborted signal first…
    assert_eq!(long.log.borrow()[1], Execution { resumed: true, aborted_at_start: true, ended: Some("cancelled") });
    // …then Long's next pass ran fresh.
    assert_eq!(long.log.borrow().len(), 3);
    assert_eq!(long.log.borrow()[2], Execution::default());
    let stored = second.stored(&run_id).await;
    assert_eq!(stored["blocks"]["Long"]["passes"][0].get("interruptedFrom"), None, "settled");
    let last = long.finish.borrow()[2].clone();
    last.resolve(ok("long 2"));
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(second.seen(&run_id).await["blocks"]["M"]["output"], json!({ "Check": null, "Long": "long 2" }));
}

/// mid-reset: a reviewer gate's stopped pass interrupts its reviewer's turn after the restart, then cancels its gate
#[rt::test]
async fn mid_reset_a_reviewer_gates_stopped_pass_interrupts_its_reviewer() {
    let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": "Review." }, "chain": chain(), "maxMinutes": 30 });
    let gate = node("G", Gate, json!({ "question": "Ship?", "decider": decider }));
    let wf = workflow(
        "w1",
        vec![t(), code_node("A"), gate, node("Check", If, None), node("M", Merge, json!({ "mode": "all" }))],
        vec![
            edge("T", "A"),
            edge("A", "G"),
            edge("A", "Check"),
            loop_edge("Check", "A", "false", 2, Continue),
            edge_on("Check", "M", "true"),
            edge_on("G", "M", "choice:approve"),
        ],
        None,
    );
    let env = Env::new(vec![wf], "run");
    let first_agent = controlled_executor(Agent);
    let check_gate = controlled_executor(If);
    let first_gate = create_gate_executor(GateExecutorOptions { agent: Some(first_agent.clone()) });
    let first = env.boot(execs![scripted(Code, []), first_gate, check_gate]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let reviewer = first_agent.call(0);
    reviewer.ctx.update(of(json!({ "sessionId": "rev-1" })));
    let watching = json!({
        "kind": "agent",
        "sessionId": "rev-1",
        "commandId": "cmd-1",
        "command": "turn",
        "baseline": null,
        "deadlineAt": "2026-09-28T11:00:00.000Z",
        "phase": "watching",
        "state": { "v": 1 },
    });
    reviewer.ctx.set_waiting_on(wait_on(watching)).await.unwrap();
    flush().await;
    let first_gate_id = text(&first.seen(&run_id).await["blocks"]["G"]["gateId"]);
    stop_mid_reset(&first, &env.runs(), || check_gate.call(0).resolve(on("false"))).await;
    let stored = first.stored(&run_id).await;
    let interrupted = &stored["blocks"]["G"]["passes"][0]["interruptedFrom"];
    assert_eq!(interrupted["kind"], "gate");
    assert_eq!(interrupted["agent"]["sessionId"], "rev-1", "the stopped pass's reviewer state is on disk");

    let agent = controlled_executor(Agent);
    let second_gate = create_gate_executor(GateExecutorOptions { agent: Some(agent.clone()) });
    let second = env.boot(execs![scripted(Code, []), second_gate, scripted(If, [("Check", answers(|_| on("true")))])]);
    second.engine.resume().await.unwrap();
    flush().await;
    let resumed = agent.calls.borrow().iter().find(|call| matches!(call.ctx.resume_from, Some(WaitingOn::Agent(_)))).cloned();
    let stopped = resumed.expect("the stopped pass's reviewer is resumed once more…");
    assert_eq!(js(&stopped.ctx.resume_from)["sessionId"], "rev-1");
    assert!(stopped.ctx.signal.aborted(), "…under an aborted signal: its turn is interrupted");
    // The agent executor's cancel ends that turn.
    stopped.resolve(NodeResult::Cancelled);
    flush().await;
    assert_eq!(second.seen(&run_id).await["gates"][&first_gate_id]["cancelled"], true, "its gate is cancelled");
    assert_eq!(second.stored(&run_id).await["blocks"]["G"]["passes"][0].get("interruptedFrom"), None, "settled");
    second.cancel(&run_id).await;
}

// Gates inside loops

/// Fix → G (a gate); G.reject ↺ Fix; G.approve → Done.
fn fix_gate(decider: Option<Value>, session: WorkflowLoopSessionMode) -> Rc<Workflow> {
    let mut config = json!({ "question": "Ship pass {{ loop.pass }}?" });
    if let Some(decider) = decider {
        config["decider"] = decider;
    }
    workflow(
        "w1",
        vec![t(), code_node("Fix"), node("G", Gate, config), code_node("Done")],
        vec![edge("T", "Fix"), edge("Fix", "G"), edge_on("G", "Done", "choice:approve"), loop_edge("G", "Fix", "choice:reject", 2, session)],
        None,
    )
}
/// `(await engine.gates.list(query)).gates`.
async fn listed(h: &Harness, include_decided: bool) -> Vec<Value> {
    let query = if include_decided { json!({ "includeDecided": true }) } else { json!({}) };
    js(&h.engine.gates().list(of(query)).await.unwrap())["gates"].as_array().cloned().unwrap()
}

/// a gate the loop runs again opens a new gate with its own decision; the earlier one stays decided; only the waiting one needs the person
#[rt::test]
async fn a_gate_the_loop_runs_again_opens_a_new_gate() {
    let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let sees = seen.clone();
    let fix = answers(move |ctx| {
        sees.borrow_mut().push(ctx.expression_context().r#loop.and_then(|r#loop| r#loop.feedback));
        ok("fixed")
    });
    let code = scripted(Code, [("Fix", fix)]);
    let h = harness(vec![fix_gate(None, Continue)], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let first = listed(&h, false).await.remove(0);
    let first_id = id_of(&first);
    assert_eq!(first["question"], "Ship pass 1?");
    h.decide(&run_id, &first_id, json!({ "choice": "reject", "comment": "add a test" })).await.unwrap();
    flush().await;
    assert_eq!(*seen.borrow(), [None, Some("Reject: add a test".to_owned())], "the gate's choice label and comment are the loop's feedback");
    let mut waiting = listed(&h, false).await;
    assert_eq!(waiting.len(), 1, "only the waiting gate is listed");
    let second = waiting.remove(0);
    let second_id = id_of(&second);
    assert_ne!(second_id, first_id);
    assert_eq!(second["question"], "Ship pass 2?");
    assert_eq!(second["pass"], 2);
    let run = h.seen(&run_id).await;
    assert_eq!(run["pendingPersonGates"], 1);
    assert_eq!(run["gates"][&first_id]["decision"]["choice"], "reject", "the earlier pass's gate keeps its decision");
    let block = &run["blocks"]["G"];
    assert_eq!(block["gateId"], second_id);
    assert_eq!(block["passes"][0]["gateId"], first_id);
    assert_eq!(block["passes"][0]["output"]["comment"], "add a test");
    let with_history: Vec<_> = listed(&h, true).await.iter().map(|gate| (gate["pass"].as_i64().unwrap_or(1), gate["decision"]["choice"].clone())).collect();
    assert_eq!(with_history, [(1, json!("reject")), (2, Value::Null)]);
    h.decide(&run_id, &second_id, json!({ "choice": "approve" })).await.unwrap();
    assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    assert_eq!(code.seen(), ["Fix", "Fix", "Done"]);
    assert_eq!(h.seen(&run_id).await.get("pendingGates"), None);
}

/// a reviewer-agent decider the loop runs again follows the loop's session option (continue, new)
#[rt::test]
async fn a_reviewer_agent_decider_follows_the_loops_session_option() {
    for (session, mode, next_chat) in [(Continue, LoopTurnMode::Continue, "rev-1"), (New, LoopTurnMode::New, "rev-2")] {
        let agent = controlled_executor(Agent);
        let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": "Review the fix." }, "chain": chain() });
        let gate_executor = create_gate_executor(GateExecutorOptions { agent: Some(agent.clone()) });
        let h = harness(vec![fix_gate(Some(decider), session)], execs![scripted(Code, []), gate_executor]);
        let run_id = h.begin("w1", json!({})).await;
        flush().await;
        let first = agent.call(0);
        assert!(first.ctx.r#loop.is_none(), "its first pass is no loop's");
        first.ctx.update(of(json!({ "sessionId": "rev-1" })));
        flush().await;
        let gate = id_of(&listed(&h, false).await[0]);
        h.decide_as(&run_id, &gate, json!({ "choice": "reject", "comment": "missing test" }), &agent_principal("rev-1")).await.unwrap();
        first.resolve(ok(json!({})));
        flush().await;
        assert_eq!(agent.count(), 2, "the gate's next pass asks its reviewer again");
        let second = agent.call(1);
        let r#loop = second.ctx.r#loop.as_ref().expect("the reviewer gets the gate's loop context");
        assert_eq!(r#loop.session, session);
        assert_eq!(r#loop.pass, 2);
        assert!(!r#loop.target);
        assert_eq!(previous_session_id(r#loop).as_deref(), Some("rev-1"), "a continue goes on in the previous pass's reviewer chat");
        assert_eq!(js(&r#loop.previous)["output"]["choice"], "reject");
        assert_eq!(js(&*second.ctx.node)["config"]["session"]["kind"], "new", "the loop, not the block's session, picks the chat");
        let turn = loop_template(Some(r#loop), mode, "Review the fix.", "abcdefabcdef");
        if session == New {
            assert!(turn.contains("The gate's decision then (by Reviewer agent (claude)): `reject`: missing test"), "{turn}");
        } else {
            assert!(turn.starts_with("Workflow loop: pass 2 of up to 3. The earlier steps ran again"), "{turn}");
        }
        let again = id_of(&listed(&h, false).await[0]);
        assert_ne!(again, gate);
        second.ctx.update(of(json!({ "sessionId": next_chat })));
        flush().await;
        h.decide_as(&run_id, &again, json!({ "choice": "approve", "comment": "good now" }), &agent_principal(next_chat)).await.unwrap();
        second.resolve(ok(json!({})));
        assert_eq!(h.ended(&run_id).await["status"], "succeeded");
    }
}
