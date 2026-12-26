//! Port of packages/api/src/workflows/outline.test.ts
use orq_api_workflows_2::api_pkg::workflows::types::{WorkflowEdge, WorkflowNode, WorkflowNodeType as T};
use orq_api_workflows_3::api_pkg::workflows::graph::GraphView;
use orq_api_workflows_3::api_pkg::workflows::testing::{test_edge, test_node};
use serde_json::{Value, json};

use super::{OutlineItem, OutlineItemKind, build_step_outline};

fn wf(nodes: &[(&str, T)], edges: &[(&str, &str, &str)]) -> (Vec<WorkflowNode>, Vec<WorkflowEdge>) {
    let nodes = nodes.iter().map(|&(id, r#type)| test_node(id, r#type, Value::Null, Value::Null)).collect();
    let edges = edges.iter().enumerate();
    let edges = edges.map(|(index, &(source, target, handle))| test_edge(source, target, Some(handle), Some(&format!("e{index}"))));
    (nodes, edges.collect())
}

fn outline((nodes, edges): &(Vec<WorkflowNode>, Vec<WorkflowEdge>)) -> Vec<OutlineItem> {
    build_step_outline(&GraphView::new(nodes, edges))
}

fn ids(items: &[OutlineItem], keep: impl Fn(&OutlineItem) -> bool) -> Vec<&str> {
    items.iter().filter(|item| keep(item)).map(|item| item.node_id.as_str()).collect()
}

fn sorted(mut ids: Vec<&str>) -> Vec<&str> {
    ids.sort_unstable();
    ids
}

/// a diamond exposes each step once and links both branches to the join
#[test]
fn a_diamond_exposes_each_step_once() {
    let items = outline(&wf(
        &[("t", T::TriggerManual), ("if", T::If), ("a", T::Code), ("b", T::Code), ("m", T::Merge), ("after", T::Code)],
        &[
            ("t", "if", "success"),
            ("if", "a", "true"),
            ("if", "b", "false"),
            ("a", "m", "success"),
            ("b", "m", "success"),
            ("m", "after", "success"),
        ],
    ));
    assert_eq!(ids(&items, |item| item.kind == OutlineItemKind::Node), ["t", "if", "a", "b", "m", "after"]);
    let joins = items.iter().filter(|item| item.kind == OutlineItemKind::JoinRef);
    let joins: Vec<_> = joins.map(|item| (item.parent_id.as_deref(), item.joins_node_id.as_deref())).collect();
    assert_eq!(joins, [(Some("a"), Some("m")), (Some("b"), Some("m"))]);
}

/// disconnected blocks are marked unreachable and notes are not actionable steps
#[test]
fn disconnected_blocks_are_unreachable_and_notes_are_no_steps() {
    let items = outline(&wf(
        &[
            ("lonely", T::Code),
            ("t", T::TriggerManual),
            ("n", T::Note),
            ("a", T::Code),
            ("orphan", T::Code),
            ("child", T::Code),
        ],
        &[("t", "a", "success"), ("orphan", "child", "success")],
    ));
    assert_eq!(sorted(ids(&items, |item| item.unreachable == Some(true))), ["child", "lonely", "orphan"]);
    assert_eq!(ids(&items, |item| item.unreachable != Some(true)), ["t", "a"]);
}

/// a cycle does not loop forever
#[test]
fn a_cycle_does_not_loop_forever() {
    let items = outline(&wf(
        &[("t", T::TriggerManual), ("a", T::Code), ("b", T::Code)],
        &[("t", "a", "success"), ("a", "b", "success"), ("b", "a", "success")],
    ));
    assert_eq!(sorted(ids(&items, |item| item.kind == OutlineItemKind::Node)), ["a", "b", "t"]);
}

/// a loop edge is neither a child nor a join: the steps read straight through
#[test]
fn a_loop_edge_is_neither_a_child_nor_a_join() {
    let mut graph = wf(
        &[("t", T::TriggerManual), ("fix", T::Agent), ("check", T::If), ("done", T::Code)],
        &[("t", "fix", "success"), ("fix", "check", "success"), ("check", "done", "true")],
    );
    let mut back = test_edge("check", "fix", Some("false"), Some("back"));
    back.r#loop = Some(rt::json::from_value(json!({ "maxLoops": 2, "session": "continue" })).unwrap());
    graph.1.push(back);
    let items = outline(&graph);
    assert!(items.iter().all(|item| item.kind == OutlineItemKind::Node));
    assert_eq!(ids(&items, |_| true), ["t", "fix", "check", "done"]);
}

/// Not in the TS suite: the rows as sent, a join after every branch that leads to it, at the level the branches split from.
#[test]
fn rows_carry_their_level_their_handle_and_their_join() {
    let items = outline(&wf(
        &[("t", T::TriggerManual), ("if", T::If), ("a", T::Code), ("b", T::Code), ("m", T::Merge), ("fail", T::Stop), ("fix", T::Agent)],
        &[
            ("t", "if", "success"),
            ("if", "b", "false"),
            ("if", "a", "true"),
            ("a", "m", "success"),
            ("b", "m", "success"),
            ("a", "fail", "error"),
            ("b", "fail", "error"),
            ("m", "fix", "error"),
        ],
    ));
    let join = |key: &str, node: &str, handle: &str, parent: &str| {
        json!({ "key": key, "nodeId": node, "depth": 2, "kind": "join-ref", "viaHandle": handle, "parentId": parent, "joinsNodeId": node })
    };
    assert_eq!(
        rt::json::stringify(&items),
        rt::json::stringify(&json!([
            { "key": "node:t", "nodeId": "t", "depth": 0, "kind": "node" },
            { "key": "node:if", "nodeId": "if", "depth": 0, "kind": "node", "viaHandle": "success", "parentId": "t" },
            { "key": "node:a", "nodeId": "a", "depth": 1, "kind": "node", "viaHandle": "true", "parentId": "if" },
            join("join:a:success:m", "m", "success", "a"),
            join("join:a:error:fail", "fail", "error", "a"),
            { "key": "node:b", "nodeId": "b", "depth": 1, "kind": "node", "viaHandle": "false", "parentId": "if" },
            join("join:b:success:m", "m", "success", "b"),
            join("join:b:error:fail", "fail", "error", "b"),
            { "key": "node:m", "nodeId": "m", "depth": 0, "kind": "node", "joinOf": ["a", "b"] },
            { "key": "node:fix", "nodeId": "fix", "depth": 1, "kind": "node", "viaHandle": "error", "parentId": "m" },
            { "key": "node:fail", "nodeId": "fail", "depth": 0, "kind": "node", "joinOf": ["a", "b"] },
        ]))
    );
}
