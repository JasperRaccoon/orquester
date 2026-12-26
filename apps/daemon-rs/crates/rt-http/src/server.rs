//! `http.Server` and `http.ServerResponse` (`_http_server.js`).
use crate::common::*;
use crate::glue::HttpParser;
use crate::incoming::IncomingMessage;
use crate::outgoing::{OutgoingMessage, Text, has_word};
use crate::parser::{Kind, Skip};
use crate::socket::{Socket, WeakSocket};
use bytes::Bytes;
use rt_core::events::{Emitter, Subscription};
use rt_core::time::{Timer, set_interval};
use rt_core::{Error, Promise, Result, next_tick};
use rt_fs::stream::{AnyStream, Stream, Writable};
use rt_process::net::{self, Address, AddressInfo, ListenOptions};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ops::Deref;
use std::rc::{Rc, Weak};

/// `http.ServerResponse`. It derefs to [`OutgoingMessage`] (headers, `write`, `end`) and so to a `Writable`.
#[derive(Clone)]
pub struct ServerResponse(OutgoingMessage);
impl Deref for ServerResponse {
    type Target = OutgoingMessage;
    fn deref(&self) -> &OutgoingMessage {
        &self.0
    }
}
impl AnyStream for ServerResponse {
    fn stream(&self) -> Stream {
        self.0.stream()
    }
}
impl From<ServerResponse> for Writable {
    fn from(r: ServerResponse) -> Self {
        r.0.as_writable().clone()
    }
}
impl std::fmt::Debug for ServerResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServerResponse")
    }
}

impl ServerResponse {
    /// `new http.ServerResponse(request)`: give it somewhere to write with [`assign_socket`](Self::assign_socket).
    pub fn new(req: &IncomingMessage) -> Self {
        Self::with(req, None)
    }
    fn with(req: &IncomingMessage, high_water_mark: Option<usize>) -> Self {
        let m = OutgoingMessage::new(true, high_water_mark);
        let o = &m.o;
        if req.method() == "HEAD" {
            o.has_body.set(false);
        }
        *o.req.borrow_mut() = Some(req.clone());
        o.send_date.set(true);
        let (major, minor) = req.http_version_numbers();
        if major < 1 || minor < 1 {
            o.use_chunked_by_default.set(has_word(req.headers().value("te").map(ToString::to_string).as_deref().unwrap_or("undefined"), "chunked"));
            o.should_keep_alive.set(false);
        }
        Self(m)
    }
    pub(crate) fn from_message(m: OutgoingMessage) -> Self {
        Self(m)
    }
    /// A response no connection carries (`light-my-request`): `on_write` gets every chunk of the body, also one HTTP
    /// would not send. `finish` and `close` come as on a socket.
    pub fn in_memory(req: &IncomingMessage, on_write: impl Fn(&Bytes) + 'static) -> Self {
        let this = Self::new(req);
        *this.0.o.tap.borrow_mut() = Some(Rc::new(on_write));
        let o = Rc::downgrade(&this.0.o);
        *this.0.o.on_done.borrow_mut() = Some(Box::new(move || {
            next_tick(move || {
                if let Some(m) = o.upgrade().as_ref().and_then(OutgoingMessage::of) {
                    m.emit_close(true);
                }
            })
        }));
        // The headers of `writeHead` show in `getHeaders()`.
        this.0.o.out_headers.borrow_mut().get_or_insert_default();
        // A new socket has no response yet.
        let _ = this.assign_socket(Socket::mock("127.0.0.1"));
        this
    }
    /// `a === b`.
    pub fn is_same(&self, other: &ServerResponse) -> bool {
        self.0.is_same(&other.0)
    }
    /// `response.req`.
    pub fn req(&self) -> Option<IncomingMessage> {
        self.0.o.req.borrow().clone()
    }
    /// `response.statusCode`: 200 unless set.
    pub fn status_code(&self) -> i64 {
        self.0.o.status_code.get()
    }
    /// `response.statusCode = status`: sent with the first byte of the body.
    pub fn set_status_code(&self, status: i64) -> &Self {
        self.0.o.status_code.set(status);
        self
    }
    /// `response.statusMessage`.
    pub fn status_message(&self) -> Option<String> {
        self.0.o.status_message.borrow().clone()
    }
    /// `response.statusMessage = text`.
    pub fn set_status_message(&self, text: impl Into<String>) -> &Self {
        *self.0.o.status_message.borrow_mut() = Some(text.into());
        self
    }
    /// `response.assignSocket(socket)`: what is written goes there from now on. Any `Duplex` does.
    pub fn assign_socket(&self, socket: impl Into<Socket>) -> Result<()> {
        let socket = socket.into();
        if socket.message().is_some() {
            return Err(Error::node("Error", "ERR_HTTP_SOCKET_ASSIGNED", "ServerResponse has an already assigned socket"));
        }
        socket.set_message(Some(&self.0));
        let s = socket.downgrade();
        let sub = socket.on_close(move || {
            if let Some(m) = s.upgrade().and_then(|s| s.message()).filter(|m| m.o.response) {
                m.emit_close(true);
            }
        });
        *self.0.o.on_socket_close.borrow_mut() = Some(sub);
        self.0.set_socket(Some(socket.clone()));
        self.0.o.on_socket.emit(&socket);
        self.0.flush();
        Ok(())
    }
    /// `response.detachSocket(socket)`.
    pub fn detach_socket(&self, socket: &Socket) {
        if let Some(s) = self.0.o.on_socket_close.take() {
            s.off();
        }
        socket.set_message(None);
        self.0.set_socket(None);
    }
    /// `response.writeHead(status, headers)`: sends the head with the first byte of the body (or `end`). Fails when it
    /// was sent already, or for a status or header HTTP does not allow. Pass `()` for no headers.
    pub fn write_head(&self, status: i64, headers: impl Into<HeadersInit>) -> Result<&Self> {
        self.write_head_now(status, None, headers.into())
    }
    /// `response.writeHead(status, statusMessage, headers)`.
    pub fn write_head_with(&self, status: i64, status_message: &str, headers: impl Into<HeadersInit>) -> Result<&Self> {
        self.write_head_now(status, Some(status_message), headers.into())
    }
    fn write_head_now(&self, status: i64, reason: Option<&str>, headers: HeadersInit) -> Result<&Self> {
        let o = &self.0.o;
        if self.headers_sent() {
            return Err(headers_sent("write"));
        }
        if !(100..=999).contains(&status) {
            return Err(invalid_status_code(status));
        }
        let message = match reason {
            Some(r) => r.to_string(),
            None => self.status_message().filter(|m| !m.is_empty()).unwrap_or_else(|| status_text(status).unwrap_or("unknown").into()),
        };
        *o.status_message.borrow_mut() = Some(message.clone());
        o.status_code.set(status);
        let own = if o.out_headers.borrow().is_some() {
            match headers {
                HeadersInit::List(list) => {
                    for (name, _) in &list {
                        self.remove_header(name)?;
                    }
                    for (name, value) in list.into_iter().filter(|(n, _)| !n.is_empty()) {
                        self.append_header(&name, value)?;
                    }
                }
                HeadersInit::Object(all) => {
                    for (name, value) in all.0.into_iter().filter(|(n, _)| !n.is_empty()) {
                        self.set_header(&name, value)?;
                    }
                }
            }
            None
        } else {
            Some(headers)
        };
        if has_invalid_header_char(&message) {
            return Err(invalid_char("statusMessage", None));
        }
        if matches!(status, 204 | 304 | 100..=199) {
            o.has_body.set(false);
        }
        if o.expect_continue.get() && !o.sent100.get() {
            o.should_keep_alive.set(false);
        }
        self.0.store_header(format!("HTTP/1.1 {status} {message}\r\n"), own)?;
        Ok(self)
    }
    pub(crate) fn implicit_header(&self) -> Result<()> {
        self.write_head(self.status_code(), ()).map(|_| ())
    }
    /// `response.writeInformation(status, headers)`: a 1xx before the answer.
    pub fn write_information(&self, status: i64, headers: impl Into<HeadersInit>) -> Result<()> {
        if self.headers_sent() {
            return Err(headers_sent("write"));
        }
        if !(100..=199).contains(&status) {
            return Err(Error::node(
                "RangeError",
                "ERR_OUT_OF_RANGE",
                format!("The value of \"statusCode\" is out of range. It must be >= 100 && <= 199. Received {status}"),
            ));
        }
        if status == 101 {
            return Err(invalid_status_code(status));
        }
        let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status).unwrap_or("unknown"));
        for (name, value) in headers.into().entries() {
            validate_header_name(&name, "Header name")?;
            validate_header_value(&name, &value)?;
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        self.0.write_raw(latin1(&head).into(), Text::Latin1, None);
        Ok(())
    }
    /// `response.writeContinue()`.
    pub fn write_continue(&self) -> Result<()> {
        self.write_information(100, ())?;
        self.0.o.sent100.set(true);
        Ok(())
    }
    /// `response.writeProcessing()`.
    pub fn write_processing(&self) -> Result<()> {
        self.write_information(102, ())
    }
}

/// `http.createServer(options)`. Milliseconds; `None` is Node's default.
#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// How long a whole request may take to arrive: 300000 by default, 0 for ever.
    pub request_timeout: Option<i64>,
    /// How long its headers may: 60000 by default (never more than `request_timeout`).
    pub headers_timeout: Option<i64>,
    /// How long an idle connection waits for another request: 5000 by default, 0 for ever.
    pub keep_alive_timeout: Option<i64>,
    /// What is added to `keep_alive_timeout` before the socket really closes: 1000 by default.
    pub keep_alive_timeout_buffer: Option<i64>,
    /// How often the two request timeouts are checked: 30000 by default.
    pub connections_checking_interval: Option<i64>,
    /// Bytes of request line and headers: 16384 by default.
    pub max_header_size: Option<usize>,
    /// `requireHostHeader: false`: take an HTTP/1.1 request without `Host`.
    pub no_require_host_header: bool,
    /// `joinDuplicateHeaders`.
    pub join_duplicate_headers: bool,
    /// `rejectNonStandardBodyWrites`.
    pub reject_non_standard_body_writes: bool,
    /// `noDelay: false`.
    pub no_no_delay: bool,
    pub keep_alive: bool,
    pub keep_alive_initial_delay: i64,
    pub high_water_mark: Option<usize>,
}

/// One connection's place in `closeIdleConnections`, `closeAllConnections` and the request timeouts.
pub(crate) struct ConnectionEntry {
    list: Weak<RefCell<Vec<Rc<ConnectionEntry>>>>,
    socket: WeakSocket,
    /// When its current request began (or it connected); `None` while it waits for another one.
    began: Cell<Option<f64>>,
    headers_done: Cell<bool>,
}
impl ConnectionEntry {
    pub fn message_began(&self) {
        if self.began.get().is_none() {
            self.began.set(Some(clock()));
        }
        self.headers_done.set(false);
    }
    pub fn headers_done(&self) {
        self.headers_done.set(true);
    }
    pub fn message_done(&self) {
        self.began.set(None);
    }
    pub fn remove(self: &Rc<Self>) {
        if let Some(l) = self.list.upgrade() {
            l.borrow_mut().retain(|e| !Rc::ptr_eq(e, self));
        }
    }
}
/// Milliseconds on the clock timers follow.
fn clock() -> f64 {
    thread_local!(static START: tokio::time::Instant = tokio::time::Instant::now());
    START.with(|s| tokio::time::Instant::now().saturating_duration_since(*s).as_secs_f64() * 1000.0)
}

/// `shouldUpgradeCallback`.
type ShouldUpgrade = Rc<dyn Fn(&IncomingMessage) -> bool>;
type Exchange = (IncomingMessage, ServerResponse);
type Upgrade = (IncomingMessage, Socket, Bytes);
struct Inner {
    net: RefCell<Option<net::Server>>,
    options: ServerOptions,
    request_timeout: Cell<i64>,
    headers_timeout: Cell<i64>,
    keep_alive_timeout: Cell<i64>,
    timeout: Cell<i64>,
    max_requests_per_socket: Cell<i64>,
    max_headers_count: Cell<Option<usize>>,
    /// `httpAllowHalfOpen`.
    allow_half_open: Cell<bool>,
    connections: Rc<RefCell<Vec<Rc<ConnectionEntry>>>>,
    /// Connections are only listed once the server listened.
    tracking: Cell<bool>,
    checking: RefCell<Option<Timer>>,
    request: Emitter<Exchange>,
    check_continue: Emitter<Exchange>,
    check_expectation: Emitter<Exchange>,
    upgrade: Emitter<Upgrade>,
    connect: Emitter<Upgrade>,
    connection: Emitter<Socket>,
    client_error: Emitter<(Error, Socket)>,
    timed_out: Emitter<Socket>,
    drop_request: Emitter<(IncomingMessage, Socket)>,
    should_upgrade: RefCell<Option<ShouldUpgrade>>,
}

/// `http.Server`. Dropping every handle does not close it.
#[derive(Clone)]
pub struct Server(Rc<Inner>);
/// A handle that does not keep the server alive.
#[derive(Clone)]
pub struct WeakServer(Weak<Inner>);
impl WeakServer {
    pub fn upgrade(&self) -> Option<Server> {
        self.0.upgrade().map(Server)
    }
}

/// `http.createServer(listener)`. The listener runs at once with the request's head; an `async` one is
/// `|req, res| { spawn(handle(req.clone(), res.clone())).detach(); }`.
pub fn create_server(on_request: impl Fn(&IncomingMessage, &ServerResponse) + 'static) -> Server {
    let server = Server::new(ServerOptions::default());
    server.on_request(on_request);
    server
}
/// `http.createServer(options, listener)`.
pub fn create_server_with(options: ServerOptions, on_request: impl Fn(&IncomingMessage, &ServerResponse) + 'static) -> Server {
    let server = Server::new(options);
    server.on_request(on_request);
    server
}

/// What `connectionListenerInternal` keeps for one connection.
pub(crate) struct State {
    server: Server,
    socket: Socket,
    parser: Rc<HttpParser>,
    outgoing: RefCell<VecDeque<ServerResponse>>,
    incoming: RefCell<VecDeque<IncomingMessage>>,
    outgoing_data: Cell<i64>,
    requests: Cell<i64>,
    keep_alive_timeout_set: Cell<bool>,
    listeners: RefCell<Vec<Subscription>>,
    on_error: RefCell<Option<Subscription>>,
}

impl Server {
    /// `new http.Server(options)`.
    pub fn new(options: ServerOptions) -> Self {
        let request_timeout = options.request_timeout.unwrap_or(300_000);
        Self(Rc::new(Inner {
            net: RefCell::default(),
            request_timeout: Cell::new(request_timeout),
            headers_timeout: Cell::new(options.headers_timeout.unwrap_or(60_000.min(request_timeout))),
            keep_alive_timeout: Cell::new(options.keep_alive_timeout.unwrap_or(5_000)),
            options,
            timeout: Cell::new(0),
            max_requests_per_socket: Cell::new(0),
            max_headers_count: Cell::new(None),
            allow_half_open: Cell::new(false),
            connections: Rc::default(),
            tracking: Cell::new(false),
            checking: RefCell::default(),
            request: Emitter::new(),
            check_continue: Emitter::new(),
            check_expectation: Emitter::new(),
            upgrade: Emitter::new(),
            connect: Emitter::new(),
            connection: Emitter::new(),
            client_error: Emitter::new(),
            timed_out: Emitter::new(),
            drop_request: Emitter::new(),
            should_upgrade: RefCell::default(),
        }))
    }
    /// A handle that does not keep the server alive, for closures the server itself owns.
    pub fn downgrade(&self) -> WeakServer {
        WeakServer(Rc::downgrade(&self.0))
    }
    /// `a === b`.
    pub fn is_same(&self, other: &Server) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// The `net.Server` under it, made when first asked for.
    pub fn net(&self) -> net::Server {
        if let Some(n) = &*self.0.net.borrow() {
            return n.clone();
        }
        let o = &self.0.options;
        let options = net::ServerOptions {
            allow_half_open: true,
            no_delay: !o.no_no_delay,
            keep_alive: o.keep_alive,
            keep_alive_initial_delay: o.keep_alive_initial_delay,
            high_water_mark: o.high_water_mark,
            ..Default::default()
        };
        let this = self.downgrade();
        let made = net::create_server(options, move |socket| {
            if let Some(s) = this.upgrade() {
                s.emit_connection(socket.clone());
            }
        });
        let this = self.downgrade();
        made.on_listening(move || {
            if let Some(s) = this.upgrade() {
                s.track_connections();
            }
        });
        *self.0.net.borrow_mut() = Some(made.clone());
        made
    }
    /// `server.listen(options)`: resolves at `listening`, rejects with what the `error` event would say. Takes a port, a
    /// `(port, host)` or a socket path; one that needs no lookup is bound before this returns.
    pub fn listen(&self, options: impl Into<ListenOptions>) -> Promise<Result<()>> {
        self.net().listen(options)
    }
    /// `server.close(callback)`: stops listening, closes idle connections, and resolves once the others ended.
    pub fn close(&self) -> Promise<Result<()>> {
        self.close_idle_connections();
        if let Some(t) = self.0.checking.take() {
            t.clear();
        }
        self.net().close()
    }
    /// `server.closeAllConnections()`: destroys them, busy or not. Upgraded ones are no longer the server's,
    /// and one handed to a server that never listened is not counted.
    pub fn close_all_connections(&self) {
        let all: Vec<_> = self.0.connections.borrow().iter().filter_map(|c| c.socket.upgrade()).collect();
        all.iter().for_each(|s| s.destroy());
    }
    /// `server.closeIdleConnections()`: those between requests. One that never sent any is not idle.
    pub fn close_idle_connections(&self) {
        let idle: Vec<_> = self.0.connections.borrow().iter().filter(|c| c.began.get().is_none()).filter_map(|c| c.socket.upgrade()).collect();
        for s in idle {
            if s.message().is_none_or(|m| m.o.finished.get()) {
                s.destroy();
            }
        }
    }
    /// `server.listening`.
    pub fn listening(&self) -> bool {
        self.net().listening()
    }
    /// `server.address()`: `None` when not listening.
    pub fn address(&self) -> Option<Address> {
        self.net().address()
    }
    /// `server.address() as AddressInfo`: `None` for a unix socket too.
    pub fn address_info(&self) -> Option<AddressInfo> {
        self.net().address_info()
    }
    /// `(server.address() as AddressInfo).port`; 0 when it has none.
    pub fn port(&self) -> u16 {
        self.net().port()
    }
    /// `getConnections`: how many are open.
    pub fn connections(&self) -> usize {
        self.net().connections()
    }
    /// `ref()`: nothing to do here (the process exits explicitly).
    pub fn ref_(&self) {}
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}
    /// `server.requestTimeout = ms`.
    pub fn set_request_timeout(&self, ms: i64) {
        self.0.request_timeout.set(ms);
    }
    /// `server.headersTimeout = ms`.
    pub fn set_headers_timeout(&self, ms: i64) {
        self.0.headers_timeout.set(ms);
    }
    /// `server.keepAliveTimeout = ms`.
    pub fn set_keep_alive_timeout(&self, ms: i64) {
        self.0.keep_alive_timeout.set(ms);
    }
    /// `server.keepAliveTimeout`.
    pub fn keep_alive_timeout(&self) -> i64 {
        self.0.keep_alive_timeout.get()
    }
    /// `server.setTimeout(ms)`: closes a connection idle for that long; 0, the default, never does.
    pub fn set_timeout(&self, ms: i64) {
        self.0.timeout.set(ms);
    }
    /// `server.maxRequestsPerSocket = n`; 0 for any number.
    pub fn set_max_requests_per_socket(&self, n: i64) {
        self.0.max_requests_per_socket.set(n);
    }
    /// `server.maxHeadersCount = n`; 0 for any number. 1000 by default.
    pub fn set_max_headers_count(&self, n: usize) {
        self.0.max_headers_count.set(Some(n));
    }
    /// `server.httpAllowHalfOpen = on`: a client that ended may still get its answers.
    pub fn set_http_allow_half_open(&self, on: bool) {
        self.0.allow_half_open.set(on);
    }
    /// `shouldUpgradeCallback`: whether an `Upgrade` request goes to `on_upgrade` (by default, when anyone listens there).
    pub fn set_should_upgrade(&self, f: impl Fn(&IncomingMessage) -> bool + 'static) {
        *self.0.should_upgrade.borrow_mut() = Some(Rc::new(f));
    }

    /// `on("request", f)`.
    pub fn on_request(&self, f: impl Fn(&IncomingMessage, &ServerResponse) + 'static) -> Subscription {
        self.0.request.on(move |(req, res)| f(req, res))
    }
    /// `on("checkContinue", f)`: takes over a request that said `Expect: 100-continue`.
    pub fn on_check_continue(&self, f: impl Fn(&IncomingMessage, &ServerResponse) + 'static) -> Subscription {
        self.0.check_continue.on(move |(req, res)| f(req, res))
    }
    /// `on("checkExpectation", f)`: any other `Expect`.
    pub fn on_check_expectation(&self, f: impl Fn(&IncomingMessage, &ServerResponse) + 'static) -> Subscription {
        self.0.check_expectation.on(move |(req, res)| f(req, res))
    }
    /// `on("upgrade", (request, socket, head) => …)`: the socket is the listener's from here on; no HTTP listener is
    /// left on it.
    pub fn on_upgrade(&self, f: impl Fn(&IncomingMessage, &Socket, &Bytes) + 'static) -> Subscription {
        self.0.upgrade.on(move |(req, socket, head)| f(req, socket, head))
    }
    /// `on("connect", (request, socket, head) => …)`: a `CONNECT` request.
    pub fn on_connect(&self, f: impl Fn(&IncomingMessage, &Socket, &Bytes) + 'static) -> Subscription {
        self.0.connect.on(move |(req, socket, head)| f(req, socket, head))
    }
    /// `on("connection", f)`.
    pub fn on_connection(&self, f: impl Fn(&Socket) + 'static) -> Subscription {
        self.0.connection.on(f)
    }
    /// `on("clientError", (error, socket) => …)`: takes over answering a broken request; the socket must be closed.
    pub fn on_client_error(&self, f: impl Fn(&Error, &Socket) + 'static) -> Subscription {
        self.0.client_error.on(move |(e, s)| f(e, s))
    }
    /// `on("timeout", f)`: a connection was idle for `set_timeout`'s time; without a listener it is closed.
    pub fn on_timeout(&self, f: impl Fn(&Socket) + 'static) -> Subscription {
        self.0.timed_out.on(f)
    }
    /// `on("dropRequest", f)`: one past `maxRequestsPerSocket`.
    pub fn on_drop_request(&self, f: impl Fn(&IncomingMessage, &Socket) + 'static) -> Subscription {
        self.0.drop_request.on(move |(r, s)| f(r, s))
    }
    /// `on("listening", f)`.
    pub fn on_listening(&self, f: impl Fn() + 'static) -> Subscription {
        self.net().on_listening(f)
    }
    /// `on("close", f)`.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.net().on_close(f)
    }
    /// `on("error", f)`: a failure while listening, not one of `listen` itself.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.net().on_error(f)
    }
    /// `server.emit("request", req, res)`: answers a request made in memory.
    pub fn emit_request(&self, req: &IncomingMessage, res: &ServerResponse) -> bool {
        self.0.request.emit(&(req.clone(), res.clone()))
    }
    /// `server.emit("upgrade", req, socket, head)`.
    pub fn emit_upgrade(&self, req: &IncomingMessage, socket: &Socket, head: &Bytes) -> bool {
        self.0.upgrade.emit(&(req.clone(), socket.clone(), head.clone()))
    }
    /// `server.emit("connection", stream)`: serves HTTP on any duplex. Returns what `req.socket()` will be.
    pub fn emit_connection(&self, stream: impl Into<Socket>) -> Socket {
        let socket = stream.into();
        self.serve(&socket);
        self.0.connection.emit(&socket);
        socket
    }

    /// `setupConnectionsTracking`.
    pub(crate) fn track_connections(&self) {
        self.0.tracking.set(true);
        let this = self.downgrade();
        let every = self.0.options.connections_checking_interval.unwrap_or(30_000);
        let timer = set_interval(every, move || {
            if let Some(s) = this.upgrade() {
                s.check_connections();
            }
        });
        if let Some(old) = self.0.checking.replace(Some(timer)) {
            old.clear();
        }
    }
    fn check_connections(&self) {
        let (headers, request) = (self.0.headers_timeout.get().max(0) as f64, self.0.request_timeout.get().max(0) as f64);
        if headers == 0.0 && request == 0.0 {
            return;
        }
        let now = clock();
        let late = |c: &&Rc<ConnectionEntry>| {
            c.began.get().is_some_and(|b| (headers > 0.0 && !c.headers_done.get() && b < now - headers) || (request > 0.0 && b < now - request))
        };
        let expired: Vec<_> = self.0.connections.borrow().iter().filter(late).cloned().collect();
        for c in expired {
            // Told once: the connection is on its way out.
            c.began.set(Some(f64::INFINITY));
            if let Some(state) = c.socket.upgrade().and_then(|s| s.parser()).and_then(|p| p.state()) {
                state.failed(Error::node("Error", "ERR_HTTP_REQUEST_TIMEOUT", "Request timeout"));
            }
        }
    }

    /// `connectionListenerInternal`.
    fn serve(&self, socket: &Socket) {
        let i = &self.0;
        if i.timeout.get() != 0 {
            socket.set_timeout(i.timeout.get());
        }
        let pairs = i.max_headers_count.get().map_or(2000, |n| n * 2);
        let parser = HttpParser::new(Kind::Request, socket, i.options.max_header_size.unwrap_or(0), pairs, i.options.join_duplicate_headers);
        let entry = Rc::new(ConnectionEntry {
            list: Rc::downgrade(&i.connections),
            socket: socket.downgrade(),
            began: Cell::new(Some(clock())),
            headers_done: Cell::new(false),
        });
        if i.tracking.get() {
            i.connections.borrow_mut().push(entry.clone());
            *parser.entry.borrow_mut() = Some(entry);
        }
        *socket.0.parser.borrow_mut() = Some(parser.clone());
        let state = Rc::new(State {
            server: self.clone(),
            socket: socket.clone(),
            parser: parser.clone(),
            outgoing: RefCell::default(),
            incoming: RefCell::default(),
            outgoing_data: Cell::new(0),
            requests: Cell::new(0),
            keep_alive_timeout_set: Cell::new(false),
            listeners: RefCell::default(),
            on_error: RefCell::default(),
        });
        parser.set_state(&state);
        let (t, d, e, n, c, r) = (state.clone(), state.clone(), state.clone(), state.clone(), state.clone(), state.clone());
        let listeners = vec![
            socket.on_timeout(move || t.timed_out()),
            socket.on_data(move |chunk| d.data(chunk)),
            socket.on_end(move || n.ended()),
            socket.on_close(move || c.closed()),
            socket.on_drain(move || r.drained()),
        ];
        let on_error = socket.on_error(move |error| e.failed(error.clone()));
        *state.on_error.borrow_mut() = Some(on_error);
        *state.listeners.borrow_mut() = listeners;
        let s = Rc::downgrade(&state);
        *parser.on_incoming.borrow_mut() = Some(Box::new(move |req, keep_alive| s.upgrade().map_or(Skip::None, |s| s.incoming(req, keep_alive))));
        let paused = socket.clone();
        socket.on_resume(move || {
            if paused.0.paused.get() {
                paused.pause();
            }
        });
        socket.0.paused.set(false);
    }
}

impl State {
    fn data(self: &Rc<Self>, chunk: &Bytes) {
        let read = self.parser.execute(chunk);
        self.executed(read, chunk);
    }
    fn executed(self: &Rc<Self>, read: Result<usize>, chunk: &Bytes) {
        let read = match read {
            Err(e) => return self.failed(e),
            Ok(n) => n,
        };
        let Some(req) = self.parser.incoming() else { return };
        if req.upgrade() {
            let socket = &self.socket;
            self.listeners.take().iter().for_each(Subscription::off);
            if let Some(s) = self.on_error.take() {
                s.off();
            }
            let _ = self.parser.finish();
            self.free_parser();
            let server = &self.server.0;
            let listeners = if req.method() == "CONNECT" { &server.connect } else { &server.upgrade };
            if listeners.listener_count() > 0 {
                socket.reset_flowing();
                listeners.emit(&(req, socket.clone(), chunk.slice(read.min(chunk.len())..)));
            } else {
                socket.destroy();
            }
        } else if req.method() == "PRI" {
            self.socket.destroy();
        }
        self.parser.paused.set(self.socket.0.paused.get());
    }
    fn free_parser(&self) {
        self.parser.free();
        let old = self.socket.0.parser.take();
        drop(old);
    }
    fn ended(self: &Rc<Self>) {
        if let Err(e) = self.parser.finish() {
            return self.failed(e);
        }
        if !self.server.0.allow_half_open.get() {
            self.socket.end();
        } else if let Some(res) = self.outgoing.borrow().back() {
            res.o.last.set(true);
        } else if let Some(m) = self.socket.message() {
            m.o.last.set(true);
        } else {
            self.socket.end();
        }
    }
    fn closed(&self) {
        self.free_parser();
        loop {
            let next = self.incoming.borrow_mut().pop_front();
            let Some(req) = next else { break };
            req.reset("aborted");
        }
        loop {
            let next = self.outgoing.borrow_mut().pop_front();
            let Some(res) = next else { break };
            res.destroy_with(conn_reset("aborted"));
        }
    }
    fn update_outgoing(&self, delta: i64) {
        self.outgoing_data.set(self.outgoing_data.get() + delta);
        self.drained();
    }
    fn drained(&self) {
        let socket = &self.socket;
        let stop = self.outgoing_data.get() > socket.writable_high_water_mark() as i64;
        if socket.0.paused.get() && !stop {
            socket.0.paused.set(false);
            self.parser.paused.set(false);
            socket.resume();
        }
        if let Some(m) = socket.message()
            && !m.o.finished.get()
            && m.o.need_drain.get()
            && m.writable_length() == 0
        {
            m.o.need_drain.set(false);
            m.emit_legacy(rt_fs::stream::Event::Drain);
        }
    }
    fn timed_out(&self) {
        let req = self.socket.parser().and_then(|p| p.incoming()).filter(|r| !r.complete());
        let a = req.is_some_and(|r| r.i.on_timeout.emit(&()));
        let b = self.socket.message().is_some_and(|m| m.o.on_timeout.emit(&()));
        let c = self.server.0.timed_out.emit(&self.socket);
        if !a && !b && !c {
            self.socket.destroy();
        }
    }
    /// `socketOnError`.
    pub fn failed(self: &Rc<Self>, error: Error) {
        if let Some(s) = self.on_error.take() {
            s.off();
        }
        let socket = &self.socket;
        if socket.error_listener_count() == 0 {
            socket.on_error(|_| {});
        }
        if self.server.0.client_error.emit(&(error.clone(), socket.clone())) {
            return;
        }
        if socket.writable() && socket.message().is_none_or(|m| !m.header_was_sent()) {
            let status = match error.code() {
                Some("HPE_HEADER_OVERFLOW") => 431,
                Some("HPE_CHUNK_EXTENSIONS_OVERFLOW") => 413,
                Some("ERR_HTTP_REQUEST_TIMEOUT") => 408,
                _ => 400,
            };
            socket.write(format!("HTTP/1.1 {status} {}\r\nConnection: close\r\n\r\n", status_text(status).unwrap_or_default()));
        }
        socket.destroy_with(error);
    }
    /// `parserOnIncoming`.
    fn incoming(self: &Rc<Self>, req: &IncomingMessage, keep_alive: bool) -> Skip {
        let (server, socket) = (&self.server.0, &self.socket);
        if self.keep_alive_timeout_set.replace(false) {
            socket.set_timeout(server.timeout.get());
        }
        if req.upgrade() {
            let wanted = req.method() == "CONNECT" || {
                let ask = server.should_upgrade.borrow().clone();
                ask.map_or_else(|| server.upgrade.listener_count() > 0, |f| f(req))
            };
            req.i.upgrade.set(wanted);
            if wanted {
                return Skip::Upgrade;
            }
        }
        self.incoming.borrow_mut().push_back(req.clone());
        if !socket.0.paused.get() && (socket.writable_need_drain() || self.outgoing_data.get() >= socket.writable_high_water_mark() as i64) {
            socket.0.paused.set(true);
            socket.pause();
        }
        let res = ServerResponse::with(req, Some(socket.writable_high_water_mark()));
        let o = &res.0.o;
        o.reject_body.set(server.options.reject_non_standard_body_writes);
        o.keep_alive_timeout.set(server.keep_alive_timeout.get());
        o.max_requests_per_socket.set(server.max_requests_per_socket.get());
        let this = Rc::downgrade(self);
        *o.on_pending_data.borrow_mut() = Some(Rc::new(move |delta| {
            if let Some(s) = this.upgrade() {
                s.update_outgoing(delta);
            }
        }));
        o.should_keep_alive.set(keep_alive);
        if socket.message().is_some() {
            self.outgoing.borrow_mut().push_back(res.clone());
        } else {
            let _ = res.assign_socket(socket.clone());
        }
        let (this, req2, o2) = (self.clone(), req.clone(), Rc::downgrade(o));
        *o.on_done.borrow_mut() = Some(Box::new(move || {
            if let Some(m) = o2.upgrade().and_then(|o| OutgoingMessage::of(&o)) {
                this.response_done(&req2, &ServerResponse(m));
            }
        }));
        // An answer of the server's own cannot fail: its headers are fixed.
        let answer = |status: i64, headers: HttpHeaders| {
            let _ = res.write_head(status, headers);
            res.end();
        };
        if req.http_version_numbers() == (1, 1) {
            let headers = req.headers();
            if !server.options.no_require_host_header && !headers.has("host") {
                answer(400, [("Connection", "close")].into());
                return Skip::None;
            }
            let limit = server.max_requests_per_socket.get();
            if limit > 0 {
                self.requests.set(self.requests.get() + 1);
                o.max_requests_reached.set(limit <= self.requests.get());
            }
            if limit > 0 && limit < self.requests.get() {
                server.drop_request.emit(&(req.clone(), socket.clone()));
                answer(503, HttpHeaders::new());
                return Skip::None;
            }
            if let Some(expect) = headers.value("expect") {
                let exchange = (req.clone(), res.clone());
                if has_word(&expect.to_string(), "100-continue") {
                    o.expect_continue.set(true);
                    if server.check_continue.listener_count() > 0 {
                        server.check_continue.emit(&exchange);
                    } else {
                        let _ = res.write_continue();
                        server.request.emit(&exchange);
                    }
                } else if server.check_expectation.listener_count() > 0 {
                    server.check_expectation.emit(&exchange);
                } else {
                    answer(417, HttpHeaders::new());
                }
                return Skip::None;
            }
        }
        server.request.emit(&(req.clone(), res));
        Skip::None
    }
    /// `resOnFinish`.
    fn response_done(self: &Rc<Self>, req: &IncomingMessage, res: &ServerResponse) {
        let (server, socket) = (&self.server.0, &self.socket);
        req.detach_abort_signal();
        self.incoming.borrow_mut().pop_front();
        if !req.i.consuming.get() && !req.resume_scheduled() {
            req.dump();
        }
        res.detach_socket(socket);
        self.clear_incoming(req);
        let gone = res.0.clone();
        next_tick(move || gone.emit_close(true));
        if res.0.o.last.get() {
            socket.destroy_soon();
            return;
        }
        let next = self.outgoing.borrow_mut().pop_front();
        match next {
            Some(m) => {
                let _ = m.assign_socket(socket.clone());
            }
            None => {
                let keep = server.keep_alive_timeout.get().max(0);
                if keep > 0 {
                    socket.set_timeout(keep + server.options.keep_alive_timeout_buffer.unwrap_or(1000).max(0));
                    self.keep_alive_timeout_set.set(true);
                }
            }
        }
    }
    fn clear_incoming(self: &Rc<Self>, req: &IncomingMessage) {
        let Some(parser) = req.socket().and_then(|s| s.parser()) else { return };
        if !parser.incoming().is_some_and(|i| i.is_same(req)) {
            return;
        }
        if req.readable_ended() {
            let old = parser.incoming.take();
            drop(old);
        } else {
            let (this, r) = (self.clone(), req.downgrade());
            req.on_end(move || {
                if let Some(r) = r.upgrade() {
                    this.clear_incoming(&r);
                }
            });
        }
    }
}
