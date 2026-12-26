//! Port of apps/daemon/src/subagent-cache-ttl.ts: which prompt-cache lifetime Claude subagents get.
use crate::agent_hooks::write_file_atomic;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{self as api, SubagentCacheTtlCheck, SubagentCacheTtlStatus};
use orq_config_3::config_pkg::{SubagentCacheTtlMode, SubagentCacheTtlOutcome, SubagentCacheTtlState, parse_subagent_cache_ttl_state};
use rt::console::{Logger, console};
use rt::date::Date;
use rt::fs::{self, MkdirOptions};
use rt::{Promise, json, num, path};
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

// Cache prices in hundredths of the base input price, so the sums stay whole numbers.
const WRITE_5M: f64 = 125.0;
const WRITE_1H: f64 = 200.0;
const READ: f64 = 10.0;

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
    let mut by_sub: IndexMap<&str, Vec<&SubagentRequest>> = IndexMap::new();
    for request in requests {
        by_sub.entry(&request.sub).or_default().push(request);
    }
    // JS numbers: the counts come from transcripts, and a corrupt one must not overflow.
    let (mut cost5m, mut cost1h) = (0.0, 0.0);
    for list in by_sub.values_mut() {
        list.sort_by_key(|request| request.ts);
        // A subagent's lifetime is fixed when its session launches.
        let (mut written, mut written1h) = (0.0, 0.0);
        for r in &*list {
            written += r.cache_write as f64;
            written1h += r.cache_write.min(r.cache_write1h) as f64;
        }
        let ran1h = written1h * 2.0 > written;
        // What other sessions keep warm for it (system prompt, tools): all a subagent on 5m still reads after its own prefix
        // expired.
        let shared = list.first().map_or(0.0, |first| first.cache_read as f64);
        let mut prev: Option<&SubagentRequest> = None;
        for r in &*list {
            let read = r.cache_read as f64;
            let total = r.cache_write as f64 + read;
            let (mut read5m, mut read1h) = (read, read);
            if let Some(prev) = prev.filter(|prev| (5 * MINUTE_MS..60 * MINUTE_MS).contains(&(r.ts - prev.ts))) {
                if ran1h {
                    read5m = read.min(shared);
                } else {
                    read1h = read.max((prev.cache_write as f64 + prev.cache_read as f64).min(total));
                }
            }
            cost5m += WRITE_5M * (total - read5m) + READ * read5m;
            cost1h += WRITE_1H * (total - read1h) + READ * read1h;
            prev = Some(r);
        }
    }
    SubagentCacheCosts { requests: requests.len() as i64, cost5m: cost5m / 100.0, cost1h: cost1h / 100.0 }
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
    let costs = estimate_subagent_cache_costs(requests);
    if costs.requests < MIN_REQUESTS || costs.cost5m <= 0.0 {
        return SubagentCacheTtlDecision { outcome: SubagentCacheTtlOutcome::Insufficient, ttl: SubagentCacheTtl::FiveMinutes, requests: costs.requests, change_pct: None };
    }
    let change_pct = num::round(((costs.cost1h - costs.cost5m) / costs.cost5m) * 1000.0) / 10.0;
    let (outcome, ttl) = if change_pct < -MARGIN_PCT {
        (SubagentCacheTtlOutcome::OneHour, SubagentCacheTtl::OneHour)
    } else if change_pct > MARGIN_PCT {
        (SubagentCacheTtlOutcome::FiveMinutes, SubagentCacheTtl::FiveMinutes)
    } else {
        (SubagentCacheTtlOutcome::Hold, current)
    };
    SubagentCacheTtlDecision { outcome, ttl, requests: costs.requests, change_pct: Some(change_pct) }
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
        let text = fs::read_file_to_string(&self.opts.state_file).await;
        let state = text.and_then(|text| json::parse(&text)).ok().and_then(|value| parse_subagent_cache_ttl_state(&value));
        self.state.replace(state);
    }

    /// The lifetime a launch gets under `mode`; in auto mode after the check that is due, and its write.
    pub async fn resolve(&self, mode: SubagentCacheTtlMode) -> SubagentCacheTtl {
        match mode {
            SubagentCacheTtlMode::OneHour => SubagentCacheTtl::OneHour,
            SubagentCacheTtlMode::FiveMinutes => SubagentCacheTtl::FiveMinutes,
            SubagentCacheTtlMode::Auto => {
                self.check_if_due();
                let writing = self.writing.borrow().clone();
                writing.await;
                self.current_ttl()
            }
        }
    }

    /// The `GET /api/usage/subagent-cache-ttl` answer. An error when a stored time is no date.
    pub async fn status(&self, mode: SubagentCacheTtlMode) -> rt::Result<SubagentCacheTtlStatus> {
        let ttl = self.resolve(mode).await;
        let state = self.state.borrow().clone();
        let iso = |ms: f64| Date::new(ms).to_iso_string();
        Ok(SubagentCacheTtlStatus {
            mode: match mode {
                SubagentCacheTtlMode::Auto => api::SubagentCacheTtlMode::Auto,
                SubagentCacheTtlMode::OneHour => api::SubagentCacheTtlMode::OneHour,
                SubagentCacheTtlMode::FiveMinutes => api::SubagentCacheTtlMode::FiveMinutes,
            },
            ttl: match ttl {
                SubagentCacheTtl::OneHour => api::SubagentCacheTtl::OneHour,
                SubagentCacheTtl::FiveMinutes => api::SubagentCacheTtl::FiveMinutes,
            },
            last_check: match &state {
                Some(state) => Some(SubagentCacheTtlCheck {
                    at: iso(state.checked_at)?,
                    outcome: match state.outcome {
                        SubagentCacheTtlOutcome::OneHour => api::SubagentCacheTtlOutcome::OneHour,
                        SubagentCacheTtlOutcome::FiveMinutes => api::SubagentCacheTtlOutcome::FiveMinutes,
                        SubagentCacheTtlOutcome::Hold => api::SubagentCacheTtlOutcome::Hold,
                        SubagentCacheTtlOutcome::Insufficient => api::SubagentCacheTtlOutcome::Insufficient,
                    },
                    requests: state.requests as i64,
                    window_days: WINDOW_DAYS,
                    change_pct: state.change_pct,
                }),
                None => None,
            },
            next_check_at: match &state {
                Some(state) if mode == SubagentCacheTtlMode::Auto => Some(iso(state.next_check_at)?),
                _ => None,
            },
        })
    }

    /// `this.state?.ttl ?? "5m"`.
    fn current_ttl(&self) -> SubagentCacheTtl {
        self.state.borrow().as_ref().map_or(SubagentCacheTtl::FiveMinutes, |state| state.ttl)
    }

    fn check_if_due(&self) {
        let now = (self.opts.now)();
        if self.state.borrow().as_ref().is_some_and(|state| (now as f64) < state.next_check_at) {
            return;
        }
        let Some(requests) = (self.opts.requests)(now - WINDOW_DAYS * DAY_MS) else {
            return;
        };
        let decision = decide_subagent_cache_ttl(&requests, self.current_ttl());
        let state = SubagentCacheTtlState {
            version: 1,
            ttl: decision.ttl,
            checked_at: now as f64,
            next_check_at: (now + if decision.outcome == SubagentCacheTtlOutcome::Insufficient { RETRY_INTERVAL_MS } else { CHECK_INTERVAL_MS }) as f64,
            outcome: decision.outcome,
            requests: decision.requests as f64,
            change_pct: decision.change_pct,
        };
        let body = format!("{}\n", json::stringify_pretty(&state, 2));
        self.state.replace(Some(state));
        let (previous, file, logger) = (self.writing.borrow().clone(), self.opts.state_file.clone(), self.opts.logger.clone());
        let writing = rt::spawn(async move {
            previous.await;
            if let Err(error) = write_state(&file, &body).await {
                logger.unwrap_or_else(console).warn(&format!("subagent cache ttl: could not write {file}: {error}"));
            }
        });
        self.writing.replace(writing);
    }
}

async fn write_state(file: &str, body: &str) -> rt::Result<()> {
    fs::mkdir(&path::dirname(file), MkdirOptions::RECURSIVE).await?;
    write_file_atomic(file, body, 0o600, false, Default::default()).await
}

#[cfg(test)]
#[path = "subagent_cache_ttl_test.rs"]
mod subagent_cache_ttl_test;
