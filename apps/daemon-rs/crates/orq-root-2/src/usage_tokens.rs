//! Port of apps/daemon/src/usage-tokens.ts: the scanner of the Claude and Codex transcripts behind the Cost tab, the usage
//! ledger and the subagent cache lifetime. It re-reads only appended bytes, and de-duplicates requests across files.
use crate::usage_records::{UsageRecord, UsageRecordSource};
use orq_api_5::api_pkg::UsageTokensResponse;
use orq_root_1::subagent_cache_ttl::SubagentRequest;
use rt::Promise;
use rt::console::Logger;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Prices live in `usage_pricing`; re-exported here for the callers that predate it.
pub use orq_root_1::usage_pricing::estimate_cost_parts;

const DAY_MS: i64 = 86_400_000;
/// Claude Code's local placeholder model: it never reached the API.
const SYNTHETIC_MODEL: &str = "<synthetic>";
/// The default `read_chunk_bytes`.
const READ_CHUNK_BYTES: usize = 32 * 1024 * 1024;
/// A fork's copied history arrives as a burst: a token count closer than this to the previous one is a copy.
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

rt::string_enum! {
    /// An agent whose transcripts are scanned.
    pub enum TranscriptAgent { Claude = "claude", Codex = "codex" }
}

/// A managed account's credential home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountHome {
    pub agent: TranscriptAgent,
    pub home: String,
}

/// The constructor argument of [`UsageTokensScanner`].
#[derive(Clone)]
pub struct UsageTokensScannerOptions {
    pub userhome: String,
    pub cache_file: String,
    pub now: Rc<dyn Fn() -> i64>,
    /// Extra credential homes to scan (managed accounts) beyond the host home.
    pub account_homes: Option<Rc<dyn Fn() -> Vec<AccountHome>>>,
    /// Called after every finished scan (the usage ledger folds the records in).
    pub on_scanned: Option<Rc<dyn Fn()>>,
    /// Bytes read at a time, each cut at its last newline; 32 MiB when `None`.
    pub read_chunk_bytes: Option<usize>,
    /// `console` when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The transcript scanner.
pub struct UsageTokensScanner {
    opts: UsageTokensScannerOptions,
    cache: RefCell<UsageTokensResponse>,
    /// The ledger's records of the last rebuild.
    history: RefCell<Rc<Vec<UsageRecord>>>,
    /// False until one recompute has walked every transcript.
    scanned: Cell<bool>,
    inflight: RefCell<Option<Promise<rt::Result<()>>>>,
    rerun: Cell<bool>,
}

impl UsageTokensScanner {
    pub fn new(opts: UsageTokensScannerOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            cache: RefCell::new(UsageTokensResponse { rows: vec![], as_of: "1970-01-01T00:00:00.000Z".into() }),
            history: RefCell::default(),
            scanned: Cell::new(false),
            inflight: RefCell::default(),
            rerun: Cell::new(false),
        })
    }

    /// Read the rows of the last run; an unreadable cache file is a first run.
    pub async fn init(&self) {
        todo!()
    }

    /// The Cost tab's rows, after a scan when `force`; repriced from the scanned sums (no transcript is reread) when the prices
    /// changed since. `Err` when the cache file can't be written.
    pub async fn snapshot(self: &Rc<Self>, force: bool) -> rt::Result<UsageTokensResponse> {
        todo!()
    }

    /// Claude subagent requests since `since_ms`, each counted once; `None` until the transcripts have been scanned.
    pub fn subagent_requests(&self, since_ms: i64) -> Option<Vec<SubagentRequest>> {
        todo!()
    }

    /// File-watcher entry point: rate-limited to a leading run and one coalesced trailing run per 30 s.
    pub fn request_recompute(self: &Rc<Self>) {
        todo!()
    }

    /// Scan. Starts now; asked for while a scan runs, it coalesces into one follow-up pass and settles with it.
    pub fn recompute(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        todo!()
    }
}

impl UsageRecordSource for UsageTokensScanner {
    /// Hour-aggregated, de-duplicated records; `None` until the first scan.
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        self.scanned.get().then(|| self.history.borrow().clone())
    }
}
