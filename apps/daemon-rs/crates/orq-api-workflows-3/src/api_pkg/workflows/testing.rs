//! Port of packages/api/src/workflows/testing.ts
//!
//! Test helpers for the workflow modules: they panic on a bad argument, as a test should.
use orq_api_workflows_2::api_pkg::workflows::types::{Workflow, WorkflowEdge, WorkflowNode, WorkflowNodeConfig, WorkflowNodeType};
use orq_config_3::config_pkg::workflows::WORKFLOW_RECORD_SCHEMA;
use rt::json::{self, Value};
use serde_json::json;

use super::block_types::default_node_config;

pub const T0: &str = "2026-09-28T10:00:00.000Z";

/// A node of `type` with its default config, overridden by `config` (shallow). `extra` holds other node keys (`name`, `disabled`,
/// …). Both are JSON objects, or `null` for none.
pub fn test_node(id: &str, r#type: WorkflowNodeType, config: Value, extra: Value) -> WorkflowNode {
    let mut merged = default_node_config(r#type).config_value();
    if let Some(merged) = merged.as_object_mut() {
        json::spread(merged, &config);
    }
    let config = WorkflowNodeConfig::from_value(r#type, merged).expect("the test node's config");
    let mut node = json!({ "id": id, "type": r#type, "name": id, "position": { "x": 0, "y": 0 } });
    if let Some(node) = node.as_object_mut() {
        json::spread(node, &extra);
        node.insert("config".into(), config.config_value());
    }
    json::from_value(node).expect("the test node")
}

/// An edge; the default handle is `success`, the default id `<source>-<handle>-<target>`.
pub fn test_edge(source: &str, target: &str, source_handle: Option<&str>, id: Option<&str>) -> WorkflowEdge {
    let source_handle = source_handle.unwrap_or("success");
    WorkflowEdge {
        id: id.map_or_else(|| format!("{source}-{source_handle}-{target}"), str::to_owned),
        source: source.into(),
        source_handle: source_handle.into(),
        target: target.into(),
        ..Default::default()
    }
}

/// A schema-valid workflow (parsed, defaults applied). `overrides` is a JSON object, or `null` for none.
pub fn test_workflow(nodes: &[WorkflowNode], edges: &[WorkflowEdge], overrides: Value) -> Workflow {
    let mut record = json!({
        "id": "wf-1",
        "name": "Test",
        "enabled": false,
        "revision": 0,
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": json::to_value(nodes),
        "edges": json::to_value(edges),
        "createdAt": T0,
        "updatedAt": T0,
    });
    if let Some(record) = record.as_object_mut() {
        json::spread(record, &overrides);
    }
    WORKFLOW_RECORD_SCHEMA.parse_as(&record).expect("a schema-valid workflow")
}

/// Sequential ids: "id-1", "id-2", … (`prefix` "id" in TS by default).
pub fn sequential_ids(prefix: &str) -> impl FnMut() -> String + use<> {
    let prefix = prefix.to_owned();
    let mut n = 0;
    move || {
        n += 1;
        format!("{prefix}-{n}")
    }
}
