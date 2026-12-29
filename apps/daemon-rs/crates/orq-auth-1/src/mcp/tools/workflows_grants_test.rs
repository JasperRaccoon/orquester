//! Port of apps/daemon/src/mcp/tools/workflows-grants.test.ts: the `workflows` chat grant end to end:
//! the REAL catalog tools, the executor and the REAL approval port, registry and `agent-tools.json` store (`connect_executor`,
//! as the daemon wires them), over a fake workflow backend. A person answers each card on the registry.
//!
//! - create → run → fix → run → delete under one chat grant (the create approved with "Allow in this chat" makes the grant and joins it);
//! - a second create joins the grant only through the card that says so;
//! - a workflow the chat did not create (or explicitly grant) cards every time — approving once never widens the grant — until the user grants it
//!   explicitly on its card;
//! - the grant never covers a change whose project union leaves the caller's project, nor a caller below Full access.
use crate::agent_tools::approval_port::{AgentToolsRuntime, AgentToolsRuntimeDeps, AgentToolsTab, connect_executor, create_agent_tools_runtime};
use indexmap::IndexMap;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{PatchEnvironment, Workflow, apply_workflow_patch, create_workflow_from_request};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, TOOL_APPROVAL_EVENT_TYPE, agent_chat_routes};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{head, snapshot};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, ServeWorkflowReferencesOptions, serve_workflow_references};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call, executor_ports};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use orq_workflows_1::workflows::reference_index::{ReferenceIndexSource, WorkflowReferenceIndex, callers_key};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::fs::{self, MkdirOptions};
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, json, re};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

fn answer(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}
fn refusal(status: i64, code: &str, message: &str) -> DaemonResponse {
    answer(status, json!({ "error": { "code": code, "message": message } }))
}
fn not_found() -> DaemonResponse {
    refusal(404, "WORKFLOW_NOT_FOUND", "No such workflow")
}
fn served(workflow: &Workflow) -> Value {
    json!({ "workflow": json::to_value(workflow), "problems": [] })
}

/// A small in-memory workflow backend behind the real routes' paths.
struct Backend {
    api: Weak<FakeDaemonApi>,
    own: String,
    store: RefCell<IndexMap<String, Rc<Workflow>>>,
    ids: Rc<Cell<usize>>,
    runs: Cell<usize>,
}

impl Backend {
    fn new(api: &Rc<FakeDaemonApi>, own: &str) -> Rc<Self> {
        let backend = Rc::new(Self { api: Rc::downgrade(api), own: own.into(), store: RefCell::default(), ids: Rc::default(), runs: Cell::new(0) });
        api.on(DaemonMethod::Post, "/api/workflows/validate", answer(200, json!({ "problems": [] })));
        let creating = backend.clone();
        api.on_fn(DaemonMethod::Post, "/api/workflows", move |call| {
            let created = create_workflow_from_request(call.body.as_ref().unwrap(), &creating.env())?;
            let id = format!("wf-{}", creating.store.borrow().len() + 1);
            let workflow = creating.save(Workflow { id, ..created });
            Ok(answer(201, served(&workflow)))
        });
        api.on(DaemonMethod::Get, "/api/workflows/*", not_found());
        // The reference index, as the workflow store keeps it (callers and prompt uses).
        let referencing = backend.clone();
        serve_workflow_references(api, move || referencing.workflows(), ServeWorkflowReferencesOptions::default());
        backend
    }
    fn api(&self) -> Rc<FakeDaemonApi> {
        self.api.upgrade().unwrap()
    }
    fn env(&self) -> PatchEnvironment {
        let ids = self.ids.clone();
        let mint = move || {
            ids.set(ids.get() + 1);
            format!("n{}", ids.get())
        };
        PatchEnvironment::at(mint, Date::parse("2026-10-15T00:00:00Z"))
    }
    fn save(&self, workflow: Workflow) -> Rc<Workflow> {
        let workflow = Rc::new(workflow);
        self.store.borrow_mut().insert(workflow.id.clone(), workflow.clone());
        workflow
    }
    fn get(&self, id: &str) -> Option<Rc<Workflow>> {
        self.store.borrow().get(id).cloned()
    }
    fn workflows(&self) -> Vec<Rc<Workflow>> {
        self.store.borrow().values().cloned().collect()
    }
    fn index(&self) -> WorkflowReferenceIndex {
        let index = WorkflowReferenceIndex::new();
        index.rebuild(ReferenceIndexSource { workflows: &self.workflows(), unreadable: &[], unavailable: None });
        index
    }
    /// The daemon's `expectCallers` precondition (409 CALLERS_CHANGED).
    fn callers_changed(&self, id: &str, expected: Option<Vec<String>>) -> Option<DaemonResponse> {
        let expected = callers_key(&expected?);
        let callers = self.index().callers(id).callers.unwrap();
        let now = callers_key(&callers.iter().map(|caller| caller.workflow_id.as_str()).collect::<Vec<_>>());
        (now != expected).then(|| refusal(409, "CALLERS_CHANGED", "Callers changed"))
    }
    /// As the engine does: the sub-workflows are frozen as the run starts (their revisions on the wire).
    fn freeze(&self, id: &str, frozen: &mut Map<String, Value>) {
        let Some(workflow) = self.get(id) else { return };
        let workflow = json::to_value(&*workflow);
        for node in workflow["nodes"].as_array().unwrap().iter().filter(|node| node["type"] == "workflow") {
            let Some(child) = self.get(node["config"]["workflowId"].as_str().unwrap()) else { continue };
            if !frozen.contains_key(&child.id) {
                frozen.insert(child.id.clone(), json!(child.revision));
                self.freeze(&child.id, frozen);
            }
        }
    }
    fn patch(&self, id: &str, body: &Value) -> rt::Result<DaemonResponse> {
        let current = self.get(id).unwrap();
        if body["revision"] != json!(current.revision) {
            return Ok(refusal(409, "REVISION_CONFLICT", "Stale"));
        }
        if let Some(changed) = self.callers_changed(id, body.get("expectCallers").map(|expected| json::from_value(expected.clone()).unwrap())) {
            return Ok(changed);
        }
        let patched = apply_workflow_patch(&current, &body["ops"], &self.env())?;
        let next = self.save(Workflow { id: id.into(), revision: current.revision + 1, ..patched });
        Ok(answer(200, served(&next)))
    }
    fn run(&self, id: &str) -> DaemonResponse {
        self.runs.set(self.runs.get() + 1);
        let run_id = format!("run-{}", self.runs.get());
        let mut frozen = Map::new();
        self.freeze(id, &mut frozen);
        let mut run = json!({
            "id": run_id, "workflowId": id, "workflowName": "x", "status": "running", "trigger": { "kind": "manual" }, "test": false,
            "queuedAt": "2026-10-15T00:00:00Z", "definition": json::to_value(&*self.get(id).unwrap()), "blocks": {}, "takenEdges": [], "deadEdges": [],
            "triggerPayload": null
        });
        if !frozen.is_empty() {
            run["subWorkflowRevisions"] = Value::Object(frozen);
        }
        self.api().on(DaemonMethod::Get, &format!("/api/workflow-runs/{run_id}"), answer(200, json!({ "run": run })));
        answer(200, json!({ "runId": run_id }))
    }
    fn delete(&self, id: &str, expected: Option<&String>) -> DaemonResponse {
        let expected = expected.map(|ids| ids.split(',').filter(|id| !id.is_empty()).map(str::to_owned).collect());
        if let Some(changed) = self.callers_changed(id, expected) {
            return changed;
        }
        let deleted = self.store.borrow_mut().shift_remove(id).is_some();
        if deleted { answer(200, json!({ "ok": true })) } else { not_found() }
    }
    fn serve(self: &Rc<Self>, id: &str) {
        let (api, path) = (self.api(), format!("/api/workflows/{id}"));
        let (this, own) = (self.clone(), id.to_owned());
        api.on_fn(DaemonMethod::Get, &path, move |_| Ok(this.get(&own).map_or_else(not_found, |workflow| answer(200, served(&workflow)))));
        let (this, own) = (self.clone(), id.to_owned());
        api.on_fn(DaemonMethod::Post, &format!("{path}/patch"), move |call| this.patch(&own, call.body.as_ref().unwrap()));
        let (this, own) = (self.clone(), id.to_owned());
        api.on_fn(DaemonMethod::Post, &format!("{path}/run"), move |_| Ok(this.run(&own)));
        let (this, own) = (self.clone(), id.to_owned());
        api.on_fn(DaemonMethod::Delete, &path, move |call| Ok(this.delete(&own, call.query.as_ref().and_then(|query| query.get("expectCallers")))));
    }
    /// A workflow the USER made (not through this chat).
    fn seed(self: &Rc<Self>, name: &str) -> Rc<Workflow> {
        let request =
            json!({ "name": name, "project": { "kind": "existing", "projectPath": self.own }, "nodes": [{ "type": "trigger.manual", "name": "Go" }] });
        let created = create_workflow_from_request(&request, &self.env()).unwrap();
        let workflow = self.save(Workflow { id: format!("wf-user-{name}"), ..created });
        self.serve(&workflow.id);
        workflow
    }
}

struct Rig {
    _root: TempDir,
    _appdir: TempDir,
    own: String,
    other: String,
    api: Rc<FakeDaemonApi>,
    backend: Rc<Backend>,
    runtime: Rc<AgentToolsRuntime>,
    disconnect: Box<dyn Fn()>,
    /// Each opened card's id nobody waited for, in order.
    opened: Rc<RefCell<VecDeque<String>>>,
    waiters: Rc<RefCell<VecDeque<Deferred<String>>>>,
}

/// A call's result and the card it opened, as the wire has it.
struct Carded {
    result: CallToolResult,
    card: Value,
}

async fn rig() -> Rig {
    let (root, appdir) = (temp_dir("umcp-wf-grants-"), temp_dir("umcp-wf-grants-appdir-"));
    let real_root = fs::realpath(root.path()).await.unwrap();
    let ws = format!("{real_root}/w");
    let (own, other) = (format!("{ws}/acme/api"), format!("{ws}/beta/app"));
    for dir in [&own, &other] {
        fs::mkdir(dir, MkdirOptions::RECURSIVE).await.unwrap();
    }
    let mut thread = snapshot();
    thread.head = head();
    thread.head.id = "me".into();
    thread.head.runtime_mode = RuntimeMode::FullAccess;
    let body = json!({ "kind": "snapshot", "thread": json::to_value(&thread) });
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, &agent_chat_routes::thread("me"), answer(200, body));
    api.fs_root.replace(real_root);
    api.workspaces_dir.replace(ws);
    let backend = Backend::new(&api, &own);
    let opened: Rc<RefCell<VecDeque<String>>> = Rc::default();
    let waiters: Rc<RefCell<VecDeque<Deferred<String>>>> = Rc::default();
    let (publishing, waiting, project, serving) = (opened.clone(), waiters.clone(), own.clone(), api.clone());
    let runtime = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: appdir.path().into(),
        publish: Rc::new(move |_, event_type, payload| {
            let Some(id) = payload.pointer("/opened/approvalId").and_then(Value::as_str).filter(|_| event_type == TOOL_APPROVAL_EVENT_TYPE) else {
                return;
            };
            let waiter = waiting.borrow_mut().pop_front();
            match waiter {
                Some(waiter) => drop(waiter.resolve(id.to_owned())),
                None => publishing.borrow_mut().push_back(id.to_owned()),
            }
        }),
        on_approvals_changed: Rc::new(|_| {}),
        tab: Rc::new(move |id| (id == "me").then(|| AgentToolsTab { project_path: project.clone(), ..Default::default() })),
        agent_of: Rc::new(|id| (id == "me").then(|| "claude".to_owned())),
        api: Rc::new(move || Some(serving.clone())),
        project_exists: None,
        logger: Some(rt::console::silent()),
        timeout_ms: None,
    });
    runtime.load().await;
    let disconnect = connect_executor(&runtime, &executor_ports());
    Rig { _root: root, _appdir: appdir, own, other, api, backend, runtime, disconnect, opened, waiters }
}

impl Drop for Rig {
    fn drop(&mut self) {
        (self.disconnect)();
    }
}

impl Rig {
    fn next_card(&self) -> Promise<String> {
        if let Some(id) = self.opened.borrow_mut().pop_front() {
            return Promise::resolved(id);
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    }
    fn caller(&self) -> ThreadCaller {
        ThreadCaller {
            thread_id: "me".into(),
            title: "Automate".into(),
            project_path: self.own.clone(),
            workspace: "acme".into(),
            cwd: self.own.clone(),
            box_paths: None,
            project_box_id: None,
            agent_id: AgentAdapterId::Claude,
            call_id: "c".into(),
            runtime_mode: RuntimeMode::FullAccess,
            planning: false,
            workflow_owned: false,
            exchange: None,
            delivered: None,
        }
    }
    /// The REAL catalog lookup; the ports are the ones `connect_executor` set.
    fn call(&self, name: &str, args: Value, who: ThreadCaller) -> Promise<CallToolResult> {
        let env = CallEnv { caller: ToolCaller::Thread(who), api: self.api.clone(), signal: AbortSignal::never(), principal: None };
        let call = ToolCall::new(name, args);
        rt::spawn(async move { execute_tool_call(&ExecutorDeps::default(), call, env).await })
    }
    /// Call, answer the card it opens with `decision`, and return the result and the card.
    async fn carded(&self, name: &str, args: Value, decision: Value) -> Carded {
        self.carded_as(name, args, decision, self.caller()).await
    }
    async fn carded_as(&self, name: &str, args: Value, decision: Value, who: ThreadCaller) -> Carded {
        let pending = self.call(name, args, who);
        let id = self.next_card().await;
        let card = self.runtime.approvals.list("me").into_iter().find(|card| card.approval_id == id).unwrap();
        self.runtime.approvals.answer("me", &id, &decision).await.expect("the answer is taken");
        Carded { result: pending.await, card: json::to_value(&card) }
    }
    /// A call that must open NO card: one that does is denied at once (so the test fails instead of waiting).
    async fn uncarded(&self, name: &str, args: Value) -> CallToolResult {
        let (watcher, carded) = (Deferred::<String>::new(), Rc::new(Cell::new(false)));
        let (opened, seen, runtime) = (watcher.promise(), carded.clone(), self.runtime.clone());
        rt::spawn(async move {
            let id = opened.await;
            seen.set(true);
            drop(runtime.approvals.answer("me", &id, &json!({ "decision": "deny" })).await);
        })
        .detach();
        self.waiters.borrow_mut().push_back(watcher);
        let result = self.call(name, args, self.caller()).await;
        // The watcher was the only waiter; it is still there when no card took it.
        self.waiters.borrow_mut().clear();
        assert!(!carded.get(), "{name} opened a card");
        result
    }
    /// The workflows of each grant this chat holds.
    fn granted(&self) -> Vec<Vec<String>> {
        let tools = self.runtime.tools.snapshot();
        let own = tools.grants.iter().filter(|grant| grant.family == "workflows" && grant.thread_id.as_deref() == Some("me"));
        own.map(|grant| grant.workflow_ids.clone().unwrap_or_default()).collect()
    }
    /// The workflow `fixer` creates under a new chat grant, its routes served.
    async fn create_granted(&self) -> String {
        let created = ok(&self.carded("create_workflow", fixer("Fixer"), approve_in_chat()).await.result);
        let id = created["workflowId"].as_str().unwrap().to_owned();
        self.backend.serve(&id);
        id
    }
}

#[track_caller]
fn ok(result: &CallToolResult) -> Value {
    let body = Value::Object(result.structured_content.clone().unwrap_or_default());
    assert_eq!(result.is_error, None, "{body}");
    body
}
fn code_of(result: &CallToolResult) -> &str {
    result.structured_content.as_ref().and_then(|body| body.get("code")).and_then(Value::as_str).unwrap_or_default()
}
fn approve() -> Value {
    json!({ "decision": "approve" })
}
fn approve_in_chat() -> Value {
    json!({ "decision": "approve", "grant": "chat" })
}
fn deny() -> Value {
    json!({ "decision": "deny" })
}
fn sections(card: &Value) -> &Vec<Value> {
    card["sections"].as_array().unwrap()
}
fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of[key].as_str().unwrap_or_default()
}

fn fixer(name: &str) -> Value {
    json!({
        "name": name,
        "project": { "kind": "existing", "project": "acme/api" },
        "nodes": [{ "type": "trigger.manual", "name": "Go" }, { "type": "code", "name": "Fix", "config": { "source": "export default () => 1" } }],
        "edges": [{ "source": "Go", "target": "Fix" }]
    })
}

/// create → run → fix → run → delete under ONE chat grant: the approved create makes the grant and joins it; nothing else cards
#[rt::test]
async fn one_chat_grant_covers_the_whole_life() {
    let r = rig().await;
    let Carded { result, card } = r.carded("create_workflow", fixer("Fixer"), approve_in_chat()).await;
    assert_eq!(card["grantOptions"], json!(["chat"]));
    let created = ok(&result);
    let id = text(&created, "workflowId").to_owned();
    r.backend.serve(&id);
    assert_eq!(r.granted(), [[id.clone()]], "the new workflow joined the grant its card made");

    let run = ok(&r.uncarded("run_workflow", json!({ "workflowId": id, "revision": 0 })).await);
    assert_eq!(run["status"], "started");
    let watched = ok(&r.uncarded("get_workflow_runs", json!({ "runId": run["runId"] })).await);
    assert_eq!(watched["run"]["status"], "running");
    let fix = json!([{ "op": "update_node", "node": "Fix", "set": { "config": { "source": "export default () => 2" } } }]);
    let fixed = ok(&r.uncarded("update_workflow", json!({ "workflowId": id, "revision": 0, "ops": fix })).await);
    assert_eq!(fixed["revision"], 1);
    ok(&r.uncarded("run_workflow", json!({ "workflowId": id, "revision": 1 })).await);
    let enable = json!([{ "op": "set_enabled", "enabled": true }]);
    ok(&r.uncarded("update_workflow", json!({ "workflowId": id, "revision": 1, "ops": enable })).await);
    // The result carries the row's toolApproval reference: allowed by the chat grant.
    let mut deleted = ok(&r.uncarded("delete_workflow", json!({ "workflowId": id, "confirm": true })).await);
    let reference = deleted.as_object_mut().unwrap().shift_remove("toolApproval").unwrap();
    assert_eq!(deleted, json!({ "deleted": true, "workflowId": id }));
    assert_eq!((text(&reference, "outcome"), text(&reference, "grantScope")), ("granted", "chat"));
    assert_eq!(r.opened.borrow().len(), 0, "no further card was opened");
    assert_eq!(r.runtime.approvals.list("me").len(), 0);
    assert_eq!(r.backend.runs.get(), 2);
}

/// a second create joins the chat's grant only through the card that says so; approve-once of another workflow's run never widens the grant
#[rt::test]
async fn a_second_create_joins_through_its_card() {
    let r = rig().await;
    let first = r.create_granted().await;
    // The second create's card carries the join notice; a plain approval joins it.
    let second = r.carded("create_workflow", fixer("Second"), approve()).await;
    let warns = |section: &Value| section["kind"] == "warning" && re!("grant", "i").test(text(section, "text"));
    assert!(sections(&second.card).iter().any(warns), "the card warns that the workflow joins the grant");
    let second_id = text(&ok(&second.result), "workflowId").to_owned();
    r.backend.serve(&second_id);
    assert_eq!(r.granted()[0], [first.clone(), second_id.clone()]);
    ok(&r.uncarded("run_workflow", json!({ "workflowId": second_id, "revision": 0 })).await);
    assert_eq!(r.opened.borrow().len(), 0);

    // A workflow the user made: every run cards, and approving once joins nothing.
    let theirs = r.backend.seed("Theirs");
    let run = json!({ "workflowId": theirs.id, "revision": theirs.revision });
    let once = r.carded("run_workflow", run.clone(), approve()).await;
    ok(&once.result);
    assert_eq!(once.card["grantOptions"], json!(["chat"]));
    assert_eq!(r.granted()[0], [first, second_id], "approve-once never widens the grant");
    let denied = r.carded("run_workflow", run.clone(), json!({ "decision": "deny", "reason": "not that one" })).await;
    assert_eq!(code_of(&denied.result), "APPROVAL_DENIED");
    // Explicitly granted on its card: covered from then on.
    ok(&r.carded("run_workflow", run.clone(), approve_in_chat()).await.result);
    assert!(r.granted()[0].contains(&theirs.id));
    ok(&r.uncarded("run_workflow", run).await);
    assert_eq!(r.opened.borrow().len(), 0);
}

/// the grant never covers a change whose union leaves the caller's project, a caller below Full access, or a workflow secret
#[rt::test]
async fn what_the_grant_never_covers() {
    let r = rig().await;
    let id = r.create_granted().await;
    // Moving a block into another workspace's project: a card, offering no grant.
    let ops = json!([{ "op": "update_node", "node": "Fix", "set": { "projectOverride": "beta/app" } }]);
    let away = r.carded("update_workflow", json!({ "workflowId": id, "revision": 0, "ops": ops }), deny()).await;
    assert_eq!(away.card["grantOptions"], json!([]));
    let projects: Vec<&str> = away.card["scope"]["projects"].as_array().unwrap().iter().map(|project| text(project, "path")).collect();
    assert_eq!(projects, [&r.own, &r.other]);
    assert_eq!(code_of(&away.result), "APPROVAL_DENIED");
    // Below Full access the grant is not honoured: the run cards.
    let who = ThreadCaller { runtime_mode: RuntimeMode::Auto, ..r.caller() };
    let auto = r.carded_as("run_workflow", json!({ "workflowId": id, "revision": 0 }), approve(), who).await;
    assert_eq!(auto.card["grantOptions"], json!([]));
    // A workflow secret: always a card, never a grant option.
    let typed = json!({ "decision": "approve", "secrets": { "value": "typed-by-user" } });
    let secret = r.carded("set_workflow_secret", json!({ "name": "TOKEN", "workflowId": id }), typed).await;
    assert_eq!(secret.card["grantOptions"], json!([]));
    assert_eq!(secret.card["secretFields"], json!([{ "key": "value", "label": "Value of TOKEN" }]));
}

/// no escape through sub-workflows: wiring the user's (disabled) workflow into a granted one, and running it, both card until that workflow is granted
/// too
#[rt::test]
async fn no_escape_through_sub_workflows() {
    let r = rig().await;
    let id = r.create_granted().await;
    let theirs = r.backend.seed("Theirs");
    assert!(!theirs.enabled);
    // The edit that wires it in: a card (the grant covers the parent, not the child), its note naming the disabled child.
    let ops = json!([
        { "op": "add_node", "node": { "type": "workflow", "name": "Call", "config": { "workflowId": theirs.id } } },
        { "op": "connect", "source": "Fix", "target": "Call" }
    ]);
    let wire = r.carded("update_workflow", json!({ "workflowId": id, "revision": 0, "ops": ops }), approve()).await;
    ok(&wire.result);
    let note = re!(r#""Theirs" .* It is disabled — runs only when another workflow calls it or you run it manually"#);
    let named = |section: &Value| section["kind"] == "text" && section["title"] == "Sub-workflow" && note.test(text(section, "text"));
    assert!(sections(&wire.card).iter().any(named), "{}", wire.card);
    assert_eq!(r.granted()[0], [id.clone()], "approve-once did not widen the grant");
    // Running the parent now runs the user's workflow: a card every time.
    let args = json!({ "workflowId": id, "revision": 1 });
    let run = r.carded("run_workflow", args.clone(), deny()).await;
    assert_eq!(code_of(&run.result), "APPROVAL_DENIED");
    // Approving once covers nothing more.
    ok(&r.carded("run_workflow", args.clone(), approve()).await.result);
    assert_eq!(r.granted()[0], [id.clone()]);
    // A grant chosen on that card names the child (with its revision) and covers it too: from then on, no card.
    let granted = r.carded("run_workflow", args.clone(), approve_in_chat()).await;
    ok(&granted.result);
    let covers = |section: &&Value| section["kind"] == "fields" && text(section, "title").contains("a chat grant chosen here covers them too");
    let named = sections(&granted.card).iter().find(covers).unwrap();
    let rows: Vec<(&str, &str)> = named["rows"].as_array().unwrap().iter().map(|row| (text(row, "label"), text(row, "value"))).collect();
    let (label, value) = (format!("Theirs ({})", theirs.id), format!("revision {}, disabled", theirs.revision));
    assert_eq!(rows, [(label.as_str(), value.as_str())]);
    assert_eq!(r.granted()[0], [id, theirs.id.clone()]);
    ok(&r.uncarded("run_workflow", args).await);
}

/// race: a workflow outside the grant that starts running this one between the grant's check and the write — PREVIEW_STALE, nothing saved or deleted
#[rt::test]
async fn a_caller_that_appears_in_between() {
    let r = rig().await;
    let id = r.create_granted().await;
    // The next read of its callers answers (none), and right after it the user saves a workflow that runs it.
    let raced = Rc::new(Cell::new(false));
    let (racing, backend, target) = (raced.clone(), r.backend.clone(), id.clone());
    r.api.on_fn(DaemonMethod::Get, &format!("/api/workflow-references/workflows/{id}"), move |_| {
        let built = backend.index();
        let answered = built.callers(&target);
        let callers = json::to_value(&answered.callers);
        let body = json!({ "version": answered.version, "workflowId": target, "calls": built.calls(&target), "callers": callers });
        if !racing.replace(true) {
            let mut theirs = json::to_value(&*backend.seed("Theirs"));
            let call = json!({ "id": "call", "name": "Call", "type": "workflow", "position": { "x": 0, "y": 0 }, "config": { "workflowId": target } });
            theirs["nodes"].as_array_mut().unwrap().push(call);
            backend.save(json::from_value(theirs).unwrap());
        }
        Ok(answer(200, body))
    });
    let rename = json!({ "workflowId": id, "revision": 0, "ops": [{ "op": "set_name", "name": "Renamed" }] });
    let edit = r.uncarded("update_workflow", rename.clone()).await;
    assert_eq!(code_of(&edit), "PREVIEW_STALE", "{:?}", edit.structured_content);
    let stored = r.backend.get(&id).unwrap();
    assert_eq!((stored.name.as_str(), stored.revision), ("Fixer", 0), "nothing saved");
    // Now the caller is known: the edit cards (a caller outside the grant), as the reverse rule says.
    let carded = r.carded("update_workflow", rename, deny()).await;
    assert!(json::stringify(&carded.card).contains("Workflows that run it as a sub-workflow"));
    // The same race on a delete.
    raced.set(false);
    r.backend.store.borrow_mut().retain(|_, workflow| workflow.name != "Theirs");
    let deleted = r.uncarded("delete_workflow", json!({ "workflowId": id, "confirm": true })).await;
    assert_eq!(code_of(&deleted), "PREVIEW_STALE", "{:?}", deleted.structured_content);
    assert!(r.backend.get(&id).is_some(), "nothing deleted");
}
