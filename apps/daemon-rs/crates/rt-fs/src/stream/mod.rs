//! `node:stream`: byte streams with Node's own state machine, so events fire in Node's order and
//! back-pressure behaves the same.
//!
//! - Chunks are [`Bytes`]. After `set_encoding_utf8()` they are complete UTF-8 text (see [`text`]).
//! - A stream is a shared reference: `clone()` gives another handle to the same stream, and dropping
//!   every handle does not destroy it. Give a callback the `this` it receives rather than a clone.
//! - Every event has `on_x` and `once_x`; both return a `Subscription` whose `off()` removes the
//!   listener (dropping it does not). An `error` nobody listens to goes to `rt::tick::uncaught`.
//! - `for await (const chunk of stream)` is `let mut it = stream.iter(); while let Some(chunk) = it.next().await { let chunk = chunk?; … }`.
//! - `pipeline`, `finished` and `once` start at once, as in JS: hold the returned `Promise` and await it later if you like.
pub(crate) mod core;
pub(crate) mod errors;
mod from;
mod generator;
mod io;
mod iter;
mod pipeline;
#[cfg(test)]
mod stream_test;

use self::core::{Cb, Core, Ev, Methods, Payload, SideOptions};
pub use self::core::LegacyWritable;
pub use bytes::Bytes;
pub use from::FromOptions;
pub use generator::{Generator, Yielder, generator};
pub use io::{AsyncIo, AsyncReader, io_error};
pub use iter::ReadableIterator;
pub use pipeline::{FinishedOptions, PipelineOptions, finished, finished_cb, finished_with, pipeline, pipeline_with};
use rt_core::abort::{AbortSignal, node_abort_error};
use rt_core::events::Subscription;
use rt_core::{Deferred, Error, Promise, Result, next_tick};
use std::borrow::Cow;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::ops::Deref;
use std::rc::{Rc, Weak};

/// `chunk.toString()`: the chunk as text, invalid UTF-8 replaced.
pub fn text(chunk: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(chunk)
}
/// `getDefaultHighWaterMark(objectMode)`.
pub fn default_high_water_mark(object_mode: bool) -> usize {
    if object_mode { self::core::DEFAULT_OBJECT_HWM } else { self::core::DEFAULT_HWM }
}

/// Anything `write`, `push` and `end` take: bytes or text, owned or borrowed.
pub trait IntoChunk {
    fn into_chunk(self) -> Bytes;
    /// It was a string, not bytes.
    fn is_text(&self) -> bool {
        false
    }
}
macro_rules! chunk_from {
    ($($t:ty => |$x:ident| $e:expr, $text:literal;)*) => { $(impl IntoChunk for $t {
        fn into_chunk(self) -> Bytes { let $x = self; $e }
        fn is_text(&self) -> bool { $text }
    })* };
}
chunk_from! {
    Bytes => |x| x, false;
    &Bytes => |x| x.clone(), false;
    Vec<u8> => |x| x.into(), false;
    &Vec<u8> => |x| Bytes::copy_from_slice(x), false;
    &[u8] => |x| Bytes::copy_from_slice(x), false;
    &str => |x| Bytes::copy_from_slice(x.as_bytes()), true;
    String => |x| x.into(), true;
    &String => |x| Bytes::copy_from_slice(x.as_bytes()), true;
    Cow<'_, str> => |x| x.into_owned().into(), true;
}
impl<const N: usize> IntoChunk for &[u8; N] {
    fn into_chunk(self) -> Bytes {
        Bytes::copy_from_slice(self)
    }
}

/// The `callback` a method receives: call it exactly once when the work is done.
pub struct Callback(pub(crate) Cb);
impl Callback {
    /// Makes one: `f` receives the error, if any.
    pub fn new(f: impl FnOnce(Option<Error>) + 'static) -> Self {
        Self(Box::new(f))
    }
    /// `callback()`.
    pub fn ok(self) {
        (self.0)(None);
    }
    /// `callback(error)`.
    pub fn err(self, error: Error) {
        (self.0)(Some(error));
    }
    /// `callback(error)` where there may be none.
    pub fn call(self, error: Option<Error>) {
        (self.0)(error);
    }
    /// `promise.then(() => callback(), callback)`.
    pub fn done(self, result: Result<()>) {
        (self.0)(result.err());
    }
}
/// The `callback` of `transform` and `flush`.
pub struct TransformCallback(Box<dyn FnOnce(Result<Option<Bytes>>)>);
impl TransformCallback {
    /// `callback()`.
    pub fn ok(self) {
        (self.0)(Ok(None));
    }
    /// `callback(null, chunk)`.
    pub fn push(self, chunk: impl IntoChunk) {
        (self.0)(Ok(Some(chunk.into_chunk())));
    }
    /// `callback(error)`.
    pub fn err(self, error: Error) {
        (self.0)(Err(error));
    }
}

/// An event `once(stream, name)` can wait for. `data` has its own `once_data`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Close,
    Drain,
    End,
    Error,
    Finish,
    /// A file stream opened its file.
    Open,
    Pause,
    Readable,
    Ready,
    Resume,
}
impl Event {
    fn ev(self) -> Ev {
        match self {
            Event::Close => Ev::Close,
            Event::Drain => Ev::Drain,
            Event::End => Ev::End,
            Event::Error => Ev::Error,
            Event::Finish => Ev::Finish,
            Event::Open => Ev::Open,
            Event::Pause => Ev::Pause,
            Event::Readable => Ev::Readable,
            Event::Ready => Ev::Ready,
            Event::Resume => Ev::Resume,
        }
    }
}

/// Any stream, whatever its sides: what `pipe`, `pipeline` and `finished` take.
pub trait AnyStream {
    fn stream(&self) -> Stream;
}
/// A type-erased stream. It has the methods every stream has.
#[derive(Clone)]
pub struct Stream(pub(crate) Rc<Core>);
impl Stream {
    /// The readable side, if it has one.
    pub fn as_readable(&self) -> Option<Readable> {
        self.0.r.is_some().then(|| Readable(self.0.clone()))
    }
    /// The writable side, if it has one.
    pub fn as_writable(&self) -> Option<Writable> {
        self.0.w.is_some().then(|| Writable(self.0.clone()))
    }
}

/// A reference that does not keep the stream alive, for closures the stream itself owns.
pub struct WeakStream<T>(Weak<Core>, PhantomData<T>);
impl<T> Clone for WeakStream<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}
impl<T: From<Stream>> WeakStream<T> {
    pub fn upgrade(&self) -> Option<T> {
        self.0.upgrade().map(|c| T::from(Stream(c)))
    }
}

fn error_of<'a>(p: &'a Payload) -> Option<&'a Error> {
    if let Payload::Error(e) = p { Some(*e) } else { None }
}
fn once(core: &Rc<Core>, event: Event) -> Promise<Result<()>> {
    let d = Deferred::new();
    let subs: Rc<RefCell<Vec<Subscription>>> = Rc::default();
    let off = |subs: &Rc<RefCell<Vec<Subscription>>>| std::mem::take(&mut *subs.borrow_mut()).iter().for_each(Subscription::off);
    let (done, all) = (d.clone(), subs.clone());
    let main = core.once(event.ev(), move |_| {
        off(&all);
        done.resolve(Ok(()));
    });
    subs.borrow_mut().push(main);
    if event != Event::Error {
        let (done, all) = (d.clone(), subs.clone());
        let sub = core.once(Ev::Error, move |p| {
            off(&all);
            if let Some(e) = error_of(p) {
                done.resolve(Err(e.clone()));
            }
        });
        subs.borrow_mut().push(sub);
    }
    d.promise()
}

/// The methods and events every stream has.
macro_rules! common_methods {
    ($T:ident) => {
        impl $T {
            /// `stream.destroy()`: closes it without an error.
            pub fn destroy(&self) {
                self.core().destroy(None);
            }
            /// `stream.destroy(error)`: `error` is emitted, then `close`. Only the first destroy counts.
            pub fn destroy_with(&self, error: Error) {
                self.core().destroy(Some(error));
            }
            /// `stream.destroyed`.
            pub fn destroyed(&self) -> bool {
                self.core().destroyed()
            }
            /// `stream.closed`.
            pub fn closed(&self) -> bool {
                self.core().closed()
            }
            /// `stream.errored`.
            pub fn errored(&self) -> Option<Error> {
                self.core().errored()
            }
            /// `a === b`.
            pub fn ptr_eq(&self, other: &dyn AnyStream) -> bool {
                Rc::ptr_eq(self.core(), &other.stream().0)
            }
            /// `events.once(stream, event)`: rejects when `error` comes first. Listens from now on.
            pub fn once(&self, event: Event) -> Promise<Result<()>> {
                once(self.core(), event)
            }
            /// `stream.listenerCount("error")`.
            pub fn error_listener_count(&self) -> usize {
                self.core().listener_count(Ev::Error)
            }
            pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
                self.core().on(Ev::Close, move |_| f())
            }
            pub fn once_close(&self, f: impl Fn() + 'static) -> Subscription {
                self.core().once(Ev::Close, move |_| f())
            }
            pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
                self.core().on(Ev::Error, move |p| if let Some(e) = error_of(p) { f(e) })
            }
            pub fn once_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
                self.core().once(Ev::Error, move |p| if let Some(e) = error_of(p) { f(e) })
            }
        }
    };
}
/// A newtype over the core, and the conversions of a one-sided stream.
macro_rules! handle {
    ($T:ident) => {
        impl $T {
            pub(crate) fn core(&self) -> &Rc<Core> {
                &self.0
            }
            /// A handle that does not keep the stream alive.
            pub fn downgrade(&self) -> WeakStream<$T> {
                WeakStream(Rc::downgrade(&self.0), PhantomData)
            }
        }
        impl std::fmt::Debug for $T {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(stringify!($T))
            }
        }
        impl AnyStream for $T {
            fn stream(&self) -> Stream {
                Stream(self.0.clone())
            }
        }
    };
}
macro_rules! events {
    ($T:ident: $($(#[$doc:meta])* $ev:ident $on:ident $once:ident;)*) => {
        impl $T {
            $(
                $(#[$doc])*
                pub fn $on(&self, f: impl Fn() + 'static) -> Subscription {
                    self.core().on(Ev::$ev, move |_| f())
                }
                pub fn $once(&self, f: impl Fn() + 'static) -> Subscription {
                    self.core().once(Ev::$ev, move |_| f())
                }
            )*
        }
    };
}

/// `stream.Readable`.
#[derive(Clone)]
pub struct Readable(Rc<Core>);
/// `stream.Writable`.
#[derive(Clone)]
pub struct Writable(Rc<Core>);
common_methods!(Stream);
common_methods!(Readable);
common_methods!(Writable);
handle!(Stream);
handle!(Readable);
handle!(Writable);
impl From<Stream> for Readable {
    fn from(s: Stream) -> Self {
        Self(s.0)
    }
}
impl From<Stream> for Writable {
    fn from(s: Stream) -> Self {
        Self(s.0)
    }
}

impl Readable {
    /// `_readableState.readingMore`: while set, a push does not ask `read` for more.
    #[doc(hidden)]
    pub fn set_reading_more(&self, on: bool) {
        if let Some(r) = &self.0.r {
            if on { r.f.set(self::core::READING_MORE) } else { r.f.clear(self::core::READING_MORE) }
        }
    }
    /// `_readableState.resumeScheduled`.
    #[doc(hidden)]
    pub fn resume_scheduled(&self) -> bool {
        self.0.r.as_ref().is_some_and(|r| r.f.has(self::core::RESUME_SCHEDULED))
    }
    /// `readableFlowing = null`: a stream handed over, buffering until its next owner reads it.
    #[doc(hidden)]
    pub fn reset_flowing(&self) {
        if let Some(r) = &self.0.r {
            r.f.clear(self::core::HAS_FLOWING | self::core::FLOWING);
        }
    }
    /// What a stream does before `pipeline` or a loop left early destroys it (a server's request lets go of its
    /// connection), or instead of that when it answers true (a client's response aborts the request).
    pub fn set_before_destroyer(&self, f: impl Fn() -> bool + 'static) {
        *self.0.before_destroyer.borrow_mut() = Some(Rc::new(f));
    }
    /// `new Readable({ read, … })`.
    pub fn new(options: ReadableOptions) -> Self {
        let methods = Methods {
            read: options.read.map(|f| Rc::new(move |c: &Rc<Core>, n| f(&Readable(c.clone()), n)) as Rc<dyn Fn(&Rc<Core>, usize)>),
            destroy: options.destroy.map(|f| Rc::new(move |c: &Rc<Core>, e, cb| f(&Readable(c.clone()), e, Callback(cb))) as _),
            construct: options.construct.map(|f| Rc::new(move |c: &Rc<Core>, cb| f(&Readable(c.clone()), Callback(cb))) as _),
            ..Default::default()
        };
        let side = SideOptions {
            object_mode: options.object_mode,
            hwm: options.high_water_mark,
            emit_close: !options.no_emit_close,
            auto_destroy: !options.no_auto_destroy,
            off: false,
        };
        let core = Core::new(Some(side), None, methods);
        if options.utf8 {
            core.set_encoding();
        }
        add_abort_signal(options.signal.as_ref(), &core);
        Self(core)
    }
    /// `new Readable({ read() {} })`: fed by `push`.
    pub fn manual() -> Self {
        Self::new(ReadableOptions::new().read(|_, _| {}))
    }

    /// `push(chunk)`: false when the buffer is full. An empty chunk is not the end; see `push_eof`.
    pub fn push(&self, chunk: impl IntoChunk) -> bool {
        self.0.push(Some(chunk.into_chunk()))
    }
    /// `push(null)`: no more data.
    pub fn push_eof(&self) {
        self.0.push(None);
    }
    /// `unshift(chunk)`: puts bytes back in front.
    pub fn unshift(&self, chunk: impl IntoChunk) -> bool {
        self.0.unshift(Some(chunk.into_chunk()))
    }
    /// `read()`: everything buffered (one chunk while flowing), or `None`.
    pub fn read(&self) -> Option<Bytes> {
        self.0.read(None)
    }
    /// `read(n)`: exactly `n` bytes, less only at the end; `None` while there are not enough.
    pub fn read_n(&self, n: usize) -> Option<Bytes> {
        self.0.read(Some(n))
    }
    /// `pipe(dest)`: ends `dest` when this ends. Errors are not forwarded. Returns `dest`.
    pub fn pipe<D: AnyStream + Clone>(&self, dest: &D) -> D {
        self.0.pipe(&dest.stream().0, true);
        dest.clone()
    }
    /// `pipe(dest, { end: false })`.
    pub fn pipe_no_end<D: AnyStream + Clone>(&self, dest: &D) -> D {
        self.0.pipe(&dest.stream().0, false);
        dest.clone()
    }
    /// `unpipe(dest)`.
    pub fn unpipe(&self, dest: &dyn AnyStream) {
        self.0.unpipe(Some(&dest.stream().0));
    }
    /// `unpipe()`: from every destination.
    pub fn unpipe_all(&self) {
        self.0.unpipe(None);
    }
    /// `pause()`.
    pub fn pause(&self) {
        self.0.pause();
    }
    /// `resume()`: flows, discarding data nobody listens to.
    pub fn resume(&self) {
        self.0.resume();
    }
    /// `isPaused()`.
    pub fn is_paused(&self) -> bool {
        self.0.is_paused()
    }
    /// `setEncoding("utf8")`: from now on every chunk is whole UTF-8 text.
    pub fn set_encoding_utf8(&self) -> &Self {
        self.0.set_encoding();
        self
    }
    /// `stream[Symbol.asyncIterator]()`: leaving the loop early (dropping it) destroys the stream.
    pub fn iter(&self) -> ReadableIterator {
        ReadableIterator::new(self.clone(), true)
    }
    /// `stream.iterator({ destroyOnReturn: false })`: leaving the loop early leaves the stream open.
    pub fn iter_keep(&self) -> ReadableIterator {
        ReadableIterator::new(self.clone(), false)
    }
    /// `buffer(stream)` of `node:stream/consumers`: reads it to the end.
    pub async fn collect_bytes(&self) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        let mut chunks = self.iter();
        while let Some(chunk) = chunks.next().await {
            all.extend_from_slice(&chunk?);
        }
        Ok(all)
    }
    /// `text(stream)` of `node:stream/consumers`: reads it to the end as UTF-8.
    pub async fn collect_text(&self) -> Result<String> {
        Ok(text(&self.collect_bytes().await?).into_owned())
    }
    /// `stream.readable`: it may still give data.
    pub fn readable(&self) -> bool {
        self.0.readable() == Some(true)
    }
    /// `readableEnded`: `end` was emitted.
    pub fn readable_ended(&self) -> bool {
        self.0.r.as_ref().is_some_and(|r| r.f.has(self::core::END_EMITTED))
    }
    /// `readableFlowing`: `None` (null) until something consumes it.
    pub fn readable_flowing(&self) -> Option<bool> {
        self.0.flowing()
    }
    /// `readableLength`: bytes buffered (chunks in object mode).
    pub fn readable_length(&self) -> usize {
        self.0.r.as_ref().map_or(0, |r| r.length.get())
    }
    /// `readableHighWaterMark`.
    pub fn readable_high_water_mark(&self) -> usize {
        self.0.r.as_ref().map_or(0, |r| r.hwm.get())
    }
    /// `readableDidRead`: some data was already taken.
    pub fn readable_did_read(&self) -> bool {
        self.0.r.as_ref().is_some_and(|r| r.f.has(self::core::DATA_EMITTED))
    }
    /// `readableAborted`: destroyed or errored before `end`.
    pub fn readable_aborted(&self) -> bool {
        self.0.r.as_ref().is_some_and(|r| {
            !r.f.has(self::core::SIDE_OFF | self::core::END_EMITTED) && r.f.has(self::core::DESTROYED | self::core::ERRORED)
        })
    }
    /// `on("data", f)`: starts the flow.
    pub fn on_data(&self, f: impl Fn(&Bytes) + 'static) -> Subscription {
        self.0.on(Ev::Data, move |p| if let Payload::Data(c) = p { f(c) })
    }
    pub fn once_data_fn(&self, f: impl Fn(&Bytes) + 'static) -> Subscription {
        self.0.once(Ev::Data, move |p| if let Payload::Data(c) = p { f(c) })
    }
    /// `setEncoding("utf8").on("data", (text: string) => …)`.
    pub fn on_text(&self, f: impl Fn(&str) + 'static) -> Subscription {
        // A second `setEncoding` would drop the bytes of a character the first one still holds.
        if self.0.r.as_ref().is_some_and(|r| r.decoder.borrow().is_none()) {
            self.set_encoding_utf8();
        }
        self.on_data(move |c| f(&text(c)))
    }
    /// `events.once(stream, "data")`.
    pub fn once_data(&self) -> Promise<Result<Bytes>> {
        let d = Deferred::new();
        let (a, b) = (d.clone(), d.clone());
        let failed = self.once_error(move |e| {
            b.resolve(Err(e.clone()));
        });
        self.once_data_fn(move |c| {
            failed.off();
            a.resolve(Ok(c.clone()));
        });
        d.promise()
    }
    /// `removeAllListeners("data")`.
    pub fn remove_data_listeners(&self) {
        self.0.remove_all(Ev::Data);
    }
}
events! { Readable:
    /// `end`: all data was consumed.
    End on_end once_end;
    /// `readable`: there is something to `read()`. Stops the flow while anyone listens.
    Readable on_readable once_readable;
    Pause on_pause once_pause;
    Resume on_resume once_resume;
}

/// The write side, for `Writable` and `Duplex`.
macro_rules! writable_methods {
    ($T:ident) => {
        impl $T {
            /// `write(chunk)`: false when the buffer is full; wait for `drain` before writing more.
            pub fn write(&self, chunk: impl IntoChunk) -> bool {
                self.core().write(chunk.into_chunk(), None)
            }
            /// `write(chunk, callback)`.
            pub fn write_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) -> bool {
                self.core().write(chunk.into_chunk(), Some(Box::new(move |e| f(e.map_or(Ok(()), Err)))))
            }
            /// `end()`.
            pub fn end(&self) {
                self.core().end(None, None);
            }
            /// `end(chunk)`.
            pub fn end_with(&self, chunk: impl IntoChunk) {
                self.core().end(Some(chunk.into_chunk()), None);
            }
            /// `end(callback)`: called at `finish`, or with the error that prevented it.
            pub fn end_cb(&self, f: impl FnOnce(Result<()>) + 'static) {
                self.core().end(None, Some(Box::new(move |e| f(e.map_or(Ok(()), Err)))));
            }
            /// `end(chunk, callback)`.
            pub fn end_with_cb(&self, chunk: impl IntoChunk, f: impl FnOnce(Result<()>) + 'static) {
                self.core().end(Some(chunk.into_chunk()), Some(Box::new(move |e| f(e.map_or(Ok(()), Err)))));
            }
            #[doc(hidden)]
            pub fn on_prefinish(&self, f: impl Fn() + 'static) -> Subscription {
                self.core().on(Ev::Prefinish, move |_| f())
            }
            /// `cork()`: buffer every write until `uncork()`.
            pub fn cork(&self) {
                self.core().cork();
            }
            /// `uncork()`.
            pub fn uncork(&self) {
                self.core().uncork();
            }
            /// `stream.writable`: `write` is still allowed.
            pub fn writable(&self) -> bool {
                self.core().writable() == Some(true)
            }
            /// `writableEnded`: `end()` was called.
            pub fn writable_ended(&self) -> bool {
                let c = self.core();
                c.legacy.as_ref().map_or_else(|| c.w.as_ref().is_some_and(|w| w.f.has(self::core::ENDING)), |m| m.writable_ended())
            }
            /// `writableFinished`: everything was flushed.
            pub fn writable_finished(&self) -> bool {
                let c = self.core();
                c.legacy.as_ref().map_or_else(|| c.w.as_ref().is_some_and(|w| w.f.has(self::core::FINISHED)), |m| m.writable_finished())
            }
            /// `writableLength`: bytes waiting to be written.
            pub fn writable_length(&self) -> usize {
                let c = self.core();
                c.legacy.as_ref().map_or_else(|| c.w.as_ref().map_or(0, |w| w.length.get()), |m| m.writable_length())
            }
            /// `writableHighWaterMark`.
            pub fn writable_high_water_mark(&self) -> usize {
                let c = self.core();
                c.legacy.as_ref().map_or_else(|| c.w.as_ref().map_or(0, |w| w.hwm.get()), |m| m.writable_high_water_mark())
            }
            /// `writableCorked`: how many `cork()` calls wait for their `uncork()`.
            pub fn writable_corked(&self) -> u32 {
                self.core().corked()
            }
            /// Undoes every `cork()` at once.
            pub fn uncork_all(&self) {
                self.core().uncork_all();
            }
            /// `writableNeedDrain`.
            pub fn writable_need_drain(&self) -> bool {
                self.core().need_drain()
            }
            /// `pipe`: a source was piped into this.
            pub fn on_pipe(&self, f: impl Fn(&Readable) + 'static) -> Subscription {
                self.core().on(Ev::Pipe, move |p| if let Payload::Pipe(src, _) = p { f(&Readable((*src).clone())) })
            }
            /// `unpipe`: a source stopped being piped into this.
            pub fn on_unpipe(&self, f: impl Fn(&Readable) + 'static) -> Subscription {
                self.core().on(Ev::Unpipe, move |p| if let Payload::Pipe(src, _) = p { f(&Readable((*src).clone())) })
            }
        }
        events! { $T:
            /// `drain`: the buffer emptied after a `write` returned false.
            Drain on_drain once_drain;
            /// `finish`: `end()` was called and everything was flushed.
            Finish on_finish once_finish;
        }
    };
}
writable_methods!(Writable);
impl Writable {
    /// A `Writable` handle over a message that is not one (`http.OutgoingMessage`), so `pipe`, `pipeline` and
    /// `finished` take it.
    pub fn legacy(message: Rc<dyn LegacyWritable>) -> Self {
        Self(Core::new_legacy(message))
    }
    /// `emit(event)` by the message itself. After `close` its listeners go.
    pub fn emit_legacy(&self, event: Event) {
        self.0.emit0(event.ev());
        if event == Event::Close {
            self.0.let_go();
        }
    }
    /// `emit("error", error)` by the message itself.
    pub fn emit_legacy_error(&self, error: &Error) {
        self.0.emit(Ev::Error, &Payload::Error(error));
    }
    /// Whether it destroys itself after `finish`.
    pub(crate) fn auto_destroy(&self) -> bool {
        self.0.main_has(self::core::AUTO_DESTROY)
    }
    /// `new Writable({ write, … })`.
    pub fn new(options: WritableOptions) -> Self {
        let methods = Methods {
            write: options.write.map(|f| Rc::new(move |c: &Rc<Core>, chunk, cb| f(&Writable(c.clone()), chunk, Callback(cb))) as _),
            writev: options.writev.map(|f| Rc::new(move |c: &Rc<Core>, chunks, cb| f(&Writable(c.clone()), chunks, Callback(cb))) as _),
            final_: options.final_.map(|f| Rc::new(move |c: &Rc<Core>, cb| f(&Writable(c.clone()), Callback(cb))) as _),
            destroy: options.destroy.map(|f| Rc::new(move |c: &Rc<Core>, e, cb| f(&Writable(c.clone()), e, Callback(cb))) as _),
            construct: options.construct.map(|f| Rc::new(move |c: &Rc<Core>, cb| f(&Writable(c.clone()), Callback(cb))) as _),
            read: None,
        };
        let side = SideOptions {
            object_mode: options.object_mode,
            hwm: options.high_water_mark,
            emit_close: !options.no_emit_close,
            auto_destroy: !options.no_auto_destroy,
            off: false,
        };
        let core = Core::new(None, Some(side), methods);
        add_abort_signal(options.signal.as_ref(), &core);
        Self(core)
    }
    /// A `Writable` that hands each chunk to `f` at once: a hash, a log collected by a test.
    pub fn sink(f: impl Fn(&Bytes) + 'static) -> Self {
        Self::new(WritableOptions::new().write(move |_, chunk, done| {
            f(&chunk);
            done.ok();
        }))
    }
    /// `createWriteStream("/dev/null")`: takes everything, keeps nothing.
    pub fn null() -> Self {
        Self::sink(|_| {})
    }
}

/// `stream.Duplex`. It derefs to its `Readable`, so it goes where a `&Readable` is asked for.
#[derive(Clone)]
pub struct Duplex {
    r: Readable,
    w: Writable,
}
impl Deref for Duplex {
    type Target = Readable;
    fn deref(&self) -> &Readable {
        &self.r
    }
}
impl From<Stream> for Duplex {
    fn from(s: Stream) -> Self {
        Self { r: Readable(s.0.clone()), w: Writable(s.0) }
    }
}
impl AnyStream for Duplex {
    fn stream(&self) -> Stream {
        Stream(self.r.0.clone())
    }
}
impl std::fmt::Debug for Duplex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Duplex")
    }
}
writable_methods!(Duplex);
impl Duplex {
    /// Its 'close' is a handle's, as a socket's is: it comes once the event loop turned, when what the destruction
    /// set off in microtasks and ticks already ran.
    pub fn close_with_handle(&self) {
        self.0.set_both(core::HANDLE_CLOSE);
    }
    /// `socket.destroySoon()`: destroys it once everything written was flushed.
    pub fn destroy_soon(&self) {
        if self.writable() {
            self.end();
        }
        if self.writable_finished() {
            self.destroy();
        } else {
            let d = self.downgrade();
            self.once_finish(move || {
                if let Some(d) = d.upgrade() {
                    d.destroy();
                }
            });
        }
    }
    fn core(&self) -> &Rc<Core> {
        &self.r.0
    }
    fn of(core: &Rc<Core>) -> Self {
        Stream(core.clone()).into()
    }
    /// `new Duplex({ read, write, … })`.
    pub fn new(options: DuplexOptions) -> Self {
        let methods = Methods {
            read: options.read.map(|f| Rc::new(move |c: &Rc<Core>, n| f(&Duplex::of(c), n)) as _),
            write: options.write.map(|f| Rc::new(move |c: &Rc<Core>, chunk, cb| f(&Duplex::of(c), chunk, Callback(cb))) as _),
            writev: options.writev.map(|f| Rc::new(move |c: &Rc<Core>, chunks, cb| f(&Duplex::of(c), chunks, Callback(cb))) as _),
            final_: options.final_.map(|f| Rc::new(move |c: &Rc<Core>, cb| f(&Duplex::of(c), Callback(cb))) as _),
            destroy: options.destroy.map(|f| Rc::new(move |c: &Rc<Core>, e, cb| f(&Duplex::of(c), e, Callback(cb))) as _),
            construct: options.construct.map(|f| Rc::new(move |c: &Rc<Core>, cb| f(&Duplex::of(c), Callback(cb))) as _),
        };
        let side = |object_mode: bool, hwm: Option<usize>, off: bool| SideOptions {
            object_mode: options.object_mode || object_mode,
            hwm: options.high_water_mark.or(hwm),
            emit_close: !options.no_emit_close,
            auto_destroy: !options.no_auto_destroy,
            off,
        };
        let core = Core::new(
            Some(side(options.readable_object_mode, options.readable_high_water_mark, options.no_readable)),
            Some(side(options.writable_object_mode, options.writable_high_water_mark, options.no_writable)),
            methods,
        );
        core.allow_half_open.set(!options.no_half_open);
        if options.utf8 {
            core.set_encoding();
        }
        add_abort_signal(options.signal.as_ref(), &core);
        Self::of(&core)
    }
    /// `duplexPair()`: what is written to one is read from the other.
    pub fn pair() -> (Duplex, Duplex) {
        Self::pair_with(DuplexOptions::new())
    }
    /// `duplexPair(options)`: only the plain fields count, not the methods.
    pub fn pair_with(options: DuplexOptions) -> (Duplex, Duplex) {
        type Slot = Rc<RefCell<(Option<Callback>, Option<WeakStream<Duplex>>)>>;
        // Each side: the write of the other side it still has to acknowledge, and the other side.
        fn side(options: DuplexOptions, mine: &Slot, theirs: &Slot) -> Duplex {
            let (m, t, m2, m3) = (mine.clone(), theirs.clone(), mine.clone(), mine.clone());
            let other = |slot: &Slot| slot.borrow().1.as_ref().and_then(WeakStream::upgrade);
            Duplex::new(
                options
                    .read(move |_, _| {
                        let waiting = m.borrow_mut().0.take();
                        if let Some(cb) = waiting {
                            cb.ok();
                        }
                    })
                    .write(move |_, chunk, done| {
                        let Some(other) = other(&m2) else { return done.ok() };
                        if chunk.is_empty() {
                            next_tick(move || done.ok());
                        } else {
                            other.push(chunk);
                            t.borrow_mut().0 = Some(done);
                        }
                    })
                    .final_(move |_, done| {
                        let Some(other) = other(&m3) else { return done.ok() };
                        let done = RefCell::new(Some(done));
                        other.on_end(move || {
                            if let Some(cb) = done.take() {
                                cb.ok();
                            }
                        });
                        other.push_eof();
                    }),
            )
        }
        let (a, b): (Slot, Slot) = Default::default();
        let (left, right) = (side(options.clone(), &a, &b), side(options, &b, &a));
        a.borrow_mut().1 = Some(right.downgrade());
        b.borrow_mut().1 = Some(left.downgrade());
        // The two keep each other alive until they close, as objects that refer to each other do.
        for (one, other) in [(&left, &right), (&right, &left)] {
            let other = other.clone();
            let destroy = move |_: &Duplex, err: Option<Error>, done: Callback| {
                if !other.destroyed() {
                    let (other, failed) = (other.clone(), err.is_some());
                    next_tick(move || {
                        if failed {
                            other.destroy();
                        } else if !other.destroyed() {
                            other.push_eof();
                        }
                    });
                }
                done.call(err);
            };
            one.core().set_destroy(Rc::new(move |c, err, cb| destroy(&Duplex::of(c), err, Callback(cb))));
        }
        (left, right)
    }
    /// The write side alone.
    pub fn as_writable(&self) -> &Writable {
        &self.w
    }
    /// The read side alone.
    pub fn as_readable(&self) -> &Readable {
        &self.r
    }
    /// `allowHalfOpen`.
    pub fn allow_half_open(&self) -> bool {
        self.core().allow_half_open.get()
    }
    /// A handle that does not keep the stream alive.
    pub fn downgrade(&self) -> WeakStream<Duplex> {
        WeakStream(Rc::downgrade(self.core()), PhantomData)
    }
}
impl From<Duplex> for Readable {
    fn from(d: Duplex) -> Self {
        d.r
    }
}
impl From<Duplex> for Writable {
    fn from(d: Duplex) -> Self {
        d.w
    }
}

/// `stream.Transform`: a `Duplex` whose output is computed from its input.
#[derive(Clone, Debug)]
pub struct Transform(Duplex);
impl Deref for Transform {
    type Target = Duplex;
    fn deref(&self) -> &Duplex {
        &self.0
    }
}
impl AnyStream for Transform {
    fn stream(&self) -> Stream {
        self.0.stream()
    }
}
impl From<Stream> for Transform {
    fn from(s: Stream) -> Self {
        Self(s.into())
    }
}
impl Transform {
    /// `new Transform({ transform, flush, … })`. Without `transform`, chunks pass through.
    pub fn new(options: TransformOptions) -> Self {
        let waiting: Rc<RefCell<Option<Callback>>> = Rc::default();
        let (transform, flush, held) = (options.transform, options.flush, waiting.clone());
        let mut duplex = DuplexOptions::new();
        duplex.object_mode = options.object_mode;
        duplex.readable_object_mode = options.readable_object_mode;
        duplex.writable_object_mode = options.writable_object_mode;
        duplex.high_water_mark = options.high_water_mark;
        duplex.readable_high_water_mark = options.readable_high_water_mark;
        duplex.writable_high_water_mark = options.writable_high_water_mark;
        if options.high_water_mark.or(options.readable_high_water_mark) == Some(0) {
            duplex.high_water_mark = None;
            duplex.readable_high_water_mark = Some(0);
            duplex.writable_high_water_mark = Some(options.writable_high_water_mark.unwrap_or(0));
        }
        duplex.no_auto_destroy = options.no_auto_destroy;
        duplex.no_emit_close = options.no_emit_close;
        duplex.no_half_open = options.no_half_open;
        duplex.utf8 = options.utf8;
        duplex.signal = options.signal;
        duplex.destroy = options.destroy.map(|f| Rc::new(move |d: &Duplex, e, done| f(&Transform(d.clone()), e, done)) as _);
        duplex.construct = options.construct.map(|f| Rc::new(move |d: &Duplex, done| f(&Transform(d.clone()), done)) as _);
        let duplex = duplex
            .read(move |_, _| {
                let cb = waiting.borrow_mut().take();
                if let Some(cb) = cb {
                    cb.ok();
                }
            })
            .write(move |this, chunk, done| {
                let before = this.readable_length();
                let (d, held) = (this.clone(), held.clone());
                let after = TransformCallback(Box::new(move |result| {
                    match result {
                        Err(e) => return done.err(e),
                        Ok(Some(chunk)) => {
                            d.push(chunk);
                        }
                        Ok(None) => {}
                    }
                    let (Some(r), Some(w)) = (&d.core().r, &d.core().w) else { return };
                    if r.f.has(self::core::ENDED) {
                        next_tick(move || done.ok());
                    } else if w.f.has(self::core::ENDED) || before == r.length.get() || r.length.get() < r.hwm.get() {
                        done.ok();
                    } else {
                        *held.borrow_mut() = Some(done);
                    }
                }));
                match &transform {
                    Some(f) => f(&Transform(this.clone()), chunk, after),
                    None => after.push(chunk),
                }
            })
            .final_(move |this, done| {
                let Some(flush) = flush.as_ref().filter(|_| !this.destroyed()) else {
                    this.push_eof();
                    return done.ok();
                };
                let d = this.clone();
                flush(
                    &Transform(this.clone()),
                    TransformCallback(Box::new(move |result| match result {
                        Err(e) => done.err(e),
                        Ok(chunk) => {
                            if let Some(chunk) = chunk {
                                d.push(chunk);
                            }
                            d.push_eof();
                            done.ok();
                        }
                    })),
                );
            });
        let duplex = Duplex::new(duplex);
        duplex.core().clear_read_sync();
        Self(duplex)
    }
}

/// `stream.PassThrough`: gives out what is written to it.
#[derive(Clone, Debug)]
pub struct PassThrough(Transform);
impl PassThrough {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(Transform::new(TransformOptions::new()))
    }
}
impl Deref for PassThrough {
    type Target = Duplex;
    fn deref(&self) -> &Duplex {
        &self.0
    }
}
impl AnyStream for PassThrough {
    fn stream(&self) -> Stream {
        self.0.stream()
    }
}
impl From<Stream> for PassThrough {
    fn from(s: Stream) -> Self {
        Self(s.into())
    }
}
macro_rules! into_sides {
    ($($T:ident)*) => { $(
        impl From<$T> for Duplex {
            fn from(t: $T) -> Self {
                t.stream().into()
            }
        }
        impl From<$T> for Readable {
            fn from(t: $T) -> Self {
                t.stream().into()
            }
        }
        impl From<$T> for Writable {
            fn from(t: $T) -> Self {
                t.stream().into()
            }
        }
    )* };
}
into_sides!(Transform PassThrough);
impl From<PassThrough> for Transform {
    fn from(t: PassThrough) -> Self {
        t.0
    }
}

/// `addAbortSignal(signal, stream)`: an abort destroys the stream with an `AbortError`.
fn add_abort_signal(signal: Option<&AbortSignal>, core: &Rc<Core>) {
    let Some(signal) = signal else { return };
    if signal.aborted() {
        core.destroy(Some(node_abort_error(signal.reason())));
        return;
    }
    let c = core.clone();
    let id = signal.on_abort(move |reason| c.destroy(Some(node_abort_error(Some(reason.clone())))));
    let signal = signal.clone();
    pipeline::eos(core, &FinishedOptions::default(), Box::new(move |_| signal.off(id)));
}

type ThisRead<T> = Rc<dyn Fn(&T, usize)>;
type ThisWrite<T> = Rc<dyn Fn(&T, Bytes, Callback)>;
type ThisWritev<T> = Rc<dyn Fn(&T, Vec<Bytes>, Callback)>;
type ThisDone<T> = Rc<dyn Fn(&T, Callback)>;
type ThisDestroy<T> = Rc<dyn Fn(&T, Option<Error>, Callback)>;
type ThisTransform<T> = Rc<dyn Fn(&T, Bytes, TransformCallback)>;
type ThisFlush<T> = Rc<dyn Fn(&T, TransformCallback)>;

/// One options object: fields for the plain ones, a chaining setter for each method.
macro_rules! options {
    (
        $(#[$doc:meta])* $Name:ident for $T:ident {
            fields { $($(#[$fdoc:meta])* $field:ident: $ft:ty,)* }
            methods { $($(#[$mdoc:meta])* $method:ident: $mt:ident($($arg:ty),*),)* }
        }
    ) => {
        $(#[$doc])*
        #[derive(Clone, Default)]
        pub struct $Name {
            /// `objectMode`: counts chunks instead of bytes, and passes empty ones on.
            pub object_mode: bool,
            /// `highWaterMark`: when `push`/`write` start answering false. Default 64 KiB (16 chunks in object mode).
            pub high_water_mark: Option<usize>,
            /// `autoDestroy: false`.
            pub no_auto_destroy: bool,
            /// `emitClose: false`.
            pub no_emit_close: bool,
            /// `signal`: an abort destroys the stream.
            pub signal: Option<AbortSignal>,
            $($(#[$fdoc])* pub $field: $ft,)*
            $($(#[$mdoc])* pub $method: Option<$mt<$T>>,)*
        }
        impl $Name {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn object_mode(mut self) -> Self {
                self.object_mode = true;
                self
            }
            pub fn high_water_mark(mut self, n: usize) -> Self {
                self.high_water_mark = Some(n);
                self
            }
            pub fn signal(mut self, signal: &AbortSignal) -> Self {
                self.signal = Some(signal.clone());
                self
            }
            $(
                $(#[$mdoc])*
                pub fn $method(mut self, f: impl Fn(&$T $(, $arg)*) + 'static) -> Self {
                    self.$method = Some(Rc::new(f));
                    self
                }
            )*
        }
    };
}
options! {
    /// The object `new Readable` takes.
    ReadableOptions for Readable {
        fields {
            /// `encoding: "utf8"`.
            utf8: bool,
        }
        methods {
            /// `read(size)`: more data is wanted; answer with `this.push`, now or later.
            read: ThisRead(usize),
            /// `destroy(error, callback)`: pass the error on with `callback.call(error)`.
            destroy: ThisDestroy(Option<Error>, Callback),
            /// `construct(callback)`: nothing is read or written until it answers.
            construct: ThisDone(Callback),
        }
    }
}
options! {
    /// The object `new Writable` takes.
    WritableOptions for Writable {
        fields {}
        methods {
            /// `write(chunk, encoding, callback)`: one at a time.
            write: ThisWrite(Bytes, Callback),
            /// `writev(chunks, callback)`: used when several chunks are waiting.
            writev: ThisWritev(Vec<Bytes>, Callback),
            /// `final(callback)`: after the last write, before `finish`.
            final_: ThisDone(Callback),
            /// `destroy(error, callback)`: pass the error on with `callback.call(error)`.
            destroy: ThisDestroy(Option<Error>, Callback),
            /// `construct(callback)`: nothing is read or written until it answers.
            construct: ThisDone(Callback),
        }
    }
}
options! {
    /// The object `new Duplex` takes.
    DuplexOptions for Duplex {
        fields {
            /// `encoding: "utf8"` for the read side.
            utf8: bool,
            /// `allowHalfOpen: false`: the write side ends when the read side does.
            no_half_open: bool,
            /// `readable: false`.
            no_readable: bool,
            /// `writable: false`.
            no_writable: bool,
            readable_object_mode: bool,
            writable_object_mode: bool,
            readable_high_water_mark: Option<usize>,
            writable_high_water_mark: Option<usize>,
        }
        methods {
            /// `read(size)`: more data is wanted; answer with `this.push`, now or later.
            read: ThisRead(usize),
            /// `write(chunk, encoding, callback)`: one at a time.
            write: ThisWrite(Bytes, Callback),
            /// `writev(chunks, callback)`: used when several chunks are waiting.
            writev: ThisWritev(Vec<Bytes>, Callback),
            /// `final(callback)`: after the last write, before `finish`.
            final_: ThisDone(Callback),
            /// `destroy(error, callback)`: pass the error on with `callback.call(error)`.
            destroy: ThisDestroy(Option<Error>, Callback),
            /// `construct(callback)`: nothing is read or written until it answers.
            construct: ThisDone(Callback),
        }
    }
}
options! {
    /// The object `new Transform` takes.
    TransformOptions for Transform {
        fields {
            /// `encoding: "utf8"` for the read side.
            utf8: bool,
            /// `allowHalfOpen: false`.
            no_half_open: bool,
            readable_object_mode: bool,
            writable_object_mode: bool,
            readable_high_water_mark: Option<usize>,
            writable_high_water_mark: Option<usize>,
        }
        methods {
            /// `transform(chunk, encoding, callback)`: `this.push` any output, then call back.
            transform: ThisTransform(Bytes, TransformCallback),
            /// `flush(callback)`: the input ended; a last chance to push.
            flush: ThisFlush(TransformCallback),
            /// `destroy(error, callback)`: pass the error on with `callback.call(error)`.
            destroy: ThisDestroy(Option<Error>, Callback),
            /// `construct(callback)`: nothing is read or written until it answers.
            construct: ThisDone(Callback),
        }
    }
}
