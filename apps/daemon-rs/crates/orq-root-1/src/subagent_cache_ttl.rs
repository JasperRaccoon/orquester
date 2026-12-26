//! Port of apps/daemon/src/subagent-cache-ttl.ts: which prompt-cache lifetime Claude subagents get.
use orq_api_5::api_pkg::SubagentCacheTtlStatus;
use orq_config_3::config_pkg::{SubagentCacheTtlMode, SubagentCacheTtlOutcome, SubagentCacheTtlState};
use rt::Promise;
use rt::console::Logger;
use std::cell::RefCell;
use std::rc::Rc;

/// `SubagentCacheTtlState["ttl"]`.
pub use orq_config_3::config_pkg::SubagentCacheTtl;

/// The cache usage of one Claude subagent request, as its transcript recorded it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentRequest {
    /// The subagent the request belongs to.
    pub sub: String,
    /// Epoch ms.
    pub ts: i64,
    pub cache_read: i64,
    /// All cache writes, of which `cache_write1h` went to the 1h cache.
    pub cache_write: i64,
    pub cache_write1h: i64,
}

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
/// How much usage a check looks at, and how long its decision stands.
const WINDOW_DAYS: i64 = 14;
const CHECK_INTERVAL_MS: i64 = 7 * DAY_MS;
/// Too little usage to judge: look again sooner than a full interval.
const RETRY_INTERVAL_MS: i64 = DAY_MS;
const MIN_REQUESTS: i64 = 500;
/// 1h must beat (or lose to) 5m by more than this to change the choice.
const MARGIN_PCT: f64 = 5.0;

// Cache prices in hundredths of the base input price, so the sums stay integers.
const WRITE_5M: i64 = 125;
const WRITE_1H: i64 = 200;
const READ: i64 = 10;

/// What [`estimate_subagent_cache_costs`] answers, in base-input-token units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SubagentCacheCosts {
    pub requests: i64,
    pub cost5m: f64,
    pub cost1h: f64,
}

/// What the given subagent requests cost in cache writes and reads under a 5m and under a 1h lifetime. One of the two is what
/// happened and the other is estimated; they differ in the write price and in the requests that follow a 5-60 minute wait,
/// which re-write the subagent's prefix at 5m and read it at 1h.
pub fn estimate_subagent_cache_costs(requests: &[SubagentRequest]) -> SubagentCacheCosts {
    todo!()
}

/// What [`decide_subagent_cache_ttl`] picked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubagentCacheTtlDecision {
    pub outcome: SubagentCacheTtlOutcome,
    pub ttl: SubagentCacheTtl,
    pub requests: i64,
    /// `None` when not judged.
    pub change_pct: Option<f64>,
}

/// Pick the cheaper lifetime for the given usage; `current` stays when neither clearly wins.
pub fn decide_subagent_cache_ttl(requests: &[SubagentRequest], current: SubagentCacheTtl) -> SubagentCacheTtlDecision {
    todo!()
}

/// The constructor argument of [`SubagentCacheTtlController`].
pub struct SubagentCacheTtlControllerOptions {
    pub state_file: String,
    pub now: Rc<dyn Fn() -> i64>,
    /// Subagent requests since the given time; `None` while the transcripts are not scanned yet.
    pub requests: Rc<dyn Fn(i64) -> Option<Vec<SubagentRequest>>>,
    /// `console` when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The `claudeSubagentCacheTtl` pref resolved to what a Claude launch gets. In auto mode the decision is re-made from recent
/// subagent usage once it is a week old, by whichever launch or status read comes first after that.
pub struct SubagentCacheTtlController {
    opts: SubagentCacheTtlControllerOptions,
    state: RefCell<Option<SubagentCacheTtlState>>,
    /// The state writes, one after the other.
    writing: RefCell<Promise<()>>,
}

impl SubagentCacheTtlController {
    pub fn new(opts: SubagentCacheTtlControllerOptions) -> Rc<Self> {
        Rc::new(Self { opts, state: RefCell::default(), writing: RefCell::new(Promise::resolved(())) })
    }

    /// Read the stored decision. Anything unreadable is decided again.
    pub async fn init(&self) {
        todo!()
    }

    /// The lifetime a launch gets under `mode`; in auto mode after the check that is due, and its write.
    pub async fn resolve(&self, mode: SubagentCacheTtlMode) -> SubagentCacheTtl {
        todo!()
    }

    /// The `GET /api/usage/subagent-cache-ttl` answer.
    pub async fn status(&self, mode: SubagentCacheTtlMode) -> SubagentCacheTtlStatus {
        todo!()
    }
}
