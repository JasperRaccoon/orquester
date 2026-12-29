//! Port of apps/daemon/src/boxes/remote/mcp-bridge.test.ts
use super::*;
use crate::boxes::remote::handler_hub_test::HandlerHub;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{MCP_BRIDGE_ENTRY_VERSION, write_mcp_bridge_entry};
use orq_boxes_1::boxes::contracts::BoxRequestContext;
use orq_config_3::config_pkg::StoredBox;
use rt::Deferred;
use rt::http;
use rt::process::node_path;
use rt::stream::DuplexOptions;
use rt::testing::{TempDir, temp_dir};
use std::collections::VecDeque;

const SERVER_ID: &str = "server-id-aaaaaaaaaaaaaaaaaaaaaaaa";

/// Both ends of an `mcp-bridge` channel: the daemon's, and what the box writes and reads back.
struct Channel {
    stream: Duplex,
    box_end: Duplex,
    lines: Lines,
    closed: rt::Promise<()>,
}
fn channel() -> Channel {
    let (stream, box_end) = Duplex::pair();
    let closed = Deferred::new();
    let ended = closed.clone();
    stream.on_close(move || _ = ended.resolve(()));
    box_end.on_error(|_| {});
    let lines = Lines::of(&box_end);
    Channel { stream, box_end, lines, closed: closed.promise() }
}
impl Channel {
    fn send(&self, message: Value) {
        self.box_end.write(format!("{message}\n"));
    }
}

/// The JSON lines the box reads.
#[derive(Clone, Default)]
struct Lines(Rc<RefCell<(String, VecDeque<Value>, VecDeque<Deferred<Value>>)>>);
impl Lines {
    fn of(stream: &Duplex) -> Self {
        let lines = Self::default();
        let state = lines.0.clone();
        stream.on_text(move |chunk| {
            let mut state = state.borrow_mut();
            state.0.push_str(chunk);
            while let Some(end) = state.0.find('\n') {
                let line: String = state.0.drain(..=end).collect();
                let value = rt::json::parse(&line).unwrap();
                match state.2.pop_front() {
                    Some(waiter) => _ = waiter.resolve(value),
                    None => state.1.push_back(value),
                }
            }
        });
        lines
    }
    async fn next(&self) -> Value {
        let waiter = Deferred::new();
        let ready = {
            let mut state = self.0.borrow_mut();
            let ready = state.1.pop_front();
            if ready.is_none() {
                state.2.push_back(waiter.clone());
            }
            ready
        };
        match ready {
            Some(value) => value,
            None => waiter.promise().await,
        }
    }
}

fn context(box_id: &str) -> BoxRequestContext {
    BoxRequestContext { box_id: box_id.into(), record: Rc::new(StoredBox { id: box_id.into(), ..Default::default() }) }
}
fn stdio(args: &[&str], env: &[(&str, &str)]) -> McpBridgeTarget {
    McpBridgeTarget::Stdio(McpBridgeStdioTarget {
        command: node_path(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: None,
        env: env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect(),
    })
}
fn entry(box_id: &str, name: &str, target: McpBridgeTarget) -> McpBridgeEntry {
    McpBridgeEntry {
        version: MCP_BRIDGE_ENTRY_VERSION,
        box_id: box_id.into(),
        server_id: SERVER_ID.into(),
        name: name.into(),
        thread_id: "t1".into(),
        target,
        created_at: "2026-10-20T00:00:00.000Z".into(),
    }
}
fn path_only() -> IndexMap<String, String> {
    IndexMap::from([("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default())])
}
/// Opens a bridge of `box_id` on `link` through the handler registered on a hub.
fn bridges(deps: McpBridgeDeps) -> impl Fn(&str, &Channel) + Clone {
    let hub = HandlerHub::default();
    register_mcp_bridge(&hub, deps);
    let handler = hub.channel(BoxChannelKind::McpBridge);
    move |box_id, link| handler(context(box_id), BoxChannelSpec::McpBridge { server_id: SERVER_ID.into() }, link.stream.clone()).unwrap()
}
fn deps(appdir: &TempDir) -> McpBridgeDeps {
    McpBridgeDeps::new(appdir.path(), Rc::new(path_only))
}

/// "a bridged stdio server runs on the host with its own env, piped to the box, and dies with the channel"
#[rt::test]
async fn a_bridged_stdio_server_runs_on_the_host_with_its_own_env() {
    let appdir = temp_dir("mcp-bridge-");
    // A stand-in stdio MCP server: answers each request with its method and the secret it sees.
    let server = appdir.write(
        "fake-mcp.mjs",
        r#"let b = ""; process.stdin.on("data", (c) => { b += c; let i; while ((i = b.indexOf("\n")) !== -1) { const m = JSON.parse(b.slice(0, i)); b = b.slice(i + 1);
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: m.id, result: { method: m.method, secret: process.env.FAKE_SECRET } }) + "\n"); } });
     process.on("SIGTERM", () => process.exit(0));"#,
    );
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", stdio(&[&server], &[("FAKE_SECRET", "host-only")]))).await.unwrap();
    let exited = Deferred::new();
    let server_exit = exited.clone();
    let info: McpBridgeLog = Rc::new(move |message, detail| {
        if message.contains("exited") {
            server_exit.resolve(detail.clone());
        }
    });
    let open = bridges(McpBridgeDeps { logger: McpBridgeLogger { info: Some(info), warn: None }, ..deps(&appdir) });
    let link = channel();
    open("box-1", &link);
    link.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }));
    assert_eq!(link.lines.next().await, json!({ "jsonrpc": "2.0", "id": 1, "result": { "method": "initialize", "secret": "host-only" } }));
    link.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert_eq!(link.lines.next().await, json!({ "jsonrpc": "2.0", "id": 2, "result": { "method": "tools/list", "secret": "host-only" } }));
    // The box closing the channel ends the server (SIGTERM; this one exits 0 on it).
    link.stream.destroy();
    let detail = exited.promise().await;
    assert_eq!((&detail["code"], &detail["server"]), (&json!(0), &json!("fake")));
}

/// "an id the box's directory does not hold is refused: the channel closes, nothing runs"
#[rt::test]
async fn an_id_the_boxs_directory_does_not_hold_is_refused() {
    let appdir = temp_dir("mcp-bridge-");
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", stdio(&[], &[]))).await.unwrap();
    let starts = Rc::new(Cell::new(0));
    let started = starts.clone();
    let spawn: McpBridgeSpawn = Rc::new(move |_, _, _| {
        started.set(started.get() + 1);
        Err(rt::Error::new("test spawn"))
    });
    let open = bridges(McpBridgeDeps { spawn: Some(spawn), ..deps(&appdir) });
    // Another box naming box-1's server id.
    let link = channel();
    open("box-2", &link);
    link.closed.await;
    assert_eq!(starts.get(), 0, "another box cannot start the host server");
    let own = channel();
    open("box-1", &own);
    own.closed.await;
    assert_eq!(starts.get(), 1, "the stored entry is usable by its own box");
}

/// "an entry whose write fails leaves no temp file with its secrets"
#[rt::test]
async fn an_entry_whose_write_fails_leaves_no_temp_file() {
    let appdir = temp_dir("mcp-bridge-");
    let dir = appdir.join("daemon/boxes/mcp-bridge/box-1");
    let name = format!("{SERVER_ID}.json");
    rt::fs::sync::mkdir(&format!("{dir}/{name}"), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    assert!(write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", stdio(&[], &[]))).await.is_err());
    assert_eq!(rt::fs::sync::readdir(&dir).unwrap(), [name]);
}

/// "a channel the box closes with an error during the lookup starts nothing"
#[rt::test]
async fn a_channel_closed_with_an_error_during_the_lookup_starts_nothing() {
    let appdir = temp_dir("mcp-bridge-");
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", stdio(&[], &[]))).await.unwrap();
    let starts = Rc::new(Cell::new(0));
    let started = starts.clone();
    let spawn: McpBridgeSpawn = Rc::new(move |_, _, _| {
        started.set(started.get() + 1);
        Err(rt::Error::new("test spawn"))
    });
    let open = bridges(McpBridgeDeps { spawn: Some(spawn), ..deps(&appdir) });
    let gone = channel();
    open("box-1", &gone);
    gone.stream.destroy_with(rt::Error::new("reset by the box"));
    gone.closed.await;
    // A later channel's lookup ends after the first one's.
    let next = channel();
    open("box-1", &next);
    next.closed.await;
    assert_eq!(starts.get(), 1);
}

/// "what a stdio server wrote before it exited reaches a box that reads slowly"
#[rt::test]
async fn what_a_server_wrote_before_it_exited_reaches_a_slow_box() {
    let appdir = temp_dir("mcp-bridge-");
    let target = stdio(&["-e", "process.stdout.write('x'.repeat(100000))"], &[]);
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", target)).await.unwrap();
    let server_exit = Deferred::new();
    let exited = server_exit.clone();
    let info: McpBridgeLog = Rc::new(move |message, _| {
        if message.contains("exited") {
            exited.resolve(());
        }
    });
    let hub = HandlerHub::default();
    register_mcp_bridge(&hub, McpBridgeDeps { logger: McpBridgeLogger { info: Some(info), warn: None }, ..deps(&appdir) });
    let (stream, box_end) = Duplex::pair_with(DuplexOptions::new().high_water_mark(1024));
    box_end.on_error(|_| {});
    let done = Deferred::new();
    let (ended, closed) = (done.clone(), done.clone());
    box_end.once_end(move || _ = ended.resolve(()));
    box_end.once_close(move || _ = closed.resolve(()));
    hub.channel(BoxChannelKind::McpBridge)(context("box-1"), BoxChannelSpec::McpBridge { server_id: SERVER_ID.into() }, stream.clone()).unwrap();
    // The box takes nothing until the server exited.
    server_exit.promise().await;
    let received = Rc::new(Cell::new(0));
    let count = received.clone();
    box_end.on_data(move |chunk| count.set(count.get() + chunk.len()));
    done.promise().await;
    assert_eq!(received.get(), 100_000);
    stream.destroy();
}

/// "a bridged HTTP server is reached from the host with its headers; the box never sees them"
#[rt::test]
async fn a_bridged_http_server_is_reached_from_the_host_with_its_headers() {
    let appdir = temp_dir("mcp-bridge-");
    let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    // The notification and the request after it go out on two connections: either may arrive first.
    let all_seen = Deferred::new();
    let (record, third) = (seen.clone(), all_seen.clone());
    let server = http::create_server(move |req, res| {
        let (body, record, third) = (Rc::new(RefCell::new(String::new())), record.clone(), third.clone());
        let (req_, res) = (req.clone(), res.clone());
        let text = body.clone();
        req.on_text(move |chunk| text.borrow_mut().push_str(chunk));
        req.once_end(move || {
            if req_.method() != "POST" {
                res.write_head(405, ()).unwrap();
                return res.end();
            }
            let message = rt::json::parse(&body.borrow()).unwrap();
            record.borrow_mut().push(req_.header("authorization"));
            if record.borrow().len() == 3 {
                third.resolve(());
            }
            let Some(id) = message.get("id") else {
                res.write_head(202, ()).unwrap();
                return res.end();
            };
            res.write_head(200, [("content-type", "application/json")]).unwrap();
            let result = json!({ "protocolVersion": "2025-06-18", "echoed": message["method"] });
            res.end_with(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
        });
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let target = McpBridgeTarget::Http(McpBridgeHttpTarget {
        transport: McpBridgeHttpTransport::Http,
        url: format!("http://127.0.0.1:{}/mcp", server.port()),
        headers: IndexMap::from([("Authorization".to_owned(), "Bearer session-credential".to_owned())]),
        bearer_token_file: None,
    });
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "orquester", target)).await.unwrap();
    let open = bridges(deps(&appdir));
    let link = channel();
    open("box-1", &link);
    let params = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "box", "version": "1" } });
    link.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params }));
    let answer = |id: i64, method: &str| json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-06-18", "echoed": method } });
    assert_eq!(link.lines.next().await, answer(1, "initialize"));
    link.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    link.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert_eq!(link.lines.next().await, answer(2, "tools/list"));
    all_seen.promise().await;
    assert_eq!(*seen.borrow(), vec![Some("Bearer session-credential".to_owned()); 3]);
    link.stream.destroy();
    server.close().await.unwrap();
}

/// "a bridged HTTP server gets the token its bearer_token_file holds at each request"
#[rt::test]
async fn a_bridged_http_server_gets_the_token_its_bearer_token_file_holds() {
    let appdir = temp_dir("mcp-bridge-");
    let server = http::create_server(move |req, res| {
        let (body, req_, res) = (Rc::new(RefCell::new(String::new())), req.clone(), res.clone());
        let text = body.clone();
        req.on_text(move |chunk| text.borrow_mut().push_str(chunk));
        req.once_end(move || {
            let message = rt::json::parse(&body.borrow()).unwrap();
            res.write_head(200, [("content-type", "application/json")]).unwrap();
            let result = json!({ "authorization": req_.header("authorization") });
            res.end_with(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }).to_string());
        });
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let target = McpBridgeTarget::Http(McpBridgeHttpTarget {
        transport: McpBridgeHttpTransport::Http,
        url: format!("http://127.0.0.1:{}/mcp", server.port()),
        headers: IndexMap::from([("Authorization".to_owned(), "Bearer first".to_owned())]),
        bearer_token_file: Some(appdir.write("token", "first\n")),
    });
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", target)).await.unwrap();
    let problems: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = problems.clone();
    let warn: McpBridgeLog = Rc::new(move |_, detail| seen.borrow_mut().push(detail["problem"].clone()));
    let open = bridges(McpBridgeDeps { logger: McpBridgeLogger { info: None, warn: Some(warn) }, ..deps(&appdir) });
    let link = channel();
    open("box-1", &link);
    for (id, content, sent) in [(1, "first\n", json!("Bearer first")), (2, "rotated\n", json!("Bearer rotated")), (3, "not\na token", Value::Null)] {
        appdir.write("token", content);
        link.send(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" }));
        assert_eq!(link.lines.next().await["result"]["authorization"], sent);
    }
    assert_eq!(*problems.borrow(), [json!("the file holds no usable token")]);
    link.stream.destroy();
    server.close().await.unwrap();
}

/// "a channel closed while its SSE server has not answered yet ends the connection to that server"
#[rt::test]
async fn a_channel_closed_before_its_sse_server_answers_ends_the_connection() {
    let appdir = temp_dir("mcp-bridge-");
    let (reached, left) = (Deferred::new(), Deferred::new());
    let (asked, dropped) = (reached.clone(), left.clone());
    let server = http::create_server(move |_, res| {
        let dropped = dropped.clone();
        res.once_close(move || _ = dropped.resolve(()));
        asked.resolve(());
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let url = format!("http://127.0.0.1:{}/sse", server.port());
    let target = McpBridgeTarget::Http(McpBridgeHttpTarget { transport: McpBridgeHttpTransport::Sse, url, headers: IndexMap::new(), bearer_token_file: None });
    write_mcp_bridge_entry(appdir.path(), &entry("box-1", "fake", target)).await.unwrap();
    let link = channel();
    bridges(deps(&appdir))("box-1", &link);
    reached.promise().await;
    link.stream.destroy();
    left.promise().await;
    server.close().await.unwrap();
}

/// "a box holds at most maxChannelsPerBox open bridges: more are refused until one ends; other boxes are not affected"
#[rt::test]
async fn a_box_holds_at_most_max_channels_per_box_open_bridges() {
    let appdir = temp_dir("mcp-bridge-");
    // A stdio server that runs until its stdin ends (the channel closing).
    let target = stdio(&["-e", "process.stdin.resume(); process.stdin.on('end', () => process.exit(0))"], &[]);
    for box_id in ["box-1", "box-2"] {
        write_mcp_bridge_entry(appdir.path(), &entry(box_id, "fake", target.clone())).await.unwrap();
    }
    let children: Rc<RefCell<Vec<ChildProcess>>> = Rc::default();
    let spawned: Rc<RefCell<VecDeque<Deferred<()>>>> = Rc::default();
    let (kept, waiting) = (children.clone(), spawned.clone());
    let spawn: McpBridgeSpawn = Rc::new(move |command, args, options| {
        let child = rt::process::spawn(command, args, options)?;
        kept.borrow_mut().push(child.clone());
        if let Some(started) = waiting.borrow_mut().pop_front() {
            started.resolve(());
        }
        Ok(child)
    });
    let bridge = bridges(McpBridgeDeps { max_channels_per_box: Some(2), spawn: Some(spawn), ..deps(&appdir) });
    let expect_spawn = || {
        let started = Deferred::new();
        spawned.borrow_mut().push_back(started.clone());
        started.promise()
    };
    let open = async |box_id: &str| {
        let (link, started) = (channel(), expect_spawn());
        bridge(box_id, &link);
        started.await;
        link
    };
    let first = open("box-1").await;
    let second = open("box-1").await;
    // The third of box-1 is refused at once: closed, nothing spawned.
    let (refused, started) = (channel(), expect_spawn());
    bridge("box-1", &refused);
    rt::promise::race([refused.closed.clone(), started]).await;
    spawned.borrow_mut().clear();
    assert_eq!(children.borrow().len(), 2);
    // Another box has its own allowance.
    let other = open("box-2").await;
    assert_eq!(children.borrow().len(), 3);
    // One of box-1's ends: a new one is accepted again.
    first.stream.destroy();
    first.closed.clone().await;
    let fourth = open("box-1").await;
    assert_eq!(children.borrow().len(), 4);
    for link in [second, other, fourth] {
        link.stream.destroy();
    }
    let children = children.borrow().clone();
    for child in children {
        child.exited().await.unwrap();
    }
}
