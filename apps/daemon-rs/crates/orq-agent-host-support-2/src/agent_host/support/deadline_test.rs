//! Port of apps/daemon/src/agent-host/support/deadline.test.ts
use super::*;
use rt::abort::AbortController;
use rt::time::advance;

async fn never() -> Result<i64> {
    std::future::pending().await
}

/// resolves the underlying value when it beats the deadline
#[rt::test]
async fn resolves_the_underlying_value() {
    assert_eq!(with_deadline(async { Ok(7) }, DeadlineOptions::new("probe", 1_000)).await.unwrap(), 7);
}

/// propagates the underlying rejection unchanged
#[rt::test]
async fn propagates_the_underlying_rejection_unchanged() {
    let boom = Error::new("provider refused");
    let refused = boom.clone();
    let error = with_deadline(async move { Err::<(), _>(refused) }, DeadlineOptions::new("probe", 1_000)).await.unwrap_err();
    assert!(error.same(&boom));
}

/// expiry rejects with DeadlineExceededError and runs onTimeout
#[rt::test(paused)]
async fn expiry_rejects_and_runs_on_timeout() {
    let killed = Rc::new(Cell::new(false));
    let kill = killed.clone();
    let pending = with_deadline(never(), DeadlineOptions::new("handshake", 5).on_timeout(move || kill.set(true)));
    advance(5).await;
    let error = pending.await.unwrap_err();
    let expired = error.downcast_ref::<DeadlineExceededError>().expect("a DeadlineExceededError");
    assert_eq!(expired.label, "handshake");
    assert_eq!(expired.timeout_ms, 5);
    assert_eq!(error.message(), "handshake timed out after 5ms");
    assert!(killed.get(), "the child is killed rather than left starting forever");
}

/// a late rejection after expiry does not become an unhandled rejection
#[rt::test(paused)]
async fn a_late_rejection_after_expiry_is_dropped() {
    let unhandled = Rc::new(Cell::new(0));
    let count = unhandled.clone();
    let _listening = rt::tick::on_uncaught(move |_| count.set(count.get() + 1));
    let work: Deferred<Result<()>> = Deferred::new();
    let pending = with_deadline(work.promise(), DeadlineOptions::new("cancel", 5));
    advance(5).await;
    assert!(pending.clone().await.unwrap_err().is::<DeadlineExceededError>());
    work.reject(Error::new("too late"));
    rt::promise::tick().await;
    assert_eq!(unhandled.get(), 0);
    assert!(pending.await.unwrap_err().is::<DeadlineExceededError>());
}

/// a failing onTimeout never replaces the deadline error
#[rt::test(paused)]
async fn a_failing_on_timeout_never_replaces_the_deadline_error() {
    let options = DeadlineOptions { on_timeout: Some(Box::new(|| Err(Error::new("kill failed")))), ..DeadlineOptions::new("interrupt", 5) };
    let pending = with_deadline(never(), options);
    advance(5).await;
    assert!(pending.await.unwrap_err().is::<DeadlineExceededError>());
}

/// an abort signal wins, before and during the wait
#[rt::test]
async fn an_abort_signal_wins_before_and_during_the_wait() {
    let already = AbortController::new();
    already.abort_with(Error::new("host stopping"));
    let error = with_deadline(never(), DeadlineOptions::new("x", 1_000).signal(already.signal())).await.unwrap_err();
    assert_eq!(error.message(), "host stopping");

    let controller = AbortController::new();
    let pending = with_deadline(never(), DeadlineOptions::new("y", 1_000).signal(controller.signal()));
    controller.abort_with(Error::new("shutdown"));
    assert_eq!(pending.await.unwrap_err().message(), "shutdown");
}
