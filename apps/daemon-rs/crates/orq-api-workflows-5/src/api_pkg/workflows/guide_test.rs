//! Port of packages/api/src/workflows/guide.test.ts
use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexSet;
use rt::date::Date;
use rt::json::{Value, stringify, to_value};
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

fn recipe(id: &str) -> &'static WorkflowRecipe {
    WORKFLOW_RECIPES.iter().find(|recipe| recipe.id == id).unwrap()
}

fn handles(node: &WorkflowPatchNodeInput) -> Vec<String> {
    output_handles(&RawNode::new("x", node.r#type, node.config.clone().unwrap_or_default()))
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

/// the outcomes recipe branches on the reported outcome, with no Code block to parse a reply
#[test]
fn the_outcomes_recipe_branches_on_the_reported_outcome() {
    let recipe = recipe("agent-outcomes");
    assert!(!recipe.nodes.iter().any(|node| node.r#type == WorkflowNodeType::Code));
    let triage = recipe.nodes.iter().find(|node| node.name.as_deref() == Some("Triage")).unwrap();
    assert_eq!(triage.r#type, WorkflowNodeType::Agent);
    assert_eq!(handles(triage), ["outcome:high", "outcome:low", "error"]);
    let taken: Vec<_> = recipe.edges.iter().filter(|edge| edge.source == "Triage").map(|edge| edge.source_handle.as_deref()).collect();
    assert_eq!(taken, [Some("outcome:high"), Some("outcome:low")]);
}

/// the worked loop recipe is fix → review → loop back on changes_requested → a person's gate before merge
#[test]
fn the_loop_recipe_loops_back_and_ends_at_a_gate() {
    let recipe = recipe("loop-until-approved");
    let loops: Vec<Value> = recipe.edges.iter().filter(|edge| edge.r#loop.is_some()).map(to_value).collect();
    assert_eq!(
        Value::from(loops),
        json!([{ "source": "Review", "sourceHandle": "outcome:changes_requested", "target": "Fix", "loop": { "maxLoops": 3, "session": "continue" } }])
    );
    let gate = recipe.nodes.iter().find(|node| node.r#type == WorkflowNodeType::Gate).unwrap();
    assert_eq!(handles(gate), ["choice:approve", "choice:reject", "error"]);
    let gate = gate.name.as_deref().unwrap();
    let review = recipe.edges.iter().filter(|edge| edge.source == "Review" && edge.r#loop.is_none());
    let review: Vec<_> = review.map(|edge| (edge.source_handle.as_deref(), edge.target.as_str())).collect();
    assert_eq!(review, [(Some("outcome:approved"), gate)]);
    let decided: Vec<_> = recipe.edges.iter().filter(|edge| edge.source == gate).map(|edge| edge.source_handle.as_deref()).collect();
    assert_eq!(decided, [Some("choice:approve"), Some("choice:reject")]);
}

/// no guide text still tells an agent to parse a reply in a Code block
#[test]
fn no_guide_text_tells_an_agent_to_parse_a_reply() {
    let text = stringify(&json!({
        "WORKFLOW_BLOCK_GUIDES": to_value(&*WORKFLOW_BLOCK_GUIDES),
        "WORKFLOW_EXPRESSION_RULES": to_value(&*WORKFLOW_EXPRESSION_RULES),
        "WORKFLOW_RECIPES": to_value(&*WORKFLOW_RECIPES),
    }));
    assert!(text.contains("agent-outcomes"));
    assert!(!re!(r"parse it in a Code block", "i").test(&text));
    assert!(!re!(r"JSON\.parse").test(&text));
}
