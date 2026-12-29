//! Port of apps/daemon/src/agent-host/adapters/opencode/recycle.test.ts
//!
//! OpenCode server recycling, at the adapter: the REAL adapter, its REAL server pool and REAL thread sessions against real
//! server processes: the scripted mock peer of `testing/peer.rs`, spawned by the pool exactly as `opencode serve` is and stopped by its real group
//! kill. Each peer forwards the session routes to one in-process OpenCode fake (`MOCK_UPSTREAM`): it records every request with the server it
//! reached, answers the routes a session uses, and holds the SSE stream the test pushes verbatim-shaped frames into, so no `opencode`, no account
//! and no network.
//!
//! Nothing here sleeps: every wait is on an emitted event, a recorded request, the real spawned child's close, or a completed HTTP response.
use super::project_key_test::{context, one_at_a_time};
use super::*;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::{Peer, make_peer};
use orq_adapter_opencode_4::agent_host::adapters::opencode::testing::host::{HOST_THREAD_ID, create_host_ingestion};
use orq_agent_host_boxes_1::agent_host::adapter::ForkCut;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, ModelSelection, RuntimeEventType, RuntimeMode};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use rt::Env;
use rt::abort::AbortController;
use rt::http::{IncomingMessage, Server, ServerResponse, create_server};
use rt::process::{Signal, kill};
use rt::testing::{TempDir, temp_dir};
use rt::url::Url;
use std::sync::MutexGuard;

// --- The fake OpenCode: one store behind every server, as the real data dir is ---

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    /// The server it reached.
    origin: String,
    path: String,
    directory: Option<String>,
    body: Option<Value>,
}

/// An `opencode serve` the pool started (a peer process), as it announced itself.
#[derive(Clone, Debug)]
struct PeerServer {
    url: String,
    pid: i64,
    /// The harness's `MOCK_REPORT_ENV` variables as the server process saw them.
    env: Value,
}

/// Whether the server's process is gone (the pool's kill resolves once it is reaped).
fn gone(server: &PeerServer) -> bool {
    kill(server.pid, Signal::from(0)).is_err_and(|error| error.code() == Some("ESRCH"))
}

/// A `GET` that waits: `reached` resolves when one arrived, and it is answered once `open` resolves.
#[derive(Clone)]
struct HeldRead {
    suffix: &'static str,
    reached: Deferred<()>,
    open: Deferred<()>,
}

#[derive(Default)]
struct FakeOpenCode {
    requests: RefCell<Vec<RecordedRequest>>,
    /// Every server started, in start order.
    servers: RefCell<Vec<PeerServer>>,
    held: RefCell<Option<HeldRead>>,
    sessions: RefCell<IndexMap<String, Value>>,
    stream: RefCell<Option<ServerResponse>>,
}

fn answer(response: &ServerResponse, status: i64, body: Value) {
    response.write_head(status, [("content-type", "application/json")]).unwrap();
    response.end_with(rt::json::stringify(&body));
}

impl FakeOpenCode {
    /// Hold every `GET` whose path ends in `suffix`.
    fn hold(&self, suffix: &'static str) -> HeldRead {
        let held = HeldRead { suffix, reached: Deferred::new(), open: Deferred::new() };
        self.held.replace(Some(held.clone()));
        held
    }

    async fn handle(self: Rc<Self>, request: IncomingMessage, response: ServerResponse) {
        // A peer killed mid-request leaves one that never ends.
        let Ok(text) = request.collect_text().await else { return };
        let origin = request.headers().get("x-peer-origin").unwrap_or("http://upstream.invalid").to_owned();
        let url = Url::parse_with_base(&request.url(), &origin).unwrap();
        let (method, path) = (request.method(), url.pathname().to_owned());
        if path == "/__peer/up" {
            let announced = rt::json::parse(&text).unwrap();
            self.servers.borrow_mut().push(PeerServer {
                url: announced["origin"].as_str().unwrap().to_owned(),
                pid: announced["pid"].as_i64().unwrap(),
                env: announced["env"].clone(),
            });
            return answer(&response, 200, json!({}));
        }
        let directory = url.search_params().get("directory").map(str::to_owned);
        let body = (!text.is_empty()).then(|| rt::json::parse(&text).unwrap());
        self.requests.borrow_mut().push(RecordedRequest { method: method.clone(), origin, path: path.clone(), directory: directory.clone(), body });
        let held = self.held.borrow().clone().filter(|held| method == "GET" && path.ends_with(held.suffix));
        if let Some(held) = held {
            held.reached.resolve(());
            held.open.promise().await;
        }
        match (method.as_str(), path.as_str()) {
            (_, "/event") => {
                response.write_head(200, [("content-type", "text/event-stream")]).unwrap();
                response.flush_headers();
                self.stream.replace(Some(response));
                return;
            }
            ("POST", "/session") => {
                let id = format!("ses_{}", self.sessions.borrow().len() + 1);
                let record = json!({ "id": id, "directory": directory.as_deref().unwrap_or("/repo") });
                self.sessions.borrow_mut().insert(id, record.clone());
                return answer(&response, 200, record);
            }
            (_, "/session/status") => return answer(&response, 200, json!({})),
            _ => {}
        }
        let Some(rest) = path.strip_prefix("/session/") else { return answer(&response, 404, json!({})) };
        let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
        match (method.as_str(), tail) {
            ("GET", "") => {
                let record = self.sessions.borrow().get(id).cloned();
                match record {
                    Some(record) => answer(&response, 200, record),
                    None => answer(&response, 404, json!({ "name": "NotFoundError", "data": { "message": "gone" } })),
                }
            }
            ("PATCH", "") | (_, "abort") => answer(&response, 200, json!(true)),
            (_, "prompt_async") => {
                response.set_status_code(204);
                response.end();
            }
            (_, "message" | "children") => {
                answer(&response, 200, json!([]));
            }
            _ => answer(&response, 404, json!({})),
        }
    }

    /// Push one SSE frame onto the newest event stream.
    fn push(&self, event: Value) {
        let stream = self.stream.borrow().clone();
        stream.expect("an event stream").write(format!("data: {}\n\n", rt::json::stringify(&event)));
    }

    /// One turn's frames, in the order 1.18.x emits them, ending on the parent's idle.
    fn run_turn_to_idle(&self, session_id: &str, user_message_id: &str) {
        let tokens = json!({ "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        let step = json!({ "id": "prt_step", "messageID": "msg_reply", "type": "step-finish", "reason": "stop", "tokens": tokens, "cost": 0 });
        let frames = [
            ("message.updated", json!({ "info": { "id": user_message_id, "role": "user" } })),
            ("session.status", json!({ "status": { "type": "busy" } })),
            ("message.updated", json!({ "info": { "id": "msg_reply", "role": "assistant", "parentID": user_message_id } })),
            ("message.part.updated", json!({ "part": { "id": "prt_1", "messageID": "msg_reply", "type": "text", "text": "", "time": { "start": 1 } } })),
            ("message.part.delta", json!({ "messageID": "msg_reply", "partID": "prt_1", "field": "text", "delta": "done" })),
            ("message.part.updated", json!({ "part": step })),
            ("session.status", json!({ "status": { "type": "idle" } })),
        ];
        for (kind, mut properties) in frames {
            properties["sessionID"] = session_id.into();
            self.push(json!({ "type": kind, "properties": properties }));
        }
    }

    fn requests_where(&self, wanted: impl Fn(&RecordedRequest) -> bool) -> Vec<RecordedRequest> {
        self.requests.borrow().iter().filter(|request| wanted(request)).cloned().collect()
    }

    /// The sessions created, in order.
    fn creates(&self) -> Vec<RecordedRequest> {
        self.requests_where(|request| request.method == "POST" && request.path == "/session")
    }

    /// The newest submitted prompt.
    fn last_submit(&self) -> RecordedRequest {
        self.requests_where(|request| request.path.ends_with("/prompt_async")).pop().expect("the turn was submitted")
    }

    /// The message id the newest submitted prompt carried: the user message its turn's frames name.
    fn prompt_id(&self) -> String {
        let body = self.last_submit().body.unwrap_or_default();
        body["messageID"].as_str().expect("the prompt carried a minted message id").to_owned()
    }
}

// --- Harness ---

/// A wait for the first event of a type at or after an index.
struct Waiter {
    kind: RuntimeEventType,
    from: usize,
    found: Deferred<RuntimeEvent>,
}

/// What the host's one consumer of the adapter's stream has taken.
#[derive(Default)]
struct Consumed {
    events: RefCell<Vec<RuntimeEvent>>,
    waiters: RefCell<Vec<Waiter>>,
}

struct Harness {
    adapter: Rc<OpenCodeAdapter>,
    fake: Rc<FakeOpenCode>,
    http: Server,
    peer: Peer,
    project: TempDir,
    abort: AbortController,
    consumed: Rc<Consumed>,
    consuming: Promise<()>,
    /// By pid: the pool's own watch on each server child it handed a session.
    exits: RefCell<IndexMap<i64, Promise<ChildExitReason>>>,
    _turn: MutexGuard<'static, ()>,
}

impl Harness {
    async fn new() -> Self {
        let _turn = one_at_a_time();
        let fake = Rc::new(FakeOpenCode::default());
        let answering = fake.clone();
        let http = create_server(move |request, response| {
            rt::spawn(answering.clone().handle(request.clone(), response.clone())).detach();
        });
        http.listen((0, "127.0.0.1")).await.unwrap();
        let upstream = format!("http://127.0.0.1:{}", http.port());
        let (peer, project, abort) = (make_peer(), temp_dir("orq-opencode-recycle-"), AbortController::new());
        let dir = peer.dir.clone();
        let env = move || {
            let path = rt::env::get("PATH").unwrap_or_default();
            let vars = [
                ("PATH", path.as_str()),
                ("HOME", &dir),
                ("TMPDIR", &dir),
                ("MOCK_VERSION", "1.18.32"),
                ("MOCK_UPSTREAM", &upstream),
                ("MOCK_REPORT_ENV", "XDG_CONFIG_HOME,SHARED_VAR,DROP_ME"),
                ("SHARED_VAR", "launcher"),
                ("DROP_ME", "launcher"),
            ];
            vars.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<Env>()
        };
        let adapter = OpenCodeAdapter::new(context(&peer.dir, &peer.bin, env, Rc::new(|_, _| {}), abort.signal()));
        let consumed = Rc::new(Consumed::default());
        let (stream, taken) = (adapter.events(), consumed.clone());
        let consuming = rt::spawn(async move {
            while let Some(event) = stream.next().await.unwrap() {
                taken.events.borrow_mut().push(event.clone());
                let at = taken.events.borrow().len() - 1;
                taken.waiters.borrow_mut().retain(|waiter| {
                    let found = waiter.kind == event.body.event_type() && at >= waiter.from;
                    if found {
                        waiter.found.resolve(event.clone());
                    }
                    !found
                });
            }
        });
        Self { adapter, fake, http, peer, project, abort, consumed, consuming, exits: RefCell::default(), _turn }
    }

    fn input(&self) -> StartSessionInput {
        let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: self.peer.dir.clone() };
        let model = ModelSelection { model: "openrouter/google/gemini-3.1-flash-lite".to_owned(), ..Default::default() };
        StartSessionInput {
            project_path: Some(self.project.path().to_owned()),
            ..StartSessionInput::new(HOST_THREAD_ID, self.project.path(), home, model, RuntimeMode::ApprovalRequired)
        }
    }

    /// The host's session start for the thread, then the catalogue refresh the start forks settled: a probe holding the server is in-flight work, and
    /// the recycle counts below are about the thread's own session.
    async fn try_start(&self, input: StartSessionInput) -> Result<ProviderSession> {
        let started = self.adapter.start_session(input).await?;
        self.watch_exits();
        self.adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(self.project.path().to_owned()), ..Default::default() }).await?;
        Ok(started)
    }

    async fn start(&self, input: StartSessionInput) -> ProviderSession {
        self.try_start(input).await.unwrap()
    }

    /// The thread's first start, once its session said it is ready.
    async fn first_start(&self) -> ProviderSession {
        let started = self.start(self.input()).await;
        self.wait_for(RuntimeEventType::SessionStateChanged, 0).await;
        started
    }

    fn watch_exits(&self) {
        let servers = self.adapter.servers.borrow();
        self.exits.borrow_mut().extend(servers.values().filter_map(|server| Some((server.pid?, server.exited.clone()))));
    }

    async fn wait_for_exit(&self, server: &PeerServer) {
        self.watch_exits();
        let exit = self.exits.borrow().get(&server.pid).cloned();
        exit.expect("the peer is a real child of this test").await;
    }

    fn event_count(&self) -> usize {
        self.consumed.events.borrow().len()
    }

    async fn wait_for(&self, kind: RuntimeEventType, from: usize) -> RuntimeEvent {
        let known = self.consumed.events.borrow().iter().skip(from).find(|event| event.body.event_type() == kind).cloned();
        if let Some(known) = known {
            return known;
        }
        let found = Deferred::new();
        let event = found.promise();
        self.consumed.waiters.borrow_mut().push(Waiter { kind, from, found });
        event.await
    }

    fn has_exited_event(&self) -> bool {
        self.consumed.events.borrow().iter().any(|event| event.as_session_exited().is_some())
    }

    async fn recycle(&self, pool_key: Option<&str>) -> (i64, i64) {
        let RecycleIdleServersResult { recycled, deferred } = self.adapter.recycle_idle_servers(pool_key).await.unwrap();
        (recycled, deferred)
    }

    fn server(&self, index: usize) -> PeerServer {
        self.fake.servers.borrow()[index].clone()
    }

    fn server_count(&self) -> usize {
        self.fake.servers.borrow().len()
    }

    async fn try_turn(&self, thread_id: &str) -> Result<SendTurnResult> {
        let input = SendTurnInput {
            thread_id: thread_id.to_owned(),
            input: "hi".to_owned(),
            attachments: vec![],
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        };
        self.adapter.send_turn(input).await
    }

    /// Send a turn; answers the path it was submitted on.
    async fn send_turn(&self) -> String {
        let before = self.fake.requests.borrow().len();
        self.try_turn(HOST_THREAD_ID).await.unwrap();
        let requests = self.fake.requests.borrow();
        requests[before..].iter().find(|request| request.path.ends_with("/prompt_async")).expect("the turn was submitted").path.clone()
    }

    fn session_id(&self) -> String {
        let events = self.consumed.events.borrow();
        events.iter().find_map(|event| Some(event.as_thread_started()?.payload.provider_thread_id.clone())).expect("a started thread")
    }

    async fn dispose(self) {
        self.adapter.stop_all().await.unwrap();
        self.abort.abort();
        self.consuming.await;
        self.http.close_all_connections();
        self.http.close().await.unwrap();
        self.peer.cleanup();
    }
}

fn cursor_session(session: &ProviderSession) -> String {
    session.resume_cursor.as_ref().unwrap()["sessionId"].as_str().unwrap().to_owned()
}

fn pool(key: &str, env: &[(&str, &str)], unset_env: &[&str]) -> Option<OpenCodeServerPoolSpec> {
    Some(OpenCodeServerPoolSpec {
        key: key.to_owned(),
        env: Some(env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()),
        unset_env: Some(unset_env.iter().map(|name| (*name).to_owned()).collect()),
    })
}

// --- Tests ---

/// an idle project's server is stopped now, with no session.exited, and the thread's next start gets a fresh server
#[rt::test]
async fn an_idle_server_is_stopped_now_and_the_next_start_gets_a_fresh_one() {
    let h = Harness::new().await;
    let first = h.first_start().await;
    let session_id = h.session_id();

    assert_eq!(h.recycle(None).await, (1, 0));
    assert!(gone(&h.server(0)), "the idle server is gone once the route answers");
    assert!(!h.adapter.has_session(HOST_THREAD_ID));
    assert_eq!(h.adapter.list_sessions(), []);
    assert!(!h.has_exited_event(), "an idle thread is let go of silently");

    // What the host writes for the thread: nothing says it stopped.
    let ingestion = create_host_ingestion();
    let events = h.consumed.events.borrow().clone();
    ingestion.ingest(&events).await.unwrap();
    let log: Vec<Value> = ingestion.log().iter().map(rt::json::to_value).collect();
    let stopped = log.iter().filter(|event| event["type"] == "thread.session-set" && event["payload"]["session"]["status"] == "stopped");
    assert_eq!(stopped.count(), 0, "no spurious stopped row");
    let fold = rt::json::to_value(&ingestion.fold().head);
    assert_eq!(fold["session"]["status"], "ready");

    // The host's `ensure_session` on the next turn: a start from the binding's cursor.
    let from = h.event_count();
    h.start(StartSessionInput { resume_cursor: first.resume_cursor, ..h.input() }).await;
    assert_eq!(h.server_count(), 2, "a fresh server: the one that reads the new config");
    let suffix = format!("/session/{session_id}");
    let resumed = h.fake.requests_where(|request| request.method == "GET" && request.path.ends_with(&suffix));
    assert!(!resumed.is_empty(), "the same upstream session is resumed");
    let resumed = h.wait_for(RuntimeEventType::SessionStarted, from).await;
    assert!(resumed.as_session_started().unwrap().payload.resume.is_some());
    assert_eq!(h.send_turn().await, format!("/session/{session_id}/prompt_async"));
    assert_eq!(h.fake.last_submit().origin, h.server(1).url, "the turn runs on the new server");
    assert!(!gone(&h.server(1)));
    h.dispose().await;
}

/// a busy server is deferred, recycled once when its turn ends, and not again on later idles
#[rt::test]
async fn a_busy_server_is_deferred_and_recycled_once() {
    let h = Harness::new().await;
    let first = h.first_start().await;
    let session_id = h.session_id();
    h.send_turn().await;

    assert_eq!(h.recycle(None).await, (0, 1));
    assert!(!gone(&h.server(0)), "a running turn is never disturbed");
    assert!(h.adapter.has_session(HOST_THREAD_ID));
    // Asked again while still busy: still one server, still deferred.
    assert_eq!(h.recycle(None).await, (0, 1));

    // The turn ends; the deferred recycle goes once the host has its events.
    let turn_start = h.event_count();
    h.fake.run_turn_to_idle(&session_id, &h.fake.prompt_id());
    let completed = h.wait_for(RuntimeEventType::TurnCompleted, turn_start).await;
    assert_eq!(rt::json::to_value(&completed)["payload"]["state"], "completed");
    h.wait_for_exit(&h.server(0)).await;
    assert!(gone(&h.server(0)), "recycled once idle");
    assert!(!h.adapter.has_session(HOST_THREAD_ID));
    assert!(!h.has_exited_event());

    // A consumed config-change mark must not recycle a later server at its next idle.
    h.start(StartSessionInput { resume_cursor: first.resume_cursor, ..h.input() }).await;
    h.send_turn().await;
    let again = h.event_count();
    h.fake.run_turn_to_idle(&session_id, &h.fake.prompt_id());
    h.wait_for(RuntimeEventType::TurnCompleted, again).await;
    // Observe the peer without holding adapter work that would defer an idle recycle.
    let health = rt::fetch(format!("{}/global/health", h.server(1).url), rt::fetch::RequestInit::default()).await.unwrap();
    health.text().await.unwrap();
    assert_eq!(h.server_count(), 2);
    assert!(!gone(&h.server(1)), "the mark was spent on the first idle");
    assert!(h.adapter.has_session(HOST_THREAD_ID));
    h.dispose().await;
}

/// a turn that reaches a recycled thread before its restart brings the session back itself
#[rt::test]
async fn a_turn_on_a_recycled_thread_brings_its_session_back() {
    let h = Harness::new().await;
    h.first_start().await;
    let session_id = h.session_id();
    assert_eq!(h.recycle(None).await, (1, 0));

    assert_eq!(h.send_turn().await, format!("/session/{session_id}/prompt_async"), "the same upstream session");
    assert_eq!(h.server_count(), 2);
    assert!(h.adapter.has_session(HOST_THREAD_ID));
    h.dispose().await;
}

/// nothing running means nothing recycled; a user's session stop after a recycle forgets the thread
#[rt::test]
async fn nothing_running_means_nothing_recycled_and_a_stop_forgets_the_thread() {
    let h = Harness::new().await;
    assert_eq!(h.recycle(None).await, (0, 0));
    h.first_start().await;
    assert_eq!(h.recycle(None).await, (1, 0));
    h.adapter.stop_session(HOST_THREAD_ID, StopSessionOptions::default()).await.unwrap();
    let refused = h.try_turn(HOST_THREAD_ID).await.unwrap_err();
    assert!(refused.message().contains("no live session"), "{refused:?}");
    assert_eq!(h.server_count(), 1, "a stopped thread is not brought back by the backstop");
    h.dispose().await;
}

/// history reads and rewind on a recycled idle thread bring its session back (the host calls them without ensureSession)
#[rt::test]
async fn history_reads_and_rewind_bring_a_recycled_session_back() {
    let h = Harness::new().await;
    h.first_start().await;
    let session_id = h.session_id();
    assert_eq!(h.recycle(None).await, (1, 0));
    assert!(!h.adapter.has_session(HOST_THREAD_ID));

    let snapshot = h.adapter.read_thread(HOST_THREAD_ID).await.unwrap();
    assert!(snapshot.turns.is_empty());
    assert!(h.adapter.has_session(HOST_THREAD_ID), "the read brought the session back");
    assert_eq!(h.server_count(), 2, "on a fresh server");
    let (origin, path) = (h.server(1).url, format!("/session/{session_id}/message"));
    let reads = h.fake.requests_where(|request| request.origin == origin && request.path == path);
    assert!(!reads.is_empty(), "the same upstream session is read");

    assert_eq!(h.recycle(None).await, (1, 0));
    let target = RollbackTarget {
        first_removed_turn_id: "msg_unknown".to_owned(),
        dropped_turn_ids: vec!["msg_unknown".to_owned()],
        retained_turn_ids: vec![],
    };
    let refused = h.adapter.rollback_thread(HOST_THREAD_ID, 1, target).await.unwrap_err();
    assert!(
        refused.message().contains("the turn to rewind to is no longer in this session"),
        "a rewind reaches the session instead of failing for a missing one: {refused:?}"
    );
    assert_eq!(h.server_count(), 3);
    h.dispose().await;
}

/// a recycle never stops the server under a history read; it goes once the read ends
#[rt::test]
async fn a_recycle_never_stops_the_server_under_a_history_read() {
    let h = Harness::new().await;
    h.first_start().await;
    let read = h.fake.hold("/message");
    let reading = h.adapter.read_thread(HOST_THREAD_ID);
    read.reached.promise().await;

    assert_eq!(h.recycle(None).await, (0, 1));
    assert!(!gone(&h.server(0)), "the read's server stays up");
    read.open.resolve(());
    assert!(reading.await.is_ok());
    h.wait_for_exit(&h.server(0)).await;
    assert!(gone(&h.server(0)), "recycled once the read ended");
    assert!(!h.has_exited_event());
    h.dispose().await;
}

/// a recycle waits while an ask's session is still being traced; it goes once the trace ends
#[rt::test]
async fn a_recycle_waits_while_an_asks_session_is_traced() {
    let h = Harness::new().await;
    h.first_start().await;
    let trace = h.fake.hold("/session/ses_unlinked");
    let ask = json!({ "id": "per_1", "sessionID": "ses_unlinked", "permission": "bash", "patterns": ["echo hi"] });
    h.fake.push(json!({ "type": "permission.asked", "properties": ask }));
    trace.reached.promise().await;

    assert_eq!(h.recycle(None).await, (0, 1));
    assert!(h.adapter.has_session(HOST_THREAD_ID), "the ask may still become this thread's card");
    // The session is nobody's: the trace ends without an event.
    trace.open.resolve(());
    h.wait_for_exit(&h.server(0)).await;
    assert!(!h.adapter.has_session(HOST_THREAD_ID));
    h.dispose().await;
}

/// threads share a resolved project server, falling back to cwd for malformed legacy project keys
///
/// Project identity belongs to the adapter; a thread's directory remains its own. TS also hands a number and `null` over as a project path; here a
/// start input's is an `Option<String>`, so those two are the `None` they are read as.
#[rt::test]
async fn threads_share_a_resolved_project_server() {
    let h = Harness::new().await;
    let first = h.start(StartSessionInput { project_path: None, ..h.input() }).await;
    let project = first.cwd.expect("the session's cwd");
    let nested = rt::path::join(&[&project, "nested"]);
    fs::mkdir(&nested, Default::default()).await.unwrap();
    let on = |thread_id: &str, project_path: Option<&str>, cwd: &str| StartSessionInput {
        thread_id: thread_id.to_owned(),
        project_path: project_path.map(str::to_owned),
        cwd: cwd.to_owned(),
        ..h.input()
    };
    h.start(on("nested", Some(&format!("{project}/unused/..")), &nested)).await;
    for (index, project_path) in [Some(""), Some("   "), None, None].into_iter().enumerate() {
        h.start(on(&format!("legacy-{index}"), project_path, &project)).await;
    }
    h.start(on("relative", None, &rt::path::relative(&rt::process::cwd().unwrap(), &project))).await;
    let creates = h.fake.creates();
    assert_eq!(creates.len(), 7);
    let origins: IndexSet<&str> = creates.iter().map(|request| request.origin.as_str()).collect();
    assert_eq!(origins, IndexSet::from([h.server(0).url.as_str()]));
    let directories: Vec<&str> = creates.iter().filter_map(|request| request.directory.as_deref()).collect();
    assert_eq!(directories, [&project, &nested, &project, &project, &project, &project, &project]);
    h.dispose().await;
}

/// a keyed thread's own catalog is its server's, never the global server's (Agent Profiles composer)
#[rt::test]
async fn a_keyed_threads_catalog_is_its_servers() {
    let h = Harness::new().await;
    assert_eq!(h.adapter.session_catalog(HOST_THREAD_ID).await.unwrap(), None, "no session");
    h.first_start().await;
    let from = h.event_count();
    let commands = json!([{ "name": "profile-cmd", "description": "The profile's", "hints": ["<x>"] }]).to_string();
    let skills = json!([{ "name": "profile-skill", "description": "Mine", "location": "/profiles/a/skills/s/SKILL.md" }]).to_string();
    h.start(StartSessionInput {
        thread_id: "keyed".to_owned(),
        server_pool: pool("profile-a", &[("MOCK_COMMANDS", &commands), ("MOCK_SKILLS", &skills)], &[]),
        ..h.input()
    })
    .await;
    h.wait_for(RuntimeEventType::SessionStateChanged, from).await;
    let keyed = h.adapter.session_catalog("keyed").await.unwrap();
    assert_eq!(
        rt::json::to_value(&keyed),
        json!({
            "slashCommands": [
                { "name": "compact", "description": "Compact this conversation's context" },
                { "name": "profile-cmd", "description": "The profile's", "input": { "hint": "<x>" } }
            ],
            "skills": [
                { "name": "profile-skill", "path": "/profiles/a/skills/s/SKILL.md", "enabled": true, "description": "Mine", "shortDescription": "Mine" }
            ]
        })
    );
    // The global thread reads the global server's catalogue.
    let global = h.adapter.session_catalog(HOST_THREAD_ID).await.unwrap().unwrap();
    let commands: Vec<&str> = global.slash_commands.iter().map(|command| command.name.as_str()).collect();
    assert_eq!(commands, ["compact", "init"]);
    let skills: Vec<&str> = global.skills.iter().map(|skill| skill.name.as_str()).collect();
    assert_eq!(skills, ["review"]);
    h.dispose().await;
}

/// a keyed thread runs on its own server of the project with its env, and a keyed recycle leaves the global server alone
#[rt::test]
async fn a_keyed_thread_runs_on_its_own_server() {
    let h = Harness::new().await;
    h.first_start().await;
    let keyed_input = StartSessionInput {
        thread_id: "keyed".to_owned(),
        server_pool: pool("profile-a", &[("XDG_CONFIG_HOME", "/profiles/a/xdg"), ("SHARED_VAR", "profile")], &["DROP_ME"]),
        ..h.input()
    };
    let from = h.event_count();
    let keyed = h.start(keyed_input.clone()).await;
    h.wait_for(RuntimeEventType::SessionStateChanged, from).await;

    assert_eq!(h.server_count(), 2, "one global and one keyed server for the same project");
    let sharing = |value: &str| h.fake.servers.borrow().iter().find(|server| server.env["SHARED_VAR"] == value).cloned().unwrap();
    let (global_server, keyed_server) = (sharing("launcher"), sharing("profile"));
    assert_eq!(global_server.env, json!({ "XDG_CONFIG_HOME": null, "SHARED_VAR": "launcher", "DROP_ME": "launcher" }));
    assert_eq!(keyed_server.env, json!({ "XDG_CONFIG_HOME": "/profiles/a/xdg", "SHARED_VAR": "profile", "DROP_ME": null }));

    // Each thread's session, its event stream and its turn are on its OWN server.
    let creates: Vec<String> = h.fake.creates().into_iter().map(|request| request.origin).collect();
    assert_eq!(creates, [global_server.url.clone(), keyed_server.url.clone()]);
    let streams: IndexSet<String> = h.fake.requests_where(|request| request.path == "/event").into_iter().map(|request| request.origin).collect();
    assert_eq!(streams, IndexSet::from([global_server.url.clone(), keyed_server.url.clone()]));
    let keyed_session_id = cursor_session(&keyed);
    let turn_start = h.event_count();
    h.try_turn("keyed").await.unwrap();
    let submit = h.fake.last_submit();
    assert_eq!(submit.origin, keyed_server.url);
    assert_eq!(submit.path, format!("/session/{keyed_session_id}/prompt_async"));
    h.fake.run_turn_to_idle(&keyed_session_id, &h.fake.prompt_id());
    let completed = h.wait_for(RuntimeEventType::TurnCompleted, turn_start).await;
    assert_eq!(completed.thread_id, "keyed");

    // A recycle narrowed to the key stops only that key's server.
    assert_eq!(h.recycle(Some("profile-a")).await, (1, 0));
    assert!(gone(&keyed_server));
    assert!(!gone(&global_server), "the project's global server kept running");
    assert!(h.adapter.has_session(HOST_THREAD_ID));
    assert!(!h.adapter.has_session("keyed"));

    // The keyed thread's next start: a fresh server of ITS key, same env, same upstream session.
    h.start(StartSessionInput { resume_cursor: keyed.resume_cursor, ..keyed_input }).await;
    assert_eq!(h.server_count(), 3);
    assert_eq!(h.server(2).env, keyed_server.env);
    let path = format!("/session/{keyed_session_id}");
    let resumed = h.fake.requests_where(|request| request.method == "GET" && request.path == path);
    assert_eq!(resumed.last().unwrap().origin, h.server(2).url);
    h.dispose().await;
}

/// a profile switch moves the thread to the new key's server on the same upstream session; a superseded version's server is left idle
#[rt::test]
async fn a_profile_switch_moves_the_thread_to_the_new_keys_server() {
    let h = Harness::new().await;
    let spec = |version: &str| {
        pool(&format!("profile:p1:{version}"), &[("XDG_CONFIG_HOME", &format!("/prepared/{version}/xdg")), ("SHARED_VAR", "profile")], &[])
    };
    let server_of = |xdg: Value| {
        let found = h.fake.servers.borrow().iter().find(|server| server.env["XDG_CONFIG_HOME"] == xdg).cloned();
        found.unwrap_or_else(|| panic!("a server with XDG_CONFIG_HOME={xdg}"))
    };
    let first = h.first_start().await;
    let path = format!("/session/{}", cursor_session(&first));
    let resumed_on = |url: &str| !h.fake.requests_where(|request| request.method == "GET" && request.path == path && request.origin == url).is_empty();

    // Global → profile version 1 (the host restarts the session with the switched launch config).
    h.start(StartSessionInput { server_pool: spec("v-1"), resume_cursor: first.resume_cursor.clone(), ..h.input() }).await;
    let v1 = server_of(json!("/prepared/v-1/xdg"));
    assert!(resumed_on(&v1.url), "the same upstream session resumed on the profile's server");
    // Nobody holds the project's global server any more: it is idle, so a recycle stops it now.
    assert_eq!(h.recycle(Some("global")).await, (1, 0));
    assert!(gone(&server_of(Value::Null)));
    assert!(h.adapter.has_session(HOST_THREAD_ID), "the thread is on the profile's server");

    // An edited profile is a new version, so a new key: the next start moves again, and the old version's server is idle (its idle close or a recycle
    // stops it).
    h.start(StartSessionInput { server_pool: spec("v-2"), resume_cursor: first.resume_cursor, ..h.input() }).await;
    let v2 = server_of(json!("/prepared/v-2/xdg"));
    assert!(resumed_on(&v2.url));
    assert_eq!(h.recycle(Some("profile:p1:v-1")).await, (1, 0));
    assert!(gone(&v1));
    assert!(!gone(&v2));
    assert!(h.adapter.has_session(HOST_THREAD_ID));
    h.dispose().await;
}

/// a profile thread runs only on its prepared version's keyed server: a start or fork without that key is refused
#[rt::test]
async fn a_profile_thread_runs_only_on_its_prepared_versions_server() {
    let h = Harness::new().await;
    let prepared = temp_dir("orq-oc-profile-");
    let prepared_dir = prepared.path().to_owned();
    let profile = HostThreadProfile { profile_id: "p1".to_owned(), revision: "2".to_owned(), prepared_dir: prepared_dir.clone() };
    let manifest = PreparedManifestFor {
        profile_id: "p1".to_owned(),
        revision: "2".to_owned(),
        account_key: "shared".to_owned(),
        prepared_at: "2026-10-18T00:00:00.000Z".to_owned(),
        fingerprint: None,
        agent_section: OpenCodePreparedSection {
            config_dir: "opencode".to_owned(),
            xdg_config_home: "xdg".to_owned(),
            real_config_home: "/home/u/.config".to_owned(),
            ..Default::default()
        },
        extra: Map::new(),
    };
    write_prepared_manifest(&prepared_dir, &manifest.into()).await.unwrap();
    let on = |profile: &HostThreadProfile, key: Option<&str>| StartSessionInput {
        thread_id: "p".to_owned(),
        profile: Some(profile.clone()),
        server_pool: key.map(|key| OpenCodeServerPoolSpec { key: key.to_owned(), ..Default::default() }),
        ..h.input()
    };
    let own_key = opencode_profile_pool_key("p1", &prepared_dir);
    let older = HostThreadProfile { revision: "1".to_owned(), ..profile.clone() };
    let refused = |error: Error| error.is::<ProfileLaunchError>() && error.message().contains("Agent Profile");
    // No pool (the account's global server), and another version's key: never started. A manifest that does not load fails as well, whatever the key.
    for input in [on(&profile, None), on(&profile, Some("profile:p1:v-other")), on(&older, Some(&own_key))] {
        assert!(refused(h.try_start(input).await.unwrap_err()));
    }
    assert_eq!(h.server_count(), 0, "no server was started for a refused profile thread");
    let fork = ForkConversationInput {
        source_thread_id: HOST_THREAD_ID.to_owned(),
        source_resume_cursor: json!({ "sessionId": "ses_parent" }),
        thread_id: "child".to_owned(),
        project_path: "/work/project".to_owned(),
        cwd: "/work/project".to_owned(),
        home: h.input().home,
        server_pool: None,
        profile: Some(profile.clone()),
        box_: None,
        cut: ForkCut { retained_turn_ids: vec!["t1".to_owned()], first_removed_turn_id: None },
    };
    assert!(refused(h.adapter.fork_conversation(fork).await.unwrap_err()));
    assert_eq!(h.server_count(), 0);

    let from = h.event_count();
    h.start(on(&profile, Some(&own_key))).await;
    h.wait_for(RuntimeEventType::SessionStateChanged, from).await;
    assert!(h.server_count() > 0, "started on its own keyed server");
    h.dispose().await;
}
