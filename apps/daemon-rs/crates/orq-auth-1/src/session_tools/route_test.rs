//! Port of apps/daemon/src/session-tools/route.test.ts: the daemon's socket-only session-tool route, driven by the agent host's own forwarder over a
//! real unix socket (design 2026-10-14 §1.1). The context is derived server-side, the host's bearer is required, a cancelled call aborts its handler,
//! and a daemon that is gone is an error result: never a failure or a hang.
use super::*;
use crate::session_tools::testing::{TEST_PNG_BASE64, TestChatTool, test_chat_tool, test_chat_tools};
use fastify::Inject;
use mcp_sdk::types::ContentBlock;
use orq_agent_chat_2::agent_chat::secret_requests::{SecretAnswer, SecretAnswerOutcome, SecretRequestRegistry, SecretRequestRegistryOptions};
use orq_agent_host_session_tools_2::agent_host::session_tools::forwarder::{
    DaemonForwarderOptions, ForwardSessionToolCall, create_daemon_forwarder,
};
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_auth_value;
use orq_api_1::api_pkg::box_protocol::box_path_map_for;
use orq_api_1::api_pkg::boxes::BoxOs;
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatSecretRequestEventPayload, CausedBy, RuntimeMode, SecretRequestOutcome, ThreadItem, ThreadMessageItem, ThreadMessageRole,
    ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState, agent_chat_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::fixtures::{chat_summary, head, message, snapshot, turn};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    CallerExchange, OrquesterTool, READ_ONLY, ScopeClaim, ScopeReads, Tier, ToolArgs, ToolResultKind, ToolSpec, ToolsetId, define_tool,
};
use orq_mcp_catalog_2::mcp::catalog::tool_by_name;
use orq_session_tools_1::session_tools::results::{DAEMON_UNAVAILABLE_MESSAGE, json_result};
use rt::abort::AbortSignal;
use rt::fs::MkdirOptions;
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use zod::{ZodRawShape, z};

const TOKEN: &str = "host-token-0123456789";

/// A real project directory: the route canonicalises the caller's project (and "" for none).
struct World {
    _dir: TempDir,
    root: String,
    ws: String,
    project: String,
}
impl World {
    async fn new() -> Rc<Self> {
        let dir = temp_dir("st-route-ws-");
        let root = rt::fs::realpath(dir.path()).await.unwrap();
        let ws = format!("{root}/ws");
        let project = format!("{ws}/w/proj-a");
        rt::fs::mkdir(&format!("{project}/sub"), MkdirOptions::RECURSIVE).await.unwrap();
        Rc::new(Self { _dir: dir, root, ws, project })
    }
    fn thread(&self, id: &str) -> Option<SessionToolThread> {
        match id {
            "thread-a" => Some(SessionToolThread::new(&self.project, format!("{}/sub", self.project), AgentAdapterId::Codex)),
            "thread-gone" => Some(SessionToolThread::new(self.removed(), self.removed(), AgentAdapterId::Codex)),
            "thread-worker" => Some(SessionToolThread {
                owner_kind: Some("knowledge-indexer".into()),
                ..SessionToolThread::new(self.workers(), self.workers(), AgentAdapterId::Claude)
            }),
            _ => None,
        }
    }
    fn removed(&self) -> String {
        format!("{}/w/removed", self.ws)
    }
    fn workers(&self) -> String {
        format!("{}/workers", self.root)
    }
    fn at(&self, api: &Rc<FakeDaemonApi>) {
        api.fs_root.replace(self.root.clone());
        api.workspaces_dir.replace(self.ws.clone());
    }
    /// The daemon's view of the threads: their tabs and snapshots (the route builds the caller from them).
    fn api(&self) -> Rc<FakeDaemonApi> {
        let mut auto = thread_snapshot("thread-a");
        auto.head.runtime_mode = RuntimeMode::Auto;
        let api = FakeDaemonApi::new();
        serve_sessions(
            &api,
            &[
                tab("thread-a", &self.project, &format!("{}/sub", self.project)),
                tab("thread-gone", &self.removed(), &self.removed()),
                tab("thread-worker", &self.workers(), &self.workers()),
            ],
        );
        serve_thread(&api, &auto);
        serve_thread(&api, &thread_snapshot("thread-gone"));
        serve_thread(&api, &thread_snapshot("thread-worker"));
        self.at(&api);
        api
    }
}

fn tab(id: &str, project_path: &str, cwd: &str) -> SessionSummary {
    SessionSummary { id: id.into(), project_path: project_path.into(), cwd: cwd.into(), ..chat_summary() }
}

fn thread_snapshot(id: &str) -> ThreadSnapshotPayload {
    let mut thread = snapshot();
    thread.head = head();
    thread.head.id = id.into();
    thread
}

fn serve_sessions(api: &Rc<FakeDaemonApi>, sessions: &[SessionSummary]) {
    api.on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body: json::to_value(&sessions) });
}

fn serve_thread(api: &Rc<FakeDaemonApi>, thread: &ThreadSnapshotPayload) {
    let body = json!({ "kind": "snapshot", "thread": json::to_value(thread) });
    api.on(DaemonMethod::Get, &agent_chat_routes::thread(&thread.head.id), DaemonResponse { status: 200, body });
}

/// A tool that parks until its call is cancelled, and says when the handler saw the abort.
struct Holding {
    tools: Vec<AnyOrquesterTool>,
    aborted: Promise<()>,
    running: Promise<()>,
}
fn holding_tools() -> Holding {
    let (saw_abort, started) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (aborted, running) = (saw_abort.promise(), started.promise());
    let mut hold = TestChatTool::new("hold", ZodRawShape::new(), move |_: ToolArgs, ctx| {
        let (saw_abort, started) = (saw_abort.clone(), started.clone());
        async move {
            started.resolve(());
            ctx.signal.wait().await;
            saw_abort.resolve(());
            Ok(json_result(ToolArgs::from_iter([("late".to_owned(), json!(true))])))
        }
    });
    hold.title = Some("Hold".into());
    hold.description = Some("Parks until cancelled.".into());
    Holding { tools: vec![test_chat_tool(hold)], aborted, running }
}

/// The daemon's socket app, serving the route.
struct Daemon {
    app: Fastify,
    dir: TempDir,
}
impl Daemon {
    async fn start(deps: SessionToolRouteDeps) -> Self {
        let dir = temp_dir("st-route-");
        let app = Fastify::new(Default::default());
        register_session_tools_route(&app, deps);
        app.listen(&dir.join("d.sock")).await.unwrap();
        Self { app, dir }
    }
    fn socket(&self) -> String {
        self.dir.join("d.sock")
    }
    fn forwarder(&self) -> ForwardSessionToolCall {
        forwarder_for(&self.socket(), TOKEN)
    }
    async fn close(self) {
        self.app.close().await.unwrap();
    }
}

fn deps(
    tools: &[AnyOrquesterTool],
    api: Option<Rc<FakeDaemonApi>>,
    resolve: impl Fn(&str) -> Option<SessionToolThread> + 'static,
) -> SessionToolRouteDeps {
    let by_name: HashMap<String, AnyOrquesterTool> = tools.iter().map(|tool| (tool.name.clone(), tool.clone())).collect();
    SessionToolRouteDeps {
        lookup: Some(Rc::new(move |name| by_name.get(name).cloned())),
        ..SessionToolRouteDeps::new(
            |authorization| authorization == Some(agent_host_auth_value(TOKEN).as_str()),
            resolve,
            move || api.clone().map(|api| api as Rc<dyn DaemonApi>),
        )
    }
}

async fn daemon(world: &Rc<World>, tools: &[AnyOrquesterTool]) -> Daemon {
    let threads = world.clone();
    Daemon::start(deps(tools, Some(world.api()), move |id| threads.thread(id))).await
}

fn forwarder_for(socket_path: &str, token: &str) -> ForwardSessionToolCall {
    let socket_path = socket_path.to_owned();
    create_daemon_forwarder(DaemonForwarderOptions { socket_path: Rc::new(move || socket_path.clone()), token: token.into() })
}

fn request(thread_id: &str, call_id: &str, name: &str, arguments: Value) -> SessionToolCallRequest {
    SessionToolCallRequest { thread_id: thread_id.into(), call_id: call_id.into(), name: name.into(), arguments: Some(arguments) }
}

fn echo(thread_id: &str) -> SessionToolCallRequest {
    request(thread_id, "c", "echo", json!({ "text": "x" }))
}

fn text_of(result: &CallToolResult) -> String {
    json::to_value(&result.content[0])["text"].as_str().unwrap_or_default().to_owned()
}

fn structured(result: &CallToolResult) -> Value {
    Value::Object(result.structured_content.clone().unwrap_or_default())
}

fn unavailable() -> CallToolResult {
    CallToolResult { is_error: Some(true), ..CallToolResult::text(DAEMON_UNAVAILABLE_MESSAGE) }
}

/// The next request's response 'close' on `app`.
fn next_disconnect(app: &Fastify) -> (Promise<()>, rt::events::Subscription) {
    let closed = Deferred::<()>::new();
    let (promise, once) = (closed.promise(), Cell::new(true));
    let requests = app.server().on_request(move |_, response| {
        if once.replace(false) {
            let closed = closed.clone();
            response.on_close(move || {
                closed.resolve(());
            });
        }
    });
    (promise, requests)
}

/// a call runs with the context the daemon derived — thread record, not arguments
#[rt::test]
async fn a_call_runs_with_the_derived_context() {
    let world = World::new().await;
    let daemon = daemon(&world, &test_chat_tools()).await;
    let forward = daemon.forwarder();
    let result = forward(request("thread-a", "toolu_1", "echo", json!({ "text": "hi" })), AbortSignal::never()).await;
    assert_eq!(result.is_error, None);
    let expected = json!({
        "text": "hi",
        "threadId": "thread-a",
        "projectPath": world.project,
        "cwd": format!("{}/sub", world.project),
        "agentId": "codex",
        "callId": "toolu_1",
    });
    assert_eq!(structured(&result), expected);
    // A tab whose project was removed has no own project: "" (the contract), never the stale path.
    let gone = forward(echo("thread-gone"), AbortSignal::never()).await;
    assert_eq!(structured(&gone)["projectPath"], "");
    // A caller cannot smuggle an identity in as an argument: arguments are strict.
    let smuggled = forward(request("thread-a", "c", "echo", json!({ "text": "hi", "threadId": "thread-b" })), AbortSignal::never()).await;
    assert_eq!(smuggled.is_error, Some(true));
    let text = text_of(&smuggled);
    assert!(text.starts_with("INVALID_ARGUMENT: ") && text.contains("threadId"), "{text}");
    daemon.close().await;
}

/// results: image content, a coded handler error, an unknown tool
#[rt::test]
async fn results_come_back_whole() {
    let world = World::new().await;
    let daemon = daemon(&world, &test_chat_tools()).await;
    let forward = daemon.forwarder();
    let pixel = forward(request("thread-a", "c", "pixel", json!({})), AbortSignal::never()).await;
    assert_eq!(json::to_value(&pixel.content[0]), json!({ "type": "image", "data": TEST_PNG_BASE64, "mimeType": "image/png" }));
    assert_eq!(structured(&pixel), json!({ "width": 1, "height": 1 }));
    let failed = forward(request("thread-a", "c", "fail", json!({})), AbortSignal::never()).await;
    assert_eq!(failed.is_error, Some(true));
    assert_eq!(text_of(&failed), "CONFLICT: This tool always fails.");
    let unknown = forward(request("thread-a", "c", "nope", json!({})), AbortSignal::never()).await;
    assert_eq!(unknown.is_error, Some(true));
    assert!(text_of(&unknown).starts_with("TOOL_NOT_FOUND"));
    daemon.close().await;
}

/// a Knowledge Graph worker chat may call its two worker tools and no other tool
#[rt::test]
async fn a_worker_chat_reaches_its_two_tools_only() {
    let world = World::new().await;
    let mut worker = TestChatTool::new("knowledge_worker_next_task", ZodRawShape::new(), |_: ToolArgs, _| async {
        Ok(json_result(ToolArgs::from_iter([("ok".to_owned(), json!(true))])))
    });
    worker.title = Some("Next".into());
    worker.description = Some("A worker tool.".into());
    let tools: Vec<AnyOrquesterTool> = test_chat_tools().iter().cloned().chain([test_chat_tool(worker)]).collect();
    let daemon = daemon(&world, &tools).await;
    let forward = daemon.forwarder();
    // Whatever the manifest advertised (a fallback, a degraded read), the daemon runs no other tool for it.
    let refused = forward(echo("thread-worker"), AbortSignal::never()).await;
    assert_eq!(refused.is_error, Some(true));
    assert!(text_of(&refused).starts_with("TOOL_NOT_FOUND"));
    let allowed = forward(request("thread-worker", "c", "knowledge_worker_next_task", json!({})), AbortSignal::never()).await;
    assert_eq!(allowed.is_error, None, "{}", text_of(&allowed));
    assert_eq!(structured(&allowed), json!({ "ok": true }));
    // An ordinary chat still reaches every tool.
    let ordinary = forward(echo("thread-a"), AbortSignal::never()).await;
    assert_eq!(ordinary.is_error, None);
    daemon.close().await;
}

/// only the host's bearer is honoured, and only for a thread the daemon knows
#[rt::test]
async fn only_the_hosts_bearer_is_honoured() {
    let world = World::new().await;
    let daemon = daemon(&world, &test_chat_tools()).await;
    let wrong = forwarder_for(&daemon.socket(), "not-the-token")(echo("thread-a"), AbortSignal::never()).await;
    assert_eq!(wrong.is_error, Some(true));
    assert!(text_of(&wrong).starts_with("UNAUTHORIZED"));
    let bare = Inject::post("/api/agent-host/session-tools/call").json(&json!({ "threadId": "thread-a", "name": "echo" }));
    assert_eq!(daemon.app.inject(bare).await.unwrap().status_code, 401);
    let unknown_thread = daemon.forwarder()(echo("thread-zzz"), AbortSignal::never()).await;
    assert_eq!(unknown_thread.is_error, Some(true));
    assert!(text_of(&unknown_thread).starts_with("THREAD_NOT_FOUND"));
    daemon.close().await;
}

/// a daemon that cannot serve yet, or is not there at all, answers the restart message
#[rt::test]
async fn a_daemon_that_cannot_serve_yet() {
    let world = World::new().await;
    let threads = world.clone();
    let daemon = Daemon::start(deps(&test_chat_tools(), None, move |id| threads.thread(id))).await;
    let starting = daemon.forwarder()(echo("thread-a"), AbortSignal::never()).await;
    assert_eq!(starting, unavailable());
    let gone = forwarder_for(&daemon.dir.join("no-such-orquester-daemon.sock"), TOKEN)(echo("thread-a"), AbortSignal::never()).await;
    assert_eq!(gone, unavailable());
    daemon.close().await;
}

/// a daemon that dies mid-call answers the restart message
#[rt::test]
async fn a_daemon_that_dies_mid_call() {
    let world = World::new().await;
    let hold = holding_tools();
    let daemon = daemon(&world, &hold.tools).await;
    let pending = rt::spawn(daemon.forwarder()(request("thread-a", "c", "hold", json!({})), AbortSignal::never()));
    hold.running.await;
    daemon.app.server().close_all_connections();
    assert_eq!(pending.await, unavailable());
    // …and the handler was cancelled with the connection.
    hold.aborted.await;
    daemon.close().await;
}

/// cancelling the call on the host aborts the daemon-side handler
#[rt::test]
async fn cancelling_on_the_host_aborts_the_handler() {
    let world = World::new().await;
    let hold = holding_tools();
    let daemon = daemon(&world, &hold.tools).await;
    let (disconnected, _requests) = next_disconnect(&daemon.app);
    let controller = AbortController::new();
    let pending = rt::spawn(daemon.forwarder()(request("thread-a", "c", "hold", json!({})), controller.signal()));
    hold.running.await;
    controller.abort();
    let result = pending.await;
    assert_eq!(result.is_error, Some(true));
    assert!(text_of(&result).starts_with("CANCELLED"));
    disconnected.await;
    rt::promise::tick().await;
    assert!(hold.aborted.peek().is_some(), "the closed socket aborts the daemon-side handler");
    daemon.close().await;
}

/// request_secret over the socket: the answer reaches the call; the host's cancel closes the card
#[rt::test]
async fn request_secret_over_the_socket() {
    let world = World::new().await;
    let events: Rc<RefCell<Vec<AgentChatSecretRequestEventPayload>>> = Rc::default();
    let waiters: Rc<RefCell<VecDeque<Deferred<AgentChatSecretRequestEventPayload>>>> = Rc::default();
    let (published, waiting) = (events.clone(), waiters.clone());
    let secret_requests = SecretRequestRegistry::new(SecretRequestRegistryOptions::new(move |payload| {
        published.borrow_mut().push(payload.clone());
        for waiter in waiting.take() {
            waiter.resolve(payload.clone());
        }
    }));
    let next_event = || {
        let waiter = Deferred::new();
        waiters.borrow_mut().push_back(waiter.clone());
        waiter.promise()
    };
    let threads = world.clone();
    let tools = [tool_by_name("request_secret", Some(Audience::Chat)).unwrap()];
    let daemon = Daemon::start(SessionToolRouteDeps {
        secret_requests: Some(secret_requests.clone()),
        ..deps(&tools, Some(world.api()), move |id| threads.thread(id))
    })
    .await;
    let forward = daemon.forwarder();
    let args = json!({ "name": "API_KEY", "prompt": "Paste it." });

    // Answered: the value comes back in this call's result, as the route's 200.
    let opened = next_event();
    let answered = rt::spawn(forward(request("thread-a", "c1", "request_secret", args.clone()), AbortSignal::never()));
    let card = opened.await.request;
    assert_eq!(card.session_id, "thread-a", "the card is the CALLER's thread's");
    let outcome = secret_requests.answer("thread-a", &card.request_id, SecretAnswer::Provide { value: "v-123456".into() });
    assert_eq!(structured(&answered.await)["value"], "v-123456");
    // `provided` only once the route's reply actually went out.
    assert_eq!(outcome.await, Some(SecretAnswerOutcome::Provided));
    assert_eq!(events.borrow().last().unwrap().outcome, Some(SecretRequestOutcome::Provided));

    // Cancelled on the host (the provider's cancel, a Stop, the session ending): the card closes.
    let opened = next_event();
    let (disconnected, _requests) = next_disconnect(&daemon.app);
    let controller = AbortController::new();
    let cancelled = rt::spawn(forward(request("thread-a", "c2", "request_secret", args), controller.signal()));
    opened.await;
    controller.abort();
    disconnected.await;
    rt::promise::tick().await;
    let last = events.borrow().last().cloned().unwrap();
    assert_eq!((last.open, last.outcome), (false, Some(SecretRequestOutcome::Cancelled)));
    assert_eq!(cancelled.await.is_error, Some(true));
    assert!(secret_requests.list("thread-a").is_empty());
    daemon.close().await;
}

/// the caller is built from the thread's tab and snapshot: title, mode, planning, exchange, workflow-owned, its box's path map; a tool of any group
/// runs
#[rt::test]
async fn the_caller_is_built_from_the_threads_records() {
    let world = World::new().await;
    let tool = |name: &str, title: &str, input: ZodRawShape, toolset| ToolSpec {
        name: name.into(),
        title: title.into(),
        description: "d".into(),
        input,
        audiences: vec![Audience::Chat],
        toolset,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let no_claim = || ScopeClaim { reads: ScopeReads::None, ..ScopeClaim::default() };
    let seen: Rc<RefCell<Option<ThreadCaller>>> = Rc::default();
    let sees = seen.clone();
    let whoami = define_tool(OrquesterTool::new(
        tool("whoami", "Who am I", ZodRawShape::new(), ToolsetId::Core),
        move |_: ToolArgs, _| async move { Ok(no_claim()) },
        move |_, ctx| {
            if let ToolCaller::Thread(caller) = &ctx.caller {
                sees.replace(Some(caller.clone()));
            }
            async { Ok(ToolArgs::new()) }
        },
    ));
    let notes = define_tool(OrquesterTool::new(
        tool("notes_only", "Notes", z::shape([("x", z::string().optional())]), ToolsetId::Notes),
        move |_: ToolArgs, _| async move { Ok(no_claim()) },
        |_, _| async { Ok(ToolArgs::from_iter([("ran".to_owned(), json!(true))])) },
    ));
    let api = FakeDaemonApi::new();
    let owner: SessionOwner = json::from_value(json!({ "kind": "workflow", "workflowId": "wf", "runId": "r", "nodeId": "n" })).unwrap();
    let lineage = json!({ "parentThreadId": "wf-chat", "relation": "delegate", "createdAt": "x", "agentCreated": true });
    let own = SessionSummary { title: "Auth work".into(), lineage: Some(json::from_value(lineage).unwrap()), ..tab("thread-a", &world.project, "/w/acme/api") };
    serve_sessions(&api, &[SessionSummary { id: "wf-chat".into(), owner: Some(owner), ..chat_summary() }, own]);
    let mut thread = thread_snapshot("thread-a");
    thread.head.runtime_mode = RuntimeMode::Auto;
    thread.head.session.status = ThreadSessionStatus::Running;
    thread.head.session.active_turn_id = Some("t2".into());
    let running = Turn {
        turn_id: Some("t2".into()),
        state: TurnState::Running,
        interaction_mode: Some(InteractionMode::Plan),
        caused_by: Some(CausedBy { thread_id: "peer".into(), exchange_id: "ex-9".into(), hop: 2, origin: rt::Origin::new() }),
        ..turn()
    };
    thread.turns = vec![turn(), running];
    serve_thread(&api, &thread);
    world.at(&api);
    let threads = world.clone();
    let resolve = move |id: &str| threads.thread(id).map(|thread| SessionToolThread { box_paths: Some(box_path_map_for(BoxOs::Win32)), ..thread });
    let daemon = Daemon::start(deps(&[whoami, notes], Some(api), resolve)).await;
    let forward = daemon.forwarder();
    let result = forward(request("thread-a", "toolu_9", "whoami", json!({})), AbortSignal::never()).await;
    assert_eq!(result.is_error, None, "{}", text_of(&result));
    let caller = seen.take().unwrap();
    assert_eq!(caller.thread_id, "thread-a");
    assert_eq!(caller.title, "Auth work");
    assert_eq!(caller.project_path, world.project);
    assert_eq!(caller.workspace, "w");
    assert_eq!(caller.cwd, format!("{}/sub", world.project));
    assert_eq!(caller.box_paths, Some(box_path_map_for(BoxOs::Win32)));
    assert_eq!(caller.project_box_id, None);
    assert_eq!(caller.agent_id, AgentAdapterId::Codex);
    assert_eq!(caller.call_id, "toolu_9");
    assert_eq!(caller.runtime_mode, RuntimeMode::Auto);
    assert!(caller.planning);
    assert!(caller.workflow_owned);
    assert_eq!(caller.exchange, Some(CallerExchange { id: "ex-9".into(), hop: 2 }));
    // A `notes` tool (a group once off by default) runs: no per-chat tool switch exists.
    let notes_call = forward(request("thread-a", "c", "notes_only", json!({})), AbortSignal::never()).await;
    assert_ne!(notes_call.is_error, Some(true), "{}", text_of(&notes_call));
    assert_eq!(structured(&notes_call), json!({ "ran": true }));
    daemon.close().await;
}

/// a session-tool call builds its caller from the thread's HEAD, never its snapshot
#[rt::test]
async fn the_caller_is_built_from_the_head() {
    let world = World::new().await;
    // A running default-mode turn a steer switched to plan, caused by another chat's exchange at hop 2.
    let running = Turn {
        turn_id: Some("t2".into()),
        state: TurnState::Running,
        completed_at: None,
        interaction_mode: Some(InteractionMode::Default),
        caused_by: Some(CausedBy { thread_id: "other".into(), exchange_id: "ex-1".into(), hop: 2, origin: rt::Origin::new() }),
        ..turn()
    };
    let api = FakeDaemonApi::new();
    serve_sessions(&api, &[tab("thread-a", &world.project, &format!("{}/sub", world.project))]);
    let mut thread = thread_snapshot("thread-a");
    thread.head.runtime_mode = RuntimeMode::AutoAcceptEdits;
    thread.head.session.status = ThreadSessionStatus::Running;
    thread.head.session.active_turn_id = Some("t2".into());
    thread.turns = vec![turn(), running];
    let steer = message(ThreadMessageRole::User, "plan it instead");
    let steer = ThreadMessageItem { turn_id: Some("t2".into()), interaction_mode: Some(InteractionMode::Plan), ..steer };
    thread.items = vec![ThreadItem::Message(Rc::new(steer))];
    serve_thread(&api, &thread);
    world.at(&api);
    let own = SessionToolThread { project_box_id: Some("box-1".into()), ..world.thread("thread-a").unwrap() };
    let caller = build_thread_caller(&*api, "thread-a", &own, "call-1", None).await.unwrap();
    assert_eq!(caller.project_box_id.as_deref(), Some("box-1"));
    assert_eq!(caller.runtime_mode, RuntimeMode::AutoAcceptEdits);
    assert!(caller.planning);
    assert_eq!(caller.exchange, Some(CallerExchange { id: "ex-1".into(), hop: 2 }));
    let reads: Vec<String> =
        api.calls.borrow().iter().filter(|call| call.path.starts_with("/api/sessions/thread-a/")).map(|call| call.path.clone()).collect();
    assert_eq!(reads, [agent_chat_routes::thread_head("thread-a")]);
}
