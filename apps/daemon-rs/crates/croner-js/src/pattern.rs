use crate::js::{is_space, number, parse_int};
use crate::options::CronMode;
use rt_core::{Error, Result};

/// Weekday value for "every occurrence"; the bits 1, 2, 4, 8, 16 are the 1st-5th, 32 the last.
pub(crate) const ANY_OCCURRENCE: u8 = 63;
pub(crate) const LAST_OCCURRENCE: u8 = 32;
pub(crate) const OCCURRENCES: [u8; 5] = [1, 2, 4, 8, 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Second,
    Minute,
    Hour,
    Day,
    Month,
    DayOfWeek,
    Year,
    NearestWeekdays,
}
impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Second => "second",
            Part::Minute => "minute",
            Part::Hour => "hour",
            Part::Day => "day",
            Part::Month => "month",
            Part::DayOfWeek => "dayOfWeek",
            Part::Year => "year",
            Part::NearestWeekdays => "nearestWeekdays",
        }
    }
}

/// The third argument of `new CronPattern(pattern, timezone, options)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PatternOptions {
    pub mode: CronMode,
    pub alternative_weekdays: bool,
    pub sloppy_ranges: bool,
}

/// `CronPattern`: a parsed pattern. Each array holds a non-zero value where that second, minute, … matches
/// (`day` and `month` from index 0, `year` indexed by the year).
#[derive(Clone, Debug)]
pub struct CronPattern {
    /// The pattern text, nicknames expanded.
    pub pattern: String,
    pub timezone: Option<String>,
    pub mode: CronMode,
    pub alternative_weekdays: bool,
    pub sloppy_ranges: bool,
    pub second: Vec<u8>,
    pub minute: Vec<u8>,
    pub hour: Vec<u8>,
    pub day: Vec<u8>,
    pub month: Vec<u8>,
    /// Occurrence bits per weekday (0 = Sunday): 1st-5th are 1, 2, 4, 8, 16; last is 32; every is 63.
    pub day_of_week: Vec<u8>,
    pub year: Vec<u8>,
    pub last_day_of_month: bool,
    pub last_weekday: bool,
    pub nearest_weekdays: Vec<u8>,
    pub star_dom: bool,
    pub star_dow: bool,
    pub star_year: bool,
    pub use_and_logic: bool,
}

fn type_error<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::type_error(message))
}

/// `text.replace(/from/gi, to)` for an ASCII word.
fn replace_ci(text: &str, from: &str, to: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    while let Some(found) = lower[at..].find(from) {
        out.push_str(&text[at..at + found]);
        out.push_str(to);
        at += found + from.len();
    }
    out.push_str(&text[at..]);
    out
}

fn has_w(conf: &str) -> bool {
    conf.to_uppercase().contains('W')
}

impl CronPattern {
    /// `new CronPattern(pattern, timezone, options)`; the error is what croner throws.
    pub fn new(pattern: &str, timezone: Option<&str>, options: PatternOptions) -> Result<CronPattern> {
        let mut parsed = CronPattern {
            pattern: pattern.to_string(),
            timezone: timezone.map(str::to_string),
            mode: options.mode,
            alternative_weekdays: options.alternative_weekdays,
            sloppy_ranges: options.sloppy_ranges,
            second: vec![0; 60],
            minute: vec![0; 60],
            hour: vec![0; 24],
            day: vec![0; 31],
            month: vec![0; 12],
            day_of_week: vec![0; 7],
            year: vec![0; 10_000],
            last_day_of_month: false,
            last_weekday: false,
            nearest_weekdays: vec![0; 31],
            star_dom: false,
            star_dow: false,
            star_year: false,
            use_and_logic: false,
        };
        parsed.parse()?;
        Ok(parsed)
    }

    fn parse(&mut self) -> Result<()> {
        if self.pattern.contains('@') {
            self.pattern = expand_nickname(&self.pattern)?.trim_matches(is_space).to_string();
        }
        let mut parts: Vec<String> = self.pattern.split(is_space).filter(|p| !p.is_empty()).map(str::to_string).collect();
        if parts.len() < 5 || parts.len() > 7 {
            return type_error(format!(
                "CronPattern: invalid configuration format ('{}'), exactly five, six, or seven space separated parts are required.",
                self.pattern
            ));
        }
        let (allowed, text): (&[usize], &str) = match self.mode {
            CronMode::Auto => (&[5, 6, 7], ""),
            CronMode::FivePart => (&[5], "5"),
            CronMode::SixPart => (&[6], "6"),
            CronMode::SevenPart => (&[7], "7"),
            CronMode::FiveOrSixParts => (&[5, 6], "5 or 6"),
            CronMode::SixOrSevenParts => (&[6, 7], "6 or 7"),
        };
        if !allowed.contains(&parts.len()) {
            return type_error(format!(
                "CronPattern: mode '{}' requires exactly {text} parts, but pattern '{}' has {} parts.",
                self.mode.as_str(),
                self.pattern,
                parts.len()
            ));
        }
        if parts.len() == 5 {
            parts.insert(0, "0".into());
        }
        if parts.len() == 6 {
            parts.push("*".into());
        }
        let day = parts[3].to_uppercase();
        if day == "LW" {
            self.last_weekday = true;
            parts[3].clear();
        } else if day.contains('L') {
            parts[3] = replace_ci(&parts[3], "l", "");
            self.last_day_of_month = true;
        }
        self.star_dom = parts[3] == "*";
        self.star_year = parts[6] == "*";
        if parts[4].encode_utf16().count() >= 3 {
            parts[4] = replace_alpha_months(&parts[4]);
        }
        if parts[5].encode_utf16().count() >= 3 {
            parts[5] = replace_alpha_days(&parts[5], self.alternative_weekdays);
        }
        if let Some(rest) = parts[5].strip_prefix('+') {
            self.use_and_logic = true;
            parts[5] = rest.to_string();
            if parts[5].is_empty() {
                return type_error("CronPattern: Day-of-week field cannot be empty after '+' modifier.");
            }
        }
        self.star_dow = parts[5] == "*";
        // After the star flags: a `?` day still counts as a restricted one.
        for part in &mut parts {
            *part = part.replace('?', "*");
        }
        match self.mode {
            CronMode::FivePart => {
                parts[0] = "0".into();
                parts[6] = "*".into();
            }
            CronMode::SixPart | CronMode::FiveOrSixParts => parts[6] = "*".into(),
            CronMode::SixOrSevenParts | CronMode::SevenPart | CronMode::Auto => {}
        }
        for (i, part) in parts.iter().enumerate() {
            let illegal = |c: char| {
                !(c.is_ascii_digit() || "/*,-".contains(c) || (i == 3 && "WwLl".contains(c)) || (i == 5 && "#Ll".contains(c)))
            };
            if part.contains(illegal) {
                return type_error(format!("CronPattern: configuration entry {i} ({part}) contains illegal characters."));
            }
        }
        self.part_to_array(Part::Second, &parts[0], 0, 1)?;
        self.part_to_array(Part::Minute, &parts[1], 0, 1)?;
        self.part_to_array(Part::Hour, &parts[2], 0, 1)?;
        self.part_to_array(Part::Day, &parts[3], -1, 1)?;
        self.part_to_array(Part::Month, &parts[4], -1, 1)?;
        self.part_to_array(Part::DayOfWeek, &parts[5], if self.alternative_weekdays { -1 } else { 0 }, ANY_OCCURRENCE)?;
        self.part_to_array(Part::Year, &parts[6], 0, 1)
    }

    pub(crate) fn part(&self, part: Part) -> &[u8] {
        match part {
            Part::Second => &self.second,
            Part::Minute => &self.minute,
            Part::Hour => &self.hour,
            Part::Day => &self.day,
            Part::Month => &self.month,
            Part::DayOfWeek => &self.day_of_week,
            Part::Year => &self.year,
            Part::NearestWeekdays => &self.nearest_weekdays,
        }
    }
    fn part_mut(&mut self, part: Part) -> &mut [u8] {
        match part {
            Part::Second => &mut self.second,
            Part::Minute => &mut self.minute,
            Part::Hour => &mut self.hour,
            Part::Day => &mut self.day,
            Part::Month => &mut self.month,
            Part::DayOfWeek => &mut self.day_of_week,
            Part::Year => &mut self.year,
            Part::NearestWeekdays => &mut self.nearest_weekdays,
        }
    }

    fn part_to_array(&mut self, part: Part, conf: &str, offset: i64, default: u8) -> Result<()> {
        if conf.is_empty() && !(part == Part::Day && (self.last_day_of_month || self.last_weekday)) {
            return type_error(format!("CronPattern: configuration entry {} ({conf}) is empty, check for trailing spaces.", part.name()));
        }
        if conf == "*" {
            self.part_mut(part).fill(default);
            return Ok(());
        }
        let (range, step) = (conf.contains('-'), conf.contains('/'));
        if conf.contains(',') {
            for item in conf.split(',') {
                self.part_to_array(part, item, offset, default)?;
            }
            Ok(())
        } else if range && step {
            self.handle_range_with_stepping(conf, part, offset, default)
        } else if range {
            self.handle_range(conf, part, offset, default)
        } else if step {
            self.handle_stepping(conf, part, offset, default)
        } else if !conf.is_empty() {
            self.handle_number(conf, part, offset, default)
        } else {
            Ok(())
        }
    }

    fn handle_number(&mut self, conf: &str, part: Part, offset: i64, default: u8) -> Result<()> {
        let (value, nth) = extract_nth(conf, part)?;
        let nearest = has_w(conf);
        if part != Part::Day && nearest {
            return type_error("CronPattern: Nearest weekday modifier (W) only allowed in day-of-month.");
        }
        let part = if nearest { Part::NearestWeekdays } else { part };
        let index = parse_int(value) + offset as f64;
        if index.is_nan() {
            return type_error(format!("CronPattern: {} is not a number: '{conf}'", part.name()));
        }
        self.set_part(part, index, nth, default)
    }

    fn set_part(&mut self, part: Part, index: f64, nth: Option<&str>, default: u8) -> Result<()> {
        if part == Part::DayOfWeek {
            let index = if index == 7.0 { 0.0 } else { index };
            if !(0.0..=6.0).contains(&index) {
                return Err(Error::range_error(format!("CronPattern: Invalid value for dayOfWeek: {}", number(index))));
            }
            return self.set_nth_weekday_of_month(index as usize, nth, default);
        }
        let (min, max) = match part {
            Part::Second | Part::Minute => (0.0, 60.0),
            Part::Hour => (0.0, 24.0),
            Part::Month => (0.0, 12.0),
            Part::Year => (1.0, 10_000.0),
            _ => (0.0, 31.0),
        };
        if index < min || index >= max {
            let range = if part == Part::Year { " (supported range: 1-9999)" } else { "" };
            return Err(Error::range_error(format!("CronPattern: Invalid value for {}: {}{range}", part.name(), number(index))));
        }
        self.part_mut(part)[index as usize] = default;
        Ok(())
    }

    fn set_nth_weekday_of_month(&mut self, weekday: usize, nth: Option<&str>, default: u8) -> Result<()> {
        let slot = &mut self.day_of_week[weekday];
        let Some(nth) = nth else {
            *slot = default;
            return Ok(());
        };
        if nth.eq_ignore_ascii_case("L") {
            *slot |= LAST_OCCURRENCE;
            return Ok(());
        }
        // `Number(nth)`: only digits are numbers among the characters allowed here.
        let n = if nth.bytes().all(|b| b.is_ascii_digit()) { parse_int(nth) } else { f64::NAN };
        if n > 0.0 && n < 6.0 {
            *slot |= OCCURRENCES[n as usize - 1];
            return Ok(());
        }
        type_error(format!("CronPattern: nth weekday out of range, should be 1-5 or L. Value: {nth}, Type: string"))
    }

    fn validate_range(&self, lower: f64, upper: f64, steps: Option<f64>, part: Part, conf: &str) -> Result<()> {
        if lower > upper {
            return type_error(format!("CronPattern: From value is larger than to value: '{conf}'"));
        }
        if let Some(steps) = steps {
            if steps == 0.0 {
                return type_error("CronPattern: Syntax error, illegal stepping: 0");
            }
            let length = self.part(part).len();
            if steps > length as f64 {
                return type_error(format!("CronPattern: Syntax error, steps cannot be greater than maximum value of part ({length})"));
            }
        }
        Ok(())
    }

    fn handle_range_with_stepping(&mut self, conf: &str, part: Part, offset: i64, default: u8) -> Result<()> {
        if has_w(conf) {
            return type_error("CronPattern: Syntax error, W is not allowed in ranges with stepping.");
        }
        let (range, nth) = extract_nth(conf, part)?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let parsed = range.split_once('-').and_then(|(from, rest)| rest.split_once('/').map(|(to, step)| (from, to, step)));
        let Some((from, to, step)) = parsed.filter(|(a, b, c)| digits(a) && digits(b) && digits(c)) else {
            return type_error(format!("CronPattern: Syntax error, illegal range with stepping: '{conf}'"));
        };
        let (lower, upper, step) = (parse_int(from) + offset as f64, parse_int(to) + offset as f64, parse_int(step));
        self.validate_range(lower, upper, Some(step), part, conf)?;
        let mut index = lower;
        while index <= upper {
            self.set_part(part, index, nth, default)?;
            index += step;
        }
        Ok(())
    }

    fn handle_range(&mut self, conf: &str, part: Part, offset: i64, default: u8) -> Result<()> {
        if has_w(conf) {
            return type_error("CronPattern: Syntax error, W is not allowed in a range.");
        }
        let (range, nth) = extract_nth(conf, part)?;
        let ends: Vec<&str> = range.split('-').collect();
        let [from, to] = ends[..] else {
            return type_error(format!("CronPattern: Syntax error, illegal range: '{conf}'"));
        };
        let (lower, upper) = (parse_int(from) + offset as f64, parse_int(to) + offset as f64);
        if lower.is_nan() {
            return type_error("CronPattern: Syntax error, illegal lower range (NaN)");
        }
        if upper.is_nan() {
            return type_error("CronPattern: Syntax error, illegal upper range (NaN)");
        }
        self.validate_range(lower, upper, None, part, conf)?;
        let mut index = lower;
        while index <= upper {
            self.set_part(part, index, nth, default)?;
            index += 1.0;
        }
        Ok(())
    }

    fn handle_stepping(&mut self, conf: &str, part: Part, offset: i64, default: u8) -> Result<()> {
        if has_w(conf) {
            return type_error("CronPattern: Syntax error, W is not allowed in parts with stepping.");
        }
        let (stepping, nth) = extract_nth(conf, part)?;
        let halves: Vec<&str> = stepping.split('/').collect();
        let [mut prefix, step] = halves[..] else {
            return type_error(format!("CronPattern: Syntax error, illegal stepping: '{conf}'"));
        };
        if self.sloppy_ranges {
            if prefix.is_empty() {
                prefix = "*";
            }
        } else if prefix != "*" {
            let kind = if prefix.is_empty() { "missing" } else { "numeric" };
            return type_error(format!(
                "CronPattern: Syntax error, stepping with {kind} prefix ('{conf}') is not allowed. Use wildcard (*/step) or range (min-max/step) instead."
            ));
        }
        let start = if prefix == "*" { 0.0 } else { parse_int(prefix) + offset as f64 };
        let step = parse_int(step);
        if step.is_nan() {
            return type_error("CronPattern: Syntax error, illegal stepping: (NaN)");
        }
        let length = self.part(part).len() as f64;
        self.validate_range(0.0, length - 1.0, Some(step), part, conf)?;
        let mut index = start;
        while index < length {
            self.set_part(part, index, nth, default)?;
            index += step;
        }
        Ok(())
    }
}

/// `5#2` → (`5`, `2`), `5L` → (`5`, `L`); an empty nth means none.
fn extract_nth(conf: &str, part: Part) -> Result<(&str, Option<&str>)> {
    if conf.contains('#') {
        if part != Part::DayOfWeek {
            return Err(Error::new("CronPattern: nth (#) only allowed in day-of-week field"));
        }
        let mut pieces = conf.split('#');
        let value = pieces.next().unwrap_or("");
        return Ok((value, pieces.next().filter(|nth| !nth.is_empty())));
    }
    if let Some(value) = conf.strip_suffix(['L', 'l']) {
        if part != Part::DayOfWeek {
            return Err(Error::new("CronPattern: L modifier only allowed in day-of-week field (use L alone for day-of-month)"));
        }
        return Ok((value, Some("L")));
    }
    Ok((conf, None))
}

fn replace_alpha_days(conf: &str, quartz: bool) -> String {
    let days = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let mut out = if quartz { conf.to_string() } else { replace_ci(conf, "-sun", "-7") };
    for (i, day) in days.iter().enumerate() {
        out = replace_ci(&out, day, &(i + usize::from(quartz)).to_string());
    }
    out
}

fn replace_alpha_months(conf: &str) -> String {
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    months.iter().enumerate().fold(conf.to_string(), |out, (i, month)| replace_ci(&out, month, &(i + 1).to_string()))
}

fn expand_nickname(pattern: &str) -> Result<&str> {
    Ok(match pattern.trim_matches(is_space).to_lowercase().as_str() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        "@reboot" => {
            return type_error(
                "CronPattern: @reboot is not supported in this environment. This is an event-based trigger that requires system startup detection.",
            );
        }
        _ => pattern,
    })
}
