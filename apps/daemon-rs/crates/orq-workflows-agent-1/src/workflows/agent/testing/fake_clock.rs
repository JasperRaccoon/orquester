//! Port of apps/daemon/src/workflows/agent/testing/fake-clock.ts
//!
//! A manual [`Clock`] for the agent block's tests (and the engine's / e2e builders'): time moves only when a test says so, so no test
//! sleeps. `drive(work)` runs a scenario to its end by flushing pending promise work and, whenever everything is waiting on a timer,
//! jumping to the next one. It is also `ManualClock` of apps/daemon/src/workflows/testing/fakes.ts, which the TypeScript `FakeClock`
//! extends: orq-workflows-testing-1, which exports it by that name, depends on this crate.
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::date::Date;
use rt::{Deferred, Promise};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct FakeTimer {
    id: u64,
    at: i64,
    f: Box<dyn FnOnce()>,
}

/// `flush()`: lets every pending promise chain run (30 macrotask turns; no wall-clock wait).
pub async fn flush() {
    flush_async_rounds(30).await
}

/// `flush(8)`.
pub async fn flush_async() {
    flush_async_rounds(8).await
}

/// `flush(rounds)`.
pub async fn flush_async_rounds(rounds: usize) {
    for _ in 0..rounds {
        // A `setImmediate` runs once every continuation of a continuation has; here each takes a step of its own.
        rt::promise::after_microtasks(STEPS_PER_ROUND).await;
        rt::promise::tick().await;
    }
}

/// How long a chain of continuations one round runs to its end.
const STEPS_PER_ROUND: usize = 32;

/// [`FakeClock::drive`]'s limits: timer jumps, and 30 days of fake time.
const MAX_STEPS: usize = 100_000;
const MAX_MS: i64 = 30 * 24 * 60 * 60_000;

/// An ISO instant in ms. Panics when it is none.
#[track_caller]
fn instant(text: &str) -> i64 {
    rt::date::parse_ms(text).unwrap_or_else(|| panic!("FakeClock: {text} is no date"))
}

/// The manual clock. Shared as `Rc<FakeClock>`, which is an `Rc<dyn Clock>` too.
pub struct FakeClock {
    ms: Cell<i64>,
    seq: Cell<u64>,
    /// Shared with each timer's `cancel`.
    timers: Rc<RefCell<Vec<FakeTimer>>>,
}

impl FakeClock {
    /// A clock at 2026-09-28T12:00:00.000Z.
    pub fn new() -> Rc<Self> {
        Self::starting_at("2026-09-28T12:00:00.000Z")
    }

    /// A clock at `start`, an ISO instant.
    #[track_caller]
    pub fn starting_at(start: &str) -> Rc<Self> {
        Rc::new(Self { ms: Cell::new(instant(start)), seq: Cell::new(0), timers: Rc::default() })
    }

    /// Resolves after `ms` of fake time, counted from this call.
    pub fn sleep(&self, ms: i64) -> Promise<()> {
        let done = Deferred::new();
        let promise = done.promise();
        self.set_timeout(
            Box::new(move || {
                done.resolve(());
            }),
            ms,
        );
        promise
    }

    /// The machine sleeps for `ms`: the wall clock goes on, no timer does.
    pub fn suspend(&self, ms: i64) {
        self.ms.set(self.ms.get() + ms);
        for timer in self.timers.borrow_mut().iter_mut() {
            timer.at += ms;
        }
    }

    /// Moves time forward by `ms`, firing every timer due on the way (and those they arm within the window), promise chains settling
    /// between them.
    pub async fn advance(&self, ms: i64) {
        let target = self.ms.get() + ms;
        flush().await;
        while self.fire_due(target) {
            flush().await;
        }
        self.ms.set(target);
        flush().await;
    }

    /// [`FakeClock::advance`] without letting any promise chain settle.
    pub fn advance_sync(&self, ms: i64) {
        let target = self.ms.get() + ms;
        while self.fire_due(target) {}
        self.ms.set(target);
    }

    /// Delays (ms from now) of every armed timer, soonest first.
    pub fn pending(&self) -> Vec<i64> {
        let mut delays: Vec<_> = self.timers.borrow().iter().map(|timer| timer.at - self.ms.get()).collect();
        delays.sort();
        delays
    }

    /// Jumps the wall clock without firing anything (a daemon that was down).
    pub fn jump(&self, ms: i64) {
        self.ms.set(self.ms.get() + ms);
    }

    /// [`FakeClock::jump`], to an ISO instant.
    #[track_caller]
    pub fn jump_to(&self, to: &str) {
        self.ms.set(instant(to));
    }

    /// Starts `work` and runs until it settles: flush, and when nothing is left but timers, jump to the next one. Panics (TS throws)
    /// when `work` can never settle (no timer left) or takes more than `MAX_STEPS` jumps or `MAX_MS`. `work` may be an
    /// `rt::Promise` started before.
    pub async fn drive<T: Clone + 'static>(&self, work: impl Future<Output = T> + 'static) -> T {
        let work = rt::spawn(work);
        let start = self.ms.get();
        for step in 0.. {
            flush_async().await;
            if let Some(value) = work.peek() {
                return value;
            }
            let Some(next) = self.next_timer_at() else {
                panic!("FakeClock.drive: the scenario is stuck — nothing pending and no timer left");
            };
            if step >= MAX_STEPS || next - start > MAX_MS {
                break;
            }
            self.fire_due(next);
        }
        panic!("FakeClock.drive: gave up (too many steps or too much fake time)");
    }

    /// When the next timer falls due (`nextTimer()?.at`).
    pub fn next_timer_at(&self) -> Option<i64> {
        self.timers.borrow().iter().map(|timer| timer.at).min()
    }

    /// Moves to the first timer due by `target` (the oldest of those due at once) and fires it; false when there is none.
    fn fire_due(&self, target: i64) -> bool {
        let due = {
            let mut timers = self.timers.borrow_mut();
            let due = (0..timers.len()).filter(|&i| timers[i].at <= target).min_by_key(|&i| (timers[i].at, timers[i].id));
            due.map(|i| timers.remove(i))
        };
        let Some(due) = due else { return false };
        self.ms.set(self.ms.get().max(due.at));
        (due.f)();
        true
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Date {
        Date::from_ms(self.ms.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        let id = self.seq.get() + 1;
        self.seq.set(id);
        self.timers.borrow_mut().push(FakeTimer { id, at: self.ms.get() + ms.max(0), f });
        let timers = Rc::downgrade(&self.timers);
        ClockTimer::new(move || {
            // Dropped outside the borrow: what the callback holds may cancel another timer.
            let cancelled = timers.upgrade().and_then(|timers| {
                let mut timers = timers.borrow_mut();
                let at = timers.iter().position(|timer| timer.id == id)?;
                Some(timers.remove(at))
            });
            drop(cancelled);
        })
    }
}
