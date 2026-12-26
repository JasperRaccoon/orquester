//! Port of apps/daemon/src/usage-records.ts: the unit the usage ledger (`usage_history`) folds in, from a transcript scanner
//! (`usage_tokens`) or Orquester's chat logs (`usage_chat_threads`).
use std::rc::Rc;

pub use orq_api_5::api_pkg::{UsageHistoryScope, UsageSpeed};

/// One hour of one session's use of one model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageRecord {
    pub source: UsageHistoryScope,
    /// Registry agent id: claude, codex, grok, opencode.
    pub agent: String,
    /// The model id as the provider reported it (aliases are applied at query time).
    pub model: String,
    /// UTC hour index: `floor(ts / 3_600_000)`.
    pub hour: i64,
    /// The working directory the requests ran in (project attribution).
    pub cwd: Option<String>,
    /// Provider session id (transcripts) or Orquester thread id (chats).
    pub session: Option<String>,
    pub speed: UsageSpeed,
    /// Uncached input.
    pub input: i64,
    pub cache_read: i64,
    /// Cache writes in total, `cache_write1h` included.
    pub cache_write: i64,
    pub cache_write1h: i64,
    /// Output, `reasoning` included.
    pub output: i64,
    pub reasoning: i64,
    pub requests: i64,
    /// Sum of provider-reported costs over `reported_requests`.
    pub reported_cost_usd: f64,
    pub reported_requests: i64,
}

/// What the ledger reads: a scanner. The ledger tells sources apart by identity (the object behind the `Rc`).
pub trait UsageRecordSource {
    /// Hour-aggregated records after de-duplication; `None` until the first full scan finished.
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>>;
}

pub const HOUR_MS: i64 = 3_600_000;
