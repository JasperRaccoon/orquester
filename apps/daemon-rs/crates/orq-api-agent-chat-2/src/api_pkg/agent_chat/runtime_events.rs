//! Port of packages/api/src/agent-chat/runtime-events.ts
//!
//! The adapter-boundary runtime event union (spec §4.2), from T3 Code (MIT) `packages/contracts/src/providerRuntime.ts`:
//! what every adapter emits and the host's ingestion (§5.1) consumes. It is NOT what is persisted: `events.ndjson` holds
//! the *domain* events of `domain_events`. Keeping the two layers apart is what lets a provider capability change without
//! changing the persisted shape.
//!
//! Shape in Rust: a [`RuntimeEvent`] is its envelope ([`RuntimeEventBase`], reached by deref) plus a [`RuntimeEventBody`],
//! the closed `type`/`payload` union. TS's `Extract<RuntimeEvent, { type: "content.delta" }>` is
//! [`RuntimeContentDeltaEvent`], a borrowed view: `event.as_content_delta()`.
//!
//! TS only casts JSON to the types a thread's log, its fold snapshot or a host's answer carry ([`TurnTokenUsage`],
//! [`ProviderUsageLimits`], [`UserInputQuestion`], [`ApprovalOption`], [`TaskWorkflowPhase`], [`TaskRunHandles`]): those
//! read a missing or odd field as absent instead of refusing the record around them. A [`RuntimeEvent`] is made by an
//! adapter and never read back from JSON, so its payloads read strictly.
//!
//! An optional `unknown` field is `Option<Value>`: `None` is absent, `Some(Value::Null)` an explicit null.

use orq_api_agent_chat_1::api_pkg::agent_chat::goal::GoalUpdatedPayload;
use rt::serde_ext::{lenient, lenient_vec};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::ops::{Deref, DerefMut};

/// A closed string union: the enum, its wire spellings, `ALL` in declared order, and serde that refuses any other one.
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $text)] $variant),+
        }
        impl $name {
            /// Every value, in declared order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The wire spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
            /// The value spelled exactly `name`, or `None`.
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($text => Some($name::$variant),)+ _ => None }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

/// TS `interface A extends B`: the parent's fields are one flat JSON object with the child's, and are reached by deref.
macro_rules! extends {
    ($child:ty, $field:ident: $parent:ty) => {
        impl Deref for $child {
            type Target = $parent;
            fn deref(&self) -> &$parent {
                &self.$field
            }
        }
        impl DerefMut for $child {
            fn deref_mut(&mut self) -> &mut $parent {
                &mut self.$field
            }
        }
    };
}

/// `value` as the TS `number` of a count, or `None` for anything that is no whole number.
fn whole(value: &Value) -> Option<i64> {
    rt::serde_ext::int::deserialize(value).ok()
}

/// [`lenient`] for a count: also reads `1.0`; any other shape is `None`.
fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(whole(&Value::deserialize(d)?))
}

/// [`lenient_int_opt`] for a required count: any other shape is 0.
fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}

// --- Envelope (§4.2) ---

/// The marker every event **projected from a provider's own transcript** carries (`AgentAdapter.projectHistory`), as
/// opposed to one decoded from a live frame. A historical event describes something that already happened, so it never
/// raises attention, never fires a push and never moves a live turn. Referred to by name, never spelled inline.
pub const HISTORICAL_RAW_SOURCE: &str = "history.replay";

/// Native protocol of a `raw` frame, used for normaliser replays (§4.2).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeEventRawSource {
    /// [`HISTORICAL_RAW_SOURCE`]: not a provider frame, an event the HOST synthesised from an adapter's own `readThread`
    /// when a resumed thread had no items of its own (§4.1). It describes the past, so anything that reacts to *new* work
    /// must ignore it: test with [`is_historical_runtime_event`].
    Historical,
    ClaudeSdkMessage,
    ClaudeSdkPermission,
    CodexAppServerNotification,
    CodexAppServerRequest,
    OpencodeSdkEvent,
    AcpJsonrpc,
    /// `acp.<vendor>.extension`, whole as spelled (`"acp.grok.extension"`); any other spelling read from JSON lands here.
    Other(String),
}

impl RuntimeEventRawSource {
    /// The wire spelling.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Historical => HISTORICAL_RAW_SOURCE,
            Self::ClaudeSdkMessage => "claude.sdk.message",
            Self::ClaudeSdkPermission => "claude.sdk.permission",
            Self::CodexAppServerNotification => "codex.app-server.notification",
            Self::CodexAppServerRequest => "codex.app-server.request",
            Self::OpencodeSdkEvent => "opencode.sdk.event",
            Self::AcpJsonrpc => "acp.jsonrpc",
            Self::Other(source) => source,
        }
    }
}

impl From<&str> for RuntimeEventRawSource {
    fn from(source: &str) -> Self {
        match source {
            HISTORICAL_RAW_SOURCE => Self::Historical,
            "claude.sdk.message" => Self::ClaudeSdkMessage,
            "claude.sdk.permission" => Self::ClaudeSdkPermission,
            "codex.app-server.notification" => Self::CodexAppServerNotification,
            "codex.app-server.request" => Self::CodexAppServerRequest,
            "opencode.sdk.event" => Self::OpencodeSdkEvent,
            "acp.jsonrpc" => Self::AcpJsonrpc,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl std::fmt::Display for RuntimeEventRawSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for RuntimeEventRawSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RuntimeEventRawSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from(String::deserialize(deserializer)?.as_str()))
    }
}

/// True for an event the host replayed out of a provider's own history rather than observing live: it is what the
/// conversation contained, but it is not news. Takes a [`RuntimeEvent`] by deref (`is_historical_runtime_event(&event)`).
pub fn is_historical_runtime_event(event: &RuntimeEventBase) -> bool {
    event.raw.as_ref().is_some_and(|raw| raw.source.as_str() == HISTORICAL_RAW_SOURCE)
}

/// The untranslated provider frame an event was decoded from (§4.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEventRaw {
    pub source: RuntimeEventRawSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_type: Option<String>,
    pub payload: Value,
}

/// The provider's own ids, kept beside ours so a captured log can be correlated with the CLI's own (§4.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_request_id: Option<String>,
}

/// Fields every runtime event carries (§4.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEventBase {
    pub event_id: String,
    pub thread_id: String,
    /// ISO-8601.
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Owning subagent when this event happened inside one (§7.2 re-homing rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_refs: Option<ProviderRefs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<RuntimeEventRaw>,
}

// --- Enumerations (§4.2) ---

string_enum! {
    /// States `session.state.changed` carries (§4.2). `waiting` is derived from an unresolved request and never emitted
    /// here; a runtime `waiting` maps to session status `running` (§5.1).
    RuntimeSessionState {
        Starting = "starting",
        Ready = "ready",
        Running = "running",
        Stopped = "stopped",
        Error = "error",
    }
}

string_enum! {
    /// States `thread.state.changed` carries.
    RuntimeThreadState {
        Active = "active",
        Idle = "idle",
        Archived = "archived",
        Closed = "closed",
        /// A context compaction is in flight: no assistant text is coming until it settles. Emitted once per compaction;
        /// `compacted` or `compaction-failed` ends it.
        Compacting = "compacting",
        Compacted = "compacted",
        /// The compaction did not happen; the conversation is unchanged. `error` says why.
        CompactionFailed = "compaction-failed",
        Error = "error",
    }
}

string_enum! {
    /// Terminal vocabulary of a turn. The ONLY vocabulary used for turn state anywhere in this design (§5.1).
    RuntimeTurnState {
        Completed = "completed",
        Failed = "failed",
        Interrupted = "interrupted",
        Cancelled = "cancelled",
    }
}

rt::string_enum! {
    /// Where one step of a `turn.plan.updated` plan stands.
    pub enum RuntimePlanStepStatus {
        Pending = "pending",
        InProgress = "inProgress",
        Completed = "completed",
        ..Unknown
    }
}

rt::string_enum! {
    /// Where an item stands.
    pub enum RuntimeItemStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
        ..Unknown
    }
}

string_enum! {
    /// What a `content.delta` streams.
    RuntimeContentStreamKind {
        AssistantText = "assistant_text",
        ReasoningText = "reasoning_text",
        ReasoningSummaryText = "reasoning_summary_text",
        PlanText = "plan_text",
        CommandOutput = "command_output",
        FileChangeOutput = "file_change_output",
        Unknown = "unknown",
    }
}

string_enum! {
    /// How a session ended.
    RuntimeSessionExitKind {
        Graceful = "graceful",
        Error = "error",
    }
}

string_enum! {
    /// Decides retry vs surface vs re-auth (§4.2).
    RuntimeErrorClass {
        ProviderError = "provider_error",
        TransportError = "transport_error",
        PermissionError = "permission_error",
        ValidationError = "validation_error",
        Unknown = "unknown",
    }
}

string_enum! {
    /// One of [`TOOL_LIFECYCLE_ITEM_TYPES`].
    ToolLifecycleItemType {
        CommandExecution = "command_execution",
        FileChange = "file_change",
        McpToolCall = "mcp_tool_call",
        DynamicToolCall = "dynamic_tool_call",
        CollabAgentToolCall = "collab_agent_tool_call",
        WebSearch = "web_search",
        ImageView = "image_view",
        /// Codex's own built-in image tool (`chat_images`): an inline image row.
        ImageGeneration = "image_generation",
    }
}

/// The item types that become activity rows (§5.1 ingestion rules). Everything else in [`CanonicalItemType`] is already
/// represented as a message or as its own event and is dropped from the activity path.
pub const TOOL_LIFECYCLE_ITEM_TYPES: &[ToolLifecycleItemType] = ToolLifecycleItemType::ALL;

/// Whether an item type's spelling is one of [`TOOL_LIFECYCLE_ITEM_TYPES`]. The narrowed value:
/// [`CanonicalItemType::tool_lifecycle`].
pub fn is_tool_lifecycle_item_type(value: &str) -> bool {
    ToolLifecycleItemType::from_name(value).is_some()
}

string_enum! {
    /// Closed item vocabulary (§4.2). `review_entered` / `review_exited` are here because the Codex item classifier needs
    /// somewhere to put them; they never become a timeline row and nothing starts a review (§2).
    CanonicalItemType {
        UserMessage = "user_message",
        AssistantMessage = "assistant_message",
        Reasoning = "reasoning",
        Plan = "plan",
        CommandExecution = "command_execution",
        FileChange = "file_change",
        McpToolCall = "mcp_tool_call",
        DynamicToolCall = "dynamic_tool_call",
        CollabAgentToolCall = "collab_agent_tool_call",
        WebSearch = "web_search",
        ImageView = "image_view",
        ImageGeneration = "image_generation",
        ReviewEntered = "review_entered",
        ReviewExited = "review_exited",
        ContextCompaction = "context_compaction",
        Error = "error",
        Unknown = "unknown",
    }
}

impl CanonicalItemType {
    /// This type as a [`ToolLifecycleItemType`], or `None` when it is not one.
    pub fn tool_lifecycle(self) -> Option<ToolLifecycleItemType> {
        ToolLifecycleItemType::from_name(self.as_str())
    }
}

impl From<ToolLifecycleItemType> for CanonicalItemType {
    fn from(value: ToolLifecycleItemType) -> Self {
        match value {
            ToolLifecycleItemType::CommandExecution => Self::CommandExecution,
            ToolLifecycleItemType::FileChange => Self::FileChange,
            ToolLifecycleItemType::McpToolCall => Self::McpToolCall,
            ToolLifecycleItemType::DynamicToolCall => Self::DynamicToolCall,
            ToolLifecycleItemType::CollabAgentToolCall => Self::CollabAgentToolCall,
            ToolLifecycleItemType::WebSearch => Self::WebSearch,
            ToolLifecycleItemType::ImageView => Self::ImageView,
            ToolLifecycleItemType::ImageGeneration => Self::ImageGeneration,
        }
    }
}

string_enum! {
    /// The eleven canonical request types (§4.3). There is no dedicated plan-exit kind: Claude's `ExitPlanMode` arrives as
    /// `permission_approval`.
    CanonicalRequestType {
        CommandExecutionApproval = "command_execution_approval",
        FileReadApproval = "file_read_approval",
        FileChangeApproval = "file_change_approval",
        ApplyPatchApproval = "apply_patch_approval",
        ExecCommandApproval = "exec_command_approval",
        McpElicitationApproval = "mcp_elicitation_approval",
        PermissionApproval = "permission_approval",
        ToolUserInput = "tool_user_input",
        DynamicToolCall = "dynamic_tool_call",
        AuthTokensRefresh = "auth_tokens_refresh",
        Unknown = "unknown",
    }
}

rt::string_enum! {
    /// The canonical kind the persisted approval activity is classified under (§5.1). Both this and the raw `requestType`
    /// are persisted, so a row written by an older adapter is still classifiable.
    pub enum ProviderRequestKind {
        Command = "command",
        FileRead = "file-read",
        FileChange = "file-change",
        McpElicitation = "mcp-elicitation",
        Permission = "permission",
        ..Unknown
    }
}

// --- Questions (§4.2 / §4.3) ---

/// One option of a [`UserInputQuestion`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct UserInputQuestionOption {
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Content shown beside the options while this one is focused: a mockup, a code snippet, a configuration example.
    /// Claude's `AskUserQuestion` option `preview`; absent on every other provider.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// How `preview` is written: the format the session asked the model for. Absent means `markdown`, the CLI's default.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub preview_format: Option<UserInputPreviewFormat>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(UserInputQuestionOption);

string_enum! {
    /// The two `previewFormat`s Claude's SDK accepts.
    UserInputPreviewFormat {
        Markdown = "markdown",
        Html = "html",
    }
}

/// Whether any JSON value is a [`UserInputPreviewFormat`]. For TS's `undefined` pass `Value::Null`: the same answer.
pub fn is_user_input_preview_format(value: &Value) -> bool {
    value.as_str().is_some_and(|name| UserInputPreviewFormat::from_name(name).is_some())
}

/// One structured question (§4.2). `id` must equal the full question text for Claude (§4.5), whose SDK looks answers up
/// by text, so it is NOT trimmed or normalised anywhere.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct UserInputQuestion {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub header: String,
    #[serde(default, deserialize_with = "lenient")]
    pub question: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub options: Vec<UserInputQuestionOption>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub allow_custom_answer: Option<bool>,
    /// False when absent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
    /// The provider's own "offer a free-text *other* option" flag, Codex's `isOther`: the source `allow_custom_answer` is
    /// derived from, carried through so the composer can render the provider's wording. Absent when the provider has none.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_other: Option<bool>,
    /// The answer is a secret: the input must be **masked**, and never carried into a draft or persisted beside the
    /// message. Codex's `isSecret`; absent means false.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_secret: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(UserInputQuestion);

// --- Task linkage (§4.2) ---

/// Watch-loop task types: Monitor-tool tasks plus background shells. Canonical single copy: the host liveness registry,
/// ingestion's `agentKind` stamp and the client roster fold all classify with these sets. TS `.has(x)` → `.contains(&x)`.
pub const MONITOR_TASK_TYPES: &[&str] = &["monitor", "monitor_mcp", "local_bash", "shell"];

/// Task types that are neither agents nor watch loops: plan-mode bookkeeping, a provider's scheduled prompt (`scheduled`,
/// a Grok `/loop`), and `goal`, which no adapter emits any more but old rows name. These run nothing of their own: their
/// fires, turns and subagents are the work. A row of these types is background, never live work: a week-long loop must
/// not hold a deploy's drain between its fires.
pub const INERT_TASK_TYPES: &[&str] = &["plan", "dream", "scheduled", "goal"];

string_enum! {
    /// Server-stamped classification carried on every task row (§4.2).
    TaskAgentKind {
        Agent = "agent",
        Background = "background",
    }
}

/// What [`classify_task_agent_kind`] reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClassifyTaskAgentKindInput<'a> {
    pub task_type: Option<&'a str>,
    pub agent_id: Option<&'a str>,
}

/// Agent-vs-background classification, stamped by the host at ingestion so persisted rows are self-describing and clients
/// trust the stamp outright. A deliberate denylist: agent-flavoured type names drift, and an allowlist silently dropped
/// real subagents. A task launched from inside a subagent is agent-internal background work UNLESS it is itself
/// agent-flavoured: a nested agent can outlive its parent and stays in the roster (§3.1).
pub fn classify_task_agent_kind(input: ClassifyTaskAgentKindInput<'_>) -> TaskAgentKind {
    let ClassifyTaskAgentKindInput { task_type, agent_id } = input;
    let non_agent_type = task_type.is_some_and(|t| MONITOR_TASK_TYPES.contains(&t) || INERT_TASK_TYPES.contains(&t));
    let nested = agent_id.is_some_and(|id| !rt::str16::trim(id).is_empty());
    if non_agent_type || (nested && task_type.is_none()) { TaskAgentKind::Background } else { TaskAgentKind::Agent }
}

/// One phase of a multi-agent workflow.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct TaskWorkflowPhase {
    #[serde(default, deserialize_with = "lenient_int")]
    pub index: i64,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(TaskWorkflowPhase);

/// Where a workflow run can be found. Only http/https URLs may reach `session_url`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct TaskRunHandles {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub script_path: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub transcript_dir: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub session_url: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(TaskRunHandles);

/// Typed per-task usage rollup.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeTaskUsage {
    #[serde(with = "rt::serde_ext::int")]
    pub total_tokens: i64,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

/// Optional agent-identity linkage repeated on EVERY task lifecycle payload, not just `task.started`, so a client fold can
/// rebuild an agent whose start row aged out of activity retention (§4.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskAgentLinkage {
    /// SDK task_type (subagent/shell/monitor/local_workflow/…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    /// Host-stamped [`classify_task_agent_kind`] result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<TaskAgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Open string: provider reasoning-effort vocabularies differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub agent_index: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub phase_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phases: Option<Vec<TaskWorkflowPhase>>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_handles: Option<TaskRunHandles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
    /// Codex agent hierarchy path, e.g. "/root/marlow".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_path: Option<String>,
    /// Set on provider-synthesized child-agent events whose activity belongs in the roster (§7.6), never the parent
    /// timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_bypass: Option<bool>,
    /// The host's background-liveness registry counts the task live for at most this many milliseconds after the latest row
    /// naming it, instead of until its end. Set by an adapter whose agents' ends can go unreported (Grok's). Runtime-only:
    /// ingestion never copies it onto an activity, so no log holds it.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub liveness_ttl_ms: Option<i64>,
}

string_enum! {
    /// The eight task statuses used on `task.progress` / `task.updated` and by the roster fold (§7.6), which uses these
    /// names and no other. `task.completed` narrows to [`RuntimeTaskCompletedStatus`]; the roster folds `stopped` to
    /// `interrupted`.
    RuntimeTaskStatus {
        Pending = "pending",
        Running = "running",
        Waiting = "waiting",
        Idle = "idle",
        Completed = "completed",
        Failed = "failed",
        Cancelled = "cancelled",
        Interrupted = "interrupted",
    }
}

string_enum! {
    /// How a task ended.
    RuntimeTaskCompletedStatus {
        Completed = "completed",
        Failed = "failed",
        Stopped = "stopped",
    }
}

// --- Token usage (§4.2) ---

string_enum! {
    /// Whose usage a [`TurnTokenUsage`] is.
    TurnTokenUsageScope {
        MainAgent = "main_agent",
    }
}

string_enum! {
    /// `complete`: the provider supplied full input AND output totals. `partial`: every included count is valid but the turn
    /// total is not known. `unavailable`: the turn produced none.
    TurnTokenUsageStatus {
        Complete = "complete",
        Partial = "partial",
        Unavailable = "unavailable",
    }
}

/// The fields of [`TurnTokenUsage`] every `usageStatus` has. `has_subagents` is mandatory.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnTokenUsageBase {
    pub usage_scope: TurnTokenUsageScope,
    pub cached_input_tokens: Option<i64>,
    pub cache_creation_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub has_subagents: bool,
}

/// Normalised main-agent usage for one turn. Input includes cache reads and writes; output includes reasoning, of which
/// `reasoning_tokens` is an optional subset. One struct for TS's union on `usageStatus`: a `complete` one has both
/// `input_tokens` and `output_tokens` ([`TurnTokenUsage::complete`]). It is persisted with its turn, so what another
/// version wrote in it is kept in `origin` and written back as it came.
/// Without a readable `usageStatus` it is `partial`: its counts stand, no total is claimed.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnTokenUsage {
    pub base: TurnTokenUsageBase,
    pub usage_status: TurnTokenUsageStatus,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub origin: rt::Origin,
}
extends!(TurnTokenUsage, base: TurnTokenUsageBase);

impl TurnTokenUsage {
    /// A main-agent usage of this status, every count absent.
    pub fn new(usage_status: TurnTokenUsageStatus, has_subagents: bool) -> Self {
        TurnTokenUsage {
            base: TurnTokenUsageBase {
                usage_scope: TurnTokenUsageScope::MainAgent,
                cached_input_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                has_subagents,
            },
            usage_status,
            input_tokens: None,
            output_tokens: None,
            origin: rt::Origin::new(),
        }
    }
    /// `usageStatus: "complete"` with both totals.
    pub fn complete(input_tokens: i64, output_tokens: i64, has_subagents: bool) -> Self {
        TurnTokenUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            ..Self::new(TurnTokenUsageStatus::Complete, has_subagents)
        }
    }
}

impl TurnTokenUsage {
    /// Without its origin, which [`rt::as_read!`] adds.
    fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let read = Map::deserialize(deserializer)?;
        let count = |key: &str| whole(read.get(key)?);
        let text = |key: &str| read.get(key)?.as_str();
        Ok(TurnTokenUsage {
            base: TurnTokenUsageBase {
                usage_scope: TurnTokenUsageScope::MainAgent,
                cached_input_tokens: count("cachedInputTokens"),
                cache_creation_tokens: count("cacheCreationTokens"),
                reasoning_tokens: count("reasoningTokens"),
                has_subagents: read.get("hasSubagents").and_then(Value::as_bool).unwrap_or_default(),
            },
            usage_status: text("usageStatus").and_then(TurnTokenUsageStatus::from_name).unwrap_or(TurnTokenUsageStatus::Partial),
            input_tokens: count("inputTokens"),
            output_tokens: count("outputTokens"),
            origin: rt::Origin::new(),
        })
    }

    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("usageScope", &self.usage_scope)?;
        map.serialize_entry("usageStatus", &self.usage_status)?;
        for (key, count) in [
            ("inputTokens", self.input_tokens),
            ("outputTokens", self.output_tokens),
            ("cachedInputTokens", self.cached_input_tokens),
            ("cacheCreationTokens", self.cache_creation_tokens),
            ("reasoningTokens", self.reasoning_tokens),
        ] {
            if let Some(count) = count {
                map.serialize_entry(key, &count)?;
            }
        }
        map.serialize_entry("hasSubagents", &self.has_subagents)?;
        map.end()
    }
}
rt::as_read!(TurnTokenUsage);

/// The thread-level context-window snapshot that drives the meter (§7.6). Without `max_tokens` there is no ring and no
/// percentage, only a bare total.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ThreadTokenUsage {
    #[serde(with = "rt::serde_ext::int")]
    pub used_tokens: i64,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    /// Where the provider will auto-compact, when it reports one.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub auto_compact_at_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub total_processed_tokens: Option<i64>,
    /// Whether the provider compacts on its own when the window fills. `false` is a **verdict** the adapter can prove
    /// (Claude's `isAutoCompactEnabled`); absent means nobody asked. Last-writer-wins like every field here: a snapshot
    /// that knows the answer must carry it on **every** emission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacts_automatically: Option<bool>,
    /// Claude only: the prompt-cache lifetime the conversation's latest request wrote (1h or 5m), in ms. Absent when that
    /// request wrote no cache entry or the provider has none: the expiry is then unknown. Carried on every emission.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub prompt_cache_ttl_ms: Option<i64>,
    /// When that request's prompt cache expires (ISO): the request's start plus `prompt_cache_ttl_ms`; the lifetime runs
    /// from the request, not from its response. Idle compaction schedules from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_expires_at: Option<String>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ThreadTokenUsage: [
    "usedTokens", "maxTokens", "autoCompactAtTokens", "totalProcessedTokens", "compactsAutomatically", "promptCacheTtlMs",
    "promptCacheExpiresAt",
]);

// --- Usage limits (§4.1, §4.2) ---

string_enum! {
    /// Orders and labels a [`ProviderUsageWindow`]'s bar. A spelling this build does not know reads as `other`.
    #[derive(Default)]
    ProviderUsageWindowKind {
        Session = "session",
        Weekly = "weekly",
        Monthly = "monthly",
        #[default]
        Other = "other",
    }
}

/// One rolling quota window. `id` is stable per provider so a sparse turn-driven `account.rate-limits.updated` lands on
/// the same row a full probe produced (§4.1); `kind` only orders and labels the bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderUsageWindow {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: ProviderUsageWindowKind,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    /// 0–100.
    #[serde(default, deserialize_with = "lenient")]
    pub used_percent: f64,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderUsageWindow);

string_enum! {
    /// `unsupported` (API key, no subscription) clears the bars; `probeFailed` keeps the last good ones (§4.1), and so does a
    /// reason this build does not know.
    #[derive(Default)]
    ProviderUsageUnavailableReason {
        Unsupported = "unsupported",
        #[default]
        ProbeFailed = "probeFailed",
    }
}

/// Why [`ProviderUsageLimits`] has no windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderUsageUnavailable {
    #[serde(default, deserialize_with = "lenient")]
    pub reason: ProviderUsageUnavailableReason,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderUsageUnavailable);

/// A provider's published quota windows.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderUsageLimits {
    #[serde(default, deserialize_with = "lenient")]
    pub checked_at: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub windows: Vec<ProviderUsageWindow>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<ProviderUsageUnavailable>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderUsageLimits);

/// Sparse by contract: windows merge by `id` onto the published snapshot; omitted windows are unchanged.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageLimitsUpdate {
    pub windows: Vec<ProviderUsageWindow>,
}

// --- Payloads (§4.2) ---

/// `session.started`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStartedPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The adapter-owned resume cursor the session was started from.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume: Option<Value>,
}

/// `session.state.changed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStateChangedPayload {
    pub state: RuntimeSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

impl SessionStateChangedPayload {
    /// The required fields, every optional one absent.
    pub fn new(state: RuntimeSessionState) -> Self {
        SessionStateChangedPayload {
            state,
            reason: None,
            detail: None,
        }
    }
}

/// `session.exited`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExitedPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether the next `/turn` may resume from the persisted cursor or the thread must surface the error. Nothing is ever
    /// respawned by a supervisor (§3.1).
    pub recoverable: bool,
    pub exit_kind: RuntimeSessionExitKind,
}

impl SessionExitedPayload {
    /// The required fields, every optional one absent.
    pub fn new(recoverable: bool, exit_kind: RuntimeSessionExitKind) -> Self {
        SessionExitedPayload {
            reason: None,
            recoverable,
            exit_kind,
        }
    }
}

/// `thread.started`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStartedPayload {
    pub provider_thread_id: String,
}

/// `thread.state.changed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStateChangedPayload {
    pub state: RuntimeThreadState,
    /// Set on `compacted`, from the provider's compaction boundary.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub before_tokens: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<i64>,
    /// Set on `compaction-failed`: the provider's own reason, already user-facing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set on `compacted`: the summary the provider wrote in place of everything it dropped, the ONLY record of what the
    /// thread used to say and the agent's whole memory of it. A failed compaction has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl ThreadStateChangedPayload {
    /// The required fields, every optional one absent.
    pub fn new(state: RuntimeThreadState) -> Self {
        ThreadStateChangedPayload {
            state,
            before_tokens: None,
            after_tokens: None,
            error: None,
            summary: None,
        }
    }
}

/// `thread.metadata.updated`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMetadataUpdatedPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `thread.token-usage.updated`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTokenUsageUpdatedPayload {
    pub usage: ThreadTokenUsage,
}

/// `turn.started`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartedPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// `turn.completed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCompletedPayload {
    pub state: RuntimeTurnState,
    /// Absent is `None`; `Some(None)` is an explicit `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

impl TurnCompletedPayload {
    /// The required fields, every optional one absent.
    pub fn new(state: RuntimeTurnState) -> Self {
        TurnCompletedPayload {
            state,
            stop_reason: None,
            token_usage: None,
            total_cost_usd: None,
            error_message: None,
        }
    }
}

/// `turn.aborted`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnAbortedPayload {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TurnTokenUsage>,
}

/// One step of a `turn.plan.updated` plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePlanStep {
    pub step: String,
    pub status: RuntimePlanStepStatus,
}

/// `turn.plan.updated`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPlanUpdatedPayload {
    /// Absent is `None`; `Some(None)` is an explicit `null`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Option<String>>,
    pub plan: Vec<RuntimePlanStep>,
}

/// `turn.proposed.delta`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnProposedDeltaPayload {
    pub delta: String,
}

/// `turn.proposed.completed`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnProposedCompletedPayload {
    pub plan_markdown: String,
    /// Where the provider saved the plan, when it saved one (Claude's `ExitPlanMode` `planFilePath`). A **host** path that
    /// on Claude lives under `CLAUDE_CONFIG_DIR`, outside `fsRoot`, so it cannot be opened through `/api/fs/*`: a label,
    /// not a link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_file_path: Option<String>,
}

/// `turn.diff.updated`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiffUpdatedPayload {
    pub unified_diff: String,
}

/// `item.started`, `item.updated` and `item.completed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemLifecyclePayload {
    pub item_type: CanonicalItemType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RuntimeItemStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Owning agent when the item ran inside a subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    /// The item's output was bounded and `data` holds only part of it. Ingestion carries it onto the row as the payload's
    /// `truncated` (§5.6), the mark every reader takes for "the stored item is cut": the MCP's `read_tool_output` then
    /// reads the call's streamed join instead. Absent when nothing was cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

impl ItemLifecyclePayload {
    /// The required fields, every optional one absent.
    pub fn new(item_type: CanonicalItemType) -> Self {
        ItemLifecyclePayload {
            item_type,
            status: None,
            title: None,
            detail: None,
            data: None,
            agent_id: None,
            parent_tool_use_id: None,
            truncated: None,
        }
    }
}

/// `content.delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentDeltaPayload {
    pub stream_kind: RuntimeContentStreamKind,
    pub delta: String,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub content_index: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub summary_index: Option<i64>,
}

impl ContentDeltaPayload {
    /// The required fields, every optional one absent.
    pub fn new(stream_kind: RuntimeContentStreamKind, delta: impl Into<String>) -> Self {
        ContentDeltaPayload {
            stream_kind,
            delta: delta.into(),
            content_index: None,
            summary_index: None,
        }
    }
}

/// One advertised approval button (§4.3). The provider's own wording is what the user sees; `warning` is a
/// provider-supplied caution such as a prompt-injection notice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ApprovalOption {
    pub decision: ApprovalDecision,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ApprovalOption);

rt::string_enum! {
    /// The five approval decisions (§4.3). `cancel` is issued by both sides: by the user, and by the host to settle every
    /// request still open when a turn is interrupted or a session stops (§4.1).
    pub enum ApprovalDecision {
        Accept = "accept",
        AcceptForSession = "acceptForSession",
        AcceptAlways = "acceptAlways",
        Decline = "decline",
        Cancel = "cancel",
        ..Unknown
    }
}

/// `request.opened`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestOpenedPayload {
    pub request_type: CanonicalRequestType,
    /// False for every native-callback approval: the provider is blocked waiting on a reply and the request must be
    /// answered or cancelled (§6.2).
    pub dismissible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Why the provider asked, in its own words, when it says and the words add something to `detail`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The roster id of the subagent that asked, when one did. The card stays the parent's (the event carries no owner);
    /// this only says whose request it is, so a message sent over it can go to that agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requesting_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// When absent the UI shows the default set of §4.3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ApprovalOption>>,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

impl RequestOpenedPayload {
    /// The required fields, every optional one absent.
    pub fn new(request_type: CanonicalRequestType, dismissible: bool) -> Self {
        RequestOpenedPayload {
            request_type,
            dismissible,
            detail: None,
            reason: None,
            requesting_agent_id: None,
            app_name: None,
            options: None,
            args: None,
        }
    }
}

/// `request.resolved`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestResolvedPayload {
    pub request_type: CanonicalRequestType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecision>,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Value>,
    /// Nobody answered it, and the wait on it has ended: the adapter settled the card itself, at the session's own teardown
    /// (all adapters) or because the work that asked is over or the server resolved it (Codex only). Ingestion writes the
    /// host's own cancelled row ("Request cancelled"), never "Approval resolved". `decision` is then `cancel`. One closing
    /// row per card. The user's own answers, a `cancel` among them, are never marked. Written only when true.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub withdrawn: bool,
}

impl RequestResolvedPayload {
    /// The required fields, every optional one absent.
    pub fn new(request_type: CanonicalRequestType) -> Self {
        RequestResolvedPayload {
            request_type,
            decision: None,
            resolution: None,
            withdrawn: false,
        }
    }
}

string_enum! {
    /// `message`: answered by an ordinary turn, not a protocol reply.
    UserInputResponseMode {
        Message = "message",
    }
}

/// `user-input.requested`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputRequestedPayload {
    pub questions: Vec<UserInputQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_mode: Option<UserInputResponseMode>,
    /// `response_mode` is `message`; what gates `/dismiss` (§6.2).
    pub dismissible: bool,
    /// The provider is **blocked** on this reply (Codex's `isBlocking`): its own signal rather than our derivation. Absent
    /// when the provider does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_blocking: Option<bool>,
}

/// `user-input.resolved`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputResolvedPayload {
    pub answers: Map<String, Value>,
    /// Nobody answered it, as [`RequestResolvedPayload::withdrawn`]: ingestion writes "Question cancelled", never "User
    /// input submitted". `answers` is empty. Written only when true.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub withdrawn: bool,
}

/// `task.started`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStartedPayload {
    #[serde(flatten)]
    pub linkage: TaskAgentLinkage,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the task runs detached from the tool call that launched it. A foreground task blocks its tool call and is
    /// that tool's row, not a roster row: an adapter that can tell the two apart surfaces only the detached ones. Absent
    /// when the provider does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_backgrounded: Option<bool>,
    /// The prompt THIS launch of the agent was given, verbatim: never a summary, never the description (the task's name).
    /// It rides the first `task.started` of a run; a relaunch's start (a new launch id) carries the relaunch's own prompt.
    /// Absent when the provider does not report one, and never on a shell or a monitor. A start cannot be withdrawn once
    /// emitted, so one emitted before a refusal keeps the request it carried. Ingestion keeps it on the row as
    /// `payload.prompt`, whole up to [`TASK_PROMPT_MAX_CHARS`] and marked `promptTruncated` past them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}
extends!(TaskStartedPayload, linkage: TaskAgentLinkage);

/// How much of an agent's launch prompt ([`TaskStartedPayload::prompt`]) a `task.started` row keeps AT REST, in UTF-16 code
/// units, cut on a code-point boundary and marked `promptTruncated: true` when cut. The wire cuts on another scale
/// (`SLIM_MAX_STRING_BYTES`, 16 KiB of UTF-8, §5.6), so a prompt the row keeps whole can still reach the client cut;
/// `GET …/items/:itemId` returns the stored value.
///
/// Bounded because an agent's start row is never evicted from the fold (it anchors the agent's row): a fleet's prompts stay
/// in memory, in the fold snapshot and in every snapshot read for as long as its thread lives.
pub const TASK_PROMPT_MAX_CHARS: usize = 32_000;

/// `task.progress`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskProgressPayload {
    #[serde(flatten)]
    pub linkage: TaskAgentLinkage,
    pub task_id: String,
    /// Read as empty when missing (ingestion's `description ?? ""`).
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<RuntimeTaskUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    /// Present on synthesized member/child progress rows that carry state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RuntimeTaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
extends!(TaskProgressPayload, linkage: TaskAgentLinkage);

/// `task.updated`: a non-terminal status patch. `killed`→`cancelled` and `paused`→`idle` are mapped at the adapter so the
/// wire only carries the shared vocabulary (§4.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskUpdatedPayload {
    #[serde(flatten)]
    pub linkage: TaskAgentLinkage,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RuntimeTaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_backgrounded: Option<bool>,
}
extends!(TaskUpdatedPayload, linkage: TaskAgentLinkage);

/// `task.completed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCompletedPayload {
    #[serde(flatten)]
    pub linkage: TaskAgentLinkage,
    pub task_id: String,
    pub status: RuntimeTaskCompletedStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<RuntimeTaskUsage>,
    /// A background shell's exit code, when the provider reports one.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// The adapter's own word that the task's PROCESS outlived this end (a deploy, a restart, a crash ended its session
    /// without the user, Grok), with `summary` the note that says so and where to stop it: the one summary a stopped
    /// shell's roster row shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_running: Option<bool>,
}

impl TaskCompletedPayload {
    /// The required fields, every optional one absent.
    pub fn new(task_id: impl Into<String>, status: RuntimeTaskCompletedStatus) -> Self {
        TaskCompletedPayload {
            linkage: TaskAgentLinkage::default(),
            task_id: task_id.into(),
            status,
            summary: None,
            usage: None,
            exit_code: None,
            left_running: None,
        }
    }
}
extends!(TaskCompletedPayload, linkage: TaskAgentLinkage);

/// `hook.started`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookStartedPayload {
    pub hook_id: String,
    pub hook_name: String,
    pub hook_event: String,
}

/// `hook.progress`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookProgressPayload {
    pub hook_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
}

string_enum! {
    /// How a hook ended.
    HookOutcome {
        Success = "success",
        Error = "error",
        Cancelled = "cancelled",
    }
}

/// `hook.completed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookCompletedPayload {
    pub hook_id: String,
    pub outcome: HookOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

impl HookCompletedPayload {
    /// The required fields, every optional one absent.
    pub fn new(hook_id: impl Into<String>, outcome: HookOutcome) -> Self {
        HookCompletedPayload {
            hook_id: hook_id.into(),
            outcome,
            stdout: None,
            stderr: None,
            exit_code: None,
        }
    }
}

/// `tool.progress`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProgressPayload {
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_seconds: Option<f64>,
    /// Owning task/agent when the tool ran inside a subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// `tool.denied`: a policy/hook deny with no user approval behind it (§4.2).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDeniedPayload {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// `auth.status`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_authenticating: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `account.rate-limits.updated`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRateLimitsUpdatedPayload {
    pub limits: ProviderUsageLimitsUpdate,
}

/// `model.rerouted`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReroutedPayload {
    pub from_model: String,
    pub to_model: String,
    pub reason: String,
}

string_enum! {
    /// Why a turn could not go on, when the adapter KNOWS (workflows spec §5.4). `usage_limit`: the account's quota is
    /// exhausted. `auth`: the account's login was refused. `overloaded`: the provider had no capacity for the model right
    /// now, which is not the account's fault, so never an account failure, but a chat stopped on it is retried shortly
    /// (`usage_limit`). Absent: not known to be any. The workflow engine's account failover reads this instead of matching
    /// message text.
    RuntimeFailureReason {
        UsageLimit = "usage_limit",
        Auth = "auth",
        Overloaded = "overloaded",
    }
}

/// `runtime.warning`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeWarningPayload {
    pub message: String,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RuntimeFailureReason>,
    /// ISO time the limit resets, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// `runtime.error`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeErrorPayload {
    pub message: String,
    pub class: RuntimeErrorClass,
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RuntimeFailureReason>,
    /// ISO time the limit resets, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

impl RuntimeErrorPayload {
    /// The required fields, every optional one absent.
    pub fn new(message: impl Into<String>, class: RuntimeErrorClass) -> Self {
        RuntimeErrorPayload {
            message: message.into(),
            class,
            detail: None,
            reason: None,
            resets_at: None,
        }
    }
}

// --- The closed union (§4.2) ---

/// One arm of the union, borrowed: TS's `Extract<RuntimeEvent, { type: … }>`. Derefs to the envelope.
#[derive(Debug)]
pub struct RuntimeEventOf<'a, P> {
    pub base: &'a RuntimeEventBase,
    pub payload: &'a P,
}

impl<P> Clone for RuntimeEventOf<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for RuntimeEventOf<'_, P> {}

impl<P> Deref for RuntimeEventOf<'_, P> {
    type Target = RuntimeEventBase;
    fn deref(&self) -> &RuntimeEventBase {
        self.base
    }
}

/// The union's arms: [`RuntimeEventBody`], [`RuntimeEventType`], one borrowed view type and one `as_…` accessor each.
macro_rules! runtime_events {
    ($($(#[$meta:meta])* $variant:ident = $text:literal, $payload:ident, $view:ident, $accessor:ident;)+) => {
        /// `type` and `payload` of a [`RuntimeEvent`]: the closed union at the adapter boundary (§4.2). An unmapped provider
        /// message emits `runtime.warning`, never a silent drop (§10).
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "type", content = "payload")]
        #[allow(clippy::large_enum_variant)]
        pub enum RuntimeEventBody {
            $($(#[$meta])* #[serde(rename = $text)] $variant($payload)),+
        }

        string_enum! {
            /// Every `RuntimeEvent["type"]` literal.
            RuntimeEventType { $($variant = $text),+ }
        }

        impl RuntimeEventBody {
            /// The `type` literal.
            pub const fn event_type(&self) -> RuntimeEventType {
                match self { $(Self::$variant(_) => RuntimeEventType::$variant),+ }
            }
        }

        $(
            #[doc = concat!("A `", $text, "` event.")]
            pub type $view<'a> = RuntimeEventOf<'a, $payload>;
        )+

        impl RuntimeEvent {
            $(
                #[doc = concat!("This event as a `", $text, "` one, or `None`.")]
                pub fn $accessor(&self) -> Option<$view<'_>> {
                    match &self.body {
                        RuntimeEventBody::$variant(payload) => Some(RuntimeEventOf { base: &self.base, payload }),
                        _ => None,
                    }
                }
            )+
        }
    };
}

runtime_events! {
    SessionStarted = "session.started", SessionStartedPayload, RuntimeSessionStartedEvent, as_session_started;
    SessionStateChanged = "session.state.changed", SessionStateChangedPayload, RuntimeSessionStateChangedEvent, as_session_state_changed;
    SessionExited = "session.exited", SessionExitedPayload, RuntimeSessionExitedEvent, as_session_exited;
    ThreadStarted = "thread.started", ThreadStartedPayload, RuntimeThreadStartedEvent, as_thread_started;
    ThreadStateChanged = "thread.state.changed", ThreadStateChangedPayload, RuntimeThreadStateChangedEvent, as_thread_state_changed;
    ThreadMetadataUpdated = "thread.metadata.updated", ThreadMetadataUpdatedPayload, RuntimeThreadMetadataUpdatedEvent, as_thread_metadata_updated;
    ThreadTokenUsageUpdated = "thread.token-usage.updated", ThreadTokenUsageUpdatedPayload, RuntimeThreadTokenUsageUpdatedEvent, as_thread_token_usage_updated;
    /// The provider's goal moved (goals §4.2). The payload is the WHOLE current goal, never a patch. Not transient, and
    /// ingestion coalesces nothing: an adapter throttles its own `progress` updates (goals §6).
    ThreadGoalUpdated = "thread.goal.updated", GoalUpdatedPayload, RuntimeThreadGoalUpdatedEvent, as_thread_goal_updated;
    TurnStarted = "turn.started", TurnStartedPayload, RuntimeTurnStartedEvent, as_turn_started;
    TurnCompleted = "turn.completed", TurnCompletedPayload, RuntimeTurnCompletedEvent, as_turn_completed;
    TurnAborted = "turn.aborted", TurnAbortedPayload, RuntimeTurnAbortedEvent, as_turn_aborted;
    TurnPlanUpdated = "turn.plan.updated", TurnPlanUpdatedPayload, RuntimeTurnPlanUpdatedEvent, as_turn_plan_updated;
    TurnProposedDelta = "turn.proposed.delta", TurnProposedDeltaPayload, RuntimeTurnProposedDeltaEvent, as_turn_proposed_delta;
    TurnProposedCompleted = "turn.proposed.completed", TurnProposedCompletedPayload, RuntimeTurnProposedCompletedEvent, as_turn_proposed_completed;
    TurnDiffUpdated = "turn.diff.updated", TurnDiffUpdatedPayload, RuntimeTurnDiffUpdatedEvent, as_turn_diff_updated;
    ItemStarted = "item.started", ItemLifecyclePayload, RuntimeItemStartedEvent, as_item_started;
    ItemUpdated = "item.updated", ItemLifecyclePayload, RuntimeItemUpdatedEvent, as_item_updated;
    ItemCompleted = "item.completed", ItemLifecyclePayload, RuntimeItemCompletedEvent, as_item_completed;
    ContentDelta = "content.delta", ContentDeltaPayload, RuntimeContentDeltaEvent, as_content_delta;
    RequestOpened = "request.opened", RequestOpenedPayload, RuntimeRequestOpenedEvent, as_request_opened;
    RequestResolved = "request.resolved", RequestResolvedPayload, RuntimeRequestResolvedEvent, as_request_resolved;
    UserInputRequested = "user-input.requested", UserInputRequestedPayload, RuntimeUserInputRequestedEvent, as_user_input_requested;
    UserInputResolved = "user-input.resolved", UserInputResolvedPayload, RuntimeUserInputResolvedEvent, as_user_input_resolved;
    TaskStarted = "task.started", TaskStartedPayload, RuntimeTaskStartedEvent, as_task_started;
    TaskProgress = "task.progress", TaskProgressPayload, RuntimeTaskProgressEvent, as_task_progress;
    TaskUpdated = "task.updated", TaskUpdatedPayload, RuntimeTaskUpdatedEvent, as_task_updated;
    TaskCompleted = "task.completed", TaskCompletedPayload, RuntimeTaskCompletedEvent, as_task_completed;
    HookStarted = "hook.started", HookStartedPayload, RuntimeHookStartedEvent, as_hook_started;
    HookProgress = "hook.progress", HookProgressPayload, RuntimeHookProgressEvent, as_hook_progress;
    HookCompleted = "hook.completed", HookCompletedPayload, RuntimeHookCompletedEvent, as_hook_completed;
    ToolProgress = "tool.progress", ToolProgressPayload, RuntimeToolProgressEvent, as_tool_progress;
    ToolDenied = "tool.denied", ToolDeniedPayload, RuntimeToolDeniedEvent, as_tool_denied;
    AuthStatus = "auth.status", AuthStatusPayload, RuntimeAuthStatusEvent, as_auth_status;
    AccountRateLimitsUpdated = "account.rate-limits.updated", AccountRateLimitsUpdatedPayload, RuntimeAccountRateLimitsUpdatedEvent, as_account_rate_limits_updated;
    ModelRerouted = "model.rerouted", ModelReroutedPayload, RuntimeModelReroutedEvent, as_model_rerouted;
    RuntimeWarning = "runtime.warning", RuntimeWarningPayload, RuntimeWarningEvent, as_runtime_warning;
    RuntimeError = "runtime.error", RuntimeErrorPayload, RuntimeErrorEvent, as_runtime_error;
}

/// One runtime event: the envelope (reached by deref: `event.turn_id`) and its `type`/`payload`. One flat JSON object, the
/// envelope first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeEvent {
    #[serde(flatten)]
    pub base: RuntimeEventBase,
    #[serde(flatten)]
    pub body: RuntimeEventBody,
}
extends!(RuntimeEvent, base: RuntimeEventBase);

impl RuntimeEvent {
    /// An event of this envelope and body.
    pub fn new(base: RuntimeEventBase, body: RuntimeEventBody) -> Self {
        RuntimeEvent { base, body }
    }
    /// The `type` literal.
    pub const fn event_type(&self) -> RuntimeEventType {
        self.body.event_type()
    }
    /// `item.started`, `item.updated` or `item.completed`, which share a payload, or `None`.
    pub fn as_item_lifecycle(&self) -> Option<RuntimeEventOf<'_, ItemLifecyclePayload>> {
        self.as_item_started().or_else(|| self.as_item_updated()).or_else(|| self.as_item_completed())
    }
}

/// High-rate delta frames dropped from `raw.ndjson` rather than written: the decoded frame that follows carries the same
/// information without a second copy of every token (§3.1 Observability).
pub const TRANSIENT_RUNTIME_EVENT_TYPES: &[RuntimeEventType] = &[
    RuntimeEventType::ContentDelta,
    RuntimeEventType::ItemUpdated,
    RuntimeEventType::ToolProgress,
    RuntimeEventType::TaskProgress,
    RuntimeEventType::TurnProposedDelta,
];

#[cfg(test)]
#[path = "runtime_events_test.rs"]
mod runtime_events_test;
