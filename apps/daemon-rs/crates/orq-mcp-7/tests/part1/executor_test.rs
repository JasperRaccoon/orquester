//! Port of apps/daemon/src/mcp/executor.test.ts
//!
//! THE executor (unified MCP design 2026-10-15 §3.3, §14.2.2–3): strict parse per audience and its stripped keys, TOOL_NOT_FOUND (no
//! per-chat tool switch), deny / card / allow through the ApprovalPort double, grants, frozen arguments and pins, PREVIEW_TOO_LARGE, the
//! re-run gate after a card, the turn policy and the exchange, the principal on every daemon request.
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_5::api_pkg::{AdminFamily, ApprovalFamily, ApprovalKind, ApprovalPreviewSection, ToolApprovalGrantScope};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CallerPrincipal, CausedBy, InteractionMode, RuntimeMode, ThreadMessageOrigin, ThreadReplyMode, agent_chat_routes, parse_thread_message,
};
use orq_config_3::config_pkg::agent_tools::AgentToolGrantRecord;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_3::mcp::fixtures::{head, snapshot};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, RefreshCaller, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalCancelReason, ApprovalOutcome, ApprovalPreview, ApprovedOutcome, Audience, CallApproval,
    CallApprovalOutcome, CallContext, CallerExchange, CommitGrant, CommittedGrant, MUTATING, OrquesterTool, PendingProject, PerCall,
    ProvenanceOptions, READ_ONLY, ScopeClaim, ScopeContext, ScopeResolution, ThreadCaller, Tier, ToolArgs, ToolCaller, ToolResultKind,
    ToolRunResult, ToolSpec, ToolsetId, WorkflowInGrant, define_tool,
};
use orq_mcp_gate_1::mcp::gate::turn_policy::NEW_SESSION;
use rt::abort::{AbortController, AbortSignal};
use rt::{Result, json};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use zod::{ZodRawShape, z};

const CHAT: &[Audience] = &[Audience::Chat];
const BOTH: &[Audience] = &[Audience::External, Audience::Chat];

/// What `run` saw.
struct Run {
    args: Value,
    ctx: CallContext,
}

/// Real directories: the gate canonicalises projects and refuses one that no longer exists (§13).
struct Rig {
    root: Root,
    runs: Rc<RefCell<Vec<Run>>>,
    /// Every request's principal, as JSON (null: none).
    principals: Rc<RefCell<Vec<Value>>>,
    api: Rc<FakeDaemonApi>,
    port: Option<Rc<FakeApprovalPort>>,
    deps: ExecutorDeps,
}

/// `rig(over)`'s argument; `tools` is given the caller's own project.
#[derive(Default)]
struct Over {
    #[allow(clippy::type_complexity)]
    tools: Option<Box<dyn FnOnce(&str) -> Vec<AnyOrquesterTool>>>,
    /// `Some(None)` is TS's `port: null`.
    port: Option<Option<Rc<FakeApprovalPort>>>,
    refresh_caller: Option<RefreshCaller>,
}

fn claim() -> ScopeClaim {
    ScopeClaim::default()
}
fn writes_in(project: &str) -> ScopeClaim {
    ScopeClaim { projects: vec![project.into()], writes: true, ..claim() }
}

fn spec(name: &str, title: &str, input: ZodRawShape, audiences: &[Audience], tier: impl Into<PerCall<ToolArgs, Tier>>) -> ToolSpec {
    let tier = tier.into();
    let annotations = if tier.fixed() == Some(&Tier::Read) { READ_ONLY } else { MUTATING };
    ToolSpec {
        name: name.into(),
        title: title.into(),
        description: "d".into(),
        input,
        audiences: audiences.into(),
        toolset: ToolsetId::Core,
        tier,
        annotations,
        result_kind: ToolResultKind::Json,
    }
}
fn no_input() -> ZodRawShape {
    ZodRawShape::new()
}

/// `scope: async () => claim`.
fn fixed(claim: ScopeClaim) -> impl Fn(ToolArgs, ScopeContext) -> std::future::Ready<Result<ScopeClaim>> + 'static {
    move |_, _| std::future::ready(Ok(claim.clone()))
}
/// `approval: async () => ({ title, scopeLabel, sections: [{ kind: "text", text }] })`.
fn text_preview(title: &str, text: &str) -> ApprovalPreview {
    ApprovalPreview {
        title: title.into(),
        scope_label: "acme/api".into(),
        sections: vec![ApprovalPreviewSection::Text { title: None, text: text.into(), partial: None }],
        ..Default::default()
    }
}
fn object(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}
fn arg(args: &ToolArgs, key: &str) -> String {
    args[key].as_str().unwrap().to_owned()
}

/// One tool per behaviour; `runs` records what `run` saw.
fn rig(over: Over) -> Rig {
    let root = Root::new("umcp-exec-", &["w/acme/api", "w/acme/web", "w/beta/app"]);
    let own = root.join("w/acme/api");
    let runs: Rc<RefCell<Vec<Run>>> = Rc::default();
    let recorder = runs.clone();
    // `record(args, ctx)`, with what the tool adds to `{ done: true }`.
    let record = move |extra: fn(&CallContext) -> Value| {
        let runs = recorder.clone();
        move |args: ToolArgs, ctx: CallContext| {
            let mut answer = object(json!({ "done": true }));
            answer.extend(object(extra(&ctx)));
            runs.borrow_mut().push(Run { args: Value::Object(args), ctx });
            std::future::ready(Ok(answer))
        }
    };
    let nothing: fn(&CallContext) -> Value = |_| json!({});
    let desktop_preview = |args: ToolArgs, _| async move {
        let text = if args.get("big").is_some_and(json::truthy) { "x".repeat(1_100_000) } else { arg(&args, "command") };
        Ok(ApprovalPreview {
            title: "Claude wants to open a desktop\u{202e} running a command".into(),
            scope_label: "Project acme/api".into(),
            sections: vec![ApprovalPreviewSection::Code { title: "Command".into(), language: None, text, sha256: None, partial: None }],
            pins: Some([("desktop:revision".to_owned(), "r1".to_owned())].into()),
            ..Default::default()
        })
    };
    let both_input = z::shape([("text", z::string()), ("delegate", z::boolean().optional()), ("value", z::string().optional())]);
    let desktop_input = z::shape([("command", z::string()), ("reason", z::string().optional()), ("big", z::boolean().optional())]);
    let mut notes = spec("notes_tool", "Notes", no_input(), CHAT, Tier::Act);
    notes.toolset = ToolsetId::Notes;
    let mut image = spec("image", "Image", no_input(), CHAT, Tier::Read);
    image.result_kind = ToolResultKind::Image;
    let mut tools: Vec<AnyOrquesterTool> = vec![
        define_tool(
            OrquesterTool::new(spec("both_ways", "Both ways", both_input, BOTH, Tier::Read), fixed(claim()), record(nothing))
                .with_chat_only_input(&["delegate"])
                .with_external_only_input(&["value"]),
        ),
        define_tool(OrquesterTool::new(spec("chat_only", "Chat only", no_input(), CHAT, Tier::Read), fixed(claim()), record(nothing))),
        define_tool(OrquesterTool::new(notes, fixed(ScopeClaim { writes: true, ..claim() }), record(nothing))),
        define_tool(
            OrquesterTool::new(spec("open_desktop", "Open a desktop", desktop_input, BOTH, Tier::Admin), fixed(writes_in(&own)), record(nothing))
                .with_admin_family(AdminFamily::Desktops)
                .with_approval(desktop_preview),
        ),
        define_tool(
            OrquesterTool::new(
                spec("create_wf", "Create a workflow", z::shape([("name", z::string())]), CHAT, Tier::Admin),
                fixed(writes_in(&own)),
                record(|_| json!({ "workflowId": "wf_new" })),
            )
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(|_, _| async { Ok(text_preview("Create", "a workflow")) }),
        ),
        define_tool(OrquesterTool::new(
            spec("act_in", "Act in a project", z::shape([("project", z::string())]), CHAT, Tier::Act),
            |args: ToolArgs, _| async move { Ok(writes_in(&arg(&args, "project"))) },
            record(nothing),
        )),
        define_tool(OrquesterTool::new(
            spec("message", "Message", z::shape([("to", z::string())]), BOTH, Tier::Act),
            |args: ToolArgs, _| async move {
                let to = vec![arg(&args, "to")];
                Ok(ScopeClaim { sessions: to.clone(), causes_turn_in: to, ..claim() })
            },
            record(|ctx| {
                let text = ctx.turn.provenance(ThreadMessageOrigin::Sent, "hello", ThreadReplyMode::Notify, ProvenanceOptions::default());
                json!({ "text": text })
            }),
        )),
        define_tool(OrquesterTool::new(spec("boom", "Boom", no_input(), CHAT, Tier::Read), fixed(claim()), |_: ToolArgs, _| async {
            Err::<ToolRunResult, _>(rt::Error::new("/secret/host/path exploded"))
        })),
        define_tool(OrquesterTool::new(image, fixed(claim()), |_: ToolArgs, _| async {
            Ok(CallToolResult { content: vec![ContentBlock::image("AA==", "image/png")], ..Default::default() })
        })),
    ];
    tools.extend(over.tools.map(|more| more(&own)).unwrap_or_default());

    let api = FakeDaemonApi::new();
    let principals: Rc<RefCell<Vec<Value>>> = Rc::default();
    let (real, seen) = (Rc::downgrade(&api), principals.clone());
    api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (api, seen) = (real.upgrade().unwrap(), seen.clone());
        Box::pin(async move {
            seen.borrow_mut().push(json::to_value(&opts.principal));
            api.default_request(method, &path, opts).await
        })
    }));
    let thread = |id: &str, runtime_mode| {
        let mut thread = snapshot();
        thread.head = head();
        thread.head.id = id.into();
        thread.head.runtime_mode = runtime_mode;
        json!({ "kind": "snapshot", "thread": json::to_value(&thread) })
    };
    let workspaces = json!([
        { "name": "beta", "path": root.join("w/beta"), "projectCount": 1, "gitAccountId": "acc1" },
        { "name": "acme", "path": root.join("w/acme"), "projectCount": 2, "gitAccountId": "acc2" },
    ]);
    api.serve("GET", "/api/workspaces", 200, workspaces)
        .serve("GET", "/api/accounts", 200, json!([{ "id": "acc1", "label": "beta-bot" }, { "id": "acc2", "label": "acme-bot" }]))
        .serve("GET", &agent_chat_routes::thread("t2"), 200, thread("t2", RuntimeMode::Auto))
        .serve("GET", &agent_chat_routes::thread("wide"), 200, thread("wide", RuntimeMode::FullAccess));
    api.fs_root.replace(root.path.clone());
    api.workspaces_dir.replace(root.join("w"));

    let port = over.port.unwrap_or_else(|| Some(FakeApprovalPort::new()));
    let deps = ExecutorDeps {
        lookup: Some(Rc::new(move |name, audience| tools.iter().find(|tool| tool.name == name && tool.audiences.contains(&audience)).cloned())),
        new_id: Some(Rc::new(|| "ex-new".into())),
        refresh_caller: over.refresh_caller,
        ..approvals(port.as_ref())
    };
    Rig { root, runs, principals, api, port, deps }
}
fn plain() -> Rig {
    rig(Over::default())
}
fn with_port(port: Rc<FakeApprovalPort>) -> Rig {
    rig(Over { port: Some(Some(port)), ..Default::default() })
}
fn with_tools(tools: impl FnOnce(&str) -> Vec<AnyOrquesterTool> + 'static) -> Rig {
    rig(Over { tools: Some(Box::new(tools)), ..Default::default() })
}
/// `refreshCaller: async (before) => ({ ...before, … })`.
fn refresh(change: impl Fn(&mut ThreadCaller) + 'static) -> Option<RefreshCaller> {
    Some(Rc::new(move |mut before| {
        change(&mut before);
        Box::pin(async move { Ok(before) })
    }))
}

impl Rig {
    fn own(&self) -> String {
        self.root.join("w/acme/api")
    }
    fn same(&self) -> String {
        self.root.join("w/acme/web")
    }
    fn other(&self) -> String {
        self.root.join("w/beta/app")
    }
    fn caller(&self) -> ThreadCaller {
        ThreadCaller { title: "Implement auth".into(), ..chat_of(&self.own()) }
    }
    fn auto(&self) -> ThreadCaller {
        ThreadCaller { runtime_mode: RuntimeMode::Auto, ..self.caller() }
    }
    async fn call(&self, name: &str, args: Value) -> CallToolResult {
        self.call_as(name, args, self.caller()).await
    }
    async fn call_as(&self, name: &str, args: Value, who: impl Into<ToolCaller>) -> CallToolResult {
        execute(&self.deps, &self.api, who, name, args).await
    }
    async fn call_with(&self, name: &str, who: impl Into<ToolCaller>, signal: AbortSignal, principal: Option<CallerPrincipal>) -> CallToolResult {
        let env = CallEnv { caller: who.into(), api: self.api.clone() as Rc<dyn DaemonApi>, signal, principal };
        execute_tool_call(&self.deps, ToolCall::new(name, json!({})), env).await
    }
    fn port(&self) -> &Rc<FakeApprovalPort> {
        self.port.as_ref().unwrap()
    }
    fn ran(&self) -> usize {
        self.runs.borrow().len()
    }
    fn args(&self, nth: usize) -> Value {
        self.runs.borrow()[nth].args.clone()
    }
    fn ctx(&self, nth: usize) -> CallContext {
        self.runs.borrow()[nth].ctx.clone()
    }
}

fn granting(family: &str, scope: &str, project_path: &str, thread_id: Option<&str>) -> AgentToolGrantRecord {
    json::from_value(json!({ "id": "", "family": family, "scope": scope, "projectPath": project_path, "threadId": thread_id, "createdAt": "" })).unwrap()
}
fn denied(reason: Option<&str>) -> ApprovalOutcome {
    ApprovalOutcome::Denied { approval_id: "a".into(), reason: reason.map(str::to_owned) }
}
fn cancelled(reason: Option<ApprovalCancelReason>) -> ApprovalOutcome {
    ApprovalOutcome::Cancelled { approval_id: "a".into(), reason }
}
fn grant_scopes(names: &[&str]) -> Vec<ToolApprovalGrantScope> {
    names.iter().map(|name| ToolApprovalGrantScope::from_name(name).unwrap()).collect()
}
fn pins() -> Option<indexmap::IndexMap<String, String>> {
    Some([("desktop:revision".to_owned(), "r1".to_owned())].into())
}

/// strict parse per audience: each audience's only-inputs are stripped from the other's schema and refused
#[rt::test]
async fn strict_parse_per_audience() {
    let r = plain();
    let external = r.call_as("both_ways", json!({ "text": "a", "delegate": true }), EXTERNAL).await;
    assert_matches_re!(refused(&external, "INVALID_ARGUMENT"), r"delegate");
    let chat = r.call("both_ways", json!({ "text": "a", "value": "v" })).await;
    assert_matches_re!(refused(&chat, "INVALID_ARGUMENT"), r"value");
    // An unknown key is refused, never dropped.
    refused(&r.call("both_ways", json!({ "text": "a", "texxt": "b" })).await, "INVALID_ARGUMENT");
    refused(&r.call("both_ways", json!({})).await, "INVALID_ARGUMENT");
    assert_eq!(r.ran(), 0);
    ok(&r.call("both_ways", json!({ "text": "a", "delegate": true })).await);
    ok(&r.call_as("both_ways", json!({ "text": "a", "value": "v" }), EXTERNAL).await);
}

/// TOOL_NOT_FOUND for another audience's tool or an unknown name; a tool of any group runs for any chat (no switch)
#[rt::test]
async fn tool_not_found_and_no_switch() {
    let r = plain();
    refused(&r.call_as("chat_only", json!({}), EXTERNAL).await, "TOOL_NOT_FOUND");
    let unknown = r.call(&"x".repeat(5_000), json!({})).await;
    assert!(refused(&unknown, "TOOL_NOT_FOUND").len() < 200, "the name is quoted capped");
    assert_eq!(r.ran(), 0);
    // `notes` was an off-by-default toolset: its tools now run like any other, for every agent.
    ok(&r.call("notes_tool", json!({})).await);
    assert_eq!(r.ran(), 1);
}

/// Admin from a workflow-owned chat is ADMIN_NOT_AVAILABLE at once: no preview, no card, no run
#[rt::test]
async fn admin_from_a_workflow_owned_chat_is_refused_at_once() {
    let r = plain();
    let result = r.call_as("open_desktop", json!({ "command": "xterm" }), ThreadCaller { workflow_owned: true, ..r.caller() }).await;
    refused(&result, "ADMIN_NOT_AVAILABLE");
    assert_eq!(card_count(r.port()), 0);
    assert!(r.port().grant_queries.borrow().is_empty());
    assert_eq!(r.ran(), 0);
}

/// an Admin card: what runs is the frozen copy that was shown; pins and the approval reach run; grant options follow the mode
#[rt::test]
async fn an_admin_card() {
    let r = plain();
    ok(&r.call("open_desktop", json!({ "command": "xterm", "reason": "to test the UI" })).await);
    let shown = card(r.port(), 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Admin, ApprovalFamily::Desktops));
    assert_eq!((shown.thread_id.as_str(), &shown.caller_project_path), ("me", &r.own()));
    assert!(!rt::re!(r"[\u202a-\u202e\u2066-\u2069]", "u").test(&shown.title), "the bidi override is stripped");
    assert_eq!(shown.reason.as_deref(), Some("to test the UI"));
    assert_eq!(shown.grant_options, grant_scopes(&["chat", "project"]), "full-access: the desktops grants");
    assert_eq!(shown.scope.projects.unwrap().into_iter().map(|project| project.path).collect::<Vec<_>>(), [r.own()]);
    assert_eq!(r.args(0), json!({ "command": "xterm", "reason": "to test the UI" }));
    let approval = CallApproval { approval_id: Some("a_1".into()), pins: pins(), ..CallApproval::new(CallApprovalOutcome::Approved) };
    assert_eq!(r.ctx(0).approval, Some(approval));

    r.call_as("open_desktop", json!({ "command": "xterm" }), r.auto()).await;
    assert_eq!(card(r.port(), 1).grant_options, [], "grants only for full-access callers");
}

/// card outcomes: denied quotes the user, timed out, cancelled; no port fails closed; an oversized preview never opens a card
#[rt::test]
async fn card_outcomes() {
    let args = || json!({ "command": "xterm" });
    let deny = with_port(FakeApprovalPort::answering(denied(Some("not now"))));
    assert_matches_re!(refused(&deny.call("open_desktop", args()).await, "APPROVAL_DENIED"), r#""not now""#);
    let timed_out = with_port(FakeApprovalPort::answering(ApprovalOutcome::TimedOut { approval_id: "a".into() }));
    refused(&timed_out.call("open_desktop", args()).await, "APPROVAL_TIMEOUT");
    let gone = with_port(FakeApprovalPort::answering(cancelled(None)));
    refused(&gone.call("open_desktop", args()).await, "CANCELLED");
    let none = rig(Over { port: Some(None), ..Default::default() });
    refused(&none.call("open_desktop", args()).await, "PERMISSION_DENIED");
    let big = plain();
    let too_large = big.call("open_desktop", json!({ "command": "xterm", "big": true })).await;
    assert_matches_re!(refused(&too_large, "PREVIEW_TOO_LARGE"), r"[Ss]plit the change");
    assert_eq!(card_count(big.port()), 0);
    for r in [deny, timed_out, gone, none, big] {
        assert_eq!(r.ran(), 0);
    }
}

/// grants: honoured for a full-access caller without a card; never below full-access
#[rt::test]
async fn grants_are_honoured_in_full_access_only() {
    let r = plain();
    r.port().grant(granting("desktops", "project", &r.own(), None));
    ok(&r.call("open_desktop", json!({ "command": "xterm" })).await);
    assert_eq!(card_count(r.port()), 0);
    let approval = CallApproval { grant_id: Some("g_1".into()), pins: pins(), ..CallApproval::new(CallApprovalOutcome::Granted) };
    assert_eq!(r.ctx(0).approval, Some(approval));
    let query = r.port().grant_queries.borrow()[0].clone();
    assert_eq!((query.project_path, query.projects), (r.own(), vec![r.own()]));
    r.call_as("open_desktop", json!({ "command": "xterm" }), r.auto()).await;
    assert_eq!(card_count(r.port()), 1, "an auto caller gets the card despite the grant");
}

/// a chosen grant is committed only after the re-gate passes; refused there, or not recordable, the row claims no grant
#[rt::test]
async fn a_chosen_grant_is_committed_after_the_re_gate() {
    let commits = Rc::new(Cell::new(0));
    let chosen = |grant_id: Option<&str>| {
        let grant = grant_id.map(|id| CommittedGrant { grant_id: id.into(), grant_scope: ToolApprovalGrantScope::Project });
        let commits = commits.clone();
        FakeApprovalPort::answering(ApprovalOutcome::from(ApprovedOutcome {
            approval_id: "a1".into(),
            grant_id: Some("g_planned".into()),
            grant_scope: Some(ToolApprovalGrantScope::Project),
            grant_chosen: Some(ToolApprovalGrantScope::Project),
            commit_grant: Some(CommitGrant::new(move || {
                commits.set(commits.get() + 1);
                std::future::ready(Ok(grant.clone()))
            })),
            ..Default::default()
        }))
    };
    let args = || json!({ "command": "xterm" });
    // Refused by the re-gate: never committed.
    let refresh_caller = refresh(|before| before.planning = true);
    let planning = rig(Over { port: Some(Some(chosen(Some("g_planned")))), refresh_caller, ..Default::default() });
    let refusal = planning.call("open_desktop", args()).await;
    refused(&refusal, "PERMISSION_DENIED");
    assert_eq!(card_count(planning.port()), 1);
    assert_eq!(planning.ran(), 0, "nothing runs after the caller starts planning");
    assert_eq!(commits.get(), 0);
    assert_eq!(body(&refusal)["toolApproval"]["grantId"], Value::Null);
    // Passing: committed once, and the recorded grant's id is what runs and what the row names.
    let passing = with_port(chosen(Some("g_real")));
    let passed = ok(&passing.call("open_desktop", args()).await);
    assert_eq!(commits.get(), 1);
    assert_eq!(passing.ctx(0).approval.unwrap().grant_id.as_deref(), Some("g_real"));
    assert_eq!(passed["toolApproval"]["grantId"], "g_real");
    // Not recordable (the chat left Full access): approved once.
    let lost = with_port(chosen(None));
    let once = ok(&lost.call("open_desktop", args()).await);
    assert_eq!(lost.ctx(0).approval.unwrap().grant_id, None);
    assert_eq!(once["toolApproval"].get("grantId"), None);
    assert_eq!(once["toolApproval"]["outcome"], "approved");
}

/// an approved workflow create records the new workflow only in the grant its outcome names
#[rt::test]
async fn an_approved_create_joins_only_the_named_grant() {
    let r = plain();
    ok(&r.call("create_wf", json!({ "name": "nightly" })).await);
    assert_eq!(*r.port().recorded.borrow(), [], "approved once, no grant named: nothing joins (never widens a standing grant)");
    r.port().answer_with(ApprovalOutcome::from(ApprovedOutcome { grant_id: Some("g_chat".into()), ..Default::default() }));
    ok(&r.call("create_wf", json!({ "name": "weekly" })).await);
    let joined =
        WorkflowInGrant { thread_id: "me".into(), caller_project_path: r.own(), workflow_id: "wf_new".into(), grant_id: "g_chat".into() };
    assert_eq!(*r.port().recorded.borrow(), [joined]);
}

/// boundary cards: cross-workspace Act names its one target and git identity; same-workspace Act below full-access cards without grants
#[rt::test]
async fn boundary_cards() {
    let r = plain();
    ok(&r.call("act_in", json!({ "project": r.other() })).await);
    let shown = card(r.port(), 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Boundary, ApprovalFamily::CrossProject));
    assert_eq!(shown.target_project_path, Some(r.other()));
    assert_eq!(shown.grant_options, grant_scopes(&["chat"]));
    let projects = json!([
        { "path": r.own(), "workspace": "acme", "gitAccountLabel": "acme-bot" },
        { "path": r.other(), "workspace": "beta", "gitAccountLabel": "beta-bot" },
    ]);
    assert_eq!(json::to_value(&shown.scope.projects), projects, "the caller's own project and identity beside the target's");
    assert_matches_re!(shown.title, r"beta\/app");
    let in_full = shown.sections.iter().any(|section| matches!(section, ApprovalPreviewSection::Code { text, .. } if text.contains(&r.other())));
    assert!(in_full, "the arguments are shown in full");

    r.call_as("act_in", json!({ "project": r.same() }), r.auto()).await;
    let shown = card(r.port(), 1);
    assert_eq!((shown.family, shown.grant_options), (ApprovalFamily::CrossProject, vec![]));
    ok(&r.call("act_in", json!({ "project": r.same() })).await);
    assert_eq!(card_count(r.port()), 2, "full-access acts in its own workspace without a card");
    // A workspace is no project; a removed project is not found.
    for gone in ["w/acme", "w/acme/removed"] {
        refused(&r.call("act_in", json!({ "project": r.root.join(gone) })).await, "PROJECT_NOT_FOUND");
    }
}

fn caused_by(exchange_id: &str, hop: i64) -> Option<CausedBy> {
    Some(CausedBy { thread_id: "me".into(), exchange_id: exchange_id.into(), hop, origin: rt::Origin::new() })
}
fn in_exchange(who: ThreadCaller, id: &str, hop: i64) -> ThreadCaller {
    ThreadCaller { exchange: Some(CallerExchange { id: id.into(), hop }), ..who }
}

/// turn policy and the exchange: hop + 1, a new exchange at hop 1, EXCHANGE_LIMIT past 8, never into a broader chat, plan carries on
#[rt::test]
async fn turn_policy_and_the_exchange() {
    let r = plain();
    let to = |id: &str| json!({ "to": id });
    let sent = ok(&r.call_as("message", to("t2"), in_exchange(r.auto(), "ex-1", 3)).await);
    assert_eq!(r.ctx(0).turn.caused_by, caused_by("ex-1", 4));
    assert_eq!(r.ctx(0).turn.interaction_mode, InteractionMode::Default);
    let header = parse_thread_message(sent["text"].as_str().unwrap()).unwrap();
    assert_eq!((header.from_session_id.as_deref(), header.from_project.as_deref()), (Some("me"), Some("acme/api")));

    r.call_as("message", to("t2"), ThreadCaller { planning: true, ..r.auto() }).await;
    assert_eq!(r.ctx(1).turn.caused_by, caused_by("ex-new", 1));
    assert_eq!(r.ctx(1).turn.interaction_mode, InteractionMode::Plan);

    refused(&r.call_as("message", to("t2"), in_exchange(r.auto(), "ex-1", 8)).await, "EXCHANGE_LIMIT");
    refused(&r.call_as("message", to("wide"), r.auto()).await, "PERMISSION_DENIED");
    refused(&r.call("message", to("me")).await, "PERMISSION_DENIED");
    assert_eq!(r.ran(), 2);

    let external = ok(&r.call_as("message", to("wide"), EXTERNAL).await); // external callers are full trust
    assert_eq!(r.ctx(2).turn.caused_by, None, "an external client's turn starts a fresh exchange");
    assert_eq!(external["text"], "hello", "no provenance header for an external client");
}

/// a session the call creates takes the exchange but no mode check
#[rt::test]
async fn a_new_session_takes_the_exchange() {
    let r = with_tools(|_| {
        vec![define_tool(OrquesterTool::new(
            spec("opens", "Opens", no_input(), CHAT, Tier::Act),
            fixed(ScopeClaim { causes_turn_in: vec![NEW_SESSION.into()], ..claim() }),
            |_: ToolArgs, ctx: CallContext| async move { ToolRunResult::json(&json!({ "causedBy": ctx.turn.caused_by })) },
        ))]
    });
    let result = ok(&r.call_as("opens", json!({}), in_exchange(r.caller(), "e", 1)).await);
    assert_eq!(result["causedBy"], json!({ "threadId": "me", "exchangeId": "e", "hop": 2 }));
}

/// every daemon request carries the caller's principal, forced: a tool cannot name another; agent projectPath is canonical or ""
#[rt::test]
async fn every_request_carries_the_callers_principal() {
    async fn get(ctx: &ScopeContext, path: &str, principal: Option<CallerPrincipal>) -> Result<()> {
        ctx.api.request(DaemonMethod::Get, path, DaemonRequestOptions { principal, ..Default::default() }).await.map(drop)
    }
    let r = with_tools(|_| {
        vec![define_tool(OrquesterTool::new(
            spec("reads", "Reads", no_input(), BOTH, Tier::Read),
            |_: ToolArgs, ctx: ScopeContext| async move {
                get(&ctx, "/api/x", None).await?;
                Ok(claim())
            },
            |_: ToolArgs, ctx: CallContext| async move {
                get(&ctx, "/api/y", None).await?;
                get(&ctx, "/api/z", Some(CallerPrincipal::User)).await?;
                Ok(Map::new())
            },
        ))]
    });
    r.call_as("reads", json!({}), in_exchange(r.caller(), "e", 2)).await;
    let agent = json!({
        "kind": "agent", "threadId": "me", "projectPath": r.own(), "agent": "claude", "title": "Implement auth", "exchange": { "id": "e", "hop": 2 },
    });
    assert_eq!(r.principals.take(), [agent.clone(), agent.clone(), agent], "a tool's explicit principal is replaced");
    r.call_as("reads", json!({}), ThreadCaller { project_path: r.root.join("w/acme/removed"), ..r.caller() }).await;
    assert_eq!(r.principals.take()[0]["projectPath"], "", "no canonical project: \"\"");
    r.call_with("reads", EXTERNAL, AbortSignal::never(), Some(CallerPrincipal::External { credential_id: Some("cred_1".into()) })).await;
    let external = json!({ "kind": "external", "credentialId": "cred_1" });
    assert_eq!(r.principals.take()[..2], [external.clone(), external]);
}

/// results: a record is ok()-wrapped, a CallToolResult passes through, an unexpected throw is INTERNAL without its text; an aborted call is cancelled
#[rt::test]
async fn results() {
    let r = plain();
    assert_eq!(body(&r.call("chat_only", json!({})).await), json!({ "done": true }));
    assert!(matches!(r.call("image", json!({})).await.content[0], ContentBlock::Image(_)));
    let boom = r.call("boom", json!({})).await;
    refused(&boom, "INTERNAL");
    assert!(!json::stringify(&boom).contains("secret/host"));
    let controller = AbortController::new();
    controller.abort();
    refused(&r.call_with("chat_only", r.caller(), controller.signal(), None).await, "CANCELLED");
}

/// every gated outcome carries the row's reference: granted (with the grant's scope), timed out, cancelled
#[rt::test]
async fn every_gated_outcome_carries_the_rows_reference() {
    let args = || json!({ "command": "xterm" });
    let granted = plain();
    granted.port().grant(granting("desktops", "project", &granted.own(), None));
    let allowed = granted.call("open_desktop", args()).await;
    let reference = json!({
        "kind": "admin", "family": "desktops", "title": "Claude wants to open a desktop running a command", "outcome": "granted",
        "grantId": "g_1", "grantScope": "project",
    });
    assert_eq!(body(&allowed)["toolApproval"], reference);
    let late = with_port(FakeApprovalPort::answering(ApprovalOutcome::TimedOut { approval_id: String::new() }));
    let timed_out = late.call("open_desktop", args()).await;
    refused(&timed_out, "APPROVAL_TIMEOUT");
    assert_eq!(body(&timed_out)["toolApproval"]["outcome"], "timed_out");
    assert_matches_re!(block_text(&timed_out, timed_out.content.len() - 1), r#""toolApproval""#);
    let gone = with_port(FakeApprovalPort::answering(ApprovalOutcome::Cancelled {
        approval_id: String::new(),
        reason: Some(ApprovalCancelReason::Closed),
    }));
    let withdrawn = gone.call("open_desktop", args()).await;
    refused(&withdrawn, "CANCELLED");
    assert_eq!(body(&withdrawn)["toolApproval"]["outcome"], "cancelled");
    // A call no card or grant gated carries none.
    assert_eq!(ok(&granted.call("chat_only", json!({})).await).get("toolApproval"), None);
}

/// tier(args, scope): the tier and family the scope resolved drive the gate, the card and grants — fail closed without one
#[rt::test]
async fn the_resolved_tier_and_family_drive_the_gate() {
    let seen: Rc<RefCell<Vec<ScopeClaim>>> = Rc::default();
    let watched = seen.clone();
    let r = with_tools(move |own| {
        let tier = PerCall::by(move |_: &ToolArgs, scope| {
            watched.borrow_mut().push(scope.clone());
            scope.resolved.map_or(Tier::Admin, |resolved| resolved.tier)
        });
        let family = PerCall::by(|_: &ToolArgs, scope| scope.resolved.and_then(|resolved| resolved.admin_family).unwrap_or(AdminFamily::Workflows));
        let own = own.to_owned();
        // The stored record decides: "mine" is the agent's own (Act), "theirs" the user's (Admin, desktops), else unknown.
        let scope = move |args: ToolArgs, _| {
            let resolved = match arg(&args, "id").as_str() {
                "mine" => Some(Tier::Act.into()),
                "theirs" => Some(ScopeResolution { admin_family: Some(AdminFamily::Desktops), ..Tier::Admin.into() }),
                _ => None,
            };
            std::future::ready(Ok(ScopeClaim { resolved, ..writes_in(&own) }))
        };
        let run = |_: ToolArgs, _| async { ToolRunResult::json(&json!({ "done": true })) };
        vec![define_tool(
            OrquesterTool::new(spec("edit_record", "Edit a record", z::shape([("id", z::string())]), CHAT, tier), scope, run)
                .with_admin_family(family)
                .with_approval(|_, _| async { Ok(text_preview("Edit", "x")) }),
        )]
    });
    let port = r.port().grant(granting("desktops", "chat", &r.own(), Some("me")));
    // Act: no card, no grant query.
    ok(&r.call("edit_record", json!({ "id": "mine" })).await);
    assert_eq!(card_count(&port) + port.grant_queries.borrow().len(), 0);
    assert_eq!(seen.borrow()[0].resolved.unwrap().tier, Tier::Act, "the tier function sees the claim scope() returned");
    // Admin, desktops: the chat grant for desktops covers it.
    ok(&r.call("edit_record", json!({ "id": "theirs" })).await);
    assert_eq!(port.grant_queries.borrow().last().unwrap().family, "desktops");
    assert_eq!(card_count(&port), 0, "granted: no card");
    // Unknown: Admin workflows (never covered by a desktops grant): a card.
    ok(&r.call("edit_record", json!({ "id": "gone" })).await);
    let last = port.cards.borrow().last().cloned().unwrap();
    assert_eq!((last.kind, last.family), (ApprovalKind::Admin, ApprovalFamily::Workflows));
    // While planning, the resolved Admin tier refuses (the gate reads the computed tier, not a static one).
    let planning = ThreadCaller { planning: true, ..r.caller() };
    refused(&r.call_as("edit_record", json!({ "id": "theirs" }), planning).await, "PERMISSION_DENIED");
}

/// Admin cards: the computed adminFamily is the card's; a preview may only make it stricter (a strict subset of its grant scopes)
#[rt::test]
async fn a_preview_may_only_make_the_family_stricter() {
    let r = with_tools(|own| {
        let with_preview_family = |name: &str, computed: AdminFamily, asked: AdminFamily| {
            define_tool(
                OrquesterTool::new(spec(name, name, no_input(), CHAT, Tier::Admin), fixed(writes_in(own)), |_: ToolArgs, _| async { Ok(Map::new()) })
                    .with_admin_family(computed)
                    .with_approval(move |_, _| async move { Ok(ApprovalPreview { family: Some(asked), ..text_preview("x", "x") }) }),
            )
        };
        vec![
            with_preview_family("narrow_ok", AdminFamily::Desktops, AdminFamily::AgentProfile),
            with_preview_family("subset_ok", AdminFamily::Desktops, AdminFamily::Workflows),
            with_preview_family("wider_no", AdminFamily::Workflows, AdminFamily::Desktops),
        ]
    });
    for (nth, (name, family, why)) in [
        ("narrow_ok", ApprovalFamily::AgentProfile, "never granted ⊂ desktops' grants: stricter, taken"),
        ("subset_ok", ApprovalFamily::Workflows, "[chat] ⊂ [chat, project]: stricter, taken"),
        ("wider_no", ApprovalFamily::Workflows, "desktops offers MORE grants than workflows: ignored, the computed family stands"),
    ]
    .into_iter()
    .enumerate()
    {
        r.call(name, json!({})).await;
        assert_eq!(card_count(r.port()), nth + 1);
        assert_eq!(card(r.port(), nth).family, family, "{why}");
    }
    assert_eq!(card(r.port(), 2).grant_options, grant_scopes(&["chat"]), "workflows' own grant options, never desktops' project scope");
}

/// a tier or adminFamily function that throws: the call is an error and run is never called
#[rt::test]
async fn a_throwing_tier_or_family_never_runs() {
    let ran = Rc::new(Cell::new(0));
    let counter = ran.clone();
    let r = with_tools(move |own| {
        let throwing = |name: &str, tier: PerCall<ToolArgs, Tier>, family: PerCall<ToolArgs, AdminFamily>| {
            let ran = counter.clone();
            let run = move |_: ToolArgs, _| {
                ran.set(ran.get() + 1);
                std::future::ready(Ok(Map::new()))
            };
            define_tool(
                OrquesterTool::new(spec(name, "Throws", no_input(), CHAT, tier), fixed(writes_in(own)), run)
                    .with_admin_family(family)
                    .with_approval(|_, _| async { Ok(text_preview("x", "x")) }),
            )
        };
        let no_tier = PerCall::ByCall(Rc::new(|_, _| Err(rt::Error::new("the record could not be read"))));
        let no_family = PerCall::ByCall(Rc::new(|_, _| Err(rt::Error::new("no family"))));
        vec![throwing("throws_tier", no_tier, AdminFamily::Desktops.into()), throwing("throws_family", Tier::Admin.into(), no_family)]
    });
    for name in ["throws_tier", "throws_family"] {
        // A thrown non-ToolError is INTERNAL, its text never echoed.
        let message = refused(&r.call(name, json!({})).await, "INTERNAL");
        assert!(!rt::re!(r"could not be read|no family").test(&message), "{name}: {message}");
    }
    assert_eq!(ran.get(), 0, "run never called");
    assert_eq!(card_count(r.port()), 0, "and no card opened");
}

/// a caller with no canonical project of its own is never offered a grant (findGrant would never honour it)
#[rt::test]
async fn a_caller_without_a_project_is_offered_no_grant() {
    let r = plain();
    let homeless = ThreadCaller { project_path: String::new(), workspace: String::new(), ..r.caller() };
    r.call_as("open_desktop", json!({ "command": "xterm" }), homeless).await;
    let shown = card(r.port(), 0);
    assert_eq!(shown.grant_options, []);
    assert_eq!(shown.caller_project_path, "");
    assert_eq!(r.port().grant_queries.borrow().len(), 0, "no grant can match without an own project: findGrant is skipped");
}

/// a cancelled card says why: a restart withdraws it (call again later), a closed chat ends it
#[rt::test]
async fn a_cancelled_card_says_why() {
    let r = with_port(FakeApprovalPort::answering(cancelled(Some(ApprovalCancelReason::Restarting))));
    assert_matches_re!(refused(&r.call("open_desktop", json!({ "command": "xterm" })).await, "CANCELLED"), r"restarting");
    r.port().answer_with(cancelled(Some(ApprovalCancelReason::Closed)));
    assert_matches_re!(message(&r.call("open_desktop", json!({ "command": "xterm" })).await), r"closed");
    assert_eq!(r.ran(), 0);
}

/// the card carries what the port re-checks: pending temp projects and a workflow-referenced prompt
#[rt::test]
async fn the_card_carries_what_the_port_re_checks() {
    let pending = || vec![PendingProject { workspace: "acme".into() }];
    let r = with_tools(move |own| {
        vec![define_tool(
            OrquesterTool::new(
                spec("wf_pending", "Workflow with a temp project", no_input(), CHAT, Tier::Admin),
                fixed(ScopeClaim { pending_projects: Some(pending()), ..writes_in(own) }),
                |_: ToolArgs, _| async { Ok(Map::new()) },
            )
            .with_admin_family(AdminFamily::Workflows)
            .with_approval(|_, _| async { Ok(ApprovalPreview { workflow_referenced_prompt: Some(true), ..text_preview("Create", "a workflow") }) }),
        )]
    });
    r.call("wf_pending", json!({})).await;
    let shown = card(r.port(), 0);
    assert_eq!(shown.pending_projects, Some(pending()));
    assert_eq!(shown.workflow_referenced_prompt, Some(true));
    assert_eq!(shown.grant_options, []);
}

/// a grant is re-checked on the refreshed caller: no longer full-access → refused, nothing runs
#[rt::test]
async fn a_grant_is_re_checked_on_the_refreshed_caller() {
    let r = rig(Over { refresh_caller: refresh(|before| before.runtime_mode = RuntimeMode::Auto), ..Default::default() });
    r.port().grant(granting("desktops", "project", &r.own(), None));
    let result = r.call("open_desktop", json!({ "command": "xterm" })).await;
    assert_matches_re!(refused(&result, "PERMISSION_DENIED"), r"Full access");
    assert_eq!(card_count(r.port()), 0);
    assert_eq!(r.ran(), 0);
}
