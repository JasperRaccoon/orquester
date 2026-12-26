//! Port of apps/daemon/src/agent-host/server/extra-routes.ts
//!
//! Agent host: the host-local routes the shared `agent_host_routes` table does not carry (spec §5.1 attachments, §6.4 derived summary
//! fields). They are host↔daemon internals no client ever sees: take the paths from [`agent_host_extra_routes`], never write them by hand.
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentChatSessionSummaryFields, IdleCompactionCandidate, McpAppOperation, ProviderUsageWindow, ThreadUsageLimitNotice,
    TurnTokenUsage,
};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};

/// TS's `agentHostExtraRoutes`.
pub mod agent_host_extra_routes {
    use super::McpAppOperation;
    use rt::uri::encode_uri_component;

    fn thread(thread_id: &str) -> String {
        format!("/threads/{}", encode_uri_component(thread_id))
    }
    /// `POST` the file bytes as `application/octet-stream` with `name` and optional `type` in the query string, the same shape
    /// `POST /api/sessions/:id/upload` uses (uploads are raw binary streams, never base64 JSON). The host claims the file into the
    /// thread's attachment namespace and answers the `AttachmentRef` together with its absolute `path` (§7.4).
    pub fn put_attachment(thread_id: &str) -> String {
        format!("{}/attachments", thread(thread_id))
    }
    /// Resolve an attachment id to its absolute host path.
    pub fn attachment(thread_id: &str, attachment_id: &str) -> String {
        format!("{}/attachments/{}", thread(thread_id), encode_uri_component(attachment_id))
    }
    /// `POST {itemId, …}`: one request of the MCP App a completed tool row carries (spec 2026-10-14 §3, [`McpAppOperation`]), run through
    /// the thread's live provider session. The daemon forwards the client's `agent_chat_routes::mcp_app` here with the row's id in the body.
    pub fn mcp_app(thread_id: &str, operation: McpAppOperation) -> String {
        format!("{}/mcp-apps/{}", thread(thread_id), operation.as_str())
    }
    /// The seven derived `SessionSummary` fields of §6.4 (goals §4.7 added `goal`). `background_liveness` is in-memory in the host, so the
    /// daemon cannot compute it from the log.
    pub fn summary(thread_id: &str) -> String {
        format!("{}/summary", thread(thread_id))
    }
}

rt::string_enum! {
    /// [`AgentHostPendingRequest::kind`].
    pub enum AgentHostPendingRequestKind { Approval = "approval", Question = "question" }
}

/// One open request, as `GET …/summary` reports it. The daemon publishes `agentChat.pending {id, requestId, kind, title, open}` from this
/// (§6.4); the booleans on [`AgentChatSessionSummaryFields`] say *that* something is pending, not *which*, and a coarse bus event needs the
/// id and a label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostPendingRequest {
    pub request_id: String,
    pub kind: AgentHostPendingRequestKind,
    /// A short label for the notification. Never the full tool payload.
    pub title: String,
}

/// `GET …/summary`. The seven §6.4 fields the daemon hangs on `SessionSummary`, plus the open requests behind two of those booleans.
/// The daemon reads the answer field-wise off its JSON (`agent-chat/summary.ts`): a host of another version may answer it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostThreadSummary {
    #[serde(flatten)]
    pub fields: AgentChatSessionSummaryFields,
    /// The latest turn's usage. On the wire as `latestTurn.tokenUsage`, which the shared `latestTurn` does not declare and no reader keeps:
    /// written, never read.
    #[serde(skip)]
    pub latest_turn_token_usage: Option<TurnTokenUsage>,
    #[serde(default)]
    pub pending_requests: Vec<AgentHostPendingRequest>,
    /// The account usage this thread's provider reported last, live, off its own API responses (Claude's
    /// `rate_limit_event.unifiedWindows`), under the account the thread ran as when it was reported. The daemon feeds it to its usage service
    /// for that account, so usage moves with every model response instead of waiting on the rate-limited usage endpoint. Absent from a host
    /// older than the field, and until the thread's provider reports one.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub usage_limits: Option<Option<AgentHostThreadUsageLimits>>,
    /// The thread's CURRENT usage limit (`usage_limit_notice_of` over its newest rows): the account ran out of quota and nothing has happened
    /// since (no user message, no progress, no newer turn). Null when the thread is not limited. The daemon's usage-limit recovery reads it on
    /// every poll. Absent from a host older than the field (the daemon then does nothing).
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub usage_limit: Option<Option<ThreadUsageLimitNotice>>,
    /// The prompt cache the thread's latest completed turn left (`idle_compaction_candidate_of` over its newest rows, so a host restart reads
    /// the same from the log): which turn, how much context, and when the cache expires. Null when there is none to compact before. The
    /// daemon's idle compaction reads it on every poll. Absent from a host older than the field (nothing is scheduled then).
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub idle_compaction: Option<Option<IdleCompactionCandidate>>,
}

/// By hand for the key order of the TS host's object literal, where `pendingRequests` sits among the shared fields.
impl Serialize for AgentHostThreadSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct LatestTurn<'a, T> {
            #[serde(flatten)]
            turn: &'a T,
            #[serde(skip_serializing_if = "Option::is_none")]
            token_usage: Option<&'a TurnTokenUsage>,
        }
        fn put<M: SerializeMap>(map: &mut M, key: &str, value: &Option<impl Serialize>) -> Result<(), M::Error> {
            value.iter().try_for_each(|value| map.serialize_entry(key, value))
        }
        let fields = &self.fields;
        let latest_turn = fields.latest_turn.as_ref().map(|latest| {
            let token_usage = self.latest_turn_token_usage.as_ref();
            latest.as_ref().map(|turn| LatestTurn { turn, token_usage })
        });
        let mut map = serializer.serialize_map(None)?;
        put(&mut map, "hasPendingApprovals", &fields.has_pending_approvals)?;
        put(&mut map, "hasPendingUserInput", &fields.has_pending_user_input)?;
        map.serialize_entry("pendingRequests", &self.pending_requests)?;
        put(&mut map, "hasActionableProposedPlan", &fields.has_actionable_proposed_plan)?;
        put(&mut map, "backgroundLiveness", &fields.background_liveness)?;
        put(&mut map, "latestTurn", &latest_turn)?;
        put(&mut map, "chatSessionStatus", &fields.chat_session_status)?;
        put(&mut map, "goal", &fields.goal)?;
        put(&mut map, "delegateView", &fields.delegate_view)?;
        put(&mut map, "usageLimits", &self.usage_limits)?;
        put(&mut map, "usageLimit", &self.usage_limit)?;
        put(&mut map, "idleCompaction", &self.idle_compaction)?;
        map.end()
    }
}

/// One thread's latest live account usage (see [`AgentHostThreadSummary::usage_limits`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostThreadUsageLimits {
    /// When the host received the reading (ISO).
    pub observed_at: String,
    /// The home and account the thread ran under when the reading arrived.
    pub home: AccountHomeKind,
    pub account_id: String,
    /// Merged by window id across the thread's readings.
    pub windows: Vec<ProviderUsageWindow>,
}

/// Response of `GET …/attachments/:id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPathResponse {
    /// Absolute host path. The daemon streams it with its own download route.
    pub path: String,
}

#[cfg(test)]
#[path = "extra_routes_test.rs"]
mod extra_routes_test;
