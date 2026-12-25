//! `net.Server`.
use super::raw::{Bind, Listener};
use super::{Address, AddressInfo, Socket, SocketOptions};
use crate::dns::lookup_all;
use crate::errors::coded;
use crate::net::ip::is_ip;
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise};
use rt_core::{Error, Result, next_tick, spawn};
use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

/// `net.createServer(options)`.
#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Connections stay writable once the peer ended.
    pub allow_half_open: bool,
    /// Connections read nothing until `resume()`.
    pub pause_on_connect: bool,
    pub no_delay: bool,
    pub keep_alive: bool,
    /// Milliseconds.
    pub keep_alive_initial_delay: i64,
    pub high_water_mark: Option<usize>,
}

/// `server.listen` options (`exclusive` only matters to `cluster`): `(port, "127.0.0.1").into()`, `port.into()` (every address), `"/run/x.sock".into()`.
#[derive(Clone, Debug, Default)]
pub struct ListenOptions {
    /// A unix socket; it wins over `host` and `port`.
    pub path: Option<String>,
    /// 0 picks a free one.
    pub port: u16,
    /// Every address when `None`.
    pub host: Option<String>,
    /// 511 when `None`.
    pub backlog: Option<u32>,
    pub ipv6_only: bool,
}
impl From<&str> for ListenOptions {
    fn from(path: &str) -> Self {
        Self { path: Some(path.into()), ..Default::default() }
    }
}
impl From<&String> for ListenOptions {
    fn from(path: &String) -> Self {
        path.as_str().into()
    }
}
impl From<String> for ListenOptions {
    fn from(path: String) -> Self {
        Self { path: Some(path), ..Default::default() }
    }
}
impl From<u16> for ListenOptions {
    fn from(port: u16) -> Self {
        Self { port, ..Default::default() }
    }
}
impl From<(u16, &str)> for ListenOptions {
    fn from((port, host): (u16, &str)) -> Self {
        Self { port, host: Some(host.into()), ..Default::default() }
    }
}

#[derive(Default)]
struct Inner {
    options: ServerOptions,
    listener: RefCell<Option<Rc<Listener>>>,
    /// Wakes the accept loop when the listener goes.
    stop: RefCell<Option<Deferred<()>>>,
    /// Bumped by `listen` and `close`: a lookup that ends after either is dropped.
    turn: Cell<u64>,
    connections: Cell<usize>,
    connection: Emitter<Socket>,
    listening: Emitter<()>,
    close: Emitter<()>,
    error: Emitter<Error>,
}

/// `net.Server`: accepts TCP or unix-socket connections. Dropping every handle does not close it.
#[derive(Clone)]
pub struct Server(Rc<Inner>);

/// `net.createServer(options, onConnection)`.
pub fn create_server(options: ServerOptions, on_connection: impl Fn(&Socket) + 'static) -> Server {
    let server = Server(Rc::new(Inner { options, ..Default::default() }));
    server.0.connection.on(on_connection);
    server
}

impl Server {
    /// `listen(options)`. Resolves at `listening`; a failure (`listen EADDRINUSE: address already in use 127.0.0.1:80`)
    /// rejects it and is not emitted as `error` too. A path or an IP address is bound before this returns: a `umask` set
    /// around the call decides the socket file's mode.
    pub fn listen(&self, options: impl Into<ListenOptions>) -> Promise<Result<()>> {
        let options = options.into();
        if self.0.listener.borrow().is_some() {
            return Promise::resolved(Err(coded("Error", "ERR_SERVER_ALREADY_LISTEN", "Listen method has been called more than once without closing.")));
        }
        let turn = self.0.turn.get() + 1;
        self.0.turn.set(turn);
        let bind = Bind { path: options.path, address: options.host.filter(|h| !h.is_empty()), port: options.port, backlog: options.backlog, ipv6_only: options.ipv6_only };
        let named = bind.path.is_none() && bind.address.as_deref().is_some_and(|h| is_ip(h) == 0);
        let done = Deferred::new();
        let promise = done.promise();
        if !named {
            self.start(&bind, done);
            return promise;
        }
        let this = self.clone();
        spawn(async move {
            let host = bind.address.clone().unwrap_or_default();
            let found = lookup_all(&host).await;
            if this.0.turn.get() != turn {
                return;
            }
            match found {
                Ok(all) => {
                    // A link-local IPv6 address without its interface cannot be bound.
                    let usable = all.iter().find(|a| !(a.family == 6 && a.address.to_lowercase().starts_with("fe80:"))).or(all.first());
                    this.start(&Bind { address: usable.map(|a| a.address.clone()), ..bind }, done);
                }
                Err(e) => {
                    done.reject(e);
                }
            }
        })
        .detach();
        promise
    }
    fn start(&self, bind: &Bind, done: Deferred<Result<()>>) {
        let listener = match Listener::bind(bind) {
            Ok(l) => Rc::new(l),
            Err(e) => {
                next_tick(move || {
                    done.reject(e);
                });
                return;
            }
        };
        let stop = Deferred::new();
        let stopped = stop.promise();
        let weak = Rc::downgrade(&listener);
        *self.0.stop.borrow_mut() = Some(stop);
        *self.0.listener.borrow_mut() = Some(listener);
        let this = self.clone();
        tokio::task::spawn_local(async move {
            loop {
                let next = poll_fn(|cx| weak.upgrade().map_or(Poll::Ready(None), |l| l.poll_accept(cx).map(Some)));
                let next = tokio::select! {
                    biased;
                    _ = stopped.clone() => return,
                    next = next => next,
                };
                match next {
                    Some(Ok(stream)) => this.accepted(stream),
                    // Out of descriptors: the pending connection waits until one is free.
                    Some(Err(e)) if matches!(e.code(), Some("EMFILE" | "ENFILE")) => tokio::time::sleep(Duration::from_millis(50)).await,
                    Some(Err(e)) if matches!(e.code(), Some("ECONNABORTED" | "EINTR")) => {}
                    Some(Err(e)) => {
                        this.0.error.emit(&e);
                    }
                    None => return,
                }
            }
        });
        let this = self.clone();
        next_tick(move || {
            if this.listening() {
                this.0.listening.emit(&());
            }
            done.resolve(Ok(()));
        });
    }
    fn accepted(&self, stream: super::raw::Stream) {
        let o = &self.0.options;
        if o.no_delay {
            stream.set_no_delay(true);
        }
        if o.keep_alive {
            stream.set_keep_alive(true, o.keep_alive_initial_delay);
        }
        let socket = Socket::from_stream(stream, SocketOptions { allow_half_open: o.allow_half_open, pause_on_create: o.pause_on_connect, high_water_mark: o.high_water_mark, ..Default::default() });
        self.0.connections.set(self.0.connections.get() + 1);
        let this = self.clone();
        socket.once_close(move || {
            this.0.connections.set(this.0.connections.get() - 1);
            this.close_if_drained();
        });
        self.0.connection.emit(&socket);
    }
    fn close_if_drained(&self) {
        if self.0.listener.borrow().is_some() || self.0.connections.get() > 0 {
            return;
        }
        let this = self.clone();
        next_tick(move || {
            this.0.close.emit(&());
        });
    }
    /// `close(callback)`: stops listening now (a unix socket's file is removed) and resolves once every connection has
    /// ended; it ends none itself. `ERR_SERVER_NOT_RUNNING` when it was not listening.
    pub fn close(&self) -> Promise<Result<()>> {
        self.0.turn.set(self.0.turn.get() + 1);
        let was = self.0.listener.borrow_mut().take();
        let running = was.is_some();
        drop(was);
        let stop = self.0.stop.borrow_mut().take();
        if let Some(s) = stop {
            s.resolve(());
        }
        let done = Deferred::new();
        let promise = done.promise();
        self.0.close.once(move |_| {
            done.resolve(if running { Ok(()) } else { Err(coded("Error", "ERR_SERVER_NOT_RUNNING", "Server is not running.")) });
        });
        self.close_if_drained();
        promise
    }
    /// `server.listening`.
    pub fn listening(&self) -> bool {
        self.0.listener.borrow().is_some()
    }
    /// `server.address()`: `None` when not listening.
    pub fn address(&self) -> Option<Address> {
        self.0.listener.borrow().as_ref().and_then(|l| l.address())
    }
    /// `server.address() as AddressInfo`: `None` for a unix socket too.
    pub fn address_info(&self) -> Option<AddressInfo> {
        match self.address() {
            Some(Address::Tcp(a)) => Some(a),
            _ => None,
        }
    }
    /// `(server.address() as AddressInfo).port`; 0 when it has none.
    pub fn port(&self) -> u16 {
        self.address_info().map_or(0, |a| a.port)
    }
    /// `getConnections`: how many are open.
    pub fn connections(&self) -> usize {
        self.0.connections.get()
    }
    /// `on("connection", f)`.
    pub fn on_connection(&self, f: impl Fn(&Socket) + 'static) -> Subscription {
        self.0.connection.on(f)
    }
    /// `once("connection", f)`.
    pub fn once_connection(&self, f: impl Fn(&Socket) + 'static) -> Subscription {
        self.0.connection.once(f)
    }
    /// `on("listening", f)`.
    pub fn on_listening(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.listening.on(move |_| f())
    }
    /// `on("close", f)`: not listening any more, and no connection left.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.close.on(move |_| f())
    }
    /// `on("error", f)`: a failure while listening (`accept …`), not one of `listen` itself.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.0.error.on(f)
    }
    /// `ref()`: nothing to do here (the process exits explicitly).
    pub fn ref_(&self) {}
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}
}
