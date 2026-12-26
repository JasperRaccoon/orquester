//! Port of packages/api/src/agent-chat/wire.ts
//!
//! Agent chat: HTTP routes, command bodies, stream frames and bus events (spec §6).
//!
//! Every chat route lives under `/api/sessions/:id/` and is proxied by the daemon to the agent host. They inherit bearer auth on
//! HTTP, no auth on the unix socket, the SPA-fallback exclusion and the service-worker bypass, all unchanged. The chat stream
//! does **not** get the `?token=` carve-out that `/ws` and `/api/fs/download` have: nothing here is fetched by a bare browser
//! navigation (§6).
//!
//! In Rust: `agentChatRoutes` is the module [`agent_chat_routes`]; a body's `commandId` is a plain first field of each command
//! struct; `x?: true` is a `bool` written only when true. These structs are for building bodies and reading answers: a route
//! that validates a client's body reads the raw JSON, as TS does.
//!
//! TS only casts the answers, frames, bus events and summary fields (another version's host or daemon may have written them), so
//! reading one never fails on a missing or odd field: that field alone reads as absent, empty or 0, a list loses only its bad
//! entries, and an unknown spelling reads as the value its enum names. Only what tells the shapes apart (`kind`, `outcome`) and a
//! payload that is the whole answer (a snapshot, an item, a provider) must read.

use super::delegation::{DelegateView, InterruptCause};
use indexmap::IndexMap;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::AgentGoalStatus;
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{ApprovalDecision, TurnTokenUsage};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{
    AccountHomeKind, AgentAdapterId, AttachmentRef, ComposerContextRecord, InteractionMode, ModelSelection, ProviderSnapshot, RuntimeMode, Skill,
    SlashCommand,
};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    CausedBy, Checkpoint, LatestTurnSummary, ThreadItem, ThreadMessageRole, ThreadSessionStatus, ThreadSnapshotPayload, TurnState,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::DomainEvent;
use orq_api_agent_chat_8::api_pkg::agent_chat::mcp_app::McpAppCallToolResult;
use rt::json;
use rt::serde_ext::{lenient, lenient_vec};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::rc::Rc;

// --- Reading what TS only casts ---

/// A tolerated count: anything but a whole number is `None`.
pub(super) fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(json::int(&Value::deserialize(d)?))
}

/// A tolerated count: anything but a whole number is 0.
pub(super) fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}

/// A tolerated `x?: T | null`: `null` is `Some(None)`, a wrong shape is absent.
pub(super) fn lenient_nullable<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Ok(json::from_value(Value::deserialize(d)?).ok())
}

/// A tolerated `x?: T[]`: entries of the wrong shape are dropped, anything that is no array is absent.
pub(super) fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    let value = Value::deserialize(d)?;
    if value.is_array() { lenient_vec(value).map(Some).map_err(serde::de::Error::custom) } else { Ok(None) }
}

/// A code this build does not know reads as `COMMAND_REJECTED`: a refusal, and none of the codes a reader acts on.
fn lenient_error_code<'de, D: Deserializer<'de>>(d: D) -> Result<AgentChatErrorCode, D::Error> {
    Ok(json::from_value(Value::deserialize(d)?).unwrap_or(AgentChatErrorCode::CommandRejected))
}

/// [`lenient_error_code`] of a `code` that may be absent: a present one is never read as absent.
fn lenient_error_code_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<AgentChatErrorCode>, D::Error> {
    lenient_error_code(d).map(Some)
}

fn unknown_error_code() -> AgentChatErrorCode {
    AgentChatErrorCode::CommandRejected
}

// --- Route path builders (§6.1–§6.3) ---

/// Where signed agent pages are served (spec 2026-10-14 §2.2).
pub const AGENT_VISUAL_ROUTE_PREFIX: &str = "/api/agent-visuals";

/// The answer of `POST …/visuals/:attachmentId/url`. `path` is [`agent_chat_routes::visual`] with its `?exp=&sig=` query,
/// relative to the daemon's origin: the client prefixes its own endpoint (web) or its desktop page scheme.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentVisualUrlResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub path: String,
    /// The daemon's clock, epoch milliseconds.
    #[serde(default, deserialize_with = "lenient_int")]
    pub expires_at: i64,
}

rt::string_enum! {
    /// A request an MCP App makes of its host that reaches the daemon (spec 2026-10-14 §3). Each is
    /// `POST agent_chat_routes::mcp_app(id, item_id, op)`.
    ///
    /// Refusals are the §6.2 envelope: 404 `ITEM_NOT_FOUND` (no such row, or not an app), 400 `INVALID_COMMAND` (a malformed
    /// body), 409 `COMMAND_REJECTED` (the session is not running, the provider cannot, the tool is hidden from apps, the request
    /// failed): its message is what the app is told.
    pub enum McpAppOperation {
        /// [`McpAppToolInfoRequest`] → [`McpAppToolInfoResponse`].
        ToolInfo = "tool-info",
        /// [`McpAppCallToolRequest`] → [`McpAppCallToolResponse`].
        CallTool = "call-tool",
        /// [`McpAppReadResourceRequest`] → [`McpAppReadResourceResponse`].
        ReadResource = "read-resource",
        /// [`McpAppModelContextRequest`] → `{}`.
        ModelContext = "model-context",
    }
}

/// Every [`McpAppOperation`].
pub const MCP_APP_OPERATIONS: &[McpAppOperation] = McpAppOperation::ALL;

/// `tool-info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolInfoRequest {
    pub name: String,
}

/// The answer to `tool-info`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolInfoResponse {
    /// The tool exists on the app's server and its `_meta.ui.visibility` lets an app call it.
    #[serde(default, deserialize_with = "lenient")]
    pub callable: bool,
    /// The server marks it read-only (`annotations.readOnlyHint`): no consent is asked.
    #[serde(default, deserialize_with = "lenient")]
    pub read_only: bool,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The server's MCP `Tool` definition, which the app receives as `toolInfo`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub tool: Option<Value>,
    /// The provider takes `ui/update-model-context` into the agent's next turn (an additive context channel: Codex's
    /// `additionalContext`). False: the host does not offer the capability.
    #[serde(default, deserialize_with = "lenient")]
    pub model_context: bool,
}

/// `call-tool`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallToolRequest {
    pub name: String,
    pub arguments: Map<String, Value>,
}

/// The answer to `call-tool`.
pub type McpAppCallToolResponse = McpAppCallToolResult;

/// `read-resource`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppReadResourceRequest {
    pub uri: String,
}

/// The answer to `read-resource`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppReadResourceResponse {
    #[serde(default, deserialize_with = "lenient_vec")]
    pub contents: Vec<Value>,
}

/// `model-context`: text blocks and/or structured content; neither (or blank text) clears the app's context.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppModelContextRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Map<String, Value>>,
}

/// `agentChatRoutes`: every §6.2 command path and every §6.3 read path, built in one place.
///
/// Ids are URI-encoded, so a route pattern built from `":id"` must be decoded (`rt::uri::decode_uri_component`).
pub mod agent_chat_routes {
    use super::super::usage_limit::UsageLimitAction;
    use super::{AGENT_VISUAL_ROUTE_PREFIX, McpAppOperation};
    use rt::uri::encode_uri_component as enc;

    fn session_base(session_id: &str) -> String {
        format!("/api/sessions/{}", enc(session_id))
    }

    macro_rules! session_routes {
        ($($(#[$meta:meta])* $name:ident = $path:literal;)+) => {
            $($(#[$meta])* pub fn $name(session_id: &str) -> String {
                format!(concat!("{}/", $path), session_base(session_id))
            })+
        };
    }

    session_routes! {
        // §6.2 commands (POST, JSON, all carry `commandId`)
        /// The `turn` command.
        turn = "turn";
        /// The `interrupt` command.
        interrupt = "interrupt";
        /// The `approval` command.
        approval = "approval";
        /// The `answer` command.
        answer = "answer";
        /// The `dismiss` command.
        dismiss = "dismiss";
        /// The `revert` command.
        revert = "revert";
        /// The `compact` command.
        compact = "compact";
        /// The `mode` command.
        mode = "mode";
        /// Move a running tool call (or every foreground one) to the background: the GUI's Ctrl+B. Only a provider whose
        /// capabilities carry `supportsBackgroundTasks` accepts it (Claude).
        background = "background";
        /// Stop ONE live background task (a workflow run, a subagent, a background shell) by its roster id, leaving the turn and
        /// every other task running. Only a provider whose capabilities carry `supportsTaskStop` accepts it (Claude). The
        /// session-scoped `/interrupt` stays the way to stop the whole fleet.
        task_stop = "task/stop";
        /// The `session/stop` command.
        session_stop = "session/stop";
        /// Switch the managed account an existing thread runs under (§3.4). Deliberately **not** a §6.2 command: every command
        /// is forwarded to the host verbatim, and only the daemon can recompose the launch environment, resolve the new home
        /// and prepare it, so the daemon owns the route and calls the host itself.
        account = "account";
        /// Switch the Agent Profile an existing thread runs with ([`super::ProfileCommandBody`]). Daemon-owned exactly like
        /// [`account`], for the same reason.
        profile = "profile";
        /// The chat's scheduled prompts (`scheduled_prompts`), daemon-owned like [`usage_limit`], both transports. `POST`
        /// schedules one; each answers `ScheduledPromptsResponse`.
        scheduled_prompts = "scheduled-prompts";
        /// The thread's pending `request_secret` cards (`GET`, `SecretRequestListResponse`), daemon-owned: the daemon holds the
        /// requests, in memory, and never forwards them to the host.
        secret_requests = "secret-requests";
        /// The chat's pending Orquester approval cards (`GET`, `ToolApprovalListResponse`), daemon-owned like
        /// [`secret_requests`], both transports, never proxied.
        tool_approvals = "tool-approvals";
        /// The chat's grants for its Tools chip: `GET` → `ThreadAgentToolsResponse`. Daemon-owned.
        agent_tools = "agent-tools";
        /// SOCKET-ONLY (never on the remote transport): `POST` [`super::ReplySubscriptionRequest`] →
        /// [`super::ReplySubscriptionResponse`] on the TARGET chat: persist a reply subscription, then send the message as the
        /// target's next turn (queued while it works or waits for its user; §8.3).
        reply_subscriptions = "reply-subscriptions";
        // §6.3 reads
        /// The thread's snapshot, or its events after `?after=`.
        thread = "thread";
        /// `GET ?replyChars=` → `ThreadHeadResponse` (`thread_head`): the thread's head without the retained window a whole
        /// snapshot carries. Against a host that predates its own `/head` route the daemon derives the same answer from the
        /// host's snapshot, so every daemon answers it.
        thread_head = "head";
        /// The §6.3 stream.
        events = "events";
        /// `POST` [`super::AgentRowsRequest`] → [`super::AgentRowsResponse`]: load the rows a `?agentRows=on-demand` snapshot
        /// left out for some agents. The rows never come back on this response: the host writes ONE [`super::AgentRowsFrame`]
        /// into the stream the body names, in order with its live events. 404 `STREAM_NOT_FOUND` when that stream is gone (ask
        /// again on the next one); a host that predates the route answers its generic route-miss 404 `THREAD_NOT_FOUND`.
        agent_rows = "agent-rows";
        /// A page of turns OLDER than what the client holds, folded from the log by the host: `?before=<cursor>&turns=<n>`. No
        /// cursor means "the turns just below the retained window" (the snapshot's `history.beforeCursor`).
        history = "history";
        /// The thread's own user prompts, newest first, read from the index (`?before=&limit=`,
        /// [`super::ThreadPromptsResponse`]). A host without a usable index answers 200 `indexed:false`; a host that predates
        /// the route answers its generic 404 `THREAD_NOT_FOUND`.
        prompts = "prompts";
        /// `GET` → [`super::ThreadCatalogResponse`]: an Agent Profile chat's own command and skill catalog for the composer. A
        /// Global chat answers `source: "none"`. Daemon-owned (it asks the host and falls back to the profile), both transports.
        catalog = "catalog";
        // Thread lineage (spec 2026-10-14 §6). Daemon-owned, like `account`: none is a proxied §6.2 command.
        /// `POST` `ForkSessionRequest` → `ForkSessionResponse`: a new chat tab in the same project, whose conversation is this
        /// one's up to a message.
        fork = "fork";
        /// `POST` `MergeBackRequest` → `MergeBackResponse`, on the CHILD: send its result to the parent, queued while the parent
        /// is busy.
        merge_back = "merge-back";
        /// `GET` → `SessionLineageResponse`: parent, children and pending merges.
        lineage = "lineage";
    }

    /// Usage-limit recovery of a limited chat (`usage_limit`), daemon-owned like [`account`], never proxied to the host, both
    /// transports. `POST`:
    /// - `auto-resume` (`UsageLimitAutoResumeRequest`): arm or cancel the automatic resume;
    /// - `resume` (`UsageLimitResumeRequest`): send the continue message now;
    /// - `switch` (`UsageLimitSwitchRequest`): move to another account of the family and continue;
    /// - `dismiss-failover` (no body): clear the "switched account" notice.
    ///
    /// Each answers `UsageLimitActionResponse`; refusals are the §6.2 envelope (409 `COMMAND_REJECTED` when the chat is not
    /// limited or the action cannot apply).
    pub fn usage_limit(session_id: &str, action: UsageLimitAction) -> String {
        format!("{}/usage-limit/{action}", session_base(session_id))
    }

    /// `DELETE`: cancel it (`ScheduledPromptCancelResponse`, the prompt whole for "Edit").
    pub fn scheduled_prompt(session_id: &str, prompt_id: &str) -> String {
        format!("{}/scheduled-prompts/{}", session_base(session_id), enc(prompt_id))
    }

    /// `POST`: send it now, whatever its time; also the retry of a failed one.
    pub fn scheduled_prompt_send(session_id: &str, prompt_id: &str) -> String {
        format!("{}/scheduled-prompts/{}/send", session_base(session_id), enc(prompt_id))
    }

    /// Answer one secret request (`POST`, `SecretRequestAnswerRequest`): the value goes in the body, never the URL, and the
    /// response never echoes it.
    pub fn secret_request(session_id: &str, request_id: &str) -> String {
        format!("{}/secret-requests/{}", session_base(session_id), enc(request_id))
    }

    /// One card: `GET` → `ToolApprovalDetailResponse` (its whole preview); `POST` `ToolApprovalAnswer` →
    /// `ToolApprovalAnswerResponse` (409 `APPROVAL_NOT_PENDING`, 400 for a grant outside its `grantOptions`). The ONLY way to
    /// answer a card.
    pub fn tool_approval(session_id: &str, approval_id: &str) -> String {
        format!("{}/tool-approvals/{}", session_base(session_id), enc(approval_id))
    }

    /// SOCKET-ONLY: `POST` [`super::ReplyWaitRequest`] → [`super::ReplyWaitResponse`]: attach the requester's waiter to one
    /// subscription until its reply, the timeout or the target needing its user (then the subscription becomes `notify`).
    pub fn reply_subscription_wait(session_id: &str, subscription_id: &str) -> String {
        format!("{}/reply-subscriptions/{}/wait", session_base(session_id), enc(subscription_id))
    }

    /// SOCKET-ONLY: `POST` (no body) → [`super::ReplySubscriptionReleaseResponse`]: the requester's waiting tool call was
    /// cancelled (an in-process `DaemonApi.request` cannot abort its inject), so the attached waiter is released and the reply
    /// comes as a message instead (§8.3). With an agent principal, only the requester may release (403 `PERMISSION_DENIED`).
    pub fn reply_subscription_release(session_id: &str, subscription_id: &str) -> String {
        format!("{}/reply-subscriptions/{}/release", session_base(session_id), enc(subscription_id))
    }

    /// One turn's diff.
    pub fn turn_diff(session_id: &str, turn_count: i64) -> String {
        format!("{}/turns/{turn_count}/diff", session_base(session_id))
    }

    /// One item, unslimmed.
    pub fn item(session_id: &str, item_id: &str) -> String {
        format!("{}/items/{}", session_base(session_id), enc(item_id))
    }

    /// The streamed output of the tool call an item belongs to, joined by the host ([`super::ThreadItemOutputResponse`]). With
    /// `?offset=&maxBytes=` ([`super::ThreadItemOutputWindowQuery`]) it answers one UTF-8 window of that join instead
    /// ([`super::ThreadItemOutputWindowResponse`]), unless the host predates windows, which ignores the query and answers the
    /// whole join. A 404 of its own is `ITEM_NOT_FOUND`; a host that predates the route answers its generic 404
    /// `THREAD_NOT_FOUND`.
    pub fn item_output(session_id: &str, item_id: &str) -> String {
        format!("{}/items/{}/output", session_base(session_id), enc(item_id))
    }

    /// §6.3 attachment read-back. NOT `/api/fs/download`: that route is confined to `fsRoot`, and a thread's attachments live
    /// under the appdir's `daemon/agent/threads/<id>/attachments`. Carries the same `?token=` carve-out a native `<a download>`
    /// needs.
    pub fn attachment(session_id: &str, attachment_id: &str) -> String {
        format!("{}/attachments/{}", session_base(session_id), enc(attachment_id))
    }

    /// `POST`: mint a short-lived signed URL for an agent's published page ([`super::AgentVisualUrlResponse`]). Bearer-authed
    /// like every chat route; the page itself is fetched by an iframe, which cannot send that header, so it is served from
    /// [`visual`].
    pub fn visual_url(session_id: &str, attachment_id: &str) -> String {
        format!("{}/visuals/{}/url", session_base(session_id), enc(attachment_id))
    }

    /// `GET ?exp=&sig=`: the page, authorised by its signature alone (an HMAC the daemon holds, bound to session + attachment +
    /// expiry), served with the sandbox CSP (`HTML_RENDER_CONTENT_SECURITY_POLICY`). Outside `/api/sessions/` so production
    /// Caddy can carve its framing out by prefix (`deploy/Caddyfile`).
    pub fn visual(session_id: &str, attachment_id: &str) -> String {
        format!("{AGENT_VISUAL_ROUTE_PREFIX}/{}/{}", enc(session_id), enc(attachment_id))
    }

    /// `POST`: one request of the MCP App a tool call produced, named by the call's completed row (`item_id`, the activity id).
    /// The host resolves the app from the stored row and runs the request through the thread's live provider session, against the
    /// app's own MCP server only.
    pub fn mcp_app(session_id: &str, item_id: &str, operation: McpAppOperation) -> String {
        format!("{}/mcp-apps/{}/{operation}", session_base(session_id), enc(item_id))
    }

    // §6.3 host-level reads (not per session)

    /// `GET`: [`super::AgentProvidersResponse`].
    pub const PROVIDERS: &str = "/api/agent/providers";

    /// `POST`: re-probe one provider.
    pub fn provider_refresh(adapter_id: &str) -> String {
        format!("/api/agent/providers/{}/refresh", enc(adapter_id))
    }

    /// `POST`: restart the agent host now.
    pub const HOST_STOP: &str = "/api/agent-host/stop";

    /// `GET`: [`super::AgentHostStatusResponse`], the host and its pending drain-restart.
    pub const HOST_STATUS: &str = "/api/agent-host/status";

    /// Full-text search over every indexed thread on the host: `?q=&limit=&projectPath=`.
    pub const SEARCH: &str = "/api/agent/search";

    /// One prompt's whole text ([`super::ThreadPromptTextResponse`]), for a page entry cut at
    /// [`super::THREAD_PROMPT_TEXT_MAX_CHARS`]. 404 `PROMPT_NOT_FOUND` when the thread has no such user prompt.
    pub fn prompt_text(session_id: &str, message_id: &str) -> String {
        format!("{}/prompts/{}", session_base(session_id), enc(message_id))
    }

    /// `POST` `MergeBackActionRequest` → `MergeBackActionResponse`: deliver now, or discard, one pending merge, from the fork
    /// that sent it or the parent it is addressed to.
    pub fn merge_back_item(session_id: &str, merge_id: &str) -> String {
        format!("{}/merge-back/{}", session_base(session_id), enc(merge_id))
    }
}

// --- Indexed history and search (design 2026-09-23 "thread index and lazy boot") ---

/// Query string of `GET …/history`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHistoryQuery {
    /// Opaque, from a previous page or the snapshot's `history.beforeCursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Turns per page, clamped to `[1, THREAD_HISTORY_MAX_TURNS]`.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub turns: Option<i64>,
    /// With no usable `before`: the client's window came from a bounded snapshot cut at this cursor
    /// (`ThreadHistoryBounds::window_cut`) and has evicted rows since, so the page ends at the window's boundary as the host
    /// holds it now or at the cut, whichever is higher, never below a row that snapshot left out. Ignored with a `before`, and
    /// by a host that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_cut: Option<String>,
}

pub const THREAD_HISTORY_DEFAULT_TURNS: i64 = 20;
pub const THREAD_HISTORY_MAX_TURNS: i64 = 100;

/// One turn of a history page, as the index knows it. Oldest first in a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHistoryTurn {
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    /// 1-based, by ORDER of started turns: the same count `/revert` uses.
    #[serde(default, deserialize_with = "lenient_int")]
    pub ordinal: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub user_message_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub requested_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub completed_at: Option<String>,
    /// False when a compaction happened after this turn: rewinding to it would cross the compaction boundary, which the
    /// provider cannot honour (§5.5). The client withholds "rewind to here" on it, as it does inside the window.
    #[serde(default, deserialize_with = "lenient")]
    pub rewindable: bool,
}

/// [`ThreadHistoryPage::page`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHistoryPageBounds {
    /// Cursor of the next older page, or `None` when this page reached turn 1.
    #[serde(default, deserialize_with = "lenient")]
    pub before_cursor: Option<String>,
    /// The id of the row at the page's upper boundary, the first row of the log the page does NOT hold: the window's first row
    /// for a page asked without a cursor (or a later row: such a page never ends below the cut a bounded snapshot may have
    /// named), the previous page's first row otherwise (a message's first chunk when the boundary moved back to keep a message
    /// whole). The client places every window row written before it in the history section, so the timeline stays in log order
    /// when the page shares no row with the window. `Some(None)` when that line is not a row; absent from a host that predates
    /// the field.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub end_item_id: Option<Option<String>>,
}

/// `GET …/history`. `items`/`checkpoints` are the fold of exactly the events those turns span, slimmed like a snapshot (§5.6). A
/// client merges them ABOVE what it holds and drops any item whose id it already has: the newest page and the retained window
/// can overlap by a few rows, because retention evicts rows, not turns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHistoryPage {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub turns: Vec<ThreadHistoryTurn>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub items: Vec<ThreadItem>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub checkpoints: Vec<Checkpoint>,
    #[serde(default, deserialize_with = "lenient")]
    pub page: ThreadHistoryPageBounds,
    /// The thread's sequence the page was computed against.
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
}

/// Query string of `GET /api/agent/search`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearchQuery {
    pub q: String,
    /// Clamped to `[1, THREAD_SEARCH_MAX_RESULTS]`.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    /// Restrict to one project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
}

pub const THREAD_SEARCH_MAX_RESULTS: i64 = 50;
/// UTF-16 units.
pub const THREAD_SEARCH_MAX_QUERY_CHARS: usize = 200;

rt::string_enum! {
    /// [`ThreadSearchHit::kind`].
    /// A spelling this build does not know reads as `Activity`.
    #[derive(Default)]
    pub enum ThreadSearchHitKind {
        Message = "message",
        #[default]
        Activity = "activity",
    }
}

/// One row a search matched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearchHit {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub project_path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    /// The turn the row belongs to; `None` for a turnless row.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub ordinal: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: ThreadSearchHitKind,
    /// Message id or activity id.
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub role: Option<ThreadMessageRole>,
    #[serde(default, deserialize_with = "lenient")]
    pub activity_kind: Option<String>,
    /// A short excerpt with the match highlighted by `«` and `»`.
    #[serde(default, deserialize_with = "lenient")]
    pub snippet: String,
    #[serde(default, deserialize_with = "lenient")]
    pub at: String,
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
}

/// `GET /api/agent/search`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearchResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub query: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub hits: Vec<ThreadSearchHit>,
    /// More hits existed than `limit`.
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
    /// False when the host has no usable index; `hits` is then empty.
    #[serde(default, deserialize_with = "lenient")]
    pub indexed: bool,
}

// --- The thread's prompts (the right rail's History) ---

/// Query string of `GET …/prompts`. A page holds AT MOST `limit` prompts: the host walks a bounded number of rows per request,
/// so a stretch of rows that are no prompts (a subagent fleet's task notifications) can end a page short, even empty, with a
/// `before` cursor. Only `before: null` means the thread's first prompt was reached.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPromptsQuery {
    /// Opaque, from a previous page's `before`. Absent: the newest prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Prompts per page at most, clamped to `[1, THREAD_PROMPTS_MAX_LIMIT]`.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

pub const THREAD_PROMPTS_DEFAULT_LIMIT: i64 = 100;
pub const THREAD_PROMPTS_MAX_LIMIT: i64 = 500;
/// A page entry's `text` is cut here (UTF-16 units); `truncated` says so.
pub const THREAD_PROMPT_TEXT_MAX_CHARS: usize = 4_000;

/// One prompt the user sent in the thread: a `user` message of the PARENT conversation that `recallable_prompt_text` accepts
/// (never a subagent's, never a provider-internal row, never the verbatim `/compact` or an Implement), its text already
/// normalised by that rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPromptEntry {
    #[serde(default, deserialize_with = "lenient")]
    pub message_id: String,
    /// The turn the message belongs to (a steer: the turn it steered); `None` when no turn claimed it.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    /// The 1-based ordinal (by ORDER of started turns, the count `/revert` uses) of the turn this prompt STARTED; `None` for a
    /// steer (a message-mode answer sent while a turn runs is one) or a prompt no started turn claims yet.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub turn_ordinal: Option<i64>,
    /// For a prompt that started a turn: false when a compaction happened after that turn (the history page's `rewindable`
    /// rule). `None` when it started none.
    #[serde(default, deserialize_with = "lenient")]
    pub rewindable: Option<bool>,
    /// The normalised text, cut at [`THREAD_PROMPT_TEXT_MAX_CHARS`].
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    /// `text` was cut; `GET …/prompts/:messageId` reads it whole.
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    /// The log sequence of the message's line.
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
}

rt::string_enum! {
    /// [`ThreadCatalogResponse::source`].
    /// A spelling this build does not know reads as `Profile`: like it, never the provider's Global catalog.
    #[derive(Default)]
    pub enum ThreadCatalogSource {
        /// The chat's live provider session reported what it loaded.
        Session = "session",
        /// No live report yet: the profile's own enabled skills and commands for the agent.
        #[default]
        Profile = "profile",
        /// A Global chat (no `profileId`): use the provider's catalog. Never for a profile chat: a profile catalog that cannot
        /// be read (gone, a failure) answers `Profile` with empty lists.
        None = "none",
    }
}

/// `GET …/catalog` ([`agent_chat_routes::catalog`]): the composer's `/` and `$` catalog for ONE chat. An Agent Profile chat must
/// never offer the agent's Global commands and skills.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCatalogResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub source: ThreadCatalogSource,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub slash_commands: Vec<SlashCommand>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub skills: Vec<Skill>,
}

/// `GET …/prompts`: newest first.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPromptsResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub prompts: Vec<ThreadPromptEntry>,
    /// Cursor of the next OLDER page; `None` when this page reached the thread's first prompt.
    #[serde(default, deserialize_with = "lenient")]
    pub before: Option<String>,
    /// False when the host cannot list this thread's prompts from its index: `prompts` is then empty and the client falls back
    /// to what it holds.
    #[serde(default, deserialize_with = "lenient")]
    pub indexed: bool,
    /// With `indexed: false`: the index exists but has not caught up with this thread yet (a rebuild or the boot catch-up is
    /// still reading its log), so the answer WILL change: ask again shortly. Absent (or false) with `indexed: false` when the
    /// host has no usable index, or this thread's rows are behind and nothing will read them before the host restarts; and
    /// absent from a host that predates the field. A failed read of a usable index is neither: it answers 503
    /// `INDEX_UNAVAILABLE`, which is retryable.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub catching_up: Option<bool>,
}

/// `GET …/prompts/:messageId`: one prompt's whole normalised text.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPromptTextResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub message_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    /// True only when even the host's copy is cut (the index keeps at most 128 K chars of a message).
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
}

rt::string_enum! {
    /// A §6.2 command: the `name` accepted by `Transporter.agentChat.command(sessionId, name, body)`.
    pub enum AgentChatCommandName {
        Turn = "turn",
        Interrupt = "interrupt",
        Approval = "approval",
        Answer = "answer",
        Dismiss = "dismiss",
        Revert = "revert",
        Compact = "compact",
        Mode = "mode",
        Background = "background",
        TaskStop = "task/stop",
        SessionStop = "session/stop",
    }
}

/// The eleven §6.2 command names, in table order.
pub const AGENT_CHAT_COMMAND_NAMES: &[AgentChatCommandName] = AgentChatCommandName::ALL;

/// Resolve a command name to its route.
pub fn agent_chat_command_path(session_id: &str, name: AgentChatCommandName) -> String {
    match name {
        AgentChatCommandName::Turn => agent_chat_routes::turn(session_id),
        AgentChatCommandName::Interrupt => agent_chat_routes::interrupt(session_id),
        AgentChatCommandName::Approval => agent_chat_routes::approval(session_id),
        AgentChatCommandName::Answer => agent_chat_routes::answer(session_id),
        AgentChatCommandName::Dismiss => agent_chat_routes::dismiss(session_id),
        AgentChatCommandName::Revert => agent_chat_routes::revert(session_id),
        AgentChatCommandName::Compact => agent_chat_routes::compact(session_id),
        AgentChatCommandName::Mode => agent_chat_routes::mode(session_id),
        AgentChatCommandName::Background => agent_chat_routes::background(session_id),
        AgentChatCommandName::TaskStop => agent_chat_routes::task_stop(session_id),
        AgentChatCommandName::SessionStop => agent_chat_routes::session_stop(session_id),
    }
}

// --- §6.1 lifecycle additions ---

/// [`CreateAgentChatSessionFields::resume`]: a conversation from `GET /api/agents/conversations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgentChatResume {
    pub home: AccountHomeKind,
    pub conversation_id: String,
}

rt::string_enum! {
    /// [`CreateAgentChatLineage::relation`]. Any other spelling (`fork` included) is kept, for the daemon's own refusal.
    pub enum CreateAgentChatRelation { Delegate = "delegate", Opened = "opened", ..Other }
}

/// [`CreateAgentChatSessionFields::lineage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgentChatLineage {
    pub parent_thread_id: String,
    pub relation: CreateAgentChatRelation,
    /// PRINCIPAL-GATED: honoured only when the request's server-stamped principal is an agent whose `threadId` is
    /// `parent_thread_id` (`principal.ts`, `isAgentPrincipalFor`); ignored from every other caller, socket callers included.
    /// `true` or absent.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub agent_created: bool,
}

/// Extra fields on `POST /api/sessions` when `kind: "agent-chat"` (§6.1). The daemon validates the account and model exactly as
/// it does for terminals, writes the tab record, then asks the host to create the thread, in that order, so a failed first turn
/// leaves an empty thread the user retries into rather than a half-created tab.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgentChatSessionFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// The Agent Profile the thread launches with. Absent = Global. Clients may leave it unset and send
    /// `CreateSessionRequest.profileId` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// An unattended launch (an MCP `create_session`, a workflow run): the chat's Agent Profile must apply or the launch FAILS,
    /// at create and at every later agent (re)start. Without it an interactive chat whose profile was deleted falls back to
    /// Global with a visible notice at its next agent start (spec 2026-10-18 §5.5, §5.6). A create naming a profile that does
    /// not exist or is not ready fails either way. Persisted on the tab record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    /// Every sender sets it (TS requires it); `None` only where the daemon reads a body through `Partial<…>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<RuntimeMode>,
    /// A conversation that becomes the thread's initial resume cursor. One the adapter cannot use is refused at creation with
    /// 400 `RESUME_UNAVAILABLE`, the only route that answers that code; no §6.2 command does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<CreateAgentChatResume>,
    /// Create the thread as a child of another chat tab (spec 2026-10-14 §6; unified MCP design 2026-10-15 §4.1): `Delegate` (a
    /// task) or `Opened` (a chat another chat opened). The parent may be in ANOTHER project: `create_session` opens chats in any
    /// project. A fork carries the parent's conversation and is created by `POST …/fork` instead. The daemon checks the parent
    /// and stamps `createdAt` and `delegationDepth` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<CreateAgentChatLineage>,
}

/// §6.1's create-time refusal code. Deliberately not in [`AgentChatErrorCode`].
pub const RESUME_UNAVAILABLE: &str = "RESUME_UNAVAILABLE";

/// Create-time refusal for a resume whose conversation is already open in another tab. The 400 body carries `ownerSessionId`
/// (that tab), so a client switches to it instead of reporting a failure. Like [`RESUME_UNAVAILABLE`], deliberately not in
/// [`AgentChatErrorCode`].
pub const CONVERSATION_ALREADY_OPEN: &str = "CONVERSATION_ALREADY_OPEN";

// --- §6.2 command bodies ---

/// Every command body carries the client-minted idempotency key (each body struct has it as its own first field).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatCommandBase {
    /// A UUID minted by the client (§6.2).
    pub command_id: String,
}

/// Start a turn, or steer the active one (§4.1: steering reuses the turn id).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCommandBody {
    pub command_id: String,
    /// Trimmed, ≤ `MAX_TURN_INPUT_CHARS`.
    pub input: String,
    /// ≤ `MAX_TURN_ATTACHMENTS`, references only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// Composer chips persisted beside the message for re-render only (§4.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<ComposerContextRecord>>,
    /// The agent exchange the turn belongs to, when another chat caused it (unified MCP design 2026-10-15 §8.4). SOCKET-TRUSTED
    /// (`principal.ts`): honoured from any unix-socket / in-process caller (the catalog executor, and the daemon's own workers
    /// that post without a principal) and STRIPPED by the remote transport before the route sees the body
    /// ([`strip_remote_turn_fields`]). The GUI, the external MCP and user-authored turns never carry one. The host persists it
    /// with the turn (`Turn::caused_by`); a steer leaves the running turn's own. Additive: an older host ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<CausedBy>,
    /// Precondition (unified MCP design 2026-10-15 §8.3): start a NEW turn only. With a turn active the command is refused 409
    /// [`TURN_NOT_IDLE`] instead of steering it, and NOT recorded as a receipt, so the same `commandId` may be posted again at
    /// the next idle point. The daemon's delivery queue sets it on deliveries that require a separate turn. Accepted from ANY
    /// caller (remote included, never stripped): it can only make a turn refuse. Additive: an older host ignores it.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub if_idle: bool,
    /// Like `if_idle`, also accepts a running turn that can be steered. Refuses with `TURN_NOT_IDLE` during startup,
    /// compaction, or a pending approval or question. Older hosts ignore this additional check, so the daemon also checks the
    /// head before posting.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub if_ready: bool,
    /// The message REDIRECTS the agent: the pending approvals the user saw when they sent it (`requestId`s). The host declines
    /// every one of them still pending and unanswered, telling the provider the user is redirecting where it takes a reason with
    /// a denial, then sends this message as a steer: one command, so a retry under the same `commandId` neither declines nor
    /// sends twice. An approval already answered (resolved, or its answer committed and the provider's resolution on its way) is
    /// skipped, listed or not. An unanswered approval pending but NOT listed (one that arrived after the user looked) refuses
    /// the whole command 409 `COMMAND_REJECTED` ([`APPROVAL_ARRIVED_REASON`]) before anything is written. Additive: an older
    /// host ignores it and the message steers in behind the open card.
    ///
    /// **A subagent's approval** (`PendingApproval::requesting_agent_id`, on an adapter with `approvalFeedbackToSubagents`) gets
    /// the message itself as its denial, capped at [`APPROVAL_FEEDBACK_MAX_CHARS`]: the subagent that asked reads the user's
    /// words, which a steer into the main agent would never reach. When every declined approval is a subagent's, nothing is
    /// steered (the message is recorded in the thread as the user's and sent nowhere else) and attachments are refused
    /// ([`SUBAGENT_FEEDBACK_ATTACHMENTS_REASON`]). With a main-agent approval among them, the main agent is redirected and
    /// steered as above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decline_approvals: Option<Vec<String>>,
}

/// Why a redirect ([`TurnCommandBody::decline_approvals`]) was refused: an approval the user had not seen is pending.
pub const APPROVAL_ARRIVED_REASON: &str =
    "Another approval arrived, so your message wasn't sent. Read it, then send again to decline it too.";

/// Why an `approval` command was refused: the request already has an answer on its way to the provider.
pub const APPROVAL_ALREADY_ANSWERED_REASON: &str = "This request has already been answered.";

/// Why an `answer` command was refused: the question already has an answer on its way to the provider.
pub const QUESTION_ALREADY_ANSWERED_REASON: &str = "This question has already been answered.";

/// Why a message over a subagent's approval was refused: it goes to that subagent as its approval's denial, which carries text
/// only.
pub const SUBAGENT_FEEDBACK_ATTACHMENTS_REASON: &str =
    "This message goes to the subagent that asked, as its answer, and can't carry attachments. Remove them, or answer on the card.";

/// The longest a message handed to an agent as its approval's denial is, in characters; the rest is cut.
pub const APPROVAL_FEEDBACK_MAX_CHARS: usize = 16_000;

/// Why a redirect that is a `/compact` was refused: a compaction waits for the turn the card holds.
pub const REDIRECT_COMPACT_REASON: &str =
    "A compaction can't redirect the agent. Answer the request above first, or stop the turn.";

/// The [`TurnCommandBody`] fields only the daemon may set: removed from every remote body.
pub const REMOTE_STRIPPED_TURN_FIELDS: &[&str] = &["causedBy"];

/// The `MergeBackRequest` fields only socket / in-process callers may set: removed from every remote body.
pub const REMOTE_STRIPPED_MERGE_BACK_FIELDS: &[&str] = &["causedBy"];

/// The [`InterruptCommandBody`] fields only the daemon may set: removed from every remote body.
pub const REMOTE_STRIPPED_INTERRUPT_FIELDS: &[&str] = &["cause", "cascade"];

fn strip_fields(mut body: Value, fields: &[&str]) -> Value {
    if let Value::Object(record) = &mut body {
        for field in fields {
            json::delete(record, field);
        }
    }
    body
}

/// A turn body without its socket-trusted fields: what the remote transport forwards. A body that is no object, or carries none
/// of them, comes back as it was.
pub fn strip_remote_turn_fields(body: Value) -> Value {
    strip_fields(body, REMOTE_STRIPPED_TURN_FIELDS)
}

/// A merge-back body without its socket-trusted fields: what the remote transport forwards. A body that is no object, or carries
/// none of them, comes back as it was.
pub fn strip_remote_merge_back_fields(body: Value) -> Value {
    strip_fields(body, REMOTE_STRIPPED_MERGE_BACK_FIELDS)
}

/// An interrupt body without its socket-trusted fields: what the remote transport forwards. A body that is no object, or carries
/// none of them, comes back as it was.
pub fn strip_remote_interrupt_fields(body: Value) -> Value {
    strip_fields(body, REMOTE_STRIPPED_INTERRUPT_FIELDS)
}

/// Settle pending requests, then interrupt. With no running turn it stops the thread's live background work: the client omits
/// `turnId` whenever the session is not `running` (§6.2, §7.6).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterruptCommandBody {
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Why Orquester interrupts this chat: the chat that delegated it stopped (the daemon's stop cascade,
    /// `agent-chat/delegates.ts`). SOCKET-TRUSTED like [`TurnCommandBody::caused_by`]: only the daemon sets it, and the remote
    /// transport strips it. The host writes it into the timeline as a `STOP_CASCADED_ACTIVITY_KIND` row; one that does not parse
    /// is dropped, never a refusal. Additive: an older host ignores it (the interrupt still runs).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub cause: Option<InterruptCause>,
    /// `Some(false)` (never `Some(true)`) when the interrupt is Orquester's own housekeeping rather than a stop, usage-limit
    /// recovery clearing a parked turn before it resumes (`agent-chat/limit-recovery.ts`): the chats this one delegated keep
    /// running. SOCKET-TRUSTED and stripped from remote bodies like `cause`. The host writes no failure row when it finds no
    /// live session: nothing left to stop is what the housekeeping wanted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cascade: Option<bool>,
}

/// Answer an approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCommandBody {
    pub command_id: String,
    pub request_id: String,
    pub decision: ApprovalDecision,
}

/// Answer a question. Attachments are folded into the answer text by the host (§4.3).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerCommandBody {
    pub command_id: String,
    pub request_id: String,
    pub answers: Map<String, Value>,
    /// ≤ 8 per question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments_by_question_id: Option<IndexMap<String, Vec<AttachmentRef>>>,
}

/// Close a `dismissible` question without answering it (§6.2).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DismissCommandBody {
    pub command_id: String,
    pub request_id: String,
}

/// Rewind the thread.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertCommandBody {
    pub command_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub target_turn_count: i64,
}

/// [`CompactCommandBody::idle`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactCommandIdle {
    pub turn_id: String,
}

/// Compact the thread's context.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactCommandBody {
    pub command_id: String,
    /// Idle compaction (`idle_compaction`): the daemon's own `/compact`, sent before the chat's prompt cache expires. A
    /// precondition and a label: the host refuses it (409 [`TURN_NOT_IDLE`], never recorded, so the same id may come again)
    /// unless `turn_id` is still the chat's latest turn, settled `completed`, with nothing pending, so a chat that moved on
    /// since the daemon looked is never compacted under the user; and records the message with `sentBy: "idle-compaction"`.
    /// Additive: an older host ignores it and compacts as asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<CompactCommandIdle>,
}

/// `/background`: `tool_use_id` names the one running call to move (the `toolUseId` on its activity row); absent moves every
/// foreground task, which is exactly what Ctrl+B does in the terminal.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundCommandBody {
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// `/task/stop`: stop the one live task `task_id` names, the `id` of its row in the thread's roster (`RuntimeSubagent::id`),
/// which for Claude is the SDK's task id. The host refuses (409 `COMMAND_REJECTED`) a task the roster does not list, one that
/// already settled, and a row that is not a provider task of its own (a Claude workflow's member rows among them: the provider
/// can stop the workflow run, not one of its agents). The task's own `task.completed` (`stopped`) closes its row; a stop the
/// provider failed lands as a `provider.task.stop.failed` activity.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStopCommandBody {
    pub command_id: String,
    pub task_id: String,
}

/// The activity kind `/task/stop` appends for the user's request, accepted (the command's own row). It and
/// [`TASK_STOP_FAILED_ACTIVITY_KIND`] name the task as `payload.targetTaskId`, never `taskId`, which would file the row among the
/// task's own.
pub const TASK_STOP_REQUESTED_ACTIVITY_KIND: &str = "task-stop.requested";
/// The activity kind of a stop the provider then failed.
pub const TASK_STOP_FAILED_ACTIVITY_KIND: &str = "provider.task.stop.failed";

/// Applied per §3.4: the ensure-session step runs on the send path.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeCommandBody {
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<RuntimeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
}

/// Stop the provider child, keep the thread, its log and its cursor (§6.2).
pub type SessionStopCommandBody = AgentChatCommandBase;

/// `POST /api/sessions/:id/account`: the composer's account chip.
///
/// Applied on the **next message**: the daemon recomposes the launch environment and records the new identity, and §3.4's
/// ensure-session step restarts the provider child on the send path, carrying the resume cursor. It is not in
/// [`AgentChatCommandBody`] because it is not a proxied command (see [`agent_chat_routes::account`]), but it answers the same
/// [`CommandReceiptResponse`] and the same [`AgentChatErrorCode`]s.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCommandBody {
    pub command_id: String,
    /// A managed account of the thread's family, or `SYSTEM_ACCOUNT_ID` for the daemon user's own login.
    pub account_id: String,
    /// The user confirmed the busy-switch warning modal (`busy_switch`): the daemon stops what runs (pausing a continuing goal
    /// first), waits for idle, switches, and sends the continue turn (or `/goal resume`). The route answers once the sequence
    /// ends. Absent: today's idle-only switch, refused by the host while the chat is busy. Ignored for an idle chat.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub while_busy: bool,
}

/// `POST /api/sessions/:id/profile`: the composer's profile chip (agent profiles spec §5.3).
///
/// Shaped and answered like [`AccountCommandBody`]: a client-minted `commandId` makes a retry idempotent, refusals use the same
/// [`AgentChatErrorCode`]s, and it is offered only while the thread is idle. The daemon records the new profile on the thread
/// (`thread.meta-updated {profileId}`, `""` = Global) and restarts the provider child with it, keeping the conversation and its
/// resume cursor.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCommandBody {
    pub command_id: String,
    /// An Agent Profile's id, or `None` (null) for Global (the agent's own setup).
    pub profile_id: Option<String>,
}

/// The activity kind the host appends beside the switch, so the timeline shows where the identity changed. `payload` is
/// `{accountId, home, previousAccountId?}`; the client resolves the id to a label at render time, because a label is a
/// client-side fact the log must not freeze.
pub const IDENTITY_CHANGED_ACTIVITY_KIND: &str = "session.identity-changed";

/// The activity kind the host appends beside an Agent Profile switch (spec 2026-10-18 §5.3), the profile counterpart of
/// [`IDENTITY_CHANGED_ACTIVITY_KIND`]: a switch of both writes one of each. `payload` is `{profileId, previousProfileId}`, each a
/// profile id or `null` for Global; the client resolves the id to the profile's current name at render time.
pub const PROFILE_CHANGED_ACTIVITY_KIND: &str = "session.profile-changed";

/// A command's body, by command name. Written as the body alone; the name travels in the route, so a body is read as the type
/// its name says, never as this enum.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum AgentChatCommandBody {
    Turn(TurnCommandBody),
    Interrupt(InterruptCommandBody),
    Approval(ApprovalCommandBody),
    Answer(AnswerCommandBody),
    Dismiss(DismissCommandBody),
    Revert(RevertCommandBody),
    Compact(CompactCommandBody),
    Mode(ModeCommandBody),
    Background(BackgroundCommandBody),
    TaskStop(TaskStopCommandBody),
    SessionStop(SessionStopCommandBody),
}

impl AgentChatCommandBody {
    /// The command this body belongs to.
    pub const fn name(&self) -> AgentChatCommandName {
        match self {
            Self::Turn(_) => AgentChatCommandName::Turn,
            Self::Interrupt(_) => AgentChatCommandName::Interrupt,
            Self::Approval(_) => AgentChatCommandName::Approval,
            Self::Answer(_) => AgentChatCommandName::Answer,
            Self::Dismiss(_) => AgentChatCommandName::Dismiss,
            Self::Revert(_) => AgentChatCommandName::Revert,
            Self::Compact(_) => AgentChatCommandName::Compact,
            Self::Mode(_) => AgentChatCommandName::Mode,
            Self::Background(_) => AgentChatCommandName::Background,
            Self::TaskStop(_) => AgentChatCommandName::TaskStop,
            Self::SessionStop(_) => AgentChatCommandName::SessionStop,
        }
    }
}

/// Maps each command name to its body type: the variants of [`AgentChatCommandBody`].
pub type AgentChatCommandBodies = AgentChatCommandBody;

// --- §6.2 responses ---

/// The receipt response: the sequence the command landed at, or the recorded sequence for a repeated `commandId`, so a retry
/// after a dropped connection never double-sends a turn (§6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceiptResponse {
    #[serde(default, deserialize_with = "lenient_int")]
    pub seq: i64,
}

rt::string_enum! {
    /// The closed code list of §6.2. A *provider-side* failure is never one of these: `/turn` returns as soon as the command is
    /// recorded, and a provider that then refuses appends an activity with tone `error` instead.
    pub enum AgentChatErrorCode {
        /// 400: the body failed validation (§4.1 bounds, unknown decision, bad turn count).
        InvalidCommand = "INVALID_COMMAND",
        /// 404: no thread, or it was deleted between the client's snapshot and the post.
        ThreadNotFound = "THREAD_NOT_FOUND",
        /// 409: that `commandId` is recorded against a different thread. Never replayed.
        CommandIdConflict = "COMMAND_ID_CONFLICT",
        /// 409: an invariant (revert past `turnCount`, revert while a turn is active, …).
        CommandRejected = "COMMAND_REJECTED",
        /// 409: a turn is running or another compaction is in flight (§3.4).
        CompactionUnavailable = "COMPACTION_UNAVAILABLE",
        /// 503: the host is restarting; the client retries the SAME `commandId`.
        HostUnavailable = "HOST_UNAVAILABLE",
        /// 503: the host has no usable thread index right now (driver missing, file being rebuilt). Only `GET …/history` answers
        /// it: `GET /api/agent/search` answers 200 with `indexed:false` and no hits, and nothing about the live thread is
        /// affected.
        IndexUnavailable = "INDEX_UNAVAILABLE",
        /// 404: only `GET …/items/:itemId/output` answers it: the thread has no such item, or the item names no tool call. A code
        /// of its own because a host that predates the route answers the miss as its generic 404 `THREAD_NOT_FOUND`, the code
        /// `GET …/items/:itemId` gives a missing item, and a reader must tell the two apart.
        ItemNotFound = "ITEM_NOT_FOUND",
        /// 404: only `GET …/prompts/:messageId` answers it: the thread has no such message, or not one the user sent. Its own
        /// code for `ITEM_NOT_FOUND`'s reason.
        PromptNotFound = "PROMPT_NOT_FOUND",
        /// 409 when a delivery or idle compaction precondition fails. No receipt is recorded, so the same command can retry when
        /// the thread is ready.
        TurnNotIdle = "TURN_NOT_IDLE",
        /// 404: only `POST …/agent-rows` answers it: the thread has no open stream with that `streamId` (it closed, or the client
        /// is reconnecting). The client asks again on the stream it opens next. Its own code because a host that predates the
        /// route answers its generic route-miss 404 `THREAD_NOT_FOUND`, and the client must tell "ask again" from "never".
        StreamNotFound = "STREAM_NOT_FOUND",
        /// 409, host ↔ daemon only (host updates, spec 2026-11-01 P2.3 R16/R19): the thread belongs to another agent host. The
        /// daemon re-routes and retries; it never reaches a client.
        ThreadNotOwned = "THREAD_NOT_OWNED",
        /// 409, host ↔ daemon only (P2.3 R18): a retiring host refuses to create a thread. The daemon sends creation to the
        /// primary; it never reaches a client.
        HostRetiring = "HOST_RETIRING",
    }
}

/// Every [`AgentChatErrorCode`]; `AgentChatErrorCode::from_name` tests a spelling for membership.
pub const AGENT_CHAT_ERROR_CODES: &[AgentChatErrorCode] = AgentChatErrorCode::ALL;

/// A `turn` failed `ifIdle` or `ifReady`, or the `idle` precondition of an idle compaction ([`CompactCommandBody::idle`]).
pub const TURN_NOT_IDLE: AgentChatErrorCode = AgentChatErrorCode::TurnNotIdle;

/// [`AgentChatErrorEnvelope::error`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatErrorBody {
    #[serde(default = "unknown_error_code", deserialize_with = "lenient_error_code")]
    pub code: AgentChatErrorCode,
    #[serde(default, deserialize_with = "lenient")]
    pub message: String,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

/// A failed command answers this, and it is not a transport error to swallow.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatErrorEnvelope {
    pub error: AgentChatErrorBody,
}

impl AgentChatErrorEnvelope {
    /// `{ error: { code, message } }`.
    pub fn new(code: AgentChatErrorCode, message: impl Into<String>) -> Self {
        AgentChatErrorEnvelope { error: AgentChatErrorBody { code, message: message.into(), detail: None } }
    }
}

/// `detail.reason` of the one refusal that is a moment's, not the thread's: a step of the command ran out of time after the
/// host's command gate opened (a 409 `COMMAND_REJECTED`, never recorded as a receipt). It may pass; a client may retry it as a
/// new command.
pub const DEADLINE_REFUSAL_REASON: &str = "deadline";

/// Whether a §6.2 error (an envelope's `error`, raw; `Value::Null` for none) is the host's post-gate deadline refusal
/// ([`DEADLINE_REFUSAL_REASON`]), by its `detail`, or by the host's own wording when it has none.
pub fn is_deadline_refusal(error: &Value) -> bool {
    if json::get_str(error, &["code"]) != Some("COMMAND_REJECTED") {
        return false;
    }
    if json::get_str(error, &["detail", "reason"]) == Some(DEADLINE_REFUSAL_REASON) {
        return true;
    }
    // The host's own wording of a deadline (`DeadlineExceededError`), for an answer with no `detail`.
    json::get_str(error, &["message"]).is_some_and(|message| rt::re!(r"timed out after \d+ms$").test(message))
}

/// Commands answered with 409 for a thread in `error`, **except** `session/stop` and `revert` (§6.2): without that carve-out a
/// session wedged in `starting` or `error` would be unrecoverable. A `turn` is let through as well while the thread's log is
/// readable: its send path restarts the errored session from the persisted cursor.
pub const COMMANDS_ALLOWED_IN_ERROR_STATE: &[AgentChatCommandName] = &[AgentChatCommandName::SessionStop, AgentChatCommandName::Revert];

// --- §6.3 stream frames ---

/// `GET /api/sessions/:id/events?after=<seq>`: long-lived chunked NDJSON.
///
/// Order is fixed: an optional `snapshot` (when `after` is older than the retained replay window or below a revert truncation),
/// then one `event` per sequence, then exactly one `synchronized` once live. `synchronized` is pushed through the **same** buffer
/// as live events, never written straight to the socket, or the client believes it is caught up while frames are queued.
///
/// Each is one JSON object whose first key is `kind`. The snapshot and the events are shared, not copied.
///
/// *T3: `orchestration.ts:2164-2177`, adopted verbatim.*
#[derive(Clone, Debug, PartialEq)]
pub enum AgentChatStreamFrame {
    Snapshot {
        thread: Rc<ThreadSnapshotPayload>,
    },
    Event {
        seq: i64,
        event: Rc<DomainEvent>,
    },
    Synchronized {
        /// Changes on every host start (§8). A client that reconnects to a different instance id re-reads the thread instead of
        /// resuming by sequence.
        host_instance_id: String,
        /// This connection's id, sent only on a stream opened with `?agentRows=on-demand` ([`AGENT_ROWS_QUERY_PARAM`]): what a
        /// `POST …/agent-rows` names to have its [`AgentRowsFrame`] written into this stream. Absent from a host that predates
        /// on-demand agent rows, which never omits any either. Additive: an older client ignores it.
        stream_id: Option<String>,
    },
    HistoryImport(HistoryImportFrame),
    AgentRows(AgentRowsFrame),
}

impl AgentChatStreamFrame {
    /// The `kind` literal.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Snapshot { .. } => "snapshot",
            Self::Event { .. } => "event",
            Self::Synchronized { .. } => "synchronized",
            Self::HistoryImport(_) => "history-import",
            Self::AgentRows(_) => "agent-rows",
        }
    }
}

impl From<HistoryImportFrame> for AgentChatStreamFrame {
    fn from(frame: HistoryImportFrame) -> Self {
        Self::HistoryImport(frame)
    }
}

impl From<AgentRowsFrame> for AgentChatStreamFrame {
    fn from(frame: AgentRowsFrame) -> Self {
        Self::AgentRows(frame)
    }
}

impl Serialize for AgentChatStreamFrame {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
        enum Plain<'a> {
            Snapshot {
                thread: &'a ThreadSnapshotPayload,
            },
            Event {
                seq: i64,
                event: &'a DomainEvent,
            },
            Synchronized {
                host_instance_id: &'a str,
                #[serde(skip_serializing_if = "Option::is_none")]
                stream_id: Option<&'a str>,
            },
        }
        match self {
            Self::Snapshot { thread } => Plain::Snapshot { thread }.serialize(s),
            Self::Event { seq, event } => Plain::Event { seq: *seq, event }.serialize(s),
            Self::Synchronized { host_instance_id, stream_id } => {
                Plain::Synchronized { host_instance_id, stream_id: stream_id.as_deref() }.serialize(s)
            }
            Self::HistoryImport(frame) => frame.serialize(s),
            Self::AgentRows(frame) => frame.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for AgentChatStreamFrame {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
        enum Tagged {
            Snapshot {
                thread: Rc<ThreadSnapshotPayload>,
            },
            Event {
                #[serde(default, deserialize_with = "lenient_int")]
                seq: i64,
                event: Rc<DomainEvent>,
            },
            Synchronized {
                #[serde(default, deserialize_with = "lenient")]
                host_instance_id: String,
                #[serde(default, deserialize_with = "lenient")]
                stream_id: Option<String>,
            },
            HistoryImport(HistoryImportFrame),
            AgentRows(AgentRowsFrame),
        }
        Ok(match Tagged::deserialize(d)? {
            Tagged::Snapshot { thread } => Self::Snapshot { thread },
            Tagged::Event { seq, event } => Self::Event { seq, event },
            Tagged::Synchronized { host_instance_id, stream_id } => Self::Synchronized { host_instance_id, stream_id },
            Tagged::HistoryImport(frame) => Self::HistoryImport(frame),
            Tagged::AgentRows(frame) => Self::AgentRows(frame),
        })
    }
}

/// The opt-in of a §6.3 stream and of `GET …/thread`: `?agentRows=on-demand`. A snapshot then leaves out the rows only a SETTLED
/// agent's own drill-in renders (`agent_rows`: `ThreadSnapshotPayload::omitted_agent_ids` names whose), and the client loads
/// them per agent through `POST …/agent-rows` ([`agent_chat_routes::agent_rows`]). A host that predates it ignores the parameter
/// and sends the whole snapshot; a reader that does not send it gets the whole snapshot as before.
pub const AGENT_ROWS_QUERY_PARAM: &str = "agentRows";
/// The one value of [`AGENT_ROWS_QUERY_PARAM`]: [`AgentRowsMode::OnDemand`] as spelled.
pub const AGENT_ROWS_ON_DEMAND: &str = "on-demand";

rt::string_enum! {
    /// What [`AGENT_ROWS_QUERY_PARAM`] asks for.
    pub enum AgentRowsMode { OnDemand = "on-demand" }
}

/// The mode a query value asks for (`None` when absent or not one string); anything but [`AGENT_ROWS_ON_DEMAND`] asks for none.
pub fn agent_rows_mode_of(value: Option<&str>) -> Option<AgentRowsMode> {
    value.and_then(AgentRowsMode::from_name)
}

/// At most this many agents per `POST …/agent-rows`; a client batches beyond it.
pub const AGENT_ROWS_MAX_AGENTS: usize = 64;

/// One [`AgentRowsFrame`]'s line stays under this (UTF-8 bytes): an agent whose rows pass it is sent its NEWEST rows only, marked
/// `truncated`. The host writes one frame per agent, the next one only once the stream's undrained bytes are back under it as
/// well, so a request, whatever it names, never trips the stream's 8 MiB budget ([`AGENT_CHAT_STREAM_BUFFER_LIMIT_BYTES`]) and
/// the reconnect it forces.
pub const AGENT_ROWS_FRAME_MAX_BYTES: usize = 2 * 1024 * 1024;

/// `POST …/agent-rows` ([`agent_chat_routes::agent_rows`]). No `commandId`: it changes no thread state, and a repeat only writes
/// the same rows again.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRowsRequest {
    /// The stream to write the frame into: its `synchronized.streamId`.
    pub stream_id: String,
    /// 1 to [`AGENT_ROWS_MAX_AGENTS`] agent ids (roster ids, the rows' `agentId`).
    pub agent_ids: Vec<String>,
}

/// Accepted: the frame is in the stream's ordered path (after `synchronized` when it has not gone live yet).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRowsResponse {
    /// Always `true`.
    #[serde(default, deserialize_with = "lenient")]
    pub ok: bool,
}

/// The rows the agents in `agent_ids` own, as the host's fold holds them at `seq`, written into the ONE stream a
/// `POST …/agent-rows` named, through its ordered path: every event at or below `seq` precedes it, every later one follows it. So
/// it is exactly the state the client has applied when it lands, and the client REPLACES those agents' on-demand rows with
/// `items` (`apply_agent_rows`): a message streaming meanwhile is whole, never doubled.
///
/// Transient: never persisted, never sequenced (`seq` is the position, not a new one). A client that does not know the kind skips
/// the line, as for every frame. Its JSON starts with `kind: "agent-rows"`, which reading ignores: decode an
/// [`AgentChatStreamFrame`] to tell the kinds apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "agent-rows", rename_all = "camelCase", from = "AgentRowsFrameJson")]
pub struct AgentRowsFrame {
    pub seq: i64,
    pub agent_ids: Vec<String>,
    /// The snapshot's own projection (slimmed, §5.6), in the fold's order.
    pub items: Vec<ThreadItem>,
    /// `after[i]` places `items[i]`: the id of the nearest row before it in the host's window that every opted-in client holds
    /// (never an on-demand row), or `None` when there is none.
    pub after: Vec<Option<String>>,
    /// The rows passed [`AGENT_ROWS_FRAME_MAX_BYTES`]: `items` are the newest of them, and the agent's older rows are not on this
    /// client. Its drill-in says so. Absent: every row the host's window holds.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub truncated: bool,
}

/// An [`AgentRowsFrame`] as it is read: a row that does not read is dropped with its `after`, so the two lists stay in step.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRowsFrameJson {
    #[serde(default, deserialize_with = "lenient_int")]
    seq: i64,
    #[serde(default, deserialize_with = "lenient_vec")]
    agent_ids: Vec<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    items: Vec<Value>,
    #[serde(default, deserialize_with = "lenient_vec")]
    after: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    truncated: bool,
}

impl From<AgentRowsFrameJson> for AgentRowsFrame {
    fn from(read: AgentRowsFrameJson) -> Self {
        let items: Vec<Option<ThreadItem>> = read.items.into_iter().map(|item| json::from_value(item).ok()).collect();
        let is_dropped = |index: usize| items.get(index).is_some_and(Option::is_none);
        let after = read.after.iter().enumerate().filter(|(index, _)| !is_dropped(*index));
        let after = after.map(|(_, id)| id.as_str().map(str::to_owned)).collect();
        AgentRowsFrame { seq: read.seq, agent_ids: read.agent_ids, items: items.into_iter().flatten().collect(), after, truncated: read.truncated }
    }
}

/// The stream's last line when it cannot be served at all: the thread read failed. Not a frame: never sequenced, and the host
/// closes the stream after it. `THREAD_NOT_FOUND` means the host holds no such thread (a fork whose create never landed, a thread
/// deleted there) and is terminal: reconnecting would only read the same miss again.
///
/// Its JSON starts with `kind: "error"`, which reading ignores: check it first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "error", rename_all = "camelCase")]
pub struct AgentChatStreamErrorLine {
    /// The failure's §6.2 code (additive: a host from before it sends `message` alone).
    #[serde(default, deserialize_with = "lenient_error_code_opt", skip_serializing_if = "Option::is_none")]
    pub code: Option<AgentChatErrorCode>,
    #[serde(default, deserialize_with = "lenient")]
    pub message: String,
}

/// Whether a stream's error line says the thread does not exist on the host, by its code, or by the host's own wording when it
/// has none.
pub fn is_thread_gone_stream_error(line: &AgentChatStreamErrorLine) -> bool {
    if let Some(code) = &line.code {
        return *code == AgentChatErrorCode::ThreadNotFound;
    }
    // The host's own wording of a missing thread (`thread_not_found`), for a line with no `code`.
    rt::re!(r"^Thread '.+' was not found\.$").test(&line.message)
}

rt::string_enum! {
    /// [`HistoryImportProgress::phase`].
    /// A spelling this build does not know reads as `Reading`: like it, not over.
    #[derive(Default)]
    pub enum HistoryImportPhase {
        /// The agent is starting and its own history is being read.
        #[default]
        Reading = "reading",
        /// `done` of `total` history events are in the thread's log.
        Importing = "importing",
        /// The replay is over (finished, failed or skipped).
        Done = "done",
    }
}

/// Where a resumed conversation's history replay stands (E6), so a client can show a loading screen instead of an empty thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryImportProgress {
    #[serde(default, deserialize_with = "lenient")]
    pub phase: HistoryImportPhase,
    #[serde(default, deserialize_with = "lenient_int")]
    pub done: i64,
    /// `None` until the history has been read.
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub total: Option<i64>,
}

/// **Transient, never persisted and never sequenced.** Sent after `synchronized` on a stream that attaches while a replay runs,
/// then on every change. A client that does not know the kind skips the line.
///
/// Its JSON starts with `kind: "history-import"`, which reading ignores: decode an [`AgentChatStreamFrame`] to tell the kinds
/// apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "history-import", rename_all = "camelCase")]
pub struct HistoryImportFrame {
    pub progress: HistoryImportProgress,
}

/// The comment line sent every [`AGENT_CHAT_HEARTBEAT_MS`] to keep proxies and browsers from timing out, matching the daemon's
/// existing `/events` heartbeat. It is a comment, not NDJSON: a client must skip any line starting with `:`.
pub const AGENT_CHAT_HEARTBEAT_LINE: &str = ":hb";
pub const AGENT_CHAT_HEARTBEAT_MS: i64 = 15_000;
/// The daemon's own, faster heartbeat on the stream it forwards: an [`AGENT_CHAT_HEARTBEAT_LINE`] after this long without a byte,
/// written between two lines only. A client that sees it may tell a dead link from a quiet thread sooner; one talking to an older
/// daemon sees only the host's.
pub const AGENT_CHAT_DAEMON_HEARTBEAT_MS: i64 = 5_000;

/// Backpressure: if the response's write buffer exceeds this the host closes the stream and the client reconnects with its last
/// sequence (§6.3).
pub const AGENT_CHAT_STREAM_BUFFER_LIMIT_BYTES: usize = 8 * 1024 * 1024;

/// Snapshot-or-replay is the SERVER's decision (§6.3). The host replays events after `after` only when the range, measured over
/// this thread's rows alone, is within both budgets; past either it sends a snapshot. Row count alone is not a bound: a handful
/// of events with large tool payloads decode to far more than their number suggests.
pub const AGENT_CHAT_REPLAY_MAX_EVENTS: i64 = 1_000;
/// The other budget: the range's payload bytes.
pub const AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES: i64 = 8 * 1024 * 1024;

/// Query of the §6.3 stream and of `GET …/thread`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatEventsQuery {
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    /// The snapshot the read may answer with: absent, the whole retained window, as every client before the parameter expects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<ThreadReadWindow>,
    /// [`AGENT_ROWS_QUERY_PARAM`]: leave a settled agent's own rows out of a snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_rows: Option<AgentRowsMode>,
}

rt::string_enum! {
    /// Which window a §6.3 snapshot carries: `?window=` on `GET …/events` and `GET …/thread`. `Recent`: the latest turns whole,
    /// and of the settled turns before them only the rows live state is read from, the rest a history page away, the snapshot's
    /// `history.beforeCursor` naming the first one (the agent host's `wire-window.ts`). Opt-in on both routes: without it the
    /// host sends the whole retained window, which every older client and the daemon's own readers expect. A host that predates
    /// the parameter ignores it, with the same result.
    pub enum ThreadReadWindow { Recent = "recent" }
}

/// The `window` value a client asks a bounded snapshot with.
pub const THREAD_READ_WINDOW_RECENT: ThreadReadWindow = ThreadReadWindow::Recent;

// --- §6.3 reads ---

/// `GET /api/sessions/:id/thread`. With `?after=<seq>` the host MAY answer with events instead; the response says which it is, so
/// the client handles either.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ThreadReadResponse {
    Snapshot {
        thread: Rc<ThreadSnapshotPayload>,
    },
    Events {
        #[serde(default, deserialize_with = "lenient_int")]
        seq: i64,
        #[serde(default, deserialize_with = "lenient_vec")]
        events: Vec<Rc<DomainEvent>>,
    },
}

/// Query of a turn diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiffQuery {
    /// Hide whitespace-only changes (`git diff --ignore-all-space`); `1`/`0` on the wire. Absent is false: every change shows,
    /// indentation included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_whitespace: Option<bool>,
}

/// One turn's diff.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiffResponse {
    #[serde(default, deserialize_with = "lenient_int")]
    pub from_turn_count: i64,
    #[serde(default, deserialize_with = "lenient_int")]
    pub to_turn_count: i64,
    /// Unified diff text; `from == to` short-circuits to "".
    #[serde(default, deserialize_with = "lenient")]
    pub diff: String,
}

/// `GET /api/sessions/:id/items/:itemId`: the full, unslimmed payload (§5.6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemResponse {
    pub item: ThreadItem,
}

/// The most bytes of streamed output [`ThreadItemOutputResponse`] carries (UTF-8). Past it the join stops, on a character
/// boundary, and says so with `truncated`: the answer stays a bounded read however long a command ran.
pub const THREAD_ITEM_OUTPUT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// `GET /api/sessions/:id/items/:itemId/output`: the streamed output of the tool call the item belongs to.
///
/// Some output exists only as `tool.output` chunks (`payload.delta`, the §5.6 command-output buffer): a Claude background
/// shell's, tailed from the file the CLI writes, and a running command's so far. No single item holds it, and the snapshot cannot
/// give it back whole (per-agent windows evict chunks, every string is capped on the wire, history pages are slimmed), so the
/// host joins them from the log.
///
/// The join reads the raw log: a chunk written in a turn a later rewind (`thread.reverted`) removed is still joined: chunks
/// written before a rewind are what the command printed, and a rewind unprints nothing. It is by call, not by stream: a file
/// change's `file_change_output` chunks join like a command's, and the reader decides what the text is.
///
/// This is the WHOLE join, the answer when the query asks for no window (and every answer of a host that predates windows); one
/// window of it is [`ThreadItemOutputWindowResponse`], which carries `text`, never `output`.
///
/// 404 `ITEM_NOT_FOUND` when the thread has no such item, or the item names no tool call (no `payload.toolUseId`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemOutputResponse {
    /// The call: the item's `payload.toolUseId`.
    #[serde(default, deserialize_with = "lenient")]
    pub tool_use_id: String,
    /// Every `tool.output` chunk of the call, joined verbatim in log order; "" when it streamed nothing.
    #[serde(default, deserialize_with = "lenient")]
    pub output: String,
    /// A `tool.completed` row exists for the call: its output will not grow.
    #[serde(default, deserialize_with = "lenient")]
    pub complete: bool,
    /// The join passed [`THREAD_ITEM_OUTPUT_MAX_BYTES`]: `output` is its head, cut on a character boundary.
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
}

/// The query of `GET …/items/:itemId/output` that asks for ONE window of the join ([`ThreadItemOutputWindowResponse`]); without
/// either field the route answers the whole join ([`ThreadItemOutputResponse`]), as it did before windows existed.
///
/// Both count UTF-8 bytes of the join. On the wire they are decimal strings: an `offset` that is not one, or is given twice, is a
/// 400 `INVALID_COMMAND`, and one past the end (however large) reads as the end; `maxBytes` (its first value, if repeated) is
/// clamped to `[1, THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES]` and defaults to [`THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES`] when absent
/// or unparseable: a window's size is a preference, never a reason to refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemOutputWindowQuery {
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<i64>,
}

/// A window's size when the query names none.
pub const THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES: usize = 64 * 1024;

/// The widest window one request takes.
pub const THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES: usize = 1024 * 1024;

/// One UTF-8 window of the join [`ThreadItemOutputResponse`] describes, never an `output` field, so a reader tells it from the
/// whole join a host that ignores the query answers ([`is_thread_item_output_window`]).
///
/// The byte space is the join's UTF-8 as it stands (`Buffer.from(output)`; a lone surrogate reads as U+FFFD, 3 bytes), the same
/// space whichever host serves a page, so offsets carry across a host restart. A running call's join only grows at its end, so an
/// earlier `next_offset` stays valid.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemOutputWindowResponse {
    /// The call: the item's `payload.toolUseId`.
    #[serde(default, deserialize_with = "lenient")]
    pub tool_use_id: String,
    /// Where `text` begins: the requested offset, clamped to `total_bytes` and moved back to the first byte of the character it
    /// falls in.
    #[serde(default, deserialize_with = "lenient_int")]
    pub offset: i64,
    /// Whole characters: at most `maxBytes` bytes of UTF-8, or exactly one character when `maxBytes` is narrower than it. Empty
    /// only at the end.
    #[serde(default, deserialize_with = "lenient")]
    pub text: String,
    /// UTF-8 bytes of the whole join as it stands (at most [`THREAD_ITEM_OUTPUT_MAX_BYTES`]); grows while the call runs.
    #[serde(default, deserialize_with = "lenient_int")]
    pub total_bytes: i64,
    /// `offset` + the bytes of `text`, present only while that is below `total_bytes`.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<i64>,
    /// A `tool.completed` row exists for the call: its output will not grow.
    #[serde(default, deserialize_with = "lenient")]
    pub complete: bool,
    /// The join passed [`THREAD_ITEM_OUTPUT_MAX_BYTES`]: `total_bytes` is its head's.
    #[serde(default, deserialize_with = "lenient")]
    pub truncated: bool,
}

/// A whole number in `0..=Number.MAX_SAFE_INTEGER`.
fn is_byte_count(value: &Value) -> bool {
    json::int(value).is_some_and(|n| (0..=9_007_199_254_740_991).contains(&n))
}

/// Whether a body is shaped like [`ThreadItemOutputWindowResponse`] (it then deserialises as one). The whole join
/// ([`ThreadItemOutputResponse`]) never is: it carries `output`, no `text` and no offsets.
pub fn is_thread_item_output_window(body: &Value) -> bool {
    let Some(value) = body.as_object() else {
        return false;
    };
    let has = |key: &str, test: fn(&Value) -> bool| value.get(key).is_some_and(test);
    has("toolUseId", Value::is_string)
        && has("text", Value::is_string)
        && has("offset", is_byte_count)
        && has("totalBytes", is_byte_count)
        && value.get("nextOffset").is_none_or(is_byte_count)
        && has("complete", Value::is_boolean)
        && has("truncated", Value::is_boolean)
}

/// `GET /api/agent/providers` (§6.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvidersResponse {
    #[serde(default, deserialize_with = "lenient_vec")]
    pub providers: Vec<ProviderSnapshot>,
    /// §8: changes on every host start.
    #[serde(default, deserialize_with = "lenient")]
    pub host_instance_id: String,
}

/// `POST /api/agent/providers/:id/refresh` (§4.6.4).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshProviderRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// The answer to a [`RefreshProviderRequest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshProviderResponse {
    pub provider: ProviderSnapshot,
    /// True only when something actually changed: gates `agent.providers.changed`.
    #[serde(default, deserialize_with = "lenient")]
    pub changed: bool,
}

/// `POST /api/agent-host/stop` (§6.3, §3.3).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostStopResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub ok: bool,
    /// Threads whose continuation marker was written before the drain.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub marked_thread_ids: Vec<String>,
    /// The replacement's instance id, or `Some(None)` when it never became ready.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub host_instance_id: Option<Option<String>>,
}

rt::string_enum! {
    /// [`AgentHostRestartBlocker::kind`].
    /// A spelling this build does not know reads as `Work`.
    #[derive(Default)]
    pub enum AgentHostRestartBlockerKind {
        /// A turn running.
        Turn = "turn",
        /// A background shell or watch loop.
        Background = "background",
        /// A subagent.
        Agent = "agent",
        /// A finished background task the provider is about to hand the agent.
        Wake = "wake",
        /// Background work the daemon knows of but the host does not itemise (an older host).
        #[default]
        Work = "work",
    }
}

/// One thing a pending agent-host restart waits on ([`AgentHostStatusResponse`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostRestartBlocker {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    /// The tab's title, when the daemon knows the thread.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub thread_title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: AgentHostRestartBlockerKind,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The task's own title (a shell's description, an agent's task).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A background shell's command line.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Since when (ISO): the task started, the wake's task finished.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// `POST /api/sessions/:id/task/stop` stops this task alone.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub stoppable: Option<bool>,
}

rt::string_enum! {
    /// [`AgentHostStatusResponse::state`].
    /// A spelling this build does not know reads as `Error`: like it, not healthy.
    #[derive(Default)]
    pub enum AgentHostStatusState {
        Stopped = "stopped",
        Starting = "starting",
        Healthy = "healthy",
        Foreign = "foreign",
        #[default]
        Error = "error",
    }
}

/// [`AgentHostStatusResponse::pending_restart`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostPendingRestart {
    /// Why it is pending ("agent host code 1570de7c8ee6 != f5aff27f7805").
    #[serde(default, deserialize_with = "lenient")]
    pub reason: String,
    /// Since when the restart has waited (ISO), or `None` before its first deferral.
    #[serde(default, deserialize_with = "lenient")]
    pub since: Option<String>,
    /// The last deferral as the daemon logged it, or `None`.
    #[serde(default, deserialize_with = "lenient")]
    pub deferred_by: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub blockers: Vec<AgentHostRestartBlocker>,
    /// P1.4 R12: when the host restarts anyway if it has not drained by then (ISO). `Some(None)` before the first deferral, and
    /// for a host that cannot resume the chats a restart cuts (R13): that one waits for the drain without limit. Absent from an
    /// older daemon.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub restarts_at: Option<Option<String>>,
}

/// An entry of [`AgentHostStatusResponse::stuck_adoptions`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostStuckAdoption {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub thread_title: Option<String>,
    #[serde(default, deserialize_with = "lenient_int")]
    pub attempts: i64,
    /// When its first attempt failed (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub since: String,
    /// The last failure, or `None`.
    #[serde(default, deserialize_with = "lenient")]
    pub error: Option<String>,
}

/// `GET /api/agent-host/status`: the agent host as the daemon supervises it, and the drain-restart a deploy left pending: what it
/// waits on, per thread. A pending restart waits for no turn to run and no background work to be live, for at most the update
/// grace when the host resumes the chats a restart cuts (`restarts_at`; spec 2026-11-01 P1.4 R12), else without limit (R13).
/// `POST /api/agent-host/stop` restarts at once.
///
/// Host updates Phase 2 (spec 2026-11-01 P2.4 R31): an update usually retires the old host instead. It keeps the chats that were
/// working (`retiring_hosts`) while the current host serves everything else, and `pending_restart` stays null. The fields after
/// `pending_restart` are additive: a daemon from before them omits them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostStatusResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub state: AgentHostStatusState,
    #[serde(default, deserialize_with = "lenient")]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub host_instance_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub pid: Option<i64>,
    /// The code the running host was started from (its code stamp), when it reports one.
    #[serde(default, deserialize_with = "lenient")]
    pub code_stamp: Option<String>,
    /// The code in the daemon's checkout: what a restart would run.
    #[serde(default, deserialize_with = "lenient")]
    pub checkout_code_stamp: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub pending_restart: Option<AgentHostPendingRestart>,
    /// The current host's generation (P2.2; 0 = the legacy names). Absent from an older daemon.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// P1.4 R13: true when the current host resumes the chats a restart interrupts and revives their subagents (capability
    /// `continuationRevival`): what "Restart agent host now" does to them. False: they stop and are not resumed. Absent from an
    /// older daemon.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub restart_resumes_chats: Option<bool>,
    /// P2.4 R31: previous-version hosts still finishing the chats that were working at the update.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub retiring_hosts: Option<Vec<AgentHostRetiringStatus>>,
    /// P2.4 R26: chats whose move to the current host has failed several times. Each is unreachable until it lands, and is still
    /// retried. Absent when there are none, and from an older daemon.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub stuck_adoptions: Option<Vec<AgentHostStuckAdoption>>,
}

/// An entry of [`AgentHostRetiringStatus::threads`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostRetiringThread {
    #[serde(default, deserialize_with = "lenient")]
    pub thread_id: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub thread_title: Option<String>,
}

/// One retiring agent host ([`AgentHostStatusResponse::retiring_hosts`]).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHostRetiringStatus {
    #[serde(default, deserialize_with = "lenient_int")]
    pub generation: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub host_instance_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt")]
    pub pid: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub code_stamp: Option<String>,
    /// Since when it retires (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub retiring_since: Option<String>,
    /// When the retirement cap ends it, interrupting and resuming what still runs there (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub ends_at: Option<String>,
    /// The chats it still owns; each moves to the current host as soon as it is idle.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub threads: Vec<AgentHostRetiringThread>,
    /// What still runs in those chats, itemised as a pending restart's blockers are.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub blockers: Vec<AgentHostRestartBlocker>,
    /// Set when the daemon is ending this host but cannot confirm its process is gone (ISO, since when): its chats stay on it,
    /// and move to the current host only once it is. Absent otherwise, and from an older daemon.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub stop_unconfirmed_since: Option<String>,
}

// --- §6.4 event bus additions (coarse only) ---

/// `agentChat.turn`: one per turn transition. Nothing higher-rate rides the bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatTurnEventPayload {
    /// Session id (= thread id).
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub state: TurnState,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
}

rt::string_enum! {
    /// [`AgentChatPendingEventPayload::kind`].
    /// A spelling this build does not know reads as `Question`.
    #[derive(Default)]
    pub enum AgentChatPendingKind {
        Approval = "approval",
        #[default]
        Question = "question",
    }
}

/// `agentChat.pending`: an approval or question opened or closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatPendingEventPayload {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub request_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: AgentChatPendingKind,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub open: bool,
}

/// `agent.providers.changed`: coarse; the client re-reads §6.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvidersChangedPayload {
    /// The adapter whose snapshot changed, when the change was scoped to one.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<AgentAdapterId>,
}

rt::string_enum! {
    /// The bus event types agent chat adds.
    pub enum AgentChatEventType {
        /// [`AgentChatTurnEventPayload`].
        Turn = "agentChat.turn",
        /// [`AgentChatPendingEventPayload`].
        Pending = "agentChat.pending",
        /// `AgentChatSecretRequestEventPayload`.
        SecretRequest = "agentChat.secretRequest",
        /// An Orquester approval card opened or closed (`AgentChatToolApprovalEventPayload`).
        ToolApproval = "agentChat.toolApproval",
        /// [`AgentProvidersChangedPayload`].
        ProvidersChanged = "agent.providers.changed",
    }
}

// --- Reply subscriptions (unified MCP design 2026-10-15 §8.3): socket-only ---

rt::string_enum! {
    /// [`ReplySubscriptionRequest::reply`].
    pub enum ReplySubscriptionMode {
        /// The requester may attach a waiter.
        Wait = "wait",
        /// Delivered as a new message.
        Notify = "notify",
    }
}

rt::string_enum! {
    /// [`ReplySubscriptionRequest::origin`].
    pub enum ReplySubscriptionOrigin {
        Sent = "sent",
        Opened = "opened",
        Delegated = "delegated",
    }
}

/// `POST agent_chat_routes::reply_subscriptions(target_session_id)`: SOCKET-ONLY, every field socket-trusted (`principal.ts`);
/// when the request carries an agent principal its `threadId` must be `from_thread_id` (403 otherwise). The subscription is
/// persisted (`agent-reply-outbox.json`) BEFORE the message is posted or queued. A direct message can start a turn or steer an
/// active one. The fixed `commandId` binds the reply to the turn that took the message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySubscriptionRequest {
    /// The requester (the calling chat); its final-reply delivery goes here.
    pub from_thread_id: String,
    pub reply: ReplySubscriptionMode,
    /// The whole turn input, provenance header (v2) included.
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentRef>>,
    /// The target turn's mode (plan carries on, §5.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    /// Usually the thread-message chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<ComposerContextRecord>>,
    /// The caused turn's exchange (§8.4), computed by the executor.
    pub caused_by: CausedBy,
    /// How the message came: its header's origin. Default `Sent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ReplySubscriptionOrigin>,
    /// Idempotency key (persisted as `ReplySubscriptionRecord.idempotencyKey`): a repeat answers the first subscription (and its
    /// `commandId`), never a second one. 1 to 180 characters, no `:`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Pending (not `done`) reply subscriptions one requester may hold (spec §5.6); the next is refused.
pub const MAX_PENDING_REPLY_SUBSCRIPTIONS: usize = 20;
/// 429 code of a subscription over [`MAX_PENDING_REPLY_SUBSCRIPTIONS`].
pub const REPLY_SUBSCRIPTION_LIMIT: &str = "REPLY_SUBSCRIPTION_LIMIT";
/// 409 code for a chat that cannot accept delivery yet (for example, an open question). Deliberately not in
/// [`AgentChatErrorCode`] (a daemon route code, not a host command's).
pub const TARGET_BUSY: &str = "TARGET_BUSY";
/// 409 code of a blocking wait that would close a cycle: the target is itself waiting, directly or through others, on the caller
/// (§8.6; project-blind). Chat tools and the reply-subscription waiter answer it at once instead of both sides sitting out their
/// timeouts. Deliberately not in [`AgentChatErrorCode`].
pub const WAIT_CYCLE: &str = "WAIT_CYCLE";

rt::string_enum! {
    /// [`ReplySubscriptionResponse::delivery`].
    /// A spelling this build does not know reads as `Queued`: not known to be taken.
    #[derive(Default)]
    pub enum ReplySubscriptionDelivery {
        /// The target took the message now.
        Sent = "sent",
        /// It waits until the target can accept delivery.
        #[default]
        Queued = "queued",
    }
}

/// The answer to a [`ReplySubscriptionRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySubscriptionResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub subscription_id: String,
    /// The command id of the message's FIRST post. A queued message the target refused is retried as `<queueEntryId>:<n>` (the
    /// merge-queue rule), so bind the reply by `queue_entry_id` when present, never by an attempt's command id.
    #[serde(default, deserialize_with = "lenient")]
    pub command_id: String,
    /// `delivery: "queued"`: the delivery-queue entry (`PendingMergeBack::merge_id`, kind `message`) holding the message.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub queue_entry_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub delivery: ReplySubscriptionDelivery,
    /// The target's sequence after a `sent` delivery.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
}

/// `POST agent_chat_routes::reply_subscription_release(target_session_id, subscription_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySubscriptionReleaseResponse {
    /// False when no waiter was attached (it already answered, timed out, or never attached).
    #[serde(default, deserialize_with = "lenient")]
    pub released: bool,
    /// The subscription's state after the release (`ReplySubscriptionState`, `@orquester/config`).
    #[serde(default, deserialize_with = "lenient")]
    pub state: String,
}

/// `POST agent_chat_routes::reply_subscription_wait(target_session_id, subscription_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyWaitRequest {
    /// 1 to 600; the waiter gives up then and the subscription becomes `notify`.
    pub timeout_seconds: f64,
}

rt::string_enum! {
    /// How the bound turn of a `replied` [`ReplyWaitResponse`] settled.
    /// A spelling this build does not know reads as `Failed`: like it, not completed.
    #[derive(Default)]
    pub enum ReplyWaitTurnState {
        Completed = "completed",
        #[default]
        Failed = "failed",
        Interrupted = "interrupted",
    }
}

rt::string_enum! {
    /// Why a wait became `notify` ([`ReplyWaitResponse`]).
    /// A spelling this build does not know reads as `Timeout`.
    #[derive(Default)]
    pub enum ReplyWaitNotifyReason {
        #[default]
        Timeout = "timeout",
        NeedsInput = "needs-input",
    }
}

/// The waiter's answer (exactly one consumer, CAS §8.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ReplyWaitResponse {
    /// The bound turn settled and this waiter got it: `reply` (the final assistant text; absent with `empty_reply` for a turn with
    /// no written reply, §13 d), or the turn's `Failed` / `Interrupted` state and `error`.
    Replied {
        #[serde(default, deserialize_with = "lenient")]
        turn_id: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        state: ReplyWaitTurnState,
        #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
        reply: Option<String>,
        /// `true` or absent.
        #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
        empty_reply: bool,
        #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The timeout passed, or the target's turn asks its user something: the subscription is now `notify` and the reply will be
    /// delivered as a new message.
    Notify {
        #[serde(default, deserialize_with = "lenient")]
        reason: ReplyWaitNotifyReason,
        /// Always `true`.
        #[serde(default, deserialize_with = "lenient")]
        will_notify: bool,
    },
    /// The target closed before replying.
    Closed,
}

// --- §6.4 / §7.1: the seven derived `SessionSummary` fields ---

rt::string_enum! {
    /// Native background work alive after the turn settles (§3.1); null when there is none. Deliberately not persisted: after a
    /// host restart the registry is empty, which is correct, because orphaned background work is not live.
    pub enum BackgroundLiveness {
        /// Any agent work is live.
        Working = "working",
        /// Watch loops and background shells are the *only* live work.
        Monitoring = "monitoring",
    }
}

/// A thread's unfinished goal as every ambient surface reads it (goals §4.7). `continuing` is true while the provider starts turns
/// by itself (a Codex goal that is `active`) and one of these holds:
/// - its session is live AND a turn is running, or the last idle point it continues from (a turn settling, the session
///   (re)starting) is within the host's grace (`GOAL_CONTINUATION_GRACE_MS`, 60 s): a continuation that never starts stops reading
///   as work, with no event: the host recomputes the field on every read;
/// - a host restart's resume of it is still owed (goals §5.5, the head's `resumeGoalAfterRestart`), even while the session reads
///   `error`.
///
/// It is also true while the host HOLDS the goal for a deploy (goals §5.7, the head's `goalHeldForHandover`), `status` then
/// reading `paused`: the next host sets it going again by itself; and through the grace after a host sets a held goal going again,
/// until the provider's own update turns the status `active`. Those are the only cases a paused goal is continuing. A settled
/// latest turn is then not "finished", and the host's word is final: no surface re-derives it. Without a pending resume the host
/// never reports it for a stopped or errored session, so a goal never masks an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatGoalSummary {
    #[serde(default, deserialize_with = "lenient")]
    pub objective: String,
    pub status: AgentGoalStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub continuing: bool,
}

/// The fields `SessionSummary` gains for chat sessions (§6.4, and goals §4.7 for `goal`). **This list is the contract §7.1 and
/// §7.7 read, and no surface may invent a name for one of them.** The first six names are T3's (`OrchestrationThreadShell`).
///
/// They exist so every surface already reading only `SessionSummary` (tab strip, Attention Center, command palette, push gate)
/// keeps working without a thread subscription. Approvals and questions are separate booleans on purpose: they need different UI
/// and different push copy.
///
/// Absent and null differ: absent leaves what a merge holds, `Some(None)` clears it. `#[serde(flatten)]` it into the types that
/// extend it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatSessionSummaryFields {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub has_pending_approvals: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub has_pending_user_input: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub has_actionable_proposed_plan: Option<bool>,
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub background_liveness: Option<Option<BackgroundLiveness>>,
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub latest_turn: Option<Option<LatestTurnSummary>>,
    /// The session status from §5.1's `ThreadHead`.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub chat_session_status: Option<ThreadSessionStatus>,
    /// The thread's unfinished goal, `Some(None)` when it has none (goals §4.7).
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub goal: Option<Option<AgentChatGoalSummary>>,
    /// A delegated child's model and latest word, for its parent's subagent strip and roster (`delegation`). Only on a thread
    /// whose lineage is a `delegate`; `Some(None)` once it has none, to clear what a client merged. Additive: an older host never
    /// sends it.
    #[serde(default, deserialize_with = "lenient_nullable", skip_serializing_if = "Option::is_none")]
    pub delegate_view: Option<Option<DelegateView>>,
}

#[cfg(test)]
#[path = "wire_test.rs"]
mod wire_test;
