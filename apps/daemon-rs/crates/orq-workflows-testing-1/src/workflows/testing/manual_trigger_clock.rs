//! Port of apps/daemon/src/workflows/testing/manual-trigger-clock.ts
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::date::Date;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct ManualTimer {
    id: u64,
    at: i64,
    f: Box<dyn FnOnce()>,
}

/// A clock whose time only moves when a test says so. Shared as `Rc<ManualClock>`, which is an `Rc<dyn Clock>` too.
pub struct ManualClock {
    current: Cell<i64>,
    seq: Cell<u64>,
    /// Shared with each timer's `cancel`.
    timers: Rc<RefCell<Vec<ManualTimer>>>,
}

/// An ISO instant in ms. Panics when it is none.
#[track_caller]
fn instant(text: &str) -> i64 {
    rt::date::parse_ms(text).unwrap_or_else(|| panic!("ManualClock: {text} is no date"))
}

impl ManualClock {
    /// A clock at `start`, an ISO instant.
    #[track_caller]
    pub fn new(start: &str) -> Rc<Self> {
        Rc::new(Self { current: Cell::new(instant(start)), seq: Cell::new(0), timers: Rc::default() })
    }

    /// Delays (ms from now) of every armed timer, soonest first.
    pub fn pending(&self) -> Vec<i64> {
        todo!()
    }

    /// Moves time to `to` (an ISO instant) WITHOUT running timers (a wall-clock jump while the process slept).
    #[track_caller]
    pub fn jump(&self, to: &str) {
        self.current.set(instant(to));
    }

    /// Moves time forward by `ms`, running every timer that comes due on the way, in order (a timer armed by one that ran is run too when it
    /// falls inside the window). Returns how many ran.
    pub fn advance(&self, ms: i64) -> usize {
        todo!()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Date {
        Date::from_ms(self.current.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        todo!()
    }
}
