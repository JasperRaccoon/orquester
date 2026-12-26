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
use orq_api_agent_chat_13::api_pkg::agent_chat::TurnTokenUsage;
use serde_json::Value;

/// The camelCase `usage` block from `session/prompt._meta` or `turn_completed`.
pub fn parse_xai_usage(value: Option<&Value>) -> Option<XaiUsage> {
    todo!()
}

/// `usage` → the §4.2 `TurnTokenUsage`: `complete` when there is one, `unavailable` when the turn produced none, which is what a
/// locally handled slash command (`/compact`, `/context`) reports.
///
/// Grok has no subagent usage rollup on this surface, so `has_subagents` is `false` (TS's default) unless the caller knows better
/// from the background-task roster.
pub fn turn_token_usage(usage: Option<&XaiUsage>, has_subagents: bool) -> TurnTokenUsage {
    todo!()
}

/// The snake_case `response_completed.usage`, which reports ONE model call rather than the turn. Normalised to the same shape so
/// the two sources can be compared, but it is never used as the turn's total.
pub fn parse_response_completed_usage(value: Option<&Value>) -> Option<XaiUsage> {
    todo!()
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
    todo!()
}
