//! `LoginThrottle` on its own (TS covers it through the auth routes): the values are those `throttle.ts` answers.
use super::*;
use std::cell::Cell;

fn throttle(max_fails: Option<i64>) -> (LoginThrottle, Rc<Cell<i64>>) {
    let time = Rc::new(Cell::new(1000));
    let now = time.clone();
    (LoginThrottle::new(LoginThrottleOptions { max_fails, now: Some(Rc::new(move || now.get())) }), time)
}

/// One attempt's fan-out counts once, and the window is anchored to its first failure: a guess every second still locks at the ninth.
#[test]
fn a_burst_counts_once() {
    let (throttle, time) = throttle(None);
    let answers: Vec<i64> = (0..9)
        .map(|_| {
            throttle.record_failure("a", false);
            let left = throttle.retry_after_ms("a");
            time.set(time.get() + 1000);
            left
        })
        .collect();
    assert_eq!(answers, [0, 0, 0, 0, 0, 0, 0, 0, 900_000]);
    assert_eq!(throttle.retry_after_ms("b"), 0, "per key");
}

/// The lockout doubles from 15 minutes to a day and stays there, however many follow.
#[test]
fn lockouts_double_up_to_a_day() {
    let (throttle, time) = throttle(Some(2));
    let locks: Vec<i64> = (0..80)
        .map(|_| {
            throttle.record_failure("a", true);
            throttle.record_failure("a", true);
            let left = throttle.retry_after_ms("a");
            time.set(time.get() + left);
            left
        })
        .collect();
    let minutes: Vec<i64> = locks[..8].iter().map(|ms| ms / 60_000).collect();
    assert_eq!(minutes, [15, 30, 60, 120, 240, 480, 960, 1440]);
    assert!(locks[8..].iter().all(|ms| *ms == 86_400_000), "{locks:?}");
}

/// `clear_fails` forgets the count and keeps the strikes; `record_success` forgets both.
#[test]
fn clearing_keeps_the_strikes() {
    let (throttle, time) = throttle(Some(2));
    let lock = || {
        throttle.record_failure("a", true);
        throttle.record_failure("a", true);
        throttle.retry_after_ms("a")
    };
    time.set(time.get() + lock());
    throttle.record_failure("a", true);
    throttle.clear_fails("a");
    throttle.record_failure("a", true);
    assert_eq!(throttle.retry_after_ms("a"), 0, "the count started over");
    throttle.clear_fails("a");
    time.set(time.get() + lock());
    throttle.record_success("a");
    assert_eq!(lock(), 900_000);
}

/// Past 1024 keys a failure drops those neither locked nor recent, and only those.
#[test]
fn stale_keys_are_dropped() {
    let (throttle, time) = throttle(Some(2));
    throttle.record_failure("locked", true);
    throttle.record_failure("locked", true);
    for i in 0..1024 {
        throttle.record_failure(&format!("ip{i}"), true);
    }
    time.set(time.get() + STALE_AFTER_MS + 1);
    throttle.record_failure("new", true);
    let kept: Vec<String> = throttle.state.borrow().keys().cloned().collect();
    assert_eq!(kept, ["locked", "new"]);
}
