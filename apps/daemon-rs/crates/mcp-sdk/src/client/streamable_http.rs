//! Port of `@modelcontextprotocol/sdk/client/streamableHttp.js`, without its OAuth provider: a 401 is an error like others.
use super::common_headers;
use crate::eventsource_parser::{EventSourceParser, Parsed};
use crate::shared::transport::{Callbacks, MessageExtraInfo, OnResumptionToken, Transport, TransportSendOptions};
use crate::types::*;
use async_trait::async_trait;
use rt::abort::{AbortController, AbortSignal};
use rt::buffer::TextDecoder;
use rt::fetch::{BodyInit, FetchFn, Headers, ReadableStream, RequestInit, Response, global_fetch};
use rt::json::{self, Value, stringify};
use rt::promise::after_microtasks;
use rt::time::{Timer, set_timeout};
use rt::url::Url;
use rt::{Error, ErrorClass, LocalBoxFuture, Result, spawn};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// When to try again after a stream broke off. A server's `retry` goes before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamableHTTPReconnectionOptions {
    /// In ms.
    pub initial_reconnection_delay: f64,
    /// In ms.
    pub max_reconnection_delay: f64,
    pub reconnection_delay_grow_factor: f64,
    pub max_retries: u32,
}
impl Default for StreamableHTTPReconnectionOptions {
    fn default() -> Self {
        Self { initial_reconnection_delay: 1000.0, max_reconnection_delay: 30000.0, reconnection_delay_grow_factor: 1.5, max_retries: 2 }
    }
}
/// Options of `new StreamableHTTPClientTransport`.
#[derive(Clone, Default)]
pub struct StreamableHTTPClientTransportOptions {
    /// Under what each request has; its headers go before the transport's.
    pub request_init: RequestInit,
    /// The global one by default.
    pub fetch: Option<FetchFn>,
    pub reconnection_options: StreamableHTTPReconnectionOptions,
    /// A session to go on with: the client does not initialize then.
    pub session_id: Option<String>,
}

/// `StreamableHTTPError`: an answer that is none. `error.prop("code")` is the number.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamableHTTPError {
    /// The HTTP status; -1 for a content type that is not one of the two.
    pub code: i64,
    pub message: String,
}
impl StreamableHTTPError {
    pub fn new(code: i64, message: impl std::fmt::Display) -> Self {
        Self { code, message: format!("Streamable HTTP error: {message}") }
    }
}
impl ErrorClass for StreamableHTTPError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> json::Map<String, Value> {
        json::Map::from_iter([("code".to_string(), self.code.into())])
    }
    fn class_name(&self) -> Cow<'static, str> {
        "StreamableHTTPError".into()
    }
}

#[derive(Clone, Default)]
struct StartSse {
    resumption_token: Option<String>,
    onresumptiontoken: Option<OnResumptionToken>,
    /// The `id` its answer is to have.
    replay_message_id: Option<Value>,
}

/// `StreamableHTTPClientTransport`: POSTs each message; answers come in the response, as JSON or a stream, and what the
/// server has to say by itself on the stream of a GET.
pub struct StreamableHTTPClientTransport {
    this: Weak<Self>,
    url: Url,
    options: StreamableHTTPClientTransportOptions,
    callbacks: Callbacks,
    abort: RefCell<Option<Rc<AbortController>>>,
    session_id: RefCell<Option<String>>,
    protocol_version: RefCell<Option<String>>,
    reconnection: RefCell<Option<Timer>>,
    /// What the server last gave as `retry`.
    retry_ms: Cell<Option<i64>>,
}
impl StreamableHTTPClientTransport {
    /// `new StreamableHTTPClientTransport(url, opts)`.
    pub fn new(url: Url, options: StreamableHTTPClientTransportOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            url,
            callbacks: Callbacks::default(),
            abort: RefCell::default(),
            session_id: RefCell::new(options.session_id.clone()),
            protocol_version: RefCell::default(),
            reconnection: RefCell::default(),
            retry_ms: Cell::default(),
            options,
        })
    }
    /// The version `set_protocol_version` gave.
    pub fn protocol_version(&self) -> Option<String> {
        self.protocol_version.borrow().clone()
    }
    /// `DELETE`s the session, if there is one. A server that has no such method is fine.
    pub async fn terminate_session(&self) -> Result<()> {
        if self.session_id.borrow().as_ref().is_none_or(String::is_empty) {
            return Ok(());
        }
        let ended = async {
            let response = self.fetch(RequestInit { method: Some("DELETE".into()), headers: self.headers()?.into(), signal: self.signal(), ..self.options.request_init.clone() }).await?;
            cancel(&response).await?;
            if !response.ok() && response.status() != 405 {
                return Err(self.refused(&response, "Failed to terminate session"));
            }
            *self.session_id.borrow_mut() = None;
            Ok(())
        };
        self.reported(ended.await)
    }
    /// Takes up a stream after `last_event_id`.
    pub async fn resume_stream(&self, last_event_id: &str, onresumptiontoken: Option<OnResumptionToken>) -> Result<()> {
        self.start_sse(StartSse { resumption_token: Some(last_event_id.into()), onresumptiontoken, replay_message_id: None }).await
    }

    fn reported<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(e) = &result {
            self.callbacks.onerror(e.clone());
        }
        result
    }
    fn refused(&self, response: &Response, what: &str) -> Error {
        StreamableHTTPError::new(response.status().into(), format!("{what}: {}", response.status_text())).into()
    }
    fn signal(&self) -> Option<AbortSignal> {
        self.abort.borrow().as_ref().map(|a| a.signal())
    }
    fn headers(&self) -> Result<Headers> {
        let own = [("mcp-session-id", self.session_id.borrow().clone()), ("mcp-protocol-version", self.protocol_version())];
        common_headers(&own, &self.options.request_init.headers)
    }
    fn fetch(&self, init: RequestInit) -> LocalBoxFuture<'static, Result<Response>> {
        let fetch = self.options.fetch.clone().unwrap_or_else(global_fetch);
        fetch(self.url.href().into(), init)
    }

    async fn start_sse(&self, options: StartSse) -> Result<()> {
        let opened = async {
            let mut headers = self.headers()?;
            headers.set("Accept", "text/event-stream")?;
            if let Some(token) = options.resumption_token.as_ref().filter(|t| !t.is_empty()) {
                headers.set("last-event-id", token)?;
            }
            let init = RequestInit { method: Some("GET".into()), headers: headers.into(), signal: self.signal(), ..RequestInit::default() };
            let response = self.fetch(init).await?;
            if !response.ok() {
                cancel(&response).await?;
                // The server has no such stream, which it may.
                if response.status() == 405 {
                    return Ok(());
                }
                return Err(self.refused(&response, "Failed to open SSE stream"));
            }
            self.handle_sse_stream(response.body(), options, true);
            Ok(())
        };
        self.reported(opened.await)
    }
    /// `_startOrAuthSse(options).catch(onerror)`.
    fn start_sse_later(&self, options: StartSse) {
        let Some(me) = self.this.upgrade() else { return };
        spawn(async move {
            let result = me.start_sse(options).await;
            // Once more, as the SDK does.
            let _ = me.reported(result);
        })
        .detach();
    }
    fn schedule_reconnection(&self, options: StartSse, attempt: u32) {
        let o = &self.options.reconnection_options;
        if attempt >= o.max_retries {
            return self.callbacks.onerror(Error::new(format!("Maximum reconnection attempts ({}) exceeded.", o.max_retries)));
        }
        let grown = o.initial_reconnection_delay * o.reconnection_delay_grow_factor.powi(attempt as i32);
        let delay = self.retry_ms.get().unwrap_or(grown.min(o.max_reconnection_delay) as i64);
        let Some(me) = self.this.upgrade() else { return };
        let timer = set_timeout(delay, move || {
            spawn(async move {
                if let Err(e) = me.start_sse(options.clone()).await {
                    me.callbacks.onerror(Error::new(format!("Failed to reconnect SSE stream: {}", e.message())));
                    me.schedule_reconnection(options, attempt + 1);
                }
            })
            .detach();
        });
        *self.reconnection.borrow_mut() = Some(timer);
    }
    fn handle_sse_stream(&self, stream: Option<ReadableStream>, options: StartSse, reconnectable: bool) {
        let (Some(stream), Some(me)) = (stream, self.this.upgrade()) else { return };
        spawn(async move {
            let mut last_event_id = None;
            let mut answered = false;
            if let Err(e) = me.read_events(stream, &options, &mut last_event_id, &mut answered).await {
                // In the original it comes through two more streams: what else failed is told first.
                after_microtasks(4).await;
                me.callbacks.onerror(Error::new(format!("SSE stream disconnected: {e}")));
            }
            // A stream that gave no id cannot be taken up, and one that gave its answer need not.
            let resumes = (reconnectable || last_event_id.is_some()) && !answered;
            if resumes && me.signal().is_some_and(|s| !s.aborted()) {
                me.schedule_reconnection(StartSse { resumption_token: last_event_id, ..options }, 0);
            }
        })
        .detach();
    }
    async fn read_events(&self, stream: ReadableStream, options: &StartSse, last_event_id: &mut Option<String>, answered: &mut bool) -> Result<()> {
        let reader = stream.get_reader()?;
        let (mut decoder, mut parser) = (TextDecoder::new(), EventSourceParser::new());
        while let Some(chunk) = reader.read().await? {
            for item in parser.feed(&decoder.decode_stream(&chunk)?) {
                let event = match item {
                    Parsed::Retry(ms) => {
                        self.retry_ms.set(Some(ms));
                        continue;
                    }
                    Parsed::Event(event) => event,
                };
                if let Some(id) = event.id.filter(|id| !id.is_empty()) {
                    if let Some(f) = &options.onresumptiontoken {
                        f(&id);
                    }
                    *last_event_id = Some(id);
                }
                if event.data.is_empty() || event.event.is_some_and(|e| e != "message") {
                    continue;
                }
                match json::parse(&event.data).and_then(|v| JSONRPCMessageSchema.parse(&v)) {
                    Ok(mut message) => {
                        if is_jsonrpc_result_response(&message) {
                            *answered = true;
                            if let Some(id) = &options.replay_message_id {
                                message["id"] = id.clone();
                            }
                        }
                        self.callbacks.onmessage(message, MessageExtraInfo::default());
                    }
                    Err(e) => self.callbacks.onerror(e),
                }
                // Whoever waited for this one goes before the next.
                after_microtasks(4).await;
            }
        }
        Ok(())
    }
    async fn post(&self, message: Value, options: TransportSendOptions) -> Result<()> {
        if let Some(token) = options.resumption_token.filter(|t| !t.is_empty()) {
            let replay_message_id = if is_jsonrpc_request(&message) { message.get("id").cloned() } else { None };
            self.start_sse_later(StartSse { resumption_token: Some(token), onresumptiontoken: None, replay_message_id });
            return Ok(());
        }
        let mut headers = self.headers()?;
        headers.set("content-type", "application/json")?;
        headers.set("accept", "application/json, text/event-stream")?;
        let init = RequestInit {
            method: Some("POST".into()),
            headers: headers.into(),
            body: BodyInit::Text(stringify(&message)),
            signal: self.signal(),
            ..self.options.request_init.clone()
        };
        let response = self.fetch(init).await?;
        if let Some(id) = response.header("mcp-session-id").filter(|id| !id.is_empty()) {
            *self.session_id.borrow_mut() = Some(id.into());
        }
        if !response.ok() {
            let text = response.text().await.unwrap_or_else(|_| "null".into());
            return Err(StreamableHTTPError::new(response.status().into(), format!("Error POSTing to endpoint: {text}")).into());
        }
        if response.status() == 202 {
            cancel(&response).await?;
            if is_initialized_notification(&message) {
                self.start_sse_later(StartSse::default());
            }
            return Ok(());
        }
        let asks = |m: &Value| m.get("method").is_some() && m.get("id").is_some();
        let has_requests = match &message {
            Value::Array(all) => all.iter().any(asks),
            one => asks(one),
        };
        if !has_requests {
            return cancel(&response).await;
        }
        let content_type = response.header("content-type").map(str::to_string);
        if content_type.as_ref().is_some_and(|t| t.contains("text/event-stream")) {
            self.handle_sse_stream(response.body(), StartSse { onresumptiontoken: options.onresumptiontoken, ..StartSse::default() }, false);
        } else if content_type.as_ref().is_some_and(|t| t.contains("application/json")) {
            let messages = match response.json().await? {
                Value::Array(all) => all.iter().map(|m| JSONRPCMessageSchema.parse(m)).collect::<Result<Vec<_>>>()?,
                one => vec![JSONRPCMessageSchema.parse(&one)?],
            };
            for message in messages {
                self.callbacks.onmessage(message, MessageExtraInfo::default());
            }
        } else {
            cancel(&response).await?;
            let text = content_type.unwrap_or_else(|| "null".into());
            return Err(StreamableHTTPError::new(-1, format!("Unexpected content type: {text}")).into());
        }
        Ok(())
    }
}
/// `await response.body?.cancel()`.
pub(super) async fn cancel(response: &Response) -> Result<()> {
    match response.body() {
        Some(body) => body.cancel(None).await,
        None => Ok(()),
    }
}
#[async_trait(?Send)]
impl Transport for StreamableHTTPClientTransport {
    async fn start(&self) -> Result<()> {
        if self.abort.borrow().is_some() {
            return Err(Error::new(
                "StreamableHTTPClientTransport already started! If using Client class, note that connect() calls start() automatically.",
            ));
        }
        *self.abort.borrow_mut() = Some(Rc::new(AbortController::new()));
        Ok(())
    }
    /// An error goes to `onerror` as well.
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()> {
        self.reported(self.post(message, options).await)
    }
    async fn close(&self) -> Result<()> {
        if let Some(timer) = self.reconnection.take() {
            timer.clear();
        }
        let abort = self.abort.borrow().clone();
        if let Some(abort) = abort {
            abort.abort();
        }
        self.callbacks.onclose();
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
    fn session_id(&self) -> Option<String> {
        self.session_id.borrow().clone()
    }
    fn set_protocol_version(&self, version: &str) {
        *self.protocol_version.borrow_mut() = Some(version.into());
    }
}
