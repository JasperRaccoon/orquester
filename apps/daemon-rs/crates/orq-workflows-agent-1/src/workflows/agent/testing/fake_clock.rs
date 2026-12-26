//! Port of apps/daemon/src/workflows/agent/testing/fake-clock.ts
//!
//! A manual [`Clock`] for the agent block's tests (and the engine's / e2e builders'): time moves only when a test says so, so no test
//! sleeps. `drive(work)` runs a scenario to its end by flushing pending promise work and, whenever everything is waiting on a timer,
//! jumping to the next one.
use orq_workflows_1::workflows::contracts::{Clock, ClockTimer};
use rt::Promise;
use rt::date::Date;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct FakeTimer {
    id: u64,
    at: i64,
    f: Box<dyn FnOnce()>,
}

/// `flushAsync()`: let every queued promise continuation run (8 macrotask turns; no time passes).
pub async fn flush_async() {
    flush_async_rounds(8).await
}

/// `flushAsync(rounds)`.
pub async fn flush_async_rounds(rounds: usize) {
    todo!()
}

/// [`FakeClock::drive_with`]'s limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveOptions {
    /// Timer jumps.
    pub max_steps: usize,
    /// Fake time.
    pub max_ms: i64,
}
impl Default for DriveOptions {
    /// 100,000 jumps, 30 days.
    fn default() -> Self {
        Self { max_steps: 100_000, max_ms: 30 * 24 * 60 * 60_000 }
    }
}

/// The manual clock. Shared as `Rc<FakeClock>`, which is an `Rc<dyn Clock>` too.
pub struct FakeClock {
    ms: Cell<i64>,
    seq: Cell<u64>,
    /// Behind an `Rc`: a timer's `cancel` outlives the borrow of the clock.
    timers: Rc<RefCell<Vec<FakeTimer>>>,
}

impl FakeClock {
    /// A clock at 2026-09-28T12:00:00.000Z.
    pub fn new() -> Rc<Self> {
        Self::starting_at("2026-09-28T12:00:00.000Z")
    }

    /// A clock at `start`, an ISO instant.
    pub fn starting_at(start: &str) -> Rc<Self> {
        let ms = rt::date::parse_ms(start).unwrap_or_else(|| panic!("FakeClock: {start} is no date"));
        Rc::new(Self { ms: Cell::new(ms), seq: Cell::new(0), timers: Rc::default() })
    }

    /// Resolves after `ms` of fake time, counted from this call.
    pub fn sleep(&self, ms: i64) -> Promise<()> {
        todo!()
    }

    /// Moves time forward by `ms`, firing every timer that falls due, in order.
    pub async fn advance(&self, ms: i64) {
        todo!()
    }

    /// Starts `work` and runs until it settles: flush, and when nothing is left but timers, jump to the next one. Panics (TS throws)
    /// when `work` can never settle (no timer left) or takes more than [`DriveOptions::default`] allows. `work` may be an
    /// `rt::Promise` started before.
    pub async fn drive<T: Clone + 'static>(&self, work: impl Future<Output = T> + 'static) -> T {
        self.drive_with(work, DriveOptions::default()).await
    }

    /// [`FakeClock::drive`] with other limits.
    pub async fn drive_with<T: Clone + 'static>(&self, work: impl Future<Output = T> + 'static, opts: DriveOptions) -> T {
        todo!()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Date {
        Date::from_ms(self.ms.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        todo!()
    }
}
