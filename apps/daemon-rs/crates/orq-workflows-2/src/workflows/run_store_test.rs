use super::super::run_context::public_run;
use super::super::test_support::{Lines, names_in, parse_record};
use super::*;
use rt::date::Date;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const NOON: i64 = 1_790_596_800_000; // 2026-09-28T12:00:00.000Z

fn definition() -> Value {
    json::to_value(&parse_record(&json!({
        "id": "wf-1",
        "name": "Nightly",
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "createdAt": "2026-09-01T00:00:00.000Z",
        "updatedAt": "2026-09-01T00:00:00.000Z"
    })))
}

fn run(id: &str, over: Value) -> PersistedRun {
    let mut run = json!({
        "version": 1,
        "id": id,
        "workflowId": "wf-1",
        "workflowName": "Nightly",
        "status": "succeeded",
        "trigger": { "kind": "manual" },
        "test": false,
        "queuedAt": "2026-09-28T10:00:00.000Z",
        "definition": definition(),
        "triggerPayload": { "kind": "manual", "input": null },
        "blocks": {},
        "takenEdges": [],
        "deadEdges": [],
        "depth": 0
    });
    json::spread(run.as_object_mut().unwrap(), &over);
    json::from_value(run).unwrap()
}

/// Queued `minutes_ago` before 2026-09-28T12:00Z.
fn at(minutes_ago: i64) -> String {
    Date::from_ms(NOON - minutes_ago * 60_000).to_iso_string().unwrap()
}

async fn open(dir: &TempDir) -> Rc<FileRunStore> {
    open_logged(dir, &Lines::new()).await
}
async fn open_logged(dir: &TempDir, lines: &Rc<Lines>) -> Rc<FileRunStore> {
    let store = FileRunStore::new(RunStoreOptions { dir: dir.path().into(), logger: Some(lines.clone()) });
    store.init().await;
    store
}
async fn page(store: &FileRunStore, workflow_id: &str, limit: i64, before: Option<&str>) -> (Vec<String>, Option<String>) {
    let listing = store.list_for_workflow(workflow_id, ListRunsOptions { before: before.map(str::to_owned), limit }).await.unwrap();
    (listing.runs.iter().map(|run| run.id.clone()).collect(), listing.before)
}
fn is_dir(path: &str) -> bool {
    sync::stat(path).unwrap().is_directory()
}

/// create/save: run.json is atomic and 0600, the last save wins, the index follows
#[rt::test]
async fn last_save_wins_and_the_index_follows() {
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    let running = run("run-a", json!({ "status": "running", "startedAt": at(1) }));
    store.create(&running).await.unwrap();
    let file = dir.join("run-a/run.json");
    assert_eq!(sync::stat(&file).unwrap().mode & 0o777, 0o600);
    assert_eq!(store.active_for_workflow("wf-1").len(), 1);

    // Many saves in a row: coalesced, never out of order.
    let step = |i: i64| json!({ "status": "running", "startedAt": at(1), "current": { "nodeId": "n", "name": "Step", "index": i + 1, "total": 20 } });
    let mut saves: Vec<_> = (0..20).map(|i| store.save(&run("run-a", step(i)))).collect();
    saves.push(store.save(&run("run-a", json!({ "status": "succeeded", "startedAt": at(1), "endedAt": at(0) }))));
    rt::promise::all(saves).await.unwrap();
    let on_disk = json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap();
    assert_eq!(on_disk["status"], "succeeded");
    let keys: Vec<_> = on_disk.as_object().unwrap().keys().map(String::as_str).collect();
    let after = |later: &str, earlier: &str| keys.iter().position(|key| *key == later) > keys.iter().position(|key| *key == earlier);
    assert!(after("definition", "queuedAt") && after("startedAt", "blocks") && after("endedAt", "startedAt"), "{keys:?}");
    assert!(!names_in(&dir.join("run-a")).iter().any(|name| name.ends_with(".tmp")));
    assert_eq!(store.active_for_workflow("wf-1").len(), 0);
    assert_eq!(store.latest_for_workflow("wf-1").unwrap().status.as_str(), "succeeded");
    assert_eq!(store.load("run-a").await.unwrap().unwrap().status.as_str(), "succeeded");
    let outside = temp_dir("orq-wf-runs-");
    let outside_id = path::relative(&dir, &outside);
    outside.write("run.json", json::stringify(&run(&outside_id, json!({}))));
    assert_eq!(store.load(&outside_id).await.unwrap(), None, "an existing run outside the store is never read");
    store.flush().await;
}

/// init rebuilds the index from the run directories; an unreadable run.json is skipped
#[rt::test]
async fn init_rebuilds_the_index() {
    let dir = temp_dir("orq-wf-runs-");
    let first = open(&dir).await;
    first.create(&run("run-old", json!({ "queuedAt": at(30) }))).await.unwrap();
    first.create(&run("run-new", json!({ "queuedAt": at(10), "status": "running" }))).await.unwrap();
    first.create(&run("run-other", json!({ "workflowId": "wf-2", "queuedAt": at(5) }))).await.unwrap();
    first.flush().await;
    dir.write("run-broken/run.json", "{nope");
    sync::mkdir(&dir.join("run-empty"), MkdirOptions::default()).unwrap();
    // A stale index.json must not win over the directories.
    let ghost = json!({ "size": 1, "mtimeMs": 1, "summary": { "id": "ghost", "workflowId": "wf-1", "queuedAt": at(1), "status": "running" } });
    dir.write("index.json", json!({ "version": 1, "runs": { "ghost": ghost } }).to_string());

    let lines = Lines::new();
    let second = open_logged(&dir, &lines).await;
    assert_eq!(page(&second, "wf-1", 10, None).await, (vec!["run-new".into(), "run-old".into()], None));
    assert_eq!(second.active_for_workflow("wf-1").iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["run-new"]);
    assert_eq!(second.list_unfinished().await.unwrap().iter().map(|run| run.id.as_str()).collect::<Vec<_>>(), ["run-new"]);
    assert_eq!(second.latest_for_workflow("wf-2").unwrap().id, "run-other");
    assert!(lines.text().contains("run-broken"));

    // The rewritten cache is reused on the next boot (same answer).
    second.flush().await;
    let third = open(&dir).await;
    assert_eq!(page(&third, "wf-1", 10, None).await.0, ["run-new", "run-old"]);
    third.flush().await;
}

/// Not in the TS suite: TS reads `blocks` as an object or not at all.
#[rt::test]
async fn a_run_without_a_blocks_object_is_unreadable() {
    let dir = temp_dir("orq-wf-runs-");
    let with_blocks = |id: &str, blocks: Value| {
        let mut record = json::to_value(&run(id, json!({})));
        record["blocks"] = blocks;
        dir.write(&format!("{id}/run.json"), record.to_string());
    };
    with_blocks("run-null", Value::Null);
    with_blocks("run-text", "x".into());
    with_blocks("run-good", json!({}));
    let lines = Lines::new();
    let store = open_logged(&dir, &lines).await;
    assert_eq!(page(&store, "wf-1", 10, None).await.0, ["run-good"]);
    for id in ["run-null", "run-text"] {
        assert!(lines.text().contains(&format!("workflow-runs/{id}/run.json is unreadable; the run is not listed.")));
        assert_eq!(store.load(id).await.unwrap(), None);
    }
    store.flush().await;
}

/// Not in the TS suite: a frozen child counts by a revision that is a number, as TS lists them.
#[rt::test]
async fn only_numbered_revisions_of_the_frozen_children_are_served() {
    let dir = temp_dir("orq-wf-runs-");
    let mut record = json::to_value(&run("run-1", json!({})));
    record["subWorkflows"] = json!({ "w2": { "id": "w2", "revision": 4 }, "w3": { "id": "w3", "revision": "v2" }, "w4": { "id": "w4" }, "w5": null });
    dir.write("run-1/run.json", record.to_string());
    record["id"] = "run-2".into();
    record["subWorkflows"] = json!({ "w3": { "id": "w3", "revision": "v2" } });
    dir.write("run-2/run.json", record.to_string());
    let store = open(&dir).await;
    let served = async |id: &str| json::to_value(&persisted_run_to_wire(&store.load(id).await.unwrap().unwrap())).get("subWorkflowRevisions").cloned();
    assert_eq!(served("run-1").await, Some(json!({ "w2": 4 })));
    assert_eq!(served("run-2").await, None);
    store.flush().await;
}

/// Not in the TS suite: TS never looks into the frozen definition, so a run is listed, read, rewritten and swept whatever build wrote it.
#[rt::test]
async fn a_run_with_a_foreign_definition_is_listed_read_and_swept() {
    rt::time::mock_now(NOON);
    let dir = temp_dir("orq-wf-runs-");
    let foreign = |id: &str, over: Value| {
        let mut record = json::to_value(&run(id, over));
        record["definition"] = json!({
            "id": "wf-1", "project": { "kind": "cloud" }, "settings": { "overlap": "interleave" }, "futureKey": 1,
            "nodes": [{ "id": "a", "name": "A", "type": "telepathy", "config": { "wave": 1 } }, { "id": "b", "type": "wait", "config": { "kind": "moon" } }],
            "edges": [{ "id": "e", "source": "a", "target": "b", "weight": 2 }]
        });
        dir.write(&format!("{id}/run.json"), record.to_string());
        record
    };
    const DAY: i64 = 24 * 60;
    let kept = json!({ "path": "/w/ws/wf-kept", "deleted": false });
    foreign("run-new", json!({ "queuedAt": at(5), "error": "boom", "futureKey": 1 }));
    foreign("run-kept", json!({ "queuedAt": at(40 * DAY), "status": "failed", "tempProject": kept }));
    foreign("run-old", json!({ "queuedAt": at(41 * DAY) }));
    let mut active = foreign("run-active", json!({ "queuedAt": at(6), "status": "running" }));

    let store = open(&dir).await;
    assert_eq!(page(&store, "wf-1", 10, None).await.0, ["run-new", "run-active", "run-kept", "run-old"]);
    let listed = json::to_value(&store.summary_of("run-new").unwrap());
    assert_eq!(listed["error"], "boom");
    has_none(&listed, &["definition", "blocks", "futureKey"]);
    let [mut unfinished] = <[PersistedRun; 1]>::try_from(store.list_unfinished().await.unwrap()).unwrap();
    assert_eq!(json::to_value(&unfinished), active);
    assert_eq!(json::to_value(&persisted_run_to_wire(&unfinished))["definition"], active["definition"]);
    unfinished.status = json::from_value("interrupted".into()).unwrap();
    store.save(&unfinished).await.unwrap();
    active["status"] = "interrupted".into();
    let written = sync::read_file_to_string(&dir.join("run-active/run.json")).unwrap();
    assert_eq!(json::parse(&written).unwrap(), active);

    store.sweep().await.unwrap();
    assert_eq!(page(&store, "wf-1", 10, None).await.0, ["run-new", "run-active", "run-kept"]);
    assert!(!names_in(&dir).contains(&"run-old".to_owned()));
    store.flush().await;
}

/// paging: `before` is a run id cursor, newest first; an unknown cursor is a first page
#[rt::test]
async fn paging_by_run_id_cursor() {
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    for i in 0..5 {
        store.create(&run(&format!("run-{i}"), json!({ "queuedAt": at(50 - i) }))).await.unwrap();
    }
    let (runs, before) = page(&store, "wf-1", 2, None).await;
    assert_eq!((runs, before.as_deref()), (vec!["run-4".into(), "run-3".into()], Some("run-3")));
    let (runs, before) = page(&store, "wf-1", 2, before.as_deref()).await;
    assert_eq!(runs, ["run-2", "run-1"]);
    assert_eq!(page(&store, "wf-1", 2, before.as_deref()).await, (vec!["run-0".into()], None));
    assert_eq!(page(&store, "wf-1", 2, Some("gone")).await.0, ["run-4", "run-3"]);
    assert_eq!(page(&store, "nobody", 2, None).await, (vec![], None));
    store.flush().await;
}

/// sweep keeps the newest 100 and nothing older than 30 days, preserving active runs
#[rt::test]
async fn sweep_keeps_the_newest_and_active_runs() {
    rt::time::mock_now(NOON);
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    for i in 0..102 {
        store.create(&run(&format!("run-{i}"), json!({ "queuedAt": at(i * 10), "endedAt": at(i * 10) }))).await.unwrap();
    }
    const DAY: i64 = 24 * 60;
    store.create(&run("run-active", json!({ "queuedAt": at(1100), "status": "running" }))).await.unwrap();
    let ancient = json!({ "workflowId": "wf-2", "queuedAt": at(31 * DAY), "endedAt": at(31 * DAY) });
    store.create(&run("run-ancient", ancient)).await.unwrap();
    let ancient_active = json!({ "workflowId": "wf-2", "queuedAt": at(32 * DAY), "status": "queued" });
    store.create(&run("run-ancient-active", ancient_active)).await.unwrap();
    store.sweep().await.unwrap();
    let kept: Vec<String> = (0..100).map(|i| format!("run-{i}")).chain(["run-active".to_owned()]).collect();
    assert_eq!(page(&store, "wf-1", 200, None).await.0, kept);
    assert_eq!(page(&store, "wf-2", 10, None).await.0, ["run-ancient-active"]);
    for gone in ["run-100", "run-101", "run-ancient"] {
        assert_eq!(store.load(gone).await.unwrap(), None);
    }
    store.save(&run("run-101", json!({}))).await.unwrap();
    store.append_event("run-101", Map::from_iter([("type".to_owned(), "late".into())])).await.unwrap();
    assert!(!names_in(&dir).contains(&"run-101".to_owned()));
    store.flush().await;
}

/// sweep keeps a run whose temporary project is still there, until the project is deleted
#[rt::test]
async fn sweep_keeps_a_run_with_a_temporary_project() {
    rt::time::mock_now(NOON);
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    const DAY: i64 = 24 * 60;
    let kept = json!({ "path": "/w/ws/wf-kept", "deleted": false, "deleteAfter": at(-60) });
    store.create(&run("run-new", json!({ "queuedAt": at(0), "endedAt": at(0), "status": "succeeded" }))).await.unwrap();
    let with_project = json!({ "queuedAt": at(31 * DAY), "endedAt": at(31 * DAY), "status": "failed", "tempProject": kept });
    store.create(&run("run-kept", with_project)).await.unwrap();
    store.create(&run("run-plain", json!({ "queuedAt": at(32 * DAY), "endedAt": at(32 * DAY), "status": "failed" }))).await.unwrap();
    store.sweep().await.unwrap();
    assert_eq!(page(&store, "wf-1", 10, None).await.0, ["run-new", "run-kept"]);
    // The sweeper deleted the project: the next retention sweep takes the run.
    let mut loaded = store.load("run-kept").await.unwrap().unwrap();
    loaded.temp_project = Some(json::from_value(json!({ "path": "/w/ws/wf-kept", "deleted": true })).unwrap());
    store.save(&loaded).await.unwrap();
    store.sweep().await.unwrap();
    assert_eq!(page(&store, "wf-1", 10, None).await.0, ["run-new"]);
    store.flush().await;
}

/// events append as NDJSON; attempt dirs and output files live under the run
#[rt::test]
async fn events_attempts_and_output_files() {
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    store.create(&run("run-x", json!({}))).await.unwrap();
    let event = |n: i64| store.append_event("run-x", Map::from_iter([("n".to_owned(), n.into())]));
    rt::promise::all([event(1), event(2), event(3)]).await.unwrap();
    let text = sync::read_file_to_string(&dir.join("run-x/events.ndjson")).unwrap();
    let lines: Vec<Value> = text.trim().split('\n').map(|line| json::parse(line).unwrap()).collect();
    assert_eq!(lines, [json!({ "n": 1 }), json!({ "n": 2 }), json!({ "n": 3 })]);

    let attempt = store.attempt_dir("run-x", "node-1", 2).await.unwrap();
    assert_eq!(attempt, dir.join("run-x/nodes/node-1/2"));
    assert!(is_dir(&attempt));
    let escaped = store.attempt_dir("run-x", "../../evil", 1).await.unwrap();
    let under_run = path::relative(&dir.join("run-x/nodes"), &escaped);
    assert!(!path::is_absolute(&under_run) && under_run != ".." && !under_run.starts_with("../"));
    assert!(is_dir(&escaped));

    let big = json!({ "text": "y".repeat(100_000) });
    let file = store.write_output_file("run-x", "node-1", 2, &big).await.unwrap();
    assert_eq!(file, format!("{attempt}/output.json"));
    assert_eq!(sync::stat(&file).unwrap().mode & 0o777, 0o600);
    assert_eq!(store.read_output_file(&file).await.unwrap(), big);
    let other = temp_dir("orq-wf-runs-");
    assert!(store.read_output_file(&other.write("outside.json", r#"{"secret":"host-only"}"#)).await.is_err());
    store.flush().await;
}

/// deleteForWorkflow removes every run of that workflow only
#[rt::test]
async fn delete_for_workflow_removes_its_runs_only() {
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    store.create(&run("run-a", json!({}))).await.unwrap();
    store.create(&run("run-b", json!({ "status": "running" }))).await.unwrap();
    store.create(&run("run-c", json!({ "workflowId": "wf-2" }))).await.unwrap();
    store.delete_for_workflow("wf-1", None).await.unwrap();
    assert!(store.latest_for_workflow("wf-1").is_none());
    let left: Vec<String> = names_in(&dir).into_iter().filter(|name| name.starts_with("run-")).collect();
    assert_eq!(left, ["run-c"]);
    assert!(store.summary_of("run-a").is_none());
    store.flush().await;
}

/// persistedRunToWire: frozen sub-workflow definitions cross the wire as their revisions only; a run without them has none
#[test]
fn frozen_sub_workflows_cross_as_revisions() {
    let mut child = definition();
    child["id"] = "wf-child".into();
    child["revision"] = 4.into();
    let wire = json::to_value(&persisted_run_to_wire(&run("run-f", json!({ "subWorkflows": { "wf-child": child } }))));
    assert!(wire.get("subWorkflows").is_none());
    assert_eq!(wire["subWorkflowRevisions"], json!({ "wf-child": 4 }));
    let older = json::to_value(&persisted_run_to_wire(&run("run-g", json!({}))));
    assert!(older.get("subWorkflowRevisions").is_none(), "an older run (no map) has none");
}

fn has_none(value: &Value, keys: &[&str]) {
    for key in keys {
        assert!(value.get(key).is_none(), "{key}");
    }
}

/// toRunSummary / persistedRunToWire: bookkeeping stripped, outputs cut to the preview
#[test]
fn summary_and_wire_strip_bookkeeping() {
    let block = |id: &str, r#type: &str, over: Value| {
        let mut block = json!({ "nodeId": id, "name": id.to_uppercase(), "type": r#type, "status": "succeeded", "attempt": 1 });
        json::spread(block.as_object_mut().unwrap(), &over);
        block
    };
    let waiting = json!({ "status": "waiting", "waitingOn": { "kind": "timer", "until": at(0), "purpose": "wait" } });
    let persisted = run(
        "run-w",
        json!({
            "status": "failed",
            "error": "boom",
            "retryOf": "run-v",
            "seededOutputs": { "a": 1 },
            "secretExpressions": ["secrets.KEY | upper"],
            "blocks": {
                "a": block("a", "code", json!({ "output": { "small": true } })),
                "b": block("b", "code", json!({ "output": "é".repeat(40_000), "outputFile": "/x/output.json" })),
                "c": block("c", "wait", waiting)
            }
        }),
    );
    let summary = json::to_value(&to_run_summary(&persisted));
    assert_eq!((&summary["status"], &summary["error"], &summary["retryOf"]), (&"failed".into(), &"boom".into(), &"run-v".into()));
    has_none(&summary, &["definition", "triggerPayload", "blocks"]);
    let wire = json::to_value(&persisted_run_to_wire(&persisted));
    has_none(&wire, &["version", "depth", "seededOutputs", "secretExpressions"]);
    let blocks = &wire["blocks"];
    assert_eq!(blocks["a"]["output"], json!({ "small": true }));
    has_none(&blocks["a"], &["outputTruncated"]);
    assert_eq!(blocks["b"]["outputTruncated"], true);
    assert_eq!(blocks["b"]["output"], format!("\"{}", "é".repeat(32_767)));
    has_none(&blocks["b"], &["outputFile"]);
    has_none(&blocks["c"], &["waitingOn"]);
}

/// persistedRunToWire: loop passes cross without file paths or interruption markers; loop counters cross
#[test]
fn loop_passes_cross_without_bookkeeping() {
    let pass = json!({
        "pass": 1, "status": "cancelled", "attempt": 1, "output": "é".repeat(40_000), "outputFile": "/x/1/output.json",
        "interruptedFrom": { "kind": "child-run", "runId": "c1" }
    });
    let block = json!({
        "nodeId": "a", "name": "A", "type": "code", "status": "pending", "attempt": 0, "pass": 2, "passAttemptBase": 1, "loopEdgeId": "back",
        "passes": [pass]
    });
    let persisted = run("run-l", json!({ "loopCounters": { "back": 1 }, "loopLimits": { "back": 3 }, "blocks": { "a": block } }));
    let wire = json::to_value(&persisted_run_to_wire(&persisted));
    assert_eq!(wire["loopCounters"], json!({ "back": 1 }));
    assert_eq!(wire["loopLimits"], json!({ "back": 3 }));
    let block = &wire["blocks"]["a"];
    has_none(block, &["passAttemptBase", "loopEdgeId"]);
    assert_eq!(block["pass"], 2);
    let pass = &block["passes"][0];
    has_none(pass, &["outputFile", "interruptedFrom"]);
    assert_eq!(pass["outputTruncated"], true);
    assert_eq!(pass["output"], format!("\"{}", "é".repeat(32_767)), "a pass's output is cut to the preview too");
}

/// The store's own keys stay in it whatever another version put in them, and what this build does not know of a block goes out.
#[test]
fn odd_bookkeeping_stays_in_the_store() {
    let read = r#"{"version":1,"id":"r","workflowId":"w","workflowName":"W","status":"running","trigger":{"kind":"manual"},"test":false,"queuedAt":"t","definition":{"id":"w","nodes":[],"edges":[]},"triggerPayload":null,"blocks":{"a":{"nodeId":"a","name":"A","type":"agent","status":"running","attempt":1,"hops":[{"agent":"claude","model":"m","accountId":"x","sessionId":"s","startedAt":"t","via":"initial","speed":"fast"}],"outputFile":7,"waitingOn":7,"passAttemptBase":"one","loopEdgeId":7,"passes":[{"status":"succeeded","attempt":1,"pass":1,"outputFile":7,"interruptedFrom":7}]}},"takenEdges":[],"deadEdges":[],"depth":"deep","seededOutputs":7,"fromNodeId":7,"testNodeOnly":"no","usePinned":"no","queuedFor":7,"subWorkflows":7,"parentAttempt":"one","pendingGates":"one","parked":"yes","skipDetail":7,"gateNotices":7,"secretExpressions":7,"finalOutputNodeId":7,"startedAt":7,"newer":1}"#;
    let run: PersistedRun = json::parse_as(read).unwrap();
    // As TS serves it: a live run, then one served without the engine.
    let live = r#"{"id":"r","workflowId":"w","workflowName":"W","status":"running","trigger":{"kind":"manual"},"test":false,"queuedAt":"t","startedAt":7,"definition":{"id":"w","nodes":[],"edges":[]},"triggerPayload":null,"blocks":{"a":{"nodeId":"a","name":"A","type":"agent","status":"running","attempt":1,"hops":[{"agent":"claude","model":"m","accountId":"x","sessionId":"s","startedAt":"t","via":"initial","speed":"fast"}],"passes":[{"status":"succeeded","attempt":1,"pass":1}]}},"takenEdges":[],"deadEdges":[]}"#;
    assert_eq!(json::stringify(&public_run(&run)), live);
    let mut stored = json::parse(live).unwrap();
    let kept = json!({
        "testNodeOnly": "no", "usePinned": "no", "queuedFor": 7, "pendingGates": "one", "parked": "yes", "skipDetail": 7, "finalOutputNodeId": 7,
        "newer": 1
    });
    json::spread(stored.as_object_mut().unwrap(), &kept);
    stored["blocks"]["a"]["outputTruncated"] = true.into();
    stored["blocks"]["a"]["passes"][0]["outputTruncated"] = true.into();
    assert_eq!(json::to_value(&persisted_run_to_wire(&run)), stored);
    // What is set later stands where each literal has it, and the wire's `blocks` behind the record's own keys.
    let keys = |run: &WorkflowRun| json::to_value(run).as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
    let set = |mut run: PersistedRun| {
        (run.error, run.ended_at, run.duration_ms) = (Some("e".into()), Some("t".into()), Some(1));
        run
    };
    assert_eq!(
        keys(&public_run(&set(run.clone()))),
        "id,workflowId,workflowName,status,trigger,test,queuedAt,startedAt,endedAt,durationMs,error,definition,triggerPayload,blocks,takenEdges,deadEdges"
    );
    let own = "id,workflowId,workflowName,status,trigger,test,queuedAt,definition,triggerPayload,takenEdges,deadEdges";
    let odd = "testNodeOnly,usePinned,queuedFor,pendingGates,parked,skipDetail,finalOutputNodeId,startedAt,newer";
    assert_eq!(keys(&persisted_run_to_wire(&run)), format!("{own},{odd},blocks"));
    let plain = set(PersistedRun { as_read: None, ..run });
    assert_eq!(keys(&persisted_run_to_wire(&plain)), format!("{own},newer,endedAt,durationMs,error,blocks"));
}

/// exists: a recorded run (readable or not) is true; a missing one false; another I/O error throws; deleted and invalid ids are false
#[rt::test]
async fn exists_tells_recorded_runs() {
    let dir = temp_dir("orq-wf-runs-");
    let store = open(&dir).await;
    store.create(&run("run-a", json!({ "workflowId": "wf-x" }))).await.unwrap();
    assert!(store.exists("run-a").await.unwrap());
    assert!(!store.exists("run-missing").await.unwrap(), "ENOENT");
    // Recorded but unreadable: still recorded.
    dir.write("run-bad/run.json", "{not json");
    assert_eq!(store.load("run-bad").await.unwrap(), None);
    assert!(store.exists("run-bad").await.unwrap());
    // A run id whose directory is a file: ENOTDIR, which says nothing definite.
    dir.write("run-file", "x");
    assert_eq!(store.exists("run-file").await.unwrap_err().code(), Some("ENOTDIR"));
    let outside = temp_dir("orq-wf-runs-");
    outside.write("run.json", "{}");
    assert!(!store.exists(&path::relative(&dir, &outside)).await.unwrap(), "an existing run outside the store is never looked up");
    assert!(!store.exists("").await.unwrap());
    store.delete_for_workflow("wf-x", None).await.unwrap();
    assert!(!store.exists("run-a").await.unwrap(), "deleted");
    store.flush().await;
}
