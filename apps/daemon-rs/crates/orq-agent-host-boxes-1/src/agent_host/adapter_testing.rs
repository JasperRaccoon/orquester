//! Fakes of the seams of [`super::adapter`] for the adapters' tests. Nothing here is used at runtime.
use super::adapter::{AdapterLogger, Clock, IdGen, LogDetail};
use rt::date::Date;
use std::cell::{Cell, RefCell};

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

/// `e1`, `<prefix>-2`, `u3`.
#[derive(Default)]
pub struct CountedIds(Cell<i64>);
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
