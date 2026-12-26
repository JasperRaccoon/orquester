//! `net.Socket`: a `Duplex` over a TCP or unix-socket connection.
use super::AddressInfo;
use super::raw::{Stream, Target};
use crate::dns::LookupFunction;
use crate::errors::{coded, io_exception};
use rt_core::abort::AbortSignal;
use rt_core::events::{Emitter, Subscription};
use rt_core::promise::{Deferred, Promise, after_microtasks};
use rt_core::time::{Timer, set_timeout};
use rt_core::{Error, Result, next_tick};
use rt_fs::stream::{AnyStream, Bytes, Callback, Duplex, DuplexOptions, IntoChunk};
use std::collections::VecDeque;
use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::io;
use std::ops::Deref;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::rc::{Rc, Weak};
use std::task::Poll;

/// `net.connect` options. `path` is a unix socket and wins over `host`/`port`.
/// `"/run/x.sock".into()` and `(port, "127.0.0.1").into()` make one.
#[derive(Clone, Default)]
pub struct ConnectOptions {
    pub path: Option<String>,
    pub port: u16,
    /// `localhost` when `None`.
    pub host: Option<String>,
    /// 4, 6, or 0 for both.
    pub family: u8,
    pub local_address: Option<String>,
    pub local_port: u16,
    /// Resolves `host` instead of `dns.lookup`: how a caller pins vetted addresses.
    pub lookup: Option<LookupFunction>,
    /// Keep the write side open once the peer ended; off by default, as in Node.
    pub allow_half_open: bool,
    pub no_delay: bool,
    pub keep_alive: bool,
    /// Milliseconds.
    pub keep_alive_initial_delay: i64,
    /// `setTimeout(ms)` from the start.
    pub timeout: Option<i64>,
    /// `None` is Node's default, on.
    pub auto_select_family: Option<bool>,
    /// Milliseconds; 250 by default.
    pub auto_select_family_attempt_timeout: Option<i64>,
    pub high_water_mark: Option<usize>,
    /// An abort destroys the socket with an `AbortError`.
    pub signal: Option<AbortSignal>,
}
impl From<&str> for ConnectOptions {
    fn from(path: &str) -> Self {
        Self { path: Some(path.into()), ..Default::default() }
    }
}
impl From<&String> for ConnectOptions {
    fn from(path: &String) -> Self {
        path.as_str().into()
    }
}
impl From<String> for ConnectOptions {
    fn from(path: String) -> Self {
        Self { path: Some(path), ..Default::default() }
    }
}
impl From<(u16, &str)> for ConnectOptions {
    fn from((port, host): (u16, &str)) -> Self {
        Self { port, host: Some(host.into()), ..Default::default() }
    }
}
impl From<&ConnectOptions> for Target {
    fn from(o: &ConnectOptions) -> Self {
        Target {
            path: o.path.clone(),
            host: o.host.clone().unwrap_or_default(),
            port: o.port,
            family: o.family,
            local_address: o.local_address.clone(),
            local_port: o.local_port,
            lookup: o.lookup.clone(),
            auto_select_family: o.auto_select_family,
            auto_select_family_attempt_timeout: o.auto_select_family_attempt_timeout,
        }
    }
}

/// `new net.Socket({ handle, … })`: how an open connection becomes a [`Socket`].
#[derive(Clone, Default)]
pub struct SocketOptions {
    pub allow_half_open: bool,
    /// `readable: false`: a child's stdin.
    pub no_readable: bool,
    /// `writable: false`.
    pub no_writable: bool,
    /// `pauseOnCreate`: reads nothing until `resume()`.
    pub pause_on_create: bool,
    pub high_water_mark: Option<usize>,
    pub signal: Option<AbortSignal>,
}

#[derive(Default)]
struct Inner {
    stream: RefCell<Option<Rc<Stream>>>,
    connecting: Cell<bool>,
    reading: Cell<bool>,
    /// `_read` came while a chunk was being pushed: a full buffer then does not stop the reading.
    asked: Cell<bool>,
    ended: Cell<bool>,
    /// What waited for the connection.
    want_read: Cell<bool>,
    waiting: RefCell<Vec<Waiting>>,
    gone: RefCell<Option<Deferred<()>>>,
    connect: Emitter<()>,
    timeout: Emitter<()>,
    timeout_ms: Cell<i64>,
    active_at: Cell<f64>,
    timer: RefCell<Option<Timer>>,
    local: RefCell<Option<AddressInfo>>,
    peer: RefCell<Option<AddressInfo>>,
    bytes_read: Cell<u64>,
    bytes_written: Cell<u64>,
}
enum Waiting {
    Write(Vec<Bytes>, Callback),
    Final(Callback),
}

/// `net.Socket`. It derefs to its [`Duplex`] (and so to `Readable`): every stream method and event is there.
/// Errors read `connect ECONNREFUSED 127.0.0.1:80`, `read ECONNRESET`, `write EPIPE`.
#[derive(Clone)]
pub struct Socket {
    duplex: Duplex,
    inner: Rc<Inner>,
}
impl Deref for Socket {
    type Target = Duplex;
    fn deref(&self) -> &Duplex {
        &self.duplex
    }
}
impl AnyStream for Socket {
    fn stream(&self) -> rt_fs::stream::Stream {
        self.duplex.stream()
    }
}
impl From<Socket> for Duplex {
    fn from(s: Socket) -> Self {
        s.duplex
    }
}
impl From<Socket> for rt_fs::stream::Readable {
    fn from(s: Socket) -> Self {
        s.duplex.into()
    }
}
impl From<Socket> for rt_fs::stream::Writable {
    fn from(s: Socket) -> Self {
        s.duplex.into()
    }
}
impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Socket")
    }
}

/// `net.connect(options)` / `net.createConnection(options)`: the socket at once, still connecting.
/// `connect` or `error` follows, never before the caller's current synchronous work ends.
pub fn connect(options: impl Into<ConnectOptions>) -> Socket {
    let options = options.into();
    let socket = Socket::build(None, SocketOptions { allow_half_open: options.allow_half_open, high_water_mark: options.high_water_mark, signal: options.signal.clone(), ..Default::default() });
    socket.inner.connecting.set(true);
    if let Some(ms) = options.timeout {
        socket.set_timeout(ms);
    }
    let gone = socket.gone();
    let this = socket.clone();
    tokio::task::spawn_local(async move {
        let target = Target::from(&options);
        let done = tokio::select! {
            biased;
            _ = gone => return,
            done = Stream::connect(&target) => done,
        };
        match done {
            Ok(stream) => {
                if options.no_delay {
                    stream.set_no_delay(true);
                }
                if options.keep_alive {
                    stream.set_keep_alive(true, options.keep_alive_initial_delay);
                }
                this.opened(stream);
            }
            Err(e) => {
                this.inner.connecting.set(false);
                this.duplex.destroy_with(e);
            }
        }
    });
    socket
}
/// `net.createConnection`, the same as [`connect`].
pub fn create_connection(options: impl Into<ConnectOptions>) -> Socket {
    connect(options)
}
/// Connects and waits: `Ok` at `connect`, `Err` with the `error` that came instead.
pub async fn connected(options: impl Into<ConnectOptions>) -> Result<Socket> {
    let socket = connect(options);
    let d = Deferred::new();
    let (ok, err, gone) = (d.clone(), d.clone(), d.clone());
    let subs = [
        socket.once_connect(move || {
            ok.resolve(Ok(()));
        }),
        socket.once_error(move |e| {
            err.resolve(Err(e.clone()));
        }),
        socket.once_close(move || {
            gone.resolve(Err(closed()));
        }),
    ];
    let done = d.promise().await;
    subs.iter().for_each(Subscription::off);
    done.map(|()| socket)
}

fn closed() -> Error {
    coded("Error", "ERR_SOCKET_CLOSED", "Socket is closed")
}

impl Socket {
    /// A socket over an open connection. It starts reading into its buffer at once, as Node's do.
    pub fn from_stream(stream: impl Into<Stream>, options: SocketOptions) -> Socket {
        Self::build(Some(stream.into()), options)
    }
    /// `new net.Socket({ fd })`: a connected stream socket this process was started with, as [`Stdio::Pipe`](crate::process::Stdio)
    /// gives a child. It owns `fd` from here on. `EBADF` when nothing is open there.
    pub fn from_fd(fd: RawFd, options: SocketOptions) -> Result<Socket> {
        // SAFETY: only reads the descriptor's flags; it fails with EBADF when `fd` is not open.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
            return Err(io_exception(&io::Error::last_os_error(), "open"));
        }
        // SAFETY: `fd` is open, and the caller hands it over.
        let stream = std::os::unix::net::UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let stream = stream.set_nonblocking(true).and_then(|()| tokio::net::UnixStream::from_std(stream));
        Ok(Self::from_stream(stream.map_err(|error| io_exception(&error, "open"))?, options))
    }
    fn build(stream: Option<Stream>, options: SocketOptions) -> Socket {
        let inner = Rc::new(Inner::default());
        *inner.gone.borrow_mut() = Some(Deferred::new());
        let (r, w, v, f, d) = (inner.clone(), inner.clone(), inner.clone(), inner.clone(), inner.clone());
        let mut o = DuplexOptions::new()
            .read(move |this, _| r.read(this))
            .write(move |_, chunk, cb| w.write(vec![chunk], cb))
            .writev(move |_, chunks, cb| v.write(chunks, cb))
            .final_(move |_, cb| f.finish(cb))
            .destroy(move |_, error, cb| d.destroy(error, cb));
        o.no_half_open = !options.allow_half_open;
        o.no_readable = options.no_readable;
        o.no_writable = options.no_writable;
        o.high_water_mark = options.high_water_mark;
        o.signal = options.signal;
        let socket = Socket { duplex: Duplex::new(o), inner };
        socket.duplex.close_with_handle();
        if let Some(stream) = stream {
            socket.inner.adopt(stream);
            if options.pause_on_create {
                socket.duplex.pause();
            } else if !options.no_readable {
                socket.duplex.read_n(0);
            }
        }
        socket
    }
    fn gone(&self) -> Promise<()> {
        self.inner.gone()
    }
    fn opened(&self, stream: Stream) {
        let inner = &self.inner;
        if self.duplex.destroyed() {
            return;
        }
        inner.connecting.set(false);
        inner.adopt(stream);
        inner.connect.emit(&());
        if inner.want_read.replace(false) {
            inner.read(&self.duplex);
        } else if !self.duplex.is_paused() {
            self.duplex.read_n(0);
        }
        for w in std::mem::take(&mut *inner.waiting.borrow_mut()) {
            match w {
                Waiting::Write(chunk, cb) => inner.write(chunk, cb),
                Waiting::Final(cb) => inner.finish(cb),
            }
        }
    }

    /// `on("connect", f)`. An accepted socket is connected already and never emits it.
    pub fn on_connect(&self, f: impl Fn() + 'static) -> Subscription {
        self.inner.connect.on(move |_| f())
    }
    /// `once("connect", f)`.
    pub fn once_connect(&self, f: impl Fn() + 'static) -> Subscription {
        self.inner.connect.once(move |_| f())
    }
    /// `on("timeout", f)`: nothing was read or written for `set_timeout`'s time. The socket stays open.
    pub fn on_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.inner.timeout.on(move |_| f())
    }
    /// `once("timeout", f)`.
    pub fn once_timeout(&self, f: impl Fn() + 'static) -> Subscription {
        self.inner.timeout.once(move |_| f())
    }
    /// `setTimeout(ms)`: 0 turns it off.
    pub fn set_timeout(&self, ms: i64) {
        self.inner.timeout_ms.set(ms.max(0));
        if let Some(t) = self.inner.timer.borrow_mut().take() {
            t.clear();
        }
        if ms > 0 && !self.duplex.destroyed() {
            self.inner.touch();
            arm(&self.inner, ms);
        }
    }
    /// `write(chunk)`. Once the peer's end has ended a socket that is not half-open it fails with `EPIPE`.
    pub fn write(&self, chunk: impl IntoChunk) -> bool {
        if self.ended_by_peer() { self.write_after_fin(None) } else { self.duplex.write(chunk) }
    }
    /// `write(chunk, callback)`.
    pub fn write_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> bool {
        if self.ended_by_peer() { self.write_after_fin(Some(Box::new(f))) } else { self.duplex.write_cb(chunk, f) }
    }
    fn ended_by_peer(&self) -> bool {
        !self.duplex.allow_half_open() && self.duplex.readable_ended() && self.duplex.writable_ended()
    }
    fn write_after_fin(&self, f: Option<Box<dyn FnOnce(Result<()>)>>) -> bool {
        let e = coded("Error", "EPIPE", "This socket has been ended by the other party");
        if let Some(f) = f {
            let e = e.clone();
            next_tick(move || f(Err(e)));
        }
        self.duplex.destroy_with(e);
        false
    }
    /// The socket as a plain `Duplex`.
    pub fn as_duplex(&self) -> &Duplex {
        &self.duplex
    }
    /// `setNoDelay(on)`.
    pub fn set_no_delay(&self, on: bool) {
        if let Some(s) = &*self.inner.stream.borrow() {
            s.set_no_delay(on);
        }
    }
    /// `setKeepAlive(on, initialDelayMs)`.
    pub fn set_keep_alive(&self, on: bool, initial_delay_ms: i64) {
        if let Some(s) = &*self.inner.stream.borrow() {
            s.set_keep_alive(on, initial_delay_ms);
        }
    }
    /// `destroySoon()`: destroys it once everything written was flushed.
    pub fn destroy_soon(&self) {
        if self.duplex.writable() {
            self.duplex.end();
        }
        if self.duplex.writable_finished() {
            self.duplex.destroy();
        } else {
            let d = self.duplex.downgrade();
            self.duplex.once_finish(move || {
                if let Some(d) = d.upgrade() {
                    d.destroy();
                }
            });
        }
    }
    /// `resetAndDestroy()`: closes a TCP connection with RST.
    pub fn reset_and_destroy(&self) {
        let open = self.inner.stream.borrow().clone();
        match open {
            Some(s) => {
                s.set_reset_on_close();
                drop(s);
                self.duplex.destroy();
            }
            None => self.duplex.destroy_with(closed()),
        }
    }
    /// `socket._handle.hasPendingRead()`: something arrived that was not read yet.
    pub fn has_pending_read(&self) -> bool {
        self.inner.stream.borrow().as_ref().is_some_and(|s| s.has_pending_read())
    }
    /// `socket.connecting`.
    pub fn connecting(&self) -> bool {
        self.inner.connecting.get()
    }
    /// `readyState`: `opening`, `open`, `readOnly`, `writeOnly` or `closed`.
    pub fn ready_state(&self) -> &'static str {
        match (self.connecting(), self.duplex.readable(), self.duplex.writable()) {
            (true, _, _) => "opening",
            (_, true, true) => "open",
            (_, true, false) => "readOnly",
            (_, false, true) => "writeOnly",
            _ => "closed",
        }
    }
    /// `address()`: the local end; `None` for a unix socket or before `connect`.
    pub fn address(&self) -> Option<AddressInfo> {
        self.inner.local.borrow().clone()
    }
    /// `localAddress`.
    pub fn local_address(&self) -> Option<String> {
        self.address().map(|a| a.address)
    }
    /// `localPort`.
    pub fn local_port(&self) -> Option<u16> {
        self.address().map(|a| a.port)
    }
    /// `remoteAddress`, `remotePort` and `remoteFamily` together. Kept after the socket closes.
    pub fn remote(&self) -> Option<AddressInfo> {
        self.inner.peer.borrow().clone()
    }
    /// `remoteAddress`: `None` for a unix socket.
    pub fn remote_address(&self) -> Option<String> {
        self.remote().map(|a| a.address)
    }
    /// `remotePort`.
    pub fn remote_port(&self) -> Option<u16> {
        self.remote().map(|a| a.port)
    }
    /// `bytesRead`.
    pub fn bytes_read(&self) -> u64 {
        self.inner.bytes_read.get()
    }
    /// `bytesWritten`: handed to the kernel.
    pub fn bytes_written(&self) -> u64 {
        self.inner.bytes_written.get()
    }
    /// `ref()`: nothing to do here (the process exits explicitly).
    pub fn ref_(&self) {}
    /// `unref()`: nothing to do here (the process exits explicitly).
    pub fn unref(&self) {}
}

/// Checks at `ms` whether the socket was idle all that time, else looks again when it could be.
fn arm(inner: &Rc<Inner>, ms: i64) {
    let weak = Rc::downgrade(inner);
    let timer = set_timeout(ms, move || {
        let Some(inner) = weak.upgrade() else { return };
        let limit = inner.timeout_ms.get();
        let idle = clock() - inner.active_at.get();
        if limit <= 0 {
            return;
        }
        if idle + 0.5 < limit as f64 {
            arm(&inner, (limit as f64 - idle).ceil() as i64);
            return;
        }
        inner.timer.borrow_mut().take();
        inner.timeout.emit(&());
    });
    *inner.timer.borrow_mut() = Some(timer);
}
/// Milliseconds on the clock timers follow (tokio's, paused in tests).
fn clock() -> f64 {
    thread_local!(static START: tokio::time::Instant = tokio::time::Instant::now());
    START.with(|s| tokio::time::Instant::now().saturating_duration_since(*s).as_secs_f64() * 1000.0)
}

impl Inner {
    fn gone(&self) -> Promise<()> {
        self.gone.borrow().as_ref().map_or_else(|| Promise::resolved(()), Deferred::promise)
    }
    fn adopt(&self, stream: Stream) {
        *self.local.borrow_mut() = stream.local_address();
        *self.peer.borrow_mut() = stream.peer_address();
        *self.stream.borrow_mut() = Some(Rc::new(stream));
        self.touch();
    }
    fn weak(&self) -> Option<Weak<Stream>> {
        self.stream.borrow().as_ref().map(Rc::downgrade)
    }
    /// `_unrefTimer()`: something moved.
    fn touch(&self) {
        if self.timeout_ms.get() > 0 {
            self.active_at.set(clock());
        }
    }
    fn read(self: &Rc<Self>, this: &Duplex) {
        if self.connecting.get() {
            self.want_read.set(true);
            return;
        }
        let Some(stream) = self.weak() else { return };
        self.asked.set(true);
        if self.ended.get() || self.reading.replace(true) {
            return;
        }
        let (inner, this) = (self.clone(), this.clone());
        tokio::task::spawn_local(async move {
            inner.read_loop(&this, stream).await;
            inner.reading.set(false);
        });
    }
    async fn read_loop(self: &Rc<Self>, this: &Duplex, stream: Weak<Stream>) {
        thread_local!(static SCRATCH: RefCell<Vec<u8>> = RefCell::new(vec![0; 65536]));
        let gone = self.gone();
        let mut had_data = false;
        loop {
            // Only the socket owns the connection: a destroy closes it whatever is waiting on it.
            let ready = poll_fn(|cx| stream.upgrade().map_or(Poll::Ready(None), |s| s.poll_readable(cx).map(Some)));
            tokio::select! {
                biased;
                _ = gone.clone() => return,
                r = ready => if r.is_none() { return },
            }
            let got = match stream.upgrade() {
                Some(s) => SCRATCH.with_borrow_mut(|b| s.try_read(b).map(|n| Bytes::copy_from_slice(&b[..n]))),
                None => return,
            };
            match got {
                Ok(chunk) if chunk.is_empty() => {
                    // The end is read a turn after the last data, whose `setImmediate`s ran by then.
                    if had_data {
                        tokio::select! {
                            biased;
                            _ = gone.clone() => return,
                            () = after_microtasks(16) => {}
                        }
                    }
                    self.touch();
                    self.ended.set(true);
                    this.push_eof();
                    this.read_n(0);
                    return;
                }
                Ok(chunk) => {
                    self.touch();
                    self.bytes_read.set(self.bytes_read.get() + chunk.len() as u64);
                    self.asked.set(false);
                    had_data = true;
                    if !this.push(chunk) && !self.asked.get() {
                        return;
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
                Err(e) => {
                    this.destroy_with(io_exception(&e, "read"));
                    return;
                }
            }
        }
    }
    /// Sends what fits of the first pieces of `rest` and takes that off it.
    fn send(&self, stream: &Stream, rest: &mut VecDeque<Bytes>) -> io::Result<()> {
        let slices: Vec<_> = rest.iter().map(|c| io::IoSlice::new(c)).collect();
        let mut n = stream.try_write_vectored(&slices)?;
        self.bytes_written.set(self.bytes_written.get() + n as u64);
        while let Some(first) = rest.front_mut() {
            if n < first.len() {
                *first = first.slice(n..);
                break;
            }
            n -= first.len();
            rest.pop_front();
        }
        Ok(())
    }
    fn write(self: &Rc<Self>, chunks: Vec<Bytes>, cb: Callback) {
        if self.connecting.get() {
            self.waiting.borrow_mut().push(Waiting::Write(chunks, cb));
            return;
        }
        let Some(stream) = self.stream.borrow().clone() else {
            cb.err(closed());
            return;
        };
        self.touch();
        let mut rest: VecDeque<Bytes> = chunks.into_iter().filter(|c| !c.is_empty()).collect();
        while !rest.is_empty() {
            match self.send(&stream, &mut rest) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    cb.err(io_exception(&e, "write"));
                    return;
                }
            }
        }
        if rest.is_empty() {
            cb.ok();
            return;
        }
        let (inner, stream) = (self.clone(), Rc::downgrade(&stream));
        tokio::task::spawn_local(async move { cb.done(inner.write_rest(stream, rest).await) });
    }
    async fn write_rest(&self, stream: Weak<Stream>, mut rest: VecDeque<Bytes>) -> Result<()> {
        let gone = self.gone();
        while !rest.is_empty() {
            let ready = poll_fn(|cx| stream.upgrade().map_or(Poll::Ready(None), |s| s.poll_writable(cx).map(Some)));
            tokio::select! {
                biased;
                // Destroyed under the write: Node reports no error to its callback.
                _ = gone.clone() => return Ok(()),
                r = ready => if r.is_none() { return Ok(()) },
            }
            let Some(s) = stream.upgrade() else { return Ok(()) };
            match self.send(&s, &mut rest) {
                Ok(()) => self.touch(),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(io_exception(&e, "write")),
            }
        }
        Ok(())
    }
    fn finish(&self, cb: Callback) {
        if self.connecting.get() {
            self.waiting.borrow_mut().push(Waiting::Final(cb));
            return;
        }
        let stream = self.stream.borrow().clone();
        cb.done(stream.map_or(Ok(()), |s| s.shutdown_write().map_err(|e| io_exception(&e, "shutdown"))));
    }
    fn destroy(&self, error: Option<Error>, cb: Callback) {
        let waited = self.connecting.replace(false);
        if let Some(t) = self.timer.borrow_mut().take() {
            t.clear();
        }
        let stream = self.stream.borrow_mut().take();
        drop(stream);
        let gone = self.gone.borrow_mut().take();
        if let Some(g) = gone {
            g.resolve(());
        }
        for w in std::mem::take(&mut *self.waiting.borrow_mut()) {
            match w {
                Waiting::Write(_, cb) if waited => cb.err(coded("Error", "ERR_SOCKET_CLOSED_BEFORE_CONNECTION", "Socket closed before the connection was established")),
                Waiting::Write(_, cb) | Waiting::Final(cb) => cb.ok(),
            }
        }
        self.connect.remove_all();
        self.timeout.remove_all();
        cb.call(error);
    }
}
