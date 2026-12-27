//! Port of `@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js`.
use crate::shared::transport::{Callbacks, MessageExtraInfo, RequestInfo, Transport, TransportSendOptions};
use crate::types::*;
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::fetch::{BodyInit, Controller, Headers, ReadableStream, Request, Response, ResponseInit, UnderlyingSource};
use rt::http::{HeaderValue, HeadersInit};
use rt::json::{Value, stringify};
use rt::{Deferred, Error, LocalBoxFuture, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Takes `(event id, message)`.
pub type ReplaySend<'a> = &'a dyn Fn(&str, &JSONRPCMessage);
/// Remembers what went out on a stream, so that a client that lost it can come back for the rest.
#[async_trait(?Send)]
pub trait EventStore {
    /// Keeps a message; gives the id it can be asked for by. The message is `{}` for the event that opens a stream.
    async fn store_event(&self, stream_id: &str, message: &JSONRPCMessage) -> Result<String>;
    /// The stream an event was on, `None` inside when there is no such event. A store without this method (`None`, the
    /// default) is asked by `replay_events_after` alone, and nothing sees to it that a stream has one reader.
    fn get_stream_id_for_event_id(&self, _event_id: &str) -> Option<LocalBoxFuture<'_, Result<Option<String>>>> {
        None
    }
    /// Gives `send` each `(event id, message)` there was after `last_event_id`, then the id of their stream.
    async fn replay_events_after(&self, last_event_id: &str, send: ReplaySend<'_>) -> Result<String>;
}
/// Told a session's id.
pub type OnSession = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>;

/// Options of `new StreamableHTTPServerTransport`; the default is one that keeps no session and answers with streams.
#[derive(Clone, Default)]
pub struct StreamableHTTPServerTransportOptions {
    /// Makes the id of the session. Without one there is none, and the transport is for one HTTP request only.
    pub session_id_generator: Option<Rc<dyn Fn() -> String>>,
    /// Awaited before the first message goes in.
    pub onsessioninitialized: Option<OnSession>,
    /// Awaited when the client has `DELETE`d the session, before the transport closes.
    pub onsessionclosed: Option<OnSession>,
    /// Answers with JSON once all is there, in place of a stream.
    pub enable_json_response: bool,
    pub event_store: Option<Rc<dyn EventStore>>,
    /// What a `Host` header must be one of, port included. Only with `enable_dns_rebinding_protection`, and if there are any.
    pub allowed_hosts: Vec<String>,
    /// The same for `Origin`, if a request has one.
    pub allowed_origins: Vec<String>,
    pub enable_dns_rebinding_protection: bool,
    /// In how many ms a client should come back after its stream ended; with an event store.
    pub retry_interval: Option<i64>,
}

/// The body of an [`HttpRequest`], read when it is needed.
pub type ReadJson = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Value>>>;
/// What a transport looks at in a `Request`.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    /// `request.json()`.
    pub json: ReadJson,
}
impl From<Request> for HttpRequest {
    fn from(r: Request) -> Self {
        let (method, url, headers) = (r.method().to_string(), r.url().to_string(), r.headers().clone());
        let json: ReadJson = Rc::new(move || {
            let r = r.clone();
            Box::pin(async move { r.json().await })
        });
        Self { method, url, headers, json }
    }
}
/// Options of `transport.handleRequest`.
#[derive(Clone, Default)]
pub struct HandleRequestOptions {
    /// The body, if it was read already; `Some(Value::Null)` is a body that is `null`.
    pub parsed_body: Option<Value>,
    /// Handed to the request handlers.
    pub auth_info: Option<Value>,
}

const STANDALONE: &str = "_GET_stream";

/// Where the answers to a request go.
enum Answer {
    /// `None` when it was closed before they were all there.
    Json(Deferred<Option<Response>>),
    Sse(Controller),
}
struct Stream {
    id: String,
    answer: Answer,
}

/// `WebStandardStreamableHTTPServerTransport`: Streamable HTTP from a `Request` to a `Response`. For `node:http` there is
/// [`StreamableHTTPServerTransport`](super::streamable_http::StreamableHTTPServerTransport).
pub struct WebStandardStreamableHTTPServerTransport {
    this: Weak<Self>,
    options: StreamableHTTPServerTransportOptions,
    callbacks: Callbacks,
    started: Cell<bool>,
    handled: Cell<bool>,
    initialized: Cell<bool>,
    session_id: RefCell<Option<String>>,
    streams: RefCell<IndexMap<String, Rc<Stream>>>,
    /// The stream of each request that has no answer yet.
    requests: RefCell<IndexMap<RequestId, String>>,
    /// Answers waiting for those to the other requests of the batch.
    responses: RefCell<IndexMap<RequestId, Value>>,
}
impl WebStandardStreamableHTTPServerTransport {
    pub fn new(options: StreamableHTTPServerTransportOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            options,
            callbacks: Callbacks::default(),
            started: Cell::default(),
            handled: Cell::default(),
            initialized: Cell::default(),
            session_id: RefCell::default(),
            streams: RefCell::default(),
            requests: RefCell::default(),
            responses: RefCell::default(),
        })
    }

    /// Answers one HTTP request; what is wrong with it is in the answer and goes to `onerror`. `None` is a JSON answer that
    /// will not come because the transport was closed, where the SDK's promise never settles. Fails for a second request to a
    /// transport without sessions.
    pub async fn handle_request(&self, request: impl Into<HttpRequest>, options: HandleRequestOptions) -> Result<Option<Response>> {
        if self.options.session_id_generator.is_none() && self.handled.get() {
            return Err(Error::new("Stateless transport cannot be reused across requests. Create a new transport per request."));
        }
        self.handled.set(true);
        let request = request.into();
        if let Some(refused) = self.validate_request_headers(&request)? {
            return Ok(Some(refused));
        }
        match request.method.as_str() {
            "POST" => match self.handle_post(&request, options).await {
                Err(e) => {
                    self.callbacks.onerror(e.clone());
                    let error = json!({ "code": -32700, "message": "Parse error", "data": e.to_string() });
                    error_response(400, error, &[]).map(Some)
                }
                answered => answered,
            },
            "GET" => self.handle_get(&request).await.map(Some),
            "DELETE" => self.handle_delete(&request).await.map(Some),
            _ => {
                self.callbacks.onerror(Error::new("Method not allowed."));
                let error = json!({ "code": -32000, "message": "Method not allowed." });
                error_response(405, error, &[("Allow", "GET, POST, DELETE")]).map(Some)
            }
        }
    }
    /// Ends the stream of a request, so that the client comes back for the rest (it polls).
    pub fn close_sse_stream(&self, request_id: &RequestId) {
        let stream = self.requests.borrow().get(request_id).and_then(|id| self.stream(id));
        if let Some(stream) = stream {
            self.clean_up(&stream);
        }
    }
    /// The same for the stream of a GET.
    pub fn close_standalone_sse_stream(&self) {
        if let Some(stream) = self.stream(STANDALONE) {
            self.clean_up(&stream);
        }
    }

    fn stream(&self, id: &str) -> Option<Rc<Stream>> {
        self.streams.borrow().get(id).cloned()
    }
    fn clean_up(&self, stream: &Stream) {
        self.streams.borrow_mut().shift_remove(&stream.id);
        match &stream.answer {
            Answer::Json(answer) => {
                answer.resolve(None);
            }
            // It may be closed already.
            Answer::Sse(controller) => drop(controller.close()),
        }
    }
    /// Tells `onerror` what the answer says.
    fn refuse(&self, status: u16, code: i64, message: impl Into<String>) -> Result<Response> {
        let message = message.into();
        self.callbacks.onerror(Error::new(message.clone()));
        error_response(status, json!({ "code": code, "message": message }), &[])
    }
    fn validate_request_headers(&self, request: &HttpRequest) -> Result<Option<Response>> {
        let o = &self.options;
        if !o.enable_dns_rebinding_protection {
            return Ok(None);
        }
        let header = |name| request.headers.get(name).filter(|v| !v.is_empty());
        let allowed = |list: &[String], value: &str| list.iter().any(|v| v == value);
        if !o.allowed_hosts.is_empty() && !header("host").is_some_and(|h| allowed(&o.allowed_hosts, h)) {
            let host = request.headers.get("host").unwrap_or("null");
            return self.refuse(403, -32000, format!("Invalid Host header: {host}")).map(Some);
        }
        match header("origin") {
            Some(origin) if !o.allowed_origins.is_empty() && !allowed(&o.allowed_origins, origin) => {
                self.refuse(403, -32000, format!("Invalid Origin header: {origin}")).map(Some)
            }
            _ => Ok(None),
        }
    }
    fn validate_session(&self, request: &HttpRequest) -> Result<Option<Response>> {
        if self.options.session_id_generator.is_none() {
            return Ok(None);
        }
        if !self.initialized.get() {
            return self.refuse(400, -32000, "Bad Request: Server not initialized").map(Some);
        }
        match request.headers.get("mcp-session-id") {
            None | Some("") => self.refuse(400, -32000, "Bad Request: Mcp-Session-Id header is required").map(Some),
            id if id != self.session_id.borrow().as_deref() => self.refuse(404, -32001, "Session not found").map(Some),
            _ => Ok(None),
        }
    }
    fn validate_protocol_version(&self, request: &HttpRequest) -> Result<Option<Response>> {
        match request.headers.get("mcp-protocol-version") {
            Some(version) if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => {
                let supported = SUPPORTED_PROTOCOL_VERSIONS.join(", ");
                let text = format!("Bad Request: Unsupported protocol version: {version} (supported versions: {supported})");
                self.refuse(400, -32000, text).map(Some)
            }
            _ => Ok(None),
        }
    }
    fn validate(&self, request: &HttpRequest) -> Result<Option<Response>> {
        match self.validate_session(request)? {
            None => self.validate_protocol_version(request),
            refused => Ok(refused),
        }
    }

    /// A stream and what writes to it; it is not found any more once the client has cancelled it, if `forgets`.
    fn open_stream(&self, id: &str, forgets: bool) -> (ReadableStream, Rc<Stream>) {
        let (me, name) = (self.this.clone(), id.to_string());
        let source = UnderlyingSource::new().cancel(move |_| {
            if let Some(me) = me.upgrade().filter(|_| forgets) {
                me.streams.borrow_mut().shift_remove(&name);
            }
        });
        let (readable, controller) = ReadableStream::with_controller(source);
        (readable, Rc::new(Stream { id: id.into(), answer: Answer::Sse(controller) }))
    }
    fn sse_response(&self, readable: ReadableStream, cache_control: &str) -> Result<Response> {
        let own = [("Content-Type", "text/event-stream"), ("Cache-Control", cache_control), ("Connection", "keep-alive")];
        response(BodyInit::Stream(readable), 200, &own, self.session_id.borrow().as_deref())
    }
    fn write_event(&self, controller: &Controller, message: &Value, event_id: Option<&str>) -> bool {
        let id = event_id.filter(|id| !id.is_empty()).map(|id| format!("id: {id}\n")).unwrap_or_default();
        match controller.enqueue(format!("event: message\n{id}data: {}\n\n", stringify(message))) {
            Ok(()) => true,
            Err(e) => {
                self.callbacks.onerror(e);
                false
            }
        }
    }

    async fn handle_get(&self, request: &HttpRequest) -> Result<Response> {
        if !request.headers.get("accept").is_some_and(|a| a.contains("text/event-stream")) {
            return self.refuse(406, -32000, "Not Acceptable: Client must accept text/event-stream");
        }
        if let Some(refused) = self.validate(request)? {
            return Ok(refused);
        }
        if let (Some(store), Some(id)) = (&self.options.event_store, request.headers.get("last-event-id").filter(|id| !id.is_empty())) {
            return match self.replay(store.as_ref(), id).await {
                Err(e) => {
                    self.callbacks.onerror(e);
                    error_response(500, json!({ "code": -32000, "message": "Error replaying events" }), &[])
                }
                answered => answered,
            };
        }
        if self.stream(STANDALONE).is_some() {
            return self.refuse(409, -32000, "Conflict: Only one SSE stream is allowed per session");
        }
        let (readable, stream) = self.open_stream(STANDALONE, true);
        self.streams.borrow_mut().insert(STANDALONE.into(), stream);
        self.sse_response(readable, "no-cache, no-transform")
    }
    async fn replay(&self, store: &dyn EventStore, last_event_id: &str) -> Result<Response> {
        if let Some(stream_id) = store.get_stream_id_for_event_id(last_event_id) {
            let Some(stream_id) = stream_id.await?.filter(|id| !id.is_empty()) else {
                return self.refuse(400, -32000, "Invalid event ID format");
            };
            if self.stream(&stream_id).is_some() {
                return self.refuse(409, -32000, "Conflict: Stream already has an active connection");
            }
        }
        let (readable, controller) = ReadableStream::with_controller(UnderlyingSource::new());
        let send = |event_id: &str, message: &Value| {
            if !self.write_event(&controller, message, Some(event_id)) {
                self.callbacks.onerror(Error::new("Failed replay events"));
                drop(controller.close());
            }
        };
        let id = store.replay_events_after(last_event_id, &send).await?;
        let stream = Rc::new(Stream { id: id.clone(), answer: Answer::Sse(controller) });
        self.streams.borrow_mut().insert(id, stream);
        self.sse_response(readable, "no-cache, no-transform")
    }

    async fn handle_post(&self, request: &HttpRequest, options: HandleRequestOptions) -> Result<Option<Response>> {
        let has = |name: &str, what: &str| request.headers.get(name).is_some_and(|v| v.contains(what));
        if !has("accept", "application/json") || !has("accept", "text/event-stream") {
            return self.refuse(406, -32000, "Not Acceptable: Client must accept both application/json and text/event-stream").map(Some);
        }
        if !has("content-type", "application/json") {
            return self.refuse(415, -32000, "Unsupported Media Type: Content-Type must be application/json").map(Some);
        }
        let extra = MessageExtraInfo {
            request_info: Some(RequestInfo { headers: request.headers.clone(), url: request.url.clone() }),
            auth_info: options.auth_info,
            ..MessageExtraInfo::default()
        };
        let raw = match options.parsed_body {
            Some(body) => body,
            None => match (request.json)().await {
                Ok(body) => body,
                Err(_) => return self.refuse(400, -32700, "Parse error: Invalid JSON").map(Some),
            },
        };
        let parsed: Result<Vec<Value>> = match &raw {
            Value::Array(all) => all.iter().map(|m| JSONRPCMessageSchema.parse(m)).collect(),
            one => JSONRPCMessageSchema.parse(one).map(|m| vec![m]),
        };
        let Ok(messages) = parsed else {
            return self.refuse(400, -32700, "Parse error: Invalid JSON-RPC message").map(Some);
        };
        let initialize = messages.iter().find(|m| is_initialize_request(m));
        if initialize.is_some() {
            if self.initialized.get() && self.session_id.borrow().is_some() {
                return self.refuse(400, -32600, "Invalid Request: Server already initialized").map(Some);
            }
            if messages.len() > 1 {
                return self.refuse(400, -32600, "Invalid Request: Only one initialization request is allowed").map(Some);
            }
            let session_id = self.options.session_id_generator.as_ref().map(|make| make());
            *self.session_id.borrow_mut() = session_id.clone();
            self.initialized.set(true);
            if let (Some(id), Some(tell)) = (session_id.filter(|id| !id.is_empty()), &self.options.onsessioninitialized) {
                tell(id).await?;
            }
        } else if let Some(refused) = self.validate(request)? {
            return Ok(Some(refused));
        }
        let requests: Vec<RequestId> = messages.iter().filter(|m| is_jsonrpc_request(m)).filter_map(RequestId::of).collect();
        if requests.is_empty() {
            for message in messages {
                self.callbacks.onmessage(message, extra.clone());
            }
            return Response::new((), 202).map(Some);
        }
        let stream_id = rt::crypto::random_uuid();
        // An older client takes no event without data, and could not come back.
        let resumable = self.options.event_store.as_ref().filter(|_| {
            let version = match initialize {
                Some(m) => m["params"]["protocolVersion"].as_str().unwrap_or_default(),
                None => request.headers.get("mcp-protocol-version").unwrap_or(DEFAULT_NEGOTIATED_PROTOCOL_VERSION),
            };
            rt::str16::compare(version, "2025-11-25").is_ge()
        });
        let listen = |stream: Rc<Stream>| {
            self.streams.borrow_mut().insert(stream_id.clone(), stream);
            self.requests.borrow_mut().extend(requests.iter().map(|id| (id.clone(), stream_id.clone())));
        };
        if self.options.enable_json_response {
            let answer = Deferred::new();
            listen(Rc::new(Stream { id: stream_id.clone(), answer: Answer::Json(answer.clone()) }));
            for message in messages {
                self.callbacks.onmessage(message, extra.clone());
            }
            return Ok(answer.promise().await);
        }
        let (readable, stream) = self.open_stream(&stream_id, true);
        listen(stream.clone());
        if let (Some(store), Answer::Sse(controller)) = (resumable, &stream.answer) {
            let id = store.store_event(&stream_id, &json!({})).await?;
            let retry = self.options.retry_interval.map(|ms| format!("retry: {ms}\n")).unwrap_or_default();
            controller.enqueue(format!("id: {id}\n{retry}data: \n\n"))?;
        }
        for message in messages {
            let mut extra = extra.clone();
            if let Some(id) = RequestId::of(&message).filter(|_| resumable.is_some() && is_jsonrpc_request(&message)) {
                let (me, all) = (self.this.clone(), self.this.clone());
                extra.close_sse_stream = Some(Rc::new(move || {
                    if let Some(me) = me.upgrade() {
                        me.close_sse_stream(&id);
                    }
                }));
                extra.close_standalone_sse_stream = Some(Rc::new(move || {
                    if let Some(me) = all.upgrade() {
                        me.close_standalone_sse_stream();
                    }
                }));
            }
            self.callbacks.onmessage(message, extra);
        }
        self.sse_response(readable, "no-cache").map(Some)
    }
    async fn handle_delete(&self, request: &HttpRequest) -> Result<Response> {
        if let Some(refused) = self.validate(request)? {
            return Ok(refused);
        }
        if let Some(tell) = &self.options.onsessionclosed {
            let id = self.session_id.borrow().clone();
            tell(id.unwrap_or_default()).await?;
        }
        self.close().await?;
        Response::new((), 200)
    }
}
fn response(body: BodyInit, status: u16, headers: &[(&str, &str)], session_id: Option<&str>) -> Result<Response> {
    let all = headers.iter().copied().chain(session_id.map(|id| ("mcp-session-id", id)));
    let headers = HeadersInit::List(all.map(|(k, v)| (k.to_string(), HeaderValue::from(v))).collect());
    Response::new(body, ResponseInit { status, headers, ..ResponseInit::default() })
}
fn error_response(status: u16, error: Value, headers: &[(&str, &str)]) -> Result<Response> {
    let body = stringify(&json!({ "jsonrpc": "2.0", "error": error, "id": null }));
    response(BodyInit::Text(body), status, &[headers, &[("Content-Type", "application/json")]].concat(), None)
}

#[async_trait(?Send)]
impl Transport for WebStandardStreamableHTTPServerTransport {
    async fn start(&self) -> Result<()> {
        if self.started.replace(true) {
            return Err(Error::new("Transport already started"));
        }
        Ok(())
    }
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()> {
        let is_response = is_jsonrpc_result_response(&message) || is_jsonrpc_error_response(&message);
        let request_id = if is_response { RequestId::of(&message) } else { options.related_request_id };
        let store = self.options.event_store.as_deref();
        let Some(request_id) = request_id else {
            if is_response {
                return Err(Error::new("Cannot send a response on a standalone SSE stream unless resuming a previous client request"));
            }
            // Kept also while nobody listens.
            let event_id = match store {
                Some(store) => Some(store.store_event(STANDALONE, &message).await?),
                None => None,
            };
            if let Some(Answer::Sse(controller)) = self.stream(STANDALONE).as_ref().map(|s| &s.answer) {
                self.write_event(controller, &message, event_id.as_deref());
            }
            return Ok(());
        };
        let no_connection = || Error::new(format!("No connection established for request ID: {request_id}"));
        let stream_id = self.requests.borrow().get(&request_id).cloned().ok_or_else(no_connection)?;
        let stream = self.stream(&stream_id);
        if let Some(Answer::Sse(controller)) = stream.as_ref().map(|s| &s.answer) {
            let event_id = match store {
                Some(store) => Some(store.store_event(&stream_id, &message).await?),
                None => None,
            };
            self.write_event(controller, &message, event_id.as_deref());
        }
        if !is_response {
            return Ok(());
        }
        self.responses.borrow_mut().insert(request_id.clone(), message);
        let related: Vec<RequestId> = self.requests.borrow().iter().filter(|(_, stream)| **stream == stream_id).map(|(id, _)| id.clone()).collect();
        if !related.iter().all(|id| self.responses.borrow().contains_key(id)) {
            return Ok(());
        }
        let stream = stream.ok_or_else(no_connection)?;
        if let Answer::Json(answer) = &stream.answer {
            let mut all: Vec<Value> = related.iter().filter_map(|id| self.responses.borrow().get(id).cloned()).collect();
            let body = if all.len() == 1 { all.remove(0) } else { Value::Array(all) };
            let headers = [("Content-Type", "application/json")];
            answer.resolve(Some(response(BodyInit::Text(stringify(&body)), 200, &headers, self.session_id.borrow().as_deref())?));
        }
        self.clean_up(&stream);
        for id in related {
            self.responses.borrow_mut().shift_remove(&id);
            self.requests.borrow_mut().shift_remove(&id);
        }
        Ok(())
    }
    async fn close(&self) -> Result<()> {
        let streams: Vec<_> = self.streams.borrow().values().cloned().collect();
        for stream in streams {
            self.clean_up(&stream);
        }
        self.responses.borrow_mut().clear();
        self.callbacks.onclose();
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
    fn session_id(&self) -> Option<String> {
        self.session_id.borrow().clone()
    }
}
