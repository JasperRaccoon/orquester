//! What this crate's tests share: a run's record from JSON, a logger that says nothing, and the fake clock's start.
use orq_api_5::api_pkg::Workflow;
use orq_config_3::config_pkg::WORKFLOW_RECORD_SCHEMA;
use orq_workflows_1::workflows::contracts::{PersistedRun, WorkflowLogger};
use rt::json::{self, Value};
use serde_json::json;

pub const START: &str = "2026-11-10T10:00:00.000Z";
pub const MINUTE: i64 = 60_000;

pub struct Quiet;
impl WorkflowLogger for Quiet {
    fn debug(&self, _: &str, _: Value) {}
    fn info(&self, _: &str, _: Value) {}
    fn warn(&self, _: &str, _: Value) {}
    fn error(&self, _: &str, _: Value) {}
}

/// `run.json` of a running run of a workflow whose one gate block, "g", expires after 30 minutes. `fields` go over it.
pub fn run(id: &str, fields: Value) -> PersistedRun {
    let gate = json!({
        "id": "g", "name": "Deploy?", "position": { "x": 0, "y": 0 }, "type": "gate",
        "config": {
            "question": "Deploy?",
            "choices": [{ "id": "yes", "label": "Yes" }, { "id": "no", "label": "No" }],
            "timeout": { "minutes": 30, "then": { "kind": "fail" } }
        }
    });
    let definition = json!({
        "id": "w", "name": "Release", "enabled": true, "revision": 1, "createdAt": START, "updatedAt": START,
        "project": { "kind": "existing", "projectPath": "/w/p" }, "nodes": [gate], "edges": [], "settings": {}
    });
    let definition: Workflow = WORKFLOW_RECORD_SCHEMA.parse_as(&definition).unwrap();
    let mut record = json!({
        "version": 1, "id": id, "workflowId": "w", "workflowName": "Release", "status": "running", "trigger": { "kind": "manual" },
        "test": false, "queuedAt": START, "startedAt": START, "projectPath": "/w/p", "definition": json::to_value(&definition), "triggerPayload": null,
        "blocks": {}, "takenEdges": [], "deadEdges": [], "depth": 0
    });
    json::spread(record.as_object_mut().unwrap(), &fields);
    json::from_value(record).unwrap()
}
