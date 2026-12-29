//! Programs run on real node:http (`tests/oracle/http-programs.mjs`) and here: the same log, line by line.
use crate::client::{ClientRequest, RequestOptions, request};
use crate::common::{HeaderValue, HeadersInit, HttpHeaders, latin1};
use crate::incoming::{IncomingInit, IncomingMessage};
use crate::outgoing::OutgoingMessage;
use crate::server::{Server, ServerOptions, ServerResponse};
use crate::socket::Socket;
use futures::StreamExt;
use rt_core::promise::tick;
use rt_core::runtime::run_test;
use rt_core::{Error, Result};
use rt_fs::stream::{Bytes, Duplex, DuplexOptions, Readable, ReadableOptions};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;
fn say(log: &Log, line: impl Into<String>) {
    log.borrow_mut().push(line.into());
}
async fn settle() {
    for _ in 0..12 {
        tick().await;
    }
}
fn shown(e: &Error) -> String {
    format!("{}/{}/{}", e.name(), e.code().unwrap_or("-"), e.message())
}
fn outcome(r: &Result<()>) -> String {
    r.as_ref().map_or_else(shown, |()| "ok".into())
}
fn show(chunk: &[u8]) -> String {
    let mut text = rt_js::buffer::to_latin1(chunk);
    let mut from = 0;
    while let Some(at) = text[from..].find("Date: ").map(|i| i + from) {
        from = at + 6;
        if let Some(end) = text[at..].find("\r\n").map(|i| i + at).filter(|&e| text[..e].ends_with(" GMT")) {
            text.replace_range(at + 6..end, "D");
        }
    }
    json!(text).to_string()
}
macro_rules! log_events {
    ($log:expr, $name:expr, $on:expr, $($event:ident $label:literal),*) => { $({
        let (log, name) = ($log.clone(), $name.to_string());
        $on.$event(move || say(&log, format!("{name}:{}", $label)));
    })* };
}
fn on_error(log: &Log, name: &str, on: impl FnOnce(Box<dyn Fn(&Error)>)) {
    let (log, name) = (log.clone(), name.to_string());
    on(Box::new(move |e| say(&log, format!("{name}:error {}", shown(e)))));
}
fn on_data(log: &Log, name: &str, on: impl FnOnce(Box<dyn Fn(&Bytes)>)) {
    let (log, name) = (log.clone(), name.to_string());
    on(Box::new(move |c| say(&log, format!("{name}:data {}", show(c)))));
}
fn watch_duplex(log: &Log, name: &str, s: &Duplex) {
    log_events!(log, name, s, on_end "end", on_close "close");
    on_error(log, name, |f| drop(s.on_error(f)));
    on_data(log, name, |f| drop(s.on_data(f)));
}
fn value(v: &Value) -> HeaderValue {
    match v {
        Value::Array(l) => HeaderValue::Many(l.iter().map(|x| x.as_str().unwrap().to_string()).collect()),
        v => HeaderValue::One(v.as_str().unwrap().to_string()),
    }
}
fn headers(v: &Value) -> HeadersInit {
    match v {
        Value::Array(l) => HeadersInit::raw(&l.iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>()),
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), value(v))).collect::<HttpHeaders>().into(),
        _ => ().into(),
    }
}
fn js(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap()
}

enum Sent<'a> {
    Response(&'a ServerResponse),
    Request(&'a ClientRequest),
}
fn props(m: &OutgoingMessage) -> String {
    js(&json!([
        m.headers_sent(),
        m.writable_ended(),
        m.writable_ended(),
        m.writable_finished(),
        m.writable_length(),
        m.writable_need_drain(),
        m.destroyed(),
        m.closed(),
        m.socket().is_some(),
        m.should_keep_alive()
    ]))
}
fn send(log: &Log, name: &str, to: Sent, op: &Value) {
    let (what, a, b) = (op[0].as_str().unwrap(), &op[1], &op[2]);
    let m: &OutgoingMessage = match &to {
        Sent::Response(r) => r,
        Sent::Request(r) => r,
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let cb = {
        let (log, name) = (log.clone(), name.to_string());
        move |r: Result<()>| say(&log, format!("{name}:cb {}", outcome(&r)))
    };
    let with_cb = b.as_bool() == Some(true);
    let unit = |r: Result<()>| r.map(|()| None);
    let res = || if let Sent::Response(r) = &to { *r } else { panic!("{what} of a request") };
    let done: Result<Option<String>> = match what {
        "status" => {
            res().set_status_code(a.as_i64().unwrap());
            Ok(None)
        }
        "message" => {
            res().set_status_message(text(a));
            Ok(None)
        }
        "set" => m.set_header(&text(a), value(b)).map(|_| None),
        "append" => m.append_header(&text(a), value(b)).map(|_| None),
        "remove" => unit(m.remove_header(&text(a))),
        "get" => Ok(Some(m.get_header(&text(a)).map_or("null".into(), |v| js(&v)))),
        "names" => Ok(Some(js(&(m.get_header_names(), m.get_raw_header_names(), m.get_headers())))),
        "head" => res().write_head(a.as_i64().unwrap(), headers(b)).map(|_| None),
        "headWith" => res().write_head_with(a.as_i64().unwrap(), &text(b), ()).map(|_| None),
        "trailers" => unit(m.add_trailers(headers(a))),
        "flush" => {
            m.flush_headers();
            Ok(None)
        }
        "write" => Ok(Some(if with_cb { m.write_cb(text(a), cb) } else { m.write(text(a)) }.to_string())),
        "bytes" => Ok(Some(if with_cb { m.write_cb(text(a).into_bytes(), cb) } else { m.write(text(a).into_bytes()) }.to_string())),
        "big" => Ok(Some(m.write("x".repeat(a.as_u64().unwrap() as usize)).to_string())),
        "end" => {
            match (a.as_str(), with_cb) {
                (None, false) => m.end(),
                (None, true) => m.end_cb(cb),
                (Some(t), false) => m.end_with(t.to_string()),
                (Some(t), true) => m.end_with_cb(t.to_string(), cb),
            }
            Ok(None)
        }
        "endBytes" => {
            m.end_with(text(a).into_bytes());
            Ok(None)
        }
        "destroy" => {
            match a.as_str() {
                Some(t) => m.destroy_with(Error::new(t)),
                None => m.destroy(),
            }
            Ok(None)
        }
        "abort" => {
            if let Sent::Request(r) = &to {
                r.abort();
            }
            Ok(None)
        }
        "cork" => {
            m.cork();
            Ok(None)
        }
        "uncork" => {
            m.uncork();
            Ok(None)
        }
        "continue" => unit(res().write_continue()),
        "processing" => unit(res().write_processing()),
        "info" => unit(res().write_information(a.as_i64().unwrap(), headers(b))),
        "props" => Ok(Some(props(m))),
        other => panic!("{other}"),
    };
    match done {
        Ok(Some(v)) => say(log, format!("{name}.{what}={v}")),
        Ok(None) => {}
        Err(e) => say(log, format!("{name}.{what} threw {}", shown(&e))),
    }
}
fn read(log: &Log, name: &str, m: &IncomingMessage, op: &Value) -> bool {
    let (what, a) = (op[0].as_str().unwrap(), &op[1]);
    let done = match what {
        "data" => {
            log_events!(log, name, m, on_end "end");
            on_data(log, name, |f| drop(m.on_data(f)));
            None
        }
        "resume" => {
            m.resume();
            None
        }
        "pause" => {
            m.pause();
            None
        }
        "rdestroy" => {
            match a.as_str() {
                Some(t) => m.destroy_with(Error::new(t)),
                None => m.destroy(),
            }
            None
        }
        "trailersIn" => Some(js(&(m.trailers(), m.raw_trailers()))),
        "state" => Some(js(&json!([m.complete(), m.aborted(), m.destroyed(), m.readable_ended(), m.upgrade()]))),
        "distinct" => Some(js(&m.headers_distinct())),
        "forAwait" => {
            let (log, name, one, mut iter) = (log.clone(), name.to_string(), a.as_bool() == Some(true), m.iter());
            rt_core::spawn(async move {
                while let Some(chunk) = iter.next().await {
                    match chunk {
                        Ok(c) => say(&log, format!("{name}:chunk {}", show(&c))),
                        Err(e) => return say(&log, format!("{name}:failed {}", shown(&e))),
                    }
                    if one {
                        break;
                    }
                }
                drop(iter);
                say(&log, format!("{name}:over"));
            });
            None
        }
        _ => return false,
    };
    if let Some(v) = done {
        say(log, format!("{name}.{what}={v}"));
    }
    true
}

fn pair(p: &Value) -> (Duplex, Duplex) {
    p["hwm"].as_u64().map_or_else(Duplex::pair, |n| Duplex::pair_with(DuplexOptions::new().high_water_mark(n as usize)))
}
fn taken(log: &Log, socket: &Socket) {
    watch_duplex(log, "up", socket);
    socket.write("raw:");
}

async fn run_server(p: &Value, log: &Log) {
    let o = &p["options"];
    let server = Server::new(ServerOptions {
        no_require_host_header: o["requireHostHeader"] == json!(false),
        reject_non_standard_body_writes: o["rejectNonStandardBodyWrites"] == json!(true),
        max_header_size: o["maxHeaderSize"].as_u64().map(|n| n as usize),
        join_duplicate_headers: o["joinDuplicateHeaders"] == json!(true),
        keep_alive_timeout: o["keepAliveTimeout"].as_i64(),
        ..Default::default()
    });
    server.set_max_requests_per_socket(p["maxRequests"].as_i64().unwrap_or(0));
    if p["listened"] == json!(true) {
        server.track_connections();
    }
    server.set_http_allow_half_open(p["halfOpen"] == json!(true));
    let all: Rc<RefCell<Vec<(IncomingMessage, ServerResponse)>>> = Rc::default();
    let on = |k: &str| p[k] == json!(true);
    let serve = |kind: &'static str| {
        let (log, all, handlers) = (log.clone(), all.clone(), p["handlers"].clone());
        move |req: &IncomingMessage, res: &ServerResponse| {
            let i = all.borrow().len();
            all.borrow_mut().push((req.clone(), res.clone()));
            let (r, s) = (format!("r{i}"), format!("s{i}"));
            say(
                &log,
                format!("{kind} {r} {} {} {} {} {}", req.method(), json!(req.url()), req.http_version(), js(&req.headers()), js(&req.raw_headers())),
            );
            log_events!(log, r, req, on_close "close", on_aborted "aborted");
            on_error(&log, &r, |f| drop(req.on_error(f)));
            log_events!(log, s, res, on_finish "finish", on_close "close", on_drain "drain");
            on_error(&log, &s, |f| drop(res.on_error(f)));
            let default = json!([["end", "default", false]]);
            let ops = handlers.get(i).unwrap_or(&default);
            for op in ops.as_array().unwrap() {
                if !read(&log, &r, req, op) {
                    send(&log, &s, Sent::Response(res), op);
                }
            }
        }
    };
    server.on_request(serve("request"));
    if on("checkContinue") {
        server.on_check_continue(serve("checkContinue"));
    }
    if on("checkExpectation") {
        server.on_check_expectation(serve("checkExpectation"));
    }
    if on("clientError") {
        let log = log.clone();
        server.on_client_error(move |e, s| {
            say(&log, format!("clientError {}", shown(e)));
            s.end_with("HTTP/1.1 400 Mine\r\n\r\n");
        });
    }
    if on("dropRequest") {
        let log = log.clone();
        server.on_drop_request(move |req, _| say(&log, format!("dropRequest {}", req.url())));
    }
    let handed = |kind: &'static str| {
        let log = log.clone();
        move |req: &IncomingMessage, s: &Socket, head: &Bytes| {
            say(&log, format!("{kind} {} {} {} head={}", req.method(), json!(req.url()), js(&req.headers()), show(head)));
            taken(&log, s);
        }
    };
    if on("upgrade") {
        server.on_upgrade(handed("upgrade"));
    }
    if on("connect") {
        server.on_connect(handed("connect"));
    }
    let (far, near) = pair(p);
    watch_duplex(log, "c", &far);
    server.emit_connection(near);
    for op in p["ops"].as_array().unwrap() {
        let at = || all.borrow().get(op[1].as_u64().unwrap() as usize).cloned();
        match op[0].as_str().unwrap() {
            "send" => {
                let r = far.write(latin1(op[1].as_str().unwrap()));
                say(log, format!("c.write={r}"));
            }
            "fin" => far.end(),
            "gone" => match op[1].as_str() {
                Some(t) => far.destroy_with(Error::new(t)),
                None => far.destroy(),
            },
            "tick" => tick().await,
            "res" => {
                if let Some((_, res)) = at() {
                    send(log, &format!("s{}", op[1]), Sent::Response(&res), &op[2]);
                }
            }
            "req" => {
                if let Some((req, _)) = at() {
                    read(log, &format!("r{}", op[1]), &req, &op[2]);
                }
            }
            "idle" => server.close_idle_connections(),
            _ => server.close_all_connections(),
        }
    }
    settle().await;
}

async fn run_client(p: &Value, log: &Log) {
    let (far, near) = pair(p);
    watch_duplex(log, "s", &far);
    let o = &p["options"];
    let text = |k: &str| o[k].as_str().map(str::to_string);
    let options = RequestOptions {
        method: text("method"),
        path: text("path"),
        host: text("host"),
        port: o["port"].as_u64().map(|n| n as u16),
        auth: text("auth"),
        no_set_host: o["setHost"] == json!(false),
        no_default_headers: o["setDefaultHeaders"] == json!(false),
        headers: headers(&o["headers"]),
        create_connection: Some(Rc::new(move |_| Ok(near.clone().into()))),
        ..Default::default()
    };
    let req = match request(options) {
        Ok(r) => r,
        Err(e) => return say(log, format!("threw {}", shown(&e))),
    };
    log_events!(log, "q", req, on_finish "finish", on_close "close", on_drain "drain", on_abort "abort", on_continue "continue");
    on_error(log, "q", |f| drop(req.on_error(f)));
    let l = log.clone();
    req.on_socket(move |_| say(&l, "q:socket"));
    if p["information"] == json!(true) {
        let l = log.clone();
        req.on_information(move |i| say(&l, format!("information {} {} {}", i.status_code(), i.status_message(), js(&i.headers()))));
    }
    let got: Rc<RefCell<Option<IncomingMessage>>> = Rc::default();
    if let Some(ops) = p["response"].as_array().cloned() {
        let (log, got) = (log.clone(), got.clone());
        req.on_response(move |r| {
            *got.borrow_mut() = Some(r.clone());
            say(
                &log,
                format!(
                    "response {} {} {} {} {}",
                    r.status_code(),
                    json!(r.status_message()),
                    r.http_version(),
                    js(&r.headers()),
                    js(&r.raw_headers())
                ),
            );
            log_events!(log, "a", r, on_close "close", on_aborted "aborted");
            on_error(&log, "a", |f| drop(r.on_error(f)));
            for op in &ops {
                read(&log, "a", r, op);
            }
        });
    }
    let handed = |kind: &'static str| {
        let log = log.clone();
        move |r: &IncomingMessage, s: &Socket, head: &Bytes| {
            say(&log, format!("{kind} {} {} head={}", r.status_code(), js(&r.headers()), show(head)));
            taken(&log, s);
        }
    };
    if p["upgrade"] == json!(true) {
        req.on_upgrade(handed("upgrade"));
    }
    if p["connect"] == json!(true) {
        req.on_connect(handed("connect"));
    }
    for op in p["ops"].as_array().unwrap() {
        match op[0].as_str().unwrap() {
            "tick" => tick().await,
            "answer" => {
                far.write(latin1(op[1].as_str().unwrap()));
            }
            "fin" => far.end(),
            "gone" => match op[1].as_str() {
                Some(t) => far.destroy_with(Error::new(t)),
                None => far.destroy(),
            },
            "a" => {
                let res = got.borrow().clone();
                if let Some(r) = res {
                    read(log, "a", &r, &op[1]);
                }
            }
            _ => send(log, "q", Sent::Request(&req), op),
        }
    }
    settle().await;
    say(log, format!("last {} {} {} {}", props(&req), req.destroyed(), req.aborted(), req.reused_socket()));
}

/// What of a log is compared. Promises and ticks take turns otherwise here than in Node, so with a `for await` the
/// order is not; an uncaught error skips the rest of what Node was doing; and 'close' is the last event here.
fn comparable(program: &Value, log: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for line in log {
        // After its 'close' a message of this port says nothing.
        let over = line.split_once(':').is_some_and(|(name, event)| {
            matches!(event, "close" | "finish" | "drain") && !name.contains(' ') && out.iter().any(|l| l.strip_suffix(":close") == Some(name))
        });
        if over {
            continue;
        }
        out.push(line.clone());
        if line.starts_with("uncaught") {
            break;
        }
    }
    if program.to_string().contains("\"forAwait\"") {
        out.sort();
    }
    out
}

#[test]
fn programs_log_what_node_logs() {
    let path = std::env::var("RT_HTTP_PROGRAMS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/http-programs.json").into());
    let all: Vec<(Value, Vec<String>)> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut wrong = 0;
    for (i, (program, want)) in all.iter().enumerate() {
        let got = run_test(false, async {
            let log = Log::default();
            let l = log.clone();
            let _uncaught = rt_core::tick::on_uncaught(move |e| say(&l, format!("uncaught {}", shown(e))));
            if program["kind"] == "server" {
                run_server(program, &log).await;
            } else {
                run_client(program, &log).await;
            }
            log.take()
        });
        let (got, want) = (comparable(program, &got), comparable(program, want));
        if got != want {
            wrong += 1;
            if wrong <= 3 && program.to_string().len() < 1500 {
                let at = got.iter().zip(&want).take_while(|(a, b)| a == b).count();
                println!("--- {i}: {program}\nat {at}:\n got {:#?}\nwant {:#?}", &got[at.saturating_sub(3)..], &want[at.saturating_sub(3)..]);
            }
        }
    }
    assert_eq!(wrong, 0, "of {}", all.len());
}

/// Serves `sent` on a connection, which the client closes before the answers end when `gone`; whether the connection is
/// freed once nobody holds an exchange.
async fn freed_after(sent: &str, gone: bool) -> bool {
    let exchanges: Rc<RefCell<Vec<(IncomingMessage, ServerResponse)>>> = Rc::default();
    let all = exchanges.clone();
    let server = Server::new(ServerOptions::default());
    server.on_request(move |req, res| {
        let held = res.clone();
        req.on_error(move |_| drop(held.clone()));
        res.write("first");
        all.borrow_mut().push((req.clone(), res.clone()));
    });
    let (far, near) = Duplex::pair();
    far.on_error(|_| {});
    let connection = server.emit_connection(near).downgrade();
    far.resume();
    far.write(sent.to_string());
    settle().await;
    if gone {
        far.destroy_with(Error::new("gone"));
        settle().await;
    }
    let all = exchanges.take();
    assert_eq!(all.len(), sent.matches("GET").count());
    all.iter().for_each(|(_, res)| res.end());
    settle().await;
    far.end();
    drop(all);
    settle().await;
    connection.upgrade().is_none()
}

#[test]
fn a_connection_is_freed_with_its_responses() {
    run_test(false, async {
        let get = "GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        assert!(freed_after(get, false).await, "answered");
        assert!(freed_after(get, true).await, "the client left");
        assert!(freed_after(&get.repeat(2), true).await, "the client left with a request in the queue");
    });
}

#[test]
fn a_response_in_memory_is_freed() {
    run_test(false, async {
        let req = IncomingMessage::from_readable(Readable::new(ReadableOptions::new().read(|_, _| {})), IncomingInit::default());
        let res = ServerResponse::in_memory(&req, |_| {});
        // Its body is never read, so the request never closes and keeps its listeners.
        let held = res.clone();
        req.on_error(move |_| drop(held.clone()));
        let connection = res.socket().unwrap().downgrade();
        res.end_with("answer");
        settle().await;
        assert!(res.closed());
        drop((req, res));
        settle().await;
        assert!(connection.upgrade().is_none());
    });
}
