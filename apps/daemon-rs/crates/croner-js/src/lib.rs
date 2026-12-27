//! Literal port of `croner` 10.0.1 (MIT, © Hexagon; see LICENSE), quirks and error texts included.
//!
//! JS `Date`s are epoch milliseconds (`i64`) here, in and out. `new Cron(pattern, options)` is
//! `Cron::new(pattern, options)?`; without a function it only computes and arms no timer.
mod cron;
mod date;
mod js;
mod options;
mod pattern;

pub use cron::{Cron, PatternInput, scheduled_jobs};
pub use date::{CronDate, DateInput, Tz};
pub use options::{Catch, CronCallback, CronMode, CronOptions, Protect, ResolvedOptions};
pub use pattern::{CronPattern, PatternOptions};
