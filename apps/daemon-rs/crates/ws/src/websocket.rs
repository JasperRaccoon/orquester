//! `WebSocket`.
use crate::deflate::{Extension, NAME, PerMessageDeflate};
use crate::headers::{format_extension, parse_extensions};
use crate::receiver::{Receiver, ReceiverOptions};
use crate::sender::{GenerateMask, Send, SendCallback, Sender};
use bytes::Bytes;
use rt::events::{Emitter, Subscription};
use rt::http::{AgentChoice, ClientRequest, HeaderValue, HeadersInit, HttpHeaders, IncomingMessage, RequestOptions, Socket};
use rt::stream::IntoChunk;
use rt::time::{Timer, set_timeout};
use rt::url::Url;
use rt::{Deferred, Error, Promise, Result, next_tick};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const CLOSE_TIMEOUT: i64 = 30_000;
const NOT_CONNECTED: &str = "WebSocket was closed before the connection was established";

/// `readyState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadyState {
    Connecting = 0,
    Open = 1,
    Closing = 2,
    Closed = 3,
}
impl ReadyState {
    fn name(self) -> &'static str {
        match self {
            Self::Connecting => "CONNECTING",
            Self::Open => "OPEN",
            Self::Closing => "CLOSING",
            Self::Closed => "CLOSED",
        }
    }
}

/// `new WebSocket(url, protocols, options)`: the protocols and the options.
#[derive(Clone, Default)]
pub struct ClientOptions {
    /// The second argument.
    pub protocols: Vec<String>,
    pub headers: HeadersInit,
    /// The `Origin` header.
    pub origin: Option<String>,
    /// Offered unless this is `Off`.
    pub per_message_deflate: PerMessageDeflate,
    /// Milliseconds of silence before the handshake fails with `Opening handshake has timed out`.
    pub handshake_timeout: Option<i64>,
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
    /// What the handshake's request takes besides: `agent`, `lookup`, `family`, `local_address`, `tls` (`ca`,
    /// `servername`…), `create_connection`, `signal`, `auth`. The rest of it is set here.
    pub request: RequestOptions,
    /// `generateMask`.
    #[doc(hidden)]
    pub generate_mask: Option<GenerateMask>,
}

/// The options of `send`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SendOptions {
    /// By default, whether the data is bytes and not a string.
    pub binary: Option<bool>,
    /// `compress: false`.
    pub no_compress: bool,
    /// `fin: false`: more of the message follows.
    pub more: bool,
}
impl SendOptions {
    /// `{ binary }`.
    pub fn binary(binary: bool) -> Self {
        Self { binary: Some(binary), ..Self::default() }
    }
}

/// What both sides give `setSocket`.
#[derive(Clone, Default)]
pub(crate) struct SocketOptions {
    pub allow_synchronous_events: Option<bool>,
    pub auto_pong: Option<bool>,
    pub close_timeout: Option<i64>,
    pub max_buffered_chunks: Option<usize>,
    pub max_fragments: Option<usize>,
    pub max_payload: Option<i64>,
    pub skip_utf8_validation: bool,
    pub generate_mask: Option<GenerateMask>,
}
/// `options.maxPayload | 0`, which 0 leaves without a limit.
pub(crate) fn max_payload(option: Option<i64>) -> i32 {
    option.unwrap_or(100 * 1024 * 1024) as i32
}

/// What goes out through whom, and who hears that it did.
type Sendable = (Rc<Sender>, Bytes, Option<SendCallback>);
/// `ws._req`, and whether it was given up (`req[kAborted]`).
struct Handshake {
    req: ClientRequest,
    aborted: Rc<Cell<bool>>,
}
/// The listeners `setSocket` put on the socket.
#[derive(Default)]
struct OnSocket {
    data: Option<Subscription>,
    others: Vec<Subscription>,
}
struct Inner {
    is_server: bool,
    options: SocketOptions,
    url: String,
    ready_state: Cell<ReadyState>,
    protocol: RefCell<String>,
    extension: RefCell<Option<Rc<Extension>>>,
    handshake: RefCell<Option<Handshake>>,
    socket: RefCell<Option<Socket>>,
    receiver: RefCell<Option<Rc<Receiver>>>,
    sender: RefCell<Option<Rc<Sender>>>,
    on_socket: RefCell<OnSocket>,
    buffered_amount: Cell<usize>,
    close_code: Cell<u16>,
    close_message: RefCell<Bytes>,
    close_frame_received: Cell<bool>,
    close_frame_sent: Cell<bool>,
    close_timer: RefCell<Option<Timer>>,
    error_emitted: Cell<bool>,
    paused: Cell<bool>,

    on_open: Emitter<()>,
    on_message: Emitter<(Bytes, bool)>,
    on_close: Emitter<(u16, Bytes)>,
    on_error: Emitter<Error>,
    on_ping: Emitter<Bytes>,
    on_pong: Emitter<Bytes>,
    on_upgrade: Emitter<IncomingMessage>,
    on_unexpected_response: Emitter<(ClientRequest, IncomingMessage)>,
}

/// `WebSocket`, a client's or a server's. Clones are the same socket; it lives while its connection does.
#[derive(Clone)]
pub struct WebSocket(Rc<Inner>);
/// A handle that does not keep it alive.
#[derive(Clone)]
pub struct WeakWebSocket(Weak<Inner>);
impl WeakWebSocket {
    pub fn upgrade(&self) -> Option<WebSocket> {
        self.0.upgrade().map(WebSocket)
    }
}
impl std::fmt::Debug for WebSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WebSocket({})", self.ready_state().name())
    }
}

/// `createHash("sha1").update(key + GUID).digest("base64")`.
pub(crate) fn accept_of(key: &str) -> String {
    rt::crypto::sha1().update(key).update(GUID).digest_base64()
}
fn syntax(message: impl Into<String>) -> Error {
    Error::named("SyntaxError", message)
}
/// `new URL(address)` as `ws` takes it: `http` stands for `ws`, `https` for `wss`.
fn parse_url(address: &str) -> Result<Url> {
    let invalid = |_| syntax(format!("Invalid URL: {address}"));
    let url = Url::parse(address).map_err(invalid)?;
    let as_ws = url.href().strip_prefix("http").filter(|_| matches!(url.protocol(), "http:" | "https:")).map(|rest| format!("ws{rest}"));
    let url = as_ws.map_or(Ok(url), |href| Url::parse(&href).map_err(invalid))?;
    let is_ipc = url.protocol() == "ws+unix:";
    if !is_ipc && !matches!(url.protocol(), "ws:" | "wss:") {
        return Err(syntax("The URL's protocol must be one of \"ws:\", \"wss:\", \"http:\", \"https:\", or \"ws+unix:\""));
    }
    if is_ipc && url.pathname().is_empty() {
        return Err(syntax("The URL's pathname is empty"));
    }
    if !url.hash().is_empty() {
        return Err(syntax("The URL contains a fragment identifier"));
    }
    Ok(url)
}

impl WebSocket {
    fn make(is_server: bool, url: String, options: SocketOptions) -> Self {
        Self(Rc::new(Inner {
            is_server,
            options,
            url,
            ready_state: Cell::new(ReadyState::Connecting),
            protocol: RefCell::default(),
            extension: RefCell::default(),
            handshake: RefCell::default(),
            socket: RefCell::default(),
            receiver: RefCell::default(),
            sender: RefCell::default(),
            on_socket: RefCell::default(),
            buffered_amount: Cell::new(0),
            close_code: Cell::new(1006),
            close_message: RefCell::default(),
            close_frame_received: Cell::new(false),
            close_frame_sent: Cell::new(false),
            close_timer: RefCell::default(),
            error_emitted: Cell::new(false),
            paused: Cell::new(false),
            on_open: Emitter::new(),
            on_message: Emitter::new(),
            on_close: Emitter::new(),
            on_error: Emitter::new(),
            on_ping: Emitter::new(),
            on_pong: Emitter::new(),
            on_upgrade: Emitter::new(),
            on_unexpected_response: Emitter::new(),
        }))
    }
    /// `new WebSocket(null, undefined, options)`: the server's side of a handshake.
    pub(crate) fn of_server(options: SocketOptions, protocol: Option<String>, extension: Option<Rc<Extension>>) -> Self {
        let this = Self::make(true, String::new(), options);
        *this.0.protocol.borrow_mut() = protocol.unwrap_or_default();
        *this.0.extension.borrow_mut() = extension;
        this
    }

    /// `new WebSocket(url, protocols, options)`; `ws+unix:<socket>:<path>` connects to a unix socket. An invalid URL,
    /// protocol or header fails here, everything else is an `error` and a `close`.
    pub fn new(url: &str, options: ClientOptions) -> Result<Self> {
        let ClientOptions { protocols, headers, origin, per_message_deflate, handshake_timeout, request, .. } = options;
        let url = parse_url(url)?;
        let is_secure = url.protocol() == "wss:";
        let default_port = if is_secure { 443 } else { 80 };
        let key = rt::base64::encode(rt::crypto::random_bytes(16));
        let max_payload = options.max_payload;
        let mut headers = match headers {
            HeadersInit::Object(h) => h,
            HeadersInit::List(l) => HttpHeaders(l.into_iter().collect()),
        };
        let mut set = |name: &str, value: String| _ = headers.0.insert(name.into(), HeaderValue::from(value));
        set("Sec-WebSocket-Version", "13".into());
        set("Sec-WebSocket-Key", key.clone());
        set("Connection", "Upgrade".into());
        set("Upgrade", "websocket".into());
        let extension = match per_message_deflate {
            PerMessageDeflate::Off => None,
            PerMessageDeflate::Default => Some(Default::default()),
            PerMessageDeflate::On(o) => Some(*o),
        }
        .map(|o| Rc::new(Extension::new(o, false, self::max_payload(max_payload))));
        if let Some(e) = &extension {
            set("Sec-WebSocket-Extensions", format_extension(NAME, &e.offer()));
        }
        if protocols.iter().enumerate().any(|(i, p)| !rt::http::is_http_token(p) || protocols[..i].contains(p)) {
            return Err(syntax("An invalid or duplicated subprotocol was specified"));
        }
        if !protocols.is_empty() {
            set("Sec-WebSocket-Protocol", protocols.join(","));
        }
        if let Some(origin) = origin.filter(|o| !o.is_empty()) {
            set("Origin", origin);
        }
        let mut path = format!("{}{}", url.pathname(), url.search());
        let mut socket_path = None;
        if url.protocol() == "ws+unix:" {
            let mut parts = path.split(':').map(String::from);
            socket_path = parts.next();
            path = parts.next().unwrap_or_default();
        }
        let has_auth = !url.username().is_empty() || !url.password().is_empty();
        let host = url.hostname();
        let tls = request.tls.clone().unwrap_or_default();
        let connect: rt::http::CreateConnection = if is_secure {
            Rc::new(move |to| Ok(rt::tls::connect(to.clone(), tls.clone()).into()))
        } else {
            Rc::new(|to| Ok(rt::net::connect(to.clone()).into()))
        };
        let request = RequestOptions {
            protocol: None,
            hostname: None,
            host: Some(host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host).into()),
            port: Some(url.port().parse().unwrap_or(default_port)),
            default_port: request.default_port.or(Some(default_port)),
            path: Some(path),
            socket_path,
            method: Some("GET".into()),
            headers: headers.into(),
            auth: has_auth.then(|| format!("{}:{}", url.username(), url.password())).or(request.auth),
            timeout: handshake_timeout,
            create_connection: match request.agent {
                AgentChoice::Global => Some(request.create_connection.unwrap_or(connect)),
                _ => None,
            },
            ..request
        };
        let req = if is_secure { rt::https::request(request)? } else { rt::http::request(request)? };
        let this = Self::make(
            false,
            url.href().into(),
            SocketOptions {
                allow_synchronous_events: options.allow_synchronous_events,
                auto_pong: options.auto_pong,
                close_timeout: options.close_timeout,
                max_buffered_chunks: options.max_buffered_chunks,
                max_fragments: options.max_fragments,
                max_payload,
                skip_utf8_validation: options.skip_utf8_validation,
                generate_mask: options.generate_mask,
            },
        );
        this.handshake(req, key, protocols, extension, handshake_timeout.is_some_and(|t| t != 0));
        Ok(this)
    }
    /// The listeners of the request, and its end.
    fn handshake(&self, req: ClientRequest, key: String, protocols: Vec<String>, extension: Option<Rc<Extension>>, timeout: bool) {
        let aborted = Rc::new(Cell::new(false));
        *self.0.handshake.borrow_mut() = Some(Handshake { req: req.clone(), aborted: aborted.clone() });
        if timeout {
            let ws = self.clone();
            req.on_timeout(move || ws.abort_request("Opening handshake has timed out"));
        }
        // Its listeners go with the request's 'close'.
        let ws = self.clone();
        req.on_error(move |e| {
            if !aborted.get() && ws.0.handshake.take().is_some() {
                ws.emit_error_and_close(e);
            }
        });
        let ws = self.clone();
        req.on_response(move |res| {
            let req = ws.0.handshake.borrow().as_ref().map(|h| h.req.clone());
            let heard = req.is_some_and(|req| ws.0.on_unexpected_response.emit(&(req, res.clone())));
            if !heard {
                ws.abort_request(&format!("Unexpected server response: {}", res.status_code()));
            }
        });
        let ws = self.clone();
        req.on_upgrade(move |res, socket, head| {
            ws.0.on_upgrade.emit(res);
            // The listener may have closed it.
            if ws.ready_state() != ReadyState::Connecting {
                return;
            }
            ws.0.handshake.take();
            match ws.agree(res, &key, &protocols, extension.as_ref()) {
                Ok(()) => ws.set_socket(socket, head),
                Err(message) => ws.abort_socket(socket, message),
            }
        });
        req.end();
    }
    /// Whether the server's answer is the one to this handshake.
    fn agree(&self, res: &IncomingMessage, key: &str, protocols: &[String], extension: Option<&Rc<Extension>>) -> std::result::Result<(), &'static str> {
        if res.header("upgrade").is_none_or(|u| u.to_lowercase() != "websocket") {
            return Err("Invalid Upgrade header");
        }
        if res.header("sec-websocket-accept") != Some(accept_of(key)) {
            return Err("Invalid Sec-WebSocket-Accept header");
        }
        match res.header("sec-websocket-protocol") {
            Some(_) if protocols.is_empty() => return Err("Server sent a subprotocol but none was requested"),
            Some(p) if !protocols.contains(&p) => return Err("Server sent an invalid subprotocol"),
            None if !protocols.is_empty() => return Err("Server sent no subprotocol"),
            p => *self.0.protocol.borrow_mut() = p.unwrap_or_default(),
        }
        let Some(header) = res.header("sec-websocket-extensions") else { return Ok(()) };
        let Some(extension) = extension else {
            return Err("Server sent a Sec-WebSocket-Extensions header but no extension was requested");
        };
        let mut sent = parse_extensions(&header).map_err(|_| "Invalid Sec-WebSocket-Extensions header")?;
        let Some(offers) = sent.swap_remove(NAME).filter(|_| sent.is_empty()) else {
            return Err("Server indicated an extension that was not requested");
        };
        extension.accept(offers).map_err(|_| "Invalid Sec-WebSocket-Extensions header")?;
        *self.0.extension.borrow_mut() = Some(extension.clone());
        Ok(())
    }

    /// `setSocket(socket, head, options)`.
    pub(crate) fn set_socket(&self, socket: &Socket, head: &Bytes) {
        let i = &self.0;
        let o = &i.options;
        let extension = i.extension.borrow().clone();
        let receiver = Rc::new(Receiver::new(
            ReceiverOptions {
                allow_synchronous_events: o.allow_synchronous_events.unwrap_or(true),
                extension: extension.clone(),
                is_server: i.is_server,
                max_buffered_chunks: o.max_buffered_chunks.unwrap_or(1024 * 1024),
                max_fragments: o.max_fragments.unwrap_or(128 * 1024),
                max_payload: max_payload(o.max_payload),
                skip_utf8_validation: o.skip_utf8_validation,
            },
            self.clone(),
        ));
        *i.receiver.borrow_mut() = Some(receiver.clone());
        *i.sender.borrow_mut() = Some(Rc::new(Sender::new(socket.clone(), extension, o.generate_mask.clone())));
        *i.socket.borrow_mut() = Some(socket.clone());
        socket.set_websocket(true);

        let ws = self.clone();
        receiver.writable.on_drain(move || {
            if !ws.is_paused() && ws.0.ready_state.get() != ReadyState::Closed {
                ws.with_socket(|s| s.resume());
            }
        });
        let ws = self.clone();
        receiver.writable.on_error(move |e| ws.receiver_error(e));

        socket.set_timeout(0);
        socket.set_no_delay(true);
        if !head.is_empty() {
            socket.unshift(head);
        }
        let on = |f: fn(&Self)| {
            let ws = self.clone();
            move || f(&ws)
        };
        let ws = self.clone();
        let data = socket.on_data(move |chunk| {
            if !ws.receiver().is_some_and(|r| r.writable.write(chunk)) {
                ws.with_socket(|s| s.pause());
            }
        });
        let others = vec![socket.on_close(on(Self::socket_close)), socket.on_end(on(Self::socket_end))];
        let ws = self.clone();
        socket.on_error(move |_| {
            // Once it closed this only keeps the error from being unhandled.
            if ws.with_socket(Socket::has_websocket) == Some(true) {
                ws.0.ready_state.set(ReadyState::Closing);
                ws.with_socket(|s| s.destroy());
            }
        });
        *i.on_socket.borrow_mut() = OnSocket { data: Some(data), others };
        i.ready_state.set(ReadyState::Open);
        i.on_open.emit(&());
    }
    fn receiver(&self) -> Option<Rc<Receiver>> {
        self.0.receiver.borrow().clone()
    }
    fn sender(&self) -> Option<Rc<Sender>> {
        self.0.sender.borrow().clone()
    }
    fn with_socket<T>(&self, f: impl FnOnce(&Socket) -> T) -> Option<T> {
        let socket = self.0.socket.borrow().clone();
        socket.as_ref().map(f)
    }
    /// The connection under it (`ws._socket`), once open.
    pub fn socket(&self) -> Option<Socket> {
        self.0.socket.borrow().clone()
    }

    /// Where Node would throw because nobody listens, the rest still happens.
    fn emit_error(&self, error: &Error) {
        if !self.0.on_error.emit(error) {
            rt::tick::uncaught(error);
        }
    }
    /// `emitClose()`. Its listeners go after it: they would keep alive what they capture.
    fn emit_close(&self) {
        let i = &self.0;
        if i.socket.borrow().is_some() {
            if let Some(e) = i.extension.borrow().clone() {
                e.cleanup();
            }
            if let Some(r) = self.receiver() {
                r.silence();
            }
        }
        i.ready_state.set(ReadyState::Closed);
        let message = i.close_message.borrow().clone();
        i.on_close.emit(&(i.close_code.get(), message));
        i.on_open.remove_all();
        i.on_message.remove_all();
        i.on_close.remove_all();
        i.on_error.remove_all();
        i.on_ping.remove_all();
        i.on_pong.remove_all();
        i.on_upgrade.remove_all();
        i.on_unexpected_response.remove_all();
    }
    /// `emitErrorAndClose`.
    fn emit_error_and_close(&self, error: &Error) {
        self.0.ready_state.set(ReadyState::Closing);
        self.0.error_emitted.set(true);
        self.emit_error(error);
        self.emit_close();
    }
    /// `abortHandshake(websocket, req, message)`.
    fn abort_request(&self, message: &str) {
        self.0.ready_state.set(ReadyState::Closing);
        let req = self.0.handshake.borrow().as_ref().map(|h| {
            h.aborted.set(true);
            h.req.clone()
        });
        if let Some(req) = req {
            req.abort();
            if let Some(socket) = req.socket().filter(|s| !s.destroyed()) {
                socket.destroy();
            }
        }
        let (ws, error) = (self.clone(), Error::new(message));
        next_tick(move || ws.emit_error_and_close(&error));
    }
    /// `abortHandshake(websocket, socket, message)`.
    fn abort_socket(&self, socket: &Socket, message: &str) {
        self.0.ready_state.set(ReadyState::Closing);
        socket.destroy_with(Error::new(message));
        let ws = self.clone();
        socket.once_error(move |e| ws.emit_error(e));
        let ws = self.clone();
        socket.once_close(move || ws.emit_close());
    }
}

/// What the receiver tells it.
impl WebSocket {
    pub(crate) fn receiver_message(&self, data: Bytes, binary: bool) {
        self.0.on_message.emit(&(data, binary));
    }
    pub(crate) fn receiver_ping(&self, data: Bytes) {
        if self.0.options.auto_pong.unwrap_or(true) {
            // Too long a ping never gets here.
            let _ = self.control(10, data.clone(), None);
        }
        self.0.on_ping.emit(&data);
    }
    pub(crate) fn receiver_pong(&self, data: Bytes) {
        self.0.on_pong.emit(&data);
    }
    /// `receiverOnConclude`.
    pub(crate) fn receiver_conclude(&self, code: u16, reason: Bytes) {
        let i = &self.0;
        i.close_frame_received.set(true);
        *i.close_message.borrow_mut() = reason.clone();
        i.close_code.set(code);
        if self.with_socket(Socket::has_websocket) != Some(true) {
            return;
        }
        self.stop_reading();
        // It passed the checks of a close frame, so it can be sent.
        let _ = self.close_now((code != 1005).then_some(code), &reason);
    }
    /// `receiverOnError`, and what waited for it after the socket closed.
    fn receiver_error(&self, error: &Error) {
        let i = &self.0;
        let Some(receiver) = self.receiver().filter(|_| i.ready_state.get() != ReadyState::Closed) else { return };
        receiver.error_emitted.set(true);
        let attached = self.with_socket(Socket::has_websocket) == Some(true);
        if attached {
            self.stop_reading();
            let _ = self.close_now(Some(receiver.failed_with()), b"");
        }
        if !i.error_emitted.replace(true) {
            self.emit_error(error);
        }
        if !attached {
            self.emit_close();
        }
    }
    /// Nothing the socket still brings matters, but its end does.
    fn stop_reading(&self) {
        if let Some(data) = self.0.on_socket.borrow_mut().data.take() {
            data.off();
        }
        if let Some(socket) = self.socket() {
            next_tick(move || socket.resume());
        }
    }
}
/// What the socket tells it.
impl WebSocket {
    /// `socketOnClose`.
    fn socket_close(&self) {
        let (Some(socket), Some(receiver)) = (self.socket(), self.receiver()) else { return };
        let i = &self.0;
        let listeners = i.on_socket.take();
        listeners.data.iter().chain(&listeners.others).for_each(Subscription::off);
        i.ready_state.set(ReadyState::Closing);
        // It may have been destroyed before it handed over all it read, as when it was paused.
        let left = socket.readable_length();
        if !socket.readable_ended()
            && !i.close_frame_received.get()
            && !receiver.error_emitted.get()
            && left != 0
            && let Some(chunk) = socket.read_n(left)
        {
            receiver.writable.write(chunk);
        }
        receiver.writable.end();
        socket.set_websocket(false);
        if let Some(timer) = i.close_timer.take() {
            timer.clear();
        }
        if receiver.writable.writable_finished() || receiver.error_emitted.get() {
            self.emit_close();
        } else {
            let ws = self.clone();
            receiver.writable.on_finish(move || ws.emit_close());
        }
    }
    /// `socketOnEnd`.
    fn socket_end(&self) {
        self.0.ready_state.set(ReadyState::Closing);
        if let Some(r) = self.receiver() {
            r.writable.end();
        }
        self.with_socket(|s| s.end());
    }
}

impl WebSocket {
    /// `a === b`.
    pub fn is_same(&self, other: &WebSocket) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// A handle that does not keep it alive.
    pub fn downgrade(&self) -> WeakWebSocket {
        WeakWebSocket(Rc::downgrade(&self.0))
    }
    /// `readyState`.
    pub fn ready_state(&self) -> ReadyState {
        self.0.ready_state.get()
    }
    /// `readyState === WebSocket.OPEN`.
    pub fn is_open(&self) -> bool {
        self.ready_state() == ReadyState::Open
    }
    /// `bufferedAmount`: bytes given to `send` that are not written yet.
    pub fn buffered_amount(&self) -> usize {
        let waiting = self.sender().map_or(0, |s| s.buffered.get());
        self.with_socket(|s| s.writable_length() + waiting).unwrap_or(self.0.buffered_amount.get())
    }
    /// `isPaused`.
    pub fn is_paused(&self) -> bool {
        self.0.paused.get()
    }
    /// `protocol`: the subprotocol agreed on, or nothing.
    pub fn protocol(&self) -> String {
        self.0.protocol.borrow().clone()
    }
    /// `extensions`.
    pub fn extensions(&self) -> &'static str {
        if self.0.extension.borrow().is_some() { NAME } else { "" }
    }
    /// `url`; nothing on the server's side.
    pub fn url(&self) -> &str {
        &self.0.url
    }

    /// `ws._receiver._maxPayload = bytes`: the longest message from now on, 0 for any. Nothing until it is open.
    pub fn set_max_payload(&self, bytes: i64) {
        if let Some(r) = self.receiver() {
            r.set_max_payload(bytes as i32);
        }
    }

    /// `pause()`: stops reading. What was read already may still come.
    pub fn pause(&self) {
        if matches!(self.ready_state(), ReadyState::Open | ReadyState::Closing) {
            self.0.paused.set(true);
            self.with_socket(|s| s.pause());
        }
    }
    /// `resume()`.
    pub fn resume(&self) {
        if matches!(self.ready_state(), ReadyState::Open | ReadyState::Closing) {
            self.0.paused.set(false);
            if !self.receiver().is_some_and(|r| r.writable.writable_need_drain()) {
                self.with_socket(|s| s.resume());
            }
        }
    }

    /// `send(data)`: a string is a text message, bytes are a binary one. Fails only while connecting; once it is
    /// closing the message is dropped.
    pub fn send(&self, data: impl IntoChunk) -> Result<()> {
        self.send_now(data, SendOptions::default(), None)
    }
    /// `send(data, options)`.
    pub fn send_with(&self, data: impl IntoChunk, options: SendOptions) -> Result<()> {
        self.send_now(data, options, None)
    }
    /// `send(data, options, callback)`: called when it was written, or with why it was not.
    pub fn send_cb(&self, data: impl IntoChunk, options: SendOptions, f: impl FnOnce(Result<()>) + 'static) -> Result<()> {
        self.send_now(data, options, Some(Box::new(f)))
    }
    fn send_now(&self, data: impl IntoChunk, options: SendOptions, done: Option<SendCallback>) -> Result<()> {
        let binary = options.binary.unwrap_or(!data.is_text());
        let Some((sender, data, done)) = self.sendable(data.into_chunk(), done)? else { return Ok(()) };
        let options = Send {
            binary,
            compress: !options.no_compress && self.0.extension.borrow().is_some(),
            fin: !options.more,
            mask: !self.0.is_server,
        };
        sender.send(data, &options, done);
        Ok(())
    }
    /// What every kind of sending starts with: nothing goes out unless it is open (`sendAfterClose`).
    fn sendable(&self, data: Bytes, done: Option<SendCallback>) -> Result<Option<Sendable>> {
        let state = self.ready_state();
        if state == ReadyState::Connecting {
            return Err(Error::new("WebSocket is not open: readyState 0 (CONNECTING)"));
        }
        let sender = self.sender();
        if state == ReadyState::Open {
            return Ok(sender.map(|s| (s, data, done)));
        }
        let buffered = sender.as_ref().map_or(&self.0.buffered_amount, |s| &s.buffered);
        buffered.set(buffered.get() + data.len());
        if let Some(done) = done {
            let error = Error::new(format!("WebSocket is not open: readyState {} ({})", state as u8, state.name()));
            next_tick(move || done(Err(error)));
        }
        Ok(None)
    }
    /// `ping(data)`. Fails while connecting, or with more than 125 bytes.
    pub fn ping(&self, data: impl IntoChunk) -> Result<()> {
        self.control(9, data.into_chunk(), None)
    }
    /// `ping(data, undefined, callback)`.
    pub fn ping_cb(&self, data: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> Result<()> {
        self.control(9, data.into_chunk(), Some(Box::new(f)))
    }
    /// `pong(data)`: only for `auto_pong: false`, or unasked.
    pub fn pong(&self, data: impl IntoChunk) -> Result<()> {
        self.control(10, data.into_chunk(), None)
    }
    /// `pong(data, undefined, callback)`.
    pub fn pong_cb(&self, data: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> Result<()> {
        self.control(10, data.into_chunk(), Some(Box::new(f)))
    }
    fn control(&self, opcode: u8, data: Bytes, done: Option<SendCallback>) -> Result<()> {
        match self.sendable(data, done)? {
            Some((sender, data, done)) => sender.control(opcode, data, !self.0.is_server, done),
            None => Ok(()),
        }
    }

    /// `close()`: a close frame without a code, which the other side sees as 1005. While connecting it gives up, with
    /// an `error`.
    pub fn close(&self) {
        // Only a code or a reason can be wrong.
        let _ = self.close_now(None, b"");
    }
    /// `close(code, reason)`. Fails when the code cannot be sent (1005, 1006, below 1000…) or the reason is longer
    /// than 123 bytes.
    pub fn close_with(&self, code: u16, reason: impl AsRef<[u8]>) -> Result<()> {
        self.close_now(Some(code), reason.as_ref())
    }
    fn close_now(&self, code: Option<u16>, reason: &[u8]) -> Result<()> {
        let i = &self.0;
        match self.ready_state() {
            ReadyState::Closed => Ok(()),
            ReadyState::Connecting => {
                self.abort_request(NOT_CONNECTED);
                Ok(())
            }
            ReadyState::Closing => {
                if i.close_frame_sent.get() {
                    self.end_if_answered();
                }
                Ok(())
            }
            ReadyState::Open => {
                i.ready_state.set(ReadyState::Closing);
                let Some(sender) = self.sender() else { return Ok(()) };
                let ws = self.clone();
                let sent = move |r: Result<()>| {
                    if r.is_ok() {
                        ws.0.close_frame_sent.set(true);
                        ws.end_if_answered();
                    }
                };
                sender.close(code, reason, !i.is_server, Box::new(sent))?;
                // Most of the time the other side answers; it has this long.
                if let Some(socket) = self.socket() {
                    let timer = set_timeout(i.options.close_timeout.unwrap_or(CLOSE_TIMEOUT), move || socket.destroy());
                    *i.close_timer.borrow_mut() = Some(timer);
                }
                Ok(())
            }
        }
    }
    fn end_if_answered(&self) {
        if self.0.close_frame_received.get() || self.receiver().is_some_and(|r| r.error_emitted.get()) {
            self.with_socket(|s| s.end());
        }
    }
    /// `terminate()`: destroys the connection; `close` comes with 1006. While connecting it gives up, with an `error`.
    pub fn terminate(&self) {
        match self.ready_state() {
            ReadyState::Closed => {}
            ReadyState::Connecting => self.abort_request(NOT_CONNECTED),
            ReadyState::Open | ReadyState::Closing => {
                if let Some(socket) = self.socket() {
                    self.0.ready_state.set(ReadyState::Closing);
                    socket.destroy();
                }
            }
        }
    }
}

macro_rules! events {
    ($($(#[$doc:meta])* $field:ident $once:ident: |$e:ident| ($($arg:expr),*) as ($($t:ty),*);)*) => {
        impl WebSocket {$(
            $(#[$doc])*
            pub fn $field(&self, f: impl Fn($($t),*) + 'static) -> Subscription {
                self.0.$field.on(move |$e| f($($arg),*))
            }
            pub fn $once(&self, f: impl Fn($($t),*) + 'static) -> Subscription {
                self.0.$field.once(move |$e| f($($arg),*))
            }
        )*}
    };
}
events! {
    /// `open`.
    on_open once_open: |_e| () as ();
    /// `message` (data, isBinary).
    on_message once_message: |e| (&e.0, e.1) as (&Bytes, bool);
    /// `close` (code, reason): 1005 when the other side gave no code, 1006 when it sent no close frame.
    on_close once_close: |e| (e.0, &e.1) as (u16, &Bytes);
    /// `error`; `close` follows.
    on_error once_error: |e| (e) as (&Error);
    /// `ping`. It was answered already, unless `auto_pong` is false.
    on_ping once_ping: |e| (e) as (&Bytes);
    /// `pong`.
    on_pong once_pong: |e| (e) as (&Bytes);
    /// `upgrade`: the response to a client's handshake, before `open`.
    on_upgrade once_upgrade: |e| (e) as (&IncomingMessage);
    /// `unexpected-response`: the server answered a client's handshake otherwise. With a listener it is the listener's
    /// to end (`terminate()`, or read the response); without one it is the error `Unexpected server response: <status>`.
    on_unexpected_response once_unexpected_response: |e| (&e.0, &e.1) as (&ClientRequest, &IncomingMessage);
}
impl WebSocket {
    /// `events.once(ws, "open")`: rejects with an `error` that comes first.
    pub fn opened(&self) -> Promise<Result<()>> {
        self.first(|ws, f| ws.once_open(move || f(())))
    }
    /// `events.once(ws, "message")`.
    pub fn next_message(&self) -> Promise<Result<(Bytes, bool)>> {
        self.first(|ws, f| ws.once_message(move |data, binary| f((data.clone(), binary))))
    }
    /// `events.once(ws, "close")`, but an `error` does not reject it.
    pub fn closed(&self) -> Promise<(u16, Bytes)> {
        let d = Deferred::new();
        let done = d.clone();
        self.once_close(move |code, reason| _ = done.resolve((code, reason.clone())));
        d.promise()
    }
    fn first<T: Clone + 'static>(&self, listen: impl FnOnce(&Self, Box<dyn Fn(T)>) -> Subscription) -> Promise<Result<T>> {
        let d = Deferred::new();
        let failed = {
            let d = d.clone();
            self.once_error(move |e| _ = d.resolve(Err(e.clone())))
        };
        let done = d.clone();
        listen(
            self,
            Box::new(move |value| {
                failed.off();
                done.resolve(Ok(value));
            }),
        );
        d.promise()
    }
}
