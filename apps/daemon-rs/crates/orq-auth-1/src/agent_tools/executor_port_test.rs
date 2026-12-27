//! Port of apps/daemon/src/agent-tools/executor-port.test.ts: the production wiring of approvals (unified MCP design 2026-10-15 §3.3, §7, §9.3), end
//! to end. The catalog executor reaches the REAL `AgentToolsApprovalPort` through `connect_executor` (what the daemon calls), the card opens in the
//! real registry, a person answers it there, and the call runs, is refused, or is covered by the grant the answer made. Event-driven (the registry's
//! `opened` publish), no sleeps.
use super::approval_port::{AgentToolsRuntime, AgentToolsRuntimeDeps, AgentToolsTab, connect_executor, create_agent_tools_runtime};
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{AgentToolGrant, ApprovalFamily, ApprovalKind, GrantScope, ToolApprovalScope};
use orq_api_agent_chat_13::api_pkg::agent_chat::{TOOL_APPROVAL_EVENT_TYPE, ToolApprovalAnswerResponse, agent_chat_routes};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{head, snapshot};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call, executor_ports};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AdminFamily, AnyOrquesterTool, ApprovalCancelReason, ApprovalOutcome, ApprovalPort, ApprovalPreview, ApprovalRequest, Audience, CallApproval, CallApprovalOutcome,
    MUTATING, OrquesterTool, ScopeClaim, ScopeReads, ThreadCaller, Tier, ToolArgs, ToolCaller, ToolResultKind, ToolSpec, ToolsetId, define_tool,
};
use rt::abort::AbortSignal;
use rt::fs::{self, MkdirOptions};
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, json};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use zod::{ZodRawShape, z};

/// What the caller is after the card (§13's re-gate).
type Refresh = fn(ThreadCaller) -> ThreadCaller;

struct Rig {
    _root: TempDir,
    _appdir: TempDir,
    own: String,
    api: Rc<FakeDaemonApi>,
    runtime: Rc<AgentToolsRuntime>,
    disconnect: Box<dyn Fn()>,
    /// Each opened card's id not yet taken, in order.
    opened: Rc<RefCell<VecDeque<String>>>,
    waiters: Rc<RefCell<VecDeque<Deferred<String>>>>,
    /// The approval each run was called with.
    runs: Rc<RefCell<Vec<Option<CallApproval>>>>,
    tools: Rc<HashMap<String, AnyOrquesterTool>>,
    refresh: Rc<Cell<Refresh>>,
}

fn spec<A>(name: &str, title: &str, input: ZodRawShape, toolset: ToolsetId, tier: Tier) -> ToolSpec<A> {
    ToolSpec {
        name: name.into(),
        title: title.into(),
        description: "d".into(),
        input,
        audiences: vec![Audience::Chat],
        toolset,
        tier: tier.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    }
}

fn preview(title: &str, scope_label: &str, text: &str) -> ApprovalPreview {
    ApprovalPreview {
        title: title.into(),
        scope_label: scope_label.into(),
        sections: vec![json::from_value(json!({ "kind": "text", "text": text })).unwrap()],
        ..Default::default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunArgs {
    workflow_id: String,
}

fn object(value: Value) -> ToolArgs {
    value.as_object().unwrap().clone()
}

fn tools(own: &str, runs: &Rc<RefCell<Vec<Option<CallApproval>>>>) -> Vec<AnyOrquesterTool> {
    let claim = ScopeClaim { projects: vec![own.to_owned()], reads: ScopeReads::None, writes: true, ..Default::default() };
    let nowhere = ScopeClaim { projects: vec![], ..claim.clone() };
    let reading = ScopeClaim { writes: false, ..nowhere.clone() };
    let claiming = |claim: ScopeClaim| {
        move |_, _| {
            let claim = claim.clone();
            async move { Ok(claim) }
        }
    };
    let next_workflow = Rc::new(Cell::new(0));
    let desktop_runs = runs.clone();
    let create_runs = runs.clone();
    let run_runs = runs.clone();
    let run_claim = claim.clone();
    vec![
        define_tool(
            OrquesterTool::new(
                spec("control_desktop", "Open a desktop", ZodRawShape::new(), ToolsetId::Core, Tier::Admin),
                claiming(claim.clone()),
                move |_: ToolArgs, ctx| {
                    desktop_runs.borrow_mut().push(ctx.approval.clone());
                    async { Ok(object(json!({ "opened": true }))) }
                },
            )
            .with_admin_family(AdminFamily::Desktops)
            .with_approval(|_, _| async { Ok(preview("Claude wants to open a desktop", "Project acme/api", "xterm")) }),
        ),
        define_tool(
            OrquesterTool::new(
                spec("create_workflow", "Create a workflow", ZodRawShape::new(), ToolsetId::Core, Tier::Admin),
                claiming(claim),
                move |_: ToolArgs, ctx| {
                    create_runs.borrow_mut().push(ctx.approval.clone());
                    next_workflow.set(next_workflow.get() + 1);
                    let id = format!("wf_{}", next_workflow.get());
                    async move { Ok(object(json!({ "workflowId": id }))) }
                },
            )
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(|_, _| async { Ok(preview("Create a workflow", "acme/api", "nightly")) }),
        ),
        define_tool(
            OrquesterTool::new(
                spec("run_workflow", "Run a workflow", z::shape([("workflowId", z::string())]), ToolsetId::Core, Tier::Admin),
                move |_: RunArgs, _| {
                    let claim = run_claim.clone();
                    async move { Ok(claim) }
                },
                move |_, ctx| {
                    run_runs.borrow_mut().push(ctx.approval.clone());
                    async { Ok(object(json!({ "ran": true }))) }
                },
            )
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(|args, _| async move {
                Ok(ApprovalPreview {
                    child_workflow_ids: (args.workflow_id == "wf-parent").then(|| vec!["wf-child".into()]),
                    workflow_id: Some(args.workflow_id.clone()),
                    ..preview("Run a workflow", "acme/api", &args.workflow_id)
                })
            }),
        ),
        define_tool(OrquesterTool::new(
            spec("read_more", "Read more", ZodRawShape::new(), ToolsetId::Reads, Tier::Read),
            claiming(reading),
            |_: ToolArgs, _| async { Ok(object(json!({ "read": true }))) },
        )),
        define_tool(OrquesterTool::new(
            spec("add_todo", "Add a todo", ZodRawShape::new(), ToolsetId::Notes, Tier::Act),
            claiming(nowhere),
            |_: ToolArgs, _| async { Ok(object(json!({ "added": true }))) },
        )),
    ]
}

async fn rig() -> Rig {
    let root = temp_dir("umcp-exec-port-");
    let real_root = fs::realpath(root.path()).await.unwrap();
    let workspaces = format!("{real_root}/w");
    let own = format!("{workspaces}/acme/api");
    fs::mkdir(&own, MkdirOptions::RECURSIVE).await.unwrap();
    let appdir = temp_dir("umcp-exec-port-appdir-");
    let mut thread = snapshot();
    thread.head = head();
    thread.head.id = "me".into();
    let body = json!({ "kind": "snapshot", "thread": json::to_value(&thread) });
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, &agent_chat_routes::thread("me"), DaemonResponse { status: 200, body });
    api.fs_root.replace(real_root);
    api.workspaces_dir.replace(workspaces);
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
        clock: None,
        timeout_ms: None,
    });
    runtime.load().await;
    // What the daemon does: the executor's ports now point at this runtime.
    let disconnect = connect_executor(&runtime, &executor_ports());
    let runs: Rc<RefCell<Vec<Option<CallApproval>>>> = Rc::default();
    let tools = Rc::new(tools(&own, &runs).into_iter().map(|tool| (tool.name.clone(), tool)).collect());
    Rig { _root: root, _appdir: appdir, own, api, runtime, disconnect, opened, waiters, runs, tools, refresh: Rc::new(Cell::new(|who| who)) }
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
    fn call(&self, name: &str) -> Promise<CallToolResult> {
        self.call_with(name, json!({}))
    }
    /// The deps carry no ports: the executor reads the ones `connect_executor` set, as in production.
    fn call_with(&self, name: &str, arguments: Value) -> Promise<CallToolResult> {
        let caller = ThreadCaller {
            thread_id: "me".into(),
            title: "Implement auth".into(),
            project_path: self.own.clone(),
            workspace: "acme".into(),
            cwd: self.own.clone(),
            box_paths: None,
            project_box_id: None,
            agent_id: AgentAdapterId::Claude,
            call_id: "c".into(),
            runtime_mode: orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode::FullAccess,
            planning: false,
            workflow_owned: false,
            exchange: None,
            delivered: None,
        };
        let (tools, refresh) = (self.tools.clone(), self.refresh.clone());
        let deps = ExecutorDeps {
            lookup: Some(Rc::new(move |name, _| tools.get(name).cloned())),
            refresh_caller: Some(Rc::new(move |who| {
                let refresh = refresh.get();
                Box::pin(async move { Ok(refresh(who)) })
            })),
            ..Default::default()
        };
        let env = CallEnv { caller: ToolCaller::Thread(caller), api: self.api.clone(), signal: AbortSignal::never(), principal: None };
        let call = ToolCall::new(name, arguments);
        rt::spawn(async move { execute_tool_call(&deps, call, env).await })
    }
    async fn answer(&self, id: &str, body: Value) -> ToolApprovalAnswerResponse {
        self.runtime.approvals.answer("me", id, &body).await.expect("the answer is taken")
    }
    async fn answer_next(&self, body: Value) -> (String, ToolApprovalAnswerResponse) {
        let id = self.next_card().await;
        let response = self.answer(&id, body).await;
        (id, response)
    }
    fn pending(&self) -> usize {
        self.runtime.approvals.list("me").len()
    }
    fn grants(&self) -> Vec<AgentToolGrant> {
        self.runtime.tools.settings_view().grants
    }
    fn last_approval(&self) -> CallApproval {
        self.runs.borrow().last().cloned().flatten().expect("a run with an approval")
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        (self.disconnect)();
    }
}

fn structured(result: &CallToolResult) -> Value {
    result.structured_content.clone().map_or(Value::Null, Value::Object)
}
fn error_code(result: &CallToolResult) -> Value {
    structured(result)["code"].clone()
}
/// The tool row's `toolApproval` reference the executor attaches (spec §7.3).
fn reference(result: &CallToolResult) -> Value {
    structured(result)["toolApproval"].clone()
}
/// The result without its reference.
fn payload(result: &CallToolResult) -> Value {
    let mut content = result.structured_content.clone().unwrap_or_default();
    content.shift_remove("toolApproval");
    Value::Object(content)
}
fn assert_ok(result: &CallToolResult) {
    assert_eq!(result.is_error, None, "{}", structured(result));
}

/// an Admin call opens a card through the real port; approved, it runs with the card's approval
#[rt::test]
async fn an_admin_call_opens_a_card() {
    let r = rig().await;
    let pending = r.call("control_desktop");
    let id = r.next_card().await;
    let card = r.runtime.approvals.list("me").remove(0);
    assert_eq!((card.kind, card.family, card.tool.as_str()), (ApprovalKind::Admin, ApprovalFamily::Desktops, "control_desktop"));
    assert_eq!(card.grant_options, [GrantScope::Chat, GrantScope::Project]);
    assert_eq!(card.scope.projects.as_ref().unwrap()[0].path, r.own);
    r.answer(&id, json!({ "decision": "approve" })).await;
    let result = pending.await;
    assert_ok(&result);
    assert_eq!(payload(&result), json!({ "opened": true }));
    // The row's reference: the card, its outcome; no arguments (spec §7.3).
    let expected = json!({ "approvalId": id, "kind": "admin", "family": "desktops", "title": card.title, "outcome": "approved" });
    assert_eq!(reference(&result), expected);
    let last = json::stringify(result.content.last().unwrap());
    assert!(last.contains("toolApproval"), "a text block carries it too (Claude keeps only text)");
    assert_eq!(r.last_approval(), CallApproval { approval_id: Some(id), ..CallApproval::new(CallApprovalOutcome::Approved) });
    assert_eq!(r.pending(), 0);
}

/// denied, the call is refused with the user's words and never runs
#[rt::test]
async fn a_denied_call_never_runs() {
    let r = rig().await;
    let pending = r.call("control_desktop");
    let (id, _) = r.answer_next(json!({ "decision": "deny", "reason": "not now" })).await;
    let result = pending.await;
    assert_eq!(error_code(&result), "APPROVAL_DENIED");
    assert!(structured(&result)["message"].as_str().unwrap().contains("\"not now\""));
    let expected = json!({
        "approvalId": id, "kind": "admin", "family": "desktops", "title": "Claude wants to open a desktop", "outcome": "denied", "reason": "not now"
    });
    assert_eq!(reference(&result), expected);
    assert!(r.runs.borrow().is_empty());
}

/// approved with a chat grant: the next call is covered by the grant without a card, until it is revoked
#[rt::test]
async fn a_chat_grant_covers_the_next_call() {
    let r = rig().await;
    let first = r.call("control_desktop");
    let (id, answer) = r.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let grant_id = answer.grant_id.unwrap();
    let first = first.await;
    assert_ok(&first);
    assert_eq!(
        r.last_approval(),
        CallApproval { approval_id: Some(id), grant_id: Some(grant_id.clone()), ..CallApproval::new(CallApprovalOutcome::Approved) }
    );

    assert_eq!(reference(&first)["grantId"], json!(grant_id));
    assert_eq!(reference(&first)["grantScope"], "chat", "the grant the card created, with its reach");
    let second = r.call("control_desktop").await;
    assert_ok(&second);
    assert_eq!(r.last_approval(), CallApproval { grant_id: Some(grant_id.clone()), ..CallApproval::new(CallApprovalOutcome::Granted) });
    let expected = json!({
        "kind": "admin", "family": "desktops", "title": "Claude wants to open a desktop", "outcome": "granted", "grantId": grant_id, "grantScope": "chat"
    });
    assert_eq!(reference(&second), expected);
    assert!(r.opened.borrow().is_empty(), "no card opened for the granted call");
    assert_eq!(r.pending(), 0);

    r.runtime.tools.revoke_grant(&grant_id).unwrap();
    let third = r.call("control_desktop");
    r.answer_next(json!({ "decision": "deny" })).await;
    assert_eq!(error_code(&third.await), "APPROVAL_DENIED");
}

/// a grant chosen on a card is recorded only once the call passed the post-card re-gate: refused there, no grant and no sub-workflow joins
#[rt::test]
async fn a_grant_waits_for_the_regate() {
    let r = rig().await;
    // The chat starts planning while the card waits: Admin is refused on the re-gate.
    r.refresh.set(|who| ThreadCaller { planning: true, ..who });
    let refused = r.call_with("run_workflow", json!({ "workflowId": "wf-parent" }));
    r.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let result = refused.await;
    assert_eq!(error_code(&result), "PERMISSION_DENIED");
    assert!(r.runs.borrow().is_empty());
    assert!(r.grants().is_empty(), "no grant was recorded");
    let row = reference(&result);
    assert_eq!(row["outcome"], "approved");
    assert!(row.get("grantId").is_none() && row.get("grantScope").is_none(), "the row claims no grant");

    // The same card passing its re-gate: the grant is recorded with the workflow and its child.
    r.refresh.set(|who| who);
    let passing = r.call_with("run_workflow", json!({ "workflowId": "wf-parent" }));
    r.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let ok = passing.await;
    assert_ok(&ok);
    let grants = r.grants();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].workflow_ids.as_deref(), Some(&["wf-parent".to_owned(), "wf-child".to_owned()][..]));
    assert_eq!(reference(&ok)["grantId"], json!(grants[0].id));
    assert_eq!(r.last_approval().grant_id.as_ref(), Some(&grants[0].id));
}

/// workflows: a create approved with a chat grant joins its new id to that grant (only the outcome's grantId); approve-once joins nothing
#[rt::test]
async fn a_create_joins_its_grant() {
    let r = rig().await;
    let once = r.call("create_workflow");
    r.answer_next(json!({ "decision": "approve" })).await;
    let once = once.await;
    assert_eq!(payload(&once), json!({ "workflowId": "wf_1" }));
    assert_eq!(reference(&once)["outcome"], "approved");
    assert!(r.grants().is_empty(), "approving once creates and widens nothing");

    let granted = r.call("create_workflow");
    let (_, answer) = r.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    let granted = granted.await;
    assert_eq!(payload(&granted), json!({ "workflowId": "wf_2" }));
    assert_eq!(reference(&granted)["grantId"], json!(answer.grant_id.unwrap()));
    let grant = r.grants().into_iter().find(|grant| grant.family == "workflows").unwrap();
    assert_eq!(grant.workflow_ids, Some(vec!["wf_2".to_owned()]));

    // The grant covers runs of wf_2 without a card; wf_1 (approved once) still asks.
    assert_ok(&r.call_with("run_workflow", json!({ "workflowId": "wf_2" })).await);
    assert_eq!(r.last_approval().outcome, CallApprovalOutcome::Granted);
    let asks = r.call_with("run_workflow", json!({ "workflowId": "wf_1" }));
    r.answer_next(json!({ "decision": "deny" })).await;
    assert_eq!(error_code(&asks.await), "APPROVAL_DENIED");
}

/// every tool runs from any chat with nothing configured: no TOOL_NOT_ENABLED, whatever its group
#[rt::test]
async fn every_tool_runs_from_any_chat() {
    let r = rig().await;
    // `notes` and `reads` were off-by-default / on-by-default groups once: both just run now.
    assert_eq!(structured(&r.call("add_todo").await), json!({ "added": true }));
    assert_eq!(structured(&r.call("read_more").await), json!({ "read": true }));
    assert!(r.opened.borrow().is_empty(), "no card for a Read or Act call");
}

/// shutdown: disconnected first — no card, no grant (non-Admin tools still run); a late card is cancelled
#[rt::test]
async fn shutdown_disconnects_first() {
    let r = rig().await;
    // A chat grant exists, and a Read tool works before the disconnect.
    let first = r.call("control_desktop");
    r.answer_next(json!({ "decision": "approve", "grant": "chat" })).await;
    assert_ok(&first.await);
    assert_ok(&r.call("read_more").await);
    let runs_before = r.runs.borrow().len();

    // What the daemon does at stop, in order: disconnect, then stop the runtime.
    (r.disconnect)();
    assert_eq!(error_code(&r.call("control_desktop").await), "PERMISSION_DENIED", "the grant is not honoured once disconnected");
    assert!(r.opened.borrow().is_empty(), "no card opened");
    assert_eq!(r.runs.borrow().len(), runs_before);
    assert_ok(&r.call("read_more").await);

    // A call already past the port lookup when the runtime stops: cancelled, never a card.
    r.runtime.shutdown().await;
    let late = ApprovalRequest {
        thread_id: "me".into(),
        caller_project_path: r.own.clone(),
        tool: "control_desktop".into(),
        kind: ApprovalKind::Admin,
        family: ApprovalFamily::Desktops,
        title: "Late".into(),
        scope: ToolApprovalScope { label: "x".into(), projects: None },
        reason: None,
        sections: vec![],
        secret_fields: vec![],
        grant_options: vec![],
        workflow_id: None,
        target_project_path: None,
        workflow_referenced_prompt: None,
        pending_projects: None,
        workspace_targets: None,
        remember_option: None,
        delivered: None,
    };
    let outcome = r.runtime.port.request(late, AbortSignal::never()).await.unwrap();
    assert!(matches!(outcome, ApprovalOutcome::Cancelled { reason: Some(ApprovalCancelReason::Restarting), .. }), "{outcome:?}");
    assert!(r.opened.borrow().is_empty());
}

/// a disconnect clears only the ports that are still its own
#[rt::test]
async fn a_disconnect_clears_its_own_ports() {
    let r = rig().await;
    let other = rig().await;
    // `other` connected last: `r`'s disconnect leaves its port alone.
    (r.disconnect)();
    let pending = other.call("control_desktop");
    other.answer_next(json!({ "decision": "approve" })).await;
    assert_eq!(payload(&pending.await), json!({ "opened": true }));
    assert_eq!(other.runs.borrow().len(), 1, "the new runtime still serves calls");
    (other.disconnect)();
    assert_eq!(error_code(&other.call("control_desktop").await), "PERMISSION_DENIED");
}
