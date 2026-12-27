//! Port of apps/daemon/src/agent-host/adapters/claude/usage.ts
//!
//! Claude adapter: token usage and subscription windows (spec §4.1, §4.2, §4.5 "Token usage").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` (the usage normalisers) and
//! `apps/server/src/provider/Layers/claudeUsageLimits.ts`.
//!
//! Two sources produce the same window ids so a turn-driven `rate_limit_event` lands on the row the probe's `get_usage` established:
//! - `usage_EXPERIMENTAL…` (during the probe) reports every window at once as 0–100 percentages with ISO reset times.
//! - `rate_limit_event` (streamed during a turn) names one window at a time, with an epoch-seconds reset and, on CLI 2.1.210, **no
//!   percentage at all** (fixtures/claude README observation 16), which is why that path can only mark the cached snapshot stale.
//!
//! An `unknown` argument is an `Option<&Value>`: `None` is JS `undefined`, so `record.get("key")` passes as it is.
use super::classify::non_negative_int;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderUsageLimits, ProviderUsageLimitsUpdate, ProviderUsageUnavailable, ProviderUsageUnavailableReason, ProviderUsageWindow,
    ProviderUsageWindowKind, RuntimeTaskUsage, RuntimeTurnState, ThreadTokenUsage, TurnTokenUsage, TurnTokenUsageStatus,
};
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::{Error, KeyOrder, Result, num, str16};
use std::ops::{Deref, DerefMut};
use std::sync::LazyLock;

const SESSION_MINS: i64 = 5 * 60;
const WEEK_MINS: i64 = 7 * 24 * 60;

// --- Token usage ---

fn finite_non_negative_integer(value: Option<&Value>) -> Option<i64> {
    json::num(value?).filter(|value| value.is_finite() && *value >= 0.0).map(num::round_i64)
}

fn finite_positive_integer(value: Option<&Value>) -> Option<i64> {
    json::num(value?).filter(|value| value.is_finite() && *value > 0.0).map(num::round_i64)
}

/// `(a ?? 0) + (b ?? 0) + …`.
fn sum<const N: usize>(counts: [Option<i64>; N]) -> i64 {
    counts.into_iter().flatten().fold(0, i64::saturating_add)
}

fn claude_usage_input_tokens(usage: &Map<String, Value>) -> i64 {
    sum(["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
        .map(|key| finite_non_negative_integer(usage.get(key))))
}

fn claude_usage_output_tokens(usage: &Map<String, Value>) -> i64 {
    finite_non_negative_integer(usage.get("output_tokens")).unwrap_or(0)
}

fn last_claude_usage_iteration(value: &Map<String, Value>) -> Option<&Map<String, Value>> {
    value.get("iterations")?.as_array()?.iter().rev().find_map(Value::as_object)
}

/// The tokens one `usage` block accounts for: its `total_tokens`, else input (cache reads and writes included) plus output. `None`
/// when that is 0.
pub fn claude_total_processed_tokens(value: Option<&Value>) -> Option<i64> {
    total_processed_tokens_of(json::record(value)?)
}

fn total_processed_tokens_of(usage: &Map<String, Value>) -> Option<i64> {
    let explicit = finite_non_negative_integer(usage.get("total_tokens")).filter(|total| *total > 0);
    let total = || claude_usage_input_tokens(usage).saturating_add(claude_usage_output_tokens(usage));
    explicit.or_else(|| Some(total()).filter(|total| *total > 0))
}

/// The context-meter snapshot, plus `last_used_tokens`: the before-value a compaction boundary reports. `ThreadTokenUsage` on the wire
/// has no such field (§4.2 puts it on `thread.state.changed {beforeTokens}` instead), so it stays internal to this module and its
/// caller. TS `extends ThreadTokenUsage`: the wire fields are reached by deref.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeTokenUsageSnapshot {
    pub base: ThreadTokenUsage,
    pub last_used_tokens: Option<i64>,
}
impl Deref for ClaudeTokenUsageSnapshot {
    type Target = ThreadTokenUsage;
    fn deref(&self) -> &ThreadTokenUsage {
        &self.base
    }
}
impl DerefMut for ClaudeTokenUsageSnapshot {
    fn deref_mut(&mut self) -> &mut ThreadTokenUsage {
        &mut self.base
    }
}

/// What [`make_token_usage_snapshot`] reads.
#[derive(Default)]
struct SnapshotInput {
    active_tokens: i64,
    context_window: Option<i64>,
    total_processed_tokens: Option<i64>,
    last_used_tokens: Option<i64>,
}

fn make_token_usage_snapshot(input: SnapshotInput) -> Option<ClaudeTokenUsageSnapshot> {
    if input.active_tokens <= 0 {
        return None;
    }
    let max_tokens = input.context_window.filter(|window| *window > 0);
    let used_tokens = max_tokens.map_or(input.active_tokens, |max| input.active_tokens.min(max));
    Some(ClaudeTokenUsageSnapshot {
        base: ThreadTokenUsage {
            used_tokens,
            total_processed_tokens: input.total_processed_tokens.filter(|total| *total > used_tokens),
            max_tokens,
            key_order: KeyOrder::of(&["usedTokens", "totalProcessedTokens", "maxTokens"]),
            ..Default::default()
        },
        last_used_tokens: Some(input.last_used_tokens.unwrap_or(used_tokens)),
    })
}

/// A live `usage` block (assistant snapshot, `message_delta`, `result`).
pub fn normalize_active_token_usage(
    value: Option<&Value>,
    context_window: Option<i64>,
    total_processed_tokens: Option<i64>,
) -> Option<ClaudeTokenUsageSnapshot> {
    let usage = json::record(value)?;
    let active_tokens = total_processed_tokens_of(last_claude_usage_iteration(usage).unwrap_or(usage))?;
    make_token_usage_snapshot(SnapshotInput { active_tokens, context_window, total_processed_tokens, last_used_tokens: None })
}

const PROMPT_CACHE_1H_MS: i64 = 60 * 60_000;
const PROMPT_CACHE_5M_MS: i64 = 5 * 60_000;

/// The prompt-cache lifetime one request wrote, in ms, from its `usage.cache_creation` split (the stream's `message_delta` carries it
/// on its last `iterations` entry only): 1h when any 1h tokens were written, else 5m when any 5m tokens were, else `None`: a request
/// served whole from the cache wrote no entry, so its lifetime is unknown (idle compaction then leaves the thread alone). *T3:
/// `claudePromptCacheTtlMs`.*
// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts
pub fn claude_prompt_cache_ttl_ms(value: Option<&Value>) -> Option<i64> {
    let usage = json::record(value)?;
    let own = usage.get("cache_creation").filter(|creation| !creation.is_null());
    let split = json::record(own.or_else(|| last_claude_usage_iteration(usage)?.get("cache_creation")))?;
    let wrote = |key: &str| finite_non_negative_integer(split.get(key)).unwrap_or(0) > 0;
    if wrote("ephemeral_1h_input_tokens") {
        return Some(PROMPT_CACHE_1H_MS);
    }
    wrote("ephemeral_5m_input_tokens").then_some(PROMPT_CACHE_5M_MS)
}

/// Drop the internal `last_used_tokens` before an event carries the snapshot.
pub fn to_thread_token_usage(snapshot: &ClaudeTokenUsageSnapshot) -> ThreadTokenUsage {
    snapshot.base.clone()
}

/// `result.modelUsage` → §7.6's "total processed across the thread".
///
/// `result.usage` cannot answer this: the SDK documents it as *"MAIN AGENT LOOP ONLY — excludes Task subagent, sidechain, and auxiliary
/// model calls, and is per-turn in streaming-input sessions"*. `modelUsage` is the opposite: every model call through the query
/// pipeline, subagents and compaction included, **cumulative across turns**, so the latest result already carries the running total
/// and summing across results would double-count.
pub fn total_processed_from_model_usage(model_usage: Option<&Value>) -> Option<i64> {
    let mut total: i64 = 0;
    for row in json::record(model_usage)?.values().filter_map(Value::as_object) {
        let counts = ["inputTokens", "outputTokens", "cacheReadInputTokens", "cacheCreationInputTokens"];
        total = total.saturating_add(sum(counts.map(|key| finite_non_negative_integer(row.get(key)))));
    }
    (total > 0).then_some(total)
}

/// `Query.getContextUsage({detail:"summary"})` → the meter snapshot.
///
/// This is the CLI's own `/context` accounting, so the meter can match the CLI to the token. `summary` answers from the last response's
/// usage plus local estimates and makes **no** token-count API calls.
///
/// Two deliberate choices:
/// - The denominator is **`rawMaxTokens`**, not `maxTokens`: the SDK documents it as *"the window usage is measured against: the
///   resolved autocompact window — the model's believed limit, or a smaller compaction-policy window"*, which is exactly what the CLI's
///   own percentage divides by. A response that predates the field falls back to `maxTokens`.
/// - `auto_compact_at_tokens` prefers the reported `autoCompactThreshold` and otherwise subtracts the **`kind: "buffer"`** rows (the
///   compaction reserve) from the window, and only while `isAutoCompactEnabled`. A capture from an older CLI carries no `kind` at all
///   (fixtures/claude README observation 25), in which case the sum is 0 and the reported threshold is the only source.
pub fn context_usage_snapshot(
    response: Option<&Value>,
    last_known_total_processed_tokens: Option<i64>,
) -> Option<ClaudeTokenUsageSnapshot> {
    let record = json::record(response)?;
    let used_tokens = finite_non_negative_integer(record.get("totalTokens")).filter(|used| *used > 0)?;
    let max_tokens =
        finite_positive_integer(record.get("rawMaxTokens")).or_else(|| finite_positive_integer(record.get("maxTokens")));
    let compacts_automatically = is_true(record, "isAutoCompactEnabled");
    let auto_compact_at_tokens = if compacts_automatically {
        finite_positive_integer(record.get("autoCompactThreshold"))
            .or_else(|| auto_compact_from_buffers(record.get("categories"), max_tokens))
    } else {
        None
    };
    Some(ClaudeTokenUsageSnapshot {
        base: ThreadTokenUsage {
            used_tokens,
            max_tokens,
            auto_compact_at_tokens,
            total_processed_tokens: last_known_total_processed_tokens.filter(|total| *total > used_tokens),
            compacts_automatically: Some(compacts_automatically),
            key_order: KeyOrder::of(&["usedTokens", "compactsAutomatically", "maxTokens", "autoCompactAtTokens", "totalProcessedTokens"]),
            ..Default::default()
        },
        last_used_tokens: Some(used_tokens),
    })
}

fn auto_compact_from_buffers(categories: Option<&Value>, max_tokens: Option<i64>) -> Option<i64> {
    let max_tokens = max_tokens?;
    let mut buffer: i64 = 0;
    for entry in categories?.as_array()?.iter().filter_map(Value::as_object) {
        if text(entry, "kind") != Some("buffer") {
            continue;
        }
        buffer = buffer.saturating_add(finite_non_negative_integer(entry.get("tokens")).unwrap_or(0));
    }
    (buffer > 0 && buffer < max_tokens).then(|| max_tokens - buffer)
}

/// The string `record[key]`, `None` when it is not one.
fn text<'v>(record: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    record.get(key)?.as_str()
}

/// The widest `contextWindow` of `result.modelUsage`'s models.
pub fn max_context_window_from_model_usage(model_usage: Option<&Value>) -> Option<i64> {
    let rows = json::record(model_usage)?.values().filter_map(Value::as_object);
    rows.filter_map(|row| finite_positive_integer(row.get("contextWindow"))).max()
}

/// What [`normalize_turn_token_usage`] reads.
#[derive(Clone, Copy, Debug)]
pub struct NormalizeTurnTokenUsageInput<'a> {
    pub usage: Option<&'a Value>,
    pub result_subtype: Option<&'a str>,
    pub has_subagents: bool,
    pub terminal_status: RuntimeTurnState,
}

/// `result.usage` → the turn rollup of §4.2. `complete` only when the turn really ended successfully AND both totals are present;
/// `partial` when every included count is valid but the turn total is not known; `unavailable` when the turn produced none.
pub fn normalize_turn_token_usage(input: NormalizeTurnTokenUsageInput<'_>) -> TurnTokenUsage {
    let NormalizeTurnTokenUsageInput { usage, result_subtype, has_subagents, terminal_status } = input;
    let unavailable = || TurnTokenUsage {
        origin: rt::Origin::ordered(&["usageStatus"]),
        ..TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, has_subagents)
    };
    let Some(usage) = json::record(usage) else {
        return unavailable();
    };

    let count = |key: &str| finite_non_negative_integer(usage.get(key));
    let uncached_input_tokens = count("input_tokens");
    let cached_input_tokens = count("cache_read_input_tokens");
    let cache_creation_tokens = count("cache_creation_input_tokens");
    let raw_output_tokens = count("output_tokens");
    let output_details = json::record(usage.get("output_tokens_details"));
    let thinking_tokens = finite_non_negative_integer(output_details.and_then(|details| details.get("thinking_tokens")));

    // A count left out adds 0; one that does not read makes the total unknown.
    let contribution = |key: &str, tokens: Option<i64>| {
        if usage.get(key).is_none_or(Value::is_null) { Some(0) } else { tokens }
    };
    let cached_contribution = contribution("cache_read_input_tokens", cached_input_tokens);
    let creation_contribution = contribution("cache_creation_input_tokens", cache_creation_tokens);
    let input_tokens = match (uncached_input_tokens, cached_contribution, creation_contribution) {
        (Some(uncached), Some(cached), Some(creation)) => Some(uncached.saturating_add(cached).saturating_add(creation)),
        _ => None,
    };

    let counts = [uncached_input_tokens, cached_input_tokens, cache_creation_tokens, raw_output_tokens];
    let has_known_usage = counts.iter().any(Option::is_some);
    let has_positive_usage = sum(counts) > 0;
    let succeeded = result_subtype == Some("success");
    if !has_known_usage || (!succeeded && !has_positive_usage) {
        return unavailable();
    }

    let complete =
        terminal_status == RuntimeTurnState::Completed && succeeded && input_tokens.is_some() && raw_output_tokens.is_some();
    let status = if complete { TurnTokenUsageStatus::Complete } else { TurnTokenUsageStatus::Partial };
    let mut turn = TurnTokenUsage::new(status, has_subagents);
    turn.origin =
        rt::Origin::ordered(&["usageScope", "cachedInputTokens", "cacheCreationTokens", "reasoningTokens", "hasSubagents", "usageStatus"]);
    turn.cached_input_tokens = cached_input_tokens;
    turn.cache_creation_tokens = cache_creation_tokens;
    turn.reasoning_tokens = raw_output_tokens.zip(thinking_tokens).map(|(output, thinking)| output.min(thinking));
    turn.input_tokens = input_tokens;
    turn.output_tokens = raw_output_tokens;
    turn
}

/// What [`compact_boundary_snapshot`] reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompactBoundarySnapshotInput<'a> {
    pub compact_metadata: Option<&'a Value>,
    pub context_window: Option<i64>,
    pub total_processed_tokens: Option<i64>,
}

/// `system/compact_boundary` → the post-compaction meter reading. `last_used_tokens` only when the boundary said `pre_tokens`.
pub fn compact_boundary_snapshot(input: CompactBoundarySnapshotInput<'_>) -> Option<ClaudeTokenUsageSnapshot> {
    let metadata = json::record(input.compact_metadata)?;
    let pre_tokens = finite_non_negative_integer(metadata.get("pre_tokens"));
    let mut snapshot = make_token_usage_snapshot(SnapshotInput {
        active_tokens: finite_non_negative_integer(metadata.get("post_tokens"))?,
        last_used_tokens: pre_tokens,
        context_window: input.context_window,
        total_processed_tokens: input.total_processed_tokens,
    })?;
    snapshot.last_used_tokens = pre_tokens;
    Some(snapshot)
}

/// SDK task usage (`{total_tokens, tool_uses, duration_ms}`, sometimes with input/output breakdowns) → the typed contract shape.
/// Unknown or malformed input yields `None` rather than a partial guess.
pub fn normalize_task_usage(usage: Option<&Value>) -> Option<RuntimeTaskUsage> {
    let record = json::record(usage)?;
    let count = |key: &str| non_negative_int(record.get(key));
    Some(RuntimeTaskUsage {
        total_tokens: count("total_tokens")?,
        input_tokens: count("input_tokens"),
        cached_input_tokens: count("cache_read_input_tokens"),
        output_tokens: count("output_tokens"),
        reasoning_output_tokens: None,
        tool_uses: count("tool_uses"),
        duration_ms: count("duration_ms"),
    })
}

// --- Subscription windows ---

/// The id of the 5-hour window.
pub const CLAUDE_SESSION_WINDOW_ID: &str = "session";
/// The id of the account-wide 7-day window.
pub const CLAUDE_WEEKLY_WINDOW_ID: &str = "weekly_all";

/// `weekly_scoped` rows differ only by their scope, so the id carries it.
fn scoped_window_id(display_name: &str) -> String {
    format!("weekly_scoped:{}", rt::re!(r"[^a-z0-9]+", "g").replace(&display_name.to_lowercase(), "_"))
}

fn clamp_percent(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    num::min(100.0, num::max(0.0, num::round(value * 10.0) / 10.0))
}

fn iso_from_epoch_seconds(value: Option<&Value>) -> Option<String> {
    let seconds = json::num(value?).filter(|value| value.is_finite() && *value > 0.0)?;
    Date::new(seconds * 1000.0).to_json()
}

fn iso_from_string(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str().filter(|text| !str16::trim(text).is_empty())?;
    Date::parse(text).to_json()
}

/// The keys of a window as TS's literals list them.
static WINDOW: LazyLock<rt::Origin> = LazyLock::new(|| rt::Origin::ordered(&["id", "kind", "label", "windowDurationMins"]));

fn session_window(used_percent: f64, resets_at: Option<String>) -> ProviderUsageWindow {
    ProviderUsageWindow {
        id: CLAUDE_SESSION_WINDOW_ID.to_owned(),
        kind: ProviderUsageWindowKind::Session,
        label: "Session".to_owned(),
        used_percent,
        resets_at,
        window_duration_mins: Some(SESSION_MINS),
        origin: WINDOW.clone(),
    }
}

fn weekly_window(used_percent: f64, resets_at: Option<String>) -> ProviderUsageWindow {
    ProviderUsageWindow {
        id: CLAUDE_WEEKLY_WINDOW_ID.to_owned(),
        kind: ProviderUsageWindowKind::Weekly,
        label: "Weekly".to_owned(),
        used_percent,
        resets_at,
        window_duration_mins: Some(WEEK_MINS),
        origin: WINDOW.clone(),
    }
}

fn scoped_window(display_name: &str, used_percent: f64, resets_at: Option<String>) -> ProviderUsageWindow {
    ProviderUsageWindow {
        id: scoped_window_id(display_name),
        kind: ProviderUsageWindowKind::Weekly,
        label: format!("Weekly · {display_name}"),
        used_percent,
        resets_at,
        window_duration_mins: Some(WEEK_MINS),
        origin: WINDOW.clone(),
    }
}

/// The scoped-bucket names the last probe saw, reused by the event mapper.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeScopedLimitNames {
    pub overage_included: Option<String>,
}

/// What [`usage_response_to_limits`] reads.
#[derive(Clone, Copy, Debug)]
pub struct UsageResponseToLimitsInput<'a> {
    pub response: Option<&'a Value>,
    pub checked_at: &'a str,
}

/// What [`usage_response_to_limits`] answers.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeUsageLimits {
    pub limits: ProviderUsageLimits,
    pub names: ClaudeScopedLimitNames,
}

/// `row.scope?.model?.display_name`, trimmed, when it is a string.
fn scope_display_name(row: &Value) -> Option<&str> {
    json::get_str(row, &["scope", "model", "display_name"]).map(str16::trim)
}

fn window_from_limits_row(row: &Value) -> Option<ProviderUsageWindow> {
    let kind = json::get_str(row, &["kind"])?;
    let used_percent = clamp_percent(json::get_num(row, &["percent"])?);
    let resets_at = iso_from_string(json::get(row, &["resets_at"]));
    match kind {
        "session" => Some(session_window(used_percent, resets_at)),
        "weekly_all" => Some(weekly_window(used_percent, resets_at)),
        // Two scoped rows would collapse onto one id without a discriminator, so an unnamed scope is skipped rather than merged
        // (§4.1 "stable id").
        "weekly_scoped" => {
            let display_name = scope_display_name(row).filter(|name| !name.is_empty())?;
            Some(scoped_window(display_name, used_percent, resets_at))
        }
        _ => None,
    }
}

/// The `usage_EXPERIMENTAL…` response → §4.1's `usageLimits`. The modern `rate_limits.limits[]` array is preferred; the legacy
/// `five_hour`/`seven_day`/`model_scoped` map is the fallback for a CLI that does not ship it. The dozen `null` codename windows beside
/// them are skipped rather than rendered. `Err`: a `null` in `limits[]`, on which TS throws.
pub fn usage_response_to_limits(input: UsageResponseToLimitsInput<'_>) -> Result<ClaudeUsageLimits> {
    let checked_at = input.checked_at.to_owned();
    let record = json::record(input.response);
    let available = record.is_some_and(|record| is_true(record, "rate_limits_available"));
    // An array holds none of the keys read below.
    let none = Map::new();
    let rate_limits = match record.and_then(|record| record.get("rate_limits")) {
        Some(Value::Object(rate_limits)) => Some(rate_limits),
        Some(Value::Array(_)) => Some(&none),
        _ => None,
    };

    let Some(rate_limits) = rate_limits.filter(|_| available) else {
        return Ok(ClaudeUsageLimits {
            limits: ProviderUsageLimits {
                checked_at,
                windows: Vec::new(),
                unavailable: Some(ProviderUsageUnavailable {
                    reason: ProviderUsageUnavailableReason::Unsupported,
                    message: Some("This Claude login has no subscription usage windows.".to_owned()),
                    origin: rt::Origin::new(),
                }),
                origin: rt::Origin::new(),
            },
            names: ClaudeScopedLimitNames::default(),
        });
    };

    let mut windows: Vec<ProviderUsageWindow> = Vec::new();
    let mut names = ClaudeScopedLimitNames::default();

    let rows = |key: &str| rate_limits.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let limits = rows("limits");
    if !limits.is_empty() {
        for row in limits {
            if row.is_null() {
                return Err(Error::type_error("Cannot read properties of null (reading 'kind')"));
            }
            let Some(window) = window_from_limits_row(row) else {
                continue;
            };
            windows.push(window);
            if json::get_str(row, &["kind"]) == Some("weekly_scoped") && names.overage_included.is_none() {
                names.overage_included = scope_display_name(row).map(str::to_owned);
            }
        }
    } else {
        type Window = fn(f64, Option<String>) -> ProviderUsageWindow;
        let legacy: [(&str, Window); 2] = [("five_hour", session_window), ("seven_day", weekly_window)];
        for (key, window) in legacy {
            let Some(entry) = json::record(rate_limits.get(key)) else {
                continue;
            };
            let Some(utilization) = entry.get("utilization").and_then(json::num) else {
                continue;
            };
            windows.push(window(clamp_percent(utilization), iso_from_string(entry.get("resets_at"))));
        }
        for row in rows("model_scoped").iter().filter_map(Value::as_object) {
            let Some(display_name) = text(row, "display_name").map(str16::trim) else {
                continue;
            };
            let Some(utilization) = row.get("utilization").and_then(json::num) else {
                continue;
            };
            windows.push(scoped_window(display_name, clamp_percent(utilization), iso_from_string(row.get("resets_at"))));
            names.overage_included.get_or_insert_with(|| display_name.to_owned());
        }
    }

    Ok(ClaudeUsageLimits { limits: ProviderUsageLimits { checked_at, windows, unavailable: None, origin: rt::Origin::new() }, names })
}

/// The session and weekly windows of a `rate_limit_info.unifiedWindows` block. CLI 2.1.280 sends it on every `rate_limit_event`, i.e.
/// every model response, with both windows as a 0–1 `utilization` and an epoch-seconds `resetsAt` (fixtures README observation 16):
/// the account's live usage, read off the API response itself, never from the rate-limited `/api/oauth/usage` endpoint. Only the two
/// account-wide windows are read; a key this does not know opens no row the probe could not reconcile.
fn unified_windows_to_update(info: &Map<String, Value>) -> Vec<ProviderUsageWindow> {
    let Some(unified) = json::record(info.get("unifiedWindows")) else {
        return Vec::new();
    };
    let window = |key: &str| {
        let entry = json::record(unified.get(key))?;
        let utilization = json::num(entry.get("utilization")?).filter(|utilization| utilization.is_finite())?;
        Some((clamp_percent(utilization * 100.0), iso_from_epoch_seconds(entry.get("resetsAt"))))
    };
    let session = window("five_hour").map(|(used_percent, resets_at)| session_window(used_percent, resets_at));
    let weekly = window("seven_day").map(|(used_percent, resets_at)| weekly_window(used_percent, resets_at));
    session.into_iter().chain(weekly).collect()
}

/// The streamed `rate_limit_event`. CLI 2.1.280 carries both account windows in `unifiedWindows`, which win; CLI 2.1.210 carried **no**
/// utilization at all, so for such a frame this returns `None` and the caller marks the cached snapshot stale instead. CLIs that send a
/// top-level 0–1 fraction still produce a sparse merge-by-id update.
pub fn rate_limit_event_to_update(info: Option<&Value>, names: &ClaudeScopedLimitNames) -> Option<ProviderUsageLimitsUpdate> {
    let record = json::record(info)?;
    let unified = unified_windows_to_update(record);
    if !unified.is_empty() {
        return Some(ProviderUsageLimitsUpdate { windows: unified });
    }
    let limit_type = text(record, "rateLimitType")?;
    let used_percent = clamp_percent(json::num(record.get("utilization")?)? * 100.0);
    let resets_at = iso_from_epoch_seconds(record.get("resetsAt"));
    let window = match (limit_type, &names.overage_included) {
        ("five_hour", _) => session_window(used_percent, resets_at),
        ("seven_day", _) => weekly_window(used_percent, resets_at),
        ("seven_day_overage_included", Some(name)) => scoped_window(name, used_percent, resets_at),
        // Guessing a name for a bucket no probe has drawn would open a row the next probe cannot reconcile.
        _ => return None,
    };
    Some(ProviderUsageLimitsUpdate { windows: vec![window] })
}

fn usage_limit_window_label(limit_type: &str) -> Option<&'static str> {
    Some(match limit_type {
        "five_hour" => "5-hour",
        "seven_day" => "7-day",
        "seven_day_opus" => "7-day Opus",
        "seven_day_sonnet" => "7-day Sonnet",
        "seven_day_overage_included" => "7-day model",
        "overage" => "overage",
        _ => return None,
    })
}

/// Beyond this the reset time is not credible, so the row ships without a wait.
const USAGE_LIMIT_MAX_WAIT_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// What [`describe_usage_limit`] reads.
#[derive(Clone, Copy, Debug)]
pub struct DescribeUsageLimitInput<'a> {
    pub info: Option<&'a Value>,
    pub now_ms: i64,
    pub names: &'a ClaudeScopedLimitNames,
}

/// A rejected window parks the turn inside the SDK: no further messages arrive and no result lands, so without this row the thread just
/// spins (§4.5 "Traps"). The wait is stated as a duration rather than a wall-clock time because this renders on the host and is read on
/// clients in other timezones.
pub fn describe_usage_limit(input: DescribeUsageLimitInput<'_>) -> String {
    let record = json::record(input.info);
    let limit_type = record.and_then(|record| text(record, "rateLimitType"));
    let label = match (limit_type, &input.names.overage_included) {
        (Some("seven_day_overage_included"), Some(name)) => Some(format!("7-day {name}")),
        (limit_type, _) => limit_type.and_then(usage_limit_window_label).map(str::to_owned),
    };
    let resets_at = record.and_then(|record| json::num(record.get("resetsAt")?)).filter(|resets_at| resets_at.is_finite());
    let wait = resets_at
        .map(|resets_at| resets_at * 1000.0 - input.now_ms as f64)
        .filter(|wait_ms| *wait_ms > 0.0 && *wait_ms <= USAGE_LIMIT_MAX_WAIT_MS)
        .map(format_usage_limit_wait);
    let label = label.map_or_else(String::new, |label| format!("{label} "));
    let wait = wait.map_or_else(String::new, |wait| format!(" in {wait}"));
    format!("Claude usage limit reached. This turn is paused until the {label}limit resets{wait}.")
}

fn format_usage_limit_wait(wait_ms: f64) -> String {
    let total_minutes = (wait_ms / 60_000.0).ceil() as i64;
    let (hours, minutes) = (total_minutes / 60, total_minutes % 60);
    match (hours, minutes) {
        (0, _) => format!("{total_minutes}m"),
        (_, 0) => format!("{hours}h"),
        _ => format!("{hours}h {minutes}m"),
    }
}

/// The ISO time a `rate_limit_info` window resets (`resetsAt` is epoch SECONDS on the wire), for the structured `resetsAt` a
/// usage-limit warning or error carries (workflows §5.4). `None` when the frame names none.
pub fn rate_limit_resets_at_iso(info: Option<&Value>) -> Option<String> {
    iso_from_epoch_seconds(json::record(info)?.get("resetsAt"))
}

/// True when a `rate_limit_info` says the window is currently blocking.
pub fn is_rate_limit_blocking(info: Option<&Value>) -> bool {
    let Some(record) = json::record(info) else {
        return false;
    };
    let overage_allowed = allows(record, "overageStatus") || is_true(record, "isUsingOverage") || is_true(record, "overageInUse");
    text(record, "status") == Some("rejected") && !overage_allowed
}

fn allows(record: &Map<String, Value>, key: &str) -> bool {
    matches!(text(record, key), Some("allowed" | "allowed_warning"))
}

fn is_true(record: &Map<String, Value>, key: &str) -> bool {
    record.get(key) == Some(&Value::Bool(true))
}

/// True when the window reports headroom again, clearing a previous block.
pub fn is_rate_limit_clearing(info: Option<&Value>) -> bool {
    let Some(record) = json::record(info) else {
        return false;
    };
    allows(record, "status") || is_true(record, "isUsingOverage") || allows(record, "overageStatus")
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod usage_test;
