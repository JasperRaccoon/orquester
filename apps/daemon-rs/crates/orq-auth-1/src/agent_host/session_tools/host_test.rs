//! Port of apps/daemon/src/agent-host/session-tools/host.test.ts: the host's session-tool service end to end, through a real MCP client over the
//! loopback endpoint. The thread a call acts as is the credential's, an unknown or revoked credential is a 401, and a
//! call is cancelled by the provider, by an interrupt or by its credential's revocation. The daemon is replaced by a recording forwarder, except
//! where the daemon being gone is the point.
use crate::session_tools::testing::test_chat_tools;
use mcp_sdk::client::streamable_http::{StreamableHTTPClientTransport, StreamableHTTPClientTransportOptions};
use mcp_sdk::client::{Client, ClientOptions};
use mcp_sdk::shared::protocol::RequestOptions;
use mcp_sdk::types::{CallToolRequestParams, CallToolResult, Implementation, Tool};
use orq_agent_host_session_tools_1::agent_host::session_tools::legacy_definitions::{
    LEGACY_SESSION_TOOL_DEFINITIONS, LEGACY_SESSION_TOOL_INSTRUCTIONS,
};
use orq_agent_host_session_tools_2::agent_host::session_tools::definitions::{build_chat_tool_definitions, known_session_tool_names};
use orq_agent_host_session_tools_2::agent_host::session_tools::forwarder::{
    DaemonForwarderOptions, FetchSessionToolsManifest, ForwardSessionToolCall, ManifestAnswer, create_daemon_forwarder,
};
use orq_agent_host_session_tools_2::agent_host::session_tools::{
    CreateSessionToolsHostOptions, DENIAL_DEGRADED_WARNING, DENIALS_UNKNOWN_MESSAGE, InProcessSessionTools, LiveSessionToolsListener,
    PreparedSessionTools, PreparedSessionToolsSource, SessionToolsApplied, SessionToolsCallInput, SessionToolsGrant,
    SessionToolsGrantContext, SessionToolsHost, SessionToolsLaunch, create_session_tools_host, is_session_tools_denials_unknown,
    issue_session_tools_grant,
};
use orq_agent_host_support_1::agent_host::host_protocol::{SessionToolCallRequest, SessionToolsManifest};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_session_tools_1::session_tools::results::{DAEMON_UNAVAILABLE_MESSAGE, cancelled_result};
use rt::abort::{AbortController, AbortSignal};
use rt::fetch::{BodyInit, RequestInit, fetch, fetch_fn};
use rt::http::HttpHeaders;
use rt::promise::{Deferred, after_microtasks};
use rt::testing::temp_dir;
use rt::url::Url;
use rt::{Promise, Result, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

type Host = Rc<dyn SessionToolsHost>;

/// A Codex launch in the system home of project /p (what the fallback is keyed on).
fn codex() -> SessionToolsLaunch {
    SessionToolsLaunch { agent: AgentAdapterId::Codex, home: "system".into(), project: "/p".into() }
}
fn codex_home(home: &str) -> SessionToolsLaunch {
    SessionToolsLaunch { home: home.into(), ..codex() }
}
fn claude() -> SessionToolsLaunch {
    SessionToolsLaunch { agent: AgentAdapterId::Claude, ..codex() }
}

const TEST_NAMES: [&str; 4] = ["echo", "wait_for_cancel", "pixel", "fail"];
const TEST_INSTRUCTIONS: &str = "## Orquester (test)";

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// `{ tools, instructions, deny }`.
fn manifest(tools: &[&str], instructions: &str, deny: &[&str]) -> SessionToolsManifest {
    SessionToolsManifest { tools: owned(tools), instructions: instructions.into(), deny: owned(deny), ..Default::default() }
}
/// Every test-toolkit tool: what the daemon says of a thread by default.
fn all_tools() -> SessionToolsManifest {
    manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &[])
}
fn stamped(manifest: SessionToolsManifest, seq: i64) -> SessionToolsManifest {
    SessionToolsManifest { seq: Some(seq), ..manifest }
}
fn at(manifest: SessionToolsManifest, seq: i64, epoch: &str) -> SessionToolsManifest {
    SessionToolsManifest { epoch: Some(epoch.into()), ..stamped(manifest, seq) }
}

/// The daemon's answer to `thread_id`.
fn daemon(answer: impl Fn(&str) -> ManifestAnswer + 'static) -> FetchSessionToolsManifest {
    Rc::new(move |thread_id| {
        let answer = answer(thread_id);
        Box::pin(async move { answer })
    })
}
fn daemon_async<F: Future<Output = ManifestAnswer> + 'static>(answer: impl Fn(String) -> F + 'static) -> FetchSessionToolsManifest {
    Rc::new(move |thread_id| Box::pin(answer(thread_id.to_owned())))
}

/// Something the test switches, read by the daemon it plays.
fn switch<T>(value: T) -> (Rc<RefCell<T>>, Rc<RefCell<T>>) {
    let shared = Rc::new(RefCell::new(value));
    (shared.clone(), shared)
}

/// A host's options over the test toolkit (definitions and known names), with `manifest` as the daemon.
fn options(forward: ForwardSessionToolCall, manifest: FetchSessionToolsManifest) -> CreateSessionToolsHostOptions {
    CreateSessionToolsHostOptions {
        definitions: Some(rt::spawn(build_chat_tool_definitions(Some(test_chat_tools())))),
        known_names: Some(known_session_tool_names(Some(&test_chat_tools()))),
        ..CreateSessionToolsHostOptions::new(forward, manifest)
    }
}
/// A host over a forwarder of its own.
fn test_host(manifest: FetchSessionToolsManifest) -> Host {
    create_session_tools_host(options(Recording::default().forward(), manifest))
}

/// A forwarder that records each call; `wait_for_cancel` parks until its signal aborts.
#[derive(Clone, Default)]
struct Recording {
    calls: Rc<RefCell<Vec<(SessionToolCallRequest, AbortSignal)>>>,
    waiters: Rc<RefCell<Vec<Deferred<()>>>>,
}
impl Recording {
    fn forward(&self) -> ForwardSessionToolCall {
        let rec = self.clone();
        Rc::new(move |call, signal| {
            rec.calls.borrow_mut().push((call.clone(), signal.clone()));
            for waiter in rec.waiters.take() {
                waiter.resolve(());
            }
            Box::pin(async move {
                if call.name == "wait_for_cancel" {
                    signal.wait().await;
                    return cancelled_result();
                }
                CallToolResult::text(json::stringify(&json!({ "thread": call.thread_id, "args": call.arguments })))
            })
        })
    }
    fn next_call(&self) -> Promise<()> {
        let waiter = Deferred::new();
        self.waiters.borrow_mut().push(waiter.clone());
        waiter.promise()
    }
    fn call(&self, index: usize) -> SessionToolCallRequest {
        self.calls.borrow()[index].0.clone()
    }
    fn aborted(&self, index: usize) -> bool {
        self.calls.borrow()[index].1.aborted()
    }
}

fn host() -> (Host, Recording) {
    let rec = Recording::default();
    (create_session_tools_host(options(rec.forward(), daemon(|_| all_tools().into()))), rec)
}

fn bearer(authorization: &str) -> RequestInit {
    RequestInit { headers: HttpHeaders::from([("Authorization", authorization)]).into(), ..Default::default() }
}

async fn connect_to(url: &str, options: StreamableHTTPClientTransportOptions) -> Rc<Client> {
    let client = Client::new(Implementation::new("probe", "0"), ClientOptions::default());
    client.connect(StreamableHTTPClientTransport::new(Url::parse(url).unwrap(), options)).await.unwrap();
    client
}
async fn connect(grant: &SessionToolsGrant) -> Rc<Client> {
    connect_to(&grant.url, StreamableHTTPClientTransportOptions { request_init: bearer(&grant.authorization), ..Default::default() }).await
}

/// A call going on by itself.
fn calling(client: &Rc<Client>, name: &str, signal: Option<AbortSignal>) -> Promise<Result<CallToolResult>> {
    let (client, name) = (client.clone(), name.to_owned());
    rt::spawn(async move {
        let params = CallToolRequestParams { name, arguments: Some(serde_json::Map::new()), ..Default::default() };
        client.call_tool_with(params, RequestOptions { signal, ..Default::default() }).await
    })
}

async fn listed(client: &Client) -> Vec<String> {
    names_of(&client.list_tools(None).await.unwrap().tools)
}
fn names_of(tools: &[Tool]) -> Vec<String> {
    tools.iter().map(|tool| tool.name.clone()).collect()
}
fn names(prepared: &PreparedSessionTools) -> Vec<&str> {
    prepared.names.iter().map(String::as_str).collect()
}

/// `POST url`, an `initialize`; its status.
async fn initialize(url: &str, authorization: Option<&str>) -> Result<u16> {
    let mut headers = HttpHeaders::from([("content-type", "application/json"), ("accept", "application/json, text/event-stream")]);
    if let Some(authorization) = authorization {
        headers.set("authorization", authorization);
    }
    let body = json::stringify(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "p", "version": "0" } }
    }));
    let init = RequestInit { method: Some("POST".into()), headers: headers.into(), body: body.into(), ..Default::default() };
    let response = fetch(url, init).await?;
    let status = response.status();
    response.text().await?;
    Ok(status)
}

async fn applied(service: &Host, thread_id: &str, manifest: SessionToolsManifest) -> SessionToolsApplied {
    service.apply_manifest(thread_id, manifest).await
}

async fn issue(service: &Host, thread_id: &str) -> SessionToolsGrant {
    service.issue(thread_id, codex()).await.unwrap()
}

fn denials_unknown<T>(result: Result<T>) -> bool {
    result.is_err_and(|error| is_session_tools_denials_unknown(&error))
}

/// A listener that answers `live`.
fn answering(live: bool) -> LiveSessionToolsListener {
    Rc::new(move |_| Box::pin(async move { Ok(live) }))
}

/// a provider lists the registered tools and calls them as its credential's thread
#[rt::test]
async fn a_provider_lists_and_calls_as_its_thread() {
    let (service, rec) = host();
    let grant = issue(&service, "thread-a").await;
    assert!(rt::re!(r"^http:\/\/127\.0\.0\.1:\d+\/mcp$").test(&grant.url), "{}", grant.url);
    assert_eq!(grant.authorization, format!("Bearer {}", grant.token));
    let client = connect(&grant).await;
    let tools = client.list_tools(None).await.unwrap().tools;
    assert_eq!(names_of(&tools), TEST_NAMES);
    let echo = tools.iter().find(|tool| tool.name == "echo").unwrap();
    assert_eq!(echo.input_schema["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["text"]);
    assert_eq!(echo.annotations.as_ref().unwrap().read_only_hint, Some(true));

    let result = client.call_tool("echo", json!({ "text": "hi", "extra": 1 })).await.unwrap();
    assert_eq!(rec.calls.borrow().len(), 1);
    let call = rec.call(0);
    assert_eq!((call.thread_id.as_str(), call.name.as_str()), ("thread-a", "echo"));
    // The arguments are forwarded raw: the daemon is the one validator.
    assert_eq!(call.arguments, Some(json!({ "text": "hi", "extra": 1 })));
    assert!(call.call_id.starts_with("call-"));
    let text = json::stringify(&json!({ "thread": "thread-a", "args": { "text": "hi", "extra": 1 } }));
    assert_eq!(result.content, CallToolResult::text(text).content);
    client.close().await.unwrap();
    service.stop().await;
}

/// each credential acts only as its own thread
#[rt::test]
async fn each_credential_acts_as_its_own_thread() {
    let (service, rec) = host();
    let a = connect(&issue(&service, "thread-a").await).await;
    let b = connect(&issue(&service, "thread-b").await).await;
    b.call_tool("echo", json!({ "text": "from b" })).await.unwrap();
    a.call_tool("echo", json!({ "text": "from a" })).await.unwrap();
    let calls: Vec<Value> = rec.calls.borrow().iter().map(|(call, _)| json!([call.thread_id, call.arguments.as_ref().unwrap()["text"]])).collect();
    assert_eq!(calls, [json!(["thread-b", "from b"]), json!(["thread-a", "from a"])]);
    a.close().await.unwrap();
    b.close().await.unwrap();
    service.stop().await;
}

/// no credential, a wrong one, or one a relaunch revoked is a 401
#[rt::test]
async fn a_bad_credential_is_a_401() {
    let (service, _) = host();
    let first = issue(&service, "thread-a").await;
    let other = issue(&service, "thread-b").await;
    let status = async |grant: &SessionToolsGrant| initialize(&grant.url, Some(&grant.authorization)).await.unwrap();
    assert_eq!(status(&first).await, 200);
    assert_eq!(initialize(&first.url, None).await.unwrap(), 401);
    assert_eq!(initialize(&first.url, Some("Bearer not-a-credential")).await.unwrap(), 401);
    assert_eq!(initialize(&first.url, Some(&format!("Basic {}", first.token))).await.unwrap(), 401);
    // The relaunch: a new credential for the same thread revokes the first.
    let second = issue(&service, "thread-a").await;
    assert_eq!(status(&first).await, 401);
    assert_eq!(status(&second).await, 200);
    assert_eq!(status(&other).await, 200, "another thread keeps its credential");
    // The session ended.
    second.revoke();
    assert_eq!(status(&second).await, 401);
    service.stop().await;
}

/// the endpoint serves POST /mcp only
#[rt::test]
async fn the_endpoint_serves_post_mcp_only() {
    let (service, _) = host();
    let grant = issue(&service, "thread-a").await;
    let get = fetch(grant.url.as_str(), bearer(&grant.authorization)).await.unwrap();
    assert_eq!(get.status(), 405);
    assert_eq!(get.header("allow"), Some("POST"));
    let elsewhere = format!("{}/other", grant.url.strip_suffix("/mcp").unwrap());
    assert_eq!(initialize(&elsewhere, Some(&grant.authorization)).await.unwrap(), 404);
    service.stop().await;
}

/// a provider's own cancel aborts the call
#[rt::test]
async fn a_providers_cancel_aborts_the_call() {
    let (service, rec) = host();
    let cancelled = Deferred::<()>::new();
    let cancellation_handled = cancelled.promise();
    let grant = issue(&service, "thread-a").await;
    let telling = fetch_fn(move |url, init| {
        let method = match &init.body {
            BodyInit::Text(body) => json::parse(body).ok().and_then(|body| body["method"].as_str().map(str::to_owned)),
            _ => None,
        };
        let cancelled = cancelled.clone();
        async move {
            let response = fetch(url, init).await;
            if method.as_deref() == Some("notifications/cancelled") {
                cancelled.resolve(());
            }
            response
        }
    });
    let options = StreamableHTTPClientTransportOptions { request_init: bearer(&grant.authorization), fetch: Some(telling), ..Default::default() };
    let client = connect_to(&grant.url, options).await;
    let controller = AbortController::new();
    let started = rec.next_call();
    let pending = calling(&client, "wait_for_cancel", Some(controller.signal()));
    started.await;
    controller.abort();
    assert!(pending.await.is_err());
    // The notification's HTTP reply proves the endpoint processed it before checking the call.
    cancellation_handled.await;
    assert!(rec.aborted(0));
    client.close().await.unwrap();
    service.stop().await;
}

/// an interrupted turn aborts its thread's calls, and only its thread's
#[rt::test]
async fn an_interrupt_aborts_its_threads_calls_only() {
    let (service, rec) = host();
    let a = connect(&issue(&service, "thread-a").await).await;
    let b = connect(&issue(&service, "thread-b").await).await;
    let started = rec.next_call();
    let pending_a = calling(&a, "wait_for_cancel", None);
    started.await;
    let started = rec.next_call();
    let pending_b = calling(&b, "wait_for_cancel", None);
    started.await;
    service.abort_thread_calls("thread-a");
    assert!(rec.aborted(0));
    assert!(!rec.aborted(1));
    assert_eq!(pending_a.await.unwrap().is_error, Some(true));
    service.abort_thread_calls("thread-b");
    pending_b.await.unwrap();
    a.close().await.unwrap();
    b.close().await.unwrap();
    service.stop().await;
}

/// revoking a credential aborts the calls made with it
#[rt::test]
async fn revoking_a_credential_aborts_its_calls() {
    let (service, rec) = host();
    let grant = issue(&service, "thread-a").await;
    let client = connect(&grant).await;
    let started = rec.next_call();
    let pending = calling(&client, "wait_for_cancel", None);
    started.await;
    grant.revoke();
    assert!(rec.aborted(0));
    let _ = pending.await;
    client.close().await.unwrap();
    service.stop().await;
}

/// the in-process path (Claude's) files calls under the thread it was bound to
#[rt::test]
async fn the_in_process_path_files_calls_under_its_thread() {
    let (service, rec) = host();
    let input = |name: &str, arguments: Value, call_id: Option<&str>| SessionToolsCallInput {
        thread_id: "thread-c".into(),
        name: name.into(),
        arguments,
        call_id: call_id.map(str::to_owned),
        signal: None,
    };
    let result = service.call(input("echo", json!({ "text": "x" }), Some("toolu_9"))).await;
    assert_eq!(result.is_error, None);
    let call = rec.call(0);
    assert_eq!((call.thread_id.as_str(), call.call_id.as_str()), ("thread-c", "toolu_9"));
    let unknown = service.call(input("nope", json!({}), None)).await;
    assert_eq!(unknown.is_error, Some(true));
    assert_eq!(rec.calls.borrow().len(), 1, "an unknown tool never reaches the daemon");
    service.stop().await;
}

/// with the daemon down, a call answers the restart message — no throw, no hang
#[rt::test]
async fn with_the_daemon_down_a_call_answers_the_restart_message() {
    let dir = temp_dir("st-host-");
    let gone = dir.join("no-such-orquester.sock");
    let forward = create_daemon_forwarder(DaemonForwarderOptions { socket_path: Rc::new(move || gone.clone()), token: "t".into() });
    let service = create_session_tools_host(options(forward, daemon(|_| all_tools().into())));
    let client = connect(&issue(&service, "thread-a").await).await;
    let result = client.call_tool("echo", json!({ "text": "x" })).await.unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(result.content, CallToolResult::text(DAEMON_UNAVAILABLE_MESSAGE).content);
    client.close().await.unwrap();
    service.stop().await;
}

/// stop revokes every credential and closes the endpoint
#[rt::test]
async fn stop_closes_the_endpoint() {
    let (service, _) = host();
    let grant = issue(&service, "thread-a").await;
    service.stop().await;
    assert!(initialize(&grant.url, Some(&grant.authorization)).await.is_err());
    let error = service.issue("thread-a", codex()).await.err().unwrap();
    assert!(error.message().contains("stopping"));
}

/// An adapter's context: its service, and what it was warned of.
struct Context {
    service: Option<Host>,
    warnings: RefCell<Vec<String>>,
}
impl Context {
    fn new(service: Option<&Host>) -> Self {
        Self { service: service.cloned(), warnings: RefCell::default() }
    }
}
impl SessionToolsGrantContext for Context {
    fn session_tools(&self) -> Option<Host> {
        self.service.clone()
    }
    fn warn(&self, message: &str, _detail: Option<&Value>) {
        self.warnings.borrow_mut().push(message.to_owned());
    }
}

/// an adapter whose grant cannot be issued starts without session tools, logged
#[rt::test]
async fn an_adapter_without_a_grant_starts_without_tools() {
    let (service, _) = host();
    service.stop().await;
    let context = Context::new(Some(&service));
    let launched = issue_session_tools_grant(&context, "thread-a", &codex()).await.unwrap();
    assert!(launched.grant.is_none());
    assert_eq!(context.warnings.borrow().len(), 1);
    let without = issue_session_tools_grant(&Context::new(None), "thread-a", &codex()).await.unwrap();
    assert!(without.grant.is_none() && without.prepared.is_none() && without.denied_url.is_none(), "no service, no grant");
}

// ---------------------------------------------------------------------------
// Per-thread lists
// ---------------------------------------------------------------------------

/// each thread lists its own manifest's tools, instructions and denials
#[rt::test]
async fn each_thread_lists_its_own_manifest() {
    let (asked, asking) = switch(Vec::<String>::new());
    let service = test_host(daemon(move |thread_id| {
        asking.borrow_mut().push(thread_id.to_owned());
        if thread_id == "thread-b" { manifest(&["echo"], "## B", &["orquester_remote"]).into() } else { all_tools().into() }
    }));
    let a = issue(&service, "thread-a").await;
    let b = issue(&service, "thread-b").await;
    assert_eq!(names(&a.prepared), TEST_NAMES);
    assert_eq!(names(&b.prepared), ["echo"]);
    assert_eq!(b.prepared.instructions, "## B");
    assert_eq!(b.prepared.deny, ["orquester_remote"]);
    assert_eq!(*asked.borrow(), ["thread-a", "thread-b"]);
    let (client_a, client_b) = (connect(&a).await, connect(&b).await);
    assert_eq!(listed(&client_b).await, ["echo"]);
    assert_eq!(listed(&client_a).await, TEST_NAMES);
    // A name the host does not know (a newer daemon) is not advertised.
    let newer = test_host(daemon(|_| manifest(&["echo", "from_the_future"], TEST_INSTRUCTIONS, &[]).into()));
    assert_eq!(names(&newer.prepare("x", codex()).await.unwrap()), ["echo"]);
    client_a.close().await.unwrap();
    client_b.close().await.unwrap();
    service.stop().await;
    newer.stop().await;
}

/// a daemon without the manifest route gets the frozen legacy definitions
#[rt::test]
async fn an_old_daemon_gets_the_legacy_definitions() {
    let service = create_session_tools_host(CreateSessionToolsHostOptions::new(Recording::default().forward(), daemon(|_| ManifestAnswer::Legacy)));
    let grant = issue(&service, "thread-a").await;
    assert_eq!(grant.prepared.source, PreparedSessionToolsSource::Legacy);
    assert_eq!(&grant.prepared.tools[..], &LEGACY_SESSION_TOOL_DEFINITIONS[..]);
    assert_eq!(grant.prepared.instructions, LEGACY_SESSION_TOOL_INSTRUCTIONS);
    let client = connect(&grant).await;
    let tools = client.list_tools(None).await.unwrap().tools;
    assert_eq!(json::to_value(&tools), json::to_value(&*LEGACY_SESSION_TOOL_DEFINITIONS), "the old server's tools/list, verbatim");
    client.close().await.unwrap();
    service.stop().await;
}

/// an unreachable daemon: the SAME launch's last list, warned; denials never known are never skipped
#[rt::test]
async fn an_unreachable_daemon_falls_back_to_the_same_launch() {
    let (up, is_up) = switch(true);
    let warnings: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let warned = warnings.clone();
    let service = create_session_tools_host(CreateSessionToolsHostOptions {
        on_warning: Some(Rc::new(move |thread_id, message| warned.borrow_mut().push((thread_id.into(), message.into())))),
        // The wait for denials is the behaviour under test; its bound is kept short.
        denials_wait_ms: Some(20),
        ..options(
            Recording::default().forward(),
            daemon(move |thread_id| match (*is_up.borrow(), thread_id) {
                (false, _) => ManifestAnswer::Unavailable,
                (true, "thread-a") => manifest(&["echo"], TEST_INSTRUCTIONS, &["remote"]).into(),
                (true, _) => all_tools().into(),
            }),
        )
    });
    issue(&service, "thread-a").await;
    up.replace(false);
    let again = issue(&service, "thread-a").await;
    assert_eq!(again.prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(names(&again.prepared), ["echo"]);
    assert_eq!(again.prepared.deny, ["remote"]);
    assert_eq!(*warnings.borrow(), [("thread-a".to_owned(), DENIAL_DEGRADED_WARNING.to_owned())], "a fallback is never silent");
    // Another thread of the same agent, home and project: the same config, the same denials.
    assert_eq!(issue(&service, "thread-z").await.prepared.deny, ["remote"]);
    // The thread's OWN last manifest comes first (thread-a's list is ["echo"], not thread-z's).
    assert_eq!(names(&issue(&service, "thread-a").await.prepared), ["echo"]);
    // Another account home (or project): NEVER that key's denials (Codex fails a thread whose config lacks a denied name), and no launch without
    // denials either: refused, retryable.
    let error = service.issue("thread-y", codex_home("acct-2")).await.err().unwrap();
    assert!(is_session_tools_denials_unknown(&error));
    assert_eq!(error.message(), DENIALS_UNKNOWN_MESSAGE);
    assert!(service.current("thread-y").is_none(), "nothing launched");
    assert!(denials_unknown(service.issue("thread-x", SessionToolsLaunch { project: "/q".into(), ..codex() }).await));
    // An account switch of thread-a: its own last manifest is the OLD home's, not reused.
    assert!(denials_unknown(service.issue("thread-a", codex_home("acct-3")).await));
    service.stop().await;
}

/// the degraded row is added once per degraded state: again only after a good manifest
#[rt::test]
async fn the_degraded_row_is_added_once_per_state() {
    let (up, is_up) = switch(true);
    let warnings: Rc<RefCell<Vec<String>>> = Rc::default();
    let warned = warnings.clone();
    let service = create_session_tools_host(CreateSessionToolsHostOptions {
        on_warning: Some(Rc::new(move |thread_id, _| warned.borrow_mut().push(thread_id.into()))),
        ..options(
            Recording::default().forward(),
            daemon(move |_| if *is_up.borrow() { all_tools().into() } else { ManifestAnswer::Unavailable }),
        )
    });
    issue(&service, "thread-a").await;
    up.replace(false);
    for _ in 0..3 {
        issue(&service, "thread-a").await;
    }
    assert_eq!(*warnings.borrow(), ["thread-a"], "one row for the whole degraded stretch");
    // A good manifest ends it; the next degraded launch is a new state, warned again.
    up.replace(true);
    issue(&service, "thread-a").await;
    up.replace(false);
    issue(&service, "thread-a").await;
    assert_eq!(*warnings.borrow(), ["thread-a", "thread-a"]);
    // A pushed manifest is a good one too.
    applied(&service, "thread-a", manifest(&TEST_NAMES, "", &[])).await;
    issue(&service, "thread-a").await;
    assert_eq!(*warnings.borrow(), ["thread-a", "thread-a", "thread-a"]);
    // Another thread has its own state.
    issue(&service, "thread-b").await;
    assert_eq!(*warnings.borrow(), ["thread-a", "thread-a", "thread-a", "thread-b"]);
    service.stop().await;
}

/// a cold host refuses a launch it knows no denials for, and launches with them once the daemon answers
#[rt::test]
async fn a_cold_host_refuses_until_the_daemon_answers() {
    let (up, is_up) = switch(false);
    let service = create_session_tools_host(CreateSessionToolsHostOptions {
        denials_wait_ms: Some(20),
        ..options(
            Recording::default().forward(),
            daemon(move |_| if *is_up.borrow() { manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &["remote"]).into() } else { ManifestAnswer::Unavailable }),
        )
    });
    let context = Context::new(Some(&service));
    // The adapter's way in: never a grant, never a launch without the denials.
    assert!(denials_unknown(issue_session_tools_grant(&context, "thread-a", &codex()).await));
    assert!(service.current("thread-a").is_none());
    assert!(context.warnings.borrow().is_empty(), "not the tools-only failure path");
    up.replace(true);
    let retried = issue_session_tools_grant(&context, "thread-a", &codex()).await.unwrap();
    let prepared = retried.prepared.unwrap();
    assert_eq!(prepared.deny, ["remote"]);
    assert_eq!(prepared.source, PreparedSessionToolsSource::Manifest);
    retried.grant.unwrap().revoke();
    service.stop().await;
}

/// a launch waiting for its denials takes the manifest the daemon pushes for its thread
#[rt::test]
async fn a_waiting_launch_takes_the_pushed_manifest() {
    let entered = Deferred::<()>::new();
    let asked = entered.promise();
    let service = test_host(daemon(move |_| {
        entered.resolve(());
        ManifestAnswer::Unavailable
    }));
    let launch = service.issue("thread-a", codex());
    asked.await;
    // The daemon's push once its read succeeded: the waiting launch launches with it…
    let pushed = service.apply_manifest("thread-a", at(manifest(&["echo"], "## pushed", &["remote"]), 4, "e1"));
    let grant = launch.await.unwrap();
    assert_eq!(grant.prepared.source, PreparedSessionToolsSource::Manifest);
    assert_eq!(grant.prepared.deny, ["remote"]);
    assert_eq!(names(&grant.prepared), ["echo"]);
    // …and the push has nothing left to apply (no restart churn).
    assert_eq!(pushed.await, SessionToolsApplied::Unchanged);
    assert!(!service.needs_restart("thread-a"));
    grant.revoke();
    service.stop().await;
}

/// a launch waiting for its denials takes the manifest another launch of its key reads
#[rt::test]
async fn a_waiting_launch_takes_another_launchs_manifest() {
    let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (asked, gate) = (entered.promise(), release.promise());
    let service = test_host(daemon_async(move |thread_id| {
        let (entered, gate) = (entered.clone(), gate.clone());
        async move {
            if thread_id == "thread-a" {
                entered.resolve(());
                return ManifestAnswer::Unavailable;
            }
            gate.await;
            at(manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &["remote"]), 9, "e1").into()
        }
    }));
    let waiting = service.issue("thread-a", codex());
    asked.await;
    let other = service.issue("thread-b", codex());
    release.resolve(());
    let (a, b) = (waiting.await.unwrap(), other.await.unwrap());
    assert_eq!(a.prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(a.prepared.deny, ["remote"]);
    assert_eq!(a.prepared.seq, None, "another thread's stamp never orders this one");
    assert_eq!(b.prepared.source, PreparedSessionToolsSource::Manifest);
    a.revoke();
    b.revoke();
    service.stop().await;
}

/// A host whose daemon never knows the denials, and a launch waiting for them.
async fn waiting_launch() -> (Host, Promise<Result<SessionToolsGrant>>) {
    let entered = Deferred::<()>::new();
    let asked = entered.promise();
    let service = test_host(daemon(move |_| {
        entered.resolve(());
        ManifestAnswer::Unavailable
    }));
    let launch = service.issue("thread-a", codex());
    asked.await;
    (service, launch)
}

/// a launch waiting for its denials gives up when the host stops
#[rt::test]
async fn a_waiting_launch_gives_up_when_the_host_stops() {
    let (service, launch) = waiting_launch().await;
    service.stop().await;
    after_microtasks(20).await;
    let refused = launch.peek().expect("stop settles the launch, long before its deadline");
    assert!(denials_unknown(refused));
}

/// a fallback launch drops a wanted list it cannot read anyway (no restart at every idle point)
#[rt::test]
async fn a_fallback_launch_drops_a_wanted_list() {
    let (up, is_up) = switch(true);
    let service = test_host(daemon(move |_| if *is_up.borrow() { at(all_tools(), 1, "e1").into() } else { ManifestAnswer::Unavailable }));
    // Another account home, whose last list a fallback there takes.
    service.issue("thread-b", codex_home("acct-2")).await.unwrap();
    issue(&service, "thread-a").await;
    assert_eq!(applied(&service, "thread-a", at(manifest(&["echo"], "", &[]), 2, "e1")).await, SessionToolsApplied::NextIdle);
    assert!(service.needs_restart("thread-a"));
    // The restart (the thread moved to that home) could not ask the daemon: it launched with a list other than the wanted one, and does not ask
    // to restart again.
    up.replace(false);
    let relaunched = service.issue("thread-a", codex_home("acct-2")).await.unwrap();
    assert_eq!(relaunched.prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(names(&relaunched.prepared), TEST_NAMES);
    assert!(!service.needs_restart("thread-a"));
    service.stop().await;
}

/// a fallback launch keeps a list the thread's session took live
#[rt::test]
async fn a_fallback_launch_keeps_a_list_taken_live() {
    let (up, is_up) = switch(true);
    let service = test_host(daemon(move |_| if *is_up.borrow() { at(all_tools(), 1, "e1").into() } else { ManifestAnswer::Unavailable }));
    service.launch_in_process("thread-c", claude(), answering(true)).await.unwrap();
    assert_eq!(applied(&service, "thread-c", at(manifest(&["echo"], "## changed", &[]), 2, "e1")).await, SessionToolsApplied::Live);
    up.replace(false);
    let prepared = service.launch_in_process("thread-c", claude(), answering(true)).await.unwrap().prepared;
    assert_eq!(prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(names(&prepared), ["echo"]);
    assert_eq!(prepared.instructions, "## changed");
    let other = service.launch_in_process("thread-d", claude(), answering(true)).await.unwrap();
    assert_eq!(names(&other.prepared), ["echo"], "another thread of the key too");
    service.stop().await;
}

/// a late push of an EARLIER daemon epoch never retires the newer one (handover inversion)
#[rt::test]
async fn a_late_push_of_an_earlier_epoch_retires_nothing() {
    let (epoch, live) = switch("old");
    let service = test_host(daemon(move |_| at(all_tools(), 10, *live.borrow()).into()));
    let echo = |seq, epoch| at(manifest(&["echo"], "", &[]), seq, epoch);
    let pixel = |seq, epoch| at(manifest(&["pixel"], "", &[]), seq, epoch);
    // thread-b launched under the old daemon; thread-a's FIRST launch is the new daemon's.
    issue(&service, "thread-b").await;
    epoch.replace("new");
    issue(&service, "thread-a").await;
    // The old daemon's late push to thread-a: stale (its epoch was seen first), and it retires nothing.
    assert_eq!(applied(&service, "thread-a", pixel(99, "old")).await, SessionToolsApplied::Superseded);
    // The new daemon still speaks for both threads.
    assert_eq!(applied(&service, "thread-a", echo(11, "new")).await, SessionToolsApplied::NextIdle);
    assert_eq!(applied(&service, "thread-b", echo(12, "new")).await, SessionToolsApplied::NextIdle);
    // …and once thread-b moved on, the old epoch is retired everywhere.
    assert_eq!(applied(&service, "thread-b", pixel(100, "old")).await, SessionToolsApplied::Superseded);
    service.stop().await;
}

/// an epoch never seen before counts as newest — until a manifest the host asks for says which daemon is live
#[rt::test]
async fn an_unseen_epoch_counts_as_newest() {
    let service = test_host(daemon(|_| at(all_tools(), 10, "new").into()));
    let echo = |seq, epoch| at(manifest(&["echo"], "", &[]), seq, epoch);
    let pixel = |seq, epoch| at(manifest(&["pixel"], "", &[]), seq, epoch);
    issue(&service, "thread-a").await;
    // A host started mid-handover hears the old daemon (never seen) after the new one: taken as newer.
    assert_eq!(applied(&service, "thread-a", echo(1, "old")).await, SessionToolsApplied::NextIdle);
    assert_eq!(applied(&service, "thread-a", pixel(11, "new")).await, SessionToolsApplied::Superseded, "the residual");
    // A relaunch asks the daemon its socket reaches (the new one), and that epoch is live again.
    issue(&service, "thread-a").await;
    assert_eq!(applied(&service, "thread-a", pixel(12, "new")).await, SessionToolsApplied::NextIdle);
    assert_eq!(applied(&service, "thread-a", echo(2, "old")).await, SessionToolsApplied::Superseded);
    service.stop().await;
}

/// a pulled manifest names the live daemon only when its socket is still the current one
#[rt::test]
async fn a_pulled_manifest_names_the_live_daemon_when_current() {
    let (answer, answers) = switch(ManifestAnswer::from(at(all_tools(), 10, "new")));
    let service = test_host(daemon(move |_| answers.borrow().clone()));
    issue(&service, "thread-a").await;
    // A relaunch's read answered by the OLD daemon's socket after the host moved on: used, not recorded.
    answer.replace(ManifestAnswer::Manifest { manifest: at(manifest(&["echo"], "", &[]), 99, "old"), current: false });
    let relaunched = issue(&service, "thread-a").await;
    assert_eq!(names(&relaunched.prepared), ["echo"]);
    // The new daemon's epoch is still the live one: its next push applies.
    assert_eq!(applied(&service, "thread-a", at(manifest(&TEST_NAMES, "", &[]), 11, "new")).await, SessionToolsApplied::NextIdle);
    service.stop().await;
}

/// forgetting a thread, or interrupting its turn, ends a launch's wait for its denials at once
#[rt::test]
async fn forgetting_or_interrupting_ends_the_wait() {
    type End = fn(&Host);
    let ends: [(&str, End); 2] = [
        ("forget_thread", |service| service.forget_thread("thread-a")),
        ("abort_thread_calls", |service| service.abort_thread_calls("thread-a")),
    ];
    for (label, end) in ends {
        let (service, launch) = waiting_launch().await;
        end(&service);
        after_microtasks(20).await;
        let refused = launch.peek().unwrap_or_else(|| panic!("{label}: the launch still waits"));
        assert!(denials_unknown(refused), "{label}");
        service.stop().await;
    }
}

/// a fallback launch takes a pending pushed list of the same launch key over the older last one (no change lost, no churn)
#[rt::test]
async fn a_fallback_launch_takes_the_pending_pushed_list() {
    let (up, is_up) = switch(true);
    let service = create_session_tools_host(CreateSessionToolsHostOptions {
        denials_wait_ms: Some(20),
        ..options(
            Recording::default().forward(),
            daemon(move |_| {
                if *is_up.borrow() { at(manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &["remote"]), 1, "e1").into() } else { ManifestAnswer::Unavailable }
            }),
        )
    });
    issue(&service, "thread-a").await;
    // A pushed list change waits for the session's restart…
    let changed = at(manifest(&["echo"], "## changed", &["remote"]), 2, "e1");
    assert_eq!(applied(&service, "thread-a", changed).await, SessionToolsApplied::NextIdle);
    up.replace(false);
    // …and the restart cannot ask the daemon: it launches with the pending list, not the older one.
    let relaunched = issue(&service, "thread-a").await;
    assert_eq!(relaunched.prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(names(&relaunched.prepared), ["echo"]);
    assert_eq!(relaunched.prepared.instructions, "## changed");
    assert!(!service.needs_restart("thread-a"), "no restart churn");
    // A second fallback keeps it: it became the key's last list when it was adopted.
    assert_eq!(names(&issue(&service, "thread-a").await.prepared), ["echo"]);
    assert_eq!(names(&issue(&service, "thread-z").await.prepared), ["echo"], "another thread of the key too");
    // Another launch key (an account switch) never takes it.
    assert!(denials_unknown(service.issue("thread-a", codex_home("acct-2")).await));
    service.stop().await;
}

/// a failed grant still hands back the thread's denials (they never fail open)
#[rt::test]
async fn a_failed_grant_still_hands_back_the_denials() {
    let service = test_host(daemon(|_| manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &["remote"]).into()));
    service.stop().await;
    let launched = issue_session_tools_grant(&Context::new(Some(&service)), "thread-a", &codex()).await.unwrap();
    assert!(launched.grant.is_none());
    assert_eq!(launched.prepared.unwrap().deny, ["remote"]);
}

/// a refresh landing while a session's manifest is read is judged against what it launched with
#[rt::test]
async fn a_refresh_during_the_read_is_judged_against_the_launch() {
    let cases = [
        ("a newer list", &["echo"][..], SessionToolsApplied::NextIdle, true),
        ("the very list it reads", &TEST_NAMES[..], SessionToolsApplied::Unchanged, false),
    ];
    for (label, tools, expected, stale) in cases {
        let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
        let (reading, gate, calls) = (entered.promise(), release.promise(), Rc::new(Cell::new(0)));
        let service = test_host(daemon_async(move |_| {
            calls.set(calls.get() + 1);
            let (first, entered, gate) = (calls.get() == 1, entered.clone(), gate.clone());
            async move {
                if first {
                    entered.resolve(());
                    gate.await;
                }
                all_tools().into()
            }
        }));
        let issuing = service.issue("thread-a", codex());
        reading.await;
        let refreshed = service.apply_manifest("thread-a", manifest(tools, TEST_INSTRUCTIONS, &[]));
        release.resolve(());
        issuing.await.unwrap();
        assert_eq!(refreshed.await, expected, "{label}");
        assert_eq!(service.needs_restart("thread-a"), stale, "{label}");
        service.stop().await;
    }
}

/// pushes finishing out of order never roll a list back (`superseded`)
#[rt::test]
async fn pushes_out_of_order_never_roll_a_list_back() {
    let service = test_host(daemon(|_| stamped(all_tools(), 10).into()));
    let echo = || manifest(&["echo"], "", &[]);
    issue(&service, "thread-a").await;
    // Older than what the session launched with.
    assert_eq!(applied(&service, "thread-a", stamped(echo(), 9)).await, SessionToolsApplied::Superseded);
    assert!(!service.needs_restart("thread-a"));
    assert_eq!(applied(&service, "thread-a", stamped(echo(), 12)).await, SessionToolsApplied::NextIdle);
    // The seq-11 push arrives late: ignored, the seq-12 list stays wanted.
    assert_eq!(applied(&service, "thread-a", stamped(all_tools(), 11)).await, SessionToolsApplied::Superseded);
    assert!(service.needs_restart("thread-a"));
    service.stop().await;
}

/// The first in-process session of `thread_id`, whose client, told a new list, relaunches meanwhile (an account switch, a crash) and never
/// re-lists: `before` runs between the release and the relaunch.
async fn relaunching(service: &Host, thread_id: &'static str, before: impl Fn() + 'static) {
    let first: Rc<RefCell<Option<InProcessSessionTools>>> = Rc::default();
    let (holding, weak, before) = (first.clone(), Rc::downgrade(service), Rc::new(before));
    let listener: LiveSessionToolsListener = Rc::new(move |_| {
        let (service, first, before) = (weak.upgrade().unwrap(), holding.take().unwrap(), before.clone());
        Box::pin(async move {
            first.release();
            before();
            service.launch_in_process(thread_id, claude(), answering(true)).await.unwrap();
            Ok(false)
        })
    });
    let launched = service.launch_in_process(thread_id, claude(), listener).await.unwrap();
    first.replace(Some(launched));
}

/// a session relaunched while its client was being told is not restarted again
#[rt::test]
async fn a_session_relaunched_meanwhile_is_not_restarted_again() {
    let service = test_host(daemon(|_| all_tools().into()));
    relaunching(&service, "thread-c", || {}).await;
    let without_pixel = manifest(&["echo", "wait_for_cancel", "fail"], TEST_INSTRUCTIONS, &[]);
    assert_eq!(applied(&service, "thread-c", without_pixel).await, SessionToolsApplied::NextIdle);
    // The relaunch read the daemon's manifest (every tool): it still differs, so it is wanted, but not FORCED: an equal one would owe nothing.
    assert!(service.needs_restart("thread-c"));
    // The relaunch read the very list pushed (the daemon's manifest moved first): nothing is owed.
    let (current, says) = switch(&TEST_NAMES[..]);
    let again = test_host(daemon(move |_| manifest(*says.borrow(), TEST_INSTRUCTIONS, &[]).into()));
    relaunching(&again, "thread-e", || {}).await;
    current.replace(&["echo"]);
    assert_eq!(applied(&again, "thread-e", manifest(&["echo"], TEST_INSTRUCTIONS, &[])).await, SessionToolsApplied::Unchanged);
    assert!(!again.needs_restart("thread-e"));
    service.stop().await;
    again.stop().await;
}

/// a thread the daemon does not know advertises nothing
#[rt::test]
async fn an_unknown_thread_advertises_nothing() {
    let service = test_host(daemon(|_| ManifestAnswer::NoThread));
    assert!(issue(&service, "ghost").await.prepared.tools.is_empty());
    service.stop().await;
}

/// a refresh: in-session for a live listener, at the next idle point otherwise, nothing without a session
#[rt::test]
async fn a_refresh_reaches_the_session_there_is() {
    let service = test_host(daemon(|_| all_tools().into()));
    let changed = || manifest(&["echo"], TEST_INSTRUCTIONS, &[]);
    // No session.
    assert_eq!(applied(&service, "nobody", changed()).await, SessionToolsApplied::NextStart);
    // An endpoint session: marked stale until its next start.
    let grant = issue(&service, "thread-a").await;
    assert_eq!(applied(&service, "thread-a", all_tools()).await, SessionToolsApplied::Unchanged);
    assert!(!service.needs_restart("thread-a"));
    assert_eq!(applied(&service, "thread-a", changed()).await, SessionToolsApplied::NextIdle);
    assert!(service.needs_restart("thread-a"));
    // The relaunch reads the daemon's manifest again: nothing owed.
    issue(&service, "thread-a").await;
    assert!(!service.needs_restart("thread-a"));
    // A revoked session (it ended) owes nothing either.
    grant.revoke();
    // An in-process session (Claude) takes the list live.
    let seen: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let sees = seen.clone();
    let listener: LiveSessionToolsListener = Rc::new(move |next| {
        sees.borrow_mut().push(next.names.iter().cloned().collect());
        Box::pin(async { Ok(true) })
    });
    let session = service.launch_in_process("thread-c", claude(), listener).await.unwrap();
    assert_eq!(names(&session.prepared), TEST_NAMES);
    assert_eq!(applied(&service, "thread-c", changed()).await, SessionToolsApplied::Live);
    assert_eq!(*seen.borrow(), [["echo"]]);
    assert_eq!(names_of(&service.current("thread-c").unwrap().tools), ["echo"]);
    assert_eq!(names_of(&service.list_source("thread-c").list()), ["echo"]);
    assert!(!service.needs_restart("thread-c"));
    // A changed denial cannot be taken in-session: restart at the next idle point.
    assert_eq!(applied(&service, "thread-c", manifest(&["echo"], TEST_INSTRUCTIONS, &["remote"])).await, SessionToolsApplied::NextIdle);
    assert!(service.needs_restart("thread-c"));
    session.release();
    assert!(service.current("thread-c").is_none());
    assert!(!service.needs_restart("thread-c"));
    // A client that never re-lists in time: served, but only a restart is certain.
    let slow = service.launch_in_process("thread-d", claude(), answering(false)).await.unwrap();
    assert_eq!(applied(&service, "thread-d", changed()).await, SessionToolsApplied::NextIdle);
    assert!(service.needs_restart("thread-d"));
    assert_eq!(names_of(&service.list_source("thread-d").list()), ["echo"]);
    slow.release();
    service.stop().await;
}

/// the inert /mcp/denied server lists nothing and refuses every call, without a credential
#[rt::test]
async fn the_inert_server_lists_nothing() {
    let (service, _) = host();
    let grant = issue(&service, "thread-a").await;
    assert_eq!(grant.denied_url, format!("{}/denied", grant.url));
    let client = connect_to(&grant.denied_url, StreamableHTTPClientTransportOptions::default()).await;
    assert!(client.list_tools(None).await.unwrap().tools.is_empty());
    assert!(client.call_tool("echo", json!({})).await.is_err());
    client.close().await.unwrap();
    service.stop().await;
}

/// an older refresh queued behind a launch read is superseded by a newer one queued with it (the stamp is claimed atomically)
#[rt::test]
async fn an_older_queued_refresh_is_superseded() {
    let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (reading, gate) = (entered.promise(), release.promise());
    let service = test_host(daemon_async(move |_| {
        let (entered, gate) = (entered.clone(), gate.clone());
        async move {
            entered.resolve(());
            gate.await;
            at(all_tools(), 10, "e1").into()
        }
    }));
    let launching = service.launch_in_process("thread-c", claude(), answering(true));
    reading.await;
    let twelve = service.apply_manifest("thread-c", at(manifest(&["echo"], TEST_INSTRUCTIONS, &[]), 12, "e1"));
    let eleven = service.apply_manifest("thread-c", at(manifest(&["pixel"], TEST_INSTRUCTIONS, &[]), 11, "e1"));
    release.resolve(());
    launching.await.unwrap();
    assert_eq!((twelve.await, eleven.await), (SessionToolsApplied::Live, SessionToolsApplied::Superseded));
    assert_eq!(names_of(&service.list_source("thread-c").list()), ["echo"], "seq 12's list");
    service.stop().await;
}

/// sequences compare within one daemon epoch: a restarted daemon (new epoch, smaller seq) is accepted
#[rt::test]
async fn sequences_compare_within_one_epoch() {
    let service = test_host(daemon(|_| at(all_tools(), 1_000_000, "old-boot").into()));
    let echo = |seq, epoch| at(manifest(&["echo"], "", &[]), seq, epoch);
    issue(&service, "thread-a").await;
    assert_eq!(applied(&service, "thread-a", echo(5, "old-boot")).await, SessionToolsApplied::Superseded);
    assert_eq!(applied(&service, "thread-a", echo(1, "new-boot")).await, SessionToolsApplied::NextIdle);
    // …and the new epoch is the one compared from now on.
    assert_eq!(applied(&service, "thread-a", at(manifest(&TEST_NAMES, "", &[]), 1, "new-boot")).await, SessionToolsApplied::Superseded);
    // A deleted thread forgets its stamps.
    service.forget_thread("thread-a");
    assert_eq!(applied(&service, "thread-a", echo(1, "new-boot")).await, SessionToolsApplied::NextIdle);
    service.stop().await;
}

/// the launch-key fallback copies another thread's list WITHOUT its stamp
#[rt::test]
async fn the_fallback_copies_a_list_without_its_stamp() {
    let (up, is_up) = switch(true);
    let service = test_host(daemon(move |_| {
        if *is_up.borrow() { at(manifest(&TEST_NAMES, TEST_INSTRUCTIONS, &["remote"]), 50, "e1").into() } else { ManifestAnswer::Unavailable }
    }));
    issue(&service, "thread-a").await;
    up.replace(false);
    let copy = issue(&service, "thread-b").await;
    assert_eq!(copy.prepared.deny, ["remote"]);
    assert_eq!((copy.prepared.seq, &copy.prepared.epoch), (None, &None));
    // thread-b's own refreshes are not judged against thread-a's sequence.
    let refresh = at(manifest(&["echo"], "", &["remote"]), 7, "e1");
    assert_eq!(applied(&service, "thread-b", refresh).await, SessionToolsApplied::NextIdle);
    service.stop().await;
}

/// a relaunch that already read this change or a newer one owes nothing (`superseded`)
#[rt::test]
async fn a_relaunch_that_read_a_newer_change_owes_nothing() {
    let (moved, says) = switch(at(all_tools(), 1, "e1"));
    let service = test_host(daemon(move |_| says.borrow().clone().into()));
    // The daemon moved on to seq 3 (yet another list) before the relaunch read it.
    relaunching(&service, "thread-c", move || {
        moved.replace(at(manifest(&["pixel"], TEST_INSTRUCTIONS, &[]), 3, "e1"));
    })
    .await;
    let refresh = at(manifest(&["echo"], TEST_INSTRUCTIONS, &[]), 2, "e1");
    assert_eq!(applied(&service, "thread-c", refresh).await, SessionToolsApplied::Superseded);
    assert!(!service.needs_restart("thread-c"));
    service.stop().await;
}

/// a daemon epoch some thread moved on from is retired host-wide
#[rt::test]
async fn an_epoch_moved_on_from_is_retired_host_wide() {
    let (epoch, live) = switch("boot-1");
    let service = test_host(daemon(move |_| at(all_tools(), 100, *live.borrow()).into()));
    let echo = |seq, epoch| at(manifest(&["echo"], "", &[]), seq, epoch);
    issue(&service, "thread-a").await;
    issue(&service, "thread-b").await;
    // thread-a hears from the restarted daemon…
    epoch.replace("boot-2");
    assert_eq!(applied(&service, "thread-a", echo(1, "boot-2")).await, SessionToolsApplied::NextIdle);
    // …so a late push of the old daemon is stale everywhere, thread-b included.
    assert_eq!(applied(&service, "thread-b", echo(500, "boot-1")).await, SessionToolsApplied::Superseded);
    service.stop().await;
}

/// a fallback (the thread's own last manifest too) carries no stamp and records none
#[rt::test]
async fn a_fallback_carries_and_records_no_stamp() {
    let (up, is_up) = switch(true);
    let service = test_host(daemon(move |_| if *is_up.borrow() { at(all_tools(), 50, "e1").into() } else { ManifestAnswer::Unavailable }));
    issue(&service, "thread-a").await;
    up.replace(false);
    let again = issue(&service, "thread-a").await;
    assert_eq!(again.prepared.source, PreparedSessionToolsSource::Fallback);
    assert_eq!(again.prepared.seq, None);
    // The relaunch recorded nothing new; a newer refresh is judged against the last REAL manifest.
    assert_eq!(applied(&service, "thread-a", at(manifest(&["echo"], "", &[]), 51, "e1")).await, SessionToolsApplied::NextIdle);
    service.stop().await;
}

/// a launch whose read is OLDER than a refresh that claimed meanwhile keeps the refresh's wanted list
#[rt::test]
async fn an_older_read_keeps_the_newer_refreshs_list() {
    let (entered, release) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (reading, gate, reads) = (entered.promise(), release.promise(), Rc::new(Cell::new(0)));
    let service = test_host(daemon_async(move |_| {
        reads.set(reads.get() + 1);
        let (reads, entered, gate) = (reads.clone(), entered.clone(), gate.clone());
        async move {
            if reads.get() == 2 {
                entered.resolve(());
                gate.await;
            }
            at(all_tools(), if reads.get() == 1 { 10 } else { 11 }, "e1").into()
        }
    }));
    issue(&service, "thread-a").await;
    // The newer refresh is wanted (a restart at idle)…
    assert_eq!(applied(&service, "thread-a", at(manifest(&["echo"], "", &[]), 12, "e1")).await, SessionToolsApplied::NextIdle);
    // …and a relaunch whose read (seq 11) is older than it must not drop it.
    let relaunch = service.issue("thread-a", codex());
    reading.await;
    release.resolve(());
    relaunch.await.unwrap();
    assert!(service.needs_restart("thread-a"));
    service.stop().await;
}
