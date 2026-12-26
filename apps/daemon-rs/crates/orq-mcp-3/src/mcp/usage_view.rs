//! Port of apps/daemon/src/mcp/usage-view.ts
use orq_api_5::api_pkg::{AgentAccount, ChatThreadUsageResponse, UsageAggregate, UsageResponse, UsageTokensResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSnapshotPayload;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One quota window. `resets_in` is the top-bar countdown without its "Resets in" prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindowView {
    pub id: String,
    pub label: String,
    pub percent_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_in: Option<String>,
}

/// One account's windows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountView {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub stale: bool,
    pub windows: Vec<UsageWindowView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_reauth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// One agent's quota. `windows` only when it has neither accounts nor a system row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAgentView {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub stale: bool,
    pub accounts: Vec<UsageAccountView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<UsageAccountView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate: Option<UsageAggregate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<UsageWindowView>>,
}

/// [`usage_view`]'s `{agents}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageView {
    pub agents: Vec<UsageAgentView>,
}

/// [`usage_view`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageViewOptions {
    /// `Some(false)` (chat callers) leaves every account's email out.
    pub with_email: Option<bool>,
}

/// An agent's name as the usage widget shows it; `None` for one it has no name for.
fn agent_name(id: &str) -> Option<&'static str> {
    match id {
        "claude" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "grok" => Some("Grok Build"),
        "opencode" => Some("OpenCode"),
        _ => None,
    }
}

/// The quota windows as the usage widget shows them. `now` in epoch ms.
pub fn usage_view(res: &UsageResponse, accounts: &[AgentAccount], now: i64, opts: UsageViewOptions) -> UsageView {
    todo!()
}

// Cost by day or ISO week (get_usage `cost`, the usage widget's Cost tab) and one session's usage (`session`)

/// The cost view's own budget, counted as `ok()` counts and 10 000 under its cap: an oversized table is shed here, whole buckets
/// oldest first, so it never reaches `ok()`'s last-resort cut. The head (at most 90 bucket totals, a few KB) is never shed.
const MAX_COST_VIEW_BYTES: i64 = 50_000;

rt::string_enum! {
    /// [`CostViewOptions::bucket`]: a UTC day or an ISO week.
    pub enum CostBucket { Day = "day", Week = "week" }
}

/// [`cost_view`]'s options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CostViewOptions {
    pub days: i64,
    pub bucket: CostBucket,
    /// Epoch ms.
    pub now: i64,
}

/// An agent counted from Orquester's own chats; `usage: None` when that source could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CostChats {
    pub agent: String,
    pub usage: Option<ChatThreadUsageResponse>,
}

/// API-equivalent cost per agent and model, bucketed by UTC day or ISO week (UTC), over the last `days` UTC days; for weeks, from
/// the Monday of the first one (`since`: the first day counted). Unpriced models count as $0 in the totals and keep `costUsd: null`
/// on their rows. Over [`MAX_COST_VIEW_BYTES`] the rows lose whole buckets, oldest first (`truncated`, `rowsDropped`); the totals
/// still count every row.
pub fn cost_view(res: &UsageTokensResponse, opts: CostViewOptions, chats: &[CostChats]) -> Map<String, Value> {
    todo!()
}

/// [`session_usage_view`]'s options.
#[derive(Clone, Copy, Default)]
pub struct SessionUsageViewOptions<'a> {
    /// A model slug as the provider catalogue resolves it (`opus` → the `claude-…` id it runs). Default: the slug itself.
    pub resolve_model: Option<&'a dyn Fn(&str) -> String>,
}

/// One chat session's token usage and cost (get_usage `session`): the per-turn `token_usage` of the turns its snapshot holds, summed
/// (`turnsCounted`; `partial` when older turns lie outside the snapshot's window). Reads its `head`, `turns`, `history` and `items`.
///
/// Cost per turn:
/// - **Claude**: always the API-equivalent ESTIMATE from the turn's own tokens and the Cost tab's price table. The turn's
///   `total_cost_usd` is the CLI result's, which is CUMULATIVE per CLI process (fixture 11: 0.0348 then 0.0455 in one process, 0.0109
///   after a resume): summing it overstates, so it is never used. Claude Code writes the conversation's prompt cache with the 1-hour
///   TTL (every result frame of fixtures 11, 12, 17, 19), so cache writes are priced at that rate. The model is the turn's (else the
///   head's) slug through `resolve_model`.
/// - **Other agents** (OpenCode, Grok report a per-turn cost): the provider's `total_cost_usd` where reported, else the estimate
///   (Codex reports tokens only).
///
/// `costSource`: `reported`, `estimated` or `mixed`. A turn neither reported nor priceable counts in `unpricedTurns` and adds $0;
/// with no priced turn `costUsd` is null. `mainAgentOnly: true` always: turn usage is the main agent's, so `turnsWithSubagents` and
/// `compactions` (settled conversation compactions in the snapshot) say where the totals and the estimate are a floor.
pub fn session_usage_view(snapshot: &ThreadSnapshotPayload, opts: SessionUsageViewOptions<'_>) -> Map<String, Value> {
    todo!()
}
