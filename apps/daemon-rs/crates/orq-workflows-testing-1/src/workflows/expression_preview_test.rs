//! Port of apps/daemon/src/workflows/expression-preview.test.ts
use super::test_kit::*;
use super::testing::fakes::{edge, edge_on, node, workflow};
use indexmap::IndexMap;
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{WorkflowEdge, WorkflowExpressionPreviewRunSource, WorkflowRun};
use orq_config_3::config_pkg::WorkflowLoopSessionMode;
use orq_workflows_2::workflows::expression_preview::{ExpressionPreviewInput, ExpressionPreviewRun, preview_expressions};
use rt::date::{Date, parse_ms};
use serde_json::json;
use std::rc::Rc;

/// expression preview: {{ loop.* }} reads the block's pass and feedback in the run; a loop edge is never an input
#[rt::test]
async fn loop_reads_the_blocks_pass_and_feedback() {
    let back = WorkflowEdge { id: "back".into(), ..loop_edge("Check", "Fix", "false", 2, WorkflowLoopSessionMode::Continue) };
    let wf = workflow("w1", vec![t(), code_node("Fix"), node("Check", If, None)], vec![edge("T", "Fix"), edge_on("Fix", "Check", "success"), back], None);
    let payload = json!({ "kind": "manual", "input": { "task": "x" } });
    let run: Rc<WorkflowRun> = Rc::new(of(json!({
        "id": "run-1",
        "workflowId": "w1",
        "workflowName": wf.name,
        "status": "succeeded",
        "trigger": { "kind": "manual" },
        "test": false,
        "queuedAt": "2026-09-28T10:00:00.000Z",
        "definition": js(&wf),
        "triggerPayload": payload,
        "blocks": {
            "T": { "nodeId": "T", "name": "T", "type": "trigger.manual", "status": "succeeded", "attempt": 1, "output": payload },
            "Fix": {
                "nodeId": "Fix", "name": "Fix", "type": "code", "status": "succeeded", "attempt": 1, "pass": 2,
                "loopFeedback": "add tests for TOKEN-VALUE", "output": 2,
            },
            "Check": { "nodeId": "Check", "name": "Check", "type": "if", "status": "succeeded", "attempt": 1, "handle": "true", "pass": 2, "output": 2 },
        },
        "takenEdges": [],
        "deadEdges": [],
        "loopCounters": { "back": 1 },
    })));
    let outputs = run.clone();
    let source = ExpressionPreviewRun {
        run,
        how: WorkflowExpressionPreviewRunSource::Requested,
        note: None,
        output: Rc::new(move |id| {
            let output = outputs.blocks[id].output.clone();
            Box::pin(async move { Ok(output) })
        }),
    };
    let now = Date::from_ms(parse_ms("2026-09-28T12:00:00.000Z").unwrap());
    let request = of(json!({ "templates": ["{{ loop.pass }}: {{ loop.feedback }}", "{{ input.kind }}"], "node": "Fix" }));
    let secrets = IndexMap::from([("TOKEN".to_owned(), "TOKEN-VALUE".to_owned())]);
    let result = preview_expressions(ExpressionPreviewInput {
        workflow: &wf,
        request: &request,
        node: wf.nodes.iter().find(|candidate| candidate.id == "Fix"),
        source: Some(&source),
        secrets: &secrets,
        now,
    });
    let result = js(&result.await.unwrap());
    assert_eq!(result["results"][0]["text"], "2: add tests for «secret:TOKEN»", "the feedback is redacted like every value");
    assert_eq!(result["results"][1]["text"], "manual", "Fix's input is its forward input (the trigger), never Check through the loop edge");
    assert_eq!(result["available"]["loop"], json!({ "pass": 2, "feedback": { "type": "string" } }));
    let request = of(json!({ "templates": ["{{ loop.pass }}"], "node": "T" }));
    let no_secrets = IndexMap::new();
    let check = preview_expressions(ExpressionPreviewInput {
        workflow: &wf,
        request: &request,
        node: wf.nodes.first(),
        source: None,
        secrets: &no_secrets,
        now,
    });
    assert_eq!(js(&check.await.unwrap())["results"][0]["text"], "1", "outside a run, pass 1");
}
