//! Eager promises. A JS async call runs synchronously to its first pending `await`, keeps running
//! whether or not anyone awaits it, and can be awaited any number of times.
use crate::error::{Error, Result};
use futures::FutureExt;
use std::cell::RefCell;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

enum State<T> {
    Pending(Vec<Waker>),
    Settled(T),
    /// Its task panicked: there is no value, and whoever awaits it unwinds too.
    Broken,
}

/// A settled-once value any number of readers can await (`T: Clone`). `T` is usually `Result<X>`.
pub struct Promise<T>(Rc<RefCell<State<T>>>);

impl<T> Clone for Promise<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone> Promise<T> {
    pub fn resolved(value: T) -> Self {
        Self(Rc::new(RefCell::new(State::Settled(value))))
    }
    /// The value, once settled.
    pub fn peek(&self) -> Option<T> {
        match &*self.0.borrow() {
            State::Settled(v) => Some(v.clone()),
            State::Pending(_) | State::Broken => None,
        }
    }
    pub fn is_settled(&self) -> bool {
        !matches!(&*self.0.borrow(), State::Pending(_))
    }
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> Promise<T> {
    /// `void promise`: nothing awaits it; it still runs to its end.
    pub fn detach(self) {}
}

impl<T: Clone> Future for Promise<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        match &mut *self.0.borrow_mut() {
            State::Settled(v) => Poll::Ready(v.clone()),
            State::Pending(wakers) => {
                if !wakers.iter().any(|w| w.will_wake(cx.waker())) {
                    wakers.push(cx.waker().clone());
                }
                Poll::Pending
            }
            // The panic itself is reported where it happened, so this one says nothing.
            State::Broken => std::panic::resume_unwind(Box::new("an awaited task panicked")),
        }
    }
}

/// `new Promise(resolve => …)` with the resolver outside. The first settle wins.
pub struct Deferred<T>(Promise<T>);
impl<T> Clone for Deferred<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T: Clone> Default for Deferred<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Clone> Deferred<T> {
    pub fn new() -> Self {
        Self(Promise(Rc::new(RefCell::new(State::Pending(Vec::new())))))
    }
    pub fn promise(&self) -> Promise<T> {
        self.0.clone()
    }
    /// Settles it; false when it already was.
    pub fn resolve(&self, value: T) -> bool {
        self.settle(State::Settled(value))
    }
    fn settle(&self, end: State<T>) -> bool {
        let wakers = {
            let mut state = self.0.0.borrow_mut();
            let State::Pending(wakers) = &mut *state else { return false };
            let wakers = std::mem::take(wakers);
            *state = end;
            wakers
        };
        wakers.into_iter().for_each(Waker::wake);
        true
    }
    pub fn is_settled(&self) -> bool {
        self.0.is_settled()
    }
}
impl<T: Clone> Deferred<Result<T>> {
    pub fn reject(&self, error: Error) -> bool {
        self.resolve(Err(error))
    }
}

/// Starts `fut` NOW: polled once on the caller's stack, the rest on the event loop. A panic of that first poll is the caller's;
/// a later one unwinds whoever awaits the promise.
pub fn spawn<T: Clone + 'static>(fut: impl Future<Output = T> + 'static) -> Promise<T> {
    let deferred = Deferred::new();
    let promise = deferred.promise();
    let mut fut: Pin<Box<dyn Future<Output = T>>> = Box::pin(fut);
    // The first poll's waker is a no-op on purpose: the spawned task polls again at once.
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => {
            deferred.resolve(v);
        }
        Poll::Pending => {
            tokio::task::spawn_local(async move {
                let ended = AssertUnwindSafe(fut).catch_unwind().await;
                deferred.settle(ended.map_or(State::Broken, State::Settled));
            });
        }
    }
    promise
}

/// Lets a queue move on when dropped, so a task that panicked does not hold it.
struct MoveOn(Deferred<()>);
impl Drop for MoveOn {
    fn drop(&mut self) {
        self.0.resolve(());
    }
}
/// Runs `task` after everything queued, whether that failed, panicked or not. The queue moves on once whoever waits for `task` has been told.
/// With nothing queued `task` starts within this call, unlike a JavaScript `.then`: one that clears the slot its caller keeps this promise in
/// yields first.
pub fn enqueue_on<T: Clone + 'static>(queue: &RefCell<Promise<()>>, task: impl Future<Output = T> + 'static) -> Promise<T> {
    let settled = Deferred::new();
    let previous = queue.replace(settled.promise());
    let move_on = MoveOn(settled);
    let run = spawn(async move {
        previous.await;
        task.await
    });
    let ran = run.clone();
    spawn(async move {
        let _ = AssertUnwindSafe(ran).catch_unwind().await;
        drop(move_on);
    })
    .detach();
    run
}

/// `Promise.all`: every future runs at once; the first rejection is returned, the others keep running.
pub async fn all<T: Clone + 'static>(futs: impl IntoIterator<Item = impl Future<Output = Result<T>> + 'static>) -> Result<Vec<T>> {
    let running: Vec<_> = futs.into_iter().map(spawn).collect();
    futures::future::try_join_all(running).await
}
/// Runs `fut` to its end, its failure put in `failed` unless another came first.
async fn noting<T, E>(fut: impl Future<Output = Result<T, E>>, failed: &RefCell<Option<E>>) -> Option<T> {
    match fut.await {
        Ok(value) => Some(value),
        Err(error) => {
            failed.borrow_mut().get_or_insert(error);
            None
        }
    }
}
/// `Promise.all` over futures that borrow, so [`spawn`] cannot take them: all start now, and all run to their end even
/// when one failed (`try_join!` would drop the others). The failure that came first is returned once they did.
pub async fn finish_all<T, E>(futs: impl IntoIterator<Item = impl Future<Output = Result<T, E>>>) -> Result<Vec<T>, E> {
    let failed = RefCell::new(None);
    let done = futures::future::join_all(futs.into_iter().map(|fut| noting(fut, &failed))).await;
    failed.into_inner().map_or_else(|| Ok(done.into_iter().flatten().collect()), Err)
}
macro_rules! finish {
    ($name:ident, $first:ident $(, $rest:ident)+) => {
        /// [`finish_all`] over futures of different types.
        #[allow(non_snake_case, clippy::too_many_arguments)]
        pub async fn $name<$first, $($rest,)+ Failure>(
            $first: impl Future<Output = Result<$first, Failure>>,
            $($rest: impl Future<Output = Result<$rest, Failure>>),+
        ) -> Result<($first, $($rest),+), Failure> {
            let failed = RefCell::new(None);
            let done = futures::join!(noting($first, &failed), $(noting($rest, &failed)),+);
            match (failed.into_inner(), done) {
                (Some(error), _) => Err(error),
                (None, (Some($first), $(Some($rest)),+)) => Ok(($first, $($rest),+)),
                (None, _) => unreachable!("what gave no value failed"),
            }
        }
    };
}
finish!(finish2, A, B);
finish!(finish3, A, B, C);
finish!(finish4, A, B, C, D);
/// `Promise.allSettled`, and `Promise.all` over futures that cannot fail.
pub async fn all_settled<T: Clone + 'static>(futs: impl IntoIterator<Item = impl Future<Output = T> + 'static>) -> Vec<T> {
    let running: Vec<_> = futs.into_iter().map(spawn).collect();
    futures::future::join_all(running).await
}
/// `Promise.race`: the losers keep running. Never settles for an empty list.
pub async fn race<T: Clone + 'static>(futs: impl IntoIterator<Item = impl Future<Output = T> + 'static>) -> T {
    let running: Vec<_> = futs.into_iter().map(spawn).collect();
    if running.is_empty() {
        return futures::future::pending().await;
    }
    futures::future::select_all(running).await.0
}

/// Lets every already-queued task run once (`await Promise.resolve()` / `setImmediate` in tests).
pub async fn tick() {
    tokio::task::yield_now().await;
}

/// Lets settled promises run their course before what comes next, without a look at any socket or timer: where Node
/// runs `setImmediate` and the callbacks of closed handles. In each round every task that is ready takes a step; what
/// takes fewer of them comes first.
pub async fn after_microtasks(rounds: usize) {
    for _ in 0..rounds {
        let mut stepped = false;
        std::future::poll_fn(|cx| {
            if std::mem::replace(&mut stepped, true) {
                return std::task::Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        })
        .await;
    }
}
