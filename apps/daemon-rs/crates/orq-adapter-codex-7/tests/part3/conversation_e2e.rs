//! Port of apps/daemon/src/mcp/tools/conversation.e2e.test.ts
//!
//! Delegate result delivery through the real reply router and lineage queue. The full review/notify/wait/exchange workflow is owned by
//! `scenarios.rs`.
use crate::assert_match;
use crate::support::*;
use indexmap::IndexMap;
use mcp_sdk::types::CallToolResult;
use orq_adapter_codex_7::mcp::testing::scenario_world::out;
use orq_agent_chat_1::agent_chat::lineage::{LineageService, LineageServiceOptions, LineageSessions};
use orq_agent_chat_6::agent_chat::lineage_routes::gate_session_create_body;
use orq_agent_chat_6::agent_chat::replies::{ReplyError, ReplyRouter, ReplyRouterOptions};
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{CallerPrincipal, agent_chat_routes, parse_thread_message};
use orq_auth_1::session_tools::route::{SessionToolThread, build_thread_caller};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, FakeDaemonApiOverrides, bus_event, head_from_thread_read};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::ToolCaller;
use orq_mcp_catalog_2::mcp::catalog::tool_by_name;
use rt::abort::AbortSignal;
use rt::json::int;
use rt::testing::{TempDir, temp_dir};

fn answered(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}
fn refused(status: i64, code: &str, message: &str) -> DaemonResponse {
    answered(status, json!({ "error": { "code": code, "message": message } }))
}

fn registry() -> Value {
    let agent = |id: &str, name: &str| {
        json!({ "id": id, "kind": "agent", "name": name, "bin": [id], "enabled": true, "installState": "idle", "chat": { "adapter": id } })
    };
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [agent("claude", "Claude Code"), agent("codex", "Codex")] })
}
fn providers() -> Value {
    let provider = |id: &str| {
        json!({
            "id": id, "refIds": [id], "installed": true, "version": "1", "status": "ready", "auth": { "status": "authenticated" }, "checkedAt": "t",
            "slashCommands": [], "skills": [], "capabilities": { "showPlanModeToggle": id == "claude" },
            "models": [{ "slug": format!("{id}-default"), "name": "Default", "isDefault": true, "capabilities": null }],
        })
    };
    json!({ "hostInstanceId": "h", "providers": [provider("claude"), provider("codex")] })
}

struct FakeThread {
    seq: i64,
    runtime_mode: Value,
    turns: Vec<Value>,
    items: Vec<Value>,
    events: Vec<Value>,
}
impl FakeThread {
    fn active(&self) -> Option<&Value> {
        self.turns.iter().find(|turn| turn["state"] == "running" || turn["state"] == "pending")
    }
    /// A turn on the host: posted (agent-caused carries `causedBy`) or the user's own.
    fn start_turn(&mut self, id: i64, body: &Value, command_id: Option<&str>) {
        let message_id = format!("msg-{id}");
        let running = self.active().map(|turn| turn["turnId"].clone());
        let of_turn = running.clone().unwrap_or_default();
        self.seq += 1;
        self.events.push(json!({ "seq": self.seq, "type": "thread.message-sent", "commandId": command_id, "payload": {
            "messageId": message_id, "role": "user", "text": body["input"], "turnId": of_turn,
        } }));
        let mut item = json!({
            "kind": "message", "id": message_id, "role": "user", "text": body["input"], "turnId": of_turn, "streaming": false, "createdAt": "t",
            "updatedAt": "t",
        });
        if rt::json::truthy(&body["context"]) {
            item["context"] = body["context"].clone();
        }
        self.items.push(item);
        if running.is_none() {
            self.seq += 1;
            self.events.push(json!({ "seq": self.seq, "type": "thread.turn-start-requested", "commandId": command_id, "payload": {
                "turnId": null, "messageId": message_id,
            } }));
            let mut turn = json!({
                "turnId": format!("turn-{id}"), "state": "running", "turnCount": self.turns.len() + 1, "requestedAt": "t", "startedAt": "t",
                "completedAt": null, "assistantMessageId": null, "userMessageId": message_id,
            });
            if rt::json::truthy(&body["causedBy"]) {
                turn["causedBy"] = body["causedBy"].clone();
            }
            self.turns.push(turn);
        }
    }
}

/// The daemon as the tools and the services see it: tabs, threads on a fake host (receipts, `ifIdle`, events by seq), session creation behind the
/// real principal gate, and the socket-only reply-subscription routes answered by the real router.
#[derive(Default)]
struct Daemon {
    root: String,
    sessions: RefCell<IndexMap<String, Value>>,
    threads: RefCell<IndexMap<String, FakeThread>>,
    receipts: RefCell<IndexMap<String, DaemonResponse>>,
    posts: RefCell<Vec<(String, Value)>>,
    ids: Cell<i64>,
    router: RefCell<Option<Rc<ReplyRouter>>>,
    api: RefCell<Option<Rc<FakeDaemonApi>>>,
}
impl LineageSessions for Daemon {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.sessions.borrow().get(id).map(|tab| rt::json::from_value(tab.clone()).unwrap())
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        self.sessions.borrow().values().map(|tab| rt::json::from_value(tab.clone()).unwrap()).collect()
    }
}
impl Daemon {
    fn next_id(&self) -> i64 {
        self.ids.set(self.ids.get() + 1);
        self.ids.get()
    }
    fn project(&self) -> String {
        join(&[&self.root, "w", "jaspersito/orquester"])
    }
    fn snapshot_of(&self, id: &str) -> Value {
        let (threads, sessions) = (self.threads.borrow(), self.sessions.borrow());
        let (thread, tab) = (&threads[id], &sessions[id]);
        let running = thread.active();
        json!({
            "head": {
                "id": id, "projectPath": tab["projectPath"], "cwd": tab["cwd"], "title": tab["title"], "adapter": tab["refId"], "refId": tab["refId"],
                "accountId": "", "home": "system",
                "modelSelection": { "model": format!("{}-default", tab["refId"].as_str().unwrap()), "options": [] },
                "runtimeMode": thread.runtime_mode,
                "session": {
                    "status": if running.is_some() { "running" } else { "ready" }, "activeTurnId": running.map(|turn| &turn["turnId"]), "lastError": null,
                },
                "turnCount": thread.turns.len(), "seq": thread.seq, "createdAt": "t", "updatedAt": "t",
            },
            "items": thread.items, "turns": thread.turns, "checkpoints": [], "pending": { "approvals": [], "userInputs": [] }, "roster": [],
            "seq": thread.seq,
        })
    }
    fn touch(&self, id: &str) {
        let payload = {
            let (mut sessions, threads) = (self.sessions.borrow_mut(), self.threads.borrow());
            if let (Some(tab), Some(thread)) = (sessions.get_mut(id), threads.get(id)) {
                tab["chatSessionStatus"] = if thread.active().is_some() { "running" } else { "ready" }.into();
                if let Some(last) = thread.turns.last() {
                    tab["latestTurn"] =
                        json!({ "turnId": last["turnId"], "state": last["state"], "startedAt": "t", "completedAt": last["completedAt"] });
                }
            }
            sessions.get(id).cloned().unwrap_or_else(|| json!({ "id": id }))
        };
        let api = self.api.borrow().clone().unwrap();
        api.emit(&bus_event("session.updated", payload));
    }
    fn add_tab(&self, id: &str, over: Value, runtime_mode: Value) {
        let mut tab = json!({
            "id": id, "kind": "agent-chat", "refId": "claude", "title": id, "projectPath": self.project(), "cwd": self.project(), "cols": 0, "rows": 0,
            "status": "running", "order": self.sessions.borrow().len(), "createdAt": "2026-10-15T00:00:00.000Z", "chatSessionStatus": "ready",
        });
        rt::json::spread(tab.as_object_mut().unwrap(), &over);
        self.sessions.borrow_mut().insert(id.to_owned(), tab);
        let thread = FakeThread { seq: 1, runtime_mode, turns: Vec::new(), items: Vec::new(), events: Vec::new() };
        self.threads.borrow_mut().insert(id.to_owned(), thread);
    }
    async fn request(self: Rc<Self>, method: DaemonMethod, path: String, opts: DaemonRequestOptions) -> rt::Result<DaemonResponse> {
        let (get, post) = (method == DaemonMethod::Get, method == DaemonMethod::Post);
        match path.as_str() {
            "/api/sessions" if get => return Ok(answered(200, self.sessions.borrow().values().cloned().collect())),
            "/api/registry" if get => return Ok(answered(200, registry())),
            "/api/agent-accounts" if get => return Ok(answered(200, json!({ "accounts": [], "defaults": {} }))),
            "/api/workspaces" | "/api/accounts" if get => return Ok(answered(200, json!([]))),
            "/api/sessions" if post => {
                // The route's principal gate: `agentCreated` only from the parent's own agent.
                let body = gate_session_create_body(opts.body.unwrap_or_default(), opts.principal.as_ref());
                let id = format!("chat-{}", self.next_id());
                let mut over = json!({ "refId": body["refId"], "title": body["title"], "projectPath": body["projectPath"], "cwd": body["cwd"] });
                let lineage = &body["chat"]["lineage"];
                if rt::json::truthy(lineage) {
                    over["lineage"] = lineage.clone();
                    over["lineage"]["createdAt"] = "t".into();
                    over["lineage"]["delegationDepth"] = 1.into();
                }
                self.add_tab(&id, over, body["chat"]["runtimeMode"].clone());
                return Ok(answered(200, self.sessions.borrow()[&id].clone()));
            }
            _ if get && path == agent_chat_routes::PROVIDERS => return Ok(answered(200, providers())),
            _ => {}
        }
        let Some(found) = rt::re!(r"^\/api\/sessions\/([^/]+)\/(head|thread|turn|reply-subscriptions)$").exec(&path) else {
            return Ok(refused(404, "NOT_FOUND", &format!("no route {method} {path}")));
        };
        let id = rt::uri::decode_uri_component(found.str(1))?;
        match found.str(2) {
            "head" | "thread" if get && !self.threads.borrow().contains_key(&id) => Ok(refused(404, "THREAD_NOT_FOUND", "gone")),
            "head" if get => {
                let read = answered(200, json!({ "kind": "snapshot", "thread": self.snapshot_of(&id) }));
                Ok(head_from_thread_read(read, opts.query.as_ref()))
            }
            "thread" if get => {
                let Some(after) = opts.query.as_ref().and_then(|query| query.get("after")) else {
                    return Ok(answered(200, json!({ "kind": "snapshot", "thread": self.snapshot_of(&id) })));
                };
                let after: i64 = after.parse().unwrap();
                let threads = self.threads.borrow();
                let events: Vec<_> = threads[&id].events.iter().filter(|event| int(&event["seq"]).unwrap() > after).collect();
                Ok(answered(200, json!({ "kind": "events", "seq": threads[&id].seq, "events": events })))
            }
            "turn" if post => {
                let body = opts.body.unwrap();
                let command_id = string(&body["commandId"]);
                if let Some(recorded) = self.receipts.borrow().get(&command_id) {
                    return Ok(recorded.clone());
                }
                if body["ifIdle"] == true && self.threads.borrow()[&id].active().is_some() {
                    return Ok(refused(409, "TURN_NOT_IDLE", "working"));
                }
                self.posts.borrow_mut().push((id.clone(), body.clone()));
                let turn = self.next_id();
                let seq = {
                    let mut threads = self.threads.borrow_mut();
                    threads[&id].start_turn(turn, &body, Some(&command_id));
                    threads[&id].seq
                };
                let answer = answered(200, json!({ "seq": seq }));
                self.receipts.borrow_mut().insert(command_id, answer.clone());
                self.touch(&id);
                Ok(answer)
            }
            "reply-subscriptions" if post => {
                let router = self.router.borrow().clone().unwrap();
                match router.subscribe(&id, &opts.body.unwrap_or_default(), opts.principal as Option<CallerPrincipal>).await {
                    Ok(subscribed) => Ok(answered(200, rt::json::to_value(&subscribed))),
                    Err(error) => match error.downcast_ref::<ReplyError>() {
                        Some(refusal) => Ok(refused(refusal.code.status(), refusal.code.as_str(), &error.message())),
                        None => Err(error),
                    },
                }
            }
            _ => Ok(refused(404, "NOT_FOUND", &format!("no route {method} {path}"))),
        }
    }
}

struct World {
    daemon: Rc<Daemon>,
    api: Rc<FakeDaemonApi>,
    queue: Rc<LineageService>,
    router: Rc<ReplyRouter>,
    calls: Cell<i64>,
    _root: TempDir,
}
fn world() -> World {
    let root = temp_dir("umcp-t8-e2e-");
    let daemon = Rc::new(Daemon { root: root.to_string(), ..Default::default() });
    rt::fs::sync::mkdir(&daemon.project(), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    let api = FakeDaemonApi::new();
    api.fs_root.replace(root.to_string());
    api.workspaces_dir.replace(root.join("w"));
    let served = daemon.clone();
    let request = move |method, path, opts| Box::pin(served.clone().request(method, path, opts)) as rt::LocalBoxFuture<'static, _>;
    api.overrides.replace(FakeDaemonApiOverrides { request: Some(Rc::new(request)), ..Default::default() });
    daemon.api.replace(Some(api.clone()));

    let n = Rc::new(Cell::new(0));
    let next = |prefix: &'static str| -> Option<Rc<dyn Fn() -> String>> {
        let n = n.clone();
        Some(Rc::new(move || {
            n.set(n.get() + 1);
            format!("{prefix}-{}", n.get())
        }))
    };
    let queue = LineageService::new(LineageServiceOptions {
        recheck_ms: Some(0),
        new_id: next("m"),
        set_pending_merges: Some(Rc::new(|_, _| {})),
        ..LineageServiceOptions::new(daemon.clone(), root.join("appdir/agent-merge-outbox.json"))
    });
    let router = ReplyRouter::new(ReplyRouterOptions {
        recheck_ms: Some(0),
        new_id: next("id"),
        ..ReplyRouterOptions::new(root.join("appdir/agent-reply-outbox.json"), daemon.clone(), queue.clone())
    });
    daemon.router.replace(Some(router.clone()));
    World { daemon, api, queue, router, calls: Cell::new(0), _root: root }
}
impl World {
    async fn start(&self) {
        self.queue.load().await;
        self.router.load().await;
        self.queue.set_delivery_listener(self.router.clone());
        self.queue.attach_api(self.api.clone());
        self.router.when_ready().await;
    }
    /// A tool call from a chat, its caller derived as the chat route derives it.
    async fn call(&self, thread_id: &str, name: &str, args: Value) -> CallToolResult {
        let tab = self.daemon.sessions.borrow()[thread_id].clone();
        let agent = rt::json::from_value(tab["refId"].clone()).unwrap();
        let thread = SessionToolThread::new(string(&tab["projectPath"]), string(&tab["cwd"]), agent);
        self.calls.set(self.calls.get() + 1);
        let caller = build_thread_caller(&*self.api, thread_id, &thread, &format!("call-{}", self.calls.get()), None).await.unwrap();
        let api: Rc<dyn DaemonApi> = self.api.clone();
        let deps = ExecutorDeps {
            approvals: Some(None),
            lookup: Some(Rc::new(|tool, audience| tool_by_name(tool, Some(audience)))),
            new_id: Some(Rc::new(|| "ex-1".to_owned())),
            ..Default::default()
        };
        let env = CallEnv { caller: ToolCaller::Thread(caller), api, signal: AbortSignal::never(), principal: None };
        execute_tool_call(&deps, ToolCall::new(name, args), env).await
    }
    /// The user types into a chat: a user-authored turn (no exchange).
    fn user_turn(&self, id: &str, text: &str) {
        let turn = self.daemon.next_id();
        self.daemon.threads.borrow_mut()[id].start_turn(turn, &json!({ "input": text }), None);
        self.daemon.touch(id);
    }
    /// The chat's running turn ends with its final reply.
    fn settle(&self, id: &str, reply: &str) {
        {
            let mut threads = self.daemon.threads.borrow_mut();
            let thread = &mut threads[id];
            let turn = thread.turns.iter_mut().find(|turn| turn["state"] == "running" || turn["state"] == "pending").expect("a running turn");
            turn["state"] = "completed".into();
            turn["completedAt"] = "t".into();
            let turn_id = string(&turn["turnId"]);
            thread.items.push(json!({
                "kind": "message", "id": format!("a-{turn_id}"), "role": "assistant", "text": reply, "turnId": turn_id, "streaming": false,
                "createdAt": "t", "updatedAt": "t",
            }));
            thread.seq += 1;
        }
        self.daemon.touch(id);
    }
    /// Lets every lane, evaluation and write settle (no clock): the queue and the router until neither has work.
    async fn drain(&self) {
        loop {
            self.queue.when_idle().await;
            self.router.when_idle().await;
            if !self.queue.has_work_in_flight() && !self.router.has_work_in_flight() {
                return;
            }
        }
    }
}

/// "a delegate's final reply is its result, delivered to the parent; the delegate is refused merge-back"
#[rt::test]
async fn a_delegates_final_reply_is_delivered_to_the_parent() {
    let w = world();
    w.daemon.add_tab("claude", json!({ "title": "Lead" }), json!("full-access"));
    w.start().await;
    w.user_turn("claude", "Split the work.");
    let delegated = w.call("claude", "create_session", json!({ "prompt": "Write the migration.", "delegate": true })).await;
    assert_eq!(delegated.is_error, None, "{}", out(&delegated));
    let task = string(&out(&delegated)["sessionId"]);
    assert_eq!(w.daemon.sessions.borrow()[&task]["lineage"]["relation"], "delegate");
    w.drain().await;
    let refused = out(&w.call(&task, "merge_back_session", json!({ "text": "Here it is." })).await);
    assert_eq!(refused["code"], "INVALID_ARGUMENT");
    assert_match!(refused["message"], "delivered to your parent automatically");
    w.settle("claude", "Delegated.");
    w.settle(&task, "Migration written: 0042_auth.sql.");
    w.drain().await;
    let result: Vec<_> = w.daemon.posts.borrow().iter().filter(|(to, _)| to == "claude").map(|(_, body)| string(&body["input"])).collect();
    assert_eq!(result.len(), 1);
    assert_match!(parse_thread_message(&result[0]).unwrap().body, r"0042_auth\.sql");
    w.queue.stop().await.unwrap();
}
