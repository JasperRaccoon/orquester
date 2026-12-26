//! Port of apps/daemon/src/mcp/tools/sessions.test.ts
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadItem, ThreadMessageRole};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::result_bytes;
use orq_mcp_3::mcp::fixtures::{self, chat_summary, shell_summary, stamp};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, bus_event};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, Audience, CallContext, CallTurn, NowFn, ScopeContext, ToolCaller};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use orq_mcp_tools_3::mcp::tools::sessions::sessions_family;
use orq_mcp_tools_4::mcp::tools::catalog::catalog_family;
use orq_mcp_tools_5::mcp::tools::messages::create_session_tool;
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Map, Value};
use rt::promise::{Deferred, after_microtasks};
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Promise, Result, date, fs, time};
use serde::Serialize;
use serde_json::json;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

const SESSIONS: &str = "/api/sessions";
const SESSION: &str = "/api/sessions/c1";
const THREAD: &str = "/api/sessions/c1/thread";
const PROFILES: &str = "/api/session-profiles";
const CONVERSATIONS: &str = "/api/agents/conversations";
const DIFF: &str = "/api/sessions/c1/turns/2/diff";

// --- Fixtures as JSON, each with TS's `over` spread on it ---

fn with(base: impl Serialize, over: Value) -> Value {
    let mut base = json::to_value(&base);
    json::spread(base.as_object_mut().unwrap(), &over);
    base
}

fn chat(over: Value) -> Value {
    with(chat_summary(), over)
}

fn shell() -> Value {
    json::to_value(&shell_summary())
}

fn snapshot(over: Value) -> Value {
    with(fixtures::snapshot(), over)
}

fn head(over: Value) -> Value {
    with(fixtures::head(), over)
}

fn turn(over: Value) -> Value {
    with(fixtures::turn(), over)
}

fn message(role: ThreadMessageRole, text: &str, over: Value) -> Value {
    with(ThreadItem::from(fixtures::message(role, text)), over)
}

fn activity(kind: &str, payload: Value, over: Value) -> Value {
    with(ThreadItem::from(fixtures::activity(kind, payload)), over)
}

/// The summary of a chat in turn `id`.
fn running(id: &str, started: i64) -> Value {
    chat(json!({ "chatSessionStatus": "running", "latestTurn": { "turnId": id, "state": "running", "startedAt": stamp(started), "completedAt": null } }))
}

// --- The fake routes every test shares ---

fn registry() -> Value {
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
        { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" } },
        { "id": "grok", "kind": "agent", "name": "Grok Build", "bin": ["grok"], "enabled": false, "installState": "idle", "chat": { "adapter": "grok" } }
    ] })
}

fn providers() -> Value {
    json!({ "hostInstanceId": "h", "providers": [{ "id": "claude", "refIds": ["claude"], "installed": true, "version": "2", "status": "ready",
        "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [],
        "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
            "compaction": { "type": "slash-command", "command": "/compact" } },
        "models": [
            { "slug": "default", "name": "Default", "isDefault": true, "capabilities": { "optionDescriptors": [
                { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] }
            ] } },
            { "slug": "haiku", "name": "Haiku", "capabilities": null },
            // Not the default, and it takes options: an options-only change on it must keep it. (haiku takes none.)
            { "slug": "opus", "name": "Opus", "capabilities": { "optionDescriptors": [
                { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "low", "label": "Low" }, { "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] },
                { "id": "thinking", "label": "Thinking", "type": "boolean" }
            ] } }
        ] }] })
}

fn accounts() -> Value {
    json!({ "accounts": [
        { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) },
        { "id": "acc-2", "agent": "codex", "label": "e@x.io", "email": "e@x.io", "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }
    ], "defaults": { "claude": "acc-1", "codex": "acc-2", "grok": null } })
}

/// `GET /api/session-profiles`: two profiles, one ready for Claude, one whose Claude preparation failed.
fn profiles() -> Value {
    json!({ "profiles": [
        { "id": "prof-1", "name": "Video", "description": "Editing kit", "revision": "2", "preparation": [
            { "agent": "claude", "state": "ready", "updatedAt": stamp(0) },
            { "agent": "codex", "state": "not-prepared", "reason": "Agent Profiles are not supported for Codex yet.", "updatedAt": stamp(0) }
        ] },
        { "id": "prof-2", "name": "Ops", "description": "", "revision": "1", "preparation": [
            { "agent": "claude", "state": "failed", "reason": "The MCP server \"pager\" has no command.", "updatedAt": stamp(0) }
        ] }
    ], "errors": [] })
}

fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

fn ok(body: Value) -> DaemonResponse {
    reply(200, body)
}

fn accepted(seq: i64) -> DaemonResponse {
    ok(json!({ "seq": seq }))
}

fn no_route() -> DaemonResponse {
    reply(404, json!({ "code": "NOT_FOUND", "message": "no route" }))
}

/// One turn of the event loop (TS: `setImmediate`). The tools run on in-process fakes, so a single yield parks one wherever it waits.
async fn next_turn() {
    after_microtasks(50).await;
}

/// What these tests hand a tool: the daemon API, the call's signal and clock.
#[derive(Clone)]
struct ToolContext {
    api: Rc<FakeDaemonApi>,
    signal: AbortSignal,
    now: NowFn,
}

impl ToolContext {
    /// An external caller's context (full trust), as the executor builds it for `/mcp`.
    fn external(&self) -> CallContext {
        let base = ScopeContext { api: self.api.clone(), signal: self.signal.clone(), now: self.now.clone(), caller: ToolCaller::External };
        CallContext::new(base, CallTurn::external())
    }
}

struct Harness {
    _root: TempDir,
    api: Rc<FakeDaemonApi>,
    ctx: ToolContext,
    project_path: String,
}

async fn harness(sessions: Vec<Value>, snap: Value) -> Harness {
    let root = temp_dir("mcp-sess-");
    let project_path = root.join("acme/api");
    fs::mkdir(&project_path, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(root.path());
    api.on(DaemonMethod::Get, SESSIONS, ok(sessions.into_iter().map(|session| place(&project_path, session)).collect()))
        .on(DaemonMethod::Get, THREAD, thread(&project_path, snap))
        .on(DaemonMethod::Get, "/api/registry", ok(registry()))
        .on(DaemonMethod::Get, "/api/agent/providers", ok(providers()))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(accounts()))
        .on(
            DaemonMethod::Get,
            "/api/sessions/c1/lineage",
            ok(json!({ "sessionId": "c1", "lineage": null, "parent": null, "children": [], "pendingMerges": [] })),
        );
    let now = date::parse_ms("2026-09-22T12:00:00.000Z").unwrap();
    let ctx = ToolContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(move || now) };
    Harness { _root: root, api, ctx, project_path }
}

async fn plain() -> Harness {
    harness(vec![chat(json!({})), shell()], snapshot(json!({}))).await
}

fn place(project_path: &str, session: Value) -> Value {
    with(session, json!({ "projectPath": project_path, "cwd": project_path }))
}

fn thread(project_path: &str, snap: Value) -> DaemonResponse {
    let head = place(project_path, snap["head"].clone());
    ok(json!({ "kind": "snapshot", "thread": with(snap, json!({ "head": head })) }))
}

impl Harness {
    fn thread(&self, snap: Value) -> DaemonResponse {
        thread(&self.project_path, snap)
    }

    fn on(&self, method: DaemonMethod, path: &str, response: DaemonResponse) {
        self.api.on(method, path, response);
    }

    fn count(&self, method: DaemonMethod) -> usize {
        self.api.calls.borrow().iter().filter(|call| call.method == method).count()
    }

    fn posts(&self) -> usize {
        self.count(DaemonMethod::Post)
    }

    /// No PUT, no POST.
    fn wrote_nothing(&self) -> bool {
        self.posts() + self.count(DaemonMethod::Put) == 0
    }

    fn asked(&self, path: &str) -> bool {
        self.api.calls.borrow().iter().any(|call| call.path == path)
    }

    /// The bodies `method path` was sent, in order.
    fn bodies(&self, method: DaemonMethod, path: &str) -> Vec<Value> {
        let calls = self.api.calls.borrow();
        calls.iter().filter(|call| call.method == method && call.path == path).map(|call| call.body.clone().unwrap()).collect()
    }

    /// The body of the latest `POST /api/sessions`.
    fn last_create(&self) -> Value {
        self.bodies(DaemonMethod::Post, SESSIONS).pop().unwrap()
    }

    /// The bodies posted to a chat command, without their minted commandId.
    fn command_bodies(&self, name: &str) -> Vec<Value> {
        let mut bodies = self.bodies(DaemonMethod::Post, &format!("{SESSION}/{name}"));
        for body in &mut bodies {
            let command_id = json::delete(body.as_object_mut().unwrap(), "commandId");
            assert!(command_id.is_some_and(|id| id.is_string()));
        }
        bodies
    }

    /// The queries of the diff reads, in order.
    fn diff_queries(&self) -> Vec<Value> {
        let calls = self.api.calls.borrow();
        calls.iter().filter(|call| call.path.ends_with("/diff")).map(|call| json::to_value(&call.query)).collect()
    }

    /// `POST /api/sessions` answering a chat tab, with `over` made of the body.
    fn on_create(&self, over: impl Fn(&Value) -> Value + 'static) {
        self.api.on_fn(DaemonMethod::Post, SESSIONS, move |call| Ok(ok(chat(over(call.body.as_ref().unwrap())))));
    }

    fn list(&self, args: Value) -> Promise<Result<Answer>> {
        run("list_sessions", args, &self.ctx)
    }

    /// create_session in `acme/api`, in Full access, with `args` over that.
    fn create(&self, args: Value) -> Promise<Result<Answer>> {
        run("create_session", with(json!({ "project": "acme/api", "agent": "claude", "runtimeMode": "full-access" }), args), &self.ctx)
    }

    /// create_session resuming a conversation: no agent named.
    fn resume(&self, conversation_id: &str, over: Value) -> Promise<Result<Answer>> {
        let args = json!({ "project": "acme/api", "resume": { "conversationId": conversation_id }, "runtimeMode": "full-access" });
        run("create_session", with(args, over), &self.ctx)
    }

    /// update_session of `c1`, `force: false` unless `args` says otherwise.
    fn update(&self, args: Value) -> Promise<Result<Answer>> {
        run("update_session", with(json!({ "sessionId": "c1", "force": false }), args), &self.ctx)
    }

    fn get(&self, id: &str) -> Promise<Result<Answer>> {
        run("get_session", json!({ "sessionId": id }), &self.ctx)
    }

    /// list_agents, the catalog family's.
    fn agents(&self, args: Value) -> Promise<Result<Answer>> {
        let tool = catalog_family().iter().find(|tool| tool.name == "list_agents").unwrap().clone();
        run_tool(tool, args, self.ctx.external())
    }

    /// Spec §11: the six session controls are control_session actions now, called here by the action.
    fn control(&self, action: &str, id: &str) -> Promise<Result<Answer>> {
        run("control_session", json!({ "action": action, "sessionId": id }), &self.ctx)
    }

    fn stop_task(&self, id: &str, task_id: &str) -> Promise<Result<Answer>> {
        run("control_session", json!({ "action": "stop_task", "sessionId": id, "taskId": task_id }), &self.ctx)
    }

    fn revert(&self, keep_turns: i64) -> Promise<Result<Answer>> {
        revert(&self.ctx, keep_turns)
    }

    fn diff(&self, args: Value) -> Promise<Result<Answer>> {
        run("get_turn_diff", with(json!({ "sessionId": "c1" }), args), &self.ctx)
    }
}

// --- The tools ---

type Answer = Map<String, Value>;

fn tool(name: &str) -> AnyOrquesterTool {
    // create_session is the conversation family's (messages.rs); its external path is the pre-catalog tool's, ported.
    if name == "create_session" {
        return create_session_tool();
    }
    sessions_family().iter().find(|tool| tool.name == name).unwrap().clone()
}

fn run_tool(tool: AnyOrquesterTool, args: Value, ctx: CallContext) -> Promise<Result<Answer>> {
    let Value::Object(args) = args else { panic!("arguments are an object") };
    rt::spawn(async move { Ok(tool.run(args, ctx).await?.as_object().unwrap().clone()) })
}

fn run(name: &str, args: Value, ctx: &ToolContext) -> Promise<Result<Answer>> {
    run_tool(tool(name), args, ctx.external())
}

fn revert(ctx: &ToolContext, keep_turns: i64) -> Promise<Result<Answer>> {
    run("control_session", json!({ "action": "rewind", "sessionId": "c1", "keepTurns": keep_turns }), ctx)
}

async fn refusal(call: Promise<Result<Answer>>) -> ToolError {
    call.await.expect_err("refused").downcast_ref::<ToolError>().expect("a ToolError").clone()
}

async fn code(call: Promise<Result<Answer>>) -> String {
    refusal(call).await.code
}

/// The fields `keys` of each of the answer's sessions.
fn sessions(r: &Answer, keys: &[&str]) -> Value {
    let session = |session: &Value| -> Value { keys.iter().map(|key| session[key].clone()).collect() };
    r["sessions"].as_array().unwrap().iter().map(session).collect()
}

/// list_sessions: kind filter, project filter, attention ordering
#[rt::test]
async fn list_sessions_kind_filter_project_filter_attention_ordering() {
    // Tab orders are unique per project (the daemon assigns max+1), so the third tab is order 3.
    let waiting = chat(json!({ "id": "c9", "order": 3, "hasPendingUserInput": true,
        "activity": { "state": "waiting", "attention": "needs-input", "lastOutputAt": null, "needsAttentionAt": stamp(9) } }));
    let h = harness(vec![chat(json!({})), shell(), waiting], snapshot(json!({}))).await;
    let all = h.list(json!({ "kind": "all", "attention": false })).await.unwrap();
    assert_eq!(sessions(&all, &["id", "kind"]), json!([["c1", "chat"], ["t1", "terminal"], ["c9", "chat"]]));
    let chats = h.list(json!({ "kind": "chat", "attention": false, "project": "acme/api" })).await.unwrap();
    assert_eq!(sessions(&chats, &["id"]), json!([["c1"], ["c9"]]));
    let query = h.api.calls.borrow().iter().rfind(|call| call.path == SESSIONS).unwrap().query.clone();
    assert_eq!(json::to_value(&query), json!({ "projectPath": h.project_path }));
    let attention = h.list(json!({ "kind": "all", "attention": true })).await.unwrap();
    assert_eq!(sessions(&attention, &["id", "reason"]), json!([["c9", "question"], ["c1", "completed"]]));
}

/// no session tool reads an empty string as omitted: an empty project, agent, model or cwd is refused, never a default
#[rt::test]
async fn no_session_tool_reads_an_empty_string_as_omitted() {
    let h = plain().await;
    // list_sessions refuses an empty project the way wait_for_session does, never "every project".
    for project in ["", "  "] {
        assert_eq!(code(h.list(json!({ "project": project, "kind": "all", "attention": false }))).await, "PROJECT_NOT_FOUND");
    }
    assert!(!h.asked(SESSIONS), "nothing was listed");
    // The schema refuses an empty agent, model or cwd: each would otherwise fall back to the default one.
    let refuses = |name: &str, args: Value, field: &str| {
        let error = zod::mcp::object_from_shape(&tool(name).input).safe_parse(&args).expect_err(&format!("{name}.{field}: \"\""));
        let paths: Vec<String> = error.issues.iter().map(|issue| issue.path.iter().map(ToString::to_string).collect::<Vec<_>>().join(".")).collect();
        assert_eq!(paths, [field], "{name}.{field}");
    };
    refuses("create_session", json!({ "project": "acme/api", "agent": "" }), "agent");
    refuses("create_session", json!({ "project": "acme/api", "agent": "claude", "model": "" }), "model");
    refuses("create_session", json!({ "project": "acme/api", "agent": "claude", "cwd": "" }), "cwd");
    refuses("update_session", json!({ "sessionId": "c1", "model": "" }), "model");
    // An empty accountId reaches the account check, which names the valid ones.
    assert_eq!(code(h.create(json!({ "accountId": "" }))).await, "INVALID_ARGUMENT");
    assert_eq!(code(h.update(json!({ "accountId": "" }))).await, "INVALID_ARGUMENT");
    assert_eq!(h.count(DaemonMethod::Get), h.api.calls.borrow().len(), "nothing was created or changed");
}

/// get_session returns a detail for a chat and a view for a terminal; unknown id errors
#[rt::test]
async fn get_session_returns_a_detail_for_a_chat_and_a_view_for_a_terminal() {
    let h = plain().await;
    assert_eq!(h.get("c1").await.unwrap()["session"]["chat"]["model"], "claude-fable-5-1[1m]");
    assert_eq!(h.get("t1").await.unwrap()["session"]["kind"], "terminal");
    assert_eq!(code(h.get("zz")).await, "SESSION_NOT_FOUND");
}

/// create_session validates everything up front and posts the GUI's body (claude, then a resume)
#[rt::test]
async fn create_session_posts_the_guis_body() {
    let h = plain().await;
    h.on_create(|body| json!({ "id": "c1", "refId": body["refId"] }));
    let args = json!({ "model": "default", "options": { "effort": "high" }, "runtimeMode": "approval-required", "accountId": "acc-1", "title": "Fixer" });
    assert_eq!(h.create(args).await.unwrap()["session"]["id"], "c1");
    assert_eq!(
        h.last_create(),
        json!({ "kind": "agent-chat", "refId": "claude", "projectPath": h.project_path, "cwd": h.project_path, "title": "Fixer", "accountId": "acc-1",
            "chat": { "accountId": "acc-1", "modelSelection": { "model": "default", "options": [{ "id": "effort", "value": "high" }] },
                "runtimeMode": "approval-required", "unattended": true } })
    );
    let earlier = json!({ "id": "conv-1", "agentRefId": "claude", "title": "Earlier", "updatedAt": stamp(1), "home": "account", "accountId": "acc-1" });
    h.on(DaemonMethod::Get, CONVERSATIONS, ok(json!({ "conversations": [earlier] })));
    h.api.calls.take();
    h.resume("conv-1", json!({})).await.unwrap();
    let resumed = &h.bodies(DaemonMethod::Post, SESSIONS)[0];
    assert_eq!((&resumed["refId"], &resumed["title"], &resumed["accountId"]), (&json!("claude"), &json!("Earlier"), &json!("acc-1")));
    assert_eq!(resumed["chat"]["resume"], json!({ "home": "account", "conversationId": "conv-1" }));
}

/// create_session profile (Agent Profiles §5.5): by id or case-insensitive name, sent as profileId on an unattended launch; omitted = Global
#[rt::test]
async fn create_session_profile_by_id_or_name_omitted_is_global() {
    let h = plain().await;
    h.on(DaemonMethod::Get, PROFILES, ok(profiles()));
    h.on_create(|body| json!({ "id": "c1", "profileId": body.get("profileId") }));
    let by_name = h.create(json!({ "profile": "VIDEO" })).await.unwrap();
    assert_eq!(h.last_create()["profileId"], "prof-1");
    assert_eq!(h.last_create()["chat"]["unattended"], true);
    assert_eq!(by_name["profile"], json!({ "id": "prof-1", "name": "Video" }));
    h.create(json!({ "profile": "prof-2" })).await.unwrap();
    assert_eq!(h.last_create()["profileId"], "prof-2");
    let global = h.create(json!({})).await.unwrap();
    assert_eq!(h.last_create().get("profileId"), None, "omitted: Global");
    assert_eq!(h.last_create()["chat"]["unattended"], true, "every tool launch is unattended");
    assert_eq!(global["profile"], Value::Null);
}

/// create_session profile refusals: unknown → PROFILE_NOT_FOUND before any create; not ready / unsupported → the daemon's refusal naming the profile, never Global
#[rt::test]
async fn create_session_profile_refusals() {
    let h = plain().await;
    h.on(DaemonMethod::Get, PROFILES, ok(profiles()));
    let e = refusal(h.create(json!({ "profile": "Nope" }))).await;
    assert_eq!(e.code, "PROFILE_NOT_FOUND");
    assert!(e.message.contains("No Agent Profile \"Nope\". Profiles: \"Video\", \"Ops\""), "{}", e.message);
    assert_eq!(h.posts(), 0, "nothing created");
    let refused = |code: &str, message: &str| reply(400, json!({ "code": code, "message": message }));
    h.on(DaemonMethod::Post, SESSIONS, refused("PROFILE_NOT_READY", "The MCP server \"pager\" has no command."));
    let e = refusal(h.create(json!({ "profile": "Ops" }))).await;
    assert_eq!(e.code, "PROFILE_NOT_READY");
    let said = "Agent Profile \"Ops\" could not be used, so no chat was opened: The MCP server \"pager\" has no command.";
    assert!(e.message.starts_with(said), "{}", e.message);
    h.on(DaemonMethod::Post, SESSIONS, refused("PROFILE_UNSUPPORTED_AGENT", "Agent Profiles are not supported for Claude yet."));
    assert_eq!(code(h.create(json!({ "profile": "Video" }))).await, "PROFILE_UNSUPPORTED_AGENT");
    // A daemon that cannot list profiles: a named profile is refused, never launched as Global.
    h.on(DaemonMethod::Get, PROFILES, no_route());
    assert_eq!(code(h.create(json!({ "profile": "Video" }))).await, "UNAVAILABLE");
}

/// create_session: a create that fails with the daemon or its service down says the chat may exist and to check list_sessions; a refusal does not
#[rt::test]
async fn a_create_that_fails_with_the_daemon_down_says_the_chat_may_exist() {
    let h = plain().await;
    h.on(DaemonMethod::Post, SESSIONS, reply(503, json!({ "message": "upstream down" })));
    let e = refusal(h.create(json!({}))).await;
    assert_eq!(e.code, "HOST_UNAVAILABLE");
    assert!(e.message.ends_with("may have been opened anyway: check list_sessions before retrying."), "{}", e.message);
    h.on(DaemonMethod::Post, SESSIONS, reply(400, json!({ "code": "INVALID_ARGUMENT", "message": "bad cwd" })));
    let e = refusal(h.create(json!({}))).await;
    assert_eq!(e.code, "INVALID_ARGUMENT");
    assert!(!e.message.contains("list_sessions"), "{}", e.message);
}

/// get_session and list_sessions report each chat's Agent Profile ({id, name}, or null for Global); list_agents lists the profiles with per-agent readiness
#[rt::test]
async fn each_chats_agent_profile_and_the_profiles_readiness() {
    let tabs = vec![chat(json!({ "profileId": "prof-1" })), chat(json!({ "id": "c2", "order": 3, "profileId": null })), shell()];
    let h = harness(tabs, snapshot(json!({}))).await;
    h.on(DaemonMethod::Get, PROFILES, ok(profiles()));
    let video = json!({ "id": "prof-1", "name": "Video" });
    assert_eq!(h.get("c1").await.unwrap()["session"]["chat"]["profile"], video);
    let list = h.list(json!({ "kind": "all", "attention": false })).await.unwrap();
    let profile_of = |session: &Value| (session["id"].as_str().unwrap().to_owned(), session.get("chat").and_then(|chat| chat.get("profile")).cloned());
    let listed: Vec<_> = list["sessions"].as_array().unwrap().iter().map(profile_of).collect();
    assert_eq!(listed, [("c1".to_owned(), Some(video)), ("t1".to_owned(), None), ("c2".to_owned(), Some(Value::Null))]);
    let agents = h.agents(json!({ "includeLegacy": false })).await.unwrap();
    assert_eq!(
        agents["profiles"],
        json!([
            { "id": "prof-1", "name": "Video", "description": "Editing kit", "agents": { "claude": "ready", "codex": "not-prepared" },
                "reasons": { "codex": "Agent Profiles are not supported for Codex yet." } },
            { "id": "prof-2", "name": "Ops", "agents": { "claude": "failed" }, "reasons": { "claude": "The MCP server \"pager\" has no command." } }
        ])
    );
    let claude_only = h.agents(json!({ "agent": "claude", "includeLegacy": false })).await.unwrap();
    let agents: Value = claude_only["profiles"].as_array().unwrap().iter().map(|profile| profile["agents"].clone()).collect();
    assert_eq!(agents, json!([{ "claude": "ready" }, { "claude": "failed" }]), "narrowed to the agent asked about");
    h.on(DaemonMethod::Get, PROFILES, no_route());
    assert!(!h.agents(json!({ "includeLegacy": false })).await.unwrap().contains_key("profiles"), "an older daemon: no profiles field");
    assert_eq!(h.get("c1").await.unwrap()["session"]["chat"]["profile"], json!({ "id": "prof-1" }), "names unknown: by id alone");
}

/// create_session resume: a system-home row never forces System, a mismatched agent is refused
#[rt::test]
async fn a_resumed_system_home_row_never_forces_system() {
    let h = plain().await;
    h.on_create(|body| json!({ "id": "c1", "refId": body["refId"] }));
    let rows = json!({ "conversations": [
        { "id": "conv-sys", "agentRefId": "claude", "title": "", "updatedAt": stamp(1), "home": "system" },
        { "id": "conv-acc", "agentRefId": "codex", "title": "Earlier", "updatedAt": stamp(3), "home": "account", "accountId": "acc-2" }
    ] });
    h.on(DaemonMethod::Get, CONVERSATIONS, ok(rows));
    h.resume("conv-sys", json!({})).await.unwrap();
    // Every managed home sees the system transcripts, so the family default (what the GUI's chip pre-selects) may resume it.
    let sent = h.last_create();
    assert_eq!((sent.get("accountId"), sent["chat"].get("accountId")), (None, None));
    assert_eq!(sent["chat"]["resume"], json!({ "home": "system", "conversationId": "conv-sys" }));
    h.resume("conv-sys", json!({ "accountId": "system" })).await.unwrap();
    assert_eq!(h.last_create()["accountId"], "system");
    let before = h.posts();
    assert_eq!(code(h.resume("conv-acc", json!({ "agent": "claude" }))).await, "INVALID_ARGUMENT");
    assert_eq!(h.posts(), before, "nothing was created");
}

/// create_session cwd: resolved against the project, and it must be an existing directory inside the sandbox
#[rt::test]
async fn create_session_cwd_is_an_existing_directory_inside_the_sandbox() {
    let h = plain().await;
    let src = format!("{}/src", h.project_path);
    fs::mkdir(&src, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&format!("{}/README.md", h.project_path), "x").await.unwrap();
    h.on_create(|_| json!({}));
    for cwd in ["src", &src] {
        h.create(json!({ "cwd": cwd })).await.unwrap();
        assert_eq!(h.last_create()["cwd"], *src);
    }
    let posts = h.posts();
    for (cwd, refused) in [("missing", "INVALID_ARGUMENT"), ("README.md", "INVALID_ARGUMENT"), ("../../..", "PATH_NOT_ALLOWED")] {
        assert_eq!(code(h.create(json!({ "cwd": cwd }))).await, refused, "{cwd}");
    }
    assert_eq!(h.posts(), posts, "nothing was created");
}

/// create_session refusals: unknown project, disabled agent, bad model, wrong-family account, cwd escape, unknown conversation, session cap
#[rt::test]
async fn create_session_refusals() {
    let h = plain().await;
    assert_eq!(code(h.create(json!({ "project": "acme/nope" }))).await, "PROJECT_NOT_FOUND");
    assert_eq!(code(h.create(json!({ "model": "gpt-9" }))).await, "INVALID_ARGUMENT");
    assert_eq!(code(h.create(json!({ "accountId": "acc-2" }))).await, "INVALID_ARGUMENT");
    h.on(DaemonMethod::Get, CONVERSATIONS, ok(json!({ "conversations": [] })));
    assert_eq!(code(h.resume("missing", json!({ "agent": "claude" }))).await, "INVALID_ARGUMENT");
    let many = (0..24).map(|i| chat(json!({ "id": format!("c{i}") }))).collect();
    let full = harness(many, snapshot(json!({}))).await;
    assert_eq!(code(full.create(json!({}))).await, "SESSION_BUSY");
    assert_eq!(h.posts(), 0, "nothing was created");
}

/// create_session: a read that fails after the create names the created session, so a retry does not open a second one
#[rt::test]
async fn a_read_that_fails_after_the_create_names_the_created_session() {
    let h = plain().await;
    h.on_create(|_| json!({}));
    let restarting = json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting. Retry the same commandId.", "detail": { "retryAfterMs": 500 } });
    h.on(DaemonMethod::Get, THREAD, reply(503, json!({ "error": restarting })));
    let e = refusal(h.create(json!({}))).await;
    assert_eq!(e.code, "HOST_UNAVAILABLE", "the read's own code");
    assert_eq!(e.detail, Some(json!({ "sessionId": "c1", "created": true, "retryAfterMs": 500 })));
    // A thrown failure keeps its safe INTERNAL message (logged, never echoed) and still names the created session.
    h.api.on_fn(DaemonMethod::Get, THREAD, |_| Err(Error::new("socket hang up /var/lib/orquester/daemon/agent-host.sock")));
    let e = refusal(h.create(json!({}))).await;
    assert_eq!(e.code, "INTERNAL");
    assert_eq!(e.detail, Some(json!({ "sessionId": "c1", "created": true })));
    assert!(!e.message.contains("agent-host.sock"));
    assert_eq!(h.bodies(DaemonMethod::Post, SESSIONS).len(), 2, "one create per call: the tool never retries it");
}

/// create_session: a failed read's own detail can never hide which tab was created — sessionId and created:true win a key clash
#[rt::test]
async fn a_failed_reads_detail_never_hides_which_tab_was_created() {
    let h = plain().await;
    h.on_create(|_| json!({}));
    let detail = json!({ "retryAfterMs": 250, "created": false, "sessionId": "some-other-tab" });
    let restarting = json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting.", "detail": detail });
    h.on(DaemonMethod::Get, THREAD, reply(503, json!({ "error": restarting })));
    let e = refusal(h.create(json!({}))).await;
    assert_eq!(e.code, "HOST_UNAVAILABLE");
    assert_eq!(e.detail, Some(json!({ "retryAfterMs": 250, "sessionId": "c1", "created": true })));
}

/// update_session: one /mode body for model+effort+runtimeMode, rename via PUT, account via /account, no-ops skipped
#[rt::test]
async fn update_session_one_mode_body_rename_via_put_no_ops_skipped() {
    let h = plain().await;
    on_writes(&h, "New");
    let args = json!({ "title": "New", "model": "default", "options": { "effort": "medium" }, "runtimeMode": "auto", "accountId": "system" });
    let r = h.update(args).await.unwrap();
    assert_eq!(r["applied"], json!(["title", "model", "options", "runtimeMode"]));
    let mode = &h.command_bodies("mode")[0];
    assert_eq!(mode["modelSelection"], json!({ "model": "default", "options": [{ "id": "effort", "value": "medium" }] }));
    assert_eq!(mode["runtimeMode"], "auto");
    assert!(!h.asked("/api/sessions/c1/account"), "system → system is a no-op");
    assert_eq!(h.bodies(DaemonMethod::Put, SESSION)[0], json!({ "title": "New" }));
    h.api.calls.take();
    assert_eq!(h.update(json!({ "accountId": "acc-1" })).await.unwrap()["applied"], json!(["accountId"]));
    assert_eq!(h.command_bodies("account"), [json!({ "accountId": "acc-1" })]);
}

/// The rename, mode and account routes, all accepting.
fn on_writes(h: &Harness, title: &str) {
    h.on(DaemonMethod::Put, SESSION, ok(chat(json!({ "title": title }))));
    h.on(DaemonMethod::Post, "/api/sessions/c1/mode", accepted(11));
    h.on(DaemonMethod::Post, "/api/sessions/c1/account", accepted(12));
}

/// update_session gates: busy without force, idle gate for accounts, opencode has no account, wrong family
#[rt::test]
async fn update_session_gates() {
    let h = harness(vec![running("t2", 2)], snapshot(json!({}))).await;
    h.on(DaemonMethod::Post, "/api/sessions/c1/mode", accepted(1));
    assert_eq!(code(h.update(json!({ "runtimeMode": "auto" }))).await, "SESSION_BUSY");
    h.update(json!({ "runtimeMode": "auto", "force": true })).await.unwrap();
    assert_eq!(code(h.update(json!({ "accountId": "acc-1", "force": true }))).await, "SESSION_BUSY");
    let oc = harness(vec![chat(json!({ "refId": "opencode" }))], snapshot(json!({}))).await;
    let (mut agents, mut known) = (registry(), providers());
    let agent = json!({ "id": "opencode", "kind": "agent", "name": "OpenCode", "bin": ["opencode"], "enabled": true, "installState": "idle",
        "chat": { "adapter": "opencode" } });
    agents["agents"].as_array_mut().unwrap().push(agent);
    let provider = with(&known["providers"][0], json!({ "id": "opencode", "refIds": ["opencode"] }));
    known["providers"].as_array_mut().unwrap().push(provider);
    oc.on(DaemonMethod::Get, "/api/registry", ok(agents));
    oc.on(DaemonMethod::Get, "/api/agent/providers", ok(known));
    // A known agent and universally valid system identity: only OpenCode's no-account guard can refuse this.
    assert_eq!(code(oc.update(json!({ "accountId": "system" }))).await, "INVALID_ARGUMENT");
    let idle = plain().await;
    assert_eq!(code(idle.update(json!({ "accountId": "acc-2" }))).await, "INVALID_ARGUMENT");
}

/// update_session during a turn: a call whose every field already holds its value is a no-op, not SESSION_BUSY
#[rt::test]
async fn update_session_that_changes_nothing_is_a_no_op_during_a_turn() {
    let head = head(json!({ "session": { "status": "running", "activeTurnId": "t2" },
        "modelSelection": { "model": "default", "options": [{ "id": "effort", "value": "high" }] } }));
    let h = harness(vec![running("t2", 2)], snapshot(json!({ "head": head }))).await;
    let args = json!({ "title": "Claude Code", "model": "default", "options": { "effort": "high" }, "runtimeMode": "full-access", "accountId": "system" });
    let r = h.update(args).await.unwrap();
    assert_eq!(r["applied"], json!([]));
    assert_eq!(r["session"]["id"], "c1");
    assert!(h.wrote_nothing());
    // A value that would change still restarts the agent, so it is still refused mid-turn.
    assert_eq!(code(h.update(json!({ "options": { "effort": "medium" } }))).await, "SESSION_BUSY");
}

/// update_session: an options-only change keeps the head's model and merges onto the head's options
#[rt::test]
async fn an_options_only_change_keeps_the_heads_model_and_options() {
    // "opus" is not the catalogue default: without the head's selection the model would silently become "default".
    let selection = json!({ "model": "opus", "options": [{ "id": "effort", "value": "low" }, { "id": "thinking", "value": true }] });
    let h = harness(vec![chat(json!({}))], snapshot(json!({ "head": head(json!({ "modelSelection": selection })) }))).await;
    h.on(DaemonMethod::Post, "/api/sessions/c1/mode", accepted(6));
    assert_eq!(h.update(json!({ "options": { "effort": "high" } })).await.unwrap()["applied"], json!(["options"]));
    let selection = json!({ "model": "opus", "options": [{ "id": "effort", "value": "high" }, { "id": "thinking", "value": true }] });
    assert_eq!(h.command_bodies("mode"), [json!({ "modelSelection": selection })]);
}

/// A goal as the summary names it.
fn summary_goal(status: &str, continuing: bool) -> Value {
    json!({ "goal": { "objective": "Make the build green", "status": status, "continuing": continuing } })
}
/// The goal as the thread snapshot holds it (the fold's goal, with the row's stamp).
fn thread_goal(status: &str) -> Value {
    json!({ "goal": { "objective": "Make the build green", "status": status, "updatedAt": stamp(3) } })
}
/// A thread whose head says t2 is running, with `over`.
fn mid_turn_snapshot(over: Value) -> Value {
    with(snapshot(json!({ "head": head(json!({ "session": { "status": "running", "activeTurnId": "t2" } })) })), over)
}

/// update_session: an account switch while a goal continues is refused with the host's advice before anything is written — mid-turn and between the goal's turns
#[rt::test]
async fn an_account_switch_while_a_goal_continues_is_refused() {
    let mid_turn = harness(vec![with(running("t2", 2), summary_goal("active", true))], mid_turn_snapshot(thread_goal("active"))).await;
    // Between two of the goal's turns: the latest one settled, the session ready, and the next turn is the provider's to start.
    let between = harness(vec![chat(summary_goal("active", true))], snapshot(thread_goal("active"))).await;
    for h in [mid_turn, between] {
        on_writes(&h, "Renamed");
        assert_eq!(code(h.update(json!({ "accountId": "acc-1" }))).await, "SESSION_BUSY");
        // Beside a rename and a forced permission change: still refused before the first write.
        let args = json!({ "title": "Renamed", "runtimeMode": "auto", "accountId": "acc-1", "force": true });
        assert_eq!(code(h.update(args)).await, "SESSION_BUSY");
        assert!(h.wrote_nothing());
    }
    // A goal that no longer continues (paused) is no bar: the host carries it to the new account's home.
    let paused = harness(vec![chat(summary_goal("paused", false))], snapshot(thread_goal("paused"))).await;
    paused.on(DaemonMethod::Post, "/api/sessions/c1/account", accepted(12));
    assert_eq!(paused.update(json!({ "accountId": "acc-1" })).await.unwrap()["applied"], json!(["accountId"]));
}

/// update_session: a summary still saying continuing after the goal was paused loses to the thread just read — the host needs an active goal to continue it
#[rt::test]
async fn a_stale_continuing_summary_loses_to_the_thread_just_read() {
    // Right after a `/goal pause`: the summary trails the host by up to one poll, the snapshot already holds the paused goal.
    let between = harness(vec![chat(summary_goal("active", true))], snapshot(thread_goal("paused"))).await;
    between.on(DaemonMethod::Post, "/api/sessions/c1/account", accepted(12));
    let r = between.update(json!({ "accountId": "acc-1" })).await.unwrap();
    assert_eq!(r["applied"], json!(["accountId"]), "no goal refusal: the switch applies");
    // Mid-turn, the same stale summary gets the plain turn refusals: the goal starts no next turn now.
    let mid_turn = harness(vec![with(running("t2", 2), summary_goal("active", true))], mid_turn_snapshot(thread_goal("paused"))).await;
    assert_eq!(code(mid_turn.update(json!({ "model": "haiku" }))).await, "SESSION_BUSY");
    assert_eq!(code(mid_turn.update(json!({ "accountId": "acc-1" }))).await, "SESSION_BUSY");
    assert!(mid_turn.wrote_nothing(), "mid-turn");
    // A thread with no goal at all (cleared, or a host that predates goals) wins over the summary the same way.
    let cleared = harness(vec![chat(summary_goal("active", true))], snapshot(json!({ "goal": null }))).await;
    cleared.on(DaemonMethod::Post, "/api/sessions/c1/account", accepted(13));
    assert_eq!(cleared.update(json!({ "accountId": "acc-1" })).await.unwrap()["applied"], json!(["accountId"]));
}

/// update_session: a goal an Orquester update holds refuses the switch with its own advice before anything is written; mid-turn, a mode change is told to wait
#[rt::test]
async fn a_goal_an_update_holds_refuses_the_switch() {
    // Goals §5.7: the host reports a held goal `paused` and continuing, and refuses the switch itself.
    let held = harness(vec![chat(summary_goal("paused", true))], snapshot(thread_goal("paused"))).await;
    on_writes(&held, "Renamed");
    for args in [json!({ "accountId": "acc-1" }), json!({ "title": "Renamed", "accountId": "acc-1" })] {
        assert_eq!(code(held.update(args)).await, "SESSION_BUSY");
    }
    assert!(held.wrote_nothing());
    // Its final turn still running: a held goal starts no next turn, so waiting helps: the plain turn advice.
    let final_turn = harness(vec![with(running("t2", 2), summary_goal("paused", true))], mid_turn_snapshot(thread_goal("paused"))).await;
    assert_eq!(code(final_turn.update(json!({ "runtimeMode": "auto" }))).await, "SESSION_BUSY");
    assert_eq!(code(final_turn.update(json!({ "accountId": "acc-1" }))).await, "SESSION_BUSY");
    assert!(final_turn.wrote_nothing(), "mid-turn");
}

/// update_session: a rename needs no catalogue entry; a write that fails mid-way reports only what landed
#[rt::test]
async fn a_rename_needs_no_catalogue_entry_and_a_failed_write_reports_what_landed() {
    let retired = harness(vec![chat(json!({ "refId": "retired-agent" }))], snapshot(json!({}))).await;
    retired.on(DaemonMethod::Put, SESSION, ok(chat(json!({ "title": "Renamed" }))));
    assert_eq!(retired.update(json!({ "title": "Renamed" })).await.unwrap()["applied"], json!(["title"]));
    let h = plain().await;
    h.on(DaemonMethod::Put, SESSION, ok(chat(json!({ "title": "New" }))));
    let reverting = json!({ "error": { "code": "COMMAND_REJECTED", "message": "The thread is being reverted." } });
    h.on(DaemonMethod::Post, "/api/sessions/c1/mode", reply(409, reverting));
    let e = refusal(h.update(json!({ "title": "New", "model": "haiku", "runtimeMode": "auto" }))).await;
    assert_eq!(e.code, "COMMAND_REJECTED");
    assert_eq!(e.detail, Some(json!({ "applied": ["title"] })));
}

/// interrupt_session names the running turn, and with none stops the background work; stop_session posts session/stop
#[rt::test]
async fn interrupt_names_the_running_turn_and_stop_posts_session_stop() {
    let settled = json!({ "turnId": "t2", "turnCount": 2, "requestedAt": stamp(2), "startedAt": stamp(2), "completedAt": stamp(3) });
    let live = json!({ "turnId": "t3", "turnCount": 3, "requestedAt": stamp(4), "startedAt": stamp(4), "completedAt": null, "state": "running" });
    let three = [turn(json!({})), turn(settled), turn(live)];
    let live_head = head(json!({ "session": { "status": "running", "activeTurnId": "t3" }, "turnCount": 3 }));
    let h = harness(vec![running("t2", 2), shell()], snapshot(json!({ "head": live_head, "turns": three }))).await;
    for name in ["interrupt", "session/stop"] {
        h.on(DaemonMethod::Post, &format!("{SESSION}/{name}"), accepted(7));
    }
    assert_eq!(h.control("interrupt", "c1").await.unwrap()["seq"], 7);
    assert_eq!(h.command_bodies("interrupt"), [json!({ "turnId": "t3" })]);
    assert_eq!(h.control("stop_process", "c1").await.unwrap()["seq"], 7);
    assert_eq!(h.command_bodies("session/stop"), [json!({})]);
    let over = three.map(|turn| with(turn, json!({ "state": "completed", "completedAt": stamp(5) })));
    let idle = harness(vec![chat(json!({}))], snapshot(json!({ "head": head(json!({ "turnCount": 3 })), "turns": over }))).await;
    idle.on(DaemonMethod::Post, "/api/sessions/c1/interrupt", accepted(9));
    idle.control("interrupt", "c1").await.unwrap();
    assert_eq!(idle.command_bodies("interrupt"), [json!({})], "no running turn → stop background work");
}

/// stop_task posts task/stop with the task id, and passes the host's refusal through
#[rt::test]
async fn stop_task_posts_the_task_id_and_passes_a_refusal_through() {
    let h = plain().await;
    h.on(DaemonMethod::Post, "/api/sessions/c1/task/stop", accepted(11));
    assert_eq!(h.stop_task("c1", "wvg2ao9ra").await.unwrap()["seq"], 11);
    assert_eq!(h.command_bodies("task/stop"), [json!({ "taskId": "wvg2ao9ra" })]);
    let whole = "A workflow's agents cannot be stopped one by one. Stop the whole workflow instead.";
    h.on(DaemonMethod::Post, "/api/sessions/c1/task/stop", reply(409, json!({ "error": { "code": "COMMAND_REJECTED", "message": whole } })));
    assert_eq!(code(h.stop_task("c1", "wvg2ao9ra:wf:1")).await, "COMMAND_REJECTED");
    let posts = h.posts();
    assert_eq!(code(h.stop_task("t1", "x")).await, "NOT_A_CHAT_SESSION");
    assert_eq!(h.posts(), posts, "a terminal tab is refused before anything is sent");
}

/// close_session sends the DELETE for the tab it names, chat or terminal, and refuses an unknown id without sending one
#[rt::test]
async fn close_sends_the_delete_for_the_tab_it_names() {
    let h = plain().await;
    h.on(DaemonMethod::Delete, SESSION, reply(204, Value::Null));
    h.on(DaemonMethod::Delete, "/api/sessions/t1", reply(204, Value::Null));
    for id in ["t1", "c1"] {
        assert_eq!(Value::Object(h.control("close", id).await.unwrap()), json!({ "closed": true, "sessionId": id }));
    }
    let deletes = || -> Vec<String> { h.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Delete).map(|call| call.path.clone()).collect() };
    assert_eq!(deletes(), ["/api/sessions/t1", SESSION]);
    assert_eq!(code(h.control("close", "zz")).await, "SESSION_NOT_FOUND");
    assert_eq!(deletes().len(), 2, "no DELETE for an unknown id");
    // A DELETE the daemon refuses is its answer, never a { closed: true }.
    h.on(DaemonMethod::Delete, SESSION, reply(409, json!({ "code": "SESSION_BUSY", "message": "The tab is being moved." })));
    let e = refusal(h.control("close", "c1")).await;
    assert_eq!((e.code.as_str(), e.message.as_str()), ("SESSION_BUSY", "The tab is being moved."));
}

/// compact_session posts exactly the compact command, returns its seq with the session, and passes a host refusal through
#[rt::test]
async fn compact_posts_exactly_the_compact_command() {
    let h = plain().await;
    h.on(DaemonMethod::Post, "/api/sessions/c1/compact", accepted(12));
    let r = h.control("compact", "c1").await.unwrap();
    assert_eq!((&r["seq"], &r["session"]["id"]), (&json!(12), &json!("c1")));
    assert_eq!(h.posts(), 1);
    assert_eq!(h.command_bodies("compact"), [json!({})]);
    assert_eq!(code(h.control("compact", "t1")).await, "NOT_A_CHAT_SESSION");
    let busy = json!({ "error": { "code": "COMPACTION_UNAVAILABLE", "message": "A turn is running." } });
    h.on(DaemonMethod::Post, "/api/sessions/c1/compact", reply(409, busy));
    let e = refusal(h.control("compact", "c1")).await;
    assert_eq!((e.code.as_str(), e.message.as_str()), ("COMPACTION_UNAVAILABLE", "A turn is running."));
}

/// Three settled turns, each opened by its own user message, with `over` (items, pending): the thread a rewind starts from.
fn three_turns(over: Value) -> Value {
    let turn = |n: i64| {
        turn(json!({ "turnId": format!("t{n}"), "turnCount": n, "userMessageId": format!("u{n}"), "requestedAt": stamp(n * 10), "startedAt": stamp(n * 10),
            "completedAt": stamp(n * 10 + 5) }))
    };
    let base = json!({ "head": head(json!({ "turnCount": 3 })), "turns": [turn(1), turn(2), turn(3)], "items": three_turn_rows() });
    snapshot(with(base, over))
}
/// Each turn's user message and reply, in order: u1 a1 u2 a2 u3 a3.
fn three_turn_rows() -> Vec<Value> {
    let rows = |n: i64| {
        let turn = format!("t{n}");
        let ask = message(ThreadMessageRole::User, &format!("ask {n}"), json!({ "id": format!("u{n}"), "turnId": turn }));
        [ask, message(ThreadMessageRole::Assistant, &format!("answer {n}"), json!({ "id": format!("a{n}"), "turnId": turn }))]
    };
    (1..=3).flat_map(rows).collect()
}

/// The thread after a rewind that kept `kept` turns, as the fold leaves it: those turns and their rows.
fn rewound(snap: &Value, kept: usize) -> Value {
    let turns = &snap["turns"].as_array().unwrap()[..kept];
    let kept_row = |item: &&Value| item["turnId"].is_null() || turns.iter().any(|turn| turn["turnId"] == item["turnId"]);
    let items: Vec<&Value> = snap["items"].as_array().unwrap().iter().filter(kept_row).collect();
    with(snap, json!({ "head": with(&snap["head"], json!({ "turnCount": kept })), "turns": turns, "items": items }))
}

/// The thread reads since the revert was posted.
struct RevertHost {
    first_read: Promise<()>,
    reads: Rc<Cell<usize>>,
}

/// The host behind a /revert: the thread reads `before` until the command is posted, then `after(n)` for the n-th read since (1-based):
/// the rewind's progress as the tool reads it.
fn revert_host(h: &Harness, before: &Value, after: impl Fn(usize) -> Result<DaemonResponse> + 'static) -> RevertHost {
    let (posted, reads, first_read) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0)), Deferred::new());
    let host = RevertHost { first_read: first_read.promise(), reads: reads.clone() };
    let post = posted.clone();
    h.api.on_fn(DaemonMethod::Post, "/api/sessions/c1/revert", move |_| {
        post.set(true);
        Ok(accepted(8))
    });
    let before = h.thread(before.clone());
    h.api.on_fn(DaemonMethod::Get, THREAD, move |_| {
        if !posted.get() {
            return Ok(before.clone());
        }
        reads.set(reads.get() + 1);
        let read = after(reads.get())?;
        first_read.resolve(());
        Ok(read)
    });
    host
}

/// A harness with one chat, its thread `before`.
async fn reverting(before: &Value) -> Harness {
    harness(vec![chat(json!({}))], before.clone()).await
}

/// revert_session returns the settled turn count and accepted command receipt
#[rt::test]
async fn revert_returns_the_settled_turn_count_and_the_receipt() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let after = h.thread(rewound(&before, 1));
    revert_host(&h, &before, move |_| Ok(after.clone()));
    let r = h.revert(1).await.unwrap();
    assert_eq!((&r["seq"], &r["session"]["chat"]["turnCount"]), (&json!(8), &json!(1)));
    assert_eq!(h.command_bodies("revert"), [json!({ "targetTurnCount": 1 })]);
}

/// revert_session does not lose a session event delivered during its read
#[rt::test(paused)]
async fn revert_does_not_lose_an_event_delivered_during_its_read() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let (still, after, api) = (h.thread(before.clone()), h.thread(rewound(&before, 0)), Rc::downgrade(&h.api));
    revert_host(&h, &before, move |read| {
        if read > 1 {
            return Ok(after.clone());
        }
        api.upgrade().unwrap().emit(&bus_event("session.updated", json!({ "id": "c1" })));
        Ok(still.clone())
    });
    let started = time::monotonic_ms();
    let r = h.revert(0).await.unwrap();
    assert_eq!(r["session"]["chat"]["turnCount"], 0);
    assert_eq!(time::monotonic_ms(), started, "the event, not the timed re-check");
}

/// revert_session ignores stale failure rows and reports a new adapter refusal
#[rt::test(paused)]
async fn revert_ignores_stale_failure_rows_and_reports_a_new_refusal() {
    let failed = |detail: &str, count: i64, turn: &str| {
        activity("checkpoint.revert.failed", json!({ "detail": detail, "turnCount": count }), json!({ "tone": "error", "turnId": turn }))
    };
    let mut items = three_turn_rows();
    items.push(failed("An earlier rewind failed.", 2, "t2"));
    let before = three_turns(json!({ "items": items }));
    let h = reverting(&before).await;
    let refused = failed("Cannot rewind: turn t2 is not in the transcript.", 1, "t3");
    items.push(refused.clone());
    let (still, after) = (h.thread(before.clone()), h.thread(with(&before, json!({ "items": items }))));
    let host = revert_host(&h, &before, move |read| Ok(if read > 1 { after.clone() } else { still.clone() }));
    let call = h.revert(1);
    host.first_read.await;
    next_turn().await;
    assert!(!call.is_settled(), "the stale row is not this rewind's");
    time::advance(1_000).await;
    let e = refusal(call).await;
    assert_eq!(e.code, "COMMAND_REJECTED");
    let reason = "Cannot rewind: turn t2 is not in the transcript.";
    assert_eq!(e.detail, Some(json!({ "seq": 8, "activityId": refused["id"], "reason": reason })));
}

/// revert_session reaches its ten-second deadline without reposting the command
#[rt::test(paused)]
async fn revert_reaches_its_deadline_without_reposting() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let still = h.thread(before.clone());
    let host = revert_host(&h, &before, move |_| Ok(still.clone()));
    let started = time::monotonic_ms();
    let call = revert(&ToolContext { now: Rc::new(time::now_ms), ..h.ctx.clone() }, 1);
    host.first_read.await;
    next_turn().await;
    time::advance(9_999).await;
    assert!(!call.is_settled(), "not before the deadline");
    let e = refusal(call).await;
    assert_eq!(time::monotonic_ms() - started, 10_000.0);
    assert_eq!(e.code, "SESSION_BUSY");
    assert_eq!(e.detail, Some(json!({ "seq": 8 })));
    assert_eq!(h.command_bodies("revert"), [json!({ "targetTurnCount": 1 })]);
}

/// revert_session wakes on a session update while the clock is held
#[rt::test(paused)]
async fn revert_wakes_on_a_session_update_while_the_clock_is_held() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let landed = Rc::new(Cell::new(false));
    let (now_landed, still, after) = (landed.clone(), h.thread(before.clone()), h.thread(rewound(&before, 1)));
    let host = revert_host(&h, &before, move |_| Ok(if now_landed.get() { after.clone() } else { still.clone() }));
    let started = time::monotonic_ms();
    let call = h.revert(1);
    host.first_read.await;
    next_turn().await;
    landed.set(true);
    h.api.emit(&bus_event("session.updated", json!({ "id": "c1" })));
    let r = call.await.unwrap();
    assert_eq!((&r["seq"], &r["session"]["chat"]["turnCount"]), (&json!(8), &json!(1)));
    assert_eq!(time::monotonic_ms(), started, "the event, not the timed re-check");
}

/// revert_session aborts a paused wait without another daemon read
#[rt::test(paused)]
async fn revert_aborts_a_paused_wait_without_another_read() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let still = h.thread(before.clone());
    let host = revert_host(&h, &before, move |_| Ok(still.clone()));
    let controller = AbortController::new();
    let call = revert(&ToolContext { signal: controller.signal(), ..h.ctx.clone() }, 1);
    host.first_read.await;
    next_turn().await;
    let reads = host.reads.get();
    controller.abort();
    let e = refusal(call).await;
    assert_eq!(e.code, "SESSION_BUSY");
    assert_eq!(e.detail, Some(json!({ "seq": 8 })));
    assert_eq!(host.reads.get(), reads);
}

/// revert_session reports a session closed during its wait with the receipt
#[rt::test(paused)]
async fn revert_reports_a_session_closed_during_its_wait() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let still = h.thread(before.clone());
    let host = revert_host(&h, &before, move |_| Ok(still.clone()));
    let call = h.revert(1);
    host.first_read.await;
    next_turn().await;
    h.api.emit(&bus_event("session.closed", json!({ "id": "c1" })));
    let e = refusal(call).await;
    assert_eq!(e.code, "SESSION_NOT_FOUND");
    assert_eq!(e.detail, Some(json!({ "seq": 8 })));
}

/// revert_session: a failure after the POST keeps its code and message and gains the seq — in the wait, and reading the detail after it
#[rt::test]
async fn a_failure_after_the_revert_post_gains_the_seq() {
    let before = three_turns(json!({}));
    let h = reverting(&before).await;
    let detail = json!({ "retryAfterMs": 500, "seq": 99 });
    let unavailable = reply(503, json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting.", "detail": detail } }));
    // The wait's own thread read fails.
    let answer = unavailable.clone();
    revert_host(&h, &before, move |_| Ok(answer.clone()));
    let e = refusal(h.revert(1)).await;
    assert_eq!((e.code.as_str(), e.message.as_str()), ("HOST_UNAVAILABLE", "The agent host is restarting."));
    assert_eq!(e.detail, Some(json!({ "retryAfterMs": 500, "seq": 8 })), "merged into the host's detail; the command's seq wins");
    // The rewind landed; reading the detail after it fails.
    let landed = h.thread(rewound(&before, 1));
    revert_host(&h, &before, move |read| Ok(if read == 1 { landed.clone() } else { unavailable.clone() }));
    let e = refusal(h.revert(1)).await;
    assert_eq!(e.code, "HOST_UNAVAILABLE");
    assert_eq!(e.detail.unwrap()["seq"], 8);
    // A thrown failure keeps its safe INTERNAL message (logged, never echoed), and the seq still rides it.
    revert_host(&h, &before, |_| Err(Error::new("socket hang up /var/lib/orquester/daemon/agent-host.sock")));
    let e = refusal(h.revert(1)).await;
    assert_eq!(e.code, "INTERNAL");
    assert!(!e.message.contains("agent-host.sock"));
    assert_eq!(e.detail, Some(json!({ "seq": 8 })));
}

/// revert_session refuses up front a target before the last settled compaction — the GUI's rule — and nothing is posted
#[rt::test]
async fn revert_refuses_a_target_before_the_last_settled_compaction() {
    let rows = three_turn_rows(); // u1 a1 u2 a2 u3 a3
    let marker = |payload: Value, turn: &str| activity("context-compaction", payload, json!({ "turnId": turn }));
    let compacted = |turn: &str| marker(json!({ "state": "compacted" }), turn);
    let h = reverting(&three_turns(json!({}))).await;
    let refused = async |items: Vec<Value>, keep_turns: i64| {
        revert_host(&h, &three_turns(json!({ "items": items })), |_| panic!("nothing is posted"));
        assert_eq!(code(h.revert(keep_turns)).await, "INVALID_ARGUMENT");
    };
    // A settled marker between turns 1 and 2: the agent remembers nothing before turn 2, so turn 1 must be kept.
    let mut settled = rows.clone();
    settled.insert(2, marker(json!({ "state": "compacted", "beforeTokens": 9_000, "afterTokens": 900 }), "t1"));
    refused(settled.clone(), 0).await;
    let before = three_turns(json!({ "items": settled }));
    let after = h.thread(rewound(&before, 1));
    revert_host(&h, &before, move |_| Ok(after.clone()));
    h.revert(1).await.unwrap();
    // Only the LAST marker counts; one in the latest turn leaves nothing to rewind to.
    let mut twice = rows.clone();
    twice.insert(4, compacted("t2"));
    twice.insert(2, compacted("t1"));
    refused(twice, 1).await;
    let mut latest = rows;
    latest.push(compacted("t3"));
    refused(latest, 2).await;
    assert_eq!(h.command_bodies("revert"), [json!({ "targetTurnCount": 1 })]);
}

/// revert_session places a turn with no user message by its first row, and one with no row left by its own start
#[rt::test]
async fn revert_places_a_turn_without_a_user_message_or_without_rows() {
    let h = reverting(&three_turns(json!({}))).await;
    let rows = three_turn_rows();
    let marker = activity("context-compaction", json!({ "state": "compacted" }), json!({ "turnId": "t1" }));
    // The first turn's rows, `marker`, then the rows from `from` on.
    let thread = |marker: &Value, from: usize| {
        let items = [&rows[..2], std::slice::from_ref(marker), &rows[from..]].concat();
        three_turns(json!({ "items": items }))
    };
    let lands = async |before: &Value| {
        let after = h.thread(rewound(before, 1));
        revert_host(&h, before, move |_| Ok(after.clone()));
        h.revert(1).await.unwrap();
    };
    // Turn 2 was opened by nothing the host saw (a continuation): its first row, a2, is after the marker.
    let mut placed = thread(&marker, 3);
    json::delete(placed["turns"][1].as_object_mut().unwrap(), "userMessageId");
    lands(&placed).await;
    // Turn 2 has no row left at all (retention evicted its rows, never the marker nor the turn record, started at stamp 20), so its start
    // places it: after a marker stamped before it, a cut there is allowed…
    lands(&thread(&with(&marker, json!({ "createdAt": stamp(15), "updatedAt": stamp(15) })), 4)).await;
    // …and before one stamped after it, a cut there is refused.
    let unplaced = thread(&with(&marker, json!({ "createdAt": stamp(25), "updatedAt": stamp(25) })), 4);
    revert_host(&h, &unplaced, |_| panic!("nothing is posted"));
    assert_eq!(code(h.revert(1)).await, "INVALID_ARGUMENT");
    assert_eq!(h.command_bodies("revert"), [json!({ "targetTurnCount": 1 }), json!({ "targetTurnCount": 1 })]);
}

/// revert_session refuses while a request is open (PENDING_REQUEST, like send_message), a turn is active (SESSION_BUSY), rollback is missing or the count is out of range
#[rt::test]
async fn revert_refuses_an_open_request_an_active_turn_no_rollback_or_a_bad_count() {
    let question = json!({ "requestId": "q3", "createdAt": stamp(41), "dismissible": true, "responseMode": "message",
        "questions": [{ "id": "x", "header": "H", "question": "X?", "options": [], "multiSelect": false, "allowCustomAnswer": true }] });
    let approval = json!({ "requestId": "r1", "requestKind": "command", "createdAt": stamp(40) });
    let both = three_turns(json!({ "pending": { "approvals": [approval], "userInputs": [question] } }));
    let pending = harness(vec![chat(json!({ "hasPendingApprovals": true, "hasPendingUserInput": true }))], both).await;
    let e = refusal(pending.revert(1)).await;
    assert_eq!(e.code, "PENDING_REQUEST");
    assert_eq!(e.detail, Some(json!({ "approvals": ["r1"], "questions": ["q3"] })));
    // A message-mode question outlives its turn: open on an idle session, it still refuses.
    let asked = three_turns(json!({ "pending": { "approvals": [], "userInputs": [question] } }));
    let async_ = harness(vec![chat(json!({ "hasPendingUserInput": true }))], asked).await;
    assert_eq!(code(async_.revert(0)).await, "PENDING_REQUEST");
    let busy = harness(vec![running("t3", 30)], three_turns(json!({}))).await;
    assert_eq!(code(busy.revert(1)).await, "SESSION_BUSY");
    let idle = harness(vec![chat(json!({}))], three_turns(json!({}))).await;
    assert_eq!(code(idle.revert(3)).await, "INVALID_ARGUMENT");
    let grok = harness(vec![chat(json!({ "refId": "grok" }))], snapshot(json!({}))).await;
    assert_eq!(code(grok.revert(0)).await, "INVALID_ARGUMENT");
    let no_turns = snapshot(json!({ "head": head(json!({ "turnCount": 0 })), "turns": [] }));
    let fresh = harness(vec![chat(json!({ "latestTurn": null }))], no_turns).await;
    assert_eq!(code(fresh.revert(0)).await, "INVALID_ARGUMENT");
    for h in [pending, async_, busy, idle, grok, fresh] {
        assert_eq!(h.posts(), 0, "nothing was posted");
    }
}

/// interrupt_session and the busy gates read the thread head, not only the (lagging) summary
#[rt::test]
async fn interrupt_and_the_busy_gates_read_the_thread_head() {
    // The summary still says "ready"; the head just read says a turn is running.
    let h = harness(vec![chat(json!({}))], mid_turn_snapshot(json!({}))).await;
    h.on(DaemonMethod::Post, "/api/sessions/c1/interrupt", accepted(3));
    h.control("interrupt", "c1").await.unwrap();
    assert_eq!(h.command_bodies("interrupt")[0]["turnId"], "t2");
    assert_eq!(code(h.update(json!({ "runtimeMode": "auto" }))).await, "SESSION_BUSY");
    assert_eq!(code(h.revert(0)).await, "SESSION_BUSY");
}

/// Thread `c1` at `turn_count` turns, turn 2 checkpointed with `files`.
fn checkpointed(turn_count: i64, files: &[Value]) -> Value {
    let checkpoint = json!({ "turnId": "t2", "checkpointTurnCount": 2, "checkpointRef": "r", "status": "ready", "files": files,
        "assistantMessageId": null, "completedAt": stamp(3) });
    snapshot(json!({ "head": head(json!({ "turnCount": turn_count })), "checkpoints": [checkpoint] }))
}

fn diff_of(diff: &str) -> DaemonResponse {
    ok(json!({ "fromTurnCount": 1, "toTurnCount": 2, "diff": diff }))
}

/// The answer fits one result.
fn assert_fits(r: &Answer) {
    let bytes = result_bytes(r);
    assert!(bytes <= 60_000, "{bytes} bytes");
}

/// get_turn_diff defaults to the latest checkpointed turn, includes the checkpoint files and bounds the diff to the result budget
#[rt::test]
async fn get_turn_diff_defaults_to_the_latest_checkpoint_and_bounds_the_diff() {
    let files = [json!({ "path": "a.ts", "additions": 1, "deletions": 0 })];
    let h = harness(vec![chat(json!({}))], checkpointed(5, &files)).await;
    let big = "x".repeat(90_000);
    h.on(DaemonMethod::Get, DIFF, diff_of(&big));
    let r = h.diff(json!({})).await.unwrap();
    assert_eq!((&r["turn"], &r["fromTurn"], &r["files"], &r["truncated"]), (&json!(2), &json!(1), &json!(files), &json!(true)));
    let diff = r["diff"].as_str().unwrap();
    assert!(big.starts_with(diff) && !diff.is_empty(), "kept {} chars", diff.len());
    assert_fits(&r);

    // Every change by default, indentation included; whitespace-only changes are hidden only when asked.
    assert_eq!(h.diff_queries()[0], json!({ "ignoreWhitespace": "0" }));
    h.diff(json!({ "ignoreWhitespace": true })).await.unwrap();
    assert_eq!(h.diff_queries().last(), Some(&json!({ "ignoreWhitespace": "1" })));
    // Escapes and multibyte characters are paid at their JSON-escaped UTF-8 size, not their length.
    let heavy = "é\"\n".repeat(30_000);
    h.on(DaemonMethod::Get, DIFF, diff_of(&heavy));
    let r = h.diff(json!({ "turn": 2 })).await.unwrap();
    assert_eq!(r["truncated"], true);
    assert!(heavy.starts_with(r["diff"].as_str().unwrap()));
    assert_fits(&r);
    h.on(DaemonMethod::Get, DIFF, diff_of("+a\n"));
    let small = h.diff(json!({ "turn": 2 })).await.unwrap();
    assert_eq!((&small["diff"], &small["truncated"]), (&json!("+a\n"), &json!(false)));
    assert!(!small.contains_key("filesTruncated"), "a short file list is whole and says nothing");
    // A turn with no checkpoint of its own: the host's 404 (agent-host http-server) passes through as it is.
    let missing = json!({ "error": { "code": "THREAD_NOT_FOUND", "message": "No checkpoint for turn 5." } });
    h.on(DaemonMethod::Get, "/api/sessions/c1/turns/5/diff", reply(404, missing));
    assert_eq!(code(h.diff(json!({ "turn": 5 }))).await, "THREAD_NOT_FOUND");
}

/// get_turn_diff: a small diff leaves its room to the file list — a 400-file rename is listed whole
#[rt::test]
async fn a_small_diff_leaves_its_room_to_the_file_list() {
    let renamed = |n: usize| -> Vec<Value> {
        let file = |i| json!({ "path": format!("packages/some-long-package-name/src/renamed/directory/module-{i:04}.ts"), "additions": 0, "deletions": 0 });
        (0..n).map(file).collect()
    };
    let four = renamed(400);
    let h = harness(vec![chat(json!({}))], checkpointed(2, &four)).await;
    let small = "r".repeat(1_000);
    h.on(DaemonMethod::Get, DIFF, diff_of(&small));
    let r = h.diff(json!({})).await.unwrap();
    assert_eq!(r["files"], json!(four), "every file");
    assert!(!r.contains_key("filesTruncated"));
    assert_eq!((&r["diff"], &r["truncated"]), (&json!(small), &json!(false)), "the diff whole too");

    // More files than the whole result holds: the list fills what the small diff leaves, the diff still whole.
    let thousand = renamed(1_000);
    h.on(DaemonMethod::Get, THREAD, h.thread(checkpointed(2, &thousand)));
    let full = h.diff(json!({})).await.unwrap();
    let listed = full["files"].as_array().unwrap();
    assert!(!listed.is_empty() && listed.len() < 1_000, "{} files listed", listed.len());
    assert_eq!(listed[..], thousand[..listed.len()]);
    assert_eq!((&full["filesTruncated"], &full["omittedFiles"]), (&json!(true), &json!(1_000 - listed.len())));
    assert_eq!((&full["diff"], &full["truncated"]), (&json!(small), &json!(false)));
    assert_fits(&full);
}

/// get_turn_diff with no turn named and no checkpoint yet refuses on its own, before asking the host for a diff
#[rt::test]
async fn get_turn_diff_without_a_checkpoint_refuses_on_its_own() {
    let h = harness(vec![chat(json!({}))], snapshot(json!({ "checkpoints": [] }))).await;
    assert_eq!(code(h.diff(json!({}))).await, "INVALID_ARGUMENT");
    assert_eq!(h.diff_queries().len(), 0, "no diff was asked for");
}

/// get_turn_diff bounds a huge file list too: the head that fits, filesTruncated and omittedFiles, and the diff keeps the rest of the budget
#[rt::test]
async fn get_turn_diff_bounds_a_huge_file_list_too() {
    let files: Vec<Value> = (0..5_000).map(|i| json!({ "path": format!("src/generated/module-{i}/index.ts"), "additions": i, "deletions": 1 })).collect();
    let h = harness(vec![chat(json!({}))], checkpointed(2, &files)).await;
    h.on(DaemonMethod::Get, DIFF, diff_of(&"d".repeat(90_000)));
    let r = h.diff(json!({})).await.unwrap();
    let listed = r["files"].as_array().unwrap();
    assert!(!listed.is_empty() && listed.len() < files.len(), "{} files listed", listed.len());
    assert_eq!(listed[..], files[..listed.len()], "the head of the list, in the checkpoint's order");
    assert_eq!((&r["filesTruncated"], &r["omittedFiles"]), (&json!(true), &json!(files.len() - listed.len())));
    assert_fits(&r);
    assert!(!r["diff"].as_str().unwrap().is_empty());
}

/// spec §11: get_session_lineage is get_session's lineage and pending deliveries; the external surface names the unified tools only
#[rt::test]
async fn get_session_carries_the_lineage_and_the_external_surface_the_unified_tools() {
    let lineage = json!({ "parentThreadId": "p1", "relation": "fork", "createdAt": stamp(0) });
    let h = harness(vec![chat(json!({ "lineage": lineage })), shell()], snapshot(json!({}))).await;
    let merge = json!({ "mergeId": "m1", "parentSessionId": "p1", "childSessionId": "c1", "queuedAt": stamp(1), "state": "queued", "preview": "found it",
        "attempts": 0 });
    let parent = json!({ "sessionId": "p1", "title": "Parent", "exists": true });
    let read = json!({ "sessionId": "c1", "lineage": lineage, "parent": parent, "children": [], "pendingMerges": [merge] });
    h.on(DaemonMethod::Get, "/api/sessions/c1/lineage", ok(read));
    let r = h.get("c1").await.unwrap();
    assert_eq!(r["lineage"], json!({ "relation": "fork", "createdAt": stamp(0), "parent": parent, "children": [] }));
    assert_eq!(r["pendingDeliveries"], json!([merge]));
    assert_eq!(r.get("notice"), None, "external results carry no chat notice");
    assert_eq!(r.get("threadRef"), None);
    let names: HashSet<String> = catalog_for(Audience::External).iter().map(|tool| tool.name.clone()).collect();
    for gone in [
        "interrupt_session", "stop_task", "stop_session", "close_session", "revert_session", "compact_session", "answer_question", "dismiss_question",
        "resolve_approval",
    ] {
        assert!(!names.contains(gone), "{gone}");
    }
    for kept in [
        "list_sessions", "get_session", "read_transcript", "read_tool_output", "get_turn_diff", "search_sessions", "update_session", "control_session",
        "respond_to_request",
    ] {
        assert!(names.contains(kept), "{kept}");
    }
}

/// control_session refuses arguments of another action, and an action missing its own
#[rt::test]
async fn control_session_refuses_arguments_of_another_action() {
    let h = plain().await;
    for (args, said) in [
        (json!({ "action": "stop_task" }), "needs taskId"),
        (json!({ "action": "rewind" }), "needs keepTurns"),
        (json!({ "action": "interrupt", "taskId": "x" }), "taskId is for action stop_task"),
        (json!({ "action": "compact", "keepTurns": 1 }), "keepTurns is for action rewind"),
    ] {
        let e = refusal(run("control_session", with(json!({ "sessionId": "c1" }), args), &h.ctx)).await;
        assert_eq!(e.code, "INVALID_ARGUMENT");
        assert!(e.message.contains(said), "{}", e.message);
    }
    assert_eq!(h.posts(), 0);
}
