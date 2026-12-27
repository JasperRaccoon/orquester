//! A request's way: routing, hooks, body, handler (`lib/route.js`, `lib/handleRequest.js`, `lib/fourOhFour.js`).
use crate::content_type::{ParseAs, Parser, RawBody};
use crate::context::Context;
use crate::errors::*;
use crate::find_my_way::Found;
use crate::hooks::{Flow, run_hooks};
use crate::logger::Fields;
use crate::request::Upgrade;
use crate::{Fastify, LogValue, Params, Payload, Query, Reply, Request};
use bytes::{Bytes, BytesMut};
use rt::http::{IncomingMessage, ServerResponse};
use rt::stream::Readable;
use rt::{Deferred, Error, Result, spawn, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `app.routing(req, res)`: finds the route and starts it.
pub(crate) fn dispatch(app: &Fastify, raw: &IncomingMessage, res: &ServerResponse, upgrade: Option<Upgrade>) {
    let (method, url) = (raw.method(), raw.url());
    let found = app.shared().router.borrow().find(&method, &url);
    match found {
        Found::Route { store, params, querystring } => start(app, raw, res, upgrade, store, Params(params), Query::parse(&querystring)),
        Found::BadUrl(path) => bad_url(res, &path),
        Found::NotFound => not_found(app, raw, res, upgrade, &method, &url),
    }
}
/// `onBadUrl`: answered before there is a request to speak of.
fn bad_url(res: &ServerResponse, path: &str) {
    let body = format!(r#"{{"error":"Bad Request","code":"FST_ERR_BAD_URL","message":"'{path}' is not a valid url component","statusCode":400}}"#);
    // `body.length`: units, not bytes.
    let head = [("Content-Type", "application/json".to_string()), ("Content-Length", str16::len(&body).to_string())];
    match res.write_head(400, head) {
        Ok(_) => res.end_with(body),
        Err(e) => res.destroy_with(e),
    }
}
fn not_found(app: &Fastify, raw: &IncomingMessage, res: &ServerResponse, upgrade: Option<Upgrade>, method: &str, url: &str) {
    let shared = app.shared();
    let found = shared.not_found_router.borrow().find(method, url);
    if let Found::Route { store, params, querystring } = found {
        let context = store.borrow().clone();
        return start(app, raw, res, upgrade, context, Params(params), Query::parse(&querystring));
    }
    let Some(context) = app.root_not_found_context() else { return res.destroy() };
    let id = shared.request_id(raw);
    let log = shared.log.child(Fields::new().set("reqId", id.as_str()));
    let request = Request::new(id, Params::default(), raw.clone(), Query::default(), log.clone(), context.clone(), upgrade);
    let reply = Reply::new(res.clone(), request.clone(), log.clone());
    if let Found::BadUrl(_) = found {
        // `_onBadUrlHandler`: the last not-found handler, without its hooks.
        let handler = shared.bad_url_handler.borrow().clone().unwrap_or_else(|| context.handler.clone());
        spawn(async move {
            let result = handler(request, reply.clone()).await;
            reply.conclude(result).await;
        })
        .detach();
        return;
    }
    // A method no router knows (`QUERY`).
    log.info_with(Fields::new().set("req", LogValue::Request(request)), "incoming request");
    log.warn("the default handler for 404 did not catch this, this is likely a fastify bug, please report it");
    crate::reply::report(reply.code(404).send(fst_err_not_found()).map(|_| ()));
}

/// `routeHandler`.
fn start(app: &Fastify, raw: &IncomingMessage, res: &ServerResponse, upgrade: Option<Upgrade>, context: Rc<Context>, params: Params, query: Query) {
    let shared = app.shared();
    let id = shared.request_id(raw);
    let log = shared.log.child_at(Fields::new().set("reqId", id.as_str()), context.log_level);
    let refuse = |status: i64, text: &str, message: &str| {
        let body = format!(r#"{{"error":"{text}","message":"{text}","statusCode":{status}}}"#);
        let head = [("Content-Type", "application/json".to_string()), ("Content-Length", body.len().to_string())];
        match res.write_head(status, head) {
            Ok(_) => res.end_with(body),
            Err(e) => res.destroy_with(e),
        }
        log.info_with(serde_json::json!({ "res": { "statusCode": status } }), message);
    };
    if !matches!(raw.http_version_numbers(), (1, 0 | 1)) {
        return refuse(505, "HTTP Version Not Supported", "request aborted - invalid HTTP version");
    }
    if shared.closing.get() {
        // The connection does not take another request.
        if let Err(e) = res.set_header("Connection", "close") {
            return res.destroy_with(e);
        }
        return refuse(503, "Service Unavailable", "request aborted - refusing to accept new requests as server is closing");
    }
    let request = Request::new(id, params, raw.clone(), query, log.clone(), context.clone(), upgrade);
    let reply = Reply::new(res.clone(), request.clone(), log.clone());
    if !shared.options.disable_request_logging {
        log.info_with(Fields::new().set("req", LogValue::Request(request.clone())), "incoming request");
    }
    let hooks = context.hooks();
    if log.exists() || !hooks.on_response.is_empty() {
        reply.listen_for_end();
    }
    let (rq, rp) = (request.clone(), reply.clone());
    spawn(async move { run(&rq, &rp).await }).detach();
    if !hooks.on_request_abort.is_empty() {
        let (request, hooks) = (request.clone(), hooks.clone());
        raw.once_close(move || {
            if request.raw().aborted() {
                let (request, hooks) = (request.clone(), hooks.clone());
                spawn(async move {
                    for hook in &hooks.on_request_abort {
                        if let Err(e) = hook(request.clone()).await {
                            return request.log().error_with(&e, "onRequestAborted hook failed");
                        }
                    }
                })
                .detach();
            }
        });
    }
    if let (false, Some(socket)) = (hooks.on_timeout.is_empty(), raw.socket()) {
        let answered = reply.clone();
        let sub = socket.on_timeout(move || {
            let (request, reply, hooks) = (request.clone(), reply.clone(), hooks.clone());
            spawn(async move {
                let _ = run_hooks(&hooks.on_timeout, &request, &reply).await;
            })
            .detach();
        });
        answered.raw().once_close(move || sub.off());
    }
}

async fn run(request: &Request, reply: &Reply) {
    let hooks = request.context().hooks();
    match run_hooks(&hooks.on_request, request, reply).await {
        Flow::Continue => {}
        Flow::Stop => return,
        Flow::Failed(e) => return fail_unless_sent(reply, e),
    }
    for hook in &hooks.pre_parsing {
        let result = hook(request.clone(), reply.clone(), request.payload_stream()).await;
        if reply.is_sending() {
            reply.settled().await;
        }
        match result {
            Err(e) => return fail_unless_sent(reply, e),
            Ok(_) if reply.sent() => return,
            Ok(Some(stream)) => *request.0.payload.borrow_mut() = Some(stream),
            Ok(None) => {}
        }
    }
    if !read_body(request, reply).await {
        return;
    }
    // A parser may take long; `callNotFound` does not run these again.
    let hooks = request.context().hooks();
    match run_hooks(&hooks.pre_validation, request, reply).await {
        Flow::Continue => {}
        Flow::Stop => return,
        Flow::Failed(e) => return fail_unless_sent(reply, e),
    }
    pre_handler(request, reply).await;
}
fn fail_unless_sent(reply: &Reply, error: Error) {
    if !reply.sent() {
        reply.fail(error);
    }
}
/// The `preHandler` hooks, then the handler.
pub(crate) async fn pre_handler(request: &Request, reply: &Reply) {
    let context = request.context();
    match run_hooks(&context.hooks().pre_handler, request, reply).await {
        Flow::Continue => {}
        Flow::Stop => return,
        Flow::Failed(e) => return fail_unless_sent(reply, e),
    }
    let result = (context.handler)(request.clone(), reply.clone()).await;
    reply.conclude(result).await;
}

/// Reads and parses the body where the method has one; false when that was already answered.
async fn read_body(request: &Request, reply: &Reply) -> bool {
    let method = request.method();
    let headers = request.headers();
    let content_type = headers.get("content-type");
    let (encoding, length) = (headers.has("transfer-encoding"), headers.get("content-length"));
    let kind = match method.as_str() {
        "POST" | "PUT" | "PATCH" | "TRACE" | "SEARCH" | "PROPFIND" | "PROPPATCH" | "LOCK" | "COPY" | "MOVE" | "MKCOL" | "REPORT" | "MKCALENDAR" => {
            match content_type {
                None if !encoding && matches!(length, None | Some("0")) => return true,
                kind => kind.unwrap_or(""),
            }
        }
        "OPTIONS" | "DELETE" => match content_type {
            Some(kind) if encoding || length.is_some() => kind,
            _ => return true,
        },
        _ => return true,
    };
    let context = request.context();
    let parser = context.parsers.borrow().get(kind);
    let Some(parser) = parser else {
        if request.is_404() {
            return true;
        }
        let kind = if kind.is_empty() { "undefined" } else { kind };
        reply.fail(fst_err_ctp_invalid_media_type(kind));
        return false;
    };
    let body = match parser.parse_as {
        ParseAs::Stream => RawBody::Stream(request.payload_stream()),
        _ => match raw_body(request, reply, &context, &parser, length.map(rt::num::number)).await {
            Some(b) => b,
            None => return false,
        },
    };
    match (parser.run)(request.clone(), body).await {
        Ok(body) => {
            request.set_body(body);
            true
        }
        Err(e) => {
            fail_unless_sent(reply, e);
            false
        }
    }
}

enum Read {
    All(Vec<Bytes>),
    TooLarge,
    Failed(Error),
}
/// `rawBody`: the whole body, within the limit and of the announced length.
async fn raw_body(request: &Request, reply: &Reply, context: &Context, parser: &Parser, length: Option<f64>) -> Option<RawBody> {
    let limit = context.parser_limit.get().unwrap_or(parser.body_limit);
    if length.is_some_and(|l| l > limit as f64) {
        reply.header("connection", "close").fail(fst_err_ctp_body_too_large());
        return None;
    }
    let text = parser.parse_as == ParseAs::String;
    let chunks = match collect(&request.payload_stream(), text, limit).await {
        Read::All(chunks) => chunks,
        Read::TooLarge => {
            reply.fail(fst_err_ctp_body_too_large());
            return None;
        }
        Read::Failed(e) => {
            let status = number_prop(&e, "statusCode").filter(|s| *s >= 400.0);
            let e = if status.is_some() { e } else { with_status(e, 400) };
            reply.code(status.unwrap_or(400.0) as i64).fail(e);
            return None;
        }
    };
    let mut body = BytesMut::new();
    chunks.iter().for_each(|c| body.extend_from_slice(c));
    let body = if text { RawBody::Text(rt::buffer::to_utf8(&body)) } else { RawBody::Buffer(body.freeze()) };
    let received = match &body {
        // What is not UTF-8 was replaced, and has another length now.
        RawBody::Text(t) => t.len(),
        RawBody::Buffer(b) => b.len(),
        RawBody::Stream(_) => 0,
    };
    if length.is_some_and(|l| !l.is_nan() && l != received as f64) {
        reply.header("connection", "close").fail(fst_err_ctp_invalid_content_length());
        return None;
    }
    Some(body)
}
/// Every chunk until the end. The limit counts UTF-16 units when the body is text, bytes otherwise.
async fn collect(stream: &Readable, text: bool, limit: i64) -> Read {
    let done: Deferred<Rc<RefCell<Option<Read>>>> = Deferred::new();
    let subs = Rc::new(RefCell::new(Vec::new()));
    let settle = {
        let (done, subs) = (done.clone(), subs.clone());
        Rc::new(move |read: Read| {
            let all: Vec<rt::events::Subscription> = subs.take();
            all.iter().for_each(|s| s.off());
            done.resolve(Rc::new(RefCell::new(Some(read))));
        })
    };
    let chunks: Rc<RefCell<Vec<Bytes>>> = Rc::default();
    let received = Cell::new(0);
    if text {
        stream.set_encoding_utf8();
    }
    let (kept, end) = (chunks.clone(), settle.clone());
    let on_data = stream.on_data(move |chunk| {
        let units = if text { str16::len(&rt::stream::text(chunk)) } else { chunk.len() };
        received.set(received.get() + units as i64);
        if received.get() > limit {
            return end(Read::TooLarge);
        }
        kept.borrow_mut().push(chunk.clone());
    });
    let end = settle.clone();
    let on_end = stream.on_end(move || end(Read::All(chunks.take())));
    let on_error = stream.on_error(move |e| settle(Read::Failed(e.clone())));
    subs.borrow_mut().extend([on_data, on_end, on_error]);
    stream.resume();
    let read = done.promise().await.take();
    read.unwrap_or(Read::All(vec![]))
}

/// `basic404`: the not-found handler of an app that set none.
pub(crate) fn basic_404(app_logs: bool, request: &Request, reply: &Reply) -> Result<Payload> {
    let message = format!("Route {}:{} not found", request.method(), request.url());
    if app_logs {
        request.log().info(&message);
    }
    reply.code(404).send(serde_json::json!({ "message": message, "error": "Not Found", "statusCode": 404 }))
}
