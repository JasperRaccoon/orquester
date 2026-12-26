//! Port of apps/daemon/src/agent-host/adapters/grok/acp/_generated/xai.ts
//!
//! Written by `generate.mjs` at the crate's root; do not edit by hand.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use indexmap::IndexMap;
use super::schema::{SessionId, StopReason, TextContent, ToolCallId};

/// Every extension method may exist in a bare (`x.ai/…`) and an underscore-prefixed (`_x.ai/…`) spelling. Dispatch is an exact
/// string match, so BOTH must be registered for each entry.
pub fn xai_method_spellings(bare: &str) -> [String; 2] {
    [bare.to_owned(), format!("_{bare}")]
}

/// The type of [`XAI_EXTENSION_REQUESTS`].
#[derive(Clone, Copy, Debug)]
pub struct XaiExtensionRequests {
    pub ask_user_question: &'static str,
    pub exit_plan_mode: &'static str,
}
impl XaiExtensionRequests {
    /// `Object.values`.
    pub const fn values(&self) -> [&'static str; 2] {
        [self.ask_user_question, self.exit_plan_mode]
    }
}
/// Agent -> client extension REQUESTS (they expect a JSON-RPC result).
pub const XAI_EXTENSION_REQUESTS: XaiExtensionRequests = XaiExtensionRequests {
    ask_user_question: "x.ai/ask_user_question",
    exit_plan_mode: "x.ai/exit_plan_mode",
};

/// The type of [`XAI_EXTENSION_NOTIFICATIONS`].
#[derive(Clone, Copy, Debug)]
pub struct XaiExtensionNotifications {
    /// Races the `session/prompt` RPC; carries the authoritative stop reason.
    pub prompt_complete: &'static str,
    /// Live private session events (see `XaiSessionUpdate`).
    pub session_notification: &'static str,
    /// The same payload shape as `session_notification`, used only during `session/load` replay.
    pub session_update: &'static str,
    /// A `{sessionId, update, _meta}` frame of its own when a shell command — or
    /// a monitor — is backgrounded.
    pub task_backgrounded: &'static str,
    /// A background shell's or monitor's end, as its own `{sessionId, update,
    /// _meta}` frame: `update.task_snapshot` is the task's final state (fixtures
    /// README observation 39). Never sent for a subagent.
    pub task_completed: &'static str,
    /// One line a monitor's command printed, as its own frame (observation 41).
    pub monitor_event: &'static str,
    /// The scheduler's own reports (`/loop`, `scheduler_create`), each a
    /// `{sessionId, update, _meta}` frame of its own (fixture 29, observation 52):
    /// a scheduled prompt created, fired — naming the subagent its fire runs in —
    /// and deleted.
    pub scheduled_task_created: &'static str,
    pub scheduled_task_fired: &'static str,
    pub scheduled_task_deleted: &'static str,
    pub models_update: &'static str,
    pub settings_update: &'static str,
    pub announcements_update: &'static str,
    pub mcp_servers_updated: &'static str,
    pub mcp_init_progress: &'static str,
    pub mcp_server_status: &'static str,
    pub mcp_initialized: &'static str,
    pub queue_changed: &'static str,
    pub sessions_changed: &'static str,
}
impl XaiExtensionNotifications {
    /// `Object.values`.
    pub const fn values(&self) -> [&'static str; 18] {
        [self.prompt_complete, self.session_notification, self.session_update, self.task_backgrounded, self.task_completed, self.monitor_event, self.scheduled_task_created, self.scheduled_task_fired, self.scheduled_task_deleted, self.models_update, self.settings_update, self.announcements_update, self.mcp_servers_updated, self.mcp_init_progress, self.mcp_server_status, self.mcp_initialized, self.queue_changed, self.sessions_changed]
    }
}
/// Agent -> client extension NOTIFICATIONS (no result).
pub const XAI_EXTENSION_NOTIFICATIONS: XaiExtensionNotifications = XaiExtensionNotifications {
    prompt_complete: "x.ai/session/prompt_complete",
    session_notification: "x.ai/session_notification",
    session_update: "x.ai/session/update",
    task_backgrounded: "x.ai/task_backgrounded",
    task_completed: "x.ai/task_completed",
    monitor_event: "x.ai/monitor_event",
    scheduled_task_created: "x.ai/scheduled_task_created",
    scheduled_task_fired: "x.ai/scheduled_task_fired",
    scheduled_task_deleted: "x.ai/scheduled_task_deleted",
    models_update: "x.ai/models/update",
    settings_update: "x.ai/settings/update",
    announcements_update: "x.ai/announcements/update",
    mcp_servers_updated: "x.ai/mcp/servers_updated",
    mcp_init_progress: "x.ai/mcp/init_progress",
    mcp_server_status: "x.ai/mcp/server_status",
    mcp_initialized: "x.ai/mcp_initialized",
    queue_changed: "x.ai/queue/changed",
    sessions_changed: "x.ai/sessions/changed",
};

/// One of the names in the table above.
pub type XaiExtensionRequestName = &'static str;

/// One of the names in the table above.
pub type XaiExtensionNotificationName = &'static str;

rt::string_enum! {
    /// Whether an extension expects a JSON-RPC result.
    pub enum XaiExtensionKind { Request = "request", Notification = "notification" }
}
rt::string_enum! {
    /// The spelling the CLI used.
    pub enum XaiObservedSpelling { Bare = "bare", Underscore = "underscore" }
}

/// One row of [`XAI_EXTENSION_CATALOG`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XaiExtensionEntry {
    /// The bare spelling; `_` + this is the other legal spelling.
    pub method: &'static str,
    pub kind: XaiExtensionKind,
    /// True when this build's capture actually contains the frame.
    pub observed: bool,
    /// The spelling the CLI actually used, when we saw it.
    pub observed_spelling: Option<XaiObservedSpelling>,
    /// True when params were seen wrapped as `{ method, params }`. Never observed on
    /// 1.0.34 — every frame arrived unwrapped — but T3 unwraps defensively and so must we.
    pub observed_wrapped: bool,
    pub note: &'static str,
}

/// The extension surface: every method, and what the captures showed of it.
pub const XAI_EXTENSION_CATALOG: &[XaiExtensionEntry] = &[
    XaiExtensionEntry {
        method: "x.ai/exit_plan_mode",
        kind: XaiExtensionKind::Request,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Fires when the model calls the `exit_plan_mode` tool. `planContent` was populated with the full plan markdown.",
    },
    XaiExtensionEntry {
        method: "x.ai/ask_user_question",
        kind: XaiExtensionKind::Request,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Only fires when GROK_ASK_USER_QUESTION=1 is in the child environment. Question carries no `id`, so answers must be keyed by question text.",
    },
    XaiExtensionEntry {
        method: "x.ai/session/prompt_complete",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Always arrived 1-3 ms BEFORE the session/prompt result, never instead of it.",
    },
    XaiExtensionEntry {
        method: "x.ai/session_notification",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "The private live event channel. Carries turn_completed, response_completed, hook_*, pending_interaction, background_tasks, tool_call_delta_chunk, model_changed, auto_compact_completed, last_turn_summary, session_summary_generated, (2026-09-25) subagent_spawned / subagent_progress / subagent_finished, (2026-09-26) goal_updated, and — read off 1.0.3 sessions, named by the 1.0.34 binary — retry_state and compaction_checkpoint (README 57-58). A subagent's child session speaks on it too, under the child's own sessionId.",
    },
    XaiExtensionEntry {
        method: "x.ai/session/update",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Same payload as session_notification but used only for `_meta.isReplay` frames during session/load.",
    },
    XaiExtensionEntry {
        method: "x.ai/task_backgrounded",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Its own method rather than a session_notification variant. Ties tool_call_id to task_id, and names the on-disk output_file. A monitor's also carries monitor_description. Never sent for a subagent.",
    },
    XaiExtensionEntry {
        method: "x.ai/task_completed",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ update: { sessionUpdate: task_completed, task_snapshot, will_wake } } — a background shell's or monitor's end, with its final output, exit_code, signal and explicitly_killed. Sent in the session that owns the task (a subagent's own shell ends in the child's session).",
    },
    XaiExtensionEntry {
        method: "x.ai/monitor_event",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ update: { sessionUpdate: monitor_event, task_id, description, event_text } } — one line of a monitor's output; the CLI then wakes the agent with it as a prompt of its own.",
    },
    XaiExtensionEntry {
        method: "x.ai/scheduled_task_created",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ update: { sessionUpdate: scheduled_task_created, task_id, prompt, human_schedule, next_fire_at } } — a scheduled prompt (`/loop`, `scheduler_create`) created; `_meta` adds `x.ai/schedulerGeneration` and `x.ai/schedulerRevision` (fixture 29).",
    },
    XaiExtensionEntry {
        method: "x.ai/scheduled_task_fired",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ update: { sessionUpdate: scheduled_task_fired, task_id, prompt, human_schedule, next_fire_at, subagent_id } } — one fire, run in a detached background subagent the CLI spawns itself; its `subagent_spawned` follows (fixture 29).",
    },
    XaiExtensionEntry {
        method: "x.ai/scheduled_task_deleted",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ update: { sessionUpdate: scheduled_task_deleted, task_id, reason } } — `reason: \"deleted\"` after `scheduler_delete` (fixture 29); expiry after seven days is read off the docs, not captured.",
    },
    XaiExtensionEntry {
        method: "x.ai/models/update",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "A SessionModelState, identical in shape to initialize._meta.modelState.",
    },
    XaiExtensionEntry {
        method: "x.ai/settings/update",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Server-pushed product settings: tips, announcements, campaigns, gating, permission_mode (observed null).",
    },
    XaiExtensionEntry {
        method: "x.ai/announcements/update",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "Marketing announcements keyed by `gen`. Never surface these in the timeline.",
    },
    XaiExtensionEntry {
        method: "x.ai/mcp/servers_updated",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "DANGER: echoes every configured MCP server INCLUDING its env values, i.e. the host's real credentials. Must never be written to raw.ndjson unredacted.",
    },
    XaiExtensionEntry {
        method: "x.ai/mcp/init_progress",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ total, connected, sessionId } while MCP servers boot after session/new.",
    },
    XaiExtensionEntry {
        method: "x.ai/mcp/server_status",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ sessionId, name, source, status, reason, tools }.",
    },
    XaiExtensionEntry {
        method: "x.ai/mcp_initialized",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ sessionId, mcpToolCount, elapsedMs } — fires AFTER the first turn may already have completed.",
    },
    XaiExtensionEntry {
        method: "x.ai/queue/changed",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "The prompt queue. This is how a steering prompt is visible before it starts running. A client's prompt is listed in `entries` before it runs; a prompt the CLI starts on its own (a wake: subagent-completed-*, task-completed-*, notifications-*) appears only as `runningPromptId`.",
    },
    XaiExtensionEntry {
        method: "x.ai/sessions/changed",
        kind: XaiExtensionKind::Notification,
        observed: true,
        observed_spelling: Some(XaiObservedSpelling::Underscore),
        observed_wrapped: false,
        note: "{ upserted: SessionRow[], removed: [] } with activity working|idle and a resident flag.",
    },
];

rt::string_enum! {
    /// `XaiAskUserQuestionParams.mode`.
    pub enum XaiAskUserQuestionParamsMode {
        Default = "default",
        Plan = "plan",
        ..Other
    }
}
impl Default for XaiAskUserQuestionParamsMode {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// `x.ai/ask_user_question` params. Observed verbatim on 1.0.34 (gated behind
/// `GROK_ASK_USER_QUESTION=1`); see the catalog entry above and README 16.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiAskUserQuestionParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: ToolCallId,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub questions: Vec<XaiAskUserQuestion>,
    /// Required in T3's decoder.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mode: XaiAskUserQuestionParamsMode,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiAskUserQuestion {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub question: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub options: Vec<XaiAskUserQuestionOption>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<Option<bool>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiAskUserQuestionOption {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub label: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiAskUserQuestionResponseAcceptedAnnotations {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// `XaiAskUserQuestionResponse`'s `accepted`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiAskUserQuestionResponseAccepted {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub answers: IndexMap<String, Vec<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<IndexMap<String, XaiAskUserQuestionResponseAcceptedAnnotations>>,
}

/// Keys of `answers`/`annotations` are the QUESTION TEXT, not the question id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome")]
pub enum XaiAskUserQuestionResponse {
    #[serde(rename = "accepted")]
    Accepted(XaiAskUserQuestionResponseAccepted),
    #[serde(rename = "cancelled")]
    Cancelled,
    /// A `outcome` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl XaiAskUserQuestionResponse {
    /// Its `outcome`, `""` without one.
    pub fn outcome(&self) -> &str {
        match self {
            Self::Accepted(_) => "accepted",
            Self::Cancelled => "cancelled",
            Self::Unrecognized(value) => value.get("outcome").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for XaiAskUserQuestionResponse {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// `x.ai/exit_plan_mode` params. Observed verbatim on 1.0.34.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiExitPlanModeParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: ToolCallId,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub plan_content: Option<Option<String>>,
}

rt::string_enum! {
    pub enum XaiExitPlanModeOutcome {
        Approved = "approved",
        Abandoned = "abandoned",
        RequestChanges = "request_changes",
        ..Other
    }
}
impl Default for XaiExitPlanModeOutcome {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiExitPlanModeResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub outcome: XaiExitPlanModeOutcome,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

rt::string_enum! {
    /// `XaiPromptCompleteParams.stopReason`.
    pub enum XaiPromptCompleteParamsStopReason {
        EndTurn = "end_turn",
        MaxTokens = "max_tokens",
        MaxTurnRequests = "max_turn_requests",
        Refusal = "refusal",
        Cancelled = "cancelled",
        RateLimit = "rate_limit",
        Error = "error",
        ..Other
    }
}
impl Default for XaiPromptCompleteParamsStopReason {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// `_x.ai/session/prompt_complete` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiPromptCompleteParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    /// Observed values are the ACP `StopReason` set; `rate_limit` and `error` are T3's extras.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<XaiPromptCompleteParamsStopReason>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub agent_result: Option<Value>,
}

/// Wrapper for the private event channel. `update.sessionUpdate` is xAI's own
/// vocabulary and does NOT overlap the ACP `SessionUpdate` union.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiSessionNotificationParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: XaiSessionUpdate,
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// `_meta` seen on both `session/update` and `_x.ai/session_notification`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiUpdateMeta {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub agent_timestamp_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub turn_start_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub stream_start_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub update_type: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<i64>,
    /// Running context size in tokens. Present on every streamed chunk.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<i64>,
    /// `true` on every frame replayed by `session/load`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub is_replay: Option<bool>,
    /// Every other key, as it came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Per-turn token accounting, as it appears in several places.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiUsage {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub input_tokens: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub output_tokens: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_tokens: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub api_duration_ms: Option<i64>,
    /// USD * 1e9. 121_754_000 ticks = $0.121754.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cost_usd_ticks: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub model_usage: Option<IndexMap<String, XaiUsage>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub num_turns: Option<i64>,
}

/// `session/prompt`'s own `_meta` — the richest usage report Grok emits.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiPromptResponseMeta {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Context size after the turn. 0 for locally-handled slash commands.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub usage: Option<XaiUsage>,
    /// Every other key, as it came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `XaiSessionUpdate`'s `model_changed`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateModelChanged {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub model_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// `XaiSessionUpdate`'s `turn_completed`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateTurnCompleted {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub prompt_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub stop_reason: StopReason,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub usage: Option<XaiUsage>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateResponseCompletedUsage {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub input_tokens: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub output_tokens: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<i64>,
}

/// `XaiSessionUpdate`'s `response_completed`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateResponseCompleted {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub usage: Option<XaiSessionUpdateResponseCompletedUsage>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// `XaiSessionUpdate`'s `tool_call_delta_chunk`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateToolCallDeltaChunk {
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_index: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub arguments_delta: Option<String>,
}

rt::string_enum! {
    /// `XaiSessionUpdatePendingInteraction.kind`.
    pub enum XaiSessionUpdatePendingInteractionKind {
        Permission = "permission",
        PlanApproval = "plan_approval",
        Question = "question",
        ..Other
    }
}
impl Default for XaiSessionUpdatePendingInteractionKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// `XaiSessionUpdate`'s `pending_interaction`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdatePendingInteraction {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: String,
    /// `question` accompanies `_x.ai/ask_user_question` (README 33).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: XaiSessionUpdatePendingInteractionKind,
}

/// `XaiSessionUpdate`'s `interaction_resolved`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateInteractionResolved {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: String,
}

/// `XaiSessionUpdate`'s `hook_run_started`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateHookRunStarted {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub event_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub count: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateHookExecutionRunsStatus {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateHookExecutionRuns {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: XaiSessionUpdateHookExecutionRunsStatus,
}

/// `XaiSessionUpdate`'s `hook_execution`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateHookExecution {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub event_name: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub runs: Vec<XaiSessionUpdateHookExecutionRuns>,
}

/// `XaiSessionUpdate`'s `background_tasks`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateBackgroundTasks {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub tasks: Vec<XaiBackgroundTask>,
}

/// `XaiSessionUpdate`'s `auto_compact_completed`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateAutoCompactCompleted {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens_before: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens_after: i64,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub summary_preview: Option<Option<String>>,
}

/// `XaiSessionUpdate`'s `last_turn_summary`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateLastTurnSummary {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub summary: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
}

/// `XaiSessionUpdate`'s `session_summary_generated`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSessionUpdateSessionSummaryGenerated {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "sessionUpdate")]
pub enum XaiSessionUpdate {
    #[serde(rename = "model_changed")]
    ModelChanged(XaiSessionUpdateModelChanged),
    #[serde(rename = "turn_completed")]
    TurnCompleted(XaiSessionUpdateTurnCompleted),
    #[serde(rename = "response_completed")]
    ResponseCompleted(XaiSessionUpdateResponseCompleted),
    #[serde(rename = "tool_call_delta_chunk")]
    ToolCallDeltaChunk(XaiSessionUpdateToolCallDeltaChunk),
    #[serde(rename = "pending_interaction")]
    PendingInteraction(XaiSessionUpdatePendingInteraction),
    #[serde(rename = "interaction_resolved")]
    InteractionResolved(XaiSessionUpdateInteractionResolved),
    #[serde(rename = "hook_run_started")]
    HookRunStarted(XaiSessionUpdateHookRunStarted),
    #[serde(rename = "hook_execution")]
    HookExecution(XaiSessionUpdateHookExecution),
    #[serde(rename = "background_tasks")]
    BackgroundTasks(XaiSessionUpdateBackgroundTasks),
    #[serde(rename = "auto_compact_completed")]
    AutoCompactCompleted(XaiSessionUpdateAutoCompactCompleted),
    #[serde(rename = "last_turn_summary")]
    LastTurnSummary(XaiSessionUpdateLastTurnSummary),
    #[serde(rename = "session_summary_generated")]
    SessionSummaryGenerated(XaiSessionUpdateSessionSummaryGenerated),
    #[serde(rename = "goal_updated")]
    GoalUpdated(XaiGoalUpdate),
    #[serde(rename = "subagent_spawned")]
    SubagentSpawned(XaiSubagentSpawnedUpdate),
    #[serde(rename = "subagent_progress")]
    SubagentProgress(XaiSubagentProgressUpdate),
    #[serde(rename = "subagent_finished")]
    SubagentFinished(XaiSubagentFinishedUpdate),
    #[serde(rename = "retry_state")]
    RetryState(XaiRetryState),
    #[serde(rename = "compaction_checkpoint")]
    CompactionCheckpoint(XaiCompactionCheckpoint),
    /// A `sessionUpdate` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl XaiSessionUpdate {
    /// Its `sessionUpdate`, `""` without one.
    pub fn session_update(&self) -> &str {
        match self {
            Self::ModelChanged(_) => "model_changed",
            Self::TurnCompleted(_) => "turn_completed",
            Self::ResponseCompleted(_) => "response_completed",
            Self::ToolCallDeltaChunk(_) => "tool_call_delta_chunk",
            Self::PendingInteraction(_) => "pending_interaction",
            Self::InteractionResolved(_) => "interaction_resolved",
            Self::HookRunStarted(_) => "hook_run_started",
            Self::HookExecution(_) => "hook_execution",
            Self::BackgroundTasks(_) => "background_tasks",
            Self::AutoCompactCompleted(_) => "auto_compact_completed",
            Self::LastTurnSummary(_) => "last_turn_summary",
            Self::SessionSummaryGenerated(_) => "session_summary_generated",
            Self::GoalUpdated(_) => "goal_updated",
            Self::SubagentSpawned(_) => "subagent_spawned",
            Self::SubagentProgress(_) => "subagent_progress",
            Self::SubagentFinished(_) => "subagent_finished",
            Self::RetryState(_) => "retry_state",
            Self::CompactionCheckpoint(_) => "compaction_checkpoint",
            Self::Unrecognized(value) => value.get("sessionUpdate").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for XaiSessionUpdate {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

rt::string_enum! {
    /// `XaiGoalUpdate.last_event`.
    pub enum XaiGoalUpdateLastEvent {
        GoalCreated = "goal_created",
        PlanningCompleted = "planning_completed",
        PlanningFailed = "planning_failed",
        WorkerStarted = "worker_started",
        WorkerCompleted = "worker_completed",
        WorkerFailed = "worker_failed",
        ContextRotated = "context_rotated",
        GoalPaused = "goal_paused",
        GoalResumed = "goal_resumed",
        GoalCompleted = "goal_completed",
        GoalCleared = "goal_cleared",
        BudgetExceeded = "budget_exceeded",
        PrematureStopDetected = "premature_stop_detected",
        ..Other
    }
}
impl Default for XaiGoalUpdateLastEvent {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

rt::string_enum! {
    /// `XaiGoalUpdate.last_classifier_verdict`.
    pub enum XaiGoalUpdateLastClassifierVerdict {
        NotAchieved = "not_achieved",
        Achieved = "achieved",
        ..Other
    }
}
impl Default for XaiGoalUpdateLastClassifierVerdict {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// `goal_updated` — the WHOLE state of the session's `/goal`, on every change
/// and again whenever its counters move; byte-identical repeats happen
/// (fixtures README observation 57). Shaped on a real goal session's persisted
/// `updates.jsonl`, written by 1.0.3 — 119 rows, which `session/load` replays
/// under `_x.ai/session/update` — and on 1.0.34's live frames on
/// `_x.ai/session_notification` (fixture 30, observation 53): `token_budget` on
/// every frame when the goal was set with one, `planning: true` while its
/// planner runs, `status: "budget_limited"` with `last_event:
/// "budget_exceeded"`, and `/goal clear` as `status: "cleared"` with `goal_id`
/// and `objective` emptied and NO `last_event`. The adapter reads it field by
/// field (`../../goal.ts`), never through this type.
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiGoalUpdate {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub goal_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub objective: String,
    /// Observed `active`, `complete` (1.0.3), `budget_limited` and `cleared`
    /// (1.0.34); the binary also names the `*_paused` family and `blocked`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: String,
    /// Observed `executing`, `idle`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub phase: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tokens_used: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub elapsed_ms: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_deliverables: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub completed_deliverables: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_worker_rounds: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_verify_rounds: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub token_baseline: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub finished_subagent_tokens: i64,
    /// Sticky: it names the LAST event, repeated on every frame until the next
    /// one. Observed `goal_created`, `worker_completed`, `goal_completed`; the
    /// rest are named by the binary (goals §3.3).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub last_event: XaiGoalUpdateLastEvent,
    /// RFC 3339 with nanoseconds, e.g. `2026-08-31T11:16:34.622415836+00:00`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub last_event_timestamp: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub last_event_detail: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub planning: Option<bool>,
    /// While set, `last_classifier_verdict` is still the PREVIOUS verification's.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub verifying_completion: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub classifier_runs_attempted: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub classifier_max_runs: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub last_classifier_verdict: Option<XaiGoalUpdateLastClassifierVerdict>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub last_classifier_details_path: Option<String>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<Option<i64>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub live_subagent_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub live_context_pct: Option<f64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub live_turn_count: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub live_tool_call_count: Option<i64>,
}

/// The CLI retrying a failed model request; `attempt` restarts at 1 for the next request.
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiRetryState {
    /// Only `retrying` observed.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub attempt: i64,
    /// 15 in every observed row.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub max_retries: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub reason: String,
}

/// The CLI's rewind checkpoint at a compaction boundary, just before `auto_compact_completed`.
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiCompactionCheckpoint {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub checkpoint_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub prompt_index_at_compaction: i64,
    /// Relative to the session directory: `compaction_checkpoints/<id>.json`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub checkpoint_file: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub schema_version: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
}

rt::string_enum! {
    /// `XaiTaskBackgroundedParamsUpdate.sessionUpdate`.
    pub enum XaiTaskBackgroundedParamsUpdateSessionUpdate {
        TaskBackgrounded = "task_backgrounded",
        ..Other
    }
}
impl Default for XaiTaskBackgroundedParamsUpdateSessionUpdate {
    fn default() -> Self {
        Self::TaskBackgrounded
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiTaskBackgroundedParamsUpdate {
    #[serde(rename = "sessionUpdate", deserialize_with = "rt::serde_ext::lenient")]
    pub session_update: XaiTaskBackgroundedParamsUpdateSessionUpdate,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `_x.ai/task_backgrounded` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiTaskBackgroundedParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: XaiTaskBackgroundedParamsUpdate,
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

rt::string_enum! {
    /// `XaiBackgroundTask.kind`.
    pub enum XaiBackgroundTaskKind {
        Bash = "bash",
        Monitor = "monitor",
        ..Other
    }
}
impl Default for XaiBackgroundTaskKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

rt::string_enum! {
    /// `XaiBackgroundTask.status`.
    pub enum XaiBackgroundTaskStatus {
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        Stopped = "stopped",
        ..Other
    }
}
impl Default for XaiBackgroundTaskStatus {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiBackgroundTask {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    /// A monitor's `\[monitor] <description>` (2026-09-25).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub display_command: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: XaiBackgroundTaskKind,
    /// A killed shell was listed `failed` with `signal: "killed"` (fixture 18).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: XaiBackgroundTaskStatus,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub signal: Option<Option<String>>,
}

rt::string_enum! {
    /// `XaiTaskCompletedParamsUpdate.sessionUpdate`.
    pub enum XaiTaskCompletedParamsUpdateSessionUpdate {
        TaskCompleted = "task_completed",
        ..Other
    }
}
impl Default for XaiTaskCompletedParamsUpdateSessionUpdate {
    fn default() -> Self {
        Self::TaskCompleted
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiTaskCompletedParamsUpdate {
    #[serde(rename = "sessionUpdate", deserialize_with = "rt::serde_ext::lenient")]
    pub session_update: XaiTaskCompletedParamsUpdateSessionUpdate,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_snapshot: XaiTaskSnapshot,
    /// The CLI will wake the agent with the end as a prompt of its own.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub will_wake: Option<bool>,
}

/// `_x.ai/task_completed` params (fixtures 16, 18, 20): a background shell's or
/// monitor's end, in the session that owns the task. Never sent for a subagent,
/// whose end is `subagent_finished`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiTaskCompletedParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: XaiTaskCompletedParamsUpdate,
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiTaskSnapshotStartTime {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub secs_since_epoch: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub nanos_since_epoch: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiTaskSnapshotEndTime {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub secs_since_epoch: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub nanos_since_epoch: i64,
}

rt::string_enum! {
    /// `XaiTaskSnapshot.kind`.
    pub enum XaiTaskSnapshotKind {
        Bash = "bash",
        Monitor = "monitor",
        ..Other
    }
}
impl Default for XaiTaskSnapshotKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// The twenty-field `TaskSnapshot`, as captured (a shell's has no `display_command`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiTaskSnapshot {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub display_command: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub start_time: Option<XaiTaskSnapshotStartTime>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub end_time: Option<XaiTaskSnapshotEndTime>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_total_bytes: Option<i64>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<Option<i64>>,
    /// `"killed"` after `kill_command_or_subagent`.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub signal: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<XaiTaskSnapshotKind>,
    /// The model was waiting on it (a positive `timeout_ms` poll) when it ended.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub block_waited: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub explicitly_killed: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub kill_result_delivered: Option<bool>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub is_backgrounded: Option<bool>,
}

rt::string_enum! {
    /// `XaiMonitorEventParamsUpdate.sessionUpdate`.
    pub enum XaiMonitorEventParamsUpdateSessionUpdate {
        MonitorEvent = "monitor_event",
        ..Other
    }
}
impl Default for XaiMonitorEventParamsUpdateSessionUpdate {
    fn default() -> Self {
        Self::MonitorEvent
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiMonitorEventParamsUpdate {
    #[serde(rename = "sessionUpdate", deserialize_with = "rt::serde_ext::lenient")]
    pub session_update: XaiMonitorEventParamsUpdateSessionUpdate,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub event_text: String,
}

/// `_x.ai/monitor_event` params (fixture 20): one line of a monitor's output.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiMonitorEventParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: XaiMonitorEventParamsUpdate,
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

rt::string_enum! {
    /// `XaiScheduledTaskParamsUpdate.sessionUpdate`.
    pub enum XaiScheduledTaskParamsUpdateSessionUpdate {
        ScheduledTaskCreated = "scheduled_task_created",
        ScheduledTaskFired = "scheduled_task_fired",
        ScheduledTaskDeleted = "scheduled_task_deleted",
        ..Other
    }
}
impl Default for XaiScheduledTaskParamsUpdateSessionUpdate {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiScheduledTaskParamsUpdate {
    #[serde(rename = "sessionUpdate", deserialize_with = "rt::serde_ext::lenient")]
    pub session_update: XaiScheduledTaskParamsUpdateSessionUpdate,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// `"every 1 minute"`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub human_schedule: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub next_fire_at: Option<String>,
    /// A fire's: the subagent it runs in, whose `subagent_spawned` follows.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub subagent_id: Option<String>,
    /// A deletion's: `"deleted"` after `scheduler_delete`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `_x.ai/scheduled_task_created` / `_fired` / `_deleted` params (fixture 29):
/// the scheduler's reports of one scheduled prompt, keyed by its `task_id` (the
/// id `scheduler_create` answered and `scheduler_delete` takes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XaiScheduledTaskParams {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: XaiScheduledTaskParamsUpdate,
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// `subagent_spawned` on the parent's `_x.ai/session_notification` (fixtures
/// 15–23). `subagent_id` equals `child_session_id`: the child's own frames
/// arrive under that session id. A `resume_from` launch spawns a NEW id,
/// naming its source in `resumed_from` (fixture 17).
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSubagentSpawnedUpdate {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub subagent_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub parent_prompt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
    /// Captured: `general-purpose`; 1.0.3 goal sessions also `explore` (observation 58).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `"new"`, or `"resumed"` with `resumed_from`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub effective_context_source: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    /// 1.0.3 goal sessions only, on `explore` agents (observation 58).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// 1.0.3 goal sessions, e.g. `read-only` (observation 58).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub capability_mode: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(rename = "agentAddress", deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub agent_address: Option<String>,
}

/// `subagent_progress`: a heartbeat about every 10 s while the child runs, and after each of its tool calls.
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSubagentProgressUpdate {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub subagent_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tool_call_count: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub context_usage_pct: Option<f64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tools_used: Option<Vec<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub error_count: Option<i64>,
}

/// `subagent_finished`: the run's end, foreground or background. `output` on a
/// completed run; `error` (and no `output`) on a cancelled one.
///
/// Its `sessionUpdate` is not a field: it is the tag [`XaiSessionUpdate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiSubagentFinishedUpdate {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub subagent_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
    /// Captured: `completed`, `cancelled`.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub turns: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<i64>,
    /// A background run's end wakes the parent (`subagent-completed-<id>`).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub will_wake: Option<bool>,
}

rt::string_enum! {
    /// `XaiToolMeta.kind`.
    pub enum XaiToolMetaKind {
        Execute = "execute",
        Read = "read",
        Write = "write",
        Edit = "edit",
        Search = "search",
        List = "list",
        EnterPlan = "enter_plan",
        ExitPlan = "exit_plan",
        ..Other
    }
}
impl Default for XaiToolMetaKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// `_meta\["x.ai/tool"]` on every `tool_call` / `tool_call_update`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiToolMeta {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub version: i64,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// Authoritative tool kind. `enter_plan` / `exit_plan` make plan detection exact.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: XaiToolMetaKind,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub namespace: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub label: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub read_only: bool,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub input: Option<Map<String, Value>>,
}

rt::string_enum! {
    /// `rawOutput` discriminants used to reconstruct background work.
    pub enum XaiRawOutputType {
        Bash = "Bash",
        BackgroundTaskStarted = "BackgroundTaskStarted",
        TaskOutput = "TaskOutput",
        Monitor = "Monitor",
        KillTask = "KillTask",
        ..Other
    }
}
impl Default for XaiRawOutputType {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

rt::string_enum! {
    /// `XaiBackgroundTaskStartedRawOutput.type`.
    pub enum XaiBackgroundTaskStartedRawOutputType {
        BackgroundTaskStarted = "BackgroundTaskStarted",
        ..Other
    }
}
impl Default for XaiBackgroundTaskStartedRawOutputType {
    fn default() -> Self {
        Self::BackgroundTaskStarted
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XaiBackgroundTaskStartedRawOutput {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: XaiBackgroundTaskStartedRawOutputType,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_id: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub task_type: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub retrieval_hint: Option<String>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
}

/// The ONLY content block shape Grok streams in chunks.
pub type GrokContentChunk = TextContent;
