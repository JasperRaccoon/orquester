//! Port of apps/daemon/src/workflows/engine-fixes.test.ts
//!
//! Regression tests for the engine review fixes: nothing proceeds unrecorded after `stop()`, the pre-spawn marker, sub-workflow redaction, outside
//! cancellation, temp-project durability, git refs, run error kinds, reserved registration and prototype-safe block ids.
use super::test_kit::*;
use super::testing::fakes::{edge, flush, node, workflow};
use super::testing::harness::{answers, scripted};
use orq_api_5::api_pkg::WorkflowNodeType::*;
use orq_api_5::api_pkg::{Workflow, WorkflowEdge, WorkflowNode, WorkflowNodeType, WorkflowRunErrorKind, WorkflowTriggerKind};
use orq_root_3::workflows::nodes::http::create_http_executor;
use orq_workflows_1::workflows::contracts::{
    NodeResult, PersistedRun, RunStore, SandboxExit, SandboxResult, TempProjectSource, WorkflowEngine,
};
use orq_workflows_nodes_1::workflows::nodes::gate::{GateExecutorOptions, create_gate_executor};
use rt::Error;
use rt::fetch::{Response, fetch_fn, override_fetch};
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// T → `block`.
fn just(block: WorkflowNode) -> Rc<Workflow> {
    let edges = vec![edge("T", &block.id)];
    workflow("w1", vec![t(), block], edges, None)
}

// engine fixes: nothing runs unrecorded after stop()

/// an HTTP POST reached after stop() is not sent; the resumed run sends it exactly once
#[rt::test]
async fn an_http_post_reached_after_stop_is_not_sent() {
    let env = Env::new(vec![just(node("H", Http, json!({ "method": "POST", "url": "https://api.test/x" })))], "run");
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&env.projects.as_ref().unwrap().on_current_branch, None);
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let sent = calls.clone();
    let _fetch = override_fetch(fetch_fn(move |url, _| {
        sent.borrow_mut().push(url);
        async { Response::from_json(&json!({}), ()) }
    }));
    let first = env.boot(execs![create_http_executor()]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    first.engine.stop().await.unwrap();
    gate.release();
    flush().await;
    assert!(calls.borrow().is_empty(), "the stopped engine's block never sent its POST");

    let second = env.boot(execs![create_http_executor()]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(calls.borrow().len(), 1, "sent once in all");
}

/// a runner spawned while the engine stopped is adopted from its handle, never spawned twice
#[rt::test]
async fn a_runner_spawned_while_the_engine_stopped_is_adopted() {
    let env = Env::new(vec![just(code_node("A"))], "run");
    let sandbox = env.sandbox.clone().unwrap();
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&sandbox.on_spawn, None);
    let first = env.boot(execs![]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let marker = first.stored(&run_id).await["blocks"]["A"]["waitingOn"].take();
    assert_eq!(marker["kind"], "process");
    assert_eq!(marker["spawning"], true, "the pre-spawn marker is on disk before the spawn");
    first.engine.stop().await.unwrap();
    gate.release();
    flush().await;
    assert_eq!(sandbox.processes.borrow().len(), 1, "the spawn in flight completed");

    let second = env.boot(execs![]);
    second.engine.resume().await.unwrap();
    flush().await;
    assert_eq!(sandbox.processes.borrow().len(), 1, "adopted from handle.json, not spawned again");
    sandbox.finish(sandbox.last().handle.pid, exit_with(SandboxResult::Ok { value: 7.into() }));
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(second.stored(&run_id).await["blocks"]["A"]["output"], 7);
}

// engine fixes: a run.json that cannot be written

/// a block whose wait cannot be saved fails without starting its work
#[rt::test]
async fn a_block_whose_wait_cannot_be_saved_fails_without_starting_its_work() {
    let h = harness(vec![just(code_node("A"))], execs![]);
    h.run_store.on_save.set(|run| async move {
        match js(&run)["blocks"]["A"]["status"].as_str() {
            Some("running") => Err(Error::new("ENOSPC: no space left on device")),
            _ => Ok(None),
        }
    });
    let ended = h.run_to_end("w1", json!({})).await;
    assert_eq!(ended.result["status"], "failed");
    assert!(h.sandbox.processes.borrow().is_empty(), "nothing was spawned");
    let message = "The block's progress could not be saved: ENOSPC: no space left on device";
    assert_eq!(ended.run["blocks"]["A"]["error"], json!({ "kind": "internal", "message": message }));
}

/// a gate whose reviewer's wait cannot be saved asks the person, and starts no reviewer
#[rt::test]
async fn a_gate_whose_reviewers_wait_cannot_be_saved_asks_the_person() {
    let decider = json!({ "kind": "agent", "prompt": { "kind": "text", "text": "Review." }, "chain": [{ "agent": "claude", "model": "opus" }] });
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let started = asked.clone();
    let agent = executor(Agent, move |ctx| {
        let started = started.clone();
        async move {
            let waiting_on = json!({
                "kind": "agent", "sessionId": "", "commandId": "", "command": "turn", "baseline": null, "deadlineAt": "2099-01-01T00:00:00.000Z",
                "phase": "creating", "state": {},
            });
            ctx.set_waiting_on(wait_on(waiting_on)).await?;
            started.borrow_mut().push(ctx.node.id.clone());
            Ok(ok(json!({})))
        }
    });
    let gate = create_gate_executor(GateExecutorOptions { agent: Some(agent) });
    let h = harness(vec![just(node("G", Gate, json!({ "question": "Ship?", "decider": decider })))], execs![gate]);
    h.run_store.on_save.set(|run| async move {
        if js(&run)["blocks"]["G"]["waitingOn"]["agent"].is_object() { Err(Error::new("ENOSPC")) } else { Ok(None) }
    });
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let gate = h.seen(&run_id).await["gates"][gate_id_of(&h, &run_id).await].take();
    assert!(asked.borrow().is_empty(), "no reviewer was started");
    assert_eq!(gate["phase"], "person");
    let reason = "Reviewer agent (claude) could not be asked: The block's progress could not be saved: ENOSPC";
    assert_eq!(gate["escalationReason"], reason);
    h.cancel(&run_id).await;
}

/// a block whose next step cannot be saved stops the step at work
#[rt::test]
async fn a_block_whose_next_step_cannot_be_saved_stops_the_step_at_work() {
    let wait = |dir: &str| json!({ "kind": "process", "pid": 1, "starttime": 1, "attemptDir": dir, "deadlineAt": "2099-01-01T00:00:00.000Z" });
    let env = Env::new(vec![just(code_node("A"))], "run");
    let runs = env.runs();
    let stopped: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = stopped.clone();
    let code = executor(Code, move |ctx| {
        let (runs, seen) = (runs.clone(), seen.clone());
        async move {
            if ctx.signal.aborted() {
                seen.borrow_mut().push(js(&ctx.resume_from));
                return Ok(NodeResult::Cancelled);
            }
            ctx.set_waiting_on(wait_on(wait("one"))).await?;
            runs.on_save.set(|_| async { Err(Error::new("ENOSPC")) });
            ctx.set_waiting_on(wait_on(wait("two"))).await?;
            Ok(NodeResult::Succeeded { output: None, handle: None, warnings: None })
        }
    });
    let ended = env.boot(execs![code]).run_to_end("w1", json!({})).await;
    assert_eq!(ended.result["status"], "failed");
    assert_eq!(*stopped.borrow(), [wait("two")]);
}

// engine fixes: a resumed run that ends before its walk

/// a run whose project is gone after a restart stops the process it left running
#[rt::test]
async fn a_run_whose_project_is_gone_stops_the_process_it_left_running() {
    let env = Env::new(vec![just(code_node("A"))], "run");
    let first = env.boot(execs![]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    let pid = first.sandbox.last().handle.pid;
    first.engine.stop().await.unwrap();
    first.projects.existing.borrow_mut().clear();

    let second = env.boot(execs![]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["errorKind"], "project_missing");
    assert_eq!(*second.sandbox.killed.borrow(), [pid]);
    assert_eq!(second.stored(&run_id).await["blocks"]["A"]["status"], "cancelled");
}

// engine fixes: redaction and outcomes

/// a parent's secret rendered into a sub-workflow's input is redacted in the child run
#[rt::test]
async fn a_parents_secret_is_redacted_in_the_child_run() {
    let sub = node("S", WorkflowNodeType::Workflow, json!({ "workflowId": "c", "input": "{{ secrets.PARENT_TOKEN }}" }));
    let parent = workflow("p", vec![t(), sub], vec![edge("T", "S")], None);
    let child = workflow("c", vec![t(), code_node("X")], vec![edge("T", "X")], None);
    let code = scripted(Code, [("X", answers(|ctx| ok(json!({ "got": js(&ctx.expression_context().trigger)["input"] }))))]);
    let h = harness(vec![parent, child], execs![code]);
    h.secrets.set("PARENT_TOKEN", "parent-only-secret-value", Some("p")).await.unwrap();
    let run = h.run_to_end("p", json!({})).await.run;
    let child_run = h.stored(&text(&run["blocks"]["S"]["childRunId"])).await;
    let events: Vec<_> = h.events.borrow().iter().map(|event| event.payload.clone()).collect();
    let everything = format!("{child_run}{}", json!(events));
    assert!(!everything.contains("parent-only-secret-value"), "the child keeps and broadcasts no parent secret");
    assert!(child_run["triggerPayload"].to_string().contains("«secret:PARENT_TOKEN»"));
}

/// T → A → B, both code blocks.
fn a_then_b() -> Rc<Workflow> {
    workflow("w1", vec![t(), code_node("A"), code_node("B")], vec![edge("T", "A"), edge("A", "B")], None)
}

/// a code runner stopped from outside fails the block; the run does not succeed
#[rt::test]
async fn a_code_runner_stopped_from_outside_fails_the_block() {
    let h = harness(vec![a_then_b()], execs![]);
    let run_id = h.begin("w1", json!({})).await;
    flush().await;
    let killed = SandboxExit { signal: Some("SIGTERM".into()), cancelled: Some(true), ..SandboxExit::default() };
    h.sandbox.finish(h.sandbox.last().handle.pid, killed);
    assert_eq!(h.ended(&run_id).await["status"], "failed");
    let run = h.seen(&run_id).await;
    assert_eq!(run["blocks"]["A"]["status"], "failed");
    assert_eq!(run["blocks"]["A"]["error"]["kind"], "interrupted");
}

/// a block that answers cancelled while nothing cancelled the run fails it
#[rt::test]
async fn a_block_that_answers_cancelled_fails_the_run() {
    let code = scripted(Code, [("A", answers(|_| NodeResult::Cancelled))]);
    let h = harness(vec![a_then_b()], execs![code]);
    assert_eq!(h.run_to_end("w1", json!({})).await.result["status"], "failed");
    assert_eq!(code.seen(), ["A"]);
}

/// a missing existing project fails the run with errorKind project_missing
#[rt::test]
async fn a_missing_project_fails_the_run() {
    let gone = json!({ "project": { "kind": "existing", "projectPath": "/w/ws/gone" } });
    let h = harness(vec![workflow("w1", vec![t(), code_node("A")], vec![edge("T", "A")], gone)], execs![]);
    let result = h.run_to_end("w1", json!({})).await.result;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["errorKind"], "project_missing");
    assert_eq!(h.run_store.latest_for_workflow("w1").unwrap().error_kind, Some(WorkflowRunErrorKind::ProjectMissing));
}

// engine fixes: temporary projects

fn temp_workflow(source: Value, nodes: Vec<WorkflowNode>, edges: Vec<WorkflowEdge>) -> Rc<Workflow> {
    workflow("w1", nodes, edges, json!({ "name": "Nightly", "project": { "kind": "temp", "workspace": "ws", "source": source } }))
}
fn empty_temp_workflow() -> Rc<Workflow> {
    temp_workflow(json!({ "kind": "empty" }), vec![t(), code_node("A")], vec![edge("T", "A")])
}
const TEMP_PATH: &str = "/w/ws/wf-nightly-run0001";

/// a restart during the creation: the pending path is on disk, removed, and made again
#[rt::test]
async fn a_restart_during_the_creation_of_the_project() {
    let env = Env::new(vec![empty_temp_workflow()], "run");
    let projects = env.projects.clone().unwrap();
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&projects.on_create_temp, None);
    let first = env.boot(execs![scripted(Code, [])]);
    let run_id = first.begin("w1", json!({})).await;
    flush().await;
    assert_eq!(first.stored(&run_id).await["tempProject"], json!({ "path": TEMP_PATH, "deleted": false, "pending": true }));
    first.engine.stop().await.unwrap();
    gate.release();
    flush().await;

    let second = env.boot(execs![scripted(Code, [])]);
    second.engine.resume().await.unwrap();
    assert_eq!(second.ended(&run_id).await["status"], "succeeded");
    assert_eq!(projects.deleted.borrow()[0], TEMP_PATH, "the leftover went before the retry");
    assert_eq!(projects.created.borrow().len(), 2);
    assert_eq!(second.stored(&run_id).await["tempProject"], json!({ "path": TEMP_PATH, "deleted": true }));
}

/// a failed creation removes what it left and records nothing pending
#[rt::test]
async fn a_failed_creation_removes_what_it_left() {
    let h = harness(vec![empty_temp_workflow()], execs![scripted(Code, [])]);
    *h.projects.fail_create.borrow_mut() = Some(Error::new("clone failed"));
    let ended = h.run_to_end("w1", json!({})).await;
    assert_eq!(ended.result["status"], "failed");
    assert_eq!(*h.projects.deleted.borrow(), [TEMP_PATH]);
    assert_eq!(h.stored(&ended.run_id).await["tempProject"], json!({ "path": TEMP_PATH, "deleted": true }));
}

/// a project whose record cannot be saved is not created
#[rt::test]
async fn a_project_whose_record_cannot_be_saved_is_not_created() {
    let h = harness(vec![empty_temp_workflow()], execs![scripted(Code, [])]);
    h.run_store.on_save.set(|run| async move {
        if js(&run)["tempProject"]["pending"] == true { Err(Error::new("ENOSPC")) } else { Ok(None) }
    });
    let ended = h.run_to_end("w1", json!({})).await;
    assert_eq!(ended.result["status"], "failed");
    assert_eq!(ended.result["error"], "Could not create the temporary project: the run could not be saved: ENOSPC");
    assert!(h.projects.created.borrow().is_empty());
}

/// A running run on disk, of `definition`.
fn running(id: &str, definition: &Rc<Workflow>, extra: Value) -> PersistedRun {
    let mut run = json!({
        "version": 1, "id": id, "workflowId": "w1", "workflowName": "w1", "status": "running", "trigger": { "kind": "manual" }, "test": false,
        "queuedAt": "2026-09-28T09:00:00.000Z", "definition": js(definition), "triggerPayload": null, "blocks": {}, "takenEdges": [], "deadEdges": [],
        "depth": 0,
    });
    rt::json::spread(run.as_object_mut().unwrap(), &extra);
    of(run)
}
/// T → A, and a block no edge reaches whose id this build refuses.
fn unreadable_definition() -> Rc<Workflow> {
    let mut definition = (*just(code_node("A"))).clone();
    definition.nodes.push(WorkflowNode { id: "__proto__".into(), name: "Evil".into(), ..definition.nodes[1].clone() });
    Rc::new(definition)
}

/// a run whose saved state cannot be read is due for the sweeper (here every state TS cannot walk, not only `definition: null`)
#[rt::test]
async fn a_run_whose_saved_state_cannot_be_read_is_due_for_the_sweeper() {
    let env = Env::new(vec![empty_temp_workflow()], "run");
    let definitions = [json!(null), json!("later"), json!({ "nodes": {}, "edges": [] }), json!({ "nodes": [] }), json!({ "nodes": [null], "edges": [] })];
    for (index, definition) in definitions.iter().enumerate() {
        let broken = json!({ "definition": definition, "tempProject": { "path": "/w/ws/wf-x", "deleted": false, "pending": true } });
        env.runs().create(&running(&format!("broken-{index}"), &just(code_node("A")), broken)).await.unwrap();
    }
    let h = env.boot(execs![]);
    h.engine.resume().await.unwrap();
    for (index, definition) in definitions.iter().enumerate() {
        let run = h.stored(&format!("broken-{index}")).await;
        assert_eq!((&run["status"], &run["definition"]), (&json!("interrupted"), definition));
        assert_eq!(run["error"], "The run's saved state could not be read.");
        assert_ne!(text(&run["tempProject"]["deleteAfter"]), "", "the sweeper will delete its project");
        assert!(run["tempProject"].get("pending").is_none());
    }
}

/// stopping during the finalize's delete leaves the project due for the sweeper
#[rt::test]
async fn stopping_during_the_finalizes_delete() {
    let h = harness(vec![empty_temp_workflow()], execs![scripted(Code, [])]);
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&h.projects.on_delete_project, Some(()));
    let run_id = h.begin("w1", json!({})).await;
    for _ in 0..5 {
        flush().await;
    }
    h.engine.stop().await.unwrap();
    gate.release();
    let saved = h.stored(&run_id).await;
    assert_eq!(saved["status"], "succeeded");
    assert_eq!(saved["tempProject"]["deleted"], false);
    assert_ne!(text(&saved["tempProject"]["deleteAfter"]), "", "deleteAfter was set before the delete was awaited");
}

/// a release event clones at its tag; a PR head the clone cannot resolve is retried at the PR branch
#[rt::test]
async fn a_release_event_clones_at_its_tag() {
    let source = json!({ "kind": "clone", "url": "https://git.test/r.git" });
    let on = |id: &str, event: Value| {
        let trigger = node(id, TriggerGit, json!({ "repo": { "kind": "project" }, "event": event }));
        harness(vec![temp_workflow(source.clone(), vec![trigger, code_node("A")], vec![edge(id, "A")])], execs![scripted(Code, [])])
    };
    let h = on("G", json!({ "kind": "release", "includePrereleases": false }));
    let release = json!({ "id": "1", "name": "v1.2.0", "tag": "v1.2.0", "body": "", "url": "https://git.test/r/releases/1", "prerelease": false });
    let payload = json!({
        "kind": "git", "event": "release", "repo": { "url": "https://git.test/r.git", "name": "r" }, "ref": "refs/tags/v1.2.0", "sha": "",
        "tag": "v1.2.0", "release": release,
    });
    let fired = h.fire("w1", Some("G"), WorkflowTriggerKind::Git, payload, None).await;
    h.ended(&fired).await;
    let tagged = TempProjectSource::Clone { url: "https://git.test/r.git".into(), r#ref: Some("v1.2.0".into()) };
    assert_eq!(h.projects.created.borrow()[0].source, tagged);

    let h2 = on("P", json!({ "kind": "pull_request", "actions": ["opened"] }));
    h2.projects.on_create_temp.set(|input| async move {
        match input.source {
            TempProjectSource::Clone { r#ref: Some(r#ref), .. } if r#ref == "0123456789ab" => Err(Error::new("fatal: couldn't find remote ref")),
            _ => Ok(None),
        }
    });
    let pr = json!({
        "number": 3, "title": "t", "body": "", "url": "u", "author": "a", "head": "feature/x", "base": "main", "action": "opened",
        "headSha": "0123456789ab",
    });
    let payload = json!({
        "kind": "git", "event": "pull_request", "repo": { "url": "https://git.test/r.git", "name": "r" }, "ref": "refs/heads/feature/x",
        "sha": "0123456789ab", "pr": pr,
    });
    let fired = h2.fire("w1", Some("P"), WorkflowTriggerKind::Git, payload, None).await;
    assert_eq!(h2.ended(&fired).await["status"], "succeeded");
    let refs: Vec<_> = h2.projects.created.borrow().iter().map(|created| created.source.clone()).collect();
    assert_eq!(refs, [TempProjectSource::Clone { url: "https://git.test/r.git".into(), r#ref: Some("feature/x".into()) }]);
}

// engine fixes: registration and block ids

/// a run is not active until its record exists; a failed create leaves nothing active
#[rt::test]
async fn a_run_is_not_active_until_its_record_exists() {
    let h = harness(vec![just(code_node("A"))], execs![scripted(Code, [])]);
    let gate = Hold::default();
    gate.hold();
    let seen_during_create: Rc<RefCell<Option<Vec<String>>>> = Rc::default();
    let (engine, waits, seen) = (h.engine.clone(), gate.clone(), seen_during_create.clone());
    h.run_store.on_create.set(move |_| {
        *seen.borrow_mut() = Some(engine.active_run_ids());
        let waits = waits.clone();
        async move {
            waits.passed().await;
            Err(Error::new("disk full"))
        }
    });
    let runs = h.clone();
    let started = rt::spawn(async move { runs.run("w1", json!({})).await });
    flush().await;
    gate.release();
    let error = started.await.unwrap_err();
    assert!(error.message().contains("Could not record the run"), "{}", error.message());
    assert_eq!(*seen_during_create.borrow(), Some(vec![]));
    assert!(h.engine.active_run_ids().is_empty());
    h.run_store.on_create.clear();
}

/// a workflow deleted while its run is being recorded starts nothing, here or after a restart
#[rt::test]
async fn a_workflow_deleted_while_its_run_is_being_recorded_starts_nothing() {
    let code = scripted(Code, []);
    let h = harness(vec![just(code_node("A"))], execs![code]);
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&h.run_store.on_create, None);
    let runs = h.clone();
    let started = rt::spawn(async move { runs.refused("w1", json!({})).await });
    flush().await;
    h.store.remove("w1");
    gate.release();
    assert_eq!(started.await, (404, "WORKFLOW_NOT_FOUND".to_owned()));
    flush().await;
    assert!(code.seen().is_empty());
    assert!(h.engine.active_run_ids().is_empty());
    assert!(h.run_store.list_unfinished().await.unwrap().is_empty(), "no restart resumes it");
}

/// a workflow deleted while the run its retry copies is being read starts nothing
#[rt::test]
async fn a_workflow_deleted_while_its_retry_is_being_read_starts_nothing() {
    let code = scripted(Code, []);
    let h = harness(vec![just(code_node("A"))], execs![code]);
    let run_id = h.begin("w1", json!({})).await;
    h.ended(&run_id).await;
    let gate = Hold::default();
    gate.hold();
    gate.hold_calls(&h.run_store.on_load, None);
    let runs = h.clone();
    let started = rt::spawn(async move { runs.refused("w1", json!({ "retryOf": run_id })).await });
    flush().await;
    h.store.remove("w1");
    gate.release();
    assert_eq!(started.await, (404, "WORKFLOW_NOT_FOUND".to_owned()));
    assert_eq!(h.run_store.runs.borrow().len(), 1);
}

/// a stored run naming a block `__proto__` is interrupted, never walked
#[rt::test]
async fn a_stored_run_naming_a_block_proto_is_interrupted() {
    let env = Env::new(vec![], "run");
    let blocks: Value = rt::json::parse(r#"{"__proto__": {"nodeId": "__proto__", "name": "Evil", "type": "code", "status": "running", "attempt": 1}}"#).unwrap();
    env.runs().create(&running("evil", &unreadable_definition(), json!({ "blocks": blocks }))).await.unwrap();
    let code = scripted(Code, []);
    let h = env.boot(execs![code]);
    h.engine.resume().await.unwrap();
    assert_eq!(h.stored("evil").await["status"], "interrupted");
    assert!(code.seen().is_empty(), "never walked");
}

// engine fixes: a cut text keeps no secret prefix

/// an invalid URL quoting a long secret is redacted before it is cut
#[rt::test]
async fn an_invalid_url_quoting_a_long_secret_is_redacted_before_it_is_cut() {
    let secret = format!("S{}", "s".repeat(300));
    for name in ["LONG", "LONG | upper"] {
        let h = harness(vec![just(node("H", Http, json!({ "url": format!("https://exa mple/{{{{ secrets.{name} }}}}") })))], execs![]);
        h.secrets.set("LONG", &secret, None).await.unwrap();
        let run = h.run_to_end("w1", json!({})).await.run;
        let error = &run["blocks"]["H"]["error"];
        assert_eq!(error["kind"], "validation");
        assert!(!text(&error["message"]).to_lowercase().contains("ssssssssss"), "{error}");
        assert!(has(&error["message"], &format!("«secret:{name}»")), "{error}");
    }
}
