//! `testing.ts`'s helpers as the JSON a client sends: the validator's tests break nodes, edges and records in ways no typed value
//! can hold.
use orq_api_workflows_2::api_pkg::workflows::types::{WorkflowNode, WorkflowNodeType};
use orq_api_workflows_3::api_pkg::workflows::block_types::default_node_config;
use orq_api_workflows_3::api_pkg::workflows::testing::T0;
use orq_config_3::config_pkg::workflows::{WORKFLOW_NODE_SCHEMA, WORKFLOW_RECORD_SCHEMA};
use rt::json::{self, Value};
use serde_json::json;

fn with(mut target: Value, source: &Value) -> Value {
    json::spread(target.as_object_mut().unwrap(), source);
    target
}

/// `testNode(id, type, config, extra)`; `extra` also names the block (default: its id).
pub fn node(id: &str, r#type: &str, config: Value, extra: Value) -> Value {
    let node_type: WorkflowNodeType = json::from_value(json!(r#type)).unwrap();
    let node = with(json!({ "id": id, "type": r#type, "name": id, "position": { "x": 0, "y": 0 } }), &extra);
    with(node, &json!({ "config": with(default_node_config(node_type).config_value(), &config) }))
}
/// `testNode(id, type, config, { name })`.
pub fn named(id: &str, r#type: &str, name: &str, config: Value) -> Value {
    node(id, r#type, config, json!({ "name": name }))
}
/// A block as the schema parses it.
pub fn parsed(node: Value) -> WorkflowNode {
    WORKFLOW_NODE_SCHEMA.parse_as(&node).unwrap()
}

/// `testEdge(source, target)`.
pub fn edge(source: &str, target: &str) -> Value {
    edge_from(source, target, "success")
}
/// `testEdge(source, target, sourceHandle)`.
pub fn edge_from(source: &str, target: &str, handle: &str) -> Value {
    edge_id(source, target, handle, &format!("{source}-{handle}-{target}"))
}
/// `testEdge(source, target, sourceHandle, id)`.
pub fn edge_id(source: &str, target: &str, handle: &str, id: &str) -> Value {
    json!({ "id": id, "source": source, "target": target, "sourceHandle": handle })
}

/// `testWorkflow(nodes, edges, overrides)`: a schema-valid workflow (parsed, defaults applied).
pub fn workflow_with(nodes: &[Value], edges: &[Value], overrides: Value) -> Value {
    let record = json!({
        "id": "wf-1",
        "name": "Test",
        "enabled": false,
        "revision": 0,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": nodes,
        "edges": edges,
        "createdAt": T0,
        "updatedAt": T0,
    });
    WORKFLOW_RECORD_SCHEMA.parse(&with(record, &overrides)).unwrap()
}
pub fn workflow(nodes: &[Value], edges: &[Value]) -> Value {
    workflow_with(nodes, edges, Value::Null)
}

/// `{ ...value, ...source }`.
pub fn spread(value: &Value, source: Value) -> Value {
    with(value.clone(), &source)
}
