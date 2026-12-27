//! What `session.test.ts` runs its sessions on: the fake server behind the injected `fetch`, the harness, and the frames both sides say.
//!
//! The clock is paused: a backoff passes as soon as nothing else can run, so a wait is on an event or a request and never on time.
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::OpenCodeRawEvent;
use orq_adapter_codex_3::agent_host::adapters::opencode::testing::woken::{
    ChildLaunchInput, InjectedAnswerInput, WokenReply, WokenReplyInput, child_launch, injected_answer, run_settles, woken_reply,
};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeClientOptions};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::OpenCodeServerHandle;
use orq_adapter_opencode_4::agent_host::adapters::opencode::session::{
    OpenCodeStopInput, OpenCodeThreadSession, OpenCodeThreadSessionDeps, StartOpenCodeSessionInput,
};
use orq_adapter_opencode_4::agent_host::adapters::opencode::testing::host::HostIngestion;
use orq_agent_host_1::agent_host::services::LivenessRegistry;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, Clock, IdGen, LogDetail, SendTurnInput};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, ModelSelection, RuntimeEvent, RuntimeMode};
use rt::abort::AbortController;
use rt::date::Date;
use rt::events::Emitter;
use rt::fetch::{BodyInit, Controller, ReadableStream, RequestInit, Response, ResponseInit, UnderlyingSource, fetch_fn};
use rt::json::get_str;
use rt::{Deferred, Error, LocalBoxFuture, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

pub type Session = Rc<OpenCodeThreadSession>;

// --- The fake server ---

#[derive(Clone, Debug, PartialEq)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub body: Option<Value>,
}

type Override = Box<dyn FnOnce() -> LocalBoxFuture<'static, Response>>;

#[derive(Default)]
pub struct FakeOpenCode {
    pub requests: RefCell<Vec<RecordedRequest>>,
    pub sessions: RefCell<IndexMap<String, Value>>,
    /// The sessions the server runs: what `GET /session/status` says busy of.
    running: RefCell<Vec<String>>,
    pub messages: RefCell<Vec<Value>>,
    pub fork_messages: RefCell<Vec<Value>>,
    /// When set, `POST /session/{id}/fork` forks like the real server (fixtures README observations 17 and 10): the new session holds the source's
    /// messages BEFORE `messageID`, in order, every id re-minted, into `session_messages`, which `GET …/message` reads before the two lists above.
    pub faithful_forks: Cell<bool>,
    session_messages: RefCell<IndexMap<String, Vec<Value>>>,
    pub children: RefCell<Vec<Value>>,
    pub commands: RefCell<Vec<Value>>,
    pub permissions_open: RefCell<Vec<Value>>,
    pub questions_open: RefCell<Vec<Value>>,
    /// The sessions `GET /session/{id}` answers 500 for: the transient failure that earns a retry, where a 404 is a definitive "not here".
    pub unreadable: RefCell<Vec<String>>,
    /// Keyed by `METHOD path`, each used once; one may hold its answer back.
    overrides: RefCell<IndexMap<String, Override>>,
    controller: RefCell<Option<Controller>>,
    streams: Cell<usize>,
    /// Said on every request, every stream and every event.
    moved: Emitter<()>,
    next_session: Cell<usize>,
}

pub fn answer(body: Value, status: u16) -> Response {
    let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    Response::new(rt::json::stringify(&body), ResponseInit { status, headers: headers.into(), ..Default::default() }).unwrap()
}

pub fn boom() -> Response {
    Response::new("boom", ResponseInit { status: 500, ..Default::default() }).unwrap()
}

/// What `prompt_async` answers.
pub fn no_content() -> Response {
    Response::new((), ResponseInit { status: 204, ..Default::default() }).unwrap()
}

/// An answer held back ([`FakeOpenCode::hold`]).
pub struct Held {
    sent: Deferred<()>,
    answered: Deferred<()>,
}

impl Held {
    /// Settles once the request was sent.
    pub async fn sent(&self) {
        self.sent.promise().await;
    }

    /// Lets the answer go.
    pub fn answer(&self) {
        self.answered.resolve(());
    }
}

impl FakeOpenCode {
    async fn fetch(self: Rc<Self>, url: String, init: RequestInit) -> Result<Response> {
        let url = rt::url::Url::parse(&url)?;
        let path = url.pathname().to_owned();
        let method = init.method.clone().unwrap_or_else(|| "GET".to_owned());
        let body = if init.body.is_none() { None } else { Some(init.body.json()?) };
        self.requests.borrow_mut().push(RecordedRequest { method: method.clone(), path: path.clone(), body: body.clone() });
        self.moved.emit(&());
        if self.unreadable.borrow().iter().any(|id| path == format!("/session/{id}")) {
            return Ok(boom());
        }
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
                // The new stream is the one `push` feeds from here on.
                self.controller.replace(Some(controller));
                self.streams.set(self.streams.get() + 1);
                self.moved.emit(&());
                let headers = vec![("content-type".to_owned(), "text/event-stream".to_owned())];
                Response::new(BodyInit::from(stream), ResponseInit { status: 200, headers: headers.into(), ..Default::default() }).unwrap()
            }
            ("POST", "/session") => {
                let id = self.mint("ses_created");
                let mut record = json!({ "id": id, "directory": url.search_params().get("directory").unwrap_or("/repo") });
                if let Some(title) = body.as_ref().and_then(|body| get_str(body, &["title"])) {
                    record["title"] = title.into();
                }
                self.sessions.borrow_mut().insert(id, record.clone());
                answer(record, 200)
            }
            (_, "/session/status") => answer(self.running.borrow().iter().map(|id| (id.clone(), json!({ "type": "busy" }))).collect(), 200),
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
            (_, "prompt_async") => no_content(),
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

    pub fn messages_of(&self, session_id: &str) -> Vec<Value> {
        let own = self.session_messages.borrow().get(session_id).cloned();
        own.unwrap_or_else(|| if session_id.starts_with("ses_fork") { self.fork_messages.borrow().clone() } else { self.messages.borrow().clone() })
    }

    /// The server runs these sessions and no other.
    pub fn runs(&self, sessions: &[&str]) {
        self.running.replace(sessions.iter().map(|id| (*id).to_owned()).collect());
    }

    pub fn has_child(&self, id: &str) {
        self.children.replace(vec![json!({ "id": id })]);
    }

    pub fn has_session(&self, id: &str, directory: &str) {
        self.sessions.borrow_mut().insert(id.to_owned(), json!({ "id": id, "directory": directory }));
    }

    /// The conversation: each message's id and role.
    pub fn says(&self, messages: &[(&str, &str)]) {
        self.messages.replace(messages.iter().map(|(id, role)| message(id, role)).collect());
    }

    /// Push one verbatim SSE frame onto the stream.
    pub fn push(&self, event: Value) {
        let controller = self.controller.borrow().clone();
        controller.unwrap().enqueue(format!("data: {}\n\n", rt::json::stringify(&event))).unwrap();
    }

    /// Push frames, in order, onto the session's stream.
    pub fn push_all(&self, frames: impl IntoIterator<Item = Value>) {
        for frame in frames {
            self.push(frame);
        }
    }

    /// End the current event stream, as a dropped connection does: the session reconnects.
    pub fn end_stream(&self) {
        let controller = self.controller.borrow().clone();
        controller.unwrap().close().unwrap();
    }

    /// The requests whose path ends with `suffix`.
    pub fn sent(&self, method: &str, suffix: &str) -> Vec<RecordedRequest> {
        self.requests.borrow().iter().filter(|request| request.method == method && request.path.ends_with(suffix)).cloned().collect()
    }

    pub fn count(&self, method: &str, suffix: &str) -> usize {
        self.sent(method, suffix).len()
    }

    /// The paths of the requests after `from`, whose path ends with `suffix`.
    pub fn paths_after(&self, from: usize, method: &str, suffix: &str) -> Vec<String> {
        let requests = self.requests.borrow();
        requests[from..].iter().filter(|request| request.method == method && request.path.ends_with(suffix)).map(|request| request.path.clone()).collect()
    }

    pub fn find(&self, method: &str, suffix: &str) -> Option<RecordedRequest> {
        self.sent(method, suffix).into_iter().next()
    }

    pub fn index_of(&self, method: &str, suffix: &str) -> Option<usize> {
        self.requests.borrow().iter().position(|request| request.method == method && request.path.ends_with(suffix))
    }

    /// The body of the first such request.
    #[track_caller]
    pub fn body_of(&self, method: &str, suffix: &str) -> Value {
        self.find(method, suffix).and_then(|request| request.body).unwrap_or_else(|| panic!("expected {method} …{suffix} with a body"))
    }

    /// The id the last prompt was sent under.
    pub fn last_prompt(&self) -> String {
        let last = self.sent("POST", "/prompt_async").pop().and_then(|request| request.body);
        get_str(&last.unwrap(), &["messageID"]).unwrap().to_owned()
    }

    /// The next request for `key` (`METHOD path`) is answered by `handler`.
    pub fn once<F: Future<Output = Response> + 'static>(&self, key: impl Into<String>, handler: impl FnOnce() -> F + 'static) {
        self.overrides.borrow_mut().insert(key.into(), Box::new(move || Box::pin(handler())));
    }

    pub fn answer_once(&self, key: impl Into<String>, body: Value, status: u16) {
        self.once(key, move || async move { answer(body, status) });
    }

    pub fn boom_once(&self, key: impl Into<String>) {
        self.once(key, || async { boom() });
    }

    /// The next request for `key` waits for [`Held::answer`], then gets what `then` gives.
    pub fn hold(self: &Rc<Self>, key: impl Into<String>, then: impl FnOnce(&Self) -> Response + 'static) -> Held {
        let held = Held { sent: Deferred::new(), answered: Deferred::new() };
        let (sent, answered, fake) = (held.sent.clone(), held.answered.promise(), Rc::downgrade(self));
        self.once(key, move || async move {
            sent.resolve(());
            answered.await;
            then(&fake.upgrade().unwrap())
        });
        held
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

pub struct Harness {
    pub fake: Rc<FakeOpenCode>,
    events: Rc<RefCell<Vec<RuntimeEvent>>>,
    server: Rc<OpenCodeServerHandle>,
    deps: OpenCodeThreadSessionDeps,
    exit: Deferred<ChildExitReason>,
    pub released: Rc<Cell<usize>>,
    pub closed: Rc<Cell<usize>>,
}

impl Harness {
    pub fn new() -> Rc<Self> {
        let fake = Rc::new(FakeOpenCode::default());
        let events: Rc<RefCell<Vec<RuntimeEvent>>> = Rc::default();
        let (seen, moved) = (events.clone(), fake.clone());
        let emit = Rc::new(move |event: RuntimeEvent| {
            seen.borrow_mut().push(event);
            moved.moved.emit(&());
        });
        let ctx = AdapterContext {
            logger: Rc::new(Quiet),
            clock: Rc::new(Still),
            ids: Rc::new(Counted::default()),
            resolve_attachment_path: Rc::new(|_, id| {
                let path = if id == "att-gone" { Err(Error::new("agent-chat: attachment not found (removed or expired)")) } else { Ok(format!("/attachments/{id}")) };
                Box::pin(async move { path })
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
        Rc::new(Self { fake, events, server, deps, exit, released, closed })
    }

    pub fn kill_server(&self) {
        self.exit.resolve(ChildExitReason::Exit { code: 1 });
    }

    // --- its sessions ---

    pub fn input(&self) -> StartOpenCodeSessionInput {
        let model = ModelSelection { model: "openrouter/google/gemini-2.5-flash-lite".to_owned(), ..Default::default() };
        StartOpenCodeSessionInput::new("thread-1", "/repo", model, RuntimeMode::ApprovalRequired, self.server.clone())
    }

    pub async fn start(&self) -> Session {
        self.start_with(self.input()).await.unwrap()
    }

    pub async fn start_with(&self, input: StartOpenCodeSessionInput) -> Result<Session> {
        OpenCodeThreadSession::start(self.deps.clone(), input).await
    }

    pub async fn resume(&self, cursor: Value) -> Result<Session> {
        self.start_with(StartOpenCodeSessionInput { resume_cursor: Some(cursor), ..self.input() }).await
    }

    // --- its events, as they are written ---

    /// How many so far.
    pub fn mark(&self) -> usize {
        self.events.borrow().len()
    }

    /// Those from `from` on.
    pub fn events(&self, from: usize) -> Vec<RuntimeEvent> {
        self.events.borrow()[from..].to_vec()
    }

    pub fn values(&self, from: usize) -> Vec<Value> {
        self.events.borrow()[from..].iter().map(rt::json::to_value).collect()
    }

    pub fn of_type_from(&self, from: usize, kind: &str) -> Vec<Value> {
        self.values(from).into_iter().filter(|event| event["type"] == kind).collect()
    }

    pub fn of_type(&self, kind: &str) -> Vec<Value> {
        self.of_type_from(0, kind)
    }

    #[track_caller]
    pub fn first(&self, kind: &str) -> Value {
        self.of_type(kind).into_iter().next().unwrap_or_else(|| panic!("no {kind}; events: {:#?}", self.types()))
    }

    pub fn types(&self) -> Vec<String> {
        self.values(0).iter().map(|event| get_str(event, &["type"]).unwrap().to_owned()).collect()
    }

    pub fn last_of(&self, kind: &str) -> usize {
        self.types().iter().rposition(|other| other == kind).unwrap()
    }

    /// The turn each event of a type rides.
    pub fn turns_of(&self, kind: &str) -> Vec<String> {
        rows(&self.of_type(kind), &["turnId"])
    }

    /// Each turn's end from `from` on, as `turnId:state`.
    pub fn turn_ends(&self, from: usize) -> Vec<String> {
        rows(&self.of_type_from(from, "turn.completed"), &["turnId", "payload.state"])
    }

    /// Each task's terminal rows from `from` on, as `taskId:status[:summary]`.
    pub fn task_ends(&self, from: usize) -> Vec<String> {
        let ends = self.of_type_from(from, "task.completed").into_iter().map(|event| {
            let payload = &event["payload"];
            ["taskId", "status", "summary"].iter().filter_map(|key| payload.get(key)?.as_str()).collect::<Vec<_>>().join(":")
        });
        ends.collect()
    }

    /// The `task.*` events from `from` on.
    pub fn task_events(&self, from: usize) -> Vec<Value> {
        self.values(from).into_iter().filter(|event| event["type"].as_str().unwrap().starts_with("task.")).collect()
    }

    /// The events of a type for one request.
    pub fn for_request(&self, kind: &str, request_id: &str) -> Vec<Value> {
        self.of_type(kind).into_iter().filter(|event| event["requestId"] == request_id).collect()
    }

    /// The liveness registry the host keeps, fed every event the session emitted.
    pub fn liveness_registry(&self) -> Rc<dyn LivenessRegistry> {
        let liveness = create_liveness_registry(LivenessRegistryOptions { clock: Some(self.deps.ctx.clock.clone()), probe: None });
        for event in self.events(0) {
            liveness.observe(&event);
        }
        liveness
    }

    /// What it says of the thread.
    pub fn liveness(&self) -> Option<&'static str> {
        self.liveness_registry().liveness("thread-1").map(|liveness| liveness.as_str())
    }

    // --- waits ---

    /// Waits until `ready` answers, looking again on every event, request and stream; ten virtual minutes of nothing fail the test.
    pub async fn until<T>(&self, what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let found = async {
            loop {
                let moved = Deferred::new();
                let wake = moved.clone();
                let off = self.fake.moved.on(move |()| {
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
        found.unwrap_or_else(|| panic!("no {what} came; events: {:#?}, requests: {:#?}", self.types(), self.fake.requests.borrow()))
    }

    pub async fn wait_for(&self, kind: &str) -> Value {
        self.wait_for_where(kind, |_| true).await
    }

    pub async fn wait_for_where(&self, kind: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        self.until(kind, || self.of_type(kind).into_iter().find(|event| predicate(event))).await
    }

    /// The turn's own `turn.completed`.
    pub async fn wait_for_end(&self, turn_id: &str) -> Value {
        self.wait_for_where("turn.completed", |event| event["turnId"] == turn_id).await
    }

    /// The first request matching `method` and `suffix`, one already sent included.
    pub async fn wait_for_request(&self, method: &str, suffix: &str) -> RecordedRequest {
        self.until(suffix, || self.fake.find(method, suffix)).await
    }

    /// The next request matching `method` and `suffix` sent from now on: from the call, not from the first poll.
    pub fn next_request<'a>(&'a self, method: &'a str, suffix: &'a str) -> impl Future<Output = RecordedRequest> + 'a {
        let before = self.fake.count(method, suffix);
        self.until(suffix, move || self.fake.sent(method, suffix).into_iter().nth(before))
    }

    /// Settles once the session has opened its next event stream.
    pub fn next_stream(&self) -> impl Future<Output = ()> + '_ {
        let before = self.fake.streams.get();
        self.until("a new stream", move || (self.fake.streams.get() > before).then_some(()))
    }

    /// The next `task.started` for `agent_id` the session emits from now on: none before counts.
    pub fn next_start_of<'a>(&'a self, agent_id: &'a str) -> impl Future<Output = Value> + 'a {
        let before = self.mark();
        self.until("a start", move || self.of_type_from(before, "task.started").into_iter().find(|event| event["agentId"] == agent_id))
    }

    /// A frame whose event proves the ones pushed before it were handled: the stream is one ordered queue, so a test can assert what did NOT happen
    /// without waiting on a clock.
    pub async fn drained_with(&self, session_id: &str, title: &str) {
        self.fake.push(frame("session.updated", session_id, json!({ "info": { "id": session_id, "title": title } })));
        self.wait_for_where("thread.metadata.updated", |event| event["payload"]["name"] == title).await;
    }
}

/// Everything the session queued has run (a promise chain with nothing left to wait on, the fake server's answers): the paused clock moves only
/// once nothing else can.
pub async fn next_turn() {
    rt::time::advance(1).await;
}

pub async fn stop(session: &Session, reason: &str) {
    session.stop(OpenCodeStopInput::new(reason, true)).await;
}

/// The session's status, and the turn it runs.
pub fn reads(session: &Session) -> (String, Option<String>) {
    let session = session.session();
    (session.status.as_str().to_owned(), session.active_turn_id)
}

pub fn turn(input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: "thread-1".to_owned(),
        input: input.to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}

/// Send an ordinary turn; its id.
pub async fn send(session: &Session, input: &str) -> String {
    session.send_turn(turn(input)).await.unwrap().turn_id
}

#[track_caller]
pub fn rejects<T>(result: Result<T>, pattern: &str) {
    let error = result.err().unwrap_or_else(|| panic!("expected a failure: {pattern}"));
    assert!(error.message().contains(pattern), "{}", error.message());
}

/// Each event's fields (`payload.state`) joined with `:`, one it does not have reading `undefined`.
pub fn rows(events: &[Value], fields: &[&str]) -> Vec<String> {
    let read = |event: &Value, field: &str| match event.pointer(&format!("/{}", field.replace('.', "/"))) {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    events.iter().map(|event| fields.iter().map(|field| read(event, field)).collect::<Vec<_>>().join(":")).collect()
}

/// The host's roster row of `id`: its status and its result.
pub fn roster_row(host: &HostIngestion, id: &str) -> Option<(String, Option<String>)> {
    host.fold().roster.iter().find(|row| row.id == id).map(|row| (row.status.as_str().to_owned(), row.result.clone()))
}

// --- Frames ---

/// One frame of `session_id`.
pub fn frame(kind: &str, session_id: &str, mut properties: Value) -> Value {
    properties["sessionID"] = session_id.into();
    json!({ "type": kind, "properties": properties })
}

pub fn status(session_id: &str, status: &str) -> Value {
    frame("session.status", session_id, json!({ "status": { "type": status } }))
}

pub fn session_idle(session_id: &str) -> Value {
    frame("session.idle", session_id, json!({}))
}

/// Both spellings of a run's end, as 1.18.32 says it.
pub fn idles(session_id: &str) -> Vec<Value> {
    vec![status(session_id, "idle"), session_idle(session_id)]
}

pub fn user_message(session_id: &str, id: &str) -> Value {
    frame("message.updated", session_id, json!({ "info": { "id": id, "role": "user", "sessionID": session_id } }))
}

/// A prompt's user message, and its run's `busy`.
pub fn run_begins(session_id: &str, prompt_id: &str) -> Vec<Value> {
    vec![user_message(session_id, prompt_id), status(session_id, "busy")]
}

pub fn abort_error(session_id: &str) -> Value {
    frame("session.error", session_id, json!({ "error": { "name": "MessageAbortedError", "data": { "message": "Aborted" } } }))
}

pub fn rate_limited(session_id: &str) -> Value {
    let data = json!({ "message": "Rate limit exceeded", "statusCode": 429, "isRetryable": true });
    frame("session.error", session_id, json!({ "error": { "name": "APIError", "data": data } }))
}

/// A stored message.
pub fn message(id: &str, role: &str) -> Value {
    json!({ "info": { "id": id, "role": role }, "parts": [] })
}

pub fn raw(frames: Vec<OpenCodeRawEvent>) -> Vec<Value> {
    frames.iter().map(rt::json::to_value).collect()
}

/// A run's end (`busy`, then both idles).
pub fn settles(session_id: &str) -> Vec<Value> {
    raw(run_settles(session_id))
}

/// A background answer prompted into `session_id`.
pub fn injected(session_id: &str, prompt_id: &str, child_id: &str, answer: &str, description: Option<&str>) -> Vec<Value> {
    raw(injected_answer(InjectedAnswerInput { session_id, prompt_id, child_id, answer, description }))
}

/// One of `task`'s launches.
#[derive(Clone, Copy)]
pub struct Launch<'a> {
    pub child_id: &'a str,
    pub call_id: &'a str,
    pub description: &'a str,
    pub background: bool,
}

pub const BACKGROUND: Launch = Launch { child_id: "ses_bg", call_id: "call_bg", description: "list files", background: true };
pub const FOREGROUND: Launch = Launch { child_id: "ses_fg", call_id: "call_fg", description: "read the code", background: false };

/// The child's `session.created`, then the launching session's `task` part.
pub fn launched(session_id: &str, launch: Launch) -> Vec<Value> {
    let Launch { child_id, call_id, description, background } = launch;
    raw(child_launch(ChildLaunchInput { session_id, child_id, call_id, description, background, ..Default::default() }))
}

/// A reply's frames.
pub struct Reply {
    pub begins: Vec<Value>,
    pub streams: Vec<Value>,
    pub ends: Vec<Value>,
}

impl From<WokenReply> for Reply {
    fn from(reply: WokenReply) -> Self {
        Self { begins: raw(reply.begins), streams: raw(reply.streams), ends: raw(reply.ends) }
    }
}

pub fn reply(session_id: &str, prompt_id: &str, reply_id: &str, text: &str) -> Reply {
    woken_reply(WokenReplyInput { session_id, prompt_id, reply_id, text }).into()
}

/// The prompt a background answer wakes the parent with, and the reply's text.
pub const FIRST: &str = "msg_injected";
pub const FIRST_TEXT: &str = "The child found README.md.";

pub fn first_answer(session_id: &str) -> Vec<Value> {
    injected(session_id, FIRST, "ses_child", "Found README.md.", None)
}

/// The reply a background answer wakes the parent into, answering the prompt [`FIRST`].
pub fn first_reply(session_id: &str) -> Reply {
    reply(session_id, FIRST, "msg_woken", FIRST_TEXT)
}

/// The answer, then the whole run it wakes.
pub fn first_run(session_id: &str) -> Vec<Value> {
    let reply = first_reply(session_id);
    [first_answer(session_id), reply.begins, reply.streams, reply.ends, settles(session_id)].concat()
}

/// The child's reply streaming: its assistant message, a text part, a delta.
pub fn child_streams(child_id: &str, text: &str) -> Vec<Value> {
    let part = json!({ "id": "prt_child_text", "messageID": "msg_child_reply", "sessionID": child_id, "type": "text", "text": "", "time": { "start": 1 } });
    vec![
        frame("message.updated", child_id, json!({ "info": { "id": "msg_child_reply", "role": "assistant", "sessionID": child_id } })),
        frame("message.part.updated", child_id, json!({ "part": part })),
        child_delta(child_id, text),
    ]
}

pub fn child_delta(child_id: &str, text: &str) -> Value {
    frame("message.part.delta", child_id, json!({ "messageID": "msg_child_reply", "partID": "prt_child_text", "field": "text", "delta": text }))
}

/// A running call of the child's, as a `bash` part reports it.
pub fn child_call(child_id: &str) -> Value {
    let part = json!({
        "id": "prt_child_tool",
        "messageID": "msg_child_reply",
        "sessionID": child_id,
        "type": "tool",
        "tool": "bash",
        "callID": "call_child_ls",
        "state": { "status": "running", "title": "ls", "input": { "command": "ls" }, "metadata": { "output": "" }, "time": { "start": 1 } }
    });
    frame("message.part.updated", child_id, json!({ "part": part }))
}

/// [`child_call`] under another id.
pub fn child_call_named(child_id: &str, call_id: &str) -> Value {
    let mut frame = child_call(child_id);
    let part = &mut frame["properties"]["part"];
    part["id"] = format!("prt_{call_id}").into();
    part["callID"] = call_id.into();
    frame
}

/// The child's running call as 1.18.32's cleanup closes it when an abort cuts it (README observation 29).
pub fn child_call_cut(child_id: &str) -> Value {
    let mut frame = child_call(child_id);
    frame["properties"]["part"]["state"] =
        json!({ "status": "error", "error": "Tool execution aborted", "metadata": { "interrupted": true }, "time": { "start": 1, "end": 2 } });
    frame
}

/// An ask as `permission.asked` carries it, and `GET /permission` lists it (fixture 03).
pub fn permission_ask(id: &str, session_id: &str) -> Value {
    json!({
        "id": id, "sessionID": session_id, "permission": "bash", "patterns": ["ls -la"], "metadata": { "command": "ls -la" }, "always": ["ls *"]
    })
}

/// A question as `question.asked` carries it, and `GET /question` lists it (fixture 05).
pub fn question_ask(id: &str, session_id: &str) -> Value {
    let question = json!({ "question": "Which file?", "header": "File", "options": [{ "label": "a.ts", "description": "" }] });
    json!({ "id": id, "sessionID": session_id, "questions": [question] })
}

pub fn asks(ask: Value) -> Value {
    json!({ "type": "permission.asked", "properties": ask })
}

pub fn questions(ask: Value) -> Value {
    json!({ "type": "question.asked", "properties": ask })
}
