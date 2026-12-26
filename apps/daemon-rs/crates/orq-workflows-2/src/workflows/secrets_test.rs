use super::super::test_support::{Lines, names_in, rejects};
use super::*;
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;

fn make_secrets(file: &str) -> (Rc<WorkflowSecretsService>, Rc<Lines>) {
    let lines = Lines::new();
    (WorkflowSecretsService::new(WorkflowSecretsServiceOptions { file: file.into(), logger: Some(lines.clone()) }), lines)
}
fn mode_of(file: &str) -> i64 {
    sync::stat(file).unwrap().mode & 0o777
}
fn sorted(mut texts: Vec<String>) -> Vec<String> {
    texts.sort();
    texts
}
fn resolved(secrets: &WorkflowSecretsService, workflow_id: &str) -> Value {
    json::to_value(&secrets.resolve(workflow_id))
}

/// values are stored 0600 (also after an existing file was looser) and never listed
#[rt::test]
async fn values_are_private_and_never_listed() {
    let dir = temp_dir("orq-wf-secrets-");
    let file = dir.join("daemon/workflow-secrets.json");
    let (secrets, lines) = make_secrets(&file);
    secrets.load().await;
    secrets.set("API_TOKEN", "hunter2-value", None).await.unwrap();
    assert_eq!(mode_of(&file), 0o600);
    sync::chmod(&file, 0o644).unwrap();
    secrets.set("OTHER", "abc", None).await.unwrap();
    assert_eq!(mode_of(&file), 0o600);

    let list = json::to_value(&secrets.list(None));
    let mut seen: Vec<Value> = list.as_array().unwrap().iter().map(|s| json!([s["name"], s["scope"], s["short"]])).collect();
    seen.sort_by_key(Value::to_string);
    assert_eq!(seen, [json!(["API_TOKEN", "global", false]), json!(["OTHER", "global", true])]);
    assert!(!list.to_string().contains("hunter2"), "names only");
    assert!(!lines.text().contains("hunter2"), "values never logged");
}

/// a workflow's own secret shadows a global one; list shows both scopes; deleteForWorkflow removes its own
#[rt::test]
async fn own_secrets_shadow_global_ones() {
    let dir = temp_dir("orq-wf-secrets-");
    let file = dir.join("workflow-secrets.json");
    let (secrets, _) = make_secrets(&file);
    secrets.load().await;
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    secrets.lifecycle.changed.on(move |payload| seen.borrow_mut().push(json::to_value(payload)));
    secrets.set("TOKEN", "global-value", None).await.unwrap();
    secrets.set("BASE", "https://example.test", None).await.unwrap();
    secrets.set("TOKEN", "own-value", Some("wf-1")).await.unwrap();

    assert_eq!(resolved(&secrets, "wf-1"), json!({ "TOKEN": "own-value", "BASE": "https://example.test" }));
    assert_eq!(resolved(&secrets, "wf-2"), json!({ "TOKEN": "global-value", "BASE": "https://example.test" }));
    let list = secrets.list(Some("wf-1")).iter().map(|s| format!("{}:{}", s.name, s.scope)).collect();
    assert_eq!(sorted(list), ["BASE:global", "TOKEN:global", "TOKEN:workflow"]);
    assert_eq!(sorted(secrets.names(Some("wf-1"))), ["BASE", "TOKEN"]);

    assert!(!secrets.delete("TOKEN", Some("wf-2")).await.unwrap());
    secrets.delete_for_workflow("wf-1").await.unwrap();
    assert_eq!(resolved(&secrets, "wf-1"), json!({ "TOKEN": "global-value", "BASE": "https://example.test" }));
    assert!(secrets.delete("BASE", None).await.unwrap());
    let of = |id: Value| json!({ "workflowId": id });
    assert_eq!(*events.borrow(), [of(Value::Null), of(Value::Null), of("wf-1".into()), of("wf-1".into()), of(Value::Null)]);

    let (reloaded, _) = make_secrets(&file);
    reloaded.load().await;
    assert_eq!(resolved(&reloaded, "wf-1"), json!({ "TOKEN": "global-value" }));
}

/// names and values are validated: 400 SECRET_INVALID
#[rt::test]
async fn names_and_values_are_validated() {
    let dir = temp_dir("orq-wf-secrets-");
    let (secrets, _) = make_secrets(&dir.join("workflow-secrets.json"));
    secrets.load().await;
    for name in ["lower", "1ABC", "A-B", "", &format!("A{}", "B".repeat(64))] {
        rejects(secrets.set(name, "value", None).await, 400, "SECRET_INVALID");
    }
    rejects(secrets.set("BIG", &"x".repeat(64 * 1024 + 1), None).await, 400, "SECRET_INVALID");
    secrets.set("EXACT", &"x".repeat(64 * 1024), None).await.unwrap();
    assert_eq!(secrets.names(None), ["EXACT"]);
}

/// a foreign-version file is moved aside, without quoting a value
#[rt::test]
async fn foreign_version_file_is_moved_aside() {
    let dir = temp_dir("orq-wf-secrets-");
    let content = json!({ "version": 2, "global": { "TOKEN": { "value": "leak-me-not", "updatedAt": "2026-09-28T10:00:00Z" } } }).to_string();
    let (secrets, lines) = make_secrets(&dir.write("workflow-secrets.json", &content));
    secrets.load().await;
    assert!(secrets.list(None).is_empty());
    let aside = names_in(&dir).into_iter().find(|name| name.starts_with("workflow-secrets.json.corrupt-")).unwrap();
    assert_eq!(sync::read_file_to_string(&dir.join(&aside)).unwrap(), content);
    assert!(!lines.text().contains("leak-me-not"));
}

/// an unreadable path makes the store read-only (503) and preserves existing content
#[rt::test]
async fn unreadable_path_makes_the_store_read_only() {
    let dir = temp_dir("orq-wf-secrets-");
    let sentinel = dir.write("workflow-secrets.json/keep", "original");
    let (secrets, _) = make_secrets(&dir.join("workflow-secrets.json"));
    secrets.load().await;
    rejects(secrets.set("A_B", "value", None).await, 503, "WORKFLOWS_UNAVAILABLE");
    secrets.delete_for_workflow("wf-1").await.unwrap();
    assert_eq!(sync::read_file_to_string(&sentinel).unwrap(), "original");
}
