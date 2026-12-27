//! `fetch`, `Headers`, `Request`, `Response` as Node 24 has them (`lib/web/fetch` of undici 7.30).
//!
//! CORS, referrers, integrity, caches and `blob:` URLs are not in it: they do nothing in Node or nothing asks for them.
mod body;
mod data_url;
mod headers;
mod request;
mod response;

pub use crate::web_stream::{Chunks, Controller, ReadableStream, Reader, UnderlyingSource};
pub use body::BodyInit;
pub use headers::Headers;
pub use request::{Redirect, Request, RequestInit};
pub use response::{Response, ResponseInit};

use crate::common::{HeadersInit, as_utf8};
use crate::undici::{Abort, DispatchBody, DispatchOptions, Dispatcher, Handler, Resume, get_global_dispatcher};
use body::Body;
use bytes::Bytes;
use futures::StreamExt;
use futures::future::LocalBoxFuture;
use futures::stream::LocalBoxStream;
use response::{Inner, NULL_BODY, REDIRECT};
use rt_core::time::set_timeout;
use rt_core::{Deferred, Error, Promise, Result, spawn};
use rt_fs::stream::{Readable, ReadableOptions};
use rt_js::url::Url;
use rt_zlib::{self as zlib, ZlibOptions, constants};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// `typeof fetch`, as it is injected: `(url, init) => Promise<Response>`.
pub type FetchFn = Rc<dyn Fn(String, RequestInit) -> LocalBoxFuture<'static, Result<Response>>>;
/// `async (url, init) => …` as a [`FetchFn`]: a fake one for a test.
pub fn fetch_fn<F: Future<Output = Result<Response>> + 'static>(f: impl Fn(String, RequestInit) -> F + 'static) -> FetchFn {
    Rc::new(move |url, init| Box::pin(f(url, init)))
}
/// `globalThis.fetch` as a value: [`fetch`], whatever replaces it by then.
pub fn global_fetch() -> FetchFn {
    Rc::new(|url, init| Box::pin(fetch(url, init)))
}

thread_local! {
    static OVERRIDES: RefCell<Vec<(u64, FetchFn)>> = const { RefCell::new(vec![]) };
}
/// Puts back the `fetch` that [`override_fetch`] replaced, once dropped.
#[must_use = "the override ends when this is dropped"]
pub struct FetchOverrideGuard(u64);
impl Drop for FetchOverrideGuard {
    fn drop(&mut self) {
        let _ = OVERRIDES.try_with(|o| o.borrow_mut().retain(|(id, _)| *id != self.0));
    }
}
/// `globalThis.fetch = f`, `t.mock.method(globalThis, "fetch", f)`: every [`fetch`] on this thread is `f`, the last one given,
/// until the guard is dropped.
pub fn override_fetch(f: FetchFn) -> FetchOverrideGuard {
    thread_local!(static NEXT: Cell<u64> = const { Cell::new(0) });
    let id = NEXT.replace(NEXT.get() + 1);
    OVERRIDES.with_borrow_mut(|o| o.push((id, f)));
    FetchOverrideGuard(id)
}

/// `fetch(url, init)`: `init` may be `()`. It runs at once, awaited or not. No answer is `TypeError: fetch failed` with
/// the reason as its `cause`; an aborted signal is its own reason.
pub fn fetch(url: impl ToString, init: impl Into<RequestInit>) -> Promise<Result<Response>> {
    let (url, init) = (url.to_string(), init.into());
    match OVERRIDES.with_borrow(|o| o.last().map(|(_, f)| f.clone())) {
        Some(f) => spawn(f(url, init)),
        None => fetch_original(url, init),
    }
}
/// [`fetch`] whatever [`override_fetch`] put in its place.
pub fn fetch_original(url: impl ToString, init: impl Into<RequestInit>) -> Promise<Result<Response>> {
    match Request::new(url, init) {
        Ok(r) => fetch_request(&r),
        Err(e) => refused(e),
    }
}
/// A rejection of `fetch`: Node gives it a stack without frames.
fn refused(error: Error) -> Promise<Result<Response>> {
    error.drop_frames();
    Promise::resolved(Err(error))
}
/// `fetch(request)`.
pub fn fetch_request(request: &Request) -> Promise<Result<Response>> {
    let answer = Deferred::new();
    let r = &request.0;
    let stream = r.body.borrow().clone();
    if let Some(reason) = r.signal.reason() {
        cancel(stream.as_ref(), &reason);
        return refused(reason);
    }
    let run = Rc::new(Run {
        dispatcher: r.dispatcher.clone().unwrap_or_else(get_global_dispatcher),
        own: r.dispatcher.is_none(),
        state: Cell::default(),
        reason: RefCell::default(),
        aborts: RefCell::default(),
        requests: Cell::default(),
        controller: RefCell::default(),
        over: RefCell::default(),
    });
    let (a, c) = (answer.clone(), run.clone());
    let listener = r.signal.on_abort(move |reason| {
        c.abort(Some(reason.clone()));
        reason.drop_frames();
        a.reject(reason.clone());
        cancel(stream.as_ref(), reason);
    });
    let signal = r.signal.clone();
    *run.over.borrow_mut() = Some(Box::new(move || signal.off(listener)));
    let task = Task {
        run: run.clone(),
        method: r.method.clone(),
        headers: r.headers.clone(),
        body: r.body.borrow().clone().map(|stream| Body { stream, source: r.source.clone() }),
        redirect: r.redirect,
        urls: vec![r.url.clone()],
        cors: false,
    };
    let a = answer.clone();
    spawn(async move {
        let result = task.main().await;
        let failed = result.is_err();
        let result = result.map_err(|e| match e {
            Failure::Aborted => run.reason.borrow().clone().unwrap_or_else(aborted),
            Failure::Because(e) => Error::type_error("fetch failed").with_cause(e),
        });
        if failed || result.as_ref().is_ok_and(|r| r.0.body.borrow().is_none()) {
            run.over();
        }
        if let Err(error) = &result {
            error.drop_frames();
        }
        a.resolve(result);
    })
    .detach();
    answer.promise()
}
fn cancel(stream: Option<&ReadableStream>, reason: &Error) {
    if let Some(s) = stream {
        s.cancel(Some(reason.clone())).detach();
    }
}
/// `new DOMException("The operation was aborted.", "AbortError")`.
fn aborted() -> Error {
    Error::dom_exception("AbortError", "The operation was aborted.").with_code("ABORT_ERR")
}

/// Why there is no response: `makeNetworkError(reason)`.
enum Failure {
    /// The run was aborted; it has the reason.
    Aborted,
    Because(Error),
}
impl Failure {
    fn because(text: &str) -> Self {
        Self::Because(Error::new(text))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ongoing,
    Terminated,
    Aborted,
}
/// `class Fetch`: one call of `fetch`, however many connections it goes over.
struct Run {
    dispatcher: Dispatcher,
    /// Nobody gave the dispatcher: it is Node's own.
    own: bool,
    state: Cell<State>,
    /// `serializedAbortReason`.
    reason: RefCell<Option<Error>>,
    /// The requests that are not over, by number.
    aborts: RefCell<Vec<(u64, Abort)>>,
    requests: Cell<u64>,
    /// The body of the response.
    controller: RefCell<Option<Controller>>,
    /// Stops listening to the signal.
    over: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl Run {
    fn terminate(&self, error: Option<Error>) {
        if self.state.get() == State::Ongoing {
            self.state.set(State::Terminated);
            self.end(error);
        }
    }
    fn abort(&self, error: Option<Error>) {
        if self.state.get() == State::Ongoing {
            self.state.set(State::Aborted);
            let error = error.unwrap_or_else(aborted);
            *self.reason.borrow_mut() = Some(error.clone());
            self.end(Some(error));
        }
    }
    fn end(&self, error: Option<Error>) {
        for (_, abort) in self.aborts.take() {
            abort(Some(error.clone().unwrap_or_else(aborted)));
        }
        let controller = self.controller.borrow().clone();
        if let Some(c) = controller {
            c.error(if self.state.get() == State::Aborted {
                error.unwrap_or_else(aborted)
            } else {
                let e = Error::type_error("terminated");
                match error {
                    Some(cause) => e.with_cause(cause),
                    None => e,
                }
            });
        }
        self.over();
    }
    fn over(&self) {
        let f = self.over.take();
        if let Some(f) = f {
            f();
        }
    }
}

/// A request on its way, changed by each redirect.
struct Task {
    run: Rc<Run>,
    method: String,
    headers: Headers,
    body: Option<Body>,
    redirect: Redirect,
    urls: Vec<Url>,
    /// `responseTainting`: it was sent to another origin once.
    cors: bool,
}
/// Headers that speak of a body.
const BODY_HEADERS: [&str; 5] = ["content-encoding", "content-language", "content-location", "content-type", "content-length"];
#[rustfmt::skip]
const BAD_PORTS: &[u16] = &[
    1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123,
    135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995,
    1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669, 6679, 6697, 10080,
];
fn over_http(url: &Url) -> bool {
    matches!(url.protocol(), "http:" | "https:")
}
impl Task {
    fn url(&self) -> &Url {
        // There is always the first one.
        self.urls.last().unwrap_or(&self.urls[0])
    }
    /// `mainFetch`, once for each redirect.
    async fn main(mut self) -> std::result::Result<Response, Failure> {
        if !self.headers.has("accept") {
            self.headers.add("accept", "*/*");
        }
        if !self.headers.has("accept-language") {
            self.headers.add("accept-language", "*");
        }
        loop {
            let url = self.url().clone();
            if over_http(&url) && url.port().parse().is_ok_and(|p| BAD_PORTS.contains(&p)) {
                return Err(Failure::because("bad port"));
            }
            if self.cors || url.origin() != self.urls[0].origin() {
                self.cors = true;
            }
            match url.protocol() {
                "http:" | "https:" => {}
                "about:" => return Err(Failure::because("about scheme is not supported")),
                "file:" => return Err(Failure::because("not implemented... yet...")),
                "blob:" => return Err(Failure::because("invalid method")),
                "data:" => return self.data(&url),
                _ => return Err(Failure::because("unknown scheme")),
            }
            let answer = self.http().await?;
            if !REDIRECT.contains(&answer.status) || self.redirect == Redirect::Manual {
                return Ok(self.response(answer));
            }
            if self.redirect == Redirect::Error {
                return Err(Failure::because("unexpected redirect"));
            }
            if !self.follow(&answer)? {
                return Ok(self.response(answer));
            }
        }
    }
    fn data(&self, url: &Url) -> std::result::Result<Response, Failure> {
        let (kind, bytes) = data_url::read(url).ok_or_else(|| Failure::because("failed to fetch the data URL"))?;
        let mut headers = Headers::default();
        headers.add("Content-Type", &kind);
        headers.immutable = true;
        Ok(Response::of(Inner {
            kind: "basic",
            status: 200,
            status_text: "OK".into(),
            headers,
            urls: self.urls.clone(),
            body: RefCell::new(Some(Body::of(bytes.into()).stream).filter(|_| self.method != "HEAD")),
        }))
    }
    fn response(self, answer: Answer) -> Response {
        let mut headers = answer.headers;
        headers.immutable = true;
        Response::of(Inner {
            kind: if self.cors { "cors" } else { "basic" },
            status: answer.status,
            status_text: answer.status_text,
            headers,
            urls: self.urls,
            body: RefCell::new(answer.body),
        })
    }
    /// `httpRedirectFetch`: whether there is somewhere to go.
    fn follow(&mut self, answer: &Answer) -> std::result::Result<bool, Failure> {
        let from = self.url().clone();
        let Some(location) = answer.headers.get("location") else { return Ok(false) };
        let location = if location.bytes().all(|b| (0x20..=0x7e).contains(&b)) { location.to_string() } else { as_utf8(location) };
        let mut to = Url::parse_with_base(&location, from.href()).map_err(Failure::Because)?;
        if to.hash().is_empty() {
            to.set_hash(from.hash());
        }
        if !over_http(&to) {
            return Err(Failure::because("URL scheme must be a HTTP(S) scheme"));
        }
        if self.urls.len() > 20 {
            return Err(Failure::because("redirect count exceeded"));
        }
        if !to.username().is_empty() || !to.password().is_empty() {
            if to.origin() != self.urls[0].origin() {
                return Err(Failure::because("cross origin not allowed for request mode \"cors\""));
            }
            if self.cors {
                return Err(Failure::because("URL cannot contain credentials for request mode \"cors\""));
            }
        }
        if answer.status != 303 && self.body.as_ref().is_some_and(|b| b.source.is_none()) {
            return Err(Failure::because(""));
        }
        let get = match answer.status {
            301 | 302 => self.method == "POST",
            303 => self.method != "GET" && self.method != "HEAD",
            _ => false,
        };
        if get {
            self.method = "GET".into();
            self.body = None;
            BODY_HEADERS.iter().for_each(|h| self.headers.take(h));
        }
        if to.origin() != from.origin() {
            ["authorization", "proxy-authorization", "cookie", "host"].iter().for_each(|h| self.headers.take(h));
        }
        self.urls.push(to);
        Ok(true)
    }
    /// `httpNetworkOrCacheFetch`'s headers: the caller's and those that are always there.
    fn headers(&self) -> HeadersInit {
        let mut h = self.headers.clone();
        let length = match &self.body {
            Some(b) => b.source.as_ref().map(Bytes::len),
            None => matches!(self.method.as_str(), "POST" | "PUT").then_some(0),
        };
        if let Some(n) = length
            && !h.has("content-length")
        {
            h.add("content-length", &n.to_string());
        }
        h.put("sec-fetch-mode", "cors");
        let mut default = |name: &str, value: &str| {
            if !h.has(name) {
                h.add(name, value);
            }
        };
        default("user-agent", "node");
        if ["if-modified-since", "if-none-match", "if-unmodified-since", "if-match", "if-range"].iter().any(|n| self.headers.has(n)) {
            default("pragma", "no-cache");
            default("cache-control", "no-cache");
        }
        if self.headers.has("range") {
            h.add("accept-encoding", "identity");
        } else if !h.has("accept-encoding") {
            h.add("accept-encoding", if self.url().protocol() == "https:" { "br, gzip, deflate" } else { "gzip, deflate" });
        }
        h.take("host");
        h.sent()
    }
    /// `httpNetworkOrCacheFetch`.
    async fn http(&self) -> std::result::Result<Answer, Failure> {
        let mut again = false;
        loop {
            let (answer, abort) = self.send().await?;
            match answer.status {
                // No window to ask in.
                407 => return Err(Failure::because("")),
                421 if !again && self.body.as_ref().is_none_or(|b| b.source.is_some()) => {
                    again = true;
                    abort();
                }
                _ => return Ok(answer),
            }
        }
    }
    /// `httpNetworkFetch`: the head of an answer, and what gives up on the request.
    async fn send(&self) -> std::result::Result<(Answer, Box<dyn FnOnce()>), Failure> {
        let run = &self.run;
        let url = self.url();
        let answer = Deferred::new();
        run.requests.set(run.requests.get() + 1);
        let handler = Rc::new(Exchange {
            id: run.requests.get(),
            run: run.clone(),
            head: self.method == "HEAD",
            follow: self.redirect == Redirect::Follow,
            answer: answer.clone(),
            abort: RefCell::default(),
            body: RefCell::default(),
            received: Cell::new(0),
            ended: Cell::new(false),
            given_up: Cell::new(false),
        });
        let query = if url.search().is_empty() && response::without_fragment(url).ends_with('?') { "?" } else { url.search() };
        let options = DispatchOptions {
            origin: url.origin(),
            path: format!("{}{query}", url.pathname()),
            method: self.method.clone(),
            headers: self.headers(),
            body: self.body.as_ref().map(|b| match &b.source {
                Some(bytes) => DispatchBody::Bytes(bytes.clone()),
                None => DispatchBody::stream(b.stream.iter()),
            }),
            ..Default::default()
        };
        run.dispatcher.dispatch(options, Rc::new(handler.clone()));
        let answer = answer.promise().await.map_err(|e| match run.state.get() {
            State::Aborted => Failure::Aborted,
            _ if e.name() == "AbortError" => Failure::Because(Error::named("Error", "Request was cancelled.").with_cause(e)),
            _ => Failure::Because(e),
        })?;
        Ok((answer, Box::new(move || handler.give_up())))
    }
}

/// The head of an answer, its body as the caller will read it.
#[derive(Clone)]
struct Answer {
    status: u16,
    status_text: String,
    headers: Headers,
    body: Option<ReadableStream>,
}
/// The handler of one request.
struct Exchange {
    id: u64,
    run: Rc<Run>,
    head: bool,
    follow: bool,
    answer: Deferred<Result<Answer>>,
    abort: RefCell<Option<Abort>>,
    /// Where the body goes, undecoded; nowhere when nobody will read it.
    body: RefCell<Option<Readable>>,
    received: Cell<usize>,
    ended: Cell<bool>,
    given_up: Cell<bool>,
}
impl Exchange {
    fn over(&self) {
        self.run.aborts.borrow_mut().retain(|(id, _)| *id != self.id);
    }
    fn give_up(&self) {
        self.given_up.set(true);
        let abort = self.abort.borrow().clone();
        if let Some(abort) = abort {
            abort(Some(aborted()));
        }
    }
    /// The body the caller reads: `chunks` one at a time, as it asks for them.
    fn stream(self: &Rc<Self>, chunks: LocalBoxStream<'static, Result<Bytes>>) -> ReadableStream {
        let chunks = Rc::new(RefCell::new(Some(chunks)));
        let (source, this) = (chunks.clone(), self.clone());
        let pull = move |c: &Controller| {
            let (source, this, c) = (source.clone(), this.clone(), c.clone());
            async move {
                let Some(mut chunks) = source.take() else { return Ok(()) };
                loop {
                    match chunks.next().await {
                        Some(Ok(chunk)) if chunk.is_empty() => {}
                        Some(Ok(chunk)) => {
                            if c.readable() {
                                *source.borrow_mut() = Some(chunks);
                                c.enqueue(chunk)?;
                            }
                            return Ok(());
                        }
                        // An empty body is no error, whatever its coding makes of that.
                        Some(Err(e)) if !(this.ended.get() && this.received.get() == 0) => {
                            this.run.terminate(Some(e));
                            return Ok(());
                        }
                        _ => {
                            if c.readable() {
                                c.close()?;
                            }
                            this.run.over();
                            return Ok(());
                        }
                    }
                }
            }
        };
        let run = self.run.clone();
        let cancel = move |reason| {
            run.abort(reason);
            drop(chunks.take());
        };
        let (stream, controller) = ReadableStream::with_controller(UnderlyingSource::new().bytes().pull_async(pull).cancel(cancel));
        *self.run.controller.borrow_mut() = Some(controller.clone());
        let run = self.run.clone();
        stream.when_abandoned(move || {
            // Node's garbage collector gets there some time later; a body that is short is all here by then.
            let timer = set_timeout(1000, move || {
                if controller.readable() {
                    run.abort(None);
                }
            });
            timer.unref();
        });
        stream
    }
}
/// On the `Rc`, for the body holds on to it.
impl Handler for Rc<Exchange> {
    fn on_connect(&self, abort: Abort) {
        if self.run.state.get() != State::Ongoing {
            abort(Some(aborted()));
            return;
        }
        *self.abort.borrow_mut() = Some(abort.clone());
        self.run.aborts.borrow_mut().push((self.id, abort));
    }
    fn on_headers(&self, status: u16, raw: &[String], resume: Resume, status_text: &str) -> Result<bool> {
        if status < 200 {
            return Ok(true);
        }
        let mut headers = Headers::default();
        for pair in raw.chunks_exact(2) {
            headers.add(&pair[0].to_lowercase(), &pair[1]);
        }
        let going = self.follow && REDIRECT.contains(&status) && headers.get("location").is_some_and(|l| !l.is_empty());
        let mut answer = Answer { status, status_text: status_text.to_string(), headers, body: None };
        if self.head || NULL_BODY.contains(&status) || going {
            self.answer.resolve(Ok(answer));
            return Ok(true);
        }
        let codings = answer.headers.get("content-encoding").unwrap_or_default().to_lowercase();
        let codings: Vec<&str> = if codings.is_empty() { vec![] } else { codings.split(',').map(str::trim).collect() };
        if codings.len() > 5 {
            return Err(Error::new(format!("too many content-encodings in response: {}, maximum allowed is 5", codings.len())));
        }
        let body = Readable::new(ReadableOptions::new().read(move |_, _| resume()));
        body.on_error(|_| {});
        let mut chunks: LocalBoxStream<'static, Result<Bytes>> = Box::pin(body.iter());
        if codings.iter().all(|c| matches!(*c, "gzip" | "x-gzip" | "deflate" | "br" | "zstd")) {
            for coding in codings.iter().rev() {
                chunks = decoded(coding, chunks)?;
            }
        }
        *self.body.borrow_mut() = Some(body);
        answer.body = Some(self.stream(chunks));
        self.answer.resolve(Ok(answer));
        Ok(true)
    }
    fn on_data(&self, chunk: Bytes) -> bool {
        self.received.set(self.received.get() + chunk.len());
        let body = self.body.borrow().clone();
        body.is_none_or(|b| b.push(chunk))
    }
    fn on_complete(&self, _: &[String]) {
        self.over();
        self.ended.set(true);
        let body = self.body.borrow().clone();
        if let Some(b) = body {
            b.push_eof();
        }
    }
    fn on_error(&self, error: Error) {
        self.over();
        if self.given_up.get() {
            return;
        }
        // The parser errors of Node's own undici have lost their code; the npm package's have it.
        let error = if self.run.own && error.name() == "HTTPParserError" { Error::named("HTTPParserError", error.message()) } else { error };
        let body = self.body.borrow().clone();
        if let Some(b) = body {
            b.destroy_with(error.clone());
        }
        self.answer.reject(error.clone());
        self.run.terminate(Some(error));
    }
}
/// A decoder over `chunks`. An end that comes too early is an end.
fn decoded(coding: &str, chunks: LocalBoxStream<'static, Result<Bytes>>) -> Result<LocalBoxStream<'static, Result<Bytes>>> {
    let flush = |flush, finish| ZlibOptions { flush: Some(flush), finish_flush: Some(finish), ..Default::default() };
    let sync = flush(constants::Z_SYNC_FLUSH, constants::Z_SYNC_FLUSH);
    Ok(match coding {
        "br" => zlib::create_brotli_decompress(flush(constants::BROTLI_OPERATION_FLUSH, constants::BROTLI_OPERATION_FLUSH))?.pipe(chunks),
        "zstd" => zlib::create_zstd_decompress(flush(constants::ZSTD_e_continue, constants::ZSTD_e_end))?.pipe(chunks),
        "deflate" => Box::pin(inflated(chunks, sync)),
        _ => zlib::create_gunzip(sync)?.pipe(chunks),
    })
}
/// `createInflate`: zlib or raw by the first byte.
fn inflated(mut chunks: LocalBoxStream<'static, Result<Bytes>>, options: ZlibOptions) -> impl futures::Stream<Item = Result<Bytes>> {
    futures::stream::once(async move {
        let mut first = None;
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if !chunk.is_empty() {
                first = Some(chunk);
                break;
            }
        }
        let Some(first) = first else { return Ok(futures::stream::empty().boxed_local()) };
        let zlib = if first[0] & 0x0f == 8 { zlib::create_inflate(options)? } else { zlib::create_inflate_raw(options)? };
        Ok(zlib.pipe(futures::stream::iter([Ok(first)]).chain(chunks)))
    })
    .flat_map(|inner: Result<LocalBoxStream<'static, Result<Bytes>>>| inner.unwrap_or_else(|e| futures::stream::iter([Err(e)]).boxed_local()))
}
