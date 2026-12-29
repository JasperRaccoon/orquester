//! The time zones of the Node this daemon replaces: same accepted names, same canonical names, same tzdata
//! version (`data/zones.txt`, read out of Node's own ICU by `tests/oracle/zones.mjs`; rerun it on a Node upgrade).
//! `chrono-tz` lags the tzdata releases (Vancouver, Edmonton and Casablanca changed in 2026), so it is not used.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

const DATA: &str = include_str!("../data/zones.txt");
const DAY_MS: i64 = 86_400_000;

/// The first `weekday` on or after the 1st of `month` (0-based) plus `day` days, at `second` of the UTC day.
struct Rule {
    month: i64,
    day: i64,
    weekday: i64,
    second: i64,
    offset: i32,
}
struct Data {
    initial: i32,
    /// `(utc second, offset from then on)`.
    transitions: Vec<(i64, i32)>,
    rule_start: i64,
    rules: Vec<Rule>,
}
struct Entry {
    name: &'static str,
    canonical: &'static str,
    data: usize,
}
struct Table {
    raw: Vec<&'static str>,
    parsed: Vec<OnceLock<Data>>,
    entries: Vec<Entry>,
    by_name: HashMap<String, usize>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let (mut raw, mut entries, mut by_name) = (Vec::new(), Vec::new(), HashMap::new());
    for line in DATA.lines() {
        if let Some(rest) = line.strip_prefix("D ") {
            raw.push(rest.split_once(' ').map_or("", |(_, body)| body));
        } else if let Some(rest) = line.strip_prefix("Z ") {
            let mut parts = rest.split(' ');
            if let (Some(name), Some(canonical), Some(Ok(data))) = (parts.next(), parts.next(), parts.next().map(str::parse)) {
                by_name.insert(name.to_ascii_uppercase(), entries.len());
                entries.push(Entry { name, canonical, data });
            }
        }
    }
    let parsed = raw.iter().map(|_| OnceLock::new()).collect();
    Table { raw, parsed, entries, by_name }
});

fn parse(body: &str) -> Data {
    let mut parts = body.split(' ');
    let initial = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let (mut rule_start, mut rules) = (i64::MAX, Vec::new());
    if let Some((start, list)) = parts.next().and_then(|p| p.split_once('@')) {
        rule_start = start.parse().unwrap_or(i64::MAX);
        for rule in list.split('|') {
            let n: Vec<i64> = rule.split(',').filter_map(|v| v.parse().ok()).collect();
            if let [month, day, weekday, second, offset] = n[..] {
                rules.push(Rule { month, day, weekday, second, offset: offset as i32 });
            }
        }
    }
    let mut at = days_from_civil(1800, 1, 1) * 86_400;
    let transitions = parts
        .filter_map(|p| {
            let (delta, offset) = p.split_once(':')?;
            at += i64::from_str_radix(delta, 36).ok()?;
            Some((at, offset.parse().ok()?))
        })
        .collect();
    Data { initial, transitions, rule_start, rules }
}

fn data(index: usize) -> &'static Data {
    TABLE.parsed[index].get_or_init(|| parse(TABLE.raw[index]))
}

impl Rule {
    fn at(&self, year: i64) -> i64 {
        let start = days_from_civil(year, self.month + 1, 1) + self.day;
        (start + (self.weekday - weekday(start)).rem_euclid(7)) * 86_400 + self.second
    }
}

impl Data {
    /// `(offset, start of the span it holds for)`; the start is `i64::MIN` before the first transition.
    fn span(&self, second: i64) -> (i32, i64) {
        if second >= self.rule_start {
            let year = civil_from_days(second.div_euclid(86_400)).0;
            let mut best = (self.initial, i64::MIN);
            for y in [year - 1, year, year + 1] {
                for rule in &self.rules {
                    let at = rule.at(y);
                    if at <= second && at > best.1 {
                        best = (rule.offset, at);
                    }
                }
            }
            return best;
        }
        let next = self.transitions.partition_point(|(at, _)| *at <= second);
        match next.checked_sub(1).and_then(|i| self.transitions.get(i)) {
            Some((at, offset)) => (*offset, *at),
            None => (self.initial, i64::MIN),
        }
    }
}

#[derive(Clone)]
enum Kind {
    Named(usize),
    Fixed(i32),
}

/// A time zone `Intl.DateTimeFormat({ timeZone })` accepts. Cheap to clone.
#[derive(Clone)]
pub struct Zone {
    kind: Kind,
    canonical: std::borrow::Cow<'static, str>,
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        self.canonical == other.canonical
    }
}
impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Zone({})", self.canonical)
    }
}

/// The wall clock of an instant: proleptic Gregorian, `month` 1-12, `weekday` 0 = Sunday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    pub weekday: u32,
}

impl Zone {
    /// The zone Node resolves `name` to (any case; `Europe/Berlin`, `EST5EDT`, `+05:30`, …), or `None` where
    /// `new Intl.DateTimeFormat("en-US", { timeZone: name })` throws `Invalid time zone specified: <name>`.
    pub fn find(name: &str) -> Option<Zone> {
        if name.starts_with(['+', '-', '\u{2212}']) {
            return Self::fixed(&name.replacen('\u{2212}', "-", 1));
        }
        let entry = TABLE.entries.get(*TABLE.by_name.get(&name.to_ascii_uppercase())?)?;
        Some(Zone { kind: Kind::Named(entry.data), canonical: entry.canonical.into() })
    }
    /// `TZ` and file names match case-sensitively, unlike `Intl`'s option.
    fn find_exact(name: &str) -> Option<Zone> {
        let index = *TABLE.by_name.get(&name.to_ascii_uppercase())?;
        (TABLE.entries.get(index)?.name == name).then(|| Zone::find(name)).flatten()
    }
    /// `±HH`, `±HHMM` or `±HH:MM`.
    fn fixed(name: &str) -> Option<Zone> {
        let digits = match name.as_bytes() {
            [_, a, b] => [*a, *b, b'0', b'0'],
            [_, a, b, c, d] | [_, a, b, b':', c, d] => [*a, *b, *c, *d],
            _ => return None,
        };
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let n = |i: usize| i32::from(digits[i] - b'0');
        let (hours, minutes) = (n(0) * 10 + n(1), n(2) * 10 + n(3));
        if hours > 23 || minutes > 59 {
            return None;
        }
        let negative = name.starts_with('-') && hours + minutes > 0;
        let seconds = (hours * 60 + minutes) * 60;
        Some(Self::at_offset(if negative { -seconds } else { seconds }))
    }
    /// Always `seconds` east of UTC, named `±HH:MM`.
    fn at_offset(seconds: i32) -> Zone {
        let (sign, minutes) = (if seconds < 0 { '-' } else { '+' }, seconds.abs() / 60);
        Zone { kind: Kind::Fixed(seconds), canonical: format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60).into() }
    }
    pub fn utc() -> Zone {
        Zone { kind: Kind::Fixed(0), canonical: "UTC".into() }
    }
    /// The process's own zone, as Node picks it: `TZ`, else `/etc/localtime`, else UTC. A `TZ` that is a zone file's path stands for
    /// the zone's name, where Node reads only the standard time.
    pub fn system() -> Zone {
        if let Ok(tz) = std::env::var("TZ") {
            let tz = zone_of_file(&tz).unwrap_or(tz);
            if is_zone_id(&tz) {
                let id = tz.strip_prefix(':').unwrap_or(&tz);
                let id = id.strip_prefix("posix/").or_else(|| id.strip_prefix("right/")).unwrap_or(id);
                let offset = c_library_offset();
                return match Zone::find_exact(id) {
                    // A short name the C library reads as another offset (`JST`, which has no zone file): the zone's name, that offset.
                    Some(zone) if (3..=4).contains(&id.len()) && zone.standard_offset() != offset => Zone { kind: Kind::Fixed(offset), ..zone },
                    Some(zone) => zone,
                    None if offset == 0 => Zone::utc(),
                    // `JST-9`, or the path of a file that is no named zone: the C library's standard time, all year.
                    None => Zone::at_offset(offset),
                };
            }
        }
        static HOST: LazyLock<Zone> = LazyLock::new(|| host_zone().unwrap_or_else(Zone::utc));
        HOST.clone()
    }
    /// The offset without daylight saving time, this year.
    fn standard_offset(&self) -> i32 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        self.offset_seconds(now).min(self.offset_seconds(now + 182 * DAY_MS))
    }
    /// The canonical name: `resolvedOptions().timeZone`.
    pub fn name(&self) -> &str {
        &self.canonical
    }
    /// Seconds east of UTC at an instant (epoch milliseconds).
    pub fn offset_seconds(&self, utc_ms: i64) -> i32 {
        match self.kind {
            Kind::Fixed(offset) => offset,
            Kind::Named(index) => data(index).span(utc_ms.div_euclid(1000)).0,
        }
    }
    /// The instant's wall clock, as an epoch in "local milliseconds" (what `Date.UTC(...localFields)` gives).
    pub fn to_local_ms(&self, utc_ms: i64) -> i64 {
        utc_ms + i64::from(self.offset_seconds(utc_ms)) * 1000
    }
    /// The instant of a wall clock, as JS's `new Date(y, m, d, …)` resolves it: a time a fall-back repeats is its
    /// first occurrence, a time a spring-forward skips is read with the offset before the change.
    pub fn from_local_ms(&self, local_ms: i64) -> i64 {
        let before = i64::from(self.offset_seconds(local_ms - DAY_MS)) * 1000;
        let after = i64::from(self.offset_seconds(local_ms + DAY_MS)) * 1000;
        for offset in [before, after] {
            if self.to_local_ms(local_ms - offset) == local_ms {
                return local_ms - offset;
            }
        }
        local_ms - before
    }
    /// The instant's wall-clock fields.
    pub fn fields(&self, utc_ms: i64) -> Fields {
        fields_of(self.to_local_ms(utc_ms))
    }
}

/// `Date`'s UTC getters over an epoch in milliseconds.
pub fn fields_of(ms: i64) -> Fields {
    let days = ms.div_euclid(DAY_MS);
    let rest = ms.rem_euclid(DAY_MS) as u32;
    let (year, month, day) = civil_from_days(days);
    Fields {
        year,
        month: month as u32,
        day: day as u32,
        hour: rest / 3_600_000,
        minute: rest / 60_000 % 60,
        second: rest / 1000 % 60,
        millisecond: rest % 1000,
        weekday: weekday(days) as u32,
    }
}

/// Every accepted name with its canonical one, sorted by name.
pub fn names() -> impl Iterator<Item = (&'static str, &'static str)> {
    TABLE.entries.iter().map(|e| (e.name, e.canonical))
}

/// Days since the epoch of a proleptic Gregorian date; `month` is 1-12.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The proleptic Gregorian `(year, month 1-12, day)` of a day number.
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1)
}

/// 0 = Sunday.
fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// ICU's `isValidOlsonID`: a `TZ` with more than two digits at its end is a rule string (`CST6CDT5,J129`), which it
/// ignores for the host's zone.
fn is_zone_id(tz: &str) -> bool {
    let digits = tz.trim_start_matches(|c: char| !c.is_ascii_digit() && c != ',');
    digits.len() <= 2 && !digits.contains(|c: char| !c.is_ascii_digit()) || ["PST8PDT", "MST7MDT", "CST6CDT", "EST5EDT"].contains(&tz)
}

/// The zone whose file `tz` is the path of (`:/etc/localtime`, links followed), or a copy of. The last answer is kept: every local time asks.
pub fn zone_of_file(tz: &str) -> Option<String> {
    static LAST: Mutex<Option<(String, Option<String>)>> = Mutex::new(None);
    let path = tz.strip_prefix(':').unwrap_or(tz);
    if !path.starts_with('/') {
        return None;
    }
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, name)) = last.as_ref().filter(|(asked, _)| asked == tz) {
        return name.clone();
    }
    let name = std::fs::canonicalize(path).ok().and_then(|file| match zone_name(file.to_str()?) {
        Some(name) => Some(name.to_owned()),
        None => zone_of_copy(&file),
    });
    *last = Some((tz.to_owned(), name.clone()));
    name
}

/// The zone a file under a `zoneinfo` directory describes.
fn zone_name(file: &str) -> Option<&str> {
    let (_, name) = file.split_once("/zoneinfo/")?;
    Some(name.strip_prefix("posix/").or_else(|| name.strip_prefix("right/")).unwrap_or(name))
}

/// Seconds east of UTC of the standard time the C library reads in `TZ`.
fn c_library_offset() -> i32 {
    unsafe extern "C" {
        fn tzset();
        #[link_name = "timezone"]
        static SECONDS_WEST: std::ffi::c_long;
    }
    // SAFETY: POSIX's own function and global; `tzset` takes the C library's lock, and no thread sets `TZ` meanwhile.
    unsafe {
        tzset();
        -(std::ptr::read_volatile(&raw const SECONDS_WEST) as i32)
    }
}

fn host_zone() -> Option<Zone> {
    let localtime = std::fs::canonicalize("/etc/localtime").ok()?;
    let text = localtime.to_str()?;
    if let Some(name) = zone_name(text) {
        return Some(Zone::find_exact(name).unwrap_or_else(Zone::utc));
    }
    // A copy instead of a link.
    Zone::find_exact(&zone_of_copy(&localtime)?)
}

/// The first zone, by name, whose file in the system's zoneinfo directory has the bytes of `file`.
fn zone_of_copy(file: &Path) -> Option<String> {
    let bytes = file.is_file().then(|| std::fs::read(file).ok())??;
    same_file(Path::new("/usr/share/zoneinfo"), "", &bytes)
}

fn same_file(dir: &Path, prefix: &str, bytes: &[u8]) -> Option<String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if ["posixrules", "localtime", "posix", "right"].contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let found = if path.is_dir() {
            same_file(&path, &format!("{prefix}{name}/"), bytes)
        } else if path.metadata().is_ok_and(|m| m.len() == bytes.len() as u64) && std::fs::read(&path).is_ok_and(|b| b == bytes) {
            Some(format!("{prefix}{name}")).filter(|name| Zone::find_exact(name).is_some())
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}
