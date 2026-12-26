//! Over loopback, against the original in either place: what a client sees is `tests/golden/live.json`, which the original
//! saw of itself (`tests/oracle/live.mjs`).
use crate::client::sse::SSEClientTransport;
use crate::client::streamable_http::StreamableHTTPClientTransport;
use crate::client::{Client, ClientOptions};
use crate::in_memory::InMemoryTransport;
use crate::server::streamable_http::StreamableHTTPServerTransport;
use crate::server::web_standard_streamable_http::StreamableHTTPServerTransportOptions;
use crate::shared::protocol::RequestOptions;
use crate::shared::transport::Transport;
use crate::testing::{error_json, golden, make_server};
use crate::types::*;
use rt::abort::AbortController;
use rt::http::{Server, create_server};
use rt::json::{self, Map, Value, stringify};
use rt::process::{ChildProcess, SpawnOptions};
use rt::url::Url;
use rt::{Deferred, Error, Result, spawn};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The HTTP server of `live.mjs`: `json` or `sse`.
async fn serve(kind: &str) -> Server {
    let (json_kind, sessions) = (kind == "json", Rc::new(RefCell::new(HashMap::<String, Rc<StreamableHTTPServerTransport>>::new())));
    let front = create_server(move |req, res| {
        let (sessions, req, res) = (sessions.clone(), req.clone(), res.clone());
        spawn(async move {
            let known = req.header("mcp-session-id").and_then(|id| sessions.borrow().get(&id).cloned());
            let transport = match known {
                Some(transport) => transport,
                None if json_kind => {
                    let transport = StreamableHTTPServerTransport::new(StreamableHTTPServerTransportOptions { enable_json_response: true, ..Default::default() });
                    let t = transport.clone();
                    res.on_close(move || {
                        let t = t.clone();
                        spawn(async move { t.close().await }).detach();
                    });
                    make_server(|_| {}).connect(transport.clone()).await.unwrap();
                    transport
                }
                None => {
                    let made: Rc<RefCell<Option<Rc<StreamableHTTPServerTransport>>>> = Rc::default();
                    let (began, all, over) = (made.clone(), sessions.clone(), sessions);
                    let transport = StreamableHTTPServerTransport::new(StreamableHTTPServerTransportOptions {
                        session_id_generator: Some(Rc::new(rt::crypto::random_uuid)),
                        onsessioninitialized: Some(Rc::new(move |id| {
                            all.borrow_mut().insert(id, began.take().unwrap());
                            Box::pin(async { Ok(()) })
                        })),
                        onsessionclosed: Some(Rc::new(move |id| {
                            over.borrow_mut().remove(&id);
                            Box::pin(async { Ok(()) })
                        })),
                        ..Default::default()
                    });
                    *made.borrow_mut() = Some(transport.clone());
                    make_server(|_| {}).connect(transport.clone()).await.unwrap();
                    transport
                }
            };
            transport.handle_request(&req, &res, None).await;
        })
        .detach();
    });
    front.listen((0, "127.0.0.1")).await.unwrap();
    front
}

fn put<T: Serialize>(log: &mut Map<String, Value>, name: &str, result: Result<T>) {
    log.insert(name.into(), result.map_or_else(|e| error_json(&e), |v| json::to_value(&v)));
}
/// The client of `live.mjs`.
async fn look(kind: &str, transport: Rc<dyn Transport>, http: Option<Rc<StreamableHTTPClientTransport>>) -> Value {
    let c = Client::new(Implementation::new("live", "1"), ClientOptions { capabilities: Some(json!({ "roots": {} })), ..ClientOptions::default() });
    let mut log = Map::new();
    let (logs, lists) = (Rc::new(RefCell::new(vec![])), Rc::new(Cell::new(0)));
    let (changed, logged) = (Rc::new(RefCell::new(Deferred::new())), Deferred::new());
    c.set_request_handler(ListRootsRequestSchema, |_, _| async { Ok(json!({ "roots": [{ "uri": "file:///r", "name": "é" }] })) }).unwrap();
    let (heard, told) = (logs.clone(), logged.clone());
    c.set_notification_handler(LoggingMessageNotificationSchema, move |n| {
        heard.borrow_mut().push(n.params);
        told.resolve(());
        async { Ok(()) }
    });
    let (count, told) = (lists.clone(), changed.clone());
    c.set_notification_handler(ToolListChangedNotificationSchema, move |_| {
        count.set(count.get() + 1);
        told.borrow().resolve(());
        async { Ok(()) }
    });
    put(&mut log, "connect", c.connect(transport.clone()).await);
    let version = http.as_ref().and_then(|t| t.protocol_version());
    let id = kind != "sse" || transport.session_id().is_some_and(|id| id.len() == 36);
    log.insert("server".into(), json!([c.get_server_capabilities(), c.get_server_version(), c.get_instructions(), version, id]));
    put(&mut log, "tools", c.list_tools(None).await);
    put(&mut log, "ping", c.ping(RequestOptions::default()).await);
    let echo = CallToolRequestParams {
        name: "echo".into(),
        arguments: json!({ "text": "héllo 😀\n", "list": [{ "id": "1", "at": 2.5 }] }).as_object().cloned(),
        _meta: json!({ "x/y": 1 }).as_object().cloned(),
        ..CallToolRequestParams::default()
    };
    put(&mut log, "echo", c.call_tool_with(echo, RequestOptions::default()).await);
    let big = c.call_tool("echo", json!({ "text": "€".repeat(60000) })).await;
    put(&mut log, "big", big.map(|r| rt::str16::len(r.content[0].as_text().unwrap())));
    for (name, tool, args) in [
        ("invalid", "echo", json!({ "text": 5 })),
        ("unknown", "nope", Value::Null),
        ("url", "throws", json!({ "how": "url" })),
        ("malformed", "throws", json!({ "how": "malformed" })),
        ("output", "output", json!({ "mode": "error" })),
        ("content", "content", Value::Null),
    ] {
        put(&mut log, name, c.call_tool(tool, args).await);
    }
    put(&mut log, "no method", c.request(Request::new("own/thing", json!({ "a": 1 })), EmptyResultSchema, RequestOptions::default()).await);
    put(&mut log, "resources", c.request(Request::new("resources/list", json!({ "cursor": "c" })), ListResourcesResultSchema, RequestOptions::default()).await);
    let many = [1, 2, 3, 4, 5].map(|n| {
        let c = c.clone();
        async move { c.call_tool("echo", json!({ "text": n.to_string() })).await }
    });
    put(&mut log, "many", rt::promise::all(many).await);
    let wait = |options: RequestOptions| {
        let (c, params) = (c.clone(), CallToolRequestParams { name: "wait".into(), ..CallToolRequestParams::default() });
        spawn(async move { c.call_tool_with(params, options).await })
    };
    put(&mut log, "timeout", wait(RequestOptions { timeout: Some(60), ..RequestOptions::default() }).await);
    let abort = AbortController::new();
    let waiting = wait(RequestOptions { signal: Some(abort.signal()), ..RequestOptions::default() });
    abort.abort_with(Error::new("enough"));
    put(&mut log, "cancelled", waiting.await);
    if kind != "json" {
        let progress = Rc::new(RefCell::new(vec![]));
        let heard = progress.clone();
        let params = CallToolRequestParams { name: "progress".into(), arguments: json!({ "steps": 3 }).as_object().cloned(), ..CallToolRequestParams::default() };
        let options = RequestOptions { onprogress: Some(Rc::new(move |p| heard.borrow_mut().push(p))), ..RequestOptions::default() };
        put(&mut log, "progress", c.call_tool_with(params, options).await);
        let progress = if kind == "sse" { progress.take() } else { vec![] };
        log["progress"] = json!([log["progress"], progress]);
        put(&mut log, "ask", c.call_tool("ask", Value::Null).await);
        put(&mut log, "level", c.set_logging_level(LoggingLevel::Info, RequestOptions::default()).await);
        // The stream of a GET is a request of its own: it is open once something came through it.
        loop {
            let now = changed.replace(Deferred::new());
            let heard = changed.borrow().promise();
            drop(now);
            c.call_tool("change", json!({ "what": "disable" })).await.unwrap();
            if rt::time::timeout(100, heard).await.is_some() {
                break;
            }
        }
        put(&mut log, "disabled", c.call_tool("echo", json!({ "text": "x" })).await);
        let names: Vec<String> = c.list_tools(None).await.unwrap().tools.into_iter().map(|t| t.name).collect();
        log.insert("listed".into(), json!(names));
        put(&mut log, "log", c.call_tool("log", json!({ "level": "error" })).await);
        logged.promise().await;
        log.insert("heard".into(), json!([*logs.borrow(), lists.get() > 0]));
    }
    if let Some(http) = http.filter(|_| kind == "sse") {
        put(&mut log, "terminate", http.terminate_session().await);
        log.insert("session".into(), json!(http.session_id()));
    }
    put(&mut log, "close", c.close().await);
    put(&mut log, "after", c.ping(RequestOptions::default()).await);
    Value::Object(log)
}
fn url(port: impl std::fmt::Display) -> Url {
    Url::parse(&format!("http://127.0.0.1:{port}/mcp")).unwrap()
}
async fn look_at(kind: &str, port: &str) -> Value {
    if kind == "legacy" {
        return look(kind, SSEClientTransport::new(url(port), Default::default()), None).await;
    }
    let transport = StreamableHTTPClientTransport::new(url(port), Default::default());
    look(kind, transport.clone(), Some(transport)).await
}
#[track_caller]
fn same(kind: &str, got: &Value, want: &Value) {
    let (got, want) = (got.as_object().unwrap(), want.as_object().unwrap());
    for (name, want) in want {
        let got = got.get(name).map_or("nothing".into(), stringify);
        assert!(got == stringify(want), "{kind}, {name}:\n  node {want}\n  rust {got}");
    }
    assert_eq!(got.len(), want.len());
}
/// The original, as a process.
fn node(args: &[&str]) -> ChildProcess {
    let script = format!("{}/tests/oracle/live.mjs", env!("CARGO_MANIFEST_DIR"));
    rt::process::spawn("node", &[&[script.as_str()], args].concat(), SpawnOptions::default()).unwrap()
}

#[rt::test]
async fn our_client_sees_of_the_original_what_the_original_sees() {
    let want = golden("live");
    for kind in ["json", "sse", "legacy"] {
        let server = node(&["server", kind]);
        let port = server.stdout().once_data().await.unwrap();
        same(kind, &look_at(kind, String::from_utf8_lossy(&port).trim()).await, &want[kind]);
        server.stdin().end();
        server.exited().await.unwrap();
    }
}
#[rt::test]
async fn the_original_sees_of_our_server_what_it_sees_of_itself() {
    let want = golden("live");
    for kind in ["json", "sse"] {
        let front = serve(kind).await;
        let client = node(&["client", kind, url(front.port()).href()]);
        let (out, err) = (client.stdout(), client.stderr());
        let (out, err) = futures::join!(out.collect_text(), err.collect_text());
        assert_eq!(err.unwrap(), "");
        same(kind, &json::parse(&out.unwrap()).unwrap(), &want[kind]);
        front.close_all_connections();
        front.close().await.unwrap();
    }
}
#[rt::test]
async fn our_client_sees_the_same_of_our_server() {
    let mut want = golden("live");
    for kind in ["json", "sse"] {
        let front = serve(kind).await;
        same(kind, &look_at(kind, &front.port().to_string()).await, &want[kind]);
        front.close_all_connections();
        front.close().await.unwrap();
    }
    let (ours, theirs) = InMemoryTransport::create_linked_pair();
    make_server(|_| {}).connect(theirs).await.unwrap();
    // It has no sessions, nor a header for the version, and loses no progress.
    let mut got = look("memory", ours, None).await;
    let legacy = &mut want["legacy"];
    got["progress"] = legacy["progress"].clone();
    same("in memory", &got, legacy);
}
