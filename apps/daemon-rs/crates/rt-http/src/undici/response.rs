//! `undici.request` (`lib/api/api-request.js`, `readable.js`).
use super::base::immediate;
use super::client::parse_url;
use super::errors;
use super::request::{Abort, DispatchBody, DispatchOptions, Handler, Resume};
use super::{Dispatcher, get_global_dispatcher};
use crate::common::{HeaderValue, HeadersInit, HttpHeaders, as_utf8};
use bytes::Bytes;
use rt_core::abort::AbortSignal;
use rt_core::{Deferred, Error, Promise, Result, next_tick};
use rt_fs::stream::{AnyStream, Readable, ReadableOptions, Stream};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// The options of [`request`].
#[derive(Default)]
pub struct RequestOptions {
    /// The global one by default.
    pub dispatcher: Option<Dispatcher>,
    /// GET, or PUT with a body, by default.
    pub method: Option<String>,
    pub headers: HeadersInit,
    pub body: Option<DispatchBody>,
    pub signal: Option<AbortSignal>,
    pub headers_timeout: Option<i64>,
    pub body_timeout: Option<i64>,
    /// `reset: true`: closes the connection after it.
    pub reset: Option<bool>,
    /// Buffered bytes of the body; 65536 by default.
    pub high_water_mark: Option<usize>,
}

/// `Dispatcher.ResponseData`.
#[derive(Clone)]
pub struct ResponseData {
    pub status_code: u16,
    /// Names in lower case; a repeated one is a list.
    pub headers: HttpHeaders,
    pub body: BodyReadable,
    trailers: Rc<RefCell<HttpHeaders>>,
}
impl ResponseData {
    /// `trailers`: filled once the body ended.
    pub fn trailers(&self) -> HttpHeaders {
        self.trailers.borrow().clone()
    }
}
impl std::fmt::Debug for ResponseData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseData").field("status_code", &self.status_code).field("headers", &self.headers).finish_non_exhaustive()
    }
}

/// `parseHeaders(rawHeaders)`: values are UTF-8 here.
pub(super) fn parse_headers(raw: &[String], into: &mut HttpHeaders) {
    for pair in raw.chunks_exact(2) {
        let value = as_utf8(&pair[1]);
        match into.0.entry(pair[0].to_lowercase()) {
            indexmap::map::Entry::Vacant(e) => {
                e.insert(HeaderValue::One(value));
            }
            indexmap::map::Entry::Occupied(mut e) => {
                let new = match e.get() {
                    // An empty value does not count as one.
                    HeaderValue::One(v) if v.is_empty() => HeaderValue::One(value),
                    HeaderValue::One(v) => HeaderValue::Many(vec![v.clone(), value]),
                    HeaderValue::Many(v) => HeaderValue::Many(v.iter().cloned().chain([value]).collect()),
                };
                e.insert(new);
            }
        }
    }
    // https://github.com/nodejs/undici: such a file name is Latin-1.
    if into.has("content-length")
        && let Some(v) = into.get("content-disposition")
    {
        let text: String = v.bytes().map(char::from).collect();
        into.set("content-disposition", text);
    }
}

/// The body of [`ResponseData`]: a [`Readable`]. Destroying it before its end aborts the request, and is an
/// `error` (`Request aborted`) like any other.
#[derive(Clone)]
pub struct BodyReadable(Readable);
impl Deref for BodyReadable {
    type Target = Readable;
    fn deref(&self) -> &Readable {
        &self.0
    }
}
impl AnyStream for BodyReadable {
    fn stream(&self) -> Stream {
        self.0.stream()
    }
}
impl From<BodyReadable> for Readable {
    fn from(b: BodyReadable) -> Self {
        b.0
    }
}
impl BodyReadable {
    fn new(resume: Resume, abort: Abort, high_water_mark: Option<usize>) -> Self {
        let options = ReadableOptions::new()
            .high_water_mark(high_water_mark.unwrap_or(64 * 1024))
            .read(move |_, _| resume())
            .destroy(move |this, error, done| {
                let error = error.or_else(|| (!this.readable_ended()).then(errors::request_aborted));
                if error.is_some() {
                    abort(None);
                }
                // Whoever just got the body can still listen for its error.
                immediate(move || done.call(error));
            });
        Self(Readable::new(options))
    }
    async fn consume(&self) -> Result<Vec<u8>> {
        if self.readable_did_read() || self.destroyed() {
            return Err(self.errored().unwrap_or_else(|| Error::type_error("unusable")));
        }
        self.collect_bytes().await
    }
    /// `body.text()`.
    pub async fn text(&self) -> Result<String> {
        let bytes = self.consume().await?;
        Ok(String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned())
    }
    /// `body.json()`.
    pub async fn json(&self) -> Result<Value> {
        rt_js::json::parse(&self.text().await?)
    }
    /// `body.json()` as a `T`.
    pub async fn json_as<T: DeserializeOwned>(&self) -> Result<T> {
        rt_js::json::parse_as(&self.text().await?)
    }
    /// `body.bytes()`, `body.arrayBuffer()`.
    pub async fn bytes(&self) -> Result<Vec<u8>> {
        self.consume().await
    }
    /// `body.dump({ limit })`: reads what is left, at most `limit` bytes (128 KiB by default), to use the connection again.
    pub async fn dump(&self, limit: Option<usize>) -> Result<()> {
        let left = Rc::new(Cell::new(limit.unwrap_or(128 * 1024) as i64));
        if self.closed() {
            return Ok(());
        }
        let done = Deferred::new();
        let d = done.clone();
        self.on_close(move || {
            d.resolve(());
        });
        self.on_error(|_| {});
        let this = self.downgrade();
        self.on_data(move |chunk| {
            left.set(left.get() - chunk.len() as i64);
            if left.get() <= 0
                && let Some(s) = this.upgrade()
            {
                s.destroy();
            }
        });
        self.resume();
        done.promise().await;
        Ok(())
    }
}

struct RequestHandler {
    answer: Deferred<Result<ResponseData>>,
    abort: RefCell<Option<Abort>>,
    body: RefCell<Option<BodyReadable>>,
    trailers: Rc<RefCell<HttpHeaders>>,
    reason: RefCell<Option<Error>>,
    signal: Option<AbortSignal>,
    listener: Cell<Option<u64>>,
    high_water_mark: Option<usize>,
}
impl RequestHandler {
    fn stop_listening(&self) {
        if let (Some(s), Some(id)) = (&self.signal, self.listener.take()) {
            s.off(id);
        }
    }
}
impl Handler for RequestHandler {
    fn on_connect(&self, abort: Abort) {
        let reason = self.reason.borrow().clone();
        match reason {
            Some(e) => abort(Some(e)),
            None => *self.abort.borrow_mut() = Some(abort),
        }
    }
    fn on_headers(&self, status: u16, raw: &[String], resume: Resume, _: &str) -> Result<bool> {
        if status < 200 {
            return Ok(true);
        }
        let mut headers = HttpHeaders::new();
        parse_headers(raw, &mut headers);
        let abort = self.abort.borrow().clone().unwrap_or_else(|| Rc::new(|_| {}));
        let body = BodyReadable::new(resume, abort, self.high_water_mark);
        if let (Some(s), Some(id)) = (self.signal.clone(), self.listener.get()) {
            body.on_close(move || s.off(id));
        }
        *self.body.borrow_mut() = Some(body.clone());
        self.answer.resolve(Ok(ResponseData { status_code: status, headers, body, trailers: self.trailers.clone() }));
        Ok(true)
    }
    fn on_data(&self, chunk: Bytes) -> bool {
        let body = self.body.borrow().clone();
        body.is_none_or(|b| b.push(chunk))
    }
    fn on_complete(&self, trailers: &[String]) {
        parse_headers(trailers, &mut self.trailers.borrow_mut());
        let body = self.body.borrow().clone();
        if let Some(b) = body {
            b.push_eof();
        }
    }
    fn on_error(&self, error: Error) {
        let (answer, e) = (self.answer.clone(), error.clone());
        if !answer.is_settled() {
            next_tick(move || {
                answer.reject(e);
            });
        }
        if let Some(b) = self.body.take() {
            next_tick(move || {
                if !b.destroyed() {
                    b.destroy_with(error);
                }
            });
        }
        self.stop_listening();
    }
}

/// `undici.request(url, options)`: the answer's head at once, its body as it comes. Redirects are answers like any other.
/// It runs whether or not it is awaited.
pub fn request(url: impl ToString, options: RequestOptions) -> Promise<Result<ResponseData>> {
    let url = match parse_url(&url.to_string()) {
        Ok(u) => u,
        Err(e) => return Promise::resolved(Err(e)),
    };
    let answer = Deferred::new();
    let handler = Rc::new(RequestHandler {
        answer: answer.clone(),
        abort: RefCell::default(),
        body: RefCell::default(),
        trailers: Rc::default(),
        reason: RefCell::default(),
        signal: options.signal,
        listener: Cell::new(None),
        high_water_mark: options.high_water_mark,
    });
    if let Some(signal) = &handler.signal {
        if let Some(reason) = signal.reason() {
            *handler.reason.borrow_mut() = Some(reason);
        } else {
            let h = Rc::downgrade(&handler);
            let id = signal.on_abort(move |reason| {
                let Some(h) = h.upgrade() else { return };
                *h.reason.borrow_mut() = Some(reason.clone());
                h.listener.set(None);
                let (body, abort) = (h.body.borrow().clone(), h.abort.borrow().clone());
                if let Some(b) = body {
                    b.on_error(|_| {});
                    if !b.destroyed() {
                        b.destroy_with(reason.clone());
                    }
                } else if let Some(abort) = abort {
                    abort(Some(reason.clone()));
                }
            });
            handler.listener.set(Some(id));
        }
    }
    let sends = options.body.as_ref().is_some_and(|b| !matches!(b, DispatchBody::Bytes(b) if b.is_empty()));
    let method = options.method.unwrap_or_else(|| if sends { "PUT" } else { "GET" }.into());
    let dispatcher = options.dispatcher.unwrap_or_else(get_global_dispatcher);
    let options = DispatchOptions {
        origin: url.origin(),
        path: format!("{}{}", url.pathname(), url.search()),
        method,
        headers: options.headers,
        body: options.body,
        headers_timeout: options.headers_timeout,
        body_timeout: options.body_timeout,
        reset: options.reset,
        ..Default::default()
    };
    dispatcher.dispatch(options, handler);
    answer.promise()
}
