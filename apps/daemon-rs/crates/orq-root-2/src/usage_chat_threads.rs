//! Port of apps/daemon/src/usage-chat-threads.ts: usage from Orquester's own agent-chat threads.
//!
//! Grok has no transcript the Cost tab's scanner can read, but every Orquester chat records, per settled turn, the provider's
//! reported cost and tokens in the thread's log: `thread.session-set` with `payload.turn {tokenUsage?, totalCostUsd?}` in
//! `<appdir>/daemon/agent/threads/<id>/events.ndjson`. This sums those per UTC day and model for one agent (Orquester's chats
//! only, closed ones included), and keeps per-thread sums by UTC hour and model for the usage ledger.
//!
//! Read-only. A thread's agent is read once from its first line (`thread.created`), and a log only from the byte it was parsed
//! to. A log that shrank (rebuilt) is read again from the start; a thread whose directory is gone is dropped.
use crate::usage_records::{UsageRecord, UsageRecordSource};
use orq_api_5::api_pkg::ChatThreadUsageResponse;
use rt::Promise;
use rt::console::Logger;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// A line longer than this is skipped (counted in `skipped_lines`), never buffered whole.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// How much of a log's head is read to find `thread.created` (its first line).
const HEAD_BYTES: usize = 64 * 1024;

/// The constructor argument of [`ChatThreadUsageScanner`].
#[derive(Clone)]
pub struct ChatThreadUsageScannerOptions {
    pub threads_dir: String,
    /// Tests: a smaller line cap; 4 MiB when `None`.
    pub max_line_bytes: Option<usize>,
    /// Tests: a smaller read size; 4 MiB when `None`.
    pub chunk_bytes: Option<usize>,
    /// The agents whose logs are read (others: only their first line, once).
    pub agents: Vec<String>,
    pub now: Rc<dyn Fn() -> i64>,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// Sums the settled turns of Orquester's chats.
pub struct ChatThreadUsageScanner {
    opts: ChatThreadUsageScannerOptions,
    inflight: RefCell<Option<Promise<()>>>,
    /// False until one scan has read every thread.
    scanned: Cell<bool>,
}

impl ChatThreadUsageScanner {
    pub fn new(opts: ChatThreadUsageScannerOptions) -> Rc<Self> {
        Rc::new(Self { opts, inflight: RefCell::default(), scanned: Cell::new(false) })
    }

    /// Every settled turn of `agent`'s Orquester chats, summed per UTC day and model (a fresh scan first).
    pub async fn snapshot(self: &Rc<Self>, agent: &str) -> ChatThreadUsageResponse {
        todo!()
    }

    /// Read what the logs appended since the last scan. Starts now; asked for while one runs, it is that one.
    pub fn refresh(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
}

impl UsageRecordSource for ChatThreadUsageScanner {
    /// Hourly per-thread records of every scanned agent; `None` before the first scan.
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        todo!()
    }
}
