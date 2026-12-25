use crate::date::{CronDate, DateInput, Tz};
use crate::options::{Catch, CronCallback, CronOptions, Protect, ResolvedOptions};
use crate::pattern::{CronPattern, PatternOptions};
use rt_core::time::{Timer, now_ms, set_timeout};
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `setTimeout` is re-armed at least this often, so a clock change is noticed.
const MAX_DELAY: i64 = 30 * 1000;

thread_local!(static SCHEDULED_JOBS: RefCell<Vec<Rc<Cron>>> = const { RefCell::new(Vec::new()) });

/// `scheduledJobs`: every named job not yet stopped.
pub fn scheduled_jobs() -> Vec<Rc<Cron>> {
    SCHEDULED_JOBS.with_borrow(Clone::clone)
}

/// The first argument of `new Cron`: a pattern, an ISO 8601 string (it has a `:`), or a `Date` for a run-once job.
#[derive(Clone, Debug)]
pub enum PatternInput {
    Text(String),
    /// Epoch milliseconds.
    Date(i64),
}
impl From<&str> for PatternInput {
    fn from(text: &str) -> Self {
        PatternInput::Text(text.to_string())
    }
}
impl From<String> for PatternInput {
    fn from(text: String) -> Self {
        PatternInput::Text(text)
    }
}
impl From<&String> for PatternInput {
    fn from(text: &String) -> Self {
        PatternInput::Text(text.clone())
    }
}
impl From<i64> for PatternInput {
    fn from(ms: i64) -> Self {
        PatternInput::Date(ms)
    }
}

/// `Cron`: a job, or just a calculator of run times when it has no function.
pub struct Cron {
    pub name: Option<String>,
    options: ResolvedOptions,
    fn_: RefCell<Option<CronCallback>>,
    pattern: CronPattern,
    once: Option<CronDate>,
    kill: Cell<bool>,
    paused: Cell<bool>,
    blocking: Cell<bool>,
    max_runs: Cell<Option<f64>>,
    previous_run: RefCell<Option<CronDate>>,
    current_run: RefCell<Option<CronDate>>,
    timeout: RefCell<Option<Timer>>,
}

impl std::fmt::Debug for Cron {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cron({:?})", self.get_pattern())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Next,
    Previous,
}

impl Cron {
    /// `new Cron(pattern, options)`: no function, no timer. The error is what croner throws.
    pub fn new(pattern: impl Into<PatternInput>, options: CronOptions) -> Result<Rc<Cron>> {
        let resolved = ResolvedOptions::new(&options)?;
        let tz = Tz::or_offset(resolved.timezone.as_deref(), resolved.utc_offset);
        let mut once = None;
        let text = match pattern.into() {
            PatternInput::Date(ms) => {
                once = Some(CronDate::new(ms, tz)?);
                None
            }
            PatternInput::Text(text) if text.find(':').is_some_and(|at| at > 0) => {
                once = Some(CronDate::new(text, tz)?);
                None
            }
            PatternInput::Text(text) => Some(text),
        };
        let pattern = match text {
            Some(text) => CronPattern::new(
                &text,
                resolved.timezone.as_deref(),
                PatternOptions { mode: resolved.mode, alternative_weekdays: resolved.alternative_weekdays, sloppy_ranges: resolved.sloppy_ranges },
            )?,
            None => CronPattern::new("* * * * *", None, PatternOptions::default())?,
        };
        let name = options.name.clone();
        let named = name.as_deref().filter(|name| !name.is_empty());
        if let Some(name) = named {
            if scheduled_jobs().iter().any(|job| job.name.as_deref() == Some(name)) {
                return Err(Error::new(format!("Cron: Tried to initialize new named job '{name}', but name already taken.")));
            }
        }
        let listed = named.is_some();
        let job = Rc::new(Cron {
            name,
            fn_: RefCell::new(None),
            pattern,
            once,
            kill: Cell::new(false),
            paused: Cell::new(resolved.paused),
            blocking: Cell::new(false),
            max_runs: Cell::new(resolved.max_runs),
            previous_run: RefCell::new(None),
            current_run: RefCell::new(None),
            timeout: RefCell::new(None),
            options: resolved,
        });
        if listed {
            SCHEDULED_JOBS.with_borrow_mut(|jobs| jobs.push(job.clone()));
        }
        Ok(job)
    }

    /// `new Cron(pattern, options, fn)`: the job starts at once (needs the runtime's event loop).
    pub fn with_fn(pattern: impl Into<PatternInput>, options: CronOptions, f: CronCallback) -> Result<Rc<Cron>> {
        let job = Self::new(pattern, options)?;
        *job.fn_.borrow_mut() = Some(f);
        job.schedule(None)?;
        Ok(job)
    }

    /// The options with croner's defaults applied.
    pub fn options(&self) -> &ResolvedOptions {
        &self.options
    }
    fn tz(&self) -> Tz {
        Tz::or_offset(self.options.timezone.as_deref(), self.options.utc_offset)
    }
    fn apply_day_offset(&self, time: i64) -> Result<i64> {
        self.options
            .day_offset
            .checked_mul(86_400_000)
            .and_then(|offset| time.checked_add(offset))
            .filter(|time| time.unsigned_abs() <= 8_640_000_000_000_000)
            // croner returns an Invalid Date here, whose every use throws this.
            .ok_or_else(|| Error::range_error("Invalid time value"))
    }
    fn current(&self) -> Option<CronDate> {
        self.current_run.borrow().clone()
    }

    /// `nextRun(prev)`: the first run after `prev` (`None` = now), or `None` when it never fires again.
    pub fn next_run(&self, prev: impl Into<DateInput>) -> Result<Option<i64>> {
        self.next(prev.into())?.map(|date| self.apply_day_offset(date.get_time())).transpose()
    }
    /// `nextRuns(n, previous)`: up to `n` runs after `previous` (`None` = the current run, else now).
    pub fn next_runs(&self, n: i64, previous: impl Into<DateInput>) -> Result<Vec<i64>> {
        let n = match self.max_runs.get() {
            Some(max) if n as f64 > max => max as i64,
            _ => n,
        };
        let previous = previous.into();
        let start = if previous.is_truthy() { previous } else { self.current().map_or(DateInput::Now, DateInput::Cron) };
        self.enumerate_runs(n, start, Direction::Next)
    }
    /// `previousRuns(n, reference)`: up to `n` runs before `reference` (`None` = now), latest first.
    pub fn previous_runs(&self, n: i64, reference: impl Into<DateInput>) -> Result<Vec<i64>> {
        self.enumerate_runs(n, reference.into(), Direction::Previous)
    }
    fn enumerate_runs(&self, n: i64, start: DateInput, direction: Direction) -> Result<Vec<i64>> {
        let mut runs = Vec::new();
        let mut from = if start.is_truthy() { DateInput::Cron(CronDate::new(start, self.tz())?) } else { DateInput::Now };
        // As in JS, a negative `n` never counts down to 0: every run there is.
        let mut left = n;
        while left != 0 {
            left = left.saturating_sub(1);
            let found = if direction == Direction::Next { self.next(from)? } else { self.previous(from)? };
            let Some(date) = found else { break };
            runs.push(self.apply_day_offset(date.get_time())?);
            from = DateInput::Cron(date);
        }
        Ok(runs)
    }
    /// `match(date)`: whether the pattern (or the run-once date) matches, milliseconds aside.
    pub fn matches(&self, date: impl Into<DateInput>) -> Result<bool> {
        let mut date = CronDate::new(date, self.tz())?;
        date.ms = 0;
        if let Some(once) = &self.once {
            let mut once = once.clone();
            once.ms = 0;
            return Ok(date.get_time() == once.get_time());
        }
        Ok(date.matches(&self.pattern, &self.options))
    }
    /// `getPattern()`: the pattern, nicknames expanded; `None` for a run-once job.
    pub fn get_pattern(&self) -> Option<&str> {
        self.once.is_none().then_some(self.pattern.pattern.as_str())
    }
    /// `getOnce()`: the date of a run-once job.
    pub fn get_once(&self) -> Option<i64> {
        self.once.as_ref().map(CronDate::get_time)
    }
    /// `isRunning()`: has a function, is neither paused nor stopped, and will fire again.
    pub fn is_running(&self) -> Result<bool> {
        let next = self.next_run(self.current().map_or(DateInput::Now, DateInput::Cron))?;
        Ok(!self.paused.get() && self.fn_.borrow().is_some() && !self.kill.get() && next.is_some())
    }
    /// `isStopped()`.
    pub fn is_stopped(&self) -> bool {
        self.kill.get()
    }
    /// `isBusy()`: the function is running now.
    pub fn is_busy(&self) -> bool {
        self.blocking.get()
    }
    /// `currentRun()`: when the latest run started.
    pub fn current_run(&self) -> Option<i64> {
        self.current_run.borrow().as_ref().map(CronDate::get_time)
    }
    /// `previousRun()`: when the latest finished run ended.
    pub fn previous_run(&self) -> Option<i64> {
        self.previous_run.borrow().as_ref().map(CronDate::get_time)
    }
    /// `msToNext(prev)`: milliseconds from `prev` (`None` = now) to the run after it.
    pub fn ms_to_next(&self, prev: impl Into<DateInput>) -> Result<Option<i64>> {
        let prev = prev.into();
        let Some(next) = self.next(prev.clone())? else { return Ok(None) };
        let from = match prev {
            DateInput::Ms(ms) => ms,
            DateInput::Cron(date) => date.get_time(),
            // croner reads a string in the process's zone here, whatever the job's.
            other => CronDate::new(other, Tz::Local)?.get_time(),
        };
        Ok(Some(next.get_time() - from))
    }
    /// `stop()`: for good; a named job frees its name.
    pub fn stop(&self) {
        self.kill.set(true);
        if let Some(timer) = self.timeout.borrow().as_ref() {
            timer.clear();
        }
        let removed = SCHEDULED_JOBS.with_borrow_mut(|jobs| jobs.iter().position(|job| std::ptr::eq(&raw const **job, self)).map(|i| jobs.remove(i)));
        drop(removed);
    }
    /// `pause()`: whether the job was not stopped.
    pub fn pause(&self) -> bool {
        self.paused.set(true);
        !self.kill.get()
    }
    /// `resume()`: whether the job was not stopped.
    pub fn resume(&self) -> bool {
        self.paused.set(false);
        !self.kill.get()
    }
    /// `schedule(fn)`: starts the job; a function is an error when it already has one.
    pub fn schedule(self: &Rc<Self>, f: Option<CronCallback>) -> Result<()> {
        if let Some(f) = f {
            if self.fn_.borrow().is_some() {
                return Err(Error::new("Cron: It is not allowed to schedule two functions using the same Croner instance."));
            }
            *self.fn_.borrow_mut() = Some(f);
        }
        let wait = self.ms_to_next(DateInput::Now)?;
        let target = self.next_run(self.current().map_or(DateInput::Now, DateInput::Cron))?;
        let (Some(wait), Some(target)) = (wait, target) else { return Ok(()) };
        let job = self.clone();
        let timer = set_timeout(wait.min(MAX_DELAY), move || job.check_trigger(target));
        *self.timeout.borrow_mut() = Some(if self.options.unref { timer.unref() } else { timer });
        Ok(())
    }
    /// `trigger()`: runs the function now; its error comes back unless `catch` takes it.
    pub async fn trigger(self: &Rc<Self>) -> Result<()> {
        self.blocking.set(true);
        let result = self.run().await;
        let ended = CronDate::new(DateInput::Now, self.tz());
        if let Ok(ended) = &ended {
            *self.previous_run.borrow_mut() = Some(ended.clone());
            self.blocking.set(false);
        }
        ended.and(result)
    }
    async fn run(self: &Rc<Self>) -> Result<()> {
        *self.current_run.borrow_mut() = Some(CronDate::new(DateInput::Now, self.tz())?);
        let f = self.fn_.borrow().clone();
        let Some(f) = f else { return Ok(()) };
        let result = f(self.clone(), self.options.context.clone()).await;
        match (result, &self.options.catch) {
            (Err(error), Catch::No) => Err(error),
            (Err(error), Catch::With(handler)) => {
                handler(error, self.clone());
                Ok(())
            }
            _ => Ok(()),
        }
    }
    /// `runsLeft()`: infinite unless `max_runs` was given.
    pub fn runs_left(&self) -> f64 {
        self.max_runs.get().unwrap_or(f64::INFINITY)
    }

    fn check_trigger(self: &Rc<Self>, target: i64) {
        let due = !self.paused.get() && now_ms() >= target;
        let blocked = self.blocking.get() && !matches!(self.options.protect, Protect::No);
        if due && !blocked {
            self.max_runs.set(self.max_runs.get().map(|left| left - 1.0));
            let job = self.clone();
            rt_core::spawn(async move { job.trigger().await }).detach();
        } else if due {
            if let Protect::With(callback) = &self.options.protect {
                let (callback, job) = (callback.clone(), self.clone());
                set_timeout(0, move || callback(job));
            }
        }
        // It could be computed when the job was scheduled, so this cannot fail now.
        let _ = self.schedule(None);
    }

    fn next(&self, from: DateInput) -> Result<Option<CronDate>> {
        let mut has_previous_run = from.is_truthy() || self.current_run.borrow().is_some();
        let mut from = from;
        let mut starts_later = false;
        if !from.is_truthy() && self.options.interval != 0 {
            if let Some(start_at) = &self.options.start_at {
                match self.calculate_previous_run(start_at)? {
                    Some(previous) => {
                        from = DateInput::Cron(previous);
                        has_previous_run = true;
                    }
                    None => starts_later = true,
                }
            }
        }
        let mut from = CronDate::new(from, self.tz())?;
        if let Some(start_at) = &self.options.start_at {
            if from.get_time() < start_at.get_time() {
                from = start_at.clone();
            }
        }
        let next = match &self.once {
            Some(once) if once.get_time() <= from.get_time() => None,
            Some(once) => Some(once.clone()),
            None if starts_later => Some(from),
            None => from.increment(&self.pattern, &self.options, has_previous_run)?,
        };
        let Some(next) = next else { return Ok(None) };
        let ended = self.max_runs.get().is_some_and(|left| left <= 0.0)
            || self.kill.get()
            || self.options.stop_at.as_ref().is_some_and(|stop_at| next.get_time() >= stop_at.get_time());
        Ok((!ended).then_some(next))
    }

    fn previous(&self, from: DateInput) -> Result<Option<CronDate>> {
        let mut from = CronDate::new(from, self.tz())?;
        if let Some(stop_at) = &self.options.stop_at {
            if from.get_time() > stop_at.get_time() {
                from = stop_at.clone();
            }
        }
        if let Some(once) = &self.once {
            return Ok((once.get_time() < from.get_time()).then(|| once.clone()));
        }
        let previous = from.decrement(&self.pattern, &self.options)?;
        Ok(previous.filter(|date| self.options.start_at.as_ref().is_none_or(|start_at| date.get_time() >= start_at.get_time())))
    }

    /// The last run an `interval` job had since `start_at`, or `None` when that is still ahead.
    fn calculate_previous_run(&self, start_at: &CronDate) -> Result<Option<CronDate>> {
        let now = CronDate::new(DateInput::Now, self.tz())?.get_time();
        if start_at.get_time() > now {
            return Ok(None);
        }
        let interval = self.options.interval.saturating_mul(1000);
        let mut run = start_at.clone();
        while run.get_time().saturating_add(interval) <= now {
            run = run
                .increment(&self.pattern, &self.options, true)?
                .ok_or_else(|| Error::type_error("Cannot read properties of null (reading 'getTime')"))?;
        }
        Ok(Some(run))
    }
}
