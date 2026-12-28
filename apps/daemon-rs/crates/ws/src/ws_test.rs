//! The programs of `tests/oracle/programs.mjs`: both sides must see what they saw with ws 8 in Node.
use crate::header_test::deflate_options;
use crate::{ClientOptions, PerMessageDeflate, ReadyState, SendOptions, ServerOptions, VerifyInfo, WebSocket, WebSocketServer};
use bytes::Bytes;
use rt::http::{self, HeaderValue, HeadersInit, HttpHeaders, Socket};
use rt::stream::Duplex;
use rt::time::{set_timeout, sleep};
use rt::{Deferred, Error, Result, net};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const TURN: i64 = 30;
type Log = Rc<RefCell<Vec<Value>>>;

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(text: &str) -> Vec<u8> {
    let plain = |t: &str| -> Vec<u8> { t.as_bytes().chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect() };
    text.split(',').flat_map(|p| p.split_once('*').map_or_else(|| plain(p), |(n, unit)| plain(unit).repeat(n.parse().unwrap()))).collect()
}
fn show(data: &[u8]) -> String {
    let all = hex(data);
    if all.len() <= 400 { all } else { format!("{}#{}", data.len(), &rt::crypto::sha1().update(data).digest_hex()[..12]) }
}
fn err(e: &Error) -> String {
    format!("{}/{}/{}", e.name(), e.code().unwrap_or("-"), e.message())
}
fn outcome(r: Result<()>) -> String {
    r.map_or_else(|e| err(&e), |()| "ok".into())
}
fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}
fn data_of(d: &Value) -> Bytes {
    if let Some(n) = d["size"].as_u64() {
        vec![d["fill"].as_u64().unwrap() as u8; n as usize].into()
    } else if let Some(h) = d["hex"].as_str() {
        unhex(h).into()
    } else {
        d["text"].as_str().unwrap_or_default().to_string().into()
    }
}

/// `watch(ws, log, on)`.
fn watch(ws: &WebSocket, log: &Log, on: &Value) {
    let seen: Rc<RefCell<HashMap<&'static str, usize>>> = Rc::default();
    let heard = {
        let (ws, log, on) = (ws.clone(), log.clone(), on.clone());
        move |event: &'static str, rest: Vec<Value>| {
            let mut line = vec![json!(event)];
            line.extend(rest);
            line.extend([json!(ws.ready_state() as u8), json!(ws.buffered_amount())]);
            log.borrow_mut().push(json!(line));
            let n = {
                let mut seen = seen.borrow_mut();
                let n = seen.entry(event).or_default();
                *n += 1;
                *n - 1
            };
            for a in on[event][n].as_array().into_iter().flatten() {
                run(&ws, a, &log);
            }
        }
    };
    let (h, w) = (heard.clone(), ws.clone());
    ws.on_open(move || h("open", vec![json!(w.protocol()), json!(w.extensions())]));
    let h = heard.clone();
    ws.on_message(move |data, binary| h("message", vec![json!(show(data)), json!(binary)]));
    let h = heard.clone();
    ws.on_ping(move |data| h("ping", vec![json!(show(data))]));
    let h = heard.clone();
    ws.on_pong(move |data| h("pong", vec![json!(show(data))]));
    let h = heard.clone();
    ws.on_error(move |e| h("error", vec![json!(err(e))]));
    let h = heard.clone();
    ws.on_close(move |code, reason| h("close", vec![json!(code), json!(show(reason))]));
    let h = heard.clone();
    ws.on_upgrade(move |res| h("upgrade", vec![json!(res.status_code())]));
    if !on["unexpected-response"].is_null() {
        ws.on_unexpected_response(move |req, res| heard("unexpected-response", vec![json!(req.path()), json!(res.status_code())]));
    }
}
fn run(ws: &WebSocket, a: &Value, log: &Log) {
    let label = a["do"].as_str().unwrap().to_string();
    let done = {
        let (ws, log, label) = (ws.clone(), log.clone(), label.clone());
        move |r| log.borrow_mut().push(json!([format!("{label} done"), outcome(r), ws.ready_state() as u8]))
    };
    let cb = a["cb"] == json!(true);
    let data = data_of(&a["data"]);
    let result = match label.as_str() {
        "send" => {
            let options = SendOptions {
                binary: a["options"]["binary"].as_bool(),
                no_compress: a["options"]["compress"] == json!(false),
                more: a["options"]["fin"] == json!(false),
            };
            match (a["data"]["text"].as_str(), cb) {
                (Some(t), true) => ws.send_cb(t, options, done),
                (Some(t), false) => ws.send_with(t, options),
                (None, true) => ws.send_cb(data, options, done),
                (None, false) => ws.send_with(data, options),
            }
        }
        "ping" if cb => ws.ping_cb(data, done),
        "ping" => ws.ping(data),
        "pong" if cb => ws.pong_cb(data, done),
        "pong" => ws.pong(data),
        "close" => match a["code"].as_u64() {
            Some(code) => ws.close_with(code as u16, data_of(&a["reason"])),
            None => {
                ws.close();
                Ok(())
            }
        },
        "limit" => {
            ws.set_max_payload(a["bytes"].as_i64().unwrap());
            Ok(())
        }
        "terminate" => {
            ws.terminate();
            Ok(())
        }
        "pause" => {
            ws.pause();
            Ok(())
        }
        _ => {
            ws.resume();
            Ok(())
        }
    };
    log.borrow_mut().push(json!([label, outcome(result), ws.ready_state() as u8, ws.buffered_amount()]));
}
type Flush = Rc<dyn Fn()>;
/// `plain(socket, log)`.
fn plain(socket: &Duplex, log: &Log) -> Flush {
    let got: Rc<RefCell<Vec<u8>>> = Rc::default();
    let flush: Flush = {
        let (got, log) = (got.clone(), log.clone());
        Rc::new(move || {
            let all = got.take();
            if !all.is_empty() {
                log.borrow_mut().push(json!(["bytes", show(&all)]));
            }
        })
    };
    socket.on_data(move |c| got.borrow_mut().extend_from_slice(c));
    let (f, l) = (flush.clone(), log.clone());
    socket.on_end(move || {
        f();
        l.borrow_mut().push(json!(["end"]));
    });
    socket.on_error(|_| {});
    let (f, l) = (flush.clone(), log.clone());
    socket.on_close(move || {
        f();
        l.borrow_mut().push(json!(["closed"]));
    });
    flush
}
fn deflate(o: &Value) -> PerMessageDeflate {
    match o {
        Value::Bool(on) => (*on).into(),
        Value::Null => PerMessageDeflate::Default,
        o => deflate_options(o).into(),
    }
}
fn server_options(o: &Value, log: &Log) -> ServerOptions {
    let size = |k: &str| o[k].as_u64().map(|n| n as usize);
    let mut options = ServerOptions {
        path: o["path"].as_str().map(String::from),
        per_message_deflate: deflate(&o["perMessageDeflate"]),
        max_payload: o["maxPayload"].as_i64(),
        allow_synchronous_events: o["allowSynchronousEvents"].as_bool(),
        auto_pong: o["autoPong"].as_bool(),
        close_timeout: o["closeTimeout"].as_i64(),
        skip_utf8_validation: o["skipUTF8Validation"] == json!(true),
        max_buffered_chunks: size("maxBufferedChunks"),
        max_fragments: size("maxFragments"),
        ..Default::default()
    };
    if let Some(choice) = o.get("choose") {
        let choice = choice.as_str().map(String::from);
        options.handle_protocols = Some(Rc::new(move |_, _| choice.clone()));
    }
    if let Some(v) = o.get("verify").cloned() {
        let log = log.clone();
        options.verify_client = Some(Rc::new(move |info: &VerifyInfo, done| {
            log.borrow_mut().push(json!(["verify", info.origin, info.secure, info.req.url()]));
            let v = v.clone();
            let late = v["late"].as_i64();
            let answer = move || {
                if v["ok"] == json!(true) {
                    return done.accept();
                }
                let headers = v["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), HeaderValue::from(v.as_str().unwrap())));
                match (v["code"].as_u64(), v["message"].as_str()) {
                    (None, _) => done.done(false),
                    (Some(code), None) => done.reject(code as u16),
                    (Some(code), Some(m)) => done.reject_with(code as u16, m, HttpHeaders(headers.collect())),
                }
            };
            match late {
                Some(ms) => _ = set_timeout(ms, answer),
                None => answer(),
            }
        }));
    }
    options
}
fn client_options(o: &Value, masked: bool) -> ClientOptions {
    let size = |k: &str| o[k].as_u64().map(|n| n as usize);
    let headers = o["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), HeaderValue::from(v.as_str().unwrap())));
    ClientOptions {
        protocols: o["protocols"].as_array().into_iter().flatten().map(|p| p.as_str().unwrap().into()).collect(),
        headers: HeadersInit::Object(HttpHeaders(headers.collect())),
        origin: o["origin"].as_str().map(String::from),
        per_message_deflate: deflate(&o["perMessageDeflate"]),
        handshake_timeout: o["handshakeTimeout"].as_i64(),
        max_payload: o["maxPayload"].as_i64(),
        allow_synchronous_events: o["allowSynchronousEvents"].as_bool(),
        auto_pong: o["autoPong"].as_bool(),
        close_timeout: o["closeTimeout"].as_i64(),
        skip_utf8_validation: o["skipUTF8Validation"] == json!(true),
        max_buffered_chunks: size("maxBufferedChunks"),
        max_fragments: size("maxFragments"),
        generate_mask: masked.then(|| Rc::new(|m: &mut [u8; 4]| *m = [1, 2, 3, 4]) as _),
        ..Default::default()
    }
}

#[derive(Clone)]
enum Side {
    Ws(WebSocket),
    Plain(Duplex),
}
/// `req.replace(key, "KEY")` and the port.
fn anonymous(head: &str, key: &str) -> String {
    let mut text = head.replace(key, "KEY");
    if let Some(at) = text.find("127.0.0.1:") {
        let end = text[at..].find('\r').map_or(text.len(), |n| at + n);
        text.replace_range(at..end, "HOST");
    }
    text
}
async fn program(spec: Value, dir: String) -> Value {
    let (server_log, client_log): (Log, Log) = Default::default();
    let conns: Rc<RefCell<Vec<Side>>> = Rc::default();
    let flush: Rc<RefCell<Option<Flush>>> = Rc::default();
    let unix = spec["unix"] == json!(true);
    let kind = spec["kind"].as_str().unwrap().to_string();
    let head = unhex(spec["head"].as_str().unwrap_or_default());
    let listen = || if unix { net::ListenOptions::from(dir.as_str()) } else { net::ListenOptions { host: Some("127.0.0.1".into()), ..Default::default() } };
    let mut wss = None;
    let mut serve: Option<Rc<dyn Fn(Duplex)>> = None;
    let (port, stop): (u16, Box<dyn Fn()>);
    if kind == "client" {
        let options = net::ServerOptions { no_delay: true, allow_half_open: true, ..Default::default() };
        let (log, conns, flush, answer) = (server_log.clone(), conns.clone(), flush.clone(), spec["answer"].as_str().map(String::from));
        let on_connection: Rc<dyn Fn(Duplex)> = Rc::new(move |s| {
            conns.borrow_mut().push(Side::Plain(s.clone()));
            s.on_error(|_| {});
            let on_head: Rc<RefCell<Option<rt::events::Subscription>>> = Rc::default();
            let (text, off, socket) = (RefCell::new(String::new()), on_head.clone(), s.clone());
            let (log, flush, answer, extra) = (log.clone(), flush.clone(), answer.clone(), head.clone());
            *on_head.borrow_mut() = Some(s.on_data(move |c| {
                text.borrow_mut().extend(c.iter().map(|b| char::from(*b)));
                let head = text.borrow().clone();
                if !head.contains("\r\n\r\n") {
                    return;
                }
                off.take().unwrap().off();
                let key = head.split("Sec-WebSocket-Key: ").nth(1).unwrap().split('\r').next().unwrap();
                log.borrow_mut().push(json!(["request", anonymous(&head, key)]));
                *flush.borrow_mut() = Some(plain(&socket, &log));
                if let Some(answer) = &answer {
                    let accept = rt::crypto::sha1().update(key).update(GUID).digest_base64();
                    socket.write([latin1(&answer.replace("$ACCEPT", &accept)), extra.clone()].concat());
                }
            }));
        });
        serve = Some(on_connection.clone());
        let server = net::create_server(options, move |s| on_connection(s.as_duplex().clone()));
        server.listen(listen()).await.unwrap();
        port = server.address_info().map_or(0, |a| a.port);
        stop = Box::new(move || server.close().detach());
    } else {
        let server = http::create_server(|_, res| {
            res.set_send_date(false);
            res.end_with("plain");
        });
        let no_server = spec["noServer"] == json!(true);
        let options = server_options(&spec["server"], &server_log);
        let made = WebSocketServer::new(ServerOptions { no_server, server: (!no_server).then(|| server.clone()), ..options }).unwrap();
        if no_server {
            let w = made.clone();
            server.on_upgrade(move |req, socket, head| {
                let wss = w.clone();
                w.handle_upgrade(req, socket, head, move |ws, req| _ = wss.emit_connection(ws, req)).unwrap();
            });
        }
        let (log, conns, on, w) = (server_log.clone(), conns.clone(), spec["onServer"].clone(), made.clone());
        made.on_connection(move |ws, req| {
            log.borrow_mut().push(json!(["connection", req.url(), ws.protocol(), ws.extensions(), w.clients().len()]));
            watch(ws, &log, &on);
            conns.borrow_mut().push(Side::Ws(ws.clone()));
        });
        let log = server_log.clone();
        made.on_close(move || log.borrow_mut().push(json!(["server close"])));
        server.listen(listen()).await.unwrap();
        port = server.port();
        wss = Some(made);
        stop = Box::new(move || server.close().detach());
    }
    let client = if kind == "server" {
        let to = if unix { net::ConnectOptions::from(dir.as_str()) } else { net::ConnectOptions { port, host: Some("127.0.0.1".into()), no_delay: true, ..Default::default() } };
        let s = net::connect(to).as_duplex().clone();
        *flush.borrow_mut() = Some(plain(&s, &client_log));
        s.write([latin1(spec["request"].as_str().unwrap()), unhex(spec["head"].as_str().unwrap_or_default())].concat());
        Some(Side::Plain(s))
    } else {
        let path = spec["path"].as_str().unwrap_or("/");
        let url = if unix { format!("ws+unix:{dir}:{path}") } else { format!("ws://127.0.0.1:{port}{path}") };
        let mut options = client_options(&spec["client"], kind == "client");
        let over: Option<Socket> = match spec["over"].as_str() {
            Some("net") => {
                let s = net::connect((port, "127.0.0.1"));
                let connected = Deferred::new();
                let d = connected.clone();
                s.once_connect(move || _ = d.resolve(()));
                connected.promise().await;
                Some(s.into())
            }
            Some(_) => {
                let (a, b) = Duplex::pair();
                serve.as_ref().unwrap()(b);
                Some(a.into())
            }
            None => None,
        };
        options.request.create_connection = over.map(|s| Rc::new(move |_: &net::ConnectOptions| Ok(s.clone())) as _);
        match WebSocket::new(&url, options) {
            Ok(ws) => {
                watch(&ws, &client_log, &spec["onClient"]);
                Some(Side::Ws(ws))
            }
            Err(e) => {
                client_log.borrow_mut().push(json!(["new", err(&e)]));
                None
            }
        }
    };
    let turn = async || {
        sleep(TURN).await;
        let f = flush.borrow().clone();
        if let Some(f) = f {
            f();
        }
    };
    if client.is_some() {
        turn().await;
        for step in spec["steps"].as_array().unwrap() {
            server_log.borrow_mut().push(json!(["-"]));
            client_log.borrow_mut().push(json!(["-"]));
            let on_server = step["on"] == json!("server");
            let log = if on_server { &server_log } else { &client_log };
            let side = if on_server { conns.borrow().first().cloned() } else { client.clone() };
            if step["closeServer"] == json!(true) {
                let (closed, log) = (wss.as_ref().unwrap().close(), log.clone());
                rt::spawn(async move {
                    let how = outcome(closed.await);
                    log.borrow_mut().push(json!(["server closed", how]));
                })
                .detach();
            } else {
                match side {
                    None => log.borrow_mut().push(json!(["nobody"])),
                    Some(Side::Ws(ws)) => run(&ws, step, log),
                    Some(Side::Plain(s)) => match (step["bytes"].as_str(), step["do"].as_str()) {
                        (Some(b), _) if !s.destroyed() => _ = s.write(unhex(b)),
                        (None, Some("end")) => s.end(),
                        (None, _) => s.destroy(),
                        _ => {}
                    },
                }
            }
            turn().await;
        }
    }
    let all: Vec<Side> = client.into_iter().chain(conns.take()).collect();
    for s in all {
        match s {
            Side::Ws(ws) => ws.terminate(),
            Side::Plain(s) => s.destroy(),
        }
    }
    if let Some(wss) = wss {
        wss.close().detach();
    }
    stop();
    sleep(TURN).await;
    json!({"server": *server_log.borrow(), "client": *client_log.borrow()})
}

/// `WS_PROGRAMS=<file>` runs that file's programs instead, and says how many differ.
#[test]
fn both_sides_see_what_they_see_in_node() {
    let file = std::env::var("WS_PROGRAMS").ok();
    let text = file.as_ref().map_or_else(|| include_str!("../tests/golden/programs.json").to_string(), |p| std::fs::read_to_string(p).unwrap());
    let programs: Vec<Value> = serde_json::from_str(&text).unwrap();
    let (total, file_given) = (programs.len(), file.is_some());
    let dir = std::env::temp_dir().join(format!("ws-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let failed: Rc<RefCell<Vec<String>>> = Rc::default();
    let (queue, bad, at) = (Rc::new(RefCell::new(programs.into_iter())), failed.clone(), dir.to_str().unwrap().to_string());
    rt::runtime::run_test(false, async move {
        let paths = Cell::new(0);
        let attempt = async |p: &Value| {
            paths.set(paths.get() + 1);
            let run = program(p["spec"].clone(), format!("{at}/{}", paths.get()));
            rt::time::timeout(30_000, run).await.unwrap_or_else(|| json!("stuck"))
        };
        let differed = RefCell::new(Vec::new());
        let workers = (0..12).map(async |_| {
            loop {
                let Some(p) = queue.borrow_mut().next() else { return };
                let got = attempt(&p).await;
                if got != p["log"] {
                    differed.borrow_mut().push((p, got));
                } else if file_given {
                    eprintln!("true {}", p["name"]);
                }
            }
        });
        futures::future::join_all(workers).await;
        // What a turn holds depends on how busy the machine is: what differed is run again by itself.
        for (p, mut got) in differed.take() {
            for _ in 0..2 {
                if got != p["log"] {
                    got = attempt(&p).await;
                }
            }
            if file_given {
                eprintln!("{} {}", got == p["log"], p["name"]);
            }
            if got != p["log"] {
                bad.borrow_mut().push(format!("{}\n  spec {}\n  node {}\n  rust {got}", p["name"], p["spec"], p["log"]));
            }
        }
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let failed = failed.borrow();
    assert!(failed.is_empty(), "{} of {total} differ:\n{}", failed.len(), failed.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}
