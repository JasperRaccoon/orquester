//! Port of apps/daemon/src/workflows/clock.ts
use super::contracts::{Clock, ClockTimer};
use rt::date::Date;
use std::cell::RefCell;
use std::rc::Rc;

thread_local!(static MOCKED_CLOCK: RefCell<Option<Rc<dyn Clock>>> = const { RefCell::new(None) });

fn mocked_clock() -> Option<Rc<dyn Clock>> {
    MOCKED_CLOCK.with_borrow(Clone::clone)
}

struct RealClock;
impl Clock for RealClock {
    fn now(&self) -> Date {
        match mocked_clock() {
            Some(clock) => clock.now(),
            None => Date::now(),
        }
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        match mocked_clock() {
            Some(clock) => clock.set_timeout(f, ms),
            None => rt::time::set_timeout(ms.clamp(0, i64::from(i32::MAX)), f).unref().into(),
        }
    }
}

/// TS `realClock`: the wall clock and real timers, which do not keep the daemon alive.
pub fn real_clock() -> Rc<dyn Clock> {
    Rc::new(RealClock)
}

/// [`real_clock`] is mocked until this is dropped ([`mock_real_clock`]).
#[must_use]
pub struct RealClockGuard(());
impl Drop for RealClockGuard {
    fn drop(&mut self) {
        let mocked = MOCKED_CLOCK.take();
        drop(mocked);
    }
}

/// A test's `t.mock.method(realClock, "now" | "setTimeout", …)`: every [`real_clock`] of this thread, one handed out before too, is `clock` until
/// the guard is dropped.
pub fn mock_real_clock(clock: Rc<dyn Clock>) -> RealClockGuard {
    let _old = MOCKED_CLOCK.replace(Some(clock));
    RealClockGuard(())
}
