//! `layout.ts` has no test of its own: positions the TS functions give for the same graph.
use orq_api_workflows_2::api_pkg::workflows::types::{WorkflowEdge, WorkflowNodeType as T};
use orq_api_workflows_3::api_pkg::workflows::testing::{test_edge, test_node};
use serde_json::json;

use super::*;

/// Two branches joined by a merge, a failure side of two parts, a loop edge back and a note.
fn graph() -> (Vec<WorkflowNode>, Vec<WorkflowEdge>) {
    let node = |id: &str, r#type, x: i64, y: i64| test_node(id, r#type, json!({}), json!({ "position": { "x": x, "y": y } }));
    let edge = |source: &str, handle: &str, target: &str| test_edge(source, target, Some(handle), None);
    let mut back = edge("fix", "success", "if");
    back.r#loop = Some(rt::json::from_value(json!({ "maxLoops": 2, "session": "continue" })).unwrap());
    (
        vec![
            node("t", T::TriggerManual, 40, 8),
            node("if", T::If, 400, 8),
            node("a", T::Code, 900, 200),
            node("b", T::Code, 900, 50),
            node("m", T::Merge, 1200, 0),
            node("fail", T::Stop, 1200, 500),
            node("fix", T::Agent, 1500, 600),
            node("memo", T::Note, 5, 5),
        ],
        vec![
            edge("t", "success", "if"),
            edge("if", "true", "a"),
            edge("if", "false", "b"),
            edge("a", "success", "m"),
            edge("b", "success", "m"),
            edge("a", "error", "fail"),
            edge("b", "error", "fail"),
            edge("m", "error", "fix"),
            back,
        ],
    )
}

#[track_caller]
fn assert_points(points: rt::Result<IndexMap<String, LayoutPoint>>, expected: &[(&str, f64, f64)]) {
    let points = points.unwrap();
    let points: Vec<_> = points.iter().map(|(id, point)| (id.as_str(), point.x, point.y)).collect();
    assert_eq!(points, expected);
}

/// The success path first, each failure part one column right of what fails into it and below; a selection keeps its corner.
#[test]
fn auto_layout_puts_the_failure_side_below_and_keeps_a_selections_corner() {
    let (nodes, edges) = graph();
    let view = GraphView::new(&nodes, &edges);
    assert_points(
        auto_layout(&view, &AutoLayoutOptions::default()),
        &[
            ("t", 0.0, 80.0),
            ("if", 352.0, 64.0),
            ("a", 704.0, 144.0),
            ("b", 704.0, 0.0),
            ("m", 1056.0, 80.0),
            ("fail", 1056.0, 320.0),
            ("fix", 1408.0, 496.0),
        ],
    );
    let only = AutoLayoutOptions { only_node_ids: Some(["a", "b", "m", "memo"].map(str::to_owned).into()) };
    assert_points(auto_layout(&view, &only), &[("a", 896.0, 144.0), ("b", 896.0, 0.0), ("m", 1248.0, 80.0)]);
}

/// Beside a placed input, else a placed output, else below everything, never on another card; the whole graph when nothing is placed.
#[test]
fn place_new_nodes_goes_beside_what_is_placed() {
    let (nodes, edges) = graph();
    let view = GraphView::new(&nodes, &edges);
    assert_points(
        place_new_nodes(&view, ["m", "fail", "fix", "memo"]),
        &[("m", 1248.0, 208.0), ("fail", 1248.0, 352.0), ("fix", 1600.0, 208.0), ("memo", 48.0, 496.0)],
    );
    assert_points(place_new_nodes(&view, ["t"]), &[("t", 48.0, 160.0)]);
    let all = place_new_nodes(&view, nodes.iter().map(|node| &node.id)).unwrap();
    assert_eq!(all.len(), nodes.len());
    assert_eq!(all.get("memo"), Some(&LayoutPoint { x: 0.0, y: 640.0 }), "a note is stacked under the graph");
}
