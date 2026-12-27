//! Port of apps/daemon/src/workflows/loops/state.test.ts
use crate::workflows::test_kit::{code_node, has, js, loop_edge, of, t};
use crate::workflows::testing::fakes::{edge, edge_on, node, workflow};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowBlockStatus as Status, WorkflowEdge};
use orq_config_3::config_pkg::WorkflowLoopSessionMode;
use orq_workflows_1::workflows::contracts::{PersistedBlockState, PersistedRun};
use orq_workflows_2::workflows::loops::limit::{
    LOOP_LIMIT_CHOICES, LoopLimitEnd, LoopLimitFacts, LoopLimitInput, loop_limit_details, loop_limit_error, loop_limit_question,
};
use orq_workflows_2::workflows::loops::state::{
    LoopEdge, LoopReset, LoopResetInput, apply_loop_reset, loop_count, loop_edge_taken, loop_feedback_of, loop_limit, loop_namespace,
    node_loop_context, pending_interruptions, settle_interrupted_pass, storage_attempt,
};
use rt::json::{Value, spread};
use serde_json::json;
use std::rc::Rc;

const NOW: &str = "2026-09-28T10:30:00.000Z";

fn back(source: &str, target: &str) -> WorkflowEdge {
    loop_edge(source, target, "false", 2, WorkflowLoopSessionMode::Continue)
}

/// T → A → B → Check(if); Check.false ↺ A; Check.true → Done; T → Side.
fn def() -> Rc<Workflow> {
    workflow(
        "w1",
        vec![t(), code_node("A"), code_node("B"), node("Check", If, None), code_node("Done"), code_node("Side")],
        vec![edge("T", "A"), edge("A", "B"), edge("B", "Check"), back("Check", "A"), edge_on("Check", "Done", "true"), edge("T", "Side")],
        None,
    )
}

/// A finished code block; a `null` in `patch` takes the key away.
fn block(node_id: &str, patch: Value) -> PersistedBlockState {
    let mut block = json!({
        "nodeId": node_id, "name": node_id, "type": "code", "status": "succeeded", "attempt": 1,
        "startedAt": "2026-09-28T10:00:00.000Z", "endedAt": "2026-09-28T10:01:00.000Z",
    });
    let fields = block.as_object_mut().unwrap();
    spread(fields, &patch);
    for key in ["startedAt", "endedAt"] {
        if fields[key].is_null() {
            fields.shift_remove(key);
        }
    }
    of(block)
}

fn run<const N: usize>(definition: &Rc<Workflow>, blocks: [PersistedBlockState; N]) -> PersistedRun {
    let summary = of(json!({
        "id": "run-1", "workflowId": definition.id, "workflowName": definition.name, "status": "running", "trigger": { "kind": "manual" },
        "test": false, "queuedAt": "2026-09-28T10:00:00.000Z",
    }));
    let payload = of(json!({ "kind": "manual", "input": null }));
    let blocks = blocks.into_iter().map(|block| (block.node_id.clone(), block)).collect();
    PersistedRun { blocks, ..PersistedRun::new(summary, definition.clone(), Some(payload)) }
}
fn no_blocks() -> PersistedRun {
    run(&def(), [])
}
fn counts(entries: &[(&str, i64)]) -> Option<IndexMap<String, i64>> {
    Some(entries.iter().map(|(id, count)| ((*id).to_owned(), *count)).collect())
}

/// `applyLoopReset` of the loop edge `source` takes on `false`.
fn reset(run: &mut PersistedRun, def: &Workflow, source: &str, in_flight: &[&str], feedback: Option<&str>) -> LoopReset {
    let taken = loop_edge_taken(def, source, Some("false")).expect("a loop edge");
    let in_flight: IndexSet<String> = in_flight.iter().map(|id| (*id).to_owned()).collect();
    let feedback = feedback.map(str::to_owned);
    apply_loop_reset(LoopResetInput { run, def, edge: &taken, source_id: source, in_flight: &in_flight, feedback, now: NOW })
}

/// loopEdgeTaken finds a handle's loop edge (never from error); count and limit read the run
#[test]
fn loop_edge_taken_count_and_limit() {
    let d = def();
    let taken = loop_edge_taken(&d, "Check", Some("false")).expect("a loop edge");
    assert_eq!(taken.id, "Check-loop-A");
    assert!(loop_edge_taken(&d, "Check", Some("true")).is_none());
    assert!(loop_edge_taken(&d, "Check", None).is_none());
    assert!(loop_edge_taken(&d, "B", Some("success")).is_none());
    assert_eq!(loop_count(&no_blocks(), &taken.id), 0);
    assert_eq!(loop_count(&PersistedRun { loop_counters: counts(&[(&taken.id, 2)]), ..no_blocks() }, &taken.id), 2);
    assert_eq!(loop_limit(&no_blocks(), &taken), 2);
    assert_eq!(loop_limit(&PersistedRun { loop_limits: counts(&[(&taken.id, 4)]), ..no_blocks() }, &taken), 4, "a raised limit");
    assert_eq!(loop_limit(&PersistedRun { loop_limits: counts(&[(&taken.id, 1)]), ..no_blocks() }, &taken), 2, "never below maxLoops");
}

/// the reset set gets new passes: archived, attempts counted on, the target's feedback; the rest untouched
#[test]
fn the_reset_set_gets_new_passes() {
    let d = def();
    let process = json!({ "kind": "process", "pid": 7, "starttime": 1, "attemptDir": "/runs/B/1", "deadlineAt": NOW });
    let mut r = run(
        &d,
        [
            block("T", json!({ "type": "trigger.manual" })),
            block("A", json!({ "attempt": 2, "output": { "a": 1 }, "outputFile": "/runs/A/2/output.json" })),
            block("B", json!({ "status": "running", "endedAt": null, "waitingOn": process })),
            block("Check", json!({ "type": "if", "handle": "false", "output": null })),
            block("Done", json!({ "status": "pending", "attempt": 0, "startedAt": null, "endedAt": null })),
            block("Side", json!({ "status": "running", "endedAt": null })),
        ],
    );
    let result = reset(&mut r, &d, "Check", &["B", "Check", "Side"], Some("try again"));
    assert_eq!(result.reset, ["A", "B", "Check", "Done"]);
    assert_eq!(result.interrupt, ["B"], "the source's own execution is ending; Side is outside the set");
    assert_eq!(result.unfinished, ["B"]);
    assert_eq!(r.loop_counters, counts(&[("Check-loop-A", 1)]));

    let a = &r.blocks["A"];
    assert_eq!(a.status, Status::Pending);
    assert_eq!(a.pass, Some(2));
    assert_eq!(a.attempt, 0);
    assert_eq!(a.pass_attempt_base, Some(2), "storage goes on from attempt 2");
    assert_eq!(storage_attempt(a, Some(1)), 3);
    assert_eq!(a.loop_feedback.as_deref(), Some("try again"));
    assert_eq!(a.loop_edge_id.as_deref(), Some("Check-loop-A"));
    assert_eq!(a.output, None);
    let passes: Vec<_> = a.passes.iter().flatten().map(|pass| (pass.pass.pass, pass.status, pass.output_file.as_deref())).collect();
    assert_eq!(passes, [(1, Status::Succeeded, Some("/runs/A/2/output.json"))]);

    let b = &r.blocks["B"];
    assert_eq!(b.pass, Some(2));
    assert_eq!(b.loop_feedback, None, "only the target gets feedback");
    let stopped = js(&b.passes)[0].take();
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(stopped["error"]["kind"], "interrupted");
    assert_eq!(stopped["endedAt"], NOW);
    assert_eq!(stopped["interruptedFrom"], process);
    assert_eq!(b.waiting_on, None);

    assert_eq!(r.blocks["Check"].pass, Some(2));
    let done = &r.blocks["Done"];
    assert_eq!(done.pass, None, "a block that did not run in this pass keeps its pass");
    assert_eq!(done.passes, None);
    assert_eq!(done.loop_edge_id.as_deref(), Some("Check-loop-A"));
    assert_eq!(r.blocks["T"].pass, None, "before the target: untouched");
    assert_eq!(r.blocks["Side"].status, Status::Running, "a parallel branch outside the set: untouched");

    assert_eq!(pending_interruptions(&r).iter().map(|entry| entry.node_id.as_str()).collect::<Vec<_>>(), ["B"]);
    assert!(settle_interrupted_pass(r.blocks.get_mut("B")));
    assert!(!settle_interrupted_pass(r.blocks.get_mut("B")));
    assert_eq!(pending_interruptions(&r), []);
}

/// a timer wait leaves nothing to stop; an executing block that had not started still gets a fresh object (blocks have no identity here: it is
/// in `interrupt`, which is what the engine tells the stale execution by)
#[test]
fn a_timer_wait_leaves_nothing_to_stop() {
    let d = def();
    let timer = json!({ "status": "waiting", "waitingOn": { "kind": "timer", "until": NOW, "purpose": "retry-delay" } });
    let mut r = run(
        &d,
        [
            block("A", timer),
            block("B", json!({ "status": "queued", "startedAt": null, "endedAt": null, "attempt": 0 })),
            block("Check", json!({ "type": "if", "handle": "false" })),
        ],
    );
    let result = reset(&mut r, &d, "Check", &["A", "B", "Check"], None);
    assert_eq!(result.interrupt, ["A", "B"]);
    assert_eq!(r.blocks["A"].passes.as_ref().unwrap()[0].interrupted_from, None, "a timer has no side effect to stop");
    assert_eq!(r.blocks["B"].status, Status::Pending);
    assert_eq!(r.blocks["B"].pass, None);
    assert_eq!(r.blocks["A"].loop_feedback, None, "no feedback given");
}

/// an outer loop resets the counters of the loops inside what it runs again
#[test]
fn an_outer_loop_resets_the_inner_counters() {
    let d = workflow(
        "w1",
        vec![
            t(),
            code_node("Outer"),
            code_node("Inner"),
            node("InnerCheck", If, None),
            node("OuterCheck", If, None),
            code_node("Before"),
            node("Elsewhere", If, None),
        ],
        vec![
            edge("T", "Before"),
            edge("Before", "Outer"),
            edge("Outer", "Inner"),
            edge("Inner", "InnerCheck"),
            back("InnerCheck", "Inner"),
            edge_on("InnerCheck", "OuterCheck", "true"),
            back("OuterCheck", "Outer"),
            edge("T", "Elsewhere"),
            WorkflowEdge { id: "elsewhere-loop".into(), ..back("Elsewhere", "Before") },
        ],
        None,
    );
    let mut r = run(&d, ["Outer", "Inner", "InnerCheck", "OuterCheck"].map(|id| block(id, json!({}))));
    r.loop_counters = counts(&[("InnerCheck-loop-Inner", 2), ("OuterCheck-loop-Outer", 0), ("elsewhere-loop", 1)]);
    reset(&mut r, &d, "OuterCheck", &[], None);
    let left = counts(&[("OuterCheck-loop-Outer", 1), ("elsewhere-loop", 1)]);
    assert_eq!(r.loop_counters, left, "the inner loop's budget is fresh; an unrelated loop keeps its count");
}

/// feedback: an agent's report summary (else its output's), a gate's choice label and comment, nothing for If
#[test]
fn feedback() {
    let plain = block("Review", json!({}));
    let of_output = |source: &_, output: Value| loop_feedback_of(source, &plain, Some(&output));
    let agent = node("Review", Agent, None);
    let reported = block("Review", json!({ "report": { "summary": "  Fix the null check. ", "sessionId": "s", "reportedAt": NOW } }));
    assert_eq!(loop_feedback_of(&agent, &reported, Some(&json!({ "summary": "older" }))).as_deref(), Some("Fix the null check."));
    assert_eq!(of_output(&agent, json!({ "text": "x", "summary": "From the output" })).as_deref(), Some("From the output"));
    assert_eq!(of_output(&agent, json!({ "text": "no report" })), None);
    assert_eq!(of_output(&agent, json!({ "summary": "   " })), None);
    let choices = json!([{ "id": "approve", "label": "Approve" }, { "id": "rework", "label": "Send back", "comment": "required" }]);
    let gate = node("Approve", Gate, json!({ "choices": choices }));
    assert_eq!(of_output(&gate, json!({ "choice": "rework", "comment": "Tests are missing" })).as_deref(), Some("Send back: Tests are missing"));
    assert_eq!(of_output(&gate, json!({ "choice": "rework" })).as_deref(), Some("Send back"));
    assert_eq!(of_output(&gate, json!({ "choice": "unknown_id" })).as_deref(), Some("unknown_id"));
    assert_eq!(of_output(&node("Check", If, None), json!({ "anything": true })), None);
    let long = of_output(&agent, json!({ "summary": "x".repeat(9_000) })).unwrap();
    assert_eq!(rt::str16::len(&long), 8_001, "cut at 8 000 characters");
}

/// the loop context an executor gets, from pass 2 on
#[test]
fn the_loop_context_an_executor_gets() {
    let d = def();
    let mut r = run(&d, [block("A", json!({})), block("B", json!({})), block("Check", json!({ "type": "if" }))]);
    assert_eq!(node_loop_context(&r, &d, &r.blocks["A"]), None, "pass 1: none");
    reset(&mut r, &d, "Check", &[], Some("more tests"));
    let target = node_loop_context(&r, &d, &r.blocks["A"]).expect("a loop context");
    assert_eq!((target.pass, target.edge_id.as_str(), target.loop_pass, target.max_passes), (2, "Check-loop-A", 2, 3));
    assert_eq!(target.session, WorkflowLoopSessionMode::Continue);
    assert!(target.target);
    assert_eq!((target.source_name.as_str(), target.target_name.as_str()), ("Check", "A"));
    assert_eq!(target.feedback.as_deref(), Some("more tests"));
    assert_eq!(target.previous.map(|pass| pass.status), Some(Status::Succeeded));
    let other = node_loop_context(&r, &d, &r.blocks["B"]).expect("a loop context");
    assert!(!other.target);
    assert_eq!(other.feedback, None);
    let namespace = |block: Option<&PersistedBlockState>| js(&loop_namespace(block.map(|block| &**block)));
    assert_eq!(namespace(r.blocks.get("A")), json!({ "pass": 2, "feedback": "more tests" }));
    assert_eq!(namespace(r.blocks.get("B")), json!({ "pass": 2 }));
    assert_eq!(namespace(None), json!({ "pass": 1 }));
}

/// the loop-limit gate: its question, the allow / stop choices the gates UI keys on, and Stop's loop_limit failure
#[test]
fn the_loop_limit_gate() {
    let edge: LoopEdge = loop_edge_taken(&def(), "Check", Some("false")).expect("a loop edge");
    let facts = |limit: i64| LoopLimitFacts { source_name: "Check".into(), target_name: "A".into(), limit };
    assert_eq!(loop_limit_question(&facts(2)), "Check → A reached its limit (2).");
    let choices: Vec<_> = LOOP_LIMIT_CHOICES.iter().map(js).collect();
    let choices: Vec<_> = choices.iter().map(|choice| (choice["id"].as_str(), choice["color"].as_str())).collect();
    assert_eq!(choices, [(Some("allow"), Some("primary")), (Some("stop"), Some("danger"))]);
    assert!(loop_limit_details(&facts(2), true).contains("Check fails and its error connection runs"));
    let details = loop_limit_details(&facts(1), false);
    assert!(rt::re!(r"already ran 1 loop\. .*Check fails, and with it the run", "").test(&details), "{details}");
    let input = LoopLimitInput { edge, facts: facts(2) };
    let stopped = js(&loop_limit_error(&input, LoopLimitEnd::Stopped));
    assert_eq!(stopped["kind"], "loop_limit");
    assert_eq!(stopped["message"], "Check → A reached its limit (2 loops); stopped.");
    assert_eq!(stopped["detail"], json!({ "edgeId": "Check-loop-A", "limit": 2 }));
    assert!(has(&js(&loop_limit_error(&input, LoopLimitEnd::Expired))["message"], "nobody decided"));
}
