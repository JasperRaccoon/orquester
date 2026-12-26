//! `FastifyReply`: what a handler answers with, and the way of a payload through the hooks to the wire.
use crate::errors::*;
use crate::hooks::{ErrorHandler, run_payload_hooks};
use crate::logger::Fields;
use crate::{Fastify, LogValue, Logger, Payload, Request};
use rt::http::{HeaderValue, HttpHeaders, ServerResponse, status_text};
use rt::stream::{FinishedOptions, Readable, finished, finished_cb};
use rt::{Error, Result, json, next_tick, spawn};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `reply.serializer(fn)`: an object payload as the text to send.
pub type Serializer = Rc<dyn Fn(&Value) -> Result<String>>;

/// `kReplyNextErrorHandler`: who takes the next error.
enum Next {
    /// The route's own handler.
    Unset,
    Handler(Rc<ErrorHandler>),
    /// All of them were asked: the plain JSON answer.
    Exhausted,
    /// Even that failed: written past the hooks.
    Raw,
}
pub(crate) struct Inner {
    raw: ServerResponse,
    request: Request,
    log: Logger,
    headers: RefCell<HttpHeaders>,
    serializer: RefCell<Option<Serializer>>,
    has_status: Cell<bool>,
    is_error: Cell<bool>,
    hijacked: Cell<bool>,
    on_hijack: RefCell<Vec<Rc<dyn Fn()>>>,
    sending: Cell<bool>,
    in_on_error: Cell<bool>,
    next: RefCell<Next>,
    /// What `code` threw: `send` fails with it, as the statement would have.
    thrown: RefCell<Option<Error>>,
    started: Cell<Option<f64>>,
    ended: Cell<Option<f64>>,
}
/// `FastifyReply`; clones are the same reply.
#[derive(Clone)]
pub struct Reply(Rc<Inner>);
impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reply({})", self.status_code())
    }
}

impl Reply {
    pub(crate) fn new(raw: ServerResponse, request: Request, log: Logger) -> Self {
        Self(Rc::new(Inner {
            raw,
            request,
            log,
            headers: RefCell::default(),
            serializer: RefCell::default(),
            has_status: Cell::new(false),
            is_error: Cell::new(false),
            hijacked: Cell::new(false),
            on_hijack: RefCell::default(),
            sending: Cell::new(false),
            in_on_error: Cell::new(false),
            next: RefCell::new(Next::Unset),
            thrown: RefCell::default(),
            started: Cell::new(None),
            ended: Cell::new(None),
        }))
    }
    /// `reply.raw`: Node's own response.
    pub fn raw(&self) -> &ServerResponse {
        &self.0.raw
    }
    /// `reply.request`.
    pub fn request(&self) -> &Request {
        &self.0.request
    }
    /// `reply.log`: the request's logger.
    pub fn log(&self) -> &Logger {
        &self.0.log
    }
    /// `reply.server`.
    pub fn server(&self) -> Fastify {
        self.0.request.server()
    }
    /// `reply.elapsedTime`: milliseconds since the request came; 0 when nobody measures them.
    pub fn elapsed_time(&self) -> f64 {
        self.0.started.get().map_or(0.0, |s| self.0.ended.get().unwrap_or_else(rt::time::monotonic_ms) - s)
    }
    /// `reply.sent`: ended or hijacked. While an `onSend` hook runs or a stream is being sent it is still false.
    pub fn sent(&self) -> bool {
        self.0.hijacked.get() || self.0.raw.writable_ended()
    }
    /// `send` was called, whether or not everything is out.
    pub(crate) fn is_sending(&self) -> bool {
        self.0.sending.get()
    }
    /// `reply.statusCode`.
    pub fn status_code(&self) -> i64 {
        self.0.raw.status_code()
    }
    /// `reply.code(status)`. Outside 100 to 599 JavaScript throws; here the `send` that follows fails.
    pub fn code(&self, status: i64) -> &Self {
        if (100..=599).contains(&status) {
            self.0.raw.set_status_code(status);
            self.0.has_status.set(true);
        } else {
            self.0.thrown.borrow_mut().get_or_insert_with(|| fst_err_bad_status_code(status));
        }
        self
    }
    /// `reply.status(status)`: the same.
    pub fn status(&self, status: i64) -> &Self {
        self.code(status)
    }
    /// `reply.header(name, value)`: replaces, except `set-cookie`, which adds.
    pub fn header(&self, name: &str, value: impl Into<HeaderValue>) -> &Self {
        let (name, value) = (name.to_lowercase(), value.into());
        let mut headers = self.0.headers.borrow_mut();
        let old = headers.value(&name).filter(|v| name == "set-cookie" && v.as_str() != Some("")).cloned();
        let value = match old {
            Some(old) => HeaderValue::Many(old.values().chain(value.values()).map(str::to_string).collect()),
            None => value,
        };
        headers.set(name, value);
        self
    }
    /// `reply.headers(headers)`.
    pub fn headers(&self, headers: impl Into<HttpHeaders>) -> &Self {
        for (name, value) in headers.into().0 {
            self.header(&name, value);
        }
        self
    }
    /// `reply.getHeader(name)`.
    pub fn get_header(&self, name: &str) -> Option<HeaderValue> {
        self.0.headers.borrow().value(&name.to_lowercase()).cloned().or_else(|| self.0.raw.get_header(name))
    }
    /// `reply.getHeaders()`: those of `reply.raw` too.
    pub fn get_headers(&self) -> HttpHeaders {
        let mut all = self.0.raw.get_headers();
        all.0.extend(self.0.headers.borrow().0.clone());
        all
    }
    /// `reply.hasHeader(name)`.
    pub fn has_header(&self, name: &str) -> bool {
        self.get_header(name).is_some()
    }
    /// `reply.removeHeader(name)`.
    pub fn remove_header(&self, name: &str) -> &Self {
        self.0.headers.borrow_mut().remove(&name.to_lowercase());
        self
    }
    /// `reply.type(contentType)`.
    pub fn type_(&self, content_type: &str) -> &Self {
        self.0.headers.borrow_mut().set("content-type", content_type);
        self
    }
    /// `reply.serializer(fn)`: instead of `JSON.stringify`, for this reply.
    pub fn serializer(&self, f: impl Fn(&Value) -> Result<String> + 'static) -> &Self {
        *self.0.serializer.borrow_mut() = Some(Rc::new(f));
        self
    }
    /// `reply.hijack()`: from here on the answer is written through `reply.raw`.
    pub fn hijack(&self) -> &Self {
        self.0.hijacked.set(true);
        let all = self.0.on_hijack.borrow().clone();
        all.iter().for_each(|f| f());
        self
    }
    /// Runs `f` right after each `hijack()`: for code that would replace `reply.hijack` with its own.
    pub fn on_hijack(&self, f: impl Fn() + 'static) {
        self.0.on_hijack.borrow_mut().push(Rc::new(f));
    }
    /// `reply.redirect(url)`: 302, or the status set before.
    pub fn redirect(&self, url: &str) -> Result<Payload> {
        let code = if self.0.has_status.get() { self.status_code() } else { 302 };
        self.redirect_with(url, code)
    }
    /// `reply.redirect(url, status)`.
    pub fn redirect_with(&self, url: &str, status: i64) -> Result<Payload> {
        self.header("location", url).code(status).send(())
    }
    /// `reply.send(payload)`, and `return reply.send(payload)` in one: `Ok(Payload::Reply)`. Fails where JavaScript
    /// throws: a header HTTP does not allow, a head sent already. A reply sent before is only logged.
    pub fn send(&self, payload: impl Into<Payload>) -> Result<Payload> {
        self.0.sending.set(true);
        self.send_now(payload.into()).inspect_err(|_| self.0.sending.set(false))?;
        Ok(Payload::Reply)
    }
    /// `reply.send(value)` for any `Serialize`.
    pub fn send_json<T: serde::Serialize + ?Sized>(&self, value: &T) -> Result<Payload> {
        self.send(Payload::json(value))
    }
    /// `return reply`: waits until the answer is out (at once after `hijack`).
    pub(crate) async fn settled(&self) {
        if !self.sent() {
            let _ = finished(&self.0.raw).await;
        }
    }
    /// `reply.callNotFound()`: the scope's not-found handler answers.
    pub fn call_not_found(&self) -> Result<Payload> {
        let request = &self.0.request;
        let Some(context) = request.context().not_found.borrow().clone() else {
            self.0.log.warn("Trying to send a NotFound error inside a 404 handler. Sending basic 404 response.");
            return self.code(404).send("404 Not Found");
        };
        *request.0.context.borrow_mut() = context;
        let (reply, request) = (self.clone(), request.clone());
        spawn(async move { crate::lifecycle::pre_handler(&request, &reply).await }).detach();
        Ok(Payload::Reply)
    }

    /// `reply[kReplyIsError] = true; reply.send(error)`, where nothing catches what `send` throws.
    pub(crate) fn fail(&self, error: Error) {
        self.0.is_error.set(true);
        report(self.send(error).map(|_| ()));
    }
    /// `wrapThenable`: what a handler returned is sent, unless it answered itself.
    pub(crate) async fn conclude(&self, result: Result<Payload>) {
        let payload = match result {
            Ok(Payload::Reply) => {
                self.settled().await;
                Payload::Undefined
            }
            Ok(Payload::Pending) => return,
            Ok(p) => p,
            Err(e) => {
                if self.sent() {
                    return self.0.log.error_with(&e, "Promise errored, but reply.sent = true was set");
                }
                return self.send_error(e);
            }
        };
        if self.0.hijacked.get() {
            return;
        }
        let answered = self.sent() || self.is_sending() || self.0.raw.headers_sent() || self.0.request.raw().aborted();
        if matches!(payload, Payload::Undefined) && answered {
            return;
        }
        if self.sent() {
            // A promise settles after the `finish` of what is out already.
            rt::promise::tick().await;
        }
        if let Err(e) = self.send(payload) {
            self.send_error(e);
        }
    }
    fn send_error(&self, error: Error) {
        self.0.is_error.set(true);
        if let Err(e) = self.send(error) {
            report(self.send(e).map(|_| ()));
        }
    }

    fn has_plain_header(&self, name: &str) -> bool {
        self.0.headers.borrow().has(name)
    }
    fn send_now(&self, payload: Payload) -> Result<()> {
        let i = &*self.0;
        if let Some(e) = i.thrown.take() {
            return Err(e);
        }
        if i.in_on_error.get() {
            return Err(fst_err_send_inside_onerr());
        }
        if self.sent() {
            let e = fst_err_rep_already_sent(i.request.url(), i.request.method());
            i.log.warn_with(&e, None);
            return Ok(());
        }
        i.is_error.set(false);
        let payload = match payload {
            Payload::Error(e) => return self.on_error_hook(e, true),
            Payload::Undefined | Payload::Reply | Payload::Pending => return self.on_send_hook(Payload::Undefined),
            Payload::Stream(_) => return self.on_send_hook(payload),
            p => p,
        };
        let content_type = self.get_header("content-type").map(|v| v.to_string());
        let set = |kind: &str| {
            i.headers.borrow_mut().set("content-type", kind);
        };
        if let Payload::Buffer(_) = payload {
            if content_type.is_none() {
                set("application/octet-stream");
            }
            return self.on_send_hook(payload);
        }
        if let (Payload::Text(_), None) = (&payload, &content_type) {
            set("text/plain; charset=utf-8");
            return self.on_send_hook(payload);
        }
        let own = i.serializer.borrow().clone();
        if let Some(serialize) = own {
            return match &payload {
                Payload::Text(t) => self.on_send_hook(Payload::Text(serialize(&Value::from(t.as_str()))?)),
                _ => self.pre_serialization_hook(payload),
            };
        }
        match content_type.as_deref() {
            None => set("application/json; charset=utf-8"),
            Some(kind) if !kind.contains("json") => return self.on_send_hook(payload),
            Some(kind) if !kind.contains("charset") => {
                let kind = rt::str16::trim(kind);
                set(&format!("{kind}{} charset=utf-8", if kind.ends_with(';') { "" } else { ";" }));
            }
            Some(_) => {}
        }
        if let Payload::Text(_) = payload { self.on_send_hook(payload) } else { self.pre_serialization_hook(payload) }
    }
    /// Runs the rest of a `send` that hooks may delay: its error is returned when none did.
    fn later(fut: impl Future<Output = Result<()>> + 'static) -> Result<()> {
        let done = spawn(fut);
        match done.peek() {
            Some(r) => r,
            None => {
                spawn(async move { report(done.await) }).detach();
                Ok(())
            }
        }
    }
    fn pre_serialization_hook(&self, payload: Payload) -> Result<()> {
        let hooks = self.0.request.context().hooks();
        if hooks.pre_serialization.is_empty() {
            return self.serialize_and_send(payload);
        }
        let this = self.clone();
        Self::later(async move {
            match run_payload_hooks(&hooks.pre_serialization, &this.0.request, &this, payload).await {
                Ok(p) => this.serialize_and_send(p),
                Err(e) => this.on_error_hook(e, false),
            }
        })
    }
    fn serialize_and_send(&self, payload: Payload) -> Result<()> {
        match self.serialize(payload) {
            Ok(p) => self.on_send_hook(p),
            Err(e) => self.on_error_hook(e, false),
        }
    }
    /// `reply.serialize(payload)`.
    fn serialize(&self, payload: Payload) -> Result<Payload> {
        let own = self.0.serializer.borrow().clone();
        let app = self.server().reply_serializer();
        Ok(Payload::Text(match (own, app, payload) {
            (Some(f), _, p) => f(&p.to_value().unwrap_or_default())?,
            (None, Some(f), p) => f(&p.to_value().unwrap_or_default(), self.status_code())?,
            (None, None, Payload::Serialized(t)) => t,
            (None, None, Payload::Json(v)) => json::stringify(&v),
            (None, None, Payload::Null) => "null".into(),
            (None, None, Payload::Text(t)) => json::quote(&t),
            // A hook made something else of it.
            (None, None, p) => return Ok(p),
        }))
    }
    fn on_send_hook(&self, payload: Payload) -> Result<()> {
        let hooks = self.0.request.context().hooks();
        if hooks.on_send.is_empty() {
            return self.on_send_end(payload);
        }
        let this = self.clone();
        Self::later(async move {
            match run_payload_hooks(&hooks.on_send, &this.0.request, &this, payload).await {
                Ok(p) => this.on_send_end(p),
                Err(e) => this.on_error_hook(e, false),
            }
        })
    }
    fn write_head(&self, status: i64) -> Result<()> {
        let i = &*self.0;
        let headers = i.headers.borrow().clone();
        i.raw.write_head(status, headers).map(|_| ()).inspect_err(|e| {
            if e.code() == Some("ERR_HTTP_HEADERS_SENT") {
                let (url, method) = (i.request.url(), i.request.method());
                i.log.warn(&format!("Reply was already sent, did you forget to \"return reply\" in the \"{url}\" ({method}) route?"));
            }
        })
    }
    fn on_send_end(&self, payload: Payload) -> Result<()> {
        let i = &*self.0;
        let status = i.raw.status_code();
        let is_head = i.request.method() == "HEAD";
        if matches!(payload, Payload::Undefined | Payload::Null | Payload::Reply | Payload::Pending) {
            if status >= 200 && status != 204 && status != 304 && !is_head {
                i.headers.borrow_mut().set("content-length", "0");
            }
            self.write_head(status)?;
            i.raw.end();
            return Ok(());
        }
        if (100..200).contains(&status) || status == 204 {
            self.remove_header("content-type").remove_header("content-length");
            self.write_head(status)?;
            i.raw.end();
            if let Payload::Stream(s) = payload {
                s.on_error(|_| {});
                s.resume();
            }
            return Ok(());
        }
        let body = match payload {
            Payload::Stream(s) => return self.send_stream(s),
            Payload::Text(t) => t.into(),
            Payload::Buffer(b) => b,
            Payload::Error(e) => return Err(e),
            p => return Err(fst_err_rep_invalid_payload_type(p.type_of())),
        };
        let length = i.headers.borrow().value("content-length").map(ToString::to_string).filter(|l| !l.is_empty());
        if length.is_none_or(|l| !is_head && rt::num::number(&l) != body.len() as f64) {
            i.headers.borrow_mut().set("content-length", body.len());
        }
        self.write_head(status)?;
        i.raw.write(body);
        i.raw.end();
        Ok(())
    }
    fn log_stream_error(&self, error: &Error) {
        let log = &self.0.log;
        if error.code() == Some("ERR_STREAM_PREMATURE_CLOSE") {
            if !self.server().request_logging_disabled() {
                log.info_with(Fields::new().set("res", LogValue::Reply(self.clone())), "stream closed prematurely");
            }
        } else {
            log.warn_with(error, "response terminated with an error with headers already sent");
        }
    }
    fn send_stream(&self, stream: Readable) -> Result<()> {
        let raw = &self.0.raw;
        let open = Rc::new(Cell::new(true));
        let logged = Rc::new(Cell::new(false));
        let options = FinishedOptions { readable: Some(true), writable: Some(false), ..Default::default() };
        let (this, source_open, once) = (self.clone(), open.clone(), logged.clone());
        finished_cb(&stream, options, move |r| {
            source_open.set(false);
            let Err(e) = r else { return };
            if this.0.raw.headers_sent() || this.0.request.raw().aborted() {
                if !once.replace(true) {
                    this.log_stream_error(&e);
                }
                this.0.raw.destroy();
            } else {
                report(this.on_error_hook(e, false));
            }
        });
        let (this, source) = (self.clone(), stream.downgrade());
        finished_cb(raw, FinishedOptions::default(), move |r| {
            if !open.get() {
                return;
            }
            if let Err(e) = r
                && this.0.raw.headers_sent()
                && !logged.replace(true)
            {
                this.log_stream_error(&e);
            }
            if let Some(s) = source.upgrade() {
                s.destroy();
            }
        });
        if raw.headers_sent() {
            self.0.log.warn("response will send, but you shouldn't use res.writeHead in stream mode");
        } else {
            let headers = self.0.headers.borrow().clone();
            for (name, value) in headers.0 {
                raw.set_header(&name, value)?;
            }
        }
        stream.pipe(raw);
        Ok(())
    }

    /// `onErrorHook(reply, error, cb)`; `through_hooks` is the `onSendHook` callback.
    fn on_error_hook(&self, error: Error, through_hooks: bool) -> Result<()> {
        let hooks = self.0.request.context().hooks();
        if hooks.on_error.is_empty() || matches!(&*self.0.next.borrow(), Next::Handler(_) | Next::Exhausted) {
            return self.handle_error(error, through_hooks);
        }
        self.0.in_on_error.set(true);
        let this = self.clone();
        Self::later(async move {
            for hook in &hooks.on_error {
                if hook(this.0.request.clone(), this.clone(), error.clone()).await.is_err() {
                    break;
                }
            }
            this.handle_error(error, through_hooks)
        })
    }
    fn handle_error(&self, error: Error, through_hooks: bool) -> Result<()> {
        let i = &*self.0;
        i.in_on_error.set(false);
        let next = std::mem::replace(&mut *i.next.borrow_mut(), Next::Raw);
        let handler = match next {
            Next::Unset => i.request.context().error_handler(),
            Next::Handler(h) => h,
            Next::Raw => return self.write_error(&error),
            Next::Exhausted => {
                self.remove_header("content-type").remove_header("content-length");
                if !through_hooks {
                    return self.write_error(&error);
                }
                let payload = self.fallback(&error);
                return self.on_send_hook(Payload::Text(payload));
            }
        };
        *i.next.borrow_mut() = handler.parent.clone().map_or(Next::Exhausted, Next::Handler);
        self.remove_header("content-type").remove_header("content-length");
        i.sending.set(false);
        let answer = (handler.func)(error, i.request.clone(), self.clone());
        let this = self.clone();
        spawn(async move {
            let result = answer.await;
            this.conclude(result).await;
        })
        .detach();
        Ok(())
    }
    /// `fallbackErrorHandler`: fastify's own body for an error.
    fn fallback(&self, error: &Error) -> String {
        if !self.has_plain_header("content-type") {
            self.type_("application/json; charset=utf-8");
        }
        let status = self.status_code();
        let mut body = serde_json::Map::new();
        body.insert("statusCode".into(), status.into());
        if let Some(code) = error.code() {
            body.insert("code".into(), code.into());
        }
        if let Some(text) = status_text(status) {
            body.insert("error".into(), text.into());
        }
        body.insert("message".into(), error.message().into());
        let body = json::stringify(&body);
        self.0.headers.borrow_mut().set("content-length", body.len());
        body
    }
    fn write_error(&self, error: &Error) -> Result<()> {
        let i = &*self.0;
        let body = self.fallback(error);
        let status = self.status_code();
        let headers = i.headers.borrow().clone();
        if let Err(e) = i.raw.write_head(status, headers) {
            if !self.server().request_logging_disabled() {
                let fields = Fields::new()
                    .set("req", LogValue::Request(i.request.clone()))
                    .set("res", LogValue::Reply(self.clone()))
                    .set("err", &e);
                i.log.warn_with(fields, e.message());
            }
            i.raw.write_head(status, ())?;
        }
        i.raw.end_with(body);
        Ok(())
    }

    /// `setupResponseListeners`: `onResponse` hooks and the "request completed" line.
    pub(crate) fn listen_for_end(&self) {
        self.0.started.set(Some(rt::time::monotonic_ms()));
        let done = Rc::new(Cell::new(false));
        let raw = &self.0.raw;
        let (this, once) = (self.clone(), done.clone());
        raw.once_finish(move || this.on_end(&once, None));
        let this = self.clone();
        raw.on_error(move |e| this.on_end(&done, Some(e.clone())));
    }
    fn on_end(&self, done: &Cell<bool>, error: Option<Error>) {
        if done.replace(true) {
            return;
        }
        self.0.ended.set(Some(rt::time::monotonic_ms()));
        let this = self.clone();
        spawn(async move {
            let hooks = this.0.request.context().hooks();
            let mut error = error.filter(|_| hooks.on_response.is_empty());
            for hook in &hooks.on_response {
                if let Err(e) = hook(this.0.request.clone(), this.clone()).await {
                    error = Some(e);
                    break;
                }
            }
            if this.server().request_logging_disabled() {
                return;
            }
            let time = LogValue::Json(json::number(this.elapsed_time()));
            let fields = Fields::new().set("res", LogValue::Reply(this.clone()));
            match error {
                Some(e) => this.0.log.error_with(fields.set("err", &e).set("responseTime", time), "request errored"),
                None => this.0.log.info_with(fields.set("responseTime", time), "request completed"),
            }
        })
        .detach();
    }
}

/// An error thrown where nobody catches it.
pub(crate) fn report(result: Result<()>) {
    if let Err(e) = result {
        next_tick(move || rt::tick::uncaught(&e));
    }
}

/// The root error handler: the error's own status and headers, a log line, and fastify's body.
pub(crate) fn default_error_handler(error: &Error, request: &Request, reply: &Reply) -> Result<Payload> {
    let i = &*reply.0;
    // `setErrorHeaders`.
    if let Some(Value::Object(headers)) = error.prop("headers") {
        for (name, value) in headers {
            match value {
                Value::Array(list) => reply.header(name, list.iter().map(json::string).collect::<Vec<_>>()),
                v => reply.header(name, json::string(v)),
            };
        }
    }
    let status = |key: &str| number_prop(error, key).filter(|s| *s >= 400.0);
    let kept = if reply.status_code() >= 400 { reply.status_code() as f64 } else { 500.0 };
    let set = status("status").or_else(|| status("statusCode")).unwrap_or(kept);
    i.raw.set_status_code(set as i64);
    if !i.has_status.get() || reply.status_code() == 200 {
        // `error.statusCode || error.status`: the other order than above.
        let own = number_prop(error, "statusCode").filter(|s| *s != 0.0).or_else(|| number_prop(error, "status"));
        reply.code(own.filter(|s| *s >= 400.0).map_or(500, |s| s as i64));
    }
    if !reply.server().request_logging_disabled() {
        let fields = Fields::new();
        let res = LogValue::Reply(reply.clone());
        if reply.status_code() < 500 {
            i.log.info_with(fields.set("res", res).set("err", error), error.message());
        } else {
            i.log.error_with(fields.set("req", LogValue::Request(request.clone())).set("res", res).set("err", error), error.message());
        }
    }
    reply.send(error.clone())
}
