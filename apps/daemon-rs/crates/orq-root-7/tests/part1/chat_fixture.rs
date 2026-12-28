//! What `agent_chat_service_test` runs on: a service over a fake agent host, which listens on the appdir's own socket.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::activity_ladder::ChatPushType;
use orq_agent_chat_2::agent_chat::supervisor::{NewServiceSessionOptions, SupervisorTmux};
use orq_agent_chat_4::agent_chat::summary::{SummaryBroadcaster, SummaryPush};
use orq_agent_chat_5::agent_chat::service::{AgentChatService, AgentChatServiceOptions, ChatLaunchEnv, ChatSessionError, CreateAgentChatRequest};
use orq_api_5::api_pkg::{AgentAccount, AgentAccountsResponse, ForkSessionResponse, RegistryEntry, SessionSummary};
use orq_config_3::config_pkg::{SessionRecord, agent_host_socket_path, agent_host_token_path, parse_sessions_config};
use orq_html_preview_1::html_preview::HtmlPageRenderer;
use rt::console::Logger;
use rt::env::Env;
use rt::fs::MkdirOptions;
use rt::http::{IncomingMessage, Server, ServerResponse, create_server};
use rt::json::{self, Value, from_value, stringify};
use rt::path::join;
use rt::stream::Event;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, fs};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An answer of the fake host: a status and a JSON body.
pub type HostAnswer = (i64, Value);
/// The launch of an account (`None`: the request named none).
pub type LaunchFor = Rc<dyn Fn(Option<&str>) -> Option<ChatLaunchEnv>>;

/// Named events: `events.once(emitter, name)`.
#[derive(Default)]
pub struct Signals(RefCell<Vec<(String, Deferred<()>)>>);
impl Signals {
    pub fn once(&self, name: &str) -> Promise<()> {
        let emitted = Deferred::new();
        self.0.borrow_mut().push((name.to_owned(), emitted.clone()));
        emitted.promise()
    }
    fn emit(&self, name: &str) {
        let waiting: Vec<_> = self.0.borrow_mut().extract_if(.., |(wanted, _)| wanted == name).collect();
        for (_, emitted) in waiting {
            emitted.resolve(());
        }
    }
}

/// A `POST /goals/hold` the host received.
pub struct HoldRequest {
    pub body: String,
    pub content_type: Option<String>,
    pub authorization: Option<String>,
}

/// What the fake host received, and how it answers.
pub struct FakeHost {
    pub created: RefCell<Vec<Value>>,
    /// Account switches that reached the host, in order: `(thread id, body)`.
    pub identities: RefCell<Vec<(String, Value)>>,
    /// Set to refuse the thread.
    pub refuse: RefCell<Option<HostAnswer>>,
    /// Set to drop the thread create's connection without answering.
    pub drop_create: Cell<bool>,
    /// Set to refuse `POST /threads/:id/identity`.
    pub refuse_identity: RefCell<Option<HostAnswer>>,
    /// Set to refuse an attachment upload on sight, before a byte of the body is read, as the real host refuses a missing `name` or a declared
    /// length over its cap.
    pub refuse_upload: RefCell<Option<HostAnswer>>,
    /// Set to answer an attachment upload so once every byte of the body was read, as the real host does when its store refuses the file it stat'd.
    pub refuse_upload_after_body: RefCell<Option<HostAnswer>>,
    /// Called with every attachment upload the moment it arrives, before it is answered: the host's end of the daemon's request.
    pub on_upload: RefCell<Option<Rc<dyn Fn(&IncomingMessage)>>>,
    /// Adapter ids the daemon asked to re-probe, in order.
    pub refreshes: RefCell<Vec<String>>,
    /// Laid over the `/health` answer.
    pub health: RefCell<Value>,
    pub hold_requests: RefCell<Vec<HoldRequest>>,
    pub hold_answer: RefCell<HostAnswer>,
    /// The snapshot answered per thread (`GET /threads/:id/thread`).
    pub snapshots: RefCell<IndexMap<String, HostAnswer>>,
    /// Every `POST /threads/:id/session/stop`: `(thread id, body)`.
    pub session_stops: RefCell<Vec<(String, Value)>>,
    pub resume_requests: RefCell<Vec<Value>>,
    pub resume_answer: RefCell<HostAnswer>,
    /// The bodies of every `POST /opencode/recycle-idle`.
    pub recycles: RefCell<Vec<Value>>,
    /// Its answer; `None` tears the connection down unanswered.
    pub recycle_answer: RefCell<Option<HostAnswer>>,
    /// Every `POST /threads/:parentId/fork`: `(parent id, body)`.
    pub forks: RefCell<Vec<(String, Value)>>,
    /// The answer to a fork; built from the request when `None`.
    pub fork_answer: RefCell<Option<HostAnswer>>,
    /// Drop the next fork's connection after the host took it (a lost answer), once.
    pub drop_fork_answer: Cell<bool>,
    /// Drop the next fork's connection before the host created anything, once.
    pub drop_fork_uncreated: Cell<bool>,
    /// The fork children held, by id, with the lineage resolved for them.
    fork_children: RefCell<IndexMap<String, Value>>,
    /// The answer to a `confirmOnly` fork instead of the truth, when set.
    pub confirm_answer: RefCell<Option<HostAnswer>>,
    /// Set: a fork that is no `confirmOnly` settles the first and is taken once the second settled.
    pub hold_forks: RefCell<Option<(Deferred<()>, Deferred<()>)>>,
    /// A request's URL, once its answer went out.
    pub requests: Signals,
}
impl FakeHost {
    fn new(health: Value, hold_answer: HostAnswer) -> Self {
        Self {
            created: RefCell::default(),
            identities: RefCell::default(),
            refuse: RefCell::default(),
            drop_create: Cell::default(),
            refuse_identity: RefCell::default(),
            refuse_upload: RefCell::default(),
            refuse_upload_after_body: RefCell::default(),
            on_upload: RefCell::default(),
            refreshes: RefCell::default(),
            health: RefCell::new(health),
            hold_requests: RefCell::default(),
            hold_answer: RefCell::new(hold_answer),
            snapshots: RefCell::default(),
            session_stops: RefCell::default(),
            resume_requests: RefCell::default(),
            resume_answer: RefCell::new((200, json!({ "threadIds": [] }))),
            recycles: RefCell::default(),
            recycle_answer: RefCell::new(Some((200, json!({ "recycled": 0, "deferred": 0 })))),
            forks: RefCell::default(),
            fork_answer: RefCell::default(),
            drop_fork_answer: Cell::default(),
            drop_fork_uncreated: Cell::default(),
            fork_children: RefCell::default(),
            confirm_answer: RefCell::default(),
            hold_forks: RefCell::default(),
            requests: Signals::default(),
        }
    }

    fn serve(self: &Rc<Self>, req: &IncomingMessage, res: &ServerResponse) {
        let (host, url) = (self.clone(), req.url());
        res.once_finish(move || host.requests.emit(&url));
        let (host, req, res) = (self.clone(), req.clone(), res.clone());
        rt::spawn(async move {
            // A request the daemon tore down is never answered.
            match host.answer(&req).await {
                Ok(Some((status, body))) => {
                    res.write_head(status, [("content-type", "application/json")]).unwrap().end_with(stringify(&body));
                }
                Ok(None) => req.socket().unwrap().destroy(),
                Err(_) => {}
            }
        })
        .detach();
    }

    /// `None` drops the connection.
    async fn answer(&self, req: &IncomingMessage) -> Result<Option<HostAnswer>> {
        let (method, url) = (req.method(), req.url());
        let path = url.split('?').next().unwrap();
        let segments: Vec<&str> = path.split('/').skip(1).collect();
        if let ("POST", ["threads", _, "attachments"]) = (method.as_str(), segments.as_slice()) {
            if let Some(on_upload) = self.on_upload.borrow().clone() {
                on_upload(req);
            }
            if let Some(refusal) = self.refuse_upload.borrow().clone() {
                return Ok(Some(refusal));
            }
            let _ = req.on_data(|_| ());
            req.once(Event::End).await?;
            return Ok(Some(self.refuse_upload_after_body.borrow().clone().unwrap_or((200, json!({})))));
        }
        let text = req.collect_text().await?;
        let body = || json::parse(&text).unwrap_or(Value::Null);
        let answer = match (method.as_str(), segments.as_slice()) {
            (_, ["health"]) => {
                let mut health = json!({
                    "ok": true,
                    "protocolVersion": 1,
                    "hostInstanceId": "host-1",
                    "liveThreadIds": [],
                    "activeTurnThreadIds": [],
                    "pid": 111,
                    "startedAt": "2026-09-21T00:00:00.000Z"
                });
                health.as_object_mut().unwrap().extend(self.health.borrow().as_object().unwrap().clone());
                (200, health)
            }
            ("POST", ["goals", "hold"]) => {
                self.hold_requests.borrow_mut().push(HoldRequest {
                    body: text.clone(),
                    content_type: req.header("content-type"),
                    authorization: req.header("authorization"),
                });
                self.hold_answer.borrow().clone()
            }
            ("GET", ["threads", id, "thread"]) => self.snapshots.borrow().get(*id).cloned().unwrap_or((200, json!({}))),
            ("POST", ["threads", id, "session", "stop"]) => {
                self.session_stops.borrow_mut().push(((*id).to_owned(), body()));
                (200, json!({ "seq": 7 }))
            }
            ("POST", ["opencode", "recycle-idle"]) => {
                self.recycles.borrow_mut().push(body());
                return Ok(self.recycle_answer.borrow().clone());
            }
            ("POST", ["goals", "resume-sessions"]) => {
                self.resume_requests.borrow_mut().push(body());
                self.resume_answer.borrow().clone()
            }
            ("POST", ["providers", adapter, "refresh"]) => {
                self.refreshes.borrow_mut().push((*adapter).to_owned());
                (200, json!({ "changed": true }))
            }
            ("POST", ["threads"]) => {
                self.created.borrow_mut().push(body());
                if self.drop_create.get() {
                    return Ok(None);
                }
                self.refuse.borrow().clone().unwrap_or((200, json!({})))
            }
            ("POST", ["threads", parent_id, "fork"]) => return Ok(self.fork(parent_id, body()).await),
            ("POST", ["threads", id, "identity"]) => {
                self.identities.borrow_mut().push(((*id).to_owned(), body()));
                self.refuse_identity.borrow().clone().unwrap_or((200, json!({ "seq": 42 })))
            }
            _ => (200, json!({})),
        };
        Ok(Some(answer))
    }

    async fn fork(&self, parent_id: &str, request: Value) -> Option<HostAnswer> {
        let confirm_only = request["confirmOnly"] == true;
        let held_back = self.hold_forks.borrow().clone().filter(|_| !confirm_only);
        if let Some((entered, release)) = held_back {
            entered.resolve(());
            release.promise().await;
        }
        let id = request["threadId"].as_str().unwrap().to_owned();
        self.forks.borrow_mut().push((parent_id.to_owned(), request.clone()));
        if self.drop_fork_uncreated.take() {
            return None;
        }
        let held = self.fork_children.borrow().get(&id).cloned();
        let created = |lineage: &Value| (200, json!({ "head": { "id": id, "lineage": lineage }, "strategy": "native", "lineage": lineage }));
        if confirm_only {
            let truth = || match &held {
                Some(lineage) => created(lineage),
                None => (404, json!({ "error": { "code": "THREAD_NOT_FOUND", "message": format!("Thread '{id}' was not found.") } })),
            };
            return Some(self.confirm_answer.borrow().clone().unwrap_or_else(truth));
        }
        let message_id = request["fork"].get("messageId").cloned().unwrap_or_else(|| "m".into());
        let lineage = held.unwrap_or_else(|| {
            json!({
                "parentThreadId": parent_id,
                "relation": "fork",
                "forkedFrom": { "messageId": message_id, "turnId": "t1" },
                "createdAt": "2026-10-14T00:00:00.000Z"
            })
        });
        let answer = self.fork_answer.borrow().clone().unwrap_or_else(|| created(&lineage));
        let dropped = self.drop_fork_answer.take();
        if (answer.0 < 400 && answer.1.get("head").is_some()) || dropped {
            self.fork_children.borrow_mut().insert(id, lineage);
        }
        (!dropped).then_some(answer)
    }

    /// The body of the fork asked `index`-th.
    pub fn fork_body(&self, index: usize) -> Value {
        self.forks.borrow()[index].1.clone()
    }
    pub fn last_fork(&self) -> Value {
        self.forks.borrow().last().unwrap().1.clone()
    }
    /// The id of the thread the fork asked `index`-th was to make.
    pub fn fork_id(&self, index: usize) -> String {
        self.fork_body(index)["threadId"].as_str().unwrap().to_owned()
    }
    pub fn last_created(&self) -> Value {
        self.created.borrow().last().unwrap().clone()
    }
}

/// No host is ever killed or spawned.
struct AdoptOnlyTmux;
#[async_trait(?Send)]
impl SupervisorTmux for AdoptOnlyTmux {
    async fn has_service_session(&self, _name: &str) -> Result<bool> {
        Ok(false)
    }
    async fn kill_service_session(&self, _name: &str) -> Result<()> {
        Err(Error::new("the fixture must never kill a host"))
    }
    async fn new_service_session(&self, _opts: NewServiceSessionOptions) -> Result<()> {
        Err(Error::new("the fixture must adopt the fake host"))
    }
}

/// The types of what was published.
struct Broadcasts(Rc<Signals>);
impl SummaryBroadcaster for Broadcasts {
    fn publish(&self, _channel: &str, r#type: &str, _payload: Value) {
        self.0.emit(r#type);
    }
}

/// What the service logged.
#[derive(Default)]
struct Lines {
    logged: RefCell<Vec<String>>,
    added: Signals,
}
impl Logger for Lines {
    fn log(&self, line: &str) {
        self.logged.borrow_mut().push(line.to_owned());
        self.added.emit("line");
    }
}

struct NoPush;
#[async_trait(?Send)]
impl SummaryPush for NoPush {
    async fn notify_structural(&self, _session: &SessionSummary, _type: ChatPushType) {}
}

#[derive(Default)]
pub struct Options {
    /// A daemon that has not found its host yet: no adoption, so no token, and every host call is refused before anything is sent.
    pub no_adopt: bool,
    /// Set before boot adoption, which is the first thing to read `/health`.
    pub health: Option<Value>,
    pub hold_answer: Option<HostAnswer>,
    /// The agent pages' browser; none by default.
    pub html_preview: Option<Rc<dyn HtmlPageRenderer>>,
    /// More registry entries (a continuation in another agent).
    pub extra_entries: Vec<Value>,
    /// The working tree a continuation hands over.
    pub git_status_short: Option<Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<String>>>>,
    /// The service's clock (a fork reconcile's backoff).
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

pub struct Fixture {
    dir: TempDir,
    server: Server,
    pub host: Rc<FakeHost>,
    options: AgentChatServiceOptions,
    service: RefCell<Rc<AgentChatService>>,
    launch_for: Rc<RefCell<LaunchFor>>,
    accounts: Rc<RefCell<Vec<AgentAccount>>>,
    /// The types broadcast.
    pub broadcasts: Rc<Signals>,
    lines: Rc<Lines>,
}

impl Fixture {
    pub async fn new(entry: Value, launch: Option<ChatLaunchEnv>) -> Self {
        Self::with(entry, launch, Options::default()).await
    }
    pub async fn with(entry: Value, launch: Option<ChatLaunchEnv>, options: Options) -> Self {
        let dir = temp_dir("orq-chat-service-");
        // The REAL paths, so boot adoption probes the fake host rather than deciding nothing is listening and spawning one. No host process is ever
        // started here: the tmux boundary above refuses any attempt to start one.
        fs::mkdir(&dir.join("daemon"), MkdirOptions::RECURSIVE).await.unwrap();
        let token_path = agent_host_token_path(dir.path(), 0);
        fs::write_file(&token_path, "test-token\n").await.unwrap();
        fs::chmod(&token_path, 0o600).await.unwrap();
        let hold_answer = options.hold_answer.unwrap_or((200, json!({ "heldThreadIds": [] })));
        let host = Rc::new(FakeHost::new(options.health.unwrap_or_else(|| json!({})), hold_answer));
        let serving = host.clone();
        let server = create_server(move |req, res| serving.serve(req, res));
        // The real host's timeouts: none. A connection closes only when one end tears it down.
        server.set_keep_alive_timeout(0);
        server.set_headers_timeout(0);
        server.set_request_timeout(0);
        server.listen(agent_host_socket_path(dir.path(), "linux", 0).as_str()).await.unwrap();

        let entries: Vec<RegistryEntry> = [vec![entry], options.extra_entries].concat().into_iter().map(|entry| from_value(entry).unwrap()).collect();
        let launch_for: Rc<RefCell<LaunchFor>> = Rc::new(RefCell::new(Rc::new(move |_| launch.clone())));
        let accounts: Rc<RefCell<Vec<AgentAccount>>> = Rc::default();
        let broadcasts: Rc<Signals> = Rc::default();
        let lines: Rc<Lines> = Rc::default();
        let (launches, listed) = (launch_for.clone(), accounts.clone());
        let (config_file, trusted_root) = (dir.join(".claude.json"), dir.join("ws"));
        let options = AgentChatServiceOptions {
            base_dir: dir.path().into(),
            now: options.now,
            daemon_socket_path: None,
            daemon_dir: dir.join("daemon"),
            platform: "linux".into(),
            cwd: dir.path().into(),
            session_path: "/usr/bin".into(),
            env: Env::default(),
            tmux: Some(Rc::new(AdoptOnlyTmux)),
            broadcaster: Rc::new(Broadcasts(broadcasts.clone())),
            push: Rc::new(NoPush),
            registry_entry: Rc::new(move |ref_id| entries.iter().find(|entry| entry.id == ref_id).cloned()),
            resolve_launch_env: Rc::new(move |_, ctx| {
                let launch_for = launches.borrow().clone();
                let launch = launch_for(ctx.account_id.as_deref());
                Box::pin(async move { Ok(launch) })
            }),
            system_claude_config_file: Rc::new(move || config_file.clone()),
            // The real confinement lives in `daemon_index` (realpath, inside the fs root); here the sandbox is `<appdir>/ws`, so a path outside it
            // answers `None`.
            resolve_trusted_project_dir: Rc::new(move |project_path| {
                let resolved = rt::path::resolve(&[&project_path]);
                let inside = resolved == trusted_root || resolved.starts_with(&format!("{trusted_root}/"));
                Box::pin(async move { Ok(inside.then_some(resolved)) })
            }),
            local_images: None,
            send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("no attachment is sent here")) })),
            html_preview: options.html_preview,
            list_managed_accounts: Some(Rc::new(move || AgentAccountsResponse {
                accounts: listed.borrow().clone(),
                ..AgentAccountsResponse::default()
            })),
            session_profiles: None,
            boxes: None,
            git_status_short: options.git_status_short,
            logger: Some(lines.clone()),
        };
        let service = RefCell::new(AgentChatService::new(options.clone()));
        Self { dir, server, host, options, service, launch_for, accounts, broadcasts, lines }
    }
    /// The daemon's boot, which adopts the host.
    pub async fn adopt(self) -> Self {
        self.service().init().await.unwrap();
        self
    }

    /// Once the service has logged a line holding `text`, before this call or after it.
    pub async fn logged(&self, text: &str) {
        while !self.lines.logged.borrow().iter().any(|line| line.contains(text)) {
            self.lines.added.once("line").await;
        }
    }

    pub fn service(&self) -> Rc<AgentChatService> {
        self.service.borrow().clone()
    }
    pub fn appdir(&self) -> &str {
        self.dir.path()
    }
    /// `<appdir>/<relative>`.
    pub fn path(&self, relative: &str) -> String {
        join(&[self.appdir(), relative])
    }
    /// What an account launches with from now on.
    pub fn set_launch(&self, launch_for: impl Fn(Option<&str>) -> Option<ChatLaunchEnv> + 'static) {
        self.launch_for.replace(Rc::new(launch_for));
    }
    /// The managed accounts, `(id, agent)`: the family gate reads them.
    pub fn set_accounts(&self, accounts: &[(&str, &str)]) {
        self.accounts.replace(accounts.iter().map(|(id, agent)| from_value(json!({ "id": id, "agent": agent, "label": id })).unwrap()).collect());
    }

    pub async fn create(&self, request: Value, order: i64) -> Result<SessionSummary> {
        self.service().create_session(CreateAgentChatRequest::from_body(&request), order).await
    }
    /// A chat of `ref_id` in `/w/p`, `fields` over its request.
    pub async fn chat(&self, ref_id: &str, fields: Value, order: i64) -> Result<SessionSummary> {
        let mut request = json!({ "kind": "agent-chat", "refId": ref_id, "projectPath": "/w/p" });
        request.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        self.create(request, order).await
    }
    pub async fn fork(&self, parent_id: &str, request: Value, order: i64) -> Result<ForkSessionResponse> {
        self.service().fork_session(parent_id, request, order).await
    }

    /// The tab records as a restarted daemon reads them off `sessions.json`.
    pub fn reread(&self) -> Vec<SessionRecord> {
        parse_sessions_config(&json!({ "version": 1, "sessions": self.service().chat.records() })).unwrap().sessions
    }
    /// Another service over what this one persisted.
    pub async fn restart(&self) {
        let (records, deletes) = (self.reread(), self.service().chat.pending_thread_deletes());
        self.service().stop().await;
        let service = AgentChatService::new(self.options.clone());
        service.chat.adopt(&records);
        service.chat.adopt_pending_deletes(&deletes);
        self.service.replace(service.clone());
        service.init().await.unwrap();
    }

    pub async fn cleanup(self) {
        self.service().stop().await;
        // An upload a test left open would otherwise hold `close` forever.
        self.server.close_all_connections();
        self.server.close().await.unwrap();
    }
}

/// The refusal is a [`ChatSessionError`] with this code.
#[track_caller]
pub fn refused<T>(outcome: Result<T>, code: &str) -> Error {
    let error = outcome.err().expect("refused");
    assert!(error.is::<ChatSessionError>(), "{error:?}");
    assert_eq!(error.code(), Some(code), "{error:?}");
    error
}
/// It failed, and its message says `text`.
#[track_caller]
pub fn rejects<T>(outcome: Result<T>, text: &str) {
    let error = outcome.err().expect("rejected");
    assert!(error.message().contains(text), "{error:?}");
}

/// The launch of an account over `env`.
pub fn launch(env: &[(&str, &str)], unset: &[&str], account_id: Option<&str>) -> ChatLaunchEnv {
    ChatLaunchEnv {
        env: env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect(),
        unset: unset.iter().map(|name| (*name).to_owned()).collect(),
        account_id: account_id.map(str::to_owned),
        server_pool: None,
    }
}

/// `value` as JSON has it.
pub fn js(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}
