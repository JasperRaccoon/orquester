//! `normalize.ts` 4054–4139 and 4607–4721: rate limits and the context meter.
use super::ClaudeNormalizer;
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::ClaudeTokenUsageSnapshot;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::json::Value;

impl ClaudeNormalizer {
    /// `rate_limit_event`. With no parent turn open the limit is still THIS account's: the rejected windows are kept between turns (handed to the
    /// next turn that opens) and the warning goes out with no turn id, so a workflow's failover sees it (workflows §5.4).
    pub(super) fn handle_rate_limit_event(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// Fold an authoritative `Query.getContextUsage({detail:"summary"})` response into the meter (§7.6).
    ///
    /// `turn_id` is the turn the request was made FOR, captured at call time: the control request is async, and attributing its answer to the
    /// active turn would stamp a reading taken at the end of one turn onto the next one if the user had already sent it.
    pub fn apply_context_usage(&self, response: &Value, turn_id: Option<&str>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `thread.token-usage.updated` when the reading changed. `turn_id` is explicit: the callers but [`Self::apply_context_usage`] pass the turn
    /// in flight (TS's absent `options`).
    pub(super) fn emit_thread_token_usage(
        &self,
        snapshot: Option<ClaudeTokenUsageSnapshot>,
        method: &str,
        payload: &Value,
        turn_id: Option<String>,
    ) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// The reading with the latest request's prompt-cache lifetime and expiry, or without either.
    fn with_prompt_cache(&self, snapshot: ClaudeTokenUsageSnapshot) -> ClaudeTokenUsageSnapshot {
        todo!()
    }

    /// The reading a turn ends on. `result.usage` is deliberately NOT a fallback: it is the main-loop-only, per-turn rollup, far larger than the
    /// context on a long turn. After a compaction with no reading since, there is none.
    pub(super) fn turn_usage_snapshot(&self) -> Option<ClaudeTokenUsageSnapshot> {
        todo!()
    }
}
