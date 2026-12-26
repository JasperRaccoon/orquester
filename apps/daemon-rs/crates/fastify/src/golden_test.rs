//! The apps of `tests/oracle/apps.mjs`, answering what the real fastify did: on the wire, to `inject`, and in the log.
use crate::*;
use bytes::Bytes;
use rt::net::{ConnectOptions, connect};
use rt::stream::{Readable, Transform, TransformOptions};
use rt::{Error, json, spawn};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;
type Say = Rc<dyn Fn(String)>;

fn error(message: &str, props: Value) -> Error {
    let Value::Object(props) = props else { return Error::new(message) };
    props.into_iter().fold(Error::new(message), |e, (k, v)| match (k.as_str(), v) {
        ("code", Value::String(c)) => e.with_code(c),
        (_, v) => e.with_prop(&k, v),
    })
}
fn chunks(list: &[&'static str]) -> Readable {
    Readable::from_chunks(list.to_vec())
}

fn replies(options: FastifyOptions, _: Say) -> Fastify {
    let app = Fastify::new(options);
    app.get("/object", |_, _| async { Ok(json!({ "a": 1, "b": [true, null], "c": "ñ" })) });
    app.get("/string", |_, _| async { Ok("héllo") });
    app.get("/html", |_, reply| async move { reply.type_("text/html").send("<p>hi</p>") });
    app.get("/buffer", |_, _| async { Ok(Bytes::from_static(&[0, 1, 255])) });
    app.get("/null", |_, _| async { Ok(Value::Null) });
    app.get("/undefined", |_, reply| async move { reply.send(()) });
    app.get("/undefined-async", |_, reply| async move {
        reply.code(200);
        Ok(())
    });
    app.get("/number", |_, _| async { Ok(12) });
    app.get("/zero", |_, _| async { Ok(0) });
    app.get("/bool", |_, _| async { Ok(false) });
    app.get("/list", |_, _| async { Ok(json!([1, "2"])) });
    app.get("/empty", |_, _| async { Ok("") });
    app.get("/stream", |_, _| async { Ok(chunks(&["one ", "two"])) });
    app.get("/stream-typed", |_, reply| async move { reply.type_("text/csv").header("content-length", 7).send(chunks(&["one ", "two"])) });
    app.get("/204", |_, reply| async move { reply.code(204).send(()) });
    app.get("/204-body", |_, reply| async move { reply.code(204).send(json!({ "gone": 1 })) });
    app.get("/304", |_, reply| async move { reply.code(304).send(()) });
    app.get("/304-body", |_, reply| async move { reply.code(304).send("same") });
    app.get("/headers", |_, reply| async move {
        reply.code(201).headers([("X-One", "1"), ("x-two", "2")]).header("X-Three", "3").send(json!({ "ok": true }))
    });
    app.get("/cookies", |_, reply| async move {
        reply.header("set-cookie", "a=1").header("Set-Cookie", "b=2").header("set-cookie", vec!["c=3".to_string(), "d=4".into()]).send("ok")
    });
    app.get("/header-again", |_, reply| async move { reply.header("x-a", "1").header("X-A", "2").remove_header("X-None").send("ok") });
    app.get("/error", |_, _| async { Err::<(), _>(Error::new("broken")) });
    app.get("/error-422", |_, _| async { Err::<(), _>(error("unprocessable", json!({ "statusCode": 422, "code": "E_NO" }))) });
    app.get("/error-status", |_, _| async { Err::<(), _>(error("teapot", json!({ "status": 418 }))) });
    app.get("/error-399", |_, _| async { Err::<(), _>(error("low", json!({ "statusCode": 399 }))) });
    app.get("/error-headers", |_, _| async {
        Err::<(), _>(error("slow down", json!({ "statusCode": 429, "headers": { "Retry-After": "7", "x-list": ["a", "b"] } })))
    });
    app.get("/error-kept", |_, reply| async move {
        reply.code(409).type_("text/html");
        Err::<(), _>(Error::new("conflict"))
    });
    app.get("/send-error", |_, reply| async move { reply.code(503).send(Error::new("later")) });
    app.get("/type-error", |_, _| async { Err::<(), _>(Error::type_error("not a thing")) });
    app.get("/redirect", |_, reply| async move { reply.redirect("/else where") });
    app.get("/redirect-301", |_, reply| async move { reply.redirect_with("/moved", 301) });
    app.get("/redirect-code", |_, reply| async move { reply.code(307).redirect("/kept") });
    app.get("/json-text", |_, reply| async move { reply.type_("application/json").send("{\"raw\":1}") });
    app.get("/json-object", |_, reply| async move { reply.type_("application/problem+json").send(json!({ "a": 1 })) });
    app.get("/json-semicolon", |_, reply| async move { reply.type_("application/json;").send(json!({ "a": 1 })) });
    app.get("/json-latin", |_, reply| async move { reply.type_("application/json; charset=latin1").send(json!({ "a": 1 })) });
    app.get("/wrong-type", |_, reply| async move { reply.type_("text/plain").send(json!({ "a": 1 })) });
    app.get("/wrong-number", |_, reply| async move { reply.type_("text/plain").send(5) });
    app.get("/typed-null", |_, reply| async move { reply.type_("text/plain").send(Value::Null) });
    app.get("/typed-buffer", |_, reply| async move { reply.type_("image/png").send(Bytes::from_static(b"png")) });
    app.get("/twice", |_, reply| async move {
        reply.send("first")?;
        reply.send("second")
    });
    app.get("/send-and-return", |_, reply| async move {
        reply.send("sent")?;
        Ok(json!({ "also": 1 }))
    });
    app.get("/hijack", |_, reply| async move {
        reply.hijack();
        reply.raw().write_head(200, [("x-raw", "1")])?;
        reply.raw().end_with("by hand");
        Ok(())
    });
    app.get("/raw-end", |_, reply| async move {
        reply.raw().set_header("x-raw", "2")?;
        reply.raw().end_with("raw");
        Ok(reply)
    });
    app.get("/bad-code", |_, reply| async move { reply.code(999).send("never") });
    app.get("/bad-header", |_, reply| async move { reply.header("x-bad", "a\nb").send("never") });
    app.get("/length", |_, reply| async move { reply.header("content-length", "3").send("wrong") });
    app.get("/serializer", |_, reply| async move { reply.type_("text/yaml").serializer(|o| Ok(format!("a: {}", o["a"]))).send(json!({ "a": 5 })) });
    app.get("/stream-fails", |_, _| async {
        Ok(Readable::new(rt::stream::ReadableOptions::new().read(|this, _| this.destroy_with(error("no disk", json!({ "statusCode": 507 }))))))
    });
    app.get("/call-not-found", |_, reply| async move { reply.call_not_found() });
    app.get("/later", |_, reply| async move {
        rt::time::set_timeout(0, move || drop(reply.send(json!({ "later": true }))));
        Ok(Payload::Pending)
    });
    app.get("/get-headers", |_, reply| async move {
        reply.header("X-One", "1");
        let text = |name: &str| reply.get_header(name).map(|v| v.to_string());
        let all: serde_json::Map<String, Value> = reply.get_headers().iter().map(|(k, v)| (k.to_string(), v.to_string().into())).collect();
        let (has, one, none) = (reply.has_header("x-one"), text("X-ONE"), text("no"));
        Ok(json!({ "has": has, "one": one, "none": none, "all": all, "code": reply.status_code(), "sent": reply.sent() }))
    });
    app
}

fn requests(options: FastifyOptions, _: Say) -> Fastify {
    async fn show(r: Request, _: Reply) -> rt::Result<Value> {
        let route = r.route_options();
        let mut out = json!({
            "method": r.method(), "url": r.url(), "params": r.params().to_value(), "query": r.query().to_value(), "id": r.id(),
            "hostname": r.hostname(), "ip": r.ip(), "ips": null, "protocol": r.protocol(),
        });
        if r.server().trust().is_some() {
            out["ips"] = json!(r.ips());
        }
        // `undefined` is left out.
        if let Some(url) = &route.url {
            out["route"] = url.as_str().into();
        }
        out["methods"] = if let [one] = route.method.as_slice() { one.as_str().into() } else { json!(route.method) };
        out["limit"] = route.body_limit.into();
        out["is404"] = r.is_404().into();
        Ok(out)
    }
    async fn echo(r: Request, _: Reply) -> rt::Result<Value> {
        let kind = match &*r.body() {
            Body::Undefined => "undefined",
            Body::Json(v) => json::type_of(v),
            Body::Text(_) => "string",
            _ => "object",
        };
        Ok(json!({ "type": kind, "body": r.body_value() }))
    }
    let app = Fastify::new(FastifyOptions { max_param_length: 20, body_limit: 64, ..options });
    for path in ["/", "/p/:id", "/p/static", "/p/:id/sub/:other", "/p/:id/sub/fixed", "/w/*", "/w/known", "/w/known/*", "/Case/Path", "/slash/"] {
        app.get(path, show);
    }
    for path in ["/f/:name.:ext", "/at/:hour(^\\d{2})h:minute(^\\d{2})m", "/ñandú/:x", "/opt/:maybe?", "/a%2Fb"] {
        app.get(path, show);
    }
    app.route(Route {
        method: ["PUT", "DELETE", "OPTIONS"].map(String::from).into(),
        url: "/many/:id".into(),
        handler: Some(handler(show)),
        ..Default::default()
    });
    app.post("/echo", echo).put("/echo", echo).patch("/echo", echo).delete("/echo", echo).options("/echo", echo);
    app.post_with("/small", RouteOptions::body_limit(5), echo);
    app.get("/echo-get", echo);
    app.add_content_type_parser_with("application/x-sum", ParserOptions::buffer(), |_, body| async move {
        let RawBody::Buffer(b) = body else { return Err(Error::new("no buffer")) };
        Ok(json!({ "bytes": b.len() }))
    });
    app.add_content_type_parser_with("application/x-tiny", ParserOptions { body_limit: Some(3), ..ParserOptions::string() }, |_, body| async move {
        let RawBody::Text(t) = body else { return Err(Error::new("no text")) };
        Ok(format!("<{t}>"))
    });
    app.add_content_type_parser_with(rt::re!(r"^image\/.*").clone(), ParserOptions::buffer(), |_, body| async move {
        let RawBody::Buffer(b) = body else { return Err(Error::new("no buffer")) };
        Ok(format!("image {}", b.len()))
    });
    app.add_content_type_parser("application/octet-stream", |_, stream| async move { Ok(stream) });
    app.add_content_type_parser_with("application/x-fails", ParserOptions::string(), |_, _| async move {
        Err::<Body, _>(error("cannot read this", json!({ "statusCode": 406 })))
    });
    app.post("/upload", |request, _| async move {
        let stream = request.body().stream().cloned().ok_or_else(|| Error::new("no stream"))?;
        let mut n = 0;
        let mut chunks = stream.iter();
        while let Some(chunk) = chunks.next().await {
            n += chunk?.len();
        }
        Ok(json!({ "n": n }))
    });
    app.post("/not-read", |_, _| async { Ok("left there") });
    app
}

fn scopes(options: FastifyOptions, say: Say) -> Fastify {
    let app = Fastify::new(options);
    let note = |name: &'static str| {
        let say = say.clone();
        move |request: Request, _: Reply| {
            say(format!("{name} {} {}", request.method(), request.url()));
            async { Ok(()) }
        }
    };
    app.on_request(note("root onRequest"));
    let s = say.clone();
    app.pre_parsing(move |request, _, payload| {
        s("root preParsing".into());
        async move {
            if request.header("x-upper").is_none() {
                return Ok(Some(payload));
            }
            let upper = Transform::new(TransformOptions::new().transform(|_, c, done| done.push(rt::stream::text(&c).to_uppercase())));
            payload.pipe(&*upper);
            Ok(Some(upper.as_readable().clone()))
        }
    });
    let s = say.clone();
    app.pre_validation(move |request, _| {
        s(format!("root preValidation {}", if request.body().is_undefined() { "undefined" } else if request.body().text().is_some() { "string" } else { "object" }));
        async { Ok(()) }
    });
    app.pre_handler(note("root preHandler"));
    let s = say.clone();
    app.pre_serialization(move |_, _, payload| {
        s("root preSerialization".into());
        async move { Ok(payload.to_value().filter(Value::is_array).map(|v| json!({ "wrapped": v }))) }
    });
    let s = say.clone();
    app.on_send(move |_, reply, payload| {
        let kind = match payload {
            Payload::Undefined => "undefined",
            Payload::Null => "null",
            Payload::Text(_) => "string",
            _ => "object",
        };
        s(format!("root onSend {kind}"));
        reply.header("x-root", "1");
        async { Ok(()) }
    });
    let s = say.clone();
    app.on_response(move |_, reply| {
        s(format!("root onResponse {}", reply.status_code()));
        async { Ok(()) }
    });
    let s = say.clone();
    app.on_error(move |_, _, error| {
        s(format!("root onError {}", error.message()));
        async { Ok(()) }
    });
    app.get("/plain", |_, _| async { Ok("plain") });
    app.post("/plain", |request, _| async move { Ok(request.body_value()) });
    let s = say.clone();
    let mut own = RouteOptions::default()
        .on_request(note("own onRequest 1"))
        .on_request(note("own onRequest 2"))
        .pre_handler(move |_, reply| {
            s("own preHandler".into());
            reply.header("x-own", "1");
            async { Ok(()) }
        })
        .error_handler(|error, _, reply| async move { reply.code(400).send(json!({ "own": error.message() })) });
    own.hooks.on_send.push(Rc::new(|_, _, payload| Box::pin(async move { Ok(Some(format!("[{}]", payload.text().unwrap_or("[object Object]")).into())) })));
    let s = say.clone();
    own.hooks.on_response.push(handler(move |_, _| {
        s("own onResponse".into());
        async { Ok(()) }
    }));
    app.get_with("/own", own, |request, _| async move { if request.query().has("fail") { Err(Error::new("own failure")) } else { Ok("own") } });

    let (a_notes, b_notes, s) = (note("a onRequest"), note("b onRequest"), say.clone());
    app.register_with(RegisterOptions::prefix("/a"), move |scope| async move {
        scope.on_request(a_notes);
        scope.pre_handler(|request, reply| async move {
            if request.query().has("early") {
                return reply.code(202).send(json!({ "early": true }));
            }
            if request.query().has("fail") {
                return Err(error("in the hook", json!({ "statusCode": 403 })));
            }
            Ok(Payload::Undefined)
        });
        let say = s.clone();
        scope.set_error_handler(move |error, _, reply| {
            say(format!("a errorHandler {}", error.message()));
            let status = error.prop("statusCode").and_then(Value::as_i64).unwrap_or(500);
            async move { reply.code(status).send(json!({ "a": error.message() })) }
        });
        let (first, then) = (s.clone(), s.clone());
        let options = RouteOptions::default().pre_handler(move |_, _| {
            first("a 404 preHandler".into());
            async { Ok(()) }
        });
        scope.set_not_found_handler_with(options, move |request, reply| {
            then("a 404".into());
            async move { reply.code(404).send(json!({ "a": "none", "url": request.url(), "is404": request.is_404() })) }
        });
        scope.add_content_type_parser_with("application/x-a", ParserOptions::string(), |_, body| async move {
            let RawBody::Text(t) = body else { return Err(Error::new("no text")) };
            Ok(json!({ "a": t }))
        });
        scope.get("/", |_, _| async { Ok("a root") });
        scope.get("/x", |_, _| async { Ok(json!(["x"])) });
        scope.get("/boom", |_, _| async { Err::<(), _>(Error::new("boom")) });
        scope.get("/missing", |_, reply| async move { reply.call_not_found() });
        scope.post("/body", |request, _| async move { Ok(request.body_value()) });
        scope.register_with(RegisterOptions::prefix("/b"), move |inner| async move {
            inner.on_request(b_notes);
            inner.set_error_handler(move |error, _, reply| {
                s(format!("b errorHandler {}", error.message()));
                async move {
                    match error.message() {
                        "up" => Err(Error::new("to the parent")),
                        "send" => reply.send(Error::new("sent up")),
                        m => Ok(json!({ "b": m }).into()),
                    }
                }
            });
            inner.get("/y", |_, _| async { Ok(json!({ "y": 1 })) });
            inner.get("/up", |_, _| async { Err::<(), _>(Error::new("up")) });
            inner.get("/send", |_, _| async { Err::<(), _>(Error::new("send")) });
            inner.get("/here", |_, reply| async move {
                reply.code(410);
                Err::<(), _>(Error::new("here"))
            });
            Ok(())
        });
        Ok(())
    });
    let s = say.clone();
    app.register_with(RegisterOptions::prefix("c"), move |scope| async move {
        let slash = RouteOptions { prefix_trailing_slash: PrefixTrailingSlash::Slash, ..Default::default() };
        scope.get_with("/", slash, |_, _| async { Ok("c with a slash") });
        scope.get("/late", |_, _| async { Ok("late") });
        scope.on_request(move |_, reply| {
            s("c onRequest".into());
            async move { reply.code(401).send("no") }
        });
        Ok(())
    });
    app.post("/typed", |request, _| async move { Ok(request.body_value()) });
    app.on_send(|request, _, _| async move {
        let q = request.query();
        if q.has("breaks") {
            return Err(Error::new("onSend broke"));
        }
        Ok(if q.has("swap") { Some(Payload::from("swapped")) } else { q.has("drop").then_some(Payload::Null) })
    });
    app
}

#[derive(Deserialize)]
struct Wire {
    send: String,
    got: String,
    said: Vec<String>,
    log: Vec<String>,
}
#[derive(Deserialize)]
struct Injected {
    options: InjectedOptions,
    status: i64,
    message: String,
    headers: Vec<(String, Value)>,
    body: String,
    said: Vec<String>,
}
#[derive(Deserialize)]
struct InjectedOptions {
    method: String,
    url: String,
    headers: indexmap::IndexMap<String, String>,
    payload: Option<String>,
}
#[derive(Deserialize)]
struct Entry {
    wire: Vec<Wire>,
    inject: Vec<Injected>,
}
fn golden() -> indexmap::IndexMap<String, Entry> {
    serde_json::from_str(include_str!("../tests/golden/http.json")).unwrap()
}

pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}
/// Sends the bytes of `text`, and answers everything until the server closes.
pub(crate) async fn exchange(port: u16, text: &str) -> String {
    let socket = connect(ConnectOptions { port, host: Some("127.0.0.1".into()), ..Default::default() });
    let got: Rc<RefCell<Vec<u8>>> = Rc::default();
    let kept = got.clone();
    socket.on_data(move |c| kept.borrow_mut().extend_from_slice(c));
    socket.on_error(|_| {});
    let closed = rt::Deferred::new();
    let close = closed.clone();
    socket.once_close(move || {
        close.resolve(());
    });
    socket.write(text.chars().map(|c| c as u8).collect::<Vec<u8>>());
    closed.promise().await;
    let got = latin1(&got.borrow());
    rt::re!(r"\r\nDate: [^\r]*", "g").replace(&got, "\r\nDate: now")
}
/// A line without what changes from run to run. The order of an error's own properties is not kept.
fn clean(line: &str) -> Value {
    let mut o: serde_json::Map<String, Value> = serde_json::from_str(line).unwrap();
    for key in ["time", "pid", "hostname"] {
        o.shift_remove(key);
    }
    if let Some(t) = o.get_mut("responseTime") {
        *t = 0.into();
    }
    if let Some(req) = o.get_mut("req") {
        req["remotePort"] = 0.into();
    }
    Value::Object(o)
}

async fn run(name: &str, build: fn(FastifyOptions, Say) -> Fastify) {
    let entry = golden().shift_remove(name).unwrap();
    let (said, lines): (Log, Log) = Default::default();
    let (sink, written) = (said.clone(), lines.clone());
    let logger = LoggerOptions { level: Level::Trace, stream: Some(Rc::new(move |l| written.borrow_mut().push(l.into()))), ..Default::default() };
    let trust_proxy = if name.ends_with("proxy") { "127.0.0.1".into() } else { TrustProxy::None };
    let app = build(FastifyOptions { logger: Some(logger), trust_proxy, ..Default::default() }, Rc::new(move |s| sink.borrow_mut().push(s)));
    let address = app.listen((0, "127.0.0.1")).await.unwrap();
    let port = app.server().port();
    assert_eq!(address, format!("http://127.0.0.1:{port}"));
    lines.take();
    let mut failures = vec![];
    for w in entry.wire {
        let got = exchange(port, &w.send).await;
        rt::time::sleep(1).await;
        let log: Vec<Value> = lines.take().iter().map(|l| clean(l)).collect();
        let want: Vec<Value> = w.log.iter().map(|l| clean(l)).collect();
        let said = said.take();
        let line = w.send.lines().next().unwrap_or_default().to_string();
        if got != w.got {
            failures.push(format!("{line}: {:?}\n  want {:?}\n  got  {:?}", w.send.chars().take(200).collect::<String>(), w.got, got));
        }
        if said != w.said {
            failures.push(format!("{line} ran\n  want {:?}\n  got  {:?}", w.said, said));
        }
        // A method no router knows: Node's request is logged, not fastify's, and the router's tree with it.
        let known = !line.starts_with("QUERY");
        if known && (log != want || want.iter().zip(&log).any(|(a, b)| a.as_object().unwrap().keys().ne(b.as_object().unwrap().keys()))) {
            failures.push(format!("{line} logged\n  want {}\n  got  {}", json!(want), json!(log)));
        }
    }
    for i in entry.inject {
        let mut options = Inject::new(&i.options.method, &i.options.url);
        for (k, v) in &i.options.headers {
            options = options.header(k, v.as_str());
        }
        options.payload = i.options.payload.clone().map_or(InjectPayload::None, Into::into);
        let line = format!("inject {} {} {:?}", i.options.method, i.options.url, i.options.payload);
        let r = app.inject(options).await.unwrap();
        rt::time::sleep(1).await;
        let headers: Vec<(String, Value)> = r
            .headers
            .iter()
            .map(|(k, v)| {
                let v = if k == "date" { "now".into() } else if v.values().count() > 1 { json!(v.values().collect::<Vec<_>>()) } else { v.to_string().into() };
                (k.to_string(), v)
            })
            .collect();
        let got = (r.status_code, r.status_message.clone(), headers, latin1(&r.raw_payload), said.take());
        let want = (i.status, i.message, i.headers, i.body, i.said);
        if got != want {
            failures.push(format!("{line}\n  want {want:?}\n  got  {got:?}"));
        }
    }
    app.close().await.unwrap();
    assert!(failures.is_empty(), "{} differ:\n{}", failures.len(), failures.join("\n"));
}

#[rt::test]
async fn every_kind_of_answer() {
    run("replies", replies).await;
}
#[rt::test]
async fn paths_and_bodies() {
    run("requests", requests).await;
}
#[rt::test]
async fn a_trusted_proxy() {
    run("requests behind a proxy", requests).await;
}
#[rt::test]
async fn hooks_scopes_and_error_handlers() {
    run("scopes", scopes).await;
}
/// The lines of a logger, whole.
#[rt::test]
async fn log_lines() {
    let lines: Log = Default::default();
    let written = lines.clone();
    let log = Logger::new(LoggerOptions { stream: Some(Rc::new(move |l| written.borrow_mut().push(l.into()))), ..Default::default() });
    log.debug("not seen");
    log.child(json!({ "module": "m" })).warn_with(json!({ "n": 1 }), "text \"quoted\"\n");
    let line = lines.take().join("|");
    let host = json::quote(&rt::os::hostname());
    let want = format!(r#"^\{{"level":40,"time":\d+,"pid":{},"hostname":{host},"module":"m","n":1,"msg":"text \\"quoted\\"\\n"\}}\n$"#, rt::process::pid());
    assert!(rt::Regex::new(&want, "").unwrap().test(&line), "{line}");
    spawn(async {}).detach();
}
