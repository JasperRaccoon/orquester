//! No TS counterpart here (`host.test.ts` and `definitions.test.ts` are ported in `orq-auth-1`, over its test toolkit): the host over a
//! toolkit of its own, for the orderings a port can lose.
use super::definitions::serialize_chat_tools;
use super::*;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, OrquesterTool, ScopeClaim, Tier, ToolAnnotations, ToolArgs, ToolResultKind, ToolSpec, ToolsetId,
};
use rt::fetch::{RequestInit, fetch};
use rt::http::HttpHeaders;
use zod::z;

fn tool(name: &str, input: zod::ZodRawShape) -> OrquesterTool {
    let spec = ToolSpec {
        name: name.to_owned(),
        title: name.to_owned(),
        description: "A tool.".to_owned(),
        input,
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: ToolAnnotations::default(),
        result_kind: ToolResultKind::Json,
    };
    OrquesterTool::new(spec, |_: ToolArgs, _| async { Ok(ScopeClaim::default()) }, |_, _| async { Ok(Map::new()) })
}

fn tools() -> Rc<[AnyOrquesterTool]> {
    ["echo", "pixel", "secret"]
        .map(|name| {
            Rc::new(OrquesterTool { secret_result_keys: vec!["token".into()], ..tool(name, zod::ZodRawShape::from([("text".to_owned(), z::string())])) })
        })
        .into()
}

fn manifest(tools: &[&str], deny: &[&str], seq: Option<i64>) -> SessionToolsManifest {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    SessionToolsManifest { tools: owned(tools), deny: owned(deny), seq, epoch: seq.map(|_| "e1".to_owned()), ..Default::default() }
}

fn codex() -> SessionToolsLaunch {
    SessionToolsLaunch { agent: AgentAdapterId::Codex, home: "system".into(), project: "/p".into() }
}

/// What the daemon says when asked, and the gate its answers wait at.
#[derive(Clone)]
struct Daemon {
    says: Rc<RefCell<ManifestAnswer>>,
    gate: Rc<RefCell<Promise<()>>>,
}
impl Daemon {
    fn new(says: ManifestAnswer) -> Self {
        Self { says: Rc::new(RefCell::new(says)), gate: Rc::new(RefCell::new(Promise::resolved(()))) }
    }
    fn close_gate(&self) -> Deferred<()> {
        let gate = Deferred::new();
        self.gate.replace(gate.promise());
        gate
    }
    fn options(&self, forward: ForwardSessionToolCall) -> CreateSessionToolsHostOptions {
        let daemon = self.clone();
        let ask: FetchSessionToolsManifest = Rc::new(move |_| {
            let (daemon, gate) = (daemon.clone(), daemon.gate.borrow().clone());
            Box::pin(async move {
                gate.await;
                daemon.says.borrow().clone()
            })
        });
        CreateSessionToolsHostOptions {
            definitions: Some(rt::spawn(build_chat_tool_definitions(Some(tools())))),
            known_names: Some(known_session_tool_names(Some(&tools()))),
            ..CreateSessionToolsHostOptions::new(forward, ask)
        }
    }
    fn host(&self) -> Rc<dyn SessionToolsHost> {
        create_session_tools_host(self.options(Rc::new(|call, _| Box::pin(async move { CallToolResult::text(format!("{} {}", call.thread_id, call.name)) }))))
    }
}

fn names(prepared: &PreparedSessionTools) -> Vec<&str> {
    prepared.names.iter().map(String::as_str).collect()
}

#[rt::test]
async fn an_entry_drops_what_tells_a_model_nothing_but_no_argument_name() {
    let input = zod::ZodRawShape::from([
        ("$schema".to_owned(), z::string().min(1).max(2000)),
        ("nested".to_owned(), z::object([("maxLength", z::string().max(20))])),
    ]);
    let listed = serialize_chat_tools(&[
        Rc::new(OrquesterTool { always_load: true, chat_note: Some("In chat.".into()), ..tool("loaded", input) }),
        Rc::new(tool("bare", zod::ZodRawShape::new())),
    ])
    .await
    .unwrap();
    assert_eq!(
        json::stringify(&listed),
        concat!(
            r#"[{"name":"loaded","title":"loaded","description":"A tool. In chat.","inputSchema":{"type":"object","properties":{"#,
            r#""$schema":{"type":"string"},"nested":{"type":"object","properties":{"maxLength":{"type":"string","maxLength":20}},"#,
            r#""required":["maxLength"]}},"required":["$schema","nested"]},"annotations":{},"_meta":{"anthropic/alwaysLoad":true}},"#,
            r#"{"name":"bare","title":"bare","description":"A tool.","inputSchema":{"type":"object","properties":{}},"annotations":{}}]"#
        )
    );
}

#[rt::test]
async fn a_credential_lists_its_threads_manifest_and_dies_with_its_grant() {
    let host = Daemon::new(manifest(&["pixel", "from_the_future"], &["remote"], None).into()).host();
    let grant = host.issue("thread-a", codex()).await.unwrap();
    assert_eq!((names(&grant.prepared), grant.prepared.deny.as_slice()), (vec!["pixel"], &["remote".to_owned()][..]));
    let ask = async |body: &str| {
        let headers = [("content-type", "application/json"), ("accept", "application/json, text/event-stream"), ("authorization", &grant.authorization)];
        let init = RequestInit { method: Some("POST".into()), headers: HttpHeaders::from(headers).into(), body: body.to_owned().into(), ..Default::default() };
        let response = fetch(grant.url.as_str(), init).await.unwrap();
        (response.status(), response.json().await.unwrap())
    };
    let (status, listed) = ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).await;
    assert_eq!((status, listed["result"]["tools"][0]["name"].as_str()), (200, Some("pixel")));
    let (_, called) = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo"}}"#).await;
    assert_eq!(called["result"]["content"][0]["text"], "thread-a echo");
    grant.revoke();
    assert_eq!(ask(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).await.0, 401);
    assert!(host.current("thread-a").is_none());
    host.stop().await;
    let error = host.issue("thread-a", codex()).await.err().unwrap();
    assert_eq!(error.message(), "session tools: the host is stopping");
}

#[rt::test(paused)]
async fn denials_never_known_are_waited_for_then_refuse_the_launch() {
    let daemon = Daemon::new(ManifestAnswer::Unavailable);
    let host = daemon.host();
    // Nothing comes before the bound.
    let refused = host.prepare("thread-a", codex()).await.err().unwrap();
    assert!(is_session_tools_denials_unknown(&refused));
    assert_eq!(refused.code(), Some("SESSION_TOOLS_DENIALS_UNKNOWN"));
    // A push for the thread ends the wait, and has nothing left to apply.
    let listener: LiveSessionToolsListener = Rc::new(|_| Box::pin(async { Ok(true) }));
    let launch = host.launch_in_process("thread-a", codex(), listener);
    let applied = host.apply_manifest("thread-a", manifest(&["echo"], &["remote"], Some(4)));
    let launched = launch.await.unwrap();
    assert_eq!((names(&launched.prepared), launched.prepared.source), (vec!["echo"], PreparedSessionToolsSource::Manifest));
    assert_eq!(applied.await, SessionToolsApplied::Unchanged);
    // Another thread of the key takes the same denials, without the stamp; another key never does.
    let copy = host.prepare("thread-b", codex()).await.unwrap();
    assert_eq!((copy.source, copy.seq, copy.deny.as_slice()), (PreparedSessionToolsSource::Fallback, None, &["remote".to_owned()][..]));
    let elsewhere = host.prepare("thread-b", SessionToolsLaunch { home: "acct-2".into(), ..codex() });
    host.abort_thread_calls("thread-b");
    assert!(is_session_tools_denials_unknown(&elsewhere.await.err().unwrap()), "an interrupt ends the wait");
    launched.release();
    assert!(host.current("thread-a").is_none());
}

#[rt::test]
async fn refreshes_queued_behind_a_launch_are_judged_in_order_against_what_it_read() {
    let daemon = Daemon::new(manifest(&["echo", "pixel"], &[], Some(10)).into());
    let host = daemon.host();
    let gate = daemon.close_gate();
    let told: Rc<RefCell<Vec<String>>> = Rc::default();
    let telling = told.clone();
    let listener: LiveSessionToolsListener = Rc::new(move |next| {
        telling.borrow_mut().push(names(&next).join(","));
        Box::pin(async { Ok(true) })
    });
    let launch = host.launch_in_process("thread-c", codex(), listener);
    let newest = host.apply_manifest("thread-c", manifest(&["echo"], &[], Some(12)));
    let older = host.apply_manifest("thread-c", manifest(&["pixel"], &[], Some(11)));
    gate.resolve(());
    assert_eq!(names(&launch.await.unwrap().prepared), ["echo", "pixel"]);
    assert_eq!((newest.await, older.await), (SessionToolsApplied::Live, SessionToolsApplied::Superseded));
    assert_eq!(*told.borrow(), ["echo"]);
    assert_eq!(names(&host.current("thread-c").unwrap()), ["echo"]);
    // A changed denial rides the launch: it waits for a restart.
    assert_eq!(host.apply_manifest("thread-c", manifest(&["echo"], &["remote"], Some(13))).await, SessionToolsApplied::NextIdle);
    assert!(host.needs_restart("thread-c"));
}

#[rt::test]
async fn an_interrupt_aborts_the_threads_calls_and_a_secret_is_told_before_the_result() {
    let forward: ForwardSessionToolCall = Rc::new(|call, signal| {
        Box::pin(async move {
            if call.name == "echo" {
                signal.wait().await;
                return cancelled_result();
            }
            let structured = json!({ "token": "s3cret", "other": "x" }).as_object().cloned();
            CallToolResult { structured_content: structured, ..CallToolResult::default() }
        })
    });
    let secrets: Rc<RefCell<Vec<String>>> = Rc::default();
    let hearing = secrets.clone();
    let host = create_session_tools_host(CreateSessionToolsHostOptions {
        on_secret_values: Some(Rc::new(move |thread_id, values| hearing.borrow_mut().push(format!("{thread_id}: {}", values.join(","))))),
        ..Daemon::new(ManifestAnswer::Legacy).options(forward)
    });
    let call = |thread_id: &str, name: &str| {
        let (thread_id, name) = (thread_id.to_owned(), name.to_owned());
        host.call(SessionToolsCallInput { thread_id, name, arguments: json!({}), call_id: None, signal: None })
    };
    let (a, b) = (call("thread-a", "echo"), call("thread-b", "echo"));
    host.abort_thread_calls("thread-a");
    assert_eq!(a.await.is_error, Some(true));
    assert!(!b.is_settled());
    host.abort_thread_calls("thread-b");
    b.await;
    call("thread-a", "secret").await;
    assert_eq!(*secrets.borrow(), ["thread-a: s3cret"]);
    let unknown = call("thread-a", "nope").await;
    assert!(unknown.content[0].as_text().unwrap().contains("Session tool nope not found."));
}

#[rt::test]
async fn a_dead_daemon_answers_the_restart_message_and_a_cancel_the_cancelled_one() {
    let dir = rt::testing::temp_dir("session-tools-forward-");
    let socket_path = dir.join("daemon.sock");
    let options = {
        let socket_path = socket_path.clone();
        self::forwarder::DaemonForwarderOptions { socket_path: Rc::new(move || socket_path.clone()), token: "t".into() }
    };
    let forward = create_daemon_forwarder(options);
    let call = || SessionToolCallRequest { thread_id: "t".into(), call_id: "c".into(), name: "echo".into(), arguments: Some(json!({})) };
    let down = forward(call(), AbortSignal::never()).await;
    assert_eq!(down, orq_session_tools_1::session_tools::results::daemon_unavailable_result());

    let entered = Deferred::new();
    let (asked, dropped) = (entered.clone(), Deferred::new());
    let gone = dropped.clone();
    let server = rt::http::create_server(move |_, res| {
        let gone = gone.clone();
        res.on_close(move || {
            gone.resolve(());
        });
        asked.resolve(());
    });
    server.listen(socket_path.as_str()).await.unwrap();
    let controller = AbortController::new();
    let pending = forward(call(), controller.signal());
    entered.promise().await;
    controller.abort();
    assert_eq!(pending.await, cancelled_result());
    // The connection is dropped with it, which is how the daemon learns.
    dropped.promise().await;
    let closed = server.close();
    server.close_all_connections();
    let _ = closed.await;
}

#[rt::test]
async fn a_daemons_answer_is_the_result_and_its_refusals_and_odd_fields_cost_no_more_than_themselves() {
    let dir = rt::testing::temp_dir("session-tools-answers-");
    let socket_path = dir.join("daemon.sock");
    let reply: Rc<RefCell<(i64, String)>> = Rc::default();
    let replying = reply.clone();
    let server = rt::http::create_server(move |_, res| {
        let (status, body) = replying.borrow().clone();
        res.write_head(status, HttpHeaders::from([("content-type", "application/json")])).unwrap();
        res.end_with(body);
    });
    server.listen(socket_path.as_str()).await.unwrap();
    let forward = create_daemon_forwarder(self::forwarder::DaemonForwarderOptions { socket_path: Rc::new(move || socket_path.clone()), token: "t".into() });
    let refused = |code: &str, message: &str| json::stringify(&error_result(code, message));
    let no_result = refused("INTERNAL", "The daemon answered with no result.");
    let restarting = json::stringify(&orq_session_tools_1::session_tools::results::daemon_unavailable_result());
    let huge = format!(r#"{{"content":[],"x":"{}"}}"#, "x".repeat(32 * 1024 * 1024));
    let whole = r#"{"content":[{"type":"text","text":"hi"}],"structuredContent":{"a":1},"isError":false,"later":[1]}"#;
    let odd = r#"{"content":[{"type":"from_the_future"},{"type":"text","text":"hi"},7],"structuredContent":[1],"isError":"no","_meta":3}"#;
    for (status, body, expected) in [
        (200, whole, whole.to_owned()),
        (200, odd, r#"{"content":[{"type":"text","text":"hi"}]}"#.to_owned()),
        (200, r#"{"content":"hi"}"#, no_result.clone()),
        (200, "[]", no_result.clone()),
        (200, "not json", no_result),
        (200, &huge, refused("RESULT_TOO_LARGE", "The tool's result was too large to return.")),
        (404, r#"{"code":7}"#, refused("THREAD_NOT_FOUND", "The daemon refused the call (HTTP 404).")),
        (401, "", refused("UNAUTHORIZED", "The daemon refused the call (HTTP 401).")),
        (500, "null", refused("UNAVAILABLE", "The daemon refused the call (HTTP 500).")),
        (409, r#"{"code":"BUSY","message":"Later."}"#, refused("BUSY", "Later.")),
        (503, r#"{"code":"BUSY","message":"Later."}"#, restarting),
    ] {
        reply.replace((status, body.to_owned()));
        let call = SessionToolCallRequest { thread_id: "t".into(), call_id: "c".into(), name: "echo".into(), arguments: None };
        let result = forward(call, AbortSignal::never()).await;
        assert_eq!(json::stringify(&result), expected, "HTTP {status} {}", str16::slice(body, 0, 80));
    }
    let closed = server.close();
    server.close_all_connections();
    let _ = closed.await;
}
