//! The one-thread runtime.
use crate::error::{Error, Result};
use std::future::Future;

/// Runs `fut` as the process's event loop.
pub fn run<T>(fut: impl Future<Output = T>) -> T {
    build(false).block_on(async move { tokio::task::LocalSet::new().run_until(fut).await })
}

/// The body of `#[rt::test]`; `paused` starts with tokio's clock stopped (`mock.timers`).
pub fn run_test<T>(paused: bool, fut: impl Future<Output = T>) -> T {
    build(paused).block_on(async move { tokio::task::LocalSet::new().run_until(fut).await })
}

fn build(paused: bool) -> tokio::runtime::Runtime {
    let mut b = tokio::runtime::Builder::new_current_thread();
    b.enable_all().start_paused(paused);
    b.build().expect("tokio runtime")
}

/// Runs `f` off the event loop (the libuv pool, a worker thread). A panic there is an error here.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => Err(Error::new(format!("background task failed: {e}"))),
    }
}
