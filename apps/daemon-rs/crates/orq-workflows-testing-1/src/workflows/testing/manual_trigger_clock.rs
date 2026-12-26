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
        let mut delays: Vec<_> = self.timers.borrow().iter().map(|timer| timer.at - self.current.get()).collect();
        delays.sort();
        delays
    }

    /// Moves time to `to` (an ISO instant) WITHOUT running timers (a wall-clock jump while the process slept).
    #[track_caller]
    pub fn jump(&self, to: &str) {
        self.current.set(instant(to));
    }

    /// Moves time forward by `ms`, running every timer that comes due on the way, in order (a timer armed by one that ran is run too when it
    /// falls inside the window). Returns how many ran.
    pub fn advance(&self, ms: i64) -> usize {
        let end = self.current.get() + ms;
        let mut ran = 0;
        while let Some(due) = self.take_due(end) {
            self.current.set(self.current.get().max(due.at));
            (due.f)();
            ran += 1;
        }
        self.current.set(end);
        ran
    }

    /// The first timer due by `end`, no longer armed.
    fn take_due(&self, end: i64) -> Option<ManualTimer> {
        let mut timers = self.timers.borrow_mut();
        let (index, _) = timers.iter().enumerate().filter(|(_, timer)| timer.at <= end).min_by_key(|(_, timer)| (timer.at, timer.id))?;
        Some(timers.remove(index))
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Date {
        Date::from_ms(self.current.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        let id = self.seq.get() + 1;
        self.seq.set(id);
        self.timers.borrow_mut().push(ManualTimer { id, at: self.current.get() + ms.max(0), f });
        let timers = self.timers.clone();
        ClockTimer::new(move || {
            let index = timers.borrow().iter().position(|timer| timer.id == id);
            // Dropped outside the borrow.
            let _cancelled = index.map(|index| timers.borrow_mut().remove(index));
        })
    }
}
