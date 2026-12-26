use orq_api_workflows_2::api_pkg::workflows::summary_errors::{WorkflowSummaryErrors, workflow_summary_errors};
use orq_api_workflows_3::api_pkg::workflows::testing::T0;
use serde_json::json;

use super::super::test_support::{edge, edge_from, edge_id, named, node, spread, workflow, workflow_with};
use super::*;
use WorkflowProblemSeverity::{Error, Info, Warning};

fn codes(problems: &[WorkflowProblem]) -> Vec<&str> {
    problems.iter().map(|problem| problem.code.as_str()).collect()
}
fn sorted_codes(problems: &[WorkflowProblem]) -> Vec<&str> {
    let mut codes = codes(problems);
    codes.sort_unstable();
    codes
}
fn problems_with(input: &Value, opts: &ValidateWorkflowOptions) -> Vec<WorkflowProblem> {
    validate_workflow(input, opts).problems
}
fn problems_of(input: &Value) -> Vec<WorkflowProblem> {
    problems_with(input, &ValidateWorkflowOptions::default())
}
fn only<'a>(problems: &'a [WorkflowProblem], code: &str) -> Vec<&'a WorkflowProblem> {
    problems.iter().filter(|problem| problem.code == code).collect()
}
fn count(problems: &[WorkflowProblem], code: &str) -> usize {
    only(problems, code).len()
}
fn errors(problems: &[WorkflowProblem]) -> Vec<&WorkflowProblem> {
    problems.iter().filter(|problem| problem.severity == Error).collect()
}
fn edge_ids<'a>(problems: &'a [WorkflowProblem], code: &str) -> Vec<&'a str> {
    only(problems, code).into_iter().map(|problem| problem.edge_id.as_deref().unwrap_or("-")).collect()
}
fn node_ids<'a>(problems: &'a [WorkflowProblem], code: &str) -> Vec<&'a str> {
    only(problems, code).into_iter().map(|problem| problem.node_id.as_deref().unwrap_or("-")).collect()
}
fn fields<'a>(problems: &'a [WorkflowProblem], code: &str) -> Vec<&'a str> {
    only(problems, code).into_iter().map(field).collect()
}
fn field(problem: &WorkflowProblem) -> &str {
    problem.field.as_deref().unwrap_or("-")
}
/// `[severity, field]` of each.
fn places<'a>(problems: &'a [WorkflowProblem], code: &str) -> Vec<(WorkflowProblemSeverity, &'a str)> {
    only(problems, code).into_iter().map(|problem| (problem.severity, field(problem))).collect()
}
/// The first problem of `code`, whose message holds `text`.
fn assert_message(problems: &[WorkflowProblem], code: &str, text: &str) {
    let message = only(problems, code).first().map(|problem| problem.message.as_str()).unwrap_or_else(|| panic!("no {code}: {problems:?}"));
    assert!(message.contains(text), "{message}");
}
fn strings(list: &[&str]) -> Option<Vec<String>> {
    Some(list.iter().map(|item| item.to_string()).collect())
}

fn manual() -> Value {
    named("t", "trigger.manual", "Manual", Value::Null)
}
fn code(id: &str, name: &str) -> Value {
    named(id, "code", name, Value::Null)
}
fn agent(id: &str, prompt: &str) -> Value {
    agent_with(id, prompt, Value::Null)
}
fn agent_with(id: &str, prompt: &str, extra: Value) -> Value {
    node(id, "agent", spread(&json!({ "prompt": { "kind": "text", "text": prompt } }), extra), Value::Null)
}

/// "has no problems and parses"
#[test]
fn a_valid_workflow_has_no_problems_and_parses() {
    let wf = workflow(
        &[
            manual(),
            agent("Review", "Review {branch}: {{ trigger.input | json }}"),
            node("Post", "http", json!({ "url": "https://x.test/{{ nodes.Review.output.text }}" }), Value::Null),
        ],
        &[edge("t", "Review"), edge("Review", "Post")],
    );
    let result = validate_workflow(&wf, &ValidateWorkflowOptions { secret_names: strings(&[]), ..Default::default() });
    assert_eq!(result.problems, []);
    assert_eq!(result.workflow.unwrap().id, "wf-1");
    assert!(!has_workflow_errors(&result.problems));
}

/// "rejects a non-object and non-JSON"
#[test]
fn rejects_a_non_object_and_non_json() {
    assert_eq!(codes(&problems_of(&Value::Null)), ["schema"]);
    assert_eq!(codes(&problems_of(&json!([]))), ["schema"]);
    // TS uses a cyclic object, which a `Value` cannot be; nesting past what JSON is written to fails the same way.
    let deep = (0..600).fold(Value::Null, |inner, _| json!([inner]));
    assert_eq!(codes(&problems_of(&spread(&workflow(&[], &[]), json!({ "deep": deep })))), ["not_json"]);
}

/// "maps record issues to fields, and still checks the blocks"
#[test]
fn maps_record_issues_to_fields_and_still_checks_the_blocks() {
    let wf = spread(&workflow(&[manual(), agent("A", "")], &[edge("t", "A")]), json!({ "name": "", "createdAt": "yesterday" }));
    let result = validate_workflow(&wf, &ValidateWorkflowOptions::default());
    assert_eq!(result.workflow, None);
    let mut schema = fields(&result.problems, "schema");
    schema.sort_unstable();
    assert_eq!(schema, ["createdAt", "name"]);
    assert_eq!(count(&result.problems, "empty_prompt"), 1, "the block is still checked");
}

/// "a broken block reports its own problem with its id; the others are still checked"
#[test]
fn a_broken_block_reports_its_own_problem_the_others_are_still_checked() {
    let mut wf = workflow(&[manual(), agent("Good", "{{ nodes.Nope.output }}")], &[edge("t", "Good")]);
    let config = json!({ "prompt": { "kind": "text", "text": "x" }, "chain": [] });
    let bad = json!({ "id": "bad", "name": "Bad", "type": "agent", "position": { "x": 0, "y": 0 }, "config": config });
    wf["nodes"].as_array_mut().unwrap().push(bad);
    let result = validate_workflow(&wf, &ValidateWorkflowOptions::default());
    assert_eq!(result.workflow, None);
    assert_eq!(node_ids(&result.problems, "schema"), ["bad"]);
    assert_eq!(fields(&result.problems, "schema"), ["config.chain"]);
    assert_eq!(count(&result.problems, "unknown_reference"), 1);
}

/// "unknown block types and bad edges are schema problems"
#[test]
fn unknown_block_types_and_bad_edges_are_schema_problems() {
    let odd = json!({ "id": "x", "name": "X", "type": "teleport", "position": { "x": 0, "y": 0 }, "config": {} });
    let mut wf = spread(&workflow(&[manual()], &[]), json!({ "edges": [{ "id": "e1", "source": "t" }] }));
    wf["nodes"].as_array_mut().unwrap().push(odd);
    let problems = problems_of(&wf);
    assert!(node_ids(&problems, "schema").contains(&"x"));
    assert!(edge_ids(&problems, "schema").contains(&"e1"));
}

/// "nodes and edges must be lists"
#[test]
fn nodes_and_edges_must_be_lists() {
    let problems = problems_of(&spread(&workflow(&[], &[]), json!({ "nodes": {}, "edges": 3 })));
    assert!(problems.iter().any(|problem| field(problem) == "nodes"));
    assert!(problems.iter().any(|problem| field(problem) == "edges"));
}

/// "counts blocks, connections, name length and size"
#[test]
fn counts_blocks_connections_name_length_and_size() {
    let has = |input: Value, code: &str| codes(&problems_of(&input)).contains(&code);
    let many: Vec<_> = (0..=200).map(|i| named(&format!("n{i}"), "note", &format!("N{i}"), Value::Null)).collect();
    assert!(has(workflow(&many, &[]), "too_many_nodes"));
    let wf = workflow(&[manual(), code("c", "C")], &[]);
    let edges: Vec<_> = (0..=400).map(|i| edge_id("t", "c", "success", &format!("e{i}"))).collect();
    assert!(has(spread(&wf, json!({ "edges": edges })), "too_many_edges"));
    assert!(has(spread(&wf, json!({ "name": "x".repeat(121) })), "name_too_long"));
    let huge = named("big", "note", "Big", json!({ "text": "x".repeat(2 * 1024 * 1024) }));
    assert!(has(workflow(&[manual(), huge], &[]), "definition_too_large"));
    let unicode = named("big", "note", "Big", json!({ "text": "😀".repeat(600_000) }));
    assert!(has(workflow(&[manual(), unicode], &[]), "definition_too_large"));
}

/// "unique ids and names, valid names"
#[test]
fn unique_ids_and_names_valid_names() {
    let nodes = [manual(), code("a", "Same"), code("a", "Other"), code("b", "Same"), code("c", "has space"), code("d", "9lives")];
    let problems = problems_of(&spread(&workflow(&[manual()], &[]), json!({ "nodes": nodes })));
    assert_eq!(count(&problems, "duplicate_node_id"), 1);
    assert_eq!(count(&problems, "duplicate_node_name"), 1);
    assert_eq!(node_ids(&problems, "invalid_node_name"), ["c", "d"]);
}

/// "each integrity rule"
#[test]
fn edges_each_integrity_rule() {
    let wf = workflow(
        &[
            manual(),
            named("if", "if", "Check", Value::Null),
            code("a", "A"),
            named("stop", "stop", "End", Value::Null),
            named("note", "note", "Note", Value::Null),
        ],
        &[],
    );
    let edges = [
        edge_id("t", "if", "success", "ok"),
        edge_id("ghost", "a", "success", "e-src"),
        edge_id("if", "ghost", "true", "e-tgt"),
        edge_id("if", "a", "success", "e-handle"),
        edge_id("a", "t", "success", "e-trigger"),
        edge_id("a", "note", "success", "e-note"),
        edge_id("stop", "a", "success", "e-stop"),
        edge_id("a", "a", "success", "e-self"),
        edge_id("if", "a", "true", "e-1"),
        edge_id("if", "a", "true", "e-dup"),
        edge_id("if", "a", "false", "ok"),
    ];
    let problems = problems_of(&spread(&wf, json!({ "edges": edges })));
    for (code, ids) in [
        ("edge_unknown_source", &["e-src"][..]),
        ("edge_unknown_target", &["e-tgt"]),
        ("edge_invalid_handle", &["e-handle", "e-stop"]),
        ("edge_target_no_input", &["e-trigger", "e-note"]),
        ("edge_self_loop", &["e-self"]),
        ("duplicate_edge", &["e-dup"]),
        ("duplicate_edge_id", &["ok"]),
    ] {
        assert_eq!(edge_ids(&problems, code), ids, "{code}");
    }
}

/// "switch handles follow its cases"
#[test]
fn switch_handles_follow_its_cases() {
    let cases = json!([{ "label": "A", "combine": "all", "rules": [{ "left": "{{ input }}", "op": "exists" }] }]);
    let switch = named("sw", "switch", "Route", json!({ "cases": cases, "fallback": false }));
    let wf = workflow(
        &[manual(), switch, code("a", "A")],
        &[
            edge("t", "sw"),
            edge_id("sw", "a", "case:0", "good"),
            edge_id("sw", "a", "case:1", "bad"),
            edge_id("sw", "a", "default", "nofallback"),
        ],
    );
    assert_eq!(edge_ids(&problems_of(&wf), "edge_invalid_handle"), ["bad", "nofallback"]);
}

/// "cycles"
#[test]
fn cycles() {
    let problems =
        problems_of(&workflow(&[manual(), code("a", "A"), code("b", "B")], &[edge("t", "a"), edge("a", "b"), edge("b", "a")]));
    // An ordinary edge back to an earlier block is named, with the fix.
    assert_eq!(edge_ids(&problems, "cycle"), ["b-success-a"]);
    let message = &only(&problems, "cycle")[0].message;
    assert!(re!(r"^B → A goes back to an earlier block \(.*\): make it a loop edge with a limit").test(message), "{message}");
}

// Loop edges (spec 2026-11-10 §7.1)

fn loop_edge(source: &str, target: &str, handle: &str) -> Value {
    spread(&edge_from(source, target, handle), json!({ "loop": { "maxLoops": 2, "session": "continue" } }))
}
fn reviewer() -> Value {
    reviewer_with(json!([{ "id": "approved" }, { "id": "changes" }]), Value::Null)
}
fn reviewer_with(outcomes: Value, extra: Value) -> Value {
    let config = json!({ "prompt": { "kind": "text", "text": "Review" }, "outcomes": outcomes });
    node("review", "agent", config, spread(&json!({ "name": "Review" }), extra))
}
fn fixer() -> Value {
    agent("Fix", "Fix it. {{ loop.feedback | default(\"\") }} (pass {{ loop.pass }})")
}
fn done() -> Value {
    named("done", "stop", "Done", json!({ "as": "success" }))
}
fn loop_base(extra: &[Value]) -> Value {
    let edges = [&[edge("t", "Fix"), edge("Fix", "review"), edge_from("review", "done", "outcome:approved")], extra].concat();
    workflow(&[manual(), fixer(), reviewer(), done()], &edges)
}

/// "a loop edge back to an ancestor is valid, and the forward graph has no cycle"
#[test]
fn a_loop_edge_back_to_an_ancestor_is_valid() {
    let problems = problems_of(&loop_base(&[loop_edge("review", "Fix", "outcome:changes")]));
    assert_eq!(errors(&problems), Vec::<&WorkflowProblem>::new());
    assert_eq!(count(&problems, "cycle"), 0);
    assert_eq!(count(&problems, "unknown_reference"), 0, "loop is an expression root");
}

/// "an if/switch branch and a plain success output may loop too"
#[test]
fn an_if_switch_branch_and_a_plain_success_output_may_loop_too() {
    let check = json!({ "combine": "all", "rules": [{ "left": "{{ input }}", "op": "isTrue" }] });
    let wf = workflow(
        &[manual(), code("a", "A"), named("chk", "if", "Check", check), code("b", "B")],
        &[
            edge("t", "a"),
            edge("a", "chk"),
            loop_edge("chk", "a", "false"),
            edge_from("chk", "b", "true"),
            loop_edge("b", "a", "success"),
        ],
    );
    assert_eq!(errors(&problems_of(&wf)), Vec::<&WorkflowProblem>::new());
}

/// "a loop edge may not leave the error output"
#[test]
fn a_loop_edge_may_not_leave_the_error_output() {
    let problems = problems_of(&loop_base(&[loop_edge("review", "Fix", "error")]));
    assert_eq!(edge_ids(&problems, "loop_from_error"), ["review-error-Fix"]);
}

/// "a loop edge must go back to an ancestor of its source"
#[test]
fn a_loop_edge_must_go_back_to_an_ancestor_of_its_source() {
    // Forward, to a block after the source.
    let problems = problems_of(&workflow(
        &[manual(), fixer(), reviewer(), code("done", "Done")],
        &[edge("t", "Fix"), edge("Fix", "review"), loop_edge("review", "done", "outcome:approved")],
    ));
    assert_eq!(edge_ids(&problems, "loop_not_ancestor"), ["review-outcome:approved-done"]);
    // Sideways, to a parallel branch.
    let problems = problems_of(&workflow(
        &[manual(), fixer(), reviewer(), code("side", "Side")],
        &[edge("t", "Fix"), edge("t", "side"), edge("Fix", "review"), loop_edge("review", "side", "outcome:changes")],
    ));
    assert_eq!(edge_ids(&problems, "loop_not_ancestor"), ["review-outcome:changes-side"]);
}

/// "a loop edge cannot go back to a trigger"
#[test]
fn a_loop_edge_cannot_go_back_to_a_trigger() {
    let problems = problems_of(&loop_base(&[loop_edge("review", "t", "outcome:changes")]));
    assert_eq!(count(&problems, "edge_target_no_input"), 1);
    assert_message(&problems, "edge_target_no_input", "loop edge cannot go back to a trigger");
}

/// "a handle with a loop edge carries nothing else"
#[test]
fn a_handle_with_a_loop_edge_carries_nothing_else() {
    let extra = [loop_edge("review", "Fix", "outcome:changes"), edge_from("review", "done", "outcome:changes")];
    assert_eq!(edge_ids(&problems_of(&loop_base(&extra)), "loop_handle_shared"), ["review-outcome:changes-Fix"]);
    let two_loops = problems_of(&workflow(
        &[manual(), code("a", "A"), fixer(), reviewer()],
        &[
            edge("t", "a"),
            edge("a", "Fix"),
            edge("Fix", "review"),
            loop_edge("review", "Fix", "outcome:changes"),
            loop_edge("review", "a", "outcome:changes"),
        ],
    ));
    assert_eq!(count(&two_loops, "loop_handle_shared"), 2);
}

/// "maxLoops is a whole number from 1 to 20"
#[test]
fn max_loops_is_a_whole_number_from_1_to_20() {
    let at = |settings: Value| {
        let mut wf = loop_base(&[loop_edge("review", "Fix", "outcome:changes")]);
        wf["edges"][3]["loop"] = settings;
        problems_of(&wf)
    };
    for max_loops in [json!(0), json!(21), json!(1.5), json!("2")] {
        let problems = at(json!({ "maxLoops": max_loops, "session": "new" }));
        assert_eq!(edge_ids(&problems, "loop_limit_range"), ["review-outcome:changes-Fix"], "{max_loops}");
    }
    assert_eq!(count(&at(json!({ "maxLoops": 2, "session": "sometimes" })), "schema"), 1);
}

/// "an ordinary edge back next to a loop edge is still a cycle naming the edge"
#[test]
fn an_ordinary_edge_back_next_to_a_loop_edge_is_still_a_cycle_naming_the_edge() {
    let problems = problems_of(&loop_base(&[loop_edge("review", "Fix", "outcome:changes"), edge("done", "Fix")]));
    // `done` is a Stop (no outputs): the back edge fails on its handle first.
    assert_eq!(count(&problems, "edge_invalid_handle"), 1);
    let wf = workflow(
        &[manual(), fixer(), reviewer(), code("after", "After")],
        &[
            edge("t", "Fix"),
            edge("Fix", "review"),
            loop_edge("review", "Fix", "outcome:changes"),
            edge_from("review", "after", "outcome:approved"),
            edge("after", "Fix"),
        ],
    );
    assert_eq!(edge_ids(&problems_of(&wf), "cycle"), ["after-success-Fix"]);
}

/// "{{ loop.* }}: only pass and feedback; outside a loop, or feedback off the target, warns"
#[test]
fn loop_references_only_pass_and_feedback() {
    let wf = workflow(
        &[manual(), agent("Pre", "{{ loop.pass }}"), fixer(), reviewer(), agent("Done", "{{ loop.feedback }} {{ loop.count }}")],
        &[
            edge("t", "Pre"),
            edge("Pre", "Fix"),
            edge("Fix", "review"),
            edge_from("review", "Done", "outcome:approved"),
            loop_edge("review", "Fix", "outcome:changes"),
        ],
    );
    let problems = problems_of(&wf);
    assert_eq!(node_ids(&problems, "loop_outside_loop"), ["Pre"]);
    assert_eq!(node_ids(&problems, "loop_feedback_not_target"), ["Done"]);
    assert_eq!(node_ids(&problems, "unknown_reference"), ["Done"]);
}

/// "a gate choice may loop; an outcome block's absent success handle may not, loop or not"
#[test]
fn a_gate_choice_may_loop_an_outcome_blocks_absent_success_handle_may_not() {
    let choices = json!([{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject" }]);
    let gate = named("g", "gate", "Gate", json!({ "question": "Ship?", "choices": choices }));
    let nodes = [manual(), fixer(), reviewer(), gate, done()];
    let mut edges = vec![
        edge("t", "Fix"),
        edge("Fix", "review"),
        loop_edge("review", "Fix", "outcome:changes"),
        edge_from("review", "g", "outcome:approved"),
        loop_edge("g", "Fix", "choice:reject"),
        edge_from("g", "done", "choice:approve"),
    ];
    assert_eq!(errors(&problems_of(&workflow(&nodes, &edges))), Vec::<&WorkflowProblem>::new());
    edges.push(edge_from("g", "done", "choice:reject"));
    assert_eq!(edge_ids(&problems_of(&workflow(&nodes, &edges)), "loop_handle_shared"), ["g-choice:reject-Fix"]);
    let invalid = |handle: &str| count(&problems_of(&loop_base(&[loop_edge("review", "Fix", handle)])), "edge_invalid_handle");
    assert_eq!(invalid("success"), 1);
    assert_eq!(invalid("choice:changes"), 1, "an agent has no choice handles");
}

/// "a disabled block whose pass-through handle carries a loop edge warns that the loop is not taken"
#[test]
fn a_disabled_block_whose_pass_through_handle_carries_a_loop_edge_warns() {
    let edges = [
        edge("t", "Fix"),
        edge("Fix", "review"),
        edge_from("review", "done", "outcome:approved"),
        loop_edge("review", "Fix", "outcome:changes"),
    ];
    let disabled = |outcomes: Value| {
        problems_of(&workflow(&[manual(), fixer(), reviewer_with(outcomes, json!({ "disabled": true })), done()], &edges))
    };
    let problems = disabled(json!([{ "id": "changes" }, { "id": "approved" }]));
    assert_eq!(edge_ids(&problems, "loop_from_disabled"), ["review-outcome:changes-Fix"]);
    assert_eq!(only(&problems, "loop_from_disabled")[0].severity, Warning);
    // Its first outcome is not the loop's: nothing to say beyond the pass-through warning.
    let problems = disabled(json!([{ "id": "approved" }, { "id": "changes" }]));
    assert_eq!(count(&problems, "loop_from_disabled"), 0);
    assert_eq!(count(&problems, "disabled_takes_first_outcome"), 1);
}

/// "a block reading a later block of its loop is told it reads the previous pass"
#[test]
fn a_block_reading_a_later_block_of_its_loop_is_told_it_reads_the_previous_pass() {
    let problems = problems_of(&workflow(
        &[manual(), agent("Fix", "Fix: {{ nodes.Review.output.summary }}"), reviewer(), done()],
        &[
            edge("t", "Fix"),
            edge("Fix", "review"),
            edge_from("review", "done", "outcome:approved"),
            loop_edge("review", "Fix", "outcome:changes"),
        ],
    ));
    assert_eq!(count(&problems, "reference_not_upstream"), 1);
    assert_message(&problems, "reference_not_upstream", "previous loop pass");
}

// Templates

/// "syntax errors in every template field"
#[test]
fn syntax_errors_in_every_template_field() {
    let bad = "{{ nope }}";
    let rules = json!([{ "left": bad, "op": "equals", "right": bad }]);
    let http = json!({
        "url": format!("https://x.test/{bad}"),
        "headers": [{ "name": "A", "value": bad }],
        "query": [{ "name": "q", "value": bad }],
        "body": { "kind": "json", "value": bad },
    });
    let form = json!({ "url": "https://x.test", "body": { "kind": "form", "fields": [{ "name": "f", "value": bad }] } });
    let nodes = [
        manual(),
        agent_with("Ag", bad, json!({ "session": { "kind": "new", "title": bad } })),
        named("sh", "shell", "Sh", json!({ "env": [{ "name": "X", "value": bad }] })),
        named("http", "http", "Http", http),
        named("form", "http", "Form", form),
        named("if", "if", "If", json!({ "rules": rules })),
        named("sw", "switch", "Sw", json!({ "cases": [{ "label": "c", "combine": "all", "rules": rules }] })),
        named("stop", "stop", "Stop", json!({ "value": bad, "message": bad })),
        named("wf", "workflow", "Sub", json!({ "workflowId": "other", "input": bad })),
        named("saved", "agent", "Saved", json!({ "prompt": { "kind": "saved", "promptId": "p1", "append": bad } })),
    ];
    let edges: Vec<_> = nodes[1..].iter().map(|node| edge("t", node["id"].as_str().unwrap())).collect();
    let problems = problems_of(&workflow(&nodes, &edges));
    let syntax: Vec<_> = only(&problems, "template_syntax")
        .into_iter()
        .map(|problem| format!("{}:{}", problem.node_id.as_deref().unwrap(), field(problem)))
        .collect();
    assert_eq!(
        syntax,
        [
            "Ag:config.prompt.text",
            "Ag:config.session.title",
            "sh:config.env.0.value",
            "http:config.url",
            "http:config.headers.0.value",
            "http:config.query.0.value",
            "http:config.body.value",
            "form:config.body.fields.0.value",
            "if:config.rules.0.left",
            "if:config.rules.0.right",
            "sw:config.cases.0.rules.0.left",
            "sw:config.cases.0.rules.0.right",
            "stop:config.value",
            "stop:config.message",
            "wf:config.input",
            "saved:config.prompt.append",
        ]
    );
}

/// "code source is JavaScript, not a template"
#[test]
fn code_source_is_javascript_not_a_template() {
    let code = named("c", "code", "C", json!({ "source": "export default () => `{{ nope }}`" }));
    assert_eq!(problems_of(&workflow(&[manual(), code], &[edge("t", "c")])), []);
}

/// "unknown blocks are errors; blocks that do not run first are warnings"
#[test]
fn unknown_blocks_are_errors_blocks_that_do_not_run_first_are_warnings() {
    let prompt = "{{ nodes.First.output.text }} {{ nodes.Third.output.text }} {{ nodes.Ghost.output }} {{ nodes.Second.status }} {{ nodes[0] }}";
    let problems = problems_of(&workflow(
        &[manual(), agent("First", "go"), agent("Second", prompt), agent("Third", "x")],
        &[edge("t", "First"), edge("First", "Second"), edge("Second", "Third")],
    ));
    assert_eq!(node_ids(&problems, "unknown_reference"), ["Second", "Second"]);
    assert!(only(&problems, "unknown_reference").iter().all(|problem| problem.severity == Error));
    assert_eq!(node_ids(&problems, "reference_not_upstream"), ["Second", "Second"]);
    assert!(only(&problems, "reference_not_upstream").iter().all(|problem| problem.severity == Warning));
}

/// "{{ }} in a shell script is refused with the fix"
#[test]
fn a_template_in_a_shell_script_is_refused_with_the_fix() {
    let at = |script: &str| {
        problems_of(&workflow(&[manual(), named("sh", "shell", "Sh", json!({ "script": script }))], &[edge("t", "sh")]))
    };
    assert_eq!(fields(&at("echo \"{{ input.x }}\""), "shell_template"), ["config.script"]);
    assert_eq!(at("docker inspect -f '{{.State.Status}}' app"), []);
}

/// "secrets: unknown names, whole-store reads, and prompts"
#[test]
fn secrets_unknown_names_whole_store_reads_and_prompts() {
    let headers = json!([{ "name": "Auth", "value": "Bearer {{ secrets.TOKEN }} {{ secrets.MISSING }}" }]);
    let wf = workflow(
        &[
            manual(),
            named("h", "http", "H", json!({ "url": "https://x.test", "headers": headers })),
            named("h2", "http", "H2", json!({ "url": "https://x.test/{{ secrets }}" })),
            agent("Ag", "Use {{ secrets.TOKEN }} and {{ secrets.TOKEN }}"),
        ],
        &[edge("t", "h"), edge("t", "h2"), edge("t", "Ag")],
    );
    let problems = problems_with(&wf, &ValidateWorkflowOptions { secret_names: strings(&["TOKEN"]), ..Default::default() });
    assert_eq!(node_ids(&problems, "unknown_secret"), ["h"]);
    assert_eq!(fields(&problems, "unknown_secret"), ["config.headers.0.value"]);
    assert_eq!(count(&problems, "secret_reference"), 1);
    assert_eq!(count(&problems, "secret_in_prompt"), 1, "once per field");
    assert_eq!(only(&problems, "secret_in_prompt")[0].severity, Warning);
    assert_eq!(count(&problems_of(&wf), "unknown_secret"), 0, "without the names, nothing is unknown");
}

/// "a secret in a chat title is a note, not a transcript warning"
#[test]
fn a_secret_in_a_chat_title_is_a_note_not_a_transcript_warning() {
    let session = json!({ "kind": "new", "title": "{{ secrets.TOKEN }} {{ secrets.KEY }} {{ secrets.TOKEN }}" });
    let wf = workflow(&[manual(), agent_with("Ag", "Go", json!({ "session": session }))], &[edge("t", "Ag")]);
    let problems = problems_with(&wf, &ValidateWorkflowOptions { secret_names: strings(&["TOKEN", "KEY"]), ..Default::default() });
    assert_eq!(count(&problems, "secret_in_prompt"), 0, "a title is never sent to the agent");
    let title = (Info, "config.session.title");
    assert_eq!(places(&problems, "secret_in_title"), [title, title], "once per secret");
}

/// "untrusted git text in a prompt warns"
#[test]
fn untrusted_git_text_in_a_prompt_warns() {
    let pr = named("git", "trigger.git", "PR", json!({ "event": { "kind": "pull_request", "actions": ["opened"] } }));
    let tag = named("tag", "trigger.git", "Tag", json!({ "event": { "kind": "tag", "pattern": "v*" } }));
    let warnings = |wf: Value| count(&problems_of(&wf), "untrusted_prompt_input");
    for (prompt, from, warns) in [
        ("Title {{ trigger.pr.title }}", "git", true),
        ("{{ trigger.release.body }}", "tag", true),
        ("{{ trigger.pr | json }}", "tag", true),
        ("{{ trigger.pr.number }}", "git", false),
        ("{{ trigger.tag }}", "tag", false),
        ("{{ trigger | json }}", "git", true),
        ("{{ trigger | json }}", "tag", false),
        ("{{ input.pr.body }}", "git", true),
        ("{{ input.pr.body }}", "tag", false),
        ("{{ nodes.PR.output.pr.body }}", "git", true),
        ("{{ nodes.PR.status }}", "git", false),
    ] {
        let wf = workflow(&[pr.clone(), tag.clone(), agent("Ag", prompt)], &[edge(from, "Ag")]);
        assert_eq!(warnings(wf), usize::from(warns), "{prompt} after {from}");
    }
    let body = json!({ "kind": "json", "value": "{{ trigger.pr.body | json }}" });
    let http = named("h", "http", "H", json!({ "url": "https://x.test", "body": body }));
    assert_eq!(warnings(workflow(&[pr.clone(), http], &[edge("git", "h")])), 0, "data, not a prompt");
    let session = json!({ "kind": "new", "title": "PR: {{ trigger.pr.title }}" });
    let titled = agent_with("Ag", "Review the PR", json!({ "session": session }));
    assert_eq!(warnings(workflow(&[pr, titled], &[edge("git", "Ag")])), 0, "a chat title is not a prompt");
}

// Blocks

/// "agent: empty prompt, saved prompt, chain length, max minutes"
#[test]
fn agent_empty_prompt_saved_prompt_chain_length_max_minutes() {
    let chain = vec![json!({ "agent": "codex", "model": "gpt-5.5", "accounts": {} }); 9];
    let wf = workflow(
        &[
            manual(),
            agent("Empty", "   "),
            node("Saved", "agent", json!({ "prompt": { "kind": "saved", "promptId": "gone" } }), Value::Null),
            agent_with("Long", "x", json!({ "chain": chain, "maxMinutes": 2000 })),
        ],
        &[edge("t", "Empty"), edge("t", "Saved"), edge("t", "Long")],
    );
    let problems = problems_with(&wf, &ValidateWorkflowOptions { saved_prompt_ids: strings(&["p1"]), ..Default::default() });
    assert_eq!(count(&problems, "empty_prompt"), 1);
    assert_eq!(count(&problems, "unknown_saved_prompt"), 1);
    assert_eq!(count(&problems, "chain_too_long"), 1);
    assert_eq!(fields(&problems, "timeout_too_long")[0], "config.maxMinutes");
    assert_eq!(count(&problems_of(&wf), "unknown_saved_prompt"), 0);
}

/// "agent: a profileId no Agent Profile has is flagged (only when the ids are given); a Global block never is"
#[test]
fn agent_a_profile_id_no_agent_profile_has_is_flagged() {
    let wf = workflow(
        &[
            manual(),
            agent_with("Gone", "x", json!({ "profileId": "prof-gone" })),
            agent_with("Kept", "x", json!({ "profileId": "prof-1" })),
            agent("Global", "x"),
        ],
        &[edge("t", "Gone"), edge("t", "Kept"), edge("t", "Global")],
    );
    let problems = problems_with(&wf, &ValidateWorkflowOptions { session_profile_ids: strings(&["prof-1"]), ..Default::default() });
    assert_eq!(places(&problems, "unknown_profile"), [(Warning, "config.profileId")]);
    assert!(only(&problems, "unknown_profile")[0].message.starts_with("Gone: the Agent Profile"));
    assert_eq!(count(&problems_of(&wf), "unknown_profile"), 0, "no ids: nothing checked");
}

fn catalog(agents: &[(&str, Option<bool>, Option<&[&str]>)]) -> ValidateWorkflowOptions {
    let agents = agents
        .iter()
        .map(|(id, enabled, models)| WorkflowAgentCatalogEntry { id: id.to_string(), enabled: *enabled, models: models.and_then(strings) })
        .collect();
    ValidateWorkflowOptions { catalog: Some(Rc::new(WorkflowAgentCatalog { agents })), ..Default::default() }
}

/// "agent: the chain is checked against the host catalogue when one is given"
#[test]
fn agent_the_chain_is_checked_against_the_host_catalogue_when_one_is_given() {
    let chain = json!([
        { "agent": "claude", "model": "opus", "accounts": {} },
        { "agent": "nope", "model": "x", "accounts": {} },
        { "agent": "codex", "model": "gpt-404", "accounts": {} },
        { "agent": "opencode", "model": "anything", "accounts": {} },
        { "agent": "grok", "model": "grok-4", "accounts": {} },
    ]);
    let wf = workflow(&[manual(), agent_with("A", "x", json!({ "chain": chain }))], &[edge("t", "A")]);
    let opts = catalog(&[
        ("claude", None, Some(&["opus", "sonnet"])),
        ("codex", None, Some(&["gpt-5.5"])),
        ("opencode", None, None),
        ("grok", Some(false), Some(&["grok-4"])),
    ]);
    let problems = problems_with(&wf, &opts);
    assert_eq!(places(&problems, "unknown_agent"), [(Error, "config.chain.1.agent"), (Warning, "config.chain.4.agent")]);
    assert_eq!(places(&problems, "unknown_model"), [(Error, "config.chain.2.model"), (Warning, "config.chain.3.model")]);
    let unchecked = problems_of(&wf);
    assert_eq!(count(&unchecked, "unknown_agent") + count(&unchecked, "unknown_model"), 0, "no catalogue, no check");
}

/// "agent: model slugs match exactly — a catalogue shaped like a live Claude one has no bare `opus`"
#[test]
fn agent_model_slugs_match_exactly() {
    let opts = catalog(&[("claude", Some(true), Some(&["default", "opus[1m]", "claude-fable-5[1m]", "sonnet", "haiku"]))]);
    let at = |model: &str| {
        let chain = json!([{ "agent": "claude", "model": model, "accounts": {} }]);
        problems_with(&workflow(&[manual(), agent_with("NightlyTask", "x", json!({ "chain": chain }))], &[edge("t", "NightlyTask")]), &opts)
    };
    assert_eq!(places(&at("opus"), "unknown_model"), [(Error, "config.chain.0.model")]);
    for model in ["default", "opus[1m]", "sonnet"] {
        assert_eq!(count(&at(model), "unknown_model"), 0, "{model}");
    }
    // No alias or case folding.
    assert_eq!(places(&at("Opus[1m]"), "unknown_model")[0].0, Error);
}

/// "agent: continue must name an upstream agent"
#[test]
fn agent_continue_must_name_an_upstream_agent() {
    let at = |from: &str| {
        let session = json!({ "session": { "kind": "continue", "fromNode": from } });
        problems_of(&workflow(
            &[manual(), agent("A", "x"), code("c", "Code"), agent_with("B", "y", session), agent("Later", "z")],
            &[edge("t", "A"), edge("A", "c"), edge("c", "B"), edge("B", "Later")],
        ))
    };
    assert_eq!(count(&at("A"), "continue_invalid"), 0);
    for from in ["Nope", "Code", "Later"] {
        let problems = at(from);
        assert_eq!(node_ids(&problems, "continue_invalid"), ["B"], "{from}");
        assert_eq!(fields(&problems, "continue_invalid"), ["config.session.fromNode"], "{from}");
    }
}

/// "code: size, default export, memory, timeout"
#[test]
fn code_size_default_export_memory_timeout() {
    let source = format!("export default () => 1;//{}", "x".repeat(512 * 1024));
    let big = named("big", "code", "Big", json!({ "source": source }));
    let config = json!({ "source": "module.exports = 1", "memoryMb": 100, "timeoutMinutes": 2000 });
    let no_export = named("ne", "code", "NoExport", config);
    let problems = problems_of(&workflow(&[manual(), big, no_export], &[edge("t", "big"), edge("t", "ne")]));
    for code in ["code_too_large", "code_no_default_export", "memory_out_of_range", "timeout_too_long"] {
        assert_eq!(count(&problems, code), 1, "{code}");
    }
}

/// "http: url and timeout"
#[test]
fn http_url_and_timeout() {
    let nodes = [
        manual(),
        named("h1", "http", "H1", json!({ "url": "" })),
        named("h2", "http", "H2", json!({ "url": "ftp://x" })),
        named("h3", "http", "H3", json!({ "url": "{{ input.url }}", "timeoutSeconds": 4000 })),
    ];
    let problems = problems_of(&workflow(&nodes, &[edge("t", "h1"), edge("t", "h2"), edge("t", "h3")]));
    assert_eq!(sorted_codes(&problems), ["http_url_invalid", "http_url_missing", "timeout_too_long"]);
}

/// "wait, block timeouts"
#[test]
fn wait_block_timeouts() {
    let nodes = [
        manual(),
        named("w1", "wait", "W1", json!({ "kind": "duration", "minutes": 7 * 24 * 60 + 1 })),
        named("w2", "wait", "W2", json!({ "kind": "until", "time": "09:00", "timezone": "Atlantis/Nowhere" })),
        node("sh", "shell", Value::Null, json!({ "name": "Sh", "timeoutMinutes": 24 * 60 + 1 })),
    ];
    let problems = problems_of(&workflow(&nodes, &[edge("t", "w1"), edge("t", "w2"), edge("t", "sh")]));
    assert_eq!(sorted_codes(&problems), ["invalid_timezone", "timeout_too_long", "wait_too_long"]);
}

fn schedule(preset: Value, cron: &str) -> Value {
    named("s", "trigger.schedule", "S", json!({ "preset": preset, "cron": cron }))
}

/// "schedule: cron and zone, preset drift"
#[test]
fn schedule_cron_and_zone_preset_drift() {
    let ok = schedule(json!({ "kind": "minutes", "every": 15 }), "*/15 * * * *");
    assert_eq!(problems_of(&workflow(&[ok.clone()], &[])), []);
    let drift = schedule(json!({ "kind": "minutes", "every": 15 }), "*/10 * * * *");
    assert_eq!(codes(&problems_of(&workflow(&[drift], &[]))), ["schedule_preset_mismatch"]);
    let bad = schedule(json!({ "kind": "cron" }), "every day");
    assert_eq!(codes(&problems_of(&workflow(&[bad], &[]))), ["invalid_cron"]);
    let zone = problems_of(&workflow_with(&[ok], &[], json!({ "settings": { "timezone": "Moon/Base" } })));
    assert_eq!(codes(&zone), ["invalid_timezone", "invalid_cron"]);
    assert_eq!(field(&zone[0]), "settings.timezone");
}

/// "schedule: an 'every N' preset must divide the hour/day — an error on a save, a warning on a stored definition"
#[test]
fn schedule_an_every_n_preset_must_divide_the_hour_or_day() {
    let strict = ValidateWorkflowOptions { strict_schedule_intervals: Some(true), ..Default::default() };
    let uneven = workflow(&[schedule(json!({ "kind": "minutes", "every": 45 }), "*/45 * * * *")], &[]);
    let stored = problems_of(&uneven);
    assert_eq!(codes(&stored), ["schedule_uneven_interval"]);
    assert_eq!(stored[0].severity, Warning);
    let saved = problems_with(&uneven, &strict);
    assert_eq!(codes(&saved), ["schedule_uneven_interval"]);
    assert_eq!((saved[0].severity, field(&saved[0])), (Error, "config.preset"));
    let hours = workflow(&[schedule(json!({ "kind": "hours", "every": 5, "atMinute": 0 }), "0 */5 * * *")], &[]);
    assert_eq!(codes(&problems_with(&hours, &strict)), ["schedule_uneven_interval"]);
    let even = workflow(&[schedule(json!({ "kind": "hours", "every": 6, "atMinute": 0 }), "0 */6 * * *")], &[]);
    assert_eq!(problems_with(&even, &strict), []);
}

/// "git: releases are GitHub only"
#[test]
fn git_releases_are_github_only() {
    let at = |url: &str| {
        let config = json!({ "repo": { "kind": "url", "url": url }, "event": { "kind": "release", "includePrereleases": false } });
        problems_of(&workflow(&[named("g", "trigger.git", "G", config)], &[]))
    };
    assert_eq!(codes(&at("https://bitbucket.org/a/b.git")), ["release_github_only"]);
    assert_eq!(at("git@github.com:a/b.git"), []);
}

/// "sub-workflow: unset, self, unknown"
#[test]
fn sub_workflow_unset_self_unknown() {
    let run = |target: &str, known: Option<Vec<String>>| {
        let wf = workflow(&[manual(), named("s", "workflow", "Sub", json!({ "workflowId": target }))], &[edge("t", "s")]);
        let problems = problems_with(&wf, &ValidateWorkflowOptions { known_workflow_ids: known, ..Default::default() });
        problems.into_iter().map(|problem| problem.code).collect::<Vec<_>>()
    };
    assert_eq!(run("unset", None), ["subworkflow_unset"]);
    assert_eq!(run("wf-1", None), ["subworkflow_self"]);
    assert_eq!(run("other", strings(&["wf-1"])), ["unknown_workflow"]);
    assert_eq!(run("other", strings(&["other"])), Vec::<String>::new());
    assert_eq!(run("other", None), Vec::<String>::new());
}

// The whole graph

/// "no trigger is information only"
#[test]
fn no_trigger_is_information_only() {
    let problems = problems_of(&workflow(&[code("c", "C")], &[]));
    assert_eq!(codes(&problems), ["no_trigger"]);
    assert_eq!(problems[0].severity, Info);
    assert!(!has_workflow_errors(&problems));
}

/// "blocks no trigger reaches never run"
#[test]
fn blocks_no_trigger_reaches_never_run() {
    let nodes = [manual(), code("a", "A"), code("loose", "Loose"), named("n", "note", "N", Value::Null)];
    assert_eq!(node_ids(&problems_of(&workflow(&nodes, &[edge("t", "a")])), "unreachable"), ["loose"]);
}

/// "pinned data"
#[test]
fn pinned_data() {
    let at = |pinned: Value| problems_of(&workflow_with(&[manual()], &[], json!({ "pinned": pinned })));
    assert_eq!(codes(&at(json!({ "t": { "ok": true }, "gone": 1 }))), ["pinned_unknown_node"]);
    assert_eq!(codes(&at(json!({ "t": "x".repeat(1024 * 1024 + 1) }))), ["pinned_too_large"]);
}

/// Not in the TS suite: `Object.entries` lists integer-like ids first, in number order, however they were patched in.
#[test]
fn pinned_data_is_checked_in_the_order_of_object_entries() {
    let mut pinned = json::Map::new();
    for id in ["gone", "10", "2"] {
        pinned.insert(id.into(), json!(1));
    }
    let mut wf = workflow(&[manual()], &[]);
    wf["pinned"] = Value::Object(pinned);
    assert_eq!(fields(&problems_of(&wf), "pinned_unknown_node"), ["pinned.2", "pinned.10", "pinned.gone"]);
}

/// "the result carries schema defaults"
#[test]
fn the_result_carries_schema_defaults() {
    let raw = json!({
        "id": "w",
        "name": "Defaults",
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "nodes": [{ "id": "t", "name": "Manual", "type": "trigger.manual", "position": { "x": 0, "y": 0 }, "config": {} }],
        "createdAt": T0,
        "updatedAt": T0,
    });
    let result = validate_workflow(&raw, &ValidateWorkflowOptions::default());
    assert_eq!(result.problems, []);
    let workflow = result.workflow.unwrap();
    assert_eq!(workflow.settings.overlap.as_str(), "skip");
    assert_eq!(workflow.edges, []);
}

// workflow_summary_errors

fn problem(severity: WorkflowProblemSeverity, n: usize) -> WorkflowProblem {
    WorkflowProblem::new(severity, format!("c{n}"), format!("m{n}")).node(format!("n{n}").as_str()).field("config.x")
}

/// "is a zero count with no list when there are no errors"
#[test]
fn summary_errors_is_a_zero_count_with_no_list_when_there_are_no_errors() {
    let none = WorkflowSummaryErrors { error_count: 0, errors: None, errors_omitted: None };
    assert_eq!(workflow_summary_errors(&[]), none);
    assert_eq!(workflow_summary_errors(&[problem(Warning, 1), problem(Info, 2)]), none);
}

/// "lists the errors only, field-wise, and counts what it leaves out" (a stray key, which TS drops, is not something a
/// `WorkflowProblem` can hold)
#[test]
fn summary_errors_lists_the_errors_only_and_counts_what_it_leaves_out() {
    let some = workflow_summary_errors(&[problem(Warning, 9), problem(Error, 0), problem(Error, 1)]);
    let errors = Some(vec![problem(Error, 0), problem(Error, 1)]);
    assert_eq!(some, WorkflowSummaryErrors { error_count: 2, errors, errors_omitted: None });
    let many = workflow_summary_errors(&(0..8).map(|n| problem(Error, n)).collect::<Vec<_>>());
    assert_eq!(many.error_count, 8);
    assert_eq!(codes(&many.errors.unwrap()), ["c0", "c1", "c2", "c3", "c4"]);
    assert_eq!(many.errors_omitted, Some(3));
}

// Agent outcomes and outputs (spec 2026-11-10 §5.1, §7.5)

fn outcomes() -> Value {
    json!({ "outcomes": [{ "id": "approved", "label": "Approved" }, { "id": "changes_requested" }] })
}
fn review(extra: Value, node_extra: Value) -> Value {
    node("Review", "agent", spread(&json!({ "prompt": { "kind": "text", "text": "Review it" } }), extra), node_extra)
}
fn post() -> Value {
    node("Post", "http", json!({ "url": "https://x.test" }), Value::Null)
}
/// Manual → Review alone.
fn review_only(extra: Value) -> Vec<WorkflowProblem> {
    problems_of(&workflow(&[manual(), review(extra, Value::Null)], &[edge("t", "Review")]))
}
/// Manual → Review → Post, from `handle`.
fn review_then_post(extra: Value, node_extra: Value, handle: &str) -> Vec<WorkflowProblem> {
    let edges = [edge("t", "Review"), edge_from("Review", "Post", handle)];
    problems_of(&workflow(&[manual(), review(extra, node_extra), post()], &edges))
}

/// "accepts 2–12 unique outcomes with edges from their handles"
#[test]
fn accepts_2_to_12_unique_outcomes_with_edges_from_their_handles() {
    assert_eq!(review_then_post(outcomes(), Value::Null, "outcome:approved"), []);
}

/// "refuses one outcome, thirteen, and duplicate ids"
#[test]
fn refuses_one_outcome_thirteen_and_duplicate_ids() {
    assert_message(&review_only(json!({ "outcomes": [{ "id": "a" }] })), "outcomes_count", "declare 2–12 outcomes (it has 1)");
    let many: Vec<_> = (0..13).map(|i| json!({ "id": format!("o{i}") })).collect();
    assert_eq!(count(&review_only(json!({ "outcomes": many })), "outcomes_count"), 1);
    let duplicate = review_only(json!({ "outcomes": [{ "id": "a" }, { "id": "a" }] }));
    assert_eq!(fields(&duplicate, "duplicate_outcome")[0], "config.outcomes.1.id");
}

/// "an outcome's label is at most 80 characters"
#[test]
fn an_outcomes_label_is_at_most_80_characters() {
    let at = |length: usize| review_only(json!({ "outcomes": [{ "id": "a", "label": "x".repeat(length) }, { "id": "b" }] }));
    assert_eq!(count(&at(80), "label_too_long"), 0);
    let problems = at(81);
    assert_eq!(places(&problems, "label_too_long")[0], (Error, "config.outcomes.0.label"));
    assert_message(&problems, "label_too_long", "at most 80 characters");
}

/// "refuses a malformed outcome id through the schema"
#[test]
fn refuses_a_malformed_outcome_id_through_the_schema() {
    let odd = review(json!({ "outcomes": [{ "id": "Approved" }, { "id": "x" }] }), Value::Null);
    let problems = problems_of(&spread(&workflow(&[manual()], &[]), json!({ "nodes": [manual(), odd] })));
    assert!(fields(&problems, "schema").iter().any(|field| field.starts_with("config.outcomes.0.id")), "{problems:?}");
}

/// "an edge from an agent with outcomes must leave an outcome or error handle — never success"
#[test]
fn an_edge_from_an_agent_with_outcomes_must_leave_an_outcome_or_error_handle() {
    assert_message(
        &review_then_post(outcomes(), Value::Null, "success"),
        "edge_invalid_handle",
        "declares outcomes, so it has no \"success\" output: connect from one of outcome:approved, outcome:changes_requested, error",
    );
    assert_eq!(count(&review_then_post(outcomes(), Value::Null, "error"), "edge_invalid_handle"), 0);
    let unknown = review_then_post(outcomes(), Value::Null, "outcome:nope");
    assert_message(&unknown, "edge_invalid_handle", "has no \"outcome:nope\" output");
}

/// "outputs only: success and error stay"
#[test]
fn outputs_only_success_and_error_stay() {
    let outputs = json!({ "outputs": [{ "name": "pr_url", "type": "string" }] });
    assert_eq!(review_then_post(outputs, Value::Null, "success"), []);
}

/// "checks output counts, unique names and enum values"
#[test]
fn checks_output_counts_unique_names_and_enum_values() {
    let at = |outputs: Value| review_only(json!({ "outputs": outputs }));
    let too_many: Vec<_> = (0..21).map(|i| json!({ "name": format!("o{i}"), "type": "string" })).collect();
    assert_eq!(count(&at(json!(too_many)), "outputs_count"), 1);
    let duplicate = at(json!([{ "name": "a", "type": "string" }, { "name": "a", "type": "number" }]));
    assert_eq!(fields(&duplicate, "duplicate_output")[0], "config.outputs.1.name");
    assert_message(&at(json!([{ "name": "env", "type": "enum" }])), "enum_values", "needs 1–50 values (it has 0)");
    assert_message(&at(json!([{ "name": "env", "type": "enum", "values": ["a", "a"] }])), "enum_values", "twice");
    assert_eq!(count(&at(json!([{ "name": "env", "type": "enum", "values": ["stg", "prd"] }])), "enum_values"), 0);
    let ignored = at(json!([{ "name": "n", "type": "number", "values": ["1"] }]));
    assert_eq!(only(&ignored, "enum_values")[0].severity, Warning);
}

/// "warns about a disabled agent with outcomes: it passes through on its first outcome"
#[test]
fn warns_about_a_disabled_agent_with_outcomes() {
    let problems = review_then_post(outcomes(), json!({ "disabled": true }), "outcome:approved");
    assert_message(&problems, "disabled_takes_first_outcome", "first outcome, \"approved\"");
    assert_eq!(only(&problems, "disabled_takes_first_outcome")[0].severity, Warning);
}

/// "a pin on an agent with outcomes must name a declared outcome"
#[test]
fn a_pin_on_an_agent_with_outcomes_must_name_a_declared_outcome() {
    let at = |pin: Value| {
        let edges = [edge("t", "Review"), edge_from("Review", "Post", "outcome:approved")];
        let nodes = [manual(), review(outcomes(), Value::Null), post()];
        problems_of(&workflow_with(&nodes, &edges, json!({ "pinned": { "Review": pin } })))
    };
    let missing = "must include \"outcome\": one of `approved` or `changes_requested`";
    assert_message(&at(json!({ "text": "ok" })), "pinned_outcome_missing", missing);
    assert_eq!(count(&at(json!({ "outcome": "nope" })), "pinned_outcome_missing"), 1);
    assert_eq!(at(json!({ "outcome": "approved", "text": "ok" })), []);
}

// Manual-trigger inputs (spec 2026-11-10 §4)

fn typed(inputs: Value) -> Value {
    named("t", "trigger.manual", "Manual", json!({ "inputs": inputs }))
}
fn env() -> Value {
    json!({ "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true })
}

/// "reports the declaration rules with their fields"
#[test]
fn reports_the_input_declaration_rules_with_their_fields() {
    let inputs = json!([env(), env(), { "name": "n", "type": "number", "default": "x" }]);
    let wf = workflow(&[typed(inputs), agent("A", "Deploy {{ trigger.input.env }}")], &[edge("t", "A")]);
    let problems = problems_of(&wf);
    assert_eq!(fields(&problems, "duplicate_input"), ["config.inputs.1.name"]);
    assert_eq!(fields(&problems, "input_default"), ["config.inputs.2.default"]);
    assert_eq!(node_ids(&problems, "duplicate_input")[0], "t");
    assert!(has_workflow_errors(&problems));
}

/// "warns when an expression reads an input the trigger does not declare"
#[test]
fn warns_when_an_expression_reads_an_input_the_trigger_does_not_declare() {
    let wf = workflow(
        &[
            typed(json!([env()])),
            agent("A", "{{ trigger.input.env }} {{ trigger.input.target }} {{ input.input.region }} {{ input.input.env }}"),
            agent("B", "{{ nodes.Manual.output.input.envv }} {{ nodes.Manual.output.input.env }} {{ trigger.input }}"),
        ],
        &[edge("t", "A"), edge("A", "B")],
    );
    let problems = problems_of(&wf);
    assert_eq!(node_ids(&problems, "undeclared_input"), ["A", "A", "B"]);
    assert_eq!(places(&problems, "undeclared_input"), [(Warning, "config.prompt.text"); 3]);
    let message = |index: usize| only(&problems, "undeclared_input")[index].message.as_str();
    let first = "{{ trigger.input.target }} reads the input \"target\", which the manual trigger does not declare (it declares env)";
    assert!(message(0).contains(first), "{}", message(0));
    assert!(message(1).contains("input.input.region"), "{}", message(1));
    assert!(message(2).contains("envv"), "{}", message(2));
}

/// "no declared inputs: any input reference is fine"
#[test]
fn no_declared_inputs_any_input_reference_is_fine() {
    let wf = workflow(&[manual(), agent("A", "{{ trigger.input.anything }} {{ input.input.x }}")], &[edge("t", "A")]);
    assert_eq!(count(&problems_of(&wf), "undeclared_input"), 0);
}

/// "`input.input.x` is checked only in a block wired straight from a typed trigger"
#[test]
fn input_input_x_is_checked_only_in_a_block_wired_straight_from_a_typed_trigger() {
    let nodes = [typed(json!([env()])), agent("A", "x"), agent("B", "{{ input.input.other }}")];
    assert_eq!(count(&problems_of(&workflow(&nodes, &[edge("t", "A"), edge("A", "B")])), "undeclared_input"), 0);
}
