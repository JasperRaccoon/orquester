//! Port of apps/daemon/src/workflows/engine-inputs.test.ts
//!
//! Typed manual-trigger inputs at run creation (spec 2026-11-10 §4.2, §7.5, §11): validated and defaulted for a run, lenient for a test run and
//! "Test one block", never re-checked for a retry, and checked against a sub-workflow's own declared inputs.
use super::test_kit::*;
use super::testing::fakes::{edge, node, workflow};
use super::testing::harness::{Harness, answers, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowNode, WorkflowNodeType};
use orq_workflows_1::workflows::contracts::{ListRunsOptions, WorkflowEngine};
use orq_workflows_2::workflows::run_context::WorkflowEngineError;
use rt::json::Value;
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

fn inputs() -> Value {
    json!([
        { "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true },
        { "name": "count", "type": "number", "default": 2 },
        { "name": "dry", "type": "boolean" },
    ])
}
fn typed(inputs: Value) -> WorkflowNode {
    node("T", TriggerManual, json!({ "inputs": inputs }))
}
/// T(typed) → A.
fn typed_workflow() -> Rc<Workflow> {
    workflow("w1", vec![typed(inputs()), code_node("A")], vec![edge("T", "A")], None)
}
async fn assert_invalid_input(h: &Harness, request: Value, why: &str) {
    assert_eq!(h.refused("w1", request).await, (400, "INVALID_INPUT".into()), "{why}");
}

// engine: typed manual-trigger inputs

/// a run stores the validated, defaulted input; blocks read it
#[rt::test]
async fn a_run_stores_the_validated_defaulted_input() {
    let h = harness(vec![typed_workflow()], execs![scripted(Code, [])]);
    let run = h.run_to_end("w1", json!({ "input": { "env": "prd", "dry": "true" } })).await.run;
    assert_eq!(run["status"], "succeeded");
    let payload = json!({ "kind": "manual", "input": { "env": "prd", "count": 2, "dry": true } });
    assert_eq!(run["triggerPayload"], payload);
    assert_eq!(run["blocks"]["A"]["output"], json!({ "node": "A", "input": payload }));
}

/// a bad input refuses the run with every problem, and starts nothing
#[rt::test]
async fn a_bad_input_refuses_the_run() {
    let code = scripted(Code, []);
    let h = harness(vec![typed_workflow()], execs![code]);
    let caught = h.run("w1", json!({ "input": { "count": "lots", "extra": 1 } })).await.unwrap_err();
    let caught = caught.downcast_ref::<WorkflowEngineError>().expect("a WorkflowEngineError");
    assert_eq!((caught.status_code, caught.code.as_str()), (400, "INVALID_INPUT"));
    assert_eq!(pluck(&js(&caught.input_errors), "input"), ["env", "count", "extra"]);
    let says = "input `env` is required: pass one of: stg, prd; input `count` must be a number (got \"lots\"); unknown input `extra`";
    assert!(caught.message.contains(says), "{}", caught.message);
    let runs = h.engine.list_runs("w1", ListRunsOptions { before: None, limit: 10 }).await.unwrap().runs;
    assert_eq!(runs.len(), 0, "no run was recorded");
    assert!(code.seen().is_empty());
    assert_invalid_input(&h, json!({}), "no input at all misses the required one").await;
    assert_invalid_input(&h, json!({ "input": [1] }), "a list is not an object of inputs").await;
}

/// without declared inputs any input passes through as before
#[rt::test]
async fn without_declared_inputs_any_input_passes_through() {
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], None)], execs![scripted(Code, [])]);
    let run = h.run_to_end("w1", json!({ "input": ["anything", 1] })).await.run;
    assert_eq!(run["triggerPayload"], json!({ "kind": "manual", "input": ["anything", 1] }));
}

/// a test run applies defaults without requiring every input, but still refuses a wrong type
#[rt::test]
async fn a_test_run_applies_defaults() {
    let h = harness(vec![typed_workflow()], execs![scripted(Code, [])]);
    let run = h.run_to_end("w1", json!({ "test": true })).await.run;
    assert_eq!(run["test"], true);
    assert_eq!(run["triggerPayload"], json!({ "kind": "manual", "input": { "count": 2 } }));
    assert_invalid_input(&h, json!({ "test": true, "input": { "env": "dev" } }), "a wrong value").await;
}

/// Test one block runs with the defaults
#[rt::test]
async fn test_one_block_runs_with_the_defaults() {
    let wf = workflow("w1", vec![typed(inputs()), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None);
    let h = harness(vec![wf], execs![scripted(Code, [])]);
    let run_id = h.engine.test_node("w1", "A").await.unwrap().run_id.unwrap();
    h.ended(&run_id).await;
    assert_eq!(h.seen(&run_id).await["triggerPayload"], json!({ "kind": "manual", "input": { "count": 2 } }));
}

/// a retry reuses its source run's payload, never re-checked against a later inputs change
#[rt::test]
async fn a_retry_reuses_its_source_runs_payload() {
    let failing = Rc::new(Cell::new(true));
    let fails = failing.clone();
    let code = scripted(Code, [("A", answers(move |ctx| if fails.get() { boom("flaky") } else { ok(js(&ctx.expression_context().trigger)) }))]);
    let h = harness(vec![typed_workflow()], execs![code]);
    let first = h.run_to_end("w1", json!({ "input": { "env": "stg" } })).await;
    // A new required input the first run never had.
    let mut more = inputs();
    more.as_array_mut().unwrap().push(json!({ "name": "ticket", "type": "string", "required": true }));
    h.store.put(workflow("w1", vec![typed(more), code_node("A")], vec![edge("T", "A")], None));
    failing.set(false);
    let run = h.run_to_end("w1", json!({ "retryOf": first.run_id })).await.run;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["triggerPayload"], json!({ "kind": "manual", "input": { "env": "stg", "count": 2 } }));
}

// engine: a sub-workflow's declared inputs

/// `p` runs `c`, which declares the inputs, with its own input.
fn parent_and_child() -> Vec<Rc<Workflow>> {
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c", "input": "{{ trigger.input }}" }));
    vec![
        workflow("p", vec![t(), sub], vec![edge("T", "S")], None),
        workflow("c", vec![typed(inputs()), code_node("X")], vec![edge("T", "X")], None),
    ]
}

/// the block's value is validated and defaulted against the child's inputs
#[rt::test]
async fn the_blocks_value_is_validated_against_the_childs_inputs() {
    let h = harness(parent_and_child(), execs![scripted(Code, [])]);
    let run = h.run_to_end("p", json!({ "input": { "env": "prd", "count": "5" } })).await.run;
    assert_eq!(run["status"], "succeeded");
    let child_run = h.seen(&text(&run["blocks"]["S"]["childRunId"])).await;
    assert_eq!(child_run["triggerPayload"]["input"], json!({ "env": "prd", "count": 5 }));
}

/// a value the child's inputs refuse fails the block with the same error list; no child starts
#[rt::test]
async fn a_value_the_childs_inputs_refuse_fails_the_block() {
    let code = scripted(Code, []);
    let h = harness(parent_and_child(), execs![code]);
    let run = h.run_to_end("p", json!({ "input": { "env": "dev", "junk": true } })).await.run;
    assert_eq!(run["status"], "failed");
    let block = &run["blocks"]["S"];
    assert_eq!(block["error"]["kind"], "validation");
    let says = "The input does not fit the inputs of the sub-workflow \"Workflow c\": input `env` must be one of: stg, prd";
    assert!(has(&block["error"]["message"], says), "{}", block["error"]["message"]);
    assert_eq!(pluck(&block["error"]["detail"]["inputErrors"], "input"), ["env", "junk"]);
    assert_eq!(block.get("childRunId"), None);
    assert!(code.seen().is_empty());
}

/// a test run's child gets defaults without needing every required input
#[rt::test]
async fn a_test_runs_child_gets_defaults() {
    let h = harness(parent_and_child(), execs![scripted(Code, [])]);
    let run = h.run_to_end("p", json!({ "test": true, "input": {} })).await.run;
    assert_eq!(run["status"], "succeeded");
    let child_run = h.seen(&text(&run["blocks"]["S"]["childRunId"])).await;
    assert_eq!(child_run["triggerPayload"]["input"], json!({ "count": 2 }));
}
