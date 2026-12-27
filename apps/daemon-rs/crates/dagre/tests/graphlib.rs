//! graphlib and `debug` against tests/golden/graphlib.json, which the real ones wrote (tests/oracle/graphlib.mjs).
use dagre::graphlib::{self, Edge, GRAPH_NODE, Graph, GraphOptions, PriorityQueue, alg, json};
use dagre::js::JsMap;
use dagre::{Name, NodeLabel, debug_ordering};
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
    let names = |value: &Value| list(value).iter().map(|v| text(v).to_string()).collect::<Vec<_>>();
    let edge = || serde_json::from_value::<Edge>(step[1].clone()).unwrap();
    let id = || text(&step[1]);
    let label = step.get(2);
    match text(&step[0]) {
        "defaults" => {
            g.set_default_node_label(|v| json!(format!("node {v}")));
            g.set_default_edge_label(|v, w, name| json!(format!("edge {v} {w} {}", name.unwrap_or("undefined"))));
            Value::Null
        }
        "setNode" => {
            match label {
                Some(label) => g.set_node(id(), label.clone()),
                None => g.ensure_node(id()),
            };
            Value::Null
        }
        "setNodes" => {
            let names = names(&step[1]);
            g.set_nodes(&names.iter().map(String::as_str).collect::<Vec<_>>(), label.cloned());
            Value::Null
        }
        "setPath" => {
            let names = names(&step[1]);
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            match label {
                Some(label) => g.set_path_with(&names, label.clone()),
                None => g.set_path(&names),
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
        "isLeaf" => json!(g.is_leaf(id())),
        "edgesBetween" => {
            let (v, w) = (id(), text(&step[2]));
            json!([g.in_edges(v), g.out_edges(v), g.node_edges(v)].map(|edges| AnyGraph::edges_between(edges, v, w)))
        }
        "filter" => answer(g.filter_nodes(|v| v != id()).and_then(|g| json::write(&g))),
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
        let nodes = |v: &Name| json!([**v, g.predecessors(v), g.successors(v), g.neighbors(v), g.in_edges(v), g.out_edges(v), g.node_edges(v), g.children(v), g.is_leaf(v)]);
        let written = json::write(&g).unwrap();
        let state = json!({
            "json": written, "readBack": json::write(&json::read(&written).unwrap()).unwrap(),
            "nodes": g.nodes().iter().map(nodes).collect::<Vec<_>>(),
            "top": g.children(GRAPH_NODE), "sources": g.sources(), "sinks": g.sinks(), "counts": [g.node_count(), g.edge_count()],
        });
        assert_eq!(state, program["state"], "program {i}");
    }
}

fn paths(paths: JsMap<alg::Path>) -> Value {
    paths.iter().map(|(v, p)| json!([**v, ryu_js::Buffer::new().format(p.distance), *p.predecessor])).collect()
}
fn all_paths(all: JsMap<JsMap<alg::Path>>) -> Value {
    all.iter().map(|(v, p)| json!([**v, paths(p.clone())])).collect()
}

#[test]
fn algorithms_answer_the_same() {
    for (i, case) in list(&golden()["algorithms"]).iter().enumerate() {
        let g = json::read(&case["graph"]).unwrap();
        let weight = |e: &Edge| g.edge_obj(e).and_then(|n| n.as_f64()).unwrap_or(1.0);
        let node_edges = |v: &str| g.node_edges(v).unwrap_or_default();
        let source: Name = text(&case["source"]).into();
        let from = std::slice::from_ref(&source);
        let mut got = json!({
            "graph": case["graph"], "source": *source,
            "components": alg::components(&g), "tarjan": alg::tarjan(&g), "findCycles": alg::find_cycles(&g), "topsort": answer(alg::topsort(&g)), "isAcyclic": alg::is_acyclic(&g),
            "preorder": answer(alg::preorder(&g, from)), "postorder": answer(alg::postorder(&g, &g.nodes())),
            "dijkstra": answer(alg::dijkstra(&g, &source, Some(&weight), None).map(paths)),
        });
        got["dijkstraUnit"] = answer(alg::dijkstra(&g, &source, None, None).map(paths));
        got["dijkstraNodeEdges"] = answer(alg::dijkstra(&g, &source, Some(&weight), Some(&node_edges)).map(paths));
        got["dijkstraAll"] = answer(alg::dijkstra_all(&g, Some(&weight), None).map(all_paths));
        got["bellmanFord"] = answer(alg::bellman_ford(&g, &source, Some(&weight), None).map(paths));
        got["floydWarshall"] = all_paths(alg::floyd_warshall(&g, Some(&weight), None));
        got["shortestPaths"] = answer(alg::shortest_paths(&g, &source, Some(&weight), None).map(paths));
        got["prim"] = answer(alg::prim(&g, &weight).and_then(|tree| json::write(&tree)));
        for (name, expected) in case.as_object().unwrap() {
            // Labels of `()` are written as null, the JS leaves `undefined` out.
            assert_eq!(got[name], *expected, "graph {i}: {name}");
        }
    }
}

#[test]
fn debug_shows_the_layers() {
    for case in list(&golden()["debugged"]) {
        let input = json::read(&case["input"]).unwrap();
        let mut g = dagre::Graph::new(input.options());
        for (v, rank, order) in list(&case["ranks"]).iter().map(|r| (text(&r[0]), r[1].as_f64(), r[2].as_f64())) {
            g.set_node(v, NodeLabel { rank, order, ..Default::default() });
        }
        for e in input.edges() {
            g.set_edge_obj(&e, dagre::EdgeLabel::default()).unwrap();
        }
        assert_eq!(answer(debug_ordering(&g).and_then(|h| json::write(&h))), case["output"]);
    }
}

#[test]
fn the_queue_refuses_what_the_js_refuses() {
    let mut queue = PriorityQueue::new();
    assert_eq!(queue.min().unwrap_err().to_string(), "Error: Queue underflow");
    assert_eq!(queue.remove_min().unwrap_err().to_string(), "Error: Queue underflow");
    assert_eq!(queue.decrease("a", 1.0).unwrap_err().to_string(), "Error: Key not found: a");
    assert!(queue.add("a", 1.5) && queue.add("b", 1.0) && !queue.add("a", 0.0));
    assert_eq!(queue.decrease("a", 2.0).unwrap_err().to_string(), "Error: New priority is greater than current priority. Key: a Old: 1.5 New: 2");
    queue.decrease("a", 0.5).unwrap();
    assert_eq!((&*queue.min().unwrap(), queue.size(), queue.priority("b")), ("a", 2, Some(1.0)));
    assert_eq!((&*queue.remove_min().unwrap(), &*queue.remove_min().unwrap()), ("a", "b"));
}
