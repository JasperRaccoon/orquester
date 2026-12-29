//! `util.ts` has no test file of its own; these hold what its callers count on.
use super::*;
use rt::Error;
use rt::abort::AbortController;
use rt::promise::tick;
use rt::time::{mock_now, now_ms};
use std::cell::Cell;

/// The permit goes round in the order of the calls, past one that gave up, and is free again after the last.
#[rt::test(paused)]
async fn the_mutex_is_fifo_and_a_dropped_caller_leaves_the_queue() {
    let (mutex, order) = (Mutex::new(), Rc::new(RefCell::new(vec![])));
    let gate = Deferred::<()>::new();
    let caller = |name: &'static str, until: rt::Promise<()>| {
        let order = order.clone();
        mutex.run(move || async move {
            order.borrow_mut().push(name);
            until.await;
        })
    };
    let done = rt::Promise::resolved(());
    let first = rt::spawn(caller("first", gate.promise()));
    let gone = caller("gone", done.clone());
    let second = rt::spawn(caller("second", done.clone()));
    let third = rt::spawn(caller("third", done));
    drop(gone);
    tick().await;
    assert_eq!(*order.borrow(), ["first"]);
    assert!(mutex.busy());
    gate.resolve(());
    first.await;
    second.await;
    third.await;
    assert_eq!(*order.borrow(), ["first", "second", "third"]);
    assert!(!mutex.busy());
}

/// An abort ends the sleep early, and one from before it skips it.
#[rt::test(paused)]
async fn a_delay_ends_at_its_time_or_at_the_abort() {
    mock_now(0);
    let abort = AbortController::new();
    let signal = abort.signal();
    delay(1_000, Some(&signal)).await;
    assert_eq!(now_ms(), 1_000);
    rt::time::set_timeout(50, move || abort.abort());
    delay(1_000, Some(&signal)).await;
    delay(1_000, Some(&signal)).await;
    assert_eq!(now_ms(), 1_050);
}

/// Every item is worked on, in order, at most `limit` at once, whether or not others fail.
#[rt::test(paused)]
async fn for_each_limited_works_on_every_item_within_its_limit() {
    let (seen, live, peak) = (RefCell::new(vec![]), Cell::new(0), Cell::new(0));
    for_each_limited(1..=5, 2, |item| {
        let (seen, live, peak) = (&seen, &live, &peak);
        async move {
            seen.borrow_mut().push(item);
            live.set(live.get() + 1);
            peak.set(peak.get().max(live.get()));
            sleep(10).await;
            live.set(live.get() - 1);
            if item == 2 { Err(Error::new("no")) } else { Ok(()) }
        }
    })
    .await;
    assert_eq!((seen.into_inner(), peak.get()), (vec![1, 2, 3, 4, 5], 2));
}

/// Doubles up to the cap, for any attempt.
#[test]
fn backoff_doubles_up_to_its_cap() {
    assert_eq!([0, 1, 4, 5, 5_000].map(|attempt| backoff_ms(attempt, 250, 5_000)), [250, 500, 4_000, 5_000, 5_000]);
}
