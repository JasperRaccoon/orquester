//! Port of apps/daemon/src/workflows/services.test.ts: the slot pool and the sweepers (see NOT_PORTED.md for the rest).
use super::test_kit::*;
use super::testing::fakes::{FakeProjects, InMemoryRunStore, InMemoryWorkflowStore, ManualClock, silent_logger, workflow};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::snapshot;
use orq_mcp_3::mcp::testing::{FakeDaemonApi, FakeDaemonApiOverrides};
use orq_workflows_1::workflows::contracts::{PersistedRun, RunStore};
use orq_workflows_3::workflows::scheduler_queue::{AcquireOptions, SlotAbortedError, create_slot_pool};
use orq_workflows_3::workflows::sweepers::{WorkflowSweepersDeps, create_workflow_sweepers};
use rt::abort::AbortController;
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

// slot pool

/// FIFO past the cap; aborted waiters leave the queue; force skips it
#[rt::test]
async fn the_slot_pool_is_fifo_past_the_cap() {
    let pool = create_slot_pool(1);
    let signal = AbortController::new().signal();
    let first = pool.acquire(&signal, AcquireOptions::default()).await.unwrap();
    let order: Rc<RefCell<Vec<&str>>> = Rc::default();
    let aborter = AbortController::new();
    let waiter = |name: &'static str, aborted: &'static str, signal| {
        let (slot, order) = (pool.acquire(signal, AcquireOptions::default()), order.clone());
        rt::spawn(async move {
            let slot = slot.await;
            order.borrow_mut().push(match &slot {
                Ok(_) => name,
                Err(error) if error.is::<SlotAbortedError>() => aborted,
                Err(_) => "?",
            });
            slot
        })
    };
    let second = waiter("second", "?", &signal);
    let aborting = aborter.signal();
    let third = waiter("third", "third aborted", &aborting);
    let fourth = waiter("fourth", "?", &signal);
    aborter.abort();
    assert!(third.await.is_err());
    let forced = pool.acquire(&signal, AcquireOptions { force: true }).await.unwrap();
    forced();
    first();
    first();
    second.await.unwrap()();
    fourth.await.unwrap()();
    assert_eq!(*order.borrow(), ["third aborted", "second", "fourth"]);
    let late = pool.acquire(&aborter.signal(), AcquireOptions::default()).await;
    assert!(late.is_err_and(|error| error.is::<SlotAbortedError>()));
}

// sweepers

fn finished_run(id: &str, extra: Value) -> PersistedRun {
    let mut run = json!({
        "version": 1,
        "id": id,
        "workflowId": "w1",
        "workflowName": "W",
        "status": "failed",
        "trigger": { "kind": "manual" },
        "test": false,
        "queuedAt": "2026-09-20T10:00:00.000Z",
        "endedAt": "2026-09-20T10:05:00.000Z",
        "definition": workflow("w1", vec![t()], vec![], None),
        "triggerPayload": null,
        "blocks": {},
        "takenEdges": [],
        "deadEdges": [],
        "depth": 0,
    });
    rt::json::spread(run.as_object_mut().unwrap(), &extra);
    of(run)
}
/// The run's definition is another version's: a block type and a project kind this build does not know.
fn with_foreign_definition(mut extra: Value) -> Value {
    let node = json!({ "id": "x", "name": "X", "type": "telepathy", "config": { "wave": 1 } });
    extra["definition"] = json!({ "id": "w1", "project": { "kind": "cloud", "region": "eu" }, "nodes": [node], "edges": [] });
    extra
}
fn temp_project(path: &str, delete_after: &str) -> Value {
    json!({ "tempProject": { "path": path, "deleted": false, "deleteAfter": delete_after } })
}

/// deletes temp projects past deleteAfter and closes old workflow tabs nobody wrote in
#[rt::test]
async fn a_sweep_deletes_temp_projects_and_closes_old_tabs() {
    let clock = ManualClock::starting_at("2026-09-28T10:00:00.000Z");
    let run_store = InMemoryRunStore::new();
    let store = InMemoryWorkflowStore::new([workflow("w1", vec![t()], vec![], None)]);
    let projects = FakeProjects::new();
    let mut running = finished_run("running", json!({ "status": "running" }));
    running.ended_at = None;
    for run in [
        finished_run("old", with_foreign_definition(temp_project("/w/ws/wf-old", "2026-09-27T10:00:00.000Z"))),
        finished_run("fresh", temp_project("/w/ws/wf-fresh", "2026-09-30T10:00:00.000Z")),
        finished_run("recent", json!({ "endedAt": "2026-09-27T10:00:00.000Z" })),
        running,
    ] {
        run_store.create(&run).await.unwrap();
    }

    let session = |id: &str, project_path: &str, created_at: Option<&str>, run_id: Option<&str>| {
        let mut session = json!({ "id": id, "kind": "agent-chat", "projectPath": project_path });
        if let Some(created_at) = created_at {
            session["createdAt"] = created_at.into();
        }
        if let Some(run_id) = run_id {
            session["owner"] = json!({ "kind": "workflow", "workflowId": "w1", "runId": run_id, "nodeId": "A" });
        }
        session
    };
    let app = "/w/ws/app";
    let long_ago = Some("2026-09-10T10:00:00.000Z");
    let sessions = json!([
        session("s-old", app, None, Some("old")),
        session("s-talked", app, None, Some("old")),
        session("s-recent", app, None, Some("recent")),
        session("s-running", app, None, Some("running")),
        session("s-gone", app, None, Some("swept-long-ago")),
        // Run records gone (retention, a deleted workflow): the tab's own clock decides.
        session("s-gone-old", app, long_ago, Some("swept-1")),
        session("s-gone-talked", app, long_ago, Some("swept-2")),
        session("s-gone-young", app, Some("2026-09-25T10:00:00.000Z"), Some("swept-3")),
        session("s-temp", "/w/ws/wf-old", None, Some("old")),
        session("s-user", app, None, None),
    ]);
    let thread = |user_at: Option<&str>| {
        let message = |id: &str, text: &str, at: &str| {
            json!({ "kind": "message", "id": id, "role": "user", "text": text, "turnId": null, "streaming": false, "createdAt": at, "updatedAt": "x" })
        };
        let mut items = vec![message("m1", "workflow prompt", "2026-09-20T10:00:00.000Z")];
        items.extend(user_at.map(|at| message("m2", "thanks", at)));
        // A whole snapshot: the client reads nothing less.
        let mut thread = js(&snapshot());
        thread["items"] = items.into();
        json!({ "kind": "snapshot", "thread": thread })
    };
    let (talked, gone_talked, silent) = (thread(Some("2026-09-21T09:00:00.000Z")), thread(Some("2026-09-26T09:00:00.000Z")), thread(None));
    let api = FakeDaemonApi::new();
    let calls: Rc<RefCell<Vec<(DaemonMethod, String)>>> = Rc::default();
    let called = calls.clone();
    let request = move |method: DaemonMethod, path: String, _| {
        let (status, body) = match method {
            DaemonMethod::Get if path == "/api/sessions" => (200, sessions.clone()),
            DaemonMethod::Get if path.contains("s-talked") => (200, talked.clone()),
            DaemonMethod::Get if path.contains("s-gone-talked") => (200, gone_talked.clone()),
            DaemonMethod::Get => (200, silent.clone()),
            _ => (204, Value::Null),
        };
        called.borrow_mut().push((method, path));
        Box::pin(async move { Ok(DaemonResponse { status, body }) }) as rt::LocalBoxFuture<'static, _>
    };
    *api.overrides.borrow_mut() = FakeDaemonApiOverrides { request: Some(Rc::new(request)), ..Default::default() };
    let sweepers = create_workflow_sweepers(WorkflowSweepersDeps {
        clock,
        run_store: run_store.clone(),
        store,
        projects: projects.clone(),
        api: Rc::new(move || Some(api.clone() as Rc<dyn DaemonApi>)),
        active_run_ids: Rc::new(Vec::new),
        logger: Some(silent_logger()),
    });
    let report = sweepers.sweep_now().await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.temp_projects_deleted, ["/w/ws/wf-old"]);
    assert_eq!(*projects.deleted.borrow(), ["/w/ws/wf-old"]);
    let temp_of = |id: &str| js(&run_store.runs.borrow()[id])["tempProject"].take();
    assert_eq!(temp_of("old"), json!({ "path": "/w/ws/wf-old", "deleted": true }));
    assert_eq!(temp_of("fresh")["deleted"], false);
    assert_eq!(js(&run_store.runs.borrow()["old"])["definition"], with_foreign_definition(json!({}))["definition"], "saved as it was");
    assert_eq!(report.tabs_closed, ["s-old", "s-gone-old"]);
    for path in ["/api/sessions/s-old", "/api/sessions/s-gone-old"] {
        assert!(calls.borrow().iter().any(|(method, called)| *method == DaemonMethod::Delete && called == path), "{path} was closed");
    }
}

/// runs hourly on the injected clock and stops cleanly
#[rt::test]
async fn the_sweepers_run_hourly_and_stop_cleanly() {
    const MIN: i64 = 60_000;
    let clock = ManualClock::starting_at("2026-09-28T10:00:00.000Z");
    let run_store = InMemoryRunStore::new();
    let projects = FakeProjects::new();
    let due_now = |path: &str| {
        use orq_workflows_1::workflows::contracts::Clock;
        temp_project(path, &clock.now().to_iso_string().unwrap())
    };
    run_store.create(&finished_run("due", due_now("/w/ws/due"))).await.unwrap();
    let sweepers = create_workflow_sweepers(WorkflowSweepersDeps {
        clock: clock.clone(),
        run_store: run_store.clone(),
        store: InMemoryWorkflowStore::new([]),
        projects: projects.clone(),
        api: Rc::new(|| None),
        active_run_ids: Rc::new(Vec::new),
        logger: None,
    });
    sweepers.start();
    clock.advance(59 * MIN).await;
    assert!(projects.deleted.borrow().is_empty());
    clock.advance(MIN).await;
    assert_eq!(*projects.deleted.borrow(), ["/w/ws/due"]);
    clock.advance(60 * MIN).await;
    assert_eq!(*projects.deleted.borrow(), ["/w/ws/due"]);
    sweepers.stop();
    run_store.create(&finished_run("later", due_now("/w/ws/later"))).await.unwrap();
    clock.advance(3 * 60 * MIN).await;
    assert_eq!(*projects.deleted.borrow(), ["/w/ws/due"]);
}
