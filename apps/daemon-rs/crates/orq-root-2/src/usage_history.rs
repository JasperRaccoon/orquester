//! Port of apps/daemon/src/usage-history.ts: the usage ledger, the hourly token buckets the Usage view reads
//! (`<appdir>/daemon/usage-history.json`, 0600). The Claude CLI deletes transcripts after 30 days; the ledger keeps what the
//! scanners once saw.
//!
//! A bucket is one (source, agent, raw model, speed, UTC hour, cwd): only what a record says of itself, never what is derived
//! from settings, so the same usage always lands in the same bucket. After a scan the live records are merged by a high-water
//! rule: the live bucket replaces the stored one unless the stored one has more requests (its transcript was deleted or
//! truncated), session sets are unioned, and stored buckets with no live counterpart are kept. Projects, aliases and prices apply
//! at query time.
//!
//! The file's format (and what of a newer writer's it keeps) is `parse_usage_history_file` in `config_pkg`.
use crate::usage_records::{HOUR_MS, UsageRecord, UsageRecordSource};
use indexmap::map::Entry;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    UsageCostParts, UsageCostSource, UsageHistoryBucket, UsageHistoryProjectBucket, UsageHistoryResolution, UsageHistoryResponse, UsageHistoryScope, UsageHistorySessions,
    UsageHistorySource, UsagePriceModelInfo, UsagePriceStatus, UsageSpeed, UsageTokenCostSource, UsageTokenTotals,
};
use orq_config_3::config_pkg::{
    USAGE_HISTORY_SUM_FIELDS, UsageHistoryFile, UsageHistoryFileRead, UsageHistoryRow, UsageHistorySource as Source, UsageHistorySpeed as Speed,
    UsageHistorySums as Sums, parse_usage_history_file, serialize_usage_history_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_1::usage_pricing::{PricedSlice, SliceTokens, UsageRateSource, canonical_model, override_for, price_slice, resolve_pricing_key};
use rt::console::Logger;
use rt::date::{self, Date};
use rt::fs::{self, constants, sync};
use rt::intl::{DateTimeFormat, DateTimeFormatOptions, locale_compare};
use rt::json::{self, Value};
use rt::time::{Timer, set_timeout};
use rt::{Promise, num, path, sort, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

const DAY_HOURS: i64 = 24;
/// Buckets older than this are dropped.
const RETENTION_HOURS: i64 = 120 * DAY_HOURS;
/// The prices response lists the models of this many recent days.
const SEEN_MODELS_HOURS: i64 = 90 * DAY_HOURS;
/// At most one write per this long.
const WRITE_INTERVAL_MS: i64 = 60_000;
/// A finished scan is merged at most this often, unless a reader asks first.
const SCAN_INGEST_INTERVAL_MS: i64 = 5 * 60_000;
const MAX_RANGE_DAYS: i64 = 90;

/// Shown even before they have data: where each agent's usage comes from.
const KNOWN_SOURCES: [(&str, Source); 4] =
    [("claude", Source::Transcripts), ("codex", Source::Transcripts), ("grok", Source::OrquesterChats), ("opencode", Source::OrquesterChats)];

/// What tells one bucket from another.
#[derive(Clone, PartialEq, Eq, Hash)]
struct BucketKey {
    source: Source,
    agent: String,
    model: String,
    speed: Speed,
    hour: i64,
    /// "" when unknown.
    cwd: String,
}
impl BucketKey {
    /// The order buckets of one hour are written in. NUL never occurs in a model id or a path.
    fn text(&self) -> String {
        format!("{}|{}|{}|{}|{}\0{}", self.source.as_str(), self.agent, self.model, self.speed.as_str(), self.hour, self.cwd)
    }
}
/// A file row, with its sessions as a set.
#[derive(Default)]
struct Bucket {
    sums: Sums,
    sessions: IndexSet<String>,
    /// Trailing columns a newer writer added, written back as read.
    tail: Option<Vec<Value>>,
}

fn add_sums(into: &mut Sums, from: &Sums) {
    for field in USAGE_HISTORY_SUM_FIELDS {
        into[*field] += from[*field];
    }
}
fn sums_of(record: &UsageRecord) -> Sums {
    Sums {
        input: record.input as f64,
        cache_read: record.cache_read as f64,
        cache_write: record.cache_write as f64,
        cache_write_1h: record.cache_write1h as f64,
        output: record.output as f64,
        reasoning: record.reasoning as f64,
        requests: record.requests as f64,
        reported_cost_usd: if record.reported_cost_usd.is_finite() { record.reported_cost_usd } else { 0.0 },
        reported_requests: record.reported_requests as f64,
    }
}
fn processed(s: &Sums) -> f64 {
    s.input + s.cache_read + s.cache_write + s.output
}
fn tokens_of(s: &Sums) -> UsageTokenTotals {
    UsageTokenTotals {
        input: s.input as i64,
        cache_read: s.cache_read as i64,
        cache_write: s.cache_write as i64,
        cache_write1h: s.cache_write_1h as i64,
        output: s.output as i64,
        reasoning: s.reasoning as i64,
    }
}
fn scope_of(source: Source) -> UsageHistoryScope {
    match source {
        Source::Transcripts => UsageHistoryScope::Transcripts,
        Source::OrquesterChats => UsageHistoryScope::OrquesterChats,
    }
}
fn speed_of(speed: Speed) -> UsageSpeed {
    match speed {
        Speed::Standard => UsageSpeed::Standard,
        Speed::Fast => UsageSpeed::Fast,
        Speed::Ultrafast => UsageSpeed::Ultrafast,
    }
}

// --- ranges and zones ---------------------------------------------------------

/// A parsed `range`: 24 UTC hours, or `days` local days.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsageHistoryRange {
    Hour { label: String },
    Day { label: String, days: i64 },
}
impl UsageHistoryRange {
    /// As requested.
    pub fn label(&self) -> &str {
        match self {
            Self::Hour { label } | Self::Day { label, .. } => label,
        }
    }
    /// What a period is.
    pub fn resolution(&self) -> UsageHistoryResolution {
        match self {
            Self::Hour { .. } => UsageHistoryResolution::Hour,
            Self::Day { .. } => UsageHistoryResolution::Day,
        }
    }
}

/// `24h`, or `<N>d` with 1 ≤ N ≤ 90; `None` for anything else (or nothing).
pub fn parse_usage_history_range(raw: Option<&str>) -> Option<UsageHistoryRange> {
    let label = raw?.to_owned();
    if label == "24h" {
        return Some(UsageHistoryRange::Hour { label });
    }
    let days = num::number(rt::re!(r"^([1-9]\d?)d$").exec(&label)?.str(1)) as i64;
    (days <= MAX_RANGE_DAYS).then_some(UsageHistoryRange::Day { label, days })
}

/// The zone as Intl names it; an invalid or missing one is UTC.
fn zone_of(time_zone: Option<&str>) -> rt::Result<DateTimeFormat> {
    let format = |zone: &str| {
        let time_zone = Some(zone.to_owned());
        DateTimeFormat::new(DateTimeFormatOptions { time_zone, ..Default::default() })
    };
    match time_zone.filter(|zone| !zone.is_empty()).map(format) {
        Some(Ok(zone)) => Ok(zone),
        _ => format("UTC"),
    }
}

#[derive(Clone, Copy)]
struct Day {
    year: i64,
    /// 1 to 12.
    month: i64,
    day: i64,
}
impl Day {
    /// Moved by `delta` calendar days (UTC arithmetic: no DST).
    fn add(self, delta: i64) -> Self {
        let date = Date::from_ms(date::utc(self.year, self.month - 1, self.day + delta, 0, 0, 0, 0));
        Self { year: date.get_utc_full_year(), month: date.get_utc_month() + 1, day: date.get_utc_date() }
    }
    /// "YYYY-MM-DD".
    fn text(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
    /// The instant it starts in `zone`.
    fn start(self, zone: &DateTimeFormat) -> i64 {
        let target = date::utc(self.year, self.month - 1, self.day, 0, 0, 0, 0);
        let mut at = target;
        // Two passes: the offset at the first guess, then at the corrected instant (a DST change between).
        for _ in 0..2 {
            at = target - (wall(zone, at).1 - at);
        }
        // Still short of midnight: a DST change skips it, and the day starts at the change.
        at + (target - wall(zone, at).1).max(0)
    }
}

/// The wall-clock day of `ms` in `zone`, and its wall-clock time read as UTC.
fn wall(zone: &DateTimeFormat, ms: i64) -> (Day, i64) {
    let fields = Date::from_ms(ms).fields_in(zone.zone()).unwrap_or_else(|| date::fields(ms as f64));
    let day = Day { year: fields.year, month: fields.month + 1, day: fields.day };
    (day, date::utc(fields.year, fields.month, fields.day, fields.hours, fields.minutes, fields.seconds, 0))
}

// --- projects -----------------------------------------------------------------

/// "<workspace>/<project>" when `cwd` lies two or more segments under `root`.
fn project_under(root: &str, cwd: &str) -> Option<String> {
    let rel = path::relative(root, cwd);
    if rel.is_empty() || rel.starts_with("..") || path::is_absolute(&rel) {
        return None;
    }
    let mut segments = rel.split('/');
    Some(format!("{}/{}", segments.next()?, segments.next()?))
}

// --- the ledger ---------------------------------------------------------------

/// The constructor argument of [`UsageHistory`].
#[derive(Clone)]
pub struct UsageHistoryOptions {
    pub path: String,
    /// The workspaces root, read on each query (it can change at runtime).
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    /// `Date.now` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The argument of [`UsageHistory::query`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageHistoryQuery {
    pub range: UsageHistoryRange,
    /// IANA zone the days are cut in (invalid or missing: UTC).
    pub time_zone: Option<String>,
    /// The first transcript scan has not finished: totals may still grow.
    pub scanning: bool,
}

struct RootCache {
    raw: String,
    real: String,
}

/// The ledger. A source is told apart by identity: always pass clones of the same `Rc`.
pub struct UsageHistory {
    opts: UsageHistoryOptions,
    buckets: RefCell<IndexMap<BucketKey, Bucket>>,
    recorded_since: RefCell<Option<String>>,
    /// What of the file this version can't read (unknown fields, a newer writer's rows), written back.
    kept: RefCell<UsageHistoryFile>,
    /// False when the file could not be read or moved out of the way: never overwrite it.
    writable: Cell<bool>,
    dirty: Cell<bool>,
    timer: RefCell<Option<Timer>>,
    last_write_at: Cell<Option<i64>>,
    writing: RefCell<Promise<()>>,
    /// Sources whose records have been merged at least once.
    ingested: RefCell<Vec<Weak<dyn UsageRecordSource>>>,
    /// Sources with a finished scan not merged yet.
    pending: RefCell<Vec<Rc<dyn UsageRecordSource>>>,
    ingest_timer: RefCell<Option<Timer>>,
    last_ingest_at: Cell<Option<i64>>,
    root_cache: RefCell<Option<RootCache>>,
}

impl UsageHistory {
    pub fn new(opts: UsageHistoryOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            buckets: RefCell::default(),
            recorded_since: RefCell::default(),
            kept: RefCell::default(),
            writable: Cell::new(true),
            dirty: Cell::new(false),
            timer: RefCell::default(),
            last_write_at: Cell::new(None),
            writing: RefCell::new(Promise::resolved(())),
            ingested: RefCell::default(),
            pending: RefCell::default(),
            ingest_timer: RefCell::default(),
            last_ingest_at: Cell::new(None),
            root_cache: RefCell::default(),
        })
    }

    fn now(&self) -> i64 {
        self.opts.now.as_ref().map_or_else(date::now, |now| now())
    }
    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    /// Read the ledger. Never fails: a missing file is the first run; one that can't be read (EACCES, EIO) is never overwritten,
    /// the ledger only records in memory; one that does not parse is moved aside and the ledger starts empty.
    pub async fn load(&self) {
        let path = &self.opts.path;
        let text = match fs::read_file_to_string(path).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.writable.set(false);
                let why = error.code().map_or_else(|| error.to_string(), str::to_owned);
                self.warn(&format!("usage history: could not read {path} ({why}); not recording to it until the daemon restarts"));
                return;
            }
        };
        let (file, pruned) = match parse_usage_history_file(&json::parse(&text).unwrap_or_default(), Some(self.cutoff_hour())) {
            UsageHistoryFileRead::Ok { file, pruned } => (file, pruned),
            UsageHistoryFileRead::Err { version: None } => {
                return self.move_aside(&format!("{path}.corrupt-{}", self.now()), "did not parse", "").await;
            }
            UsageHistoryFileRead::Err { version: Some(version) } => {
                let version = num::to_string(version);
                return self.move_aside(&format!("{path}.v{version}.{}", self.now()), &format!("has version {version}"), ".bak").await;
            }
        };
        let UsageHistoryFile { recorded_since, rows, .. } = file;
        self.recorded_since.replace(recorded_since);
        self.kept.replace(UsageHistoryFile { recorded_since: None, rows: Vec::new(), ..file });
        if pruned {
            self.dirty.set(true);
        }
        let mut buckets = self.buckets.borrow_mut();
        for UsageHistoryRow { sums, source, agent, model, speed, hour, cwd, sessions, tail } in rows {
            let bucket = Bucket { sums, sessions: sessions.into_iter().collect(), tail };
            merge(&mut buckets, BucketKey { source, agent, model, speed, hour, cwd }, bucket);
        }
    }

    /// True once `source` delivered records (after its first full scan).
    pub fn has_ingested(&self, source: &dyn UsageRecordSource) -> bool {
        self.ingested.borrow().iter().any(|known| std::ptr::addr_eq(known.as_ptr(), source))
    }

    /// A source finished a scan. Its first records are merged at once; later ones at most every 5 minutes, or sooner when a reader
    /// asks ([`Self::ingest_pending`]): a merge walks every record, and scans come every 30 s while agents run.
    pub fn scanned(self: &Rc<Self>, source: Rc<dyn UsageRecordSource>) {
        if !self.has_ingested(&*source) {
            self.ingest(source);
            return;
        }
        {
            let mut pending = self.pending.borrow_mut();
            if !pending.iter().any(|known| Rc::ptr_eq(known, &source)) {
                pending.push(source);
            }
        }
        if self.ingest_timer.borrow().is_some() {
            return;
        }
        let delay = self.last_ingest_at.get().map_or(0, |at| (at + SCAN_INGEST_INTERVAL_MS - self.now()).max(0));
        let this = self.clone();
        let timer = set_timeout(delay, move || this.ingest_pending());
        self.ingest_timer.replace(Some(timer.unref()));
    }

    /// Merge the scans [`Self::scanned`] deferred (before the ledger is read or written out).
    pub fn ingest_pending(self: &Rc<Self>) {
        if let Some(timer) = self.ingest_timer.take() {
            timer.clear();
        }
        for source in self.pending.take() {
            self.ingest(source);
        }
    }

    /// Merge a source's live records (high-water rule). False when it has none yet (no full scan); a change is written within a
    /// minute.
    pub fn ingest(self: &Rc<Self>, source: Rc<dyn UsageRecordSource>) -> bool {
        let Some(records) = source.history_records() else { return false };
        self.pending.borrow_mut().retain(|known| !Rc::ptr_eq(known, &source));
        self.last_ingest_at.set(Some(self.now()));
        if !self.has_ingested(&*source) {
            self.ingested.borrow_mut().push(Rc::downgrade(&source));
        }
        let cutoff = self.cutoff_hour();
        let mut live: IndexMap<BucketKey, Bucket> = IndexMap::new();
        for record in records.iter().filter(|record| record.hour >= cutoff) {
            let Some(source) = Source::from_name(record.source.as_str()) else { continue };
            let key = BucketKey {
                source,
                agent: record.agent.clone(),
                model: record.model.clone(),
                speed: Speed::from_name(record.speed.as_str()).unwrap_or(Speed::Standard),
                hour: record.hour,
                cwd: record.cwd.clone().unwrap_or_default(),
            };
            let bucket = live.entry(key).or_default();
            add_sums(&mut bucket.sums, &sums_of(record));
            if let Some(session) = record.session.as_ref().filter(|session| !session.is_empty()) {
                if !bucket.sessions.contains(session) {
                    bucket.sessions.insert(session.clone());
                }
            }
        }
        let mut changed = self.prune(cutoff);
        {
            let mut buckets = self.buckets.borrow_mut();
            for (key, bucket) in live {
                changed |= merge(&mut buckets, key, bucket);
            }
        }
        if changed {
            self.mark_dirty();
        }
        true
    }

    /// Merge the deferred scans and write now what is pending (the daemon's stop).
    pub async fn flush(self: &Rc<Self>) {
        self.ingest_pending();
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if self.dirty.get() {
            self.write();
        }
        let writing = self.writing.borrow().clone();
        writing.await;
    }

    /// The range's buckets, after merging the scans [`Self::scanned`] deferred.
    pub fn query(self: &Rc<Self>, q: &UsageHistoryQuery) -> UsageHistoryResponse {
        self.ingest_pending();
        let now = self.now();
        let zone = zone_of(q.time_zone.as_deref());
        let zone_name = zone.as_ref().map_or("UTC", DateTimeFormat::time_zone).to_owned();
        let now_hour = now.div_euclid(HOUR_MS);
        let (periods, since, until, period_of): (Vec<String>, i64, i64, Box<dyn Fn(i64) -> Option<usize>>) = match (&q.range, zone) {
            (UsageHistoryRange::Day { days, .. }, Ok(zone)) => {
                let until_day = wall(&zone, now).0;
                let since_day = until_day.add(-(days - 1));
                let periods: Vec<String> = (0..*days).map(|i| since_day.add(i).text()).collect();
                let since = since_day.start(&zone);
                let until = until_day.add(1).start(&zone);
                let index: HashMap<String, usize> = periods.iter().cloned().enumerate().map(|(i, day)| (day, i)).collect();
                // An hour is in the local day its start instant falls on; a zone with a sub-hour offset (Asia/Kathmandu) is approximated
                // to whole hours. Hours near the window's edges are checked.
                let hours = since.div_euclid(HOUR_MS) - 1..=-(-until).div_euclid(HOUR_MS) + 1;
                let cache: RefCell<HashMap<i64, Option<usize>>> = RefCell::default();
                let period_of = move |hour: i64| {
                    if !hours.contains(&hour) {
                        return None;
                    }
                    *cache.borrow_mut().entry(hour).or_insert_with(|| index.get(&wall(&zone, hour * HOUR_MS).0.text()).copied())
                };
                (periods, since, until, Box::new(period_of))
            }
            _ => {
                let first = now_hour - (DAY_HOURS - 1);
                let periods = (first..=now_hour).map(|hour| date::iso(hour * HOUR_MS)).collect();
                let period_of = move |hour: i64| (first..=now_hour).contains(&hour).then(|| (hour - first) as usize);
                (periods, first * HOUR_MS, (now_hour + 1) * HOUR_MS, Box::new(period_of))
            }
        };

        // Resolved before the walk below: the workspaces root is the caller's to say.
        let cwds: HashSet<String> = self.buckets.borrow().keys().filter(|key| period_of(key.hour).is_some()).map(|key| key.cwd.clone()).collect();
        let projects: HashMap<String, String> = cwds
            .into_iter()
            .map(|cwd| {
                let project = if cwd.is_empty() { String::new() } else { self.project_of(&cwd) };
                (cwd, project)
            })
            .collect();

        let stored = self.buckets.borrow();
        let canonical: HashMap<&str, String> =
            stored.keys().map(|key| key.model.as_str()).collect::<HashSet<_>>().into_iter().map(|model| (model, canonical_model(model))).collect();
        let mut cells: IndexMap<(usize, &str, &str, UsageSpeed), Sums> = IndexMap::new();
        let mut project_cells: IndexMap<(&str, &str, &str, UsageSpeed), Sums> = IndexMap::new();
        // Ids are per agent: the same id under two agents is two sessions.
        type Ids<'a> = HashSet<(&'a str, &'a str)>;
        let mut total: Ids = HashSet::new();
        let mut by_agent: IndexMap<&str, Ids> = IndexMap::new();
        let mut by_model: IndexMap<(&str, &str), Ids> = IndexMap::new();
        let mut by_project: IndexMap<&str, Ids> = IndexMap::new();
        let mut by_project_agent: IndexMap<(&str, &str), Ids> = IndexMap::new();
        for (key, bucket) in stored.iter() {
            let Some(period) = period_of(key.hour) else { continue };
            let agent = key.agent.as_str();
            let model = canonical.get(key.model.as_str()).map_or(key.model.as_str(), String::as_str);
            let project = projects.get(&key.cwd).map_or("", String::as_str);
            let speed = speed_of(key.speed);
            add_sums(cells.entry((period, agent, model, speed)).or_default(), &bucket.sums);
            add_sums(project_cells.entry((project, agent, model, speed)).or_default(), &bucket.sums);
            if bucket.sessions.is_empty() {
                continue;
            }
            let sets = [
                &mut total,
                by_agent.entry(agent).or_default(),
                by_model.entry((agent, model)).or_default(),
                by_project.entry(project).or_default(),
                by_project_agent.entry((agent, project)).or_default(),
            ];
            for set in sets {
                set.extend(bucket.sessions.iter().map(|id| (agent, id.as_str())));
            }
        }

        let mut cells: Vec<_> = cells.into_iter().collect();
        sort::sort_by(&mut cells, |((period, agent, model, speed), _), (b, _)| {
            period
                .cmp(&b.0)
                .then_with(|| locale_compare(agent, b.1))
                .then_with(|| locale_compare(model, b.2))
                .then_with(|| locale_compare(speed.as_str(), b.3.as_str()))
        });
        let buckets = cells.into_iter().map(|((period, agent, model, speed), sums)| {
            let priced = price_cell(model, speed, &sums);
            UsageHistoryBucket {
                period: period as i64,
                agent: agent.to_owned(),
                model: model.to_owned(),
                speed,
                tokens: tokens_of(&sums),
                requests: sums.requests as i64,
                cost_usd: priced.cost_usd,
                cost: priced.cost,
                cost_source: priced.cost_source,
                cache_savings_usd: priced.cache_savings_usd,
                unpriced_tokens: priced.unpriced_tokens,
                standard_cost_usd: priced.standard_cost_usd,
            }
        });

        // Priced per speed (tiers bill differently), then summed per (project, agent, model).
        #[derive(Default)]
        struct ProjectTotal {
            sums: Sums,
            cost_usd: Option<f64>,
            unpriced_tokens: f64,
        }
        let mut project_totals: IndexMap<(&str, &str, &str), ProjectTotal> = IndexMap::new();
        for ((project, agent, model, speed), sums) in &project_cells {
            let total = project_totals.entry((project, agent, model)).or_default();
            add_sums(&mut total.sums, sums);
            let priced = price_cell(model, *speed, sums);
            if let Some(cost) = priced.cost_usd {
                total.cost_usd = Some(total.cost_usd.unwrap_or(0.0) + cost);
            }
            total.unpriced_tokens += priced.unpriced_tokens;
        }
        let mut project_totals: Vec<_> = project_totals.into_iter().collect();
        sort::sort_by(&mut project_totals, |(a, _), (b, _)| {
            locale_compare(a.0, b.0).then_with(|| locale_compare(a.1, b.1)).then_with(|| locale_compare(a.2, b.2))
        });
        let project_buckets = project_totals.into_iter().map(|((project, agent, model), total)| UsageHistoryProjectBucket {
            project: project.to_owned(),
            agent: agent.to_owned(),
            model: model.to_owned(),
            tokens: tokens_of(&total.sums),
            requests: total.sums.requests as i64,
            cost_usd: total.cost_usd,
            unpriced_tokens: total.unpriced_tokens,
        });

        let per_agent = |sets: IndexMap<(&str, &str), Ids>| sets.into_iter().map(|((agent, of), ids)| (format!("{agent}:{of}"), ids.len() as i64)).collect();
        let counts = |sets: IndexMap<&str, Ids>| sets.into_iter().map(|(key, ids)| (key.to_owned(), ids.len() as i64)).collect();
        UsageHistoryResponse {
            range: q.range.label().to_owned(),
            resolution: q.range.resolution(),
            time_zone: zone_name,
            since: date::iso(since),
            until: date::iso(until),
            periods,
            buckets: buckets.collect(),
            project_buckets: project_buckets.collect(),
            sessions: UsageHistorySessions {
                total: total.len() as i64,
                by_agent: counts(by_agent),
                by_model: per_agent(by_model),
                by_project: counts(by_project),
                by_project_agent: per_agent(by_project_agent),
            },
            sources: self.sources(),
            recorded_since: self.recorded_since.borrow().clone(),
            scanning: q.scanning,
            as_of: date::iso(now),
            cost_source: UsageTokenCostSource::ApiEquivalent,
        }
    }

    /// Every model in the last 90 days, by processed tokens descending, with how it is priced now.
    pub fn seen_models(self: &Rc<Self>) -> Vec<UsagePriceModelInfo> {
        self.ingest_pending();
        let since = self.now().div_euclid(HOUR_MS) - SEEN_MODELS_HOURS;
        let buckets = self.buckets.borrow();
        let mut seen: IndexMap<(&str, &str), (f64, bool)> = IndexMap::new();
        for (key, bucket) in buckets.iter().filter(|(key, _)| key.hour >= since) {
            let (tokens, reported) = seen.entry((&key.agent, &key.model)).or_default();
            *tokens += processed(&bucket.sums);
            *reported |= bucket.sums.reported_requests > 0.0;
        }
        let mut models: Vec<_> = seen
            .into_iter()
            .map(|((agent, model), (tokens, reported))| {
                let target = canonical_model(model);
                let pricing_key = resolve_pricing_key(&target).map(str::to_owned);
                let alias_of = (target != str16::trim(model)).then_some(target);
                let status = if alias_of.as_ref().is_some_and(|target| !target.is_empty()) {
                    UsagePriceStatus::Alias
                } else if override_for(model).is_some() {
                    UsagePriceStatus::Override
                } else if reported {
                    UsagePriceStatus::Reported
                } else if pricing_key.is_some() {
                    UsagePriceStatus::Builtin
                } else {
                    UsagePriceStatus::Unpriced
                };
                UsagePriceModelInfo { agent: agent.to_owned(), model: model.to_owned(), status, pricing_key, alias_of, tokens: tokens as i64 }
            })
            .collect();
        sort::sort_by(&mut models, |a, b| {
            b.tokens.cmp(&a.tokens).then_with(|| locale_compare(&a.model, &b.model)).then_with(|| locale_compare(&a.agent, &b.agent))
        });
        models
    }
    /// Rename the file to `<base><suffix>`, or to `<base>-<n><suffix>` when that is taken: never over another backup.
    async fn move_aside(&self, base: &str, why: &str, suffix: &str) {
        let from = &self.opts.path;
        let mut to = format!("{base}{suffix}");
        let mut n = 1;
        while fs::access(&to, constants::F_OK).await.is_ok() {
            to = format!("{base}-{n}{suffix}");
            n += 1;
        }
        match fs::rename(from, &to).await {
            Ok(()) => self.warn(&format!("usage history: {from} {why}; moved aside to {to}, starting empty")),
            Err(_) => {
                self.writable.set(false);
                self.warn(&format!("usage history: {from} {why} and could not be moved aside; not recording"));
            }
        }
    }

    fn sources(&self) -> Vec<UsageHistorySource> {
        let mut oldest: IndexMap<(String, Source), i64> = IndexMap::new();
        for key in self.buckets.borrow().keys() {
            let hour = oldest.entry((key.agent.clone(), key.source)).or_insert(key.hour);
            *hour = key.hour.min(*hour);
        }
        let row = |agent: &str, source: Source, hour: Option<i64>| UsageHistorySource {
            agent: agent.to_owned(),
            scope: scope_of(source),
            oldest_at: hour.map(|hour| date::iso(hour.saturating_mul(HOUR_MS))),
        };
        let mut out: Vec<_> =
            KNOWN_SOURCES.iter().map(|(agent, source)| row(agent, *source, oldest.shift_remove(&((*agent).to_owned(), *source)))).collect();
        let mut others: Vec<_> = oldest.into_iter().map(|((agent, source), hour)| (format!("{agent}|{}", source.as_str()), agent, source, hour)).collect();
        sort::sort_by(&mut others, |a, b| locale_compare(&a.0, &b.0));
        out.extend(others.iter().map(|(_, agent, source, hour)| row(agent, *source, Some(*hour))));
        out
    }

    fn cutoff_hour(&self) -> i64 {
        self.now().div_euclid(HOUR_MS) - RETENTION_HOURS
    }

    /// Drop buckets past retention; true when any went.
    fn prune(&self, cutoff: i64) -> bool {
        let mut buckets = self.buckets.borrow_mut();
        let before = buckets.len();
        buckets.retain(|key, _| key.hour >= cutoff);
        buckets.len() != before
    }

    /// The cwd's "<workspace>/<project>", against the workspaces root as given and as resolved.
    fn project_of(&self, cwd: &str) -> String {
        let raw = path::resolve(&[&(self.opts.workspaces_dir)()]);
        let mut cache = self.root_cache.borrow_mut();
        let root = match &*cache {
            Some(root) if root.raw == raw => root,
            // A missing root: compare against the path as given.
            _ => cache.insert(RootCache { real: sync::realpath(&raw).unwrap_or_else(|_| raw.clone()), raw }),
        };
        let cwd = path::resolve(&[cwd]);
        let resolved = || if root.real == root.raw { None } else { project_under(&root.real, &cwd) };
        project_under(&root.raw, &cwd).or_else(resolved).unwrap_or_default()
    }

    fn mark_dirty(self: &Rc<Self>) {
        self.dirty.set(true);
        if self.timer.borrow().is_some() || !self.writable.get() {
            return;
        }
        let delay = self.last_write_at.get().map_or(0, |at| (at + WRITE_INTERVAL_MS - self.now()).max(0));
        let this = self.clone();
        let timer = set_timeout(delay, move || {
            this.timer.take();
            this.write();
        });
        self.timer.replace(Some(timer.unref()));
    }

    fn write(self: &Rc<Self>) {
        if !self.writable.get() {
            return;
        }
        self.dirty.set(false);
        let now = self.now();
        self.last_write_at.set(Some(now));
        self.recorded_since.borrow_mut().get_or_insert_with(|| date::iso(now));
        let body = json::stringify(&self.serialize());
        let previous = self.writing.borrow().clone();
        let this = self.clone();
        let writing = rt::spawn(async move {
            previous.await;
            if let Err(error) = write_file_atomic(&this.opts.path, &body, 0o600, false, WriteFileAtomicOptions::default()).await {
                this.warn(&format!("usage history: could not write {}: {error}", this.opts.path));
            }
        });
        self.writing.replace(writing);
    }

    fn serialize(&self) -> json::Map<String, Value> {
        let buckets = self.buckets.borrow();
        let mut sorted: Vec<_> = buckets.iter().map(|(key, bucket)| (key.text(), key, bucket)).collect();
        sort::sort_by(&mut sorted, |a, b| a.1.hour.cmp(&b.1.hour).then_with(|| locale_compare(&a.0, &b.0)));
        let rows = sorted.into_iter().map(|(_, key, bucket)| UsageHistoryRow {
            sums: bucket.sums,
            source: key.source,
            agent: key.agent.clone(),
            model: key.model.clone(),
            speed: key.speed,
            hour: key.hour,
            cwd: key.cwd.clone(),
            sessions: bucket.sessions.iter().cloned().collect(),
            tail: bucket.tail.clone(),
        });
        let recorded_since = self.recorded_since.borrow().clone();
        serialize_usage_history_file(&UsageHistoryFile { recorded_since, rows: rows.collect(), ..self.kept.borrow().clone() })
    }
}

/// Fold `live` into `stored` by the high-water rule; true when `stored` changed. The live sums win unless the stored bucket has
/// more requests; sessions are unioned either way.
fn merge_into(stored: &mut Bucket, live: Bucket) -> bool {
    let mut changed = false;
    if stored.sums.requests <= live.sums.requests && stored.sums != live.sums {
        stored.sums = live.sums;
        changed = true;
    }
    for id in live.sessions {
        changed |= stored.sessions.insert(id);
    }
    changed
}
/// Put `bucket` under `key`, or fold it into the one there; true when that changed anything.
fn merge(buckets: &mut IndexMap<BucketKey, Bucket>, key: BucketKey, bucket: Bucket) -> bool {
    match buckets.entry(key) {
        Entry::Occupied(mut stored) => merge_into(stored.get_mut(), bucket),
        Entry::Vacant(free) => {
            free.insert(bucket);
            true
        }
    }
}

struct PricedCell {
    cost_usd: Option<f64>,
    cost: Option<UsageCostParts>,
    cost_source: UsageCostSource,
    cache_savings_usd: f64,
    unpriced_tokens: f64,
    standard_cost_usd: Option<f64>,
}
/// Price one (agent, model after aliasing, speed) cell: override > reported > built-in > unpriced. A fast or ultrafast cell at
/// built-in rates also says what it costs at standard rates (an override has no tiers, so there it would only repeat the cost).
fn price_cell(model: &str, speed: UsageSpeed, sums: &Sums) -> PricedCell {
    let unpriced = PricedCell {
        cost_usd: None,
        cost: None,
        cost_source: UsageCostSource::Unpriced,
        cache_savings_usd: 0.0,
        unpriced_tokens: processed(sums),
        standard_cost_usd: None,
    };
    if override_for(model).is_none() && sums.reported_requests > 0.0 {
        let unreported = if sums.requests > 0.0 { num::max(0.0, sums.requests - sums.reported_requests) / sums.requests } else { 0.0 };
        return PricedCell {
            cost_usd: Some(sums.reported_cost_usd),
            cost_source: UsageCostSource::Reported,
            unpriced_tokens: unpriced.unpriced_tokens * unreported,
            ..unpriced
        };
    }
    let UsageTokenTotals { input, cache_read, cache_write, cache_write1h, output, .. } = tokens_of(sums);
    let tokens = SliceTokens { input, cache_read, cache_write, cache_write1h, output };
    let Some(PricedSlice { cost_usd, parts, cache_savings_usd, rate_source }) = price_slice(model, speed, &tokens) else { return unpriced };
    let one_tier = speed == UsageSpeed::Standard || rate_source == UsageRateSource::Override;
    PricedCell {
        cost_usd: Some(cost_usd),
        cost: Some(parts),
        cost_source: UsageCostSource::Estimated,
        cache_savings_usd,
        unpriced_tokens: 0.0,
        standard_cost_usd: if one_tier { None } else { price_slice(model, UsageSpeed::Standard, &tokens).map(|priced| priced.cost_usd) },
    }
}

#[cfg(test)]
#[path = "usage_history_test.rs"]
mod usage_history_test;
