//! Port of apps/daemon/src/usage-chat-threads.ts: usage from Orquester's own agent-chat threads.
//!
//! Grok has no transcript the Cost tab's scanner can read, but every Orquester chat records, per settled turn, the provider's
//! reported cost and tokens in the thread's log: `thread.session-set` with `payload.turn {tokenUsage?, totalCostUsd?}` in
//! `<appdir>/daemon/agent/threads/<id>/events.ndjson`. This sums those per UTC day and model for one agent (Orquester's chats
//! only, closed ones included), and keeps per-thread sums by UTC hour and model for the usage ledger.
//!
//! Read-only. A thread's agent is read once from its first line (`thread.created`), and a log only from the byte it was parsed
//! to. A log that shrank (rebuilt) is read again from the start; a thread whose directory is gone is dropped.
use crate::usage_records::{HOUR_MS, UsageHistoryScope, UsageRecord, UsageRecordSource, UsageSpeed};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{ChatThreadUsageResponse, ChatThreadUsageRow, ChatThreadUsageScope};
use rt::console::Logger;
use rt::json::{self, Map, Value};
use rt::{Promise, Result, fs, num, path};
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

#[derive(Default)]
struct RowSums {
    turns: i64,
    costed_turns: i64,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
    cost_usd: f64,
}

/// One thread's settled turns in one UTC hour on one model, input split as the ledger counts it.
#[derive(Default)]
struct HourSums {
    requests: i64,
    /// Uncached input: the adapters' `inputTokens` hold the cache reads and writes too.
    input: i64,
    cache_read: i64,
    cache_write: i64,
    output: i64,
    reasoning: i64,
    reported_cost_usd: f64,
    reported_requests: i64,
}

struct ThreadEntry {
    /// The thread's agent adapter; `None` when its first line did not say (yet).
    adapter: Option<String>,
    /// The project the thread runs in (`thread.created`'s `projectPath`).
    cwd: Option<String>,
    bytes_parsed: i64,
    /// The model selection in force at `bytes_parsed` (created / meta-updated / turn-start).
    model: String,
    /// By UTC day and model.
    rows: IndexMap<(String, String), RowSums>,
    /// By UTC hour index and model.
    hours: IndexMap<(i64, String), HourSums>,
    /// Inside an over-long line at `bytes_parsed` (read up to there): skip to its newline.
    skipping: bool,
    /// Over-long lines skipped so far.
    skipped_lines: i64,
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn model_of(payload: &Map<String, Value>) -> Option<&str> {
    json::record(payload.get("modelSelection"))?.get("model")?.as_str().filter(|model| !model.is_empty())
}

/// Apply one log line to `entry` (lines that cannot matter are skipped before parsing).
fn apply_line(entry: &mut ThreadEntry, line: &str) {
    let settles = line.contains("\"thread.session-set\"") && line.contains("\"turn\"");
    let names = line.contains("\"modelSelection\"");
    if !settles && !names {
        return;
    }
    let Ok(event) = json::parse(line) else { return };
    let Some(payload) = json::record(event.get("payload")) else { return };
    let kind = event.get("type").and_then(Value::as_str);
    if matches!(kind, Some("thread.created" | "thread.meta-updated" | "thread.turn-start-requested")) {
        if let Some(model) = model_of(payload) {
            entry.model = model.to_owned();
        }
        return;
    }
    if kind != Some("thread.session-set") {
        return;
    }
    let Some(turn) = json::record(payload.get("turn")) else { return };
    let Some(at) = event.get("occurredAt").and_then(Value::as_str).and_then(rt::date::parse_ms) else { return };
    let usage = json::record(turn.get("tokenUsage"));
    // The sums below saturate: a count no agent can mean (1e300) must not stop the scan.
    let field = |name: &str| finite(usage.and_then(|usage| usage.get(name))).map_or(0, |n| n as i64);
    // A token count as the ledger sums it: never below 0.
    let count = |name: &str| field(name).max(0);
    let cost = finite(turn.get("totalCostUsd"));

    let sums = entry.rows.entry((rt::date::iso(at).chars().take(10).collect(), entry.model.clone())).or_default();
    sums.turns += 1;
    sums.input_tokens = sums.input_tokens.saturating_add(field("inputTokens"));
    sums.output_tokens = sums.output_tokens.saturating_add(field("outputTokens"));
    sums.cached_input_tokens = sums.cached_input_tokens.saturating_add(field("cachedInputTokens"));
    if let Some(cost) = cost {
        sums.costed_turns += 1;
        sums.cost_usd += cost;
    }

    let hourly = entry.hours.entry((at.div_euclid(HOUR_MS), entry.model.clone())).or_default();
    let (cache_read, cache_write) = (count("cachedInputTokens"), count("cacheCreationTokens"));
    hourly.requests += 1;
    hourly.input = hourly.input.saturating_add(count("inputTokens").saturating_sub(cache_read).saturating_sub(cache_write).max(0));
    hourly.cache_read = hourly.cache_read.saturating_add(cache_read);
    hourly.cache_write = hourly.cache_write.saturating_add(cache_write);
    hourly.output = hourly.output.saturating_add(count("outputTokens"));
    hourly.reasoning = hourly.reasoning.saturating_add(count("reasoningTokens"));
    if let Some(cost) = cost {
        hourly.reported_requests += 1;
        hourly.reported_cost_usd += cost;
    }
}

struct ThreadHead {
    adapter: String,
    cwd: Option<String>,
}
/// What a log's first line (`thread.created`) says of the thread.
async fn head_of(path: &str) -> Result<Option<ThreadHead>> {
    let fh = fs::open(path, "r").await?;
    let mut buffer = vec![0; HEAD_BYTES];
    let read = fh.read(&mut buffer, Some(0)).await;
    let head = read.ok().and_then(|read| parse_head(buffer.get(..read)?));
    fh.close().await?;
    Ok(head)
}
fn parse_head(head: &[u8]) -> Option<ThreadHead> {
    let newline = head.iter().position(|b| *b == b'\n')?;
    let event = json::parse_bytes(head.get(..newline)?).ok()?;
    if event.get("type")?.as_str() != Some("thread.created") {
        return None;
    }
    let payload = json::record(event.get("payload"))?;
    let adapter = payload.get("adapter")?.as_str()?.to_owned();
    let cwd = payload.get("projectPath").and_then(Value::as_str).filter(|path| !path.is_empty()).map(str::to_owned);
    Some(ThreadHead { adapter, cwd })
}

/// Sums the settled turns of Orquester's chats.
pub struct ChatThreadUsageScanner {
    opts: ChatThreadUsageScannerOptions,
    threads: RefCell<IndexMap<String, Rc<RefCell<ThreadEntry>>>>,
    inflight: RefCell<Option<Promise<()>>>,
    /// False until one scan has read every thread.
    scanned: Cell<bool>,
}

impl ChatThreadUsageScanner {
    pub fn new(opts: ChatThreadUsageScannerOptions) -> Rc<Self> {
        Rc::new(Self { opts, threads: RefCell::default(), inflight: RefCell::default(), scanned: Cell::new(false) })
    }

    /// Every settled turn of `agent`'s Orquester chats, summed per UTC day and model (a fresh scan first).
    pub async fn snapshot(self: &Rc<Self>, agent: &str) -> ChatThreadUsageResponse {
        let answer = |rows, skipped_lines| ChatThreadUsageResponse {
            agent: agent.to_owned(),
            scope: ChatThreadUsageScope::OrquesterChats,
            rows,
            as_of: rt::date::iso((self.opts.now)()),
            skipped_lines,
        };
        if !self.reads(Some(agent)) {
            return answer(Vec::new(), None);
        }
        _ = self.refresh().await;
        let mut merged: IndexMap<(String, String), ChatThreadUsageRow> = IndexMap::new();
        let mut skipped_lines = 0;
        for entry in self.threads.borrow().values() {
            let entry = entry.borrow();
            if entry.adapter.as_deref() != Some(agent) {
                continue;
            }
            skipped_lines += entry.skipped_lines;
            for (key, sums) in &entry.rows {
                let row = merged
                    .entry(key.clone())
                    .or_insert_with(|| ChatThreadUsageRow { day: key.0.clone(), model: key.1.clone(), ..Default::default() });
                row.turns += sums.turns;
                row.costed_turns += sums.costed_turns;
                row.input_tokens = row.input_tokens.saturating_add(sums.input_tokens);
                row.output_tokens = row.output_tokens.saturating_add(sums.output_tokens);
                row.cached_input_tokens = row.cached_input_tokens.saturating_add(sums.cached_input_tokens);
                if sums.costed_turns > 0 {
                    row.cost_usd = Some(row.cost_usd.unwrap_or(0.0) + sums.cost_usd);
                }
            }
        }
        let mut rows: Vec<_> = merged.into_values().collect();
        // Float sums of many small costs: keep ten decimals (far below a cent), so equal spends read equal.
        for row in &mut rows {
            row.cost_usd = row.cost_usd.map(|cost| num::round(cost * 1e10) / 1e10);
        }
        rt::sort::sort_by(&mut rows, |a, b| b.day.cmp(&a.day).then_with(|| rt::intl::locale_compare(&a.model, &b.model)));
        answer(rows, (skipped_lines > 0).then_some(skipped_lines))
    }

    /// Read what the logs appended since the last scan. Starts now; asked for while one runs, it is that one.
    pub fn refresh(self: &Rc<Self>) -> Promise<()> {
        if let Some(inflight) = self.inflight.borrow().as_ref() {
            return inflight.clone();
        }
        let this = self.clone();
        let scan = rt::spawn(async move {
            this.do_scan().await;
            this.inflight.take();
        });
        if !scan.is_settled() {
            self.inflight.replace(Some(scan.clone()));
        }
        scan
    }

    /// Whether `agent`'s logs are read at all.
    fn reads(&self, agent: Option<&str>) -> bool {
        agent.is_some_and(|agent| self.opts.agents.iter().any(|a| a == agent))
    }

    async fn do_scan(&self) {
        let entries = fs::readdir_types(&self.opts.threads_dir).await.unwrap_or_default();
        let ids: IndexSet<String> = entries.into_iter().filter(|d| d.is_directory()).map(|d| d.name).collect();
        self.threads.borrow_mut().retain(|id, _| ids.contains(id));
        for id in &ids {
            if let Err(error) = self.update_thread(id).await {
                if let Some(logger) = &self.opts.logger {
                    logger.warn(&format!("chat usage: thread {id} could not be read ({})", error.code().unwrap_or("error")));
                }
                self.threads.borrow_mut().shift_remove(id);
            }
        }
        self.scanned.set(true);
    }

    async fn update_thread(&self, id: &str) -> Result<()> {
        let path = path::join(&[&self.opts.threads_dir, id, "events.ndjson"]);
        let Ok(stat) = fs::stat(&path).await else {
            self.threads.borrow_mut().shift_remove(id);
            return Ok(());
        };
        let size = stat.size;
        // One that shrank was rebuilt: read again from the start.
        let known = self.threads.borrow().get(id).filter(|entry| size >= entry.borrow().bytes_parsed).cloned();
        let entry = match known {
            None => {
                let (adapter, cwd) = head_of(&path).await?.map(|head| (head.adapter, head.cwd)).unzip();
                let entry = Rc::new(RefCell::new(ThreadEntry {
                    adapter,
                    cwd: cwd.flatten(),
                    bytes_parsed: 0,
                    model: "unknown".into(),
                    rows: IndexMap::new(),
                    hours: IndexMap::new(),
                    skipping: false,
                    skipped_lines: 0,
                }));
                self.threads.borrow_mut().insert(id.to_owned(), entry.clone());
                entry
            }
            Some(entry) => {
                let unnamed = entry.borrow().adapter.is_none();
                if unnamed {
                    let (adapter, cwd) = head_of(&path).await?.map(|head| (head.adapter, head.cwd)).unzip();
                    let mut entry = entry.borrow_mut();
                    entry.adapter = adapter;
                    entry.cwd = cwd.flatten();
                }
                entry
            }
        };
        // Another agent's thread is never read past its first line (a thread's agent never changes).
        if !self.reads(entry.borrow().adapter.as_deref()) || size == entry.borrow().bytes_parsed {
            return Ok(());
        }
        let fh = fs::open(&path, "r").await?;
        let read = self.read_appended(&fh, &entry, size).await;
        fh.close().await?;
        read
    }

    async fn read_appended(&self, fh: &fs::FileHandle, entry: &RefCell<ThreadEntry>, size: i64) -> Result<()> {
        let max_line = self.opts.max_line_bytes.unwrap_or(MAX_LINE_BYTES);
        let chunk_bytes = self.opts.chunk_bytes.unwrap_or(CHUNK_BYTES) as i64;
        let (mut position, mut skipping) = {
            let entry = entry.borrow();
            (entry.bytes_parsed, entry.skipping)
        };
        // The unterminated line so far, as bytes (never more than `max_line`).
        let mut carry: Vec<u8> = Vec::new();
        while position < size {
            let mut buffer = vec![0; chunk_bytes.min(size - position) as usize];
            let bytes_read = fh.read(&mut buffer, Some(position)).await?;
            if bytes_read == 0 {
                break;
            }
            buffer.truncate(bytes_read);
            position += bytes_read as i64;
            let mut entry = entry.borrow_mut();
            let mut rest = buffer.as_slice();
            while let Some(newline) = rest.iter().position(|b| *b == b'\n') {
                let (piece, after) = (&rest[..newline], &rest[newline + 1..]);
                if skipping {
                    skipping = false;
                    entry.skipped_lines += 1;
                } else if carry.len() + piece.len() > max_line {
                    entry.skipped_lines += 1;
                } else {
                    carry.extend_from_slice(piece);
                    if !carry.is_empty() {
                        apply_line(&mut entry, &String::from_utf8_lossy(&carry));
                    }
                }
                carry.clear();
                rest = after;
                // Only complete lines advance the cursor: an unterminated tail is read again next time.
                entry.bytes_parsed = position - rest.len() as i64;
            }
            if rest.is_empty() || skipping {
                continue;
            }
            if carry.len() + rest.len() > max_line {
                // Over-long: dropped as it is read, never held whole; skipped up to its newline.
                skipping = true;
                carry = Vec::new();
            } else {
                carry.extend_from_slice(rest);
            }
        }
        let mut entry = entry.borrow_mut();
        // Inside an over-long line at the end of the log: what was read of it is never read again.
        if skipping {
            entry.bytes_parsed = position;
        }
        entry.skipping = skipping;
        Ok(())
    }
}

impl UsageRecordSource for ChatThreadUsageScanner {
    /// Hourly per-thread records of every scanned agent; `None` before the first scan.
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        if !self.scanned.get() {
            return None;
        }
        let mut records = Vec::new();
        for (id, entry) in self.threads.borrow().iter() {
            let entry = entry.borrow();
            let Some(agent) = entry.adapter.as_ref().filter(|agent| self.reads(Some(agent))) else { continue };
            records.extend(entry.hours.iter().map(|((hour, model), s)| UsageRecord {
                source: UsageHistoryScope::OrquesterChats,
                agent: agent.clone(),
                model: model.clone(),
                hour: *hour,
                cwd: entry.cwd.clone(),
                session: Some(id.clone()),
                speed: UsageSpeed::Standard,
                input: s.input,
                cache_read: s.cache_read,
                cache_write: s.cache_write,
                cache_write1h: 0,
                output: s.output,
                reasoning: s.reasoning,
                requests: s.requests,
                reported_cost_usd: s.reported_cost_usd,
                reported_requests: s.reported_requests,
            }));
        }
        Some(Rc::new(records))
    }
}

#[cfg(test)]
#[path = "usage_chat_threads_test.rs"]
mod usage_chat_threads_test;
