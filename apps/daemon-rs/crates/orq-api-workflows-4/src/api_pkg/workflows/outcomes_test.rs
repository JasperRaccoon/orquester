use orq_api_workflows_2::api_pkg::workflows::types::WorkflowNode;
use orq_api_workflows_3::api_pkg::workflows::graph::RawNode;
use rt::re;
use serde_json::json;

use super::super::test_support::{node, parsed};
use super::*;

/// `{ outcomes, outputs }` as a block declares them.
fn declared(decl: Value) -> StepReportDecl<'static> {
    StepReportDecl { outcomes: raw_decls(&decl, "outcomes").map(Cow::Owned), outputs: raw_decls(&decl, "outputs").map(Cow::Owned) }
}
fn decl() -> StepReportDecl<'static> {
    declared(json!({
        "outcomes": [{ "id": "approved" }, { "id": "changes_requested" }],
        "outputs": [
            { "name": "pr_url", "type": "string" },
            { "name": "count", "type": "number" },
            { "name": "ok", "type": "boolean", "required": false },
            { "name": "env", "type": "enum", "values": ["stg", "prd"], "required": false },
            { "name": "data", "type": "json", "required": false },
        ],
    }))
}
fn two_outcomes() -> StepReportDecl<'static> {
    declared(json!({ "outcomes": [{ "id": "a" }, { "id": "b" }] }))
}
/// The report as JSON, or the problems.
fn check(decl: &StepReportDecl<'_>, args: Value) -> Result<Value, Vec<String>> {
    check_step_report(decl, &StepReportArgs::from(&args)).unwrap().map(|report| json::to_value(&report))
}
fn block(id: &str, r#type: &str, config: Value) -> WorkflowNode {
    parsed(node(id, r#type, config, Value::Null))
}

/// "only an agent block that declares outcomes or outputs reports"
#[test]
fn only_an_agent_block_that_declares_outcomes_or_outputs_reports() {
    assert!(!report_required(&StepReportDecl::default()));
    assert!(!report_required(&declared(json!({ "outcomes": [], "outputs": [] }))));
    assert!(report_required(&declared(json!({ "outputs": [{ "name": "a", "type": "string" }] }))));
    assert!(report_required(&step_report_decl(&block("A", "agent", json!({ "outcomes": [{ "id": "a" }, { "id": "b" }] })))));
    assert_eq!(step_report_decl(&block("C", "code", Value::Null)), StepReportDecl::default());
}

/// Not in the TS suite: TS casts an unread config, so an odd field of a declaration never takes the declaration away.
#[test]
fn an_odd_field_of_a_raw_declaration_does_not_lose_it() {
    let config = json!({
        "outcomes": [{ "id": "a", "label": 5, "description": "Done" }, { "label": "no id" }, null],
        "outputs": [{ "name": "n", "type": "number", "description": 1, "required": false }],
    });
    let node = RawNode::new("A", WorkflowNodeType::Agent, config);
    let decl = step_report_decl(&node);
    assert!(report_required(&decl));
    let outcomes = decl.outcomes.as_deref().unwrap();
    assert_eq!(json::to_value(outcomes), json!([{ "id": "a", "description": "Done" }]));
    assert_eq!(outcomes.iter().map(|outcome| outcome.id.clone()).collect::<Vec<_>>(), agent_outcome_ids(&node));
    assert_eq!(json::to_value(decl.outputs.as_deref().unwrap()), json!([{ "name": "n", "type": "number", "required": false }]));
}

/// "accepts a valid report, coercing number and boolean text and nothing else"
#[test]
fn accepts_a_valid_report_coercing_number_and_boolean_text() {
    let outputs = json!({ "pr_url": "https://x/1", "count": "42", "ok": "true", "env": "prd", "data": { "a": [1] } });
    let report = check(&decl(), json!({ "outcome": "approved", "summary": " Looks good. ", "outputs": outputs }));
    let outputs = json!({ "pr_url": "https://x/1", "count": 42, "ok": true, "env": "prd", "data": { "a": [1] } });
    assert_eq!(report, Ok(json!({ "outcome": "approved", "summary": "Looks good.", "outputs": outputs })));
}

/// "lists every problem at once, each naming what is allowed"
#[test]
fn lists_every_problem_at_once() {
    let outputs = json!({ "count": "many", "ok": "yes", "env": "dev", "extra": 1 });
    let problems = check(&decl(), json!({ "outcome": "lgtm", "summary": "", "outputs": outputs })).unwrap_err();
    assert_eq!(
        problems,
        [
            "outcome \"lgtm\" is not one of this step's outcomes: use `approved` or `changes_requested`.",
            "summary is required: a short text saying what you did and found.",
            "Unknown output `extra`: this step's outputs are `pr_url`, `count`, `ok`, `env` or `data`.",
            "outputs.pr_url is required: a string.",
            "outputs.count must be a number.",
            "outputs.ok must be a boolean.",
            "outputs.env must be one of `stg` or `prd`.",
        ]
    );
}

/// "requires an outcome when outcomes are declared, and refuses one when none are"
#[test]
fn requires_an_outcome_when_outcomes_are_declared_and_refuses_one_when_none_are() {
    let missing = check(&decl(), json!({ "summary": "x", "outputs": { "pr_url": "u", "count": 1 } })).unwrap_err();
    assert_eq!(missing[0], "outcome is required: one of `approved` or `changes_requested`.");
    let outputs_only = declared(json!({ "outputs": [{ "name": "pr_url", "type": "string" }] }));
    let stray = check(&outputs_only, json!({ "outcome": "approved", "summary": "x", "outputs": { "pr_url": "u" } })).unwrap_err();
    assert_eq!(stray[0], "This step declares no outcomes: leave outcome out.");
    let report = json!({ "summary": "x", "outputs": { "pr_url": "u" } });
    assert_eq!(check(&outputs_only, report.clone()), Ok(report));
}

/// "caps the summary and refuses outputs on a step that declares none"
#[test]
fn caps_the_summary_and_refuses_outputs_on_a_step_that_declares_none() {
    let long = check(&two_outcomes(), json!({ "outcome": "a", "summary": "x".repeat(2_001) })).unwrap_err();
    assert!(long[0].contains("at most 2000"), "{long:?}");
    let no_outputs = check(&two_outcomes(), json!({ "outcome": "a", "summary": "x", "outputs": { "y": 1 } })).unwrap_err();
    assert_eq!(no_outputs[0], "This step declares no outputs: leave outputs out.");
    let report = json!({ "outcome": "a", "summary": "x" });
    assert_eq!(check(&two_outcomes(), report.clone()), Ok(report));
}

/// "refuses outputs over reportOutputsBytes as JSON, saying how to fix it"
#[test]
fn refuses_outputs_over_report_outputs_bytes_as_json() {
    let notes = declared(json!({ "outputs": [{ "name": "notes", "type": "string" }, { "name": "data", "type": "json", "required": false }] }));
    let limit = WORKFLOW_LIMITS.report_outputs_bytes;
    assert_eq!(limit, 64 * 1024);
    // {"notes":"…"} is 12 bytes besides the text.
    assert!(check(&notes, json!({ "summary": "x", "outputs": { "notes": "a".repeat(limit - 12) } })).is_ok(), "exactly at the limit");
    let over = check(&notes, json!({ "summary": "x", "outputs": { "notes": "é".repeat(limit / 2) } })).unwrap_err();
    assert_eq!(over.len(), 1);
    assert!(re!(r"^outputs are \d+ KiB as JSON; at most 64 KiB\.").test(&over[0]), "{over:?}");
    assert!(over[0].contains("file in the project"));
    let rows: Vec<i64> = (0..20_000).collect();
    let json = check(&notes, json!({ "summary": "x", "outputs": { "notes": "ok", "data": { "rows": rows } } })).unwrap_err();
    assert!(json[0].contains("at most 64 KiB"), "json outputs count too");
}

/// "refuses outputs that are not an object"
#[test]
fn refuses_outputs_that_are_not_an_object() {
    let problems = check(&decl(), json!({ "outcome": "approved", "summary": "x", "outputs": ["a"] })).unwrap_err();
    assert!(problems[0].starts_with("outputs must be an object with `pr_url`"), "{problems:?}");
}

/// "coerces outputs exactly as run inputs are coerced (§4.2): plain decimal numerals, true/false"
#[test]
fn coerces_outputs_exactly_as_run_inputs_are_coerced() {
    let typed = declared(json!({
        "outputs": [
            { "name": "n", "type": "number", "required": false },
            { "name": "b", "type": "boolean", "required": false },
            { "name": "s", "type": "string", "required": false },
        ],
    }));
    let outputs_of = |outputs: Value| {
        check(&typed, json!({ "summary": "x", "outputs": outputs })).ok().map(|report| report["outputs"].clone())
    };
    assert_eq!(outputs_of(json!({ "n": " 3.5 ", "b": "true", "s": "t" })), Some(json!({ "n": 3.5, "b": true, "s": "t" })));
    assert_eq!(outputs_of(json!({ "n": "-42" })), Some(json!({ "n": -42 })));
    for bad in ["", "0x1f", "0b11", "0o7", "1e3", "+1", ".5", "1.", "Infinity"] {
        assert_eq!(outputs_of(json!({ "n": bad })), None, "rejects {bad:?}");
    }
    assert_eq!(outputs_of(json!({ "s": 5 })), None);
    assert_eq!(outputs_of(json!({ "b": "True" })), None);
}

fn with_outcomes() -> WorkflowNode {
    block("Review", "agent", json!({ "outcomes": [{ "id": "approved" }, { "id": "changes_requested" }] }))
}
fn plain() -> WorkflowNode {
    block("Plain", "agent", Value::Null)
}

/// "a disabled block passes through on its first outcome, else success"
#[test]
fn a_disabled_block_passes_through_on_its_first_outcome_else_success() {
    assert_eq!(pass_through_handle(&with_outcomes()), "outcome:approved");
    assert_eq!(pass_through_handle(&plain()), "success");
    assert_eq!(pass_through_handle(&block("t", "trigger.manual", Value::Null)), "success");
}

/// "a pin picks the outcome handle, and needs a declared outcome"
#[test]
fn a_pin_picks_the_outcome_handle_and_needs_a_declared_outcome() {
    let (with_outcomes, plain) = (with_outcomes(), plain());
    let handle = |node: &WorkflowNode, value: Value| pinned_handle(node, &value);
    assert_eq!(
        handle(&with_outcomes, json!({ "outcome": "changes_requested", "text": "" })).as_deref(),
        Some("outcome:changes_requested")
    );
    assert_eq!(handle(&with_outcomes, json!({ "text": "" })), None);
    assert_eq!(handle(&with_outcomes, json!({ "outcome": "nope" })), None);
    assert_eq!(handle(&plain, json!({ "text": "" })).as_deref(), Some("success"));
    assert_eq!(handle(&block("s", "stop", Value::Null), json!(1)), None);
    assert_eq!(pinned_outcome_problem(&plain, &json!({})), None);
    assert!(pinned_outcome_problem(&with_outcomes, &json!(5)).unwrap().contains("must include \"outcome\""));
}

/// "a disabled gate takes its first choice; a pinned gate the choice its pin names (§7.5)"
#[test]
fn a_disabled_gate_takes_its_first_choice_a_pinned_gate_the_choice_its_pin_names() {
    let choices = json!([{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject" }]);
    let gate = block("Gate", "gate", json!({ "question": "Ship?", "choices": choices }));
    assert_eq!(pass_through_handle(&gate), "choice:approve");
    assert_eq!(pinned_handle(&gate, &json!({ "choice": "reject" })).as_deref(), Some("choice:reject"));
    assert_eq!(pinned_handle(&gate, &json!({ "choice": "nope" })), None);
    assert_eq!(pinned_handle(&gate, &json!({ "outcome": "approve" })), None);
    assert_eq!(pinned_outcome_problem(&gate, &json!({})), None);
}
