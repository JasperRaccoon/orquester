//! Timers. `now_ms` follows the paused clock in tests, so injected `Date.now` defaults agree with timers.
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

thread_local!(static EPOCH: Cell<Option<(Instant, i64)>> = const { Cell::new(None) });

fn system_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// `Date.now()`.
pub fn now_ms() -> i64 {
    match EPOCH.get() {
        Some((at, base)) if tokio::runtime::Handle::try_current().is_ok() => base + at.elapsed().as_millis() as i64,
        _ => system_ms() as i64,
    }
}
/// `mock.timers.enable({ now })` in a paused test: `now_ms` starts at `now` and moves with `advance`.
pub fn mock_now(now: i64) {
    EPOCH.set(Some((Instant::now(), now)));
}
/// `mock.timers.tick(ms)`: fires what falls due, in order, and lets it run.
pub async fn advance(ms: u64) {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(ms)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}
/// `performance.now()` differences. Follows the paused clock in tests, as the timers do.
pub fn monotonic_ms() -> f64 {
    if let Some(now) = MONOTONIC.with_borrow(Clone::clone) {
        return now();
    }
    thread_local!(static START: Instant = Instant::now());
    START.with(|s| s.elapsed().as_secs_f64() * 1000.0)
}

thread_local!(static MONOTONIC: std::cell::RefCell<Option<Rc<dyn Fn() -> f64>>> = const { std::cell::RefCell::new(None) });
/// The clock is mocked until this is dropped ([`mock_monotonic`]).
#[must_use]
pub struct MonotonicGuard(());
impl Drop for MonotonicGuard {
    fn drop(&mut self) {
        let mocked = MONOTONIC.take();
        drop(mocked);
    }
}
/// A test's `performance.now = f`: [`monotonic_ms`] on this thread answers `f()` until the guard is dropped.
pub fn mock_monotonic(f: impl Fn() -> f64 + 'static) -> MonotonicGuard {
    MONOTONIC.set(Some(Rc::new(f)));
    MonotonicGuard(())
}

/// Node clamps a delay below 1 (or past 2^31-1, or NaN) to 1 ms.
fn delay(ms: i64) -> Duration {
    Duration::from_millis(if (1..=i32::MAX as i64).contains(&ms) { ms as u64 } else { 1 })
}

pub async fn sleep(ms: i64) {
    tokio::time::sleep(delay(ms)).await;
}

/// A running timer. Dropping it does NOT clear it, as in JS.
#[derive(Clone)]
pub struct Timer {
    live: Rc<Cell<bool>>,
    task: Rc<tokio::task::AbortHandle>,
}
impl Timer {
    /// `clearTimeout` / `clearInterval`. Safe from inside its own callback.
    pub fn clear(&self) {
        if self.live.replace(false) {
            self.task.abort();
        }
    }
    /// Whether it can still fire.
    pub fn is_live(&self) -> bool {
        self.live.get()
    }
    /// The process here exits explicitly, so this only records the intent.
    pub fn unref(self) -> Self {
        self
    }
}

pub fn set_timeout(ms: i64, f: impl FnOnce() + 'static) -> Timer {
    let live = Rc::new(Cell::new(true));
    let flag = live.clone();
    let at = Instant::now() + delay(ms);
    let task = tokio::task::spawn_local(async move {
        tokio::time::sleep_until(at).await;
        // Not live once it fires: `clear()` from inside `f` must not abort the task running `f`.
        if flag.replace(false) {
            f();
        }
    });
    Timer { live, task: Rc::new(task.abort_handle()) }
}

pub fn set_interval(ms: i64, mut f: impl FnMut() + 'static) -> Timer {
    let live = Rc::new(Cell::new(true));
    let flag = live.clone();
    let every = delay(ms);
    let mut at = Instant::now() + every;
    let task = tokio::task::spawn_local(async move {
        while flag.get() {
            tokio::time::sleep_until(at).await;
            if !flag.get() {
                break;
            }
            f();
            at = Instant::now() + every;
        }
    });
    Timer { live, task: Rc::new(task.abort_handle()) }
}

/// `Some(value)`, or `None` when `ms` passed first. The future is dropped then: pass a `Promise` to keep it running.
pub async fn timeout<T>(ms: i64, fut: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(delay(ms), fut).await.ok()
}

#[cfg(test)]
mod monotonic_tests {
    use super::*;

    #[test]
    fn a_mocked_monotonic_clock_lasts_until_its_guard_drops() {
        let checks = Cell::new(0);
        let guard = mock_monotonic(move || {
            checks.set(checks.get() + 1);
            f64::from(checks.get() / 2) * 40.0 + 1e9
        });
        assert_eq!([monotonic_ms(), monotonic_ms(), monotonic_ms()].map(|at| at - 1e9), [0.0, 40.0, 40.0]);
        drop(guard);
        assert!(monotonic_ms() < 1e9);
    }
}
