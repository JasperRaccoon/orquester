//! Port of apps/daemon/src/auth/routes.test.ts
//!
//! The remote transport's auth end to end through `create_server`: login (success, wrong password, throttling), the bearer accepted on HTTP,
//! `/ws`, the download's `?token=` and `/mcp`, and the legacy `base64("<user>:<bcrypt hash>")` credential refused on each; logout, the
//! management routes, the password retype check, and revocation closing open streams. Then the login second factor: challenges, codes used
//! once, the code lockouts (and that none of them touches a signed-in owner), enabling, the management routes' proofs, API-token minting, and
//! failing closed.
use crate::support::{FakeSessions, LOCAL, REMOTE, USERNAME, config, q, server_with, session};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse, LogStream, Payload};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_2::agent_chat::host_client::{HostClient, HostJsonInit, HostJsonResponse, HostOpenInit, HostStream};
use orq_agent_chat_3::agent_chat::proxy_routes::AgentChatRouteDeps;
use orq_agent_chat_3::agent_chat::visual_urls::VisualUrlSigner;
use orq_agent_chat_5::agent_chat::service::UploadAttachmentQuery;
use orq_api_3::api_pkg::storage::storage_routes;
use orq_api_5::api_pkg::{
    AuthIssuedTokenResponse, AuthSecondFactorStatusResponse, SPEECH_SOCKET, SpeechModel, SpeechOptions, auth_routes, auth_session_path,
    is_second_factor_challenge,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentVisualUrlResponse, HtmlRenderReference, agent_chat_routes};
use orq_auth_1::auth::second_factor::{SecondFactorEnableResult, SecondFactorStore, SecondFactorStoreOptions};
use orq_auth_1::auth::sessions::{AuthSessionStore, AuthSessionStoreOptions};
use orq_auth_1::auth::testing::authenticator_code;
use orq_auth_1::auth::totp::generate_totp_secret;
use orq_config_3::config_pkg::auth_sessions::AuthSessionKind;
use orq_config_3::config_pkg::{ConfigVars, DaemonConfig};
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse};
use orq_html_preview_1::plugins::plugins_service::{PluginsService, PluginsServiceOptions};
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use orq_root_3::broadcaster::{Broadcaster, Sink};
use orq_root_3::speech::engine::{SpeechRecording, SpeechSessions};
use orq_root_3::speech::models::SpeechProgress;
use orq_root_5::push::{PushService, PushServiceOptions};
use orq_root_5::build_info::BuildInfo;
use orq_root_7::daemon_index::{AgentChatRoutes, EventBus, ResolvedPaths, Services};
use rt::abort::{AbortController, AbortSignal};
use rt::console::{Logger, silent};
use rt::events::Subscription;
use rt::fetch::RequestInit;
use rt::json::Value;
use rt::promise::after_microtasks;
use rt::stream::{PassThrough, Readable};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Promise, Result, bcrypt, fs};
use serde_json::json;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, WebSocket};

const PASSWORD: &str = "correct horse battery";
const FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const MINUTE: i64 = 60 * 1000;

/// Cost 4: the real cost (12) would only slow the suite down.
fn password_hash() -> String {
    thread_local!(static HASH: String = bcrypt::hash_sync(PASSWORD, 4).unwrap());
    HASH.with(Clone::clone)
}
fn legacy() -> String {
    rt::base64::encode(format!("{USERNAME}:{}", password_hash()))
}

/// Resolves once the event stream has registered its sink, and once it has removed it.
#[derive(Default)]
struct WatchedBus {
    bus: Rc<Broadcaster>,
    added: Deferred<()>,
    removed: Deferred<()>,
}
impl EventBus for WatchedBus {
    fn broadcaster(self: Rc<Self>) -> Rc<Broadcaster> {
        self.bus.clone()
    }
    fn add(&self, _: Rc<dyn Sink>) {
        self.added.resolve(());
    }
    fn remove(&self, _: &Rc<dyn Sink>) {
        self.removed.resolve(());
    }
    fn publish(&self, _: &str, _: &str, _: Value) {}
}

struct Harness {
    config: Rc<RefCell<DaemonConfig>>,
    resolved: Rc<ResolvedPaths>,
    services: Rc<Services>,
    log: LogStream,
    store: Rc<AuthSessionStore>,
    remote: Fastify,
    local: OnceCell<Fastify>,
    bus: Rc<WatchedBus>,
    _root: TempDir,
}

async fn harness() -> Harness {
    harness_with(Services::default(), Rc::new(|_| {}), AuthSessionStoreOptions::default()).await
}
async fn harness_with(extra: Services, log: LogStream, sessions: AuthSessionStoreOptions) -> Harness {
    let temp = temp_dir("orquester-auth-routes-");
    let root = temp.path().to_owned();
    let workspaces = temp.join("workspaces");
    let mut config = config();
    config.workspaces_dir = workspaces.clone();
    config.transports.http.password_hash = Some(password_hash());
    let store = AuthSessionStore::new(sessions);
    store.sync_password(Some(&password_hash())).await;
    let bus = Rc::new(WatchedBus::default());
    let services = Services {
        auth_sessions: Some(store.clone()),
        broadcaster: Some(bus.clone()),
        plugins: Some(plugins(&root, &workspaces)),
        build_info: Some(BuildInfo { version: None, commit: None }),
        sessions: Some(extra.sessions.clone().unwrap_or_else(|| Rc::new(FakeSessions::default()))),
        ..extra
    };
    let resolved = ResolvedPaths {
        base_dir: root.clone(),
        daemon_dir: root.clone(),
        config_path: format!("{root}/daemon.json"),
        workspaces_dir: RefCell::new(workspaces.clone()),
        workspaces_meta_file: format!("{root}/workspaces.json"),
        fs_root: RefCell::new(workspaces),
        logs_dir: RefCell::new(format!("{root}/logs")),
        vars: ConfigVars { user: "test".into(), userhome: root.clone(), cwd: root.clone(), appdir: root },
        ..ResolvedPaths::default()
    };
    let (config, resolved, services) = (Rc::new(RefCell::new(config)), Rc::new(resolved), Rc::new(services));
    let remote = server_with(config.clone(), resolved.clone(), log.clone(), services.clone(), REMOTE);
    Harness { config, resolved, services, log, store, remote, local: OnceCell::new(), bus, _root: temp }
}
/// The built-in plugins, all off: nothing is installed or preloaded.
fn plugins(root: &str, workspaces: &str) -> Rc<PluginsService> {
    let workspaces = workspaces.to_owned();
    PluginsService::new(PluginsServiceOptions {
        write_preload: Some(Rc::new(|_, _| Box::pin(async { Ok(()) }))),
        set_session_preload: Some(Rc::new(|_| {})),
        logger: Some(silent()),
        ..PluginsServiceOptions::new(root, Rc::new(move || workspaces.clone()), Rc::new(|_, _| Box::pin(async { Ok(()) })))
    })
    .unwrap()
}

impl Harness {
    fn local(&self) -> &Fastify {
        self.local.get_or_init(|| server_with(self.config.clone(), self.resolved.clone(), self.log.clone(), self.services.clone(), LOCAL))
    }
    async fn login_as(&self, username: &str, password: &str, ip: &str) -> InjectResponse {
        let request = Inject::post(auth_routes::LOGIN).remote_address(ip).header("user-agent", FIREFOX);
        self.remote.inject(request.json(&json!({ "username": username, "password": password }))).await.unwrap()
    }
    async fn login(&self, password: &str, ip: &str) -> InjectResponse {
        self.login_as(USERNAME, password, ip).await
    }
    /// A device session from the password alone (no second factor).
    async fn signed_in(&self, ip: &str) -> AuthIssuedTokenResponse {
        self.login(PASSWORD, ip).await.json_as().unwrap()
    }
    /// The status `GET /api/info` answers this bearer.
    async fn info(&self, token: &str) -> i64 {
        self.get("/api/info", token).await.status_code
    }
    async fn get(&self, url: &str, token: &str) -> InjectResponse {
        self.remote.inject(Inject::get(url).header("authorization", format!("Bearer {token}"))).await.unwrap()
    }
    async fn post(&self, url: &str, token: &str, payload: Value) -> InjectResponse {
        self.remote.inject(Inject::post(url).header("authorization", format!("Bearer {token}")).json(&payload)).await.unwrap()
    }
    async fn local_post(&self, url: &str, payload: Value) -> InjectResponse {
        self.local().inject(Inject::post(url).json(&payload)).await.unwrap()
    }
    /// Listens on a loopback port.
    async fn listen(&self) -> u16 {
        self.remote.listen((0, "127.0.0.1")).await.unwrap();
        self.remote.server().port()
    }
    async fn close(self) {
        self.remote.close().await.unwrap();
        if let Some(local) = self.local.get() {
            local.close().await.unwrap();
        }
    }
}

fn socket(port: u16, token: &str) -> WebSocket {
    WebSocket::new(&format!("ws://127.0.0.1:{port}/ws?token={}", q(token)), ClientOptions::default()).unwrap()
}
fn code_of(response: &InjectResponse) -> Value {
    response.json().unwrap()["code"].clone()
}
/// `[json().code, json().field]`.
fn refusal(response: &InjectResponse) -> (Value, Value) {
    let body = response.json().unwrap();
    (body["code"].clone(), body["field"].clone())
}

/// auth info discloses no salt; login mints a working token and the stored hash is no bearer
#[rt::test]
async fn auth_info_discloses_no_salt_and_login_mints_a_working_token() {
    let h = harness().await;
    let info = h.remote.inject(Inject::get(auth_routes::INFO)).await.unwrap().json().unwrap();
    assert_eq!(info, json!({ "authRequired": true, "requiresUsername": true }));

    let res = h.login(PASSWORD, "203.0.113.1").await;
    assert_eq!(res.status_code, 200);
    let issued: AuthIssuedTokenResponse = res.json_as().unwrap();
    assert!(issued.token.starts_with("orq_"));
    assert_eq!(issued.session.label, "Firefox on Linux");
    assert_eq!(res.json().unwrap()["session"]["kind"], "device");
    assert_eq!(h.info(&issued.token).await, 200);

    assert_eq!(h.info(&legacy()).await, 401, "the legacy base64(user:hash) credential");
    assert_eq!(h.info(&password_hash()).await, 401, "the bare hash");
    assert_eq!(h.remote.inject(Inject::get("/api/info")).await.unwrap().status_code, 401);
    h.close().await;
}

/// a wrong password or username is refused, and repeated guesses lock the IP out
#[rt::test]
async fn a_wrong_password_or_username_is_refused_and_repeated_guesses_lock_the_ip_out() {
    let h = harness().await;
    let wrong_user = h.login_as("someone", PASSWORD, "203.0.113.9").await;
    assert_eq!(wrong_user.status_code, 401);
    assert_eq!(code_of(&wrong_user), "INVALID_CREDENTIALS");

    let ip = "203.0.113.2";
    // Every guess counts: no burst collapse at the login route.
    for guess in 0..5 {
        assert_eq!(h.login(&format!("wrong-{guess}"), ip).await.status_code, 401);
    }
    let locked = h.login(PASSWORD, ip).await;
    assert_eq!(locked.status_code, 429, "even the right password waits out the lockout");
    assert!(locked.header("retry-after").unwrap().parse::<i64>().unwrap() > 0);
    assert_eq!(h.login(PASSWORD, "203.0.113.3").await.status_code, 200, "another IP is unaffected");
    assert_eq!(h.login("", "203.0.113.4").await.status_code, 400);
    h.close().await;
}

/// the download's ?token= and /mcp accept a session token and refuse the legacy credential
#[rt::test]
async fn the_downloads_query_token_and_mcp_accept_a_session_token_and_refuse_the_legacy_credential() {
    let h = harness().await;
    let token = h.signed_in("203.0.113.1").await.token;
    let legacy = legacy();

    let by_query = async |url: String| h.remote.inject(Inject::get(url)).await.unwrap().status_code;
    let download = |credential: &str| format!("/api/fs/download?p=Lw&token={}", q(credential));
    assert_eq!(by_query(download(&legacy)).await, 401);
    assert_ne!(by_query(download(&token)).await, 401);
    // The storage view's download has the same allowance, and only it, not its sibling routes.
    let storage = |path: &str, credential: &str| format!("{path}?path=%2F&token={}", q(credential));
    assert_eq!(by_query(storage(storage_routes::DOWNLOAD, &legacy)).await, 401);
    assert_ne!(by_query(storage(storage_routes::DOWNLOAD, &token)).await, 401);
    assert_eq!(by_query(storage(storage_routes::TREE, &token)).await, 401);

    assert_eq!(h.get("/mcp", &legacy).await.status_code, 401);
    assert_eq!(h.get("/mcp", &token).await.status_code, 405, "past the bearer hook: /mcp is POST-only");
    // An API token made for an external MCP client.
    let created = h.post(auth_routes::TOKENS, &token, json!({ "label": "Claude Code on laptop", "password": PASSWORD })).await;
    assert_eq!(created.status_code, 200);
    let api = created.json().unwrap();
    assert_eq!(api["session"]["kind"], "api");
    assert_eq!(api["session"]["expiresAt"], Value::Null);
    assert_eq!(h.get("/mcp", api["token"].as_str().unwrap()).await.status_code, 405);
    h.close().await;
}

/// /ws accepts a session token, refuses the legacy credential, and closes when the session is revoked
#[rt::test]
async fn ws_accepts_a_session_token_refuses_the_legacy_credential_and_closes_on_revocation() {
    let h = harness().await;
    let issued = h.signed_in("203.0.113.1").await;
    let port = h.listen().await;
    assert_eq!(socket(port, &legacy()).closed().await.0, 1008);

    let client = socket(port, &issued.token);
    client.opened().await.unwrap();
    let closed = client.closed();
    assert!(h.store.revoke(&issued.session.id).await.unwrap());
    assert_eq!(closed.await.0, 1008);
    h.close().await;
}

#[derive(Clone, Debug, PartialEq)]
enum Heard {
    Language(String),
    Samples(Vec<f32>),
    Finish,
}
/// A speech engine that hears everything as the same words.
#[derive(Clone, Default)]
struct Speech {
    calls: Rc<RefCell<Vec<Heard>>>,
    signals: Rc<RefCell<Vec<AbortSignal>>>,
}
#[async_trait(?Send)]
impl SpeechSessions for Speech {
    async fn prepare(self: Rc<Self>, _: SpeechModel, _: bool, _: bool, _: AbortSignal, _: SpeechProgress) -> Result<()> {
        unreachable!("no model is prepared here")
    }
    async fn start(self: Rc<Self>, options: SpeechOptions, signal: AbortSignal) -> Result<Rc<dyn SpeechRecording>> {
        self.calls.borrow_mut().push(Heard::Language(rt::json::to_value(&options.language).as_str().unwrap().to_owned()));
        self.signals.borrow_mut().push(signal);
        Ok(self)
    }
}
#[async_trait(?Send)]
impl SpeechRecording for Speech {
    async fn feed(&self, pcm: Vec<f32>) -> Result<Option<String>> {
        self.calls.borrow_mut().push(Heard::Samples(pcm));
        Ok(Some("Hola".into()))
    }
    async fn finish(&self) -> Result<String> {
        self.calls.borrow_mut().push(Heard::Finish);
        Ok("Hola mundo".into())
    }
}

/// dictation requires a session, drains audio before finish and releases the mic stream on revocation
#[rt::test]
async fn dictation_requires_a_session_drains_audio_before_finish_and_ends_on_revocation() {
    let speech = Rc::new(Speech::default());
    let h = harness_with(Services { speech: Some(speech.clone()), ..Services::default() }, Rc::new(|_| {}), AuthSessionStoreOptions::default()).await;
    let issued = h.signed_in("203.0.113.1").await;
    let url = format!("ws://127.0.0.1:{}{SPEECH_SOCKET}", h.listen().await);
    assert_eq!(WebSocket::new(&url, ClientOptions::default()).unwrap().closed().await.0, 1008);

    let connect = async || {
        let client = WebSocket::new(&format!("{url}?token={}", q(&issued.token)), ClientOptions::default()).unwrap();
        client.opened().await.unwrap();
        client.send(r#"{"type":"start","language":"auto","filterSilence":true,"cpuOnly":false,"model":"nemotron"}"#).unwrap();
        let (ready, _) = client.next_message().await.unwrap();
        assert_eq!(rt::json::parse(std::str::from_utf8(&ready).unwrap()).unwrap()["type"], "ready");
        client
    };
    let client = connect().await;
    let messages: Rc<RefCell<Vec<Value>>> = Rc::default();
    let heard = messages.clone();
    client.on_message(move |data, _| heard.borrow_mut().push(rt::json::parse(std::str::from_utf8(data).unwrap()).unwrap()));
    client.send(vec![0u8, 64, 0, 128]).unwrap();
    client.send(r#"{"type":"finish"}"#).unwrap();
    client.closed().await;
    assert_eq!(*messages.borrow(), [json!({ "type": "ack", "preview": "Hola" }), json!({ "type": "result", "text": "Hola mundo" })]);
    assert_eq!(*speech.calls.borrow(), [Heard::Language("auto".into()), Heard::Samples(vec![0.5, -1.0]), Heard::Finish]);

    let live = connect().await;
    let closed = live.closed();
    let aborted = Deferred::new();
    let signal = speech.signals.borrow().last().unwrap().clone();
    let abort = aborted.clone();
    signal.on_abort(move |_| _ = abort.resolve(()));
    h.store.revoke(&issued.session.id).await.unwrap();
    assert_eq!(closed.await.0, 1008);
    aborted.promise().await;
    h.close().await;
}

/// a revoked token polling from the owner's IP locks out only invalid tokens; the owner's live session there keeps working
#[rt::test]
async fn a_revoked_token_polling_from_the_owners_ip_locks_out_only_invalid_tokens() {
    // The bearer throttle collapses failures within 2 s into one: the clock steps past that per poll.
    rt::time::mock_now(rt::date::parse("2026-11-22T10:00:00.000Z") as i64);
    let h = harness().await;
    let home = "198.51.100.30";
    let stale = h.signed_in(home).await;
    let owner = h.signed_in(home).await.token;
    assert!(h.store.revoke(&stale.session.id).await.unwrap());
    let poll = async |token: &str| {
        let request = Inject::get("/api/system/resources").remote_address(home).header("authorization", format!("Bearer {token}"));
        h.remote.inject(request).await.unwrap()
    };
    for _ in 0..5 {
        assert_eq!(poll(&stale.token).await.status_code, 401);
        rt::time::mock_now(rt::time::now_ms() + 2_000);
    }
    let locked = poll(&stale.token).await;
    assert_eq!(locked.status_code, 429, "the dead token's polls lock the IP");
    assert!(locked.header("retry-after").unwrap().parse::<i64>().unwrap() > 0);

    assert_eq!(poll(&owner).await.status_code, 200, "a live session from the same IP is not refused");
    assert_eq!(poll(&stale.token).await.status_code, 429, "the owner's request does not lift the lockout");
    let url = format!("ws://127.0.0.1:{}/ws?token={}", h.listen().await, q(&owner));
    let client = WebSocket::new(&url, ClientOptions { headers: [("x-forwarded-for", home)].into(), ..ClientOptions::default() }).unwrap();
    client.opened().await.unwrap();
    client.close();
    client.closed().await;
    h.close().await;
}

/// A long-lived GET as a client holds it: `terminated` settles when the daemon cuts it.
struct OpenStream {
    first_data: Promise<String>,
    terminated: Promise<()>,
    /// Aborts it from the client's side.
    leave: AbortController,
}
fn open_stream(port: u16, path: &str, token: &str) -> OpenStream {
    let leave = AbortController::new();
    let init = RequestInit { headers: [("authorization", format!("Bearer {token}"))].into(), signal: Some(leave.signal()), ..RequestInit::default() };
    let response = rt::fetch(format!("http://127.0.0.1:{port}{path}"), init);
    let got = Deferred::new();
    let first_data = got.promise();
    let terminated = rt::spawn(async move {
        let Ok(response) = response.await else { return };
        let Some(reader) = response.body().map(|body| body.get_reader().unwrap()) else { return };
        while let Ok(Some(chunk)) = reader.read().await {
            got.resolve(String::from_utf8(chunk.to_vec()).unwrap());
        }
    });
    OpenStream { first_data, terminated, leave }
}

/// revoking a session ends its open event stream
#[rt::test]
async fn revoking_a_session_ends_its_open_event_stream() {
    let h = harness().await;
    let responses: Rc<RefCell<Vec<rt::http::ServerResponse>>> = Rc::default();
    let seen = responses.clone();
    h.remote.on_request(move |request, reply| {
        if request.url() == "/events" {
            seen.borrow_mut().push(reply.raw().clone());
        }
        async { Ok(Payload::Undefined) }
    });
    let issued = h.signed_in("203.0.113.1").await;
    let stream = open_stream(h.listen().await, "/events", &issued.token);
    h.bus.added.promise().await;
    h.store.revoke(&issued.session.id).await.unwrap();
    let cut = responses.borrow().iter().any(|response| response.writable_ended() || response.destroyed());
    assert!(cut, "revocation ended the streaming response before returning");
    stream.terminated.await;
    h.bus.removed.promise().await;
    h.close().await;
}

/// Terminal sessions whose output stream the test drives; `scrollback` waits on `gate`.
struct Terminal {
    sessions: Rc<FakeSessions>,
    subscribed: Rc<Cell<i64>>,
    unsubscribed: Rc<Cell<i64>>,
    gate: Deferred<()>,
    scrollback_asked: Promise<()>,
}
fn terminal() -> Terminal {
    let (subscribed, unsubscribed): (Rc<Cell<i64>>, Rc<Cell<i64>>) = Default::default();
    let (gate, asked) = (Deferred::new(), Deferred::new());
    let (open, scrollback_asked) = (gate.promise(), asked.promise());
    let (on, off) = (subscribed.clone(), unsubscribed.clone());
    let sessions = Rc::new(FakeSessions {
        rows: vec![session(json!({ "id": "s1" }))],
        on_scrollback: Some(Rc::new(move || {
            asked.resolve(());
            let open = open.clone();
            Box::pin(async move {
                open.await;
                "replay\n".to_owned()
            })
        })),
        on_subscribe: Some(Rc::new(move || {
            on.set(on.get() + 1);
            let off = off.clone();
            Subscription::new(move || off.set(off.get() + 1))
        })),
        ..FakeSessions::default()
    });
    Terminal { sessions, subscribed, unsubscribed, gate, scrollback_asked }
}
async fn terminal_harness(terminal: &Terminal) -> Harness {
    let services = Services { sessions: Some(terminal.sessions.clone()), ..Services::default() };
    harness_with(services, Rc::new(|_| {}), AuthSessionStoreOptions::default()).await
}

/// revoking a session ends its terminal output stream
#[rt::test]
async fn revoking_a_session_ends_its_terminal_output_stream() {
    let terminal = terminal();
    terminal.gate.resolve(());
    let h = terminal_harness(&terminal).await;
    let issued = h.signed_in("203.0.113.1").await;
    let stream = open_stream(h.listen().await, "/api/sessions/s1/output", &issued.token);
    assert_eq!(stream.first_data.await, "replay\n");
    assert_eq!(terminal.subscribed.get(), 1);
    h.store.revoke(&issued.session.id).await.unwrap();
    stream.terminated.await;
    assert_eq!(terminal.unsubscribed.get(), 1, "the PTY subscription is released");
    h.close().await;
}

/// a stream that opens after its session was revoked is cut as it opens
#[rt::test]
async fn a_stream_that_opens_after_its_session_was_revoked_is_cut_as_it_opens() {
    let terminal = terminal();
    let h = terminal_harness(&terminal).await;
    let issued = h.signed_in("203.0.113.1").await;
    // Past the bearer hook, still capturing scrollback (before the route hijacks) when revoked.
    let stream = open_stream(h.listen().await, "/api/sessions/s1/output", &issued.token);
    terminal.scrollback_asked.clone().await;
    h.store.revoke(&issued.session.id).await.unwrap();
    terminal.gate.resolve(());
    stream.terminated.await;
    assert_eq!(terminal.unsubscribed.get(), terminal.subscribed.get(), "nothing stays subscribed");
    h.close().await;
}

/// a client that leaves while the scrollback is read keeps no terminal subscription
#[rt::test]
async fn a_client_that_leaves_while_the_scrollback_is_read_keeps_no_terminal_subscription() {
    let terminal = terminal();
    let h = terminal_harness(&terminal).await;
    let issued = h.signed_in("203.0.113.1").await;
    let port = h.listen().await;
    let left: Deferred<()> = Deferred::new();
    let gone = left.clone();
    h.remote.server().on_connection(move |socket| {
        let gone = gone.clone();
        socket.on_close(move || {
            gone.resolve(());
        });
    });
    let stream = open_stream(port, "/api/sessions/s1/output", &issued.token);
    terminal.scrollback_asked.clone().await;
    stream.leave.abort();
    left.promise().await;
    terminal.gate.resolve(());
    after_microtasks(16).await;
    assert_eq!(terminal.unsubscribed.get(), terminal.subscribed.get(), "nothing stays subscribed");
    h.close().await;
}

/// The chats' routes over an agent host that answers one open stream.
struct ChatStream {
    upstream: PassThrough,
    aborted: Rc<Cell<bool>>,
}
#[async_trait(?Send)]
impl HostClient for ChatStream {
    async fn open(&self, _: &str, _: &str, _: HostOpenInit) -> Result<HostStream> {
        let (aborted, upstream) = (self.aborted.clone(), self.upstream.as_readable().clone());
        let body = upstream.clone();
        let abort = Rc::new(move || {
            aborted.set(true);
            upstream.destroy();
        });
        Ok(HostStream { status: 200, body, abort })
    }
    async fn json(&self, _: &str, _: &str, _: Option<Value>, _: HostJsonInit) -> Result<HostJsonResponse> {
        unreachable!("no bounded call is made here")
    }
}
struct NoVisuals;
impl VisualUrlSigner for NoVisuals {
    fn mint(&self, _: &str, _: &str) -> AgentVisualUrlResponse {
        unreachable!("no page is signed here")
    }
    fn verify(&self, _: &str, _: &str, _: Option<&str>, _: Option<&str>) -> bool {
        false
    }
}
struct Chat(Rc<ChatStream>);
#[async_trait(?Send)]
impl ChatUploads for Chat {
    async fn upload_attachment(self: Rc<Self>, _: &str, _: UploadAttachmentQuery, _: Readable) -> Result<UploadAttachmentResponse> {
        unreachable!("no upload is made here")
    }
    async fn publish_html_render(self: Rc<Self>, _: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        unreachable!("no page is published here")
    }
    async fn preview_html_render(self: Rc<Self>, _: HtmlPreviewRequest) -> Result<HtmlPreview> {
        unreachable!("no page is previewed here")
    }
}
impl AgentChatRoutes for Chat {
    fn route_deps(self: Rc<Self>) -> Option<AgentChatRouteDeps> {
        Some(AgentChatRouteDeps {
            client: self.0.clone(),
            is_host_healthy: Rc::new(|| true),
            chat_session: Rc::new(|id| Some(session(json!({ "id": id, "kind": "agent-chat" })))),
            host_instance_id: None,
            agent_run_refusal: None,
            switch_account: Rc::new(|_, _| unreachable!("no account is switched here")),
            command_refusal: None,
            switch_profile: None,
            profile_catalog: None,
            restart_host: Rc::new(|| unreachable!("the host is not restarted here")),
            host_status: None,
            on_providers_changed: Rc::new(|_| {}),
            managed_accounts: None,
            attachment_path: Rc::new(|_, _| Box::pin(async { Ok(None) })),
            send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("no attachment is sent here")) })),
            visual_urls: Rc::new(NoVisuals),
            on_stop_command: None,
            before_stop_command: None,
            logger: None,
        })
    }
    fn protected_pids(&self) -> Result<Vec<i64>> {
        Ok(Vec::new())
    }
    fn has_chat(&self, _: &str) -> bool {
        true
    }
}

/// revoking a session ends its agent-chat event stream and the host subscription
#[rt::test]
async fn revoking_a_session_ends_its_agent_chat_event_stream_and_the_host_subscription() {
    let host = Rc::new(ChatStream { upstream: PassThrough::new(), aborted: Rc::default() });
    let services = Services { agent_chat: Some(Rc::new(Chat(host.clone()))), ..Services::default() };
    let h = harness_with(services, Rc::new(|_| {}), AuthSessionStoreOptions::default()).await;
    let issued = h.signed_in("203.0.113.1").await;
    let stream = open_stream(h.listen().await, &agent_chat_routes::events("t1"), &issued.token);
    host.upstream.write("{\"kind\":\"synchronized\",\"hostInstanceId\":\"h1\"}\n");
    assert!(stream.first_data.await.contains("synchronized"));
    h.store.revoke(&issued.session.id).await.unwrap();
    stream.terminated.await;
    assert!(host.aborted.get(), "the host subscription is cancelled too");
    h.close().await;
}

/// a login whose password changed while it was checked mints nothing
#[rt::test]
async fn a_login_whose_password_changed_while_it_was_checked_mints_nothing() {
    let h = harness().await;
    // The change already reached the sessions (they are bound to the new hash) while this login checked the old one.
    h.store.sync_password(Some(&bcrypt::hash_sync("the new password", 4).unwrap())).await;
    let res = h.login(PASSWORD, "203.0.113.1").await;
    assert_eq!(res.status_code, 401);
    assert_eq!(code_of(&res), "INVALID_CREDENTIALS");
    assert!(h.store.list(None).is_empty());
    h.close().await;
}

/// logout, list, revoke one and revoke-others
#[rt::test]
async fn logout_list_revoke_one_and_revoke_others() {
    let h = harness().await;
    let a = h.signed_in("203.0.113.5").await;
    let b = h.signed_in("203.0.113.6").await;
    let c = h.signed_in("203.0.113.7").await;
    let delete = async |id: &str| {
        let request = Inject::delete(auth_session_path(id)).header("authorization", format!("Bearer {}", a.token));
        h.remote.inject(request).await.unwrap().status_code
    };

    let listed = h.get(auth_routes::SESSIONS, &a.token).await;
    let body = listed.json().unwrap();
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3);
    let current: Vec<_> = sessions.iter().filter(|session| session["current"] == true).map(|session| session["id"].as_str().unwrap()).collect();
    assert_eq!(current, [a.session.id.as_str()], "this device");
    assert!(!listed.body().contains("orq_"), "no token in a listing");
    assert!(!listed.body().contains("tokenDigest"), "nor a digest");

    assert_eq!(delete(&b.session.id).await, 204);
    assert_eq!(h.info(&b.token).await, 401);
    assert_eq!(delete("missing").await, 404);

    let bare_post = async |url: &str| h.remote.inject(Inject::post(url).header("authorization", format!("Bearer {}", a.token))).await.unwrap();
    assert_eq!(bare_post(auth_routes::REVOKE_OTHERS).await.json().unwrap(), json!({ "revoked": 1 }));
    assert_eq!(h.info(&c.token).await, 401);
    assert_eq!(h.info(&a.token).await, 200);

    assert_eq!(bare_post(auth_routes::LOGOUT).await.status_code, 204);
    assert_eq!(h.info(&a.token).await, 401);
    assert_eq!(h.remote.inject(Inject::post(auth_routes::LOGOUT)).await.unwrap().status_code, 401, "logout needs a session");
    h.close().await;
}

/// a revocation the disk refuses is reported, and repeating it or a later one saves it
#[rt::test]
async fn a_revocation_the_disk_refuses_is_reported_and_repeating_it_or_a_later_one_saves_it() {
    let dir = temp_dir("orquester-auth-full-");
    // The sessions file's directory is a plain file: every write fails until it is gone.
    let blocker = dir.join("full");
    fs::write_file(&blocker, "").await.unwrap();
    let file = format!("{blocker}/auth-sessions.json");
    let sessions = AuthSessionStoreOptions { file: Some(file.clone()), logger: Some(silent()), ..Default::default() };
    let h = harness_with(Services::default(), Rc::new(|_| {}), sessions).await;
    let mine = h.signed_in("203.0.113.5").await;
    let stolen = h.signed_in("203.0.113.6").await;
    let bearer = format!("Bearer {}", mine.token);

    let revoke = async |id: &str| h.remote.inject(Inject::delete(auth_session_path(id)).header("authorization", bearer.clone())).await.unwrap();
    let saved = async || {
        let saved = rt::json::parse(&fs::read_file_to_string(&file).await.unwrap()).unwrap();
        saved["sessions"].as_array().unwrap().iter().map(|session| session["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };

    let refused = revoke(&stolen.session.id).await;
    assert_eq!((refused.status_code, code_of(&refused)), (500, "REVOCATION_NOT_SAVED".into()));
    assert_eq!(h.info(&stolen.token).await, 401, "refused all the same until a restart");

    fs::unlink(&blocker).await.unwrap();
    assert_eq!(revoke(&stolen.session.id).await.status_code, 204, "the same request saves it");
    assert_eq!(saved().await, [mine.session.id.as_str()], "the file no longer holds the revoked session");
    assert_eq!(revoke(&stolen.session.id).await.status_code, 404, "nothing is left to save");

    let other = h.signed_in("203.0.113.7").await;
    fs::rm(&blocker, fs::RmOptions::RECURSIVE_FORCE).await.unwrap();
    fs::write_file(&blocker, "").await.unwrap();
    assert_eq!(revoke(&other.session.id).await.status_code, 500);
    fs::unlink(&blocker).await.unwrap();
    let again = h.remote.inject(Inject::post(auth_routes::REVOKE_OTHERS).header("authorization", bearer.clone())).await.unwrap();
    assert_eq!((again.status_code, again.json().unwrap()), (200, json!({ "revoked": 0 })));
    assert_eq!(saved().await, [mine.session.id.as_str()], "a later revocation saves the owed one");
    h.close().await;
}

/// the password retype check answers ok/false without failing the session
#[rt::test]
async fn the_password_retype_check_answers_ok_or_false_without_failing_the_session() {
    let h = harness().await;
    let token = h.signed_in("203.0.113.1").await.token;
    let wrong = h.post(auth_routes::VERIFY_PASSWORD, &token, json!({ "password": "nope" })).await;
    assert_eq!(wrong.status_code, 200);
    assert_eq!(wrong.json().unwrap(), json!({ "ok": false }));
    let right = json!({ "password": PASSWORD });
    assert_eq!(h.post(auth_routes::VERIFY_PASSWORD, &token, right.clone()).await.json().unwrap(), json!({ "ok": true }));
    assert_eq!(h.remote.inject(Inject::post(auth_routes::VERIFY_PASSWORD).json(&right)).await.unwrap().status_code, 401);
    h.close().await;
}

/// changing the password signs every device out and keeps API tokens
#[rt::test]
async fn changing_the_password_signs_every_device_out_and_keeps_api_tokens() {
    // This case verifies password/session lifecycle with real bcrypt, without repeating its cost-12 work.
    let _salt = bcrypt::mock_gen_salt_sync(&bcrypt::gen_salt_sync(4));
    let h = harness().await;
    let device = h.signed_in("203.0.113.1").await;
    let api: AuthIssuedTokenResponse = h.local_post(auth_routes::TOKENS, json!({ "label": "ci" })).await.json_as().unwrap();
    assert_eq!(h.info(&api.token).await, 200);

    let change = json!({ "transports": { "http": { "enabled": false, "password": "a brand new password" } } });
    let saved = h.local().inject(Inject::put("/api/config/daemon").json(&change)).await.unwrap();
    assert_eq!(saved.status_code, 200, "{}", saved.body());
    assert_eq!(h.info(&device.token).await, 401);
    assert_eq!(h.info(&api.token).await, 200);
    assert_eq!(h.login(PASSWORD, "203.0.113.8").await.status_code, 401, "the old password no longer signs in");
    assert_eq!(h.login("a brand new password", "203.0.113.8").await.status_code, 200);
    h.close().await;
}

/// The request log, kept.
fn kept_log() -> (Rc<RefCell<String>>, LogStream) {
    let lines: Rc<RefCell<String>> = Rc::default();
    let log = lines.clone();
    (lines, Rc::new(move |line| log.borrow_mut().push_str(line)))
}

/// neither the password nor a token reaches the request log
#[rt::test]
async fn neither_the_password_nor_a_token_reaches_the_request_log() {
    let (text, log) = kept_log();
    let h = harness_with(Services::default(), log, AuthSessionStoreOptions::default()).await;
    let token = h.signed_in("203.0.113.1").await.token;
    h.remote.inject(Inject::get(format!("/api/fs/download?p=Lw&token={}", q(&token)))).await.unwrap();
    h.info(&token).await;
    assert!(text.borrow().contains("/api/fs/download"), "the requests were logged");
    assert!(!text.borrow().contains(&token) && !text.borrow().contains(&token[4..]), "no token in the log");
    assert!(!text.borrow().contains(PASSWORD), "no password in the log");
    h.close().await;
}

// --- Second factor ---

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

/// A harness whose second factor runs on a test clock, with the sign-in alerts captured (pushes and log warnings).
struct FactorHarness {
    h: Harness,
    time: Rc<Cell<i64>>,
    factor: Rc<SecondFactorStore>,
    secret: String,
    recovery_codes: Vec<String>,
    pushes: Rc<RefCell<Vec<String>>>,
    warnings: Rc<Warnings>,
    _push_dir: TempDir,
}
/// The factor is on before the server starts (its secret and recovery codes).
async fn factor_harness() -> FactorHarness {
    factor_harness_with(true, Rc::new(|_| {}), AuthSessionStoreOptions::default()).await
}
async fn factor_harness_with(enable: bool, log: LogStream, sessions: AuthSessionStoreOptions) -> FactorHarness {
    let time = Rc::new(Cell::new(rt::date::parse("2026-11-22T10:00:00.000Z") as i64));
    let clock = time.clone();
    let factor =
        SecondFactorStore::new(SecondFactorStoreOptions { now: Some(Rc::new(move || clock.get())), logger: Some(silent()), ..Default::default() });
    let secret = generate_totp_secret();
    let mut recovery_codes = Vec::new();
    if enable {
        let SecondFactorEnableResult::Codes(codes) = factor.enable(&secret, &authenticator_code(&secret, time.get())).await.unwrap() else {
            panic!("enabled")
        };
        recovery_codes = codes;
        // The enrolling code's step is used: the next code comes from the next step.
        time.set(time.get() + 30_000);
    }
    // The push service itself, without a device: its own clock leaps past the interval between two sign-in alerts, so every alert the routes
    // raise is seen.
    let push_dir = temp_dir("orquester-auth-push-");
    let pushes: Rc<RefCell<Vec<String>>> = Rc::default();
    let (pushed, leaps) = (pushes.clone(), Cell::new(0));
    let options = PushServiceOptions {
        now: Some(Rc::new(move || {
            leaps.set(leaps.get() + 24 * 60 * MINUTE);
            leaps.get()
        })),
        on_notification: Some(Rc::new(move |event| {
            pushed.borrow_mut().push(event.body.clone());
            Ok(())
        })),
        ..Default::default()
    };
    let warnings = Rc::new(Warnings::default());
    let services = Services {
        second_factor: Some(factor.clone()),
        push: Some(PushService::new(push_dir.join("push.json"), Some(silent()), options)),
        auth_logger: Some(warnings.clone()),
        ..Services::default()
    };
    let h = harness_with(services, log, sessions).await;
    FactorHarness { h, time, factor, secret, recovery_codes, pushes, warnings, _push_dir: push_dir }
}
impl FactorHarness {
    fn advance(&self, ms: i64) {
        self.time.set(self.time.get() + ms);
    }
    /// The current authenticator code; each call moves to a fresh step so none is a replay.
    fn fresh_code(&self) -> String {
        self.advance(30_000);
        authenticator_code(&self.secret, self.time.get())
    }
    /// The password from `ip`; the challenge it yields.
    async fn password_step(&self, ip: &str) -> String {
        let res = self.h.login(PASSWORD, ip).await;
        assert_eq!(res.status_code, 200);
        let body = res.json().unwrap();
        assert!(is_second_factor_challenge(&body), "a challenge, not a token");
        assert!(body.get("token").is_none());
        body["challenge"].as_str().unwrap().to_owned()
    }
    async fn code_step(&self, challenge: &str, code: &str, ip: &str) -> InjectResponse {
        let request = Inject::post(auth_routes::SECOND_FACTOR_LOGIN).remote_address(ip);
        self.h.remote.inject(request.json(&json!({ "challenge": challenge, "code": code }))).await.unwrap()
    }
    /// Password then `code`, both from `ip`.
    async fn both_steps(&self, code: &str, ip: &str) -> InjectResponse {
        let challenge = self.password_step(ip).await;
        self.code_step(&challenge, code, ip).await
    }
    /// Signs in with password + a fresh authenticator code from `ip`; the device token.
    async fn sign_in(&self, ip: &str) -> String {
        let code = self.fresh_code();
        let res = self.both_steps(&code, ip).await;
        assert_eq!(res.status_code, 200);
        let token = res.json_as::<AuthIssuedTokenResponse>().unwrap().token;
        assert!(token.starts_with("orq_"));
        token
    }
    /// `count` wrong codes on a new challenge from `ip`.
    async fn wrong_codes(&self, count: usize, ip: &str) {
        let challenge = self.password_step(ip).await;
        for _ in 0..count {
            assert_eq!(self.code_step(&challenge, "000000", ip).await.status_code, 401);
        }
    }
    /// The signed-in `owner` turns the factor off from `ip`.
    async fn turn_off(&self, owner: &str, ip: &str) {
        let proof = json!({ "password": PASSWORD, "code": self.fresh_code() });
        let request = Inject::post(auth_routes::SECOND_FACTOR_DISABLE).remote_address(ip).header("authorization", format!("Bearer {owner}"));
        assert_eq!(self.h.remote.inject(request.json(&proof)).await.unwrap().status_code, 204);
        assert!(!self.factor.is_enabled());
    }
}

/// with the factor on, the password yields a challenge; challenge + code yields a working token, once
#[rt::test]
async fn with_the_factor_on_the_password_yields_a_challenge_and_a_code_a_token_once() {
    let f = factor_harness().await;
    let ip = "198.51.100.1";
    let challenge = f.password_step(ip).await;
    let code = f.fresh_code();
    let res = f.code_step(&challenge, &code, ip).await;
    assert_eq!(res.status_code, 200);
    let issued = res.json().unwrap();
    assert_eq!(issued["session"]["kind"], "device");
    assert_eq!(issued["session"]["label"], "Firefox on Linux", "labelled from the user agent at the password step");
    assert_eq!(f.h.info(issued["token"].as_str().unwrap()).await, 200);

    let again = f.code_step(&challenge, &f.fresh_code(), ip).await;
    assert_eq!(code_of(&again), "CHALLENGE_EXPIRED", "a challenge is single use");
    let replay = f.both_steps(&code, ip).await;
    assert_eq!(replay.status_code, 401);
    assert_eq!(code_of(&replay), "INVALID_CODE", "a used code is refused");
    f.h.close().await;
}

/// a recovery code signs in once
#[rt::test]
async fn a_recovery_code_signs_in_once() {
    let f = factor_harness().await;
    let ip = "198.51.100.2";
    assert_eq!(f.both_steps(&f.recovery_codes[0].to_uppercase(), ip).await.status_code, 200);
    assert_eq!(code_of(&f.both_steps(&f.recovery_codes[0], ip).await), "INVALID_CODE");
    assert_eq!(f.both_steps(&f.recovery_codes[1], ip).await.status_code, 200);
    f.h.close().await;
}

/// wrong codes exhaust a challenge, re-entering the password does not reset the IP's code lockout, and the owner is told
#[rt::test]
async fn wrong_codes_exhaust_a_challenge_and_lock_the_ip_and_the_owner_is_told() {
    let f = factor_harness().await;
    let ip = "198.51.100.3";
    let first = f.password_step(ip).await;
    for _ in 0..4 {
        let res = f.code_step(&first, "000000", ip).await;
        assert_eq!(res.status_code, 401);
        assert_eq!(code_of(&res), "INVALID_CODE");
    }
    // The alternation attack: a correct password again (which clears the password count) …
    assert_eq!(code_of(&f.both_steps("111111", ip).await), "INVALID_CODE");
    // … does not clear the code count: the 5th wrong code locked the IP, even for a right code.
    let locked = f.both_steps(&f.fresh_code(), ip).await;
    assert_eq!(locked.status_code, 429);
    assert!(locked.header("retry-after").unwrap().parse::<i64>().unwrap() > 0);
    f.sign_in("198.51.100.4").await; // another IP is unaffected

    // Five wrong codes void one challenge.
    let other = "198.51.100.5";
    let exhausted = f.password_step(other).await;
    for _ in 0..5 {
        assert_eq!(code_of(&f.code_step(&exhausted, "222222", other).await), "INVALID_CODE");
    }
    assert_eq!(code_of(&f.code_step(&exhausted, &f.fresh_code(), other).await), "CHALLENGE_EXPIRED");

    // Told: the first wrong code of each challenge, with the IP and never the code.
    assert_eq!(f.factor.status().last_failed_challenge.unwrap().ip, other, "the latest one, for Settings");
    assert!(f.pushes.borrow().len() >= 2, "{:?}", f.pushes.borrow());
    assert!(f.pushes.borrow().iter().all(|body| body.contains(ip) || body.contains(other)), "{:?}", f.pushes.borrow());
    let warnings = f.warnings.0.borrow().clone();
    let alerts: Vec<_> = warnings.iter().filter(|line| line.contains("wrong second-factor code")).collect();
    assert!(alerts.iter().any(|line| line.contains(ip)));
    assert!(!alerts.iter().any(|line| ["000000", "111111", "222222"].iter().any(|code| line.contains(code))), "no code in the log");

    f.advance(15 * MINUTE);
    f.sign_in(ip).await; // the lockout lapses
    f.h.close().await;
}

/// wrong codes spread over many IPs lock all code entry; the signed-in owner keeps working and can turn the factor off
#[rt::test]
async fn wrong_codes_over_many_ips_lock_all_code_entry_but_not_the_signed_in_owner() {
    let f = factor_harness().await;
    let owner = f.sign_in("192.0.2.10").await;
    for i in 0..10 {
        f.wrong_codes(2, &format!("203.0.113.{}", 100 + i)).await;
    }
    let fresh = f.both_steps(&f.fresh_code(), "192.0.2.77").await;
    assert_eq!(fresh.status_code, 429, "an untouched IP with the right code waits out the global lockout");
    assert!(f.pushes.borrow().iter().any(|body| body.contains("paused")), "the owner is told of the lockout");

    // The owner is not locked out: API requests, a WebSocket, and turning the factor off.
    assert_eq!(f.h.info(&owner).await, 200);
    let client = socket(f.h.listen().await, &owner);
    client.opened().await.unwrap();
    client.close();
    f.turn_off(&owner, "127.0.0.1").await;
    f.h.close().await;
}

/// wrong sign-in codes from the owner's own IP do not lock the signed-in owner out of turning the factor off
#[rt::test]
async fn wrong_sign_in_codes_from_the_owners_ip_do_not_stop_them_turning_the_factor_off() {
    let f = factor_harness().await;
    let shared = "198.51.100.20";
    let owner = f.sign_in(shared).await;
    f.wrong_codes(5, shared).await;
    assert_eq!(f.both_steps(&f.fresh_code(), shared).await.status_code, 429, "the IP's sign-in code entry is locked");
    f.turn_off(&owner, shared).await;
    f.h.close().await;
}

/// wrong passwords at the login from the owner's own IP do not lock the signed-in owner out of turning the factor off
#[rt::test]
async fn wrong_passwords_from_the_owners_ip_do_not_stop_them_turning_the_factor_off() {
    let f = factor_harness().await;
    let shared = "198.51.100.21";
    let owner = f.sign_in(shared).await;
    for _ in 0..5 {
        assert_eq!(f.h.login("wrong-password", shared).await.status_code, 401);
    }
    assert_eq!(f.h.login(PASSWORD, shared).await.status_code, 429, "the IP's password entry is locked");
    f.turn_off(&owner, shared).await;
    f.h.close().await;
}

/// a completed sign-in clears the global wrong-code count, so scattered typos never add up to a lockout
#[rt::test]
async fn a_completed_sign_in_clears_the_global_wrong_code_count() {
    let f = factor_harness().await;
    let typos = async |from: usize| {
        for i in 0..4 {
            f.wrong_codes(4, &format!("203.0.113.{}", from + i)).await;
        }
    };
    typos(10).await; // 16 wrong codes, under the global limit
    f.sign_in("192.0.2.10").await;
    typos(20).await; // 16 more: 32 in all, but the sign-in in between reset the count
    f.sign_in("192.0.2.11").await; // not globally locked
    f.h.close().await;
}

/// the owner signing in between two global lockouts does not reset their doubling
#[rt::test]
async fn the_owner_signing_in_between_two_global_lockouts_does_not_reset_their_doubling() {
    let f = factor_harness().await;
    let lock_all = async |from: usize| {
        let right = f.fresh_code();
        for i in 0..10 {
            f.wrong_codes(2, &format!("203.0.113.{}", from + i)).await;
        }
        f.both_steps(&right, "192.0.2.77").await
    };
    assert_eq!(lock_all(10).await.header("retry-after"), Some("900"));
    f.advance(15 * MINUTE);
    f.sign_in("192.0.2.10").await;
    assert_eq!(lock_all(30).await.header("retry-after"), Some("1800"), "the second lockout is twice as long");
    f.h.close().await;
}

/// a flood of challenges from other addresses does not evict the owner's pending one
#[rt::test]
async fn a_flood_of_challenges_from_other_addresses_does_not_evict_the_owners() {
    let f = factor_harness().await;
    let owner_ip = "192.0.2.50";
    let pending = f.password_step(owner_ip).await;
    for _ in 0..20 {
        f.password_step("203.0.113.200").await;
    }
    for i in 0..100 {
        for _ in 0..3 {
            f.password_step(&format!("10.0.0.{i}")).await;
        }
    }
    assert_eq!(f.code_step(&pending, &f.fresh_code(), owner_ip).await.status_code, 200);
    f.h.close().await;
}

/// a flood of single challenges from many addresses evicts neither the owner's pending one nor one entered during it
#[rt::test]
async fn a_flood_of_single_challenges_evicts_no_pending_one_of_the_owner() {
    let f = factor_harness().await;
    let before = f.password_step("192.0.2.50").await;
    for i in 0..256 {
        f.password_step(&format!("10.0.1.{i}")).await;
    }
    let during = f.password_step("192.0.2.51").await;
    for i in 0..100 {
        f.password_step(&format!("10.0.2.{i}")).await;
    }
    assert_eq!(f.code_step(&before, &f.fresh_code(), "192.0.2.50").await.status_code, 200);
    assert_eq!(f.code_step(&during, &f.fresh_code(), "192.0.2.51").await.status_code, 200);
    f.h.close().await;
}

/// an expired challenge, another IP's challenge and one from before a password change are refused
#[rt::test]
async fn an_expired_or_foreign_or_outdated_challenge_is_refused() {
    let f = factor_harness().await;
    let ip = "198.51.100.6";
    let challenge = f.password_step(ip).await;
    let elsewhere = f.code_step(&challenge, &f.fresh_code(), "198.51.100.7").await;
    assert_eq!(elsewhere.status_code, 401);
    assert_eq!(code_of(&elsewhere), "CHALLENGE_EXPIRED");
    assert_eq!(f.code_step(&challenge, &f.fresh_code(), ip).await.status_code, 200, "the other IP's attempt did not use it up");

    let late = f.password_step(ip).await;
    f.advance(5 * MINUTE);
    assert_eq!(code_of(&f.code_step(&late, &f.fresh_code(), ip).await), "CHALLENGE_EXPIRED");

    let stale = f.password_step(ip).await;
    f.h.config.borrow_mut().transports.http.password_hash = Some(bcrypt::hash_sync("rotated", 4).unwrap());
    assert_eq!(code_of(&f.code_step(&stale, &f.fresh_code(), ip).await), "CHALLENGE_EXPIRED");
    f.h.close().await;
}

/// `^otpauth://totp/Orquester:admin%40agents.example.io?secret=[A-Z2-7]{32}&issuer=Orquester`
fn is_otpauth_uri(uri: &str) -> bool {
    uri.strip_prefix("otpauth://totp/Orquester:admin%40agents.example.io?secret=").is_some_and(|rest| {
        let (secret, rest) = rest.split_at(rest.find('&').unwrap_or(rest.len()));
        secret.len() == 32 && secret.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7')) && rest.starts_with("&issuer=Orquester")
    })
}

/// enabling: setup needs the password, the pending secret's code turns it on, other device sessions go and API tokens stay
#[rt::test]
async fn enabling_needs_the_password_and_the_pending_secrets_code_and_signs_the_other_devices_out() {
    let (log, stream) = kept_log();
    let f = factor_harness_with(false, stream, AuthSessionStoreOptions::default()).await;
    let caller = f.h.signed_in("198.51.100.8").await.token;
    let other = f.h.signed_in("198.51.100.9").await.token;
    let api: AuthIssuedTokenResponse = f.h.local_post(auth_routes::TOKENS, json!({ "label": "ci" })).await.json_as().unwrap();
    let post = async |url: &str, token: &str, payload: Value| {
        let request = Inject::post(url).header("authorization", format!("Bearer {token}")).header("host", "agents.example.io");
        f.h.remote.inject(request.json(&payload)).await.unwrap()
    };

    let no_password = post(auth_routes::SECOND_FACTOR_SETUP, &caller, json!({})).await;
    assert_eq!(no_password.status_code, 403);
    assert_eq!(refusal(&no_password), (json!("INVALID_PROOF"), json!("password")));
    let wrong = post(auth_routes::SECOND_FACTOR_SETUP, &caller, json!({ "password": "wrong" })).await;
    assert_eq!(refusal(&wrong).1, "password");
    let setup = post(auth_routes::SECOND_FACTOR_SETUP, &caller, json!({ "password": PASSWORD })).await;
    assert_eq!(setup.status_code, 200);
    let setup = setup.json().unwrap();
    let secret = setup["secret"].as_str().unwrap();
    assert!(is_otpauth_uri(setup["otpauthUri"].as_str().unwrap()), "{}", setup["otpauthUri"]);

    let code = authenticator_code(secret, f.time.get());
    let not_theirs = post(auth_routes::SECOND_FACTOR_ENABLE, &other, json!({ "code": code })).await;
    assert_eq!(code_of(&not_theirs), "NO_PENDING_SETUP", "the pending secret is the caller's");
    let wrong = post(auth_routes::SECOND_FACTOR_ENABLE, &caller, json!({ "code": "000000" })).await;
    assert_eq!((wrong.status_code, refusal(&wrong).1), (403, json!("code")));
    let enabled = post(auth_routes::SECOND_FACTOR_ENABLE, &caller, json!({ "code": code })).await;
    assert_eq!(enabled.status_code, 200);
    let enabled = enabled.json().unwrap();
    let recovery_codes: Vec<_> = enabled["recoveryCodes"].as_array().unwrap().iter().map(|code| code.as_str().unwrap()).collect();
    assert_eq!(recovery_codes.len(), 10);

    assert_eq!(f.h.info(&caller).await, 200, "the caller stays");
    assert_eq!(f.h.info(&other).await, 401, "other device sessions are revoked");
    assert_eq!(f.h.info(&api.token).await, 200, "API tokens stay");
    let again = post(auth_routes::SECOND_FACTOR_SETUP, &caller, json!({ "password": PASSWORD })).await;
    assert_eq!(code_of(&again), "SECOND_FACTOR_ENABLED");

    let status = f.h.get(auth_routes::SECOND_FACTOR, &caller).await;
    assert!(!status.body().contains(secret));
    let status: AuthSecondFactorStatusResponse = status.json_as().unwrap();
    assert!(status.enabled);
    assert_eq!(status.recovery_codes_remaining, 10);
    f.password_step("198.51.100.8").await;
    let log = log.borrow();
    assert!(log.contains(auth_routes::SECOND_FACTOR_ENABLE), "the requests were logged");
    let hidden = [secret, code.as_str(), PASSWORD].into_iter().chain(recovery_codes);
    assert!(!hidden.into_iter().any(|value| log.contains(value)), "no secret, code or password in the request log");
    f.h.close().await;
}

/// enabling answers the recovery codes even when signing the other devices out fails
#[rt::test]
async fn enabling_answers_the_recovery_codes_even_when_signing_the_other_devices_out_fails() {
    // The sessions file's directory is a plain file, so the revocation cannot be written.
    let dir = temp_dir("orquester-auth-full-");
    fs::write_file(&dir.join("full"), "").await.unwrap();
    let sessions = AuthSessionStoreOptions { file: Some(dir.join("full/auth-sessions.json")), logger: Some(silent()), ..Default::default() };
    let f = factor_harness_with(false, Rc::new(|_| {}), sessions).await;
    let caller = f.h.signed_in("198.51.100.14").await.token;
    f.h.signed_in("198.51.100.15").await;
    let setup = f.h.post(auth_routes::SECOND_FACTOR_SETUP, &caller, json!({ "password": PASSWORD })).await.json().unwrap();
    let code = authenticator_code(setup["secret"].as_str().unwrap(), f.time.get());
    let enabled = f.h.post(auth_routes::SECOND_FACTOR_ENABLE, &caller, json!({ "code": code })).await;
    assert_eq!(enabled.status_code, 200);
    assert_eq!(enabled.json().unwrap()["recoveryCodes"].as_array().unwrap().len(), 10);
    assert!(f.factor.is_enabled());
    f.h.close().await;
}

/// management proofs: a wrong one is 403 (never 401); new recovery codes replace the old; the socket needs no proof
#[rt::test]
async fn a_wrong_management_proof_is_403_new_recovery_codes_replace_the_old_and_the_socket_needs_none() {
    let f = factor_harness().await;
    let owner = f.sign_in("198.51.100.10").await;
    for (payload, field) in [
        (json!({ "password": PASSWORD }), "code"),
        (json!({ "password": PASSWORD, "code": "000000" }), "code"),
        (json!({ "password": "wrong", "code": f.fresh_code() }), "password"),
        (json!({ "code": f.fresh_code() }), "password"),
    ] {
        let res = f.h.post(auth_routes::SECOND_FACTOR_RECOVERY_CODES, &owner, payload).await;
        assert_eq!((res.status_code, refusal(&res)), (403, (json!("INVALID_PROOF"), json!(field))));
    }
    assert_eq!(f.h.info(&owner).await, 200, "the session is still good");

    let proof = json!({ "password": PASSWORD, "code": f.recovery_codes[0] });
    let renewed = f.h.post(auth_routes::SECOND_FACTOR_RECOVERY_CODES, &owner, proof).await;
    assert_eq!(renewed.status_code, 200);
    let fresh = renewed.json().unwrap()["recoveryCodes"][0].as_str().unwrap().to_owned();
    let old = f.h.post(auth_routes::SECOND_FACTOR_DISABLE, &owner, json!({ "password": PASSWORD, "code": f.recovery_codes[1] })).await;
    assert_eq!(refusal(&old).1, "code", "the old codes stopped working");
    assert_eq!(f.both_steps(&fresh, "198.51.100.11").await.status_code, 200);

    f.factor.record_failed_challenge("198.51.100.12").await.unwrap();
    let dismissed = f.h.local().inject(Inject::post(auth_routes::SECOND_FACTOR_DISMISS_ALERT)).await.unwrap();
    assert_eq!(dismissed.status_code, 204);
    assert!(f.factor.status().last_failed_challenge.is_none());
    assert_eq!(f.h.local_post(auth_routes::SECOND_FACTOR_RECOVERY_CODES, json!({})).await.status_code, 200);
    assert_eq!(f.h.local_post(auth_routes::SECOND_FACTOR_DISABLE, json!({})).await.status_code, 204);
    assert_eq!(code_of(&f.h.local_post(auth_routes::SECOND_FACTOR_DISABLE, json!({})).await), "SECOND_FACTOR_DISABLED");
    let setup = f.h.local_post(auth_routes::SECOND_FACTOR_SETUP, json!({})).await;
    assert_eq!(setup.status_code, 200, "setup over the socket needs no password");
    f.h.close().await;
}

/// API tokens: minting remotely needs the password, and a code while the factor is on; the socket needs neither
#[rt::test]
async fn minting_an_api_token_remotely_needs_the_password_and_a_code_and_the_socket_neither() {
    let f = factor_harness().await;
    let owner = f.sign_in("198.51.100.13").await;
    let bare = f.h.post(auth_routes::TOKENS, &owner, json!({ "label": "mcp" })).await;
    assert_eq!((bare.status_code, refusal(&bare).1), (403, json!("password")));
    let no_code = f.h.post(auth_routes::TOKENS, &owner, json!({ "label": "mcp", "password": PASSWORD })).await;
    assert_eq!(refusal(&no_code).1, "code");
    let minted = f.h.post(auth_routes::TOKENS, &owner, json!({ "label": "mcp", "password": PASSWORD, "code": f.fresh_code() })).await;
    assert_eq!(minted.status_code, 200);
    assert_eq!(minted.json().unwrap()["session"]["kind"], "api");
    assert_eq!(f.h.local_post(auth_routes::TOKENS, json!({ "label": "local" })).await.status_code, 200);
    f.h.close().await;
}

/// a second-factor file that does not parse: the right password gets 503, never a token, and the file is left alone
#[rt::test]
async fn an_unreadable_second_factor_file_fails_closed_and_is_left_alone() {
    let dir = temp_dir("orquester-auth-2fa-");
    let file = dir.join("auth-second-factor.json");
    let garbage = r#"{"version":1,"totp":"#;
    fs::write_file(&file, garbage).await.unwrap();
    let factor = SecondFactorStore::new(SecondFactorStoreOptions { file: Some(file.clone()), logger: Some(silent()), ..Default::default() });
    factor.load().await;
    let services = Services { second_factor: Some(factor.clone()), ..Services::default() };
    let h = harness_with(services, Rc::new(|_| {}), AuthSessionStoreOptions::default()).await;
    let token = h.store.create(AuthSessionKind::Device, "signed in before", None).await.unwrap().token;

    let res = h.login(PASSWORD, "203.0.113.1").await;
    assert_eq!(res.status_code, 503);
    assert_eq!(code_of(&res), "SECOND_FACTOR_UNAVAILABLE");
    assert!(res.json().unwrap().get("token").is_none());
    assert_eq!(h.login("wrong", "203.0.113.1").await.status_code, 401, "the password is still checked first");
    assert_eq!(h.local_post(auth_routes::LOGIN, json!({ "username": USERNAME, "password": PASSWORD })).await.status_code, 503);
    assert_eq!(h.info(&token).await, 200, "existing sessions keep working");
    assert_eq!(h.post(auth_routes::TOKENS, &token, json!({ "label": "x", "password": PASSWORD })).await.status_code, 503);
    assert_eq!(h.local_post(auth_routes::SECOND_FACTOR_DISABLE, json!({})).await.status_code, 503);
    let status = h.local().inject(Inject::get(auth_routes::SECOND_FACTOR)).await.unwrap();
    let status: AuthSecondFactorStatusResponse = status.json_as().unwrap();
    assert_eq!((status.enabled, status.unavailable), (true, true));
    assert_eq!(fs::read_file_to_string(&file).await.unwrap(), garbage);
    h.close().await;
}
