//! `http.IncomingMessage`: a request a server received, or the response to a client's.
use crate::common::{HeaderValue, HttpHeaders, conn_reset};
use crate::socket::{Socket, read_start};
use rt_core::abort::{AbortController, AbortSignal};
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, next_tick};
use rt_fs::stream::{AnyStream, Callback, FinishedOptions, Readable, ReadableOptions, Stream, WeakStream, finished_cb};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};

pub(crate) struct Inner {
    pub socket: RefCell<Option<Socket>>,
    pub version: Cell<(u8, u8)>,
    pub complete: Cell<bool>,
    raw_headers: RefCell<Rc<Vec<String>>>,
    headers: RefCell<Option<Rc<HttpHeaders>>>,
    raw_trailers: RefCell<Rc<Vec<String>>>,
    trailers: RefCell<Option<Rc<HttpHeaders>>>,
    pub join_duplicate_headers: Cell<bool>,
    pub aborted: Cell<bool>,
    pub upgrade: Cell<bool>,
    url: RefCell<String>,
    method: RefCell<Option<String>>,
    status_code: Cell<u16>,
    status_message: RefCell<String>,
    pub consuming: Cell<bool>,
    dumped: Cell<bool>,
    /// `kSkipPendingData`: what still comes on the connection is not for this message.
    pub skip_pending: Cell<bool>,
    on_aborted: Emitter<()>,
    pub on_timeout: Emitter<()>,
    controller: RefCell<Option<AbortController>>,
    abort_listener: RefCell<Option<Subscription>>,
    abort_detached: Cell<bool>,
}

/// `http.IncomingMessage`. It derefs to its [`Readable`] body: `for await`, `pipe`, `on("data")`, … are there.
#[derive(Clone)]
pub struct IncomingMessage {
    body: Readable,
    pub(crate) i: Rc<Inner>,
}
#[derive(Clone)]
pub struct WeakIncoming(WeakStream<Readable>, Weak<Inner>);
impl WeakIncoming {
    pub fn upgrade(&self) -> Option<IncomingMessage> {
        Some(IncomingMessage { body: self.0.upgrade()?, i: self.1.upgrade()? })
    }
}
impl Deref for IncomingMessage {
    type Target = Readable;
    fn deref(&self) -> &Readable {
        &self.body
    }
}
impl AnyStream for IncomingMessage {
    fn stream(&self) -> Stream {
        self.body.stream()
    }
}
impl From<IncomingMessage> for Readable {
    fn from(m: IncomingMessage) -> Self {
        m.body
    }
}
impl std::fmt::Debug for IncomingMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IncomingMessage")
    }
}

/// A request that no parser made: what [`IncomingMessage::from_readable`] fills in.
#[derive(Clone, Debug)]
pub struct IncomingInit {
    pub method: String,
    pub url: String,
    pub headers: HttpHeaders,
    pub http_version: (u8, u8),
    pub socket: Option<Socket>,
}
impl Default for IncomingInit {
    fn default() -> Self {
        Self { method: "GET".into(), url: "/".into(), headers: HttpHeaders::new(), http_version: (1, 1), socket: None }
    }
}

fn blank(socket: Option<Socket>) -> Rc<Inner> {
    Rc::new(Inner {
        socket: RefCell::new(socket),
        version: Cell::new((1, 1)),
        complete: Cell::new(false),
        raw_headers: RefCell::default(),
        headers: RefCell::default(),
        raw_trailers: RefCell::default(),
        trailers: RefCell::default(),
        join_duplicate_headers: Cell::new(false),
        aborted: Cell::new(false),
        upgrade: Cell::new(false),
        url: RefCell::default(),
        method: RefCell::default(),
        status_code: Cell::new(0),
        status_message: RefCell::default(),
        consuming: Cell::new(false),
        dumped: Cell::new(false),
        skip_pending: Cell::new(false),
        on_aborted: Emitter::new(),
        on_timeout: Emitter::new(),
        controller: RefCell::default(),
        abort_listener: RefCell::default(),
        abort_detached: Cell::new(false),
    })
}

impl IncomingMessage {
    /// `new http.IncomingMessage(socket)`.
    pub fn new(socket: Option<Socket>) -> Self {
        let i = blank(socket.clone());
        let (r, d) = (i.clone(), i.clone());
        let mut o = ReadableOptions::new()
            .read(move |this, _| {
                if !r.consuming.replace(true) {
                    this.set_reading_more(false);
                }
                let socket = r.socket.borrow().clone();
                read_start(socket.as_ref());
            })
            .destroy(move |this, error, done| IncomingMessage { body: this.clone(), i: d.clone() }.destroy_now(error, done));
        o.high_water_mark = socket.map(|s| s.readable_high_water_mark());
        let body = Readable::new(o);
        body.set_reading_more(true);
        let this = Self { body, i };
        // `pipeline` and a loop left early end the request, not the connection its answer goes on.
        let i = Rc::downgrade(&this.i);
        this.body.set_before_destroyer(move || {
            if let Some(i) = i.upgrade()
                && i.method.borrow().is_some()
            {
                i.socket.take();
            }
            false
        });
        this
    }
    /// A request made by hand over any readable body, for a server called in memory (`inject`).
    pub fn from_readable(body: Readable, init: IncomingInit) -> Self {
        let i = blank(init.socket);
        i.version.set(init.http_version);
        *i.method.borrow_mut() = Some(init.method);
        *i.url.borrow_mut() = init.url;
        let raw = init.headers.iter().flat_map(|(k, v)| v.values().flat_map(|v| [k.to_string(), v.to_string()]));
        *i.raw_headers.borrow_mut() = Rc::new(raw.collect());
        *i.headers.borrow_mut() = Some(Rc::new(init.headers));
        Self { body, i }
    }
    /// A handle that does not keep the message alive.
    pub fn downgrade(&self) -> WeakIncoming {
        WeakIncoming(self.body.downgrade(), Rc::downgrade(&self.i))
    }
    /// `a === b`.
    pub fn is_same(&self, other: &IncomingMessage) -> bool {
        Rc::ptr_eq(&self.i, &other.i)
    }
    /// The body alone.
    pub fn as_readable(&self) -> &Readable {
        &self.body
    }

    /// `message.headers`: lower-case names. Repeated ones are joined with `, ` (`; ` for cookies), `set-cookie` is a
    /// list, and the ones HTTP allows once (`content-type`, `host`, …) keep the first.
    pub fn headers(&self) -> Rc<HttpHeaders> {
        let made = self.i.headers.borrow().clone();
        made.unwrap_or_else(|| {
            let made = Rc::new(self.collect(&self.i.raw_headers.borrow()));
            *self.i.headers.borrow_mut() = Some(made.clone());
            made
        })
    }
    /// `message.headers[name]` when it is a string.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers().get(name).map(str::to_string)
    }
    /// Changes `message.headers` in place (`delete request.headers[name]`).
    pub fn edit_headers<T>(&self, f: impl FnOnce(&mut HttpHeaders) -> T) -> T {
        let mut headers = self.headers();
        let out = f(Rc::make_mut(&mut headers));
        *self.i.headers.borrow_mut() = Some(headers);
        out
    }
    /// `message.headersDistinct`: every value, in lists.
    pub fn headers_distinct(&self) -> HttpHeaders {
        let mut all = HttpHeaders::new();
        for p in self.i.raw_headers.borrow().chunks_exact(2) {
            let list = all.0.entry(p[0].to_lowercase()).or_insert_with(|| HeaderValue::Many(vec![]));
            if let HeaderValue::Many(l) = list {
                l.push(p[1].clone());
            }
        }
        all
    }
    /// `message.rawHeaders`: name, value, name, value…, as received.
    pub fn raw_headers(&self) -> Rc<Vec<String>> {
        self.i.raw_headers.borrow().clone()
    }
    /// `message.trailers`: there once the body ended.
    pub fn trailers(&self) -> Rc<HttpHeaders> {
        let made = self.i.trailers.borrow().clone();
        made.unwrap_or_else(|| {
            let made = Rc::new(self.collect(&self.i.raw_trailers.borrow()));
            *self.i.trailers.borrow_mut() = Some(made.clone());
            made
        })
    }
    /// `message.rawTrailers`.
    pub fn raw_trailers(&self) -> Rc<Vec<String>> {
        self.i.raw_trailers.borrow().clone()
    }
    /// `request.method`; empty in a response.
    pub fn method(&self) -> String {
        self.i.method.borrow().clone().unwrap_or_default()
    }
    /// `request.method = value`.
    pub fn set_method(&self, method: impl Into<String>) {
        *self.i.method.borrow_mut() = Some(method.into());
    }
    /// `request.url`: path and query as sent; empty in a response.
    pub fn url(&self) -> String {
        self.i.url.borrow().clone()
    }
    /// `request.url = value`.
    pub fn set_url(&self, url: impl Into<String>) {
        *self.i.url.borrow_mut() = url.into();
    }
    /// `response.statusCode`; 0 in a request.
    pub fn status_code(&self) -> u16 {
        self.i.status_code.get()
    }
    /// `response.statusMessage`.
    pub fn status_message(&self) -> String {
        self.i.status_message.borrow().clone()
    }
    /// `message.httpVersion`: `1.1`.
    pub fn http_version(&self) -> String {
        let (major, minor) = self.i.version.get();
        format!("{major}.{minor}")
    }
    /// `[httpVersionMajor, httpVersionMinor]`.
    pub fn http_version_numbers(&self) -> (u8, u8) {
        self.i.version.get()
    }
    /// `message.complete`: the whole message was received.
    pub fn complete(&self) -> bool {
        self.i.complete.get()
    }
    /// `message.aborted`.
    pub fn aborted(&self) -> bool {
        self.i.aborted.get()
    }
    /// `message.upgrade`.
    pub fn upgrade(&self) -> bool {
        self.i.upgrade.get()
    }
    /// `message.socket`.
    pub fn socket(&self) -> Option<Socket> {
        self.i.socket.borrow().clone()
    }
    /// `message.socket.remoteAddress`.
    pub fn remote_address(&self) -> Option<String> {
        self.socket()?.remote_address()
    }
    /// `message.setTimeout(ms)`: of the socket.
    pub fn set_timeout(&self, ms: i64) {
        if let Some(s) = self.socket() {
            s.set_timeout(ms);
        }
    }
    /// `on("aborted", f)`.
    pub fn on_aborted(&self, f: impl Fn() + 'static) -> Subscription {
        self.i.on_aborted.on(move |()| f())
    }
    /// `on("timeout", f)`.
    pub fn on_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.i.on_timeout.on(move |()| f())
    }
    /// `message.signal`: aborts when the connection closes before the exchange is over.
    pub fn signal(&self) -> AbortSignal {
        if let Some(c) = &*self.i.controller.borrow() {
            return c.signal();
        }
        let c = AbortController::new();
        *self.i.controller.borrow_mut() = Some(c.clone());
        if self.destroyed() && (!self.readable_ended() || !self.complete()) {
            c.abort();
        } else if !self.i.abort_detached.get()
            && let Some(socket) = self.socket()
        {
            if socket.destroyed() {
                self.abort_signal();
            } else {
                let this = self.downgrade();
                let sub = socket.once_close(move || {
                    if let Some(m) = this.upgrade() {
                        m.abort_signal();
                    }
                });
                *self.i.abort_listener.borrow_mut() = Some(sub);
            }
        }
        c.signal()
    }
    fn abort_signal(&self) {
        self.detach_abort_signal();
        let c = self.i.controller.borrow().clone();
        if let Some(c) = c {
            c.abort();
        }
    }
    pub(crate) fn detach_abort_signal(&self) {
        self.i.abort_detached.set(true);
        if let Some(s) = self.i.abort_listener.take() {
            s.off();
        }
    }

    pub(crate) fn fill(&self, head: crate::parser::Head) {
        self.i.version.set((head.major, head.minor));
        *self.i.url.borrow_mut() = head.url;
        self.i.upgrade.set(head.upgrade);
        *self.i.raw_headers.borrow_mut() = Rc::new(head.headers);
        match head.method {
            Some(m) => *self.i.method.borrow_mut() = Some(m.into()),
            None => {
                self.i.status_code.set(head.status);
                *self.i.status_message.borrow_mut() = head.status_message;
            }
        }
    }
    pub(crate) fn set_trailers(&self, list: Vec<String>) {
        *self.i.raw_trailers.borrow_mut() = Rc::new(list);
        self.i.trailers.take();
    }
    fn collect(&self, raw: &[String]) -> HttpHeaders {
        let mut all = HttpHeaders::new();
        for p in raw.chunks_exact(2) {
            self.add_line(&p[0], &p[1], &mut all);
        }
        all
    }
    /// `_addHeaderLine`.
    fn add_line(&self, field: &str, value: &str, dest: &mut HttpHeaders) {
        let field = field.to_lowercase();
        let glue = match field.as_str() {
            "set-cookie" => {
                if let HeaderValue::Many(l) = dest.0.entry(field).or_insert_with(|| HeaderValue::Many(vec![])) {
                    l.push(value.into());
                }
                return;
            }
            "cookie" => "; ",
            "age" | "host" | "from" | "etag" | "server" | "referer" | "expires" | "location" | "user-agent" | "retry-after" | "content-type"
            | "max-forwards" | "authorization" | "last-modified" | "content-length" | "if-modified-since" | "proxy-authorization"
            | "if-unmodified-since"
                if !self.i.join_duplicate_headers.get() =>
            {
                dest.0.entry(field).or_insert_with(|| value.into());
                return;
            }
            _ => ", ",
        };
        match dest.0.get_mut(&field) {
            Some(HeaderValue::One(have)) => {
                have.push_str(glue);
                have.push_str(value);
            }
            _ => {
                dest.0.insert(field, value.into());
            }
        }
    }
    /// `_dumped`: nobody wants the rest of the body.
    pub(crate) fn dumped(&self) -> bool {
        self.i.dumped.get()
    }
    /// `_dump()`.
    pub(crate) fn dump(&self) {
        if self.i.dumped.replace(true) {
            return;
        }
        self.remove_data_listeners();
        if self.complete() && !self.destroyed() && self.readable_length() == 0 {
            self.read_n(0);
        } else {
            self.resume();
        }
    }
    /// `destroy(new ConnResetException(message))`.
    pub(crate) fn reset(&self, message: &str) {
        self.destroy_with(conn_reset(message));
    }
    /// `_destroy`.
    fn destroy_now(&self, error: Option<Error>, done: Callback) {
        if !self.readable_ended() || !self.complete() {
            self.i.aborted.set(true);
            self.i.on_aborted.emit(&());
            self.abort_signal();
        }
        let this = self.clone();
        // Without a listener the error stops here.
        let settle = move |error: Option<Error>, done: Callback| next_tick(move || done.call(error.filter(|_| this.error_listener_count() > 0)));
        let socket = self.socket().filter(|s| !s.destroyed() && self.aborted());
        if let Some(socket) = socket {
            match &error {
                Some(e) => socket.destroy_with(e.clone()),
                None => socket.destroy(),
            }
            finished_cb(&socket, FinishedOptions { cleanup: true, ..Default::default() }, move |r| {
                let failed = r.err().filter(|e| e.code() != Some("ERR_STREAM_PREMATURE_CLOSE"));
                settle(failed.or(error), done);
            });
        } else if error.is_none() && !self.aborted() {
            done.ok();
        } else {
            settle(error, done);
        }
    }
}
