//! `http.request` and `https.request` (`_http_client.js`).
use crate::agent::{Agent, AgentOptions, Target, global_agent, global_https_agent, invalid_protocol};
use crate::common::*;
use crate::glue::HttpParser;
use crate::incoming::IncomingMessage;
use crate::outgoing::OutgoingMessage;
use crate::parser::{Kind, Skip};
use crate::socket::Socket;
use crate::tls::TlsOptions;
use bytes::Bytes;
use rt_core::abort::{AbortSignal, node_abort_error};
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::Deferred;
use rt_core::{Error, Promise, Result, next_tick};
use rt_fs::stream::{AnyStream, Event, FinishedOptions, Stream, Writable, finished_cb};
use rt_js::url::Url;
use rt_process::dns::LookupFunction;
use rt_process::net::{self, ConnectOptions};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// `agent`.
#[derive(Clone, Default)]
pub enum AgentChoice {
    /// Not given: the global agent, which keeps connections alive.
    #[default]
    Global,
    /// `agent: false`: a connection of its own.
    New,
    Own(Agent),
}
impl From<Agent> for AgentChoice {
    fn from(a: Agent) -> Self {
        Self::Own(a)
    }
}
impl From<&Agent> for AgentChoice {
    fn from(a: &Agent) -> Self {
        Self::Own(a.clone())
    }
}
/// `createConnection`.
pub type CreateConnection = Rc<dyn Fn(&ConnectOptions) -> Result<Socket>>;

/// `http.request(options)`. `host` may be given as `hostname`, which wins.
#[derive(Clone, Default)]
pub struct RequestOptions {
    /// `http:` or `https:`; the module's by default.
    pub protocol: Option<String>,
    /// `localhost` by default.
    pub host: Option<String>,
    pub hostname: Option<String>,
    pub port: Option<u16>,
    /// `/` by default; with the query.
    pub path: Option<String>,
    /// `GET` by default.
    pub method: Option<String>,
    /// [`HeadersInit::raw`] sends exactly those, without a `Host` of its own.
    pub headers: HeadersInit,
    /// `user:password`.
    pub auth: Option<String>,
    pub agent: AgentChoice,
    /// A unix socket to use instead of host and port.
    pub socket_path: Option<String>,
    /// Milliseconds of idleness until the `timeout` event.
    pub timeout: Option<i64>,
    /// An abort destroys the request with an `AbortError`.
    pub signal: Option<AbortSignal>,
    /// `lookup`: resolves the host, for pinned addresses.
    pub lookup: Option<LookupFunction>,
    pub family: u8,
    pub local_address: Option<String>,
    pub max_header_size: Option<usize>,
    pub join_duplicate_headers: bool,
    /// `setHost: false`.
    pub no_set_host: bool,
    /// `setDefaultHeaders: false`: no `Host`, `Connection`, `Content-Length` or `Transfer-Encoding` of its own.
    pub no_default_headers: bool,
    pub high_water_mark: Option<usize>,
    /// `defaultPort`: the port left out of `Host`; the agent's when `None`.
    pub default_port: Option<u16>,
    /// Makes the connection instead of an agent.
    pub create_connection: Option<CreateConnection>,
    /// `ca`, `servername`, `rejectUnauthorized`… for `https`.
    pub tls: Option<TlsOptions>,
}
impl RequestOptions {
    /// `urlToHttpOptions(url)`.
    pub fn from_url(url: &Url) -> Self {
        let host = url.hostname();
        let decode = |t: &str| rt_js::uri::decode_uri_component(t).unwrap_or_else(|_| t.into());
        let auth = (!url.username().is_empty() || !url.password().is_empty()).then(|| format!("{}:{}", decode(url.username()), decode(url.password())));
        Self {
            protocol: Some(url.protocol().into()),
            hostname: Some(host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host).into()),
            path: Some(format!("{}{}", url.pathname(), url.search())),
            port: url.port().parse().ok(),
            auth,
            ..Default::default()
        }
    }
    /// `{ ...this, ...over }`: what `over` says wins.
    fn over(self, over: RequestOptions) -> Self {
        Self {
            protocol: over.protocol.or(self.protocol),
            host: over.host.or(self.host),
            hostname: over.hostname.or(self.hostname),
            port: over.port.or(self.port),
            path: over.path.or(self.path),
            auth: over.auth.or(self.auth),
            ..over
        }
    }
}

#[derive(Default)]
struct Listeners {
    data: Option<Subscription>,
    end: Option<Subscription>,
    close: Option<Subscription>,
    drain: Option<Subscription>,
    error: Option<Subscription>,
    /// `timeoutCb` on the socket.
    timeout: Option<Subscription>,
    response_timeout: Option<Subscription>,
}
/// What a `ClientRequest` adds to an `OutgoingMessage`.
pub(crate) struct Part {
    method: String,
    path: String,
    host: String,
    protocol: String,
    agent: Option<Agent>,
    pub timeout: Cell<Option<i64>>,
    aborted: Cell<bool>,
    upgrade_or_connect: Cell<bool>,
    ended: Cell<bool>,
    pub reused: Cell<bool>,
    pub res: RefCell<Option<IncomingMessage>>,
    error: RefCell<Option<Error>>,
    parser: RefCell<Option<Rc<HttpParser>>>,
    max_header_size: usize,
    join_duplicate_headers: bool,
    listeners: RefCell<Listeners>,
    /// The timeout listener goes on the socket once there is one.
    want_timeout: Cell<bool>,
    timeout_on: Cell<bool>,
    signal: RefCell<Option<(AbortSignal, u64)>>,
    on_response: Emitter<IncomingMessage>,
    on_information: Emitter<IncomingMessage>,
    on_continue: Emitter<()>,
    on_abort: Emitter<()>,
    on_upgrade: Emitter<(IncomingMessage, Socket, Bytes)>,
    on_connect: Emitter<(IncomingMessage, Socket, Bytes)>,
}
impl Part {
    pub fn has_agent(&self) -> bool {
        self.agent.is_some()
    }
    /// The request is over: lets go of its listeners.
    pub fn release(&self) {
        if let Some((signal, id)) = self.signal.take() {
            signal.off(id);
        }
        self.on_information.remove_all();
        self.on_continue.remove_all();
        self.on_upgrade.remove_all();
        self.on_connect.remove_all();
    }
}

/// `http.ClientRequest`. It derefs to [`OutgoingMessage`] and so to a `Writable`: `write`, `end`, `on_error`, `on_close`,
/// `set_header`, and a body can be piped into it. Without an error listener a failure is uncaught, as in Node;
/// [`response`](Self::response) installs one.
#[derive(Clone)]
pub struct ClientRequest(OutgoingMessage);
impl Deref for ClientRequest {
    type Target = OutgoingMessage;
    fn deref(&self) -> &OutgoingMessage {
        &self.0
    }
}
impl AnyStream for ClientRequest {
    fn stream(&self) -> Stream {
        self.0.stream()
    }
}
impl From<ClientRequest> for Writable {
    fn from(r: ClientRequest) -> Self {
        r.0.as_writable().clone()
    }
}
impl std::fmt::Debug for ClientRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientRequest")
    }
}

/// `http.request(options)`: nothing is sent before `end()` or a `write`. Fails for options JS throws at.
pub fn request(options: RequestOptions) -> Result<ClientRequest> {
    ClientRequest::create(options, false)
}
/// `http.request(url, options)`.
pub fn request_url(url: &str, options: RequestOptions) -> Result<ClientRequest> {
    request(RequestOptions::from_url(&Url::parse(url)?).over(options))
}
/// `http.get(options)`: sent at once.
pub fn get(options: RequestOptions) -> Result<ClientRequest> {
    let req = request(options)?;
    req.end();
    Ok(req)
}
/// `https.request(options)`.
pub fn https_request(options: RequestOptions) -> Result<ClientRequest> {
    ClientRequest::create(options, true)
}
/// `https.request(url, options)`.
pub fn https_request_url(url: &str, options: RequestOptions) -> Result<ClientRequest> {
    https_request(RequestOptions::from_url(&Url::parse(url)?).over(options))
}
/// `https.get(options)`.
pub fn https_get(options: RequestOptions) -> Result<ClientRequest> {
    let req = https_request(options)?;
    req.end();
    Ok(req)
}

impl ClientRequest {
    pub(crate) fn from_message(m: OutgoingMessage) -> Self {
        Self(m)
    }
    pub(crate) fn part(&self) -> Rc<Part> {
        // Set where the request is made and never taken away.
        self.0.o.client.borrow().clone().unwrap_or_else(|| unreachable!("a client request has its part"))
    }
    fn create(options: RequestOptions, https: bool) -> Result<Self> {
        let agent = match options.agent {
            AgentChoice::Own(a) => Some(a),
            AgentChoice::New if https => Some(Agent::https(AgentOptions::default())),
            AgentChoice::New => Some(Agent::new(AgentOptions::default())),
            AgentChoice::Global if options.create_connection.is_some() => None,
            AgentChoice::Global if https => Some(global_https_agent()),
            AgentChoice::Global => Some(global_agent()),
        };
        let name = |https| if https { "https:" } else { "http:" };
        let protocol = options.protocol.filter(|p| !p.is_empty()).unwrap_or_else(|| name(https).into());
        let expected = name(agent.as_ref().map_or(https, Agent::is_https));
        if options.path.as_ref().is_some_and(|p| p.chars().any(|c| !('\u{21}'..='\u{ff}').contains(&c))) {
            return Err(Error::node("TypeError", "ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters"));
        }
        if protocol != expected {
            return Err(invalid_protocol(&protocol, expected));
        }
        let default_port = options.default_port.or_else(|| agent.as_ref().map(|a| if a.is_https() { 443 } else { 80 }));
        let port = options.port.filter(|p| *p != 0).or(default_port).unwrap_or(80);
        let full = |h: Option<String>| h.filter(|h| !h.is_empty());
        let host = full(options.hostname).or(full(options.host)).unwrap_or_else(|| "localhost".into());
        let method = match full(options.method) {
            Some(m) if !is_http_token(&m) => return Err(invalid_token("Method", &m)),
            Some(m) => m.to_uppercase(),
            None => "GET".into(),
        };
        let path = full(options.path).unwrap_or_else(|| "/".into());

        let message = OutgoingMessage::new(false, options.high_water_mark);
        let o = &message.o;
        if options.no_default_headers {
            message.remove_defaults();
        }
        o.use_chunked_by_default.set(!matches!(method.as_str(), "GET" | "HEAD" | "DELETE" | "OPTIONS" | "TRACE" | "CONNECT"));
        let keep = agent.as_ref().is_some_and(Agent::keeps_alive);
        if agent.is_some() {
            o.last.set(!keep);
            o.should_keep_alive.set(keep);
        }
        let first_line = format!("{method} {path} HTTP/1.1\r\n");
        *o.client.borrow_mut() = Some(Rc::new(Part {
            method,
            path,
            host: host.clone(),
            protocol,
            agent: agent.clone(),
            timeout: Cell::new(options.timeout),
            aborted: Cell::new(false),
            upgrade_or_connect: Cell::new(false),
            ended: Cell::new(false),
            reused: Cell::new(false),
            res: RefCell::default(),
            error: RefCell::default(),
            parser: RefCell::default(),
            max_header_size: options.max_header_size.unwrap_or(0),
            join_duplicate_headers: options.join_duplicate_headers,
            listeners: RefCell::default(),
            want_timeout: Cell::new(false),
            timeout_on: Cell::new(false),
            signal: RefCell::default(),
            on_response: Emitter::new(),
            on_information: Emitter::new(),
            on_continue: Emitter::new(),
            on_abort: Emitter::new(),
            on_upgrade: Emitter::new(),
            on_connect: Emitter::new(),
        }));
        let this = Self(message);
        if let Some(signal) = options.signal {
            this.watch(signal);
        }
        let mut host_header = host.clone();
        if host_header.matches(':').count() > 1 && !host_header.starts_with('[') {
            host_header = format!("[{host_header}]");
        }
        if Some(port) != default_port {
            host_header.push_str(&format!(":{port}"));
        }
        match options.headers {
            HeadersInit::List(list) => this.0.store_header(first_line, Some(HeadersInit::List(list)))?,
            HeadersInit::Object(all) => {
                for (name, value) in all.0 {
                    this.set_header(&name, value)?;
                }
                let empty = |name: &str| this.get_header(name).is_none_or(|v| v.as_str() == Some(""));
                if empty("host") && !options.no_set_host && !options.no_default_headers {
                    this.set_header("Host", host_header)?;
                }
                if let Some(auth) = options.auth.filter(|a| !a.is_empty() && empty("authorization")) {
                    this.set_header("Authorization", format!("Basic {}", rt_js::base64::encode(auth.as_bytes())))?;
                }
                if !empty("expect") {
                    this.0.store_header(first_line, None)?;
                }
            }
        }
        let net = ConnectOptions {
            path: options.socket_path.filter(|p| !p.is_empty()),
            port,
            host: Some(host),
            family: options.family,
            local_address: options.local_address,
            lookup: options.lookup,
            timeout: options.timeout.filter(|t| *t > 0),
            high_water_mark: options.high_water_mark,
            ..Default::default()
        };
        match (agent, options.create_connection) {
            (Some(agent), _) => agent.add_request(&this, Target { net, tls: options.tls, name: String::new() }),
            (None, create) => {
                this.o.last.set(true);
                this.o.should_keep_alive.set(false);
                let made = create.map_or_else(|| Ok(net::connect(net.clone()).into()), |f| f(&net));
                match made {
                    Ok(socket) => this.on_socket_given(Some(socket), None),
                    Err(e) => {
                        let this = this.clone();
                        next_tick(move || this.emit_error(&e));
                    }
                }
            }
        }
        Ok(this)
    }
    fn watch(&self, signal: AbortSignal) {
        if signal.aborted() {
            return self.destroy_now(Some(node_abort_error(signal.reason())));
        }
        let (this, s) = (Rc::downgrade(&self.0.o), signal.clone());
        let id = signal.on_abort(move |_| {
            if let Some(m) = this.upgrade().and_then(|o| OutgoingMessage::of(&o)) {
                m.destroy_now(Some(node_abort_error(s.reason())));
            }
        });
        *self.part().signal.borrow_mut() = Some((signal, id));
    }
    /// `emitErrorEvent`.
    fn emit_error(&self, error: &Error) {
        self.0.as_writable().emit_legacy_error(error);
    }

    /// `request.method`.
    pub fn method(&self) -> String {
        self.part().method.clone()
    }
    /// `request.path`.
    pub fn path(&self) -> String {
        self.part().path.clone()
    }
    /// `request.host`.
    pub fn host(&self) -> String {
        self.part().host.clone()
    }
    /// `request.protocol`.
    pub fn protocol(&self) -> String {
        self.part().protocol.clone()
    }
    /// `request.reusedSocket`: it went on a connection kept alive, which the server may have closed meanwhile.
    pub fn reused_socket(&self) -> bool {
        self.part().reused.get()
    }
    /// `request.aborted`.
    pub fn aborted(&self) -> bool {
        self.part().aborted.get()
    }
    /// `on("response", f)`. Without a listener the response's body is thrown away.
    pub fn on_response(&self, f: impl Fn(&IncomingMessage) + 'static) -> Subscription {
        self.part().on_response.on(f)
    }
    /// Waits for `response`, or for the `error` that came instead. Later errors of the request are swallowed: the
    /// response's body reports its own.
    pub fn response(&self) -> Promise<Result<IncomingMessage>> {
        let d = Deferred::new();
        let (ok, err, closed) = (d.clone(), d.clone(), d.clone());
        self.part().on_response.once(move |res| {
            ok.resolve(Ok(res.clone()));
        });
        self.on_error(move |e| {
            err.resolve(Err(e.clone()));
        });
        self.on_close(move || {
            closed.resolve(Err(conn_reset("socket hang up")));
        });
        d.promise()
    }
    /// `on("information", f)`: a 1xx; read its status and headers.
    pub fn on_information(&self, f: impl Fn(&IncomingMessage) + 'static) -> Subscription {
        self.part().on_information.on(f)
    }
    /// `on("continue", f)`.
    pub fn on_continue(&self, f: impl Fn() + 'static) -> Subscription {
        self.part().on_continue.on(move |()| f())
    }
    /// `on("abort", f)`.
    pub fn on_abort(&self, f: impl Fn() + 'static) -> Subscription {
        self.part().on_abort.on(move |()| f())
    }
    /// `on("upgrade", (response, socket, head) => …)`: the connection is the listener's from here on. Without a
    /// listener it is closed.
    pub fn on_upgrade(&self, f: impl Fn(&IncomingMessage, &Socket, &Bytes) + 'static) -> Subscription {
        self.part().on_upgrade.on(move |(res, socket, head)| f(res, socket, head))
    }
    /// `on("connect", (response, socket, head) => …)`: the answer to a `CONNECT`.
    pub fn on_connect(&self, f: impl Fn(&IncomingMessage, &Socket, &Bytes) + 'static) -> Subscription {
        self.part().on_connect.on(move |(res, socket, head)| f(res, socket, head))
    }
    /// `request.abort()`.
    pub fn abort(&self) {
        let part = self.part();
        if part.aborted.replace(true) {
            return;
        }
        next_tick(move || {
            part.on_abort.emit(&());
        });
        self.destroy_now(None);
    }
    /// `request.setTimeout(ms)`: `timeout` when the connection is idle that long; the request goes on unless destroyed.
    /// Counted from the connection being there.
    pub fn set_timeout(&self, ms: i64) {
        let part = self.part();
        if part.ended.get() {
            return;
        }
        self.listen_socket_timeout();
        let arm = move |s: &Socket| {
            if s.connecting() {
                let w = s.downgrade();
                s.once_connect(move || {
                    if let Some(s) = w.upgrade() {
                        s.set_timeout(ms);
                    }
                });
            } else {
                s.set_timeout(ms);
            }
        };
        match self.socket() {
            Some(s) => arm(&s),
            None => {
                self.0.o.on_socket.once(arm);
            }
        }
    }
    /// `request.setTimeout(ms, callback)`.
    pub fn set_timeout_cb(&self, ms: i64, f: impl Fn() + 'static) {
        if self.part().ended.get() {
            return;
        }
        self.once_timeout(f);
        self.set_timeout(ms);
    }
    /// `request.setNoDelay(on)`.
    pub fn set_no_delay(&self, on: bool) {
        self.when_connected(move |s| s.set_no_delay(on));
    }
    /// `request.setSocketKeepAlive(on, initialDelayMs)`.
    pub fn set_socket_keep_alive(&self, on: bool, initial_delay_ms: i64) {
        self.when_connected(move |s| s.set_keep_alive(on, initial_delay_ms));
    }
    fn when_connected(&self, f: impl Fn(&Socket) + 'static) {
        let f = Rc::new(f);
        let go = move |s: &Socket| {
            if s.connecting() {
                let (w, f) = (s.downgrade(), f.clone());
                s.once_connect(move || {
                    if let Some(s) = w.upgrade() {
                        f(&s);
                    }
                });
            } else {
                f(s);
            }
        };
        match self.socket() {
            Some(s) => go(&s),
            None => {
                self.0.o.on_socket.once(go);
            }
        }
    }

    pub(crate) fn implicit_header(&self) -> Result<()> {
        if self.headers_sent() {
            return Err(headers_sent("render"));
        }
        let part = self.part();
        self.0.store_header(format!("{} {} HTTP/1.1\r\n", part.method, part.path), None)
    }
    /// `ClientRequest.prototype.destroy`.
    pub(crate) fn destroy_now(&self, error: Option<Error>) {
        if self.0.o.destroyed.replace(true) {
            return;
        }
        let part = self.part();
        let res = part.res.borrow().clone();
        if let Some(r) = &res {
            r.dump();
        }
        if self.writable_finished() && res.is_some_and(|r| r.complete()) {
            return;
        }
        *part.error.borrow_mut() = error.clone();
        match (self.socket(), error) {
            (Some(s), Some(e)) => s.destroy_with(e),
            (Some(s), None) => s.destroy(),
            _ => {}
        }
    }

    // --- the connection ----------------------------------------------------------------------------
    /// `req.onSocket(socket, err)`.
    pub(crate) fn on_socket_given(&self, socket: Option<Socket>, error: Option<Error>) {
        if let Some(s) = socket.as_ref().filter(|_| error.is_none()) {
            s.set_message(Some(&self.0));
            let w = s.downgrade();
            let sub = s.on_error(move |e| {
                if let Some(s) = w.upgrade() {
                    socket_failed(&s, e);
                }
            });
            self.part().listeners.borrow_mut().error = Some(sub);
        }
        let this = self.clone();
        next_tick(move || this.socket_ready(socket, error));
    }
    fn socket_ready(&self, socket: Option<Socket>, error: Option<Error>) {
        let part = self.part();
        if !self.0.o.destroyed.get() && error.is_none() {
            if let Some(s) = socket {
                self.tick_on_socket(&s);
                self.0.flush();
            }
            return;
        }
        self.0.o.destroyed.set(true);
        let settle = |this: &ClientRequest, socket: Option<&Socket>, error: Option<Error>| {
            let error = error.or_else(|| (!this.part().aborted.get()).then(|| conn_reset("socket hang up")));
            if let Some(e) = error.filter(|_| !socket.is_some_and(|s| s.0.had_error.get())) {
                this.emit_error(&e);
            }
            this.0.emit_close(true);
        };
        let own = part.error.borrow().clone();
        let Some(socket) = socket else { return settle(self, None, error.or(own)) };
        if error.is_none() && part.agent.is_some() && !socket.destroyed() {
            socket.0.free.emit(&());
            if let Some(s) = part.listeners.borrow_mut().error.take() {
                s.off();
            }
            return settle(self, Some(&socket), own);
        }
        match error.clone().or(own) {
            Some(e) => socket.destroy_with(e),
            None => socket.destroy(),
        }
        let (this, s) = (self.clone(), socket.clone());
        finished_cb(&socket, FinishedOptions::default(), move |r| {
            let failed = r.err().filter(|e| e.code() != Some("ERR_STREAM_PREMATURE_CLOSE"));
            settle(&this, Some(&s), failed.or(error));
        });
    }
    /// `tickOnSocket`.
    fn tick_on_socket(&self, socket: &Socket) {
        let part = self.part();
        self.0.set_socket(Some(socket.clone()));
        let parser = HttpParser::new(Kind::Response, socket, part.max_header_size, 2000, part.join_duplicate_headers);
        let this = self.clone();
        *parser.on_incoming.borrow_mut() = Some(Box::new(move |res, keep_alive| this.incoming(res, keep_alive)));
        *part.parser.borrow_mut() = Some(parser.clone());
        *socket.0.parser.borrow_mut() = Some(parser);
        socket.set_message(Some(&self.0));
        let (d, e, c) = (self.clone(), self.clone(), self.clone());
        let w = socket.downgrade();
        let on_end = socket.on_end(move || e.socket_ended());
        let on_close = socket.on_close(move || c.socket_closed());
        let on_drain = socket.on_drain(move || {
            if let Some(m) = w.upgrade().and_then(|s| s.message()).filter(|m| !m.o.finished.get() && m.o.need_drain.get()) {
                m.o.need_drain.set(false);
                m.emit_legacy(Event::Drain);
            }
        });
        let on_data = socket.on_data(move |chunk| d.socket_data(chunk));
        {
            let mut l = part.listeners.borrow_mut();
            l.end = Some(on_end);
            l.close = Some(on_close);
            l.drain = Some(on_drain);
            l.data = Some(on_data);
        }
        if part.timeout.get().is_some() || part.agent.as_ref().is_some_and(|a| a.timeout() != 0) {
            self.listen_socket_timeout();
        }
        if part.want_timeout.get() {
            self.timeout_on(socket);
        }
        self.0.o.on_socket.emit(socket);
    }
    fn listen_socket_timeout(&self) {
        if self.part().want_timeout.replace(true) {
            return;
        }
        if let Some(s) = self.socket() {
            self.timeout_on(&s);
        }
    }
    /// `socket.once("timeout", emitRequestTimeout)`.
    fn timeout_on(&self, socket: &Socket) {
        let part = self.part();
        if part.timeout_on.replace(true) {
            return;
        }
        let (w, fired) = (socket.downgrade(), Cell::new(false));
        let sub = socket.on_timeout(move || {
            if !fired.replace(true)
                && let Some(m) = w.upgrade().and_then(|s| s.message())
            {
                m.o.on_timeout.emit(&());
            }
        });
        part.listeners.borrow_mut().timeout = Some(sub);
    }
    /// Takes listeners off the socket.
    fn off(&self, pick: impl Fn(&mut Listeners) -> Vec<Option<Subscription>>) {
        let subs = pick(&mut self.part().listeners.borrow_mut());
        subs.iter().flatten().for_each(Subscription::off);
    }
    fn free_parser(&self, socket: Option<&Socket>) {
        let part = self.part();
        let parser = part.parser.take();
        if let Some(p) = parser {
            p.free();
        }
        if let Some(s) = socket {
            let old = s.0.parser.take();
            drop(old);
        }
    }
    fn finish_parser(&self, socket: Option<&Socket>) {
        let parser = self.part().parser.borrow().clone();
        if let Some(p) = parser {
            let _ = p.finish();
            self.free_parser(socket);
        }
    }
    fn hang_up(&self) {
        if let Some(s) = self.socket()
            && !s.0.had_error.replace(true)
        {
            self.emit_error(&conn_reset("socket hang up"));
        }
    }
    /// `socketCloseListener`.
    fn socket_closed(&self) {
        self.0.o.destroyed.set(true);
        let socket = self.socket();
        let res = self.part().res.borrow().clone();
        match res {
            Some(res) => {
                if !res.complete() {
                    res.reset("aborted");
                }
                self.0.emit_close(true);
                if !res.aborted() && res.readable() {
                    res.push_eof();
                }
            }
            None => {
                self.hang_up();
                self.0.emit_close(true);
            }
        }
        self.0.drop_output();
        self.finish_parser(socket.as_ref());
        self.off(|l| vec![l.data.take(), l.end.take(), l.close.take(), l.drain.take(), l.error.take(), l.timeout.take(), l.response_timeout.take()]);
        if let Some(s) = socket {
            s.set_message(None);
        }
    }
    /// `socketOnEnd`.
    fn socket_ended(&self) {
        let socket = self.socket();
        if self.part().res.borrow().is_none() {
            self.hang_up();
        }
        self.finish_parser(socket.as_ref());
        if let Some(s) = socket {
            s.destroy();
        }
    }
    /// `socketOnData`.
    fn socket_data(&self, chunk: &Bytes) {
        let part = self.part();
        let (Some(socket), Some(parser)) = (self.socket(), part.parser.borrow().clone()) else { return };
        let read = parser.execute(chunk);
        let incoming = parser.incoming();
        match read {
            Err(e) => {
                self.free_parser(Some(&socket));
                self.off(|l| vec![l.data.take(), l.end.take()]);
                socket.destroy();
                socket.0.had_error.set(true);
                self.emit_error(&e);
            }
            Ok(read) if incoming.as_ref().is_some_and(IncomingMessage::upgrade) => {
                let Some(res) = incoming else { return };
                *part.res.borrow_mut() = Some(res.clone());
                self.off(|l| vec![l.data.take(), l.end.take(), l.drain.take(), l.timeout.take(), l.response_timeout.take()]);
                self.finish_parser(Some(&socket));
                let listeners = if part.method == "CONNECT" { &part.on_connect } else { &part.on_upgrade };
                if listeners.listener_count() == 0 {
                    socket.destroy();
                    return;
                }
                part.upgrade_or_connect.set(true);
                socket.0.agent_remove.emit(&());
                self.off(|l| vec![l.close.take(), l.error.take()]);
                socket.set_message(None);
                socket.reset_flowing();
                listeners.emit(&(res, socket, chunk.slice(read.min(chunk.len())..)));
                self.0.o.destroyed.set(true);
                self.0.emit_close(true);
            }
            Ok(_) if incoming.is_some_and(|r| r.complete() && !informational(&r)) => {
                self.off(|l| vec![l.data.take(), l.end.take(), l.drain.take()]);
                self.free_parser(Some(&socket));
            }
            Ok(_) => {}
        }
    }
    /// `parserOnIncomingClient`.
    fn incoming(&self, res: &IncomingMessage, keep_alive: bool) -> Skip {
        let part = self.part();
        let before = part.res.borrow().clone();
        if let Some(before) = before {
            // A second answer to one request.
            if let Some(s) = self.socket() {
                s.destroy();
            }
            before.i.skip_pending.set(true);
            if let Some(p) = &*part.parser.borrow() {
                *p.incoming.borrow_mut() = Some(before);
            }
            return Skip::None;
        }
        *part.res.borrow_mut() = Some(res.clone());
        if res.upgrade() {
            return Skip::Upgrade;
        }
        if part.method == "CONNECT" {
            res.i.upgrade.set(true);
            return Skip::Upgrade;
        }
        if informational(res) {
            part.res.take();
            if res.status_code() == 100 {
                part.on_continue.emit(&());
            }
            part.on_information.emit(res);
            return Skip::Body;
        }
        if !keep_alive && !part.upgrade_or_connect.get() {
            self.0.o.should_keep_alive.set(false);
        }
        let (e, f, b) = (self.clone(), self.clone(), self.clone());
        res.set_before_destroyer(move || {
            b.abort();
            true
        });
        let r = res.downgrade();
        res.on_end(move || {
            if let Some(r) = r.upgrade() {
                e.response_ended(&r);
            }
        });
        self.on_finish(move || f.request_finished());
        if let Some(s) = self.socket() {
            let r = res.downgrade();
            let sub = s.on_timeout(move || {
                if let Some(r) = r.upgrade() {
                    r.i.on_timeout.emit(&());
                }
            });
            part.listeners.borrow_mut().response_timeout = Some(sub);
        }
        if part.aborted.get() || !part.on_response.emit(res) {
            res.dump();
        }
        if part.method == "HEAD" {
            return Skip::Body;
        }
        if res.status_code() == 304 {
            res.i.complete.set(true);
            return Skip::Body;
        }
        Skip::None
    }
    /// `responseOnEnd`.
    fn response_ended(&self, res: &IncomingMessage) {
        let part = self.part();
        res.detach_abort_signal();
        self.off(|l| vec![l.response_timeout.take()]);
        part.ended.set(true);
        if !self.should_keep_alive() {
            if let Some(s) = self.socket().filter(|s| s.writable()) {
                s.destroy_soon();
            }
        } else if self.writable_finished() && !res.aborted() {
            self.keep_alive();
        }
    }
    fn request_finished(&self) {
        if self.should_keep_alive() && self.part().ended.get() && !self.0.o.destroyed.get() {
            self.keep_alive();
        }
    }
    /// `responseKeepAlive`: the connection goes back to the agent.
    fn keep_alive(&self) {
        let part = self.part();
        let Some(socket) = self.socket() else { return };
        let had_timeout = part.want_timeout.get();
        if had_timeout {
            socket.set_timeout(0);
        }
        self.off(|l| vec![l.timeout.take(), l.close.take(), l.error.take(), l.data.take(), l.end.take(), l.drain.take()]);
        let this = self.clone();
        next_tick(move || {
            this.0.emit_close(true);
            socket.0.free.emit(&());
        });
        self.0.o.destroyed.set(true);
        if let Some(r) = &*part.res.borrow() {
            r.i.socket.take();
        }
    }
}
fn informational(res: &IncomingMessage) -> bool {
    let status = res.status_code();
    (100..200).contains(&status) && status != 101
}
/// `socketErrorListener`.
fn socket_failed(socket: &Socket, error: &Error) {
    let Some(message) = socket.message() else { return };
    let req = ClientRequest::from_message(message);
    socket.0.had_error.set(true);
    req.emit_error(error);
    req.finish_parser(Some(socket));
    req.off(|l| vec![l.data.take(), l.end.take()]);
    socket.destroy();
}
