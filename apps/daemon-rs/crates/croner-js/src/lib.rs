//! Literal port of `croner` 10.0.1 (MIT, © Hexagon; see LICENSE), quirks and error texts included.
//!
//! JS `Date`s are epoch milliseconds (`i64`) here, in and out. Ported is the calculator: `new Cron(pattern, options)`
//! is `Cron::new(pattern, options)?`, which tells the next run and arms no timer. croner's job runner is not here.
mod cron;
mod date;
mod js;
mod options;
mod pattern;

pub use cron::Cron;
pub use date::{CronDate, DateInput, Tz};
pub use options::{CronMode, CronOptions, ResolvedOptions};
pub use pattern::{CronPattern, PatternOptions};
