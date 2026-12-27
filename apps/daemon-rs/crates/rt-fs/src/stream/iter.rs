//! `for await (const chunk of readable)`.
use super::core::{AUTO_DESTROY, Core, ENDING, Ev};
use super::pipeline::{FinishedOptions, eos};
use super::{Bytes, Readable};
use futures::Stream as FutureStream;
use rt_core::events::Subscription;
use rt_core::{Error, Result};
use std::cell::RefCell;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// How the stream ended, once it did.
#[derive(Default)]
struct Shared {
    over: Option<Option<Error>>,
    waker: Option<Waker>,
}
impl Shared {
    fn wake(shared: &Rc<RefCell<Self>>) {
        let waker = shared.borrow_mut().waker.take();
        if let Some(w) = waker {
            w.wake();
        }
    }
}

struct Running {
    readable: Subscription,
    cleanup: Rc<dyn Fn()>,
}

/// The chunks of a `Readable`, then `None`; an error is the last item. Also a `futures::Stream`.
pub struct ReadableIterator {
    stream: Readable,
    destroy_on_return: bool,
    shared: Rc<RefCell<Shared>>,
    /// Set by the first `next()`, taken once the iteration is over.
    running: Option<Running>,
    done: bool,
}

impl ReadableIterator {
    pub(crate) fn new(stream: Readable, destroy_on_return: bool) -> Self {
        Self { stream, destroy_on_return, shared: Rc::default(), running: None, done: false }
    }
    /// The stream being read.
    pub fn stream(&self) -> &Readable {
        &self.stream
    }
    /// The next chunk: everything buffered so far.
    pub async fn next(&mut self) -> Option<Result<Bytes>> {
        futures::future::poll_fn(|cx| self.poll_chunk(cx)).await
    }
    fn start(&self) -> Running {
        let core = self.stream.core();
        let shared = self.shared.clone();
        let readable = core.on(Ev::Readable, move |_| Shared::wake(&shared));
        let shared = self.shared.clone();
        let options = FinishedOptions { writable: Some(false), ..Default::default() };
        let cleanup = eos(
            core,
            &options,
            Box::new(move |err| {
                shared.borrow_mut().over = Some(err);
                Shared::wake(&shared);
            }),
        );
        Running { readable, cleanup }
    }
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes>>> {
        if self.done {
            return Poll::Ready(None);
        }
        if self.running.is_none() {
            self.running = Some(self.start());
        }
        let core: Rc<Core> = self.stream.core().clone();
        if !core.destroyed()
            && let Some(chunk) = core.read(None)
        {
            return Poll::Ready(Some(Ok(chunk)));
        }
        let over = self.shared.borrow().over.clone();
        match over {
            Some(error) => {
                self.finish(Some(error.clone()));
                Poll::Ready(error.map(Err))
            }
            None => {
                self.shared.borrow_mut().waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
    /// The generator's `finally`. `over`: `None` when the loop was left early.
    fn finish(&mut self, over: Option<Option<Error>>) {
        self.done = true;
        let Some(running) = self.running.take() else { return };
        let core = self.stream.core();
        let clean = matches!(&over, Some(None));
        let half_open = clean && core.w.is_some() && core.allow_half_open.get() && core.writable() == Some(true) && !core.w.as_ref().is_some_and(|w| w.f.has(ENDING));
        let failed = matches!(&over, Some(Some(_)));
        let auto_destroy = core.r.as_ref().is_some_and(|r| r.f.has(AUTO_DESTROY));
        if (failed || self.destroy_on_return) && (over.is_none() || auto_destroy) && !half_open {
            core.destroyer(None);
        } else {
            running.readable.off();
            (running.cleanup)();
        }
    }
}
impl Drop for ReadableIterator {
    fn drop(&mut self) {
        if !self.done {
            self.finish(None);
        }
    }
}
impl FutureStream for ReadableIterator {
    type Item = Result<Bytes>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().poll_chunk(cx)
    }
}
