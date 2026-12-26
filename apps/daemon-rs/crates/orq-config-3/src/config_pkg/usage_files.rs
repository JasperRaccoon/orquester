//! Port of packages/config/src/index.ts: `usage-pricing.json`, `usage-history.json` and `subagent-cache-ttl.json`.
use indexmap::{IndexMap, IndexSet};
use rt::json::{self, Value};
use rt::{date, num, str16, string_enum};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::{Index, IndexMut};
use zod::{Schema, z};

type Map = json::Map<String, Value>;

// daemon/usage-pricing.json: the user's model prices for usage estimates.

/// Longest model id a price or mapping may name, in UTF-16 units.
pub const USAGE_MODEL_ID_MAX: usize = 200;

fn usage_rate() -> Schema {
    z::number().finite().nonnegative()
}

zod::schema! {
    pub static USAGE_MODEL_RATES_SCHEMA = z::object([
        ("input", usage_rate()),
        ("output", usage_rate()),
        ("cacheRead", usage_rate().optional()),
        ("cacheWrite5m", usage_rate().optional()),
        ("cacheWrite1h", usage_rate().optional()),
    ]);
}

/// USD per 1,000,000 tokens; omitted cache rates fall back in the daemon's pricing.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelRatesConfig {
    pub input: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(rename = "cacheWrite5m", skip_serializing_if = "Option::is_none")]
    pub cache_write_5m: Option<f64>,
    #[serde(rename = "cacheWrite1h", skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<f64>,
}

/// `UsagePricingFile["raw"]`: the two objects as read, every entry.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsagePricingRaw {
    pub overrides: Map,
    pub aliases: Map,
}

/// The parsed file: its valid entries, plus everything this version can't read, written back as read (unknown top-level
/// fields, invalid entries, fields of an entry a newer writer added). Not serialised as is: `serialize_usage_pricing_file`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsagePricingFile {
    pub overrides: IndexMap<String, UsageModelRatesConfig>,
    pub aliases: IndexMap<String, String>,
    /// Unknown top-level fields, written back untouched.
    pub extra: Map,
    /// The `overrides` and `aliases` objects as read, every entry: what is written back.
    pub raw: UsagePricingRaw,
}

/// A trimmed, non-empty model id of at most `USAGE_MODEL_ID_MAX` characters, or `None` (what a non-string gives in TS).
pub fn normalize_usage_model_id(value: &str) -> Option<String> {
    let id = str16::trim(value);
    (!id.is_empty() && str16::len(id) <= USAGE_MODEL_ID_MAX).then(|| id.to_owned())
}

/// A copy of the object `value` is; empty for anything else.
fn plain_record(value: Option<&Value>) -> Map {
    value.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// Tolerant read: a malformed entry is left out of the prices on its own, never the whole file.
pub fn parse_usage_pricing_file(raw: &Value) -> UsagePricingFile {
    let mut extra = plain_record(Some(raw));
    let overrides = plain_record(json::delete(&mut extra, "overrides").as_ref());
    let aliases = plain_record(json::delete(&mut extra, "aliases").as_ref());
    let mut out = UsagePricingFile { extra, raw: UsagePricingRaw { overrides, aliases }, ..Default::default() };
    for (model, rates) in &out.raw.overrides {
        if let (Some(id), Ok(rates)) = (normalize_usage_model_id(model), USAGE_MODEL_RATES_SCHEMA.safe_parse_as(rates)) {
            out.overrides.insert(id, rates);
        }
    }
    for (model, target) in &out.raw.aliases {
        if let (Some(from), Some(to)) = (normalize_usage_model_id(model), target.as_str().and_then(normalize_usage_model_id)) {
            if from != to {
                out.aliases.insert(from, to);
            }
        }
    }
    out
}

/// A validated edit of the prices: `None` as a value removes the entry.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsagePricingPatch {
    pub overrides: Option<IndexMap<String, Option<UsageModelRatesConfig>>>,
    pub aliases: Option<IndexMap<String, Option<String>>>,
}

/// The file after a validated edit: an edited model's entries as read (under any spelling of its id) are replaced; every
/// other entry stays as read.
pub fn patch_usage_pricing_file(file: &UsagePricingFile, patch: &UsagePricingPatch) -> UsagePricingFile {
    fn apply<T: Serialize>(entries: &Map, edits: Option<&IndexMap<String, Option<T>>>) -> Map {
        let mut next = entries.clone();
        for (model, value) in edits.into_iter().flatten() {
            next.retain(|key, _| normalize_usage_model_id(key).as_ref() != Some(model));
            if let Some(value) = value {
                next.insert(model.clone(), json::to_value(value));
            }
        }
        next
    }
    let mut document = file.extra.clone();
    document.insert("overrides".into(), apply(&file.raw.overrides, patch.overrides.as_ref()).into());
    document.insert("aliases".into(), apply(&file.raw.aliases, patch.aliases.as_ref()).into());
    parse_usage_pricing_file(&document.into())
}

/// The document to write.
pub fn serialize_usage_pricing_file(file: &UsagePricingFile) -> Map {
    let mut document = file.extra.clone();
    document.insert("version".into(), 1.into());
    document.insert("overrides".into(), file.raw.overrides.clone().into());
    document.insert("aliases".into(), file.raw.aliases.clone().into());
    document
}

// daemon/usage-history.json: the hourly usage ledger.
//
// `{ version, recordedSince, sessions: string[], cwds: string[], buckets: Row[] }`, where a Row is `[source, agent, model,
// speed, hour, cwdIndex | null, input, cacheRead, cacheWrite, cacheWrite1h, output, reasoning, requests, reportedCostUsd,
// reportedRequests, sessionIndexes[]]` and the indexes point into `cwds` and `sessions`. What this version can't read (unknown
// top-level fields, extra trailing columns, whole rows of a newer writer's source or speed) is written back unchanged.

/// 2: buckets keyed by a cwd index (version 1 rows carried a derived project string).
pub const USAGE_HISTORY_VERSION: i64 = 2;

string_enum! {
    /// Where a row's usage came from.
    pub enum UsageHistorySource {
        Transcripts = "transcripts",
        OrquesterChats = "orquester-chats",
    }
}
pub const USAGE_HISTORY_SOURCES: &[UsageHistorySource] = UsageHistorySource::ALL;

string_enum! {
    /// The service speed of a row's requests.
    pub enum UsageHistorySpeed {
        Standard = "standard",
        Fast = "fast",
        Ultrafast = "ultrafast",
    }
}
pub const USAGE_HISTORY_SPEEDS: &[UsageHistorySpeed] = UsageHistorySpeed::ALL;

string_enum! {
    /// A summed column of a row: indexes `UsageHistorySums`.
    pub enum UsageHistorySumField {
        Input = "input",
        CacheRead = "cacheRead",
        CacheWrite = "cacheWrite",
        CacheWrite1h = "cacheWrite1h",
        Output = "output",
        Reasoning = "reasoning",
        Requests = "requests",
        ReportedCostUsd = "reportedCostUsd",
        ReportedRequests = "reportedRequests",
    }
}
/// The summed columns of a row, in file order (columns 6–14).
pub const USAGE_HISTORY_SUM_FIELDS: &[UsageHistorySumField] = UsageHistorySumField::ALL;
/// Row columns 0–15; anything after is a newer writer's and kept as is.
const USAGE_HISTORY_ROW_COLUMNS: usize = 16;

/// The sums of a row. `sums[field]` reads and writes one by its `UsageHistorySumField`.
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageHistorySums {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    #[serde(rename = "cacheWrite1h")]
    pub cache_write_1h: f64,
    pub output: f64,
    pub reasoning: f64,
    pub requests: f64,
    pub reported_cost_usd: f64,
    pub reported_requests: f64,
}
impl Index<UsageHistorySumField> for UsageHistorySums {
    type Output = f64;
    fn index(&self, field: UsageHistorySumField) -> &f64 {
        match field {
            UsageHistorySumField::Input => &self.input,
            UsageHistorySumField::CacheRead => &self.cache_read,
            UsageHistorySumField::CacheWrite => &self.cache_write,
            UsageHistorySumField::CacheWrite1h => &self.cache_write_1h,
            UsageHistorySumField::Output => &self.output,
            UsageHistorySumField::Reasoning => &self.reasoning,
            UsageHistorySumField::Requests => &self.requests,
            UsageHistorySumField::ReportedCostUsd => &self.reported_cost_usd,
            UsageHistorySumField::ReportedRequests => &self.reported_requests,
        }
    }
}
impl IndexMut<UsageHistorySumField> for UsageHistorySums {
    fn index_mut(&mut self, field: UsageHistorySumField) -> &mut f64 {
        match field {
            UsageHistorySumField::Input => &mut self.input,
            UsageHistorySumField::CacheRead => &mut self.cache_read,
            UsageHistorySumField::CacheWrite => &mut self.cache_write,
            UsageHistorySumField::CacheWrite1h => &mut self.cache_write_1h,
            UsageHistorySumField::Output => &mut self.output,
            UsageHistorySumField::Reasoning => &mut self.reasoning,
            UsageHistorySumField::Requests => &mut self.requests,
            UsageHistorySumField::ReportedCostUsd => &mut self.reported_cost_usd,
            UsageHistorySumField::ReportedRequests => &mut self.reported_requests,
        }
    }
}

/// One hour of one (source, agent, raw model, speed, cwd). (TS `extends UsageHistorySums`: here they are `sums`.)
#[derive(Clone, Debug, PartialEq)]
pub struct UsageHistoryRow {
    pub sums: UsageHistorySums,
    pub source: UsageHistorySource,
    pub agent: String,
    pub model: String,
    pub speed: UsageHistorySpeed,
    /// UTC hour index (epoch ms / 3,600,000).
    pub hour: i64,
    /// The working directory, "" when unknown.
    pub cwd: String,
    pub sessions: Vec<String>,
    /// Trailing columns a newer writer added, written back as read.
    pub tail: Option<Vec<Value>>,
}

/// A read ledger. Not serialised as is: `serialize_usage_history_file`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsageHistoryFile {
    pub recorded_since: Option<String>,
    pub rows: Vec<UsageHistoryRow>,
    /// Rows this version can't read (a newer writer's source or speed), written back unchanged.
    pub unread_rows: Vec<Value>,
    /// The string tables as read: unread rows point into them, so a rewrite keeps them as its first entries.
    pub sessions: Vec<Value>,
    pub cwds: Vec<Value>,
    /// Unknown top-level fields, written back untouched.
    pub extra: Map,
}

/// What `parse_usage_history_file` gives.
#[derive(Clone, Debug, PartialEq)]
pub enum UsageHistoryFileRead {
    /// `{ ok: true }`. `pruned`: rows older than `min_hour` were left out.
    Ok { file: UsageHistoryFile, pruned: bool },
    /// `{ ok: false }`. `version` `None`: not a ledger at all; else a ledger of another version.
    Err { version: Option<f64> },
}

/// `table[index]` for a whole-number index; `None` when it is none, or out of the table.
fn table_entry<'t>(table: &'t [Value], index: &Value) -> Option<&'t Value> {
    table.get(usize::try_from(json::int(index)?).ok()?)
}

/// One row of this version, or `None`. `row` has at least `USAGE_HISTORY_ROW_COLUMNS` columns.
fn parse_usage_history_row(row: &[Value], sessions: &[Value], cwds: &[Value]) -> Option<UsageHistoryRow> {
    let [source, agent, model, speed, hour, cwd_index, ..] = row else { return None };
    let source = UsageHistorySource::from_name(source.as_str()?)?;
    let speed = UsageHistorySpeed::from_name(speed.as_str()?)?;
    let agent = agent.as_str().filter(|agent| !agent.is_empty())?;
    let model = model.as_str()?;
    let hour = num::safe_int(hour.as_f64()?)?;
    let cwd = if cwd_index.is_null() { "" } else { table_entry(cwds, cwd_index)?.as_str()? };
    let mut sums = UsageHistorySums::default();
    for (i, field) in USAGE_HISTORY_SUM_FIELDS.iter().enumerate() {
        sums[*field] = row.get(6 + i)?.as_f64().filter(|value| value.is_finite() && *value >= 0.0)?;
    }
    let indexes = row.get(USAGE_HISTORY_ROW_COLUMNS - 1)?.as_array()?;
    let ids: IndexSet<&str> =
        indexes.iter().filter_map(|i| table_entry(sessions, i)?.as_str()).filter(|id| !id.is_empty()).collect();
    Some(UsageHistoryRow {
        sums,
        source,
        agent: agent.to_owned(),
        model: model.to_owned(),
        speed,
        hour,
        cwd: cwd.to_owned(),
        sessions: ids.into_iter().map(str::to_owned).collect(),
        tail: row.get(USAGE_HISTORY_ROW_COLUMNS..).filter(|tail| !tail.is_empty()).map(<[Value]>::to_vec),
    })
}

/// Tolerant read of a parsed ledger document. A row that does not read as this version's is kept in `unread_rows`; one too
/// short to be any writer's is dropped. Rows whose hour is before `min_hour` are left out (retention).
pub fn parse_usage_history_file(raw: &Value, min_hour: Option<i64>) -> UsageHistoryFileRead {
    let Some(document) = raw.as_object() else { return UsageHistoryFileRead::Err { version: None } };
    match document.get("version").and_then(Value::as_f64) {
        Some(version) if version == USAGE_HISTORY_VERSION as f64 => {}
        version => return UsageHistoryFileRead::Err { version },
    }
    let list = |key: &str| document.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut extra = document.clone();
    extra.retain(|key, _| !matches!(key.as_str(), "version" | "recordedSince" | "sessions" | "cwds" | "buckets"));
    let recorded_since = document.get("recordedSince").and_then(Value::as_str).filter(|at| date::parse(at).is_finite());
    let mut file = UsageHistoryFile {
        recorded_since: recorded_since.map(str::to_owned),
        sessions: list("sessions"),
        cwds: list("cwds"),
        extra,
        ..Default::default()
    };
    let min_hour = min_hour.map_or(f64::NEG_INFINITY, |hour| hour as f64);
    let mut pruned = false;
    for entry in document.get("buckets").and_then(Value::as_array).into_iter().flatten() {
        // Shorter than a row of this version: no writer's row (a newer one only adds columns).
        let Some(row) = entry.as_array().filter(|row| row.len() >= USAGE_HISTORY_ROW_COLUMNS) else { continue };
        if row.get(4).and_then(Value::as_f64).is_some_and(|hour| hour < min_hour) {
            pruned = true;
            continue;
        }
        match parse_usage_history_row(row, &file.sessions, &file.cwds) {
            Some(parsed) => file.rows.push(parsed),
            None => file.unread_rows.push(entry.clone()),
        }
    }
    UsageHistoryFileRead::Ok { file, pruned }
}

/// Each distinct value once, after the `seed` entries (kept at their indexes).
struct StringTable {
    values: Vec<Value>,
    indexes: HashMap<String, usize>,
}
impl StringTable {
    fn new(seed: &[Value]) -> Self {
        let mut indexes = HashMap::new();
        for (i, value) in seed.iter().enumerate() {
            if let Some(value) = value.as_str() {
                indexes.entry(value.to_owned()).or_insert(i);
            }
        }
        Self { values: seed.to_vec(), indexes }
    }
    fn index(&mut self, value: &str) -> Value {
        if let Some(i) = self.indexes.get(value) {
            return (*i).into();
        }
        let i = self.values.len();
        self.indexes.insert(value.to_owned(), i);
        self.values.push(value.into());
        i.into()
    }
}

/// The document to write. The tables are rebuilt from the rows, after the tables as read when unread rows still point into
/// them.
pub fn serialize_usage_history_file(file: &UsageHistoryFile) -> Map {
    let keep_tables = !file.unread_rows.is_empty();
    let mut sessions = StringTable::new(if keep_tables { &file.sessions } else { &[] });
    let mut cwds = StringTable::new(if keep_tables { &file.cwds } else { &[] });
    let mut buckets: Vec<Value> = Vec::with_capacity(file.rows.len() + file.unread_rows.len());
    for r in &file.rows {
        let cwd = if r.cwd.is_empty() { Value::Null } else { cwds.index(&r.cwd) };
        let mut row: Vec<Value> =
            vec![r.source.as_str().into(), r.agent.as_str().into(), r.model.as_str().into(), r.speed.as_str().into(), r.hour.into(), cwd];
        row.extend(USAGE_HISTORY_SUM_FIELDS.iter().map(|field| json::number(r.sums[*field])));
        row.push(r.sessions.iter().map(|id| sessions.index(id)).collect::<Vec<_>>().into());
        row.extend(r.tail.iter().flatten().cloned());
        buckets.push(row.into());
    }
    buckets.extend(file.unread_rows.iter().cloned());
    let mut document = file.extra.clone();
    document.insert("version".into(), USAGE_HISTORY_VERSION.into());
    document.insert("recordedSince".into(), file.recorded_since.clone().into());
    document.insert("sessions".into(), sessions.values.into());
    document.insert("cwds".into(), cwds.values.into());
    document.insert("buckets".into(), buckets.into());
    document
}

// subagent-cache-ttl.json (auto mode's decision; daemon-side)

string_enum! {
    /// A subagent prompt-cache lifetime.
    pub enum SubagentCacheTtl {
        OneHour = "1h",
        FiveMinutes = "5m",
    }
}
string_enum! {
    /// How the last check ended. `Hold`: within the margin, the previous choice stayed. `Insufficient`: too few requests to judge.
    pub enum SubagentCacheTtlOutcome {
        OneHour = "1h",
        FiveMinutes = "5m",
        Hold = "hold",
        Insufficient = "insufficient",
    }
}

zod::schema! {
    pub static SUBAGENT_CACHE_TTL_STATE_SCHEMA = z::object([
        ("version", z::literal(1)),
        ("ttl", z::enum_(["1h", "5m"])),
        ("checkedAt", z::number().finite()),
        ("nextCheckAt", z::number().finite()),
        ("outcome", z::enum_(["1h", "5m", "hold", "insufficient"])),
        ("requests", z::number().finite()),
        ("changePct", z::number().finite().nullable()),
    ]);
}

/// What auto mode last decided for `claudeSubagentCacheTtl`. Derived from the transcripts, so a file that cannot be trusted
/// is dropped and decided again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentCacheTtlState {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// The lifetime Claude launches get until the next check.
    pub ttl: SubagentCacheTtl,
    /// Epoch ms of the check that produced `ttl`.
    pub checked_at: f64,
    /// Epoch ms of the next check.
    pub next_check_at: f64,
    pub outcome: SubagentCacheTtlOutcome,
    /// Subagent requests the check looked at.
    pub requests: f64,
    /// Estimated cache cost of 1h relative to 5m, in percent; `None` when not judged.
    pub change_pct: Option<f64>,
}

/// The state, or `None` when it does not read.
pub fn parse_subagent_cache_ttl_state(value: &Value) -> Option<SubagentCacheTtlState> {
    SUBAGENT_CACHE_TTL_STATE_SCHEMA.safe_parse_as(value).ok()
}
