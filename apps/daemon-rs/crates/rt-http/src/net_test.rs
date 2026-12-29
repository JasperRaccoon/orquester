//! The scenarios of `tests/oracle/http-net.mjs` over real sockets: the same log as Node's.
use crate::agent::{Agent, AgentOptions, global_agent};
use crate::client::{AgentChoice, ClientRequest, RequestOptions, request};
use crate::common::HttpHeaders;
use crate::server::{Server, ServerOptions, ServerResponse, create_server, create_server_with};
use futures::StreamExt;
use rt_core::abort::{AbortController, AbortSignal};
use rt_core::promise::all_settled;
use rt_core::runtime::run_test;
use rt_core::time::{set_timeout, sleep};
use rt_core::{Deferred, Error, Result, spawn};
use rt_process::dns::{LookupAddress, LookupFunction};
use rt_process::net;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

fn shown(e: &Error) -> String {
    format!("{}/{}/{}", e.name(), e.code().unwrap_or("-"), e.message())
}
fn outcome(r: Result<()>) -> String {
    r.map_or_else(|e| shown(&e), |()| "ok".into())
}
#[derive(Clone)]
struct Log(Rc<RefCell<Vec<String>>>, String);
impl Log {
    fn say(&self, line: impl AsRef<str>) {
        let mut line = line.as_ref().replace(&self.1, "$DIR");
        // What the oracle's `clean` does.
        if let Some(at) = line.find("Date: ")
            && let Some(end) = line[at..].find(" GMT")
        {
            line.replace_range(at + 6..at + end + 4, "D");
        }
        let mut from = 0;
        while let Some(at) = line[from..].find(':').map(|i| i + from + 1) {
            let digits = line[at..].chars().take_while(char::is_ascii_digit).count();
            if (4..=5).contains(&digits) {
                line.replace_range(at..at + digits, "PORT");
            }
            from = at;
        }
        self.0.borrow_mut().push(line);
    }
}
fn scenario<F: Future<Output = ()>>(name: &str, f: impl FnOnce(Log, String) -> F) {
    let golden: Value = serde_json::from_str(include_str!("../tests/golden/http-net.json")).unwrap();
    let dir = std::env::temp_dir().join(format!("rt-http-{}-{}", std::process::id(), name.replace(' ', "-")));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.to_str().unwrap().to_string();
    let log = Log(Rc::default(), dir.clone());
    run_test(false, async {
        let done = tokio::time::timeout(std::time::Duration::from_secs(20), f(log.clone(), dir.clone())).await;
        assert!(done.is_ok(), "stuck after {:#?}", log.0.borrow());
    });
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(json!(*log.0.borrow()), golden[name], "{:#?}", log.0.borrow());
}
async fn ask(options: RequestOptions, body: Option<String>) -> String {
    let req = request(options).unwrap();
    let response = req.response();
    match body {
        Some(b) => req.end_with(b),
        None => req.end(),
    }
    let answer = async {
        let res = response.await?;
        let mut headers = (*res.headers()).clone();
        headers.remove("date");
        Ok::<_, Error>((res.status_code(), headers, res.collect_text().await?))
    };
    match answer.await {
        Ok((status, headers, text)) => {
            serde_json::to_string(&Asked { status, headers, text, reused: req.reused_socket() }).unwrap()
        }
        Err(e) => json!({"error": shown(&e), "reused": req.reused_socket()}).to_string(),
    }
}
#[derive(serde::Serialize)]
struct Asked {
    status: u16,
    headers: HttpHeaders,
    text: String,
    reused: bool,
}
fn at(server: &Server) -> RequestOptions {
    to(server.port())
}
fn to(port: u16) -> RequestOptions {
    RequestOptions { host: Some("127.0.0.1".into()), port: Some(port), ..Default::default() }
}
fn alone(o: RequestOptions) -> RequestOptions {
    RequestOptions { agent: AgentChoice::New, ..o }
}
fn path(o: &RequestOptions, path: &str) -> RequestOptions {
    RequestOptions { path: Some(path.into()), ..o.clone() }
}
async fn listen(s: &Server) {
    s.listen((0, "127.0.0.1")).await.unwrap();
}
async fn raw(port: u16, text: &str) -> String {
    let s = net::connect((port, "127.0.0.1"));
    s.on_error(|_| {});
    s.write(text.to_string());
    let got = Rc::new(RefCell::new(String::new()));
    let g = got.clone();
    s.on_data(move |c| g.borrow_mut().push_str(&String::from_utf8_lossy(c)));
    let _ = s.once(rt_fs::stream::Event::Close).await;
    got.take()
}
fn keep_alive() -> Agent {
    Agent::new(AgentOptions { keep_alive: true, ..Default::default() })
}
/// A plain TCP server.
async fn plain(f: impl Fn(&net::Socket) + 'static) -> net::Server {
    let s = net::create_server(net::ServerOptions::default(), f);
    s.listen((0, "127.0.0.1")).await.unwrap();
    s
}

#[test]
fn keep_alive_reuses_connections() {
    scenario("keep alive", |log, _| async move {
        let server = create_server(|req, res| {
            req.resume();
            res.set_header("X-Path", req.url()).unwrap();
            let res = res.clone();
            req.on_end(move || res.end_with("body"));
        });
        let connections = Rc::new(Cell::new(0));
        let c = connections.clone();
        server.on_connection(move |_| c.set(c.get() + 1));
        listen(&server).await;
        let agent = Agent::new(AgentOptions { keep_alive: true, max_sockets: Some(1), ..Default::default() });
        let own = RequestOptions { agent: (&agent).into(), ..at(&server) };
        for i in 0..3 {
            let method = Some(if i == 1 { "POST" } else { "GET" }.to_string());
            log.say(ask(RequestOptions { method, ..path(&own, &format!("/{i}")) }, (i == 1).then(|| "sent".into())).await);
        }
        let all = all_settled((1..4).map(|i| ask(path(&own, &format!("/p{i}")), None)).collect::<Vec<_>>()).await;
        log.say(format!("[{}]", all.join(",")));
        log.say(connections.get().to_string());
        let (a, b) = (ask(alone(at(&server)), None).await, ask(alone(at(&server)), None).await);
        log.say(format!("[{a},{b}]"));
        log.say(connections.get().to_string());
        let (a, b) = (ask(at(&server), None).await, ask(at(&server), None).await);
        log.say(format!("[{a},{b}]"));
        log.say(connections.get().to_string());
        agent.destroy();
        global_agent().destroy();
        server.close().await.unwrap();
        log.say("closed");
    });
}

/// The agent's `lookup` alone says where a host is: a pinned address is never resolved again.
#[test]
fn an_agent_with_a_lookup_connects_where_it_says() {
    run_test(false, async {
        let server = create_server(|_, res| res.end_with("here"));
        listen(&server).await;
        let lookup: LookupFunction = Rc::new(|host, _| {
            assert_eq!(host, "pinned.invalid");
            Box::pin(async { Ok(vec![LookupAddress { address: "127.0.0.1".into(), family: 4 }]) })
        });
        let agent = Agent::new(AgentOptions { lookup: Some(lookup), ..Default::default() });
        let options = RequestOptions { host: Some("pinned.invalid".into()), agent: (&agent).into(), ..at(&server) };
        assert!(ask(options, None).await.contains("\"text\":\"here\""));
        server.close().await.unwrap();
    });
}

#[test]
fn a_short_hint_keeps_nothing() {
    scenario("the server hints how long it waits", |log, _| async move {
        let server = create_server_with(ServerOptions { keep_alive_timeout: Some(1000), ..Default::default() }, |_, res| res.end_with("x"));
        let connections = Rc::new(Cell::new(0));
        let c = connections.clone();
        server.on_connection(move |_| c.set(c.get() + 1));
        listen(&server).await;
        let own = RequestOptions { agent: keep_alive().into(), ..at(&server) };
        for _ in 0..2 {
            log.say(ask(own.clone(), None).await);
            sleep(20).await;
        }
        log.say(connections.get().to_string());
        server.close().await.unwrap();
    });
}

#[test]
fn idle_connections_close() {
    scenario("idle connections close", |log, _| async move {
        let options = ServerOptions { keep_alive_timeout: Some(100), keep_alive_timeout_buffer: Some(0), ..Default::default() };
        let server = create_server_with(options, |_, res| res.end_with("x"));
        listen(&server).await;
        log.say(raw(server.port(), "GET / HTTP/1.1\r\nHost: h\r\n\r\n").await);
        server.close().await.unwrap();
    });
}

#[test]
fn unix_sockets() {
    scenario("unix socket", |log, dir| async move {
        let l = log.clone();
        let server = create_server(move |req, res| {
            let from = req.remote_address().unwrap_or_else(|| "undefined".into());
            l.say(format!("{} {} {from}", req.url(), serde_json::to_string(&req.headers()).unwrap()));
            res.end_with("over unix");
        });
        let file = format!("{dir}/a.sock");
        server.listen(file.as_str()).await.unwrap();
        if let Some(net::Address::Path(p)) = server.address() {
            log.say(json!(p).to_string());
        }
        let own = |p: &str| RequestOptions { socket_path: Some(p.into()), ..Default::default() };
        log.say(ask(alone(path(&own(&file), "/v1/x")), None).await);
        log.say(ask(RequestOptions { headers: [("Host", "docker")].into(), ..alone(path(&own(&file), "/v1/y")) }, None).await);
        server.close().await.unwrap();
        log.say(ask(alone(own(&file)), None).await);
        log.say(ask(own(&format!("{dir}/none.sock")), None).await);
    });
}

#[test]
fn broken_connections() {
    scenario("refused and hung up", |log, _| async move {
        let s = plain(|c| {
            let k = c.clone();
            c.once_data_fn(move |_| k.destroy());
        })
        .await;
        let port = s.port();
        log.say(ask(alone(to(port)), None).await);
        // Taken by a socket that does not listen, or another test's server might get it.
        let held = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        log.say(ask(alone(to(held.local_addr().unwrap().port())), None).await);
        drop(held);
        s.close().await.unwrap();
        let cut = plain(|c| {
            c.on_error(|_| {});
            let k = c.clone();
            c.once_data_fn(move |_| k.end_with("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf"));
        })
        .await;
        let done = Deferred::new();
        let req = crate::client::get(alone(to(cut.port()))).unwrap();
        let (l, d) = (log.clone(), done.clone());
        req.on_response(move |res| {
            let (a, b, c, d, r) = (l.clone(), l.clone(), l.clone(), d.clone(), res.downgrade());
            res.on_data(move |chunk| a.say(format!("data {}", String::from_utf8_lossy(chunk))));
            res.on_aborted(move || b.say("aborted"));
            res.on_error(move |e| c.say(format!("error {} {}", shown(e), r.upgrade().is_some_and(|r| r.complete()))));
            res.on_close(move || {
                d.resolve(());
            });
        });
        let (a, b) = (log.clone(), log.clone());
        req.on_error(move |e| a.say(format!("request {}", shown(e))));
        req.on_close(move || b.say("request closed"));
        done.promise().await;
        cut.close().await.unwrap();
    });
}

#[test]
fn a_kept_socket_the_server_closed() {
    scenario("a socket kept alive that the server closed", |log, _| async move {
        let s = plain(|c| {
            c.on_error(|_| {});
            let (k, n) = (c.clone(), Cell::new(0));
            c.on_data(move |_| {
                if n.replace(n.get() + 1) == 0 {
                    k.write("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx");
                } else {
                    k.destroy();
                }
            });
        })
        .await;
        let own = RequestOptions { agent: keep_alive().into(), ..to(s.port()) };
        log.say(ask(own.clone(), None).await);
        sleep(10).await;
        log.say(ask(own, None).await);
    });
}

async fn watch(log: &Log, options: RequestOptions, set: impl FnOnce(&ClientRequest)) {
    let req = request(options).unwrap();
    let done = Deferred::new();
    let (l, r) = (log.clone(), req.clone());
    req.on_timeout(move || {
        l.say(format!("timeout destroyed={}", r.destroyed()));
        r.destroy_with(Error::new("request timed out"));
    });
    let l = log.clone();
    req.on_error(move |e| l.say(format!("error {}", shown(e))));
    let (l, d) = (log.clone(), done.clone());
    req.on_close(move || {
        l.say("close");
        d.resolve(());
    });
    let l = log.clone();
    req.on_response(move |res| {
        l.say(format!("response {}", res.status_code()));
        let (a, b) = (l.clone(), l.clone());
        res.on_timeout(move || a.say("response timeout"));
        res.on_error(move |e| b.say(format!("body {}", shown(e))));
        res.resume();
    });
    set(&req);
    req.end();
    done.promise().await;
}
#[test]
fn client_timeouts() {
    scenario("client timeouts", |log, _| async move {
        let server = create_server(|req, res| {
            if req.url() == "/half" {
                res.write("part");
            }
        });
        listen(&server).await;
        let own = alone(at(&server));
        let timeout = Some(40);
        watch(&log, RequestOptions { timeout, ..own.clone() }, |_| {}).await;
        let l = log.clone();
        watch(&log, own.clone(), |req| req.set_timeout_cb(40, move || l.say("callback"))).await;
        // Long enough for the head to come first, however loaded the machine is.
        watch(&log, RequestOptions { timeout: Some(1000), ..path(&own, "/half") }, |_| {}).await;
        let with = |signal| RequestOptions { signal: Some(signal), ..own.clone() };
        watch(&log, with(AbortSignal::timeout(40)), |_| {}).await;
        let c = AbortController::new();
        let s = c.signal();
        set_timeout(20, move || c.abort_with(Error::new("why")));
        watch(&log, with(s), |_| {}).await;
        let c = AbortController::new();
        c.abort();
        watch(&log, with(c.signal()), |_| {}).await;
        server.close_all_connections();
        server.close().await.unwrap();
    });
}

#[test]
fn server_timeouts() {
    scenario("server timeouts", |log, _| async move {
        let l = log.clone();
        let options = ServerOptions { request_timeout: Some(0), headers_timeout: Some(60), connections_checking_interval: Some(20), ..Default::default() };
        let server = create_server_with(options, move |req, _| {
            l.say(format!("request {}", req.url()));
            req.resume();
        });
        listen(&server).await;
        log.say(raw(server.port(), "GET / HTTP/1.1\r\nHost:").await);
        let l = log.clone();
        let options = ServerOptions { request_timeout: Some(60), connections_checking_interval: Some(20), ..Default::default() };
        let slow = create_server_with(options, move |req, _| {
            l.say(format!("request {}", req.url()));
            let l = l.clone();
            req.on_error(move |e| l.say(shown(e)));
            req.resume();
        });
        listen(&slow).await;
        log.say(raw(slow.port(), "POST /slow HTTP/1.1\r\nHost: h\r\nContent-Length: 10\r\n\r\nabc").await);
        let idle = create_server(|_, _| {});
        idle.set_timeout(40);
        listen(&idle).await;
        log.say(json!(raw(idle.port(), "GET / HTTP/1.1\r\nHost: h\r\n\r\n").await).to_string());
        let l = log.clone();
        let told = create_server(move |_, res| {
            let (l, r) = (l.clone(), res.clone());
            res.on_timeout(move || {
                l.say("response timeout");
                r.end_with("late");
            });
        });
        told.set_timeout(40);
        let l = log.clone();
        told.on_timeout(move |_| l.say("server timeout"));
        listen(&told).await;
        log.say(raw(told.port(), "GET / HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n").await);
    });
}

#[test]
fn closing_a_server() {
    scenario("closing a server", |log, _| async move {
        let late: Deferred<ServerResponse> = Deferred::new();
        let l = late.clone();
        let server = create_server(move |req, res| {
            if req.url() == "/late" {
                l.resolve(res.clone());
            } else {
                res.end_with("x");
            }
        });
        listen(&server).await;
        let agent = keep_alive();
        let own = RequestOptions { agent: (&agent).into(), ..at(&server) };
        log.say(ask(own.clone(), None).await);
        let busy = spawn(ask(path(&own, "/late"), None));
        let res = late.promise().await;
        let (port, accepted) = (server.port(), Deferred::new());
        let a = accepted.clone();
        server.on_connection(move |_| {
            a.resolve(());
        });
        let fresh = spawn(async move { raw(port, "").await });
        accepted.promise().await;
        let (closing, l) = (server.close(), log.clone());
        let closed = spawn(async move { l.say(format!("closed {}", outcome(closing.await))) });
        log.say(format!("listening {}", server.listening()));
        let (answered, gone) = (Deferred::new(), Deferred::new());
        let (a, g) = (answered.clone(), gone.clone());
        res.socket().unwrap().on_close(move || {
            g.resolve(());
        });
        res.on_finish(move || {
            a.resolve(());
        });
        res.end_with("done");
        log.say(busy.await);
        answered.promise().await;
        server.close_idle_connections();
        gone.promise().await;
        log.say(format!("left {}", server.connections()));
        server.close_all_connections();
        fresh.await;
        closed.await;
        log.say(format!("again {}", outcome(server.close().await)));
        let taken = create_server(|_, _| {});
        listen(&taken).await;
        log.say(outcome(create_server(|_, _| {}).listen((taken.port(), "127.0.0.1")).await));
        agent.destroy();
    });
}

#[test]
fn upgrades() {
    scenario("upgrade", |log, _| async move {
        let server = create_server(|_, res| res.end_with("plain"));
        let l = log.clone();
        server.on_upgrade(move |req, socket, head| {
            l.say(format!("upgrade {} {} head={}", req.url(), req.header("upgrade").unwrap(), String::from_utf8_lossy(head)));
            if req.url() == "/no" {
                return socket.end_with("HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno");
            }
            socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: echo\r\nConnection: Upgrade\r\n\r\nfirst");
            let (a, b, l) = (socket.clone(), socket.clone(), l.clone());
            socket.on_data(move |c| {
                a.write(format!("echo {}", String::from_utf8_lossy(c)));
            });
            socket.on_end(move || {
                l.say("server end");
                b.end();
            });
        });
        listen(&server).await;
        let own = RequestOptions { headers: [("Connection", "Upgrade"), ("Upgrade", "echo")].into(), ..at(&server) };
        let done = Deferred::new();
        let req = request(own.clone()).unwrap();
        let (l, d) = (log.clone(), done.clone());
        req.on_upgrade(move |res, socket, head| {
            let headers = serde_json::to_string(&res.headers()).unwrap();
            l.say(format!("upgraded {} {headers} head={}", res.status_code(), String::from_utf8_lossy(head)));
            let (a, b, s, d) = (l.clone(), l.clone(), socket.clone(), d.clone());
            socket.on_data(move |c| {
                a.say(format!("data {}", String::from_utf8_lossy(c)));
                s.end();
            });
            socket.on_close(move || {
                b.say("closed false");
                d.resolve(());
            });
            socket.write("hi");
        });
        let l = log.clone();
        req.on_close(move || l.say("request close"));
        req.end();
        done.promise().await;
        let req = request(path(&own, "/no")).unwrap();
        let l = log.clone();
        req.on_upgrade(move |_, _, _| l.say("upgraded?"));
        req.end();
        let res = req.response().await.unwrap();
        log.say(format!("response {}", res.status_code()));
        res.collect_text().await.unwrap();
    });
}

#[test]
fn piped_bodies() {
    scenario("piped bodies", |log, _| async move {
        let server = create_server(|req, res| {
            let length = req.header("content-length").or(req.header("transfer-encoding")).unwrap();
            res.write_head(200, [("X-Length", length)]).unwrap();
            req.pipe(res);
        });
        listen(&server).await;
        for (size, headers) in [(3_000_000, HttpHeaders::new()), (200_000, [("Content-Length", 200_000)].into()), (0, HttpHeaders::new())] {
            let req = request(RequestOptions { method: Some("POST".into()), headers: headers.into(), ..alone(at(&server)) }).unwrap();
            let response = req.response();
            req.end_with("z".repeat(size));
            let res = response.await.unwrap();
            let mut total = 0;
            let mut body = res.iter();
            while let Some(chunk) = body.next().await {
                total += chunk.unwrap().len();
            }
            log.say(format!("{} {} {total}", res.status_code(), res.header("x-length").unwrap()));
        }
    });
}
