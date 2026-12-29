//! Port of packages/api/src/workflows/templates.test.ts
use std::cell::RefCell;
use std::rc::Rc;

use rt::date::Date;
use rt::json::to_value;
use serde_json::json;

use orq_api_workflows_3::api_pkg::workflows::testing::sequential_ids;

use super::*;

fn env() -> PatchEnvironment {
    let ids = RefCell::new(sequential_ids("id"));
    PatchEnvironment::at(move || ids.borrow_mut()(), Date::parse("2026-09-28T10:00:00Z"))
}

fn agent(id: &str, enabled: Option<bool>, status: &str, models: &[&str]) -> WorkflowCatalogAgentSource {
    WorkflowCatalogAgentSource {
        id: id.into(),
        enabled,
        status: Some(status.into()),
        models: Some(models.iter().map(|&slug| slug.into()).collect()),
    }
}

/// a fresh agent block's default chain validates against a live Claude catalogue
#[test]
fn a_fresh_agent_blocks_default_chain_validates() {
    let catalog = to_workflow_agent_catalog(&[agent("claude", None, "ready", &["default", "opus[1m]", "sonnet"])]);
    let workflow = create_workflow_from_request(
        &json!({
            "name": "W",
            "project": { "kind": "existing", "projectPath": "/w/ws/app" },
            "nodes": [
                { "type": "trigger.manual" },
                { "type": "agent", "name": "A", "config": { "prompt": { "kind": "text", "text": "Go" } } },
            ],
            "edges": [],
        }),
        &env(),
    )
    .unwrap();
    let options = ValidateWorkflowOptions { catalog: Some(Rc::new(catalog)), ..Default::default() };
    let result = validate_workflow(&to_value(&workflow), &options);
    assert!(result.workflow.is_some());
    assert!(!result.problems.iter().any(|problem| problem.code == "unknown_model"), "{:?}", result.problems);
}
