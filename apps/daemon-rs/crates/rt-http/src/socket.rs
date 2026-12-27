//! The connection a message is on: any `Duplex`, with what `net.Socket` adds where there is one.
use crate::glue::HttpParser;
use crate::outgoing::OutgoingMessage;
use crate::tls::TlsSocket;
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, Result};
use rt_fs::stream::{AnyStream, Bytes, Callback, Duplex, IntoChunk, Stream};
use rt_process::net;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};

enum Conn {
    Net(net::Socket),
    Tls(TlsSocket),
    Plain,
}
pub(crate) struct Inner {
    duplex: Duplex,
    conn: Conn,
    remote: RefCell<Option<String>>,
    /// `_httpMessage`.
    pub message: RefCell<Option<OutgoingMessage>>,
    pub parser: RefCell<Option<Rc<HttpParser>>>,
    /// `_paused`: stopped until enough of the responses were sent.
    pub paused: Cell<bool>,
    /// 'free' and 'agentRemove'.
    pub free: Emitter<()>,
    pub agent_remove: Emitter<()>,
    pub had_error: Cell<bool>,
    /// A WebSocket took it (ws's mark on the socket).
    pub websocket: Cell<bool>,
    /// What watches the connection while no request is on it.
    pub guards: RefCell<Vec<Subscription>>,
}

/// `req.socket`, and the socket an `upgrade` hands over. It derefs to its [`Duplex`]; clones are the same socket.
#[derive(Clone)]
pub struct Socket(pub(crate) Rc<Inner>);
#[derive(Clone)]
pub struct WeakSocket(Weak<Inner>);
impl WeakSocket {
    pub fn upgrade(&self) -> Option<Socket> {
        self.0.upgrade().map(Socket)
    }
}
impl Deref for Socket {
    type Target = Duplex;
    fn deref(&self) -> &Duplex {
        &self.0.duplex
    }
}
impl AnyStream for Socket {
    fn stream(&self) -> Stream {
        self.0.duplex.stream()
    }
}
impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Socket")
    }
}
impl From<net::Socket> for Socket {
    fn from(s: net::Socket) -> Self {
        Self::build(s.as_duplex().clone(), Conn::Net(s))
    }
}
impl From<&net::Socket> for Socket {
    fn from(s: &net::Socket) -> Self {
        s.clone().into()
    }
}
impl From<TlsSocket> for Socket {
    fn from(s: TlsSocket) -> Self {
        Self::build(s.as_duplex().clone(), Conn::Tls(s))
    }
}
impl From<Duplex> for Socket {
    fn from(d: Duplex) -> Self {
        Self::build(d, Conn::Plain)
    }
}
impl From<&Duplex> for Socket {
    fn from(d: &Duplex) -> Self {
        d.clone().into()
    }
}
impl From<Socket> for Duplex {
    fn from(s: Socket) -> Self {
        s.0.duplex.clone()
    }
}

impl Socket {
    fn build(duplex: Duplex, conn: Conn) -> Self {
        Self(Rc::new(Inner {
            duplex,
            conn,
            remote: RefCell::default(),
            message: RefCell::default(),
            parser: RefCell::default(),
            paused: Cell::new(false),
            free: Emitter::new(),
            agent_remove: Emitter::new(),
            had_error: Cell::new(false),
            websocket: Cell::new(false),
            guards: RefCell::default(),
        }))
    }
    /// A connection that is only an address, for a request made in memory (`inject`).
    pub fn mock(remote_address: impl Into<String>) -> Self {
        let mut o = rt_fs::stream::DuplexOptions::new().read(|_, _| {}).write(|_, _, done| done.ok());
        o.no_auto_destroy = true;
        let s: Self = Duplex::new(o).into();
        *s.0.remote.borrow_mut() = Some(remote_address.into());
        s
    }
    /// Whether a WebSocket is on it.
    #[doc(hidden)]
    pub fn has_websocket(&self) -> bool {
        self.0.websocket.get()
    }
    #[doc(hidden)]
    pub fn set_websocket(&self, on: bool) {
        self.0.websocket.set(on);
    }
    /// `a === b`.
    pub fn is_same(&self, other: &Socket) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// The same stream, whatever wraps it: how `server.emit("connection", duplex)` finds `req.socket` again.
    pub fn is_stream(&self, stream: &dyn AnyStream) -> bool {
        self.0.duplex.ptr_eq(stream)
    }
    /// A handle that does not keep the socket alive.
    pub fn downgrade(&self) -> WeakSocket {
        WeakSocket(Rc::downgrade(&self.0))
    }
    /// The `net.Socket` under it: `None` for a plain duplex.
    pub fn net(&self) -> Option<&net::Socket> {
        match &self.0.conn {
            Conn::Net(s) => Some(s),
            Conn::Tls(s) => s.net(),
            Conn::Plain => None,
        }
    }
    /// The TLS connection, when it is one.
    pub fn tls(&self) -> Option<&TlsSocket> {
        if let Conn::Tls(s) = &self.0.conn { Some(s) } else { None }
    }
    /// `socket.encrypted`.
    pub fn encrypted(&self) -> bool {
        self.tls().is_some()
    }
    /// The plain duplex.
    pub fn as_duplex(&self) -> &Duplex {
        &self.0.duplex
    }
    /// `remoteAddress`: `None` for a unix socket or a plain duplex.
    pub fn remote_address(&self) -> Option<String> {
        self.0.remote.borrow().clone().or_else(|| self.net()?.remote_address())
    }
    /// `remotePort`.
    pub fn remote_port(&self) -> Option<u16> {
        self.net()?.remote_port()
    }
    /// `localAddress`.
    pub fn local_address(&self) -> Option<String> {
        self.net()?.local_address()
    }
    /// `localPort`.
    pub fn local_port(&self) -> Option<u16> {
        self.net()?.local_port()
    }
    /// `socket.connecting`.
    pub fn connecting(&self) -> bool {
        self.net().is_some_and(net::Socket::connecting)
    }
    /// `setTimeout(ms)`; 0 turns it off. Nothing on a plain duplex.
    pub fn set_timeout(&self, ms: i64) {
        if let Some(s) = self.net() {
            s.set_timeout(ms);
        }
    }
    /// `on("timeout", f)`.
    pub fn on_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.net().map_or_else(|| Subscription::new(|| {}), |s| s.on_timeout(f))
    }
    /// `once("connect", f)`.
    pub fn once_connect(&self, f: impl Fn() + 'static) -> Subscription {
        self.net().map_or_else(|| Subscription::new(|| {}), |s| s.once_connect(f))
    }
    /// `setNoDelay(on)`.
    pub fn set_no_delay(&self, on: bool) {
        if let Some(s) = self.net() {
            s.set_no_delay(on);
        }
    }
    /// `setKeepAlive(on, initialDelayMs)`.
    pub fn set_keep_alive(&self, on: bool, initial_delay_ms: i64) {
        if let Some(s) = self.net() {
            s.set_keep_alive(on, initial_delay_ms);
        }
    }
    /// `destroySoon()`: destroys it once everything written was flushed. A plain duplex only ends.
    pub fn destroy_soon(&self) {
        match &self.0.conn {
            Conn::Net(s) => s.destroy_soon(),
            Conn::Tls(s) => s.destroy_soon(),
            Conn::Plain => self.0.duplex.end(),
        }
    }
    /// `ref()`: nothing to do here (the process exits explicitly).
    pub fn ref_(&self) {}
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}
    /// `write(chunk)`.
    pub fn write(&self, chunk: impl IntoChunk) -> bool {
        self.write_raw(chunk.into_chunk(), None)
    }
    /// `write(chunk, callback)`.
    pub fn write_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> bool {
        self.write_raw(chunk.into_chunk(), Some(Callback::new(|e| f(e.map_or(Ok(()), Err)))))
    }
    pub(crate) fn write_raw(&self, chunk: Bytes, done: Option<Callback>) -> bool {
        match (&self.0.conn, done) {
            (Conn::Net(s), None) => s.write(chunk),
            (Conn::Net(s), Some(cb)) => s.write_cb(chunk, |r| cb.done(r)),
            (_, None) => self.0.duplex.write(chunk),
            (_, Some(cb)) => self.0.duplex.write_cb(chunk, |r| cb.done(r)),
        }
    }
    pub(crate) fn message(&self) -> Option<OutgoingMessage> {
        self.0.message.borrow().clone()
    }
    pub(crate) fn set_message(&self, m: Option<&OutgoingMessage>) {
        let old = std::mem::replace(&mut *self.0.message.borrow_mut(), m.cloned());
        drop(old);
    }
    pub(crate) fn parser(&self) -> Option<Rc<HttpParser>> {
        self.0.parser.borrow().clone()
    }
    pub(crate) fn failed(&self) -> Option<Error> {
        self.0.duplex.errored()
    }
}
/// `readStart(socket)`.
pub(crate) fn read_start(socket: Option<&Socket>) {
    if let Some(s) = socket
        && !s.0.paused.get()
        && s.readable()
    {
        s.resume();
    }
}
/// `readStop(socket)`.
pub(crate) fn read_stop(socket: Option<&Socket>) {
    if let Some(s) = socket {
        s.pause();
    }
}
