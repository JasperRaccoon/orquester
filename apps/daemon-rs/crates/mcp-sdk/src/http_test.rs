//! `tests/golden/http.json`: what the server transport answers to raw requests, byte for byte but for the date.
use crate::server::mcp::McpServer;
use crate::server::streamable_http::StreamableHTTPServerTransport;
use crate::server::web_standard_streamable_http::{EventStore, ReplaySend, StreamableHTTPServerTransportOptions};
use crate::shared::transport::Transport;
use crate::testing::{golden, make_server};
use crate::types::*;
use async_trait::async_trait;
use rt::http::{IncomingMessage, ServerResponse, create_server};
use rt::json::{self, Value, stringify};
use rt::{Deferred, Error, LocalBoxFuture, Result, spawn};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Notes = Rc<RefCell<Vec<String>>>;

/// Its streams have names of their own: s1, s2, …
struct Store {
    kind: String,
    /// `(id, stream, message)`.
    events: RefCell<Vec<(String, String, Value)>>,
    names: RefCell<Vec<String>>,
}
#[async_trait(?Send)]
impl EventStore for Store {
    async fn store_event(&self, stream: &str, message: &Value) -> Result<String> {
        if self.kind == "full" {
            return Err(Error::type_error("no space"));
        }
        let mut names = self.names.borrow_mut();
        let at = names.iter().position(|n| n == stream).unwrap_or_else(|| {
            names.push(stream.into());
            names.len() - 1
        });
        let id = format!("s{}-e{}", at + 1, self.events.borrow().len() + 1);
        self.events.borrow_mut().push((id.clone(), stream.into(), message.clone()));
        Ok(id)
    }
    fn get_stream_id_for_event_id(&self, id: &str) -> Option<LocalBoxFuture<'_, Result<Option<String>>>> {
        let found = match self.kind.as_str() {
            "blind" => return None,
            "failing" => Err(Error::new("disk gone")),
            _ => Ok(self.events.borrow().iter().find(|e| e.0 == id).map(|e| e.1.clone())),
        };
        Some(Box::pin(async { found }))
    }
    async fn replay_events_after(&self, last: &str, send: ReplaySend<'_>) -> Result<String> {
        let events = self.events.borrow();
        let at = events.iter().position(|e| e.0 == last);
        let stream = at.map_or("nowhere", |at| &events[at].1);
        for (id, _, message) in events.iter().skip(at.map_or(0, |at| at + 1)).filter(|e| e.1 == stream && e.2 != json!({})) {
            send(id, message);
        }
        Ok(stream.into())
    }
}

/// `{ head, body, ended }` of what came so far, or nothing before the head is there.
fn response(bytes: &[u8]) -> Option<Value> {
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let at = find(bytes, b"\r\n\r\n")?;
    let head = rt::Regex::new(r"\r\nDate: [^\r]*", "i").unwrap().replace(&text(&bytes[..at]), "\r\nDate: *").to_string();
    let mut rest = &bytes[at + 4..];
    let lower = head.to_lowercase();
    if let Some(length) = lower.split("\r\ncontent-length: ").nth(1) {
        let length: usize = length.split("\r\n").next().unwrap().parse().unwrap();
        return Some(json!({ "head": head, "body": text(rest), "ended": rest.len() >= length }));
    }
    if !lower.contains("\r\ntransfer-encoding: chunked") {
        return Some(json!({ "head": head, "body": text(rest), "ended": true }));
    }
    let mut body = vec![];
    let ended = loop {
        let Some(line) = find(rest, b"\r\n") else { break false };
        let size = usize::from_str_radix(&text(&rest[..line]), 16).unwrap();
        if size == 0 {
            break true;
        }
        if rest.len() < line + 2 + size + 2 {
            break false;
        }
        body.extend_from_slice(&rest[line + 2..line + 2 + size]);
        rest = &rest[line + 2 + size + 2..];
    };
    Some(json!({ "head": head, "body": text(&body), "ended": ended }))
}

struct Conn {
    socket: rt::net::Socket,
    done: RefCell<Vec<Vec<u8>>>,
    bytes: Rc<RefCell<Vec<u8>>>,
    /// Settled by the next bytes, or the end.
    wake: Rc<RefCell<Deferred<()>>>,
    closed: Rc<Cell<bool>>,
    response: RefCell<Option<ServerResponse>>,
}
struct Front {
    options: Value,
    notes: Notes,
    store: Option<Rc<dyn EventStore>>,
    sessions: Rc<Cell<u32>>,
    now: RefCell<Option<(Rc<McpServer>, Rc<StreamableHTTPServerTransport>)>>,
}
impl Front {
    async fn make(&self) {
        let o = &self.options;
        let on = |key: &str| o[key] == true;
        let strs = |key: &str| o[key].as_array().map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect()).unwrap_or_default();
        let (all, notes) = (on("notes"), self.notes.clone());
        let server = make_server(move |text| {
            if all {
                notes.borrow_mut().push(text);
            }
        });
        let mut options = StreamableHTTPServerTransportOptions {
            enable_json_response: on("enableJsonResponse"),
            event_store: self.store.clone(),
            allowed_hosts: strs("allowedHosts"),
            allowed_origins: strs("allowedOrigins"),
            enable_dns_rebinding_protection: on("enableDnsRebindingProtection"),
            retry_interval: o["retryInterval"].as_i64(),
            ..Default::default()
        };
        if on("sessions") {
            let (sessions, began, ended, fails) = (self.sessions.clone(), self.notes.clone(), self.notes.clone(), on("initFails"));
            options.session_id_generator = Some(Rc::new(move || {
                sessions.set(sessions.get() + 1);
                format!("session-{}", sessions.get())
            }));
            options.onsessioninitialized = Some(Rc::new(move |id| {
                began.borrow_mut().push(format!("began {id}"));
                Box::pin(async move { if fails { Err(Error::new("refused")) } else { Ok(()) } })
            }));
            options.onsessionclosed = Some(Rc::new(move |id| {
                ended.borrow_mut().push(format!("ended {id}"));
                Box::pin(async { Ok(()) })
            }));
        }
        let transport = StreamableHTTPServerTransport::new(options);
        server.connect(transport.clone()).await.unwrap();
        let notes = self.notes.clone();
        let before = transport.callbacks().replace_onerror(None).unwrap();
        transport.callbacks().set_onerror(move |e| {
            notes.borrow_mut().push(format!("transport: {}: {}", e.name(), e.message()));
            before(e);
        });
        *self.now.borrow_mut() = Some((server, transport));
    }
    async fn answer(&self, req: IncomingMessage, res: ServerResponse) {
        if self.options["fresh"] == true {
            self.make().await;
        }
        let transport = self.now.borrow().as_ref().unwrap().1.clone();
        let mut body = None;
        if self.options["parsed"] == true && req.method() == "POST" {
            body = Some(json::parse(&req.as_readable().collect_text().await.unwrap()).unwrap());
        }
        transport.handle_request(&req, &res, body).await;
    }
}

async fn run(program: &Value) -> Value {
    let options = program.get("options").cloned().unwrap_or_default();
    let store = options["store"].as_str().map(|kind| Rc::new(Store { kind: kind.into(), events: RefCell::default(), names: RefCell::default() }) as Rc<dyn EventStore>);
    let front = Rc::new(Front { options, notes: Notes::default(), store, sessions: Rc::default(), now: RefCell::default() });
    front.make().await;
    let arrived: Rc<RefCell<Vec<Deferred<ServerResponse>>>> = Rc::default();
    let (f, waiting) = (front.clone(), arrived.clone());
    let http = create_server(move |req, res| {
        for w in waiting.take() {
            w.resolve(res.clone());
        }
        let (f, req, res) = (f.clone(), req.clone(), res.clone());
        spawn(async move { f.answer(req, res).await }).detach();
    });
    http.listen((0, "127.0.0.1")).await.unwrap();
    let mut conns: Vec<Conn> = vec![];
    for s in program["steps"].as_array().unwrap() {
        let mut target = s["wait"].as_u64().map(|i| i as usize);
        match s["op"].as_str().unwrap() {
            "server" => {
                let (server, transport) = front.now.borrow().clone().unwrap();
                match s["do"].as_str().unwrap() {
                    "log" => {
                        let params = json::from_value(json!({ "level": "info", "data": s["data"] })).unwrap();
                        server.send_logging_message(params, None).await.unwrap();
                    }
                    "closeStandalone" => transport.close_standalone_sse_stream(),
                    "closeStream" => transport.close_sse_stream(&s["id"].as_i64().unwrap().into()),
                    "close" => transport.close().await.unwrap(),
                    other => panic!("{other}"),
                }
            }
            "drop" => {
                let conn = &conns[s["of"].as_u64().unwrap() as usize];
                let gone = Deferred::new();
                let left = gone.clone();
                conn.response.borrow().as_ref().unwrap().once_close(move || {
                    left.resolve(());
                });
                conn.socket.destroy();
                gone.promise().await;
            }
            "send" => {
                let at = s["on"].as_u64().map_or(conns.len(), |i| i as usize);
                target = Some(at);
                if at == conns.len() {
                    let first = Deferred::new();
                    arrived.borrow_mut().push(first.clone());
                    let conn = Conn {
                        socket: rt::net::connect((http.port(), "127.0.0.1")),
                        done: RefCell::default(),
                        bytes: Rc::default(),
                        wake: Rc::new(RefCell::new(Deferred::new())),
                        closed: Rc::default(),
                        response: RefCell::default(),
                    };
                    let (bytes, wake) = (conn.bytes.clone(), conn.wake.clone());
                    conn.socket.on_data(move |d| {
                        bytes.borrow_mut().extend_from_slice(d);
                        wake.replace(Deferred::new()).resolve(());
                    });
                    conn.socket.on_error(|_| {});
                    let (closed, wake) = (conn.closed.clone(), conn.wake.clone());
                    conn.socket.on_close(move || {
                        closed.set(true);
                        wake.replace(Deferred::new()).resolve(());
                    });
                    conns.push(conn);
                } else {
                    let before = conns[at].bytes.take();
                    conns[at].done.borrow_mut().push(before);
                }
                let body = match s.get("body") {
                    None => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(v) => Some(stringify(v)),
                };
                let mut lines = vec![format!("{} {} HTTP/1.1", s["method"].as_str().unwrap_or("POST"), s["path"].as_str().unwrap_or("/mcp"))];
                lines.extend(s["headers"].as_array().unwrap().iter().map(|h| h.as_str().unwrap().to_string()));
                lines.extend(body.iter().map(|b| format!("Content-Length: {}", b.len())));
                conns[at].socket.write(format!("{}\r\n\r\n{}", lines.join("\r\n"), body.unwrap_or_default()));
            }
            _ => {}
        }
        let Some(conn) = target.map(|i| &conns[i]) else { continue };
        let until = s["until"].as_str();
        let first = (s["op"] == "send").then(|| arrived.borrow().last().map(Deferred::promise)).flatten();
        loop {
            let wait = conn.wake.borrow().promise();
            let r = response(&conn.bytes.borrow());
            let enough = r.is_some_and(|r| match until {
                None => r["ended"] == true,
                Some(text) => r["body"].as_str().unwrap().contains(text),
            });
            if enough || conn.closed.get() {
                break;
            }
            wait.await;
        }
        if let Some(res) = first.and_then(|f| f.peek()) {
            *conn.response.borrow_mut() = Some(res);
        }
    }
    let responses: Vec<Vec<Value>> = conns
        .iter()
        .map(|c| {
            let all: Vec<Vec<u8>> = c.done.borrow().iter().cloned().chain([c.bytes.borrow().clone()]).collect();
            all.iter().map(|b| response(b).unwrap_or_else(|| json!({ "nothing": String::from_utf8_lossy(b) }))).collect()
        })
        .collect();
    conns.iter().for_each(|c| c.socket.destroy());
    http.close_all_connections();
    http.close().await.unwrap();
    json!({ "responses": responses, "errors": *front.notes.borrow() })
}

#[rt::test]
async fn requests_are_answered_as_in_node() {
    let programs = golden("http");
    let mut wrong = vec![];
    for p in programs.as_array().unwrap() {
        let Some(got) = rt::time::timeout(10_000, run(p)).await else {
            wrong.push(format!("{}: stuck", p["name"]));
            continue;
        };
        // Whether a stream that ends at once has a length depends on how many promises a tool goes through.
        let length = rt::Regex::new(r"\r\n(content-length: \d+|Transfer-Encoding: chunked)", "").unwrap();
        let lines = |v: &Value| -> Vec<Value> {
            let mut all: Vec<Value> = v["responses"].as_array().unwrap().iter().flat_map(|r| r.as_array().unwrap().clone()).collect();
            for r in all.iter_mut().filter(|r| r["head"].as_str().is_some_and(|h| h.contains("text/event-stream"))) {
                r["head"] = length.replace(r["head"].as_str().unwrap(), "").to_string().into();
            }
            all.push(v["errors"].clone());
            all
        };
        let (got, want) = (lines(&got), lines(&p["log"]));
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            if got != want {
                wrong.push(format!("{} [{i}]\n  node {want}\n  rust {got}", p["name"]));
            }
        }
    }
    assert!(wrong.is_empty(), "{} answers differ:\n{}", wrong.len(), wrong.iter().take(30).cloned().collect::<Vec<_>>().join("\n"));
}
