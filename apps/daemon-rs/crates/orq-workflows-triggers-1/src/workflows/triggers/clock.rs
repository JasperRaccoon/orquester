//! Port of apps/daemon/src/workflows/triggers/clock.ts
//!
//! Wall clock for workflow triggers; timers do not keep the daemon alive.
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::date::Date;
use std::cell::RefCell;
use std::rc::Rc;

thread_local!(static MOCKED: RefCell<Option<Rc<dyn Clock>>> = const { RefCell::new(None) });

struct SystemTriggerClock;
impl Clock for SystemTriggerClock {
    fn now(&self) -> Date {
        match mocked() {
            Some(clock) => clock.now(),
            None => Date::now(),
        }
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        match mocked() {
            Some(clock) => clock.set_timeout(f, ms),
            None => rt::time::set_timeout(ms.max(0), f).unref().into(),
        }
    }
}

fn mocked() -> Option<Rc<dyn Clock>> {
    MOCKED.with_borrow(Clone::clone)
}

/// TS's `systemTriggerClock`: the wall clock, with unref'd timers.
pub fn system_trigger_clock() -> Rc<dyn Clock> {
    Rc::new(SystemTriggerClock)
}

/// [`system_trigger_clock`] is mocked until this is dropped ([`mock_system_trigger_clock`]).
#[must_use]
pub struct SystemTriggerClockGuard(());
impl Drop for SystemTriggerClockGuard {
    fn drop(&mut self) {
        let mocked = MOCKED.take();
        drop(mocked);
    }
}

/// A test's `t.mock.method(systemTriggerClock, "now" | "setTimeout", …)`: every [`system_trigger_clock`] of this thread, one handed out before
/// too, is `clock` until the guard is dropped.
pub fn mock_system_trigger_clock(clock: Rc<dyn Clock>) -> SystemTriggerClockGuard {
    let _old = MOCKED.replace(Some(clock));
    SystemTriggerClockGuard(())
}
