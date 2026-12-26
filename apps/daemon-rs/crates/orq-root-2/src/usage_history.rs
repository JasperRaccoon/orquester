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
use crate::usage_records::UsageRecordSource;
use orq_api_5::api_pkg::{UsageHistoryResolution, UsageHistoryResponse, UsagePriceModelInfo};
use rt::Promise;
use rt::console::Logger;
use std::cell::{Cell, RefCell};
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
    todo!()
}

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

/// The ledger. A source is told apart by identity: always pass clones of the same `Rc`.
pub struct UsageHistory {
    opts: UsageHistoryOptions,
    /// False when the file could not be read or moved out of the way: never overwrite it.
    writable: Cell<bool>,
    dirty: Cell<bool>,
    writing: RefCell<Promise<()>>,
    /// Sources whose records have been merged at least once.
    ingested: RefCell<Vec<Weak<dyn UsageRecordSource>>>,
    /// Sources with a finished scan not merged yet.
    pending: RefCell<Vec<Rc<dyn UsageRecordSource>>>,
}

impl UsageHistory {
    pub fn new(opts: UsageHistoryOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            writable: Cell::new(true),
            dirty: Cell::new(false),
            writing: RefCell::new(Promise::resolved(())),
            ingested: RefCell::default(),
            pending: RefCell::default(),
        })
    }

    /// Read the ledger. Never fails: a missing file is the first run; one that can't be read (EACCES, EIO) is never overwritten,
    /// the ledger only records in memory; one that does not parse is moved aside and the ledger starts empty.
    pub async fn load(&self) {
        todo!()
    }

    /// True once `source` delivered records (after its first full scan).
    pub fn has_ingested(&self, source: &dyn UsageRecordSource) -> bool {
        todo!()
    }

    /// A source finished a scan. Its first records are merged at once; later ones at most every 5 minutes, or sooner when a reader
    /// asks ([`Self::ingest_pending`]): a merge walks every record, and scans come every 30 s while agents run.
    pub fn scanned(self: &Rc<Self>, source: Rc<dyn UsageRecordSource>) {
        todo!()
    }

    /// Merge the scans [`Self::scanned`] deferred (before the ledger is read or written out).
    pub fn ingest_pending(self: &Rc<Self>) {
        todo!()
    }

    /// Merge a source's live records (high-water rule). False when it has none yet (no full scan); a change is written within a
    /// minute.
    pub fn ingest(self: &Rc<Self>, source: Rc<dyn UsageRecordSource>) -> bool {
        todo!()
    }

    /// Merge the deferred scans and write now what is pending (the daemon's stop).
    pub async fn flush(self: &Rc<Self>) {
        todo!()
    }

    /// The range's buckets, after merging the scans [`Self::scanned`] deferred.
    pub fn query(self: &Rc<Self>, q: &UsageHistoryQuery) -> UsageHistoryResponse {
        todo!()
    }

    /// Every model in the last 90 days, by processed tokens descending, with how it is priced now.
    pub fn seen_models(self: &Rc<Self>) -> Vec<UsagePriceModelInfo> {
        todo!()
    }
}
