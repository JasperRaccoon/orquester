//! Port of apps/daemon/src/agent-host/server/http-server.test.ts
//!
//! The unix-socket API end to end: a real `rt::http` server on a real socket, driven by a real orchestrator over the in-memory fakes.
use crate::common::*;
use crate::recording_orchestrator::RecordingOrchestrator;
use orq_agent_host_1::agent_host::services::ThreadStore;
use orq_agent_host_boxes_1::agent_host::adapter::RecycleIdleServersResult;
use orq_agent_host_index_1::agent_host::index::testing::{OverriddenThreadIndex, test_logger};
use orq_agent_host_index_1::agent_host::index::{
    CatchUpInput, IndexedThreadMeta, ThreadIndex, ThreadIndexOptions, create_thread_index, create_unavailable_thread_index,
};
use orq_agent_host_index_1::agent_host::server::extra_routes::agent_host_extra_routes;
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::ThreadReadOptions;
use orq_agent_host_server_1::agent_host::server::http_server::{AgentHostServer, SessionToolsRefresh, create_agent_host_server};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{ThreadOwnership, ThreadOwnershipInput, create_thread_ownership};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AgentHostCapability, AgentHostHealthResponse, SessionToolsRefreshApplied, SessionToolsRefreshResponse, agent_host_routes, agent_host_supports,
};
use orq_agent_host_support_2::agent_host::support::deadline::DeadlineExceededError;
use rt::events::Subscription;
use rt::http::{ClientRequest, ServerResponse};
use rt::promise::tick;
use rt::uri::encode_uri_component;
use rt::url::UrlSearchParams;

#[derive(Default)]
struct HarnessOptions {
    /// `Some(false)`: the gate stays shut.
    open_gate: Option<bool>,
    index: Option<Rc<dyn ThreadIndex>>,
    adapters: IndexMap<AgentAdapterId, Rc<ScriptedAdapter>>,
    session_tools_refresh: Option<SessionToolsRefresh>,
    ownership: Option<Rc<ThreadOwnership>>,
    add_provider_watcher: Option<Rc<dyn Fn() -> Subscription>>,
}

struct Harness {
    host: TestHost,
    /// What the server drives: the host's own, its reads recorded.
    orchestrator: Rc<RecordingOrchestrator>,
    server: Rc<AgentHostServer>,
    dir: TempDir,
}

async fn harness(options: HarnessOptions) -> Harness {
    let dir = temp_dir("agent-host-test-");
    let slot = Rc::<RefCell<Option<Rc<AgentHostServer>>>>::default();
    let released = slot.clone();
    let host = create_test_host(TestHostOptions {
        open_gate: options.open_gate,
        index: options.index,
        adapters: options.adapters,
        ownership: options.ownership,
        on_thread_released: Some(Rc::new(move |thread_id| {
            if let Some(server) = released.borrow().clone() {
                server.end_thread_streams(thread_id);
            }
            Ok(())
        })),
        ..Default::default()
    });
    let orchestrator = RecordingOrchestrator::new(host.orchestrator.clone());
    let mut server = server_options(&host, &dir);
    server.orchestrator = orchestrator.clone();
    server.pid = Some(4242);
    server.session_tools_refresh = options.session_tools_refresh;
    server.add_provider_watcher = options.add_provider_watcher;
    let server = create_agent_host_server(server);
    *slot.borrow_mut() = Some(server.clone());
    server.listen().await.unwrap();
    Harness { host, orchestrator, server, dir }
}

impl Harness {
    fn socket_path(&self) -> String {
        self.dir.join("agent-host.sock")
    }
    async fn call_as(&self, token: &str, method: &str, path: &str, body: Option<Value>) -> Reply {
        call(&self.socket_path(), method, path, token, body).await
    }
    async fn get(&self, path: &str) -> Reply {
        self.call_as(TOKEN, "GET", path, None).await
    }
    async fn post(&self, path: &str, body: Value) -> Reply {
        self.call_as(TOKEN, "POST", path, Some(body)).await
    }
    /// A `POST` with no body.
    async fn post_empty(&self, path: &str) -> Reply {
        self.call_as(TOKEN, "POST", path, None).await
    }
    /// One `/turn`.
    async fn turn(&self, thread_id: &str, command_id: &str, input: &str) -> Reply {
        self.post(&agent_host_routes::turn(thread_id), json!({ "commandId": command_id, "input": input })).await
    }
    async fn upload(&self, thread_id: &str, query: &str, bytes: &[u8]) -> Reply {
        let path = format!("{}{query}", agent_host_extra_routes::put_attachment(thread_id));
        send(&self.socket_path(), "POST", &path, TOKEN, "application/octet-stream", Some(bytes.to_vec())).await
    }
    async fn stream(&self, path: &str) -> Stream {
        let request = open_request(&self.socket_path(), "GET", path, vec![bearer(TOKEN)]);
        let response = request.response();
        request.end();
        let response = response.await.unwrap();
        let state = Rc::<StreamState>::default();
        let (read, closed) = (state.clone(), Deferred::<()>::new());
        response.on_data(move |chunk| read.take(chunk));
        let done = closed.clone();
        response.once_close(move || {
            done.resolve(());
        });
        Stream { request, state, closed: closed.promise() }
    }
    async fn thread(&self, thread_id: &str) -> Value {
        self.get(&agent_host_routes::read(thread_id)).await.body["thread"].clone()
    }
    async fn settle(&self) {
        self.host.settle().await.unwrap();
    }
    async fn create_thread(&self) -> String {
        self.create(Default::default()).await
    }
    async fn create_named(&self, thread_id: &str) -> String {
        self.create(TestThreadInput { thread_id: Some(thread_id.into()), ..Default::default() }).await
    }
    async fn create(&self, input: TestThreadInput) -> String {
        self.host.create_thread(input).await.unwrap()
    }
    async fn sink(&self, thread_id: &str, events: Vec<DomainEvent>) {
        self.host.orchestrator.ingestion_sink(thread_id, events).await.unwrap();
    }
    async fn stop(&self) {
        self.server.close().await;
        self.host.stop().await.unwrap();
    }
}

/// An open event stream: its lines, and the frames among them.
struct Stream {
    request: ClientRequest,
    state: Rc<StreamState>,
    closed: Promise<()>,
}
#[derive(Default)]
struct StreamState {
    buffer: RefCell<Vec<u8>>,
    raw: RefCell<Vec<String>>,
    frames: RefCell<Vec<Value>>,
    waiting: RefCell<Vec<Deferred<()>>>,
}
impl StreamState {
    fn take(&self, chunk: &[u8]) {
        self.buffer.borrow_mut().extend_from_slice(chunk);
        loop {
            let line = {
                let mut buffer = self.buffer.borrow_mut();
                let Some(end) = buffer.iter().position(|byte| *byte == b'\n') else { break };
                let line: Vec<u8> = buffer.drain(..=end).collect();
                String::from_utf8(line[..end].to_vec()).unwrap()
            };
            if !line.is_empty() && !line.starts_with(':') {
                self.frames.borrow_mut().push(rt::json::parse(&line).unwrap());
            }
            self.raw.borrow_mut().push(line);
        }
        for waiting in self.waiting.take() {
            waiting.resolve(());
        }
    }
}
impl Stream {
    fn frames(&self) -> Vec<Value> {
        self.state.frames.borrow().clone()
    }
    fn close(&self) {
        self.request.destroy();
    }
    async fn wait_for(&self, predicate: impl Fn(&[Value]) -> bool) {
        while !predicate(&self.state.frames.borrow()) {
            let more = Deferred::<()>::new();
            self.state.waiting.borrow_mut().push(more.clone());
            more.promise().await;
        }
    }
    async fn wait_kind(&self, kind: &str) {
        self.wait_for(|frames| frames.iter().any(|frame| frame["kind"] == kind)).await;
    }
    /// The first frame of this kind.
    fn first(&self, kind: &str) -> Value {
        self.state.frames.borrow().iter().find(|frame| frame["kind"] == kind).cloned().unwrap_or_else(|| panic!("no {kind} frame"))
    }
    /// The seqs of its live events.
    fn seen(&self) -> Vec<i64> {
        self.state.frames.borrow().iter().filter(|frame| frame["kind"] == "event").map(|frame| frame["seq"].as_i64().unwrap()).collect()
    }
}

fn is_message(frame: &Value) -> bool {
    frame["kind"] == "event" && frame["event"]["type"] == "thread.message-sent"
}

// Auth

/// agent host server — auth > answers one identical 401 for a missing and for a wrong token
#[rt::test]
async fn answers_one_identical_401_for_a_missing_and_for_a_wrong_token() {
    let h = harness(Default::default()).await;
    let request = open_request(&h.socket_path(), "GET", agent_host_routes::HEALTH, vec![]);
    let response = request.response();
    request.end();
    let missing = read_reply(response.await.unwrap()).await;
    assert_eq!(missing.status, 401);
    let wrong = h.call_as("nope", "GET", agent_host_routes::HEALTH, None).await;
    assert_eq!(wrong, missing);
    assert_eq!(wrong.code(), "COMMAND_REJECTED");
    h.stop().await;
}

// Readiness

/// agent host server — readiness > health reports the protocol version and host identity
#[rt::test]
async fn health_reports_the_protocol_version_and_host_identity() {
    let h = harness(Default::default()).await;
    let Reply { status, body } = h.get(agent_host_routes::HEALTH).await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["protocolVersion"], 1);
    assert_eq!(body["hostInstanceId"], "host-test");
    assert_eq!(body["pid"], 4242);
    // Agent Profiles: a daemon refuses to send a profile thread to a host without this; likewise a fork into another agent or account ("Continue in
    // another agent") without `crossAgentFork`. boxes: and a box thread to a host that cannot run its CLI in the box. Host updates:
    // a forced restart only of a host whose stop marks revivals, and a retirement only of one that serves `/retire` and
    // `/threads/:id/adopt`.
    assert_eq!(body["capabilities"], json!({ "sessionProfiles": 1, "crossAgentFork": 1, "continuationRevival": 1, "retire": 1, "boxes": 1 }));
    assert_eq!(body["generation"], 0);
    assert_eq!(body["retiring"], false);
    assert_eq!(body.get("ownedThreadIds"), None, "an owned set only while retiring");
    let health: AgentHostHealthResponse = serde_json::from_value(body).unwrap();
    for capability in [AgentHostCapability::SessionProfiles, AgentHostCapability::CrossAgentFork, AgentHostCapability::Boxes] {
        assert!(agent_host_supports(Some(&health), capability, 1));
    }
    h.stop().await;
}

/// agent host server — readiness > reports live and active-turn threads for the drain-restart
#[rt::test]
async fn reports_live_and_active_turn_threads_for_the_drain_restart() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "c1", "go").await;
    h.settle().await;
    let body = h.get(agent_host_routes::HEALTH).await.body;
    assert_eq!(body["liveThreadIds"], json!([thread_id]));
    assert_eq!(body["activeTurnThreadIds"], json!([thread_id]));
    assert_eq!(body["backgroundWorkThreadIds"], json!([]), "the drain-restart also waits on live background work (§3.1)");
    h.stop().await;
}

// Commands and reads

/// agent host server — commands and reads > the daemon's timeline notice appends one runtime.warning row, idempotent by commandId
#[rt::test]
async fn the_daemons_timeline_notice_appends_one_runtime_warning_row_idempotent_by_command_id() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let body = json!({ "commandId": "c-notice", "summary": "Account switch failed after stopping the work", "detail": "Why." });
    let first = h.post(&agent_host_routes::notice(&thread_id), body.clone()).await;
    let again = h.post(&agent_host_routes::notice(&thread_id), body.clone()).await;
    assert_eq!(first.status, 200);
    assert_eq!(again.body, first.body);
    let rows = activities(&log(&h.host, &thread_id));
    let summaries: Vec<_> = rows.iter().filter(|row| row.activity_kind == "runtime.warning").map(|row| row.summary.as_str()).collect();
    assert_eq!(summaries, [body["summary"].as_str().unwrap()]);
    h.stop().await;
}

/// agent host server — commands and reads > routes commands to their recorded state changes and answers `{seq}`
#[rt::test]
async fn routes_6_2_commands_to_their_recorded_state_changes_and_answers_seq() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;

    // A permission-mode change is refused while the thread is busy (`restartBlocker`), and this scripted adapter never ends the turn the interrupt
    // below asks to stop: change it while idle.
    let mode = h.post(&agent_host_routes::mode(&thread_id), json!({ "commandId": "c-mode", "runtimeMode": "auto" })).await;
    assert_eq!(mode.status, 200);
    assert_eq!(h.thread(&thread_id).await["head"]["runtimeMode"], "auto");

    let turn = h.turn(&thread_id, "c-turn", "hello").await;
    assert_eq!(turn.status, 200);
    assert!(turn.body["seq"].is_number());
    h.settle().await;
    assert_eq!(h.thread(&thread_id).await["head"]["session"]["status"], "running");

    let interrupt = h.post(&agent_host_routes::interrupt(&thread_id), json!({ "commandId": "c-int" })).await;
    assert_eq!(interrupt.status, 200);
    h.settle().await;
    let asked = |event: &Rc<DomainEvent>| event.body.type_name() == "thread.turn-interrupt-requested" && event.command_id.as_deref() == Some("c-int");
    assert!(log(&h.host, &thread_id).iter().any(asked));

    let stop = h.post(&agent_host_routes::session_stop(&thread_id), json!({ "commandId": "c-stop" })).await;
    assert_eq!(stop.status, 200);
    h.settle().await;
    assert_eq!(h.thread(&thread_id).await["head"]["session"]["status"], "stopped");
    h.stop().await;
}

/// agent host server — commands and reads > maps every rejection to its status
#[rt::test]
async fn maps_every_rejection_to_its_6_2_status() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;

    let invalid = h.turn(&thread_id, "c-bad", "").await;
    assert_eq!((invalid.status, invalid.code()), (400, "INVALID_COMMAND"));
    let missing = h.turn("nope", "c-missing", "hi").await;
    assert_eq!((missing.status, missing.code()), (404, "THREAD_NOT_FOUND"));

    h.turn(&thread_id, "c-dupe", "hi").await;
    h.create_named("thread-2").await;
    let conflict = h.turn("thread-2", "c-dupe", "hi").await;
    assert_eq!((conflict.status, conflict.code()), (409, "COMMAND_ID_CONFLICT"));
    h.settle().await;
    h.stop().await;
}

/// agent host server — commands and reads > creates, renames and deletes a thread
#[rt::test]
async fn creates_renames_and_deletes_a_thread() {
    let h = harness(Default::default()).await;
    let request = json!({
        "threadId": "thread-x", "projectPath": "/work/p", "cwd": "/work/p", "title": "First", "refId": "claude", "accountId": "acc1", "home": "account",
        "modelSelection": { "model": "m" }, "runtimeMode": "approval-required",
    });
    let created = h.post(agent_host_routes::CREATE_THREAD, request).await;
    assert_eq!(created.status, 200);
    assert_eq!(created.body["title"], "First");

    let renamed = h.call_as(TOKEN, "PUT", &agent_host_routes::update_thread("thread-x"), Some(json!({ "title": "Renamed" }))).await;
    assert_eq!(renamed.status, 200);
    let read = h.get(&agent_host_routes::read("thread-x")).await;
    assert_eq!(read.body["kind"], "snapshot");
    assert_eq!(read.body["thread"]["head"]["title"], "Renamed");

    let deleted = h.call_as(TOKEN, "DELETE", &agent_host_routes::delete_thread("thread-x"), None).await;
    assert_eq!(deleted.status, 200);
    assert_eq!(h.get(&agent_host_routes::read("thread-x")).await.status, 404);
    h.stop().await;
}

/// agent host server — commands and reads > reads a turn diff showing every change unless whitespace is asked to be hidden
#[rt::test]
async fn reads_a_turn_diff_showing_every_change_unless_whitespace_is_asked_to_be_hidden() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let at = h.host.clock.now_iso();
    let payload = json!({
        "turnCount": 1, "turnId": null, "ref": format!("refs/orquester/checkpoints/{thread_id}/turn/1"), "status": "ready",
        "files": [{ "path": "a.txt", "additions": 1, "deletions": 0 }], "assistantMessageId": null, "completedAt": at,
    });
    h.sink(&thread_id, vec![domain_event("ev-checkpoint", &thread_id, &at, "thread.turn-diff-completed", payload)]).await;
    h.settle().await;
    *h.host.checkpoints.diff.borrow_mut() = "diff --git a/a.txt b/a.txt\n".into();
    let path = agent_host_routes::turn_diff(&thread_id, 1);
    let plain = h.get(&path).await;
    assert_eq!(plain, Reply { status: 200, body: json!({ "fromTurnCount": 0, "toTurnCount": 1, "diff": "diff --git a/a.txt b/a.txt\n" }) });
    for value in ["1", "0", "true"] {
        h.get(&format!("{path}?ignoreWhitespace={value}")).await;
    }
    let asked: Vec<_> = h.host.checkpoints.diff_requests.borrow().iter().map(|request| request.ignore_whitespace).collect();
    assert_eq!(asked, [Some(false), Some(true), Some(false), Some(true)]);
    h.stop().await;
}

/// agent host server — commands and reads > 404s an unknown item and an unknown turn diff
#[rt::test]
async fn answers_404_for_an_unknown_item_and_an_unknown_turn_diff() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    assert_eq!(h.get(&agent_host_routes::item(&thread_id, "nope")).await.status, 404);
    assert_eq!(h.get(&agent_host_routes::turn_diff(&thread_id, 7)).await.status, 404);
    h.stop().await;
}

const SHELL: &str = "bgshell:task-1";

/// A thread whose shell streamed "one\n" then "  two\n" (10 bytes), beside a row that is no tool call.
async fn shell_thread(h: &Harness) -> String {
    let thread_id = h.create_thread().await;
    let at = h.host.clock.now_iso();
    let row = |id: &str, kind: &str, payload: Value| {
        activity_event(&format!("ev-{id}"), &thread_id, &at, json!({ "id": id, "activityKind": kind, "summary": kind, "payload": payload }))
    };
    let output = |delta: &str| json!({ "toolUseId": SHELL, "streamKind": "command_output", "delta": delta });
    let rows = vec![
        row("start", "tool.started", json!({ "itemType": "command_execution", "toolUseId": SHELL })),
        row("o1", "tool.output", output("one\n")),
        row("o2", "tool.output", output("  two\n")),
        row("warn", "runtime.warning", json!({ "message": "not a tool call" })),
    ];
    h.sink(&thread_id, rows).await;
    h.settle().await;
    thread_id
}

/// agent host server — commands and reads > serves a tool call's streamed output joined from the log, and 404s with its own code
#[rt::test]
async fn serves_a_tool_calls_streamed_output_joined_from_the_log_and_404s_with_its_own_code() {
    let h = harness(Default::default()).await;
    let thread_id = shell_thread(&h).await;

    let running = h.get(&agent_host_routes::item_output(&thread_id, "start")).await;
    assert_eq!(running.status, 200);
    assert_eq!(running.body, json!({ "toolUseId": SHELL, "output": "one\n  two\n", "complete": false, "truncated": false }));

    // Not a tool call, and no such item: ITEM_NOT_FOUND, never the THREAD_NOT_FOUND a route miss answers.
    for item_id in ["warn", "nope"] {
        let missing = h.get(&agent_host_routes::item_output(&thread_id, item_id)).await;
        assert_eq!((missing.status, missing.code()), (404, "ITEM_NOT_FOUND"), "{item_id}");
    }
    let miss = h.get(&format!("{}/more", agent_host_routes::item_output(&thread_id, "start"))).await;
    assert_eq!((miss.status, miss.code()), (404, "THREAD_NOT_FOUND"));
    // A thread the host does not have is the thread's own 404.
    let gone = h.get(&agent_host_routes::item_output("thread-gone", "start")).await;
    assert_eq!((gone.status, gone.code()), (404, "THREAD_NOT_FOUND"));
    h.stop().await;
}

/// agent host server — commands and reads > answers one window of the join when offset or maxBytes asks for it, and the whole join without either
#[rt::test]
async fn answers_one_window_of_the_join_when_offset_or_max_bytes_asks_for_it_and_the_whole_join_without_either() {
    let h = harness(Default::default()).await;
    let thread_id = shell_thread(&h).await;
    let output = async |query: &str| h.get(&format!("{}{query}", agent_host_routes::item_output(&thread_id, "start"))).await;
    let first = output("?offset=0&maxBytes=4").await;
    assert_eq!(first.status, 200);
    assert_eq!(
        first.body,
        json!({ "toolUseId": SHELL, "offset": 0, "text": "one\n", "totalBytes": 10, "nextOffset": 4, "complete": false, "truncated": false })
    );
    // Either parameter alone asks for a window: maxBytes from the start, offset at the default size.
    assert_eq!(
        output("?maxBytes=3").await.body,
        json!({ "toolUseId": SHELL, "offset": 0, "text": "one", "totalBytes": 10, "nextOffset": 3, "complete": false, "truncated": false })
    );
    assert_eq!(
        output("?offset=4").await.body,
        json!({ "toolUseId": SHELL, "offset": 4, "text": "  two\n", "totalBytes": 10, "complete": false, "truncated": false })
    );
    // Neither: the whole join, exactly as a host before windows answered it.
    assert_eq!(output("").await.body, json!({ "toolUseId": SHELL, "output": "one\n  two\n", "complete": false, "truncated": false }));
    h.stop().await;
}

/// agent host server — commands and reads > refuses a malformed offset, clamps maxBytes, and answers an offset past the end as the end
#[rt::test]
async fn refuses_a_malformed_offset_clamps_max_bytes_and_answers_an_offset_past_the_end_as_the_end() {
    let h = harness(Default::default()).await;
    let thread_id = shell_thread(&h).await;
    let of = async |thread: &str, item_id: &str, query: &str| h.get(&format!("{}{query}", agent_host_routes::item_output(thread, item_id))).await;
    let output = async |query: &str| of(&thread_id, "start", query).await;
    for offset in ["abc", "-1", "1.5", "1e3", ""] {
        let refused = output(&format!("?offset={offset}&maxBytes=4")).await;
        assert_eq!((refused.status, refused.code()), (400, "INVALID_COMMAND"), "{offset}");
    }
    // A repeated offset names no one place to start: refused, whatever the values. A repeated maxBytes is a preference like any page size here: its
    // first value.
    let twice = output("?offset=1&offset=2").await;
    assert_eq!((twice.status, twice.code()), (400, "INVALID_COMMAND"));
    assert_eq!(output("?offset=0&maxBytes=3&maxBytes=100").await.body["text"], "one");
    // A window's size is a preference: below 1 it is one character, unparseable it is the default, huge it is the widest.
    assert_eq!(
        output("?offset=0&maxBytes=0").await.body,
        json!({ "toolUseId": SHELL, "offset": 0, "text": "o", "totalBytes": 10, "nextOffset": 1, "complete": false, "truncated": false })
    );
    for max_bytes in ["abc", "99999999999"] {
        assert_eq!(output(&format!("?offset=0&maxBytes={max_bytes}")).await.body["text"], "one\n  two\n", "{max_bytes}");
    }
    // At or past the end (however far, a safe integer or not) the window is the end: empty, no nextOffset.
    for offset in ["10", "11", "99999999999999999999999"] {
        let end = output(&format!("?offset={offset}")).await;
        assert_eq!(end.status, 200, "{offset}");
        let expected = json!({ "toolUseId": SHELL, "offset": 10, "text": "", "totalBytes": 10, "complete": false, "truncated": false });
        assert_eq!(end.body, expected, "{offset}");
    }
    // The same 404s as the whole join: the item's own, then the thread's.
    for item_id in ["warn", "nope"] {
        let missing = of(&thread_id, item_id, "?offset=0").await;
        assert_eq!((missing.status, missing.code()), (404, "ITEM_NOT_FOUND"), "{item_id}");
    }
    let gone = of("thread-gone", "start", "?offset=0").await;
    assert_eq!((gone.status, gone.code()), (404, "THREAD_NOT_FOUND"));
    h.stop().await;
}

/// agent host server — commands and reads > serves the provider snapshots with the host instance id
#[rt::test]
async fn serves_the_provider_snapshots_with_the_host_instance_id() {
    let h = harness(Default::default()).await;
    let result = h.get(agent_host_routes::PROVIDERS).await;
    assert_eq!(result, Reply { status: 200, body: json!({ "providers": [], "hostInstanceId": "host-test" }) });
    assert_eq!(h.post_empty(&agent_host_routes::provider_refresh("nope")).await.status, 404);
    h.stop().await;
}

/// agent host server — commands and reads > claims an attachment from a raw octet-stream body and resolves it back
#[rt::test]
async fn claims_an_attachment_from_a_raw_octet_stream_body_and_resolves_it_back() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let uploaded = h.upload(&thread_id, "?name=notes.md&type=text/markdown", b"hello attachment").await;
    assert_eq!(uploaded.status, 200);
    let attachment = uploaded.body;
    assert_eq!(attachment["name"], "notes.md");

    let resolved = h.get(&agent_host_extra_routes::attachment(&thread_id, attachment["id"].as_str().unwrap())).await;
    assert_eq!(resolved.status, 200);
    assert!(resolved.body["path"].is_string());
    assert_eq!(attachment["path"], resolved.body["path"], "the upload reply names the same absolute path the resolve route does");
    assert_eq!(h.get(&agent_host_extra_routes::attachment(&thread_id, "nope")).await.status, 404);
    h.stop().await;
}

/// agent host server — commands and reads > serves the summary fields the daemon cannot derive from the log
#[rt::test]
async fn serves_the_6_4_summary_fields_the_daemon_cannot_derive_from_the_log() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "sum-1", "go").await;
    h.settle().await;
    let Reply { status, body } = h.get(&agent_host_extra_routes::summary(&thread_id)).await;
    assert_eq!(status, 200);
    assert_eq!(body["chatSessionStatus"], "running");
    assert_eq!(body.get("backgroundLiveness"), Some(&Value::Null));
    assert_eq!(body["pendingRequests"], json!([]));
    h.stop().await;
}

/// agent host server — commands and reads > names every open request so the daemon can publish agentChat.pending
#[rt::test]
async fn names_every_open_request_so_the_daemon_can_publish_agent_chat_pending() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    // Ingestion's rows, as the adapter would produce them.
    let row = json!({
        "id": "approval:req-7", "tone": "approval", "activityKind": "approval.requested", "summary": "Run a command?",
        "payload": { "requestId": "req-7", "requestKind": "file-change" },
    });
    h.sink(&thread_id, vec![activity_event("req", &thread_id, &h.host.clock.now_iso(), row)]).await;
    h.settle().await;

    let body = h.get(&agent_host_extra_routes::summary(&thread_id)).await.body;
    assert_eq!(body["hasPendingApprovals"], true);
    let pending: Vec<_> = body["pendingRequests"].as_array().unwrap().iter().map(|request| (&request["requestId"], &request["kind"])).collect();
    assert_eq!(pending, [(&json!("req-7"), &json!("approval"))]);
    h.stop().await;
}

/// agent host server — commands and reads > answers an unknown route with 404 rather than hanging
#[rt::test]
async fn answers_an_unknown_route_with_404_rather_than_hanging() {
    let h = harness(Default::default()).await;
    assert_eq!(h.get("/nope").await.status, 404);
    assert_eq!(h.post("/threads/thread-1/unknown", json!({})).await.status, 404);
    h.stop().await;
}

// The event stream

/// agent host server — the event stream > opens with a snapshot, marks synchronized, then streams live events
#[rt::test]
async fn opens_with_a_snapshot_marks_synchronized_then_streams_live_events() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let live = h.stream(&agent_host_routes::events(&thread_id)).await;
    live.wait_kind("synchronized").await;
    assert_eq!(live.frames()[0]["kind"], "snapshot");

    h.turn(&thread_id, "s1", "hello").await;
    live.wait_for(|frames| frames.iter().any(is_message)).await;
    let frames = live.frames();
    let synchronized = frames.iter().position(|frame| frame["kind"] == "synchronized").unwrap();
    assert!(synchronized < frames.iter().position(is_message).unwrap(), "live frames follow the marker");
    live.close();
    h.settle().await;
    h.stop().await;
}

/// agent host server — the event stream > reads a bounded snapshot for the stream and `GET …/thread` only when asked
#[rt::test]
async fn reads_a_bounded_snapshot_for_the_stream_and_get_thread_only_when_asked() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    h.orchestrator.reads.take();
    for query in ["", "?window=recent", "?after=0&window=recent&agentRows=on-demand"] {
        let live = h.stream(&format!("{}{query}", agent_host_routes::events(&thread_id))).await;
        live.wait_kind("synchronized").await;
        live.close();
    }
    for query in ["", "?window=recent", "?window=everything"] {
        assert_eq!(h.get(&format!("{}{query}", agent_host_routes::read(&thread_id))).await.status, 200);
    }
    let whole = ThreadReadOptions::default();
    let recent = ThreadReadOptions { window: Some(ThreadReadWindow::Recent), ..whole };
    let on_demand = ThreadReadOptions { agent_rows: Some(AgentRowsMode::OnDemand), ..recent };
    assert_eq!(h.orchestrator.reads.take(), [whole, recent, on_demand, whole, recent, whole]);
    h.stop().await;
}

/// agent host server — the event stream > hands a history read the window's cut it names, and nothing for an empty one
#[rt::test]
async fn hands_a_history_read_the_windows_cut_it_names_and_nothing_for_an_empty_one() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let page = json!({ "threadId": thread_id, "turns": [], "items": [], "checkpoints": [], "page": { "beforeCursor": null }, "seq": 1 });
    *h.orchestrator.history.borrow_mut() = Some(serde_json::from_value(page).unwrap());
    h.get(&format!("{}?windowCut=cut-1", agent_host_routes::history(&thread_id))).await;
    h.get(&format!("{}?before=c-2&windowCut=", agent_host_routes::history(&thread_id))).await;
    let turns = Some(THREAD_HISTORY_DEFAULT_TURNS);
    assert_eq!(
        h.orchestrator.queries.take(),
        [
            ThreadHistoryQuery { window_cut: Some("cut-1".into()), turns, ..Default::default() },
            ThreadHistoryQuery { before: Some("c-2".into()), turns, ..Default::default() },
        ]
    );
    h.stop().await;
}

/// agent host server — the event stream > replays by cursor when the range is small enough
#[rt::test]
async fn replays_by_cursor_when_the_range_is_small_enough() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "s2", "hello").await;
    h.settle().await;

    let live = h.stream(&format!("{}?after=1", agent_host_routes::events(&thread_id))).await;
    live.wait_kind("synchronized").await;
    assert_eq!(live.frames()[0]["kind"], "event", "a small range replays instead of snapshotting");
    live.close();
    h.stop().await;
}

/// agent host server — the event stream > two clients converge on the same order
#[rt::test]
async fn two_clients_converge_on_the_same_order_6_6() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let a = h.stream(&agent_host_routes::events(&thread_id)).await;
    let b = h.stream(&agent_host_routes::events(&thread_id)).await;
    a.wait_kind("synchronized").await;
    b.wait_kind("synchronized").await;

    h.turn(&thread_id, "m1", "one").await;
    h.settle().await;
    let four = |frames: &[Value]| frames.iter().filter(|frame| frame["kind"] == "event").count() >= 4;
    a.wait_for(four).await;
    b.wait_for(four).await;

    // Host-authoritative and cursor-ordered: no CRDT, no client-side merge.
    assert_eq!(a.seen(), b.seen());
    assert!(a.seen().is_sorted());
    a.close();
    b.close();
    h.stop().await;
}

/// agent host server — the event stream > a thread the host does not hold answers one THREAD_NOT_FOUND error line and closes
#[rt::test]
async fn a_thread_the_host_does_not_hold_answers_one_thread_not_found_error_line_and_closes() {
    let h = harness(Default::default()).await;
    let live = h.stream(&agent_host_routes::events("never-created")).await;
    live.closed.clone().await;
    let lines: Vec<_> = live.state.raw.borrow().iter().filter(|line| !line.is_empty() && !line.starts_with(':')).cloned().collect();
    assert_eq!(lines.len(), 1);
    let line = rt::json::parse(&lines[0]).unwrap();
    assert_eq!(line["kind"], "error");
    assert_eq!(line["code"], "THREAD_NOT_FOUND");
    let gone = |line: Value| is_thread_gone_stream_error(&serde_json::from_value::<AgentChatStreamErrorLine>(line).unwrap());
    assert!(gone(line.clone()), "a client stops reconnecting on it");
    // A host from before the code: its wording alone still says so; another failure does not.
    assert!(gone(json!({ "kind": "error", "message": line["message"] })));
    assert!(!gone(json!({ "kind": "error", "message": "EIO: read failed" })));
    h.stop().await;
}

/// agent host server — the event stream > closes every open stream when the host stops
#[rt::test]
async fn closes_every_open_stream_when_the_host_stops() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let live = h.stream(&agent_host_routes::events(&thread_id)).await;
    live.wait_kind("synchronized").await;
    h.server.close().await;
    live.closed.await;
    h.host.stop().await.unwrap();
}

// a deadline is a refusal, not an internal fault

/// The one route that reaches the store ungated fails with this deadline.
fn time_out_uploads(h: &Harness, label: &'static str, ms: i64) {
    h.host.store.overrides.put_attachment.set(Rc::new(move |_| Promise::resolved(Err(DeadlineExceededError::new(label, ms).into()))));
}

/// agent host server - a deadline answers its specified status > is a 409 COMMAND_REJECTED once the host is up, never a 500
#[rt::test]
async fn is_a_409_command_rejected_once_the_host_is_up_never_a_500() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    time_out_uploads(&h, "opencode/probe", 10_000);

    let answer = h.upload(&thread_id, "?name=notes.md", b"x").await;
    // The measured defect: every non-`AgentChatCommandError` fell through to `500 COMMAND_REJECTED`, a pairing 6.2 gives no retry rule for.
    assert_eq!((answer.status, answer.code()), (409, "COMMAND_REJECTED"));
    let error = &answer.body["error"];
    assert!(error["message"].as_str().unwrap().contains("timed out"));
    // Marked as the refusal of a moment, which a merge back retries (`is_deadline_refusal`).
    assert_eq!(error["detail"], json!({ "reason": "deadline" }));
    assert!(is_deadline_refusal(error));
    h.stop().await;
}

/// agent host server - a deadline answers its specified status > is a 503 HOST_UNAVAILABLE while the host is still cold
#[rt::test]
async fn is_a_503_host_unavailable_while_the_host_is_still_cold() {
    // Gate shut: 6.2's "retry the same commandId once the host is back", which is a different instruction to the client than a plain refusal.
    let h = harness(HarnessOptions { open_gate: Some(false), ..Default::default() }).await;
    time_out_uploads(&h, "agent-host/boot", 30_000);
    let answer = h.upload("cold-thread", "?name=notes.md", b"x").await;
    assert_eq!((answer.status, answer.code()), (503, "HOST_UNAVAILABLE"));
    h.stop().await;
}

/// A real index in a directory of its own: the route answers what the index derived.
struct RealIndex {
    index: Rc<dyn ThreadIndex>,
    dir: TempDir,
}
fn real_index() -> RealIndex {
    let dir = temp_dir("agent-host-prompts-");
    let index = create_thread_index(ThreadIndexOptions { file_path: dir.join("index.sqlite"), logger: test_logger(), clock: None });
    RealIndex { index, dir }
}
async fn indexed(real: &RealIndex) -> Harness {
    harness(HarnessOptions { index: Some(real.index.clone()), ..Default::default() }).await
}
/// No index, then one that could not be opened.
fn no_index() -> [Option<Rc<dyn ThreadIndex>>; 2] {
    [None, Some(create_unavailable_thread_index())]
}

// Indexed history and search

/// agent host server — indexed history and search > answers 503 INDEX_UNAVAILABLE for history without a usable index, 404 for no thread
#[rt::test]
async fn answers_503_index_unavailable_for_history_without_a_usable_index_404_for_no_thread() {
    for index in no_index() {
        let h = harness(HarnessOptions { index, ..Default::default() }).await;
        let thread_id = h.create_thread().await;
        let answer = h.get(&agent_host_routes::history(&thread_id)).await;
        assert_eq!((answer.status, answer.code()), (503, "INDEX_UNAVAILABLE"));
        assert_eq!(h.get(&agent_host_routes::history("no-such-thread")).await.status, 404);
        h.stop().await;
    }
}

/// agent host server — indexed history and search > stamps the snapshot a thread read answers with its history bounds
#[rt::test]
async fn stamps_the_snapshot_a_thread_read_answers_with_its_history_bounds() {
    let real = real_index();
    let h = indexed(&real).await;
    let thread_id = h.create_thread().await;
    let read = h.get(&agent_host_routes::read(&thread_id)).await;
    assert_eq!(read.status, 200);
    let bounds = json!({ "indexed": true, "hasOlder": false, "beforeCursor": null, "oldestRetainedOrdinal": null, "totalTurns": 0 });
    assert_eq!(read.body["thread"]["history"], bounds);
    h.stop().await;
    real.index.close();
}

/// agent host server — indexed history and search > caps the search query by code point and answers blank queries
#[rt::test]
async fn caps_the_search_query_by_code_point_and_answers_blank_queries() {
    let real = real_index();
    let h = indexed(&real).await;

    // Clamped by code point: an astral character is never cut in half.
    let long = "🔎".repeat(250);
    let clamped = h.get(&format!("{}?q={}", agent_host_routes::SEARCH, encode_uri_component(&long))).await;
    assert_eq!(clamped.body["query"].as_str().unwrap().chars().count(), 200);

    // A blank query matches nothing, and is still a 200.
    let blank = h.get(agent_host_routes::SEARCH).await;
    assert_eq!(blank, Reply { status: 200, body: json!({ "query": "", "hits": [], "truncated": false, "indexed": true }) });
    h.stop().await;
    real.index.close();
}

/// agent host server — indexed history and search > answers search `indexed: false` with a 200 when there is no usable index
#[rt::test]
async fn answers_search_indexed_false_with_a_200_when_there_is_no_usable_index() {
    for index in no_index() {
        let h = harness(HarnessOptions { index, ..Default::default() }).await;
        let answer = h.get(&format!("{}?q=anything", agent_host_routes::SEARCH)).await;
        assert_eq!(answer, Reply { status: 200, body: json!({ "query": "anything", "hits": [], "truncated": false, "indexed": false }) });
        h.stop().await;
    }
}

// The thread's prompts (the right rail's History)

/// Append events the way ingestion does: a turn's end, a replayed prompt.
async fn sink(h: &Harness, thread_id: &str, drafts: Vec<(&str, Value)>) {
    thread_local!(static SUNK: Cell<i64> = const { Cell::new(0) });
    let at = h.host.clock.now_iso();
    let events = drafts.into_iter().map(|(r#type, payload)| {
        SUNK.set(SUNK.get() + 1);
        domain_event(&format!("sunk-{}", SUNK.get()), thread_id, &at, r#type, payload)
    });
    h.sink(thread_id, events.collect()).await;
}
fn turn_ended() -> (&'static str, Value) {
    ("thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } }))
}
fn user_prompt(message_id: &str, text: &str) -> (&'static str, Value) {
    ("thread.message-sent", json!({ "messageId": message_id, "role": "user", "text": text, "streaming": false, "turnId": null }))
}
/// One field of every prompt of a list answer.
fn prompts_field(body: &Value, field: &str) -> Vec<Value> {
    body["prompts"].as_array().unwrap().iter().map(|entry| entry[field].clone()).collect()
}

/// agent host server — the thread's prompts (the right rail's History) > lists the thread's prompts from the index, newest first — steers included
#[rt::test]
async fn lists_the_threads_prompts_from_the_index_newest_first_steers_included() {
    let real = real_index();
    let h = indexed(&real).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "c-1", "first prompt").await;
    h.settle().await;
    sink(&h, &thread_id, vec![turn_ended()]).await;
    h.turn(&thread_id, "c-2", "second [Image #1] prompt").await;
    h.settle().await;
    // Turn 2 is still running: this one steers it.
    h.turn(&thread_id, "c-3", "a steer").await;
    h.settle().await;
    real.index.drain().await;

    let path = agent_host_routes::prompts(&thread_id);
    let Reply { status, body } = h.get(&path).await;
    assert_eq!(status, 200);
    assert_eq!(body["threadId"], json!(thread_id));
    assert_eq!(body["indexed"], true);
    assert_eq!(body.get("before"), Some(&Value::Null));
    let prompts = body["prompts"].as_array().unwrap();
    let rows: Vec<_> = prompts.iter().map(|entry| json!([entry["text"], entry["turnId"], entry["turnOrdinal"], entry["rewindable"]])).collect();
    assert_eq!(rows, [json!(["a steer", "turn-2", null, null]), json!(["second prompt", "turn-2", 2, true]), json!(["first prompt", "turn-1", 1, true])]);
    assert!(prompts.iter().all(|entry| entry["truncated"] == false && entry["seq"].as_i64().unwrap() > 0));

    let first = h.get(&format!("{path}?limit=2")).await.body;
    assert_eq!(prompts_field(&first, "text"), ["a steer", "second prompt"]);
    let before = first["before"].as_str().expect("more below");
    let rest = h.get(&format!("{path}?limit=2&before={}", encode_uri_component(before))).await.body;
    assert_eq!(prompts_field(&rest, "text"), ["first prompt"]);
    assert_eq!(rest.get("before"), Some(&Value::Null));
    h.stop().await;
    real.index.close();
}

/// agent host server — the thread's prompts (the right rail's History) > answers the list `indexed: false` without a usable index, the text 503, and 404 for no thread
#[rt::test]
async fn answers_the_list_indexed_false_without_a_usable_index_the_text_503_and_404_for_no_thread() {
    for index in no_index() {
        let h = harness(HarnessOptions { index, ..Default::default() }).await;
        let thread_id = h.create_thread().await;
        let list = h.get(&agent_host_routes::prompts(&thread_id)).await;
        assert_eq!(list, Reply { status: 200, body: json!({ "threadId": thread_id, "prompts": [], "before": null, "indexed": false }) });
        let text = h.get(&agent_host_routes::prompt_text(&thread_id, "user:1")).await;
        assert_eq!((text.status, text.code()), (503, "INDEX_UNAVAILABLE"));

        for path in [agent_host_routes::prompts("no-such-thread"), agent_host_routes::prompt_text("no-such-thread", "user:1")] {
            let missing = h.get(&path).await;
            assert_eq!((missing.status, missing.code()), (404, "THREAD_NOT_FOUND"), "{path}");
        }
        h.stop().await;
    }
}

/// agent host server — the thread's prompts (the right rail's History) > serves one prompt's whole text, and 404 PROMPT_NOT_FOUND for any other id
#[rt::test]
async fn serves_one_prompts_whole_text_and_404_prompt_not_found_for_any_other_id() {
    let real = real_index();
    let h = indexed(&real).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "c-1", " look at [Image #1] this ").await;
    h.settle().await;
    sink(&h, &thread_id, vec![user_prompt("user:notice", "<task-notification>done</task-notification>")]).await;
    real.index.drain().await;
    let listed = h.get(&agent_host_routes::prompts(&thread_id)).await.body;
    let message_id = listed["prompts"][0]["messageId"].as_str().unwrap();
    assert!(message_id.contains(':'), "an id the path must encode");

    let answer = h.get(&agent_host_routes::prompt_text(&thread_id, message_id)).await;
    assert_eq!(answer, Reply { status: 200, body: json!({ "messageId": message_id, "text": "look at this", "truncated": false }) });
    for message_id in ["user:notice", "user:unknown", "assistant:turn-1"] {
        let missing = h.get(&agent_host_routes::prompt_text(&thread_id, message_id)).await;
        assert_eq!((missing.status, missing.code()), (404, "PROMPT_NOT_FOUND"), "{message_id}");
    }
    h.stop().await;
    real.index.close();
}

/// agent host server — the thread's prompts (the right rail's History) > answers `catchingUp` while the index catches up with a thread, the page once it has, and `indexed:false` for one it never will
#[rt::test]
async fn answers_catching_up_while_the_index_catches_up_with_a_thread_the_page_once_it_has_and_indexed_false_for_one_it_never_will() {
    let real = real_index();
    // The index as a host sees it while it is being rebuilt: the file is there, but live appends only reach it once fed; before that, only a
    // catch-up from the log fills it.
    let starved = OverriddenThreadIndex::new(real.index.clone());
    *starved.observe.borrow_mut() = Some(Rc::new(|_| {}));
    let h = harness(HarnessOptions { index: Some(starved.clone()), ..Default::default() }).await;
    // Written while the index sees nothing: a file rebuilt under the host.
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "c-1", "first prompt").await;
    h.settle().await;
    let unreached = h.create_named("thread-unreached").await;
    h.turn(&unreached, "c-2", "never indexed").await;
    h.settle().await;
    real.index.drain().await;

    let sweep = real.index.begin_catch_up_sweep();
    let catching = h.get(&agent_host_routes::prompts(&thread_id)).await;
    assert_eq!(catching.status, 200);
    assert_eq!(catching.body, json!({ "threadId": thread_id, "prompts": [], "before": null, "indexed": false, "catchingUp": true }));
    let text = h.get(&agent_host_routes::prompt_text(&thread_id, "user:1")).await;
    assert_eq!((text.status, text.code()), (503, "INDEX_UNAVAILABLE"), "no 404 from an index that cannot say yet");

    let store = h.host.store.clone();
    use orq_agent_host_1::agent_host::services::ThreadStore;
    let log_seq = store.last_seq(&thread_id).await.unwrap();
    let read_thread = thread_id.clone();
    real.index
        .catch_up(CatchUpInput {
            meta: IndexedThreadMeta { thread_id: thread_id.clone(), project_path: "/work/project".into(), title: "Test thread".into() },
            log_seq,
            read: Rc::new(move |cursor| Box::pin(store.read_events_from(&read_thread, cursor))),
        })
        .await;
    *starved.observe.borrow_mut() = None;
    let caught_up = h.get(&agent_host_routes::prompts(&thread_id)).await.body;
    assert_eq!(caught_up["indexed"], true);
    assert_eq!(caught_up.get("catchingUp"), None);
    assert_eq!(prompts_field(&caught_up, "text"), ["first prompt"]);
    let message_id = caught_up["prompts"][0]["messageId"].as_str().unwrap();
    assert_eq!(h.get(&agent_host_routes::prompt_text(&thread_id, message_id)).await.status, 200);
    let absent = h.get(&agent_host_routes::prompt_text(&thread_id, "user:unknown")).await;
    assert_eq!(absent.status, 404, "caught up: now a missing prompt is a 404");

    // The sweep ends without reaching the other thread: nothing will now before the host restarts, which is what plain `indexed:false` says.
    sweep.end();
    let behind = h.get(&agent_host_routes::prompts(&unreached)).await;
    assert_eq!(behind.body, json!({ "threadId": unreached, "prompts": [], "before": null, "indexed": false }));
    assert_eq!(h.get(&agent_host_routes::prompt_text(&unreached, "user:2")).await.status, 503);
    h.stop().await;
    real.index.close();
}

/// agent host server — the thread's prompts (the right rail's History) > answers a read that failed with a retryable 503 INDEX_UNAVAILABLE, never an empty page
#[rt::test]
async fn answers_a_read_that_failed_with_a_retryable_503_index_unavailable_never_an_empty_page() {
    let real = real_index();
    let h = indexed(&real).await;
    let thread_id = h.create_thread().await;
    real.index.drain().await;
    let damaged = sqlite::Database::new(&real.dir.join("index.sqlite")).unwrap();
    let tables = damaged.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").unwrap().all(()).unwrap();
    for table in tables {
        let name = table.text("name").unwrap().replace('"', "\"\"");
        damaged.exec(&format!(r#"DROP TABLE IF EXISTS "{name}""#)).unwrap();
    }
    damaged.close().unwrap();
    for path in [agent_host_routes::prompts(&thread_id), agent_host_routes::prompt_text(&thread_id, "user:1")] {
        let answer = h.get(&path).await;
        assert_eq!((answer.status, answer.code()), (503, "INDEX_UNAVAILABLE"), "{path}");
    }
    h.stop().await;
    real.index.close();
}

/// agent host server — the thread's prompts (the right rail's History) > reads a prompt longer than the index keeps back from its own line in the log
#[rt::test]
async fn reads_a_prompt_longer_than_the_index_keeps_back_from_its_own_line_in_the_log() {
    let real = real_index();
    let h = indexed(&real).await;
    let thread_id = h.create_thread().await;
    let long = format!("{} and the rest", "x".repeat(200_000));
    let twice = "y".repeat(200_005);
    sink(&h, &thread_id, vec![user_prompt("user:long", &long), user_prompt("user:twice", &twice), user_prompt("user:twice", &format!("{twice}!"))]).await;
    real.index.drain().await;

    let listed = h.get(&agent_host_routes::prompts(&thread_id)).await.body;
    let entry = listed["prompts"].as_array().unwrap().iter().find(|entry| entry["messageId"] == "user:long").unwrap();
    assert_eq!(entry["text"].as_str().unwrap().len(), 4000);
    assert_eq!(entry["truncated"], true);

    let whole = h.get(&agent_host_routes::prompt_text(&thread_id, "user:long")).await;
    assert_eq!(whole.status, 200);
    assert!(whole.body == json!({ "messageId": "user:long", "text": long, "truncated": false }));

    let cut = async |message_id: &str, of: &str| {
        let answer = h.get(&agent_host_routes::prompt_text(&thread_id, message_id)).await.body;
        assert_eq!(answer["messageId"], message_id);
        assert_eq!(answer["truncated"], true);
        let text = answer["text"].as_str().unwrap();
        assert!(!text.is_empty() && text.len() < of.len());
        assert!(of.starts_with(text));
    };
    // Written twice, so no one line holds its latest text: the index's copy, said to be cut.
    cut("user:twice", &twice).await;
    // A log that no longer holds the prompt at its line: the same fallback.
    h.host.store.truncate_at(&thread_id, 0);
    cut("user:long", &long).await;
    h.stop().await;
    real.index.close();
}

// a thread's new session-tool manifest

/// agent host server, a thread's new session-tool manifest > POST /threads/:id/session-tools/refresh hands the manifest over and answers what was applied
#[rt::test]
async fn post_threads_id_session_tools_refresh_hands_the_manifest_over_and_answers_what_was_applied() {
    let seen = Rc::<RefCell<Vec<(String, Value)>>>::default();
    let told = seen.clone();
    let refresh: SessionToolsRefresh = Rc::new(move |thread_id, body| {
        told.borrow_mut().push((thread_id.to_owned(), to_value(&body)));
        Box::pin(async { Ok(SessionToolsRefreshResponse { applied: SessionToolsRefreshApplied::NextIdle }) })
    });
    let h = harness(HarnessOptions { session_tools_refresh: Some(refresh), ..Default::default() }).await;
    let path = agent_host_routes::session_tools_refresh("thread-1");
    let body = json!({ "manifest": { "tools": ["list_sessions"], "instructions": "## Orquester", "deny": ["remote"] } });
    let answered = h.post(&path, body.clone()).await;
    assert_eq!(answered, Reply { status: 200, body: json!({ "applied": "next-idle" }) });
    assert_eq!(*seen.borrow(), [("thread-1".to_owned(), body.clone())]);
    assert_eq!(h.post(&path, json!({ "manifest": { "tools": "x" } })).await.status, 400);
    assert_eq!(h.call_as("wrong-token", "POST", &path, Some(body)).await.status, 401);
    assert_eq!(seen.borrow().len(), 1);
    h.stop().await;
}

/// agent host server, a thread's new session-tool manifest > a host without the hook answers the route-miss 404 (an older host)
#[rt::test]
async fn a_host_without_the_hook_answers_the_route_miss_404_an_older_host() {
    let h = harness(Default::default()).await;
    let body = json!({ "manifest": { "tools": [], "instructions": "", "deny": [] } });
    assert_eq!(h.post(&agent_host_routes::session_tools_refresh("thread-1"), body).await.status, 404);
    h.stop().await;
}

// Agent Profiles' prepared-dir leases

/// agent host server — Agent Profiles' prepared-dir leases > GET /profiles/leases answers the orchestrator's live prepared dirs, behind the host's auth
#[rt::test]
async fn get_profiles_leases_answers_the_orchestrators_live_prepared_dirs_behind_the_hosts_auth() {
    let h = harness(Default::default()).await;
    let profile = serde_json::from_value(json!({ "profileId": "p1", "revision": "1", "preparedDir": "/profiles/p1/prepared/v1" })).unwrap();
    let thread_id = h.create(TestThreadInput { profile: Some(profile), ..Default::default() }).await;
    let leases = agent_host_routes::PROFILE_LEASES;
    assert_eq!(h.get(leases).await.body, json!({ "preparedDirs": [] }));
    h.turn(&thread_id, "lease-start", "go").await;
    h.settle().await;
    assert_eq!(h.get(leases).await, Reply { status: 200, body: json!({ "preparedDirs": ["/profiles/p1/prepared/v1"] }) });
    assert_eq!(h.call_as("wrong-token", "GET", leases, None).await.status, 401);
    assert_eq!(h.post_empty(leases).await.status, 404, "only GET is the route");
    h.stop().await;
}

// OpenCode server recycling

/// agent host server, OpenCode server recycling > POST /opencode/recycle-idle answers the OpenCode adapter's counts
#[rt::test]
async fn post_opencode_recycle_idle_answers_the_opencode_adapters_counts() {
    let opencode = scripted(AgentAdapterId::Opencode);
    let inputs = Rc::<RefCell<Vec<Option<String>>>>::default();
    let asked = inputs.clone();
    opencode.overrides.recycle_idle_servers.set(Rc::new(move |pool_key| {
        asked.borrow_mut().push(pool_key.map(str::to_owned));
        Promise::resolved(Ok(RecycleIdleServersResult { recycled: 2, deferred: 1 }))
    }));
    let h = harness(HarnessOptions { adapters: adapters(&[&opencode]), ..Default::default() }).await;
    let recycle = agent_host_routes::RECYCLE_IDLE_OPEN_CODE;
    assert_eq!(h.post_empty(recycle).await, Reply { status: 200, body: json!({ "recycled": 2, "deferred": 1 }) });
    assert_eq!(inputs.borrow().len(), 1);
    assert_eq!(h.get(recycle).await.status, 404, "only POST is the route");
    assert_eq!(inputs.borrow().len(), 1);
    assert_eq!(h.call_as("wrong-token", "POST", recycle, None).await.status, 401, "behind the host's auth like every route");
    assert_eq!(inputs.borrow().len(), 1);

    // An optional pool key narrows the recycle; an empty or odd one recycles every server.
    for pool_key in [json!("profile-a"), json!(""), json!(7)] {
        h.post(recycle, json!({ "poolKey": pool_key })).await;
    }
    assert_eq!(*inputs.borrow(), [None, Some("profile-a".to_owned()), None, None]);
    h.stop().await;
}

/// agent host server, OpenCode server recycling > recycles nothing when no adapter serves OpenCode
#[rt::test]
async fn recycles_nothing_when_no_adapter_serves_opencode() {
    let h = harness(HarnessOptions { adapters: adapters(&[&scripted(AgentAdapterId::Claude)]), ..Default::default() }).await;
    let answered = h.post_empty(agent_host_routes::RECYCLE_IDLE_OPEN_CODE).await;
    assert_eq!(answered, Reply { status: 200, body: json!({ "recycled": 0, "deferred": 0 }) });
    h.stop().await;
}

// A thread's session catalog (Agent Profiles composer)

/// agent host server — a thread's session catalog (Agent Profiles composer) > GET /threads/:id/catalog answers the live session's report, else live: false — never a start
#[rt::test]
async fn get_threads_id_catalog_answers_the_live_sessions_report_else_live_false_never_a_start() {
    let slash_commands = json!([{ "name": "review", "description": "Review" }]);
    let skills = json!([{ "name": "lint", "path": "/p/lint/SKILL.md", "enabled": true }]);
    let report = orq_agent_host_boxes_1::agent_host::adapter::SessionCatalog {
        slash_commands: serde_json::from_value(slash_commands.clone()).unwrap(),
        skills: serde_json::from_value(skills.clone()).unwrap(),
    };
    let answer = Rc::new(RefCell::new(Ok(Some(report))));
    let asked = Rc::<RefCell<Vec<String>>>::default();
    let claude = scripted(AgentAdapterId::Claude);
    let (answers, asks) = (answer.clone(), asked.clone());
    claude.overrides.session_catalog.set(Rc::new(move |thread_id| {
        asks.borrow_mut().push(thread_id.to_owned());
        Promise::resolved(answers.borrow().clone())
    }));
    let h = harness(HarnessOptions { adapters: adapters(&[&claude]), ..Default::default() }).await;
    let thread_id = h.create_thread().await;
    let path = agent_host_routes::catalog(&thread_id);
    assert_eq!(h.get(&path).await, Reply { status: 200, body: json!({ "live": true, "slashCommands": slash_commands, "skills": skills }) });
    let nothing = json!({ "live": false, "slashCommands": [], "skills": [] });
    *answer.borrow_mut() = Ok(None);
    assert_eq!(h.get(&path).await.body, nothing);
    *answer.borrow_mut() = Err(Error::new("the provider hung up"));
    assert_eq!(h.get(&path).await.body, nothing);
    assert_eq!(*asked.borrow(), [thread_id.as_str(); 3]);
    assert!(!claude.calls.borrow().iter().any(|call| call.kind == ScriptedCallKind::StartSession), "a read never starts a session");
    let missing = h.get(&agent_host_routes::catalog("no-such-thread")).await;
    assert_eq!((missing.status, missing.code()), (404, "THREAD_NOT_FOUND"));
    h.stop().await;
}

/// agent host server — a thread's session catalog (Agent Profiles composer) > answers live: false for an adapter without the read
#[rt::test]
async fn answers_live_false_for_an_adapter_without_the_read() {
    let h = harness(HarnessOptions { adapters: adapters(&[&scripted(AgentAdapterId::Claude)]), ..Default::default() }).await;
    let thread_id = h.create_thread().await;
    assert_eq!(h.get(&agent_host_routes::catalog(&thread_id)).await.body, json!({ "live": false, "slashCommands": [], "skills": [] }));
    h.stop().await;
}

// the deploy's goal hold

/// agent host server, the deploy's goal hold > POST /goals/hold renews the lease and answers every thread held after it
#[rt::test]
async fn post_goals_hold_renews_the_lease_and_answers_every_thread_held_after_it() {
    let goals = json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true });
    let codex = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Codex),
        capabilities: Some(AdapterCapabilities { goals: serde_json::from_value(goals).unwrap(), ..default_scripted_capabilities() }),
        goal_command: Some(Rc::new(|_, _, _| Box::pin(async { Ok(Default::default()) }))),
        ..Default::default()
    });
    let h = harness(HarnessOptions { adapters: adapters(&[&codex]), ..Default::default() }).await;
    let hold = agent_host_routes::HOLD_GOALS;
    assert_eq!(h.post_empty(hold).await, Reply { status: 200, body: json!({ "heldThreadIds": [] }) });

    // A Codex thread whose goal continues, its turn running.
    let thread_id = h.create(TestThreadInput { ref_id: Some("codex".into()), ..Default::default() }).await;
    h.turn(&thread_id, "c-work", "work").await;
    h.settle().await;
    let goal_event = runtime_event(json!({
        "eventId": "goal-set", "threadId": thread_id, "createdAt": "1970-01-01T00:00:00.000Z", "type": "thread.goal.updated",
        "payload": { "goal": { "objective": "ship it", "status": "active" }, "change": "set" },
    }));
    let rows = runtime_event_to_activities(&goal_event, RuntimeEventToActivitiesOptions::default());
    let events = rows.iter().map(|row| {
        domain_event("ingest-goal-set", &thread_id, "1970-01-01T00:00:00.000Z", "thread.activity-appended", json!({ "activity": row }))
    });
    h.sink(&thread_id, events.collect()).await;

    let held = h.post_empty(hold).await;
    assert_eq!(held, Reply { status: 200, body: json!({ "heldThreadIds": [thread_id] }) });
    // A renewal answers the thread already held.
    assert_eq!(h.post_empty(hold).await.body, json!({ "heldThreadIds": [thread_id] }));
    // Only POST is the route.
    assert_eq!(h.get(hold).await.status, 404);
    h.stop().await;
}

/// agent host server, the deploy's goal hold > POST /goals/resume-sessions takes the threads it knows and refuses a malformed body whole
#[rt::test]
async fn post_goals_resume_sessions_takes_the_threads_it_knows_and_refuses_a_malformed_body_whole() {
    let h = harness(Default::default()).await;
    let thread_id = h.create(TestThreadInput { ref_id: Some("claude".into()), ..Default::default() }).await;
    // The resume itself is the orchestrator's (goal-legacy-handover.test.ts): here, what the route takes and what it refuses.
    let resume = agent_host_routes::RESUME_GOAL_SESSIONS;
    let taken = h.post(resume, json!({ "threadIds": [thread_id, "thread-missing", "../escape"] })).await;
    assert_eq!(taken, Reply { status: 200, body: json!({ "threadIds": [thread_id] }) });

    for body in [json!({}), json!({ "threadIds": "x" }), json!({ "threadIds": [7] }), json!({ "threadIds": vec!["t"; 1_001] })] {
        let refused = h.post(resume, body.clone()).await;
        assert_eq!(refused.status, 400, "{body:.60}");
    }
    assert_eq!(h.get(resume).await.status, 404, "only POST is the route");
    h.stop().await;
}

// Thread lineage's fork route

fn fork_body(thread_id: &str) -> Value {
    json!({
        "threadId": thread_id, "projectPath": "/work/project", "cwd": "/work/project", "title": "Fork", "refId": "claude", "accountId": "acc1",
        "home": "account", "fork": {},
    })
}

/// agent host server — thread lineage's fork route > creates the child as a fork of the thread in the path, and refuses a malformed child id
#[rt::test]
async fn creates_the_child_as_a_fork_of_the_thread_in_the_path_and_refuses_a_malformed_child_id() {
    let h = harness(Default::default()).await;
    let parent_id = h.create_thread().await;
    let created = h.post(&agent_host_routes::fork_thread(&parent_id), fork_body("fork-child-1")).await;
    assert_eq!(created.status, 200);
    assert_eq!(created.body["head"]["id"], "fork-child-1");
    assert_eq!(created.body["head"]["lineage"]["parentThreadId"], json!(parent_id));
    assert_eq!(created.body["strategy"], "empty", "nothing to carry over from an empty parent");

    assert_eq!(h.post(&agent_host_routes::fork_thread(&parent_id), fork_body("../x")).await.status, 400);
    assert_eq!(h.post(&agent_host_routes::fork_thread("nope"), fork_body("fork-child-2")).await.status, 404);
    h.stop().await;
}

/// agent host server — thread lineage's fork route > confirmOnly answers a child the host holds and never creates one
#[rt::test]
async fn confirm_only_answers_a_child_the_host_holds_and_never_creates_one() {
    let h = harness(Default::default()).await;
    let parent_id = h.create_thread().await;
    let fork = agent_host_routes::fork_thread(&parent_id);
    let body = fork_body("fork-child-3");
    let mut confirm = body.clone();
    confirm["confirmOnly"] = json!(true);
    let absent = h.post(&fork, confirm.clone()).await;
    assert_eq!((absent.status, absent.code()), (404, "THREAD_NOT_FOUND"));
    assert_eq!(h.get(&agent_host_routes::read("fork-child-3")).await.status, 404, "nothing was created");

    // Two forks of one child at once: one `thread.created`, both answered with it. The first is held at its write until the second is in; the
    // in-memory store would answer it before that.
    let (written, store) = (Deferred::new(), h.host.store.clone());
    let held = written.promise();
    h.host.store.overrides.append.set(Rc::new(move |input| {
        store.overrides.append.clear();
        let (store, held) = (store.clone(), held.clone());
        rt::spawn(async move {
            held.await;
            store.append(input).await
        })
    }));
    let cut = || h.host.orchestrator.fork_thread(&parent_id, serde_json::from_value(body.clone()).unwrap());
    let (one, two) = (cut(), cut());
    written.resolve(());
    assert_eq!([one.await.unwrap().head.id.as_str(), two.await.unwrap().head.id.as_str()], ["fork-child-3", "fork-child-3"]);
    let created = h.host.store.logs.borrow()["fork-child-3"].iter().filter(|event| rt::json::to_value(&***event)["type"] == "thread.created").count();
    assert_eq!(created, 1);
    assert_eq!(h.thread("fork-child-3").await["head"]["lineage"]["parentThreadId"], json!(parent_id));
    let confirmed = h.post(&fork, confirm).await;
    assert_eq!(confirmed.status, 200);
    assert_eq!(confirmed.body["head"]["id"], "fork-child-3");
    assert_eq!(confirmed.body["lineage"]["parentThreadId"], json!(parent_id));
    assert_eq!(confirmed.body["strategy"], "empty");
    h.stop().await;
}

// The thread's head (follow-up: head reads)

fn head_path(thread_id: &str, query: ThreadHeadQuery) -> String {
    let mut params = UrlSearchParams::new();
    for (name, value) in thread_head_query_params(&query) {
        params.append(&name, &value);
    }
    format!("{}?{params}", agent_host_routes::head(thread_id))
}

/// agent host server — the thread's head (follow-up: head reads) > serves the current head and matches its opening message through the URL query
#[rt::test]
async fn serves_the_current_head_and_matches_its_opening_message_through_the_url_query() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    h.turn(&thread_id, "c-head-1", "hello").await;
    h.settle().await;
    let snap = h.thread(&thread_id).await;
    let message_id = snap["turns"].as_array().unwrap().last().unwrap()["userMessageId"].as_str().expect("the sent message opened the turn").to_owned();
    let query = ThreadHeadQuery { reply_chars: Some(50), turn_ids: Some(vec!["nope".into()]), message_ids: Some(vec![message_id.clone()]) };
    let Reply { status, body } = h.get(&head_path(&thread_id, query)).await;
    assert_eq!(status, 200);
    assert_eq!(body["seq"], snap["seq"]);
    assert_eq!(body["head"]["id"], json!(thread_id));
    assert_eq!(body["startedTurnCount"], 1);
    assert_eq!(body["runningTurn"]["turnId"], "turn-1");
    assert_eq!(body.get("lastReply"), Some(&Value::Null));
    let matched: Vec<_> = body["matchedTurns"].as_array().unwrap().iter().map(|turn| json!([turn["turnId"], turn["userMessageId"], turn["state"]])).collect();
    assert_eq!(matched, [json!(["turn-1", message_id, "running"])]);
    h.stop().await;
}

/// agent host server — the thread's head (follow-up: head reads) > refuses a lookup past the cap with 400 INVALID_COMMAND rather than cutting it short
#[rt::test]
async fn refuses_a_lookup_past_the_cap_with_400_invalid_command_rather_than_cutting_it_short() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let ids = (0..=THREAD_HEAD_LOOKUP_MAX).map(|i| format!("m{i}")).collect();
    let refused = h.get(&head_path(&thread_id, ThreadHeadQuery { message_ids: Some(ids), ..Default::default() })).await;
    assert_eq!((refused.status, refused.code()), (400, "INVALID_COMMAND"));
    h.stop().await;
}

/// agent host server — the thread's head (follow-up: head reads) > a thread it does not hold is its own THREAD_NOT_FOUND, never the route miss an older host answers
#[rt::test]
async fn a_thread_it_does_not_hold_is_its_own_thread_not_found_never_the_route_miss_an_older_host_answers() {
    let h = harness(Default::default()).await;
    let gone = h.get(&agent_host_routes::head("nope")).await;
    assert_eq!((gone.status, gone.code()), (404, "THREAD_NOT_FOUND"));
    let message = gone.body["error"]["message"].as_str().unwrap();
    assert!(!message.starts_with("No route for"), "{message}");
    h.stop().await;
}

// On-demand agent rows

/// A settled agent `a` (a call and its words) and a running one `b`, ingested as an adapter's rows.
async fn fleet_thread(h: &Harness, id: &str) -> String {
    let thread_id = h.create_named(id).await;
    h.turn(&thread_id, "c-fleet", "go").await;
    h.settle().await;
    let at = "1970-01-01T00:00:01.000Z";
    let row = |id: &str, kind: &str, payload: Value, agent_id: Option<&str>| {
        let mut fields = json!({ "id": id, "activityKind": kind, "summary": kind, "payload": payload });
        if let Some(agent_id) = agent_id {
            fields["agentId"] = json!(agent_id);
        }
        activity_event(&format!("ingest-{id}"), &thread_id, at, fields)
    };
    let words = json!({ "messageId": "aw", "role": "assistant", "text": "found it", "streaming": false, "turnId": null, "agentId": "a" });
    let events = vec![
        row("a-launch", "task.started", json!({ "taskId": "a", "agentKind": "agent", "title": "A" }), None),
        row("b-launch", "task.started", json!({ "taskId": "b", "agentKind": "agent", "title": "B" }), None),
        row("a1-start", "tool.started", json!({ "toolUseId": "a1", "title": "Bash" }), Some("a")),
        row("a1-done", "tool.completed", json!({ "toolUseId": "a1", "title": "Bash" }), Some("a")),
        domain_event("ingest-aw", &thread_id, at, "thread.message-sent", words),
        row("b1-start", "tool.started", json!({ "toolUseId": "b1", "title": "Read" }), Some("b")),
        row("a-end", "task.completed", json!({ "taskId": "a", "agentKind": "agent", "status": "completed" }), None),
    ];
    h.sink(&thread_id, events).await;
    h.settle().await;
    thread_id
}
fn ids_of(items: &Value) -> Vec<String> {
    items.as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect()
}
fn on_demand(path: String) -> String {
    format!("{path}?agentRows=on-demand")
}

/// agent host server — on-demand agent rows > a read without the opt-in is byte for byte the full snapshot; with it, the settled agent's rows are left out and named
#[rt::test]
async fn a_read_without_the_opt_in_is_byte_for_byte_the_full_snapshot_with_it_the_settled_agents_rows_are_left_out_and_named() {
    let h = harness(Default::default()).await;
    let thread_id = fleet_thread(&h, "thread-1").await;
    let read = agent_host_routes::read(&thread_id);
    let full = h.get(&read).await;
    let unknown = h.get(&format!("{read}?agentRows=everything")).await;
    assert_eq!(unknown.body, full.body, "only the one value opts in");
    let mut snap = full.body["thread"].clone();
    assert_eq!(snap.get("omittedAgentIds"), None);
    let mut omitted = h.get(&on_demand(read)).await.body["thread"].clone();
    let status = |id: &str| snap["roster"].as_array().unwrap().iter().find(|entry| entry["id"] == id).unwrap()["status"].clone();
    assert_eq!(status("a"), "completed");
    assert_eq!(status("b"), "running");
    assert_eq!(omitted["omittedAgentIds"], json!(["a"]));
    let kept = ids_of(&omitted["items"]);
    let left: Vec<_> = ids_of(&snap["items"]).into_iter().filter(|id| !kept.contains(id) && id.starts_with('a')).collect();
    assert_eq!(left, ["a1-start", "a1-done", "aw"]);
    for id in ["a-launch", "a-end", "b-launch"] {
        assert!(kept.iter().any(|kept| kept == id), "{id}");
    }
    // Nothing but the items and the list moved.
    snap.as_object_mut().unwrap().shift_remove("items");
    for key in ["items", "omittedAgentIds"] {
        omitted.as_object_mut().unwrap().shift_remove(key);
    }
    assert_eq!(omitted, snap);
    h.stop().await;
}

/// agent host server — on-demand agent rows > a POST naming the stream writes the agent's rows into that stream, after `synchronized`
#[rt::test]
async fn a_post_naming_the_stream_writes_the_agents_rows_into_that_stream_after_synchronized() {
    let h = harness(Default::default()).await;
    let thread_id = fleet_thread(&h, "thread-1").await;
    let full = h.thread(&thread_id).await;
    let plain = h.stream(&agent_host_routes::events(&thread_id)).await;
    let live = h.stream(&on_demand(agent_host_routes::events(&thread_id))).await;
    plain.wait_kind("synchronized").await;
    live.wait_kind("synchronized").await;
    assert_eq!(plain.first("synchronized").get("streamId"), None, "a stream without the opt-in has no id");
    let stream_id = live.first("synchronized")["streamId"].clone();
    assert!(stream_id.is_string());
    assert!(live.frames()[0]["thread"]["omittedAgentIds"].as_array().unwrap().contains(&json!("a")));

    let answer = h.post(&agent_host_routes::agent_rows(&thread_id), json!({ "streamId": stream_id, "agentIds": ["a"] })).await;
    assert_eq!(answer, Reply { status: 200, body: json!({ "ok": true }) });
    live.wait_kind("agent-rows").await;
    let frame = live.first("agent-rows");
    assert_eq!(frame["agentIds"], json!(["a"]));
    assert_eq!(frame["seq"], full["seq"]);
    let rows: Vec<_> = full["items"].as_array().unwrap().iter().filter(|item| item["agentId"] == "a" && item["id"] != "a-end").cloned().collect();
    assert_eq!(frame["items"], Value::Array(rows));
    assert_eq!(frame["after"].as_array().unwrap().len(), frame["items"].as_array().unwrap().len());
    assert!(!plain.frames().iter().any(|frame| frame["kind"] == "agent-rows"), "only the named stream");
    plain.close();
    live.close();
    h.stop().await;
}

/// agent host server — on-demand agent rows > answers 404 STREAM_NOT_FOUND for a stream it does not hold or another thread's, and 400 for a malformed body
#[rt::test]
async fn answers_404_stream_not_found_for_a_stream_it_does_not_hold_or_another_threads_and_400_for_a_malformed_body() {
    let h = harness(Default::default()).await;
    let thread_id = fleet_thread(&h, "thread-1").await;
    let other = h.create_named("thread-other").await;
    let live = h.stream(&on_demand(agent_host_routes::events(&thread_id))).await;
    live.wait_kind("synchronized").await;
    let stream_id = live.first("synchronized")["streamId"].clone();
    let rows = agent_host_routes::agent_rows(&thread_id);

    let unknown = h.post(&rows, json!({ "streamId": "nope", "agentIds": ["a"] })).await;
    assert_eq!((unknown.status, unknown.code()), (404, "STREAM_NOT_FOUND"));
    let elsewhere = h.post(&agent_host_routes::agent_rows(&other), json!({ "streamId": stream_id, "agentIds": ["a"] })).await;
    assert_eq!((elsewhere.status, elsewhere.code()), (404, "STREAM_NOT_FOUND"));
    // A request whose frames cannot be built (the thread is gone) answers so, never a hang.
    let deleted = fleet_thread(&h, "thread-doomed").await;
    let doomed = h.stream(&on_demand(agent_host_routes::events(&deleted))).await;
    doomed.wait_kind("synchronized").await;
    let doomed_id = doomed.first("synchronized")["streamId"].clone();
    assert_eq!(h.call_as(TOKEN, "DELETE", &format!("/threads/{deleted}"), None).await.status, 200);
    let gone = h.post(&agent_host_routes::agent_rows(&deleted), json!({ "streamId": doomed_id, "agentIds": ["a"] })).await;
    assert_eq!((gone.status, gone.code()), (404, "THREAD_NOT_FOUND"));
    doomed.close();
    for body in [
        json!({}),
        json!({ "streamId": stream_id }),
        json!({ "streamId": stream_id, "agentIds": [] }),
        json!({ "streamId": stream_id, "agentIds": [7] }),
    ] {
        let refused = h.post(&rows, body.clone()).await;
        assert_eq!((refused.status, refused.code()), (400, "INVALID_COMMAND"), "{body}");
    }
    live.close();
    h.stop().await;
}

// Host updates

fn foreign(thread_id: &str) -> Rc<ThreadOwnership> {
    create_thread_ownership(ThreadOwnershipInput { foreign_thread_ids: vec![thread_id.into()] })
}

/// agent host server — host updates > answers 409 THREAD_NOT_OWNED on every route of a foreign thread until it is adopted
#[rt::test]
async fn answers_409_thread_not_owned_on_every_route_of_a_foreign_thread_until_it_is_adopted() {
    let h = harness(HarnessOptions { ownership: Some(foreign("theirs")), ..Default::default() }).await;
    for (method, path) in [
        ("GET", agent_host_routes::read("theirs")),
        ("GET", agent_host_routes::events("theirs")),
        ("POST", agent_host_routes::turn("theirs")),
        ("DELETE", agent_host_routes::delete_thread("theirs")),
    ] {
        let body = (method == "POST").then(|| json!({ "commandId": "c-1", "input": "hi" }));
        let result = h.call_as(TOKEN, method, &path, body).await;
        assert_eq!((result.status, result.code()), (409, "THREAD_NOT_OWNED"), "{method} {path}");
    }
    // The thread does not exist here at all: the adoption says so with a 404.
    let adopted = h.post_empty(&agent_host_routes::adopt("theirs")).await;
    assert_eq!((adopted.status, adopted.code()), (404, "THREAD_NOT_FOUND"));
    h.stop().await;
}

/// agent host server — host updates > retires over the wire: health reports it, creation is refused, a released thread's stream ends
#[rt::test]
async fn retires_over_the_wire_health_reports_it_creation_is_refused_a_released_threads_stream_ends() {
    let h = harness(Default::default()).await;
    let thread_id = h.create_thread().await;
    let live = h.stream(&agent_host_routes::events(&thread_id)).await;
    live.wait_kind("snapshot").await;

    let retired = h.post_empty(agent_host_routes::RETIRE).await;
    assert_eq!(retired, Reply { status: 200, body: json!({ "ownedThreadIds": [] }) }, "nothing ran: everything is released");
    live.closed.await;

    let body = h.get(agent_host_routes::HEALTH).await.body;
    assert_eq!(body["retiring"], true);
    assert_eq!(body["ownedThreadIds"], json!([]));
    assert_eq!(h.get(&agent_host_routes::read(&thread_id)).await.code(), "THREAD_NOT_OWNED");
    let request = json!({
        "threadId": "fresh", "projectPath": "/work/project", "cwd": "/work/project", "title": "t", "refId": "claude", "accountId": "acc1",
        "home": "account", "modelSelection": { "model": "m" }, "runtimeMode": "approval-required",
    });
    let created = h.post(agent_host_routes::CREATE_THREAD, request).await;
    assert_eq!((created.status, created.code()), (409, "HOST_RETIRING"));
    assert_eq!(h.post_empty(&agent_host_routes::adopt(&thread_id)).await.code(), "HOST_RETIRING", "a retiring host adopts nothing");

    let unretired = h.post_empty(agent_host_routes::UNRETIRE).await;
    assert_eq!(unretired.body, json!({ "ownedThreadIds": [thread_id] }));
    assert_eq!(h.get(&agent_host_routes::read(&thread_id)).await.status, 200);
    assert_eq!(h.get(agent_host_routes::HEALTH).await.body["retiring"], false);
    h.stop().await;
}

/// A request of `path` whose client is gone, for the server too, while the request waits at the thread's gate.
async fn leave_at_gate(h: &Harness, path: &str) {
    let waiting = open_request(&h.socket_path(), "GET", path, vec![bearer(TOKEN)]);
    waiting.on_error(|_| {});
    // Listened for after the server's own handler, which has reached the gate by then.
    let at_gate = Rc::<RefCell<Option<ServerResponse>>>::default();
    let reached = Deferred::<()>::new();
    let (arrived, seen) = (reached.clone(), at_gate.clone());
    h.server.server.on_request(move |_, response| {
        *seen.borrow_mut() = Some(response.clone());
        arrived.resolve(());
    });
    waiting.end();
    reached.promise().await;
    let response = at_gate.take().unwrap();
    let gone = Deferred::<()>::new();
    let closes = gone.clone();
    response.once_close(move || {
        closes.resolve(());
    });
    waiting.destroy();
    gone.promise().await;
}

/// agent host server — host updates > a request whose client goes away while it waits at the thread's gate is not left counted
#[rt::test]
async fn a_request_whose_client_goes_away_while_it_waits_at_the_threads_gate_is_not_left_counted() {
    let ownership = foreign("arriving");
    let h = harness(HarnessOptions { ownership: Some(ownership.clone()), ..Default::default() }).await;
    // An adoption in flight: requests for the thread wait at its gate.
    let finish_adoption = ownership.adopt("arriving").unwrap().expect("it was foreign");
    let settled = Deferred::<()>::new();
    let settles = settled.clone();
    ownership.on_settled(move |thread_id| {
        if thread_id == "arriving" {
            settles.resolve(());
        }
    });
    leave_at_gate(&h, &agent_host_routes::read("arriving")).await;
    finish_adoption();
    settled.promise().await;
    assert_eq!(ownership.in_flight("arriving"), 0, "a retiring host could still release it");
    h.stop().await;
}

/// agent host server — host updates > an event stream whose client goes away while it waits at the thread's gate is never subscribed
#[rt::test]
async fn an_event_stream_whose_client_goes_away_while_it_waits_at_the_threads_gate_is_never_subscribed() {
    let ownership = foreign("arriving");
    let watcher = Rc::<RefCell<Vec<&str>>>::default();
    let watched = watcher.clone();
    let add_provider_watcher: Rc<dyn Fn() -> Subscription> = Rc::new(move || {
        watched.borrow_mut().push("taken");
        let watched = watched.clone();
        Subscription::new(move || watched.borrow_mut().push("released"))
    });
    let h = harness(HarnessOptions {
        ownership: Some(ownership.clone()),
        add_provider_watcher: Some(add_provider_watcher),
        ..Default::default()
    })
    .await;
    let finish_adoption = ownership.adopt("arriving").unwrap().expect("it was foreign");
    leave_at_gate(&h, &agent_host_routes::events("arriving")).await;
    finish_adoption();
    // The request goes on in the microtasks of the adoption's end.
    tick().await;
    assert_eq!(ownership.in_flight("arriving"), 0);
    assert_eq!(*watcher.borrow(), ["taken", "released"]);
    assert_eq!(*h.orchestrator.subscribed.borrow(), [""; 0]);
    h.stop().await;
}
