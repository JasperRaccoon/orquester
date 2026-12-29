//! Streams over tokio's `AsyncRead` and `AsyncWrite`: files and pipes.
use super::from::Source;
use super::{Bytes, Callback, Readable, ReadableOptions, Writable, WritableOptions};
use bytes::BytesMut;
use futures::Stream;
use rt_core::error::errno_code;
use rt_core::{Error, Result, spawn};
use std::cell::{Cell, RefCell};
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::Notify;

/// Bytes read from the system at a time, as libuv does.
const READ_SIZE: usize = 64 * 1024;

/// The error of a socket or pipe operation, as Node words it: `read ECONNRESET`.
pub fn io_error(e: io::Error, syscall: &str) -> Error {
    match e.raw_os_error().and_then(|n| Some((n, errno_code(n)?))) {
        Some((errno, code)) => Error::new(format!("{syscall} {code}")).with_prop("errno", -errno).with_code(code).with_prop("syscall", syscall),
        None => e.into(),
    }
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
