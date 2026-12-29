//! Port of packages/api/src/workflows/patch.test.ts
use std::cell::RefCell;
use std::collections::HashSet;

use orq_api_workflows_2::api_pkg::workflows::types::{AgentBlockConfig, AgentPrompt, HttpBlockConfig, WorkflowNodeType as T};
use orq_api_workflows_3::api_pkg::workflows::testing::{sequential_ids, test_edge, test_node, test_workflow};
use rt::json::to_value;
use rt::re;

use super::*;

const NOW: &str = "2026-09-28T12:00:00.000Z";

fn env() -> PatchEnvironment {
    let ids = RefCell::new(sequential_ids("id"));
    PatchEnvironment::new(move || ids.borrow_mut()(), || Date::parse(NOW))
}

fn base() -> Workflow {
    let at = |name: &str, x: i64| json!({ "name": name, "position": { "x": x, "y": 0 } });
    test_workflow(
        &[
            test_node("t", T::TriggerManual, Value::Null, at("Manual", 0)),
            test_node("fetch", T::Code, Value::Null, at("Fetch", 320)),
            test_node(
                "fix",
                T::Agent,
                json!({ "prompt": { "kind": "text", "text": "Fix {{ nodes.Fetch.output.tickets | json }} ({{ nodes['Fetch'].status }})" } }),
                at("Fix", 640),
            ),
            test_node(
                "more",
                T::Agent,
                json!({ "prompt": { "kind": "text", "text": "Continue" }, "session": { "kind": "continue", "fromNode": "Fix" } }),
                at("More", 960),
            ),
            test_node(
                "post",
                T::Http,
                json!({
                    "url": "https://x.test/{{ nodes.Fetch.output.id }}",
                    "headers": [{ "name": "X", "value": "{{ nodes.Fix.output.text }}" }],
                }),
                at("Post", 1280),
            ),
        ],
        &[
            test_edge("t", "fetch", None, None),
            test_edge("fetch", "fix", None, None),
            test_edge("fix", "more", None, None),
            test_edge("more", "post", None, None),
        ],
        json!({ "pinned": { "fetch": { "tickets": [] } } }),
    )
}

fn patch_of(ops: Value, workflow: &Workflow) -> Workflow {
    apply_workflow_patch(workflow, &ops, &env()).unwrap()
}
fn patch(ops: Value) -> Workflow {
    patch_of(ops, &base())
}
#[track_caller]
fn patch_error_of(ops: Value, workflow: &Workflow) -> WorkflowPatchError {
    let error = apply_workflow_patch(workflow, &ops, &env()).expect_err("expected a WorkflowPatchError");
    error.downcast_ref::<WorkflowPatchError>().expect("a WorkflowPatchError").clone()
}
#[track_caller]
fn patch_error(ops: Value) -> WorkflowPatchError {
    patch_error_of(ops, &base())
}
#[track_caller]
fn create_error(request: Value) -> WorkflowPatchError {
    let error = create_workflow_from_request(&request, &env()).expect_err("expected a WorkflowPatchError");
    error.downcast_ref::<WorkflowPatchError>().expect("a WorkflowPatchError").clone()
}

#[track_caller]
fn node<'a>(workflow: &'a Workflow, node_ref: &str) -> &'a WorkflowNode {
    find_workflow_node(workflow, node_ref).unwrap()
}
#[track_caller]
fn agent<'a>(workflow: &'a Workflow, node_ref: &str) -> &'a AgentBlockConfig {
    node(workflow, node_ref).config_of().unwrap()
}
#[track_caller]
fn http<'a>(workflow: &'a Workflow, node_ref: &str) -> &'a HttpBlockConfig {
    node(workflow, node_ref).config_of().unwrap()
}
#[track_caller]
fn prompt_text(config: &AgentBlockConfig) -> &str {
    match &config.prompt {
        AgentPrompt::Text { text, .. } => text,
        other => panic!("{other:?}"),
    }
}
fn unique<'a>(ids: impl Iterator<Item = &'a String>) -> usize {
    ids.collect::<HashSet<_>>().len()
}

// applyWorkflowPatch

/// never mutates its input and stamps updatedAt
#[test]
fn never_mutates_its_input_and_stamps_updated_at() {
    let original = base();
    let snapshot = original.clone();
    let result = apply_workflow_patch(&original, &json!([{ "op": "set_enabled", "enabled": true }]), &env()).unwrap();
    assert_eq!(original, snapshot);
    assert!(result.enabled);
    assert_eq!(result.updated_at, NOW);
    assert_eq!(result.revision, original.revision, "the revision is the daemon's");
}

/// add_node mints unique ids and names, fills defaults and merges config
#[test]
fn add_node_mints_ids_and_names_and_merges_config() {
    let result = patch(json!([
        { "op": "add_node", "node": { "type": "agent" } },
        { "op": "add_node", "node": { "type": "agent", "config": { "maxMinutes": 30 } } },
        { "op": "connect", "source": "Post", "target": "Agent" },
    ]));
    let first = node(&result, "Agent");
    let second = node(&result, "Agent2");
    assert_ne!(first.id, second.id);
    assert!(!base().nodes.iter().any(|node| node.id == first.id || node.id == second.id));
    assert_eq!(agent(&result, "Agent2").max_minutes, 30);
    assert_eq!(agent(&result, "Agent2").chain[0].agent, "claude");
    assert_eq!(unique(result.edges.iter().map(|edge| &edge.id)), result.edges.len());
    let last = result.edges.last().unwrap();
    assert_eq!(last.target, first.id);
    assert_eq!(last.source_handle, "success");
}

/// add_node keeps caller identity and position and rejects invalid node data
#[test]
fn add_node_keeps_caller_identity_and_rejects_invalid_data() {
    let result = patch(json!([{ "op": "add_node", "node": { "id": "n1", "type": "note", "name": "Memo", "position": { "x": 5, "y": 6 } } }]));
    assert_eq!(node(&result, "n1").name, "Memo");
    assert_eq!(to_value(&node(&result, "n1").position), json!({ "x": 5, "y": 6 }));
    for bad in [
        json!({ "id": "t", "type": "code" }),
        json!({ "type": "code", "name": "Fetch" }),
        json!({ "type": "code", "name": "bad name" }),
        json!({ "type": "teleport" }),
        json!({ "type": "agent", "config": { "chain": [] } }),
    ] {
        assert_eq!(patch_error(json!([{ "op": "add_node", "node": bad }])).op_index, 0);
    }
}

/// add_node without a position goes clear of a tall switch card, and a note clear of the graph
#[test]
fn add_node_without_a_position_goes_clear_of_a_tall_card() {
    let rules = json!([{ "left": "{{ input }}", "op": "equals", "right": "x" }]);
    let cases = ["a", "b", "c", "d"].map(|label| json!({ "label": label, "rules": rules }));
    let config = json!({ "cases": cases, "fallback": true });
    let at = |workflow: &Workflow, name: &str| (node(workflow, name).position.x, node(workflow, name).position.y);
    let route = test_node("sw", T::Switch, config.clone(), json!({ "name": "Route", "position": { "x": 0, "y": 0 } }));
    let tall = test_workflow(&[route], &[], Value::Null);
    let next = patch_of(json!([{ "op": "add_node", "node": { "type": "code", "name": "Lonely" } }]), &tall);
    assert_eq!(at(&next, "Lonely"), (0.0, 288.0));

    let fresh = patch_of(
        json!([
            { "op": "add_node", "node": { "type": "switch", "name": "Route", "config": config } },
            { "op": "add_node", "node": { "type": "note", "name": "Memo" } },
        ]),
        &test_workflow(&[], &[], Value::Null),
    );
    assert_eq!(at(&fresh, "Route"), (0.0, 0.0));
    assert_eq!(at(&fresh, "Memo"), (0.0, 240.0));
}

/// update_node merges config one level deep; null clears
#[test]
fn update_node_merges_config_one_level_deep() {
    let result = patch(json!([{
        "op": "update_node",
        "node": "Post",
        "set": { "config": { "method": "POST", "body": { "kind": "json", "value": "{}" } }, "notes": "hi", "timeoutMinutes": 5 },
    }]));
    let post = http(&result, "post");
    assert_eq!(post.method.as_str(), "POST");
    assert_eq!(post.url, "https://x.test/{{ nodes.Fetch.output.id }}", "untouched keys stay");
    assert!(post.body.is_some());
    assert_eq!(node(&result, "post").notes.as_deref(), Some("hi"));
    let cleared = patch_of(json!([{ "op": "update_node", "node": "post", "set": { "config": { "body": null }, "notes": null } }]), &result);
    assert_eq!(http(&cleared, "post").body, None);
    assert_eq!(node(&cleared, "post").notes, None);
    assert_eq!(node(&cleared, "post").timeout_minutes, Some(5.0));
}

/// update_node refuses id/type changes, unknown fields and invalid configs
#[test]
fn update_node_refuses_what_cannot_change() {
    for (node_ref, set) in [
        ("Post", json!({ "type": "code" })),
        ("Post", json!({ "colour": "red" })),
        ("Post", json!({ "config": { "url": null } })),
        ("Nope", json!({})),
    ] {
        assert_eq!(patch_error(json!([{ "op": "update_node", "node": node_ref, "set": set }])).op_index, 0);
    }
}

/// update_node with a name renames and rewrites references, including its own
#[test]
fn update_node_with_a_name_renames_and_rewrites_references() {
    let result = patch(json!([{
        "op": "update_node",
        "node": "Fix",
        "set": { "name": "Repair", "config": { "prompt": { "kind": "text", "text": "{{ nodes.Fix.status }}" } } },
    }]));
    assert_eq!(node(&result, "Repair").id, "fix");
    assert_eq!(prompt_text(agent(&result, "Repair")), "{{ nodes.Fix.status }}", "the set config is taken as given");
    assert_eq!(http(&result, "Post").headers[0].value, "{{ nodes.Repair.output.text }}");
}

/// rename_node rewrites every template reference and session.fromNode
#[test]
fn rename_node_rewrites_every_reference() {
    let result = patch(json!([
        { "op": "rename_node", "node": "Fetch", "to": "FetchTickets" },
        { "op": "rename_node", "node": "fix", "to": "FixTickets" },
    ]));
    assert_eq!(
        prompt_text(agent(&result, "FixTickets")),
        "Fix {{ nodes.FetchTickets.output.tickets | json }} ({{ nodes['FetchTickets'].status }})"
    );
    assert_eq!(to_value(&agent(&result, "More").session), json!({ "kind": "continue", "fromNode": "FixTickets" }));
    let post = http(&result, "Post");
    assert_eq!(post.url, "https://x.test/{{ nodes.FetchTickets.output.id }}");
    assert_eq!(post.headers[0].value, "{{ nodes.FixTickets.output.text }}");
    assert_eq!(patch_error(json!([{ "op": "rename_node", "node": "Fetch", "to": "Post" }])).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "rename_node", "node": "Fetch", "to": "1x" }])).op_index, 0);
}

/// remove_node drops its edges and pin
#[test]
fn remove_node_drops_its_edges_and_pin() {
    let result = patch(json!([{ "op": "remove_node", "node": "Fetch" }]));
    assert_eq!(find_workflow_node(&result, "fetch"), None);
    assert!(result.edges.iter().all(|edge| edge.source != "fetch" && edge.target != "fetch"));
    assert_eq!(result.pinned, None);
}

/// connect checks handles, inputs, self-loops and duplicates
#[test]
fn connect_checks_handles_inputs_self_loops_and_duplicates() {
    let with_if = patch(json!([{ "op": "add_node", "node": { "id": "if", "type": "if", "name": "Check" } }]));
    let ok = patch_of(json!([{ "op": "connect", "source": "Check", "sourceHandle": "true", "target": "Post" }]), &with_if);
    assert_eq!(ok.edges.last().unwrap().source_handle, "true");
    assert_eq!(patch_error_of(json!([{ "op": "connect", "source": "Check", "target": "Post" }]), &with_if).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "connect", "source": "Fetch", "target": "Manual" }])).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "connect", "source": "Fetch", "target": "Fetch" }])).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "connect", "source": "Fetch", "target": "Fix" }])).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "connect", "source": "Fetch", "sourceHandle": "error", "target": "Ghost" }])).op_index, 0);
}

/// disconnect by id or by endpoints
#[test]
fn disconnect_by_id_or_by_endpoints() {
    let by_id = patch(json!([{ "op": "disconnect", "edgeId": "t-success-fetch" }]));
    assert!(!by_id.edges.iter().any(|edge| edge.id == "t-success-fetch"));
    let by_ends = patch(json!([{ "op": "disconnect", "source": "Fix", "target": "More" }]));
    assert!(!by_ends.edges.iter().any(|edge| edge.source == "fix" && edge.target == "more"));
    assert_eq!(patch_error(json!([{ "op": "disconnect", "edgeId": "nope" }])).op_index, 0);
    assert_eq!(patch_error(json!([{ "op": "disconnect", "source": "Fix", "sourceHandle": "error", "target": "More" }])).op_index, 0);
}

/// settings, project, enabled, name, pins
#[test]
fn settings_project_enabled_name_and_pins() {
    let result = patch(json!([
        { "op": "set_settings", "settings": { "overlap": "queue", "notify": { "onSuccess": true } } },
        { "op": "set_project", "project": { "kind": "temp", "workspace": "ws", "source": { "kind": "empty" } } },
        { "op": "set_name", "name": "  Renamed ", "description": "About" },
        { "op": "set_pinned", "node": "Fix", "output": { "text": "done" } },
        { "op": "set_pinned", "node": "fetch", "output": null },
    ]));
    assert_eq!(result.settings.overlap.as_str(), "queue");
    assert_eq!(to_value(&result.settings.notify), json!({ "onFailure": true, "onSuccess": true }));
    assert!(matches!(result.project, WorkflowProject::Temp { .. }));
    assert_eq!(result.name, "Renamed");
    assert_eq!(result.description.as_deref(), Some("About"));
    assert_eq!(to_value(&result.pinned), json!({ "fix": { "text": "done" } }));
    let cleared = patch_of(
        json!([{ "op": "set_name", "name": "X", "description": null }, { "op": "set_pinned", "node": "Fix", "output": null }]),
        &result,
    );
    assert_eq!(cleared.description, None);
    assert_eq!(cleared.pinned, None);
    for bad in [
        json!({ "op": "set_settings", "settings": { "maxConcurrent": 99 } }),
        json!({ "op": "set_project", "project": { "kind": "moon" } }),
        json!({ "op": "set_name", "name": "" }),
        json!({ "op": "set_enabled", "enabled": "yes" }),
    ] {
        assert_eq!(patch_error(json!([bad])).op_index, 0);
    }
}

/// is atomic: the failing op is named and nothing applies
#[test]
fn is_atomic_and_names_the_failing_op() {
    let original = base();
    let error = patch_error_of(
        json!([
            { "op": "rename_node", "node": "Fetch", "to": "F2" },
            { "op": "remove_node", "node": "Post" },
            { "op": "connect", "source": "F2", "target": "Nope" },
        ]),
        &original,
    );
    assert_eq!(error.op_index, 2);
    assert_eq!(original, base());
    assert_eq!(patch_error(json!([{ "op": "explode" }])).op_index, 0);
}

// createWorkflowFromRequest

/// mints ids and names, applies defaults and resolves edge refs by name
#[test]
fn create_mints_ids_and_names_and_resolves_edge_refs() {
    let workflow = create_workflow_from_request(
        &json!({
            "name": "Nightly",
            "project": { "kind": "existing", "projectPath": "/w/ws/app" },
            "settings": { "timezone": "Europe/Madrid" },
            "nodes": [
                { "type": "trigger.schedule", "name": "Nightly", "position": { "x": 999, "y": 999 }, "config": { "preset": { "kind": "daily", "time": "02:00" }, "cron": "0 2 * * *" } },
                { "type": "agent", "name": "Work", "config": { "prompt": { "kind": "text", "text": "Tidy {project}" } } },
                { "type": "stop", "config": { "as": "failure" } },
                { "type": "note", "config": { "text": "hello" } },
            ],
            "edges": [
                { "source": "Nightly", "target": "Work" },
                { "source": "Work", "sourceHandle": "error", "target": "Stop", "id": "fail-edge" },
            ],
        }),
        &env(),
    )
    .unwrap();
    assert!(!workflow.id.is_empty());
    assert_eq!(unique(workflow.nodes.iter().map(|node| &node.id)), 4);
    assert_eq!(to_value(&workflow.nodes[0].position), json!({ "x": 999, "y": 999 }));
    assert_eq!(workflow.revision, 0);
    assert!(!workflow.enabled);
    assert_eq!(workflow.created_at, NOW);
    assert_eq!(workflow.settings.overlap.as_str(), "skip");
    assert_eq!(workflow.settings.timezone, "Europe/Madrid");
    let names: Vec<&str> = workflow.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(names, ["Nightly", "Work", "Stop", "Note"]);
    assert_eq!(workflow.edges[1].id, "fail-edge");
    assert_eq!(workflow.edges[0].source, workflow.nodes[0].id);
}

/// names the failing node or edge
#[test]
fn create_names_the_failing_node_or_edge() {
    let request = json!({
        "name": "Bad",
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "nodes": [{ "type": "code" }, { "type": "code", "name": "Code" }],
        "edges": [],
    });
    let with = |overrides: Value| {
        let mut request = request.clone();
        json::spread(request.as_object_mut().unwrap(), &overrides);
        request
    };
    assert_eq!(create_error(request.clone()).op_index, 1);
    let bad_edge = with(json!({ "nodes": [{ "type": "code" }], "edges": [{ "source": "Code", "target": "Nope" }] }));
    assert_eq!(create_error(bad_edge).op_index, 1);
    create_error(with(json!({ "name": " " })));
    create_error(with(json!({ "nodes": [], "project": { "kind": "nope" } })));
}

// loop edges in patches

/// connect with loop makes a loop edge, session defaulting to continue
#[test]
fn connect_with_loop_makes_a_loop_edge() {
    let result = patch(json!([{ "op": "connect", "source": "Post", "target": "Fix", "loop": { "maxLoops": 3 } }]));
    let added = result.edges.last().unwrap();
    assert_eq!((added.source.as_str(), added.target.as_str(), added.source_handle.as_str()), ("post", "fix", "success"));
    assert_eq!(to_value(&added.r#loop), json!({ "maxLoops": 3, "session": "continue" }));
    let plain = patch(json!([{ "op": "connect", "source": "Fetch", "target": "Post" }]));
    assert_eq!(to_value(plain.edges.last().unwrap()).get("loop"), None, "an ordinary connect stays ordinary");
}

/// connect refuses loop settings out of range, naming the op
#[test]
fn connect_refuses_loop_settings_out_of_range() {
    for r#loop in [
        json!({ "maxLoops": 0 }),
        json!({ "maxLoops": 21 }),
        json!({ "maxLoops": 2.5 }),
        json!({ "maxLoops": 2, "session": "maybe" }),
        json!("twice"),
    ] {
        let error =
            patch_error(json!([{ "op": "set_enabled", "enabled": true }, { "op": "connect", "source": "Post", "target": "Fix", "loop": r#loop }]));
        assert_eq!(error.op_index, 1);
        assert!(error.message.contains("loop"), "{}", error.message);
    }
}

/// set_loop edits an edge's loop settings in place (same id), and null makes it ordinary
#[test]
fn set_loop_edits_an_edges_loop_settings_in_place() {
    let looped = patch(json!([{ "op": "connect", "source": "Post", "target": "Fix", "loop": { "maxLoops": 2, "session": "new" } }]));
    let id = &looped.edges.last().unwrap().id;
    let raised = patch_of(json!([{ "op": "set_loop", "edgeId": id, "loop": { "maxLoops": 5 } }]), &looped);
    let mut expected = to_value(looped.edges.last().unwrap());
    expected["loop"] = json!({ "maxLoops": 5, "session": "continue" });
    assert_eq!(to_value(raised.edges.last().unwrap()), expected);
    assert_eq!(raised.edges.len(), looped.edges.len());
    let cleared = patch_of(json!([{ "op": "set_loop", "edgeId": id, "loop": null }]), &raised);
    let cleared = cleared.edges.last().unwrap();
    assert_eq!(to_value(cleared).get("loop"), None);
    assert_eq!(&cleared.id, id);
    // An ordinary edge can become a loop edge.
    let made = patch(json!([{ "op": "set_loop", "edgeId": "fetch-success-fix", "loop": { "maxLoops": 1 } }]));
    let made = made.edges.iter().find(|edge| edge.id == "fetch-success-fix").unwrap();
    assert_eq!(to_value(&made.r#loop), json!({ "maxLoops": 1, "session": "continue" }));
    let error = patch_error(json!([{ "op": "set_loop", "edgeId": "nope", "loop": null }]));
    assert!(re!(r#"no connection "nope""#).test(&error.message), "{}", error.message);
    let error = patch_error_of(json!([{ "op": "set_loop", "edgeId": id, "loop": { "maxLoops": 99 } }]), &looped);
    assert!(error.message.contains("1 to 20"), "{}", error.message);
}

/// create_workflow edges carry loop settings
#[test]
fn create_workflow_edges_carry_loop_settings() {
    let workflow = create_workflow_from_request(
        &json!({
            "name": "Fix until approved",
            "project": { "kind": "existing", "projectPath": "/w/ws/app" },
            "nodes": [{ "type": "trigger.manual", "name": "Start" }, { "type": "code", "name": "Fix" }, { "type": "code", "name": "Check" }],
            "edges": [
                { "source": "Start", "target": "Fix" },
                { "source": "Fix", "target": "Check" },
                { "source": "Check", "target": "Fix", "loop": { "maxLoops": 4, "session": "new" } },
            ],
            "autoLayout": true,
        }),
        &env(),
    )
    .unwrap();
    let loops: Vec<Value> = workflow.edges.iter().map(|edge| to_value(&edge.r#loop)).collect();
    assert_eq!(Value::from(loops), json!([null, null, { "maxLoops": 4, "session": "new" }]));
    // The layout ranks the forward graph: the loop edge does not push Fix after Check.
    let x = |name: &str| node(&workflow, name).position.x;
    assert!(x("Start") < x("Fix") && x("Fix") < x("Check"));
}

// Not in the TS suite: the texts a client reads, and what an odd field does.

/// Each refusal says what is wrong; a value of another type is named as `String(value)` has it.
#[test]
fn refusals_say_what_is_wrong() {
    let nodes = json!([{ "op": "add_node", "node": { "id": "memo", "type": "note", "name": "Memo" } }, { "op": "add_node", "node": { "id": "end", "type": "stop", "name": "End" } }]);
    let workflow = patch(nodes);
    let invalid = "is not a valid block name: a letter, then letters, digits or _ (at most 40)";
    for (op, message) in [
        (json!([]), "An op must be an object".to_owned()),
        (json!({}), "Unknown op \"undefined\"".into()),
        (json!({ "op": ["a", null, {}] }), "Unknown op \"a,,[object Object]\"".into()),
        (json!({ "op": "add_node" }), "add_node needs a node".into()),
        (
            json!({ "op": "add_node", "node": { "type": 5 } }),
            "Unknown block type \"5\" (types: trigger.manual, trigger.schedule, trigger.git, agent, code, shell, http, if, switch, merge, stop, wait, gate, workflow, note)".into(),
        ),
        (json!({ "op": "add_node", "node": { "type": "code", "config": null } }), "config must be an object".into()),
        (json!({ "op": "add_node", "node": { "type": "code", "id": 7 } }), "A block id must be a non-empty text".into()),
        (json!({ "op": "add_node", "node": { "type": "code", "id": "t" } }), "A block with the id \"t\" already exists".into()),
        (json!({ "op": "add_node", "node": { "type": "code", "name": null } }), format!("\"null\" {invalid}")),
        (json!({ "op": "add_node", "node": { "type": "code", "name": "é".repeat(70) } }), format!("\"{}\" {invalid}", "é".repeat(60))),
        (json!({ "op": "add_node", "node": { "type": "code", "position": { "x": 1 } } }), "Code: position.y: Required".into()),
        (
            json!({ "op": "add_node", "node": { "type": "agent", "name": "A", "config": { "maxMinutes": 1.5 } } }),
            "A: config.maxMinutes: Expected integer, received float".into(),
        ),
        (json!({ "op": "update_node", "node": "Fetch" }), "update_node needs `set`".into()),
        (json!({ "op": "update_node", "node": "Fetch", "set": { "name": "Fix" } }), "A block named \"Fix\" already exists".into()),
        (
            json!({ "op": "update_node", "node": "Fetch", "set": { "type": "code" } }),
            "A block's type cannot change (remove it and add a new one)".into(),
        ),
        (
            json!({ "op": "update_node", "node": "Fetch", "set": { "zip": 1 } }),
            "Unknown block field \"zip\" (settable: name, position, config, disabled, notes, retry, timeoutMinutes, projectOverride)".into(),
        ),
        (json!({ "op": "update_node", "node": "Fetch", "set": { "position": null } }), "Fetch: position: Expected object, received null".into()),
        (json!({ "op": "remove_node" }), "Name the block (its id or name)".into()),
        (json!({ "op": "rename_node", "node": "Fetch" }), format!("\"undefined\" {invalid}")),
        (json!({ "op": "connect" }), "Name the source block (its id or name)".into()),
        (json!({ "op": "connect", "source": "Fetch", "target": "Ghost" }), "There is no block \"Ghost\"".into()),
        (json!({ "op": "connect", "source": "End", "target": "Fetch" }), "End has no outputs".into()),
        (
            json!({ "op": "connect", "source": "Fetch", "sourceHandle": 5, "target": "Fix" }),
            "Fetch has no \"5\" output (it has success, error)".into(),
        ),
        (json!({ "op": "connect", "source": "Fetch", "target": "Memo" }), "Memo takes no input".into()),
        (json!({ "op": "connect", "source": "Fetch", "target": "Fetch" }), "Fetch cannot connect to itself".into()),
        (
            json!({ "op": "connect", "source": "Fetch", "sourceHandle": null, "target": "Fix" }),
            "Fetch → Fix (success) is already connected".into(),
        ),
        (
            json!({ "op": "connect", "source": "Post", "target": "Fix", "loop": [] }),
            "loop must be { maxLoops: 1–20, session?: \"continue\" | \"new\" }".into(),
        ),
        (
            json!({ "op": "connect", "source": "Post", "target": "Fix", "loop": { "maxLoops": 2, "session": 5 } }),
            "loop.session must be \"continue\" or \"new\"".into(),
        ),
        (json!({ "op": "disconnect", "edgeId": null }), "There is no connection \"null\"".into()),
        (
            json!({ "op": "disconnect", "source": "Fetch", "target": "Fix", "sourceHandle": "error" }),
            "Fetch is not connected to Fix (error)".into(),
        ),
        (
            json!({ "op": "disconnect", "source": "Fetch", "target": "Fix", "sourceHandle": null }),
            "Fetch is not connected to Fix".into(),
        ),
        (json!({ "op": "set_settings", "settings": { "notify": 5 } }), "settings: notify: Expected object, received number".into()),
        (json!({ "op": "set_project" }), "project: Required".into()),
        (json!({ "op": "set_enabled" }), "set_enabled needs `enabled`: true or false".into()),
        (json!({ "op": "set_name", "name": "x".repeat(121) }), "A workflow name is 1–120 characters".into()),
        (json!({ "op": "set_loop" }), "set_loop needs `edgeId`".into()),
        (
            json!({ "op": "set_loop", "edgeId": "t-success-fetch" }),
            "set_loop needs `loop` (settings, or null for an ordinary connection)".into(),
        ),
    ] {
        assert_eq!(patch_error_of(json!([op]), &workflow).message, message, "{op}");
    }
    let project = json!({ "kind": "existing", "projectPath": "/p" });
    for (request, index, message) in [
        (json!([]), 0, "The request must be an object"),
        (json!({ "name": "a" }), 0, "project: Required"),
        (json!({ "name": "a", "project": project, "settings": { "maxConcurrent": 9 } }), 0, "settings.maxConcurrent: Number must be less than or equal to 8"),
        (json!({ "name": "a", "project": project, "nodes": [{ "type": "note" }], "edges": [null] }), 1, "An edge must be an object"),
        (
            json!({
                "name": "a",
                "project": project,
                "nodes": [{ "type": "trigger.manual" }, { "type": "code" }, { "type": "code" }],
                "edges": [{ "source": "Manual", "target": "Code", "id": "e" }, { "source": "Code", "target": "Code2", "id": "e" }],
            }),
            4,
            "Two connections share the id \"e\"",
        ),
    ] {
        assert_eq!(create_error(request), WorkflowPatchError::new(index, message));
    }
}

/// A patch keeps the fields this build does not know; a null setting goes back to its default, a null position is the origin.
#[test]
fn unknown_fields_survive_and_null_resets() {
    let result = patch(json!([
        { "op": "add_node", "node": { "type": "http", "name": "H", "position": null, "config": { "custom": { "b": 1 } }, "retry": { "maxTries": 2, "delaySeconds": 0.5, "k": 1 } } },
        { "op": "update_node", "node": "H", "set": { "config": { "junk": [1] }, "position": { "x": 1.5, "y": -2, "z": 3 } } },
        { "op": "set_settings", "settings": { "notify": { "hook": "u" }, "future": 1, "maxConcurrent": 4 } },
        { "op": "set_settings", "settings": { "maxConcurrent": null, "notify": { "onSuccess": true } } },
        { "op": "add_node", "node": { "type": "note", "position": null } },
        { "op": "set_pinned", "node": "H", "output": 0 },
        { "op": "set_loop", "edgeId": "fetch-success-fix", "loop": { "maxLoops": 2, "note": "k" } },
    ]));
    let h = to_value(node(&result, "H"));
    assert_eq!(h["config"]["custom"], json!({ "b": 1 }));
    assert_eq!(h["config"]["junk"], json!([1]));
    assert_eq!(h["retry"], json!({ "maxTries": 2, "delaySeconds": 0.5, "k": 1 }));
    assert_eq!(h["position"], json!({ "x": 1.5, "y": -2, "z": 3 }));
    let settings = to_value(&result.settings);
    assert_eq!(settings["notify"], json!({ "onFailure": true, "onSuccess": true, "hook": "u" }));
    assert_eq!((&settings["future"], &settings["maxConcurrent"]), (&json!(1), &json!(2)));
    assert_eq!(to_value(&node(&result, "Note").position), json!({ "x": 0, "y": 0 }));
    assert_eq!(result.pinned.as_ref().and_then(|pinned| pinned.get(&node(&result, "H").id)), Some(&json!(0)));
    assert_eq!(to_value(&result.edges[1].r#loop), json!({ "maxLoops": 2, "session": "continue", "note": "k" }));
}

/// `autoLayout` moves every block but a note, and stacks the notes without a position under them.
#[test]
fn create_with_auto_layout_moves_all_but_the_notes() {
    let case = |label: &str| json!({ "label": label, "rules": [{ "left": "a", "op": "exists" }] });
    let workflow = create_workflow_from_request(
        &json!({
            "name": " a ",
            "enabled": null,
            "settings": null,
            "project": { "kind": "existing", "projectPath": "/p" },
            "autoLayout": "yes",
            "nodes": [
                { "type": "note", "position": { "x": 7, "y": 9 } },
                { "type": "trigger.manual", "position": { "x": 1, "y": 1 } },
                { "type": "switch", "config": { "cases": [case("1"), case("2"), case("3")] } },
                { "type": "code" },
                { "type": "code" },
                { "type": "agent" },
                { "type": "note" },
                { "type": "note" },
            ],
            "edges": [
                { "source": "Manual", "target": "Switch" },
                { "source": "Switch", "sourceHandle": "case:2", "target": "Code" },
                { "source": "Switch", "sourceHandle": "case:0", "target": "Code2" },
                { "source": "Code2", "sourceHandle": "error", "target": "Agent" },
            ],
        }),
        &env(),
    )
    .unwrap();
    let places: Vec<_> = workflow.nodes.iter().map(|node| (node.name.as_str(), node.position.x, node.position.y)).collect();
    assert_eq!(
        places,
        [
            ("Note", 7.0, 9.0),
            ("Manual", 0.0, 80.0),
            ("Switch", 352.0, 32.0),
            ("Code", 704.0, 0.0),
            ("Code2", 704.0, 144.0),
            ("Agent", 1056.0, 320.0),
            ("Note2", 0.0, 464.0),
            ("Note3", 0.0, 608.0),
        ]
    );
}
