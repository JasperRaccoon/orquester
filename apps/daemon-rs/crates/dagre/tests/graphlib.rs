//! graphlib against tests/golden/graphlib.json, which the real one wrote (tests/oracle/graphlib.mjs).
use dagre::Name;
use dagre::graphlib::{self, Edge, GRAPH_NODE, Graph, GraphOptions, alg, json};
use rt_core::Result;
use serde::Serialize;
use serde_json::{Value, json};

type AnyGraph = Graph<Value, Value, Value>;

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/graphlib.json")).unwrap()
}
fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}
fn answer<T: Serialize>(result: Result<T>) -> Value {
    match result {
        Ok(value) => json!(value),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

fn step(g: &mut AnyGraph, step: &[Value]) -> Value {
    let done = |result: Result<()>| answer(result);
    let edge = || serde_json::from_value::<Edge>(step[1].clone()).unwrap();
    let id = || text(&step[1]);
    let label = step.get(2);
    match text(&step[0]) {
        "setNode" => {
            match label {
                Some(label) => g.set_node(id(), label.clone()),
                None => g.ensure_node(id()),
            };
            Value::Null
        }
        "setEdge" => done(match label {
            Some(label) => g.set_edge_obj(&edge(), label.clone()).map(drop),
            None => g.ensure_edge_obj(&edge()).map(drop),
        }),
        "setParent" => done(g.set_parent(id(), label.and_then(Value::as_str)).map(drop)),
        "removeNode" => {
            g.remove_node(id());
            Value::Null
        }
        "removeEdge" => {
            g.remove_edge_obj(&edge());
            Value::Null
        }
        "hasNode" => json!(g.has_node(id())),
        "hasEdge" => json!(g.has_edge_obj(&edge())),
        "node" => json!(g.node(id())),
        "edge" => json!(g.edge_obj(&edge())),
        other => panic!("{other}"),
    }
}

#[test]
fn random_programs_leave_the_same_graph() {
    let golden = golden();
    assert_eq!(golden["version"], json!([graphlib::VERSION, dagre::VERSION]));
    for (i, program) in list(&golden["programs"]).iter().enumerate() {
        let options: GraphOptions = serde_json::from_value(program["options"].clone()).unwrap();
        let mut g = AnyGraph::new(options);
        for entry in list(&program["steps"]) {
            assert_eq!(step(&mut g, list(&entry[0])), entry[1], "program {i}, {}", entry[0]);
        }
        let nodes = |v: &Name| json!([**v, g.predecessors(v), g.successors(v), g.neighbors(v), g.in_edges(v), g.out_edges(v), g.node_edges(v), g.children(v)]);
        let written = json::write(&g).unwrap();
        let state = json!({
            "json": written, "readBack": json::write(&json::read(&written).unwrap()).unwrap(),
            "nodes": g.nodes().iter().map(nodes).collect::<Vec<_>>(),
            "top": g.children(GRAPH_NODE), "sources": g.sources(), "count": g.node_count(),
        });
        assert_eq!(state, program["state"], "program {i}");
    }
}

#[test]
fn algorithms_answer_the_same() {
    for (i, case) in list(&golden()["algorithms"]).iter().enumerate() {
        let g = json::read(&case["graph"]).unwrap();
        let source: Name = text(&case["source"]).into();
        let from = std::slice::from_ref(&source);
        let got = json!({
            "graph": case["graph"], "source": *source,
            "preorder": answer(alg::preorder(&g, from)), "postorder": answer(alg::postorder(&g, &g.nodes())),
        });
        assert_eq!(got, *case, "graph {i}");
    }
}
