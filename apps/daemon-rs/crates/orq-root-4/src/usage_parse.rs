//! Port of apps/daemon/src/usage-parse.ts
use orq_api_5::api_pkg::{AgentUsage, ScopedUsageWindow, UsageWindow};
use rt::Result;
use serde_json::Value;

/// The plan fields of a Claude credential file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeCreds {
    pub subscription_type: Option<String>,
    pub rate_limit_tier: Option<String>,
}

/// "Max 20x", "Pro", …
pub fn claude_plan_label(creds: &ClaudeCreds) -> Option<String> {
    todo!()
}

/// A window whose reset time has passed no longer describes current usage (the quota re-filled); serving it would keep e.g. a
/// pre-reset 100% alive. Windows without a parseable resetsAt are assumed current.
pub fn current_window(w: Option<&UsageWindow>, now: i64) -> Option<UsageWindow> {
    todo!()
}

/// The rolling 5h window has no schedule: once its reset passes the quota is whole again and nothing runs until the next message,
/// which the endpoint itself reports as 0% with no reset. So an expired one reads that, not absent.
pub fn current_session_window(w: Option<&UsageWindow>, now: i64) -> Option<UsageWindow> {
    todo!()
}

/// Still-current scoped windows, or `None` when none survive (so a stale reading never keeps e.g. a pre-reset Fable 100% alive past
/// its window).
pub fn current_scoped_windows(windows: Option<&[ScopedUsageWindow]>, now: i64) -> Option<Vec<ScopedUsageWindow>> {
    todo!()
}

/// Claude's account windows have fixed lengths: the session is 5 hours, the weekly ones 7 days.
pub const CLAUDE_SESSION_WINDOW_MINUTES: f64 = 5.0 * 60.0;
pub const CLAUDE_WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;

/// The answer of Claude's OAuth usage endpoint.
pub fn parse_claude_usage(body: &Value, creds: &ClaudeCreds, now: i64) -> AgentUsage {
    todo!()
}

/// The `rate_limits` of a Codex rollout `token_count` event. Fails with a `RangeError` when a reset time is no valid date.
pub fn parse_codex_usage(rate_limits: &Value, now: i64) -> Result<AgentUsage> {
    todo!()
}

/// The answer of the ChatGPT backend's usage endpoint. Fails with a `RangeError` when a reset time is no valid date.
pub fn parse_codex_wham_usage(json: &Value, now: i64) -> Result<AgentUsage> {
    todo!()
}

/// Grok Build subscription usage from `GET {cli-chat-proxy}/billing?format=credits` (the endpoint behind the grok CLI's own /usage
/// command). Paid SuperGrok tiers expose exactly ONE window, a shared credit pool over `currentPeriod` (weekly today), so it lands
/// in the `weekly` slot and `session` stays null. Proto3 gotcha: an omitted `creditUsagePercent` on a live period means 0%, not
/// "unknown": never render it as unavailable.
pub fn parse_grok_billing(json: &Value, now: i64) -> AgentUsage {
    todo!()
}

/// Scan rollout JSONL lines from the end for the last token_count event's rate_limits.
pub fn find_last_codex_token_count(lines: &[&str]) -> Option<Value> {
    todo!()
}
