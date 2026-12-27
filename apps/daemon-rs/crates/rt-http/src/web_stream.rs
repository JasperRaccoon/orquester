//! `ReadableStream` of bytes (`node:stream/web`): what `fetch` answers with and what a body may be given as.
use bytes::Bytes;
use futures::future::LocalBoxFuture;
use futures::stream::LocalBoxStream;
use futures::{FutureExt, Stream};
use rt_core::promise::tick;
use rt_core::{Deferred, Error, Promise, Result, next_tick, spawn};
use rt_fs::stream::Readable;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

/// `new ERR_INVALID_STATE.TypeError(message)`.
fn invalid_state(message: &str) -> Error {
    Error::node("TypeError", "ERR_INVALID_STATE", format!("Invalid state: {message}"))
}

type Pull = Rc<dyn Fn(&Controller) -> LocalBoxFuture<'static, Result<()>>>;
type Cancel = Rc<dyn Fn(Option<Error>) -> LocalBoxFuture<'static, Result<()>>>;
type Start = Box<dyn FnOnce(&Controller)>;
type OnFailed = Box<dyn FnOnce(Error)>;
/// The object given to `new ReadableStream({ start, pull, cancel })`.
#[derive(Default)]
pub struct UnderlyingSource {
    start: Option<Start>,
    pull: Option<Pull>,
    cancel: Option<Cancel>,
    high_water_mark: Option<i64>,
    bytes: bool,
}
impl UnderlyingSource {
    pub fn new() -> Self {
        Self::default()
    }
    /// `start(controller)`: called at once.
    pub fn start(mut self, f: impl FnOnce(&Controller) + 'static) -> Self {
        self.start = Some(Box::new(f));
        self
    }
    /// `pull(controller)`: called while there is room in the queue. An error is the stream's.
    pub fn pull(self, f: impl Fn(&Controller) -> Result<()> + 'static) -> Self {
        self.pull_async(move |c| std::future::ready(f(c)))
    }
    /// `async pull(controller)`: not called again before it is done.
    pub fn pull_async<F: Future<Output = Result<()>> + 'static>(mut self, f: impl Fn(&Controller) -> F + 'static) -> Self {
        self.pull = Some(Rc::new(move |c| f(c).boxed_local()));
        self
    }
    /// `cancel(reason)`: nobody wants the rest.
    pub fn cancel(self, f: impl Fn(Option<Error>) + 'static) -> Self {
        self.cancel_async(move |reason| {
            f(reason);
            std::future::ready(Ok(()))
        })
    }
    /// `async cancel(reason)`.
    pub fn cancel_async<F: Future<Output = Result<()>> + 'static>(mut self, f: impl Fn(Option<Error>) -> F + 'static) -> Self {
        self.cancel = Some(Rc::new(move |reason| f(reason).boxed_local()));
        self
    }
    /// `type: "bytes"`: the queue is counted in bytes and holds none by default, so that nothing is read ahead.
    pub fn bytes(mut self) -> Self {
        self.bytes = true;
        self
    }
    /// `{ highWaterMark }`: chunks, or bytes with [`Self::bytes`].
    pub fn high_water_mark(mut self, n: i64) -> Self {
        self.high_water_mark = Some(n);
        self
    }
}

#[derive(Clone)]
enum State {
    Readable,
    Closed,
    Errored(Error),
}
type ReadRequest = Deferred<Result<Option<Bytes>>>;
struct Core {
    state: RefCell<State>,
    disturbed: Cell<bool>,
    /// The number of the reader that has it; 0 for none.
    reader: Cell<u64>,
    readers: Cell<u64>,
    requests: RefCell<VecDeque<ReadRequest>>,
    queue: RefCell<VecDeque<Bytes>>,
    total: Cell<i64>,
    high_water_mark: i64,
    bytes: bool,
    started: Cell<bool>,
    close_requested: Cell<bool>,
    pulling: Cell<bool>,
    pull_again: Cell<bool>,
    pull: RefCell<Option<Pull>>,
    cancel: RefCell<Option<Cancel>>,
    /// Who else is told, once, that it failed.
    failed: RefCell<Option<OnFailed>>,
}
impl Core {
    fn on_failed(&self, f: impl FnOnce(Error) + 'static) {
        let state = self.state.borrow().clone();
        match state {
            State::Errored(e) => next_tick(move || f(e)),
            _ => *self.failed.borrow_mut() = Some(Box::new(f)),
        }
    }
    fn readable(&self) -> bool {
        matches!(*self.state.borrow(), State::Readable)
    }
    fn open(&self) -> bool {
        !self.close_requested.get() && self.readable()
    }
    fn room(&self) -> i64 {
        self.high_water_mark - self.total.get()
    }
    /// The source is not needed any more. What it holds may be this very stream.
    fn forget_source(&self) {
        let old = (self.pull.take(), self.cancel.take());
        drop(old);
    }
    fn reset_queue(&self) {
        self.queue.take();
        self.total.set(0);
    }
    fn close(&self) {
        self.state.replace(State::Closed);
        for r in self.requests.take() {
            r.resolve(Ok(None));
        }
    }
    fn error(&self, error: &Error) {
        if self.readable() {
            self.reset_queue();
            self.forget_source();
            self.state.replace(State::Errored(error.clone()));
            for r in self.requests.take() {
                r.resolve(Err(error.clone()));
            }
            if let Some(f) = self.failed.take() {
                let error = error.clone();
                next_tick(move || f(error));
            }
        }
    }
    fn pull_if_needed(self: &Rc<Self>) {
        if self.open() && self.started.get() && (!self.requests.borrow().is_empty() || self.room() > 0) {
            self.call_pull();
        }
    }
    fn call_pull(self: &Rc<Self>) {
        if self.pulling.get() {
            self.pull_again.set(true);
            return;
        }
        self.pulling.set(true);
        let pull = self.pull.borrow().clone();
        let result = pull.map(|f| f(&Controller(self.clone())));
        let this = self.clone();
        spawn(async move {
            let result = match result {
                Some(r) => r.await,
                None => Ok(()),
            };
            tick().await;
            match result {
                Ok(()) => {
                    this.pulling.set(false);
                    if this.pull_again.replace(false) {
                        this.pull_if_needed();
                    }
                }
                Err(e) => this.error(&e),
            }
        })
        .detach();
    }
    fn shift(self: &Rc<Self>) -> Option<Bytes> {
        let chunk = self.queue.borrow_mut().pop_front()?;
        self.total.set(self.total.get() - self.size(&chunk));
        if self.close_requested.get() {
            if self.queue.borrow().is_empty() {
                self.forget_source();
                self.close();
            }
        } else if self.started.get() && self.room() > 0 {
            self.call_pull();
        }
        Some(chunk)
    }
    fn size(&self, chunk: &Bytes) -> i64 {
        if self.bytes { chunk.len() as i64 } else { 1 }
    }
    fn read(self: &Rc<Self>) -> Promise<Result<Option<Bytes>>> {
        self.disturbed.set(true);
        let state = self.state.borrow().clone();
        match state {
            State::Closed => Promise::resolved(Ok(None)),
            State::Errored(e) => Promise::resolved(Err(e)),
            State::Readable => {
                if let Some(chunk) = self.shift() {
                    return Promise::resolved(Ok(Some(chunk)));
                }
                let request = Deferred::new();
                self.requests.borrow_mut().push_back(request.clone());
                if self.started.get() {
                    self.call_pull();
                }
                request.promise()
            }
        }
    }
    fn cancel(self: &Rc<Self>, reason: Option<Error>) -> Promise<Result<()>> {
        self.disturbed.set(true);
        let state = self.state.borrow().clone();
        match state {
            State::Closed => Promise::resolved(Ok(())),
            State::Errored(e) => Promise::resolved(Err(e)),
            State::Readable => {
                self.close();
                self.reset_queue();
                let cancel = self.cancel.borrow().clone();
                let result = cancel.map(|f| f(reason));
                self.forget_source();
                match result {
                    Some(r) => spawn(r),
                    None => Promise::resolved(Ok(())),
                }
            }
        }
    }
    fn get_reader(&self) -> Result<u64> {
        if self.reader.get() != 0 {
            return Err(invalid_state("ReadableStream is locked"));
        }
        self.readers.set(self.readers.get() + 1);
        self.reader.set(self.readers.get());
        Ok(self.readers.get())
    }
    fn release(&self, reader: u64) {
        if self.reader.get() == reader {
            self.reader.set(0);
            for r in self.requests.take() {
                r.resolve(Err(invalid_state("Releasing reader")));
            }
        }
    }
}

/// `ReadableStreamDefaultController`: puts chunks into the stream. Clones are the same one.
#[derive(Clone)]
pub struct Controller(Rc<Core>);
impl Controller {
    /// `enqueue(chunk)`: throws once the stream is closed, cancelled or failed.
    pub fn enqueue(&self, chunk: impl Into<Bytes>) -> Result<()> {
        let (core, chunk) = (&self.0, chunk.into());
        if core.bytes && chunk.is_empty() {
            return Err(invalid_state("chunk ArrayBuffer is zero-length or detached"));
        }
        self.check()?;
        let request = core.requests.borrow_mut().pop_front();
        match request {
            Some(r) => {
                r.resolve(Ok(Some(chunk)));
            }
            None => {
                core.total.set(core.total.get() + core.size(&chunk));
                core.queue.borrow_mut().push_back(chunk);
            }
        }
        core.pull_if_needed();
        Ok(())
    }
    fn check(&self) -> Result<()> {
        if self.0.open() {
            return Ok(());
        }
        let closed = !self.0.bytes || self.0.close_requested.get();
        Err(invalid_state(if closed { "Controller is already closed" } else { "ReadableStream is already closed" }))
    }
    /// `close()`: what is in the queue can still be read.
    pub fn close(&self) -> Result<()> {
        self.check()?;
        let done = self.0.queue.borrow().is_empty();
        self.0.close_requested.set(!done || !self.0.bytes);
        if done {
            self.0.forget_source();
            self.0.close();
        }
        Ok(())
    }
    /// `error(reason)`: reading fails with it from now on, whatever is in the queue.
    pub fn error(&self, error: Error) {
        self.0.error(&error);
    }
    /// `desiredSize`: room in the queue; 0 once closed, `None` once failed.
    pub fn desired_size(&self) -> Option<i64> {
        match *self.0.state.borrow() {
            State::Readable => Some(self.0.room()),
            State::Closed => Some(0),
            State::Errored(_) => None,
        }
    }
    /// Whether it is neither closed nor failed.
    pub(crate) fn readable(&self) -> bool {
        self.0.readable()
    }
}

struct Handle {
    core: Rc<Core>,
    /// What to do once nobody can read it any more: the garbage collector's part.
    abandoned: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(f) = self.abandoned.take().filter(|_| self.core.readable()) {
            f();
        }
    }
}
/// `ReadableStream<Uint8Array>`. Clones are the same stream.
#[derive(Clone)]
pub struct ReadableStream(Rc<Handle>);
impl std::fmt::Debug for ReadableStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadableStream").field("locked", &self.locked()).finish_non_exhaustive()
    }
}
impl ReadableStream {
    /// `new ReadableStream(source)`.
    pub fn new(source: UnderlyingSource) -> Self {
        Self::with_controller(source).0
    }
    /// The stream with its controller, for a source that is not a closure.
    pub fn with_controller(source: UnderlyingSource) -> (Self, Controller) {
        let core = Rc::new(Core {
            state: RefCell::new(State::Readable),
            disturbed: Cell::new(false),
            reader: Cell::new(0),
            readers: Cell::new(0),
            requests: RefCell::default(),
            queue: RefCell::default(),
            total: Cell::new(0),
            high_water_mark: source.high_water_mark.unwrap_or(i64::from(!source.bytes)),
            bytes: source.bytes,
            started: Cell::new(false),
            close_requested: Cell::new(false),
            pulling: Cell::new(false),
            pull_again: Cell::new(false),
            pull: RefCell::new(source.pull),
            cancel: RefCell::new(source.cancel),
            failed: RefCell::default(),
        });
        let controller = Controller(core.clone());
        if let Some(start) = source.start {
            start(&controller);
        }
        let this = core.clone();
        spawn(async move {
            tick().await;
            this.started.set(true);
            this.pull_if_needed();
        })
        .detach();
        (Self(Rc::new(Handle { core, abandoned: RefCell::default() })), controller)
    }
    /// A stream of these chunks.
    pub fn from_chunks<T: Into<Bytes>>(chunks: impl IntoIterator<Item = T>) -> Self {
        let chunks: Vec<Bytes> = chunks.into_iter().map(Into::into).collect();
        Self::new(UnderlyingSource::new().start(move |c| {
            for chunk in chunks {
                let _ = c.enqueue(chunk);
            }
            let _ = c.close();
        }))
    }
    /// `ReadableStream.from(iterable)`: read as it is asked for. Cancelling drops it.
    pub fn from_stream(chunks: impl Stream<Item = Result<Bytes>> + 'static) -> Self {
        let chunks: LocalBoxStream<'static, Result<Bytes>> = Box::pin(chunks);
        let chunks = Rc::new(RefCell::new(Some(chunks)));
        let gone = chunks.clone();
        let pull = move |c: &Controller| {
            let (chunks, c) = (chunks.clone(), c.clone());
            async move {
                // Out of its place while it is waited for: cancelling may come in between.
                let Some(mut source) = chunks.take() else { return Ok(()) };
                let next = std::future::poll_fn(|cx| source.as_mut().poll_next(cx)).await;
                match next.transpose()? {
                    Some(chunk) if c.readable() => {
                        *chunks.borrow_mut() = Some(source);
                        c.enqueue(chunk)
                    }
                    None if c.readable() => c.close(),
                    _ => Ok(()),
                }
            }
        };
        let cancel = move |_| drop(gone.take());
        Self::new(UnderlyingSource::new().high_water_mark(0).pull_async(pull).cancel(cancel))
    }
    /// `locked`: a reader has it.
    pub fn locked(&self) -> bool {
        self.0.core.reader.get() != 0
    }
    /// `util.isDisturbed(stream)`: it was read from or cancelled.
    pub fn disturbed(&self) -> bool {
        self.0.core.disturbed.get()
    }
    /// `getReader()`: throws while another reader has it.
    pub fn get_reader(&self) -> Result<Reader> {
        let id = self.0.core.get_reader()?;
        Ok(Reader(Rc::new(ReaderInner { stream: self.clone(), id })))
    }
    /// `cancel(reason)`: the rest is not wanted.
    pub fn cancel(&self, reason: Option<Error>) -> Promise<Result<()>> {
        if self.locked() {
            return Promise::resolved(Err(invalid_state("ReadableStream is locked")));
        }
        self.0.core.cancel(reason)
    }
    /// `for await (const chunk of stream)`: dropping it before the end cancels the stream. Fails when it is locked.
    pub fn iter(&self) -> Chunks {
        let (reader, failed) = match self.get_reader() {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(e)),
        };
        Chunks { reader, failed, waiting: None }
    }
    /// `Readable.fromWeb(stream)`. Destroying it cancels the stream.
    pub fn to_readable(&self) -> Readable {
        Readable::from_web(self.iter())
    }
    /// `tee()`: two streams of the same chunks; this one is locked for good.
    pub fn tee(&self) -> Result<(Self, Self)> {
        struct Tee {
            reader: Reader,
            reading: Cell<bool>,
            /// The branches somebody still reads.
            branches: RefCell<[Option<Controller>; 2]>,
            /// Cancelling one branch lasts until both are cancelled, or there is no more.
            cancelled: Deferred<Result<()>>,
        }
        impl Tee {
            fn each(&self, f: impl Fn(&Controller) -> Result<()>) {
                let branches: Vec<Controller> = self.branches.borrow().iter().flatten().cloned().collect();
                for b in &branches {
                    // One that was closed on its own takes nothing more.
                    let _ = f(b);
                }
            }
            fn over(&self) {
                if self.branches.borrow().iter().any(Option::is_some) {
                    self.cancelled.resolve(Ok(()));
                }
            }
            fn pull(self: Rc<Self>) {
                if self.reading.replace(true) {
                    return;
                }
                let next = self.reader.read();
                tokio::task::spawn_local(async move {
                    let next = next.await;
                    self.reading.set(false);
                    match next {
                        Ok(Some(chunk)) => self.each(|c| c.enqueue(chunk.clone())),
                        Ok(None) => {
                            self.each(Controller::close);
                            self.over();
                        }
                        Err(_) => {}
                    }
                });
            }
        }
        let reader = self.get_reader()?;
        let tee = Rc::new(Tee { reader, reading: Cell::new(false), branches: RefCell::default(), cancelled: Deferred::new() });
        let branch = |at: usize| {
            let (pull, cancel) = (tee.clone(), tee.clone());
            let cancel = move |reason: Option<Error>| {
                let left = {
                    let mut branches = cancel.branches.borrow_mut();
                    branches[at] = None;
                    branches.iter().any(Option::is_some)
                };
                if !left {
                    let (all, tee) = (cancel.reader.cancel(reason), cancel.clone());
                    tokio::task::spawn_local(async move { tee.cancelled.resolve(all.await) });
                }
                cancel.cancelled.promise()
            };
            let pull = move |_: &Controller| {
                pull.clone().pull();
                Ok(())
            };
            let mut source = UnderlyingSource::new().pull(pull).cancel_async(cancel);
            source.bytes = self.0.core.bytes;
            let (stream, controller) = Self::with_controller(source);
            tee.branches.borrow_mut()[at] = Some(controller);
            stream
        };
        let both = (branch(0), branch(1));
        let failed = Rc::downgrade(&tee);
        self.0.core.on_failed(move |error| {
            if let Some(tee) = failed.upgrade() {
                tee.each(|c| {
                    c.error(error.clone());
                    Ok(())
                });
                tee.over();
            }
        });
        Ok(both)
    }
    /// Calls `f` if it goes out of everyone's reach before its end.
    pub(crate) fn when_abandoned(&self, f: impl FnOnce() + 'static) {
        *self.0.abandoned.borrow_mut() = Some(Box::new(f));
    }
    /// Its end, everything read before it joined: `readAllBytes`.
    pub(crate) async fn read_all(&self) -> Result<Vec<u8>> {
        let reader = self.get_reader()?;
        let mut all = vec![];
        while let Some(chunk) = reader.read().await? {
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }
}
impl From<&ReadableStream> for Readable {
    fn from(s: &ReadableStream) -> Self {
        s.to_readable()
    }
}

struct ReaderInner {
    stream: ReadableStream,
    id: u64,
}
/// `ReadableStreamDefaultReader`. Clones are the same reader. Dropping it does not release the stream.
#[derive(Clone)]
pub struct Reader(Rc<ReaderInner>);
impl Reader {
    fn core(&self) -> Result<&Rc<Core>> {
        let core = &self.0.stream.0.core;
        if core.reader.get() == self.0.id { Ok(core) } else { Err(invalid_state("The reader is not attached to a stream")) }
    }
    /// `read()`: a chunk, or `None` for `{ done: true }`. It asks at once, awaited or not.
    pub fn read(&self) -> Promise<Result<Option<Bytes>>> {
        self.core().map_or_else(|e| Promise::resolved(Err(e)), Core::read)
    }
    /// `cancel(reason)`: the rest is not wanted.
    pub fn cancel(&self, reason: Option<Error>) -> Promise<Result<()>> {
        self.core().map_or_else(|e| Promise::resolved(Err(e)), |c| c.cancel(reason))
    }
    /// `releaseLock()`: reads that wait fail.
    pub fn release_lock(&self) {
        self.0.stream.0.core.release(self.0.id);
    }
}

/// The chunks of a [`ReadableStream`]: what [`ReadableStream::iter`] gives.
pub struct Chunks {
    reader: Option<Reader>,
    failed: Option<Error>,
    waiting: Option<Promise<Result<Option<Bytes>>>>,
}
impl Chunks {
    fn over(&mut self) {
        if let Some(r) = self.reader.take() {
            r.release_lock();
        }
    }
}
impl Stream for Chunks {
    type Item = Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(e) = self.failed.take() {
            return Poll::Ready(Some(Err(e)));
        }
        let Some(reader) = self.reader.clone() else { return Poll::Ready(None) };
        let next = self.waiting.get_or_insert_with(|| reader.read());
        let Poll::Ready(next) = Pin::new(next).poll(cx) else { return Poll::Pending };
        self.waiting = None;
        if !matches!(next, Ok(Some(_))) {
            self.over();
        }
        Poll::Ready(next.transpose())
    }
}
impl Drop for Chunks {
    fn drop(&mut self) {
        if let Some(r) = &self.reader {
            r.cancel(None).detach();
        }
        self.over();
    }
}
