//! `Readable.from` and `Readable.fromWeb`.
use super::{Bytes, Callback, IntoChunk, Readable, ReadableOptions};
use futures::{FutureExt, Stream, StreamExt};
use rt_core::abort::AbortSignal;
use rt_core::{Result, next_tick, spawn};
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::pin::Pin;
use std::rc::Rc;
use tokio::sync::Notify;

/// The options of `Readable.from`. By default it counts chunks and buffers one.
#[derive(Clone, Default)]
pub struct FromOptions {
    /// `objectMode: false`: empty chunks are dropped, and lengths count bytes.
    pub bytes: bool,
    pub high_water_mark: Option<usize>,
    pub signal: Option<AbortSignal>,
}
impl FromOptions {
    fn readable(self) -> ReadableOptions {
        ReadableOptions {
            object_mode: !self.bytes,
            high_water_mark: Some(self.high_water_mark.unwrap_or(1)),
            signal: self.signal,
            ..Default::default()
        }
    }
}

type Chunks = Pin<Box<dyn Stream<Item = Result<Bytes>>>>;

enum State {
    Idle(Chunks),
    /// Waiting for the iterator's next chunk, or pushing one.
    Busy,
    Over,
}
/// An asynchronous source being read into a stream.
pub(super) struct Source {
    state: RefCell<State>,
    /// Drop the source at once on destroy, instead of waiting for the chunk it is working on.
    cancel: Option<Notify>,
    /// What to call once the source is gone.
    on_over: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl Source {
    pub fn new(chunks: impl Stream<Item = Result<Bytes>> + 'static, cancel: bool) -> Rc<Self> {
        Rc::new(Self { state: RefCell::new(State::Idle(Box::pin(chunks))), cancel: cancel.then(Notify::new), on_over: RefCell::default() })
    }
    fn over(&self) {
        *self.state.borrow_mut() = State::Over;
        let f = self.on_over.borrow_mut().take();
        if let Some(f) = f {
            f();
        }
    }
    /// `_read`.
    pub fn read(self: &Rc<Self>, stream: &Readable) {
        let Some(chunks) = self.take() else { return };
        let (this, stream) = (self.clone(), stream.clone());
        spawn(async move {
            if let Err(panic) = AssertUnwindSafe(this.run(chunks, &stream)).catch_unwind().await {
                // The source is gone with its panic, and gives no end.
                this.over();
                stream.destroy();
                resume_unwind(panic);
            }
        })
        .detach();
    }
    fn take(&self) -> Option<Chunks> {
        let mut state = self.state.borrow_mut();
        match std::mem::replace(&mut *state, State::Busy) {
            State::Idle(chunks) => Some(chunks),
            State::Busy => None,
            State::Over => {
                *state = State::Over;
                None
            }
        }
    }
    async fn next(&self, chunks: &mut Chunks) -> Option<Result<Bytes>> {
        match &self.cancel {
            None => chunks.next().await,
            Some(stop) => tokio::select! {
                biased;
                () = stop.notified() => None,
                chunk = chunks.next() => chunk,
            },
        }
    }
    async fn run(self: &Rc<Self>, mut chunks: Chunks, stream: &Readable) {
        loop {
            let next = self.next(&mut chunks).await;
            let chunk = match next {
                Some(Ok(chunk)) if !stream.destroyed() => chunk,
                other => {
                    drop(chunks);
                    self.over();
                    match other {
                        Some(Err(e)) => stream.destroy_with(e),
                        _ if !stream.destroyed() => stream.push_eof(),
                        _ => {}
                    }
                    return;
                }
            };
            // Given back before pushing: `push` may ask for more at once.
            *self.state.borrow_mut() = State::Idle(chunks);
            if !stream.push(chunk) {
                return;
            }
            match self.take() {
                Some(back) => chunks = back,
                None => return,
            }
        }
    }
    /// `_destroy`: `done` runs once the source is dropped.
    pub fn stop(&self, done: impl FnOnce() + 'static) {
        let state = std::mem::replace(&mut *self.state.borrow_mut(), State::Over);
        match state {
            State::Idle(chunks) => {
                drop(chunks);
                done();
            }
            State::Over => done(),
            State::Busy => {
                *self.on_over.borrow_mut() = Some(Box::new(done));
                if let Some(stop) = &self.cancel {
                    stop.notify_one();
                }
            }
        }
    }
}

impl Readable {
    /// `Readable.from([a, b])`: the chunks of an array or any iterator, each as one chunk.
    pub fn from_chunks<C: IntoChunk>(chunks: impl IntoIterator<Item = C, IntoIter: 'static>) -> Self {
        Self::from_chunks_with(chunks, FromOptions::default())
    }
    /// `Readable.from(iterable, options)`.
    pub fn from_chunks_with<C: IntoChunk>(chunks: impl IntoIterator<Item = C, IntoIter: 'static>, options: FromOptions) -> Self {
        let mut chunks = chunks.into_iter();
        Self::from_results(std::iter::from_fn(move || chunks.next().map(|c| Ok(c.into_chunk()))), options)
    }
    /// `Readable.from(generator())` for a synchronous generator that may throw.
    pub fn from_results(chunks: impl Iterator<Item = Result<Bytes>> + 'static, options: FromOptions) -> Self {
        let chunks = RefCell::new(chunks);
        let reading = Rc::new(Cell::new(false));
        Self::new(options.readable().read(move |this, _| {
            if reading.replace(true) {
                return;
            }
            loop {
                let next = chunks.borrow_mut().next();
                match next {
                    None => {
                        this.push_eof();
                        return;
                    }
                    Some(Err(e)) => {
                        this.destroy_with(e);
                        return;
                    }
                    Some(Ok(chunk)) => {
                        if !this.push(chunk) {
                            reading.set(false);
                            return;
                        }
                    }
                }
            }
        }).destroy(|_, error, done| next_tick(move || done.call(error))))
    }
    /// `Readable.from(asyncIterable)`: an async generator (see `stream::generator`) or any `futures::Stream`.
    /// An error it yields destroys the stream with that error.
    pub fn from_stream(chunks: impl Stream<Item = Result<Bytes>> + 'static) -> Self {
        Self::from_stream_with(chunks, FromOptions::default())
    }
    /// `Readable.from(asyncIterable, options)`.
    pub fn from_stream_with(chunks: impl Stream<Item = Result<Bytes>> + 'static, options: FromOptions) -> Self {
        let source = Source::new(chunks, false);
        let stopped = source.clone();
        Self::new(options.readable().read(move |this, _| source.read(this)).destroy(move |_, error, done: Callback| {
            stopped.stop(move || next_tick(move || done.call(error)));
        }))
    }
    /// `Readable.fromWeb(response.body)`: a byte stream with the default buffer.
    pub fn from_web(chunks: impl Stream<Item = Result<Bytes>> + 'static) -> Self {
        Self::from_stream_with(chunks, FromOptions { bytes: true, high_water_mark: Some(super::core::DEFAULT_HWM), signal: None })
    }
}
