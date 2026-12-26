//! Port of apps/daemon/src/workflows/storage-fixes.test.ts
//!
//! Regression tests for the storage review fixes: forward-compatible definitions and secrets files and block/edge ids that can never key
//! Object.prototype.
use super::run_store::{FileRunStore, RunStoreOptions};
use super::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use super::test_support::{Lines, parse_record};
use orq_api_5::api_pkg::validate_workflow;
use orq_config_3::config_pkg::{WORKFLOW_RECORD_SCHEMA, parse_workflows_file};
use orq_workflows_1::workflows::contracts::PersistedRun;
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::temp_dir;
use serde_json::json;
use std::rc::Rc;

fn record(nodes: Value, edges: Value) -> Value {
    json!({
        "id": "wf-1",
        "name": "Nightly",
        "project": { "kind": "temp", "workspace": "ws", "source": { "kind": "empty" }, "futureProjectKey": 1 },
        "settings": { "notify": { "onFailure": true, "futureNotifyKey": "slack" } },
        "nodes": nodes,
        "edges": edges,
        "createdAt": "2026-09-01T00:00:00.000Z",
        "updatedAt": "2026-09-01T00:00:00.000Z"
    })
}
fn start(id: &str) -> Value {
    json!({ "id": id, "type": "trigger.manual", "name": "Start", "position": { "x": 0, "y": 0 }, "config": {} })
}
fn secrets_at(file: &str) -> Rc<WorkflowSecretsService> {
    WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: file.into(), logger: Some(Lines::new()) })
}

/// a newer build's nested fields survive this build's parse (a save never erases them)
#[test]
fn newer_nested_fields_survive_a_parse() {
    let http = json!({
        "id": "a",
        "type": "http",
        "name": "Call",
        "position": { "x": 0, "y": 0, "futureZ": 3 },
        "retry": { "maxTries": 2, "delaySeconds": 1, "futureBackoff": "exp" },
        "config": { "url": "https://x.test", "futureTls": { "pin": "abc" }, "body": { "kind": "text", "value": "hi", "futureEncoding": "gzip" } }
    });
    let git = json!({
        "id": "b", "type": "trigger.git", "name": "Git", "position": { "x": 0, "y": 0 },
        "config": { "repo": { "kind": "project", "futureRepoKey": true }, "event": { "kind": "push", "futureEventKey": 1 } }
    });
    let value = json::parse(&json::stringify(&parse_record(&record(json!([http, git]), json!([]))))).unwrap();
    assert_eq!(value["project"]["futureProjectKey"], 1);
    assert_eq!(value["settings"]["notify"]["futureNotifyKey"], "slack");
    assert_eq!(value["nodes"][0]["position"]["futureZ"], 3);
    assert_eq!(value["nodes"][0]["retry"]["futureBackoff"], "exp");
    assert_eq!(value["nodes"][0]["config"]["futureTls"], json!({ "pin": "abc" }));
    assert_eq!(value["nodes"][0]["config"]["body"]["futureEncoding"], "gzip");
    assert_eq!(value["nodes"][1]["config"]["repo"]["futureRepoKey"], true);
    assert_eq!(value["nodes"][1]["config"]["event"]["futureEventKey"], 1);
}

/// block and connection ids that could key Object.prototype are refused, by the schema and by validation
#[test]
fn prototype_ids_are_refused() {
    let problems = |record: &Value| json::to_value(&validate_workflow(record, &Default::default()).problems);
    let evil = record(json!([start("__proto__")]), json!([]));
    assert!(WORKFLOW_RECORD_SCHEMA.safe_parse(&evil).is_err());
    let file = parse_workflows_file(&json!({ "version": 1, "workflows": [evil.clone()] })).unwrap();
    assert_eq!((file.workflows.len(), file.rejected.len()), (0, 1), "kept verbatim, never loaded");
    let found = problems(&evil);
    assert!(found.as_array().unwrap().iter().any(|p| p["severity"] == "error" && p["code"] == "schema"), "{found}");
    let code = json!({ "id": "c", "type": "code", "name": "Run", "position": { "x": 0, "y": 0 }, "config": { "source": "" } });
    let edges = json!([{ "id": "constructor", "source": "t", "sourceHandle": "success", "target": "c" }]);
    let found = problems(&record(json!([start("t"), code]), edges));
    assert!(found.as_array().unwrap().iter().any(|p| p["code"] == "schema" && p["edgeId"] == "constructor"), "{found}");
    // Ordinary ids (uuids, "case:0"-style handles in edge ids) still pass.
    assert!(WORKFLOW_RECORD_SCHEMA.safe_parse(&record(json!([start("0f8c-9a:x_y.z")]), json!([]))).is_ok());
}

/// the secrets file keeps what this build cannot read, verbatim, across a write
#[rt::test]
async fn secrets_file_keeps_what_it_cannot_read() {
    let dir = temp_dir("orq-wf-storage-");
    let stamp = "2026-09-01T00:00:00.000Z";
    let original = json!({
        "version": 1,
        "futureTopLevel": { "a": 1 },
        "global": { "OLD": { "value": "old-value", "updatedAt": stamp, "futureMeta": "m" }, "lower-case": { "value": "v", "updatedAt": "x" } },
        "workflows": { "wf-1": { "OWN": { "value": "own-value", "updatedAt": stamp }, "weird": 42 }, "wf-2": "not-an-object" }
    });
    let file = dir.write("workflow-secrets.json", original.to_string());
    let secrets = secrets_at(&file);
    secrets.load().await;
    let mut names = secrets.names(Some("wf-1"));
    names.sort();
    assert_eq!(names, ["OLD", "OWN"]);
    secrets.set("NEW", "new-value", None).await.unwrap();
    let written = json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["futureTopLevel"], json!({ "a": 1 }));
    assert_eq!(written["global"]["lower-case"], json!({ "value": "v", "updatedAt": "x" }));
    assert_eq!(written["global"]["OLD"]["futureMeta"], "m");
    assert_eq!(written["global"]["NEW"]["value"], "new-value");
    assert_eq!(written["workflows"]["wf-1"]["weird"], 42);
    assert_eq!(written["workflows"]["wf-1"]["OWN"]["value"], "own-value");
    assert_eq!(written["workflows"]["wf-2"], "not-an-object");
}

/// the secrets store never indexes past its own maps
#[rt::test]
async fn secrets_store_reads_its_own_maps_only() {
    let dir = temp_dir("orq-wf-storage-");
    let secrets = secrets_at(&dir.join("s.json"));
    secrets.load().await;
    secrets.set("TOKEN", "value-1234", Some("wf-1")).await.unwrap();
    assert!(!secrets.delete("hasOwnProperty", Some("__proto__")).await.unwrap());
    assert!(!secrets.delete("TOKEN", Some("__proto__")).await.unwrap());
    assert!(!secrets.delete("toString", None).await.unwrap());
    assert!(secrets.resolve("__proto__").is_empty());
    assert!(secrets.list(Some("constructor")).is_empty());
    assert!(secrets.delete("TOKEN", Some("wf-1")).await.unwrap());
}

/// an unfinished run remains recoverable when the index lands before its pending save
#[rt::test]
async fn index_landing_before_a_pending_save() {
    let scratch = temp_dir("orq-wf-storage-");
    let dir = scratch.join("runs");
    let open = || FileRunStore::new(RunStoreOptions { dir: dir.clone(), logger: Some(Lines::new()) });
    let definition = json::to_value(&parse_record(&record(json!([]), json!([]))));
    let run = |id: &str, status: &str| -> PersistedRun {
        json::from_value(json!({
            "version": 1, "id": id, "workflowId": "wf-1", "workflowName": "W", "status": status,
            "trigger": { "kind": "manual" }, "test": false, "queuedAt": "2026-09-28T10:00:00.000Z",
            "definition": definition, "triggerPayload": null, "blocks": {}, "takenEdges": [], "deadEdges": [], "depth": 0
        }))
        .unwrap()
    };
    let store = open();
    store.init().await;
    store.create(&run("r1", "running")).await.unwrap();
    store.flush().await;

    // TS holds r1's rename; here the save's task belongs to a loop of its own, which stands still until it is entered again.
    let held = tokio::task::LocalSet::new();
    let saving = held.run_until(async { store.save(&run("r1", "succeeded")) }).await;
    store.create(&run("r2", "succeeded")).await.unwrap();
    let index = format!("{dir}/index.json");
    while !rt::fs::read_file_to_string(&index).await.unwrap().contains("\"r2\"") {}
    assert!(!saving.is_settled());

    let reopened = open();
    reopened.init().await;
    let unfinished = reopened.list_unfinished().await.unwrap();
    assert_eq!(unfinished.iter().map(|entry| (entry.id.as_str(), entry.status.as_str())).collect::<Vec<_>>(), [("r1", "running")]);
    held.run_until(async {
        saving.await.unwrap();
        store.flush().await;
    })
    .await;
    reopened.flush().await;
}
