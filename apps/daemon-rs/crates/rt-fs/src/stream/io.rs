//! Bridges between these streams and tokio's `AsyncRead`/`AsyncWrite`: sockets, pipes, TLS, hyper.
use super::from::Source;
use super::{Bytes, Callback, Duplex, DuplexOptions, IntoChunk, Readable, ReadableIterator, ReadableOptions, Writable, WritableOptions};
use bytes::{Buf, BytesMut};
use futures::Stream;
use rt_core::error::errno_code;
use rt_core::{Error, Result, spawn};
use std::cell::{Cell, RefCell};
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::Notify;

/// Bytes read from the system at a time, as libuv does.
const READ_SIZE: usize = 64 * 1024;

/// The error of a socket or pipe operation, as Node words it: `read ECONNRESET`.
pub fn io_error(e: io::Error, syscall: &str) -> Error {
    if let Some(Wrapped(inner)) = e.get_ref().and_then(|i| i.downcast_ref::<Wrapped>()) {
        return inner.clone();
    }
    match e.raw_os_error().and_then(|n| Some((n, errno_code(n)?))) {
        Some((errno, code)) => Error::new(format!("{syscall} {code}")).with_prop("errno", -errno).with_code(code).with_prop("syscall", syscall),
        None => e.into(),
    }
}

impl std::error::Error for Wrapped {}
/// Carries a JS error through `io::Error`, so that it comes out of the other side unchanged.
#[derive(Debug)]
struct Wrapped(Error);
impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.message().fmt(f)
    }
}
fn to_io(e: Error) -> io::Error {
    io::Error::other(Wrapped(e))
}

struct Chunked<R> {
    reader: Pin<Box<R>>,
    buf: BytesMut,
}
impl<R: AsyncRead> Stream for Chunked<R> {
    type Item = Result<Bytes>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        this.buf.reserve(READ_SIZE);
        match tokio_util::io::poll_read_buf(this.reader.as_mut(), cx, &mut this.buf) {
            Poll::Pending => {
                // An idle pipe holds no buffer.
                if this.buf.is_empty() {
                    this.buf = BytesMut::new();
                }
                Poll::Pending
            }
            Poll::Ready(Ok(0)) => Poll::Ready(None),
            Poll::Ready(Ok(_)) => Poll::Ready(Some(Ok(this.buf.split().freeze()))),
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(io_error(e, "read")))),
        }
    }
}

/// The writer, while nothing is being written.
struct Sink<W> {
    writer: RefCell<Option<Pin<Box<W>>>>,
    busy: Cell<bool>,
    stop: Notify,
    on_idle: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl<W: AsyncWrite + 'static> Sink<W> {
    fn new(writer: W) -> Rc<Self> {
        Rc::new(Self { writer: RefCell::new(Some(Box::pin(writer))), busy: Cell::new(false), stop: Notify::new(), on_idle: RefCell::default() })
    }
    fn run(self: &Rc<Self>, chunks: Vec<Bytes>, shutdown: bool, done: Callback) {
        let Some(mut writer) = self.writer.borrow_mut().take() else { return done.ok() };
        self.busy.set(true);
        let this = self.clone();
        spawn(async move {
            let work = async {
                for mut chunk in chunks {
                    writer.write_all_buf(&mut chunk).await?;
                }
                writer.flush().await?;
                if shutdown { writer.shutdown().await } else { Ok(()) }
            };
            let result = tokio::select! {
                biased;
                () = this.stop.notified() => None,
                r = work => Some(r),
            };
            this.busy.set(false);
            let stopped = this.on_idle.borrow_mut().take();
            if let Some(f) = stopped {
                drop(writer);
                done.err(super::errors::destroyed("write"));
                return f();
            }
            *this.writer.borrow_mut() = Some(writer);
            match result {
                Some(Err(e)) if shutdown && e.kind() == io::ErrorKind::NotConnected => done.ok(),
                Some(Err(e)) => done.err(io_error(e, if shutdown { "shutdown" } else { "write" })),
                _ => done.ok(),
            }
        })
        .detach();
    }
    fn stop(&self, done: impl FnOnce() + 'static) {
        if self.busy.get() {
            *self.on_idle.borrow_mut() = Some(Box::new(done));
            self.stop.notify_one();
        } else {
            drop(self.writer.borrow_mut().take());
            done();
        }
    }
}

impl Readable {
    /// A stream over a file, pipe or socket: reads while there is room, and closes it when destroyed.
    pub fn from_async_read(reader: impl AsyncRead + 'static) -> Self {
        let source = Source::new(Chunked { reader: Box::pin(reader), buf: BytesMut::new() }, true);
        let stopped = source.clone();
        Self::new(
            ReadableOptions::new()
                .read(move |this, _| source.read(this))
                .destroy(move |_, error, done| stopped.stop(move || done.call(error))),
        )
    }
    /// The stream as a tokio `AsyncRead`. Dropping it early destroys the stream.
    pub fn async_reader(&self) -> AsyncReader {
        AsyncReader { chunks: self.iter(), rest: Bytes::new() }
    }
}
impl Writable {
    /// A stream over a file, pipe or socket: `end()` shuts it down, `destroy()` closes it at once.
    pub fn from_async_write(writer: impl AsyncWrite + 'static) -> Self {
        let sink = Sink::new(writer);
        let (a, b, c) = (sink.clone(), sink.clone(), sink.clone());
        Self::new(
            WritableOptions::new()
                .write(move |_, chunk, done| a.run(vec![chunk], false, done))
                .writev(move |_, chunks, done| b.run(chunks, false, done))
                .final_(move |_, done| c.run(Vec::new(), true, done))
                .destroy(move |_, error, done| sink.stop(move || done.call(error))),
        )
    }
}
impl Duplex {
    /// A stream over a connected socket (TCP, Unix, TLS). `allow_half_open`: keep writing after the peer ends.
    pub fn from_async_io(io: impl AsyncRead + AsyncWrite + 'static, allow_half_open: bool) -> Self {
        let (reader, writer) = tokio::io::split(io);
        let source = Source::new(Chunked { reader: Box::pin(reader), buf: BytesMut::new() }, true);
        let sink = Sink::new(writer);
        let (stop_read, a, b, c) = (source.clone(), sink.clone(), sink.clone(), sink.clone());
        let mut options = DuplexOptions::new()
            .read(move |this, _| source.read(this))
            .write(move |_, chunk, done| a.run(vec![chunk], false, done))
            .writev(move |_, chunks, done| b.run(chunks, false, done))
            .final_(move |_, done| c.run(Vec::new(), true, done))
            .destroy(move |_, error, done| {
                let sink = sink.clone();
                stop_read.stop(move || sink.stop(move || done.call(error)));
            });
        options.no_half_open = !allow_half_open;
        Duplex::new(options)
    }
    /// The stream as a tokio `AsyncRead + AsyncWrite`, for a TLS or HTTP library to run over it.
    pub fn async_io(&self) -> AsyncIo {
        AsyncIo { reader: self.async_reader(), stream: self.clone(), state: Rc::default(), ending: false }
    }
}

/// A `Readable` as an `AsyncRead`.
pub struct AsyncReader {
    chunks: ReadableIterator,
    rest: Bytes,
}
impl AsyncRead for AsyncReader {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while this.rest.is_empty() {
            match std::task::ready!(Pin::new(&mut this.chunks).poll_next(cx)) {
                None => return Poll::Ready(Ok(())),
                Some(Err(e)) => return Poll::Ready(Err(to_io(e))),
                Some(Ok(chunk)) => this.rest = chunk,
            }
        }
        let n = this.rest.len().min(out.remaining());
        out.put_slice(&this.rest[..n]);
        this.rest.advance(n);
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct Writes {
    pending: usize,
    ended: bool,
    error: Option<Error>,
    waker: Option<Waker>,
}
/// A `Duplex` as an `AsyncRead + AsyncWrite`. Dropping it before both ends are done destroys the stream.
pub struct AsyncIo {
    reader: AsyncReader,
    stream: Duplex,
    state: Rc<RefCell<Writes>>,
    ending: bool,
}
impl AsyncIo {
    fn settle(state: &Rc<RefCell<Writes>>, result: Result<()>, end: bool) {
        let waker = {
            let mut s = state.borrow_mut();
            if end {
                s.ended = true;
            } else {
                s.pending -= 1;
            }
            if let Err(e) = result {
                s.error.get_or_insert(e);
            }
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
    /// Waits until at most `room` writes are unfinished.
    fn poll_writes(&self, cx: &mut Context<'_>, done: impl Fn(&Writes) -> bool) -> Poll<io::Result<()>> {
        let mut s = self.state.borrow_mut();
        if let Some(e) = &s.error {
            return Poll::Ready(Err(to_io(e.clone())));
        }
        if done(&s) {
            return Poll::Ready(Ok(()));
        }
        s.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}
impl AsyncRead for AsyncIo {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.reader).poll_read(cx, out)
    }
}
impl AsyncWrite for AsyncIo {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        if self.stream.destroyed() {
            let why = self.stream.errored().unwrap_or_else(|| super::errors::destroyed("write"));
            return Poll::Ready(Err(to_io(why)));
        }
        let full = self.stream.writable_length() >= self.stream.writable_high_water_mark();
        std::task::ready!(self.poll_writes(cx, |s| !full || s.pending == 0))?;
        self.state.borrow_mut().pending += 1;
        let state = self.state.clone();
        self.stream.write_cb(data.into_chunk(), move |r| AsyncIo::settle(&state, r, false));
        Poll::Ready(Ok(data.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_writes(cx, |s| s.pending == 0)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !std::mem::replace(&mut self.ending, true) {
            let state = self.state.clone();
            self.stream.end_cb(move |r| AsyncIo::settle(&state, r, true));
        }
        self.poll_writes(cx, |s| s.ended)
    }
}
