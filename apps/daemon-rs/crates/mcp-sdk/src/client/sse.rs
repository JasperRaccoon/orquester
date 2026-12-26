//! Port of `@modelcontextprotocol/sdk/client/sse.js`, over what it uses of `eventsource` 3.0: the transport from before
//! Streamable HTTP. Without its OAuth provider: a 401 is an error like others.
use super::{common_headers, streamable_http::cancel};
use crate::eventsource_parser::{EventSourceMessage, EventSourceParser, Parsed};
use crate::shared::transport::{Callbacks, MessageExtraInfo, Transport, TransportSendOptions};
use crate::types::{JSONRPCMessage, JSONRPCMessageSchema};
use async_trait::async_trait;
use rt::abort::AbortController;
use rt::buffer::TextDecoder;
use rt::fetch::{BodyInit, FetchFn, Headers, Redirect, RequestInit, Response, global_fetch};
use rt::json::{self, Value, stringify};
use rt::time::{Timer, set_timeout};
use rt::url::Url;
use rt::{Deferred, Error, ErrorClass, Result, spawn};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Options of `new SSEClientTransport`.
#[derive(Clone, Default)]
pub struct SSEClientTransportOptions {
    /// Under what each POST has; its headers go before the transport's, on the stream as well.
    pub request_init: RequestInit,
    /// The global one by default.
    pub fetch: Option<FetchFn>,
}

/// `SseError`: the stream failed or ended. `error.prop("code")` is the number.
#[derive(Clone, Debug, PartialEq)]
pub struct SseError {
    /// The HTTP status, when it is what was wrong.
    pub code: Option<i64>,
    /// `SSE error: …`; `undefined` stands there for a stream that merely ended.
    pub message: String,
}
impl ErrorClass for SseError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> json::Map<String, Value> {
        self.code.map(|code| ("code".to_string(), code.into())).into_iter().collect()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "SseError".into()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ReadyState {
    Connecting,
    Open,
    Closed,
}

/// `SSEClientTransport`: the server's messages come on the stream of a GET, whose first event says where to POST ours.
pub struct SSEClientTransport {
    this: Weak<Self>,
    url: Url,
    options: SSEClientTransportOptions,
    callbacks: Callbacks,
    /// Of the POSTs.
    abort: RefCell<Option<Rc<AbortController>>>,
    endpoint: RefCell<Option<Url>>,
    protocol_version: RefCell<Option<String>>,
    /// Settled by the first endpoint or error.
    started: RefCell<Option<Deferred<Result<()>>>>,
    // The `EventSource`.
    state: Cell<ReadyState>,
    stream_abort: RefCell<Option<Rc<AbortController>>>,
    /// In ms.
    reconnect_interval: Cell<i64>,
    reconnect_timer: RefCell<Option<Timer>>,
}
impl SSEClientTransport {
    /// `new SSEClientTransport(url, opts)`.
    pub fn new(url: Url, options: SSEClientTransportOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            url,
            options,
            callbacks: Callbacks::default(),
            abort: RefCell::default(),
            endpoint: RefCell::default(),
            protocol_version: RefCell::default(),
            started: RefCell::default(),
            state: Cell::new(ReadyState::Connecting),
            stream_abort: RefCell::default(),
            reconnect_interval: Cell::new(3000),
            reconnect_timer: RefCell::default(),
        })
    }
    fn headers(&self) -> Result<Headers> {
        common_headers(&[("mcp-protocol-version", self.protocol_version.borrow().clone())], &self.options.request_init.headers)
    }
    fn fetch_fn(&self) -> FetchFn {
        self.options.fetch.clone().unwrap_or_else(global_fetch)
    }
    /// The event source's `onerror`.
    fn failed(&self, message: Option<String>, code: Option<i64>) {
        let message = format!("SSE error: {}", message.as_deref().unwrap_or("undefined"));
        self.rejected(SseError { code, message }.into());
    }
    fn rejected(&self, error: Error) {
        let started = self.started.borrow().clone();
        if let Some(started) = started {
            started.reject(error.clone());
        }
        self.callbacks.onerror(error);
    }

    fn open_stream(&self) {
        let Some(me) = self.this.upgrade() else { return };
        self.state.set(ReadyState::Connecting);
        let abort = Rc::new(AbortController::new());
        *self.stream_abort.borrow_mut() = Some(abort.clone());
        spawn(async move {
            let read = async {
                let mut headers = me.headers()?;
                headers.set("Accept", "text/event-stream")?;
                let init = RequestInit { headers: headers.into(), redirect: Some(Redirect::Follow), signal: Some(abort.signal()), ..RequestInit::default() };
                let fetch = me.fetch_fn();
                me.read_stream(fetch(me.url.href().into(), init).await?).await
            };
            if let Err(e) = read.await {
                *me.stream_abort.borrow_mut() = None;
                if e.name() != "AbortError" && e.prop("type") != Some(&"aborted".into()) {
                    me.schedule_reconnect(Some(flatten_error(&e)));
                }
            }
        })
        .detach();
    }
    /// `failConnection`: for good.
    fn fail_connection(&self, message: impl Into<String>, status: u16) {
        self.state.set(ReadyState::Closed);
        self.failed(Some(message.into()), Some(status.into()));
    }
    fn schedule_reconnect(&self, message: Option<String>) {
        if self.state.get() == ReadyState::Closed {
            return;
        }
        self.state.set(ReadyState::Connecting);
        self.failed(message, None);
        let me = self.this.clone();
        let timer = set_timeout(self.reconnect_interval.get(), move || {
            if let Some(me) = me.upgrade().filter(|me| me.state.get() == ReadyState::Connecting) {
                me.open_stream();
            }
        });
        *self.reconnect_timer.borrow_mut() = Some(timer);
    }
    async fn read_stream(&self, response: Response) -> Result<()> {
        let status = response.status();
        if status == 204 {
            self.fail_connection("Server sent HTTP 204, not reconnecting", status);
            self.close_stream();
            return Ok(());
        }
        if status != 200 {
            self.fail_connection(format!("Non-200 status code ({status})"), status);
            return Ok(());
        }
        if !response.header("content-type").unwrap_or_default().starts_with("text/event-stream") {
            self.fail_connection("Invalid content type, expected \"text/event-stream\"", status);
            return Ok(());
        }
        if self.state.get() == ReadyState::Closed {
            return Ok(());
        }
        self.state.set(ReadyState::Open);
        let Some(body) = response.body() else {
            self.fail_connection("Invalid response body, expected a web ReadableStream", status);
            self.close_stream();
            return Ok(());
        };
        let reader = body.get_reader()?;
        let (mut decoder, mut parser) = (TextDecoder::new(), EventSourceParser::new());
        while let Some(chunk) = reader.read().await? {
            for item in parser.feed(&decoder.decode_stream(&chunk)?) {
                match item {
                    Parsed::Retry(ms) => self.reconnect_interval.set(ms),
                    Parsed::Event(event) => self.event(event),
                }
            }
        }
        self.schedule_reconnect(None);
        Ok(())
    }
    fn close_stream(&self) {
        if let Some(timer) = self.reconnect_timer.take() {
            timer.clear();
        }
        if self.state.replace(ReadyState::Closed) != ReadyState::Closed
            && let Some(abort) = self.stream_abort.take()
        {
            abort.abort();
        }
    }

    fn event(&self, event: EventSourceMessage) {
        match event.event.as_deref() {
            None | Some("message") => match json::parse(&event.data).and_then(|v| JSONRPCMessageSchema.parse(&v)) {
                Ok(message) => self.callbacks.onmessage(message, MessageExtraInfo::default()),
                Err(e) => self.callbacks.onerror(e),
            },
            Some("endpoint") => {
                let endpoint = Url::parse_with_base(&event.data, self.url.href()).and_then(|endpoint| {
                    let origin = endpoint.origin();
                    *self.endpoint.borrow_mut() = Some(endpoint);
                    if origin != self.url.origin() {
                        return Err(Error::new(format!("Endpoint origin does not match connection origin: {origin}")));
                    }
                    Ok(())
                });
                if let Err(e) = endpoint {
                    self.rejected(e);
                    return self.close_now();
                }
                let started = self.started.borrow().clone();
                if let Some(started) = started {
                    started.resolve(Ok(()));
                }
            }
            _ => {}
        }
    }
    fn close_now(&self) {
        let abort = self.abort.borrow().clone();
        if let Some(abort) = abort {
            abort.abort();
        }
        self.close_stream();
        self.callbacks.onclose();
    }
    async fn post(&self, endpoint: Url, message: JSONRPCMessage) -> Result<()> {
        let mut headers = self.headers()?;
        headers.set("content-type", "application/json")?;
        let init = RequestInit {
            method: Some("POST".into()),
            headers: headers.into(),
            body: BodyInit::Text(stringify(&message)),
            signal: self.abort.borrow().as_ref().map(|a| a.signal()),
            ..self.options.request_init.clone()
        };
        let fetch = self.fetch_fn();
        let response = fetch(endpoint.href().into(), init).await?;
        if !response.ok() {
            let text = response.text().await.unwrap_or_else(|_| "null".into());
            return Err(Error::new(format!("Error POSTing to endpoint (HTTP {}): {text}", response.status())));
        }
        cancel(&response).await
    }
}
fn flatten_error(e: &Error) -> String {
    if let Some(errors) = e.errors() {
        return errors.iter().map(flatten_error).collect::<Vec<_>>().join(", ");
    }
    match e.cause() {
        Some(cause) => format!("{e}: {}", flatten_error(cause)),
        None => e.message().into(),
    }
}
#[async_trait(?Send)]
impl Transport for SSEClientTransport {
    /// Waits for the endpoint. Once it has failed there is no other try, but the stream itself goes on trying where an
    /// `EventSource` does.
    async fn start(&self) -> Result<()> {
        if self.started.borrow().is_some() {
            return Err(Error::new(
                "SSEClientTransport already started! If using Client class, note that connect() calls start() automatically.",
            ));
        }
        let started = Deferred::new();
        *self.started.borrow_mut() = Some(started.clone());
        *self.abort.borrow_mut() = Some(Rc::new(AbortController::new()));
        self.open_stream();
        started.promise().await
    }
    /// An error goes to `onerror` as well.
    async fn send(&self, message: JSONRPCMessage, _options: TransportSendOptions) -> Result<()> {
        let endpoint = self.endpoint.borrow().clone().ok_or_else(|| Error::new("Not connected"))?;
        let sent = self.post(endpoint, message).await;
        if let Err(e) = &sent {
            self.callbacks.onerror(e.clone());
        }
        sent
    }
    async fn close(&self) -> Result<()> {
        self.close_now();
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
    fn set_protocol_version(&self, version: &str) {
        *self.protocol_version.borrow_mut() = Some(version.into());
    }
}
