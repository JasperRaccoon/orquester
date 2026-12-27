//! `fs.ReadStream` and `fs.WriteStream`.
use super::types::OpenFlags;
use super::{FileHandle, sync};
use crate::errors::{Context, node_system_error};
use crate::stream::core::Ev;
use crate::stream::{AnyStream, Callback, Readable, ReadableOptions, Stream, Writable, WritableOptions};
use bytes::Bytes;
use rt_core::events::Subscription;
use rt_core::runtime::blocking;
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::os::fd::RawFd;
use std::rc::Rc;

/// Options of `createReadStream`.
#[derive(Clone, Default)]
pub struct ReadStreamOptions {
    /// Default `"r"`.
    pub flags: Option<&'static str>,
    pub mode: Option<i64>,
    /// The first byte; without it, from where the file is.
    pub start: Option<i64>,
    /// The last byte, included.
    pub end: Option<i64>,
    /// Default 64 KiB.
    pub high_water_mark: Option<usize>,
    /// `encoding: "utf8"`.
    pub utf8: bool,
    /// Read this descriptor; the path is ignored.
    pub fd: Option<RawFd>,
    /// `autoClose: false`: leave the file open at the end.
    pub no_auto_close: bool,
    /// `emitClose: false`.
    pub no_emit_close: bool,
    pub signal: Option<AbortSignal>,
}
/// Options of `createWriteStream`.
#[derive(Clone, Default)]
pub struct WriteStreamOptions {
    /// Default `"w"`.
    pub flags: Option<&'static str>,
    /// The mode of a file it creates; default 0o666.
    pub mode: Option<i64>,
    /// The first byte to write; without it, where the file is.
    pub start: Option<i64>,
    pub high_water_mark: Option<usize>,
    /// fsync before closing.
    pub flush: bool,
    /// Write this descriptor; the path is ignored.
    pub fd: Option<RawFd>,
    /// `autoClose: false`: leave the file open at the end.
    pub no_auto_close: bool,
    /// `emitClose: false`.
    pub no_emit_close: bool,
    pub signal: Option<AbortSignal>,
}

struct State {
    path: String,
    fd: Cell<Option<RawFd>>,
    handle: Option<FileHandle>,
    pos: Cell<Option<i64>>,
    bytes: Cell<i64>,
    /// A read or write is with the kernel: the file must not close under it.
    busy: Cell<bool>,
    /// What it failed with, for a stream destroyed meanwhile.
    io_error: RefCell<Option<Error>>,
    flush: bool,
}
impl State {
    fn new(path: &str, fd: Option<RawFd>, handle: Option<&FileHandle>, start: Option<i64>, flush: bool) -> Rc<Self> {
        if let Some(h) = handle {
            h.add_ref();
        }
        Rc::new(Self {
            path: path.to_owned(),
            fd: Cell::new(handle.map(FileHandle::fd).or(fd)),
            handle: handle.cloned(),
            pos: Cell::new(start),
            bytes: Cell::new(0),
            busy: Cell::new(false),
            io_error: RefCell::default(),
            flush,
        })
    }
    fn construct(self: &Rc<Self>, stream: Stream, flags: &'static str, mode: i64, invalid: Option<Error>, done: Callback) {
        if let Some(e) = invalid {
            return done.err(e);
        }
        if self.fd.get().is_some() {
            return done.ok();
        }
        let state = self.clone();
        tokio::task::spawn_local(async move {
            let path = state.path.clone();
            match blocking(move || sync::open_with_mode(&path, OpenFlags::Text(flags), mode).map_err(Error::frameless)).await {
                Err(e) => done.err(e),
                Ok(fd) => {
                    state.fd.set(Some(fd));
                    done.ok();
                    stream.0.emit0(Ev::Open);
                    stream.0.emit0(Ev::Ready);
                }
            }
        });
    }
    /// Ends an operation: tells whether the stream still wants its result.
    fn over(&self, stream: &Stream, error: Option<&Error>) -> bool {
        self.busy.set(false);
        if !stream.destroyed() {
            return true;
        }
        *self.io_error.borrow_mut() = error.cloned();
        stream.0.emit0(Ev::IoDone);
        false
    }
    fn destroy(self: &Rc<Self>, stream: &Stream, error: Option<Error>, done: Callback) {
        if !self.busy.get() {
            return self.close(error, done);
        }
        let state = self.clone();
        let args = RefCell::new(Some((error, done)));
        stream.0.once(Ev::IoDone, move |_| {
            if let Some((error, done)) = args.take() {
                let io_error = state.io_error.take();
                state.close(error.or(io_error), done);
            }
        });
    }
    fn close(self: &Rc<Self>, error: Option<Error>, done: Callback) {
        // Node leaves descriptor 0 open, as it does a stream that never opened.
        let Some(fd) = self.fd.get().filter(|fd| *fd != 0) else { return done.call(error) };
        if !self.flush {
            return self.close_file(fd, error, done);
        }
        let state = self.clone();
        tokio::task::spawn_local(async move {
            let flushed = match &state.handle {
                Some(h) => h.sync().await,
                None => blocking(move || sync::fsync(fd).map_err(Error::frameless)).await,
            };
            state.close_file(fd, error.or(flushed.err()), done);
        });
    }
    fn close_file(&self, fd: RawFd, error: Option<Error>, done: Callback) {
        self.fd.set(None);
        let closing = self.handle.as_ref().map(|h| {
            h.unref();
            h.close()
        });
        tokio::task::spawn_local(async move {
            let closed = match closing {
                Some(closing) => closing.await,
                None => blocking(move || sync::close(fd).map_err(Error::frameless)).await,
            };
            done.call(closed.err().or(error));
        });
    }
}
/// A stream dropped before it closed (nobody read it, or `no_auto_close`) gives its hold on the handle back, or
/// `handle.close()` would wait for it for ever. In Node the handle's `close` listener keeps the stream, and destroys it.
impl Drop for State {
    fn drop(&mut self) {
        if let Some(h) = self.handle.as_ref().filter(|_| self.fd.get().is_some()) {
            h.unref();
        }
    }
}
macro_rules! file_stream {
    ($T:ident over $Base:ident) => {
        impl Deref for $T {
            type Target = $Base;
            fn deref(&self) -> &$Base {
                &self.stream
            }
        }
        impl AnyStream for $T {
            fn stream(&self) -> Stream {
                self.stream.stream()
            }
        }
        impl From<$T> for $Base {
            fn from(s: $T) -> $Base {
                s.stream
            }
        }
        impl std::fmt::Debug for $T {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($T), "({:?})"), self.state.path)
            }
        }
        impl $T {
            /// `stream.path`; empty over a descriptor.
            pub fn path(&self) -> &str {
                &self.state.path
            }
            /// `stream.fd`: `None` until it is open, and once it is closed.
            pub fn fd(&self) -> Option<RawFd> {
                self.state.fd.get()
            }
            /// `stream.pending`: the file is not open.
            pub fn pending(&self) -> bool {
                self.fd().is_none()
            }
            /// `on("open", (fd) => …)`.
            pub fn on_open(&self, f: impl Fn(RawFd) + 'static) -> Subscription {
                let state = self.state.clone();
                self.stream.stream().0.on(Ev::Open, move |_| f(state.fd.get().unwrap_or(-1)))
            }
            /// `on("ready", f)`: right after `open`.
            pub fn on_ready(&self, f: impl Fn() + 'static) -> Subscription {
                self.stream.stream().0.on(Ev::Ready, move |_| f())
            }
            /// A stream over a handle goes when the handle does.
            fn follow(self, handle: Option<&FileHandle>) -> Self {
                if let Some(h) = handle {
                    let weak = self.stream.downgrade();
                    h.on_close(move || {
                        if let Some(s) = weak.upgrade() {
                            $T::close_base(&s);
                        }
                    });
                }
                self
            }
        }
    };
}

/// `fs.ReadStream`: a `Readable`, with where it is in the file.
#[derive(Clone)]
pub struct ReadStream {
    stream: Readable,
    state: Rc<State>,
}
file_stream!(ReadStream over Readable);
/// `createReadStream(path, options)`: failing to open the file is an `error` event, as is `start` after `end`.
pub fn create_read_stream(path: &str, options: ReadStreamOptions) -> ReadStream {
    ReadStream::new(path, None, options)
}
impl ReadStream {
    pub(crate) fn on_handle(handle: &FileHandle, options: ReadStreamOptions) -> Self {
        Self::new("", Some(handle), options)
    }
    fn new(path: &str, handle: Option<&FileHandle>, o: ReadStreamOptions) -> Self {
        let state = State::new(path, o.fd, handle, o.start, false);
        let end = o.end.unwrap_or(i64::MAX);
        let invalid = o.start.filter(|start| *start > end).map(|start| {
            let text = format!("The value of \"start\" is out of range. It must be <= \"end\" (here: {end}). Received {start}");
            Error::node("RangeError", "ERR_OUT_OF_RANGE", text)
        });
        let (flags, mode) = (o.flags.unwrap_or("r"), o.mode.unwrap_or(0o666));
        let (s, s2, s3) = (state.clone(), state.clone(), state.clone());
        let mut options = ReadableOptions::new()
            .high_water_mark(o.high_water_mark.unwrap_or(64 * 1024))
            .construct(move |this, done| s.construct(this.stream(), flags, mode, invalid.clone(), done))
            .destroy(move |this, error, done| s2.destroy(&this.stream(), error, done))
            .read(move |this, n| Self::read(&s3, this, n, end));
        options.utf8 = o.utf8;
        options.no_auto_destroy = o.no_auto_close;
        options.no_emit_close = o.no_emit_close;
        options.signal = o.signal;
        Self { stream: Readable::new(options), state }.follow(handle)
    }
    fn read(state: &Rc<State>, this: &Readable, n: usize, end: i64) {
        let left = (end - state.pos.get().unwrap_or(state.bytes.get())).saturating_add(1);
        if left <= 0 || n == 0 {
            return this.push_eof();
        }
        let n = usize::try_from(left).unwrap_or(n).min(n);
        state.busy.set(true);
        let (state, this) = (state.clone(), this.clone());
        tokio::task::spawn_local(async move {
            let (fd, pos) = (state.fd.get().unwrap_or(-1), state.pos.get());
            let got = match &state.handle {
                Some(h) => h.read_up_to(n, pos).await,
                None => {
                    blocking(move || {
                        let mut buffer = vec![0; n];
                        let n = sync::read(fd, &mut buffer, pos).map_err(Error::frameless)?;
                        buffer.truncate(n);
                        Ok(buffer)
                    })
                    .await
                }
            };
            if !state.over(&this.stream(), got.as_ref().err()) {
                return;
            }
            match got {
                Err(e) => this.stream().0.error_or_destroy(e, false),
                Ok(chunk) if chunk.is_empty() => this.push_eof(),
                Ok(mut chunk) => {
                    let read = chunk.len() as i64;
                    state.pos.set(state.pos.get().map(|p| p + read));
                    state.bytes.set(state.bytes.get() + read);
                    chunk.shrink_to_fit();
                    this.push(chunk);
                }
            }
        });
    }
    /// `stream.bytesRead`.
    pub fn bytes_read(&self) -> i64 {
        self.state.bytes.get()
    }
    /// `stream.close()`: the same as `destroy()`.
    pub fn close(&self) {
        Self::close_base(&self.stream);
    }
    fn close_base(stream: &Readable) {
        stream.destroy();
    }
}

/// `fs.WriteStream`: a `Writable`, with where it is in the file.
#[derive(Clone)]
pub struct WriteStream {
    stream: Writable,
    state: Rc<State>,
}
file_stream!(WriteStream over Writable);
/// `createWriteStream(path, options)`: failing to open the file is an `error` event.
pub fn create_write_stream(path: &str, options: WriteStreamOptions) -> WriteStream {
    WriteStream::new(path, None, options)
}
impl WriteStream {
    pub(crate) fn on_handle(handle: &FileHandle, options: WriteStreamOptions) -> Self {
        Self::new("", Some(handle), options)
    }
    fn new(path: &str, handle: Option<&FileHandle>, o: WriteStreamOptions) -> Self {
        let state = State::new(path, o.fd, handle, o.start, o.flush);
        let (flags, mode) = (o.flags.unwrap_or("w"), o.mode.unwrap_or(0o666));
        let [s, s2, s3, s4] = [(); 4].map(|()| state.clone());
        let mut options = WritableOptions::new()
            .construct(move |this, done| s.construct(this.stream(), flags, mode, None, done))
            .destroy(move |this, error, done| s2.destroy(&this.stream(), error, done))
            .write(move |this, chunk, done| Self::write(&s3, this, vec![chunk], "write", done))
            .writev(move |this, chunks, done| Self::write(&s4, this, chunks, "writev", done));
        options.high_water_mark = o.high_water_mark;
        options.no_auto_destroy = o.no_auto_close;
        options.no_emit_close = o.no_emit_close;
        options.signal = o.signal;
        Self { stream: Writable::new(options), state }.follow(handle)
    }
    fn write(state: &Rc<State>, this: &Writable, chunks: Vec<Bytes>, call: &'static str, done: Callback) {
        state.busy.set(true);
        let size: usize = chunks.iter().map(Bytes::len).sum();
        let mut pos = state.pos.get();
        state.pos.set(pos.map(|p| p + size as i64));
        let (state, this) = (state.clone(), this.stream());
        tokio::task::spawn_local(async move {
            let mut data = if let [one] = &chunks[..] { one.clone() } else { chunks.concat().into() };
            let mut idle = 0;
            let result = loop {
                let (fd, rest) = (state.fd.get().unwrap_or(-1), data.clone());
                let written = match &state.handle {
                    Some(h) => h.write(rest, pos).await,
                    None => blocking(move || sync::write(fd, rest, pos).map_err(Error::frameless)).await,
                };
                let n = match written {
                    // Nothing can be written now: try again.
                    Err(e) if e.code() == Some("EAGAIN") => 0,
                    Err(e) => break Err(e),
                    Ok(_) if this.destroyed() => break Err(crate::stream::errors::destroyed(call)),
                    Ok(n) => n,
                };
                state.bytes.set(state.bytes.get() + n as i64);
                pos = pos.map(|p| p + n as i64);
                data = data.slice(n..);
                idle = if n > 0 { 0 } else { idle + 1 };
                if data.is_empty() {
                    break Ok(());
                }
                if idle > 5 {
                    break Err(stuck(call));
                }
            };
            state.busy.set(false);
            let error = result.err();
            let gone = this.destroyed();
            done.call(error.clone());
            if gone {
                state.over(&this, error.as_ref());
            }
        });
    }
    /// `stream.bytesWritten`.
    pub fn bytes_written(&self) -> i64 {
        self.state.bytes.get()
    }
    /// `stream.close()`: ends the stream, and closes the file once everything is written.
    pub fn close(&self) {
        Self::close_base(&self.stream);
    }
    fn close_base(stream: &Writable) {
        if !stream.auto_destroy() {
            let s = stream.clone();
            stream.on_finish(move || s.destroy());
        }
        stream.end();
    }
}
/// `ERR_SYSTEM_ERROR` made from a string, which has nothing to say.
fn stuck(call: &str) -> Error {
    let context = Context { errno: -libc::EAGAIN, message: None, syscall: call, path: None, dest: None };
    node_system_error("ERR_SYSTEM_ERROR", "A system error occurred", context)
}
