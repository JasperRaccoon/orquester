//! Port of packages/api/src/workflows/guide.test.ts
use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexSet;
use rt::date::Date;
use rt::json::{stringify, to_value};
use rt::re;
use serde_json::json;

use orq_api_workflows_3::api_pkg::workflows::testing::sequential_ids;

use super::*;

fn live_catalog() -> WorkflowAgentCatalog {
    to_workflow_agent_catalog(&[WorkflowCatalogAgentSource {
        id: "claude".into(),
        enabled: Some(true),
        status: Some("ready".into()),
        models: Some(["default", "opus[1m]", "sonnet"].map(str::to_owned).into()),
    }])
}

/// Every secret a published recipe reads must be available to its validation context.
fn secret_names_in(nodes: &[WorkflowPatchNodeInput]) -> Vec<String> {
    let text = stringify(nodes);
    let names: IndexSet<String> = re!(r"secrets\.([A-Z][A-Z0-9_]*)", "g").match_all(&text).map(|found| found.str(1).to_owned()).collect();
    names.into_iter().collect()
}

/// every recipe builds and validates with no error and no warning against a live catalogue
#[test]
fn every_recipe_builds_and_validates() {
    let catalog = Rc::new(live_catalog());
    for recipe in WORKFLOW_RECIPES.iter() {
        let ids = RefCell::new(sequential_ids("id"));
        let workflow = create_workflow_from_request(
            &json!({
                "name": recipe.title,
                "project": { "kind": "existing", "projectPath": "/w/ws/app" },
                "nodes": to_value(&recipe.nodes),
                "edges": to_value(&recipe.edges),
            }),
            &PatchEnvironment::at(move || ids.borrow_mut()(), Date::parse("2026-09-28T10:00:00Z")),
        )
        .unwrap();
        let result = validate_workflow(
            &to_value(&workflow),
            &ValidateWorkflowOptions {
                catalog: Some(catalog.clone()),
                secret_names: Some(secret_names_in(&recipe.nodes)),
                saved_prompt_ids: Some(Vec::new()),
                known_workflow_ids: Some(vec![workflow.id.clone()]),
                strict_schedule_intervals: Some(true),
                ..Default::default()
            },
        );
        let problems: Vec<_> = result.problems.iter().filter(|problem| problem.severity != WorkflowProblemSeverity::Info).collect();
        assert!(problems.is_empty(), "{}: {problems:?}", recipe.id);
    }
}
