//! Port of apps/daemon/src/abortable.test.ts
use super::*;
use rt::Deferred;
use rt::abort::AbortController;

/// "a wait cancelled before it began ends at once, and the later failure of its promise stays handled"
#[rt::test]
async fn a_wait_cancelled_before_it_began_ends_at_once() {
    let work: Deferred<Result<String>> = Deferred::new();
    let abort = AbortController::new();
    abort.abort();
    let wait = abortable(work.promise(), &abort.signal(), |_| Error::new("cancelled")).await;
    assert_eq!(wait.unwrap_err().message(), "cancelled");
    work.reject(Error::new("the shared work failed"));
}
