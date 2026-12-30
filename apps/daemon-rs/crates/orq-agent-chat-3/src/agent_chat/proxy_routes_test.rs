//! Port of apps/daemon/src/agent-chat/proxy-routes.test.ts
//!
//! route coverage. A fake host on a real unix socket stands in for `agent-host.sock`, so the proxy hop (auth header, body
//! passthrough, error envelope passthrough, streaming and client-disconnect cancellation) is exercised end to end without an agent host ever
//! being started.
use super::super::busy_switch::{SwitchPart, SwitchState, busy_switch_command_id, busy_switch_command_refusal};
use super::super::visual_urls::create_visual_url_signer;
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_agent_chat_2::agent_chat::host_client::{AgentHostClient, AgentHostClientOptions};
use orq_agent_host_support_1::agent_host::host_protocol::AGENT_HOST_AUTH_HEADER;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ChatBusySwitchState, THREAD_HEAD_LOOKUP_MAX, ThreadHeadQuery};
use rt::Deferred;
use rt::fetch::RequestInit;
use rt::http::{HeadersInit, IncomingMessage, RequestOptions, Server, ServerResponse, create_server};
use rt::json::{from_value, stringify, to_value};
use rt::net::ListenOptions;
use rt::promise::Promise;
use rt::testing::{TempDir, temp_dir};
use rt::url::Url;
use rt::zlib::{ZlibOptions, create_gunzip, gunzip_sync};
use serde_json::json;

struct Seen {
    method: String,
    url: String,
    body: String,
    auth: Option<String>,
}

type Handler = Rc<dyn Fn(&IncomingMessage, &ServerResponse, &str)>;

struct FakeHost {
    _dir: TempDir,
    socket_path: String,
    requests: Rc<RefCell<Vec<Seen>>>,
    /// Set per test: answers one request.
    handler: Rc<RefCell<Handler>>,
    /// Resolves when an upstream stream response is destroyed by the proxy.
    stream_closed: Promise<()>,
    server: Server,
}
impl FakeHost {
    async fn start() -> Self {
        let dir = temp_dir("orq-host-");
        let socket_path = dir.join("agent-host.sock");
        let requests: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let handler: Rc<RefCell<Handler>> = Rc::new(RefCell::new(Rc::new(|_, res, _| respond(res, 200, &json!({})))));
        let closed = Deferred::new();
        let stream_closed = closed.promise();
        let (seen, answering) = (requests.clone(), handler.clone());
        let server = create_server(move |req, res| {
            let (seen, answering, closed) = (seen.clone(), answering.clone(), closed.clone());
            let (req, res) = (req.clone(), res.clone());
            rt::spawn(async move {
                let body = req.collect_text().await.unwrap();
                let auth = req.header(AGENT_HOST_AUTH_HEADER);
                seen.borrow_mut().push(Seen { method: req.method().to_string(), url: req.url().to_string(), body: body.clone(), auth });
                res.on_close(move || _ = closed.resolve(()));
                let handler = answering.borrow().clone();
                handler(&req, &res, &body);
            })
            .detach();
        });
        server.listen(socket_path.as_str()).await.unwrap();
        Self { _dir: dir, socket_path, requests, handler, stream_closed, server }
    }
    fn on(&self, handler: impl Fn(&IncomingMessage, &ServerResponse, &str) + 'static) {
        *self.handler.borrow_mut() = Rc::new(handler);
    }
    /// Answers every request alike.
    fn answers(&self, status: i64, body: Value) {
        self.on(move |_, res, _| respond(res, status, &body));
    }
    fn count(&self) -> usize {
        self.requests.borrow().len()
    }
    fn urls(&self) -> Vec<String> {
        self.requests.borrow().iter().map(|seen| seen.url.clone()).collect()
    }
    /// The urls without their query.
    fn paths(&self) -> Vec<String> {
        self.urls().iter().map(|url| path_of(url).to_owned()).collect()
    }
    fn assert_seen(&self, index: usize, method: &str, url: &str) {
        let requests = self.requests.borrow();
        assert_eq!((requests[index].method.as_str(), requests[index].url.as_str()), (method, url));
        assert_eq!(requests[index].auth.as_deref(), Some("Bearer tok"));
    }
    fn body(&self, index: usize) -> Value {
        json::parse(&self.requests.borrow()[index].body).unwrap()
    }
}

fn respond(res: &ServerResponse, status: i64, body: &Value) {
    res.write_head(status, [("content-type", "application/json")]).unwrap().end_with(stringify(body));
}

fn ndjson(res: &ServerResponse) {
    res.write_head(200, [("content-type", "application/x-ndjson")]).unwrap();
}

fn path_of(url: &str) -> &str {
    url.split('?').next().unwrap_or_default()
}

fn envelope(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

fn route_miss(path: &str) -> Value {
    envelope("THREAD_NOT_FOUND", &format!("No route for GET {path}."))
}

struct Harness {
    app: Fastify,
    host: FakeHost,
    healthy: Rc<Cell<bool>>,
    provider_broadcasts: Rc<RefCell<Vec<String>>>,
    restart_result: Rc<RefCell<RestartHostResult>>,
    /// Per account switch reaching the service.
    account_switches: Rc<RefCell<Vec<(String, AccountCommandBody)>>>,
}
impl Harness {
    async fn with(sessions: Vec<SessionSummary>, overrides: impl FnOnce(&mut AgentChatRouteDeps)) -> Self {
        let host = FakeHost::start().await;
        let app = Fastify::new(FastifyOptions::default());
        let healthy = Rc::new(Cell::new(true));
        let provider_broadcasts: Rc<RefCell<Vec<String>>> = Rc::default();
        let restart_result =
            Rc::new(RefCell::new(RestartHostResult { host_instance_id: Some("host-2".into()), marked_thread_ids: vec!["t1".into()] }));
        let account_switches: Rc<RefCell<Vec<(String, AccountCommandBody)>>> = Rc::default();
        let (is_healthy, broadcasts) = (healthy.clone(), provider_broadcasts.clone());
        let (restarted, switched) = (restart_result.clone(), account_switches.clone());
        let mut deps = AgentChatRouteDeps {
            client: Rc::new(AgentHostClient::new(AgentHostClientOptions {
                socket_path: host.socket_path.clone(),
                token: Rc::new(|| Some("tok".into())),
            })),
            is_host_healthy: Rc::new(move || is_healthy.get()),
            chat_session: Rc::new(move |id| sessions.iter().find(|session| session.id == id).cloned()),
            host_instance_id: None,
            agent_run_refusal: None,
            switch_account: Rc::new(move |id, body| {
                let account_id = body.account_id.clone();
                switched.borrow_mut().push((id, body));
                Box::pin(async move {
                    // `throw:<code>` refuses with that code, to pin the status of each one.
                    if let Some(code) = account_id.strip_prefix("throw:") {
                        return Err(Error::new(format!("Refused with {account_id}.")).with_code(code));
                    }
                    Ok(CommandReceiptResponse { seq: 7 })
                })
            }),
            command_refusal: None,
            switch_profile: None,
            profile_catalog: None,
            restart_host: Rc::new(move || {
                let result = restarted.borrow().clone();
                Box::pin(async move { Ok(result) })
            }),
            host_status: None,
            on_providers_changed: Rc::new(move |adapter_id| broadcasts.borrow_mut().push(adapter_id.into())),
            managed_accounts: None,
            attachment_path: Rc::new(|_, _| Box::pin(async { Ok(None) })),
            send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("A refused attachment must never be streamed")) })),
            visual_urls: create_visual_url_signer(),
            on_stop_command: None,
            before_stop_command: None,
            logger: None,
        };
        overrides(&mut deps);
        register_agent_chat_routes(&app, deps);
        app.ready().await.unwrap();
        Self { app, host, healthy, provider_broadcasts, restart_result, account_switches }
    }
    /// One tab, `t1`.
    async fn new() -> Self {
        Self::with(vec![tab("t1")], |_| {}).await
    }
    async fn bare() -> Self {
        Self::with(vec![], |_| {}).await
    }
    async fn send(&self, method: &str, url: impl Into<String>, body: Value) -> InjectResponse {
        self.app.inject(Inject::new(method, url).payload(body)).await.unwrap()
    }
    async fn get(&self, url: impl Into<String>) -> InjectResponse {
        self.app.inject(Inject::get(url)).await.unwrap()
    }
    async fn post(&self, url: impl Into<String>, body: Value) -> InjectResponse {
        self.send("POST", url, body).await
    }
    /// Listens on a free port; the origin.
    async fn listen(&self) -> String {
        self.app.listen(ListenOptions { host: Some("127.0.0.1".into()), port: 0, ..Default::default() }).await.unwrap()
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.host.server.close().await.unwrap();
    }
}

fn tab(id: &str) -> SessionSummary {
    from_value(tab_json(id)).unwrap()
}
fn tab_json(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "agent-chat",
        "refId": "claude",
        "title": id,
        "projectPath": "/w/p",
        "cwd": "/w/p",
        "cols": 0,
        "rows": 0,
        "status": "running",
        "order": 0,
        "createdAt": "2026-09-21T00:00:00.000Z"
    })
}
fn profile_tab(id: &str, profile_id: &str) -> SessionSummary {
    let mut summary = tab_json(id);
    summary["profileId"] = profile_id.into();
    from_value(summary).unwrap()
}

fn body(response: &InjectResponse) -> Value {
    response.json().unwrap()
}
#[track_caller]
fn assert_error(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!((response.status_code, &body(response)["error"]["code"]), (status, &json!(code)));
}

/// documented commands preserve their path, body, authentication and acknowledgement
#[rt::test]
async fn documented_commands_preserve_their_path_body_authentication_and_acknowledgement() {
    let h = Harness::new().await;
    h.host.answers(200, json!({ "seq": 42 }));
    let payload = json!({ "commandId": "c1", "input": "hi" });
    let commands =
        ["turn", "interrupt", "approval", "answer", "dismiss", "revert", "compact", "mode", "background", "task/stop", "session/stop"];
    for (index, suffix) in commands.into_iter().enumerate() {
        let response = h.post(format!("/api/sessions/t1/{suffix}"), payload.clone()).await;
        assert_eq!(response.status_code, 200, "{suffix}");
        assert_eq!(body(&response), json!({ "seq": 42 }));
        h.host.assert_seen(index, "POST", &format!("/threads/t1/{suffix}"));
        assert_eq!(h.host.body(index), payload);
    }
    h.close().await;
}

/// an accepted interrupt or stop is reported to the delegate stop cascade; a refused one, or any other command, is not
#[rt::test]
async fn an_accepted_stop_is_reported_to_the_cascade_and_nothing_else_is() {
    let heard: Rc<RefCell<Vec<Value>>> = Rc::default();
    let hearing = heard.clone();
    let h = Harness::with(vec![tab("t1")], |deps| {
        deps.on_stop_command = Some(Rc::new(move |id, command, body| hearing.borrow_mut().push(json!([id, command.as_str(), body]))));
    })
    .await;
    h.host.answers(200, json!({ "seq": 5 }));
    for suffix in ["interrupt", "session/stop", "turn", "compact"] {
        let response = h.post(format!("/api/sessions/t1/{suffix}"), json!({ "commandId": format!("c-{suffix}") })).await;
        assert_eq!(response.status_code, 200, "{suffix}");
    }
    let expected = [
        json!(["t1", "interrupt", { "commandId": "c-interrupt" }]),
        json!(["t1", "session/stop", { "commandId": "c-session/stop" }]),
    ];
    assert_eq!(*heard.borrow(), expected);
    h.host.answers(409, envelope("COMMAND_REJECTED", "no"));
    let refused = h.post("/api/sessions/t1/interrupt", json!({ "commandId": "c-2" })).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(heard.borrow().len(), 2, "a refused interrupt cascades nothing");
    h.close().await;
}

/// a stop opens its hold before it is forwarded and closes it after the cascade heard it — accepted or refused
#[rt::test]
async fn a_stop_holds_from_before_it_is_forwarded_until_the_cascade_heard_it() {
    let log: Rc<RefCell<Vec<String>>> = Rc::default();
    let (accepted, before) = (log.clone(), log.clone());
    let h = Harness::with(vec![tab("t1")], |deps| {
        deps.on_stop_command = Some(Rc::new(move |id, command, _| accepted.borrow_mut().push(format!("accepted {id} {command}"))));
        deps.before_stop_command = Some(Rc::new(move |id, command, _| {
            before.borrow_mut().push(format!("before {id} {command}"));
            let (done, line) = (before.clone(), format!("done {id} {command}"));
            Rc::new(move || done.borrow_mut().push(line.clone()))
        }));
    })
    .await;
    let forwarded = log.clone();
    h.host.on(move |_, res, _| {
        forwarded.borrow_mut().push("forwarded".into());
        respond(res, 200, &json!({ "seq": 5 }));
    });
    h.post("/api/sessions/t1/interrupt", json!({ "commandId": "c-1" })).await;
    h.post("/api/sessions/t1/turn", json!({ "commandId": "c-2", "input": "hi" })).await;
    let expected = ["before t1 interrupt", "forwarded", "accepted t1 interrupt", "done t1 interrupt", "forwarded"];
    assert_eq!(*log.borrow(), expected);
    log.borrow_mut().clear();
    h.host.answers(409, envelope("COMMAND_REJECTED", "no"));
    h.post("/api/sessions/t1/session/stop", json!({ "commandId": "c-3" })).await;
    assert_eq!(*log.borrow(), ["before t1 session/stop", "done t1 session/stop"], "a refused stop still closes its hold");
    h.close().await;
}

/// the host's error envelope is passed through verbatim, status included
#[rt::test]
async fn the_hosts_error_envelope_is_passed_through_verbatim() {
    // Exactly one surface describes a failure, whichever layer produced it.
    let h = Harness::new().await;
    let refusal = envelope("COMMAND_REJECTED", "revert past turnCount");
    h.host.answers(409, refusal.clone());
    let response = h.post(agent_chat_routes::revert("t1"), json!({ "commandId": "c1", "targetTurnCount": 99 })).await;
    assert_eq!(response.status_code, 409);
    assert_eq!(body(&response), refusal);
    h.close().await;
}

/// an unknown session is 404 THREAD_NOT_FOUND and never reaches the host
#[rt::test]
async fn an_unknown_session_is_404_and_never_reaches_the_host() {
    let h = Harness::bare().await;
    let response = h.post(agent_chat_routes::turn("ghost"), json!({ "commandId": "c1" })).await;
    assert_error(&response, 404, "THREAD_NOT_FOUND");
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

/// a down host is 503 HOST_UNAVAILABLE on commands, reads and the stream
#[rt::test]
async fn a_down_host_is_503_on_commands_reads_and_the_stream() {
    let h = Harness::new().await;
    h.healthy.set(false);
    for (method, url) in [
        ("POST", agent_chat_routes::turn("t1")),
        ("GET", agent_chat_routes::thread("t1")),
        ("GET", agent_chat_routes::events("t1")),
        ("GET", agent_chat_routes::item("t1", "i1")),
        ("GET", agent_chat_routes::item_output("t1", "i1")),
        ("GET", agent_chat_routes::turn_diff("t1", 2)),
        ("GET", agent_chat_routes::history("t1")),
        ("GET", agent_chat_routes::prompts("t1")),
        ("GET", agent_chat_routes::prompt_text("t1", "user:1")),
        ("GET", agent_chat_routes::PROVIDERS.into()),
        ("GET", agent_chat_routes::SEARCH.into()),
        ("POST", agent_chat_routes::HOST_STOP.into()),
    ] {
        let response = h.send(method, url.clone(), json!({})).await;
        assert_eq!(response.status_code, 503, "{url}");
        assert_eq!(body(&response)["error"]["code"], "HOST_UNAVAILABLE", "{url}");
    }
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

/// an unreachable host socket is 503, not a 500
#[rt::test]
async fn an_unreachable_host_socket_is_503_not_a_500() {
    let h = Harness::new().await;
    h.host.server.close().await.unwrap(); // the socket is gone; the supervisor has not noticed yet
    let response = h.post(agent_chat_routes::turn("t1"), json!({ "commandId": "c1" })).await;
    assert_error(&response, 503, "HOST_UNAVAILABLE");
    h.app.close().await.unwrap();
}

/// a non-JSON body from the host is a 502, never leaked raw
#[rt::test]
async fn a_non_json_body_from_the_host_is_a_502() {
    let h = Harness::new().await;
    h.host.on(|_, res, _| res.write_head(200, [("content-type", "text/html")]).unwrap().end_with("<html>"));
    let response = h.post(agent_chat_routes::turn("t1"), json!({ "commandId": "c1" })).await;
    assert_error(&response, 502, "HOST_UNAVAILABLE");
    h.close().await;
}

/// a tool call's streamed output is proxied verbatim — the host's own 404 and an older host's route miss alike
#[rt::test]
async fn a_tool_calls_output_is_proxied_verbatim_404s_included() {
    let h = Harness::new().await;
    let joined = json!({ "toolUseId": "bgshell:task-1", "output": "one\n  two\n", "complete": false, "truncated": false });
    let served_body = joined.clone();
    h.host.on(move |req, res, _| {
        let url = req.url().to_string();
        if url.contains("/items/gone/") {
            respond(res, 404, &envelope("ITEM_NOT_FOUND", "No tool call behind item 'gone'."));
        } else if url.contains("/items/old/") {
            // A host that predates the route: its generic route miss, which the daemon does not interpret.
            respond(res, 404, &route_miss(&url));
        } else {
            respond(res, 200, &served_body);
        }
    });
    let served = h.get(agent_chat_routes::item_output("t1", "bgshell:task-1")).await;
    assert_eq!(served.status_code, 200);
    assert_eq!(body(&served), joined);
    // The id stays one encoded segment on the host's route too.
    h.host.assert_seen(0, "GET", "/threads/t1/items/bgshell%3Atask-1/output");

    let gone = h.get(agent_chat_routes::item_output("t1", "gone")).await;
    assert_eq!(gone.status_code, 404);
    assert_eq!(body(&gone), envelope("ITEM_NOT_FOUND", "No tool call behind item 'gone'."));
    let old = h.get(agent_chat_routes::item_output("t1", "old")).await;
    assert_eq!(old.status_code, 404);
    assert_eq!(body(&old), route_miss("/threads/t1/items/old/output"));

    // An unknown tab never reaches the host.
    let ghost = h.get(agent_chat_routes::item_output("ghost", "i1")).await;
    assert_error(&ghost, 404, "THREAD_NOT_FOUND");
    assert_eq!(h.host.count(), 3);
    h.close().await;
}

/// a window of a tool call's streamed output forwards offset/maxBytes verbatim, and passes the window through
#[rt::test]
async fn an_output_window_forwards_offset_and_max_bytes_verbatim() {
    let h = Harness::new().await;
    let window =
        json!({ "toolUseId": "bgshell:task-1", "offset": 40_000, "text": "two\n", "totalBytes": 40_004, "complete": true, "truncated": false });
    h.host.answers(200, window.clone());
    let served = h.get(format!("{}?offset=40000&maxBytes=55000", agent_chat_routes::item_output("t1", "bgshell:task-1"))).await;
    assert_eq!(served.status_code, 200);
    assert_eq!(body(&served), window);
    // Parsing and clamping are the host's, in one place: the values cross as they came.
    let i1 = agent_chat_routes::item_output("t1", "i1");
    h.get(format!("{i1}?offset=abc")).await;
    // Empty and repeated values cross too, so the host judges them as a request made to it directly would be judged (a 400 for `?offset=` or
    // a repeated offset), never a whole join, or a window from 0, the host would not answer. Only those two keys: anything else stays behind.
    h.get(format!("{i1}?offset=1&offset=2&maxBytes=5&other=x")).await;
    h.get(format!("{i1}?offset=&maxBytes=")).await;
    // The host's refusal is passed through as it came.
    h.host.answers(400, envelope("INVALID_COMMAND", "`offset` must be a non-negative integer."));
    let refused = h.get(format!("{i1}?offset=")).await;
    let expected = [
        "/threads/t1/items/bgshell%3Atask-1/output?offset=40000&maxBytes=55000",
        "/threads/t1/items/i1/output?offset=abc",
        "/threads/t1/items/i1/output?offset=1&offset=2&maxBytes=5",
        "/threads/t1/items/i1/output?offset=&maxBytes=",
        "/threads/t1/items/i1/output?offset=",
    ];
    assert_eq!(h.host.urls(), expected);
    assert_error(&refused, 400, "INVALID_COMMAND");
    h.close().await;
}

/// a malformed turn count is rejected before the hop
#[rt::test]
async fn a_malformed_turn_count_is_rejected_before_the_hop() {
    let h = Harness::new().await;
    let response = h.get("/api/sessions/t1/turns/abc/diff").await;
    assert_error(&response, 400, "INVALID_COMMAND");
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

/// a thread read passes the cursor and the window it asks for on to the host
#[rt::test]
async fn a_thread_read_passes_its_cursor_and_window_on_to_the_host() {
    let h = Harness::new().await;
    h.host.answers(200, json!({ "kind": "snapshot", "thread": { "seq": 17 } }));
    h.get(format!("{}?after=3&window=recent", agent_chat_routes::thread("t1"))).await;
    h.get(agent_chat_routes::thread("t1")).await;
    assert_eq!(h.host.urls(), ["/threads/t1/thread?after=3&window=recent", "/threads/t1/thread"]);
    h.close().await;
}

/// The same rows and revision are asserted of the TypeScript daemon (`proxy-routes.test.ts`).
const PROVIDERS_REVISION: &str = "326698e34abc50c2";
fn providers_body(host: &str, checked_at: &str, version: &str, cwds: &[&str]) -> Value {
    let overlays: Vec<Value> =
        cwds.iter().map(|cwd| json!({ "cwd": cwd, "checkedAt": checked_at, "slashCommands": [], "skills": [{ "name": format!("é {cwd}") }] })).collect();
    json!({
        "providers": [
            {
                "id": "claude", "version": version, "checkedAt": checked_at,
                "usageLimits": { "checkedAt": checked_at, "windows": [{ "id": "w1", "usedPercent": 12.5 }, { "id": "w2", "usedPercent": 3 }] },
                "workspaceSnapshots": overlays
            },
            { "id": "agy", "version": null, "checkedAt": checked_at }
        ],
        "hostInstanceId": host
    })
}
const PROBED_AT: &str = "2026-01-01T00:00:00.000Z";

/// a providers read that names the revision it holds is answered in full only when the content moved
#[rt::test]
async fn a_conditional_providers_read_is_answered_in_full_only_when_the_content_moved() {
    let h = Harness::bare().await;
    let read = async |query: &str| body(&h.get(format!("{}{query}", agent_chat_routes::PROVIDERS)).await);
    let first = providers_body("h1", PROBED_AT, "1", &["/work/a", "/work/b"]);
    h.host.answers(200, first.clone());
    assert_eq!(read("").await, first, "a client that does not opt in gets the host's body as it is");
    let mut full = first;
    full["revision"] = PROVIDERS_REVISION.into();
    assert_eq!(read("?revision=").await, full);
    // Another host that probed again and lists the overlays in another order: the same content.
    h.host.answers(200, providers_body("h2", "2026-02-02T00:00:00.000Z", "1", &["/work/b", "/work/a"]));
    let held = format!("?revision={PROVIDERS_REVISION}");
    assert_eq!(read(&held).await, json!({ "unchanged": true, "revision": PROVIDERS_REVISION }));
    h.host.answers(200, providers_body("h1", PROBED_AT, "2", &["/work/a", "/work/b"]));
    let moved = read(&held).await;
    assert_eq!(moved["providers"][0]["version"], "2");
    assert_ne!(moved["revision"], PROVIDERS_REVISION);
    assert!(h.host.urls().iter().all(|url| url == "/providers"), "a host of any version gets the plain read");
    h.close().await;
}

/// a providers read that names directories gets their overlays, and its revision covers only those
#[rt::test]
async fn a_providers_read_that_names_directories_gets_only_their_overlays() {
    let h = Harness::bare().await;
    let read = async |cwds: &str, revision: &str| {
        let mut query = UrlSearchParams::new();
        query.set("cwds", cwds);
        query.set("revision", revision);
        body(&h.get(format!("{}?{query}", agent_chat_routes::PROVIDERS)).await)
    };
    let cwds_of = |answer: &Value| -> Option<Vec<String>> {
        let overlays = answer["providers"][0].get("workspaceSnapshots")?.as_array()?;
        Some(overlays.iter().map(|overlay| overlay["cwd"].as_str().unwrap().to_owned()).collect())
    };
    h.host.answers(200, providers_body("h1", PROBED_AT, "1", &["/work/a"]));
    let held = read(r#"["/work/a"]"#, "").await["revision"].as_str().unwrap().to_owned();
    h.host.answers(200, providers_body("h1", PROBED_AT, "1", &["/work/a", "/work/b"]));
    assert_eq!(read(r#"["/work/a"]"#, &held).await, json!({ "unchanged": true, "revision": held }));
    assert_eq!(cwds_of(&read(r#"["/work/b","/work/none"]"#, &held).await), Some(vec!["/work/b".into()]));
    assert_eq!(cwds_of(&read("[]", "").await), None);
    assert_eq!(cwds_of(&read("[1]", "").await), Some(vec!["/work/a".into(), "/work/b".into()]), "an unreadable list is no opt-in");
    h.close().await;
}

/// a refresh broadcasts agent.providers.changed ONLY when it changed something
#[rt::test]
async fn a_refresh_broadcasts_only_when_it_changed_something() {
    let h = Harness::bare().await;
    h.host.answers(200, json!({ "provider": { "id": "codex" }, "changed": false }));
    h.post(agent_chat_routes::provider_refresh("codex"), json!({})).await;
    assert!(h.provider_broadcasts.borrow().is_empty(), "a no-op refresh must not wake every client");
    h.host.answers(200, json!({ "provider": { "id": "codex" }, "changed": true }));
    h.post(agent_chat_routes::provider_refresh("codex"), json!({})).await;
    assert_eq!(*h.provider_broadcasts.borrow(), ["codex"]);
    h.close().await;
}

/// attachment reads reject missing IDs, unknown tabs and unavailable hosts
#[rt::test]
async fn attachment_reads_reject_missing_ids_unknown_tabs_and_unavailable_hosts() {
    let h = Harness::new().await;
    let missing = h.get(agent_chat_routes::attachment("t1", "nope")).await;
    assert_error(&missing, 404, "THREAD_NOT_FOUND");
    let ghost = h.get(agent_chat_routes::attachment("ghost", "att-1")).await;
    assert_error(&ghost, 404, "THREAD_NOT_FOUND");
    h.healthy.set(false);
    let down = h.get(agent_chat_routes::attachment("t1", "att-1")).await;
    assert_error(&down, 503, "HOST_UNAVAILABLE");
    h.close().await;
}

/// the host-stop route drives the supervisor's drain restart
#[rt::test]
async fn the_host_stop_route_drives_the_drain_restart() {
    let h = Harness::bare().await;
    let response = h.post(agent_chat_routes::HOST_STOP, json!({})).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), json!({ "ok": true, "markedThreadIds": ["t1"], "hostInstanceId": "host-2" }));
    h.restart_result.borrow_mut().host_instance_id = None;
    let unavailable = h.post(agent_chat_routes::HOST_STOP, json!({})).await;
    assert_eq!(body(&unavailable), json!({ "ok": false, "markedThreadIds": ["t1"], "hostInstanceId": null }));
    h.close().await;
}

/// the host-status route answers the supervisor's pending-restart view, and 404 without one
#[rt::test]
async fn the_host_status_route_answers_the_pending_restart_and_404_without_one() {
    let status = json!({
        "state": "healthy",
        "reason": null,
        "hostInstanceId": "host-1",
        "pid": 7,
        "codeStamp": "old",
        "checkoutCodeStamp": "new",
        "pendingRestart": {
            "reason": "agent host code old != new",
            "since": null,
            "deferredBy": null,
            "blockers": [{ "threadId": "t1", "kind": "wake", "since": "2026-10-23T09:20:10.905Z" }]
        }
    });
    let answer: AgentHostStatusResponse = from_value(status.clone()).unwrap();
    let h = Harness::with(vec![], |deps| deps.host_status = Some(Rc::new(move || answer.clone()))).await;
    let response = h.get(agent_chat_routes::HOST_STATUS).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), status);
    h.close().await;
    let bare = Harness::bare().await;
    assert_eq!(bare.get(agent_chat_routes::HOST_STATUS).await.status_code, 404);
    bare.close().await;
}

// --- the long-lived stream ---

fn synchronized() -> Value {
    json!({ "kind": "synchronized", "hostInstanceId": "host-1" })
}

/// the stream is piped through, and the client disconnect cancels the upstream
#[rt::test]
async fn the_stream_is_piped_through_and_a_disconnect_cancels_the_upstream() {
    let h = Harness::new().await;
    h.host.on(|_, res, _| {
        ndjson(res);
        res.write(format!("{}\n", stringify(&synchronized())));
        // Deliberately never ends: this is a subscription.
    });
    let origin = h.listen().await;
    let controller = AbortController::new();
    let init = RequestInit { signal: Some(controller.signal()), ..Default::default() };
    let response = rt::fetch(format!("{origin}{}?after=4&window=recent", agent_chat_routes::events("t1")), init).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.header("content-type"), Some("application/x-ndjson; charset=utf-8"));
    assert_eq!(response.header("x-accel-buffering"), Some("no"), "proxies must not hold the heartbeat");

    let reader = response.body().unwrap().get_reader().unwrap();
    let first = reader.read().await.unwrap().unwrap();
    assert_eq!(json::parse(std::str::from_utf8(&first).unwrap().trim()).unwrap(), synchronized());
    assert_eq!(h.host.urls(), ["/threads/t1/events?after=4&window=recent"], "the window it asks for crosses too");

    // A client that goes away must not leave the host holding a subscription.
    controller.abort();
    h.host.stream_closed.clone().await;
    h.close().await;
}

/// A raw GET on the daemon, so the test decides what `Accept-Encoding` says (fetch always asks gzip).
async fn raw_get(origin: &str, path: &str, headers: impl Into<HeadersInit>) -> IncomingMessage {
    let url = Url::parse(&format!("{origin}{path}")).unwrap();
    let request = rt::http::request(RequestOptions { headers: headers.into(), ..RequestOptions::from_url(&url) }).unwrap();
    let response = request.response();
    request.end();
    response.await.unwrap()
}

/// a client that accepts gzip gets the stream gzipped, each line flushed as it is written
#[rt::test]
async fn a_client_that_accepts_gzip_gets_each_line_flushed_as_it_is_written() {
    let h = Harness::new().await;
    // Big and repetitive, like a snapshot: crosses many socket chunks and compresses well.
    let items: Vec<Value> = (0..4000).map(|i| json!({ "id": format!("item-{i}"), "text": "hello" })).collect();
    let snapshot = stringify(&json!({ "kind": "snapshot", "thread": { "seq": 3, "items": items } }));
    let released = Deferred::<()>::new();
    let (line, release) = (snapshot.clone(), released.clone());
    h.host.on(move |_, res, _| {
        ndjson(res);
        res.write(format!("{line}\n"));
        res.write(format!("{}\n", stringify(&synchronized())));
        // Still open: the client must decode both lines before the stream ends.
        let (res, release) = (res.clone(), release.clone());
        rt::spawn(async move {
            release.promise().await;
            res.end();
        })
        .detach();
    });
    let origin = h.listen().await;
    let response = raw_get(&origin, &agent_chat_routes::events("t1"), [("accept-encoding", "gzip, deflate, br")]).await;
    assert_eq!(response.status_code(), 200);
    assert_eq!(response.header("content-encoding").as_deref(), Some("gzip"));
    assert_eq!(response.header("content-type").as_deref(), Some("application/x-ndjson; charset=utf-8"));
    let mut gunzip = create_gunzip(ZlibOptions::default()).unwrap();
    let mut decoded = Vec::new();
    let mut chunks = response.iter();
    while !String::from_utf8_lossy(&decoded).contains("\"synchronized\"") {
        let chunk = chunks.next().await.expect("the stream ended").unwrap();
        for part in gunzip.write(&chunk).unwrap() {
            decoded.extend_from_slice(&part);
        }
    }
    let text = String::from_utf8(decoded).unwrap();
    let lines: Vec<&str> = text.split('\n').filter(|line| !line.is_empty() && !line.starts_with(':')).collect();
    assert_eq!(lines[0], snapshot);
    assert_eq!(json::parse(lines[1]).unwrap(), synchronized());
    released.resolve(());
    response.destroy();
    h.host.stream_closed.clone().await;
    h.close().await;
}

/// a client that does not ask for gzip gets plain NDJSON, every byte through the host's end
#[rt::test]
async fn a_client_that_does_not_ask_for_gzip_gets_plain_ndjson() {
    let h = Harness::new().await;
    let items: Vec<Value> = (0..4000).map(|i| json!({ "id": format!("item-{i}") })).collect();
    let snapshot = stringify(&json!({ "kind": "snapshot", "thread": { "seq": 3, "items": items } }));
    let line = snapshot.clone();
    h.host.on(move |_, res, _| {
        ndjson(res);
        res.write(format!("{line}\n"));
        res.end_with(format!("{}\n", stringify(&synchronized())));
    });
    let origin = h.listen().await;
    let response = raw_get(&origin, &agent_chat_routes::events("t1"), ()).await;
    assert_eq!(response.status_code(), 200);
    assert_eq!(response.header("content-encoding"), None);
    let text = response.collect_text().await.unwrap();
    assert_eq!(text, format!("{snapshot}\n{}\n", stringify(&synchronized())));
    h.close().await;
}

/// a gzipped stream the host ends is ended with its trailer, nothing lost
#[rt::test]
async fn a_gzipped_stream_the_host_ends_is_ended_with_its_trailer() {
    let h = Harness::new().await;
    let pad = "y".repeat(5000);
    let event = |seq: i64| format!("{}\n", stringify(&json!({ "kind": "event", "seq": seq, "event": { "type": "x", "seq": seq, "pad": pad } })));
    let lines: Vec<String> = (1..=50).map(event).collect();
    let sent = lines.clone();
    h.host.on(move |_, res, _| {
        ndjson(res);
        for line in &sent {
            res.write(line.clone());
        }
        res.end();
    });
    let origin = h.listen().await;
    let response = raw_get(&origin, &agent_chat_routes::events("t1"), [("accept-encoding", "gzip")]).await;
    assert_eq!(response.header("content-encoding").as_deref(), Some("gzip"));
    let bytes = response.collect_bytes().await.unwrap();
    // A whole gzip member: `gunzip_sync` fails on a missing trailer.
    assert_eq!(String::from_utf8(gunzip_sync(bytes, ZlibOptions::default()).unwrap()).unwrap(), lines.concat());
    h.close().await;
}

/// a stream refusal answers the host's envelope rather than an empty stream
#[rt::test]
async fn a_stream_refusal_answers_the_hosts_envelope() {
    let h = Harness::new().await;
    h.host.answers(404, envelope("THREAD_NOT_FOUND", "gone"));
    let response = h.get(agent_chat_routes::events("t1")).await;
    assert_error(&response, 404, "THREAD_NOT_FOUND");
    h.close().await;
}

// --- the account switch ---

/// the account route is daemon-owned: it never hits the host socket itself
#[rt::test]
async fn the_account_route_never_hits_the_host_socket_itself() {
    let h = Harness::new().await;
    let response = h.post(agent_chat_routes::account("t1"), json!({ "commandId": "c1", "accountId": "acc-2" })).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), json!({ "seq": 7 }));
    let switches: Vec<_> = h.account_switches.borrow().iter().map(|(id, body)| (id.clone(), body.account_id.clone())).collect();
    assert_eq!(switches, [("t1".into(), "acc-2".into())]);
    assert_eq!(h.host.count(), 0, "the daemon calls the host itself, not by proxy");
    h.close().await;
}

/// the account route hands the user's whileBusy confirmation to the service — and only a literal true
#[rt::test]
async fn the_account_route_hands_over_only_a_literal_while_busy() {
    let h = Harness::new().await;
    for while_busy in [Some(json!(true)), Some(json!("yes")), None] {
        let mut payload = json!({ "commandId": "c1", "accountId": "acc-2" });
        if let Some(while_busy) = while_busy {
            payload["whileBusy"] = while_busy;
        }
        assert_eq!(h.post(agent_chat_routes::account("t1"), payload).await.status_code, 200);
    }
    let bodies: Vec<Value> = h.account_switches.borrow().iter().map(|(_, body)| to_value(body)).collect();
    let expected = [
        json!({ "commandId": "c1", "accountId": "acc-2", "whileBusy": true }),
        json!({ "commandId": "c1", "accountId": "acc-2" }),
        json!({ "commandId": "c1", "accountId": "acc-2" }),
    ];
    assert_eq!(bodies, expected);
    h.close().await;
}

/// a busy account switch fences the chat: turns, answers, compactions and reverts never reach the host — a forged continue id neither; its own
/// continue turn and other commands go through
#[rt::test]
async fn a_busy_account_switch_fences_the_chat() {
    let published: ChatBusySwitchState = from_value(json!({
        "commandId": "sw-1",
        "fromAccountId": "acc1",
        "toAccountId": "acc2",
        "startedAt": "2026-11-14T06:00:00.000Z",
        "step": "switching",
        "goal": null
    }))
    .unwrap();
    let state = SwitchState { state: published, nonce: Some("private".into()) };
    let h = Harness::with(vec![tab("t1")], |deps| {
        deps.command_refusal = Some(Rc::new(move |id, name, body| busy_switch_command_refusal(id, Some(&state), name, body)));
    })
    .await;
    h.host.answers(200, json!({ "seq": 5 }));
    let continue_id = |nonce| busy_switch_command_id("t1", "sw-1", nonce, SwitchPart::Continue);
    for (suffix, payload, code) in [
        ("turn", json!({ "commandId": "user-1", "input": "hi" }), "TURN_NOT_IDLE"),
        ("turn", json!({ "commandId": continue_id(None), "input": "forged from the summary" }), "TURN_NOT_IDLE"),
        ("answer", json!({ "commandId": "a-1", "requestId": "q-1", "answers": {} }), "TURN_NOT_IDLE"),
        ("compact", json!({ "commandId": "c-1" }), "TURN_NOT_IDLE"),
        ("revert", json!({ "commandId": "r-1", "targetTurnCount": 1 }), "COMMAND_REJECTED"),
    ] {
        assert_error(&h.post(format!("/api/sessions/t1/{suffix}"), payload).await, 409, code);
    }
    assert_eq!(h.host.count(), 0);
    let own = h.post("/api/sessions/t1/turn", json!({ "commandId": continue_id(Some("private")), "input": "continue" })).await;
    assert_eq!(own.status_code, 200);
    let interrupt = h.post("/api/sessions/t1/interrupt", json!({ "commandId": "i-1" })).await;
    assert_eq!(interrupt.status_code, 200);
    assert_eq!(h.host.urls(), ["/threads/t1/turn", "/threads/t1/interrupt"]);
    h.close().await;
}

/// the account route is 404 for an unknown tab and 503 while the host is down
#[rt::test]
async fn the_account_route_is_404_for_an_unknown_tab_and_503_while_the_host_is_down() {
    let h = Harness::new().await;
    let payload = json!({ "commandId": "c1", "accountId": "acc-2" });
    let missing = h.post(agent_chat_routes::account("nope"), payload.clone()).await;
    assert_eq!(missing.status_code, 404);
    h.healthy.set(false);
    let down = h.post(agent_chat_routes::account("t1"), payload).await;
    assert_error(&down, 503, "HOST_UNAVAILABLE");
    assert!(h.account_switches.borrow().is_empty(), "nothing reached the service");
    h.close().await;
}

/// a daemon-side refusal answers the status of its code, INDEX_UNAVAILABLE included
#[rt::test]
async fn a_daemon_side_refusal_answers_the_status_of_its_code() {
    // A code must never fall through to a 409 it was not documented as.
    let h = Harness::new().await;
    let expected = [
        ("INVALID_COMMAND", 400),
        ("THREAD_NOT_FOUND", 404),
        ("COMMAND_ID_CONFLICT", 409),
        ("COMMAND_REJECTED", 409),
        ("COMPACTION_UNAVAILABLE", 409),
        ("HOST_UNAVAILABLE", 503),
        ("INDEX_UNAVAILABLE", 503),
        ("ITEM_NOT_FOUND", 404),
        ("PROMPT_NOT_FOUND", 404),
        ("TURN_NOT_IDLE", 409),
        ("STREAM_NOT_FOUND", 404),
        ("THREAD_NOT_OWNED", 409),
        ("HOST_RETIRING", 409),
    ];
    assert_eq!(expected.len(), AgentChatErrorCode::ALL.len());
    for (code, status) in expected {
        let payload = json!({ "commandId": "c1", "accountId": format!("throw:{code}") });
        assert_error(&h.post(agent_chat_routes::account("t1"), payload).await, status, code);
    }
    h.close().await;
}

// --- Agent Profiles: the profile switch ---

/// the profile route is daemon-owned like the account's: 404, 503, the receipt, and refusals mapped
#[rt::test]
async fn the_profile_route_is_daemon_owned_like_the_accounts() {
    let switches: Rc<RefCell<Vec<(String, SwitchProfileInput)>>> = Rc::default();
    let switched = switches.clone();
    let h = Harness::with(vec![tab("t1")], |deps| {
        deps.switch_profile = Some(Rc::new(move |id, input| {
            switched.borrow_mut().push((id, input.clone()));
            Box::pin(async move {
                match input.profile_id.as_ref().and_then(Value::as_str) {
                    Some("not-ready") => Err(Error::new("Preparing Codex failed.").with_code("PROFILE_NOT_READY")),
                    Some("conflict") => Err(Error::new("Send a new commandId.").with_code("COMMAND_ID_CONFLICT")),
                    _ => Ok(CommandReceiptResponse { seq: 9 }),
                }
            })
        }));
    })
    .await;
    let post = async |id: &str, command_id: &str, profile_id: Value| {
        h.post(agent_chat_routes::profile(id), json!({ "commandId": command_id, "profileId": profile_id })).await
    };
    let ok = post("t1", "c1", "p1".into()).await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(body(&ok), json!({ "seq": 9 }));
    assert_eq!(post("t1", "c2", Value::Null).await.status_code, 200);
    let input = |command_id: &str, profile_id| SwitchProfileInput { command_id: command_id.into(), profile_id: Some(profile_id) };
    assert_eq!(*switches.borrow(), [("t1".into(), input("c1", "p1".into())), ("t1".into(), input("c2", Value::Null))]);
    assert_eq!(h.host.count(), 0, "never proxied to the host as is");

    let refused = post("t1", "c3", "not-ready".into()).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(body(&refused), envelope("COMMAND_REJECTED", "Preparing Codex failed."));
    assert_eq!(body(&post("t1", "c4", "conflict".into()).await)["error"]["code"], "COMMAND_ID_CONFLICT");
    assert_eq!(post("nope", "c5", "p1".into()).await.status_code, 404);
    h.healthy.set(false);
    assert_eq!(post("t1", "c6", "p1".into()).await.status_code, 503);
    h.close().await;
}

// --- indexed history and search ---

fn history_page() -> Value {
    json!({
        "threadId": "t1",
        "turns": [{
            "turnId": "turn-3",
            "ordinal": 3,
            "userMessageId": "msg-3",
            "requestedAt": "2026-09-23T10:00:00.000Z",
            "startedAt": "2026-09-23T10:00:01.000Z",
            "completedAt": "2026-09-23T10:02:00.000Z",
            "rewindable": false
        }],
        "items": [],
        "checkpoints": [],
        "page": { "beforeCursor": "eyJ0IjoidDEiLCJhIjoiMjAyNi0wOS0yMyIsImkiOiJ0dXJuLTMifQ" },
        "seq": 88
    })
}

/// a history read forwards before/turns verbatim and passes the page through
#[rt::test]
async fn a_history_read_forwards_its_query_verbatim_and_passes_the_page_through() {
    let h = Harness::new().await;
    h.host.answers(200, history_page());
    // Clamping is the host's, in one place: an out-of-range count crosses unchanged.
    let query = "?before=eyJ0IjoidDEifQ&turns=500&windowCut=eyJ0IjoidDIifQ";
    let response = h.get(format!("{}{query}", agent_chat_routes::history("t1"))).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), history_page());
    assert_eq!(h.host.count(), 1);
    h.host.assert_seen(0, "GET", &format!("/threads/t1/history{query}"));
    h.close().await;
}

/// a history read with no query asks the host for the page below the window
#[rt::test]
async fn a_history_read_with_no_query_asks_for_the_page_below_the_window() {
    // No cursor = "the turns just below the retained window", no count = the host's default. The proxy invents neither.
    let h = Harness::new().await;
    h.host.answers(200, history_page());
    let response = h.get(agent_chat_routes::history("t1")).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(h.host.urls(), ["/threads/t1/history"]);
    h.close().await;
}

/// a history read for an unknown tab is 404 THREAD_NOT_FOUND and never reaches the host
#[rt::test]
async fn a_history_read_for_an_unknown_tab_is_404_and_never_reaches_the_host() {
    let h = Harness::new().await;
    let response = h.get(agent_chat_routes::history("ghost")).await;
    assert_error(&response, 404, "THREAD_NOT_FOUND");
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

fn query_of(pairs: &[(&str, &str)]) -> String {
    let mut params = UrlSearchParams::new();
    for (name, value) in pairs {
        params.append(*name, *value);
    }
    params.to_string()
}

/// a search forwards q/limit/projectPath verbatim, and only those
#[rt::test]
async fn a_search_forwards_its_query_verbatim_and_only_that() {
    // Host-level, like `providers`: no tab is needed. Quoting `q` for the FTS parser and clamping are the host's job: the proxy must deliver
    // exactly the characters that make that job matter.
    let h = Harness::bare().await;
    let answer = json!({
        "query": "x",
        "hits": [{
            "threadId": "t1",
            "projectPath": "/w/my project",
            "title": "Refactor",
            "turnId": "turn-3",
            "ordinal": 3,
            "kind": "message",
            "id": "msg-3",
            "role": "assistant",
            "activityKind": null,
            "snippet": "say «héllo» wörld",
            "at": "2026-09-23T10:02:00.000Z",
            "seq": 41
        }],
        "truncated": false,
        "indexed": true
    });
    h.host.answers(200, answer.clone());
    let q = "say \"héllo\" wörld* NEAR(a b) + 100%";
    let query = query_of(&[("q", q), ("limit", "7"), ("projectPath", "/w/my project"), ("after", "3")]);
    let response = h.get(format!("{}?{query}", agent_chat_routes::SEARCH)).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), answer);
    assert_eq!(h.host.count(), 1);
    // The same encoding, decoded by the host: the three it asked for, in order, and nothing else.
    let forwarded = query_of(&[("q", q), ("limit", "7"), ("projectPath", "/w/my project")]);
    h.host.assert_seen(0, "GET", &format!("/search?{forwarded}"));
    h.close().await;
}

/// the host's INDEX_UNAVAILABLE 503 passes through verbatim on history and search
#[rt::test]
async fn the_hosts_index_unavailable_passes_through_on_history_and_search() {
    // A host without a usable index (driver missing, file being rebuilt) answers it itself; the client sees the host's envelope, not one the
    // proxy made up.
    let h = Harness::new().await;
    let refusal = envelope("INDEX_UNAVAILABLE", "The thread index is being rebuilt.");
    h.host.answers(503, refusal.clone());
    for url in [agent_chat_routes::history("t1"), format!("{}?q=x", agent_chat_routes::SEARCH)] {
        let response = h.get(url.clone()).await;
        assert_eq!(response.status_code, 503, "{url}");
        assert_eq!(body(&response), refusal, "{url}");
    }
    assert_eq!(h.host.count(), 2);
    h.close().await;
}

/// a host that predates the index (404 on /search) answers the unavailable search shape
#[rt::test]
async fn a_host_that_predates_the_index_answers_the_unavailable_search_shape() {
    // Until its drain-restart, a surviving older host answers `/search` with its generic route-miss 404; a current host never 404s there. The
    // palette must read "unavailable on this host", not a failure. History keeps passing the host's 404 through: there it can also mean a
    // missing thread.
    let h = Harness::new().await;
    h.host.on(|req, res, _| respond(res, 404, &route_miss(path_of(&req.url().to_string()))));

    let query = query_of(&[("q", &"ü".repeat(250)), ("limit", "5")]);
    let clamped = h.get(format!("{}?{query}", agent_chat_routes::SEARCH)).await;
    assert_eq!(clamped.status_code, 200);
    assert_eq!(body(&clamped), json!({ "query": "ü".repeat(200), "hits": [], "truncated": false, "indexed": false }));

    let bare = h.get(agent_chat_routes::SEARCH).await;
    assert_eq!(bare.status_code, 200);
    assert_eq!(body(&bare), json!({ "query": "", "hits": [], "truncated": false, "indexed": false }));
    assert_eq!(h.host.count(), 2, "the host was still asked both times");

    let history = h.get(agent_chat_routes::history("t1")).await;
    assert_eq!(history.status_code, 404);
    assert_eq!(body(&history), route_miss("/threads/t1/history"));
    h.close().await;
}

// --- the thread's prompts (the right rail's History) ---

/// a prompts read forwards before/limit verbatim, and only those, and passes the page through
#[rt::test]
async fn a_prompts_read_forwards_its_query_verbatim_and_passes_the_page_through() {
    let h = Harness::new().await;
    let page = json!({
        "threadId": "t1",
        "prompts": [{
            "messageId": "user:9",
            "turnId": "turn-4",
            "turnOrdinal": 4,
            "rewindable": true,
            "text": "fix the parser",
            "truncated": false,
            "createdAt": "2026-09-27T10:00:00.000Z",
            "seq": 120
        }],
        "before": "eyJ0IjoidDEiLCJzIjoxMjB9",
        "indexed": true
    });
    h.host.answers(200, page.clone());
    // Clamping and the cursor are the host's, in one place: both cross unchanged.
    let response = h.get(format!("{}?before=eyJ0IjoidDEifQ&limit=9999&turns=3", agent_chat_routes::prompts("t1"))).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), page);
    h.host.assert_seen(0, "GET", "/threads/t1/prompts?before=eyJ0IjoidDEifQ&limit=9999");

    h.get(agent_chat_routes::prompts("t1")).await;
    h.host.assert_seen(1, "GET", "/threads/t1/prompts");
    h.close().await;
}

/// a prompt's text is proxied with its id kept one encoded segment
#[rt::test]
async fn a_prompts_text_is_proxied_with_its_id_one_encoded_segment() {
    let h = Harness::new().await;
    let answer = json!({ "messageId": "user:9", "text": "fix the parser", "truncated": false });
    h.host.answers(200, answer.clone());
    let response = h.get(agent_chat_routes::prompt_text("t1", "user:9")).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), answer);
    h.host.assert_seen(0, "GET", "/threads/t1/prompts/user%3A9");
    h.close().await;
}

/// prompt reads for an unknown tab are 404 THREAD_NOT_FOUND and never reach the host
#[rt::test]
async fn prompt_reads_for_an_unknown_tab_are_404_and_never_reach_the_host() {
    let h = Harness::new().await;
    for url in [agent_chat_routes::prompts("ghost"), agent_chat_routes::prompt_text("ghost", "user:1")] {
        assert_error(&h.get(url).await, 404, "THREAD_NOT_FOUND");
    }
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

/// every prompt-read 404 passes through untouched — the host's own and an older host's route miss
#[rt::test]
async fn every_prompt_read_404_passes_through_untouched() {
    // A current host answers `PROMPT_NOT_FOUND` for an id it has no prompt for; a surviving older host predates both routes and answers its
    // generic route miss. Neither is interpreted, and the list's miss is NOT turned into `indexed:false` the way `/search`'s is: on a
    // per-thread route a 404 can also mean the thread is gone, and the client falls back on it itself.
    let h = Harness::new().await;
    let gone = envelope("PROMPT_NOT_FOUND", "No prompt 'user:gone' in this thread.");
    let refusal = gone.clone();
    h.host.on(move |req, res, _| {
        let url = req.url().to_string();
        let path = path_of(&url);
        if path == "/threads/t1/prompts/user%3Agone" {
            return respond(res, 404, &refusal);
        }
        respond(res, 404, &route_miss(path));
    });

    let missing = h.get(agent_chat_routes::prompt_text("t1", "user:gone")).await;
    assert_eq!((missing.status_code, body(&missing)), (404, gone));
    let old_list = h.get(format!("{}?limit=5", agent_chat_routes::prompts("t1"))).await;
    assert_eq!((old_list.status_code, body(&old_list)), (404, route_miss("/threads/t1/prompts")));
    let old_text = h.get(agent_chat_routes::prompt_text("t1", "user:1")).await;
    assert_eq!((old_text.status_code, body(&old_text)), (404, route_miss("/threads/t1/prompts/user%3A1")));
    assert_eq!(h.host.count(), 3, "the host was asked every time");
    h.close().await;
}

/// the host's `indexed:false` page and its INDEX_UNAVAILABLE 503 pass through verbatim
#[rt::test]
async fn an_unindexed_page_and_index_unavailable_pass_through_verbatim() {
    let h = Harness::new().await;
    // `catchingUp` included: the client asks again for it, and only it.
    let unindexed = json!({ "threadId": "t1", "prompts": [], "before": null, "indexed": false, "catchingUp": true });
    let refusal = envelope("INDEX_UNAVAILABLE", "Prompt history is not available on this host right now.");
    let (page, refused) = (unindexed.clone(), refusal.clone());
    h.host.on(move |req, res, _| {
        if req.url().starts_with("/threads/t1/prompts/") {
            return respond(res, 503, &refused);
        }
        respond(res, 200, &page);
    });
    let list = h.get(agent_chat_routes::prompts("t1")).await;
    assert_eq!((list.status_code, body(&list)), (200, unindexed));
    let text = h.get(agent_chat_routes::prompt_text("t1", "user:1")).await;
    assert_eq!((text.status_code, body(&text)), (503, refusal));
    h.close().await;
}

// --- Agent pages ---

const PAGE_ID: &str = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
const PAGE_CSP: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";

/// The signed path the mint answers.
async fn minted_path(h: &Harness) -> String {
    body(&h.post(agent_chat_routes::visual_url("t1", PAGE_ID), json!({})).await)["path"].as_str().unwrap().to_owned()
}

/// a page URL is minted only for a known tab and a published page's id
#[rt::test(paused)]
async fn a_page_url_is_minted_only_for_a_known_tab_and_a_published_page() {
    rt::time::mock_now(1_800_000_000_000);
    let h = Harness::new().await;
    let mint = async |id: &str, page: &str| h.app.inject(Inject::post(agent_chat_routes::visual_url(id, page))).await.unwrap();
    let minted = mint("t1", PAGE_ID).await;
    assert_eq!(minted.status_code, 200, "{}", minted.body());
    let answer = body(&minted);
    assert!(answer["path"].as_str().unwrap().starts_with(&format!("{}?exp=", agent_chat_routes::visual("t1", PAGE_ID))));
    assert!(answer["expiresAt"].as_i64().unwrap() > 1_800_000_000_000);
    assert_eq!(mint("ghost", PAGE_ID).await.status_code, 404);
    assert_eq!(mint("t1", &PAGE_ID.replace("-html", "-png")).await.status_code, 404, "an image attachment is no page");
    h.close().await;
}

/// a signed page is served under the sandbox CSP; a bad signature never reaches the host
#[rt::test]
async fn a_signed_page_is_served_under_the_sandbox_csp_and_a_bad_signature_never_reaches_the_host() {
    let dir = temp_dir("orq-visual-");
    let file = dir.write(&format!("{PAGE_ID}.html"), "<!doctype html><p>page</p>");
    let resolved: Rc<RefCell<Vec<String>>> = Rc::default();
    let resolving = resolved.clone();
    let h = Harness::with(vec![tab("t1")], |deps| {
        deps.attachment_path = Rc::new(move |_, attachment_id| {
            resolving.borrow_mut().push(attachment_id);
            let file = file.clone();
            Box::pin(async move { Ok(Some(file)) })
        });
    })
    .await;
    let path = minted_path(&h).await;
    let page = h.get(path.clone()).await;
    assert_eq!(page.status_code, 200);
    assert_eq!(page.body(), "<!doctype html><p>page</p>");
    assert_eq!(page.header("content-security-policy"), Some(PAGE_CSP));
    assert_eq!(page.header("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(page.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(page.header("cache-control"), Some("private, no-store"));
    assert_eq!(page.header("x-frame-options"), None, "the daemon never forbids its own framing here");

    let tampered = h.get(rt::re!("sig=[^&]+").replace(&path, "sig=AAAA")).await;
    assert_eq!(tampered.status_code, 403);
    assert_eq!(tampered.header("content-security-policy"), Some(PAGE_CSP));
    let unsigned = h.get(agent_chat_routes::visual("t1", PAGE_ID)).await;
    assert_eq!(unsigned.status_code, 403);
    // Another tab's id under this tab's signature.
    let crossed = h.get(path.replacen("/t1/", "/t2/", 1)).await;
    assert_eq!(crossed.status_code, 403);
    assert_eq!(*resolved.borrow(), [PAGE_ID], "only the valid request reached the host");
    h.close().await;
}

/// a signed page whose file is gone, or whose host is down, is refused plainly
#[rt::test]
async fn a_signed_page_whose_file_is_gone_or_whose_host_is_down_is_refused_plainly() {
    let h = Harness::new().await;
    let path = minted_path(&h).await;
    assert_eq!(h.get(path.clone()).await.status_code, 404);
    h.healthy.set(false);
    assert_eq!(h.get(path).await.status_code, 503);
    h.close().await;
}

/// an MCP App's request is forwarded to the host with its row, and refused before the host when it cannot be one
#[rt::test]
async fn an_mcp_apps_request_is_forwarded_with_its_row_and_refused_when_it_cannot_be_one() {
    let h = Harness::new().await;
    let result = json!({ "content": [{ "type": "text", "text": "ok" }] });
    h.host.answers(200, result.clone());
    let response = h
        .post(
            agent_chat_routes::mcp_app("t1", "item 1", McpAppOperation::CallTool),
            // A body naming another row is overridden by the route's own.
            json!({ "name": "reset", "arguments": { "hard": true }, "itemId": "forged" }),
        )
        .await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), result);
    h.host.assert_seen(0, "POST", "/threads/t1/mcp-apps/call-tool");
    assert_eq!(h.host.body(0), json!({ "name": "reset", "arguments": { "hard": true }, "itemId": "item 1" }));

    // The host's refusal reaches the client as it is: its message is what the app shows.
    h.host.answers(409, envelope("COMMAND_REJECTED", "This app cannot call that tool."));
    let refused = h.post(agent_chat_routes::mcp_app("t1", "i", McpAppOperation::CallTool), json!({})).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(body(&refused)["error"]["message"], "This app cannot call that tool.");

    let before = h.host.count();
    let unknown_operation = h.post("/api/sessions/t1/mcp-apps/i/delete", json!({})).await;
    assert_error(&unknown_operation, 404, "ITEM_NOT_FOUND");
    let ghost = h.post(agent_chat_routes::mcp_app("ghost", "i", McpAppOperation::ToolInfo), json!({})).await;
    assert_error(&ghost, 404, "THREAD_NOT_FOUND");
    h.healthy.set(false);
    let down = h.post(agent_chat_routes::mcp_app("t1", "i", McpAppOperation::ToolInfo), json!({})).await;
    assert_eq!(down.status_code, 503);
    assert_eq!(h.host.count(), before, "none of them reached the host");
    h.close().await;
}

// --- the thread's head (head-only per-call reads) ---

/// A snapshot an older host answers `…/thread` with: two settled turns and a reply.
fn head_snapshot() -> Value {
    json!({
        "head": {
            "id": "t1", "projectPath": "/w/p", "cwd": "/w/p", "title": "t1", "adapter": "claude", "refId": "claude", "accountId": "", "home": "system",
            "modelSelection": { "model": "m" }, "runtimeMode": "auto", "session": { "status": "ready", "activeTurnId": null }, "turnCount": 2, "seq": 31,
            "createdAt": "t", "updatedAt": "t"
        },
        "items": [
            { "kind": "message", "id": "u1", "role": "user", "text": "first", "turnId": "turn-1", "streaming": false, "createdAt": "t", "updatedAt": "t" },
            { "kind": "message", "id": "a2", "role": "assistant", "text": "The answer.", "turnId": "turn-2", "streaming": false, "createdAt": "t", "updatedAt": "t" }
        ],
        "turns": [
            { "turnId": "turn-1", "state": "completed", "turnCount": 1, "requestedAt": "t", "startedAt": "t", "completedAt": "t", "assistantMessageId": null, "userMessageId": "u1" },
            { "turnId": "turn-2", "state": "completed", "turnCount": 2, "requestedAt": "t", "startedAt": "t", "completedAt": "t2", "assistantMessageId": null }
        ],
        "checkpoints": [],
        "pending": { "approvals": [], "userInputs": [] },
        "roster": [],
        "seq": 31,
        "goal": null
    })
}

/// `threadHeadOf(headSnapshot, query)` as JSON.
fn head_of(query: ThreadHeadQuery) -> Value {
    let snapshot: ThreadSnapshotPayload = from_value(head_snapshot()).unwrap();
    to_value(&thread_head_of(&snapshot, &query))
}

/// The host answers `/head` with `head` (or its route miss when `head` is `None`) and `/thread` with the snapshot.
fn head_host(h: &Harness, head: Option<Value>) {
    h.host.on(move |req, res, _| {
        let url = req.url().to_string();
        match (path_of(&url), &head) {
            ("/threads/t1/head", None) => respond(res, 404, &route_miss("/threads/t1/head")),
            ("/threads/t1/head", Some(head)) => respond(res, 200, head),
            _ => respond(res, 200, &json!({ "kind": "snapshot", "thread": head_snapshot() })),
        }
    });
}

/// A harness of `t1` on a host whose instance id the test changes.
async fn on_instance(instance: &str) -> (Harness, Rc<RefCell<String>>) {
    let instance = Rc::new(RefCell::new(instance.to_owned()));
    let current = instance.clone();
    let h = Harness::with(vec![tab("t1")], |deps| deps.host_instance_id = Some(Rc::new(move || Some(current.borrow().clone())))).await;
    (h, instance)
}

/// a head read is the host's own head, its query forwarded
#[rt::test]
async fn a_head_read_is_the_hosts_own_head_its_query_forwarded() {
    let (h, _) = on_instance("host-1").await;
    let host_head = head_of(ThreadHeadQuery { reply_chars: Some(100), ..Default::default() });
    head_host(&h, Some(host_head.clone()));
    let response = h.get(format!("{}?replyChars=100&turnIds=turn-1&messageIds=u%252C1&bogus=1", agent_chat_routes::thread_head("t1"))).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(body(&response), host_head);
    // No snapshot read.
    assert_eq!(h.host.urls(), ["/threads/t1/head?replyChars=100&turnIds=turn-1&messageIds=u%252C1"]);
    h.close().await;
}

/// an older host's route miss: the head is derived from its snapshot, and that host instance is not asked again
#[rt::test]
async fn an_older_hosts_route_miss_derives_the_head_and_that_instance_is_not_asked_again() {
    let (h, instance) = on_instance("host-old").await;
    head_host(&h, None);
    let url = format!("{}?replyChars=5&turnIds=turn-1", agent_chat_routes::thread_head("t1"));
    let first = h.get(url.clone()).await;
    assert_eq!(first.status_code, 200);
    let query = ThreadHeadQuery { reply_chars: Some(5), turn_ids: Some(vec!["turn-1".into()]), message_ids: None };
    assert_eq!(body(&first), head_of(query), "the same head the host would serve");
    assert_eq!(body(&first)["lastReply"]["text"], "The a");
    assert_eq!(h.host.paths(), ["/threads/t1/head", "/threads/t1/thread"]);
    // Remembered for this host instance: straight to the snapshot.
    let second = h.get(url).await;
    assert_eq!(body(&second), body(&first));
    assert_eq!(h.host.paths()[2..], ["/threads/t1/thread"]);
    // A restart or a handover brings another instance: asked afresh, and now it serves the route.
    *instance.borrow_mut() = "host-new".into();
    let host_head = head_of(ThreadHeadQuery::default());
    head_host(&h, Some(host_head.clone()));
    let third = h.get(agent_chat_routes::thread_head("t1")).await;
    assert_eq!(body(&third), host_head);
    assert_eq!(h.host.paths()[3..], ["/threads/t1/head"]);
    h.close().await;
}

/// a head the host refuses for its own reason passes through, never falling back; an unknown tab never reaches the host
#[rt::test]
async fn a_head_the_host_refuses_passes_through_never_falling_back() {
    let (h, _) = on_instance("host-1").await;
    h.host.answers(404, envelope("THREAD_NOT_FOUND", "Thread 't1' was not found."));
    let gone = h.get(agent_chat_routes::thread_head("t1")).await;
    assert_eq!(gone.status_code, 404);
    assert_eq!(body(&gone)["error"]["message"], "Thread 't1' was not found.");
    assert_eq!(h.host.count(), 1);
    let ghost = h.get(agent_chat_routes::thread_head("ghost")).await;
    assert_eq!(ghost.status_code, 404);
    assert_eq!(h.host.count(), 1);
    h.healthy.set(false);
    assert_eq!(h.get(agent_chat_routes::thread_head("t1")).await.status_code, 503);
    h.close().await;
}

/// a route miss is remembered only for a host instance adopted before AND after the answer
#[rt::test]
async fn a_route_miss_is_remembered_only_for_an_instance_adopted_before_and_after() {
    let (h, instance) = on_instance("host-old").await;
    head_host(&h, None);
    // The handover lands while the old host answers its route miss.
    let answer = h.host.handler.borrow().clone();
    h.host.on(move |req, res, body| {
        if req.url().starts_with("/threads/t1/head") {
            *instance.borrow_mut() = "host-new".into();
        }
        answer(req, res, body);
    });
    let first = h.get(agent_chat_routes::thread_head("t1")).await;
    let host_head = head_of(ThreadHeadQuery::default());
    assert_eq!(body(&first), host_head, "this read still answers, from the snapshot");
    // Not pinned to the fallback: the new instance is asked for its head.
    head_host(&h, Some(host_head.clone()));
    let second = h.get(agent_chat_routes::thread_head("t1")).await;
    assert_eq!(body(&second), host_head);
    assert_eq!(h.host.paths(), ["/threads/t1/head", "/threads/t1/thread", "/threads/t1/head"]);
    h.close().await;
}

/// a head lookup past the cap is refused 400 INVALID_COMMAND, before the host is asked
#[rt::test]
async fn a_head_lookup_past_the_cap_is_refused_before_the_host_is_asked() {
    let (h, _) = on_instance("host-1").await;
    head_host(&h, Some(head_of(ThreadHeadQuery::default())));
    let ids = (0..=THREAD_HEAD_LOOKUP_MAX).map(|i| format!("t{i}")).collect::<Vec<_>>().join(",");
    let refused = h.get(format!("{}?turnIds={ids}", agent_chat_routes::thread_head("t1"))).await;
    assert_error(&refused, 400, "INVALID_COMMAND");
    assert_eq!(h.host.count(), 0);
    h.close().await;
}

// --- an Agent Profile chat's composer catalog ---

/// a profile chat's catalog is its live session's report, else the profile's own items — a Global chat's is none, without asking the host
#[rt::test]
async fn a_profile_chats_catalog_is_its_sessions_report_else_the_profiles_own_items() {
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let asking = asked.clone();
    let slash_commands = json!([{ "name": "compact" }, { "name": "ship" }]);
    let skills = json!([{ "name": "cut", "path": "/profile/cut/SKILL.md", "enabled": true, "scope": "profile" }]);
    let offered =
        ProfileCatalog { slash_commands: from_value(slash_commands.clone()).unwrap(), skills: from_value(skills.clone()).unwrap() };
    let h = Harness::with(vec![tab("t1"), profile_tab("p1", "editor")], |deps| {
        deps.profile_catalog = Some(Rc::new(move |summary| {
            asking.borrow_mut().push(summary.id);
            let offered = offered.clone();
            Box::pin(async move { Ok(Some(offered)) })
        }));
    })
    .await;
    // Global: none, and the host is never asked.
    let global = h.get(agent_chat_routes::catalog("t1")).await;
    assert_eq!(global.status_code, 200);
    assert_eq!(body(&global), json!({ "threadId": "t1", "source": "none", "slashCommands": [], "skills": [] }));
    assert_eq!(h.host.count(), 0);

    // A live report wins.
    let live = json!([{ "name": "profile-skill", "description": "Mine" }]);
    h.host.answers(200, json!({ "live": true, "slashCommands": live, "skills": [] }));
    let session = h.get(agent_chat_routes::catalog("p1")).await;
    assert_eq!(body(&session), json!({ "threadId": "p1", "source": "session", "slashCommands": live, "skills": [] }));
    assert_eq!(h.host.urls(), ["/threads/p1/catalog"]);
    assert!(asked.borrow().is_empty());

    // No live session, an older host's route miss, an unhealthy host: the profile's own items.
    let fallback = json!({ "threadId": "p1", "source": "profile", "slashCommands": slash_commands, "skills": skills });
    h.host.answers(200, json!({ "live": false, "slashCommands": [], "skills": [] }));
    assert_eq!(body(&h.get(agent_chat_routes::catalog("p1")).await), fallback);
    h.host.answers(404, envelope("THREAD_NOT_FOUND", "No route for GET /threads/p1/catalog"));
    assert_eq!(body(&h.get(agent_chat_routes::catalog("p1")).await), fallback);
    h.healthy.set(false);
    let before = h.host.count();
    assert_eq!(body(&h.get(agent_chat_routes::catalog("p1")).await), fallback);
    assert_eq!(h.host.count(), before, "an unhealthy host is not asked");
    assert_eq!(*asked.borrow(), ["p1", "p1", "p1"]);

    assert_eq!(h.get(agent_chat_routes::catalog("nope")).await.status_code, 404);
    h.close().await;
}

/// a profile chat with no profile catalog to offer — or one that fails — answers its profile's, empty: never none (the provider's Global)
#[rt::test]
async fn a_profile_chat_with_no_catalog_to_offer_answers_its_profiles_empty() {
    let fail = Rc::new(Cell::new(false));
    let failing = fail.clone();
    let h = Harness::with(vec![profile_tab("p1", "gone")], |deps| {
        deps.profile_catalog = Some(Rc::new(move |_| {
            let fail = failing.get();
            Box::pin(async move { if fail { Err(Error::new("profile store unreadable")) } else { Ok(None) } })
        }));
    })
    .await;
    h.host.answers(200, json!({ "live": false, "slashCommands": [], "skills": [] }));
    for failing in [false, true] {
        fail.set(failing);
        let response = h.get(agent_chat_routes::catalog("p1")).await;
        assert_eq!(response.status_code, 200);
        assert_eq!(body(&response), json!({ "threadId": "p1", "source": "profile", "slashCommands": [], "skills": [] }));
    }
    h.close().await;
}

// --- on-demand agent rows ---

/// the on-demand opt-in passes through on both reads, and only its one value
#[rt::test]
async fn the_on_demand_opt_in_passes_through_on_both_reads_and_only_its_one_value() {
    let h = Harness::new().await;
    h.host.on(|req, res, _| {
        if req.url().contains("/events") {
            ndjson(res);
            return res.end_with(format!("{}\n", json!({ "kind": "synchronized", "hostInstanceId": "host-1", "streamId": "s-1" })));
        }
        respond(res, 200, &json!({ "kind": "snapshot", "thread": { "seq": 2 } }));
    });
    let (thread, events) = (agent_chat_routes::thread("t1"), agent_chat_routes::events("t1"));
    h.get(format!("{thread}?agentRows=on-demand")).await;
    h.get(format!("{thread}?after=3&agentRows=on-demand")).await;
    h.get(format!("{thread}?agentRows=everything")).await;
    let stream = h.get(format!("{events}?after=4&agentRows=on-demand")).await;
    h.get(events).await;
    let expected = [
        "/threads/t1/thread?agentRows=on-demand",
        "/threads/t1/thread?after=3&agentRows=on-demand",
        "/threads/t1/thread",
        "/threads/t1/events?after=4&agentRows=on-demand",
        "/threads/t1/events",
    ];
    assert_eq!(h.host.urls(), expected);
    assert_eq!(json::parse(stream.body().trim()).unwrap()["streamId"], "s-1", "the stream's id reaches the client");
    h.close().await;
}

/// POST agent-rows is forwarded to the host as it is, and its answers come back verbatim
#[rt::test]
async fn post_agent_rows_is_forwarded_as_it_is_and_its_answers_come_back_verbatim() {
    let h = Harness::new().await;
    h.host.on(|_, res, body| {
        if json::parse(body).unwrap()["streamId"] == "gone" {
            return respond(res, 404, &envelope("STREAM_NOT_FOUND", "That stream is no longer open."));
        }
        respond(res, 200, &json!({ "ok": true }));
    });
    let payload = json!({ "streamId": "s-1", "agentIds": ["a", "b"] });
    let ok = h.post(agent_chat_routes::agent_rows("t1"), payload.clone()).await;
    assert_eq!((ok.status_code, body(&ok)), (200, json!({ "ok": true })));
    // The daemon's own credential, never the client's.
    h.host.assert_seen(0, "POST", "/threads/t1/agent-rows");
    assert_eq!(h.host.body(0), payload);
    let gone = h.post(agent_chat_routes::agent_rows("t1"), json!({ "streamId": "gone", "agentIds": ["a"] })).await;
    assert_error(&gone, 404, "STREAM_NOT_FOUND");
    // No tab: never reaches the host. A host that is down: 503.
    let none = h.post(agent_chat_routes::agent_rows("t9"), payload.clone()).await;
    assert_eq!(none.status_code, 404);
    h.healthy.set(false);
    let down = h.post(agent_chat_routes::agent_rows("t1"), payload).await;
    assert_eq!(down.status_code, 503);
    assert_eq!(h.host.count(), 2);
    h.close().await;
}
