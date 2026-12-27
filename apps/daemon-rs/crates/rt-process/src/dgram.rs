//! `node:dgram`: UDP sockets.
use crate::dns::{LookupOptions, lookup};
use crate::errors::{coded, errno_exception, exception_with_host_port, io_exception};
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise, spawn};
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use tokio::net::UdpSocket;

pub use crate::net::AddressInfo;

/// `createSocket("udp4" | "udp6")`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketType {
    Udp4,
    Udp6,
}
/// `rinfo`: who sent a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteInfo {
    pub address: String,
    pub family: &'static str,
    pub port: u16,
    pub size: usize,
}
/// A received datagram: `on("message", (msg, rinfo) => …)`.
#[derive(Clone, Debug)]
pub struct Message {
    pub data: Vec<u8>,
    pub rinfo: RemoteInfo,
}

/// A UDP socket (`dgram.Socket`).
#[derive(Clone)]
pub struct Socket(Rc<Inner>);
struct Inner {
    kind: SocketType,
    socket: RefCell<Option<Rc<UdpSocket>>>,
    binding: Cell<bool>,
    closed: Deferred<()>,
    message: Emitter<Message>,
    error: Emitter<Error>,
    listening: Emitter<()>,
    close: Emitter<()>,
}

/// `dgram.createSocket(type)`.
pub fn create_socket(kind: SocketType) -> Socket {
    Socket(Rc::new(Inner {
        kind,
        socket: RefCell::default(),
        binding: Cell::default(),
        closed: Deferred::new(),
        message: Emitter::new(),
        error: Emitter::new(),
        listening: Emitter::new(),
        close: Emitter::new(),
    }))
}

fn not_running() -> Error {
    coded("Error", "ERR_SOCKET_DGRAM_NOT_RUNNING", "Not running")
}

impl Socket {
    /// `bind(port, address)`; `None` is every address. Resolves once listening, or fails with `bind EADDRINUSE 1.2.3.4:5`
    /// (the `error` event is not emitted as well).
    pub fn bind(&self, port: u16, address: Option<&str>) -> Promise<Result<()>> {
        let this = self.clone();
        let host = address.unwrap_or(if self.0.kind == SocketType::Udp4 { "0.0.0.0" } else { "::" }).to_string();
        if self.0.closed.is_settled() {
            return Promise::resolved(Err(not_running()));
        }
        if self.0.binding.replace(true) {
            return Promise::resolved(Err(coded("Error", "ERR_SOCKET_ALREADY_BOUND", "Socket is already bound")));
        }
        spawn(async move {
            let done = this.bind_now(&host, port).await;
            if done.is_err() {
                this.0.binding.set(false);
            }
            done
        })
    }
    async fn bind_now(&self, host: &str, port: u16) -> Result<()> {
        let ip = self.resolve(host).await?;
        let fail = |e: std::io::Error| exception_with_host_port(e.raw_os_error().unwrap_or(libc::EIO), "bind", &ip.to_string(), Some(port));
        let socket = Rc::new(UdpSocket::bind(SocketAddr::new(ip, port)).await.map_err(fail)?);
        if self.0.closed.is_settled() {
            return Err(not_running());
        }
        *self.0.socket.borrow_mut() = Some(socket.clone());
        let this = Rc::downgrade(&self.0);
        let closed = self.0.closed.promise();
        tokio::task::spawn_local(async move {
            let mut buffer = vec![0u8; 65536];
            loop {
                let got = tokio::select! {
                    biased;
                    _ = closed.clone() => return,
                    got = socket.recv_from(&mut buffer) => got,
                };
                let Some(this) = this.upgrade() else { return };
                match got {
                    Ok((size, from)) => {
                        let rinfo = RemoteInfo { address: from.ip().to_string(), family: if from.is_ipv4() { "IPv4" } else { "IPv6" }, port: from.port(), size };
                        this.message.emit(&Message { data: buffer[..size].to_vec(), rinfo });
                    }
                    Err(e) => {
                        this.error.emit(&io_exception(&e, "recvmsg"));
                    }
                }
            }
        });
        self.0.listening.emit(&());
        Ok(())
    }
    async fn resolve(&self, host: &str) -> Result<IpAddr> {
        let family = if self.0.kind == SocketType::Udp4 { 4 } else { 6 };
        let found = lookup(host, LookupOptions { family, addrconfig: false }).await?;
        found.address.split('%').next().and_then(|a| a.parse().ok()).ok_or_else(not_running)
    }
    /// `send(data, port, address)`: starts now, resolves with the bytes sent, fails with `send EACCES 1.2.3.255:9`.
    /// `None` is localhost. An unbound socket is bound to a random port first.
    pub fn send(&self, data: impl Into<Vec<u8>>, port: u16, address: Option<&str>) -> Promise<Result<usize>> {
        let this = self.clone();
        let data = data.into();
        let host = address.unwrap_or(if self.0.kind == SocketType::Udp4 { "127.0.0.1" } else { "::1" }).to_string();
        spawn(async move {
            if this.0.closed.is_settled() {
                return Err(not_running());
            }
            if port == 0 {
                return Err(coded("RangeError", "ERR_SOCKET_BAD_PORT", "Port should be > 0 and < 65536. Received type number (0)."));
            }
            if !this.0.binding.get() {
                this.bind(0, None).await?;
            }
            let ip = this.resolve(&host).await?;
            let socket = this.0.socket.borrow().clone().ok_or_else(not_running)?;
            socket.send_to(&data, SocketAddr::new(ip, port)).await.map_err(|e| exception_with_host_port(e.raw_os_error().unwrap_or(libc::EIO), "send", &ip.to_string(), Some(port)))
        })
    }
    fn running(&self) -> Result<Rc<UdpSocket>> {
        self.0.socket.borrow().clone().ok_or_else(not_running)
    }
    /// `setBroadcast(flag)`; fails before `bind`, as Node's does on a socket it has not opened.
    pub fn set_broadcast(&self, on: bool) -> Result<()> {
        self.running()?.set_broadcast(on).map_err(|e| io_exception(&e, "setBroadcast"))
    }
    /// `setTTL(ttl)`.
    pub fn set_ttl(&self, ttl: u32) -> Result<()> {
        if !(1..=255).contains(&ttl) {
            return Err(errno_exception(libc::EINVAL, "setTTL"));
        }
        self.running()?.set_ttl(ttl).map_err(|e| io_exception(&e, "setTTL"))
    }
    /// `address()`: `{ address, family, port }`.
    pub fn address(&self) -> Result<AddressInfo> {
        let at = self.running()?.local_addr().map_err(|e| io_exception(&e, "getsockname"))?;
        Ok(AddressInfo::from(at))
    }
    /// `close()`: no message is delivered after it; `close` is emitted on the next tick. Closing twice fails in Node; here it does nothing.
    pub fn close(&self) {
        if !self.0.closed.resolve(()) {
            return;
        }
        self.0.socket.borrow_mut().take();
        let close = self.0.close.clone();
        tokio::task::spawn_local(async move { close.emit(&()) });
    }
    /// `on("message", f)`.
    pub fn on_message(&self, f: impl Fn(&Message) + 'static) -> Subscription {
        self.0.message.on(f)
    }
    /// `on("error", f)`: an error of a bound socket (`recvmsg ECONNREFUSED`).
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.0.error.on(f)
    }
    /// `on("listening", f)`.
    pub fn on_listening(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.listening.on(move |_| f())
    }
    /// `on("close", f)`.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.0.close.on(move |_| f())
    }
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}
}
