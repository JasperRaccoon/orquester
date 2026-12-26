//! `validate_workflow`'s gate rules (spec 2026-11-10 §6.1, §7.5).
use serde_json::json;

use super::super::test_support::{edge, edge_from, named, node, spread, workflow, workflow_with};
use super::*;

fn problems_with(input: &Value, opts: &ValidateWorkflowOptions) -> Vec<WorkflowProblem> {
    validate_workflow(input, opts).problems
}
fn problems_of(input: &Value) -> Vec<WorkflowProblem> {
    problems_with(input, &ValidateWorkflowOptions::default())
}
fn find<'a>(problems: &'a [WorkflowProblem], code: &str) -> Option<&'a WorkflowProblem> {
    problems.iter().find(|problem| problem.code == code)
}
fn has_error(problems: &[WorkflowProblem], code: &str) -> bool {
    problems.iter().any(|problem| problem.severity == WorkflowProblemSeverity::Error && problem.code == code)
}
fn field(problem: Option<&WorkflowProblem>) -> Option<&str> {
    problem?.field.as_deref()
}

fn manual() -> Value {
    named("t", "trigger.manual", "Manual", Value::Null)
}
fn gate(config: Value, extra: Value) -> Value {
    let config = spread(&json!({ "question": "Deploy {{ trigger.input.env }}?" }), config);
    node("g", "gate", config, spread(&json!({ "name": "Gate" }), extra))
}
fn ok() -> Value {
    named("ok", "code", "Ok", Value::Null)
}
fn gate_workflow(config: Value, extra: Value, overrides: Value) -> Value {
    workflow_with(&[manual(), gate(config, extra), ok()], &[edge("t", "g"), edge_from("g", "ok", "choice:approve")], overrides)
}
fn with_gate(config: Value) -> Value {
    gate_workflow(config, Value::Null, Value::Null)
}

/// "the palette's default gate with a question is valid; its handles are choice:<id> and error"
#[test]
fn the_default_gate_with_a_question_is_valid() {
    assert_eq!(problems_of(&with_gate(Value::Null)), []);
    let wrong = workflow(&[manual(), gate(Value::Null, Value::Null), ok()], &[edge("t", "g"), edge("g", "ok")]);
    let problems = problems_of(&wrong);
    let problem = find(&problems, "edge_invalid_handle").unwrap();
    assert!(problem.message.contains("choice:approve, choice:reject, error"), "{}", problem.message);
}

/// "2–8 unique choices with labels"
#[test]
fn two_to_eight_unique_choices_with_labels() {
    let at = |choices: Value| problems_of(&with_gate(json!({ "choices": choices })));
    assert!(has_error(&at(json!([{ "id": "approve", "label": "Approve" }])), "gate_choices"));
    let mut nine = vec![json!({ "id": "approve", "label": "A" })];
    nine.extend((1..9).map(|i| json!({ "id": format!("c{i}"), "label": format!("C{i}") })));
    assert!(has_error(&at(json!(nine)), "gate_choices"));
    assert!(has_error(&at(json!([{ "id": "approve", "label": "A" }, { "id": "approve", "label": "B" }])), "gate_choice_duplicate"));
    assert!(has_error(&at(json!([{ "id": "approve", "label": "  " }, { "id": "reject", "label": "No" }])), "gate_choice_label"));
}

/// "a choice's label is at most 80 characters"
#[test]
fn a_choices_label_is_at_most_80_characters() {
    let at = |length: usize| {
        let choices = json!([{ "id": "approve", "label": "x".repeat(length) }, { "id": "reject", "label": "No" }]);
        problems_of(&with_gate(json!({ "choices": choices })))
    };
    assert_eq!(find(&at(80), "label_too_long"), None);
    let problems = at(81);
    let problem = find(&problems, "label_too_long");
    assert_eq!(problem.unwrap().severity, WorkflowProblemSeverity::Error);
    assert_eq!(field(problem), Some("config.choices.0.label"));
}

/// "a question is required and at most 300 characters; details at most 8 KB"
#[test]
fn a_question_is_required_and_bounded_as_are_the_details() {
    assert!(has_error(&problems_of(&with_gate(json!({ "question": "  " }))), "gate_question_empty"));
    assert!(has_error(&problems_of(&with_gate(json!({ "question": "x".repeat(301) }))), "gate_question_too_long"));
    assert!(has_error(&problems_of(&with_gate(json!({ "details": "y".repeat(8 * 1024 + 1) }))), "gate_details_too_large"));
    assert_eq!(problems_of(&with_gate(json!({ "details": "## Diff\n{{ trigger.input | json }}" }))), []);
}

/// "the timeout is at most 7 days and its choice must exist"
#[test]
fn the_timeout_is_at_most_7_days_and_its_choice_must_exist() {
    let at = |minutes: i64, then: Value| problems_of(&with_gate(json!({ "timeout": { "minutes": minutes, "then": then } })));
    assert_eq!(at(7 * 24 * 60, json!({ "kind": "choice", "choice": "reject" })), []);
    let long = at(7 * 24 * 60 + 1, json!({ "kind": "fail" }));
    assert_eq!(field(find(&long, "timeout_too_long")), Some("config.timeout.minutes"));
    let missing = at(30, json!({ "kind": "choice", "choice": "maybe" }));
    let message = &find(&missing, "gate_timeout_choice").unwrap().message;
    assert!(message.contains("\"maybe\", which is not one of its choices (approve, reject)"), "{message}");
}

/// "a reviewer agent's chain, prompt and profile are checked like an agent block's"
#[test]
fn a_reviewer_agents_chain_prompt_and_profile_are_checked_like_an_agent_blocks() {
    let chain = json!([{ "agent": "nope", "model": "x" }]);
    let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": " " }, "chain": chain, "profileId": "gone" });
    let claude = WorkflowAgentCatalogEntry { id: "claude".into(), enabled: None, models: Some(vec!["opus".into()]) };
    let opts = ValidateWorkflowOptions {
        catalog: Some(Rc::new(WorkflowAgentCatalog { agents: vec![claude] })),
        session_profile_ids: Some(vec!["p1".into()]),
        ..Default::default()
    };
    let problems = problems_with(&with_gate(json!({ "decider": decider })), &opts);
    let found: Vec<_> = problems
        .iter()
        .filter(|problem| ["unknown_agent", "empty_prompt", "unknown_profile"].contains(&problem.code.as_str()))
        .map(|problem| (problem.code.as_str(), field(Some(problem)).unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("unknown_agent", "config.decider.chain.0.agent"),
            ("empty_prompt", "config.decider.prompt.text"),
            ("unknown_profile", "config.decider.profileId")
        ]
    );
    let too_long = problems_of(&with_gate(json!({ "decider": { "kind": "launcher", "maxMinutes": 24 * 60 + 1 } })));
    assert_eq!(field(find(&too_long, "timeout_too_long")), Some("config.decider.maxMinutes"));
    let chain = json!([{ "agent": "claude", "model": "opus" }]);
    let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": "Review" }, "chain": chain });
    let mut chainless = with_gate(json!({ "decider": decider }));
    chainless["nodes"][1]["config"]["decider"]["chain"] = json!([]);
    assert!(has_workflow_errors(&problems_of(&chainless)), "a reviewer needs a chain");
}

/// "a disabled gate warns that it takes its first choice"
#[test]
fn a_disabled_gate_warns_that_it_takes_its_first_choice() {
    let problems = problems_of(&gate_workflow(Value::Null, json!({ "disabled": true }), Value::Null));
    let problem = find(&problems, "gate_disabled").unwrap();
    assert_eq!(problem.severity, WorkflowProblemSeverity::Warning);
    assert!(problem.message.contains("takes its first choice (Approve)"), "{}", problem.message);
    assert!(!has_workflow_errors(&problems));
}

/// "a pinned gate needs a choice of its own"
#[test]
fn a_pinned_gate_needs_a_choice_of_its_own() {
    let at = |pin: &Value| problems_of(&gate_workflow(Value::Null, Value::Null, json!({ "pinned": { "g": pin } })));
    assert_eq!(at(&json!({ "choice": "reject" })), []);
    for pin in [json!({ "text": "x" }), json!({ "choice": "maybe" }), json!("approve")] {
        let problems = at(&pin);
        let problem = find(&problems, "pinned_gate_choice").unwrap_or_else(|| panic!("{pin}"));
        assert_eq!(problem.severity, WorkflowProblemSeverity::Error, "{pin}");
        assert!(problem.message.contains("approve, reject"), "{}", problem.message);
    }
}
