//! Port of graphlib/lib/json.ts.
use super::graph::{Edge, Graph, GraphOptions};
use rt_core::{Error, Result};
use serde::Serialize;
use serde_json::{Map, Value};

/// `json.write(graph)`: `{ options: { directed, multigraph, compound }, nodes: [{ v, value, parent }], edges: [{ v, w, name, value }], value }`.
pub fn write<G: Clone + Serialize, N: Clone + Serialize, E: Clone + Serialize>(graph: &Graph<G, N, E>) -> Result<Value> {
    let mut json = Map::new();
    json.insert("options".into(), serde_json::to_value(graph.options())?);
    let mut nodes = Vec::new();
    for v in graph.nodes() {
        let mut node = Map::new();
        node.insert("v".into(), v.as_ref().into());
        if let Some(value) = graph.node(&v) {
            node.insert("value".into(), serde_json::to_value(value)?);
        }
        if let Some(parent) = graph.parent(&v) {
            node.insert("parent".into(), parent.as_ref().into());
        }
        nodes.push(Value::Object(node));
    }
    json.insert("nodes".into(), nodes.into());
    let mut edges = Vec::new();
    for e in graph.edges() {
        let value = graph.edge_obj(&e);
        let mut edge = serde_json::to_value(e)?;
        if let (Some(value), Some(edge)) = (value, edge.as_object_mut()) {
            edge.insert("value".into(), serde_json::to_value(value)?);
        }
        edges.push(edge);
    }
    json.insert("edges".into(), edges.into());
    if let Some(label) = graph.graph() {
        json.insert("value".into(), serde_json::to_value(label)?);
    }
    Ok(json.into())
}

/// `json.read(json)`.
pub fn read(json: &Value) -> Result<Graph<Value, Value, Value>> {
    let options: GraphOptions = json.get("options").map_or(Ok(GraphOptions::default()), |o| serde_json::from_value(o.clone()))?;
    let list = |key: &str| json.get(key).and_then(Value::as_array).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'forEach')"));
    let mut graph = Graph::new(options);
    if let Some(value) = json.get("value") {
        graph.set_graph(value.clone());
    }
    for entry in list("nodes")? {
        let v = entry.get("v").and_then(Value::as_str).unwrap_or("undefined");
        graph.put_node(v, Some(entry.get("value").cloned()));
        if let Some(parent) = entry.get("parent").and_then(Value::as_str).filter(|p| !p.is_empty()) {
            graph.set_parent(v, Some(parent))?;
        }
    }
    for entry in list("edges")? {
        let edge: Edge = serde_json::from_value(entry.clone())?;
        graph.put_edge(&edge.v, &edge.w, edge.name.as_deref(), Some(entry.get("value").cloned()))?;
    }
    Ok(graph)
}
