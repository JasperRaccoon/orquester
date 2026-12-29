//! Port of apps/daemon/src/usage-tokens.ts: the scanner of the Claude and Codex transcripts behind the Cost tab, the usage
//! ledger and the subagent cache lifetime. It re-reads only appended bytes, and de-duplicates requests across files.
use crate::usage_records::{HOUR_MS, UsageHistoryScope, UsageRecord, UsageRecordSource, UsageSpeed};
use futures::future::LocalBoxFuture;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{UsageCostBreakdown, UsageTokenRow, UsageTokensResponse};
use orq_root_1::subagent_cache_ttl::SubagentRequest;
use orq_root_1::usage_pricing::{SliceTokens, canonical_model, price_slice, usage_pricing_revision};
use rt::console::{Logger, console};
use rt::fs::{self, MkdirOptions, Stats, WriteFileOptions};
use rt::json::{self, Map, Value};
use rt::time::{Timer, set_timeout};
use rt::{Promise, path};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const DAY_MS: i64 = 86_400_000;
/// Claude Code's local placeholder model: it never reached the API.
const SYNTHETIC_MODEL: &str = "<synthetic>";
/// The default `read_chunk_bytes`.
const READ_CHUNK_BYTES: usize = 32 * 1024 * 1024;
/// A fork's copied history arrives as a burst: a token count closer than this to the previous one is a copy.
const FORK_COPY_MAX_GAP_MS: f64 = 1000.0;
const RECOMPUTE_INTERVAL_MS: i64 = 30_000;
/// The last time a `Date` can hold (the first is its negative); past it `getTime()` is NaN.
const MAX_DATE_MS: f64 = 8.64e15;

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

struct RawRow {
    agent: TranscriptAgent,
    model: Rc<str>,
    /// When the request ran (epoch ms): the event's timestamp, else the file's mtime.
    ts: i64,
    /// `ts` is the file's mtime (the line has no timestamp): it moves with every later write.
    undated: bool,
    /// Provider session id (interned per file).
    session: Option<Rc<str>>,
    /// The working directory the request ran in (interned per file).
    cwd: Option<Rc<str>>,
    speed: UsageSpeed,
    tokens: SliceTokens,
    /// Subset of the output (Codex reports it; Anthropic folds thinking into output).
    reasoning: i64,
    /// Stable identity for cross-file de-duplication (Claude resume/branch copies prior turns, each still carrying
    /// message.usage). `None` = always count.
    dedup_id: Option<Box<str>>,
    /// Set on a Claude subagent's request whose timestamp parses: which subagent (`ts` is then the event's).
    sub: Option<Rc<str>>,
}

/// Saturating, like every sum of token counts here: a count no agent can mean (1e300) must not stop the scan.
fn add_tokens(sum: &mut SliceTokens, tokens: &SliceTokens) {
    sum.input = sum.input.saturating_add(tokens.input);
    sum.cache_read = sum.cache_read.saturating_add(tokens.cache_read);
    sum.cache_write = sum.cache_write.saturating_add(tokens.cache_write);
    sum.cache_write1h = sum.cache_write1h.saturating_add(tokens.cache_write1h);
    sum.output = sum.output.saturating_add(tokens.output);
}

/// Token sums of one agent, model, UTC day and speed tier: what the Cost tab's rows are priced from.
struct DaySlice {
    agent: TranscriptAgent,
    model: Rc<str>,
    day: i64,
    speed: UsageSpeed,
    tokens: SliceTokens,
}

/// The Cost tab's rows (per agent, model and UTC day) at the prices in force, each speed tier at its own rates.
fn price_slices(slices: &[DaySlice]) -> Vec<UsageTokenRow> {
    let mut by_key: IndexMap<(TranscriptAgent, &str, i64), UsageTokenRow> = IndexMap::new();
    for s in slices {
        let priced = price_slice(&canonical_model(&s.model), s.speed, &s.tokens);
        let row = by_key.entry((s.agent, &s.model, s.day)).or_insert_with(|| UsageTokenRow {
            agent: s.agent.as_str().to_owned(),
            model: s.model.to_string(),
            day: rt::date::iso(s.day * DAY_MS).chars().take(10).collect(),
            cache_write1h_tokens: Some(0),
            cost_breakdown: Some(priced.as_ref().map(|_| UsageCostBreakdown::default())),
            ..Default::default()
        });
        row.input_tokens = row.input_tokens.saturating_add(s.tokens.input);
        row.output_tokens = row.output_tokens.saturating_add(s.tokens.output);
        row.cache_read_tokens = row.cache_read_tokens.saturating_add(s.tokens.cache_read);
        row.cache_write_tokens = row.cache_write_tokens.saturating_add(s.tokens.cache_write);
        row.cache_write1h_tokens = Some(row.cache_write1h_tokens.unwrap_or(0).saturating_add(s.tokens.cache_write1h));
        // A model has a price at every tier or at none, so a row's parts are all of its slices'.
        if let (Some(priced), Some(Some(sum))) = (&priced, &mut row.cost_breakdown) {
            sum.input += priced.parts.input;
            sum.output += priced.parts.output;
            sum.cache += priced.parts.cache_read + priced.parts.cache_write;
        }
    }
    let mut rows: Vec<UsageTokenRow> = by_key.into_values().collect();
    for row in &mut rows {
        row.cost_usd = row.cost_breakdown.as_ref().and_then(Option::as_ref).map(|parts| parts.input + parts.output + parts.cache);
    }
    rt::sort::sort_by(&mut rows, |a, b| b.day.cmp(&a.day).then_with(|| rt::intl::locale_compare(&a.model, &b.model)));
    rows
}

/// What one walk over the de-duplicated rows yields (see [`aggregate`]).
struct Aggregates {
    /// Token sums per agent, model, UTC day and speed: the Cost tab's rows are priced from these.
    slices: Vec<DaySlice>,
    /// Rows summed per agent, model, UTC hour, cwd, session and speed: the usage ledger's input.
    history: Vec<UsageRecord>,
    /// Claude subagent requests, in row order.
    subagent_requests: Vec<SubagentRequest>,
}

/// Every parsed row, de-duplicated across files (first file by sorted path wins, so a partial rescan can't double-count a shared
/// usage identity), summed once for all three consumers.
///
/// A row without its own timestamp stays out of the history: its hour (the file's mtime) moves on every later write, and the
/// ledger would keep each hour it was once seen in.
fn aggregate(files: &HashMap<String, FileEntry>) -> Aggregates {
    type DayRun<'a> = (TranscriptAgent, &'a str, &'static str);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Aggregates { slices: Vec::new(), history: Vec::new(), subagent_requests: Vec::new() };
    // Rows come in runs of one agent, model, speed, cwd and session: the string-keyed lookups run once per run, and each row only
    // looks up its day and hour (numbers) in the run's series, which gives a place in `slices` or `history`.
    let mut day_series: HashMap<DayRun, HashMap<i64, usize>> = HashMap::new();
    let mut hour_series: HashMap<(DayRun, Option<&str>, Option<&str>), HashMap<i64, usize>> = HashMap::new();

    let mut paths: Vec<&String> = files.keys().collect();
    rt::sort::sort(&mut paths);
    let entries = paths.into_iter().filter_map(|path| files.get(path));
    let mut rows = entries.flat_map(|entry| entry.rows.iter().chain(&entry.tail_rows)).filter(|r| r.dedup_id.as_deref().is_none_or(|id| seen.insert(id))).peekable();
    while let Some(first) = rows.next() {
        let day_run = (first.agent, &*first.model, first.speed.as_str());
        let days = day_series.entry(day_run).or_default();
        let hours = hour_series.entry((day_run, first.cwd.as_deref(), first.session.as_deref())).or_default();
        let mut next = Some(first);
        while let Some(r) = next {
            if let Some(sub) = &r.sub {
                out.subagent_requests.push(SubagentRequest {
                    sub: sub.to_string(),
                    ts: r.ts,
                    cache_read: r.tokens.cache_read,
                    cache_write: r.tokens.cache_write,
                    cache_write1h: r.tokens.cache_write1h,
                });
            }
            let day = r.ts.div_euclid(DAY_MS);
            let slice = *days.entry(day).or_insert_with(|| {
                out.slices.push(DaySlice { agent: r.agent, model: r.model.clone(), day, speed: r.speed, tokens: SliceTokens::default() });
                out.slices.len() - 1
            });
            if let Some(slice) = out.slices.get_mut(slice) {
                add_tokens(&mut slice.tokens, &r.tokens);
            }
            if !r.undated {
                let hour = r.ts.div_euclid(HOUR_MS);
                let record = *hours.entry(hour).or_insert_with(|| {
                    out.history.push(UsageRecord {
                        source: UsageHistoryScope::Transcripts,
                        agent: r.agent.as_str().to_owned(),
                        model: r.model.to_string(),
                        hour,
                        cwd: r.cwd.as_deref().map(str::to_owned),
                        session: r.session.as_deref().map(str::to_owned),
                        speed: r.speed,
                        ..Default::default()
                    });
                    out.history.len() - 1
                });
                if let Some(record) = out.history.get_mut(record) {
                    record.input = record.input.saturating_add(r.tokens.input);
                    record.cache_read = record.cache_read.saturating_add(r.tokens.cache_read);
                    record.cache_write = record.cache_write.saturating_add(r.tokens.cache_write);
                    record.cache_write1h = record.cache_write1h.saturating_add(r.tokens.cache_write1h);
                    record.output = record.output.saturating_add(r.tokens.output);
                    record.reasoning = record.reasoning.saturating_add(r.reasoning);
                    record.requests += 1;
                }
            }
            next = rows.next_if(|r| {
                r.agent == first.agent && r.model == first.model && r.speed == first.speed && r.cwd == first.cwd && r.session == first.session
            });
        }
    }
    out
}

fn walk_jsonl<'a>(dir: &'a str, out: &'a mut Vec<String>) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let Ok(entries) = fs::readdir_types(dir).await else { return };
        for entry in entries {
            let path = path::join(&[dir, &entry.name]);
            if entry.is_directory() {
                walk_jsonl(&path, out).await;
            } else if entry.is_file() && entry.name.ends_with(".jsonl") {
                out.push(path);
            }
        }
    })
}

/// The keys the parsers below read, at any depth. The rest of a line (the message text and tool output, nearly all of it) is
/// checked to be JSON and dropped as it is read.
const READ_KEYS: &[&str] = &[
    "agentId",
    "cache_creation",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cache_write_input_tokens",
    "cached_input_tokens",
    "collaboration_mode",
    "cwd",
    "ephemeral_1h_input_tokens",
    "forked_from_id",
    "id",
    "info",
    "input_tokens",
    "isSidechain",
    "iterations",
    "last_token_usage",
    "message",
    "model",
    "output_tokens",
    "parent_thread_id",
    "payload",
    "reasoning_output_tokens",
    "requestId",
    "service_tier",
    "sessionId",
    "session_id",
    "settings",
    "source",
    "speed",
    "subagent",
    "thread_settings",
    "thread_spawn",
    "timestamp",
    "total_token_usage",
    "total_tokens",
    "turn_context",
    "type",
    "usage",
];

/// A transcript line with only its [`READ_KEYS`].
struct Line(Value);
impl<'de> Deserialize<'de> for Line {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Picked.deserialize(deserializer).map(Self)
    }
}
struct Picked;
impl<'de> DeserializeSeed<'de> for Picked {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Picked {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(value) = seq.next_element_seed(Self)? {
            out.push(value);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if READ_KEYS.binary_search(&key.as_str()).is_ok() {
                out.insert(key, map.next_value_seed(Self)?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(Value::Object(out))
    }
}

/// An event's time (epoch ms), else `fallback_ms` (the file's mtime) and "undated".
fn ts_of(timestamp: Option<&Value>, fallback_ms: f64) -> (i64, bool) {
    let time = match timestamp {
        Some(Value::String(at)) => rt::date::parse_ms(at),
        Some(Value::Number(at)) => at.as_f64().filter(|at| *at != 0.0 && at.abs() <= MAX_DATE_MS).map(|at| at as i64),
        _ => None,
    };
    (time.unwrap_or(fallback_ms as i64), time.is_none())
}
/// `Date.parse`, `None` for no date.
fn parse_time(timestamp: Option<&Value>) -> Option<f64> {
    timestamp.map(|at| rt::date::parse(&json::string(at))).filter(|at| at.is_finite())
}

/// A file's string pool: one instance per distinct session or cwd, however many rows carry it.
type Strings = HashSet<Rc<str>>;

fn intern_str(strings: &mut Strings, value: &str) -> Rc<str> {
    if let Some(known) = strings.get(value) {
        return known.clone();
    }
    let value: Rc<str> = value.into();
    strings.insert(value.clone());
    value
}
fn intern(strings: &mut Strings, value: Option<&Value>) -> Option<Rc<str>> {
    value.and_then(Value::as_str).filter(|value| !value.is_empty()).map(|value| intern_str(strings, value))
}

/// `value ?? 0`.
fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(0.0)
}
/// A token count: a finite number above 0, else 0.
fn tokens(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0)
}
/// `a ?? b` over two fields of `of`.
fn either<'v>(of: Option<&'v Value>, a: &str, b: &str) -> Option<&'v Value> {
    let field = |name: &str| of?.get(name).filter(|value| !value.is_null());
    field(a).or_else(|| field(b))
}

/// Parse a Claude `projects/**.jsonl` transcript into per-turn rows. Each row carries a dedup id (message.id + requestId, the
/// fields ccusage hashes) so turns copied into resumed/branched transcripts are counted only once. An advisor call
/// (`usage.iterations[i]` of type `advisor_message`) runs on its own model and is its own row; the top-level usage is the
/// executor's only.
fn parse_claude_file(text: &str, mtime_ms: f64, path: &str, strings: &mut Strings) -> Vec<RawRow> {
    let mut rows = Vec::new();
    let in_subagents_dir = path.split(['\\', '/']).any(|segment| segment == "subagents");
    for line in text.split('\n') {
        let Ok(Line(obj)) = json::parse_as::<Line>(line) else { continue };
        let Some(usage) = json::get(&obj, &["message", "usage"]).filter(|usage| json::truthy(usage)) else { continue };
        let model = match json::get(&obj, &["message", "model"]) {
            None | Some(Value::Null) => "unknown".to_owned(),
            Some(model) => json::string(model),
        };
        if model == SYNTHETIC_MODEL {
            continue;
        }
        let dedup_id = json::get_str(&obj, &["message", "id"]).zip(json::get_str(&obj, &["requestId"])).map(|(message, request)| format!("{message}:{request}"));
        let timestamp = obj.get("timestamp");
        let (ts, undated) = ts_of(timestamp, mtime_ms);
        let session = intern(strings, obj.get("sessionId"));
        let cwd = intern(strings, obj.get("cwd"));
        let speed = if json::get_str(usage, &["speed"]) == Some("fast") { UsageSpeed::Fast } else { UsageSpeed::Standard };
        let agent_id = json::get_str(&obj, &["agentId"]).filter(|id| !id.is_empty());
        let subagent = json::get_bool(&obj, &["isSidechain"]) == Some(true) || agent_id.is_some() || in_subagents_dir;
        let sub = (subagent && parse_time(timestamp).is_some()).then(|| intern_str(strings, agent_id.unwrap_or(path)));
        let mut push = |model: &str, usage: &Value, dedup_id: Option<String>, sub: Option<Rc<str>>| {
            let input = number(usage.get("input_tokens"));
            let output = number(usage.get("output_tokens"));
            let cache_read = number(usage.get("cache_read_input_tokens"));
            let cache_write = number(usage.get("cache_creation_input_tokens"));
            // Zero-usage entries would only render as noise rows.
            if input + output + cache_read + cache_write == 0.0 {
                return;
            }
            rows.push(RawRow {
                agent: TranscriptAgent::Claude,
                model: intern_str(strings, model),
                ts,
                undated,
                session: session.clone(),
                cwd: cwd.clone(),
                speed,
                tokens: SliceTokens {
                    input: input as i64,
                    output: output as i64,
                    cache_read: cache_read as i64,
                    cache_write: cache_write as i64,
                    cache_write1h: number(json::get(usage, &["cache_creation", "ephemeral_1h_input_tokens"])) as i64,
                },
                reasoning: 0,
                dedup_id: dedup_id.map(Into::into),
                sub,
            });
        };
        push(&model, usage, dedup_id.clone(), sub);
        for (i, iteration) in json::get_array(usage, &["iterations"]).into_iter().flatten().enumerate() {
            if json::get_str(iteration, &["type"]) != Some("advisor_message") {
                continue;
            }
            let Some(model) = json::get_str(iteration, &["model"]).filter(|model| !model.is_empty() && *model != SYNTHETIC_MODEL) else { continue };
            // No `sub`: an advisor call runs on another model with its own cache, so it says nothing of the subagent's cache
            // lifetime.
            push(model, iteration, dedup_id.as_ref().map(|id| format!("{id}:advisor:{i}")), None);
        }
    }
    rows
}

/// Codex rollout files carry the model on `turn_context`/`session_meta` records, not on the `token_count` events. Read it from
/// the real key paths, keeping the older bare keys as fallback.
fn extract_codex_model(obj: &Value) -> Option<&str> {
    let paths: [&[&str]; 6] = [
        &["model"],
        &["payload", "model"],
        &["payload", "turn_context", "model"],
        &["payload", "thread_settings", "model"],
        &["payload", "info", "model"],
        &["payload", "collaboration_mode", "settings", "model"],
    ];
    paths.into_iter().find_map(|path| json::get_str(obj, path))
}

/// A fork's or a spawned subagent's rollout replays its parent's history right after its meta.
fn is_fork_meta(payload: Option<&Value>) -> bool {
    payload.is_some_and(|payload| {
        json::get_str(payload, &["forked_from_id"]).is_some()
            || json::get_str(payload, &["source", "subagent", "thread_spawn", "parent_thread_id"]).is_some()
    })
}

fn codex_speed(tier: &Value) -> UsageSpeed {
    match tier.as_str() {
        Some("priority" | "fast") => UsageSpeed::Fast,
        Some("ultrafast") => UsageSpeed::Ultrafast,
        _ => UsageSpeed::Standard,
    }
}

/// Codex line-parser state carried across incremental chunks of one file: the last seen model (turn_context/session_meta records
/// precede the token_count events they describe), the cumulative-total gate, the session, cwd and speed tier in force, and the
/// fork-copy suppression. The unterminated tail is parsed with a clone of it.
#[derive(Clone)]
struct CodexParseState {
    prev_total: f64,
    model: Rc<str>,
    session: Option<Rc<str>>,
    cwd: Option<Rc<str>>,
    speed: UsageSpeed,
    /// The first `session_meta` was read: later ones are copied ancestors' and say nothing of this file.
    saw_meta: bool,
    /// Inside a fork's copy burst: token counts only set the cumulative baseline.
    suppressing: bool,
    /// The time of the burst's previous event (the meta's, at first).
    anchor_ms: f64,
}
impl Default for CodexParseState {
    fn default() -> Self {
        Self {
            prev_total: 0.0,
            model: "unknown".into(),
            session: None,
            cwd: None,
            speed: UsageSpeed::Standard,
            saw_meta: false,
            suppressing: false,
            anchor_ms: 0.0,
        }
    }
}

/// Parse a chunk of a Codex `sessions/**.jsonl` rollout into per-turn rows, advancing `state`. `last_token_usage` is the per-turn
/// delta; gate on the cumulative total advancing so repeated events aren't double-counted. `input_tokens` already INCLUDES the
/// cached and the cache-written tokens, so subtract them and record the remainder as input.
fn parse_codex_file(text: &str, mtime_ms: f64, state: &mut CodexParseState, strings: &mut Strings) -> Vec<RawRow> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let Ok(Line(obj)) = json::parse_as::<Line>(line) else { continue };
        if let Some(model) = extract_codex_model(&obj).filter(|model| !model.is_empty()) {
            state.model = intern_str(strings, model);
        }
        let kind = json::get_str(&obj, &["type"]);
        let payload = obj.get("payload");
        let payload_kind = payload.and_then(|p| json::get_str(p, &["type"]));
        let timestamp = obj.get("timestamp");
        if kind == Some("session_meta") {
            if state.saw_meta {
                continue;
            }
            state.saw_meta = true;
            state.session = intern(strings, either(payload, "id", "session_id"));
            state.cwd = intern(strings, payload.and_then(|p| p.get("cwd"))).or(state.cwd.take());
            if let Some(at) = parse_time(timestamp).filter(|_| is_fork_meta(payload)) {
                state.suppressing = true;
                state.anchor_ms = at;
            }
            continue;
        }
        if kind == Some("turn_context") {
            state.cwd = intern(strings, payload.and_then(|p| p.get("cwd"))).or(state.cwd.take());
        }
        if kind == Some("turn_context") || payload_kind == Some("thread_settings_applied") {
            if let Some(tier) = payload.and_then(|p| json::get(p, &["thread_settings", "service_tier"])) {
                state.speed = codex_speed(tier);
            }
        }
        if kind != Some("event_msg") || payload_kind != Some("token_count") {
            continue;
        }
        let info = payload.and_then(|p| p.get("info"));
        let total = number(info.and_then(|info| json::get(info, &["total_token_usage", "total_tokens"])));
        if state.suppressing {
            let at = parse_time(timestamp);
            if at.is_none_or(|at| at - state.anchor_ms < FORK_COPY_MAX_GAP_MS) {
                // The parent's history, billed in the parent's rollout: it only moves the baseline.
                state.anchor_ms = at.unwrap_or(state.anchor_ms);
                if total > state.prev_total {
                    state.prev_total = total;
                }
                continue;
            }
            state.suppressing = false;
        }
        if total <= state.prev_total {
            continue;
        }
        state.prev_total = total;
        let last = info.and_then(|info| info.get("last_token_usage"));
        let field = |name: &str| last.and_then(|last| last.get(name));
        let cached = tokens(either(last, "cached_input_tokens", "cache_read_input_tokens"));
        let written = tokens(field("cache_write_input_tokens"));
        let (ts, undated) = ts_of(timestamp, mtime_ms);
        rows.push(RawRow {
            agent: TranscriptAgent::Codex,
            model: state.model.clone(),
            ts,
            undated,
            session: state.session.clone(),
            cwd: state.cwd.clone(),
            speed: state.speed,
            tokens: SliceTokens {
                input: (number(field("input_tokens")) - cached - written).max(0.0) as i64,
                output: number(field("output_tokens")) as i64,
                cache_read: cached as i64,
                cache_write: written as i64,
                cache_write1h: 0,
            },
            reasoning: tokens(field("reasoning_output_tokens")) as i64,
            dedup_id: None,
            sub: None,
        });
    }
    rows
}

#[derive(Default)]
struct FileEntry {
    mtime_ms: f64,
    size: i64,
    /// Byte offset just past the last complete ("\n"-terminated) line parsed. An append-only growth re-reads from here, not from
    /// byte 0: active multi-MB transcripts made full re-reads a sustained CPU hog.
    bytes_parsed: i64,
    /// Rows parsed from the complete region (before `bytes_parsed`).
    rows: Vec<RawRow>,
    /// Rows from the unterminated tail line, REPLACED on every update so a tail that later gains its newline is never counted
    /// twice.
    tail_rows: Vec<RawRow>,
    /// Codex line-parser state at `bytes_parsed` (claude is stateless).
    codex_state: CodexParseState,
    strings: Strings,
}

/// The transcript scanner.
pub struct UsageTokensScanner {
    opts: UsageTokensScannerOptions,
    cache: RefCell<UsageTokensResponse>,
    /// Token sums per agent, model, day and speed of the last rebuild: repricing starts here, not at the rows.
    slices: RefCell<Vec<DaySlice>>,
    /// The `usage_pricing_revision()` the cached rows were priced at (-1: not yet).
    priced_revision: Cell<i64>,
    /// The ledger's records of the last rebuild.
    history: RefCell<Rc<Vec<UsageRecord>>>,
    /// The subagent requests of the last rebuild.
    subagent_requests: RefCell<Vec<SubagentRequest>>,
    /// Stays dirty after a failed refresh until totals are successfully rebuilt.
    aggregate_dirty: Cell<bool>,
    /// Per-file parse cache by absolute path. A scan only re-reads files whose mtime or size changed or that are new, so it costs
    /// the new bytes, not the whole history.
    file_cache: RefCell<HashMap<String, FileEntry>>,
    /// False until one recompute has walked every transcript.
    scanned: Cell<bool>,
    inflight: RefCell<Option<Promise<rt::Result<()>>>>,
    rerun: Cell<bool>,
    last_run_ms: Cell<i64>,
    cooldown_timer: RefCell<Option<Timer>>,
}

impl UsageTokensScanner {
    pub fn new(opts: UsageTokensScannerOptions) -> Rc<Self> {
        Rc::new(Self {
            opts,
            cache: RefCell::new(UsageTokensResponse { rows: vec![], as_of: "1970-01-01T00:00:00.000Z".into() }),
            slices: RefCell::default(),
            priced_revision: Cell::new(-1),
            history: RefCell::default(),
            subagent_requests: RefCell::default(),
            aggregate_dirty: Cell::new(true),
            file_cache: RefCell::default(),
            scanned: Cell::new(false),
            inflight: RefCell::default(),
            rerun: Cell::new(false),
            last_run_ms: Cell::new(0),
            cooldown_timer: RefCell::default(),
        })
    }

    /// Read the rows of the last run; an unreadable cache file is a first run. A row another version wrote in a form this one
    /// can't read is left out, and the others stay.
    pub async fn init(&self) {
        let Ok(cache) = fs::read_file_to_string(&self.opts.cache_file).await.and_then(|text| json::parse(&text)) else { return };
        let rows = json::get_array(&cache, &["rows"]).into_iter().flatten().filter_map(|row| json::from_ref(row).ok()).collect();
        let as_of = json::get_str(&cache, &["asOf"]).unwrap_or_default().to_owned();
        self.cache.replace(UsageTokensResponse { rows, as_of });
    }

    /// The Cost tab's rows, after a scan when `force`; repriced from the scanned sums (no transcript is reread) when the prices
    /// changed since. `Err` when the cache file can't be written.
    pub async fn snapshot(self: &Rc<Self>, force: bool) -> rt::Result<UsageTokensResponse> {
        if force {
            self.recompute().await?;
        } else if self.scanned.get() && self.priced_revision.get() != usage_pricing_revision() {
            self.reprice();
            self.persist().await?;
        }
        Ok(self.cache.borrow().clone())
    }

    /// Claude subagent requests since `since_ms`, each counted once; `None` until the transcripts have been scanned.
    pub fn subagent_requests(&self, since_ms: i64) -> Option<Vec<SubagentRequest>> {
        self.scanned.get().then(|| self.subagent_requests.borrow().iter().filter(|r| r.ts >= since_ms).cloned().collect())
    }

    /// File-watcher entry point: rate-limited to a leading run and one coalesced trailing run per 30 s.
    pub fn request_recompute(self: &Rc<Self>) {
        let due = self.last_run_ms.get() + RECOMPUTE_INTERVAL_MS - (self.opts.now)();
        if due <= 0 {
            self.last_run_ms.set((self.opts.now)());
            self.recompute_in_background();
            return;
        }
        if self.cooldown_timer.borrow().is_some() {
            return; // trailing run already scheduled
        }
        let this = self.clone();
        let timer = set_timeout(due, move || {
            this.cooldown_timer.take();
            this.last_run_ms.set((this.opts.now)());
            this.recompute_in_background();
        });
        self.cooldown_timer.replace(Some(timer.unref()));
    }

    /// Nobody awaits this scan: what fails in it is logged, and the next one tries again.
    fn recompute_in_background(self: &Rc<Self>) {
        let (this, scan) = (self.clone(), self.recompute());
        rt::spawn(async move {
            if let Err(error) = scan.await {
                this.warn(&format!("Usage: transcript scan failed: {}", error.message()));
            }
        })
        .detach();
    }

    fn warn(&self, line: &str) {
        match &self.opts.logger {
            Some(logger) => logger.warn(line),
            None => console().warn(line),
        }
    }

    /// Scan. Starts now; asked for while a scan runs, it coalesces into one follow-up pass and settles with it.
    pub fn recompute(self: &Rc<Self>) -> Promise<rt::Result<()>> {
        if let Some(inflight) = self.inflight.borrow().as_ref() {
            self.rerun.set(true);
            return inflight.clone();
        }
        let this = self.clone();
        let run = rt::spawn(async move {
            let done = loop {
                this.rerun.set(false);
                let scan = this.do_recompute().await;
                if scan.is_err() || !this.rerun.get() {
                    break scan;
                }
            };
            this.inflight.take();
            done
        });
        if !run.is_settled() {
            self.inflight.replace(Some(run.clone()));
        }
        run
    }

    async fn do_recompute(&self) -> rt::Result<()> {
        let mut files: IndexMap<String, TranscriptAgent> = IndexMap::new();
        let homes = [(TranscriptAgent::Claude, "CLAUDE_CONFIG_DIR", "projects"), (TranscriptAgent::Codex, "CODEX_HOME", "sessions")];
        for (agent, env_var, subdir) in homes {
            for dir in self.home_dirs(agent, env_var, subdir).await {
                let mut found = Vec::new();
                walk_jsonl(&dir, &mut found).await;
                // A path can appear once per home dir; it is parsed once.
                for path in found {
                    files.entry(path).or_insert(agent);
                }
            }
        }

        // Drop cache entries for files that no longer exist.
        self.file_cache.borrow_mut().retain(|path, _| {
            let present = files.contains_key(path);
            if !present {
                self.aggregate_dirty.set(true);
            }
            present
        });

        // Re-read only new and changed files, and for append-only growth only the appended bytes.
        for (path, agent) in &files {
            let Ok(stat) = fs::stat(path).await else {
                if self.file_cache.borrow_mut().remove(path).is_some() {
                    self.aggregate_dirty.set(true);
                }
                continue;
            };
            let unchanged = self.file_cache.borrow().get(path).is_some_and(|cached| cached.mtime_ms == stat.mtime_ms() && cached.size == stat.size);
            if unchanged {
                continue;
            }
            self.aggregate_dirty.set(true);
            if let Err(error) = self.update_file(path, *agent, &stat).await {
                // One transcript that cannot be read must not stop the scan; it is retried on the next one.
                self.warn(&format!("Usage: skipped transcript {path}: {}", error.message()));
            }
        }

        self.scanned.set(true);
        // An unchanged transcript set has the same dedup winners and totals. Keep the fresh scan timestamp without revisiting every
        // historical turn.
        if self.aggregate_dirty.get() {
            let Aggregates { slices, history, subagent_requests } = aggregate(&self.file_cache.borrow());
            self.slices.replace(slices);
            self.history.replace(Rc::new(history));
            self.subagent_requests.replace(subagent_requests);
            self.priced_revision.set(-1);
            self.aggregate_dirty.set(false);
        }
        if self.priced_revision.get() != usage_pricing_revision() {
            self.reprice();
        }
        self.cache.borrow_mut().as_of = rt::date::iso((self.opts.now)());
        // Before the write: a cache file that cannot be written does not keep the scan from the ledger.
        if let Some(on_scanned) = &self.opts.on_scanned {
            on_scanned();
        }
        self.persist().await
    }

    /// Price the scanned sums at the prices in force now.
    fn reprice(&self) {
        self.priced_revision.set(usage_pricing_revision());
        self.cache.borrow_mut().rows = price_slices(&self.slices.borrow());
    }

    async fn persist(&self) -> rt::Result<()> {
        fs::mkdir(&path::dirname(&self.opts.cache_file), MkdirOptions::RECURSIVE).await?;
        let text = json::stringify(&*self.cache.borrow());
        fs::write_file_with(&self.opts.cache_file, text, WriteFileOptions::new().mode(0o600)).await
    }

    /// Parse a changed file into its cache entry (none is left when it can't be read). Append-only growth (size grew) reads from
    /// the cached byte offset; anything else (new file, truncation, same-size mtime change) is a full re-read. Only complete lines
    /// advance `bytes_parsed`; the unterminated tail is parsed into `tail_rows` with a cloned codex state, and re-parsed (replaced)
    /// once more bytes arrive.
    async fn update_file(&self, path: &str, agent: TranscriptAgent, stat: &Stats) -> rt::Result<()> {
        let cached = self.file_cache.borrow_mut().remove(path);
        let mut entry = cached.filter(|cached| stat.size > cached.size).unwrap_or_default();
        let mtime_ms = stat.mtime_ms();
        let parse = |bytes: &[u8], state: &mut CodexParseState, strings: &mut Strings| {
            let text = String::from_utf8_lossy(bytes);
            match agent {
                TranscriptAgent::Claude => parse_claude_file(&text, mtime_ms, path, strings),
                TranscriptAgent::Codex => parse_codex_file(&text, mtime_ms, state, strings),
            }
        };
        let chunk_bytes = self.opts.read_chunk_bytes.unwrap_or(READ_CHUNK_BYTES).max(1) as i64;
        let fh = match fs::open(path, "r").await {
            Err(error) if error.code() == Some("ENOENT") => return Ok(()),
            opened => opened?,
        };
        // Complete lines are parsed a chunk at a time (a line split across chunks is carried over); the Codex state advances across
        // chunks exactly as across appends.
        let read: rt::Result<Vec<u8>> = async {
            let mut carry: Vec<u8> = Vec::new();
            let mut pos = entry.bytes_parsed;
            while pos < stat.size {
                let mut chunk = vec![0; chunk_bytes.min(stat.size - pos) as usize];
                let bytes_read = fh.read(&mut chunk, Some(pos)).await?;
                if bytes_read == 0 {
                    break;
                }
                chunk.truncate(bytes_read);
                pos += bytes_read as i64;
                let data = if carry.is_empty() { chunk } else { [std::mem::take(&mut carry), chunk].concat() };
                let Some(last_newline) = data.iter().rposition(|b| *b == b'\n') else {
                    carry = data;
                    continue;
                };
                let (lines, rest) = data.split_at(last_newline + 1);
                entry.rows.extend(parse(lines, &mut entry.codex_state, &mut entry.strings));
                entry.bytes_parsed += lines.len() as i64;
                carry = rest.to_vec();
            }
            Ok(carry)
        }
        .await;
        fh.close().await?;
        let carry = read?;
        entry.tail_rows = if carry.is_empty() { Vec::new() } else { parse(&carry, &mut entry.codex_state.clone(), &mut entry.strings) };
        entry.mtime_ms = mtime_ms;
        entry.size = stat.size;
        self.file_cache.borrow_mut().insert(path.to_owned(), entry);
        Ok(())
    }

    /// Host home + managed-account transcript directories, deduplicated by realpath: managed homes link their history dir to the
    /// shared store, and a shared transcript must not be counted once per account.
    async fn home_dirs(&self, agent: TranscriptAgent, env_var: &str, subdir: &str) -> Vec<String> {
        let host = rt::env::truthy(env_var).unwrap_or_else(|| {
            path::join(&[&self.opts.userhome, if agent == TranscriptAgent::Claude { ".claude" } else { ".codex" }])
        });
        let managed = self.opts.account_homes.as_ref().map(|homes| homes()).unwrap_or_default();
        let homes = std::iter::once(host).chain(managed.into_iter().filter(|a| a.agent == agent).map(|a| a.home));
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for home in homes {
            let dir = path::join(&[&home, subdir]);
            // A missing dir keeps the given path (`walk_jsonl` handles absence).
            if seen.insert(fs::realpath(&dir).await.unwrap_or_else(|_| dir.clone())) {
                out.push(dir);
            }
        }
        out
    }
}

impl UsageRecordSource for UsageTokensScanner {
    /// Hour-aggregated, de-duplicated records; `None` until the first scan.
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        self.scanned.get().then(|| self.history.borrow().clone())
    }
}

#[cfg(test)]
#[path = "usage_tokens_test.rs"]
mod usage_tokens_test;
