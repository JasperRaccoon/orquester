use crate::date::{CronDate, DateInput, Tz};
use crate::options::{CronOptions, ResolvedOptions};
use crate::pattern::{CronPattern, PatternOptions};
use rt_core::{Error, Result};
use std::cell::Cell;

/// `Cron`: a calculator of run times.
pub struct Cron {
    options: ResolvedOptions,
    pattern: CronPattern,
    once: Option<CronDate>,
    kill: Cell<bool>,
}

impl std::fmt::Debug for Cron {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cron({:?})", self.get_pattern())
    }
}

impl Cron {
    /// `new Cron(pattern, options)`: a text with a `:` is an ISO 8601 date, which runs once. The error is what croner
    /// throws.
    pub fn new(pattern: &str, options: CronOptions) -> Result<Cron> {
        let resolved = ResolvedOptions::new(&options)?;
        let tz = Tz::or_offset(resolved.timezone.as_deref(), resolved.utc_offset);
        let is_date = pattern.find(':').is_some_and(|at| at > 0);
        let once = if is_date { Some(CronDate::new(pattern, tz)?) } else { None };
        let pattern = if is_date {
            CronPattern::new("* * * * *", None, PatternOptions::default())?
        } else {
            CronPattern::new(
                pattern,
                resolved.timezone.as_deref(),
                PatternOptions { mode: resolved.mode, alternative_weekdays: resolved.alternative_weekdays, sloppy_ranges: resolved.sloppy_ranges },
            )?
        };
        Ok(Cron { options: resolved, pattern, once, kill: Cell::new(false) })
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

    /// `nextRun(prev)`: the first run after `prev` (`None` = now), or `None` when it never fires again.
    pub fn next_run(&self, prev: impl Into<DateInput>) -> Result<Option<i64>> {
        self.next(prev.into())?.map(|date| self.apply_day_offset(date.get_time())).transpose()
    }
    /// `getPattern()`: the pattern, nicknames expanded; `None` for a run-once job.
    pub fn get_pattern(&self) -> Option<&str> {
        self.once.is_none().then_some(self.pattern.pattern.as_str())
    }
    /// `stop()`: for good.
    pub fn stop(&self) {
        self.kill.set(true);
    }

    fn next(&self, from: DateInput) -> Result<Option<CronDate>> {
        let mut has_previous_run = from.is_truthy();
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
        let ended = self.options.max_runs.is_some_and(|left| left <= 0.0)
            || self.kill.get()
            || self.options.stop_at.as_ref().is_some_and(|stop_at| next.get_time() >= stop_at.get_time());
        Ok((!ended).then_some(next))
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
