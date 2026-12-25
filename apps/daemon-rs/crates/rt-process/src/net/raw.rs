//! The connection under a [`Socket`](super::Socket): connecting and listening with Node's rules and
//! error text, for code that wants tokio's `AsyncRead + AsyncWrite` rather than a Node stream.
use super::AddressInfo;
use super::ip::is_ip;
use crate::dns::{LookupAddress, LookupFunction, LookupOptions, lookup_with};
use crate::errors::{coded, exception_with_host_port, io_exception, uv_exception_with_host_port};
use rt_core::{Error, Result};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, Interest, ReadBuf};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UnixListener, UnixSocket, UnixStream};

/// A connected TCP or unix-socket stream: tokio's `AsyncRead + AsyncWrite`, no Node semantics.
#[derive(Debug)]
pub enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

/// Where to connect, with `net.connect`'s options that matter below the stream.
#[derive(Clone, Default)]
pub struct Target {
    /// A unix socket; it wins over `host` and `port`. A leading NUL is Linux's abstract namespace.
    pub path: Option<String>,
    /// `localhost` when empty.
    pub host: String,
    pub port: u16,
    /// 4, 6, or 0 for both.
    pub family: u8,
    pub local_address: Option<String>,
    pub local_port: u16,
    pub lookup: Option<LookupFunction>,
    /// `autoSelectFamily`: `None` is Node's default, on.
    pub auto_select_family: Option<bool>,
    /// Milliseconds before the next address is tried; 250 by default.
    pub auto_select_family_attempt_timeout: Option<i64>,
}

impl Stream {
    /// Connects as `net.connect` does: a name is looked up and its addresses tried in turn, alternating families.
    /// Fails with `connect ECONNREFUSED 127.0.0.1:80`, `connect ENOENT /x.sock`, `getaddrinfo ENOTFOUND x`, or an
    /// `AggregateError` (code of the first, `errors` prop) when several addresses failed. Dropping the future gives up.
    pub async fn connect(target: &Target) -> Result<Stream> {
        if let Some(path) = &target.path {
            return connect_unix(path).await;
        }
        let host = if target.host.is_empty() { "localhost" } else { &target.host };
        if host.contains('\0') {
            return Err(crate::errors::invalid_arg_value("options.host", host, "must be a string without null bytes"));
        }
        if let Some(local) = target.local_address.as_deref().filter(|l| is_ip(l) == 0) {
            return Err(invalid_ip(local));
        }
        if is_ip(host) != 0 {
            return connect_tcp(host, target).await;
        }
        let options = LookupOptions { family: target.family, addrconfig: target.family == 0 };
        let found = match &target.lookup {
            Some(f) => f(host.to_string(), options).await?,
            None => lookup_with(host, options).await?,
        };
        let several = target.family == 0 && target.local_address.is_none() && target.auto_select_family != Some(false);
        let attempts = if several { alternate(&found) } else { found.iter().take(1).cloned().collect() };
        let Some(first) = attempts.first() else {
            return Err(invalid_ip(found.first().map_or("undefined", |a| a.address.as_str())));
        };
        if is_ip(&first.address) == 0 {
            return Err(invalid_ip(&first.address));
        }
        if attempts.len() == 1 {
            return connect_tcp(&first.address, target).await;
        }
        let limit = Duration::from_millis(target.auto_select_family_attempt_timeout.unwrap_or(250).max(10) as u64);
        // An attempt that is only slow keeps its place in Node too, but loses to the next one once that has started.
        let mut errors: Vec<Error> = vec![];
        for (i, a) in attempts.iter().enumerate() {
            let last = i + 1 == attempts.len();
            let attempt = connect_tcp(&a.address, target);
            let done = if last { attempt.await } else { tokio::time::timeout(limit, attempt).await.unwrap_or_else(|_| Err(timed_out(&a.address, target.port))) };
            match done {
                Ok(s) => return Ok(s),
                Err(e) => errors.push(e),
            }
        }
        Err(aggregate(&errors))
    }
    /// The descriptor's peer; `None` for a unix socket or a closed peer.
    pub fn peer_address(&self) -> Option<AddressInfo> {
        match self {
            Self::Tcp(s) => s.peer_addr().ok().map(AddressInfo::from),
            Self::Unix(_) => None,
        }
    }
    /// The local end; `None` for a unix socket.
    pub fn local_address(&self) -> Option<AddressInfo> {
        match self {
            Self::Tcp(s) => s.local_addr().ok().map(AddressInfo::from),
            Self::Unix(_) => None,
        }
    }
    /// `setNoDelay(on)`; nothing on a unix socket.
    pub fn set_no_delay(&self, on: bool) {
        if let Self::Tcp(s) = self {
            let _ = s.set_nodelay(on);
        }
    }
    /// `setKeepAlive(on, initialDelayMs)`; nothing on a unix socket.
    pub fn set_keep_alive(&self, on: bool, initial_delay_ms: i64) {
        if let Self::Tcp(s) = self {
            let set = |level: i32, name: i32, value: i32| unsafe {
                libc::setsockopt(s.as_raw_fd(), level, name, (&raw const value).cast(), size_of::<i32>() as libc::socklen_t);
            };
            set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, on as i32);
            let seconds = (initial_delay_ms / 1000).clamp(0, i32::MAX as i64) as i32;
            if on && seconds > 0 {
                #[cfg(target_os = "macos")]
                set(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, seconds);
                #[cfg(not(target_os = "macos"))]
                {
                    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, seconds);
                    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 1);
                    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 10);
                }
            }
        }
    }
    /// Sends FIN (or ENOTCONN's silence): the peer's readable side ends, ours stays open.
    pub fn shutdown_write(&self) -> io::Result<()> {
        if unsafe { libc::shutdown(self.as_raw_fd(), libc::SHUT_WR) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ENOTCONN) { Ok(()) } else { Err(e) }
    }
    /// Closes with RST instead of FIN on drop (`resetAndDestroy`).
    pub fn set_reset_on_close(&self) {
        if let Self::Tcp(s) = self {
            let linger = libc::linger { l_onoff: 1, l_linger: 0 };
            unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, (&raw const linger).cast(), size_of::<libc::linger>() as libc::socklen_t) };
        }
    }
    /// Whether data, the peer's end or an error is waiting to be read (`handle.hasPendingRead()`).
    pub fn has_pending_read(&self) -> bool {
        let mut at = libc::pollfd { fd: self.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&raw mut at, 1, 0) > 0 }
    }
    /// Resolves when a read would not block.
    pub async fn readable(&self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.readable().await,
            Self::Unix(s) => s.readable().await,
        }
    }
    /// Resolves when a write would not block.
    pub async fn writable(&self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.writable().await,
            Self::Unix(s) => s.writable().await,
        }
    }
    /// [`readable`](Self::readable) for a hand-written future; one waiter at a time.
    pub fn poll_readable(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            Self::Tcp(s) => s.poll_read_ready(cx),
            Self::Unix(s) => s.poll_read_ready(cx),
        }
    }
    /// [`writable`](Self::writable) for a hand-written future; one waiter at a time.
    pub fn poll_writable(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            Self::Tcp(s) => s.poll_write_ready(cx),
            Self::Unix(s) => s.poll_write_ready(cx),
        }
    }
    /// Reads now or fails with `WouldBlock`; 0 is the end.
    pub fn try_read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.try_read(buffer),
            Self::Unix(s) => s.try_read(buffer),
        }
    }
    /// Writes what fits now or fails with `WouldBlock`.
    pub fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        self.try_write_vectored(&[io::IoSlice::new(data)])
    }
    /// [`Self::try_write`] of several pieces at once.
    pub fn try_write_vectored(&self, data: &[io::IoSlice<'_>]) -> io::Result<usize> {
        // Straight to the kernel: tokio's cached readiness starts out empty on a new socket.
        let send = || {
            let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
            message.msg_iov = data.as_ptr().cast_mut().cast();
            message.msg_iovlen = data.len().min(1024) as _;
            let n = unsafe { libc::sendmsg(self.as_raw_fd(), &raw const message, SEND_FLAGS) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        };
        loop {
            match send() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // Clears the cached readiness, so `writable()` really waits.
                    return match self {
                        Self::Tcp(s) => s.try_io(Interest::WRITABLE, send),
                        Self::Unix(s) => s.try_io(Interest::WRITABLE, send),
                    };
                }
                r => return r,
            }
        }
    }
}
#[cfg(target_os = "linux")]
const SEND_FLAGS: i32 = libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: i32 = libc::MSG_DONTWAIT;

impl AsRawFd for Stream {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Tcp(s) => s.as_raw_fd(),
            Self::Unix(s) => s.as_raw_fd(),
        }
    }
}
impl AsFd for Stream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(s) => s.as_fd(),
            Self::Unix(s) => s.as_fd(),
        }
    }
}
impl From<TcpStream> for Stream {
    fn from(s: TcpStream) -> Self {
        Self::Tcp(s)
    }
}
impl From<UnixStream> for Stream {
    fn from(s: UnixStream) -> Self {
        Self::Unix(s)
    }
}
impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Self::Unix(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}
impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Self::Unix(s) => Pin::new(s).poll_write(cx, buf),
        }
    }
    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            Self::Unix(s) => Pin::new(s).poll_write_vectored(cx, bufs),
        }
    }
    fn is_write_vectored(&self) -> bool {
        true
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.shutdown_write())
    }
}

fn invalid_ip(address: &str) -> Error {
    coded("TypeError", "ERR_INVALID_IP_ADDRESS", format!("Invalid IP address: {address}"))
}
fn timed_out(address: &str, port: u16) -> Error {
    exception_with_host_port(libc::ETIMEDOUT, "connect", address, Some(port))
}
/// `new NodeAggregateError(errors)`: no message, the first error's code.
fn aggregate(errors: &[Error]) -> Error {
    let list: Vec<serde_json::Value> = errors
        .iter()
        .map(|e| {
            let mut o = serde_json::Map::new();
            o.insert("message".into(), e.message().into());
            o.insert("code".into(), e.code().into());
            o.extend(e.props().clone());
            serde_json::Value::Object(o)
        })
        .collect();
    let e = Error::named("AggregateError", "").with_prop("errors", list);
    match errors.first().and_then(Error::code) {
        Some(c) => e.with_code(c),
        None => e,
    }
}
/// Valid addresses, each once, the families taking turns from the first one's.
fn alternate(found: &[LookupAddress]) -> Vec<LookupAddress> {
    let mut lists: [Vec<&LookupAddress>; 2] = [vec![], vec![]];
    let mut first = None;
    for a in found.iter().filter(|a| is_ip(&a.address) != 0 && matches!(a.family, 4 | 6)) {
        let list = &mut lists[(*first.get_or_insert(a.family) != a.family) as usize];
        if !list.iter().any(|x| x.address == a.address) {
            list.push(a);
        }
    }
    (0..lists[0].len().max(lists[1].len())).flat_map(|i| [lists[0].get(i), lists[1].get(i)]).flatten().map(|a| (*a).clone()).collect()
}
/// An address with its `%zone`, as an interface name or index.
fn socket_addr(address: &str, port: u16) -> Option<SocketAddr> {
    let (ip, zone) = address.split_once('%').unwrap_or((address, ""));
    match ip.parse::<IpAddr>().ok()? {
        IpAddr::V4(a) => Some(SocketAddr::from((a, port))),
        IpAddr::V6(a) => {
            let index = zone.parse().ok().or_else(|| {
                let name = std::ffi::CString::new(zone).ok()?;
                Some(unsafe { libc::if_nametoindex(name.as_ptr()) })
            });
            Some(std::net::SocketAddrV6::new(a, port, 0, index.unwrap_or(0)).into())
        }
    }
}
fn errno(e: &io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EINVAL)
}

async fn connect_tcp(address: &str, target: &Target) -> Result<Stream> {
    let port = Some(target.port);
    let to = socket_addr(address, target.port).ok_or_else(|| invalid_ip(address))?;
    let fail = |e: io::Error| exception_with_host_port(errno(&e), "connect", address, port);
    let socket = if to.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }.map_err(fail)?;
    if target.local_address.is_some() || target.local_port != 0 {
        let local = target.local_address.as_deref().unwrap_or(if to.is_ipv4() { "0.0.0.0" } else { "::" });
        let from = socket_addr(local, target.local_port).ok_or_else(|| invalid_ip(local))?;
        let _ = socket.set_reuseaddr(true);
        socket.bind(from).map_err(|e| exception_with_host_port(errno(&e), "bind", local, Some(target.local_port)))?;
    }
    socket.connect(to).await.map(Stream::Tcp).map_err(fail)
}

/// The longest path `sun_path` holds, without its NUL.
const MAX_PATH: usize = size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path) - 1;

fn check_unix_path(path: &str) -> io::Result<()> {
    let ok = path.len() <= MAX_PATH && !path.is_empty() && !path.as_bytes()[1..].contains(&0) && (cfg!(target_os = "linux") || !path.starts_with('\0'));
    if ok { Ok(()) } else { Err(io::Error::from_raw_os_error(libc::EINVAL)) }
}

async fn connect_unix(path: &str) -> Result<Stream> {
    let fail = |e: io::Error| exception_with_host_port(errno(&e), "connect", path, None);
    check_unix_path(path).map_err(|e| {
        let e = fail(e);
        // Node fails here before there is a request, and says so.
        let message = format!("{} - Local (undefined:undefined)", e.message());
        e.with_message(message)
    })?;
    // Never waits: a full backlog is `EAGAIN` at once, as in Node.
    UnixSocket::new_stream().map_err(fail)?.connect(path).await.map(Stream::Unix).map_err(fail)
}

/// A bound, listening socket: the low level of [`Server`](super::Server).
#[derive(Debug)]
pub enum Listener {
    Tcp(TcpListener),
    /// With the path to remove when it closes (none for an abstract name).
    Unix(UnixListener, Option<String>),
}

/// Where to listen.
#[derive(Clone, Debug, Default)]
pub struct Bind {
    /// A unix socket; it wins over `host` and `port`.
    pub path: Option<String>,
    /// An IP address; `None` is every address, IPv6 and IPv4.
    pub address: Option<String>,
    pub port: u16,
    /// 511 when `None`.
    pub backlog: Option<u32>,
    pub ipv6_only: bool,
}

impl Listener {
    /// Binds and listens, synchronously: a `umask` set around this call decides a unix socket's mode from its first
    /// instant. Fails with `listen EADDRINUSE: address already in use 127.0.0.1:80`.
    pub fn bind(at: &Bind) -> Result<Listener> {
        let backlog = at.backlog.unwrap_or(511);
        if let Some(path) = &at.path {
            let fail = |e: io::Error| {
                // libuv reports a missing directory as Windows would.
                let errno = if errno(&e) == libc::ENOENT { libc::EACCES } else { errno(&e) };
                uv_exception_with_host_port(errno, "listen", path, None).with_prop("port", -1)
            };
            check_unix_path(path).map_err(fail)?;
            let socket = UnixSocket::new_stream().map_err(fail)?;
            socket.bind(path).map_err(fail)?;
            let listener = socket.listen(backlog).map_err(fail)?;
            return Ok(Listener::Unix(listener, (!path.starts_with('\0')).then(|| path.clone())));
        }
        match &at.address {
            Some(a) => bind_tcp(a, at, backlog),
            // Every address: IPv6 when there is one, else IPv4.
            None => bind_tcp("::", at, backlog).or_else(|_| bind_tcp("0.0.0.0", at, backlog)),
        }
    }
    /// `server.address()`.
    pub fn address(&self) -> Option<super::Address> {
        match self {
            Self::Tcp(l) => l.local_addr().ok().map(|a| super::Address::Tcp(a.into())),
            Self::Unix(_, path) => path.clone().map(super::Address::Path),
        }
    }
    /// The next connection; `accept EMFILE` and the like otherwise.
    pub async fn accept(&self) -> Result<Stream> {
        std::future::poll_fn(|cx| self.poll_accept(cx)).await
    }
    /// [`accept`](Self::accept) for a hand-written future.
    pub fn poll_accept(&self, cx: &mut Context<'_>) -> Poll<Result<Stream>> {
        match self {
            Self::Tcp(l) => l.poll_accept(cx).map_ok(|(s, _)| Stream::Tcp(s)),
            Self::Unix(l, _) => l.poll_accept(cx).map_ok(|(s, _)| Stream::Unix(s)),
        }
        .map_err(|e| io_exception(&e, "accept"))
    }
}
/// Closing a unix server removes its socket file, as libuv does.
impl Drop for Listener {
    fn drop(&mut self) {
        if let Self::Unix(_, Some(path)) = self {
            let _ = std::fs::remove_file(path);
        }
    }
}
fn bind_tcp(address: &str, at: &Bind, backlog: u32) -> Result<Listener> {
    let fail = |e: io::Error| uv_exception_with_host_port(errno(&e), "listen", address, Some(at.port));
    let to = socket_addr(address, at.port).ok_or_else(|| invalid_ip(address))?;
    let socket = if to.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }.map_err(fail)?;
    socket.set_reuseaddr(true).map_err(fail)?;
    if to.is_ipv6() {
        // Never the system default: `::` also takes IPv4 unless asked not to.
        let only = at.ipv6_only as i32;
        unsafe { libc::setsockopt(socket.as_raw_fd(), libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, (&raw const only).cast(), size_of::<i32>() as libc::socklen_t) };
    }
    socket.bind(to).map_err(fail)?;
    socket.listen(backlog).map(Listener::Tcp).map_err(fail)
}
