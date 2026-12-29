//! Port of apps/daemon/src/workflows/nodes/nodes.test.ts
use crate::workflows::test_kit::*;
use crate::workflows::testing::fakes::{FakeProjects, InMemoryRunStore, edge, flush, node, workflow};
use crate::workflows::testing::harness::{HarnessOptions, create_harness};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_html_preview_1::workflows::sandbox::sandbox::{SandboxRunnerOptions, create_sandbox_runner};
use orq_workflows_1::workflows::clock::real_clock;
use orq_workflows_1::workflows::contracts::WorkflowEngine;
use orq_workflows_nodes_1::workflows::nodes::shell::create_shell_executor;
use rt::json::Value;
use serde_json::json;

const CAP: usize = 16 * 1024 * 1024;

// wait

/// until HH:MM waits for the next such time in the block's time zone
#[rt::test]
async fn until_waits_for_the_next_such_time_in_the_blocks_time_zone() {
    // 10:00Z is 12:00 in Madrid (CEST): the next 09:00 there is tomorrow 07:00Z.
    let until = node("W", Wait, json!({ "kind": "until", "time": "09:00", "timezone": "Europe/Madrid" }));
    let h = harness(vec![workflow("w1", vec![t(), until], vec![edge("T", "W")], None)], execs![]);
    let run_id = h.begin("w1", json!({ "input": "carry" })).await;
    flush().await;
    let block = h.stored(&run_id).await["blocks"]["W"].take();
    assert_eq!(block["status"], "waiting");
    assert_eq!(block["waitingOn"], json!({ "kind": "timer", "until": "2026-09-29T07:00:00.000Z", "purpose": "wait" }));
    h.clock.jump(21 * 60 * 60_000 - 1);
    h.clock.advance(0).await;
    assert_eq!(h.stored(&run_id).await["status"], "running");
    h.clock.advance(1).await;
    let result = h.ended(&run_id).await;
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["finalOutput"], json!({ "kind": "manual", "input": "carry" }));
}

/// the workflow's own time zone applies when the block names none
#[rt::test]
async fn the_workflows_own_time_zone_applies() {
    let until = node("W", Wait, json!({ "kind": "until", "time": "12:30" }));
    let wf = workflow("w1", vec![t(), until], vec![edge("T", "W")], json!({ "settings": { "timezone": "Europe/Madrid" } }));
    let h = harness(vec![wf], execs![]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(h.stored(&run_id).await["blocks"]["W"]["waitingUntil"], "2026-09-28T10:30:00.000Z");
    h.cancel(&run_id).await;
    assert_eq!(h.ended(&run_id).await["status"], "cancelled");
}

// shell output caps

/// Runs `script` in a real sandbox, with `$K` the filtered secret `S3CRET-KEY`: its Shell block, once the run succeeded, and that block's output.
async fn run_shell(script: &str) -> (Value, Value) {
    let root = rt::testing::temp_dir("orq-wf-shell-");
    let project_path = root.join("ws/app");
    rt::fs::mkdir(&project_path, rt::fs::MkdirOptions::RECURSIVE).await.unwrap();
    let projects = FakeProjects::new();
    projects.existing.borrow_mut().insert(project_path.clone());
    let env = json!([{ "name": "K", "value": "{{ secrets.KEY | upper }}" }]);
    let wf = workflow(
        "w1",
        vec![t(), node("S", Shell, json!({ "script": script, "env": env }))],
        vec![edge("T", "S")],
        json!({ "project": { "kind": "existing", "projectPath": project_path } }),
    );
    let h = create_harness(HarnessOptions {
        workflows: vec![wf],
        executors: execs![create_shell_executor()],
        run_store: Some(InMemoryRunStore::with_root(&root.join("runs"))),
        projects: Some(projects),
        engine_clock: Some(real_clock()),
        engine_sandbox: Some(create_sandbox_runner(SandboxRunnerOptions { appdir_tmp: Some(root.path().into()), ..SandboxRunnerOptions::default() })),
        ..HarnessOptions::default()
    });
    h.secrets.set("KEY", "s3cret-key", None).await.unwrap();
    let run_id = h.begin("w1", json!({})).await;
    let result = h.ended(&run_id).await;
    let run = h.seen(&run_id).await;
    assert_eq!(result["status"], "succeeded", "{}", run["error"]);
    let output = h.engine.node_output(&run_id, "S").await.unwrap().output.unwrap();
    (run["blocks"]["S"].clone(), output)
}

/// stdout and stderr are the tails within the cap, with a warning; the whole log stays on disk
#[rt::test]
async fn stdout_and_stderr_are_the_tails_within_the_cap() {
    let (block, output) = run_shell("echo head; head -c 16777216 /dev/zero | tr '\\0' 'a'; echo tail; echo err-tail >&2").await;
    assert!(rt::json::stringify(&output).len() <= CAP);
    let stdout = output["stdout"].as_str().unwrap();
    assert!(stdout.ends_with("tail\n"), "the tail is kept");
    assert!(!stdout.contains("head\n"), "the head is cut");
    assert_eq!(output["stderr"], "err-tail\n");
    let warnings = block["warnings"].as_array().expect("truncation is reported");
    assert!(warnings.iter().any(|warning| !text(warning).is_empty()));
    assert!(block["logs"]["stdoutBytes"].as_u64().unwrap() > CAP as u64, "the log itself is whole");
}

/// a filtered secret the cut goes through is still redacted in the tail
#[rt::test]
async fn a_filtered_secret_the_cut_goes_through() {
    // Each stream keeps 4 KiB less than half the cap: here from the secret's last characters on.
    let (block, output) = run_shell(&format!("echo \"$K\"; head -c {} /dev/zero | tr '\\0' 'a'", CAP / 2 - 4096 - 5)).await;
    assert_eq!(block["warnings"], json!(["stdout was cut to its tail; the whole log is kept."]));
    let stdout = output["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("«secret:KEY | upper»\na"), "{}", &stdout[..20]);
}

/// a stream that escaping makes too big is cut alone: the other one is not reported as cut
#[rt::test]
async fn a_stream_that_escaping_makes_too_big_is_cut_alone() {
    // A NUL is 6 bytes in JSON: 3 MB of them fit their tail, but not the output.
    let (block, output) = run_shell("head -c 3000000 /dev/zero; echo err >&2").await;
    assert!(output["stdout"].as_str().unwrap().len() < 3_000_000);
    assert_eq!(output["stderr"], "err\n");
    assert_eq!(block["warnings"], json!(["stdout was cut to its tail; the whole log is kept."]));
}
