//! Port of apps/daemon/src/mcp/tools/conversation.chat.test.ts: the conversation family
//! through THE executor with the approval-port double, for chat and external callers. Reply modes (wait / notify / none) over the
//! reply-subscription routes, provenance header v2, the exchange (`causedBy`, hop cap), queue-not-steer for external waits, the release of a
//! cancelled wait, `create_session`'s defaults, caps, lineage (`opened` / `delegate`, `agentCreated`) and account source, forks marked
//! `agentCreated`, merge-back for forks only, and `wait_for_session`'s settle wait (content rights, empty replies, `WAIT_CYCLE`).
use crate::session_tools::legacy_aliases::chat_tool_by_name;
use crate::session_tools::route::{SessionToolThread, build_thread_caller};
use mcp_sdk::types::CallToolResult;
use orq_agent_chat_2::agent_chat::waits::{register_wait, waits_on};
use orq_api_1::api_pkg::box_protocol::{box_path_map_for, host_to_box_path};
use orq_api_1::api_pkg::boxes::BoxOs;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    LatestTurnSummary, RuntimeMode, THREAD_MESSAGE_CONTEXT_KIND, ThreadActivityItem, ThreadActivityTone, ThreadHead, ThreadItem, ThreadMessageItem,
    ThreadMessageOrigin, ThreadMessageRole, ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState, UNTRUSTED_NOTICE, agent_chat_routes,
    parse_thread_message,
};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonChatBox, DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{chat_summary, head, message, snapshot, stamp, turn};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, bus_event};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::{FakeApprovalPort, test_caller};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    ApprovalOutcome, Audience, CallContext, CallTurn, CallerExchange, ScopeContext, ThreadCaller, ToolCaller,
};
use orq_mcp_catalog_2::mcp::catalog::tool_by_name;
use rt::abort::{AbortController, AbortSignal};
use rt::fs::{self, MkdirOptions};
use rt::promise::{Deferred, after_microtasks};
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, base64, date, json, re, time};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The workspaces every rig of a test shares, and a directory outside the sandbox (`fs_root` is `root`).
struct World {
    _dirs: [TempDir; 2],
    root: String,
    ws: String,
    own: String,
    same: String,
    other: String,
}

impl World {
    async fn new() -> Rc<Self> {
        let (dir, outside_dir) = (temp_dir("umcp-t8-"), temp_dir("umcp-t8-outside-"));
        let root = fs::realpath(dir.path()).await.unwrap();
        let outside = fs::realpath(outside_dir.path()).await.unwrap();
        let ws = format!("{root}/w");
        let (own, same, other) = (format!("{ws}/jaspersito/orquester"), format!("{ws}/jaspersito/orquester-3"), format!("{ws}/beta/app"));
        for dir in [&own, &same, &other, &format!("{own}/src")] {
            fs::mkdir(dir, MkdirOptions::RECURSIVE).await.unwrap();
        }
        fs::symlink(&outside, &format!("{own}/escape")).await.unwrap();
        fs::symlink(&other, &format!("{own}/sidestep")).await.unwrap();
        // A project directory that is itself a link out of the sandbox.
        fs::symlink(&outside, &format!("{ws}/jaspersito/linked")).await.unwrap();
        Rc::new(Self { _dirs: [dir, outside_dir], root, ws, own, same, other })
    }

    fn tabs(&self) -> Vec<SessionSummary> {
        vec![
            SessionSummary { title: "Implement auth".into(), account_id: Some("acc-1".into()), ..tab("me", &self.own) },
            SessionSummary { title: "Peer".into(), ref_id: "codex".into(), ..tab("peer", &self.own) },
            SessionSummary { title: "Near".into(), ..tab("near", &self.same) },
            SessionSummary { title: "Far".into(), ..tab("far", &self.other) },
            SessionSummary { title: "My fork".into(), ..child(tab("fork", &self.own), "me", "fork") },
            SessionSummary { title: "My task".into(), ..child(tab("task", &self.own), "me", "delegate") },
        ]
    }

    fn rig(self: &Rc<Self>) -> Rig {
        self.rig_of(self.tabs(), vec![])
    }

    fn rig_with(self: &Rc<Self>, threads: Vec<ThreadSnapshotPayload>) -> Rig {
        self.rig_of(self.tabs(), threads)
    }

    fn rig_of(self: &Rc<Self>, sessions: Vec<SessionSummary>, threads: Vec<ThreadSnapshotPayload>) -> Rig {
        let api = FakeDaemonApi::new();
        api.fs_root.replace(self.root.clone());
        api.workspaces_dir.replace(self.ws.clone());
        let ids: Vec<String> = sessions.iter().map(|session| session.id.clone()).collect();
        let sessions = Rc::new(RefCell::new(sessions));
        let threads: HashMap<String, ThreadSnapshotPayload> =
            [thread_as("me", RuntimeMode::FullAccess)].into_iter().chain(threads).map(|thread| (thread.head.id.clone(), thread)).collect();
        let threads = Rc::new(RefCell::new(threads));
        let listed = sessions.clone();
        api.on_fn(DaemonMethod::Get, "/api/sessions", move |call| {
            let project = call.query.as_ref().and_then(|query| query.get("projectPath")).filter(|path| !path.is_empty());
            let sessions = listed.borrow();
            let some: Vec<&SessionSummary> = sessions.iter().filter(|session| project.is_none_or(|path| session.project_path == *path)).collect();
            Ok(answer(200, json::to_value(&some)))
        });
        api.on(DaemonMethod::Get, "/api/registry", answer(200, registry()));
        api.on(DaemonMethod::Get, "/api/agent/providers", answer(200, providers()));
        api.on(DaemonMethod::Get, "/api/agent-accounts", answer(200, accounts()));
        api.on(DaemonMethod::Get, "/api/workspaces", answer(200, json!([])));
        api.on(DaemonMethod::Get, "/api/accounts", answer(200, json!([])));
        for id in ids {
            let served = threads.clone();
            api.on_fn(DaemonMethod::Get, &agent_chat_routes::thread(&id.clone()), move |_| {
                let own = served.borrow().get(&id).cloned();
                Ok(serving(&own.unwrap_or_else(|| thread(&id))))
            });
        }
        let port = FakeApprovalPort::answering(ApprovalOutcome::approved(""));
        Rig { world: self.clone(), api, port, sessions, threads, now: None }
    }

    fn caller(&self) -> ThreadCaller {
        ThreadCaller {
            title: "Implement auth".into(),
            project_path: self.own.clone(),
            workspace: "jaspersito".into(),
            cwd: self.own.clone(),
            call_id: format!("call-{}", rt::crypto::random_uuid()),
            ..test_caller()
        }
    }
}

fn answer(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}
fn refusal(status: i64, code: &str, message: &str) -> DaemonResponse {
    answer(status, json!({ "error": { "code": code, "message": message } }))
}
/// `{ kind: "snapshot", thread }`.
fn serving(thread: &ThreadSnapshotPayload) -> DaemonResponse {
    answer(200, json!({ "kind": "snapshot", "thread": json::to_value(thread) }))
}

fn tab(id: &str, project_path: &str) -> SessionSummary {
    SessionSummary { id: id.into(), title: format!("Chat {id}"), project_path: project_path.into(), cwd: project_path.into(), ..chat_summary() }
}
fn lineage(session: SessionSummary, lineage: Value) -> SessionSummary {
    SessionSummary { lineage: Some(json::from_value(lineage).unwrap()), ..session }
}
/// `session`, a child an agent of `parent` made.
fn child(session: SessionSummary, parent: &str, relation: &str) -> SessionSummary {
    lineage(session, json!({ "parentThreadId": parent, "relation": relation, "createdAt": stamp(1), "agentCreated": true }))
}

fn registry() -> Value {
    let agent = |id: &str, name: &str| {
        json!({ "id": id, "kind": "agent", "name": name, "bin": [id], "enabled": true, "installState": "idle", "chat": { "adapter": id } })
    };
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [agent("claude", "Claude Code"), agent("codex", "Codex")] })
}
fn providers() -> Value {
    let options = json!([{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }]);
    let effort = json!({ "optionDescriptors": [{ "id": "effort", "label": "Effort", "type": "select", "options": options }] });
    let provider = |id: &str, version: &str, plan: bool, models: Value| {
        json!({
            "id": id, "refIds": [id], "installed": true, "version": version, "status": "ready", "auth": { "status": "authenticated" },
            "checkedAt": stamp(0), "slashCommands": [], "skills": [], "capabilities": { "showPlanModeToggle": plan }, "models": models
        })
    };
    let claude = json!([
        { "slug": "claude-fable-5-1[1m]", "name": "Fable", "isDefault": true, "capabilities": effort },
        { "slug": "claude-3", "name": "Old", "isLegacy": true, "capabilities": null }
    ]);
    let codex = json!([
        { "slug": "gpt-old", "name": "Old", "isDefault": true, "isLegacy": true, "capabilities": null },
        { "slug": "gpt-5", "name": "GPT-5", "capabilities": effort }
    ]);
    json!({ "hostInstanceId": "h", "providers": [provider("claude", "2", true, claude), provider("codex", "1", false, codex)] })
}
fn account(id: &str, agent: &str, label: &str, email: Option<&str>) -> Value {
    json!({
        "id": id, "agent": agent, "label": label, "email": email, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0)
    })
}
fn accounts() -> Value {
    json!({
        "accounts": [account("acc-1", "claude", "work", Some("me@example.com"))],
        "defaults": { "claude": null, "codex": null, "grok": null }
    })
}

fn said(role: ThreadMessageRole, text: &str) -> ThreadItem {
    ThreadItem::Message(Rc::new(message(role, text)))
}
fn said_in(turn_id: &str, role: ThreadMessageRole, text: &str) -> ThreadItem {
    ThreadItem::Message(Rc::new(ThreadMessageItem { turn_id: Some(turn_id.into()), ..message(role, text) }))
}
fn head_of(id: &str, runtime_mode: RuntimeMode) -> ThreadHead {
    ThreadHead { id: id.into(), runtime_mode, ..head() }
}
/// A thread at rest in `auto`, one question answered.
fn thread(id: &str) -> ThreadSnapshotPayload {
    thread_as(id, RuntimeMode::Auto)
}
fn thread_as(id: &str, runtime_mode: RuntimeMode) -> ThreadSnapshotPayload {
    let items = vec![said(ThreadMessageRole::User, &format!("ask {id}")), said(ThreadMessageRole::Assistant, &format!("reply of {id}"))];
    ThreadSnapshotPayload { head: head_of(id, runtime_mode), items, turns: vec![turn()], ..snapshot() }
}
/// `head.session = { status: "running", activeTurnId }`.
fn running(mut thread: ThreadSnapshotPayload, active_turn_id: &str) -> ThreadSnapshotPayload {
    thread.head.session.status = ThreadSessionStatus::Running;
    thread.head.session.active_turn_id = Some(active_turn_id.into());
    thread
}
/// Turn `t2`, in progress.
fn second_turn_running() -> Turn {
    Turn { turn_id: Some("t2".into()), turn_count: Some(2), state: TurnState::Running, completed_at: None, ..turn() }
}
/// A Full access thread whose first turn runs.
fn busy(id: &str) -> ThreadSnapshotPayload {
    let turns = vec![Turn { state: TurnState::Running, completed_at: None, ..turn() }];
    running(ThreadSnapshotPayload { turns, ..thread_as(id, RuntimeMode::FullAccess) }, "t1")
}
/// A Full access thread whose second turn runs.
fn working(id: &str) -> ThreadSnapshotPayload {
    running(ThreadSnapshotPayload { turns: vec![turn(), second_turn_running()], ..thread_as(id, RuntimeMode::FullAccess) }, "t2")
}
/// `peer`, waiting for its user to approve a command.
fn asking() -> ThreadSnapshotPayload {
    let approval = json!({ "requestId": "r1", "requestKind": "command", "createdAt": stamp(5) });
    let pending = json::from_value(json!({ "approvals": [approval], "userInputs": [] })).unwrap();
    ThreadSnapshotPayload { pending, ..thread("peer") }
}

struct Rig {
    world: Rc<World>,
    api: Rc<FakeDaemonApi>,
    port: Rc<FakeApprovalPort>,
    sessions: Rc<RefCell<Vec<SessionSummary>>>,
    threads: Rc<RefCell<HashMap<String, ThreadSnapshotPayload>>>,
    /// The executor's clock (default: the real one).
    now: Option<Rc<dyn Fn() -> i64>>,
}

impl Rig {
    fn run(&self, name: &str, args: Value, caller: ToolCaller, signal: AbortSignal) -> Promise<CallToolResult> {
        let deps = ExecutorDeps {
            approvals: Some(Some(self.port.clone())),
            lookup: Some(Rc::new(|name, audience| tool_by_name(name, Some(audience)))),
            new_id: Some(Rc::new(|| "ex-new".into())),
            now: self.now.clone(),
            ..Default::default()
        };
        let (call, env) = (ToolCall::new(name, args), CallEnv { caller, api: self.api.clone(), signal, principal: None });
        rt::spawn(async move { execute_tool_call(&deps, call, env).await })
    }
    fn call(&self, name: &str, args: Value) -> Promise<CallToolResult> {
        self.call_as(name, args, |_| {})
    }
    /// As the chat `over` makes of `me`.
    fn call_as(&self, name: &str, args: Value, over: impl FnOnce(&mut ThreadCaller)) -> Promise<CallToolResult> {
        let mut caller = self.world.caller();
        over(&mut caller);
        self.run(name, args, ToolCaller::Thread(caller), AbortSignal::never())
    }
    fn call_until(&self, name: &str, args: Value, signal: AbortSignal) -> Promise<CallToolResult> {
        self.run(name, args, ToolCaller::Thread(self.world.caller()), signal)
    }
    fn external(&self, name: &str, args: Value) -> Promise<CallToolResult> {
        self.run(name, args, ToolCaller::External, AbortSignal::never())
    }
    /// One call as the daemon's chat route looks a name up: the old names too.
    fn legacy(&self, name: &str, args: Value) -> Promise<CallToolResult> {
        let deps = ExecutorDeps {
            approvals: Some(Some(self.port.clone())),
            lookup: Some(Rc::new(|name, _| chat_tool_by_name(name, None))),
            new_id: Some(Rc::new(|| "ex-new".into())),
            ..Default::default()
        };
        let caller = ToolCaller::Thread(self.world.caller());
        let env = CallEnv { caller, api: self.api.clone(), signal: AbortSignal::never(), principal: None };
        let call = ToolCall::new(name, args);
        rt::spawn(async move { execute_tool_call(&deps, call, env).await })
    }

    fn get(&self, path: &str, response: DaemonResponse) {
        self.api.on(DaemonMethod::Get, path, response);
    }
    fn post(&self, path: &str, response: DaemonResponse) {
        self.api.on(DaemonMethod::Post, path, response);
    }
    fn posted(&self, path: &str) -> Vec<Value> {
        let calls = self.api.calls.borrow();
        calls.iter().filter(|call| call.method == DaemonMethod::Post && call.path == path).map(|call| call.body.clone().unwrap_or_default()).collect()
    }
    /// How many requests were a POST.
    fn posts(&self) -> usize {
        self.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post).count()
    }

    /// The reply-subscription routes of `target` as the router answers them, its wait answering `wait`.
    fn reply_routes_answering(&self, target: &str, wait: Value) {
        let subscribed = json!({ "subscriptionId": "sub-1", "commandId": "cmd-1", "delivery": "sent", "seq": 4 });
        self.post(&agent_chat_routes::reply_subscriptions(target), answer(200, subscribed));
        self.post(&agent_chat_routes::reply_subscription_wait(target, "sub-1"), answer(200, wait));
    }
    fn reply_routes(&self, target: &str) {
        self.reply_routes_answering(target, json!({ "outcome": "replied", "turnId": "t9", "state": "completed", "reply": "Found 3 issues." }));
    }
    fn subscribed(&self, target: &str) -> Vec<Value> {
        self.posted(&agent_chat_routes::reply_subscriptions(target))
    }

    /// Creating a session opens the tab `new`; every request made.
    fn create_routes(&self) -> Rc<RefCell<Vec<Value>>> {
        let creates: Rc<RefCell<Vec<Value>>> = Rc::default();
        let (seen, sessions) = (creates.clone(), self.sessions.clone());
        self.api.on_fn(DaemonMethod::Post, "/api/sessions", move |call| {
            let req = call.body.clone().unwrap();
            seen.borrow_mut().push(req.clone());
            let text = |key: &str| req[key].as_str().unwrap_or_default().to_owned();
            let mut created = SessionSummary { title: text("title"), ref_id: text("refId"), ..tab("new", &text("projectPath")) };
            created.account_id = Some(text("accountId")).filter(|id| !id.is_empty() && id != "system");
            if let Some(Value::Object(mut given)) = req.pointer("/chat/lineage").cloned() {
                given.insert("createdAt".into(), stamp(9).into());
                created = lineage(created, Value::Object(given));
            }
            sessions.borrow_mut().push(created.clone());
            Ok(answer(200, json::to_value(&created)))
        });
        self.post("/api/sessions/new/turn", answer(200, json!({ "seq": 2 })));
        let new = ThreadSnapshotPayload { head: head_of("new", RuntimeMode::FullAccess), turns: vec![], ..snapshot() };
        self.get(&agent_chat_routes::thread("new"), serving(&new));
        creates
    }

    /// Every card, as the port was asked.
    fn cards(&self) -> Vec<Value> {
        self.port.cards.borrow().iter().map(|card| json::to_value(card)).collect()
    }
    fn cards_where(&self, key: &str, value: &str) -> usize {
        self.cards().iter().filter(|card| card[key] == value).count()
    }
    fn peer(&self) -> SessionSummary {
        self.sessions.borrow().iter().find(|session| session.id == "peer").cloned().unwrap()
    }
}

fn body(result: &CallToolResult) -> Value {
    Value::Object(result.structured_content.clone().unwrap_or_default())
}
/// A successful call's body.
#[track_caller]
fn ok(result: &CallToolResult) -> Value {
    assert_eq!(result.is_error, None, "{}", json::stringify(&body(result)));
    body(result)
}
/// The error code of a refused call.
fn code(result: &CallToolResult) -> Option<String> {
    (result.is_error == Some(true)).then(|| body(result)["code"].as_str().unwrap_or_default().to_owned())
}
#[track_caller]
fn refused(result: &CallToolResult, expected: &str) {
    assert_eq!(code(result).as_deref(), Some(expected), "{}", json::stringify(&body(result)));
}
fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of[key].as_str().unwrap_or_default()
}
fn encoded(text: &str) -> String {
    base64::encode(text.as_bytes())
}
/// Resolves when the next bus listener subscribes: the wait has started watching (a barrier, not a sleep).
fn next_subscription(api: &Rc<FakeDaemonApi>) -> Promise<()> {
    let subscribed = Deferred::<()>::new();
    let (promise, weak) = (subscribed.promise(), Rc::downgrade(api));
    api.overrides.borrow_mut().subscribe = Some(Rc::new(move |listener| {
        let api = weak.upgrade().unwrap();
        api.overrides.borrow_mut().subscribe = None;
        let off = api.default_subscribe(listener);
        subscribed.resolve(());
        off
    }));
    promise
}

// ---------------------------------------------------------------------------
// send_message
// ---------------------------------------------------------------------------

/// send_message notify: persisted subscription with a v2 header, the new exchange at hop 1, the chip; returns at once
#[rt::test]
async fn send_message_notify() {
    let r = World::new().await.rig();
    r.reply_routes("peer");
    let out = ok(&r.call("send_message", json!({ "sessionId": "peer", "text": "Review my diff", "reply": "notify" })).await);
    let sub = &r.subscribed("peer")[0];
    assert_eq!(sub["fromThreadId"], "me");
    assert_eq!(sub["reply"], "notify");
    assert_eq!(sub["origin"], "sent");
    assert_eq!(sub["causedBy"], json!({ "threadId": "me", "exchangeId": "ex-new", "hop": 1 }));
    assert_eq!(sub["context"].as_array().unwrap().iter().map(|entry| text(entry, "kind")).collect::<Vec<_>>(), [THREAD_MESSAGE_CONTEXT_KIND]);
    assert!(re!(r"^[0-9a-f]{64}$").test(text(sub, "idempotencyKey")));
    let parsed = parse_thread_message(text(sub, "input")).unwrap();
    assert_eq!(parsed.origin, ThreadMessageOrigin::Sent);
    assert_eq!(parsed.from_session_id.as_deref(), Some("me"));
    assert_eq!(parsed.from_project.as_deref(), Some("jaspersito/orquester"));
    assert_eq!(parsed.body, "Review my diff");
    assert!(text(sub, "input").contains("goes back to it automatically"));
    assert_eq!(out["willNotify"], true);
    assert_eq!(out["delivery"], "sent");
    assert_eq!(out["threadRef"], json!({ "threadId": "peer", "title": "Peer", "relation": "thread" }));
    assert!(r.posted(&agent_chat_routes::reply_subscription_wait("peer", "sub-1")).is_empty(), "notify never waits");
}

/// send_message wait: the bound turn's reply, marked as another agent's words; a running exchange continues at hop + 1
#[rt::test]
async fn send_message_wait() {
    let r = World::new().await.rig();
    r.reply_routes("peer");
    let args = json!({ "sessionId": "peer", "text": "Re-review", "timeoutSeconds": 30 });
    let out = ok(&r.call_as("send_message", args, |caller| caller.exchange = Some(CallerExchange { id: "ex-1".into(), hop: 2 })).await);
    assert_eq!(r.subscribed("peer")[0]["causedBy"], json!({ "threadId": "me", "exchangeId": "ex-1", "hop": 3 }));
    assert_eq!(r.posted(&agent_chat_routes::reply_subscription_wait("peer", "sub-1"))[0], json!({ "timeoutSeconds": 30 }));
    assert_eq!(out.as_object().unwrap().keys().next().unwrap(), "notice");
    assert_eq!(out["notice"], UNTRUSTED_NOTICE);
    assert_eq!(out["outcome"], "completed");
    assert_eq!(out["reply"], "Found 3 issues.");
    assert_eq!(out["turnId"], "t9");
}

/// send_message wait: a question or the timeout goes on as notify; an empty reply says so; a closed target too
#[rt::test]
async fn send_message_wait_outcomes() {
    let world = World::new().await;
    let cases = [
        (json!({ "outcome": "notify", "reason": "needs-input", "willNotify": true }), json!({ "outcome": "needs-input", "willNotify": true })),
        (json!({ "outcome": "notify", "reason": "timeout", "willNotify": true }), json!({ "outcome": "timeout", "willNotify": true })),
        (
            json!({ "outcome": "replied", "turnId": "t9", "state": "completed", "emptyReply": true }),
            json!({ "outcome": "completed", "emptyReply": true, "hint": true }),
        ),
        (json!({ "outcome": "replied", "turnId": "t9", "state": "failed", "error": "boom" }), json!({ "outcome": "failed", "error": "boom" })),
        (json!({ "outcome": "closed" }), json!({ "outcome": "closed" })),
    ];
    for (wait, expected) in cases {
        let r = world.rig();
        r.reply_routes_answering("peer", wait.clone());
        let out = body(&r.call("send_message", json!({ "sessionId": "peer", "text": "?" })).await);
        for (key, value) in expected.as_object().unwrap() {
            if key == "hint" {
                assert!(out["hint"].is_string());
            } else {
                assert_eq!(out[key], *value, "{wait}: {key}");
            }
        }
    }
}

/// send_message wait cancelled: the waiter is released through its route, once, so the reply comes as a message
#[rt::test]
async fn send_message_wait_cancelled() {
    let r = World::new().await.rig();
    let queued = json!({ "subscriptionId": "sub-1", "commandId": "cmd-1", "delivery": "queued", "queueEntryId": "cmd-1" });
    r.post(&agent_chat_routes::reply_subscriptions("peer"), answer(200, queued));
    let (waited, arrived) = (Deferred::<DaemonResponse>::new(), Deferred::<()>::new());
    let waiting = arrived.promise();
    // The wait answers only once released.
    let (weak, wait) = (Rc::downgrade(&r.api), waited.promise());
    r.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (api, wait, arrived) = (weak.upgrade().unwrap(), wait.clone(), arrived.clone());
        Box::pin(async move {
            if path == agent_chat_routes::reply_subscription_wait("peer", "sub-1") {
                arrived.resolve(());
                return Ok(wait.await);
            }
            api.default_request(method, &path, opts).await
        })
    }));
    let releases = Rc::new(Cell::new(0));
    let counted = releases.clone();
    r.api.on_fn(DaemonMethod::Post, &agent_chat_routes::reply_subscription_release("peer", "sub-1"), move |_| {
        counted.set(counted.get() + 1);
        waited.resolve(answer(200, json!({ "outcome": "notify", "reason": "timeout", "willNotify": true })));
        Ok(answer(200, json!({ "released": true, "state": "notify" })))
    });
    let controller = AbortController::new();
    let running = r.call_until("send_message", json!({ "sessionId": "peer", "text": "Long job" }), controller.signal());
    waiting.await;
    controller.abort();
    let result = running.await;
    assert_eq!(releases.get(), 1, "one release: the router's tombstone makes it deterministic in every order");
    assert_eq!(body(&result)["willNotify"], true);
}

/// send_message none: a working target is steered with a header asking for a send_message answer; one waiting for its user is refused
#[rt::test]
async fn send_message_none() {
    let world = World::new().await;
    let working = || running(thread("peer"), "t2");
    let r = world.rig_with(vec![working()]);
    r.post("/api/sessions/peer/turn", answer(200, json!({ "seq": 12 })));
    let out = ok(&r.call("send_message", json!({ "sessionId": "peer", "text": "FYI: tests are green", "reply": "none" })).await);
    let turn_body = &r.posted("/api/sessions/peer/turn")[0];
    // `peer` runs auto, narrower than this Full access chat: it may not message back, and is told so.
    assert!(text(turn_body, "input").contains("The sender can't be messaged from this chat; your answer is visible in this chat."));
    assert!(!text(turn_body, "input").contains("send_message"));
    assert_eq!(turn_body["causedBy"], json!({ "threadId": "me", "exchangeId": "ex-new", "hop": 1 }));
    assert_eq!(turn_body.get("ifIdle"), None, "none steers");
    let same_mode = world.rig_with(vec![working()]);
    same_mode.post("/api/sessions/peer/turn", answer(200, json!({ "seq": 13 })));
    let args = json!({ "sessionId": "peer", "text": "FYI", "reply": "none" });
    same_mode.call_as("send_message", args, |caller| caller.runtime_mode = RuntimeMode::Auto).await;
    let input = same_mode.posted("/api/sessions/peer/turn")[0]["input"].to_string();
    assert!(input.contains("To answer, call send_message with sessionId me."), "a receiver as broad as the sender may answer");
    assert_eq!(out["outcome"], "sent");
    assert!(r.subscribed("peer").is_empty());

    let blocked = world.rig_with(vec![asking()]);
    let out = blocked.call("send_message", json!({ "sessionId": "peer", "text": "hi", "reply": "none" })).await;
    refused(&out, "PENDING_REQUEST");
    let out = body(&out);
    assert!(text(&out, "message").contains("reply \"wait\" or \"notify\""));
    assert!(!re!("answer_question|resolve_approval|dismiss_question").test(text(&out, "message")));
}

/// send_message refusals: self, the exchange cap (before any route), a broader target, implementPlan while planning or with a text
#[rt::test]
async fn send_message_refusals() {
    let world = World::new().await;
    let r = world.rig();
    r.reply_routes("peer");
    refused(&r.call("send_message", json!({ "sessionId": "me", "text": "hi" })).await, "PERMISSION_DENIED");
    let hop = |hop| move |caller: &mut ThreadCaller| caller.exchange = Some(CallerExchange { id: "ex-1".into(), hop });
    let capped = r.call_as("send_message", json!({ "sessionId": "peer", "text": "hi" }), hop(8)).await;
    refused(&capped, "EXCHANGE_LIMIT");
    assert!(text(&body(&capped), "message").contains("Summarise for your user"));
    assert_eq!(r.posts(), 0, "nothing posted past the cap");
    let at_seven = r.call_as("send_message", json!({ "sessionId": "peer", "text": "hi", "reply": "notify" }), hop(7)).await;
    assert_eq!(r.subscribed("peer")[0]["causedBy"]["hop"], 8, "hop 8 is the last allowed");
    ok(&at_seven);
    let broader = world.rig_with(vec![thread_as("peer", RuntimeMode::FullAccess)]);
    let args = json!({ "sessionId": "peer", "text": "hi" });
    refused(&broader.call_as("send_message", args, |caller| caller.runtime_mode = RuntimeMode::Auto).await, "PERMISSION_DENIED");
    let planning = r.call_as("send_message", json!({ "sessionId": "peer", "implementPlan": true }), |caller| caller.planning = true).await;
    refused(&planning, "PERMISSION_DENIED");
    assert!(text(&body(&planning), "message").contains("planning"));
    let both = json!({ "sessionId": "peer", "implementPlan": true, "text": "and this" });
    // The plan is the whole message.
    refused(&r.call("send_message", both).await, "INVALID_ARGUMENT");
}

/// send_message carries plan mode on, and refuses an agent with no plan mode while planning
#[rt::test]
async fn send_message_carries_plan_mode_on() {
    let r = World::new().await.rig();
    r.reply_routes("near");
    let args = json!({ "sessionId": "near", "text": "Plan the migration", "reply": "notify" });
    let planned = ok(&r.call_as("send_message", args, |caller| caller.planning = true).await);
    assert_eq!(r.subscribed("near")[0]["interactionMode"], "plan");
    assert_eq!(planned["planMode"], true);
    // `peer` runs Codex, whose capabilities show no plan mode.
    let args = json!({ "sessionId": "peer", "text": "Plan it" });
    refused(&r.call_as("send_message", args, |caller| caller.planning = true).await, "PERMISSION_DENIED");
}

/// send_message implementPlan: the plan as the GUI's Implement sends it (no header: the host marks it implemented), chip and exchange kept
#[rt::test]
async fn send_message_implements_a_plan() {
    let payload = json!({ "planMarkdown": "1. Do it" });
    let plan = ThreadActivityItem {
        summary: "Plan".into(),
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new("plan-1", ThreadActivityTone::Info, "turn.proposed.completed", payload, stamp(3))
    };
    let items = vec![said(ThreadMessageRole::User, "plan please"), ThreadItem::Activity(Rc::new(plan))];
    let r = World::new().await.rig_with(vec![ThreadSnapshotPayload { items, ..thread("peer") }]);
    r.post("/api/sessions/peer/turn", answer(200, json!({ "seq": 3 })));
    ok(&r.call("send_message", json!({ "sessionId": "peer", "implementPlan": true, "reply": "none" })).await);
    let turn_body = &r.posted("/api/sessions/peer/turn")[0];
    assert_eq!(turn_body["input"], "PLEASE IMPLEMENT THIS PLAN:\n1. Do it");
    assert_eq!(turn_body["interactionMode"], "default");
    assert_eq!(turn_body["context"].as_array().unwrap().iter().map(|entry| text(entry, "kind")).collect::<Vec<_>>(), [THREAD_MESSAGE_CONTEXT_KIND]);
    assert_eq!(turn_body["causedBy"]["hop"], 1);
}

/// send_message from a chat in a Windows box: its C:\orq\… and backslash attachment paths upload the host files
#[rt::test]
async fn send_message_uploads_a_windows_boxs_paths() {
    let world = World::new().await;
    let r = world.rig();
    r.reply_routes("peer");
    let shot = format!("{}/src/shot.png", world.own);
    fs::write_file(&shot, "png-bytes").await.unwrap();
    let box_paths = box_path_map_for(BoxOs::Win32);
    let boxed = host_to_box_path(&box_paths, &shot).unwrap();
    let slashed = format!("c:{}", boxed[2..].replace('\\', "/"));
    let attachments = json!([{ "path": boxed }, { "path": slashed }, { "path": r"w\jaspersito\orquester\src\shot.png" }]);
    let args = json!({ "sessionId": "peer", "text": "see", "reply": "notify", "attachments": attachments });
    ok(&r.call_as("send_message", args, |caller| caller.box_paths = Some(box_paths)).await);
    let uploads = r.api.uploads.borrow();
    assert_eq!(uploads.len(), 3);
    for upload in uploads.iter() {
        assert_eq!((upload.meta.name.as_str(), &upload.bytes[..]), ("shot.png", &b"png-bytes"[..]));
    }
}

/// send_message across projects: Full access acts in its workspace; a supervised caller gets a composed boundary card, never raw arguments
#[rt::test]
async fn send_message_across_projects() {
    let world = World::new().await;
    let r = world.rig();
    r.reply_routes("near");
    ok(&r.call("send_message", json!({ "sessionId": "near", "text": "hi", "reply": "notify" })).await);
    assert!(r.cards().is_empty());
    let supervised = world.rig_with(vec![thread_as("near", RuntimeMode::ApprovalRequired)]);
    supervised.reply_routes("near");
    let attachments = json!([{ "name": "a.png", "base64": encoded("png-bytes") }]);
    let args = json!({ "sessionId": "near", "text": "Please look", "reply": "notify", "attachments": attachments });
    ok(&supervised.call_as("send_message", args, |caller| caller.runtime_mode = RuntimeMode::ApprovalRequired).await);
    let card = &supervised.cards()[0];
    assert_eq!(card["kind"], "boundary");
    assert_eq!(card["family"], "cross-project");
    let shown = json::stringify(&card["sections"]);
    assert!(shown.contains("Please look"));
    assert!(re!(r"a\.png \(\d+ bytes\)").test(&shown), "{shown}");
    assert!(!shown.contains(&encoded("png-bytes")), "no attachment bytes on the card");
    // A workflow-owned chat never acts in another project.
    let args = json!({ "sessionId": "near", "text": "hi", "reply": "notify" });
    refused(&r.call_as("send_message", args, |caller| caller.workflow_owned = true).await, "PERMISSION_DENIED");
}

/// an old host's thread_send {wait} (the real alias onto send_message): no subscription — the old steer-and-wait, a registered wait (WAIT_CYCLE)
#[rt::test]
async fn an_old_hosts_waiting_thread_send_registers_its_wait() {
    let r = World::new().await.rig();
    let release = register_wait("peer", "me").unwrap();
    // The production alias lookup: thread_send {wait: true} → send_message {reply: "wait"} with ctx.legacy_alias "thread_send".
    let cycle = r.legacy("thread_send", json!({ "threadId": "peer", "text": "hi", "wait": true })).await;
    refused(&cycle, "WAIT_CYCLE");
    drop(release);
    assert!(r.subscribed("peer").is_empty());
}

/// Posts to a route, counted; `reached(n)` resolves at the nth.
#[derive(Clone, Default)]
struct Posts {
    bodies: Rc<RefCell<Vec<Value>>>,
    waiters: Rc<RefCell<Vec<(usize, Deferred<()>)>>>,
}
impl Posts {
    fn push(&self, body: Value) {
        self.bodies.borrow_mut().push(body);
        let count = self.bodies.borrow().len();
        for (_, waiter) in self.waiters.borrow().iter().filter(|(n, _)| count >= *n) {
            waiter.resolve(());
        }
    }
    fn reached(&self, n: usize) -> Promise<()> {
        if self.bodies.borrow().len() >= n {
            return Promise::resolved(());
        }
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push((n, waiter.clone()));
        waiter.promise()
    }
}

/// send_message from an external client: notify and delegate are chat-only; wait queues behind a working session under one command id
#[rt::test]
async fn an_external_wait_queues_behind_a_working_session() {
    let r = World::new().await.rig();
    refused(&r.external("send_message", json!({ "sessionId": "peer", "text": "hi", "reply": "notify" })).await, "INVALID_ARGUMENT");
    let delegate = json!({ "project": "jaspersito/orquester", "agent": "claude", "delegate": true });
    refused(&r.external("create_session", delegate).await, "INVALID_ARGUMENT");
    let (is_busy, posts) = (Rc::new(Cell::new(true)), Posts::default());
    let second =
        Turn { turn_id: Some("t2".into()), turn_count: Some(2), requested_at: stamp(5), started_at: Some(stamp(5)), completed_at: Some(stamp(6)), ..turn() };
    let done = ThreadSnapshotPayload {
        head: head_of("peer", RuntimeMode::FullAccess),
        turns: vec![turn(), second],
        items: vec![said_in("t2", ThreadMessageRole::Assistant, "the new answer")],
        ..snapshot()
    };
    let (still_busy, sent) = (is_busy.clone(), posts.clone());
    r.api.on_fn(DaemonMethod::Get, &agent_chat_routes::thread("peer"), move |_| {
        Ok(match (still_busy.get(), sent.bodies.borrow().len() > 1) {
            (true, _) => serving(&busy("peer")),
            (false, true) => serving(&done),
            (false, false) => serving(&thread("peer")),
        })
    });
    let (still_busy, sent) = (is_busy.clone(), posts.clone());
    r.api.on_fn(DaemonMethod::Post, "/api/sessions/peer/turn", move |call| {
        sent.push(call.body.clone().unwrap());
        Ok(if still_busy.get() { refusal(409, "TURN_NOT_IDLE", "working") } else { answer(200, json!({ "seq": 20 })) })
    });
    // The peer's tab, its latest turn completed.
    let settled = |turn_id: &str, from: i64| {
        let latest =
            LatestTurnSummary { turn_id: Some(turn_id.into()), state: TurnState::Completed, started_at: Some(stamp(from)), completed_at: Some(stamp(from + 1)), origin: rt::Origin::new() };
        for session in r.sessions.borrow_mut().iter_mut().filter(|session| session.id == "peer") {
            session.chat.latest_turn = Some(Some(latest.clone()));
        }
        r.api.emit(&bus_event("session.updated", r.peer()));
    };
    let watching = next_subscription(&r.api);
    let running = r.external("send_message", json!({ "sessionId": "peer", "text": "Next task", "timeoutSeconds": 30 }));
    posts.reached(1).await;
    watching.await;
    assert_eq!(posts.bodies.borrow()[0]["ifIdle"], true, "never a steer");
    is_busy.set(false);
    let completing = next_subscription(&r.api);
    settled("t1", 0);
    posts.reached(2).await;
    completing.await;
    assert_eq!(posts.bodies.borrow()[1]["commandId"], posts.bodies.borrow()[0]["commandId"], "posted again under the same command id");
    settled("t2", 5);
    let out = ok(&running.await);
    assert_eq!(out["outcome"], "completed");
    assert_eq!(out["reply"], "the new answer");
}

// ---------------------------------------------------------------------------
// create_session
// ---------------------------------------------------------------------------

/// create_session from a chat: an opened child of this chat with its mode, model, options and account; the first turn names its sender
#[rt::test]
async fn create_session_from_a_chat() {
    let r = World::new().await.rig();
    let creates = r.create_routes();
    let out = ok(&r.call("create_session", json!({ "prompt": "Summarise the README" })).await);
    let req = &creates.borrow()[0];
    assert_eq!(req["projectPath"], json!(r.world.own));
    assert_eq!(req["cwd"], json!(r.world.own));
    assert_eq!(req["refId"], "claude");
    assert_eq!(req["chat"]["runtimeMode"], "full-access");
    assert_eq!(req["chat"]["modelSelection"], json!({ "model": "claude-fable-5-1[1m]", "options": [{ "id": "effort", "value": "high" }] }));
    assert_eq!(req["chat"]["accountId"], "acc-1");
    assert_eq!(req["chat"]["lineage"], json!({ "parentThreadId": "me", "relation": "opened", "agentCreated": true }));
    assert_eq!(out["accountSource"], "inherited");
    assert_eq!(out["relation"], "opened");
    assert_eq!(out["threadRef"], json!({ "threadId": "new", "title": "Claude Code", "relation": "opened" }));
    assert_eq!(out["outcome"], "sent");
    let first = &r.posted("/api/sessions/new/turn")[0];
    assert_eq!(parse_thread_message(text(first, "input")).unwrap().origin, ThreadMessageOrigin::Opened);
    let input = text(first, "input");
    assert!(input.contains("To answer, call send_message with sessionId me."), "reply none: the opened chat answers by send_message");
    assert_eq!(first["causedBy"], json!({ "threadId": "me", "exchangeId": "ex-new", "hop": 1 }));
    assert!(!json::stringify(&out).contains("me@example.com"), "no account email in a chat result");
}

/// create_session delegate: notify by default, a "Task:" title, origin delegated; another agent gets its own defaults (never a legacy model)
#[rt::test]
async fn create_session_delegates() {
    let r = World::new().await.rig();
    let creates = r.create_routes();
    r.reply_routes("new");
    let prompt = "Review the uncommitted diff\nin this project";
    let args = json!({ "agent": "codex", "runtimeMode": "approval-required", "prompt": prompt, "delegate": true });
    let out = ok(&r.call("create_session", args).await);
    {
        let req = &creates.borrow()[0];
        assert_eq!(req["title"], "Task: Review the uncommitted diff");
        assert_eq!(req["chat"]["runtimeMode"], "approval-required");
        assert_eq!(req["chat"]["modelSelection"]["model"], "gpt-5", "the default skips the legacy-flagged model");
        assert_eq!(req["chat"].get("accountId"), None);
        assert_eq!(req["chat"]["lineage"], json!({ "parentThreadId": "me", "relation": "delegate", "agentCreated": true }));
    }
    let sub = &r.subscribed("new")[0];
    assert_eq!(sub["reply"], "notify");
    assert_eq!(sub["origin"], "delegated");
    assert!(text(sub, "input").contains("your final reply is its result and goes back automatically"));
    assert_eq!(out["accountSource"], "family-default");
    assert_eq!(out["willNotify"], true);
    assert_eq!(out["relation"], "delegate");
    // A legacy model named explicitly is accepted and marked.
    let legacy = body(&r.call("create_session", json!({ "agent": "codex", "model": "gpt-old", "prompt": "hi" })).await);
    assert_eq!(legacy["isLegacy"], true);
}

/// create_session delegate: a long title is cut between characters, never inside one
#[rt::test]
async fn create_session_cuts_a_long_title_between_characters() {
    let r = World::new().await.rig();
    let creates = r.create_routes();
    r.reply_routes("new");
    r.call("create_session", json!({ "prompt": "😀".repeat(40), "delegate": true })).await;
    assert_eq!(creates.borrow()[0]["title"], format!("Task: {}…", "😀".repeat(29)));
}

/// create_session caps and refusals: a broader mode, no prompt, 6 unfinished children (GUI forks don't count), depth 2, cwd outside the project
#[rt::test]
async fn create_session_caps() {
    let world = World::new().await;
    let r = world.rig();
    r.create_routes();
    let args = json!({ "prompt": "x", "runtimeMode": "full-access" });
    refused(&r.call_as("create_session", args, |caller| caller.runtime_mode = RuntimeMode::Auto).await, "PERMISSION_DENIED");
    refused(&r.call("create_session", json!({})).await, "INVALID_ARGUMENT");
    refused(&r.call("create_session", json!({ "prompt": "x", "cwd": world.other })).await, "PERMISSION_DENIED");
    ok(&r.call("create_session", json!({ "prompt": "x", "cwd": "src" })).await);
    let own = &world.own;
    let kids = |n: usize, agent_created: bool| {
        (0..n).map(move |i| {
            let mut kid = tab(&format!("kid{}{i}", if agent_created { "a" } else { "g" }), own);
            kid.chat.chat_session_status = Some(ThreadSessionStatus::Running);
            let mut forked = json!({ "parentThreadId": "me", "relation": "fork", "createdAt": stamp(1) });
            if agent_created {
                forked["agentCreated"] = json!(true);
            }
            lineage(kid, forked)
        })
    };
    let full = world.rig_of(world.tabs().into_iter().chain(kids(6, true)).collect(), vec![]);
    full.create_routes();
    refused(&full.call("create_session", json!({ "prompt": "x" })).await, "DELEGATION_LIMIT");
    // GUI forks are the user's.
    let gui = world.rig_of(world.tabs().into_iter().chain(kids(5, true)).chain(kids(4, false)).collect(), vec![]);
    gui.create_routes();
    ok(&gui.call("create_session", json!({ "prompt": "x" })).await);
    let mut sessions = world.tabs();
    let depth = json!({ "parentThreadId": "root", "relation": "delegate", "createdAt": stamp(0), "delegationDepth": 2, "agentCreated": true });
    sessions[0] = lineage(sessions[0].clone(), depth);
    let deep = world.rig_of(sessions, vec![]);
    deep.create_routes();
    refused(&deep.call("create_session", json!({ "prompt": "x" })).await, "DELEGATION_LIMIT");
}

/// create_session (ported from the old delegate_task): a child opened a moment ago counts before its summary shows a turn, one that never started
/// stops counting after its grace; depth is counted up the open tabs; a chat with no project names one
#[rt::test]
async fn create_session_counts_children_and_depth() {
    let world = World::new().await;
    // Six children, no turn on their summary yet, opened at `created_at`; no other child of `me`.
    let with_kids = |created_at: String| {
        let kids = (0..6).map(|i| {
            let mut kid = child(SessionSummary { created_at: created_at.clone(), ..tab(&format!("kid{i}"), &world.own) }, "me", "delegate");
            kid.chat.latest_turn = Some(None);
            kid
        });
        world.tabs().into_iter().filter(|session| session.lineage.is_none()).chain(kids).collect()
    };
    // Six just opened: they hold their slots.
    let r = world.rig_of(with_kids(date::now_iso()), vec![]);
    r.create_routes();
    refused(&r.call("create_session", json!({ "prompt": "x", "delegate": true })).await, "DELEGATION_LIMIT");
    // Six that never started, opened more than the grace window ago: no slot held.
    let later = world.rig_of(with_kids(date::iso(time::now_ms() - 61_000)), vec![]);
    later.create_routes();
    ok(&later.call("create_session", json!({ "prompt": "x", "delegate": true, "reply": "none" })).await);
    // Lineage records from before `delegationDepth`: counted up the open tabs (me → d1 → d1f (a fork, not counted) → d2).
    let mut chain = world.tabs();
    chain.push(child(tab("d1", &world.own), "me", "opened"));
    chain.push(child(tab("d1f", &world.own), "d1", "fork"));
    chain.push(child(tab("d2", &world.own), "d1f", "delegate"));
    let deep = world.rig_of(chain, vec![thread_as("d1", RuntimeMode::FullAccess), thread_as("d2", RuntimeMode::FullAccess)]);
    deep.create_routes();
    let args = json!({ "prompt": "more", "delegate": true });
    refused(&deep.call_as("create_session", args, |caller| caller.thread_id = "d2".into()).await, "DELEGATION_LIMIT");
    let args = json!({ "prompt": "fine", "delegate": true, "reply": "none" });
    ok(&deep.call_as("create_session", args, |caller| caller.thread_id = "d1".into()).await);
    // A chat bound to no project opens a chat only where it names one.
    let homeless = world.rig();
    homeless.create_routes();
    let nowhere = |caller: &mut ThreadCaller| {
        caller.project_path.clear();
        caller.workspace.clear();
    };
    refused(&homeless.call_as("create_session", json!({ "prompt": "x" }), nowhere).await, "INVALID_ARGUMENT");
}

/// create_session and fork_session called at once: each counts the chats the others open, so neither cap is passed
#[rt::test]
async fn creates_at_once_keep_the_caps() {
    let world = World::new().await;
    let working = |id: &str| {
        let mut kid = child(tab(id, &world.own), "me", "opened");
        kid.chat.chat_session_status = Some(ThreadSessionStatus::Running);
        kid
    };
    let opening = |more: Vec<SessionSummary>| {
        let r = world.rig_of(world.tabs().into_iter().chain(more).collect(), vec![]);
        r.create_routes();
        let (sessions, created) = (r.sessions.clone(), working("new"));
        let open = move || {
            sessions.borrow_mut().push(created.clone());
            json::to_value(&created)
        };
        let fork = open.clone();
        // The daemon takes its time to open a chat: the other calls go on meanwhile, as far as they may.
        let weak = Rc::downgrade(&r.api);
        r.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
            let api = weak.upgrade().unwrap();
            Box::pin(async move {
                if method == DaemonMethod::Post {
                    after_microtasks(200).await;
                }
                api.default_request(method, &path, opts).await
            })
        }));
        r.api.on_fn(DaemonMethod::Post, "/api/sessions", move |_| Ok(answer(200, open())));
        r.api.on_fn(DaemonMethod::Post, &agent_chat_routes::fork("me"), move |_| {
            let session = fork();
            Ok(answer(200, json!({ "lineage": session["lineage"], "session": session, "strategy": "native" })))
        });
        r
    };
    let refusals = |results: Vec<CallToolResult>| results.iter().filter_map(code).collect::<Vec<_>>();
    let kids = opening((0..5).map(|i| working(&format!("kid{i}"))).collect());
    let sixth = [1, 2].map(|_| kids.call("create_session", json!({ "prompt": "x" })));
    assert_eq!(refusals(futures::future::join_all(sixth).await), ["DELEGATION_LIMIT"]);
    // 23 chats open in the project: one more fits, whoever asks.
    let crowded = opening((0..19).map(|i| tab(&format!("tab{i}"), &world.own)).collect());
    let last = [
        crowded.external("create_session", json!({ "project": "jaspersito/orquester", "agent": "claude" })),
        crowded.call("create_session", json!({ "prompt": "x" })),
        crowded.call("fork_session", json!({})),
    ];
    assert_eq!(refusals(futures::future::join_all(last).await), ["SESSION_BUSY", "SESSION_BUSY"]);
}

/// create_session and fork_session cancelled while they wait their turn open nothing
#[rt::test]
async fn cancelled_creates_open_nothing() {
    let r = World::new().await.rig();
    r.create_routes();
    let (sent, answer) = (Deferred::new(), Deferred::new());
    let (weak, told, answered) = (Rc::downgrade(&r.api), sent.clone(), answer.promise());
    r.api.overrides.borrow_mut().request = Some(Rc::new(move |method, path, opts| {
        let (api, told, answered) = (weak.upgrade().unwrap(), told.clone(), answered.clone());
        Box::pin(async move {
            if method == DaemonMethod::Post && path == "/api/sessions" {
                told.resolve(());
                answered.await;
            }
            api.default_request(method, &path, opts).await
        })
    }));
    let opening = r.call("create_session", json!({ "prompt": "x", "reply": "none" }));
    sent.promise().await;
    let controller = AbortController::new();
    let waiting = [
        r.call_until("create_session", json!({ "prompt": "y" }), controller.signal()),
        r.call_until("fork_session", json!({}), controller.signal()),
    ];
    // As far as they get before their turn.
    after_microtasks(200).await;
    controller.abort();
    answer.resolve(());
    ok(&opening.await);
    for result in futures::future::join_all(waiting).await {
        refused(&result, "CANCELLED");
    }
    let posted = |path: &str| r.api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post && call.path == path).count();
    assert_eq!((posted("/api/sessions"), posted(&agent_chat_routes::fork("me"))), (1, 0));
}

/// create_session in another workspace: a boundary card showing the prompt; workflow-owned callers are denied; an inherited account gone falls back
#[rt::test]
async fn create_session_in_another_workspace() {
    let world = World::new().await;
    let r = world.rig();
    r.create_routes();
    ok(&r.call("create_session", json!({ "project": "beta/app", "prompt": "Look at the API" })).await);
    let card = &r.cards()[0];
    assert_eq!(card["kind"], "boundary");
    assert!(json::stringify(&card["sections"]).contains("Look at the API"));
    let args = json!({ "project": "beta/app", "prompt": "x" });
    refused(&r.call_as("create_session", args, |caller| caller.workflow_owned = true).await, "PERMISSION_DENIED");
    let mut sessions = world.tabs();
    sessions[0].account_id = Some("acc-gone".into());
    let gone = world.rig_of(sessions, vec![]);
    gone.create_routes();
    let fallback = body(&gone.call("create_session", json!({ "prompt": "x" })).await);
    assert_eq!(fallback["accountSource"], "family-default");
    assert!(text(&fallback, "accountNote").contains("not usable"));
}

/// create_session card: the permission mode shown is the one the chat will get (an unknown caller mode opens the narrowest); a broader mode is refused
/// before any card
#[rt::test]
async fn create_session_shows_the_mode_the_chat_gets() {
    let r = World::new().await.rig();
    let creates = r.create_routes();
    let shown = || {
        let card = r.cards().pop().unwrap();
        let rows = card["sections"][0]["rows"].as_array().unwrap();
        rows.iter().find(|row| row["label"] == "Permission mode").unwrap()["value"].as_str().unwrap().to_owned()
    };
    // A mode this build does not know (a newer host's) reads as the narrowest: the card says so, and so does the launch.
    let args = json!({ "project": "jaspersito/orquester-3", "prompt": "x", "reply": "none" });
    ok(&r.call_as("create_session", args, |caller| caller.runtime_mode = "bypass-everything".into()).await);
    assert_eq!(shown(), "approval-required");
    assert_eq!(creates.borrow().last().unwrap()["chat"]["runtimeMode"], "approval-required");
    // A narrower mode named: shown as named.
    ok(&r.call("create_session", json!({ "project": "beta/app", "prompt": "x", "runtimeMode": "auto", "reply": "none" })).await);
    assert_eq!(shown(), "auto");
    // A broader one: refused in scope, so the user never approves a card the call cannot honour.
    let cards = r.cards().len();
    let args = json!({ "project": "beta/app", "prompt": "x", "runtimeMode": "full-access" });
    refused(&r.call_as("create_session", args, |caller| caller.runtime_mode = RuntimeMode::Auto).await, "PERMISSION_DENIED");
    assert_eq!(r.cards().len(), cards);
    // The head of such a chat is read as it is: it makes a caller with that mode.
    let tab = SessionToolThread::new(r.world.own.clone(), r.world.own.clone(), AgentAdapterId::Claude);
    assert_eq!(build_thread_caller(&*r.api, "me", &tab, "c", None).await.unwrap().runtime_mode, RuntimeMode::FullAccess);
    let path = agent_chat_routes::thread_head("me");
    let mut newer = r.api.default_request(DaemonMethod::Get, &path, Default::default()).await.unwrap();
    newer.body["head"]["runtimeMode"] = json!("bypass-everything");
    r.get(&path, newer);
    assert_eq!(build_thread_caller(&*r.api, "me", &tab, "c", None).await.unwrap().runtime_mode, RuntimeMode::from("bypass-everything"));
}

/// create_session card: names the Agent Profile the chat loads, Global when none is asked for, and the calling agent
#[rt::test]
async fn create_session_card_names_the_agent_profile() {
    let r = World::new().await.rig();
    let profile = json!({ "id": "prof-1", "name": "Reviewer", "description": "", "revision": "1", "preparation": [] });
    r.get("/api/session-profiles", answer(200, json!({ "profiles": [profile], "errors": [] })));
    let creates = r.create_routes();
    let shown = || {
        let card = r.cards().pop().unwrap();
        let rows = card["sections"][0]["rows"].as_array().unwrap();
        rows.iter().find(|row| row["label"] == "Agent Profile").map(|row| row["value"].clone())
    };
    ok(&r.call("create_session", json!({ "project": "beta/app", "prompt": "Review it", "profile": "Reviewer" })).await);
    assert_eq!(shown(), Some(json!("Reviewer")));
    assert_eq!(creates.borrow()[0]["profileId"], "prof-1");
    let args = json!({ "project": "beta/app", "prompt": "Again" });
    ok(&r.call_as("create_session", args, |caller| caller.agent_id = AgentAdapterId::Antigravity).await);
    assert_eq!(shown(), Some(json!("Global")));
    assert_eq!(creates.borrow()[1].get("profileId"), None);
    assert!(text(&r.cards().pop().unwrap(), "title").starts_with("Antigravity wants to open a chat"));
}

/// create_session from an external client: project required, full-access by default, no lineage, reply none by default
#[rt::test]
async fn create_session_from_an_external_client() {
    let r = World::new().await.rig();
    let creates = r.create_routes();
    refused(&r.external("create_session", json!({ "agent": "claude" })).await, "INVALID_ARGUMENT");
    let out = ok(&r.external("create_session", json!({ "project": "jaspersito/orquester", "agent": "claude", "prompt": "hello" })).await);
    assert_eq!(creates.borrow()[0]["chat"]["runtimeMode"], "full-access");
    assert_eq!(creates.borrow()[0]["chat"].get("lineage"), None);
    assert_eq!(out["accountSource"], "family-default");
    assert_eq!(out["session"]["id"], "new");
    let first = &r.posted("/api/sessions/new/turn")[0];
    assert_eq!(first["input"], "hello", "no provenance header from an external client");
    assert_eq!(first.get("causedBy"), None);
}

// ---------------------------------------------------------------------------
// fork_session, merge_back_session
// ---------------------------------------------------------------------------

/// fork_session from a chat forks itself by default, marked agentCreated, finished turns only
#[rt::test]
async fn fork_session_forks_the_caller() {
    let world = World::new().await;
    let me = ThreadSnapshotPayload { turns: vec![turn(), second_turn_running()], ..thread_as("me", RuntimeMode::FullAccess) };
    let r = world.rig_with(vec![me]);
    let session = SessionSummary { title: "Implement auth (fork)".into(), ..tab("f2", &world.own) };
    let forked = json!({ "parentThreadId": "me", "relation": "fork", "createdAt": stamp(1), "agentCreated": true });
    r.post(&agent_chat_routes::fork("me"), answer(200, json!({ "session": json::to_value(&session), "strategy": "native", "lineage": forked })));
    let out = ok(&r.call("fork_session", json!({ "throughTurn": 1 })).await);
    let req = &r.posted(&agent_chat_routes::fork("me"))[0];
    assert_eq!(req["agentCreated"], true);
    assert_eq!(req["turnId"], "t1");
    assert_eq!(out["threadRef"], json!({ "threadId": "f2", "title": "Implement auth (fork)", "relation": "fork" }));
    // The running turn is not part of a fork.
    refused(&r.call("fork_session", json!({ "throughTurn": 2 })).await, "INVALID_ARGUMENT");
    // External callers name the session.
    refused(&r.external("fork_session", json!({})).await, "INVALID_ARGUMENT");
}

/// As the chat `id`.
fn as_chat(id: &'static str, title: &'static str) -> impl FnOnce(&mut ThreadCaller) {
    move |caller| {
        caller.thread_id = id.into();
        caller.title = title.into();
    }
}

/// merge_back_session: forks only — a delegate is told its final reply goes back by itself; a fork merges with its exchange
#[rt::test]
async fn merge_back_session_is_for_forks() {
    let r = World::new().await.rig();
    let queued = json!({ "parentSessionId": "me", "delivery": "queued", "mergeId": "m1" });
    r.post(&agent_chat_routes::merge_back("fork"), answer(200, queued));
    let delegate = r.call_as("merge_back_session", json!({ "text": "done" }), as_chat("task", "My task")).await;
    refused(&delegate, "INVALID_ARGUMENT");
    assert!(text(&body(&delegate), "message").contains("delivered to your parent automatically"));
    // A chat with no parent.
    refused(&r.call("merge_back_session", json!({ "text": "done" })).await, "INVALID_ARGUMENT");
    // Only as itself.
    refused(&r.call("merge_back_session", json!({ "sessionId": "fork", "text": "done" })).await, "PERMISSION_DENIED");
    let merging = |caller: &mut ThreadCaller| {
        as_chat("fork", "My fork")(caller);
        caller.exchange = Some(CallerExchange { id: "ex-4".into(), hop: 4 });
    };
    let merged = ok(&r.call_as("merge_back_session", json!({ "text": "Use B." }), merging).await);
    let req = &r.posted(&agent_chat_routes::merge_back("fork"))[0];
    assert_eq!(req["text"], "Use B.");
    assert_eq!(req["causedBy"], json!({ "threadId": "fork", "exchangeId": "ex-4", "hop": 5 }));
    assert_eq!(merged["threadRef"], json!({ "threadId": "me", "title": "Implement auth", "relation": "parent" }));
    // External: a delegate is refused too; mergeId + action act on a queued delivery.
    refused(&r.external("merge_back_session", json!({ "sessionId": "task" })).await, "INVALID_ARGUMENT");
    let discarded = json!({ "mergeId": "m1", "outcome": "discarded" });
    r.post(&agent_chat_routes::merge_back_item("me", "m1"), answer(200, discarded.clone()));
    assert_eq!(body(&r.call("merge_back_session", json!({ "mergeId": "m1", "action": "discard" })).await), discarded);
    refused(&r.call("merge_back_session", json!({ "mergeId": "m1" })).await, "INVALID_ARGUMENT");
}

/// plan carries on for create_session: a planning caller's first turn plans; an agent with no plan mode is refused before any tab opens
#[rt::test]
async fn create_session_carries_plan_mode_on() {
    let world = World::new().await;
    let r = world.rig();
    let creates = r.create_routes();
    let planned = ok(&r.call_as("create_session", json!({ "prompt": "Plan the migration" }), |caller| caller.planning = true).await);
    assert_eq!(planned["planMode"], true);
    assert_eq!(r.posted("/api/sessions/new/turn")[0]["interactionMode"], "plan", "the first turn plans");
    assert_eq!(creates.borrow().len(), 1);
    // Codex has no plan mode: refused before the tab is created or anything is posted.
    let fresh = world.rig();
    let none = fresh.create_routes();
    let args = json!({ "agent": "codex", "prompt": "Plan it" });
    let out = fresh.call_as("create_session", args, |caller| caller.planning = true).await;
    refused(&out, "PERMISSION_DENIED");
    assert!(text(&body(&out), "message").contains("plan mode"));
    assert!(none.borrow().is_empty(), "no tab opened");
    assert_eq!(fresh.posts(), 0, "nothing posted");
}

/// plan carries on for merge_back_session: a planning fork's merge plans; a parent with no plan mode is refused; the parent's turn is under the
/// turn policy
#[rt::test]
async fn merge_back_session_carries_plan_mode_on() {
    let world = World::new().await;
    let mut sessions = world.tabs();
    sessions.push(SessionSummary { title: "Codex fork".into(), ..child(tab("cfork", &world.own), "peer", "fork") });
    let r = world.rig_of(sessions, vec![]);
    let (fork, cfork) = (agent_chat_routes::merge_back("fork"), agent_chat_routes::merge_back("cfork"));
    r.post(&fork, answer(200, json!({ "parentSessionId": "me", "delivery": "sent", "mergeId": "m1", "seq": 3 })));
    r.post(&cfork, answer(200, json!({ "parentSessionId": "peer", "delivery": "sent", "mergeId": "m2", "seq": 4 })));
    let planning = |id, title| {
        move |caller: &mut ThreadCaller| {
            as_chat(id, title)(caller);
            caller.planning = true;
        }
    };
    ok(&r.call_as("merge_back_session", json!({ "text": "Plan: use B." }), planning("fork", "My fork")).await);
    assert_eq!(r.posted(&fork)[0]["interactionMode"], "plan");
    // The parent runs Codex: no plan mode, so a planning fork's result cannot be merged into it now.
    let no_plan = r.call_as("merge_back_session", json!({ "text": "Plan: use B." }), planning("cfork", "Codex fork")).await;
    refused(&no_plan, "PERMISSION_DENIED");
    assert!(text(&body(&no_plan), "message").contains("plan mode"));
    assert!(r.posted(&cfork).is_empty());
    // The merge causes a turn in the parent (causesTurnIn: [parent]): a parent broader than the fork is refused.
    let before = r.posted(&fork).len();
    let narrower = |caller: &mut ThreadCaller| {
        as_chat("fork", "My fork")(caller);
        caller.runtime_mode = RuntimeMode::ApprovalRequired;
    };
    let broader = r.call_as("merge_back_session", json!({ "text": "Use B." }), narrower).await;
    refused(&broader, "PERMISSION_DENIED");
    assert!(text(&body(&broader), "message").contains("broader"));
    assert_eq!(r.posted(&fork).len(), before, "nothing posted");
}

// ---------------------------------------------------------------------------
// wait_for_session
// ---------------------------------------------------------------------------

/// wait_for_session from a chat: an idle session returns at once with its reply; another project's below its rights has none
#[rt::test]
async fn wait_for_session_on_an_idle_session() {
    let r = World::new().await.rig();
    let own = ok(&r.call("wait_for_session", json!({ "sessionId": "peer" })).await);
    assert_eq!(own["notice"], UNTRUSTED_NOTICE);
    assert_eq!(own["state"], "idle");
    assert_eq!(own["reply"], "reply of peer");
    assert_eq!(own["timedOut"], false);
    assert_eq!(own["threadRef"], json!({ "threadId": "peer", "title": "Peer", "relation": "thread" }));
    let args = json!({ "sessionId": "near" });
    let near = ok(&r.call_as("wait_for_session", args, |caller| caller.runtime_mode = RuntimeMode::AutoAcceptEdits).await);
    assert_eq!(near.get("reply"), None);
    assert_eq!(near["contentOmitted"], true);
    assert_eq!(near.get("notice"), None);
    assert!(r.cards().is_empty(), "a same-workspace metadata read never cards");
    refused(&r.call("wait_for_session", json!({ "sessionId": "me" })).await, "PERMISSION_DENIED");
}

/// wait_for_session: an empty final reply says so; several sessions return when one settles; WAIT_CYCLE across projects
#[rt::test]
async fn wait_for_session_on_several() {
    let world = World::new().await;
    let empty = world.rig_with(vec![ThreadSnapshotPayload { items: vec![said(ThreadMessageRole::User, "go")], ..thread("peer") }]);
    let out = body(&empty.call("wait_for_session", json!({ "sessionId": "peer" })).await);
    assert_eq!(out["emptyReply"], true);
    assert!(out["hint"].is_string());
    let several = world.rig_with(vec![busy("peer")]);
    let many = body(&several.call("wait_for_session", json!({ "sessionIds": ["peer", "task"] })).await);
    let states: Vec<(&str, &str)> = many["sessions"].as_array().unwrap().iter().map(|s| (text(s, "sessionId"), text(s, "state"))).collect();
    assert_eq!(states, [("peer", "working"), ("task", "idle")]);
    let release = register_wait("far", "me").unwrap();
    refused(&several.call("wait_for_session", json!({ "sessionId": "far" })).await, "WAIT_CYCLE");
    drop(release);
}

// ---- The chat's blocking wait on a working chat (watch.rs settle_wait → wait.rs wait_while_working), ported from the old thread_wait tests ----

/// wait_for_session from a chat on a working chat: the bus ends the wait when it settles; the wait is registered while it lasts and released after
#[rt::test]
async fn wait_for_session_ends_when_the_chat_settles() {
    let r = World::new().await.rig_with(vec![working("peer")]);
    // The wait has read the target as working once it is watching the bus and has read its thread.
    let read_working = Deferred::<()>::new();
    let (seen_working, threads) = (read_working.promise(), r.threads.clone());
    r.api.on_fn(DaemonMethod::Get, &agent_chat_routes::thread("peer"), move |_| {
        let threads = threads.borrow();
        let current = &threads["peer"];
        if current.head.session.status == ThreadSessionStatus::Running {
            read_working.resolve(());
        }
        Ok(serving(current))
    });
    let watching = next_subscription(&r.api);
    let pending = r.call("wait_for_session", json!({ "sessionId": "peer", "timeoutSeconds": 600 }));
    watching.await;
    seen_working.await;
    assert!(waits_on("me", "peer"), "registered: a reverse wait would be a cycle");
    assert_eq!(register_wait("peer", "me").err().unwrap().code(), Some("WAIT_CYCLE"));
    let settled = ThreadSnapshotPayload {
        items: vec![said_in("t2", ThreadMessageRole::User, "go"), said_in("t2", ThreadMessageRole::Assistant, "Done: 3 issues.")],
        turns: vec![turn(), Turn { turn_id: Some("t2".into()), turn_count: Some(2), ..turn() }],
        ..thread("peer")
    };
    r.threads.borrow_mut().insert("peer".into(), settled);
    r.api.emit(&bus_event("session.updated", r.peer()));
    let out = ok(&pending.await);
    assert_eq!(out["state"], "idle");
    assert_eq!(out["reply"], "Done: 3 issues.");
    assert_eq!(out["timedOut"], false);
    assert_eq!(r.api.listener_count(), 0, "the bus listener is removed");
    assert!(!waits_on("me", "peer"), "released once it ended");
    drop(register_wait("peer", "me").unwrap());
}

/// wait_for_session from a chat: a cancelled wait is CANCELLED at once — listeners removed, nothing posted, the wait released
#[rt::test]
async fn wait_for_session_cancelled() {
    let r = World::new().await.rig_with(vec![working("peer")]);
    let controller = AbortController::new();
    let watching = next_subscription(&r.api);
    let pending = r.call_until("wait_for_session", json!({ "sessionId": "peer", "timeoutSeconds": 600 }), controller.signal());
    watching.await;
    controller.abort();
    refused(&pending.await, "CANCELLED");
    assert_eq!(r.api.listener_count(), 0);
    assert_eq!(r.posts(), 0, "the other chat is untouched");
    assert!(!waits_on("me", "peer"));
    drop(register_wait("peer", "me").unwrap());
}

/// wait_for_session from a chat: a timeout says timedOut and never stops the other chat
#[rt::test]
async fn wait_for_session_times_out() {
    let clock = Cell::new(date::parse_ms("2026-09-22T12:00:00.000Z").unwrap());
    let now = move || {
        clock.set(clock.get() + 3_600_000);
        clock.get()
    };
    let r = Rig { now: Some(Rc::new(now)), ..World::new().await.rig_with(vec![working("peer")]) };
    let out = ok(&r.call("wait_for_session", json!({ "sessionId": "peer", "timeoutSeconds": 1 })).await);
    assert_eq!(out["timedOut"], true);
    assert_eq!(out["state"], "working");
    assert_eq!(r.posts(), 0, "no interrupt, nothing posted");
    assert_eq!(r.api.listener_count(), 0);
    assert!(!waits_on("me", "peer"));
}

/// wait_for_session from an external client: attention after the cursor, timeoutSeconds, and a single session's state and reply
#[rt::test]
async fn wait_for_session_from_an_external_client() {
    let world = World::new().await;
    let activity = json!({ "state": "idle", "attention": "finished", "lastOutputAt": null, "needsAttentionAt": stamp(7) });
    let flagged =
        SessionSummary { title: "Peer".into(), activity: Some(json::from_value(activity).unwrap()), ..tab("peer", &world.own) };
    let sessions = world.tabs().into_iter().filter(|session| session.id != "peer").chain([flagged]).collect();
    let r = world.rig_of(sessions, vec![]);
    let out = ok(&r.external("wait_for_session", json!({ "sessionId": "peer", "after": stamp(1), "timeoutSeconds": 1 })).await);
    assert_eq!(out["cursor"], json!(stamp(7)));
    assert_eq!(out["state"], "idle");
    assert_eq!(out["reply"], "reply of peer");
    refused(&r.external("wait_for_session", json!({ "sessionId": "peer", "project": "x/y" })).await, "INVALID_ARGUMENT");
    // timeoutMs is gone.
    refused(&r.external("wait_for_session", json!({ "timeoutMs": 1_000 })).await, "INVALID_ARGUMENT");
}

/// external fork_session and merge_back_session: a fork through a turn is nobody's child, a merge-back answers its delivery, and mergeId + action
/// passes the host's refusal
#[rt::test]
async fn external_fork_and_merge_back() {
    let world = World::new().await;
    let mut sessions = world.tabs();
    sessions.push(tab("f9", &world.own));
    let turns = vec![turn(), Turn { turn_id: Some("t2".into()), turn_count: Some(2), ..turn() }];
    let r = world.rig_of(sessions, vec![ThreadSnapshotPayload { turns, ..thread("peer") }]);
    let fork = agent_chat_routes::fork("peer");
    let of_peer = json!({ "parentThreadId": "peer", "relation": "fork", "createdAt": stamp(1) });
    r.post(&fork, answer(200, json!({ "session": json::to_value(&tab("f9", &world.own)), "strategy": "native", "lineage": of_peer })));
    let forked = ok(&r.external("fork_session", json!({ "sessionId": "peer", "throughTurn": 1, "title": "B" })).await);
    assert_eq!(forked["strategy"], "native");
    assert_eq!(forked["session"]["id"], "f9");
    let req = &r.posted(&fork)[0];
    assert_eq!(req["turnId"], "t1");
    assert_eq!(req["role"], "assistant");
    assert_eq!(req.get("agentCreated"), None, "an external client's fork is nobody's child");
    let merge_back = agent_chat_routes::merge_back("fork");
    let merged = json!({ "parentSessionId": "me", "delivery": "sent", "mergeId": "m2", "seq": 4 });
    r.post(&merge_back, answer(200, merged.clone()));
    assert_eq!(body(&r.external("merge_back_session", json!({ "sessionId": "fork", "text": "Use B." })).await), merged);
    assert_eq!(r.posted(&merge_back)[0].get("causedBy"), None);
    r.post(&agent_chat_routes::merge_back_item("me", "m2"), refusal(409, "TARGET_BUSY", "It is working."));
    let args = json!({ "sessionId": "me", "mergeId": "m2", "action": "deliver" });
    refused(&r.external("merge_back_session", args).await, "TARGET_BUSY");
}

// ---------------------------------------------------------------------------
// Working directories by real path, and waits that fail or are cancelled
// ---------------------------------------------------------------------------

/// cwd containment is by real paths: a link out of the sandbox or into another project is refused, for both audiences
#[rt::test]
async fn cwd_containment_is_by_real_paths() {
    let world = World::new().await;
    let r = world.rig();
    r.create_routes();
    let external = |cwd: &str| r.external("create_session", json!({ "project": "jaspersito/orquester", "agent": "claude", "cwd": cwd }));
    refused(&external("escape").await, "PATH_NOT_ALLOWED");
    refused(&external("sidestep").await, "PERMISSION_DENIED");
    // A chat: the gate classifies the link by its target (outside → denied), and the tool re-checks.
    refused(&r.call("create_session", json!({ "prompt": "x", "cwd": "escape" })).await, "PERMISSION_DENIED");
    refused(&r.call("create_session", json!({ "prompt": "x", "cwd": "sidestep" })).await, "PERMISSION_DENIED");
    assert!(r.posted("/api/sessions").is_empty(), "no tab was opened");
    // A project directory that links out of the sandbox is no project to the gate (never the lexical path).
    let mut sessions = world.tabs();
    sessions.push(tab("odd", &format!("{}/jaspersito/linked", world.ws)));
    let linked = world.rig_of(sessions, vec![]);
    refused(&linked.call("wait_for_session", json!({ "sessionId": "odd" })).await, "PERMISSION_DENIED");
}

/// a reply the waiter took whose result never reached the provider is released, so it comes again as a message
#[rt::test]
async fn an_undelivered_reply_is_released() {
    let r = World::new().await.rig();
    r.reply_routes("peer");
    // The release route is the receipt the test waits on (no event-loop counting).
    let release = agent_chat_routes::reply_subscription_release("peer", "sub-1");
    let released_once = Deferred::<()>::new();
    let released = released_once.promise();
    r.api.on_fn(DaemonMethod::Post, &release, move |_| {
        released_once.resolve(());
        Ok(answer(200, json!({ "released": true, "state": "done" })))
    });
    let undelivered = Deferred::<bool>::new();
    let delivered = undelivered.promise();
    let args = json!({ "sessionId": "peer", "text": "hi" });
    let result = r.call_as("send_message", args, |caller| caller.delivered = Some(delivered)).await;
    assert_eq!(body(&result)["reply"], "Found 3 issues.");
    assert!(r.posted(&release).is_empty(), "nothing released while the result may still arrive");
    undelivered.resolve(false);
    released.await;
    assert_eq!(r.posted(&release).len(), 1);
}

/// an external wait uploads nothing for a message that is never sent, and posts nothing once cancelled
#[rt::test(paused)]
async fn an_external_wait_never_sent_uploads_nothing() {
    let world = World::new().await;
    let r = world.rig_with(vec![busy("peer")]);
    r.post("/api/sessions/peer/turn", refusal(409, "TURN_NOT_IDLE", "working"));
    let attachments = json!([{ "name": "a.png", "base64": encoded("png") }]);
    let args = json!({ "sessionId": "peer", "text": "see", "timeoutSeconds": 1, "attachments": attachments });
    let timed_out = body(&r.external("send_message", args).await);
    assert_eq!(timed_out["sent"], false);
    assert!(r.api.uploads.borrow().is_empty(), "no orphaned upload");
    assert!(r.posted("/api/sessions/peer/turn").is_empty());
    // Cancelled while it waits for the session after a refused post: no further post, ever.
    let later = world.rig_with(vec![busy("peer")]);
    let first_refused = Deferred::<()>::new();
    let first_post = first_refused.promise();
    later.api.on_fn(DaemonMethod::Post, "/api/sessions/peer/turn", move |_| {
        first_refused.resolve(());
        Ok(refusal(409, "TURN_NOT_IDLE", "working"))
    });
    let controller = AbortController::new();
    let args = json!({ "sessionId": "peer", "text": "hi", "timeoutSeconds": 60 });
    let running = later.run("send_message", args, ToolCaller::External, controller.signal());
    first_post.await;
    controller.abort();
    later.threads.borrow_mut().insert("peer".into(), thread("peer"));
    later.api.emit(&bus_event("session.updated", later.peer()));
    let cancelled = running.await;
    assert_eq!(cancelled.is_error, Some(true));
    assert_eq!(later.posted("/api/sessions/peer/turn").len(), 1, "the one refused post only");
}

/// a failed wait is worded by why: a message follows only for WAIT_CYCLE / HOST_UNAVAILABLE; another wait or a gone subscription says so
#[rt::test]
async fn a_failed_wait_is_worded_by_why() {
    let world = World::new().await;
    let cases = [
        (409, "WAIT_CYCLE", true, "delivered to you as a new message"),
        (503, "HOST_UNAVAILABLE", true, "delivered to you as a new message"),
        (409, "COMMAND_REJECTED", false, "another wait of this chat already holds its reply"),
        (404, "THREAD_NOT_FOUND", false, "No reply will come here"),
        (403, "PERMISSION_DENIED", false, "unknown"),
    ];
    for (status, failure, notify, hint) in cases {
        let r = world.rig();
        let queued = json!({ "subscriptionId": "sub-1", "commandId": "cmd-1", "delivery": "queued", "queueEntryId": "cmd-1" });
        r.post(&agent_chat_routes::reply_subscriptions("peer"), answer(200, queued));
        r.post(&agent_chat_routes::reply_subscription_wait("peer", "sub-1"), refusal(status, failure, "nope"));
        let out = body(&r.call("send_message", json!({ "sessionId": "peer", "text": "hi" })).await);
        assert_eq!(out["willNotify"], notify, "{failure}");
        assert_eq!(out["delivery"], "queued", "{failure}");
        let said = text(&out, "hint");
        assert!(said.contains(hint), "{failure}: {said}");
        assert!(said.contains("not send it again") || said.contains("before sending again"), "{failure}: {said}");
        assert!(notify || !said.contains("will be delivered"), "{failure}: {said}");
    }
}

// ---------------------------------------------------------------------------
// A chat that would give a box an account it does not use yet
// ---------------------------------------------------------------------------

/// The own project is a project box; a chat on it has token.get for what a session there uses, as `boxUsesAccount` says.
fn box_rig(world: &Rc<World>) -> (Rig, Rc<RefCell<Vec<Value>>>) {
    let r = world.rig();
    let listed = [account("acc-1", "claude", "work", None), account("acc-2", "claude", "side", None), account("cx-1", "codex", "codex one", None)];
    let defaults = json!({ "claude": "acc-1", "codex": "cx-1", "grok": null });
    r.get("/api/agent-accounts", answer(200, json!({ "accounts": listed, "defaults": defaults })));
    let (sessions, own) = (r.sessions.clone(), world.own.clone());
    // Whether a session `of` the box runs as that account.
    let uses = move |of: Rc<dyn Fn(&SessionSummary) -> bool>| -> Rc<dyn Fn(&str) -> bool> {
        let sessions = sessions.clone();
        Rc::new(move |account_id| sessions.borrow().iter().any(|session| of(session) && session.account_id.as_deref() == Some(account_id)))
    };
    r.api.optional.borrow_mut().boxes_of_chat = Some(Rc::new(move |target| {
        let mut boxes = vec![];
        if target.project_path == own {
            let own = own.clone();
            let uses_account = uses(Rc::new(move |session| session.project_path == own));
            boxes.push(DaemonChatBox { box_id: "box-1".into(), label: "orquester".into(), uses_account });
        }
        if target.thread_id.as_deref() == Some("near") {
            let uses_account = uses(Rc::new(|session| session.id == "near"));
            boxes.push(DaemonChatBox { box_id: "tmp-1".into(), label: "Hetzner · CX22".into(), uses_account });
        }
        boxes
    }));
    let creates = r.create_routes();
    (r, creates)
}

/// The first card's `fields` rows' values, and its warnings.
fn card_says(r: &Rig) -> (Vec<String>, Vec<String>) {
    let card = &r.cards()[0];
    let (mut values, mut warnings) = (vec![], vec![]);
    for section in card["sections"].as_array().unwrap() {
        match text(section, "kind") {
            "fields" => values.extend(section["rows"].as_array().unwrap().iter().map(|row| text(row, "value").to_owned())),
            "warning" => warnings.push(text(section, "text").to_owned()),
            _ => {}
        }
    }
    (values, warnings)
}

/// A chat on the host, in the workspace's other project.
fn near_on_the_host(world: &World) -> impl FnOnce(&mut ThreadCaller) + use<> {
    let same = world.same.clone();
    move |caller| {
        caller.thread_id = "near".into();
        caller.project_path = same.clone();
        caller.cwd = same;
    }
}

/// create_session with an account new to the box: a spend card in Full access naming account and VM, no grant, and the approved id runs
#[rt::test]
async fn create_session_with_an_account_new_to_the_box() {
    let (r, creates) = box_rig(&World::new().await);
    ok(&r.call("create_session", json!({ "prompt": "go", "accountId": "acc-2" })).await);
    let card = &r.cards()[0];
    assert_eq!((&card["kind"], &card["family"], &card["grantOptions"]), (&json!("spend"), &json!("accounts"), &json!([])));
    let (values, warnings) = card_says(&r);
    assert!(values.iter().any(|value| value == "side") && values.iter().any(|value| value == "orquester"), "{values:?}");
    assert!(warnings.iter().any(|warning| warning.contains("can read this login")), "{warnings:?}");
    assert!(r.port.grant_queries.borrow().is_empty());
    assert_eq!(creates.borrow()[0]["chat"]["accountId"], "acc-2");
    assert_eq!(creates.borrow()[0]["accountId"], "acc-2");
}

/// create_session on a box: an account already in use opens no card, inherited or named; a host project is unaffected
#[rt::test]
async fn create_session_with_an_account_in_use() {
    let world = World::new().await;
    let (r, creates) = box_rig(&world);
    ok(&r.call("create_session", json!({ "prompt": "go" })).await);
    ok(&r.call("create_session", json!({ "prompt": "go", "accountId": "acc-1" })).await);
    ok(&r.call("create_session", json!({ "prompt": "go", "project": world.same, "accountId": "acc-2" })).await);
    assert_eq!(creates.borrow().len(), 3);
    assert_eq!(r.cards_where("kind", "spend"), 0);
}

/// create_session resolves the account before the card: the default a call names none for, and one a host chat targets a box with
#[rt::test]
async fn create_session_resolves_the_account_before_the_card() {
    let world = World::new().await;
    let (from_box, creates) = box_rig(&world);
    ok(&from_box.call("create_session", json!({ "prompt": "go", "agent": "codex", "model": "gpt-5" })).await);
    assert_eq!(from_box.cards()[0]["family"], "accounts");
    let (values, warnings) = card_says(&from_box);
    assert!(values.iter().any(|value| value == "codex one"), "{values:?}");
    assert!(warnings.iter().any(|warning| warning.contains("Codex tokens last about 10 days")), "{warnings:?}");
    assert_eq!(creates.borrow()[0]["chat"]["accountId"], "cx-1", "the pinned default, not whatever is default later");

    let (from_host, _) = box_rig(&world);
    let args = json!({ "prompt": "go", "project": world.own, "accountId": "acc-2" });
    ok(&from_host.call_as("create_session", args, near_on_the_host(&world)).await);
    let card = &from_host.cards()[0];
    assert_eq!((&card["kind"], &card["family"]), (&json!("spend"), &json!("accounts")));
}

/// create_session with a new account: nothing launches when denied, while planning, for a workflow's chat in another project, or if run is reached
/// without a card
#[rt::test]
async fn create_session_with_a_new_account_never_launches_unapproved() {
    let world = World::new().await;
    let args = || json!({ "prompt": "go", "accountId": "acc-2" });
    let (denied, creates) = box_rig(&world);
    denied.port.answer_with(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
    refused(&denied.call("create_session", args()).await, "APPROVAL_DENIED");
    assert!(creates.borrow().is_empty());

    let (planning, _) = box_rig(&world);
    let out = planning.call_as("create_session", args(), |caller| caller.planning = true).await;
    refused(&out, "PERMISSION_DENIED");
    assert!(text(&body(&out), "message").contains("quota"));
    assert!(planning.cards().is_empty());

    let (owned, _) = box_rig(&world);
    let by_a_workflow = |caller: &mut ThreadCaller| {
        near_on_the_host(&world)(caller);
        caller.workflow_owned = true;
    };
    let there = json!({ "prompt": "go", "project": world.own, "accountId": "acc-2" });
    refused(&owned.call_as("create_session", there, by_a_workflow).await, "PERMISSION_DENIED");
    assert!(owned.cards().is_empty());

    let (direct, creates) = box_rig(&world);
    let caller = ToolCaller::Thread(world.caller());
    let base = ScopeContext { api: direct.api.clone(), signal: AbortSignal::never(), now: Rc::new(time::now_ms), caller };
    let tool = tool_by_name("create_session", Some(Audience::Chat)).unwrap();
    let error = (tool.run)(args().as_object().unwrap().clone(), CallContext::new(base, CallTurn::external())).await.err().unwrap();
    assert_eq!(error.code(), Some("PERMISSION_DENIED"));
    assert!(creates.borrow().is_empty());
}

/// a legacy alias of create_session opens the same card
#[rt::test]
async fn a_legacy_alias_opens_the_same_card() {
    let (r, creates) = box_rig(&World::new().await);
    ok(&r.legacy("thread_create", json!({ "prompt": "go", "accountId": "acc-2" })).await);
    assert_eq!(r.cards()[0]["family"], "accounts");
    assert_eq!(creates.borrow()[0]["chat"]["accountId"], "acc-2");
}

/// fork_session: another account or another agent's default new to the box needs the card and runs as pinned; the original's own opens none
#[rt::test]
async fn fork_session_with_an_account_new_to_the_box() {
    let world = World::new().await;
    let (r, _) = box_rig(&world);
    let fork = agent_chat_routes::fork("me");
    let of_me = json!({ "parentThreadId": "me", "relation": "fork", "createdAt": stamp(1) });
    r.post(&fork, answer(200, json!({ "session": json::to_value(&tab("f1", &world.own)), "strategy": "native", "lineage": of_me })));
    ok(&r.call("fork_session", json!({})).await);
    assert_eq!(r.cards_where("kind", "spend"), 0);
    ok(&r.call("fork_session", json!({ "accountId": "acc-2" })).await);
    let card = r.cards().pop().unwrap();
    assert_eq!((&card["kind"], &card["family"]), (&json!("spend"), &json!("accounts")));
    assert_eq!(r.posted(&fork).last().unwrap()["accountId"], "acc-2");
    ok(&r.call("fork_session", json!({ "agent": "codex", "model": "gpt-5" })).await);
    assert_eq!(r.cards_where("family", "accounts"), 2);
    assert_eq!(r.posted(&fork).last().unwrap()["accountId"], "cx-1");
}

/// update_session: switching a child to an account new to its box needs the card; one in use does not; a temporary box's owner counts
#[rt::test]
async fn update_session_with_an_account_new_to_the_box() {
    let (r, _) = box_rig(&World::new().await);
    for id in ["task", "near"] {
        r.post(&agent_chat_routes::account(id), answer(200, json!({ "seq": 3 })));
    }
    for session in r.sessions.borrow_mut().iter_mut().filter(|session| session.id == "near") {
        *session = child(session.clone(), "me", "opened");
    }
    let switch = |id: &str, account_id: &str| r.call("update_session", json!({ "sessionId": id, "accountId": account_id }));
    ok(&switch("task", "acc-1").await);
    assert_eq!(r.cards_where("family", "accounts"), 0);
    ok(&switch("task", "acc-2").await);
    assert_eq!(r.cards_where("family", "accounts"), 1);
    // A host chat that owns a temporary box.
    ok(&switch("near", "acc-2").await);
    assert_eq!(r.cards_where("family", "accounts"), 2);
    let switched: Vec<(String, Value)> = {
        let calls = r.api.calls.borrow();
        let switches = calls.iter().filter(|call| call.method == DaemonMethod::Post && call.path.ends_with("/account"));
        switches.map(|call| (call.path.clone(), call.body.as_ref().unwrap()["accountId"].clone())).collect()
    };
    let (task, near) = (agent_chat_routes::account("task"), agent_chat_routes::account("near"));
    assert_eq!(switched, [(task.clone(), json!("acc-1")), (task, json!("acc-2")), (near, json!("acc-2"))]);
    r.port.answer_with(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
    // Another family's account is refused before any card.
    refused(&switch("task", "cx-1").await, "INVALID_ARGUMENT");
}
