//! `WebSocketServer`.
use crate::deflate::{Extension, NAME, PerMessageDeflate};
use crate::headers::{format_extension, parse_extensions, parse_protocols};
use crate::websocket::{SocketOptions, WebSocket, accept_of, max_payload};
use bytes::Bytes;
use rt::events::{Emitter, Subscription};
use rt::http::{self, HeaderValue, HttpHeaders, IncomingMessage, Socket, status_text};
use rt::net::{AddressInfo, ListenOptions};
use rt::{Deferred, Error, Promise, Result, next_tick, re};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What `verifyClient` is asked about.
pub struct VerifyInfo {
    pub origin: Option<String>,
    /// The connection is TLS.
    pub secure: bool,
    pub req: IncomingMessage,
}
/// The callback of `verifyClient`: call one of its methods, now or later.
pub struct VerifyDone(Box<dyn FnOnce(std::result::Result<(), Refusal>)>);
struct Refusal {
    code: u16,
    message: Option<String>,
    headers: HttpHeaders,
}
impl VerifyDone {
    /// `done(true)`.
    pub fn accept(self) {
        (self.0)(Ok(()));
    }
    /// `done(ok)`: 401 when it is not.
    pub fn done(self, ok: bool) {
        if ok { self.accept() } else { self.reject(401) }
    }
    /// `done(false, code)`: the body is the status text.
    pub fn reject(self, code: u16) {
        (self.0)(Err(Refusal { code, message: None, headers: HttpHeaders::default() }));
    }
    /// `done(false, code, message, headers)`.
    pub fn reject_with(self, code: u16, message: &str, headers: impl Into<HttpHeaders>) {
        (self.0)(Err(Refusal { code, message: Some(message.into()), headers: headers.into() }));
    }
}
/// `verifyClient(info, done)`. For the one that returns a boolean, call `done.done(boolean)`.
pub type VerifyClient = Rc<dyn Fn(&VerifyInfo, VerifyDone)>;
/// `handleProtocols(protocols, request)`: the one to answer with, or `None` for none (`false`).
pub type HandleProtocols = Rc<dyn Fn(&[String], &IncomingMessage) -> Option<String>>;

/// `new WebSocketServer(options)`: exactly one of `port`, `server` and `no_server`.
#[derive(Clone, Default)]
pub struct ServerOptions {
    /// Its own server on this port; 0 for a free one.
    pub port: Option<u16>,
    pub host: Option<String>,
    pub backlog: Option<u32>,
    /// Takes the upgrades of this one.
    pub server: Option<http::Server>,
    /// Upgrades come through [`WebSocketServer::handle_upgrade`] only.
    pub no_server: bool,
    /// The only path accepted; the others get a 400.
    pub path: Option<String>,
    pub verify_client: Option<VerifyClient>,
    /// The first one offered, by default.
    pub handle_protocols: Option<HandleProtocols>,
    /// Off by default.
    pub per_message_deflate: PerMessageDeflate,
    /// Bytes; 100 MiB by default, 0 for no limit. A longer message closes with 1009.
    pub max_payload: Option<i64>,
    /// True by default: every message of one read comes in the same turn. False gives each its own.
    pub allow_synchronous_events: Option<bool>,
    /// True by default: a ping is answered.
    pub auto_pong: Option<bool>,
    /// Milliseconds to wait for the other side after `close()`; 30 000 by default.
    pub close_timeout: Option<i64>,
    /// Text messages, and close reasons, may be anything.
    pub skip_utf8_validation: bool,
    /// Reads a message may be waiting in; 1 048 576 by default, 0 for no limit.
    pub max_buffered_chunks: Option<usize>,
    /// Frames of one message; 131 072 by default, 0 for no limit.
    pub max_fragments: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    Closing,
    Closed,
}
struct Inner {
    options: ServerOptions,
    server: RefCell<Option<http::Server>>,
    listeners: RefCell<Vec<Subscription>>,
    state: Cell<State>,
    clients: RefCell<Vec<WebSocket>>,
    /// 'close' waits for the last client.
    should_emit_close: Cell<bool>,
    on_connection: Emitter<(WebSocket, IncomingMessage)>,
    on_listening: Emitter<()>,
    on_error: Emitter<Error>,
    on_close: Emitter<()>,
    /// [`WebSocketServer::warn_of_close_listeners`] spoke.
    warned: Cell<bool>,
}
/// `EventEmitter.defaultMaxListeners`.
const MAX_LISTENERS: usize = 10;
/// `WebSocketServer`. Clones are the same server.
#[derive(Clone)]
pub struct WebSocketServer(Rc<Inner>);

type Upgraded = Box<dyn FnOnce(&WebSocket, &IncomingMessage)>;
/// A handshake that passed the checks of the request itself.
struct Upgrade {
    key: String,
    protocols: Vec<String>,
    extension: Option<Rc<Extension>>,
    req: IncomingMessage,
    socket: Socket,
    head: Bytes,
    done: Upgraded,
}

/// `abortHandshake(socket, code, message, headers)`.
fn abort_handshake(socket: &Socket, code: u16, message: Option<&str>, headers: HttpHeaders) {
    let status = status_text(code.into()).unwrap_or("undefined");
    let message = message.filter(|m| !m.is_empty()).unwrap_or(status);
    let mut all = HttpHeaders::default();
    let own = [("Connection", "close".to_string()), ("Content-Type", "text/html".into()), ("Content-Length", message.len().to_string())];
    all.0.extend(own.map(|(k, v)| (k.to_string(), HeaderValue::from(v))));
    all.0.extend(headers.0);
    let lines: String = all.iter().map(|(k, v)| format!("{k}: {}\r\n", v.values().collect::<Vec<_>>().join(","))).collect();
    let s = socket.clone();
    socket.once_finish(move || s.destroy());
    socket.end_with(format!("HTTP/1.1 {code} {status}\r\n{lines}\r\n{message}"));
}
fn refuse(socket: &Socket, code: u16, message: &str) {
    abort_handshake(socket, code, Some(message), HttpHeaders::default());
}

impl WebSocketServer {
    /// `new WebSocketServer(options)`. With a `port` it listens at once; see [`Self::listening`].
    pub fn new(mut options: ServerOptions) -> Result<Self> {
        if usize::from(options.port.is_some()) + usize::from(options.server.is_some()) + usize::from(options.no_server) != 1 {
            return Err(Error::type_error("One and only one of the \"port\", \"server\", or \"noServer\" options must be specified"));
        }
        let server = options.server.take();
        let own = options.port.map(|port| {
            let server = http::create_server(|_, res| {
                let body = status_text(426).unwrap_or_default();
                let head = HttpHeaders::from([("Content-Length", body.len().to_string()), ("Content-Type", "text/plain".into())]);
                match res.write_head(426, head) {
                    Ok(res) => res.end_with(body),
                    Err(e) => res.destroy_with(e),
                }
            });
            server.listen(ListenOptions { port, host: options.host.clone(), backlog: options.backlog, ..Default::default() }).detach();
            server
        });
        let this = Self(Rc::new(Inner {
            options,
            server: RefCell::new(server.or(own)),
            listeners: RefCell::default(),
            state: Cell::new(State::Running),
            clients: RefCell::default(),
            should_emit_close: Cell::new(false),
            on_connection: Emitter::new(),
            on_listening: Emitter::new(),
            on_error: Emitter::new(),
            on_close: Emitter::new(),
            warned: Cell::new(false),
        }));
        let server = this.0.server.borrow().clone();
        if let Some(server) = server {
            let (a, b, c) = (this.clone(), this.clone(), this.clone());
            *this.0.listeners.borrow_mut() = vec![
                server.on_listening(move || _ = a.0.on_listening.emit(&())),
                server.on_error(move |e| {
                    if !b.0.on_error.emit(e) {
                        rt::tick::uncaught(e);
                    }
                }),
                server.on_upgrade(move |req, socket, head| {
                    let wss = c.clone();
                    let upgraded = c.handle_upgrade(req, socket, head, move |ws, req| _ = wss.emit_connection(ws, req));
                    if let Err(e) = upgraded {
                        rt::tick::uncaught(&e);
                    }
                }),
            ];
        }
        Ok(this)
    }
    /// `address()`: `None` without a server, or before it listens.
    pub fn address(&self) -> Option<AddressInfo> {
        self.0.server.borrow().as_ref()?.address_info()
    }
    /// `address().port`, 0 when there is none.
    pub fn port(&self) -> u16 {
        self.0.server.borrow().as_ref().map_or(0, http::Server::port)
    }
    /// `events.once(wss, "listening")`, or at once when it already does.
    pub fn listening(&self) -> Promise<Result<()>> {
        let d = Deferred::new();
        if self.0.server.borrow().as_ref().is_some_and(http::Server::listening) {
            d.resolve(Ok(()));
        } else {
            let (a, b) = (d.clone(), d.clone());
            let failed = self.0.on_error.once(move |e| _ = a.resolve(Err(e.clone())));
            self.0.on_listening.once(move |()| {
                failed.off();
                b.resolve(Ok(()));
            });
        }
        d.promise()
    }
    /// `[...clients]`: the open ones, oldest first.
    pub fn clients(&self) -> Vec<WebSocket> {
        self.0.clients.borrow().clone()
    }

    /// `on("connection")`. With `no_server` it only comes from [`Self::emit_connection`].
    pub fn on_connection(&self, f: impl Fn(&WebSocket, &IncomingMessage) + 'static) -> Subscription {
        self.0.on_connection.on(move |(ws, req)| f(ws, req))
    }
    /// `once("connection")`.
    pub fn once_connection(&self, f: impl Fn(&WebSocket, &IncomingMessage) + 'static) -> Subscription {
        self.0.on_connection.once(move |(ws, req)| f(ws, req))
    }
    /// `emit("connection", ws, request)`.
    pub fn emit_connection(&self, ws: &WebSocket, req: &IncomingMessage) -> bool {
        self.0.on_connection.emit(&(ws.clone(), req.clone()))
    }
    /// `on("listening")`.
    pub fn on_listening(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.on_listening.on(move |()| f())
    }
    /// `on("error")`: the server's. Without a listener it is uncaught.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.0.on_error.on(f)
    }
    /// `on("close")`.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        let on = self.0.on_close.on(move |()| f());
        self.warn_of_close_listeners();
        on
    }
    /// Node's word on more than ten listeners of one event: a `close()` called again and again adds one each time. Said once, until all
    /// but one are gone.
    fn warn_of_close_listeners(&self) {
        let count = self.0.on_close.listener_count();
        if count <= 2 {
            self.0.warned.set(false);
        }
        if count > MAX_LISTENERS && !self.0.warned.replace(true) {
            let message = format!(
                "Possible EventEmitter memory leak detected. {count} close listeners added to [WebSocketServer]. MaxListeners is {MAX_LISTENERS}. \
                 Use emitter.setMaxListeners() to increase limit"
            );
            rt::process::emit_warning(&message, "MaxListenersExceededWarning");
        }
    }

    /// `close(callback)`: takes no more upgrades. The clients stay, and it waits for them to close: `terminate()` or
    /// `close()` each of [`Self::clients`] first. A `server` it was given goes on.
    pub fn close(&self) -> Promise<Result<()>> {
        let i = &self.0;
        let d = Deferred::new();
        let (state, done) = (i.state.get(), d.clone());
        i.on_close.once(move |()| {
            done.resolve(if state == State::Closed { Err(Error::new("The server is not running")) } else { Ok(()) });
        });
        self.warn_of_close_listeners();
        match state {
            State::Closing => return d.promise(),
            State::Closed => self.close_soon(),
            State::Running => {
                i.state.set(State::Closing);
                i.listeners.take().iter().for_each(Subscription::off);
                let server = i.server.take();
                if let (Some(server), Some(_)) = (server, i.options.port) {
                    let (this, closed) = (self.clone(), server.close());
                    tokio::task::spawn_local(async move {
                        // It was listening, or there was nothing to close.
                        let _ = closed.await;
                        this.emit_close();
                    });
                } else if i.clients.borrow().is_empty() {
                    self.close_soon();
                } else {
                    i.should_emit_close.set(true);
                }
            }
        }
        d.promise()
    }
    fn close_soon(&self) {
        let this = self.clone();
        next_tick(move || this.emit_close());
    }
    fn emit_close(&self) {
        self.0.state.set(State::Closed);
        self.0.on_close.emit(&());
    }

    /// `shouldHandle(request)`.
    fn should_handle(&self, req: &IncomingMessage) -> bool {
        let Some(path) = self.0.options.path.as_ref().filter(|p| !p.is_empty()) else { return true };
        let url = req.url();
        url.split('?').next() == Some(path)
    }
    /// `handleUpgrade(request, socket, head, callback)`: answers the handshake, and calls back with the open socket when
    /// it was a good one. Fails when the socket has a WebSocket already.
    pub fn handle_upgrade(
        &self,
        req: &IncomingMessage,
        socket: &Socket,
        head: &Bytes,
        f: impl FnOnce(&WebSocket, &IncomingMessage) + 'static,
    ) -> Result<()> {
        // Until the handshake is over; afterwards the WebSocket listens.
        let (listener, s) = (Rc::new(RefCell::new(None::<Subscription>)), socket.clone());
        *listener.borrow_mut() = Some(socket.on_error(move |_| s.destroy()));

        let refused = |code, message: &str| {
            refuse(socket, code, message);
            Ok(())
        };
        let version = req.header("sec-websocket-version").map_or(f64::NAN, |v| rt::num::number(&v));
        if req.method() != "GET" {
            return refused(405, "Invalid HTTP method");
        }
        if req.header("upgrade").is_none_or(|u| u.to_lowercase() != "websocket") {
            return refused(400, "Invalid Upgrade header");
        }
        let key = req.header("sec-websocket-key").filter(|k| re!(r"^[+/0-9A-Za-z]{22}==$").test(k));
        let Some(key) = key else {
            return refused(400, "Missing or invalid Sec-WebSocket-Key header");
        };
        if version != 13.0 && version != 8.0 {
            let message = "Missing or invalid Sec-WebSocket-Version header";
            abort_handshake(socket, 400, Some(message), HttpHeaders::from([("Sec-WebSocket-Version", "13, 8")]));
            return Ok(());
        }
        if !self.should_handle(req) {
            return refused(400, "");
        }
        let protocols = req.header("sec-websocket-protocol").map_or(Ok(Vec::new()), |h| parse_protocols(&h));
        let Ok(protocols) = protocols else {
            return refused(400, "Invalid Sec-WebSocket-Protocol header");
        };
        let Ok(extension) = self.agree_extension(req) else {
            return refused(400, "Invalid or unacceptable Sec-WebSocket-Extensions header");
        };
        let upgrade = Upgrade {
            key,
            protocols,
            extension,
            req: req.clone(),
            socket: socket.clone(),
            head: head.clone(),
            done: Box::new(move |ws, req| {
                f(ws, req);
            }),
        };
        let Some(verify) = self.0.options.verify_client.clone() else { return self.complete(upgrade, &listener) };
        let info = VerifyInfo {
            origin: req.header(if version == 8.0 { "sec-websocket-origin" } else { "origin" }),
            secure: req.socket().is_some_and(|s| s.encrypted()),
            req: req.clone(),
        };
        let this = self.clone();
        verify(
            &info,
            VerifyDone(Box::new(move |verdict| match verdict {
                Ok(()) => {
                    if let Err(e) = this.complete(upgrade, &listener) {
                        rt::tick::uncaught(&e);
                    }
                }
                Err(Refusal { code, message, headers }) => abort_handshake(&upgrade.socket, code, message.as_deref(), headers),
            })),
        );
        Ok(())
    }
    fn agree_extension(&self, req: &IncomingMessage) -> Result<Option<Rc<Extension>>> {
        let PerMessageDeflate::On(options) = &self.0.options.per_message_deflate else { return Ok(None) };
        let Some(header) = req.header("sec-websocket-extensions") else { return Ok(None) };
        let Some(offers) = parse_extensions(&header)?.swap_remove(NAME) else { return Ok(None) };
        let extension = Extension::new((**options).clone(), true, max_payload(self.0.options.max_payload));
        extension.accept(offers)?;
        Ok(Some(Rc::new(extension)))
    }
    /// `completeUpgrade`.
    fn complete(&self, upgrade: Upgrade, listener: &RefCell<Option<Subscription>>) -> Result<()> {
        let Upgrade { key, protocols, extension, req, socket, head, done } = upgrade;
        // The client gave up while it was verified.
        if !socket.readable() || !socket.writable() {
            socket.destroy();
            return Ok(());
        }
        if socket.has_websocket() {
            return Err(Error::new(
                "server.handleUpgrade() was called more than once with the same socket, possibly due to a misconfiguration",
            ));
        }
        if self.0.state.get() != State::Running {
            abort_handshake(&socket, 503, None, HttpHeaders::default());
            return Ok(());
        }
        let mut answer = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n",
            accept_of(&key)
        );
        let protocol = match &self.0.options.handle_protocols {
            Some(f) if !protocols.is_empty() => f(&protocols, &req),
            _ => protocols.into_iter().next(),
        }
        .filter(|p| !p.is_empty());
        if let Some(p) = &protocol {
            answer.push_str(&format!("Sec-WebSocket-Protocol: {p}\r\n"));
        }
        if let Some(e) = &extension {
            answer.push_str(&format!("Sec-WebSocket-Extensions: {}\r\n", format_extension(NAME, &e.params.borrow())));
        }
        socket.write(answer + "\r\n");
        if let Some(l) = listener.take() {
            l.off();
        }
        let o = &self.0.options;
        let ws = WebSocket::of_server(
            SocketOptions {
                allow_synchronous_events: o.allow_synchronous_events,
                auto_pong: o.auto_pong,
                close_timeout: o.close_timeout,
                max_buffered_chunks: o.max_buffered_chunks,
                max_fragments: o.max_fragments,
                max_payload: o.max_payload,
                skip_utf8_validation: o.skip_utf8_validation,
                generate_mask: None,
            },
            protocol,
            extension,
        );
        ws.set_socket(&socket, &head);
        self.0.clients.borrow_mut().push(ws.clone());
        let (this, gone) = (self.clone(), ws.downgrade());
        ws.on_close(move |_, _| {
            let i = &this.0;
            i.clients.borrow_mut().retain(|c| !gone.upgrade().is_some_and(|g| g.is_same(c)));
            if i.should_emit_close.get() && i.clients.borrow().is_empty() {
                this.close_soon();
            }
        });
        done(&ws, &req);
        Ok(())
    }
}
