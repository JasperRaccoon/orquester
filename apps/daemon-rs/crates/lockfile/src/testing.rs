//! For tests of code that holds a lock.

/// `t.mock.timers.tick(ms)` as far as locks go: every refresh due within `ms` runs now, on the caller's stack. With an
/// `fs` that answers at once, a lock found gone is reported lost before this returns.
pub fn tick(ms: i64) {
    crate::lockfile::tick(ms);
}
