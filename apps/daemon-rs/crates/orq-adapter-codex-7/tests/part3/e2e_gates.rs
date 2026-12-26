//! Port of apps/daemon/src/workflows/e2e-gates.test.ts
//!
//! Gates over the REAL workflow routes and runtime: who started a run comes from the request's principal, never the body; the gate list and decide
//! routes; `decide_workflow_gate` through THE MCP executor, where only the assigned chat decides and every other chat is refused.
use crate::assert_match;
use crate::support::*;
use async_trait::async_trait;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{EventMessage, HtmlRenderReference};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, AgentPrincipal, agent_chat_command_path};
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_6::mcp::daemon_api::{
    DaemonApi, DaemonEventListener, DaemonMethod, DaemonOutcome, DaemonRequestOptions, DaemonResponse, HtmlPreview, HtmlPreviewRequest,
    HtmlRenderPublishRequest, InjectDaemonApi, UploadAttachmentMeta, UploadAttachmentResponse,
};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use rt::Result;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::stream::Readable;

/// The engine's client: the chat routes are the fake's, everything else the real app's.
struct EngineApi {
    chats: Rc<FakeDaemonApi>,
    inject: Rc<InjectDaemonApi>,
}
#[async_trait(?Send)]
impl DaemonApi for EngineApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> Result<DaemonResponse> {
        if path.starts_with("/api/sessions") { self.chats.request(method, path, opts).await } else { self.inject.request(method, path, opts).await }
    }
    async fn upload_attachment(&self, session_id: &str, meta: UploadAttachmentMeta, bytes: Readable) -> Result<UploadAttachmentResponse> {
        self.inject.upload_attachment(session_id, meta, bytes).await
    }
    fn subscribe(&self, listener: DaemonEventListener) -> Subscription {
        self.inject.subscribe(listener)
    }
    async fn publish_html_render(&self, request: HtmlRenderPublishRequest) -> Result<DaemonOutcome<HtmlRenderReference>> {
        self.inject.publish_html_render(request).await
    }
    async fn preview_html_render(&self, request: HtmlPreviewRequest) -> Result<DaemonOutcome<HtmlPreview>> {
        self.inject.preview_html_render(request).await
    }
    fn fs_root(&self) -> String {
        self.inject.fs_root()
    }
    fn workspaces_dir(&self) -> String {
        self.inject.workspaces_dir()
    }
}

struct Daemon {
    dir: TempAppdir,
    h: Rc<Booted>,
    project_path: String,
    beta: String,
    /// The bodies of the turns sent to the chat `lead`.
    turns: Rc<RefCell<Vec<Value>>>,
}
impl Daemon {
    async fn new() -> Self {
        let dir = temp_appdir(&["acme/api", "beta/app"]).await.unwrap();
        let project_path = join(&[&dir.workspaces_dir, "acme", "api"]);
        let beta = join(&[&dir.workspaces_dir, "beta", "app"]);
        let turns: Rc<RefCell<Vec<Value>>> = Rc::default();
        let chats = FakeDaemonApi::new();
        let mut lead = rt::json::to_value(&chat_summary());
        rt::json::spread(lead.as_object_mut().unwrap(), &json!({ "id": "lead", "title": "Lead", "projectPath": beta }));
        chats.on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json!([lead]) });
        let sent = turns.clone();
        chats.on_fn(DaemonMethod::Post, &agent_chat_command_path("lead", AgentChatCommandName::Turn), move |call| {
            sent.borrow_mut().push(call.body.clone().unwrap());
            Ok(DaemonResponse { status: 200, body: json!({ "seq": 1 }) })
        });
        let engine_api = move |inject| Rc::new(EngineApi { chats, inject }) as Rc<dyn DaemonApi>;
        let h = boot(&dir.root, BootOptions { engine_api: Some(Box::new(engine_api)), ..Default::default() }).await.unwrap();
        Self { dir, h, project_path, beta, turns }
    }
    async fn close(self) {
        self.h.close().await.unwrap();
        self.dir.cleanup().await.unwrap();
    }
    fn chat(&self, thread_id: &str) -> ThreadCaller {
        ThreadCaller {
            project_path: self.project_path.clone(),
            workspace: "acme".into(),
            cwd: self.project_path.clone(),
            call_id: format!("c-{thread_id}"),
            ..thread_caller(thread_id, thread_id, "approval-required")
        }
    }
    async fn tool(&self, caller: impl Into<ToolCaller>, name: &str, args: Value) -> CallToolResult {
        let env = CallEnv { caller: caller.into(), api: self.h.api.clone(), signal: AbortSignal::never(), principal: None };
        execute_tool_call(&ExecutorDeps { approvals: Some(None), ..Default::default() }, ToolCall::new(name, args), env).await
    }
    async fn create_gated(&self, name: &str) -> String {
        let created = create(&self.h, json!({
            "name": name,
            "project": { "kind": "existing", "projectPath": self.project_path },
            "settings": { "overlap": "parallel", "maxConcurrent": 4 },
            "nodes": [
                { "id": "t", "name": "Start", "type": "trigger.manual" },
                { "id": "g", "name": "Approve", "type": "gate", "config": { "question": "Ship it?", "decider": { "kind": "launcher", "maxMinutes": 30 } } },
            ],
            "edges": [{ "source": "t", "target": "g" }],
        }))
        .await;
        let problems = created["problems"].as_array().unwrap();
        assert!(!problems.iter().any(|problem| problem["severity"] == "error"), "{problems:?}");
        string(&created["workflow"]["id"])
    }
    /// Waits for the bus event that carries a gate of `run_id` (every event is kept: no race with a late subscribe).
    async fn gate_opened(&self, run_id: &str) {
        let run_id = run_id.to_owned();
        let opened = move |event: &EventMessage| {
            event.r#type == "workflowRun.updated"
                && event.payload.get("gates").and_then(Value::as_array).is_some_and(|gates| gates.iter().any(|gate| gate["runId"] == run_id.as_str()))
        };
        self.h.wait_event_since(opened, 60_000, 0).await.unwrap();
    }
    async fn finished(&self, run_id: &str) {
        self.h.wait_event_since(run_finished(run_id), 60_000, 0).await.unwrap();
    }
}
fn is_error(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
}
fn answer(result: &CallToolResult) -> Value {
    rt::json::to_value(&result.structured_content)
}

/// "startedBy is the principal's: a body field never names the launcher; the gate list and decide routes answer"
#[rt::test]
async fn started_by_is_the_principals_and_the_gate_routes_answer() {
    let daemon = Daemon::new().await;
    let h = &daemon.h;
    let workflow_id = daemon.create_gated("Gated").await;
    // The person (no principal) cannot pose as a chat.
    let forged = start_run(h, &workflow_id, json!({ "startedBy": { "kind": "thread", "sessionId": "lead" } })).await;
    daemon.gate_opened(&forged).await;
    let forged_run = get_run(h, &forged).await;
    assert_eq!(forged_run["startedBy"], json!({ "kind": "human" }));
    let forged_gate = first_gate(&forged_run).unwrap();
    assert_eq!(forged_gate["phase"], "person", "no chat started it: the person decides");
    let forged_gate = string(&forged_gate["gateId"]);

    // A chat's run (its in-process principal) asks that chat.
    let options = DaemonRequestOptions {
        body: Some(json!({})),
        principal: Some(AgentPrincipal { thread_id: "lead".into(), ..Default::default() }.into()),
        ..Default::default()
    };
    let res = h.api.request(DaemonMethod::Post, &format!("/api/workflows/{workflow_id}/run"), options).await.unwrap();
    assert_eq!(res.status, 200, "{}", res.body);
    let run_id = string(&res.body["runId"]);
    daemon.gate_opened(&run_id).await;
    let run = get_run(h, &run_id).await;
    assert_eq!(run["startedBy"], json!({ "kind": "thread", "sessionId": "lead" }));
    let gate = first_gate(&run).unwrap();
    assert_eq!(gate["phase"], "agent");
    assert_eq!(gate["decider"]["sessionId"], "lead");
    let gate_id = string(&gate["gateId"]);

    let listed = get(h, "/api/workflow-gates").await.body;
    let is_ours = |row: &Value| row["gateId"] == gate_id.as_str() && row["workflowName"] == "Gated" && row["projectPath"] == daemon.project_path.as_str();
    assert!(listed["gates"].as_array().unwrap().iter().any(is_ours), "{listed}");
    let filtered = get(h, &format!("/api/workflow-gates?projectPath={}", rt::uri::encode_uri_component(&daemon.beta))).await.body;
    assert_eq!(filtered["gates"], json!([]));

    // The person may decide the forged run's gate through the route (no principal = the person).
    let decide = |run_id: &str, gate_id: &str| format!("/api/workflow-runs/{run_id}/gates/{gate_id}/decide");
    let personal = post(h, &decide(&forged, &forged_gate), json!({ "choice": "approve" })).await;
    assert_eq!(personal.status, 200, "{}", personal.body);
    assert_eq!(personal.body["decision"]["decidedBy"]["kind"], "human");
    let again = post(h, &decide(&forged, &forged_gate), json!({ "choice": "reject" })).await;
    assert_eq!(again.body["alreadyDecided"], true);
    let bad = post(h, &decide(&run_id, &gate_id), json!({ "choice": 3 })).await;
    assert_eq!(bad.status, 400);
    let missing = post(h, &decide(&run_id, "nope"), json!({ "choice": "approve" })).await;
    assert_eq!(missing.body["error"]["code"], "GATE_NOT_FOUND");

    // decide_workflow_gate through the MCP executor: another chat is refused (no card) …
    let verdict = |choice: &str, comment: &str| json!({ "runId": run_id, "gateId": gate_id, "choice": choice, "comment": comment });
    let intruder = daemon.tool(daemon.chat("intruder"), "decide_workflow_gate", verdict("approve", "mine now")).await;
    assert!(is_error(&intruder));
    let refusal = answer(&intruder);
    assert_eq!(refusal["code"], "GATE_NOT_DECIDER");
    assert_match!(refusal["message"], r"^This chat is not assigned to decide this gate\.");
    assert!(!rt::re!("Lead").test(refusal["message"].as_str().unwrap()), "never another chat's title");
    // … a planning launcher gets the planning refusal …
    let planning = daemon.tool(ThreadCaller { planning: true, ..daemon.chat("lead") }, "decide_workflow_gate", verdict("approve", "ok")).await;
    let planning = answer(&planning);
    assert_eq!(planning["code"], "PERMISSION_DENIED");
    assert_match!(planning["message"], "planning");
    // … and the launcher decides from another project, workflow-owned and approval-required alike: no card.
    let elsewhere = ThreadCaller {
        project_path: daemon.beta.clone(),
        workspace: "beta".into(),
        cwd: daemon.beta.clone(),
        workflow_owned: true,
        ..daemon.chat("lead")
    };
    let args = json!({ "runId": run_id, "nodeName": "Approve", "choice": "approve", "comment": "tests pass" });
    let own = daemon.tool(elsewhere, "decide_workflow_gate", args).await;
    let result = answer(&own);
    assert!(!is_error(&own), "{result}");
    assert_eq!(result["decided"], true);
    assert_match!(result["next"], "End your turn");
    daemon.finished(&run_id).await;
    let ended = get_run(h, &run_id).await;
    assert_eq!(ended["status"], "succeeded");
    assert_eq!(first_gate(&ended).unwrap()["decision"]["decidedBy"]["kind"], "launcher");
    assert_eq!(daemon.turns.borrow().len(), 1, "the launcher got one queued message");
    let repeat = daemon.tool(daemon.chat("lead"), "decide_workflow_gate", verdict("reject", "changed my mind")).await;
    assert_eq!(answer(&repeat)["alreadyDecided"], true);
    daemon.close().await;
}

/// "list_workflow_gates and an external decide_workflow_gate decide as the person"
#[rt::test]
async fn an_external_decide_workflow_gate_decides_as_the_person() {
    let daemon = Daemon::new().await;
    let workflow_id = daemon.create_gated("Listed").await;
    let run_id = start_run(&daemon.h, &workflow_id, json!({})).await;
    daemon.gate_opened(&run_id).await;
    let listed = answer(&daemon.tool(ToolCaller::External, "list_workflow_gates", json!({ "project": "acme/api" })).await);
    let gates: Vec<_> = listed["gates"].as_array().unwrap().iter().filter(|gate| gate["runId"] == run_id.as_str()).collect();
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0]["question"], "Ship it?");
    let args = json!({ "runId": run_id, "gateId": gates[0]["gateId"], "choice": "reject" });
    let decided = daemon.tool(ToolCaller::External, "decide_workflow_gate", args).await;
    assert!(!is_error(&decided), "{}", answer(&decided));
    daemon.finished(&run_id).await;
    let ended = get_run(&daemon.h, &run_id).await;
    assert_eq!(first_gate(&ended).unwrap()["decision"]["decidedBy"]["kind"], "external");
    let runs = answer(&daemon.tool(ToolCaller::External, "get_workflow_runs", json!({ "runId": run_id })).await);
    assert_eq!(runs["gates"][0]["decision"]["choice"], "reject");
    daemon.close().await;
}
