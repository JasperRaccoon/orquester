//! `app.inject`: a request that no socket carries (`light-my-request` 5).
use crate::Fastify;
use crate::errors::fst_err_reopened_close_server;
use bytes::{Bytes, BytesMut};
use rt::http::{HeaderValue, HttpHeaders, IncomingInit, IncomingMessage, ServerResponse, Socket};
use rt::stream::{Readable, ReadableOptions};
use rt::url::{Url, UrlSearchParams};
use rt::{Deferred, Error, Promise, Result, json, next_tick, promise, spawn, uri};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

/// `inject`'s `payload`.
#[derive(Clone, Debug, Default)]
pub enum InjectPayload {
    /// No body. An empty text, `null`, `false` and `0` are none either.
    #[default]
    None,
    Text(String),
    Buffer(Bytes),
    /// Sent as JSON; `content-type: application/json` unless the headers say something else.
    Json(Value),
    /// Read to its end before the request starts.
    Stream(Readable),
}
impl From<&str> for InjectPayload {
    fn from(s: &str) -> Self {
        s.to_string().into()
    }
}
impl From<String> for InjectPayload {
    fn from(s: String) -> Self {
        if s.is_empty() { Self::None } else { Self::Text(s) }
    }
}
impl From<Bytes> for InjectPayload {
    fn from(b: Bytes) -> Self {
        Self::Buffer(b)
    }
}
impl From<Vec<u8>> for InjectPayload {
    fn from(b: Vec<u8>) -> Self {
        Self::Buffer(b.into())
    }
}
impl From<Readable> for InjectPayload {
    fn from(s: Readable) -> Self {
        Self::Stream(s)
    }
}
impl From<Value> for InjectPayload {
    fn from(v: Value) -> Self {
        match v {
            Value::String(s) => s.into(),
            Value::Null | Value::Bool(false) => Self::None,
            Value::Number(n) if n.as_f64() == Some(0.0) => Self::None,
            v => Self::Json(v),
        }
    }
}

/// `inject`'s options: `Inject::post("/x").header("authorization", "Bearer t").payload(json!({ … }))`. A path as text is a GET.
#[derive(Clone, Debug, Default)]
pub struct Inject {
    /// Any case; `GET` when empty.
    pub method: String,
    /// A path with its query, or a whole url.
    pub url: String,
    /// Added to the url's query: a name replaces it there, given twice it is a list.
    pub query: Vec<(String, String)>,
    pub headers: HttpHeaders,
    pub payload: InjectPayload,
    pub cookies: Vec<(String, String)>,
    /// `127.0.0.1` when `None`.
    pub remote_address: Option<String>,
    /// The `host` header, unless the headers have one; the url's when `None`.
    pub authority: Option<String>,
}
macro_rules! methods {
    ($($name:ident $method:literal)*) => {$(
        #[doc = concat!("`{ method: \"", $method, "\", url }`.")]
        pub fn $name(url: impl Into<String>) -> Self {
            Self::new($method, url)
        }
    )*};
}
impl Inject {
    /// `{ method, url }`.
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self { method: method.into(), url: url.into(), ..Default::default() }
    }
    methods! { get "GET" post "POST" put "PUT" patch "PATCH" delete "DELETE" head "HEAD" options "OPTIONS" }
    /// `{ …, headers: { …, [name]: value } }`.
    pub fn header(mut self, name: &str, value: impl Into<HeaderValue>) -> Self {
        self.headers.set(name.to_lowercase(), value);
        self
    }
    /// `{ …, headers }`, next to those it has.
    pub fn headers(self, headers: impl Into<HttpHeaders>) -> Self {
        headers.into().0.into_iter().fold(self, |r, (k, v)| r.header(&k, v))
    }
    /// `{ …, query: { …, [name]: value } }`.
    pub fn query(mut self, name: &str, value: impl std::fmt::Display) -> Self {
        self.query.push((name.into(), value.to_string()));
        self
    }
    /// `{ …, payload }`: a text, bytes, a stream, or `json!({ … })`.
    pub fn payload(mut self, payload: impl Into<InjectPayload>) -> Self {
        self.payload = payload.into();
        self
    }
    /// `{ …, payload: value }` for any `Serialize`.
    pub fn json<T: Serialize + ?Sized>(self, value: &T) -> Self {
        let value: Value = json::parse(&json::stringify(value)).unwrap_or_default();
        self.payload(value)
    }
    /// `{ …, cookies: { …, [name]: value } }`.
    pub fn cookie(mut self, name: &str, value: &str) -> Self {
        self.cookies.push((name.into(), value.into()));
        self
    }
    /// `{ …, remoteAddress }`.
    pub fn remote_address(mut self, address: &str) -> Self {
        self.remote_address = Some(address.into());
        self
    }
    /// `{ …, authority }`.
    pub fn authority(mut self, host: &str) -> Self {
        self.authority = Some(host.into());
        self
    }
    /// `parseURL(url, query)`.
    fn parse_url(&self) -> Result<Url> {
        let mut url = if self.url.starts_with("//") {
            Url::parse(&format!("http://localhost{}", self.url))?
        } else {
            Url::parse_with_base(&self.url, "http://localhost")?
        };
        if !self.query.is_empty() {
            let mut params: UrlSearchParams = url.search_params();
            let mut seen: Vec<&str> = vec![];
            for (name, value) in &self.query {
                if seen.contains(&name.as_str()) {
                    params.append(name, value);
                } else {
                    params.set(name, value);
                    seen.push(name);
                }
            }
            url.set_search_params(&params);
        }
        Ok(url)
    }
}
impl From<&str> for Inject {
    fn from(url: &str) -> Self {
        Self::get(url)
    }
}
impl From<String> for Inject {
    fn from(url: String) -> Self {
        Self::get(url)
    }
}
impl From<&String> for Inject {
    fn from(url: &String) -> Self {
        Self::get(url.as_str())
    }
}

/// What `inject` answers.
#[derive(Clone, Debug)]
pub struct InjectResponse {
    pub status_code: i64,
    pub status_message: String,
    /// Lower-case names; `date`, `connection` and `transfer-encoding` as they would go out.
    pub headers: HttpHeaders,
    /// The body as text.
    pub payload: String,
    pub raw_payload: Bytes,
    chunks: Rc<Vec<Bytes>>,
    raw: (IncomingMessage, ServerResponse),
}
impl InjectResponse {
    /// `response.body`: the same as `payload`.
    pub fn body(&self) -> &str {
        &self.payload
    }
    /// `response.json()`.
    pub fn json(&self) -> Result<Value> {
        json::parse(&self.payload)
    }
    /// `response.json<T>()`: fails when it is not one.
    pub fn json_as<T: DeserializeOwned>(&self) -> Result<T> {
        json::parse_as(&self.payload)
    }
    /// `response.headers[name]` when it is one value.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }
    /// `response.stream()`: the body in the chunks it was written in.
    pub fn stream(&self) -> Readable {
        Readable::from_chunks((*self.chunks).clone())
    }
    /// `response.raw.req`.
    pub fn raw_request(&self) -> &IncomingMessage {
        &self.raw.0
    }
    /// `response.raw.res`.
    pub fn raw_response(&self) -> &ServerResponse {
        &self.raw.1
    }
}

type Start = Rc<Cell<Option<Box<dyn FnOnce()>>>>;
/// A request on its way: it starts when awaited, or once the current synchronous work ends. Clones are the same one.
#[derive(Clone)]
pub struct Injection {
    start: Start,
    done: Promise<Result<InjectResponse>>,
}
impl Injection {
    /// The answer, once it is there.
    pub fn peek(&self) -> Option<Result<InjectResponse>> {
        self.done.peek()
    }
    /// Starts it, and lets it go on by itself: `void app.inject(…)`.
    pub fn detach(self) {}
}
impl Future for Injection {
    type Output = Result<InjectResponse>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(start) = self.start.take() {
            start();
        }
        Pin::new(&mut self.done).poll(cx)
    }
}

impl Fastify {
    /// `app.inject(options)`: loads the app if it is not ready, and answers what a client would get.
    pub fn inject(&self, options: impl Into<Inject>) -> Injection {
        let (app, options) = (self.clone(), options.into());
        if self.started() && self.shared().closing.get() {
            return Injection { start: Rc::default(), done: Promise::resolved(Err(fst_err_reopened_close_server())) };
        }
        let was_started = self.started();
        let dispatch = move |req: &IncomingMessage, res: &ServerResponse| {
            if was_started {
                return app.routing(req, res);
            }
            let (app, req, res) = (app.clone(), req.clone(), res.clone());
            spawn(async move {
                match app.ready().await {
                    Ok(()) => app.routing(&req, &res),
                    Err(e) => res.destroy_with(e),
                }
            })
            .detach();
        };
        inject(dispatch, options)
    }
}

/// `inject(listener, options)`: over any request listener.
pub fn inject(dispatch: impl Fn(&IncomingMessage, &ServerResponse) + 'static, options: impl Into<Inject>) -> Injection {
    let (options, done) = (options.into(), Deferred::new());
    let answer = done.clone();
    let start: Start = Rc::new(Cell::new(Some(Box::new(move || {
        spawn(async move {
            if let Err(e) = run(dispatch, options, &answer).await {
                answer.resolve(Err(e));
            }
        })
        .detach();
    }))));
    let later = start.clone();
    next_tick(move || {
        if let Some(start) = later.take() {
            start();
        }
    });
    Injection { start, done: done.promise() }
}

/// `new Request(options)`'s headers and body.
async fn prepare(options: &Inject, url: &Url) -> Result<(HttpHeaders, Option<Bytes>)> {
    let mut headers = HttpHeaders::new();
    for (name, value) in options.headers.iter() {
        // `"" + value`.
        headers.set(name.to_lowercase(), value.values().collect::<Vec<_>>().join(","));
    }
    if !headers.has("user-agent") {
        headers.set("user-agent", "lightMyRequest");
    }
    if headers.get("host").is_none_or(str::is_empty) {
        let port = if url.protocol() == "https:" { "443" } else { "80" };
        let own = if url.port().is_empty() { format!("{}:{port}", url.hostname()) } else { url.host().to_string() };
        headers.set("host", options.authority.clone().unwrap_or(own));
    }
    if !options.cookies.is_empty() {
        let mut all: Vec<String> = headers.get("cookie").filter(|c| !c.is_empty()).map(str::to_string).into_iter().collect();
        for (name, value) in &options.cookies {
            all.push(format!("{name}={}", uri::encode_uri_component(value)));
        }
        headers.set("cookie", all.join("; "));
    }
    let (body, is_stream) = match options.payload.clone() {
        InjectPayload::None => return Ok((headers, None)),
        InjectPayload::Text(t) => (t.into(), false),
        InjectPayload::Buffer(b) => (b, false),
        InjectPayload::Json(v) => {
            if !headers.has("content-type") {
                headers.set("content-type", "application/json");
            }
            (json::stringify(&v).into(), false)
        }
        InjectPayload::Stream(s) => {
            let chunks: Rc<RefCell<BytesMut>> = Rc::default();
            let kept = chunks.clone();
            s.on_data(move |c| kept.borrow_mut().extend_from_slice(c));
            let ended = Deferred::new();
            let end = ended.clone();
            s.on_end(move || {
                end.resolve(());
            });
            s.resume();
            ended.promise().await;
            (chunks.take().freeze(), true)
        }
    };
    let own = headers.get("content-length");
    if own.is_none() || is_stream && own == Some("") {
        headers.set("content-length", body.len().to_string());
    }
    Ok((headers, Some(body)))
}

async fn run(dispatch: impl Fn(&IncomingMessage, &ServerResponse) + 'static, options: Inject, answer: &Deferred<Result<InjectResponse>>) -> Result<()> {
    let url = options.parse_url()?;
    let (headers, body) = prepare(&options, &url).await?;
    let read = Rc::new(Cell::new(false));
    let (is_read, body) = (read.clone(), RefCell::new(body));
    let mut stream = ReadableOptions::new().read(move |this, _| {
        let (this, first, body) = (this.clone(), !is_read.replace(true), body.take());
        spawn(async move {
            // `setImmediate`: whoever asked goes on first.
            promise::tick().await;
            if let Some(body) = body.filter(|_| first) {
                this.push(body);
            }
            this.push_eof();
        })
        .detach();
    });
    stream.no_auto_destroy = true;
    let method = if options.method.is_empty() { "GET".into() } else { options.method.to_uppercase() };
    let socket = Socket::mock(options.remote_address.as_deref().unwrap_or("127.0.0.1"));
    let init = IncomingInit { method, url: format!("{}{}", url.pathname(), url.search()), headers, http_version: (1, 1), socket: Some(socket) };
    let req = IncomingMessage::from_readable(Readable::new(stream), init);

    let chunks: Rc<RefCell<Vec<Bytes>>> = Rc::default();
    let kept = chunks.clone();
    let res = ServerResponse::in_memory(&req, move |c| kept.borrow_mut().push(c.clone()));
    // Destroyed while its body was not read yet: nobody will answer. Later it means nothing.
    let (gone, unread) = (res.clone(), read);
    req.on_error(move |e| gone.destroy_with(e.clone()));
    let gone = res.clone();
    req.once_close(move || {
        if !unread.get() {
            gone.destroy();
        }
    });

    let called = Rc::new(Cell::new(false));
    let (raw, finished, first) = ((req.clone(), res.clone()), answer.clone(), called.clone());
    res.once_finish(move || {
        let response = collect(raw.clone(), chunks.take());
        if !first.replace(true) {
            answer_later(&finished, Ok(response));
        }
    });
    let (failed, first) = (answer.clone(), called.clone());
    res.once_error(move |e| {
        if !first.replace(true) {
            answer_later(&failed, Err(e.clone()));
        }
    });
    let failed = answer.clone();
    res.once_close(move || {
        if !called.replace(true) {
            answer_later(&failed, Err(Error::new("response destroyed before completion")));
        }
    });
    dispatch(&req, &res);
    Ok(())
}

/// `process.nextTick(() => onEnd(…))`: what the handler set going, and needs no socket, file or timer, ends before whoever asked goes on.
fn answer_later(answer: &Deferred<Result<InjectResponse>>, response: Result<InjectResponse>) {
    let answer = answer.clone();
    spawn(async move {
        promise::after_microtasks(24).await;
        answer.resolve(response);
    })
    .detach();
}

/// `generatePayload`.
fn collect(raw: (IncomingMessage, ServerResponse), chunks: Vec<Bytes>) -> InjectResponse {
    let res = &raw.1;
    let mut headers = HttpHeaders::new();
    for (name, value) in res.get_headers().0 {
        headers.set(name.to_lowercase(), value);
    }
    let head = res.head_text().unwrap_or_default();
    for name in ["Date", "Connection", "Transfer-Encoding"] {
        let start = format!("\r\n{name}: ");
        let value = head.split_once(start.as_str()).and_then(|(_, rest)| rest.split_once("\r\n"));
        if let Some((value, _)) = value {
            headers.set(name.to_lowercase(), value);
        }
    }
    let mut body = BytesMut::new();
    chunks.iter().for_each(|c| body.extend_from_slice(c));
    let raw_payload = body.freeze();
    InjectResponse {
        status_code: res.status_code(),
        status_message: res.status_message().unwrap_or_default(),
        headers,
        payload: rt::buffer::to_utf8(&raw_payload),
        raw_payload,
        chunks: Rc::new(chunks),
        raw,
    }
}
