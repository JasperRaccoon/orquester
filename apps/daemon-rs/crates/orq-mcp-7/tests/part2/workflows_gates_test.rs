//! Port of apps/daemon/src/mcp/tools/workflows.gates.test.ts
//!
//! The gate tools and run_workflow's launcher return (spec 2026-11-10 §6.3, §8), through THE executor: `run_workflow {wait: true}` returns at
//! once when a gate of its run tree (a sub-workflow's too) asks the calling chat; `decide_workflow_gate` resolves a gate by block name, maps
//! each answer to a compact next step, and is Act with no card; `list_workflow_gates` keeps a chat to its project plus the gates assigned to
//! it. The route's own authorization is in the workflows' e2e gate tests.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_3::mcp::testing::{FakeDaemonApi, ServeWorkflowReferencesOptions, bus_event_on, serve_workflow_references};
use orq_mcp_7::mcp::executor::ExecutorDeps;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::Deferred;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const STAMP: &str = "2026-11-10T12:00:00.000Z";
const DECIDE: &str = "/api/workflow-runs/run-1/gates/gate-1/decide";

/// `{ ...value, ...over }`.
fn with(mut value: Value, over: Value) -> Value {
    let Value::Object(over) = over else { panic!("not an object") };
    value.as_object_mut().unwrap().extend(over);
    value
}

struct Sandbox {
    _root: Root,
    api: Rc<FakeDaemonApi>,
    own: String,
    other: String,
}

fn sandbox() -> Sandbox {
    let root = Root::new("mcp-gates-", &["acme/api", "beta/app"]);
    let api = FakeDaemonApi::new();
    api.set_roots(&root.path);
    let workspaces = json!([
        { "name": "acme", "path": root.join("acme"), "projectCount": 1 },
        { "name": "beta", "path": root.join("beta"), "projectCount": 1 },
    ]);
    api.serve("GET", "/api/workspaces", 200, workspaces);
    serve_workflow_references(&api, Vec::new, ServeWorkflowReferencesOptions::default());
    Sandbox { own: root.join("acme/api"), other: root.join("beta/app"), _root: root, api }
}

fn choices() -> Value {
    json!([{ "id": "approve", "label": "Approve", "comment": "none" }, { "id": "reject", "label": "Reject", "comment": "optional" }])
}

fn definition(project_path: &str) -> Value {
    let position = json!({ "x": 0, "y": 0 });
    let gate = json!({ "question": "Ship?", "choices": choices(), "decider": { "kind": "launcher", "maxMinutes": 60 } });
    json!({
        "id": "wf-1", "name": "Deploy", "revision": 3, "enabled": false,
        "project": { "kind": "existing", "projectPath": project_path },
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3
        },
        "nodes": [
            { "id": "t", "name": "Start", "type": "trigger.manual", "position": position, "config": {} },
            { "id": "g", "name": "Approve", "type": "gate", "position": position, "config": gate },
        ],
        "edges": [{ "id": "tg", "source": "t", "sourceHandle": "success", "target": "g" }],
        "createdAt": STAMP, "updatedAt": STAMP,
    })
}

fn launcher(label: &str, session_id: &str) -> Value {
    json!({ "kind": "launcher", "label": label, "sessionId": session_id })
}

fn gate(over: Value) -> Value {
    let gate = json!({
        "gateId": "gate-1", "runId": "run-1", "workflowId": "wf-1", "nodeId": "g", "nodeName": "Approve", "source": "gate", "question": "Ship?",
        "choices": choices(), "decider": launcher("the launching chat", "me"), "phase": "agent", "openedAt": STAMP,
        "phaseStartedAt": STAMP, "phaseDeadlineAt": "2026-11-10T13:00:00.000Z", "escalated": false,
    });
    with(gate, over)
}

fn run_record(workflow: &Value, over: Value) -> Value {
    let run = json!({
        "id": "run-1", "workflowId": "wf-1", "workflowName": "Deploy", "status": "running", "trigger": { "kind": "manual" }, "test": false,
        "queuedAt": STAMP, "definition": workflow, "triggerPayload": { "kind": "manual", "input": null }, "takenEdges": [], "deadEdges": [],
        "blocks": {
            "t": { "nodeId": "t", "name": "Start", "type": "trigger.manual", "status": "succeeded", "attempt": 1 },
            "g": { "nodeId": "g", "name": "Approve", "type": "gate", "status": "waiting", "attempt": 1, "gateId": "gate-1" },
        },
    });
    with(run, over)
}

fn chat(project: &str) -> ThreadCaller {
    ThreadCaller { title: "Lead".into(), call_id: "c1".into(), ..chat_of(project) }
}

fn deps(port: Option<&Rc<FakeApprovalPort>>) -> ExecutorDeps {
    ExecutorDeps { now: Some(Rc::new(|| rt::date::parse(STAMP) as i64 + 5 * 60_000)), ..approvals(port) }
}

/// With no approval port: a call that needs a card fails.
async fn call(api: &Rc<FakeDaemonApi>, name: &str, args: Value) -> CallToolResult {
    execute(&deps(None), api, EXTERNAL, name, args).await
}
async fn call_as(api: &Rc<FakeDaemonApi>, name: &str, args: Value, who: &ThreadCaller) -> CallToolResult {
    execute(&deps(None), api, who.clone(), name, args).await
}

/// run_workflow {wait} returns at once when a gate of its run (or a child's) asks the calling chat
#[rt::test(paused)]
async fn a_wait_returns_when_a_gate_asks_the_calling_chat() {
    let s = sandbox();
    let workflow = definition(&s.own);
    // The run's first read is the signal: the tap listens from before the start, so events after it count.
    let read: Deferred<()> = Deferred::new();
    let first_read = read.clone();
    s.api
        .serve("GET", "/api/workflows/wf-1", 200, json!({ "workflow": workflow, "problems": [] }))
        .serve("POST", "/api/workflows/wf-1/run", 200, json!({ "runId": "run-1" }))
        .serve_fn("GET", "/api/workflow-runs/run-1", move |_| {
            first_read.resolve(());
            reply(200, json!({ "run": run_record(&workflow, json!({})) }))
        });
    let started = rt::time::monotonic_ms();
    let pending = rt::spawn({
        let (api, who) = (s.api.clone(), chat(&s.own));
        async move {
            let args = json!({ "workflowId": "wf-1", "revision": 3, "wait": true });
            execute(&deps(Some(&FakeApprovalPort::new())), &api, who, "run_workflow", args).await
        }
    });
    read.promise().await;
    rt::promise::after_microtasks(50).await;
    let updated = |run: &str, gate: Value| {
        s.api.emit(&bus_event_on("workflows", "workflowRun.updated", json!({ "run": { "id": run, "status": "running" }, "blocks": [], "gates": [gate] })));
    };
    // Another chat's launcher gate does not end this wait; this chat's child-run gate does.
    updated("run-9", gate(json!({ "runId": "run-9", "gateId": "x", "decider": launcher("other", "other") })));
    rt::promise::after_microtasks(50).await;
    assert!(!pending.is_settled());
    updated("child-1", gate(json!({ "runId": "child-1", "rootRunId": "run-1" })));
    let result = ok(&pending.await);
    assert!(rt::time::monotonic_ms() - started < 10_000.0, "at once: not at the next re-read");
    assert_eq!(result["finished"], false);
    assert_eq!(result["waitingOnGate"]["runId"], "child-1");
    assert_eq!(result["waitingOnGate"]["gateId"], "gate-1");
    assert_matches_re!(
        text_of(&result, "next"),
        r#"YOUR decision: decide_workflow_gate \{"runId": "child-1", "gateId": "gate-1", "choice": "<id>", "comment": "<why>"\}"#
    );
    assert_eq!(s.api.listener_count(), 0);
}

/// run_workflow: a skip names the gate that holds it back
#[rt::test]
async fn a_skip_names_the_gate() {
    let s = sandbox();
    let detail = "previous run is waiting on gate “Ship?”";
    s.api
        .serve("GET", "/api/workflows/wf-1", 200, json!({ "workflow": definition(&s.own), "problems": [] }))
        .serve("POST", "/api/workflows/wf-1/run", 200, json!({ "runId": null, "skipped": "overlap", "skipDetail": detail }));
    let result = ok(&call(&s.api, "run_workflow", json!({ "workflowId": "wf-1", "revision": 3 })).await);
    assert_eq!(result["skipDetail"], detail);
    assert_matches_re!(text_of(&result, "message"), r"waiting on gate “Ship\?”");
}

/// decide_workflow_gate: a block name finds its waiting gate; decided, escalated and already-decided answers say what next
#[rt::test]
async fn decide_answers_what_next() {
    let s = sandbox();
    let workflow = definition(&s.own);
    let decision = |choice: &str, comment: Option<&str>, by: Value| {
        let mut decision = json!({ "choice": choice, "decidedBy": by, "decidedAt": STAMP });
        if let Some(comment) = comment {
            decision["comment"] = comment.into();
        }
        decision
    };
    let you = || json!({ "kind": "human", "label": "you" });
    let older = gate(json!({ "gateId": "gate-0", "openedAt": "2026-11-10T10:00:00.000Z", "decision": decision("reject", None, you()) }));
    let run = run_record(&workflow, json!({ "gates": { "gate-0": older, "gate-1": gate(json!({})) } }));
    s.api.serve("GET", "/api/workflow-runs/run-1", 200, json!({ "run": run }));
    let posts: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
    let seen = posts.clone();
    s.api.serve_fn("POST", DECIDE, move |call| {
        let request = call.body.clone().unwrap_or_default();
        seen.borrow_mut().push((call.path.clone(), request.clone()));
        if request["escalate"] == true {
            return reply(200, json!({ "alreadyDecided": false, "gate": gate(json!({ "phase": "person", "escalated": true })) }));
        }
        let decided = decision(request["choice"].as_str().unwrap(), request["comment"].as_str(), launcher("the launching chat", "me"));
        reply(200, json!({ "alreadyDecided": false, "decision": decided, "gate": gate(json!({})) }))
    });
    // A launcher in ANOTHER project, approval-required: Act, no card (with no port, a card would fail the call).
    let caller = ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..chat(&s.other) };
    let decided = json!({ "runId": "run-1", "nodeName": "Approve", "choice": "approve", "comment": "ok" });
    let decided = ok(&call_as(&s.api, "decide_workflow_gate", decided, &caller).await);
    assert_eq!(posts.borrow()[0], (DECIDE.to_owned(), json!({ "choice": "approve", "comment": "ok" })));
    assert_eq!(decided["decided"], true);
    assert_matches_re!(text_of(&decided, "next"), r#"Recorded: "Approve"\. The run continues on that choice\. End your turn now\."#);
    let escalated = json!({ "runId": "run-1", "gateId": "gate-1", "escalate": true, "comment": "unsure" });
    let escalated = body(&call_as(&s.api, "decide_workflow_gate", escalated, &caller).await);
    assert_eq!(escalated["escalated"], true);
    assert_eq!(posts.borrow()[1].1, json!({ "comment": "unsure", "escalate": true }));

    let choose = |extra: Value| with(json!({ "runId": "run-1", "choice": "approve" }), extra);
    let by_id = || choose(json!({ "gateId": "gate-1", "comment": "x" }));
    s.api.serve("POST", DECIDE, 200, json!({ "alreadyDecided": true, "decision": decision("reject", Some("no"), you()), "gate": gate(json!({})) }));
    let already = body(&call(&s.api, "decide_workflow_gate", by_id()).await);
    assert_eq!((&already["alreadyDecided"], &already["decidedBy"]), (&json!(true), &json!("you")));
    assert_matches_re!(text_of(&already, "next"), r#"Nothing changed: "Reject" by you stands\. get_workflow_runs"#);

    refused(&call(&s.api, "decide_workflow_gate", choose(json!({}))).await, "INVALID_ARGUMENT");
    let both = choose(json!({ "gateId": "gate-1", "escalate": true, "comment": "x" }));
    refused(&call(&s.api, "decide_workflow_gate", both).await, "INVALID_ARGUMENT");
    refused(&call(&s.api, "decide_workflow_gate", choose(json!({ "nodeName": "Nope" }))).await, "GATE_NOT_FOUND");
    let error = json!({ "error": { "code": "GATE_NOT_DECIDER", "message": "Only the person may decide this gate." } });
    s.api.serve("POST", DECIDE, 403, error);
    let intruder = call_as(&s.api, "decide_workflow_gate", by_id(), &caller).await;
    assert_matches_re!(refused(&intruder, "GATE_NOT_DECIDER"), r"Do not retry");
    // A planning turn is refused before anything is sent.
    let sent = s.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post).count();
    let planning = ThreadCaller { planning: true, ..chat(&s.own) };
    refused(&call_as(&s.api, "decide_workflow_gate", by_id(), &planning).await, "PERMISSION_DENIED");
    assert_eq!(s.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post).count(), sent);
}

/// decide_workflow_gate by nodeName from a chat finds only a gate assigned to it: any other answer is one refusal, nothing sent
#[rt::test]
async fn a_name_finds_only_the_callers_own_gate() {
    let s = sandbox();
    let theirs = gate(json!({ "decider": launcher("the launching chat “Secret plans”", "someone-else") }));
    let run = run_record(&definition(&s.own), json!({ "gates": { "gate-1": theirs } }));
    let missing = json!({ "error": { "code": "RUN_NOT_FOUND", "message": "No run with id \"run-404\"." } });
    s.api
        .serve("GET", "/api/workflow-runs/run-1", 200, json!({ "run": run }))
        .serve("GET", "/api/workflow-runs/run-404", 404, missing)
        .serve("POST", DECIDE, 500, json!({}));
    let prober = ThreadCaller { thread_id: "prober".into(), runtime_mode: RuntimeMode::ApprovalRequired, ..chat(&s.other) };
    let mut messages = vec![];
    for (run_id, node_name) in [("run-1", "Approve"), ("run-1", "Nope"), ("run-404", "Approve")] {
        let args = json!({ "runId": run_id, "nodeName": node_name, "choice": "approve", "comment": "x" });
        let message = refused(&call_as(&s.api, "decide_workflow_gate", args, &prober).await, "GATE_NOT_DECIDER");
        assert!(!rt::re!(r"Secret plans|Approve|run-404").test(&message), "{message}");
        messages.push(message);
    }
    messages.dedup();
    assert_eq!(messages.len(), 1, "the same refusal whether the run or gate exists or not");
    assert!(s.api.calls.borrow().iter().all(|call| call.method != DaemonMethod::Post), "nothing is sent");
}

/// list_workflow_gates: a chat sees its project's gates plus the ones assigned to it; external callers every project's
#[rt::test]
async fn list_keeps_a_chat_to_its_own_gates() {
    let s = sandbox();
    let you = || json!({ "kind": "human", "label": "you" });
    let mine = gate(json!({ "gateId": "mine", "runId": "run-2", "projectPath": s.other, "workflowName": "Elsewhere" }));
    let local = gate(json!({ "gateId": "local", "decider": you(), "phase": "person", "projectPath": s.own, "workflowName": "Deploy" }));
    let foreign = gate(json!({ "gateId": "foreign", "runId": "run-3", "decider": you(), "phase": "person", "projectPath": s.other }));
    let (own, other) = (s.own.clone(), s.other.clone());
    s.api.serve_fn("GET", "/api/workflow-gates", move |call| {
        let project = query(call, "projectPath");
        let gates = match project.as_deref() {
            Some(path) if path == own => json!([local]),
            Some(path) if path == other => json!([foreign, mine]),
            _ => json!([local, foreign, mine]),
        };
        reply(200, json!({ "gates": gates }))
    });
    let ids = |result: &Value| result["gates"].as_array().unwrap().iter().map(|row| text_of(row, "gateId")).collect::<Vec<_>>();
    let listed = ok(&call_as(&s.api, "list_workflow_gates", json!({}), &chat(&s.own)).await);
    assert_eq!(ids(&listed), ["local", "mine"]);
    let yours = &listed["gates"][1];
    assert_eq!(yours["yours"], true);
    assert_matches_re!(text_of(yours, "call"), r#"decide_workflow_gate \{"runId": "run-2", "gateId": "mine""#);
    assert_eq!(listed["gates"][0]["waitingFor"], "5 min");
    assert_eq!(ids(&ok(&call(&s.api, "list_workflow_gates", json!({})).await)), ["local", "foreign", "mine"]);
    let project_only = json!({ "project": "beta/app", "includeDecided": true });
    assert_eq!(ids(&ok(&call(&s.api, "list_workflow_gates", project_only).await)), ["foreign", "mine"]);
    assert!(calls(&s.api).iter().any(|call| call["path"] == "/api/workflow-gates" && call["query"]["includeDecided"] == "1"));
}
