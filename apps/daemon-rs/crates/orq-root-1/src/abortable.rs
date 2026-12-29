//! Port of apps/daemon/src/abortable.ts
use futures::future::{Either, select};
use rt::abort::AbortSignal;
use rt::{Error, Promise, Result};
use std::pin::pin;

/// `promise`, or `cancelled()` as soon as `signal` aborts; the work behind `promise` goes on, and how it ends is not reported.
pub async fn abortable<T: Clone + 'static>(promise: Promise<Result<T>>, signal: &AbortSignal, cancelled: impl FnOnce(Error) -> Error) -> Result<T> {
    match select(pin!(signal.wait()), promise).await {
        Either::Left((reason, _)) => Err(cancelled(reason)),
        Either::Right((outcome, _)) => outcome,
    }
}

#[cfg(test)]
#[path = "abortable_test.rs"]
mod abortable_test;
