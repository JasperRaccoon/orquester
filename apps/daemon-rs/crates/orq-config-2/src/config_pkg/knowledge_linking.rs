//! Port of packages/config/src/knowledge-linking.ts
//!
//! `state.json`: the Knowledge Graph plugin's linking state: the myKG session the graph lives in, what is waiting to be
//! linked, the run in flight (persisted BEFORE its child is spawned, so a restart re-runs it), recent run results, token
//! totals and the last error. And `pair-checks.json`: LLM pair checks of two entries.
//!
//! The run and worker records MIRROR the API's `KnowledgeRunSummary` / `KnowledgeWorkerView`; keep them in step.
//!
//! Tolerance: every object is `passthrough` (in Rust: its `extra` map), so a field a newer build added survives this build's
//! rewrite; every field reads with a default, so a bad value costs that field, never the file. A list entry that does not
//! read is dropped.
//!
//! A file a NEWER build wrote (a higher `version`) is read, not moved aside: [`read_knowledge_linking_state`] reads the
//! fields this build knows, says whether every one of them read exactly as written (`intact`), and keeps the newer version
//! and every unknown field for a rewrite. The daemon runs no linking on it and writes it back only when it read intact.
//!
//! **Any change to an existing field's TYPE or MEANING must bump the file `version`.**
use indexmap::IndexMap;
use rt::json;
use rt::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zod::{Schema, Val, z};

pub const KNOWLEDGE_LINKING_STATE_VERSION: i64 = 1;
/// Run summaries kept (newest first).
pub const KNOWLEDGE_RECENT_RUNS_MAX: usize = 20;
/// Worker records kept (the current run's and the most recent ones).
pub const KNOWLEDGE_RECENT_WORKERS_MAX: usize = 40;
/// Days of per-day token totals kept (the week's figure reads the last 7).
pub const KNOWLEDGE_TOKEN_DAYS_MAX: usize = 35;

/// A closed string union: its wire strings, `as_str`, `parse` (`None` for another string) and every value in TS order.
macro_rules! string_union {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? })+) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $text)] $variant),+ }
        impl $name {
            /// Every value, in the TS order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The wire string.
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
            /// The value of a wire string.
            pub fn parse(text: &str) -> Option<$name> {
                match text { $($text => Some($name::$variant),)+ _ => None }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    )+};
}
string_union! {
    /// `KnowledgeRunRecord["mode"]` (the API's `KnowledgeRunMode`).
    KnowledgeRunRecordMode { Full = "full", Update = "update", GrowSchema = "grow-schema", Rebuild = "rebuild" }
    /// `KnowledgeRunRecord["outcome"]`.
    KnowledgeRunRecordOutcome { Running = "running", Ok = "ok", Failed = "failed", Cancelled = "cancelled" }
    /// `KnowledgeWorkerRecord["state"]`.
    KnowledgeWorkerRecordState { Running = "running", Done = "done", Failed = "failed" }
    /// `KnowledgePauseRecord["reason"]` (the API's `KnowledgePauseReason`).
    KnowledgePauseRecordReason { UsageLimit = "usage-limit", NoAccount = "no-account", NotInstalled = "not-installed", PluginOff = "plugin-off", Error = "error" }
    /// `(typeof KNOWLEDGE_PAIR_CHECK_VERDICTS)[number]`.
    KnowledgePairCheckVerdict { Contradicts = "contradicts", Consistent = "consistent", Unrelated = "unrelated" }
}

fn count() -> Schema {
    z::number().int().nonnegative().catch(0)
}
fn nullable_string() -> Schema {
    z::string().nullable().catch(Value::Null)
}
fn strings() -> Schema {
    z::array(z::string()).catch(json!([]))
}
fn run_mode() -> Schema {
    z::enum_(KnowledgeRunRecordMode::ALL.iter().map(|m| m.as_str()))
}

/// A list whose unreadable entries are dropped, never the file.
fn tolerant_list(item: Schema) -> Schema {
    z::array(z::unknown()).catch(json!([])).transform(move |values: Val| match values.into_value() {
        Value::Array(values) => values.iter().filter_map(|value| item.safe_parse(value).ok()).collect::<Vec<Value>>(),
        _ => Vec::new(),
    })
}

/// Entry id → its last re-link; an entry whose record does not read is dropped (it may be re-linked once more).
fn relink_attempts_schema() -> Schema {
    z::unknown().transform(|value: Val| {
        let mut out = Map::new();
        for (id, item) in json::record(value.as_ref()).into_iter().flatten() {
            if let Ok(read) = KNOWLEDGE_RELINK_ATTEMPT_SCHEMA.safe_parse(item) {
                out.insert(id.clone(), read);
            }
        }
        out
    })
}

fn token_pair_schema() -> Schema {
    z::object([("in", count()), ("out", count())]).passthrough().catch(json!({ "in": 0, "out": 0 }))
}

zod::schema! {
    /// `knowledgeRunRecordSchema`: one [`KnowledgeRunRecord`].
    pub static KNOWLEDGE_RUN_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("mode", run_mode()),
        ("startedAt", z::string()),
        ("finishedAt", nullable_string()),
        ("durationMs", z::number().nonnegative().nullable().catch(Value::Null)),
        ("entries", count()),
        ("tasks", count()),
        ("tokensIn", count()),
        ("tokensOut", count()),
        ("outcome", z::enum_(KnowledgeRunRecordOutcome::ALL.iter().map(|o| o.as_str())).catch("failed")),
        ("error", nullable_string()),
    ])
    .passthrough();

    /// `knowledgeWorkerRecordSchema`: one [`KnowledgeWorkerRecord`].
    pub static KNOWLEDGE_WORKER_RECORD_SCHEMA = z::object([
        ("sessionId", z::string().min(1)),
        ("accountId", z::string().catch("")),
        ("runId", z::string().min(1)),
        ("state", z::enum_(KnowledgeWorkerRecordState::ALL.iter().map(|s| s.as_str())).catch("done")),
        ("tasks", count()),
        ("startedAt", z::string()),
        ("finishedAt", nullable_string()),
    ])
    .passthrough();

    /// `knowledgeCurrentRunSchema`: one [`KnowledgeCurrentRunRecord`].
    pub static KNOWLEDGE_CURRENT_RUN_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("mode", run_mode()),
        ("startedAt", z::string()),
        ("session", nullable_string()),
        ("entryIds", strings()),
        ("entryHashes", z::record_of(z::string()).catch(json!({}))),
        ("tasks", count()),
        ("tokensIn", count()),
        ("tokensOut", count()),
        ("pid", z::number().int().positive().nullable().catch(Value::Null)),
        ("pidStartTime", z::number().int().nonnegative().nullable().catch(Value::Null)),
        ("relinkEntryIds", z::array(z::string()).optional().catch(zod::UNDEFINED)),
        ("contextEntryIds", z::array(z::string()).optional().catch(zod::UNDEFINED)),
    ])
    .passthrough();

    /// `knowledgePauseRecordSchema`: one [`KnowledgePauseRecord`].
    pub static KNOWLEDGE_PAUSE_RECORD_SCHEMA = z::object([
        ("reason", z::enum_(KnowledgePauseRecordReason::ALL.iter().map(|r| r.as_str()))),
        ("message", z::string().catch("")),
        ("resumesAt", nullable_string()),
    ])
    .passthrough();

    /// `knowledgeRelinkAttemptSchema`: one [`KnowledgeRelinkAttemptRecord`].
    pub static KNOWLEDGE_RELINK_ATTEMPT_SCHEMA = z::object([
        ("version", z::number().int().nonnegative()),
        ("contentHash", z::string().min(1)),
        ("failures", count()),
    ])
    .passthrough();

    /// `knowledgeRelinkStateSchema`: a [`KnowledgeRelinkStateRecord`].
    pub static KNOWLEDGE_RELINK_STATE_SCHEMA = z::object([
        ("done", count()),
        ("gapQueue", strings()),
        ("gapPairs", z::record_of(z::string()).catch(json!({}))),
        ("prepared", strings()),
        ("attempts", relink_attempts_schema().default(json!({}))),
    ])
    .passthrough();

    /// `knowledgeLinkingStateSchema`: a [`KnowledgeLinkingStateRecord`].
    pub static KNOWLEDGE_LINKING_STATE_SCHEMA = z::object([
        ("version", z::literal(KNOWLEDGE_LINKING_STATE_VERSION)),
        ("session", nullable_string()),
        ("pendingSince", nullable_string()),
        ("pendingEntryIds", strings()),
        ("rebuildRequested", z::boolean().catch(false)),
        ("resumeSession", nullable_string()),
        (
            "schema",
            z::object([("entriesAtChange", count()), ("changedSince", count())]).passthrough().catch(json!({ "entriesAtChange": 0, "changedSince": 0 })),
        ),
        ("currentRun", KNOWLEDGE_CURRENT_RUN_SCHEMA.nullable().catch(Value::Null)),
        ("pause", KNOWLEDGE_PAUSE_RECORD_SCHEMA.nullable().catch(Value::Null)),
        ("recentRuns", tolerant_list(KNOWLEDGE_RUN_RECORD_SCHEMA.clone())),
        ("workers", tolerant_list(KNOWLEDGE_WORKER_RECORD_SCHEMA.clone())),
        (
            "tokens",
            z::object([("total", token_pair_schema()), ("byDay", z::record_of(token_pair_schema()).catch(json!({})))])
                .passthrough()
                .catch(json!({ "total": { "in": 0, "out": 0 }, "byDay": {} })),
        ),
        ("lastError", z::object([("message", z::string()), ("at", z::string())]).passthrough().nullable().catch(Value::Null)),
        (
            "relink",
            KNOWLEDGE_RELINK_STATE_SCHEMA
                .catch_fn(|_| json::to_value(&empty_knowledge_relink_state()))
                .default_fn(|| json::to_value(&empty_knowledge_relink_state())),
        ),
    ])
    .passthrough();
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRunRecord {
    pub id: String,
    pub mode: KnowledgeRunRecordMode,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: Option<f64>,
    #[serde(with = "rt::serde_ext::int")]
    pub entries: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub tasks: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub tokens_in: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub tokens_out: i64,
    pub outcome: KnowledgeRunRecordOutcome,
    pub error: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWorkerRecord {
    pub session_id: String,
    pub account_id: String,
    pub run_id: String,
    pub state: KnowledgeWorkerRecordState,
    #[serde(with = "rt::serde_ext::int")]
    pub tasks: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The run in flight, written before its child starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCurrentRunRecord {
    pub id: String,
    pub mode: KnowledgeRunRecordMode,
    pub started_at: String,
    /// The myKG session it extracts into: the recorded one for `update`/`grow-schema`; for `full` and `rebuild`, `None`
    /// until the child names the session it created (`Session: <name>`).
    pub session: Option<String>,
    /// Entries the run links (their link state is set when it ends).
    pub entry_ids: Vec<String>,
    /// Each entry's `contentHash` when the run started: only an entry still at that hash is marked `linked` (or `failed`)
    /// when the run ends; one edited meanwhile stays pending for the next run.
    pub entry_hashes: IndexMap<String, String>,
    #[serde(with = "rt::serde_ext::int")]
    pub tasks: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub tokens_in: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub tokens_out: i64,
    /// The child's pid while it runs (a restart stops a survivor before re-running).
    #[serde(with = "rt::serde_ext::int_opt")]
    pub pid: Option<i64>,
    /// That pid's start time (Linux: `/proc/<pid>/stat` field 22, clock ticks since boot), so a restart never signals another
    /// process that reused the pid; `None` when it was not read.
    #[serde(with = "rt::serde_ext::int_opt")]
    pub pid_start_time: Option<i64>,
    /// Entries the run re-links with neighbour context, also in `entry_ids`: not new content, so they never count toward
    /// schema growth, and a run that does not succeed leaves them to the re-linker rather than the pending set. Absent: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relink_entry_ids: Option<Vec<String>>,
    /// Entries whose Pass 2 task this run showed with neighbour context, recorded as the tasks are handed out: only these
    /// record the linking-context version when the run links them. Absent: none yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_entry_ids: Option<Vec<String>>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgePauseRecord {
    pub reason: KnowledgePauseRecordReason,
    pub message: String,
    pub resumes_at: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One entry's last re-link: at which linking-context version and content hash, and how many re-links in a row at those
/// failed to extract it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRelinkAttemptRecord {
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub content_hash: String,
    #[serde(with = "rt::serde_ext::int")]
    pub failures: i64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Automatic re-linking: what outlives a restart. Which entries still need it is read from the entries themselves (their
/// linking-context version), so only the extra bookkeeping is here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRelinkStateRecord {
    /// Entries re-linked in the current wave (status `relink.done`); back to 0 once nothing is left.
    #[serde(with = "rt::serde_ext::int")]
    pub done: i64,
    /// Entries queued by link gaps, re-linked whatever their context version.
    pub gap_queue: Vec<String>,
    /// Link-gap pairs already handled (`"<a> <b>"`, sorted ids) → `"<hash a> <hash b>"` then: retried only after an edit.
    pub gap_pairs: IndexMap<String, String>,
    /// Entries whose myKG manifest keys were dropped and cached answers cleared, not yet re-linked: every later update run
    /// carries them and their answers are never cleared twice, so a resumed or retried run keeps what it already paid for.
    pub prepared: Vec<String>,
    /// Each re-linked entry's last re-link (absent from older files: none): an entry already re-linked at the current version
    /// and content hash is not taken again, and one whose re-link failed to extract is retried a bounded number of times.
    pub attempts: IndexMap<String, KnowledgeRelinkAttemptRecord>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// No re-linking done yet.
pub fn empty_knowledge_relink_state() -> KnowledgeRelinkStateRecord {
    KnowledgeRelinkStateRecord { done: 0, gap_queue: Vec::new(), gap_pairs: IndexMap::new(), prepared: Vec::new(), attempts: IndexMap::new(), extra: Map::new() }
}

/// `KnowledgeLinkingStateRecord["schema"]`: schema growth policy inputs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSchemaGrowthRecord {
    /// Entries when the schema last changed.
    #[serde(with = "rt::serde_ext::int")]
    pub entries_at_change: i64,
    /// Entries linked since.
    #[serde(with = "rt::serde_ext::int")]
    pub changed_since: i64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `{ in, out }` token counts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeTokenPairRecord {
    #[serde(rename = "in", with = "rt::serde_ext::int")]
    pub in_: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub out: i64,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `KnowledgeLinkingStateRecord["tokens"]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeTokensRecord {
    pub total: KnowledgeTokenPairRecord,
    /// `YYYY-MM-DD` (UTC) → that day's totals.
    pub by_day: IndexMap<String, KnowledgeTokenPairRecord>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `KnowledgeLinkingStateRecord["lastError"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeLastErrorRecord {
    pub message: String,
    pub at: String,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeLinkingStateRecord {
    /// [`KNOWLEDGE_LINKING_STATE_VERSION`].
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// The myKG session the graph lives in (`mykg_sessions/<session>`); `None` before the first run.
    pub session: Option<String>,
    /// When the first change still waiting to be linked was recorded.
    pub pending_since: Option<String>,
    pub pending_entry_ids: Vec<String>,
    /// A "Rebuild graph" waits for the run in flight.
    pub rebuild_requested: bool,
    /// A full extract or rebuild that created this session and did not finish: the next full or rebuild run resumes it
    /// (`--session`, no `--update`), reusing the tasks it answered.
    pub resume_session: Option<String>,
    pub schema: KnowledgeSchemaGrowthRecord,
    pub current_run: Option<KnowledgeCurrentRunRecord>,
    /// A pause that outlives the process (an error, waiting for a usage reset).
    pub pause: Option<KnowledgePauseRecord>,
    pub recent_runs: Vec<KnowledgeRunRecord>,
    pub workers: Vec<KnowledgeWorkerRecord>,
    pub tokens: KnowledgeTokensRecord,
    pub last_error: Option<KnowledgeLastErrorRecord>,
    /// Automatic re-linking; absent from older files: nothing done yet.
    pub relink: KnowledgeRelinkStateRecord,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The state before the first run.
pub fn empty_knowledge_linking_state() -> KnowledgeLinkingStateRecord {
    KnowledgeLinkingStateRecord {
        version: KNOWLEDGE_LINKING_STATE_VERSION,
        session: None,
        pending_since: None,
        pending_entry_ids: Vec::new(),
        rebuild_requested: false,
        resume_session: None,
        schema: KnowledgeSchemaGrowthRecord::default(),
        current_run: None,
        pause: None,
        recent_runs: Vec::new(),
        workers: Vec::new(),
        tokens: KnowledgeTokensRecord::default(),
        last_error: None,
        relink: empty_knowledge_relink_state(),
        extra: Map::new(),
    }
}

/// Reads a `state.json` value. Throws when it is not a version-1 object (the caller keeps the file aside and starts empty);
/// anything inside it that does not read falls back to its default.
pub fn parse_knowledge_linking_state(value: &Value) -> Result<KnowledgeLinkingStateRecord> {
    KNOWLEDGE_LINKING_STATE_SCHEMA
        .safe_parse_as(value)
        .map_err(|_| Error::new(format!("Not a version-{KNOWLEDGE_LINKING_STATE_VERSION} knowledge linking state.")))
}

/// What [`read_knowledge_linking_state`] gives.
#[derive(Clone, Debug, PartialEq)]
pub enum KnowledgeLinkingStateRead {
    /// `kind: "current"`.
    Current { state: KnowledgeLinkingStateRecord },
    /// `kind: "newer"`.
    Newer {
        /// The file's version (written back on a rewrite).
        version: i64,
        /// What this build reads of it (its unknown fields kept); `state.version` is this build's.
        state: KnowledgeLinkingStateRecord,
        /// Every field this build knows that the file holds read exactly as written (none fell back to a default, no list
        /// entry was dropped): only then may the file be written back.
        intact: bool,
    },
}
impl KnowledgeLinkingStateRead {
    /// `read.state`, whatever the kind.
    pub fn state(&self) -> &KnowledgeLinkingStateRecord {
        match self {
            Self::Current { state } | Self::Newer { state, .. } => state,
        }
    }
    /// `read.state`, by value.
    pub fn into_state(self) -> KnowledgeLinkingStateRecord {
        match self {
            Self::Current { state } | Self::Newer { state, .. } => state,
        }
    }
}

/// Reads a `state.json` value, a newer build's included (see the module's header). Throws when it is neither a version-1
/// object nor an object of a higher integer version.
pub fn read_knowledge_linking_state(value: &Value) -> Result<KnowledgeLinkingStateRead> {
    let version = json::get_int(value, &["version"]).filter(|version| *version > KNOWLEDGE_LINKING_STATE_VERSION);
    let (Some(record), Some(version)) = (value.as_object(), version) else {
        return Ok(KnowledgeLinkingStateRead::Current { state: parse_knowledge_linking_state(value)? });
    };
    let mut known = record.clone();
    known.insert("version".into(), KNOWLEDGE_LINKING_STATE_VERSION.into());
    let unreadable = || Error::new("Not a readable knowledge linking state.");
    let state = KNOWLEDGE_LINKING_STATE_SCHEMA.safe_parse(&Value::Object(known)).map_err(|_| unreadable())?;
    let intact = KNOWLEDGE_LINKING_STATE_SCHEMA.shape().keys().all(|key| {
        let key: &str = key;
        key == "version" || record.get(key).is_none_or(|written| state.get(key).is_some_and(|read| json::deep_equal(written, read)))
    });
    Ok(KnowledgeLinkingStateRead::Newer { version, state: json::from_value(state).map_err(|_| unreadable())?, intact })
}

/// The file text; `version` is a newer file's own ([`read_knowledge_linking_state`]), `None` for this build's.
pub fn serialize_knowledge_linking_state(state: &KnowledgeLinkingStateRecord, version: Option<i64>) -> String {
    let mut state = json::to_value(state);
    if let Value::Object(state) = &mut state {
        state.insert("version".into(), version.unwrap_or(KNOWLEDGE_LINKING_STATE_VERSION).into());
    }
    json::stringify_pretty(&state, 2) + "\n"
}

// ---------------------------------------------------------------------------
// pair-checks.json: LLM pair checks of two entries
// ---------------------------------------------------------------------------
//
// One record per checked pair (`a` < `b`) with both entries' content hashes when it was checked: a record whose hashes no
// longer match is stale (kept until the pair is checked again). `attempts`: the round tasks (pair checks and round task
// sources' items) that rounds handed out and got no acceptable answer for, by item (the same input), so one no worker can
// answer is given up after a few rounds instead of being asked first in every round. Tolerant like `state.json`: records are
// `passthrough`, a record that does not read is kept verbatim in `rejected` (or `rejected_attempts`) and written back,
// unknown top-level keys too. A file of a newer version is read for what this build knows and never written.

pub const KNOWLEDGE_PAIR_CHECKS_VERSION: i64 = 1;
pub const KNOWLEDGE_PAIR_CHECK_VERDICTS: &[KnowledgePairCheckVerdict] = KnowledgePairCheckVerdict::ALL;

zod::schema! {
    /// `knowledgePairCheckRecordSchema`: one [`KnowledgePairCheckRecord`].
    pub static KNOWLEDGE_PAIR_CHECK_RECORD_SCHEMA = z::object([
        ("a", z::string().min(1)),
        ("b", z::string().min(1)),
        ("hashA", z::string().min(1)),
        ("hashB", z::string().min(1)),
        ("verdict", z::enum_(KNOWLEDGE_PAIR_CHECK_VERDICTS.iter().map(|v| v.as_str()))),
        ("note", nullable_string()),
        ("checkedAt", z::string()),
        ("inputVersion", z::number().int().min(1).optional().catch(zod::UNDEFINED)),
    ])
    .passthrough();

    /// `knowledgeRoundAttemptRecordSchema`: one [`KnowledgeRoundAttemptRecord`].
    pub static KNOWLEDGE_ROUND_ATTEMPT_RECORD_SCHEMA = z::object([
        ("key", z::string().min(1)),
        ("step", z::string()),
        ("label", z::string().catch("")),
        ("failures", z::number().int().min(0)),
        ("lastAt", z::string()),
        ("gaveUpAt", nullable_string()),
    ])
    .passthrough();
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgePairCheckRecord {
    pub a: String,
    pub b: String,
    pub hash_a: String,
    pub hash_b: String,
    pub verdict: KnowledgePairCheckVerdict,
    pub note: Option<String>,
    pub checked_at: String,
    /// The version of the input the check was asked on (the daemon's `PAIR_CHECK_INPUT_VERSION`); absent: 1 (each body's
    /// opening only). A check on an older input may be asked again.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub input_version: Option<i64>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One round task item that rounds failed to get an answer for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRoundAttemptRecord {
    /// The item: a pair check's pair at its hashes, or a source's task id (its exact input).
    pub key: String,
    pub step: String,
    pub label: String,
    /// Rounds that handed it out and ended without an acceptable answer.
    #[serde(with = "rt::serde_ext::int")]
    pub failures: i64,
    pub last_at: String,
    /// When it was given up on (no round asks it again); `None` while it is still asked.
    pub gave_up_at: Option<String>,
    /// Keys this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A read `pair-checks.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgePairChecksFile {
    pub version: i64,
    pub checks: Vec<KnowledgePairCheckRecord>,
    /// Round task items that rounds got no acceptable answer for (absent in older files).
    pub attempts: Vec<KnowledgeRoundAttemptRecord>,
    /// Records this build could not read, written back as they were.
    pub rejected: Vec<Value>,
    /// Attempt records this build could not read, written back as they were.
    pub rejected_attempts: Vec<Value>,
    /// Unknown top-level keys, written back as they were.
    pub extra: Map<String, Value>,
    /// A newer build's file: read, never written.
    pub read_only: bool,
}

/// A file with nothing checked.
pub fn empty_knowledge_pair_checks_file() -> KnowledgePairChecksFile {
    KnowledgePairChecksFile {
        version: KNOWLEDGE_PAIR_CHECKS_VERSION,
        checks: Vec::new(),
        attempts: Vec::new(),
        rejected: Vec::new(),
        rejected_attempts: Vec::new(),
        extra: Map::new(),
        read_only: false,
    }
}

/// The records of a list that read, and the others as they were. Anything that is no list is empty.
fn records<T: DeserializeOwned>(value: Option<&Value>, schema: &Schema) -> (Vec<T>, Vec<Value>) {
    let (mut read, mut rejected) = (Vec::new(), Vec::new());
    for item in value.and_then(Value::as_array).into_iter().flatten() {
        match schema.safe_parse_as(item) {
            Ok(record) => read.push(record),
            Err(_) => rejected.push(item.clone()),
        }
    }
    (read, rejected)
}

/// Reads a `pair-checks.json` value; anything that is not an object reads as an empty file.
pub fn read_knowledge_pair_checks_file(value: &Value) -> KnowledgePairChecksFile {
    let Some(record) = value.as_object() else { return empty_knowledge_pair_checks_file() };
    let version = record.get("version").and_then(json::int).unwrap_or(KNOWLEDGE_PAIR_CHECKS_VERSION);
    let (checks, rejected) = records(record.get("checks"), &KNOWLEDGE_PAIR_CHECK_RECORD_SCHEMA);
    let (attempts, rejected_attempts) = records(record.get("attempts"), &KNOWLEDGE_ROUND_ATTEMPT_RECORD_SCHEMA);
    // A non-array `attempts` stays as it was too.
    let extra = record.iter().filter(|(key, item)| *key != "version" && *key != "checks" && !(*key == "attempts" && item.is_array()));
    KnowledgePairChecksFile {
        version: version.max(KNOWLEDGE_PAIR_CHECKS_VERSION),
        checks,
        attempts,
        rejected,
        rejected_attempts,
        extra: extra.map(|(key, item)| (key.clone(), item.clone())).collect(),
        read_only: version > KNOWLEDGE_PAIR_CHECKS_VERSION,
    }
}

/// The file text of `pair-checks.json`.
pub fn serialize_knowledge_pair_checks_file(file: &KnowledgePairChecksFile) -> String {
    let mut out = Map::new();
    out.insert("version".into(), file.version.into());
    out.insert("checks".into(), file.checks.iter().map(json::to_value).chain(file.rejected.iter().cloned()).collect());
    let attempts: Vec<Value> = file.attempts.iter().map(json::to_value).chain(file.rejected_attempts.iter().cloned()).collect();
    if !attempts.is_empty() {
        out.insert("attempts".into(), attempts.into());
    }
    out.extend(file.extra.clone());
    json::order_keys(&mut out);
    json::stringify_pretty(&out, 2) + "\n"
}

#[cfg(test)]
#[path = "knowledge_linking_test.rs"]
mod knowledge_linking_test;
