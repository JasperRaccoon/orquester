//! Port of apps/daemon/src/knowledge/linking/mykg-files.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const STARTED: &str = "2026-10-23T09:30:00.000Z";
const GROW: &str = "09:44:00 [INFO] mykg.cli — Command: /venv/bin/mykg extract-graph /in --session s --update --append-with-grow-schema";
const PICKED: &str =
    "09:45:00 [INFO] mykg.steps.pass2 — Step 6 — grow_schema back-fill: re-extracting 1 old file(s), chunks {'ke_old000000001.md': [1]}";

fn session(log: &[(&str, &[&str])]) -> (TempDir, MykgSessionPaths) {
    let dir = temp_dir("orq-mykg-files-");
    let paths = mykg_session_paths(dir.path(), "s");
    let state =
        json!({ "status": "running", "steps": { "schema_flatten": { "status": "done", "completed_at": "2026-10-23T09:45:00.000000+00:00" } } });
    dir.write("mykg_sessions/s/intermediate/pipeline_state.json", json::stringify(&state));
    for (name, lines) in log {
        dir.write(&format!("mykg_sessions/s/{name}"), format!("{}\n", lines.join("\n")));
    }
    (dir, paths)
}

/// growSchemaResume: redoes nothing once Pass 2 began after the back-fill, grows again when the attempt never reached it, and reads a rotated log
#[rt::test]
async fn grow_schema_resumes() {
    let began = "09:50:00 [INFO] mykg.pass2 — Pass 2 batched — 3 file(s), 3 chunk(s) → 3 batch(es)";
    let (_dir, finished) = session(&[("run.log", &[GROW, PICKED, began])]);
    assert_eq!(grow_schema_resume(&finished, STARTED).await, GrowSchemaResume::Update { backfill: vec![] });

    let (_dir, undecided) = session(&[("run.log", &[GROW, "09:45:00 [INFO] mykg.orchestrator — DONE schema_flatten"])]);
    assert_eq!(grow_schema_resume(&undecided, STARTED).await, GrowSchemaResume::Grow);

    // The attempt's start rotated out to run.log.1; the back-fill it picked is in run.log.
    let earlier = "09:00:00 [INFO] mykg.cli — Command: /venv/bin/mykg extract-graph /in --session s --update";
    let (_dir, rotated) = session(&[("run.log.1", &[earlier, "…", GROW]), ("run.log", &[PICKED])]);
    assert_eq!(grow_schema_resume(&rotated, STARTED).await, GrowSchemaResume::Update { backfill: vec!["ke_old000000001".to_owned()] });
}
