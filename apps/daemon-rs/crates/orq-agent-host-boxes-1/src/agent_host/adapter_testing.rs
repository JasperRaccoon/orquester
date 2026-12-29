//! Fakes of the seams of [`super::adapter`] for the adapters' tests. Nothing here is used at runtime.
use super::adapter::{AdapterContext, AdapterLogger, Clock, IdGen, LogDetail};
use rt::Env;
use rt::abort::AbortSignal;
use rt::date::Date;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A logger that says nothing.
pub struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

/// Keeps the message of each warning.
#[derive(Default)]
pub struct Warnings(pub RefCell<Vec<String>>);
impl AdapterLogger for Warnings {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

/// A clock that stands still, its ISO stamp told apart from its epoch time (0).
pub struct FixedClock(pub &'static str);
impl Clock for FixedClock {
    fn now(&self) -> Date {
        Date::from_ms(0)
    }
    fn now_iso(&self) -> String {
        self.0.to_owned()
    }
}

/// A clock that moves only when told. The timers have their own (the runtime's paused clock).
#[derive(Debug)]
pub struct TestClock {
    current: Cell<i64>,
}
impl TestClock {
    pub fn now(&self) -> Date {
        Date::from_ms(self.current.get())
    }
    pub fn now_iso(&self) -> String {
        rt::date::iso(self.current.get())
    }
    pub fn advance(&self, ms: i64) {
        self.current.set(self.current.get() + ms);
    }
    pub fn set(&self, ms: i64) {
        self.current.set(ms);
    }
}
impl Clock for TestClock {
    fn now(&self) -> Date {
        TestClock::now(self)
    }
    fn now_iso(&self) -> String {
        TestClock::now_iso(self)
    }
}

/// A [`TestClock`] at `start_ms` (TS's default: 0).
pub fn create_test_clock(start_ms: i64) -> Rc<TestClock> {
    Rc::new(TestClock { current: Cell::new(start_ms) })
}

/// `e1`, `<prefix>-2`, `u3`.
#[derive(Default)]
struct CountedIds(Cell<i64>);
impl CountedIds {
    fn next(&self) -> i64 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountedIds {
    fn event_id(&self) -> String {
        format!("e{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("u{}", self.next())
    }
}

/// The parts of an [`AdapterContext`] most adapter tests answer alike: nothing logged, a fixed clock, counted ids, nothing registered beside the adapter,
/// and `dir` as every path it asks for.
pub fn adapter_context(dir: &str, bin: Option<String>, env: Env, signal: AbortSignal) -> AdapterContext {
    let (attachments, tmp) = (dir.to_owned(), dir.to_owned());
    AdapterContext {
        logger: Rc::new(Quiet),
        clock: Rc::new(FixedClock("2026-09-21T00:00:00.000Z")),
        ids: Rc::new(CountedIds::default()),
        resolve_attachment_path: {
            let dir = dir.to_owned();
            Rc::new(move |_, _| {
                let path = dir.clone();
                Box::pin(async move { Ok(path) })
            })
        },
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(move |_| Ok(env.clone())),
        resolve_bin: Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(bin) })
        }),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal,
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    }
}
