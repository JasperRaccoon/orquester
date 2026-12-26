//! The harness run for real: a workflow over its routes and its shell child, and the same appdir booted again.
use super::{BootOptions, boot, run_finished, temp_appdir, wait_for_file_state};
use fastify::Inject;
use serde_json::{Value, json};

#[rt::test]
async fn a_manual_run_ends_on_the_bus_and_its_appdir_boots_again() {
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let h = boot(&dir.root, BootOptions::default()).await.unwrap();
    let workflow = json!({
        "name": "Pipeline",
        "project": { "kind": "existing", "projectPath": rt::path::join(&[&dir.workspaces_dir, "acme", "app"]) },
        "settings": { "timezone": "UTC" },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "greet", "type": "shell", "name": "Greet", "config": { "script": "echo hello" } },
        ],
        "edges": [{ "source": "start", "target": "greet" }],
    });
    let written = h.inject(Inject::post("/api/workflows").json(&workflow)).await.unwrap();
    assert_eq!(written.status_code, 201, "{}", written.body());
    let id = written.json().unwrap()["workflow"]["id"].as_str().unwrap().to_owned();
    let started = h.inject(Inject::post(format!("/api/workflows/{id}/run")).json(&json!({}))).await.unwrap();
    let run_id = started.json().unwrap()["runId"].as_str().expect("a run").to_owned();
    let finished = h.wait_event(run_finished(&run_id)).await.unwrap();
    assert_eq!(finished.payload["run"]["status"], "succeeded", "{}", finished.payload);
    // The same event again, now from what was seen; and none matches after the last one.
    assert_eq!(h.wait_event(run_finished(&run_id)).await.unwrap().id, finished.id);
    let since = h.events.borrow().len();
    let missing = h.wait_event_since(run_finished(&run_id), 1, since).await.unwrap_err();
    assert!(missing.message().starts_with("no matching workflow event within 1 ms; saw: "), "{missing}");
    let file = rt::path::join(&[&orq_config_3::config_pkg::workflow_runs_dir(&dir.root), &run_id, "run.json"]);
    let read = || async { rt::json::parse(&rt::fs::read_file_to_string(&file).await?) };
    let run = wait_for_file_state(&file, read, |run: &Value| run["status"] == "succeeded").await.unwrap();
    assert_eq!(run["id"], run_id.as_str());
    h.close().await.unwrap();
    h.close().await.unwrap();

    let again = boot(&dir.root, BootOptions::default()).await.unwrap();
    let listed = again.inject("/api/workflows").await.unwrap().json().unwrap();
    assert_eq!(listed["workflows"][0]["id"], id.as_str());
    again.close().await.unwrap();
    dir.cleanup().await.unwrap();
}
