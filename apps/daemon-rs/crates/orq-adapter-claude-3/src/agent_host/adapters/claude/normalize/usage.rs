//! `normalize.ts` 4054–4139 and 4607–4721: rate limits and the context meter.
use super::ClaudeNormalizer;
use super::events::{EventExtra, sdk_raw};
use super::outcome::ClaudeFailure;
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{
    ClaudeTokenUsageSnapshot, DescribeUsageLimitInput, context_usage_snapshot, describe_usage_limit, is_rate_limit_blocking,
    is_rate_limit_clearing, normalize_active_token_usage, rate_limit_event_to_update, rate_limit_resets_at_iso, to_thread_token_usage,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountRateLimitsUpdatedPayload, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeFailureReason, ThreadTokenUsageUpdatedPayload,
};
use rt::json::{self, Value};

impl ClaudeNormalizer {
    /// `rate_limit_event`. With no parent turn open the limit is still THIS account's: the rejected windows are kept between turns (handed to the
    /// next turn that opens) and the warning goes out with no turn id, so a workflow's failover sees it (workflows §5.4).
    pub(super) fn handle_rate_limit_event(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        let Some(info) = message.get("rate_limit_info").filter(|info| !info.is_null()) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let names = self.scoped_limit_names();
        if let Some(limits) = rate_limit_event_to_update(Some(info), &names) {
            let raw = RuntimeEventRaw {
                message_type: Some(message.type_().to_owned()),
                ..sdk_raw("claude/rate_limit_event", message.as_value().clone())
            };
            let body = RuntimeEventBody::AccountRateLimitsUpdated(AccountRateLimitsUpdatedPayload { limits });
            events.push(RuntimeEvent::new(self.active_base(Some(raw)), body));
        } else if let Some(on_usage_limits_stale) = &self.options.on_usage_limits_stale {
            // On CLI 2.1.210 the frame carries no percentage at all, so it can only say "the cached windows are out of date" (fixtures README
            // observation 16).
            on_usage_limits_stale();
        }

        let limit_type = json::get_str(info, &["rateLimitType"]).unwrap_or("unknown");
        let turn = self.turn_state();
        let state = turn.as_ref().map_or(&self.between_turns_rate_limits, |turn| &turn.rate_limits);
        let resets_at = rate_limit_resets_at_iso(Some(info));
        if is_rate_limit_blocking(Some(info)) {
            // A parked window re-fires while the remaining wait shrinks, and a turn can park on more than one window, so the announcement is
            // tracked as a per-turn (else per-gap-between-turns) set of limit identities rather than one slot.
            let reset = info.get("resetsAt").filter(|resets_at| !resets_at.is_null());
            let key = format!("{limit_type}:{}", reset.map_or_else(|| "unknown".to_owned(), json::string));
            let announce = {
                let mut state = state.borrow_mut();
                state.rejected_types.insert(limit_type.to_owned());
                match &resets_at {
                    Some(resets_at) => state.rejected_resets.insert(limit_type.to_owned(), resets_at.clone()),
                    None => state.rejected_resets.shift_remove(limit_type),
                };
                state.announced_keys.insert(key)
            };
            if announce {
                let now_ms = self.clock.now().ms().unwrap_or(0);
                let text = describe_usage_limit(DescribeUsageLimitInput { info: Some(info), now_ms, names: &names });
                let failure = ClaudeFailure { reason: RuntimeFailureReason::UsageLimit, resets_at };
                events.push(self.warning(&text, Some(info.clone()), Some(failure)));
            }
        } else if is_rate_limit_clearing(Some(info)) {
            let mut state = state.borrow_mut();
            state.rejected_types.shift_remove(limit_type);
            state.rejected_resets.shift_remove(limit_type);
        }
        events
    }

    /// Fold an authoritative `Query.getContextUsage({detail:"summary"})` response into the meter (§7.6).
    ///
    /// `turn_id` is the turn the request was made FOR, captured at call time: the control request is async, and attributing its answer to the
    /// active turn would stamp a reading taken at the end of one turn onto the next one if the user had already sent it.
    pub fn apply_context_usage(&self, response: &Value, turn_id: Option<&str>) -> Vec<RuntimeEvent> {
        let snapshot = context_usage_snapshot(Some(response), self.last_known_total_processed_tokens.get());
        if snapshot.as_ref().is_some_and(|snapshot| snapshot.max_tokens.is_some()) {
            self.context_window_is_authoritative.set(true);
        }
        self.emit_thread_token_usage(snapshot, "claude/control/get_context_usage", response, turn_id.map(str::to_owned))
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
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let snapshot = self.with_prompt_cache(snapshot);
        let same = self.last_known_token_usage.borrow().as_ref().is_some_and(|previous| {
            previous.used_tokens == snapshot.used_tokens
                && previous.max_tokens == snapshot.max_tokens
                && previous.total_processed_tokens == snapshot.total_processed_tokens
                && previous.compacts_automatically == snapshot.compacts_automatically
                && previous.auto_compact_at_tokens == snapshot.auto_compact_at_tokens
                && previous.prompt_cache_expires_at == snapshot.prompt_cache_expires_at
        });
        if same {
            return Vec::new();
        }
        if snapshot.max_tokens.is_some() {
            self.last_known_context_window.set(snapshot.max_tokens);
        }
        if snapshot.total_processed_tokens.is_some() {
            self.last_known_total_processed_tokens.set(snapshot.total_processed_tokens);
        }
        let usage = to_thread_token_usage(&snapshot);
        *self.last_known_token_usage.borrow_mut() = Some(snapshot);
        let base = self.base(EventExtra { turn_id, raw: Some(sdk_raw(method, payload.clone())), ..Default::default() });
        vec![RuntimeEvent::new(base, RuntimeEventBody::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload { usage }))]
    }

    /// The reading with the latest request's prompt-cache lifetime and expiry, or without either.
    fn with_prompt_cache(&self, mut snapshot: ClaudeTokenUsageSnapshot) -> ClaudeTokenUsageSnapshot {
        let request = self.prompt_cache_request.borrow();
        let lifetime = request.as_ref().and_then(|request| Some((request.requested_at_ms, request.ttl_ms?)));
        // TS takes both out and puts them behind the rest.
        (snapshot.prompt_cache_ttl_ms, snapshot.prompt_cache_expires_at) = (None, None);
        snapshot.note_keys();
        snapshot.prompt_cache_ttl_ms = lifetime.map(|(_, ttl_ms)| ttl_ms);
        snapshot.prompt_cache_expires_at = lifetime.map(|(requested_at_ms, ttl_ms)| rt::date::iso(requested_at_ms + ttl_ms));
        snapshot
    }

    /// The reading a turn ends on. `result.usage` is deliberately NOT a fallback: it is the main-loop-only, per-turn rollup, far larger than the
    /// context on a long turn. After a compaction with no reading since, there is none.
    pub(super) fn turn_usage_snapshot(&self) -> Option<ClaudeTokenUsageSnapshot> {
        let max_tokens = self.last_known_context_window.get();
        let total_processed = self.last_known_total_processed_tokens.get();
        if let Some(turn) = self.turn_state() {
            let from_assistant =
                normalize_active_token_usage(turn.latest_assistant_usage.borrow().as_ref(), max_tokens, total_processed);
            if from_assistant.is_some() {
                return from_assistant;
            }
            if turn.compacted_since_latest_assistant_usage.get() {
                // A compaction reset the window; the pre-compaction result totals would report a context that no longer exists.
                return None;
            }
        }
        let mut last_good = self.last_known_token_usage()?;
        last_good.note_keys();
        if max_tokens.is_some() {
            last_good.max_tokens = max_tokens;
        }
        if total_processed.is_some_and(|total| total > last_good.used_tokens) {
            last_good.total_processed_tokens = total_processed;
        }
        Some(last_good)
    }
}
