//! `retry` 0.12 (MIT): when to try again, and which error to end with.
use rt::{Error, Result};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};

/// `retries`: how often to try again (`20.into()`), when (`RetryOptions { .. }.into()`), or the very delays.
#[derive(Clone, Debug, PartialEq)]
pub enum Retries {
    Count(u32),
    Options(RetryOptions),
    /// `number[]`: the milliseconds before each new try.
    Timeouts(Vec<i64>),
}
impl From<u32> for Retries {
    fn from(count: u32) -> Self {
        Self::Count(count)
    }
}
impl From<RetryOptions> for Retries {
    fn from(options: RetryOptions) -> Self {
        Self::Options(options)
    }
}
impl From<Vec<i64>> for Retries {
    fn from(timeouts: Vec<i64>) -> Self {
        Self::Timeouts(timeouts)
    }
}

/// `OperationOptions` of `retry`. Milliseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RetryOptions {
    /// 10 by default.
    pub retries: Option<u32>,
    /// What each delay is multiplied by to get the next: 2 by default.
    pub factor: Option<f64>,
    /// The first delay: 1000 by default.
    pub min_timeout: Option<i64>,
    /// No delay is longer; no limit by default.
    pub max_timeout: Option<i64>,
    /// Multiplies each delay by something between 1 and 2.
    pub randomize: bool,
    /// Starts over with the first delay after the last.
    pub forever: bool,
    /// Accepted for its name: timers keep nothing alive here.
    pub unref: bool,
    /// No new try once this much time has passed.
    pub max_retry_time: Option<i64>,
}

/// `retry.timeouts(options)`: the delays, shortest first.
pub fn timeouts(options: &RetryOptions) -> Result<Vec<f64>> {
    let min = options.min_timeout.unwrap_or(1000) as f64;
    let max = options.max_timeout.map_or(f64::INFINITY, |n| n as f64);
    let factor = options.factor.unwrap_or(2.0);
    if min > max {
        return Err(Error::new("minTimeout is greater than maxTimeout"));
    }
    let delay = |attempt: u32| {
        let random = if options.randomize { rt::num::random() + 1.0 } else { 1.0 };
        rt::num::min(rt::num::round(random * min * factor.powf(attempt.into())), max)
    };
    let mut all: Vec<f64> = (0..options.retries.unwrap_or(10)).map(delay).collect();
    if options.forever && all.is_empty() {
        all.push(delay(0));
    }
    all.sort_by(f64::total_cmp);
    Ok(all)
}

/// `RetryOperation`, of which the caller runs the tries.
pub(crate) struct Operation {
    left: RefCell<VecDeque<f64>>,
    /// `forever`: the delays to start over with.
    again: Option<Vec<f64>>,
    max_retry_time: f64,
    start: Cell<i64>,
    errors: RefCell<Vec<Error>>,
}
impl Operation {
    pub fn new(retries: &Retries) -> Result<Self> {
        let given = match retries {
            Retries::Count(n) => &RetryOptions { retries: Some(*n), ..Default::default() },
            Retries::Options(o) => o,
            Retries::Timeouts(_) => &RetryOptions::default(),
        };
        let delays = match retries {
            Retries::Timeouts(list) => list.iter().map(|n| *n as f64).collect(),
            _ => timeouts(given)?,
        };
        Ok(Self {
            again: given.forever.then(|| delays.clone()),
            left: RefCell::new(delays.into()),
            max_retry_time: given.max_retry_time.filter(|n| *n != 0).map_or(f64::INFINITY, |n| n as f64),
            start: Cell::new(rt::time::now_ms()),
            errors: RefCell::default(),
        })
    }
    /// `operation.retry(error)`: the milliseconds until the next try, or `None` to give up with [`Self::main_error`].
    pub fn retry(&self, error: Error) -> Option<i64> {
        let mut errors = self.errors.borrow_mut();
        if (rt::time::now_ms() - self.start.get()) as f64 >= self.max_retry_time {
            errors.insert(0, Error::new("RetryOperation timeout occurred"));
            return None;
        }
        errors.push(error);
        let mut left = self.left.borrow_mut();
        if left.is_empty() {
            // Forever: the original forgets this error, where it says it keeps only this one.
            let again = self.again.as_ref()?;
            errors.pop();
            left.extend(again);
        }
        left.pop_front().map(|ms| ms as i64)
    }
    /// The error seen most often; the later one of two seen as often.
    pub fn main_error(&self) -> Option<Error> {
        let errors = self.errors.borrow();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut main: Option<(&Error, usize)> = None;
        for error in errors.iter() {
            let count = counts.entry(error.message()).or_default();
            *count += 1;
            if main.is_none_or(|(_, most)| *count >= most) {
                main = Some((error, *count));
            }
        }
        main.map(|(error, _)| error.clone())
    }
}
