//! Port of apps/daemon/src/agent-host/adapters/opencode/session.test.ts
//!
//! Lifecycle tests for the OpenCode thread session, against an **injected transport** (spec §9): a fake `fetch` that answers the real routes and an
//! SSE stream the test pushes verbatim frames into. The adapter's own code (the three completion machines, the settle-before-interrupt ordering, the
//! fork-based rollback, the native-command dispatch) is what runs.
//!
//! Every assertion waits on an emitted event or on a recorded request; the clock is paused, so a backoff passes as soon as nothing else can run.
use super::*;
use rt::date::Date;
use rt::events::Emitter;
use rt::fetch::{BodyInit, Controller, ReadableStream, RequestInit, Response, ResponseInit, UnderlyingSource, fetch_fn};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock, IdGen, LogDetail};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClientOptions;

// --- The fake server ---

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    body: Option<Value>,
}

type Override = Rc<dyn Fn() -> LocalBoxFuture<'static, Response>>;

#[derive(Default)]
struct FakeOpenCode {
    requests: RefCell<Vec<RecordedRequest>>,
    sessions: RefCell<IndexMap<String, Value>>,
    status_map: RefCell<Value>,
    messages: RefCell<Vec<Value>>,
    fork_messages: RefCell<Vec<Value>>,
    /// When set, `POST /session/{id}/fork` forks like the real server (fixtures README observations 17 and 10): the new session holds the source's
    /// messages BEFORE `messageID`, in order, every id re-minted, into `session_messages`, which `GET …/message` reads before the two lists above.
    faithful_forks: Cell<bool>,
    session_messages: RefCell<IndexMap<String, Vec<Value>>>,
    children: RefCell<Vec<Value>>,
    commands: RefCell<Vec<Value>>,
    permissions_open: RefCell<Vec<Value>>,
    questions_open: RefCell<Vec<Value>>,
    /// Keyed by `METHOD path`, each used once; one may hold its answer back.
    overrides: RefCell<IndexMap<String, Override>>,
    controller: RefCell<Option<Controller>>,
    streams: Cell<usize>,
    /// Said on every request and every stream.
    moved: Emitter<()>,
    next_session: Cell<usize>,
}

fn answer(body: Value, status: u16) -> Response {
    let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    Response::new(rt::json::stringify(&body), ResponseInit { status, headers: headers.into(), ..Default::default() }).unwrap()
}

impl FakeOpenCode {
    async fn fetch(self: Rc<Self>, url: String, init: RequestInit) -> Result<Response> {
        let url = rt::url::Url::parse(&url)?;
        let path = url.pathname().to_owned();
        let method = init.method.clone().unwrap_or_else(|| "GET".to_owned());
        let body = if init.body.is_none() { None } else { Some(init.body.json()?) };
        self.requests.borrow_mut().push(RecordedRequest { method: method.clone(), path: path.clone(), body: body.clone() });
        self.moved.emit(&());
        let handler = self.overrides.borrow_mut().shift_remove(&format!("{method} {path}"));
        if let Some(handler) = handler {
            return Ok(handler().await);
        }
        Ok(match (method.as_str(), path.as_str()) {
            (_, "/event") => {
                let (stream, controller) = ReadableStream::with_controller(UnderlyingSource::new());
                // As a real `fetch`: an abort ends the body.
                if let Some(signal) = &init.signal {
                    let body = controller.clone();
                    signal.on_abort(move |reason| body.error(reason.clone()));
                }
                self.controller.replace(Some(controller));
                self.streams.set(self.streams.get() + 1);
                self.moved.emit(&());
                Response::new(BodyInit::from(stream), ResponseInit { status: 200, ..Default::default() }).unwrap()
            }
            ("POST", "/session") => {
                let id = self.mint("ses_created");
                let record = json!({ "id": id, "directory": url.search_params().get("directory").unwrap_or("/repo") });
                self.sessions.borrow_mut().insert(id, record.clone());
                answer(record, 200)
            }
            (_, "/session/status") => answer(Some(self.status_map.borrow().clone()).filter(|map| !map.is_null()).unwrap_or_else(|| json!({})), 200),
            (_, "/command") => answer(self.commands.borrow().clone().into(), 200),
            (_, "/permission") => answer(self.permissions_open.borrow().clone().into(), 200),
            (_, "/question") => answer(self.questions_open.borrow().clone().into(), 200),
            _ if path.starts_with("/permission/") || path.starts_with("/question/") => answer(json!(true), 200),
            _ => match path.strip_prefix("/session/") {
                Some(rest) => {
                    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
                    self.of_session(&method, id, tail, body)
                }
                None => answer(json!({}), 404),
            },
        })
    }

    fn mint(&self, prefix: &str) -> String {
        self.next_session.set(self.next_session.get() + 1);
        format!("{prefix}_{}", self.next_session.get())
    }

    fn of_session(&self, method: &str, id: &str, tail: &str, body: Option<Value>) -> Response {
        let gone = |message: String| answer(json!({ "name": "NotFoundError", "data": { "message": message } }), 404);
        match (method, tail) {
            ("GET", "") => match self.sessions.borrow().get(id) {
                Some(record) => answer(record.clone(), 200),
                None => gone(format!("Session not found: {id}")),
            },
            ("PATCH", "") | (_, "abort" | "summarize") => answer(json!(true), 200),
            (_, "prompt_async") => Response::new((), ResponseInit { status: 204, ..Default::default() }).unwrap(),
            (_, "command") => answer(json!({ "info": { "id": "msg_assistant", "role": "assistant" }, "parts": [] }), 200),
            (_, "children") => answer(self.children.borrow().clone().into(), 200),
            (_, "message") => answer(self.messages_of(id).into(), 200),
            (_, "fork") => {
                let fork_id = self.mint("ses_fork");
                let record = json!({ "id": fork_id, "directory": "/repo" });
                self.sessions.borrow_mut().insert(fork_id.clone(), record.clone());
                if self.faithful_forks.get() {
                    let source = self.messages_of(id);
                    let named = body.as_ref().and_then(|body| get_str(body, &["messageID"]));
                    let cut = source.iter().position(|entry| get_str(entry, &["info", "id"]) == named).unwrap_or(source.len());
                    let kept = source.into_iter().take(cut).enumerate().map(|(index, mut entry)| {
                        entry["info"]["id"] = format!("{fork_id}-msg-{}", index + 1).into();
                        entry
                    });
                    let kept: Vec<Value> = kept.collect();
                    self.session_messages.borrow_mut().insert(fork_id, kept);
                }
                answer(record, 200)
            }
            _ => match tail.strip_prefix("message/") {
                Some(message_id) => {
                    let messages = self.messages.borrow();
                    let found = messages.iter().find(|entry| get_str(entry, &["info", "id"]) == Some(message_id));
                    found.map_or_else(|| gone("gone".to_owned()), |found| answer(found.clone(), 200))
                }
                None => answer(json!({}), 404),
            },
        }
    }

    fn messages_of(&self, session_id: &str) -> Vec<Value> {
        let own = self.session_messages.borrow().get(session_id).cloned();
        own.unwrap_or_else(|| if session_id.starts_with("ses_fork") { self.fork_messages.borrow().clone() } else { self.messages.borrow().clone() })
    }

    /// Push one verbatim SSE frame onto the stream.
    fn push(&self, event: Value) {
        let controller = self.controller.borrow().clone();
        controller.unwrap().enqueue(format!("data: {}\n\n", rt::json::stringify(&event))).unwrap();
    }

    fn status(&self, session_id: &str, status: &str) {
        self.push(json!({ "type": "session.status", "properties": { "sessionID": session_id, "status": { "type": status } } }));
    }

    /// End the current event stream, as a dropped connection does: the session reconnects.
    fn end_stream(&self) {
        let controller = self.controller.borrow().clone();
        controller.unwrap().close().unwrap();
    }

    fn sent(&self, method: &str, suffix: &str) -> Vec<RecordedRequest> {
        self.requests.borrow().iter().filter(|request| request.method == method && request.path.ends_with(suffix)).cloned().collect()
    }

    fn find(&self, method: &str, suffix: &str) -> Option<RecordedRequest> {
        self.sent(method, suffix).into_iter().next()
    }

    fn index_of(&self, method: &str, suffix: &str) -> Option<usize> {
        self.requests.borrow().iter().position(|request| request.method == method && request.path.ends_with(suffix))
    }

    fn body_of(&self, method: &str, suffix: &str) -> Value {
        self.find(method, suffix).and_then(|request| request.body).unwrap_or_else(|| panic!("expected {method} …{suffix} with a body"))
    }

    fn override_once(&self, key: String, handler: impl Fn() -> LocalBoxFuture<'static, Response> + 'static) {
        self.overrides.borrow_mut().insert(key, Rc::new(handler));
    }
}

// --- Harness ---

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}
struct Still;
impl Clock for Still {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        "2026-09-21T00:00:00.000Z".to_owned()
    }
}
#[derive(Default)]
struct Counted(Cell<usize>);
impl Counted {
    fn next(&self, prefix: &str) -> String {
        self.0.set(self.0.get() + 1);
        format!("{prefix}-{}", self.0.get())
    }
}
impl IdGen for Counted {
    fn event_id(&self) -> String {
        self.next("evt")
    }
    fn message_id(&self, prefix: &str) -> String {
        self.next(prefix)
    }
    fn uuid(&self) -> String {
        self.next("uuid")
    }
}

struct Harness {
    fake: Rc<FakeOpenCode>,
    /// As they are written.
    events: Rc<RefCell<Vec<Value>>>,
    server: Rc<OpenCodeServerHandle>,
    deps: OpenCodeThreadSessionDeps,
    exit: Deferred<orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason>,
    released: Rc<Cell<usize>>,
    closed: Rc<Cell<usize>>,
}

/// Waits until `ready` answers, looking again on every event and request; ten virtual minutes of nothing fail the test.
async fn until<T>(harness: &Harness, what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let found = async {
        loop {
            let moved = Deferred::new();
            let wake = moved.clone();
            let off = harness.fake.moved.on(move |()| {
                wake.resolve(());
            });
            if let Some(found) = ready() {
                off.off();
                return found;
            }
            moved.promise().await;
            off.off();
        }
    };
    let found = rt::time::timeout(600_000, found).await;
    found.unwrap_or_else(|| panic!("no {what} came; events: {:#?}", harness.types()))
}

impl Harness {
    fn new() -> Self {
        let fake = Rc::new(FakeOpenCode::default());
        let events: Rc<RefCell<Vec<Value>>> = Rc::default();
        let (seen, moved) = (events.clone(), fake.clone());
        let emit = Rc::new(move |event: RuntimeEvent| {
            seen.borrow_mut().push(rt::json::to_value(&event));
            moved.moved.emit(&());
        });
        let ctx = AdapterContext {
            logger: Rc::new(Quiet),
            clock: Rc::new(Still),
            ids: Rc::new(Counted::default()),
            resolve_attachment_path: Rc::new(|_, id| {
                let path = format!("/attachments/{id}");
                Box::pin(async move { if path.ends_with("gone") { Err(Error::new("agent-chat: attachment not found (removed or expired)")) } else { Ok(path) } })
            }),
            attachments_dir: Rc::new(|_| "/attachments".to_owned()),
            store_attachment: None,
            log_raw_frame: Rc::new(|_, _| {}),
            build_env: Rc::new(|_| Ok(Default::default())),
            resolve_bin: Rc::new(|_| Box::pin(async { Ok(Some("/usr/bin/opencode".to_owned())) })),
            session_path: Rc::new(|| "/usr/bin".to_owned()),
            tmp_dir: Rc::new(|| "/tmp".to_owned()),
            leftover_work_path: None,
            signal: AbortController::new().signal(),
            session_tools: None,
            boxes: None,
            idle_compaction_mode: None,
            auto_compact_limits: None,
        };
        let (exit, released, closed) = (Deferred::new(), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (transport, dropped, told) = (fake.clone(), released.clone(), closed.clone());
        let server = Rc::new(OpenCodeServerHandle {
            url: "http://127.0.0.1:1".to_owned(),
            version: "1.18.5".to_owned(),
            project_dir: "/repo".to_owned(),
            pool_key: "global".to_owned(),
            pid: Some(1234),
            context_maximums: Rc::default(),
            client: Rc::new(move |directory, _| {
                let fake = transport.clone();
                OpenCodeClient::new(OpenCodeClientOptions {
                    base_url: "http://127.0.0.1:1".to_owned(),
                    directory: directory.to_owned(),
                    fetch_impl: Some(fetch_fn(move |url, init| fake.clone().fetch(url, init))),
                    ..Default::default()
                })
            }),
            exited: exit.promise(),
            has_exited: Rc::new(|| false),
            release: Rc::new(move || dropped.set(dropped.get() + 1)),
        });
        let deps = OpenCodeThreadSessionDeps { ctx, emit, on_closed: Rc::new(move |_| told.set(told.get() + 1)) };
        Self { fake, events, server, deps, exit, released, closed }
    }

    fn input(&self) -> StartOpenCodeSessionInput {
        let model = ModelSelection { model: "openrouter/google/gemini-2.5-flash-lite".to_owned(), ..Default::default() };
        StartOpenCodeSessionInput::new("thread-1", "/repo", model, RuntimeMode::ApprovalRequired, self.server.clone())
    }

    async fn start(&self) -> Rc<OpenCodeThreadSession> {
        self.start_with(self.input()).await.unwrap()
    }

    async fn start_with(&self, input: StartOpenCodeSessionInput) -> Result<Rc<OpenCodeThreadSession>> {
        OpenCodeThreadSession::start(self.deps.clone(), input).await
    }

    async fn resume(&self, cursor: Value) -> Result<Rc<OpenCodeThreadSession>> {
        self.start_with(StartOpenCodeSessionInput { resume_cursor: Some(cursor), ..self.input() }).await
    }

    fn types(&self) -> Vec<String> {
        self.events.borrow().iter().map(|event| get_str(event, &["type"]).unwrap().to_owned()).collect()
    }

    fn of_type(&self, kind: &str) -> Vec<Value> {
        self.events.borrow().iter().filter(|event| event["type"] == kind).cloned().collect()
    }

    async fn wait_for(&self, kind: &str) -> Value {
        until(self, kind, || self.of_type(kind).into_iter().next()).await
    }

    async fn wait_for_where(&self, kind: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        until(self, kind, || self.of_type(kind).into_iter().find(|event| predicate(event))).await
    }

    fn last_of(&self, kind: &str) -> usize {
        self.types().iter().rposition(|other| other == kind).unwrap()
    }

    /// Settles once every frame pushed before it was handled: the stream is one ordered queue.
    async fn drained_with(&self, session_id: &str, title: &str) {
        self.fake.push(json!({ "type": "session.updated", "properties": { "sessionID": session_id, "info": { "id": session_id, "title": title } } }));
        self.wait_for_where("thread.metadata.updated", |event| event["payload"]["name"] == title).await;
    }
}

fn turn(input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: "thread-1".to_owned(),
        input: input.to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}

/// Drive the frames a normal turn produces, in the order 1.18.5 emits them.
fn drive_turn(fake: &FakeOpenCode, session_id: &str, user_message_id: &str) {
    let push = |kind: &str, mut properties: Value| {
        properties["sessionID"] = session_id.into();
        fake.push(json!({ "type": kind, "properties": properties }));
    };
    push("message.updated", json!({ "info": { "id": user_message_id, "role": "user" } }));
    push("session.status", json!({ "status": { "type": "busy" } }));
    push("message.updated", json!({ "info": { "id": "msg_assistant", "role": "assistant", "parentID": user_message_id } }));
    let opening = json!({ "id": "prt_1", "messageID": "msg_assistant", "type": "text", "text": "", "time": { "start": 1 } });
    push("message.part.updated", json!({ "part": opening }));
    push("message.part.delta", json!({ "messageID": "msg_assistant", "partID": "prt_1", "field": "text", "delta": "done" }));
    let tokens = json!({ "input": 100, "output": 5, "reasoning": 1, "cache": { "read": 10, "write": 2 } });
    let finish = json!({ "id": "prt_step", "messageID": "msg_assistant", "type": "step-finish", "reason": "stop", "tokens": tokens, "cost": 0.5 });
    push("message.part.updated", json!({ "part": finish }));
}

/// A subagent announcing itself in the order 1.18.5 emits it (fixture 12, lines 141-142).
fn announce_child(fake: &FakeOpenCode, parent_session_id: &str, title: &str) {
    let info = json!({ "id": "ses_child", "parentID": parent_session_id, "title": title });
    fake.push(json!({ "type": "session.created", "properties": { "sessionID": "ses_child", "info": info } }));
    let state = json!({
        "status": "running",
        "title": title,
        "input": { "subagent_type": "explore", "description": title, "prompt": title },
        "metadata": { "parentSessionId": parent_session_id, "sessionId": "ses_child" },
        "time": { "start": 1 }
    });
    let part = json!({
        "id": "prt_task", "messageID": "msg_task", "sessionID": parent_session_id, "type": "tool", "tool": "task", "callID": "call_task", "state": state
    });
    fake.push(json!({ "type": "message.part.updated", "properties": { "sessionID": parent_session_id, "part": part } }));
}

fn ask(id: &str, session_id: &str) -> Value {
    json!({ "type": "permission.asked", "properties": { "id": id, "sessionID": session_id, "permission": "bash", "patterns": ["sleep 60"] } })
}

fn rejects<T>(result: Result<T>, pattern: &str) {
    let error = result.err().unwrap_or_else(|| panic!("expected a failure: {pattern}"));
    assert!(error.message().contains(pattern), "{}", error.message());
}

// --- Start / resume ---

/// a fresh session is created WITH the ruleset in the create body
#[rt::test(paused)]
async fn fresh_session_is_created_with_the_ruleset() {
    let harness = Harness::new();
    harness.start().await;
    let body = harness.fake.body_of("POST", "/session");
    assert_eq!(body["permission"][0]["permission"], "*");
    assert_eq!(body["permission"][0]["action"], "ask");
    assert_eq!(harness.types()[..3], ["session.started", "thread.started", "session.state.changed"]);
}

/// resume in the same directory reuses the session and RE-ASSERTS the ruleset
#[rt::test(paused)]
async fn resume_in_place_reasserts_the_ruleset() {
    let harness = Harness::new();
    harness.fake.sessions.borrow_mut().insert("ses_old".to_owned(), json!({ "id": "ses_old", "directory": "/repo" }));
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_old" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session").is_none(), "must not create a session");
    assert!(harness.fake.find("PATCH", "/session/ses_old").is_some(), "a runtime-mode change must reach the reused session");
    assert_eq!(harness.of_type("session.started")[0]["payload"]["resume"], json!({ "schemaVersion": 1, "sessionId": "ses_old" }));
}

/// resume against a confirmed 404 falls through to a fresh session
#[rt::test(paused)]
async fn resume_of_a_missing_session_starts_fresh() {
    let harness = Harness::new();
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_gone" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session").is_some());
}

/// a rewind cannot replace a missing session with a fresh one
#[rt::test(paused)]
async fn rewind_never_starts_fresh() {
    let harness = Harness::new();
    let resume_cursor = Some(json!({ "schemaVersion": 1, "sessionId": "ses_gone" }));
    let started = harness.start_with(StartOpenCodeSessionInput { resume_cursor, require_resume: true, ..harness.input() }).await;
    assert!(started.is_err());
    assert!(harness.fake.find("POST", "/session").is_none());
}

/// resume against a 500 PROPAGATES: a blip must never reset a live thread
#[rt::test(paused)]
async fn resume_against_a_500_propagates() {
    let harness = Harness::new();
    harness.fake.override_once("GET /session/not-a-session-id".to_owned(), || {
        Box::pin(async { answer(json!({ "name": "UnknownError", "data": { "message": "Unexpected server error." } }), 500) })
    });
    rejects(harness.resume(json!({ "schemaVersion": 1, "sessionId": "not-a-session-id" })).await, "500");
    assert!(harness.fake.find("POST", "/session").is_none(), "no silent new session");
}

/// a cwd change forks rather than minting an empty session
#[rt::test(paused)]
async fn cwd_change_forks() {
    let harness = Harness::new();
    harness.fake.sessions.borrow_mut().insert("ses_old".to_owned(), json!({ "id": "ses_old", "directory": "/elsewhere" }));
    harness.resume(json!({ "schemaVersion": 1, "sessionId": "ses_old" })).await.unwrap();
    assert!(harness.fake.find("POST", "/session/ses_old/fork").is_some());
    assert!(harness.fake.find("POST", "/session").is_none());
    assert!(harness.fake.requests.borrow().iter().any(|request| request.method == "PATCH" && request.path.contains("fork")));
}

// --- Turns ---

/// a turn submits prompt_async with a minted id, the system addendum and the variant
#[rt::test(paused)]
async fn turn_submits_prompt_async() {
    let harness = Harness::new();
    let session = harness.start().await;
    let selection = rt::json::from_value(json!({
        "model": "openrouter/google/gemini-2.5-flash-lite",
        "options": [{ "id": "variant", "value": "high" }, { "id": "agent", "value": "build" }]
    }));
    let result = session.send_turn(SendTurnInput { model_selection: Some(selection.unwrap()), ..turn("hello") }).await.unwrap();
    let body = harness.fake.body_of("POST", "/prompt_async");
    assert!(re!(r"^msg_[0-9a-f]{12}[0-9A-Za-z]{14}$").test(body["messageID"].as_str().unwrap()));
    assert_eq!(body["model"], json!({ "providerID": "openrouter", "modelID": "google/gemini-2.5-flash-lite" }));
    assert_eq!(body["variant"], "high");
    assert_eq!(body["agent"], "build");
    assert!(body["system"].as_str().unwrap().contains(", as openrouter/google/gemini-2.5-flash-lite."));
    assert_eq!(body["parts"], json!([{ "type": "text", "text": "hello" }]));
    let started = &harness.of_type("turn.started")[0];
    assert_eq!(started["turnId"], result.turn_id.as_str());
    assert_eq!(started["payload"]["effort"], "high");
}

/// an xlsx rides as a path line in the text part; a csv is still a native file part (§4.5)
#[rt::test(paused)]
async fn attachments_split_into_parts_and_path_lines() {
    let harness = Harness::new();
    let session = harness.start().await;
    let attachments = vec![
        AttachmentRef::file("att-x", "q3.xlsx", Some("application/vnd.ms-excel".to_owned()), 10),
        AttachmentRef::file("att-c", "rows.csv", Some("text/csv".to_owned()), 10),
        AttachmentRef::file("att-big", "huge.log", Some("text/plain".to_owned()), 20 * 1024 * 1024 + 1),
    ];
    session.send_turn(SendTurnInput { attachments, ..turn("compare these") }).await.unwrap();
    let text = "compare these\n\nAttached files:\n- q3.xlsx: /attachments/att-x\n- huge.log: /attachments/att-big";
    let file = json!({ "type": "file", "mime": "text/csv", "filename": "rows.csv", "url": "file:///attachments/att-c" });
    assert_eq!(harness.fake.body_of("POST", "/prompt_async")["parts"], json!([{ "type": "text", "text": text }, file]));

    let gone = vec![AttachmentRef::file("att-gone", "q3.xlsx", None, 10)];
    rejects(session.send_turn(SendTurnInput { attachments: gone, ..turn("summarise this") }).await, "removed or expired");
}

/// a turn completes on idle, with accumulated usage and cost
#[rt::test(paused)]
async fn turn_completes_on_idle() {
    let harness = Harness::new();
    let session = harness.start().await;
    let sent = session.send_turn(turn("hi")).await.unwrap();
    drive_turn(&harness.fake, &session.session_id(), &sent.turn_id);
    harness.fake.status(&session.session_id(), "idle");
    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], sent.turn_id.as_str());
    assert_eq!(completed["payload"]["state"], "completed");
    assert_eq!(completed["payload"]["tokenUsage"]["usageStatus"], "complete");
    assert_eq!(completed["payload"]["tokenUsage"]["inputTokens"], 112);
    assert_eq!(completed["payload"]["tokenUsage"]["outputTokens"], 6);
    assert_eq!(completed["payload"]["totalCostUsd"], 0.5);
    assert_eq!(harness.of_type("content.delta")[0]["payload"]["delta"], "done");
    assert_eq!(session.session().status, ProviderSessionStatus::Ready);
    assert_eq!(session.session().active_turn_id, None);
}

/// the premature-idle race still completes the turn (machine 3)
#[rt::test(paused)]
async fn premature_idle_still_completes_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = session.send_turn(turn("hi")).await.unwrap();
    // The user message exists, which is what machine 3 confirms.
    harness.fake.messages.replace(vec![json!({ "info": { "id": sent.turn_id, "role": "user" }, "parts": [] })]);
    harness.fake.status(&session_id, "busy");
    harness.fake.status(&session_id, "idle");
    harness.fake.push(json!({ "type": "session.idle", "properties": { "sessionID": session_id } }));
    let completed = harness.wait_for("turn.completed").await;
    assert_eq!(completed["turnId"], sent.turn_id.as_str());
    assert_eq!(completed["payload"]["state"], "completed");
}

/// a second sendTurn during a live turn STEERS: same turn id, one turn.started
#[rt::test(paused)]
async fn second_send_turn_steers() {
    let harness = Harness::new();
    let session = harness.start().await;
    let first = session.send_turn(turn("one")).await.unwrap();
    let second = session.send_turn(turn("two")).await.unwrap();
    assert_eq!(second.turn_id, first.turn_id);
    assert_eq!(harness.of_type("turn.started").len(), 1);
    assert_eq!(harness.fake.sent("POST", "/prompt_async").len(), 2);
}

/// a refused submit settles the turn as failed rather than leaving it running
#[rt::test(paused)]
async fn refused_submit_fails_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.override_once(format!("POST /session/{}/prompt_async", session.session_id()), || {
        Box::pin(async { answer(json!({ "name": "UnknownError", "data": { "message": "nope" } }), 500) })
    });
    rejects(session.send_turn(turn("hi")).await, "nope");
    assert_eq!(harness.of_type("turn.completed")[0]["payload"]["state"], "failed");
    assert_eq!(harness.of_type("runtime.error")[0]["payload"]["class"], "provider_error");
}

/// a name in `command.list` is dispatched through session.command
#[rt::test(paused)]
async fn listed_command_is_dispatched_natively() {
    let harness = Harness::new();
    harness.fake.commands.replace(vec![json!({ "name": "fixture", "hints": [] })]);
    let session = harness.start().await;
    let session_id = session.session_id();
    // The call blocks for the whole generation: only the user message's receipt ends the wait.
    harness.fake.override_once(format!("POST /session/{session_id}/command"), || Box::pin(std::future::pending()));
    let pending = session.send_turn(turn("/fixture hello there"));
    harness.wait_for("turn.started").await;
    let body = until(&harness, "the command", || harness.fake.find("POST", &format!("{session_id}/command"))).await.body.unwrap();
    assert!(!pending.is_settled());
    let info = json!({ "id": body["messageID"], "role": "user" });
    harness.fake.push(json!({ "type": "message.updated", "properties": { "sessionID": session_id, "info": info } }));
    pending.await.unwrap();
    assert!(harness.fake.find("POST", "/prompt_async").is_none(), "a native command must not go through prompt_async");
    assert_eq!(body["command"], "fixture");
    assert_eq!(body["arguments"], "hello there");
    assert_eq!(body["model"], "openrouter/google/gemini-2.5-flash-lite");
    assert_eq!(body.get("system"), None);
}

/// after a prompt admission fails and aborts the session, a request is judged as after a Stop: the aborted run's is rejected, a live asker's shown
#[rt::test(paused)]
async fn requests_after_a_failed_admission_are_judged() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    // Accepted, but its message never shows and the session reads idle: machine (3) gives up after five attempts.
    let sent = session.send_turn(turn("run it")).await.unwrap();
    let failed = harness.wait_for("turn.completed").await;
    assert_eq!((&failed["turnId"], &failed["payload"]["state"]), (&json!(sent.turn_id), &json!("failed")));
    assert!(harness.fake.find("POST", &format!("/session/{session_id}/abort")).is_some(), "the admission's abort");
    assert_eq!(harness.fake.sent("GET", &sent.turn_id).len(), 5);

    // The aborted run's last ask, late: no longer listed.
    harness.fake.push(ask("per_late", &session_id));
    let reply = until(&harness, "a reject", || harness.fake.find("POST", "/permission/per_late/reply")).await;
    assert_eq!(reply.body, Some(json!({ "reply": "reject" })));
    // A run the abort never reached, asking: listed, its session busy.
    harness.fake.permissions_open.replace(vec![ask("per_live", &session_id)["properties"].clone()]);
    harness.fake.status_map.replace(json!({ session_id.clone(): { "type": "busy" } }));
    harness.fake.push(ask("per_live", &session_id));
    harness.wait_for("request.opened").await;
    let opened: Vec<Value> = harness.of_type("request.opened").iter().map(|event| event["requestId"].clone()).collect();
    assert_eq!(opened, ["per_live"]);
}

// --- Requests, interrupt and stop ---

/// a redirecting decline rejects WITH the redirect message; a plain decline rejects bare
#[rt::test(paused)]
async fn redirecting_decline_carries_its_message() {
    for redirect in [true, false] {
        let harness = Harness::new();
        let session = harness.start().await;
        session.send_turn(turn("run it")).await.unwrap();
        harness.fake.push(ask("per_1", &session.session_id()));
        harness.wait_for("request.opened").await;
        let options = ApprovalResponseOptions { redirect: redirect.then_some(true), feedback: None };
        session.respond_to_approval("per_1", ApprovalDecision::Decline, options).await.unwrap();
        let expected = if redirect { json!({ "reply": "reject", "message": APPROVAL_REDIRECT_MESSAGE }) } else { json!({ "reply": "reject" }) };
        assert_eq!(harness.fake.body_of("POST", "/permission/per_1/reply"), expected);
        assert_eq!(harness.of_type("request.resolved")[0]["payload"]["decision"], "decline");
    }
}

/// a question is answered on its reply route and dismissed on its reject route
#[rt::test(paused)]
async fn question_is_answered_or_dismissed() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.send_turn(turn("ask me")).await.unwrap();
    let asked = |id: &str| {
        let question = json!({ "question": "Which colour?", "header": "Colour Preference", "options": [{ "label": "Red" }] });
        json!({ "type": "question.asked", "properties": { "id": id, "sessionID": session.session_id(), "questions": [question] } })
    };
    harness.fake.push(asked("que_1"));
    let requested = harness.wait_for("user-input.requested").await;
    assert_eq!(requested["payload"]["questions"][0]["id"], "question-0-colour-preference");
    let Value::Object(answers) = json!({ "question-0-colour-preference": "Red" }) else { unreachable!() };
    session.respond_to_user_input("que_1", answers).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", "/question/que_1/reply"), json!({ "answers": [["Red"]] }));
    harness.fake.push(asked("que_2"));
    harness.wait_for_where("user-input.requested", |event| event["requestId"] == "que_2").await;
    session.respond_to_user_input("que_2", Map::new()).await.unwrap();
    assert!(harness.fake.find("POST", "/question/que_2/reject").is_some());
}

/// interrupting a turn closes its subagents too; a Stop aimed at another turn is a no-op
#[rt::test(paused)]
async fn interrupt_closes_subagents_and_withdraws_cards() {
    let harness = Harness::new();
    let session = harness.start().await;
    let session_id = session.session_id();
    let sent = session.send_turn(turn("delegate it")).await.unwrap();
    announce_child(&harness.fake, &session_id, "digging (@explore subagent)");
    harness.wait_for("task.started").await;
    harness.fake.push(ask("per_1", &session_id));
    harness.wait_for("request.opened").await;
    session.interrupt_turn(Some("opencode-turn-does-not-exist")).await.unwrap();
    assert!(harness.fake.find("POST", "/abort").is_none(), "a stale Stop is a no-op");

    // A cycle in the tree is walked once.
    harness.fake.children.replace(vec![json!({ "id": "ses_child" }), json!({ "id": session_id })]);
    session.interrupt_turn(Some(&sent.turn_id)).await.unwrap();
    assert_eq!(harness.of_type("task.completed")[0]["payload"]["status"], "stopped");
    assert!(harness.last_of("task.completed") < harness.last_of("turn.aborted"));
    let withdrawn = json!({ "requestType": "command_execution_approval", "decision": "cancel", "withdrawn": true });
    assert_eq!(harness.of_type("request.resolved")[0]["payload"], withdrawn);
    assert!(harness.fake.index_of("POST", "/permission/per_1/reply") < harness.fake.index_of("POST", "/abort"), "settle before interrupt");
    let aborted: Vec<String> = harness.fake.sent("POST", "/abort").into_iter().map(|request| request.path).collect();
    assert_eq!(aborted, [format!("/session/{session_id}/abort"), "/session/ses_child/abort".to_owned()]);
    assert!(!session.has_live_subagents());
    assert!(session.is_idle_for_recycle());
}

/// a Stop whose abort request failed: the stream's word that the run ended settles the turn as the abort would have
#[rt::test(paused)]
async fn failed_stop_ends_with_the_run() {
    for (order, reconnects) in [("the stream says so", false), ("the server says so after a reconnect", true)] {
        let harness = Harness::new();
        let session = harness.start().await;
        let session_id = session.session_id();
        let sent = session.send_turn(turn("hi")).await.unwrap();
        drive_turn(&harness.fake, &session_id, &sent.turn_id);
        harness.wait_for("content.delta").await;
        harness.fake.override_once(format!("POST /session/{session_id}/abort"), || {
            Box::pin(async { Response::new("boom", ResponseInit { status: 500, ..Default::default() }).unwrap() })
        });
        rejects(session.interrupt_turn(Some(&sent.turn_id)).await, "boom");
        assert!(harness.of_type("turn.aborted").is_empty(), "{order}: the failed Stop ended nothing yet");
        if reconnects {
            harness.fake.end_stream();
        } else {
            harness.fake.push(json!({ "type": "session.idle", "properties": { "sessionID": session_id } }));
        }
        assert_eq!(harness.wait_for("turn.aborted").await["turnId"], sent.turn_id.as_str(), "{order}");
        until(&harness, "a new stream", || (harness.fake.streams.get() == 1 + usize::from(reconnects)).then_some(())).await;
        harness.drained_with(&session_id, "after the Stop").await;
        assert!(harness.of_type("turn.completed").is_empty(), "{order}");
        assert_eq!(session.session().status, ProviderSessionStatus::Ready, "{order}");
        // A Stop of a turn that ended is nothing.
        let aborts = harness.fake.sent("POST", "/abort").len();
        session.interrupt_turn(Some(&sent.turn_id)).await.unwrap();
        assert_eq!(harness.fake.sent("POST", "/abort").len(), aborts, "{order}");
        session.stop(OpenCodeStopInput::new("test", true)).await;
    }
}

/// stop is idempotent and emits exactly one session.exited
#[rt::test(paused)]
async fn stop_is_idempotent() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.stop(OpenCodeStopInput::new("a", true)).await;
    session.stop(OpenCodeStopInput::new("b", true)).await;
    assert_eq!(harness.of_type("session.exited").len(), 1);
    assert_eq!(harness.of_type("session.exited")[0]["payload"], json!({ "reason": "a", "recoverable": true, "exitKind": "graceful" }));
    assert_eq!((harness.released.get(), harness.closed.get()), (1, 1));
    // The pump, the watchers and the judges let go of it.
    rt::time::advance(60_000).await;
    assert_eq!(Rc::strong_count(&session), 1);
}

/// a dead server settles the turn as failed before session.exited
#[rt::test(paused)]
async fn dead_server_fails_the_turn() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.send_turn(turn("run it")).await.unwrap();
    harness.exit.resolve(orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason::Exit { code: 1 });
    let exited = harness.wait_for("session.exited").await;
    assert_eq!(exited["payload"], json!({ "reason": "OpenCode server exited", "recoverable": true, "exitKind": "error" }));
    assert_eq!(harness.of_type("turn.completed")[0]["payload"]["state"], "failed");
    assert!(harness.last_of("turn.completed") < harness.last_of("session.exited"));
    assert!(harness.fake.find("POST", "/abort").is_none());
}

/// An idle session is let go of silently; a busy one refuses.
#[rt::test(paused)]
async fn detach_for_recycle_is_silent() {
    let harness = Harness::new();
    let session = harness.start().await;
    let before = harness.types();
    assert!(session.detach_for_recycle());
    assert!(!session.detach_for_recycle());
    session.stop(OpenCodeStopInput::new("late", true)).await;
    assert_eq!(harness.types(), before);
    assert_eq!((harness.released.get(), harness.closed.get()), (1, 1));

    let harness = Harness::new();
    let session = harness.start().await;
    session.send_turn(turn("hi")).await.unwrap();
    assert!(!session.detach_for_recycle());
}

/// Q1 #21: an unreadable session is retried, but the chain is CAPPED; a co-tenant's ask is probed ONCE
#[rt::test(paused)]
async fn ancestry_probes_are_capped() {
    let harness = Harness::new();
    harness.start().await;
    harness.fake.sessions.borrow_mut().insert("ses_cotenant".to_owned(), json!({ "id": "ses_cotenant", "directory": "/repo" }));
    harness.fake.push(ask("per_foreign", "ses_cotenant"));
    // Its parent chain is a cycle: no answer, ever.
    harness.fake.sessions.borrow_mut().insert("ses_loop".to_owned(), json!({ "id": "ses_loop", "parentID": "ses_loop" }));
    let replied = json!({ "requestID": "per_unreadable", "sessionID": "ses_loop", "reply": "once" });
    harness.fake.push(json!({ "type": "permission.replied", "properties": replied }));
    rt::time::advance(120_000).await;
    assert_eq!(harness.fake.sent("GET", "/session/ses_cotenant").len(), 1, "a walked foreign root is not retried");
    assert_eq!(harness.fake.sent("GET", "/session/ses_loop").len(), 5, "the unknown outcome is retried, up to the cap");
    assert!(harness.of_type("request.opened").is_empty());
}

// --- Compaction and rollback ---

/// compaction is REFUSED while a turn runs, and posts summarize with auto:false on an idle session
#[rt::test(paused)]
async fn compaction_needs_an_idle_session() {
    let harness = Harness::new();
    let session = harness.start().await;
    session.compact().await.unwrap();
    let expected = json!({ "providerID": "openrouter", "modelID": "google/gemini-2.5-flash-lite", "auto": false });
    assert_eq!(harness.fake.body_of("POST", "/summarize"), expected);
    session.send_turn(turn("hi")).await.unwrap();
    rejects(session.compact().await, "cannot compact while a turn is running");
    assert_eq!(harness.fake.sent("POST", "/summarize").len(), 1);
}

/// Three exchanges as OpenCode stores them: each prompt, then its answer.
fn three_exchanges() -> Vec<Value> {
    let entry = |id: &str, role: &str| json!({ "info": { "id": id, "role": role }, "parts": [] });
    (1..=3).flat_map(|n| [entry(&format!("msg_p{n}"), "user"), entry(&format!("msg_a{n}"), "assistant")]).collect()
}

fn cut(first_removed: &str, retained: &[&str]) -> Option<RollbackTarget> {
    Some(RollbackTarget {
        first_removed_turn_id: first_removed.to_owned(),
        dropped_turn_ids: vec![first_removed.to_owned()],
        retained_turn_ids: retained.iter().map(|id| (*id).to_owned()).collect(),
    })
}

/// rollback refuses when the fork did not preserve the boundary
#[rt::test(paused)]
async fn rollback_refuses_a_fork_that_moved_the_boundary() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.messages.replace(three_exchanges());
    let before = session.session_id();
    rejects(session.rollback_thread(1, None).await, "did not preserve the requested rewind");
    assert_eq!(session.session_id(), before, "a failed rollback must not re-point the thread");
    assert_eq!(harness.fake.body_of("POST", "/fork")["messageID"], "msg_p3");
    let deleted: Vec<String> = harness.fake.sent("DELETE", "").into_iter().map(|request| request.path).collect();
    assert_eq!(deleted, ["/session/ses_fork_2"]);
}

/// a second rewind finds a turn the first one kept, under the fork's re-minted ids; so does one after reopening the chat
#[rt::test(paused)]
async fn second_rewind_translates_the_kept_ids() {
    let harness = Harness::new();
    let session = harness.start().await;
    harness.fake.faithful_forks.set(true);
    harness.fake.messages.replace(three_exchanges());
    let snapshot = session.rollback_thread(1, cut("msg_p3", &["msg_p1", "msg_p2"])).await.unwrap();
    assert_eq!(snapshot.turns.len(), 2);
    let first_fork = session.session_id();
    let kept = harness.fake.messages_of(&first_fork);
    assert_eq!(kept.len(), 4);
    let (cursor, expected) = (session.session().resume_cursor.unwrap(), session.fork_source(Some("msg_p2")));
    assert_eq!(expected.message_id.as_deref(), kept[2]["info"]["id"].as_str());
    session.stop(OpenCodeStopInput::new("stop", true)).await;

    let input = StartOpenCodeSessionInput { resume_cursor: Some(cursor), require_resume: true, ..harness.input() };
    let session = harness.start_with(input).await.unwrap();
    assert_eq!(session.fork_source(Some("msg_p2")), expected);
    session.rollback_thread(1, cut("msg_p2", &["msg_p1"])).await.unwrap();
    assert_eq!(harness.fake.body_of("POST", &format!("/session/{first_fork}/fork"))["messageID"], kept[2]["info"]["id"]);
    assert_eq!(harness.fake.messages_of(&session.session_id()).len(), 2, "one exchange left");
    // A turn a rewind already cut stays cut.
    let third = session.session_id();
    rejects(session.rollback_thread(1, cut("msg_p3", &["msg_p1"])).await, "opencode: the turn to rewind to is no longer in this session");
    assert_eq!(session.session_id(), third);
}

/// `readThread`: a prompt rides its first answer, and one nobody answered is a turn of its own.
#[rt::test(paused)]
async fn snapshot_keys_turns_on_assistant_messages() {
    let harness = Harness::new();
    let session = harness.start().await;
    let info = |id: &str, role: &str, parent: Option<&str>| {
        let mut info = json!({ "id": id, "role": role });
        if let Some(parent) = parent {
            info["parentID"] = parent.into();
        }
        json!({ "info": info, "parts": [{ "type": "text", "text": id }] })
    };
    harness.fake.messages.replace(vec![
        info("p1", "user", None),
        info("a1", "assistant", Some("p1")),
        info("a2", "assistant", Some("p1")),
        info("p2", "user", None),
    ]);
    let snapshot = session.read_thread().await.unwrap();
    let turns: Vec<(&str, usize)> = snapshot.turns.iter().map(|turn| (turn.id.as_str(), turn.items.len())).collect();
    assert_eq!(turns, [("a1", 4), ("a2", 2), ("p2", 2)]);
}
