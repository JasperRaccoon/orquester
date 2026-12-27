//! Port of apps/daemon/src/agent-host/adapters/grok/usage.ts
//!
//! Grok adapter: token usage and cost (spec §4.2 `TurnTokenUsage`, `thread.token-usage.updated`).
//!
//! CLI 1.0.34 emits usage in four independent places (fixtures observation 14), against the spec's claim that it reports none:
//! - **every streamed chunk** carries `_meta.totalTokens`, the running context size;
//! - the **`session/prompt` result** carries a complete per-turn block including `costUsdTicks`;
//! - `_x.ai/session_notification` `turn_completed` repeats the same `usage` object; and
//! - `response_completed` reports per-model-call usage in snake_case;
//!
//! and the context window is `initialize._meta.modelState.availableModels[]._meta.totalContextTokens`. So `reportsContextWindow` is
//! **true** for Grok. ACP 0.11.3 also defines `Usage` / `UsageUpdate`; this CLI does not use them, preferring `_meta`.
use super::acp::generated::xai::XaiUsage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{TurnTokenUsage, TurnTokenUsageStatus};
use rt::json::record;
use serde_json::Value;

/// `costUsdTicks` is USD × 1e9: `121_754_000` ticks = $0.121754.
const COST_USD_TICKS_PER_DOLLAR: f64 = 1_000_000_000.0;

fn cost_usd_from_ticks(ticks: Option<i64>) -> Option<f64> {
    ticks.filter(|ticks| *ticks >= 0).map(|ticks| ticks as f64 / COST_USD_TICKS_PER_DOLLAR)
}

/// A number ≥ 0, as the integer every count is.
fn count(value: Option<&Value>) -> Option<i64> {
    value?.as_f64().filter(|n| *n >= 0.0).map(|n| n as i64)
}

/// The camelCase `usage` block from `session/prompt._meta` or `turn_completed`.
pub fn parse_xai_usage(value: Option<&Value>) -> Option<XaiUsage> {
    let block = record(value)?;
    let input_tokens = count(block.get("inputTokens"));
    let output_tokens = count(block.get("outputTokens"));
    if input_tokens.is_none() && output_tokens.is_none() {
        return None;
    }
    let (input_tokens, output_tokens) = (input_tokens.unwrap_or(0), output_tokens.unwrap_or(0));
    Some(XaiUsage {
        input_tokens,
        output_tokens,
        total_tokens: count(block.get("totalTokens")).unwrap_or(input_tokens.saturating_add(output_tokens)),
        cached_read_tokens: count(block.get("cachedReadTokens")),
        cache_creation_tokens: count(block.get("cacheCreationTokens")),
        reasoning_tokens: count(block.get("reasoningTokens")),
        model_calls: count(block.get("modelCalls")),
        api_duration_ms: count(block.get("apiDurationMs")),
        cost_usd_ticks: count(block.get("costUsdTicks")),
        num_turns: count(block.get("numTurns")),
        model_usage: None,
    })
}

/// `usage` → the §4.2 `TurnTokenUsage`: `complete` when there is one, `unavailable` when the turn produced none, which is what a
/// locally handled slash command (`/compact`, `/context`) reports.
///
/// Grok has no subagent usage rollup on this surface, so `has_subagents` is `false` (TS's default) unless the caller knows better
/// from the background-task roster.
pub fn turn_token_usage(usage: Option<&XaiUsage>, has_subagents: bool) -> TurnTokenUsage {
    let Some(usage) = usage else {
        return TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, has_subagents);
    };
    // TS's `partial` is for a total that is no finite number; an `XaiUsage` always has both.
    let mut turn = TurnTokenUsage::complete(usage.input_tokens, usage.output_tokens, has_subagents);
    turn.origin = rt::Origin::ordered(&["usageScope", "usageStatus", "inputTokens", "outputTokens", "hasSubagents"]);
    turn.base.cached_input_tokens = usage.cached_read_tokens;
    turn.base.cache_creation_tokens = usage.cache_creation_tokens;
    turn.base.reasoning_tokens = usage.reasoning_tokens;
    turn
}

/// The snake_case `response_completed.usage`, which reports ONE model call rather than the turn. Normalised to the same shape so
/// the two sources can be compared, but it is never used as the turn's total.
pub fn parse_response_completed_usage(value: Option<&Value>) -> Option<XaiUsage> {
    let block = record(value)?;
    let input_tokens = count(block.get("input_tokens"));
    let output_tokens = count(block.get("output_tokens"));
    if input_tokens.is_none() && output_tokens.is_none() {
        return None;
    }
    let (input_tokens, output_tokens) = (input_tokens.unwrap_or(0), output_tokens.unwrap_or(0));
    Some(XaiUsage {
        input_tokens,
        output_tokens,
        total_tokens: input_tokens.saturating_add(output_tokens),
        cached_read_tokens: count(block.get("cache_read_input_tokens")),
        cache_creation_tokens: count(block.get("cache_creation_input_tokens")),
        reasoning_tokens: count(block.get("reasoning_tokens")),
        ..Default::default()
    })
}

/// The `session/prompt` result's `_meta`, the **richest** of the four sources: the only one carrying both the usage block and the
/// resulting context size, so it beats the `prompt_complete` notification that races it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptResultUsage {
    /// Context size AFTER the turn. Absent when the provider reported 0.
    pub context_tokens: Option<i64>,
    pub usage: Option<XaiUsage>,
    pub model_id: Option<String>,
    pub cost_usd: Option<f64>,
}

/// Read a `session/prompt` result's `_meta`; an empty answer for anything that is no object.
pub fn parse_prompt_result_usage(meta: Option<&Value>) -> PromptResultUsage {
    let Some(block) = record(meta) else {
        return PromptResultUsage::default();
    };
    let usage = parse_xai_usage(block.get("usage"));
    PromptResultUsage {
        // 0 means "no measurement" (a locally handled slash command), not "the context is empty": reporting it would blank the
        // meter after `/compact`.
        context_tokens: count(block.get("totalTokens")).filter(|total| *total != 0),
        model_id: block.get("modelId").and_then(Value::as_str).map(str::to_owned),
        cost_usd: cost_usd_from_ticks(usage.as_ref().and_then(|usage| usage.cost_usd_ticks)),
        usage,
    }
}
