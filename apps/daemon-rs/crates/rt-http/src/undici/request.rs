//! What a dispatcher is given: options, the handler that hears of the answer, and undici's checks (`lib/core/request.js`).
use super::errors::{self, invalid_argument};
use crate::common::{HeaderValue, HeadersInit, has_invalid_header_char, is_http_token};
use crate::socket::Socket;
use bytes::Bytes;
use futures::Stream;
use futures::stream::LocalBoxStream;
use rt_core::{Error, Result};
use rt_fs::stream::Readable;
use rt_process::net::is_ip;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What a request sends.
pub enum DispatchBody {
    /// Sent whole, with a `content-length`.
    Bytes(Bytes),
    /// Sent as it comes: chunked, unless the headers have a `content-length`.
    Stream(LocalBoxStream<'static, Result<Bytes>>),
}
impl DispatchBody {
    pub fn stream(chunks: impl Stream<Item = Result<Bytes>> + 'static) -> Self {
        Self::Stream(Box::pin(chunks))
    }
}
impl From<&str> for DispatchBody {
    fn from(v: &str) -> Self {
        Self::Bytes(Bytes::copy_from_slice(v.as_bytes()))
    }
}
impl From<String> for DispatchBody {
    fn from(v: String) -> Self {
        Self::Bytes(v.into())
    }
}
impl From<Vec<u8>> for DispatchBody {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v.into())
    }
}
impl From<Bytes> for DispatchBody {
    fn from(v: Bytes) -> Self {
        Self::Bytes(v)
    }
}
impl From<&Readable> for DispatchBody {
    fn from(v: &Readable) -> Self {
        Self::stream(v.iter())
    }
}

/// `Dispatcher.DispatchOptions`.
#[derive(Default)]
pub struct DispatchOptions {
    /// `https://host:port`.
    pub origin: String,
    /// The path with its query.
    pub path: String,
    pub method: String,
    pub headers: HeadersInit,
    pub body: Option<DispatchBody>,
    /// `Upgrade: <this>`.
    pub upgrade: Option<String>,
    /// Milliseconds to the answer's headers; 0 for ever. The client's by default (300000).
    pub headers_timeout: Option<i64>,
    /// Milliseconds between pieces of the body; 0 for ever. The client's by default (300000).
    pub body_timeout: Option<i64>,
    /// `reset`: `Connection: close` (true) or keep it whatever the method (false).
    pub reset: Option<bool>,
    /// May be sent again or behind another one. By default GET and HEAD.
    pub idempotent: Option<bool>,
    /// The name TLS asks for; from the `host` header by default.
    pub servername: Option<String>,
}

/// Ends a request with an error (`RequestAbortedError` by default). Nothing once it is over.
pub type Abort = Rc<dyn Fn(Option<Error>)>;
/// Goes on after `on_headers` or `on_data` answered false.
pub type Resume = Rc<dyn Fn()>;

/// `Dispatcher.DispatchHandler`: hears of one request. Header names and values come in turn, Latin-1 decoded.
pub trait Handler {
    /// It is about to be sent.
    fn on_connect(&self, abort: Abort);
    fn on_response_started(&self) {}
    /// A head came (informational ones too). `Ok(false)` waits for `resume`; an error aborts the request.
    fn on_headers(&self, status: u16, headers: &[String], resume: Resume, status_text: &str) -> Result<bool>;
    /// False waits for `resume`.
    fn on_data(&self, chunk: Bytes) -> bool;
    fn on_complete(&self, trailers: &[String]);
    fn on_error(&self, error: Error);
    /// The connection is the caller's from here on.
    fn on_upgrade(&self, _status: u16, _headers: &[String], _socket: Socket) -> Result<()> {
        Err(invalid_argument("invalid onUpgrade method"))
    }
    fn on_body_sent(&self, _chunk: &Bytes) {}
    fn on_request_sent(&self) {}
}

pub(super) struct Request {
    pub path: String,
    pub method: String,
    pub headers: Vec<(String, HeaderValue)>,
    pub body: RefCell<Option<DispatchBody>>,
    pub has_stream: bool,
    pub upgrade: Option<String>,
    pub headers_timeout: Option<i64>,
    pub body_timeout: Option<i64>,
    pub reset: Option<bool>,
    pub idempotent: bool,
    pub blocking: bool,
    pub host: Option<String>,
    pub content_length: Option<u64>,
    pub servername: Option<String>,
    pub completed: Cell<bool>,
    pub aborted: Cell<bool>,
    abort: RefCell<Option<Abort>>,
    handler: Rc<dyn Handler>,
}

/// `getServerName(host)`: `None` without one and for an address.
pub(super) fn server_name(host: Option<&str>) -> Option<String> {
    let host = host.filter(|h| !h.is_empty())?;
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => host.split(':').next().unwrap_or(host),
    };
    (!name.is_empty() && is_ip(name) == 0).then(|| name.to_string())
}

impl Request {
    pub fn new(o: DispatchOptions, handler: Rc<dyn Handler>) -> Result<Rc<Self>> {
        if !["/", "http://", "https://"].iter().any(|start| o.path.starts_with(start)) && o.method != "CONNECT" {
            return Err(invalid_argument("path must be an absolute URL or start with a slash"));
        }
        if !o.path.chars().all(|c| ('\u{21}'..='\u{ff}').contains(&c)) {
            return Err(invalid_argument("invalid request path"));
        }
        if !is_http_token(&o.method) {
            return Err(invalid_argument("invalid request method"));
        }
        if o.upgrade.as_deref().is_some_and(has_invalid_header_char) {
            return Err(invalid_argument("invalid upgrade header"));
        }
        if o.headers_timeout.is_some_and(|t| t < 0) {
            return Err(invalid_argument("invalid headersTimeout"));
        }
        if o.body_timeout.is_some_and(|t| t < 0) {
            return Err(invalid_argument("invalid bodyTimeout"));
        }
        let body = o.body.filter(|b| !matches!(b, DispatchBody::Bytes(b) if b.is_empty()));
        let mut this = Self {
            idempotent: o.idempotent.unwrap_or(o.method == "HEAD" || o.method == "GET"),
            blocking: o.method != "HEAD",
            has_stream: matches!(body, Some(DispatchBody::Stream(_))),
            path: o.path,
            method: o.method,
            headers: vec![],
            body: RefCell::new(body),
            upgrade: o.upgrade.filter(|u| !u.is_empty()),
            headers_timeout: o.headers_timeout,
            body_timeout: o.body_timeout,
            reset: o.reset,
            host: None,
            content_length: None,
            servername: None,
            completed: Cell::new(false),
            aborted: Cell::new(false),
            abort: RefCell::default(),
            handler,
        };
        for (name, value) in o.headers.entries() {
            this.header(name, value)?;
        }
        this.servername = o.servername.filter(|s| !s.is_empty()).or_else(|| server_name(this.host.as_deref()));
        Ok(Rc::new(this))
    }
    /// `processHeader`.
    fn header(&mut self, key: String, value: HeaderValue) -> Result<()> {
        let name = key.to_lowercase();
        if !is_http_token(&name) {
            return Err(invalid_argument("invalid header key"));
        }
        if value.values().any(has_invalid_header_char) {
            return Err(invalid_argument(format!("invalid {key} header")));
        }
        match name.as_str() {
            "host" => {
                if self.host.is_some() {
                    return Err(invalid_argument("duplicate host header"));
                }
                let Some(host) = value.as_str() else { return Err(invalid_argument("invalid host header")) };
                self.host = Some(host.to_string());
            }
            "content-length" => {
                if self.content_length.is_some() {
                    return Err(invalid_argument("duplicate content-length header"));
                }
                let digits = value.as_str().filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
                let Some(n) = digits.and_then(|v| v.parse().ok()) else { return Err(invalid_argument("invalid content-length header")) };
                self.content_length = Some(n);
            }
            "transfer-encoding" | "keep-alive" | "upgrade" => return Err(invalid_argument(format!("invalid {name} header"))),
            "connection" => {
                let Some(text) = value.as_str() else { return Err(invalid_argument("invalid connection header")) };
                for token in text.to_lowercase().split(',').map(str::trim) {
                    if !is_http_token(token) {
                        return Err(invalid_argument("invalid connection header"));
                    }
                    if token == "close" {
                        self.reset = Some(true);
                    }
                }
            }
            "expect" => return Err(errors::not_supported("expect header not supported")),
            _ => self.headers.push((key, value)),
        }
        Ok(())
    }
    fn abort(&self, error: Error) {
        let abort = self.abort.borrow().clone();
        if let Some(f) = abort {
            f(Some(error));
        }
    }
    pub fn on_connect(&self, abort: &Abort) {
        *self.abort.borrow_mut() = Some(abort.clone());
        self.handler.on_connect(abort.clone());
    }
    pub fn on_body_sent(&self, chunk: &Bytes) {
        self.handler.on_body_sent(chunk);
    }
    pub fn on_request_sent(&self) {
        self.handler.on_request_sent();
    }
    pub fn on_response_started(&self) {
        self.handler.on_response_started();
    }
    pub fn on_headers(&self, status: u16, headers: &[String], resume: Resume, text: &str) -> bool {
        self.handler.on_headers(status, headers, resume, text).unwrap_or_else(|e| {
            self.abort(e);
            true
        })
    }
    pub fn on_data(&self, chunk: Bytes) -> bool {
        self.handler.on_data(chunk)
    }
    pub fn on_upgrade(&self, status: u16, headers: &[String], socket: Socket) -> Result<()> {
        self.handler.on_upgrade(status, headers, socket)?;
        if !self.aborted.get() {
            self.completed.set(true);
        }
        self.release();
        Ok(())
    }
    pub fn on_complete(&self, trailers: &[String]) {
        self.completed.set(true);
        self.release();
        self.handler.on_complete(trailers);
    }
    pub fn on_error(&self, error: Error) {
        if !self.aborted.replace(true) {
            self.release();
            self.handler.on_error(error);
        }
    }
    /// What it held is not needed any more.
    fn release(&self) {
        let old = (self.abort.take(), self.body.take());
        drop(old);
    }
}
