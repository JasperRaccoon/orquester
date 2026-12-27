//! Port of apps/daemon/src/workflows/summary.test.ts
use super::test_kit::*;
use super::testing::fakes::{edge, node, node_with, workflow};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowRunSummary};
use orq_workflows_2::workflows::summary::{RunSummaries, WorkflowSummaryDeps, build_workflow_summary};
use rt::json::Value;
use serde_json::json;
use std::rc::Rc;

struct NoRuns;
impl RunSummaries for NoRuns {
    fn latest_for_workflow(&self, _workflow_id: &str) -> Option<WorkflowRunSummary> {
        None
    }
    fn active_for_workflow(&self, _workflow_id: &str) -> Vec<WorkflowRunSummary> {
        Vec::new()
    }
}
fn triggers_of(workflow: &Rc<Workflow>) -> Vec<Value> {
    js(&build_workflow_summary(workflow, &WorkflowSummaryDeps::new(Rc::new(NoRuns))).triggers).as_array().unwrap().clone()
}

/// a manual trigger's declared inputs are on its trigger summary (spec 2026-11-10 §8)
#[rt::test]
async fn a_manual_triggers_declared_inputs_are_on_its_summary() {
    let inputs = json!([{ "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true }]);
    let declares = json!({ "inputs": inputs });
    let triggers = triggers_of(&workflow(
        "w1",
        vec![node("T", TriggerManual, declares.clone()), t_named("Plain"), code_node("A")],
        vec![edge("T", "A"), edge("Plain", "A")],
        None,
    ));
    let of_node = |id: &str| triggers.iter().find(|trigger| trigger["nodeId"] == id).unwrap();
    assert_eq!(of_node("T")["inputs"], inputs);
    assert_eq!(of_node("Plain").get("inputs"), None, "none declared: no inputs key");
    // Only the trigger a run starts from (the first enabled manual one) carries them.
    let off = node_with("Off", TriggerManual, declares.clone(), json!({ "disabled": true }));
    let triggers = triggers_of(&workflow("w3", vec![off, node("On", TriggerManual, declares)], vec![], None));
    assert_eq!(triggers.iter().map(|trigger| trigger.get("inputs").is_some()).collect::<Vec<_>>(), [false, true]);
    let triggers = triggers_of(&workflow("w2", vec![node("T", TriggerManual, json!({ "inputs": [] }))], vec![], None));
    assert_eq!(triggers[0].get("inputs"), None, "an empty list declares nothing");
}
