//! `layout` against tests/golden/layout.json, which the real dagre wrote (tests/oracle/layout.mjs).
use dagre::{Edge, EdgeLabel, Graph, GraphLabel, GraphOptions, LayoutOptions, NodeLabel, OrderConstraint, Point, Ranker, layout};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::rc::Rc;

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => None,
        Value::String(text) if text == "NaN" => Some(f64::NAN),
        value => value.as_f64(),
    }
}
fn text(value: &Value) -> Option<String> {
    value.as_str().map(String::from)
}
/// As the oracle writes numbers: `String(n)`, null for undefined.
fn show(n: Option<f64>) -> Value {
    match n {
        None => Value::Null,
        Some(n) if n == 0.0 && n.is_sign_negative() => json!("-0"),
        Some(n) => json!(ryu_js::Buffer::new().format(n)),
    }
}

fn graph_label(label: &Value) -> GraphLabel {
    let ranker = text(&label["ranker"]).map(|name| match name.as_str() {
        "fn:rankerByIndex" => Ranker::With(Rc::new(|g| {
            for (i, v) in g.nodes().iter().enumerate() {
                if let Some(label) = g.node(v) {
                    label.get_mut().rank = Some(i as f64 * 2.0);
                }
            }
            Ok(())
        })),
        _ => Ranker::Named(name),
    });
    GraphLabel {
        rankdir: text(&label["rankdir"]),
        align: text(&label["align"]),
        rankalign: text(&label["rankalign"]),
        acyclicer: text(&label["acyclicer"]),
        nodesep: number(&label["nodesep"]),
        edgesep: number(&label["edgesep"]),
        ranksep: number(&label["ranksep"]),
        marginx: number(&label["marginx"]),
        marginy: number(&label["marginy"]),
        ranker,
        ..Default::default()
    }
}

fn apply(graph: &mut Graph, step: &Value) {
    let list = |key: &str| step[key].as_array().cloned().unwrap_or_default();
    for v in list("remove") {
        graph.remove_node(v.as_str().unwrap());
    }
    for node in list("nodes") {
        let (v, label) = (node[0].as_str().unwrap(), &node[1]);
        if label.is_null() {
            graph.ensure_node(v);
        } else {
            let label = NodeLabel { width: number(&label["width"]), height: number(&label["height"]), rank: number(&label["rank"]), rankdir: text(&label["rankdir"]), ..Default::default() };
            graph.set_node(v, label);
        }
    }
    for node in list("nodes") {
        if let Some(parent) = node[2].as_str() {
            graph.set_parent(node[0].as_str().unwrap(), Some(parent)).unwrap();
        }
    }
    for e in list("edges") {
        let label = &e[3];
        let edge = Edge { v: e[0].as_str().unwrap().into(), w: e[1].as_str().unwrap().into(), name: e[2].as_str().map(Into::into) };
        if label.is_null() {
            graph.ensure_edge(&edge.v, &edge.w);
            continue;
        }
        let label = EdgeLabel {
            width: number(&label["width"]),
            height: number(&label["height"]),
            weight: number(&label["weight"]),
            minlen: number(&label["minlen"]),
            labelpos: text(&label["labelpos"]),
            labeloffset: number(&label["labeloffset"]),
            ..Default::default()
        };
        graph.set_edge_obj(&edge, label).unwrap();
    }
}

fn options(opts: &Value) -> LayoutOptions {
    let strings = |value: &Value| value.as_array().map(|list| list.iter().filter_map(text).collect::<Vec<_>>());
    LayoutOptions {
        use_dynamic: opts["useDynamic"].as_bool(),
        core_path: strings(&opts["corePath"]),
        disable_optimal_order_heuristic: opts["disableOptimalOrderHeuristic"].as_bool().unwrap_or(false),
        constraints: opts["constraints"].as_array().cloned().unwrap_or_default().iter().map(|c| OrderConstraint { left: text(&c["left"]).unwrap(), right: text(&c["right"]).unwrap() }).collect(),
        custom_order: opts["customOrder"].as_str().map(|_| -> dagre::CustomOrder { Rc::new(reversed) }),
    }
}
fn reversed(graph: &mut Graph, order: &dyn Fn(&mut Graph, &LayoutOptions) -> rt_core::Result<()>) -> rt_core::Result<()> {
    order(graph, &LayoutOptions::default())?;
    let labels: Vec<_> = graph.nodes().iter().filter_map(|v| graph.node(v)).filter(|label| label.get().order.is_some()).collect();
    let mut top: HashMap<String, f64> = HashMap::new();
    for label in &labels {
        let label = label.get();
        let top = top.entry(format!("{:?}", label.rank)).or_insert(0.0);
        *top = top.max(label.order.unwrap());
    }
    for label in &labels {
        let mut label = label.get_mut();
        label.order = Some(top[&format!("{:?}", label.rank)] - label.order.unwrap());
    }
    Ok(())
}

fn snapshot(graph: &Graph) -> Value {
    let node = |v: &dagre::Name| {
        let label = graph.node(v).map(|label| {
            let label = label.get();
            json!([show(label.x), show(label.y), show(label.rank), show(label.order), show(label.width), show(label.height)])
        });
        json!([**v, graph.parent(v).as_deref(), label])
    };
    let edge = |e: &Edge| {
        let label = graph.edge_obj(e).map(|label| label.get().clone());
        let flat = |points: Vec<Point>| points.iter().flat_map(|p| [show(Some(p.x)), show(Some(p.y))]).collect::<Vec<_>>();
        let points = label.as_ref().and_then(|label| label.points.clone()).map(flat);
        json!([*e.v, *e.w, e.name.as_deref(), label.map(|l| json!([show(l.x), show(l.y), show(l.width), show(l.height)])), points])
    };
    json!({
        "graph": graph.graph().map(|label| json!([show(label.get().width), show(label.get().height)])),
        "nodes": graph.nodes().iter().map(node).collect::<Vec<_>>(),
        "edges": graph.edges().iter().map(edge).collect::<Vec<_>>(),
    })
}

/// One test, in the oracle's order: ids of dagre's dummies come from one counter, and tree edges are compared by id.
#[test]
fn every_generated_graph_is_laid_out_as_by_dagre() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("golden/layout.json")).unwrap();
    assert!(cases.len() > 500);
    let mut wrong = Vec::new();
    for case in &cases {
        let flag = |name: &str| case["options"][name].as_bool().unwrap_or(false);
        let mut graph = Graph::new(GraphOptions { multigraph: flag("multigraph"), compound: flag("compound"), ..Default::default() });
        if !case["graph"].is_null() {
            graph.set_graph(graph_label(&case["graph"]));
        }
        for (i, (step, expected)) in case["steps"].as_array().unwrap().iter().zip(case["out"].as_array().unwrap()).enumerate() {
            apply(&mut graph, step);
            let got = match layout(&mut graph, &options(&step["opts"])) {
                Ok(()) => snapshot(&graph),
                Err(error) => json!({ "error": error.to_string() }),
            };
            if got != *expected {
                wrong.push(format!("{} layout {i}\n  got      {got}\n  expected {expected}", case["name"]));
            }
        }
    }
    let shown: Vec<String> = wrong.iter().take(8).map(|w| w.chars().take(3000).collect()).collect();
    assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), cases.len(), shown.join("\n"));
}
