//! `async function*`: a body that produces values as they are asked for.
use futures::Stream;
use rt_core::{LocalBoxFuture, Result};
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

/// `yield`, inside [`generator`].
pub struct Yielder<T>(Rc<RefCell<Option<T>>>);
impl<T> Clone for Yielder<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> Yielder<T> {
    /// `yield value`: resumes when the consumer asks for the next one.
    pub async fn put(&self, value: T) {
        *self.0.borrow_mut() = Some(value);
        let mut given = false;
        futures::future::poll_fn(|_| if std::mem::replace(&mut given, true) { Poll::Ready(()) } else { Poll::Pending }).await;
    }
}

/// An async generator object: a `futures::Stream` of `Result<T>` that ends after the first error.
pub struct Generator<T> {
    slot: Rc<RefCell<Option<T>>>,
    body: Option<LocalBoxFuture<'static, Result<()>>>,
}
/// `async function* () { … }`: `generator(|out| async move { out.put(a).await; … Ok(()) })`.
/// Nothing runs until the first `next()`; dropping it stops the body where it is, as `return()` does.
pub fn generator<T, F>(body: impl FnOnce(Yielder<T>) -> F) -> Generator<T>
where
    F: Future<Output = Result<()>> + 'static,
{
    let slot = Rc::new(RefCell::new(None));
    Generator { slot: slot.clone(), body: Some(Box::pin(body(Yielder(slot)))) }
}
impl<T> Generator<T> {
    /// `generator.next()`: `None` is `done: true`.
    pub async fn next(&mut self) -> Option<Result<T>> {
        futures::future::poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }
}
impl<T> Stream for Generator<T> {
    type Item = Result<T>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<T>>> {
        let this = self.get_mut();
        let Some(body) = &mut this.body else { return Poll::Ready(None) };
        let state = body.as_mut().poll(cx);
        // A value put and then abandoned (its `put` dropped) is still a value.
        if let Some(value) = this.slot.borrow_mut().take() {
            return Poll::Ready(Some(Ok(value)));
        }
        match state {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                this.body = None;
                Poll::Ready(result.err().map(Err))
            }
        }
    }
}
