use crate::js::{self, HOUR_MS, date_local, date_utc, weekday};
use crate::options::ResolvedOptions;
use crate::pattern::{CronPattern, LAST_OCCURRENCE, OCCURRENCES, Part};
use node_tz::Zone;
use rt_core::{Error, Result};

const DAYS_OF_MONTH: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// How deep croner's recursion gets in Node before `Maximum call stack size exceeded` (measured on Node 24). A
/// pattern that never fires reaches it: "0 0 31 2,4,6,9 *" throws, "0 0 30 2 *" finds no run.
const MAX_STACK: usize = 7361;

/// `[target, parent, index offset]`: month, day, hour, minute, second.
const STEPS: [(Part, i64); 5] = [(Part::Month, 0), (Part::Day, -1), (Part::Hour, 0), (Part::Minute, 0), (Part::Second, 0)];

/// The `tz` of a `CronDate`: `undefined`, a number of minutes, or a zone name.
#[derive(Clone, Debug, PartialEq)]
pub enum Tz {
    /// The process's own zone.
    Local,
    /// Minutes east of UTC.
    Offset(i64),
    Named(String),
}
impl Tz {
    /// `timezone || utcOffset`: an empty name falls to the offset.
    pub(crate) fn or_offset(timezone: Option<&str>, utc_offset: Option<i64>) -> Tz {
        match (timezone, utc_offset) {
            (Some(name), _) if !name.is_empty() => Tz::Named(name.to_string()),
            (_, Some(offset)) => Tz::Offset(offset),
            _ => Tz::Local,
        }
    }
    pub(crate) fn of(timezone: Option<&str>, utc_offset: Option<i64>) -> Tz {
        match timezone {
            Some(name) => Tz::Named(name.to_string()),
            None => Tz::or_offset(None, utc_offset),
        }
    }
}

/// A date argument: what croner accepts as `Date | string | CronDate | null | undefined`.
#[derive(Clone, Debug)]
pub enum DateInput {
    /// `undefined` or `null`: now.
    Now,
    /// A `Date`, in epoch milliseconds.
    Ms(i64),
    /// `new Date(NaN)`.
    Invalid,
    /// An ISO 8601 string (or anything `Date.parse` reads); without a zone it is in the job's zone.
    Text(String),
    Cron(CronDate),
}
impl DateInput {
    /// JS truthiness: "" and a missing date are falsy.
    pub(crate) fn is_truthy(&self) -> bool {
        match self {
            DateInput::Now => false,
            DateInput::Text(text) => !text.is_empty(),
            _ => true,
        }
    }
}
impl From<i64> for DateInput {
    fn from(ms: i64) -> Self {
        DateInput::Ms(ms)
    }
}
/// `None` is `undefined`.
impl From<Option<i64>> for DateInput {
    fn from(ms: Option<i64>) -> Self {
        ms.map_or(DateInput::Now, DateInput::Ms)
    }
}
impl From<&str> for DateInput {
    fn from(text: &str) -> Self {
        DateInput::Text(text.to_string())
    }
}
impl From<String> for DateInput {
    fn from(text: String) -> Self {
        DateInput::Text(text)
    }
}
impl From<CronDate> for DateInput {
    fn from(date: CronDate) -> Self {
        DateInput::Cron(date)
    }
}

/// Wall-clock fields without a zone; `month` 1-12.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Wall {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
}
impl Wall {
    fn utc(&self) -> Option<i64> {
        date_utc(self.year, self.month - 1, self.day, self.hour, self.minute, self.second, 0)
    }
    fn of(fields: node_tz::Fields) -> Wall {
        Wall {
            year: fields.year,
            month: fields.month.into(),
            day: fields.day.into(),
            hour: fields.hour.into(),
            minute: fields.minute.into(),
            second: fields.second.into(),
        }
    }
}

/// croner's `toTZ`: an instant's wall clock, read through `Intl` (which prints year 0 as 1 BC: "1").
fn to_tz(ms: i64, zone: &Zone) -> Wall {
    let mut wall = Wall::of(zone.fields(ms));
    if wall.year <= 0 {
        wall.year = 1 - wall.year;
    }
    wall
}

fn find_zone(name: &str) -> Result<Zone> {
    Zone::find(name).ok_or_else(|| {
        Error::range_error(format!(
            "toTZ: Invalid timezone '{name}' or date. Please provide a valid IANA timezone (e.g., 'America/New_York', 'Europe/Stockholm'). Original error: Invalid time zone specified: {name}"
        ))
    })
}

/// croner's `fromTZ(…, false)`: the instant of a wall clock. A repeated time is its first occurrence when the
/// clock went back one hour; a skipped time moves past the gap.
fn from_tz(wall: Wall, zone: &Zone) -> Option<i64> {
    let input = wall.utc()?;
    let offset = input - to_tz(input, zone).utc()?;
    let guess = input + offset;
    let guessed = to_tz(guess, zone);
    if guessed == wall {
        let earlier = guess - HOUR_MS;
        return Some(if to_tz(earlier, zone) == wall { earlier } else { guess });
    }
    let corrected = guess + input - guessed.utc()?;
    if to_tz(corrected, zone) == wall {
        return Some(corrected);
    }
    Some(guess.max(corrected))
}

/// croner's `parseISOLocal`: the string's wall clock, and UTC as its zone when the text names one.
fn parse_iso_local(text: &str) -> Result<(Wall, bool)> {
    let Some(time) = rt_js::date::parse_ms(text) else {
        return Err(Error::new("Invalid ISO8601 passed to timezone parser."));
    };
    let rest: Vec<u16> = text.encode_utf16().skip(9).collect();
    if rest.iter().any(|unit| [b'Z', b'+', b'-'].iter().any(|c| *unit == u16::from(*c))) {
        return Ok((Wall::of(node_tz::fields_of(time)), true));
    }
    Ok((Wall::of(Zone::system().fields(time)), false))
}

/// `CronDate`: a wall clock in a zone. `month` is 0-11.
#[derive(Clone, Debug, PartialEq)]
pub struct CronDate {
    pub tz: Tz,
    /// `tz` resolved; meaningless for an offset.
    zone: Option<Zone>,
    pub ms: i64,
    pub second: i64,
    pub minute: i64,
    pub hour: i64,
    pub day: i64,
    pub month: i64,
    pub year: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Same,
    Changed,
    None,
}

fn stack_overflow() -> Error {
    Error::range_error("Maximum call stack size exceeded")
}

/// croner steps above the month when the first step itself rolls over: `RecursionSteps[-1][0]`.
fn no_step() -> Error {
    Error::type_error("Cannot read properties of undefined (reading '0')")
}

fn is_set(array: &[u8], index: i64) -> bool {
    usize::try_from(index).ok().and_then(|i| array.get(i)).is_some_and(|v| *v != 0)
}

impl CronDate {
    /// `new CronDate(date, tz)`.
    pub fn new(date: impl Into<DateInput>, tz: Tz) -> Result<CronDate> {
        let blank = CronDate { tz, zone: None, ms: 0, second: 0, minute: 0, hour: 0, day: 0, month: 0, year: 0 };
        match date.into() {
            DateInput::Now => blank.from_date(rt_core::time::now_ms()),
            DateInput::Ms(ms) => blank.from_date(ms),
            DateInput::Invalid => Err(Error::type_error("CronDate: Invalid date passed to CronDate constructor")),
            DateInput::Text(text) if text.is_empty() => Err(Error::type_error("CronDate: Invalid type (string) passed to CronDate constructor")),
            DateInput::Text(text) => blank.from_string(&text),
            DateInput::Cron(date) => Ok(date),
        }
    }

    fn set(&mut self, wall: Wall, ms: i64) {
        self.ms = ms;
        self.second = wall.second;
        self.minute = wall.minute;
        self.hour = wall.hour;
        self.day = wall.day;
        self.month = wall.month - 1;
        self.year = wall.year;
    }

    fn from_date(mut self, time: i64) -> Result<CronDate> {
        let ms = time.rem_euclid(1000);
        match &self.tz {
            Tz::Offset(offset) => {
                let offset = *offset;
                self.set(Wall::of(node_tz::fields_of(time)), ms);
                self.minute += offset;
                self.apply()?;
            }
            Tz::Named(name) => {
                let zone = find_zone(name).map_err(|error| {
                    Error::type_error(format!(
                        "CronDate: Failed to convert date to timezone '{name}'. This may happen with invalid timezone names or dates. Original error: {}",
                        error.message()
                    ))
                })?;
                self.set(to_tz(time, &zone), ms);
                self.zone = Some(zone);
            }
            Tz::Local => self.set(Wall::of(Zone::system().fields(time)), ms),
        }
        Ok(self)
    }

    fn from_string(mut self, text: &str) -> Result<CronDate> {
        let (wall, utc) = parse_iso_local(text)?;
        let zone = match &self.tz {
            _ if utc => Zone::utc(),
            Tz::Named(name) => find_zone(name)?,
            _ => Zone::system(),
        };
        let time = from_tz(wall, &zone).ok_or_else(|| Error::range_error("Invalid time value"))?;
        if let Tz::Offset(_) = self.tz {
            // The offset is not applied to a string: croner reads it in the process's zone and keeps its UTC fields.
            self.set(Wall::of(node_tz::fields_of(time)), time.rem_euclid(1000));
            self.apply()?;
            return Ok(self);
        }
        self.from_date(time)
    }

    fn last_day_of_month(year: i64, month: i64) -> i64 {
        match usize::try_from(month).ok().and_then(|m| DAYS_OF_MONTH.get(m)) {
            Some(days) if month != 1 => *days,
            _ => date_utc(year, month + 1, 0, 0, 0, 0, 0).map_or(28, |t| node_tz::fields_of(t).day.into()),
        }
    }
    fn last_weekday(year: i64, month: i64) -> i64 {
        let last = Self::last_day_of_month(year, month);
        match weekday(year, month, last) {
            0 => last - 2,
            6 => last - 1,
            _ => last,
        }
    }
    /// The weekday (Mon-Fri) nearest `day` within the month, or -1 when the month has no such day.
    fn nearest_weekday(year: i64, month: i64, day: i64) -> i64 {
        let last = Self::last_day_of_month(year, month);
        if day > last {
            return -1;
        }
        match weekday(year, month, day) {
            0 if day == last => day - 2,
            0 => day + 1,
            6 if day == 1 => day + 2,
            6 => day - 1,
            _ => day,
        }
    }
    fn is_nth_weekday_of_month(year: i64, month: i64, day: i64, nth: u8) -> bool {
        // `day`, `day - 7`, … share its weekday.
        let occurrence = (day - 1).div_euclid(7);
        if usize::try_from(occurrence).ok().and_then(|o| OCCURRENCES.get(o)).is_some_and(|bit| bit & nth != 0) {
            return true;
        }
        nth & LAST_OCCURRENCE != 0 && day + 7 > Self::last_day_of_month(year, month)
    }

    /// Carries fields out of their range over; whether it did.
    fn apply(&mut self) -> Result<bool> {
        let in_range = (0..=11).contains(&self.month)
            && (1..=DAYS_OF_MONTH[self.month as usize]).contains(&self.day)
            && (0..=59).contains(&self.hour)
            && (0..=59).contains(&self.minute)
            && (0..=59).contains(&self.second);
        if in_range {
            return Ok(false);
        }
        // croner goes on with NaN fields; reading the date it ends with throws this (or gives an Invalid Date).
        let time = date_utc(self.year, self.month, self.day, self.hour, self.minute, self.second, self.ms).ok_or_else(|| match &self.tz {
            Tz::Named(name) => invalid_time(name),
            _ => Error::range_error("Invalid time value"),
        })?;
        self.set(Wall::of(node_tz::fields_of(time)), time.rem_euclid(1000));
        Ok(true)
    }

    fn get(&self, part: Part) -> i64 {
        match part {
            Part::Second => self.second,
            Part::Minute => self.minute,
            Part::Hour => self.hour,
            Part::Day => self.day,
            Part::Month => self.month,
            _ => self.year,
        }
    }
    fn get_mut(&mut self, part: Part) -> &mut i64 {
        match part {
            Part::Second => &mut self.second,
            Part::Minute => &mut self.minute,
            Part::Hour => &mut self.hour,
            Part::Day => &mut self.day,
            Part::Month => &mut self.month,
            _ => &mut self.year,
        }
    }

    /// Whether `day` (1-31) of the current month matches the day-of-month and day-of-week fields.
    fn day_matches(&self, pattern: &CronPattern, dom_and_dow: bool, day: i64) -> bool {
        let mut matches = is_set(&pattern.day, day - 1);
        if !matches {
            matches = (1..=31).any(|d| is_set(&pattern.nearest_weekdays, d - 1) && Self::nearest_weekday(self.year, self.month, d) == day);
        }
        if pattern.last_weekday && Self::last_weekday(self.year, self.month) == day {
            matches = true;
        }
        if pattern.last_day_of_month && Self::last_day_of_month(self.year, self.month) == day {
            matches = true;
        }
        if !pattern.star_dow {
            let first = weekday(self.year, self.month, 1);
            let bits = usize::try_from((first + day - 1) % 7).ok().and_then(|i| pattern.day_of_week.get(i)).copied().unwrap_or(0);
            let dow = bits != 0 && Self::is_nth_weekday_of_month(self.year, self.month, day, bits);
            matches = if !pattern.use_and_logic && !dom_and_dow && !pattern.star_dom { matches || dow } else { matches && dow };
        }
        matches
    }

    fn find_match(&mut self, options: &ResolvedOptions, part: Part, pattern: &CronPattern, offset: i64, direction: i64) -> Found {
        let start = self.get(part);
        let array = pattern.part(part);
        let mut index = start + offset;
        while if direction == 1 { index < array.len() as i64 } else { index >= 0 } {
            let matches = if part == Part::Day { self.day_matches(pattern, options.dom_and_dow, index - offset) } else { is_set(array, index) };
            if matches {
                *self.get_mut(part) = index - offset;
                return if start == index - offset { Found::Same } else { Found::Changed };
            }
            index += direction;
        }
        Found::None
    }

    fn year_excluded(&self, pattern: &CronPattern) -> bool {
        usize::try_from(self.year).ok().and_then(|y| pattern.year.get(y)).is_some_and(|v| *v == 0)
    }

    /// croner's `recurse`, its tail calls as a loop; `false` when no date matches.
    fn recurse(&mut self, pattern: &CronPattern, options: &ResolvedOptions) -> Result<bool> {
        let mut step: i64 = 0;
        for _ in 0..MAX_STACK {
            if step == 0 && !pattern.star_year {
                if self.year_excluded(pattern) {
                    let next = (self.year + 1..pattern.year.len() as i64).find(|y| is_set(&pattern.year, *y));
                    let Some(next) = next else { return Ok(false) };
                    *self = CronDate { year: next, month: 0, day: 1, hour: 0, minute: 0, second: 0, ms: 0, ..self.clone() };
                }
                if self.year >= 10_000 {
                    return Ok(false);
                }
            }
            let index = usize::try_from(step).map_err(|_| no_step())?;
            let (part, offset) = STEPS[index];
            let found = self.find_match(options, part, pattern, offset, 1);
            if found != Found::Same {
                for (part, offset) in &STEPS[index + 1..] {
                    *self.get_mut(*part) = -offset;
                }
                if found == Found::None {
                    *self.get_mut(parent(index)) += 1;
                    *self.get_mut(part) = -offset;
                    self.apply()?;
                    if index == 0 && !pattern.star_year {
                        while self.year_excluded(pattern) {
                            self.year += 1;
                        }
                        if self.year >= 10_000 {
                            return Ok(false);
                        }
                    }
                    step = 0;
                    continue;
                }
                if self.apply()? {
                    step -= 1;
                    continue;
                }
            }
            step += 1;
            if step >= STEPS.len() as i64 {
                return Ok(true);
            }
            if self.year >= if pattern.star_year { 3000 } else { 10_000 } {
                return Ok(false);
            }
        }
        Err(stack_overflow())
    }

    /// The first match after this date (at least `interval` seconds after it with a previous run), or `None`.
    pub fn increment(mut self, pattern: &CronPattern, options: &ResolvedOptions, has_previous_run: bool) -> Result<Option<CronDate>> {
        self.second = self.second.saturating_add(if options.interval > 1 && has_previous_run { options.interval } else { 1 });
        self.ms = 0;
        self.apply()?;
        Ok(self.recurse(pattern, options)?.then_some(self))
    }

    /// The last match before this date (at least `interval` seconds before it), or `None`.
    pub fn decrement(mut self, pattern: &CronPattern, options: &ResolvedOptions) -> Result<Option<CronDate>> {
        self.second = self.second.saturating_sub(if options.interval > 1 { options.interval } else { 1 });
        self.ms = 0;
        self.apply()?;
        Ok(self.recurse_backward(pattern, options)?.then_some(self))
    }

    /// croner's `recurseBackward`, its tail calls as a loop; `false` when no date matches.
    fn recurse_backward(&mut self, pattern: &CronPattern, options: &ResolvedOptions) -> Result<bool> {
        let mut step: i64 = 0;
        for _ in 0..MAX_STACK {
            if step == 0 && !pattern.star_year {
                if self.year_excluded(pattern) {
                    let previous = (0..self.year).rev().find(|y| is_set(&pattern.year, *y));
                    let Some(previous) = previous else { return Ok(false) };
                    *self = CronDate { year: previous, month: 11, day: 31, hour: 23, minute: 59, second: 59, ms: 0, ..self.clone() };
                }
                if self.year < 0 {
                    return Ok(false);
                }
            }
            let index = usize::try_from(step).map_err(|_| no_step())?;
            let (part, offset) = STEPS[index];
            let found = self.find_match(options, part, pattern, offset, -1);
            if found != Found::Same {
                for (part, offset) in &STEPS[index + 1..] {
                    *self.get_mut(*part) = self.max_pattern_value(*part, pattern, *offset);
                }
                if found == Found::None {
                    *self.get_mut(parent(index)) -= 1;
                    if index == 0 {
                        self.day = self.day.min(Self::last_day_of_month(self.year, self.month));
                    }
                    if index == 1 {
                        if self.day <= 0 {
                            self.day = 1;
                        } else {
                            let (year, month) = (self.year + self.month.div_euclid(12), self.month.rem_euclid(12));
                            self.day = self.day.min(Self::last_day_of_month(year, month));
                        }
                    }
                    self.apply()?;
                    let max = self.max_pattern_value(part, pattern, offset);
                    *self.get_mut(part) = if part == Part::Day { max.min(Self::last_day_of_month(self.year, self.month)) } else { max };
                    self.apply()?;
                    if index == 0 {
                        let max = self.max_pattern_value(Part::Day, pattern, STEPS[1].1);
                        let day = max.min(Self::last_day_of_month(self.year, self.month));
                        if day != self.day {
                            self.day = day;
                            self.hour = self.max_pattern_value(Part::Hour, pattern, 0);
                            self.minute = self.max_pattern_value(Part::Minute, pattern, 0);
                            self.second = self.max_pattern_value(Part::Second, pattern, 0);
                        }
                    }
                    if index == 0 && !pattern.star_year {
                        while self.year_excluded(pattern) {
                            self.year -= 1;
                        }
                        if self.year < 0 {
                            return Ok(false);
                        }
                    }
                    step = 0;
                    continue;
                }
                if self.apply()? {
                    step -= 1;
                    continue;
                }
            }
            step += 1;
            if step >= STEPS.len() as i64 {
                return Ok(true);
            }
            if self.year < 0 {
                return Ok(false);
            }
        }
        Err(stack_overflow())
    }

    fn max_pattern_value(&self, part: Part, pattern: &CronPattern, offset: i64) -> i64 {
        if part == Part::Day && (pattern.last_day_of_month || !pattern.star_dow) {
            return Self::last_day_of_month(self.year, self.month);
        }
        let array = pattern.part(part);
        array.iter().rposition(|v| *v != 0).unwrap_or(array.len() - 1) as i64 - offset
    }

    /// `getDate().getTime()`: the instant, in epoch milliseconds. (`getDate(true)`, the same wall clock in the
    /// process's zone, is only different for a job in another zone.)
    pub fn get_time(&self) -> i64 {
        let CronDate { year, month, day, hour, minute, second, ms, .. } = *self;
        let time = match (&self.tz, &self.zone) {
            (Tz::Offset(offset), _) => date_utc(year, month, day, hour, minute - offset, second, ms),
            (Tz::Named(_), Some(zone)) => from_tz(Wall { year, month: month + 1, day, hour, minute, second }, zone),
            _ => date_local(year, month, day, hour, minute, second, ms),
        };
        // `apply` keeps the fields within what a `Date` can hold.
        time.unwrap_or(i64::MAX)
    }

    /// Whether this date matches `pattern`.
    pub fn matches(&self, pattern: &CronPattern, options: &ResolvedOptions) -> bool {
        if !pattern.star_year && !is_set(&pattern.year, self.year) {
            return false;
        }
        STEPS.iter().all(|(part, offset)| match part {
            Part::Day => self.day_matches(pattern, options.dom_and_dow, self.day),
            _ => is_set(pattern.part(*part), self.get(*part) + offset),
        })
    }
}

fn parent(index: usize) -> Part {
    [Part::Year, Part::Month, Part::Day, Part::Hour, Part::Minute][index]
}

fn invalid_time(zone: &str) -> Error {
    Error::range_error(format!(
        "toTZ: Invalid timezone '{zone}' or date. Please provide a valid IANA timezone (e.g., 'America/New_York', 'Europe/Stockholm'). Original error: Invalid time value"
    ))
}
