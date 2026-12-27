//! The server alone, on a real socket over an orchestrator double. The port of http-server.test.ts, which drives a whole host, is in
//! `orq-agent-host-2` with its harness.
use super::*;
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AgentAdapter, LogDetail, RecycleIdleServersResult,
};
use orq_agent_host_index_1::agent_host::server::extra_routes::AgentHostThreadSummary;
use orq_agent_host_ingestion_2::agent_host::ingestion::{
    IngestionThreadContext, PlaceholderCheckpoint,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::ThreadLaunchConfig;
use orq_agent_host_store_1::agent_host::orchestration::ownership::ThreadExit;
use orq_agent_host_store_1::agent_host::store::{ThreadStoreOptions, create_thread_store};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AgentHostBackgroundTask, AgentHostPendingWake, ForkHostThreadResponse,
    HostThreadCatalogResponse, SetThreadIdentityResponse,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentRowsFrame, CommandReceiptResponse, ProviderSnapshot, RefreshProviderResponse,
    RuntimeEvent, ThreadHead, ThreadHeadQuery, ThreadHeadResponse, ThreadHistoryPage, ThreadItem,
    ThreadItemOutputResponse, ThreadItemOutputWindowResponse, ThreadPromptTextResponse,
    ThreadPromptsResponse, ThreadSearchResponse, TurnDiffResponse,
};
use rt::http::{ClientRequest, RequestOptions};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Promise};

type Calls = Rc<RefCell<Vec<String>>>;

struct FakeOrchestrator {
    gate: Deferred<Result<()>>,
    calls: Calls,
}
impl FakeOrchestrator {
    fn say(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }
}
impl Orchestrator for FakeOrchestrator {
    fn ready(&self) -> Promise<Result<()>> {
        self.gate.promise()
    }
    fn open_gate(&self) {
        unreachable!("open_gate")
    }
    fn fail_gate(&self, _: Error) {
        unreachable!("fail_gate")
    }
    fn run_when_ready(
        &self,
        _: Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>,
    ) -> Promise<Result<()>> {
        unreachable!("run_when_ready")
    }
    fn create_thread(&self, request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>> {
        let _ = request;
        Promise::resolved(Err(invalid_command("threadId is required.").into()))
    }
    fn fork_thread(
        &self,
        _: &str,
        _: ForkHostThreadRequest,
    ) -> Promise<Result<ForkHostThreadResponse>> {
        unreachable!("fork_thread")
    }
    fn update_thread(
        &self,
        _: &str,
        _: UpdateThreadInput,
    ) -> Promise<Result<CommandReceiptResponse>> {
        unreachable!("update_thread")
    }
    fn set_identity(
        &self,
        _: &str,
        _: SetThreadIdentityRequest,
    ) -> Promise<Result<SetThreadIdentityResponse>> {
        unreachable!("set_identity")
    }
    fn append_notice(
        &self,
        thread_id: &str,
        request: AppendThreadNoticeRequest,
    ) -> Promise<Result<CommandReceiptResponse>> {
        self.say(format!(
            "notice {thread_id} {:?} {:?} {:?}",
            request.command_id, request.summary, request.detail
        ));
        Promise::resolved(Ok(CommandReceiptResponse { seq: 8 }))
    }
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        self.say(format!("delete {thread_id}"));
        Promise::resolved(Err(Error::new("ENOENT: no such file, open '/home/me/x'")))
    }
    fn command(
        &self,
        thread_id: &str,
        name: AgentChatCommandName,
        body: Value,
    ) -> Promise<Result<CommandReceiptResponse>> {
        self.say(format!("{} {thread_id} {body}", name.as_str()));
        if body == json!({ "slow": true }) {
            return Promise::resolved(Err(DeadlineExceededError::new("probe", 5).into()));
        }
        Promise::resolved(Ok(CommandReceiptResponse { seq: 7 }))
    }
    fn read_thread(
        &self,
        thread_id: &str,
        after_seq: Option<i64>,
        options: ThreadReadOptions,
    ) -> Promise<Result<ThreadReadResponse>> {
        self.say(format!("read {thread_id} {after_seq:?} {options:?}"));
        Promise::resolved(Ok(ThreadReadResponse::Events {
            seq: 0,
            events: vec![],
        }))
    }
    fn agent_rows_frame(&self, thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame> {
        self.say(format!("rows {thread_id} {agent_ids:?}"));
        Some(AgentRowsFrame {
            seq: 0,
            agent_ids: agent_ids.to_vec(),
            items: vec![],
            after: vec![],
            truncated: false,
        })
    }
    fn read_thread_head(&self, _: &str, _: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>> {
        unreachable!("read_thread_head")
    }
    fn read_history(&self, _: &str, _: ThreadHistoryQuery) -> Promise<Result<ThreadHistoryPage>> {
        unreachable!("read_history")
    }
    fn search_threads(&self, query: ThreadSearchQuery) -> ThreadSearchResponse {
        self.say(format!(
            "search {} {:?} {:?}",
            str16::len(&query.q),
            query.limit,
            query.project_path
        ));
        ThreadSearchResponse::default()
    }
    fn read_prompts(
        &self,
        _: &str,
        _: ThreadPromptsQuery,
    ) -> Promise<Result<ThreadPromptsResponse>> {
        unreachable!("read_prompts")
    }
    fn read_catalog(&self, _: &str) -> Promise<Result<HostThreadCatalogResponse>> {
        unreachable!("read_catalog")
    }
    fn read_prompt_text(
        &self,
        _: &str,
        _: &str,
    ) -> Promise<Result<Option<ThreadPromptTextResponse>>> {
        unreachable!("read_prompt_text")
    }
    fn read_item(&self, _: &str, _: &str) -> Promise<Result<Option<ThreadItem>>> {
        unreachable!("read_item")
    }
    fn mcp_app_request(&self, _: &str, _: McpAppOperation, _: Value) -> Promise<Result<Value>> {
        unreachable!("mcp_app_request")
    }
    fn read_tool_output(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        self.say(format!("output {thread_id} {item_id}"));
        Promise::resolved(Ok(None))
    }
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        self.say(format!(
            "window {thread_id} {item_id} {:?} {:?}",
            window.offset, window.max_bytes
        ));
        Promise::resolved(Ok(None))
    }
    fn read_turn_diff(
        &self,
        _: &str,
        _: i64,
        _: TurnDiffOptions,
    ) -> Promise<Result<Option<TurnDiffResponse>>> {
        unreachable!("read_turn_diff")
    }
    fn summary(&self, thread_id: &str) -> Option<AgentHostThreadSummary> {
        let _ = thread_id;
        None
    }
    fn subscribe(
        &self,
        thread_id: &str,
        subscription: ThreadSubscription,
    ) -> Promise<Result<Subscription>> {
        let _ = (thread_id, subscription);
        let off = self.calls.clone();
        Promise::resolved(Ok(Subscription::new(move || {
            off.borrow_mut().push("unsubscribed".into())
        })))
    }
    fn providers(&self) -> Vec<Rc<ProviderSnapshot>> {
        unreachable!("providers")
    }
    fn providers_change_count(&self) -> i64 {
        3
    }
    fn refresh_provider(
        &self,
        adapter_id: AgentAdapterId,
        input: ProviderRefreshInput,
    ) -> Promise<Result<RefreshProviderResponse>> {
        self.say(format!("refresh {} {:?}", adapter_id.as_str(), input.cwd));
        Promise::resolved(Err(invalid_command("refreshed").into()))
    }
    fn live_thread_ids(&self) -> Vec<String> {
        vec![]
    }
    fn active_turn_thread_ids(&self) -> Vec<String> {
        vec![]
    }
    fn background_work_thread_ids(&self) -> Vec<String> {
        vec![]
    }
    fn pending_wakes(&self) -> Vec<AgentHostPendingWake> {
        vec![]
    }
    fn background_tasks(&self) -> Vec<AgentHostBackgroundTask> {
        vec![]
    }
    fn begin_teardown(&self) {
        unreachable!("begin_teardown")
    }
    fn hold_continuing_goals(&self) -> Promise<Result<Vec<String>>> {
        unreachable!("hold_continuing_goals")
    }
    fn resume_goal_sessions_after_handover(
        &self,
        thread_ids: &[String],
    ) -> Promise<Result<Vec<String>>> {
        Promise::resolved(Ok(thread_ids.to_vec()))
    }
    fn recycle_idle_open_code_servers(
        &self,
        _: Option<&str>,
    ) -> Promise<Result<RecycleIdleServersResult>> {
        unreachable!("recycle_idle_open_code_servers")
    }
    fn note_session_tools_warning(&self, _: &str, _: &str) {
        unreachable!("note_session_tools_warning")
    }
    fn retire(&self) -> Promise<Result<Vec<String>>> {
        unreachable!("retire")
    }
    fn unretire(&self) -> Promise<Result<Vec<String>>> {
        unreachable!("unretire")
    }
    fn adopt_thread(&self, _: &str) -> Promise<Result<bool>> {
        unreachable!("adopt_thread")
    }
    fn owned_thread_ids(&self) -> Option<Vec<String>> {
        None
    }
    fn is_retiring(&self) -> bool {
        false
    }
    fn enter_thread(
        &self,
        thread_id: &str,
        options: EnterThreadOptions,
    ) -> Promise<Result<ThreadExit>> {
        let (calls, thread_id) = (self.calls.clone(), thread_id.to_owned());
        if thread_id == "foreign" && !options.reads_foreign {
            return Promise::resolved(Err(AgentChatCommandError::new(
                AgentChatErrorCode::ThreadNotOwned,
                "Served by another host.",
            )
            .into()));
        }
        calls.borrow_mut().push(format!("enter {thread_id}"));
        let left = Cell::new(false);
        Promise::resolved(Ok(Rc::new(move || {
            if !left.replace(true) {
                calls.borrow_mut().push(format!("leave {thread_id}"))
            }
        }) as ThreadExit))
    }
    fn mark_threads_for_continuation(&self) -> Promise<Result<Vec<String>>> {
        unreachable!("mark_threads_for_continuation")
    }
    fn clear_continuation_markers(&self, _: &[String]) -> Promise<Result<()>> {
        unreachable!("clear_continuation_markers")
    }
    fn reconcile(&self) -> Promise<()> {
        unreachable!("reconcile")
    }
    fn consume(&self, _: Rc<dyn AgentAdapter>) -> Promise<()> {
        unreachable!("consume")
    }
    fn drain(&self) -> Promise<Result<()>> {
        unreachable!("drain")
    }
    fn stop(&self) -> Promise<Result<()>> {
        unreachable!("stop")
    }
    fn thread_context(&self, _: &str) -> Option<IngestionThreadContext> {
        unreachable!("thread_context")
    }
    fn placeholder_checkpoint(&self, _: &str, _: &str) -> Option<PlaceholderCheckpoint> {
        unreachable!("placeholder_checkpoint")
    }
    fn on_account_event(&self, _: &RuntimeEvent) {
        unreachable!("on_account_event")
    }
    fn adapter_for_thread(&self, _: &str) -> Option<AgentAdapterId> {
        unreachable!("adapter_for_thread")
    }
    fn launch_config(&self, _: &str) -> Option<Rc<ThreadLaunchConfig>> {
        unreachable!("launch_config")
    }
    fn profile_leases(&self) -> Vec<String> {
        unreachable!("profile_leases")
    }
    fn launch_config_for_cwd(&self, _: &str) -> Option<Rc<ThreadLaunchConfig>> {
        unreachable!("launch_config_for_cwd")
    }
    fn ingestion_sink(&self, _: &str, _: Vec<AppendableDomainEvent>) -> Promise<Result<()>> {
        unreachable!("ingestion_sink")
    }
}

struct Log(Calls);
impl AdapterLogger for Log {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(format!("warn {message}"));
    }
    fn error(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(format!("error {message}"));
    }
}

const TOKEN: &str = "secret-token";

struct Host {
    server: Rc<AgentHostServer>,
    gate: Deferred<Result<()>>,
    calls: Calls,
    dir: TempDir,
}
impl Host {
    async fn start(edit: impl FnOnce(&mut AgentHostServerOptions, &Calls)) -> Self {
        let dir = temp_dir("agent-host-server-");
        let (gate, calls) = (Deferred::new(), Calls::default());
        let store_options = ThreadStoreOptions {
            root_dir: dir.join("agent"),
            ..Default::default()
        };
        let mut options = AgentHostServerOptions {
            orchestrator: Rc::new(FakeOrchestrator {
                gate: gate.clone(),
                calls: calls.clone(),
            }),
            store: create_thread_store(store_options),
            logger: Rc::new(Log(calls.clone())),
            host_instance_id: "host-test".into(),
            token: TOKEN.into(),
            socket_path: dir.join("run/agent-host.sock"),
            tmp_dir: dir.join("tmp"),
            home_dirs: vec!["/home/me".into()],
            secret_literals: Rc::default(),
            is_allowed_cwd: None,
            started_at: "1970-01-01T00:00:00.000Z".into(),
            pid: Some(4242),
            code_stamp: None,
            on_stop: Rc::new(|| {
                Box::pin(async {
                    Ok(AgentHostStopResponse {
                        ok: true,
                        ..Default::default()
                    })
                })
            }),
            after_stop_response: None,
            add_provider_watcher: None,
            session_tools_refresh: None,
            generation: None,
            on_retire: None,
            on_unretire: None,
        };
        edit(&mut options, &calls);
        let server = create_agent_host_server(options);
        server.listen().await.unwrap();
        Host {
            server,
            gate,
            calls,
            dir,
        }
    }
    async fn open() -> Self {
        let host = Self::start(|_, _| {}).await;
        host.gate.resolve(Ok(()));
        host
    }
    fn request(&self, method: &str, path: &str, token: &str) -> ClientRequest {
        rt::http::request(RequestOptions {
            socket_path: Some(self.dir.join("run/agent-host.sock")),
            method: Some(method.into()),
            path: Some(path.into()),
            headers: vec![("authorization".to_owned(), format!("Bearer {token}"))].into(),
            ..Default::default()
        })
        .unwrap()
    }
    async fn send(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let request = self.request(method, path, TOKEN);
        let response = request.response();
        request.end_with(body.to_owned());
        read(response.await.unwrap()).await
    }
    async fn get(&self, path: &str) -> (u16, Value) {
        self.send("GET", path, "").await
    }
    fn take_calls(&self) -> Vec<String> {
        self.calls.take()
    }
}
async fn read(response: IncomingMessage) -> (u16, Value) {
    let text = response.collect_text().await.unwrap();
    (response.status_code(), json::parse(&text).unwrap())
}
fn refusal(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

#[rt::test]
async fn a_request_without_the_token_is_refused_and_the_socket_is_private() {
    let host = Host::open().await;
    for token in ["", "secret-tokex", "secret-token-and-more"] {
        let request = host.request("GET", "/health", token);
        let response = request.response();
        request.end();
        assert_eq!(
            read(response.await.unwrap()).await,
            (401, refusal("COMMAND_REJECTED", "Unauthorized."))
        );
    }
    let socket = host.dir.join("run/agent-host.sock");
    assert_eq!(fs::stat(&socket).await.unwrap().mode & 0o777, 0o600);
    host.server.close().await;
    assert!(fs::stat(&socket).await.is_err());
}

#[rt::test]
async fn health_waits_for_the_gate_and_a_failed_gate_is_503() {
    let host = Host::start(|_, _| {}).await;
    let request = host.request("GET", "/health", TOKEN);
    let response = request.response();
    request.end();
    // The refused one below is answered on its own connection first.
    assert_eq!(
        host.get("/nope").await,
        (404, refusal("THREAD_NOT_FOUND", "No route for GET /nope."))
    );
    assert!(!response.is_settled());
    host.gate.resolve(Ok(()));
    let (status, body) = read(response.await.unwrap()).await;
    assert_eq!(status, 200);
    let expected = r#"{"ok":true,"protocolVersion":1,"hostInstanceId":"host-test","liveThreadIds":[],"activeTurnThreadIds":[],"backgroundWorkThreadIds":[],"pendingWakes":[],"backgroundTasks":[],"pid":4242,"startedAt":"1970-01-01T00:00:00.000Z","codeStamp":null,"providersRevision":3,"capabilities":{"sessionProfiles":1,"crossAgentFork":1,"continuationRevival":1,"retire":1,"boxes":1},"generation":0,"retiring":false}"#;
    assert_eq!(json::stringify(&body), expected);
    host.server.close().await;

    let failed = Host::start(|_, _| {}).await;
    failed.gate.reject(Error::new("no store in /home/me/agent"));
    assert_eq!(
        failed.get("/health").await,
        (503, refusal("HOST_UNAVAILABLE", "no store in ~/agent"))
    );
    failed.server.close().await;
}

#[rt::test]
async fn failures_answer_their_own_status() {
    let host = Host::start(|_, _| {}).await;
    let slow = |code: &str| refusal(code, "probe timed out after 5ms");
    assert_eq!(
        host.send("POST", "/threads/t1/turn", r#"{"slow":true}"#)
            .await,
        (503, slow("HOST_UNAVAILABLE"))
    );
    host.gate.resolve(Ok(()));
    let mut marked = slow("COMMAND_REJECTED");
    marked["error"]["detail"] = json!({ "reason": "deadline" });
    assert_eq!(
        host.send("POST", "/threads/t1/turn", r#"{"slow":true}"#)
            .await,
        (409, marked)
    );
    assert_eq!(
        host.send("POST", "/threads/t1/task/stop", "").await,
        (200, json!({ "seq": 7 }))
    );
    assert_eq!(
        host.send("POST", "/threads/t1/turn", "{").await,
        (
            400,
            refusal("INVALID_COMMAND", "Request body is not valid JSON.")
        )
    );
    assert_eq!(
        host.get("/threads/foreign/thread").await,
        (409, refusal("THREAD_NOT_OWNED", "Served by another host."))
    );
    assert_eq!(
        host.get("/threads/%2E%2E%2Fx/thread").await,
        (400, refusal("INVALID_COMMAND", "Malformed thread id."))
    );
    assert_eq!(
        host.get("/threads/%zz/thread").await,
        (500, refusal("COMMAND_REJECTED", "URI malformed"))
    );
    assert_eq!(
        host.send("DELETE", "/threads/t1", "").await,
        (
            500,
            refusal("COMMAND_REJECTED", "ENOENT: no such file, open '~/x'")
        )
    );
    assert_eq!(
        host.send("POST", "/threads", "null").await,
        (
            500,
            refusal(
                "COMMAND_REJECTED",
                "Cannot read properties of null (reading 'threadId')"
            )
        )
    );
    assert_eq!(
        host.send("POST", "/threads", "[]").await,
        (400, refusal("INVALID_COMMAND", "threadId is required."))
    );
    let calls = host.take_calls();
    assert!(calls.contains(&"task/stop t1 {}".to_owned()), "{calls:?}");
    // Every request that entered its thread left it.
    let count = |word: &str| calls.iter().filter(|call| call.starts_with(word)).count();
    assert_eq!((count("enter "), count("leave ")), (5, 5), "{calls:?}");
    host.server.close().await;
}

#[rt::test]
async fn a_body_over_the_limit_is_refused_declared_or_streamed() {
    let host = Host::open().await;
    let too_large = (400, refusal("INVALID_COMMAND", "Request body is too large."));

    let request = host.request("POST", "/threads/t1/turn", TOKEN);
    request
        .set_header("content-length", (MAX_JSON_BODY_BYTES + 1).to_string())
        .unwrap();
    let response = request.response();
    request.on_error(|_| {});
    request.flush_headers();
    assert_eq!(read(response.await.unwrap()).await, too_large);

    // Chunked: nothing declared, so the count of what came decides.
    let request = host.request("POST", "/threads/t1/turn", TOKEN);
    let response = request.response();
    request.on_error(|_| {});
    request.write(" ".repeat(MAX_JSON_BODY_BYTES));
    request.end_with("{}");
    assert_eq!(read(response.await.unwrap()).await, too_large);
    let calls = host.take_calls();
    assert!(!calls.iter().any(|call| call.starts_with("turn")), "{calls:?}");
    host.server.close().await;
}

/// TS only casts the body: an array has none of the fields, and an odd field loses itself alone.
#[rt::test]
async fn a_cast_body_is_read_by_name_and_an_odd_field_costs_only_itself() {
    let host = Host::open().await;
    let notice = "/threads/t1/notice";
    for body in [
        r#"["c1","text","more"]"#,
        "null",
        r#"{"commandId":"c1","summary":"text","detail":5}"#,
    ] {
        assert_eq!(
            host.send("POST", notice, body).await,
            (200, json!({ "seq": 8 })),
            "{body}"
        );
    }
    let calls: Vec<_> = host
        .take_calls()
        .into_iter()
        .filter(|call| call.starts_with("notice"))
        .collect();
    let nothing = r#"notice t1 "" "" None"#;
    assert_eq!(
        calls,
        [nothing, nothing, r#"notice t1 "c1" "text" None"#]
    );
    host.server.close().await;
}

#[rt::test]
async fn parameters_are_clamped_and_checked() {
    let host =
        Host::start(|options, _| options.is_allowed_cwd = Some(Rc::new(|cwd| cwd == "/in"))).await;
    host.gate.resolve(Ok(()));
    let long = "%F0%9F%98%80".repeat(201);
    host.get(&format!("/search?q={long}&limit=900&projectPath="))
        .await;
    host.get("/search?q=a&limit=x&projectPath=/p").await;
    host.get("/threads/t/thread?after=4&window=recent&agentRows=on-demand")
        .await;
    host.get("/threads/t/items/a%20b/output").await;
    host.get("/threads/t/items/i/output?offset=99999999999999999999&maxBytes=0")
        .await;
    host.get("/threads/t/items/i/output?maxBytes=5").await;
    host.send("POST", "/providers/codex/refresh", r#"{"cwd":"/in"}"#)
        .await;
    host.send("POST", "/providers/codex/refresh", r#"{"cwd":"/out"}"#)
        .await;
    let calls: Vec<_> = host
        .take_calls()
        .into_iter()
        .filter(|call| !call.starts_with("enter") && !call.starts_with("leave"))
        .collect();
    let expected = [
        "search 400 Some(50) None",
        r#"search 1 Some(20) Some("/p")"#,
        "read t Some(4) ThreadReadOptions { window: Some(Recent), agent_rows: Some(OnDemand) }",
        "output t a b",
        "window t i Some(9007199254740991) Some(1)",
        "window t i Some(0) Some(5)",
        r#"refresh codex Some("/in")"#,
        "refresh codex None",
    ];
    assert_eq!(calls, expected);

    let invalid = |message: &str| (400, refusal("INVALID_COMMAND", message));
    assert_eq!(
        host.get("/threads/t/items/i/output?offset=1&offset=2")
            .await,
        invalid("`offset` must be given once.")
    );
    assert_eq!(
        host.get("/threads/t/items/i/output?offset=").await,
        invalid("`offset` must be a non-negative integer.")
    );
    assert_eq!(
        host.get("/threads/t/thread?after=-1").await,
        invalid("`after` must be a non-negative integer.")
    );
    assert_eq!(
        host.get("/threads/t/summary").await,
        (200, json!({ "pendingRequests": [] }))
    );
    assert_eq!(
        host.send("POST", "/providers/x/refresh", "").await,
        (404, refusal("THREAD_NOT_FOUND", "Unknown adapter 'x'."))
    );
    assert_eq!(
        host.send(
            "POST",
            "/goals/resume-sessions",
            r#"{"threadIds":["a","../b"]}"#
        )
        .await,
        (200, json!({ "threadIds": ["a"] }))
    );
    assert_eq!(
        host.send("POST", "/goals/resume-sessions", r#"{"threadIds":[1]}"#)
            .await,
        invalid("threadIds must be an array of at most 1000 thread ids.")
    );
    host.server.close().await;
}

#[rt::test]
async fn an_upload_is_claimed_and_its_staging_file_never_stays() {
    let host = Host::open().await;
    let (status, body) = host
        .send(
            "POST",
            "/threads/t1/attachments?name=a.txt&type=text/plain",
            "hello",
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        fs::read_file_to_string(json::get_str(&body, &["path"]).unwrap())
            .await
            .unwrap(),
        "hello"
    );
    let id = json::get_str(&body, &["id"]).unwrap();
    assert_eq!(
        host.get(&format!("/threads/t1/attachments/{id}")).await,
        (200, json!({ "path": body["path"] }))
    );
    assert_eq!(
        host.get("/threads/t1/attachments/none").await,
        (404, refusal("THREAD_NOT_FOUND", "No attachment 'none'."))
    );
    assert_eq!(
        host.send("POST", "/threads/t1/attachments", "x").await,
        (400, refusal("INVALID_COMMAND", "`name` is required."))
    );

    // Declared over the limit: refused before a byte is read.
    let request = host.request("POST", "/threads/t1/attachments?name=big", TOKEN);
    request
        .set_header("content-length", (MAX_TURN_FILE_BYTES + 1).to_string())
        .unwrap();
    let response = request.response();
    request.on_error(|_| {});
    request.flush_headers();
    let response = response.await.unwrap();
    assert_eq!(response.header("connection").as_deref(), Some("close"));
    assert_eq!(
        read(response).await,
        (
            400,
            refusal("INVALID_COMMAND", "Attachment exceeds the 50 MiB limit.")
        )
    );

    // A client that goes away mid-body.
    let request = host.request("POST", "/threads/t1/attachments?name=cut", TOKEN);
    request.set_header("content-length", "100").unwrap();
    request.on_error(|_| {});
    request.write("half");
    let staging = host.dir.join("agent/pending-attachments");
    while fs::readdir(&staging).await.unwrap().is_empty() {
        rt::promise::tick().await;
    }
    request.destroy();
    while !fs::readdir(&staging).await.unwrap().is_empty() {
        rt::promise::tick().await;
    }
    host.server.close().await;
}

#[rt::test]
async fn a_stream_takes_agent_rows_and_ends_when_its_thread_is_released() {
    let host = Host::start(|options, calls| {
        let calls = calls.clone();
        options.add_provider_watcher = Some(Rc::new(move || {
            let calls = calls.clone();
            Subscription::new(move || calls.borrow_mut().push("unwatched".into()))
        }));
    })
    .await;
    host.gate.resolve(Ok(()));
    let request = host.request("GET", "/threads/t1/events?agentRows=on-demand", TOKEN);
    let response = request.response();
    request.end();
    let response = response.await.unwrap();
    assert_eq!(
        response.header("content-type").as_deref(),
        Some("application/x-ndjson; charset=utf-8")
    );
    let mut chunks = response.iter();
    let line = async |chunks: &mut rt::stream::ReadableIterator| {
        json::parse_bytes(&chunks.next().await.unwrap().unwrap()).unwrap()
    };
    let synchronized = line(&mut chunks).await;
    let stream_id = json::get_str(&synchronized, &["streamId"])
        .unwrap()
        .to_owned();
    assert_eq!(
        synchronized,
        json!({ "kind": "synchronized", "hostInstanceId": "host-test", "streamId": stream_id })
    );

    let ask = json!({ "streamId": stream_id, "agentIds": ["a", "a"] }).to_string();
    let closed = (
        404,
        refusal(
            "STREAM_NOT_FOUND",
            "That stream is no longer open; ask on the next one.",
        ),
    );
    assert_eq!(
        host.send("POST", "/threads/other/agent-rows", &ask).await,
        closed
    );
    assert_eq!(
        host.send("POST", "/threads/t1/agent-rows", &ask).await,
        (200, json!({ "ok": true }))
    );
    assert_eq!(
        json::get_str(&line(&mut chunks).await, &["kind"]),
        Some("agent-rows")
    );
    assert_eq!(
        host.send(
            "POST",
            "/threads/t1/agent-rows",
            &json!({ "streamId": stream_id, "agentIds": [] }).to_string()
        )
        .await,
        (
            400,
            refusal(
                "INVALID_COMMAND",
                "`agentIds` must be 1-64 non-empty agent ids."
            )
        )
    );

    host.server.end_thread_streams("other");
    assert!(!host.calls.borrow().contains(&"unsubscribed".to_owned()));
    host.server.end_thread_streams("t1");
    assert!(chunks.next().await.is_none());
    let calls = host.take_calls();
    assert!(calls.contains(&r#"rows t1 ["a"]"#.to_owned()), "{calls:?}");
    assert!(
        calls.contains(&"unsubscribed".to_owned()) && calls.contains(&"unwatched".to_owned()),
        "{calls:?}"
    );
    assert_eq!(
        host.send("POST", "/threads/t1/agent-rows", &ask).await,
        closed
    );
    host.server.close().await;
}

#[rt::test]
async fn closing_the_server_ends_an_open_stream_and_stop_is_told_after_its_answer() {
    let host = Host::start(|options, calls| {
        let calls = calls.clone();
        options.after_stop_response =
            Some(Rc::new(move || calls.borrow_mut().push("stopping".into())));
    })
    .await;
    host.gate.resolve(Ok(()));
    assert_eq!(
        host.send("POST", "/stop", "").await,
        (200, json!({ "ok": true, "markedThreadIds": [] }))
    );
    assert_eq!(host.take_calls(), ["stopping"]);
    let request = host.request("GET", "/threads/t1/events", TOKEN);
    let response = request.response();
    request.end();
    let response = response.await.unwrap();
    response.on_error(|_| {});
    let mut chunks = response.iter();
    chunks.next().await.unwrap().unwrap();
    host.server.close().await;
    assert!(host.take_calls().contains(&"unsubscribed".to_owned()));
}

#[rt::test]
async fn the_session_tools_route_is_served_only_with_a_hook() {
    let refresh = "/threads/t1/session-tools/refresh";
    let without = Host::open().await;
    let missing = (
        404,
        refusal(
            "THREAD_NOT_FOUND",
            "No route for POST /threads/t1/session-tools/refresh.",
        ),
    );
    assert_eq!(without.send("POST", refresh, "{}").await, missing);
    without.server.close().await;

    let host = Host::start(|options, calls| {
        let calls = calls.clone();
        options.session_tools_refresh = Some(Rc::new(move |thread_id, body| {
            calls
                .borrow_mut()
                .push(format!("tools {thread_id} {}", json::stringify(&body)));
            Box::pin(async { Err(invalid_command("seen").into()) })
        }));
    })
    .await;
    let bad = (
        400,
        refusal(
            "INVALID_COMMAND",
            "manifest {tools, instructions, deny} is required.",
        ),
    );
    for body in [
        "null",
        r#"{"manifest":{"tools":[1],"instructions":"","deny":[]}}"#,
        r#"{"manifest":{"tools":[],"deny":[]}}"#,
    ] {
        assert_eq!(host.send("POST", refresh, body).await, bad, "{body}");
    }
    let long = "e".repeat(129);
    let body = json!({ "manifest": { "tools": ["a"], "instructions": "", "deny": [], "toolsets": ["x"], "seq": 3, "epoch": long } });
    assert_eq!(
        host.send("POST", refresh, &body.to_string()).await,
        (400, refusal("INVALID_COMMAND", "seen"))
    );
    let calls = host.take_calls();
    assert!(
        calls.contains(
            &r#"tools t1 {"manifest":{"tools":["a"],"instructions":"","deny":[],"seq":3}}"#
                .to_owned()
        ),
        "{calls:?}"
    );
    host.server.close().await;
}
