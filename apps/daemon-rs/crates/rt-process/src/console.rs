//! `console`, and the `logger` objects the daemon injects (`Pick<Console, "warn" | "error">` and the like).
//!
//! A line is one string. Where TS passes an error as another argument (`logger.error("x failed", error)`), append
//! ` {error:?}` ([`inspect_error`]) to the text; where it passes an object (`logger.warn("x failed", { id })`), append [`inspect_fields`] of it.
pub use rt_core::inspect::{Logged, inspect, inspect_error, inspect_fields};
use crate::process::{stderr_write, stdout_write};
use std::rc::Rc;

/// An injected `logger`: any `Pick<Console, …>` interface. A level a test logger does not implement drops its lines.
pub trait Logger {
    fn debug(&self, _line: &str) {}
    fn log(&self, _line: &str) {}
    fn info(&self, _line: &str) {}
    fn warn(&self, _line: &str) {}
    fn error(&self, _line: &str) {}
}

/// `console` as a [`Logger`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Console;
impl Logger for Console {
    fn debug(&self, line: &str) {
        stdout_write(format!("{line}\n"));
    }
    fn log(&self, line: &str) {
        stdout_write(format!("{line}\n"));
    }
    fn info(&self, line: &str) {
        stdout_write(format!("{line}\n"));
    }
    fn warn(&self, line: &str) {
        stderr_write(format!("{line}\n"));
    }
    fn error(&self, line: &str) {
        stderr_write(format!("{line}\n"));
    }
}

/// `console`, to pass as a `logger`.
pub fn console() -> Rc<dyn Logger> {
    Rc::new(Console)
}
/// `{ warn() {}, error() {} }`: a logger that drops every line.
pub fn silent() -> Rc<dyn Logger> {
    struct Silent;
    impl Logger for Silent {}
    Rc::new(Silent)
}
/// `console.log(line)`: stdout.
pub fn log(line: &str) {
    Console.log(line);
}
/// `console.info(line)`: stdout.
pub fn info(line: &str) {
    Console.info(line);
}
/// `console.warn(line)`: stderr.
pub fn warn(line: &str) {
    Console.warn(line);
}
/// `console.error(line)`: stderr.
pub fn error(line: &str) {
    Console.error(line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_logger_gets_the_levels_it_implements() {
        struct Warnings(RefCell<Vec<String>>);
        impl Logger for Warnings {
            fn warn(&self, line: &str) {
                self.0.borrow_mut().push(line.into());
            }
        }
        let own = Rc::new(Warnings(RefCell::default()));
        let logger: Rc<dyn Logger> = own.clone();
        logger.warn("kept");
        logger.error("dropped");
        assert_eq!(*own.0.borrow(), ["kept"]);
    }
}
