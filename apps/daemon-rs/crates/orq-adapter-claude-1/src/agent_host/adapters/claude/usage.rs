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
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderUsageLimits, ProviderUsageLimitsUpdate, RuntimeTaskUsage, RuntimeTurnState, ThreadTokenUsage, TurnTokenUsage,
};
use rt::json::Value;
use std::ops::{Deref, DerefMut};

const SESSION_MINS: i64 = 5 * 60;
const WEEK_MINS: i64 = 7 * 24 * 60;

// --- Token usage ---

/// The tokens one `usage` block accounts for: its `total_tokens`, else input (cache reads and writes included) plus output. `None`
/// when that is 0.
pub fn claude_total_processed_tokens(value: Option<&Value>) -> Option<i64> {
    todo!()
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

/// A live `usage` block (assistant snapshot, `message_delta`, `result`).
pub fn normalize_active_token_usage(
    value: Option<&Value>,
    context_window: Option<i64>,
    total_processed_tokens: Option<i64>,
) -> Option<ClaudeTokenUsageSnapshot> {
    todo!()
}

/// The prompt-cache lifetime one request wrote, in ms, from its `usage.cache_creation` split (the stream's `message_delta` carries it
/// on its last `iterations` entry only): 1h when any 1h tokens were written, else 5m when any 5m tokens were, else `None`: a request
/// served whole from the cache wrote no entry, so its lifetime is unknown (idle compaction then leaves the thread alone). *T3:
/// `claudePromptCacheTtlMs`.*
// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts
pub fn claude_prompt_cache_ttl_ms(value: Option<&Value>) -> Option<i64> {
    todo!()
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
    todo!()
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
    todo!()
}

/// The widest `contextWindow` of `result.modelUsage`'s models.
pub fn max_context_window_from_model_usage(model_usage: Option<&Value>) -> Option<i64> {
    todo!()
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
    todo!()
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
    todo!()
}

/// SDK task usage (`{total_tokens, tool_uses, duration_ms}`, sometimes with input/output breakdowns) → the typed contract shape.
/// Unknown or malformed input yields `None` rather than a partial guess.
pub fn normalize_task_usage(usage: Option<&Value>) -> Option<RuntimeTaskUsage> {
    todo!()
}

// --- Subscription windows ---

/// The id of the 5-hour window.
pub const CLAUDE_SESSION_WINDOW_ID: &str = "session";
/// The id of the account-wide 7-day window.
pub const CLAUDE_WEEKLY_WINDOW_ID: &str = "weekly_all";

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

/// The `usage_EXPERIMENTAL…` response → §4.1's `usageLimits`. The modern `rate_limits.limits[]` array is preferred; the legacy
/// `five_hour`/`seven_day`/`model_scoped` map is the fallback for a CLI that does not ship it. The dozen `null` codename windows beside
/// them are skipped rather than rendered.
pub fn usage_response_to_limits(input: UsageResponseToLimitsInput<'_>) -> ClaudeUsageLimits {
    todo!()
}

/// The streamed `rate_limit_event`. CLI 2.1.280 carries both account windows in `unifiedWindows`, which win; CLI 2.1.210 carried **no**
/// utilization at all, so for such a frame this returns `None` and the caller marks the cached snapshot stale instead. CLIs that send a
/// top-level 0–1 fraction still produce a sparse merge-by-id update.
pub fn rate_limit_event_to_update(info: Option<&Value>, names: &ClaudeScopedLimitNames) -> Option<ProviderUsageLimitsUpdate> {
    todo!()
}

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
    todo!()
}

/// The ISO time a `rate_limit_info` window resets (`resetsAt` is epoch SECONDS on the wire), for the structured `resetsAt` a
/// usage-limit warning or error carries (workflows §5.4). `None` when the frame names none.
pub fn rate_limit_resets_at_iso(info: Option<&Value>) -> Option<String> {
    todo!()
}

/// True when a `rate_limit_info` says the window is currently blocking.
pub fn is_rate_limit_blocking(info: Option<&Value>) -> bool {
    todo!()
}

/// True when the window reports headroom again, clearing a previous block.
pub fn is_rate_limit_clearing(info: Option<&Value>) -> bool {
    todo!()
}
