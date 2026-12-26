//! One connection to an origin, and the requests waiting for it (`lib/dispatcher/client.js`, `client-h1.js`).
use super::base::{Base, immediate};
use super::connect::{ConnectTarget, Connector, build_connector};
use super::errors;
use super::request::{Abort, DispatchBody, DispatchOptions, Handler, Request, Resume};
use super::{Connect, OriginOptions};
use crate::common::{as_utf8, latin1};
use crate::parser::{self, Event, Head, Kind, MAX_HEADER_SIZE, Skip};
use crate::socket::Socket;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::LocalBoxStream;
use rt_core::events::Subscription;
use rt_core::promise::after_microtasks;
use rt_core::time::{Timer, set_timeout};
use rt_core::{Deferred, Error, Promise, Result, next_tick, spawn};
use rt_js::url::Url;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

/// `parseOrigin(url)`.
pub(super) fn parse_origin(origin: &str) -> Result<Url> {
    let url = parse_url(origin)?;
    if url.pathname() != "/" || !url.search().is_empty() || !url.hash().is_empty() {
        return Err(errors::invalid_argument("invalid url"));
    }
    Ok(url)
}
/// `parseURL(url)`.
pub(super) fn parse_url(text: &str) -> Result<Url> {
    let url = Url::parse(text)?;
    if !matches!(url.protocol(), "http:" | "https:") {
        return Err(errors::invalid_argument("Invalid URL protocol: the URL must start with `http:` or `https:`."));
    }
    Ok(url)
}

/// `kNeedDrain`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drain {
    No,
    Scheduled,
    Needed,
}

pub(super) struct Client {
    url: Url,
    connector: Connector,
    pipelining: usize,
    max_header_size: usize,
    keep_alive_default: i64,
    keep_alive_max: i64,
    keep_alive_threshold: i64,
    keep_alive: Cell<i64>,
    headers_timeout: i64,
    body_timeout: i64,
    max_requests: u64,
    max_response_size: Option<u64>,
    local_address: Option<String>,
    host_header: String,
    servername: RefCell<Option<String>>,
    /// 0 idle, 1 scheduled, 2 resuming.
    resuming: Cell<u8>,
    need_drain: Cell<Drain>,
    connecting: Cell<bool>,
    closed_resolve: RefCell<Option<Deferred<()>>>,
    connection: RefCell<Option<Rc<Connection>>>,
    /// Requests sent and not answered yet come first: `running` of them.
    queue: RefCell<VecDeque<Rc<Request>>>,
    running: Cell<usize>,
    pub base: Base,
}
impl AsRef<Base> for Client {
    fn as_ref(&self) -> &Base {
        &self.base
    }
}

impl Client {
    /// `new Client(origin, options)`.
    pub fn new(origin: &str, o: &OriginOptions) -> Result<Rc<Self>> {
        let url = parse_origin(origin)?;
        let connector = match &o.connect {
            Connect::With(f) => f.clone(),
            Connect::Options(c) => build_connector(c.clone()),
        };
        let keep_alive = o.keep_alive_timeout.unwrap_or(4000);
        Ok(Rc::new(Self {
            connector,
            pipelining: o.pipelining.unwrap_or(1),
            max_header_size: o.max_header_size.unwrap_or(MAX_HEADER_SIZE),
            keep_alive_default: keep_alive,
            keep_alive_max: o.keep_alive_max_timeout.unwrap_or(600_000),
            keep_alive_threshold: o.keep_alive_timeout_threshold.unwrap_or(2000),
            keep_alive: Cell::new(keep_alive),
            headers_timeout: o.headers_timeout.unwrap_or(300_000),
            body_timeout: o.body_timeout.unwrap_or(300_000),
            max_requests: o.max_requests_per_client.unwrap_or(0),
            max_response_size: o.max_response_size,
            local_address: o.local_address.clone(),
            host_header: format!("host: {}\r\n", url.host()),
            url,
            servername: RefCell::default(),
            resuming: Cell::new(0),
            need_drain: Cell::new(Drain::No),
            connecting: Cell::new(false),
            closed_resolve: RefCell::default(),
            connection: RefCell::default(),
            queue: RefCell::default(),
            running: Cell::new(0),
            base: Base::default(),
        }))
    }
    fn connection(&self) -> Option<Rc<Connection>> {
        self.connection.borrow().clone()
    }
    fn pending(&self) -> usize {
        self.queue.borrow().len() - self.running.get()
    }
    fn size(&self) -> usize {
        self.queue.borrow().len()
    }
    /// The oldest request sent.
    fn current(&self) -> Option<Rc<Request>> {
        if self.running.get() == 0 { None } else { self.queue.borrow().front().cloned() }
    }
    /// The oldest request sent is over.
    fn shift(&self) -> Option<Rc<Request>> {
        self.running.set(self.running.get() - 1);
        self.queue.borrow_mut().pop_front()
    }
    /// `queue.splice(from)`.
    fn take_from(&self, from: usize) -> Vec<Rc<Request>> {
        self.queue.borrow_mut().split_off(from).into()
    }
    fn slots(&self) -> usize {
        self.pipelining.max(1)
    }
    fn busy(&self) -> bool {
        self.connection().is_some_and(|c| c.busy(None)) || self.size() >= self.slots() || self.pending() > 0
    }
    /// `dispatch(options, handler)`: false when it is time to use another connection. An error is thrown.
    pub fn dispatch(self: &Rc<Self>, options: DispatchOptions, handler: Rc<dyn Handler>) -> Result<bool> {
        self.base.check()?;
        let request = Request::new(options, handler)?;
        let waits = request.has_stream;
        self.queue.borrow_mut().push_back(request);
        if self.resuming.get() != 0 {
            // It is looked at in the round going on.
        } else if waits {
            // Give a body that fails at once the chance to.
            self.resuming.set(1);
            let this = self.clone();
            next_tick(move || this.resume(false));
        } else {
            self.resume(true);
        }
        if self.resuming.get() != 0 && self.need_drain.get() != Drain::Needed && self.busy() {
            self.need_drain.set(Drain::Needed);
        }
        Ok(self.need_drain.get() != Drain::Needed)
    }
    /// `close()`: takes nothing new, and is destroyed once what it has is done.
    pub fn close(self: &Rc<Self>) -> Promise<Result<()>> {
        let this = self.clone();
        self.base.close(
            || {
                let d = Deferred::new();
                if self.size() == 0 {
                    d.resolve(());
                } else {
                    *self.closed_resolve.borrow_mut() = Some(d.clone());
                }
                d.promise()
            },
            move || this.destroy(None),
        )
    }
    /// `destroy(error)`: every request fails with it.
    pub fn destroy(self: &Rc<Self>, error: Option<Error>) -> Promise<Result<()>> {
        self.base.destroy(error, |error| {
            for r in self.take_from(self.running.get()) {
                r.on_error(error.clone());
            }
            let gone = Deferred::new();
            let (this, d) = (self.clone(), gone.clone());
            let done = move || {
                this.resolve_closed();
                d.resolve(());
            };
            match self.connection.take() {
                Some(c) => c.destroy(error, done),
                None => next_tick(done),
            }
            self.resume(false);
            gone.promise()
        })
    }
    fn resolve_closed(&self) {
        if let Some(d) = self.closed_resolve.take() {
            d.resolve(());
        }
    }

    /// `onError`: no connection, so nobody gets an answer.
    fn on_error(&self, error: &Error) {
        if self.running.get() == 0 && !matches!(error.code(), Some("UND_ERR_INFO" | "UND_ERR_SOCKET")) {
            for r in self.take_from(0) {
                r.on_error(error.clone());
            }
        }
    }
    fn connect(self: &Rc<Self>) {
        self.connecting.set(true);
        let hostname = self.url.hostname();
        let to = ConnectTarget {
            hostname: hostname.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(hostname).to_string(),
            host: self.url.host().to_string(),
            protocol: self.url.protocol().to_string(),
            port: self.url.port().to_string(),
            servername: self.servername.borrow().clone(),
            local_address: self.local_address.clone(),
        };
        let this = self.clone();
        let connector = self.connector.clone();
        connector(to, Box::new(move |made| this.connected(made)));
    }
    fn connected(self: &Rc<Self>, made: Result<Socket>) {
        let opened = made.and_then(|socket| {
            if self.base.destroyed.get() {
                socket.on_error(|_| {});
                socket.destroy_with(errors::client_destroyed());
                return Ok(None);
            }
            if let Some(e) = socket.failed() {
                return Err(e);
            }
            if socket.destroyed() {
                return Err(errors::socket("destroyed", &socket));
            }
            Ok(Some(Connection::new(self, socket)))
        });
        match opened {
            Ok(None) => {}
            Ok(Some(c)) => {
                *self.connection.borrow_mut() = Some(c);
                self.connecting.set(false);
                self.base.connect.emit(&());
            }
            Err(e) => self.connect_failed(&e),
        }
        self.resume(false);
    }
    fn connect_failed(self: &Rc<Self>, error: &Error) {
        if self.base.destroyed.get() {
            return;
        }
        self.connecting.set(false);
        if error.code() == Some("ERR_TLS_CERT_ALTNAME_INVALID") {
            // Only for the requests that go by that name.
            loop {
                let next = self.queue.borrow().front().filter(|r| r.servername == *self.servername.borrow()).cloned();
                let Some(r) = next else { break };
                self.queue.borrow_mut().pop_front();
                r.on_error(error.clone());
            }
        } else {
            self.on_error(error);
        }
        self.base.connection_error.emit(&());
    }

    /// `client[kResume](sync)`: sends what can be sent.
    pub fn resume(self: &Rc<Self>, sync: bool) {
        if self.resuming.get() == 2 {
            return;
        }
        self.resuming.set(2);
        self.go_on(sync);
        self.resuming.set(0);
    }
    fn emit_drain(&self) {
        self.need_drain.set(Drain::No);
        self.base.drain.emit(&());
    }
    fn go_on(self: &Rc<Self>, sync: bool) {
        loop {
            if self.base.destroyed.get() {
                return;
            }
            if self.size() == 0 && self.closed_resolve.borrow().is_some() {
                self.resolve_closed();
                return;
            }
            if let Some(c) = self.connection() {
                c.resume();
            }
            if self.busy() {
                self.need_drain.set(Drain::Needed);
            } else if self.need_drain.get() == Drain::Needed {
                if sync {
                    self.need_drain.set(Drain::Scheduled);
                    let this = self.clone();
                    next_tick(move || this.emit_drain());
                } else {
                    self.emit_drain();
                }
                continue;
            }
            if self.pending() == 0 || self.running.get() >= self.slots() {
                return;
            }
            let Some(request) = self.queue.borrow().get(self.running.get()).cloned() else { return };
            if self.url.protocol() == "https:" && *self.servername.borrow() != request.servername {
                if self.running.get() > 0 {
                    return;
                }
                (*self.servername.borrow_mut()).clone_from(&request.servername);
                if let Some(c) = self.connection() {
                    let this = self.clone();
                    c.destroy(errors::informational("servername changed"), move || {
                        this.connection.take();
                        this.resume(false);
                    });
                }
            }
            if self.connecting.get() {
                return;
            }
            let Some(connection) = self.connection() else {
                self.connect();
                return;
            };
            if connection.socket.destroyed() || connection.busy(Some(&request)) {
                return;
            }
            if !request.aborted.get() && connection.write(&request) {
                self.running.set(self.running.get() + 1);
            } else {
                let at = self.running.get();
                let gone = self.queue.borrow_mut().remove(at);
                drop(gone);
            }
        }
    }
}

/// Which wait a [`Connection`]'s timer is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    None,
    Headers,
    Body,
    KeepAlive,
}
/// What a parser callback answers.
enum Next {
    Go,
    Pause,
    /// The connection is beyond use.
    Stop,
}

/// An HTTP/1.1 connection: its socket, its parser and its timer.
pub(super) struct Connection {
    client: Rc<Client>,
    this: Weak<Connection>,
    socket: Socket,
    error: RefCell<Option<Error>>,
    writing: Cell<bool>,
    reset: Cell<bool>,
    blocking: Cell<bool>,
    /// 0: not looked at since the last answer; 1: about to be; 2: still open.
    validation: Cell<u8>,
    validating: RefCell<Option<Subscription>>,
    used: Cell<bool>,
    closed: Cell<bool>,
    counter: Cell<u64>,
    listeners: RefCell<Vec<Subscription>>,
    /// Gone once the connection is closed or handed over.
    parser: RefCell<Option<parser::Parser>>,
    parsing: Cell<bool>,
    paused: Cell<bool>,
    timer: RefCell<Option<Timer>>,
    timeout: Cell<i64>,
    wait: Cell<Wait>,
    status: Cell<u16>,
    upgrade: RefCell<Option<Box<Head>>>,
    should_keep_alive: Cell<bool>,
    bytes_read: Cell<u64>,
    /// The `content-length` of the answer being read.
    content_length: RefCell<String>,
}

impl Connection {
    /// `connectH1(client, socket)`.
    fn new(client: &Rc<Client>, socket: Socket) -> Rc<Self> {
        let mut p = parser::Parser::new(Kind::Response, client.max_header_size);
        p.set_max_header_pairs(0);
        p.keep_trailing_spaces();
        let this = Rc::new_cyclic(|weak| Self {
            client: client.clone(),
            this: weak.clone(),
            socket,
            error: RefCell::default(),
            writing: Cell::new(false),
            reset: Cell::new(false),
            blocking: Cell::new(false),
            validation: Cell::new(0),
            validating: RefCell::default(),
            used: Cell::new(false),
            closed: Cell::new(false),
            counter: Cell::new(0),
            listeners: RefCell::default(),
            parser: RefCell::new(Some(p)),
            parsing: Cell::new(false),
            paused: Cell::new(false),
            timer: RefCell::default(),
            timeout: Cell::new(0),
            wait: Cell::new(Wait::None),
            status: Cell::new(0),
            upgrade: RefCell::default(),
            should_keep_alive: Cell::new(false),
            bytes_read: Cell::new(0),
            content_length: RefCell::default(),
        });
        let (e, r, n, c) = (this.clone(), this.clone(), this.clone(), this.clone());
        *this.listeners.borrow_mut() = vec![
            this.socket.on_error(move |error| e.on_error(error)),
            this.socket.on_readable(move || r.read_more()),
            this.socket.on_end(move || n.on_end()),
            this.socket.on_close(move || c.on_close()),
        ];
        this
    }
    fn destroy_socket(&self, error: Error) {
        if !self.socket.destroyed() {
            self.socket.destroy_with(error);
        }
    }
    /// `context.destroy(err, callback)`.
    fn destroy(&self, error: Error, done: impl FnOnce() + 'static) {
        if self.closed.get() {
            next_tick(done);
        } else {
            let done = Cell::new(Some(done));
            self.socket.once_close(move || {
                if let Some(f) = done.take() {
                    f();
                }
            });
            self.destroy_socket(error);
        }
    }
    /// `context.busy(request)`.
    fn busy(&self, request: Option<&Request>) -> bool {
        self.writing.get()
            || self.reset.get()
            || self.blocking.get()
            || self.validation.get() == 1
            || request.is_some_and(|r| {
                self.client.running.get() > 0 && (!r.idempotent || r.upgrade.is_some() || r.method == "CONNECT" || r.has_stream)
            })
    }

    // --- the timer ---
    fn set_timeout(&self, ms: i64, wait: Wait) {
        if ms != self.timeout.get() || (wait == Wait::KeepAlive) != (self.wait.get() == Wait::KeepAlive) {
            self.timeout.set(ms);
            self.wait.set(wait);
            self.clear_timer();
            self.arm();
        } else {
            self.wait.set(wait);
            self.refresh();
        }
    }
    fn arm(&self) {
        if self.timeout.get() > 0 {
            let this = self.this.clone();
            let timer = set_timeout(self.timeout.get(), move || {
                if let Some(c) = this.upgrade() {
                    c.timed_out();
                }
            });
            *self.timer.borrow_mut() = Some(timer);
        }
    }
    fn clear_timer(&self) {
        if let Some(t) = self.timer.take() {
            t.clear();
        }
    }
    /// `timeout.refresh()`: only if there is one.
    fn refresh(&self) {
        if self.timer.borrow().is_some() {
            self.clear_timer();
            self.arm();
        }
    }
    fn timed_out(&self) {
        match self.wait.get() {
            Wait::Headers => {
                if !self.writing.get() || self.socket.writable_need_drain() || self.client.running.get() > 1 {
                    self.destroy_socket(errors::headers_timeout());
                }
            }
            Wait::Body => {
                if !self.paused.get() {
                    self.destroy_socket(errors::body_timeout());
                }
            }
            Wait::KeepAlive => self.destroy_socket(errors::informational("socket idle timeout")),
            Wait::None => {}
        }
    }

    // --- reading ---
    fn read_more(&self) {
        while !self.paused.get() && !self.parsing.get() && self.parser.borrow().is_some() {
            let Some(chunk) = self.socket.read() else { break };
            self.execute(&chunk);
        }
    }
    /// `parser.resume()`.
    fn go_on(&self) {
        if self.socket.destroyed() || !self.paused.get() || self.parser.borrow().is_none() {
            return;
        }
        self.refresh();
        self.paused.set(false);
        let chunk = self.socket.read().unwrap_or_default();
        self.execute(&chunk);
        self.read_more();
    }
    fn execute(&self, chunk: &Bytes) {
        self.parsing.set(true);
        self.parse(chunk);
        self.parsing.set(false);
    }
    fn parse(&self, chunk: &Bytes) {
        let mut pos = 0;
        loop {
            let event = match &mut *self.parser.borrow_mut() {
                Some(p) => p.next(chunk, &mut pos),
                None => return,
            };
            let next = match event {
                Event::Done => return,
                Event::Begin => self.on_begin(),
                Event::Head(head) => self.on_head(head),
                Event::Body(body) => self.on_body(body),
                Event::Complete(trailers) => self.on_complete(&trailers),
                Event::Upgrade(at) => {
                    self.on_upgrade(chunk.slice(at..));
                    return;
                }
                Event::Error(e) => {
                    self.destroy_socket(self.parse_error(e.code, e.reason, &chunk[e.bytes_parsed.min(chunk.len())..]));
                    return;
                }
            };
            match next {
                Next::Go => {}
                Next::Pause => {
                    self.paused.set(true);
                    self.socket.unshift(chunk.slice(pos..));
                    return;
                }
                Next::Stop => {
                    self.destroy_socket(self.parse_error("HPE_USER", "User callback error", &chunk[pos..]));
                    return;
                }
            }
        }
    }
    /// `parser.finish()`: what the end of the connection means for the answer.
    fn finish(&self) -> Option<Error> {
        let event = self.parser.borrow_mut().as_mut().and_then(parser::Parser::finish)?;
        match event {
            Event::Complete(trailers) => {
                self.on_complete(&trailers);
                None
            }
            Event::Error(e) => Some(self.parse_error(e.code, e.reason, b"")),
            _ => None,
        }
    }
    fn parse_error(&self, code: &str, reason: &str, data: &[u8]) -> Error {
        if code == "HPE_HEADER_OVERFLOW" {
            return errors::headers_overflow();
        }
        // undici adds a length up as it reads it, so also when what comes after is wrong.
        let head = self.parser.borrow().as_ref().map(|p| joined(p.partial_headers(), "content-length")).unwrap_or_default();
        let length = self.content_length.borrow().clone() + &head;
        if !length.is_empty() && length.parse() != Ok(self.bytes_read.get()) {
            return errors::response_length_mismatch();
        }
        Error::named("HTTPParserError", format!("Response does not match the HTTP/1.1 protocol ({reason})")).with_code(code)
            .with_prop("data", String::from_utf8_lossy(data).into_owned())
    }
    fn bad(&self, message: &str) -> Next {
        self.destroy_socket(errors::socket(message, &self.socket));
        Next::Stop
    }
    fn on_begin(&self) -> Next {
        if self.socket.destroyed() {
            return Next::Stop;
        }
        let Some(request) = self.client.current() else { return self.bad("bad response") };
        request.on_response_started();
        Next::Go
    }
    fn skip(&self, skip: Skip) {
        if let Some(p) = &mut *self.parser.borrow_mut() {
            p.skip(skip);
        }
    }
    fn on_head(&self, head: Box<Head>) -> Next {
        if self.socket.destroyed() {
            return Next::Stop;
        }
        let Some(request) = self.client.current() else { return self.bad("bad response") };
        if head.status == 100 {
            return self.bad("bad response");
        }
        if head.upgrade && request.upgrade.is_none() {
            return self.bad("bad upgrade");
        }
        self.status.set(head.status);
        let all = |name: &str| joined(&head.headers, name);
        *self.content_length.borrow_mut() = all("content-length");
        self.should_keep_alive.set(
            head.should_keep_alive || (request.method == "HEAD" && !self.reset.get() && all("connection").eq_ignore_ascii_case("keep-alive")),
        );
        if head.status >= 200 {
            self.set_timeout(request.body_timeout.unwrap_or(self.client.body_timeout), Wait::Body);
        } else {
            self.refresh();
        }
        if request.method == "CONNECT" || head.upgrade {
            self.skip(Skip::Upgrade);
            *self.upgrade.borrow_mut() = Some(head);
            return Next::Go;
        }
        if self.should_keep_alive.get() && self.client.pipelining > 0 {
            match keep_alive_timeout(&all("keep-alive")) {
                Some(ms) => {
                    let ms = (ms - self.client.keep_alive_threshold).min(self.client.keep_alive_max);
                    if ms <= 0 {
                        self.reset.set(true);
                    } else {
                        self.client.keep_alive.set(ms);
                    }
                }
                None => self.client.keep_alive.set(self.client.keep_alive_default),
            }
        } else {
            // Stop more requests from being dispatched.
            self.reset.set(true);
        }
        let this = self.this.clone();
        let resume: Resume = Rc::new(move || {
            if let Some(c) = this.upgrade() {
                c.go_on();
            }
        });
        let wait = !request.on_headers(head.status, &head.headers, resume, &as_utf8(&head.status_message));
        if request.aborted.get() {
            return Next::Stop;
        }
        if request.method == "HEAD" || head.status < 200 {
            self.skip(Skip::Body);
            return Next::Go;
        }
        if self.blocking.replace(false) {
            self.client.resume(false);
        }
        if wait { Next::Pause } else { Next::Go }
    }
    fn on_body(&self, body: Bytes) -> Next {
        if self.socket.destroyed() {
            return Next::Stop;
        }
        let Some(request) = self.client.current() else { return Next::Stop };
        self.refresh();
        let read = self.bytes_read.get() + body.len() as u64;
        if self.client.max_response_size.is_some_and(|max| read > max) {
            self.destroy_socket(errors::response_too_large());
            return Next::Stop;
        }
        self.bytes_read.set(read);
        if request.on_data(body) { Next::Go } else { Next::Pause }
    }
    fn on_complete(&self, trailers: &[String]) -> Next {
        if self.socket.destroyed() && (self.status.get() == 0 || self.should_keep_alive.get()) {
            return Next::Stop;
        }
        if self.upgrade.borrow().is_some() {
            return Next::Go;
        }
        let Some(request) = self.client.current() else { return Next::Stop };
        let status = self.status.replace(0);
        let (read, length) = (self.bytes_read.replace(0), self.content_length.take());
        if status < 200 {
            return Next::Go;
        }
        if request.method != "HEAD" && !length.is_empty() && length.parse() != Ok(read) {
            self.destroy_socket(errors::response_length_mismatch());
            return Next::Stop;
        }
        request.on_complete(trailers);
        self.client.shift();
        self.used.set(self.client.pending() == 0);
        if self.writing.get() || !self.should_keep_alive.get() || (self.reset.get() && self.client.running.get() == 0) {
            // Closed rather than used again.
            self.destroy_socket(errors::informational("reset"));
            return Next::Pause;
        }
        let client = self.client.clone();
        if self.client.pipelining == 1 {
            // The socket gets a chance to say it was closed.
            spawn(async move {
                after_microtasks(8).await;
                client.resume(false);
            })
            .detach();
        } else {
            client.resume(false);
        }
        Next::Go
    }
    fn on_upgrade(&self, rest: Bytes) {
        let head = self.upgrade.take();
        let request = self.client.current();
        let (Some(head), Some(request)) = (head, request) else {
            // `assert(upgrade)`.
            self.destroy_socket(Error::node("AssertionError", "ERR_ASSERTION", "The expression evaluated to a falsy value:\n\n  assert(upgrade)\n"));
            return;
        };
        self.status.set(0);
        self.should_keep_alive.set(false);
        self.socket.unshift(rest);
        self.parser.take();
        self.clear_timer();
        self.listeners.take().iter().for_each(Subscription::off);
        self.client.connection.take();
        self.client.shift();
        self.client.base.disconnect.emit(&());
        if let Err(e) = request.on_upgrade(head.status, &head.headers, self.socket.clone()) {
            request.on_error(e.clone());
            self.destroy_socket(e);
        }
        self.client.resume(false);
    }

    // --- the socket's events ---
    fn on_error(&self, error: &Error) {
        // Some servers reset the connection where they should close it.
        if error.code() == Some("ECONNRESET") && self.status.get() != 0 && !self.should_keep_alive.get() {
            if let Some(e) = self.finish() {
                *self.error.borrow_mut() = Some(e.clone());
                self.client.on_error(&e);
            }
            return;
        }
        *self.error.borrow_mut() = Some(error.clone());
        self.client.on_error(error);
    }
    fn on_end(&self) {
        if self.status.get() != 0 && !self.should_keep_alive.get() {
            if let Some(e) = self.finish() {
                self.destroy_socket(e);
            }
            return;
        }
        self.destroy_socket(errors::socket("other side closed", &self.socket));
    }
    fn on_close(&self) {
        self.closed.set(true);
        self.clear_validation();
        if self.error.borrow().is_none() && self.status.get() != 0 && !self.should_keep_alive.get() {
            let e = self.finish();
            *self.error.borrow_mut() = e;
        }
        self.parser.take();
        self.clear_timer();
        self.wait.set(Wait::None);
        self.paused.set(false);
        let error = self.error.borrow().clone().unwrap_or_else(|| errors::socket("closed", &self.socket));
        let client = &self.client;
        client.connection.take();
        if client.base.destroyed.get() {
            let all = client.take_from(0);
            client.running.set(0);
            for r in all {
                r.on_error(error.clone());
            }
        } else if client.running.get() > 0 {
            // The first one fails; the others are sent again.
            if error.code() != Some("UND_ERR_INFO")
                && let Some(r) = client.shift()
            {
                r.on_error(error.clone());
            }
            client.running.set(0);
        }
        client.base.disconnect.emit(&());
        client.resume(false);
        // What they hold is this connection.
        let listeners = self.listeners.take();
        next_tick(move || listeners.iter().for_each(Subscription::off));
    }

    // --- writing ---
    fn clear_validation(&self) {
        if let Some(v) = self.validating.take() {
            v.off();
        }
        self.validation.set(0);
    }
    /// `resumeH1`.
    fn resume(&self) {
        if self.socket.destroyed() {
            return;
        }
        let client = &self.client;
        let idle = client.running.get() == 0;
        if idle && client.pending() > 0 && self.used.get() && self.validation.get() != 2 {
            if self.validation.replace(1) == 0 {
                // An idle connection is only used again once the event loop had the chance to see it closed.
                let this = self.this.clone();
                *self.validating.borrow_mut() = Some(immediate(move || {
                    let Some(c) = this.upgrade() else { return };
                    c.validating.take();
                    c.validation.set(2);
                    if !c.socket.destroyed() && c.client.connection().is_some_and(|now| Rc::ptr_eq(&now, &c)) {
                        c.client.resume(false);
                    }
                }));
            }
            self.read_more();
            return;
        }
        if idle {
            self.read_more();
            if self.socket.destroyed() {
                return;
            }
        }
        if client.size() == 0 {
            if self.wait.get() != Wait::KeepAlive {
                self.set_timeout(client.keep_alive.get(), Wait::KeepAlive);
            }
        } else if self.status.get() < 200
            && self.wait.get() != Wait::Headers
            && let Some(r) = client.current()
        {
            self.set_timeout(r.headers_timeout.unwrap_or(client.headers_timeout), Wait::Headers);
        }
    }
    /// `writeH1(client, request)`: whether it was sent.
    fn write(&self, request: &Rc<Request>) -> bool {
        let method = request.method.as_str();
        let expects_payload = matches!(method, "PUT" | "POST" | "PATCH" | "QUERY" | "PROPFIND" | "PROPPATCH");
        let body = request.body.take();
        let known = match &body {
            None => Some(0),
            Some(DispatchBody::Bytes(b)) => Some(b.len() as u64),
            Some(DispatchBody::Stream(_)) => None,
        };
        let length = known.or(request.content_length).filter(|n| *n != 0 || expects_payload);
        if !matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE" | "CONNECT")
            && length.is_some_and(|n| n > 0)
            && request.content_length.is_some()
            && request.content_length != length
        {
            request.on_error(errors::request_length_mismatch());
            return false;
        }
        self.clear_validation();
        let (r, this) = (Rc::downgrade(request), self.this.clone());
        let abort: Abort = Rc::new(move |error| {
            let Some(r) = r.upgrade().filter(|r| !r.aborted.get() && !r.completed.get()) else { return };
            r.on_error(error.unwrap_or_else(errors::request_aborted));
            if let Some(c) = this.upgrade() {
                c.destroy_socket(errors::informational("aborted"));
            }
        });
        request.on_connect(&abort);
        if request.aborted.get() {
            return false;
        }
        if method == "HEAD" || request.upgrade.is_some() || method == "CONNECT" {
            // Its answer may well be wrong about its body; and an upgrade is the connection's last request.
            self.reset.set(true);
        }
        if let Some(reset) = request.reset {
            self.reset.set(reset);
        }
        if self.client.max_requests > 0 && self.counter.replace(self.counter.get() + 1) >= self.client.max_requests {
            self.reset.set(true);
        }
        if request.blocking {
            self.blocking.set(true);
        }
        let mut head = format!("{method} {} HTTP/1.1\r\n", request.path);
        match &request.host {
            Some(host) => head.push_str(&format!("host: {host}\r\n")),
            None => head.push_str(&self.client.host_header),
        }
        if let Some(upgrade) = &request.upgrade {
            head.push_str(&format!("connection: upgrade\r\nupgrade: {upgrade}\r\n"));
        } else if self.client.pipelining > 0 && !self.reset.get() {
            head.push_str("connection: keep-alive\r\n");
        } else {
            head.push_str("connection: close\r\n");
        }
        for (name, value) in &request.headers {
            for v in value.values() {
                head.push_str(&format!("{name}: {v}\r\n"));
            }
        }
        match body {
            Some(DispatchBody::Stream(chunks)) => {
                let Some(connection) = self.this.upgrade() else { return false };
                let writer = Writer { connection, request: request.clone(), length, written: 0, expects_payload, head, abort };
                writer.connection.writing.set(true);
                spawn(writer.run(chunks)).detach();
            }
            body => {
                let body = match body {
                    Some(DispatchBody::Bytes(b)) => Some(b),
                    _ => None,
                };
                let mut out = head;
                match length {
                    Some(n) => out.push_str(&format!("content-length: {n}\r\n\r\n")),
                    None => out.push_str("\r\n"),
                }
                self.socket.cork();
                self.socket.write(latin1(&out));
                if let Some(b) = &body {
                    self.socket.write(b.clone());
                }
                self.socket.uncork();
                if let Some(b) = &body {
                    request.on_body_sent(b);
                    if !expects_payload && request.reset != Some(false) {
                        self.reset.set(true);
                    }
                }
                request.on_request_sent();
                self.client.resume(false);
            }
        }
        true
    }
}
/// Every value of a header, one after the other.
fn joined(headers: &[String], name: &str) -> String {
    headers.chunks_exact(2).filter(|h| h[0].eq_ignore_ascii_case(name)).map(|h| h[1].as_str()).collect()
}
/// `parseKeepAliveTimeout`: `timeout=<seconds>` in milliseconds.
fn keep_alive_timeout(header: &str) -> Option<i64> {
    let digits = |t: &str| t.chars().take_while(char::is_ascii_digit).collect::<String>();
    let found = header.match_indices("timeout=").map(|(at, m)| digits(&header[at + m.len()..])).find(|d| !d.is_empty())?;
    Some(found.parse::<i64>().unwrap_or(i64::MAX / 1000).saturating_mul(1000))
}

/// `writeIterable` with its `AsyncWriter`: sends a body as it comes.
struct Writer {
    connection: Rc<Connection>,
    request: Rc<Request>,
    length: Option<u64>,
    written: u64,
    expects_payload: bool,
    head: String,
    abort: Abort,
}
impl Writer {
    async fn run(mut self, mut chunks: LocalBoxStream<'static, Result<Bytes>>) {
        rt_core::promise::tick().await;
        let closed = Deferred::new();
        let c = closed.clone();
        let on_close = self.connection.socket.on_close(move || {
            c.resolve(());
        });
        let result = self.pump(&mut chunks, &closed.promise()).await;
        on_close.off();
        drop(chunks);
        self.connection.writing.set(false);
        if let Err(e) = result {
            (self.abort)(Some(e));
        }
    }
    fn failed(&self) -> Result<()> {
        self.connection.error.borrow().clone().map_or(Ok(()), Err)
    }
    async fn pump(&mut self, chunks: &mut LocalBoxStream<'static, Result<Bytes>>, closed: &Promise<()>) -> Result<()> {
        loop {
            let chunk = tokio::select! {
                biased;
                () = closed.clone() => return self.failed(),
                chunk = chunks.next() => chunk,
            };
            let Some(chunk) = chunk.transpose()? else { return self.end() };
            self.failed()?;
            if !self.write(&chunk)? && !self.connection.socket.destroyed() {
                let drained = Deferred::new();
                let d = drained.clone();
                let on_drain = self.connection.socket.once_drain(move || {
                    d.resolve(());
                });
                tokio::select! {
                    () = closed.clone() => {}
                    () = drained.promise() => {}
                }
                on_drain.off();
            }
        }
    }
    fn write(&mut self, chunk: &Bytes) -> Result<bool> {
        let (c, n) = (&self.connection, chunk.len() as u64);
        if c.socket.destroyed() {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
        if self.length.is_some_and(|length| self.written + n > length) {
            return Err(errors::request_length_mismatch());
        }
        c.socket.cork();
        let mut out = String::new();
        if self.written == 0 {
            if !self.expects_payload && self.request.reset != Some(false) {
                c.reset.set(true);
            }
            out.push_str(&self.head);
            match self.length {
                None => out.push_str("transfer-encoding: chunked\r\n"),
                Some(length) => out.push_str(&format!("content-length: {length}\r\n\r\n")),
            }
        }
        if self.length.is_none() {
            out.push_str(&format!("\r\n{n:x}\r\n"));
        }
        if !out.is_empty() {
            c.socket.write(latin1(&out));
        }
        self.written += n;
        let room = c.socket.write(chunk.clone());
        c.socket.uncork();
        self.request.on_body_sent(chunk);
        if !room && c.wait.get() == Wait::Headers {
            c.refresh();
        }
        Ok(room)
    }
    fn end(&self) -> Result<()> {
        let c = &self.connection;
        self.request.on_request_sent();
        c.writing.set(false);
        self.failed()?;
        if c.socket.destroyed() {
            return Ok(());
        }
        if self.written == 0 {
            let end = if self.expects_payload { "content-length: 0\r\n\r\n" } else { "\r\n" };
            c.socket.write(latin1(&format!("{}{end}", self.head)));
        } else if self.length.is_none() {
            c.socket.write("\r\n0\r\n\r\n");
        }
        if self.length.is_some_and(|length| self.written != length) {
            return Err(errors::request_length_mismatch());
        }
        if c.wait.get() == Wait::Headers {
            c.refresh();
        }
        c.client.resume(false);
        Ok(())
    }
}
