//! The one-thread runtime.
use crate::error::{Error, Result};
use std::future::{Future, poll_fn};
use std::panic::PanicHookInfo;
use std::pin::Pin;
use std::sync::{Mutex, Once, PoisonError};
use std::task::Poll;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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
/// Never over within the caller's own turn, however fast `f` is: as in Node, what follows a started call runs before the call's result is seen.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let mut running = tokio::task::spawn_blocking(f);
    let done = match poll_fn(|cx| Poll::Ready(Pin::new(&mut running).poll(cx))).await {
        Poll::Ready(done) => {
            tokio::task::yield_now().await;
            done
        }
        Poll::Pending => {
            // The poll above registered the waker. Polling again in this turn would find an `f` that ended since.
            let mut turn_over = false;
            poll_fn(|cx| match std::mem::replace(&mut turn_over, true) {
                true => Pin::new(&mut running).poll(cx),
                false => Poll::Pending,
            })
            .await
        }
    };
    match done {
        Ok(r) => r,
        Err(e) => Err(Error::new(format!("background task failed: {e}"))),
    }
}

/// Every panic from this call on, of any thread, as one text with its place. The report on stderr stays.
/// The hook only queues it: code that panicked may hold what a logger needs, and a panic inside the hook would end the process.
pub fn panics() -> UnboundedReceiver<String> {
    static HOOK: Once = Once::new();
    static READERS: Mutex<Vec<UnboundedSender<String>>> = Mutex::new(Vec::new());
    HOOK.call_once(|| {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            report(panic);
            let text = panic_text(panic);
            READERS.lock().unwrap_or_else(PoisonError::into_inner).retain(|reader| reader.send(text.clone()).is_ok());
        }));
    });
    let (reader, panics) = unbounded_channel();
    READERS.lock().unwrap_or_else(PoisonError::into_inner).push(reader);
    panics
}
fn panic_text(panic: &PanicHookInfo<'_>) -> String {
    let payload = panic.payload();
    let message = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    let place = panic.location().map(|at| format!(" at {at}")).unwrap_or_default();
    format!("panicked{place}: {}", message.unwrap_or("no message"))
}
