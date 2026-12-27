use crate::cron::Cron;
use crate::date::{CronDate, DateInput, Tz};
use crate::js;
use rt_core::{Error, LocalBoxFuture, Result};
use std::any::Any;
use std::rc::Rc;

/// `CronMode`: how many fields a pattern must have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CronMode {
    /// 5, 6 or 7 fields.
    #[default]
    Auto,
    FivePart,
    SixPart,
    SevenPart,
    FiveOrSixParts,
    SixOrSevenParts,
}
impl CronMode {
    /// The mode of its JS name (`"5-or-6-parts"`), or croner's error for another string.
    pub fn parse(mode: &str) -> Result<CronMode> {
        Ok(match mode {
            "auto" => Self::Auto,
            "5-part" => Self::FivePart,
            "6-part" => Self::SixPart,
            "7-part" => Self::SevenPart,
            "5-or-6-parts" => Self::FiveOrSixParts,
            "6-or-7-parts" => Self::SixOrSevenParts,
            _ => return Err(Error::new("CronOptions: mode must be one of 'auto', '5-part', '6-part', '7-part', '5-or-6-parts', or '6-or-7-parts'.")),
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::FivePart => "5-part",
            Self::SixPart => "6-part",
            Self::SevenPart => "7-part",
            Self::FiveOrSixParts => "5-or-6-parts",
            Self::SixOrSevenParts => "6-or-7-parts",
        }
    }
}

/// The job function: `(self, context) => Promise<void>`.
pub type CronCallback = Rc<dyn Fn(Rc<Cron>, Option<Rc<dyn Any>>) -> LocalBoxFuture<'static, Result<()>>>;

/// `catch`: what happens to an error of the job function.
#[derive(Clone, Default)]
pub enum Catch {
    #[default]
    No,
    Yes,
    With(Rc<dyn Fn(Error, Rc<Cron>)>),
}

/// `protect`: whether a trigger is dropped while the previous run is still going.
#[derive(Clone, Default)]
pub enum Protect {
    #[default]
    No,
    Yes,
    /// Called (on a later turn) for each dropped trigger.
    With(Rc<dyn Fn(Rc<Cron>)>),
}

/// `CronOptions`. `Default` is croner's default for every option.
#[derive(Clone, Default)]
pub struct CronOptions {
    /// A named job is listed by `scheduled_jobs()` until stopped; a taken name is an error.
    pub name: Option<String>,
    pub paused: bool,
    pub catch: Catch,
    pub unref: bool,
    /// Runs left; unlimited when absent.
    pub max_runs: Option<f64>,
    /// Minimum seconds between runs.
    pub interval: Option<f64>,
    pub protect: Protect,
    /// Read in `timezone` when it is a string without a zone (never in `utc_offset`).
    pub start_at: Option<DateInput>,
    pub stop_at: Option<DateInput>,
    /// IANA zone; the process's own zone when absent.
    pub timezone: Option<String>,
    /// Minutes east of UTC; not together with `timezone`.
    pub utc_offset: Option<f64>,
    /// Day-of-month AND day-of-week must match, instead of either.
    pub dom_and_dow: Option<bool>,
    /// Deprecated spelling of `!dom_and_dow`.
    pub legacy_mode: Option<bool>,
    /// Days added to every returned run.
    pub day_offset: Option<f64>,
    pub mode: CronMode,
    pub context: Option<Rc<dyn Any>>,
    /// Quartz weekdays: Sunday = 1 … Saturday = 7.
    pub alternative_weekdays: bool,
    /// Accept `/10`, `5/5`.
    pub sloppy_ranges: bool,
}

/// The options with their defaults applied, as a job keeps them.
#[derive(Clone)]
pub struct ResolvedOptions {
    pub paused: bool,
    pub catch: Catch,
    pub unref: bool,
    pub max_runs: Option<f64>,
    pub interval: i64,
    pub protect: Protect,
    pub start_at: Option<CronDate>,
    pub stop_at: Option<CronDate>,
    pub timezone: Option<String>,
    pub utc_offset: Option<i64>,
    pub dom_and_dow: bool,
    pub legacy_mode: bool,
    pub day_offset: i64,
    pub mode: CronMode,
    pub context: Option<Rc<dyn Any>>,
    pub alternative_weekdays: bool,
    pub sloppy_ranges: bool,
}

/// `parseInt(n.toString(), 10)`.
fn integer(n: f64) -> f64 {
    js::parse_int(&js::number(n))
}

impl ResolvedOptions {
    pub(crate) fn new(options: &CronOptions) -> Result<ResolvedOptions> {
        let dom_and_dow = options.dom_and_dow.or(options.legacy_mode.map(|legacy| !legacy)).unwrap_or(false);
        let interval = options.interval.map_or(0.0, integer);
        let utc_offset = options.utc_offset.map(integer);
        let day_offset = options.day_offset.map_or(0.0, integer);
        let tz = Tz::of(options.timezone.as_deref(), None);
        let date = |input: &Option<DateInput>| match input {
            Some(input) if input.is_truthy() => CronDate::new(input.clone(), tz.clone()).map(Some),
            _ => Ok(None),
        };
        let start_at = date(&options.start_at)?;
        let stop_at = date(&options.stop_at)?;
        if interval.is_nan() {
            return Err(Error::new("CronOptions: Supplied value for interval is not a number"));
        }
        if interval < 0.0 {
            return Err(Error::new("CronOptions: Supplied value for interval can not be negative"));
        }
        if let Some(offset) = utc_offset {
            if offset.is_nan() {
                return Err(Error::new("CronOptions: Invalid value passed for utcOffset, should be number representing minutes offset from UTC."));
            }
            if !(-870.0..=870.0).contains(&offset) {
                return Err(Error::new("CronOptions: utcOffset out of bounds."));
            }
            if options.timezone.as_ref().is_some_and(|tz| !tz.is_empty()) {
                return Err(Error::new("CronOptions: Combining 'utcOffset' with 'timezone' is not allowed."));
            }
        }
        if day_offset.is_nan() {
            return Err(Error::new("CronOptions: Invalid value passed for dayOffset, should be a number representing days to offset."));
        }
        Ok(ResolvedOptions {
            paused: options.paused,
            catch: options.catch.clone(),
            unref: options.unref,
            max_runs: Some(options.max_runs.unwrap_or(f64::INFINITY)),
            interval: interval as i64,
            protect: options.protect.clone(),
            start_at,
            stop_at,
            timezone: options.timezone.clone(),
            utc_offset: utc_offset.map(|n| n as i64),
            dom_and_dow,
            legacy_mode: !dom_and_dow,
            day_offset: day_offset as i64,
            mode: options.mode,
            context: options.context.clone(),
            alternative_weekdays: options.alternative_weekdays,
            sloppy_ranges: options.sloppy_ranges,
        })
    }
}
